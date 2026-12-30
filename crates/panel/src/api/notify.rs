//! v1.2.0: notification settings API.
//!
//! Credentials follow a write-only convention: they go IN through PUT, and the
//! GET never returns them (only a boolean saying one is stored). An omitted /
//! empty credential on PUT means "keep what's there", so the UI can render a
//! masked field and submit the form without wiping the secret it never saw.

use axum::extract::State;
use axum::Json;
use relay_shared::protocol::ApiResponse;
use serde::{Deserialize, Serialize};

use crate::api::middleware::AdminOnly;
use crate::api::AppState;
use crate::service::notify::{
    self, DeliveryLogEntry, NotifyConfig, NotifyConfigPublic, MAX_DAILY_TRAFFIC_UTC_OFFSET,
    MIN_DAILY_TRAFFIC_UTC_OFFSET, MIN_OFFLINE_ALERT_SECS,
};

fn err<T: Serialize>(code: i32, msg: &str) -> ApiResponse<T> {
    ApiResponse {
        code,
        message: msg.into(),
        data: None,
    }
}

async fn load(state: &AppState) -> NotifyConfig {
    let raw = state.db.get(notify::NOTIFY_CONFIG_KEY).await.ok().flatten();
    NotifyConfig::from_json(raw.as_deref())
}

