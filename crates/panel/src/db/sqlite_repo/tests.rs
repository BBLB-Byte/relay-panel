// ── Contract tests ──
//
// These tests exercise the SqliteRepository trait impls DIRECTLY (not via the
// HTTP handlers). They pin the contract each Repository method must satisfy so
// PR2's PgRepository can re-run the same assertions against its own impl.
//
// What they DON'T cover: handler wiring (covered by api::admin / api::node
// tests), SQL dialect specifics (the SQL strings themselves), or the
// transactional batch edge cases (already covered by api::node::tests).

use super::SqliteRepository;
use crate::db::error::DbError;
use crate::db::repo::*;
use crate::db::schema::SCHEMA_SQL;
use relay_shared::protocol::TrafficEntry;
use sqlx::sqlite::SqlitePoolOptions;

/// Build a fresh in-memory DB wrapped in a SqliteRepository. The schema is
/// created via SCHEMA_SQL so every table + seed row (admin user and builtin
/// tunnel profiles) is present.
async fn repo() -> SqliteRepository {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query(SCHEMA_SQL).execute(&pool).await.unwrap();
    SqliteRepository::new(pool)
}

/// Seed an inbound device_group with the given id (rules reference
/// device_group_in via FK, so the group must exist before any rule).
async fn seed_group(db: &SqliteRepository, gid: i64) {
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (?, 'gin', 'in', ?, 1)",
    )
    .bind(gid)
    .bind(format!("tok-{gid}"))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// Seed an inbound device_group with an explicit `port_range` (the auto-assign
/// pool). Mirrors `seed_group` but lets a test pin the range under test.
async fn seed_group_with_range(db: &SqliteRepository, gid: i64, range: &str) {
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid, port_range) \
         VALUES (?, 'gin', 'in', ?, 1, ?)",
    )
    .bind(gid)
    .bind(format!("tok-{gid}"))
    .bind(range)
    .execute(&db.pool)
    .await
    .unwrap();
}

/// Insert a user row with the given id + admin flag (FK target for groups).
async fn seed_user(db: &SqliteRepository, id: i64, admin: bool) {
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (?, ?, 'x', ?)")
        .bind(id)
        .bind(format!("u{id}"))
        .bind(admin as i64)
        .execute(&db.pool)
        .await
        .unwrap();
}

/// Insert a device group owned by `uid` with an explicit group_type.
async fn seed_group_typed(db: &SqliteRepository, gid: i64, uid: i64, gtype: &str) {
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, connect_host, uid) \
         VALUES (?, ?, ?, ?, '1.2.3.4', ?)",
    )
    .bind(gid)
    .bind(format!("g{gid}"))
    .bind(gtype)
    .bind(format!("tok-{gid}"))
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
}

/// v0.4.12 PR1 (scenario 1): an admin-owned `group_type='in'` group is
/// visible to a regular user even with NO rules. (scenario 8): the summary
/// DTO carries no token/uid/config columns.
#[tokio::test]
async fn shared_groups_lists_admin_inbound_for_user_without_rules() {
    let db = repo().await; // uid=1 admin is seeded
    seed_user(&db, 2, false).await; // alice (regular)
    seed_group_typed(&db, 10, 1, "in").await; // admin-owned inbound

    let shared = db.list_shared_groups(2, false).await.unwrap();
    assert_eq!(shared.len(), 1, "alice sees the admin inbound group");
    assert_eq!(shared[0].id, 10);
    // DTO is a SharedGroupSummary — it structurally cannot carry token/uid/
    // config/fallback_group (compile-time guarantee), so a positive id match
    // is sufficient here.
}

/// scenario 2: out / monitor groups never appear in the shared list.
#[tokio::test]
async fn shared_groups_excludes_non_inbound_types() {
    let db = repo().await;
    seed_user(&db, 2, false).await;
    seed_group_typed(&db, 10, 1, "in").await;
    seed_group_typed(&db, 11, 1, "out").await;
    seed_group_typed(&db, 12, 1, "monitor").await;

    let shared = db.list_shared_groups(2, false).await.unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].id, 10, "only the 'in' group is shared");
}

/// scenario 3: a regular user never sees ANOTHER regular user's group, even
/// if it's an inbound group. Only admin-owned groups are shared.
#[tokio::test]
async fn shared_groups_excludes_other_regular_users_groups() {
    let db = repo().await;
    seed_user(&db, 2, false).await; // alice
    seed_user(&db, 3, false).await; // bob (regular)
    seed_group_typed(&db, 20, 3, "in").await; // bob's inbound group

    let shared = db.list_shared_groups(2, false).await.unwrap();
    assert!(
        shared.is_empty(),
        "alice must NOT see bob's (regular user) inbound group"
    );
}

/// v1.0.7: list_shared_groups still RETURNS a hidden group (carrying the
/// `hidden` flag) — the node-status handler is the only place that drops it,
/// so the rule dropdown keeps listing hidden lines. Admins see it too.
#[tokio::test]
async fn shared_groups_carries_hidden_flag_and_still_lists_hidden() {
    let db = repo().await; // uid=1 admin is seeded
    seed_user(&db, 2, false).await; // alice (regular)
    seed_group_typed(&db, 10, 1, "in").await; // admin-owned inbound, visible
    seed_group_typed(&db, 11, 1, "in").await; // admin-owned inbound, to hide
    sqlx::query("UPDATE device_groups SET hidden = 1 WHERE id = 11")
        .execute(&db.pool)
        .await
        .unwrap();

    // Regular user: BOTH groups are listed; the hidden one carries hidden=true
    // so the node-status path can drop it while the rule dropdown keeps it.
    let shared = db.list_shared_groups(2, false).await.unwrap();
    assert_eq!(
        shared.len(),
        2,
        "hidden group must STILL be listed for rules"
    );
    assert!(shared.iter().any(|g| g.id == 11 && g.hidden));
    assert!(shared.iter().any(|g| g.id == 10 && !g.hidden));

    // Admin: list_groups (unscoped) returns BOTH — hidden does not affect the
    // admin management view.
    let all = db.list_groups(&ResourceScope::All).await.unwrap();
    assert!(
        all.iter().any(|g| g.id == 11 && g.hidden),
        "admin must still see the hidden group, flagged hidden=true"
    );
    assert!(all.iter().any(|g| g.id == 10 && !g.hidden));
}

/// An admin caller gets an empty shared list (admins manage groups directly).
#[tokio::test]
async fn shared_groups_empty_for_admin() {
    let db = repo().await;
    seed_group_typed(&db, 10, 1, "in").await;
    let shared = db.list_shared_groups(1, true).await.unwrap();
    assert!(shared.is_empty());
}

#[tokio::test]
async fn rule_targets_replace_and_list_enabled_in_order() {
    let db = repo().await;
    seed_group(&db, 1).await;
    db.insert_quota_guarded(
        "multi",
        1,
        21000,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        1,
        None,
        "direct",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    let rule = db.list_rules(&ResourceScope::All).await.unwrap().remove(0);

    db.replace_rule_targets(
        rule.id,
        &ResourceScope::All,
        &[
            relay_shared::protocol::RuleTargetRequest {
                host: "a.example.com".into(),
                port: 1001,
                enabled: true,
            },
            relay_shared::protocol::RuleTargetRequest {
                host: "b.example.com".into(),
                port: 1002,
                enabled: false,
            },
            relay_shared::protocol::RuleTargetRequest {
                host: "c.example.com".into(),
                port: 1003,
                enabled: true,
            },
        ],
    )
    .await
    .unwrap();

    let all = db
        .list_rule_targets(rule.id, &ResourceScope::All)
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].host, "a.example.com");
    assert_eq!(all[1].position, 2);
    assert!(!all[1].enabled);

    let enabled = db
        .list_enabled_rule_targets(rule.id, &ResourceScope::All)
        .await
        .unwrap();
    assert_eq!(enabled.len(), 2);
    assert_eq!(enabled[0].host, "a.example.com");
    assert_eq!(enabled[1].host, "c.example.com");
}

// ── UserRepository ──

#[tokio::test]
async fn user_find_by_username_distinguishes_banned() {
    let db = repo().await;
    // Seed a non-admin, non-banned user via the public API.
    db.insert_user("alice", "$2b$12$hash").await.unwrap();

    // find_by_username finds her regardless of banned flag.
    assert!(db.find_by_username("alice").await.unwrap().is_some());

    // Ban her; find_by_username_not_banned should now skip her.
    sqlx::query("UPDATE users SET banned = 1 WHERE username = 'alice'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(db
        .find_by_username_not_banned("alice")
        .await
        .unwrap()
        .is_none());
    // ...but find_by_username still returns the row.
    assert!(db.find_by_username("alice").await.unwrap().is_some());
}

#[tokio::test]
async fn user_insert_returns_unique_violation_on_duplicate() {
    let db = repo().await;
    db.insert_user("alice", "h1").await.unwrap();
    // A second insert with the same username must surface as
    // DbError::UniqueViolation, not a raw sqlx::Error or a silent success.
    // Callers rely on this to map a duplicate username to 409.
    match db.insert_user("alice", "h2").await {
        Err(DbError::UniqueViolation) => {}
        other => panic!("expected UniqueViolation, got {:?}", other),
    }
}

#[tokio::test]
async fn user_update_password_and_find_password_by_id_round_trip() {
    let db = repo().await;
    db.insert_user("alice", "old-hash").await.unwrap();
    let uid = db.find_by_username("alice").await.unwrap().unwrap().id;

    // Initially the stored hash is what we inserted.
    assert_eq!(
        db.find_password_by_id(uid).await.unwrap().as_deref(),
        Some("old-hash")
    );
    // Update and re-read.
    assert_eq!(db.update_password(uid, "new-hash").await.unwrap(), 1);
    assert_eq!(
        db.find_password_by_id(uid).await.unwrap().as_deref(),
        Some("new-hash")
    );
    // Update on a non-existent id affects 0 rows.
    assert_eq!(db.update_password(999_999, "x").await.unwrap(), 0);
}

#[tokio::test]
async fn user_update_own_username_round_trip_and_duplicate() {
    let db = repo().await;
    db.insert_user("alice", "h1").await.unwrap();
    db.insert_user("bob", "h2").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;

    assert_eq!(db.update_own_username(alice, "alice_new").await.unwrap(), 1);
    assert!(db.find_by_username("alice").await.unwrap().is_none());
    assert!(db.find_by_username("alice_new").await.unwrap().is_some());

    match db.update_own_username(alice, "bob").await {
        Err(DbError::UniqueViolation) => {}
        other => panic!("expected UniqueViolation, got {:?}", other),
    }
    assert_eq!(db.update_own_username(999_999, "nobody").await.unwrap(), 0);
}

#[tokio::test]
async fn user_update_fields_only_touches_present_columns() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let uid = db.find_by_username("alice").await.unwrap().unwrap().id;

    // Update only max_rules; other fields must stay at their seeded values.
    assert_eq!(
        db.update_user_fields(uid, Some(7), None, None, None)
            .await
            .unwrap(),
        1
    );
    let row: (i32, i64, bool) =
        sqlx::query_as("SELECT max_rules, traffic_limit, banned FROM users WHERE id = ?")
            .bind(uid)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(row.0, 7);
    assert_eq!(row.1, 0, "traffic_limit must be untouched");
    assert!(!row.2, "banned must be untouched");

    // With no fields present, returns 0 and writes nothing.
    assert_eq!(
        db.update_user_fields(uid, None, None, None, None)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn user_is_admin_and_exists_by_id_distinguish_known_rows() {
    let db = repo().await;
    // SCHEMA_SQL seeds user id=1 as admin. Find him.
    assert!(db.exists_by_id(1).await.unwrap());
    assert!(db.is_admin(1).await.unwrap());

    // A non-existent id: exists=false, is_admin=false.
    assert!(!db.exists_by_id(999_999).await.unwrap());
    assert!(!db.is_admin(999_999).await.unwrap());

    // Insert a non-admin and confirm is_admin returns false but exists true.
    db.insert_user("alice", "h").await.unwrap();
    let uid = db.find_by_username("alice").await.unwrap().unwrap().id;
    assert!(db.exists_by_id(uid).await.unwrap());
    assert!(!db.is_admin(uid).await.unwrap());
}

#[tokio::test]
async fn user_reset_traffic_zeros_user_and_owned_rules_atomically() {
    let db = repo().await;
    seed_group(&db, 1).await;
    db.insert_user("alice", "h").await.unwrap();
    let uid = db.find_by_username("alice").await.unwrap().unwrap().id;
    // Pre-charge traffic on the user and one rule.
    sqlx::query("UPDATE users SET traffic_used = 500 WHERE id = ?")
        .bind(uid)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (name, uid, listen_port, device_group_in, target_addr, target_port, traffic_used) \
         VALUES ('r1', ?, 20000, 1, '127.0.0.1', 80, 250)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();

    db.reset_traffic(uid).await.unwrap();

    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE uid = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(user_t.0, 0);
    assert_eq!(rule_t.0, 0);
}

#[tokio::test]
async fn user_delete_non_admin_protects_admins() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;

    // Alice (non-admin) is deletable.
    assert_eq!(db.delete_non_admin(alice).await.unwrap(), 1);
    assert!(!db.exists_by_id(alice).await.unwrap());

    // User id=1 is admin — delete_non_admin must refuse (0 rows affected).
    assert_eq!(db.delete_non_admin(1).await.unwrap(), 0);
    assert!(db.exists_by_id(1).await.unwrap(), "admin must still exist");
}

#[tokio::test]
async fn user_delete_cascade_clears_rules_groups_profiles_and_user() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let uid = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (name, group_type, token, uid) \
         VALUES ('g1', 'in', 'tok-1', ?)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES ('r1', ?, 20000, 1, '127.0.0.1', 80)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
    // A custom (non-builtin) tunnel profile owned by alice. This is the row
    // the pre-v0.4.4 cascade missed — it would FK-block the user delete AFTER
    // rules+groups were already gone, leaving a half-deleted account.
    sqlx::query(
        "INSERT INTO tunnel_profiles (name, transport, uid) \
         VALUES ('alice-custom', 'ws', ?)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();

    let affected = db.delete_user_cascade(uid).await.unwrap();
    assert_eq!(affected, 1, "the user row must be deleted");

    let rules: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM forward_rules WHERE uid = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let groups: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM device_groups WHERE uid = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let profiles: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tunnel_profiles WHERE uid = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users WHERE id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rules.0, 0);
    assert_eq!(groups.0, 0);
    assert_eq!(profiles.0, 0, "custom tunnel profile must be deleted too");
    assert_eq!(user.0, 0, "user row must be gone");
}

#[tokio::test]
async fn user_delete_cascade_refuses_admin_and_rolls_back() {
    // Admin (id=1, seeded) with owned resources. The cascade must delete
    // NOTHING and return 0 — the admin guard + rollback protect the account.
    let db = repo().await;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (1, 'admin-g', 'in', 'tok-admin', 1)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (1, 'admin-r', 1, 21000, 1, '127.0.0.1', 80)",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let affected = db.delete_user_cascade(1).await.unwrap();
    assert_eq!(affected, 0, "admin delete must affect 0 rows");

    let groups: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM device_groups WHERE uid = 1")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let rules: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM forward_rules WHERE uid = 1")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        groups.0, 1,
        "admin group must be rolled back (still present)"
    );
    assert_eq!(rules.0, 1, "admin rule must be rolled back (still present)");
    assert!(db.exists_by_id(1).await.unwrap(), "admin must still exist");
}

