//! v1.5.0: admin API for per-node traffic control + the node-side fetch.

use crate::api::middleware::AdminOnly;
use crate::api::node::extract_node_token;
use crate::api::AppState;
use crate::service::traffic_control::{self, TrafficControlOverview};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use relay_shared::protocol::{ApiResponse, NodeTrafficPolicy};
use serde::{Deserialize, Serialize};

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

// === v1.6.1: rule traffic thresholds + traffic CSV export ===

#[derive(Debug, Serialize)]
pub struct RuleThresholdView {
    pub rule_id: i64,
    pub rule_name: String,
    pub daily_bytes: i64,
    pub monthly_bytes: i64,
    pub used_today_bytes: i64,
    pub used_month_bytes: i64,
}

/// GET /api/v1/admin/traffic-alerts/rules
pub async fn list_rule_traffic_alerts(
    _admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<Vec<RuleThresholdView>>> {
    use crate::db::repo::ResourceScope;
    use crate::service::rule_ops;

    let rules = match state.db.list_rules(&ResourceScope::All).await {
        Ok(r) => r,
        Err(e) => {
            return Json(ApiResponse {
                code: 500,
                message: format!("读取规则失败：{e}"),
                data: None,
            })
        }
    };
    let now = chrono::Utc::now();
    let (day_from, day_to) = rule_ops::utc_day_window(now);
    let (month_from, month_to) = rule_ops::utc_month_window(now);
    let day_rows = state
        .db
        .query_rule_traffic_totals(&day_from, &day_to)
        .await
        .unwrap_or_default();
    let month_rows = state
        .db
        .query_rule_traffic_totals(&month_from, &month_to)
        .await
        .unwrap_or_default();
    let day: std::collections::HashMap<i64, i64> = day_rows
        .iter()
        .map(|r| (r.rule_id, r.real_upload.saturating_add(r.real_download)))
        .collect();
    let month: std::collections::HashMap<i64, i64> = month_rows
        .iter()
        .map(|r| (r.rule_id, r.real_upload.saturating_add(r.real_download)))
        .collect();
    let mut out = Vec::with_capacity(rules.len());
    for rule in rules {
        let th = rule_ops::load_threshold(state.db.as_ref(), rule.id).await;
        out.push(RuleThresholdView {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            daily_bytes: th.daily_bytes,
            monthly_bytes: th.monthly_bytes,
            used_today_bytes: *day.get(&rule.id).unwrap_or(&0),
            used_month_bytes: *month.get(&rule.id).unwrap_or(&0),
        });
    }
    Json(ApiResponse::success(out))
}

#[derive(Debug, Deserialize)]
pub struct RuleThresholdRequest {
    #[serde(default)]
    pub daily_bytes: i64,
    #[serde(default)]
    pub monthly_bytes: i64,
}

/// PUT /api/v1/admin/traffic-alerts/rules/{id}
pub async fn set_rule_traffic_alert(
    admin: AdminOnly,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<RuleThresholdRequest>,
) -> Json<ApiResponse<crate::service::rule_ops::RuleTrafficThreshold>> {
    use crate::db::repo::ResourceScope;
    use crate::service::rule_ops;

    let threshold = match (rule_ops::RuleTrafficThreshold {
        daily_bytes: req.daily_bytes,
        monthly_bytes: req.monthly_bytes,
    })
    .normalized()
    {
        Ok(t) => t,
        Err(e) => {
            return Json(ApiResponse {
                code: 400,
                message: e,
                data: None,
            })
        }
    };
    match state.db.find_rule_by_id(id, &ResourceScope::All).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Json(ApiResponse {
                code: 404,
                message: "规则不存在".into(),
                data: None,
            })
        }
        Err(e) => {
            return Json(ApiResponse {
                code: 500,
                message: format!("数据库错误：{e}"),
                data: None,
            })
        }
    }
    if let Err(e) = rule_ops::save_threshold(state.db.as_ref(), id, &threshold).await {
        return Json(ApiResponse {
            code: 500,
            message: format!("保存规则流量阈值失败：{e}"),
            data: None,
        });
    }
    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "set_rule_traffic_alert",
        "rule",
        id,
        &format!(
            "规则流量阈值：每日 {} 字节 / 每月 {} 字节",
            threshold.daily_bytes, threshold.monthly_bytes
        ),
    )
    .await;
    Json(ApiResponse::success(threshold))
}

