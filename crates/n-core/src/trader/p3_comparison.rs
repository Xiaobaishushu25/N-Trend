//! Forward comparison of two P3 runner exits. This book owns no broker orders.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::candidates::{self, p3, Fees};
use super::execution::{ConditionOrder, ManagedPosition, TradeRecord};
use super::model::ExecutionQuote;
use super::policy::{align_protection, protection_reason};
use super::shadow_market::{is_session_bar, next_session_bar, QuoteGap, BAR, BAR_GRACE};
use super::trailing::{TRAIL_ACTIVATE_R, TRAIL_DISTANCE_R};
use crate::analyze::outcome::{NO_FOLLOW_BAR, NO_FOLLOW_MFE_R, TIME_HORIZON_BARS};
use crate::fetch::kline::Kline;
use crate::session::{SessionCalendar, TradingSessionSpec};

const VERSION: &str = "p3-runner-paired-v1";
const ATR_FACTOR: f64 = 2.;
const ATR_PERIOD: usize = 14;
const MAX_WAITING_QUOTES: usize = 2048;
const V4_S1_LOCK_FRACTION: f64 = 0.7;
const V4_S1_TRAIL_START_R: f64 = 1.8;
const V4_S1_TRAIL_DISTANCE_R: f64 = 0.8;
const V4_SOFT_NO_FOLLOW_STOP_R: f64 = -0.60;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct P3RunnerBook {
    pub enabled: bool,
    pub started_at: Option<i64>,
    pub enabled_since: Option<i64>,
    pairs: BTreeMap<String, Pair>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Pair {
    position: ManagedPosition,
    market_symbol: String,
    registered_at: i64,
    opened_at: i64,
    fees: Fees,
    multiplier: f64,
    peak_r: f64,
    followed_at: Option<i64>,
    last_quote_at: Option<i64>,
    last_bar_at: Option<i64>,
    bars_held: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_exit_at: Option<i64>,
    atr: Option<(i64, f64)>,
    #[serde(skip)]
    recent_atr: BTreeMap<i64, f64>,
    flat_boundary: Option<(i64, String)>,
    pending_exit: Option<(i64, String)>,
    first_fill: Option<Fill>,
    common_exit: Option<Fill>,
    runners: [Runner; 2],
    invalid: Option<String>,
    interventions: BTreeMap<String, Intervention>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    v4: Option<V4Sample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    v4_exits: Option<V4ExitShadows>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    waiting_quotes: VecDeque<ExecutionQuote>,
    #[serde(default)]
    history_invalid: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct V4Sample {
    s1_r: f64,
    far_s1: bool,
    two_lot_eligible: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct V4ExitShadows {
    min_net_rr: f64,
    baseline_closed: bool,
    invalid: Option<String>,
    continuation: Option<V4Continuation>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum V4ExitKind {
    S1Lock,
    SoftNoFollow,
}

impl V4ExitKind {
    fn from_baseline(reason: &str) -> Option<Self> {
        match reason {
            "target_s1" | "target_1r" => Some(Self::S1Lock),
            "no_follow" => Some(Self::SoftNoFollow),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct V4Continuation {
    kind: V4ExitKind,
    triggered_at: i64,
    stop: f64,
    #[serde(default)]
    stop_aligned: bool,
    peak_r: f64,
    fill: Option<Fill>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct V4ExitTotals {
    triggered: usize,
    paired: usize,
    pending: usize,
    unchanged: usize,
    unavailable: usize,
    excluded: usize,
    delta_yuan: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Runner {
    stop: f64,
    fill: Option<Fill>,
    peak_r: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Fill {
    at: i64,
    price: f64,
    reason: String,
    net_yuan: f64,
    realized_r: f64,
    giveback_r: f64,
    atr_at: Option<i64>,
    atr: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Intervention {
    at: String,
    price: f64,
    lots: i32,
    reason: String,
    broker_fill: bool,
}

impl P3RunnerBook {
    pub fn is_empty(&self) -> bool {
        self.started_at.is_none() && self.pairs.is_empty()
    }

    pub fn has_v4_samples(&self) -> bool {
        self.pairs.values().any(|pair| pair.v4.is_some())
    }

    pub fn register(
        &mut self,
        condition: &ConditionOrder,
        position: &ManagedPosition,
        exchange: &str,
        proposed_price: f64,
        fill_at: Option<i64>,
        now: i64,
    ) {
        if self.pairs.contains_key(&position.id) {
            return;
        }
        let (Some(frozen), Some(fill_at)) = (&condition.frozen, fill_at) else {
            return;
        };
        let is_v4 = frozen.definition.code_version == p3::V4;
        if frozen.definition.strategy_id != p3::ID
            || exchange.is_empty()
            || !position.risk.is_finite()
            || position.risk <= 0.
        {
            return;
        }
        let Ok(opened_at) = candidates::parse_time(&position.open_ts) else {
            return;
        };
        if is_v4 && (position.volume != 1 || !position.is_strategy_evaluation_included()) {
            return;
        }
        if !is_v4
            && (!self.enabled
                || position.volume != 2
                || frozen.definition.parameters["exit_mode"] != "hybrid_s1"
                || self
                    .enabled_since
                    .is_none_or(|started| fill_at < started || opened_at < started))
        {
            return;
        }
        let Ok(params) =
            serde_json::from_value::<p3::P3Parameters>(frozen.definition.parameters.clone())
        else {
            return;
        };
        let v4 = if is_v4 {
            let Some(s1) = frozen.plan.target_price else {
                return;
            };
            let sign = if position.direction == "up" { 1. } else { -1. };
            let space = (s1 - position.fill_price) * sign;
            if !space.is_finite() {
                return;
            }
            Some(V4Sample {
                s1_r: space / position.risk,
                far_s1: space - position.risk > 1e-6,
                two_lot_eligible: p3::v4_shadow_two_lots(
                    &frozen.plan,
                    &params,
                    proposed_price,
                    position.fill_price,
                )
                .ok(),
            })
        } else {
            None
        };
        let v4_exits = is_v4.then_some(V4ExitShadows {
            min_net_rr: params.min_net_rr,
            baseline_closed: false,
            invalid: None,
            continuation: None,
        });
        let Ok(strategy) = p3::P3Strategy::new(params) else {
            return;
        };
        let Ok(fees) =
            serde_json::from_value::<Fees>(frozen.plan.evidence["candidate"]["fees"].clone())
        else {
            return;
        };
        if !fees.valid() {
            return;
        }
        let market_symbol = if exchange == "CZCE" {
            format!("{exchange}.{}", position.instrument_id.to_ascii_uppercase())
        } else {
            format!("{exchange}.{}", position.instrument_id.to_ascii_lowercase())
        };
        let flat_boundary = strategy
            .comparison_flat_boundary(&position.instrument_id, opened_at)
            .map(|(at, reason)| (at, reason.to_owned()));
        let runner = Runner {
            stop: position.initial_stop_price,
            fill: None,
            peak_r: 0.,
        };
        self.pairs.insert(
            position.id.clone(),
            Pair {
                position: position.clone(),
                market_symbol,
                registered_at: now.max(fill_at),
                opened_at,
                fees,
                multiplier: crate::precision::effective_multiplier(&position.instrument_id, ""),
                peak_r: position.max_mfe_r,
                followed_at: (position.max_mfe_r >= NO_FOLLOW_MFE_R).then_some(now),
                last_quote_at: None,
                last_bar_at: None,
                bars_held: 0,
                time_exit_at: None,
                atr: None,
                recent_atr: BTreeMap::new(),
                flat_boundary,
                pending_exit: None,
                first_fill: None,
                common_exit: None,
                runners: [runner.clone(), runner],
                invalid: None,
                interventions: BTreeMap::new(),
                v4,
                v4_exits,
                waiting_quotes: VecDeque::new(),
                history_invalid: false,
            },
        );
    }

    pub fn contracts(&self) -> BTreeSet<&str> {
        self.pairs
            .values()
            .filter(|pair| pair.active() || pair.v4_continuation().is_some())
            .map(|pair| pair.position.instrument_id.as_str())
            .collect()
    }

    pub fn history_symbols(&self) -> BTreeSet<String> {
        self.pairs
            .values()
            .filter(|pair| pair.active() || pair.v4_needs_history())
            .map(|pair| pair.market_symbol.clone())
            .collect()
    }

    pub fn invalidate_active_for(&mut self, reason: &str, dropped: Option<&ExecutionQuote>) {
        let contracts = dropped
            .map(|quote| [(quote.instrument_id.to_ascii_uppercase(), quote.timestamp)].into());
        let gap = contracts
            .as_ref()
            .map_or(QuoteGap::Unknown, QuoteGap::Dropped);
        self.invalidate_gap(reason, &gap);
    }

    pub fn invalidate_gap(&mut self, reason: &str, gap: &QuoteGap<'_>) {
        for pair in self.pairs.values_mut() {
            let last_quote = pair.last_quote_at;
            let registered = pair.registered_at;
            let instrument = &pair.position.instrument_id;
            if pair.active() && gap.affects(instrument, registered, last_quote) {
                pair.invalid = Some(reason.into());
            }
            let affects_v4 = pair.v4_continuation().is_some_and(|lane| {
                gap.affects(instrument, registered.max(lane.triggered_at), last_quote)
            });
            if let Some(lane) = pair.v4_continuation_mut().filter(|_| affects_v4) {
                lane.invalid = Some(reason.into());
            }
            if !pair.active() && pair.v4_continuation().is_none() {
                pair.waiting_quotes.clear();
            }
        }
    }

    pub fn invalidate_entry(&mut self, id: &str, reason: &str) {
        if let Some(pair) = self.pairs.get_mut(id) {
            if let Some(shadows) = &mut pair.v4_exits {
                shadows.invalid = Some(reason.into());
            }
            if pair.active() {
                pair.invalid = Some(reason.into());
            }
            pair.waiting_quotes.clear();
        }
    }

    pub fn on_v4_exit_trigger(
        &mut self,
        id: &str,
        reason: &str,
        at: i64,
        quote: Option<&ExecutionQuote>,
    ) {
        let Some(pair) = self.pairs.get_mut(id) else {
            return;
        };
        let Some(shadows) = &mut pair.v4_exits else {
            return;
        };
        if shadows.baseline_closed || shadows.invalid.is_some() || shadows.continuation.is_some() {
            return;
        }
        let Some(kind) = V4ExitKind::from_baseline(reason) else {
            return;
        };
        let position = &pair.position;
        let sign = if position.direction == "up" { 1. } else { -1. };
        let entry = position.fill_price;
        let risk = position.risk;
        let peak_r = quote.map_or(0., |q| ((q.last - entry) * sign / risk).max(0.));
        let stop_r = match kind {
            V4ExitKind::S1Lock => {
                V4_S1_LOCK_FRACTION * (position.target_price - entry) * sign / risk
            }
            V4ExitKind::SoftNoFollow => V4_SOFT_NO_FOLLOW_STOP_R,
        };
        let invalid = if pair.history_invalid {
            Some("bar_gap".into())
        } else {
            (kind == V4ExitKind::S1Lock && quote.is_none()).then(|| "missing_trigger_quote".into())
        };
        shadows.continuation = Some(V4Continuation {
            kind,
            triggered_at: at,
            stop: entry + sign * risk * stop_r,
            stop_aligned: false,
            peak_r,
            fill: None,
            invalid,
        });
    }

    pub fn record_intervention(&mut self, record: &TradeRecord) {
        if let Some(shadows) = self
            .pairs
            .get_mut(&record.condition_order_id)
            .and_then(|pair| pair.v4_exits.as_mut())
        {
            shadows.baseline_closed = true;
        }
        if record.is_strategy_evaluation_included() {
            return;
        }
        if let Some(pair) = self.pairs.get_mut(&record.condition_order_id) {
            pair.interventions.insert(
                record.id.clone(),
                Intervention {
                    at: record.exit_ts.clone(),
                    price: record.exit_price,
                    lots: record.volume,
                    reason: record.exit_reason.clone(),
                    broker_fill: !record.id.starts_with("sync_broker:")
                        && !record.id.starts_with("manual_close:"),
                },
            );
        }
    }

    pub fn remove_reconciled_interventions(&mut self, id: &str) {
        if let Some(pair) = self.pairs.get_mut(id) {
            pair.interventions
                .retain(|_, event| event.broker_fill || event.reason != "external_manual");
        }
    }

    pub fn repair_intervention_time(&mut self, trade_id: &str, timestamp: &str) {
        if let Some(event) = self
            .pairs
            .values_mut()
            .find_map(|pair| pair.interventions.get_mut(trade_id))
        {
            event.at = timestamp.to_owned();
        }
    }

    pub fn on_quote(&mut self, quote: &ExecutionQuote, now: i64) -> bool {
        if !quote.valid_at(now) {
            return false;
        }
        let mut observed = false;
        for pair in self.pairs.values_mut().filter(|pair| {
            (pair.active() || pair.v4_continuation().is_some())
                && pair
                    .position
                    .instrument_id
                    .eq_ignore_ascii_case(&quote.instrument_id)
        }) {
            observed |= pair.observe_quote(quote, now);
        }
        observed
    }

    pub fn on_history(&mut self, symbol: &str, raw: &[Kline], cutoff: i64) -> bool {
        let bars = candidates::completed_bars(raw, cutoff).unwrap_or_default();
        let mut changed = false;
        for pair in self.pairs.values_mut().filter(|pair| {
            (pair.active() || pair.v4_needs_history()) && pair.market_symbol == symbol
        }) {
            changed |= pair.on_bars(&bars, cutoff);
        }
        changed
    }

    pub fn history_due(&self, now: i64) -> BTreeSet<&str> {
        self.pairs
            .values()
            .filter(|pair| pair.active() || pair.v4_needs_history())
            .filter(|pair| {
                let session = SessionCalendar::get(&pair.position.instrument_id);
                next_session_bar(&session, pair.next_bar_start(), now).is_some()
                    || !pair.waiting_quotes.is_empty()
            })
            .map(|pair| pair.market_symbol.as_str())
            .collect()
    }

    pub fn summary(&self, eligible: bool) -> Value {
        let mut paired = 0;
        let mut interrupted = 0;
        let mut active = 0;
        let mut no_runner = 0;
        let mut unavailable = 0;
        let mut delta = 0.;
        let mut interrupted_delta = 0.;
        let mut recent = self
            .pairs
            .values()
            .filter(|pair| pair.v4.is_none())
            .collect::<Vec<_>>();
        for pair in &recent {
            if pair.active() {
                active += 1;
            } else if pair.invalid.is_some() {
                unavailable += 1;
            } else if let Some(difference) = pair.delta() {
                if pair.interventions.is_empty() {
                    paired += 1;
                    delta += difference;
                } else {
                    interrupted += 1;
                    interrupted_delta += difference;
                }
            } else {
                no_runner += 1;
            }
        }
        recent.sort_by_key(|pair| std::cmp::Reverse(pair.registered_at));
        json!({"version": VERSION, "eligible": eligible, "enabled": self.enabled, "started_at": self.started_at,
            "paired": paired, "active": active, "unavailable": unavailable, "no_runner": no_runner, "delta_yuan": delta,
            "interrupted_pairs": interrupted, "interrupted_delta_yuan": interrupted_delta,
            "recent": recent.into_iter().take(24).map(|pair| json!({
                "id": pair.position.id, "event_id": pair.position.event_id, "instrument": pair.position.instrument_id,
                "started_at": pair.registered_at, "first_fill": pair.first_fill, "common_exit": pair.common_exit,
                "active": pair.active(), "invalid": pair.invalid, "atr": pair.atr,
                "base": pair.runners[0].fill, "dynamic": pair.runners[1].fill, "delta_yuan": pair.delta(),
                "interventions": pair.interventions.values().collect::<Vec<_>>()
            })).collect::<Vec<_>>()})
    }

    pub fn v4_summary<'a>(
        &self,
        history: impl IntoIterator<Item = &'a TradeRecord>,
        is_open: impl Fn(&str) -> bool,
    ) -> Value {
        let mut exits = BTreeMap::new();
        for trade in history {
            if self
                .pairs
                .get(&trade.condition_order_id)
                .is_some_and(|pair| pair.v4.is_some())
            {
                // A valid single-lot trade can have exactly one closing fill.
                exits
                    .entry(trade.condition_order_id.as_str())
                    .and_modify(|exit| *exit = None)
                    .or_insert(Some(trade));
            }
        }
        let mut rows: Vec<_> = self
            .pairs
            .values()
            .filter_map(|pair| pair.v4.as_ref().map(|sample| (pair, sample)))
            .collect();
        rows.sort_unstable_by_key(|(pair, _)| std::cmp::Reverse(pair.registered_at));
        let (mut paired, mut pending, mut unavailable, mut over_budget) = (0, 0, 0, 0);
        let (
            mut kept,
            mut skipped,
            mut comparable,
            mut settled,
            mut actual_unavailable,
            mut excluded,
        ) = (0, 0, 0, 0, 0, 0);
        let (mut v3_total, mut v4_total, mut far_net, mut filtered_net) = (0., 0., 0., 0.);
        let mut recent = Vec::new();
        let (mut lock_totals, mut soft_totals) = (V4ExitTotals::default(), V4ExitTotals::default());
        let mut exit_observed = 0;
        let mut exit_recent = Vec::new();
        for (pair, sample) in &rows {
            let id = pair.position.id.as_str();
            let open = is_open(id);
            let trade = (!open).then(|| exits.get(id).copied().flatten()).flatten();
            let baseline_excluded = trade.is_some_and(|trade| !v4_baseline_exit(trade));
            let actual = trade
                .filter(|_| !baseline_excluded)
                .and_then(|trade| pair.v4_actual(trade));
            if let Some(shadows) = &pair.v4_exits {
                exit_observed += 1;
                let reference = trade.zip(actual);
                let lock = lock_totals.record(
                    shadows,
                    V4ExitKind::S1Lock,
                    reference,
                    open,
                    baseline_excluded,
                );
                let soft = soft_totals.record(
                    shadows,
                    V4ExitKind::SoftNoFollow,
                    reference,
                    open,
                    baseline_excluded,
                );
                if exit_recent.len() < 24 {
                    exit_recent.push(json!({
                        "id": id, "event_id": pair.position.event_id, "instrument": pair.position.instrument_id,
                        "opened_at": pair.opened_at, "min_net_rr": shadows.min_net_rr,
                        "actual_reason": trade.map(|trade| trade.exit_reason.as_str()),
                        "actual_net_yuan": reference.map(|(_, net)| net),
                        "s1_lock": lock, "soft_no_follow": soft
                    }));
                }
            }
            if sample.far_s1 {
                kept += 1;
            } else {
                skipped += 1;
            }
            if let Some(net) = actual {
                comparable += 1;
                if sample.far_s1 {
                    settled += 1;
                    far_net += net;
                } else {
                    filtered_net += net;
                }
            } else if baseline_excluded {
                excluded += 1;
            } else if !open {
                actual_unavailable += 1;
            }
            let model = pair.v3_shadow_net();
            let status = match sample.two_lot_eligible {
                Some(false) => {
                    over_budget += 1;
                    "over_budget"
                }
                Some(true) if pair.invalid.is_none() && (open || actual.is_some()) => {
                    if let Some((model, actual)) = model.zip(actual) {
                        paired += 1;
                        v3_total += model;
                        v4_total += actual;
                        "paired"
                    } else {
                        pending += 1;
                        "pending"
                    }
                }
                _ => {
                    unavailable += 1;
                    "unavailable"
                }
            };
            if recent.len() < 24 {
                recent.push(json!({
                    "id": id, "event_id": pair.position.event_id, "instrument": pair.position.instrument_id,
                    "opened_at": pair.opened_at, "s1_r": sample.s1_r, "far_s1": sample.far_s1,
                    "actual_net_yuan": actual, "v3_status": status,
                    "v3_net_yuan": model, "v3_invalid": pair.invalid,
                    "v3_first": pair.first_fill, "v3_tail": pair.runners[0].fill,
                    "v3_common_exit": pair.common_exit
                }));
            }
        }
        json!({
            "observed": rows.len(), "recent": recent,
            "single_exits": {"observed": exit_observed, "s1_lock": lock_totals,
                "soft_no_follow": soft_totals, "recent": exit_recent},
            "v3_two_lot": {"paired": paired, "pending": pending, "unavailable": unavailable,
                "over_budget": over_budget, "net_yuan": v3_total, "v4_net_yuan": v4_total,
                "delta_yuan": v3_total - v4_total},
            "far_s1": {"kept": kept, "skipped": skipped, "comparable": comparable,
                "settled": settled, "unavailable": actual_unavailable, "excluded": excluded, "net_yuan": far_net,
                "v4_net_yuan": far_net + filtered_net, "delta_yuan": -filtered_net}
        })
    }
}

fn v4_baseline_exit(trade: &TradeRecord) -> bool {
    trade.is_strategy_evaluation_included()
        && matches!(
            trade.exit_reason.as_str(),
            "stop"
                | "target_s1"
                | "target_1r"
                | "no_follow"
                | "time_exit"
                | "pre_weekend"
                | "pre_holiday"
                | "contract_expiry"
                | "pre_calendar_end"
        )
}

impl V4Continuation {
    fn active(&self) -> bool {
        self.fill.is_none() && self.invalid.is_none()
    }
}

impl V4ExitTotals {
    fn record(
        &mut self,
        shadows: &V4ExitShadows,
        kind: V4ExitKind,
        actual: Option<(&TradeRecord, f64)>,
        open: bool,
        baseline_excluded: bool,
    ) -> Value {
        let lane = shadows
            .continuation
            .as_ref()
            .filter(|lane| lane.kind == kind);
        let baseline_matched = actual
            .is_some_and(|(trade, _)| V4ExitKind::from_baseline(&trade.exit_reason) == Some(kind));
        let fill = lane.and_then(|lane| lane.fill.as_ref());
        let unavailable = shadows
            .invalid
            .as_deref()
            .or_else(|| lane.and_then(|lane| lane.invalid.as_deref()))
            .or_else(|| (baseline_matched && lane.is_none()).then_some("missing_trigger_quote"))
            .or_else(|| {
                (!open
                    && lane.is_some()
                    && (actual.is_some() || baseline_excluded)
                    && !baseline_matched)
                    .then_some("baseline_exit_changed")
            })
            .or_else(|| (!open && actual.is_none()).then_some("actual_fill_unverified"));
        self.triggered += usize::from(lane.is_some() || baseline_matched);
        let mut delta = None;
        let (status, unavailable) = if baseline_excluded && lane.is_none() {
            self.excluded += 1;
            ("excluded", None)
        } else if unavailable.is_some() {
            self.unavailable += 1;
            ("unavailable", unavailable)
        } else if let (Some(fill), Some((_, net))) = (fill, actual) {
            self.paired += 1;
            let difference = fill.net_yuan - net;
            self.delta_yuan += difference;
            delta = Some(difference);
            ("paired", None)
        } else if actual.is_some() && lane.is_none() {
            self.unchanged += 1;
            ("unchanged", None)
        } else {
            self.pending += 1;
            ("pending", None)
        };
        json!({"status": status, "triggered_at": lane.map(|lane| lane.triggered_at),
            "fill": fill, "delta_yuan": delta, "unavailable": unavailable})
    }
}

impl Pair {
    fn v4_needs_history(&self) -> bool {
        if self.history_invalid {
            return false;
        }
        self.v4_exits.as_ref().is_some_and(|shadows| {
            shadows.invalid.is_none()
                && (shadows
                    .continuation
                    .as_ref()
                    .is_some_and(V4Continuation::active)
                    || (!shadows.baseline_closed && shadows.continuation.is_none()))
        })
    }

    fn v4_continuation(&self) -> Option<&V4Continuation> {
        self.v4_exits
            .as_ref()
            .filter(|shadows| shadows.invalid.is_none())?
            .continuation
            .as_ref()
            .filter(|lane| lane.active())
    }

    fn v4_continuation_mut(&mut self) -> Option<&mut V4Continuation> {
        self.v4_exits
            .as_mut()
            .filter(|shadows| shadows.invalid.is_none())?
            .continuation
            .as_mut()
            .filter(|lane| lane.active())
    }

    fn active(&self) -> bool {
        self.v4
            .as_ref()
            .is_none_or(|sample| sample.two_lot_eligible == Some(true))
            && self.invalid.is_none()
            && self.common_exit.is_none()
            && self
                .runners
                .iter()
                .take(self.runner_count())
                .any(|runner| runner.fill.is_none())
    }

    fn runner_count(&self) -> usize {
        if self.v4.is_some() {
            1
        } else {
            2
        }
    }

    fn v3_shadow_net(&self) -> Option<f64> {
        if self.invalid.is_some() {
            return None;
        }
        if let Some(exit) = &self.common_exit {
            return Some(exit.net_yuan);
        }
        Some(self.first_fill.as_ref()?.net_yuan + self.runners[0].fill.as_ref()?.net_yuan)
    }

    fn v4_actual(&self, trade: &TradeRecord) -> Option<f64> {
        let entry = self.position.fill_price;
        let sign = if self.position.direction == "up" {
            1.
        } else {
            -1.
        };
        (self.interventions.is_empty()
            && trade.is_strategy_evaluation_included()
            && trade.volume == 1
            && trade
                .instrument_id
                .eq_ignore_ascii_case(&self.position.instrument_id)
            && trade.direction == self.position.direction
            && (trade.fill_price - entry).abs() <= 1e-6
            && trade.exit_price.is_finite()
            && trade.exit_price > 0.
            && candidates::parse_time(&trade.exit_ts).is_ok_and(|at| at >= self.opened_at))
        .then(|| {
            (trade.exit_price - entry) * sign * self.multiplier
                - self.fees.bound(entry, trade.exit_price, self.multiplier)
        })
    }

    fn delta(&self) -> Option<f64> {
        Some(self.runners[1].fill.as_ref()?.net_yuan - self.runners[0].fill.as_ref()?.net_yuan)
    }

    fn next_bar_start(&self) -> i64 {
        self.last_bar_at.map_or_else(
            || self.opened_at + (BAR - self.opened_at.rem_euclid(BAR)) % BAR,
            |last| last + BAR,
        )
    }

    fn on_bars(&mut self, bars: &[Kline], now: i64) -> bool {
        let session = SessionCalendar::get(&self.position.instrument_id);
        let mut previous_close: Option<f64> = None;
        let mut previous_at = None;
        let mut ranges = VecDeque::with_capacity(ATR_PERIOD);
        let mut changed = false;
        for bar in bars {
            let Ok(at) = candidates::parse_time(&bar.datetime) else {
                continue;
            };
            if !is_session_bar(&session, at) {
                continue;
            }
            if previous_at
                .is_some_and(|last| next_session_bar(&session, last + BAR, at - BAR).is_some())
            {
                ranges.clear();
                previous_close = None;
            }
            changed |= self.replay_waiting(now, at);
            previous_at = Some(at);
            if let Some(close) = previous_close {
                if ranges.len() == ATR_PERIOD {
                    ranges.pop_front();
                }
                ranges.push_back(
                    (bar.high - bar.low)
                        .max((bar.high - close).abs())
                        .max((bar.low - close).abs()),
                );
            }
            previous_close = Some(bar.close);
            if ranges.len() == ATR_PERIOD {
                let atr = ranges.iter().sum::<f64>() / ATR_PERIOD as f64;
                if atr.is_finite() && atr > 0. {
                    if at >= now - 3 * BAR {
                        self.recent_atr.insert(at, atr);
                    }
                    if self.atr.is_none_or(|(last, _)| at > last) {
                        self.atr = Some((at, atr));
                        changed = true;
                    }
                }
            }
            if at < self.next_bar_start() {
                continue;
            }
            if next_session_bar(&session, self.next_bar_start(), at - BAR).is_some() {
                break;
            }
            self.last_bar_at = Some(at);
            self.bars_held += 1;
            changed = true;
            if self.bars_held == TIME_HORIZON_BARS {
                self.time_exit_at = Some(at);
            }
            if self.pending_exit.is_none() {
                let reason = if self.bars_held >= TIME_HORIZON_BARS {
                    Some("time_exit")
                } else if self.bars_held == NO_FOLLOW_BAR
                    && self.followed_at.is_none_or(|time| time > at)
                {
                    Some("no_follow")
                } else {
                    None
                };
                self.pending_exit = reason.map(|reason| (at, reason.into()));
            }
        }
        self.recent_atr.retain(|at, _| *at >= now - 3 * BAR);
        changed |= self.replay_waiting(now, i64::MAX);
        if (self.active() || self.v4_needs_history())
            && next_session_bar(&session, self.next_bar_start(), now - BAR_GRACE - 1).is_some()
        {
            self.history_invalid = true;
            self.invalidate_waiting("bar_gap");
            changed = true;
        }
        changed
    }

    fn observe_quote(&mut self, q: &ExecutionQuote, now: i64) -> bool {
        if q.timestamp < self.registered_at || self.last_quote_at.is_some_and(|at| q.timestamp < at)
        {
            return false;
        }
        let old_active = self.active();
        let changed = old_active && self.last_quote_at != Some(q.timestamp);
        self.last_quote_at = Some(q.timestamp);
        if !self.waiting_quotes.is_empty() || self.waiting_reason(q).is_some() {
            if self.waiting_quotes.len() >= MAX_WAITING_QUOTES {
                self.invalidate_waiting("quote_buffer_overflow");
                return true;
            }
            self.waiting_quotes.push_back(q.clone());
            self.replay_waiting(now, i64::MAX);
            return true;
        }
        changed | self.on_quote(q)
    }

    fn replay_waiting(&mut self, now: i64, before: i64) -> bool {
        let mut changed = false;
        while let Some(quote) = self
            .waiting_quotes
            .front()
            .filter(|quote| quote.timestamp < before)
        {
            if let Some(reason) = self.waiting_reason(quote) {
                if now > quote.timestamp + BAR_GRACE && before == i64::MAX {
                    self.invalidate_waiting(reason);
                    changed = true;
                }
                break;
            }
            let quote = self.waiting_quotes.pop_front().unwrap();
            self.on_quote(&quote);
            changed = true;
        }
        changed
    }

    fn invalidate_waiting(&mut self, reason: &str) {
        if self.active() {
            self.invalid = Some(reason.into());
        }
        if let Some(lane) = self.v4_continuation_mut() {
            lane.invalid = Some(reason.into());
        }
        self.waiting_quotes.clear();
    }

    fn waiting_reason(&self, q: &ExecutionQuote) -> Option<&'static str> {
        let needs_runner = self.active();
        if !(needs_runner || self.v4_continuation().is_some())
            || self
                .flat_boundary
                .as_ref()
                .is_some_and(|(at, _)| q.timestamp >= *at)
        {
            return None;
        }
        let session = SessionCalendar::get(&self.position.instrument_id);
        let threshold = if needs_runner
            && self.v4.is_none()
            && self.pending_exit.is_none()
            && self.bars_held < NO_FOLLOW_BAR
        {
            NO_FOLLOW_BAR
        } else {
            TIME_HORIZON_BARS
        };
        if self.bars_held < threshold {
            let missing = (self.next_bar_start()..=q.timestamp)
                .step_by(BAR as usize)
                .filter(|at| is_session_bar(&session, *at))
                .take(threshold - self.bars_held)
                .count();
            if self.bars_held + missing >= threshold {
                return Some("bar_gap");
            }
        }
        let sign = if self.position.direction == "up" {
            1.
        } else {
            -1.
        };
        let r = (q.last - self.position.fill_price) * sign / self.position.risk;
        (needs_runner
            && self.v4.is_none()
            && self.first_fill.is_some()
            && self.peak_r.max(r) >= TRAIL_ACTIVATE_R
            && self
                .pending_exit
                .as_ref()
                .is_none_or(|(at, _)| q.timestamp < *at)
            && self.usable_atr(q.timestamp, &session).is_none())
        .then_some("atr_unavailable")
    }

    fn atr_at(&self, timestamp: i64) -> Option<(i64, f64)> {
        self.atr.filter(|(at, _)| *at <= timestamp).or_else(|| {
            self.recent_atr
                .range(..=timestamp)
                .next_back()
                .map(|(&at, &value)| (at, value))
        })
    }

    fn usable_atr(&self, timestamp: i64, session: &TradingSessionSpec) -> Option<(i64, f64)> {
        let latest_due = timestamp - timestamp.rem_euclid(BAR) - BAR;
        self.atr_at(timestamp)
            .filter(|(at, _)| *at >= latest_due || !is_session_bar(session, latest_due))
    }

    fn on_quote(&mut self, q: &ExecutionQuote) -> bool {
        let old_active = self.active();
        let mut changed = false;
        changed |= self.on_v4_quote(q);
        if !old_active {
            return changed;
        }
        let sign = if self.position.direction == "up" {
            1.
        } else {
            -1.
        };
        let fill_price = self.position.fill_price;
        let risk = self.position.risk;
        let r = (q.last - fill_price) * sign / risk;
        changed |= r > self.peak_r;
        self.peak_r = self.peak_r.max(r);
        if self.followed_at.is_none() && r >= NO_FOLLOW_MFE_R {
            self.followed_at = Some(q.timestamp);
            changed = true;
        }
        let forced = [&self.flat_boundary, &self.pending_exit]
            .into_iter()
            .flatten()
            .filter(|(at, _)| q.timestamp >= *at)
            .min_by_key(|(at, _)| *at)
            .map(|(_, reason)| reason.as_str());
        let atr = self.atr_at(q.timestamp);
        let price = if sign > 0. { q.bid } else { q.ask };
        let can_fill = price.is_finite() && price >= q.lower && price <= q.upper;
        let make_fill = |reason: &str, peak_r: f64, lots: i32| {
            let realized_r = (price - fill_price) * sign / risk;
            Fill {
                at: q.timestamp,
                price,
                reason: reason.into(),
                realized_r,
                net_yuan: (realized_r * risk * self.multiplier
                    - self.fees.bound(fill_price, price, self.multiplier))
                    * lots as f64,
                giveback_r: (peak_r - realized_r).max(0.),
                atr_at: atr.map(|(at, _)| at),
                atr: atr.map(|(_, value)| value),
            }
        };
        if self.first_fill.is_none() {
            let stop_hit = (q.last - self.position.initial_stop_price) * sign <= 0.;
            if let Some(reason) = forced.or(stop_hit.then_some("stop")) {
                changed = true;
                if can_fill {
                    self.common_exit = Some(make_fill(reason, self.peak_r, 2));
                } else {
                    self.invalid = Some("unavailable_close_book".into());
                }
            } else if (q.last - self.position.target_price) * sign >= 0. {
                changed = true;
                if !can_fill {
                    self.invalid = Some("unavailable_close_book".into());
                    return true;
                }
                let reason =
                    if ((self.position.target_price - fill_price) * sign - risk).abs() <= 1e-6 {
                        p3::FIRST_1R
                    } else {
                        p3::FIRST_S1
                    };
                self.first_fill = Some(make_fill(reason, self.peak_r, 1));
                for runner in &mut self.runners {
                    runner.stop = align_protection(fill_price, sign, q.tick);
                    runner.peak_r = r;
                }
            }
            return changed;
        }
        let session = SessionCalendar::get(&self.position.instrument_id);
        let atr_value = self
            .usable_atr(q.timestamp, &session)
            .map_or(0., |(_, atr)| atr);
        let distances = [
            TRAIL_DISTANCE_R,
            TRAIL_DISTANCE_R.max(ATR_FACTOR * atr_value / risk),
        ];
        let runner_count = self.runner_count();
        for (runner, distance) in self
            .runners
            .iter_mut()
            .zip(distances)
            .take(runner_count)
            .filter(|(lane, _)| lane.fill.is_none())
        {
            let stop = p3::runner_stop(&self.position, q, self.peak_r, runner.stop, distance);
            changed |= r > runner.peak_r || stop != runner.stop;
            runner.peak_r = runner.peak_r.max(r);
            runner.stop = stop;
            let stop_hit = (q.last - runner.stop) * sign <= 0.;
            if let Some(reason) = forced.or_else(|| {
                stop_hit.then(|| protection_reason(true, fill_price, runner.stop, sign, q.tick))
            }) {
                changed = true;
                if can_fill {
                    runner.fill = Some(make_fill(reason, runner.peak_r, 1));
                } else {
                    self.invalid = Some("unavailable_close_book".into());
                    break;
                }
            }
        }
        changed
    }

    fn on_v4_quote(&mut self, quote: &ExecutionQuote) -> bool {
        let position = &self.position;
        let sign = if position.direction == "up" { 1. } else { -1. };
        let entry = position.fill_price;
        let risk = position.risk;
        let target = position.target_price;
        let r = (quote.last - entry) * sign / risk;
        let time_exit_at = self.time_exit_at.or_else(|| {
            // Older saved observations only kept the most recent completed bar.
            (self.bars_held >= TIME_HORIZON_BARS)
                .then_some(self.last_bar_at)
                .flatten()
        });
        let forced = [
            self.flat_boundary
                .as_ref()
                .map(|(at, reason)| (*at, reason.as_str())),
            time_exit_at.map(|at| (at, "time_exit")),
        ]
        .into_iter()
        .flatten()
        .filter(|(at, _)| quote.timestamp >= *at)
        .min_by_key(|(at, _)| *at)
        .map(|(_, reason)| reason);
        let Some(lane) = self
            .v4_exits
            .as_mut()
            .filter(|shadows| shadows.invalid.is_none())
            .and_then(|shadows| shadows.continuation.as_mut())
            .filter(|lane| lane.active() && quote.timestamp >= lane.triggered_at)
        else {
            return false;
        };
        let old_peak = lane.peak_r;
        let old_stop = lane.stop;
        let was_aligned = lane.stop_aligned;
        lane.peak_r = lane.peak_r.max(r);
        let new_trailing_peak = lane.kind == V4ExitKind::S1Lock
            && lane.peak_r >= V4_S1_TRAIL_START_R
            && lane.peak_r > old_peak;
        if !lane.stop_aligned || new_trailing_peak {
            let protection_r = match lane.kind {
                V4ExitKind::S1Lock => {
                    let lock_r = V4_S1_LOCK_FRACTION * (target - entry) * sign / risk;
                    if lane.peak_r >= V4_S1_TRAIL_START_R {
                        lock_r.max(lane.peak_r - V4_S1_TRAIL_DISTANCE_R)
                    } else {
                        lock_r
                    }
                }
                V4ExitKind::SoftNoFollow => V4_SOFT_NO_FOLLOW_STOP_R,
            };
            let candidate =
                align_v4_protection(entry + sign * risk * protection_r, sign, quote.tick);
            if !lane.stop_aligned || (candidate - lane.stop) * sign > 0. {
                lane.stop = candidate;
            }
            lane.stop_aligned = true;
        }
        let stop_hit = (quote.last - lane.stop) * sign <= quote.tick * 1e-8;
        let target_hit = (quote.last - target) * sign >= 0.;
        let reason = forced.or_else(|| match lane.kind {
            V4ExitKind::S1Lock => stop_hit.then_some("s1_lock_stop"),
            V4ExitKind::SoftNoFollow => stop_hit
                .then_some("soft_no_follow_stop")
                .or_else(|| target_hit.then_some("fixed_target")),
        });
        let Some(reason) = reason else {
            return lane.peak_r != old_peak || lane.stop != old_stop || !was_aligned;
        };
        let price = if sign > 0. { quote.bid } else { quote.ask };
        if !price.is_finite() || !(quote.lower..=quote.upper).contains(&price) {
            lane.invalid = Some("unavailable_close_book".into());
            return true;
        }
        let realized_r = (price - entry) * sign / risk;
        lane.fill = Some(Fill {
            at: quote.timestamp,
            price,
            reason: reason.into(),
            realized_r,
            net_yuan: (price - entry) * sign * self.multiplier
                - self.fees.bound(entry, price, self.multiplier),
            giveback_r: (lane.peak_r - realized_r).max(0.),
            atr_at: None,
            atr: None,
        });
        true
    }
}

fn align_v4_protection(price: f64, sign: f64, tick: f64) -> f64 {
    let units = price / tick;
    let nearest = units.round();
    if (units - nearest).abs() <= units.abs().max(1.) * 4. * f64::EPSILON {
        nearest * tick
    } else {
        align_protection(price, sign, tick)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> i64 {
        candidates::parse_time(value).unwrap()
    }

    fn continuation(kind: V4ExitKind) -> Pair {
        let previous = at("2026-10-20 10:00:00");
        let started = at("2026-10-16 10:00:00");
        let position = serde_json::from_value(json!({
            "id": "p3", "condition_order_id": "p3", "symbol": "PB0",
            "instrument_id": "pb2611", "direction": "up", "tier": "small",
            "fill_price": 134.14, "initial_stop_price": 124.14, "target_price": 156.14,
            "risk": 10., "volume": 1, "open_ts": candidates::label(started),
            "bars_held": 59, "max_mfe_r": 0., "max_mae_r": 0., "trailing_grade": 0,
            "current_stop_price": 124.14, "lot1_closed": false, "is_closed": false
        }))
        .unwrap();
        let runner = Runner {
            stop: 124.14,
            fill: None,
            peak_r: 0.,
        };
        Pair {
            position,
            market_symbol: "SHFE.pb2611".into(),
            registered_at: started,
            opened_at: started,
            fees: Fees {
                open: None,
                close_today: None,
                close_yesterday: None,
                roundtrip_fixed_yuan_per_lot: Some(0.),
            },
            multiplier: 1.,
            peak_r: 0.,
            followed_at: None,
            last_quote_at: Some(previous),
            last_bar_at: Some(previous),
            bars_held: 59,
            time_exit_at: None,
            atr: None,
            recent_atr: BTreeMap::new(),
            flat_boundary: None,
            pending_exit: None,
            first_fill: None,
            common_exit: None,
            runners: [runner.clone(), runner],
            invalid: None,
            interventions: BTreeMap::new(),
            v4: Some(V4Sample {
                s1_r: 2.2,
                far_s1: true,
                two_lot_eligible: Some(false),
            }),
            v4_exits: Some(V4ExitShadows {
                min_net_rr: 1.,
                baseline_closed: true,
                invalid: None,
                continuation: Some(V4Continuation {
                    kind,
                    triggered_at: previous,
                    stop: 128.14,
                    stop_aligned: false,
                    peak_r: 0.,
                    fill: None,
                    invalid: None,
                }),
            }),
            waiting_quotes: VecDeque::new(),
            history_invalid: false,
        }
    }

    fn quote(timestamp: i64, last: f64) -> ExecutionQuote {
        ExecutionQuote {
            instrument_id: "pb2611".into(),
            exchange_id: "SHFE".into(),
            underlying_symbol: "PB0".into(),
            last,
            bid: last - 0.02,
            ask: last + 0.02,
            tick: 0.02,
            lower: 100.,
            upper: 200.,
            timestamp,
        }
    }

    fn bar(timestamp: i64) -> Kline {
        Kline {
            datetime: candidates::label(timestamp),
            open: 132.,
            high: 134.,
            low: 131.,
            close: 133.,
            volume: 1.,
            hold: 1.,
        }
    }

    #[test]
    fn repeated_v4_quotes_keep_fractional_tick_stops_stable() {
        let timestamp = at("2026-10-20 10:01:00");
        let mut pair = continuation(V4ExitKind::SoftNoFollow);
        pair.observe_quote(&quote(timestamp, 129.), timestamp);
        pair.observe_quote(&quote(timestamp + 1, 129.), timestamp + 1);
        assert!((pair.v4_continuation().unwrap().stop - 128.14).abs() < 1e-9);
        pair.observe_quote(&quote(timestamp + 2, 128.16), timestamp + 2);
        assert!(pair.v4_continuation().is_some());
        pair.observe_quote(&quote(timestamp + 3, 128.14), timestamp + 3);
        assert_eq!(
            pair.v4_exits
                .unwrap()
                .continuation
                .unwrap()
                .fill
                .unwrap()
                .reason,
            "soft_no_follow_stop"
        );
        assert!((align_v4_protection(512.06, -1., 0.02) - 512.06).abs() < 1e-9);
    }

    #[test]
    fn delayed_sixtieth_bar_uses_first_waiting_quote_and_a_missing_bar_cannot_be_skipped() {
        let due = at("2026-10-20 10:15:00");
        let mut pair = continuation(V4ExitKind::SoftNoFollow);
        pair.observe_quote(&quote(due + 1, 132.), due + 1);
        pair.observe_quote(&quote(due + 6, 134.), due + 6);
        assert_eq!(pair.waiting_quotes.len(), 2);
        let mut missing = pair.clone();
        missing.on_bars(&[bar(due + 2 * BAR)], due + 2 * BAR + 10);
        assert_eq!(missing.bars_held, 59);
        assert_eq!(
            missing
                .v4_exits
                .unwrap()
                .continuation
                .unwrap()
                .invalid
                .as_deref(),
            Some("bar_gap")
        );

        pair.on_bars(&[bar(due)], due + 7);
        let fill = pair.v4_exits.unwrap().continuation.unwrap().fill.unwrap();
        assert_eq!(pair.time_exit_at, Some(due));
        assert_eq!((fill.at, fill.reason.as_str()), (due + 1, "time_exit"));
        assert!((fill.price - 131.98).abs() < 1e-9);
    }

    #[test]
    fn delayed_atr_replays_the_activation_and_both_runner_prices_in_order() {
        let timestamp = at("2026-10-20 10:00:01");
        let mut pair = continuation(V4ExitKind::SoftNoFollow);
        pair.v4 = None;
        pair.v4_exits = None;
        pair.bars_held = 10;
        pair.first_fill = Some(Fill {
            at: timestamp - 60,
            price: 144.14,
            reason: "target".into(),
            realized_r: 1.,
            net_yuan: 10.,
            giveback_r: 0.,
            atr_at: None,
            atr: None,
        });
        for runner in &mut pair.runners {
            runner.stop = pair.position.fill_price;
        }
        pair.observe_quote(&quote(timestamp, 151.14), timestamp);
        pair.observe_quote(&quote(timestamp + 2, 143.), timestamp + 2);
        assert_eq!(pair.waiting_quotes.len(), 2);
        assert!(pair.invalid.is_none());

        let session = SessionCalendar::get("pb2611");
        let mut bars: Vec<_> = (0..192)
            .map(|offset| timestamp - 1 - offset * BAR)
            .filter(|end| is_session_bar(&session, *end))
            .take(ATR_PERIOD + 1)
            .map(|end| Kline {
                high: 137.,
                ..bar(end)
            })
            .collect();
        bars.reverse();
        pair.on_bars(&bars, timestamp + 5);
        let first = pair.runners[0].fill.as_ref().unwrap();
        assert_eq!(first.at, timestamp + 2);
        assert!(first.atr_at.is_some_and(|at| at <= first.at));
        assert!(pair.runners[1].fill.is_none());
        pair.observe_quote(&quote(timestamp + 6, 138.), timestamp + 6);
        assert!(pair.delta().unwrap() < 0.);
    }

    #[test]
    fn out_of_strategy_closes_do_not_count_untriggered_lanes_as_unverified() {
        let mut totals = V4ExitTotals::default();
        let shadows = V4ExitShadows {
            min_net_rr: 1.,
            baseline_closed: true,
            invalid: None,
            continuation: None,
        };
        let result = totals.record(&shadows, V4ExitKind::S1Lock, None, false, true);
        assert_eq!(result["status"], "excluded");
        assert_eq!(totals.excluded, 1);
        assert_eq!(totals.unavailable, 0);
        assert_eq!(totals.triggered, 0);
    }
}