#[tokio::test]
async fn user_placeholder_password_methods_round_trip() {
    let db = repo().await;
    // SCHEMA_SQL seeds user id=1 with the placeholder password, so the
    // count should start at 1.
    assert_eq!(db.count_placeholder_admin_password().await.unwrap(), 1);

    // Replace the seeded admin with custom credentials; count must drop to 0.
    db.replace_placeholder_admin_credentials("root_admin", "$2b$12$realhash", false)
        .await
        .unwrap();
    assert_eq!(db.count_placeholder_admin_password().await.unwrap(), 0);

    // A second replace is a no-op (the WHERE no longer matches).
    db.replace_placeholder_admin_credentials("other", "$2b$12$other", true)
        .await
        .unwrap();
    let stored: (String, String) =
        sqlx::query_as("SELECT username, password FROM users WHERE id = 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored.0, "root_admin", "second replace must not rename");
    assert_eq!(
        stored.1, "$2b$12$realhash",
        "second replace must not overwrite"
    );
}

// ── RuleRepository ──

#[tokio::test]
async fn rule_insert_quota_guarded_respects_max_rules() {
    let db = repo().await;
    seed_group(&db, 1).await;
    // Use the seeded admin user (id=1). Cap his max_rules at 2.
    sqlx::query("UPDATE users SET max_rules = 2 WHERE id = 1")
        .execute(&db.pool)
        .await
        .unwrap();

    // Two inserts succeed.
    assert_eq!(
        db.insert_quota_guarded(
            "r1",
            1,
            20000,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "127.0.0.1",
            80,
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        db.insert_quota_guarded(
            "r2",
            1,
            20001,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "127.0.0.1",
            80,
        )
        .await
        .unwrap(),
        1
    );
    // Third insert hits the quota: WHERE rejects → 0 rows affected.
    assert_eq!(
        db.insert_quota_guarded(
            "r3",
            1,
            20002,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "127.0.0.1",
            80,
        )
        .await
        .unwrap(),
        0,
        "quota guard must reject the third insert"
    );

    // max_rules = 0 means unlimited.
    sqlx::query("UPDATE users SET max_rules = 0 WHERE id = 1")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.insert_quota_guarded(
            "r4",
            1,
            20003,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "127.0.0.1",
            80,
        )
        .await
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn rule_insert_quota_guarded_surfaces_port_unique_violation() {
    let db = repo().await;
    seed_group(&db, 1).await;
    // First insert on port 20000 succeeds.
    db.insert_quota_guarded(
        "r1",
        1,
        20000,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        1,
        None,
        "direct",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    // Second insert on the SAME group + SAME port + overlapping socket type
    // hits the in-transaction port pre-check → DbError::PortConflict (NOT a
    // silent 0, NOT UniqueViolation). The handler relies on this to map to
    // a 409. (The partial unique index is the backstop if a concurrent
    // insert slips past the pre-check.)
    match db
        .insert_quota_guarded(
            "r2",
            1,
            20000,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "127.0.0.1",
            80,
        )
        .await
    {
        Err(DbError::PortConflict) => {}
        other => panic!("expected PortConflict on port collision, got {:?}", other),
    }
}

/// v1.2 regression: the same listen_port may be reused across TWO different
/// inbound groups (the per-group partial unique index allows it). Before v1.2,
/// create_rule re-looked-up the new rule by (owner_uid, listen_port) — which
/// ignores device_group_in — so the second create_rule_full's targets / LB /
/// rate limits were written to the FIRST (wrong) rule. create_rule_full returns
/// the id straight from the INSERT, so the side-tables land on the right rule.
#[tokio::test]
async fn rule_create_full_cross_group_no_crosstalk() {
    let db = repo().await; // uid=1 admin seeded
    seed_group(&db, 1).await; // inbound group 1
    seed_group(&db, 2).await; // inbound group 2

    // Rule A on group 1, port 10000, ONE target, default LB ("first"), no caps.
    let id_a = db
        .create_rule_full(
            "ruleA",
            1,
            10000,
            "tcp_udp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "1.1.1.1",
            80,
            &[relay_shared::protocol::RuleTargetRequest {
                host: "a.example.com".into(),
                port: 1001,
                enabled: true,
            }],
            "first",
            0,
            0,
            None,
            false,
            &crate::db::repo::RuleProxyProtocol::default(),
            "",
        )
        .await
        .unwrap()
        .expect("rule A created");

    // Rule B on group 2, SAME port 10000, THREE distinct targets + round_robin
    // LB + up/down rate caps. Under the old bug this clobbered rule A.
    let id_b = db
        .create_rule_full(
            "ruleB",
            1,
            10000,
            "tcp_udp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            2,
            None,
            "direct",
            "2.2.2.2",
            80,
            &[
                relay_shared::protocol::RuleTargetRequest {
                    host: "b1.example.com".into(),
                    port: 2001,
                    enabled: true,
                },
                relay_shared::protocol::RuleTargetRequest {
                    host: "b2.example.com".into(),
                    port: 2002,
                    enabled: true,
                },
                relay_shared::protocol::RuleTargetRequest {
                    host: "b3.example.com".into(),
                    port: 2003,
                    enabled: true,
                },
            ],
            "round_robin",
            50,
            100,
            None,
            false,
            &crate::db::repo::RuleProxyProtocol::default(),
            "",
        )
        .await
        .unwrap()
        .expect("rule B created");

    assert_ne!(id_a, id_b, "two distinct rules must have distinct ids");

    // Rule A is UNTOUCHED: still one target, LB "first", zero caps.
    let a = db
        .find_rule_by_id(id_a, &ResourceScope::All)
        .await
        .unwrap()
        .expect("rule A exists");
    assert_eq!(a.device_group_in, 1);
    assert_eq!(a.load_balance_strategy, "first");
    assert_eq!(a.upload_limit_mbps, 0);
    assert_eq!(a.download_limit_mbps, 0);
    let a_targets = db
        .list_rule_targets(id_a, &ResourceScope::All)
        .await
        .unwrap();
    assert_eq!(a_targets.len(), 1, "rule A keeps exactly its one target");
    assert_eq!(a_targets[0].host, "a.example.com");

    // Rule B got everything: three targets, round_robin, the rate caps.
    let b = db
        .find_rule_by_id(id_b, &ResourceScope::All)
        .await
        .unwrap()
        .expect("rule B exists");
    assert_eq!(b.device_group_in, 2);
    assert_eq!(b.load_balance_strategy, "round_robin");
    assert_eq!(b.upload_limit_mbps, 50);
    assert_eq!(b.download_limit_mbps, 100);
    let b_targets = db
        .list_rule_targets(id_b, &ResourceScope::All)
        .await
        .unwrap();
    assert_eq!(b_targets.len(), 3, "rule B got its three targets");
    assert_eq!(b_targets[0].host, "b1.example.com");
    assert_eq!(b_targets[2].host, "b3.example.com");
}

/// v1.2 regression: create_rule_full is one transaction, so a failure in the
/// targets write (here a port=0 target violates the table's CHECK constraint)
/// must roll back the rule-row INSERT — no half-rule left behind.
#[tokio::test]
async fn rule_create_full_rollback_on_target_failure() {
    let db = repo().await;
    seed_group(&db, 1).await;

    // port 0 is a valid u16 but violates forward_rule_targets CHECK (port >= 1),
    // so the target INSERT inside the transaction fails.
    let err = db
        .create_rule_full(
            "doomed",
            1,
            30000,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "1.1.1.1",
            80,
            &[relay_shared::protocol::RuleTargetRequest {
                host: "bad.example.com".into(),
                port: 0,
                enabled: true,
            }],
            "first",
            0,
            0,
            None,
            false,
            &crate::db::repo::RuleProxyProtocol::default(),
            "",
        )
        .await;
    assert!(err.is_err(), "the bad target must fail the whole call");

    // No half-rule residue: zero rows on port 30000 for this owner.
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM forward_rules WHERE uid = 1 AND listen_port = 30000",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(count, 0, "transaction must roll back, leaving no rule row");
    // And no orphan targets either.
    let target_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM forward_rule_targets WHERE rule_id IN \
             (SELECT id FROM forward_rules WHERE uid = 1)",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(target_count, 0, "no orphan target rows");
}

/// v1.2: create_rule_full reports Ok(None) (not an error, not a row) when the
/// owner's max_rules quota is exhausted, so the service can map that to a 400.
#[tokio::test]
async fn rule_create_full_quota_exhausted_returns_none() {
    let db = repo().await;
    seed_group(&db, 1).await;
    sqlx::query("UPDATE users SET max_rules = 1 WHERE id = 1")
        .execute(&db.pool)
        .await
        .unwrap();

    // First create succeeds with Some(id).
    assert!(
        db.create_rule_full(
            "r1",
            1,
            40000,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "1.1.1.1",
            80,
            &[relay_shared::protocol::RuleTargetRequest {
                host: "a.example.com".into(),
                port: 80,
                enabled: true,
            }],
            "first",
            0,
            0,
            None,
            false,
            &crate::db::repo::RuleProxyProtocol::default(),
            "",
        )
        .await
        .unwrap()
        .is_some(),
        "first rule within quota returns Some(id)"
    );

    // Second create hits the quota guard → Ok(None), and crucially no new row.
    assert_eq!(
        db.create_rule_full(
            "r2",
            1,
            40001,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "1.1.1.1",
            80,
            &[relay_shared::protocol::RuleTargetRequest {
                host: "a.example.com".into(),
                port: 80,
                enabled: true,
            }],
            "first",
            0,
            0,
            None,
            false,
            &crate::db::repo::RuleProxyProtocol::default(),
            "",
        )
        .await
        .unwrap(),
        None,
        "quota exhaustion returns Ok(None)"
    );

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM forward_rules WHERE uid = 1")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "the over-quota create wrote no row");
}

/// v0.4.11 PR4: a pure-TCP and a pure-UDP rule may share the same port on
/// the same group; two TCP-bearing (or two UDP-bearing) rules may not.
#[tokio::test]
async fn rule_insert_quota_guarded_tcp_udp_share_port() {
    let db = repo().await;
    seed_group(&db, 1).await;
    let insert = |name: &'static str, proto: &'static str| {
        let db = &db;
        async move {
            db.insert_quota_guarded(
                name,
                1,
                20000,
                proto,
                "raw",
                "raw",
                "direct",
                "raw",
                None,
                1,
                None,
                "direct",
                "127.0.0.1",
                80,
            )
            .await
        }
    };
    // tcp on 20000 → OK.
    insert("r1", "tcp").await.unwrap();
    // udp on the SAME port + group → OK (different socket type).
    insert("r2", "udp").await.unwrap();
    // Another tcp on 20000 → PortConflict (TCP already held).
    match insert("r3", "tcp").await {
        Err(DbError::PortConflict) => {}
        other => panic!("expected PortConflict for second tcp, got {:?}", other),
    }
    // Another udp on 20000 → PortConflict (UDP already held).
    match insert("r4", "udp").await {
        Err(DbError::PortConflict) => {}
        other => panic!("expected PortConflict for second udp, got {:?}", other),
    }
    // tcp_udp on 20000 → PortConflict (overlaps both).
    match insert("r5", "tcp_udp").await {
        Err(DbError::PortConflict) => {}
        other => panic!("expected PortConflict for tcp_udp, got {:?}", other),
    }
}

/// v0.4.11 PR4: the same port on a DIFFERENT group is allowed (independent
/// pools). Different users sharing one group share its pool — modeled here
/// by inserting two rules with different uids into the same group.
#[tokio::test]
async fn rule_insert_quota_guarded_port_scoped_by_group() {
    let db = repo().await;
    seed_group(&db, 1).await;
    seed_group(&db, 2).await;
    let insert = |name: &'static str, uid: i64, group: i64| {
        let db = &db;
        async move {
            db.insert_quota_guarded(
                name,
                uid,
                20000,
                "tcp",
                "raw",
                "raw",
                "direct",
                "raw",
                None,
                group,
                None,
                "direct",
                "127.0.0.1",
                80,
            )
            .await
        }
    };
    // group 1, port 20000 → OK.
    insert("r1", 1, 1).await.unwrap();
    // group 2, same port → OK (different group).
    insert("r2", 1, 2).await.unwrap();
    // group 1 again from a DIFFERENT user → shared pool → PortConflict.
    match insert("r3", 2, 1).await {
        Err(DbError::PortConflict) => {}
        other => panic!(
            "expected PortConflict on shared group pool, got {:?}",
            other
        ),
    }
}

// ── v1.2.x: auto_assign_port honors the group's port_range ──

/// An explicit narrow range confines every auto-assigned port to that range.
#[tokio::test]
async fn auto_assign_port_stays_within_explicit_group_range() {
    use crate::service::rules::auto_assign_port;
    let db = repo().await;
    seed_group_with_range(&db, 1, "65000-65100").await;
    // Nothing is occupied, so every draw is valid — assert it stays in-range
    // across many random starts (the ring scan starts at a random offset).
    for _ in 0..30 {
        let p = auto_assign_port(&db, 1, "tcp").await.unwrap();
        assert!(
            (65000..=65100).contains(&p),
            "auto port {} escaped the configured 65000-65100 range",
            p
        );
    }
}

/// The `1-65535` schema default (seed_group leaves it unset → default) is the
/// "全可转发" sentinel and maps to the 10000-65535 pool, never a system port.
#[tokio::test]
async fn auto_assign_port_sentinel_uses_default_pool() {
    use crate::service::rules::auto_assign_port;
    let db = repo().await;
    seed_group(&db, 1).await; // port_range defaults to '1-65535'
    for _ in 0..30 {
        let p = auto_assign_port(&db, 1, "tcp").await.unwrap();
        assert!(
            (10000..=65535).contains(&p),
            "sentinel must map to 10000-65535, got {}",
            p
        );
    }
}

/// A full range errors (naming the real range) instead of spilling outside it —
/// and the fullness is socket-type scoped: a TCP occupant doesn't block UDP.
#[tokio::test]
async fn auto_assign_port_errors_when_range_full() {
    use crate::service::rules::auto_assign_port;
    let db = repo().await;
    seed_group_with_range(&db, 1, "50000-50000").await;
    // Occupy the pool's only port with a TCP rule on this group.
    db.insert_quota_guarded(
        "r1",
        1,
        50000,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        1,
        None,
        "direct",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    let err = auto_assign_port(&db, 1, "tcp").await.unwrap_err();
    assert!(
        err.contains("50000-50000"),
        "error must name the exhausted range, got {:?}",
        err
    );
    // A UDP-bearing rule doesn't conflict with the TCP occupant → still fits.
    let p = auto_assign_port(&db, 1, "udp").await.unwrap();
    assert_eq!(p, 50000, "udp must reuse the port held only by tcp");
}

/// A non-existent group id (None port_range) falls back to the default pool
/// rather than erroring.
#[tokio::test]
async fn auto_assign_port_missing_group_uses_default_pool() {
    use crate::service::rules::auto_assign_port;
    let db = repo().await;
    let p = auto_assign_port(&db, 999, "tcp").await.unwrap();
    assert!(
        (10000..=65535).contains(&p),
        "missing group must use the default pool, got {}",
        p
    );
}

#[tokio::test]
async fn rule_update_rule_fields_partial_update() {
    let db = repo().await;
    seed_group(&db, 1).await;
    db.insert_quota_guarded(
        "r1",
        1,
        20000,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        1,
        None,
        "direct",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    let rule_id = db
        .list_rules(&ResourceScope::All)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .id;

    // Rename only; protocol must be untouched.
    assert_eq!(
        db.update_rule_fields(
            rule_id,
            &ResourceScope::All,
            Some("renamed"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap(),
        1
    );
    let row: (String, String) =
        sqlx::query_as("SELECT name, protocol FROM forward_rules WHERE id = ?")
            .bind(rule_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(row.0, "renamed");
    assert_eq!(row.1, "tcp", "protocol must be untouched");

    // Switching to direct clears device_group_out via Some(None) (the
    // outer-Some / inner-None shape), not a separate force flag.
    assert_eq!(
        db.update_rule_fields(
            rule_id,
            &ResourceScope::All,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(None),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap(),
        1
    );
    let dgo: (Option<i64>,) =
        sqlx::query_as("SELECT device_group_out FROM forward_rules WHERE id = ?")
            .bind(rule_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(dgo.0.is_none(), "device_group_out must be cleared");
}

/// A paused rule cannot be manually resumed once the owner's active-rule
/// allowance is already full. This is the same quota invariant as creation:
/// otherwise a plan downgrade could be bypassed one on/off switch at a time.
#[tokio::test]
async fn rule_resume_respects_max_rules() {
    let db = repo().await;
    seed_group(&db, 1).await;
    sqlx::query("UPDATE users SET max_rules = 1 WHERE id = 1")
        .execute(&db.pool)
        .await
        .unwrap();
    for (id, port, paused) in [(100, 20_000, 0), (101, 20_001, 1)] {
        sqlx::query(
            "INSERT INTO forward_rules \
             (id, name, uid, listen_port, device_group_in, target_addr, target_port, paused) \
             VALUES (?, ?, 1, ?, 1, '127.0.0.1', 80, ?)",
        )
        .bind(id)
        .bind(format!("rule-{id}"))
        .bind(port)
        .bind(paused)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let result = db
        .update_rule_fields(
            101,
            &ResourceScope::All,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(false),
        )
        .await;
    assert!(
        matches!(result, Err(DbError::QuotaExceeded)),
        "a full plan must reject manual resume, got {result:?}"
    );
    let paused: bool = sqlx::query_scalar("SELECT paused FROM forward_rules WHERE id = 101")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(paused, "quota-rejected resume must not modify the rule");
}

/// A resume whose UPDATE fails must leave no open transaction behind.
///
/// The resume path runs BEGIN IMMEDIATE on a pooled connection, which holds
/// SQLite's write lock. sqlx only auto-rollbacks a `Transaction`, not a
/// hand-rolled BEGIN on a PoolConnection, so an early return without ROLLBACK
/// would hand the connection back to the pool still inside a write transaction
/// and wedge every later write in the process. The reachable trigger is a
/// resume that also moves listen_port onto a port that is already taken.
#[tokio::test]
async fn rule_resume_rolls_back_when_the_update_fails() {
    let db = repo().await;
    seed_group(&db, 1).await;
    // max_rules stays unlimited so the quota check passes and we reach the
    // UPDATE — this test is about the failure path, not the quota.
    sqlx::query("UPDATE users SET max_rules = 0 WHERE id = 1")
        .execute(&db.pool)
        .await
        .unwrap();
    for (id, port, paused) in [(100, 20_000, 0), (101, 20_001, 1)] {
        sqlx::query(
            "INSERT INTO forward_rules \
             (id, name, uid, listen_port, device_group_in, target_addr, target_port, paused) \
             VALUES (?, ?, 1, ?, 1, '127.0.0.1', 80, ?)",
        )
        .bind(id)
        .bind(format!("rule-{id}"))
        .bind(port)
        .bind(paused)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    // Resume rule 101 AND move it onto rule 100's port: the partial unique
    // index rejects the UPDATE from inside the open transaction.
    let result = db
        .update_rule_fields(
            101,
            &ResourceScope::All,
            None,         // name
            Some(20_000), // listen_port — collides with rule 100
            None,         // protocol
            None,         // public_transport
            None,         // node_transport
            None,         // entry_transport
            None,         // route_mode
            None,         // ws_path
            None,         // device_group_in
            None,         // device_group_out
            None,         // forward_mode
            None,         // target_addr
            None,         // target_port
            Some(false),  // paused → resume
        )
        .await;
    assert!(
        result.is_err(),
        "moving a rule onto a taken port must fail, got {result:?}"
    );

    // Probe the connection's transaction state directly. A plain write would
    // prove nothing here: this harness runs max_connections(1), so a leaked
    // transaction is still on the only connection and the write would silently
    // join it and succeed. A second BEGIN IMMEDIATE, by contrast, fails with
    // "cannot start a transaction within a transaction" exactly when the
    // previous one was never closed — which in production is the state that
    // holds the write lock against every other pooled connection.
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&db.pool)
        .await
        .expect("a failed resume must not leave its transaction open");
    sqlx::query("ROLLBACK").execute(&db.pool).await.unwrap();

    let paused: bool = sqlx::query_scalar("SELECT paused FROM forward_rules WHERE id = 101")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(paused, "the rejected resume must not have been applied");
}

#[tokio::test]
async fn rule_list_active_for_config_filters_banned_paused_overquota() {
    let db = repo().await;
    // Seed a second user (non-admin) with a group + rule.
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES ('r-active', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();

    // Initially the rule appears in the active set for group 50.
    assert_eq!(db.list_active_for_config(50).await.unwrap().len(), 1);

    // Pause it → filtered out.
    sqlx::query("UPDATE forward_rules SET paused = 1 WHERE device_group_in = 50")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.list_active_for_config(50).await.unwrap().len(),
        0,
        "paused rule must be filtered"
    );
    sqlx::query("UPDATE forward_rules SET paused = 0 WHERE device_group_in = 50")
        .execute(&db.pool)
        .await
        .unwrap();

    // Ban alice → filtered out.
    sqlx::query("UPDATE users SET banned = 1 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.list_active_for_config(50).await.unwrap().len(),
        0,
        "banned user's rule must be filtered"
    );
    sqlx::query("UPDATE users SET banned = 0 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();

    // Over-quota → filtered (traffic_limit=100, traffic_used=100).
    sqlx::query("UPDATE users SET traffic_limit = 100, traffic_used = 100 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.list_active_for_config(50).await.unwrap().len(),
        0,
        "over-quota user's rule must be filtered"
    );

    // traffic_limit = 0 means unlimited — must reappear even with high usage.
    sqlx::query("UPDATE users SET traffic_limit = 0 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.list_active_for_config(50).await.unwrap().len(),
        1,
        "unlimited-quota rule must reappear"
    );
}

// ── GroupRepository ──

#[tokio::test]
async fn group_insert_then_find_by_token_round_trip() {
    let db = repo().await;
    db.insert_group(
        "gin",
        "in",
        "tok-abc",
        1,
        "1.2.3.4",
        "20000-30000",
        1.0,
        false,
    )
    .await
    .unwrap();
    let g = db.find_by_token("tok-abc").await.unwrap().unwrap();
    assert_eq!(g.name, "gin");
    assert_eq!(g.group_type, "in");
    assert_eq!(g.connect_host, "1.2.3.4");

    // find_by_token_after_insert returns the same row.
    let g2 = db
        .find_by_token_after_insert("tok-abc")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(g2.id, g.id);

    // Unknown token → None.
    assert!(db.find_by_token("nope").await.unwrap().is_none());

    // find_name_by_id returns the name.
    assert_eq!(
        db.find_name_by_id(g.id, &ResourceScope::All)
            .await
            .unwrap()
            .as_deref(),
        Some("gin")
    );
}

#[tokio::test]
async fn group_update_token_returns_rows_affected() {
    let db = repo().await;
    db.insert_group("gin", "in", "tok-1", 1, "", "", 1.0, false)
        .await
        .unwrap();
    let g = db.find_by_token("tok-1").await.unwrap().unwrap();

    // Existing id → 1 row affected, and the new token now resolves.
    assert_eq!(
        db.update_group_token(g.id, &ResourceScope::All, "tok-2")
            .await
            .unwrap(),
        1
    );
    assert!(db.find_by_token("tok-1").await.unwrap().is_none());
    assert!(db.find_by_token("tok-2").await.unwrap().is_some());

    // Unknown id → 0 rows.
    assert_eq!(
        db.update_group_token(999_999, &ResourceScope::All, "tok-3")
            .await
            .unwrap(),
        0
    );
}

// ── TrafficRepository ──

#[tokio::test]
async fn traffic_batch_applies_to_rule_and_user() {
    let db = repo().await;
    // Seed alice + group 50 + rule 100 owned by alice on group 50.
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();

    let results = db
        .apply_traffic_batch(
            50,
            &[relay_shared::protocol::TrafficEntry {
                rule_id: 100,
                upload: 1000,
                download: 2000,
            }],
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);

    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 3000);
    assert_eq!(user_t.0, 3000);
}

#[tokio::test]
async fn traffic_batch_other_group_rule_yields_othergrouprule_and_rolls_back() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    // group 50 (alice's), group 60 (also alice's — same user, different
    // group, so the rule legitimately exists but is owned by group 60).
    for gid in [50, 60] {
        sqlx::query(
            "INSERT INTO device_groups (id, name, group_type, token, uid) \
             VALUES (?, 'g', 'in', ?, ?)",
        )
        .bind(gid)
        .bind(format!("tok-{gid}"))
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    // rule 100 on group 50 (legitimate for token tok-50).
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // rule 200 on group 60 — NOT owned by group 50.
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (200, 'r200', ?, 20001, 60, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();

    // Batch contains BOTH rule 100 (legitimate) and rule 200 (foreign).
    // The contract: a foreign rule → Unavailable, entire batch rolled back.
    let results = db
        .apply_traffic_batch(
            50,
            &[
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: 500,
                    download: 0,
                },
                relay_shared::protocol::TrafficEntry {
                    rule_id: 200,
                    upload: 0,
                    download: 999,
                },
            ],
        )
        .await
        .unwrap();
    // v0.4.9: a foreign rule yields Unavailable (formerly OtherGroupRule).
    assert_eq!(results.len(), 1);
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Unavailable
    ));

    // Rollback: even rule 100's update must NOT have landed.
    let rule100_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule100_t.0, 0, "legitimate entry must be rolled back too");
    assert_eq!(user_t.0, 0);
}

/// v0.4.9: a rule_id that does NOT exist must produce the SAME result as a
/// foreign rule (Unavailable) — NOT be silently skipped. This closes the
/// rule-id existence oracle: a node can no longer tell, from the response,
/// whether an id is missing vs owned by another group. The whole batch is
/// rolled back; the legitimate rule's traffic does NOT land.
#[tokio::test]
async fn traffic_batch_unknown_rule_is_unavailable_not_skipped() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();

    // Batch with rule 99999 (does not exist) + rule 100 (legitimate).
    // Pre-v0.4.9 the unknown one was skipped and rule 100 still applied.
    // Now the unknown id is treated identically to a foreign id → whole
    // batch rejected (Unavailable), rule 100 NOT applied.
    let results = db
        .apply_traffic_batch(
            50,
            &[
                relay_shared::protocol::TrafficEntry {
                    rule_id: 99999,
                    upload: 1,
                    download: 2,
                },
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: 10,
                    download: 20,
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Unavailable
    ));
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 0, "batch rolled back → rule 100 must not apply");
}

/// v0.4.9 overflow: a single entry whose upload+download exceeds i64::MAX
/// → Overflow, whole batch rolled back.
#[tokio::test]
async fn traffic_batch_single_entry_overflow_rejects_and_rolls_back() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // upload + download just over i64::MAX.
    let half = (i64::MAX as u64) / 2 + 1;
    let results = db
        .apply_traffic_batch(
            50,
            &[relay_shared::protocol::TrafficEntry {
                rule_id: 100,
                upload: half,
                download: half,
            }],
        )
        .await
        .unwrap();
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Overflow
    ));
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 0, "overflow → no write");
}

/// v0.4.9 overflow: duplicate rule_ids in one batch, each legal alone but
/// overflowing when summed → Overflow, rolled back.
#[tokio::test]
async fn traffic_batch_duplicate_rule_ids_cumulative_overflow() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // Two entries for the SAME rule 100, each upload near i64::MAX/2.
    // Individually legal; their aggregated delta overflows.
    let half = (i64::MAX as u64) / 2 + 1;
    let results = db
        .apply_traffic_batch(
            50,
            &[
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: half,
                    download: 0,
                },
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: half,
                    download: 0,
                },
            ],
        )
        .await
        .unwrap();
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Overflow
    ));
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 0);
}