/// GET /api/v1/admin/settings/notify
pub async fn get_notify_settings(
    _admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<NotifyConfigPublic>> {
    let cfg = load(&state).await;
    Json(ApiResponse::success(NotifyConfigPublic::from(&cfg)))
}

/// GET /api/v1/admin/settings/notify/history
///
/// Recent per-channel outcomes are deliberately separate from the audit log:
/// audit proves an admin changed configuration, while this answers whether an
/// actual outage notification made it to each configured destination.
pub async fn get_notify_history(
    _admin: AdminOnly,
    State(state): State<AppState>,
) -> Json<ApiResponse<Vec<DeliveryLogRow>>> {
    // An entry records the node as `{group}:{node}`; its label, if it has one
    // now, says which machine that was.
    let labels = crate::service::node_labels::visible_labels(&state, true).await;
    let rows = notify::list_history(state.db.as_ref())
        .await
        .into_iter()
        .map(|entry| DeliveryLogRow {
            node_label: entry
                .node_key
                .as_deref()
                .and_then(|k| labels.get(k))
                .cloned(),
            entry,
        })
        .collect();
    Json(ApiResponse::success(rows))
}

/// A delivery-log entry plus the label the node it was about has today.
#[derive(Debug, Serialize)]
pub struct DeliveryLogRow {
    #[serde(flatten)]
    pub entry: DeliveryLogEntry,
    pub node_label: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateNotifyRequest {
    pub enabled: bool,
    pub notify_offline: bool,
    pub offline_alert_secs: i64,
    pub notify_recovery: bool,
    pub notify_version_outdated: bool,
    pub repeat_alert_minutes: i64,
    /// Daily per-rule traffic digest at local midnight. Opt-in.
    #[serde(default)]
    pub notify_daily_traffic: bool,
    /// UTC offset (hours) for that midnight. Optional so an older client that
    /// does not send it keeps the stored value instead of resetting to 0.
    #[serde(default)]
    pub daily_traffic_utc_offset: Option<i64>,
    pub telegram_enabled: bool,
    pub telegram_chat_id: String,
    /// Empty / omitted = keep the stored token. The UI shows a masked field and
    /// never receives the real value, so it cannot echo it back.
    #[serde(default)]
    pub telegram_bot_token: Option<String>,
    #[serde(default)]
    pub clear_telegram_bot_token: bool,
    // v1.6.0 告警中心：可选字段，缺省时保留已存值（兼容旧前端）。
    #[serde(default)]
    pub notify_health_failure: Option<bool>,
    #[serde(default)]
    pub notify_traffic_limit: Option<bool>,
    #[serde(default)]
    pub notify_resource: Option<bool>,
    #[serde(default)]
    pub resource_cpu_percent: Option<f64>,
    #[serde(default)]
    pub resource_mem_percent: Option<f64>,
    #[serde(default)]
    pub resource_connections: Option<u32>,
    #[serde(default)]
    pub alert_silence_minutes: Option<i64>,
    #[serde(default)]
    pub alert_maintenance_until: Option<String>,
    #[serde(default)]
    pub min_alert_level: Option<String>,
}

/// PUT /api/v1/admin/settings/notify
pub async fn update_notify_settings(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<UpdateNotifyRequest>,
) -> Json<ApiResponse<NotifyConfigPublic>> {
    if req.offline_alert_secs < MIN_OFFLINE_ALERT_SECS {
        return Json(err(
            400,
            &format!("离线告警阈值最小 {MIN_OFFLINE_ALERT_SECS} 秒"),
        ));
    }
    if req.repeat_alert_minutes < 0 {
        return Json(err(400, "持续离线提醒间隔不能小于 0"));
    }
    let existing = load(&state).await;
    let daily_traffic_utc_offset = req
        .daily_traffic_utc_offset
        .unwrap_or(existing.daily_traffic_utc_offset);
    if !(MIN_DAILY_TRAFFIC_UTC_OFFSET..=MAX_DAILY_TRAFFIC_UTC_OFFSET)
        .contains(&daily_traffic_utc_offset)
    {
        return Json(err(
            400,
            &format!(
                "每日流量报表的时区偏移必须在 {MIN_DAILY_TRAFFIC_UTC_OFFSET} 到 {MAX_DAILY_TRAFFIC_UTC_OFFSET} 小时之间"
            ),
        ));
    }

    // Keep-if-empty: the browser was never given these values, so an empty
    // field means "unchanged", not "clear it". Clearing is done by disabling
    // the channel, not by blanking a field the user cannot see.
    let telegram_bot_token = if req.clear_telegram_bot_token {
        String::new()
    } else {
        match req.telegram_bot_token {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => existing.telegram_bot_token.clone(),
        }
    };
    // Refuse to enable Telegram when its required fields are blank.
    if req.telegram_enabled
        && (req.telegram_chat_id.trim().is_empty() || telegram_bot_token.is_empty())
    {
        return Json(err(400, "启用 Telegram 需要填写 Bot Token 和 Chat ID"));
    }

    // v1.6.0 告警中心字段：缺省回落已存值并校验范围。
    let resource_cpu_percent = req
        .resource_cpu_percent
        .unwrap_or(existing.resource_cpu_percent);
    let resource_mem_percent = req
        .resource_mem_percent
        .unwrap_or(existing.resource_mem_percent);
    if !(0.0..=100.0).contains(&resource_cpu_percent)
        || !(0.0..=100.0).contains(&resource_mem_percent)
    {
        return Json(err(400, "资源预警阈值必须在 0 到 100 之间（0 表示关闭）"));
    }
    let alert_silence_minutes = req
        .alert_silence_minutes
        .unwrap_or(existing.alert_silence_minutes);
    if alert_silence_minutes < 0 {
        return Json(err(400, "告警静默时间不能小于 0 分钟"));
    }
    let alert_maintenance_until = req
        .alert_maintenance_until
        .map(|v| v.trim().to_string())
        .unwrap_or_else(|| existing.alert_maintenance_until.clone());
    if !alert_maintenance_until.is_empty()
        && chrono::DateTime::parse_from_rfc3339(&alert_maintenance_until).is_err()
    {
        return Json(err(
            400,
            "维护窗口截止时间必须是 RFC3339 格式（例如 2026-12-31T23:00:00+08:00），留空表示关闭",
        ));
    }
    let min_alert_level = req
        .min_alert_level
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_else(|| existing.min_alert_level.clone());
    if !matches!(min_alert_level.as_str(), "info" | "warning" | "critical") {
        return Json(err(400, "最低通知级别只能是 info / warning / critical"));
    }

    let cfg = NotifyConfig {
        enabled: req.enabled,
        notify_offline: req.notify_offline,
        offline_alert_secs: req.offline_alert_secs,
        notify_recovery: req.notify_recovery,
        notify_version_outdated: req.notify_version_outdated,
        repeat_alert_minutes: req.repeat_alert_minutes,
        notify_daily_traffic: req.notify_daily_traffic,
        daily_traffic_utc_offset,
        notify_health_failure: req
            .notify_health_failure
            .unwrap_or(existing.notify_health_failure),
        notify_traffic_limit: req
            .notify_traffic_limit
            .unwrap_or(existing.notify_traffic_limit),
        notify_resource: req.notify_resource.unwrap_or(existing.notify_resource),
        resource_cpu_percent,
        resource_mem_percent,
        resource_connections: req
            .resource_connections
            .unwrap_or(existing.resource_connections),
        alert_silence_minutes,
        alert_maintenance_until,
        min_alert_level,
        telegram_enabled: req.telegram_enabled,
        telegram_bot_token,
        telegram_chat_id: req.telegram_chat_id.trim().to_string(),
    };

    let json = match serde_json::to_string(&cfg) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("update_notify_settings: serialize failed: {}", e);
            return Json(err(500, "配置序列化失败"));
        }
    };
    if let Err(e) = state.db.set(notify::NOTIFY_CONFIG_KEY, &json).await {
        tracing::error!("update_notify_settings: save failed: {}", e);
        return Json(err(500, "数据库错误"));
    }
    tracing::info!(
        action = "update_notify_settings",
        enabled = cfg.enabled,
        telegram = cfg.telegram_enabled,
        "notification settings updated"
    );
    // Record whether the channel is on, never the bot token that this very
    // handler just took care not to leak back to the browser.
    crate::service::audit::record(
        &state,
        Some(_admin.user_id),
        "update_notify_settings",
        "settings",
        "notify",
        &format!(
            "总开关 {} / Telegram {}",
            if cfg.enabled { "开" } else { "关" },
            if cfg.telegram_enabled { "开" } else { "关" },
        ),
    )
    .await;
    Json(ApiResponse::success(NotifyConfigPublic::from(&cfg)))
}

