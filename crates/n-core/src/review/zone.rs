//! Server-only reference replay. Never writes pattern events or execution state.
use super::{
    replay::{self, CalendarInput, ReferenceSignal},
    store::sql,
    unified::Position,
    ReviewEngine,
};
use crate::{
    analyze::{strategy::MarketSnapshot, zone},
    service::Services,
    storage::cache_revisions::market_series_change_start,
};
use anyhow::{ensure, Context, Result};
use chrono::{Duration, Timelike, Utc};
use n_protocol::review::*;
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

type Plans = BTreeMap<String, ReviewSummary>;
fn collect(plans: &mut Plans, symbol: &str, ts: &str, tick: f64, event: &Value) -> Result<()> {
    for (route, v) in [("reaction", &event["verdict"]), ("RC5", &event["rc5"])] {
        let short = if route == "RC5" {
            if v.is_null() {
                continue;
            }
            match v["z"][0].as_i64() {
                Some(1) => true,
                Some(-1) => false,
                _ => anyhow::bail!("invalid RC5 side"),
            }
        } else {
            if v["accepted"] != true || event["conflict"] == true {
                continue;
            }
            match v["direction"].as_str() {
                Some("空") => true,
                Some("多") => false,
                _ => anyhow::bail!("invalid zone direction"),
            }
        };
        let entry = v["entry"].as_i64().context("missing zone entry")? as f64 * tick;
        let stop = v["stop"].as_i64().context("missing zone stop")? as f64 * tick;
        let risk = (entry - stop) * if short { -1. } else { 1. };
        ensure!(risk > 0. && risk.is_finite(), "invalid zone risk");
        let kind = if route == "RC5" {
            "RC5"
        } else {
            v["tags"][0].as_str().unwrap_or("区域")
        };
        plans.insert(
            format!("{symbol}/{ts}/{kind}"),
            ReviewSummary {
                symbol: symbol.into(),
                warning_ts: ts.into(),
                direction: if short { "down" } else { "up" }.into(),
                level: kind.into(),
                state: "pending".into(),
                plan: ReviewPlan {
                    entry: Some(entry),
                    stop: Some(stop),
                    reference_target: Some(entry + (entry - stop)),
                    risk: Some(risk),
                    rr: Some(1.),
                },
                ..Default::default()
            },
        );
    }
    Ok(())
}

fn blockers(plans: &Plans) -> BTreeMap<String, String> {
    let mut order: Vec<_> = plans
        .iter()
        .filter_map(|(key, s)| Some((s.entry_ts.as_ref()?, &s.warning_ts, key)))
        .collect();
    order.sort_unstable();
    let mut position = Position::default();
    let mut result = BTreeMap::new();
    for (entry, _, key) in order {
        let s = &plans[key];
        if let Some(by) = position.admit(
            &s.symbol,
            key,
            entry,
            s.exit_ts.clone().or_else(|| s.terminal_ts.clone()),
            &s.state,
        ) {
            result.insert(key.clone(), by);
        }
    }
    result
}

pub(super) fn rebuild_window() -> String {
    let now = Utc::now() + Duration::hours(8);
    if (15 * 60 + 15..20 * 60 + 45).contains(&(now.hour() * 60 + now.minute()))
        && crate::session::SessionCalendar::is_trading_day(&now.date_naive())
    {
        now.date_naive().to_string()
    } else {
        String::new()
    }
}

impl ReviewEngine {
    /// One symbol per worker turn. A round-robin cursor prevents a bad symbol
    /// from starving the rest. Only committed generations advance durable heads.
    pub async fn strategy_step(&self, services: &Services, cursor: &mut String) -> Result<bool> {
        let day = rebuild_window();
        self.strategy_step_for(services, cursor, day).await
    }

