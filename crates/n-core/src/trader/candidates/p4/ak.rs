use super::*;
use crate::trader::shadow_market::{next_session_bar, BAR};

pub(in crate::trader) const AK_STOP: &str = "ak_stop";

#[derive(Serialize, Deserialize)]
pub(in crate::trader::candidates) struct AkDecision {
    bar_ts: String,
    stop: Option<f64>,
}

pub(in crate::trader) fn needs_history(position: &ManagedPosition, state: &Value) -> bool {
    !position.is_closed
        && position.volume > 0
        && position.max_mfe_r < 1.0
        && state["holding"][&position.id]["first_ak"].is_null()
}

pub(in crate::trader) fn stop_reason(position: &ManagedPosition, state: &Value) -> &'static str {
    if state["holding"][&position.id]["first_ak"]["stop"]
        .as_f64()
        .is_some_and(|stop| (stop - position.current_stop_price).abs() <= 1e-8)
    {
        AK_STOP
    } else {
        structural_stop_reason(position)
    }
}

fn structural_stop_reason(position: &ManagedPosition) -> &'static str {
    let sign = if position.direction == "up" {
        1.0
    } else {
        -1.0
    };
    if (position.current_stop_price - position.initial_stop_price) * sign > 1e-8 {
        "no_follow_stop"
    } else {
        "stop"
    }
}

pub(super) fn on_bars(
    symbol: &str,
    bars: &[Kline],
    received_at: i64,
    ctx: &StrategyContext<'_>,
    state: &mut Value,
) -> Result<Vec<TradeIntent>> {
    let Some((_, instrument)) = symbol.split_once('.') else {
        return Ok(vec![]);
    };
    let mut holdings: BTreeMap<String, Clock> = state
        .get("holding")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?
        .unwrap_or_default();
    let mut changed = false;
    let mut intents = vec![];
    for p in ctx
        .positions
        .iter()
        .filter(|p| p.instrument_id.eq_ignore_ascii_case(instrument) && needs_history(p, state))
    {
        let Some(frozen) = ctx
            .conditions
            .iter()
            .find(|c| c.id == p.condition_order_id)
            .and_then(|c| c.frozen.as_ref())
        else {
            continue;
        };
        let Some(tick) = frozen.plan.evidence["candidate"]["tick"]
            .as_f64()
            .filter(|tick| tick.is_finite() && *tick > 0.0)
        else {
            continue;
        };
        let Some(decision) = decision(p, bars, tick, received_at)? else {
            continue;
        };
        if let Some(stop) = decision.stop {
            intents.push(TradeIntent::Protect {
                position_id: p.id.clone(),
                stop_price: stop,
            });
            let long = p.direction == "up";
            let bar_end = parse_time(&decision.bar_ts)?;
            let breached = ctx
                .quotes
                .values()
                .filter(|q| {
                    q.instrument_id.eq_ignore_ascii_case(instrument)
                        && q.timestamp >= bar_end
                        && q.valid_at(received_at)
                })
                .max_by_key(|q| q.timestamp)
                .is_some_and(|q| if long { q.last <= stop } else { q.last >= stop });
            if breached {
                intents.push(TradeIntent::Close {
                    position_id: p.id.clone(),
                    direction: if long {
                        Direction::Long
                    } else {
                        Direction::Short
                    },
                    volume: None,
                    reason: AK_STOP.into(),
                });
            }
        }
        holdings.entry(p.id.clone()).or_default().first_ak = Some(decision);
        changed = true;
    }
    if changed {
        state["holding"] = serde_json::to_value(holdings)?;
    }
    Ok(intents)
}

fn decision(
    p: &ManagedPosition,
    bars: &[Kline],
    tick: f64,
    received_at: i64,
) -> Result<Option<AkDecision>> {
    let Ok(opened) = parse_time(&p.open_ts) else {
        return Ok(None);
    };
    let sign = match p.direction.as_str() {
        "up" => 1.0,
        "down" => -1.0,
        _ => return Ok(None),
    };
    if !p.risk.is_finite() || p.risk <= 0.0 {
        return Ok(None);
    }
    let session = SessionCalendar::get(&p.instrument_id);
    // Ignore the bar that contains a partial holding interval.
    let mut expected = opened + (-opened).rem_euclid(BAR) + BAR;
    for bar in bars {
        let end = parse_time(&bar.datetime)?;
        if end < expected {
            continue;
        }
        if end > received_at || next_session_bar(&session, expected, end) != Some(end) {
            // An earlier bar is missing. Wait for it before deciding what was first.
            break;
        }
        expected = end + BAR;
        let extreme = if sign > 0.0 { bar.high } else { bar.low };
        if (extreme - p.fill_price) * sign >= p.risk - 1e-9 {
            // OHLC cannot resolve an intrabar order. The stop at bar close
            // may only be tightened if the trade had yet to reach 1R.
            return Ok(Some(AkDecision {
                bar_ts: bar.datetime.clone(),
                stop: None,
            }));
        }
        if (bar.close - bar.open) * sign < 0.0 {
            let stop = if sign > 0.0 {
                ((bar.low / tick + 1e-8).floor() - 1.0) * tick
            } else {
                ((bar.high / tick - 1e-8).ceil() + 1.0) * tick
            };
            let current = if p.current_stop_price > 0.0 {
                p.current_stop_price
            } else {
                p.initial_stop_price
            };
            return Ok(Some(AkDecision {
                bar_ts: bar.datetime.clone(),
                stop: (stop.is_finite() && stop > 0.0 && (stop - current) * sign > 1e-9)
                    .then_some(stop),
            }));
        }
    }
    Ok(None)
}

pub(super) struct FixedS1AkExit;

impl ExitPolicy for FixedS1AkExit {
    fn needs_contract_history(&self, position: &ManagedPosition, state: &Value) -> bool {
        needs_history(position, state)
    }
    fn s1_filter(&self) -> S1Filter {
        S1Filter::AboveRisk
    }
    fn manages_initial_stop(&self) -> bool {
        true
    }
    fn crossed_reason(
        &self,
        p: &ManagedPosition,
        _: &ExecutionQuote,
        _: &Value,
        state: &Value,
    ) -> Option<&'static str> {
        Some(stop_reason(p, state))
    }
    fn target_on_fill(&self, _p: &ManagedPosition, plan: &EntryPlan) -> Option<f64> {
        plan.target_price
    }

    fn on_quote(&self, p: &ManagedPosition, q: &ExecutionQuote, _: &Value) -> ExitUpdate {
        let sign = if p.direction == "up" { 1.0 } else { -1.0 };
        let stop = if p.current_stop_price > 0.0 {
            p.current_stop_price
        } else {
            p.initial_stop_price
        };
        let close = if (q.last - stop) * sign <= 0.0 {
            Some((structural_stop_reason(p).into(), None))
        } else if p.target_price > 0.0 && (q.last - p.target_price) * sign >= 0.0 {
            Some(("target_s1".into(), None))
        } else {
            None
        };
        ExitUpdate { stop, close }
    }
}
