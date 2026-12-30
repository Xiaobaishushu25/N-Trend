//! Forward observations only. Nothing here participates in order admission or submission.
use super::*;
use crate::trader::ConditionOrder;
use chrono::NaiveDate;
use n_protocol::review::{EnergyTrigger, ReviewSummary};
use sea_orm::Value;

pub(super) const FIXED: f64 = 0.22652695834972625;
fn sql(s: &str, args: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, s, args)
}

pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared("
CREATE TABLE IF NOT EXISTS energy_daily_v2(
 trading_day TEXT PRIMARY KEY, samples_json TEXT NOT NULL, recorded_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS energy_context_v2(
 phase TEXT NOT NULL, instance_id TEXT NOT NULL, observation_id TEXT NOT NULL,
 event_id INTEGER, warning_ts TEXT NOT NULL, symbol TEXT NOT NULL, direction TEXT NOT NULL,
 strategy_id TEXT, strategy_version TEXT, anchor_ts TEXT NOT NULL,
 trading_day TEXT, bar_end TEXT, observed_at TEXT, recorded_at TEXT,
 er23 REAL, peer_pct REAL, fixed_threshold REAL, regime TEXT,
 median20 REAL, percentile20 REAL, n20 INTEGER, median60 REAL, percentile60 REAL, n60 INTEGER,
 state TEXT NOT NULL DEFAULT 'pending',
 PRIMARY KEY(phase,instance_id,observation_id));
CREATE INDEX IF NOT EXISTS energy_event_v2 ON energy_context_v2(event_id,warning_ts);
CREATE INDEX IF NOT EXISTS energy_pending_v2 ON energy_context_v2(anchor_ts) WHERE state='pending';
CREATE TRIGGER IF NOT EXISTS energy_warning_v2 AFTER INSERT ON energy_regime_links
 WHEN NEW.version='energy_open_er_v1' AND NEW.symbol IN ('BU0','EB0','EG0','MA0','PP0','L0','V0','SA0')
 BEGIN
 INSERT OR IGNORE INTO energy_context_v2(phase,instance_id,observation_id,event_id,warning_ts,symbol,direction,anchor_ts)
 VALUES('warning','',NEW.event_id||'/'||NEW.created_at,NEW.event_id,NEW.warning_ts,NEW.symbol,NEW.direction,NEW.warning_ts);
 END;
CREATE VIEW IF NOT EXISTS energy_warning_display_v2 AS
 SELECT o.event_id,o.symbol,o.direction,o.warning_ts,
 CASE WHEN json_valid(o.snapshot_json) AND o.symbol IN ('BU0','EB0','EG0','MA0','PP0','L0','V0','SA0')
 THEN CASE WHEN json_extract(o.snapshot_json,'$.peers_pct') IS NULL THEN
   COALESCE((SELECT json_set(o.snapshot_json,'$.peers_pct',json_object(o.symbol,v.peer_pct))
     FROM energy_context_v2 v JOIN pattern_events p ON p.id=v.event_id
     WHERE v.event_id=o.event_id AND v.warning_ts=o.warning_ts
       AND v.phase='warning' AND v.instance_id='' AND v.observation_id=p.id||'/'||p.created_at
       AND v.symbol=o.symbol AND v.direction=o.direction AND v.state='ok'
       AND v.bar_end=json_extract(o.snapshot_json,'$.as_of') AND v.peer_pct IS NOT NULL
   ),o.snapshot_json) ELSE o.snapshot_json END
 ELSE o.snapshot_json END AS snapshot_json
 FROM energy_regime_observations o;").await?;
    Ok(())
}

pub(super) fn peers(window: &[Point]) -> BTreeMap<String, f64> {
    BASKET
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let pct = window
                .iter()
                .map(|p| {
                    p.returns_pct
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, x)| *x)
                        .sum::<f64>()
                        / 7.
                })
                .sum();
            (s.to_string(), pct)
        })
        .collect()
}

pub async fn enqueue(db: &DatabaseConnection, instance: &str, o: &ConditionOrder) -> Result<()> {
    let Some(ts) = o.trigger_ts.as_deref() else {
        return Ok(());
    };
    if !BASKET.contains(&o.symbol.as_str()) {
        return Ok(());
    }
    db.execute(sql("INSERT INTO energy_context_v2(phase,instance_id,observation_id,event_id,warning_ts,symbol,direction,strategy_id,strategy_version,anchor_ts)
        VALUES('trigger',?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",vec![
        instance.into(),o.id.as_str().into(),o.event_id.into(),o.warning_bar_ts.as_str().into(),o.symbol.as_str().into(),
        o.direction.as_str().into(),o.origin.strategy_id.as_str().into(),o.origin.strategy_version.as_str().into(),ts.into()
    ])).await?;
    Ok(())
}

