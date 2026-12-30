//! Forward-only N continuation study. No trading code reads these tables.
use super::{entities::pattern_events, repo};
use crate::{
    analyze::model::{Bar, DT},
    fetch::kline::Kline,
    review::store::sql,
    trader::candidates,
};
use anyhow::Result;
use n_protocol::review::Continuation;
use sea_orm::{ConnectionTrait, DatabaseConnection};
use std::collections::HashMap;

mod follow;
pub use follow::refresh;

const VERSION: &str = "continuation_v1";
type Event = pattern_events::Model;

pub(super) async fn ensure(db: &DatabaseConnection) -> Result<()> {
    // Keep the original geometry separate from the mutable follow-up. No FK cascade on rebuild.
    db.execute_unprepared("
    CREATE TABLE IF NOT EXISTS continuation_warnings(
      event_id INTEGER NOT NULL, created_at TEXT NOT NULL, version TEXT NOT NULL,
      symbol TEXT NOT NULL, direction TEXT NOT NULL, warning_ts TEXT NOT NULL,
      signal_key TEXT NOT NULL, shape_json TEXT NOT NULL, follow_json TEXT,
      next_check INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY(event_id,created_at,version));
    CREATE INDEX IF NOT EXISTS continuation_due ON continuation_warnings(version,next_check);
    CREATE VIEW IF NOT EXISTS continuation_live_v1 AS
      SELECT w.event_id,w.symbol,w.direction,w.warning_ts,
        CASE WHEN w.follow_json IS NULL THEN w.shape_json
        ELSE json_set(w.shape_json,'$.follow',json(w.follow_json)) END AS observation
      FROM continuation_warnings w JOIN pattern_events p ON p.id=w.event_id
        AND p.created_at=w.created_at AND p.symbol=w.symbol AND p.direction=w.direction
        AND p.warning_ts=w.warning_ts WHERE w.version='continuation_v1';
    CREATE TRIGGER IF NOT EXISTS continuation_new_revision AFTER INSERT ON continuation_warnings
      BEGIN UPDATE review_state SET revision=revision+1 WHERE id=1; END;
    CREATE TRIGGER IF NOT EXISTS continuation_progress_revision AFTER UPDATE OF follow_json ON continuation_warnings
      WHEN NEW.follow_json IS NOT OLD.follow_json
      BEGIN UPDATE review_state SET revision=revision+1 WHERE id=1; END;
    ").await?;
    Ok(())
}

fn sign(direction: &str) -> f64 {
    if direction == "up" {
        1.
    } else {
        -1.
    }
}
fn ratio(a: f64, b: f64) -> Option<f64> {
    (a.is_finite() && b.is_finite() && b > 0.)
        .then(|| a / b)
        .filter(|v| v.is_finite())
}

fn shape(e: &Event, bars: &[Bar], atr: Option<f64>, now: i64) -> Continuation {
    let atr = atr.filter(|v| v.is_finite() && *v > 0.);
    let a_atr = atr.and_then(|a| ratio(e.a_move, a));
    let speed = a_atr.and_then(|a| ratio(a, e.a_bars as f64));
    let retracement = ratio(e.b_move, e.a_move);
    let space = atr.and_then(|a| ratio(sign(&e.direction) * (e.s1_price - e.entry), a));
    let mut out = Continuation {
        version: VERSION.into(),
        observed_at: candidates::label(now),
        group: "unavailable".into(),
        entry_score: e.entry_score,
        atr14: atr,
        a_atr,
        speed,
        retracement,
        b_bars: e.b_bars,
        a_bars: e.a_bars,
        b_atr: atr.and_then(|a| ratio(e.b_move, a)),
        space,
        s1: e.s1_price,
        entry: e.entry,
        stop: e.stop,
        ..Default::default()
    };
    // Include the S0 bar in A; B starts after S1. Optional measurements never affect membership.
    let index = |ts: &str| {
        bars.binary_search_by_key(&DT::from_bar_ts(ts)?, |b| b.dt)
            .ok()
    };
    if let (Some(i), Some(j), Some(k)) = (index(&e.s0_ts), index(&e.s1_ts), index(&e.s2_ts)) {
        if i < j && j < k && !bars[i + 1..=k].iter().any(|b| b.rollover) {
            let a = &bars[i..=j];
            let b = &bars[j + 1..=k];
            out.efficiency = ratio(
                (bars[j].close - bars[i].close).abs(),
                a.windows(2).map(|w| (w[1].close - w[0].close).abs()).sum(),
            );
            let mean =
                |xs: &[Bar], f: fn(&Bar) -> f64| xs.iter().map(f).sum::<f64>() / xs.len() as f64;
            out.volume_ratio = ratio(mean(b, |v| v.volume), mean(a, |v| v.volume));
            out.volatility_ratio = ratio(mean(b, |v| v.high - v.low), mean(a, |v| v.high - v.low));
        }
    }
    if atr.is_none() {
        out.reason = Some("预警时点 ATR14 不完整".into());
    } else if e.a_bars <= 0
        || e.b_bars <= 0
        || e.a_move <= 0.
        || e.b_move < 0.
        || !matches!(e.direction.as_str(), "up" | "down")
        || !space.is_some_and(|x| x > 0.)
        || !(e.s0_ts < e.s1_ts && e.s1_ts < e.s2_ts && e.s2_ts <= e.warning_ts)
        || out.b_atr.is_none()
        || speed.is_none()
        || retracement.is_none()
    {
        out.reason = Some("结构或计划空间无效".into());
    } else {
        out.group = if space > Some(1.) {
            "regular"
        } else if a_atr >= Some(3.)
            && speed >= Some(0.4)
            && retracement <= Some(1. / 3.)
            && e.b_bars <= 6
        {
            "candidate"
        } else {
            "control"
        }
        .into();
    }
    out
}

pub(crate) async fn save(db: &DatabaseConnection, e: &Event, shape: &Continuation) -> Result<()> {
    let key = [
        &e.symbol,
        &e.direction,
        &e.s0_ts,
        &e.s1_ts,
        &e.s2_ts,
        &e.warning_ts,
    ]
    .map(String::as_str)
    .join("|");
    db.execute(sql("INSERT INTO continuation_warnings(event_id,created_at,version,symbol,direction,warning_ts,signal_key,shape_json)
        VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",vec![
        e.id.into(),e.created_at.clone().into(),VERSION.into(),e.symbol.clone().into(),e.direction.clone().into(),
        e.warning_ts.clone().into(),key.into(),serde_json::to_string(shape)?.into()])).await?;
    Ok(())
}

