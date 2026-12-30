//! v1.6.1: rule operations — temporary pause schedules and per-rule traffic
//! alert thresholds.

use crate::api::AppState;
use crate::db::repo::{KvsRepository, ResourceScope, RuleUpdate};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// KVS key holding a rule's temporary-pause expiry (RFC3339).
pub const PAUSE_UNTIL_PREFIX: &str = "rule_pause:until:";
/// KVS key prefix holding per-rule daily/monthly traffic thresholds.
pub const RULE_THRESHOLD_PREFIX: &str = "traffic_alert:rule:";

pub fn pause_until_key(rule_id: i64) -> String {
    format!("{PAUSE_UNTIL_PREFIX}{rule_id}")
}

pub fn rule_threshold_key(rule_id: i64) -> String {
    format!("{RULE_THRESHOLD_PREFIX}{rule_id}")
}

/// Per-rule traffic alert thresholds. 0 = disabled on that side.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuleTrafficThreshold {
    pub daily_bytes: i64,
    pub monthly_bytes: i64,
}

impl RuleTrafficThreshold {
    pub fn normalized(mut self) -> Result<Self, String> {
        if self.daily_bytes < 0 || self.monthly_bytes < 0 {
            return Err("流量阈值不能为负数".into());
        }
        if self.daily_bytes == 0 {
            self.daily_bytes = 0;
        }
        if self.monthly_bytes == 0 {
            self.monthly_bytes = 0;
        }
        Ok(self)
    }
}

pub async fn load_threshold<R: KvsRepository + ?Sized>(
    db: &R,
    rule_id: i64,
) -> RuleTrafficThreshold {
    db.get(&rule_threshold_key(rule_id))
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RuleTrafficThreshold>(&raw).ok())
        .unwrap_or_default()
}

pub async fn save_threshold<R: KvsRepository + ?Sized>(
    db: &R,
    rule_id: i64,
    threshold: &RuleTrafficThreshold,
) -> Result<(), String> {
    let raw = serde_json::to_string(threshold).map_err(|e| e.to_string())?;
    db.set(&rule_threshold_key(rule_id), &raw)
        .await
        .map_err(|e| e.to_string())
}

/// Hours window `[from, to)` covering "today so far" in UTC, ready for
/// `query_rule_traffic_totals`. `to` rounds up to the next hour because the
/// history table stores `YYYY-MM-DD HH:00:00` bucket starts.
pub fn utc_day_window(now: DateTime<Utc>) -> (String, String) {
    let start = now.format("%Y-%m-%d 00:00:00").to_string();
    let end = (now + chrono::Duration::hours(1))
        .format("%Y-%m-%d %H:00:00")
        .to_string();
    (start, end)
}

/// Same for "this month so far" (UTC).
pub fn utc_month_window(now: DateTime<Utc>) -> (String, String) {
    let start = now.format("%Y-%m-01 00:00:00").to_string();
    let end = (now + chrono::Duration::hours(1))
        .format("%Y-%m-%d %H:00:00")
        .to_string();
    (start, end)
}

/// Resume any rule whose temporary pause has expired. Called from the alert
/// center's 30-second tick. Returns how many rules were resumed.
pub async fn sweep_expired_pauses(state: &AppState, now: DateTime<Utc>) -> usize {
    let Ok(rows) = state.db.scan_prefix(PAUSE_UNTIL_PREFIX).await else {
        return 0;
    };
    let mut resumed = 0usize;
    for (key, raw) in rows {
        let Ok(until) = DateTime::parse_from_rfc3339(raw.trim()) else {
            // Corrupt schedule: drop it so it cannot wedge a rule forever.
            let _ = state.db.delete(&key).await;
            continue;
        };
        if until.with_timezone(&Utc) > now {
            continue;
        }
        let Some(rule_id) = key
            .strip_prefix(PAUSE_UNTIL_PREFIX)
            .and_then(|s| s.parse::<i64>().ok())
        else {
            let _ = state.db.delete(&key).await;
            continue;
        };
        if let Ok(Some(rule)) = state.db.find_rule_by_id(rule_id, &ResourceScope::All).await {
            if rule.paused {
                let update = RuleUpdate {
                    paused: Some(false),
                    ..RuleUpdate::default()
                };
                if state
                    .db
                    .update_rule_full(rule_id, &ResourceScope::All, &update)
                    .await
                    .is_ok()
                {
                    state
                        .node_connections
                        .send_group(rule.device_group_in, r#"{"type":"config_changed"}"#)
                        .await;
                    crate::service::audit::record(
                        state,
                        None,
                        "rule_auto_resume",
                        "rule",
                        rule_id,
                        "临时暂停到期，自动恢复规则",
                    )
                    .await;
                    resumed += 1;
                }
            }
        }
        let _ = state.db.delete(&key).await;
    }
    resumed
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn windows_cover_today_and_this_month() {
        let now = Utc.with_ymd_and_hms(2026, 8, 7, 12, 34, 56).unwrap();
        assert_eq!(
            utc_day_window(now),
            (
                "2026-08-07 00:00:00".to_string(),
                "2026-08-07 13:00:00".to_string()
            )
        );
        assert_eq!(
            utc_month_window(now),
            (
                "2026-08-01 00:00:00".to_string(),
                "2026-08-07 13:00:00".to_string()
            )
        );
    }

    #[test]
    fn threshold_normalization_rejects_negative() {
        assert!(RuleTrafficThreshold {
            daily_bytes: -1,
            monthly_bytes: 0
        }
        .normalized()
        .is_err());
        assert!(RuleTrafficThreshold {
            daily_bytes: 0,
            monthly_bytes: 100
        }
        .normalized()
        .is_ok());
    }

    #[test]
    fn keys_are_stable() {
        assert_eq!(pause_until_key(42), "rule_pause:until:42");
        assert_eq!(rule_threshold_key(42), "traffic_alert:rule:42");
    }
}
