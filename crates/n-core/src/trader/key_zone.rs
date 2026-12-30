//! T1.8.1 one-lot execution. The scanner owns signal eligibility.
//! Orders, sizing, quote protection and lifecycle belong to the shared executor.
use super::strategy::*;
use crate::analyze::zone::Candidate;
use anyhow::{ensure, Result};
use chrono::{Datelike, Timelike};
use serde_json::{json, Value};

pub const ID: &str = "key_zone";
pub const VERSION: &str = "T1.8.1";

pub fn definition() -> StrategyDefinition {
    StrategyDefinition {
        strategy_id: ID.into(),
        code_version: VERSION.into(),
        revision: "1".into(),
        exit_policy: "zone_structure_v1".into(),
        sizing_policy: "fixed_v1".into(),
        parameters: Value::Null,
    }
}
pub(super) fn validate(d: &StrategyDefinition) -> Result<()> {
    ensure!(
        d.strategy_id == ID || d.exit_policy != "zone_structure_v1",
        "关键区域结构保护仅用于关键区域策略"
    );
    if d.strategy_id == ID {
        ensure!(
            d.code_version == VERSION
                && d.sizing_policy == "fixed_v1"
                && d.exit_policy == "zone_structure_v1"
                && d.parameters.is_null(),
            "关键区域 T1.8.1 须使用固定一手和结构保护退出"
        );
    }
    Ok(())
}
pub(super) fn register(r: &mut StrategyRegistry) {
    r.register_exit("zone_structure_v1", std::sync::Arc::new(Zone));
    r.register_strategy(ID, VERSION, |_| Ok(Box::new(Zone)));
}
pub(super) fn preset() -> Value {
    json!({"id":ID,"label":"关键区域 · T1.8.1 结构保护","definition":definition()})
}

pub fn contract_matches(symbol: &str, contract: &str) -> bool {
    super::model::is_actual_futures_contract(contract)
        && symbol
            .trim_end_matches('0')
            .eq_ignore_ascii_case(contract.trim_end_matches(|c: char| c.is_ascii_digit()))
}

struct Zone;
impl Strategy for Zone {
    fn handles_event(&self, e: &StrategyEvent) -> bool {
        matches!(e,StrategyEvent::Signal{source,..} if source==ID)
            || matches!(e,StrategyEvent::Timer{timestamp} if cutoff(*timestamp).is_some())
    }
    fn timer_uses_live_context(&self) -> bool {
        true
    }
    fn check_entry(
        &self,
        p: &EntryPlan,
        q: &super::model::ExecutionQuote,
        _: f64,
        now: i64,
    ) -> EntryDecision {
        if cutoff(now).is_some() || p.evidence["tick_size"].as_f64() != Some(q.tick) {
            return EntryDecision::Reject("zone_session_or_tick".into());
        }
        EntryDecision::Allow
    }
    fn entry_constraints(&self) -> EntryConstraints {
        EntryConstraints {
            one_per_symbol: true,
            next_quote: true,
            ..Default::default()
        }
    }
    fn on_event(
        &self,
        e: &StrategyEvent,
        c: &StrategyContext<'_>,
        _: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        if let StrategyEvent::Timer { timestamp } = e {
            let Some(reason) = cutoff(*timestamp) else {
                return Ok(vec![]);
            };
            let mut actions = vec![];
            for p in c.positions.iter().filter(|p| !p.is_closed && p.volume > 0) {
                actions.push(TradeIntent::Close {
                    position_id: p.id.clone(),
                    direction: if p.direction == "up" {
                        Direction::Long
                    } else {
                        Direction::Short
                    },
                    volume: None,
                    reason: reason.into(),
                });
            }
            for o in c.conditions.iter().filter(|o| {
                matches!(
                    o.state,
                    super::execution::ConditionState::Pending
                        | super::execution::ConditionState::WaitingConfirm
                        | super::execution::ConditionState::Triggered
                        | super::execution::ConditionState::Working
                        | super::execution::ConditionState::Unknown
                )
            }) {
                actions.push(TradeIntent::CancelEntry {
                    condition_id: o.id.clone(),
                    reason: reason.into(),
                });
            }
            return Ok(actions);
        }
        let StrategyEvent::Signal { source, payload: p } = e else {
            return Ok(vec![]);
        };
        if !c.allow_entries || source != ID {
            return Ok(vec![]);
        }
        let signal: Candidate = serde_json::from_value(p["candidate"].clone())?;
        let contract = p["instrument_id"].as_str().unwrap_or_default();
        let age = p["age"].as_u64().unwrap_or(u64::MAX);
        let risk = (signal.entry - signal.stop) * if signal.short { -1. } else { 1. };
        if age >= 2
            || !matches!(signal.kind.as_str(), "D" | "R" | "RC5" | "RE1")
            || signal.key != format!("{}/{}/{}", signal.symbol, signal.warning_ts, signal.kind)
            || !contract_matches(&signal.symbol, contract)
            || !risk.is_finite()
            || risk <= 0.
            || signal.stop <= 0.
            || signal.entry <= 0.
            || !signal.tick.is_finite()
            || signal.tick <= 0.
            || [signal.entry, signal.stop].iter().any(|v| {
                let q = v / signal.tick;
                (q - q.round()).abs() > 1e-5
            })
        {
            return Ok(vec![]);
        }
        let created = super::candidates::parse_time(&signal.warning_ts)?;
        let plan = EntryPlan {
            signal_id: signal.key,
            symbol: signal.symbol,
            instrument_id: contract.into(),
            direction: if signal.short {
                Direction::Short
            } else {
                Direction::Long
            },
            reference_price: signal.entry,
            trigger: EntryTrigger::Breakout {
                price: signal.entry,
            },
            stop_price: Some(signal.stop),
            target_price: signal
                .band
                .map(|b| b[usize::from(signal.short)] as f64 * signal.tick),
            risk_per_unit: risk,
            requested_volume: 1,
            created_at: created,
            expires_at: None,
            reason: format!("关键区域 {} · 等待实际合约触价", signal.kind),
            evidence: json!({"warning_ts":signal.warning_ts,"kind":signal.kind,"tick_size":signal.tick,
                "age":age,"zone":signal.zone,"visit":signal.visit,"band":signal.band,"parent":p["parent"],"analysis_version":crate::analyze::zone::VERSION}),
        };
        Ok(vec![TradeIntent::Open(plan)])
    }
}

