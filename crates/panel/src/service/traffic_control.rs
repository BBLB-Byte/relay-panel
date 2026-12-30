//! Panel-wide daily/monthly traffic cap.
//!
//! There is one policy for the whole panel. Usage is the sum of real bytes
//! reported by all nodes after the policy is enabled; when the cap is crossed
//! the configured action applies to every forwarding rule (or only notifies).

use crate::db::repo::{KvsRepository, ResourceScope, RuleUpdate};
use crate::db::Repository;
use once_cell::sync::Lazy;
use relay_shared::protocol::TrafficEntry;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::sync::Mutex;

pub const POLICY_KEY: &str = "traffic_control:policy";
pub const USAGE_KEY: &str = "traffic_control:usage";

static CONTROL_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TrafficPolicy {
    pub enabled: bool,
    /// "daily" | "monthly"
    pub period: String,
    /// Zero means unlimited. Stored in bytes.
    pub limit_bytes: i64,
    /// "pause" | "throttle" | "notify"
    pub action: String,
    pub throttle_upload_mbps: i32,
    pub throttle_download_mbps: i32,
}

impl Default for TrafficPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            period: "monthly".into(),
            limit_bytes: 0,
            action: "pause".into(),
            throttle_upload_mbps: 0,
            throttle_download_mbps: 0,
        }
    }
}

