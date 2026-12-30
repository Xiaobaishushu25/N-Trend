use super::*;
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use std::path::Path;

fn report(label: &str, mut samples: Vec<u128>) {
    samples.sort_unstable();
    eprintln!(
        "{label} samples={} p95_us={} max_us={}",
        samples.len(),
        samples[(samples.len() * 95 - 1) / 100],
        samples.last().unwrap()
    );
}

async fn seed(db: &DatabaseConnection, ts: &str, count: usize) -> Result<()> {
    db.execute_unprepared(&format!("BEGIN;
        WITH RECURSIVE t(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM t WHERE i<{count}-1)
        INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source)
        SELECT code,'15m',datetime('{ts}',printf('-%d minutes',i*15)),(1000+i%11)*tick_size,1020*tick_size,998*tick_size,1004*tick_size,1,1,'derived' FROM t CROSS JOIN symbols;
        INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source)
        SELECT code,'5m',datetime('{ts}',printf('-%d minutes',column1)),1000*tick_size,1020*tick_size,998*tick_size,1004*tick_size,1,1,'raw' FROM (VALUES (0),(5),(10)) CROSS JOIN symbols;
        COMMIT;")).await?;
    Ok(())
}

fn wal(path: &Path) -> u64 {
    std::fs::metadata(path.with_extension("db-wal")).map_or(0, |m| m.len())
}

