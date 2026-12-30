//! v1.2.0: outbound notifications (Telegram).
//!
//! Config lives in the generic `kvs` table under one JSON key. Storing JSON in
//! kvs is the same pattern `node_status:*` already uses, and it means adding a
//! field later needs no migration.
//!
//! ## Credentials
//!
//! The bot token is stored in PLAINTEXT, like every other secret in this
//! schema (node tokens, the JWT secret's fallback). That is a
//! deliberate call, not an oversight: anyone who can read this database already
//! has the node tokens, i.e. full control of the forwarding fleet — encrypting
//! one field while the keys sit on the same host would be security theatre. The
//! API never returns them (see `NotifyConfigPublic`), so they cannot leak
//! through the panel UI.

use serde::{Deserialize, Serialize};

use crate::db::repo::KvsRepository;

/// kvs key holding the JSON config.
pub const NOTIFY_CONFIG_KEY: &str = "notify:config";
/// Prefix for the newest per-channel notification delivery outcomes.
pub const NOTIFY_HISTORY_PREFIX: &str = "notify:history:";
/// Keep the history useful without allowing a noisy channel to grow KVS forever.
pub const NOTIFY_HISTORY_LIMIT: usize = 100;

/// How long a node must be continuously offline before an alert fires.
///
/// NOT the same as `NODE_ONLINE_WINDOW_SECS` (30s), which decides whether the
/// UI paints a node green. A node that misses two status reports over a flaky
/// link is "offline" for the UI and perfectly healthy for alerting purposes;
/// firing at 30s would page the operator every time a packet dropped. Three
/// minutes means roughly six missed reports — sustained, not a blip.
pub const DEFAULT_OFFLINE_ALERT_SECS: i64 = 180;

/// Floor for the configured threshold. Below this the alerts are noise, and
/// noisy alerts get muted, which is worse than no alerts.
pub const MIN_OFFLINE_ALERT_SECS: i64 = 60;

/// Default UTC offset (hours) for the daily traffic report's "midnight":
/// UTC+8 = Beijing time, so the report goes out at 00:00 China time by default.
pub const DEFAULT_DAILY_TRAFFIC_UTC_OFFSET: i64 = 8;

/// Allowed range for the daily report's UTC offset: UTC-12 .. UTC+14.
pub const MIN_DAILY_TRAFFIC_UTC_OFFSET: i64 = -12;
pub const MAX_DAILY_TRAFFIC_UTC_OFFSET: i64 = 14;

/// The alert floor MUST stay above the UI's online window, or an alert could
/// fire for a node the status page still paints green — the operator would be
/// told something is down while looking at evidence that it isn't.
///
/// Checked at COMPILE time: a runtime assert comparing two constants is
/// something clippy (rightly) rejects, and this way lowering either constant
/// fails the build rather than a test run.
const _: () = assert!(MIN_OFFLINE_ALERT_SECS > crate::api::stats::NODE_ONLINE_WINDOW_SECS);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    /// Master switch. Off = the scheduler still tracks state but sends nothing.
    pub enabled: bool,
    /// The old notification page always sent the first offline alert. This is
    /// explicitly defaulted to true so adding selectable events does not stop
    /// alerts for installations with a pre-v1.2.6 JSON blob.
    #[serde(default = "default_notify_offline")]
    pub notify_offline: bool,
    /// Seconds a node must stay offline before alerting.
    pub offline_alert_secs: i64,
    /// Also send when a node comes back. On by default — an alert you can't
    /// clear is an alert you learn to ignore.
    pub notify_recovery: bool,
    /// Notify once when a node's parseable binary version is behind the latest
    /// node release. Off by default: release cadence is a policy decision.
    pub notify_version_outdated: bool,
    /// Minutes between reminders for a continuing outage. Zero preserves the
    /// prior behaviour: one offline alert, then silence until recovery.
    pub repeat_alert_minutes: i64,
    /// Send a daily per-rule traffic digest every midnight (local to
    /// `daily_traffic_utc_offset`). Off by default — an opt-in report.
    pub notify_daily_traffic: bool,
    /// UTC offset in hours used for the digest's "midnight" (and for the
    /// day boundary). Default 8 = UTC+8 (Beijing time). Clamped to -12..=14.
    pub daily_traffic_utc_offset: i64,

    // ── v1.6.0 告警中心 ──
    /// 健康检查连续失败达到阈值时通知。
    #[serde(default = "default_true")]
    pub notify_health_failure: bool,
    /// 节点流量超过节点级流量控制上限时通知。
    #[serde(default = "default_true")]
    pub notify_traffic_limit: bool,
    /// 资源阈值预警（CPU / 内存 / 连接数）。
    #[serde(default)]
    pub notify_resource: bool,
    /// CPU 预警阈值（百分比，0 = 关闭该子项）。默认 90。
    #[serde(default = "default_resource_cpu")]
    pub resource_cpu_percent: f64,
    /// 内存预警阈值（百分比，0 = 关闭该子项）。默认 90。
    #[serde(default = "default_resource_mem")]
    pub resource_mem_percent: f64,
    /// 连接数预警阈值（0 = 关闭该子项）。
    #[serde(default)]
    pub resource_connections: u32,
    /// 同一告警两次通知的最短间隔分钟数（0 = 只在状态变化时通知一次）。
    #[serde(default)]
    pub alert_silence_minutes: i64,
    /// 维护窗口截止时间（RFC3339，空 = 无）。窗口内不发送新的故障告警，恢复通知仍发。
    #[serde(default)]
    pub alert_maintenance_until: String,
    /// 最低通知级别：info / warning / critical。
    #[serde(default = "default_min_alert_level")]
    pub min_alert_level: String,

    // ── Telegram ──
    pub telegram_enabled: bool,
    pub telegram_bot_token: String,
    pub telegram_chat_id: String,
}

