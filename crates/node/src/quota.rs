//! v1.5.0: node-local traffic quota.
//!
//! Each node meters its OWN forwarded bytes (using the monotonic totals kept by
//! [`crate::reporter::TrafficCounter`]) and compares them against the policy
//! the panel stored for this node id. Nothing is shared between nodes, so a
//! group served by several servers enforces the cap per server rather than
//! summing them and pausing everybody.
//!
//! Metering mode (`count_mode`) decides what counts:
//!   - `both`     upload + download
//!   - `upload`   upload only (client -> target)
//!   - `download` download only (target -> client)
//!
//! State is mirrored to `traffic-quota.json` in the node state directory so a
//! restart inside the same period does not hand the node a fresh allowance.
//! Traffic counters restart from zero when the process restarts, which is why
//! only `used_bytes` + the period/reset identifiers are persisted: the next
//! observation baselines its delta on the current in-memory totals.

use relay_shared::protocol::{mbps_to_bps, NodeTrafficPolicy};
use serde::{Deserialize, Serialize};

const STATE_FILE: &str = "traffic-quota.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Persisted {
    period_key: String,
    used_bytes: u64,
    reset_nonce: String,
    active: bool,
}

/// What the node reports in its status report so the panel can show usage.
#[derive(Debug, Clone, Default)]
pub struct QuotaStatus {
    pub used_bytes: u64,
    pub period_key: String,
    pub limit_bytes: i64,
    pub over_limit: bool,
}

/// Enforcement decision handed to the forwarder manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Enforcement {
    pub paused: bool,
    pub throttle_upload_bps: Option<u64>,
    pub throttle_download_bps: Option<u64>,
}

pub struct TrafficQuota {
    state: Persisted,
    last_upload: u64,
    last_download: u64,
    current: Option<QuotaStatus>,
    /// False in unit tests so they never drop a state file into the repo.
    persist: bool,
}

