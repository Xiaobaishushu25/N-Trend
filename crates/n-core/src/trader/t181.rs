//! T1.8.1 consumes account-independent zone observations.
//! The legacy ID remains stable for saved revisions, orders and fills.
//! Orders, sizing, quote protection and lifecycle belong to the shared executor.
use super::{execution::ConditionState, signals::*, strategy::*};
use std::collections::{HashMap, HashSet};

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
        parameters: json!(T181::default()),
    }
}
pub(super) fn validate(d: &StrategyDefinition) -> Result<()> {
    ensure!(
        d.strategy_id == ID || d.exit_policy != "zone_structure_v1",
        "关键区域结构保护仅用于关键区域策略"
    );
    if d.strategy_id == ID {
        T181::from_parameters(&d.parameters)?;
        ensure!(
            d.code_version == VERSION
                && d.sizing_policy == "fixed_v1"
                && d.exit_policy == "zone_structure_v1",
            "关键区域 T1.8.1 须使用固定一手和结构保护退出"
        );
    }
    Ok(())
}
pub(super) fn register(r: &mut StrategyRegistry) {
    r.register_exit("zone_structure_v1", std::sync::Arc::new(T181::default()));
    r.register_strategy(ID, VERSION, |p| Ok(Box::new(T181::from_parameters(p)?)));
}
pub(super) fn preset() -> Value {
    json!({"id":ID,"label":"关键区域 · T1.8.1 结构保护","definition":definition()})
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
struct T181 {
    flat_before_weekend: bool,
    flat_before_holiday: bool,
}

impl T181 {
    fn from_parameters(value: &Value) -> Result<Self> {
        // Original saved revisions had no parameters and mandated both exits.
        if value.is_null() {
            return Ok(Self {
                flat_before_weekend: true,
                flat_before_holiday: true,
            });
        }
        ensure!(value.is_object(), "关键区域参数须为对象");
        Ok(serde_json::from_value(value.clone())?)
    }

    fn closes_positions(&self, reason: &str) -> bool {
        match reason {
            "pre_weekend" => self.flat_before_weekend,
            "pre_holiday" => self.flat_before_holiday,
            _ => false,
        }
    }
}
impl Strategy for T181 {
    fn signal_policy(&self) -> SignalPolicy {
        SignalPolicy {
            sources: &[SignalSource::Zone],
            max_wait_bars: Some(1),
            zone_lookback: 2,
            lease: Some(lease),
            wait_on_overshoot: true,
            managed_stop: true,
            skip_closing_timer: true,
            ..Default::default()
        }
    }
    fn on_signals(
        &self,
        batch: SignalBatch<'_>,
        ctx: &SignalContext<'_>,
        _: &mut Value,
    ) -> Result<SignalDecision> {
        let SignalBatch::Zones(rows) = batch else {
            return Ok(Default::default());
        };
        if rows.is_empty() {
            return Ok(Default::default());
        }
        let now = ctx.now;
        let not_before = ctx.not_before;
        let s = &ctx.portfolio;
        let mut approvals = HashMap::new();
        let mut plans = vec![];

        let mut selected = std::collections::BTreeMap::<&str, (&ZoneSignal, Option<&str>)>::new();
        let mut cancel = Vec::new();
        // Order oldest-first, BASE before RE1 before RC5. Successive closes can replace
        // a pending plan. A secondary route cannot displace a primary order.
        let mut terminal = HashSet::new();
        let mut last_exit = HashMap::<&str, &str>::new();
        let first = rows
            .iter()
            .map(|r| r.signal.warning_ts.as_str())
            .min()
            .unwrap();
        for c in s.conditions.values().filter(|c| {
            c.origin.strategy_id == ID
                && c.state.is_terminal()
                && !(ctx.aborted_by)(&c.id, "zone_replaced")
                && c.warning_bar_ts.as_str() >= first
        }) {
            // A canceled or filled primary must not expose a lower-priority
            // route for the same close on the next refresh.
            terminal.insert((c.symbol.as_str(), c.warning_bar_ts.as_str()));
        }
        for p in s
            .history
            .iter()
            .rev()
            .filter(|p| p.exit_ts.as_str() > first)
        {
            last_exit
                .entry(&p.symbol)
                .and_modify(|t| *t = (*t).max(&p.exit_ts))
                .or_insert(&p.exit_ts);
        }
        let mut sorted = rows.iter().collect::<Vec<_>>();
        sorted.sort_by_key(|r| {
            (
                std::cmp::Reverse(r.age),
                match r.signal.kind.as_str() {
                    "RE1" => 1,
                    "RC5" => 2,
                    _ => 0,
                },
            )
        });
        for row in sorted {
            let a = &row.signal;
            let ts = crate::trader::candidates::parse_time(&a.warning_ts)?;
            if row.age >= 2
                || now < ts
                || !(0..=15).contains(&(now - row.quote_at))
                || ts < not_before
                || cutoff(now).is_some()
                || crosses_cutoff(ts, row.last_close)
                || crosses_cutoff(row.last_close, now)
                || cutoff(ts).is_some()
            {
                continue;
            }
            if terminal.contains(&(a.symbol.as_str(), a.warning_ts.as_str())) {
                continue;
            }
            let waiting = selected.get(a.symbol.as_str()).map(|p| &p.0.signal);
            if waiting.is_some_and(|w| {
                w.warning_ts == a.warning_ts
                    || (a.kind == "RC5" || a.kind == "RE1") && w.kind != "RC5"
            }) {
                continue;
            }
            if s.positions
                .values()
                .any(|p| p.symbol == a.symbol && !p.is_closed && p.volume > 0)
            {
                continue;
            }
            // The position at the signal close matters even when recovering after it closed.
            if last_exit
                .get(a.symbol.as_str())
                .is_some_and(|exit| *exit > a.warning_ts.as_str())
            {
                continue;
            }
            let parent = if a.kind == "RE1" {
                let Some(parent) = retry_parent(row, s.history, s.conditions) else {
                    continue;
                };
                Some(parent)
            } else {
                None
            };
            selected.insert(&a.symbol, (row, parent));
        }
        for c in s.conditions.values().filter(|c| c.origin.strategy_id == ID) {
            let Some((row, parent)) = selected.get(c.symbol.as_str()).copied() else {
                continue;
            };
            if c.origin.signal_id == row.signal.key {
                if !c.state.is_terminal()
                    && c.instrument_id.eq_ignore_ascii_case(&row.contract)
                    && c.frozen.as_ref().is_some_and(|f| {
                        let evidence = &f.plan.evidence;
                        evidence["parent"].as_str() == parent
                            && evidence["zone"] == serde_json::json!(row.signal.zone)
                            && evidence["band"] == serde_json::json!(row.signal.band)
                            && evidence["visit"] == serde_json::json!(row.signal.visit)
                            && evidence["tick_size"].as_f64() == Some(row.signal.tick)
                    })
                    && c.entry_price == row.signal.entry
                    && c.stop_price == row.signal.stop
                    && (c.direction == "down") == row.signal.short
                {
                    approvals.insert(row.signal.key.clone(), row.quote_at);
                }
                selected.remove(c.symbol.as_str());
            } else if !c.state.is_terminal() && c.warning_bar_ts <= row.signal.warning_ts {
                if matches!(
                    c.state,
                    ConditionState::Pending
                        | ConditionState::Triggered
                        | ConditionState::WaitingConfirm
                ) {
                    cancel.push(c.id.clone());
                } else {
                    selected.remove(c.symbol.as_str());
                }
            }
        }
        for (row, parent) in selected.into_values() {
            if let Some(plan) = entry(row, parent)? {
                approvals.insert(plan.signal_id.clone(), row.quote_at);
                plans.push(TradeIntent::Open(plan));
            }
        }
        Ok(SignalDecision {
            intents: plans,
            approvals,
            replacements: cancel
                .into_iter()
                .map(|id| Replacement {
                    id,
                    reason: "zone_replaced".into(),
                    note: "关键区域新信号替换旧挂单".into(),
                })
                .collect(),
        })
    }

    fn handles_event(&self, e: &StrategyEvent) -> bool {
        matches!(e,StrategyEvent::Timer{timestamp} if cutoff(*timestamp).is_some())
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
            // Entry cancellation remains independent of the holding policy.
            for p in c
                .positions
                .iter()
                .filter(|p| self.closes_positions(reason) && !p.is_closed && p.volume > 0)
            {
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
        Ok(vec![])
    }
}

fn lease(p: &EntryPlan, at: i64, now: i64, q: Option<&super::model::ExecutionQuote>) -> bool {
    cutoff(now).is_none()
        && now / 900 == at / 900
        && now
            .checked_sub(at)
            .is_some_and(|age| (0..=15).contains(&age))
        && q.is_none_or(|q| p.evidence["tick_size"].as_f64() == Some(q.tick))
}

fn crosses_cutoff(start: i64, end: i64) -> bool {
    if !(0..=7 * 86400).contains(&(end - start)) {
        return true;
    }
    (0..=(end - start) / 900).any(|i| cutoff(start + i * 900).is_some())
}

fn entry(row: &ZoneSignal, parent: Option<&str>) -> Result<Option<EntryPlan>> {
    let signal = &row.signal;
    let contract = &row.contract;
    let age = row.age;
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
        return Ok(None);
    }
    let created = super::candidates::parse_time(&signal.warning_ts)?;
    let plan = EntryPlan {
        signal_id: signal.key.clone(),
        symbol: signal.symbol.clone(),
        instrument_id: contract.clone(),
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
                "age":age,"zone":signal.zone,"visit":signal.visit,"band":signal.band,"parent":parent,"analysis_version":crate::analyze::zone::VERSION}),
    };
    Ok(Some(plan))
}

