//! Panel-side health checks and node diagnostics.
//!
//! Probes run from the panel process so they work without changing the node
//! wire protocol. HTTP(S), TCP and UDP targets are supported. Results and
//! small rolling histories are stored in KVS, alongside per-node availability
//! counters for the diagnostics table.

use crate::api::AppState;
use crate::db::repo::{KvsRepository, ResourceScope};
use crate::db::Repository;
use once_cell::sync::Lazy;
use relay_shared::protocol::CONFIG_PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub const TARGETS_KEY: &str = "health:checks";
pub const RESULTS_KEY: &str = "health:results";
pub const HISTORY_PREFIX: &str = "health:history:";
pub const NODE_AVAIL_PREFIX: &str = "health:node_avail:";

const MAX_TARGETS: usize = 20;
const MAX_HISTORY: usize = 100;
const MAX_TARGET_LEN: usize = 512;
const MAX_NAME_LEN: usize = 64;
const DEFAULT_INTERVAL_SECS: u32 = 30;
const DEFAULT_TIMEOUT_SECS: u32 = 5;
const DEFAULT_FAILURE_THRESHOLD: u32 = 3;

static HEALTH_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static RUNNING: AtomicBool = AtomicBool::new(false);

fn default_interval() -> u32 {
    DEFAULT_INTERVAL_SECS
}
fn default_timeout() -> u32 {
    DEFAULT_TIMEOUT_SECS
}
fn default_threshold() -> u32 {
    DEFAULT_FAILURE_THRESHOLD
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthCheckTarget {
    pub id: String,
    pub name: String,
    /// "http" | "https" | "tcp" | "udp"
    pub kind: String,
    /// Full URL for http(s), hostname/IP for tcp/udp.
    pub target: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default = "default_interval")]
    pub interval_secs: u32,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u32,
    #[serde(default = "default_threshold")]
    pub failure_threshold: u32,
    /// If the target keeps failing, restart this rule on its group's nodes.
    #[serde(default)]
    pub auto_restart_rule_id: Option<i64>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthCheckResult {
    pub target_id: String,
    pub checked_at: String,
    pub success: bool,
    pub latency_ms: Option<f64>,
    pub status_code: Option<u16>,
    pub error: Option<String>,
    pub consecutive_failures: u32,
    pub auto_restarted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthCheckHistoryEntry {
    pub checked_at: String,
    pub success: bool,
    pub latency_ms: Option<f64>,
    pub status_code: Option<u16>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AvailabilityDay {
    pub date: String,
    pub up_samples: u32,
    pub total_samples: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NodeAvailability {
    pub days: Vec<AvailabilityDay>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeHealthDiagnostic {
    pub node_id: String,
    pub group_id: i64,
    pub group_name: String,
    pub online: bool,
    pub last_seen: Option<String>,
    pub offline_reason: String,
    pub listener_errors: usize,
    pub node_version: Option<String>,
    pub protocol_ok: bool,
    pub availability_7d_percent: Option<f64>,
    pub availability_7d_samples: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthCheckOverview {
    pub targets: Vec<HealthCheckTarget>,
    pub results: Vec<HealthCheckResult>,
    pub nodes: Vec<NodeHealthDiagnostic>,
}

struct ProbeOutcome {
    success: bool,
    latency_ms: Option<f64>,
    status_code: Option<u16>,
    error: Option<String>,
}

fn parse_json<T: for<'de> Deserialize<'de> + Default>(raw: Option<String>) -> T {
    raw.and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

pub async fn load_targets<R: KvsRepository + ?Sized>(db: &R) -> Vec<HealthCheckTarget> {
    parse_json(db.get(TARGETS_KEY).await.ok().flatten())
}

pub async fn save_targets<R: KvsRepository + ?Sized>(
    db: &R,
    targets: &[HealthCheckTarget],
) -> Result<(), String> {
    let raw = serde_json::to_string(targets).map_err(|e| e.to_string())?;
    db.set(TARGETS_KEY, &raw).await.map_err(|e| e.to_string())
}

pub async fn load_results<R: KvsRepository + ?Sized>(db: &R) -> HashMap<String, HealthCheckResult> {
    parse_json(db.get(RESULTS_KEY).await.ok().flatten())
}

async fn save_results<R: KvsRepository + ?Sized>(
    db: &R,
    results: &HashMap<String, HealthCheckResult>,
) -> Result<(), String> {
    let raw = serde_json::to_string(results).map_err(|e| e.to_string())?;
    db.set(RESULTS_KEY, &raw).await.map_err(|e| e.to_string())
}

fn normalize_target(mut target: HealthCheckTarget) -> Result<HealthCheckTarget, String> {
    target.name = target.name.trim().to_string();
    target.kind = target.kind.trim().to_ascii_lowercase();
    target.target = target.target.trim().to_string();
    if target.id.trim().is_empty() {
        target.id = uuid::Uuid::new_v4().to_string();
    }
    if target.name.is_empty() || target.name.chars().count() > MAX_NAME_LEN {
        return Err(format!("探测名称必须为 1-{MAX_NAME_LEN} 个字符"));
    }
    if !matches!(target.kind.as_str(), "http" | "https" | "tcp" | "udp") {
        return Err("探测类型只能是 http、https、tcp 或 udp".into());
    }
    if target.target.is_empty() || target.target.len() > MAX_TARGET_LEN {
        return Err("目标地址不能为空且不能超过 512 个字符".into());
    }
    if matches!(target.kind.as_str(), "http" | "https") {
        let url = reqwest::Url::parse(&target.target).map_err(|_| "HTTP(S) 目标必须是完整 URL")?;
        let scheme = if target.kind == "https" {
            "https"
        } else {
            "http"
        };
        if url.scheme() != scheme || url.host_str().is_none() {
            return Err(format!("{scheme} 探测地址必须以 {scheme}:// 开头"));
        }
        target.port = url.port();
    } else {
        let port = target
            .port
            .ok_or_else(|| "TCP/UDP 探测必须填写端口".to_string())?;
        if port == 0 {
            return Err("端口必须在 1-65535 之间".into());
        }
        if target.target.contains(':') || target.target.contains('/') {
            return Err("TCP/UDP 目标只填写主机名或 IP，端口单独填写".into());
        }
    }
    if target.interval_secs < 10 || target.interval_secs > 3600 {
        return Err("检测间隔必须在 10-3600 秒之间".into());
    }
    if target.timeout_secs < 1 || target.timeout_secs > 60 {
        return Err("超时时间必须在 1-60 秒之间".into());
    }
    if target.failure_threshold < 1 || target.failure_threshold > 20 {
        return Err("连续失败阈值必须在 1-20 之间".into());
    }
    Ok(target)
}

pub fn normalize_targets(targets: &[HealthCheckTarget]) -> Result<Vec<HealthCheckTarget>, String> {
    if targets.len() > MAX_TARGETS {
        return Err(format!("最多只能配置 {MAX_TARGETS} 个健康检查目标"));
    }
    let mut out = Vec::with_capacity(targets.len());
    let mut ids = std::collections::HashSet::new();
    for target in targets {
        let normalized = normalize_target(target.clone())?;
        if !ids.insert(normalized.id.clone()) {
            return Err("健康检查目标 ID 重复".into());
        }
        out.push(normalized);
    }
    Ok(out)
}

fn host_port(target: &HealthCheckTarget) -> String {
    let host = target.target.as_str();
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{}", target.port.unwrap_or(0))
    } else {
        format!("{host}:{}", target.port.unwrap_or(0))
    }
}

fn client() -> &'static reqwest::Client {
    static CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
        reqwest::Client::builder()
            .user_agent(format!("RelayPanel/{}", crate::config::app_version()))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });
    &CLIENT
}

async fn probe(target: &HealthCheckTarget) -> ProbeOutcome {
    let timeout = Duration::from_secs(u64::from(target.timeout_secs));
    let start = Instant::now();
    match target.kind.as_str() {
        "http" | "https" => {
            let fut = client().get(&target.target).timeout(timeout).send();
            match tokio::time::timeout(timeout, fut).await {
                Err(_) => ProbeOutcome {
                    success: false,
                    latency_ms: None,
                    status_code: None,
                    error: Some("请求超时".into()),
                },
                Ok(Err(e)) => ProbeOutcome {
                    success: false,
                    latency_ms: Some(start.elapsed().as_secs_f64() * 1000.0),
                    status_code: None,
                    error: Some(e.to_string().chars().take(240).collect()),
                },
                Ok(Ok(resp)) => {
                    let status = resp.status().as_u16();
                    ProbeOutcome {
                        success: (200..400).contains(&status),
                        latency_ms: Some(start.elapsed().as_secs_f64() * 1000.0),
                        status_code: Some(status),
                        error: (!(200..400).contains(&status)).then(|| format!("HTTP {status}")),
                    }
                }
            }
        }
        "tcp" => {
            let addr = host_port(target);
            match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(&addr)).await {
                Err(_) => ProbeOutcome {
                    success: false,
                    latency_ms: None,
                    status_code: None,
                    error: Some("TCP 连接超时".into()),
                },
                Ok(Err(e)) => ProbeOutcome {
                    success: false,
                    latency_ms: Some(start.elapsed().as_secs_f64() * 1000.0),
                    status_code: None,
                    error: Some(e.to_string().chars().take(240).collect()),
                },
                Ok(Ok(_)) => ProbeOutcome {
                    success: true,
                    latency_ms: Some(start.elapsed().as_secs_f64() * 1000.0),
                    status_code: None,
                    error: None,
                },
            }
        }
        "udp" => {
            let addr = host_port(target);
            let bind = if addr.starts_with('[') {
                "[::]:0"
            } else {
                "0.0.0.0:0"
            };
            let socket = match tokio::net::UdpSocket::bind(bind).await {
                Ok(s) => s,
                Err(e) => {
                    return ProbeOutcome {
                        success: false,
                        latency_ms: None,
                        status_code: None,
                        error: Some(format!("创建 UDP 套接字失败：{e}")),
                    }
                }
            };
            let connect = tokio::time::timeout(timeout, socket.connect(&addr)).await;
            if !matches!(connect, Ok(Ok(()))) {
                return ProbeOutcome {
                    success: false,
                    latency_ms: None,
                    status_code: None,
                    error: Some("UDP 目标地址无法解析或连接失败".into()),
                };
            }
            let fut = async {
                socket.send(b"relaypanel-health").await?;
                let mut buf = [0u8; 256];
                let (n, _) = socket.recv_from(&mut buf).await?;
                Ok::<usize, std::io::Error>(n)
            };
            match tokio::time::timeout(timeout, fut).await {
                Err(_) => ProbeOutcome {
                    success: false,
                    latency_ms: None,
                    status_code: None,
                    error: Some("UDP 探测未收到响应（目标需对探测包回包）".into()),
                },
                Ok(Err(e)) => ProbeOutcome {
                    success: false,
                    latency_ms: Some(start.elapsed().as_secs_f64() * 1000.0),
                    status_code: None,
                    error: Some(e.to_string().chars().take(240).collect()),
                },
                Ok(Ok(_)) => ProbeOutcome {
                    success: true,
                    latency_ms: Some(start.elapsed().as_secs_f64() * 1000.0),
                    status_code: None,
                    error: None,
                },
            }
        }
        _ => ProbeOutcome {
            success: false,
            latency_ms: None,
            status_code: None,
            error: Some("未知探测类型".into()),
        },
    }
}

async fn record_outcome(
    state: &AppState,
    target: &HealthCheckTarget,
    outcome: ProbeOutcome,
) -> Result<HealthCheckResult, String> {
    let mut result = {
        let _guard = HEALTH_LOCK.lock().await;
        let mut results = load_results(state.db.as_ref()).await;
        let previous = results
            .get(&target.id)
            .map(|r| r.consecutive_failures)
            .unwrap_or(0);
        let consecutive = if outcome.success {
            0
        } else {
            previous.saturating_add(1)
        };
        let result = HealthCheckResult {
            target_id: target.id.clone(),
            checked_at: chrono::Utc::now().to_rfc3339(),
            success: outcome.success,
            latency_ms: outcome.latency_ms,
            status_code: outcome.status_code,
            error: outcome.error,
            consecutive_failures: consecutive,
            auto_restarted: false,
        };
        results.insert(target.id.clone(), result.clone());
        save_results(state.db.as_ref(), &results).await?;
        let history_key = format!("{HISTORY_PREFIX}{}", target.id);
        let mut history: Vec<HealthCheckHistoryEntry> =
            parse_json(state.db.get(&history_key).await.ok().flatten());
        history.push(HealthCheckHistoryEntry {
            checked_at: result.checked_at.clone(),
            success: result.success,
            latency_ms: result.latency_ms,
            status_code: result.status_code,
            error: result.error.clone(),
        });
        if history.len() > MAX_HISTORY {
            let drop = history.len() - MAX_HISTORY;
            history.drain(0..drop);
        }
        if let Ok(raw) = serde_json::to_string(&history) {
            let _ = state.db.set(&history_key, &raw).await;
        }
        result
    };

    let reached_threshold =
        !result.success && result.consecutive_failures == target.failure_threshold.max(1);
    if reached_threshold {
        if let Some(rule_id) = target.auto_restart_rule_id {
            if let Ok(Some(rule)) = state.db.find_rule_by_id(rule_id, &ResourceScope::All).await {
                let request_id = format!(
                    "health-{}-{}",
                    target.id,
                    chrono::Utc::now().timestamp_millis()
                );
                if let Ok(nodes) = crate::api::restart::dispatch_restart(
                    state,
                    rule.id,
                    rule.device_group_in,
                    &request_id,
                )
                .await
                {
                    let reached = nodes
                        .iter()
                        .filter(|n| {
                            matches!(n, crate::api::restart::NodeRestartStatus::Restarted { .. })
                        })
                        .count();
                    if reached > 0 {
                        result.auto_restarted = true;
                        let _guard = HEALTH_LOCK.lock().await;
                        let mut results = load_results(state.db.as_ref()).await;
                        results.insert(target.id.clone(), result.clone());
                        let _ = save_results(state.db.as_ref(), &results).await;
                        crate::service::audit::record(
                            state,
                            None,
                            "health_auto_restart",
                            "rule",
                            rule.id,
                            &format!(
                                "健康检查「{}」连续失败，已下发重启规则（{} 个节点收到命令）",
                                target.name, reached
                            ),
                        )
                        .await;
                    }
                }
            }
        }
    }
    Ok(result)
}
pub async fn run_target_now(
    state: &AppState,
    target: &HealthCheckTarget,
) -> Result<HealthCheckResult, String> {
    let outcome = probe(target).await;
    record_outcome(state, target, outcome).await
}

fn parse_rfc3339(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

async fn run_due_checks(state: &AppState) {
    let targets = load_targets(state.db.as_ref()).await;
    if targets.is_empty() {
        return;
    }
    let now = chrono::Utc::now();
    let results = load_results(state.db.as_ref()).await;
    let due: Vec<HealthCheckTarget> = targets
        .into_iter()
        .filter(|t| t.enabled)
        .filter(|t| {
            results
                .get(&t.id)
                .and_then(|r| parse_rfc3339(&r.checked_at))
                .is_none_or(|last| (now - last).num_seconds() >= i64::from(t.interval_secs))
        })
        .collect();
    if due.is_empty() {
        return;
    }
    let handles: Vec<_> = due
        .into_iter()
        .map(|target| {
            tokio::spawn(async move {
                let outcome = probe(&target).await;
                (target, outcome)
            })
        })
        .collect();
    let outputs = futures_util::future::join_all(handles).await;
    for (target, outcome) in outputs.into_iter().flatten() {
        if let Err(e) = record_outcome(state, &target, outcome).await {
            tracing::warn!(
                "health check: recording result for {} failed: {}",
                target.name,
                e
            );
        }
    }
}

fn today_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

async fn sample_node_availability(db: &dyn Repository) {
    let now = chrono::Utc::now();
    let rows = match db.scan_prefix("node_status:").await {
        Ok(v) => v,
        Err(_) => return,
    };
    let today = today_utc();
    for (key, raw) in rows {
        let Some(suffix) = key.strip_prefix("node_status:") else {
            continue;
        };
        let online = crate::api::stats::status_is_online(&raw, now);
        let avail_key = format!("{NODE_AVAIL_PREFIX}{suffix}");
        let mut avail: NodeAvailability = parse_json(db.get(&avail_key).await.ok().flatten());
        if let Some(day) = avail.days.iter_mut().find(|d| d.date == today) {
            day.total_samples = day.total_samples.saturating_add(1);
            if online {
                day.up_samples = day.up_samples.saturating_add(1);
            }
        } else {
            avail.days.push(AvailabilityDay {
                date: today.clone(),
                up_samples: u32::from(online),
                total_samples: 1,
            });
        }
        avail.days.sort_by(|a, b| a.date.cmp(&b.date));
        if avail.days.len() > 7 {
            let drop = avail.days.len() - 7;
            avail.days.drain(0..drop);
        }
        if let Ok(raw) = serde_json::to_string(&avail) {
            let _ = db.set(&avail_key, &raw).await;
        }
    }
}

async fn availability_for(db: &dyn Repository, suffix: &str) -> (Option<f64>, u32) {
    let avail: NodeAvailability = parse_json(
        db.get(&format!("{NODE_AVAIL_PREFIX}{suffix}"))
            .await
            .ok()
            .flatten(),
    );
    let total: u32 = avail.days.iter().map(|d| d.total_samples).sum();
    let up: u32 = avail.days.iter().map(|d| d.up_samples).sum();
    if total == 0 {
        (None, 0)
    } else {
        (Some(up as f64 * 100.0 / total as f64), total)
    }
}

pub async fn node_diagnostics(db: &dyn Repository) -> Vec<NodeHealthDiagnostic> {
    let groups = db
        .list_groups(&ResourceScope::All)
        .await
        .unwrap_or_default();
    let group_names: HashMap<i64, String> = groups.into_iter().map(|g| (g.id, g.name)).collect();
    let rows = db.scan_prefix("node_status:").await.unwrap_or_default();
    let now = chrono::Utc::now();
    let mut out = Vec::new();
    for (key, raw) in rows {
        let Some((group_id, node_suffix)) = crate::api::stats::parse_status_key(&key) else {
            continue;
        };
        let suffix = key.strip_prefix("node_status:").unwrap_or(&key).to_string();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        let node_id = value
            .get("node_id")
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string)
            .or_else(|| node_suffix.map(str::to_string))
            .unwrap_or_else(|| format!("group:{group_id}"));
        let last_seen = value
            .get("last_seen")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let online = crate::api::stats::status_is_online(&raw, now);
        let listener_errors = value
            .get("listener_errors")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        let node_version = value
            .get("node_version")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let protocol = value
            .get("config_protocol_version")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
        let protocol_ok = protocol == Some(CONFIG_PROTOCOL_VERSION);
        let offline_reason = if online {
            if listener_errors > 0 {
                format!("在线，但有 {listener_errors} 个监听异常")
            } else if !protocol_ok {
                "在线，但配置协议不兼容".into()
            } else {
                "正常".into()
            }
        } else if last_seen.is_none() {
            "离线：缺少 last_seen 上报".into()
        } else {
            let age = crate::api::stats::status_last_seen(&raw)
                .map(|t| (now - t).num_seconds().max(0))
                .unwrap_or(0);
            let mut reason = format!("离线：已超过 {age} 秒未上报");
            if !protocol_ok {
                reason.push_str("（配置协议不兼容）");
            }
            if listener_errors > 0 {
                reason.push_str(&format!("（监听异常 {listener_errors} 项）"));
            }
            reason
        };
        let (availability_7d_percent, availability_7d_samples) =
            availability_for(db, &suffix).await;
        out.push(NodeHealthDiagnostic {
            node_id,
            group_id,
            group_name: group_names
                .get(&group_id)
                .cloned()
                .unwrap_or_else(|| format!("#{group_id}")),
            online,
            last_seen,
            offline_reason,
            listener_errors,
            node_version,
            protocol_ok,
            availability_7d_percent,
            availability_7d_samples,
        });
    }
    out.sort_by(|a, b| a.group_id.cmp(&b.group_id).then(a.node_id.cmp(&b.node_id)));
    out
}

pub async fn overview(db: &dyn Repository) -> HealthCheckOverview {
    let targets = load_targets(db).await;
    let result_map = load_results(db).await;
    let mut results: Vec<HealthCheckResult> = targets
        .iter()
        .filter_map(|t| result_map.get(&t.id).cloned())
        .collect();
    results.sort_by(|a, b| b.checked_at.cmp(&a.checked_at));
    HealthCheckOverview {
        targets,
        results,
        nodes: node_diagnostics(db).await,
    }
}

fn tick_interval() -> Duration {
    Duration::from_secs(10)
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(tick_interval());
        loop {
            timer.tick().await;
            if RUNNING.swap(true, Ordering::AcqRel) {
                continue;
            }
            run_due_checks(&state).await;
            sample_node_availability(state.db.as_ref()).await;
            RUNNING.store(false, Ordering::Release);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_normalized_and_duplicate_ids_rejected() {
        let target = HealthCheckTarget {
            id: String::new(),
            name: " API ".into(),
            kind: "HTTPS".into(),
            target: "https://example.com/health".into(),
            port: None,
            interval_secs: 30,
            timeout_secs: 5,
            failure_threshold: 3,
            auto_restart_rule_id: None,
            enabled: true,
        };
        let out = normalize_targets(&[target]).unwrap();
        assert_eq!(out[0].name, "API");
        assert_eq!(out[0].kind, "https");
        assert!(!out[0].id.is_empty());
        let mut again = out.clone();
        again[0].id = "same".into();
        let mut second = out[0].clone();
        second.id = "same".into();
        second.name = "另一个".into();
        assert!(normalize_targets(&[again[0].clone(), second]).is_err());
    }

    #[test]
    fn http_urls_must_match_their_kind() {
        let target = HealthCheckTarget {
            id: "x".into(),
            name: "API".into(),
            kind: "http".into(),
            target: "https://example.com".into(),
            port: None,
            interval_secs: 30,
            timeout_secs: 5,
            failure_threshold: 3,
            auto_restart_rule_id: None,
            enabled: true,
        };
        assert!(normalize_targets(&[target]).is_err());
    }
}
