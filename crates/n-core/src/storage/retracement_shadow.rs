//! Frozen warning decisions for the shared N-pattern retracement observation.
use anyhow::Result;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use serde::Serialize;

pub const MAX_RETRACEMENT: f64 = 0.65;
pub const VERSION: &str = "n-retracement-065-v1";

pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(&format!(
        "
        CREATE TABLE IF NOT EXISTS retracement_shadow_versions (
            version TEXT PRIMARY KEY,
            started_at INTEGER NOT NULL,
            max_retracement REAL NOT NULL
        );
        INSERT OR IGNORE INTO retracement_shadow_versions
        VALUES ('{VERSION}', unixepoch(), {MAX_RETRACEMENT});
        CREATE TABLE IF NOT EXISTS retracement_shadow_warnings (
            version TEXT NOT NULL,
            signal_key TEXT NOT NULL,
            event_id INTEGER NOT NULL,
            symbol TEXT NOT NULL,
            direction TEXT NOT NULL,
            warning_ts TEXT NOT NULL,
            observed_at INTEGER NOT NULL,
            retracement REAL NOT NULL,
            passes INTEGER NOT NULL,
            PRIMARY KEY (version, signal_key)
        );
        CREATE INDEX IF NOT EXISTS retracement_shadow_by_time
        ON retracement_shadow_warnings(version, observed_at);
        CREATE TRIGGER IF NOT EXISTS retracement_shadow_v1_insert
        AFTER INSERT ON pattern_events
        WHEN NEW.state = 'pending' AND NEW.direction IN ('up', 'down')
             AND NEW.level IN ('fine', 'large')
             AND NEW.retracement BETWEEN 0 AND 1
             AND NOT EXISTS (SELECT 1 FROM settings
                             WHERE key = 'signal_origin' AND value = 'historical_rebuild')
        BEGIN
            INSERT OR IGNORE INTO retracement_shadow_warnings
            SELECT version,
                NEW.symbol || '|' || NEW.direction || '|' || NEW.s0_ts || '|' ||
                NEW.s1_ts || '|' || NEW.s2_ts || '|' || NEW.warning_ts,
                NEW.id, NEW.symbol, NEW.direction, NEW.warning_ts, unixepoch(),
                NEW.retracement, NEW.retracement <= max_retracement
            FROM retracement_shadow_versions
            WHERE version = '{VERSION}'
              AND julianday(NEW.warning_ts) >= julianday(started_at, 'unixepoch', '+8 hours');
        END;
        "
    ))
    .await?;
    Ok(())
}

#[derive(Serialize)]
pub struct Warning {
    pub signal_key: String,
    pub event_id: i64,
    pub symbol: String,
    pub direction: String,
    pub warning_ts: String,
    pub observed_at: i64,
    pub retracement: f64,
    pub passes: bool,
}

pub async fn warnings(db: &DatabaseConnection, from: i64) -> Result<(i64, Vec<Warning>)> {
    let started = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT started_at FROM retracement_shadow_versions WHERE version=?",
            [VERSION.into()],
        ))
        .await?
        .ok_or_else(|| anyhow::anyhow!("回撤影子观察尚未初始化"))?
        .try_get("", "started_at")?;
    let warnings = db
        .query_all(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT signal_key,event_id,symbol,direction,warning_ts,observed_at,retracement,passes
             FROM retracement_shadow_warnings WHERE version=? AND observed_at>=?
             ORDER BY observed_at DESC, warning_ts DESC, signal_key",
            [VERSION.into(), from.into()],
        ))
        .await?
        .into_iter()
        .map(|r| {
            Ok::<_, sea_orm::DbErr>(Warning {
                signal_key: r.try_get("", "signal_key")?,
                event_id: r.try_get("", "event_id")?,
                symbol: r.try_get("", "symbol")?,
                direction: r.try_get("", "direction")?,
                warning_ts: r.try_get("", "warning_ts")?,
                observed_at: r.try_get("", "observed_at")?,
                retracement: r.try_get("", "retracement")?,
                passes: r.try_get("", "passes")?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((started, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn freezes_once_and_ignores_pre_activation_warnings() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        db.execute_unprepared(
            "UPDATE retracement_shadow_versions SET started_at=unixepoch('2026-11-29 02:00:00')",
        )
        .await
        .unwrap();
        for (warning, s2, ret, level) in [
            ("2026-11-29 09:45:00", "2026-11-29 09:40:00", 0.80, "fine"),
            ("2026-11-29 10:00:00", "2026-11-29 09:45:00", 0.65, "fine"),
            ("2026-11-29 10:15:00", "2026-11-29 10:00:00", 0.66, "large"),
            ("2026-11-29 10:30:00", "2026-11-29 10:15:00", 0.00, "box"),
        ] {
            db.execute_unprepared(&format!(
                "INSERT INTO pattern_events
                (symbol,direction,grade,level,s0_ts,s0_price,s1_ts,s1_price,s2_ts,s2_price,
                retracement,warning_ts,detected_at,warning_kind,entry_score,entry,stop,target,risk,rr,state,created_at,updated_at)
                VALUES ('EG0','up','B','{level}','2026-11-29 09:00:00',90,'2026-11-29 09:30:00',120,'{s2}',101,
                {ret},'{warning}','{warning}','strong',3,103,100,120,3,5,'pending','{warning}','{warning}')"
            )).await.unwrap();
        }
        let (_, initial) = warnings(&db, 0).await.unwrap();
        assert_eq!(initial.len(), 2);
        assert_eq!(initial.iter().filter(|r| r.passes).count(), 1);
        db.execute_unprepared(
            "UPDATE pattern_events SET retracement=0.9 WHERE warning_ts='2026-11-29 10:00:00'",
        )
        .await
        .unwrap();
        // Rebuilding an event may assign it a new ID. Its first observation still wins.
        let model = super::super::repo::pattern_event_by_id(
            &db,
            initial.iter().find(|row| row.passes).unwrap().event_id,
        )
        .await
        .unwrap()
        .unwrap();
        use sea_orm::{ActiveModelTrait, IntoActiveModel};
        let id = model.id;
        let mut rebuilt = model.into_active_model().reset_all();
        rebuilt.id = sea_orm::ActiveValue::NotSet;
        db.execute_unprepared(&format!("DELETE FROM pattern_events WHERE id={id}"))
            .await
            .unwrap();
        super::super::repo::insert_pattern_event(&db, rebuilt)
            .await
            .unwrap();
        let (_, frozen) = warnings(&db, 0).await.unwrap();
        assert_eq!(frozen.len(), 2);
        assert!(frozen.iter().any(|r| r.retracement == 0.65 && r.passes));
    }
}
