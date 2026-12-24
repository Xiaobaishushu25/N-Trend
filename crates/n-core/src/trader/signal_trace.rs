//! 复盘信号 × 策略实例的只读轨迹。
//!
//! 交易实例的执行状态是每个实例一份 SQLite（条件、持仓、成交、决策各自是 JSON）。
//! 复盘详情如果按行逐次读取，会把「打开一个信号」放大成多次全量扫描。这里在
//! `InstanceManager` 内维护一个 45 秒的轻量索引：只保留 event_id 与展示所需字段，
//! 构建时只在状态锁内克隆 `Arc` 指针，过滤与解析都在锁外完成。
//!
//! 本模块不写任何交易库、不改交易规则；它只回答三个问题：
//! 1. 这个信号在该实例有没有开仓；
//! 2. 没开仓时，是条件/决策记录的哪一步拒绝的；
//! 3. 开仓后，成交、持仓、平仓的完整链路与盈亏。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{FixedOffset, NaiveDateTime, TimeZone};
use serde_json::{json, Value};

use n_protocol::review::{
    ReviewInstanceAggregate, ReviewInstanceBatchResponse, ReviewInstanceBrief, ReviewInstanceNode,
    ReviewInstanceOverviewResponse, ReviewInstanceSummaryResponse, ReviewInstanceTrace,
    ReviewSignalInstances, ReviewSummary, SignalRef,
};

use super::execution::{ConditionOrder, ConditionState, ManagedPosition, TradeRecord};
use super::instances::{InstanceManager, InstanceRuntime};
use super::strategy::StrategyDefinition;

const CACHE_TTL: Duration = Duration::from_secs(45);
const NOT_BEFORE_TTL: Duration = Duration::from_secs(60);
const SHANGHAI_OFFSET_SECS: i32 = 8 * 3600;
const MAX_TIMELINE_NODES: usize = 12;
const MAX_EVIDENCE_FIELDS: usize = 24;

/// 在状态锁内只克隆这些 `Arc`，锁外再过滤。
#[derive(Clone)]
pub(crate) struct SignalTraceSource {
    pub(crate) definition: StrategyDefinition,
    pub(crate) paused: bool,
    pub(crate) conditions: Arc<HashMap<String, ConditionOrder>>,
    pub(crate) positions: Arc<HashMap<String, ManagedPosition>>,
    pub(crate) history: Arc<Vec<TradeRecord>>,
    pub(crate) entry_decisions: Arc<HashMap<String, Value>>,
    pub(crate) strategy_states: Arc<HashMap<String, Value>>,
}

struct CacheEntry {
    built: Instant,
    conditions: usize,
    history: usize,
    paused: bool,
    index: Arc<SignalTraceIndex>,
}

/// 每个实例一份；由 `InstanceManager` 持有，随进程生命周期存在。
#[derive(Default)]
pub(crate) struct TraceCache {
    entries: StdMutex<HashMap<String, CacheEntry>>,
    building: tokio::sync::Mutex<()>,
    not_before: StdMutex<Option<(i64, Instant)>>,
}

impl TraceCache {
    fn cached(&self, key: &str, counts: (usize, usize, bool)) -> Option<Arc<SignalTraceIndex>> {
        let entries = self.entries.lock().ok()?;
        entries
            .get(key)
            .filter(|entry| {
                entry.built.elapsed() < CACHE_TTL
                    && entry.conditions == counts.0
                    && entry.history == counts.1
                    && entry.paused == counts.2
            })
            .map(|entry| entry.index.clone())
    }

    fn store(&self, key: &str, counts: (usize, usize, bool), index: Arc<SignalTraceIndex>) {
        if let Ok(mut entries) = self.entries.lock() {
            let previous = entries.insert(
                key.to_owned(),
                CacheEntry {
                    built: Instant::now(),
                    conditions: counts.0,
                    history: counts.1,
                    paused: counts.2,
                    index,
                },
            );
            drop(entries);
            drop(previous);
        }
    }

    pub(crate) fn evict_expired(&self) -> usize {
        let Ok(mut entries) = self.entries.lock() else {
            return 0;
        };
        let expired: Vec<_> = entries
            .extract_if(|_, entry| entry.built.elapsed() >= CACHE_TTL)
            .collect();
        // Destruction of large indexes must not block cache lookups.
        drop(entries);
        expired.len()
    }

    #[allow(dead_code)]
    pub(crate) fn clear(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
        if let Ok(mut cached) = self.not_before.lock() {
            *cached = None;
        }
    }

    async fn not_before(&self, manager: &InstanceManager) -> i64 {
        if let Ok(cached) = self.not_before.lock() {
            if let Some((value, at)) = *cached {
                if at.elapsed() < NOT_BEFORE_TTL {
                    return value;
                }
            }
        }
        let value = manager.execution_not_before().await;
        if let Ok(mut cached) = self.not_before.lock() {
            *cached = Some((value, Instant::now()));
        }
        value
    }
}

struct SignalTraceIndex {
    definition: StrategyDefinition,
    paused: bool,
    conditions: HashMap<i64, Vec<ConditionLite>>,
    trades: HashMap<i64, Vec<TradeLite>>,
    positions: HashMap<i64, Vec<PositionLite>>,
    decisions: HashMap<i64, Vec<Arc<DecisionLite>>>,
    decisions_by_key: HashMap<(String, String, String), Arc<DecisionLite>>,
    entry_decisions: HashMap<String, EntryDecisionLite>,
    condition_count: usize,
    history_count: usize,
}

#[derive(Clone, Default)]
struct ConditionLite {
    id: String,
    event_id: Option<i64>,
    state: String,
    note: String,
    plan_reason: String,
    created_at: i64,
    trigger_ts: Option<String>,
    bars_waited: usize,
    max_wait_bars: usize,
    entry: f64,
    stop: f64,
    target: f64,
    risk: f64,
    volume: i32,
    direction: String,
    tier: String,
    strategy_id: String,
    strategy_version: String,
    signal_id: String,
    // Expand the evidence object only for the detail endpoint.
    score: f64,
    entry_score: Option<f64>,
    tick_size: Option<f64>,
    multiplier: Option<f64>,
}

#[derive(Clone, Default)]
struct TradeLite {
    id: String,
    condition_id: String,
    open_ts: String,
    exit_ts: String,
    fill_price: f64,
    exit_price: f64,
    volume: i32,
    r_multiple: f64,
    pnl_points: f64,
    pnl_amount: f64,
    mfe_r: f64,
    mae_r: f64,
    bars_held: usize,
    exit_reason: String,
}

#[derive(Clone, Default)]
struct PositionLite {
    condition_id: String,
    open_ts: String,
    fill_price: f64,
    volume: i32,
    bars_held: usize,
    max_mfe_r: f64,
    max_mae_r: f64,
    current_stop: f64,
    lot1_closed: bool,
    is_closed: bool,
    exit_reason: Option<String>,
    exit_price: Option<f64>,
    pnl_points: Option<f64>,
    r_multiple: Option<f64>,
    trailing_grade: usize,
}

#[derive(Clone, Default)]
struct DecisionLite {
    event_id: Option<i64>,
    symbol: String,
    direction: String,
    warning_ts: String,
    reason: String,
    created_at: Option<i64>,
    evidence: BTreeMap<String, Value>,
}

#[derive(Clone, Default)]
struct EntryDecisionLite {
    reason: String,
    stage: String,
    at: Option<i64>,
    evidence: BTreeMap<String, Value>,
}

#[derive(Clone, Copy)]
struct InstanceMeta<'a> {
    id: &'a str,
    name: &'a str,
    created_at: i64,
}

struct Classification {
    status: &'static str,
    reason_code: String,
    reason_text: String,
    reason_source: &'static str,
    condition: Option<ConditionLite>,
    /// 代表性成交：同一信号里平仓时间最晚的一笔，仅用于展示开平时间、出场原因等。
    trade: Option<TradeLite>,
    /// 该信号的全部成交腿，按平仓时间升序。分批止盈/分批止损时一个信号会有多笔成交，
    /// 金额与 R 必须按腿合计；只取最后一笔会把先平掉的止盈腿丢掉。
    legs: Vec<TradeLite>,
    position: Option<PositionLite>,
    decision: Option<Arc<DecisionLite>>,
    entry_decision: Option<EntryDecisionLite>,
}

impl Classification {
    fn r_multiple(&self) -> Option<f64> {
        if !self.legs.is_empty() {
            return Some(self.legs.iter().map(|leg| leg.r_multiple).sum());
        }
        self.position
            .as_ref()
            .and_then(|position| position.r_multiple)
    }

    /// 按腿合计的成交金额；实盘盈亏口径与「实盘」页的累计一致。
    fn net_amount(&self, symbol: &str, direction: &str) -> Option<f64> {
        if self.legs.is_empty() {
            return None;
        }
        let total: f64 = self
            .legs
            .iter()
            .map(|leg| trade_pnl_amount(leg, self.condition.as_ref(), symbol, direction))
            .sum();
        total.is_finite().then_some(total)
    }
}

/// 单个信号的逐实例详情。`available=false` 表示服务端没有实例管理器。
pub(crate) async fn signal_trace(
    manager: &InstanceManager,
    cache: &TraceCache,
    signal: &SignalRef,
    refresh: bool,
) -> Result<ReviewSignalInstances> {
    let not_before = cache.not_before(manager).await;
    let runtimes = sorted_runtimes(manager).await;
    let mut instances = Vec::with_capacity(runtimes.len());
    for runtime in &runtimes {
        let index = index_for(cache, runtime, refresh).await?;
        let meta = InstanceMeta {
            id: &runtime.definition.id,
            name: &runtime.definition.name,
            created_at: runtime.definition.created_at,
        };
        instances.push(trace_one(&index, meta, signal, not_before));
    }
    Ok(ReviewSignalInstances {
        event_id: signal.event_id,
        warning_ts: signal.warning_ts.clone(),
        symbol: signal.symbol.clone(),
        direction: signal.direction.clone(),
        generated_at: now_shanghai(),
        available: !runtimes.is_empty(),
        instances,
    })
}

