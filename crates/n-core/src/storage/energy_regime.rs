//! Forward-only observation of the energy basket. The opt-in N V2 uses completed snapshots at first touch.
use super::entities::pattern_events;
use crate::session::SessionCalendar;
use anyhow::Result;
use chrono::{Duration, NaiveDateTime, Timelike};
use n_protocol::review::EnergyRegime;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use std::collections::{BTreeMap, HashMap};

pub mod forward;

const VERSION: &str = "energy_open_er_v1";
pub(crate) const BASKET: [&str; 8] = ["BU0", "EB0", "EG0", "MA0", "PP0", "L0", "V0", "SA0"];
const WINDOW: usize = 23;
const TS: &str = "%Y-%m-%d %H:%M:%S";

fn applies(symbol: &str) -> bool {
    BASKET.contains(&symbol) || matches!(symbol, "FU0" | "PX0" | "FG0" | "UR0" | "SH0" | "SP0")
}

pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    // Older installations can still have immutable, warning-only observations.
    let legacy = db
        .query_one(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT 1 FROM sqlite_master WHERE type='view' AND name='energy_regime_live_v1'",
        ))
        .await?
        .is_some();
    let historical = if legacy {
        "UNION ALL SELECT * FROM energy_regime_live_v1 old
         WHERE NOT EXISTS (SELECT 1 FROM energy_regime_links l JOIN pattern_events p
             ON p.id=l.event_id AND p.created_at=l.created_at
             WHERE l.event_id=old.event_id AND l.version='energy_open_er_v1')"
    } else {
        ""
    };
    db.execute_unprepared(&format!("
        CREATE TABLE IF NOT EXISTS energy_regime_bars(
            version TEXT NOT NULL, bar_end TEXT NOT NULL,
            snapshot_json TEXT NOT NULL, inputs_json TEXT NOT NULL,
            PRIMARY KEY(version,bar_end));
        CREATE TABLE IF NOT EXISTS energy_regime_links(
            event_id INTEGER NOT NULL, created_at TEXT NOT NULL, version TEXT NOT NULL,
            bar_end TEXT NOT NULL, warning_ts TEXT NOT NULL, symbol TEXT NOT NULL, direction TEXT NOT NULL,
            entry_score REAL NOT NULL, grade TEXT NOT NULL,
            PRIMARY KEY(event_id,created_at,version),
            CHECK(bar_end < warning_ts),
            FOREIGN KEY(version,bar_end) REFERENCES energy_regime_bars(version,bar_end));
        CREATE VIEW IF NOT EXISTS energy_regime_observations AS
            SELECT w.event_id,w.symbol,w.direction,w.warning_ts,s.snapshot_json
            FROM energy_regime_links w JOIN energy_regime_bars s USING(version,bar_end)
            JOIN pattern_events p ON p.id=w.event_id AND p.created_at=w.created_at
                AND p.symbol=w.symbol AND p.direction=w.direction AND p.warning_ts=w.warning_ts
            WHERE w.version='{VERSION}' {historical};
    ")).await?;
    forward::ensure(db).await
}

// Newest first, including the prior close needed by the oldest return.
fn expected_closes(warning: &str) -> Option<Vec<String>> {
    let mut times = vec![];
    let mut openings = 0;
    let t = NaiveDateTime::parse_from_str(warning, TS).ok()?;
    for offset in 0..=16 {
        let date = t.date() - Duration::days(offset);
        if !SessionCalendar::is_trading_day(&date) {
            continue;
        }
        let night = SessionCalendar::has_night_session_tonight(&date);
        for (hour, minute, count) in [(21, 0, 8), (13, 30, 6), (10, 30, 4), (9, 0, 5)] {
            if hour == 21 && !night {
                continue;
            }
            let start = date.and_hms_opt(hour, minute, 0)?;
            for i in (1..=count).rev() {
                let close = start + Duration::minutes(i * 15);
                if close < t {
                    if times.len() >= WINDOW && openings >= 2 {
                        times.push(close.format(TS).to_string());
                        return Some(times);
                    }
                    if i == 1 && matches!(hour, 9 | 21) {
                        openings += 1;
                    }
                    times.push(close.format(TS).to_string());
                }
            }
        }
    }
    None
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Point {
    ts: String,
    returns_pct: [f64; 8],
    mean_pct: f64,
    rolled: [bool; 8],
}

type Series = BTreeMap<String, [Option<(f64, bool)>; 8]>;

async fn prices(db: &DatabaseConnection, warning: &str) -> Result<Series> {
    // One read snapshot. Bound each symbol separately using (symbol,timeframe,ts).
    let queries = BASKET
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "SELECT * FROM (SELECT {i} AS component,symbol,ts,open,close FROM strategy_klines
         WHERE symbol='{s}' AND timeframe='15m' AND ts<?1 ORDER BY ts DESC LIMIT 64)"
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let rows = db
        .query_all(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                "WITH recent AS ({queries}), bars AS (
            SELECT *,lag(close) OVER w AS prev_close,lag(ts) OVER w AS prev_ts
            FROM recent WINDOW w AS (PARTITION BY component ORDER BY ts))
         SELECT *,EXISTS(SELECT 1 FROM rollovers r WHERE r.symbol=b.symbol AND r.confirmed=1
            AND r.ts>b.prev_ts AND r.ts<=b.ts) AS rolled FROM bars b"
            ),
            [warning.into()],
        ))
        .await?;
    let mut series = Series::new();
    let expected_previous: HashMap<_, _> = expected_closes(warning)
        .unwrap_or_default()
        .windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .collect();
    for row in rows {
        let i: i64 = row.try_get("", "component")?;
        let ts: String = row.try_get("", "ts")?;
        let values = series.entry(ts.clone()).or_default();
        let Some(prev) = row.try_get::<Option<String>>("", "prev_ts")? else {
            continue;
        };
        if expected_previous.get(&ts) != Some(&prev) {
            continue;
        }
        let rolled: bool = row.try_get("", "rolled")?;
        let base: f64 = row.try_get("", if rolled { "open" } else { "prev_close" })?;
        let close: f64 = row.try_get("", "close")?;
        if base > 0. && close > 0. && base.is_finite() && close.is_finite() {
            let r = if rolled {
                (close / base).ln()
            } else {
                close.ln() - base.ln()
            };
            if r.is_finite() {
                values[i as usize] = Some((r * 100., rolled));
            }
        }
    }
    Ok(series)
}