/// Candidate after the server has checked history and resolved the main contract.
pub struct Routed {
    pub signal: Candidate,
    pub contract: String,
    pub age: usize,
    pub quote_at: i64,
}

impl ExitPolicy for Zone {
    fn on_quote(
        &self,
        p: &super::ManagedPosition,
        _: &super::model::ExecutionQuote,
        _: &Value,
    ) -> ExitUpdate {
        // The executor checks crossed protection before calling the policy.
        ExitUpdate {
            stop: p.current_stop_price,
            close: None,
        }
    }
}

/// The research close is 15:00. A live order must reach the broker before the auction ends.
pub fn cutoff(now: i64) -> Option<&'static str> {
    let t = chrono::DateTime::from_timestamp(now, 0)?
        .with_timezone(&chrono::FixedOffset::east_opt(28800)?);
    let day = t.date_naive();
    if t.weekday() == chrono::Weekday::Sat || t.weekday() == chrono::Weekday::Sun {
        return Some("pre_weekend");
    }
    if t.hour() * 60 + t.minute() < 14 * 60 + 58 {
        return None;
    }
    if t.weekday() == chrono::Weekday::Fri {
        return Some("pre_weekend");
    }
    (!crate::session::SessionCalendar::is_trading_day(&day.succ_opt()?)).then_some("pre_holiday")
}

pub(super) fn retry_parent<'a>(
    row: &Routed,
    history: &'a [super::execution::TradeRecord],
    conditions: &std::collections::HashMap<String, super::execution::ConditionOrder>,
) -> Option<&'a str> {
    let a = &row.signal;
    let zone = json!(a.zone?);
    let visit = a.visit?;
    let end = super::candidates::parse_time(&a.warning_ts).ok()?;
    let p = history.iter().rev().find(|p| {
        p.origin.strategy_id == ID
            && p.symbol == a.symbol
            && p.instrument_id.eq_ignore_ascii_case(&row.contract)
            && (p.direction == "down") == a.short
            && p.exit_reason == "stop"
            && super::candidates::parse_time(&p.exit_ts).is_ok_and(|t| t > end - 900 && t <= end)
            && p.signal_evidence.as_ref().is_some_and(|e| {
                matches!(e["kind"].as_str(), Some("D" | "R"))
                    && e["zone"] == zone
                    && e["visit"] == visit
            })
    })?;
    let used = |e: &Value| {
        e["kind"] == "RE1" && (e["parent"] == p.id || (e["zone"] == zone && e["visit"] == visit))
    };
    if conditions.values().any(|c| {
        c.origin.strategy_id == ID
            && c.instrument_id.eq_ignore_ascii_case(&row.contract)
            && (c.direction == "down") == a.short
            && c.origin.signal_id != a.key
            && c.frozen.as_ref().is_some_and(|f| used(&f.plan.evidence))
    }) || history.iter().rev().any(|x| {
        x.origin.strategy_id == ID
            && x.instrument_id.eq_ignore_ascii_case(&row.contract)
            && (x.direction == "down") == a.short
            && x.signal_evidence.as_ref().is_some_and(used)
    }) {
        return None;
    }
    Some(&p.id)
}