/// v0.4.9 overflow: a user owns two rules; each delta is legal, but their
/// cumulative effect on the USER's total overflows → Overflow, rolled back
/// (neither rule lands).
#[tokio::test]
async fn traffic_batch_user_cumulative_overflow_across_rules() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // Two rules under the same user/group (distinct listen_ports — the
    // schema enforces listen_port uniqueness).
    for (rid, port) in [(100, 20000), (101, 20001)] {
        sqlx::query(
            "INSERT INTO forward_rules \
             (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
             VALUES (?, 'r', ?, ?, 50, '127.0.0.1', 80)",
        )
        .bind(rid)
        .bind(alice)
        .bind(port)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    // Pre-set the user's traffic near the ceiling so two legal deltas tip
    // the USER total over i64::MAX (the per-rule totals would be fine).
    sqlx::query("UPDATE users SET traffic_used = ? WHERE id = ?")
        .bind(i64::MAX - 100)
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    let results = db
        .apply_traffic_batch(
            50,
            &[
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: 60,
                    download: 0,
                },
                relay_shared::protocol::TrafficEntry {
                    rule_id: 101,
                    upload: 60,
                    download: 0,
                },
            ],
        )
        .await
        .unwrap();
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Overflow
    ));
    // Neither rule nor the user changed.
    let r100: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let r101: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 101")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(r100.0, 0);
    assert_eq!(r101.0, 0);
    assert_eq!(user_t.0, i64::MAX - 100, "user total unchanged");
}

/// v0.4.9: boundary — a delta that lands the rule's total EXACTLY on
/// i64::MAX is accepted (overflow is strictly > MAX).
#[tokio::test]
async fn traffic_batch_exactly_i64_max_is_accepted() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // Pre-set rule + user to MAX-50, then add exactly 50 → lands on MAX.
    sqlx::query("UPDATE forward_rules SET traffic_used = ? WHERE id = 100")
        .bind(i64::MAX - 50)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET traffic_used = ? WHERE id = ?")
        .bind(i64::MAX - 50)
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    let results = db
        .apply_traffic_batch(
            50,
            &[relay_shared::protocol::TrafficEntry {
                rule_id: 100,
                upload: 50,
                download: 0,
            }],
        )
        .await
        .unwrap();
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Ok
    ));
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, i64::MAX);
}

/// v0.4.9: duplicate rule_ids in an otherwise-legal batch are AGGREGATED
/// (summed) and applied as ONE update — no double SQL, correct total.
#[tokio::test]
async fn traffic_batch_duplicate_rule_ids_are_aggregated() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // Three entries for rule 100 → aggregated to upload 6, download 60.
    let results = db
        .apply_traffic_batch(
            50,
            &[
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: 1,
                    download: 10,
                },
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: 2,
                    download: 20,
                },
                relay_shared::protocol::TrafficEntry {
                    rule_id: 100,
                    upload: 3,
                    download: 30,
                },
            ],
        )
        .await
        .unwrap();
    assert!(matches!(
        results[0],
        crate::db::repo::TrafficEntryResult::Ok
    ));
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 66, "aggregated delta = 6+60");
    assert_eq!(user_t.0, 66);
}

// ── KvsRepository ──

#[tokio::test]
async fn kvs_set_get_delete_round_trip() {
    let db = repo().await;
    // Absent key → None.
    assert!(db.get("missing").await.unwrap().is_none());

    // Set then get.
    db.set("k", "v1").await.unwrap();
    assert_eq!(db.get("k").await.unwrap().as_deref(), Some("v1"));

    // Set again (INSERT OR REPLACE upsert).
    db.set("k", "v2").await.unwrap();
    assert_eq!(db.get("k").await.unwrap().as_deref(), Some("v2"));

    // Delete returns rows affected.
    assert_eq!(db.delete("k").await.unwrap(), 1);
    assert!(db.get("k").await.unwrap().is_none());

    // Delete of absent key returns 0.
    assert_eq!(db.delete("k").await.unwrap(), 0);
}

#[tokio::test]
async fn kvs_scan_prefix_returns_only_matching_keys() {
    let db = repo().await;
    db.set("node_status:1:a", "{}").await.unwrap();
    db.set("node_status:1:b", "{}").await.unwrap();
    db.set("node_status:2:c", "{}").await.unwrap();
    db.set("other_feature:1", "{}").await.unwrap();

    // scan_prefix matches the LIKE 'node_status:%' pattern.
    let rows = db.scan_prefix("node_status:").await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|(k, _)| k.starts_with("node_status:")));

    // A more specific prefix narrows further.
    let rows = db.scan_prefix("node_status:1:").await.unwrap();
    assert_eq!(rows.len(), 2);
}

// ── v0.4.10 fix PR: ProfileScope + ownership-invariant tests ──

/// find_profile_by_id with BuiltinOnly must NOT return a custom profile.
#[tokio::test]
async fn find_profile_by_id_builtin_only_excludes_custom() {
    let db = repo().await;
    // Insert a custom (non-builtin) ws profile owned by admin (uid=1).
    // v0.4.11 PR1: custom profiles must be ws/tls_simple to be "available".
    sqlx::query(
        "INSERT INTO tunnel_profiles (name, transport, tls_mode, ws_path, host_header, sni, is_builtin, uid) \
         VALUES ('custom-x', 'ws', 'none', '/x', '', '', 0, 1)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let custom_id: i64 =
        sqlx::query_scalar("SELECT id FROM tunnel_profiles WHERE name = 'custom-x'")
            .fetch_one(&db.pool)
            .await
            .unwrap();

    // AvailableTemplates → Some (custom ws/tls_simple visible).
    let r = TunnelProfileRepository::find_profile_by_id(
        &db,
        custom_id,
        &ProfileScope::AvailableTemplates,
    )
    .await
    .unwrap();
    assert!(
        r.is_some(),
        "AvailableTemplates must return custom ws/tls_simple profile"
    );

    // All → Some.
    let r = TunnelProfileRepository::find_profile_by_id(&db, custom_id, &ProfileScope::All)
        .await
        .unwrap();
    assert!(r.is_some(), "All must return custom profile");
}

/// v0.4.11 PR3: Migration 24 NO LONGER pauses cross-owner rules.
/// Shared inbound groups are now a valid use case (admin creates an inbound
/// group, regular users attach rules to it). We verify the migration does
/// NOT pause such rules.
#[tokio::test]
async fn migration_does_not_pause_cross_owner_shared_inbound_rules() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query(SCHEMA_SQL).execute(&pool).await.unwrap();
    // user 2 (regular), group 20 owned by admin (user 1), rule owned by
    // user 2 pointing at group 20 → shared inbound scenario, MUST NOT pause.
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (2, 'u2', 'x', 0)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (20, 'g', 'in', 't', 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO forward_rules (name, uid, listen_port, device_group_in, target_addr, target_port) \
                 VALUES ('r', 2, 15000, 20, '127.0.0.1', 80)")
        .execute(&pool).await.unwrap();

    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&pool)
        .await
        .unwrap();
    crate::db::schema::run_migrations(&pool).await.unwrap();
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .unwrap();

    let paused: (i64,) = sqlx::query_as("SELECT paused FROM forward_rules WHERE name = 'r'")
        .fetch_one(&pool)
        .await
        .unwrap();
    // v0.4.11 PR3: cross-owner shared inbound rules are ALLOWED
    assert_eq!(
        paused.0, 0,
        "cross-owner shared inbound rule must NOT be paused"
    );
}

/// Migration 24 pauses a regular user's rule bound to a non-builtin profile.
#[tokio::test]
async fn migration_pauses_non_admin_owner_custom_profile_rule() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query(SCHEMA_SQL).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (2, 'u2', 'x', 0)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (20, 'g', 'in', 't', 2)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO tunnel_profiles (name, transport, tls_mode, ws_path, host_header, sni, is_builtin, uid) \
                 VALUES ('cust', 'direct', 'none', '/x', '', '', 0, 1)")
        .execute(&pool).await.unwrap();
    let pid: i64 = sqlx::query_scalar("SELECT id FROM tunnel_profiles WHERE name = 'cust'")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO forward_rules (name, uid, listen_port, device_group_in, target_addr, target_port, tunnel_profile_id) \
                 VALUES ('r', 2, 15001, 20, '127.0.0.1', 80, ?)")
        .bind(pid)
        .execute(&pool).await.unwrap();

    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&pool)
        .await
        .unwrap();
    crate::db::schema::run_migrations(&pool).await.unwrap();
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .unwrap();

    let paused: (i64,) = sqlx::query_as("SELECT paused FROM forward_rules WHERE name = 'r'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        paused.0, 1,
        "non-admin rule with custom profile must be paused"
    );
}

/// Migration 24 must NOT pause a legitimate rule (owner-consistent groups,
/// builtin-or-no profile). This is the false-positive guard.
#[tokio::test]
async fn migration_does_not_pause_valid_rules() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query(SCHEMA_SQL).execute(&pool).await.unwrap();
    // Regular user 2, owns group 20, rule owned by 2 pointing at 20 → consistent.
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (2, 'u2', 'x', 0)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (20, 'g', 'in', 't', 2)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO forward_rules (name, uid, listen_port, device_group_in, target_addr, target_port) \
                 VALUES ('r', 2, 15002, 20, '127.0.0.1', 80)")
        .execute(&pool).await.unwrap();

    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&pool)
        .await
        .unwrap();
    crate::db::schema::run_migrations(&pool).await.unwrap();
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .unwrap();

    let paused: (i64,) = sqlx::query_as("SELECT paused FROM forward_rules WHERE name = 'r'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(paused.0, 0, "valid rule must NOT be paused");
}

/// v0.4.11 PR3: list_active_for_config INCLUDES cross-owner rules (shared inbound).
#[tokio::test]
async fn list_active_for_config_excludes_cross_owner_rule() {
    let db = repo().await;
    // user 2 owns the rule; group 20 is owned by user 1 (admin, seeded).
    // v0.4.11 PR3: this cross-owner rule IS returned by list_active_for_config
    // (shared inbound group scenario). The invariant is now enforced at
    // create_rule time via Migration 24, not filtered here.
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (2, 'u2', 'x', 0)")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (20, 'g', 'in', 't', 1)")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO forward_rules (name, uid, listen_port, device_group_in, target_addr, target_port) \
                 VALUES ('r', 2, 15003, 20, '127.0.0.1', 80)")
        .execute(&db.pool).await.unwrap();

    let rules = db.list_active_for_config(20).await.unwrap();
    // v0.4.11 PR3: cross-owner rule is now included (shared inbound).
    assert_eq!(
        rules.len(),
        1,
        "shared inbound rule must be returned for config"
    );
}

// ── User defaults ──

/// A freshly-created user has the fixed default quota and NO usable device
/// groups; an admin must grant access explicitly.
#[tokio::test]
async fn new_user_has_no_device_groups_by_default() {
    let db = repo().await;
    db.insert_user("carol", "hash").await.unwrap();
    let carol = db
        .find_by_username("carol")
        .await
        .unwrap()
        .expect("carol registered");
    assert!(!carol.admin);
    assert!(
        !carol.all_device_groups,
        "all_device_groups must default to false — a new user may not use any group"
    );

    // No explicit authorization rows either.
    assert!(
        db.list_user_device_groups(carol.id)
            .await
            .unwrap()
            .is_empty(),
        "user_device_groups must be empty for a new user"
    );
    assert!(
        db.authorized_device_group_ids(carol.id)
            .await
            .unwrap()
            .is_empty(),
        "authorized_device_group_ids must be empty for a new user"
    );
    assert!(
        db.is_user_restricted(carol.id).await.unwrap(),
        "a non-admin without all_device_groups is restricted (cannot forward)"
    );
}

// ── v0.4.10 PR4: token_version + must_change_password ──

