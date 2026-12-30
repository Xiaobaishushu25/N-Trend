//! SQLite connection and schema migration.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, Schema, SqlxSqliteConnector, Statement,
};
use tracing::{info, warn};

pub mod cache_revisions;
pub mod continuation;
pub mod energy_regime;
pub mod entities;
pub mod outbox;
pub mod repo;
pub mod retracement_shadow;
pub mod scan_jobs;
pub mod actual;
pub mod instrument_specs;
pub mod zone;

pub async fn connect(path: &Path) -> Result<DatabaseConnection> {
    let is_memory = path.to_string_lossy() == ":memory:";
    let connect_opts = if is_memory {
        sea_orm::sqlx::sqlite::SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| anyhow!("SQLite 连接配置解析失败: {e}"))?
    } else {
        let path_str = path.to_string_lossy().replace('\\', "/");
        sea_orm::sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite://{path_str}"))
            .map_err(|e| anyhow!("SQLite 连接配置解析失败: {e}"))?
            .create_if_missing(true)
            .journal_mode(sea_orm::sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sea_orm::sqlx::sqlite::SqliteSynchronous::Normal)
    }
    .busy_timeout(Duration::from_millis(15000))
    .foreign_keys(true);

    let pool = sea_orm::sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(if is_memory { 1 } else { 8 })
        .acquire_timeout(Duration::from_secs(30))
        .acquire_slow_threshold(Duration::from_millis(500))
        .connect_with(connect_opts)
        .await
        .map_err(|e| anyhow!("连接 SQLite 失败 ({:?}): {e}", path))?;

    let db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool);
    migrate_with_path(&db, Some(path)).await?;
    // Let SQLite refresh only statistics it considers stale. This is bounded
    // and safe to run at every start, unlike a full ANALYZE on the trading DB.
    if let Err(error) = db.execute_unprepared("PRAGMA optimize").await {
        warn!(%error, "SQLite 自动优化失败，继续启动");
    }
    Ok(db)
}

/// A small read-only pool for interactive charts. Background writers cannot
/// take these connections while they wait on SQLite's writer lock.
pub async fn connect_chart_reader(path: &Path) -> Result<DatabaseConnection> {
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .acquire_slow_threshold(Duration::from_millis(250))
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .read_only(true)
                .busy_timeout(Duration::from_secs(2)),
        )
        .await
        .with_context(|| format!("连接图表只读库失败 ({})", path.display()))?;
    Ok(SqlxSqliteConnector::from_sqlx_sqlite_pool(pool))
}