fn previous(mut d: NaiveDate) -> NaiveDate {
    loop {
        d -= Duration::days(1);
        if SessionCalendar::is_trading_day(&d) {
            return d;
        }
    }
}

// Build exactly the expected grid. Missing bars invalidate intervening windows.
fn grid(day: NaiveDate) -> Vec<(String, usize)> {
    let mut dates = vec![previous(day)];
    for _ in 0..62 {
        dates.push(previous(*dates.last().unwrap()));
    }
    let mut v = vec![];
    for i in (0..62).rev() {
        let eve = dates[i + 1];
        let mut add = |d: NaiveDate, h, m, n| {
            for k in 1..=n {
                v.push((
                    (d.and_hms_opt(h, m, 0).unwrap() + Duration::minutes(k * 15))
                        .format(TS)
                        .to_string(),
                    i,
                ))
            }
        };
        if SessionCalendar::has_night_session_tonight(&eve) {
            add(eve, 21, 0, 8)
        }
        add(dates[i], 9, 0, 5);
        add(dates[i], 10, 30, 4);
        add(dates[i], 13, 30, 6);
    }
    v
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Baseline {
    short: Vec<f64>,
    long: Vec<f64>,
}
fn distributions(times: &[(String, usize)], returns: &[Option<f64>]) -> Baseline {
    let mut base = Baseline::default();
    for (i, w) in returns.windows(WINDOW).enumerate() {
        let age = times[i + WINDOW - 1].1;
        if age >= 60 || w.iter().any(Option::is_none) {
            continue;
        }
        let len = w.iter().flatten().map(|x| x.abs()).sum::<f64>();
        if len <= 0. {
            continue;
        }
        let er = w.iter().flatten().sum::<f64>().abs() / len;
        base.long.push(er);
        if age < 20 {
            base.short.push(er)
        }
    }
    for (n, v) in [(20, &mut base.short), (60, &mut base.long)] {
        if v.len() * 10 < times.iter().filter(|(_, age)| *age < n).count() * 9 {
            v.clear()
        }
        v.sort_by(f64::total_cmp);
    }
    base
}

// Read at most one symbol at a time, once per trading day, outside the quote loop.
async fn build(db: &DatabaseConnection, day: NaiveDate) -> Result<Baseline> {
    let times = grid(day);
    let mut basket = vec![Some(0.); times.len()];
    for s in BASKET {
        let rows=db.query_all(sql("SELECT ts,open,close FROM strategy_klines WHERE symbol=? AND timeframe='15m' AND ts BETWEEN ? AND ? ORDER BY ts",
            vec![s.into(),times[0].0.as_str().into(),times.last().unwrap().0.as_str().into()])).await?;
        let mut prices = HashMap::new();
        for r in rows {
            prices.insert(
                r.try_get::<String>("", "ts")?,
                (
                    r.try_get::<f64>("", "open")?,
                    r.try_get::<f64>("", "close")?,
                ),
            );
        }
        let mut rolls = std::collections::BTreeSet::new();
        for r in db
            .query_all(sql(
                "SELECT ts FROM rollovers WHERE confirmed=1 AND symbol=? AND ts BETWEEN ? AND ?",
                vec![
                    s.into(),
                    times[0].0.as_str().into(),
                    times.last().unwrap().0.as_str().into(),
                ],
            ))
            .await?
        {
            rolls.insert(r.try_get::<String>("", "ts")?);
        }
        basket[0] = None;
        for i in 1..times.len() {
            let (t, prev) = (&times[i].0, &times[i - 1].0);
            basket[i] = basket[i].and_then(|sum| {
                let (open, close) = *prices.get(t)?;
                let rolled = rolls
                    .range::<String, _>((
                        std::ops::Bound::Excluded(prev),
                        std::ops::Bound::Included(t),
                    ))
                    .next()
                    .is_some();
                let base = if rolled { open } else { prices.get(prev)?.1 };
                (base > 0. && close > 0. && base.is_finite() && close.is_finite())
                    .then(|| sum + (close / base).ln() / 8.)
            });
        }
    }
    Ok(distributions(&times, &basket))
}
fn stats(values: &[f64], er: Option<f64>) -> (Option<f64>, Option<f64>, i64) {
    let n = values.len();
    if n == 0 {
        return (None, None, 0);
    }
    let median = (values[(n - 1) / 2] + values[n / 2]) / 2.;
    let rank = er.map(|x| {
        (values.partition_point(|v| *v < x) + values.partition_point(|v| *v <= x)) as f64
            / (2 * n) as f64
    });
    (Some(median), rank, n as i64)
}
async fn baseline(db: &DatabaseConnection, day: NaiveDate) -> Result<Baseline> {
    let key = day.to_string();
    if let Some(row) = db
        .query_one(sql(
            "SELECT samples_json FROM energy_daily_v2 WHERE trading_day=?",
            vec![key.as_str().into()],
        ))
        .await?
    {
        return Ok(serde_json::from_str(
            &row.try_get::<String>("", "samples_json")?,
        )?);
    }
    let samples = build(db, day).await?;
    db.execute(sql(
        "INSERT OR IGNORE INTO energy_daily_v2 VALUES(?,?,datetime('now','+8 hours'))",
        vec![key.into(), serde_json::to_string(&samples)?.into()],
    ))
    .await?;
    Ok(samples)
}

fn regime(er: f64, p: f64, dir: &str) -> String {
    let side = match (dir, p > 0., p < 0.) {
        (_, false, false) => "平",
        ("up", true, _) | ("down", _, true) => "顺",
        _ => "逆",
    };
    format!("{}{}", if er >= FIXED { "高" } else { "低" }, side)
}

pub async fn flush(db: &DatabaseConnection) -> Result<()> {
    let mut cache = HashMap::new();
    let batch = db.query_all(sql("SELECT rowid,anchor_ts,symbol,direction,phase FROM energy_context_v2 WHERE state='pending' ORDER BY anchor_ts LIMIT 128",vec![])).await?;
    for pending in batch {
        let id: i64 = pending.try_get("", "rowid")?;
        let ts: String = pending.try_get("", "anchor_ts")?;
        let sym: String = pending.try_get("", "symbol")?;
        let dir: String = pending.try_get("", "direction")?;
        let phase: String = pending.try_get("", "phase")?;
        let Ok(dt) = NaiveDateTime::parse_from_str(&ts, TS) else {
            db.execute(sql(
                "UPDATE energy_context_v2 SET state='invalid_time' WHERE rowid=?",
                vec![id.into()],
            ))
            .await?;
            continue;
        };
        let day = SessionCalendar::get("EG0").trading_day(&dt);
        if !cache.contains_key(&day) {
            cache.insert(day, baseline(db, day).await?);
        }
        let base = &cache[&day];
        let (mut bar_end, mut efficiency, mut peer, mut label) = (None, None, None, None);
        let mut observed = None;
        let mut status = "missing";
        // Use only snapshots actually saved before the decision, including around session boundaries.
        let candidates=db.query_all(sql("SELECT bar_end,snapshot_json,inputs_json FROM energy_regime_bars WHERE version=? AND bar_end<? ORDER BY bar_end DESC LIMIT 2",vec![VERSION.into(),ts.as_str().into()])).await?;
        let times = expected_closes(&ts).unwrap_or_default();
        for bar in candidates {
            let end: String = bar.try_get("", "bar_end")?;
            let Ok(snap) =
                serde_json::from_str::<EnergyRegime>(&bar.try_get::<String>("", "snapshot_json")?)
            else {
                break;
            };
            if snap.observed_at >= ts {
                continue;
            }
            let current = times.first() == Some(&end);
            let waiting = phase == "trigger" && prior_bar_allowed(&times, &end, dt);
            if !current && !waiting {
                status = "stale";
                break;
            }
            observed = Some(snap.observed_at);
            bar_end = Some(end);
            status = "unavailable";
            let Some(er) = snap.efficiency else { break };
            let pct = snap.peers_pct.or_else(|| {
                let path: Vec<Point> =
                    serde_json::from_str(&bar.try_get::<String>("", "inputs_json").ok()?).ok()?;
                Some(peers(path.get(path.len().checked_sub(WINDOW)?..)?))
            });
            let Some(p) = pct.and_then(|v| v.get(&sym).copied()) else {
                break;
            };
            efficiency = Some(er);
            peer = Some(p);
            label = Some(regime(er, p, &dir));
            status = if waiting { "prior_bar" } else { "ok" };
            break;
        }
        let (m20, p20, n20) = stats(&base.short, efficiency);
        let (m60, p60, n60) = stats(&base.long, efficiency);
        db.execute(sql("UPDATE energy_context_v2 SET trading_day=?,bar_end=?,observed_at=?,recorded_at=datetime('now','+8 hours'),
            er23=?,peer_pct=?,fixed_threshold=?,regime=?,median20=?,percentile20=?,n20=?,median60=?,percentile60=?,n60=?,state=?
            WHERE rowid=? AND state='pending'",vec![day.to_string().into(),bar_end.into(),observed.into(),efficiency.into(),
            peer.into(),FIXED.into(),label.into(),m20.into(),p20.into(),n20.into(),m60.into(),p60.into(),n60.into(),status.into(),id.into()])).await?;
    }
    Ok(())
}

