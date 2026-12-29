use super::{error, store::sql, ReviewEngine};
use anyhow::Result;
use futures_util::TryStreamExt;
use n_protocol::review::*;
use sea_orm::{ConnectionTrait, StreamTrait, TransactionTrait, Value};

/// Input is ordered by symbol, entry time, warning time and stable source ID.
/// An unresolved open position has no end. Terminal uncertain outcomes do
/// not supply a reliable holding interval and must not lock future contracts.
#[derive(Default)]
pub(super) struct Position(Option<(String, String, Option<String>)>);
impl Position {
    pub(super) fn admit(
        &mut self,
        symbol: &str,
        key: &str,
        entry: &str,
        exit: Option<String>,
        state: &str,
    ) -> Option<String> {
        if let Some((s, id, end)) = &self.0 {
            if s == symbol && end.as_deref().is_none_or(|t| entry <= t) {
                return Some(id.clone());
            }
        }
        if state == "open" || exit.is_some() {
            self.0 = Some((symbol.into(), key.into(), exit));
        }
        None
    }
}

impl ReviewEngine {
    pub(super) async fn conflicts(&self, job: Option<&str>) -> Result<String> {
        let statement = match job {
            Some(id) => sql(
                "SELECT r.symbol,r.event_id,r.entry_ts,
                 coalesce(r.exit_ts,json_extract(r.summary_json,'$.terminal_ts')) exit_ts,r.state
                 FROM review_staging s JOIN review_results r USING(result_version)
                 WHERE s.job_id=? AND r.entry_ts IS NOT NULL
                 ORDER BY r.symbol,r.entry_ts,r.warning_ts,r.event_id",
                vec![id.into()],
            ),
            None => sql(
                "SELECT symbol,event_id,entry_ts,coalesce(exit_ts,json_extract(summary_json,'$.terminal_ts')) exit_ts,state
                 FROM review_current WHERE entry_ts IS NOT NULL ORDER BY symbol,entry_ts,warning_ts,event_id",
                vec![],
            ),
        };
        let mut rows = self.db.stream(statement).await?;
        let mut pos = Position::default();
        let mut skipped = Vec::new();
        while let Some(r) = rows.try_next().await? {
            let id: i64 = r.try_get("", "event_id")?;
            if let Some(by) = pos.admit(
                &r.try_get::<String>("", "symbol")?,
                &id.to_string(),
                &r.try_get::<String>("", "entry_ts")?,
                r.try_get("", "exit_ts")?,
                &r.try_get::<String>("", "state")?,
            ) {
                skipped.push((id, by));
            }
        }
        Ok(serde_json::to_string(&skipped)?)
    }
    pub(super) async fn seed_paths(&self) -> Result<()> {
        if self
            .db
            .query_one(sql("SELECT 1 FROM review_schedule WHERE seeded=0", vec![]))
            .await?
            .is_some()
        {
            let conflicts = self.conflicts(None).await?;
            let tx = self.db.begin().await?;
            tx.execute(sql("UPDATE review_schedule SET seeded=1", vec![]))
                .await?;
            tx.execute(sql("DELETE FROM review_conflicts", vec![]))
                .await?;
            tx.execute(insert_conflicts(conflicts)).await?;
            tx.commit().await?;
        }
        Ok(())
    }
    pub async fn strategy_review(&self, q: StrategyReviewQuery) -> Result<StrategyReviewPage> {
        let _slot = self
            .query_slots
            .try_acquire()
            .map_err(|_| error("QUEUE_FULL", "复盘查询繁忙"))?;
        let continuous = q.mode == ReviewMode::Continuous;
        let (source, key, revision) = match q.strategy {
            ReviewStrategy::NPattern => (
                "review_current c LEFT JOIN review_conflicts b USING(event_id)",
                "c.event_id",
                "SELECT revision AS rev FROM review_state WHERE id=1",
            ),
            ReviewStrategy::KeyZone => (
                "review_zone c",
                "c.signal_key",
                "SELECT zone_revision AS rev FROM review_schedule WHERE id=1",
            ),
        };
        let block = if continuous { "blocker" } else { "NULL" };
        let state = format!("CASE WHEN {block} IS NULL THEN c.state ELSE 'skipped' END");
        let mut clause = String::from("1");
        let mut args: Vec<Value> = vec![];
        let invalid = || error("INVALID_QUERY", "复盘筛选条件无效");
        if q.from > q.through && q.through.is_some() {
            return Err(invalid());
        }
        for (cmp, date) in [(">=", q.from), ("<", q.through)] {
            if let Some(d) = date {
                let mut day =
                    chrono::NaiveDate::parse_from_str(&d, "%Y-%m-%d").map_err(|_| invalid())?;
                if cmp == "<" {
                    day = day.succ_opt().ok_or_else(invalid)?;
                }
                clause.push_str(&format!(" AND c.warning_ts {cmp} ?"));
                args.push(day.to_string().into());
            }
        }
        for (column, v) in [
            ("c.symbol", q.symbol),
            ("c.direction", q.direction),
            (&state[..], q.state),
        ] {
            if let Some(v) = v {
                if v.is_empty() || v.len() > 40 {
                    return Err(invalid());
                }
                clause.push_str(&format!(" AND {column}=?"));
                args.push(v.into());
            }
        }
        let tx = self.db.begin().await?;
        let rev = tx
            .query_one(sql(revision, vec![]))
            .await?
            .unwrap()
            .try_get("", "rev")?;
        if q.revision.is_some_and(|n| n != rev) {
            return Err(error("SNAPSHOT_EXPIRED", "复盘结果已更新，请刷新首页"));
        }
        let stats = tx
            .query_one(sql(
                &format!(
                    "SELECT count(*) AS total,count({block}) AS skipped,
         count(CASE WHEN {state}='closed' THEN 1 END) AS closed,
         sum(CASE WHEN {state}='closed' THEN c.net_r END) AS net
         FROM {source} WHERE {clause}"
                ),
                args.clone(),
            ))
            .await?
            .unwrap();
        args.push((q.offset as i64).into());
        let rows = tx
            .query_all(sql(
                &format!(
                    "SELECT CAST({key} AS TEXT) AS k,c.summary_json,{block} AS blocked
         FROM {source} WHERE {clause} ORDER BY c.warning_ts DESC,{key} DESC LIMIT 50 OFFSET ?"
                ),
                args,
            ))
            .await?;
        tx.commit().await?;
        let mut items = Vec::with_capacity(rows.len());
        for r in rows {
            let mut summary: ReviewSummary =
                serde_json::from_str(&r.try_get::<String>("", "summary_json")?)?;
            let blocked_by: Option<String> = r.try_get("", "blocked")?;
            if blocked_by.is_some() {
                summary = ReviewSummary {
                    event_id: summary.event_id,
                    symbol: summary.symbol,
                    direction: summary.direction,
                    warning_ts: summary.warning_ts,
                    grade: summary.grade,
                    level: summary.level,
                    plan: summary.plan,
                    scores: summary.scores,
                    state: "skipped".into(),
                    ..Default::default()
                };
            }
            items.push(StrategyReviewItem {
                key: r.try_get("", "k")?,
                blocked_by,
                summary,
            });
        }
        Ok(StrategyReviewPage {
            revision: rev,
            total: stats.try_get("", "total")?,
            closed: stats.try_get("", "closed")?,
            skipped: stats.try_get("", "skipped")?,
            net_r: stats.try_get("", "net")?,
            items,
        })
    }
}
pub(super) fn insert_conflicts(data: String) -> sea_orm::Statement {
    sql("INSERT OR REPLACE INTO review_conflicts(event_id,blocker) SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?)",vec![data.into()])
}

#[test]
fn position_is_per_symbol_and_never_extends_a_skipped_trade() {
    let mut pos = Position::default();
    assert_eq!(
        pos.admit("A", "1", "09:00", Some("09:15".into()), "closed"),
        None
    );
    assert_eq!(
        pos.admit("A", "2", "09:15", Some("10:00".into()), "closed")
            .as_deref(),
        Some("1")
    );
    assert_eq!(pos.admit("A", "3", "09:20", None, "open"), None);
    assert_eq!(
        pos.admit("A", "4", "11:00", None, "open").as_deref(),
        Some("3")
    );
    assert_eq!(pos.admit("B", "5", "09:00", None, "open"), None);
}