/// find_auth_state_by_id returns (banned, token_version, must_change) in one
/// query; None for a missing user.
#[tokio::test]
async fn find_auth_state_returns_all_three_or_none() {
    let db = repo().await;
    sqlx::query(
        "INSERT INTO users (id, username, password, admin, banned, token_version, must_change_password) \
         VALUES (2, 'u2', 'x', 0, 1, 7, 1)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let s = db.find_auth_state_by_id(2).await.unwrap().unwrap();
    assert_eq!(s, (true, 7, true, false));
    assert!(db.find_auth_state_by_id(999).await.unwrap().is_none());
}

/// change_own_password bumps token_version and clears must_change_password.
#[tokio::test]
async fn change_own_password_bumps_version_and_clears_must_change() {
    let db = repo().await;
    sqlx::query(
        "INSERT INTO users (id, username, password, admin, token_version, must_change_password) \
         VALUES (2, 'u2', 'old', 0, 3, 1)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let n = db.change_own_password(2, "newhash").await.unwrap();
    assert_eq!(n, 1);
    let s = db.find_auth_state_by_id(2).await.unwrap().unwrap();
    assert_eq!(s.1, 4, "token_version must increment");
    assert!(!s.2, "must_change_password must be cleared");
    let pw = db.find_password_by_id(2).await.unwrap().unwrap();
    assert_eq!(pw, "newhash");
}

/// admin_reset_password bumps token_version and sets must_change_password
/// to the requested value.
#[tokio::test]
async fn admin_reset_password_bumps_version_and_sets_must_change() {
    let db = repo().await;
    sqlx::query(
        "INSERT INTO users (id, username, password, admin, token_version, must_change_password) \
         VALUES (2, 'u2', 'old', 0, 0, 0)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let n = db.admin_reset_password(2, "temphash", true).await.unwrap();
    assert_eq!(n, 1);
    let s = db.find_auth_state_by_id(2).await.unwrap().unwrap();
    assert_eq!(s.1, 1, "token_version must increment");
    assert!(s.2, "must_change_password must be set true");
}

/// Banning a user (update_user_fields banned=true) bumps token_version so
/// the ban revokes their existing JWTs.
#[tokio::test]
async fn ban_bumps_token_version() {
    let db = repo().await;
    sqlx::query(
        "INSERT INTO users (id, username, password, admin, banned, token_version) \
         VALUES (2, 'u2', 'x', 0, 0, 5)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    db.update_user_fields(2, None, None, Some(true), None)
        .await
        .unwrap();
    let s = db.find_auth_state_by_id(2).await.unwrap().unwrap();
    assert!(s.0, "user must be banned");
    assert_eq!(s.1, 6, "ban must bump token_version");
}

/// Unbanning (banned=false) does NOT bump token_version (only banning does).
#[tokio::test]
async fn unban_does_not_bump_token_version() {
    let db = repo().await;
    sqlx::query(
        "INSERT INTO users (id, username, password, admin, banned, token_version) \
         VALUES (2, 'u2', 'x', 0, 1, 5)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    db.update_user_fields(2, None, None, Some(false), None)
        .await
        .unwrap();
    let s = db.find_auth_state_by_id(2).await.unwrap().unwrap();
    assert!(!s.0, "user must be unbanned");
    assert_eq!(s.1, 5, "unban must NOT bump token_version");
}

/// Migration 26 is idempotent on a baseline-schema DB (columns already
/// present from SCHEMA_SQL).
#[tokio::test]
async fn migration_adds_password_columns() {
    let db = repo().await;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&db.pool)
        .await
        .unwrap();
    crate::db::schema::run_migrations(&db.pool)
        .await
        .expect("migrations idempotent");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&db.pool)
        .await
        .unwrap();
    // Both columns must be queryable.
    let row: (i64, bool) =
        sqlx::query_as("SELECT token_version, must_change_password FROM users WHERE id = 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(row.0, 0, "default token_version is 0");
    assert!(!row.1, "default must_change_password is false");
}

// ── v0.4.18 PR8: Owner-scope authorization tests ──
//
// These pin the contract that ResourceScope::Owner filters by uid.
// The tested methods (delete_rule, find_rule_by_id, update_group_fields,
// delete_group) all accept a scope parameter and must reject operations
// on resources owned by a different user under Owner scope.

/// Owner scope: delete_rule succeeds for own rule, fails for another user's rule.
#[tokio::test]
async fn delete_rule_owner_scope_rejects_wrong_owner() {
    let db = repo().await;
    // User 2 owns the rule, user 3 does not.
    seed_user(&db, 2, false).await;
    seed_user(&db, 3, false).await;
    seed_group_typed(&db, 10, 2, "in").await;
    db.insert_quota_guarded(
        "r1",
        2,
        20000,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        10,
        None,
        "direct",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    let rule_id = db
        .find_rule_by_id(1, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap()
        .id;

    // Owner can delete their own rule.
    let n = db
        .delete_rule(rule_id, &ResourceScope::Owner(2))
        .await
        .unwrap();
    assert_eq!(n, 1, "owner 2 must be able to delete their rule");

    // Recreate the rule for the negative case.
    seed_group_typed(&db, 11, 2, "in").await;
    db.insert_quota_guarded(
        "r2",
        2,
        20001,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        11,
        None,
        "direct",
        "127.0.0.1",
        81,
    )
    .await
    .unwrap();
    let rule_id2 = db
        .find_rule_by_id(2, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap()
        .id;

    // User 3 must NOT be able to delete user 2's rule.
    let n = db
        .delete_rule(rule_id2, &ResourceScope::Owner(3))
        .await
        .unwrap();
    assert_eq!(n, 0, "user 3 must NOT delete user 2's rule");

    // Rule must still exist (DELETE was rejected).
    let still_there = db
        .find_rule_by_id(rule_id2, &ResourceScope::All)
        .await
        .unwrap();
    assert!(still_there.is_some(), "rule must survive rejected DELETE");
}

/// Owner scope: find_rule_by_id returns None for another user's rule.
#[tokio::test]
async fn find_rule_by_id_owner_scope_filters_other_owner() {
    let db = repo().await;
    seed_user(&db, 2, false).await;
    seed_user(&db, 3, false).await;
    seed_group_typed(&db, 10, 2, "in").await;
    db.insert_quota_guarded(
        "r1",
        2,
        20000,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        10,
        None,
        "direct",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    let rule_id = db
        .find_rule_by_id(1, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap()
        .id;

    // Owner sees their rule.
    let own = db
        .find_rule_by_id(rule_id, &ResourceScope::Owner(2))
        .await
        .unwrap();
    assert!(own.is_some(), "owner 2 must see own rule");

    // Another user gets None (indistinguishable from "doesn't exist").
    let other = db
        .find_rule_by_id(rule_id, &ResourceScope::Owner(3))
        .await
        .unwrap();
    assert!(other.is_none(), "user 3 must NOT see user 2's rule");
}

/// Owner scope: update_group_fields succeeds for own group, fails for another user's group.
#[tokio::test]
async fn update_group_fields_owner_scope_rejects_wrong_owner() {
    let db = repo().await;
    seed_user(&db, 2, false).await;
    seed_user(&db, 3, false).await;
    seed_group_typed(&db, 10, 2, "in").await;

    // Owner can rename their group.
    let n = db
        .update_group_fields(
            10,
            &ResourceScope::Owner(2),
            Some("renamed"),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(n, 1, "owner 2 must be able to rename their group");

    // User 3 must NOT be able to rename user 2's group.
    let n = db
        .update_group_fields(
            10,
            &ResourceScope::Owner(3),
            Some("stolen"),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(n, 0, "user 3 must NOT rename user 2's group");

    // Verify name unchanged after rejected update.
    let name = db
        .find_name_by_id(10, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(name, "renamed", "name must survive rejected update");
}

/// Owner scope: delete_group succeeds for own group, fails for another user's group.
#[tokio::test]
async fn delete_group_owner_scope_rejects_wrong_owner() {
    let db = repo().await;
    seed_user(&db, 2, false).await;
    seed_user(&db, 3, false).await;
    seed_group_typed(&db, 10, 2, "in").await;

    // User 3 must NOT be able to delete user 2's group.
    let n = db.delete_group(10, &ResourceScope::Owner(3)).await.unwrap();
    assert_eq!(n, 0, "user 3 must NOT delete user 2's group");

    // Group must still exist.
    let name = db.find_name_by_id(10, &ResourceScope::All).await.unwrap();
    assert!(name.is_some(), "group must survive rejected DELETE");

    // Owner CAN delete.
    let n = db.delete_group(10, &ResourceScope::Owner(2)).await.unwrap();
    assert_eq!(n, 1, "owner 2 must be able to delete their group");
}

// ── v0.4.18 PR8: SQLite parity gap fill — tests ported from pg_repo ──

/// Cascade deletes rules, groups, profiles, and the user in one tx.
/// Regression for v0.4.4: the cascade must delete custom tunnel_profiles.
#[tokio::test]
async fn delete_user_cascade_removes_rules_groups_profiles_and_user() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let uid = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (1, 'gin', 'in', 'tok-1', ?)")
        .bind(uid).execute(&db.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES ('r1', ?, 20000, 1, '127.0.0.1', 80)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tunnel_profiles (name, transport, uid) VALUES ('alice-custom', 'ws', ?)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();

    let affected = db.delete_user_cascade(uid).await.unwrap();
    assert_eq!(affected, 1, "the user row must be deleted");

    for (table, col) in [
        ("forward_rules", "uid"),
        ("device_groups", "uid"),
        ("tunnel_profiles", "uid"),
    ] {
        let n: (i64,) =
            sqlx::query_as(&format!("SELECT COUNT(*) FROM {} WHERE {} = ?", table, col))
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(n.0, 0, "{} rows for user must be deleted", table);
    }
    assert!(!db.exists_by_id(uid).await.unwrap(), "user must be gone");
}

/// Switching a rule to "direct" clears device_group_out.
/// Regression: SQLite tolerated duplicate column assignments; the fix ensures
/// device_group_out is always set exactly once.
#[tokio::test]
async fn rule_update_switch_to_direct_clears_device_group_out() {
    let db = repo().await;
    seed_group(&db, 1).await;
    seed_group_typed(&db, 2, 1, "out").await;
    db.insert_quota_guarded(
        "r1",
        1,
        20000,
        "tcp",
        "raw",
        "raw",
        "group",
        "raw",
        None,
        1,
        Some(2),
        "group",
        "127.0.0.1",
        80,
    )
    .await
    .unwrap();
    let rule_id = db
        .list_rules(&ResourceScope::All)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .id;

    // Switch to direct: forward_mode="direct" + device_group_out=Some(None).
    let affected = db
        .update_rule_fields(
            rule_id,
            &ResourceScope::All,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(None),
            Some("direct"),
            None,
            None,
            None,
        )
        .await
        .expect("update must succeed");
    assert_eq!(affected, 1);

    let dgo: (Option<i64>,) =
        sqlx::query_as("SELECT device_group_out FROM forward_rules WHERE id = ?")
            .bind(rule_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(dgo.0.is_none(), "device_group_out must be cleared to NULL");
}

/// v0.4.12: PG revision 7 migration SQL — cross-owner rules must be paused.
/// Group owned by user 3, rule owned by user 2 → mismatch → paused.
#[tokio::test]
async fn migration_pauses_cross_owner_rules() {
    let db = repo().await;
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (2, 'u2', 'x', 0)")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users (id, username, password, admin) VALUES (3, 'u3', 'x', 0)")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (20, 'g', 'in', 't', 3)")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO forward_rules (name, uid, listen_port, device_group_in, target_addr, target_port) \
                 VALUES ('r', 2, 15000, 20, '127.0.0.1', 80)")
        .execute(&db.pool).await.unwrap();
    // The exact UPDATE from PG revision 7 (cross-owner mismatch arm).
    sqlx::query(
        "UPDATE forward_rules SET paused = 1 \
         WHERE paused = 0 \
         AND EXISTS (SELECT 1 FROM device_groups dg \
                     WHERE dg.id = forward_rules.device_group_in \
                       AND dg.uid <> forward_rules.uid)",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let paused: (i64,) = sqlx::query_as("SELECT paused FROM forward_rules WHERE name = 'r'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        paused.0, 1,
        "cross-owner rule must be paused by migration SQL"
    );
}

/// v0.4.12 PR1 (SQLite parity): combined shared_groups test — admin inbound
/// is visible, out/monitor excluded, other regular users' groups excluded,
/// admin caller gets empty list.
#[tokio::test]
async fn shared_groups_admin_inbound_only() {
    let db = repo().await;
    seed_user(&db, 2, false).await; // alice (regular)
    seed_user(&db, 3, false).await; // bob (regular)
    seed_group_typed(&db, 10, 1, "in").await;
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (11, 'g11', 'out', 'tok11', 1)")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (12, 'g12', 'monitor', 'tok12', 1)")
        .execute(&db.pool).await.unwrap();
    seed_group_typed(&db, 20, 3, "in").await; // bob's inbound

    // alice (regular) sees ONLY admin inbound group 10.
    let shared = db.list_shared_groups(2, false).await.unwrap();
    assert_eq!(shared.len(), 1, "only admin 'in' group is shared");
    assert_eq!(shared[0].id, 10);

    // admin caller gets empty list.
    let admin_shared = db.list_shared_groups(1, true).await.unwrap();
    assert!(admin_shared.is_empty(), "admin gets no shared groups");
}

/// overflow entry without rollback check — minimal parity with PG's version.
#[tokio::test]
async fn traffic_batch_single_entry_overflow() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query("INSERT INTO device_groups (id, name, group_type, token, uid) VALUES (50, 'gin', 'in', 'tok-50', ?)")
        .bind(alice).execute(&db.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    let half = (i64::MAX as u64) / 2 + 1;
    let results = db
        .apply_traffic_batch(
            50,
            &[TrafficEntry {
                rule_id: 100,
                upload: half,
                download: half,
            }],
        )
        .await
        .unwrap();
    assert!(matches!(results[0], TrafficEntryResult::Overflow));
}

// ── v1.0.8: device-group billing rate ──
// rate multiplies the bytes CHARGED to the user; the rule's own counter keeps
// REAL bytes (upload+download). Default 1.0 = bill what you use.

/// Helper: seed alice + group `gid` with `rate` + rule `rid` on group `gid`
/// owned by alice, with both rule and user counters starting at 0.
async fn seed_group_with_rate(db: &crate::db::sqlite_repo::SqliteRepository, gid: i64, rate: f64) {
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid, rate) \
         VALUES (?, 'gin', 'in', ?, ?, ?)",
    )
    .bind(gid)
    .bind(format!("tok-{gid}"))
    .bind(alice)
    .bind(rate)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (100, 'r100', ?, 20000, ?, '127.0.0.1', 80)",
    )
    .bind(alice)
    .bind(gid)
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn traffic_batch_rate_2_charges_user_double_rule_stays_real() {
    let db = repo().await;
    seed_group_with_rate(&db, 50, 2.0).await;
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;

    // 1000 up + 2000 down = 3000 real bytes.
    let results = db
        .apply_traffic_batch(
            50,
            &[TrafficEntry {
                rule_id: 100,
                upload: 1000,
                download: 2000,
            }],
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert!(matches!(results[0], TrafficEntryResult::Ok));

    // Rule counter: REAL bytes (unchanged by rate).
    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 3000);
    // User counter: BILLED = round(3000 * 2.0) = 6000.
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(user_t.0, 6000);
}

#[tokio::test]
async fn traffic_batch_rate_1_is_unchanged_billing() {
    // Regression: rate=1.0 must charge exactly the real bytes (the historical
    // behavior). This guards against a future refactor that double-applies rate
    // or skips the multiply when rate is 1.0.
    let db = repo().await;
    seed_group_with_rate(&db, 51, 1.0).await;
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;

    let results = db
        .apply_traffic_batch(
            51,
            &[TrafficEntry {
                rule_id: 100,
                upload: 1000,
                download: 2000,
            }],
        )
        .await
        .unwrap();
    assert!(matches!(results[0], TrafficEntryResult::Ok));

    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 3000);
    assert_eq!(user_t.0, 3000);
}

#[tokio::test]
async fn traffic_batch_rate_1_5_rounds_correctly() {
    // 1000 + 2000 = 3000 real; 3000 * 1.5 = 4500.0 → round → 4500.
    // Also covers the non-integer-input path (rate stored as REAL).
    let db = repo().await;
    seed_group_with_rate(&db, 52, 1.5).await;
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;

    let results = db
        .apply_traffic_batch(
            52,
            &[TrafficEntry {
                rule_id: 100,
                upload: 1000,
                download: 2000,
            }],
        )
        .await
        .unwrap();
    assert!(matches!(results[0], TrafficEntryResult::Ok));

    let rule_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t.0, 3000);
    assert_eq!(user_t.0, 4500);

    // Second batch: 1 up + 1 down = 2 real; 2 * 1.5 = 3.0 → 3 billed.
    // Verifies round() (not truncation) and accumulation across batches.
    db.apply_traffic_batch(
        52,
        &[TrafficEntry {
            rule_id: 100,
            upload: 1,
            download: 1,
        }],
    )
    .await
    .unwrap();
    let rule_t2: (i64,) = sqlx::query_as("SELECT traffic_used FROM forward_rules WHERE id = 100")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let user_t2: (i64,) = sqlx::query_as("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rule_t2.0, 3002); // 3000 + 2 real
    assert_eq!(user_t2.0, 4503); // 4500 + 3 billed
}

// ── v1.0.8: suspension + expiry gating (list_active_for_config) ──

/// Seed alice (non-admin) + group 50 + one active rule owned by alice.
async fn seed_active_rule(db: &SqliteRepository) -> i64 {
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (50, 'gin', 'in', 'tok-50', ?)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES ('r', ?, 20000, 50, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    alice
}

#[tokio::test]
async fn suspended_user_rule_is_filtered_and_resumes_on_unsuspend() {
    let db = repo().await;
    let alice = seed_active_rule(&db).await;
    // Active by default.
    assert_eq!(db.list_active_for_config(50).await.unwrap().len(), 1);

    // Suspend → rule filtered (gate 2 of 4).
    sqlx::query("UPDATE users SET suspended = 1 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.list_active_for_config(50).await.unwrap().len(),
        0,
        "suspended user's rule must be filtered"
    );

    // Unsuspend → rule reappears (auto-recovery, no manual re-publish).
    sqlx::query("UPDATE users SET suspended = 0 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        db.list_active_for_config(50).await.unwrap().len(),
        1,
        "rule must reappear after unsuspend"
    );
}

/// Insert a device group with an explicit id owned by `uid`.
async fn seed_device_group(db: &SqliteRepository, gid: i64, uid: i64) {
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid) \
         VALUES (?, 'g', 'in', ?, ?)",
    )
    .bind(gid)
    .bind(format!("tok-dg-{gid}"))
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
}

// ── v1.0.7: admin directly edits a user's plan association + expiry ──

/// v1.2.0: the auto-restart scheduler's query. It must return ONLY rules that
/// opted in (`auto_restart_minutes > 0`) AND are not paused.
///
/// The paused filter belongs in SQL, not the scheduler: a paused rule has no
/// listener on any node, so restarting it is a guaranteed no-op that still
/// costs a WS round-trip per node, every tick, forever.
#[tokio::test]
async fn rule_list_auto_restart_rules_excludes_off_and_paused() {
    let db = repo().await;
    seed_group(&db, 1).await;
    for (name, port) in [("off", 20001), ("on", 20002), ("paused", 20003)] {
        db.insert_quota_guarded(
            name,
            1,
            port,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "127.0.0.1",
            80,
        )
        .await
        .unwrap();
    }
    let on_id: i64 = sqlx::query_scalar("SELECT id FROM forward_rules WHERE name = 'on'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let paused_id: i64 = sqlx::query_scalar("SELECT id FROM forward_rules WHERE name = 'paused'")
        .fetch_one(&db.pool)
        .await
        .unwrap();

    // "off" keeps the default 0 → never scheduled.
    db.set_rule_connection_controls(on_id, &ResourceScope::All, 0, 10)
        .await
        .unwrap();
    db.set_rule_connection_controls(paused_id, &ResourceScope::All, 0, 10)
        .await
        .unwrap();
    sqlx::query("UPDATE forward_rules SET paused = 1 WHERE id = ?")
        .bind(paused_id)
        .execute(&db.pool)
        .await
        .unwrap();

    let got = db.list_auto_restart_rules().await.unwrap();
    assert_eq!(
        got.len(),
        1,
        "only the enabled, unpaused rule is scheduled; got {got:?}"
    );
    assert_eq!(got[0].0, on_id);
    assert_eq!(got[0].1, 1, "device_group_in is carried for the fan-out");
    assert_eq!(got[0].2, 10, "the interval is carried");
}

// ── v1.2.0: traffic history ──

/// Seed a user + inbound group + rule, mirroring the traffic-batch fixtures.
/// Returns (uid, group_id, rule_id).
async fn seed_history_fixture(
    db: &SqliteRepository,
    username: &str,
    group_id: i64,
    rule_id: i64,
    rate: f64,
) -> i64 {
    db.insert_user(username, "h").await.unwrap();
    let uid = db.find_by_username(username).await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid, rate) \
         VALUES (?, 'gin', 'in', ?, ?, ?)",
    )
    .bind(group_id)
    .bind(format!("tok-{group_id}"))
    .bind(uid)
    .bind(rate)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (?, ?, ?, 20000, ?, '127.0.0.1', 80)",
    )
    .bind(rule_id)
    .bind(format!("r{rule_id}"))
    .bind(uid)
    .bind(group_id)
    .execute(&db.pool)
    .await
    .unwrap();
    uid
}

/// THE agreement invariant: the history's billed_total is the SAME number that
/// was charged against the user's quota — written in the same transaction.
/// With rate 3.0, real 1000+2000 bytes bill 9000; history must say 9000 too.
/// If these ever diverge, the chart calls the billing a liar (or vice versa).
#[tokio::test]
async fn traffic_history_agrees_with_quota_charge() {
    let db = repo().await;
    let uid = seed_history_fixture(&db, "hist_a", 60, 200, 3.0).await;

    let res = db
        .apply_traffic_batch(
            60,
            &[relay_shared::protocol::TrafficEntry {
                rule_id: 200,
                upload: 1000,
                download: 2000,
            }],
        )
        .await
        .unwrap();
    assert!(matches!(res[0], TrafficEntryResult::Ok));

    let user_used: i64 = sqlx::query_scalar("SELECT traffic_used FROM users WHERE id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    // SUM over buckets, not one row: a batch straddling an hour rollover may
    // legitimately produce two rows.
    let (h_up, h_down, h_billed): (i64, i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(real_upload),0), COALESCE(SUM(real_download),0), \
                COALESCE(SUM(billed_total),0) \
         FROM traffic_history WHERE rule_id = 200",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();

    assert_eq!(user_used, 9000, "user is billed real × rate");
    assert_eq!(h_billed, user_used, "history MUST equal the quota charge");
    assert_eq!((h_up, h_down), (1000, 2000), "real bytes stay unrated");
}

/// Reports arrive every ~10s; the second batch in the same hour must FOLD into
/// the existing (rule, hour) row, not add one. If this regresses, the table
/// grows ~8.6k rows per rule per day and the retention sweeper can't save it.
#[tokio::test]
async fn traffic_history_upserts_within_the_hour() {
    let db = repo().await;
    seed_history_fixture(&db, "hist_b", 61, 201, 1.0).await;

    for _ in 0..3 {
        db.apply_traffic_batch(
            61,
            &[relay_shared::protocol::TrafficEntry {
                rule_id: 201,
                upload: 100,
                download: 0,
            }],
        )
        .await
        .unwrap();
    }

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM traffic_history WHERE rule_id = 201")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let total: i64 =
        sqlx::query_scalar("SELECT SUM(real_upload) FROM traffic_history WHERE rule_id = 201")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    // ≤ 2 not == 1: the test could legitimately straddle an hour boundary.
    assert!(
        rows <= 2,
        "3 batches must fold into hour buckets, got {rows} rows"
    );
    assert_eq!(total, 300, "accumulation must not lose bytes");
}

/// Owner scoping + daily aggregation. Alice must never see Bob's buckets, and
/// the daily view must sum a day's hours into one bucket.
#[tokio::test]
async fn traffic_history_query_scopes_and_aggregates() {
    let db = repo().await;
    let alice = seed_history_fixture(&db, "hist_c", 62, 202, 1.0).await;
    let bob = seed_history_fixture(&db, "hist_d", 63, 203, 1.0).await;

    // Hand-written buckets with controlled timestamps (yesterday, two hours).
    for (uid, rule, hour, up) in [
        (alice, 202, "2026-07-20 10:00:00", 100i64),
        (alice, 202, "2026-07-20 11:00:00", 200),
        (bob, 203, "2026-07-20 10:00:00", 999),
    ] {
        sqlx::query(
            "INSERT INTO traffic_history (rule_id, uid, hour_ts, real_upload, real_download, billed_total) \
             VALUES (?, ?, ?, ?, 0, ?)",
        )
        .bind(rule)
        .bind(uid)
        .bind(hour)
        .bind(up)
        .bind(up)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    // Alice's daily view: ONE bucket for 2026-07-20, summing her two hours,
    // with zero contamination from Bob.
    let daily = db
        .query_traffic_history(Some(alice), None, "2026-07-01 00:00:00", true)
        .await
        .unwrap();
    assert_eq!(daily.len(), 1, "two hours of one day fold into one bucket");
    assert_eq!(daily[0].bucket, "2026-07-20");
    assert_eq!(daily[0].real_upload, 300, "alice's hours summed");
    assert_eq!(daily[0].billed_total, 300);

    // Hourly view keeps the two hours distinct.
    let hourly = db
        .query_traffic_history(Some(alice), None, "2026-07-01 00:00:00", false)
        .await
        .unwrap();
    assert_eq!(hourly.len(), 2);
    assert_eq!(hourly[0].bucket, "2026-07-20 10:00:00");

    // The unscoped (admin) view sees both users.
    let all = db
        .query_traffic_history(None, None, "2026-07-01 00:00:00", true)
        .await
        .unwrap();
    assert_eq!(all[0].real_upload, 300 + 999, "admin sees everyone");

    // rule_id drill-down on a FOREIGN rule returns nothing for alice — the
    // uid pin makes the endpoint useless as a rule-id existence probe.
    let foreign = db
        .query_traffic_history(Some(alice), Some(203), "2026-07-01 00:00:00", true)
        .await
        .unwrap();
    assert!(foreign.is_empty(), "a foreign rule matches nothing");
}

/// Daily report query: one row per rule (not per line), half-open window
/// [from, to), busiest rule first, deleted rules keep their history as "#id".
#[tokio::test]
async fn rule_traffic_totals_group_by_rule_and_respect_half_open_window() {
    let db = repo().await;
    let uid = seed_history_fixture(&db, "hist_rt", 70, 210, 1.0).await;
    sqlx::query(
        "INSERT INTO forward_rules \
         (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (211, 'r211', ?, 20001, 70, '127.0.0.1', 80)",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();

    for (rule, hour, up, down) in [
        (210i64, "2026-12-29 15:00:00", 999i64, 0i64), // before the window: ignored
        (210, "2026-12-29 16:00:00", 100, 10),         // start of window: included
        (210, "2026-12-30 15:00:00", 200, 20),         // last hour: included
        (210, "2026-12-30 16:00:00", 777, 0),          // end of window: excluded
        (211, "2026-12-30 10:00:00", 50, 5),
        (999, "2026-12-30 10:00:00", 1, 1), // rule deleted later: keeps history
    ] {
        sqlx::query(
            "INSERT INTO traffic_history (rule_id, uid, group_id, hour_ts, real_upload, real_download, billed_total) \
             VALUES (?, ?, 70, ?, ?, ?, ?)",
        )
        .bind(rule)
        .bind(uid)
        .bind(hour)
        .bind(up)
        .bind(down)
        .bind(up + down)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let rows = db
        .query_rule_traffic_totals("2026-12-29 16:00:00", "2026-12-30 16:00:00")
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].rule_id, 210, "busiest rule first");
    assert_eq!(rows[0].rule_name, "r210");
    assert_eq!(rows[0].real_upload, 300);
    assert_eq!(rows[0].real_download, 30);
    assert_eq!(rows[0].billed_total, 330);
    assert_eq!(rows[1].rule_id, 211);
    assert_eq!(rows[1].rule_name, "r211");
    assert_eq!(rows[1].real_upload, 50);
    assert_eq!(rows[2].rule_id, 999);
    assert_eq!(rows[2].rule_name, "#999", "deleted rule falls back to #id");
}
/// Retention: prune removes strictly-older rows and leaves the rest.
#[tokio::test]
async fn traffic_history_prune_respects_cutoff() {
    let db = repo().await;
    let uid = seed_history_fixture(&db, "hist_e", 64, 204, 1.0).await;
    for hour in ["2026-05-01 00:00:00", "2026-07-20 00:00:00"] {
        sqlx::query(
            "INSERT INTO traffic_history (rule_id, uid, hour_ts, real_upload, real_download, billed_total) \
             VALUES (204, ?, ?, 1, 1, 1)",
        )
        .bind(uid)
        .bind(hour)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let deleted = db
        .prune_traffic_history("2026-06-15 00:00:00")
        .await
        .unwrap();
    assert_eq!(deleted, 1, "only the pre-cutoff row dies");
    let left: String =
        sqlx::query_scalar("SELECT hour_ts FROM traffic_history WHERE rule_id = 204")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(left, "2026-07-20 00:00:00");
}

/// v1.2.0: traffic is attributed to the rule's inbound line, and the query
/// returns one slice per (bucket, line) so the chart can stack them.
#[tokio::test]
async fn traffic_history_splits_by_line() {
    let db = repo().await;
    // Two lines, one rule each, same user — the "which line is burning my
    // quota" question the chart exists to answer.
    let alice = seed_history_fixture(&db, "grp_a", 70, 300, 1.0).await;
    sqlx::query(
        "INSERT INTO device_groups (id, name, group_type, token, uid, rate) \
         VALUES (71, 'hk-line', 'in', 'tok-71', ?, 1.0)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
         VALUES (301, 'r301', ?, 20001, 71, '127.0.0.1', 80)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();

    db.apply_traffic_batch(
        70,
        &[relay_shared::protocol::TrafficEntry {
            rule_id: 300,
            upload: 100,
            download: 0,
        }],
    )
    .await
    .unwrap();
    db.apply_traffic_batch(
        71,
        &[relay_shared::protocol::TrafficEntry {
            rule_id: 301,
            upload: 700,
            download: 0,
        }],
    )
    .await
    .unwrap();

    let rows = db
        .query_traffic_history(Some(alice), None, "2000-01-01 00:00:00", false)
        .await
        .unwrap();
    // Same hour, two lines → two slices, not one merged column.
    let by_group: std::collections::HashMap<i64, &crate::db::repo::TrafficHistoryBucket> =
        rows.iter().map(|r| (r.group_id, r)).collect();
    assert_eq!(by_group.len(), 2, "one slice per line, got {rows:?}");
    assert_eq!(by_group[&70].real_upload, 100);
    assert_eq!(by_group[&71].real_upload, 700);
    assert_eq!(
        by_group[&71].group_name, "hk-line",
        "legend name resolved in SQL"
    );
}

/// THE reason group_id is a stored snapshot rather than a query-time join:
/// deleting the group (or the rule) must NOT make that history vanish from the
/// chart. A join would drop the row entirely and "last 7 days" would silently
/// shrink.
#[tokio::test]
async fn traffic_history_survives_group_and_rule_deletion() {
    let db = repo().await;
    let alice = seed_history_fixture(&db, "grp_b", 72, 302, 1.0).await;
    db.apply_traffic_batch(
        72,
        &[relay_shared::protocol::TrafficEntry {
            rule_id: 302,
            upload: 500,
            download: 0,
        }],
    )
    .await
    .unwrap();

    // Drop the rule, then the group — the order a real cleanup would take.
    sqlx::query("DELETE FROM forward_rules WHERE id = 302")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM device_groups WHERE id = 72")
        .execute(&db.pool)
        .await
        .unwrap();

    let rows = db
        .query_traffic_history(Some(alice), None, "2000-01-01 00:00:00", false)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "history must outlive both parents");
    assert_eq!(rows[0].real_upload, 500, "the bytes are still there");
    assert_eq!(rows[0].group_id, 72, "attribution kept via the snapshot");
    assert_eq!(
        rows[0].group_name, "#72",
        "a deleted line falls back to #id instead of disappearing"
    );
}

/// Migration 41 backfills the line for history written before the column
/// existed — otherwise every pre-upgrade hour renders as "unknown".
#[tokio::test]
async fn migration_41_backfills_group_id_from_the_rule() {
    let db = repo().await;
    let alice = seed_history_fixture(&db, "grp_c", 73, 303, 1.0).await;
    // Simulate a pre-v1.2 row: group_id left at the 0 default.
    sqlx::query(
        "INSERT INTO traffic_history (rule_id, uid, group_id, hour_ts, real_upload, real_download, billed_total) \
         VALUES (303, ?, 0, '2026-07-20 10:00:00', 42, 0, 42)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // An orphan row whose rule no longer exists — unattributable by
    // construction, so it must stay 0 rather than be given a made-up line.
    sqlx::query(
        "INSERT INTO traffic_history (rule_id, uid, group_id, hour_ts, real_upload, real_download, billed_total) \
         VALUES (999999, ?, 0, '2026-07-20 10:00:00', 7, 0, 7)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();

    crate::db::schema::run_migrations(&db.pool).await.unwrap();

    let filled: i64 =
        sqlx::query_scalar("SELECT group_id FROM traffic_history WHERE rule_id = 303")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(filled, 73, "backfilled from the rule's inbound group");

    let orphan: i64 =
        sqlx::query_scalar("SELECT group_id FROM traffic_history WHERE rule_id = 999999")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(orphan, 0, "an orphan keeps 0 — never invent an attribution");
}

// ── v1.2.4: node metrics history ──

fn metric(node: &str, group: i64, hour: &str, cpu: f64, mem: f64, conns: i64) -> NodeMetricSample {
    NodeMetricSample {
        node_id: node.to_string(),
        group_id: group,
        hour_ts: hour.to_string(),
        cpu,
        mem,
        connections: conns,
    }
}

/// Three reports in one hour collapse into ONE row whose average is the mean of
/// the samples and whose max is the peak. The two must differ here, or a spike
/// would be invisible — which is the entire reason both are stored.
#[tokio::test]
async fn node_metrics_average_and_peak_are_independent() {
    let db = repo().await;
    let h = "2026-07-28 10:00:00";
    for cpu in [0.1_f64, 0.9, 0.2] {
        db.record_node_metrics(&metric("n1", 1, h, cpu, 0.5, 10))
            .await
            .unwrap();
    }

    let rows = db
        .query_node_metrics("2026-07-28 00:00:00", false)
        .await
        .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "three reports in one hour must be one bucket"
    );
    assert!(
        (rows[0].cpu_avg - 0.4).abs() < 1e-9,
        "avg was {}",
        rows[0].cpu_avg
    );
    assert!(
        (rows[0].cpu_max - 0.9).abs() < 1e-9,
        "peak was {}",
        rows[0].cpu_max
    );
}

/// Rolling hours into a day must weight each hour by its sample count. An hour
/// with 3 samples and an hour with 1 are not equal halves — averaging the two
/// averages would say 0.5 here; the sample-weighted answer is 0.35.
#[tokio::test]
async fn node_metrics_daily_average_is_sample_weighted() {
    let db = repo().await;
    for cpu in [0.2_f64, 0.2, 0.2] {
        db.record_node_metrics(&metric("n1", 1, "2026-07-28 10:00:00", cpu, 0.0, 0))
            .await
            .unwrap();
    }
    db.record_node_metrics(&metric("n1", 1, "2026-07-28 11:00:00", 0.8, 0.0, 0))
        .await
        .unwrap();

    let rows = db
        .query_node_metrics("2026-07-28 00:00:00", true)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        (rows[0].cpu_avg - 0.35).abs() < 1e-9,
        "sample-weighted average expected 0.35, got {}",
        rows[0].cpu_avg
    );
}

/// Each node keeps its own series — two nodes reporting in the same hour must
/// stay two lines, never merge into one.
#[tokio::test]
async fn node_metrics_keep_one_series_per_node() {
    let db = repo().await;
    let h = "2026-07-28 10:00:00";
    db.record_node_metrics(&metric("n1", 1, h, 0.1, 0.1, 5))
        .await
        .unwrap();
    db.record_node_metrics(&metric("n2", 1, h, 0.9, 0.9, 50))
        .await
        .unwrap();

    let rows = db
        .query_node_metrics("2026-07-28 00:00:00", false)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let mut ids: Vec<&str> = rows.iter().map(|r| r.node_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["n1", "n2"]);
}

/// The sweeper is the only thing that deletes these rows (no FK), so prune must
/// remove strictly what is older than the cutoff and leave the rest.
#[tokio::test]
async fn node_metrics_prune_respects_the_cutoff() {
    let db = repo().await;
    db.record_node_metrics(&metric("n1", 1, "2026-07-01 10:00:00", 0.5, 0.5, 1))
        .await
        .unwrap();
    db.record_node_metrics(&metric("n1", 1, "2026-07-28 10:00:00", 0.5, 0.5, 1))
        .await
        .unwrap();

    let deleted = db.prune_node_metrics("2026-07-20 00:00:00").await.unwrap();
    assert_eq!(deleted, 1);
    let rows = db
        .query_node_metrics("2026-01-01 00:00:00", false)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].bucket, "2026-07-28 10:00:00");
}

// ── Audit log (v1.2.4) ──

fn audit(actor: Option<i64>, name: &str, action: &str, ts: &str) -> NewAuditEntry {
    NewAuditEntry {
        ts: ts.to_string(),
        actor_id: actor,
        actor_name: name.to_string(),
        action: action.to_string(),
        target_type: "user".to_string(),
        target_id: "7".to_string(),
        detail: String::new(),
    }
}

/// Pagination orders by id, not by ts. Several actions routinely land in the
/// same second (a bulk delete, a script), and ts alone leaves their relative
/// order undefined — so page 2 could repeat or skip a row that page 1 showed.
#[tokio::test]
async fn audit_log_pages_in_a_stable_order_within_one_second() {
    let db = repo().await;
    let ts = "2026-07-28 10:00:00";
    for action in ["first", "second", "third"] {
        db.record_audit(&audit(Some(1), "admin", action, ts))
            .await
            .unwrap();
    }

    let page1 = db.query_audit_log(None, 2, 0).await.unwrap();
    let page2 = db.query_audit_log(None, 2, 2).await.unwrap();

    // Newest first, and the two pages partition the rows with no overlap.
    let seen: Vec<&str> = page1
        .iter()
        .chain(page2.iter())
        .map(|e| e.action.as_str())
        .collect();
    assert_eq!(seen, vec!["third", "second", "first"]);
}

/// The action filter must constrain the count too. If `total` counted every row
/// while the page was filtered, the UI would render pages that are always empty
/// past the first one.
#[tokio::test]
async fn audit_log_filter_applies_to_both_page_and_count() {
    let db = repo().await;
    for action in ["delete_user", "delete_rule", "delete_user"] {
        db.record_audit(&audit(Some(1), "admin", action, "2026-07-28 10:00:00"))
            .await
            .unwrap();
    }

    assert_eq!(db.count_audit_log(Some("delete_user")).await.unwrap(), 2);
    assert_eq!(db.count_audit_log(None).await.unwrap(), 3);
    let rows = db
        .query_audit_log(Some("delete_user"), 50, 0)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|e| e.action == "delete_user"));
}

/// actor_name is a stored snapshot, not a join. Deleting the admin who acted
/// must not turn the history into a row of anonymous ids — "who deleted my
/// rule" is exactly the question asked after that admin is gone.
#[tokio::test]
async fn audit_actor_name_survives_deletion_of_the_actor() {
    let db = repo().await;
    db.insert_user("tempadmin", "hash").await.unwrap();
    let actor_id = db.find_by_username("tempadmin").await.unwrap().unwrap().id;
    db.record_audit(&audit(
        Some(actor_id),
        "tempadmin",
        "delete_rule",
        "2026-07-28 10:00:00",
    ))
    .await
    .unwrap();

    db.delete_user_cascade(actor_id).await.unwrap();

    let rows = db.query_audit_log(None, 50, 0).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_name, "tempadmin");
    assert_eq!(rows[0].actor_id, Some(actor_id));
}

/// Retention deletes strictly older than the cutoff and keeps the boundary row,
/// so a sweep can't eat the oldest entry it was meant to preserve.
#[tokio::test]
async fn audit_prune_keeps_the_cutoff_row() {
    let db = repo().await;
    for ts in [
        "2026-07-01 10:00:00",
        "2026-07-10 10:00:00",
        "2026-07-20 10:00:00",
    ] {
        db.record_audit(&audit(Some(1), "admin", "delete_user", ts))
            .await
            .unwrap();
    }

    let removed = db.prune_audit_log("2026-07-10 10:00:00").await.unwrap();
    assert_eq!(removed, 1);
    let rows = db.query_audit_log(None, 50, 0).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|e| e.ts.as_str() >= "2026-07-10 10:00:00"));
}

/// v1.2.12: a write transaction that reads first must not fail with
/// SQLITE_BUSY when another connection writes in between. With a deferred
/// BEGIN the SELECT pins a WAL snapshot, the other write commits straight
/// away, and this transaction's UPDATE then fails at once — busy_timeout does
/// not cover a stale snapshot — which surfaced as a 500 on concurrent writes
/// such as traffic reports. `begin_write` takes the write lock
/// up front, so the other writer waits for the commit instead.
///
/// Needs a real WAL file with several connections, unlike the in-memory
/// single-connection harness above.
#[tokio::test]
async fn write_transactions_do_not_fail_on_a_concurrent_write() {
    let path = std::env::temp_dir().join(format!(
        "relaypanel-begin-write-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let url = format!(
        "sqlite:{}?mode=rwc",
        path.to_string_lossy().replace('\\', "/")
    );
    let pool = crate::db::init::init_db(&url).await.unwrap();
    let db = SqliteRepository::new(pool.clone());

    let mut tx = db.begin_write().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT traffic_used FROM users WHERE id = 1")
        .fetch_one(&mut *tx)
        .await
        .unwrap();

    // Another request writes while this transaction is between its read and
    // its write.
    let other = tokio::spawn({
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE users SET traffic_used = traffic_used + 1 WHERE id = 1")
                .execute(&pool)
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    sqlx::query("UPDATE users SET traffic_used = traffic_used + 10 WHERE id = 1")
        .execute(&mut *tx)
        .await
        .expect("the write must not fail with SQLITE_BUSY");
    tx.commit().await.unwrap();
    other
        .await
        .unwrap()
        .expect("the other writer must wait for the lock, not fail");

    let used: i64 = sqlx::query_scalar("SELECT traffic_used FROM users WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(used, 11, "both writes must land");

    pool.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// v1.2.12: an authorization change applies the flag, the explicit groups and
/// the pause together. Revoking group 70 pauses its rule and keeps group 71's.
#[tokio::test]
async fn update_user_authorization_revokes_and_pauses_together() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    seed_device_group(&db, 70, alice).await;
    seed_device_group(&db, 71, alice).await;
    db.set_user_device_groups(alice, &[70, 71]).await.unwrap();
    for (id, port, group) in [(300, 21000, 70), (301, 21001, 71)] {
        sqlx::query(
            "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, \
             target_addr, target_port, paused) VALUES (?, 'r', ?, ?, ?, '127.0.0.1', 80, 0)",
        )
        .bind(id)
        .bind(alice)
        .bind(port)
        .bind(group)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let paused = db
        .update_user_authorization(alice, Some(false), Some(&[71]))
        .await
        .unwrap();
    assert_eq!(paused, 1);
    assert_eq!(db.list_user_device_groups(alice).await.unwrap(), vec![71]);
    let states: Vec<(i64, bool)> =
        sqlx::query_as("SELECT id, paused FROM forward_rules WHERE uid = ? ORDER BY id")
            .bind(alice)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(states, vec![(300, true), (301, false)]);
}

/// v1.2.12 (M3): when the pause step fails, the flag and group changes before
/// it must roll back too — not leave the user half re-authorized.
#[tokio::test]
async fn update_user_authorization_rolls_back_when_a_step_fails() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    seed_device_group(&db, 70, alice).await;
    sqlx::query("UPDATE users SET all_device_groups = 1 WHERE id = ?")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    db.set_user_device_groups(alice, &[70]).await.unwrap();
    sqlx::query(
        "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, \
         target_addr, target_port, paused) VALUES (300, 'r', ?, 21000, 70, '127.0.0.1', 80, 0)",
    )
    .bind(alice)
    .execute(&db.pool)
    .await
    .unwrap();
    // Make the final step (pausing the rule) fail. The harness has a single
    // connection, so this TEMP trigger is in effect for the call below.
    sqlx::query(
        "CREATE TEMP TRIGGER fail_pause BEFORE UPDATE OF paused ON forward_rules \
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let result = db
        .update_user_authorization(alice, Some(false), Some(&[]))
        .await;
    assert!(result.is_err(), "the injected failure must surface");

    let all: bool = sqlx::query_scalar("SELECT all_device_groups FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(all, "the flag change must roll back with the failed pause");
    assert_eq!(
        db.list_user_device_groups(alice).await.unwrap(),
        vec![70],
        "the group change must roll back with the failed pause"
    );
}

// ── v1.2.12 (full audit): rule writes ──

/// Create a TCP rule on `group` for user 2 through `create_rule_full`.
async fn create_for_user_2(
    db: &SqliteRepository,
    port: i32,
    group: i64,
    check_owner_authorization: bool,
) -> Result<Option<i64>, DbError> {
    db.create_rule_full(
        "r",
        2,
        port,
        "tcp",
        "raw",
        "raw",
        "direct",
        "raw",
        None,
        group,
        None,
        "direct",
        "127.0.0.1",
        80,
        &[relay_shared::protocol::RuleTargetRequest {
            host: "127.0.0.1".into(),
            port: 80,
            enabled: true,
        }],
        "first",
        0,
        0,
        None,
        check_owner_authorization,
        &crate::db::repo::RuleProxyProtocol::default(),
        "",
    )
    .await
}

/// A restricted user (2) and two inbound groups (70, 71) with a paused rule of
/// theirs on each (400 on 70, 401 on 71) — what a revocation leaves behind.
async fn seed_restricted_owner(db: &SqliteRepository) {
    seed_user(db, 2, false).await;
    sqlx::query("UPDATE users SET all_device_groups = 0 WHERE id = 2")
        .execute(&db.pool)
        .await
        .unwrap();
    seed_group(db, 70).await;
    seed_group(db, 71).await;
    for (id, port, group) in [(400, 22000, 70), (401, 22001, 71)] {
        sqlx::query(
            "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, \
             target_addr, target_port, paused) VALUES (?, 'r', 2, ?, ?, '127.0.0.1', 80, 1)",
        )
        .bind(id)
        .bind(port)
        .bind(group)
        .execute(&db.pool)
        .await
        .unwrap();
    }
}

/// The owner's device-group authorization is re-checked INSIDE the rule write
/// — creating a rule, resuming one, moving one to another group — so an
/// authorization revoked after the API's own check is still refused, and
/// nothing is written. An admin acting for the owner is not checked (as the
/// API does not check it either).
#[tokio::test]
async fn rule_writes_recheck_the_owners_group_authorization() {
    let db = repo().await;
    seed_restricted_owner(&db).await;
    let owner = ResourceScope::Owner(2);
    let resume = RuleUpdate {
        paused: Some(false),
        check_owner_authorization: true,
        ..RuleUpdate::default()
    };
    let move_to_70 = RuleUpdate {
        device_group_in: Some(70),
        check_owner_authorization: true,
        ..RuleUpdate::default()
    };

    // No grant (revoked).
    assert!(matches!(
        create_for_user_2(&db, 22002, 70, true).await,
        Err(DbError::GroupNotAuthorized)
    ));
    assert!(matches!(
        db.update_rule_full(400, &owner, &resume).await,
        Err(DbError::GroupNotAuthorized)
    ));
    assert!(matches!(
        db.update_rule_full(401, &owner, &move_to_70).await,
        Err(DbError::GroupNotAuthorized)
    ));
    let rules: Vec<(i64, bool, i64)> =
        sqlx::query_as("SELECT id, paused, device_group_in FROM forward_rules ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        rules,
        vec![(400, true, 70), (401, true, 71)],
        "nothing written"
    );

    // An admin acting for the owner is not checked.
    assert!(matches!(
        create_for_user_2(&db, 22002, 70, false).await,
        Ok(Some(_))
    ));

    // Granted, the owner may.
    db.set_user_device_groups(2, &[70]).await.unwrap();
    assert_eq!(db.update_rule_full(400, &owner, &resume).await.unwrap(), 1);
    assert_eq!(
        db.update_rule_full(401, &owner, &move_to_70).await.unwrap(),
        1
    );
    assert!(matches!(
        create_for_user_2(&db, 22003, 70, true).await,
        Ok(Some(_))
    ));
}

/// A rule edit is one transaction: when it fails — here on a listen port
/// another rule of the group holds — no part of it is kept (the name, a limit
/// and the target list were saved one by one before).
#[tokio::test]
async fn a_failed_rule_edit_changes_nothing() {
    let db = repo().await;
    seed_group(&db, 70).await;
    for (id, port) in [(500, 23000), (501, 23001)] {
        sqlx::query(
            "INSERT INTO forward_rules (id, name, uid, listen_port, protocol, device_group_in, \
             target_addr, target_port) VALUES (?, 'before', 1, ?, 'tcp', 70, '127.0.0.1', 80)",
        )
        .bind(id)
        .bind(port)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    db.replace_rule_targets(
        500,
        &ResourceScope::All,
        &[relay_shared::protocol::RuleTargetRequest {
            host: "a.example.com".into(),
            port: 1,
            enabled: true,
        }],
    )
    .await
    .unwrap();

    let new_targets = [relay_shared::protocol::RuleTargetRequest {
        host: "b.example.com".into(),
        port: 2,
        enabled: true,
    }];
    let edit = RuleUpdate {
        name: Some("after"),
        upload_limit_mbps: Some(9),
        targets: Some(&new_targets),
        listen_port: Some(23001),
        ..RuleUpdate::default()
    };
    assert!(matches!(
        db.update_rule_full(500, &ResourceScope::All, &edit).await,
        Err(DbError::UniqueViolation | DbError::PortConflict)
    ));

    let (name, upload): (String, i32) =
        sqlx::query_as("SELECT name, upload_limit_mbps FROM forward_rules WHERE id = 500")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!((name.as_str(), upload), ("before", 0));
    let targets: Vec<(String, i32)> = sqlx::query_as(
        "SELECT host, port FROM forward_rule_targets WHERE rule_id = 500 ORDER BY position",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(targets, vec![("a.example.com".to_string(), 1)]);
}

/// Each rate-limit direction is its own field: an edit that sends one leaves
/// the other as it is (it used to be written as 0 — no limit). 0 sent
/// explicitly still turns a limit off.
#[tokio::test]
async fn an_omitted_rate_limit_direction_is_kept() {
    let db = repo().await;
    seed_group(&db, 70).await;
    sqlx::query(
        "INSERT INTO forward_rules (id, name, uid, listen_port, device_group_in, target_addr, \
         target_port, upload_limit_mbps, download_limit_mbps) \
         VALUES (600, 'r', 1, 24000, 70, '127.0.0.1', 80, 10, 20)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let limits = || async {
        sqlx::query_as::<_, (i32, i32)>(
            "SELECT upload_limit_mbps, download_limit_mbps FROM forward_rules WHERE id = 600",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap()
    };

    let up_only = RuleUpdate {
        upload_limit_mbps: Some(5),
        ..RuleUpdate::default()
    };
    db.update_rule_full(600, &ResourceScope::All, &up_only)
        .await
        .unwrap();
    assert_eq!(limits().await, (5, 20));

    let down_off = RuleUpdate {
        download_limit_mbps: Some(0),
        ..RuleUpdate::default()
    };
    db.update_rule_full(600, &ResourceScope::All, &down_off)
        .await
        .unwrap();
    assert_eq!(limits().await, (5, 0));
}

/// v1.2.12: the pre-delete check counts rules using the group as inbound OR
/// outbound, and nothing else. (The PG copy also queried a fallback_group
/// column that forward_rules does not have, failing every group delete.)
#[tokio::test]
async fn count_rules_by_group_counts_inbound_and_outbound_use() {
    let db = repo().await;
    for (id, gtype) in [(1, "in"), (2, "out"), (3, "in")] {
        sqlx::query(
            "INSERT INTO device_groups (id, name, group_type, token, uid) \
             VALUES (?, 'g', ?, ?, 1)",
        )
        .bind(id)
        .bind(gtype)
        .bind(format!("tok-{id}"))
        .execute(&db.pool)
        .await
        .unwrap();
    }
    for (id, port, out) in [(100, 20_000, None), (101, 20_001, Some(2_i64))] {
        sqlx::query(
            "INSERT INTO forward_rules \
             (id, name, uid, listen_port, device_group_in, device_group_out, target_addr, target_port) \
             VALUES (?, 'r', 1, ?, 1, ?, '127.0.0.1', 80)",
        )
        .bind(id)
        .bind(port)
        .bind(out)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    assert_eq!(db.count_rules_by_group(1).await.unwrap(), 2, "inbound");
    assert_eq!(db.count_rules_by_group(2).await.unwrap(), 1, "outbound");
    assert_eq!(db.count_rules_by_group(3).await.unwrap(), 0, "unused");
}

// ── v1.2.12: traffic batch ids (re-send dedup) ──

/// alice, inbound groups 50 and 60, her rules 100 and 101 on group 50 and 200
/// on group 60. Returns alice's id.
async fn seed_batch_fixture(db: &SqliteRepository) -> i64 {
    db.insert_user("alice", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    for gid in [50, 60] {
        sqlx::query(
            "INSERT INTO device_groups (id, name, group_type, token, uid) \
             VALUES (?, 'gin', 'in', ?, ?)",
        )
        .bind(gid)
        .bind(format!("tok-{gid}"))
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    for (rid, port, gid) in [(100, 20000, 50), (101, 20001, 50), (200, 20002, 60)] {
        sqlx::query(
            "INSERT INTO forward_rules \
             (id, name, uid, listen_port, device_group_in, target_addr, target_port) \
             VALUES (?, 'r', ?, ?, ?, '127.0.0.1', 80)",
        )
        .bind(rid)
        .bind(alice)
        .bind(port)
        .bind(gid)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    alice
}

fn entry(rule_id: i64, upload: u64, download: u64) -> TrafficEntry {
    TrafficEntry {
        rule_id,
        upload,
        download,
    }
}

async fn rule_used(db: &SqliteRepository, rule_id: i64) -> i64 {
    sqlx::query_scalar("SELECT traffic_used FROM forward_rules WHERE id = ?")
        .bind(rule_id)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// A batch re-sent with the same id (its acknowledgement was lost) is
/// acknowledged but not billed again. Ids are per group.
#[tokio::test]
async fn traffic_batch_with_the_same_id_is_billed_once() {
    let db = repo().await;
    let alice = seed_batch_fixture(&db).await;
    let batch = [entry(100, 1000, 2000)];

    let first = db
        .apply_traffic_batch_with_id(50, Some("b1"), None, &batch)
        .await
        .unwrap();
    assert!(matches!(first.as_slice(), [TrafficEntryResult::Ok]));
    let again = db
        .apply_traffic_batch_with_id(50, Some("b1"), None, &batch)
        .await
        .unwrap();
    assert!(matches!(
        again.as_slice(),
        [TrafficEntryResult::AlreadyApplied]
    ));
    assert_eq!(rule_used(&db, 100).await, 3000);
    let user_used: i64 = sqlx::query_scalar("SELECT traffic_used FROM users WHERE id = ?")
        .bind(alice)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(user_used, 3000, "the user is charged once too");

    // The same id from another group is a different batch.
    let other = db
        .apply_traffic_batch_with_id(60, Some("b1"), None, &[entry(200, 5, 5)])
        .await
        .unwrap();
    assert!(matches!(other.as_slice(), [TrafficEntryResult::Ok]));
    assert_eq!(rule_used(&db, 200).await, 10);
}

/// The id is checked BEFORE the rules: a batch that was applied and is re-sent
/// after one of its rules was deleted must count as done. Rejecting it would
/// make the node send the other rules' bytes again under a new id.
#[tokio::test]
async fn a_re_sent_batch_is_recognized_before_its_rules_are_checked() {
    let db = repo().await;
    seed_batch_fixture(&db).await;
    let batch = [entry(100, 100, 0), entry(101, 50, 0)];

    let first = db
        .apply_traffic_batch_with_id(50, Some("b2"), None, &batch)
        .await
        .unwrap();
    assert!(matches!(first.as_slice(), [TrafficEntryResult::Ok]));
    sqlx::query("DELETE FROM forward_rules WHERE id = 101")
        .execute(&db.pool)
        .await
        .unwrap();

    let again = db
        .apply_traffic_batch_with_id(50, Some("b2"), None, &batch)
        .await
        .unwrap();
    assert!(
        matches!(again.as_slice(), [TrafficEntryResult::AlreadyApplied]),
        "got {again:?}"
    );
    assert_eq!(rule_used(&db, 100).await, 100);
}

/// A rejected batch leaves no record: the node's next try with the same id
/// (or with a fresh one) is applied normally.
#[tokio::test]
async fn a_rejected_batch_leaves_no_record() {
    let db = repo().await;
    seed_batch_fixture(&db).await;

    let rejected = db
        .apply_traffic_batch_with_id(50, Some("b3"), None, &[entry(100, 10, 0), entry(999, 1, 0)])
        .await
        .unwrap();
    assert!(matches!(
        rejected.as_slice(),
        [TrafficEntryResult::Unavailable]
    ));
    assert_eq!(rule_used(&db, 100).await, 0);

    let retried = db
        .apply_traffic_batch_with_id(50, Some("b3"), None, &[entry(100, 10, 0)])
        .await
        .unwrap();
    assert!(matches!(retried.as_slice(), [TrafficEntryResult::Ok]));
    assert_eq!(rule_used(&db, 100).await, 10);
}

/// Recorded ids are forgotten after their retention: a day after the node
/// confirmed them, or 30 days after they were recorded if nothing did.
#[tokio::test]
async fn old_traffic_batch_ids_are_pruned() {
    let db = repo().await;
    seed_batch_fixture(&db).await;
    // (id, created_at, confirmed_at)
    let rows = [
        ("unconfirmed-old", "2025-11-01 00:00:00", None),
        ("unconfirmed-recent", "2025-12-20 00:00:00", None),
        (
            "confirmed-past-grace",
            "2025-12-20 00:00:00",
            Some("2026-01-01 00:00:00"),
        ),
        (
            "confirmed-in-grace",
            "2025-12-20 00:00:00",
            Some("2026-01-03 00:00:00"),
        ),
        ("new", "2026-01-03 00:00:00", None),
    ];
    for (id, created, confirmed) in rows {
        sqlx::query(
            "INSERT INTO traffic_batches (group_id, batch_id, created_at, confirmed_at) \
             VALUES (50, ?, ?, ?)",
        )
        .bind(id)
        .bind(created)
        .bind(confirmed)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let pruned = db
        .prune_traffic_batches("2026-01-02 00:00:00", "2025-12-03 00:00:00")
        .await
        .unwrap();
    assert_eq!(pruned, 2);
    let left: Vec<String> =
        sqlx::query_scalar("SELECT batch_id FROM traffic_batches ORDER BY batch_id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(left, ["confirmed-in-grace", "new", "unconfirmed-recent"]);
}

/// v1.2.12: a batch that names the node's previous, acknowledged batch marks
/// that record confirmed in its own transaction — when the new batch commits,
/// not when it is refused. Only this group's record, and not a batch naming
/// itself.
#[tokio::test]
async fn an_acknowledged_traffic_batch_is_marked_confirmed() {
    let db = repo().await;
    seed_batch_fixture(&db).await;
    let recorded = || async {
        sqlx::query_as::<_, (i64, String, bool)>(
            "SELECT group_id, batch_id, confirmed_at IS NOT NULL FROM traffic_batches \
             ORDER BY group_id, batch_id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    };
    let rec = |g: i64, id: &str, confirmed: bool| (g, id.to_string(), confirmed);

    db.apply_traffic_batch_with_id(50, Some("a"), None, &[entry(100, 1, 0)])
        .await
        .unwrap();
    db.apply_traffic_batch_with_id(60, Some("a"), None, &[entry(200, 1, 0)])
        .await
        .unwrap();
    let refused = db
        .apply_traffic_batch_with_id(50, Some("b"), Some("a"), &[entry(999, 1, 0)])
        .await
        .unwrap();
    assert!(matches!(
        refused.as_slice(),
        [TrafficEntryResult::Unavailable]
    ));
    assert_eq!(
        recorded().await,
        [rec(50, "a", false), rec(60, "a", false)],
        "a refused batch confirms nothing"
    );

    db.apply_traffic_batch_with_id(50, Some("c"), Some("a"), &[entry(100, 1, 0)])
        .await
        .unwrap();
    db.apply_traffic_batch_with_id(50, Some("d"), Some("d"), &[entry(100, 1, 0)])
        .await
        .unwrap();
    assert_eq!(
        recorded().await,
        [
            rec(50, "a", true),
            rec(50, "c", false),
            rec(50, "d", false),
            rec(60, "a", false)
        ]
    );
}

/// v1.2.12 (review): a copy of a batch the node already gave up on — a request
/// that timed out on the node but reaches the panel only now — must still be
/// recognised AFTER the node has confirmed that batch. The node's confirmation
/// says it will not send the batch again, not that no copy is still on its
/// way; forgetting the id at that point billed the late copy a second time.
#[tokio::test]
async fn a_late_copy_of_a_confirmed_batch_is_still_recognised() {
    let db = repo().await;
    seed_batch_fixture(&db).await;
    let a = [entry(100, 100, 0)];

    db.apply_traffic_batch_with_id(50, Some("a"), None, &a)
        .await
        .unwrap(); // the re-send got through
    db.apply_traffic_batch_with_id(50, Some("b"), Some("a"), &[entry(100, 10, 0)])
        .await
        .unwrap(); // the next batch confirms it
    let late = db
        .apply_traffic_batch_with_id(50, Some("a"), None, &a)
        .await
        .unwrap(); // the first copy, arriving late
    assert!(
        matches!(late.as_slice(), [TrafficEntryResult::AlreadyApplied]),
        "got {late:?}"
    );
    assert_eq!(rule_used(&db, 100).await, 110);
}

// ── Device-group display order (sort_order) ──

/// Group ids in the order `list_groups` returns them.
async fn group_order(db: &SqliteRepository) -> Vec<i64> {
    db.list_groups(&ResourceScope::All)
        .await
        .unwrap()
        .into_iter()
        .map(|g| g.id)
        .collect()
}

/// Every group at the default sort_order lists by id, as before the column existed.
#[tokio::test]
async fn groups_default_to_id_order() {
    let db = repo().await;
    for gid in [3, 1, 2] {
        seed_group_typed(&db, gid, 1, "in").await;
    }
    let groups = db.list_groups(&ResourceScope::All).await.unwrap();
    assert!(groups.iter().all(|g| g.sort_order == 0));
    assert_eq!(
        groups.iter().map(|g| g.id).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

/// reorder_groups numbers the listed groups 1..n in the given order, and every
/// listing that shows groups follows it.
#[tokio::test]
async fn reorder_groups_sets_the_order_every_listing_follows() {
    let db = repo().await;
    seed_user(&db, 2, false).await;
    for gid in [1, 2, 3, 4] {
        seed_group_typed(&db, gid, 1, "in").await;
    }
    db.reorder_groups(&[3, 1, 4, 2]).await.unwrap();

    assert_eq!(group_order(&db).await, vec![3, 1, 4, 2]);
    let sort: Vec<i32> = db
        .list_groups(&ResourceScope::All)
        .await
        .unwrap()
        .iter()
        .map(|g| g.sort_order)
        .collect();
    assert_eq!(sort, vec![1, 2, 3, 4]);

    let shared: Vec<i64> = db
        .list_shared_groups(2, false)
        .await
        .unwrap()
        .iter()
        .map(|g| g.id)
        .collect();
    assert_eq!(shared, vec![3, 1, 4, 2]);

    // A user's granted groups, the effective authorized set, and the names shown
    // for them all come out in the same order.
    db.set_user_device_groups(2, &[1, 2, 3]).await.unwrap();
    assert_eq!(db.list_user_device_groups(2).await.unwrap(), vec![3, 1, 2]);
    assert_eq!(
        db.authorized_device_group_ids(2).await.unwrap(),
        vec![3, 1, 2]
    );
    assert_eq!(
        db.list_group_names_by_ids(&[1, 2, 3]).await.unwrap(),
        vec!["g3", "g1", "g2"]
    );
}

/// An unknown id fails the whole call and changes nothing.
#[tokio::test]
async fn reorder_groups_rejects_an_unknown_id_and_changes_nothing() {
    let db = repo().await;
    for gid in [1, 2, 3] {
        seed_group_typed(&db, gid, 1, "in").await;
    }
    let err = db.reorder_groups(&[3, 99, 1]).await.unwrap_err();
    assert!(matches!(err, DbError::NotFound), "got {err:?}");
    assert_eq!(group_order(&db).await, vec![1, 2, 3]);
    let sort: Vec<i32> = db
        .list_groups(&ResourceScope::All)
        .await
        .unwrap()
        .iter()
        .map(|g| g.sort_order)
        .collect();
    assert_eq!(sort, vec![0, 0, 0], "the transaction must roll back");
}

/// Groups left out of the list come after the listed ones, in their existing
/// relative order.
#[tokio::test]
async fn reorder_groups_puts_unlisted_groups_after_in_their_old_order() {
    let db = repo().await;
    for gid in [1, 2, 3, 4, 5] {
        seed_group_typed(&db, gid, 1, "in").await;
    }
    db.reorder_groups(&[5, 4]).await.unwrap();
    assert_eq!(group_order(&db).await, vec![5, 4, 1, 2, 3]);
    // And again, with a different partial list: 3 is listed, the rest keep
    // the order they now have (5, 4, 1, 2).
    db.reorder_groups(&[3]).await.unwrap();
    assert_eq!(group_order(&db).await, vec![3, 5, 4, 1, 2]);
}

/// A new group goes last, even after a reorder.
#[tokio::test]
async fn a_new_group_is_listed_last() {
    let db = repo().await;
    for gid in [1, 2, 3] {
        seed_group_typed(&db, gid, 1, "in").await;
    }
    // Old data: nothing reordered yet (all 0). The new group is still last.
    db.insert_group("new-a", "in", "tok-new-a", 1, "", "1-65535", 1.0, false)
        .await
        .unwrap();
    let a = db.find_by_token("tok-new-a").await.unwrap().unwrap();
    assert_eq!(group_order(&db).await, vec![1, 2, 3, a.id]);

    db.reorder_groups(&[3, a.id, 1, 2]).await.unwrap();
    db.insert_group("new-b", "in", "tok-new-b", 1, "", "1-65535", 1.0, false)
        .await
        .unwrap();
    let b = db.find_by_token("tok-new-b").await.unwrap().unwrap();
    assert_eq!(group_order(&db).await, vec![3, a.id, 1, 2, b.id]);
}

// ── v1.2.21: latency monitor ──

fn lat_input(id: Option<i64>, name: &str, host: &str) -> LatencyTargetInput {
    LatencyTargetInput {
        id,
        name: name.to_string(),
        carrier: "telecom".to_string(),
        kind: "tcp".to_string(),
        host: host.to_string(),
        port: Some(443),
    }
}

fn lat_row(
    target_id: i64,
    minute_ts: i64,
    sent: i64,
    lost: i64,
    sum: f64,
    min: Option<f64>,
    max: Option<f64>,
) -> LatencyMinuteRow {
    LatencyMinuteRow {
        target_id,
        minute_ts,
        sent,
        lost,
        rtt_sum_ms: sum,
        rtt_min_ms: min,
        rtt_max_ms: max,
        retrans: None,
        retrans_sum_ms: None,
        normal_max_ms: None,
    }
}

/// An hour's single bucket for one target, read back from the hourly table.
async fn lat_hour(
    db: &SqliteRepository,
    node: &str,
    target_id: i64,
    hour_ts: i64,
) -> LatencyBucket {
    let mut rows = db
        .query_latency_buckets(node, LatencyGranularity::Hour1, hour_ts, hour_ts + 3600)
        .await
        .unwrap();
    rows.retain(|b| b.target_id == target_id);
    assert_eq!(rows.len(), 1, "one hourly row for the target");
    rows.remove(0)
}

/// Replacing the list keeps ids of the targets that stay, writes the new
/// order, deletes what is not named together with its history, and never hands
/// a deleted id to a later target.
#[tokio::test]
async fn latency_targets_replace_keeps_ids_orders_and_deletes_history() {
    let db = repo().await;
    let first = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[
                lat_input(None, "A", "192.0.2.1"),
                lat_input(None, "B", "192.0.2.2"),
                lat_input(None, "C", "192.0.2.3"),
            ],
        )
        .await
        .unwrap()
        .expect("all new");
    let ids: Vec<i64> = first.iter().map(|t| t.id).collect();
    assert_eq!(
        first.iter().map(|t| t.sort_order).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    let (a, b, c) = (ids[0], ids[1], ids[2]);

    db.record_latency_minutes(
        "n1",
        &[
            lat_row(a, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
            lat_row(b, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
        ],
    )
    .await
    .unwrap();

    // Drop A, reorder C before B, rename C.
    let second = db
        .replace_latency_targets(
            1,
            "2026-01-02 00:00:00",
            &[
                lat_input(Some(c), "C2", "192.0.2.3"),
                lat_input(Some(b), "B", "192.0.2.2"),
            ],
        )
        .await
        .unwrap()
        .expect("known ids");
    assert_eq!(
        second
            .iter()
            .map(|t| (t.id, t.name.as_str()))
            .collect::<Vec<_>>(),
        vec![(c, "C2"), (b, "B")]
    );
    assert_eq!(
        second[0].created_at, "2026-01-01 00:00:00",
        "an update keeps created_at"
    );

    // A's history is gone from both tables, B's is not.
    let minutes = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(
        minutes.iter().map(|m| m.target_id).collect::<Vec<_>>(),
        vec![b]
    );
    let hours = db
        .query_latency_buckets("n1", LatencyGranularity::Hour1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(
        hours.iter().map(|m| m.target_id).collect::<Vec<_>>(),
        vec![b]
    );

    // A new target never takes A's id back.
    let third = db
        .replace_latency_targets(
            1,
            "2026-01-03 00:00:00",
            &[
                lat_input(Some(c), "C2", "192.0.2.3"),
                lat_input(Some(b), "B", "192.0.2.2"),
                lat_input(None, "D", "192.0.2.4"),
            ],
        )
        .await
        .unwrap()
        .unwrap();
    let d = third[2].id;
    assert!(
        d != a && d > c,
        "ids are never reused (got {d}, deleted was {a})"
    );
    assert_eq!(db.list_latency_targets(1).await.unwrap(), third);
}

/// Pointing a kept target at another host, port or kind starts its history
/// over; renaming it or changing its carrier keeps the history.
#[tokio::test]
async fn latency_target_moved_elsewhere_drops_its_history() {
    let db = repo().await;
    let seeded = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[
                lat_input(None, "A", "192.0.2.1"),
                lat_input(None, "B", "192.0.2.2"),
                lat_input(None, "C", "192.0.2.3"),
            ],
        )
        .await
        .unwrap()
        .unwrap();
    let (a, b, c) = (seeded[0].id, seeded[1].id, seeded[2].id);
    let rows: Vec<LatencyMinuteRow> = [a, b, c]
        .iter()
        .map(|id| lat_row(*id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)))
        .collect();
    db.record_latency_minutes("n1", &rows).await.unwrap();

    // A: renamed and re-carriered only. B: new host. C: same host, new port.
    let mut renamed = lat_input(Some(a), "A2", "192.0.2.1");
    renamed.carrier = "unicom".to_string();
    let mut new_port = lat_input(Some(c), "C", "192.0.2.3");
    new_port.port = Some(80);
    db.replace_latency_targets(
        1,
        "2026-01-02 00:00:00",
        &[renamed, lat_input(Some(b), "B", "192.0.2.20"), new_port],
    )
    .await
    .unwrap()
    .unwrap();

    for g in [LatencyGranularity::Minute1, LatencyGranularity::Hour1] {
        let left = db.query_latency_buckets("n1", g, 0, 100_000).await.unwrap();
        assert_eq!(
            left.iter().map(|m| m.target_id).collect::<Vec<_>>(),
            vec![a],
            "only the renamed target keeps its history"
        );
    }
}

/// An input naming an id that does not exist changes nothing at all — not even
/// the deletions the same request would have made.
#[tokio::test]
async fn latency_targets_replace_with_an_unknown_id_changes_nothing() {
    let db = repo().await;
    let seeded = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[lat_input(None, "A", "192.0.2.1")],
        )
        .await
        .unwrap()
        .unwrap();
    let a = seeded[0].id;
    db.record_latency_minutes(
        "n1",
        &[lat_row(a, 36000, 6, 0, 60.0, Some(9.0), Some(11.0))],
    )
    .await
    .unwrap();

    let out = db
        .replace_latency_targets(
            1,
            "2026-01-02 00:00:00",
            &[lat_input(Some(a + 100), "ghost", "192.0.2.9")],
        )
        .await
        .unwrap();
    assert!(out.is_none());
    assert_eq!(
        db.list_latency_targets(1).await.unwrap(),
        seeded,
        "A was not deleted"
    );
    let still = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(still.len(), 1, "A's history was not deleted");
}

/// A minute stored again replaces the stored one, and the hour it falls in is
/// rebuilt from its minutes — a re-sent report must never count twice.
#[tokio::test]
async fn latency_minute_resend_is_idempotent_and_does_not_double_the_hour() {
    let db = repo().await;
    let m0 = lat_row(1, 36000, 6, 0, 60.0, Some(8.0), Some(14.0));
    let m1 = lat_row(1, 36060, 6, 1, 50.0, Some(9.0), Some(20.0));
    db.record_latency_minutes("n1", &[m0.clone(), m1.clone()])
        .await
        .unwrap();

    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!((h.sent, h.lost, h.rtt_sum_ms), (12, 1, 110.0));
    assert_eq!((h.rtt_min_ms, h.rtt_max_ms), (Some(8.0), Some(20.0)));

    // The very same report again, twice: nothing moves.
    for _ in 0..2 {
        db.record_latency_minutes("n1", &[m0.clone(), m1.clone()])
            .await
            .unwrap();
    }
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!((h.sent, h.lost, h.rtt_sum_ms), (12, 1, 110.0));

    // A later report of the same minute with different figures: the newest wins,
    // in the minute row and in the hour (the old figures leave it).
    let m0b = lat_row(1, 36000, 6, 3, 30.0, Some(9.0), Some(11.0));
    db.record_latency_minutes("n1", &[m0b]).await.unwrap();
    let minutes = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 36000, 36120)
        .await
        .unwrap();
    assert_eq!(minutes.len(), 2);
    assert_eq!((minutes[0].lost, minutes[0].rtt_sum_ms), (3, 30.0));
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!((h.sent, h.lost, h.rtt_sum_ms), (12, 4, 80.0));
    assert_eq!((h.rtt_min_ms, h.rtt_max_ms), (Some(9.0), Some(20.0)));

    // Another node's identical minute is its own series.
    db.record_latency_minutes("n2", &[m0]).await.unwrap();
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!(h.sent, 12);
    assert_eq!(lat_hour(&db, "n2", 1, 36000).await.sent, 6);
}

/// A minute row that reports retransmits (`retrans`, their summed round trip).
fn lat_row_rt(
    target_id: i64,
    minute_ts: i64,
    sent: i64,
    lost: i64,
    sum: f64,
    retrans: i64,
    retrans_sum: f64,
) -> LatencyMinuteRow {
    LatencyMinuteRow {
        retrans: Some(retrans),
        retrans_sum_ms: Some(retrans_sum),
        normal_max_ms: None,
        ..lat_row(
            target_id,
            minute_ts,
            sent,
            lost,
            sum,
            Some(9.0),
            Some(1100.0),
        )
    }
}

/// The hour adds up the retransmit figures of the minutes that carry them,
/// counts only those minutes' answered probes as the rate's base, stays NULL
/// when no minute carried them, and a re-sent minute changes nothing twice.
#[tokio::test]
async fn latency_retransmit_figures_roll_up_over_mixed_minutes_and_resend_idempotently() {
    let db = repo().await;
    // hour 36000: one old minute (no figures), two reporting ones
    let old = lat_row(1, 36000, 6, 0, 60.0, Some(9.0), Some(11.0));
    let m1 = lat_row_rt(1, 36060, 6, 1, 1150.0, 1, 1100.0);
    let m2 = lat_row_rt(1, 36120, 6, 0, 60.0, 0, 0.0);
    db.record_latency_minutes("n1", &[old.clone(), m1.clone(), m2.clone()])
        .await
        .unwrap();

    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!((h.retrans, h.retrans_sum_ms), (Some(1), Some(1100.0)));
    // answered probes of the two reporting minutes only: 5 + 6
    assert_eq!(h.retrans_base, Some(11));
    assert_eq!((h.sent, h.lost, h.rtt_sum_ms), (18, 1, 1270.0));

    // the same report again, twice, and the minute re-sent with other figures
    for _ in 0..2 {
        db.record_latency_minutes("n1", &[old.clone(), m1.clone(), m2.clone()])
            .await
            .unwrap();
    }
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!(
        (h.retrans, h.retrans_sum_ms, h.retrans_base),
        (Some(1), Some(1100.0), Some(11))
    );
    let m1b = lat_row_rt(1, 36060, 6, 0, 60.0, 0, 0.0);
    db.record_latency_minutes("n1", &[m1b]).await.unwrap();
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!(
        (h.retrans, h.retrans_sum_ms, h.retrans_base),
        (Some(0), Some(0.0), Some(12))
    );

    // the minute and 5-minute views read the same figures from the minute rows
    let minutes = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 36000, 36180)
        .await
        .unwrap();
    assert_eq!(minutes[0].retrans, None, "the old minute is not reported");
    assert_eq!(minutes[0].retrans_base, None);
    assert_eq!(
        (minutes[2].retrans, minutes[2].retrans_base),
        (Some(0), Some(6))
    );
    let five = db
        .query_latency_buckets("n1", LatencyGranularity::Minute5, 36000, 36300)
        .await
        .unwrap();
    assert_eq!(five.len(), 1);
    assert_eq!((five[0].retrans, five[0].retrans_base), (Some(0), Some(12)));

    // an hour whose minutes are all old stays NULL, not 0
    db.record_latency_minutes(
        "n1",
        &[lat_row(1, 39600, 6, 0, 60.0, Some(9.0), Some(11.0))],
    )
    .await
    .unwrap();
    let h = lat_hour(&db, "n1", 1, 39600).await;
    assert_eq!(
        (h.retrans, h.retrans_sum_ms, h.retrans_base),
        (None, None, None)
    );
    // ... and turns reported when a reporting minute replaces it
    db.record_latency_minutes("n1", &[lat_row_rt(1, 39600, 6, 0, 60.0, 0, 0.0)])
        .await
        .unwrap();
    let h = lat_hour(&db, "n1", 1, 39600).await;
    assert_eq!(
        (h.retrans, h.retrans_sum_ms, h.retrans_base),
        (Some(0), Some(0.0), Some(6))
    );

    // totals (the matrix) and the per-node series carry them too
    let totals = db
        .query_latency_totals(&["n1".to_string()], &[1], true, 36000, 40000)
        .await
        .unwrap();
    assert_eq!(
        (totals[0].retrans, totals[0].retrans_base),
        (Some(0), Some(18))
    );
    let totals = db
        .query_latency_totals(&["n1".to_string()], &[1], false, 36000, 36180)
        .await
        .unwrap();
    assert_eq!(
        (totals[0].retrans, totals[0].retrans_base),
        (Some(0), Some(12))
    );
    let series = db
        .query_latency_target_series(
            &["n1".to_string()],
            1,
            LatencyGranularity::Hour1,
            36000,
            40000,
        )
        .await
        .unwrap();
    assert_eq!(series.len(), 2);
    assert_eq!(series[0].retrans_base, Some(12));

    // the latest-minute read returns the figures
    let latest = db.query_latest_latency("n1", 0).await.unwrap();
    assert_eq!(
        (latest[0].retrans, latest[0].retrans_sum_ms),
        (Some(0), Some(0.0))
    );
}

/// The retransmit-free maximum: an hour takes the largest over its minutes,
/// where a minute from a node that reports no retransmits counts with its plain
/// maximum; a minute whose answers were all retransmits adds nothing; and a
/// re-sent minute replaces its figure instead of piling up.
#[tokio::test]
async fn latency_normal_max_rolls_up_over_mixed_minutes_and_resends_idempotently() {
    let db = repo().await;
    // old node (no retransmit data), a reporting minute (normal 30, one
    // retransmit of 1100), and a reporting minute that was all retransmits
    let old = lat_row(1, 36000, 6, 0, 300.0, Some(40.0), Some(50.0));
    let m1 = LatencyMinuteRow {
        normal_max_ms: Some(30.0),
        ..lat_row_rt(1, 36060, 6, 0, 1250.0, 1, 1100.0)
    };
    let m2 = lat_row_rt(1, 36120, 6, 0, 6600.0, 6, 6600.0);
    let m2 = LatencyMinuteRow {
        rtt_max_ms: Some(1300.0),
        ..m2
    };

    // only the reporting minutes: the all-retransmit one adds nothing
    db.record_latency_minutes("n1", &[m1.clone(), m2.clone()])
        .await
        .unwrap();
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!(h.normal_max_ms, Some(30.0));
    assert_eq!(h.rtt_max_ms, Some(1300.0), "rtt_max keeps every probe");

    // the old minute joins: it counts with its plain maximum (50 > 30)
    db.record_latency_minutes("n1", std::slice::from_ref(&old))
        .await
        .unwrap();
    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!(h.normal_max_ms, Some(50.0));

    // the same report again changes nothing; a re-sent minute replaces its figure
    for _ in 0..2 {
        db.record_latency_minutes("n1", &[old.clone(), m1.clone(), m2.clone()])
            .await
            .unwrap();
    }
    assert_eq!(
        lat_hour(&db, "n1", 1, 36000).await.normal_max_ms,
        Some(50.0)
    );
    let m1b = LatencyMinuteRow {
        normal_max_ms: Some(22.0),
        ..m1.clone()
    };
    let old_b = lat_row_rt(1, 36000, 6, 0, 300.0, 0, 0.0);
    let old_b = LatencyMinuteRow {
        normal_max_ms: Some(18.0),
        ..old_b
    };
    db.record_latency_minutes("n1", &[old_b, m1b])
        .await
        .unwrap();
    assert_eq!(
        lat_hour(&db, "n1", 1, 36000).await.normal_max_ms,
        Some(22.0)
    );

    // 1- and 5-minute buckets follow the same rule from the minute rows
    let five = db
        .query_latency_buckets("n1", LatencyGranularity::Minute5, 36000, 36300)
        .await
        .unwrap();
    assert_eq!(five[0].normal_max_ms, Some(22.0));
    let one = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 36000, 36180)
        .await
        .unwrap();
    assert_eq!(
        one.iter().map(|b| b.normal_max_ms).collect::<Vec<_>>(),
        vec![Some(18.0), Some(22.0), None],
        "the all-retransmit minute has no retransmit-free maximum"
    );

    // an hour of only an all-retransmit minute stays NULL, not 0
    db.record_latency_minutes(
        "n1",
        &[LatencyMinuteRow {
            minute_ts: 39600,
            ..m2.clone()
        }],
    )
    .await
    .unwrap();
    assert_eq!(lat_hour(&db, "n1", 1, 39600).await.normal_max_ms, None);
    // and an hour of old minutes only is its plain maximum
    db.record_latency_minutes(
        "n1",
        &[lat_row(1, 43200, 6, 0, 300.0, Some(40.0), Some(50.0))],
    )
    .await
    .unwrap();
    assert_eq!(
        lat_hour(&db, "n1", 1, 43200).await.normal_max_ms,
        Some(50.0)
    );

    // the per-node series and the latest-minute read carry it too
    let series = db
        .query_latency_target_series(
            &["n1".to_string()],
            1,
            LatencyGranularity::Hour1,
            36000,
            40000,
        )
        .await
        .unwrap();
    assert_eq!(series[0].normal_max_ms, Some(22.0));
    let latest = db.query_latest_latency("n1", 0).await.unwrap();
    assert_eq!(latest[0].normal_max_ms, None);
}

/// The hour keeps the peak and the lost count its average would hide, and a
/// minute that lost everything cannot drag the hour's minimum to nothing.
#[tokio::test]
async fn latency_hour_keeps_peak_and_loss_and_ignores_all_lost_minutes_for_min() {
    let db = repo().await;
    let mut rows: Vec<LatencyMinuteRow> = (0..58)
        .map(|i| lat_row(1, 36000 + i * 60, 6, 0, 60.0, Some(10.0), Some(10.0)))
        .collect();
    rows.push(lat_row(
        1,
        36000 + 58 * 60,
        6,
        0,
        1000.0,
        Some(10.0),
        Some(900.0),
    ));
    rows.push(lat_row(1, 36000 + 59 * 60, 6, 6, 0.0, None, None));
    db.record_latency_minutes("n1", &rows).await.unwrap();

    let h = lat_hour(&db, "n1", 1, 36000).await;
    assert_eq!((h.sent, h.lost), (360, 6));
    assert_eq!(h.rtt_max_ms, Some(900.0), "the spike survives the rollup");
    assert_eq!(
        h.rtt_min_ms,
        Some(10.0),
        "an all-lost minute has no minimum"
    );
    let answered = (h.sent - h.lost) as f64;
    assert!(
        (h.rtt_sum_ms / answered - 4480.0 / 354.0).abs() < 1e-9,
        "mean over answered only"
    );

    // A whole hour of loss: no round trip at all, not a zero one.
    db.record_latency_minutes("n1", &[lat_row(2, 39600, 6, 6, 0.0, None, None)])
        .await
        .unwrap();
    let h = lat_hour(&db, "n1", 2, 39600).await;
    assert_eq!((h.lost, h.rtt_min_ms, h.rtt_max_ms), (6, None, None));
}

/// Five-minute buckets add up their minutes, the series split by target, and
/// the window is `[since, until)`.
#[tokio::test]
async fn latency_buckets_group_five_minutes_and_respect_the_window() {
    let db = repo().await;
    let mut rows = Vec::new();
    for k in 0..6 {
        let m = 3000 + k * 60; // 3000..3300 is one 5-minute bucket, 3300 the next
        rows.push(lat_row(
            1,
            m,
            6,
            0,
            60.0 + k as f64,
            Some(9.0 + k as f64),
            Some(11.0),
        ));
        rows.push(lat_row(2, m, 6, 1, 50.0, Some(20.0), Some(30.0 + k as f64)));
    }
    db.record_latency_minutes("n1", &rows).await.unwrap();

    let five = db
        .query_latency_buckets("n1", LatencyGranularity::Minute5, 3000, 3600)
        .await
        .unwrap();
    assert_eq!(
        five.iter().map(|b| (b.ts, b.target_id)).collect::<Vec<_>>(),
        vec![(3000, 1), (3000, 2), (3300, 1), (3300, 2)]
    );
    assert_eq!((five[0].sent, five[0].lost), (30, 0));
    assert_eq!(five[0].rtt_sum_ms, 60.0 + 61.0 + 62.0 + 63.0 + 64.0);
    assert_eq!(
        (five[0].rtt_min_ms, five[0].rtt_max_ms),
        (Some(9.0), Some(11.0))
    );
    assert_eq!(
        (five[1].sent, five[1].lost, five[1].rtt_max_ms),
        (30, 5, Some(34.0))
    );
    assert_eq!(five[2].sent, 6, "the second bucket holds one minute");

    // 1-minute view: every row; until is exclusive, since inclusive.
    let all = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 3000, 3600)
        .await
        .unwrap();
    assert_eq!(all.len(), 12);
    let windowed = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 3060, 3120)
        .await
        .unwrap();
    assert_eq!(
        windowed.iter().map(|b| b.ts).collect::<Vec<_>>(),
        vec![3060, 3060]
    );
    assert!(db
        .query_latency_buckets("other", LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap()
        .is_empty());
}

/// Each target's newest minute inside the window, and nothing for a node or
/// window without data.
#[tokio::test]
async fn latency_latest_is_the_newest_minute_per_target_in_the_window() {
    let db = repo().await;
    db.record_latency_minutes(
        "n1",
        &[
            lat_row(1, 600, 6, 0, 60.0, Some(9.0), Some(11.0)),
            lat_row(1, 660, 6, 0, 66.0, Some(9.0), Some(12.0)),
            lat_row(1, 720, 6, 6, 0.0, None, None),
            lat_row(2, 100, 6, 0, 60.0, Some(9.0), Some(11.0)),
        ],
    )
    .await
    .unwrap();

    let recent = db.query_latest_latency("n1", 500).await.unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(
        (recent[0].target_id, recent[0].minute_ts, recent[0].lost),
        (1, 720, 6)
    );
    assert_eq!(recent[0].rtt_min_ms, None);

    let wide = db.query_latest_latency("n1", 0).await.unwrap();
    assert_eq!(
        wide.iter()
            .map(|r| (r.target_id, r.minute_ts))
            .collect::<Vec<_>>(),
        vec![(1, 720), (2, 100)]
    );
    assert!(db.query_latest_latency("n2", 0).await.unwrap().is_empty());
}

/// The two tables age out on their own cutoffs, and only past them.
#[tokio::test]
async fn latency_prune_deletes_each_table_by_its_own_cutoff() {
    let db = repo().await;
    db.record_latency_minutes(
        "n1",
        &[
            lat_row(1, 1020, 6, 0, 60.0, Some(9.0), Some(11.0)),
            lat_row(1, 5040, 6, 0, 60.0, Some(9.0), Some(11.0)),
        ],
    )
    .await
    .unwrap();

    // The minute row at 1020 and the hourly row of hour 0 are past their cutoffs.
    let n = db.prune_latency_history(2000, 3600).await.unwrap();
    assert_eq!(n, 2);
    let minutes = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(minutes.iter().map(|b| b.ts).collect::<Vec<_>>(), vec![5040]);
    let hours = db
        .query_latency_buckets("n1", LatencyGranularity::Hour1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(hours.iter().map(|b| b.ts).collect::<Vec<_>>(), vec![3600]);

    // Nothing else is past a cutoff of zero.
    assert_eq!(db.prune_latency_history(0, 0).await.unwrap(), 0);
}

/// One group's targets are its own: another group's list, ids and history are
/// untouched by a replace, an id of another group is as unknown as a deleted
/// one (nothing changes), and the per-group counts follow.
#[tokio::test]
async fn latency_targets_belong_to_one_group_each() {
    let db = repo().await;
    seed_group(&db, 1).await;
    seed_group(&db, 2).await;
    let a = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[lat_input(None, "A", "192.0.2.1")],
        )
        .await
        .unwrap()
        .unwrap();
    let b = db
        .replace_latency_targets(
            2,
            "2026-01-01 00:00:00",
            &[
                lat_input(None, "B1", "192.0.2.2"),
                lat_input(None, "B2", "192.0.2.3"),
            ],
        )
        .await
        .unwrap()
        .unwrap();
    assert!(a.iter().all(|t| t.group_id == 1));
    assert!(b.iter().all(|t| t.group_id == 2));
    assert_eq!(db.list_latency_targets(1).await.unwrap(), a);
    assert_eq!(db.list_latency_targets(2).await.unwrap(), b);
    assert!(db.list_latency_targets(3).await.unwrap().is_empty());
    assert_eq!(
        db.count_latency_targets_by_group().await.unwrap(),
        vec![
            LatencyGroupCount {
                group_id: 1,
                targets: 1
            },
            LatencyGroupCount {
                group_id: 2,
                targets: 2
            },
        ]
    );
    db.record_latency_minutes(
        "n1",
        &[
            lat_row(a[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
            lat_row(b[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
        ],
    )
    .await
    .unwrap();

    // Group 1 naming one of group 2's ids: refused, and not even its own
    // deletion goes through.
    let out = db
        .replace_latency_targets(
            1,
            "2026-01-02 00:00:00",
            &[lat_input(Some(b[0].id), "stolen", "192.0.2.9")],
        )
        .await
        .unwrap();
    assert!(out.is_none());
    assert_eq!(db.list_latency_targets(1).await.unwrap(), a);
    assert_eq!(db.list_latency_targets(2).await.unwrap(), b);

    // Emptying group 1 removes only group 1's targets and their history.
    let out = db
        .replace_latency_targets(1, "2026-01-02 00:00:00", &[])
        .await
        .unwrap()
        .unwrap();
    assert!(out.is_empty());
    assert_eq!(db.list_latency_targets(2).await.unwrap(), b);
    let left = db
        .query_latency_buckets("n1", LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(
        left.iter().map(|m| m.target_id).collect::<Vec<_>>(),
        vec![b[0].id]
    );
    assert_eq!(
        db.count_latency_targets_by_group().await.unwrap(),
        vec![LatencyGroupCount {
            group_id: 2,
            targets: 2
        }]
    );
}

/// Clearing a group's latency history deletes the minute and hourly rows of its
/// targets for every node, reports how many, and touches nothing else: not
/// another group's rows, not the targets.
#[tokio::test]
async fn latency_clear_history_removes_only_one_groups_rows() {
    let db = repo().await;
    seed_group(&db, 1).await;
    seed_group(&db, 2).await;
    let a = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[
                lat_input(None, "A1", "192.0.2.1"),
                lat_input(None, "A2", "192.0.2.2"),
            ],
        )
        .await
        .unwrap()
        .unwrap();
    let b = db
        .replace_latency_targets(
            2,
            "2026-01-01 00:00:00",
            &[lat_input(None, "B", "192.0.2.3")],
        )
        .await
        .unwrap()
        .unwrap();
    // two nodes of group 1 on both of its targets, and one node of group 2
    for node in ["n1", "n2"] {
        db.record_latency_minutes(
            node,
            &[
                lat_row(a[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
                lat_row(a[1].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
            ],
        )
        .await
        .unwrap();
    }
    db.record_latency_minutes(
        "n1",
        &[lat_row(b[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0))],
    )
    .await
    .unwrap();

    // 2 nodes x 2 targets, each one minute row and one hourly row
    assert_eq!(db.clear_latency_history(1).await.unwrap(), 8);
    for g in [LatencyGranularity::Minute1, LatencyGranularity::Hour1] {
        let n1 = db.query_latency_buckets("n1", g, 0, 100_000).await.unwrap();
        assert_eq!(
            n1.iter().map(|x| x.target_id).collect::<Vec<_>>(),
            vec![b[0].id],
            "only the other group's row is left on n1"
        );
        assert!(db
            .query_latency_buckets("n2", g, 0, 100_000)
            .await
            .unwrap()
            .is_empty());
    }
    // the targets stay
    assert_eq!(db.list_latency_targets(1).await.unwrap(), a);
    assert_eq!(db.list_latency_targets(2).await.unwrap(), b);
    // nothing left to clear, and an unknown group has nothing either
    assert_eq!(db.clear_latency_history(1).await.unwrap(), 0);
    assert_eq!(db.clear_latency_history(99).await.unwrap(), 0);
    assert_eq!(db.clear_latency_history(2).await.unwrap(), 2);
}

#[tokio::test]
async fn latency_clear_node_history_drops_only_that_node_and_group() {
    let db = repo().await;
    seed_group(&db, 1).await;
    seed_group(&db, 2).await;
    let a = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[
                lat_input(None, "A1", "192.0.2.1"),
                lat_input(None, "A2", "192.0.2.2"),
            ],
        )
        .await
        .unwrap()
        .unwrap();
    let b = db
        .replace_latency_targets(
            2,
            "2026-01-01 00:00:00",
            &[lat_input(None, "B1", "192.0.2.3")],
        )
        .await
        .unwrap()
        .unwrap();
    for node in ["n1", "n2"] {
        db.record_latency_minutes(
            node,
            &[
                lat_row(a[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
                lat_row(a[1].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
            ],
        )
        .await
        .unwrap();
    }
    db.record_latency_minutes(
        "n1",
        &[lat_row(b[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0))],
    )
    .await
    .unwrap();

    // Clearing n1 in group 1 drops n1's 2 targets x (minute + hourly) = 4 rows,
    // leaving n2 in group 1 and n1's rows in group 2 untouched.
    assert_eq!(db.clear_node_latency_history(1, "n1").await.unwrap(), 4);
    for g in [LatencyGranularity::Minute1, LatencyGranularity::Hour1] {
        let n1 = db.query_latency_buckets("n1", g, 0, 100_000).await.unwrap();
        assert_eq!(
            n1.iter().map(|x| x.target_id).collect::<Vec<_>>(),
            vec![b[0].id],
            "only group 2's row survives on n1"
        );
        let n2 = db.query_latency_buckets("n2", g, 0, 100_000).await.unwrap();
        assert_eq!(
            n2.iter().map(|x| x.target_id).collect::<Vec<_>>(),
            vec![a[0].id, a[1].id],
            "other node in the same group is untouched"
        );
    }
    // targets stay, and repeating or passing unknown group/node deletes 0
    assert_eq!(db.list_latency_targets(1).await.unwrap(), a);
    assert_eq!(db.clear_node_latency_history(1, "n1").await.unwrap(), 0);
    assert_eq!(
        db.clear_node_latency_history(1, "missing").await.unwrap(),
        0
    );
    assert_eq!(db.clear_node_latency_history(99, "n2").await.unwrap(), 0);
}

/// The newest minute a node reported for one target, from the minute table:
/// per node, within the window, only the asked-for nodes and target.
#[tokio::test]
async fn latency_latest_minute_ts_is_per_node_for_one_target() {
    let db = repo().await;
    seed_group(&db, 1).await;
    let a = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[
                lat_input(None, "A1", "192.0.2.1"),
                lat_input(None, "A2", "192.0.2.2"),
            ],
        )
        .await
        .unwrap()
        .unwrap();
    for (node, target, ts) in [
        ("n1", a[0].id, 36000),
        ("n1", a[0].id, 36600),
        ("n1", a[1].id, 37200),
        ("n2", a[0].id, 30000),
    ] {
        db.record_latency_minutes(
            node,
            &[lat_row(target, ts, 6, 0, 60.0, Some(9.0), Some(11.0))],
        )
        .await
        .unwrap();
    }
    let nodes = ["n1".to_string(), "n2".to_string(), "n3".to_string()];
    // each node's newest minute for the target; a node with none is absent
    assert_eq!(
        db.query_latest_minute_ts(&nodes, a[0].id, 0).await.unwrap(),
        vec![("n1".to_string(), 36600), ("n2".to_string(), 30000)]
    );
    // the window starts at since_ts, and only the asked-for nodes count
    assert_eq!(
        db.query_latest_minute_ts(&nodes, a[0].id, 31000)
            .await
            .unwrap(),
        vec![("n1".to_string(), 36600)]
    );
    assert_eq!(
        db.query_latest_minute_ts(&nodes[..1], a[1].id, 0)
            .await
            .unwrap(),
        vec![("n1".to_string(), 37200)]
    );
    assert!(db
        .query_latest_minute_ts(&[], a[0].id, 0)
        .await
        .unwrap()
        .is_empty());
}

/// The comparison queries: totals per node and target over a window, and one
/// target's series per node, from the minute or the hourly table, for the
/// nodes and the target asked for only.
#[tokio::test]
async fn latency_group_queries_total_and_split_by_node() {
    let db = repo().await;
    let rows = |mean: f64, lost: i64| {
        vec![
            lat_row(
                1,
                3000,
                6,
                lost,
                mean * (6 - lost) as f64,
                Some(mean - 1.0),
                Some(mean + 4.0),
            ),
            lat_row(1, 3060, 6, 0, 60.0, Some(9.0), Some(11.0)),
            lat_row(2, 3000, 6, 0, 120.0, Some(19.0), Some(21.0)),
        ]
    };
    db.record_latency_minutes("n1", &rows(10.0, 0))
        .await
        .unwrap();
    db.record_latency_minutes("n2", &rows(30.0, 3))
        .await
        .unwrap();
    db.record_latency_minutes("other", &rows(99.0, 0))
        .await
        .unwrap();
    let nodes = vec!["n1".to_string(), "n2".to_string(), "ghost".to_string()];

    let totals = db
        .query_latency_totals(&nodes, &[1, 2], false, 0, 100_000)
        .await
        .unwrap();
    let key = |t: &LatencyNodeTotal| (t.node_id.clone(), t.target_id);
    assert_eq!(
        totals.iter().map(key).collect::<Vec<_>>(),
        vec![
            ("n1".to_string(), 1),
            ("n1".to_string(), 2),
            ("n2".to_string(), 1),
            ("n2".to_string(), 2)
        ],
        "only the nodes asked for, one row per node and target"
    );
    let n1t1 = &totals[0];
    assert_eq!((n1t1.sent, n1t1.lost, n1t1.rtt_sum_ms), (12, 0, 120.0));
    let n2t1 = &totals[2];
    assert_eq!((n2t1.sent, n2t1.lost, n2t1.rtt_sum_ms), (12, 3, 150.0));

    // only the targets asked for; the window is [since, until)
    let t2 = db
        .query_latency_totals(&nodes, &[2], false, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(t2.len(), 2);
    assert!(t2.iter().all(|t| t.target_id == 2));
    let first_minute = db
        .query_latency_totals(&nodes, &[1], false, 3060, 100_000)
        .await
        .unwrap();
    assert_eq!(first_minute[0].sent, 6, "since is inclusive of 3060 only");
    assert!(db
        .query_latency_totals(&nodes, &[1], false, 0, 3000)
        .await
        .unwrap()
        .is_empty());
    // the hourly table holds the same sums
    let hourly = db
        .query_latency_totals(&nodes, &[1, 2], true, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(hourly.len(), 4);
    assert_eq!(
        (hourly[0].sent, hourly[0].lost, hourly[0].rtt_sum_ms),
        (12, 0, 120.0)
    );
    // nothing to ask about is nothing back
    assert!(db
        .query_latency_totals(&[], &[1], false, 0, 100_000)
        .await
        .unwrap()
        .is_empty());
    assert!(db
        .query_latency_totals(&nodes, &[], false, 0, 100_000)
        .await
        .unwrap()
        .is_empty());

    // one target's series, a line per node, oldest bucket first
    let series = db
        .query_latency_target_series(&nodes, 1, LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(
        series
            .iter()
            .map(|b| (b.ts, b.node_id.as_str()))
            .collect::<Vec<_>>(),
        vec![(3000, "n1"), (3000, "n2"), (3060, "n1"), (3060, "n2")]
    );
    let five = db
        .query_latency_target_series(&nodes, 1, LatencyGranularity::Minute5, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(five.len(), 2, "both minutes fall in one 5-minute bucket");
    let n2 = five.iter().find(|b| b.node_id == "n2").unwrap();
    assert_eq!((n2.sent, n2.lost, n2.rtt_sum_ms), (12, 3, 150.0));
    assert_eq!((n2.rtt_min_ms, n2.rtt_max_ms), (Some(9.0), Some(34.0)));
    let hour = db
        .query_latency_target_series(&nodes, 1, LatencyGranularity::Hour1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(hour.iter().map(|b| b.ts).collect::<Vec<_>>(), vec![0, 0]);
    assert!(db
        .query_latency_target_series(&[], 1, LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap()
        .is_empty());
}

/// Deleting a device group removes its latency targets and their minute and
/// hourly history in the same step; another group's stay.
#[tokio::test]
async fn deleting_a_group_removes_its_latency_targets_and_history() {
    let db = repo().await;
    seed_group(&db, 1).await;
    seed_group(&db, 2).await;
    let a = db
        .replace_latency_targets(
            1,
            "2026-01-01 00:00:00",
            &[lat_input(None, "A", "192.0.2.1")],
        )
        .await
        .unwrap()
        .unwrap();
    let b = db
        .replace_latency_targets(
            2,
            "2026-01-01 00:00:00",
            &[lat_input(None, "B", "192.0.2.2")],
        )
        .await
        .unwrap()
        .unwrap();
    db.record_latency_minutes(
        "n1",
        &[
            lat_row(a[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
            lat_row(b[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0)),
        ],
    )
    .await
    .unwrap();

    // The wrong owner deletes nothing, latency data included.
    let n = db.delete_group(1, &ResourceScope::Owner(77)).await.unwrap();
    assert_eq!(n, 0);
    assert_eq!(db.list_latency_targets(1).await.unwrap().len(), 1);

    let n = db.delete_group(1, &ResourceScope::All).await.unwrap();
    assert_eq!(n, 1);
    assert!(db.list_latency_targets(1).await.unwrap().is_empty());
    assert_eq!(db.list_latency_targets(2).await.unwrap(), b);
    for g in [LatencyGranularity::Minute1, LatencyGranularity::Hour1] {
        let left = db.query_latency_buckets("n1", g, 0, 100_000).await.unwrap();
        assert_eq!(
            left.iter().map(|x| x.target_id).collect::<Vec<_>>(),
            vec![b[0].id],
            "only the surviving group's history is left"
        );
    }
    // A group that was not there changes nothing.
    assert_eq!(db.delete_group(1, &ResourceScope::All).await.unwrap(), 0);
    assert_eq!(db.list_latency_targets(2).await.unwrap(), b);
}

/// Removing a user's account takes their groups' latency targets and history
/// with it (cascade and bulk group delete alike); other users' groups keep
/// theirs.
#[tokio::test]
async fn deleting_a_user_removes_the_latency_data_of_their_groups() {
    let db = repo().await;
    db.insert_user("alice", "h").await.unwrap();
    db.insert_user("bob", "h").await.unwrap();
    let alice = db.find_by_username("alice").await.unwrap().unwrap().id;
    let bob = db.find_by_username("bob").await.unwrap().unwrap().id;
    for (g, uid) in [(1_i64, alice), (2, bob), (3, 1)] {
        seed_group_typed(&db, g, uid, "in").await;
    }
    let mut ids = Vec::new();
    for g in [1_i64, 2, 3] {
        let t = db
            .replace_latency_targets(
                g,
                "2026-01-01 00:00:00",
                &[lat_input(None, "T", "192.0.2.1")],
            )
            .await
            .unwrap()
            .unwrap();
        db.record_latency_minutes(
            &format!("n{g}"),
            &[lat_row(t[0].id, 36000, 6, 0, 60.0, Some(9.0), Some(11.0))],
        )
        .await
        .unwrap();
        ids.push(t[0].id);
    }

    assert_eq!(db.delete_user_cascade(alice).await.unwrap(), 1);
    assert!(db.list_latency_targets(1).await.unwrap().is_empty());
    assert_eq!(db.list_latency_targets(2).await.unwrap().len(), 1, "bob's");
    assert_eq!(
        db.list_latency_targets(3).await.unwrap().len(),
        1,
        "admin's"
    );
    let hours = db
        .query_latency_buckets("n1", LatencyGranularity::Hour1, 0, 100_000)
        .await
        .unwrap();
    assert!(hours.is_empty(), "alice's history went with her group");

    assert_eq!(db.delete_groups_by_uid(bob).await.unwrap(), 1);
    assert!(db.list_latency_targets(2).await.unwrap().is_empty());
    assert_eq!(db.list_latency_targets(3).await.unwrap().len(), 1);
    let left = db
        .query_latency_buckets("n3", LatencyGranularity::Minute1, 0, 100_000)
        .await
        .unwrap();
    assert_eq!(left.len(), 1, "the admin's history is untouched");
}

#[tokio::test]
async fn rule_category_create_and_update() {
    let db = repo().await;
    seed_group(&db, 1).await;

    let id = db
        .create_rule_full(
            "cat-rule",
            1,
            25000,
            "tcp",
            "raw",
            "raw",
            "direct",
            "raw",
            None,
            1,
            None,
            "direct",
            "1.1.1.1",
            80,
            &[relay_shared::protocol::RuleTargetRequest {
                host: "1.1.1.1".into(),
                port: 80,
                enabled: true,
            }],
            "first",
            0,
            0,
            None,
            false,
            &crate::db::repo::RuleProxyProtocol::default(),
            "HK",
        )
        .await
        .unwrap()
        .expect("rule created");

    let r = db
        .find_rule_by_id(id, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.category, "HK");

    // Case-sensitive update.
    db.update_rule_full(
        id,
        &ResourceScope::All,
        &crate::db::repo::RuleUpdate {
            category: Some("hk"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let r = db
        .find_rule_by_id(id, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.category, "hk");

    // Unrelated update preserves category.
    db.update_rule_full(
        id,
        &ResourceScope::All,
        &crate::db::repo::RuleUpdate {
            name: Some("cat-rule-2"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let r = db
        .find_rule_by_id(id, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.name, "cat-rule-2");
    assert_eq!(r.category, "hk");

    // Clear category to empty string (uncategorized).
    db.update_rule_full(
        id,
        &ResourceScope::All,
        &crate::db::repo::RuleUpdate {
            category: Some(""),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let r = db
        .find_rule_by_id(id, &ResourceScope::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.category, "");
}
