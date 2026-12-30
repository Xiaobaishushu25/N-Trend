use anyhow::Result;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};

use super::broker::BrokerClient;
#[path = "execution_clock.rs"]
mod clock;
pub use clock::{ExecutionClock, ReplayClock};
#[path = "execution_replay.rs"]
mod execution_replay;
#[path = "execution_store.rs"]
mod execution_store;
use execution_store::ExecutionStore;
#[path = "execution_timing.rs"]
mod execution_timing;
#[path = "quote_index.rs"]
mod quote_index;
pub use quote_index::QuoteRoutingSnapshot;
use super::client::CtpTraderClient;
use super::model::*;
use super::overnight::{append_snapshot_jsonl, check_pre_close_checkpoint, OvernightSnapshot};
use super::signal_trace::SignalTraceSource;
use super::strategy::*;
use crate::analyze::model::Dir;
pub use execution_timing::ExecutionTimings;
use std::sync::Arc;

#[path = "execution_safety.rs"]
mod execution_safety;
#[path = "execution_snapshot.rs"]
mod execution_snapshot;
pub use execution_snapshot::ExecutionSnapshotCache;
#[path = "execution_settlement.rs"]
mod execution_settlement;
#[path = "execution_versions.rs"]
mod execution_versions;
pub use execution_settlement::SettlementReply;
#[path = "execution_retracement_shadow.rs"]
mod execution_retracement_shadow;
pub use execution_retracement_shadow::RetracementExecution;
#[path = "execution_trade_time.rs"]
mod execution_trade_time;
#[path = "p3_stall.rs"]
mod p3_stall;
#[path = "target_ak.rs"]
mod target_ak;
#[path = "strategy_runtime.rs"]
mod strategy_runtime;
#[path = "signal_runtime.rs"]
mod signal_runtime;
pub use execution_trade_time::normalize_archive as normalize_execution_archive;
#[cfg(test)]
#[path = "execution_guard_tests.rs"]
mod guard_tests;
#[cfg(test)]
#[path = "execution_trade_time_tests.rs"]
mod trade_time_tests;

