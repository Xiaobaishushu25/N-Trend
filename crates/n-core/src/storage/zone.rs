//! Observation tables are disjoint from pattern_events, the outbox and accounts.
//! Retain only the latest contract segment and its change log.
use crate::analyze::zone::{Update, ZoneAnalyzer, VERSION};
use anyhow::{ensure, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait, Value};
use serde_json::json;

pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        "CREATE TABLE IF NOT EXISTS zone_state(
       symbol TEXT PRIMARY KEY, version TEXT NOT NULL, tick REAL NOT NULL,
       generation INTEGER NOT NULL, revision INTEGER NOT NULL, series INTEGER NOT NULL,
       origin TEXT NOT NULL, bar_end TEXT NOT NULL, n INTEGER NOT NULL,
       fingerprint TEXT NOT NULL, caught_up INTEGER NOT NULL,
       checkpoint BLOB NOT NULL, latest TEXT NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS zone_observations(
       symbol TEXT NOT NULL, bar_end TEXT NOT NULL, payload TEXT NOT NULL,
       PRIMARY KEY(symbol,bar_end)
    ) WITHOUT ROWID;",
    )
    .await?;
    Ok(())
}
fn sql(query: &str, args: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, query, args)
}

pub(crate) async fn load(
    db: &DatabaseConnection,
    symbol: &str,
) -> Result<(ZoneAnalyzer, usize, i64, bool)> {
    let row = db
        .query_one(sql(
            "SELECT version,generation,n,fingerprint,checkpoint,
                caught_up AND series=(SELECT COALESCE(SUM(revision),0) FROM market_series_revisions WHERE symbol=?1 AND timeframe IN ('15m','rollovers')) AS current_series
                FROM zone_state WHERE symbol=?1",
            vec![symbol.into()],
        ))
        .await?;
    let mut analyzer = ZoneAnalyzer {
        prior: vec![],
        history_hash: String::new(),
    };
    let (mut count, mut generation) = (0, 0);
    let mut current = false;
    if let Some(row) = row {
        current = row.try_get("", "current_series")?;
        generation = row.try_get("", "generation")?;
        if row.try_get::<String>("", "version")? == VERSION {
            count = row.try_get::<i64>("", "n")?.try_into()?;
            analyzer.prior = row.try_get("", "checkpoint")?;
            analyzer.history_hash = row.try_get("", "fingerprint")?;
        }
    }
    Ok((analyzer, count, generation, current))
}

// Some revisions (e.g. a correction before rollover) leave this segment identical.
pub(crate) async fn confirm(
    db: &DatabaseConnection,
    symbol: &str,
    generation: i64,
    revision: i64,
) -> Result<()> {
    let updated=db.execute(sql("UPDATE zone_state SET caught_up=1,revision=?3,
        series=(SELECT COALESCE(SUM(revision),0) FROM market_series_revisions WHERE symbol=?1 AND timeframe IN ('15m','rollovers'))
        WHERE symbol=?1 AND generation=?2 AND COALESCE((SELECT revision FROM market_history_revisions WHERE symbol=?1),0)=?3",
        vec![symbol.into(),generation.into(),revision.into()])).await?;
    ensure!(
        updated.rows_affected() == 1,
        "stale zone confirmation for {symbol}"
    );
    Ok(())
}