impl TrafficPolicy {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.period = self.period.trim().to_ascii_lowercase();
        if !matches!(self.period.as_str(), "daily" | "monthly") {
            return Err("统计周期只能是 daily 或 monthly".into());
        }
        self.action = self.action.trim().to_ascii_lowercase();
        if !matches!(self.action.as_str(), "pause" | "throttle" | "notify") {
            return Err("超额动作只能是 pause、throttle 或 notify".into());
        }
        if self.limit_bytes < 0 {
            return Err("流量上限不能为负数".into());
        }
        if self.enabled && self.limit_bytes == 0 {
            return Err("启用流量控制时必须设置大于 0 的流量上限".into());
        }
        if !(0..=1_000_000).contains(&self.throttle_upload_mbps)
            || !(0..=1_000_000).contains(&self.throttle_download_mbps)
        {
            return Err("限速值必须在 0 到 1000000 Mbps 之间".into());
        }
        if self.action == "throttle"
            && self.enabled
            && self.throttle_upload_mbps == 0
            && self.throttle_download_mbps == 0
        {
            return Err("限速动作至少需要设置上行或下行限速".into());
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoredLimit {
    pub restored_upload_mbps: i32,
    pub restored_download_mbps: i32,
    pub applied_upload_mbps: i32,
    pub applied_download_mbps: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TrafficUsage {
    pub period_key: String,
    pub used_bytes: u64,
    pub last_exceeded_period: Option<String>,
    pub last_exceeded_at: Option<String>,
    /// Rule limits changed by a previous throttle action, keyed by rule id.
    pub restore_limits: HashMap<String, RestoredLimit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficUsageView {
    pub period_key: String,
    pub used_bytes: u64,
    pub limit_bytes: i64,
    pub over_limit: bool,
    pub last_exceeded_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficControlView {
    pub policy: TrafficPolicy,
    pub usage: TrafficUsageView,
    pub rules_total: usize,
    pub rules_paused: usize,
}

#[derive(Debug, Clone)]
pub struct TrafficLimitEvent {
    pub action: String,
    pub period_key: String,
    pub used_bytes: u64,
    pub limit_bytes: i64,
    pub affected_rules: usize,
    pub rule_changed: bool,
}

fn parse_json<T: for<'de> Deserialize<'de> + Default>(raw: Option<String>) -> T {
    raw.and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

pub async fn load_policy<R: KvsRepository + ?Sized>(db: &R) -> TrafficPolicy {
    parse_json(db.get(POLICY_KEY).await.ok().flatten())
}

pub async fn save_policy<R: KvsRepository + ?Sized>(
    db: &R,
    policy: &TrafficPolicy,
) -> Result<(), String> {
    let raw = serde_json::to_string(policy).map_err(|e| e.to_string())?;
    db.set(POLICY_KEY, &raw).await.map_err(|e| e.to_string())
}

pub async fn load_usage<R: KvsRepository + ?Sized>(db: &R) -> TrafficUsage {
    parse_json(db.get(USAGE_KEY).await.ok().flatten())
}

pub async fn save_usage<R: KvsRepository + ?Sized>(
    db: &R,
    usage: &TrafficUsage,
) -> Result<(), String> {
    let raw = serde_json::to_string(usage).map_err(|e| e.to_string())?;
    db.set(USAGE_KEY, &raw).await.map_err(|e| e.to_string())
}

pub fn period_key(period: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    match period {
        "daily" => now.format("%Y-%m-%d").to_string(),
        _ => now.format("%Y-%m").to_string(),
    }
}

fn effective_usage(
    raw: TrafficUsage,
    period: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> TrafficUsage {
    let key = period_key(period, now);
    if raw.period_key == key {
        raw
    } else {
        TrafficUsage {
            period_key: key,
            ..TrafficUsage::default()
        }
    }
}

async fn restore_limits(db: &dyn Repository, usage: &mut TrafficUsage) {
    let entries: Vec<(String, RestoredLimit)> = usage.restore_limits.drain().collect();
    for (rule_id_text, restored) in entries {
        let Ok(rule_id) = rule_id_text.parse::<i64>() else {
            continue;
        };
        let Ok(Some(rule)) = db.find_rule_by_id(rule_id, &ResourceScope::All).await else {
            continue;
        };
        if rule.upload_limit_mbps != restored.applied_upload_mbps
            || rule.download_limit_mbps != restored.applied_download_mbps
        {
            // The admin changed the rule after the throttle; don't overwrite it.
            continue;
        }
        let update = RuleUpdate {
            upload_limit_mbps: Some(restored.restored_upload_mbps),
            download_limit_mbps: Some(restored.restored_download_mbps),
            ..RuleUpdate::default()
        };
        if let Err(e) = db
            .update_rule_full(rule_id, &ResourceScope::All, &update)
            .await
        {
            tracing::warn!(
                "traffic control: restoring limits for rule {} failed: {}",
                rule_id,
                e
            );
        }
    }
}

pub async fn get_view(db: &dyn Repository) -> Result<TrafficControlView, String> {
    let rules = db
        .list_rules(&ResourceScope::All)
        .await
        .map_err(|e| e.to_string())?;
    let policy = load_policy(db).await;
    let raw = load_usage(db).await;
    let usage = effective_usage(raw, &policy.period, chrono::Utc::now());
    let limit_bytes = policy.limit_bytes;
    let over_limit = policy.enabled
        && limit_bytes > 0
        && i64::try_from(usage.used_bytes).is_ok_and(|used| used >= limit_bytes);
    Ok(TrafficControlView {
        usage: TrafficUsageView {
            period_key: usage.period_key,
            used_bytes: usage.used_bytes,
            limit_bytes,
            over_limit,
            last_exceeded_at: usage.last_exceeded_at,
        },
        rules_total: rules.len(),
        rules_paused: rules.iter().filter(|r| r.paused).count(),
        policy,
    })
}

pub async fn reset_usage(db: &dyn Repository) -> Result<(), String> {
    let policy = load_policy(db).await;
    let mut usage = load_usage(db).await;
    restore_limits(db, &mut usage).await;
    let fresh = TrafficUsage {
        period_key: period_key(&policy.period, chrono::Utc::now()),
        ..TrafficUsage::default()
    };
    save_usage(db, &fresh).await
}

/// Apply a node report to the panel-wide counter. Returns at most one event,
/// when the configured cap is crossed for the first time this period.
pub async fn apply_report(
    db: &dyn Repository,
    reports: &[TrafficEntry],
) -> Result<Vec<TrafficLimitEvent>, String> {
    apply_report_at(db, reports, chrono::Utc::now()).await
}

pub async fn apply_report_at(
    db: &dyn Repository,
    reports: &[TrafficEntry],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<TrafficLimitEvent>, String> {
    let bytes = reports.iter().fold(0u64, |acc, entry| {
        acc.saturating_add(entry.upload.saturating_add(entry.download))
    });
    let policy = load_policy(db).await;
    if bytes == 0 && !policy.enabled {
        return Ok(Vec::new());
    }
    let _guard = CONTROL_LOCK.lock().await;
    let mut usage = load_usage(db).await;
    let current_period = period_key(&policy.period, now);
    if usage.period_key != current_period {
        restore_limits(db, &mut usage).await;
        usage = TrafficUsage {
            period_key: current_period.clone(),
            ..TrafficUsage::default()
        };
    }
    usage.used_bytes = usage.used_bytes.saturating_add(bytes);
    if !policy.enabled || policy.limit_bytes <= 0 {
        save_usage(db, &usage).await?;
        return Ok(Vec::new());
    }
    let limit_u64 = u64::try_from(policy.limit_bytes).unwrap_or(0);
    let crossed = usage.used_bytes >= limit_u64
        && usage.last_exceeded_period.as_deref() != Some(current_period.as_str());
    if !crossed {
        save_usage(db, &usage).await?;
        return Ok(Vec::new());
    }

    let mut affected_rules = 0usize;
    let mut rule_changed = false;
    match policy.action.as_str() {
        "pause" => {
            let rules = db
                .list_rules(&ResourceScope::All)
                .await
                .map_err(|e| e.to_string())?;
            for rule in rules {
                if rule.paused {
                    continue;
                }
                let update = RuleUpdate {
                    paused: Some(true),
                    ..RuleUpdate::default()
                };
                if db
                    .update_rule_full(rule.id, &ResourceScope::All, &update)
                    .await
                    .is_ok()
                {
                    affected_rules += 1;
                }
            }
            rule_changed = affected_rules > 0;
        }
        "throttle" => {
            let rules = db
                .list_rules(&ResourceScope::All)
                .await
                .map_err(|e| e.to_string())?;
            let up = policy.throttle_upload_mbps.max(0);
            let down = policy.throttle_download_mbps.max(0);
            for rule in &rules {
                if rule.upload_limit_mbps == up && rule.download_limit_mbps == down {
                    continue;
                }
                let key = rule.id.to_string();
                usage.restore_limits.entry(key).or_insert(RestoredLimit {
                    restored_upload_mbps: rule.upload_limit_mbps,
                    restored_download_mbps: rule.download_limit_mbps,
                    applied_upload_mbps: up,
                    applied_download_mbps: down,
                });
                let update = RuleUpdate {
                    upload_limit_mbps: Some(up),
                    download_limit_mbps: Some(down),
                    ..RuleUpdate::default()
                };
                if db
                    .update_rule_full(rule.id, &ResourceScope::All, &update)
                    .await
                    .is_ok()
                {
                    affected_rules += 1;
                }
            }
            rule_changed = affected_rules > 0;
        }
        _ => {}
    }
    usage.last_exceeded_period = Some(current_period.clone());
    usage.last_exceeded_at = Some(now.to_rfc3339());
    save_usage(db, &usage).await?;
    Ok(vec![TrafficLimitEvent {
        action: policy.action,
        period_key: current_period,
        used_bytes: usage.used_bytes,
        limit_bytes: policy.limit_bytes,
        affected_rules,
        rule_changed,
    }])
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::db::repo::RuleRepository;
    use crate::db::schema::SCHEMA_SQL;
    use crate::db::sqlite_repo::SqliteRepository;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn db_with_rules() -> SqliteRepository {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(SCHEMA_SQL).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (1, '线路', 'in', 'tok', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (id, port) in [(1, 20001), (2, 20002)] {
            sqlx::query(
                "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, target_addr, target_port, upload_limit_mbps, download_limit_mbps) VALUES (?, ?, 1, ?, 1, 'example.com', 443, 50, 20)",
            )
            .bind(id)
            .bind(format!("规则{id}"))
            .bind(port)
            .execute(&pool)
            .await
            .unwrap();
        }
        SqliteRepository::new(pool)
    }

    fn report(upload: u64, download: u64) -> TrafficEntry {
        TrafficEntry {
            rule_id: 1,
            upload,
            download,
        }
    }

    #[test]
    fn policy_validation_rejects_bad_values() {
        let mut p = TrafficPolicy {
            enabled: true,
            period: "daily".into(),
            limit_bytes: 1024,
            action: "pause".into(),
            ..Default::default()
        };
        assert!(p.clone().normalized().is_ok());
        p.period = "weekly".into();
        assert!(p.normalized().is_err());
    }

    #[test]
    fn period_keys_are_utc_day_and_month() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-08-07T12:34:56Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(period_key("daily", now), "2026-08-07");
        assert_eq!(period_key("monthly", now), "2026-08");
    }

    #[tokio::test]
    async fn pause_action_pauses_all_rules_once_per_period() {
        let db = db_with_rules().await;
        let policy = TrafficPolicy {
            enabled: true,
            period: "daily".into(),
            limit_bytes: 1000,
            action: "pause".into(),
            ..Default::default()
        };
        save_policy(&db, &policy).await.unwrap();
        let day1 = chrono::DateTime::parse_from_rfc3339("2026-08-07T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let events = apply_report_at(&db, &[report(600, 500)], day1)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].affected_rules, 2);
        let rules = db.list_rules(&ResourceScope::All).await.unwrap();
        assert!(rules.iter().all(|r| r.paused));
        assert!(apply_report_at(&db, &[report(1, 0)], day1)
            .await
            .unwrap()
            .is_empty());
        let day2 = day1 + chrono::Duration::days(1);
        assert!(apply_report_at(&db, &[report(0, 1)], day2)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(load_usage(&db).await.period_key, "2026-08-08");
        assert_eq!(load_usage(&db).await.used_bytes, 1);
    }

    #[tokio::test]
    async fn throttle_action_changes_all_rules_and_reset_restores_them() {
        let db = db_with_rules().await;
        let policy = TrafficPolicy {
            enabled: true,
            period: "monthly".into(),
            limit_bytes: 100,
            action: "throttle".into(),
            throttle_upload_mbps: 5,
            throttle_download_mbps: 2,
        };
        save_policy(&db, &policy).await.unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-08-07T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let events = apply_report_at(&db, &[report(50, 50)], now).await.unwrap();
        assert_eq!(events[0].affected_rules, 2);
        let rules = db.list_rules(&ResourceScope::All).await.unwrap();
        assert!(rules
            .iter()
            .all(|r| r.upload_limit_mbps == 5 && r.download_limit_mbps == 2));
        reset_usage(&db).await.unwrap();
        let rules = db.list_rules(&ResourceScope::All).await.unwrap();
        assert!(rules
            .iter()
            .all(|r| r.upload_limit_mbps == 50 && r.download_limit_mbps == 20));
        assert_eq!(load_usage(&db).await.used_bytes, 0);
    }
}
