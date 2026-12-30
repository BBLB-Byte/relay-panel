use relay_shared::protocol::ApiResponse;
use serde::Serialize;

mod auth;
mod groups;
mod latency;
mod nodes;
mod password;
mod profiles;
mod rules;

pub use groups::*;
pub use latency::*;
pub use password::*;
pub use profiles::*;
pub use rules::*;

/// A user's view of THEIR OWN account (GET /user/me). The password hash is
/// never exposed by any endpoint.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct UserSelf {
    pub id: i64,
    pub username: String,
    pub admin: bool,
    pub max_rules: i32,
    /// v0.4.10: how many rules the user currently owns (for the account center's
    /// "current / limit" display). Counted live via count_by_uid.
    pub current_rules: i64,
    pub traffic_used: i64,
    pub traffic_limit: i64,
    /// v0.4.10: renamed from created_at for the account-center contract. The DB
    /// column is still created_at; this is the JSON field name clients see.
    pub registered_at: String,
    /// v0.4.10 PR4: when true the frontend redirects to the force-password-
    /// change page (the user can only reach /user/me + /user/password until
    /// they change it). The DB column is the source of truth.
    pub must_change_password: bool,
    /// v1.0.8: admin suspension (login allowed; forwarding gated).
    #[serde(default)]
    pub suspended: bool,
    /// v1.0.8: true when this user is unrestricted (admin, or
    /// all_device_groups=1) — every inbound line is usable. When false,
    /// `available_groups` lists the specific lines they're authorized for.
    #[serde(default)]
    pub all_groups: bool,
    /// v1.0.8: names of the device groups (lines) this user can currently use.
    /// Empty when `all_groups` is true (nothing to enumerate) or when the user
    /// has no authorization at all.
    #[serde(default)]
    pub available_groups: Vec<String>,
}

