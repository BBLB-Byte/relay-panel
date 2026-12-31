use crate::api::auth_throttle::{
    client_ip, run_bcrypt, IP_LIMITER, MAX_LOGIN_PASSWORD, MAX_LOGIN_USERNAME, USERNAME_LIMITER,
};
use crate::api::AppState;
use crate::service::password::verify_password;
use crate::service::security as sec;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use jsonwebtoken::{encode, EncodingKey, Header};
use relay_shared::models::User;
use relay_shared::protocol::*;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// The TCP peer, when the server was started with connect info (main.rs does;
/// handler tests that build the router without it simply skip the per-IP
/// limit).
type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

fn too_many() -> ApiResponse<LoginResponse> {
    ApiResponse {
        code: 429,
        message: "Too many login attempts. Please wait a minute and try again.".into(),
        data: None,
    }
}

fn busy<T: Serialize>() -> ApiResponse<T> {
    ApiResponse {
        code: 429,
        message: "The server is busy. Please try again in a moment.".into(),
        data: None,
    }
}

fn invalid_credentials() -> ApiResponse<LoginResponse> {
    ApiResponse {
        code: 401,
        message: "Invalid credentials".into(),
        data: None,
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: i64, // user id
    admin: bool,
    /// Login-session id (empty on legacy tokens issued before session tracking).
    #[serde(default)]
    sid: String,
    // v0.4.10 PR4: session-version counter copied from users.token_version at
    // sign time. The auth middleware rejects a token whose token_version != the
    // current DB value, so bumping the DB column instantly revokes this token.
    token_version: i64,
    exp: usize,
}

/// Pre-computed dummy bcrypt hash used when the username does not exist.
/// Verifying against this eliminates the timing side-channel that would
/// otherwise reveal whether a username is registered (~300 ms bcrypt vs ~1 ms
/// early return).
///
/// v1.2.12: the previous constant was not a valid bcrypt hash, so verifying
/// against it failed in microseconds and the side channel stayed wide open
/// (unknown username ≈ instant, known one ≈ 250 ms). This one is a real
/// cost-12 hash of a throwaway string; `dummy_hash_costs_a_full_bcrypt` pins it.
static DUMMY_HASH: &str = "$2b$12$TP5SNHPKxVJPX4LDVdMoUOyPDSwBf9JhE.WrdCmN5sMMhNhPLLsXm";

pub async fn login(
    State(state): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Json<ApiResponse<LoginResponse>> {
    // v1.2.12: see api::auth_throttle. A login that cannot match costs
    // nothing — no bcrypt, no rate-limit entry.
    if req.username.is_empty()
        || req.username.len() > MAX_LOGIN_USERNAME
        || req.password.len() > MAX_LOGIN_PASSWORD
    {
        return Json(invalid_credentials());
    }
    let peer_addr = peer.map(|Extension(ConnectInfo(a))| a);
    let request_ip = client_ip(peer_addr, &headers);
    let allowlist = sec::load_ip_allowlist(state.db.as_ref()).await;
    if !sec::ip_allowed(request_ip, &allowlist) {
        return Json(ApiResponse {
            code: 403,
            message: "当前 IP 不在登录白名单中".into(),
            data: None,
        });
    }
    if let Some(ip) = request_ip {
        if IP_LIMITER.hit(&ip) {
            return Json(too_many());
        }
    }
    // Max 5 attempts per username per 60s.
    if USERNAME_LIMITER.hit(&req.username) {
        return Json(too_many());
    }

    let user: Option<User> = match state.db.find_by_username_not_banned(&req.username).await {
        Ok(u) => u,
        Err(e) => {
            tracing::error!("login: db lookup failed for {:?}: {}", req.username, e);
            None
        }
    };

    // Always perform a bcrypt verification to prevent timing attacks that
    // reveal whether a username exists. When the user is None we verify
    // against a pre-computed dummy hash so the CPU cost is identical.
    // v1.2.12: on the blocking pool, under the global bcrypt permits.
    let hash = user
        .as_ref()
        .map_or_else(|| DUMMY_HASH.to_string(), |u| u.password.clone());
    let password = req.password.clone();
    let Some(ok) = run_bcrypt(move || verify_password(&password, &hash)).await else {
        return Json(busy());
    };
    let verified = ok && user.is_some();

    if verified {
        if let Some(user) = user {
            let totp = sec::load_totp(state.db.as_ref()).await;
            if totp.enabled && !totp.secret.is_empty() {
                let code = req.totp_code.as_deref().unwrap_or("").trim();
                if code.is_empty() {
                    return Json(ApiResponse {
                        code: 428,
                        message: "请输入两步验证码".into(),
                        data: None,
                    });
                }
                if !sec::verify_totp(&totp.secret, code, chrono::Utc::now().timestamp()) {
                    crate::service::login_watch::record_failure(&state, &req.username, request_ip)
                        .await;
                    return Json(ApiResponse {
                        code: 428,
                        message: "两步验证码错误".into(),
                        data: None,
                    });
                }
            }
            USERNAME_LIMITER.clear(&req.username);
            crate::service::login_watch::record_success(
                &state,
                user.id,
                &user.username,
                request_ip,
            )
            .await;
            let user_agent = headers
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let sid = match sec::record_session(state.db.as_ref(), request_ip, user_agent).await {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!("login: could not record session: {e}");
                    String::new()
                }
            };
            let claims = Claims {
                sub: user.id,
                admin: user.admin,
                sid,
                token_version: user.token_version,
                exp: chrono::Utc::now().timestamp_millis() as usize / 1000 + 86400,
            };
            let token = encode(
                &Header::default(),
                &claims,
                &EncodingKey::from_secret(state.config.jwt_secret.as_bytes()),
            )
            .unwrap_or_default();

            return Json(ApiResponse::success(LoginResponse {
                token,
                admin: user.admin,
            }));
        }
    }

    crate::service::login_watch::record_failure(&state, &req.username, request_ip).await;
    Json(invalid_credentials())
}

/// Public auth-status probe used by the login page.
pub async fn status(State(state): State<AppState>) -> Json<ApiResponse<AuthStatus>> {
    Json(ApiResponse::success(AuthStatus {
        default_password_change_required: default_password_change_required(state.db.as_ref()).await,
        totp_enabled: sec::totp_enabled(state.db.as_ref()).await,
    }))
}

/// v0.4.22: check whether the default admin (id=1) still has
/// must_change_password set. Used by the login page to decide whether
/// to show the security reminder banner.
async fn default_password_change_required(db: &dyn crate::db::repo::Repository) -> bool {
    match db.find_auth_state_by_id(1).await {
        Ok(Some((_banned, _version, must_change, _admin))) => must_change,
        // User doesn't exist (fresh DB before seed) or DB error → no banner.
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::DUMMY_HASH;
    use std::str::FromStr;

    /// v1.2.12: the dummy must be a well-formed cost-12 bcrypt hash, or an
    /// unknown username is answered in microseconds and the response time
    /// tells which usernames exist.
    #[test]
    fn dummy_hash_costs_a_full_bcrypt() {
        let parts = bcrypt::HashParts::from_str(DUMMY_HASH).expect("a valid bcrypt hash");
        assert_eq!(parts.get_cost(), 12, "same cost as real password hashes");
        assert_eq!(
            bcrypt::verify("not-the-password", DUMMY_HASH).ok(),
            Some(false)
        );
    }
}
