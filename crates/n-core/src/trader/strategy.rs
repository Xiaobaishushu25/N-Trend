//! Broker-independent, statically registered strategy extension points.
use super::{model::ExecutionQuote, ExecutionConfig, ManagedPosition, PositionTier};
use anyhow::{ensure, Result};
use super::signals::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, RwLock},
};

/// Strategy-owned settings retained at their original JSON keys for persisted
/// revisions, comparison runs and older clients.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyOptions {
    #[serde(default)]
    pub min_entry_risk_ticks: u32,
}

pub const N_STRATEGY: &str = "n_pattern";
pub const N_VERSION: &str = "1";

/// Measure the side of the signal candle that defines the native S1 target.
pub fn s1_target_wick_ratio(
    bar: &crate::analyze::model::Bar,
    direction: &str,
    s1_price: f64,
) -> Option<f64> {
    let body_low = bar.open.min(bar.close);
    let body_high = bar.open.max(bar.close);
    let range = bar.high - bar.low;
    if ![bar.open, bar.high, bar.low, bar.close, s1_price, range]
        .into_iter()
        .all(f64::is_finite)
        || range <= 0.0
        || body_low < bar.low
        || body_high > bar.high
    {
        return None;
    }
    let wick = match direction {
        "up" if (bar.high - s1_price).abs() <= 1e-6 => bar.high - body_high,
        "down" if (bar.low - s1_price).abs() <= 1e-6 => body_low - bar.low,
        _ => return None,
    };
    Some(wick / range)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TradeOrigin {
    pub account_id: String,
    pub instance_id: String,
    pub strategy_id: String,
    pub strategy_version: String,
    pub signal_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyDefinition {
    pub strategy_id: String,
    pub code_version: String,
    pub revision: String,
    pub exit_policy: String,
    pub sizing_policy: String,
    #[serde(default)]
    pub parameters: Value,
}
impl StrategyDefinition {
    pub fn is_p4_v5(&self) -> bool {
        self.strategy_id == super::candidates::p4::ID && self.code_version == super::candidates::p4::V5
    }

    pub fn uses_n_entry(&self) -> bool {
        self.strategy_id == N_STRATEGY || self.is_p4_v5()
    }

    pub fn uses_v3_clean(&self) -> bool {
        self.strategy_id == super::candidates::p4::ID && !self.is_p4_v5()
    }

    pub fn accepts_symbol(&self, symbol: &str) -> bool {
        !self.is_p4_v5() || crate::storage::energy_regime::BASKET.contains(&symbol)
    }
}
impl Default for StrategyDefinition {
    fn default() -> Self {
        Self {
            strategy_id: N_STRATEGY.into(),
            code_version: N_VERSION.into(),
            revision: "1".into(),
            exit_policy: "n_exit_v1".into(),
            sizing_policy: "n_score_v1".into(),
            parameters: Value::Null,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Long,
    Short,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryTrigger {
    Immediate,
    Breakout { price: f64 },
}

/// No N-pattern fields are required here. Evidence belongs to the strategy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryPlan {
    pub signal_id: String,
    pub symbol: String,
    pub instrument_id: String,
    pub direction: Direction,
    pub reference_price: f64,
    pub trigger: EntryTrigger,
    pub stop_price: Option<f64>,
    pub target_price: Option<f64>,
    pub risk_per_unit: f64,
    pub requested_volume: i32,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub reason: String,
    #[serde(default)]
    pub evidence: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TradeIntent {
    Open(EntryPlan),
    Close {
        position_id: String,
        direction: Direction,
        volume: Option<i32>,
        reason: String,
    },
    CancelEntry {
        condition_id: String,
        reason: String,
    },
    Protect {
        position_id: String,
        stop_price: f64,
    },
}

#[derive(Debug, Clone)]
pub enum StrategyEvent {
    History5m {
        symbol: String,
        bars: Vec<crate::fetch::kline::Kline>,
        rollovers: Vec<crate::derive::rollover::RolloverRecord>,
        timestamp: i64,
    },
    Signal {
        source: String,
        payload: Value,
    },
    Quote(ExecutionQuote),
    BarClosed {
        symbol: String,
        timeframe: String,
        timestamp: String,
        high: f64,
        low: f64,
        close: f64,
    },
    ContractBarsClosed {
        symbol: String,
        bars: Vec<crate::fetch::kline::Kline>,
        received_at: i64,
    },
    Timer {
        timestamp: i64,
    },
    ExecutionUpdate(Value),
}

pub struct StrategyContext<'a> {
    pub instance_id: &'a str,
    pub positions: &'a [ManagedPosition],
    pub orders: &'a [super::execution::ExecutionOrder],
    pub conditions: &'a [super::execution::ConditionOrder],
    pub account: Option<&'a super::model::TraderAccount>,
    pub quotes: &'a std::collections::HashMap<String, ExecutionQuote>,
    pub config: &'a ExecutionConfig,
    /// Old versions may manage positions but cannot create new entries.
    pub allow_entries: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketSubscription {
    pub symbol: String,
    pub timeframe: Option<String>,
}

/// Optional execution requirements; legacy and external strategies keep their defaults.
#[derive(Debug, Clone, Copy, Default)]
pub struct EntryConstraints {
    pub one_per_symbol: bool,
    pub next_quote: bool,
    pub terminal_rejections: bool,
    pub complete_15m: bool,
    /// Pins `ExecutionConfig::order_wait_seconds`: the cancel-retry and exit
    /// reprice cadence. Entry holding time is `entry_wait_seconds` and is not
    /// constrained per strategy.
    pub cancel_retry_seconds: Option<u64>,
}
pub enum EntryDecision {
    Allow,
    Wait(String),
    Reject(String),
}

pub struct EntryPortfolio<'a> {
    pub conditions: &'a std::collections::HashMap<String, super::execution::ConditionOrder>,
    pub positions: &'a std::collections::HashMap<String, ManagedPosition>,
    pub orders: &'a std::collections::HashMap<String, super::execution::ExecutionOrder>,
    pub history: &'a [super::execution::TradeRecord],
    pub state: &'a Value,
}

/// Fields a callback may update. Market callbacks need their live clocks, not
/// a copy of the accumulated signal/evidence archive. Unlisted fields remain
/// untouched; custom strategies retain the full-state contract by default.
#[derive(Clone, Copy, Default)]
pub enum EventStateScope {
    #[default]
    Full,
    Fields(&'static [&'static str]),
}
impl EventStateScope {
    pub(crate) fn select(self, state: &Value) -> Value {
        match self {
            Self::Full => state.clone(),
            Self::Fields(fields) => Value::Object(
                fields
                    .iter()
                    .filter_map(|key| state.get(*key).map(|v| ((*key).to_owned(), v.clone())))
                    .collect(),
            ),
        }
    }
    pub(crate) fn unchanged(self, old: &Value, new: &Value) -> bool {
        match self {
            Self::Full => old == new,
            Self::Fields(fields) => fields.iter().all(|key| old.get(*key) == new.get(*key)),
        }
    }
    pub(crate) fn apply(self, saved: &mut Value, mut update: Value) {
        match self {
            Self::Full => *saved = update,
            Self::Fields(fields) => {
                if !saved.is_object() {
                    *saved = Value::Object(Default::default());
                }
                for key in fields {
                    if let Some(value) = update.as_object_mut().and_then(|o| o.remove(*key)) {
                        saved[*key] = value;
                    } else {
                        saved.as_object_mut().unwrap().remove(*key);
                    }
                }
            }
        }
    }
}

pub trait Strategy: Send + Sync {
    fn signal_policy(&self) -> SignalPolicy {
        SignalPolicy::default()
    }
    fn on_signals(
        &self,
        batch: SignalBatch<'_>,
        ctx: &SignalContext<'_>,
        state: &mut Value,
    ) -> Result<SignalDecision> {
        let mut result = SignalDecision::default();
        if let Some(event) = pattern_event(batch, ctx) {
            if self.handles_event(&event) {
                result.intents = self.on_event(&event, &ctx.account, state)?;
            }
        }
        Ok(result)
    }
    fn uses_history(&self) -> bool {
        false
    }
    fn check_portfolio(
        &self,
        _plan: &EntryPlan,
        _portfolio: &EntryPortfolio<'_>,
        _now: i64,
    ) -> EntryDecision {
        EntryDecision::Allow
    }
    /// Final strategy decision using the exact revision saved with this order.
    fn check_submission(
        &self,
        frozen: &FrozenPlan,
        quote: &ExecutionQuote,
        price: f64,
        now: i64,
    ) -> EntryDecision {
        self.check_entry(&frozen.plan, quote, price, now)
    }
    fn entry_constraints(&self) -> EntryConstraints {
        EntryConstraints::default()
    }
    /// Executed against the proposed limit before any broker submission.
    fn check_entry(
        &self,
        _plan: &EntryPlan,
        _quote: &ExecutionQuote,
        _fill: f64,
        _now: i64,
    ) -> EntryDecision {
        EntryDecision::Allow
    }
    fn subscriptions(&self) -> Vec<MarketSubscription> {
        vec![]
    }
    fn handles_event(&self, _event: &StrategyEvent) -> bool {
        true
    }
    /// Opt in only if the timer needs the same active positions, unsettled
    /// orders and associated conditions as a quote. Archives remain available
    /// by default, including to third-party implementations.
    fn timer_uses_live_context(&self) -> bool {
        false
    }
    fn event_state_scope(&self, _event: &StrategyEvent) -> EventStateScope {
        EventStateScope::Full
    }
    /// State is JSON, persisted by the executor after processing each event.
    fn on_event(
        &self,
        event: &StrategyEvent,
        context: &StrategyContext<'_>,
        state: &mut Value,
    ) -> Result<Vec<TradeIntent>>;
}
pub trait SizingPolicy: Send + Sync {
    /// Zero is a normal terminal rejection; a negative result is a policy error.
    fn volume(&self, plan: &EntryPlan, config: &ExecutionConfig, parameters: &Value)
        -> Result<i32>;

    /// Recheck the total approved entry quantity at the actual proposed limit.
    /// Filled entry notional remains included even after a partial exit. The
    /// executor only reduces the original approval; it never adds to it.
    fn volume_at_price(
        &self,
        _plan: &EntryPlan,
        _config: &ExecutionConfig,
        _parameters: &Value,
        context: &SizingContext<'_>,
    ) -> Result<i32> {
        Ok(context.approved_volume)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizingPhase {
    ProposedOrder,
    ConfirmedFill,
}
pub struct SizingContext<'a> {
    pub phase: SizingPhase,
    pub quote: Option<&'a ExecutionQuote>,
    pub contract_multiplier: f64,
    /// Limit price for ProposedOrder, actual entry average for ConfirmedFill.
    pub proposed_price: f64,
    pub approved_volume: i32,
    pub filled_volume: i32,
    /// Sum(entry fill price * lots), before the contract point value or fees.
    pub filled_notional: f64,
}
pub struct ExitUpdate {
    pub stop: f64,
    pub close: Option<(String, Option<i32>)>,
}
pub struct PartialExitUpdate {
    pub stop: f64,
    pub first_target_completed: bool,
}
#[derive(Clone, Copy)]
pub enum S1Filter {
    Disabled,
    LargeSplit,
    Fixed,
    AboveRisk,
}
impl S1Filter {
    pub(super) fn applies(
        self,
        d: &StrategyDefinition,
        tier: PositionTier,
        lots: i32,
        distance: f64,
        risk: f64,
    ) -> bool {
        match self {
            Self::Disabled => false,
            Self::LargeSplit => {
                matches!(
                    d.strategy_id.as_str(),
                    N_STRATEGY | super::candidates::p4::ID
                ) && tier == PositionTier::Large
                    && lots >= 2
                    && distance > risk + 1e-6
            }
            Self::Fixed => true,
            Self::AboveRisk => distance > risk + 1e-6,
        }
    }
}
pub trait ExitPolicy: Send + Sync {
    fn needs_contract_history(&self, _: &ManagedPosition, _: &Value) -> bool {
        false
    }
    fn s1_filter(&self) -> S1Filter {
        S1Filter::Disabled
    }
    fn history_rule(&self) -> Option<HistoryRule> {
        None
    }
    fn profit_locked(&self, _: &ManagedPosition, _: f64, _: &Value) -> bool {
        false
    }
    fn manages_initial_stop(&self) -> bool {
        false
    }
    fn crossed_reason(
        &self,
        _: &ManagedPosition,
        _: &ExecutionQuote,
        _: &Value,
        _: &Value,
    ) -> Option<&'static str> {
        None
    }
    /// Called only after a confirmed fill. Pending conditions retain their original target.
    fn target_on_fill(&self, _position: &ManagedPosition, _plan: &EntryPlan) -> Option<f64> {
        None
    }
    fn on_quote(
        &self,
        position: &ManagedPosition,
        quote: &ExecutionQuote,
        parameters: &Value,
    ) -> ExitUpdate;
    fn on_bar(&self, _position: &ManagedPosition, _parameters: &Value) -> Option<String> {
        None
    }
    /// Called once after a partial exit task has actually filled and every
    /// associated close order has settled. The executor persists this transition.
    fn on_partial_close(
        &self,
        position: &ManagedPosition,
        _reason: &str,
        _filled_volume: i32,
        _parameters: &Value,
        _quote: Option<&ExecutionQuote>,
    ) -> PartialExitUpdate {
        PartialExitUpdate {
            stop: position.current_stop_price,
            first_target_completed: position.lot1_closed,
        }
    }
}

type StrategyFactory = Arc<dyn Fn(&Value) -> Result<Box<dyn Strategy>> + Send + Sync>;
type StrategyCacheKey = (String, String, String);
type ValidatedCacheKey = (String, String, String, String, String);

const MAX_REGISTRY_CACHE_ENTRIES: usize = 256;
const MAX_VARIANTS_PER_REVISION: usize = 4;

struct SharedStrategy(Arc<dyn Strategy>);

impl Strategy for SharedStrategy {
    fn signal_policy(&self) -> SignalPolicy {
        self.0.signal_policy()
    }
    fn on_signals(
        &self,
        batch: SignalBatch<'_>,
        ctx: &SignalContext<'_>,
        state: &mut Value,
    ) -> Result<SignalDecision> {
        self.0.on_signals(batch, ctx, state)
    }
    fn uses_history(&self) -> bool {
        self.0.uses_history()
    }
    fn check_portfolio(
        &self,
        plan: &EntryPlan,
        portfolio: &EntryPortfolio<'_>,
        now: i64,
    ) -> EntryDecision {
        self.0.check_portfolio(plan, portfolio, now)
    }
    fn check_submission(
        &self,
        frozen: &FrozenPlan,
        quote: &ExecutionQuote,
        price: f64,
        now: i64,
    ) -> EntryDecision {
        self.0.check_submission(frozen, quote, price, now)
    }
    fn entry_constraints(&self) -> EntryConstraints {
        self.0.entry_constraints()
    }
    fn check_entry(
        &self,
        plan: &EntryPlan,
        q: &ExecutionQuote,
        proposed_fill: f64,
        now: i64,
    ) -> EntryDecision {
        self.0.check_entry(plan, q, proposed_fill, now)
    }
    fn handles_event(&self, event: &StrategyEvent) -> bool {
        self.0.handles_event(event)
    }
    fn timer_uses_live_context(&self) -> bool {
        self.0.timer_uses_live_context()
    }
    fn event_state_scope(&self, event: &StrategyEvent) -> EventStateScope {
        self.0.event_state_scope(event)
    }
    fn subscriptions(&self) -> Vec<MarketSubscription> {
        self.0.subscriptions()
    }
    fn on_event(
        &self,
        event: &StrategyEvent,
        context: &StrategyContext<'_>,
        state: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        self.0.on_event(event, context, state)
    }
}

pub struct StrategyRegistry {
    strategies: BTreeMap<(String, String), StrategyFactory>,
    exits: BTreeMap<String, Arc<dyn ExitPolicy>>,
    sizing: BTreeMap<String, Arc<dyn SizingPolicy>>,
    strategy_cache: Arc<RwLock<HashMap<StrategyCacheKey, Vec<(Value, Arc<dyn Strategy>)>>>>,
    validated_cache: Arc<RwLock<HashMap<ValidatedCacheKey, Vec<Value>>>>,
}
impl Clone for StrategyRegistry {
    fn clone(&self) -> Self {
        // Factory maps are mutable during registry construction. Sharing the
        // cache across clones would allow a re-registration in one clone to
        // serve the wrong strategy implementation from another clone.
        Self {
            strategies: self.strategies.clone(),
            exits: self.exits.clone(),
            sizing: self.sizing.clone(),
            strategy_cache: Arc::new(RwLock::new(HashMap::new())),
            validated_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}
impl Default for StrategyRegistry {
    fn default() -> Self {
        let mut r = Self {
            strategies: BTreeMap::new(),
            exits: BTreeMap::new(),
            sizing: BTreeMap::new(),
            strategy_cache: Arc::new(RwLock::new(HashMap::new())),
            validated_cache: Arc::new(RwLock::new(HashMap::new())),
        };
        r.register_strategy(N_STRATEGY, N_VERSION, |_| {
            Ok(Box::new(NPatternStrategy { energy_only: false }))
        });
        r.register_exit("n_exit_v1", Arc::new(NExitPolicy));
        r.register_exit("protect_only_v1", Arc::new(ProtectOnly));
        r.register_sizing("n_score_v1", Arc::new(NScoreSizing));
        r.register_sizing("fixed_v1", Arc::new(FixedSizing));
        super::candidates::register(&mut r);
        super::candidates::p3::register(&mut r);
        super::candidates::p4::register(&mut r);
        super::b5::register(&mut r);
        super::t181::register(&mut r);
        r
    }
}
impl StrategyRegistry {
    fn clear_caches(&self) {
        if let Ok(mut cache) = self.strategy_cache.write() {
            cache.clear();
        }
        if let Ok(mut cache) = self.validated_cache.write() {
            cache.clear();
        }
    }
    pub fn register_strategy(
        &mut self,
        id: &str,
        version: &str,
        factory: impl Fn(&Value) -> Result<Box<dyn Strategy>> + Send + Sync + 'static,
    ) {
        self.strategies
            .insert((id.into(), version.into()), Arc::new(factory));
        self.clear_caches();
    }
    pub fn register_exit(&mut self, id: &str, policy: Arc<dyn ExitPolicy>) {
        self.exits.insert(id.into(), policy);
        self.clear_caches();
    }
    pub fn register_sizing(&mut self, id: &str, policy: Arc<dyn SizingPolicy>) {
        self.sizing.insert(id.into(), policy);
        self.clear_caches();
    }
    /// Return a cached shared strategy instance to avoid repeated parameter JSON parsing on hot quote paths.
    pub fn shared_strategy(&self, d: &StrategyDefinition) -> Result<Arc<dyn Strategy>> {
        let key = (
            d.strategy_id.clone(),
            d.code_version.clone(),
            d.revision.clone(),
        );
        if let Ok(cache) = self.strategy_cache.read() {
            if let Some(variants) = cache.get(&key) {
                if let Some((_, found)) =
                    variants.iter().find(|(params, _)| *params == d.parameters)
                {
                    return Ok(found.clone());
                }
            }
        }
        let built: Arc<dyn Strategy> = Arc::from(self
            .strategies
            .get(&(d.strategy_id.clone(), d.code_version.clone()))
            .ok_or_else(|| {
                anyhow::anyhow!("未注册策略版本 {}:{}", d.strategy_id, d.code_version)
            })?(&d.parameters)?);
        if let Ok(mut cache) = self.strategy_cache.write() {
            if cache.len() >= MAX_REGISTRY_CACHE_ENTRIES {
                cache.clear();
            }
            let variants = cache.entry(key).or_default();
            if !variants.iter().any(|(params, _)| *params == d.parameters) {
                if variants.len() >= MAX_VARIANTS_PER_REVISION {
                    variants.remove(0);
                }
                variants.push((d.parameters.clone(), built.clone()));
            }
        }
        Ok(built)
    }
    pub fn strategy(&self, d: &StrategyDefinition) -> Result<Box<dyn Strategy>> {
        Ok(Box::new(SharedStrategy(self.shared_strategy(d)?)))
    }
    pub fn exit(&self, id: &str) -> Result<&dyn ExitPolicy> {
        self.exits
            .get(id)
            .map(|p| p.as_ref())
            .ok_or_else(|| anyhow::anyhow!("未注册退出模块 {id}"))
    }
    pub fn sizing(&self, id: &str) -> Result<&dyn SizingPolicy> {
        self.sizing
            .get(id)
            .map(|p| p.as_ref())
            .ok_or_else(|| anyhow::anyhow!("未注册仓位模块 {id}"))
    }
    pub fn validate(&self, d: &StrategyDefinition) -> Result<()> {
        ensure!(!d.revision.is_empty(), "策略参数版本不能为空");
        let key = (
            d.strategy_id.clone(),
            d.code_version.clone(),
            d.revision.clone(),
            d.exit_policy.clone(),
            d.sizing_policy.clone(),
        );
        if let Ok(cache) = self.validated_cache.read() {
            if let Some(variants) = cache.get(&key) {
                if variants.iter().any(|params| *params == d.parameters) {
                    return Ok(());
                }
            }
        }
        ensure!(
            self.shared_strategy(d)?.signal_policy().zone_lookback <= 64,
            "信号窗口超过上限"
        );
        self.exit(&d.exit_policy)?;
        self.sizing(&d.sizing_policy)?;
        super::candidates::validate_definition(d)?;
        super::candidates::p3::validate_definition(d)?;
        super::candidates::p4::validate_definition(d)?;
        super::b5::validate_definition(d)?;
        super::t181::validate(d)?;
        if let Ok(mut cache) = self.validated_cache.write() {
            if cache.len() >= MAX_REGISTRY_CACHE_ENTRIES {
                cache.clear();
            }
            let variants = cache.entry(key).or_default();
            if !variants.iter().any(|params| *params == d.parameters) {
                if variants.len() >= MAX_VARIANTS_PER_REVISION {
                    variants.remove(0);
                }
                variants.push(d.parameters.clone());
            }
        }
        Ok(())
    }
    pub fn catalog(&self) -> Value {
        let mut presets = super::candidates::presets()
            .as_array()
            .cloned()
            .unwrap_or_default();
        presets.push(super::t181::preset());
        presets.push(super::b5::preset());
        presets.push(super::candidates::p3::preset());
        presets.push(super::candidates::p4::preset());
        presets.push(super::candidates::p4::legacy_preset());
        serde_json::json!({"strategies":self.strategies.keys().map(|(id,v)|serde_json::json!({"id":id,"version":v})).collect::<Vec<_>>(),
            "exit_policies":self.exits.keys().collect::<Vec<_>>(), "sizing_policies":self.sizing.keys().collect::<Vec<_>>(),
            "presets":presets})
    }
}

pub(super) fn p4_high_alignment() -> Box<dyn Strategy> {
    Box::new(NPatternStrategy { energy_only: true })
}

struct NPatternStrategy {
    energy_only: bool,
}
impl Strategy for NPatternStrategy {
    fn check_submission(
        &self,
        frozen: &FrozenPlan,
        quote: &ExecutionQuote,
        price: f64,
        now: i64,
    ) -> EntryDecision {
        if !self.energy_only {
            let minimum = frozen.execution.strategy_options.min_entry_risk_ticks;
            let ticks = frozen.plan.risk_per_unit / quote.tick;
            if minimum > 0 && ticks + 1e-6 < f64::from(minimum) {
                return EntryDecision::Wait(format!(
                    "入场筛选：止损距离{ticks:.2} tick小于{minimum} tick，暂缓新开仓"
                ));
            }
        }
        self.check_entry(&frozen.plan, quote, price, now)
    }
    fn signal_policy(&self) -> SignalPolicy {
        let mut p = SignalPolicy {
            require_pattern_receipt: true,
            max_wait_bars: Some(crate::analyze::outcome::PENDING_BARS),
            compare_pattern: !self.energy_only,
            ..SignalPolicy::pattern()
        };
        if self.energy_only {
            p.pattern_filter = Some(|symbol, score| {
                score >= 2.5 && crate::storage::energy_regime::BASKET.contains(&symbol)
            });
            p.order_tier = Some(|_, lots| {
                ensure!(lots == 2, "P4 V5 高顺 B 仅允许两手计划");
                Ok(PositionTier::Large)
            });
            p.trigger_filter = Some(|bars, ts, order| {
                let bar = bars
                    .iter()
                    .find(|b| b.bar_end.as_str() < ts && b.snapshot.observed_at.as_str() < ts);
                let (reason, values) = crate::storage::energy_regime::entry_filter(
                    bar.map(Arc::as_ref),
                    ts,
                    &order.symbol,
                    &order.direction,
                );
                ("energy_v2", reason, values)
            });
        } else {
            p.order_tier = Some(|score, _| {
                Ok(if score >= 3.5 {
                    PositionTier::Large
                } else {
                    PositionTier::Small
                })
            });
        }
        p
    }
    fn handles_event(&self, event: &StrategyEvent) -> bool {
        matches!(event,StrategyEvent::Signal{source,..} if source==N_STRATEGY)
    }
    fn on_event(
        &self,
        event: &StrategyEvent,
        c: &StrategyContext<'_>,
        _: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        let StrategyEvent::Signal { source, payload: p } = event else {
            return Ok(vec![]);
        };
        if source != N_STRATEGY
            || !c.allow_entries
            || (self.energy_only
                && !crate::storage::energy_regime::BASKET
                    .contains(&p["symbol"].as_str().unwrap_or("")))
        {
            return Ok(vec![]);
        }
        let score = p["entry_score"].as_f64().unwrap_or(0.0);
        if score < 2.5 {
            return Ok(vec![]);
        }
        let direction = match p["direction"].as_str() {
            Some("up") => Direction::Long,
            Some("down") => Direction::Short,
            _ => return Ok(vec![]),
        };
        let entry = p["entry"].as_f64().unwrap_or(0.0);
        let stop = p["stop"].as_f64().unwrap_or(0.0);
        let risk = (entry - stop).abs();
        let sign = if direction == Direction::Long {
            1.0
        } else {
            -1.0
        };
        let target = p["target"].as_f64().unwrap_or(entry);
        let target = if (target - entry) * sign <= risk {
            entry + sign * risk
        } else {
            target
        };
        Ok(vec![TradeIntent::Open(EntryPlan {
            signal_id: p["id"]
                .as_i64()
                .map(|id| id.to_string())
                .unwrap_or_else(|| p["signal_id"].as_str().unwrap_or("").into()),
            symbol: p["symbol"].as_str().unwrap_or("").into(),
            instrument_id: p["instrument_id"].as_str().unwrap_or("").into(),
            direction,
            reference_price: entry,
            trigger: EntryTrigger::Breakout { price: entry },
            stop_price: Some(stop),
            target_price: Some(target),
            risk_per_unit: risk,
            requested_volume: if self.energy_only { 2 } else { 1 },
            created_at: p["created_at_epoch"]
                .as_i64()
                .unwrap_or_else(|| chrono::Utc::now().timestamp()),
            expires_at: None,
            reason: if (p["target"].as_f64().unwrap_or(entry) - entry) * sign <= risk {
                format!(
                    "目标空间<1R(S1:{:.1})，止盈预设1:1",
                    p["target"].as_f64().unwrap_or(entry)
                )
            } else {
                "等待实际合约触价".into()
            },
            evidence: p.clone(),
        })])
    }
}
struct NScoreSizing;
impl SizingPolicy for NScoreSizing {
    fn volume(&self, p: &EntryPlan, c: &ExecutionConfig, _: &Value) -> Result<i32> {
        let score = p.evidence["entry_score"].as_f64().unwrap_or(0.0);
        ensure!(score.is_finite() && score >= 2.5, "评分低于执行门槛");
        Ok(if score >= 3.5 {
            c.default_large_volume
        } else {
            c.default_small_volume
        }
        .max(1))
    }
}
struct FixedSizing;
impl SizingPolicy for FixedSizing {
    fn volume(&self, p: &EntryPlan, _: &ExecutionConfig, _: &Value) -> Result<i32> {
        ensure!(p.requested_volume >= 0, "手数不能为负");
        Ok(p.requested_volume)
    }
}
struct NExitPolicy;
impl ExitPolicy for NExitPolicy {
    fn s1_filter(&self) -> S1Filter {
        S1Filter::LargeSplit
    }
    fn on_partial_close(
        &self,
        p: &ManagedPosition,
        reason: &str,
        _: i32,
        _: &Value,
        _: Option<&ExecutionQuote>,
    ) -> PartialExitUpdate {
        let first = p.lot1_closed || (reason == "target_1r" && p.tier == PositionTier::Large);
        PartialExitUpdate {
            stop: if first {
                p.fill_price
            } else {
                p.current_stop_price
            },
            first_target_completed: first,
        }
    }
    fn on_quote(&self, p: &ManagedPosition, q: &ExecutionQuote, _: &Value) -> ExitUpdate {
        let u = super::policy::on_price(
            p.tier,
            p.fill_price,
            p.risk,
            if p.direction == "up" { 1.0 } else { -1.0 },
            q.last,
            p.target_price,
            p.current_stop_price,
            p.max_mfe_r,
            p.lot1_closed,
        );
        ExitUpdate {
            stop: u.stop,
            close: u
                .intent
                .map(|i| (i.reason.into(), if i.all { None } else { Some(1) })),
        }
    }
    fn on_bar(&self, p: &ManagedPosition, _: &Value) -> Option<String> {
        use crate::analyze::outcome::{NO_FOLLOW_BAR, NO_FOLLOW_MFE_R, TIME_HORIZON_BARS};
        if p.bars_held >= TIME_HORIZON_BARS {
            Some("time_exit".into())
        } else if p.bars_held == NO_FOLLOW_BAR && p.max_mfe_r < NO_FOLLOW_MFE_R {
            Some("no_follow".into())
        } else {
            None
        }
    }
}
struct ProtectOnly;
impl ExitPolicy for ProtectOnly {
    fn on_quote(&self, p: &ManagedPosition, q: &ExecutionQuote, _: &Value) -> ExitUpdate {
        let sign = if p.direction == "up" { 1.0 } else { -1.0 };
        ExitUpdate {
            stop: p.current_stop_price,
            close: (p.current_stop_price > 0.0 && (q.last - p.current_stop_price) * sign <= 0.0)
                .then(|| ("stop".into(), None)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenPlan {
    pub definition: StrategyDefinition,
    pub execution: ExecutionConfig,
    pub plan: EntryPlan,
}

impl PartialEq for FrozenPlan {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || (self.definition == other.definition
                && self.execution == other.execution
                && self.plan == other.plan)
    }
}
