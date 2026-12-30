//! Logical configuration backup, export and restore.
//!
//! The backup is JSON and deliberately excludes login sessions, TOTP state and
//! API-token hashes. Device-group tokens and notification credentials are only
//! included when the operator explicitly chooses to include secrets.

use crate::db::repo::{
    LatencyTargetInput, ProfileScope, ResourceScope, RuleProxyProtocol, RuleUpdate,
};
use crate::db::Repository;
use crate::service::site::{SiteConfig, SITE_CONFIG_KEY};
use crate::service::{groups as group_service, latency, notify, profiles as profile_service};
use relay_shared::models::{DeviceGroup, ForwardRule, TunnelProfile};
use relay_shared::protocol::RuleTargetRequest;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub const BACKUP_SCHEMA_VERSION: u32 = 1;
pub const PRE_RESTORE_SNAPSHOT_KEY: &str = "config:pre_restore";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigBackup {
    pub schema_version: u32,
    pub exported_at: String,
    pub app_version: String,
    pub includes_secrets: bool,
    pub groups: Vec<DeviceGroup>,
    pub profiles: Vec<TunnelProfile>,
    pub rules: Vec<ForwardRule>,
    pub site: Option<SiteConfig>,
    pub notify: Option<notify::NotifyConfig>,
    pub latency: Vec<LatencyBackup>,
    #[serde(default)]
    pub node_traffic_policies: Vec<crate::service::traffic_control::NodeTrafficBackup>,
    pub health_checks: Option<Vec<crate::service::health_check::HealthCheckTarget>>,
}

