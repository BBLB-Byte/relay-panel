//! Live connection list: aggregates the per-node `connection_list` snapshot
//! from `node_status:*` rows into one admin-only, filterable table.
//!
//! Nodes report at most `MAX_REPORTED_CONNECTIONS` entries with every status
//! report (default every 10 s). The panel joins each entry with rule / group /
//! node-label names here so the frontend gets a ready-to-render table.

use crate::api::middleware::AdminOnly;
use crate::api::AppState;
use crate::db::repo::ResourceScope;
use axum::extract::{Query, State};
use axum::Json;
use relay_shared::protocol::{ApiResponse, ConnectionSnapshot};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Query filters for `GET /api/v1/admin/connections`. Every field is optional;
/// absent (or empty) means "no filter on this dimension".
#[derive(Debug, Default, Deserialize)]
pub struct ConnectionsQuery {
    pub rule_id: Option<i64>,
    pub group_id: Option<i64>,
    pub node_id: Option<String>,
    pub protocol: Option<String>,
}

/// One live connection row returned to the frontend.
#[derive(Debug, Serialize)]
pub struct LiveConnectionRow {
    /// Node-local connection id (unique per node only).
    pub id: String,
    pub group_id: i64,
    pub group_name: String,
    pub node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_label: Option<String>,
    pub rule_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    pub protocol: String,
    pub client: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub connected_secs: u64,
}

#[derive(Debug, Serialize)]
pub struct LiveConnectionsResponse {
    /// Server time when this snapshot was assembled (RFC3339).
    pub generated_at: String,
    /// Number of rows after filtering.
    pub total: usize,
    /// Online nodes whose status rows were scanned for this snapshot.
    pub online_nodes: usize,
    pub connections: Vec<LiveConnectionRow>,
}