/// A bounded read/write pool for review jobs. It intentionally shares the WAL
/// file but not the latency-sensitive connection budget used by trading and
/// market ingestion.
pub async fn connect_review_pool(path: &Path) -> Result<DatabaseConnection> {
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .acquire_slow_threshold(Duration::from_millis(500))
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .journal_mode(sea_orm::sqlx::sqlite::SqliteJournalMode::Wal)
                .synchronous(sea_orm::sqlx::sqlite::SqliteSynchronous::Normal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(15)),
        )
        .await
        .with_context(|| format!("连接复盘隔离池失败 ({})", path.display()))?;
    Ok(SqlxSqliteConnector::from_sqlx_sqlite_pool(pool))
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use sea_orm::TransactionTrait;

    #[tokio::test]
    async fn chart_pool_can_read_when_shared_pool_is_fully_leased() {
        let path =
            std::env::temp_dir().join(format!("ntrend-chart-{}.sqlite", uuid::Uuid::new_v4()));
        let primary = connect(&path).await.unwrap();
        primary
            .execute_unprepared(
                "CREATE TABLE chart_pool_probe(n INTEGER); INSERT INTO chart_pool_probe VALUES(1)",
            )
            .await
            .unwrap();
        let chart = connect_chart_reader(&path).await.unwrap();
        let pool = primary.get_sqlite_connection_pool();
        let mut leases = Vec::new();
        for _ in 0..8 {
            leases.push(pool.acquire().await.unwrap());
        }
        let row = tokio::time::timeout(
            Duration::from_secs(1),
            chart.query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT n FROM chart_pool_probe",
            )),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(row.try_get::<i64>("", "n").unwrap(), 1);
        assert!(chart
            .execute_unprepared("UPDATE chart_pool_probe SET n=2")
            .await
            .is_err());
        drop(leases);
        chart.get_sqlite_connection_pool().close().await;
        pool.close().await;
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn file_read_does_not_wait_for_an_uncommitted_writer() {
        let path =
            std::env::temp_dir().join(format!("ntrend-reader-{}.sqlite", uuid::Uuid::new_v4()));
        let db = connect(&path).await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE snapshot_probe (n INTEGER); INSERT INTO snapshot_probe VALUES (1)",
        )
        .await
        .unwrap();
        let writer = db.begin().await.unwrap();
        writer
            .execute_unprepared("UPDATE snapshot_probe SET n=2")
            .await
            .unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            db.query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT n FROM snapshot_probe".to_string(),
            )),
        )
        .await;
        writer.rollback().await.unwrap();
        let row = result
            .expect("a chart reader must not queue behind the writer")
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<i64>("", "n").unwrap(), 1);
        db.close().await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn pragmas_are_set_on_pool_connections() {
        let path =
            std::env::temp_dir().join(format!("ntrend-pragma-{}.sqlite", uuid::Uuid::new_v4()));
        let db = connect(&path).await.unwrap();

        let conn1 = db.begin().await.unwrap();
        let row1 = conn1
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA busy_timeout;".to_string(),
            ))
            .await
            .unwrap()
            .unwrap();
        let timeout1: i64 = row1.try_get("", "timeout").unwrap();
        let row1_fk = conn1
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA foreign_keys;".to_string(),
            ))
            .await
            .unwrap()
            .unwrap();
        let fk1: i64 = row1_fk.try_get("", "foreign_keys").unwrap();

        let conn2 = db.begin().await.unwrap();
        let row2 = conn2
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA busy_timeout;".to_string(),
            ))
            .await
            .unwrap()
            .unwrap();
        let timeout2: i64 = row2.try_get("", "timeout").unwrap();
        let row2_fk = conn2
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA foreign_keys;".to_string(),
            ))
            .await
            .unwrap()
            .unwrap();
        let fk2: i64 = row2_fk.try_get("", "foreign_keys").unwrap();

        assert_eq!(timeout1, 15000);
        assert_eq!(timeout2, 15000);
        assert_eq!(fk1, 1);
        assert_eq!(fk2, 1);
        conn1.rollback().await.unwrap();
        conn2.rollback().await.unwrap();
        db.close().await.unwrap();
        let _ = std::fs::remove_file(path);
    }
}

pub async fn migrate(db: &DatabaseConnection) -> Result<()> {
    migrate_with_path(db, None).await
}

