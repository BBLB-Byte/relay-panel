//! v1.5.0: per-node traffic quota policy.
//!
//! The old panel-wide counter summed every node's reports and then paused or
//! throttled *all* rules — wrong as soon as one device group is served by
//! several servers. Traffic control now belongs to the node: each node (the
//! server behind `node_status:{group_id}:{node_id}`) has its own policy,
//! accumulates its own bytes, and enforces the action locally. Nodes in the
//! same group are completely independent.
//!
//! The panel's job is only to store the per-node policy, hand it to the node
//! (`GET /api/v1/node/traffic-policy`) and show the usage the node reports in
//! its status report.

use crate::api::stats::{parse_status_key, status_is_online};
use crate::db::repo::{KvsRepository, ResourceScope};
use crate::db::Repository;
use relay_shared::protocol::NodeTrafficPolicy;
use serde::Serialize;

pub const KEY_PREFIX: &str = "traffic_control:node:";

/// KVS key holding one node's policy.
pub fn policy_key(group_id: i64, node_id: &str) -> String {
    format!("{KEY_PREFIX}{group_id}:{node_id}")
}

pub async fn load_policy<R: KvsRepository + ?Sized>(
    db: &R,
    group_id: i64,
    node_id: &str,
) -> NodeTrafficPolicy {
    db.get(&policy_key(group_id, node_id))
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<NodeTrafficPolicy>(&raw).ok())
        .unwrap_or_default()
}

pub async fn save_policy<R: KvsRepository + ?Sized>(
    db: &R,
    group_id: i64,
    node_id: &str,
    policy: &NodeTrafficPolicy,
) -> Result<(), String> {
    let raw = serde_json::to_string(policy).map_err(|e| e.to_string())?;
    db.set(&policy_key(group_id, node_id), &raw)
        .await
        .map_err(|e| e.to_string())
}

/// Reset a node's local counter by rotating its reset token.
pub async fn reset_node<R: KvsRepository + ?Sized>(
    db: &R,
    group_id: i64,
    node_id: &str,
) -> Result<NodeTrafficPolicy, String> {
    let mut policy = load_policy(db, group_id, node_id).await;
    policy.reset_nonce = new_nonce();
    save_policy(db, group_id, node_id, &policy).await?;
    Ok(policy)
}

fn new_nonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}-{n:x}")
}

/// Usage a node reported in its latest status report.
///
/// v1.6.1: `upload_bytes` / `download_bytes` are the node's CUMULATIVE traffic
/// (node status `boot_upload_bytes` / `boot_download_bytes` plus the admin's
/// correction offset); `used_bytes` is those totals folded through the policy's
/// count mode (both = upload+download, download, upload).
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct NodeQuotaUsage {
    pub used_bytes: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub period_key: String,
    pub limit_bytes: i64,
    pub over_limit: bool,
}

/// v1.6.1: admin correction for a node's cumulative traffic counters.
///
/// The node reports NIC counters since boot, which restart from 0 after a
/// reboot / reinstall. The offset is added on top so the cumulative totals
/// keep counting from where they were; it can be negative when the admin
/// lowers the figure.
pub const OFFSET_PREFIX: &str = "traffic_control:offset:";

#[derive(Debug, Clone, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TrafficOffset {
    pub upload_offset_bytes: i64,
    pub download_offset_bytes: i64,
}

pub fn offset_key(group_id: i64, node_id: &str) -> String {
    format!("{OFFSET_PREFIX}{group_id}:{node_id}")
}

pub async fn load_offset<R: KvsRepository + ?Sized>(
    db: &R,
    group_id: i64,
    node_id: &str,
) -> TrafficOffset {
    db.get(&offset_key(group_id, node_id))
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<TrafficOffset>(&raw).ok())
        .unwrap_or_default()
}

pub async fn save_offset<R: KvsRepository + ?Sized>(
    db: &R,
    group_id: i64,
    node_id: &str,
    offset: &TrafficOffset,
) -> Result<(), String> {
    let raw = serde_json::to_string(offset).map_err(|e| e.to_string())?;
    db.set(&offset_key(group_id, node_id), &raw)
        .await
        .map_err(|e| e.to_string())
}

/// Apply the correction to a raw counter, clamping at 0.
pub fn corrected_counter(raw: u64, offset: i64) -> u64 {
    let v = raw as i128 + offset as i128;
    v.max(0).min(u64::MAX as i128) as u64
}

