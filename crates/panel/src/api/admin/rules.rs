use super::err;
use crate::api::middleware::AuthUser;
use crate::api::AppState;
use crate::service::rules::{CreateRuleError, UpdateRuleError};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use relay_shared::models::*;
use relay_shared::protocol::*;

/// Query params for list_rules (v0.4.20).
#[derive(serde::Deserialize, Default)]
pub struct ListRulesQuery {
    /// Admin-only: filter rules by owner. Non-admin is ignored.
    pub owner_uid: Option<i64>,
}

// === Forward Rules ===
pub async fn list_rules(
    user: AuthUser,
    Query(query): Query<ListRulesQuery>,
    State(state): State<AppState>,
) -> Json<ApiResponse<Vec<ForwardRule>>> {
    // v0.4.20: admin can filter rules by owner_uid for user rule management.
    let scope = match (user.admin, query.owner_uid) {
        (true, Some(owner_uid)) => crate::db::repo::ResourceScope::Owner(owner_uid),
        _ => user.resource_scope(),
    };
    match state.db.list_rules(&scope).await {
        Ok(rules) => Json(ApiResponse::success(rules)),
        Err(e) => {
            tracing::error!("list_rules: db error: {}", e);
            Json(err(500, "数据库错误"))
        }
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct ReorderRulesRequest {
    pub ids: Vec<i64>,
}

/// PUT /rules/order — set the display order of the visible rules. Admins may
/// reorder all rules (or one owner's rules with `?owner_uid=`); regular users
/// can only reorder their own rules.
pub async fn reorder_rules(
    user: AuthUser,
    Query(query): Query<ListRulesQuery>,
    State(state): State<AppState>,
    Json(req): Json<ReorderRulesRequest>,
) -> Json<ApiResponse<()>> {
    let scope = match (user.admin, query.owner_uid) {
        (true, Some(owner_uid)) => crate::db::repo::ResourceScope::Owner(owner_uid),
        _ => user.resource_scope(),
    };
    if req.ids.is_empty() {
        return Json(err(400, "规则顺序不能为空"));
    }
    let mut seen = std::collections::HashSet::with_capacity(req.ids.len());
    if req.ids.iter().any(|id| !seen.insert(*id)) {
        return Json(err(400, "规则顺序中包含重复 ID"));
    }
    match state.db.reorder_rules(&scope, &req.ids).await {
        Ok(()) => {
            let names = state
                .db
                .list_rules(&scope)
                .await
                .map(|rules| {
                    rules
                        .iter()
                        .map(|r| r.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" > ")
                })
                .unwrap_or_else(|_| format!("{} 条规则", req.ids.len()));
            crate::service::audit::record(
                &state,
                Some(user.user_id),
                "reorder_rules",
                "rule",
                "-",
                &names,
            )
            .await;
            Json(ApiResponse::success(()))
        }
        Err(crate::db::error::DbError::NotFound) => Json(err(400, "包含不存在或无权限的规则")),
        Err(e) => {
            tracing::error!("reorder_rules: db error: {}", e);
            Json(err(500, "数据库错误"))
        }
    }
}
pub async fn create_rule(
    user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateRuleRequest>,
) -> Json<ApiResponse<()>> {
    // v1.0.4: non-admin users with a RESTRICTED permission group (group set +
    // allow_all_groups=false) can only create rules on authorized device
    // groups. An empty authorized list means "no groups allowed" → deny. Legacy
    // (group_id NULL) and allow-all users skip this and defer to the service
    // layer's normal group validation. A DB error returns 500.
    if !user.admin {
        let restricted = match state.db.is_user_restricted(user.user_id).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("create_rule: restriction lookup failed: {}", e);
                return Json(err(500, "数据库错误"));
            }
        };
        if restricted {
            let allowed = match state.db.authorized_device_group_ids(user.user_id).await {
                Ok(a) => a,
                Err(e) => {
                    tracing::error!("create_rule: authz lookup failed: {}", e);
                    return Json(err(500, "数据库错误"));
                }
            };
            if !allowed.contains(&req.device_group_in) {
                return Json(err(403, "device_group_in 不在您允许的分组列表中"));
            }
        }
    }
    match crate::service::rules::create_rule(state.db.as_ref(), user.user_id, user.admin, &req)
        .await
    {
        Ok(()) => {
            state
                .node_connections
                .send_group(req.device_group_in, r#"{"type":"config_changed"}"#)
                .await;
            Json(ApiResponse::success(()))
        }
        Err(CreateRuleError::BadRequest(msg)) => Json(err(400, msg)),
        Err(CreateRuleError::PortConflict(port)) => Json(err(
            409,
            format!("监听端口 {} 在此入口分组上已被占用", port),
        )),
        // v1.2.12: the authorization re-checked inside the write transaction
        // failed — it was revoked after the check above.
        Err(CreateRuleError::Forbidden) => Json(err(403, "device_group_in 不在您允许的分组列表中")),
        Err(CreateRuleError::Database(e)) => {
            tracing::error!("create_rule: service failed: {}", e);
            Json(err(500, "数据库错误"))
        }
    }
}

pub async fn update_rule(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<UpdateRuleRequest>,
) -> Json<ApiResponse<()>> {
    let scope = user.resource_scope();
    // v1.0.4: restricted non-admin users can only switch to authorized device
    // groups. Legacy/allow-all users skip this. DB error → 500.
    if !user.admin {
        if let Some(dgi) = req.device_group_in {
            let restricted = match state.db.is_user_restricted(user.user_id).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("update_rule: restriction lookup failed: {}", e);
                    return Json(err(500, "数据库错误"));
                }
            };
            if restricted {
                let allowed = match state.db.authorized_device_group_ids(user.user_id).await {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::error!("update_rule: authz lookup failed: {}", e);
                        return Json(err(500, "数据库错误"));
                    }
                };
                if !allowed.contains(&dgi) {
                    return Json(err(
                        403,
                        "device_group_in is not in your allowed device groups",
                    ));
                }
            }
        }
    }
    // v1.0.7: resuming a rule (paused → false) is ALSO gated on authorization.
    // A restricted user whose plan was removed has their rules auto-paused; they
    // must not be able to re-enable a rule pointing at a now-unauthorized group
    // by sending only {paused:false} — the device_group_in check above is
    // skipped when that field is absent. Only needed when not switching groups
    // in the same request (that path is already covered above).
    if !user.admin && req.paused == Some(false) && req.device_group_in.is_none() {
        let restricted = match state.db.is_user_restricted(user.user_id).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("update_rule: restriction lookup failed: {}", e);
                return Json(err(500, "数据库错误"));
            }
        };
        if restricted {
            match state.db.find_rule_by_id(id, &scope).await {
                Ok(Some(rule)) => {
                    let allowed = match state.db.authorized_device_group_ids(user.user_id).await {
                        Ok(a) => a,
                        Err(e) => {
                            tracing::error!("update_rule: authz lookup failed: {}", e);
                            return Json(err(500, "数据库错误"));
                        }
                    };
                    if !allowed.contains(&rule.device_group_in) {
                        return Json(err(403, "无法启动未被授权设备分组下的规则"));
                    }
                }
                Ok(None) => return Json(err(404, "规则不存在")),
                Err(e) => {
                    tracing::error!("update_rule: rule lookup failed: {}", e);
                    return Json(err(500, "数据库错误"));
                }
            }
        }
    }
    let old_group_id = state
        .db
        .find_rule_by_id(id, &scope)
        .await
        .ok()
        .flatten()
        .map(|r| r.device_group_in);
    match crate::service::rules::update_rule(state.db.as_ref(), id, &scope, &req).await {
        Ok(()) => {
            // Categories are UI/organization metadata only and never affect
            // forwarding, so a category-only edit skips nudging nodes.
            if !req.is_category_only() {
                if let Some(old_gid) = old_group_id {
                    state
                        .node_connections
                        .send_group(old_gid, r#"{"type":"config_changed"}"#)
                        .await;
                    if let Some(new_gid) = req.device_group_in.filter(|&g| g != old_gid) {
                        state
                            .node_connections
                            .send_group(new_gid, r#"{"type":"config_changed"}"#)
                            .await;
                    }
                } else {
                    state
                        .node_connections
                        .broadcast_all(r#"{"type":"config_changed"}"#)
                        .await;
                }
            }
            Json(ApiResponse::success(()))
        }
        Err(UpdateRuleError::BadRequest(msg)) => Json(err(400, msg)),
        Err(UpdateRuleError::NotFound) => Json(err(404, "规则不存在")),
        Err(UpdateRuleError::PortConflict) => Json(err(409, "监听端口在此入口分组上已被占用")),
        Err(UpdateRuleError::Forbidden(msg)) => Json(err(403, msg)),
        Err(UpdateRuleError::Internal(msg)) => Json(err(500, msg)),
        Err(UpdateRuleError::Database(e)) => {
            tracing::error!("update_rule {}: service failed: {}", id, e);
            Json(err(500, "数据库错误"))
        }
    }
}

/// POST /api/v1/rules/{id}/reset-traffic — v1.2.15: zero one rule's own
/// traffic counter. Owner-scoped like delete: an admin may reset any rule, a
/// user only their own.
///
/// This is the per-rule statistic only. The owner's quota
/// (`users.traffic_used`) is counted separately, not summed from rules, so
/// billing is untouched; so is the traffic history behind the charts. Zeroing
/// a user's quota stays the admin's "reset traffic" on the user, which also
/// zeroes all of that user's rules. Batch reset is the frontend calling this
/// per rule, like batch pause/resume and restart.
pub async fn reset_rule_traffic(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Json<ApiResponse<()>> {
    let scope = user.resource_scope();
    let rule_name = match state.db.find_rule_by_id(id, &scope).await {
        Ok(Some(r)) => r.name,
        Ok(None) => return Json(err(404, "规则不存在")),
        Err(e) => {
            tracing::error!("reset_rule_traffic {}: find_rule_by_id failed: {}", id, e);
            return Json(err(500, "数据库错误"));
        }
    };
    match state.db.reset_rule_traffic(id, &scope).await {
        Ok(0) => Json(err(404, "规则不存在")),
        Ok(_) => {
            crate::service::audit::record(
                &state,
                Some(user.user_id),
                "reset_rule_traffic",
                "rule",
                id,
                &rule_name,
            )
            .await;
            Json(ApiResponse::success(()))
        }
        Err(e) => {
            tracing::error!("reset_rule_traffic {}: update failed: {}", id, e);
            Json(err(500, "数据库错误"))
        }
    }
}

pub async fn delete_rule(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Json<ApiResponse<()>> {
    let scope = user.resource_scope();
    // Snapshot the name and inbound group before the delete — afterwards there
    // is no row to read them from.
    let (rule_name, rule_group_id) = match state.db.find_rule_by_id(id, &scope).await {
        Ok(Some(r)) => (r.name, Some(r.device_group_in)),
        _ => (String::new(), None),
    };
    // v0.3.6: check rows_affected(). A non-existent rule previously returned
    // success AND broadcast config_changed — a no-op mutation that needlessly
    // triggered a node re-fetch. Now 404 + no broadcast when nothing was deleted.
    match crate::service::groups::delete_rule(state.db.as_ref(), id, &scope).await {
        // v0.3.6: nothing existed at that id. Return 404 and do NOT broadcast
        // config_changed — a no-op delete shouldn't trigger a node re-fetch.
        Ok(false) => Json(err(404, "规则不存在")),
        Ok(true) => {
            tracing::warn!(
                action = "delete_rule",
                rule_id = id,
                actor_id = user.user_id,
                actor_admin = user.admin,
                "destructive op"
            );
            // Recorded for non-admins too: a rule can be deleted by its owner,
            // and "it wasn't an admin" is itself the answer sometimes.
            crate::service::audit::record(
                &state,
                Some(user.user_id),
                "delete_rule",
                "rule",
                id,
                &rule_name,
            )
            .await;
            if let Some(gid) = rule_group_id {
                state
                    .node_connections
                    .send_group(gid, r#"{"type":"config_changed"}"#)
                    .await;
            } else {
                state
                    .node_connections
                    .broadcast_all(r#"{"type":"config_changed"}"#)
                    .await;
            }
            Json(ApiResponse::success(()))
        }
        Err(e) => {
            tracing::error!("delete_rule {}: delete_rule failed: {}", id, e);
            Json(err(500, "数据库错误"))
        }
    }
}

// === v1.6.1: temporary pause (auto-resume) ===

#[derive(Debug, serde::Deserialize)]
pub struct TemporaryPauseRequest {
    /// How many minutes the rule stays paused (1..=43200 = 30 days).
    pub minutes: i64,
}

/// POST /api/v1/rules/{id}/temporary-pause
///
/// Pauses the rule and stores an expiry; the alert-center tick resumes it
/// automatically once the deadline passes.
pub async fn temporary_pause_rule(
    _admin: crate::api::middleware::AdminOnly,
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<TemporaryPauseRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    if !(1..=43_200).contains(&req.minutes) {
        return Json(err(400, "临时暂停时长必须在 1 到 43200 分钟之间"));
    }
    let rule = match state
        .db
        .find_rule_by_id(id, &crate::db::repo::ResourceScope::All)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return Json(err(404, "规则不存在")),
        Err(e) => return Json(err(500, format!("数据库错误：{e}"))),
    };
    let until = chrono::Utc::now() + chrono::Duration::minutes(req.minutes);
    let update = crate::db::repo::RuleUpdate {
        paused: Some(true),
        ..crate::db::repo::RuleUpdate::default()
    };
    if let Err(e) = state
        .db
        .update_rule_full(id, &crate::db::repo::ResourceScope::All, &update)
        .await
    {
        return Json(err(500, format!("暂停规则失败：{e}")));
    }
    if let Err(e) = state
        .db
        .set(
            &crate::service::rule_ops::pause_until_key(id),
            &until.to_rfc3339(),
        )
        .await
    {
        return Json(err(500, format!("保存暂停到期时间失败：{e}")));
    }
    state
        .node_connections
        .send_group(rule.device_group_in, r#"{"type":"config_changed"}"#)
        .await;
    crate::service::audit::record(
        &state,
        Some(_admin.user_id),
        "temporary_pause_rule",
        "rule",
        id,
        &format!(
            "临时暂停规则 {} 分钟（至 {}）",
            req.minutes,
            until.to_rfc3339()
        ),
    )
    .await;
    Json(ApiResponse::success(serde_json::json!({
        "until": until.to_rfc3339(),
        "minutes": req.minutes,
    })))
}

/// DELETE /api/v1/rules/{id}/temporary-pause
///
/// Cancels the pending auto-resume and resumes the rule now (if it is paused).
pub async fn cancel_temporary_pause(
    _admin: crate::api::middleware::AdminOnly,
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Json<ApiResponse<()>> {
    let _ = state
        .db
        .delete(&crate::service::rule_ops::pause_until_key(id))
        .await;
    let rule = match state
        .db
        .find_rule_by_id(id, &crate::db::repo::ResourceScope::All)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return Json(err(404, "规则不存在")),
        Err(e) => return Json(err(500, format!("数据库错误：{e}"))),
    };
    if rule.paused {
        let update = crate::db::repo::RuleUpdate {
            paused: Some(false),
            ..crate::db::repo::RuleUpdate::default()
        };
        if let Err(e) = state
            .db
            .update_rule_full(id, &crate::db::repo::ResourceScope::All, &update)
            .await
        {
            return Json(err(500, format!("恢复规则失败：{e}")));
        }
        state
            .node_connections
            .send_group(rule.device_group_in, r#"{"type":"config_changed"}"#)
            .await;
    }
    crate::service::audit::record(
        &state,
        Some(_admin.user_id),
        "cancel_temporary_pause",
        "rule",
        id,
        "取消临时暂停并恢复规则",
    )
    .await;
    Json(ApiResponse::success(()))
}
