//! 每日流量报表：每天 0 点（按配置的 UTC 偏移，默认北京时间 UTC+8）通过
//! Telegram 发送前一天的规则流量消耗记录。
//!
//! 设计要点：
//! - 报表日按配置时区的「本地自然日」计算。`traffic_history.hour_ts` 存的是
//!   UTC 的 `'YYYY-MM-DD HH:00:00'`，所以先把本地 00:00 换算回 UTC 再查。
//! - 状态只有一个 kvs 键 `notify:daily_traffic_last`，记着最后一次处理过的
//!   本地日期（`YYYY-MM-DD`）。调度器每 60 秒检查一次「昨天」是否比它新，
//!   是就生成并发送报表。日期落库（而不是只放内存）保证重启 / 长时间停机
//!   不会丢也不会重复发送：每天最多一条，错过的 0 点在下次启动后补发。
//! - 首次运行（没有存过日期）：只记下基线，不补发；升级/新装不会立刻收到
//!   一条昨天的旧报表。
//! - 关闭状态（开关关闭或没有可用渠道）：只推进日期游标、不发送，之后打开
//!   开关也不会补发之前积压的报表。

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use std::time::Duration;

use crate::api::AppState;
use crate::db::repo::RuleTrafficTotal;
use crate::service::notify::{self, NotifyConfig};

/// 调度器多久检查一次「本地日期是否已经翻篇」。
const TICK: Duration = Duration::from_secs(60);

/// kvs 键：最后处理过的报表日期（`YYYY-MM-DD`，配置时区下的本地日期）。
pub const LAST_REPORT_KEY: &str = "notify:daily_traffic_last";

/// 一条 Telegram 消息里最多列出的规则数；其余规则折叠成一行，避免规则很多时
/// 超出 Telegram 4096 字符的消息上限。
pub const MAX_LISTED_RULES: usize = 30;

/// `now_utc` 时刻应当发送报表的本地日期：配置时区下最近一个已经结束的日子。
///
/// 例如 UTC+8 时区的 2026-12-31 00:00:05（= 2026-12-30 16:00:05 UTC）返回
/// 2026-12-30 —— 也就是刚刚过完的那一天。
pub fn report_day(now_utc: DateTime<Utc>, offset_hours: i64) -> NaiveDate {
    let local = now_utc + ChronoDuration::hours(offset_hours);
    local.date_naive() - ChronoDuration::days(1)
}

/// 报表日 `day`（配置时区的本地日）对应的 UTC `hour_ts` 窗口 `[start, end)`。
/// 两个字符串都是 `'YYYY-MM-DD HH:MM:SS'` UTC，可直接和存储的
/// `'YYYY-MM-DD HH:00:00'` 比较。
pub fn report_window(day: NaiveDate, offset_hours: i64) -> (String, String) {
    let start_local = day.and_hms_opt(0, 0, 0).expect("midnight is valid");
    let start_utc = start_local - ChronoDuration::hours(offset_hours);
    let end_utc = start_utc + ChronoDuration::days(1);
    (
        start_utc.format("%Y-%m-%d %H:%M:%S").to_string(),
        end_utc.format("%Y-%m-%d %H:%M:%S").to_string(),
    )
}

/// 人类可读的字节数（与面板一致的 1024 进制单位）。
pub fn human_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let n = bytes.max(0) as f64;
    if n < 1024.0 {
        return format!("{} B", n as i64);
    }
    let mut v = n;
    let mut i = 0usize;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{:.2} {}", v, UNITS[i])
}

