//! Independently join execution evidence, including exits that happened between two polls.
use super::*;
use crate::{
    fetch::HybridDataSource,
    session::SessionCalendar,
    trader::{
        candidates::{label, p3, p4, parse_time},
        execution::{ConditionOrder, ConditionState, ManagedPosition, TradeRecord},
        instances::{InstanceManager, DEFAULT_INSTANCE},
        signal_trace::SignalTraceSource,
        strategy::N_STRATEGY,
    },
};
use chrono::DateTime;
use n_protocol::review::{
    ContinuationClose, ContinuationDecision, ContinuationFollow, ContinuationTrade,
};
use serde_json::Value;
use std::time::Duration;

struct Warning {
    id: i64,
    created: String,
    symbol: String,
    dir: String,
    ts: String,
    key: String,
    shape: Continuation,
}

fn matches_event(
    w: &Warning,
    id: Option<i64>,
    origin: &str,
    sym: &str,
    dir: &str,
    ts: &str,
) -> bool {
    sym == w.symbol
        && dir == w.dir
        && ts == w.ts
        && id.is_none_or(|i| i == w.id)
        && (id == Some(w.id) || origin == w.key || origin.parse::<i64>() == Ok(w.id))
}

// Independent numeric checks against recorded inputs. Never run or mutate a strategy.
fn failures(v: &Value, params: &Value, reason: &str) -> Vec<String> {
    let s = &v["snapshot"];
    let mut out = vec![];
    let mut add = |failed: bool, code: &str| {
        if failed {
            out.push(code.to_owned())
        }
    };
    let num = |key: &str| {
        v[key]
            .as_f64()
            .or_else(|| s[key].as_f64())
            .unwrap_or(f64::NAN)
    };
    if let Some(min) = v["min_v3_clean"].as_f64() {
        add(v["v3_clean"].as_f64().is_none(), "v3_clean_unavailable");
        add(num("v3_clean") < min, "v3_score_below_min");
    }
    add(num("score") < num("min_score"), "score_below_min");
    add(
        v["require_grade_ab"] == true
            && !matches!(v["grade"].as_str(), Some("A" | "B" | "A级" | "B级")),
        "grade_not_allowed",
    );
    let atr_min = num("min_s1_atr_pct");
    if atr_min > 0. && num("s1_atr20") <= 0. {
        add(true, "s1_atr20_unavailable")
    } else {
        add(num("s1_atr_pct") + 1e-12 < atr_min, "s1_atr_pct_below_min")
    }
    add(
        num("risk") / num("tick") + 1e-6 < 10.,
        "risk_ticks_below_min",
    );
    let risk = num("risk") * num("multiplier");
    let friction = num("friction_yuan");
    add(friction > 0.2 * risk + 1e-7, "friction_above20");
    let ctx = &v["warning"]["warning_context"];
    if !s.is_null()
        && (num("atr14") <= 0. || ctx["complete"] != true || ctx["as_of"] != s["warning_ts"])
    {
        add(true, "atr_unavailable");
    } else {
        add(
            num("risk_atr") < num("min_risk_atr") || num("risk_atr") > num("max_risk_atr"),
            "atr_out_of_range",
        );
    }
    add(
        num("planned_net_rr") + 1e-9 < num("min_net_rr"),
        "filtered_net_rr_plan",
    );
    if let Some(budget) = v["risk_budget_yuan"]
        .as_f64()
        .or_else(|| params["risk_budget_yuan"].as_f64())
    {
        add(
            ((risk + friction) * 100.).ceil() > (budget * 100.).floor(),
            "risk_budget_exceeded",
        );
    }
    let max = v["max_target_atr"]
        .as_f64()
        .or_else(|| params["max_target_atr"].as_f64())
        .unwrap_or(3.5);
    add(
        (num("entry") - num("target")).abs() / num("atr14") > max + 1e-9,
        "target_atr_above_max",
    );
    if !reason.is_empty() && reason != "accepted_warning" && !out.iter().any(|s| s == reason) {
        out.push(reason.into())
    }
    out
}