impl TrafficQuota {
    pub fn load(totals: (u64, u64)) -> Self {
        let state = std::fs::read_to_string(crate::poller::state_file(STATE_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str::<Persisted>(&raw).ok())
            .unwrap_or_default();
        Self {
            state,
            last_upload: totals.0,
            last_download: totals.1,
            current: None,
            persist: true,
        }
    }

    #[cfg(test)]
    fn memory() -> Self {
        Self {
            state: Persisted::default(),
            last_upload: 0,
            last_download: 0,
            current: None,
            persist: false,
        }
    }

    fn save(&self) {
        if !self.persist {
            return;
        }
        if let Ok(raw) = serde_json::to_string(&self.state) {
            let path = crate::poller::state_file(STATE_FILE);
            if let Err(e) = std::fs::write(&path, raw) {
                tracing::debug!("quota: save {} failed: {e}", path.display());
            }
        }
    }

    pub fn status(&self) -> Option<&QuotaStatus> {
        self.current.as_ref()
    }

    /// Fold the byte delta since the previous observation into the quota and
    /// return the current status. `totals` is the process-wide monotonic
    /// (upload, download) byte total.
    pub fn observe(
        &mut self,
        policy: &NodeTrafficPolicy,
        totals: (u64, u64),
        now: chrono::DateTime<chrono::Utc>,
    ) -> QuotaStatus {
        if !policy.enabled {
            if self.state.active || !self.state.period_key.is_empty() {
                self.state = Persisted::default();
                self.save();
            }
            self.last_upload = totals.0;
            self.last_download = totals.1;
            let status = QuotaStatus::default();
            self.current = Some(status.clone());
            return status;
        }
        let period = policy.period_key(now);
        let rolled_over = self.state.active
            && (self.state.period_key != period || self.state.reset_nonce != policy.reset_nonce);
        if !self.state.active || rolled_over {
            // A rollover starts the new period at "now": bytes counted for the
            // old period must not leak into the new one. First activation keeps
            // the running baselines so traffic counted since startup is billed.
            if rolled_over {
                self.last_upload = totals.0;
                self.last_download = totals.1;
            }
            self.state = Persisted {
                period_key: period.clone(),
                used_bytes: 0,
                reset_nonce: policy.reset_nonce.clone(),
                active: true,
            };
        }
        let du = totals.0.saturating_sub(self.last_upload);
        let dd = totals.1.saturating_sub(self.last_download);
        self.last_upload = totals.0;
        self.last_download = totals.1;
        self.state.used_bytes = self
            .state
            .used_bytes
            .saturating_add(policy.billable(du, dd));
        self.save();
        let limit = policy.limit_bytes.max(0) as u64;
        let status = QuotaStatus {
            used_bytes: self.state.used_bytes,
            period_key: period,
            limit_bytes: policy.limit_bytes,
            over_limit: limit > 0 && self.state.used_bytes >= limit,
        };
        self.current = Some(status.clone());
        status
    }
}

/// Translate (policy, status) into what the forwarder manager must do.
pub fn enforcement(policy: &NodeTrafficPolicy, status: &QuotaStatus) -> Enforcement {
    if !policy.enabled || !status.over_limit {
        return Enforcement::default();
    }
    match policy.action.as_str() {
        "pause" => Enforcement {
            paused: true,
            ..Default::default()
        },
        "throttle" => Enforcement {
            paused: false,
            throttle_upload_bps: mbps_to_bps(policy.throttle_upload_mbps),
            throttle_download_bps: mbps_to_bps(policy.throttle_download_mbps),
        },
        _ => Enforcement::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn now(s: &str) -> DateTime<Utc> {
        s.parse::<DateTime<Utc>>().unwrap()
    }

    fn policy(mode: &str, limit: u64, action: &str) -> NodeTrafficPolicy {
        NodeTrafficPolicy {
            enabled: true,
            period: "daily".into(),
            count_mode: mode.into(),
            limit_bytes: limit as i64,
            action: action.into(),
            throttle_upload_mbps: 5,
            throttle_download_mbps: 2,
            reset_nonce: "n1".into(),
        }
    }

    #[test]
    fn counts_both_directions_by_default() {
        let mut q = TrafficQuota::memory();
        let p = policy("both", 1000, "pause");
        let s = q.observe(&p, (600, 500), now("2026-08-07T10:00:00Z"));
        assert_eq!(s.used_bytes, 1100);
        assert!(s.over_limit);
    }

    #[test]
    fn download_only_and_upload_only_modes() {
        let mut q = TrafficQuota::memory();
        let dl = policy("download", 1000, "notify");
        let s = q.observe(&dl, (900, 100), now("2026-08-07T10:00:00Z"));
        assert_eq!(s.used_bytes, 100);
        assert!(!s.over_limit);
        // Upload-only is metered on its own counter (fresh state = same period).
        let mut q2 = TrafficQuota::memory();
        let ul = policy("upload", 1000, "notify");
        let s = q2.observe(&ul, (1000, 100), now("2026-08-07T10:00:01Z"));
        assert_eq!(s.used_bytes, 1000);
        assert!(s.over_limit);
    }

    #[test]
    fn new_period_resets_usage() {
        let mut q = TrafficQuota::memory();
        let p = policy("both", 1000, "pause");
        assert!(
            q.observe(&p, (1500, 0), now("2026-08-07T23:59:00Z"))
                .over_limit
        );
        let s = q.observe(&p, (1500, 0), now("2026-08-08T00:00:01Z"));
        assert_eq!(s.used_bytes, 0);
        assert!(!s.over_limit);
    }

    #[test]
    fn reset_nonce_clears_the_counter() {
        let mut q = TrafficQuota::memory();
        let mut p = policy("both", 1000, "pause");
        assert!(
            q.observe(&p, (1500, 0), now("2026-08-07T10:00:00Z"))
                .over_limit
        );
        p.reset_nonce = "n2".into();
        let s = q.observe(&p, (1500, 0), now("2026-08-07T10:00:01Z"));
        assert_eq!(s.used_bytes, 0);
        assert!(!s.over_limit);
    }

    #[test]
    fn enforcement_maps_actions() {
        let status = QuotaStatus {
            used_bytes: 2000,
            period_key: "2026-08-07".into(),
            limit_bytes: 1000,
            over_limit: true,
        };
        let pause = policy("both", 1000, "pause");
        assert!(enforcement(&pause, &status).paused);
        let throttle = policy("both", 1000, "throttle");
        let e = enforcement(&throttle, &status);
        assert!(!e.paused);
        assert_eq!(e.throttle_upload_bps, Some(5 * 125_000));
        assert_eq!(e.throttle_download_bps, Some(2 * 125_000));
        let notify = policy("both", 1000, "notify");
        assert_eq!(enforcement(&notify, &status), Enforcement::default());
        let mut under = status.clone();
        under.over_limit = false;
        assert_eq!(enforcement(&pause, &under), Enforcement::default());
    }
}
