//! v1.6.0: unified alert center.
//!
//! One place decides whether a "something is wrong" signal turns into a
//! notification, and applies the noise-control policy the operator configured
//! on the notification settings page:
//!
//!   * **level filter** (`min_alert_level`): info < warning < critical
//!   * **maintenance window** (`alert_maintenance_until`): while `now` is
//!     before it, new failure alerts are suppressed (recovery notices still go
//!     out — they clear an alert that is already active)
//!   * **silence window** (`alert_silence_minutes`): a key that fired within
//!     the window is not fired again
//!   * **repeat interval** (`repeat_alert_minutes`): an ongoing alert is
//!     re-sent at most this often (0 = only once per incident)
//!   * **recovery** (`notify_recovery`): send once when the condition clears
//!
//! Signals evaluated every [`TICK`]:
//!   - health-check failures (`notify_health_failure`)
//!   - per-node traffic quota over-limit (`notify_traffic_limit`)
//!   - per-node CPU / memory / connection thresholds (`notify_resource`)
//!
//! Node offline/recovery stays in `node_watch` (it has its own transition
//! state machine); it shares the same `NotifyConfig` switches the operator
//! already had.

use crate::api::AppState;
use crate::service::notify::{self, NotifyConfig};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::time::Duration;

const TICK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertLevel {
    Info,
    Warning,
    Critical,
}

impl AlertLevel {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "warning" => Self::Warning,
            "critical" => Self::Critical,
            _ => Self::Info,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "提示",
            Self::Warning => "警告",
            Self::Critical => "严重",
        }
    }
}

/// Per-alert-key memory: whether the condition was last announced as active,
/// and when we last sent something for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlertState {
    pub active: bool,
    pub last_sent: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Send,
    Recovery,
    None,
}

/// Is `now` inside the configured maintenance window?
pub fn in_maintenance(cfg: &NotifyConfig, now: DateTime<Utc>) -> bool {
    let raw = cfg.alert_maintenance_until.trim();
    if raw.is_empty() {
        return false;
    }
    match DateTime::parse_from_rfc3339(raw) {
        Ok(until) => now < until.with_timezone(&Utc),
        Err(_) => false,
    }
}

fn level_allowed(level: AlertLevel, min: &str) -> bool {
    level >= AlertLevel::parse(min)
}

/// Pure noise-control decision for one alert key. Kept separate from the I/O
/// so the policy is covered by unit tests.
pub fn decide(
    state: &AlertState,
    alerting: bool,
    level: AlertLevel,
    cfg: &NotifyConfig,
    now: DateTime<Utc>,
) -> Decision {
    if alerting {
        if !level_allowed(level, &cfg.min_alert_level) {
            return Decision::None;
        }
        if in_maintenance(cfg, now) {
            return Decision::None;
        }
        let silence = cfg.alert_silence_minutes.max(0);
        if state.active {
            // An ongoing problem: only re-send after the configured repeat
            // interval (and never faster than the silence window).
            let repeat = cfg.repeat_alert_minutes.max(0);
            let wait = repeat.max(silence);
            if wait <= 0 {
                return Decision::None;
            }
            match state.last_sent {
                Some(last) if now - last >= chrono::Duration::minutes(wait) => Decision::Send,
                Some(_) => Decision::None,
                None => Decision::None,
            }
        } else {
            // A fresh incident. If something for this key went out recently
            // (e.g. flapping), stay quiet until the silence window passes.
            if silence > 0 {
                if let Some(last) = state.last_sent {
                    if now - last < chrono::Duration::minutes(silence) {
                        return Decision::None;
                    }
                }
            }
            Decision::Send
        }
    } else if state.active {
        Decision::Recovery
    } else {
        Decision::None
    }
}

fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let v = bytes as f64;
    if v >= GB {
        format!("{:.2} GB", v / GB)
    } else if v >= MB {
        format!("{:.2} MB", v / MB)
    } else if v >= KB {
        format!("{:.2} KB", v / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Apply the decision for one key and send the notification if needed.
#[allow(clippy::too_many_arguments)]
async fn evaluate(
    state: &AppState,
    cfg: &NotifyConfig,
    map: &mut HashMap<String, AlertState>,
    now: DateTime<Utc>,
    key: String,
    alerting: bool,
    level: AlertLevel,
    node_key: Option<&str>,
    title: &str,
    detail: String,
    event: &str,
) {
    let prev = map.get(&key).cloned().unwrap_or_default();
    match decide(&prev, alerting, level, cfg, now) {
        Decision::None => {}
        Decision::Send => {
            map.insert(
                key,
                AlertState {
                    active: true,
                    last_sent: Some(now),
                },
            );
            let text = format!("【RelayPanel {}】{}\n{}", level.label(), title, detail);
            let report = notify::send_all(cfg, &text).await;
            notify::record_report(state.db.as_ref(), event, node_key, &report).await;
        }
        Decision::Recovery => {
            map.insert(key, AlertState::default());
            if cfg.notify_recovery {
                let text = format!("【RelayPanel 恢复】{}\n之前的问题已恢复。", title);
                let report = notify::send_all(cfg, &text).await;
                notify::record_report(state.db.as_ref(), "recovery", node_key, &report).await;
            }
        }
    }
}

/// One scheduler pass. `now` is injected so tests can drive it deterministically.
pub async fn tick(state: &AppState, now: DateTime<Utc>, map: &mut HashMap<String, AlertState>) {
    // v1.6.1: temporary rule pauses expire on their own, regardless of whether
    // notifications are enabled.
    crate::service::rule_ops::sweep_expired_pauses(state, now).await;

    let raw = state.db.get(notify::NOTIFY_CONFIG_KEY).await.ok().flatten();
    let cfg = NotifyConfig::from_json(raw.as_deref());
    if !cfg.any_channel_enabled() {
        return;
    }

    // ── 1) health checks ──
    if cfg.notify_health_failure {
        let targets = crate::service::health_check::load_targets(state.db.as_ref()).await;
        let results = crate::service::health_check::load_results(state.db.as_ref()).await;
        for t in &targets {
            if !t.enabled {
                continue;
            }
            let r = results.get(&t.id);
            let failing =
                r.is_some_and(|r| !r.success && r.consecutive_failures >= t.failure_threshold);
            let detail = match r {
                Some(r) if !r.success => format!(
                    "目标 {}（{}）连续失败 {} 次（阈值 {}）。最近错误：{}",
                    t.name,
                    t.target,
                    r.consecutive_failures,
                    t.failure_threshold,
                    r.error.clone().unwrap_or_else(|| "未知".into())
                ),
                _ => format!("目标 {}（{}）", t.name, t.target),
            };
            evaluate(
                state,
                &cfg,
                map,
                now,
                format!("health:{}", t.id),
                failing,
                AlertLevel::Critical,
                None,
                &format!("健康检查失败：{}", t.name),
                detail,
                "health_failure",
            )
            .await;
        }
    }

    // ── 2) per-node traffic quota + resource thresholds ──
    let Ok(rows) = state.db.scan_prefix("node_status:").await else {
        return;
    };
    for (key, raw) in rows {
        let Some((gid, Some(nid))) = crate::api::stats::parse_status_key(&key) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let online = crate::api::stats::status_is_online(&raw, now);
        let node_key = format!("{gid}:{nid}");
        let label = crate::service::node_labels::get_label(state.db.as_ref(), gid, nid).await;
        let display = label.unwrap_or_else(|| nid.to_string());

        if cfg.notify_traffic_limit {
            let k = format!("quota:{gid}:{nid}");
            let over = v
                .get("quota_over_limit")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if over || map.contains_key(&k) {
                let used = v
                    .get("quota_used_bytes")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let limit = v
                    .get("quota_limit_bytes")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0);
                let period = v
                    .get("quota_period_key")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let detail = format!(
                    "节点 {} 在周期 {} 已用 {} / 上限 {}（节点级流量控制超限）",
                    display,
                    period,
                    human_bytes(used),
                    human_bytes(limit.max(0) as u64)
                );
                evaluate(
                    state,
                    &cfg,
                    map,
                    now,
                    k,
                    over,
                    AlertLevel::Warning,
                    Some(&node_key),
                    &format!("节点流量超限：{display}"),
                    detail,
                    "traffic_limit",
                )
                .await;
            }
        }

        if cfg.notify_resource && online {
            if let Some(cpu) = v.get("cpu").and_then(|x| x.as_f64()) {
                if cfg.resource_cpu_percent > 0.0 {
                    let k = format!("res:cpu:{gid}:{nid}");
                    let over = cpu >= cfg.resource_cpu_percent;
                    if over || map.contains_key(&k) {
                        evaluate(
                            state,
                            &cfg,
                            map,
                            now,
                            k,
                            over,
                            AlertLevel::Warning,
                            Some(&node_key),
                            &format!("节点 CPU 过高：{display}"),
                            format!(
                                "当前 CPU {:.1}%，阈值 {:.0}%",
                                cpu, cfg.resource_cpu_percent
                            ),
                            "resource_warning",
                        )
                        .await;
                    }
                }
            }
            if let Some(mem) = v.get("mem").and_then(|x| x.as_f64()) {
                if cfg.resource_mem_percent > 0.0 {
                    let k = format!("res:mem:{gid}:{nid}");
                    let over = mem >= cfg.resource_mem_percent;
                    if over || map.contains_key(&k) {
                        evaluate(
                            state,
                            &cfg,
                            map,
                            now,
                            k,
                            over,
                            AlertLevel::Warning,
                            Some(&node_key),
                            &format!("节点内存过高：{display}"),
                            format!(
                                "当前内存 {:.1}%，阈值 {:.0}%",
                                mem, cfg.resource_mem_percent
                            ),
                            "resource_warning",
                        )
                        .await;
                    }
                }
            }
            if cfg.resource_connections > 0 {
                if let Some(conn) = v.get("connections").and_then(|x| x.as_u64()) {
                    let k = format!("res:conn:{gid}:{nid}");
                    let over = conn >= u64::from(cfg.resource_connections);
                    if over || map.contains_key(&k) {
                        evaluate(
                            state,
                            &cfg,
                            map,
                            now,
                            k,
                            over,
                            AlertLevel::Warning,
                            Some(&node_key),
                            &format!("节点连接数过高：{display}"),
                            format!("当前连接 {}，阈值 {}", conn, cfg.resource_connections),
                            "resource_warning",
                        )
                        .await;
                    }
                }
            }
        }
    }

    // ── 3) per-rule daily / monthly traffic thresholds (v1.6.1) ──
    if cfg.notify_traffic_limit {
        evaluate_rule_thresholds(state, &cfg, map, now).await;
    }
}

/// Compare each rule's traffic today / this month against the admin's
/// thresholds and raise / recover alerts through the same noise-control path.
async fn evaluate_rule_thresholds(
    state: &AppState,
    cfg: &NotifyConfig,
    map: &mut HashMap<String, AlertState>,
    now: DateTime<Utc>,
) {
    use crate::db::repo::ResourceScope;
    use crate::service::rule_ops;

    let Ok(rules) = state.db.list_rules(&ResourceScope::All).await else {
        return;
    };
    if rules.is_empty() {
        return;
    }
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
    let day: HashMap<i64, i64> = day_rows
        .iter()
        .map(|r| (r.rule_id, r.real_upload.saturating_add(r.real_download)))
        .collect();
    let month: HashMap<i64, i64> = month_rows
        .iter()
        .map(|r| (r.rule_id, r.real_upload.saturating_add(r.real_download)))
        .collect();
    let day_key = now.format("%Y-%m-%d").to_string();
    let month_key = now.format("%Y-%m").to_string();

    for rule in &rules {
        let th = rule_ops::load_threshold(state.db.as_ref(), rule.id).await;
        if th.daily_bytes > 0 {
            let used = *day.get(&rule.id).unwrap_or(&0);
            let k = format!("rule_day:{}:{}", rule.id, day_key);
            let alerting = used >= th.daily_bytes;
            if alerting || map.contains_key(&k) {
                evaluate(
                    state,
                    cfg,
                    map,
                    now,
                    k,
                    alerting,
                    AlertLevel::Warning,
                    None,
                    &format!("规则日流量超限：{}", rule.name),
                    format!(
                        "今日已用 {} / 日阈值 {}",
                        human_bytes(used.max(0) as u64),
                        human_bytes(th.daily_bytes as u64)
                    ),
                    "traffic_limit",
                )
                .await;
            }
        }
        if th.monthly_bytes > 0 {
            let used = *month.get(&rule.id).unwrap_or(&0);
            let k = format!("rule_month:{}:{}", rule.id, month_key);
            let alerting = used >= th.monthly_bytes;
            if alerting || map.contains_key(&k) {
                evaluate(
                    state,
                    cfg,
                    map,
                    now,
                    k,
                    alerting,
                    AlertLevel::Warning,
                    None,
                    &format!("规则月流量超限：{}", rule.name),
                    format!(
                        "本月已用 {} / 月阈值 {}",
                        human_bytes(used.max(0) as u64),
                        human_bytes(th.monthly_bytes as u64)
                    ),
                    "traffic_limit",
                )
                .await;
            }
        }
    }
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut map: HashMap<String, AlertState> = HashMap::new();
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tracing::info!("alert-center started (tick {}s)", TICK.as_secs());
        loop {
            ticker.tick().await;
            tick(&state, Utc::now(), &mut map).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 7, 10, 0, 0).unwrap() + chrono::Duration::minutes(minute)
    }

    fn cfg() -> NotifyConfig {
        NotifyConfig {
            enabled: true,
            telegram_enabled: true,
            ..NotifyConfig::default()
        }
    }

    #[test]
    fn fresh_alert_is_sent_and_ongoing_one_is_not_repeated_by_default() {
        let c = cfg();
        let st = AlertState::default();
        assert_eq!(
            decide(&st, true, AlertLevel::Warning, &c, t(0)),
            Decision::Send
        );
        let active = AlertState {
            active: true,
            last_sent: Some(t(0)),
        };
        assert_eq!(
            decide(&active, true, AlertLevel::Warning, &c, t(5)),
            Decision::None
        );
    }

    #[test]
    fn repeat_interval_resends_an_ongoing_alert() {
        let mut c = cfg();
        c.repeat_alert_minutes = 30;
        let active = AlertState {
            active: true,
            last_sent: Some(t(0)),
        };
        assert_eq!(
            decide(&active, true, AlertLevel::Warning, &c, t(29)),
            Decision::None
        );
        assert_eq!(
            decide(&active, true, AlertLevel::Warning, &c, t(30)),
            Decision::Send
        );
    }

    #[test]
    fn silence_window_suppresses_a_flapping_refire() {
        let mut c = cfg();
        c.alert_silence_minutes = 60;
        let st = AlertState {
            active: false,
            last_sent: Some(t(0)),
        };
        assert_eq!(
            decide(&st, true, AlertLevel::Warning, &c, t(30)),
            Decision::None
        );
        assert_eq!(
            decide(&st, true, AlertLevel::Warning, &c, t(60)),
            Decision::Send
        );
    }

    #[test]
    fn maintenance_window_suppresses_failures_but_not_recovery() {
        let mut c = cfg();
        c.alert_maintenance_until = "2026-08-07T11:00:00Z".into();
        let st = AlertState::default();
        assert_eq!(
            decide(&st, true, AlertLevel::Critical, &c, t(0)),
            Decision::None
        );
        let active = AlertState {
            active: true,
            last_sent: Some(t(0)),
        };
        assert_eq!(
            decide(&active, false, AlertLevel::Critical, &c, t(10)),
            Decision::Recovery
        );
        // After the window the pending alert goes out.
        let later = Utc.with_ymd_and_hms(2026, 8, 7, 11, 1, 0).unwrap();
        assert_eq!(
            decide(&st, true, AlertLevel::Critical, &c, later),
            Decision::Send
        );
    }

    #[test]
    fn minimum_level_filters_lower_levels() {
        let mut c = cfg();
        c.min_alert_level = "critical".into();
        let st = AlertState::default();
        assert_eq!(
            decide(&st, true, AlertLevel::Warning, &c, t(0)),
            Decision::None
        );
        assert_eq!(
            decide(&st, true, AlertLevel::Critical, &c, t(0)),
            Decision::Send
        );
    }

    #[test]
    fn recovery_is_decided_only_for_an_active_alert() {
        let c = cfg();
        let active = AlertState {
            active: true,
            last_sent: Some(t(0)),
        };
        assert_eq!(
            decide(&active, false, AlertLevel::Warning, &c, t(1)),
            Decision::Recovery
        );
        assert_eq!(
            decide(&AlertState::default(), false, AlertLevel::Warning, &c, t(1)),
            Decision::None
        );
    }
}