pub async fn migrate_with_path(db: &DatabaseConnection, path: Option<&Path>) -> Result<()> {
    let schema = Schema::new(DbBackend::Sqlite);
    let tables = [
        schema
            .create_table_from_entity(entities::symbols::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::klines::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::settings::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::groups::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::symbol_groups::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::rollovers::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::signal_annotations::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::signal_decisions::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::preclose_signals::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::preclose_candidates::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::manual_levels::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::manual_level_events::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::devices::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::notification_history::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::sync_revisions::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::idempotency_requests::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::server_settings::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::fee_schedules::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::holiday_calendars::Entity)
            .if_not_exists()
            .to_owned(),
    ];
    let backend = db.get_database_backend();
    db.execute_unprepared("DROP TABLE IF EXISTS manual_box_events")
        .await
        .context("删除旧手工箱体事件表失败")?;
    db.execute_unprepared("DROP TABLE IF EXISTS manual_boxes")
        .await
        .context("删除旧手工箱体表失败")?;
    for table in tables {
        let stmt = backend.build(&table);
        db.execute(stmt).await.context("创建数据表失败")?;
    }
    for scope in [
        "symbols",
        "groups",
        "manual_levels",
        "signals",
        "settings",
        "notifications",
    ] {
        let _ = db.execute_unprepared(&format!(
            "INSERT OR IGNORE INTO sync_revisions (scope, revision, updated_at) VALUES ('{scope}', 1, datetime('now', 'localtime'))"
        )).await;
    }
    db.execute_unprepared(
        "UPDATE manual_levels SET zone_low = ROUND(zone_low, 2), zone_high = ROUND(zone_high, 2)",
    )
    .await
    .context("归一化关键区域精度失败")?;
    ensure_column(
        db,
        "manual_levels",
        "role_override",
        "TEXT NOT NULL DEFAULT 'auto'",
    )
    .await?;
    ensure_column(db, "symbols", "sort_index", "BIGINT NOT NULL DEFAULT 0").await?;
    ensure_column(db, "symbols", "tick_size", "REAL NOT NULL DEFAULT 0.0").await?;
    ensure_column(db, "symbols", "is_followed", "BOOLEAN NOT NULL DEFAULT 0").await?;
    ensure_column(db, "notification_history", "preclose_json", "TEXT").await?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_signal_annotations_event_id \
         ON signal_annotations(event_id)",
    )
    .await
    .context("创建批注索引失败")?;
    db.execute_unprepared(
        "CREATE UNIQUE INDEX IF NOT EXISTS uniq_preclose_symbol_close_event \
         ON preclose_signals(symbol, session_close_ts, parent_event_id)",
    )
    .await
    .context("创建收盘前预检测唯一索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_preclose_state_close \
         ON preclose_signals(state, session_close_ts)",
    )
    .await
    .context("创建收盘前预检测状态索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_preclose_signals_emitted \
         ON preclose_signals(emitted_at)",
    )
    .await
    .context("创建收盘前预检测生成时间索引失败")?;
    db.execute_unprepared(
        "CREATE UNIQUE INDEX IF NOT EXISTS uniq_preclose_candidate_key \
         ON preclose_candidates(symbol, direction, warning_ts, session_close_ts)",
    )
    .await
    .context("创建临时未收盘候选唯一索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_preclose_candidate_state_close \
         ON preclose_candidates(state, session_close_ts)",
    )
    .await
    .context("创建临时未收盘候选状态索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_preclose_candidates_emitted \
         ON preclose_candidates(emitted_at)",
    )
    .await
    .context("创建临时未收盘候选生成时间索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_manual_levels_symbol_tf \
         ON manual_levels(symbol, timeframe, status)",
    )
    .await
    .context("创建关键区域索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_manual_level_events_level_created \
         ON manual_level_events(level_id, created_at)",
    )
    .await
    .context("创建关键区域事件索引失败")?;
    db.execute_unprepared(
        "CREATE UNIQUE INDEX IF NOT EXISTS uniq_manual_level_event \
         ON manual_level_events(level_id, event_type, COALESCE(bar_ts, ''))",
    )
    .await
    .context("创建关键区域事件去重索引失败")?;

    migrate_legacy_signal_tables(db, path).await?;
    migrate_pattern_event_unique(db).await?;
    retracement_shadow::ensure(db).await?;
    energy_regime::ensure(db).await?;
    create_finality_tables(db).await?;
    outbox::ensure(db).await?;
    scan_jobs::ensure(db).await?;
    zone::ensure(db).await?;
    // Triggers capture writes from any connection; hot-path reads use in-process epochs.
    cache_revisions::ensure(db).await?;
    actual::ensure(db).await?;
    instrument_specs::ensure(db).await?;
    create_v2_tables(db).await?;
    crate::quality::store::ensure(db).await?;
    crate::review::store::ensure(db).await?;
    continuation::ensure(db).await?;
    db.execute_unprepared(
        "DELETE FROM signal_snapshots WHERE event_id NOT IN (SELECT id FROM pattern_events)",
    )
    .await
    .ok();
    info!("数据库表结构已就绪");
    Ok(())
}

/// 老库清理：将 scans/signals/signal_outcomes 备份后删除，并创建新的 pattern_events 表。
/// 幂等：已写入 schema_migrated=2 标记后不再重复备份/删除。
async fn migrate_legacy_signal_tables(db: &DatabaseConnection, path: Option<&Path>) -> Result<()> {
    let migrated = db
        .query_one(Statement::from_string(
            db.get_database_backend(),
            "SELECT 1 AS x FROM settings WHERE key = 'schema_migrated' AND value IN ('2', '3')",
        ))
        .await
        .ok()
        .flatten()
        .is_some();
    if migrated {
        create_pattern_events(db).await?;
        return Ok(());
    }

    let legacy = db
        .query_one(Statement::from_string(
            db.get_database_backend(),
            "SELECT name FROM sqlite_master WHERE type='table' AND name='signals'",
        ))
        .await
        .ok()
        .flatten()
        .is_some();
    if !legacy {
        create_pattern_events(db).await?;
        mark_migrated(db).await?;
        return Ok(());
    }

    backup_database(db, path).await?;
    for table in ["signal_outcomes", "signals", "scans"] {
        db.execute_unprepared(&format!("DROP TABLE IF EXISTS {table}"))
            .await
            .with_context(|| format!("删除旧表 {table} 失败"))?;
    }
    create_pattern_events(db).await?;
    mark_migrated(db).await?;
    info!("旧信号表已备份并清理，pattern_events 已创建");
    Ok(())
}