pub(crate) async fn observe_live(db: &DatabaseConnection, e: &Event, bars: &[Bar]) {
    observe_at(db, e, bars, chrono::Utc::now().timestamp()).await
}

async fn observe_at(db: &DatabaseConnection, e: &Event, bars: &[Bar], now: i64) {
    if !candidates::parse_time(&e.warning_ts).is_ok_and(|ts| (0..=120).contains(&(now - ts))) {
        return;
    }
    let record = async {
        if repo::get_setting(db, "signal_origin").await?.as_deref() == Some("historical_rebuild") {
            return Ok(());
        }
        let raw: Vec<_> = super::actual::strategy_tail(db, &e.symbol, 72)
            .await?
            .into_iter()
            .map(|v| Kline {
                datetime: v.ts,
                open: v.open,
                high: v.high,
                low: v.low,
                close: v.close,
                volume: v.volume,
                hold: v.hold,
            })
            .collect();
        let atr = candidates::warning_context(&raw, &e.warning_ts)
            .ok()
            .flatten()
            .filter(|ctx| ctx.complete && ctx.as_of == e.warning_ts)
            .and_then(|ctx| ctx.atr14);
        save(db, e, &shape(e, bars, atr, now)).await
    };
    match tokio::time::timeout(std::time::Duration::from_millis(500), record).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(event_id=e.id,%error,"浅回撤预警快照写入失败"),
        Err(_) => tracing::warn!(event_id = e.id, "浅回撤预警快照写入超时"),
    }
}

pub async fn display(db: &DatabaseConnection, events: &[Event]) -> HashMap<i64, Continuation> {
    let mut result = HashMap::new();
    let ids: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.state.as_str(), "pending" | "triggered"))
        .map(|e| e.id)
        .collect();
    for chunk in ids.chunks(400) {
        let stmt = sql(
            &format!(
                "SELECT event_id,observation FROM continuation_live_v1 WHERE event_id IN ({})",
                vec!["?"; chunk.len()].join(",")
            ),
            chunk.iter().map(|id| (*id).into()).collect(),
        );
        match db.query_all(stmt).await {
            Ok(rows) => {
                for row in rows {
                    if let (Ok(id), Ok(s)) = (
                        row.try_get::<i64>("", "event_id"),
                        row.try_get::<String>("", "observation"),
                    ) {
                        if let Ok(snapshot) = serde_json::from_str(&s) {
                            result.insert(id, snapshot);
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error,"读取浅回撤快照失败"),
        }
    }
    result
}
