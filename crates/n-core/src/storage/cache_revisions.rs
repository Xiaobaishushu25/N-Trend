//! Durable invalidation for R5a quote-side memory snapshots.
//!
//! These triggers run in the same SQLite transaction as the modified row.
//! Local repository mutations additionally bump atomic epochs, so the quote
//! worker does not have to query revisions every time a price arrives.
use anyhow::{Context, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection};

pub async fn ensure(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        r#"
        CREATE TRIGGER IF NOT EXISTS r5a_pending_insert
        AFTER INSERT ON pattern_events
        WHEN NEW.state = 'pending' AND NEW.trigger_ts IS NULL
        BEGIN
            UPDATE sync_revisions SET revision = revision + 1,
                updated_at = datetime('now','localtime') WHERE scope = 'signals';
        END;

        CREATE TRIGGER IF NOT EXISTS r5a_pending_update
        AFTER UPDATE ON pattern_events
        WHEN (OLD.state = 'pending' AND OLD.trigger_ts IS NULL)
          OR (NEW.state = 'pending' AND NEW.trigger_ts IS NULL)
        BEGIN
            UPDATE sync_revisions SET revision = revision + 1,
                updated_at = datetime('now','localtime') WHERE scope = 'signals';
        END;

        CREATE TRIGGER IF NOT EXISTS r5a_pending_delete
        AFTER DELETE ON pattern_events
        WHEN OLD.state = 'pending' AND OLD.trigger_ts IS NULL
        BEGIN
            UPDATE sync_revisions SET revision = revision + 1,
                updated_at = datetime('now','localtime') WHERE scope = 'signals';
        END;

        CREATE TRIGGER IF NOT EXISTS r5a_symbols_insert
        AFTER INSERT ON symbols
        BEGIN
            UPDATE sync_revisions SET revision = revision + 1,
                updated_at = datetime('now','localtime') WHERE scope = 'symbols';
        END;
        CREATE TRIGGER IF NOT EXISTS r5a_symbols_update
        AFTER UPDATE ON symbols
        BEGIN
            UPDATE sync_revisions SET revision = revision + 1,
                updated_at = datetime('now','localtime') WHERE scope = 'symbols';
        END;
        CREATE TRIGGER IF NOT EXISTS r5a_symbols_delete
        AFTER DELETE ON symbols
        BEGIN
            UPDATE sync_revisions SET revision = revision + 1,
                updated_at = datetime('now','localtime') WHERE scope = 'symbols';
        END;
    "#,
    )
    .await
    .context("创建 R5a 同事务信号及品种修订触发器失败")?;
    ensure_history_revisions(db).await?;
    ensure_series_revisions(db).await?;
    Ok(())
}

