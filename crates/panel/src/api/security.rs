//! Admin security extensions: TOTP, IP allowlist, API tokens and sessions.
//!
//! All state is stored in the generic KVS table (see `service::security`) so
//! this feature is additive on both SQLite and PostgreSQL.

use crate::api::middleware::AdminOnly;
use crate::api::AppState;
use crate::service::security as sec;
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::HeaderMap;
use axum::Json;
use relay_shared::protocol::ApiResponse;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

fn err<T: serde::Serialize>(code: i32, message: impl Into<String>) -> Json<ApiResponse<T>> {
    Json(ApiResponse {
        code,
        message: message.into(),
        data: None,
    })
}

#[derive(Debug, Serialize)]
pub struct SecurityOverview {
    pub totp_enabled: bool,
    pub totp_pending: bool,
    pub ip_allowlist: Vec<String>,
    pub current_ip: Option<String>,
    pub api_tokens: Vec<sec::ApiTokenPublic>,
    pub sessions: Vec<sec::SessionRecord>,
}

async fn record(state: &AppState, actor: i64, action: &str, detail: String) {
    crate::service::audit::record(state, Some(actor), action, "security", "-", &detail).await;
}

/// GET /admin/security
pub async fn get_security(
    _admin: AdminOnly,
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Json<ApiResponse<SecurityOverview>> {
    let peer_addr = peer.map(|Extension(ConnectInfo(addr))| addr);
    let current_ip = sec::client_ip_for_peer(peer_addr, &headers).map(|ip| ip.to_string());
    let totp = sec::load_totp(state.db.as_ref()).await;
    let mut tokens: Vec<sec::ApiTokenPublic> = sec::load_api_tokens(state.db.as_ref())
        .await
        .iter()
        .map(sec::ApiTokenPublic::from)
        .collect();
    tokens.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    let mut sessions = sec::load_sessions(state.db.as_ref()).await;
    sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Json(ApiResponse::success(SecurityOverview {
        totp_enabled: totp.enabled && !totp.secret.is_empty(),
        totp_pending: !totp.pending_secret.is_empty(),
        ip_allowlist: sec::load_ip_allowlist(state.db.as_ref()).await,
        current_ip,
        api_tokens: tokens,
        sessions,
    }))
}

#[derive(Debug, Serialize)]
pub struct TotpSetupResponse {
    pub secret: String,
    pub otpauth_uri: String,
}

/// POST /admin/security/totp/setup
pub async fn totp_setup(
    admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<TotpSetupResponse>> {
    let mut totp = sec::load_totp(state.db.as_ref()).await;
    if totp.enabled && !totp.secret.is_empty() {
        return err(400, "两步验证已启用，请先关闭后再重新生成");
    }
    let username = crate::db::repo::UserRepository::find_by_id(state.db.as_ref(), admin.user_id)
        .await
        .ok()
        .flatten()
        .map(|u| u.username)
        .unwrap_or_else(|| "admin".into());
    let secret = sec::generate_totp_secret();
    let uri = sec::totp_uri(&secret, &username);
    totp.pending_secret = secret.clone();
    if let Err(e) = sec::save_totp(state.db.as_ref(), &totp).await {
        return err(500, format!("保存 TOTP 配置失败：{e}"));
    }
    Json(ApiResponse::success(TotpSetupResponse {
        secret,
        otpauth_uri: uri,
    }))
}

#[derive(Debug, Deserialize)]
pub struct TotpCodeRequest {
    pub code: String,
}

/// POST /admin/security/totp/enable
pub async fn totp_enable(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<TotpCodeRequest>,
) -> Json<ApiResponse<()>> {
    let mut totp = sec::load_totp(state.db.as_ref()).await;
    if totp.pending_secret.is_empty() {
        return err(400, "请先生成 TOTP 密钥");
    }
    if !sec::verify_totp(
        &totp.pending_secret,
        &req.code,
        chrono::Utc::now().timestamp(),
    ) {
        return err(400, "验证码错误，请检查手机时间后重试");
    }
    totp.secret = std::mem::take(&mut totp.pending_secret);
    totp.enabled = true;
    if let Err(e) = sec::save_totp(state.db.as_ref(), &totp).await {
        return err(500, format!("保存 TOTP 配置失败：{e}"));
    }
    record(&state, admin.user_id, "enable_totp", "启用两步验证".into()).await;
    Json(ApiResponse::success(()))
}

/// POST /admin/security/totp/disable
pub async fn totp_disable(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<TotpCodeRequest>,
) -> Json<ApiResponse<()>> {
    let mut totp = sec::load_totp(state.db.as_ref()).await;
    if !totp.enabled || totp.secret.is_empty() {
        return err(400, "两步验证尚未启用");
    }
    if !sec::verify_totp(&totp.secret, &req.code, chrono::Utc::now().timestamp()) {
        return err(400, "验证码错误");
    }
    totp = sec::TotpState::default();
    if let Err(e) = sec::save_totp(state.db.as_ref(), &totp).await {
        return err(500, format!("保存 TOTP 配置失败：{e}"));
    }
    record(&state, admin.user_id, "disable_totp", "关闭两步验证".into()).await;
    Json(ApiResponse::success(()))
}

#[derive(Debug, Deserialize)]
pub struct IpAllowlistRequest {
    pub cidrs: Vec<String>,
}

/// PUT /admin/security/ip-allowlist
pub async fn update_ip_allowlist(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<IpAllowlistRequest>,
) -> Json<ApiResponse<Vec<String>>> {
    let cidrs = match sec::normalize_cidrs(&req.cidrs) {
        Ok(v) => v,
        Err(e) => return err(400, e),
    };
    if let Err(e) = sec::save_ip_allowlist(state.db.as_ref(), &cidrs).await {
        return err(500, format!("保存白名单失败：{e}"));
    }
    record(
        &state,
        admin.user_id,
        "update_ip_allowlist",
        if cidrs.is_empty() {
            "清空登录 IP 白名单".into()
        } else {
            format!("设置登录 IP 白名单：{} 条", cidrs.len())
        },
    )
    .await;
    Json(ApiResponse::success(cidrs))
}

#[derive(Debug, Deserialize)]
pub struct CreateApiTokenRequest {
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct CreateApiTokenResponse {
    pub token: String,
    pub record: sec::ApiTokenPublic,
}

/// POST /admin/security/api-tokens
pub async fn create_api_token(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<CreateApiTokenRequest>,
) -> Json<ApiResponse<CreateApiTokenResponse>> {
    let name = req.name.trim();
    if name.is_empty() {
        return err(400, "Token 名称不能为空");
    }
    if name.chars().count() > 64 {
        return err(400, "Token 名称最多 64 个字符");
    }
    let (token_record, token) =
        match sec::create_api_token(state.db.as_ref(), name, admin.user_id).await {
            Ok(v) => v,
            Err(e) => return err(500, format!("创建 API Token 失败：{e}")),
        };
    record(
        &state,
        admin.user_id,
        "create_api_token",
        format!("创建 API Token：{name}"),
    )
    .await;
    Json(ApiResponse::success(CreateApiTokenResponse {
        token,
        record: sec::ApiTokenPublic::from(&token_record),
    }))
}

/// DELETE /admin/security/api-tokens/{id}
pub async fn revoke_api_token(
    admin: AdminOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<ApiResponse<()>> {
    match sec::revoke_api_token(state.db.as_ref(), &id).await {
        Ok(false) => err(404, "API Token 不存在"),
        Ok(true) => {
            record(
                &state,
                admin.user_id,
                "revoke_api_token",
                format!("撤销 API Token {id}"),
            )
            .await;
            Json(ApiResponse::success(()))
        }
        Err(e) => err(500, format!("撤销 API Token 失败：{e}")),
    }
}

/// DELETE /admin/security/sessions/{id}
pub async fn revoke_session(
    admin: AdminOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<ApiResponse<()>> {
    match sec::revoke_session(state.db.as_ref(), &id).await {
        Ok(false) => err(404, "会话不存在或已失效"),
        Ok(true) => {
            record(
                &state,
                admin.user_id,
                "revoke_session",
                format!("撤销会话 {id}"),
            )
            .await;
            Json(ApiResponse::success(()))
        }
        Err(e) => err(500, format!("撤销会话失败：{e}")),
    }
}

/// POST /admin/security/sessions/revoke-all
pub async fn revoke_all_sessions(
    admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<()>> {
    match state.db.bump_token_version(admin.user_id).await {
        Ok(_) => {}
        Err(e) => return err(500, format!("撤销会话失败：{e}")),
    }
    if let Err(e) = sec::revoke_all_sessions(state.db.as_ref()).await {
        return err(500, format!("更新会话列表失败：{e}"));
    }
    record(
        &state,
        admin.user_id,
        "revoke_all_sessions",
        "强制下线全部会话".into(),
    )
    .await;
    Json(ApiResponse::success(()))
}