/// Build an error ApiResponse. Accepts `&str` or `String` (or anything else
/// `Into<String>`), so callers can pass a `format!()` result directly without
/// leaking it (the old `Box::leak` workaround) or hand-constructing ApiResponse.
fn err<T: Serialize, S: Into<String>>(code: i32, msg: S) -> ApiResponse<T> {
    ApiResponse {
        code,
        message: msg.into(),
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        change_password, change_username, ApiResponse, ChangePasswordRequest, ChangeUsernameRequest,
    };
    use super::{
        create_group, create_rule, delete_group, delete_rule, err, get_me, list_groups, list_rules,
        reset_rule_traffic, update_group, update_rule, ListRulesQuery,
    };
    use crate::api::middleware::{AdminOnly, AuthUser};
    use crate::api::system::ReleaseCache;
    use crate::api::ws::NodeConnections;
    use crate::api::AppState;
    use crate::config::Config;
    use crate::db::schema::SCHEMA_SQL;
    use crate::db::sqlite_repo::SqliteRepository;
    use axum::extract::{Path, Query, State};
    use axum::http::HeaderMap;
    use axum::Json;
    use relay_shared::protocol::{
        CreateGroupRequest, CreateRuleRequest, GroupType, Protocol, PublicTransport,
        UpdateGroupRequest, UpdateRuleRequest,
    };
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
            geoip_in_flight: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashSet::new(),
            )),
        };
        (state, pool)
    }

    async fn add_user(pool: &SqlitePool, id: i64, username: &str, admin: bool) -> String {
        let hash = bcrypt::hash(format!("old-password-{id}"), 4).unwrap();
        // v1.0.7: default test users to all_device_groups=1 (unrestricted) so the
        // rule-validation tests exercise the validation path, not the new
        // "unassigned = cannot forward" default. Permission-specific tests
        // override this via assign_user_groups().
        sqlx::query(
            "INSERT INTO users (id, username, password, admin, all_device_groups, max_rules, traffic_used, traffic_limit, banned) \
             VALUES (?, ?, ?, ?, 1, 5, 0, 0, 0)",
        )
        .bind(id)
        .bind(username)
        .bind(&hash)
        .bind(admin)
        .execute(pool)
        .await
        .unwrap();
        hash
    }

    async fn add_group(pool: &SqlitePool, id: i64, uid: i64, name: &str) {
        sqlx::query(
            "INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (?, ?, 'in', ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(format!("token-{id}-{uid}"))
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    }

    /// v0.4.12 PR1: insert a group with an explicit group_type ('in'/'out'/'monitor').
    async fn add_group_typed(pool: &SqlitePool, id: i64, uid: i64, name: &str, gtype: &str) {
        sqlx::query(
            "INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(gtype)
        .bind(format!("token-{id}-{uid}"))
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn add_rule(
        pool: &SqlitePool,
        id: i64,
        uid: i64,
        group_id: i64,
        port: i64,
        traffic: i64,
    ) {
        sqlx::query(
            "INSERT INTO forward_rules \
             (id, name, uid, listen_port, device_group_in, target_addr, target_port, traffic_used) \
             VALUES (?, ?, ?, ?, ?, '127.0.0.1', 80, ?)",
        )
        .bind(id)
        .bind(format!("rule-{id}"))
        .bind(uid)
        .bind(port)
        .bind(group_id)
        .bind(traffic)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn change_password_requires_current_password_and_updates_only_password() {
        let (state, pool) = test_state().await;
        let old_password = "old-password-2";
        let old_hash = bcrypt::hash(old_password, 4).unwrap();
        sqlx::query("INSERT INTO users (id, username, password, admin, max_rules) VALUES (2, 'alice', ?, 0, 7)")
            .bind(&old_hash)
            .execute(&pool)
            .await
            .unwrap();

        let Json(bad) = super::change_password(
            AuthUser {
                user_id: 2,
                admin: false,
            },
            State(state.clone()),
            Json(ChangePasswordRequest {
                current_password: "wrong-password".into(),
                new_password: "new-password".into(),
            }),
        )
        .await;
        assert_eq!(bad.code, 401);

        let Json(ok) = super::change_password(
            AuthUser {
                user_id: 2,
                admin: false,
            },
            State(state.clone()),
            Json(ChangePasswordRequest {
                current_password: old_password.into(),
                new_password: "new-password".into(),
            }),
        )
        .await;
        assert_eq!(ok.code, 0, "password change should succeed: {}", ok.message);

        let row: (String, i64) =
            sqlx::query_as("SELECT password, max_rules FROM users WHERE id = 2")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(bcrypt::verify("new-password", &row.0).unwrap());
        assert_eq!(row.1, 7, "non-password fields must be untouched");
    }

    // ── rule/group 404 + no-spurious-broadcast (v0.3.6) ──
    //
    // Before v0.3.6, update/delete on a non-existent id returned success AND
    // broadcast config_changed — a no-op mutation needlessly triggering a node
    // re-fetch. These pin the new contract: 404 + zero broadcasts when nothing
    // changed, success + exactly one broadcast when something did.

    async fn seed_rule_and_group(pool: &SqlitePool) {
        add_user(pool, 2, "alice", false).await;
        add_group(pool, 20, 2, "gin").await;
        // v0.4.11 PR1: rules with ws/tls_simple transport must bind a matching profile.
        // Seed a ws profile first, then create the rule with ws transport.
        sqlx::query(
            "INSERT INTO tunnel_profiles (id, name, transport, tls_mode, ws_path, host_header, sni, is_builtin, uid) \
             VALUES (51, 'ws-seed', 'ws', 'none', '/relay', '', '', 1, 1)",
        )
        .execute(pool)
        .await
        .unwrap();
        // Rule with ws transport (public_transport='ws', node_transport='ws') and bound profile.
        sqlx::query(
            "INSERT INTO forward_rules (id, name, uid, paused, listen_port, protocol, \
             public_transport, node_transport, entry_transport, forward_mode, \
             device_group_in, target_addr, target_port, tunnel_profile_id) \
             VALUES (200, 'test-rule', 2, 0, 12000, 'tcp', 'ws', 'ws', 'ws', \
             'direct', 20, '127.0.0.1', 80, 51)",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Count how many config_changed broadcasts a handler call produced on
    /// group 20 (the group seeded by `seed_rule_and_group`), by registering a
    /// live WS connection on the shared NodeConnections and draining its
    /// receiver after the call.
    async fn expect_broadcasts(
        state: &AppState,
        expected: usize,
        f: impl std::future::Future<Output = ()>,
    ) {
        let (_id, mut rx) = state.node_connections.register(20, None).await;
        f.await;
        let mut n = 0;
        for _ in 0..20 {
            while rx.try_recv().is_ok() {
                n += 1;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            n, expected,
            "expected {expected} config_changed broadcasts, got {n}"
        );
    }

    #[tokio::test]
    async fn update_rule_nonexistent_returns_404_no_broadcast() {
        let (state, _pool) = test_state().await;
        expect_broadcasts(&state, 0, async {
            let Json(resp) = update_rule(
                AuthUser {
                    user_id: 1,
                    admin: true,
                },
                State(state.clone()),
                Path(99999),
                Json(UpdateRuleRequest {
                    name: Some("x".into()),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 404);
        })
        .await;
    }

    #[tokio::test]
    async fn update_rule_existing_succeeds_and_broadcasts_once() {
        let (state, pool) = test_state().await;
        seed_rule_and_group(&pool).await;
        expect_broadcasts(&state, 1, async {
            let Json(resp) = update_rule(
                AuthUser {
                    user_id: 1,
                    admin: true,
                },
                State(state.clone()),
                Path(200),
                Json(UpdateRuleRequest {
                    name: Some("renamed".into()),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 0, "{}", resp.message);
        })
        .await;
    }

    /// v1.2.0: a non-zero auto-restart interval below the floor is rejected.
    /// A 1-minute restart loop drops connections faster than clients can
    /// reconnect, which turns the safety valve into a permanent outage.
    #[tokio::test]
    async fn update_rule_rejects_auto_restart_below_floor() {
        let (state, pool) = test_state().await;
        seed_rule_and_group(&pool).await;

        let Json(resp) = update_rule(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                auto_restart_minutes: Some(1),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(
            resp.code, 400,
            "1 minute must be rejected: {}",
            resp.message
        );

        // 0 = off is always allowed, and so is anything at/above the floor.
        for v in [0, relay_shared::models::MIN_AUTO_RESTART_MINUTES] {
            let Json(resp) = update_rule(
                AuthUser {
                    user_id: 1,
                    admin: true,
                },
                State(state.clone()),
                Path(200),
                Json(UpdateRuleRequest {
                    auto_restart_minutes: Some(v),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 0, "{} must be accepted: {}", v, resp.message);
        }
    }

    /// v1.2.0: setting ONLY max_connections must not switch off a rule's
    /// scheduled restart. The two share a form but are independent settings, and
    /// defaulting the omitted one to 0 would make an unrelated edit silently
    /// disable auto-restart.
    #[tokio::test]
    async fn update_rule_partial_conn_controls_does_not_clobber_the_other() {
        let (state, pool) = test_state().await;
        seed_rule_and_group(&pool).await;

        // Turn auto-restart on (10 min), leaving the cap unset.
        let Json(resp) = update_rule(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                auto_restart_minutes: Some(10),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        // Now set ONLY the cap. auto_restart_minutes must survive.
        let Json(resp) = update_rule(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                max_connections: Some(500),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        let (cap, restart): (i64, i64) = sqlx::query_as(
            "SELECT max_connections, auto_restart_minutes FROM forward_rules WHERE id = 200",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(cap, 500, "the cap we set must be stored");
        assert_eq!(
            restart, 10,
            "setting only max_connections must NOT reset auto_restart_minutes to 0"
        );
    }

    /// v0.4.8 PR2: changing a rule's protocol to UDP while it's bound to a WS
    /// profile must be rejected, even when tunnel_profile_id is NOT in the
    /// request (the binding is loaded from the stored rule). Without this the
    /// node would skip the listener at config-build time.
    #[tokio::test]
    async fn update_rule_protocol_udp_with_ws_profile_rejected() {
        let (state, pool) = test_state().await;
        seed_rule_and_group(&pool).await;
        // Bind rule 200 to a ws profile.
        sqlx::query(
            "INSERT INTO tunnel_profiles (id, name, transport, tls_mode, ws_path, host_header, sni, is_builtin, uid) \
             VALUES (50, 'ws-x', 'ws', 'none', '/relay', '', '', 0, 2)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE forward_rules SET tunnel_profile_id = 50 WHERE id = 200")
            .execute(&pool)
            .await
            .unwrap();

        let Json(resp) = update_rule(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                protocol: Some(Protocol::Udp),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        // v0.4.10 fix / v0.4.11 PR1: the message must state the incompatibility.
        // The exact wording may vary (incompatible / not supported).
        assert!(
            resp.message.contains("incompatible") || resp.message.contains("not supported"),
            "message should state incompatibility: {}",
            resp.message
        );
    }

    #[tokio::test]
    async fn delete_rule_nonexistent_returns_404_no_broadcast() {
        let (state, _pool) = test_state().await;
        expect_broadcasts(&state, 0, async {
            let Json(resp) = delete_rule(
                AuthUser {
                    user_id: 1,
                    admin: true,
                },
                State(state.clone()),
                Path(99999),
            )
            .await;
            assert_eq!(resp.code, 404);
        })
        .await;
    }

    #[tokio::test]
    async fn update_group_nonexistent_returns_404_no_broadcast() {
        let (state, _pool) = test_state().await;
        expect_broadcasts(&state, 0, async {
            let Json(resp) = update_group(
                AdminOnly { user_id: 1 },
                State(state.clone()),
                Path(99999),
                Json(UpdateGroupRequest {
                    name: Some("x".into()),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 404);
        })
        .await;
    }

    // ── v1.0.4: group delete safety ──

    /// Group with rules referencing it returns 409, not 200.
    #[tokio::test]
    async fn delete_group_with_rules_returns_409() {
        let (state, pool) = test_state().await;
        // Create a group and a rule that references it.
        add_group(&pool, 10, 1, "test-in").await;
        add_rule(&pool, 100, 1, 10, 20000, 0).await;

        let Json(resp) =
            super::delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(10)).await;
        assert_eq!(resp.code, 409, "group with rules must be rejected");
        assert!(
            resp.message.contains("条规则"),
            "message must include rule count"
        );
    }

    /// v1.2.4: the audit trail must never become a place to read a live node
    /// credential out of. Rotation is exactly the operation that produces one,
    /// and `detail` is free-form text a future edit could carelessly widen —
    /// so pin it: the new token must appear in NO column of the audit row.
    #[tokio::test]
    async fn rotate_group_token_never_writes_the_token_into_the_audit_log() {
        let (state, pool) = test_state().await;
        add_group(&pool, 30, 1, "rotate-me").await;

        let Json(resp) =
            super::rotate_group_token(AdminOnly { user_id: 1 }, State(state.clone()), Path(30))
                .await;
        assert_eq!(resp.code, 0, "rotation must succeed: {}", resp.message);
        // Read the landed token from the DB rather than the response struct:
        // it is the same value, and the stored credential is the thing that
        // must not be discoverable through the audit log.
        let token: String = sqlx::query_scalar("SELECT token FROM device_groups WHERE id = 30")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            !token.is_empty(),
            "a blank token would make this test vacuous"
        );

        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        let entry = rows
            .iter()
            .find(|e| e.action == "rotate_group_token")
            .expect("rotation must be audited");
        for (column, value) in [
            ("detail", &entry.detail),
            ("target_id", &entry.target_id),
            ("actor_name", &entry.actor_name),
            ("target_type", &entry.target_type),
        ] {
            assert!(
                !value.contains(&token),
                "audit column {column} leaked the rotated node token"
            );
        }
    }

    /// v1.2.8: an audit entry about a group must name it, not just its id.
    ///
    /// An id only helps somebody who already knows which group it is — and the
    /// log is meant to be read months later, by which point the group may have
    /// been renamed or deleted. The name is captured at write time for the same
    /// reason the actor name is.
    #[tokio::test]
    async fn group_audit_entries_record_the_group_name() {
        let (state, pool) = test_state().await;
        add_group(&pool, 41, 1, "hk-line").await;

        let Json(resp) =
            super::rotate_group_token(AdminOnly { user_id: 1 }, State(state.clone()), Path(41))
                .await;
        assert_eq!(resp.code, 0, "rotation must succeed: {}", resp.message);

        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        let entry = rows
            .iter()
            .find(|e| e.action == "rotate_group_token")
            .expect("rotation must be audited");
        assert!(
            entry.detail.contains("hk-line"),
            "the group name must be in the detail, got {:?}",
            entry.detail
        );
        assert!(
            entry.detail.contains("#41"),
            "the id must stay alongside the name (names are not unique), got {:?}",
            entry.detail
        );
    }

    /// v1.2.8: the upgrade entry must not claim the node upgraded.
    ///
    /// The panel writes it the moment `send_node` hands the command to the WS
    /// socket. Everything that can actually fail happens afterwards, on the
    /// node — download, sha256, backup, swap — and the node never reports back.
    /// An entry that reads like a finished upgrade is a claim the panel has no
    /// evidence for, which is worse than saying less.
    #[tokio::test]
    async fn upgrade_audit_says_dispatched_not_completed() {
        let (state, pool) = test_state().await;
        add_group(&pool, 43, 1, "cn-line").await;

        crate::service::audit::record(
            &state,
            Some(1),
            "upgrade_node",
            "node",
            "node-abc",
            &format!(
                "分组 {} · 已下发 → 1.2.2（升级结果以节点上报版本为准）",
                crate::service::audit::group_label(&state, 43).await
            ),
        )
        .await;

        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        let entry = rows
            .iter()
            .find(|e| e.action == "upgrade_node")
            .expect("dispatch must be audited");
        assert!(
            entry.detail.contains("已下发"),
            "the entry must say the command was dispatched, got {:?}",
            entry.detail
        );
        assert!(
            entry.detail.contains("cn-line"),
            "and still name the group, got {:?}",
            entry.detail
        );
    }

    /// Deleting a group is the case that MUST capture the name up front: after
    /// the row is gone the id can never be resolved again, so an entry written
    /// with only the id is permanently unreadable.
    #[tokio::test]
    async fn deleting_a_group_records_the_name_it_had() {
        let (state, pool) = test_state().await;
        add_group(&pool, 42, 1, "doomed-line").await;

        let Json(resp) =
            super::delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(42)).await;
        assert_eq!(resp.code, 0, "delete must succeed: {}", resp.message);
        let gone: Option<i64> = sqlx::query_scalar("SELECT id FROM device_groups WHERE id = 42")
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert!(gone.is_none(), "the group must really be deleted");

        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        let entry = rows
            .iter()
            .find(|e| e.action == "delete_group")
            .expect("deletion must be audited");
        assert!(
            entry.detail.contains("doomed-line"),
            "the deleted group's name must survive in the audit entry, got {:?}",
            entry.detail
        );
    }

    /// v1.2.4: the public site endpoint is reachable with NO token, so it must
    /// carry branding only. The support contact is for this operator's users,
    /// not for anyone who can reach the port.
    ///
    /// Contact stays on the authenticated endpoint of its own.
    #[tokio::test]
    async fn public_site_endpoint_exposes_branding_but_not_the_contact() {
        let (state, _pool) = test_state().await;
        let Json(saved) = crate::api::site::update_site_settings(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Json(crate::api::site::UpdateSiteRequest {
                site_name: "我的中转".into(),
                subtitle: "私有部署".into(),
                contact: "tg:@someone".into(),
                show_node_labels: false,
            }),
        )
        .await;
        assert_eq!(saved.code, 0, "save must succeed: {}", saved.message);

        // The public view: no AuthUser / AdminOnly extractor at all.
        let Json(public) = crate::api::site::get_public_site(State(state.clone())).await;
        let body = serde_json::to_string(&public.data.expect("public site data")).unwrap();
        assert!(body.contains("我的中转"), "branding must be public");
        assert!(
            !body.contains("tg:@someone"),
            "public endpoint leaked the support contact"
        );

        // The signed-in view does carry it — otherwise this test would pass
        // vacuously with the field simply missing everywhere.
        let Json(notice) = crate::api::site::get_site_notice(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state),
        )
        .await;
        assert_eq!(notice.data.expect("notice data").contact, "tg:@someone");
    }

    /// An empty group can be deleted successfully.
    #[tokio::test]
    async fn delete_empty_group_succeeds() {
        let (state, pool) = test_state().await;
        add_group(&pool, 20, 1, "empty-in").await;

        let Json(resp) =
            super::delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(20)).await;
        assert_eq!(
            resp.code, 0,
            "empty group must be deletable: {}",
            resp.message
        );
    }

    /// v1.0.4: count_rules_by_group detects rule references correctly.
    #[tokio::test]
    async fn count_rules_by_group_detects_rule_references() {
        let (state, pool) = test_state().await;
        add_group(&pool, 30, 1, "node-group").await;
        add_rule(&pool, 300, 1, 30, 20001, 0).await;

        let count = state.db.count_rules_by_group(30).await.unwrap();
        assert_eq!(count, 1, "group 30 should have 1 rule referencing it");

        // After deleting the rule, the group is free.
        state
            .db
            .delete_rule(300, &crate::db::repo::ResourceScope::All)
            .await
            .unwrap();
        let count2 = state.db.count_rules_by_group(30).await.unwrap();
        assert_eq!(
            count2, 0,
            "after rule deletion, group should have 0 references"
        );
    }

    #[tokio::test]
    async fn delete_group_nonexistent_returns_404_no_broadcast() {
        let (state, _pool) = test_state().await;
        expect_broadcasts(&state, 0, async {
            let Json(resp) =
                super::delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(99999))
                    .await;
            assert_eq!(resp.code, 404);
        })
        .await;
    }

    /// v0.4.8 PR3: err() accepts both &str and owned String (via impl Into<String>),
    /// so a format!() message doesn't need Box::leak.
    #[test]
    fn err_accepts_str_and_owned_string() {
        let from_str: ApiResponse<()> = err(400, "static");
        assert_eq!(from_str.code, 400);
        assert_eq!(from_str.message, "static");

        let from_owned: ApiResponse<()> = err(409, format!("used by {} rules", 3));
        assert_eq!(from_owned.code, 409);
        assert_eq!(from_owned.message, "used by 3 rules");
        assert!(from_owned.data.is_none());
    }

    // ── v0.4.9: GET /user/me ──

    /// get_me returns the calling user's own non-password fields. The password
    /// hash is NEVER in the response (UserSelf has no such field).
    #[tokio::test]
    async fn get_me_returns_own_info_without_password() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        // Give alice distinguishable quota/traffic so we can assert the right
        // row came back.
        sqlx::query(
            "UPDATE users SET max_rules=7, traffic_used=1024, \
             traffic_limit=1048576 WHERE id=2",
        )
        .execute(&pool)
        .await
        .unwrap();

        let Json(resp) = get_me(
            AuthUser {
                user_id: 2,
                admin: false,
            },
            State(state.clone()),
        )
        .await;
        assert_eq!(resp.code, 0);
        let me = resp.data.expect("data present");
        assert_eq!(me.id, 2);
        assert_eq!(me.username, "alice");
        assert_eq!(me.max_rules, 7);
        assert_eq!(me.traffic_used, 1024);
        assert_eq!(me.traffic_limit, 1_048_576);
        assert!(!me.admin);
        assert_eq!(me.current_rules, 0);
        assert!(
            !me.registered_at.is_empty(),
            "registered_at must be populated"
        );
        // UserSelf has no password-hash field by construction. We assert the
        // serialized response carries neither a bcrypt hash (always starts
        // "$2") nor a bare `"password":` key. We deliberately do NOT assert the
        // substring "password" is absent, because v0.4.10 PR4 added the
        // legitimate `must_change_password` field which contains that substring.
        let serialized = serde_json::to_string(&me).unwrap();
        assert!(
            !serialized.contains("$2"),
            "bcrypt hash must never appear in /user/me response: {serialized}"
        );
        assert!(
            !serialized.contains("\"password\""),
            "password-hash key must never appear in /user/me response: {serialized}"
        );
        // v0.4.10: the JSON field is registered_at (renamed from created_at).
        assert!(
            serialized.contains("registered_at"),
            "JSON must use registered_at key: {serialized}"
        );
    }

    /// v0.4.10: current_rules reflects the user's actual forward_rules count.
    #[tokio::test]
    async fn get_me_current_rules_reflects_rule_count() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 2, "alice-in").await;
        // Two rules owned by alice.
        add_rule(&pool, 100, 2, 20, 12000, 0).await;
        add_rule(&pool, 101, 2, 20, 12001, 0).await;

        let Json(resp) = get_me(
            AuthUser {
                user_id: 2,
                admin: false,
            },
            State(state.clone()),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        let me = resp.data.unwrap();
        assert_eq!(
            me.current_rules, 2,
            "current_rules must equal owned rule count"
        );
    }

    /// A non-admin reading their own account works (this is the whole point of
    /// /user/me — the account page is the non-admin's landing page).
    #[tokio::test]
    async fn get_me_works_for_non_admin() {
        let (state, pool) = test_state().await;
        add_user(&pool, 5, "bob", false).await;
        let Json(resp) = get_me(
            AuthUser {
                user_id: 5,
                admin: false,
            },
            State(state.clone()),
        )
        .await;
        assert_eq!(resp.code, 0);
        assert_eq!(resp.data.unwrap().username, "bob");
    }

    /// A deleted user (JWT still valid but row gone) → 404, not 500.
    #[tokio::test]
    async fn get_me_returns_404_for_deleted_user() {
        let (state, _pool) = test_state().await;
        let Json(resp) = get_me(
            AuthUser {
                user_id: 999,
                admin: false,
            },
            State(state.clone()),
        )
        .await;
        assert_eq!(resp.code, 404);
        assert!(resp.data.is_none());
    }

    // ── v0.4.10 resource-ownership isolation ──
    // These pin the per-user scoping at the HANDLER level: a non-admin may only
    // see/modify their own rules + groups; another user's (or a non-existent)
    // resource is a uniform 404; a forged owner_uid is ignored; an admin keeps
    // unscoped access.

    #[tokio::test]
    async fn change_username_updates_only_current_user() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;

        let Json(resp) = change_username(
            auth(2, false),
            State(state.clone()),
            Json(ChangeUsernameRequest {
                username: "  alice_new  ".into(),
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        let (name2,): (String,) = sqlx::query_as("SELECT username FROM users WHERE id = 2")
            .fetch_one(&pool)
            .await
            .unwrap();
        let (name3,): (String,) = sqlx::query_as("SELECT username FROM users WHERE id = 3")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(name2, "alice_new");
        assert_eq!(name3, "bob");
        assert!(state.db.find_by_username("alice").await.unwrap().is_none());
        assert!(state
            .db
            .find_by_username("alice_new")
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn change_username_rejects_duplicates_and_invalid_input() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;

        let Json(dup) = change_username(
            auth(2, false),
            State(state.clone()),
            Json(ChangeUsernameRequest {
                username: "bob".into(),
            }),
        )
        .await;
        assert_eq!(dup.code, 409, "{}", dup.message);

        let Json(invalid) = change_username(
            auth(2, false),
            State(state.clone()),
            Json(ChangeUsernameRequest {
                username: "bad-name".into(),
            }),
        )
        .await;
        assert_eq!(invalid.code, 400, "{}", invalid.message);

        let Json(missing) = change_username(
            auth(999, false),
            State(state.clone()),
            Json(ChangeUsernameRequest {
                username: "nobody".into(),
            }),
        )
        .await;
        assert_eq!(missing.code, 404, "{}", missing.message);

        let (name2,): (String,) = sqlx::query_as("SELECT username FROM users WHERE id = 2")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(name2, "alice");
    }

    fn auth(user_id: i64, admin: bool) -> AuthUser {
        AuthUser { user_id, admin }
    }

    fn rule_req(name: &str, port: u16, group_in: i64, owner_uid: Option<i64>) -> CreateRuleRequest {
        CreateRuleRequest {
            name: name.into(),
            listen_port: Some(port),
            protocol: Protocol::Tcp,
            owner_uid,
            device_group_in: group_in,
            device_group_out: None,
            forward_mode: "direct".into(),
            route_mode: Default::default(),
            public_transport: Default::default(),
            ws_path: None,
            target_addr: "10.0.0.5".into(),
            target_port: 80,
            targets: None,
            load_balance_strategy: Default::default(),
            upload_limit_mbps: None,
            download_limit_mbps: None,
            tunnel_profile_id: None,
            max_connections: None,
            auto_restart_minutes: None,
            proxy_protocol_send: Default::default(),
            proxy_protocol_accept: false,
            proxy_protocol_trusted: String::new(),
            category: String::new(),
        }
    }

    /// list_rules is owner-scoped: a non-admin sees only their own rules, an
    /// admin sees everyone's.
    #[tokio::test]
    async fn list_rules_is_owner_scoped() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 10, 2, "alice-in").await;
        add_group(&pool, 11, 3, "bob-in").await;
        add_rule(&pool, 100, 2, 10, 20000, 0).await;
        add_rule(&pool, 101, 3, 11, 20001, 0).await;

        // Alice sees only her own rule.
        let Json(resp) = list_rules(
            auth(2, false),
            Query(ListRulesQuery::default()),
            State(state.clone()),
        )
        .await;
        let rules = resp.data.unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, 100);

        // Admin sees both.
        let Json(resp) = list_rules(
            auth(1, true),
            Query(ListRulesQuery::default()),
            State(state.clone()),
        )
        .await;
        assert_eq!(resp.data.unwrap().len(), 2);
    }

    /// v1.2.15: resetting a rule's traffic zeroes that rule's counter only —
    /// never the owner's quota, which is counted separately — and is
    /// owner-scoped: a user cannot touch someone else's rule, an admin can.
    #[tokio::test]
    async fn reset_rule_traffic_zeroes_the_rule_only_and_is_owner_scoped() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 10, 2, "alice-in").await;
        add_group(&pool, 11, 3, "bob-in").await;
        add_rule(&pool, 100, 2, 10, 20000, 0).await;
        add_rule(&pool, 101, 3, 11, 20001, 0).await;
        sqlx::query("UPDATE forward_rules SET traffic_used = 5000")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE users SET traffic_used = 7000 WHERE id IN (2, 3)")
            .execute(&pool)
            .await
            .unwrap();
        let rule_used = |id: i64| {
            let pool = pool.clone();
            async move {
                let (v,): (i64,) =
                    sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = ?")
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                v
            }
        };

        // The update itself is scoped too, not only the handler's lookup in
        // front of it: Alice's scope reaches none of Bob's rules, and only the
        // one rule asked for.
        use crate::db::repo::{ResourceScope, RuleRepository};
        let n =
            RuleRepository::reset_rule_traffic(state.db.as_ref(), 101, &ResourceScope::Owner(2))
                .await
                .unwrap();
        assert_eq!(n, 0);
        assert_eq!(rule_used(101).await, 5000);

        // Alice cannot reset Bob's rule: 404, and it keeps its traffic.
        let Json(resp) = reset_rule_traffic(auth(2, false), State(state.clone()), Path(101)).await;
        assert_eq!(resp.code, 404);
        assert_eq!(rule_used(101).await, 5000);

        // Alice resets her own rule: that rule is zeroed — not her other one —
        // and her quota is not.
        add_rule(&pool, 102, 2, 10, 20002, 0).await;
        sqlx::query("UPDATE forward_rules SET traffic_used = 5000 WHERE id = 102")
            .execute(&pool)
            .await
            .unwrap();
        let Json(resp) = reset_rule_traffic(auth(2, false), State(state.clone()), Path(100)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        assert_eq!(rule_used(100).await, 0);
        assert_eq!(rule_used(102).await, 5000, "only the rule asked for");
        let (alice_used,): (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = 2")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(alice_used, 7000, "the owner's quota must not move");
        let (audits,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'reset_rule_traffic' AND target_id = '100'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(audits, 1);

        // An admin may reset anyone's rule.
        let Json(resp) = reset_rule_traffic(auth(1, true), State(state.clone()), Path(101)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        assert_eq!(rule_used(101).await, 0);

        // A rule that does not exist is a 404, not a silent success.
        let Json(resp) = reset_rule_traffic(auth(1, true), State(state.clone()), Path(999)).await;
        assert_eq!(resp.code, 404);
    }

    /// A failed repository read must never be rendered as an empty successful
    /// rules list: the UI would tell an operator that every rule disappeared.
    #[tokio::test]
    async fn list_rules_database_error_is_not_an_empty_success() {
        let (state, pool) = test_state().await;
        pool.close().await;

        let Json(resp) = list_rules(
            auth(1, true),
            Query(ListRulesQuery::default()),
            State(state),
        )
        .await;
        assert_eq!(resp.code, 500);
        assert!(resp.data.is_none());
    }

    /// v0.4.20: admin can filter rules by owner_uid query param.
    #[tokio::test]
    async fn list_rules_owner_uid_admin_only() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 10, 2, "alice-in").await;
        add_group(&pool, 11, 3, "bob-in").await;
        add_rule(&pool, 100, 2, 10, 20000, 0).await;
        add_rule(&pool, 101, 3, 11, 20001, 0).await;

        // Admin filters by owner_uid=2 → only alice's rule.
        let Json(resp) = list_rules(
            auth(1, true),
            Query(ListRulesQuery { owner_uid: Some(2) }),
            State(state.clone()),
        )
        .await;
        let rules = resp.data.unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, 100);

        // Non-admin passing owner_uid → ignored, still sees only own rules.
        let Json(resp) = list_rules(
            auth(2, false),
            Query(ListRulesQuery { owner_uid: Some(3) }),
            State(state.clone()),
        )
        .await;
        let rules = resp.data.unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, 100); // still alice's own rule
    }

    /// A non-admin updating/deleting another user's rule gets a uniform 404 —
    /// indistinguishable from "rule doesn't exist".
    #[tokio::test]
    async fn cross_user_rule_access_is_404() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 11, 3, "bob-in").await;
        add_rule(&pool, 101, 3, 11, 20001, 0).await;

        // Alice tries to rename bob's rule → 404.
        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(101),
            Json(UpdateRuleRequest {
                name: Some("hijacked".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 404, "{}", resp.message);

        // Alice tries to delete bob's rule → 404, and the rule survives.
        let Json(resp) = delete_rule(auth(2, false), State(state.clone()), Path(101)).await;
        assert_eq!(resp.code, 404);
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM forward_rules WHERE id = 101")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1, "bob's rule must survive alice's delete attempt");
    }

    /// A non-admin's forged owner_uid in create_rule is IGNORED: the rule is
    /// attributed to the caller, not the spoofed target.
    #[tokio::test]
    async fn create_rule_ignores_forged_owner_uid_for_non_admin() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        // v0.4.12 PR1: inbound group must be admin-owned 'in' (uid=1 = seeded admin).
        add_group(&pool, 10, 1, "shared-in").await;

        // Alice claims owner_uid = 3 (bob). It must be ignored.
        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r", 20000, 10, Some(3))),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        let owner: (i64,) = sqlx::query_as("SELECT uid FROM forward_rules WHERE name = 'r'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            owner.0, 2,
            "forged owner_uid must be ignored; alice owns it"
        );
    }

    // ── v1.2.15: PROXY protocol ──

    async fn pp_row(pool: &sqlx::SqlitePool, name: &str) -> (String, bool, String) {
        sqlx::query_as(
            "SELECT proxy_protocol_send, proxy_protocol_accept, proxy_protocol_trusted \
             FROM forward_rules WHERE name = ?",
        )
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn node_at(state: &AppState, group: i64, node: &str, version: &str) {
        state
            .db
            .set(
                &format!("node_status:{group}:{node}"),
                &serde_json::json!({ "node_version": version, "public_ipv4": "203.0.113.9" })
                    .to_string(),
            )
            .await
            .unwrap();
    }

    /// A TCP rule's PROXY protocol settings are stored — the trusted list
    /// normalized — and reach the node's config for the TCP listener.
    #[tokio::test]
    async fn proxy_protocol_is_stored_and_reaches_the_node_config() {
        use relay_shared::protocol::ProxyProtocolVersion;
        let (state, pool) = test_state().await;
        add_group(&pool, 10, 1, "in").await;
        node_at(&state, 10, "n1", "1.2.9").await;
        let mut req = rule_req("pp", 20000, 10, None);
        req.proxy_protocol_send = ProxyProtocolVersion::V2;
        req.proxy_protocol_accept = true;
        req.proxy_protocol_trusted = " 203.0.113.7，10.0.0.0/8\n2001:db8::/32 ".into();
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(req)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        assert_eq!(
            pp_row(&pool, "pp").await,
            (
                "v2".into(),
                true,
                "203.0.113.7,10.0.0.0/8,2001:db8::/32".into()
            )
        );

        let cfg = crate::service::node_config::build_node_config(state.db.as_ref(), 10)
            .await
            .unwrap();
        let l = &cfg.listeners[0];
        assert_eq!(l.proxy_protocol.send, ProxyProtocolVersion::V2);
        assert!(l.proxy_protocol.accept);
        assert_eq!(
            l.proxy_protocol.trusted,
            vec!["203.0.113.7", "10.0.0.0/8", "2001:db8::/32"]
        );
    }

    /// Refused where it cannot work: a UDP rule, a malformed trusted source,
    /// and a group with a node older than node-v1.2.9 (it would ignore the
    /// setting and break every connection). Nothing is created.
    #[tokio::test]
    async fn proxy_protocol_is_refused_where_it_cannot_work() {
        use relay_shared::protocol::ProxyProtocolVersion;
        let (state, pool) = test_state().await;
        add_group(&pool, 10, 1, "in").await;

        let mut udp = rule_req("udp", 20001, 10, None);
        udp.protocol = Protocol::Udp;
        udp.proxy_protocol_send = ProxyProtocolVersion::V1;
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(udp)).await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("TCP"), "{}", resp.message);

        let mut bad = rule_req("bad", 20002, 10, None);
        bad.proxy_protocol_accept = true;
        bad.proxy_protocol_trusted = "10.0.0.1, 10.0.0.0/33".into();
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(bad)).await;
        assert_eq!(resp.code, 400);
        assert!(resp.message.contains("10.0.0.0/33"), "{}", resp.message);

        node_at(&state, 10, "old", "1.2.8").await;
        let gated = || {
            let mut r = rule_req("gated", 20003, 10, None);
            r.proxy_protocol_send = ProxyProtocolVersion::V1;
            r
        };
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(gated())).await;
        assert_eq!(resp.code, 400);
        // node_at writes no last_seen, so this node reads as offline: it is
        // marked, and the message says retired nodes can be deleted.
        assert!(
            resp.message.contains("203.0.113.9 (1.2.8, 离线)"),
            "{}",
            resp.message
        );
        assert!(resp.message.contains("节点状态页删除"), "{}", resp.message);

        // A node that is reporting right now is named without the marker or
        // the hint.
        state
            .db
            .set(
                "node_status:10:old",
                &serde_json::json!({
                    "node_version": "1.2.8",
                    "public_ipv4": "203.0.113.9",
                    "last_seen": chrono::Utc::now().to_rfc3339(),
                })
                .to_string(),
            )
            .await
            .unwrap();
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(gated())).await;
        assert_eq!(resp.code, 400);
        assert!(
            resp.message.contains("203.0.113.9 (1.2.8)"),
            "{}",
            resp.message
        );
        assert!(!resp.message.contains("节点状态页删除"), "{}", resp.message);

        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM forward_rules")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0, "a refused rule must not be created");

        // Once the node is upgraded the same rule goes through.
        node_at(&state, 10, "old", "1.2.9").await;
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(gated())).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    /// An edit is checked against the rule it leaves behind: switching a rule
    /// with PROXY protocol on to UDP is refused; turning it off first works;
    /// turning it on with an old node in the group is refused.
    #[tokio::test]
    async fn proxy_protocol_edits_are_checked_against_the_resulting_rule() {
        use relay_shared::protocol::ProxyProtocolVersion;
        let (state, pool) = test_state().await;
        add_group(&pool, 10, 1, "in").await;
        let mut req = rule_req("e", 20000, 10, None);
        req.proxy_protocol_send = ProxyProtocolVersion::V1;
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(req)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        let (id,): (i64,) = sqlx::query_as("SELECT id FROM forward_rules WHERE name = 'e'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let edit = |body: serde_json::Value| {
            let state = state.clone();
            async move {
                let Json(resp) = update_rule(
                    auth(1, true),
                    State(state),
                    Path(id),
                    Json(serde_json::from_value(body).unwrap()),
                )
                .await;
                resp
            }
        };

        let resp = edit(serde_json::json!({ "protocol": "udp" })).await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert_eq!(pp_row(&pool, "e").await.0, "v1");

        let resp = edit(serde_json::json!({ "proxy_protocol_send": "off" })).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        assert_eq!(pp_row(&pool, "e").await.0, "off");

        node_at(&state, 10, "old", "1.2.8").await;
        let resp = edit(serde_json::json!({ "proxy_protocol_accept": true })).await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(!pp_row(&pool, "e").await.1);

        // An unrelated edit does not trip the node check.
        let resp = edit(serde_json::json!({ "name": "renamed" })).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    /// An admin MAY create a rule on behalf of another user via owner_uid.
    #[tokio::test]
    async fn create_rule_admin_can_set_owner_uid() {
        let (state, pool) = test_state().await;
        add_user(&pool, 3, "bob", false).await;
        // v0.4.12 PR1: inbound group must be admin-owned (uid=1). The rule owner
        // (bob) is independent of the inbound group's owner.
        add_group(&pool, 11, 1, "shared-in").await;

        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(rule_req("r", 20000, 11, Some(3))),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        let owner: (i64,) = sqlx::query_as("SELECT uid FROM forward_rules WHERE name = 'r'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(owner.0, 3, "admin set owner to bob");
    }

    /// create_rule enforces that the referenced inbound group belongs to the
    /// rule's owner: a non-admin can't attach a rule to someone else's group.
    #[tokio::test]
    async fn create_rule_rejects_foreign_inbound_group() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 11, 3, "bob-in").await; // bob's group

        // Alice references bob's group 11 → rejected (group not hers).
        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r", 20000, 11, None)),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
    }

    /// v0.4.11 PR3: a non-admin CAN bind a rule to an inbound group owned by an
    /// ADMIN ("shared inbound" infrastructure). This is the positive case the
    /// foreign-group rejection must not break.
    #[tokio::test]
    async fn create_rule_allows_admin_shared_inbound_group() {
        let (state, pool) = test_state().await;
        // user id=1 is the seeded admin; it owns the shared group.
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await; // admin's group

        // Alice references the admin's shared group 11 → allowed.
        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r", 20000, 11, None)),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    // ── v1.0.7 regression: per-user device-group authorization ──

    /// Restrict a user to an explicit device-group allowlist (all_device_groups
    /// stays 0). An empty list = unassigned = cannot forward.
    async fn assign_user_groups(pool: &SqlitePool, uid: i64, allowed: &[i64]) {
        sqlx::query("UPDATE users SET all_device_groups = 0 WHERE id = ?")
            .bind(uid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM user_device_groups WHERE user_id = ?")
            .bind(uid)
            .execute(pool)
            .await
            .unwrap();
        for gid in allowed {
            sqlx::query("INSERT INTO user_device_groups (user_id, device_group_id) VALUES (?, ?)")
                .bind(uid)
                .bind(gid)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    /// REGRESSION: a user authorized for group 1 must NOT be able to create a
    /// rule on group 2.
    #[tokio::test]
    async fn create_rule_rejects_group_outside_user_authorization() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 1, 1, "admin-in-1").await;
        add_group(&pool, 2, 1, "admin-in-2").await;
        // Alice is authorized for ONLY device group 1.
        assign_user_groups(&pool, 2, &[1]).await;

        // Group 1 → allowed.
        let Json(ok) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r1", 20001, 1, None)),
        )
        .await;
        assert_eq!(ok.code, 0, "group 1 must be allowed: {}", ok.message);

        // Group 2 → forbidden (403).
        let Json(deny) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r2", 20002, 2, None)),
        )
        .await;
        assert_eq!(
            deny.code, 403,
            "group 2 must be rejected (permission bypass)"
        );
    }

    /// REGRESSION: an empty authorized list means NO access → deny (the bug
    /// treated empty as "allow all").
    #[tokio::test]
    async fn create_rule_empty_authorization_denies_all() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 1, 1, "admin-in-1").await;
        // Alice is authorized for NOTHING (default: restricted, no assignments).
        assign_user_groups(&pool, 2, &[]).await;

        let Json(deny) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r", 20001, 1, None)),
        )
        .await;
        assert_eq!(deny.code, 403, "empty authorization must deny, not allow");
    }

    /// v0.4.12 PR1: a regular user's OWN historical inbound group is NOT a valid
    /// rule entry — only admin-owned 'in' groups are. (Device groups are
    /// admin-managed shared infrastructure.)
    #[tokio::test]
    async fn create_rule_rejects_users_own_historical_group() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 30, 2, "alice-own-in").await; // alice's own 'in' group

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r", 20000, 30, None)),
        )
        .await;
        assert_eq!(
            resp.code, 400,
            "a user's own (non-admin) group must be rejected: {}",
            resp.message
        );
    }

    /// v0.4.12 PR1: an admin-owned OUT (or monitor) group is NOT a valid rule
    /// entry — device_group_in must be `group_type='in'`.
    #[tokio::test]
    async fn create_rule_rejects_admin_out_group_as_inbound() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group_typed(&pool, 40, 1, "admin-out", "out").await; // admin 'out' group

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("r", 20000, 40, None)),
        )
        .await;
        assert_eq!(
            resp.code, 400,
            "an admin 'out' group must be rejected as device_group_in: {}",
            resp.message
        );
    }

    /// v0.4.20: create_rule rejects forward_mode="group".
    #[tokio::test]
    async fn create_rule_rejects_group_forward_mode() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await;

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(CreateRuleRequest {
                forward_mode: "group".into(),
                ..rule_req("test", 20000, 20, None)
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("direct"));
    }

    /// v0.4.20: create_rule rejects non-null device_group_out.
    #[tokio::test]
    async fn create_rule_rejects_device_group_out() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await;

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(CreateRuleRequest {
                device_group_out: Some(99),
                ..rule_req("test", 20000, 20, None)
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("device_group_out"));
    }

    /// v0.4.20: update_rule rejects forward_mode="group".
    #[tokio::test]
    async fn update_rule_rejects_group_forward_mode() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await;
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                forward_mode: Some("group".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("direct"));
    }

    /// v0.4.20: update_rule rejects non-null device_group_out.
    #[tokio::test]
    async fn update_rule_rejects_device_group_out() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await;
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_out: Some(99),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("device_group_out"));
    }

    #[tokio::test]
    async fn group_access_is_owner_scoped() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 10, 2, "alice-in").await;
        add_group(&pool, 11, 3, "bob-in").await;

        // Alice lists only her group.
        let Json(resp) = list_groups(auth(2, false), State(state.clone())).await;
        let groups = resp.data.unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, 10);

        // Admin lists both.
        let Json(resp) = list_groups(auth(1, true), State(state.clone())).await;
        assert_eq!(resp.data.unwrap().len(), 2);

        // v0.4.12 PR1: delete_group is admin-only (scope All). An admin may
        // delete any group regardless of owner.
        let Json(resp) =
            delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(11)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM device_groups WHERE id = 11")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0, "admin deleted bob's group");
    }

    /// v0.4.12 PR1: create_group is admin-only and IGNORES owner_uid — the
    /// group always belongs to the creating admin (a regular-user-owned group
    /// would be unmanageable and never shared).
    #[tokio::test]
    async fn create_group_ignores_owner_uid_and_assigns_admin() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;

        let Json(resp) = create_group(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Json(CreateGroupRequest {
                name: "g".into(),
                group_type: GroupType::In,
                connect_host: "1.2.3.4".into(),
                port_range: "20000-30000".into(),
                owner_uid: Some(3),
                rate: None,
                hidden: None,
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        let owner: (i64,) = sqlx::query_as("SELECT uid FROM device_groups WHERE name = 'g'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            owner.0, 1,
            "owner_uid must be ignored; group belongs to the creating admin"
        );
    }

    // ── v0.4.10 fix PR: tunnel-profile builtin scoping + group ownership ──
    // These pin the two security gaps closed by the fix PR:
    //   C6 — a regular user's rule may bind ONLY a builtin tunnel profile
    //        (decided by the RULE OWNER's role, not the operator's)
    //   C7 — update_rule must reject pointing a rule at a group owned by
    //        someone other than the rule's owner (the invariant
    //        rule.uid == group_in.uid == group_out.uid holds for ALL operators)

    /// Helper: insert a tunnel profile row directly (test_state runs SCHEMA_SQL
    /// only, no Migration 6 builtin seed), so tests can pick builtin vs custom.
    async fn add_profile(pool: &SqlitePool, id: i64, name: &str, is_builtin: bool, uid: i64) {
        // v0.4.11 PR1: profiles are now ws/tls_simple only; 'direct' is no longer valid.
        sqlx::query(
            "INSERT INTO tunnel_profiles (id, name, transport, tls_mode, ws_path, host_header, sni, is_builtin, uid) \
             VALUES (?, ?, 'ws', 'none', '/relay', '', '', ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(is_builtin)
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Retired ingress is rejected even with a valid admin-owned custom template.
    #[tokio::test]
    async fn create_rule_rejects_retired_custom_profile_for_user() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await; // admin-owned inbound (v0.4.12 PR1)
        add_profile(&pool, 50, "custom", false, 1).await; // admin's custom ws profile

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req_with_profile("r", 12000, 20, None, Some(50))),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("retired"));
    }

    /// Builtin templates do not bypass the node's retired-transport restriction.
    #[tokio::test]
    async fn create_rule_rejects_retired_builtin_profile_for_user() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await; // admin-owned inbound (v0.4.12 PR1)
        add_profile(&pool, 51, "builtin-ws", true, 1).await;

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req_with_profile("r", 12001, 20, None, Some(51))),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("retired"));
    }

    /// Administrators cannot create a retired-transport rule either.
    #[tokio::test]
    async fn create_rule_admin_cannot_bind_retired_custom_profile() {
        let (state, pool) = test_state().await;
        // user id=1 is the seeded admin
        add_group(&pool, 20, 1, "admin-in").await;
        add_profile(&pool, 50, "custom", false, 1).await;

        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(rule_req_with_profile("r", 12002, 20, None, Some(50))),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("retired"));
    }

    /// Acting on behalf of another owner does not bypass transport validation.
    #[tokio::test]
    async fn create_rule_admin_rejects_retired_profile_for_other_owner() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await; // admin-owned inbound (v0.4.12 PR1)
        add_profile(&pool, 50, "custom", false, 1).await;

        // Admin creates a rule owned by alice, binds the custom profile.
        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(rule_req_with_profile("r", 12003, 20, Some(2), Some(50))),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("retired"));
    }

    /// C7: a regular user re-pointing their rule's device_group_in at ANOTHER
    /// user's group is rejected.
    #[tokio::test]
    async fn update_rule_rejects_foreign_inbound_group() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 20, 2, "alice-in").await;
        add_group(&pool, 21, 3, "bob-in").await; // bob's group
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        // Alice tries to point her rule at bob's inbound group.
        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_in: Some(21),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("device_group_in"));
    }

    /// v0.4.20: device_group_out is no longer supported — any non-null value
    /// is rejected at the API boundary before ownership checks.
    #[tokio::test]
    async fn update_rule_rejects_foreign_outbound_group() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 20, 2, "alice-in").await;
        add_group(&pool, 30, 3, "bob-out").await;
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_out: Some(30),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("device_group_out"));
    }

    /// v0.4.12 PR1: a regular user re-pointing their rule at one of their OWN
    /// (non-admin) groups is now REJECTED — device_group_in must be an
    /// admin-owned 'in' group. (The allowed path — swapping to an admin shared
    /// group — is covered by update_rule_allows_admin_shared_inbound_group.)
    #[tokio::test]
    async fn update_rule_rejects_owner_group_swap() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in").await; // admin-owned (valid current inbound)
        add_group(&pool, 21, 2, "alice-in-2").await; // alice's own group (invalid target)
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_in: Some(21),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(
            resp.code, 400,
            "swapping to the user's own (non-admin) group must be rejected: {}",
            resp.message
        );
    }

    /// v0.4.11 PR3: a non-admin CAN re-point their rule at an ADMIN-owned shared
    /// inbound group via update_rule.
    #[tokio::test]
    async fn update_rule_allows_admin_shared_inbound_group() {
        let (state, pool) = test_state().await;
        // user id=1 is the seeded admin; it owns the shared group.
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 2, "alice-in").await;
        add_group(&pool, 21, 1, "shared-in").await; // admin's group
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_in: Some(21),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }
    #[tokio::test]
    async fn update_rule_admin_rejects_group_owned_by_different_user() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 20, 2, "alice-in").await;
        add_group(&pool, 21, 3, "bob-in").await; // bob's group
        add_rule(&pool, 200, 2, 20, 12000, 0).await; // alice's rule

        // Admin edits alice's rule, tries to point it at bob's group.
        let Json(resp) = update_rule(
            auth(1, true),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_in: Some(21),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("device_group_in"));
    }

    /// v0.4.12 PR1: an admin editing alice's rule CAN point it at an admin-owned
    /// shared 'in' group (the new valid inbound). Pointing at alice's own group
    /// is no longer valid (covered by update_rule_rejects_owner_group_swap).
    #[tokio::test]
    async fn update_rule_admin_can_swap_to_admin_shared_group() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 1, "shared-in-1").await; // admin-owned (valid current)
        add_group(&pool, 21, 1, "shared-in-2").await; // admin-owned (valid target)
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(1, true),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_in: Some(21),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    /// C6 (update side): an admin editing a regular user's rule CANNOT rebind it
    /// to a custom profile (the rule owner is the regular user → BuiltinOnly).
    #[tokio::test]
    async fn update_rule_admin_rejects_custom_profile_for_non_admin_owned_rule() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 20, 2, "alice-in").await;
        add_profile(&pool, 50, "custom", false, 1).await;
        add_rule(&pool, 200, 2, 20, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(1, true),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                tunnel_profile_id: Some(Some(50)),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
    }

    fn rule_req_with_profile(
        name: &str,
        port: u16,
        group_in: i64,
        owner_uid: Option<i64>,
        profile_id: Option<i64>,
    ) -> CreateRuleRequest {
        // v0.4.11 PR1: when a profile is provided, transport must be ws (matches profile).
        let public_transport = if profile_id.is_some() {
            PublicTransport::Ws
        } else {
            PublicTransport::Raw
        };
        CreateRuleRequest {
            name: name.into(),
            listen_port: Some(port),
            protocol: Protocol::Tcp,
            owner_uid,
            device_group_in: group_in,
            device_group_out: None,
            forward_mode: "direct".into(),
            route_mode: Default::default(),
            public_transport,
            ws_path: None,
            target_addr: "10.0.0.5".into(),
            target_port: 80,
            targets: None,
            load_balance_strategy: Default::default(),
            upload_limit_mbps: None,
            download_limit_mbps: None,
            tunnel_profile_id: profile_id,
            max_connections: None,
            auto_restart_minutes: None,
            proxy_protocol_send: Default::default(),
            proxy_protocol_accept: false,
            proxy_protocol_trusted: String::new(),
            category: String::new(),
        }
    }

    // ── Registration handler tests ──

    // ── v0.4.10 PR4: admin password reset + self change ──

    /// change_password is limited to 5 attempts a minute per user, wrong
    /// current password included.
    #[tokio::test]
    async fn change_password_is_rate_limited() {
        let (state, pool) = test_state().await;
        let hash = bcrypt::hash("old-pass-1", 4).unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password, admin, token_version, must_change_password) \
             VALUES (77, 'limited', ?, 0, 0, 0)",
        )
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();

        let mut last = 0;
        for _ in 0..6 {
            let Json(resp) = change_password(
                AuthUser {
                    user_id: 77,
                    admin: false,
                },
                State(state.clone()),
                Json(ChangePasswordRequest {
                    current_password: "wrong-pass-1".into(),
                    new_password: "new-pass-1".into(),
                }),
            )
            .await;
            last = resp.code;
        }
        assert_eq!(last, 429);
    }

    /// Self change_password bumps token_version and clears must_change_password.
    #[tokio::test]
    async fn self_change_password_bumps_version() {
        let (state, pool) = test_state().await;
        // Seed a user whose current password we know (bcrypt of "old-pass-1").
        let hash = bcrypt::hash("old-pass-1", 4).unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password, admin, token_version, must_change_password) \
             VALUES (2, 'alice', ?, 0, 0, 1)",
        )
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();

        let Json(resp) = change_password(
            AuthUser {
                user_id: 2,
                admin: false,
            },
            State(state.clone()),
            Json(ChangePasswordRequest {
                current_password: "old-pass-1".into(),
                new_password: "new-pass-1".into(),
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        let s = state.db.find_auth_state_by_id(2).await.unwrap().unwrap();
        assert_eq!(s.1, 1, "token_version bumped on self change");
        assert!(!s.2, "must_change_password cleared on self change");
    }

    /// change_password rejects a short new password (< 8 bytes).
    #[tokio::test]
    async fn self_change_password_rejects_short() {
        let (state, pool) = test_state().await;
        let hash = bcrypt::hash("old-pass-1", 4).unwrap();
        sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (2, 'alice', ?, 0)")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        let Json(resp) = change_password(
            AuthUser {
                user_id: 2,
                admin: false,
            },
            State(state.clone()),
            Json(ChangePasswordRequest {
                current_password: "old-pass-1".into(),
                new_password: "short".into(),
            }),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
    }

    /// v1.2.12: a client over its per-IP budget is refused before any bcrypt,
    /// whatever username it rotates to (the per-username limit alone was
    /// bypassed exactly that way).
    #[tokio::test]
    async fn login_is_limited_per_client_ip_across_usernames() {
        use crate::api::auth::login;
        use crate::api::auth_throttle::IP_LIMITER;
        use axum::extract::ConnectInfo;
        use axum::Extension;
        use relay_shared::protocol::LoginRequest;

        let (state, _pool) = test_state().await;
        // An address no other test uses; the limiter is process-wide.
        let peer: std::net::SocketAddr = "203.0.113.250:40000".parse().unwrap();
        for _ in 0..20 {
            IP_LIMITER.hit(&peer.ip());
        }
        let started = std::time::Instant::now();
        let Json(resp) = login(
            State(state.clone()),
            Some(Extension(ConnectInfo(peer))),
            HeaderMap::new(),
            Json(LoginRequest {
                username: "never-tried-before".into(),
                password: "whatever1".into(),
                totp_code: None,
            }),
        )
        .await;
        assert_eq!(resp.code, 429, "{}", resp.message);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "refused without running bcrypt"
        );
    }

    /// v1.2.12: a login that cannot match (oversized username/password) is
    /// refused up front — no bcrypt, no rate-limit entry.
    #[tokio::test]
    async fn login_refuses_oversized_input_without_bcrypt() {
        use crate::api::auth::login;
        use relay_shared::protocol::LoginRequest;

        let (state, _pool) = test_state().await;
        for (username, password) in [
            ("a".repeat(65), "whatever1".to_string()),
            ("admin".to_string(), "p".repeat(1025)),
            (String::new(), "whatever1".to_string()),
        ] {
            let started = std::time::Instant::now();
            let Json(resp) = login(
                State(state.clone()),
                None,
                HeaderMap::new(),
                Json(LoginRequest {
                    username,
                    password,
                    totp_code: None,
                }),
            )
            .await;
            assert_eq!(resp.code, 401, "{}", resp.message);
            assert!(started.elapsed() < std::time::Duration::from_millis(100));
        }
    }

    // ── v1.2.13: node records of a deleted group ──
    // Deleting a group left its nodes' status rows behind — offline rows are
    // never aged out — and the remove button refused them, because it looked
    // the (deleted) group up first.

    async fn put_status(state: &AppState, key: &str) {
        state
            .db
            .set(key, r#"{"last_seen":"2026-10-04T00:00:00Z"}"#)
            .await
            .unwrap();
    }

    async fn has_status(state: &AppState, key: &str) -> bool {
        state.db.get(key).await.unwrap().is_some()
    }

    #[tokio::test]
    async fn deleting_a_group_removes_its_node_records() {
        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "doomed").await;
        add_group(&pool, 10, 1, "neighbour").await;
        put_status(&state, "node_status:1:node-a").await;
        put_status(&state, "node_status:1").await;
        put_status(&state, "node_status:10:node-b").await;
        state.db.set("node_label:1:node-a", "HK-1").await.unwrap();
        state.db.set("node_label:10:node-b", "JP-1").await.unwrap();
        state.db.set("latency_off:1:node-a", "1").await.unwrap();
        state.db.set("latency_off:10:node-b", "1").await.unwrap();

        let Json(resp) =
            super::delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(1)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        assert!(!has_status(&state, "node_status:1:node-a").await);
        assert!(
            !has_status(&state, "node_label:1:node-a").await,
            "the node's label goes with the group"
        );
        assert!(
            has_status(&state, "node_label:10:node-b").await,
            "group 10's labels stay"
        );
        assert!(
            !has_status(&state, "latency_off:1:node-a").await,
            "the node's latency switch goes with the group"
        );
        assert!(
            has_status(&state, "latency_off:10:node-b").await,
            "group 10's switches stay"
        );
        assert!(
            !has_status(&state, "node_status:1").await,
            "the legacy per-group row goes too"
        );
        assert!(
            has_status(&state, "node_status:10:node-b").await,
            "group 10 shares the key prefix and must keep its rows"
        );
    }

    #[tokio::test]
    async fn a_refused_group_deletion_keeps_its_node_records() {
        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "in-use").await;
        add_rule(&pool, 100, 1, 1, 20001, 0).await;
        put_status(&state, "node_status:1:node-a").await;

        let Json(resp) =
            super::delete_group(AdminOnly { user_id: 1 }, State(state.clone()), Path(1)).await;
        assert_eq!(resp.code, 409, "{}", resp.message);
        assert!(has_status(&state, "node_status:1:node-a").await);
    }

    #[tokio::test]
    async fn a_node_record_outliving_its_group_can_be_removed() {
        use crate::api::stats::{delete_node_status, DeleteStatusQuery};

        let (state, _pool) = test_state().await;
        // Group 7 does not exist, as after a deletion that predates the
        // cleanup above.
        put_status(&state, "node_status:7:node-a").await;

        let Json(resp) = delete_node_status(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Path((7,)),
            Query(DeleteStatusQuery {
                node_id: Some("node-a".into()),
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        assert!(!has_status(&state, "node_status:7:node-a").await);
    }

    /// Reading the node list must not age rows out: a node silent for 30 days
    /// is still listed, painted offline, and only a manual delete removes it.
    #[tokio::test]
    async fn a_long_offline_node_stays_listed_as_offline() {
        use crate::api::stats::get_node_status;

        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "line").await;
        let old = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
        state
            .db
            .set(
                "node_status:1:node-a",
                &format!(r#"{{"last_seen":"{old}","node_id":"node-a"}}"#),
            )
            .await
            .unwrap();

        for _ in 0..2 {
            let Json(resp) = get_node_status(
                crate::api::middleware::AuthUser {
                    user_id: 1,
                    admin: true,
                },
                State(state.clone()),
            )
            .await;
            assert_eq!(resp.code, 0, "{}", resp.message);
            let rows = resp.data.unwrap();
            assert_eq!(rows.len(), 1, "the offline row must still be listed");
            assert_eq!(rows[0]["online"], serde_json::json!(false));
        }
        assert!(has_status(&state, "node_status:1:node-a").await);
    }

    #[tokio::test]
    async fn removing_a_node_record_that_is_not_there_is_still_404() {
        use crate::api::stats::{delete_node_status, DeleteStatusQuery};

        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "line").await;
        put_status(&state, "node_status:1:node-a").await;

        let Json(resp) = delete_node_status(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Path((1,)),
            Query(DeleteStatusQuery {
                node_id: Some("node-b".into()),
            }),
        )
        .await;
        assert_eq!(resp.code, 404, "{}", resp.message);
        assert!(has_status(&state, "node_status:1:node-a").await);
    }

    // ── local-address targets: non-admin owners may not forward to them ──

    fn local_rule_req(name: &str, port: u16, owner_uid: Option<i64>) -> CreateRuleRequest {
        let mut req = rule_req(name, port, 11, owner_uid);
        req.target_addr = "127.0.0.1".into();
        req
    }

    #[tokio::test]
    async fn create_rule_user_cannot_target_local_address() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await;

        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(local_rule_req("r", 20000, None)),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        assert!(resp.message.contains("127.0.0.1"), "{}", resp.message);

        // The multi-target form is checked too (a local host hidden among
        // otherwise fine targets), and so is the metadata address.
        let mut req = rule_req("r2", 20001, 11, None);
        req.targets = Some(vec![
            relay_shared::protocol::RuleTargetRequest {
                host: "10.0.0.5".into(),
                port: 80,
                enabled: true,
            },
            relay_shared::protocol::RuleTargetRequest {
                host: "169.254.169.254".into(),
                port: 80,
                enabled: false,
            },
        ]);
        let Json(resp) = create_rule(auth(2, false), State(state.clone()), Json(req)).await;
        assert_eq!(resp.code, 400, "{}", resp.message);

        // A private address is still fine.
        let Json(resp) = create_rule(
            auth(2, false),
            State(state.clone()),
            Json(rule_req("ok", 20002, 11, None)),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    #[tokio::test]
    async fn create_rule_admin_can_target_local_address_for_self() {
        let (state, pool) = test_state().await;
        add_group(&pool, 11, 1, "shared-in").await;
        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(local_rule_req("r", 20000, None)),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    #[tokio::test]
    async fn create_rule_admin_for_user_owner_cannot_target_local_address() {
        let (state, pool) = test_state().await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 11, 1, "shared-in").await;
        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(local_rule_req("r", 20000, Some(3))),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM forward_rules")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn update_rule_user_cannot_retarget_to_local_address() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await;
        add_rule(&pool, 200, 2, 11, 12000, 0).await;

        for body in [
            UpdateRuleRequest {
                targets: Some(vec![relay_shared::protocol::RuleTargetRequest {
                    host: "0x7f000001".into(),
                    port: 80,
                    enabled: true,
                }]),
                ..Default::default()
            },
            UpdateRuleRequest {
                target_addr: Some("localhost".into()),
                ..Default::default()
            },
        ] {
            let Json(resp) =
                update_rule(auth(2, false), State(state.clone()), Path(200), Json(body)).await;
            assert_eq!(resp.code, 400, "{}", resp.message);
        }
    }

    /// An admin editing a regular user's rule is judged by the rule's owner.
    #[tokio::test]
    async fn update_rule_admin_editing_user_rule_cannot_set_local_target() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await;
        add_rule(&pool, 200, 2, 11, 12000, 0).await;
        add_rule(&pool, 201, 1, 11, 12001, 0).await;

        let local = || UpdateRuleRequest {
            target_addr: Some("127.0.0.1".into()),
            ..Default::default()
        };
        let Json(resp) = update_rule(
            auth(1, true),
            State(state.clone()),
            Path(200),
            Json(local()),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        // The admin's own rule is unrestricted.
        let Json(resp) = update_rule(
            auth(1, true),
            State(state.clone()),
            Path(201),
            Json(local()),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    /// Existing rules that already point at a local address keep working: an
    /// edit that does not touch the targets is not checked.
    #[tokio::test]
    async fn update_rule_user_existing_local_rule_can_still_be_renamed() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await;
        // add_rule stores target 127.0.0.1 directly in the table.
        add_rule(&pool, 200, 2, 11, 12000, 0).await;

        let Json(resp) = update_rule(
            auth(2, false),
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                name: Some("renamed".into()),
                upload_limit_mbps: Some(5),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    // ── listen ports: non-admin owners stay inside the group's port range ──

    async fn set_group_range(pool: &SqlitePool, gid: i64, range: &str) {
        sqlx::query("UPDATE device_groups SET port_range = ? WHERE id = ?")
            .bind(range)
            .bind(gid)
            .execute(pool)
            .await
            .unwrap();
    }

    /// A group left at the 1-65535 default means 10000-65535 to a user, the
    /// same pool auto-assignment draws from; an explicit range is honored.
    #[tokio::test]
    async fn create_rule_user_port_must_be_inside_the_group_range() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await;

        for (port, code) in [(80u16, 400), (9999, 400), (10000, 0), (65535, 0)] {
            let Json(resp) = create_rule(
                auth(2, false),
                State(state.clone()),
                Json(rule_req(&format!("r{port}"), port, 11, None)),
            )
            .await;
            assert_eq!(resp.code, code, "port {port}: {}", resp.message);
        }

        set_group_range(&pool, 11, "30000-30010").await;
        for (port, code) in [(29999u16, 400), (30011, 400), (30000, 0), (30010, 0)] {
            let Json(resp) = create_rule(
                auth(2, false),
                State(state.clone()),
                Json(rule_req(&format!("s{port}"), port, 11, None)),
            )
            .await;
            assert_eq!(resp.code, code, "port {port}: {}", resp.message);
        }
    }

    /// Admins are not restricted, but the owner decides: an admin creating a
    /// rule for a user is held to the user's range.
    #[tokio::test]
    async fn create_rule_admin_ignores_the_range_unless_the_owner_is_a_user() {
        let (state, pool) = test_state().await;
        add_user(&pool, 3, "bob", false).await;
        add_group(&pool, 11, 1, "shared-in").await;
        set_group_range(&pool, 11, "30000-30010").await;

        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(rule_req("own", 80, 11, None)),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        let Json(resp) = create_rule(
            auth(1, true),
            State(state.clone()),
            Json(rule_req("for-bob", 80, 11, Some(3))),
        )
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM forward_rules WHERE uid = 3")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    /// Only an edit that moves the port or the group is checked; a rule left
    /// where it is keeps working even if the range was narrowed since.
    #[tokio::test]
    async fn update_rule_user_port_is_checked_only_when_it_moves() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 11, 1, "shared-in").await;
        add_group(&pool, 12, 1, "other-in").await;
        set_group_range(&pool, 12, "40000-40010").await;
        add_rule(&pool, 200, 2, 11, 12000, 0).await;
        set_group_range(&pool, 11, "30000-30010").await;

        let upd = |body: UpdateRuleRequest| {
            let state = state.clone();
            async move {
                let Json(resp) =
                    update_rule(auth(2, false), State(state), Path(200), Json(body)).await;
                resp
            }
        };
        // Untouched port: fine, even though 12000 is now outside the range.
        let resp = upd(UpdateRuleRequest {
            name: Some("renamed".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        // Moving the port out of the range, or to another group whose range
        // does not hold the current port, is refused.
        let resp = upd(UpdateRuleRequest {
            listen_port: Some(31000),
            ..Default::default()
        })
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        let resp = upd(UpdateRuleRequest {
            device_group_in: Some(12),
            ..Default::default()
        })
        .await;
        assert_eq!(resp.code, 400, "{}", resp.message);
        // Moving it inside the range works.
        let resp = upd(UpdateRuleRequest {
            listen_port: Some(30005),
            ..Default::default()
        })
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
    }

    // ── admin flag comes from the database, not the token ──

    fn sign_token(sub: i64, admin: bool, token_version: i64) -> String {
        use crate::api::middleware::Claims;
        jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &Claims {
                sub,
                admin,
                sid: String::new(),
                token_version,
                exp: chrono::Utc::now().timestamp() as usize + 3600,
            },
            &jsonwebtoken::EncodingKey::from_secret(b"test-secret"),
        )
        .unwrap()
    }

    async fn admin_gate(state: &AppState, token: &str) -> bool {
        use axum::extract::FromRequestParts;
        let (mut parts, _) = axum::http::Request::builder()
            .uri("/admin/anything")
            .header("Authorization", format!("Bearer {token}"))
            .body(())
            .unwrap()
            .into_parts();
        AdminOnly::from_request_parts(&mut parts, state)
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn demoted_admin_with_old_admin_token_is_rejected() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "carol", true).await;
        let token = sign_token(2, true, 0);
        assert!(admin_gate(&state, &token).await, "still an admin in the db");

        sqlx::query("UPDATE users SET admin = 0 WHERE id = 2")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !admin_gate(&state, &token).await,
            "token says admin but the db no longer does"
        );
    }

    /// The database is authoritative both ways: a token minted with
    /// admin=false for a user who is an admin now still gets admin access.
    #[tokio::test]
    async fn db_admin_wins_over_token_claim() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "dave", true).await;
        assert!(admin_gate(&state, &sign_token(2, false, 0)).await);

        add_user(&pool, 3, "erin", false).await;
        assert!(!admin_gate(&state, &sign_token(3, true, 0)).await);
    }

    // ── PUT /groups/order ──

    /// Send `PUT /groups/order` through the real router, as the given user.
    /// Returns the HTTP status and, when the body is the JSON envelope, its code.
    async fn put_group_order(
        state: &AppState,
        user_id: i64,
        admin: bool,
        body: serde_json::Value,
    ) -> (axum::http::StatusCode, Option<i64>) {
        use tower::ServiceExt;
        let claims = crate::api::middleware::Claims {
            sub: user_id,
            admin,
            sid: String::new(),
            token_version: 0,
            exp: chrono::Utc::now().timestamp() as usize + 3600,
        };
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(state.config.jwt_secret.as_bytes()),
        )
        .unwrap();
        let req = axum::http::Request::builder()
            .method("PUT")
            .uri("/groups/order")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let resp = crate::api::routes()
            .with_state(state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let code = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v["code"].as_i64());
        (status, code)
    }

    async fn listed_group_ids(state: &AppState) -> Vec<i64> {
        use crate::db::repo::ResourceScope;
        state
            .db
            .list_groups(&ResourceScope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|g| g.id)
            .collect()
    }

    /// The admin sets the order; every listing follows and it is audited.
    #[tokio::test]
    async fn an_admin_can_reorder_groups_and_it_is_audited() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "admin2", true).await;
        add_group(&pool, 1, 1, "alpha").await;
        add_group(&pool, 2, 1, "beta").await;
        add_group(&pool, 3, 1, "gamma").await;

        let (status, code) =
            put_group_order(&state, 2, true, serde_json::json!({ "ids": [3, 1, 2] })).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(code, Some(0));
        assert_eq!(listed_group_ids(&state).await, vec![3, 1, 2]);

        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        let entry = rows
            .iter()
            .find(|e| e.action == "reorder_groups")
            .expect("a reorder must be audited");
        assert_eq!(entry.detail, "gamma > alpha > beta");
        assert_eq!(entry.actor_name, "admin2");
    }

    /// An id that is not a group, a repeated id and an empty list are all
    /// refused with 400, and the order is left alone.
    #[tokio::test]
    async fn reordering_with_unknown_repeated_or_no_ids_is_refused() {
        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "alpha").await;
        add_group(&pool, 2, 1, "beta").await;

        for ids in [
            serde_json::json!([2, 99, 1]),
            serde_json::json!([2, 2, 1]),
            serde_json::json!([]),
        ] {
            let (_, code) =
                put_group_order(&state, 1, true, serde_json::json!({ "ids": ids })).await;
            assert_eq!(code, Some(400), "ids {ids}");
            assert_eq!(listed_group_ids(&state).await, vec![1, 2], "ids {ids}");
        }
        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        assert!(
            rows.iter().all(|e| e.action != "reorder_groups"),
            "a refused reorder must not be audited"
        );
    }

    /// A regular user cannot change the order: HTTP 403, nothing changes.
    #[tokio::test]
    async fn a_non_admin_cannot_reorder_groups() {
        let (state, pool) = test_state().await;
        add_user(&pool, 2, "alice", false).await;
        add_group(&pool, 1, 1, "alpha").await;
        add_group(&pool, 2, 1, "beta").await;

        let (status, _) =
            put_group_order(&state, 2, false, serde_json::json!({ "ids": [2, 1] })).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        assert_eq!(listed_group_ids(&state).await, vec![1, 2]);
        let rows = state.db.query_audit_log(None, 50, 0).await.unwrap();
        assert!(rows.iter().all(|e| e.action != "reorder_groups"));
    }

    /// A group created through the API goes last, also after a reorder.
    #[tokio::test]
    async fn a_group_created_after_a_reorder_is_listed_last() {
        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "alpha").await;
        add_group(&pool, 2, 1, "beta").await;
        let (_, code) =
            put_group_order(&state, 1, true, serde_json::json!({ "ids": [2, 1] })).await;
        assert_eq!(code, Some(0));

        let Json(resp) = create_group(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Json(CreateGroupRequest {
                name: "late".into(),
                group_type: GroupType::In,
                connect_host: "1.2.3.4".into(),
                port_range: "20000-30000".into(),
                owner_uid: None,
                rate: None,
                hidden: None,
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        let new_id = resp.data.unwrap().id;
        assert_eq!(listed_group_ids(&state).await, vec![2, 1, new_id]);
    }

    /// /nodes (admin) stamps each row with its group's display order, so the page
    /// can list the groups in the order the admin arranged.
    #[tokio::test]
    async fn admin_node_rows_carry_the_group_sort_order() {
        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "alpha").await;
        add_group(&pool, 2, 1, "beta").await;
        put_status(&state, "node_status:1:node-a").await;
        put_status(&state, "node_status:2:node-b").await;
        let (_, code) =
            put_group_order(&state, 1, true, serde_json::json!({ "ids": [2, 1] })).await;
        assert_eq!(code, Some(0));

        let Json(resp) = crate::api::stats::get_node_status(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
        )
        .await;
        let mut order: Vec<(i64, i64)> = resp
            .data
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["group_id"].as_i64().unwrap(),
                    r["group_sort_order"].as_i64().unwrap(),
                )
            })
            .collect();
        order.sort();
        assert_eq!(order, vec![(1, 2), (2, 1)]);
    }

    #[tokio::test]
    async fn rule_update_notifies_target_group_not_unrelated_groups() {
        let (state, pool) = test_state().await;
        seed_rule_and_group(&pool).await;
        add_group(&pool, 21, 1, "g-other").await;

        let (_id20, mut rx20) = state.node_connections.register(20, None).await;
        let (_id21, mut rx21) = state.node_connections.register(21, None).await;
        let (_id99, mut rx99) = state.node_connections.register(99, None).await;

        let Json(resp) = update_rule(
            AuthUser {
                user_id: 1,
                admin: true,
            },
            State(state.clone()),
            Path(200),
            Json(UpdateRuleRequest {
                device_group_in: Some(21),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(resp.code, 0, "{}", resp.message);
        assert!(rx20.try_recv().is_ok(), "old group 20 must be notified");
        assert!(rx21.try_recv().is_ok(), "new group 21 must be notified");
        assert!(
            rx99.try_recv().is_err(),
            "unrelated group 99 must stay quiet"
        );
    }

    #[tokio::test]
    async fn delete_node_status_preserves_geoip_for_sibling_sharing_ip() {
        use crate::api::stats::{delete_node_status, DeleteStatusQuery};
        let (state, pool) = test_state().await;
        add_group(&pool, 1, 1, "alpha").await;
        state
            .db
            .set(
                "node_status:1:node-a",
                r#"{"updated_at":"2000-01-01T00:00:00Z","public_ipv4":"203.0.113.10"}"#,
            )
            .await
            .unwrap();
        state
            .db
            .set(
                "node_status:1:node-b",
                r#"{"updated_at":"2000-01-01T00:00:00Z","public_ipv4":"203.0.113.10"}"#,
            )
            .await
            .unwrap();
        state
            .db
            .set(
                "geoip:203.0.113.10",
                r#"{"country_code":"JP","country_name":"Japan","cached_at":"2026-01-01T00:00:00Z"}"#,
            )
            .await
            .unwrap();

        let Json(r1) = delete_node_status(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Path((1,)),
            Query(DeleteStatusQuery {
                node_id: Some("node-a".into()),
            }),
        )
        .await;
        assert_eq!(r1.code, 0, "{}", r1.message);
        assert!(
            state.db.get("geoip:203.0.113.10").await.unwrap().is_some(),
            "shared GeoIP cache must survive while sibling node-b still uses it"
        );

        let Json(r2) = delete_node_status(
            AdminOnly { user_id: 1 },
            State(state.clone()),
            Path((1,)),
            Query(DeleteStatusQuery {
                node_id: Some("node-b".into()),
            }),
        )
        .await;
        assert_eq!(r2.code, 0, "{}", r2.message);
        assert!(
            state.db.get("geoip:203.0.113.10").await.unwrap().is_none(),
            "GeoIP cache must be deleted once the last node using it is removed"
        );
    }

    #[tokio::test]
    async fn rule_category_normalizes_and_category_only_update_skips_node_broadcast() {
        let (state, pool) = test_state().await;
        add_group(&pool, 20, 1, "shared-in").await;

        // Create with padded category -> trimmed; case kept.
        let mut req1 = rule_req("r1", 21000, 20, None);
        req1.category = "  HK  ".into();
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(req1)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        // Distinct case is stored distinctly.
        let mut req2 = rule_req("r2", 21001, 20, None);
        req2.category = "hk".into();
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(req2)).await;
        assert_eq!(resp.code, 0, "{}", resp.message);

        // Over 32 chars is rejected with 400.
        let mut req_long = rule_req("r3", 21002, 20, None);
        req_long.category = "a".repeat(33);
        let Json(resp) = create_rule(auth(1, true), State(state.clone()), Json(req_long)).await;
        assert_eq!(resp.code, 400, "{}", resp.message);

        let rules = state
            .db
            .list_rules(&crate::db::repo::ResourceScope::All)
            .await
            .unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].category, "HK");
        assert_eq!(rules[1].category, "hk");
        let rule_id = rules[0].id;

        // Category-only update skips node config_changed notification.
        expect_broadcasts(&state, 0, async {
            let Json(resp) = update_rule(
                auth(1, true),
                State(state.clone()),
                Path(rule_id),
                Json(UpdateRuleRequest {
                    category: Some("  JP  ".into()),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 0, "{}", resp.message);
        })
        .await;
        let updated = state
            .db
            .find_rule_by_id(rule_id, &crate::db::repo::ResourceScope::All)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.category, "JP");

        // Clearing category to whitespace-only also skips node notification.
        expect_broadcasts(&state, 0, async {
            let Json(resp) = update_rule(
                auth(1, true),
                State(state.clone()),
                Path(rule_id),
                Json(UpdateRuleRequest {
                    category: Some("   ".into()),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 0, "{}", resp.message);
        })
        .await;
        let cleared = state
            .db
            .find_rule_by_id(rule_id, &crate::db::repo::ResourceScope::All)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleared.category, "");

        // Updating category together with a real field still notifies nodes.
        expect_broadcasts(&state, 1, async {
            let Json(resp) = update_rule(
                auth(1, true),
                State(state.clone()),
                Path(rule_id),
                Json(UpdateRuleRequest {
                    category: Some("SG".into()),
                    paused: Some(true),
                    ..Default::default()
                }),
            )
            .await;
            assert_eq!(resp.code, 0, "{}", resp.message);
        })
        .await;
    }
}