async fn ensure_series_revisions(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        "CREATE TABLE IF NOT EXISTS market_series_revisions (
            symbol TEXT NOT NULL, timeframe TEXT NOT NULL, revision INTEGER NOT NULL,
            changed_at TEXT NOT NULL, PRIMARY KEY(symbol, timeframe)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS market_series_revision_changes (
            symbol TEXT NOT NULL, timeframe TEXT NOT NULL, revision INTEGER NOT NULL,
            changed_at TEXT NOT NULL, PRIMARY KEY(symbol,timeframe,revision)
        ) WITHOUT ROWID;
        INSERT OR IGNORE INTO market_series_revision_changes
            SELECT symbol,timeframe,revision,changed_at FROM market_series_revisions;
        DELETE FROM market_series_revision_changes
         WHERE revision < COALESCE((
            SELECT revision - 8192 FROM market_series_revisions current
             WHERE current.symbol=market_series_revision_changes.symbol
               AND current.timeframe=market_series_revision_changes.timeframe
         ), 0);",
    )
    .await?;
    for (table, scope) in [("klines", None), ("rollovers", Some("'rollovers'"))] {
        let update = |row: &str, timestamp: &str, predicate: Option<&str>| {
            let timeframe = scope
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{row}.timeframe"));
            let predicate = predicate.unwrap_or("1");
            format!(
                "INSERT INTO market_series_revisions
                         SELECT {row}.symbol, {timeframe}, 1, {timestamp} WHERE ({predicate})
                     ON CONFLICT(symbol,timeframe) DO UPDATE SET revision = revision + 1,
                         changed_at = excluded.changed_at;
                     INSERT OR REPLACE INTO market_series_revision_changes
                         SELECT {row}.symbol, {timeframe}, revision, {timestamp}
                           FROM market_series_revisions
                          WHERE symbol={row}.symbol AND timeframe={timeframe}
                            AND ({predicate});"
            )
        };
        let moved = if scope.is_some() {
            "OLD.symbol IS NOT NEW.symbol"
        } else {
            "OLD.symbol IS NOT NEW.symbol OR OLD.timeframe IS NOT NEW.timeframe"
        };
        let changed = if scope.is_some() {
            "OLD.ts IS NOT NEW.ts OR OLD.from_contract IS NOT NEW.from_contract OR
             OLD.to_contract IS NOT NEW.to_contract OR OLD.confirmed IS NOT NEW.confirmed"
        } else {
            "OLD.ts IS NOT NEW.ts OR OLD.open IS NOT NEW.open OR OLD.high IS NOT NEW.high OR
             OLD.low IS NOT NEW.low OR OLD.close IS NOT NEW.close OR OLD.volume IS NOT NEW.volume OR
             OLD.hold IS NOT NEW.hold OR OLD.source IS NOT NEW.source"
        };
        db.execute_unprepared(&format!(
            "DROP TRIGGER IF EXISTS series_{table}_insert;
             DROP TRIGGER IF EXISTS series_{table}_delete;
             DROP TRIGGER IF EXISTS series_{table}_update;
             CREATE TRIGGER series_{table}_insert AFTER INSERT ON {table}
             BEGIN {insert} END;
             CREATE TRIGGER series_{table}_delete AFTER DELETE ON {table}
             BEGIN {delete} END;
             CREATE TRIGGER series_{table}_update AFTER UPDATE ON {table}
             WHEN {moved} OR ({changed})
             BEGIN
                 {old}
                 {modify}
             END;",
            insert = update("NEW", "NEW.ts", None),
            delete = update("OLD", "OLD.ts", None),
            old = update("OLD", "OLD.ts", Some(moved)),
            modify = update("NEW", "MIN(OLD.ts, NEW.ts)", None),
        ))
        .await
        .with_context(|| format!("初始化 {table} 周期修订失败"))?;
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesRevision {
    pub revision: i64,
    pub changed_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesRevisions {
    pub series: SeriesRevision,
    pub raw: SeriesRevision,
    pub rollovers: i64,
}

pub struct SeriesBoundary {
    pub versions: SeriesRevisions,
    pub cutoff: String,
    pub visible: Option<String>,
}

pub async fn market_series_boundary(
    db: &impl ConnectionTrait,
    symbol: &str,
    timeframe: &str,
) -> Result<SeriesBoundary> {
    use sea_orm::{DbBackend, Statement};
    let row = db.query_one(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "WITH tail AS (
            SELECT MAX(ts) AS cutoff FROM klines WHERE symbol=?1 AND timeframe='5m' AND source='raw'
         )
         SELECT tail.cutoff,
            (SELECT MAX(ts) FROM klines WHERE symbol=?1 AND timeframe=?2 AND ts<=tail.cutoff) visible,
            COALESCE(series.revision,0) series_rev, COALESCE(series.changed_at,'') series_ts,
            COALESCE(raw.revision,0) raw_rev, COALESCE(raw.changed_at,'') raw_ts,
            COALESCE(rollovers.revision,0) rollovers_rev
         FROM tail
         LEFT JOIN market_series_revisions series ON series.symbol=?1 AND series.timeframe=?2
         LEFT JOIN market_series_revisions raw ON raw.symbol=?1 AND raw.timeframe='5m'
         LEFT JOIN market_series_revisions rollovers ON rollovers.symbol=?1 AND rollovers.timeframe='rollovers'",
        [symbol.into(), timeframe.into()],
    )).await?.context("读取周期边界失败")?;
    Ok(SeriesBoundary {
        versions: SeriesRevisions {
            series: SeriesRevision {
                revision: row.try_get("", "series_rev")?,
                changed_at: row.try_get("", "series_ts")?,
            },
            raw: SeriesRevision {
                revision: row.try_get("", "raw_rev")?,
                changed_at: row.try_get("", "raw_ts")?,
            },
            rollovers: row.try_get("", "rollovers_rev")?,
        },
        cutoff: row
            .try_get::<Option<String>>("", "cutoff")?
            .unwrap_or_default(),
        visible: row.try_get("", "visible")?,
    })
}