fn default_notify_offline() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn default_resource_cpu() -> f64 {
    90.0
}

fn default_resource_mem() -> f64 {
    90.0
}

fn default_min_alert_level() -> String {
    "info".into()
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            notify_offline: true,
            offline_alert_secs: DEFAULT_OFFLINE_ALERT_SECS,
            notify_recovery: false,
            notify_version_outdated: false,
            repeat_alert_minutes: 0,
            notify_daily_traffic: false,
            daily_traffic_utc_offset: DEFAULT_DAILY_TRAFFIC_UTC_OFFSET,
            notify_health_failure: true,
            notify_traffic_limit: true,
            notify_resource: false,
            resource_cpu_percent: 90.0,
            resource_mem_percent: 90.0,
            resource_connections: 0,
            alert_silence_minutes: 0,
            alert_maintenance_until: String::new(),
            min_alert_level: "info".into(),
            telegram_enabled: false,
            telegram_bot_token: String::new(),
            telegram_chat_id: String::new(),
        }
    }
}

impl NotifyConfig {
    /// Parse from the stored JSON, falling back to defaults on absent/corrupt
    /// data — a broken config must not take the panel down, it just means no
    /// notifications until someone fixes it.
    pub fn from_json(raw: Option<&str>) -> Self {
        let mut cfg: Self = raw
            .and_then(|r| serde_json::from_str(r).ok())
            .unwrap_or_default();
        if cfg.offline_alert_secs <= 0 {
            cfg.offline_alert_secs = DEFAULT_OFFLINE_ALERT_SECS;
        }
        if !(MIN_DAILY_TRAFFIC_UTC_OFFSET..=MAX_DAILY_TRAFFIC_UTC_OFFSET)
            .contains(&cfg.daily_traffic_utc_offset)
        {
            cfg.daily_traffic_utc_offset = DEFAULT_DAILY_TRAFFIC_UTC_OFFSET;
        }
        // v1.6.0: keep the alert-policy fields sane.
        if !cfg.resource_cpu_percent.is_finite() {
            cfg.resource_cpu_percent = 90.0;
        }
        cfg.resource_cpu_percent = cfg.resource_cpu_percent.clamp(0.0, 100.0);
        if !cfg.resource_mem_percent.is_finite() {
            cfg.resource_mem_percent = 90.0;
        }
        cfg.resource_mem_percent = cfg.resource_mem_percent.clamp(0.0, 100.0);
        cfg.alert_silence_minutes = cfg.alert_silence_minutes.max(0);
        cfg.min_alert_level = match cfg.min_alert_level.trim().to_ascii_lowercase().as_str() {
            "warning" => "warning".into(),
            "critical" => "critical".into(),
            _ => "info".into(),
        };
        cfg
    }