pub(crate) async fn signal_trace_batch(
    manager: &InstanceManager,
    cache: &TraceCache,
    signals: &[SignalRef],
    refresh: bool,
) -> Result<ReviewInstanceBatchResponse> {
    let not_before = cache.not_before(manager).await;
    let runtimes = sorted_runtimes(manager).await;
    let mut indexes = Vec::with_capacity(runtimes.len());
    for runtime in &runtimes {
        indexes.push((
            InstanceMeta {
                id: &runtime.definition.id,
                name: &runtime.definition.name,
                created_at: runtime.definition.created_at,
            },
            index_for(cache, runtime, refresh).await?,
        ));
    }
    let mut items: BTreeMap<i64, Vec<ReviewInstanceBrief>> = BTreeMap::new();
    for signal in signals {
        let mut briefs = Vec::with_capacity(indexes.len());
        for (meta, index) in &indexes {
            briefs.push(brief_one(index, *meta, signal, not_before));
        }
        items.insert(signal.event_id, briefs);
    }
    Ok(ReviewInstanceBatchResponse {
        generated_at: now_shanghai(),
        available: !runtimes.is_empty(),
        items,
    })
}

/// 任一实例已开仓或持仓的信号集合，供复盘「实例触发」筛选使用。
///
/// 只遍历实例进程内已缓存的轻量索引，不逐条读实例数据库；与徽标口径一致：
/// `opened`（成交或条件已成交）与 `holding`（未平仓持仓）都算已触发，
/// `conditional` / `rejected` / `expired` / `not_routed` 都不算。
pub(crate) async fn triggered_event_ids(
    manager: &InstanceManager,
    cache: &TraceCache,
    refresh: bool,
) -> Result<Vec<i64>> {
    triggered_event_ids_for(manager, cache, &[], false, refresh).await
}

/// 按指定实例集合过滤已开仓或持仓的信号集合（`instance_ids` 为空表示全部实例；`match_all` 为 true 时取交集）。
pub(crate) async fn triggered_event_ids_for(
    manager: &InstanceManager,
    cache: &TraceCache,
    instance_ids: &[String],
    match_all: bool,
    refresh: bool,
) -> Result<Vec<i64>> {
    let not_before = cache.not_before(manager).await;
    let runtimes = sorted_runtimes(manager).await;
    let selected: Vec<_> = if instance_ids.is_empty() {
        runtimes
    } else {
        runtimes
            .into_iter()
            .filter(|r| instance_ids.iter().any(|id| id == &r.definition.id))
            .collect()
    };
    if !instance_ids.is_empty() && match_all && selected.len() < instance_ids.len() {
        return Ok(Vec::new());
    }
    let mut result: Option<std::collections::BTreeSet<i64>> = None;
    for runtime in &selected {
        let index = index_for(cache, runtime, refresh).await?;
        let meta = InstanceMeta {
            id: &runtime.definition.id,
            name: &runtime.definition.name,
            created_at: runtime.definition.created_at,
        };
        let current = triggered_ids_in_index(&index, meta, not_before);
        result = Some(match result {
            None => current,
            Some(prev) if match_all => prev.intersection(&current).copied().collect(),
            Some(mut prev) => {
                prev.extend(current);
                prev
            }
        });
    }
    Ok(result.unwrap_or_default().into_iter().collect())
}

/// 单个实例内已开仓或持仓的信号集合。
fn triggered_ids_in_index(
    index: &SignalTraceIndex,
    meta: InstanceMeta<'_>,
    not_before: i64,
) -> std::collections::BTreeSet<i64> {
    // 候选集合：只要该实例的成交、持仓或条件记录里出现过就算候选。
    let candidates: std::collections::BTreeSet<i64> = index
        .trades
        .keys()
        .chain(index.positions.keys())
        .chain(index.conditions.keys())
        .copied()
        .collect();
    let mut ids = std::collections::BTreeSet::new();
    for event_id in candidates {
        let signal = SignalRef {
            event_id,
            symbol: String::new(),
            direction: String::new(),
            warning_ts: String::new(),
            entry_score: None,
        };
        let class = classify(index, meta, &signal, not_before);
        if matches!(class.status, "opened" | "holding") {
            ids.insert(event_id);
        }
    }
    ids
}

pub(crate) async fn signal_trace_summary(
    manager: &InstanceManager,
    cache: &TraceCache,
    signals: &[SignalRef],
    refresh: bool,
) -> Result<ReviewInstanceSummaryResponse> {
    let not_before = cache.not_before(manager).await;
    let runtimes = sorted_runtimes(manager).await;
    let mut instances = Vec::with_capacity(runtimes.len());
    for runtime in &runtimes {
        let index = index_for(cache, runtime, refresh).await?;
        let meta = InstanceMeta {
            id: &runtime.definition.id,
            name: &runtime.definition.name,
            created_at: runtime.definition.created_at,
        };
        instances.push(summarize(&index, meta, signals, not_before));
    }
    Ok(ReviewInstanceSummaryResponse {
        generated_at: now_shanghai(),
        available: !runtimes.is_empty(),
        total_signals: signals.len(),
        instances,
    })
}

fn summarize(
    index: &SignalTraceIndex,
    meta: InstanceMeta<'_>,
    signals: &[SignalRef],
    not_before: i64,
) -> ReviewInstanceAggregate {
    let mut aggregate = ReviewInstanceAggregate {
        instance_id: meta.id.to_owned(),
        instance_name: meta.name.to_owned(),
        strategy_id: index.definition.strategy_id.clone(),
        ..Default::default()
    };
    let (mut r_sum, mut r_n, mut wins, mut closed_n) = (0.0, 0usize, 0usize, 0usize);
    for signal in signals {
        let class = classify(index, meta, signal, not_before);
        aggregate.total += 1;
        match class.status {
            "opened" => aggregate.opened += 1,
            "holding" => aggregate.holding += 1,
            "conditional" => aggregate.conditional += 1,
            "rejected" => aggregate.rejected += 1,
            "expired" => aggregate.expired += 1,
            "not_routed" => aggregate.not_routed += 1,
            _ => aggregate.unknown += 1,
        }
        *aggregate
            .reason_counts
            .entry(class.reason_code.clone())
            .or_default() += 1;
        if let Some(value) = class.r_multiple() {
            aggregate.total_r = Some(aggregate.total_r.unwrap_or(0.0) + value);
            r_sum += value;
            r_n += 1;
            if class.status == "opened" {
                closed_n += 1;
                if value > 1e-9 {
                    wins += 1;
                }
            }
        }
    }
    if aggregate.total > 0 {
        aggregate.opened_rate =
            Some((aggregate.opened + aggregate.holding) as f64 / aggregate.total as f64);
    }
    if r_n > 0 {
        aggregate.avg_r = Some(r_sum / r_n as f64);
    }
    if closed_n > 0 {
        aggregate.win_rate = Some(wins as f64 / closed_n as f64);
    }
    aggregate
}

fn trade_pnl_amount(
    trade: &TradeLite,
    condition: Option<&ConditionLite>,
    symbol: &str,
    direction: &str,
) -> f64 {
    if trade.pnl_amount.abs() >= 1e-9 {
        return trade.pnl_amount;
    }
    let multiplier = condition
        .and_then(|c| c.multiplier)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            let prefix = crate::session::SessionCalendar::contract_prefix(symbol);
            crate::precision::DEFAULT_MULTIPLIERS
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&prefix))
                .map(|(_, v)| *v)
        });
    let Some(mult) = multiplier else {
        return 0.0;
    };
    let vol = trade.volume.max(1) as f64;
    if trade.pnl_points.abs() > 1e-9 {
        return trade.pnl_points * mult * vol;
    }
    if trade.fill_price > 0.0 && trade.exit_price > 0.0 {
        let dir = if direction == "down" { -1.0 } else { 1.0 };
        let pts = (trade.exit_price - trade.fill_price) * dir;
        if pts.abs() > 1e-9 {
            return pts * mult * vol;
        }
    }
    0.0
}

