use super::{err, UserSelf};
use crate::api::auth_throttle::{run_bcrypt, AttemptLimiter};
use crate::api::middleware::AuthUser;
use crate::api::AppState;
use crate::db::error::DbError;
use crate::service::password::{
    hash_password, validate_password, verify_password, PasswordValidationError,
};
use crate::service::users::validate_username;
use axum::{extract::State, Json};
use once_cell::sync::Lazy;
use relay_shared::protocol::ApiResponse;
use std::time::Duration;

/// 5 password-change attempts per user per minute. Each costs a bcrypt-12
/// check even when the current password is wrong.
static CHANGE_PASSWORD_LIMITER: Lazy<AttemptLimiter<i64>> =
    Lazy::new(|| AttemptLimiter::new(5, Duration::from_secs(60), 10_000));

fn busy<T: serde::Serialize>() -> Json<ApiResponse<T>> {
    Json(err(429, "服务器繁忙，请稍后再试"))
}

#[derive(Debug, serde::Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct ChangeUsernameRequest {
    pub username: String,
}

/// GET /user/me — the calling user's own account info (no password hash).
/// Any authenticated user can read their own row. The response is the
/// [`UserSelf`] projection, which deliberately omits the password column.
pub async fn get_me(user: AuthUser, State(state): State<AppState>) -> Json<ApiResponse<UserSelf>> {
    // Load the user row first — everything else depends on it.
    let u = match crate::db::repo::UserRepository::find_by_id(state.db.as_ref(), user.user_id).await
    {
        Ok(Some(u)) => u,
        Ok(None) => {
            return Json(ApiResponse {
                code: 404,
                message: "用户不存在".into(),
                data: None,
            })
        }
        Err(e) => {
            tracing::error!("get_me {}: find_by_id failed: {}", user.user_id, e);
            return Json(ApiResponse {
                code: 500,
                message: "数据库错误".into(),
                data: None,
            });
        }
    };

    // Resolve the rule count. A DB error is not swallowed — a failed count
    // returns 500 rather than masquerading as "0 rules".
    let current_rules = match state.db.count_by_uid(user.user_id).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(
                "get_me {}: account projection query failed: {}",
                user.user_id,
                e
            );
            return Json(ApiResponse {
                code: 500,
                message: "数据库错误".into(),
                data: None,
            });
        }
    };

    // v1.0.8: resolve which lines this user can use, for the account page's
    // "可用线路" row. Admins and all_device_groups users are unrestricted
    // (all_groups=true, nothing to enumerate); everyone else gets the names of
    // their explicitly authorized groups.
    let (all_groups, available_groups) = if u.admin {
        (true, Vec::new())
    } else {
        match state.db.is_user_restricted(user.user_id).await {
            Ok(false) => (true, Vec::new()),
            Ok(true) => {
                let ids = match state.db.authorized_device_group_ids(user.user_id).await {
                    Ok(ids) => ids,
                    Err(e) => {
                        tracing::error!(
                            "get_me {}: authorized_device_group_ids failed: {}",
                            user.user_id,
                            e
                        );
                        return Json(ApiResponse {
                            code: 500,
                            message: "数据库错误".into(),
                            data: None,
                        });
                    }
                };
                match state.db.list_group_names_by_ids(&ids).await {
                    Ok(names) => (false, names),
                    Err(e) => {
                        tracing::error!(
                            "get_me {}: list_group_names_by_ids failed: {}",
                            user.user_id,
                            e
                        );
                        return Json(ApiResponse {
                            code: 500,
                            message: "数据库错误".into(),
                            data: None,
                        });
                    }
                }
            }
            Err(e) => {
                tracing::error!("get_me {}: is_user_restricted failed: {}", user.user_id, e);
                return Json(ApiResponse {
                    code: 500,
                    message: "数据库错误".into(),
                    data: None,
                });
            }
        }
    };

    Json(ApiResponse::success(UserSelf {
        id: u.id,
        username: u.username,
        admin: u.admin,
        max_rules: u.max_rules,
        current_rules,
        traffic_used: u.traffic_used,
        traffic_limit: u.traffic_limit,
        registered_at: u.created_at,
        must_change_password: u.must_change_password,
        suspended: u.suspended,
        all_groups,
        available_groups,
    }))
}

/// Change the calling user's own username.
pub async fn change_username(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ChangeUsernameRequest>,
) -> Json<ApiResponse<()>> {
    let username = req.username.trim();
    if !validate_username(username) {
        return Json(err(400, "用户名只能包含字母、数字、下划线，长度 1-64"));
    }

    match state.db.update_own_username(user.user_id, username).await {
        Ok(0) => Json(err(404, "用户不存在")),
        Ok(_) => {
            tracing::info!("user {} changed their username", user.user_id);
            Json(ApiResponse::success(()))
        }
        Err(DbError::UniqueViolation) => Json(err(409, "用户名已存在")),
        Err(e) => {
            tracing::error!(
                "change_username {}: update_own_username failed: {}",
                user.user_id,
                e
            );
            Json(err(500, "数据库错误"))
        }
    }
}

/// Change the calling user's own password. Requires the current password to
/// be supplied (re-authentication) so a stolen JWT alone can't change it.
/// Any authenticated user can change their own password — not just admins.
pub async fn change_password(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ChangePasswordRequest>,
) -> Json<ApiResponse<()>> {
    // Unified password policy: 8..=72 UTF-8 bytes (bcrypt limit).
    if let Err(e) = validate_password(&req.new_password) {
        return Json(err(
            400,
            match e {
                PasswordValidationError::TooShort => "New password must be at least 8 characters",
                PasswordValidationError::TooLong => "New password must be at most 72 bytes",
            },
        ));
    }

    // Fetch the user's current password hash
    let current_hash = match state.db.find_password_by_id(user.user_id).await {
        Ok(Some(h)) => h,
        Ok(None) => return Json(err(404, "用户不存在")),
        Err(e) => {
            tracing::error!(
                "change_password {}: find_password_by_id failed: {}",
                user.user_id,
                e
            );
            return Json(err(500, "数据库错误"));
        }
    };

    if CHANGE_PASSWORD_LIMITER.hit(&user.user_id) {
        return Json(err(429, "尝试次数过多，请一分钟后再试"));
    }

    // Verify current password (blocking pool, under the global bcrypt permits)
    let current_password = req.current_password.clone();
    match run_bcrypt(move || verify_password(&current_password, &current_hash)).await {
        None => return busy(),
        Some(false) => return Json(err(401, "Current password is incorrect")),
        Some(true) => {}
    }

    // Hash and update
    let new_password = req.new_password.clone();
    let new_hash = match run_bcrypt(move || hash_password(&new_password)).await {
        None => return busy(),
        Some(Ok(h)) => h,
        Some(Err(e)) => return Json(err(500, format!("Failed to hash password: {}", e))),
    };

    // change_own_password atomically bumps token_version (revoking ALL of this
    // user's sessions, including the current one — the frontend then re-logs in)
    // and clears must_change_password.
    match state.db.change_own_password(user.user_id, &new_hash).await {
        Ok(_) => {
            tracing::info!(
                "user {} changed their password (sessions revoked)",
                user.user_id
            );
            Json(ApiResponse::success(()))
        }
        Err(e) => {
            tracing::error!(
                "change_password {}: change_own_password failed: {}",
                user.user_id,
                e
            );
            Json(err(500, "数据库错误"))
        }
    }
}
