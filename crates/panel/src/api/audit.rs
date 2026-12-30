//! v1.2.4: read side of the admin audit trail.
//!
//! Write side is `service::audit::record`, called from each destructive handler.

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use super::middleware::AdminOnly;
use super::AppState;
use relay_shared::protocol::ApiResponse;

/// Hard ceiling on page size. A caller asking for 100000 rows would pull the
/// whole year into one JSON body and stall the panel for everyone.
const MAX_LIMIT: i64 = 200;
const DEFAULT_LIMIT: i64 = 50;

/// Hard ceiling on one CSV export. The audit table holds up to a year of rows
/// (tens of thousands at most for a private panel); the cap keeps one request
/// from streaming an unbounded table. The response carries
/// `X-Audit-Export-Truncated: 1` when the cap cut the list short.
const MAX_EXPORT_ROWS: i64 = 100_000;

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    /// Exact action name (`delete_user`, `rotate_group_token`, …). Absent or
    /// empty = all actions.
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
    /// v1.6.1: exact target type filter (`rule`, `node`, `group`, `settings`, `panel`, …).
    #[serde(default)]
    pub target_type: Option<String>,
    /// v1.6.1: `YYYY-MM-DD HH:MM:SS` (UTC) inclusive lower bound.
    #[serde(default)]
    pub from: Option<String>,
    /// v1.6.1: `YYYY-MM-DD HH:MM:SS` (UTC) inclusive upper bound.
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AuditResponse {
    pub items: Vec<crate::db::repo::AuditEntry>,
    /// Total matching the same filter, so the UI can page without guessing.
    pub total: i64,
}

/// GET /api/v1/admin/audit-log?action=&limit=&offset=
///
/// ADMIN ONLY, and deliberately never owner-scoped: the log records who acted
/// on whom, so exposing a filtered view to the target would leak other tenants'
/// actions through the same rows.
pub async fn get_audit_log(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> Json<ApiResponse<AuditResponse>> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = q.offset.unwrap_or(0).max(0);
    // Treat an empty string like an absent filter — the frontend's "all" option
    // clears the select to "", and `action=""` would otherwise match nothing.
    let action = q.action.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let target_type = q
        .target_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let from = q
        .from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let to =
        q.to.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

    // v1.6.1: target-type / time-range filters are applied in memory over the
    // newest MAX_LIMIT rows (the repo query only filters by action). Fine for a
    // private single-admin panel whose audit volume is small.
    if target_type.is_some() || from.is_some() || to.is_some() {
        let rows = match state.db.query_audit_log(action, MAX_LIMIT, 0).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("get_audit_log: filtered query failed: {}", e);
                return Json(ApiResponse {
                    code: 500,
                    message: "数据库错误".into(),
                    data: None,
                });
            }
        };
        let filtered: Vec<_> = rows
            .into_iter()
            .filter(|r| target_type.as_deref().is_none_or(|t| r.target_type == t))
            .filter(|r| from.as_deref().is_none_or(|f| r.ts.as_str() >= f))
            .filter(|r| to.as_deref().is_none_or(|t| r.ts.as_str() <= t))
            .collect();
        let total = filtered.len() as i64;
        let items = filtered
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        return Json(ApiResponse::success(AuditResponse { items, total }));
    }

    let total = match state.db.count_audit_log(action).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("get_audit_log: count failed: {}", e);
            return Json(ApiResponse {
                code: 500,
                message: "数据库错误".into(),
                data: None,
            });
        }
    };

    match state.db.query_audit_log(action, limit, offset).await {
        Ok(items) => Json(ApiResponse::success(AuditResponse { items, total })),
        Err(e) => {
            tracing::error!("get_audit_log: query failed: {}", e);
            Json(ApiResponse {
                code: 500,
                message: "数据库错误".into(),
                data: None,
            })
        }
    }
}

/// Query for the CSV export: same optional `action` filter as the list view.
#[derive(Debug, Default, Deserialize)]
pub struct AuditExportQuery {
    #[serde(default)]
    pub action: Option<String>,
}

/// Escape one CSV cell.
///
/// - A value a spreadsheet would evaluate as a formula (`=`, `+`, `-`, `@`,
///   tab or CR first) gets a leading apostrophe, so a crafted detail string
///   cannot run when the file is opened in Excel / WPS (CSV injection).
/// - Values containing a comma, quote, CR or LF are wrapped in double quotes
///   with embedded quotes doubled (RFC 4180).
fn csv_cell(value: &str) -> String {
    let mut cell = value.to_string();
    if matches!(
        cell.chars().next(),
        Some('=' | '+' | '-' | '@' | '\t' | '\r')
    ) {
        cell.insert(0, '\'');
    }
    if cell.contains([',', '"', '\n', '\r']) {
        cell = format!("\"{}\"", cell.replace('"', "\"\""));
    }
    cell
}