async fn create_pattern_events(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        r#"
        CREATE TABLE IF NOT EXISTS pattern_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            symbol TEXT NOT NULL,
            direction TEXT NOT NULL,
            grade TEXT NOT NULL,
            level TEXT NOT NULL DEFAULT '',
            s0_ts TEXT NOT NULL,
            s0_price REAL NOT NULL,
            s1_ts TEXT NOT NULL,
            s1_price REAL NOT NULL,
            s2_ts TEXT NOT NULL,
            s2_price REAL NOT NULL,
            a_move REAL NOT NULL DEFAULT 0,
            b_move REAL NOT NULL DEFAULT 0,
            a_bars INTEGER NOT NULL DEFAULT 0,
            b_bars INTEGER NOT NULL DEFAULT 0,
            retracement REAL NOT NULL DEFAULT 0,
            warning_ts TEXT NOT NULL,
            detected_at TEXT NOT NULL,
            warning_kind TEXT NOT NULL,
            entry_score REAL NOT NULL,
            entry_score_dims TEXT NOT NULL DEFAULT '{}',
            entry REAL NOT NULL,
            stop REAL NOT NULL,
            target REAL NOT NULL,
            risk REAL NOT NULL,
            rr REAL NOT NULL,
            state TEXT NOT NULL,
            last_advance_ts TEXT,
            trigger_ts TEXT,
            trigger_bar_ts TEXT,
            trigger_price REAL,
            trigger_score REAL,
            trigger_volume_ratio REAL,
            overshoot_r REAL,
            hold_score REAL,
            hold_score_history TEXT NOT NULL DEFAULT '[]',
            outcome TEXT,
            exit_reason TEXT,
            exit_ts TEXT,
            exit_price REAL,
            r_multiple REAL,
            mfe_r REAL,
            mae_r REAL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )
        "#,
    )
    .await
    .context("创建 pattern_events 表失败")?;
    for (name, cols) in [
        (
            "idx_pattern_events_symbol_state",
            "(symbol, direction, state)",
        ),
        ("idx_pattern_events_warning_ts", "(warning_ts)"),
        ("idx_pattern_events_entry_score", "(entry_score)"),
        (
            "idx_pattern_events_pending_entry",
            "(state, trigger_ts, id)",
        ),
    ] {
        db.execute_unprepared(&format!(
            "CREATE INDEX IF NOT EXISTS {name} ON pattern_events {cols}"
        ))
        .await
        .with_context(|| format!("创建索引 {name} 失败"))?;
    }
    ensure_column(db, "pattern_events", "level", "TEXT NOT NULL DEFAULT ''").await?;
    ensure_column(db, "pattern_events", "last_advance_ts", "TEXT").await?;
    for (column, ddl) in [
        ("a_move", "REAL NOT NULL DEFAULT 0"),
        ("b_move", "REAL NOT NULL DEFAULT 0"),
        ("a_bars", "INTEGER NOT NULL DEFAULT 0"),
        ("b_bars", "INTEGER NOT NULL DEFAULT 0"),
        ("retracement", "REAL NOT NULL DEFAULT 0"),
    ] {
        ensure_column(db, "pattern_events", column, ddl).await?;
    }
    Ok(())
}