fn decision(
    w: &Warning,
    src: &SignalTraceSource,
    cond: Option<&ConditionOrder>,
    filled: bool,
) -> ContinuationDecision {
    let def = cond
        .and_then(|c| c.frozen.as_ref())
        .map_or(&src.definition, |f| &f.definition);
    let find = |state: &Value| state.get("decisions").and_then(|m| m.get(&w.key)).is_some();
    let mut states: Vec<_> = src
        .strategy_states
        .iter()
        .filter(|(_, state)| find(state))
        .collect();
    states.sort_by_key(|(r, _)| (*r != &def.revision, *r));
    let raw = states.into_iter().find(|(_, state)| {
        let v = &state["decisions"][&w.key]["values"];
        v["warning"]["id"]
            .as_i64()
            .or_else(|| v["id"].as_i64())
            .is_none_or(|id| id == w.id)
    });
    let revision = raw.map_or(&def.revision, |(rev, _)| rev);
    let dec = raw.map_or(&Value::Null, |(_, state)| &state["decisions"][&w.key]);
    let reason = dec["reason"].as_str().unwrap_or("");
    let v = &dec["values"];
    let fill_reason = cond
        .and_then(|c| src.entry_decisions.get(&c.id))
        .and_then(|d| d["reason"].as_str())
        .map(str::to_owned);
    let status = if filled {
        "filled"
    } else if cond.is_some_and(|c| c.state == ConditionState::Rejected) {
        "rejected"
    } else if cond.is_some_and(|c| c.state.is_terminal()) {
        "unfilled"
    } else if cond.is_some() {
        "conditional"
    } else if reason == "accepted_warning" {
        "accepted"
    } else if !reason.is_empty() {
        "rejected"
    } else if def.strategy_id != p4::ID && w.shape.entry_score < 2.5 {
        "not_routed"
    } else if src.paused {
        "paused"
    } else {
        "unrecorded"
    };
    let params = if revision == &def.revision {
        &def.parameters
    } else {
        &Value::Null
    };
    ContinuationDecision {
        strategy: def.strategy_id.clone(),
        version: if revision == &def.revision {
            def.code_version.clone()
        } else {
            String::new()
        },
        revision: revision.clone(),
        status: status.into(),
        reason: if reason.is_empty() {
            cond.map(|c| c.note.clone()).unwrap_or_default()
        } else {
            reason.into()
        },
        net_rr: v["planned_net_rr"].as_f64(),
        failures: failures(v, params, reason),
        fill_reason,
    }
}

fn aggregate(
    w: &Warning,
    pos: Option<&ManagedPosition>,
    legs: &[&TradeRecord],
    mult: f64,
    fee: Option<i64>,
    profile: &candidates::FeeProfile,
) -> Option<ContinuationTrade> {
    let (contract, open_ts, fill, stop) = if let Some(t) = legs.first() {
        (
            &t.instrument_id,
            &t.open_ts,
            t.fill_price,
            t.initial_stop_price,
        )
    } else {
        let p = pos?;
        (
            &p.instrument_id,
            &p.open_ts,
            p.fill_price,
            p.initial_stop_price,
        )
    };
    let d = sign(&w.dir);
    let mut t = ContinuationTrade {
        contract: contract.clone(),
        open_ts: open_ts.clone(),
        fill,
        stop,
        at_s1: d * (fill - w.shape.s1) >= 0.,
        peak: fill,
        included: true,
        fee_source: "pending".into(),
        ..Default::default()
    };
    let mut risk = 0.;
    let mut update =
        |vol: i32, entry: f64, r: f64, mfe: f64, mae: f64, exit: f64, included: bool| {
            t.volume += vol;
            t.included &= included && vol > 0 && r > 0.;
            risk += vol as f64 * r * mult;
            let best = (mfe * r).max(d * (exit - entry)).max(0.);
            t.mfe_r = t.mfe_r.max(best / r);
            t.mae_r = t.mae_r.max(mae.abs()).max(d * (entry - exit) / r);
            t.peak = d * (d * t.peak).max(d * entry + best);
        };
    for leg in legs {
        update(
            leg.volume,
            leg.fill_price,
            leg.risk,
            leg.max_mfe_r,
            leg.max_mae_r,
            leg.exit_price,
            leg.is_strategy_evaluation_included()
                && !(leg.realized_pnl_amount == 0. && leg.exit_price != leg.fill_price),
        );
        t.exits.push(format!(
            "{} {} ×{} {}",
            leg.exit_ts, leg.exit_price, leg.volume, leg.exit_reason
        ));
    }
    if let Some(p) = pos {
        update(
            p.volume,
            p.fill_price,
            p.risk,
            p.max_mfe_r,
            p.max_mae_r,
            p.fill_price,
            p.is_strategy_evaluation_included(),
        );
    } else {
        t.exit_ts = Some(legs.last()?.exit_ts.clone());
        let gross = legs.iter().map(|l| l.realized_pnl_amount).sum::<f64>();
        t.gross = Some(gross);
        if let Some(cents) = fee {
            t.fee_source = "confirmed".into();
            t.fees = Some(cents as f64 / 100.);
        } else if mult > 0. {
            if let Some(f) = profile
                .products
                .get(&contract.to_ascii_uppercase())
                .or_else(|| {
                    profile
                        .products
                        .get(&SessionCalendar::contract_prefix(&w.symbol))
                })
            {
                t.fees = Some(
                    legs.iter()
                        .map(|l| f.bound(l.fill_price, l.exit_price, mult) * l.volume as f64)
                        .sum(),
                );
                t.fee_source = format!("estimate:{}", profile.id);
            }
        }
        t.net = t.fees.map(|f| gross - f);
        t.net_r = t.net.and_then(|net| ratio(net, risk));
    }
    t.peak_extension = w
        .shape
        .atr14
        .and_then(|a| ratio(d * (t.peak - w.shape.s1), a));
    t.risk_cash = (risk > 0.).then_some(risk);
    Some(t)
}

