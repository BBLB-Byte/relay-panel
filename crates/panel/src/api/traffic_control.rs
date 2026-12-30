//! Admin API for the panel-wide traffic cap.

use crate::api::middleware::AdminOnly;
use crate::api::AppState;
use crate::service::traffic_control::{self, TrafficControlView, TrafficPolicy};
use axum::extract::State;
use axum::Json;
use relay_shared::protocol::ApiResponse;

/// GET /api/v1/admin/traffic-control
pub async fn get_traffic_control(
    _admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<TrafficControlView>> {
    match traffic_control::get_view(state.db.as_ref()).await {
        Ok(view) => Json(ApiResponse::success(view)),
        Err(e) => Json(ApiResponse {
            code: 500,
            message: format!("读取流量控制配置失败：{e}"),
            data: None,
        }),
    }
}

/// PUT /api/v1/admin/traffic-control
pub async fn update_traffic_control(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(policy): Json<TrafficPolicy>,
) -> Json<ApiResponse<TrafficPolicy>> {
    let policy = match policy.normalized() {
        Ok(p) => p,
        Err(e) => {
            return Json(ApiResponse {
                code: 400,
                message: e,
                data: None,
            })
        }
    };
    if let Err(e) = traffic_control::save_policy(state.db.as_ref(), &policy).await {
        return Json(ApiResponse {
            code: 500,
            message: format!("保存流量控制配置失败：{e}"),
            data: None,
        });
    }
    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "update_traffic_policy",
        "panel",
        "traffic",
        &format!(
            "全局周期 {} / 上限 {} 字节 / 动作 {}",
            policy.period, policy.limit_bytes, policy.action
        ),
    )
    .await;
    Json(ApiResponse::success(policy))
}

/// POST /api/v1/admin/traffic-control/reset
pub async fn reset_traffic_control(
    admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<()>> {
    if let Err(e) = traffic_control::reset_usage(state.db.as_ref()).await {
        return Json(ApiResponse {
            code: 500,
            message: format!("重置流量周期失败：{e}"),
            data: None,
        });
    }
    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "reset_traffic_period",
        "panel",
        "traffic",
        "重置全局面板流量周期计数",
    )
    .await;
    Json(ApiResponse::success(()))
}
