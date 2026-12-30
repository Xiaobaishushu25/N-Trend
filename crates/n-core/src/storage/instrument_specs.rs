//! Contract identity comes from actual_heads. Never derive a rollover from CTP.
use anyhow::Result;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait, Value};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;

fn sql(s: &str, a: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, s, a)
}
pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared("
 CREATE TABLE IF NOT EXISTS instrument_observations(
 instrument TEXT NOT NULL, source TEXT NOT NULL, day TEXT NOT NULL, tick INTEGER NOT NULL,
 multiple INTEGER NOT NULL, observed INTEGER NOT NULL, details TEXT NOT NULL,
 PRIMARY KEY(instrument,source)) WITHOUT ROWID;
 CREATE TABLE IF NOT EXISTS instrument_spec_history(
 version INTEGER PRIMARY KEY, instrument TEXT NOT NULL, source TEXT NOT NULL,
 day TEXT NOT NULL,tick INTEGER NOT NULL,multiple INTEGER NOT NULL,observed INTEGER NOT NULL,details TEXT NOT NULL);
 CREATE INDEX IF NOT EXISTS spec_history_key ON instrument_spec_history(instrument,version);
 CREATE TRIGGER IF NOT EXISTS spec_initial AFTER INSERT ON instrument_observations BEGIN
 INSERT INTO instrument_spec_history VALUES(NULL,new.instrument,new.source,new.day,new.tick,new.multiple,new.observed,new.details); END;
 CREATE TRIGGER IF NOT EXISTS spec_changed AFTER UPDATE ON instrument_observations
 WHEN old.tick<>new.tick OR old.multiple<>new.multiple BEGIN
 INSERT INTO instrument_spec_history VALUES(NULL,new.instrument,new.source,new.day,new.tick,new.multiple,new.observed,new.details); END;
 ").await?;
    Ok(())
}
// Fixed decimal units for equality, including 0.002 and 0.005.
fn units(t: f64) -> Option<i64> {
    let n = t * 1e8;
    (t.is_finite() && t > 0. && t < 1e6 && n.round() >= 1. && (n - n.round()).abs() < 1e-4)
        .then(|| n.round() as i64)
}
pub fn trading_day() -> String {
    let now = chrono::Utc::now().naive_utc() + chrono::Duration::hours(8);
    crate::session::TradingSessionSpec::new("AU", crate::session::classify_night_session("AU"))
        .trading_day(&now)
        .format("%Y%m%d")
        .to_string()
}
async fn save(
    db: &impl ConnectionTrait,
    key: &str,
    src: &str,
    day: &str,
    tick: f64,
    m: i64,
    at: i64,
    details: Json,
) -> Result<()> {
    let Some(t) = units(tick) else {
        anyhow::bail!("invalid tick")
    };
    db.execute(sql("INSERT INTO instrument_observations VALUES(?,?,?,?,?,?,?) ON CONFLICT(instrument,source)
 DO UPDATE SET day=excluded.day,tick=excluded.tick,multiple=excluded.multiple,observed=excluded.observed,details=excluded.details
 WHERE excluded.observed>=observed AND (excluded.observed>observed OR excluded.tick<>tick OR excluded.multiple<>multiple OR excluded.day<>day)",
 vec![key.into(),src.into(),day.into(),t.into(),m.into(),at.into(),details.to_string().into()])).await?;
    Ok(())
}
pub(super) async fn observe_tq(
    db: &impl ConnectionTrait,
    s: &str,
    key: &str,
    t: f64,
    m: i64,
) -> Result<()> {
    if db
        .query_one(sql(
            "SELECT 1 FROM actual_heads WHERE symbol=? AND instrument=? AND tick=?",
            vec![s.into(), key.into(), t.into()],
        ))
        .await?
        .is_some()
    {
        save(
            db,
            key,
            "tq",
            &trading_day(),
            t,
            m.max(0),
            chrono::Utc::now().timestamp(),
            Json::Null,
        )
        .await?;
    }
    Ok(())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub day: String,
    pub sim: bool,
    pub rows: Vec<Contract>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contract {
    pub instrument_id: String,
    pub exchange_id: String,
    pub product: String,
    pub delivery: i64,
    pub price_tick: f64,
    pub volume_multiple: i64,
    pub trading_day: String,
    pub updated_at: f64,
    pub is_trading: bool,
    pub open_date: String,
    pub expire_date: String,
    pub min_limit: i64,
    pub max_limit: i64,
}
impl Contract {
    pub fn valid(&self) -> bool {
        let id = &self.instrument_id;
        let p = id.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = &id[p.len()..];
        let delivery = self.delivery.to_string();
        crate::trader::model::is_actual_futures_contract(id)
            && matches!(
                self.exchange_id.as_str(),
                "DCE" | "CZCE" | "SHFE" | "INE" | "GFEX" | "CFFEX"
            )
            && p.eq_ignore_ascii_case(&self.product)
            && delivery.len() == 6
            && delivery.ends_with(digits)
            && (1..=12).contains(&(self.delivery % 100))
            && self.volume_multiple > 0
            && self.volume_multiple < 10000000
            && units(self.price_tick).is_some()
            && self.updated_at.is_finite()
    }
    pub fn key(&self) -> String {
        format!(
            "{}.{}@{}",
            self.exchange_id, self.instrument_id, self.delivery
        )
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spec {
    pub symbol: String,
    pub instrument: String,
    pub contract: String,
    pub tick: f64,
    pub multiple: Option<i64>,
    pub status: String,
    pub day: String,
    pub version: i64,
    pub sources: Vec<Json>,
    pub configured: f64,
}
pub(super) async fn analysis_ticks(db: &DatabaseConnection) -> Result<BTreeMap<String, f64>> {
    let mut result = BTreeMap::new();
    for r in db
        .query_all(sql(
            "SELECT symbol,tick FROM actual_heads WHERE tick>0",
            vec![],
        ))
        .await?
    {
        result.insert(r.try_get("", "symbol")?, r.try_get("", "tick")?);
    }
    Ok(result)
}

pub async fn list(db: &impl ConnectionTrait) -> Result<Vec<Spec>> {
    let rows=db.query_all(sql("SELECT s.code,s.tick_size,a.instrument,a.contract,a.tick,o.source,o.day,o.tick ot,o.multiple,o.observed,
 (SELECT max(version) FROM instrument_spec_history h WHERE h.instrument=a.instrument) version
 FROM symbols s LEFT JOIN actual_heads a ON a.symbol=s.code LEFT JOIN instrument_observations o ON o.instrument=a.instrument
 WHERE s.enabled=1 ORDER BY s.code,o.source",vec![])).await?;
    let mut entries = BTreeMap::new();
    let day = trading_day();
    for row in rows {
        let symbol: String = row.try_get("", "code")?;
        let configured = row.try_get("", "tick_size")?;
        let tick = row
            .try_get::<Option<f64>>("", "tick")?
            .unwrap_or(configured);
        let x = entries.entry(symbol.clone()).or_insert(Spec {
            symbol,
            configured,
            tick,
            instrument: row
                .try_get::<Option<String>>("", "instrument")?
                .unwrap_or_default(),
            contract: row
                .try_get::<Option<String>>("", "contract")?
                .unwrap_or_default(),
            version: row
                .try_get::<Option<i64>>("", "version")?
                .unwrap_or_default(),
            day: day.clone(),
            multiple: None,
            status: "pending".into(),
            sources: vec![],
        });
        let Some(src) = row.try_get::<Option<String>>("", "source")? else {
            continue;
        };
        let m: i64 = row.try_get("", "multiple")?;
        let t: i64 = row.try_get("", "ot")?;
        let date: String = row.try_get("", "day")?;
        let at: i64 = row.try_get("", "observed")?;
        x.sources
            .push(json!({"source":src,"day":date,"tick":t as f64/1e8,"multiple":m,"at":at}));
        let max_age = if src == "tq" { 5400 } else { 3900 };
        if date != day || !(0..=max_age).contains(&(chrono::Utc::now().timestamp() - at)) {
            continue;
        }
        if Some(t) != units(tick) || (m > 0 && x.multiple.is_some_and(|a| a != m)) {
            x.status = "conflict".into();
        }
        if m > 0 && x.multiple.is_none() {
            x.multiple = Some(m);
        }
        if x.status != "conflict"
            && (x.status == "pending" || src == "live" || src == "sim" && x.status != "live")
        {
            x.status = src;
        }
    }
    Ok(entries.into_values().collect())
}
pub async fn ingest(db: &DatabaseConnection, reports: &[Report]) -> Result<Vec<Spec>> {
    let day = trading_day();
    let tx = db.begin().await?;
    for report in reports.iter().filter(|r| r.day == day) {
        for r in report
            .rows
            .iter()
            .filter(|r| r.valid() && r.trading_day == day)
        {
            save(
                &tx,
                &r.key(),
                if report.sim { "sim" } else { "live" },
                &day,
                r.price_tick,
                r.volume_multiple,
                r.updated_at as i64,
                json!(r),
            )
            .await?;
        }
    }
    let mut items = list(&tx).await?;
    for x in &mut items {
        if !x.sources.iter().any(|s| {
            s["source"] == "tq"
                && s["day"] == day
                && s["multiple"].as_i64().is_some_and(|m| m > 0)
                && chrono::Utc::now().timestamp() - s["at"].as_i64().unwrap_or(0) < 5400
        }) {
            continue;
        }
        // A second live counter must not silently win by arrival order.
        if reports
            .iter()
            .filter(|r| r.day == day)
            .flat_map(|r| &r.rows)
            .any(|r| {
                r.valid()
                    && r.key() == x.instrument
                    && r.trading_day == day
                    && (units(r.price_tick) != units(x.tick)
                        || Some(r.volume_multiple) != x.multiple)
            })
        {
            x.status = "conflict".into();
        }
        if x.status == "live"
            && x.tick != x.configured
            && x.sources
                .iter()
                .any(|o| o["source"] == "tq" && o["day"] == day)
        {
            tx.execute(sql("UPDATE symbols SET tick_size=? WHERE code=? AND tick_size=? AND EXISTS(SELECT 1 FROM actual_heads WHERE symbol=? AND instrument=? AND tick=?)",
 vec![x.tick.into(),x.symbol.clone().into(),x.configured.into(),x.symbol.clone().into(),x.instrument.clone().into(),x.tick.into()])).await?;
        }
    }
    tx.commit().await?;
    Ok(items)
}
pub async fn history(db: &DatabaseConnection) -> Result<Vec<Json>> {
    let mut out = vec![];
    for r in db
        .query_all(sql(
            "SELECT * FROM instrument_spec_history ORDER BY version DESC LIMIT 500",
            vec![],
        ))
        .await?
    {
        out.push(json!({"version":r.try_get::<i64>("","version")?,"instrument":r.try_get::<String>("","instrument")?,
 "source":r.try_get::<String>("","source")?,"day":r.try_get::<String>("","day")?,
 "tick":r.try_get::<i64>("","tick")? as f64/1e8,"multiple":r.try_get::<i64>("","multiple")?,"at":r.try_get::<i64>("","observed")?}));
    }
    Ok(out)
}
/// Effective observations are bounded by the main-contract mapping and the time
/// we learned the value. Never project today's quote back into a prior segment.
#[derive(Default)]
pub struct Timeline(Vec<(String, String, f64, i64, i64)>);
impl Timeline {
    pub async fn load(db: &DatabaseConnection, symbol: &str) -> Result<Self> {
        let mut out = Self::default();
        for row in db.query_all(sql("SELECT datetime(a.boundary,'+1 second') first_ts,coalesce((SELECT min(n.boundary) FROM actual_segments n WHERE n.symbol=a.symbol AND n.day>a.day),'9999') stop,
   datetime(h.observed,'unixepoch','+8 hours') seen,h.tick,h.multiple,h.version
   FROM actual_segments a JOIN instrument_spec_history h ON h.instrument=a.instrument
   WHERE a.symbol=? AND h.source='tq' AND h.multiple>0 ORDER BY h.observed,h.version",vec![symbol.into()])).await?{
   // Bars at the exact rollover boundary still belong to the previous segment.
   let start = row.try_get::<String>("","first_ts")?.max(row.try_get("","seen")?);
   out.0.push((start,row.try_get("","stop")?,row.try_get::<i64>("","tick")? as f64/1e8,row.try_get("","multiple")?,row.try_get("","version")?));
  }
        Ok(out)
    }
    pub fn at(
        &self,
        symbol: &str,
        ts: &str,
        t: Option<f64>,
        m: Option<f64>,
    ) -> (Option<f64>, Option<f64>, Option<i64>) {
        if let Some((_, _, tick, mult, v)) = self
            .0
            .iter()
            .rev()
            .find(|(a, b, ..)| a.as_str() <= ts && ts <= b.as_str())
        {
            return (Some(*tick), Some(*mult as f64), Some(*v));
        }
        let tick = match symbol.trim_end_matches('0') {
            "Y" | "P" if ts < "2026-04-09 21:00:00" => Some(2.),
            "LC" if ts < "2024-12-17 18:00:00" => Some(50.),
            _ => t,
        };
        (tick, m, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn instrument_specs_sources_and_rollover() -> Result<()> {
        let file = std::env::temp_dir().join(format!("specs-{}.db", uuid::Uuid::new_v4()));
        let db = crate::storage::connect(&file).await?;
        db.execute_unprepared("INSERT INTO symbols(code,name,variety,exchange,node,watchlist,enabled,sort_index,tick_size,is_followed,created_at,updated_at) VALUES('Y0','','','DCE','',1,1,0,2,1,'','');
 INSERT INTO actual_heads(symbol,instrument,contract,day,boundary,tick,revision,last_minute,ready) VALUES('Y0','DCE.y2705@202705','DCE.y2705','2026-12-01','',1,1,'',1);").await?;
        let day = trading_day();
        observe_tq(&db, "Y0", "DCE.y2705@202705", 1., 10).await?;
        assert_eq!(list(&db).await?[0].status, "tq");
        let mut rep = Report {
            day: day.clone(),
            sim: false,
            rows: vec![Contract {
                instrument_id: "y2705".into(),
                exchange_id: "DCE".into(),
                product: "y".into(),
                delivery: 202705,
                price_tick: 2.,
                volume_multiple: 10,
                trading_day: day,
                updated_at: chrono::Utc::now().timestamp() as f64,
                is_trading: true,
                open_date: String::new(),
                expire_date: String::new(),
                min_limit: 1,
                max_limit: 100,
            }],
        };

        let x = ingest(&db, &[rep.clone()]).await?;
        let client = crate::trader::CtpTraderClient::for_port(0);
        client.expect_identity("test", "test");
        client.apply_specs(&rep, &x);
        assert!(!client.verified_spec("y2705", "DCE", 2.).is_some());
        assert_eq!(x[0].status, "conflict");
        assert_eq!(list(&db).await?[0].configured, 2.);
        rep.rows[0].price_tick = 1.;
        let x = ingest(&db, &[rep.clone()]).await?;
        client.apply_specs(&rep, &x);
        assert!(client.verified_spec("Y2705", "DCE", 1.).is_some());
        assert!(client.verified_spec("Y2705", "SHFE", 1.).is_none());
        assert!(!client.verified_spec("Y2705", "DCE", 2.).is_some());
        assert!(!client.verified_spec("Y2709", "DCE", 1.).is_some());
        client.expect_identity("test", "different");
        assert!(!client.verified_spec("Y2705", "DCE", 1.).is_some());
        assert_eq!(x[0].status, "live");
        assert_eq!(list(&db).await?[0].configured, 1.);
        ingest(&db, &[rep.clone()]).await?;
        assert_eq!(history(&db).await?.len(), 3);
        db.execute_unprepared(
            "UPDATE actual_heads SET contract='DCE.y2709',instrument='DCE.y2709@202709'",
        )
        .await?;
        assert_eq!(list(&db).await?[0].status, "pending");
        assert_eq!(history(&db).await?.len(), 3);
        db.execute_unprepared("INSERT INTO actual_segments VALUES('Y0','2099-01-01','DCE.y2705@202705','DCE.y2705',202705,'2099-01-01 15:00:00',1),
        ('Y0','2099-01-02','DCE.y2709@202709','DCE.y2709',202709,'2099-01-02 15:00:00',1);").await?;
        let timeline = Timeline::load(&db, "Y0").await?;
        let version = |ts| timeline.at("Y0", ts, None, None).2;
        assert!(version("2099-01-01 15:00:00").is_none());
        assert!(version("2099-01-01 21:15:00").is_some());
        assert!(version("2099-01-02 15:00:00").is_some());
        assert!(version("2099-01-02 21:15:00").is_none());
        db.close().await?;
        let _ = std::fs::remove_file(file);
        Ok(())
    }
    #[test]
    fn decimals_and_defaults() {
        let t = Timeline::default();
        assert_eq!(
            t.at("Y0", "2026-04-09 15:00:00", Some(1.), Some(10.)).0,
            Some(2.)
        );
        assert_eq!(
            t.at("Y0", "2026-04-09 21:15:00", Some(1.), Some(10.)).0,
            Some(1.)
        );
        assert_eq!(units(0.002), Some(200000));
        assert_eq!(units(f64::NAN), None);
        for (s, t, m) in [
            ("Y", 1., 10.),
            ("PX", 2., 5.),
            ("JD", 1., 10.),
            ("BU", 1., 10.),
            ("ZC", 0.2, 100.),
            ("CY", 5., 5.),
            ("TL", 0.01, 10000.),
            ("TS", 0.002, 20000.),
        ] {
            assert_eq!(
                (
                    crate::precision::default_tick(s, ""),
                    crate::precision::default_multiplier(s, "")
                ),
                (t, m)
            );
        }
    }
}