fn schedule(symbol: &str, start: i64) -> Vec<i64> {
    let session = SessionCalendar::get(symbol);
    (1..=96 * 32)
        .map(|i| start - start.rem_euclid(900) + 900 * i)
        .filter(|ts| {
            let before = DateTime::from_timestamp(*ts - 1, 0).unwrap().naive_utc()
                + chrono::Duration::hours(8);
            session.is_in_trading_time_naive(&before)
        })
        .take(8)
        .collect()
}

fn update_window(
    w: &Warning,
    f: &mut ContinuationFollow,
    expected: &[i64],
    now: i64,
    raw: &[Kline],
) {
    let Some(t) = &f.trade else { return };
    let Some(atr) = w.shape.atr14 else {
        f.window = "missing".into();
        f.missing = Some("预警 ATR14 缺失".into());
        return;
    };
    // Accept only complete contract triples. Never substitute a later candle for a gap.
    let settled = now - 30;
    let bars = candidates::completed_bars(raw, settled).unwrap_or_default();
    for &end in expected {
        if end > settled {
            break;
        }
        let ts = label(end);
        if f.closes.iter().any(|v| v.ts == ts) {
            continue;
        }
        if let Some(b) = bars.iter().find(|b| b.datetime == ts && b.close > 0.) {
            f.closes.push(ContinuationClose {
                ts,
                close: b.close,
                extension: sign(&w.dir) * (b.close - w.shape.s1) / atr,
            });
        }
    }
    f.closes.sort_by(|a, b| a.ts.cmp(&b.ts));
    f.max_extension = f.closes.iter().map(|v| v.extension).reduce(f64::max);
    f.first_hit = expected
        .iter()
        .position(|end| {
            f.closes
                .iter()
                .any(|v| v.ts == label(*end) && v.extension >= 1.)
        })
        .map(|i| i + 1);
    f.hit_timing = f.first_hit.map(|i| {
        match t.exit_ts.as_deref().and_then(|ts| parse_time(ts).ok()) {
            Some(exit) if expected[i - 1] > exit => "after_exit",
            Some(exit) if expected[i - 1] == exit => "unknown",
            None if t.exit_ts.is_some() => "unknown",
            _ => "holding",
        }
        .into()
    });
    if f.closes.len() == 8 {
        f.window = "complete".into();
        f.missing = None;
        f.eighth = Some(f.closes[7].extension);
    } else if let Some(end) = expected
        .iter()
        .find(|&&ts| ts + 180 <= now && !f.closes.iter().any(|v| v.ts == label(ts)))
    {
        f.window = "missing".into();
        f.missing = Some(format!("缺少合约收盘 {}", label(*end)));
    } else {
        f.window = "waiting".into();
        f.missing = None;
    }
}

fn market_symbol(contract: &str, exchange: Option<&str>) -> Option<String> {
    if !crate::trader::model::is_actual_futures_contract(contract) {
        return None;
    }
    let exchange = exchange?;
    let code = if matches!(exchange, "CZCE" | "CFFEX") {
        contract.to_ascii_uppercase()
    } else {
        contract.to_ascii_lowercase()
    };
    Some(format!("{exchange}.{code}"))
}

#[cfg(test)]
mod tests;

type Sources = Vec<(
    std::sync::Arc<crate::trader::instances::InstanceRuntime>,
    SignalTraceSource,
)>;