pub async fn market_series_revisions(
    db: &impl ConnectionTrait,
    symbol: &str,
    timeframe: &str,
) -> Result<SeriesRevisions> {
    use sea_orm::{DbBackend, Statement};
    let rows = db
        .query_all(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT timeframe,revision,changed_at FROM market_series_revisions
         WHERE symbol=?1 AND timeframe IN (?2,'5m','rollovers')",
            [symbol.into(), timeframe.into()],
        ))
        .await?;
    let mut versions = SeriesRevisions::default();
    for row in rows {
        let key: String = row.try_get("", "timeframe")?;
        let version = SeriesRevision {
            revision: row.try_get("", "revision")?,
            changed_at: row.try_get("", "changed_at")?,
        };
        if key == timeframe {
            versions.series = version.clone();
        }
        match key.as_str() {
            "5m" => versions.raw = version,
            "rollovers" => versions.rollovers = version.revision,
            _ => {}
        }
    }
    Ok(versions)
}

/// Return the earliest changed timestamp only when the change journal contains
/// every revision after the caller's cached version. Missing journal rows force
/// a safe full reload instead of silently skipping an intermediate update.
pub async fn market_series_change_start(
    db: &impl ConnectionTrait,
    symbol: &str,
    timeframe: &str,
    after_revision: i64,
    current_revision: i64,
) -> Result<Option<String>> {
    use sea_orm::{DbBackend, Statement};
    if current_revision <= after_revision {
        return Ok(None);
    }
    let row = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT COUNT(*) count, MIN(revision) first_revision,
                    MAX(revision) last_revision, MIN(changed_at) changed_at
               FROM market_series_revision_changes
              WHERE symbol=?1 AND timeframe=?2 AND revision>?3 AND revision<=?4",
            [
                symbol.into(),
                timeframe.into(),
                after_revision.into(),
                current_revision.into(),
            ],
        ))
        .await?
        .context("读取周期增量修订失败")?;
    let count: i64 = row.try_get("", "count")?;
    let first: Option<i64> = row.try_get("", "first_revision")?;
    let last: Option<i64> = row.try_get("", "last_revision")?;
    if count == current_revision - after_revision
        && first == Some(after_revision + 1)
        && last == Some(current_revision)
    {
        row.try_get("", "changed_at")
            .context("读取周期增量起点失败")
    } else {
        Ok(None)
    }
}

async fn ensure_history_revisions(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        r#"CREATE TABLE IF NOT EXISTS market_history_revisions (
            symbol TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL
        ) WITHOUT ROWID;"#,
    )
    .await?;
    // The revision is only an invalidation token. Every committed change to
    // prices or rollovers must invalidate even if the latest timestamp is unchanged.
    for (table, changed) in [
        (
            "klines",
            "OLD.timeframe IS NOT NEW.timeframe OR OLD.ts IS NOT NEW.ts OR
             OLD.open IS NOT NEW.open OR OLD.high IS NOT NEW.high OR
             OLD.low IS NOT NEW.low OR OLD.close IS NOT NEW.close OR
             OLD.volume IS NOT NEW.volume OR OLD.hold IS NOT NEW.hold OR
             OLD.source IS NOT NEW.source",
        ),
        (
            "rollovers",
            "OLD.ts IS NOT NEW.ts OR OLD.from_contract IS NOT NEW.from_contract OR
             OLD.to_contract IS NOT NEW.to_contract OR OLD.confirmed IS NOT NEW.confirmed",
        ),
    ] {
        let bump = |row| {
            format!(
                "INSERT INTO market_history_revisions (symbol, revision) VALUES ({row}.symbol, 1)
                 ON CONFLICT(symbol) DO UPDATE SET revision = revision + 1;"
            )
        };
        db.execute_unprepared(&format!(
            "CREATE TRIGGER IF NOT EXISTS market_history_{table}_insert AFTER INSERT ON {table}
             BEGIN {new} END;
             CREATE TRIGGER IF NOT EXISTS market_history_{table}_delete AFTER DELETE ON {table}
             BEGIN {old} END;
             CREATE TRIGGER IF NOT EXISTS market_history_{table}_update AFTER UPDATE ON {table}
             WHEN OLD.symbol IS NOT NEW.symbol OR ({changed})
             BEGIN
                 {new}
                 INSERT INTO market_history_revisions (symbol, revision)
                     SELECT OLD.symbol, 1 WHERE OLD.symbol IS NOT NEW.symbol
                     ON CONFLICT(symbol) DO UPDATE SET revision = revision + 1;
             END;",
            new = bump("NEW"),
            old = bump("OLD"),
        ))
        .await
        .context("创建行情历史版本触发器失败")?;
    }
    Ok(())
}

