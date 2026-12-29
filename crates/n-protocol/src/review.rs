//! Versioned, fixed-one-lot review contract. Independent of legacy review DTOs.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROFILE: &str = "review-fixed-one-r-5m-v1";
pub const COST_VERSION: &str = "roundtrip-2.5tick-including-2tick-slip-v1";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewFilters {
    pub symbols: Vec<String>,
    pub directions: Vec<String>,
    pub levels: Vec<String>,
    pub grades: Vec<String>,
    pub states: Vec<String>,
    pub outcomes: Vec<String>,
    pub exit_reasons: Vec<String>,
    pub terminal_reasons: Vec<String>,
    pub score_metric: Option<String>,
    pub score_min: Option<f64>,
    pub score_max: Option<f64>,
    pub score_status: Option<String>,
    pub time_field: Option<String>,
    pub time_start: Option<String>,
    pub time_end: Option<String>,
    /// 时间范围左端是否含边界；None 按前闭处理。
    pub time_start_inclusive: Option<bool>,
    /// 时间范围右端是否含边界；None 按后开处理。
    pub time_end_inclusive: Option<bool>,
    pub sessions: Vec<ReviewSession>,
    pub sample_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation_group: Option<String>,
    /// 只保留至少有一个策略实例已开仓或持仓的信号。
    /// 前端只需传布尔值；服务端按实例轨迹解析为 `resolved_triggered_ids`。
    pub instance_triggered: bool,
    /// 多选触发来源组合过滤：可包含 `"benchmark"`（基准回放触发）及任意实盘实例 ID。
    pub triggered_sources: Vec<String>,
    /// 多选触发来源组合模式：false=任一命中（并集），true=全部命中（交集）。
    pub triggered_match_all: bool,
    /// 服务端展开后的白名单。`None` 表示未启用；`Some(ids)` 表示按 ids 过滤，空集合即零结果。
    /// 由服务端覆盖写入，前端传入的值会被忽略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_triggered_ids: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReviewSession {
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewQuery {
    pub filters: ReviewFilters,
    pub sort_by: Option<String>,
    pub descending: Option<bool>,
    pub page_size: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewPageRequest {
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewBucket {
    pub label: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewTimeBucket {
    pub label: String,
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewAggregateRequest {
    pub snapshot_id: String,
    pub dimensions: Vec<String>,
    #[serde(default)]
    pub score_buckets: Vec<ReviewBucket>,
    #[serde(default)]
    pub time_buckets: Vec<ReviewTimeBucket>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewPlan {
    pub entry: Option<f64>,
    pub stop: Option<f64>,
    pub reference_target: Option<f64>,
    pub risk: Option<f64>,
    pub rr: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContinuationStats {
    pub group: String,
    pub environment: String,
    pub warnings: usize,
    pub fills: usize,
    pub excluded: usize,
    pub waiting: usize,
    pub missing: usize,
    pub complete: usize,
    pub hits: usize,
    pub sustained: usize,
    pub before_s1: usize,
    pub before_s1_hits: usize,
    pub settled: usize,
    pub estimated: usize,
    pub mean_r: Option<f64>,
    pub median_r: Option<f64>,
    pub net: Option<f64>,
    pub without_top3: Option<f64>,
}

/// Immutable warning features. All distances use warning-time ATR14.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Continuation {
    pub version: String,
    pub observed_at: String,
    pub group: String,
    pub entry_score: f64,
    pub reason: Option<String>,
    pub atr14: Option<f64>,
    pub a_atr: Option<f64>,
    pub speed: Option<f64>,
    pub retracement: Option<f64>,
    pub b_bars: i64,
    pub b_atr: Option<f64>,
    pub space: Option<f64>,
    pub efficiency: Option<f64>,
    pub volume_ratio: Option<f64>,
    pub volatility_ratio: Option<f64>,
    pub s1: f64,
    pub entry: f64,
    pub stop: f64,
    pub a_bars: i64,
    pub follow: Option<ContinuationFollow>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContinuationDecision {
    pub strategy: String,
    pub version: String,
    pub revision: String,
    pub status: String,
    pub reason: String,
    pub net_rr: Option<f64>,
    pub failures: Vec<String>,
    pub fill_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContinuationFollow {
    pub decisions: BTreeMap<String, ContinuationDecision>,
    pub trade: Option<ContinuationTrade>,
    pub window: String,
    pub missing: Option<String>,
    pub closes: Vec<ContinuationClose>,
    pub first_hit: Option<usize>,
    pub max_extension: Option<f64>,
    pub eighth: Option<f64>,
    pub hit_timing: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContinuationClose {
    pub ts: String,
    pub close: f64,
    pub extension: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContinuationTrade {
    pub contract: String,
    pub market_symbol: Option<String>,
    pub open_ts: String,
    pub fill: f64,
    pub at_s1: bool,
    pub stop: f64,
    pub volume: i32,
    pub mfe_r: f64,
    pub mae_r: f64,
    pub peak: f64,
    pub peak_extension: Option<f64>,
    pub exit_ts: Option<String>,
    pub exits: Vec<String>,
    pub risk_cash: Option<f64>,
    pub gross: Option<f64>,
    pub fees: Option<f64>,
    pub fee_source: String,
    pub net: Option<f64>,
    pub net_r: Option<f64>,
    pub included: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergyTrigger {
    pub instance_id: String,
    pub strategy_id: String,
    pub trigger_ts: String,
    pub bar_end: Option<String>,
    pub er23: Option<f64>,
    pub peer_pct: Option<f64>,
    pub regime: Option<String>,
}

/// Observation only. Returns are percentage points, efficiency is a ratio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyRegime {
    pub version: String,
    pub observed_at: String,
    pub as_of: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub efficiency: Option<f64>,
    /// Cumulative mean log return in percentage points, excluding the keyed symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers_pct: Option<BTreeMap<String, f64>>,
    pub reversed: Option<bool>,
    /// Older opening first.
    pub openings: Vec<(String, f64)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_regime: Option<EnergyRegime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<Continuation>,
    pub event_id: i64,
    pub result_version: String,
    pub family_id: i64,
    pub family_size: usize,
    pub symbol: String,
    pub direction: String,
    pub level: String,
    pub grade: String,
    pub warning_ts: String,
    pub entry_ts: Option<String>,
    pub exit_ts: Option<String>,
    pub state: String,
    pub exit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_ts: Option<String>,
    pub terminal_reason: Option<String>,
    pub scores: BTreeMap<String, Option<f64>>,
    pub score_status: String,
    #[serde(default)]
    pub score_explanations: Vec<String>,
    #[serde(default)]
    pub plan: ReviewPlan,
    #[serde(default)]
    pub entry_price: Option<f64>,
    #[serde(default)]
    pub exit_price: Option<f64>,
    #[serde(default)]
    pub mfe: Option<ReviewExcursion>,
    #[serde(default)]
    pub mae: Option<ReviewExcursion>,
    pub risk_points: Option<f64>,
    pub risk_amount: Option<f64>,
    pub gross_amount: Option<f64>,
    pub net_amount: Option<f64>,
    pub gross_r: Option<f64>,
    pub net_r: Option<f64>,
    pub mfe_r: Option<f64>,
    pub mae_r: Option<f64>,
    pub mfe_amount: Option<f64>,
    pub mae_amount: Option<f64>,
    pub bars_held: usize,
    pub wait_bars: usize,
    pub coverage: Vec<String>,
    pub diagnostics: BTreeMap<String, Option<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewMetric {
    pub value: Option<f64>,
    pub n: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewStatistics {
    pub count: usize,
    pub counts: BTreeMap<String, usize>,
    pub metrics: BTreeMap<String, ReviewMetric>,
    pub gross_r_histogram: BTreeMap<String, usize>,
    /// 净R分布；与毛R分开，避免把成本口径混在一起。
    #[serde(default)]
    pub net_r_histogram: BTreeMap<String, usize>,
    pub mfe_r_histogram: BTreeMap<String, usize>,
    pub mae_r_histogram: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewGroup {
    pub key: Vec<String>,
    pub statistics: ReviewStatistics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewEquityPoint {
    pub event_id: i64,
    pub exit_ts: String,
    pub gross_amount: Option<f64>,
    pub net_amount: Option<f64>,
    pub gross_r: Option<f64>,
    pub net_r: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewItemsPage {
    pub snapshot_id: String,
    pub revision: i64,
    pub total: usize,
    pub items: Vec<ReviewSummary>,
    pub next_cursor: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewQueryResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continuation_stats: Vec<ContinuationStats>,
    #[serde(flatten)]
    pub page: ReviewItemsPage,
    pub expires_at: String,
    pub raw_count: usize,
    pub deduplicated_count: usize,
    pub scored: usize,
    pub unscored: usize,
    pub overview: ReviewStatistics,
    pub groups: BTreeMap<String, Vec<ReviewGroup>>,
    pub equity: Vec<ReviewEquityPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewAggregateResponse {
    pub snapshot_id: String,
    pub groups: Vec<ReviewGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewLifecycleNode {
    pub sequence: usize,
    pub stage: String,
    pub occurred_at: String,
    pub known_at: String,
    pub recorded_at: String,
    pub origin: String,
    pub comment: String,
    pub evidence: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewExcursion {
    pub r: Option<f64>,
    pub amount: Option<f64>,
    pub price: Option<f64>,
    pub interval_start: Option<String>,
    pub interval_end: Option<String>,
    pub lower_r: Option<f64>,
    pub upper_r: Option<f64>,
    pub precision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewHoldingPoint {
    pub sequence: usize,
    pub interval_start: String,
    pub interval_end: String,
    pub price: f64,
    pub floating_r: Option<f64>,
    pub floating_amount: Option<f64>,
    pub mfe: ReviewExcursion,
    pub mae: ReviewExcursion,
    pub bars_held: usize,
    pub hold_score: Option<f64>,
    pub checks: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewResultDetail {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub energy_triggers: Vec<EnergyTrigger>,
    /// 存储时被剥离（与 summary_json 重复），读取时从 review_results.summary_json 回填。
    #[serde(default)]
    pub summary: ReviewSummary,
    pub profile: String,
    pub cost_version: String,
    pub source_minutes: usize,
    pub origin: String,
    pub input_hash: String,
    pub calendar_version: String,
    pub parameter_hash: String,
    pub computed_at: String,
    pub multiplier: Option<f64>,
    pub multiplier_source: String,
    pub entry_price: Option<f64>,
    pub exit_price: Option<f64>,
    pub cost: serde_json::Value,
    pub original_event: serde_json::Value,
    /// 不再随 detail_json 落库，读取时按 event_id 从 signal_quality_evaluations 取回。
    #[serde(default)]
    pub quality: Option<crate::quality::SignalQualityDto>,
    pub review_scores: Option<crate::quality::ReviewScoreDto>,
    /// 生命周期节点单独存 review_nodes，detail_json 中恒为空。
    #[serde(default)]
    pub lifecycle: Vec<ReviewLifecycleNode>,
    pub mfe: ReviewExcursion,
    pub mae: ReviewExcursion,
    pub holding_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewHoldingPage {
    pub event_id: i64,
    pub result_version: String,
    pub total: usize,
    pub items: Vec<ReviewHoldingPoint>,
    pub next_cursor: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewRebuildRequest {
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewJob {
    pub id: String,
    pub status: String,
    pub origin: String,
    pub total_symbols: usize,
    pub completed_symbols: usize,
    pub processed_signals: usize,
    pub coverage: BTreeMap<String, usize>,
    pub errors: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub revision: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewMetadata {
    pub profile: String,
    pub cost_version: String,
    pub timezone: String,
    pub revision: i64,
    pub symbols: Vec<String>,
    pub states: Vec<String>,
    pub exit_reasons: BTreeMap<String, String>,
    pub terminal_reasons: BTreeMap<String, String>,
    pub score_ranges: BTreeMap<String, [f64; 2]>,
    pub dimensions: Vec<String>,
    pub coverage: BTreeMap<String, usize>,
    pub jobs: Vec<ReviewJob>,
}

/// 复盘信号在策略实例侧的定位信息。
///
/// 只读接口使用该结构匹配实例条件、持仓、成交与策略决策；
/// `entry_score` 是复盘摘要里的旧入场分（0–5），用于推断“评分门槛未路由”。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignalRef {
    pub event_id: i64,
    pub symbol: String,
    pub direction: String,
    pub warning_ts: String,
    pub entry_score: Option<f64>,
}

impl SignalRef {
    /// 复盘摘要 → 实例轨迹查询入参；只用旧入场分推断评分门槛。
    pub fn from_summary(summary: &ReviewSummary) -> Self {
        Self {
            event_id: summary.event_id,
            symbol: summary.symbol.clone(),
            direction: summary.direction.clone(),
            warning_ts: summary.warning_ts.clone(),
            entry_score: summary.scores.get("old").copied().flatten(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceNode {
    pub stage: String,
    pub at: String,
    pub title: String,
    pub detail: String,
    pub tone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceTrace {
    pub instance_id: String,
    pub instance_name: String,
    pub strategy_id: String,
    pub strategy_version: String,
    /// opened | holding | conditional | rejected | expired | not_routed | unknown
    pub status: String,
    /// 机器可读原因码；前端负责中文文案与配色。
    pub reason_code: String,
    /// 条件备注或计划原因原文，可能为空。
    pub reason_text: String,
    /// trade | position | condition | decision | inferred | none
    pub reason_source: String,
    pub event_id: i64,
    pub symbol: String,
    pub direction: String,
    pub condition_id: Option<String>,
    pub condition_state: Option<String>,
    pub opened_at: Option<String>,
    pub closed_at: Option<String>,
    pub entry_price: Option<f64>,
    pub exit_price: Option<f64>,
    pub volume: Option<i32>,
    pub r_multiple: Option<f64>,
    pub pnl_amount: Option<f64>,
    pub pnl_points: Option<f64>,
    pub bars_held: Option<usize>,
    pub exit_reason: Option<String>,
    pub mfe_r: Option<f64>,
    pub mae_r: Option<f64>,
    pub trade_count: usize,
    pub condition_count: usize,
    pub timeline: Vec<ReviewInstanceNode>,
    pub evidence: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceBrief {
    pub instance_id: String,
    pub instance_name: String,
    pub strategy_id: String,
    pub status: String,
    pub reason_code: String,
    /// 条件备注或计划原因原文，可能为空；列表徽标据此把原因码说成人话。
    pub reason_text: String,
    pub r_multiple: Option<f64>,
    pub opened_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewSignalInstances {
    pub event_id: i64,
    pub warning_ts: String,
    pub symbol: String,
    pub direction: String,
    pub generated_at: String,
    /// 服务端没有实例管理器时为 false；客户端应展示“实例对照不可用”而不是报错。
    pub available: bool,
    pub instances: Vec<ReviewInstanceTrace>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewInstanceBatchRequest {
    pub signals: Vec<SignalRef>,
    pub refresh: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceBatchResponse {
    pub generated_at: String,
    pub available: bool,
    pub items: BTreeMap<i64, Vec<ReviewInstanceBrief>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewInstanceSummaryRequest {
    pub snapshot_id: String,
    /// 为空表示快照内全部信号。
    pub event_ids: Vec<i64>,
    pub refresh: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceAggregate {
    pub instance_id: String,
    pub instance_name: String,
    pub strategy_id: String,
    pub total: usize,
    pub opened: usize,
    pub holding: usize,
    pub conditional: usize,
    pub rejected: usize,
    pub expired: usize,
    pub not_routed: usize,
    pub unknown: usize,
    pub opened_rate: Option<f64>,
    pub win_rate: Option<f64>,
    pub avg_r: Option<f64>,
    pub total_r: Option<f64>,
    pub reason_counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceSummaryResponse {
    pub generated_at: String,
    pub available: bool,
    pub total_signals: usize,
    pub instances: Vec<ReviewInstanceAggregate>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewInstanceOverviewRequest {
    pub snapshot_id: String,
    pub instance_id: String,
    pub dimension: Option<String>,
    pub refresh: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewInstanceOverviewResponse {
    pub generated_at: String,
    pub available: bool,
    pub instance_id: String,
    pub instance_name: String,
    pub strategy_id: String,
    pub total_signals: usize,
    pub overview: ReviewStatistics,
    pub equity: Vec<ReviewEquityPoint>,
    pub groups: BTreeMap<String, Vec<ReviewGroup>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStrategy {
    NPattern,
    KeyZone,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    Independent,
    Continuous,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyReviewQuery {
    pub strategy: ReviewStrategy,
    pub mode: ReviewMode,
    pub symbol: Option<String>,
    pub direction: Option<String>,
    pub from: Option<String>,
    pub through: Option<String>,
    pub state: Option<String>,
    pub revision: Option<i64>,
    #[serde(default)]
    pub offset: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyReviewItem {
    pub key: String,
    pub blocked_by: Option<String>,
    pub summary: ReviewSummary,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyReviewPage {
    pub revision: i64,
    pub total: i64,
    pub closed: i64,
    pub skipped: i64,
    pub net_r: Option<f64>,
    pub items: Vec<StrategyReviewItem>,
}