async fn link_instances(
    w: &Warning,
    f: &mut ContinuationFollow,
    sources: &Sources,
    profile: &candidates::FeeProfile,
) -> Result<()> {
    for (rt, src) in sources {
        let id = &rt.definition.id;
        if parse_time(&w.ts)? < rt.definition.created_at && id != DEFAULT_INSTANCE {
            continue;
        }
        let strategy = src.definition.strategy_id.as_str();
        let cond = src.conditions.values().find(|c| {
            c.origin.strategy_id == strategy
                && matches_event(
                    w,
                    c.event_id,
                    &c.origin.signal_id,
                    &c.symbol,
                    &c.direction,
                    &c.warning_bar_ts,
                )
        });
        let pos = src.positions.values().find(|p| {
            !p.is_closed
                && p.origin.strategy_id == strategy
                && matches_event(
                    w,
                    p.event_id,
                    &p.origin.signal_id,
                    &p.symbol,
                    &p.direction,
                    p.warning_bar_ts.as_deref().unwrap_or(""),
                )
        });
        let mut legs: Vec<_> = src
            .history
            .iter()
            .filter(|l| {
                l.origin.strategy_id == strategy
                    && matches_event(
                        w,
                        l.event_id,
                        &l.origin.signal_id,
                        &l.symbol,
                        &l.direction,
                        l.warning_bar_ts.as_deref().unwrap_or(""),
                    )
            })
            .collect();
        legs.sort_by_key(|l| (&l.exit_ts, &l.id));
        let mut d = decision(w, src, cond, pos.is_some() || !legs.is_empty());
        if let Some(old) = f.decisions.get(id) {
            if matches!(d.status.as_str(), "paused" | "unrecorded")
                || old.status == "filled" && d.status != "filled"
            {
                continue;
            }
            if d.net_rr.is_none() && old.net_rr.is_some() {
                d.failures = old.failures.clone();
                d.net_rr = old.net_rr;
                d.reason = old.reason.clone();
                d.version = old.version.clone();
                d.revision = old.revision.clone();
            }
        }
        f.decisions.insert(id.clone(), d);
        if id != DEFAULT_INSTANCE || strategy != N_STRATEGY {
            continue;
        }
        let Some((instrument, condition)) = legs
            .first()
            .map(|t| (&t.instrument_id, &t.condition_order_id))
            .or_else(|| pos.map(|p| (&p.instrument_id, &p.condition_order_id)))
        else {
            continue;
        };
        if legs
            .iter()
            .any(|l| l.instrument_id != *instrument || l.condition_order_id != *condition)
            || pos.is_some_and(|p| {
                p.instrument_id != *instrument || p.condition_order_id != *condition
            })
            || f.trade.as_ref().is_some_and(|t| t.contract != *instrument)
        {
            f.window = "missing".into();
            f.missing = Some("同一事件对应多个合约或条件单".into());
            if let Some(t) = f.trade.as_mut() {
                t.included = false;
            }
            anyhow::bail!("同一事件对应多个合约或条件单");
        }
        let ids: Vec<_> = legs.iter().map(|t| t.id.as_str()).collect();
        let (market, fees) = rt
            .engine
            .continuation_metadata(instrument, condition, &ids)
            .await;
        let mult = cond
            .and_then(|c| c.frozen.as_ref())
            .and_then(|p| p.plan.evidence["multiplier"].as_f64())
            .filter(|v| *v > 0.)
            .unwrap_or_else(|| rt.broker.multiplier(instrument));
        if let Some(mut t) = aggregate(w, pos, &legs, mult, fees, profile) {
            t.market_symbol = market_symbol(instrument, market.as_deref());
            if let Some(prev) = &f.trade {
                // A settled exit may disappear from the live quote stream after restart.
                if prev.market_symbol.is_some() {
                    t.market_symbol = prev.market_symbol.clone();
                }
                if prev.fees.is_some()
                    && t.fee_source != "confirmed"
                    && t.exits == prev.exits
                    && t.exit_ts == prev.exit_ts
                    && t.gross == prev.gross
                {
                    t.fees = prev.fees;
                    t.net = prev.net;
                    t.net_r = prev.net_r;
                    t.fee_source = prev.fee_source.clone();
                }
                if prev.open_ts != t.open_ts {
                    f.closes.clear();
                    f.eighth = None;
                }
            }
            f.trade = Some(t);
        }
    }
    Ok(())
}