/// Render the audit rows as a CSV document: UTF-8 BOM (so Excel reads the
/// Chinese headers as UTF-8), a header row and one CRLF-terminated line per
/// entry.
fn audit_csv(rows: &[crate::db::repo::AuditEntry]) -> String {
    let mut out = String::from("\u{feff}");
    out.push_str("时间,操作者ID,操作者,操作,对象类型,对象ID,详情\r\n");
    for row in rows {
        let actor_id = row.actor_id.map(|id| id.to_string()).unwrap_or_default();
        let line = [
            csv_cell(&row.ts),
            csv_cell(&actor_id),
            csv_cell(&row.actor_name),
            csv_cell(&row.action),
            csv_cell(&row.target_type),
            csv_cell(&row.target_id),
            csv_cell(&row.detail),
        ]
        .join(",");
        out.push_str(&line);
        out.push_str("\r\n");
    }
    out
}

/// GET /api/v1/admin/audit-log/export?action=
///
/// ADMIN ONLY. Returns the matching audit rows as a CSV attachment instead of
/// the JSON envelope. The same `action` filter as the list applies, so the
/// page can export exactly what it is showing. Exporting is itself recorded in
/// the audit trail afterwards.
pub async fn export_audit_log(
    admin: AdminOnly,
    State(state): State<AppState>,
    Query(q): Query<AuditExportQuery>,
) -> Response {
    let action = q.action.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let rows = match state.db.query_audit_log(action, MAX_EXPORT_ROWS, 0).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("export_audit_log: query failed: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::<()> {
                    code: 500,
                    message: "数据库错误".into(),
                    data: None,
                }),
            )
                .into_response();
        }
    };

    let truncated = rows.len() as i64 >= MAX_EXPORT_ROWS;
    let body = audit_csv(&rows);

    crate::service::audit::record(
        &state,
        Some(admin.user_id),
        "export_audit_log",
        "settings",
        "audit",
        &format!("导出 {} 条审计日志", rows.len()),
    )
    .await;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"relay-panel-audit-log.csv\""),
    );
    if truncated {
        headers.insert("x-audit-export-truncated", HeaderValue::from_static("1"));
    }
    (headers, body).into_response()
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

    fn row(detail: &str) -> crate::db::repo::AuditEntry {
        crate::db::repo::AuditEntry {
            id: 1,
            ts: "2026-01-01 00:00:00".into(),
            actor_id: Some(7),
            actor_name: "admin".into(),
            action: "delete_rule".into(),
            target_type: "rule".into(),
            target_id: "3".into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn csv_cell_quotes_commas_quotes_and_newlines() {
        assert_eq!(csv_cell("plain"), "plain");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_cell("line1\nline2"), "\"line1\nline2\"");
    }

    #[test]
    fn csv_cell_neutralises_formula_prefixes() {
        for raw in ["=1+1", "+cmd", "-x", "@SUM(A1)"] {
            let cell = csv_cell(raw);
            assert!(
                cell.starts_with('\''),
                "{raw:?} must get a leading apostrophe, got {cell:?}"
            );
        }
    }

    #[test]
    fn audit_csv_starts_with_bom_header_and_escaped_rows() {
        let csv = audit_csv(&[row("删除了规则, 含\"引号\"")]);
        assert!(csv.starts_with('\u{feff}'));
        assert!(csv.contains("时间,操作者ID,操作者,操作,对象类型,对象ID,详情"));
        assert!(csv.contains("\"删除了规则, 含\"\"引号\"\"\""));
        assert!(csv.contains(",rule,3,"));
    }

    #[tokio::test]
    async fn export_returns_csv_attachment_and_records_itself() {
        use axum::body::to_bytes;

        let (state, _pool) = test_state().await;
        crate::service::audit::record(
            &state,
            Some(1),
            "delete_rule",
            "rule",
            "12",
            "删除了规则 12",
        )
        .await;

        let resp = export_audit_log(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Query(AuditExportQuery::default()),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/csv; charset=utf-8"
        );
        assert_eq!(
            resp.headers().get(header::CONTENT_DISPOSITION).unwrap(),
            "attachment; filename=\"relay-panel-audit-log.csv\""
        );
        assert!(resp.headers().get("x-audit-export-truncated").is_none());

        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.starts_with('\u{feff}'));
        assert!(text.contains("delete_rule"));
        assert!(text.contains("删除了规则 12"));

        // The export itself is audited afterwards.
        let rows = state
            .db
            .query_audit_log(Some("export_audit_log"), 10, 0)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);

        // Action filter narrows the export to just that action's rows.
        let resp = export_audit_log(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Query(AuditExportQuery {
                action: Some("delete_rule".into()),
            }),
        )
        .await;
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("delete_rule"));
        assert!(!text.contains("export_audit_log"));
    }
}