/// 单个实盘实例在指定信号集合下的完整总览统计、权益曲线与多维分组。
pub(crate) async fn signal_trace_overview(
    manager: &InstanceManager,
    cache: &TraceCache,
    signals: &[SignalRef],
    instance_id: &str,
    dimension: Option<&str>,
    refresh: bool,
) -> Result<ReviewInstanceOverviewResponse> {
    let not_before = cache.not_before(manager).await;
    let runtimes = sorted_runtimes(manager).await;
    let Some(runtime) = runtimes.into_iter().find(|r| r.definition.id == instance_id) else {
        return Ok(ReviewInstanceOverviewResponse {
            generated_at: now_shanghai(),
            available: false,
            instance_id: instance_id.to_owned(),
            total_signals: signals.len(),
            ..Default::default()
        });
    };
    let index = index_for(cache, &runtime, refresh).await?;
    let meta = InstanceMeta {
        id: &runtime.definition.id,
        name: &runtime.definition.name,
        created_at: runtime.definition.created_at,
    };
    let mut rows = Vec::with_capacity(signals.len());
    for signal in signals {
        let class = classify(&index, meta, signal, not_before);
        let mut state = match class.status {
            "opened" => "closed".to_owned(),
            "holding" => "open".to_owned(),
            "conditional" => "pending".to_owned(),
            "rejected" => "filtered".to_owned(),
            _ => "expired".to_owned(),
        };
        let mut entry_ts = None;
        let mut exit_ts = None;
        let mut exit_reason = None;
        let mut terminal_reason = None;
        let mut net_r = None;
        let mut net_amount = None;
        let mut bars_held = 0usize;

        if let Some(trade) = &class.trade {
            state = "closed".to_owned();
            entry_ts = Some(trade.open_ts.clone());
            exit_ts = Some(trade.exit_ts.clone());
            exit_reason = if trade.exit_reason.is_empty() {
                None
            } else {
                Some(trade.exit_reason.clone())
            };
            // 分批平仓时一个信号会有多条成交腿，R 与金额都按腿合计，
            // 否则会漏掉先平掉的止盈腿，累计盈亏会系统性偏负。
            net_r = class.r_multiple().filter(|v| v.is_finite());
            net_amount = class.net_amount(&signal.symbol, &signal.direction);
            bars_held = class
                .legs
                .iter()
                .map(|leg| leg.bars_held)
                .max()
                .unwrap_or(trade.bars_held);
        } else if let Some(pos) = &class.position {
            entry_ts = Some(pos.open_ts.clone());
            bars_held = pos.bars_held;
            if pos.is_closed {
                state = "closed".to_owned();
                exit_reason = pos.exit_reason.clone();
                net_r = pos.r_multiple.filter(|v| v.is_finite());
            } else {
                state = "open".to_owned();
            }
        } else {
            terminal_reason = if class.reason_code.is_empty() {
                None
            } else {
                Some(class.reason_code.clone())
            };
        }

        let mut scores = BTreeMap::new();
        if let Some(score) = signal.entry_score.filter(|v| v.is_finite()) {
            scores.insert("old".to_owned(), Some(score));
        }
        rows.push(ReviewSummary {
            event_id: signal.event_id,
            family_id: signal.event_id,
            symbol: signal.symbol.clone(),
            direction: signal.direction.clone(),
            warning_ts: signal.warning_ts.clone(),
            entry_ts,
            exit_ts,
            state,
            exit_reason,
            terminal_reason,
            scores,
            gross_amount: net_amount,
            net_amount,
            gross_r: net_r,
            net_r,
            bars_held,
            ..Default::default()
        });
    }

    // 毛额先落 gross_amount；随后按账户真实手续费把净额扣到 net_amount，
    // 两条曲线（毛/净）都由 equity() 分别累计得到。
    apply_instance_fees(manager, meta.id, &mut rows).await;

    let overview = crate::review::query::statistics(&rows);
    let equity = crate::review::query::equity(&rows, 500);
    let mut dims: Vec<&str> = vec!["symbol", "hour", "direction", "exit_reason"];
    if let Some(d) = dimension {
        if !dims.contains(&d) {
            dims.push(d);
        }
    }
    let mut groups = BTreeMap::new();
    for d in dims {
        groups.insert(
            d.to_owned(),
            crate::review::query::group(&rows, &[d.to_owned()], "old", &[], &[]),
        );
    }
    Ok(ReviewInstanceOverviewResponse {
        generated_at: now_shanghai(),
        available: true,
        instance_id: meta.id.to_owned(),
        instance_name: meta.name.to_owned(),
        strategy_id: index.definition.strategy_id.clone(),
        total_signals: signals.len(),
        overview,
        equity,
        groups,
    })
}

/// 把账户真实手续费折进每笔结算：`trader_equity.fees` 是券商回报的**当日累计**手续费，
/// 每个交易日结算后归零，所以只能按交易日取增量，再按平仓时间切给对应的信号。
/// 折算后 `gross_amount` 保持毛额、`net_amount` 变成“毛额 − 手续费”，
/// 前端据此在同一张图里画毛/净两条累计曲线。
async fn apply_instance_fees(manager: &InstanceManager, instance_id: &str, rows: &mut [ReviewSummary]) {
    let mut points: Vec<(usize, i64)> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.state == "closed" && r.net_amount.is_some())
        .filter_map(|(index, r)| {
            parse_shanghai(r.exit_ts.as_deref()?).map(|epoch| (index, epoch))
        })
        .collect();
    if points.is_empty() {
        return;
    }
    let samples = match manager.equity_fee_samples(instance_id).await {
        Ok(samples) if !samples.is_empty() => samples,
        _ => return,
    };
    points.sort_by_key(|(_, epoch)| *epoch);
    for (index, charged) in fee_increments(&points, &samples) {
        if let Some(gross) = rows[index].gross_amount {
            rows[index].net_amount = Some(gross - charged);
        }
    }
}

/// 把“按交易日累计、结算后归零”的手续费样本折算成每个结算时点的增量。
/// `points` 必须按时间升序；同一天取差值，跨日直接取当日累计（日初为 0）。
fn fee_increments(points: &[(usize, i64)], samples: &[(i64, f64, String)]) -> Vec<(usize, f64)> {
    let mut out = Vec::with_capacity(points.len());
    let mut cursor = 0usize;
    let mut previous: Option<(&str, f64)> = None;
    for (index, epoch) in points {
        while cursor < samples.len() && samples[cursor].0 <= *epoch {
            cursor += 1;
        }
        // 早于第一条采样时不扣费，避免把未来的样本当成已发生的手续费。
        let Some((_, fee, day)) = cursor.checked_sub(1).map(|index| &samples[index]) else {
            continue;
        };
        let charged = match &previous {
            Some((previous_day, previous_fee)) if *previous_day == day.as_str() => {
                (*fee - previous_fee).max(0.0)
            }
            _ => fee.max(0.0),
        };
        previous = Some((day.as_str(), *fee));
        out.push((*index, charged));
    }
    out
}

async fn sorted_runtimes(manager: &InstanceManager) -> Vec<Arc<InstanceRuntime>> {
    let mut runtimes = manager.all().await;
    runtimes.sort_by(|a, b| {
        let left = (&a.definition.id, &a.definition.name);
        let right = (&b.definition.id, &b.definition.name);
        (left.0 != "default")
            .cmp(&(right.0 != "default"))
            .then_with(|| left.1.cmp(right.1))
            .then_with(|| left.0.cmp(right.0))
    });
    runtimes
}

async fn index_for(
    cache: &TraceCache,
    runtime: &InstanceRuntime,
    refresh: bool,
) -> Result<Arc<SignalTraceIndex>> {
    let key = runtime.definition.id.clone();
    // 状态锁内只做 Arc 克隆，后续过滤/解析都在锁外。
    let source = runtime.engine.signal_trace_source().await;
    let counts = (source.conditions.len(), source.history.len(), source.paused);
    if !refresh {
        if let Some(index) = cache.cached(&key, counts) {
            return Ok(index);
        }
    }
    // 慢路径串行化，并在拿到构建权后重新取一次快照，避免旧快照覆盖新索引。
    drop(source);
    let _guard = cache.building.lock().await;
    let source = runtime.engine.signal_trace_source().await;
    let counts = (source.conditions.len(), source.history.len(), source.paused);
    if !refresh {
        if let Some(index) = cache.cached(&key, counts) {
            return Ok(index);
        }
    }
    let started = Instant::now();
    let index = tokio::task::spawn_blocking(move || Arc::new(build_index(source)))
        .await
        .map_err(|error| anyhow::anyhow!("构建信号实例索引失败: {error}"))?;
    tracing::info!(
        elapsed_ms = started.elapsed().as_millis(),
        conditions = index.condition_count,
        history = index.history_count,
        decision_events = index.decisions.len(),
        decision_keys = index.decisions_by_key.len(),
        "review trace index built"
    );
    cache.store(&key, counts, index.clone());
    Ok(index)
}

fn build_index(source: SignalTraceSource) -> SignalTraceIndex {
    let mut condition_event: HashMap<&str, i64> = HashMap::new();
    let mut conditions: HashMap<i64, Vec<ConditionLite>> = HashMap::new();
    for (id, condition) in source.conditions.iter() {
        let event_id = condition_event_id(condition);
        if let Some(event_id) = event_id {
            condition_event.insert(id.as_str(), event_id);
            // Usually one row per signal. Avoid reserving four large records.
            conditions
                .entry(event_id)
                .or_insert_with(|| Vec::with_capacity(1))
                .push(condition_lite(condition, Some(event_id)));
        }
    }

    let mut trades: HashMap<i64, Vec<TradeLite>> = HashMap::new();
    for trade in source.history.iter() {
        let event_id = trade.event_id.or_else(|| {
            condition_event
                .get(trade.condition_order_id.as_str())
                .copied()
        });
        if let Some(event_id) = event_id {
            trades
                .entry(event_id)
                .or_insert_with(|| Vec::with_capacity(1))
                .push(trade_lite(trade));
        }
    }

    let mut positions: HashMap<i64, Vec<PositionLite>> = HashMap::new();
    for position in source.positions.values() {
        let event_id = position.event_id.or_else(|| {
            condition_event
                .get(position.condition_order_id.as_str())
                .copied()
        });
        if let Some(event_id) = event_id {
            positions
                .entry(event_id)
                .or_insert_with(|| Vec::with_capacity(1))
                .push(position_lite(position));
        }
    }

    let mut entry_decisions = HashMap::new();
    for (condition_id, value) in source.entry_decisions.iter() {
        entry_decisions.insert(condition_id.clone(), entry_decision_lite(value));
    }

    let mut decisions: HashMap<i64, Vec<Arc<DecisionLite>>> = HashMap::new();
    let mut decisions_by_key: HashMap<(String, String, String), Arc<DecisionLite>> = HashMap::new();
    for state in source.strategy_states.values() {
        collect_decisions(state, &mut decisions, &mut decisions_by_key);
        if let Some(lifecycle) = state.get("lifecycle") {
            collect_decisions(lifecycle, &mut decisions, &mut decisions_by_key);
        }
    }

    SignalTraceIndex {
        definition: source.definition,
        paused: source.paused,
        conditions,
        trades,
        positions,
        decisions,
        decisions_by_key,
        entry_decisions,
        condition_count: source.conditions.len(),
        history_count: source.history.len(),
    }
}

