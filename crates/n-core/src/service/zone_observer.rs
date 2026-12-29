use super::*;
use crate::storage::zone;

impl Services {
    // No per-account consumers. The server keeps only revision/tick pairs,
    // and recovers on startup by checking each enabled symbol's durable cursor.
    pub async fn zone_work(&self) -> Result<Vec<(String, f64, i64)>> {
        let revisions =
            crate::storage::cache_revisions::market_history_revisions(&self.chart_db).await?;
        Ok(repo::list_symbols(&self.chart_db, true)
            .await?
            .into_iter()
            .map(|row| {
                let tick = crate::precision::effective_tick(row.tick_size, &row.code, &row.variety);
                let revision = revisions.get(&row.code).copied().unwrap_or(0);
                (row.code, tick, revision)
            })
            .collect())
    }

    /// At most one bounded batch per turn so a cold contract yields to peers.
    /// No symbol lock or transaction is retained while the worker runs.
    pub async fn observe_zone(&self, symbol: &str, tick: f64, revision: i64) -> Result<bool> {
        let bars = self.shared_bars_for(symbol, "15m").await?;
        let Some(last) = bars.last() else {
            return Ok(true);
        };
        let end = last.dt.to_bar_ts();
        if !self.closed_scan_inputs_ready(symbol, &end).await? {
            return Err(anyhow!("incomplete 15m zone input {symbol}/{end}"));
        }
        let snapshot = SharedSnapshot::closed(symbol, tick, bars);
        let (analyzer, from, generation, current) = zone::load(&self.chart_db, symbol).await?;
        if let Some(update) = self.analysis.run(analyzer, &snapshot, from).await?? {
            let caught_up = update.caught_up;
            zone::commit(&self.db, symbol, tick, revision, generation, update).await?;
            return Ok(caught_up);
        }
        if !current {
            zone::confirm(&self.db, symbol, generation, revision).await?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, TransactionTrait};

    #[tokio::test]
    #[ignore = "requires Node on PATH"]
    async fn zone_service_atomic_recovery() -> Result<()> {
        let path = std::env::temp_dir().join(format!("zones-{}.db", uuid::Uuid::new_v4()));
        let db = crate::storage::connect(&path).await?;
        let reader = crate::storage::connect_chart_reader(&path).await?;
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let svc = Services::new(
            db.clone(),
            config,
            std::env::temp_dir().join("zone-service.json"),
        )
        .await?
        .with_chart_reader(reader);
        svc.seed_symbols("RB0").await?;
        db.execute_unprepared("WITH RECURSIVE t(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM t WHERE i<489)
            INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source)
            SELECT 'RB0','15m',datetime('2026-11-20 14:45:00',printf('-%d minutes',i*15)),1000+i%11,1020,998,1004,1,1,'derived' FROM t;
            INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source)
            SELECT 'RB0','5m',datetime('2026-11-20 14:45:00',printf('-%d minutes',column1)),1000,1020,998,1004,1,1,'raw' FROM (VALUES (0),(5),(10));").await?;
        let (s, t, r) = svc.zone_work().await?.pop().unwrap();
        assert_eq!(s, "RB0");
        assert!(svc.observe_zone(&s, t, r - 1).await.is_err());
        assert!(zone::read(&db, &s).await?.is_none());
        db.execute_unprepared("CREATE TRIGGER fail_zone BEFORE INSERT ON zone_observations BEGIN SELECT RAISE(ABORT,'zone rollback'); END").await?;
        let error = svc.observe_zone(&s, t, r).await.unwrap_err();
        assert!(format!("{error:#}").contains("zone rollback"), "{error:#}");
        assert_eq!(zone::load(&db, &s).await?.2, 0);
        db.execute_unprepared("DROP TRIGGER fail_zone").await?;
        assert!(svc.observe_zone(&s, t, r).await?);
        assert!(svc.observe_zone(&s, t, r).await?);
        let tx = db.begin().await?;
        tx.execute_unprepared("INSERT INTO settings(key,value) VALUES('zone_writer','held')")
            .await?;
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            assert!(svc.observe_zone(&s, t, r).await?);
            zone::read(svc.chart_reader(), &s).await
        })
        .await??
        .unwrap();
        tx.rollback().await?;
        assert_eq!(result["latest"]["n"], 490);
        assert_eq!(result["caught_up"], true);
        assert_eq!(zone::load(&db, &s).await?.2, 1);
        db.execute_unprepared(
            "UPDATE klines SET high=1021 WHERE timeframe='15m' AND ts='2026-11-20 14:45:00'",
        )
        .await?;
        assert_eq!(zone::read(&db, &s).await?.unwrap()["caught_up"], false);
        let (_, _, revision) = svc.zone_work().await?.pop().unwrap();
        assert!(svc.observe_zone(&s, t, revision).await?);
        assert_eq!(zone::load(&db, &s).await?.2, 2);
        assert_eq!(zone::read(&db, &s).await?.unwrap()["caught_up"], true);
        db.execute_unprepared(
            "UPDATE klines SET high=1020 WHERE timeframe='15m' AND ts='2026-11-20 14:45:00';
            UPDATE klines SET high=1021 WHERE timeframe='15m' AND ts='2026-11-20 14:45:00'",
        )
        .await?;
        let (_, _, r2) = svc.zone_work().await?.pop().unwrap();
        assert!(zone::confirm(&db, &s, 1, r2).await.is_err());
        assert!(svc.observe_zone(&s, t, r2).await?);
        assert_eq!(zone::load(&db, &s).await?.2, 2);
        assert_eq!(zone::read(&db, &s).await?.unwrap()["caught_up"], true);
        assert!(db
            .query_one(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Sqlite,
                "SELECT 1 FROM pattern_events LIMIT 1"
            ))
            .await?
            .is_none());
        drop(svc);
        db.close().await?;
        let _ = std::fs::remove_file(path);
        Ok(())
    }
}