/// 生成某一天的 Telegram 报表文本。
pub fn format_report(day: NaiveDate, rows: &[RuleTrafficTotal]) -> String {
    let mut out = format!("📊 每日流量报表 · {day}\n\n");
    if rows.is_empty() {
        out.push_str("昨日没有规则产生流量。\n");
        return out;
    }
    let total_up: i64 = rows.iter().map(|r| r.real_upload).sum();
    let total_down: i64 = rows.iter().map(|r| r.real_download).sum();
    let total = total_up + total_down;

    for (i, r) in rows.iter().take(MAX_LISTED_RULES).enumerate() {
        out.push_str(&format!(
            "{}. {} (#{})\n   上传 {} / 下载 {} / 合计 {}\n",
            i + 1,
            r.rule_name,
            r.rule_id,
            human_bytes(r.real_upload),
            human_bytes(r.real_download),
            human_bytes(r.real_upload + r.real_download),
        ));
    }
    if rows.len() > MAX_LISTED_RULES {
        out.push_str(&format!(
            "\n…另有 {} 条规则未列出（可在面板流量统计中查看）。\n",
            rows.len() - MAX_LISTED_RULES
        ));
    }
    out.push_str(&format!(
        "\n合计：上传 {} / 下载 {} / 总计 {}\n规则数：{} 条",
        human_bytes(total_up),
        human_bytes(total_down),
        human_bytes(total),
        rows.len(),
    ));
    out
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tracing::info!(
            "daily-traffic: scheduler started (tick {}s)",
            TICK.as_secs()
        );
        loop {
            ticker.tick().await;
            tick(&state, Utc::now()).await;
        }
    });
}