#[derive(Debug, Deserialize)]
pub struct TestNotifyRequest {
    /// Only "telegram" is supported.
    pub channel: String,
}

#[derive(Debug, Serialize)]
pub struct TestNotifyResponse {
    pub ok: bool,
    /// The failure reason verbatim from the provider when ok = false.
    pub detail: String,
}

/// POST /api/v1/admin/settings/notify/test
///
/// Sends a real message using the stored config. This exists because
/// notification config is the classic write-and-forget setting: a typo in a
/// chat id is invisible until the night something breaks.
///
/// It deliberately ignores the `enabled` master switch — you test before
/// turning it on, not after.
pub async fn test_notify(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<TestNotifyRequest>,
) -> Json<ApiResponse<TestNotifyResponse>> {
    let cfg = load(&state).await;
    let text = "✅ RelayPanel 测试消息\n\n如果你收到这条消息，说明通知配置正确。";

    let (result, report) = match req.channel.as_str() {
        "telegram" => {
            let result = notify::send_telegram(&cfg, text).await;
            let report = notify::SendReport {
                telegram: Some(result.clone()),
            };
            (result, report)
        }
        other => {
            return Json(err(400, &format!("未知的通知渠道: {other}")));
        }
    };
    notify::record_report(state.db.as_ref(), "test", None, &report).await;

    match result {
        Ok(()) => {
            tracing::info!(action = "test_notify", channel = %req.channel, "test message sent");
            Json(ApiResponse::success(TestNotifyResponse {
                ok: true,
                detail: String::new(),
            }))
        }
        Err(detail) => {
            // 200 with ok=false, not an HTTP error: the REQUEST succeeded, the
            // delivery didn't, and the UI needs the provider's own words to be
            // able to fix it.
            tracing::warn!(action = "test_notify", channel = %req.channel, %detail, "test failed");
            Json(ApiResponse::success(TestNotifyResponse {
                ok: false,
                detail,
            }))
        }
    }
}