    /// Effective alert threshold, clamped to the floor.
    pub fn alert_after(&self) -> i64 {
        self.offline_alert_secs.max(MIN_OFFLINE_ALERT_SECS)
    }

    pub fn any_channel_enabled(&self) -> bool {
        self.enabled && self.telegram_enabled
    }
}

/// The config as returned by the API: credentials are replaced with a boolean
/// "is one set?" so the UI can show a filled state without ever receiving the
/// secret. A round-trip through the browser must not be able to exfiltrate it.
#[derive(Debug, Clone, Serialize)]
pub struct NotifyConfigPublic {
    pub enabled: bool,
    pub notify_offline: bool,
    pub offline_alert_secs: i64,
    pub notify_recovery: bool,
    pub notify_version_outdated: bool,
    pub repeat_alert_minutes: i64,
    pub notify_daily_traffic: bool,
    pub daily_traffic_utc_offset: i64,
    pub notify_health_failure: bool,
    pub notify_traffic_limit: bool,
    pub notify_resource: bool,
    pub resource_cpu_percent: f64,
    pub resource_mem_percent: f64,
    pub resource_connections: u32,
    pub alert_silence_minutes: i64,
    pub alert_maintenance_until: String,
    pub min_alert_level: String,
    pub telegram_enabled: bool,
    pub telegram_chat_id: String,
    /// True when a token is stored. The token itself is never sent.
    pub telegram_bot_token_set: bool,
}

impl From<&NotifyConfig> for NotifyConfigPublic {
    fn from(c: &NotifyConfig) -> Self {
        Self {
            enabled: c.enabled,
            notify_offline: c.notify_offline,
            offline_alert_secs: c.alert_after(),
            notify_recovery: c.notify_recovery,
            notify_version_outdated: c.notify_version_outdated,
            repeat_alert_minutes: c.repeat_alert_minutes.max(0),
            notify_daily_traffic: c.notify_daily_traffic,
            daily_traffic_utc_offset: c
                .daily_traffic_utc_offset
                .clamp(MIN_DAILY_TRAFFIC_UTC_OFFSET, MAX_DAILY_TRAFFIC_UTC_OFFSET),
            notify_health_failure: c.notify_health_failure,
            notify_traffic_limit: c.notify_traffic_limit,
            notify_resource: c.notify_resource,
            resource_cpu_percent: c.resource_cpu_percent.clamp(0.0, 100.0),
            resource_mem_percent: c.resource_mem_percent.clamp(0.0, 100.0),
            resource_connections: c.resource_connections,
            alert_silence_minutes: c.alert_silence_minutes.max(0),
            alert_maintenance_until: c.alert_maintenance_until.clone(),
            min_alert_level: c.min_alert_level.clone(),
            telegram_enabled: c.telegram_enabled,
            telegram_chat_id: c.telegram_chat_id.clone(),
            telegram_bot_token_set: !c.telegram_bot_token.is_empty(),
        }
    }
}

/// A single channel outcome for the notification delivery history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryLogEntry {
    pub id: String,
    pub created_at: String,
    pub event: String,
    pub channel: String,
    pub status: String,
    pub node_key: Option<String>,
    pub detail: String,
}

impl DeliveryLogEntry {
    #[cfg(test)]
    fn sent(created_at: &str, event: &str, channel: &str, node_key: Option<&str>) -> Self {
        Self {
            id: format!("{created_at}-{channel}"),
            created_at: created_at.to_string(),
            event: event.to_string(),
            channel: channel.to_string(),
            status: "sent".to_string(),
            node_key: node_key.map(str::to_string),
            detail: String::new(),
        }
    }
}

/// Sort newest first and cap a history collection. Kept pure for regression
/// testing and shared by list/prune paths.
fn newest_history(mut entries: Vec<DeliveryLogEntry>, cap: usize) -> Vec<DeliveryLogEntry> {
    entries.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    entries.truncate(cap);
    entries
}