fn csv_cell(raw: &str) -> String {
    let needs_quotes =
        raw.contains(',') || raw.contains('"') || raw.contains('\n') || raw.contains('\r');
    let escaped = raw.replace('"', "\"\"");
    if needs_quotes {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

#[derive(Debug, Deserialize)]
pub struct TrafficExportQuery {
    pub range: Option<String>,
}

/// GET /api/v1/admin/traffic/export?range=1d|7d|30d|90d — hourly traffic CSV.
pub async fn export_traffic_csv(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Query(q): Query<TrafficExportQuery>,
) -> Response {
    let days = match q.range.as_deref().unwrap_or("7d") {
        "1d" => 1,
        "7d" => 7,
        "30d" => 30,
        "90d" => 90,
        other => {
            return (
                StatusCode::BAD_REQUEST,
                format!("range 只能是 1d / 7d / 30d / 90d，收到：{other}"),
            )
                .into_response()
        }
    };
    let since = (chrono::Utc::now() - chrono::Duration::days(days))
        .format("%Y-%m-%d %H:00:00")
        .to_string();
    let buckets = match state
        .db
        .query_traffic_history(None, None, &since, false)
        .await
    {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("导出流量历史失败：{e}"),
            )
                .into_response()
        }
    };
    let mut csv = String::from("\u{feff}时间(UTC),分组ID,分组名称,上传字节,下载字节,计费字节\n");
    for b in &buckets {
        csv.push_str(&format!(
            "{},{},{},{},{},{}\n",
            csv_cell(&b.bucket),
            b.group_id,
            csv_cell(&b.group_name),
            b.real_upload,
            b.real_download,
            b.billed_total
        ));
    }
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"relay-panel-traffic.csv\""),
            ),
        ],
        csv,
    )
        .into_response()
}

// === v1.6.1: batch node control (pause / resume / restart over the WS channel) ===

#[derive(Debug, Deserialize)]
pub struct BatchNodeControlTarget {
    pub group_id: i64,
    pub node_id: String,
}

#[derive(Debug, Deserialize)]
pub struct BatchNodeControlRequest {
    /// "pause" | "resume" | "restart"
    pub action: String,
    pub targets: Vec<BatchNodeControlTarget>,
}

#[derive(Debug, Serialize)]
pub struct BatchNodeControlResult {
    pub group_id: i64,
    pub node_id: String,
    /// True when the command was delivered to a live WS connection.
    pub ok: bool,
}

#[derive(Debug, Serialize)]
pub struct BatchNodeControlResponse {
    pub results: Vec<BatchNodeControlResult>,
    pub succeeded: usize,
    pub failed: usize,
}

/// POST /api/v1/admin/nodes/batch-control
pub async fn batch_node_control(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<BatchNodeControlRequest>,
) -> Json<ApiResponse<BatchNodeControlResponse>> {
    let action = req.action.trim().to_ascii_lowercase();
    if !matches!(action.as_str(), "pause" | "resume" | "restart") {
        return Json(ApiResponse {
            code: 400,
            message: "action 只能是 pause / resume / restart".into(),
            data: None,
        });
    }
    if req.targets.is_empty() {
        return Json(ApiResponse {
            code: 400,
            message: "请至少指定一台节点".into(),
            data: None,
        });
    }
    let mut results = Vec::with_capacity(req.targets.len());
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for t in &req.targets {
        let msg = serde_json::json!({
            "type": "node_control",
            "action": action,
            "group_id": t.group_id,
            "node_id": t.node_id,
        })
        .to_string();
        let delivered = state
            .node_connections
            .send_node(t.group_id, &t.node_id, &msg)
            .await;
        let ok = delivered > 0;
        if ok {
            succeeded += 1;
        } else {
            failed += 1;
        }
        results.push(BatchNodeControlResult {
            group_id: t.group_id,
            node_id: t.node_id.clone(),
            ok,
        });
    }
    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "batch_node_control",
        "node",
        "batch",
        &format!(
            "批量节点操作 {}：{} 台成功，{} 台失败（离线/无 WS）",
            action, succeeded, failed
        ),
    )
    .await;
    Json(ApiResponse::success(BatchNodeControlResponse {
        results,
        succeeded,
        failed,
    }))
}