pub async fn market_history_revision(db: &impl ConnectionTrait, symbol: &str) -> Result<i64> {
    use sea_orm::{DbBackend, Statement};
    let row = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT revision FROM market_history_revisions WHERE symbol = ?",
            [symbol.into()],
        ))
        .await?;
    row.map(|row| row.try_get("", "revision"))
        .transpose()
        .context("读取行情历史版本失败")
        .map(|revision| revision.unwrap_or(0))
}

pub async fn market_history_revisions(
    db: &impl ConnectionTrait,
) -> Result<std::collections::BTreeMap<String, i64>> {
    use sea_orm::{DbBackend, Statement};
    let rows = db
        .query_all(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT symbol, revision FROM market_history_revisions".to_owned(),
        ))
        .await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get("", "symbol")?, row.try_get("", "revision")?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{market_series_change_start, market_series_revisions};
    use crate::storage::repo;
    use sea_orm::ConnectionTrait;

    #[tokio::test]
    async fn series_change_journal_is_contiguous_across_multiple_updates() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        db.execute_unprepared(
            "INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source)
             VALUES('RB0','5m','2026-11-13 09:00:00',1,2,0.5,1.5,10,100,'raw')",
        )
        .await
        .unwrap();
        let initial = market_series_revisions(&db, "RB0", "5m")
            .await
            .unwrap()
            .series;

        db.execute_unprepared("UPDATE klines SET close=1.6 WHERE symbol='RB0' AND timeframe='5m'")
            .await
            .unwrap();
        let second = market_series_revisions(&db, "RB0", "5m")
            .await
            .unwrap()
            .series;
        assert_eq!(second.revision, initial.revision + 1);

        db.execute_unprepared("UPDATE klines SET close=1.7 WHERE symbol='RB0' AND timeframe='5m'")
            .await
            .unwrap();
        let third = market_series_revisions(&db, "RB0", "5m")
            .await
            .unwrap()
            .series;
        assert_eq!(third.revision, second.revision + 1);
        assert_eq!(
            market_series_change_start(&db, "RB0", "5m", initial.revision, third.revision,)
                .await
                .unwrap()
                .as_deref(),
            Some("2026-11-13 09:00:00")
        );
    }

    #[tokio::test]
    async fn r5a_pending_revision_tracks_insert_update_delete() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let revision = repo::get_revision(&db, "signals").await.unwrap();
        db.execute_unprepared(
            r#"INSERT INTO pattern_events(
            symbol,direction,grade,level,s0_ts,s0_price,s1_ts,s1_price,
            s2_ts,s2_price,warning_ts,detected_at,warning_kind,entry_score,
            entry,stop,target,risk,rr,state,created_at,updated_at
        ) VALUES (
            'MA0','up','A','fine','2026-08-11 09:15:00',1,
            '2026-08-11 09:30:00',2,'2026-08-11 09:45:00',1,
            '2026-08-11 10:00:00','2026-08-11 10:00:00','wick',4,
            2,1,4,1,2,'pending','2026-08-11 10:00:00','2026-08-11 10:00:00'
        )"#,
        )
        .await
        .unwrap();
        assert_eq!(
            repo::get_revision(&db, "signals").await.unwrap(),
            revision + 1
        );
        db.execute_unprepared("UPDATE pattern_events SET state='triggered' WHERE symbol='MA0'")
            .await
            .unwrap();
        assert_eq!(
            repo::get_revision(&db, "signals").await.unwrap(),
            revision + 2
        );
        db.execute_unprepared("DELETE FROM pattern_events WHERE symbol='MA0'")
            .await
            .unwrap();
        // The delete did not change the pending set; no extra invalidation needed.
        assert_eq!(
            repo::get_revision(&db, "signals").await.unwrap(),
            revision + 2
        );
    }
}