// First statement is a conditional write. Do not upgrade a stale WAL read
// transaction, or keep the write lock while computing/encoding observations.
pub(crate) async fn commit(
    db: &DatabaseConnection,
    symbol: &str,
    tick: f64,
    revision: i64,
    generation: i64,
    u: Update,
) -> Result<()> {
    let mut args = Vec::with_capacity(3 * u.events.len());
    let insert = if u.events.is_empty() {
        None
    } else {
        let query=format!("INSERT INTO zone_observations(symbol,bar_end,payload) VALUES {} ON CONFLICT(symbol,bar_end) DO UPDATE SET payload=excluded.payload",
            vec!["(?,?,?)";u.events.len()].join(","));
        for (ts, event) in u.events {
            args.extend([Value::from(symbol), ts.into(), event.into()])
        }
        Some(sql(&query, args))
    };
    let statement=sql("INSERT INTO zone_state(symbol,version,tick,generation,revision,origin,bar_end,n,fingerprint,caught_up,checkpoint,latest,series)
        SELECT ?1,?2,?3,?4+1,?5,?6,?7,?8,?9,?10,?11,?12,
            (SELECT COALESCE(SUM(revision),0) FROM market_series_revisions WHERE symbol=?1 AND timeframe IN ('15m','rollovers'))
        WHERE COALESCE((SELECT revision FROM market_history_revisions WHERE symbol=?1),0)=?5
          AND COALESCE((SELECT generation FROM zone_state WHERE symbol=?1),0)=?4
          AND EXISTS(SELECT 1 FROM symbols WHERE code=?1 AND enabled=1 AND (tick_size<=0 OR tick_size=?3))
        ON CONFLICT(symbol) DO UPDATE SET version=excluded.version,tick=excluded.tick,
        generation=excluded.generation,revision=excluded.revision,series=excluded.series,origin=excluded.origin,
        bar_end=excluded.bar_end,n=excluded.n,fingerprint=excluded.fingerprint,
        caught_up=excluded.caught_up,checkpoint=excluded.checkpoint,latest=excluded.latest",
        vec![symbol.into(),VERSION.into(),tick.into(),generation.into(),revision.into(),u.origin.into(),
        u.end.into(),(u.count as i64).into(),u.hash.into(),u.caught_up.into(),u.checkpoint.into(),u.latest.into()]);
    let tx = db.begin().await?;
    let changed = tx.execute(statement).await?.rows_affected();
    ensure!(changed == 1, "stale zone snapshot for {symbol}");
    if u.reset {
        tx.execute(sql(
            "DELETE FROM zone_observations WHERE symbol=?",
            vec![symbol.into()],
        ))
        .await?;
    }
    if let Some(insert) = insert {
        tx.execute(insert).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Latest status plus a bounded event tail, never the internal checkpoint.
pub async fn read(db: &DatabaseConnection, symbol: &str) -> Result<Option<serde_json::Value>> {
    snapshot(db, symbol, false).await
}

pub async fn snapshot(
    db: &DatabaseConnection,
    symbol: &str,
    chart: bool,
) -> Result<Option<serde_json::Value>> {
    let tx = db.begin().await?;
    let Some(r)=tx.query_one(sql("SELECT z.version,z.generation,z.tick,z.origin,z.bar_end,z.n,z.caught_up,z.latest,
        z.series=(SELECT COALESCE(SUM(revision),0) FROM market_series_revisions WHERE symbol=z.symbol AND timeframe IN ('15m','rollovers')) AS current_series,
        (s.tick_size>0 AND s.tick_size<>z.tick) AS tick_changed,
        (SELECT MAX(ts) FROM klines WHERE symbol=z.symbol AND timeframe='15m' AND ts<=
            (SELECT MAX(ts) FROM klines WHERE symbol=z.symbol AND timeframe='5m' AND source='raw')) AS visible
        FROM zone_state z JOIN symbols s ON s.code=z.symbol AND s.enabled=1 WHERE z.symbol=? AND z.version=?",
        vec![symbol.into(),VERSION.into()])).await? else {tx.commit().await?;return Ok(None)};
    let rows=tx.query_all(sql("SELECT bar_end,payload FROM zone_observations WHERE symbol=? ORDER BY bar_end DESC LIMIT 50",vec![symbol.into()])).await?;
    let end: String = r.try_get("", "bar_end")?;
    let origin: String = r.try_get("", "origin")?;
    let visible: Option<String> = r.try_get("", "visible")?;
    let current =
        r.try_get::<bool>("", "current_series")? && !r.try_get::<bool>("", "tick_changed")?;
    let bars = if chart && current && visible.as_ref().is_some_and(|ts| ts >= &end) {
        super::repo::klines(&tx, symbol, "15m", Some(600), Some(&end)).await?
    } else {
        Vec::new()
    };
    tx.commit().await?;
    let mut events = Vec::new();
    for row in rows {
        events.push(json!({"bar_end":row.try_get::<String>("","bar_end")?,
            "observation":serde_json::from_str::<serde_json::Value>(&row.try_get::<String>("","payload")?)?}));
    }
    let mut result = json!({"version":VERSION,"symbol":symbol,"timeframe":"15m","price_unit":"ticks",
        "tick":r.try_get::<f64>("","tick")?,"origin":origin,"generation":r.try_get::<i64>("","generation")?,
        "bar_end":end,"latest_closed":visible,"observation_only":true,
        "caught_up":r.try_get::<bool>("","caught_up")? && current && visible.as_ref()==Some(&end),
        "latest":serde_json::from_str::<serde_json::Value>(&r.try_get::<String>("","latest")?)?,"events":events});
    if chart {
        result["rows"] = serde_json::to_value(
            bars.into_iter()
                .filter(|b| b.ts >= origin)
                .collect::<Vec<_>>(),
        )?;
    }
    Ok(Some(result))
}

pub(crate) struct Progress {
    pub symbol: String,
    pub tick: f64,
    pub revision: i64,
    pub end: Option<String>,
    pub n: i64,
    pub generation: i64,
}

/// Indexed summary only. No event tails, state blobs or per-symbol requests.
pub(crate) async fn progress(db: &DatabaseConnection) -> Result<Vec<Progress>> {
    db.query_all(sql(
        "SELECT s.code,s.tick_size,s.variety,z.bar_end,
        COALESCE(z.n,0) n, COALESCE(z.generation,0) generation,COALESCE(h.revision,0) revision
        FROM symbols s LEFT JOIN zone_state z ON z.symbol=s.code AND z.version=?
        LEFT JOIN market_history_revisions h ON h.symbol=s.code
        WHERE s.enabled=1 ORDER BY s.code",
        vec![VERSION.into()],
    ))
    .await?
    .into_iter()
    .map(|row| {
        let symbol: String = row.try_get("", "code")?;
        let tick = crate::precision::effective_tick(
            row.try_get("", "tick_size")?,
            &symbol,
            &row.try_get::<String>("", "variety")?,
        );
        Ok(Progress {
            symbol,
            tick,
            revision: row.try_get("", "revision")?,
            end: row.try_get("", "bar_end")?,
            n: row.try_get("", "n")?,
            generation: row.try_get("", "generation")?,
        })
    })
    .collect()
}

/// Fetch the largest requested horizon once, with a bounded index walk per contract.
pub async fn execution_tail(
    db: &DatabaseConnection,
    lookback: usize,
) -> Result<Vec<(String, i64, String, crate::analyze::zone::Candidate, usize)>> {
    ensure!(
        (1..=64).contains(&lookback),
        "invalid signal history window"
    );
    let window = lookback as i64 - 1;
    let rows=db.query_all(sql(
       "SELECT z.symbol,z.generation,z.tick,z.bar_end,z.n,o.bar_end warning,o.payload
        FROM zone_state z JOIN symbols s ON s.code=z.symbol AND s.enabled=1
        CROSS JOIN zone_observations o ON o.symbol=z.symbol AND o.bar_end IN (
           SELECT e.bar_end FROM zone_observations e WHERE e.symbol=z.symbol
           ORDER BY e.bar_end DESC LIMIT ?2)
        WHERE z.caught_up=1 AND z.version=?1 AND (s.tick_size<=0 OR s.tick_size=z.tick)
          AND z.series=(SELECT coalesce(sum(revision),0) FROM market_series_revisions WHERE symbol=z.symbol AND timeframe IN ('15m','rollovers'))
          AND o.bar_end BETWEEN z.origin AND z.bar_end
          AND (json_extract(o.payload,'$.verdict.accepted')=1 OR json_extract(o.payload,'$.rc5') IS NOT NULL OR json_extract(o.payload,'$.verdict.re1') IS NOT NULL)
        ORDER BY z.symbol,o.bar_end",vec![VERSION.into(),(window+1).into()])).await?;
    let mut result = Vec::new();
    for r in rows {
        let payload: serde_json::Value =
            serde_json::from_str(&r.try_get::<String>("", "payload")?)?;
        let n = r.try_get::<i64>("", "n")?;
        let Some(age) = payload["n"]
            .as_i64()
            .filter(|i| *i >= 460 && *i <= n)
            .map(|i| n - i)
            .filter(|i| *i <= window)
        else {
            continue;
        };
        let symbol: String = r.try_get("", "symbol")?;
        let ts: String = r.try_get("", "warning")?;
        let tick: f64 = r.try_get("", "tick")?;
        let mut signals = crate::analyze::zone::candidates(&symbol, &ts, tick, &payload)?;
        if let Some(probes) = payload["verdict"]["re1"].as_array() {
            for x in probes {
                let mut probe = x.clone();
                probe["direction"] = json!(if x["side"] == 1 { "空" } else { "多" });
                probe["tags"] = json!(["RE1"]);
                probe["accepted"] = json!(true);
                signals.extend(crate::analyze::zone::candidates(
                    &symbol,
                    &ts,
                    tick,
                    &json!({"verdict":probe}),
                )?);
            }
        }
        for signal in signals {
            result.push((
                symbol.clone(),
                r.try_get("", "generation")?,
                r.try_get("", "bar_end")?,
                signal,
                age as usize,
            ));
        }
    }
    Ok(result)
}

pub async fn current_generations(
    db: &DatabaseConnection,
) -> Result<std::collections::HashMap<String, i64>> {
    db.query_all(sql("SELECT z.symbol,z.generation FROM zone_state z JOIN symbols s ON s.code=z.symbol AND s.enabled=1
        WHERE z.caught_up=1 AND z.version=? AND (s.tick_size<=0 OR s.tick_size=z.tick)
          AND z.series=(SELECT coalesce(sum(revision),0) FROM market_series_revisions WHERE symbol=z.symbol AND timeframe IN ('15m','rollovers'))",
        vec![VERSION.into()])).await?.into_iter().map(|r|Ok((r.try_get("","symbol")?,r.try_get("","generation")?))).collect()
}
