//! Independent Tq instrument history. Never mix continuous prices into a contract.
use crate::{
    analyze::model::Bar,
    fetch::{kline::Kline, TqBridgeClient},
};
use anyhow::{ensure, Context, Result};
use chrono::{NaiveDateTime, Timelike};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait, Value};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

type Minute = (i64, String, f64, f64, f64, f64, f64, f64);
#[derive(Deserialize, Serialize)]
pub struct Page {
    contract: String,
    delivery: i64,
    tick: f64,
    #[serde(default)]
    multiple: i64,
    day: String,
    boundary: String,
    #[serde(default)]
    transitions: Vec<(String, String, String)>,
    rows: Vec<Minute>,
}
fn sql(q: &str, a: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, q, a)
}
pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared("
 CREATE TABLE IF NOT EXISTS actual_mappings(symbol TEXT PRIMARY KEY,changes TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS archived_rollovers AS SELECT * FROM rollovers WHERE 0;
 CREATE UNIQUE INDEX IF NOT EXISTS archived_rollover_key ON archived_rollovers(symbol,ts);
 CREATE TABLE IF NOT EXISTS actual_bars(
   instrument TEXT NOT NULL, tf INTEGER NOT NULL, ts TEXT NOT NULL,
   open REAL NOT NULL, high REAL NOT NULL, low REAL NOT NULL, close REAL NOT NULL,
   volume REAL NOT NULL, hold REAL NOT NULL, serial INTEGER NOT NULL,
   source TEXT NOT NULL DEFAULT 'tqsdk', updated TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
   revision INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(instrument,tf,ts)
 ) WITHOUT ROWID;
 CREATE TABLE IF NOT EXISTS actual_segments(
    symbol TEXT NOT NULL, day TEXT NOT NULL, instrument TEXT NOT NULL, contract TEXT NOT NULL,
    delivery INTEGER NOT NULL, boundary TEXT NOT NULL, tick REAL NOT NULL,
    PRIMARY KEY(symbol,day)
 ) WITHOUT ROWID;
 CREATE TABLE IF NOT EXISTS actual_heads(
   symbol TEXT PRIMARY KEY, instrument TEXT NOT NULL, contract TEXT NOT NULL, day TEXT NOT NULL,
   boundary TEXT NOT NULL, tick REAL NOT NULL, revision INTEGER NOT NULL, last_minute TEXT NOT NULL,
   ready INTEGER NOT NULL, first_main TEXT, checked TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
 ) WITHOUT ROWID;
 CREATE VIEW IF NOT EXISTS strategy_klines AS
 SELECT h.symbol,b.tf||'m' timeframe,b.ts,b.open,b.high,b.low,b.close,b.volume,b.hold,
        CASE WHEN b.tf=5 THEN 'raw' ELSE 'derived' END source
 FROM actual_heads h JOIN actual_bars b ON b.instrument=h.instrument
 WHERE h.ready AND b.tf IN (5,15,60)
 UNION ALL SELECT k.symbol,k.timeframe,k.ts,k.open,k.high,k.low,k.close,k.volume,k.hold,k.source FROM klines k WHERE NOT EXISTS(SELECT 1 FROM actual_heads WHERE symbol=k.symbol);
 -- A review of a closed trade keeps its original instrument, even after a roll.
 CREATE VIEW IF NOT EXISTS review_klines AS
 SELECT a.symbol,b.tf||'m' timeframe,b.ts,b.open,b.high,b.low,b.close,b.volume,b.hold,
        CASE WHEN b.tf=5 THEN 'raw' ELSE 'derived' END source
 FROM actual_segments a JOIN actual_bars b ON b.instrument=a.instrument
 WHERE b.tf IN (5,15) AND b.ts>a.boundary AND b.ts<=coalesce(
    (SELECT min(n.boundary) FROM actual_segments n WHERE n.symbol=a.symbol AND n.day>a.day),'9999')
 UNION ALL SELECT k.symbol,k.timeframe,k.ts,k.open,k.high,k.low,k.close,k.volume,k.hold,k.source FROM klines k WHERE k.ts<=coalesce(
    (SELECT min(a.boundary) FROM actual_segments a WHERE a.symbol=k.symbol),'9999');
 CREATE VIEW IF NOT EXISTS zone_inputs AS SELECT s.code symbol,coalesce(a.tick,s.tick_size) tick,
 coalesce(-a.revision,h.revision,0) revision,coalesce(-a.revision,(SELECT coalesce(sum(revision),0) FROM market_series_revisions WHERE symbol=s.code AND timeframe IN ('15m','rollovers'))) series,
 a.instrument,a.contract,a.first_main,a.ready FROM symbols s LEFT JOIN actual_heads a ON a.symbol=s.code LEFT JOIN market_history_revisions h ON h.symbol=s.code;
 ").await?;
    Ok(())
}

fn dt(t: &str) -> Result<NaiveDateTime> {
    Ok(NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S")?)
}
fn aggregate(minutes: &[Kline], size: usize) -> Result<Vec<Kline>> {
    let mut out = Vec::new();
    for (i, b) in minutes.iter().enumerate() {
        let end = dt(&b.datetime)?;
        // The day sessions close at 10:15 and 11:30, the longest night at 02:30.
        // Do not join candles across either rest. Minutes are labelled by end.
        let width = if size == 60 {
            match (end.hour(), end.minute()) {
                (10, 15) => 15,
                (2, 30) | (11, 30) | (11, 0) | (14, 0) => 30,
                (_, 0) => 60,
                _ => continue,
            }
        } else if end.minute() as usize % size == 0 {
            size
        } else {
            continue;
        };
        if i + 1 < width {
            continue;
        }
        let start = i + 1 - width;
        let slice = &minutes[start..=i];
        if end - dt(&slice[0].datetime)? != chrono::Duration::minutes(width as i64 - 1) {
            continue;
        }
        out.push(Kline {
            datetime: b.datetime.clone(),
            open: slice[0].open,
            high: slice
                .iter()
                .map(|x| x.high)
                .fold(f64::NEG_INFINITY, f64::max),
            low: slice.iter().map(|x| x.low).fold(f64::INFINITY, f64::min),
            close: b.close,
            volume: slice.iter().map(|x| x.volume).sum(),
            hold: b.hold,
        });
    }
    Ok(out)
}
async fn write(c: &impl ConnectionTrait, key: &str, tf: i64, rows: &[Minute]) -> Result<bool> {
    if rows.is_empty() {
        return Ok(false);
    }
    let r=c.execute(sql("INSERT INTO actual_bars(instrument,tf,serial,ts,open,high,low,close,volume,hold,source)
 SELECT ?1,?2,value->>0,value->>1,value->>2,value->>3,value->>4,value->>5,value->>6,value->>7,
 CASE WHEN ?2=1 THEN 'tqsdk' ELSE '1m' END FROM json_each(?3) WHERE true
 ON CONFLICT(instrument,tf,ts) DO UPDATE SET open=excluded.open,high=excluded.high,low=excluded.low,close=excluded.close,
 volume=excluded.volume,hold=excluded.hold,serial=excluded.serial,updated=CURRENT_TIMESTAMP,revision=revision+1
 WHERE (open,high,low,close,volume,hold,serial)<>(excluded.open,excluded.high,excluded.low,excluded.close,excluded.volume,excluded.hold,excluded.serial)",
 vec![key.into(),tf.into(),serde_json::to_string(rows)?.into()])).await?;
    Ok(r.rows_affected() > 0)
}
fn read_bar(r: sea_orm::QueryResult) -> Result<Kline> {
    Ok(Kline {
        datetime: r.try_get("", "ts")?,
        open: r.try_get("", "open")?,
        high: r.try_get("", "high")?,
        low: r.try_get("", "low")?,
        close: r.try_get("", "close")?,
        volume: r.try_get("", "volume")?,
        hold: r.try_get("", "hold")?,
    })
}
pub(crate) async fn store(db: &DatabaseConnection, s: &str, p: &Page, back: bool) -> Result<()> {
    let k = format!("{}@{}", p.contract, p.delivery);
    let first = p.rows.first().context("empty contract")?;
    let last = p.rows.last().unwrap();
    ensure!(
        p.tick.is_finite()
            && p.tick > 0.
            && p.contract.split_once('.').is_some_and(|(_, name)| name
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .eq_ignore_ascii_case(s.trim_end_matches('0'))),
        "wrong instrument"
    );
    ensure!(
        p.rows
            .windows(2)
            .all(|a| a[0].0 + 1 == a[1].0 && a[0].1 < a[1].1),
        "nonconsecutive Tq serials"
    );
    for (_, t, o, h, l, c, v, oi) in &p.rows {
        ensure!(
            dt(t)?.second() == 0
                && *l > 0.
                && *h >= o.max(*c)
                && *l <= o.min(*c)
                && *v >= 0.
                && *oi >= 0.,
            "invalid minute"
        );
    }
    if !back {
        if let Some((boundary, _, next)) = p.transitions.last() {
            ensure!(
                *boundary == p.boundary && p.contract.rsplit('.').next() == Some(next.as_str()),
                "invalid contract mapping"
            );
        }
    }
    let tx = db.begin().await?;
    if back {
        let link = tx
            .query_one(sql(
                "SELECT serial FROM actual_bars WHERE instrument=? AND tf=1 AND ts=?",
                vec![k.clone().into(), last.1.clone().into()],
            ))
            .await?;
        ensure!(
            link.is_some_and(|row| row.try_get::<i64>("", "serial").ok() == Some(last.0)),
            "backfill does not join existing minutes"
        );
    }
    let changed = write(&tx, &k, 1, &p.rows).await?;
    let mut derived = false;
    if changed {
        let lo = (dt(&first.1)? - chrono::Duration::minutes(60)).to_string();
        let hi = (dt(&last.1)? + chrono::Duration::minutes(60)).to_string();
        let mins=tx.query_all(sql("SELECT * FROM actual_bars WHERE instrument=? AND tf=1 AND ts BETWEEN ? AND ? ORDER BY ts",vec![k.clone().into(),lo.into(),hi.into()])).await?.into_iter().map(read_bar).collect::<Result<Vec<_>>>()?;
        for tf in [5, 15, 60] {
            let bars = aggregate(&mins, tf)?
                .into_iter()
                .map(|b| {
                    (
                        0, b.datetime, b.open, b.high, b.low, b.close, b.volume, b.hold,
                    )
                })
                .collect::<Vec<_>>();
            let diff = write(&tx, &k, tf as i64, &bars).await?;
            derived |= diff;
        }
    }
    if !back {
        ensure!(
            dt(&p.boundary)? < dt(&last.1)? && !p.day.is_empty(),
            "unconfirmed session"
        );
        tx.execute(sql("INSERT INTO actual_segments VALUES(?,?,?,?,?,?,?) ON CONFLICT(symbol,day) DO UPDATE SET instrument=excluded.instrument,contract=excluded.contract,delivery=excluded.delivery,boundary=excluded.boundary,tick=excluded.tick WHERE instrument<>excluded.instrument OR tick<>excluded.tick OR boundary<>excluded.boundary",
    vec![s.into(),p.day.clone().into(),k.clone().into(),p.contract.clone().into(),p.delivery.into(),p.boundary.clone().into(),p.tick.into()])).await?;
        let accepted=tx.execute(sql("INSERT INTO actual_heads(symbol,instrument,contract,day,boundary,tick,revision,last_minute,ready)
    VALUES(?,?,?,?,?,?,1,?,0) ON CONFLICT(symbol) DO UPDATE SET
    revision=revision+(instrument<>excluded.instrument OR day<>excluded.day OR tick<>excluded.tick OR boundary<>excluded.boundary),
    instrument=excluded.instrument,contract=excluded.contract,day=excluded.day,boundary=excluded.boundary,tick=excluded.tick,last_minute=excluded.last_minute,checked=CURRENT_TIMESTAMP
    WHERE excluded.day>=day AND (excluded.instrument<>instrument OR excluded.last_minute>=last_minute)",
    vec![s.into(),k.clone().into(),p.contract.clone().into(),p.day.clone().into(),p.boundary.clone().into(),p.tick.into(),last.1.clone().into()])).await?;
        ensure!(accepted.rows_affected() == 1, "stale contract page");
        super::instrument_specs::observe_tq(&tx, s, &k, p.tick, p.multiple).await?;
    }
    if changed || !back {
        tx.execute(sql("WITH bounds AS (SELECT boundary,(SELECT min(ts) FROM actual_bars WHERE instrument=?1 AND tf=15 AND ts>h.boundary) begin,
    coalesce((SELECT ts FROM actual_bars WHERE instrument=?1 AND tf=15 AND ts<=h.boundary ORDER BY ts DESC LIMIT 1 OFFSET 459),
       CASE WHEN (SELECT serial FROM actual_bars WHERE instrument=?1 AND tf=1 ORDER BY ts LIMIT 1)=0
       THEN (SELECT min(ts) FROM actual_bars WHERE instrument=?1 AND tf=15) END) warm
    FROM actual_heads h WHERE symbol=?2 AND instrument=?1),
    status AS (SELECT begin, warm IS NOT NULL AND begin IS NOT NULL AND
      (SELECT max(serial)-min(serial)+1=count(*) FROM actual_bars WHERE instrument=?1 AND tf=1 AND ts>datetime(warm,'-15 minutes')) ok FROM bounds)
    UPDATE actual_heads SET first_main=(SELECT begin FROM status),ready=(SELECT ok FROM status),
    revision=revision+(?3 OR ready<>(SELECT ok FROM status) OR first_main IS NOT (SELECT begin FROM status))
    WHERE symbol=?2 AND instrument=?1",vec![k.into(),s.into(),derived.into()])).await?;
    }
    // Retire inferred markers once per symbol, keeping a local audit copy.
    if !back && !p.transitions.is_empty() {
        let map = serde_json::to_string(&p.transitions)?;
        let updated = tx.execute(sql("INSERT INTO actual_mappings(symbol,changes) VALUES(?,?)
          ON CONFLICT(symbol) DO UPDATE SET changes=excluded.changes WHERE changes<>excluded.changes",
          vec![s.into(),map.into()])).await?;
        if updated.rows_affected() > 0 {
            tx.execute(sql(
                "INSERT OR IGNORE INTO archived_rollovers SELECT * FROM rollovers WHERE symbol=?",
                vec![s.into()],
            ))
            .await?;
            tx.execute(sql("DELETE FROM rollovers WHERE symbol=?", vec![s.into()]))
                .await?;
        }
    }
    if changed || !back {
        // Historical chart markers use Tq trading-day boundaries. The active
        // segment uses the actual 5m close only once its left edge is known.
        tx.execute(sql("WITH transitions AS (
            SELECT value->>0 boundary,value->>1 prev,value->>2 next,
                   lead(value->>0) OVER (ORDER BY key) stop
            FROM actual_mappings,json_each(changes) WHERE symbol=?1
        ), markers AS (
            SELECT prev,next,CASE WHEN t.stop IS NULL THEN
              (SELECT min(ts) FROM actual_bars WHERE instrument=h.instrument AND tf=5 AND ts>t.boundary AND h.ready AND h.boundary=t.boundary)
            ELSE (SELECT min(ts) FROM klines WHERE symbol=?1 AND timeframe='5m' AND ts>t.boundary AND ts<t.stop AND ts<datetime(t.boundary,'+10 days')) END start
            FROM transitions t JOIN actual_heads h ON h.symbol=?1
        )
        INSERT INTO rollovers(symbol,ts,from_contract,to_contract,confirmed,created_at,updated_at)
        SELECT ?1,start,prev,next,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM markers WHERE start IS NOT NULL
        ON CONFLICT(symbol,ts) DO UPDATE SET from_contract=excluded.from_contract,to_contract=excluded.to_contract,confirmed=1,updated_at=CURRENT_TIMESTAMP
        WHERE from_contract<>excluded.from_contract OR to_contract<>excluded.to_contract OR confirmed=0",vec![s.into()])).await?;
    }
    // Close only open signal records. Positions remain bound to their own
    // instruments. Never reprice a previous signal using the new history.
    tx.execute(sql("UPDATE pattern_events AS e SET
          outcome=CASE WHEN e.state='pending' THEN 'rollover' ELSE NULL END,
          state=CASE WHEN e.state='pending' THEN 'expired' ELSE 'rollover' END,
          exit_reason='rollover',exit_ts=h.first_main,last_advance_ts=h.first_main,updated_at=CURRENT_TIMESTAMP
          FROM actual_heads h WHERE e.symbol=?1 AND h.symbol=e.symbol AND h.ready
          AND e.state IN ('pending','triggered') AND e.warning_ts<=h.boundary",
          vec![s.into()])).await?;
    tx.commit().await?;
    Ok(())
}

async fn sync(db: &DatabaseConnection, tq: &TqBridgeClient, s: &str, archive: bool) -> Result<()> {
    let head=db.query_one(sql("SELECT contract,last_minute,ready,checked,
 (SELECT ts FROM actual_bars WHERE instrument=h.instrument AND tf=1 ORDER BY ts LIMIT 1) oldest,
 (SELECT serial FROM actual_bars WHERE instrument=h.instrument AND tf=1 ORDER BY ts LIMIT 1) first_id,
 CASE WHEN h.ready=0 THEN (SELECT ts FROM actual_bars a WHERE instrument=h.instrument AND tf=1 AND serial>0 AND serial<>(SELECT serial+1 FROM actual_bars WHERE instrument=a.instrument AND tf=1 AND ts<a.ts ORDER BY ts DESC LIMIT 1) ORDER BY ts DESC LIMIT 1) END gap
 FROM actual_heads h WHERE symbol=?",vec![s.into()])).await?;
    let mut contract = String::new();
    let mut tail = false;
    let mut before = None;
    if let Some(h) = head {
        contract = h.try_get("", "contract")?;
        let now = chrono::Utc::now().naive_utc();
        let age = now - dt(&h.try_get::<String>("", "checked")?)?;
        let end = dt(&h.try_get::<String>("", "last_minute")?)?;
        tail = age.num_minutes() < 90
            || now + chrono::Duration::hours(8) - end < chrono::Duration::minutes(105);
        if age.num_seconds() < 45 && !(now.second() < 12 && age.num_seconds() > 12) {
            before = h.try_get::<Option<String>>("", "gap")?;
            if before.is_none()
                && (archive && !crate::scheduler::is_trading_time(&chrono::Local::now())
                    || !h.try_get::<bool>("", "ready")?)
                && h.try_get::<i64>("", "first_id")? > 0
            {
                before = Some(h.try_get::<String>("", "oldest")?);
            }
            if before.is_none() {
                return Ok(());
            }
        }
    }
    let p = tq
        .contract_page(s, &contract, tail, before.as_deref())
        .await?;
    let back = p.day.is_empty();
    if back {
        ensure!(
            p.contract == contract
                && before.is_some_and(|ts| p.rows.first().is_some_and(|r| r.1 < ts)),
            "stalled history page"
        )
    }
    store(db, s, &p, back).await
}
pub async fn cycle(db: &DatabaseConnection, tq: &TqBridgeClient) -> Result<()> {
    let rows=db.query_all(sql("SELECT code,coalesce(h.ready,0) ready FROM symbols s LEFT JOIN actual_heads h ON h.symbol=s.code WHERE s.enabled=1 AND s.code LIKE '%0' AND substr(s.code,1,length(s.code)-1) NOT GLOB '*[0-9]*' ORDER BY code",vec![])).await?;
    // Use a rotating archive slot so a long-listed product never starves its peers.
    let slot = (chrono::Utc::now().timestamp() as usize / 5) % rows.len().max(1);
    for (index, r) in rows.into_iter().enumerate() {
        let s: String = r.try_get("", "code")?;
        let idle = index == slot && r.try_get::<bool>("", "ready")?;
        match sync(db, tq, &s, idle).await {
            Ok(()) => {}
            Err(e) => tracing::warn!(%s,"actual contract sync deferred: {e:#}"),
        }
    }
    Ok(())
}
pub async fn feed(db: &DatabaseConnection, s: &str, tf: i64, all: bool) -> Result<Vec<Kline>> {
    db.query_all(sql("SELECT b.* FROM actual_heads a JOIN actual_bars b ON b.instrument=a.instrument AND b.tf=?2
 WHERE a.symbol=?1 AND (?3 OR (a.ready AND b.ts>= coalesce((SELECT ts FROM actual_bars WHERE instrument=a.instrument AND tf=15 AND ts<=a.boundary ORDER BY ts DESC LIMIT 1 OFFSET 459),''))) ORDER BY b.ts",
 vec![s.into(),tf.into(),all.into()])).await?.into_iter().map(read_bar).collect()
}
pub async fn history(db: &DatabaseConnection, s: &str) -> Result<Arc<Vec<Bar>>> {
    let rows = feed(db, s, 15, false).await?;
    ensure!(!rows.is_empty(), "actual history pending: {s}");
    let mut bars = Vec::with_capacity(rows.len());
    for b in rows {
        bars.push(Bar {
            dt: crate::service::parse_dt(&b.datetime).context("bad contract time")?,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
            hold: b.hold,
            rollover: false,
        });
    }
    Ok(Arc::new(bars))
}
/// Active instruments use the same local minutes as the scanners. A held
/// non-main instrument still needs its own live quotes after the switch.
pub async fn contract_tail(
    db: &DatabaseConnection,
    data: &crate::fetch::HybridDataSource,
    contract: &str,
) -> Result<Vec<Kline>> {
    let code = contract.rsplit('.').next().unwrap_or(contract);
    let row=db.query_one(sql("SELECT symbol FROM actual_heads WHERE substr(contract,instr(contract,'.')+1)=? COLLATE NOCASE",vec![code.into()])).await?;
    if let Some(row) = row {
        let symbol: String = row.try_get("", "symbol")?;
        return db.query_all(sql("SELECT * FROM (SELECT b.* FROM actual_heads h JOIN actual_bars b ON h.instrument=b.instrument WHERE h.symbol=? AND substr(h.contract,instr(h.contract,'.')+1)=? COLLATE NOCASE AND b.tf=5 ORDER BY b.ts DESC LIMIT 240) ORDER BY ts",vec![symbol.into(),code.into()])).await?.into_iter().map(read_bar).collect();
    }
    data.fetch_tq_minute(contract, "5m", 240).await
}

pub(crate) async fn strategy_tail(
    db: &DatabaseConnection,
    symbol: &str,
    limit: i64,
) -> Result<Vec<super::entities::klines::Model>> {
    use sea_orm::FromQueryResult;
    Ok(super::entities::klines::Model::find_by_statement(sql(
        "SELECT * FROM (SELECT * FROM strategy_klines WHERE symbol=? AND timeframe='5m' AND source='raw' ORDER BY ts DESC LIMIT ?) ORDER BY ts",
        vec![symbol.into(),limit.into()])).all(db).await?)
}

pub async fn active_contracts(
    db: &DatabaseConnection,
) -> Result<std::collections::HashMap<String, String>> {
    db.query_all(sql("SELECT symbol,contract FROM actual_heads", vec![]))
        .await?
        .into_iter()
        .map(|r| {
            let name: String = r.try_get("", "contract")?;
            Ok((
                r.try_get("", "symbol")?,
                name.rsplit('.').next().unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

pub async fn strategy_revision(db: &DatabaseConnection, s: &str) -> Result<i64> {
    match head(db, s).await? {
        Some((_, rev, _)) => Ok(-rev),
        None => super::cache_revisions::market_history_revision(db, s).await,
    }
}

pub async fn head(db: &DatabaseConnection, s: &str) -> Result<Option<(String, i64, String)>> {
    db.query_one(sql("SELECT contract,revision,CASE WHEN ready THEN coalesce(first_main,'') ELSE '' END first_main FROM actual_heads WHERE symbol=?",vec![s.into()])).await?.map(|r|Ok((r.try_get("","contract")?,r.try_get("","revision")?,r.try_get("","first_main")?))).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn actual_contract_minutes_rollover_and_repair() -> Result<()> {
        let file = std::env::temp_dir().join(format!("actual-{}.db", uuid::Uuid::new_v4()));
        let db = crate::storage::connect(&file).await?;
        db.execute_unprepared(
            "INSERT INTO rollovers VALUES('PP0','2026-12-01 09:05:00','old','guess',1,'','');
            INSERT INTO pattern_events (
                id, symbol, direction, grade, level, s0_ts, s0_price, s1_ts, s1_price,
                s2_ts, s2_price, a_move, b_move, a_bars, b_bars, retracement,
                warning_ts, detected_at, warning_kind, entry_score, entry_score_dims,
                entry, stop, target, risk, rr, state, last_advance_ts,
                hold_score_history, created_at, updated_at
             ) VALUES (
                201, 'PP0', 'up', 'A级', 'fine', '2025-01-01 09:15:00', 3000,
                '2025-01-01 09:30:00', 3050, '2025-01-01 09:45:00', 3020,
                50, 30, 1, 1, 0.6, '2026-12-05 14:30:00', '2026-12-05 14:30:00',
                'wick', 4.0, '{}', 3100, 3020, 3200, 80, 1.25, 'pending',
                '2026-12-05 14:30:00', '[]', '2026-12-05 14:30:00', '2026-12-05 14:30:00'
             );
            INSERT INTO klines VALUES('PP0','5m','2026-12-05 18:05:00',999,999,999,999,1,1,'raw');",
        )
        .await?;
        let mut config = crate::config::Config::default();
        config.data_source.primary_source = "tq".into();
        let services =
            crate::service::Services::new(db.clone(), config, file.with_extension("toml")).await?;
        assert!(services.shared_raw_for("PP0").await?.is_empty());
        let start = dt("2026-11-30 21:59:00")?;
        let mut p = Page {
            contract: "DCE.pp2705".into(),
            delivery: 202705,
            tick: 1.,
            multiple: 5,
            day: "2026-12-07".into(),
            boundary: "2026-12-05 18:00:00".into(),
            transitions: vec![(
                "2026-12-05 18:00:00".into(),
                "pp2701".into(),
                "pp2705".into(),
            )],
            rows: (0..7005)
                .map(|i| {
                    (
                        i,
                        (start + chrono::Duration::minutes(i + 1)).to_string(),
                        100.,
                        103.,
                        97.,
                        101.,
                        1.,
                        200.,
                    )
                })
                .collect(),
        };
        store(&db, "PP0", &p, false).await?;
        let info = head(&db, "PP0").await?.unwrap();
        assert_eq!(active_contracts(&db).await?["PP0"], "pp2705");
        let flags = crate::storage::repo::symbol_rollovers(&db, "PP0").await?;
        let old = crate::storage::repo::pattern_event_by_id(&db, 201)
            .await?
            .unwrap();
        assert_eq!(old.state, "expired");
        assert_eq!(old.exit_reason.as_deref(), Some("rollover"));
        assert_eq!(old.exit_ts.as_deref(), Some(info.2.as_str()));
        assert_eq!(flags.len(), 1);
        assert_eq!(flags[0].ts, "2026-12-05 18:05:00");
        assert_eq!(info.2, "2026-12-05 18:15:00");
        let bars = history(&db, "PP0").await?;
        assert_eq!(bars[460].dt.to_bar_ts(), info.2);
        let shared = services.shared_bars_for("PP0", "15m").await?;
        assert!(shared[460].rollover);
        assert!(!bars[460].rollover);
        assert_eq!(shared[460].close, bars[460].close);
        assert!(Arc::ptr_eq(
            &shared,
            &services.shared_bars_for("PP0", "15m").await?
        ));
        assert!(services
            .shared_raw_for("PP0")
            .await?
            .iter()
            .all(|k| k.close != 999.));
        assert_eq!(strategy_tail(&db, "PP0", 3).await?.len(), 3);
        assert_eq!(bars[460].volume, 15.);
        assert_eq!(feed(&db, "PP0", 5, true).await?[0].volume, 5.);
        assert!(feed(&db, "PP0", 60, true)
            .await?
            .iter()
            .all(|b| b.volume <= 60. && b.volume >= 15.));
        store(&db, "PP0", &p, false).await?;
        assert_eq!(head(&db, "PP0").await?.unwrap(), info);
        p.rows[6900].3 = 110.;
        store(&db, "PP0", &p, false).await?;
        assert!(head(&db, "PP0").await?.unwrap().1 > info.1);
        p.rows.remove(8);
        assert!(store(&db, "PP0", &p, false).await.is_err());
        p.contract = "DCE.pp2709".into();
        p.delivery = 202709;
        p.rows = p.rows.split_off(6985);
        p.day = "2026-12-08".into();
        p.transitions[0].2 = "pp2709".into();
        store(&db, "PP0", &p, false).await?;
        assert!(history(&db, "PP0").await.is_err());
        assert!(services.shared_bars_for("PP0", "15m").await?.is_empty());
        drop(services);
        let retained = db
            .query_one(sql(
                "SELECT count(*) n FROM actual_bars WHERE instrument='DCE.pp2705@202705' AND tf=1",
                vec![],
            ))
            .await?
            .unwrap();
        assert_eq!(retained.try_get::<i64>("", "n")?, 7005);
        db.close().await?;
        let _ = std::fs::remove_file(file);
        Ok(())
    }
}
