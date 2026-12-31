//! Prometheus-compatible metrics exposition.
//!
//! `/metrics` is intentionally read-only and aggregate-only: it never includes
//! node tokens, credentials, audit details or per-session data. Operators can
//! scrape it directly or put it behind their reverse proxy.

use crate::api::AppState;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use std::fmt::Write;

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn push_metric(out: &mut String, name: &str, labels: &[(&str, String)], value: &str) {
    out.push_str(name);
    if !labels.is_empty() {
        out.push('{');
        for (i, (key, value)) in labels.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{key}=\"{}\"", escape_label(value));
        }
        out.push('}');
    }
    out.push(' ');
    out.push_str(value);
    out.push('\n');
}

async fn render(state: &AppState) -> String {
    let mut out = String::new();
    out.push_str("# HELP relay_panel_info RelayPanel build information.\n");
    out.push_str("# TYPE relay_panel_info gauge\n");
    push_metric(
        &mut out,
        "relay_panel_info",
        &[("version", crate::config::app_version().to_string())],
        "1",
    );
    out.push_str("# TYPE relay_panel_up gauge\n");
    push_metric(&mut out, "relay_panel_up", &[], "1");

    let rules = state
        .db
        .list_rules(&crate::db::repo::ResourceScope::All)
        .await
        .unwrap_or_default();
    let paused = rules.iter().filter(|r| r.paused).count();
    out.push_str("# TYPE relay_panel_rules_total gauge\n");
    push_metric(
        &mut out,
        "relay_panel_rules_total",
        &[],
        &rules.len().to_string(),
    );
    out.push_str("# TYPE relay_panel_rules_paused gauge\n");
    push_metric(
        &mut out,
        "relay_panel_rules_paused",
        &[],
        &paused.to_string(),
    );
    out.push_str("# TYPE relay_panel_rule_traffic_bytes gauge\n");
    for rule in &rules {
        push_metric(
            &mut out,
            "relay_panel_rule_traffic_bytes",
            &[
                ("rule_id", rule.id.to_string()),
                ("name", rule.name.clone()),
            ],
            &rule.traffic_used.to_string(),
        );
    }

    let now = chrono::Utc::now();
    let since = (now - chrono::Duration::hours(24))
        .format("%Y-%m-%d %H:00:00")
        .to_string();
    if let Ok(history) = state
        .db
        .query_traffic_history(None, None, &since, false)
        .await
    {
        let upload: i64 = history.iter().map(|b| b.real_upload).sum();
        let download: i64 = history.iter().map(|b| b.real_download).sum();
        out.push_str("# TYPE relay_panel_traffic_upload_bytes_24h gauge\n");
        push_metric(
            &mut out,
            "relay_panel_traffic_upload_bytes_24h",
            &[],
            &upload.to_string(),
        );
        out.push_str("# TYPE relay_panel_traffic_download_bytes_24h gauge\n");
        push_metric(
            &mut out,
            "relay_panel_traffic_download_bytes_24h",
            &[],
            &download.to_string(),
        );
    }

    let statuses = state
        .db
        .scan_prefix("node_status:")
        .await
        .unwrap_or_default();
    let mut online_nodes = 0usize;
    out.push_str("# TYPE relay_panel_node_online gauge\n");
    out.push_str("# TYPE relay_panel_node_connections gauge\n");
    out.push_str("# TYPE relay_panel_node_cpu_percent gauge\n");
    out.push_str("# TYPE relay_panel_node_memory_percent gauge\n");
    for (key, raw) in &statuses {
        let Some((group_id, _)) = crate::api::stats::parse_status_key(key) else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
        let node_id = value
            .get("node_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| key.trim_start_matches("node_status:").to_string());
        let online = crate::api::stats::status_is_online(raw, now);
        if online {
            online_nodes += 1;
        }
        let labels = [
            ("group_id", group_id.to_string()),
            ("node_id", node_id.clone()),
        ];
        push_metric(
            &mut out,
            "relay_panel_node_online",
            &labels,
            if online { "1" } else { "0" },
        );
        for (field, metric) in [
            ("connections", "relay_panel_node_connections"),
            ("cpu", "relay_panel_node_cpu_percent"),
            ("mem", "relay_panel_node_memory_percent"),
        ] {
            if let Some(v) = value.get(field).and_then(|v| v.as_f64()) {
                push_metric(&mut out, metric, &labels, &format!("{v:.3}"));
            }
        }

        if let Ok(rows) = state
            .db
            .query_latest_latency(&node_id, now.timestamp() - 3600)
            .await
        {
            for row in rows {
                let answered = (row.sent - row.lost).max(0);
                if answered == 0 {
                    continue;
                }
                let avg = row.rtt_sum_ms / answered as f64;
                push_metric(
                    &mut out,
                    "relay_panel_latency_ms",
                    &[
                        ("group_id", group_id.to_string()),
                        ("node_id", node_id.clone()),
                        ("target_id", row.target_id.to_string()),
                    ],
                    &format!("{avg:.3}"),
                );
            }
        }
    }
    out.push_str("# TYPE relay_panel_nodes_online gauge\n");
    push_metric(
        &mut out,
        "relay_panel_nodes_online",
        &[],
        &online_nodes.to_string(),
    );
    out.push_str("# TYPE relay_panel_nodes_total gauge\n");
    push_metric(
        &mut out,
        "relay_panel_nodes_total",
        &[],
        &statuses.len().to_string(),
    );

    let health_targets = crate::service::health_check::load_targets(state.db.as_ref()).await;
    let health_results = crate::service::health_check::load_results(state.db.as_ref()).await;
    out.push_str("# TYPE relay_panel_health_check_up gauge\n");
    out.push_str("# TYPE relay_panel_health_check_latency_ms gauge\n");
    for target in &health_targets {
        let labels = [
            ("name", target.name.clone()),
            ("kind", target.kind.clone()),
            ("target", target.target.clone()),
        ];
        if let Some(result) = health_results.get(&target.id) {
            push_metric(
                &mut out,
                "relay_panel_health_check_up",
                &labels,
                if result.success { "1" } else { "0" },
            );
            if let Some(ms) = result.latency_ms {
                push_metric(
                    &mut out,
                    "relay_panel_health_check_latency_ms",
                    &labels,
                    &format!("{ms:.3}"),
                );
            }
        }
    }

    if let Ok(nodes) = crate::service::traffic_control::list_nodes(state.db.as_ref()).await {
        out.push_str("# TYPE relay_panel_traffic_control_enabled gauge\n");
        out.push_str("# TYPE relay_panel_traffic_control_used_bytes gauge\n");
        out.push_str("# TYPE relay_panel_traffic_control_limit_bytes gauge\n");
        out.push_str("# TYPE relay_panel_traffic_control_over_limit gauge\n");
        for n in &nodes {
            let labels = [
                ("group_id", n.group_id.to_string()),
                ("node_id", n.node_id.clone()),
            ];
            push_metric(
                &mut out,
                "relay_panel_traffic_control_enabled",
                &labels,
                if n.policy.enabled { "1" } else { "0" },
            );
            push_metric(
                &mut out,
                "relay_panel_traffic_control_used_bytes",
                &labels,
                &n.usage.used_bytes.to_string(),
            );
            push_metric(
                &mut out,
                "relay_panel_traffic_control_limit_bytes",
                &labels,
                &n.policy.limit_bytes.max(0).to_string(),
            );
            push_metric(
                &mut out,
                "relay_panel_traffic_control_over_limit",
                &labels,
                if n.usage.over_limit { "1" } else { "0" },
            );
        }
    }

    if let Ok(count) = state.db.count_audit_log(None).await {
        out.push_str("# TYPE relay_panel_audit_entries_total gauge\n");
        push_metric(
            &mut out,
            "relay_panel_audit_entries_total",
            &[],
            &count.to_string(),
        );
    }
    out
}

/// Optional `?token=` for scrapers that cannot send an Authorization header.
#[derive(Debug, Default, serde::Deserialize)]
pub struct MetricsQuery {
    #[serde(default)]
    pub token: Option<String>,
}

/// v1.7.4: when the `METRICS_TOKEN` env var is set (non-empty), scraping needs
/// `Authorization: Bearer <token>` or `?token=<token>`. Unset = open, as before.
fn metrics_token_ok(headers: &axum::http::HeaderMap, q: &MetricsQuery) -> bool {
    let Ok(expected) = std::env::var("METRICS_TOKEN") else {
        return true;
    };
    let expected = expected.trim();
    if expected.is_empty() {
        return true;
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim);
    let given = bearer.or(q.token.as_deref().map(str::trim));
    match given {
        Some(g) => {
            g.len() == expected.len()
                && g.bytes()
                    .zip(expected.bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0
        }
        None => false,
    }
}

/// GET /metrics and GET /api/v1/metrics
///
/// v1.7.4: protected by `METRICS_TOKEN` when that env var is set.
pub async fn metrics(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<MetricsQuery>,
) -> Response {
    if !metrics_token_ok(&headers, &q) {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"metrics\""),
            )],
            "metrics token required\n",
        )
            .into_response();
    }
    let body = render(&state).await;
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::escape_label;

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(escape_label("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
