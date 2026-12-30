//! v1.5.0: admin API for per-node traffic control + the node-side fetch.

use crate::api::middleware::AdminOnly;
use crate::api::node::extract_node_token;
use crate::api::AppState;
use crate::service::traffic_control::{self, TrafficControlOverview};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use relay_shared::protocol::{ApiResponse, NodeTrafficPolicy};

/// GET /api/v1/admin/traffic-control
pub async fn get_traffic_control(
    _admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<TrafficControlOverview>> {
    match traffic_control::list_nodes(state.db.as_ref()).await {
        Ok(nodes) => Json(ApiResponse::success(TrafficControlOverview { nodes })),
        Err(e) => Json(ApiResponse {
            code: 500,
            message: format!("读取节点流量控制配置失败：{e}"),
            data: None,
        }),
    }
}

/// PUT /api/v1/admin/traffic-control/{group_id}/{node_id}
pub async fn update_traffic_control(
    admin: AdminOnly,
    State(state): State<AppState>,
    Path((group_id, node_id)): Path<(i64, String)>,
    Json(policy): Json<NodeTrafficPolicy>,
) -> Json<ApiResponse<NodeTrafficPolicy>> {
    if node_id.trim().is_empty() {
        return Json(ApiResponse {
            code: 400,
            message: "旧版节点没有 node_id，无法单独设置流量控制，请先升级节点".into(),
            data: None,
        });
    }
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
    if let Err(e) =
        traffic_control::save_policy(state.db.as_ref(), group_id, &node_id, &policy).await
    {
        return Json(ApiResponse {
            code: 500,
            message: format!("保存节点流量控制配置失败：{e}"),
            data: None,
        });
    }
    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "update_node_traffic_policy",
        "node",
        format!("{group_id}:{node_id}"),
        &format!(
            "节点周期 {} / 口径 {} / 上限 {} 字节 / 动作 {}",
            policy.period, policy.count_mode, policy.limit_bytes, policy.action
        ),
    )
    .await;
    Json(ApiResponse::success(policy))
}

/// POST /api/v1/admin/traffic-control/{group_id}/{node_id}/reset
pub async fn reset_traffic_control(
    admin: AdminOnly,
    State(state): State<AppState>,
    Path((group_id, node_id)): Path<(i64, String)>,
) -> Json<ApiResponse<NodeTrafficPolicy>> {
    if node_id.trim().is_empty() {
        return Json(ApiResponse {
            code: 400,
            message: "旧版节点没有 node_id，无法重置流量计数".into(),
            data: None,
        });
    }
    match traffic_control::reset_node(state.db.as_ref(), group_id, &node_id).await {
        Ok(policy) => {
            crate::service::audit::record(
                &state,
                Some(admin.user_id),
                "reset_node_traffic_period",
                "node",
                format!("{group_id}:{node_id}"),
                "重置节点流量周期计数",
            )
            .await;
            Json(ApiResponse::success(policy))
        }
        Err(e) => Json(ApiResponse {
            code: 500,
            message: format!("重置节点流量周期失败：{e}"),
            data: None,
        }),
    }
}

/// GET /api/v1/node/traffic-policy — node-authenticated fetch of its own policy.
///
/// The node sends its group token (Authorization: Bearer …) and its stable
/// node id (X-Node-Id). Returns a disabled default when no policy is stored so
/// an untouched node never has to special-case a 404.
pub async fn get_node_traffic_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<ApiResponse<NodeTrafficPolicy>> {
    let Some(token) = extract_node_token(&headers) else {
        return Json(ApiResponse {
            code: 401,
            message: "missing node token".into(),
            data: None,
        });
    };
    let group = match state.db.find_by_token(&token).await {
        Ok(Some(g)) => g,
        Ok(None) => {
            return Json(ApiResponse {
                code: 403,
                message: "invalid node token".into(),
                data: None,
            })
        }
        Err(e) => {
            tracing::error!("get_node_traffic_policy: find_by_token failed: {e}");
            return Json(ApiResponse {
                code: 500,
                message: "database error".into(),
                data: None,
            });
        }
    };
    let node_id = headers
        .get("X-Node-Id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    let policy = traffic_control::load_policy(state.db.as_ref(), group.id, &node_id).await;
    Json(ApiResponse::success(policy))
}