pub async fn triggers(db: &DatabaseConnection, s: &ReviewSummary) -> Result<Vec<EnergyTrigger>> {
    let rows=db.query_all(sql("SELECT instance_id,strategy_id,anchor_ts,bar_end,er23,peer_pct,regime FROM energy_context_v2
        WHERE phase='trigger' AND event_id=? AND warning_ts=? AND symbol=? AND direction=? ORDER BY anchor_ts,instance_id",
        vec![s.event_id.into(),s.warning_ts.as_str().into(),s.symbol.as_str().into(),s.direction.as_str().into()])).await?;
    rows.into_iter()
        .map(|r| {
            Ok(EnergyTrigger {
                instance_id: r.try_get("", "instance_id")?,
                strategy_id: r.try_get("", "strategy_id")?,
                trigger_ts: r.try_get("", "anchor_ts")?,
                bar_end: r.try_get("", "bar_end")?,
                er23: r.try_get("", "er23")?,
                peer_pct: r.try_get("", "peer_pct")?,
                regime: r.try_get("", "regime")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rolling_baseline_excludes_today_and_requires_coverage() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let times = grid(day);
        assert_eq!(times.last().unwrap().0, "2026-12-23 15:00:00");
        let mut values = vec![Some(1.); times.len()];
        let data = distributions(&times, &values);
        assert_eq!(data.short.len(), times.iter().filter(|p| p.1 < 20).count());
        assert_eq!(data.long.len(), times.iter().filter(|p| p.1 < 60).count());
        let n = values.len();
        values[n - 60..].fill(None);
        let missing = distributions(&times, &values);
        assert!(missing.short.is_empty() && !missing.long.is_empty());
        assert_eq!(
            stats(&[0.1, 0.2, 0.2, 0.5], Some(0.2)),
            (Some(0.2), Some(0.5), 4)
        );
        assert_eq!(stats(&[], Some(0.4)), (None, None, 0));
        assert_eq!(regime(FIXED, -1., "down"), "高顺");
        assert_eq!(regime(0.1, -1., "up"), "低逆");
        let point = Point {
            ts: String::new(),
            returns_pct: [-50., 1., 1., 1., 1., 1., 1., 1.],
            mean_pct: -5.375,
            rolled: [false; 8],
        };
        assert_eq!(peers(&[point])["BU0"], 1.);
    }

    #[tokio::test]
    async fn two_instances_keep_distinct_pre_trigger_snapshots() -> Result<()> {
        let db = crate::storage::connect(std::path::Path::new(":memory:")).await?;
        for (end, saved, peer) in [("14:30:00", "14:30:12", 1.), ("14:45:00", "14:45:18", -1.)] {
            let t = format!("2026-12-23 {end}");
            let snap = serde_json::json!({"version":VERSION,"status":"normal","as_of":t,"observed_at":format!("2026-12-23 {saved}"),"efficiency":0.3,"peers_pct":{"L0":peer},"openings":[]});
            db.execute(sql(
                "INSERT INTO energy_regime_bars VALUES(?,?,?,'[]')",
                vec![VERSION.into(), t.into(), snap.to_string().into()],
            ))
            .await?;
        }
        db.execute_unprepared("INSERT INTO energy_regime_links VALUES(42,'created','energy_open_er_v1','2026-12-23 14:30:00','2026-12-23 14:45:00','L0','up',3,'A')").await?;
        for (name, time) in [("P2", "14:45:14"), ("P3", "14:45:19")] {
            let order: ConditionOrder = serde_json::from_value(serde_json::json!({
             "id":"same","event_id":42,"symbol":"L0","instrument_id":"l2701","direction":"up","tier":"small","entry_price":1,
             "stop_price":0,"target_price":2,"risk":1,"score":3,"volume":1,"warning_bar_ts":"2026-12-23 14:45:00",
             "trigger_ts":format!("2026-12-23 {time}"),"bars_waited":0,"max_wait_bars":2,"state":"triggered","created_at":1,"note":""
            }))?;
            enqueue(&db, name, &order).await?;
            enqueue(&db, name, &order).await?;
        }
        flush(&db).await?;
        let mut s = ReviewSummary::default();
        s.symbol = "L0".into();
        s.event_id = 42;
        s.direction = "up".into();
        s.warning_ts = "2026-12-23 14:45:00".into();
        let rows = triggers(&db, &s).await?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].regime.as_deref(), Some("高顺"));
        assert_eq!(rows[1].regime.as_deref(), Some("高逆"));
        let row = db
            .query_one(sql(
                "SELECT regime FROM energy_context_v2 WHERE phase='warning'",
                vec![],
            ))
            .await?
            .unwrap();
        assert_eq!(row.try_get::<String>("", "regime")?, "高顺");
        Ok(())
    }
}