fn calculate(series: Series, warning: &str) -> (EnergyRegime, Vec<Point>) {
    let mut snapshot = EnergyRegime {
        version: VERSION.into(),
        observed_at: (chrono::Utc::now() + Duration::hours(8))
            .format(TS)
            .to_string(),
        as_of: None,
        status: "unavailable".into(),
        reason: None,
        efficiency: None,
        peers_pct: None,
        reversed: None,
        openings: vec![],
    };
    let mut path = vec![];
    let Some(times) = expected_closes(warning) else {
        snapshot.reason = Some("无法确定交易时段".into());
        return (snapshot, path);
    };
    // Require an uninterrupted basket. Never bridge a missing close or substitute an older opening.
    for ts in times.iter().take(times.len() - 1) {
        let Some(&values) = series.get(ts) else {
            continue;
        };
        let opening = ts.ends_with("09:15:00") || ts.ends_with("21:15:00");
        if values.iter().any(Option::is_none) {
            continue;
        }
        let returns_pct = values.map(|r| r.unwrap().0);
        let rolled = values.map(|r| r.unwrap().1);
        let mean_pct = returns_pct.iter().sum::<f64>() / 8.;
        if opening && snapshot.openings.len() < 2 {
            snapshot.openings.push((ts.clone(), mean_pct));
        }
        path.push(Point {
            ts: ts.clone(),
            returns_pct,
            mean_pct,
            rolled,
        });
        if path.len() >= WINDOW && snapshot.openings.len() == 2 {
            break;
        }
    }
    snapshot.openings.reverse();
    snapshot.as_of = path.first().map(|p| p.ts.clone());
    path.reverse();
    let reason = if path.len() < WINDOW {
        Some("八品种共同收益不足 23 根")
    } else if path.len() + 1 != times.len() {
        Some("上一时段行情未齐或已过期")
    } else if snapshot.openings.len() != 2 {
        Some("缺少最近两次开盘行情")
    } else {
        let window = &path[path.len() - WINDOW..];
        let total = window.iter().map(|p| p.mean_pct.abs()).sum::<f64>();
        if total == 0. {
            Some("窗口内板块波动为零")
        } else {
            let er = window.iter().map(|p| p.mean_pct).sum::<f64>().abs() / total;
            let reversed = snapshot.openings[0].1 * snapshot.openings[1].1 < 0.;
            snapshot.efficiency = Some(er);
            snapshot.peers_pct = Some(forward::peers(window));
            snapshot.reversed = Some(reversed);
            snapshot.status = if reversed && er <= 0.15 {
                "risk"
            } else {
                "normal"
            }
            .into();
            None
        }
    };
    snapshot.reason = reason.map(String::from);
    (snapshot, path)
}