async fn load_history_with_keys<R: KvsRepository + ?Sized>(
    db: &R,
) -> Vec<(String, DeliveryLogEntry)> {
    let Ok(rows) = db.scan_prefix(NOTIFY_HISTORY_PREFIX).await else {
        return Vec::new();
    };
    let mut entries = rows
        .into_iter()
        .filter_map(|(key, raw)| {
            serde_json::from_str::<DeliveryLogEntry>(&raw)
                .ok()
                .map(|v| (key, v))
        })
        .collect::<Vec<_>>();
    entries.sort_by(|(_, a), (_, b)| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    entries
}

/// Return newest delivery results for the notification settings page.
pub async fn list_history<R: KvsRepository + ?Sized>(db: &R) -> Vec<DeliveryLogEntry> {
    newest_history(
        load_history_with_keys(db)
            .await
            .into_iter()
            .map(|(_, entry)| entry)
            .collect(),
        NOTIFY_HISTORY_LIMIT,
    )
}

async fn record_one<R: KvsRepository + ?Sized>(
    db: &R,
    event: &str,
    node_key: Option<&str>,
    channel: &str,
    result: &Result<(), String>,
) {
    let now = chrono::Utc::now();
    let entry = DeliveryLogEntry {
        id: uuid::Uuid::new_v4().to_string(),
        created_at: now.to_rfc3339(),
        event: event.to_string(),
        channel: channel.to_string(),
        status: if result.is_ok() { "sent" } else { "failed" }.to_string(),
        node_key: node_key.map(str::to_string),
        detail: result.as_ref().err().cloned().unwrap_or_default(),
    };
    let key = format!(
        "{}{}:{}",
        NOTIFY_HISTORY_PREFIX,
        now.timestamp_nanos_opt().unwrap_or_default(),
        entry.id
    );
    let Ok(raw) = serde_json::to_string(&entry) else {
        return;
    };
    if let Err(e) = db.set(&key, &raw).await {
        tracing::error!("notify history: failed to store entry: {e}");
        return;
    }

    let entries = load_history_with_keys(db).await;
    for (stale_key, _) in entries.into_iter().skip(NOTIFY_HISTORY_LIMIT) {
        if let Err(e) = db.delete(&stale_key).await {
            tracing::error!("notify history: failed to prune entry: {e}");
        }
    }
}

/// Persist every enabled channel result. Logging must be best-effort: a KVS
/// write problem must never prevent a watchdog scan from continuing.
pub async fn record_report<R: KvsRepository + ?Sized>(
    db: &R,
    event: &str,
    node_key: Option<&str>,
    report: &SendReport,
) {
    if let Some(result) = &report.telegram {
        record_one(db, event, node_key, "telegram", result).await;
    }
}

/// Outcome of one Telegram delivery attempt.
#[derive(Debug, Clone, Serialize)]
pub struct SendReport {
    pub telegram: Option<Result<(), String>>,
}

/// Send `text` when Telegram is enabled. A delivery failure is captured and
/// never propagates, so it cannot stop the offline-detection loop.
pub async fn send_all(cfg: &NotifyConfig, text: &str) -> SendReport {
    let telegram = if cfg.telegram_enabled {
        Some(send_telegram(cfg, text).await)
    } else {
        None
    };
    SendReport { telegram }
}

fn telegram_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Post to the Telegram Bot API. Uses the existing reqwest dependency — no bot
/// framework needed for one HTTP call.
pub async fn send_telegram(cfg: &NotifyConfig, text: &str) -> Result<(), String> {
    if cfg.telegram_bot_token.is_empty() || cfg.telegram_chat_id.is_empty() {
        return Err("Telegram bot_token / chat_id 未配置".into());
    }
    let url = format!(
        "https://api.telegram.org/bot{}/sendMessage",
        cfg.telegram_bot_token
    );
    let client = telegram_http_client();

    let resp = client
        .post(&url)
        .json(&serde_json::json!({
            "chat_id": cfg.telegram_chat_id,
            "text": text,
            "disable_web_page_preview": true,
        }))
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;

    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    // Telegram puts the real reason in the body ("chat not found", "bot was
    // blocked"). Surfacing only the status code would make this undiagnosable.
    let body = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("description")
                .and_then(|d| d.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    Err(format!("Telegram 返回 {status}: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_keeps_offline_alerts_enabled() {
        // Existing installations have no `notify_offline` key in their JSON.
        // Adding event selection must not silently stop their current outage
        // alerts after upgrade.
        let cfg = NotifyConfig::from_json(Some(r#"{"enabled":true}"#));
        assert!(cfg.notify_offline);
    }

    #[test]
    fn history_keeps_the_newest_entries_within_the_cap() {
        let entries = vec![
            DeliveryLogEntry::sent("2026-08-07T10:00:00Z", "offline", "telegram", None),
            DeliveryLogEntry::sent("2026-08-07T10:01:00Z", "recovery", "telegram", None),
            DeliveryLogEntry::sent("2026-08-07T10:02:00Z", "test", "telegram", None),
        ];

        let kept = newest_history(entries, 2);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].event, "test");
        assert_eq!(kept[1].event, "recovery");
    }

    /// Absent or corrupt config must yield a safe default (disabled), never a
    /// panic — a hand-edited kvs row shouldn't be able to take the panel down.
    #[test]
    fn from_json_tolerates_missing_and_corrupt_config() {
        for raw in [None, Some(""), Some("not json"), Some("{}"), Some("[]")] {
            let cfg = NotifyConfig::from_json(raw);
            assert!(!cfg.enabled, "must default to disabled for {raw:?}");
            assert_eq!(
                cfg.offline_alert_secs, DEFAULT_OFFLINE_ALERT_SECS,
                "must fall back to the default threshold for {raw:?}"
            );
        }
    }

    /// A partial config (only the fields the admin set) keeps its values and
    /// defaults the rest — this is what `#[serde(default)]` buys, and it means
    /// adding a field later doesn't invalidate stored configs.
    #[test]
    fn from_json_accepts_partial_config() {
        let cfg = NotifyConfig::from_json(Some(
            r#"{"enabled":true,"telegram_enabled":true,"telegram_chat_id":"123"}"#,
        ));
        assert!(cfg.enabled);
        assert!(cfg.telegram_enabled);
        assert_eq!(cfg.telegram_chat_id, "123");
        assert_eq!(cfg.offline_alert_secs, DEFAULT_OFFLINE_ALERT_SECS);
    }

    /// The threshold is clamped up, never down. A 5-second alert window would
    /// fire on every transient blip and train the operator to ignore alerts.
    #[test]
    fn alert_threshold_is_clamped_to_the_floor() {
        let mut cfg = NotifyConfig::from_json(Some(r#"{"offline_alert_secs":5}"#));
        assert_eq!(cfg.alert_after(), MIN_OFFLINE_ALERT_SECS);

        cfg.offline_alert_secs = 600;
        assert_eq!(cfg.alert_after(), 600, "a generous threshold is respected");
        // (The floor-vs-online-window invariant is enforced at compile time by
        // the const assert next to MIN_OFFLINE_ALERT_SECS.)
    }

    /// Credentials must never appear in the API-facing shape. If this ever
    /// fails, the panel is handing its bot token to every browser that opens
    /// the settings page.
    #[test]
    fn public_config_never_exposes_credentials() {
        let cfg = NotifyConfig {
            telegram_bot_token: "123456:SECRET-TOKEN".into(),
            ..Default::default()
        };
        let public = NotifyConfigPublic::from(&cfg);
        let json = serde_json::to_string(&public).unwrap();

        assert!(!json.contains("SECRET-TOKEN"), "bot token leaked: {json}");
        // The UI still learns that it is set, so it can show a configured state.
        assert!(public.telegram_bot_token_set);
    }

    #[test]
    fn any_channel_enabled_requires_master_switch_and_a_channel() {
        let mut cfg = NotifyConfig::default();
        assert!(!cfg.any_channel_enabled(), "all off");

        cfg.telegram_enabled = true;
        assert!(
            !cfg.any_channel_enabled(),
            "a channel without the master switch stays silent"
        );

        cfg.enabled = true;
        assert!(cfg.any_channel_enabled());
    }
}