impl Default for ConfigBackup {
    fn default() -> Self {
        Self {
            schema_version: BACKUP_SCHEMA_VERSION,
            exported_at: String::new(),
            app_version: crate::config::app_version().to_string(),
            includes_secrets: false,
            groups: Vec::new(),
            profiles: Vec::new(),
            rules: Vec::new(),
            site: None,
            notify: None,
            latency: Vec::new(),
            node_traffic_policies: Vec::new(),
            health_checks: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LatencyBackupTarget {
    pub name: String,
    pub carrier: String,
    pub kind: String,
    pub host: String,
    pub port: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LatencyBackup {
    pub group_id: i64,
    pub group_name: String,
    pub interval_secs: u32,
    pub targets: Vec<LatencyBackupTarget>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImportMode {
    Merge,
    Replace,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ImportSummary {
    pub mode: ImportMode,
    pub groups_created: usize,
    pub groups_updated: usize,
    pub profiles_created: usize,
    pub profiles_updated: usize,
    pub rules_created: usize,
    pub rules_updated: usize,
    pub latency_groups_restored: usize,
    pub settings_restored: bool,
}

pub async fn export(db: &dyn Repository, include_secrets: bool) -> Result<ConfigBackup, String> {
    let mut groups = db
        .list_groups(&ResourceScope::All)
        .await
        .map_err(|e| format!("读取设备分组失败：{e}"))?;
    if !include_secrets {
        for g in &mut groups {
            g.token.clear();
        }
    }
    let profiles = db
        .list_profiles(&ProfileScope::All)
        .await
        .map_err(|e| format!("读取隧道配置失败：{e}"))?;
    let rules = db
        .list_rules(&ResourceScope::All)
        .await
        .map_err(|e| format!("读取转发规则失败：{e}"))?;
    let node_traffic_policies = crate::service::traffic_control::export_policies(db).await;
    let site = match db.get(SITE_CONFIG_KEY).await.map_err(|e| e.to_string())? {
        Some(raw) => serde_json::from_str::<SiteConfig>(&raw).ok(),
        None => None,
    };
    let notify = match db
        .get(notify::NOTIFY_CONFIG_KEY)
        .await
        .map_err(|e| e.to_string())?
    {
        Some(raw) => serde_json::from_str::<notify::NotifyConfig>(&raw).ok(),
        None => None,
    }
    .map(|mut cfg| {
        if !include_secrets {
            cfg.telegram_bot_token.clear();
        }
        cfg
    });

    let mut latency_out = Vec::new();
    for group in &groups {
        let cfg = latency::get_config(db, group.id)
            .await
            .map_err(|e| format!("读取延迟监控配置失败：{e}"))?;
        if cfg.targets.is_empty() {
            continue;
        }
        latency_out.push(LatencyBackup {
            group_id: group.id,
            group_name: group.name.clone(),
            interval_secs: cfg.interval_secs,
            targets: cfg
                .targets
                .into_iter()
                .map(|t| LatencyBackupTarget {
                    name: t.name,
                    carrier: t.carrier,
                    kind: t.kind,
                    host: t.host,
                    port: t.port,
                })
                .collect(),
        });
    }

    Ok(ConfigBackup {
        schema_version: BACKUP_SCHEMA_VERSION,
        exported_at: chrono::Utc::now().to_rfc3339(),
        app_version: crate::config::app_version().to_string(),
        includes_secrets: include_secrets,
        groups,
        profiles,
        rules,
        site,
        notify,
        latency: latency_out,
        node_traffic_policies,
        health_checks: Some(crate::service::health_check::load_targets(db).await),
    })
}

fn unique_group_names(groups: &[DeviceGroup]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for g in groups {
        let name = g.name.trim();
        if name.is_empty() {
            return Err("备份中存在名称为空的设备分组".into());
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("备份中的设备分组名称重复：{name}"));
        }
    }
    Ok(())
}

fn rule_targets(rule: &ForwardRule) -> Result<Vec<RuleTargetRequest>, String> {
    let mut targets = Vec::with_capacity(rule.targets.len());
    for t in &rule.targets {
        targets.push(RuleTargetRequest {
            host: t.host.trim().to_string(),
            port: u16::try_from(t.port).map_err(|_| "目标端口超出范围".to_string())?,
            enabled: t.enabled,
        });
    }
    if targets.is_empty() {
        targets.push(RuleTargetRequest {
            host: rule.target_addr.trim().to_string(),
            port: u16::try_from(rule.target_port).map_err(|_| "目标端口超出范围".to_string())?,
            enabled: true,
        });
    }
    for target in &targets {
        if target.host.is_empty() {
            return Err(format!("规则「{}」包含空目标地址", rule.name));
        }
        if target.port == 0 {
            return Err(format!("规则「{}」的目标端口不能为 0", rule.name));
        }
    }
    Ok(targets)
}

fn validate_rule(rule: &ForwardRule) -> Result<(u16, i32, i32, i32, i32), String> {
    let name = rule.name.trim();
    if name.is_empty() {
        return Err("备份中存在名称为空的转发规则".into());
    }
    let port = u16::try_from(rule.listen_port)
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| format!("规则「{name}」的监听端口无效"))?;
    if rule.upload_limit_mbps < 0 || rule.download_limit_mbps < 0 {
        return Err(format!("规则「{name}」的限速不能为负数"));
    }
    if rule.max_connections < 0 || rule.auto_restart_minutes < 0 {
        return Err(format!("规则「{name}」的连接控制不能为负数"));
    }
    Ok((
        port,
        rule.upload_limit_mbps,
        rule.download_limit_mbps,
        rule.max_connections,
        rule.auto_restart_minutes,
    ))
}

fn preflight(backup: &ConfigBackup) -> Result<(), String> {
    unique_group_names(&backup.groups)?;
    let mut group_ids = HashSet::new();
    for g in &backup.groups {
        if g.id <= 0 || !group_ids.insert(g.id) {
            return Err("备份中的设备分组 ID 无效或重复".into());
        }
        if group_service::validate_rate(g.rate).is_none() {
            return Err(format!("分组「{}」的流量倍率超出范围", g.name.trim()));
        }
    }
    let mut profile_ids = HashSet::new();
    for p in &backup.profiles {
        if p.id <= 0 || !profile_ids.insert(p.id) {
            return Err("备份中的隧道配置 ID 无效或重复".into());
        }
        if !p.is_builtin {
            let transport = profile_service::normalize_transport(&p.transport);
            if !profile_service::is_valid_transport(&transport) {
                return Err(format!("隧道配置「{}」的传输类型无效", p.name.trim()));
            }
            if !matches!(p.tls_mode.as_str(), "none" | "terminate" | "passthrough") {
                return Err(format!("隧道配置「{}」的 TLS 模式无效", p.name.trim()));
            }
        }
    }
    for rule in &backup.rules {
        validate_rule(rule)?;
        let _ = rule_targets(rule)?;
        if !group_ids.contains(&rule.device_group_in) {
            return Err(format!(
                "规则「{}」引用了备份中不存在的分组 #{}",
                rule.name.trim(),
                rule.device_group_in
            ));
        }
        if let Some(out) = rule.device_group_out {
            if !group_ids.contains(&out) {
                return Err(format!(
                    "规则「{}」引用了备份中不存在的出口分组 #{out}",
                    rule.name.trim()
                ));
            }
        }
        if let Some(profile_id) = rule.tunnel_profile_id {
            if !profile_ids.contains(&profile_id) {
                return Err(format!(
                    "规则「{}」引用了备份中不存在的隧道配置 #{profile_id}",
                    rule.name.trim()
                ));
            }
        }
    }
    Ok(())
}
pub async fn import(
    db: &dyn Repository,
    actor_id: i64,
    mode: ImportMode,
    backup: &ConfigBackup,
) -> Result<ImportSummary, String> {
    if backup.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(format!(
            "不支持的备份版本 {}（当前仅支持 {}）",
            backup.schema_version, BACKUP_SCHEMA_VERSION
        ));
    }
    preflight(backup)?;

    // Keep a server-side recovery snapshot before touching live configuration.
    if let Ok(snapshot) = export(db, true).await {
        if let Ok(raw) = serde_json::to_string(&snapshot) {
            let _ = db.set(PRE_RESTORE_SNAPSHOT_KEY, &raw).await;
        }
    }

    if mode == ImportMode::Replace {
        let existing_rules = db
            .list_rules(&ResourceScope::All)
            .await
            .map_err(|e| format!("读取现有规则失败：{e}"))?;
        for rule in existing_rules {
            db.delete_rule(rule.id, &ResourceScope::All)
                .await
                .map_err(|e| format!("删除旧规则失败：{e}"))?;
        }
    }

    let mut summary = ImportSummary {
        mode,
        groups_created: 0,
        groups_updated: 0,
        profiles_created: 0,
        profiles_updated: 0,
        rules_created: 0,
        rules_updated: 0,
        latency_groups_restored: 0,
        settings_restored: backup.site.is_some() || backup.notify.is_some(),
    };

    // Groups: match by name, preserving existing group IDs when possible.
    let current_groups = db
        .list_groups(&ResourceScope::All)
        .await
        .map_err(|e| format!("读取现有设备分组失败：{e}"))?;
    let mut groups_by_name: HashMap<String, DeviceGroup> = current_groups
        .iter()
        .cloned()
        .map(|g| (g.name.clone(), g))
        .collect();
    let mut group_map: HashMap<i64, i64> = HashMap::new();
    for group in &backup.groups {
        let name = group.name.trim();
        let rate = group_service::validate_rate(group.rate)
            .ok_or_else(|| format!("分组「{name}」的流量倍率超出范围"))?;
        if let Some(existing) = groups_by_name.get(name).cloned() {
            db.update_group_fields(
                existing.id,
                &ResourceScope::All,
                Some(name),
                Some(group.group_type.trim()),
                Some(group.connect_host.trim()),
                Some(group.port_range.trim()),
                Some(rate),
                Some(group.hidden),
            )
            .await
            .map_err(|e| format!("更新分组「{name}」失败：{e}"))?;
            let wanted_token = group.token.trim();
            if !wanted_token.is_empty() && wanted_token != existing.token {
                match db.find_by_token(wanted_token).await {
                    Ok(Some(other)) if other.id != existing.id => {
                        return Err(format!(
                            "节点令牌冲突：分组「{name}」的令牌已被分组「{}」使用",
                            other.name
                        ));
                    }
                    Ok(_) => {
                        db.update_group_token(existing.id, &ResourceScope::All, wanted_token)
                            .await
                            .map_err(|e| format!("更新分组「{name}」节点令牌失败：{e}"))?;
                    }
                    Err(e) => return Err(format!("检查节点令牌失败：{e}")),
                }
            }
            groups_by_name.insert(name.to_string(), existing);
            summary.groups_updated += 1;
        } else {
            let token = if group.token.trim().is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                group.token.trim().to_string()
            };
            if let Some(other) = db
                .find_by_token(&token)
                .await
                .map_err(|e| format!("检查节点令牌失败：{e}"))?
            {
                return Err(format!(
                    "节点令牌冲突：新分组「{name}」的令牌已被分组「{}」使用",
                    other.name
                ));
            }
            db.insert_group(
                name,
                group.group_type.trim(),
                &token,
                actor_id,
                group.connect_host.trim(),
                group.port_range.trim(),
                rate,
                group.hidden,
            )
            .await
            .map_err(|e| format!("创建分组「{name}」失败：{e}"))?;
            let created = db
                .find_by_token(&token)
                .await
                .map_err(|e| format!("读取新分组失败：{e}"))?
                .ok_or_else(|| format!("创建分组「{name}」后未能读回"))?;
            groups_by_name.insert(name.to_string(), created.clone());
            summary.groups_created += 1;
        }
        let created_id = groups_by_name
            .get(name)
            .map(|g| g.id)
            .ok_or_else(|| "内部分组映射失败".to_string())?;
        group_map.insert(group.id, created_id);
    }
    if !backup.groups.is_empty() {
        let ordered_ids: Vec<i64> = backup
            .groups
            .iter()
            .filter_map(|g| group_map.get(&g.id).copied())
            .collect();
        if !ordered_ids.is_empty() {
            let _ = db.reorder_groups(&ordered_ids).await;
        }
    }

    // Tunnel profiles: builtins are matched to the panel's own builtin rows;
    // custom profiles are matched by name and created/updated as needed.
    let current_profiles = db
        .list_profiles(&ProfileScope::All)
        .await
        .map_err(|e| format!("读取现有隧道配置失败：{e}"))?;
    let mut profiles_by_name: HashMap<String, TunnelProfile> = current_profiles
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect();
    let mut profile_map: HashMap<i64, i64> = HashMap::new();
    for profile in &backup.profiles {
        let name = profile.name.trim();
        if let Some(existing) = profiles_by_name.get(name).cloned() {
            if !profile.is_builtin && !existing.is_builtin {
                profile_service::update_profile(
                    db,
                    existing.id,
                    Some(name),
                    Some(&profile_service::normalize_transport(&profile.transport)),
                    Some(profile.tls_mode.trim()),
                    Some(profile.ws_path.trim()),
                    Some(profile.host_header.trim()),
                    Some(profile.sni.trim()),
                )
                .await
                .map_err(|e| format!("更新隧道配置「{name}」失败：{e:?}"))?;
                summary.profiles_updated += 1;
            }
            profile_map.insert(profile.id, existing.id);
        } else if !profile.is_builtin {
            let created = profile_service::create_profile(
                db,
                name,
                &profile.transport,
                profile.tls_mode.trim(),
                profile.ws_path.trim(),
                profile.host_header.trim(),
                profile.sni.trim(),
                actor_id,
            )
            .await
            .map_err(|e| format!("创建隧道配置「{name}」失败：{e:?}"))?;
            profiles_by_name.insert(name.to_string(), created.clone());
            summary.profiles_created += 1;
            profile_map.insert(profile.id, created.id);
        }
    }

    let existing_rules = db
        .list_rules(&ResourceScope::All)
        .await
        .map_err(|e| format!("读取现有规则失败：{e}"))?;
    let mut rules_by_key: HashMap<(String, i64), i64> = existing_rules
        .into_iter()
        .map(|r| ((r.name.clone(), r.device_group_in), r.id))
        .collect();

    for rule in &backup.rules {
        let (listen_port, upload, download, max_connections, auto_restart) = validate_rule(rule)?;
        let name = rule.name.trim();
        let group_in = *group_map.get(&rule.device_group_in).ok_or_else(|| {
            format!(
                "规则「{name}」引用了备份中不存在的分组 #{}",
                rule.device_group_in
            )
        })?;
        let group_out = rule
            .device_group_out
            .and_then(|id| group_map.get(&id).copied());
        let tunnel_profile_id = match rule.tunnel_profile_id {
            Some(id) => Some(
                *profile_map
                    .get(&id)
                    .ok_or_else(|| format!("规则「{name}」引用了备份中不存在的隧道配置 #{id}"))?,
            ),
            None => None,
        };
        let targets = rule_targets(rule)?;
        let proxy = RuleProxyProtocol {
            send: match rule.proxy_protocol_send.as_str() {
                "v1" | "v2" => rule.proxy_protocol_send.clone(),
                _ => "off".into(),
            },
            accept: rule.proxy_protocol_accept,
            trusted: rule.proxy_protocol_trusted.trim().to_string(),
        };
        let owner_uid = match crate::db::repo::UserRepository::find_by_id(db, rule.uid).await {
            Ok(Some(user)) if !user.banned => user.id,
            _ => actor_id,
        };
        let key = (name.to_string(), group_in);
        if let Some(rule_id) = rules_by_key.get(&key).copied() {
            let update = RuleUpdate {
                name: Some(name),
                listen_port: Some(i32::from(listen_port)),
                protocol: Some(rule.protocol.as_str()),
                public_transport: Some(rule.public_transport.as_str()),
                node_transport: Some(rule.node_transport.as_str()),
                entry_transport: Some(rule.public_transport.as_str()),
                route_mode: Some(rule.route_mode.as_str()),
                ws_path: Some(rule.ws_path.as_deref()),
                device_group_in: Some(group_in),
                device_group_out: Some(group_out),
                forward_mode: Some(rule.forward_mode.as_str()),
                target_addr: Some(rule.target_addr.as_str()),
                target_port: Some(rule.target_port),
                paused: Some(rule.paused),
                targets: Some(&targets),
                load_balance_strategy: Some(rule.load_balance_strategy.as_str()),
                upload_limit_mbps: Some(upload),
                download_limit_mbps: Some(download),
                max_connections: Some(max_connections),
                auto_restart_minutes: Some(auto_restart),
                tunnel_profile_id: Some(tunnel_profile_id),
                proxy_protocol_send: Some(proxy.send.as_str()),
                proxy_protocol_accept: Some(proxy.accept),
                proxy_protocol_trusted: Some(proxy.trusted.as_str()),
                category: Some(rule.category.as_str()),
                check_owner_authorization: false,
            };
            db.update_rule_full(rule_id, &ResourceScope::All, &update)
                .await
                .map_err(|e| format!("更新规则「{name}」失败：{e}"))?;
            summary.rules_updated += 1;
        } else {
            let new_id = db
                .create_rule_full(
                    name,
                    owner_uid,
                    i32::from(listen_port),
                    rule.protocol.as_str(),
                    rule.public_transport.as_str(),
                    rule.node_transport.as_str(),
                    rule.route_mode.as_str(),
                    rule.public_transport.as_str(),
                    rule.ws_path.as_deref(),
                    group_in,
                    group_out,
                    rule.forward_mode.as_str(),
                    rule.target_addr.as_str(),
                    rule.target_port,
                    &targets,
                    rule.load_balance_strategy.as_str(),
                    upload,
                    download,
                    tunnel_profile_id,
                    false,
                    &proxy,
                    rule.category.as_str(),
                )
                .await
                .map_err(|e| format!("创建规则「{name}」失败：{e}"))?
                .ok_or_else(|| format!("当前管理员规则配额不足，无法恢复规则「{name}」"))?;
            let update = RuleUpdate {
                paused: Some(rule.paused),
                max_connections: Some(max_connections),
                auto_restart_minutes: Some(auto_restart),
                ..RuleUpdate::default()
            };
            db.update_rule_full(new_id, &ResourceScope::All, &update)
                .await
                .map_err(|e| format!("设置规则「{name}」状态失败：{e}"))?;
            rules_by_key.insert(key, new_id);
            summary.rules_created += 1;
        }
    }

    for entry in &backup.node_traffic_policies {
        let normalized = entry
            .policy
            .clone()
            .normalized()
            .map_err(|e| format!("恢复节点流量控制策略失败：{e}"))?;
        crate::service::traffic_control::save_policy(
            db,
            entry.group_id,
            &entry.node_id,
            &normalized,
        )
        .await
        .map_err(|e| format!("保存节点流量控制策略失败：{e}"))?;
    }
    if let Some(targets) = &backup.health_checks {
        let normalized = crate::service::health_check::normalize_targets(targets)
            .map_err(|e| format!("恢复健康检查配置失败：{e}"))?;
        crate::service::health_check::save_targets(db, &normalized)
            .await
            .map_err(|e| format!("保存健康检查配置失败：{e}"))?;
    }
    if let Some(site) = &backup.site {
        let sanitized = site.sanitized();
        let raw = serde_json::to_string(&sanitized).map_err(|e| e.to_string())?;
        db.set(SITE_CONFIG_KEY, &raw)
            .await
            .map_err(|e| format!("恢复站点设置失败：{e}"))?;
    }

    if let Some(notify) = &backup.notify {
        let mut cfg = notify.clone();
        if cfg.telegram_bot_token.is_empty() {
            // A backup exported without secrets must not wipe an existing token.
            let existing = db
                .get(notify::NOTIFY_CONFIG_KEY)
                .await
                .ok()
                .flatten()
                .map(|raw| notify::NotifyConfig::from_json(Some(&raw)))
                .unwrap_or_default();
            cfg.telegram_bot_token = existing.telegram_bot_token;
        }
        let raw = serde_json::to_string(&cfg).map_err(|e| e.to_string())?;
        db.set(notify::NOTIFY_CONFIG_KEY, &raw)
            .await
            .map_err(|e| format!("恢复通知设置失败：{e}"))?;
    }

    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    for item in &backup.latency {
        let Some(group_id) = group_map
            .get(&item.group_id)
            .copied()
            .or_else(|| groups_by_name.get(&item.group_name).map(|g| g.id))
        else {
            continue;
        };
        latency::set_interval(db, group_id, item.interval_secs)
            .await
            .map_err(|e| format!("恢复延迟监控间隔失败：{e}"))?;
        let inputs: Vec<LatencyTargetInput> = item
            .targets
            .iter()
            .map(|t| LatencyTargetInput {
                id: None,
                name: t.name.trim().to_string(),
                carrier: t.carrier.clone(),
                kind: t.kind.clone(),
                host: t.host.trim().to_string(),
                port: t.port,
            })
            .collect();
        db.replace_latency_targets(group_id, &now, &inputs)
            .await
            .map_err(|e| format!("恢复延迟监控目标失败：{e}"))?;
        summary.latency_groups_restored += 1;
    }

    Ok(summary)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repo::{GroupRepository, RuleRepository};
    use crate::db::schema::SCHEMA_SQL;
    use crate::db::sqlite_repo::SqliteRepository;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn test_db() -> SqliteRepository {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(SCHEMA_SQL).execute(&pool).await.unwrap();
        SqliteRepository::new(pool)
    }

    #[tokio::test]
    async fn export_hides_tokens_unless_requested() {
        let db = test_db().await;
        db.insert_group(
            "线路A",
            "in",
            "node-secret",
            1,
            "127.0.0.1",
            "10000-20000",
            1.0,
            false,
        )
        .await
        .unwrap();
        let public = export(&db, false).await.unwrap();
        assert_eq!(public.groups[0].token, "");
        let private = export(&db, true).await.unwrap();
        assert_eq!(private.groups[0].token, "node-secret");
    }

    #[tokio::test]
    async fn import_restores_rules_and_targets_by_group_name() {
        let db = test_db().await;
        db.insert_group(
            "线路A",
            "in",
            "node-secret",
            1,
            "127.0.0.1",
            "10000-20000",
            1.0,
            false,
        )
        .await
        .unwrap();
        let group = db.find_by_token("node-secret").await.unwrap().unwrap();
        let targets = vec![RuleTargetRequest {
            host: "example.com".into(),
            port: 443,
            enabled: true,
        }];
        let rule_id = db
            .create_rule_full(
                "测试规则",
                1,
                20001,
                "tcp",
                "raw",
                "raw",
                "direct",
                "raw",
                None,
                group.id,
                None,
                "direct",
                "example.com",
                443,
                &targets,
                "first",
                0,
                0,
                None,
                false,
                &RuleProxyProtocol::default(),
                "测试",
            )
            .await
            .unwrap()
            .unwrap();
        let backup = export(&db, true).await.unwrap();
        assert_eq!(backup.rules.len(), 1);
        db.delete_rule(rule_id, &ResourceScope::All).await.unwrap();
        assert!(db.list_rules(&ResourceScope::All).await.unwrap().is_empty());

        let summary = import(&db, 1, ImportMode::Merge, &backup).await.unwrap();
        assert_eq!(summary.rules_created, 1);
        let rules = db.list_rules(&ResourceScope::All).await.unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name, "测试规则");
        assert_eq!(rules[0].targets.len(), 1);
        assert_eq!(rules[0].targets[0].host, "example.com");
    }

    #[tokio::test]
    async fn invalid_backup_is_rejected_before_changes() {
        let db = test_db().await;
        let bad = ConfigBackup {
            schema_version: 999,
            ..ConfigBackup::default()
        };
        assert!(import(&db, 1, ImportMode::Merge, &bad).await.is_err());
    }
}