/// The scanner and the market clock share the same exclusive time boundary.
/// A snapshot includes the close itself, while a warning never includes its own close.
async fn calculate_close(
    db: &DatabaseConnection,
    end: NaiveDateTime,
) -> Result<(EnergyRegime, Vec<Point>)> {
    let cutoff = (end + Duration::seconds(1)).format(TS).to_string();
    Ok(calculate(prices(db, &cutoff).await?, &cutoff))
}

fn prior_bar_allowed(times: &[String], end: &str, dt: NaiveDateTime) -> bool {
    times.get(1).is_some_and(|t| t == end)
        && times.first()
            .and_then(|t| NaiveDateTime::parse_from_str(t, TS).ok())
            .is_some_and(|t| dt - t <= Duration::seconds(120))
}

pub(crate) fn entry_filter(
    bar: Option<&BarObservation>,
    ts: &str,
    symbol: &str,
    direction: &str,
) -> (Option<&'static str>, serde_json::Value) {
    let times = expected_closes(ts).unwrap_or_default();
    let expected = times.first();
    let prior_bar = bar.is_some_and(|b| NaiveDateTime::parse_from_str(ts, TS)
        .is_ok_and(|dt| prior_bar_allowed(&times, &b.bar_end, dt)));
    let s = bar.map(|b| &b.snapshot);
    let er = s.and_then(|s| s.efficiency);
    let peer = s.and_then(|s| s.peers_pct.as_ref()?.get(symbol).copied());
    let evidence = serde_json::json!({
        "trigger_ts": ts, "prior_bar": prior_bar, "expected": expected, "bar_end": bar.map(|b| &b.bar_end),
        "observed_at": s.map(|s| &s.observed_at), "er23": er,
        "threshold": forward::FIXED, "peer_pct": peer,
    });
    let reason = match (bar, expected, er, peer) {
        (Some(b), Some(end), Some(er), Some(peer))
            if (&b.bar_end == end || prior_bar) && b.snapshot.as_of.as_ref() == Some(&b.bar_end)
                && b.snapshot.observed_at.as_str() < ts
                && b.snapshot.observed_at >= b.bar_end
                && BASKET.contains(&symbol) && er.is_finite() && peer.is_finite() =>
        {
            if er < forward::FIXED {
                Some("energy_low_er")
            } else if (direction == "up" && peer > 0.) || (direction == "down" && peer < 0.) {
                None
            } else {
                Some("energy_not_aligned")
            }
        }
        _ => Some("energy_unavailable"),
    };
    (reason, evidence)
}

#[derive(serde::Serialize)]
pub struct BarObservation {
    pub bar_end: String,
    pub snapshot: EnergyRegime,
}

pub async fn latest(db: &DatabaseConnection) -> Result<Option<BarObservation>> {
    let row = db.query_one(Statement::from_sql_and_values(DbBackend::Sqlite,
        "SELECT bar_end,snapshot_json FROM energy_regime_bars WHERE version=? ORDER BY bar_end DESC LIMIT 1",
        [VERSION.into()])).await?;
    row.map(|r| {
        Ok(BarObservation {
            bar_end: r.try_get("", "bar_end")?,
            snapshot: serde_json::from_str(&r.try_get::<String>("", "snapshot_json")?)?,
        })
    })
    .transpose()
}

