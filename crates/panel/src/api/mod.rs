use crate::api::system::ReleaseCache;
use crate::config::Config;
use crate::db::repo::Repository;
use axum::Router;
use std::sync::Arc;

pub mod admin;
pub mod audit;
pub mod auth;
pub mod auth_throttle;
pub mod config_backup;
pub mod connections;
pub mod diagnose;
pub mod geoip;
pub mod groups;
pub mod health_check;
pub mod metrics;
pub mod middleware;
pub mod node;
pub mod notify;
pub mod panel_update;
pub mod restart;
pub mod security;
pub mod security_headers;
pub mod site;
pub mod stats;
pub mod system;
pub mod traffic_control;
pub mod ws;

#[derive(Clone)]
pub struct AppState {
    /// v0.4.3: data access goes through the Repository trait, not a raw
    /// `SqlitePool`. PR1 wires `Arc<SqliteRepository>` here; PR2 will switch
    /// this to `Arc<PgRepository>` for the Postgres backend without changing
    /// a single handler.
    pub db: Arc<dyn Repository>,
    pub config: Config,
    pub release_cache: ReleaseCache,
    pub node_connections: ws::NodeConnections,
    /// v0.4.8: in-memory rule-diagnosis task registry (request_id → run).
    pub diagnose: diagnose::DiagnoseRegistry,
    /// v0.4.15: GeoIP concurrent-lookup de-duplication (set of IPs being
    /// fetched right now). Shared across all report_status handlers.
    pub geoip_in_flight: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        // Auth
        .route("/auth/login", axum::routing::post(auth::login))
        // Public auth metadata used by the login page (default-password warning).
        .route("/auth/status", axum::routing::get(auth::status))
        // Public site branding. Unauthenticated because the login page renders
        // the operator's name before anyone has a token. Carries only name +
        // subtitle; support contact is behind /user/site-notice.
        .route("/site", axum::routing::get(site::get_public_site))
        // v1.2.4: the signed-in half of the site config.
        .route(
            "/user/site-notice",
            axum::routing::get(site::get_site_notice),
        )
        // Any authenticated user can manage their own credentials.
        .route("/user/username", axum::routing::put(admin::change_username))
        .route("/user/password", axum::routing::put(admin::change_password))
        // Any authenticated user can read their own account info (no password).
        .route("/user/me", axum::routing::get(admin::get_me))
        // Configuration backup, export and restore.
        .route(
            "/admin/config/export",
            axum::routing::get(config_backup::export_config),
        )
        .route(
            "/admin/config/import",
            axum::routing::post(config_backup::import_config),
        ) // Admin security extensions: TOTP, login IP allowlist, API tokens and sessions.
        .route(
            "/admin/security",
            axum::routing::get(security::get_security),
        )
        .route(
            "/admin/security/totp/setup",
            axum::routing::post(security::totp_setup),
        )
        .route(
            "/admin/security/totp/enable",
            axum::routing::post(security::totp_enable),
        )
        .route(
            "/admin/security/totp/disable",
            axum::routing::post(security::totp_disable),
        )
        .route(
            "/admin/security/ip-allowlist",
            axum::routing::put(security::update_ip_allowlist),
        )
        .route(
            "/admin/security/api-tokens",
            axum::routing::post(security::create_api_token),
        )
        .route(
            "/admin/security/api-tokens/{id}",
            axum::routing::delete(security::revoke_api_token),
        )
        .route(
            "/admin/security/sessions/revoke-all",
            axum::routing::post(security::revoke_all_sessions),
        )
        .route(
            "/admin/security/sessions/{id}",
            axum::routing::delete(security::revoke_session),
        )
        // Prometheus exposition (also exposed at root /metrics in main.rs).
        .route("/metrics", axum::routing::get(metrics::metrics))
        // v1.3.x: live connection list — each node's latest connection snapshot
        // joined with rule / group / node-label names. Filterable by rule.
        .route(
            "/admin/connections",
            axum::routing::get(connections::list_connections),
        ) // Panel-side health checks and node diagnostics.
        .route(
            "/admin/health-checks",
            axum::routing::get(health_check::get_health_checks)
                .put(health_check::save_health_checks),
        )
        .route(
            "/admin/health-checks/{id}/run",
            axum::routing::post(health_check::run_health_check),
        ) // v1.5.0: per-node traffic control (each node enforces locally).
        .route(
            "/admin/traffic-control",
            axum::routing::get(traffic_control::get_traffic_control),
        )
        .route(
            "/admin/traffic-control/{group_id}/{node_id}",
            axum::routing::put(traffic_control::update_traffic_control),
        )
        .route(
            "/admin/traffic-control/{group_id}/{node_id}/reset",
            axum::routing::post(traffic_control::reset_traffic_control),
        )
        // v1.6.1: rule traffic thresholds + hour-bucketed traffic CSV export.
        // v1.6.1: batch node control (pause / resume / restart via WS).
        .route(
            "/admin/nodes/batch-control",
            axum::routing::post(traffic_control::batch_node_control),
        )
        .route(
            "/admin/traffic-alerts/rules",
            axum::routing::get(traffic_control::list_rule_traffic_alerts),
        )
        .route(
            "/admin/traffic-alerts/rules/{id}",
            axum::routing::put(traffic_control::set_rule_traffic_alert),
        )
        .route(
            "/admin/traffic/export",
            axum::routing::get(traffic_control::export_traffic_csv),
        ) // v0.4.10: rules are now owner-scoped and usable by any authenticated
        // user (the handler folds the caller's ResourceScope into every query).
        // Moved out of /admin/* — the path no longer implies an admin guard.
        .route(
            "/rules",
            axum::routing::get(admin::list_rules).post(admin::create_rule),
        )
        .route("/rules/order", axum::routing::put(admin::reorder_rules))
        .route(
            "/rules/{id}",
            axum::routing::put(admin::update_rule).delete(admin::delete_rule),
        )
        // v0.4.8: rule diagnosis — on-demand probe of a rule's targets from
        // the node's vantage point (side-channel, doesn't count as traffic).
        // v0.4.10: owner-scoped; a user may diagnose only their own rules.
        .route(
            "/rules/{id}/diagnose",
            axum::routing::post(diagnose::diagnose_rule),
        )
        .route(
            "/rules/{id}/diagnose/history",
            axum::routing::get(diagnose::diagnose_history),
        )
        // v1.2.0: drop a rule's live connections and rebuild its listeners.
        // Owner-scoped like diagnose — a user may restart only their own rules.
        // Batch restart is the frontend calling this per rule (same shape as
        // batch pause/resume), so there is deliberately no /rules/restart.
        .route(
            "/rules/{id}/restart",
            axum::routing::post(restart::restart_rule),
        )
        // v1.6.1: temporary pause with automatic resume (alert-center sweep).
        .route(
            "/rules/{id}/temporary-pause",
            axum::routing::post(admin::temporary_pause_rule).delete(admin::cancel_temporary_pause),
        )
        // v1.2.15: zero one rule's own traffic counter (not the owner's quota).
        // Owner-scoped; batch reset is the frontend calling this per rule.
        .route(
            "/rules/{id}/reset-traffic",
            axum::routing::post(admin::reset_rule_traffic),
        )
        // v0.4.12: device groups are admin-only shared infrastructure again.
        // Writes use the AdminOnly guard; the service layer operates with
        // ResourceScope::All rather than owner-scoped mutations.
        .route(
            "/groups",
            axum::routing::get(admin::list_groups).post(admin::create_group),
        )
        .route(
            "/groups/{id}",
            axum::routing::put(admin::update_group).delete(admin::delete_group),
        )
        // The panel-wide display order of the groups (admin drags them on the
        // node-status page). A static segment, so it wins over `/groups/{id}`.
        .route("/groups/order", axum::routing::put(admin::reorder_groups))
        // Rotate a group's node token (revokes the old one; broadcasts
        // config_changed so nodes re-authenticate). Owner-scoped.
        .route(
            "/groups/{id}/rotate-token",
            axum::routing::post(admin::rotate_group_token),
        )
        // v0.4.11 PR3: shared infrastructure — regular users can discover and
        // bind rules to inbound groups owned by an admin.
        .route(
            "/groups/shared",
            axum::routing::get(groups::list_shared_groups),
        )
        .route(
            "/nodes/shared",
            axum::routing::get(groups::list_shared_node_summary),
        )
        // v1.2.11: each node's latest pushed NIC rate, polled by the
        // node-status page while it is open. Same visibility rule as
        // /nodes/shared for regular users; admins see every node.
        .route(
            "/nodes/live-rates",
            axum::routing::get(groups::list_live_rates),
        )
        // v0.4.0: tunnel profile catalog. v0.4.10: the GET list is readable by
        // any authenticated user (admins see all profiles; regular users see
        // only the builtin catalog they can bind to). WRITES stay admin-only on
        // /admin/tunnel-profiles — template authoring is an admin power.
        // v0.4.11 PR1: /tunnel-profiles returns available templates (ws/tls_simple,
        // builtin + admin custom) for rule selection. /admin/tunnel-profiles GET
        // returns only manageable custom templates (is_builtin=false) for the
        // admin management page.
        .route(
            "/tunnel-profiles",
            axum::routing::get(admin::list_tunnel_profiles),
        )
        .route(
            "/admin/tunnel-profiles",
            axum::routing::get(admin::list_admin_tunnel_profiles)
                .post(admin::create_tunnel_profile),
        )
        .route(
            "/admin/tunnel-profiles/{id}",
            axum::routing::put(admin::update_tunnel_profile).delete(admin::delete_tunnel_profile),
        )
        // v1.2.4: site identity (name / subtitle / contact).
        .route(
            "/admin/settings/site",
            axum::routing::get(site::get_site_settings).put(site::update_site_settings),
        )
        // v1.2.0: node-offline notification settings. GET never returns the bot
        // token (only whether one is set); PUT treats an empty credential as
        // "keep the stored one".
        .route(
            "/admin/settings/notify",
            axum::routing::get(notify::get_notify_settings).put(notify::update_notify_settings),
        )
        .route(
            "/admin/settings/notify/history",
            axum::routing::get(notify::get_notify_history),
        )
        // Sends a REAL message on one channel using the stored config, ignoring
        // the master switch — you test before turning it on. Notification
        // config is the classic write-and-forget setting: a typo is otherwise
        // invisible until the night a node actually dies.
        .route(
            "/admin/settings/notify/test",
            axum::routing::post(notify::test_notify),
        )
        // v1.2.21: latency monitor. Configured per device group: the group's
        // target list + probe interval (GET to read, PUT replaces the whole
        // configuration), the groups that have any, the group's node-by-target
        // comparison, and one node's series. Admin-only inside the handlers.
        .route(
            "/admin/groups/{id}/latency/config",
            axum::routing::get(admin::get_group_latency_config)
                .put(admin::put_group_latency_config),
        )
        .route(
            "/admin/groups/{id}/latency",
            axum::routing::get(admin::get_group_latency),
        )
        // Clear a group's latency history (every target, every node); the
        // targets and settings stay.
        .route(
            "/admin/groups/{id}/latency/history",
            axum::routing::delete(admin::delete_group_latency_history),
        )
        .route(
            "/admin/latency/groups",
            axum::routing::get(admin::get_latency_groups),
        )
        // 内置的常用延迟探测目标（延迟监控设置里一键添加）。
        .route(
            "/admin/latency/presets",
            axum::routing::get(admin::get_latency_presets),
        )
        .route(
            "/admin/nodes/{node_id}/latency",
            axum::routing::get(admin::get_node_latency),
        )
        // Clear one node's latency history within its group; other nodes and
        // group settings stay.
        .route(
            "/admin/nodes/{node_id}/latency/history",
            axum::routing::delete(admin::delete_node_latency_history),
        )
        // Stats & monitoring
        .route("/stats", axum::routing::get(stats::get_stats))
        // v1.2.0: traffic-history chart data. Owner-scoped inside the handler
        // (non-admins are pinned to their own uid), so it is NOT admin-gated.
        .route(
            "/stats/traffic",
            axum::routing::get(stats::get_traffic_history),
        )
        // v1.2.4: node CPU / memory / connection history. Admin-gated inside
        // the handler (AdminOnly) — unlike traffic, these are properties of the
        // operator's machines, not of any tenant's rules.
        .route(
            "/stats/node-metrics",
            axum::routing::get(stats::get_node_metrics),
        )
        // v1.2.4: admin audit trail (read side). AdminOnly inside the handler,
        // and never owner-scoped — the rows record who acted on whom.
        .route("/admin/audit-log", axum::routing::get(audit::get_audit_log))
        // v1.3.x: CSV export of the audit trail (same action filter as the list).
        .route(
            "/admin/audit-log/export",
            axum::routing::get(audit::export_audit_log),
        )
        // v0.4.10: node status is owner-scoped (a user sees only nodes for
        // groups they own). Renamed /node_status → /nodes.
        .route("/nodes", axum::routing::get(stats::get_node_status))
        // v0.4.10: manually delete a node status record. Admin-only since
        // v0.4.12; since v1.2.13 the group need not still exist. Renamed
        // /node_status/{id} → /nodes/{id}.
        .route(
            "/nodes/{group_id}",
            axum::routing::delete(stats::delete_node_status),
        )
        // An admin's own name for one machine of a group (empty clears it).
        .route(
            "/nodes/{group_id}/label/{node_id}",
            axum::routing::put(stats::set_node_label),
        )
        // v1.6.1: correct a node's cumulative upload/download (after a reinstall).
        .route(
            "/nodes/{group_id}/traffic-offset/{node_id}",
            axum::routing::put(stats::set_node_traffic_offset),
        )
        // Switch one machine's latency monitor on or off (the panel's side only).
        .route(
            "/nodes/{group_id}/latency/{node_id}",
            axum::routing::put(stats::set_node_latency),
        )
        // v1.0.10: admin triggers a directed self-upgrade on one node.
        .route(
            "/nodes/{group_id}/upgrade/{node_id}",
            axum::routing::post(stats::upgrade_node),
        )
        // System
        .route("/system/version", axum::routing::get(system::get_version))
        // v1.2.11: one-click panel update. The panel only drops a request; a
        // systemd unit on the host does the update (see panel_update.rs).
        .route(
            "/system/panel-update",
            axum::routing::get(panel_update::get_panel_update)
                .post(panel_update::start_panel_update),
        )
        .route(
            "/system/panel-update/rollback",
            axum::routing::post(panel_update::rollback_panel_update),
        ) // Public, unauthenticated health probe (status + version only). Used by
        // deploy.sh and external monitors; NOT behind AdminOnly.
        .route("/health", axum::routing::get(system::health))
        // WebSocket (node control channel)
        .route("/node/ws", axum::routing::get(ws::node_ws_handler))
        // Node (polled by relay-node binary)
        .route("/node/config", axum::routing::get(node::get_config))
        .route(
            "/node/report_traffic",
            axum::routing::post(node::report_traffic),
        )
        .route(
            "/node/report_status",
            axum::routing::post(node::report_status),
        )
        // v1.5.0: per-node traffic quota policy (node authenticates with its
        // group token + X-Node-Id and enforces the policy locally).
        .route(
            "/node/traffic-policy",
            axum::routing::get(traffic_control::get_node_traffic_policy),
        )
        // v0.4.8: node reports diagnosis probe results back (authenticated by
        // NODE_TOKEN, same channel as report_status).
        .route(
            "/node/diagnose_result",
            axum::routing::post(diagnose::receive_diagnose_result),
        )
        // v1.2.9: node reports a FAILED self-upgrade (same auth). There is no
        // success counterpart — a successful upgrade exits the process, and the
        // node's new version arrives in the ordinary status report.
        .route(
            "/node/upgrade_result",
            axum::routing::post(stats::receive_upgrade_result),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::schema::SCHEMA_SQL;
    use crate::db::sqlite_repo::SqliteRepository;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use sqlx::sqlite::SqlitePoolOptions;
    use tower::ServiceExt;

    async fn test_app() -> Router {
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
            db: Arc::new(SqliteRepository::new(pool)),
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
            node_connections: ws::NodeConnections::new(),
            diagnose: diagnose::DiagnoseRegistry::new(),
            geoip_in_flight: Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new())),
        };
        routes().with_state(state)
    }

    #[tokio::test]
    async fn registration_and_user_management_routes_are_not_mounted() {
        let app = test_app().await;
        for (method, path) in [
            (Method::POST, "/auth/register"),
            (Method::GET, "/auth/registration-status"),
            (Method::GET, "/admin/users"),
            (Method::POST, "/admin/users"),
            (Method::PUT, "/admin/users/2"),
            (Method::POST, "/admin/users/2/reset-traffic"),
            (Method::PUT, "/admin/users/2/password"),
            (Method::GET, "/admin/users/2/device-groups"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method.clone())
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{method} {path} must not be mounted"
            );
        }
    }

    #[tokio::test]
    async fn auth_status_and_self_username_routes_are_mounted() {
        let app = test_app().await;
        let status = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status.status(), StatusCode::OK);

        let username = app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/user/username")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(username.status(), StatusCode::UNAUTHORIZED);
    }
}