impl ExitPolicy for T181 {
    fn history_rule(&self) -> Option<HistoryRule> {
        Some(structural_stop)
    }
    fn crossed_reason(
        &self,
        p: &super::ManagedPosition,
        _: &super::model::ExecutionQuote,
        _: &Value,
        _: &Value,
    ) -> Option<&'static str> {
        (p.current_stop_price != p.initial_stop_price).then_some("trailing")
    }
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
    row: &ZoneSignal,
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

fn structural_stop(
    bars: &[crate::analyze::model::Bar],
    p: &super::ManagedPosition,
    plan: &EntryPlan,
) -> Result<Option<HistoryUpdate>> {
    let opened = super::candidates::parse_time(&p.open_ts)?;
    let start = super::candidates::label(opened);
    let at = bars.partition_point(|b| b.dt.to_bar_ts() <= start);
    if at >= bars.len() {
        return Ok(None);
    }
    if bars[at..].iter().any(|b| b.rollover) {
        return Ok(Some(HistoryUpdate {
            stop: p.current_stop_price,
            exit: Some(("rollover", p.fill_price)),
        }));
    }
    let tick = plan.evidence["tick_size"].as_f64().unwrap_or_default();
    let band = serde_json::from_value(plan.evidence["band"].clone())?;
    let update = super::zone_protection::trace(
        bars,
        at,
        p.direction == "down",
        tick,
        p.fill_price,
        p.initial_stop_price,
        band,
    )?;
    let reason = if (update.stop - p.initial_stop_price).abs() < 1e-8 {
        "stop"
    } else {
        "trailing"
    };
    Ok(Some(HistoryUpdate {
        stop: update.stop,
        exit: update.crossed.then_some((reason, update.stop)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_calendar_exits_and_frozen_revisions() {
        for weekend in [false, true] {
            for holiday in [false, true] {
                let strategy = T181::from_parameters(&json!({
                    "flat_before_weekend": weekend,
                    "flat_before_holiday": holiday,
                }))
                .unwrap();
                assert_eq!(strategy.closes_positions("pre_weekend"), weekend);
                assert_eq!(strategy.closes_positions("pre_holiday"), holiday);
            }
        }
        let frozen = T181::from_parameters(&Value::Null).unwrap();
        assert!(frozen.closes_positions("pre_weekend"));
        assert!(frozen.closes_positions("pre_holiday"));
    }
}