// A derived 15m row can already exist before all three final raw inputs arrive.
async fn complete_basket(db: &DatabaseConnection, end: NaiveDateTime) -> Result<bool> {
    let mut args: Vec<sea_orm::Value> = BASKET.iter().map(|s| (*s).into()).collect();
    for offset in [0, 0, 5, 10] {
        args.push(
            (end - Duration::minutes(offset))
                .format(TS)
                .to_string()
                .into(),
        );
    }
    let row = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT
                (SELECT count(*) FROM strategy_klines WHERE symbol IN (?1,?2,?3,?4,?5,?6,?7,?8)
                    AND timeframe='15m' AND ts=?9) +
                (SELECT count(*) FROM strategy_klines WHERE symbol IN (?1,?2,?3,?4,?5,?6,?7,?8)
                    AND timeframe='5m' AND source='raw' AND ts IN (?10,?11,?12)) AS n",
            args,
        ))
        .await?
        .unwrap();
    Ok(row.try_get::<i64>("", "n")? == (4 * BASKET.len()) as i64)
}

/// Called by a single scheduler task, independently of scans and warning delivery.
/// Return the completed grid so the worker can skip further reads until the next one.
pub async fn record_due_bar(
    db: &DatabaseConnection,
    now: NaiveDateTime,
    last: Option<NaiveDateTime>,
) -> Result<Option<NaiveDateTime>> {
    let end = now
        .date()
        .and_hms_opt(now.hour(), now.minute() / 15 * 15, 0)
        .unwrap();
    let age = (now - end).num_seconds();
    if last.is_some_and(|t| t >= end)
        || age > 300
        || !BASKET
            .iter()
            .all(|s| crate::scheduler::expected_5m_close(s, end))
    {
        return Ok(last);
    }
    let bar_end = end.format(TS).to_string();
    if db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT 1 FROM energy_regime_bars WHERE version=? AND bar_end=?",
            [VERSION.into(), bar_end.as_str().into()],
        ))
        .await?
        .is_some()
    {
        return Ok(Some(end));
    }
    if super::repo::get_setting(db, "signal_origin")
        .await?
        .as_deref()
        == Some("historical_rebuild")
    {
        return Ok(last);
    }
    let ready = complete_basket(db, end).await?;
    if !ready && age < 120 {
        return Ok(last);
    }
    let (mut snapshot, path) = calculate_close(db, end).await?;
    if !ready {
        snapshot.status = "unavailable".into();
        snapshot.reason = Some("收盘后 120 秒仍缺少成分的 5 分钟或 15 分钟行情".into());
        snapshot.efficiency = None;
        snapshot.peers_pct = None;
        snapshot.reversed = None;
        snapshot.openings.clear();
        snapshot.as_of = None;
    }
    let result = db
        .execute(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO energy_regime_bars(version,bar_end,snapshot_json,inputs_json)
         VALUES(?,?,?,?) ON CONFLICT(version,bar_end) DO NOTHING",
            [
                VERSION.into(),
                bar_end.as_str().into(),
                serde_json::to_string(&snapshot)?.into(),
                serde_json::to_string(&path)?.into(),
            ],
        ))
        .await?;
    if result.rows_affected() > 0 {
        tracing::info!(%bar_end,status=%snapshot.status,er=?snapshot.efficiency,reason=?snapshot.reason,"能化板块收盘环境已保存");
    }
    Ok(Some(end))
}

