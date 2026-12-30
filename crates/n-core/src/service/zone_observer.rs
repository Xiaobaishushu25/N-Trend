use super::*;
use crate::storage::zone;

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct Monitor {
    beat: Option<Instant>,
    failed: bool,
    rows: HashMap<String, Run>,
}
#[derive(Default)]
struct Run {
    done: Option<(i64, u64)>,
    empty: bool,
    started: Option<Instant>,
    duration_ms: Option<u128>,
    retry: Option<Instant>,
    error: Option<&'static str>,
    failures: u64,
}

impl Services {
    // The server owns one consumer. Never retain the status lock across IO or analysis.
    pub async fn zone_cycle(&self, stop: &AtomicBool) -> Result<bool> {
        let work = match self.zone_work().await {
            Ok(w) => w,
            Err(e) => {
                self.zone_monitor.write().await.failed = true;
                return Err(e);
            }
        };
        {
            let enabled: HashSet<_> = work.iter().map(|(s, _, _)| s.as_str()).collect();
            let mut monitor = self.zone_monitor.write().await;
            monitor.beat = Some(Instant::now());
            monitor.failed = false;
            monitor.rows.retain(|s, _| enabled.contains(s.as_str()));
        }
        let mut pending = false;
        for (symbol, tick, revision) in work {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let stamp = (revision, tick.to_bits());
            let start = Instant::now();
            {
                let mut m = self.zone_monitor.write().await;
                let r = m.rows.entry(symbol.clone()).or_default();
                if r.done == Some(stamp) || r.retry.is_some_and(|until| start < until) {
                    continue;
                }
                r.started = Some(start);
                r.retry = None;
                r.error = None;
                r.done = None;
            }
            let result = self.zone_batch(&symbol, tick, revision).await;
            {
                let mut m = self.zone_monitor.write().await;
                m.beat = Some(Instant::now());
                let r = m.rows.entry(symbol.clone()).or_default();
                r.started = None;
                r.duration_ms = Some(start.elapsed().as_millis());
                match result {
                    Ok(Some(false)) => pending = true,
                    Ok(v) => {
                        r.empty = v.is_none();
                        r.done = Some(stamp);
                    }
                    Err(e) => {
                        tracing::warn!(%symbol,"zone observation deferred: {e:#}");
                        let msg = format!("{e:#}");
                        r.error = Some(if msg.contains("actual history pending") {
                            "等待实际合约映射与分钟历史"
                        } else if msg.contains("incomplete 15m") {
                            "收线不完整"
                        } else if msg.contains("stale zone") {
                            "行情或游标已变更"
                        } else if msg.contains("database") {
                            "数据库异常"
                        } else {
                            "计算异常，请查服务日志"
                        });
                        r.failures += 1;
                        r.retry = Some(Instant::now() + Duration::from_secs(30));
                    }
                }
            }
            tokio::task::yield_now().await;
        }
        Ok(pending)
    }

    pub async fn zone_status(&self) -> Result<serde_json::Value> {
        use serde_json::json;
        let progress = zone::progress(&self.chart_db).await?;
        let m = self.zone_monitor.read().await;
        let age = m.beat.map(|t| t.elapsed().as_secs());
        let health = match age {
            _ if m.failed => "error",
            None => "waiting",
            Some(t) if t >= 45 => "stalled",
            _ => "online",
        };
        let rows: Vec<_> = progress
            .into_iter()
            .map(|p| {
                let run = m.rows.get(&p.symbol);
                let state = match run {
                    Some(r) if r.started.is_some() => "running",
                    Some(r) if r.error.is_some() => "retry",
                    Some(r) if r.done == Some((p.revision, p.tick.to_bits())) => {
                        if r.empty || p.end.is_none() {
                            "empty"
                        } else if p.n < 460 {
                            "warmup"
                        } else {
                            "ready"
                        }
                    }
                    _ => "queued",
                };
                let elapsed =
                    run.and_then(|r| r.started.map(|s| s.elapsed().as_millis()).or(r.duration_ms));
                let retry = run.and_then(|r| {
                    r.retry
                        .map(|t| t.saturating_duration_since(Instant::now()).as_secs())
                });
                json!({
                    "symbol": p.symbol, "state": state, "n": p.n, "bar_end": p.end,
                    "generation": p.generation, "input_revision": p.revision, "elapsed_ms": elapsed,
                    "failures": run.map_or(0, |r|r.failures), "error": run.and_then(|r|r.error),
                    "retry_s": retry
                })
            })
            .collect();
        drop(m);
        Ok(
            json!({"health":health,"age_s":age,"rows":rows,"version":crate::analyze::zone::VERSION,"observation_only":true}),
        )
    }