async fn advance(
    db: &DatabaseConnection,
    w: &Warning,
    f: &mut ContinuationFollow,
    data: &HybridDataSource,
    now: i64,
    cache: &mut HashMap<String, Vec<Kline>>,
) -> Result<i64> {
    let age = now - parse_time(&w.ts)?;
    let Some(t) = &f.trade else {
        f.window = "no_fill".into();
        return Ok(if age < 1800 {
            now + 30
        } else if age < 86400 {
            now + 300
        } else if age < 7 * 86400 {
            now + 3600
        } else {
            i64::MAX
        });
    };
    let start = parse_time(&t.open_ts)?;
    let done = t.exit_ts.is_some();
    let confirmed = t.fee_source == "confirmed";
    let schedule = schedule(&w.symbol, start);
    let market = t.market_symbol.clone();
    if schedule.len() != 8 || market.is_none() && f.closes.len() < 8 {
        f.window = "missing".into();
        f.missing = Some("真实合约或交易时段无法确认".into());
    } else {
        let due = schedule
            .iter()
            .any(|end| *end + 30 <= now && !f.closes.iter().any(|c| c.ts == label(*end)));
        let mut raw = &[][..];
        if due && w.shape.atr14.is_some() {
            if let Some(sym) = market {
                if !cache.contains_key(&sym) {
                    let bars = tokio::time::timeout(
                        Duration::from_secs(5),
                        crate::storage::actual::contract_tail(db, data, &sym),
                    )
                    .await;
                    let rows = match bars {
                        Ok(Ok(b)) => b,
                        _ => {
                            tracing::warn!(%sym,"浅回撤真实合约行情暂不可用");
                            vec![]
                        }
                    };
                    cache.insert(sym.clone(), rows);
                }
                raw = &cache[&sym];
            }
        }
        update_window(w, f, &schedule, now, raw);
    }
    Ok(if !done || f.window == "waiting" {
        now + 30
    } else if f.window == "missing" && now - start < 7 * 86400 {
        now + 300
    } else if age < 1800 {
        now + 60
    } else if !confirmed && age < 30 * 86400 {
        now + 3600
    } else {
        i64::MAX
    })
}

/// One low-priority worker per server. No quote subscriptions, engine callbacks or order intents.
pub async fn refresh(
    db: &DatabaseConnection,
    manager: &InstanceManager,
    data: &HybridDataSource,
    profile: &candidates::FeeProfile,
) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let rows=db.query_all(sql("SELECT event_id,created_at,symbol,direction,warning_ts,signal_key,shape_json,follow_json
    FROM continuation_warnings WHERE version=? AND next_check<=? ORDER BY next_check,event_id LIMIT 96",
    vec![VERSION.into(),now.into()])).await?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut sources = vec![];
    for rt in manager.all().await {
        let src = rt.engine.signal_trace_source().await;
        if matches!(src.definition.strategy_id.as_str(), p3::ID | p4::ID)
            || (src.definition.strategy_id == N_STRATEGY && rt.definition.id == DEFAULT_INSTANCE)
        {
            sources.push((rt, src));
        }
    }
    if !sources
        .iter()
        .any(|(rt, _)| rt.definition.id == DEFAULT_INSTANCE)
    {
        return Ok(());
    }
    let mut pending = Vec::new();
    for r in rows {
        let w = Warning {
            id: r.try_get("", "event_id")?,
            created: r.try_get("", "created_at")?,
            symbol: r.try_get("", "symbol")?,
            dir: r.try_get("", "direction")?,
            ts: r.try_get("", "warning_ts")?,
            key: r.try_get("", "signal_key")?,
            shape: serde_json::from_str(&r.try_get::<String>("", "shape_json")?)?,
        };
        let prior = r.try_get::<Option<String>>("", "follow_json")?;
        let mut f = prior
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let linked = link_instances(&w, &mut f, &sources, profile).await;
        pending.push((w, f, prior, linked));
    }
    // Release the engines' copy-on-write snapshots before any market or database I/O.
    drop(sources);
    let mut cache = HashMap::new();
    for (w, mut f, prior, linked) in pending {
        let outcome = match linked {
            Ok(()) => advance(db, &w, &mut f, data, now, &mut cache).await,
            Err(error) => Err(error),
        };
        let next = match outcome {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!(event=w.id,%error,"浅回撤跟踪数据异常");
                f.window = "missing".into();
                f.missing = Some(error.to_string());
                now + 3600
            }
        };
        db.execute(sql("UPDATE continuation_warnings SET follow_json=?,next_check=? WHERE event_id=? AND created_at=? AND version=? AND follow_json IS ?",
        vec![serde_json::to_string(&f)?.into(),next.into(),w.id.into(),w.created.into(),VERSION.into(),prior.into()])).await?;
    }
    Ok(())
}