fn collect_decisions(
    value: &Value,
    by_event: &mut HashMap<i64, Vec<Arc<DecisionLite>>>,
    by_key: &mut HashMap<(String, String, String), Arc<DecisionLite>>,
) {
    let Some(decisions) = value.get("decisions").and_then(Value::as_object) else {
        return;
    };
    for (key, raw) in decisions {
        // Both lookup paths point to the same immutable evidence.
        let decision = Arc::new(decision_lite(key, raw));
        if let Some(event_id) = decision.event_id {
            by_event.entry(event_id).or_default().push(decision.clone());
        }
        let map_key = (
            decision.symbol.clone(),
            decision.direction.clone(),
            decision.warning_ts.clone(),
        );
        if !map_key.0.is_empty() && !map_key.2.is_empty() {
            let replace = by_key
                .get(&map_key)
                .is_none_or(|existing| existing.reason == "accepted_warning");
            if replace {
                by_key.insert(map_key, decision);
            }
        }
    }
}

fn condition_event_id(condition: &ConditionOrder) -> Option<i64> {
    condition
        .event_id
        .or_else(|| {
            condition
                .frozen
                .as_ref()
                .and_then(|frozen| frozen.plan.evidence.get("id"))
                .and_then(Value::as_i64)
        })
        .or_else(|| {
            condition
                .frozen
                .as_ref()
                .and_then(|frozen| frozen.plan.evidence.get("source_evidence"))
                .and_then(|source| source.get("id"))
                .and_then(Value::as_i64)
        })
}

fn condition_lite(condition: &ConditionOrder, event_id: Option<i64>) -> ConditionLite {
    let evidence = condition.frozen.as_ref().map(|f| &f.plan.evidence);
    let number = |key: &str| evidence.and_then(|e| e.get(key)).and_then(Value::as_f64);
    let entry_score = number("entry_score").or_else(|| {
        evidence?
            .get("source_evidence")?
            .get("entry_score")?
            .as_f64()
    });
    ConditionLite {
        id: condition.id.clone(),
        event_id,
        state: condition_state_code(condition.state).into(),
        note: condition.note.clone(),
        plan_reason: condition
            .frozen
            .as_ref()
            .map(|frozen| frozen.plan.reason.clone())
            .unwrap_or_default(),
        created_at: condition.created_at,
        trigger_ts: condition.trigger_ts.clone(),
        bars_waited: condition.bars_waited,
        max_wait_bars: condition.max_wait_bars,
        entry: condition.entry_price,
        stop: condition.stop_price,
        target: condition.target_price,
        risk: condition.risk,
        volume: condition.volume,
        direction: condition.direction.clone(),
        tier: match condition.tier {
            super::execution::PositionTier::Large => "large",
            super::execution::PositionTier::Small => "small",
        }
        .into(),
        strategy_id: condition.origin.strategy_id.clone(),
        strategy_version: condition.origin.strategy_version.clone(),
        signal_id: condition.origin.signal_id.clone(),
        score: condition.score,
        entry_score,
        tick_size: number("tick_size"),
        multiplier: number("multiplier"),
    }
}

fn trade_lite(trade: &TradeRecord) -> TradeLite {
    TradeLite {
        id: trade.id.clone(),
        condition_id: trade.condition_order_id.clone(),
        open_ts: trade.open_ts.clone(),
        exit_ts: trade.exit_ts.clone(),
        fill_price: trade.fill_price,
        exit_price: trade.exit_price,
        volume: trade.volume,
        r_multiple: trade.r_multiple,
        pnl_points: trade.realized_pnl_pts,
        pnl_amount: trade.realized_pnl_amount,
        mfe_r: trade.max_mfe_r,
        mae_r: trade.max_mae_r,
        bars_held: trade.bars_held,
        exit_reason: trade.exit_reason.clone(),
    }
}

fn position_lite(position: &ManagedPosition) -> PositionLite {
    PositionLite {
        condition_id: position.condition_order_id.clone(),
        open_ts: position.open_ts.clone(),
        fill_price: position.fill_price,
        volume: position.volume,
        bars_held: position.bars_held,
        max_mfe_r: position.max_mfe_r,
        max_mae_r: position.max_mae_r,
        current_stop: position.current_stop_price,
        lot1_closed: position.lot1_closed,
        is_closed: position.is_closed,
        exit_reason: position.exit_reason.clone(),
        exit_price: position.exit_price,
        pnl_points: position.realized_pnl_pts,
        r_multiple: position.r_multiple,
        trailing_grade: position.trailing_grade,
    }
}

fn entry_decision_lite(value: &Value) -> EntryDecisionLite {
    let mut evidence = BTreeMap::new();
    for key in ["proposed", "stage", "at"] {
        if let Some(raw) = value.get(key) {
            evidence.insert(key.into(), raw.clone());
        }
    }
    if let Some(chase) = value.get("chase_limit") {
        for key in [
            "max_deviation",
            "excess",
            "limit_price",
            "checked_price",
            "phase",
        ] {
            if let Some(raw) = chase.get(key) {
                evidence.insert(format!("chase_{key}"), raw.clone());
            }
        }
    }
    EntryDecisionLite {
        reason: value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        stage: value
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        at: value.get("at").and_then(Value::as_i64),
        evidence,
    }
}

fn decision_lite(key: &str, value: &Value) -> DecisionLite {
    let values = value.get("values").unwrap_or(&Value::Null);
    let warning = values.get("warning").unwrap_or(&Value::Null);
    let snapshot = values.get("snapshot").unwrap_or(&Value::Null);
    let parts: Vec<&str> = key.split('|').collect();
    let key_symbol = parts.first().copied().unwrap_or("");
    let key_direction = parts.get(1).copied().unwrap_or("");
    let key_warning = if parts.len() >= 6 {
        parts.last().copied().unwrap_or("")
    } else {
        ""
    };
    let symbol = warning
        .get("symbol")
        .and_then(Value::as_str)
        .or_else(|| snapshot.get("symbol").and_then(Value::as_str))
        .unwrap_or(key_symbol);
    let direction = warning
        .get("direction")
        .and_then(Value::as_str)
        .or_else(|| snapshot.get("direction").and_then(Value::as_str))
        .unwrap_or(key_direction);
    let warning_ts = warning
        .get("warning_ts")
        .and_then(Value::as_str)
        .or_else(|| snapshot.get("warning_ts").and_then(Value::as_str))
        .unwrap_or(key_warning);
    let event_id = warning
        .get("id")
        .and_then(Value::as_i64)
        .or_else(|| values.get("id").and_then(Value::as_i64))
        .or_else(|| snapshot.get("id").and_then(Value::as_i64));
    let created_at = values
        .get("created_at_epoch")
        .and_then(Value::as_i64)
        .or_else(|| warning.get("created_at_epoch").and_then(Value::as_i64))
        .or_else(|| snapshot.get("available_at").and_then(Value::as_i64));
    let mut evidence = BTreeMap::new();
    collect_numbers(values, "", &mut evidence);
    collect_numbers(warning, "warning_", &mut evidence);
    collect_numbers(snapshot, "snapshot_", &mut evidence);
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    DecisionLite {
        event_id,
        symbol: symbol.to_owned(),
        direction: direction.to_owned(),
        warning_ts: warning_ts.to_owned(),
        reason,
        created_at,
        evidence,
    }
}

fn collect_numbers(value: &Value, prefix: &str, out: &mut BTreeMap<String, Value>) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, raw) in object {
        if out.len() >= MAX_EVIDENCE_FIELDS {
            return;
        }
        if raw.is_number() || raw.is_boolean() {
            let name = format!("{prefix}{key}");
            out.entry(name).or_insert_with(|| raw.clone());
        }
    }
}