/// 调度器的一次检查。`now` 由参数传入，测试可以不用真的等到半夜。
pub async fn tick(state: &AppState, now: DateTime<Utc>) {
    let raw = state.db.get(notify::NOTIFY_CONFIG_KEY).await.ok().flatten();
    let cfg = NotifyConfig::from_json(raw.as_deref());
    let day = report_day(now, cfg.daily_traffic_utc_offset);
    let day_str = day.format("%Y-%m-%d").to_string();

    let last = state
        .db
        .get(LAST_REPORT_KEY)
        .await
        .ok()
        .flatten()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let Some(last) = last else {
        // 首次运行：只记下基线日期，不发送。
        if let Err(e) = state.db.set(LAST_REPORT_KEY, &day_str).await {
            tracing::warn!("daily-traffic: 记录基线日期失败: {e}");
        }
        return;
    };
    if last == day_str {
        return;
    }

    // 未开启（或没有可用渠道）：推进游标但不发送，避免打开开关后补发积压。
    if !cfg.notify_daily_traffic || !cfg.any_channel_enabled() {
        if let Err(e) = state.db.set(LAST_REPORT_KEY, &day_str).await {
            tracing::warn!("daily-traffic: 更新日期游标失败: {e}");
        }
        return;
    }

    let (from, to) = report_window(day, cfg.daily_traffic_utc_offset);
    let rows = match state.db.query_rule_traffic_totals(&from, &to).await {
        Ok(rows) => rows,
        Err(e) => {
            // 游标不动，下一个 tick 再试。
            tracing::error!("daily-traffic: 查询流量历史失败（稍后重试）: {e}");
            return;
        }
    };
    let text = format_report(day, &rows);
    let report = notify::send_all(&cfg, &text).await;
    match &report.telegram {
        Some(Ok(())) => tracing::info!(
            "daily-traffic: {} 的报表已发送（{} 条规则）",
            day_str,
            rows.len()
        ),
        Some(Err(e)) => tracing::error!("daily-traffic: {} 的报表发送失败: {}", day_str, e),
        None => {}
    }
    notify::record_report(state.db.as_ref(), "daily_traffic", None, &report).await;
    // 无论发送成功与否都把这一天标记为已处理：Telegram 挂了不能每分钟重试一整天
    // （失败会记在通知历史里）。
    if let Err(e) = state.db.set(LAST_REPORT_KEY, &day_str).await {
        tracing::warn!("daily-traffic: 记录已发送日期失败: {e}");
    }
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

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn report_day_is_the_local_day_that_just_ended() {
        // UTC+8：16:00 UTC 正好是本地 00:00，跨日。
        assert_eq!(
            report_day(utc("2026-12-30T15:59:59Z"), 8).to_string(),
            "2026-12-29"
        );
        assert_eq!(
            report_day(utc("2026-12-30T16:00:00Z"), 8).to_string(),
            "2026-12-30"
        );
        // UTC：0 点即翻篇。
        assert_eq!(
            report_day(utc("2026-12-30T00:00:05Z"), 0).to_string(),
            "2026-12-29"
        );
    }

    #[test]
    fn report_window_is_local_midnight_in_utc() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        assert_eq!(
            report_window(day, 8),
            (
                "2026-12-29 16:00:00".to_string(),
                "2026-12-30 16:00:00".to_string()
            )
        );
        assert_eq!(
            report_window(day, 0),
            (
                "2026-12-30 00:00:00".to_string(),
                "2026-12-31 00:00:00".to_string()
            )
        );
        assert_eq!(
            report_window(day, -5),
            (
                "2026-12-30 05:00:00".to_string(),
                "2026-12-31 05:00:00".to_string()
            )
        );
    }

    #[test]
    fn human_bytes_formats_1024_based_units() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.00 KB");
        assert_eq!(human_bytes(1536), "1.50 KB");
        assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
        assert_eq!(human_bytes(-5), "0 B");
    }

    fn row(rule_id: i64, name: &str, up: i64, down: i64) -> RuleTrafficTotal {
        RuleTrafficTotal {
            rule_id,
            rule_name: name.to_string(),
            real_upload: up,
            real_download: down,
            billed_total: up + down,
        }
    }

    #[test]
    fn format_report_lists_rules_and_totals() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let rows = vec![
            row(12, "香港中转", 1024 * 1024, 3 * 1024 * 1024),
            row(15, "日本线路", 512, 1024),
        ];
        let text = format_report(day, &rows);
        assert!(text.contains("2026-12-30"));
        assert!(text.contains("1. 香港中转 (#12)"));
        assert!(text.contains("上传 1.00 MB / 下载 3.00 MB / 合计 4.00 MB"));
        assert!(text.contains("2. 日本线路 (#15)"));
        assert!(text.contains("合计：上传 1.00 MB / 下载 3.00 MB / 总计 4.00 MB"));
        assert!(text.contains("规则数：2 条"));
    }

    #[test]
    fn format_report_says_so_when_there_was_no_traffic() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let text = format_report(day, &[]);
        assert!(text.contains("没有规则产生流量"));
        assert!(!text.contains("合计"));
    }

    #[test]
    fn format_report_caps_the_listed_rules() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let rows: Vec<RuleTrafficTotal> =
            (1..=35).map(|i| row(i, &format!("r{i}"), 100, 0)).collect();
        let text = format_report(day, &rows);
        assert!(text.contains("30. r30 (#30)"));
        assert!(!text.contains("31. r31"));
        assert!(text.contains("另有 5 条规则未列出"));
        assert!(text.contains("规则数：35 条"));
    }

    #[tokio::test]
    async fn first_run_records_baseline_and_disabled_run_only_advances_cursor() {
        let (state, _pool) = test_state().await;
        // 2026-12-30 16:00:05 UTC = 北京时间 2026-12-31 00:00:05 → 报表日 12-30。
        let now = utc("2026-12-30T16:00:05Z");
        tick(&state, now).await;
        assert_eq!(
            state.db.get(LAST_REPORT_KEY).await.unwrap().as_deref(),
            Some("2026-12-30"),
            "first run stores the baseline date"
        );

        // 一天后的 0 点（北京时间 2027-01-01 00:00:05）→ 报表日 12-31。
        // 默认配置是关闭的：只推进游标，不发送、不写通知历史。
        tick(&state, now + ChronoDuration::days(1)).await;
        assert_eq!(
            state.db.get(LAST_REPORT_KEY).await.unwrap().as_deref(),
            Some("2026-12-31")
        );
        let history = state.db.scan_prefix("notify:history:").await.unwrap();
        assert!(history.is_empty(), "disabled report must not be sent");

        // 同一天再跑一次不会重复处理。
        tick(&state, now + ChronoDuration::days(1)).await;
        assert_eq!(
            state.db.get(LAST_REPORT_KEY).await.unwrap().as_deref(),
            Some("2026-12-31")
        );
    }
}