    // Each enabled symbol resumes from its own durable cursor, independent of accounts.
    pub async fn zone_work(&self) -> Result<Vec<(String, f64, i64)>> {
        Ok(zone::progress(&self.chart_db)
            .await?
            .into_iter()
            .map(|p| (p.symbol, p.tick, p.revision))
            .collect())
    }

    /// At most one bounded batch per turn so a cold contract yields to peers.
    /// No symbol lock or transaction is retained while the worker runs.
    pub async fn observe_zone(&self, symbol: &str, tick: f64, revision: i64) -> Result<bool> {
        Ok(self
            .zone_batch(symbol, tick, revision)
            .await?
            .unwrap_or(true))
    }

    async fn zone_batch(&self, symbol: &str, tick: f64, revision: i64) -> Result<Option<bool>> {
        let bars = if revision < 0 {
            crate::storage::actual::history(&self.chart_db, symbol).await?
        } else {
            // Offline fixtures can supply their own contract-local bars.
            anyhow::ensure!(
                cfg!(test) && self.config.read().await.data_source.primary_source == "offline",
                "actual history pending: {symbol}"
            );
            self.shared_bars_for(symbol, "15m").await?
        };
        let Some(last) = bars.last() else {
            return Ok(None);
        };
        let end = last.dt.to_bar_ts();
        if revision >= 0 && !self.closed_scan_inputs_ready(symbol, &end).await? {
            return Err(anyhow!("incomplete 15m zone input {symbol}/{end}"));
        }
        let snapshot = SharedSnapshot::closed(symbol, tick, bars);
        let (analyzer, from, generation, current) = zone::load(&self.chart_db, symbol).await?;
        if let Some(update) = self.analysis.run(analyzer, &snapshot, from).await?? {
            let caught_up = update.caught_up;
            zone::commit(&self.db, symbol, tick, revision, generation, update).await?;
            return Ok(Some(caught_up));
        }
        if !current {
            zone::confirm(&self.db, symbol, generation, revision).await?;
        }
        Ok(Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, TransactionTrait};

    #[tokio::test]
    #[ignore = "requires a local PP2705 bridge capture through 2026-12-30"]
    async fn actual_contract_pp_capture() -> Result<()> {
        let path = std::env::temp_dir().join(format!("actual-zone-{}.db", uuid::Uuid::new_v4()));
        let db = crate::storage::connect(&path).await?;
        let mut cfg = Config::default();
        cfg.data_source.primary_source = "offline".into();
        let svc = Services::new(db.clone(), cfg, path.with_extension("json")).await?;
        svc.seed_symbols("PP0").await?;
        let pages: Vec<crate::storage::actual::Page> =
            serde_json::from_slice(&std::fs::read(std::env::var("PP_CAPTURE")?)?)?;
        for (i, page) in pages.iter().enumerate() {
            crate::storage::actual::store(&db, "PP0", page, i > 0).await?;
        }
        let (s, t, r) = svc.zone_work().await?.pop().unwrap();
        assert!(r < 0);
        for _ in 0..8 {
            if svc.observe_zone(&s, t, r).await? {
                break;
            }
        }
        let v = zone::snapshot(&db, &s, true).await?.unwrap();
        assert_eq!(v["contract"], "DCE.pp2705");
        assert_eq!(v["first_main"], "2026-12-22 21:15:00");
        assert_eq!(v["origin"], "2026-11-24 21:15:00");
        assert_eq!(v["caught_up"], true);
        assert_eq!(v["latest"]["n"], 598);
        let bar = v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["ts"] == "2026-12-24 21:15:00")
            .unwrap();
        assert_eq!(bar["open"], 8648.);
        assert_eq!(bar["close"], 8608.);
        assert!(zone::execution_tail(&db, 2)
            .await?
            .iter()
            .all(|r| r.3.warning_ts.as_str() >= "2026-12-22 21:15:00"));
        db.close().await?;
        let _ = std::fs::remove_file(path);
        Ok(())
    }
    #[tokio::test]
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
        // A PORT-02 checkpoint must never be deserialized as native state.
        // Leave the old generation in place until the first successful commit.
        let previous = zone::read(&db, &s).await?.unwrap();
        db.execute_unprepared("UPDATE zone_state SET version='T1.8.2-eng.1',checkpoint=x'00'")
            .await?;
        assert!(zone::read(&db, &s).await?.is_none());
        let (_, count, generation, _) = zone::load(&db, &s).await?;
        assert_eq!((count, generation), (0, 2));
        assert!(svc.observe_zone(&s, t, r2).await?);
        let rebuilt = zone::read(&db, &s).await?.unwrap();
        assert_eq!(rebuilt["generation"], 3);
        assert_eq!(rebuilt["latest"], previous["latest"]);
        assert_eq!(rebuilt["events"], previous["events"]);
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

#[cfg(test)]
mod zone_load;