fn classify(
    index: &SignalTraceIndex,
    instance: InstanceMeta<'_>,
    signal: &SignalRef,
    not_before: i64,
) -> Classification {
    let conditions = index
        .conditions
        .get(&signal.event_id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let trades = index
        .trades
        .get(&signal.event_id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let positions = index
        .positions
        .get(&signal.event_id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let decision = pick_decision(
        index.decisions.get(&signal.event_id),
        index.decisions_by_key.get(&(
            signal.symbol.clone(),
            signal.direction.clone(),
            signal.warning_ts.clone(),
        )),
    );

    let legs = trade_legs(trades);
    let trade = legs.last().cloned();
    let position = pick_position(positions);
    let condition = pick_condition(conditions, trade.as_ref(), position.as_ref());
    let entry_decision = condition
        .as_ref()
        .and_then(|condition| index.entry_decisions.get(&condition.id).cloned());

    if let Some(trade) = trade {
        return Classification {
            status: "opened",
            reason_code: "opened".into(),
            reason_text: trade.exit_reason.clone(),
            reason_source: "trade",
            condition,
            trade: Some(trade),
            legs,
            position,
            decision,
            entry_decision,
        };
    }
    if let Some(position) = position.as_ref().filter(|position| !position.is_closed) {
        return Classification {
            status: "holding",
            reason_code: "holding".into(),
            reason_text: position.exit_reason.clone().unwrap_or_default(),
            reason_source: "position",
            condition,
            trade: None,
            legs: Vec::new(),
            position: Some(position.clone()),
            decision,
            entry_decision,
        };
    }
    if let Some(condition) = condition {
        let (reason_code, reason_text, reason_source) =
            condition_reason(&condition, entry_decision.as_ref());
        let (status, reason_code, reason_text) = match condition.state.as_str() {
            "rejected" => ("rejected", reason_code, reason_text),
            "expired" | "invalidated" | "canceled" => ("expired", reason_code, reason_text),
            "pending" | "waiting_confirm" => (
                "conditional",
                "awaiting_trigger".into(),
                condition.note.clone(),
            ),
            "triggered" | "working" | "part_filled" | "closing" => (
                "conditional",
                "awaiting_fill".into(),
                condition.note.clone(),
            ),
            "filled" | "closed" => (
                "opened",
                "opened_without_trade".into(),
                condition.note.clone(),
            ),
            _ => (
                "unknown",
                "condition_unknown".into(),
                condition.note.clone(),
            ),
        };
        return Classification {
            status,
            reason_code,
            reason_text,
            reason_source,
            condition: Some(condition),
            trade: None,
            legs: Vec::new(),
            position,
            decision,
            entry_decision,
        };
    }
    if let Some(decision) = decision {
        let status = if decision.reason == "accepted_warning" {
            "conditional"
        } else {
            "rejected"
        };
        return Classification {
            status,
            reason_code: if decision.reason == "accepted_warning" {
                "accepted_without_condition".into()
            } else {
                decision.reason.clone()
            },
            reason_text: String::new(),
            reason_source: "decision",
            condition: None,
            trade: None,
            legs: Vec::new(),
            position,
            decision: Some(decision),
            entry_decision,
        };
    }

    let (status, reason_code, reason_text) = infer_reason(index, instance, signal, not_before);
    Classification {
        status,
        reason_code,
        reason_text,
        reason_source: "inferred",
        condition: None,
        trade: None,
        legs: Vec::new(),
        position,
        decision: None,
        entry_decision: None,
    }
}

/// 同一信号的全部成交腿，按 (平仓时间, 开仓时间) 升序。
fn trade_legs(trades: &[TradeLite]) -> Vec<TradeLite> {
    let mut legs = trades.to_vec();
    legs.sort_by(|left, right| {
        (&left.exit_ts, &left.open_ts).cmp(&(&right.exit_ts, &right.open_ts))
    });
    legs
}

fn pick_position(positions: &[PositionLite]) -> Option<PositionLite> {
    positions
        .iter()
        .max_by(|left, right| {
            (!left.is_closed)
                .cmp(&(!right.is_closed))
                .then_with(|| left.open_ts.cmp(&right.open_ts))
        })
        .cloned()
}

fn pick_condition(
    conditions: &[ConditionLite],
    trade: Option<&TradeLite>,
    position: Option<&PositionLite>,
) -> Option<ConditionLite> {
    if let Some(trade) = trade {
        if let Some(condition) = conditions
            .iter()
            .find(|condition| condition.id == trade.condition_id)
        {
            return Some(condition.clone());
        }
    }
    if let Some(position) = position {
        if let Some(condition) = conditions
            .iter()
            .find(|condition| condition.id == position.condition_id)
        {
            return Some(condition.clone());
        }
    }
    conditions
        .iter()
        .max_by_key(|condition| condition.created_at)
        .cloned()
}

fn pick_decision(
    by_event: Option<&Vec<Arc<DecisionLite>>>,
    by_key: Option<&Arc<DecisionLite>>,
) -> Option<Arc<DecisionLite>> {
    let list = by_event.map(Vec::as_slice).unwrap_or(&[]);
    list.iter()
        .filter(|decision| decision.reason != "accepted_warning")
        .max_by_key(|decision| decision.created_at.unwrap_or(0))
        .or_else(|| {
            list.iter()
                .max_by_key(|decision| decision.created_at.unwrap_or(0))
        })
        .cloned()
        .or_else(|| by_key.cloned())
}

fn condition_reason(
    condition: &ConditionLite,
    entry_decision: Option<&EntryDecisionLite>,
) -> (String, String, &'static str) {
    if let Some(decision) = entry_decision {
        if !decision.reason.is_empty() && decision.reason != "allowed" {
            return (decision.reason.clone(), condition.note.clone(), "condition");
        }
    }
    // 计划的 reason 是下单时的通用说明；只在“策略明确拒绝”时优先于状态备注，
    // 否则过期/取消会被误读成“策略拒绝”。
    if condition.state == "rejected" && !condition.plan_reason.is_empty() {
        return (
            "plan_reason".into(),
            condition.plan_reason.clone(),
            "condition",
        );
    }
    if !condition.note.is_empty() {
        return ("condition_note".into(), condition.note.clone(), "condition");
    }
    (
        format!("condition_{}", condition.state),
        String::new(),
        "condition",
    )
}

fn infer_reason(
    index: &SignalTraceIndex,
    instance: InstanceMeta<'_>,
    signal: &SignalRef,
    not_before: i64,
) -> (&'static str, String, String) {
    let warned_at = parse_shanghai(&signal.warning_ts);
    if warned_at.is_some_and(|warning| warning < instance.created_at) {
        return (
            "not_routed",
            "not_routed_before_instance".into(),
            format!(
                "实例创建于 {}，晚于本次预警",
                format_epoch(instance.created_at)
            ),
        );
    }
    if warned_at.is_some_and(|warning| warning < not_before) {
        return (
            "not_routed",
            "not_routed_before_execution".into(),
            format!("预警早于实盘信号接入时间 {}", format_epoch(not_before)),
        );
    }
    if index.paused {
        return (
            "not_routed",
            "not_routed_paused".into(),
            "实例当前处于暂停状态；历史暂停时间未记录".into(),
        );
    }
    if !index.definition.accepts_symbol(&signal.symbol) {
        return (
            "not_routed",
            "not_routed_energy_basket".into(),
            "P4 V5 高顺 B 仅接收能化八品种".into(),
        );
    }
    if signal.entry_score.is_some_and(|score| score < 2.5)
        && !index.definition.uses_v3_clean()
    {
        return (
            "not_routed",
            "not_routed_score_below_min".into(),
            "原始入场分低于 2.5，未进入实盘候选".into(),
        );
    }
    (
        "not_routed",
        "not_routed_unknown".into(),
        "实例未留下条件或策略决策，无法确定具体原因".into(),
    )
}

fn trace_one(
    index: &SignalTraceIndex,
    instance: InstanceMeta<'_>,
    signal: &SignalRef,
    not_before: i64,
) -> ReviewInstanceTrace {
    let class = classify(index, instance, signal, not_before);
    let condition = class.condition.as_ref();
    let trade = class.trade.as_ref();
    let position = class.position.as_ref();
    let decision = class.decision.as_ref();
    let strategy_id = condition
        .map(|condition| condition.strategy_id.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| index.definition.strategy_id.clone());
    let strategy_version = condition
        .map(|condition| condition.strategy_version.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| index.definition.revision.clone());
    let mut evidence = BTreeMap::new();
    if let Some(condition) = condition {
        for (key, value) in [
            ("entry_score", condition.entry_score),
            ("tick_size", condition.tick_size),
            ("multiplier", condition.multiplier),
        ] {
            if let Some(value) = value {
                evidence.insert(key.into(), json!(value));
            }
        }
        evidence.insert("score".into(), json!(condition.score));
        evidence.insert("risk".into(), json!(condition.risk));
        evidence.insert("entry".into(), json!(condition.entry));
        evidence.insert("stop".into(), json!(condition.stop));
        evidence.insert("target".into(), json!(condition.target));
        evidence.insert("volume".into(), json!(condition.volume));
        evidence.insert("condition_state".into(), json!(condition.state));
        evidence.insert("condition_note".into(), json!(condition.note));
        evidence.insert("condition_created_at".into(), json!(condition.created_at));
        evidence.insert("bars_waited".into(), json!(condition.bars_waited));
        evidence.insert("max_wait_bars".into(), json!(condition.max_wait_bars));
        evidence.insert("event_id".into(), json!(condition.event_id));
        evidence.insert("direction".into(), json!(condition.direction));
        evidence.insert("tier".into(), json!(condition.tier));
        evidence.insert("signal_id".into(), json!(condition.signal_id));
    }
    if let Some(trade) = trade {
        evidence.insert("trade_id".into(), json!(trade.id));
    }
    if let Some(decision) = decision {
        evidence.extend(decision.evidence.clone());
        evidence.insert("decision_reason".into(), json!(decision.reason));
    }
    if let Some(entry_decision) = class.entry_decision.as_ref() {
        evidence.extend(entry_decision.evidence.clone());
        evidence.insert("entry_stage".into(), json!(entry_decision.stage));
        evidence.insert("entry_at".into(), json!(entry_decision.at));
    }
    evidence.insert("instance_created_at".into(), json!(instance.created_at));
    evidence.insert("not_before".into(), json!(not_before));
    evidence.insert("paused".into(), json!(index.paused));
    if let Some(score) = signal.entry_score {
        evidence.insert("entry_score".into(), json!(score));
    }
    evidence.insert("condition_count".into(), json!(index.condition_count));
    evidence.insert("history_count".into(), json!(index.history_count));

    let opened_at = trade
        .map(|trade| trade.open_ts.clone())
        .or_else(|| position.map(|position| position.open_ts.clone()));
    let closed_at = trade
        .map(|trade| trade.exit_ts.clone())
        .or_else(|| {
            position
                .filter(|position| position.is_closed)
                .and_then(|position| position.exit_reason.clone())
                .map(|_| String::new())
        })
        .filter(|value| !value.is_empty());
    let entry_price = trade
        .map(|trade| trade.fill_price)
        .or_else(|| position.map(|position| position.fill_price))
        .or_else(|| condition.map(|condition| condition.entry));
    let exit_price = trade
        .map(|trade| trade.exit_price)
        .or_else(|| position.and_then(|position| position.exit_price));
    // 同一信号可能分批成交，手数/点数/金额都按成交腿合计。
    let volume = if class.legs.is_empty() {
        trade
            .map(|trade| trade.volume)
            .or_else(|| position.map(|position| position.volume))
            .or_else(|| condition.map(|condition| condition.volume))
    } else {
        Some(class.legs.iter().map(|leg| leg.volume).sum())
    };
    let r_multiple = class.r_multiple();
    let pnl_points = if class.legs.is_empty() {
        trade
            .map(|trade| trade.pnl_points)
            .or_else(|| position.and_then(|position| position.pnl_points))
    } else {
        Some(class.legs.iter().map(|leg| leg.pnl_points).sum())
    };
    let pnl_amount = class.net_amount(&signal.symbol, &signal.direction);
    let bars_held = if class.legs.is_empty() {
        trade
            .map(|trade| trade.bars_held)
            .or_else(|| position.map(|position| position.bars_held))
    } else {
        Some(class.legs.iter().map(|leg| leg.bars_held).max().unwrap_or(0))
    };
    let exit_reason = trade
        .map(|trade| trade.exit_reason.clone())
        .or_else(|| position.and_then(|position| position.exit_reason.clone()));
    let mfe_r = trade
        .map(|trade| trade.mfe_r)
        .or_else(|| position.map(|position| position.max_mfe_r));
    let mae_r = trade
        .map(|trade| trade.mae_r)
        .or_else(|| position.map(|position| position.max_mae_r));

    ReviewInstanceTrace {
        instance_id: instance.id.to_owned(),
        instance_name: instance.name.to_owned(),
        strategy_id,
        strategy_version,
        status: class.status.to_owned(),
        reason_code: class.reason_code.clone(),
        reason_text: class.reason_text.clone(),
        reason_source: class.reason_source.to_owned(),
        event_id: signal.event_id,
        symbol: signal.symbol.clone(),
        direction: signal.direction.clone(),
        condition_id: condition.map(|condition| condition.id.clone()),
        condition_state: condition.map(|condition| condition.state.clone()),
        opened_at,
        closed_at,
        entry_price,
        exit_price,
        volume,
        r_multiple,
        pnl_amount,
        pnl_points,
        bars_held,
        exit_reason,
        mfe_r,
        mae_r,
        trade_count: index
            .trades
            .get(&signal.event_id)
            .map(Vec::len)
            .unwrap_or(0),
        condition_count: index
            .conditions
            .get(&signal.event_id)
            .map(Vec::len)
            .unwrap_or(0),
        timeline: build_timeline(&class, signal),
        evidence,
    }
}

fn brief_one(
    index: &SignalTraceIndex,
    instance: InstanceMeta<'_>,
    signal: &SignalRef,
    not_before: i64,
) -> ReviewInstanceBrief {
    let class = classify(index, instance, signal, not_before);
    let r_multiple = class.r_multiple();
    ReviewInstanceBrief {
        instance_id: instance.id.to_owned(),
        instance_name: instance.name.to_owned(),
        strategy_id: index.definition.strategy_id.clone(),
        status: class.status.to_owned(),
        reason_code: class.reason_code,
        reason_text: class.reason_text,
        r_multiple,
        opened_at: class
            .trade
            .as_ref()
            .map(|trade| trade.open_ts.clone())
            .or_else(|| {
                class
                    .position
                    .as_ref()
                    .map(|position| position.open_ts.clone())
            }),
    }
}

fn build_timeline(class: &Classification, signal: &SignalRef) -> Vec<ReviewInstanceNode> {
    let mut nodes = Vec::new();
    let condition = class.condition.as_ref();
    let trade = class.trade.as_ref();
    let position = class.position.as_ref();
    let decision = class.decision.as_ref();
    push_node(
        &mut nodes,
        "signal",
        &signal.warning_ts,
        "信号预警",
        format!(
            "{} {} · 计划入场 {} / 止损 {} / 目标 {}",
            signal.symbol,
            if signal.direction == "up" {
                "做多"
            } else {
                "做空"
            },
            condition
                .map(|condition| fmt_price(condition.entry))
                .unwrap_or_else(|| "—".into()),
            condition
                .map(|condition| fmt_price(condition.stop))
                .unwrap_or_else(|| "—".into()),
            condition
                .map(|condition| fmt_price(condition.target))
                .unwrap_or_else(|| "—".into()),
        ),
        "neutral",
    );
    if let Some(decision) = decision {
        if condition.is_none() || decision.reason != "accepted_warning" {
            push_node(
                &mut nodes,
                "decision",
                &format_epoch_opt(decision.created_at),
                "策略评估",
                format!(
                    "{} · 评分 {} · 风险/ATR {}",
                    decision.reason,
                    evidence_text(&decision.evidence, "score"),
                    evidence_text(&decision.evidence, "risk_atr"),
                ),
                if decision.reason == "accepted_warning" {
                    "info"
                } else {
                    "warning"
                },
            );
        }
    }
    if let Some(condition) = condition {
        push_node(
            &mut nodes,
            "condition",
            &format_epoch(condition.created_at),
            "注册条件单",
            format!(
                "{} · 入场 {} · 止损 {} · 目标 {} · {} 手",
                condition.state,
                fmt_price(condition.entry),
                fmt_price(condition.stop),
                fmt_price(condition.target),
                condition.volume
            ),
            "info",
        );
    }
    if let Some(trigger_ts) = condition.and_then(|condition| condition.trigger_ts.clone()) {
        push_node(
            &mut nodes,
            "trigger",
            &trigger_ts,
            "触发",
            format!(
                "等待 {} 根K后触价",
                condition
                    .map(|condition| condition.bars_waited)
                    .unwrap_or(0)
            ),
            "info",
        );
    }
    if let Some(opened_at) = trade
        .map(|trade| trade.open_ts.clone())
        .or_else(|| position.map(|position| position.open_ts.clone()))
    {
        push_node(
            &mut nodes,
            "fill",
            &opened_at,
            "成交",
            format!(
                "成交 {} · {} 手 · 风险 {}",
                fmt_price(
                    trade
                        .map(|trade| trade.fill_price)
                        .or_else(|| position.map(|position| position.fill_price))
                        .unwrap_or_default()
                ),
                trade
                    .map(|trade| trade.volume)
                    .or_else(|| position.map(|position| position.volume))
                    .unwrap_or_default(),
                fmt_price(
                    condition
                        .map(|condition| condition.risk)
                        .unwrap_or_default()
                ),
            ),
            "info",
        );
        push_node(
            &mut nodes,
            "manage",
            "",
            "持仓管理",
            format!(
                "MFE {} · MAE {} · {} 根K{}{}",
                fmt_r(
                    trade
                        .map(|trade| trade.mfe_r)
                        .or_else(|| position.map(|position| position.max_mfe_r))
                        .unwrap_or_default()
                ),
                fmt_r(
                    trade
                        .map(|trade| trade.mae_r)
                        .or_else(|| position.map(|position| position.max_mae_r))
                        .unwrap_or_default()
                ),
                trade
                    .map(|trade| trade.bars_held)
                    .or_else(|| position.map(|position| position.bars_held))
                    .unwrap_or_default(),
                position
                    .filter(|position| position.lot1_closed)
                    .map(|_| " · 首手已减仓")
                    .unwrap_or(""),
                position
                    .map(|position| format!(
                        " · 保护止损 {} · 追踪档 {}",
                        fmt_price(position.current_stop),
                        position.trailing_grade
                    ))
                    .unwrap_or_default(),
            ),
            "neutral",
        );
    }
    if let Some(trade) = trade {
        push_node(
            &mut nodes,
            "exit",
            &trade.exit_ts,
            "平仓",
            format!(
                "{} · 成交 {} · 净 {} · {} 元",
                trade.exit_reason,
                fmt_price(trade.exit_price),
                fmt_r(trade.r_multiple),
                trade.pnl_amount
            ),
            if trade.r_multiple >= 0.0 {
                "up"
            } else {
                "down"
            },
        );
    }
    if !matches!(class.status, "opened" | "holding") {
        let detail = if class.reason_text.is_empty() {
            class.reason_code.clone()
        } else {
            format!("{} · {}", class.reason_code, class.reason_text)
        };
        let at = condition
            .map(|condition| format_epoch(condition.created_at))
            .filter(|value| !value.is_empty())
            .or_else(|| {
                decision
                    .and_then(|decision| decision.created_at)
                    .map(format_epoch)
            })
            .unwrap_or_else(|| signal.warning_ts.clone());
        push_node(&mut nodes, "terminal", &at, "未开仓", detail, "warning");
    }
    if nodes.len() > MAX_TIMELINE_NODES {
        nodes.truncate(MAX_TIMELINE_NODES);
    }
    nodes
}

fn push_node(
    nodes: &mut Vec<ReviewInstanceNode>,
    stage: &str,
    at: &str,
    title: &str,
    detail: String,
    tone: &str,
) {
    if nodes.len() >= MAX_TIMELINE_NODES {
        return;
    }
    nodes.push(ReviewInstanceNode {
        stage: stage.into(),
        at: at.into(),
        title: title.into(),
        detail,
        tone: tone.into(),
    });
}

fn evidence_text(evidence: &BTreeMap<String, Value>, key: &str) -> String {
    evidence
        .get(key)
        .and_then(Value::as_f64)
        .map(|value| format!("{value:.2}"))
        .unwrap_or_else(|| "—".into())
}

fn fmt_price(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.1}")
    } else {
        "—".into()
    }
}

fn fmt_r(value: f64) -> String {
    if value.is_finite() {
        format!("{}{:.2}R", if value >= 0.0 { "+" } else { "" }, value)
    } else {
        "—".into()
    }
}

fn condition_state_code(state: ConditionState) -> &'static str {
    match state {
        ConditionState::Pending => "pending",
        ConditionState::WaitingConfirm => "waiting_confirm",
        ConditionState::Triggered => "triggered",
        ConditionState::Filled => "filled",
        ConditionState::Expired => "expired",
        ConditionState::Canceled => "canceled",
        ConditionState::Invalidated => "invalidated",
        ConditionState::Working => "working",
        ConditionState::PartFilled => "part_filled",
        ConditionState::Closing => "closing",
        ConditionState::Closed => "closed",
        ConditionState::Rejected => "rejected",
        ConditionState::Unknown => "unknown",
    }
}