/// GET /api/v1/admin/connections?rule_id=&group_id=&node_id=&protocol=
///
/// ADMIN ONLY. Reads the per-node `connection_list` snapshot each node attaches
/// to its periodic status report. Rows from nodes that are not currently online
/// are skipped: whatever they last reported is stale by definition.
pub async fn list_connections(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Query(q): Query<ConnectionsQuery>,
) -> Json<ApiResponse<LiveConnectionsResponse>> {
    let rows = match state.db.scan_prefix("node_status:").await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("list_connections: scan_prefix failed: {}", e);
            return Json(ApiResponse {
                code: 500,
                message: "数据库错误".into(),
                data: None,
            });
        }
    };

    let now = chrono::Utc::now();
    let group_names: HashMap<i64, String> = state
        .db
        .list_groups(&ResourceScope::All)
        .await
        .map(|groups| groups.into_iter().map(|g| (g.id, g.name)).collect())
        .unwrap_or_else(|e| {
            tracing::warn!("list_connections: list_groups failed: {}", e);
            HashMap::new()
        });
    let rule_names: HashMap<i64, String> = state
        .db
        .list_rules(&ResourceScope::All)
        .await
        .map(|rules| rules.into_iter().map(|r| (r.id, r.name)).collect())
        .unwrap_or_else(|e| {
            tracing::warn!("list_connections: list_rules failed: {}", e);
            HashMap::new()
        });
    let labels = crate::service::node_labels::all_labels(state.db.as_ref())
        .await
        .unwrap_or_default();

    let protocol_filter = q
        .protocol
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let node_filter = q
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut connections: Vec<LiveConnectionRow> = Vec::new();
    let mut online_nodes = 0usize;

    for (key, raw) in rows {
        let Some((group_id, node_id_from_key)) = crate::api::stats::parse_status_key(&key) else {
            continue;
        };
        if let Some(want) = q.group_id {
            if want != group_id {
                continue;
            }
        }
        // Stale rows from offline nodes are not "live": the connections they
        // last reported are most likely already gone.
        if !crate::api::stats::status_is_online(&raw, now) {
            continue;
        }
        online_nodes += 1;

        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(list) = value.get("connection_list").and_then(|v| v.as_array()) else {
            // Older node: it reports no per-connection details.
            continue;
        };

        let node_id = node_id_from_key
            .map(str::to_string)
            .or_else(|| {
                value
                    .get("node_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        if let Some(want) = node_filter {
            if node_id != want {
                continue;
            }
        }
        let node_label = labels.get(&format!("{group_id}:{node_id}")).cloned();
        let group_name = group_names
            .get(&group_id)
            .cloned()
            .unwrap_or_else(|| format!("Group {group_id}"));

        for item in list {
            let Ok(conn) = serde_json::from_value::<ConnectionSnapshot>(item.clone()) else {
                continue;
            };
            if let Some(want) = q.rule_id {
                if conn.rule_id != want {
                    continue;
                }
            }
            if let Some(want) = &protocol_filter {
                if conn.protocol.to_ascii_lowercase() != *want {
                    continue;
                }
            }
            connections.push(LiveConnectionRow {
                id: conn.id,
                group_id,
                group_name: group_name.clone(),
                node_id: node_id.clone(),
                node_label: node_label.clone(),
                rule_id: conn.rule_id,
                rule_name: rule_names.get(&conn.rule_id).cloned(),
                protocol: conn.protocol,
                client: conn.client,
                target: conn.target,
                connected_secs: conn.connected_secs,
            });
        }
    }

    connections.sort_by(|a, b| {
        a.group_id
            .cmp(&b.group_id)
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| b.connected_secs.cmp(&a.connected_secs))
            .then_with(|| a.node_id.cmp(&b.node_id))
            .then_with(|| a.client.cmp(&b.client))
    });
    let total = connections.len();

    Json(ApiResponse::success(LiveConnectionsResponse {
        generated_at: now.to_rfc3339(),
        total,
        online_nodes,
        connections,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::system::ReleaseCache;
    use crate::api::ws::NodeConnections;
    use crate::config::Config;
    use crate::db::schema::SCHEMA_SQL;
    use crate::db::sqlite_repo::SqliteRepository;
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::SqlitePool;
    use std::sync::Arc;

    async fn test_state() -> (AppState, SqlitePool) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect memory db");
        sqlx::query(SCHEMA_SQL)
            .execute(&pool)
            .await
            .expect("create schema");
        let state = AppState {
            db: Arc::new(SqliteRepository::new(pool.clone())),
            config: Config {
                database_path: "sqlite::memory:".into(),
                listen: "127.0.0.1:0".into(),
                key: "test-key".into(),
                jwt_secret: "test-secret".into(),
                public_dir: "public".into(),
                public_panel_url: String::new(),
                cors_origins: vec![],
                geoip_enabled: false,
                geoip_cache_ttl: 604_800,
            },
            release_cache: ReleaseCache::new(),
            node_connections: NodeConnections::new(),
            diagnose: crate::api::diagnose::DiagnoseRegistry::new(),
            geoip_in_flight: Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new())),
        };
        (state, pool)
    }

    async fn seed(pool: &SqlitePool) {
        // SCHEMA_SQL already seeds the admin user (id 1); only add the group
        // and the two rules the connection rows refer to.
        for sql in [
            "UPDATE users SET admin = 1, all_device_groups = 1 WHERE id = 1",
            "INSERT INTO device_groups (id, name, group_type, token, uid, hidden) VALUES (10, '香港', 'in', 'tok', 1, 0)",
            "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
             VALUES (100, 'SSH', 1, 20000, 10, '127.0.0.1', 22)",
            "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
             VALUES (101, 'HTTPS', 1, 20001, 10, '127.0.0.1', 443)",
        ] {
            sqlx::query(sql).execute(pool).await.unwrap();
        }
    }

    fn conn(
        id: &str,
        rule_id: i64,
        protocol: &str,
        client: &str,
        target: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "rule_id": rule_id,
            "protocol": protocol,
            "client": client,
            "target": target,
            "connected_secs": 42,
        })
    }

    async fn put_status(
        pool: &SqlitePool,
        key: &str,
        node_id: &str,
        age_secs: i64,
        list: serde_json::Value,
    ) {
        let last_seen = (chrono::Utc::now() - chrono::Duration::seconds(age_secs)).to_rfc3339();
        let status = serde_json::json!({
            "node_id": node_id,
            "last_seen": last_seen,
            "connection_list": list,
        });
        sqlx::query("INSERT INTO kvs (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(status.to_string())
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn lists_online_connections_and_filters_by_rule() {
        let (state, pool) = test_state().await;
        seed(&pool).await;
        put_status(
            &pool,
            "node_status:10:n1",
            "n1",
            1,
            serde_json::json!([
                conn("tcp-1", 100, "tcp", "203.0.113.5:51234", "10.0.0.2:22"),
                conn("tcp-2", 101, "tls", "203.0.113.6:40000", "10.0.0.2:443"),
            ]),
        )
        .await;
        // Offline node: its stale list must not be shown.
        put_status(
            &pool,
            "node_status:10:n2",
            "n2",
            600,
            serde_json::json!([conn("tcp-3", 100, "tcp", "203.0.113.7:1", "10.0.0.2:22")]),
        )
        .await;

        let all = list_connections(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Query(ConnectionsQuery::default()),
        )
        .await
        .0;
        assert_eq!(all.code, 0);
        let data = all.data.unwrap();
        assert_eq!(data.total, 2);
        assert_eq!(data.online_nodes, 1);
        assert_eq!(data.connections[0].group_name, "香港");
        assert_eq!(data.connections[0].rule_name.as_deref(), Some("SSH"));
        assert_eq!(data.connections[0].target.as_deref(), Some("10.0.0.2:22"));
        assert_eq!(data.connections[1].rule_name.as_deref(), Some("HTTPS"));

        // Filter by rule id.
        let by_rule = list_connections(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Query(ConnectionsQuery {
                rule_id: Some(101),
                ..Default::default()
            }),
        )
        .await
        .0
        .data
        .unwrap();
        assert_eq!(by_rule.total, 1);
        assert_eq!(by_rule.connections[0].protocol, "tls");

        // Filter by protocol.
        let by_proto = list_connections(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Query(ConnectionsQuery {
                protocol: Some("TCP".into()),
                ..Default::default()
            }),
        )
        .await
        .0
        .data
        .unwrap();
        assert_eq!(by_proto.total, 1);
        assert_eq!(by_proto.connections[0].rule_id, 100);

        // Filter by a group with no online nodes.
        let by_group = list_connections(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Query(ConnectionsQuery {
                group_id: Some(99),
                ..Default::default()
            }),
        )
        .await
        .0
        .data
        .unwrap();
        assert_eq!(by_group.total, 0);
        assert_eq!(by_group.online_nodes, 0);
    }

    #[tokio::test]
    async fn node_status_board_strips_connection_list() {
        use crate::api::middleware::AuthUser;
        let (state, pool) = test_state().await;
        seed(&pool).await;
        put_status(
            &pool,
            "node_status:10:n1",
            "n1",
            1,
            serde_json::json!([conn(
                "tcp-1",
                100,
                "tcp",
                "203.0.113.5:51234",
                "10.0.0.2:22"
            )]),
        )
        .await;

        let board = crate::api::stats::get_node_status(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
        )
        .await
        .0
        .data
        .unwrap();
        assert_eq!(board.len(), 1);
        assert!(
            board[0].get("connection_list").is_none(),
            "the node-status board must not carry the per-connection snapshot"
        );
    }
}