/// 清理 pattern_events 里同一根预警K线的重复记录，并加唯一索引兜底。
/// 幂等：已写入 schema_migrated=3 标记后不再重复清理。
async fn migrate_pattern_event_unique(db: &DatabaseConnection) -> Result<()> {
    let migrated = db
        .query_one(Statement::from_string(
            db.get_database_backend(),
            "SELECT 1 AS x FROM settings WHERE key = 'schema_migrated' AND value = '3'",
        ))
        .await
        .ok()
        .flatten()
        .is_some();
    if migrated {
        return Ok(());
    }

    db.execute_unprepared(
        "DELETE FROM pattern_events WHERE id NOT IN \
         (SELECT MIN(id) FROM pattern_events GROUP BY symbol, direction, warning_ts)",
    )
    .await
    .context("清理重复信号事件失败")?;
    db.execute_unprepared(
        "CREATE UNIQUE INDEX IF NOT EXISTS uniq_pattern_events_symbol_direction_warning_ts \
         ON pattern_events (symbol, direction, warning_ts)",
    )
    .await
    .context("创建信号事件唯一索引失败")?;
    db.execute_unprepared(
        "INSERT INTO settings(key, value) VALUES('schema_migrated', '3') \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .await
    .context("写入 schema_migrated=3 标记失败")?;
    info!("pattern_events 重复记录已清理并加唯一索引");
    Ok(())
}

async fn mark_migrated(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        "INSERT INTO settings(key, value) VALUES('schema_migrated', '2') \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .await
    .context("写入 schema_migrated 标记失败")?;
    Ok(())
}

async fn create_finality_tables(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        r#"
        CREATE TABLE IF NOT EXISTS bar_observations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            symbol TEXT NOT NULL,
            bar_ts TEXT NOT NULL,
            observed_at TEXT NOT NULL,
            elapsed_ms INTEGER NOT NULL,
            probe_index INTEGER NOT NULL,
            open REAL NOT NULL,
            high REAL NOT NULL,
            low REAL NOT NULL,
            close REAL NOT NULL,
            volume REAL NOT NULL,
            hold REAL NOT NULL,
            fingerprint TEXT NOT NULL,
            session_type TEXT NOT NULL,
            is_revision INTEGER NOT NULL DEFAULT 0,
            raw_response TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_bar_obs_sym_bar ON bar_observations(symbol, bar_ts);
        CREATE INDEX IF NOT EXISTS idx_bar_obs_session ON bar_observations(session_type);

        CREATE TABLE IF NOT EXISTS bar_finality_trials (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            symbol TEXT NOT NULL,
            bar_ts TEXT NOT NULL,
            session_type TEXT NOT NULL,
            first_seen_at TEXT,
            first_seen_delay_ms INTEGER,
            candidate_final_at TEXT,
            candidate_delay_ms INTEGER,
            revision_count INTEGER NOT NULL DEFAULT 0,
            last_revision_at TEXT,
            last_revision_delay_ms INTEGER,
            false_final INTEGER NOT NULL DEFAULT 0,
            candidate_fingerprint TEXT,
            final_fingerprint TEXT,
            probe_count INTEGER NOT NULL DEFAULT 0,
            completed INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(symbol, bar_ts)
        );
        CREATE INDEX IF NOT EXISTS idx_bar_trials_sym_bar ON bar_finality_trials(symbol, bar_ts);
        CREATE INDEX IF NOT EXISTS idx_bar_trials_session ON bar_finality_trials(session_type);

        CREATE TABLE IF NOT EXISTS scan_watermarks (
            symbol TEXT NOT NULL,
            timeframe TEXT NOT NULL,
            bar_end TEXT NOT NULL,
            logic_version TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            status TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            PRIMARY KEY(symbol, timeframe, bar_end, logic_version)
        );
        CREATE INDEX IF NOT EXISTS idx_scan_watermarks_updated ON scan_watermarks(updated_at);
        "#,
    )
    .await
    .context("创建 finality 观测表失败")?;
    Ok(())
}

/// 迁移前备份数据库文件。内存库跳过；优先用 VACUUM INTO 做一致性快照，
/// 失败时退回普通文件复制。
async fn backup_database(db: &DatabaseConnection, path: Option<&Path>) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    if path.to_string_lossy() == ":memory:" {
        return Ok(());
    }
    let source = PathBuf::from(path);
    let backup = source.with_file_name(format!(
        "{}.legacy-backup.db",
        source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ntrend")
    ));
    let backup_quoted = backup.to_string_lossy().replace('\\', "/");
    match db
        .execute_unprepared(&format!("VACUUM INTO '{backup_quoted}'"))
        .await
    {
        Ok(_) => info!("旧库已备份到 {}", backup.display()),
        Err(e) => {
            tracing::warn!("VACUUM INTO 备份失败({e})，尝试文件复制");
            if source.exists() {
                std::fs::copy(&source, &backup).with_context(|| {
                    format!(
                        "复制旧库备份失败: {} -> {}",
                        source.display(),
                        backup.display()
                    )
                })?;
            }
        }
    }
    Ok(())
}