fn shanghai() -> FixedOffset {
    FixedOffset::east_opt(SHANGHAI_OFFSET_SECS).expect("valid Shanghai offset")
}

fn now_shanghai() -> String {
    chrono::Utc::now()
        .with_timezone(&shanghai())
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn format_epoch(timestamp: i64) -> String {
    format_epoch_opt(Some(timestamp))
}

fn format_epoch_opt(timestamp: Option<i64>) -> String {
    timestamp
        .and_then(|timestamp| shanghai().timestamp_opt(timestamp, 0).single())
        .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn parse_shanghai(text: &str) -> Option<i64> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S")
        .ok()
        .and_then(|time| shanghai().from_local_datetime(&time).single())
        .map(|time| time.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trader::execution::{ExecutionConfig, PositionTier};
    use crate::trader::strategy::{Direction, EntryPlan, EntryTrigger, FrozenPlan, TradeOrigin};

    fn strategy() -> StrategyDefinition {
        StrategyDefinition {
            strategy_id: "n_pattern".into(),
            code_version: "1".into(),
            revision: "1".into(),
            exit_policy: "n_exit_v1".into(),
            sizing_policy: "n_score_v1".into(),
            parameters: Value::Null,
        }
    }

    fn origin(signal_id: i64) -> TradeOrigin {
        TradeOrigin {
            account_id: "acc".into(),
            instance_id: "default".into(),
            strategy_id: "n_pattern".into(),
            strategy_version: "1".into(),
            signal_id: signal_id.to_string(),
        }
    }

    fn condition(id: &str, event_id: i64, state: ConditionState) -> ConditionOrder {
        let plan = EntryPlan {
            signal_id: event_id.to_string(),
            symbol: "RB0".into(),
            instrument_id: "rb2701".into(),
            direction: Direction::Long,
            reference_price: 100.0,
            trigger: EntryTrigger::Breakout { price: 100.0 },
            stop_price: Some(90.0),
            target_price: Some(120.0),
            risk_per_unit: 10.0,
            requested_volume: 1,
            created_at: 1_700_000_000,
            expires_at: None,
            reason: "策略条件单".into(),
            evidence: json!({
                "id": event_id,
                "entry_score": 3.2,
                "tick_size": 1.0,
                "multiplier": 10.0,
            }),
        };
        ConditionOrder {
            frozen: Some(Arc::new(FrozenPlan {
                definition: strategy(),
                execution: ExecutionConfig::default(),
                plan,
            })),
            origin: origin(event_id),
            id: id.into(),
            event_id: Some(event_id),
            symbol: "RB0".into(),
            instrument_id: "rb2701".into(),
            direction: "up".into(),
            tier: PositionTier::Small,
            entry_price: 100.0,
            stop_price: 90.0,
            target_price: 120.0,
            risk: 10.0,
            score: 3.2,
            volume: 1,
            warning_bar_ts: "2026-11-01 10:00:00".into(),
            trigger_ts: None,
            bars_waited: 0,
            max_wait_bars: 12,
            state,
            created_at: 1_700_000_000,
            note: String::new(),
        }
    }

    fn trade(event_id: i64, condition_id: &str) -> TradeRecord {
        TradeRecord {
            origin: origin(event_id),
            signal_evidence: None,
            id: "t1".into(),
            condition_order_id: condition_id.into(),
            symbol: "RB0".into(),
            instrument_id: "rb2701".into(),
            direction: "up".into(),
            tier: PositionTier::Small,
            volume: 1,
            fill_price: 100.0,
            exit_price: 112.0,
            risk: 10.0,
            initial_stop_price: 90.0,
            target_price: 120.0,
            open_ts: "2026-11-01 10:05:00".into(),
            exit_ts: "2026-11-01 11:00:00".into(),
            exit_reason: "target_1r".into(),
            realized_pnl_pts: 12.0,
            realized_pnl_amount: 120.0,
            r_multiple: 1.2,
            max_mfe_r: 1.4,
            max_mae_r: -0.3,
            bars_held: 5,
            event_id: Some(event_id),
            planned_entry_price: Some(100.0),
            score: Some(3.2),
            warning_bar_ts: Some("2026-11-01 10:00:00".into()),
            trigger_ts: Some("2026-11-01 10:05:00".into()),
            order_insert_ts: None,
            user_note: None,
            is_manual: false,
            execution_assessment: None,
        }
    }

    fn position(event_id: i64, condition_id: &str) -> ManagedPosition {
        ManagedPosition {
            origin: origin(event_id),
            id: "p1".into(),
            condition_order_id: condition_id.into(),
            symbol: "RB0".into(),
            instrument_id: "rb2701".into(),
            direction: "up".into(),
            tier: PositionTier::Small,
            fill_price: 101.0,
            initial_stop_price: 90.0,
            target_price: 120.0,
            risk: 11.0,
            volume: 1,
            open_ts: "2026-11-01 10:05:00".into(),
            bars_held: 2,
            max_mfe_r: 0.6,
            max_mae_r: -0.2,
            trailing_grade: 1,
            current_stop_price: 101.0,
            lot1_closed: false,
            exit_reason: None,
            exit_price: None,
            is_closed: false,
            realized_pnl_pts: None,
            r_multiple: None,
            event_id: Some(event_id),
            planned_entry_price: Some(100.0),
            score: Some(3.2),
            warning_bar_ts: Some("2026-11-01 10:00:00".into()),
            trigger_ts: Some("2026-11-01 10:05:00".into()),
            order_insert_ts: None,
            user_note: None,
            is_manual: false,
            execution_assessment: None,
        }
    }

    fn source(
        conditions: Vec<ConditionOrder>,
        history: Vec<TradeRecord>,
        positions: Vec<ManagedPosition>,
        entry_decisions: HashMap<String, Value>,
        strategy_states: HashMap<String, Value>,
    ) -> SignalTraceSource {
        SignalTraceSource {
            definition: strategy(),
            paused: false,
            conditions: Arc::new(
                conditions
                    .into_iter()
                    .map(|condition| (condition.id.clone(), condition))
                    .collect(),
            ),
            positions: Arc::new(
                positions
                    .into_iter()
                    .map(|position| (position.id.clone(), position))
                    .collect(),
            ),
            history: Arc::new(history),
            entry_decisions: Arc::new(entry_decisions),
            strategy_states: Arc::new(strategy_states),
        }
    }

    fn signal(event_id: i64, score: Option<f64>) -> SignalRef {
        SignalRef {
            event_id,
            symbol: "RB0".into(),
            direction: "up".into(),
            warning_ts: "2026-11-01 10:00:00".into(),
            entry_score: score,
        }
    }

    fn meta(created_at: i64) -> InstanceMeta<'static> {
        InstanceMeta {
            id: "default",
            name: "默认实例",
            created_at,
        }
    }

    #[test]
    fn opened_trade_keeps_full_lifecycle_and_r() {
        let index = build_index(source(
            vec![condition("c1", 7, ConditionState::Closed)],
            vec![trade(7, "c1")],
            vec![],
            HashMap::new(),
            HashMap::new(),
        ));
        let trace = trace_one(&index, meta(0), &signal(7, Some(3.2)), 0);
        assert_eq!(trace.status, "opened");
        assert_eq!(trace.r_multiple, Some(1.2));
        assert_eq!(trace.pnl_amount, Some(120.0));
        assert!(trace.timeline.iter().any(|node| node.stage == "fill"));
        assert!(trace.timeline.iter().any(|node| node.stage == "exit"));
        assert_eq!(
            trace.evidence.get("trade_id").and_then(Value::as_str),
            Some("t1")
        );
    }

    #[test]
    fn split_exit_legs_are_all_counted() {
        // 分批止盈：第一腿 1R 止盈 +100（先平），第二腿移动止损 -500（后平）。
        // 修复前只取平仓时间最晚的一腿，会把已经落袋的止盈腿整段丢掉。
        let mut first = trade(7, "c1");
        first.id = "t1".into();
        first.realized_pnl_pts = 10.0;
        first.realized_pnl_amount = 100.0;
        first.r_multiple = 1.0;
        first.exit_reason = "target_1r".into();
        first.exit_ts = "2026-11-01 11:00:00".into();
        let mut second = trade(7, "c1");
        second.id = "t2".into();
        second.realized_pnl_pts = -50.0;
        second.realized_pnl_amount = -500.0;
        second.r_multiple = -5.0;
        second.exit_reason = "stop".into();
        second.exit_ts = "2026-11-01 14:00:00".into();

        let index = build_index(source(
            vec![condition("c1", 7, ConditionState::Closed)],
            vec![first, second],
            vec![],
            HashMap::new(),
            HashMap::new(),
        ));
        let trace = trace_one(&index, meta(0), &signal(7, Some(3.2)), 0);
        assert_eq!(trace.pnl_amount, Some(-400.0));
        assert_eq!(trace.pnl_points, Some(-40.0));
        assert_eq!(trace.r_multiple, Some(-4.0));
        assert_eq!(trace.volume, Some(2));
        assert_eq!(trace.trade_count, 2);
        // 展示仍用最后一腿：出场原因、平仓时间取最晚的一笔。
        assert_eq!(trace.exit_reason.as_deref(), Some("stop"));
        assert_eq!(trace.closed_at.as_deref(), Some("2026-11-01 14:00:00"));

        let aggregate = summarize(&index, meta(0), &[signal(7, Some(3.2))], 0);
        assert_eq!(aggregate.opened, 1);
        assert_eq!(aggregate.total_r, Some(-4.0));
        assert_eq!(aggregate.avg_r, Some(-4.0));
    }

    #[test]
    fn fee_increments_follow_daily_reset() {
        // 券商回报的累计手续费每日结算后归零：同日取差值，跨日取当日累计。
        let samples = vec![
            (100, 10.0, "20260101".to_owned()),
            (200, 25.0, "20260101".to_owned()),
            (300, 0.0, "20260102".to_owned()),
            (400, 8.0, "20260102".to_owned()),
        ];
        let points = vec![(0usize, 150), (1, 250), (2, 350), (3, 450)];
        assert_eq!(
            fee_increments(&points, &samples),
            vec![(0, 10.0), (1, 15.0), (2, 0.0), (3, 8.0)]
        );
        // 分笔落在同一样本区间内时不再重复扣费。
        let points = vec![(0usize, 120), (1, 180)];
        assert_eq!(fee_increments(&points, &samples), vec![(0, 10.0), (1, 0.0)]);
        // 样本缺失时该笔不扣（返回项少于点数）。
        let points = vec![(0usize, 50)];
        assert!(fee_increments(&points, &samples).is_empty());
    }

    #[test]
    fn rejected_condition_reason_comes_from_entry_decision() {
        let mut entry_decisions = HashMap::new();
        entry_decisions.insert(
            "c1".to_string(),
            json!({"reason": "unfilled", "stage": "entry", "at": 1_700_000_100}),
        );
        let index = build_index(source(
            vec![condition("c1", 8, ConditionState::Rejected)],
            vec![],
            vec![],
            entry_decisions,
            HashMap::new(),
        ));
        let trace = trace_one(&index, meta(0), &signal(8, Some(3.0)), 0);
        assert_eq!(trace.status, "rejected");
        assert_eq!(trace.reason_code, "unfilled");
        assert_eq!(trace.reason_source, "condition");
    }

    #[test]
    fn eviction_drops_only_expired_indexes_and_preserves_inflight_evidence() {
        let cache = TraceCache::default();
        let mut row = condition("c", 7, ConditionState::Filled);
        let plan = &mut Arc::make_mut(row.frozen.as_mut().unwrap()).plan;
        plan.evidence.as_object_mut().unwrap().remove("entry_score");
        plan.evidence["source_evidence"] = json!({"entry_score": 4.25});
        let index = Arc::new(build_index(source(
            vec![row],
            vec![],
            vec![],
            HashMap::new(),
            HashMap::new(),
        )));
        let counts = (1, 0, false);
        cache.store("old", counts, index.clone());
        cache.store("fresh", counts, index.clone());
        let reader = cache.cached("old", counts).unwrap();
        cache.entries.lock().unwrap().get_mut("old").unwrap().built -= CACHE_TTL;
        assert_eq!(cache.evict_expired(), 1);
        assert_eq!(cache.evict_expired(), 0);
        assert!(cache.cached("old", counts).is_none());
        assert!(cache.cached("fresh", counts).is_some());
        let trace = trace_one(&reader, meta(0), &signal(7, None), 0);
        for (key, value) in [
            ("entry_score", 4.25),
            ("tick_size", 1.),
            ("multiplier", 10.),
            ("entry", 100.),
            ("stop", 90.),
            ("target", 120.),
            ("risk", 10.),
            ("score", 3.2),
            ("volume", 1.),
        ] {
            assert_eq!(trace.evidence[key].as_f64(), Some(value), "{key}");
        }
    }

    #[test]
    fn decision_without_condition_is_reported_with_its_reason() {
        let mut states = HashMap::new();
        states.insert(
            "1".to_string(),
            json!({
                "decisions": {
                    "RB0|up|2026-10-31 09:00:00|2026-10-31 13:00:00|2026-11-01 09:00:00|2026-11-01 10:00:00": {
                        "reason": "score_below_min",
                        "values": {"warning": {
                            "id": 9,
                            "symbol": "RB0",
                            "direction": "up",
                            "warning_ts": "2026-11-01 10:00:00",
                            "entry_score": 2.1,
                            "created_at_epoch": 1_700_000_000
                        }}
                    }
                }
            }),
        );
        let index = build_index(source(vec![], vec![], vec![], HashMap::new(), states));
        assert!(Arc::ptr_eq(
            &index.decisions[&9][0],
            index.decisions_by_key.values().next().unwrap(),
        ));
        let trace = trace_one(&index, meta(0), &signal(9, Some(2.1)), 0);
        assert_eq!(trace.evidence["warning_entry_score"], json!(2.1));
        assert_eq!(trace.status, "rejected");
        assert_eq!(trace.reason_code, "score_below_min");
        assert_eq!(trace.reason_source, "decision");
    }

    #[test]
    fn decision_without_event_id_falls_back_to_symbol_direction_and_warning_time() {
        let mut states = HashMap::new();
        states.insert(
            "1".to_string(),
            json!({
                "decisions": {
                    "RB0|up|2026-10-31 09:00:00|2026-10-31 13:00:00|2026-11-01 09:00:00|2026-11-01 10:00:00": {
                        "reason": "risk_ticks_below_min",
                        "values": {"created_at_epoch": 1_700_000_000}
                    }
                }
            }),
        );
        let index = build_index(source(vec![], vec![], vec![], HashMap::new(), states));
        let trace = trace_one(&index, meta(0), &signal(10, Some(3.0)), 0);
        assert_eq!(trace.status, "rejected");
        assert_eq!(trace.reason_code, "risk_ticks_below_min");
        assert_eq!(trace.reason_source, "decision");
    }

    #[test]
    fn condition_without_event_id_uses_frozen_evidence_id() {
        let mut condition = condition("c1", 11, ConditionState::Expired);
        condition.event_id = None;
        let index = build_index(source(
            vec![condition],
            vec![],
            vec![],
            HashMap::new(),
            HashMap::new(),
        ));
        let trace = trace_one(&index, meta(0), &signal(11, Some(3.0)), 0);
        assert_eq!(trace.status, "expired");
        assert_eq!(trace.condition_id.as_deref(), Some("c1"));
    }

    #[test]
    fn warning_before_instance_creation_is_not_a_missed_entry() {
        let index = build_index(source(
            vec![],
            vec![],
            vec![],
            HashMap::new(),
            HashMap::new(),
        ));
        let created = parse_shanghai("2026-11-02 00:00:00").unwrap();
        let trace = trace_one(&index, meta(created), &signal(12, Some(3.0)), 0);
        assert_eq!(trace.status, "not_routed");
        assert_eq!(trace.reason_code, "not_routed_before_instance");
        assert_eq!(trace.reason_source, "inferred");
    }

    #[test]
    fn score_below_minimum_is_inferred_for_non_p4() {
        let index = build_index(source(
            vec![],
            vec![],
            vec![],
            HashMap::new(),
            HashMap::new(),
        ));
        let trace = trace_one(&index, meta(0), &signal(13, Some(2.0)), 0);
        assert_eq!(trace.status, "not_routed");
        assert_eq!(trace.reason_code, "not_routed_score_below_min");
    }

    #[test]
    fn summary_counts_opened_rejected_and_unrouted() {
        let mut entry_decisions = HashMap::new();
        entry_decisions.insert(
            "c2".to_string(),
            json!({"reason": "unfilled", "stage": "entry"}),
        );
        let index = build_index(source(
            vec![
                condition("c1", 7, ConditionState::Closed),
                condition("c2", 8, ConditionState::Rejected),
            ],
            vec![trade(7, "c1")],
            vec![],
            entry_decisions,
            HashMap::new(),
        ));
        let signals = vec![
            signal(7, Some(3.2)),
            signal(8, Some(3.0)),
            signal(9, Some(1.0)),
        ];
        let aggregate = summarize(&index, meta(0), &signals, 0);
        assert_eq!(aggregate.total, 3);
        assert_eq!(aggregate.opened, 1);
        assert_eq!(aggregate.rejected, 1);
        assert_eq!(aggregate.not_routed, 1);
        assert_eq!(aggregate.win_rate, Some(1.0));
        assert_eq!(aggregate.avg_r, Some(1.2));
        assert_eq!(aggregate.reason_counts.get("unfilled"), Some(&1));
        assert_eq!(
            aggregate.reason_counts.get("not_routed_score_below_min"),
            Some(&1)
        );
    }

    #[test]
    fn open_position_is_holding_not_settled() {
        let index = build_index(source(
            vec![condition("c1", 14, ConditionState::Filled)],
            vec![],
            vec![position(14, "c1")],
            HashMap::new(),
            HashMap::new(),
        ));
        let trace = trace_one(&index, meta(0), &signal(14, Some(3.2)), 0);
        assert_eq!(trace.status, "holding");
        assert_eq!(trace.entry_price, Some(101.0));
        assert_eq!(trace.r_multiple, None);
    }

    #[test]
    fn triggered_ids_only_include_opened_or_holding() {
        let index = build_index(source(
            vec![
                condition("c1", 7, ConditionState::Filled),
                condition("c2", 8, ConditionState::Pending),
                condition("c3", 9, ConditionState::Rejected),
            ],
            vec![trade(7, "c1")],
            vec![position(7, "c1"), position(10, "c4")],
            HashMap::new(),
            HashMap::new(),
        ));
        let ids = triggered_ids_in_index(&index, meta(0), 0);
        assert!(ids.contains(&7), "成交信号算已触发");
        assert!(!ids.contains(&8), "仅等待触发的条件不算已触发");
        assert!(!ids.contains(&9), "被拒条件不算已触发");
        assert!(ids.contains(&10), "未平仓持仓算已触发");
    }
}