/// Only the forward scanner calls this. Limit the delay on the warning path
/// and leave an absent snapshot rather than blocking delivery on a write failure.
pub(crate) async fn observe_live(db: &DatabaseConnection, event: &pattern_events::Model) {
    if !applies(&event.symbol) {
        return;
    }
    let Ok(warning) = NaiveDateTime::parse_from_str(&event.warning_ts, TS) else {
        return;
    };
    let age = (chrono::Utc::now().naive_utc() + Duration::hours(8) - warning).num_seconds();
    if !(0..=120).contains(&age) {
        return;
    }
    let record = async {
        if super::repo::get_setting(db, "signal_origin")
            .await?
            .as_deref()
            == Some("historical_rebuild")
        {
            return Ok(());
        }
        observe(db, event).await
    };
    match tokio::time::timeout(std::time::Duration::from_millis(500), record).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(event_id = event.id, "保存能化环境失败: {error:#}"),
        Err(_) => tracing::warn!(event_id = event.id, "保存能化环境超时"),
    }
}

pub(crate) async fn observe(db: &DatabaseConnection, event: &pattern_events::Model) -> Result<()> {
    if !applies(&event.symbol) {
        return Ok(());
    }
    let warning = event.warning_ts.as_str();
    let Some(previous) = expected_closes(warning).and_then(|times| times.into_iter().next()) else {
        return Ok(());
    };
    // No on-demand computation or older fallback when the worker missed a close.
    db.execute(Statement::from_sql_and_values(DbBackend::Sqlite,
        "INSERT INTO energy_regime_links(event_id,created_at,version,bar_end,warning_ts,symbol,direction,entry_score,grade)
         SELECT ?,?,version,bar_end,?,?,?,?,? FROM energy_regime_bars WHERE version=? AND bar_end=?
         ON CONFLICT DO NOTHING",
        [event.id.into(),event.created_at.as_str().into(),warning.into(),event.symbol.as_str().into(),
         event.direction.as_str().into(),event.entry_score.into(),event.grade.as_str().into(),VERSION.into(),previous.into()])).await?;
    Ok(())
}

