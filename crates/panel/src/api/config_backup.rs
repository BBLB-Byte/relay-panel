//! Admin configuration export/restore endpoints.

use crate::api::middleware::AdminOnly;
use crate::api::AppState;
use crate::service::config_backup::{self, ConfigBackup, ImportMode, ImportSummary};
use axum::extract::{Query, State};
use axum::Json;
use relay_shared::protocol::ApiResponse;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    #[serde(default)]
    pub include_secrets: bool,
}

/// GET /api/v1/admin/config/export
pub async fn export_config(
    _admin: AdminOnly,
    State(state): State<AppState>,
    Query(q): Query<ExportQuery>,
) -> Json<ApiResponse<ConfigBackup>> {
    match config_backup::export(state.db.as_ref(), q.include_secrets).await {
        Ok(backup) => Json(ApiResponse::success(backup)),
        Err(e) => Json(ApiResponse {
            code: 500,
            message: e,
            data: None,
        }),
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportRequest {
    pub mode: ImportMode,
    #[serde(default)]
    pub confirm: bool,
    pub backup: ConfigBackup,
}

/// POST /api/v1/admin/config/import
pub async fn import_config(
    admin: AdminOnly,
    State(state): State<AppState>,
    Json(req): Json<ImportRequest>,
) -> Json<ApiResponse<ImportSummary>> {
    if req.mode == ImportMode::Replace && !req.confirm {
        return Json(ApiResponse {
            code: 400,
            message: "覆盖恢复需要确认".into(),
            data: None,
        });
    }
    match config_backup::import(state.db.as_ref(), admin.user_id, req.mode, &req.backup).await {
        Ok(summary) => {
            crate::service::audit::record(
                &state,
                Some(admin.user_id),
                "import_config",
                "settings",
                "backup",
                &format!(
                    "恢复配置（{:?}）：分组 +{}/{}，隧道 +{}/{}，规则 +{}/{}，延迟 {} 组",
                    req.mode,
                    summary.groups_created,
                    summary.groups_updated,
                    summary.profiles_created,
                    summary.profiles_updated,
                    summary.rules_created,
                    summary.rules_updated,
                    summary.latency_groups_restored,
                ),
            )
            .await;
            state
                .node_connections
                .broadcast_all(r#"{"type":"config_changed"}"#)
                .await;
            Json(ApiResponse::success(summary))
        }
        Err(e) => Json(ApiResponse {
            code: 400,
            message: e,
            data: None,
        }),
    }
}
