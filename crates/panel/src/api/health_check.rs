//! Admin API for panel-side health checks and node diagnostics.

use crate::api::middleware::AdminOnly;
use crate::api::AppState;
use crate::db::repo::ResourceScope;
use crate::service::health_check::{
    self, HealthCheckOverview, HealthCheckResult, HealthCheckTarget,
};
use axum::extract::{Path, State};
use axum::Json;
use relay_shared::protocol::ApiResponse;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct SaveHealthChecksRequest {
    pub targets: Vec<HealthCheckTarget>,
}

/// GET /api/v1/admin/health-checks
pub async fn get_health_checks(
    _admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<HealthCheckOverview>> {
    Json(ApiResponse::success(
        health_check::overview(state.db.as_ref()).await,
    ))
}

/// PUT /api/v1/admin/health-checks
pub async fn save_health_checks(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<SaveHealthChecksRequest>,
) -> Json<ApiResponse<Vec<HealthCheckTarget>>> {
    let targets = match health_check::normalize_targets(&req.targets) {
        Ok(v) => v,
        Err(e) => {
            return Json(ApiResponse {
                code: 400,
                message: e,
                data: None,
            })
        }
    };
    for target in &targets {
        if let Some(rule_id) = target.auto_restart_rule_id {
            match state.db.find_rule_by_id(rule_id, &ResourceScope::All).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return Json(ApiResponse {
                        code: 400,
                        message: format!("自动重启规则 #{rule_id} 不存在"),
                        data: None,
                    })
                }
                Err(e) => {
                    return Json(ApiResponse {
                        code: 500,
                        message: format!("检查规则失败：{e}"),
                        data: None,
                    })
                }
            }
        }
    }
    if let Err(e) = health_check::save_targets(state.db.as_ref(), &targets).await {
        return Json(ApiResponse {
            code: 500,
            message: format!("保存健康检查配置失败：{e}"),
            data: None,
        });
    }
    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "update_health_checks",
        "settings",
        "health",
        &format!("保存 {} 个健康检查目标", targets.len()),
    )
    .await;
    Json(ApiResponse::success(targets))
}

/// POST /api/v1/admin/health-checks/{id}/run
pub async fn run_health_check(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Json<ApiResponse<HealthCheckResult>> {
    let targets = health_check::load_targets(state.db.as_ref()).await;
    let Some(target) = targets.into_iter().find(|t| t.id == id) else {
        return Json(ApiResponse {
            code: 404,
            message: "健康检查目标不存在".into(),
            data: None,
        });
    };
    match health_check::run_target_now(&state, &target).await {
        Ok(result) => Json(ApiResponse::success(result)),
        Err(e) => Json(ApiResponse {
            code: 500,
            message: format!("执行健康检查失败：{e}"),
            data: None,
        }),
    }
}