/// One node row for the admin traffic-control page.
#[derive(Debug, Clone, Serialize)]
pub struct NodeTrafficView {
    pub group_id: i64,
    pub node_id: String,
    pub group_name: String,
    pub node_label: Option<String>,
    pub online: bool,
    pub policy: NodeTrafficPolicy,
    pub usage: NodeQuotaUsage,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficControlOverview {
    pub nodes: Vec<NodeTrafficView>,
}

/// All nodes that have ever reported a status, with their policy + last usage.
pub async fn list_nodes(db: &dyn Repository) -> Result<Vec<NodeTrafficView>, String> {
    let rows = db
        .scan_prefix("node_status:")
        .await
        .map_err(|e| e.to_string())?;
    let now = chrono::Utc::now();
    let mut out = Vec::new();
    for (key, raw) in rows {
        let Some((group_id, node_id)) = parse_status_key(&key) else {
            continue;
        };
        let node_id = node_id.unwrap_or("").to_string();
        let online = status_is_online(&raw, now);
        let status: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
        let policy = load_policy(db, group_id, &node_id).await;
        let offset = load_offset(db, group_id, &node_id).await;
        // v1.6.1: the "used" figures come straight from the node status
        // cumulative upload / download counters (boot_* + correction), folded
        // through the policy's count mode.
        let upload_bytes = corrected_counter(
            status
                .get("boot_upload_bytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            offset.upload_offset_bytes,
        );
        let download_bytes = corrected_counter(
            status
                .get("boot_download_bytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            offset.download_offset_bytes,
        );
        let used_bytes = policy.billable(upload_bytes, download_bytes);
        let limit_bytes = if policy.enabled {
            policy.limit_bytes
        } else {
            0
        };
        let over_limit = policy.enabled
            && limit_bytes > 0
            && used_bytes >= u64::try_from(limit_bytes).unwrap_or(u64::MAX);
        let usage = NodeQuotaUsage {
            used_bytes,
            upload_bytes,
            download_bytes,
            period_key: status
                .get("quota_period_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            limit_bytes,
            over_limit,
        };
        let group_name = db
            .find_name_by_id(group_id, &ResourceScope::All)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| format!("#{group_id}"));
        let node_label = crate::service::node_labels::get_label(db, group_id, &node_id).await;
        out.push(NodeTrafficView {
            group_id,
            node_id,
            group_name,
            node_label,
            online,
            policy,
            usage,
        });
    }
    out.sort_by(|a, b| {
        a.group_id
            .cmp(&b.group_id)
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    Ok(out)
}

/// Export shape used by configuration backups: one record per node policy.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct NodeTrafficBackup {
    pub group_id: i64,
    pub node_id: String,
    pub policy: NodeTrafficPolicy,
}

/// Every stored per-node policy, for the config backup export.
pub async fn export_policies<R: KvsRepository + ?Sized>(db: &R) -> Vec<NodeTrafficBackup> {
    let Ok(rows) = db.scan_prefix(KEY_PREFIX).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, raw) in rows {
        let Some(rest) = key.strip_prefix(KEY_PREFIX) else {
            continue;
        };
        let Some((gid, nid)) = rest.split_once(':') else {
            continue;
        };
        let Ok(group_id) = gid.parse::<i64>() else {
            continue;
        };
        let Ok(policy) = serde_json::from_str::<NodeTrafficPolicy>(&raw) else {
            continue;
        };
        out.push(NodeTrafficBackup {
            group_id,
            node_id: nid.to_string(),
            policy,
        });
    }
    out.sort_by(|a, b| {
        a.group_id
            .cmp(&b.group_id)
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_key_is_addressed_by_group_and_node() {
        assert_eq!(policy_key(3, "abc"), "traffic_control:node:3:abc");
        assert_ne!(policy_key(3, "abc"), policy_key(3, "def"));
        assert_ne!(policy_key(3, "abc"), policy_key(4, "abc"));
    }

    #[test]
    fn count_modes_meter_the_right_direction() {
        let mut p = NodeTrafficPolicy::default();
        assert_eq!(p.billable(100, 40), 140);
        p.count_mode = "upload".into();
        assert_eq!(p.billable(100, 40), 100);
        p.count_mode = "download".into();
        assert_eq!(p.billable(100, 40), 40);
    }

    #[test]
    fn normalization_rejects_bad_count_mode_and_zero_limit() {
        let mut p = NodeTrafficPolicy {
            enabled: true,
            limit_bytes: 1024,
            ..Default::default()
        };
        assert!(p.clone().normalized().is_ok());
        p.count_mode = "sideways".into();
        assert!(p.normalized().is_err());
        let mut q = NodeTrafficPolicy {
            enabled: true,
            limit_bytes: 0,
            ..Default::default()
        };
        assert!(q.clone().normalized().is_err());
        q.enabled = false;
        assert!(q.normalized().is_ok());
    }
}