/// 检查列是否存在，不存在则 ALTER 添加；symbols.sort_index 新加时按代码序回填，
/// 保证老数据升级后的默认顺序与之前的代码序一致。
async fn ensure_column(
    db: &DatabaseConnection,
    table: &str,
    column: &str,
    ddl: &str,
) -> Result<()> {
    let backend = db.get_database_backend();
    let found = db
        .query_one(Statement::from_string(
            backend,
            format!("SELECT 1 AS x FROM pragma_table_info('{table}') WHERE name = '{column}'"),
        ))
        .await
        .ok()
        .flatten()
        .is_some();
    if found {
        return Ok(());
    }
    db.execute_unprepared(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"))
        .await
        .with_context(|| format!("为 {table} 添加列 {column} 失败"))?;
    if table == "symbols" && column == "sort_index" {
        db.execute_unprepared(
            "UPDATE symbols SET sort_index = (SELECT COUNT(*) FROM symbols AS s2 WHERE s2.code < symbols.code)",
        )
        .await
        .context("回填 symbols.sort_index 失败")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database as SeaDatabase;

    #[tokio::test]
    async fn migrate_is_idempotent_and_has_pattern_events() {
        let db = SeaDatabase::connect("sqlite::memory:").await.unwrap();
        migrate(&db).await.unwrap();
        migrate(&db).await.unwrap();

        let backend = DbBackend::Sqlite;
        for column in [
            "warning_ts",
            "last_advance_ts",
            "entry_score",
            "entry_score_dims",
            "trigger_ts",
            "hold_score",
            "hold_score_history",
        ] {
            let found = db
                .query_one(Statement::from_string(
                    backend,
                    format!(
                        "SELECT 1 AS x FROM pragma_table_info('pattern_events') WHERE name = '{column}'"
                    ),
                ))
                .await
                .unwrap();
            assert!(found.is_some(), "pattern_events.{column} 应已迁移");
        }
        let preclose = db
            .query_one(Statement::from_string(
                backend,
                "SELECT name FROM sqlite_master WHERE type='table' AND name='preclose_signals'",
            ))
            .await
            .unwrap();
        assert!(preclose.is_some(), "preclose_signals 应已创建");
        let provisional = db
            .query_one(Statement::from_string(
                backend,
                "SELECT name FROM sqlite_master WHERE type='table' AND name='preclose_candidates'",
            ))
            .await
            .unwrap();
        assert!(provisional.is_some(), "preclose_candidates 应已创建");
    }

    #[tokio::test]
    async fn pattern_event_duplicates_are_deduped_and_unique_indexed() {
        let db = SeaDatabase::connect("sqlite::memory:").await.unwrap();
        create_pattern_events(&db).await.unwrap();

        db.execute_unprepared(
            "INSERT INTO pattern_events (
                symbol, direction, grade, level, s0_ts, s0_price, s1_ts, s1_price,
                s2_ts, s2_price, a_move, b_move, a_bars, b_bars, retracement,
                warning_ts, detected_at, warning_kind, entry_score, entry_score_dims,
                entry, stop, target, risk, rr, state, last_advance_ts,
                hold_score_history, created_at, updated_at
             ) VALUES (
                'BU0', 'up', 'A级', 'fine', '2026-08-14 09:15:00', 4128,
                '2026-08-14 09:30:00', 4150, '2026-08-14 09:45:00', 4137,
                22, 13, 1, 1, 0.59, '2026-08-14 11:30:00', '2026-08-14 11:30:00',
                'wick', 3.6, '{}', 4216, 4152, 4298, 64, 1.28, 'pending',
                '2026-08-14 11:30:00', '[]', '2026-08-15 16:09:10', '2026-08-15 16:09:10'
             ), (
                'BU0', 'up', 'A级', 'fine', '2026-08-14 09:15:00', 4128,
                '2026-08-14 09:30:00', 4150, '2026-08-14 09:45:00', 4137,
                22, 13, 1, 1, 0.59, '2026-08-14 11:30:00', '2026-08-14 11:30:00',
                'wick', 3.6, '{}', 4216, 4152, 4298, 64, 1.28, 'pending',
                '2026-08-14 11:30:00', '[]', '2026-08-15 16:09:10', '2026-08-15 16:09:10'
             )",
        )
        .await
        .unwrap();

        migrate(&db).await.unwrap();

        let ids = db
            .query_all(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT id FROM pattern_events ORDER BY id",
            ))
            .await
            .unwrap();
        assert_eq!(ids.len(), 1, "同一预警K线应只保留一条记录");
        let kept_id = ids[0].try_get::<i64>("", "id").unwrap();
        assert_eq!(kept_id, 1, "应保留最早的一条记录");

        let unique = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT name FROM sqlite_master WHERE type='index' AND name='uniq_pattern_events_symbol_direction_warning_ts'",
            ))
            .await
            .unwrap();
        assert!(unique.is_some(), "唯一索引应已创建");

        migrate(&db).await.unwrap();
        let ids_again = db
            .query_all(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT id FROM pattern_events ORDER BY id",
            ))
            .await
            .unwrap();
        assert_eq!(ids_again.len(), 1, "重复清理应幂等");
    }

    #[tokio::test]
    async fn legacy_signal_tables_are_backed_up_and_dropped() {
        let dir = std::env::temp_dir().join(format!("ntrend-migrate-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");
        let url = db_path.to_string_lossy().replace('\\', "/");
        let db = SeaDatabase::connect(&format!("sqlite://{url}?mode=rwc"))
            .await
            .unwrap();
        db.execute_unprepared(
            "CREATE TABLE scans (id INTEGER PRIMARY KEY, started_at TEXT, finished_at TEXT, status TEXT, scanned INTEGER, active_count INTEGER, summary TEXT)",
        )
        .await
        .unwrap();
        db.execute_unprepared(
            "CREATE TABLE signals (id INTEGER PRIMARY KEY, scan_id INTEGER, symbol TEXT, level TEXT, direction TEXT, grade TEXT, state TEXT, category TEXT, entry REAL, stop REAL, target REAL, rr REAL, score REAL, note TEXT, detail TEXT, created_at TEXT)",
        )
        .await
        .unwrap();
        db.execute_unprepared(
            "CREATE TABLE signal_outcomes (signal_id INTEGER PRIMARY KEY, sim_version INTEGER, outcome TEXT, exit_reason TEXT, updated_at TEXT)",
        )
        .await
        .unwrap();

        migrate_with_path(&db, Some(&db_path)).await.unwrap();

        for table in ["scans", "signals", "signal_outcomes"] {
            let found = db
                .query_one(Statement::from_string(
                    DbBackend::Sqlite,
                    format!("SELECT name FROM sqlite_master WHERE type='table' AND name='{table}'"),
                ))
                .await
                .unwrap();
            assert!(found.is_none(), "{table} 应已被删除");
        }
        let events = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT name FROM sqlite_master WHERE type='table' AND name='pattern_events'",
            ))
            .await
            .unwrap();
        assert!(events.is_some(), "pattern_events 应已创建");
        assert!(db_path.with_file_name("test.db.legacy-backup.db").exists());

        migrate_with_path(&db, Some(&db_path)).await.unwrap();
        migrate_with_path(&db, Some(&db_path)).await.unwrap();
    }

    #[tokio::test]
    async fn delete_pattern_event_removes_signal_snapshots() {
        let db = SeaDatabase::connect("sqlite::memory:").await.unwrap();
        migrate(&db).await.unwrap();

        // Insert a pattern event
        db.execute_unprepared(
            "INSERT INTO pattern_events (
                id, symbol, direction, grade, level, s0_ts, s0_price, s1_ts, s1_price,
                s2_ts, s2_price, a_move, b_move, a_bars, b_bars, retracement,
                warning_ts, detected_at, warning_kind, entry_score, entry_score_dims,
                entry, stop, target, risk, rr, state, last_advance_ts,
                hold_score_history, created_at, updated_at
             ) VALUES (
                101, 'RB0', 'up', 'A级', 'fine', '2026-08-14 09:15:00', 4128,
                '2026-08-14 09:30:00', 4150, '2026-08-14 09:45:00', 4137,
                22, 13, 1, 1, 0.59, '2026-08-14 11:30:00', '2026-08-14 11:30:00',
                'wick', 3.6, '{}', 4216, 4152, 4298, 64, 1.28, 'pending',
                '2026-08-14 11:30:00', '[]', '2026-08-15 16:09:10', '2026-08-15 16:09:10'
             )",
        )
        .await
        .unwrap();

        // Insert a corresponding signal_snapshot
        db.execute_unprepared(
            "INSERT INTO signal_snapshots (event_id, generation, origin, decision_at, feature_hash, features_json, created_at)
             VALUES (101, 'g1', 'live', '2026-08-14 11:30:00', 'h1', '{}', '2026-08-14 11:30:00')",
        )
        .await
        .unwrap();

        let count_before = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT count(*) as cnt FROM signal_snapshots WHERE event_id = 101",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "cnt")
            .unwrap();
        assert_eq!(count_before, 1);

        // Call delete_pattern_event
        repo::delete_pattern_event(&db, 101).await.unwrap();

        let count_after = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT count(*) as cnt FROM signal_snapshots WHERE event_id = 101",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "cnt")
            .unwrap();
        assert_eq!(count_after, 0, "signal_snapshots 应已被级联删除");
    }

    #[tokio::test]
    async fn migration_cleans_orphan_signal_snapshots() {
        let db = SeaDatabase::connect("sqlite::memory:").await.unwrap();
        migrate(&db).await.unwrap();

        // Insert an orphan snapshot (no matching pattern_events)
        db.execute_unprepared(
            "INSERT INTO signal_snapshots (event_id, generation, origin, decision_at, feature_hash, features_json, created_at)
             VALUES (9999, 'g1', 'live', '2026-08-14 11:30:00', 'h1', '{}', '2026-08-14 11:30:00')",
        )
        .await
        .unwrap();

        // Run migrate
        migrate(&db).await.unwrap();

        let count = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT count(*) as cnt FROM signal_snapshots WHERE event_id = 9999",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "cnt")
            .unwrap();
        assert_eq!(count, 0, "孤立的 signal_snapshots 应在迁移时被清理");
    }
}