    pub(crate) async fn strategy_step_for(
        &self,
        services: &Services,
        cursor: &mut String,
        day: String,
    ) -> Result<bool> {
        let _guard = self.worker.lock().await;
        let now = Utc::now() + Duration::hours(8);
        let due="SELECT 1 FROM review_schedule WHERE rebuild_day<>? AND NOT EXISTS(SELECT 1 FROM review_jobs WHERE status IN ('queued','running'))";
        if !day.is_empty()
            && self
                .db
                .query_one(sql(due, vec![day.clone().into()]))
                .await?
                .is_some()
        {
            self.schedule_daily(&day).await?;
        }
        let work="SELECT z.symbol,z.tick,z.generation,z.origin,z.bar_end,coalesce(r.revision,0) raw,
        h.raw_revision,h.rebuild_day,h.origin old_origin,h.tick old_tick
        FROM zone_state z JOIN symbols s ON s.code=z.symbol AND s.enabled=1
        LEFT JOIN review_zone_heads h USING(symbol)
        LEFT JOIN market_series_revisions r ON r.symbol=z.symbol AND r.timeframe='5m'
        WHERE z.version=?1 AND z.caught_up=1 AND z.series=(SELECT coalesce(sum(revision),0) FROM market_series_revisions WHERE symbol=z.symbol AND timeframe IN ('15m','rollovers'))
        AND (h.generation IS NULL OR h.generation<>z.generation OR h.raw_revision<>coalesce(r.revision,0) OR h.version<>?1 OR (?2<>'' AND h.rebuild_day<>?2))
        ORDER BY z.symbol<=?3,z.symbol LIMIT 1";
        let Some(row) = self
            .db
            .query_one(sql(
                work,
                vec![
                    zone::VERSION.into(),
                    day.clone().into(),
                    cursor.clone().into(),
                ],
            ))
            .await?
        else {
            return Ok(false);
        };
        let symbol: String = row.try_get("", "symbol")?;
        cursor.clone_from(&symbol);
        let origin: String = row.try_get("", "origin")?;
        let end: String = row.try_get("", "bar_end")?;
        let generation: i64 = row.try_get("", "generation")?;
        let raw_rev: i64 = row.try_get("", "raw")?;
        let tick: f64 = row.try_get("", "tick")?;
        let previous = row
            .try_get::<Option<String>>("", "rebuild_day")?
            .unwrap_or_default();
        let full = !day.is_empty() && day != previous;
        let rebuild_day = if full { day } else { previous };
        let old_rev = row
            .try_get::<Option<i64>>("", "raw_revision")?
            .unwrap_or_default();
        let changed = if old_rev == raw_rev {
            Some(String::from("~"))
        } else {
            market_series_change_start(&self.db, &symbol, "5m", old_rev, raw_rev).await?
        };
        let rollover = !full
            && row
                .try_get::<Option<String>>("", "old_origin")?
                .as_ref()
                .is_some_and(|o| o < &origin);
        let reusable = !full
            && row.try_get::<Option<String>>("", "old_origin")?.as_ref() == Some(&origin)
            && row.try_get::<Option<f64>>("", "old_tick")? == Some(tick);
        let mut old = BTreeMap::new();
        let prior="SELECT signal_key,summary_json,blocker FROM review_zone WHERE symbol=? AND warning_ts>=?";
        for r in self
            .db
            .query_all(sql(
                prior,
                vec![
                    symbol.clone().into(),
                    if full {
                        "".into()
                    } else {
                        origin.clone().into()
                    },
                ],
            ))
            .await?
        {
            old.insert(
                r.try_get::<String>("", "signal_key")?,
                (
                    r.try_get::<String>("", "summary_json")?,
                    r.try_get::<Option<String>>("", "blocker")?,
                ),
            );
        }
        let mut plans = Plans::new();
        if !full {
            let candidates="SELECT bar_end,payload FROM zone_observations WHERE symbol=? AND (json_extract(payload,'$.verdict.accepted')=1 OR json_extract(payload,'$.rc5') IS NOT NULL)";
            for r in self
                .db
                .query_all(sql(candidates, vec![symbol.clone().into()]))
                .await?
            {
                collect(
                    &mut plans,
                    &symbol,
                    &r.try_get::<String>("", "bar_end")?,
                    tick,
                    &serde_json::from_str(&r.try_get::<String>("", "payload")?)?,
                )?;
            }
        }
        let name = symbol.clone();
        let cutoff = now.format("%Y-%m-%d %H:%M:%S").to_string();
        let bars = if full {
            Some(services.shared_bars_for(&symbol, "15m").await?)
        } else {
            None
        };
        let raw = if full || !plans.is_empty() {
            services.shared_raw_for(&symbol).await?
        } else {
            Default::default()
        };
        let (updates, removed) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut roll = HashSet::new();
            if let Some(bars) = bars {
                let len = bars.partition_point(|b| b.dt.to_bar_ts() <= end);
                ensure!(
                    len > 0 && bars[len - 1].dt.to_bar_ts() == end,
                    "zone endpoint mismatch"
                );
                roll.extend(
                    bars[..len]
                        .iter()
                        .filter(|b| b.rollover)
                        .map(|b| b.dt.to_bar_ts()),
                );
                zone::review_history(
                    MarketSnapshot::closed(&name, tick, &bars[..len]),
                    |ts, e| collect(&mut plans, &name, &ts, tick, &e),
                )?;
            }
            let raw = &raw[..raw.partition_point(|b| b.datetime <= cutoff)];
            let cal = CalendarInput::current();
            let prefix = crate::session::SessionCalendar::contract_prefix(&name);
            let multiplier = crate::precision::DEFAULT_MULTIPLIERS
                .iter()
                .find(|(k, _)| k.to_ascii_uppercase() == prefix)
                .map(|(_, m)| *m);
            for (key, s) in &mut plans {
                if reusable {
                    if let Some((json, _)) = old.get(key) {
                        let saved: ReviewSummary = serde_json::from_str(json)?;
                        if saved.plan.entry == s.plan.entry
                            && saved.plan.stop == s.plan.stop
                            && saved.direction == s.direction
                            && matches!(
                                saved.state.as_str(),
                                "closed" | "expired" | "unfilled" | "ambiguous"
                            )
                            && saved
                                .exit_ts
                                .as_ref()
                                .or(saved.terminal_ts.as_ref())
                                .zip(changed.as_ref())
                                .is_some_and(|(exit, start)| exit < start)
                        {
                            *s = saved;
                            continue;
                        }
                    }
                }
                let start = raw.partition_point(|b| b.datetime < s.warning_ts);
                let signal = ReferenceSignal {
                    symbol: name.clone(),
                    direction: s.direction.clone(),
                    warning_ts: s.warning_ts.clone(),
                    entry: s.plan.entry.unwrap(),
                    stop: s.plan.stop.unwrap(),
                    risk: s.plan.risk.unwrap(),
                    entry_score: 0.,
                };
                *s = replay::simulate(
                    signal,
                    &raw[start..],
                    &roll,
                    &cal,
                    Some(tick),
                    multiplier,
                    "key_zone",
                    &cutoff,
                    &replay::EligibilityPolicy::ObserveAll,
                    &BTreeMap::new(),
                    replay::ReplayOutput {
                        summary: std::mem::take(s),
                        ..Default::default()
                    },
                )
                .summary;
            }
            let mut by = blockers(&plans);
            let mut updates = vec![];
            for (key, s) in plans {
                let value = (serde_json::to_string(&s)?, by.remove(&key));
                if old.remove(&key).as_ref() != Some(&value) {
                    updates.push((key, value.0, value.1))
                }
            }
            let removed: Vec<_> = old.into_keys().collect();
            Ok((
                serde_json::to_string(&updates)?,
                serde_json::to_string(&removed)?,
            ))
        })
        .await??;
        let tx = self.db.begin().await?;
        let result=tx.execute(sql("INSERT INTO review_zone_heads(symbol,generation,raw_revision,rebuild_day,origin,tick,version)
        SELECT symbol,generation,?3,?4,origin,tick,version FROM zone_state WHERE symbol=?1 AND generation=?2 AND caught_up=1
        AND series=(SELECT coalesce(sum(revision),0) FROM market_series_revisions WHERE symbol=?1 AND timeframe IN ('15m','rollovers'))
        AND coalesce((SELECT revision FROM market_series_revisions WHERE symbol=?1 AND timeframe='5m'),0)=?3
        ON CONFLICT(symbol) DO UPDATE SET generation=excluded.generation,raw_revision=excluded.raw_revision,rebuild_day=excluded.rebuild_day,origin=excluded.origin,tick=excluded.tick,version=excluded.version",
        vec![symbol.clone().into(),generation.into(),raw_rev.into(),rebuild_day.into()])).await?;
        ensure!(result.rows_affected() == 1, "stale zone review {symbol}");
        // Q1 clears its log on rollover. Retire unresolved prior positions without a fill.
        let retired = if rollover {
            tx.execute(sql(
                "UPDATE review_zone SET summary_json=json_set(summary_json,
                '$.state','rollover','$.terminal_reason','rollover','$.terminal_ts',?2)
                WHERE symbol=?1 AND warning_ts<?2 AND state IN ('pending','open')",
                vec![symbol.clone().into(), origin.into()],
            ))
            .await?
            .rows_affected()
        } else {
            0
        };
        if retired > 0 || removed != "[]" || updates != "[]" {
            tx.execute(sql(
                "DELETE FROM review_zone WHERE signal_key IN (SELECT value FROM json_each(?))",
                vec![removed.into()],
            ))
            .await?;
            tx.execute(sql("INSERT OR REPLACE INTO review_zone(signal_key,symbol,summary_json,blocker) SELECT json_extract(value,'$[0]'),?,json_extract(value,'$[1]'),json_extract(value,'$[2]') FROM json_each(?)",vec![symbol.into(),updates.into()])).await?;
            tx.execute(sql(
                "UPDATE review_schedule SET zone_revision=zone_revision+1",
                vec![],
            ))
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }
}