pub async fn display(
    db: &DatabaseConnection,
    events: &[pattern_events::Model],
) -> HashMap<i64, EnergyRegime> {
    let mut out = HashMap::new();
    let ids: Vec<_> = events
        .iter()
        .filter(|e| applies(&e.symbol) && matches!(e.state.as_str(), "pending" | "triggered"))
        .map(|e| e.id)
        .collect();
    for chunk in ids.chunks(400) {
        let query = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                "SELECT event_id,snapshot_json FROM energy_warning_display_v2 WHERE event_id IN ({})",
                vec!["?"; chunk.len()].join(",")
            ),
            chunk.iter().map(|id| (*id).into()),
        );
        match db.query_all(query).await {
            Ok(rows) => {
                for row in rows {
                    if let (Ok(id), Ok(json)) = (
                        row.try_get::<i64>("", "event_id"),
                        row.try_get::<String>("", "snapshot_json"),
                    ) {
                        if let Ok(snapshot) = serde_json::from_str(&json) {
                            out.insert(id, snapshot);
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "读取能化观察记录失败"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Series {
        let mut data = Series::new();
        for (i, ts) in expected_closes("2026-12-07 11:15:00")
            .unwrap()
            .into_iter()
            .enumerate()
        {
            let r = if ts.ends_with("09:15:00") {
                1.
            } else if ts.ends_with("21:15:00") || i % 2 == 0 {
                -1.
            } else {
                1.
            };
            data.insert(ts, [Some((r, false)); 8]);
        }
        data
    }
    const WARNING: &str = "2026-12-07 11:15:00";
    #[test]
    fn energy_entry_filter_strict_trigger_cutoff_and_direction() {
        let mut snapshot = calculate(sample(), WARNING).0;
        snapshot.observed_at = "2026-12-07 11:00:02".into();
        snapshot.efficiency = Some(forward::FIXED);
        let mut bar = BarObservation { bar_end: snapshot.as_of.clone().unwrap(), snapshot };
        let check = |b: &BarObservation, dir: &str| entry_filter(Some(b), WARNING, "BU0", dir).0;
        for (peer, dir, allow) in [(1., "up", true), (-1., "down", true),
            (1., "down", false), (-1., "up", false), (0., "up", false)] {
            bar.snapshot.peers_pct.as_mut().unwrap().insert("BU0".into(), peer);
            assert_eq!(check(&bar, dir).is_none(), allow);
        }
        bar.snapshot.efficiency = Some(forward::FIXED - 1e-9);
        assert_eq!(check(&bar, "up"), Some("energy_low_er"));
        bar.snapshot.efficiency = Some(0.5);
        bar.snapshot.peers_pct.as_mut().unwrap().insert("BU0".into(), 1.);
        let (reason, values) = entry_filter(Some(&bar), "2026-12-07 11:17:00", "BU0", "up");
        assert!(reason.is_none());
        assert_eq!(values["prior_bar"], true);
        assert_eq!(entry_filter(Some(&bar), "2026-12-07 11:17:01", "BU0", "up").0,
            Some("energy_unavailable"));
        bar.snapshot.observed_at = WARNING.into();
        assert_eq!(check(&bar, "up"), Some("energy_unavailable"));
    }

    #[test]
    fn strict_time_openings_zero_and_missing() {
        let mut data = sample();
        data.insert(WARNING.into(), [Some((500., false)); 8]);
        let (s, path) = calculate(data.clone(), WARNING);
        assert_eq!(s.status, "risk");
        assert_eq!(path.len(), 23);
        assert_eq!(s.as_of.as_deref(), Some("2026-12-07 11:00:00"));
        assert_eq!(
            s.openings,
            vec![
                ("2026-12-04 21:15:00".into(), -1.),
                ("2026-12-07 09:15:00".into(), 1.)
            ]
        );
        data.insert("2026-12-07 09:15:00".into(), [Some((0., false)); 8]);
        assert_eq!(calculate(data.clone(), WARNING).0.status, "normal");
        data.insert("2026-12-07 09:15:00".into(), [Some((500., false)); 8]);
        assert_eq!(calculate(data.clone(), WARNING).0.status, "normal");
        for r in data.values_mut() {
            *r = [Some((0., false)); 8];
        }
        assert_eq!(calculate(data, WARNING).0.status, "unavailable");
        let mut data = sample();
        data.get_mut("2026-12-07 11:00:00").unwrap()[0] = None;
        assert_eq!(calculate(data, WARNING).0.status, "unavailable");
        let mut data = sample();
        data.remove("2026-12-07 09:15:00");
        assert_eq!(calculate(data, WARNING).0.status, "unavailable");
    }

    async fn db() -> DatabaseConnection {
        crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap()
    }
    fn dt(ts: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(ts, TS).unwrap()
    }

    #[tokio::test]
    async fn no_warning_waits_for_raw_then_freezes_once_and_links_previous_bar() -> Result<()> {
        use sea_orm::{EntityTrait, IntoActiveModel};
        let db = db().await;
        let end = dt("2026-12-07 11:00:00");
        let mut values = Vec::new();
        for sym in BASKET {
            for (i, ts) in expected_closes(WARNING).unwrap().iter().enumerate() {
                let c = 100 + i;
                values.push(format!(
                    "('{sym}','15m','{ts}',100,150,100,{c},1,1,'derived')"
                ));
            }
            for offset in [0, 5, 10] {
                let ts = end - Duration::minutes(offset);
                if sym == "SA0" && offset == 0 {
                    continue;
                }
                values.push(format!("('{sym}','5m','{ts}',100,100,100,100,1,1,'raw')"));
            }
        }
        db.execute_unprepared(&format!("INSERT INTO klines VALUES {}", values.join(",")))
            .await?;
        assert_eq!(record_due_bar(&db, end, None).await?, None);
        assert!(latest(&db).await?.is_none());
        db.execute_unprepared("INSERT INTO klines VALUES ('SA0','5m','2026-12-07 11:00:00',100,100,100,100,1,1,'raw')").await?;
        let done = record_due_bar(&db, end + Duration::seconds(5), None).await?;
        assert_eq!(done, Some(end));
        let saved = latest(&db).await?.unwrap();
        assert_eq!(saved.bar_end, "2026-12-07 11:00:00");
        assert_eq!(saved.snapshot.as_of, Some(saved.bar_end.clone()));
        assert_eq!(saved.snapshot.status, "normal");
        assert!((saved.snapshot.efficiency.unwrap() - 1.).abs() < 1e-10);
        db.execute_unprepared("UPDATE klines SET close=1 WHERE symbol='BU0'")
            .await?;
        for last in [done, None] {
            assert_eq!(
                record_due_bar(&db, end + Duration::seconds(10), last).await?,
                done
            );
            assert_eq!(latest(&db).await?.unwrap().snapshot, saved.snapshot);
        }
        // Even if the newer bar is already stored, a warning reads only the previous close.
        record_due_bar(&db, dt("2026-12-07 11:17:00"), done).await?;
        let recent = latest(&db).await?.unwrap();
        assert_eq!(recent.bar_end, WARNING);
        assert_eq!(recent.snapshot.status, "unavailable");
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../quality/fixtures/four-signals.json"))?;
        let mut e: pattern_events::Model =
            serde_json::from_value(fixture["cases"][0]["event"].clone())?;
        e.symbol = "PX0".into();
        e.warning_ts = WARNING.into();
        e.state = "pending".into();
        pattern_events::Entity::insert(e.clone().into_active_model())
            .exec(&db)
            .await?;
        observe(&db, &e).await?;
        let live = display(&db, std::slice::from_ref(&e)).await;
        assert_eq!(live[&e.id], saved.snapshot);
        // First warning after an upgrade may reference a pre-upgrade close.
        e.id += 1;
        e.symbol = "BU0".into();
        pattern_events::Entity::insert(e.clone().into_active_model())
            .exec(&db)
            .await?;
        db.execute_unprepared("UPDATE energy_regime_bars SET snapshot_json=json_set(
            json_remove(snapshot_json,'$.peers_pct'),'$.observed_at','2026-12-07 11:00:05')
            WHERE bar_end='2026-12-07 11:00:00'").await?;
        observe(&db, &e).await?;
        forward::flush(&db).await?;
        let live = display(&db, std::slice::from_ref(&e)).await;
        let peer = live[&e.id].peers_pct.as_ref().unwrap()["BU0"];
        assert!((peer - saved.snapshot.peers_pct.unwrap()["BU0"]).abs() < 1e-10);
        db.execute_unprepared("UPDATE energy_context_v2 SET phase='trigger'").await?;
        let live = display(&db, std::slice::from_ref(&e)).await;
        assert!(live[&e.id].peers_pct.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn complete_session_has_23_distinct_records_even_with_no_signals() -> Result<()> {
        let db = db().await;
        let start = dt("2026-12-07 00:00:00");
        let mut last = None;
        for i in 0..96 {
            let now = start + Duration::minutes(i * 15 + 2);
            last = record_due_bar(&db, now, last).await?;
        }
        let count = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT count(*) AS n FROM energy_regime_bars",
            ))
            .await?
            .unwrap();
        assert_eq!(count.try_get::<i64>("", "n")?, 23);
        assert_eq!(last, Some(dt("2026-12-07 23:00:00")));
        assert_eq!(
            record_due_bar(&db, dt("2026-12-12 09:17:00"), last).await?,
            last
        );
        assert_eq!(
            record_due_bar(&db, dt("2026-12-08 09:22:00"), last).await?,
            last
        );
        Ok(())
    }

    #[tokio::test]
    async fn live_hook_excludes_late_and_historical_events() -> Result<()> {
        let db = db().await;
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../quality/fixtures/four-signals.json"))?;
        let mut event: pattern_events::Model =
            serde_json::from_value(fixture["cases"][0]["event"].clone())?;
        event.symbol = "EG0".into();
        let now = chrono::Utc::now().naive_utc() + Duration::hours(8);
        let prev = expected_closes(&now.format(TS).to_string()).unwrap()[0].clone();
        db.execute(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO energy_regime_bars VALUES(?,?,'{}','[]')",
            [VERSION.into(), prev.into()],
        ))
        .await?;
        event.warning_ts = (now - Duration::seconds(180)).format(TS).to_string();
        observe_live(&db, &event).await;
        event.warning_ts = now.format(TS).to_string();
        super::super::repo::set_settings(
            &db,
            &HashMap::from([("signal_origin".into(), "historical_rebuild".into())]),
        )
        .await?;
        observe_live(&db, &event).await;
        let count = || async {
            db.query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT count(*) AS n FROM energy_regime_links",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap()
        };
        assert_eq!(count().await, 0);
        super::super::repo::set_settings(
            &db,
            &HashMap::from([("signal_origin".into(), "live".into())]),
        )
        .await?;
        observe_live(&db, &event).await;
        observe_live(&db, &event).await;
        assert_eq!(count().await, 1);
        Ok(())
    }

    #[tokio::test]
    async fn confirmed_roll_only_and_strict_cutoff() {
        let db = db().await;
        db.execute_unprepared(
            "INSERT INTO klines VALUES
            ('BU0','15m','2026-12-07 15:00:00',1,1,1,1,1,1,'test'),
            ('BU0','15m','2026-12-07 21:15:00',2,4,2,4,1,1,'test'),
            ('BU0','15m','2026-12-07 21:30:00',4,4,4,4,1,1,'test');
            INSERT INTO rollovers VALUES ('BU0','2026-12-07 21:05:00','a','b',0,'','');",
        )
        .await
        .unwrap();
        let cutoff = "2026-12-07 21:30:00";
        let ts = "2026-12-07 21:15:00";
        let before = prices(&db, cutoff).await.unwrap();
        assert!(!before.contains_key(cutoff));
        assert_eq!(before[ts][0], Some((4f64.ln() * 100., false)));
        db.execute_unprepared("UPDATE rollovers SET confirmed=1")
            .await
            .unwrap();
        assert_eq!(
            prices(&db, cutoff).await.unwrap()[ts][0],
            Some((2f64.ln() * 100., true))
        );
    }

    #[tokio::test]
    #[ignore = "requires local research snapshots under outputs/regime_20261215"]
    async fn matches_original_trades() -> Result<()> {
        let db = db().await;
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../outputs/regime_20261215");
        let bars: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("bars.json"))?)?;
        for sym in BASKET {
            for chunk in bars[sym]["b"].as_array().unwrap().chunks(200) {
                let values = chunk
                    .iter()
                    .map(|b| {
                        format!(
                            "('{sym}','15m','{}',{},{},{},{},1,1,'test')",
                            b[0].as_str().unwrap(),
                            b[1],
                            b[2],
                            b[3],
                            b[4]
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                db.execute_unprepared(&format!("INSERT INTO klines VALUES {values}"))
                    .await?;
            }
            for dt in bars[sym]["roll"].as_array().unwrap() {
                db.execute(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO rollovers VALUES (?,?,'a','b',1,'','')",
                    [sym.into(), dt.as_str().unwrap().into()],
                ))
                .await?;
            }
        }
        let mut snapshots = HashMap::<String, EnergyRegime>::new();
        let (mut n, mut risk) = (0, 0);
        for row in csv::Reader::from_path(root.join("signals.csv"))?
            .deserialize::<HashMap<String, String>>()
        {
            let row = row?;
            if row["能化"] != "True" {
                continue;
            }
            let t = &row["预警"];
            if !snapshots.contains_key(t) {
                let prev = expected_closes(t).unwrap()[0].clone();
                snapshots.insert(
                    t.clone(),
                    calculate_close(&db, NaiveDateTime::parse_from_str(&prev, TS)?)
                        .await?
                        .0,
                );
            }
            let s = &snapshots[t];
            assert_eq!(s.as_of.as_ref(), Some(&row["行情截至"]), "{t}");
            assert!(
                (s.efficiency.unwrap() - row["路径效率"].parse::<f64>()?).abs() < 0.000001,
                "{t}"
            );
            assert_eq!(s.reversed, Some(row["两次开盘反转"] == "1.000000"), "{t}");
            assert_eq!(s.status == "risk", row["风险提示"] == "True", "{t}");
            n += 1;
            risk += usize::from(s.status == "risk");
        }
        assert_eq!((snapshots.len(), n, risk), (239, 318, 60));
        Ok(())
    }
}