async fn create_v2_tables(db: &DatabaseConnection) -> Result<()> {
    let schema = Schema::new(DbBackend::Sqlite);
    let v2_tables = [
        schema
            .create_table_from_entity(entities::v2_trade_events::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::v2_setup_features::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::v2_trigger_features::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::v2_model_predictions::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::v2_trade_outcomes::Entity)
            .if_not_exists()
            .to_owned(),
        schema
            .create_table_from_entity(entities::v2_model_registry::Entity)
            .if_not_exists()
            .to_owned(),
    ];
    let backend = db.get_database_backend();
    for table in v2_tables {
        let stmt = backend.build(&table);
        db.execute(stmt).await.context("创建 V2 数据表失败")?;
    }
    // Existing installations predate the lifecycle columns.  Keep old
    // models archived by default, then retain only the latest historical
    // logistic as the fallback champion for the default scoring slot.
    db.execute_unprepared(
        "ALTER TABLE v2_model_registry ADD COLUMN status TEXT NOT NULL DEFAULT 'archived'",
    )
    .await
    .ok();
    db.execute_unprepared(
        "ALTER TABLE v2_model_registry ADD COLUMN scoring_slot TEXT NOT NULL DEFAULT 'default'",
    )
    .await
    .ok();
    db.execute_unprepared(
        "ALTER TABLE v2_model_predictions ADD COLUMN prediction_mode TEXT NOT NULL DEFAULT 'live'",
    )
    .await
    .ok();
    db.execute_unprepared("CREATE UNIQUE INDEX IF NOT EXISTS idx_v2_registry_one_champion_per_slot ON v2_model_registry(scoring_slot) WHERE status='champion'").await.ok();
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_v2_events_symbol_state ON v2_trade_events(symbol, state)",
    )
    .await
    .context("创建 V2 索引失败")?;
    db.execute_unprepared(
        "CREATE INDEX IF NOT EXISTS idx_v2_events_warning_ts ON v2_trade_events(warning_ts)",
    )
    .await
    .context("创建 V2 索引失败")?;
    db.execute_unprepared("CREATE UNIQUE INDEX IF NOT EXISTS idx_v2_predictions_event_model ON v2_model_predictions(event_id, model_id)").await.context("创建 V2 预测唯一索引失败")?;
    crate::v3::store::ensure(db).await?;
    // mark migrated to 4
    db.execute_unprepared(
        "INSERT OR IGNORE INTO settings(key, value) VALUES ('schema_migrated', '4')",
    )
    .await
    .ok();
    db.execute_unprepared(
        "UPDATE settings SET value='4' WHERE key=''schema_migrated'' AND value IN ('2','3')",
    )
    .await
    .ok();
    Ok(())
}