#[tokio::test]
async fn zone_monitor_distinguishes_empty_retry_and_disabled() -> Result<()> {
    let db = crate::storage::connect(Path::new(":memory:")).await?;
    let mut config = Config::default();
    config.data_source.primary_source = "offline".into();
    let svc = Services::new(
        db.clone(),
        config,
        std::env::temp_dir().join("zone-monitor.json"),
    )
    .await?;
    svc.seed_symbols("RB0").await?;
    let stop = AtomicBool::new(false);
    assert_eq!(svc.zone_status().await?["health"], "waiting");
    svc.zone_cycle(&stop).await?;
    assert_eq!(svc.zone_status().await?["rows"][0]["state"], "empty");
    seed(&db, "2026-11-20 14:30:00", 20).await?;
    assert_eq!(svc.zone_status().await?["rows"][0]["state"], "queued");
    svc.zone_cycle(&stop).await?;
    assert_eq!(svc.zone_status().await?["rows"][0]["state"], "warmup");
    db.execute_unprepared("DELETE FROM klines WHERE timeframe='5m' AND ts='2026-11-20 14:25:00'")
        .await?;
    svc.zone_cycle(&stop).await?;
    svc.zone_cycle(&stop).await?;
    let status = svc.zone_status().await?;
    assert_eq!(status["rows"][0]["state"], "retry");
    assert_eq!(status["rows"][0]["failures"], 1);
    db.execute_unprepared("UPDATE symbols SET enabled=0")
        .await?;
    svc.zone_cycle(&stop).await?;
    assert_eq!(svc.zone_status().await?["rows"], serde_json::json!([]));
    assert!(svc.zone_monitor.read().await.rows.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "synthetic all-symbol WAL load"]
async fn zone_all_symbols_concurrent() -> Result<()> {
    let path = std::env::temp_dir().join(format!("zone-load-{}.db", uuid::Uuid::new_v4()));
    let db = crate::storage::connect(&path).await?;
    let reader = crate::storage::connect_chart_reader(&path).await?;
    let mut config = Config::default();
    config.data_source.primary_source = "offline".into();
    let svc = Services::new(db.clone(), config, path.with_extension("json"))
        .await?
        .with_chart_reader(reader);
    let review =
        crate::review::ReviewEngine::new(crate::storage::connect_review_pool(&path).await?);
    let list = include_str!("../../../../../symbols.txt");
    let symbols = crate::fetch::kline::parse_symbol_list(list);
    let total = symbols.len();
    assert_eq!(svc.seed_symbols(list).await?, total);
    assert!(total > 0);
    let stop = AtomicBool::new(false);
    for (ts, count) in [
        ("2026-11-20 14:30:00", 600),
        ("2026-11-20 14:45:00", 1),
        ("2026-11-20 15:00:00", 1),
    ] {
        seed(&db, ts, count).await?;
        let before = wal(&path);
        let start = Instant::now();
        let done = AtomicBool::new(false);
        let scan = async {
            let result = async {
                let mut rounds = 1;
                while svc.zone_cycle(&stop).await? {
                    rounds += 1;
                    assert!(rounds <= 3)
                }
                let mut cursor = String::new();
                let mut steps = 0;
                let begin = Instant::now();
                while review
                    .strategy_step_for(&svc, &mut cursor, "2026-11-20".into())
                    .await?
                {
                    steps += 1;
                    assert!(steps <= total);
                }
                assert_eq!(steps, total);
                eprintln!(
                    "strategy_review {ts} symbols={steps} elapsed_ms={}",
                    begin.elapsed().as_millis()
                );
                Ok::<_, anyhow::Error>(rounds)
            }
            .await;
            done.store(true, Ordering::Release);
            result
        };
        let query = |lane: usize| {
            let review = &review;
            let svc = &svc;
            let symbols = &symbols;
            let done = &done;
            async move {
                let mut timings = vec![];
                loop {
                    let t = Instant::now();
                    let page = review
                        .strategy_review(serde_json::from_value(
                            serde_json::json!({"strategy":"key_zone","mode":"continuous"}),
                        )?)
                        .await?;
                    assert!(page.items.len() <= 50);
                    if lane == 0 {
                        let tail = zone::execution_tail(svc.chart_reader(), 2).await?;
                        assert!(tail.iter().all(|r| r.4 < 2));
                        assert!(
                            zone::current_generations(svc.chart_reader()).await?.len() <= total
                        );
                    }
                    let status = svc.zone_status().await?;
                    assert_eq!(status["rows"].as_array().unwrap().len(), total);
                    let sym = &symbols[(timings.len() + lane) % total];
                    if let Some(detail) = zone::snapshot(svc.chart_reader(), sym, true).await? {
                        let rows = detail["rows"].as_array().unwrap();
                        assert!(rows.len() <= 600);
                        if detail["caught_up"] == true {
                            assert_eq!(rows.last().unwrap()["ts"], detail["bar_end"]);
                        }
                    }
                    let _ = svc.shared_bars_for(sym, "15m").await?;
                    timings.push(t.elapsed().as_micros());
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
                Ok::<_, anyhow::Error>(timings)
            }
        };
        let writer = async {
            let mut samples = vec![];
            while !done.load(Ordering::Acquire) {
                let t = Instant::now();
                db.execute_unprepared("INSERT INTO settings(key,value) VALUES('probe','1') ON CONFLICT(key) DO UPDATE SET value=CAST(value AS INTEGER)+1").await?;
                samples.push(t.elapsed().as_micros());
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Ok::<_, anyhow::Error>(samples)
        };
        let n = async {
            let mut times = vec![];
            for (s, t, _) in svc.zone_work().await? {
                let begin = Instant::now();
                let bars = svc.shared_bars_for(&s, "15m").await?;
                let from = bars.len() - count;
                let snap = SharedSnapshot::closed(&s, t, bars);
                let _ = svc.analysis.run(NPatternAnalyzer, &snap, from).await?;
                times.push(begin.elapsed().as_micros());
            }
            Ok::<_, anyhow::Error>(times)
        };
        let (rounds, reads1, reads2, writes, other) =
            tokio::join!(scan, query(0), query(7), writer, n);
        let elapsed = start.elapsed();
        let status = svc.zone_status().await?;
        for row in status["rows"].as_array().unwrap() {
            assert!(
                row["state"] == "ready" && row["bar_end"] == ts && row["failures"] == 0,
                "{row}"
            );
        }
        let read = reads1?.into_iter().chain(reads2?).collect();
        let stats = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT SUM(length(checkpoint)) bytes, SUM(generation) writes FROM zone_state",
            ))
            .await?
            .unwrap();
        let generations = stats.try_get::<i64>("", "writes")?;
        eprintln!("end={ts} symbols={total} rounds={} elapsed_ms={} checkpoint_bytes={} wal_before={before} wal_after={} buffers={:?}",rounds?,elapsed.as_millis(),stats.try_get::<i64>("","bytes")?,wal(&path),svc.history_buffer_bytes());
        report("read", read);
        report("write", writes?);
        report("N", other?);
        assert!(!svc.zone_cycle(&stop).await?);
        assert_eq!(
            zone::progress(svc.chart_reader())
                .await?
                .iter()
                .map(|p| p.generation)
                .sum::<i64>(),
            generations
        );
    }
    assert!(db
        .query_one(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT 1 FROM pattern_events LIMIT 1"
        ))
        .await?
        .is_none());
    drop(svc);
    db.close().await?;
    let _ = std::fs::remove_file(path);
    Ok(())
}
