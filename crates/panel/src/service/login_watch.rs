//! v1.7.4: 登录异常告警。
//!
//! 两类事件走 Telegram（沿用通知设置里的开关与渠道）：
//!   * 同一用户名 10 分钟内登录失败达到 5 次 → 发一次「登录失败次数异常」告警；
//!   * 某用户从**此前没出现过的新 IP** 登录成功 → 发「新 IP 登录」提醒
//!     （首次登录只记录基线；loopback 不提醒）。
//!
//! 失败计数在内存里；已知 IP 列表存 KVS `security:login_ips:{user_id}`。

use crate::api::AppState;
use crate::service::notify::{self, NotifyConfig};
use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

const FAILURE_WINDOW_SECS: i64 = 600;
const FAILURE_THRESHOLD: u32 = 5;
pub const KNOWN_IPS_KEY_PREFIX: &str = "security:login_ips:";
const MAX_KNOWN_IPS: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailureBucket {
    pub count: u32,
    pub window_start: Option<DateTime<Utc>>,
    pub alerted: bool,
}

impl FailureBucket {
    /// 记录一次失败，返回本次是否应发出「登录失败异常」告警（每窗口一次）。
    pub fn bump(&mut self, now: DateTime<Utc>) -> bool {
        let expired = self
            .window_start
            .map(|t| (now - t).num_seconds() >= FAILURE_WINDOW_SECS)
            .unwrap_or(true);
        if expired {
            *self = FailureBucket {
                count: 0,
                window_start: Some(now),
                alerted: false,
            };
        }
        self.count = self.count.saturating_add(1);
        if self.count >= FAILURE_THRESHOLD && !self.alerted {
            self.alerted = true;
            true
        } else {
            false
        }
    }
}

static FAILURES: Lazy<Mutex<HashMap<String, FailureBucket>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

async fn notify_if_enabled(state: &AppState, event: &str, text: &str) {
    let raw = state.db.get(notify::NOTIFY_CONFIG_KEY).await.ok().flatten();
    let cfg = NotifyConfig::from_json(raw.as_deref());
    if !cfg.any_channel_enabled() {
        return;
    }
    let report = notify::send_all(&cfg, text).await;
    notify::record_report(state.db.as_ref(), event, None, &report).await;
}

/// 记录一次登录失败（密码错误或 TOTP 错误）。
pub async fn record_failure(state: &AppState, username: &str, ip: Option<IpAddr>) {
    let key = username.trim().to_ascii_lowercase();
    let now = Utc::now();
    let should_alert = {
        let mut map = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(key).or_default().bump(now)
    };
    if should_alert {
        let ip_text = ip
            .map(|x| x.to_string())
            .unwrap_or_else(|| "未知".to_string());
        tracing::warn!(user = %username, ip = %ip_text, "login-failure alert threshold reached");
        let text = format!(
            "【RelayPanel 安全告警】登录失败次数异常\n用户 {} 在 {} 分钟内连续登录失败 {} 次，最近来源 IP：{}。\n如果不是你本人操作，请检查面板是否暴露在公网，并考虑开启两步验证（TOTP）与登录 IP 白名单。",
            username,
            FAILURE_WINDOW_SECS / 60,
            FAILURE_THRESHOLD,
            ip_text
        );
        notify_if_enabled(state, "login_failed", &text).await;
    }
}

/// 登录成功：清零失败计数；若来源 IP 是此前没出现过的新 IP → 发「新 IP 登录」提醒。
pub async fn record_success(state: &AppState, user_id: i64, username: &str, ip: Option<IpAddr>) {
    {
        let mut map = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&username.trim().to_ascii_lowercase());
    }
    let Some(ip) = ip else {
        return;
    };
    let ip_s = ip.to_string();
    let key = format!("{KNOWN_IPS_KEY_PREFIX}{user_id}");
    let mut list: Vec<String> = state
        .db
        .get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if list.iter().any(|x| x == &ip_s) {
        return;
    }
    if list.is_empty() {
        list.push(ip_s);
    } else {
        if !ip.is_loopback() {
            let text = format!(
                "【RelayPanel 安全提醒】新 IP 登录\n用户 {} 从新 IP {} 登录了管理面板。\n如非本人操作，请立即修改密码，并在「安全中心」检查会话列表、撤销可疑会话。",
                username, ip_s
            );
            notify_if_enabled(state, "login_new_ip", &text).await;
        }
        list.push(ip_s);
        if list.len() > MAX_KNOWN_IPS {
            let extra = list.len() - MAX_KNOWN_IPS;
            list.drain(0..extra);
        }
    }
    if let Ok(raw) = serde_json::to_string(&list) {
        let _ = state.db.set(&key, &raw).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(sec: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 7, 10, 0, 0).unwrap() + chrono::Duration::seconds(sec)
    }

    #[test]
    fn fifth_failure_in_window_alerts_once() {
        let mut b = FailureBucket::default();
        assert!(!b.bump(at(0)));
        assert!(!b.bump(at(10)));
        assert!(!b.bump(at(20)));
        assert!(!b.bump(at(30)));
        assert!(b.bump(at(40)), "5th failure alerts");
        assert!(!b.bump(at(50)), "not again inside the same window");
        assert_eq!(b.count, 6);
    }

    #[test]
    fn window_expiry_resets_the_counter() {
        let mut b = FailureBucket::default();
        for i in 0..4 {
            assert!(!b.bump(at(i)));
        }
        assert!(b.bump(at(4)), "5th failure alerts");
        // After 10 minutes the window restarts: the next failure counts from 1.
        assert!(!b.bump(at(4 + FAILURE_WINDOW_SECS)));
        assert_eq!(b.count, 1);
        assert!(!b.alerted);
    }
}