const MARKET_CONNECTION_ERROR: &str = "执行行情连接中断，暂停新报单并保留未完成任务";
/// 拒单退避持续不解除时的告警间隔（秒）。退避本身永不按时间放行，
/// 这个节流只负责把"卡住"写进日志，不影响报单决策。
const REJECTION_WAIT_ALERT_SECONDS: i64 = 300;
/// 退避备注的前缀；报单真正放出时据此清掉过期文案。
const REJECTION_HOLD_PREFIX: &str = "报单被拒：";
/// 退出受阻备注的前缀。与拒单前缀分开，复盘时能直接区分"没报出去"和"报了被拒"。
const EXIT_BLOCK_PREFIX: &str = "退出受阻：";
/// 退出受阻告警的节流间隔（秒）。文案本身保持稳定（不带秒数），避免每轮 save。
const EXIT_BLOCK_ALERT_SECONDS: i64 = 60;
/// 撮合冻结窗口：交易所开盘集合竞价的撮合分钟（08:59 / 20:59）。
/// 这两个分钟内报单一律被拒（今晚 20:59:06 的 fu2701 就是这么废掉的）。
const AUCTION_FROZEN_HOURS: [u32; 2] = [8, 20];
const AUCTION_FROZEN_MINUTE: u32 = 59;
/// 允许走保护价（涨跌停）的退出原因：只覆盖止损/保护类。
/// 止盈（`target*`）、人工（`manual*`）、减仓（`risk_budget`）绝不适用——
/// 它们的限价单被卡住时用跌停价强平，会把盈利单做成亏损单。
const PROTECTIVE_EXIT_REASONS: &[&str] = &[
    "stop",
    "stop_before_entry",
    "trailing",
    "breakeven",
    "s1_lock",
    "no_follow_stop",
    super::candidates::p4::AK_STOP,
    "no_follow",
    "market_gap",
    "late_entry_fill",
];

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum EntryPriceCheckPhase {
    TriggerQuote,
    PreSubmitQuote,
    ProposedLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionTier {
    /// 大仓位：2手，评分 >= 3.5；首手1R兑现，次手1.6R起按最高浮盈回撤0.8R追踪。
    Large,
    /// 小仓位：1手，评分 2.5 ~ 3.5，采用 1:1 盈亏比固定止盈 (达1.0R即止盈)
    Small,
}

impl PositionTier {
    pub fn default_volume(&self) -> i32 {
        match self {
            PositionTier::Large => 2,
            PositionTier::Small => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionClass {
    Normal,
    ManualIntervention,
    InfrastructureIncident,
    BrokerReconciliation,
    Unreviewed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationStatus {
    Included,
    Excluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentActor {
    System,
    Operator,
    LegacyMigration,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionAssessment {
    pub execution_class: ExecutionClass,
    pub evaluation_status: EvaluationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub classified_at: i64,
    pub classified_by: AssessmentActor,
}

impl ExecutionAssessment {
    fn new(
        execution_class: ExecutionClass,
        evaluation_status: EvaluationStatus,
        classified_at: i64,
        classified_by: AssessmentActor,
    ) -> Self {
        Self {
            execution_class,
            evaluation_status,
            incident_id: None,
            note: None,
            classified_at,
            classified_by,
        }
    }

    fn normal(classified_at: i64, classified_by: AssessmentActor) -> Self {
        Self::new(
            ExecutionClass::Normal,
            EvaluationStatus::Included,
            classified_at,
            classified_by,
        )
    }

    fn excluded(
        execution_class: ExecutionClass,
        classified_at: i64,
        classified_by: AssessmentActor,
    ) -> Self {
        Self::new(
            execution_class,
            EvaluationStatus::Excluded,
            classified_at,
            classified_by,
        )
    }

    pub fn is_included(&self) -> bool {
        self.evaluation_status == EvaluationStatus::Included
    }

    fn same_decision(&self, other: &Self) -> bool {
        self.execution_class == other.execution_class
            && self.evaluation_status == other.evaluation_status
            && self.incident_id == other.incident_id
            && self.note == other.note
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionIncident {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: i64,
    pub created_by: AssessmentActor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentTargetKind {
    Order,
    Position,
    Trade,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionAssessmentAudit {
    pub target_kind: AssessmentTargetKind,
    pub target_id: String,
    pub before: Option<ExecutionAssessment>,
    pub after: ExecutionAssessment,
    pub changed_at: i64,
    pub changed_by: AssessmentActor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionState {
    Pending,
    WaitingConfirm,
    Triggered,
    Filled,
    Expired,
    Canceled,
    Invalidated,
    Working,
    PartFilled,
    Closing,
    Closed,
    Rejected,
    Unknown,
}

impl ConditionState {
    /// 入场流程已终结：不可能再产生委托，也不再索要实时行情。
    /// 曾漏掉 `Rejected`，导致早已拒绝且未成交的条件单长期占着 L1 合约。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Closed | Self::Canceled | Self::Expired | Self::Invalidated | Self::Rejected
        )
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ConditionOrder {
    #[serde(default)]
    pub frozen: Option<Arc<FrozenPlan>>,
    #[serde(default, flatten)]
    pub origin: TradeOrigin,
    pub id: String,
    pub event_id: Option<i64>,
    pub symbol: String,
    pub instrument_id: String,
    pub direction: String, // "up" / "down"
    pub tier: PositionTier,
    pub entry_price: f64,
    pub stop_price: f64,
    pub target_price: f64,
    pub risk: f64,
    pub score: f64,
    pub volume: i32,
    pub warning_bar_ts: String,
    #[serde(default)]
    pub trigger_ts: Option<String>,
    pub bars_waited: usize,
    pub max_wait_bars: usize,
    pub state: ConditionState,
    pub created_at: i64,
    pub note: String,
}

impl ConditionOrder {
    fn blocked_s1_wick_ratio(
        &self,
        registry: &StrategyRegistry,
        proposed_price: f64,
        lots: i32,
    ) -> Option<f64> {
        let frozen = self.frozen.as_ref()?;
        if !frozen.execution.filter_long_s1_wick {
            return None;
        }
        let evidence = frozen
            .plan
            .evidence
            .get("source_evidence")
            .filter(|source| source.is_object())
            .unwrap_or(&frozen.plan.evidence);
        let ratio = evidence["s1_wick_ratio"].as_f64()?;
        let s1 = evidence["s1_price"].as_f64()?;
        let sign = if self.direction == "up" { 1.0 } else { -1.0 };
        let target_distance = (s1 - proposed_price) * sign;
        let risk = (proposed_price - self.stop_price) * sign;
        if !(0.5 - 1e-9..=1.0).contains(&ratio)
            || (self.target_price - s1).abs() > 1e-6
            || target_distance <= 0.0
            || risk <= 0.0
        {
            return None;
        }
        let s1_applies = registry
            .exit(&frozen.definition.exit_policy)
            .ok()?
            .s1_filter()
            .applies(&frozen.definition, self.tier, lots, target_distance, risk);
        s1_applies.then_some(ratio)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ManagedPosition {
    #[serde(default, flatten)]
    pub origin: TradeOrigin,
    pub id: String,
    pub condition_order_id: String,
    pub symbol: String,
    pub instrument_id: String,
    pub direction: String, // "up" / "down"
    pub tier: PositionTier,
    pub fill_price: f64,
    pub initial_stop_price: f64,
    pub target_price: f64,
    pub risk: f64,
    pub volume: i32,
    pub open_ts: String,
    pub bars_held: usize,
    pub max_mfe_r: f64,
    pub max_mae_r: f64,
    /// Legacy wire field: 0 = initial stop, 1 = breakeven, >= 2 = trailing active.
    pub trailing_grade: usize,
    pub current_stop_price: f64,
    pub lot1_closed: bool,
    pub exit_reason: Option<String>,
    pub exit_price: Option<f64>,
    pub is_closed: bool,
    pub realized_pnl_pts: Option<f64>,
    pub r_multiple: Option<f64>,
    #[serde(default)]
    pub event_id: Option<i64>,
    #[serde(default)]
    pub planned_entry_price: Option<f64>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub warning_bar_ts: Option<String>,
    #[serde(default)]
    pub trigger_ts: Option<String>,
    #[serde(default)]
    pub order_insert_ts: Option<String>,
    #[serde(default)]
    pub user_note: Option<String>,
    #[serde(default)]
    pub is_manual: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_assessment: Option<ExecutionAssessment>,
}

impl ManagedPosition {
    pub fn is_strategy_evaluation_included(&self) -> bool {
        self.execution_assessment
            .as_ref()
            .map(ExecutionAssessment::is_included)
            .unwrap_or(!self.is_manual)
    }

    fn assessment_for_close(
        &self,
        fallback: ExecutionClass,
        classified_at: i64,
    ) -> ExecutionAssessment {
        if let Some(existing) = self.execution_assessment.as_ref().filter(|assessment| {
            assessment.execution_class == ExecutionClass::InfrastructureIncident
        }) {
            return existing.clone();
        }
        match fallback {
            ExecutionClass::Normal => self.execution_assessment.clone().unwrap_or_else(|| {
                ExecutionAssessment::normal(classified_at, AssessmentActor::System)
            }),
            class => ExecutionAssessment::excluded(class, classified_at, AssessmentActor::System),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TradeRecord {
    #[serde(default, flatten)]
    pub origin: TradeOrigin,
    #[serde(default)]
    pub signal_evidence: Option<serde_json::Value>,
    pub id: String,
    pub condition_order_id: String,
    pub symbol: String,
    pub instrument_id: String,
    pub direction: String,
    pub tier: PositionTier,
    pub volume: i32,
    pub fill_price: f64,
    pub exit_price: f64,
    pub risk: f64,
    pub initial_stop_price: f64,
    pub target_price: f64,
    pub open_ts: String,
    pub exit_ts: String,
    pub exit_reason: String, // "stop", "trailing", "target_1r", "no_follow", "target_s1", "time_exit", "manual"
    pub realized_pnl_pts: f64,
    #[serde(default)]
    pub realized_pnl_amount: f64,
    pub r_multiple: f64,
    pub max_mfe_r: f64,
    pub max_mae_r: f64,
    pub bars_held: usize,
    #[serde(default)]
    pub event_id: Option<i64>,
    #[serde(default)]
    pub planned_entry_price: Option<f64>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub warning_bar_ts: Option<String>,
    #[serde(default)]
    pub trigger_ts: Option<String>,
    #[serde(default)]
    pub order_insert_ts: Option<String>,
    #[serde(default)]
    pub user_note: Option<String>,
    #[serde(default)]
    pub is_manual: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_assessment: Option<ExecutionAssessment>,
}

impl TradeRecord {
    pub fn effective_execution_class(&self) -> ExecutionClass {
        self.execution_assessment
            .as_ref()
            .map(|assessment| assessment.execution_class)
            .unwrap_or_else(|| {
                if self.id.is_empty() || self.exit_reason.is_empty() {
                    ExecutionClass::Unreviewed
                } else if self.id.starts_with("sync_broker:")
                    || self.exit_reason == "reconciled_broker"
                {
                    ExecutionClass::BrokerReconciliation
                } else if self.is_manual
                    || self.id.starts_with("manual_close:")
                    || self.id.starts_with("manual_flatten:")
                    || self.exit_reason == "external_manual"
                    || self.exit_reason.starts_with("manual")
                {
                    ExecutionClass::ManualIntervention
                } else {
                    ExecutionClass::Normal
                }
            })
    }

    pub fn is_strategy_evaluation_included(&self) -> bool {
        self.execution_assessment
            .as_ref()
            .map(ExecutionAssessment::is_included)
            .unwrap_or_else(|| self.effective_execution_class() == ExecutionClass::Normal)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct TradeStatistics {
    pub total_trades: usize,
    pub win_trades: usize,
    pub loss_trades: usize,
    pub win_rate_pct: f64,
    pub total_r: f64,
    pub avg_r: f64,
    pub profit_factor: f64,
    pub large_trades_count: usize,
    pub small_trades_count: usize,
    pub exit_reason_breakdown: HashMap<String, usize>,
    #[serde(default)]
    pub total_pnl: f64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct ExecutionQualitySummary {
    pub included_count: usize,
    pub excluded_count: usize,
    pub unreviewed_count: usize,
    pub excluded_pnl: f64,
    pub incident_pnl: f64,
    pub by_class: HashMap<String, usize>,
}

#[derive(Debug, Clone, Default)]
pub struct ReconcileEvents {
    pub fills: Vec<crate::notify::email::LiveTradeOpenNotice>,
    pub closes: Vec<crate::notify::email::LiveTradeCloseNotice>,
    pub account: Option<TraderAccount>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QuoteSource {
    Tianqin,
    #[default]
    Ctp,
}

/// 盘口失效时平仓通道的开关（方案 §3.1.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleQuoteExit {
    /// 完全不介入：盘口失效即等待行情恢复。
    Off,
    /// 只写备注与告警，不改变报单行为（默认）。先观察几天告警质量再逐账户打开。
    #[default]
    AlertOnly,
    /// 止损类退出改用涨跌停保护价，保证成交优先于价格。
    ProtectiveLimit,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionConfig {
    pub mode: ExecutionMode,
    pub max_risk_percent: f64,
    pub default_large_volume: i32,
    pub default_small_volume: i32,
    pub daily_loss_limit_r: f64,
    #[serde(default = "default_wait")]
    pub order_wait_seconds: u64,
    #[serde(default)]
    pub entry_offset_ticks: u32,
    /// 出场在对手价上的让价 tick 数（旧字段 slippage_ticks）。
    #[serde(default = "default_slippage", alias = "slippage_ticks")]
    pub exit_offset_ticks: u32,
    /// 相对信号入场价的最大追价 tick 数；0 表示只受 0.2R 保护。
    #[serde(default)]
    pub max_chase_ticks: u32,
    /// 入场挂单最长等待秒数；到期撤单结束，不向上重报。
    #[serde(default = "default_wait")]
    pub entry_wait_seconds: u64,
    #[serde(default)]
    pub max_exit_slippage_ticks: u32,
    #[serde(flatten)]
    pub strategy_options: super::strategy::StrategyOptions,
    #[serde(default)]
    pub filter_long_s1_wick: bool,
    #[serde(default)]
    pub quote_source: QuoteSource,
    /// 盘口失效时是否允许用保护价（涨跌停）完成止损。默认只告警。
    #[serde(default)]
    pub exit_on_stale_quote: StaleQuoteExit,
    /// 保护价平仓允许的盘口年龄上限（秒）。超过即只告警不发单：
    /// 用几分钟前的盘口算涨跌停价，等于拿过期信息赌一次市价成交。
    ///
    /// 120 秒是刻意留出"跨节"余量：夜盘 21:00 开盘时，最后一笔有效快照
    /// 往往出现在 20:59 附近（撮合前），60 秒窗口只够 6 秒，太紧。
    #[serde(default = "default_exit_quote_max_age_seconds")]
    pub exit_quote_max_age_seconds: u64,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            mode: ExecutionMode::SemiAuto,
            max_risk_percent: 1.0,
            default_large_volume: 2,
            default_small_volume: 1,
            daily_loss_limit_r: 3.0,
            order_wait_seconds: default_wait(),
            entry_offset_ticks: 0,
            exit_offset_ticks: default_slippage(),
            max_chase_ticks: 0,
            entry_wait_seconds: default_wait(),
            max_exit_slippage_ticks: 0,
            strategy_options: Default::default(),
            filter_long_s1_wick: false,
            quote_source: QuoteSource::default(),
            exit_on_stale_quote: StaleQuoteExit::default(),
            exit_quote_max_age_seconds: default_exit_quote_max_age_seconds(),
        }
    }
}

fn default_exit_quote_max_age_seconds() -> u64 {
    120
}

fn default_wait() -> u64 {
    3
}
fn default_slippage() -> u32 {
    2
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub enum OrderPhase {
    Unknown,
    Working,
    CancelPending,
    Terminal,
    Rejected,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExecutionOrder {
    #[serde(default, flatten)]
    pub origin: TradeOrigin,
    pub request: OrderInsertRequest,
    pub condition_id: String,
    pub reason: Option<String>,
    pub phase: OrderPhase,
    pub reported_filled: i32,
    pub filled: i32,
    #[serde(default)]
    pub entry_fill_notional: f64,
    pub action_at: i64,
    /// Immutable first submission time; cancellation retries never extend entry life.
    #[serde(default)]
    pub submitted_at: i64,
    pub trading_day: String,
    pub note: String,
    #[serde(default)]
    pub cancel_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funds_at_submit: Option<EntryFunds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_rules: Option<Box<EntryRuleSnapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_assessment: Option<ExecutionAssessment>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EntryRuleSnapshot {
    pub version: String,
    pub config: ExecutionConfig,
    pub planned_risk_ticks: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_snapshot: Option<crate::storage::instrument_specs::Contract>,
    pub comparison_run_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ExecutionOrdersPage {
    pub items: Vec<ExecutionOrder>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct EntryFunds {
    available: f64,
    margin: f64,
    updated_at: f64,
}

impl EntryFunds {
    fn fresh(&self, now: i64) -> bool {
        self.available.is_finite()
            && self.margin.is_finite()
            && self.margin >= 0.0
            && self.updated_at.is_finite()
            && (-1.0..=60.0).contains(&(now as f64 - self.updated_at))
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq)]
struct EntryFundingWait {
    order_ref: String,
    checkpoint: Option<EntryFunds>,
    required_available: Option<f64>,
}

fn insufficient_funds(note: &str) -> bool {
    note.contains("[31]") || note.starts_with("31:") || note.contains("资金不足")
}

fn missing_funds(note: &str) -> Option<f64> {
    // The final bracket contains the broker's approximate shortfall, not error 31.
    let amount = note.rsplit_once("资金[")?.1.split(']').next()?;
    amount
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n > 0.0)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
struct CloseTask {
    reason: String,
    target: i32,
    filled: i32,
    reference: f64,
    attempts: u32,
    all: bool,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq)]
struct EntryTimeout {
    order_ref: String,
    deadline: i64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq)]
enum EntryStop {
    Timeout(EntryTimeout),
    Abort { reason: String },
}

struct BrokerOrderReplay {
    snapshot: serde_json::Value,
    local_revision: u64,
}

struct BrokerTradeReplay {
    snapshot: serde_json::Value,
    trades: Vec<(String, TraderTradeRecord)>,
}

fn trade_report_day(trade: &TraderTradeRecord) -> &str {
    if trade.trading_day.is_empty() {
        &trade.trade_date
    } else {
        &trade.trading_day
    }
}

#[derive(Clone, Copy, Default)]
struct OrderProgress {
    open_filled: i32,
    exit_reserved: i32,
    entry_unsettled: bool,
    any_unsettled: bool,
    any_working: bool,
}

impl execution_store::Orders {
    /// 按 condition 汇总委托进度，一次全表扫描后缓存。
    ///
    /// 任何委托写入（`insert`/`get_mut`）都会使缓存失效，所以同一轮 `drive`
    /// 里成百上千个候选反复取用只付一次扫描的代价，而不是每个候选各扫一遍全部委托。
    pub(super) fn condition_progress(&self) -> Arc<HashMap<String, OrderProgress>> {
        self.progress
            .get_or_init(|| {
                let mut progress = HashMap::<String, OrderProgress>::new();
                for order in self.values() {
                    let p = match progress.get_mut(&order.condition_id) {
                        Some(known) => known,
                        None => progress.entry(order.condition_id.clone()).or_default(),
                    };
                    let unsettled = !order.settled();
                    p.any_unsettled |= unsettled;
                    p.any_working |= order.phase == OrderPhase::Working;
                    if order.reason.is_none() {
                        p.open_filled += order.filled;
                        p.entry_unsettled |= unsettled;
                    } else {
                        p.exit_reserved = p.exit_reserved.saturating_add(order.reserved_quantity());
                    }
                }
                Arc::new(progress)
            })
            .clone()
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
struct SharedState<T>(Arc<T>);

impl<T: PartialEq> PartialEq for SharedState<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl<T> std::ops::Deref for SharedState<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> std::ops::DerefMut for SharedState<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<A, T: FromIterator<A>> FromIterator<A> for SharedState<T> {
    fn from_iter<I: IntoIterator<Item = A>>(iter: I) -> Self {
        Self(Arc::new(iter.into_iter().collect()))
    }
}

impl<'a, T> IntoIterator for &'a SharedState<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&*self.0).into_iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut SharedState<T>
where
    &'a mut T: IntoIterator,
{
    type Item = <&'a mut T as IntoIterator>::Item;
    type IntoIter = <&'a mut T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        Arc::make_mut(&mut self.0).into_iter()
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
struct Versioned<T> {
    inner: T,
    #[serde(skip)]
    version: u64,
}

impl<T: PartialEq> PartialEq for Versioned<T> {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl<T> std::ops::Deref for Versioned<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> std::ops::DerefMut for Versioned<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.version = self.version.wrapping_add(1);
        &mut self.inner
    }
}

impl<T> Versioned<T> {
    fn version(&self) -> u64 {
        self.version
    }

    fn modify(&mut self, update: impl FnOnce(&mut T) -> bool) -> bool {
        if update(&mut self.inner) {
            self.version = self.version.wrapping_add(1);
            true
        } else {
            false
        }
    }
}

fn p3_runner_is_empty(book: &Versioned<super::p3_comparison::P3RunnerBook>) -> bool {
    book.is_empty()
}

fn target_ak_is_empty(book: &Versioned<target_ak::Book>) -> bool {
    book.is_empty()
}

fn p3_stall_is_empty(book: &Versioned<p3_stall::P3StallBook>) -> bool {
    book.is_empty()
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ExecutionState {
    definition: StrategyDefinition,
    active_config: Option<ExecutionConfig>,
    strategy_revisions: SharedState<Vec<execution_versions::SavedRevision>>,
    strategy_states: SharedState<HashMap<String, serde_json::Value>>,
    strategy_bars: HashMap<String, String>,
    quote_gaps: SharedState<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shadow_gap_since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shadow_market_checkpoint: Option<i64>,
    #[serde(skip)]
    shadow_restart_at: Option<i64>,
    paused: bool,
    strategy_error: Option<String>,
    conditions: SharedState<HashMap<String, ConditionOrder>>,
    /// 条件 id 的确定性顺序缓存（warning_bar_ts, signal_id, id）。
    ///
    /// 条件注册后只增不删，且这三个排序键从不改写，所以它只在条件数量变化时重建；
    /// 常态下每批只做一次 Arc 克隆，不再对上千条条件排序。
    #[serde(skip)]
    condition_order: Arc<Vec<String>>,
    #[serde(skip)]
    quote_index: quote_index::QuoteIndex,
    positions: SharedState<HashMap<String, ManagedPosition>>,
    history: SharedState<Vec<TradeRecord>>,
    execution_incidents: SharedState<Vec<ExecutionIncident>>,
    execution_assessment_audit: SharedState<Vec<ExecutionAssessmentAudit>>,
    orders: execution_store::Orders,
    closes: HashMap<String, CloseTask>,
    seen_trades: SharedState<HashSet<String>>,
    trade_times: SharedState<HashMap<String, super::trade_time::TradeTimeEvidence>>,
    fill_links: SharedState<HashMap<String, execution_settlement::FillLink>>,
    settlement_days: SharedState<HashMap<String, execution_settlement::Statement>>,
    time_normalization_version: u32,
    // Keep aborted_entries as a conservative rollback shadow for older binaries.
    // New execution decisions use only entry_stops.
    #[serde(skip_serializing_if = "HashSet::is_empty")]
    aborted_entries: HashSet<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    entry_timeouts: HashMap<String, EntryTimeout>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    entry_stops: SharedState<HashMap<String, EntryStop>>,
    authorized_entries: SharedState<HashSet<String>>,
    last_ref: u64,
    last_bars: HashMap<String, String>,
    account: Option<String>,
    trading_day: String,
    loss_r: f64,
    #[serde(default)]
    overnight_snapshots: HashMap<String, OvernightSnapshot>,
    #[serde(default)]
    recorded_checkpoints: HashSet<String>,
    entry_funding_waits: HashMap<String, EntryFundingWait>,
    quote_sequences: HashMap<String, u64>,
    entry_trigger_sequences: HashMap<String, u64>,
    symbol_slots: SharedState<HashMap<String, String>>,
    symbol_release_after: HashMap<String, u64>,
    entry_decisions: SharedState<HashMap<String, serde_json::Value>>,
    comparison: Versioned<super::comparison::ComparisonBook>,
    #[serde(skip_serializing_if = "p3_runner_is_empty")]
    p3_runner: Versioned<super::p3_comparison::P3RunnerBook>,
    #[serde(skip_serializing_if = "p3_stall_is_empty")]
    p3_stall: Versioned<p3_stall::P3StallBook>,
    #[serde(skip_serializing_if = "target_ak_is_empty")]
    target_ak: Versioned<target_ak::Book>,
    #[serde(skip)]
    ak_market: target_ak::Market,
    #[serde(skip)]
    entry_funds: Option<EntryFunds>,
    #[serde(skip)]
    account_snapshot: Option<TraderAccount>,
    #[serde(skip)]
    pub broker_positions: Vec<TraderPosition>,
    #[serde(skip)]
    unresolved_open_observed_at: HashMap<String, i64>,
    #[serde(skip)]
    broker_order_replay: Option<Arc<BrokerOrderReplay>>,
    #[serde(skip)]
    broker_trade_replay: Option<Arc<BrokerTradeReplay>>,
    #[serde(skip)]
    broker_ready: bool,
    #[serde(skip)]
    broker_connected: bool,
    #[serde(skip)]
    broker_orders_synced_at: f64,
    #[serde(skip)]
    market_error: Option<String>,
    #[serde(skip)]
    error: Option<String>,
    #[serde(skip)]
    persistence_error: Option<String>,
    #[serde(skip)]
    last_action_at: i64,
    #[serde(skip)]
    quote_observations_dirty: bool,
    #[serde(skip)]
    quotes: HashMap<String, ExecutionQuote>,
    /// 最后一份"交易所时间仍然可用"的盘口。**不受任何 `quotes.clear()` 影响，也不落盘**：
    /// 行情中断时它是唯一还能给出涨跌停边界与最后成交价的来源。
    /// 只在 `timestamp` 前进时覆盖，重放的收盘快照（本地新、交易所旧）不会污染它。
    #[serde(skip)]
    last_good_quotes: HashMap<String, ExecutionQuote>,
    /// 退出受阻告警的节流时间戳（条件 id → 上次告警的秒）。仅运行期使用。
    #[serde(skip)]
    exit_block_alerts: HashMap<String, i64>,
    #[serde(skip)]
    entry_symbols_ready: HashSet<String>,
    /// Renewed from a complete, current scanner window. Empty after every restart.
    #[serde(skip)]
    signal_checks: HashMap<String, (super::signals::SignalSource, i64)>,
    #[serde(skip)]
    entry_started_conditions: HashSet<String>,
    #[serde(skip)]
    unsettled_orders: HashSet<String>,
    /// 拒单退避告警的节流时间戳（条件 id → 上次告警的秒）。仅运行期使用。
    #[serde(skip)]
    rejection_wait_alerts: HashMap<String, i64>,
    #[serde(skip)]
    started_at: i64,
}

impl ExecutionState {
    // Preserve the monetary unit across refreshes, restarts and partial exits.
    fn opening_multiple(&self, id: &str) -> Option<f64> {
        self.orders.values()
            .filter(|o| o.condition_id == id && o.reason.is_none() && o.filled > 0)
            .filter_map(|o| Some((o.submitted_at, o.entry_rules.as_ref()?.spec_snapshot.as_ref()?.volume_multiple)))
            .min().map(|(_, multiple)| multiple as f64)
    }

    /// 条件 id 的确定性顺序：`(warning_bar_ts, origin.signal_id, id)`。
    ///
    /// `drive` 与报价观察都要按这个顺序处理候选（先到期的先处理、结果可复现）。
    /// 条件是只增不删的注册表，且这三个键在注册后不再改写，所以缓存只在数量变化时
    /// 重建；常态返回 Arc 克隆，调用方在遍历时仍可 `&mut self`。
    fn condition_order(&mut self) -> Arc<Vec<String>> {
        if self.condition_order.len() != self.conditions.len() {
            let mut rows: Vec<&ConditionOrder> = self.conditions.values().collect();
            rows.sort_by(|a, b| {
                (&a.warning_bar_ts, &a.origin.signal_id, a.id.as_str()).cmp(&(
                    &b.warning_bar_ts,
                    &b.origin.signal_id,
                    b.id.as_str(),
                ))
            });
            self.condition_order = Arc::new(rows.into_iter().map(|c| c.id.clone()).collect());
        }
        self.condition_order.clone()
    }

    /// 盘口按大写合约号索引。合约号本身就是大写时直接命中，
    /// 只有确实含小写字母才退化成一次大写转换（避免每候选每 tick 分配 String）。
    fn quote_for(&self, instrument_id: &str) -> Option<&ExecutionQuote> {
        if let Some(quote) = self.quotes.get(instrument_id) {
            return Some(quote);
        }
        if instrument_id.bytes().any(|b| b.is_ascii_lowercase()) {
            return self.quotes.get(&instrument_id.to_uppercase());
        }
        None
    }

    /// 与 `quote_for` 同一套大小写规则，取该合约的行情序号。
    fn quote_sequence(&self, instrument_id: &str) -> u64 {
        if let Some(sequence) = self.quote_sequences.get(instrument_id) {
            return *sequence;
        }
        if instrument_id.bytes().any(|b| b.is_ascii_lowercase()) {
            return self
                .quote_sequences
                .get(&instrument_id.to_uppercase())
                .copied()
                .unwrap_or(0);
        }
        0
    }

    /// `drive` 的候选：有平仓任务的排最前，其余按条件索引的
    /// `(warning_bar_ts, signal_id, id)` 顺序。等价于旧的
    /// `filter + sort_by_key((!closes, warning, signal, id))`，但不再每批排序。
    fn drive_candidates(&mut self, rejected_entries: &HashSet<String>) -> Vec<String> {
        let order = self.condition_order();
        let unsettled = self.unsettled_condition_ids();
        let mut pending = Vec::new();
        let mut closing = Vec::new();
        for id in order.iter() {
            let Some(condition) = self.conditions.get(id) else {
                continue;
            };
            // Legacy broker rejections can still need to clear an entry authorization.
            let needs_rejection_cleanup =
                rejected_entries.contains(id) && self.authorized_entries.contains(id);
            if condition.state.is_terminal()
                && self.entry_stopped(id)
                && !needs_rejection_cleanup
                && !unsettled.contains(id)
                && self
                    .positions
                    .get(id)
                    .is_none_or(|p| p.is_closed && p.volume <= 0)
                && self
                    .closes
                    .get(id)
                    .is_none_or(|task| task.filled >= task.target)
            {
                continue;
            }
            let is_close = self.closes.contains_key(id);
            let candidate = is_close
                || self.authorized_entries.contains(id)
                || (!matches!(
                    condition.state,
                    ConditionState::Rejected
                        | ConditionState::Canceled
                        | ConditionState::Expired
                        | ConditionState::Invalidated
                ) && rejected_entries.contains(id));
            if !candidate {
                continue;
            }
            if is_close {
                closing.push(id.clone());
            } else {
                pending.push(id.clone());
            }
        }
        closing.append(&mut pending);
        closing
    }

    /// `observed` 存的是大写合约号；小写输入只有在确实含小写字母时才转换。
    fn observed_contains(observed: &HashSet<String>, instrument_id: &str) -> bool {
        if observed.contains(instrument_id) {
            return true;
        }
        instrument_id.bytes().any(|b| b.is_ascii_lowercase())
            && observed.contains(&instrument_id.to_uppercase())
    }

    fn compact_quote_gaps(&mut self) -> bool {
        if self.quote_gaps.len() < 2 {
            return false;
        }
        let before = self.quote_gaps.len();
        self.quote_gaps.sort_unstable();
        let mut previous = None;
        self.quote_gaps.retain(|timestamp| {
            let keep = previous.is_none_or(|last| *timestamp - last >= 60);
            if keep {
                previous = Some(*timestamp);
            }
            keep
        });
        self.quote_gaps.len() != before
    }

    fn record_quote_gap(&mut self, timestamp: i64) -> bool {
        if self
            .quote_gaps
            .last()
            .is_some_and(|last| timestamp.saturating_sub(*last) < 60)
        {
            return false;
        }
        self.quote_gaps.push(timestamp);
        true
    }

    fn has_quote_shadows(&self) -> bool {
        self.target_ak.contracts().next().is_some()
            || !self.p3_runner.contracts().is_empty()
            || !self.comparison.contracts().is_empty()
            || !self.p3_stall_history_symbols().is_empty()
    }

    fn interrupt_quote_shadows(
        &mut self,
        reason: &'static str,
        gap: &super::shadow_market::QuoteGap<'_>,
    ) {
        self.interrupt_target_ak(reason, gap);
        self.comparison.mark_gap(gap);
        self.p3_runner.invalidate_gap(reason, gap);
        self.p3_stall.interrupt_gap(&self.positions, reason, gap);
    }

    fn begin_shadow_gap(&mut self, since: Option<i64>) {
        if let Some(since) = since {
            self.shadow_gap_since = Some(self.shadow_gap_since.map_or(since, |old| old.min(since)));
        } else {
            self.shadow_gap_since = None;
            self.interrupt_quote_shadows("quote_gap", &super::shadow_market::QuoteGap::Unknown);
        }
    }

    fn finish_shadow_gaps(&mut self, through: i64) -> bool {
        let gap = self.shadow_gap_since.take();
        let restart = self.shadow_restart_at.take();
        if let Some(since) = gap {
            self.interrupt_quote_shadows(
                "quote_gap",
                &super::shadow_market::QuoteGap::Interval { since, through },
            );
        }
        if let Some(since) = restart {
            self.interrupt_quote_shadows(
                "execution_restarted",
                &super::shadow_market::QuoteGap::Interval { since, through },
            );
        }
        gap.is_some() || restart.is_some()
    }

    fn execution_error(&self) -> Option<&str> {
        self.persistence_error
            .as_deref()
            .or(self.strategy_error.as_deref())
            .or(self.error.as_deref())
            .or(self.market_error.as_deref())
    }

    fn p3_runner_eligible(&self) -> bool {
        self.definition.strategy_id == super::candidates::p3::ID
            && self.definition.parameters["exit_mode"] == "hybrid_s1"
            && self.definition.parameters["max_lots"].as_i64() == Some(2)
    }

    fn migrate_entry_stops(&mut self) -> bool {
        let mut changed = !self.entry_timeouts.is_empty();
        for (id, timeout) in self.entry_timeouts.drain() {
            changed |= self.aborted_entries.insert(id.clone());
            if let std::collections::hash_map::Entry::Vacant(entry) = self.entry_stops.entry(id) {
                entry.insert(EntryStop::Timeout(timeout));
                changed = true;
            }
        }
        for id in &self.aborted_entries {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                self.entry_stops.entry(id.clone())
            {
                entry.insert(EntryStop::Abort {
                    reason: "legacy_abort".into(),
                });
                changed = true;
            }
        }
        changed
    }

    fn migrate_execution_assessments(&mut self) -> bool {
        let now = chrono::Utc::now().timestamp();
        let actor = AssessmentActor::LegacyMigration;
        let mut changed = false;

        let order_refs: Vec<_> = self.orders.keys().cloned().collect();
        for reference in order_refs {
            let Some(order) = self.orders.get(&reference) else {
                continue;
            };
            if order.execution_assessment.is_some() {
                continue;
            }
            let assessment = if order
                .reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with("manual"))
            {
                ExecutionAssessment::excluded(ExecutionClass::ManualIntervention, now, actor)
            } else {
                ExecutionAssessment::normal(now, actor)
            };
            self.orders
                .get_mut(&reference)
                .unwrap()
                .execution_assessment = Some(assessment);
            changed = true;
        }

        for position in self.positions.values_mut() {
            if position.execution_assessment.is_none() {
                position.execution_assessment = Some(if position.is_manual {
                    ExecutionAssessment::excluded(ExecutionClass::ManualIntervention, now, actor)
                } else {
                    ExecutionAssessment::normal(now, actor)
                });
                changed = true;
            }
        }

        for trade in self.history.iter_mut() {
            if trade.execution_assessment.is_some() {
                continue;
            }
            let assessment = if trade.id.is_empty() || trade.exit_reason.is_empty() {
                ExecutionAssessment::excluded(ExecutionClass::Unreviewed, now, actor)
            } else if trade.id.starts_with("sync_broker:")
                || trade.exit_reason == "reconciled_broker"
            {
                ExecutionAssessment::excluded(ExecutionClass::BrokerReconciliation, now, actor)
            } else if trade.is_manual
                || trade.id.starts_with("manual_close:")
                || trade.id.starts_with("manual_flatten:")
                || trade.exit_reason == "external_manual"
                || trade.exit_reason.starts_with("manual")
            {
                ExecutionAssessment::excluded(ExecutionClass::ManualIntervention, now, actor)
            } else {
                ExecutionAssessment::normal(now, actor)
            };
            trade.execution_assessment = Some(assessment);
            changed = true;
        }
        changed
    }

    fn entry_stopped(&self, id: &str) -> bool {
        self.entry_stops.contains_key(id)
    }

    fn quote_candidate_ids(&mut self) -> Vec<String> {
        let order = self.quote_scope();
        self.filter_quote_candidates(&order)
    }

    fn filter_quote_candidates(&self, order: &[String]) -> Vec<String> {
        let mut unsettled = HashMap::<&str, bool>::new();
        for reference in &self.unsettled_orders {
            if let Some(order) = self.orders.get(reference) {
                // The flag records entry exposure. An unsettled exit also
                // prevents a terminal condition from being treated as history.
                *unsettled.entry(&order.condition_id).or_default() |= order.reason.is_none();
            }
        }
        let mut candidates = Vec::new();
        for id in order.iter() {
            let Some(condition) = self.conditions.get(id) else {
                continue;
            };
            let has_position = self
                .positions
                .get(id)
                .is_some_and(|p| !p.is_closed || p.volume > 0);
            let unsettled_entry = unsettled.get(id.as_str());
            if condition.state.is_terminal()
                && self.entry_stopped(id)
                && !has_position
                && unsettled_entry.is_none()
            {
                continue;
            }
            if matches!(
                condition.state,
                ConditionState::Pending
                    | ConditionState::WaitingConfirm
                    | ConditionState::Triggered
                    | ConditionState::Working
                    | ConditionState::PartFilled
                    | ConditionState::Unknown
            ) || self.authorized_entries.contains(id)
                || has_position
                || unsettled_entry.copied().unwrap_or_default()
            {
                candidates.push(id.clone());
            }
        }
        candidates
    }

    /// 主连别名键 `quotes[alias]` 是否允许由该合约盘口写入。
    ///
    /// 同一实例可能因遗留条件或影子对照同时订阅同品种多个合约。别名键只允许
    /// 由不早于当前有效绑定（未终结条件，其次未平仓持仓）的合约更新：新主力
    /// 报价仍能覆盖别名并触发 `contract_rollover` 撤销旧合约条件，但旧合约
    /// Tick 不能再覆盖新主力别名盘口，否则 `contract_guard` 会误撤新主力条件单。
    fn alias_quote_admitted(&self, alias: &str, instrument_id: &str, now: i64) -> bool {
        let now_year = {
            use chrono::Datelike;
            super::candidates::local(now).year()
        };
        let rank = |instrument: &str| Self::contract_roll_rank(instrument, now_year);
        let mut bound: Option<i32> = None;
        for c in self.quote_index.conditions.iter().filter_map(|id| self.conditions.get(id)) {
            if c.state.is_terminal() || !c.symbol.eq_ignore_ascii_case(alias) {
                continue;
            }
            if let Some(r) = rank(&c.instrument_id) {
                bound = Some(bound.map_or(r, |b| b.max(r)));
            }
        }
        if let Some(bound) = bound {
            return rank(instrument_id).is_none_or(|r| r >= bound);
        }
        let mut has_position = false;
        let mut position_bound: Option<i32> = None;
        for p in self.quote_index.positions.iter().filter_map(|id| self.positions.get(id)) {
            if (p.is_closed && p.volume <= 0) || !p.symbol.eq_ignore_ascii_case(alias) {
                continue;
            }
            has_position = true;
            if let Some(r) = rank(&p.instrument_id) {
                position_bound = Some(position_bound.map_or(r, |b| b.max(r)));
            } else if p.instrument_id.eq_ignore_ascii_case(instrument_id) {
                return true;
            }
        }
        if has_position {
            if let Some(bound) = position_bound {
                return rank(instrument_id).is_none_or(|r| r >= bound);
            }
        }
        true
    }

    /// 三位/四位月份合约的先后序号（年*12+月）。
    fn contract_roll_rank(instrument: &str, now_year: i32) -> Option<i32> {
        let bytes = instrument.as_bytes();
        let start = bytes.iter().position(|b| b.is_ascii_digit())?;
        let digits = &bytes[start..];
        if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let (year, month) = match digits.len() {
            4 => {
                let yy = i32::from(digits[0] - b'0') * 10 + i32::from(digits[1] - b'0');
                let mm = i32::from(digits[2] - b'0') * 10 + i32::from(digits[3] - b'0');
                (2000 + yy, mm)
            }
            3 => {
                let digit = i32::from(digits[0] - b'0');
                let mm = i32::from(digits[1] - b'0') * 10 + i32::from(digits[2] - b'0');
                let mut year = now_year - now_year.rem_euclid(10) + digit;
                if year < now_year - 1 {
                    year += 10;
                }
                (year, mm)
            }
            _ => return None,
        };
        (1..=12).contains(&month).then_some(year * 12 + month)
    }

    fn timeout_entry(&mut self, id: &str, timeout: EntryTimeout) -> bool {
        if self.entry_stopped(id) {
            return false;
        }
        self.aborted_entries.insert(id.into());
        self.entry_stops
            .insert(id.into(), EntryStop::Timeout(timeout));
        true
    }

    fn abort_entry(&mut self, id: &str, reason: &str) -> bool {
        let shadow_changed = self.aborted_entries.insert(id.into());
        if matches!(self.entry_stops.get(id), Some(EntryStop::Abort { .. })) {
            return shadow_changed;
        }
        self.entry_stops.insert(
            id.into(),
            EntryStop::Abort {
                reason: reason.into(),
            },
        );
        true
    }

    pub(crate) fn rebuild_indices(&mut self) {
        self.entry_started_conditions = self
            .orders
            .values()
            .filter(|o| o.reason.is_none())
            .map(|o| o.condition_id.clone())
            .collect();
        self.unsettled_orders = self
            .orders
            .iter()
            .filter(|(_, o)| {
                !matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                    || o.filled < o.reported_filled
            })
            .map(|(r, _)| r.clone())
            .collect();
    }

    pub(crate) fn record_order_update(&mut self, reference: &str) {
        if let Some(o) = self.orders.get(reference) {
            if o.reason.is_none() {
                self.entry_started_conditions.insert(o.condition_id.clone());
            }
            if !matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                || o.filled < o.reported_filled
            {
                self.unsettled_orders.insert(reference.to_string());
            } else {
                self.unsettled_orders.remove(reference);
            }
        } else {
            self.unsettled_orders.remove(reference);
        }
    }

    fn refresh_order_indices(&mut self) {
        for reference in self.orders.dirty_references() {
            self.record_order_update(&reference);
        }
    }

    pub(crate) fn is_entry_started(&self, condition_id: &str) -> bool {
        self.entry_started_conditions.contains(condition_id)
    }

    pub(crate) fn is_entry_exposed(&self, condition_id: &str) -> bool {
        if self
            .positions
            .get(condition_id)
            .is_some_and(|p| p.volume > 0)
        {
            return true;
        }
        self.unsettled_orders.iter().any(|r| {
            self.orders
                .get(r)
                .is_some_and(|o| o.condition_id == condition_id && o.reason.is_none())
        })
    }

    pub(crate) fn is_order_blocked(&self, condition_id: &str) -> bool {
        self.unsettled_orders.iter().any(|r| {
            self.orders
                .get(r)
                .is_some_and(|o| o.condition_id == condition_id)
        })
    }

    pub(crate) fn unsettled_condition_ids(&self) -> HashSet<String> {
        self.unsettled_orders
            .iter()
            .filter_map(|r| self.orders.get(r))
            .map(|o| o.condition_id.clone())
            .collect()
    }

    pub(crate) fn unsettled_orders_for_revision(&self, revision: &str) -> Vec<ExecutionOrder> {
        self.unsettled_orders
            .iter()
            .filter_map(|r| self.orders.get(r))
            .filter(|o| o.origin.strategy_version == revision)
            .cloned()
            .collect()
    }

    pub(crate) fn active_conditions_for_revision(
        &self,
        revision: &str,
        unsettled_conditions: &HashSet<String>,
    ) -> Vec<ConditionOrder> {
        self.conditions
            .values()
            .filter(|c| c.origin.strategy_version == revision)
            .filter(|c| {
                matches!(
                    c.state,
                    ConditionState::Pending
                        | ConditionState::WaitingConfirm
                        | ConditionState::Triggered
                        | ConditionState::Unknown
                        | ConditionState::Working
                        | ConditionState::PartFilled
                        | ConditionState::Closing
                ) || self
                    .positions
                    .get(&c.id)
                    .is_some_and(|p| !p.is_closed || p.volume > 0)
                    || unsettled_conditions.contains(&c.id)
            })
            .cloned()
            .collect()
    }

    pub(crate) fn active_entry_condition_ids(&self) -> Vec<String> {
        self.unsettled_orders
            .iter()
            .filter_map(|r| self.orders.get(r))
            .filter(|o| o.reason.is_none())
            .map(|o| o.condition_id.clone())
            .collect()
    }
}

pub struct ExecutionEngine {
    energy_bars: std::sync::RwLock<Vec<Arc<crate::storage::energy_regime::BarObservation>>>,
    clock: Arc<dyn ExecutionClock>,
    client: BrokerClient,
    pub registry: Arc<StrategyRegistry>,
    identity: RwLock<(String, String)>,
    config: RwLock<ExecutionConfig>,
    config_path: Option<PathBuf>,
    state_path: Option<PathBuf>,
    store: std::sync::Mutex<Option<ExecutionStore>>,
    state: quote_index::StateCell,
    settlement_projection: RwLock<Option<execution_settlement::ProjectionCache>>,
    drive_lock: Mutex<()>,
    /// 行情路由的入场阻断集合；由 `n-headless` 单向推送，重启后重新计算。
    route_entry_blocks: RwLock<std::collections::BTreeSet<String>>,
    _state_lock: Option<std::fs::File>,
}

fn atomic_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    use std::io::Write;
    let temp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&temp)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temp, path)?;
    Ok(())
}

/// Session phase within a Chinese futures trading day:
/// Phase 0: Night session pre-midnight (20:00:00 - 23:59:59)
/// Phase 1: Night session post-midnight (00:00:00 - 05:00:00)
/// Phase 2: Day session (06:00:00 - 19:59:59)
pub fn trade_session_phase(time_str: &str) -> u8 {
    let hour = time_str
        .split(':')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    if hour >= 20 {
        0
    } else if hour <= 5 {
        1
    } else {
        2
    }
}

pub fn normalize_date_key(d: &str) -> String {
    d.chars().filter(|c| c.is_ascii_digit()).collect()
}

pub fn extract_date_and_time(ts: &str) -> (String, String) {
    let mut parts = ts.split_whitespace();
    let d = parts.next().unwrap_or("");
    let t = parts.next().unwrap_or("");
    (normalize_date_key(d), t.to_string())
}

/// Returns true if trade occurs strictly after position open time chronologically.
pub fn trade_is_after_position_open(trade: &TraderTradeRecord, pos: &ManagedPosition) -> bool {
    let resolved = super::trade_time::resolve(
        &trade.instrument_id,
        &trade.trade_date,
        &trade.trade_time,
        &trade.trading_day,
        None,
    );
    if let (Some(ts), Ok(opened)) = (
        resolved.timestamp.as_deref(),
        super::candidates::parse_time(&pos.open_ts),
    ) {
        return super::candidates::parse_time(ts).is_ok_and(|closed| closed > opened);
    }
    let fill_day = if trade.trading_day.is_empty() {
        &trade.trade_date
    } else {
        &trade.trading_day
    };
    let trade_day_norm = normalize_date_key(fill_day);
    let (pos_day_norm, pos_time) = extract_date_and_time(&pos.open_ts);

    let trade_phase = trade_session_phase(&trade.trade_time);
    let pos_phase = trade_session_phase(&pos_time);

    if !trade_day_norm.is_empty() && !pos_day_norm.is_empty() {
        if trade_day_norm < pos_day_norm {
            return false;
        }
        if trade_day_norm == pos_day_norm {
            if trade_phase < pos_phase {
                return false;
            }
            if trade_phase == pos_phase && trade.trade_time <= pos_time {
                return false;
            }
        }
    } else {
        if trade_phase < pos_phase {
            return false;
        }
        if trade_phase == pos_phase && trade.trade_time <= pos_time {
            return false;
        }
    }
    true
}

impl ExecutionEngine {
    pub fn new(client: CtpTraderClient, config: ExecutionConfig) -> Self {
        Self::with_config_path(client, config, None)
    }

    pub fn with_config_path(
        client: impl Into<BrokerClient>,
        config: ExecutionConfig,
        config_path: Option<PathBuf>,
    ) -> Self {
        let state_path = config_path
            .as_ref()
            .map(|p| p.with_file_name("trader_execution.json"));
        let mut lock_error = None;
        let state_lock = state_path.as_ref().and_then(|p| {
            let lock_path = p.with_extension("lock");
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock_path)
            {
                Ok(file) => match file.try_lock() {
                    Ok(()) => Some(file),
                    Err(e) => {
                        lock_error = Some(format!("执行状态已由其他进程占用，禁止交易: {e}"));
                        None
                    }
                },
                Err(e) => {
                    lock_error = Some(format!("无法锁定执行状态，禁止交易: {e}"));
                    None
                }
            }
        });
        let (store, mut state) = match state_path.as_deref().filter(|_| lock_error.is_none()) {
            Some(path) => match ExecutionStore::open(path) {
                Ok((store, state)) => (Some(store), state),
                Err(e) => (
                    None,
                    ExecutionState {
                        persistence_error: Some(format!("执行状态加载失败，禁止报单: {e:#}")),
                        ..Default::default()
                    },
                ),
            },
            None => (None, ExecutionState::default()),
        };
        state.rebuild_indices();
        state.compact_quote_gaps();
        state.symbol_release_after.retain(|k, _| k.contains(':'));
        state.normalize_legacy_trade_times();
        state.started_at = chrono::Utc::now().timestamp();
        if store.is_some() && state.has_quote_shadows() {
            let through = state.started_at;
            let checkpoint = state.shadow_market_checkpoint;
            state.interrupt_quote_shadows(
                "execution_restarted",
                &super::shadow_market::QuoteGap::Restart {
                    through,
                    checkpoint,
                },
            );
            if state.has_quote_shadows() {
                state.shadow_restart_at = Some(through);
            }
        }
        state.unresolved_open_observed_at = state
            .positions
            .values()
            .filter(|pos| {
                !pos.is_closed
                    && pos.volume > 0
                    && super::candidates::parse_time(&pos.open_ts).is_err()
            })
            .map(|pos| (pos.id.clone(), state.started_at))
            .collect();
        if lock_error.is_some() {
            state.persistence_error = lock_error;
        }
        Self {
            energy_bars: Default::default(),
            clock: Arc::new(clock::SystemClock),
            client: client.into(),
            registry: Arc::new(StrategyRegistry::default()),
            identity: RwLock::new(("default".into(), "default".into())),
            config: RwLock::new(state.active_config.clone().unwrap_or(config)),
            config_path,
            state_path,
            store: std::sync::Mutex::new(store),
            state: quote_index::StateCell::new(state),
            settlement_projection: RwLock::new(None),
            drive_lock: Mutex::new(()),
            route_entry_blocks: RwLock::new(std::collections::BTreeSet::new()),
            _state_lock: state_lock,
        }
    }

    #[track_caller]
    fn save(&self, state: &mut ExecutionState) -> Result<()> {
        if let Some(error) = &state.persistence_error {
            anyhow::bail!("{error}");
        }
        if let Some(path) = &self.state_path {
            let save_started = Instant::now();
            if let Err(e) = state
                .comparison
                .archive_completed(&path.with_file_name("strategy_comparison.jsonl"))
            {
                let message = format!("策略对比归档失败，完整记录暂存执行状态文件: {e}");
                if state.comparison.archive_error.as_ref() != Some(&message) {
                    tracing::warn!("{message}");
                }
                state.comparison.archive_error = Some(message);
            } else if state.comparison.archive_error.is_some() {
                state.comparison.archive_error = None;
            }
            let result = self
                .store
                .lock()
                .unwrap()
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("执行状态数据库未打开"))
                .and_then(|store| store.save(state));
            let elapsed = save_started.elapsed();
            if elapsed.as_millis() >= 50 {
                tracing::warn!(site = %std::panic::Location::caller(), elapsed_ms = elapsed.as_millis(), "EXEC_SLOW_SAVE");
            }
            let site = std::panic::Location::caller();
            execution_timing::record(|timings| timings.saved(site, elapsed));
            if let Err(e) = result {
                state.persistence_error = Some(format!("执行状态保存失败，禁止报单: {e}"));
                anyhow::bail!("{}", state.persistence_error.as_ref().unwrap());
            }
        }
        state.refresh_order_indices();
        if self.state_path.is_some() {
            state.orders.release_settled_rule_details();
        }
        state.orders.mark_saved();
        state.quote_observations_dirty = false;
        Ok(())
    }

    pub(super) async fn account_identity(&self) -> Option<String> {
        self.state.lock().await.account.clone()
    }

    pub async fn get_config(&self) -> ExecutionConfig {
        self.config.read().await.clone()
    }
    pub async fn update_config(&self, cfg: ExecutionConfig) -> Result<()> {
        self.configure_strategy(self.definition().await, cfg).await
    }
    /// 只读快照：状态锁内只克隆 `Arc`，过滤/解析由调用方在锁外完成。
    ///
    /// 供复盘「信号 × 实例」只读索引使用，不写任何交易状态。
    pub(crate) async fn signal_trace_source(&self) -> SignalTraceSource {
        let state = self.state.lock().await;
        SignalTraceSource {
            definition: state.definition.clone(),
            paused: state.paused,
            conditions: state.conditions.0.clone(),
            positions: state.positions.0.clone(),
            history: state.history.0.clone(),
            entry_decisions: state.entry_decisions.0.clone(),
            strategy_states: state.strategy_states.0.clone(),
        }
    }
    /// Read-only contract identity and confirmed charges for the continuation study.
    pub(crate) async fn continuation_metadata(
        &self,
        contract: &str,
        condition: &str,
        ids: &[&str],
    ) -> (Option<String>, Option<i64>) {
        let fees = self.settlement_projection.read().await.clone();
        let state = self.state.lock().await;
        let exchange = state.quotes.get(&contract.to_ascii_uppercase())
            .map(|q| q.exchange_id.as_str()).filter(|s| !s.is_empty())
            .or_else(|| state.orders.values()
                .filter(|o| o.condition_id == condition && o.request.offset == "open")
                .find_map(|o| o.request.exchange_id.as_deref().filter(|s| !s.is_empty())))
            .map(str::to_ascii_uppercase);
        let commission = fees.filter(|p| p.belongs_to(state.account.as_deref())).and_then(|p| {
            ids.iter().try_fold(0i64, |total, id| {
                let fee = p.rows.get(*id)?;
                if fee.status != "confirmed" { return None; }
                total.checked_add(fee.commission_cents?)
            })
        });
        (exchange, commission)
    }
    pub fn publish_energy_bar(&self, bar: Arc<crate::storage::energy_regime::BarObservation>) {
        if let Ok(mut bars) = self.energy_bars.write() {
            if bars.first().is_none_or(|current| current.bar_end < bar.bar_end) {
                bars.insert(0, bar);
                bars.truncate(2);
            }
        }
    }

    /// Filter outside the execution lock. Includes triggered orders that never filled.
    pub async fn triggers_since(&self, since: &str) -> Vec<ConditionOrder> {
        let orders = self.state.lock().await.conditions.0.clone();
        orders.values().filter(|o| o.trigger_ts.as_deref().is_some_and(|t| t >= since))
            .cloned().collect()
    }
    pub async fn list_conditions(&self) -> Vec<ConditionOrder> {
        self.state
            .lock()
            .await
            .conditions
            .values()
            .cloned()
            .collect()
    }
    pub async fn list_positions(&self) -> Vec<ManagedPosition> {
        self.state
            .lock()
            .await
            .positions
            .values()
            .cloned()
            .collect()
    }
    pub async fn list_orders(&self) -> Vec<ExecutionOrder> {
        {
            let store = self.store.lock().unwrap();
            if let Some(store) = store.as_ref() {
                match store.list_orders() {
                    Ok(orders) => return orders,
                    Err(error) => tracing::warn!(%error, "执行委托数据库读取失败"),
                }
            }
        }
        let mut orders = self
            .state
            .lock()
            .await
            .orders
            .values()
            .cloned()
            .collect::<Vec<_>>();
        orders.sort_by_key(|o| {
            o.request
                .order_ref
                .as_deref()
                .unwrap_or("")
                .parse::<u64>()
                .unwrap_or(0)
        });
        orders
    }
    pub async fn get_trade_history(&self) -> Vec<TradeRecord> {
        self.state.lock().await.history.to_vec()
    }

    pub(super) async fn comparison_trades(
        &self,
        from: i64,
        to: i64,
    ) -> (HashMap<String, (f64, i64, String, String)>, bool) {
        let state = self.state.lock().await;
        let mut grouped = HashMap::new();
        for trade in &state.history {
            if !state
                .positions
                .get(&trade.condition_order_id)
                .is_some_and(|position| position.is_closed)
            {
                continue;
            }
            let ts = chrono::NaiveDateTime::parse_from_str(&trade.exit_ts, "%Y%m%d %H:%M:%S")
                .or_else(|_| {
                    chrono::NaiveDateTime::parse_from_str(&trade.exit_ts, "%Y-%m-%d %H:%M:%S")
                })
                .ok()
                .and_then(|date| date.and_local_timezone(chrono::Local).single())
                .map(|date| date.timestamp());
            if let Some(ts) = ts {
                let entry = grouped
                    .entry(trade.condition_order_id.clone())
                    .or_insert_with(|| {
                        (
                            0.0,
                            ts,
                            trade.origin.strategy_id.clone(),
                            trade.origin.signal_id.clone(),
                        )
                    });
                entry.0 += trade.realized_pnl_amount;
                entry.1 = entry.1.max(ts);
            }
        }
        grouped.retain(|_, (_, ts, _, _)| *ts >= from && *ts <= to);
        let quote_gap = state.quote_gaps.iter().any(|ts| *ts >= from && *ts <= to);
        (grouped, quote_gap)
    }

    /// Read a single page via the durable order index when an execution store is configured.
    pub async fn execution_orders_page(
        &self,
        page: usize,
        page_size: usize,
    ) -> ExecutionOrdersPage {
        let page = page.max(1);
        let page_size = page_size.clamp(1, 100);
        {
            let store = self.store.lock().unwrap();
            if let Some(store) = store.as_ref() {
                match store.page(page, page_size) {
                    Ok(result) => return result,
                    Err(error) => tracing::warn!(%error, "执行委托数据库分页读取失败"),
                }
            }
        }
        let state = self.state.lock().await;
        let mut orders: Vec<_> = state.orders.values().collect();
        let total = orders.len();
        orders.sort_by_cached_key(|order| {
            std::cmp::Reverse((
                order.trading_day.clone(),
                order
                    .request
                    .order_ref
                    .as_deref()
                    .unwrap_or("")
                    .parse::<u64>()
                    .unwrap_or(0),
                order.request.order_ref.clone().unwrap_or_default(),
            ))
        });
        let offset = page.saturating_sub(1).saturating_mul(page_size);
        let items = orders
            .into_iter()
            .skip(offset)
            .take(page_size)
            .cloned()
            .collect();
        ExecutionOrdersPage {
            items,
            total,
            page,
            page_size,
        }
    }

    pub async fn comparison_summary(&self) -> serde_json::Value {
        let state = self.state.lock().await;
        Self::comparison_summary_for_state(&state)
    }

    fn comparison_summary_for_state(state: &ExecutionState) -> serde_json::Value {
        let mut summary = state.comparison.summary();
        if !state.target_ak.is_empty() {
            let live: std::collections::BTreeMap<_, _> = state
                .positions
                .iter()
                .filter(|(_, p)| !p.is_closed)
                .filter_map(|(id, _)| state.target_ak.live_status(id).map(|status| (id, status)))
                .collect();
            if !live.is_empty() {
                summary["p3_ak"] = serde_json::json!(live);
            }
        }
        if state.definition.strategy_id == super::candidates::P2 || state.target_ak.has_shadows() {
            summary["p2_ak"] = state.target_ak.summary(&state.history);
        }
        if state.definition.strategy_id == super::candidates::p3::ID || !state.p3_runner.is_empty()
        {
            summary["p3_runner"] = state.p3_runner.summary(state.p3_runner_eligible());
        }
        if state.definition.strategy_id == super::candidates::p3::ID || !state.p3_stall.is_empty() {
            summary["p3_stall"] = state.p3_stall_summary();
        }
        if (state.definition.strategy_id == super::candidates::p3::ID
            && state.definition.code_version == super::candidates::p3::V4)
            || state.p3_runner.has_v4_samples()
        {
            summary["p3_v4"] = Self::p3_v4_summary(state);
        }
        summary
    }

    fn p3_v4_summary(state: &ExecutionState) -> serde_json::Value {
        state.p3_runner.v4_summary(state.history.iter(), |id| {
            state
                .positions
                .get(id)
                .is_some_and(|position| !position.is_closed && position.volume > 0)
        })
    }

    pub async fn comparison_details(&self) -> serde_json::Value {
        let state = self.state.lock().await;
        serde_json::json!({"active_and_aggregate": &state.comparison, "p3_runner": &state.p3_runner,
            "target_ak": &state.target_ak, "p2_ak": state.target_ak.summary(&state.history),
            "p3_stall": state.p3_stall_summary(), "p3_stall_observations": &state.p3_stall,
            "p3_v4": Self::p3_v4_summary(&state),
            "archive_file":self.state_path.as_ref().map(|p|p.with_file_name("strategy_comparison.jsonl")),
            "archive_dedup_key":"archive_id"})
    }

    pub async fn set_p3_runner_comparison(&self, enabled: bool) -> Result<()> {
        let mut state = self.state.lock().await;
        anyhow::ensure!(
            !enabled || state.p3_runner_eligible(),
            "余仓对比需要 P3 两手分批追踪模式"
        );
        if enabled != state.p3_runner.enabled {
            state.p3_runner.enabled = enabled;
            if enabled {
                let now = self.now_utc().timestamp();
                state.p3_runner.started_at.get_or_insert(now);
                state.p3_runner.enabled_since = Some(now);
            }
            self.save(&mut state)?;
        }
        Ok(())
    }

    pub async fn p3_shadow_history_symbols(&self) -> std::collections::BTreeSet<String> {
        let state = self.state.lock().await;
        let mut symbols = state.p3_runner.history_symbols();
        symbols.extend(state.p3_stall_history_symbols());
        symbols
    }

    pub async fn p3_shadow_history_due(&self, now: i64) -> std::collections::BTreeSet<String> {
        let state = self.state.lock().await;
        state
            .p3_runner
            .history_due(now)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    pub async fn on_p3_shadow_history(
        &self,
        symbol: &str,
        raw: &[crate::fetch::kline::Kline],
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        let now = self.now_utc().timestamp();
        let runner_changed = state.p3_runner.on_history(symbol, raw, now);
        let stall_changed = state.on_p3_stall_history(symbol, raw, now);
        if runner_changed || stall_changed {
            self.save(&mut state)?;
        }
        Ok(())
    }

    pub async fn execution_error(&self) -> Option<String> {
        self.state.lock().await.execution_error().map(str::to_owned)
    }

    fn set_entry_note(s: &mut ExecutionState, id: &str, note: String) -> bool {
        if let Some(cond) = s.conditions.get_mut(id) {
            if cond.note != note {
                cond.note = note;
                return true;
            }
        }
        false
    }

    /// 开盘集合竞价的撮合分钟（08:59 / 20:59）。这期间交易所不收单，
    /// 报出去必被 `26 当前状态禁止此项操作` 拒，只会污染退避状态。
    fn auction_frozen(now_local: &chrono::DateTime<chrono::FixedOffset>) -> bool {
        use chrono::Timelike;
        AUCTION_FROZEN_HOURS.contains(&now_local.hour())
            && now_local.minute() == AUCTION_FROZEN_MINUTE
    }

    /// 记住"最后一份交易所时间仍然有效"的盘口。
    ///
    /// 两条硬约束：只接受 `valid_at(now)` 的报价；只允许交易所时间**前进**的覆盖。
    /// 这样 CTP 重连时重放的收盘快照（本地接收新、交易所时间旧）不会污染缓存。
    fn remember_last_good(
        cache: &mut HashMap<String, ExecutionQuote>,
        quote: &ExecutionQuote,
        now: i64,
    ) {
        let instrument = quote.instrument_id.to_uppercase();
        if quote.valid_at(now)
            && cache
                .get(&instrument)
                .is_none_or(|previous| quote.timestamp > previous.timestamp)
        {
            cache.insert(instrument, quote.clone());
        }
    }

    /// 给一个"暂时报不出去"的条件留下可见痕迹：稳定文案的 note + 节流告警。
    ///
    /// 文案刻意不带秒数：带秒数会让每轮 `drive()` 都判定备注变化、反复 `save()`。
    /// 实时秒数放在日志字段里，界面看 note 就够判断"卡住了"。
    fn mark_hold(
        s: &mut ExecutionState,
        id: &str,
        instrument: &str,
        text: &str,
        stale_seconds: Option<i64>,
        now: i64,
    ) -> bool {
        let is_exit = s.closes.contains_key(id);
        let note = if is_exit {
            format!("{EXIT_BLOCK_PREFIX}{text}")
        } else {
            format!("{REJECTION_HOLD_PREFIX}{text}")
        };
        let changed = Self::set_entry_note(s, id, note);
        let throttle = if is_exit {
            EXIT_BLOCK_ALERT_SECONDS
        } else {
            REJECTION_WAIT_ALERT_SECONDS
        };
        let due = if is_exit {
            s.exit_block_alerts
                .get(id)
                .is_none_or(|at| now - *at >= throttle)
        } else {
            s.rejection_wait_alerts
                .get(id)
                .is_none_or(|at| now - *at >= throttle)
        };
        if due {
            if is_exit {
                s.exit_block_alerts.insert(id.to_string(), now);
                tracing::error!(
                    condition_id = %id,
                    instrument_id = %instrument,
                    stale_seconds = stale_seconds,
                    reason = text,
                    "止损退出受阻"
                );
            } else {
                s.rejection_wait_alerts.insert(id.to_string(), now);
                tracing::warn!(
                    condition_id = %id,
                    instrument_id = %instrument,
                    reason = text,
                    "开仓暂缓"
                );
            }
        }
        changed
    }

    /// Persist the capital wait once per rejection, including legacy saved orders.
    /// Replayed counter snapshots must not move the recovery threshold each time.
    fn refresh_entry_funding_waits(s: &mut ExecutionState) -> bool {
        let mut changed = false;
        for reference in s.orders.funding_rejections().iter() {
            let order = &s.orders[reference];
            let id = &order.condition_id;
            let order_ref = order.request.order_ref.clone().unwrap_or_default();
            if s.entry_funding_waits
                .get(id)
                .is_some_and(|w| w.order_ref == order_ref && w.checkpoint.is_some())
            {
                continue;
            }
            let checkpoint = order
                .funds_at_submit
                .clone()
                .or_else(|| s.entry_funds.clone());
            let required_available = checkpoint
                .as_ref()
                .zip(missing_funds(&order.note))
                .map(|(funds, shortfall)| funds.available.max(0.0) + shortfall + 0.01);
            if checkpoint.is_none() && s.entry_funding_waits.contains_key(id) {
                continue;
            }
            s.entry_funding_waits.insert(
                id.clone(),
                EntryFundingWait {
                    order_ref,
                    checkpoint,
                    required_available,
                },
            );
            changed = true;
        }
        changed
    }

    fn entry_funding_note(s: &ExecutionState, id: &str, now: i64) -> Option<String> {
        let Some(funds) = s.entry_funds.as_ref().filter(|f| f.fresh(now)) else {
            return Some("等待柜台最新资金同步，暂缓新开仓".into());
        };
        if funds.available <= 0.0 {
            return Some("可用资金不足，暂缓新开仓，等待资金恢复".into());
        }
        let Some(wait) = s.entry_funding_waits.get(id) else {
            return None;
        };
        let fresh = wait
            .checkpoint
            .as_ref()
            .is_some_and(|old| funds.updated_at > old.updated_at);
        let recovered = if let Some(required) = wait.required_available {
            funds.available >= required
        } else {
            // Without a numeric broker shortfall, a quote/P&L fluctuation is not
            // evidence that capital was released. Wait for a new margin release.
            wait.checkpoint.as_ref().is_some_and(|old| {
                funds.margin + 0.01 < old.margin && funds.available > old.available + 0.01
            })
        };
        if fresh && recovered {
            None
        } else {
            Some(match wait.required_available {
                Some(required) => format!(
                    "资金不足，暂缓新开仓；可用{:.2}，等待至少{:.2}及新的资金确认",
                    funds.available, required
                ),
                None => "资金不足，暂缓新开仓；等待柜台确认保证金释放".into(),
            })
        }
    }

    pub fn overnight_tracking_path(&self) -> Option<PathBuf> {
        self.config_path
            .as_ref()
            .map(|p| p.with_file_name("overnight_tracking.jsonl"))
    }

    pub fn overnight_attribution_path(&self) -> Option<PathBuf> {
        self.config_path
            .as_ref()
            .map(|p| p.with_file_name("overnight_attribution.jsonl"))
    }

    pub async fn get_overnight_snapshots(&self) -> Vec<OvernightSnapshot> {
        self.state
            .lock()
            .await
            .overnight_snapshots
            .values()
            .cloned()
            .collect()
    }

    fn check_overnight_checkpoints(&self, s: &mut ExecutionState) {
        let now = self.now_local();
        let tracking_path = self.overnight_tracking_path();
        let open_positions: Vec<ManagedPosition> = s
            .positions
            .values()
            .filter(|p| !p.is_closed)
            .cloned()
            .collect();

        for pos in open_positions {
            if let Some(checkpoint_type) =
                check_pre_close_checkpoint(&pos.symbol, &now.with_timezone(&chrono::Local), 2)
            {
                let checkpoint_key = format!("{}:{}:{:?}", pos.id, s.trading_day, checkpoint_type);
                if !s.recorded_checkpoints.contains(&checkpoint_key) {
                    if let Some(quote) = s
                        .quotes
                        .get(&pos.instrument_id.to_uppercase())
                        .filter(|q| q.valid_at(self.now_utc().timestamp()))
                    {
                        let mut snap =
                            OvernightSnapshot::create(&pos, quote, checkpoint_type, &s.trading_day);
                        snap.checkpoint_ts = super::candidates::label(self.now_utc().timestamp());
                        snap.created_at = self.now_utc().timestamp();
                        tracing::info!(
                            "🌙 [影子跟踪] 记录收盘前2分钟快照: 合约={} 方向={} 最新={:.2} 假设平仓价={:.2} 盈亏={:+.2}点({:+.2}R)",
                            snap.instrument_id,
                            snap.direction,
                            snap.checkpoint_last,
                            snap.hypo_exit_price,
                            snap.hypo_pnl_pts,
                            snap.hypo_pnl_r,
                        );
                        if let Some(ref path) = tracking_path {
                            if let Err(e) = append_snapshot_jsonl(path, &snap) {
                                tracing::warn!("写入隔夜快照失败: {e}");
                            }
                        }
                        s.recorded_checkpoints.insert(checkpoint_key);
                        s.overnight_snapshots.insert(pos.id.clone(), snap);
                    }
                }
            }
        }
    }

    fn update_overnight_next_open(&self, s: &mut ExecutionState) {
        let now_ts = self.now_utc().timestamp();
        let tracking_path = self.overnight_tracking_path();
        let last_gap = s.quote_gaps.iter().copied().max();
        for snap in s.overnight_snapshots.values_mut() {
            let quote = s.quotes.get(&snap.instrument_id.to_uppercase());
            if snap.observe_next_session(quote, now_ts, s.started_at, last_gap) {
                tracing::info!(instrument = %snap.instrument_id, status = %snap.open_observation_status,
                    expected_open = ?snap.expected_next_open_ts, observed_at = ?snap.first_observed_ts,
                    "隔夜开盘观测状态已更新");
                if let Some(ref path) = tracking_path {
                    let _ = append_snapshot_jsonl(path, snap);
                }
                if snap.actual_exit_ts.is_some() {
                    if let Some(path) = self.overnight_attribution_path() {
                        let _ = append_snapshot_jsonl(&path, snap);
                    }
                }
            }
        }
    }

    pub async fn get_trade_statistics(&self) -> TradeStatistics {
        let s = self.state.lock().await;
        Self::trade_statistics(&s.history)
    }

    pub async fn get_strategy_trade_statistics(&self) -> TradeStatistics {
        let s = self.state.lock().await;
        Self::trade_statistics_iter(
            s.history
                .iter()
                .filter(|trade| trade.is_strategy_evaluation_included()),
        )
    }

    fn trade_statistics(history: &[TradeRecord]) -> TradeStatistics {
        Self::trade_statistics_iter(history)
    }

    fn trade_statistics_iter<'a>(
        history: impl IntoIterator<Item = &'a TradeRecord>,
    ) -> TradeStatistics {
        let mut stats = TradeStatistics::default();
        let (mut wins, mut losses) = (0.0, 0.0);
        for t in history {
            stats.total_trades += 1;
            stats.total_r += t.r_multiple;
            stats.total_pnl += t.realized_pnl_amount;
            if t.r_multiple > 0.0 {
                stats.win_trades += 1;
                wins += t.r_multiple;
            }
            if t.r_multiple < 0.0 {
                stats.loss_trades += 1;
                losses -= t.r_multiple;
            }
            if t.tier == PositionTier::Large {
                stats.large_trades_count += 1;
            } else {
                stats.small_trades_count += 1;
            }
            *stats
                .exit_reason_breakdown
                .entry(t.exit_reason.clone())
                .or_default() += 1;
        }
        if stats.total_trades > 0 {
            stats.win_rate_pct = stats.win_trades as f64 / stats.total_trades as f64 * 100.0;
            stats.avg_r = stats.total_r / stats.total_trades as f64;
        }
        stats.profit_factor = if losses > 0.0 { wins / losses } else { wins };
        stats
    }

    fn execution_quality_summary(history: &[TradeRecord]) -> ExecutionQualitySummary {
        let mut summary = ExecutionQualitySummary::default();
        for trade in history {
            let class = trade.effective_execution_class();
            let key = match class {
                ExecutionClass::Normal => "normal",
                ExecutionClass::ManualIntervention => "manual_intervention",
                ExecutionClass::InfrastructureIncident => "infrastructure_incident",
                ExecutionClass::BrokerReconciliation => "broker_reconciliation",
                ExecutionClass::Unreviewed => "unreviewed",
            };
            *summary.by_class.entry(key.into()).or_default() += 1;
            if trade.is_strategy_evaluation_included() {
                summary.included_count += 1;
            } else {
                summary.excluded_count += 1;
                summary.excluded_pnl += trade.realized_pnl_amount;
            }
            if class == ExecutionClass::InfrastructureIncident {
                summary.incident_pnl += trade.realized_pnl_amount;
            }
            if class == ExecutionClass::Unreviewed {
                summary.unreviewed_count += 1;
            }
        }
        summary
    }

    pub async fn register_condition(
        &self,
        event_id: Option<i64>,
        symbol: &str,
        instrument_id: &str,
        dir: Dir,
        entry: f64,
        stop: f64,
        target: f64,
        score: f64,
        warning_ts: &str,
    ) -> Result<String> {
        self.register_condition_with_evidence(
            event_id,
            symbol,
            instrument_id,
            dir,
            entry,
            stop,
            target,
            score,
            warning_ts,
            None,
        )
        .await
    }

    pub async fn register_condition_with_evidence(
        &self,
        event_id: Option<i64>,
        symbol: &str,
        instrument_id: &str,
        dir: Dir,
        entry: f64,
        stop: f64,
        target: f64,
        score: f64,
        warning_ts: &str,
        evidence: Option<serde_json::Value>,
    ) -> Result<String> {
        // 检查点 ①：注册即拒。信号在行情已失效时就不该产生候选，
        // 省掉后续撮合、资金与授权的全部开销。
        anyhow::ensure!(
            !self.route_entry_blocked(instrument_id).await,
            "行情路由已阻断 {instrument_id} 的新增开仓，信号不入场"
        );
        let payload = serde_json::json!({"id":event_id,"signal_id":format!("{}:{}:{}",symbol,if dir==Dir::Up {"up"}else{"down"},warning_ts),
            "symbol":symbol,"instrument_id":instrument_id,"direction":if dir==Dir::Up {"up"}else{"down"},
            "entry":entry,"stop":stop,"target":target,"entry_score":score,"warning_ts":warning_ts,"source_evidence":evidence});
        let fallback = self.get_config().await;
        let identity = self.identity.read().await.clone();
        let mut state = self.state.lock().await;
        let definition = state.definition.clone();
        let cfg = state.active_config.as_ref().unwrap_or(&fallback).clone();
        let context = StrategyContext {
            instance_id: &identity.1,
            positions: &[],
            orders: &[],
            conditions: &[],
            account: None,
            quotes: &state.quotes,
            config: &cfg,
            allow_entries: !state.paused,
        };
        let actions = self.registry.strategy(&definition)?.on_event(
            &StrategyEvent::Signal {
                source: N_STRATEGY.into(),
                payload,
            },
            &context,
            &mut serde_json::Value::Null,
        )?;
        let plan = actions
            .into_iter()
            .find_map(|a| {
                if let TradeIntent::Open(p) = a {
                    Some(p)
                } else {
                    None
                }
            })
            .ok_or_else(|| anyhow::anyhow!("策略未产生入场计划"))?;
        let mut next = state.clone();
        let id = self.insert_plan(&mut next, plan, definition, cfg, identity)?;
        self.commit_state(&mut state, next)?;
        id.ok_or_else(|| anyhow::anyhow!("仓位为零，入场计划已正常拒绝"))
    }

    pub async fn cancel_condition(&self, id: &str) -> Result<bool> {
        let mut s = self.state.lock().await;
        if !s.conditions.get(id).is_some_and(|o| {
            !matches!(
                o.state,
                ConditionState::Filled | ConditionState::Closing | ConditionState::Closed
            )
        }) {
            return Ok(false);
        }
        s.abort_entry(id, "manual_cancel");
        if let Some(o) = s.conditions.get_mut(id) {
            o.state = ConditionState::Canceled;
            o.note = "已取消后续开仓，正在处理剩余委托".into();
        }
        self.save(&mut s)?;
        Ok(true)
    }

    pub async fn confirm_open(&self, id: &str) -> Result<bool> {
        // 检查点 ②：授权即拒，挡住"阻断发生前就已排队"的候选。
        let blocks = self.route_entry_blocks.read().await.clone();
        let mut s = self.state.lock().await;
        if !s
            .conditions
            .get(id)
            .is_some_and(|o| o.state == ConditionState::WaitingConfirm)
            || s.entry_stopped(id)
            || s.paused
        {
            return Ok(false);
        }
        if s.conditions
            .get(id)
            .is_some_and(|o| Self::route_blocks_contract(&blocks, &o.instrument_id))
        {
            return Ok(false);
        }
        s.authorized_entries.insert(id.into());
        let o = s.conditions.get_mut(id).unwrap();
        o.state = ConditionState::Triggered;
        if o.trigger_ts.is_none() {
            o.trigger_ts = Some(self.now_local().format("%Y-%m-%d %H:%M:%S").to_string());
        }
        o.note = "已确认，等待有效盘口提交委托；尚未成交".into();
        self.save(&mut s)?;
        Ok(true)
    }

    /// Complete counter snapshots are replayable. Only trade records change holdings.
    pub async fn reconcile(&self, snapshot: &serde_json::Value) -> Result<ReconcileEvents> {
        self.reconcile_inner(snapshot, false).await
    }

    /// Unknown submissions reserve quantity to prevent duplicate closes. They
    /// may be released only with durable bridge evidence plus a fresh broker
    /// snapshot proving that the request never arrived and no fill occurred.
    pub async fn unknown_submission_refs(&self) -> Vec<String> {
        let s = self.state.lock().await;
        // The order store is authoritative. `unsettled_orders` is only a
        // derived acceleration index and an old process/state migration may
        // leave it incomplete. A missing index entry must not make an
        // unknown close invisible to the restart audit while the same order
        // still reserves position quantity through `condition_progress()`.
        s.orders
            .iter()
            .filter_map(|(reference, order)| {
                (order.reason.is_some()
                    && matches!(order.phase, OrderPhase::Unknown | OrderPhase::CancelPending)
                    && order.filled == 0
                    && order.reported_filled == 0)
                    .then(|| reference.clone())
            })
            .collect()
    }

    pub async fn reconcile_unknown_submission(
        &self,
        reference: &str,
        snapshot: &serde_json::Value,
        journal: &SubmissionJournalRecord,
        journal_count: usize,
    ) -> Result<bool> {
        anyhow::ensure!(journal_count > 0, "桥接报单日志为空，不能安全核销");
        anyhow::ensure!(!journal.found, "桥接报单日志存在该委托，不能按未发送核销");
        let health = &snapshot["health"];
        anyhow::ensure!(
            health["ready"].as_bool().unwrap_or(false)
                && health["logged_in"].as_bool().unwrap_or(false)
                && !health["sync_pending"].as_bool().unwrap_or(true),
            "柜台尚未完成订单、成交和持仓对账"
        );

        let mut s = self.state.lock().await;
        let Some(order) = s.orders.get(reference).cloned() else {
            anyhow::bail!("本地委托不存在")
        };
        if matches!(order.phase, OrderPhase::Terminal | OrderPhase::Rejected) {
            return Ok(false);
        }
        anyhow::ensure!(
            matches!(order.phase, OrderPhase::Unknown | OrderPhase::CancelPending)
                && order.reason.is_some()
                && order.filled == 0
                && order.reported_filled == 0,
            "该委托当前状态不允许按幽灵委托核销"
        );
        for key in [
            "orders_updated_at",
            "trades_updated_at",
            "positions_updated_at",
        ] {
            anyhow::ensure!(
                health[key].as_f64().unwrap_or_default() > order.submitted_at as f64,
                "柜台快照早于该委托，不能安全核销"
            );
        }
        anyhow::ensure!(
            !snapshot["orders"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|raw| { raw["order_ref"].as_str() == Some(reference) }),
            "柜台订单中存在该委托，不能按未发送核销"
        );
        anyhow::ensure!(
            !snapshot["trades"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|raw| { raw["order_ref"].as_str() == Some(reference) }),
            "柜台成交中存在该委托，不能按未发送核销"
        );
        let position = s
            .positions
            .get(&order.condition_id)
            .filter(|position| !position.is_closed && position.volume > 0);
        // A close order is opposite to the held broker side. Derive the side
        // from the immutable request so an externally closed position can
        // still release a proven stale ghost instead of reserving forever.
        let broker_direction = if order.request.direction == "sell" {
            "buy"
        } else {
            "sell"
        };
        let instrument_id = position
            .map(|position| position.instrument_id.as_str())
            .unwrap_or(order.request.instrument_id.as_str());
        let expected: i32 = s
            .positions
            .values()
            .filter(|candidate| {
                !candidate.is_closed
                    && candidate.instrument_id.eq_ignore_ascii_case(instrument_id)
                    && (if candidate.direction == "up" {
                        "buy"
                    } else {
                        "sell"
                    }) == broker_direction
            })
            .map(|candidate| candidate.volume)
            .sum();
        let actual: i32 = snapshot["broker_positions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|raw| {
                raw["instrument_id"]
                    .as_str()
                    .unwrap_or("")
                    .eq_ignore_ascii_case(instrument_id)
                    && raw["direction"].as_str() == Some(broker_direction)
            })
            .map(|raw| raw["position"].as_i64().unwrap_or_default() as i32)
            .sum();
        let current_day = health["trading_day"].as_str().unwrap_or("");
        let stale_before_journal = journal.predates_journal
            && !current_day.is_empty()
            && !order.trading_day.is_empty()
            && normalize_date_key(current_day) > normalize_date_key(&order.trading_day);
        anyhow::ensure!(
            journal.covered || stale_before_journal,
            "桥接报单日志范围未覆盖该委托编号，且委托尚未跨交易日，不能安全核销"
        );
        anyhow::ensure!(
            if stale_before_journal {
                actual == expected
            } else {
                expected > 0 && actual >= expected
            },
            "柜台持仓与托管持仓不一致，可能存在未回报成交或外部交易，禁止核销"
        );

        let order = s.orders.get_mut(reference).unwrap();
        order.phase = OrderPhase::Rejected;
        order.cancel_attempts = 0;
        order.note = if stale_before_journal && expected == 0 {
            "跨日对账核销：旧委托未进入当前桥接日志，最新柜台订单/成交无此记录，且对应柜台与托管持仓均已归零；确认未形成额外成交，已解除历史安全占用".into()
        } else if stale_before_journal {
            "跨日对账核销：委托早于当前桥接日志，最新柜台订单/成交无此记录，且柜台持仓与全部托管持仓完全一致；确认旧报单未形成成交，已解除防重复占用".into()
        } else {
            "对账核销：桥接持久化日志无此委托，最新柜台订单/成交也无记录，且持仓未减少；确认原报单未到柜台，已解除防重复占用".into()
        };
        s.record_order_update(reference);
        self.save(&mut s)?;
        tracing::warn!(
            order_ref = reference,
            "幽灵委托经多源证据核销，已解除防重复占用"
        );
        Ok(true)
    }

    /// Reconcile broker state and forward `ExecutionUpdate` to strategies that
    /// handle it, under a single `state` lock acquisition.
    pub async fn reconcile_and_dispatch(
        &self,
        snapshot: &serde_json::Value,
    ) -> Result<ReconcileEvents> {
        self.reconcile_inner(snapshot, true).await
    }

    async fn reconcile_inner(
        &self,
        snapshot: &serde_json::Value,
        dispatch_execution_update: bool,
    ) -> Result<ReconcileEvents> {
        let fallback_config = self.get_config().await;
        let identity = self.identity.read().await.clone();
        let mut guard = self.state.lock().await;

        let was_ready_connected = guard.broker_ready && guard.broker_connected;
        let old_entry_funds = guard.entry_funds.clone();
        let old_error = guard.error.clone();
        let h = &snapshot["health"];
        let user_id = h["user_id"].as_str().unwrap_or("");
        let day = h["trading_day"].as_str().unwrap_or("");
        let day_changing = !day.is_empty()
            && h["logged_in"].as_bool().unwrap_or(false)
            && guard.trading_day != day;
        let needs_rollback_clone = guard.persistence_error.is_some()
            || guard.comparison.archive_error.is_some()
            || (!user_id.is_empty() && (guard.account.is_none() || day_changing))
            || !guard.broker_trade_replay.as_ref().is_some_and(|cached| {
                cached.snapshot == snapshot["trades"]
                    && cached
                        .trades
                        .iter()
                        .all(|(key, _)| guard.seen_trades.contains(key))
            })
            || !guard.broker_order_replay.as_ref().is_some_and(|cached| {
                cached.local_revision == guard.orders.revision()
                    && cached.snapshot == snapshot["orders"]
            });

        let result = if needs_rollback_clone {
            let mut next = guard.clone();
            match self.reconcile_snapshot(&mut next, snapshot) {
                Ok(res) => {
                    *guard = next;
                    Ok(res)
                }
                Err(e) => Err(e),
            }
        } else {
            self.reconcile_snapshot(&mut *guard, snapshot)
        };

        let (events, durable_changed) = match result {
            Ok(res) => res,
            Err(e) => {
                guard.broker_ready = false;
                guard.error = Some(format!("柜台成交恢复失败，暂停新报单: {e}"));
                return Err(e);
            }
        };

        let now = self.now_utc().timestamp();
        let now_ready_connected = guard.broker_ready && guard.broker_connected;
        let funds_changed = match (&old_entry_funds, &guard.entry_funds) {
            (None, None) => false,
            (Some(a), Some(b)) => {
                (a.available - b.available).abs() > 1e-6 || (a.margin - b.margin).abs() > 1e-6
            }
            _ => true,
        };
        let funds_became_fresh = !old_entry_funds.as_ref().is_some_and(|f| f.fresh(now))
            && guard.entry_funds.as_ref().is_some_and(|f| f.fresh(now));
        let recheck_quotes = durable_changed
            || (!was_ready_connected && now_ready_connected)
            || old_error != guard.error
            || funds_changed
            || funds_became_fresh
            || (old_entry_funds != guard.entry_funds && !guard.entry_funding_waits.is_empty());
        if recheck_quotes {
            // Recheck the last book under the same lock, committing only changes made by this recheck.
            self.observe_quotes_locked(
                &mut *guard,
                HashMap::new(),
                false,
                None,
                &fallback_config,
                &identity,
            )?;
        }
        if dispatch_execution_update && self.handles_execution_update(&*guard, &fallback_config) {
            let event = StrategyEvent::ExecutionUpdate(snapshot.clone());
            self.dispatch_observation_locked(
                &mut *guard,
                &event,
                &fallback_config,
                &identity,
                true,
            )?;
        }
        Ok(events)
    }

    fn reconcile_snapshot(
        &self,
        s: &mut ExecutionState,
        snapshot: &serde_json::Value,
    ) -> Result<(ReconcileEvents, bool)> {
        let mut events = ReconcileEvents::default();
        s.account_snapshot = serde_json::from_value(snapshot["account"].clone()).ok();
        s.broker_positions =
            serde_json::from_value(snapshot["broker_positions"].clone()).unwrap_or_default();
        let h = &snapshot["health"];
        s.broker_connected = h["logged_in"].as_bool().unwrap_or(false)
            && h["settlement_confirmed"]
                .as_bool()
                .unwrap_or_else(|| h["ready"].as_bool().unwrap_or(false))
            && snapshot["bridge_online"].as_bool().unwrap_or(true);
        s.broker_ready = h["ready"].as_bool().unwrap_or(false)
            && snapshot["bridge_online"].as_bool().unwrap_or(true);
        // The CTP sidecar advances this timestamp only after a successful
        // order query. Its ready flag covers the full initial reconciliation.
        s.broker_orders_synced_at =
            if s.broker_ready && s.broker_connected && h["sync_error"].is_null() {
                h["orders_updated_at"].as_f64().unwrap_or_default()
            } else {
                0.0
            };
        if h["user_id"].as_str().unwrap_or("").is_empty() {
            events.account = s.account_snapshot.clone();
            return Ok((events, false));
        }
        let account = format!(
            "{}:{}",
            h["broker_id"].as_str().unwrap_or(""),
            h["user_id"].as_str().unwrap_or("")
        );
        if s.account.as_ref().is_some_and(|old| old != &account) {
            s.broker_ready = false;
            s.broker_connected = false;
            s.error = Some("柜台账户与持久化执行状态不一致，禁止交易".into());
            events.account = s.account_snapshot.clone();
            return Ok((events, false));
        }
        let mut durable_changed = s.account.as_deref() != Some(account.as_str());
        if durable_changed {
            s.account = Some(account);
        }
        if let (Some(available), Some(margin), Some(updated_at)) = (
            snapshot["account"]["available"].as_f64(),
            snapshot["account"]["curr_margin"]
                .as_f64()
                .or_else(|| snapshot["account"]["margin"].as_f64()),
            snapshot["account"]["updated_at"].as_f64(),
        ) {
            if available.is_finite()
                && margin.is_finite()
                && updated_at.is_finite()
                && s.entry_funds
                    .as_ref()
                    .is_none_or(|old| updated_at >= old.updated_at)
            {
                s.entry_funds = Some(EntryFunds {
                    available,
                    margin,
                    updated_at,
                });
            }
        }
        let day = h["trading_day"].as_str().unwrap_or("").to_string();
        if !day.is_empty() && h["logged_in"].as_bool().unwrap_or(false) && s.trading_day != day {
            s.trading_day = day.clone();
            s.loss_r = 0.0;
            durable_changed = true;
        }
        let broker_orders = &snapshot["orders"];
        if !s.broker_order_replay.as_ref().is_some_and(|old| {
            old.local_revision == s.orders.revision() && old.snapshot == *broker_orders
        }) {
            for raw in snapshot["orders"].as_array().into_iter().flatten() {
                let r = raw["order_ref"].as_str().unwrap_or("");
                if let Some(order) = s.orders.get(r) {
                    if !raw["instrument_id"]
                        .as_str()
                        .unwrap_or("")
                        .eq_ignore_ascii_case(&order.request.instrument_id)
                    {
                        continue;
                    }
                    let volume = raw["volume_total_original"]
                        .as_i64()
                        .filter(|qty| *qty > 0)
                        .map_or(order.request.volume, |qty| qty as i32);
                    let reported_filled = order
                        .reported_filled
                        .max(raw["volume_traded"].as_i64().unwrap_or(0) as i32);
                    let status = raw["status"].as_str().unwrap_or("");
                    let phase = match status {
                        "all_traded" | "canceled" | "part_traded_canceled" => OrderPhase::Terminal,
                        "rejected" => OrderPhase::Rejected,
                        _ => OrderPhase::Working,
                    };
                    let phase = if order.phase != OrderPhase::Terminal
                        && (order.phase != OrderPhase::CancelPending
                            || phase == OrderPhase::Terminal
                            || phase == OrderPhase::Rejected)
                    {
                        phase
                    } else {
                        order.phase.clone()
                    };
                    let note = raw["status_msg"].as_str().unwrap_or("");
                    if order.request.volume != volume
                        || order.reported_filled != reported_filled
                        || order.phase != phase
                        || order.note != note
                    {
                        let order = s.orders.get_mut(r).unwrap();
                        order.request.volume = volume;
                        order.reported_filled = reported_filled;
                        order.phase = phase;
                        note.clone_into(&mut order.note);
                        durable_changed = true;
                    }
                }
            }
            s.broker_order_replay = Some(Arc::new(BrokerOrderReplay {
                snapshot: broker_orders.clone(),
                local_revision: s.orders.revision(),
            }));
        }
        let raw_trades = &snapshot["trades"];
        let replay = match &s.broker_trade_replay {
            Some(cached) if cached.snapshot == *raw_trades => cached.clone(),
            _ => {
                let mut trades = raw_trades
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(serde::Deserialize::deserialize)
                    .collect::<std::result::Result<Vec<TraderTradeRecord>, _>>()?;
                trades.sort_by_cached_key(|trade| {
                    (
                        normalize_date_key(trade_report_day(trade)),
                        trade_session_phase(&trade.trade_time),
                        trade.trade_time.clone(),
                        trade.offset != "open",
                        trade.order_ref.parse::<u64>().unwrap_or(0),
                        trade.trade_id.clone(),
                    )
                });
                let replay = Arc::new(BrokerTradeReplay {
                    snapshot: raw_trades.clone(),
                    trades: trades
                        .into_iter()
                        .map(|trade| {
                            let key = format!(
                                "{}:{}:{}:{}:{}",
                                trade_report_day(&trade),
                                trade.exchange_id,
                                trade.instrument_id,
                                trade.direction,
                                trade.trade_id
                            );
                            (key, trade)
                        })
                        .collect(),
                });
                s.broker_trade_replay = Some(replay.clone());
                replay
            }
        };
        for (key, trade) in &replay.trades {
            let fill_day = trade_report_day(trade);
            let resolved = super::trade_time::resolve(
                &trade.instrument_id,
                &trade.trade_date,
                &trade.trade_time,
                &trade.trading_day,
                s.orders
                    .get(&trade.order_ref)
                    .map(|o| o.submitted_at)
                    .filter(|t| *t > 0),
            );
            let natural_ts = resolved.timestamp.clone().unwrap_or_default();
            if s.trade_times.get(key) != Some(&resolved) {
                if !s.trade_times.contains_key(key) && resolved.timestamp.is_none() {
                    tracing::warn!(instrument = %trade.instrument_id, order_ref = %trade.order_ref,
                        "成交自然时间无法确认，保留原始字段；价格保护继续，禁止猜测日期");
                }
                s.repair_trade_time(key, trade, &resolved);
                s.trade_times.insert(key.clone(), resolved);
                durable_changed = true;
            }
            if s.seen_trades.contains(key) {
                continue;
            }
            let Some(order) = s.orders.get(&trade.order_ref).cloned() else {
                // If it's a close trade from outside (e.g. mobile app) matching an open position:
                if trade.offset != "open"
                    && trade.volume > 0
                    && trade.price.is_finite()
                    && trade.price > 0.0
                {
                    durable_changed = true;
                    let matching_pos_id = s
                        .positions
                        .iter()
                        .find(|(_, p)| {
                            !p.is_closed
                                && p.volume > 0
                                && p.instrument_id.eq_ignore_ascii_case(&trade.instrument_id)
                                && (if p.direction == "up" { "sell" } else { "buy" })
                                    == trade.direction
                                && trade_is_after_position_open(&trade, p)
                        })
                        .map(|(id, _)| id.clone());

                    if let Some(pos_id) = matching_pos_id {
                        s.seen_trades.insert(key.clone());
                        let close_vol = trade.volume.min(s.positions[&pos_id].volume);
                        s.record_fill_link(key, &pos_id, trade, close_vol);
                        let original_multiple = s.opening_multiple(&pos_id);
                        let pos = s.positions.get_mut(&pos_id).unwrap();
                        let points = (trade.price - pos.fill_price)
                            * if pos.direction == "up" { 1.0 } else { -1.0 };
                        pos.volume -= close_vol;
                        pos.is_closed = pos.volume == 0;
                        pos.exit_price = Some(trade.price);
                        pos.exit_reason = Some("external_manual".into());
                        let r = points / pos.risk.max(1e-9);
                        let mult = original_multiple.unwrap_or_else(|| self.client.multiplier(&pos.instrument_id));
                        let pnl_amount = points * mult * close_vol as f64;
                        let cond = s.conditions.get(&pos_id).cloned();
                        let rec = TradeRecord {
                            origin: pos.origin.clone(),
                            signal_evidence: cond
                                .as_ref()
                                .and_then(|c| c.frozen.as_ref())
                                .filter(|f| {
                                    f.definition.strategy_id != N_STRATEGY
                                        && !f.plan.evidence.is_null()
                                })
                                .map(|f| f.plan.evidence.clone()),
                            id: key.clone(),
                            condition_order_id: pos.id.clone(),
                            symbol: pos.symbol.clone(),
                            instrument_id: pos.instrument_id.clone(),
                            direction: pos.direction.clone(),
                            tier: pos.tier,
                            volume: close_vol,
                            fill_price: pos.fill_price,
                            exit_price: trade.price,
                            risk: pos.risk,
                            initial_stop_price: pos.initial_stop_price,
                            target_price: pos.target_price,
                            open_ts: pos.open_ts.clone(),
                            exit_ts: natural_ts.clone(),
                            exit_reason: "external_manual".into(),
                            realized_pnl_pts: points,
                            realized_pnl_amount: pnl_amount,
                            r_multiple: r,
                            max_mfe_r: pos.max_mfe_r,
                            max_mae_r: pos.max_mae_r,
                            bars_held: pos.bars_held,
                            event_id: cond.as_ref().and_then(|c| c.event_id).or(pos.event_id),
                            planned_entry_price: cond
                                .as_ref()
                                .map(|c| c.entry_price)
                                .or(pos.planned_entry_price),
                            score: cond.as_ref().map(|c| c.score).or(pos.score),
                            warning_bar_ts: cond
                                .as_ref()
                                .map(|c| c.warning_bar_ts.clone())
                                .or_else(|| pos.warning_bar_ts.clone()),
                            trigger_ts: cond
                                .as_ref()
                                .and_then(|c| c.trigger_ts.clone())
                                .or_else(|| pos.trigger_ts.clone()),
                            order_insert_ts: pos.order_insert_ts.clone(),
                            user_note: Some("手机/外部平仓".into()),
                            is_manual: true,
                            execution_assessment: Some(pos.assessment_for_close(
                                ExecutionClass::ManualIntervention,
                                self.now_utc().timestamp(),
                            )),
                        };
                        if pos.is_closed {
                            if let Some(c) = s.conditions.get_mut(&pos_id) {
                                c.state = ConditionState::Closed;
                                c.note = "外部手动平仓完成".into();
                            }
                            s.closes.remove(&pos_id);
                        }
                        s.p3_runner.record_intervention(&rec);
                        events
                            .closes
                            .push(crate::notify::email::LiveTradeCloseNotice {
                                instance_id: pos.origin.instance_id.clone(),
                                instance_name: pos.origin.instance_id.clone(),
                                symbol: pos.symbol.clone(),
                                instrument_id: pos.instrument_id.clone(),
                                signal_id: cond.as_ref().and_then(|c| c.event_id).or(pos.event_id),
                                direction: pos.direction.clone(),
                                volume: close_vol,
                                fill_price: pos.fill_price,
                                exit_price: trade.price,
                                planned_exit_price: None,
                                exit_reason: "external_manual".into(),
                                slippage_pts: None,
                                slippage_amount: None,
                                realized_pnl_pts: points,
                                realized_pnl_amount: pnl_amount,
                                planned_pnl_amount: None,
                                pnl_diff_amount: None,
                                r_multiple: r,
                                bars_held: pos.bars_held as i64,
                                exit_ts: natural_ts.clone(),
                                account: s.account_snapshot.clone(),
                            });
                        s.history.push(rec);
                    } else {
                        // Mark external close trade as seen if no matching open position exists,
                        // preventing lingering unconsumed trades from matching future positions.
                        s.seen_trades.insert(key.clone());
                    }
                }
                continue;
            };
            if !trade
                .instrument_id
                .eq_ignore_ascii_case(&order.request.instrument_id)
            {
                continue;
            }
            anyhow::ensure!(
                trade.volume > 0 && trade.price.is_finite() && trade.price > 0.0,
                "柜台成交记录不合法"
            );
            let expected_dir = &order.request.direction;
            anyhow::ensure!(
                &trade.direction == expected_dir
                    && ((trade.offset == "open") == order.reason.is_none()),
                "成交回报与委托方向不一致"
            );
            anyhow::ensure!(
                order.filled + trade.volume <= order.request.volume,
                "成交数量超过该委托计划数量"
            );
            if order.reason.is_some() {
                anyhow::ensure!(
                    s.positions
                        .get(&order.condition_id)
                        .is_some_and(|p| p.volume >= trade.volume),
                    "平仓成交缺少对应开仓成交，等待完整快照"
                );
            }
            s.seen_trades.insert(key.clone());
            s.record_fill_link(key, &order.condition_id, trade, trade.volume);
            durable_changed = true;
            let ord = s.orders.get_mut(&trade.order_ref).unwrap();
            ord.filled += trade.volume;
            if order.reason.is_none() {
                ord.entry_fill_notional += trade.price * trade.volume as f64;
            }
            if ord.filled >= ord.request.volume {
                ord.phase = OrderPhase::Terminal;
            }
            let cond = s.conditions[&order.condition_id].clone();
            let original_multiple = s.opening_multiple(&cond.id);
            if order.reason.is_none() {
                let order_insert_ts = s
                    .orders
                    .get(&trade.order_ref)
                    .filter(|o| o.submitted_at > 0)
                    .map(|o| super::candidates::label(o.submitted_at));
                // An ordinary timeout cancels the unfilled remainder, not a
                // broker-confirmed fill. Do not compare exchange seconds with
                // the local submission clock to decide whether to flatten.
                let entry_aborted = match s.entry_stops.get(&cond.id) {
                    Some(EntryStop::Timeout(t)) => {
                        let confirmed = t.order_ref == trade.order_ref
                            && !natural_ts.is_empty()
                            && !order.trading_day.is_empty()
                            && normalize_date_key(fill_day)
                                == normalize_date_key(&order.trading_day);
                        if confirmed {
                            tracing::info!(condition_id = %cond.id, order_ref = %trade.order_ref,
                                broker_trade_time = %trade.trade_time, submitted_at = order.submitted_at,
                                timeout_deadline = t.deadline,
                                "入场超时后确认原委托成交，保留已成交持仓");
                        }
                        !confirmed
                    }
                    Some(EntryStop::Abort { .. }) => true,
                    None => false,
                };
                if natural_ts.is_empty() && !s.positions.contains_key(&cond.id) {
                    s.unresolved_open_observed_at
                        .insert(cond.id.clone(), self.now_utc().timestamp());
                }
                let pos = s
                    .positions
                    .entry(cond.id.clone())
                    .or_insert_with(|| ManagedPosition {
                        origin: cond.origin.clone(),
                        id: cond.id.clone(),
                        condition_order_id: cond.id.clone(),
                        symbol: cond.symbol.clone(),
                        instrument_id: cond.instrument_id.clone(),
                        direction: cond.direction.clone(),
                        tier: cond.tier,
                        fill_price: trade.price,
                        initial_stop_price: cond.stop_price,
                        target_price: cond.target_price,
                        risk: cond.risk,
                        volume: 0,
                        open_ts: natural_ts.clone(),
                        bars_held: 0,
                        max_mfe_r: 0.0,
                        max_mae_r: 0.0,
                        trailing_grade: 0,
                        current_stop_price: cond.stop_price,
                        lot1_closed: false,
                        exit_reason: None,
                        exit_price: None,
                        is_closed: false,
                        realized_pnl_pts: None,
                        r_multiple: None,
                        event_id: cond.event_id,
                        planned_entry_price: Some(cond.entry_price),
                        score: Some(cond.score),
                        warning_bar_ts: Some(cond.warning_bar_ts.clone()),
                        trigger_ts: cond.trigger_ts.clone(),
                        order_insert_ts: order_insert_ts.clone(),
                        user_note: None,
                        is_manual: false,
                        execution_assessment: Some(
                            order.execution_assessment.clone().unwrap_or_else(|| {
                                ExecutionAssessment::normal(
                                    self.now_utc().timestamp(),
                                    AssessmentActor::System,
                                )
                            }),
                        ),
                    });
                if pos.order_insert_ts.is_none() {
                    pos.order_insert_ts = order_insert_ts;
                }
                if pos.trigger_ts.is_none() {
                    pos.trigger_ts = cond.trigger_ts.clone();
                }
                let sign = if pos.direction == "up" { 1.0 } else { -1.0 };
                let old_peak_price = pos.fill_price + sign * pos.max_mfe_r * pos.risk;
                let old_adverse_price = pos.fill_price + sign * pos.max_mae_r * pos.risk;
                let qty = pos.volume + trade.volume;
                pos.fill_price = (pos.fill_price * pos.volume as f64
                    + trade.price * trade.volume as f64)
                    / qty as f64;
                pos.volume = qty;
                pos.risk = if cond.stop_price > 0.0 {
                    (pos.fill_price - cond.stop_price).abs().max(1e-9)
                } else {
                    cond.risk
                };
                // Partial entry fills can change cost and initial R. Preserve
                // observed price extremes instead of retaining an R from another basis.
                pos.max_mfe_r = ((old_peak_price - pos.fill_price) * sign / pos.risk).max(0.0);
                pos.max_mae_r = ((old_adverse_price - pos.fill_price) * sign / pos.risk).min(0.0);
                pos.is_closed = false;
                let target_space = (cond.target_price - cond.entry_price) * sign;
                if cond
                    .frozen
                    .as_ref()
                    .is_none_or(|f| f.definition.exit_policy == "n_exit_v1")
                    && target_space <= cond.risk + 1e-6
                {
                    pos.target_price = pos.fill_price + sign * pos.risk;
                }
                if let Some(frozen) = &cond.frozen {
                    if let Some(target) = self
                        .registry
                        .exit(&frozen.definition.exit_policy)
                        .ok()
                        .and_then(|policy| policy.target_on_fill(pos, &frozen.plan))
                        .filter(|price| price.is_finite() && *price > 0.0)
                    {
                        pos.target_price = target;
                    }
                }
                // Stop exits include fills racing an entry cancellation. A partial
                // profit-taking task still closes only its requested first lot.
                if let Some(task) = s.closes.get_mut(&cond.id) {
                    if task.all {
                        task.target += trade.volume;
                    }
                } else if entry_aborted {
                    Self::latch_exit(s, &cond.id, "late_entry_fill", trade.price, true);
                } else if cond.stop_price > 0.0
                    && ((cond.direction == "up" && trade.price <= cond.stop_price)
                        || (cond.direction == "down" && trade.price >= cond.stop_price))
                {
                    Self::latch_exit(s, &cond.id, "stop", cond.stop_price, true);
                }
                if s.positions[&cond.id].volume != 1 {
                    s.p3_stall.invalidate(&cond.id, "entry_not_single");
                }
                if !s.closes.contains_key(&cond.id) {
                    let fill_at = super::candidates::parse_time(&natural_ts).ok();
                    let now = self.now_utc().timestamp();
                    s.p3_stall.register(
                        &cond,
                        &s.positions[&cond.id],
                        &trade.exchange_id,
                        fill_at,
                        now,
                    );
                    s.p3_runner.register(
                        &cond,
                        &s.positions[&cond.id],
                        &trade.exchange_id,
                        order.request.price,
                        fill_at,
                        now,
                    );
                }
                {
                    let p = &s.positions[&cond.id];
                    let mult = original_multiple.unwrap_or_else(|| self.client.multiplier(&cond.instrument_id));
                    let (slippage_pts, target_pts, stop_pts) = if cond.direction == "up" {
                        (
                            trade.price - cond.entry_price,
                            p.target_price - trade.price,
                            trade.price - p.initial_stop_price,
                        )
                    } else {
                        (
                            cond.entry_price - trade.price,
                            trade.price - p.target_price,
                            p.initial_stop_price - trade.price,
                        )
                    };
                    let slippage_amount = slippage_pts.abs() * mult * trade.volume as f64;
                    let target_amount = target_pts * mult * trade.volume as f64;
                    let stop_amount = stop_pts * mult * trade.volume as f64;
                    let rr = if stop_pts > 0.0 {
                        target_pts / stop_pts
                    } else {
                        p.target_price / cond.risk.max(1e-9)
                    };
                    events
                        .fills
                        .push(crate::notify::email::LiveTradeOpenNotice {
                            instance_id: cond.origin.instance_id.clone(),
                            instance_name: cond.origin.instance_id.clone(),
                            symbol: cond.symbol.clone(),
                            instrument_id: cond.instrument_id.clone(),
                            signal_id: cond.event_id,
                            direction: cond.direction.clone(),
                            volume: trade.volume,
                            fill_price: trade.price,
                            planned_entry_price: cond.entry_price,
                            slippage_pts,
                            slippage_amount,
                            target_price: p.target_price,
                            target_pts,
                            target_amount,
                            stop_price: p.initial_stop_price,
                            stop_pts,
                            stop_amount,
                            rr,
                            trade_time: natural_ts.clone(),
                            account: s.account_snapshot.clone(),
                        });
                }
            } else if let Some(pos) = s.positions.get_mut(&cond.id) {
                anyhow::ensure!(
                    trade.volume <= pos.volume,
                    "平仓成交超过托管数量，需要核对柜台持仓"
                );
                let points =
                    (trade.price - pos.fill_price) * if pos.direction == "up" { 1.0 } else { -1.0 };
                pos.volume -= trade.volume;
                pos.is_closed = pos.volume == 0;
                pos.exit_price = Some(trade.price);
                pos.exit_reason = order.reason.clone();
                let r = points / pos.risk.max(1e-9);
                let mult = original_multiple.unwrap_or_else(|| self.client.multiplier(&pos.instrument_id));
                let pnl_amount = points * mult * trade.volume as f64;
                let rec = TradeRecord {
                    origin: cond.origin.clone(),
                    signal_evidence: cond
                        .frozen
                        .as_ref()
                        .filter(|f| {
                            f.definition.strategy_id != N_STRATEGY && !f.plan.evidence.is_null()
                        })
                        .map(|f| f.plan.evidence.clone()),
                    id: key.clone(),
                    condition_order_id: cond.id.clone(),
                    symbol: pos.symbol.clone(),
                    instrument_id: pos.instrument_id.clone(),
                    direction: pos.direction.clone(),
                    tier: pos.tier,
                    volume: trade.volume,
                    fill_price: pos.fill_price,
                    exit_price: trade.price,
                    risk: pos.risk,
                    initial_stop_price: pos.initial_stop_price,
                    target_price: pos.target_price,
                    open_ts: pos.open_ts.clone(),
                    exit_ts: natural_ts.clone(),
                    exit_reason: order.reason.clone().unwrap(),
                    realized_pnl_pts: points,
                    realized_pnl_amount: pnl_amount,
                    r_multiple: r,
                    max_mfe_r: pos.max_mfe_r,
                    max_mae_r: pos.max_mae_r,
                    bars_held: pos.bars_held,
                    event_id: cond.event_id.or(pos.event_id),
                    planned_entry_price: Some(cond.entry_price).or(pos.planned_entry_price),
                    score: Some(cond.score).or(pos.score),
                    warning_bar_ts: Some(cond.warning_bar_ts.clone())
                        .or_else(|| pos.warning_bar_ts.clone()),
                    trigger_ts: cond.trigger_ts.clone().or_else(|| pos.trigger_ts.clone()),
                    order_insert_ts: pos.order_insert_ts.clone(),
                    user_note: s.closes.get(&cond.id).and_then(|t| t.note.clone()),
                    is_manual: order
                        .reason
                        .as_deref()
                        .is_some_and(|r| r.starts_with("manual"))
                        || s.closes.get(&cond.id).is_some_and(|t| t.note.is_some()),
                    execution_assessment: Some(
                        order
                            .execution_assessment
                            .as_ref()
                            .filter(|assessment| {
                                assessment.execution_class != ExecutionClass::Normal
                                    || !assessment.is_included()
                            })
                            .cloned()
                            .unwrap_or_else(|| {
                                pos.assessment_for_close(
                                    if order
                                        .reason
                                        .as_deref()
                                        .is_some_and(|reason| reason.starts_with("manual"))
                                        || s.closes
                                            .get(&cond.id)
                                            .is_some_and(|task| task.note.is_some())
                                    {
                                        ExecutionClass::ManualIntervention
                                    } else {
                                        ExecutionClass::Normal
                                    },
                                    self.now_utc().timestamp(),
                                )
                            }),
                    ),
                };
                if r < 0.0 && fill_day == s.trading_day {
                    s.loss_r -= r * trade.volume as f64;
                }
                if let Some(task) = s.closes.get_mut(&cond.id) {
                    task.filled += trade.volume;
                }
                if let Some(snap) = s.overnight_snapshots.get_mut(&cond.id) {
                    snap.finalize_actual_exit(
                        rec.exit_price,
                        &rec.exit_ts,
                        &rec.exit_reason,
                        rec.realized_pnl_pts,
                        rec.r_multiple,
                    );
                    tracing::info!(instrument = %snap.instrument_id, exit_price = ?snap.actual_exit_price,
                        execution_gap = snap.execution_gap, open_status = %snap.open_observation_status,
                        hold_vs_checkpoint_pts = ?snap.hold_vs_checkpoint_delta_pts,
                        overnight_delta_pts = ?snap.overnight_delta_pts, "跨时段持仓结果已更新；缺失开盘或执行中断不计有效隔夜归因");
                    if let Some(path) = self.overnight_attribution_path() {
                        if let Err(e) = append_snapshot_jsonl(&path, snap) {
                            tracing::warn!("写入隔夜归因记录失败: {e}");
                        }
                    }
                }
                s.p3_runner.record_intervention(&rec);
                {
                    let (
                        planned_exit_price,
                        planned_pnl_amount,
                        slippage_pts,
                        slippage_amount,
                        pnl_diff_amount,
                    ) = {
                        let planned_exit = match order.reason.as_deref() {
                            Some("target") | Some("target_1r") | Some("target_s1") => {
                                if pos.target_price > 0.0 {
                                    Some(pos.target_price)
                                } else if order.request.price > 0.0 {
                                    Some(order.request.price)
                                } else {
                                    None
                                }
                            }
                            Some("stop") => {
                                if pos.initial_stop_price > 0.0 {
                                    Some(pos.initial_stop_price)
                                } else if order.request.price > 0.0 {
                                    Some(order.request.price)
                                } else {
                                    None
                                }
                            }
                            Some("trailing") | Some("breakeven") => {
                                if pos.current_stop_price > 0.0 {
                                    Some(pos.current_stop_price)
                                } else if order.request.price > 0.0 {
                                    Some(order.request.price)
                                } else {
                                    None
                                }
                            }
                            _ => {
                                if order.request.price > 0.0 {
                                    Some(order.request.price)
                                } else {
                                    None
                                }
                            }
                        };
                        if let Some(planned) = planned_exit {
                            let sign = if pos.direction == "up" { 1.0 } else { -1.0 };
                            let planned_pts = (planned - pos.fill_price) * sign;
                            let planned_amt = planned_pts * mult * trade.volume as f64;
                            let slip_pts = (planned - trade.price) * sign;
                            let slip_amt = slip_pts.abs() * mult * trade.volume as f64;
                            let diff_amt = pnl_amount - planned_amt;
                            (
                                Some(planned),
                                Some(planned_amt),
                                Some(slip_pts),
                                Some(slip_amt),
                                Some(diff_amt),
                            )
                        } else {
                            (None, None, None, None, None)
                        }
                    };
                    events
                        .closes
                        .push(crate::notify::email::LiveTradeCloseNotice {
                            instance_id: cond.origin.instance_id.clone(),
                            instance_name: cond.origin.instance_id.clone(),
                            symbol: pos.symbol.clone(),
                            instrument_id: pos.instrument_id.clone(),
                            signal_id: cond.event_id.or(pos.event_id),
                            direction: pos.direction.clone(),
                            volume: trade.volume,
                            fill_price: pos.fill_price,
                            exit_price: trade.price,
                            planned_exit_price,
                            exit_reason: order.reason.clone().unwrap_or_else(|| "strategy".into()),
                            slippage_pts,
                            slippage_amount,
                            realized_pnl_pts: points,
                            realized_pnl_amount: pnl_amount,
                            planned_pnl_amount,
                            pnl_diff_amount,
                            r_multiple: r,
                            bars_held: pos.bars_held as i64,
                            exit_ts: natural_ts.clone(),
                            account: s.account_snapshot.clone(),
                        });
                }
                s.history.push(rec);
            }
        }
        durable_changed |= self.recheck_filled_sizing(s);
        durable_changed |= self.complete_partial_exits(s);
        // A terminal order may precede its trade callbacks: wait for every reported fill.
        let progress = s.orders.condition_progress();
        let mut condition_updates = Vec::new();
        for (id, condition) in &s.conditions {
            let p = progress.get(id.as_str()).copied().unwrap_or_default();
            let closing = s.closes.contains_key(id);
            let pos = s.positions.get(id);
            if !p.entry_unsettled && matches!(s.entry_stops.get(id), Some(EntryStop::Timeout(_))) {
                // A terminal order may precede its trade report. Once all
                // reported fills are reconciled, a new fill is exceptional.
                s.entry_stops.insert(
                    id.clone(),
                    EntryStop::Abort {
                        reason: "timeout_settled".into(),
                    },
                );
                durable_changed = true;
            }
            let volume = if p.open_filled > 0 && !p.entry_unsettled && s.entry_stopped(id) {
                // Freeze the actual entry quantity after the remainder is cancelled.
                // The original plan and sizing configuration remain frozen.
                condition.volume.min(p.open_filled)
            } else {
                condition.volume
            };
            let phase = if pos.is_some_and(|p| p.is_closed) && !p.any_unsettled {
                Some(ConditionState::Closed)
            } else if closing && pos.is_none() && !p.any_unsettled {
                Some(ConditionState::Canceled)
            } else if closing {
                Some(ConditionState::Closing)
            } else if p.open_filled >= volume {
                Some(ConditionState::Filled)
            } else if p.open_filled > 0 {
                Some(ConditionState::PartFilled)
            } else if p.any_working {
                Some(ConditionState::Working)
            } else {
                None
            };
            let phase = phase.unwrap_or(condition.state);
            if condition.volume != volume || condition.state != phase {
                condition_updates.push((id.clone(), volume, phase));
            }
        }
        durable_changed |= !condition_updates.is_empty();
        for (id, volume, phase) in condition_updates {
            let condition = s.conditions.get_mut(&id).unwrap();
            condition.volume = volume;
            condition.state = phase;
        }
        // Never rewrite strategy quantities from an ambiguous aggregate snapshot.
        // A lower authoritative quantity freezes submissions until reconciliation.
        s.error = None;
        let positions_at = h["positions_updated_at"].as_f64().unwrap_or(0.0) as i64;
        let newest_fill = snapshot["last_trade_at"].as_f64().unwrap_or(0.0) as i64;
        if positions_at > newest_fill && !h["sync_pending"].as_bool().unwrap_or(true) {
            let mut expected: HashMap<(String, String), i32> = HashMap::new();
            for p in s.positions.values().filter(|p| !p.is_closed) {
                *expected
                    .entry((
                        p.instrument_id.to_lowercase(),
                        if p.direction == "up" { "buy" } else { "sell" }.into(),
                    ))
                    .or_default() += p.volume;
            }
            for ((inst, dir), qty) in expected {
                let actual: i32 = snapshot["broker_positions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| {
                        p["instrument_id"]
                            .as_str()
                            .unwrap_or("")
                            .eq_ignore_ascii_case(&inst)
                            && p["direction"] == dir
                    })
                    .map(|p| p["position"].as_i64().unwrap_or(0) as i32)
                    .sum();
                if actual < qty {
                    s.error = Some(format!(
                        "{inst} 柜台持仓 {actual} 小于托管持仓 {qty}，暂停报单等待核对"
                    ));
                }
            }
        }
        if durable_changed || s.persistence_error.is_some() || s.comparison.archive_error.is_some()
        {
            s.unresolved_open_observed_at.retain(|id, _| {
                s.positions.get(id).is_some_and(|pos| {
                    !pos.is_closed && super::candidates::parse_time(&pos.open_ts).is_err()
                })
            });
            self.save(s)?;
        }
        events.account = s.account_snapshot.clone();
        Ok((events, durable_changed))
    }

    /// 这条条件是否仍应参与本实例的实时行情订阅与路由。
    ///
    /// 终态一律不要。唯一的例外是**已授权但停在 `Rejected`** 的旧策略遗留记录
    /// （它们仍可能被 `drive` 重报）；但声明了 `terminal_rejections` 的策略
    /// （P3/P4/B5 等）拒单就是终态，残留授权不得再把旧合约重新拉进订阅，否则
    /// 旧合约 Tick 会与同品种新主力共用一个主连别名（2026-12-18 串台误撤）。
    pub(super) fn condition_wants_quotes(registry: &StrategyRegistry, o: &ConditionOrder, authorized: bool) -> bool {
        if !o.state.is_terminal() {
            return true;
        }
        if o.state != ConditionState::Rejected || !authorized {
            return false;
        }
        !o.frozen.as_ref().is_some_and(|f| {
            registry
                .shared_strategy(&f.definition)
                .is_ok_and(|strategy| strategy.entry_constraints().terminal_rejections)
        })
    }

    pub async fn requested_contracts(&self) -> Vec<String> {
        let s = self.state.lock().await;
        let contracts = Self::primary_contracts(&self.registry, &s)
            .chain(s.shadow_contracts())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        contracts
    }

    fn primary_contracts<'a>(registry: &'a StrategyRegistry, s: &'a ExecutionState) -> impl Iterator<Item = String> + 'a {
        s.conditions
            .values()
            // A terminal condition never trades again; see `condition_wants_quotes`.
            .filter(move |o| Self::condition_wants_quotes(registry, o, s.authorized_entries.contains(&o.id)))
            .map(|o| o.instrument_id.clone())
            .chain(
                s.positions
                    .values()
                    .filter(|p| !p.is_closed)
                    .map(|p| p.instrument_id.clone()),
            )
    }

    /// 行情路由的风险关键合约：已有持仓与仍可能成交/需要撤单的活动委托。
    ///
    /// 普通待触发条件仍会订阅行情，但不能因为它短时静默就把整个全局行情源
    /// 判死；只有真实风险敞口需要跨源逐合约确认。
    pub async fn route_key_contracts(&self) -> Vec<String> {
        let s = self.state.lock().await;
        s.positions
            .values()
            .filter(|position| !position.is_closed && position.volume > 0)
            .map(|position| position.instrument_id.clone())
            .chain(
                s.orders
                    .values()
                    .filter(|order| {
                        matches!(
                            order.phase,
                            OrderPhase::Unknown | OrderPhase::Working | OrderPhase::CancelPending
                        )
                    })
                    .map(|order| order.request.instrument_id.clone()),
            )
            .filter(|contract| !contract.trim().is_empty())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub async fn contract_symbol_map(&self) -> HashMap<String, String> {
        let s = self.state.lock().await;
        Self::contract_map_locked(&self.registry, &s)
    }

    fn contract_map_locked(registry: &StrategyRegistry, s: &ExecutionState) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for o in s
            .conditions
            .values()
            .filter(|o| Self::condition_wants_quotes(registry, o, s.authorized_entries.contains(&o.id)))
        {
            if !o.instrument_id.is_empty() && !o.symbol.is_empty() {
                map.insert(o.instrument_id.to_uppercase(), o.symbol.to_uppercase());
            }
        }
        for p in s.positions.values().filter(|p| !p.is_closed) {
            if !p.instrument_id.is_empty() && !p.symbol.is_empty() {
                map.insert(p.instrument_id.to_uppercase(), p.symbol.to_uppercase());
            }
        }
        map
    }

    pub async fn last_bar(&self, symbol: &str) -> Option<String> {
        self.state.lock().await.last_bars.get(symbol).cloned()
    }

    /// Reconcile pending-signal age before permitting entries after a restart.
    /// Existing exits remain available while bar history is unavailable.
    pub async fn reconcile_entry_age(&self, symbol: &str, bars: &[String]) -> Result<()> {
        if bars.is_empty() {
            return Ok(());
        }
        let mut s = self.state.lock().await;
        // Read first. Taking a mutable iterator on the shared map would
        // clone every historical condition even on a no-op refresh.
        let mut updates = Vec::new();
        for (key, o) in s.conditions.iter().filter(|(_, o)| o.symbol == symbol) {
            if matches!(
                o.state,
                ConditionState::Pending
                    | ConditionState::WaitingConfirm
                    | ConditionState::Triggered
            ) || (o.state == ConditionState::Rejected && !s.entry_stopped(&o.id))
            {
                let waited = o.bars_waited.max(
                    bars.iter()
                        .filter(|ts| ts.as_str() > o.warning_bar_ts.as_str())
                        .count(),
                );
                let expires = o.frozen
                    .as_ref()
                    .is_none_or(|_| o.max_wait_bars != usize::MAX)
                    && waited > o.max_wait_bars;
                if waited != o.bars_waited || expires {
                    updates.push((key.clone(), waited, expires));
                }
            }
        }
        let durable_changed = !updates.is_empty();
        let mut expired = Vec::new();
        for (key, waited, expires) in updates {
            let o = s.conditions.get_mut(&key).expect("condition under the same lock");
            o.bars_waited = waited;
            if expires {
                o.state = ConditionState::Expired;
                expired.push(o.id.clone());
            }
        }
        for id in expired {
            s.abort_entry(&id, "plan_expired");
        }
        if durable_changed || s.persistence_error.is_some() || s.comparison.archive_error.is_some()
        {
            self.save(&mut s)?;
        }
        s.entry_symbols_ready.insert(symbol.into());
        Ok(())
    }

    pub async fn active_symbols(&self) -> Vec<String> {
        let s = self.state.lock().await;
        s.conditions
            .values()
            .filter(|o| Self::condition_wants_quotes(&self.registry, o, s.authorized_entries.contains(&o.id)))
            .map(|o| o.symbol.clone())
            .chain(
                s.positions
                    .values()
                    .filter(|p| !p.is_closed)
                    .map(|p| p.symbol.clone()),
            )
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub async fn registered_signals(&self) -> HashSet<i64> {
        self.state
            .lock()
            .await
            .conditions
            .values()
            .filter_map(|o| o.event_id)
            .collect()
    }

    // ── 行情路由入场栅栏（文档 §7.3） ──
    //
    // 路由控制器在 `n-headless`，`n-core` 不能反向依赖它。方向固定为单向向下推送：
    // `n-headless` 算出被阻断的合约集合，写进这里的临时集合；`n-core` 只查集合，
    // 不感知路由的存在。阻断粒度是 `contract`（行情是全局的，同一合约不存在
    // "一个有行情一个没有"），按实例隔离由各实例引擎各自持有集合天然实现。

    /// 由 `n-headless` 写入当前被阻断新增开仓的合约集合。
    pub async fn set_route_entry_blocks(
        &self,
        blocked: std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let normalized: std::collections::BTreeSet<String> = blocked
            .into_iter()
            .map(|contract| contract.trim().to_ascii_uppercase())
            .filter(|contract| !contract.is_empty())
            .collect();
        *self.route_entry_blocks.write().await = normalized;
        Ok(())
    }

    /// 供观测/自检读取当前阻断集合。
    pub async fn route_entry_blocks(&self) -> std::collections::BTreeSet<String> {
        self.route_entry_blocks.read().await.clone()
    }

    /// 单个合约是否被行情路由阻断新增开仓。
    pub async fn route_entry_blocked(&self, contract: &str) -> bool {
        let contract = contract.trim().to_ascii_uppercase();
        !contract.is_empty() && self.route_entry_blocks.read().await.contains(&contract)
    }

    fn route_blocks_contract(blocks: &std::collections::BTreeSet<String>, contract: &str) -> bool {
        blocks.contains(&contract.trim().to_ascii_uppercase())
    }

    /// A failed poll leaves the event cursor intact. Invalidate executable books
    /// immediately, and let the next stream response establish continuity.
    pub async fn market_poll_failed(&self) {
        let mut s = self.state.lock().await;
        s.quotes.clear();
        if s.market_error.is_none() {
            s.market_error = Some(MARKET_CONNECTION_ERROR.into());
        }
    }

    pub async fn market_unavailable(&self) {
        self.market_unavailable_since(None).await;
    }

    pub async fn market_unavailable_since(&self, since: Option<i64>) {
        let mut s = self.state.lock().await;
        // A provider disconnect can confirm loss after an earlier failed poll.
        s.record_quote_gap(self.now_utc().timestamp());
        s.begin_shadow_gap(since);
        s.quotes.clear();
        s.market_error = Some(MARKET_CONNECTION_ERROR.into());
        if let Err(e) = self.save(&mut s) {
            tracing::error!("行情缺口状态保存失败: {e}");
        }
    }

    pub async fn shadow_quote_gap(&self, since: Option<i64>) -> Result<()> {
        let mut s = self.state.lock().await;
        s.begin_shadow_gap(since);
        self.save(&mut s)
    }

    pub async fn record_shadow_market_checkpoint(&self, at: i64) -> Result<()> {
        let mut s = self.state.lock().await;
        if s.shadow_gap_since.is_none()
            && s.shadow_restart_at.is_none()
            && s.shadow_market_checkpoint
                .is_none_or(|previous| at > previous)
            && s.has_quote_shadows()
        {
            s.shadow_market_checkpoint = Some(at);
            self.save(&mut s)?;
        }
        Ok(())
    }

    /// A successful stream response proves transport recovery even when the
    /// exchange is closed. It does not make cached books tradable, clear event
    /// gaps, release latched exits, or clear broker/persistence/strategy errors.
    pub async fn market_recovered(&self) -> bool {
        if !self.state.needs_recovery() {
            return false;
        }
        let mut s = self.state.lock().await;
        if s.finish_shadow_gaps(self.now_utc().timestamp()) {
            if let Err(error) = self.save(&mut s) {
                tracing::error!(%error, "影子行情恢复状态保存失败");
            }
        }
        if s.market_error.as_deref() == Some(MARKET_CONNECTION_ERROR) {
            s.market_error = None;
            return true;
        }
        false
    }

    pub async fn quote_gap(&self) -> Result<()> {
        self.quote_gap_with_reason("行情事件缓存缺口").await
    }

    pub async fn quote_gap_with_reason(&self, reason: &str) -> Result<()> {
        self.quote_gap_since(reason, None).await
    }

    pub async fn quote_gap_since(&self, reason: &str, since: Option<i64>) -> Result<()> {
        let mut s = self.state.lock().await;
        s.begin_shadow_gap(since);
        self.latch_market_gap(&mut s, reason)
    }

    pub async fn quote_queue_gap(&self, dropped: &HashMap<String, i64>) -> Result<()> {
        let mut s = self.state.lock().await;
        s.interrupt_quote_shadows(
            "quote_gap",
            &super::shadow_market::QuoteGap::Dropped(dropped),
        );
        self.latch_market_gap(&mut s, "本实例行情消费队列已满")
    }

    fn latch_market_gap(&self, s: &mut ExecutionState, reason: &str) -> Result<()> {
        s.record_quote_gap(self.now_utc().timestamp());
        let ids = s
            .orders
            .values()
            .filter(|o| {
                !matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                    || o.filled < o.reported_filled
            })
            .map(|o| o.condition_id.clone())
            .chain(
                s.positions
                    .values()
                    .filter(|p| !p.is_closed && p.volume > 0)
                    .map(|p| p.id.clone()),
            )
            .collect::<HashSet<_>>();
        let mut affected = 0;
        for id in ids {
            let Some(condition) = s.conditions.get(&id) else {
                continue;
            };
            let reference = condition.stop_price;
            Self::latch_exit(s, &id, "market_gap", reference, true);
            affected += 1;
        }
        // Recover transport health on the next fresh quote. The affected tasks
        // remain latched, so recovery never resumes their unfinished entries.
        s.quotes.clear();
        s.market_error = Some(format!(
            "执行行情事件不连续（{reason}），{affected} 个未完成任务已停止补仓并锁定风险退出，等待新行情恢复"
        ));
        tracing::warn!(reason, affected, "执行行情缺口，已锁定未完成任务");
        self.save(s)
    }

    pub async fn on_quote_batch(&self, events: Vec<(String, ExecutionQuote)>) -> Result<()> {
        let received_at = self.now_utc().timestamp();
        let events = events
            .into_iter()
            .map(|(symbol, quote)| ReceivedExecutionQuote {
                symbol,
                quote,
                received_at,
            })
            .collect();
        self.on_received_quote_batch(events).await
    }

    pub async fn on_received_quote_batch(&self, events: Vec<ReceivedExecutionQuote>) -> Result<()> {
        // Observe every tick, then submit using the newest book, not a queued old tick.
        let lock_started = Instant::now();
        let guard = self.drive_lock.lock().await;
        execution_timing::record(|timings| timings.drive_lock_wait += lock_started.elapsed());
        let observe_started = Instant::now();
        let fallback_config = self.get_config().await;
        execution_timing::record(|t| t.config_wait += observe_started.elapsed());
        let identity_started = Instant::now();
        let identity = self.identity.read().await.clone();
        execution_timing::record(|t| t.identity_wait += identity_started.elapsed());
        let mut next = 0usize;
        while next < events.len() {
            let mut state = self.state.lock().await;
            let cpu = execution_timing::thread_cpu();
            let slice_started = Instant::now();
            let mut processed = 0usize;
            while next < events.len()
                && processed < 32
                && (processed == 0 || slice_started.elapsed() < std::time::Duration::from_millis(5))
            {
                let event = &events[next];
                if let Err(error) = self.observe_quotes_locked(
                    &mut state,
                    [(event.symbol.clone(), event.quote.clone())]
                        .into_iter()
                        .collect(),
                    false,
                    Some(event.received_at),
                    &fallback_config,
                    &identity,
                ) {
                    execution_timing::record(|timings| {
                        timings.observe_quotes += observe_started.elapsed()
                    });
                    if state.quote_observations_dirty || state.persistence_error.is_some() {
                        let flush_started = Instant::now();
                        let _ = self.save(&mut state);
                        execution_timing::record(|timings| {
                            timings.flush_quotes += flush_started.elapsed()
                        });
                    }
                    return Err(error);
                }
                next += 1;
                processed += 1;
            }
            // No broker action can run before this commit. Critical transitions
            // commit immediately; ordinary observations need only one batch commit.
            if next == events.len()
                && (state.quote_observations_dirty || state.persistence_error.is_some())
            {
                let flush_started = Instant::now();
                self.save(&mut state)?;
                execution_timing::record(|timings| timings.flush_quotes += flush_started.elapsed());
            }
            drop(state);
            if let Some(delta) = cpu.and_then(|start| execution_timing::thread_cpu()?.checked_sub(start)) {
                execution_timing::record(|t| *t.slice_cpu.get_or_insert_default() += delta);
            }
            if next < events.len() {
                // Let counter reports and the fixed-rate publisher observe the
                // latest committed state without allowing broker drive to run.
                let yielded = Instant::now();
                tokio::task::yield_now().await;
                let elapsed = yielded.elapsed();
                execution_timing::record(|t| {
                    t.yield_count += 1;
                    t.yield_wait += elapsed;
                    t.yield_max = t.yield_max.max(elapsed);
                });
            }
        }
        execution_timing::record(|timings| timings.observe_quotes += observe_started.elapsed());
        drop(guard);
        let drive_started = Instant::now();
        let result = self.drive().await;
        execution_timing::record(|timings| timings.drive_after_quotes += drive_started.elapsed());
        result
    }

    pub async fn on_quotes(&self, quotes: HashMap<String, ExecutionQuote>) -> Result<()> {
        self.observe_quotes(quotes, true).await
    }

    async fn observe_quotes(
        &self,
        quotes: HashMap<String, ExecutionQuote>,
        persist: bool,
    ) -> Result<()> {
        let fallback_config = self.get_config().await;
        let identity = self.identity.read().await.clone();
        let mut s = self.state.lock().await;
        self.observe_quotes_locked(&mut s, quotes, persist, None, &fallback_config, &identity)
    }

    fn observe_quotes_locked(
        &self,
        s: &mut ExecutionState,
        mut quotes: HashMap<String, ExecutionQuote>,
        persist: bool,
        received_at: Option<i64>,
        fallback_config: &ExecutionConfig,
        identity: &(String, String),
    ) -> Result<()> {
        // Strategy callbacks need the current requested alias (e.g. EG0) as
        // well as the actual contract key, including the first tick after roll.
        if self.consume_delayed_quotes(s, &mut quotes, received_at, self.now_utc().timestamp())? {
            return Ok(());
        }
        let quote_now = self.now_utc().timestamp();
        s.refresh_quote_index();
        for (code, q) in &quotes {
            Self::remember_last_good(&mut s.last_good_quotes, q, quote_now);
            s.quotes.insert(q.instrument_id.to_uppercase(), q.clone());
            let alias = code.to_uppercase();
            if s.alias_quote_admitted(code, &q.instrument_id, quote_now) {
                s.quotes.insert(alias, q.clone());
            } else {
                let stale = match s.quotes.get(&alias) {
                    Some(old) => !s.alias_quote_admitted(code, &old.instrument_id, quote_now),
                    None => false,
                };
                if stale {
                    s.quotes.remove(&alias);
                }
            }
        }
        let mut must_persist = false;
        for quote in quotes.values().filter(|q| q.valid_at(quote_now)) {
            if let Err(e) = self.dispatch_observation_locked(
                s,
                &StrategyEvent::Quote(quote.clone()),
                fallback_config,
                identity,
                false,
            ) {
                if !s.paused {
                    s.paused = true;
                    must_persist = true;
                }
                tracing::error!("策略处理失败，继续保护已有持仓: {e}");
            }
        }
        let mode = s
            .active_config
            .as_ref()
            .map_or(fallback_config.mode, |config| config.mode);
        let now = self.now_utc().timestamp();
        // A tick can also expire while a strategy callback is running.
        if self.consume_delayed_quotes(s, &mut quotes, received_at, now)? {
            if must_persist {
                self.save(s)?;
            }
            return Ok(());
        }
        let observed = quotes
            .values()
            .filter(|q| q.valid_at(now))
            .map(|q| q.instrument_id.to_uppercase())
            .collect::<HashSet<_>>();
        for instrument in &observed {
            *s.quote_sequences.entry(instrument.clone()).or_default() += 1;
        }
        let slots_changed = Self::release_symbol_slots(s, &observed);
        if quotes.values().any(|q| q.valid_at(now)) {
            s.market_error = None;
        }
        let counter_recheck = quotes.is_empty();
        let comparison_started = Instant::now();
        let comparison_changed = s
            .comparison
            .modify(|c| c.advance_for((!counter_recheck).then_some(&observed), &s.quotes, now));
        for quote in quotes.values() {
            s.quote_observations_dirty |= s.p3_runner.modify(|r| r.on_quote(quote, now));
        }
        s.quote_observations_dirty |= s.on_p3_stall_quotes(&quotes, now);
        must_persist |= s.advance_ak_shadows(&quotes, now);
        // Normal quote batches commit ordinary observations at batch end.
        // A counter update has no such batch, so save any changes here.
        s.quote_observations_dirty |= slots_changed || comparison_changed;
        execution_timing::record(|t| t.comparison += comparison_started.elapsed());
        let lookup = Instant::now();
        let candidates = s.quote_candidate_ids();
        execution_timing::record(|t| t.candidates += lookup.elapsed());
        for cond_id in candidates {
            // 策略、约束、计划是否过期、本批是否有该合约的新盘口都先借用判定，
            // 只有确实要进入撮合逻辑的候选才克隆一次 ConditionOrder。
            let (strategy, constraints, expired, new_quote, state) = {
                let Some(condition) = s.conditions.get(&cond_id) else {
                    continue;
                };
                let strategy = condition
                    .frozen
                    .as_ref()
                    .and_then(|f| self.registry.shared_strategy(&f.definition).ok());
                let constraints = strategy
                    .as_ref()
                    .map(|p| p.entry_constraints())
                    .unwrap_or_default();
                let expired = condition.frozen.as_ref().is_some_and(|f| {
                    f.plan
                        .expires_at
                        .is_some_and(|t| self.now_utc().timestamp() > t)
                });
                let new_quote =
                    ExecutionState::observed_contains(&observed, &condition.instrument_id);
                (strategy, constraints, expired, new_quote, condition.state)
            };
            if expired {
                s.quote_observations_dirty |= s.abort_entry(&cond_id, "plan_expired");
                if let Some(c) = s.conditions.get_mut(&cond_id).filter(|c| {
                    matches!(
                        c.state,
                        ConditionState::Pending
                            | ConditionState::WaitingConfirm
                            | ConditionState::Triggered
                    )
                }) {
                    c.state = ConditionState::Expired;
                    must_persist = true;
                }
            }
            if !new_quote
                && !counter_recheck
                && !s.authorized_entries.contains(&cond_id)
                && (state != ConditionState::Pending || constraints.next_quote)
            {
                continue;
            }
            let Some(cond) = s.conditions.get(&cond_id).cloned() else {
                continue;
            };
            let Some(q) = s.quote_for(&cond.instrument_id).cloned().filter(|q| {
                q.valid_at(now) && q.instrument_id.eq_ignore_ascii_case(&cond.instrument_id)
            }) else {
                continue;
            };
            let mode = cond
                .frozen
                .as_ref()
                .map(|f| f.execution.mode)
                .unwrap_or(mode);
            if constraints.terminal_rejections
                && new_quote
                && !s.positions.get(&cond.id).is_some_and(|p| !p.is_closed)
                && matches!(
                    cond.state,
                    ConditionState::Pending
                        | ConditionState::WaitingConfirm
                        | ConditionState::Triggered
                )
                && cond.stop_price > 0.0
                && (q.last - cond.stop_price) * if cond.direction == "up" { 1.0 } else { -1.0 }
                    <= 0.0
            {
                self.reject_strategy_entry(s, &cond.id, "invalidated");
                must_persist = true;
                continue;
            }
            if cond.state == ConditionState::Pending
                && (!constraints.next_quote || new_quote)
                && !s.paused
                && cond.frozen.as_ref().is_none_or(|f| {
                    f.plan
                        .expires_at
                        .is_none_or(|t| self.now_utc().timestamp() <= t)
                })
                && !s.entry_stopped(&cond.id)
                && s.source_ready(&cond, strategy.as_ref(), now, None)
                && s.entry_symbols_ready.contains(&cond.symbol)
            {
                let hit = if cond
                    .frozen
                    .as_ref()
                    .is_some_and(|f| matches!(f.plan.trigger, EntryTrigger::Immediate))
                {
                    true
                } else if cond.direction == "up" {
                    q.last >= cond.entry_price
                } else {
                    q.last <= cond.entry_price
                };
                if hit {
                    if let Some(filter) = strategy
                        .as_ref()
                        .and_then(|p| p.signal_policy().trigger_filter)
                    {
                        let ts = self.now_local().format("%Y-%m-%d %H:%M:%S").to_string();
                        let (field, reason, values) = {
                            let bars = self.energy_bars.read().ok();
                            filter(
                                bars.as_deref().map(Vec::as_slice).unwrap_or_default(),
                                &ts,
                                &cond,
                            )
                        };
                        let order = s.conditions.get_mut(&cond.id).unwrap();
                        order.trigger_ts = Some(ts);
                        let frozen = Arc::make_mut(order.frozen.as_mut().unwrap());
                        frozen.plan.evidence[field] = values.clone();
                        if let Some(reason) = reason {
                            self.reject_strategy_entry(s, &cond.id, reason)["values"] = values;
                            must_persist = true;
                            continue;
                        }
                    }
                    if constraints.one_per_symbol {
                        match self.portfolio_decision(s, &cond, self.now_utc().timestamp()) {
                            EntryDecision::Allow => {}
                            EntryDecision::Wait(reason) => {
                                s.quote_observations_dirty |=
                                    Self::set_entry_note(s, &cond.id, reason);
                                continue;
                            }
                            EntryDecision::Reject(reason) => {
                                if let Some(o) = s.conditions.get_mut(&cond.id) {
                                    if o.trigger_ts.is_none() {
                                        o.trigger_ts = Some(
                                            self.now_local()
                                                .format("%Y-%m-%d %H:%M:%S")
                                                .to_string(),
                                        );
                                    }
                                }
                                self.reject_strategy_entry(s, &cond.id, &reason);
                                must_persist = true;
                                continue;
                            }
                        }
                        let frozen = cond.frozen.as_ref().unwrap();
                        let buy = cond.direction == "up";
                        let opposite = if buy { q.ask } else { q.bid };
                        let opposite = if opposite.is_finite() && opposite > 0.0 {
                            opposite
                        } else {
                            q.last
                        };
                        let (proposed, give_up) = entry_price_limits(
                            cond.entry_price,
                            cond.risk,
                            q.tick,
                            buy,
                            opposite,
                            frozen.execution.entry_offset_ticks,
                            frozen.execution.max_chase_ticks,
                        );
                        let overshot = if buy {
                            opposite > give_up + 1e-6
                        } else {
                            opposite < give_up - 1e-6
                        };
                        if overshot
                            && strategy
                                .as_ref()
                                .is_some_and(|p| p.signal_policy().wait_on_overshoot)
                        {
                            s.quote_observations_dirty |= Self::set_entry_note(
                                s,
                                &cond.id,
                                "盘口超入场滑点限制，暂缓报单".into(),
                            );
                            continue;
                        }
                        if overshot {
                            if let Some(o) = s.conditions.get_mut(&cond.id) {
                                if o.trigger_ts.is_none() {
                                    o.trigger_ts = Some(
                                        self.now_local().format("%Y-%m-%d %H:%M:%S").to_string(),
                                    );
                                }
                            }
                            self.reject_strategy_entry_at_price(
                                s,
                                &cond,
                                "unfilled",
                                EntryPriceCheckPhase::TriggerQuote,
                                &q,
                                opposite,
                            );
                            must_persist = true;
                            continue;
                        }
                        let proposed = proposed.clamp(q.lower, q.upper);
                        match strategy.as_ref().unwrap().check_entry(
                            &frozen.plan,
                            &q,
                            proposed,
                            self.now_utc().timestamp(),
                        ) {
                            EntryDecision::Wait(reason) => {
                                s.quote_observations_dirty |=
                                    Self::set_entry_note(s, &cond.id, reason);
                                continue;
                            }
                            EntryDecision::Reject(reason) => {
                                if let Some(o) = s.conditions.get_mut(&cond.id) {
                                    if o.trigger_ts.is_none() {
                                        o.trigger_ts = Some(
                                            self.now_local()
                                                .format("%Y-%m-%d %H:%M:%S")
                                                .to_string(),
                                        );
                                    }
                                }
                                self.reject_strategy_entry_at_price(
                                    s,
                                    &cond,
                                    &reason,
                                    EntryPriceCheckPhase::TriggerQuote,
                                    &q,
                                    proposed,
                                );
                                must_persist = true;
                                continue;
                            }
                            EntryDecision::Allow => {}
                        }
                        if Self::symbol_slot_blocked(s, &cond) {
                            if let Some(o) = s.conditions.get_mut(&cond.id) {
                                if o.trigger_ts.is_none() {
                                    o.trigger_ts = Some(
                                        self.now_local().format("%Y-%m-%d %H:%M:%S").to_string(),
                                    );
                                }
                            }
                            self.reject_strategy_entry(s, &cond.id, "blocked_symbol_slot");
                            s.quote_observations_dirty = true;
                            continue;
                        }
                        s.symbol_slots.insert(cond.symbol.clone(), cond.id.clone());
                    }
                    if constraints.next_quote {
                        let seq = s.quote_sequence(&cond.instrument_id);
                        s.entry_trigger_sequences.insert(cond.id.clone(), seq);
                    }
                    let o = s.conditions.get_mut(&cond.id).unwrap();
                    if o.trigger_ts.is_none() {
                        o.trigger_ts =
                            Some(self.now_local().format("%Y-%m-%d %H:%M:%S").to_string());
                    }
                    o.state = if mode == ExecutionMode::SemiAuto {
                        ConditionState::WaitingConfirm
                    } else {
                        ConditionState::Triggered
                    };
                    o.note = if mode == ExecutionMode::MonitorOnly {
                        "触价，仅监控，不提交委托"
                    } else {
                        "触价，等待提交委托"
                    }
                    .into();
                    if mode == ExecutionMode::FullAuto {
                        s.authorized_entries.insert(cond.id.clone());
                    }
                    must_persist = true;
                }
            }
            // A stop also terminates an unfilled or partly filled entry.
            let entry_started = s.is_entry_started(&cond.id);
            let stop_hit = cond.stop_price > 0.0
                && if cond.direction == "up" {
                    q.last <= cond.stop_price
                } else {
                    q.last >= cond.stop_price
                };
            let exposed = s.is_entry_exposed(&cond.id);
            if !exposed
                && s.authorized_entries.contains(&cond.id)
                && !s.entry_stopped(&cond.id)
                && stop_hit
            {
                s.abort_entry(&cond.id, "stop_before_entry");
                let o = s.conditions.get_mut(&cond.id).unwrap();
                o.state = ConditionState::Canceled;
                o.note = "报单前行情已越过止损，终止本次入场".into();
                must_persist = true;
            }
            let open_pos = s.positions.get(&cond.id).cloned().filter(|p| !p.is_closed);
            let definition = cond.frozen.as_ref().map(|f| &f.definition);
            let managed_ak_stop = s.target_ak.tightened_live(&cond.id)
                || definition.is_some_and(|d| {
                    self.registry
                        .exit(&d.exit_policy)
                        .is_ok_and(|p| p.manages_initial_stop())
                }) && open_pos.as_ref().is_some_and(|p| {
                    p.current_stop_price.is_finite() && p.current_stop_price > 0.0
                });
            if entry_started
                && exposed
                && stop_hit
                && !managed_ak_stop
                && !strategy
                    .as_ref()
                    .is_some_and(|p| p.signal_policy().managed_stop)
            {
                must_persist |= Self::latch_exit(s, &cond.id, "stop", cond.stop_price, true);
            }
            let Some(mut pos) = open_pos else {
                continue;
            };
            let sign = if pos.direction == "up" { 1.0 } else { -1.0 };
            let r = (q.last - pos.fill_price) * sign / pos.risk.max(1e-9);
            s.quote_observations_dirty |= r > pos.max_mfe_r || r < pos.max_mae_r;
            pos.max_mfe_r = pos.max_mfe_r.max(r);
            pos.max_mae_r = pos.max_mae_r.min(r);
            let parameters = definition
                .map(|d| &d.parameters)
                .unwrap_or(&serde_json::Value::Null);
            if let Some(reason) = self.crossed_protection(s, &pos, &q, definition) {
                must_persist |= Self::latch_exit(s, &cond.id, reason, pos.current_stop_price, true);
            }
            // Keep evaluating protection while a profit-taking order is working.
            {
                let policy_id = cond
                    .frozen
                    .as_ref()
                    .map(|f| f.definition.exit_policy.as_str())
                    .unwrap_or("n_exit_v1");
                let policy = self
                    .registry
                    .exit(policy_id)
                    .or_else(|_| self.registry.exit("protect_only_v1"))?;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    policy.on_quote(&pos, &q, parameters)
                }));
                let mut update = match result {
                    Ok(u) => u,
                    Err(_) => {
                        s.paused = true;
                        s.strategy_error = Some("退出模块异常，使用已保存的保护价".into());
                        must_persist = true;
                        self.registry
                            .exit("protect_only_v1")?
                            .on_quote(&pos, &q, parameters)
                    }
                };
                if !update.stop.is_finite()
                    || update.stop < 0.0
                    || update
                        .close
                        .as_ref()
                        .is_some_and(|(_, v)| v.is_some_and(|v| v <= 0 || v > pos.volume))
                {
                    s.paused = true;
                    s.strategy_error = Some("退出模块返回无效保护价或平仓数量".into());
                    must_persist = true;
                    update = self
                        .registry
                        .exit("protect_only_v1")?
                        .on_quote(&pos, &q, parameters);
                }
                if pos.current_stop_price > 0.0 {
                    update.stop = if sign > 0.0 {
                        update.stop.max(pos.current_stop_price)
                    } else if update.stop <= 0.0 {
                        pos.current_stop_price
                    } else {
                        update.stop.min(pos.current_stop_price)
                    };
                }
                must_persist |= pos.current_stop_price != update.stop;
                pos.current_stop_price = update.stop;
                if policy.profit_locked(&pos, q.tick, parameters)
                    || super::policy::protection_reason(
                        pos.lot1_closed,
                        pos.fill_price,
                        update.stop,
                        sign,
                        q.tick,
                    ) == "trailing"
                {
                    s.quote_observations_dirty |= pos.trailing_grade < 2;
                    pos.trailing_grade = pos.trailing_grade.max(2);
                }
                if let Some(def) = definition {
                    let target = update.close.as_ref().is_some_and(|(r, _)| r == "target_s1");
                    let (hold, started) = s.observe_target_ak(&pos, def, &q, new_quote, target);
                    must_persist |= started;
                    if hold {
                        update.close = None;
                    }
                }
                if let Some((reason, volume)) = update.close {
                    let first_exit = !s.closes.contains_key(&cond.id);
                    must_persist |= Self::latch_exit_quantity(
                        s,
                        &cond.id,
                        &reason,
                        if matches!(reason.as_str(), "trailing" | "s1_lock" | "breakeven") {
                            update.stop
                        } else {
                            q.last
                        },
                        volume,
                    );
                    if first_exit {
                        s.p3_runner
                            .on_v4_exit_trigger(&cond.id, &reason, q.timestamp, Some(&q));
                    }
                }
            }
            s.replace_observed_position(cond.id, pos);
        }
        if must_persist || (persist || counter_recheck) && s.quote_observations_dirty {
            self.save(s)?;
        }
        Ok(())
    }

    fn consume_delayed_quotes(
        &self,
        state: &mut ExecutionState,
        quotes: &mut HashMap<String, ExecutionQuote>,
        received_at: Option<i64>,
        now: i64,
    ) -> Result<bool> {
        let Some(received_at) = received_at else {
            return Ok(false);
        };
        let mut latched = false;
        quotes.retain(|_, quote| {
            let expired = now
                .checked_sub(quote.timestamp)
                .is_some_and(|age| age > EXECUTION_QUOTE_MAX_AGE_SECONDS);
            if expired && quote.valid_at(quote.timestamp) {
                // Neither live execution nor the time-dependent shadow policies
                // can consume this book at the current decision time.
                state.comparison.mark_quote_gap_for(Some(quote));
                state.interrupt_target_ak(
                    "quote_gap",
                    &super::shadow_market::QuoteGap::Dropped(&HashMap::from([(
                        quote.instrument_id.to_ascii_uppercase(),
                        quote.timestamp,
                    )])),
                );
                state
                    .p3_runner
                    .invalidate_active_for("quote_gap", Some(quote));
                state
                    .p3_stall
                    .interrupt_for(&state.positions, "quote_gap", Some(quote));
                state.quote_observations_dirty = true;
                if now >= received_at && quote.valid_at(received_at) {
                    latched |= self.latch_delayed_protection(state, quote);
                }
                false
            } else {
                true
            }
        });
        if latched {
            self.save(state)?;
        }
        Ok(quotes.is_empty())
    }

    fn crossed_protection(
        &self,
        state: &ExecutionState,
        pos: &ManagedPosition,
        quote: &ExecutionQuote,
        definition: Option<&StrategyDefinition>,
    ) -> Option<&'static str> {
        use super::candidates::p4;

        let sign = if pos.direction == "up" { 1.0 } else { -1.0 };
        if pos.current_stop_price <= 0.0 || (quote.last - pos.current_stop_price) * sign > 0.0 {
            return None;
        }
        if state.target_ak.tightened_live(&pos.id) {
            return Some(p4::AK_STOP);
        }
        if let Some(d) = definition {
            if let Ok(policy) = self.registry.exit(&d.exit_policy) {
                if let Some(reason) = policy.crossed_reason(
                    pos,
                    quote,
                    &d.parameters,
                    state
                        .strategy_states
                        .get(&d.revision)
                        .unwrap_or(&serde_json::Value::Null),
                ) {
                    return Some(reason);
                }
            }
        }
        // Pre-versioned P4 positions may lack a frozen exit module.
        if definition.is_none() && pos.origin.strategy_id == p4::ID {
            Some(p4::protection_reason_at(
                pos,
                pos.current_stop_price,
                quote.tick,
                &serde_json::Value::Null,
                pos.max_mfe_r,
            ))
        } else {
            Some(super::policy::protection_reason(
                pos.lot1_closed,
                pos.fill_price,
                pos.current_stop_price,
                sign,
                quote.tick,
            ))
        }
    }

    fn latch_delayed_protection(&self, state: &mut ExecutionState, quote: &ExecutionQuote) -> bool {
        // A newer processed book may already have moved the protection price.
        if state
            .quotes
            .get(&quote.instrument_id.to_uppercase())
            .is_some_and(|book| book.timestamp > quote.timestamp)
        {
            return false;
        }
        let crossed: Vec<_> = state
            .positions
            .iter()
            .filter(|(_, pos)| {
                !pos.is_closed
                    && pos.volume > 0
                    && pos.instrument_id.eq_ignore_ascii_case(&quote.instrument_id)
            })
            .filter_map(|(id, pos)| {
                let exposed_at_tick = match super::candidates::parse_time(&pos.open_ts) {
                    Ok(opened) => opened <= quote.timestamp,
                    Err(_) => state
                        .unresolved_open_observed_at
                        .get(id)
                        .is_some_and(|first_observation| *first_observation < quote.timestamp),
                };
                if !exposed_at_tick {
                    return None;
                }
                let definition = state
                    .conditions
                    .get(&pos.condition_order_id)
                    .and_then(|c| c.frozen.as_ref())
                    .map(|f| &f.definition);
                let reason = self.crossed_protection(state, pos, quote, definition)?;
                Some((id.clone(), reason, pos.current_stop_price))
            })
            .collect();
        let mut changed = false;
        for (id, reason, stop) in crossed {
            if Self::latch_exit(state, &id, reason, stop, true) {
                changed = true;
                tracing::warn!(position_id = %id, instrument = %quote.instrument_id,
                    event_ts = quote.timestamp, reason, "积压行情已锁定保护退出，等待有效盘口");
            }
        }
        changed
    }

    fn latch_exit(
        s: &mut ExecutionState,
        id: &str,
        reason: &str,
        reference: f64,
        all: bool,
    ) -> bool {
        Self::latch_exit_quantity(s, id, reason, reference, if all { None } else { Some(1) })
    }

    /// Serialize broker actions. New entries are rate limited; risk exits and
    /// cancellations do not wait behind the entry throttle.
    pub async fn drive(&self) -> Result<()> {
        let lock_started = Instant::now();
        let _drive = self.drive_lock.lock().await;
        execution_timing::record(|timings| timings.drive_lock_wait += lock_started.elapsed());
        let cfg = self.get_config().await;
        let now = self.now_utc().timestamp();
        // 撮合冻结只看本地墙钟；用注入时钟，回放与单测才能把时间钉在 20:59。
        let auction_frozen = Self::auction_frozen(&self.now_local());
        // 检查点 ③ 的快照：发单/重试前最后一道闸，O(1) 集合查找。
        let route_blocks = self.route_entry_blocks.read().await.clone();
        let mut s = self.state.lock().await;
        let cfg = s.active_config.as_ref().unwrap_or(&cfg).clone();
        let state = &mut *s;
        // 保护价开关读取**当前**配置而不是建仓时的冻结快照：
        // 这是操作员的安全开关，必须切换后立即生效，不能等下一笔新仓。
        let stale_exit_mode = cfg.exit_on_stale_quote;
        // 同属操作员开关：盘口最多能旧到什么程度，也读当前配置（可热更新）。
        let stale_exit_max_age = cfg.exit_quote_max_age_seconds.max(1) as i64;
        if state.comparison.modify(|c| c.advance(&state.quotes, now)) {
            self.save(&mut s)?;
        }
        let expired = s
            .conditions
            .values()
            .filter(|c| {
                c.frozen
                    .as_ref()
                    .is_some_and(|f| f.plan.expires_at.is_some_and(|t| now > t))
                    && (!s.entry_stopped(&c.id)
                        || matches!(s.entry_stops.get(&c.id), Some(EntryStop::Timeout(_))))
            })
            .map(|c| c.id.clone())
            .collect::<Vec<_>>();
        if !expired.is_empty() {
            for id in expired {
                s.abort_entry(&id, "plan_expired");
                if let Some(c) = s.conditions.get_mut(&id).filter(|c| {
                    matches!(
                        c.state,
                        ConditionState::Pending
                            | ConditionState::WaitingConfirm
                            | ConditionState::Triggered
                    )
                }) {
                    c.state = ConditionState::Expired;
                }
            }
            self.save(&mut s)?;
        }
        self.check_overnight_checkpoints(&mut s);
        self.update_overnight_next_open(&mut s);
        if s.persistence_error.is_some() {
            return Ok(());
        }
        // A timeout is not a broker rejection. Never release unknown exposure.
        s.refresh_order_indices();
        let mut safety_changed = false;
        let unknown_cancels: Vec<_> = s
            .unsettled_orders
            .iter()
            .filter(|r| {
                s.orders.get(r.as_str()).is_some_and(|o| {
                    o.phase == OrderPhase::CancelPending
                        && o.cancel_attempts >= 3
                        && now - o.action_at >= 15
                })
            })
            .cloned()
            .collect();
        for r in unknown_cancels {
            let o = s.orders.get_mut(&r).unwrap();
            tracing::warn!("报单 {r} 撤单未确认，保留未知敞口并禁止替换");
            o.phase = OrderPhase::Unknown;
            o.note = "撤单未确认，保留未知敞口与品种槽位，禁止替换报单".into();
            safety_changed = true;
        }
        // A working entry may outlive the scanner lease across a disconnect.
        // Request cancellation via the normal lifecycle and retain unknown exposure.
        if !s.unsettled_orders.is_empty() {
            let revoked = s
                .unsettled_orders
                .iter()
                .filter_map(|r| s.orders.get(r))
                .filter(|o| {
                    o.reason.is_none() && !o.settled() && o.reported_filled < o.request.volume
                })
                .filter_map(|o| s.conditions.get(&o.condition_id))
                .filter(|c| {
                    let strategy = c
                        .frozen
                        .as_ref()
                        .and_then(|f| self.registry.shared_strategy(&f.definition).ok());
                    strategy
                        .as_ref()
                        .is_some_and(|p| p.signal_policy().lease.is_some())
                        && !s.source_ready(c, strategy.as_ref(), now, None)
                        && !s.entry_stopped(&c.id)
                })
                .map(|c| c.id.clone())
                .collect::<Vec<_>>();
            for id in revoked {
                safety_changed |= s.abort_entry(&id, "signal_source_expired");
            }
        }
        let timed_out = s
            .unsettled_orders
            .iter()
            .filter_map(|reference| s.orders.get(reference).map(|order| (reference, order)))
            .filter_map(|(reference, o)| {
                if o.reason.is_some()
                    || o.settled()
                    || o.reported_filled >= o.request.volume
                    || s.entry_stopped(&o.condition_id)
                {
                    return None;
                }
                let frozen_cfg = s
                    .conditions
                    .get(&o.condition_id)
                    .and_then(|c| c.frozen.as_ref())
                    .map(|f| &f.execution)
                    .unwrap_or(&cfg);
                let deadline = o
                    .submitted_at
                    .saturating_add(frozen_cfg.entry_wait_seconds.max(1) as i64);
                (now >= deadline).then(|| {
                    (
                        o.condition_id.clone(),
                        EntryTimeout {
                            order_ref: reference.clone(),
                            deadline,
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        for (id, timeout) in timed_out {
            if s.timeout_entry(&id, timeout) {
                let has_position = s.positions.get(&id).is_some_and(|p| p.volume > 0);
                if let Some(c) = s.conditions.get_mut(&id) {
                    c.note = "entry_timeout: 停止开仓并撤销未成交剩余量".into();
                    if !has_position {
                        c.state = ConditionState::Canceled;
                    }
                }
                safety_changed = true;
            }
        }
        if safety_changed {
            self.save(&mut s)?;
        }
        if !s.broker_connected {
            return Ok(());
        }
        // Cancellation may proceed without a fresh book. Protective exits may
        // first use the unreserved position quantity while cancellation is pending.
        let cancel = s
            .unsettled_orders
            .iter()
            .filter_map(|reference| s.orders.get(reference).map(|order| (reference, order)))
            .filter(|(_, o)| {
                let frozen_cfg = s
                    .conditions
                    .get(&o.condition_id)
                    .and_then(|c| c.frozen.as_ref())
                    .map(|f| &f.execution)
                    .unwrap_or(&cfg);
                let wait = frozen_cfg.order_wait_seconds.max(1) as i64;
                let abort = o.reason.is_none() && s.entry_stopped(&o.condition_id);
                let superseded = o.reason.is_some()
                    && s.closes.get(&o.condition_id).is_some_and(|task| {
                        task.all && o.reason.as_deref() != Some(task.reason.as_str())
                    });
                let reprice = o.reason.is_some() && {
                    // 断线后 `s.quotes` 会被清空，只查它就永远撤不掉旧挂单，
                    // 旧单一直占着仓位额度，保护通道反而发不出来。
                    let instrument = o.request.instrument_id.to_uppercase();
                    s.quotes
                        .get(&instrument)
                        .or_else(|| s.last_good_quotes.get(&instrument))
                }
                .and_then(|q| {
                    let buy = o.request.direction == "buy";
                    if q.valid_at(now) {
                        return q.order_price_at(
                            buy,
                            o.request.price,
                            frozen_cfg.exit_offset_ticks,
                            0,
                            now,
                        );
                    }
                    // 盘口过期：只有"允许保护价强平 + 止损类退出 + 仍在 60s 窗口内"
                    // 才撤单重报，而且直接对齐保护价。否则只会挂出一张过期价位上
                    // 的死单，把仓位槽占住，反而挡掉真正的保护通道。
                    let armed = stale_exit_mode == StaleQuoteExit::ProtectiveLimit
                        && now.saturating_sub(q.timestamp) <= stale_exit_max_age
                        && o.reason
                            .as_deref()
                            .is_some_and(|reason| PROTECTIVE_EXIT_REASONS.contains(&reason));
                    armed.then(|| q.protective_price(buy)).flatten()
                })
                .is_some_and(|price| {
                    if o.request.direction == "buy" {
                        price > o.request.price
                    } else {
                        price < o.request.price
                    }
                });
                ((matches!(o.phase, OrderPhase::Working | OrderPhase::Unknown)
                    && o.cancel_attempts < 3)
                    && (abort
                        || superseded
                        || (o.phase == OrderPhase::Working
                            && now - o.action_at >= wait
                            // 撮合期撤单同样必被拒，别把 3 次撤单额度烧在那里。
                            && !auction_frozen
                            && reprice)))
                    || (o.phase == OrderPhase::CancelPending
                        && o.cancel_attempts < 3
                        && now - o.action_at >= wait * (o.cancel_attempts as i64 + 1))
            })
            .min_by_key(|(_, o)| (o.reason.is_none(), o.action_at))
            .map(|(r, _)| r.clone());
        if !s.broker_ready || s.error.is_some() {
            drop(s);
            return if let Some(reference) = cancel {
                self.request_cancel(reference, now).await
            } else {
                Ok(())
            };
        }
        // 行情中断只拦新增开仓：风险退出必须继续评估，否则一连断线连"退出受阻"
        // 都写不出来（2026-12-08 21:02:21 那次就是这样整段静默的）。
        let market_blocked = s.market_error.is_some();
        let mut entry_state_changed = Self::refresh_entry_funding_waits(&mut s);
        let rejections = s.rejected_submission_state();
        let drive_candidate_ids = s.drive_candidates(&rejections.entries);
        let mut candidate = None;
        // 每个 condition 的成交/保留汇总只算一次。候选数可以上千、委托可以上万，
        // 在循环里逐候选扫描全部委托会让单轮退化成 O(候选 × 委托)。
        let progress = s.orders.condition_progress();
        for cond_id in drive_candidate_ids {
            let Some(cond) = s.conditions.get(&cond_id).cloned() else {
                continue;
            };
            let cfg = cond.frozen.as_ref().map(|f| &f.execution).unwrap_or(&cfg);
            let strategy = cond
                .frozen
                .as_ref()
                .and_then(|f| self.registry.shared_strategy(&f.definition).ok());
            let constraints = strategy
                .as_ref()
                .map(|p| p.entry_constraints())
                .unwrap_or_default();
            if constraints.terminal_rejections
                && !s.closes.contains_key(&cond.id)
                && rejections.entries.contains(&cond.id)
            {
                let recorded = cond.state == ConditionState::Rejected
                    && s.entry_stopped(&cond.id)
                    && s.entry_decisions
                        .get(&cond.id)
                        .is_some_and(|decision| decision["reason"] == "broker_rejected");
                if !recorded {
                    self.reject_strategy_entry(&mut s, &cond.id, "broker_rejected");
                    entry_state_changed = true;
                }
                entry_state_changed |= s.authorized_entries.remove(&cond.id);
                continue;
            }
            // 同一条件短时间内反复被拒时统一退避 30 秒：只退避、不暂停，
            // 到期自动恢复，实盘止损绝不会因为"废单太多"被永久锁死。
            // 放在终态拒单之后，`terminal_rejections` 的策略仍可立即终止入场。
            if let Some(until) = rejections.flood.get(&cond.id).copied() {
                if now < until {
                    entry_state_changed |= Self::mark_hold(
                        &mut s,
                        &cond.id,
                        &cond.instrument_id,
                        "报单连续被拒，退避中",
                        None,
                        now,
                    );
                    continue;
                }
            }
            if !s.closes.contains_key(&cond.id) && s.is_order_blocked(&cond.id) {
                continue;
            }
            // 盘口分级：Fresh 走原逻辑；Recent 且开关开启时允许保护价平仓；
            // 其余档位必须留痕，绝不静默跳过（2026-12-08 夜盘就是这样丢的止损）。
            let mut protective = false;
            let q = match s
                .quote_for(&cond.instrument_id)
                .cloned()
                .filter(|q| q.valid_at(now))
            {
                Some(q) => q,
                None => {
                    let instrument = cond.instrument_id.to_uppercase();
                    // 只有"确实存在未完成的退出任务"才值得留痕与走保护通道。
                    // 正常持仓（止损还没触发）盘口偶尔 16 秒不动是常态，按持仓判定
                    // 会把这句"报单被拒：盘口失效"写到每个安静合约上，既误导又白写库。
                    let Some(task) = s.closes.get(&cond.id).cloned() else {
                        continue;
                    };
                    let unreserved_qty = (task.target - task.filled)
                        .min(s.positions.get(&cond.id).map(|p| p.volume).unwrap_or(0))
                        .saturating_sub(ExecutionState::close_reservation(
                            progress.as_ref(),
                            &cond.id,
                        ));
                    if unreserved_qty <= 0 {
                        // 平仓单已经在挂：仓位额度被占满，既没被阻塞也没有可发的量。
                        continue;
                    }
                    let Some(quote) = s.last_good_quotes.get(&instrument).cloned() else {
                        // Unknown 档：进程重启后从未收到该合约行情。立刻留痕，不等 15 秒。
                        entry_state_changed |= Self::mark_hold(
                            &mut s,
                            &cond.id,
                            &cond.instrument_id,
                            "盘口缺失，等待首笔行情",
                            None,
                            now,
                        );
                        continue;
                    };
                    let stale_seconds = Some(now.saturating_sub(quote.timestamp).max(0));
                    let protective_ready = stale_exit_mode == StaleQuoteExit::ProtectiveLimit
                        && PROTECTIVE_EXIT_REASONS.contains(&task.reason.as_str())
                        && stale_seconds.is_some_and(|age| age <= stale_exit_max_age)
                        && quote.book_sane();
                    if protective_ready {
                        // 撮合冻结优先于保护通道：20:59 每一轮都发必被拒的停板单
                        // 只会污染退避状态，还白白推迟到 21:00 之后。
                        if auction_frozen {
                            entry_state_changed |= Self::mark_hold(
                                &mut s,
                                &cond.id,
                                &cond.instrument_id,
                                "集合竞价撮合窗口，暂停报单",
                                None,
                                now,
                            );
                            continue;
                        }
                        protective = true;
                    } else {
                        entry_state_changed |= Self::mark_hold(
                            &mut s,
                            &cond.id,
                            &cond.instrument_id,
                            "盘口失效，等待行情恢复",
                            stale_seconds,
                            now,
                        );
                        continue;
                    }
                    quote
                }
            };
            let filled = progress
                .get(&cond.id)
                .map_or(0, |progress| progress.open_filled);
            let exit = s.closes.get(&cond.id).cloned();
            let mut spec_snapshot = None;
            let (mut qty, reason, reference, attempts) = if let Some(task) = &exit {
                (
                    (task.target - task.filled)
                        .min(s.positions.get(&cond.id).map(|p| p.volume).unwrap_or(0))
                        .saturating_sub(ExecutionState::close_reservation(
                            progress.as_ref(),
                            &cond.id,
                        )),
                    Some(task.reason.clone()),
                    task.reference,
                    task.attempts,
                )
            } else {
                if now - s.last_action_at < 2
                    || s.paused
                    || market_blocked
                    || cond.frozen.as_ref().is_some_and(|f| {
                        self.registry.validate(&f.definition).is_err()
                            || f.plan.expires_at.is_some_and(|t| now > t)
                    })
                    || cfg.mode == ExecutionMode::MonitorOnly
                    || !s.source_ready(&cond, strategy.as_ref(), now, Some(&q))
                    || !s.entry_symbols_ready.contains(&cond.symbol)
                    || !s.authorized_entries.contains(&cond.id)
                    || s.entry_stopped(&cond.id)
                    || Self::route_blocks_contract(&route_blocks, &cond.instrument_id)
                // 暂时停用日内亏损熔断限制（后续如需重新启用，解开下方注释即可）：
                // || (cfg.daily_loss_limit_r > 0.0 && s.loss_r >= cfg.daily_loss_limit_r)
                {
                    continue;
                }
                if constraints.next_quote {
                    let sequence = s.quote_sequence(&cond.instrument_id);
                    if s.entry_trigger_sequences
                        .get(&cond.id)
                        .is_none_or(|trigger| sequence <= *trigger)
                    {
                        continue;
                    }
                }
                if constraints.one_per_symbol && Self::symbol_slot_blocked(&s, &cond) {
                    self.reject_strategy_entry(&mut s, &cond.id, "blocked_symbol_slot");
                    entry_state_changed = true;
                    continue;
                }
                if let super::broker::BrokerClient::Ctp(c) = &self.client {
                    spec_snapshot = c.verified_spec(&cond.instrument_id, &q.exchange_id, q.tick);
                    if spec_snapshot.is_none() {
                        entry_state_changed |= Self::set_entry_note(
                            &mut s, &cond.id, "合约参数未通过当日核验，暂缓新开仓".into(),
                        );
                        continue;
                    }
                }
                if let Some(note) = Self::entry_funding_note(&s, &cond.id, now) {
                    entry_state_changed |= Self::set_entry_note(&mut s, &cond.id, note);
                    continue;
                }
                (cond.volume - filled, None, cond.entry_price, 0)
            };
            if qty <= 0 {
                continue;
            }
            let buy = if reason.is_none() {
                cond.direction == "up"
            } else {
                cond.direction != "up"
            };
            let submitted_price = if protective {
                // 一笔到位：限价单按当前最优对手价撮合，只有封板才真吃停板价。
                // 不做"2 秒未成交再改价"，那与现有撤单重报循环互相打架。
                q.protective_price(buy)
            } else if reason.is_some() {
                let ticks = cfg.exit_offset_ticks.saturating_add(attempts).min(20);
                q.order_price_at(buy, reference, ticks, cfg.max_exit_slippage_ticks, now)
            } else {
                // 统一入场限价：盘口对手价 + 入场穿价，再受最大追价与 0.2R 双重上限约束。
                let market_price = if buy { q.ask } else { q.bid };
                let market_price = if market_price.is_finite() && market_price > 0.0 {
                    market_price
                } else {
                    q.last
                };
                let (limit, give_up) = entry_price_limits(
                    cond.entry_price,
                    cond.risk,
                    q.tick,
                    buy,
                    market_price,
                    cfg.entry_offset_ticks,
                    cfg.max_chase_ticks,
                );
                let overshot = if buy {
                    market_price > give_up + 1e-6
                } else {
                    market_price < give_up - 1e-6
                };
                if overshot {
                    if constraints.terminal_rejections {
                        self.reject_strategy_entry_at_price(
                            &mut s,
                            &cond,
                            "unfilled",
                            EntryPriceCheckPhase::PreSubmitQuote,
                            &q,
                            market_price,
                        );
                        entry_state_changed = true;
                        continue;
                    }
                    let limit_desc = if buy { "上限" } else { "下限" };
                    entry_state_changed |= Self::set_entry_note(
                        &mut s,
                        &cond.id,
                        format!(
                            "盘口{market_price:.1}超入场滑点限制({limit_desc}{give_up:.1})，暂缓报单"
                        ),
                    );
                    continue;
                }
                Some(limit.clamp(q.lower, q.upper))
            };
            let Some(price) = submitted_price else {
                continue;
            };
            // 退避命中：本轮不发单，但必须留下可见痕迹——否则"平仓卡住"在日志里
            // 是一片空白（2026-12-04 的 SM701 就是这样，只能靠翻库才查得到）。
            // 备注只写稳定文案（带秒数会让每轮都判定变化、反复 save），
            // 告警按 REJECTION_WAIT_ALERT_SECONDS 节流。
            // 保护通道显式绕过退避：普通退避是为"别刷废单"，而这里是唯一能
            // 把实盘持仓平掉的路径。撮合冻结已在上面单独拦住，不靠这一层。
            let held = (!protective)
                .then(|| {
                    rejections
                        .waits
                        .get(&cond.id)
                        .and_then(|sides| {
                            if reason.is_some() {
                                sides.exit.as_ref()
                            } else {
                                sides.entry.as_ref()
                            }
                        })
                        .filter(|wait| {
                            wait.waiting(&q, price, now, s.broker_orders_synced_at, &s.trading_day)
                        })
                        .map(|wait| (wait.submitted_at(), wait.hold_note()))
                })
                .flatten();
            if let Some((rejected_at, hold_note)) = held {
                if let Some(stored) = s.conditions.get_mut(&cond.id) {
                    if stored.note != hold_note {
                        stored.note = hold_note.to_string();
                        entry_state_changed = true;
                    }
                }
                let waited_seconds = now.saturating_sub(rejected_at);
                let due = s
                    .rejection_wait_alerts
                    .get(&cond.id)
                    .is_none_or(|at| now.saturating_sub(*at) >= REJECTION_WAIT_ALERT_SECONDS);
                if due {
                    s.rejection_wait_alerts.insert(cond.id.clone(), now);
                    tracing::warn!(
                        condition_id = %cond.id,
                        instrument_id = %cond.instrument_id,
                        symbol = %cond.symbol,
                        is_exit = reason.is_some(),
                        waited_seconds,
                        "{}", hold_note
                    );
                }
                continue;
            }
            if reason.is_none() {
                match self.portfolio_decision(&s, &cond, now) {
                    EntryDecision::Allow => {}
                    EntryDecision::Wait(reason) => {
                        entry_state_changed |= Self::set_entry_note(&mut s, &cond.id, reason);
                        continue;
                    }
                    EntryDecision::Reject(reason) => {
                        self.reject_strategy_entry(&mut s, &cond.id, &reason);
                        entry_state_changed = true;
                        continue;
                    }
                }
                if let (Some(strategy), Some(frozen)) = (&strategy, &cond.frozen) {
                    let decision = strategy.check_submission(frozen, &q, price, now);
                    match decision {
                        EntryDecision::Allow => {
                            if constraints.terminal_rejections {
                                s.entry_decisions.insert(cond.id.clone(),serde_json::json!({"stage":"proposed_fill","reason":"allowed",
                                    "at":now,"proposed":price,"quote":q,"signal_id":cond.origin.signal_id,"version":cond.origin.strategy_version}));
                                entry_state_changed = true;
                            }
                        }
                        EntryDecision::Wait(reason) => {
                            entry_state_changed |= Self::set_entry_note(&mut s, &cond.id, reason);
                            continue;
                        }
                        EntryDecision::Reject(reason) => {
                            self.reject_strategy_entry_at_price(
                                &mut s,
                                &cond,
                                &reason,
                                EntryPriceCheckPhase::ProposedLimit,
                                &q,
                                price,
                            );
                            entry_state_changed = true;
                            continue;
                        }
                    }
                }
            }
            if reason.is_none() {
                match self.sizing_limit(&s, &cond, price, Some(&q), SizingPhase::ProposedOrder) {
                    Ok(total) if total == 0 && filled == 0 => {
                        self.reject_strategy_entry(&mut s, &cond.id, "zero_volume_at_price");
                        entry_state_changed = true;
                        continue;
                    }
                    Ok(total) if total <= filled => {
                        s.abort_entry(&cond.id, "sizing_complete");
                        if total < filled {
                            Self::latch_exit(&mut s, &cond.id, "risk_budget", price, true);
                        }
                        entry_state_changed = true;
                        continue;
                    }
                    Ok(total) => {
                        if total < cond.volume {
                            s.conditions.get_mut(&cond.id).unwrap().volume = total;
                            s.entry_decisions.insert(
                                cond.id.clone(),
                                serde_json::json!({
                                    "stage":"sizing_fill", "reason":"volume_reduced", "at":now,
                                    "approved":cond.volume, "volume":total, "proposed":price
                                }),
                            );
                            entry_state_changed = true;
                        }
                        qty = qty.min(total - filled);
                    }
                    Err(error) => {
                        s.paused = true;
                        s.strategy_error = Some(error.to_string());
                        entry_state_changed = true;
                        continue;
                    }
                }
            }
            // A partially filled entry has already started executing its frozen plan.
            if reason.is_none()
                && filled == 0
                && !s.positions.get(&cond.id).is_some_and(|p| !p.is_closed)
            {
                if let Some(ratio) = cond.blocked_s1_wick_ratio(&self.registry, price, qty) {
                    let decision =
                        self.reject_strategy_entry(&mut s, &cond.id, "s1_wick_at_least_half");
                    decision["s1_wick_ratio"] = serde_json::json!(ratio);
                    decision["proposed"] = serde_json::json!(price);
                    entry_state_changed = true;
                    continue;
                }
            }
            // 撮合冻结优先于一切：普通单和保护通道都不许抢跑，
            // 否则 20:59 的每一轮都会变成一笔必被拒的废单。
            if auction_frozen {
                if reason.is_some() {
                    entry_state_changed |= Self::mark_hold(
                        &mut s,
                        &cond.id,
                        &cond.instrument_id,
                        "集合竞价撮合窗口，暂停报单",
                        None,
                        now,
                    );
                }
                continue;
            }
            // 柜台流控按当前执行账户退避。首次风险平仓和撤单仍可先行，
            // 已拒的平仓重试与新开仓共享配额，避免换一个条件继续刷单。
            if rejections.throttle_until.is_some_and(|until| now < until)
                && (!s.closes.contains_key(&cond.id)
                    || rejections.latest_exit_rejections.contains_key(&cond.id))
            {
                entry_state_changed |= Self::mark_hold(
                    &mut s,
                    &cond.id,
                    &cond.instrument_id,
                    "柜台未处理请求超过许可数，限流退避中",
                    None,
                    now,
                );
                continue;
            }
            if let Some(spec) = &spec_snapshot {
                if i64::from(qty) < spec.min_limit
                    || (spec.max_limit > 0 && i64::from(qty) > spec.max_limit)
                {
                    entry_state_changed |= Self::set_entry_note(
                        &mut s, &cond.id, "开仓手数超出合约限价单范围，暂缓新开仓".into(),
                    );
                    continue;
                }
            }
            if protective {
                tracing::warn!(
                    condition_id = %cond.id,
                    instrument_id = %cond.instrument_id,
                    symbol = %cond.symbol,
                    price,
                    quote_age_seconds = now.saturating_sub(q.timestamp),
                    volume = qty,
                    "盘口失效，按保护价提交止损平仓"
                );
            }
            s.last_ref = (s.last_ref + 1).max(self.now_utc().timestamp() as u64 * 100);

            let r = s.last_ref.to_string();
            let req = OrderInsertRequest {
                instrument_id: cond.instrument_id.clone(),
                direction: if buy { "buy" } else { "sell" }.into(),
                offset: if reason.is_none() { "open" } else { "auto" }.into(),
                price,
                volume: qty,
                exchange_id: Some(q.exchange_id.clone()),
                order_ref: Some(r.clone()),
            };
            let entry_rules = reason.is_none().then(|| EntryRuleSnapshot {
                version: "live-entry-funding-v1".into(),
                config: cfg.clone(),
                planned_risk_ticks: cond.risk / q.tick,
                spec_snapshot,
                comparison_run_id: s
                    .comparison
                    .runs
                    .iter()
                    .find(|r| r.signals.contains_key(&cond.id))
                    .map(|r| r.definition.id.clone()),
            });
            candidate = Some((r, req, cond.id.clone(), reason, entry_rules, protective));

            break;
        }
        if let Some(reference) = cancel {
            let urgent_exit = candidate.as_ref().is_some_and(|(_, _, id, reason, _, _)| {
                reason.is_some() && s.closes.get(id).is_some_and(|task| task.all)
            });
            if !urgent_exit {
                if entry_state_changed {
                    self.save(&mut s)?;
                }
                drop(s);
                return self.request_cancel(reference, now).await;
            }
        }
        let Some((r, req, id, reason, entry_rules, protective)) = candidate else {
            if entry_state_changed {
                self.save(&mut s)?;
            }
            return Ok(());
        };
        let day = s.trading_day.clone();
        #[cfg(test)]
        tests::shadow_r0::decision();
        let funds_at_submit = if reason.is_none() {
            s.entry_funds.clone()
        } else {
            None
        };
        // 退避已经放行：清掉上一条"报单被拒"备注，避免订单在工作时还挂着失败文案。
        if let Some(stored) = s.conditions.get_mut(&id) {
            if stored.note.starts_with(REJECTION_HOLD_PREFIX)
                || stored.note.starts_with(EXIT_BLOCK_PREFIX)
            {
                stored.note.clear();
            }
        }
        let origin = s.conditions[&id].origin.clone();
        s.orders.insert(
            r.clone(),
            ExecutionOrder {
                origin,
                request: req.clone(),
                condition_id: id.clone(),
                reason: reason.clone(),
                phase: OrderPhase::Unknown,
                reported_filled: 0,
                filled: 0,
                entry_fill_notional: 0.,
                action_at: now,
                submitted_at: now,
                trading_day: day,
                note: if protective {
                    "盘口失效，按保护价提交平仓，等待柜台回报".into()
                } else {
                    "已持久化提交意图，等待柜台回报".into()
                },

                cancel_attempts: 0,
                funds_at_submit,
                entry_rules: entry_rules.map(Box::new),
                execution_assessment: Some(
                    if reason
                        .as_deref()
                        .is_some_and(|value| value.starts_with("manual"))
                    {
                        ExecutionAssessment::excluded(
                            ExecutionClass::ManualIntervention,
                            now,
                            AssessmentActor::System,
                        )
                    } else {
                        ExecutionAssessment::normal(now, AssessmentActor::System)
                    },
                ),
            },
        );
        s.record_order_update(&r);
        if reason.is_none() {
            s.entry_funding_waits.remove(&id);
        }
        if let Some(task) = s.closes.get_mut(&id) {
            task.attempts += 1;
        }
        s.last_action_at = now;
        self.save(&mut s)?;
        drop(s);
        let broker_started = Instant::now();
        #[cfg(test)]
        tests::shadow_r0::request();
        let result = self.client.insert_order(&req).await;
        execution_timing::record(|timings| timings.broker_requests += broker_started.elapsed());
        let mut s = self.state.lock().await;
        let order = s.orders.get_mut(&r).unwrap();
        if order.phase == OrderPhase::Unknown {
            match result {
                Ok(res) if !res.success => {
                    order.phase = OrderPhase::Rejected;
                    order.note = res.msg;
                }
                Ok(res) => {
                    order.note = res.msg;
                } // Submission success is not a broker order acknowledgement.
                Err(e) => {
                    order.note = format!("提交结果未知，等待查询或回报核实，禁止盲目重报: {e}");
                }
            }
        }
        if reason.is_none() {
            let phase = if order.phase == OrderPhase::Rejected {
                ConditionState::Rejected
            } else {
                ConditionState::Unknown
            };
            let note = order.note.clone();
            if let Some(cond) = s.conditions.get_mut(&id) {
                if !matches!(
                    cond.state,
                    ConditionState::Filled
                        | ConditionState::PartFilled
                        | ConditionState::Closing
                        | ConditionState::Closed
                ) {
                    cond.state = phase;
                    cond.note = note;
                }
            }
        }
        Self::refresh_entry_funding_waits(&mut s);
        self.save(&mut s)
    }

    pub async fn update_entry_factor_history(
        &self,
        symbol: &str,
        bars: &[crate::analyze::model::Bar],
    ) {
        let mut state = self.state.lock().await;
        state
            .comparison
            .update_factor_history(symbol, bars, self.now_utc().timestamp());
    }

    pub async fn on_price_update(
        &self,
        symbol: &str,
        _high: f64,
        _low: f64,
        _close: f64,
        bar_ts: &str,
        is_new_bar: bool,
    ) -> Result<()> {
        if !is_new_bar {
            return Ok(());
        } // Execution uses actual-contract quote events, never historical OHLC touches.
        if let Err(e) = self
            .dispatch(StrategyEvent::BarClosed {
                symbol: symbol.into(),
                timeframe: "15m".into(),
                timestamp: bar_ts.into(),
                high: _high,
                low: _low,
                close: _close,
            })
            .await
        {
            self.pause(true).await?;
            tracing::error!("策略K线处理失败: {e}");
        }
        let mut s = self.state.lock().await;
        if s.last_bars
            .get(symbol)
            .is_some_and(|last| last.as_str() >= bar_ts)
        {
            return Ok(());
        }
        s.comparison.on_bar(symbol, bar_ts);
        let first = s.last_bars.insert(symbol.into(), bar_ts.into()).is_none();
        // Startup establishes a baseline; old bars must not advance a recovered holding.
        if first {
            return self.save(&mut s);
        }
        let mut expired = Vec::new();
        // The store and published snapshots share this map. Even a no-op
        // values_mut() would copy every archived condition and invalidate routing.
        let updates = s.conditions.iter().filter(|(_, o)| {
            o.symbol == symbol
                && (bar_ts > o.warning_bar_ts.as_str() || o.bars_waited > o.max_wait_bars)
                && !matches!(
                    o.state,
                    ConditionState::Filled
                        | ConditionState::Closing
                        | ConditionState::Closed
                        | ConditionState::Canceled
                        | ConditionState::Expired
                        | ConditionState::Invalidated
                        | ConditionState::Rejected
                )
        }).map(|(key, _)| key.clone()).collect::<Vec<_>>();
        for key in updates {
            let o = s.conditions.get_mut(&key).unwrap();
            if bar_ts > o.warning_bar_ts.as_str() {
                o.bars_waited += 1;
            }
            if o.bars_waited > o.max_wait_bars {
                o.state = ConditionState::Expired;
                expired.push(o.id.clone());
            }
        }
        for id in expired {
            s.abort_entry(&id, "bars_expired");
        }
        // Historical catch-up may replay bars that closed before a position opened.
        // Only count completed bars ending strictly after the fill (entry bar included).
        let bar_end = super::candidates::parse_time(bar_ts).ok();
        let ids = s
            .positions
            .values()
            .filter(|p| {
                p.symbol == symbol
                    && !p.is_closed
                    && bar_end.is_some_and(|end| {
                        super::candidates::parse_time(&p.open_ts).is_ok_and(|open| open < end)
                    })
            })
            .map(|p| p.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            let p = s.positions.get_mut(&id).unwrap();
            p.bars_held += 1;
            let parameters = s
                .conditions
                .get(&id)
                .and_then(|c| c.frozen.as_ref())
                .map(|f| f.definition.parameters.clone())
                .unwrap_or(serde_json::Value::Null);
            let frozen = s
                .conditions
                .get(&id)
                .and_then(|c| c.frozen.as_ref())
                .map(|f| f.definition.exit_policy.clone())
                .unwrap_or_else(|| "n_exit_v1".into());
            let p = s.positions.get_mut(&id).unwrap();
            let position = p.clone();
            let reference = position.fill_price;
            let result = self.registry.exit(&frozen).map(|policy| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    policy.on_bar(&position, &parameters)
                }))
            });
            let reason = match result {
                Ok(Ok(reason)) => reason,
                Ok(Err(_)) => {
                    s.paused = true;
                    s.strategy_error = Some("退出模块K线处理异常，保留已有保护价".into());
                    None
                }
                Err(_) => None,
            };
            if let Some(reason) = reason {
                Self::latch_exit(&mut s, &id, &reason, reference, true);
            }
        }
        self.save(&mut s)
    }
}

#[cfg(test)]
#[path = "execution_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "instance_tests.rs"]
mod instance_tests;

#[cfg(test)]
#[path = "candidate_execution_tests.rs"]
mod candidate_execution_tests;

#[cfg(test)]
#[path = "b5_execution_tests.rs"]
mod b5_execution_tests;

/// Export a consistent execution snapshot in the legacy JSON format.
pub fn export_execution_state(state_path: &Path) -> Result<serde_json::Value> {
    execution_store::export(state_path)
}

/// Stream the same complete JSON export without building a second order archive.
pub fn write_execution_state(state_path: &Path, writer: impl std::io::Write) -> Result<()> {
    execution_store::write_export(state_path, writer)
}
