//! Source identities are independent of persisted strategy IDs. A batch is
//! borrowed by all subscribers; no broker, database or mutable engine is exposed.
use super::{
    strategy::*,
    execution::{ConditionOrder, ManagedPosition},
    model::ExecutionQuote,
};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignalSource {
    Pattern,
    Zone,
}

#[derive(Debug, Clone)]
pub struct ZoneSignal {
    pub signal: crate::analyze::zone::Candidate,
    pub contract: String,
    pub age: usize,
    pub quote_at: i64,
    pub last_close: i64,
}

#[derive(Clone, Copy)]
pub enum SignalBatch<'a> {
    Pattern {
        payload: &'a Value,
        contract: &'a str,
    },
    /// Sorted by descending age at the source, with no trading priority.
    Zones(&'a [ZoneSignal]),
}
impl SignalBatch<'_> {
    pub fn source(self) -> SignalSource {
        match self {
            Self::Pattern { .. } => SignalSource::Pattern,
            Self::Zones(_) => SignalSource::Zone,
        }
    }
}

pub type TriggerFilter = fn(
    &[std::sync::Arc<crate::storage::energy_regime::BarObservation>],
    &str,
    &ConditionOrder,
) -> (&'static str, Option<&'static str>, Value);
#[derive(Clone, Copy, Default)]
pub struct SignalPolicy {
    pub sources: &'static [SignalSource],
    pub pattern_filter: Option<fn(&str, f64) -> bool>,
    pub require_pattern_receipt: bool,
    pub max_wait_bars: Option<usize>,
    pub zone_lookback: usize,
    pub lease: Option<fn(&EntryPlan, i64, i64, Option<&ExecutionQuote>) -> bool>,
    pub wait_on_overshoot: bool,
    pub managed_stop: bool,
    pub skip_closing_timer: bool,
    pub trigger_filter: Option<TriggerFilter>,
    pub order_tier: Option<fn(f64, i32) -> anyhow::Result<super::PositionTier>>,
    pub compare_pattern: bool,
}
impl SignalPolicy {
    pub fn pattern() -> Self {
        Self {
            sources: &[SignalSource::Pattern],
            pattern_filter: Some(|_, score| score >= 2.5),
            ..Default::default()
        }
    }
    pub fn accepts(self, symbol: &str, score: f64) -> bool {
        self.sources.contains(&SignalSource::Pattern)
            && self
                .pattern_filter
                .is_none_or(|accept| accept(symbol, score))
    }
}

pub struct SignalContext<'a> {
    pub revision: &'a str,
    pub now: i64,
    pub not_before: i64,
    pub multiplier: f64,
    pub portfolio: EntryPortfolio<'a>,
    pub account: StrategyContext<'a>,
    pub aborted_by: &'a dyn Fn(&str, &str) -> bool,
}
#[derive(Default)]
pub struct SignalDecision {
    pub intents: Vec<TradeIntent>,
    pub replacements: Vec<Replacement>,
    /// Only the refreshed source's short-lived authorizations are replaced.
    pub approvals: HashMap<String, i64>,
}
pub struct Replacement {
    pub id: String,
    pub reason: String,
    pub note: String,
}

pub type HistoryRule = fn(
    &[crate::analyze::model::Bar],
    &ManagedPosition,
    &EntryPlan,
) -> anyhow::Result<Option<HistoryUpdate>>;
pub struct HistoryUpdate {
    pub stop: f64,
    pub exit: Option<(&'static str, f64)>,
}

/// Preserve the legacy N payload for strategies that already consume it.
pub fn pattern_event(batch: SignalBatch<'_>, ctx: &SignalContext<'_>) -> Option<StrategyEvent> {
    let SignalBatch::Pattern { payload, .. } = batch else {
        return None;
    };
    let mut payload = payload.clone();
    payload["registration_revision"] = serde_json::json!(ctx.revision);
    payload["multiplier"] = serde_json::json!(ctx.multiplier);
    Some(StrategyEvent::Signal {
        source: N_STRATEGY.into(),
        payload,
    })
}

pub fn has_receipt(c: &ConditionOrder, d: &StrategyDefinition) -> bool {
    c.origin.strategy_id == d.strategy_id && c.event_id.is_some()
}

pub fn contract_matches(symbol: &str, contract: &str) -> bool {
    super::model::is_actual_futures_contract(contract)
        && symbol
            .trim_end_matches('0')
            .eq_ignore_ascii_case(contract.trim_end_matches(|c: char| c.is_ascii_digit()))
}
