//! 应用服务层：把抓取、存储、派生、分析串成完整业务流程。

mod market_cache;
mod review;

use anyhow::{anyhow, Result};
use chrono::{Duration as ChronoDuration, Local, NaiveDateTime, Timelike};
use n_protocol::dto::{IntradayChartResponse, IntradayPointDto};
use sea_orm::{ConnectionTrait, DatabaseConnection, NotSet, Set, TransactionTrait};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};

use crate::analyze::common::ClosedHistory;
use crate::analyze::event;
use crate::analyze::model::{Bar, Dir, Grade, NPattern, Swing, ATR_PERIOD, DT};
use crate::analyze::outcome;
use crate::analyze::strategy::{BarState, NPatternAnalyzer, SharedSnapshot, StrategyAnalyzer};
use crate::config::Config;
use crate::derive::{aggregate, rollover, Timeframe};
use crate::fetch::kline::Kline;
use crate::fetch::{
    ClosedBarEvent, HybridDataSource, MarketDataSource, SinaClient, TqBridgeClient,
};
use crate::process::SidecarManager;
use crate::scheduler::{CloseScanMode, SchedulerConfig};
use crate::storage::cache_revisions::market_history_revision;
use crate::storage::entities::{
    klines, manual_level_events, manual_levels, pattern_events, preclose_candidates,
    preclose_signals, symbols,
};
use crate::storage::repo;

pub mod live_chart;
pub mod pipeline;
pub use pipeline::{RawPipeline, SymbolLocks};
mod chart_recovery;
mod history_reads;

const MONTH_KLINE_CACHE_TTL: Duration = Duration::from_secs(900);
const CHART_FALLBACK_COUNT: usize = 100;
const CHART_FALLBACK_CACHE_TTL: Duration = Duration::from_secs(300);
const CHART_COMPARE_BARS: usize = 30;
static CHART_AGGREGATION: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
const ROLLOVER_SCAN_SETTING_PREFIX: &str = "rollover_scanned::";
const ROLLOVER_PENDING_RETENTION_DAYS: i64 = 30;
/// 临时未收盘扫描沿用正式预警的有效门槛，避免把低分噪声显示成预做多/预做空。
const PRECLOSE_CANDIDATE_MIN_SCORE: f64 = 3.0;

#[derive(Debug, Clone, Default, Serialize)]
pub struct RefreshStats {
    pub succeeded: usize,
    pub failures: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SymbolFailure {
    pub symbol: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResult {
    pub scanned: i64,
    pub active_count: i64,
    pub summary: String,
    pub signals: Vec<pattern_events::Model>,
    pub quality_by_event: HashMap<i64, n_protocol::quality::SignalQualityDto>,
    pub continuation_by_event: HashMap<i64, n_protocol::review::Continuation>,
    pub energy_by_event: HashMap<i64, n_protocol::review::EnergyRegime>,
    /// 本轮扫描新识别出的预警事件
    pub new_warnings: Vec<pattern_events::Model>,
    /// 本轮推进时新触发的事件
    pub newly_triggered: Vec<pattern_events::Model>,
    pub failed: Vec<SymbolFailure>,
    pub single_bars: Vec<crate::analyze::model::SingleBarAlert>,
}

/// Full snapshot and single-symbol delta share the data carrier, but must
/// never be published on the same realtime event name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanResultMode {
    Full,
    SymbolDelta,
}

#[derive(Debug, Serialize)]
pub struct FastPathOutcome {
    pub scan_result: Option<ScanResult>,
    pub duplicate_skipped: bool,
    pub pipeline_ms: u128,
    pub scan_ms: u128,
}

impl ScanResult {
    /// 是否存在评分达到通知阈值的新预警或新触发，应用内卡片与邮件共用同一门槛。
    pub fn has_notifiable_signal(&self, min_score: f64) -> bool {
        self.new_warnings
            .iter()
            .chain(self.newly_triggered.iter())
            .any(|e| e.entry_score >= min_score)
    }
}

/// 结局回填结果（复盘页刷新按钮返回值）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutcomeRefresh {
    pub updated: usize,
}

/// 复盘页明细表的一行（信号快照 + 结局 + 特征）。
#[derive(Debug, Clone, Serialize)]
pub struct OutcomeDetail {
    pub event_id: i64,
    pub quality: Option<n_protocol::quality::SignalQualityDto>,
    pub review_scores: Option<n_protocol::quality::ReviewScoreDto>,
    pub symbol: String,
    /// 事件版本：前向事件系统固定为 4
    pub logic_version: String,
    pub warning_kind: String,
    pub warning_ts: String,
    pub detected_at: String,
    pub direction: String,
    pub level: String,
    pub grade: String,
    pub entry_score: f64,
    pub entry_score_dims: String,
    pub s0_ts: String,
    pub s0_price: f64,
    pub s1_ts: String,
    pub s1_price: f64,
    pub s2_ts: String,
    pub s2_price: f64,
    pub entry: f64,
    pub stop: f64,
    pub target: f64,
    pub risk: f64,
    pub rr: f64,
    pub created_at: String,
    pub state: String,
    pub outcome: String,
    pub exit_reason: String,
    pub trigger_ts: Option<String>,
    pub trigger_bar_ts: Option<String>,
    pub trigger_price: Option<f64>,
    pub trigger_score: Option<f64>,
    pub trigger_volume_ratio: Option<f64>,
    pub overshoot_r: Option<f64>,
    pub hold_score: Option<f64>,
    pub exit_ts: Option<String>,
    pub exit_price: Option<f64>,
    pub r_multiple: Option<f64>,
    pub mfe_r: Option<f64>,
    pub mae_r: Option<f64>,
    pub bars_held: Option<usize>,
    pub a_move: Option<f64>,
    pub b_move: Option<f64>,
    pub a_bars: Option<usize>,
    pub b_bars: Option<usize>,
    pub retracement: Option<f64>,
    /// A段逐K质量 q（ATR加权，不含幅度/速度项）
    pub a_q: Option<f64>,
    /// A段净推进幅度 = a_move - A段大跳空合计
    pub a_net_move: Option<f64>,
    /// A段大跳空合计（点数）
    pub a_gap_sum: Option<f64>,
    /// A段大跳空根数
    pub a_gap_count: Option<usize>,
    /// A段评分所用 ATR（S1 处）
    pub a_atr: Option<f64>,
    pub a_too_long: Option<bool>,
    pub b_too_long: Option<bool>,
    pub b_fast: Option<bool>,
    pub b_weakening: Option<bool>,
    pub b_weakening_ratio: Option<f64>,
    pub net_r: Option<f64>,
    pub rollover_crossed: bool,
    pub gap_crossed_entry: bool,
    pub gap_crossed_exit: bool,
    /// 用户批注（按创建时间正序）
    pub annotations: Vec<SignalAnnotationDto>,
    /// 用户是否按建议开仓；未记录时为 None
    pub opened: Option<bool>,
}

/// 复盘明细跳转K线图所需：完整事件 + 结局。
#[derive(Debug, Clone, Serialize)]
pub struct ReviewSignalDetail {
    pub event: pattern_events::Model,
    pub outcome: Option<OutcomeDetail>,
    pub annotations: Vec<SignalAnnotationDto>,
    pub opened: Option<bool>,
}

/// 用户给信号写的批注。
#[derive(Debug, Clone, Serialize)]
pub struct SignalAnnotationDto {
    pub id: i64,
    pub event_id: i64,
    pub content: String,
    pub created_at: String,
}

/// 用户是否按建议开仓的记录。
#[derive(Debug, Clone, Serialize)]
pub struct SignalDecisionDto {
    pub event_id: i64,
    pub opened: bool,
    pub updated_at: String,
}

/// 单个信号的用户记录聚合（K线右侧卡片用）。
#[derive(Debug, Clone, Serialize)]
pub struct SignalUserData {
    pub annotations: Vec<SignalAnnotationDto>,
    pub opened: Option<bool>,
}

/// 最近信号明细的筛选条件（均为可选，空值不过滤）。
pub type OutcomeFilter = n_protocol::dto::RecentOutcomeFilters;

async fn run_analysis<A>(
    analyzer: A,
    snapshot: &SharedSnapshot,
    from: usize,
) -> Result<A::Output>
where
    A: StrategyAnalyzer + Send + 'static,
    A::Output: Send + 'static,
{
    let worker = snapshot.clone();
    Ok(tokio::task::spawn_blocking(move || analyzer.analyze(worker.view(), from)).await?)
}

const EVENT_LOGIC_VERSION: &str = crate::v2::version::EVENT_LOGIC_VERSION;

fn pattern_endpoint_prices(bars: &[Bar], candidate: &event::WarningCandidate) -> (f64, f64, f64) {
    if candidate.direction == Dir::Up {
        (
            bars[candidate.s0_index].low,
            bars[candidate.s1_index].high,
            bars[candidate.s2_index].low,
        )
    } else {
        (
            bars[candidate.s0_index].high,
            bars[candidate.s1_index].low,
            bars[candidate.s2_index].high,
        )
    }
}

pub(crate) async fn insert_warning_event(
    db: &DatabaseConnection,
    symbol: &str,
    bars: &[Bar],
    candidate: &event::WarningCandidate,
) -> Result<pattern_events::Model> {
    let direction = if candidate.direction == Dir::Up {
        "up"
    } else {
        "down"
    };
    let warning_ts = bar_ts(&bars[candidate.warning_index]);
    let now = now_ts();
    let dims = serde_json::json!({
        "dim_a": candidate.dim_a,
        "dim_b": candidate.dim_b,
        "dim_warning": candidate.dim_warning,
        "trend_state": candidate.trend_state,
        "trend_bonus": candidate.trend_bonus,
        // Persist provenance so retrospective predictions can be separated
        // from events created by older logic/feature/execution contracts.
        "event_logic_version": EVENT_LOGIC_VERSION,
        "pattern_version": crate::v2::PATTERN_LOGIC_VERSION,
        "execution_version": crate::v2::EXECUTION_VERSION,
        "feature_schema_version": crate::v2::FEATURE_SCHEMA_VERSION,
        "prediction_contract": crate::v3::CONTRACT,
    })
    .to_string();
    let (s0_price, s1_price, s2_price) = pattern_endpoint_prices(bars, candidate);
    let row = pattern_events::ActiveModel {
        symbol: Set(symbol.to_string()),
        direction: Set(direction.to_string()),
        grade: Set(candidate.grade.clone()),
        level: Set(candidate.level.to_string()),
        s0_ts: Set(bar_ts(&bars[candidate.s0_index])),
        s0_price: Set(s0_price),
        s1_ts: Set(bar_ts(&bars[candidate.s1_index])),
        s1_price: Set(s1_price),
        s2_ts: Set(bar_ts(&bars[candidate.s2_index])),
        s2_price: Set(s2_price),
        a_move: Set(candidate.a_move),
        b_move: Set(candidate.b_move),
        a_bars: Set(candidate.a_bars as i64),
        b_bars: Set(candidate.b_bars as i64),
        retracement: Set(candidate.retracement),
        warning_ts: Set(warning_ts.clone()),
        detected_at: Set(warning_ts.clone()),
        warning_kind: Set(candidate.warning_kind.to_string()),
        entry_score: Set(candidate.entry_score),
        entry_score_dims: Set(dims),
        entry: Set(candidate.entry),
        stop: Set(candidate.stop),
        target: Set(candidate.target),
        risk: Set(candidate.risk),
        rr: Set(candidate.rr),
        state: Set("pending".to_string()),
        last_advance_ts: Set(Some(warning_ts)),
        trigger_ts: Set(None),
        trigger_bar_ts: Set(None),
        trigger_price: Set(None),
        trigger_score: Set(None),
        trigger_volume_ratio: Set(None),
        overshoot_r: Set(None),
        hold_score: Set(None),
        hold_score_history: Set("[]".to_string()),
        outcome: Set(None),
        exit_reason: Set(None),
        exit_ts: Set(None),
        exit_price: Set(None),
        r_multiple: Set(None),
        mfe_r: Set(None),
        mae_r: Set(None),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    };
    let id = repo::insert_pattern_event(db, row).await?;
    let model = repo::pattern_event_by_id(db, id)
        .await?
        .ok_or_else(|| anyhow!("写入事件 {id} 后读取失败"))?;
    let recent = chrono::NaiveDateTime::parse_from_str(&model.warning_ts, "%Y-%m-%d %H:%M:%S")
        .ok()
        .is_some_and(|t| (chrono::Local::now().naive_local() - t).num_seconds().abs() <= 120);
    crate::v2::prediction::freeze_event(
        db,
        &model,
        bars,
        if recent
            && repo::get_setting(db, "signal_origin").await?.as_deref()
                != Some("historical_rebuild")
        {
            "prospective"
        } else {
            "historical_rebuild"
        },
    )
    .await?;
    // Display-only sidecar runs after legacy candidate selection and persistence.
    // Its failure must not prevent a legacy warning from being delivered.
    if crate::quality::store::enabled(db).await {
        let origin = if recent
            && repo::get_setting(db, "signal_origin")
                .await
                .ok()
                .flatten()
                .as_deref()
                != Some("historical_rebuild")
        {
            "live_frozen"
        } else {
            "historical_recompute"
        };
        let tick = match candidate.direction {
            Dir::Up => candidate.entry - bars[candidate.warning_index].high,
            Dir::Down => bars[candidate.warning_index].low - candidate.entry,
        };
        let mut evaluation = crate::quality::evaluate(
            &model,
            bars,
            tick,
            &model.warning_ts,
            origin,
            &crate::quality::Rules::default(),
        );
        evaluation.v3 = Some(crate::quality::score_v3::score(&evaluation));
        if let Err(error) = crate::quality::store::save(db, &evaluation).await {
            tracing::warn!(event_id = model.id, "保存独立形态评价失败: {error:#}");
        }
    }
    Ok(model)
}

/// 相似预警抑制：同品种、同方向、预警K线相差不超过 5 根 15m 时，如果既有
/// 事件仍处于未触发或已触发持仓状态，直接抑制新事件；前一条已离场后才退回
/// 入场价差不超过 0.3R 的相似判断。历史重放时会按预警K线先后逐条插入，
/// 因此这里比对全部既有事件（含已触发/已了结），避免旧事件重新生成。
pub(crate) fn has_similar_warning(
    bars: &[Bar],
    candidate: &event::WarningCandidate,
    events: &[pattern_events::Model],
) -> Result<bool> {
    let direction = if candidate.direction == Dir::Up {
        "up"
    } else {
        "down"
    };
    let warning_ts = bar_ts(&bars[candidate.warning_index]);
    Ok(events.iter().any(|e| {
        e.direction == direction
            && bar_gap(bars, &warning_ts, &e.warning_ts)
                .is_some_and(|bars_gap| bars_gap <= outcome::DEDUP_WARNING_BARS)
            && e.risk > 0.0
            && (event_active_at(e, &warning_ts)
                || (candidate.entry - e.entry).abs() <= outcome::DEDUP_ENTRY_R * e.risk)
    }))
}

/// 既有事件在指定预警K线收盘时间是否仍处于“未触发/已触发持仓”状态。
fn event_active_at(e: &pattern_events::Model, warning_ts: &str) -> bool {
    match e.state.as_str() {
        "pending" => true,
        "triggered" => e.exit_ts.as_deref().map_or(true, |exit| exit > warning_ts),
        "closed" => e
            .trigger_ts
            .as_deref()
            .zip(e.exit_ts.as_deref())
            .is_some_and(|(trigger, exit)| trigger <= warning_ts && warning_ts < exit),
        _ => false,
    }
}

/// 找出应删除的重复事件：同品种、同方向、预警K线相差不超过 5 根 15m 时，
/// 若最近一条族内事件在后续预警时仍持仓/未触发则直接并入；最近一条已离场
/// 则要求与族首的入场价差不超过 0.3R。族内只保留首见一条，其余返回给调用方
/// 删除。旧数据缺少入场价时退回结构键去重。
fn duplicate_event_ids(
    events: &[pattern_events::Model],
    bar_index: &outcome::WarningBarIndex,
) -> Vec<i64> {
    let mut ordered = events.to_vec();
    ordered.sort_by(|a, b| {
        a.warning_ts
            .cmp(&b.warning_ts)
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut families: Vec<(&pattern_events::Model, &pattern_events::Model, String)> = Vec::new();
    let mut structure_min: HashMap<String, &pattern_events::Model> = HashMap::new();
    let mut delete_ids: Vec<i64> = Vec::new();

    for e in &ordered {
        if e.risk > 0.0 {
            let mut merged = false;
            for (anchor, last, last_warning_ts) in &mut families {
                if e.symbol == anchor.symbol
                    && e.direction == anchor.direction
                    && bar_index
                        .get(&(e.symbol.clone(), e.warning_ts.clone()))
                        .zip(bar_index.get(&(anchor.symbol.clone(), last_warning_ts.clone())))
                        .is_some_and(|(li, ei)| li.abs_diff(*ei) <= outcome::DEDUP_WARNING_BARS)
                    && (event_active_at(last, &e.warning_ts)
                        || (e.entry - anchor.entry).abs()
                            <= outcome::DEDUP_ENTRY_R * anchor.risk.max(1e-9))
                {
                    merged = true;
                    delete_ids.push(e.id);
                    *last_warning_ts = e.warning_ts.clone();
                    *last = e;
                    break;
                }
            }
            if merged {
                continue;
            }
            families.push((e, e, e.warning_ts.clone()));
            continue;
        }

        // 缺少入场价的历史记录不做删除，避免误伤；这里保留结构键分支以便
        // 与复盘统计口径一致地说明旧数据不会进入删除范围。
        let key = format!(
            "{}|{}|{}|{}|{}|{}",
            e.symbol, EVENT_LOGIC_VERSION, e.direction, e.level, e.s1_ts, e.s2_ts
        );
        if let Some(cur) = structure_min.get(&key) {
            if e.id < cur.id {
                delete_ids.push(cur.id);
                structure_min.insert(key, e);
            } else {
                delete_ids.push(e.id);
            }
        } else {
            structure_min.insert(key, e);
        }
    }
    delete_ids
}

fn event_outcome_str(e: &pattern_events::Model) -> String {
    if let Some(outcome) = e.outcome.as_deref() {
        return outcome.to_string();
    }
    if matches!(
        e.state.as_str(),
        "ambiguous"
            | "missing_data"
            | "rollover"
            | "unfilled"
            | "invalidated"
            | "filtered"
            | "unpriced"
    ) {
        return e.state.clone();
    }
    if e.state == "expired" {
        "no_trigger".to_string()
    } else {
        "open".to_string()
    }
}

fn matches_outcome_filter(e: &pattern_events::Model, f: &OutcomeFilter) -> bool {
    if let Some(sym) = f.symbol.as_deref().filter(|x| !x.is_empty()) {
        if !e.symbol.to_lowercase().contains(&sym.to_lowercase()) {
            return false;
        }
    }
    if let Some(d) = f.direction.as_deref().filter(|x| !x.is_empty()) {
        if e.direction != d {
            return false;
        }
    }
    if let Some(l) = f.level.as_deref().filter(|x| !x.is_empty()) {
        if e.level != l {
            return false;
        }
    }
    if let Some(g) = f.grade.as_deref().filter(|x| !x.is_empty()) {
        if e.grade != g {
            return false;
        }
    }
    if !score_in_range(e.entry_score, f.score_min, f.score_max) {
        return false;
    }
    if let Some(out) = f.outcome.as_deref().filter(|x| !x.is_empty()) {
        if event_outcome_str(e) != out {
            return false;
        }
    }
    if let Some(v) = f.version.as_deref().filter(|x| !x.is_empty()) {
        if EVENT_LOGIC_VERSION != v {
            return false;
        }
    }
    true
}

fn score_in_range(score: f64, min: Option<f64>, max: Option<f64>) -> bool {
    if let Some(m) = min {
        if score < m {
            return false;
        }
    }
    if let Some(m) = max {
        if score > m {
            return false;
        }
    }
    true
}

fn parse_entry_dims(dims: &str) -> Option<[f64; 3]> {
    let v: serde_json::Value = serde_json::from_str(dims).ok()?;
    let a = v.get("dim_a")?.as_f64()?;
    let b = v.get("dim_b")?.as_f64()?;
    let w = v.get("dim_warning")?.as_f64()?;
    Some([a, b, w])
}

fn stat_row_from(e: &pattern_events::Model, _tick: Option<f64>) -> Option<outcome::StatRow> {
    let outcome = e
        .outcome
        .as_deref()
        .and_then(outcome::Outcome::parse)
        .or_else(|| {
            if matches!(
                e.state.as_str(),
                "ambiguous"
                    | "missing_data"
                    | "rollover"
                    | "unfilled"
                    | "invalidated"
                    | "filtered"
                    | "unpriced"
            ) {
                Some(outcome::Outcome::InsufficientData)
            } else if e.state == "expired" {
                Some(outcome::Outcome::NoTrigger)
            } else {
                Some(outcome::Outcome::Open)
            }
        });
    Some(outcome::StatRow {
        signal_id: e.id,
        symbol: e.symbol.clone(),
        logic_version: EVENT_LOGIC_VERSION.to_string(),
        direction: e.direction.clone(),
        level: e.level.clone(),
        grade: e.grade.clone(),
        score: e.entry_score,
        created_at: e.created_at.clone(),
        warning_ts: Some(e.warning_ts.clone()),
        s0_ts: Some(e.s0_ts.clone()),
        s1_ts: Some(e.s1_ts.clone()),
        s2_ts: Some(e.s2_ts.clone()),
        trigger_bar_ts: e.trigger_bar_ts.clone(),
        entry: Some(e.entry),
        risk: e.risk,
        outcome,
        r_multiple: e.r_multiple,
        mfe_r: e.mfe_r,
        mae_r: e.mae_r,
        bars_held: e
            .trigger_ts
            .as_deref()
            .zip(e.exit_ts.as_deref())
            .and_then(|(a, b)| ts_diff_bars(a, b).map(|n| n + 1)),
        vol_ratio: e.trigger_volume_ratio,
        oi_increase: None,
        trend60_score: None,
        atr_percentile: None,
        exit_reason: e.exit_reason.as_deref().map(outcome::ExitReason::parse),
        target_tier: None,
        extended_target: e.rr > 1.0,
        b_vol_ratio: None,
        a_move_atr: None,
        trigger_lag_bars: Some(e.warning_ts.as_str())
            .zip(e.trigger_bar_ts.as_deref())
            .and_then(|(a, b)| ts_diff_bars(a, b)),
        trigger_overshoot_r: e.overshoot_r,
        a_move: Some(e.a_move),
        b_move: Some(e.b_move),
        a_bars: Some(e.a_bars as usize),
        b_bars: Some(e.b_bars as usize),
        retracement: Some(e.retracement),
        dims: parse_entry_dims(&e.entry_score_dims),
        net_r: serde_json::from_str::<serde_json::Value>(&e.entry_score_dims)
            .ok()
            .and_then(|v| v["evaluation"]["net_r"].as_f64()),
        rollover_crossed: e.outcome.as_deref() == Some("rollover"),
        gap_crossed_entry: false,
        gap_crossed_exit: false,
    })
}

fn outcome_detail_from(e: &pattern_events::Model, _tick: Option<f64>) -> OutcomeDetail {
    OutcomeDetail {
        event_id: e.id,
        quality: None,
        review_scores: None,
        symbol: e.symbol.clone(),
        logic_version: EVENT_LOGIC_VERSION.to_string(),
        warning_kind: e.warning_kind.clone(),
        warning_ts: e.warning_ts.clone(),
        detected_at: e.detected_at.clone(),
        direction: e.direction.clone(),
        level: e.level.clone(),
        grade: e.grade.clone(),
        entry_score: e.entry_score,
        entry_score_dims: e.entry_score_dims.clone(),
        s0_ts: e.s0_ts.clone(),
        s0_price: e.s0_price,
        s1_ts: e.s1_ts.clone(),
        s1_price: e.s1_price,
        s2_ts: e.s2_ts.clone(),
        s2_price: e.s2_price,
        entry: e.entry,
        stop: e.stop,
        target: e.target,
        risk: e.risk,
        rr: e.rr,
        created_at: e.created_at.clone(),
        state: e.state.clone(),
        outcome: event_outcome_str(e),
        exit_reason: e.exit_reason.clone().unwrap_or_default(),
        trigger_ts: e.trigger_ts.clone(),
        trigger_bar_ts: e.trigger_bar_ts.clone(),
        trigger_price: e.trigger_price,
        trigger_score: e.trigger_score,
        trigger_volume_ratio: e.trigger_volume_ratio,
        overshoot_r: e.overshoot_r,
        hold_score: e.hold_score,
        exit_ts: e.exit_ts.clone(),
        exit_price: e.exit_price,
        r_multiple: e.r_multiple,
        mfe_r: e.mfe_r,
        mae_r: e.mae_r,
        bars_held: e
            .trigger_ts
            .as_deref()
            .zip(e.exit_ts.as_deref())
            .and_then(|(a, b)| ts_diff_bars(a, b).map(|n| n + 1)),
        a_move: Some(e.a_move),
        b_move: Some(e.b_move),
        a_bars: Some(e.a_bars as usize),
        b_bars: Some(e.b_bars as usize),
        retracement: Some(e.retracement),
        a_q: None,
        a_net_move: None,
        a_gap_sum: None,
        a_gap_count: None,
        a_atr: None,
        a_too_long: None,
        b_too_long: None,
        b_fast: None,
        b_weakening: None,
        b_weakening_ratio: None,
        net_r: serde_json::from_str::<serde_json::Value>(&e.entry_score_dims)
            .ok()
            .and_then(|v| v["evaluation"]["net_r"].as_f64()),
        rollover_crossed: e.outcome.as_deref() == Some("rollover"),
        gap_crossed_entry: false,
        gap_crossed_exit: false,
        annotations: Vec::new(),
        opened: None,
    }
}

/// 用 15m K线现场回算 A/B 段结构细节，供复盘卡片展示。
/// 只依赖 S0/S1/S2 定死的时间与幅度，不随后续行情改变。
fn fill_leg_detail(
    row: &mut OutcomeDetail,
    bars: &[Bar],
    atr20: &[Option<f64>],
    index_by_ts: &HashMap<String, usize>,
) {
    let Some(&s0_index) = index_by_ts.get(&row.s0_ts) else {
        return;
    };
    let Some(&s1_index) = index_by_ts.get(&row.s1_ts) else {
        return;
    };
    let Some(&s2_index) = index_by_ts.get(&row.s2_ts) else {
        return;
    };
    let dir = if row.direction == "down" {
        Dir::Down
    } else {
        Dir::Up
    };
    let a_bars = row
        .a_bars
        .unwrap_or_else(|| s1_index.saturating_sub(s0_index) + 1);
    let b_bars = row
        .b_bars
        .unwrap_or_else(|| s2_index.saturating_sub(s1_index));
    let a_speed = row.a_move.unwrap_or(0.0) / a_bars.max(1) as f64;
    let b_speed = row.b_move.unwrap_or(0.0) / b_bars.max(1) as f64;
    let p = NPattern {
        level: if row.level == "large" {
            "large"
        } else {
            "fine"
        },
        dir,
        s0: Swing {
            index: s0_index,
            price: row.s0_price,
            is_high: dir == Dir::Down,
        },
        s1: Swing {
            index: s1_index,
            price: row.s1_price,
            is_high: dir == Dir::Up,
        },
        s2: Swing {
            index: s2_index,
            price: row.s2_price,
            is_high: dir == Dir::Down,
        },
        a_bars,
        b_bars,
        a_move: row.a_move.unwrap_or(0.0),
        b_move: row.b_move.unwrap_or(0.0),
        retracement: row.retracement.unwrap_or(0.0),
        grade: Grade::A,
        hard_failure: false,
        a_too_long: a_bars > 7,
        b_too_long: b_bars > 8,
        b_fast: a_speed > 0.0 && b_speed > 0.8 * a_speed,
        b_weakening: false,
        b_weakening_ratio: None,
        a_strong_trend: 0,
        b_strong_reverse: 0,
        c_move: 0.0,
        c_bars: 0,
        c_extended: false,
        c_hard_failure: false,
    };
    let d = crate::analyze::scoring::a_leg_detail(bars, atr20, &p);
    row.a_q = Some(d.q);
    row.a_net_move = Some(d.net_move);
    row.a_gap_sum = Some(d.gap_sum);
    row.a_gap_count = Some(d.gap_count);
    row.a_atr = Some(d.atr);
    row.a_too_long = Some(p.a_too_long);
    row.b_too_long = Some(p.b_too_long);
    row.b_fast = Some(p.b_fast);
    let (weakening, ratio) =
        crate::analyze::pattern::b_leg_weakening(bars, s1_index, s2_index, dir);
    row.b_weakening = Some(weakening);
    row.b_weakening_ratio = ratio;
}

fn now_ts() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn validate_manual_level_input(input: &ManualLevelInput) -> Result<()> {
    if input.symbol.trim().is_empty() || input.timeframe.trim().is_empty() {
        return Err(anyhow!("关键区域必须指定品种和周期"));
    }
    if input.start_ts.trim().is_empty() {
        return Err(anyhow!("关键区域必须指定起始时间"));
    }
    if input
        .end_ts
        .as_deref()
        .is_some_and(|end| end < input.start_ts.as_str())
    {
        return Err(anyhow!("关键区域结束时间不能早于起始时间"));
    }
    if !matches!(
        input.role_override.as_str(),
        "auto" | "support" | "resistance"
    ) {
        return Err(anyhow!("关键区域角色只能是自动识别、支撑或压力"));
    }
    if input.zone_low.is_nan()
        || input.zone_high.is_nan()
        || input.zone_low == input.zone_high
        || !input.zone_low.is_finite()
        || !input.zone_high.is_finite()
    {
        return Err(anyhow!("关键区域必须具有有效厚度"));
    }
    Ok(())
}

fn round_manual_price(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn parse_local_ts(value: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M"))
        .ok()
}

fn preclose_horizon_covered(bars: &[klines::Model], horizon_end: NaiveDateTime) -> bool {
    bars.last()
        .and_then(|bar| parse_local_ts(&bar.ts))
        .map(|ts| ts >= horizon_end)
        .unwrap_or(false)
}

fn bar_ts(bar: &Bar) -> String {
    bar.dt.to_bar_ts()
}

fn scan_bar_fingerprint(bar: &Bar) -> String {
    format!(
        "{:016x}:{:016x}:{:016x}:{:016x}:{:016x}:{:016x}",
        bar.open.to_bits(),
        bar.high.to_bits(),
        bar.low.to_bits(),
        bar.close.to_bits(),
        bar.volume.to_bits(),
        bar.hold.to_bits(),
    )
}

/// The cursor is committed only after every candidate and event lifecycle update
/// has succeeded. A crash before this write replays the uncommitted suffix.
#[derive(Debug, Serialize, Deserialize)]
struct R3ScanCursor {
    last_bar_end: String,
    history_hash: String,
    event_key_hash: String,
}

/// A full-prefix fingerprint protects against historical backfills, corrected
/// OHLCV, rollover changes and tick-size edits. Hashing is O(N), unlike the
/// old O(N²) prefix-by-prefix warning replay.
fn r3_history_fingerprint(bars: &[Bar], tick: f64) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"N-Trend/R3/forward-cursor-v1");
    hash.update(&tick.to_bits().to_le_bytes());
    for bar in bars {
        hash.update(bar.dt.to_bar_ts().as_bytes());
        for value in [bar.open, bar.high, bar.low, bar.close, bar.volume, bar.hold] {
            hash.update(&value.to_bits().to_le_bytes());
        }
        hash.update(&[u8::from(bar.rollover)]);
    }
    hash.finalize().to_hex().to_string()
}

/// A deleted/reinserted historical event must invalidate the candidate cursor.
/// Lifecycle transitions do not affect this hash (only stable warning identity).
fn r3_event_key_fingerprint(events: &[pattern_events::Model]) -> String {
    let mut keys: Vec<_> = events
        .iter()
        .map(|e| (e.direction.as_str(), e.warning_ts.as_str()))
        .collect();
    keys.sort_unstable();
    let mut hash = blake3::Hasher::new();
    for (dir, ts) in keys {
        hash.update(dir.as_bytes());
        hash.update(&[0]);
        hash.update(ts.as_bytes());
        hash.update(&[0]);
    }
    hash.finalize().to_hex().to_string()
}

/// Reuse the cursor only if the entire previously scanned prefix still matches.
/// The returned index is an inclusive warning-bar start, not a K-line LIMIT.
fn r3_scan_start_index(
    bars: &[Bar],
    old: Option<&R3ScanCursor>,
    tick: f64,
    events_hash: &str,
) -> usize {
    let Some(old) = old else {
        return 0;
    };
    let Some(history) = ClosedHistory::through_ts(bars, &old.last_bar_end) else {
        return 0;
    };
    if old.event_key_hash == events_hash
        && r3_history_fingerprint(history.bars(), tick) == old.history_hash
    {
        history.bars().len()
    } else {
        0
    }
}

#[cfg(test)]
mod r3_cursor_tests {
    use super::*;
    use crate::analyze::model::DT;

    #[test]
    fn r3_cursor_reuses_append_only_history_but_invalidates_revisions() {
        let bars: Vec<Bar> = (0..25)
            .map(|i| Bar {
                dt: DT {
                    year: 2026,
                    month: 11,
                    day: 4,
                    hour: 9 + i / 4,
                    minute: (i % 4) * 15,
                },
                open: 100.0 + i as f64,
                high: 102.0 + i as f64,
                low: 99.0 + i as f64,
                close: 101.0 + i as f64,
                volume: 10.0,
                hold: 100.0,
                rollover: false,
            })
            .collect();
        let cursor = R3ScanCursor {
            last_bar_end: bars[19].dt.to_bar_ts(),
            history_hash: r3_history_fingerprint(&bars[..20], 1.0),
            event_key_hash: "unchanged".to_string(),
        };
        assert_eq!(
            r3_scan_start_index(&bars, Some(&cursor), 1.0, "unchanged"),
            20
        );
        assert_eq!(
            r3_scan_start_index(&bars, Some(&cursor), 1.0, "deleted_event"),
            0
        );
        assert_eq!(
            r3_scan_start_index(&bars[..20], Some(&cursor), 1.0, "unchanged"),
            20
        );
        assert_eq!(r3_scan_start_index(&bars, None, 1.0, "unchanged"), 0);
        assert_eq!(
            r3_scan_start_index(&bars, Some(&cursor), 0.5, "unchanged"),
            0
        );
        let mut corrected = bars.clone();
        corrected[3].low -= 1.0;
        assert_eq!(
            r3_scan_start_index(&corrected, Some(&cursor), 1.0, "unchanged"),
            0
        );
        corrected = bars.clone();
        corrected[3].rollover = true;
        assert_eq!(
            r3_scan_start_index(&corrected, Some(&cursor), 1.0, "unchanged"),
            0
        );
        corrected = bars.clone();
        corrected.remove(5);
        assert_eq!(
            r3_scan_start_index(&corrected, Some(&cursor), 1.0, "unchanged"),
            0
        );
    }
}

fn provisional_5m_bucket_ts(now: NaiveDateTime) -> NaiveDateTime {
    let elapsed = now.hour() * 60 + now.minute();
    // 原始5m时间戳是桶末语义：14:57~14:59仍属于14:55这根未收盘5m，
    // 它聚合后才会形成15:00收盘的临时15m，而不是误放进15:15桶。
    let end_minute = (elapsed / 5) * 5;
    now.date().and_hms_opt(0, 0, 0).expect("valid midnight")
        + ChronoDuration::minutes(end_minute as i64)
}

fn preclose_candidate_model(
    symbol: &str,
    bars: &[Bar],
    candidate: &event::WarningCandidate,
    session_close_ts: &str,
    reference_price: f64,
    provisional_fingerprint: &str,
    timestamp: &str,
) -> preclose_candidates::Model {
    let direction = if candidate.direction == Dir::Up {
        "up"
    } else {
        "down"
    };
    let warning_ts = bar_ts(&bars[candidate.warning_index]);
    let (s0_price, s1_price, s2_price) = pattern_endpoint_prices(bars, candidate);
    let entry_score_dims = serde_json::json!({
        "dim_a": candidate.dim_a,
        "dim_b": candidate.dim_b,
        "dim_warning": candidate.dim_warning,
        "trend_state": candidate.trend_state,
        "trend_bonus": candidate.trend_bonus,
        "event_logic_version": EVENT_LOGIC_VERSION,
        "pattern_version": crate::v2::PATTERN_LOGIC_VERSION,
        "execution_version": crate::v2::EXECUTION_VERSION,
        "feature_schema_version": crate::v2::FEATURE_SCHEMA_VERSION,
        "prediction_contract": crate::v3::CONTRACT,
    })
    .to_string();
    preclose_candidates::Model {
        id: 0,
        symbol: symbol.to_string(),
        direction: direction.to_string(),
        level: candidate.level.to_string(),
        grade: candidate.grade.clone(),
        warning_ts,
        session_close_ts: session_close_ts.to_string(),
        emitted_at: timestamp.to_string(),
        last_seen_at: timestamp.to_string(),
        reference_price,
        entry_score: candidate.entry_score,
        entry_score_dims,
        warning_kind: candidate.warning_kind.to_string(),
        s0_ts: bar_ts(&bars[candidate.s0_index]),
        s0_price,
        s1_ts: bar_ts(&bars[candidate.s1_index]),
        s1_price,
        s2_ts: bar_ts(&bars[candidate.s2_index]),
        s2_price,
        a_move: candidate.a_move,
        b_move: candidate.b_move,
        a_bars: candidate.a_bars as i64,
        b_bars: candidate.b_bars as i64,
        retracement: candidate.retracement,
        entry: candidate.entry,
        stop: candidate.stop,
        target: candidate.target,
        risk: candidate.risk,
        rr: candidate.rr,
        provisional_fingerprint: provisional_fingerprint.to_string(),
        state: "provisional".to_string(),
        parent_event_id: None,
        invalid_reason: None,
        created_at: timestamp.to_string(),
        updated_at: timestamp.to_string(),
    }
}

fn preclose_candidate_active_model(
    row: preclose_candidates::Model,
) -> preclose_candidates::ActiveModel {
    preclose_candidates::ActiveModel {
        id: NotSet,
        symbol: Set(row.symbol),
        direction: Set(row.direction),
        level: Set(row.level),
        grade: Set(row.grade),
        warning_ts: Set(row.warning_ts),
        session_close_ts: Set(row.session_close_ts),
        emitted_at: Set(row.emitted_at),
        last_seen_at: Set(row.last_seen_at),
        reference_price: Set(row.reference_price),
        entry_score: Set(row.entry_score),
        entry_score_dims: Set(row.entry_score_dims),
        warning_kind: Set(row.warning_kind),
        s0_ts: Set(row.s0_ts),
        s0_price: Set(row.s0_price),
        s1_ts: Set(row.s1_ts),
        s1_price: Set(row.s1_price),
        s2_ts: Set(row.s2_ts),
        s2_price: Set(row.s2_price),
        a_move: Set(row.a_move),
        b_move: Set(row.b_move),
        a_bars: Set(row.a_bars),
        b_bars: Set(row.b_bars),
        retracement: Set(row.retracement),
        entry: Set(row.entry),
        stop: Set(row.stop),
        target: Set(row.target),
        risk: Set(row.risk),
        rr: Set(row.rr),
        provisional_fingerprint: Set(row.provisional_fingerprint),
        state: Set(row.state),
        parent_event_id: Set(row.parent_event_id),
        invalid_reason: Set(row.invalid_reason),
        created_at: Set(row.created_at),
        updated_at: Set(row.updated_at),
    }
}

fn event_dir(e: &pattern_events::Model) -> Dir {
    if e.direction == "down" {
        Dir::Down
    } else {
        Dir::Up
    }
}

fn populate_trigger_features(e: &mut pattern_events::Model, bars: &[Bar]) -> bool {
    let mut changed = false;
    if e.trigger_volume_ratio.is_some() && e.overshoot_r.is_some() {
        return false;
    }
    let target_ts = e.trigger_bar_ts.as_deref().or(e.trigger_ts.as_deref());
    let Some(target_ts) = target_ts else {
        return false;
    };
    let prefix = if target_ts.len() >= 16 {
        &target_ts[..16]
    } else {
        target_ts
    };
    let tc = bars
        .iter()
        .position(|b| bar_ts(b).starts_with(prefix) || target_ts.starts_with(&bar_ts(b)))
        .or_else(|| {
            bars.iter().position(|b| {
                bar_ts(b).as_str() >= target_ts && bar_ts(b).as_str() > e.warning_ts.as_str()
            })
        });
    if let Some(tc) = tc {
        if e.trigger_bar_ts.is_none() {
            e.trigger_bar_ts = Some(bar_ts(&bars[tc]));
            changed = true;
        }
        if e.trigger_volume_ratio.is_none() {
            if let Some(vr) = outcome::vol_ratio_at(bars, tc) {
                e.trigger_volume_ratio = Some(vr);
                changed = true;
            }
        }
        if e.overshoot_r.is_none() && e.risk > 0.0 {
            let overshoot = match event_dir(e) {
                Dir::Up => (bars[tc].high - e.entry) / e.risk,
                Dir::Down => (e.entry - bars[tc].low) / e.risk,
            };
            e.overshoot_r = Some(overshoot.max(0.0));
            changed = true;
        }
    }
    changed
}

/// Convert the closed 15m series just once for all events in the same symbol scan.
/// The original V3 evaluator and its input resolution remain unchanged.
struct PreparedEventReplay {
    raw: Vec<Kline>,
    roll: Vec<rollover::RolloverRecord>,
}

impl PreparedEventReplay {
    fn new(symbol: &str, bars: &[Bar]) -> Self {
        let raw = bars
            .iter()
            .map(|b| Kline {
                datetime: b.dt.to_bar_ts(),
                open: b.open,
                high: b.high,
                low: b.low,
                close: b.close,
                volume: b.volume,
                hold: b.hold,
            })
            .collect();
        let roll = bars
            .iter()
            .filter(|b| b.rollover)
            .map(|b| rollover::RolloverRecord {
                symbol: symbol.to_string(),
                ts: b.dt.to_bar_ts(),
                from_contract: String::new(),
                to_contract: String::new(),
                confirmed: true,
            })
            .collect();
        Self { raw, roll }
    }
}

fn advance_triggered(
    e: &mut pattern_events::Model,
    bars: &[Bar],
    w: usize,
    prepared: Option<&PreparedEventReplay>,
) -> bool {
    let before = e.clone();
    let mut ev = crate::v2::replay::ReplayEvent {
        symbol: e.symbol.clone(),
        direction: e.direction.clone(),
        warning_ts: e.warning_ts.clone(),
        entry: e.entry,
        stop: e.stop,
        target: e.target,
        risk: e.risk,
        tick_size: {
            let warning_price = if e.direction == "up" {
                bars[w].high
            } else {
                bars[w].low
            };
            let tick = (e.entry - warning_price).abs();
            if tick > 0.0 {
                tick
            } else {
                1.0
            }
        },
        ..Default::default()
    };
    ev.setup_features.setup_quality = e.entry_score;
    // This adapter has only 15m bars. It is deliberately more conservative than the raw5m research runner.
    // Non-scan callers still prepare their own inputs; the hot scan path reuses one copy.
    let owned = prepared
        .is_none()
        .then(|| PreparedEventReplay::new(&e.symbol, bars));
    let replay = prepared
        .or(owned.as_ref())
        .expect("replay inputs available");
    let result = crate::v3::replay::evaluate_at_resolution(
        &ev,
        &replay.raw,
        &replay.roll,
        false,
        1.,
        &crate::trader::ExecutionConfig::default(),
        15,
    );
    if let Some(ts) = &result.entry_ts {
        e.trigger_ts = e.trigger_ts.clone().or_else(|| Some(ts.clone()));
        e.trigger_bar_ts = Some(ts.clone());
        e.trigger_price = result.fill;
    }
    populate_trigger_features(e, bars);
    e.exit_ts = result.exit_ts.clone();
    e.exit_reason = result
        .exit_reason
        .clone()
        .or_else(|| Some(result.status.clone()));
    e.exit_price = result.final_price;
    e.mfe_r = Some(result.mfe_r);
    e.mae_r = Some(result.mae_r);
    if result.status == "closed" {
        // An unpriced gross result is never a net win/loss training label.
        e.state = "unpriced".into();
        e.r_multiple = None;
        e.outcome = None;
        let mut dims: serde_json::Value =
            serde_json::from_str(&e.entry_score_dims).unwrap_or_else(|_| serde_json::json!({}));
        dims["evaluation"] = serde_json::to_value(&result).unwrap();
        dims["cost_version"] = serde_json::json!("unpriced");
        e.entry_score_dims = dims.to_string();
    } else if matches!(
        result.status.as_str(),
        "ambiguous" | "missing_data" | "rollover" | "invalidated" | "unfilled" | "filtered"
    ) {
        e.state = result.status;
        e.outcome = None;
        e.r_multiple = None;
        if matches!(
            e.state.as_str(),
            "filtered" | "unfilled" | "invalidated" | "expired"
        ) {
            e.trigger_ts = None;
            e.trigger_price = None;
        }
    }
    // Record which closed bar the V3 state was evaluated against. A second
    // scheduler invocation on the identical history can now skip this replay.
    e.last_advance_ts = bars.last().map(bar_ts);
    // updated_at is metadata, not a business-field change. Never force a SQL
    // UPDATE just because another wall-clock second has elapsed.
    *e != before
}

pub(crate) fn advance_event_model(e: &mut pattern_events::Model, bars: &[Bar]) -> bool {
    let Some(w) = bars.iter().position(|b| bar_ts(b) == e.warning_ts) else {
        return false;
    };
    advance_event_model_indexed(e, bars, w, None)
}

fn advance_event_model_indexed(
    e: &mut pattern_events::Model,
    bars: &[Bar],
    w: usize,
    prepared: Option<&PreparedEventReplay>,
) -> bool {
    let mut changed = false;

    if e.state == "pending" {
        let scan_end = (w + 1 + outcome::PENDING_BARS).min(bars.len());
        let mut triggered = false;
        for j in w + 1..scan_end {
            if bars[j].rollover {
                e.state = "expired".to_string();
                e.outcome = Some("rollover".to_string());
                e.exit_reason = Some("rollover".to_string());
                e.exit_ts = Some(bar_ts(&bars[j]));
                e.last_advance_ts = Some(bar_ts(&bars[j]));
                changed = true;
                break;
            }
            let hit = match event_dir(e) {
                Dir::Up => bars[j].high >= e.entry,
                Dir::Down => bars[j].low <= e.entry,
            };
            if hit {
                e.state = "triggered".to_string();
                triggered = true;
                changed = true;
                break;
            }
            let stop_hit = match event_dir(e) {
                Dir::Up => bars[j].low <= e.stop,
                Dir::Down => bars[j].high >= e.stop,
            };
            if stop_hit {
                e.state = "expired".to_string();
                e.outcome = Some("no_trigger".to_string());
                e.exit_reason = Some("no_trigger".to_string());
                e.exit_ts = Some(bar_ts(&bars[j]));
                e.last_advance_ts = Some(bar_ts(&bars[j]));
                changed = true;
                break;
            }
        }
        if !changed && bars.len() > w + outcome::PENDING_BARS {
            e.state = "expired".to_string();
            e.outcome = Some("no_trigger".to_string());
            e.exit_reason = Some("no_trigger".to_string());
            e.last_advance_ts = Some(bar_ts(bars.last().expect("bars 非空")));
            changed = true;
        }
        if triggered && e.state == "triggered" {
            changed = advance_triggered(e, bars, w, prepared) || changed;
        }
    } else if e.state == "triggered" && advance_triggered(e, bars, w, prepared) {
        changed = true;
    } else if populate_trigger_features(e, bars) {
        changed = true;
    }

    if changed {
        e.updated_at = now_ts();
    }
    changed
}

const EVENT_WRITE_ATTEMPTS: usize = 3;

async fn reload_same_event(
    db: &DatabaseConnection,
    previous: &pattern_events::Model,
) -> Result<Option<pattern_events::Model>> {
    Ok(repo::pattern_event_by_id(db, previous.id)
        .await?
        .filter(|row| {
            row.symbol == previous.symbol
                && row.direction == previous.direction
                && row.warning_ts == previous.warning_ts
                && row.created_at == previous.created_at
        }))
}

struct EventReplayWrite {
    event: pattern_events::Model,
    changed: bool,
    was_triggered: bool,
    had_trigger_bar: bool,
}

async fn persist_event_replay(
    db: &DatabaseConnection,
    mut previous: pattern_events::Model,
    mut advance: impl FnMut(&mut pattern_events::Model) -> bool,
) -> Result<Option<EventReplayWrite>> {
    for _ in 0..EVENT_WRITE_ATTEMPTS {
        let mut event = previous.clone();
        let changed = advance(&mut event);
        if !changed || repo::update_pattern_event_if_current(db, &previous, event.clone()).await? {
            return Ok(Some(EventReplayWrite {
                event,
                changed,
                was_triggered: previous.trigger_ts.is_some(),
                had_trigger_bar: previous.trigger_bar_ts.is_some(),
            }));
        }
        let Some(current) = reload_same_event(db, &previous).await? else {
            return Ok(None);
        };
        previous = current;
    }
    Err(anyhow!("信号 {} 持续变化，扫描推进将重试", previous.id))
}

fn pending_event_crossed(event: &pattern_events::Model, latest: f64) -> bool {
    event.state == "pending"
        && event.trigger_ts.is_none()
        && match event_dir(event) {
            Dir::Down => latest < event.entry,
            Dir::Up => latest > event.entry,
        }
}

fn quote_event_is_expired(row: &pattern_events::Model, bars: Option<&[Bar]>) -> bool {
    let Some(bars) = bars else {
        let now = chrono::Utc::now().naive_utc() + ChronoDuration::hours(8);
        return parse_local_ts(&row.warning_ts)
            .is_some_and(|warning| (now - warning).num_hours() > 48);
    };
    let Some(warning) = bars.iter().position(|bar| bar_ts(bar) == row.warning_ts) else {
        return true;
    };
    if bars.len() > warning + outcome::PENDING_BARS {
        return true;
    }
    let stop = (warning + 1 + outcome::PENDING_BARS).min(bars.len());
    bars[warning + 1..stop].iter().any(|bar| {
        bar.rollover
            || match event_dir(row) {
                Dir::Up => bar.low <= row.stop,
                Dir::Down => bar.high >= row.stop,
            }
    })
}

/// 单个品种的行情快照（最新价 + 相对上一交易日的涨跌幅）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct MarketSnapshot {
    pub code: String,
    pub latest: Option<f64>,
    pub change_pct: Option<f64>,
}

/// Kline chart data: same fields as the klines table plus a rollover marker.
#[derive(Debug, Clone, Serialize)]
pub struct KlineDto {
    pub symbol: String,
    pub timeframe: String,
    pub ts: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub hold: f64,
    pub source: String,
    /// true when this bar is the first bar after a continuous-contract rollover
    pub rollover: bool,
}

impl From<KlineDto> for n_protocol::dto::KlineDto {
    fn from(kline: KlineDto) -> Self {
        Self {
            symbol: kline.symbol,
            timeframe: kline.timeframe,
            ts: kline.ts,
            open: kline.open,
            high: kline.high,
            low: kline.low,
            close: kline.close,
            volume: kline.volume,
            hold: kline.hold,
            source: kline.source,
            rollover: kline.rollover,
        }
    }
}

/// 图表专用数据响应。临时新浪数据只通过该响应返回，不进入正式行情管道。
#[derive(Debug, Clone, Serialize)]
pub struct ChartKlineResponse {
    pub rows: Vec<KlineDto>,
    pub series_revision: Option<i64>,
    /// tqsdk / sina_consistent / sina_mismatch / sina_unverified / tqsdk_recovery_pending
    pub status: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_bar: Option<KlineDto>,
}

pub struct ChartClosure {
    symbol: String,
    previous_revision: i64,
    series_revision: i64,
    previous_end: Option<String>,
    end: String,
}

#[derive(Debug, Clone)]
struct ChartFallbackCache {
    bars_5m: Vec<Kline>,
    status: String,
    message: String,
    fetched_at: Instant,
}

/// 60m 长期趋势线的一个数据点：MA20 值及其多空方向。
#[derive(Debug, Clone, Serialize)]
pub struct TrendPointDto {
    pub ts: String,
    pub value: f64,
    /// up = 线上且线上移；down = 线下且线下移；neutral = 其余震荡
    pub direction: String,
}

/// 入场价触发命中：最新价已触及某形态入场点（做空=跌破，做多=突破）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct EntryTriggerHit {
    pub event_id: i64,
    pub symbol: String,
    pub name: String,
    pub direction: String,
    pub level: String,
    pub grade: String,
    pub entry: f64,
    pub latest: f64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ManualLevelInput {
    pub symbol: String,
    pub timeframe: String,
    pub name: String,
    pub start_ts: String,
    pub end_ts: Option<String>,
    pub zone_low: f64,
    pub zone_high: f64,
    pub role_override: String,
    pub monitor_enabled: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ManualLevelAlert {
    pub level_id: i64,
    pub symbol: String,
    pub timeframe: String,
    pub name: String,
    pub event_type: String,
    pub role: String,
    pub role_confidence: f64,
    pub bar_ts: Option<String>,
    pub price: Option<f64>,
    pub reason: String,
    pub phase: String,
    pub volume_ratio: Option<f64>,
}

/// 收盘前预检测状态变更。payload 直接使用独立表模型，前端可按 state 渲染。
#[derive(Debug, Clone, Serialize)]
pub struct PrecloseSignalUpdate {
    pub signal: preclose_signals::Model,
}

/// 计算综合新浪接口限流参数：综合历史K线抓取与实时行情轮询的最小间隔和分钟预算。
pub fn coordinator_limits_from_config(config: &Config) -> (u64, usize) {
    let interval_ms = config
        .fetch
        .request_interval_ms
        .min(config.quote.request_interval_ms)
        .clamp(50, 1000);
    let budget = (config.fetch.minutely_budget + config.quote.minutely_budget + 60).max(120);
    (interval_ms, budget)
}

pub struct Services {
    pub db: DatabaseConnection,
    chart_db: DatabaseConnection,
    /// 全局共享新浪客户端句柄（接入统一 SinaRequestCoordinator 与全局 RateLimiter）。
    client: SinaClient,
    /// 统一双轨制数据源（天勤主力 + 新浪备选）。
    pub data_source: Arc<HybridDataSource>,
    config: Arc<RwLock<Config>>,
    /// 配置文件路径（保存配置用）
    config_path: std::path::PathBuf,
    /// R5a: quotes and entry detection share two revision-aware memory snapshots.
    market_cache: market_cache::MarketCache,
    analysis_history: market_cache::AnalysisHistory<Bar, history_reads::BarHistoryStamp>,
    raw_history:
        market_cache::AnalysisHistory<Kline, crate::storage::cache_revisions::SeriesRevision>,
    chart_history: market_cache::AnalysisHistory<KlineDto, history_reads::BarHistoryStamp>,
    history_reads: tokio::sync::Semaphore,
    /// 已发过入场价提醒的形态（symbol+direction+level+entry），避免重复通知
    entry_notified: RwLock<HashSet<(String, String, String, u64)>>,
    /// 收盘前检测节流：复用3秒行情快照，但最多每10秒扫描一次候选事件。
    preclose_last_tick: Mutex<Option<Instant>>,
    /// 临时未收盘扫描节流：不写入正式事件，最多每10秒推演一次。
    preclose_candidate_last_tick: Mutex<Option<Instant>>,
    /// 本次进程内已完成整段深度回填的品种，避免每轮都拉几百根再去重
    deep_backfilled: RwLock<HashSet<String>>,
    /// 下一根开始后已提交的天勤闭合事件，绑定数据库历史版本。
    tq_refresh_closures: RwLock<HashMap<String, (String, i64)>>,
    /// 月合约 5m K 线缓存：同一品种换月确认短时间不重复抓取
    month_kline_cache: RwLock<HashMap<String, (Instant, usize, Vec<Kline>)>>,
    /// 图表临时新浪数据缓存；只存在内存，不进入 RawPipeline。
    chart_fallback_cache: Arc<Mutex<HashMap<String, ChartFallbackCache>>>,
    chart_recovery: chart_recovery::ChartRecovery,
    /// 串行化扫描：手动扫描与定时扫描不会同时跑，避免同一预警K线重复入库。
    scan_lock: RwLock<()>,
    /// 串行化全量行情刷新与扫描，避免启动刷新尚未完成时扫描读取半批新、半批旧数据。
    data_cycle_lock: Mutex<()>,
    /// 统一原子化行情写入与派生管道（Issue 02）。
    pub pipeline: RawPipeline,
    /// 活跃单K（上影锤/下影锤）形态缓存
    pub active_single_bars: Arc<RwLock<HashMap<String, crate::analyze::model::SingleBarAlert>>>,
    /// 最近一次单K形态全量检测时间，避免冷启动空结果时频繁重扫全量K线
    last_single_bar_detect: Arc<RwLock<Option<std::time::Instant>>>,
    /// 仅供图表读取的后台实时快照，不进入正式库和策略。
    pub live_chart: Arc<live_chart::LiveChartCache>,
    review_score_cache: RwLock<HashMap<String, n_protocol::quality::ReviewScoreDto>>,
}

fn log_chart_sql(trace_id: Option<&str>, started: Instant, rows: usize) {
    if let Some(trace_id) = trace_id {
        tracing::info!(
            trace_id,
            sql_ms = started.elapsed().as_millis(),
            rows,
            "K线历史查询执行完成"
        );
    }
}

impl Services {
    pub fn with_chart_reader(mut self, db: DatabaseConnection) -> Self {
        self.chart_db = db;
        self
    }

    pub fn chart_reader(&self) -> &DatabaseConnection {
        &self.chart_db
    }

    pub async fn new(
        db: DatabaseConnection,
        config: Config,
        config_path: std::path::PathBuf,
    ) -> Result<Self> {
        let (interval_ms, budget) = coordinator_limits_from_config(&config);
        let client = SinaClient::global();
        client.update_limits(interval_ms, budget).await;

        let config_arc = Arc::new(RwLock::new(config));
        let tq_port = config_arc.read().await.data_source.bridge_port;
        let tq_client = TqBridgeClient::with_port(tq_port);
        let data_source = Arc::new(HybridDataSource::new(
            tq_client,
            client.clone(),
            config_arc.clone(),
        ));
        let cal_path = config_path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("trading_calendar.json");
        if cal_path.exists() {
            if let Err(e) = crate::session::SessionCalendar::load_trading_calendar_file(&cal_path) {
                tracing::warn!("加载本地交易日历缓存失败: {e:#}");
            } else {
                tracing::info!("📅 已加载本地法定交易日历缓存: {}", cal_path.display());
            }
        }

        // 白屏修复：Sidecar 30秒探测不再阻塞 Services::new / 窗口首绘，改为后台异步拉起
        {
            let ds_cfg = config_arc.read().await.data_source.clone();
            let wants_tq_initial = ds_cfg.primary_source == "tqsdk";
            if !wants_tq_initial {
                let ds2 = data_source.clone();
                tokio::spawn(async move {
                    ds2.mark_tq_unavailable("天勤主力数据源未启用，当前使用新浪数据源", false)
                        .await;
                });
            } else {
                let ds_for_spawn = data_source.clone();
                let ds_for_mark = data_source.clone();
                let cal_path_for_spawn = cal_path.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let sidecar_started = match SidecarManager::start(&ds_cfg).await {
                        Ok(()) => true,
                        Err(e) => {
                            tracing::warn!("天勤桥接服务启动异常，将使用备用数据源: {e:#}");
                            ds_for_spawn
                                .mark_tq_unavailable(
                                    &format!(
                                        "天勤桥接服务启动失败（{e:#}），当前使用新浪备用数据源"
                                    ),
                                    true,
                                )
                                .await;
                            false
                        }
                    };
                    if sidecar_started {
                        if !ds_for_spawn
                            .probe_and_activate("天勤桥接服务启动并通过健康检查", true)
                            .await
                        {
                            tracing::warn!("天勤桥接服务未通过健康检查，当前使用新浪备用数据源");
                        } else {
                            tracing::info!("✅ 天勤桥接服务后台就绪，已切回主力天勤数据源");
                            let cal_path_clone = cal_path_for_spawn.clone();
                            match ds_for_spawn.fetch_trading_calendar(None, None).await {
                                Ok(days) => {
                                    crate::session::SessionCalendar::update_trading_calendar(&days);
                                    let _ =
                                        crate::session::SessionCalendar::save_trading_calendar_file(
                                            &cal_path_clone,
                                        );
                                    tracing::info!(
                                        "📅 成功同步并持久化天勤法定交易日历 ({}天)",
                                        days.len()
                                    );
                                }
                                Err(err) => {
                                    tracing::warn!("同步天勤法定交易日历失败: {err:#}");
                                }
                            }
                        }
                    }
                });
                ds_for_mark
                    .mark_tq_unavailable("天勤桥接服务后台启动中，暂用新浪数据源", false)
                    .await;
            }
        }

        let pipeline = RawPipeline::new(db.clone(), SymbolLocks::new());
        Ok(Self {
            chart_db: db.clone(),
            db,
            client,
            data_source,
            config: config_arc,
            config_path,
            market_cache: market_cache::MarketCache::default(),
            analysis_history: market_cache::AnalysisHistory::default(),
            raw_history: market_cache::AnalysisHistory::default(),
            chart_history: market_cache::AnalysisHistory::default(),
            history_reads: tokio::sync::Semaphore::new(2),
            entry_notified: RwLock::new(HashSet::new()),
            preclose_last_tick: Mutex::new(None),
            preclose_candidate_last_tick: Mutex::new(None),
            deep_backfilled: RwLock::new(HashSet::new()),
            tq_refresh_closures: RwLock::new(HashMap::new()),
            month_kline_cache: RwLock::new(HashMap::new()),
            chart_fallback_cache: Arc::default(),
            chart_recovery: chart_recovery::ChartRecovery::default(),
            scan_lock: RwLock::new(()),
            data_cycle_lock: Mutex::new(()),
            pipeline,
            active_single_bars: Arc::new(RwLock::new(HashMap::new())),
            last_single_bar_detect: Arc::new(RwLock::new(None)),
            live_chart: Arc::new(live_chart::LiveChartCache::default()),
            review_score_cache: RwLock::new(HashMap::new()),
        })
    }

    /// 获取全局共享客户端句柄的轻量克隆。
    pub fn client(&self) -> SinaClient {
        self.client.clone()
    }

    /// 获取统一双轨制数据源句柄。
    pub fn data_source(&self) -> Arc<HybridDataSource> {
        self.data_source.clone()
    }

    pub async fn config(&self) -> Config {
        self.config.read().await.clone()
    }

    /// 同步并持久化法定交易日历。
    pub async fn sync_trading_calendar(&self) -> Result<()> {
        let cal_path = self
            .config_path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("trading_calendar.json");
        let days = self.data_source.fetch_trading_calendar(None, None).await?;
        crate::session::SessionCalendar::update_trading_calendar(&days);
        let _ = crate::session::SessionCalendar::save_trading_calendar_file(&cal_path);
        tracing::info!("📅 成功同步并持久化天勤法定交易日历 ({}天)", days.len());
        Ok(())
    }

    /// 应用新配置：平滑更新全局限速器时隙与预算，写 JSON 文件，更新内存。
    pub async fn apply_config(&self, c: Config) -> Result<Config> {
        let (interval_ms, budget) = coordinator_limits_from_config(&c);
        self.client.update_limits(interval_ms, budget).await;

        let old_ds = self.config.read().await.data_source.clone();
        let ds_changed = old_ds.bridge_port != c.data_source.bridge_port
            || old_ds.tq_account != c.data_source.tq_account
            || old_ds.tq_password != c.data_source.tq_password
            || old_ds.auto_spawn_bridge != c.data_source.auto_spawn_bridge
            || old_ds.python_path != c.data_source.python_path
            || old_ds.primary_source != c.data_source.primary_source;

        // 1. 立即持久化落盘并更新内存配置
        c.save(&self.config_path)?;
        *self.config.write().await = c.clone();

        // 2. 应用数据源配置。进程启动成功不代表服务可用，必须通过真实健康探测。
        if ds_changed {
            tracing::info!("🔄 数据源配置发生变更，正在后台平滑更新服务与客户端连接...");
            self.data_source
                .update_bridge_port(c.data_source.bridge_port)
                .await;
        }

        if c.data_source.primary_source != "tqsdk" {
            SidecarManager::stop();
            self.data_source
                .mark_tq_unavailable("已切换为新浪主力数据源", false)
                .await;
        } else if c.data_source.tq_account.trim().is_empty() || c.data_source.tq_password.is_empty()
        {
            SidecarManager::stop();
            self.data_source
                .mark_tq_unavailable("天勤账号或密码未配置，当前使用新浪备用数据源", true)
                .await;
            tracing::warn!("⚠️ 快期/天勤账号或密码未配置，系统将暂时使用新浪备用数据源");
        } else {
            let start_result = if ds_changed && c.data_source.auto_spawn_bridge {
                SidecarManager::restart(&c.data_source).await
            } else {
                if ds_changed && !c.data_source.auto_spawn_bridge {
                    // 关闭自动拉起时只停止本程序拥有的子进程，随后仍允许探测外部手工桥接。
                    SidecarManager::stop();
                }
                SidecarManager::start(&c.data_source).await
            };

            match start_result {
                Ok(()) => {
                    if self
                        .data_source
                        .probe_and_activate("天勤账号配置已更新，已自动连接主力天勤数据源", true)
                        .await
                    {
                        tracing::info!("✅ 天勤桥接服务健康检查通过，已切回主力数据源");
                    } else {
                        tracing::warn!(
                            "天勤桥接进程已处理，但健康检查失败，继续使用新浪备用数据源"
                        );
                    }
                }
                Err(e) => {
                    self.data_source
                        .mark_tq_unavailable(
                            &format!("天勤桥接服务启动失败（{e:#}），当前使用新浪备用数据源"),
                            true,
                        )
                        .await;
                    tracing::warn!("Sidecar 启动/重启异常，继续使用新浪备用数据源: {e:#}");
                }
            }
        }

        Ok(self.config().await)
    }

    /// 记录上次打开的分组 tab：仅更新 UI 配置并落盘，不重建限速器。
    pub async fn set_last_group(&self, group_id: Option<i64>) -> Result<()> {
        let mut c = self.config.write().await;
        c.ui.last_group_id = group_id;
        c.save(&self.config_path)
    }

    /// 每次行情轮询后对比最新价与形态入场点：做空最新价跌破入场点、做多最新价突破入场点
    /// 即视为命中；同一形态只通知一次（跨轮询、跨扫描都不重复）。
    /// 应用内、系统和邮件触发通知都关闭时不检测。
    pub async fn entry_trigger_hits(
        &self,
        snapshots: &[MarketSnapshot],
    ) -> Result<Vec<EntryTriggerHit>> {
        let cfg = self.config().await;
        let email_trigger_enabled = cfg.email.enabled && cfg.email.sendable();
        if !cfg.notify.in_app_entry_trigger
            && !cfg.notify.system_entry_trigger
            && !email_trigger_enabled
        {
            return Ok(Vec::new());
        }
        let min_score = cfg.notify.new_pattern_min_score;
        // No SQLite read on ordinary price ticks. New local signals invalidate
        // synchronously; an occasional revision probe catches external writers.
        let rows = self.market_cache.pending(&self.db).await?;
        let symbols = self.market_cache.symbols(&self.db).await?;
        let name_by_code: HashMap<String, String> = symbols
            .iter()
            .map(|s| (s.code.clone(), s.name.clone()))
            .collect();
        let by_code: HashMap<&str, f64> = snapshots
            .iter()
            .filter_map(|s| s.latest.map(|v| (s.code.as_str(), v)))
            .collect();
        let mut bars_by_symbol: HashMap<String, Option<Vec<Bar>>> = HashMap::new();
        let mut hits = Vec::new();
        for row in rows.iter() {
            let Some(latest) = by_code.get(row.symbol.as_str()).copied() else {
                continue;
            };
            if !pending_event_crossed(row, latest) {
                continue;
            }

            if !bars_by_symbol.contains_key(&row.symbol) {
                let bars = match self.bars_for(&row.symbol, "15m").await {
                    Ok(bars) => Some(bars),
                    Err(e) => {
                        tracing::warn!("实时触发读取15m K线失败 {} {}: {e}", row.symbol, row.id);
                        None
                    }
                };
                bars_by_symbol.insert(row.symbol.clone(), bars);
            }
            let bars = bars_by_symbol.get(&row.symbol).and_then(Option::as_deref);

            let observed_at = now_ts();
            let next = match self
                .apply_entry_quote(row.clone(), latest, bars, &observed_at)
                .await
            {
                Ok(Some(next)) => next,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(symbol = %row.symbol, event_id = row.id, "记录实时触发失败: {error:#}");
                    continue;
                }
            };
            if let Some(bars) = bars {
                if next.trigger_bar_ts.is_some() {
                    if let Err(error) =
                        crate::v2::prediction::predict_event(&self.db, &next, bars).await
                    {
                        tracing::warn!(event_id = next.id, "V2 实时触发预测写入失败: {error:#}");
                    }
                }
            }
            if next.state == "triggered" && next.entry_score >= min_score {
                let name = name_by_code.get(&next.symbol).cloned().unwrap_or_default();
                hits.push(EntryTriggerHit {
                    event_id: next.id,
                    symbol: next.symbol,
                    name,
                    direction: next.direction,
                    level: next.level,
                    grade: next.grade,
                    entry: next.entry,
                    latest,
                });
            }
        }
        Ok(hits)
    }

    async fn apply_entry_quote(
        &self,
        mut previous: pattern_events::Model,
        latest: f64,
        bars: Option<&[Bar]>,
        observed_at: &str,
    ) -> Result<Option<pattern_events::Model>> {
        for _ in 0..EVENT_WRITE_ATTEMPTS {
            if !pending_event_crossed(&previous, latest) {
                return Ok(None);
            }
            let expired = quote_event_is_expired(&previous, bars);
            let mut next = previous.clone();
            next.updated_at = observed_at.to_string();
            let notification_key = if expired {
                next.state = "expired".into();
                next.outcome = Some("no_trigger".into());
                next.exit_reason = Some("no_trigger".into());
                None
            } else {
                let key = (
                    previous.symbol.clone(),
                    previous.direction.clone(),
                    previous.level.clone(),
                    previous.entry.to_bits(),
                );
                if !self.entry_notified.write().await.insert(key.clone()) {
                    return Ok(None);
                }
                next.state = "triggered".into();
                next.trigger_ts = Some(observed_at.to_string());
                next.trigger_price = Some(previous.entry);
                if let Some(bars) = bars {
                    advance_event_model(&mut next, bars);
                }
                if matches!(next.state.as_str(), "filtered" | "unfilled") {
                    next.trigger_ts = None;
                    next.trigger_price = None;
                }
                next.updated_at = now_ts();
                Some(key)
            };
            let write =
                repo::update_pattern_event_if_current(&self.db, &previous, next.clone()).await;
            if matches!(&write, Ok(true)) {
                return Ok((!expired).then_some(next));
            }
            if let Some(key) = notification_key {
                self.entry_notified.write().await.remove(&key);
            }
            write?;
            let Some(current) = reload_same_event(&self.db, &previous).await? else {
                return Ok(None);
            };
            previous = current;
        }
        Err(anyhow!("信号 {} 持续变化，实时入场未提交", previous.id))
    }

    async fn refresh_manual_level_state(
        &self,
        row: manual_levels::Model,
    ) -> Result<manual_levels::Model> {
        let bars = self.manual_level_bars(&row.symbol, &row.timeframe).await?;
        if bars.is_empty() {
            return Ok(row);
        }
        let definition = crate::analyze::manual_level::ManualLevelDefinition {
            zone_low: row.zone_low,
            zone_high: row.zone_high,
            start_ts: row.start_ts.clone(),
        };
        let evaluation = crate::analyze::manual_level::evaluate(
            &definition,
            &bars,
            None,
            &row.current_phase,
            &row.role,
            &row.role_override,
        );
        let Some(mut persisted) = repo::manual_level_by_id(&self.db, row.id).await? else {
            return Ok(row);
        };
        persisted.current_phase = evaluation.phase;
        persisted.role = if persisted.role_override == "auto" {
            evaluation.role.as_str().to_string()
        } else {
            persisted.role_override.clone()
        };
        persisted.role_confidence = if persisted.role_override == "auto" {
            evaluation.role_confidence
        } else {
            1.0
        };
        persisted.updated_at = now_ts();
        repo::update_manual_level(&self.db, persisted).await
    }

    pub async fn list_manual_levels(
        &self,
        symbol: Option<&str>,
        timeframe: Option<&str>,
        active_only: bool,
    ) -> Result<Vec<manual_levels::Model>> {
        // 图表首屏只需要已持久化的区域边界和状态。这里曾逐条重新读取整段 K 线、
        // 计算状态并写库，区域越多首屏越慢，而且相同品种/周期的 K 线会被重复查询。
        // 状态本身已由行情轮询持续维护，创建和修改时也会即时刷新，因此列表读取应保持
        // 为一次轻量 DB 查询，让区域能与 K 线同时呈现。
        repo::manual_levels(&self.db, symbol, timeframe, active_only).await
    }

    pub async fn create_manual_level(
        &self,
        input: ManualLevelInput,
    ) -> Result<manual_levels::Model> {
        validate_manual_level_input(&input)?;
        let now = now_ts();
        let role_override = input.role_override.clone();
        let zone_low = round_manual_price(input.zone_low.min(input.zone_high));
        let zone_high = round_manual_price(input.zone_low.max(input.zone_high));
        if zone_low >= zone_high {
            return Err(anyhow!("关键区域精度不能低于 0.01"));
        }
        let created = repo::insert_manual_level(
            &self.db,
            manual_levels::ActiveModel {
                id: NotSet,
                symbol: Set(input.symbol),
                timeframe: Set(input.timeframe),
                name: Set(if input.name.trim().is_empty() {
                    "关键区域".to_string()
                } else {
                    input.name
                }),
                start_ts: Set(input.start_ts),
                end_ts: Set(input.end_ts),
                zone_low: Set(zone_low),
                zone_high: Set(zone_high),
                role: Set("unknown".to_string()),
                role_override: Set(role_override),
                role_confidence: Set(0.0),
                status: Set("active".to_string()),
                monitor_enabled: Set(input.monitor_enabled),
                current_phase: Set("pending".to_string()),
                last_event_ts: NotSet,
                created_at: Set(now.clone()),
                updated_at: Set(now),
            },
        )
        .await?;
        self.refresh_manual_level_state(created).await
    }

    pub async fn update_manual_level(
        &self,
        id: i64,
        input: ManualLevelInput,
    ) -> Result<manual_levels::Model> {
        validate_manual_level_input(&input)?;
        tracing::info!(
            level_id = id,
            role_override = %input.role_override,
            "收到关键区域角色更新请求"
        );
        let Some(mut row) = repo::manual_level_by_id(&self.db, id).await? else {
            return Err(anyhow!("关键区域不存在: {id}"));
        };
        let zone_low = round_manual_price(input.zone_low.min(input.zone_high));
        let zone_high = round_manual_price(input.zone_low.max(input.zone_high));
        let role_override = input.role_override.clone();
        if zone_low >= zone_high {
            return Err(anyhow!("关键区域精度不能低于 0.01"));
        }
        row.symbol = input.symbol;
        row.timeframe = input.timeframe;
        row.name = if input.name.trim().is_empty() {
            "关键区域".to_string()
        } else {
            input.name
        };
        row.start_ts = input.start_ts;
        row.end_ts = input.end_ts;
        let role_override_changed = row.role_override != role_override;
        row.role_override = role_override;
        let zone_changed = row.zone_low != zone_low || row.zone_high != zone_high;
        row.zone_low = zone_low;
        row.zone_high = zone_high;
        if zone_changed || role_override_changed {
            row.role = "unknown".to_string();
            row.role_confidence = 0.0;
            row.current_phase = "pending".to_string();
        }
        row.monitor_enabled = input.monitor_enabled;
        if row.monitor_enabled && row.status == "paused" {
            row.status = "active".to_string();
        }
        row.updated_at = now_ts();
        let updated = repo::update_manual_level(&self.db, row).await?;
        let result = if zone_changed || role_override_changed {
            self.refresh_manual_level_state(updated).await?
        } else {
            updated
        };
        tracing::info!(
            level_id = result.id,
            role_override = %result.role_override,
            role = %result.role,
            phase = %result.current_phase,
            "关键区域角色更新完成"
        );
        Ok(result)
    }

    pub async fn set_manual_level_monitoring(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<manual_levels::Model> {
        repo::set_manual_level_monitoring(&self.db, id, enabled).await
    }

    pub async fn archive_manual_level(&self, id: i64) -> Result<()> {
        repo::archive_manual_level(&self.db, id).await
    }

    pub async fn delete_manual_level(&self, id: i64) -> Result<()> {
        repo::delete_manual_level(&self.db, id).await
    }

    pub async fn manual_level_events(&self, id: i64) -> Result<Vec<manual_level_events::Model>> {
        repo::manual_level_events(&self.db, id).await
    }

    /// 每次实时行情轮询调用一次。盘中只产生接近/测试提醒；
    /// 收盘后的角色、拒绝、突破判定使用已收盘K线完成。
    pub async fn manual_level_alerts(
        &self,
        snapshots: &[MarketSnapshot],
    ) -> Result<Vec<ManualLevelAlert>> {
        let levels = repo::monitored_manual_levels(&self.db).await?;
        let latest: HashMap<&str, f64> = snapshots
            .iter()
            .filter_map(|s| s.latest.map(|v| (s.code.as_str(), v)))
            .collect();
        let mut alerts = Vec::new();
        let mut bars_by_group: HashMap<(String, String), Vec<Bar>> = HashMap::new();
        for row in levels {
            if !row.monitor_enabled || row.status != "active" {
                continue;
            }
            let group = (row.symbol.clone(), row.timeframe.clone());
            if !bars_by_group.contains_key(&group) {
                let bars = match self.manual_level_bars(&row.symbol, &row.timeframe).await {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::debug!(level_id = row.id, "读取关键区域K线失败: {error:#}");
                        continue;
                    }
                };
                bars_by_group.insert(group.clone(), bars);
            }
            let bars = &bars_by_group[&group];
            if bars.is_empty() {
                continue;
            }
            let definition = crate::analyze::manual_level::ManualLevelDefinition {
                zone_low: row.zone_low,
                zone_high: row.zone_high,
                start_ts: row.start_ts.clone(),
            };
            let evaluation = crate::analyze::manual_level::evaluate(
                &definition,
                &bars,
                latest.get(row.symbol.as_str()).copied(),
                &row.current_phase,
                &row.role,
                &row.role_override,
            );
            let event = evaluation.event;
            let mut persisted = row.clone();
            persisted.current_phase = evaluation.phase.clone();
            let effective_role = if persisted.role_override == "auto" {
                evaluation.role.as_str().to_string()
            } else {
                persisted.role_override.clone()
            };
            persisted.role = effective_role.clone();
            persisted.role_confidence = if persisted.role_override == "auto" {
                evaluation.role_confidence
            } else {
                1.0
            };
            if event.is_none()
                && persisted.current_phase == row.current_phase
                && persisted.role == row.role
                && persisted.role_confidence == row.role_confidence
            {
                continue;
            }
            persisted.updated_at = now_ts();
            if let Some(event_kind) = event {
                let event_type = event_kind.as_str().to_string();
                let bar_ts = bars.last().map(bar_ts);
                let event_row = manual_level_events::ActiveModel {
                    id: NotSet,
                    level_id: Set(persisted.id),
                    symbol: Set(persisted.symbol.clone()),
                    timeframe: Set(persisted.timeframe.clone()),
                    event_type: Set(event_type.clone()),
                    role: Set(Some(effective_role.clone())),
                    bar_ts: Set(bar_ts.clone()),
                    price: Set(evaluation.price),
                    reason: Set(evaluation.reason.clone()),
                    phase: Set(evaluation.phase.clone()),
                    role_confidence: Set(evaluation.role_confidence),
                    volume_ratio: Set(evaluation.volume_ratio),
                    created_at: Set(persisted.updated_at.clone()),
                };
                if repo::record_manual_level_evaluation(
                    &self.db,
                    row,
                    persisted.clone(),
                    Some(event_row),
                )
                .await?
                {
                    alerts.push(ManualLevelAlert {
                        level_id: persisted.id,
                        symbol: persisted.symbol.clone(),
                        timeframe: persisted.timeframe.clone(),
                        name: persisted.name.clone(),
                        event_type,
                        role: effective_role,
                        role_confidence: evaluation.role_confidence,
                        bar_ts,
                        price: evaluation.price,
                        reason: evaluation.reason,
                        phase: evaluation.phase,
                        volume_ratio: evaluation.volume_ratio,
                    });
                }
            } else {
                repo::record_manual_level_evaluation(&self.db, row, persisted, None).await?;
            }
        }
        Ok(alerts)
    }

    /// 在品种所属交易时段收盘前，对已有 pending 候选做一次轻量预检测。
    /// 不读取未收盘15m K线，不触发完整扫描；数据库唯一索引负责跨轮询去重。
    pub async fn preclose_tick(
        &self,
        snapshots: &[MarketSnapshot],
    ) -> Result<Vec<preclose_signals::Model>> {
        let cfg = self.config().await;
        {
            let mut last_tick = self.preclose_last_tick.lock().await;
            if last_tick
                .map(|value| value.elapsed() < Duration::from_secs(10))
                .unwrap_or(false)
            {
                return Ok(Vec::new());
            }
            *last_tick = Some(Instant::now());
        }
        let now = Local::now();
        let now_naive = now.naive_local();
        let lead_secs = match cfg.preclose.lead_secs {
            120 | 180 => cfg.preclose.lead_secs,
            _ => 180,
        } as i64;
        let mut changed = self.reconcile_preclose_signals(now_naive).await?;
        // 关闭开关只禁止生成新预检测；已有记录仍需完成确认、失效和观察结算。
        if !cfg.preclose.enabled {
            return Ok(changed);
        }
        let latest_by_symbol: HashMap<&str, f64> = snapshots
            .iter()
            .filter_map(|s| s.latest.map(|price| (s.code.as_str(), price)))
            .collect();
        if latest_by_symbol.is_empty() {
            return Ok(changed);
        }

        let min_score = cfg.notify.new_pattern_min_score;
        let events = repo::pending_entry_events(&self.db).await?;
        let mut selected: HashMap<(String, String), pattern_events::Model> = HashMap::new();
        for event in events.into_iter().filter(|e| {
            e.state == "pending" && e.trigger_ts.is_none() && e.entry_score >= min_score
        }) {
            let Some(&_latest) = latest_by_symbol.get(event.symbol.as_str()) else {
                continue;
            };
            if !crate::session::SessionCalendar::is_trading_time(&event.symbol, &now) {
                continue;
            }
            let Some(close) =
                crate::session::SessionCalendar::next_session_close(&event.symbol, &now_naive)
            else {
                continue;
            };
            let remaining = (close - now_naive).num_seconds();
            if !(0..=lead_secs).contains(&remaining) {
                continue;
            }
            let key = (
                event.symbol.clone(),
                close.format("%Y-%m-%d %H:%M:%S").to_string(),
            );
            let replace = selected
                .get(&key)
                .map(|old| event.entry_score > old.entry_score)
                .unwrap_or(true);
            if replace {
                selected.insert(key, event);
            }
        }

        for ((symbol, close_ts), event) in selected {
            let Some(reference_price) = latest_by_symbol.get(symbol.as_str()).copied() else {
                continue;
            };
            if repo::preclose_signal_by_key(&self.db, &symbol, &close_ts, event.id)
                .await?
                .is_some()
            {
                continue;
            }
            let timestamp = now_ts();
            let model = preclose_signals::ActiveModel {
                id: NotSet,
                symbol: Set(symbol.clone()),
                direction: Set(event.direction.clone()),
                session_close_ts: Set(close_ts.clone()),
                emitted_at: Set(timestamp.clone()),
                reference_price: Set(reference_price),
                parent_event_id: Set(event.id),
                entry: Set(event.entry),
                stop: Set(event.stop),
                target: Set(event.target),
                risk: Set(event.risk),
                state: Set("precheck".to_string()),
                confirmed_at: Set(None),
                invalid_reason: Set(None),
                next_open_ts: Set(None),
                next_open_price: Set(None),
                gap_pct: Set(None),
                mfe_r: Set(None),
                mae_r: Set(None),
                outcome: Set(None),
                outcome_ts: Set(None),
                horizon_minutes: Set(cfg.preclose.horizon_minutes.clamp(5, 240) as i64),
                created_at: Set(timestamp.clone()),
                updated_at: Set(timestamp),
            };
            match repo::insert_preclose_signal(&self.db, model).await {
                Ok(id) => {
                    if let Some(row) =
                        repo::preclose_signal_by_key(&self.db, &symbol, &close_ts, event.id).await?
                    {
                        tracing::info!(
                            symbol,
                            event_id = event.id,
                            preclose_id = id,
                            "收盘前预检测信号已生成"
                        );
                        changed.push(row);
                    }
                }
                Err(error) => {
                    // 多个行情/调度路径并发时，唯一索引冲突等价于已生成，不能阻断行情轮询。
                    tracing::debug!(
                        symbol,
                        event_id = event.id,
                        "收盘前预检测写入跳过: {error:#}"
                    );
                }
            }
        }
        Ok(changed)
    }

    /// 在收盘前用已落库 raw 5m 与实时现价构造临时15m序列。
    /// 临时5m只存在于内存，不进入 RawPipeline，避免未收盘数据污染正式行情。
    async fn provisional_bars_for(
        &self,
        symbol: &str,
        now: NaiveDateTime,
        latest: f64,
    ) -> Result<Vec<Bar>> {
        let current_ts = provisional_5m_bucket_ts(now);
        let mut raw: Vec<Kline> = self
            .shared_raw_for(symbol)
            .await?
            .iter()
            .filter(|bar| parse_local_ts(&bar.datetime).is_some_and(|ts| ts <= current_ts))
            .cloned()
            .collect();
        raw.sort_by(|a, b| a.datetime.cmp(&b.datetime));

        let current_ts_string = current_ts.format("%Y-%m-%d %H:%M:%S").to_string();
        let same_index = raw.iter().position(|bar| bar.datetime == current_ts_string);
        let previous = raw
            .iter()
            .rev()
            .find(|bar| bar.datetime.as_str() < current_ts_string.as_str());
        let existing = same_index.map(|index| &raw[index]);
        let open = existing
            .map(|bar| bar.open)
            .or_else(|| previous.map(|bar| bar.close))
            .unwrap_or(latest);
        let high = existing
            .map(|bar| bar.high.max(latest))
            .unwrap_or_else(|| open.max(latest));
        let low = existing
            .map(|bar| bar.low.min(latest))
            .unwrap_or_else(|| open.min(latest));
        let volume = existing.map(|bar| bar.volume).unwrap_or(0.0);
        let hold = existing
            .map(|bar| bar.hold)
            .or_else(|| previous.map(|bar| bar.hold))
            .unwrap_or(0.0);
        let live = Kline {
            datetime: current_ts_string,
            open,
            high,
            low,
            close: latest,
            volume,
            hold,
        };
        if let Some(index) = same_index {
            raw[index] = live;
        } else {
            raw.push(live);
        }

        let mut bars: Vec<Bar> = aggregate(&raw, Timeframe::M15)
            .iter()
            .filter_map(fetch_to_bar)
            .collect();
        let rollovers = repo::symbol_rollovers(&self.db, symbol).await?;
        mark_rollover_bars(&mut bars, &rollovers, "15m");
        Ok(bars)
    }

    /// 对当前未收盘15m桶运行正式预警算法，但只取最后一根临时15m候选。
    /// 结果只写入 preclose_candidates，不创建正式 pattern_events。
    pub async fn preclose_candidate_tick(
        &self,
        snapshots: &[MarketSnapshot],
    ) -> Result<Vec<preclose_candidates::Model>> {
        let cfg = self.config().await;
        {
            let mut last_tick = self.preclose_candidate_last_tick.lock().await;
            if last_tick
                .map(|value| value.elapsed() < Duration::from_secs(10))
                .unwrap_or(false)
            {
                return Ok(Vec::new());
            }
            *last_tick = Some(Instant::now());
        }

        let now = Local::now();
        let now_naive = now.naive_local();
        let lead_secs = match cfg.preclose.lead_secs {
            120 | 180 => cfg.preclose.lead_secs,
            _ => 180,
        } as i64;
        if !cfg.preclose.enabled {
            return Ok(Vec::new());
        }
        let latest_by_symbol: HashMap<&str, f64> = snapshots
            .iter()
            .filter_map(|s| s.latest.map(|price| (s.code.as_str(), price)))
            .collect();
        if latest_by_symbol.is_empty() {
            return Ok(Vec::new());
        }

        let mut changed = Vec::new();
        let min_score = PRECLOSE_CANDIDATE_MIN_SCORE;
        for symbol_row in repo::list_symbols(&self.db, true).await? {
            let Some(&latest) = latest_by_symbol.get(symbol_row.code.as_str()) else {
                continue;
            };
            if !crate::session::SessionCalendar::is_trading_time(&symbol_row.code, &now) {
                continue;
            }
            let Some(close) =
                crate::session::SessionCalendar::next_session_close(&symbol_row.code, &now_naive)
            else {
                continue;
            };
            let remaining = (close - now_naive).num_seconds();
            if !(0..=lead_secs).contains(&remaining) {
                continue;
            }

            let bars = match self
                .provisional_bars_for(&symbol_row.code, now_naive, latest)
                .await
            {
                Ok(bars) => bars,
                Err(error) => {
                    tracing::debug!(
                        symbol = symbol_row.code,
                        "临时未收盘扫描读取K线失败: {error:#}"
                    );
                    continue;
                }
            };
            let Some(last_index) = bars.len().checked_sub(1) else {
                continue;
            };
            let tick = crate::precision::effective_tick(
                symbol_row.tick_size,
                &symbol_row.code,
                &symbol_row.variety,
            );
            let snapshot = SharedSnapshot::provisional(&symbol_row.code, tick, bars);
            let bars = snapshot.view().bars15;
            let candidates = run_analysis(NPatternAnalyzer, &snapshot, last_index).await?;
            let close_ts = close.format("%Y-%m-%d %H:%M:%S").to_string();
            for candidate in candidates
                .into_iter()
                .filter(|candidate| candidate.warning_index == last_index)
                .filter(|candidate| candidate.entry_score >= min_score)
            {
                let direction = if candidate.direction == Dir::Up {
                    "up"
                } else {
                    "down"
                };
                let warning_ts = bar_ts(&bars[candidate.warning_index]);
                if repo::pattern_event_by_warning(
                    &self.db,
                    &symbol_row.code,
                    direction,
                    &warning_ts,
                )
                .await?
                .is_some()
                {
                    continue;
                }
                let fingerprint = scan_bar_fingerprint(&bars[last_index]);
                let now_ts_value = now_ts();
                let model = preclose_candidate_model(
                    &symbol_row.code,
                    bars,
                    &candidate,
                    &close_ts,
                    latest,
                    &fingerprint,
                    &now_ts_value,
                );
                if let Some(mut old) = repo::preclose_candidate_by_key(
                    &self.db,
                    &symbol_row.code,
                    direction,
                    &warning_ts,
                    &close_ts,
                )
                .await?
                {
                    old.last_seen_at = now_ts_value.clone();
                    old.reference_price = model.reference_price;
                    old.entry_score = model.entry_score;
                    old.entry_score_dims = model.entry_score_dims;
                    old.warning_kind = model.warning_kind;
                    old.s0_ts = model.s0_ts;
                    old.s0_price = model.s0_price;
                    old.s1_ts = model.s1_ts;
                    old.s1_price = model.s1_price;
                    old.s2_ts = model.s2_ts;
                    old.s2_price = model.s2_price;
                    old.a_move = model.a_move;
                    old.b_move = model.b_move;
                    old.a_bars = model.a_bars;
                    old.b_bars = model.b_bars;
                    old.retracement = model.retracement;
                    old.entry = model.entry;
                    old.stop = model.stop;
                    old.target = model.target;
                    old.risk = model.risk;
                    old.rr = model.rr;
                    old.provisional_fingerprint = model.provisional_fingerprint;
                    old.updated_at = now_ts_value;
                    repo::update_preclose_candidate(&self.db, old.clone()).await?;
                    changed.push(old);
                } else {
                    let id = repo::insert_preclose_candidate(
                        &self.db,
                        preclose_candidate_active_model(model),
                    )
                    .await?;
                    if let Some(row) = repo::preclose_candidate_by_key(
                        &self.db,
                        &symbol_row.code,
                        direction,
                        &warning_ts,
                        &close_ts,
                    )
                    .await?
                    {
                        tracing::info!(
                            symbol = symbol_row.code,
                            candidate_id = id,
                            direction,
                            warning_ts,
                            "临时未收盘预警候选已生成"
                        );
                        changed.push(row);
                    }
                }
            }
        }
        Ok(changed)
    }

    /// 收盘结算后确认/失效预检测，并在下一交易时段数据到齐后记录开盘观察结果。
    pub async fn reconcile_preclose_signals(
        &self,
        now: NaiveDateTime,
    ) -> Result<Vec<preclose_signals::Model>> {
        let mut changed = Vec::new();
        for mut row in repo::active_preclose_signals(&self.db).await? {
            let Some(close) = parse_local_ts(&row.session_close_ts) else {
                continue;
            };
            let parent = repo::pattern_event_by_id(&self.db, row.parent_event_id).await?;
            let Some(parent) = parent else {
                row.state = "invalidated".to_string();
                row.invalid_reason = Some("关联正式候选已不存在".to_string());
                row.updated_at = now_ts();
                repo::update_preclose_signal(&self.db, row.clone()).await?;
                changed.push(row);
                continue;
            };
            let next_state = if parent.state == "triggered"
                && parent
                    .trigger_ts
                    .as_deref()
                    .and_then(parse_local_ts)
                    .map(|ts| ts <= close)
                    .unwrap_or(false)
            {
                Some(("superseded", Some("正式信号已提前触发".to_string())))
            } else if parent.state == "expired" || parent.state == "closed" {
                Some((
                    "invalidated",
                    Some(format!("正式候选状态为 {}", parent.state)),
                ))
            } else if row.state == "precheck" && now >= close + ChronoDuration::seconds(80) {
                row.confirmed_at = Some(now.format("%Y-%m-%d %H:%M:%S").to_string());
                Some(("confirmed", None))
            } else {
                None
            };
            if let Some((state, reason)) = next_state {
                row.state = state.to_string();
                row.invalid_reason = reason;
                row.updated_at = now_ts();
                repo::update_preclose_signal(&self.db, row.clone()).await?;
                changed.push(row.clone());
            }
            if row.state == "confirmed" {
                if self.observe_preclose_outcome(&mut row, now).await? {
                    repo::update_preclose_signal(&self.db, row.clone()).await?;
                    changed.push(row);
                }
            }
        }
        Ok(changed)
    }

    /// 收盘后用最终15m扫描结果结算临时未收盘候选。
    pub async fn reconcile_preclose_candidates(
        &self,
        now: NaiveDateTime,
    ) -> Result<Vec<preclose_candidates::Model>> {
        let mut changed = Vec::new();
        for mut row in repo::active_preclose_candidates(&self.db).await? {
            if row.state != "provisional" {
                continue;
            }
            let Some(close) = parse_local_ts(&row.session_close_ts) else {
                continue;
            };
            // 与正式扫描的收盘结算等待保持一致：给收盘终态补拉和正式扫描留出约80秒。
            if now < close + ChronoDuration::seconds(80) {
                continue;
            }
            let parent = repo::pattern_event_by_warning(
                &self.db,
                &row.symbol,
                &row.direction,
                &row.warning_ts,
            )
            .await?;
            if parent.is_none()
                && !repo::completed_scan_watermark(
                    &self.db,
                    &row.symbol,
                    &close.format("%Y-%m-%d %H:%M:%S").to_string(),
                    EVENT_LOGIC_VERSION,
                )
                .await?
            {
                // A queued scan may still be waiting for that symbol's close.
                continue;
            }
            row.updated_at = now_ts();
            if let Some(parent) = parent {
                row.state = "confirmed".to_string();
                row.parent_event_id = Some(parent.id);
                row.invalid_reason = None;
                tracing::info!(
                    symbol = row.symbol,
                    candidate_id = row.id,
                    event_id = parent.id,
                    "临时未收盘预警候选已由正式扫描确认"
                );
            } else {
                row.state = "invalidated".to_string();
                row.invalid_reason = Some("收盘后的最终15m K线未满足正式预警条件".to_string());
                tracing::info!(
                    symbol = row.symbol,
                    candidate_id = row.id,
                    "临时未收盘预警候选收盘后失效"
                );
            }
            repo::update_preclose_candidate(&self.db, row.clone()).await?;
            changed.push(row);
        }
        Ok(changed)
    }

    async fn observe_preclose_outcome(
        &self,
        row: &mut preclose_signals::Model,
        now: NaiveDateTime,
    ) -> Result<bool> {
        let before = (
            row.next_open_ts.clone(),
            row.next_open_price,
            row.gap_pct,
            row.mfe_r,
            row.mae_r,
            row.outcome.clone(),
            row.state.clone(),
        );
        let bars = repo::klines(&self.db, &row.symbol, "5m", Some(500), None).await?;
        let Some(close) = parse_local_ts(&row.session_close_ts) else {
            return Ok(false);
        };
        let Some(open_idx) = bars.iter().position(|bar| {
            parse_local_ts(&bar.ts)
                .map(|ts| ts > close)
                .unwrap_or(false)
        }) else {
            return Ok(false);
        };
        let open_bar = &bars[open_idx];
        let Some(open_ts) = parse_local_ts(&open_bar.ts) else {
            return Ok(false);
        };
        let horizon_end = open_ts + ChronoDuration::minutes(row.horizon_minutes.max(5));
        let window: Vec<&klines::Model> = bars[open_idx..]
            .iter()
            .filter(|bar| {
                parse_local_ts(&bar.ts)
                    .map(|ts| ts < horizon_end)
                    .unwrap_or(false)
            })
            .collect();
        if window.is_empty() {
            return Ok(false);
        }
        row.next_open_ts = Some(open_bar.ts.clone());
        row.next_open_price = Some(open_bar.open);
        if row.reference_price.abs() > f64::EPSILON {
            row.gap_pct = Some((open_bar.open - row.reference_price) / row.reference_price * 100.0);
        }
        let (mfe, mae) = if row.direction == "down" {
            let favorable = window
                .iter()
                .map(|bar| row.entry - bar.low)
                .fold(0.0, f64::max);
            let adverse = window
                .iter()
                .map(|bar| bar.high - row.entry)
                .fold(0.0, f64::max);
            (favorable, adverse)
        } else {
            let favorable = window
                .iter()
                .map(|bar| bar.high - row.entry)
                .fold(0.0, f64::max);
            let adverse = window
                .iter()
                .map(|bar| row.entry - bar.low)
                .fold(0.0, f64::max);
            (favorable, adverse)
        };
        if row.risk.abs() > f64::EPSILON {
            row.mfe_r = Some(mfe / row.risk.abs());
            row.mae_r = Some(mae / row.risk.abs());
        }
        // window 刻意只包含 horizon_end 之前的观察 K 线，因此不能用 window.last()
        // 判断数据是否已覆盖完整窗口；应检查完整取数结果中的最新 K 线。
        let horizon_covered = preclose_horizon_covered(&bars, horizon_end);
        if row.outcome.is_none() && now >= horizon_end && horizon_covered {
            let mut outcome = "timeout";
            for bar in &window {
                let (hit_target, hit_stop) = if row.direction == "down" {
                    (bar.low <= row.target, bar.high >= row.stop)
                } else {
                    (bar.high >= row.target, bar.low <= row.stop)
                };
                if hit_target && hit_stop {
                    outcome = "ambiguous";
                    break;
                }
                if hit_target {
                    outcome = "win";
                    break;
                }
                if hit_stop {
                    outcome = "loss";
                    break;
                }
            }
            row.outcome = Some(outcome.to_string());
            row.outcome_ts = Some(now.format("%Y-%m-%d %H:%M:%S").to_string());
            row.state = "observed".to_string();
        }
        let after = (
            row.next_open_ts.clone(),
            row.next_open_price,
            row.gap_pct,
            row.mfe_r,
            row.mae_r,
            row.outcome.clone(),
            row.state.clone(),
        );
        let values_changed = before != after;
        if values_changed {
            row.updated_at = now_ts();
        }
        Ok(values_changed)
    }

    /// 更新启用的K线周期列表：去重并过滤未知周期，为空时回退为全部；仅落盘不重建限速器。
    pub async fn set_timeframes(&self, timeframes: Vec<String>) -> Result<()> {
        let mut c = self.config.write().await;
        let mut next: Vec<String> = Vec::new();
        for tf in timeframes {
            if crate::config::DEFAULT_TIMEFRAMES.contains(&tf.as_str()) && !next.contains(&tf) {
                next.push(tf);
            }
        }
        if next.is_empty() {
            next = crate::config::DEFAULT_TIMEFRAMES
                .iter()
                .map(|s| s.to_string())
                .collect();
        }
        c.ui.timeframes = next;
        c.save(&self.config_path)
    }

    /// 将所有配置恢复为默认值：重置全局限速器、写 JSON、更新内存，返回新的默认配置。
    pub async fn reset_config(&self) -> Result<Config> {
        self.apply_config(Config::default()).await
    }

    pub async fn scheduler_config(&self) -> SchedulerConfig {
        self.config().await.scheduler
    }

    /// 品种表为空时，用内置/导入的代码表初始化。
    pub async fn seed_symbols(&self, default_text: &str) -> Result<usize> {
        let existing = repo::list_symbols(&self.db, false).await?;
        if !existing.is_empty() {
            return Ok(0);
        }
        let codes = crate::fetch::kline::parse_symbol_list(default_text);
        let now = crate::analyze::time::now_display();
        let rows: Vec<symbols::ActiveModel> = codes
            .into_iter()
            .map(|code| symbols::ActiveModel {
                code: Set(code.clone()),
                name: Set(code.clone()),
                variety: Set(String::new()),
                exchange: Set(String::new()),
                node: Set(String::new()),
                watchlist: Set(true),
                enabled: Set(true),
                tick_size: Set(crate::precision::default_tick(&code, "")),
                created_at: Set(now.clone()),
                updated_at: Set(now.clone()),
                ..Default::default()
            })
            .collect();
        let count = rows.len();
        repo::upsert_symbols(&self.db, rows).await?;
        Ok(count)
    }

    /// 从新浪节点表刷新全部品种（名称/交易所/板块信息）。
    pub async fn refresh_symbol_list(&self) -> Result<usize> {
        let rows = crate::fetch::symbols::refresh(&self.client).await?;
        let now = crate::analyze::time::now_display();
        let models: Vec<symbols::ActiveModel> = rows
            .into_iter()
            .map(|r| {
                let tick = crate::precision::default_tick(&r.code, &r.variety);
                symbols::ActiveModel {
                    code: Set(r.code),
                    name: Set(r.name),
                    variety: Set(r.variety),
                    exchange: Set(r.exchange),
                    node: Set(r.node),
                    watchlist: Set(false),
                    enabled: Set(true),
                    tick_size: Set(tick),
                    created_at: Set(now.clone()),
                    updated_at: Set(now.clone()),
                    ..Default::default()
                }
            })
            .collect();
        let count = models.len();
        repo::upsert_symbols(&self.db, models).await?;
        Ok(count)
    }

    /// 只更新库内已有品种的名称（不新增品种），通过新浪批量行情接口一次补齐，
    /// 避免为了少数未知名称逐个请求全部节点。
    pub async fn enrich_existing_symbols(&self) -> Result<usize> {
        let existing = repo::list_symbols(&self.db, false).await?;
        if existing.is_empty() {
            return Ok(0);
        }
        let missing: Vec<String> = existing
            .iter()
            // 名称为空、等于代码、或过短（如历史版本误存的“连”）都视为待补齐
            .filter(|s| s.name.is_empty() || s.name == s.code || s.name.chars().count() <= 2)
            .map(|s| s.code.clone())
            .collect();
        if missing.is_empty() {
            return Ok(0);
        }
        let names = crate::fetch::symbols::fetch_quote_names(&self.client, &missing).await?;
        if names.is_empty() {
            return Ok(0);
        }
        let now = crate::analyze::time::now_display();
        let models: Vec<symbols::ActiveModel> = existing
            .iter()
            .filter_map(|s| {
                let name = names.get(&s.code)?;
                Some(symbols::ActiveModel {
                    code: Set(s.code.clone()),
                    name: Set(name.clone()),
                    variety: Set(s.variety.clone()),
                    exchange: Set(s.exchange.clone()),
                    node: Set(s.node.clone()),
                    watchlist: Set(s.watchlist),
                    enabled: Set(s.enabled),
                    tick_size: Set(if s.tick_size > 0.0 {
                        s.tick_size
                    } else {
                        crate::precision::default_tick(&s.code, &s.variety)
                    }),
                    created_at: Set(s.created_at.clone()),
                    updated_at: Set(now.clone()),
                    ..Default::default()
                })
            })
            .collect();
        let updated = models.len();
        repo::upsert_symbols(&self.db, models).await?;
        Ok(updated)
    }

    /// 是否存在需要补齐名称的品种（名称为空或等于代码）。
    pub async fn needs_name_enrich(&self) -> Result<bool> {
        let existing = repo::list_symbols(&self.db, false).await?;
        Ok(existing
            .iter()
            .any(|s| s.name.is_empty() || s.name == s.code))
    }

    /// 为 tick_size 未设置（0）的品种补齐内置默认精度；已显式设置的不覆盖。
    pub async fn backfill_tick_sizes(&self) -> Result<usize> {
        let symbols = repo::list_symbols(&self.db, false).await?;
        let mut updated = 0usize;
        for s in symbols {
            if s.tick_size > 0.0 {
                continue;
            }
            let tick = crate::precision::default_tick(&s.code, &s.variety);
            repo::set_symbol_tick(&self.db, &s.code, tick).await?;
            updated += 1;
        }
        Ok(updated)
    }

    /// 更新品种关注状态。
    pub async fn set_symbol_followed(&self, code: &str, is_followed: bool) -> Result<()> {
        repo::set_symbol_followed(&self.db, code, is_followed).await
    }
    /// 新品种一次性回填历史 5m 并原子化派生 15m/60m。
    pub async fn backfill_symbol(&self, symbol: &str, count: usize) -> Result<usize> {
        let rows = self.data_source.fetch_minute(symbol, "5", count).await?;
        self.pipeline.process_raw_batch(symbol, &rows).await?;
        Ok(rows.len())
    }

    /// 添加品种（不存在则建档）并回填历史数据。
    pub async fn add_symbol(&self, code: &str) -> Result<usize> {
        let code = code.trim().to_uppercase();
        if code.is_empty() {
            return Err(anyhow!("品种代码不能为空"));
        }
        if !repo::symbol_exists(&self.db, &code).await? {
            // 新代码先向行情接口确认存在并取中文名：
            // 无效代码在这里就给出明确提示，避免建档后回填时报「接口没有返回K线数据」这类模糊错误
            let names =
                crate::fetch::symbols::fetch_quote_names(&self.client, &[code.clone()]).await?;
            let Some(name) = names.get(&code) else {
                return Err(anyhow!(
                    "未找到品种「{code}」，请检查代码（示例：RB0、AU0、IF0）"
                ));
            };
            let now = crate::analyze::time::now_display();
            repo::upsert_symbols(
                &self.db,
                vec![symbols::ActiveModel {
                    code: Set(code.clone()),
                    name: Set(name.clone()),
                    variety: Set(String::new()),
                    exchange: Set(String::new()),
                    node: Set(String::new()),
                    watchlist: Set(true),
                    enabled: Set(true),
                    tick_size: Set(crate::precision::default_tick(&code, "")),
                    created_at: Set(now.clone()),
                    updated_at: Set(now),
                    ..Default::default()
                }],
            )
            .await?;
        }
        let count = self.config().await.fetch.backfill_count;
        self.backfill_symbol(&code, count).await
    }

    /// 标题栏搜索提示用：按前缀搜索期货合约（优先天勤，回退新浪）。
    pub async fn search_contracts(
        &self,
        keyword: &str,
    ) -> Result<Vec<crate::fetch::symbols::FuturesSymbol>> {
        self.data_source.search_contracts(keyword).await
    }

    /// 删除品种及其K线数据。
    pub async fn remove_symbol(&self, code: &str) -> Result<()> {
        let _scan_guard = self.scan_lock.read().await;
        let symbol_lock = self.pipeline.symbol_locks().get(code);
        let _symbol_guard = symbol_lock.lock().await;
        repo::remove_symbol(&self.db, code).await?;
        repo::delete_symbol_klines(&self.db, code).await?;
        repo::delete_symbol_rollovers(&self.db, code).await?;
        self.live_chart.remove(code);
        Ok(())
    }
    /// 定时增量刷新：每品种按增量窗口抓取，缺口过大时回补。
    pub async fn refresh_data(&self) -> Result<RefreshStats> {
        self.refresh_data_inner(false, &[], None).await
    }

    /// Strategy subscriptions share the normal raw-data refresh without changing
    /// the user's enabled-symbol list or opening another market connection.
    pub async fn refresh_data_with_subscriptions(&self, extra: &[String]) -> Result<RefreshStats> {
        self.refresh_data_inner(false, extra, None).await
    }

    pub async fn refresh_scheduled_data(
        &self,
        extra: &[String],
        scheduled_close: NaiveDateTime,
    ) -> Result<RefreshStats> {
        self.refresh_data_inner(false, extra, Some(scheduled_close))
            .await
    }

    /// 数据源启动/恢复后的安全刷新：无论本地已有多少历史，都强制拉取一段完整窗口，
    /// 避免实时订阅只推进最新时间而把中间缺口掩盖掉。
    pub async fn refresh_data_with_backfill(&self) -> Result<RefreshStats> {
        self.refresh_data_inner(true, &[], None).await
    }

    async fn refresh_data_inner(
        &self,
        force_backfill: bool,
        extra: &[String],
        scheduled_close: Option<NaiveDateTime>,
    ) -> Result<RefreshStats> {
        let lock_started = Instant::now();
        let _cycle_guard = self.data_cycle_lock.lock().await;
        tracing::info!(
            target: "scan_perf",
            force_backfill,
            data_lock_wait_ms = lock_started.elapsed().as_millis(),
            "[REFRESH] data cycle lock acquired"
        );
        let mut symbols = repo::list_symbols(&self.db, true).await?;
        if !extra.is_empty() {
            for sym in repo::list_symbols(&self.db, false).await? {
                if extra.contains(&sym.code) && !symbols.iter().any(|s| s.code == sym.code) {
                    symbols.push(sym);
                }
            }
        }
        let now = chrono::Local::now();
        let mut stats = RefreshStats::default();
        for sym in symbols {
            // 品种交易时段智能过滤（Issue 06）：休市且超出收盘宽限期的品种跳过增量轮询，
            // 彻底消除无夜盘品种（如 CJ、AP 等）在夜间进行的无意义网络请求与计算。
            if !crate::session::SessionCalendar::is_active_for_refresh(&sym.code, &now) {
                continue;
            }
            match self
                .refresh_symbol_data(&sym.code, force_backfill, scheduled_close)
                .await
            {
                Ok(_) => stats.succeeded += 1,
                Err(e) => {
                    stats.failures += 1;
                    tracing::warn!("刷新 {} 失败: {e}", sym.code);
                }
            }
        }
        Ok(stats)
    }

    async fn refresh_symbol_data(
        &self,
        code: &str,
        force_backfill: bool,
        scheduled_close: Option<NaiveDateTime>,
    ) -> Result<()> {
        let s = self.config().await;
        let integrity_started = Instant::now();
        let mut oldest_recoverable_gap: Option<String> = None;
        let mut recoverable_missing_count = 0usize;
        let mut integrity_check_failed = false;

        // 日常刷新也检查中间缺口，不能只根据 latest_ts 推算增量数量。
        // 只有天勤可用时才执行自动修复；天勤不可用时保留原有刷新错误语义，
        // 避免把新浪回退数据混入标准 Raw 库。
        if self.data_source.tq_is_available() {
            use crate::integrity::RawDataIntegrityChecker;
            let check = if scheduled_close.is_some() {
                // Inspect the same database revision as the closure proof and
                // keep the full historical scan off the async execution workers.
                RawDataIntegrityChecker::inspect_symbol_with_revision(
                    &self.db,
                    code,
                    s.fetch.backfill_count,
                )
                .await
                .map(|(report, revision)| (report, Some(revision)))
            } else {
                RawDataIntegrityChecker::inspect_symbol(&self.db, code, s.fetch.backfill_count)
                    .await
                    .map(|report| (report, None))
            };
            match check {
                Ok((report, revision)) => {
                    let recoverable_gaps: Vec<_> = report
                        .missing_gaps
                        .iter()
                        .filter(|gap| gap.recoverable_by_api)
                        .collect();
                    recoverable_missing_count =
                        recoverable_gaps.iter().map(|gap| gap.missing_count).sum();
                    oldest_recoverable_gap = recoverable_gaps
                        .iter()
                        .min_by_key(|gap| gap.start_ts.as_str())
                        .map(|gap| gap.start_ts.clone());

                    if let (Some(close), Some(revision)) = (scheduled_close, revision) {
                        if s.data_source.primary_source == "tqsdk"
                            && self
                                .scheduled_refresh_covered(
                                    code,
                                    close,
                                    &report,
                                    revision,
                                    s.fetch.backfill_count,
                                )
                                .await
                        {
                            tracing::info!(
                                target: "scan_perf", symbol = code, bar_end = %close,
                                integrity_ms = integrity_started.elapsed().as_millis(),
                                "[REFRESH] skipped duplicate confirmed 5m pull"
                            );
                            return Ok(());
                        }
                    }

                    // 恢复回补本身会按缺口跨度取数；日常刷新则先走已有的精确缺口修复。
                    if !force_backfill && recoverable_missing_count > 0 {
                        match crate::integrity::IntegrityRepairer::repair_symbol(
                            &self.db,
                            &self.pipeline,
                            &self.data_source,
                            code,
                            s.fetch.backfill_count,
                        )
                        .await
                        {
                            Ok(result) => tracing::info!(
                                "🔁 [{}] 定时刷新前缺口检查: 初始缺{} 修复{} 剩余{}",
                                code,
                                result.initial_missing,
                                result.repaired_count,
                                result.remaining_missing
                            ),
                            Err(error) => tracing::warn!(
                                "⚠ [{}] 定时刷新前自动修复缺口失败，继续执行增量刷新: {error:#}",
                                code
                            ),
                        }
                    }
                }
                Err(error) => {
                    integrity_check_failed = true;
                    tracing::warn!(
                        "⚠ [{}] 定时刷新前完整性检查失败，继续执行增量刷新: {error:#}",
                        code
                    );
                }
            }
        }

        let integrity_ms = integrity_started.elapsed().as_millis();
        let history_started = Instant::now();
        let latest = repo::latest_ts(&self.db, code, "5m").await?;
        let stored = repo::raw_kline_count(&self.db, code).await?;

        // 按“最新已存K线 → 当前时间”的间隔估算需要补的根数（5分钟一根），
        // 保底增量根数、上限回填根数；避免每次都整段重抓再去重插入。
        let (gap_min, needed) = if let Some(latest_ts) = &latest {
            let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let gap = ts_gap_minutes(&now, latest_ts).unwrap_or(0).max(0);
            (
                gap,
                ((gap / 5 + 2) as usize).clamp(s.fetch.incremental_count, s.fetch.backfill_count),
            )
        } else {
            (0, s.fetch.backfill_count)
        };
        // 历史深度不足回填目标且本次进程还没整段回填过：一次性补齐深度，之后只按时间差增量抓取
        let deep_done = self.deep_backfilled.read().await.contains(code);
        let count = if stored < s.fetch.backfill_count && !deep_done {
            s.fetch.backfill_count
        } else if force_backfill && integrity_check_failed {
            // 完整性状态未知时使用配置上限兜底，避免在检查异常时漏掉历史缺口。
            s.fetch.backfill_count
        } else if force_backfill {
            // 已有足够历史时，恢复回补只覆盖当前时间到最早可恢复缺口，
            // 加上与完整性修复一致的冗余；没有缺口时退化为普通增量数量。
            let recovery_count = oldest_recoverable_gap
                .as_deref()
                .and_then(|gap_start| {
                    ts_gap_minutes(
                        &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                        gap_start,
                    )
                })
                .map(|gap_min| {
                    (gap_min.max(0) / 5 + recoverable_missing_count as i64 * 2 + 30) as usize
                })
                .unwrap_or(needed)
                .clamp(s.fetch.incremental_count, s.fetch.backfill_count);
            tracing::info!(
                "🔄 [{}] 启动恢复按需回补: 请求 {} 根 | 缺口 {} 根 | 最早缺口 {}",
                code,
                recovery_count,
                recoverable_missing_count,
                oldest_recoverable_gap.as_deref().unwrap_or("无")
            );
            recovery_count
        } else {
            needed
        };
        let history_ms = history_started.elapsed().as_millis();
        let fetch_started = Instant::now();
        let fetched = self.data_source.fetch_minute(code, "5", count).await?;
        let fetch_ms = fetch_started.elapsed().as_millis();
        if count >= s.fetch.backfill_count {
            self.deep_backfilled.write().await.insert(code.to_string());
        }
        // 长时间停机检查：缺口超过接口单次最大窗口（约1000根5m）时中间无法补齐，
        // 记录日志并仅保留接口能取到的最近窗口，避免做无效的二次全量请求。
        if let Some(latest_ts) = &latest {
            let max_cover = (s.fetch.backfill_count * 5) as i64; // 接口窗口按分钟估算
            if gap_min > max_cover {
                tracing::warn!(
                    "{code} 停机约 {:.1} 小时，超过接口回补窗口（{} 根5m），中间存在数据缺口，仅保留最近窗口",
                    gap_min as f64 / 60.0,
                    s.fetch.backfill_count
                );
            } else if let Some(first) = fetched.first() {
                let hole = ts_gap_minutes(latest_ts, &first.datetime).unwrap_or(0);
                if hole > 60 {
                    tracing::info!("{code} 已补上 {} 分钟缺口", hole);
                }
            }
        }
        let persist_started = Instant::now();
        let changed = self.pipeline.process_raw_batch(code, &fetched).await?;
        tracing::info!(
            target: "scan_perf",
            symbol = code,
            force_backfill,
            integrity_ms,
            history_ms,
            fetch_ms,
            persist_ms = persist_started.elapsed().as_millis(),
            rows = fetched.len(),
            changed,
            "[REFRESH] symbol complete"
        );

        // --- 5分钟收盘结算窗口的延迟补拉（修复 CJ0 15m 11:30 L8265/L8260、PB0 11:30 16085/16095 等偏差）---
        // 背景：fetch/kline.rs::settled_kline_rows 会丢弃 now - bar_ts < MINUTE_BAR_SETTLE_SECS(30秒) 的K线，
        //       目的是避免在收盘瞬间使用半成品K线（如11:29:50去用11:30那根）。
        // 问题：scheduler 的 normal_refresh 固定在 minute%5==0 的整点（如11:30:00）触发 refresh_symbol_data，
        //       此时新浪那根刚收盘的5m（如11:30 L8260）正好落在30秒结算窗口内，会被当次丢弃。
        // 后果：当次 derive_and_store 只能用 11:15+11:20+11:25 合成15m，导致15m最低价等字段错5分钟
        //       （如 8260 被算成 8265），前端在 11:30:10 看到的就是错的，需要等到 11:30:30/11:35 或手动刷新才纠正。
        // 优化（收盘加强）：普通 5m 边界延迟约35秒（30+5）即可结算完成，但日盘/夜盘收盘的最后一根
        //       （10:15 / 11:30 / 15:00 / 23:30 / 02:30）交易所撮合与新浪发布会慢 60-90秒，35秒仍可能拉到半成品
        //       （如 PB0 11:30 H16095 L16090 的中间值，而非最终 H16105 L16080 C16085），且午休/收盘后 scheduler
        //       的 is_trading_time 为 false，不会再有 normal_refresh，导致错值滞留一整个休市段。
        // 修复：仅在写路径 refresh_symbol_data 末尾做轻量检测——若本次刷新正好落在5m收盘后45秒内，
        //       则在后台延迟补拉。此为后台任务，不阻塞当前刷新，也不改动 get_klines 热路径，避免上次在 get_klines
        //       中实时聚合+并发写库导致的切换卡死问题。
        // 策略：
        //   - 普通 5m：收盘后约35秒（MINUTE_BAR_SETTLE_SECS+5）补拉一次
        //   - 收盘 5m（10:15/11:30/15:00/23:30/02:30）：收盘后约75秒（30+45）补拉一次，并额外在收盘后约90秒二次补拉，
        //     双保险确保收盘 K 最终定版。二次补拉仅针对收盘，不会增加普通时段的请求量。
        // 协调机制（Issue 02 & Issue 03）：直接克隆共享 SinaClient 与 RawPipeline 注入后台补拉任务。
        //                               统一经过 SinaRequestCoordinator 协调调度，写入时受 Per-Symbol 互斥锁与
        //                               单一数据库事务保护，彻底杜绝异步任务乱序覆盖或中间状态暴露。
        // 示例：11:30:00触发 -> secs_since_5m=0 <45 -> 识别为收盘 -> delay1=75秒 -> 11:31:15第一次补拉，delay2=90秒 -> 11:31:30第二次补拉；
        //       10:45:00触发 -> 普通 -> delay=35秒 -> 10:45:35补拉；11:31:10触发 -> secs_since_5m=70 >45 不触发。
        // --- 5分钟 Finality 结算补拉（Issue 01：由 FinalityJudger 统一精确驱动）---
        {
            let now = chrono::Local::now();
            let judger = crate::finality::FinalityJudger::default();
            let bar_min = now.minute() / 5 * 5;
            if let Some(bar_dt) = now.date_naive().and_hms_opt(now.hour(), bar_min, 0) {
                let remaining = judger.remaining_settle_secs(code, &bar_dt, &now.naive_local());
                // 若仍在结算期内，精准调度等待至 Finality 确认时刻补拉
                if remaining > 0 {
                    let delay_secs = (remaining as u64).max(2);
                    let is_session_close =
                        judger.required_settle_secs(code, bar_dt.hour(), bar_dt.minute())
                            > judger.policy().ordinary_settle_secs;
                    let pipeline = self.pipeline.clone();
                    let code_owned = code.to_string();
                    // 没有天勤闭合证明时仍只能从天勤获取已定版序列；
                    // 天勤不可用时放弃本次补拉，绝不能把新浪临时数据写入 RawPipeline。
                    let data_source = self.data_source.clone();
                    let do_refetch = {
                        let pipeline = pipeline.clone();
                        let code_owned = code_owned.clone();
                        let data_source = data_source.clone();
                        move |label: &str| {
                            let pipeline = pipeline.clone();
                            let code_owned = code_owned.clone();
                            let data_source = data_source.clone();
                            let label = label.to_string();
                            async move {
                                match data_source.fetch_tq_minute(&code_owned, "5", 10).await {
                                    Ok(fetched) => {
                                        if let Err(e) =
                                            pipeline.process_raw_batch(&code_owned, &fetched).await
                                        {
                                            tracing::warn!(
                                                "Finality 延迟补拉更新失败 {} ({}): {e:?}",
                                                code_owned,
                                                label
                                            );
                                        } else {
                                            tracing::info!(
                                                "Finality 延迟补拉完成 {} ({})",
                                                code_owned,
                                                label
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!(
                                            "Finality 延迟补拉抓取失败 {} ({}): {e:?}",
                                            code_owned,
                                            label
                                        );
                                    }
                                }
                            }
                        }
                    };
                    {
                        let fut = do_refetch(if is_session_close {
                            "收盘终态补拉"
                        } else {
                            "普通终态补拉"
                        });
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(delay_secs)).await;
                            fut.await;
                        });
                    }
                    if is_session_close {
                        let delay2 = delay_secs + 15;
                        let fut2 = do_refetch("收盘终态二次定版");
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(delay2)).await;
                            fut2.await;
                        });
                    }
                }
            }
        }
        Ok(())
    }

    async fn scheduled_refresh_covered(
        &self,
        code: &str,
        close: NaiveDateTime,
        report: &crate::integrity::SymbolIntegrityReport,
        revision: i64,
        required_depth: usize,
    ) -> bool {
        let end = close.format("%Y-%m-%d %H:%M:%S").to_string();
        if report.total_bars < required_depth
            || report.latest_ts.as_deref() != Some(end.as_str())
            || report.missing_gaps.iter().any(|gap| gap.recoverable_by_api)
            || report.corrupted_bars.contains(&end)
            || !crate::scheduler::expected_5m_close(code, close)
            || crate::session::SessionCalendar::is_session_close(code, close.hour(), close.minute())
        {
            return false;
        }
        let has_proof = self.tq_refresh_closures.read().await.get(code).is_some_and(
            |(proven_end, proven_revision)| proven_end == &end && *proven_revision == revision,
        );
        has_proof
            && market_history_revision(&self.db, code)
                .await
                .is_ok_and(|current| current == revision)
    }

    /// 用原始 5m 重新派生并落库 15m/60m（Issue 02：受 Per-Symbol 锁与单事务保护）。
    pub async fn derive_and_store(&self, symbol: &str) -> Result<()> {
        self.pipeline.rebuild_derived(symbol).await?;
        Ok(())
    }

    /// 统一批量原始 5m 行情写入与原子派生入口（Issue 02）。
    pub async fn process_raw_batch(&self, symbol: &str, bars: &[Kline]) -> Result<usize> {
        self.pipeline.process_raw_batch(symbol, bars).await
    }

    /// 统一单根 Final 5m 行情写入与原子派生入口（Issue 02）。
    pub async fn process_final_bar(&self, symbol: &str, bar: &Kline) -> Result<usize> {
        self.pipeline.process_final_bar(symbol, bar).await
    }

    /// 事件流初始化不回放历史闭合事件；只用天勤补齐重启前可能遗漏的收盘末根。
    /// 天勤不可用时跳过写入，不使用新浪数据污染标准 Raw 库。
    pub async fn reconcile_tq_finality(&self, symbols: &[String]) -> RefreshStats {
        let mut stats = RefreshStats::default();
        for symbol in symbols {
            match self.data_source.fetch_tq_minute(symbol, "5", 10).await {
                Ok(rows) => match self.pipeline.process_raw_batch(symbol, &rows).await {
                    Ok(_) => stats.succeeded += 1,
                    Err(error) => {
                        stats.failures += 1;
                        tracing::warn!("重启 Finality 补齐写入失败 {symbol}: {error:#}");
                    }
                },
                Err(error) => {
                    stats.failures += 1;
                    tracing::warn!("重启 Finality 补齐抓取失败 {symbol}: {error:#}");
                }
            }
        }
        stats
    }

    /// 校验并处理一个具备闭合证明的天勤5m事件。入场触发仍由现有3秒行情轮询负责。
    pub async fn process_tq_closed_bar_event(
        &self,
        event: &ClosedBarEvent,
    ) -> Result<FastPathOutcome> {
        let pipeline_started = Instant::now();
        self.store_tq_closed_bar_event(event).await?;
        let pipeline_ms = pipeline_started.elapsed().as_millis();
        let bar_end = NaiveDateTime::parse_from_str(&event.bar_end, "%Y-%m-%d %H:%M:%S")?;
        if bar_end.minute() % 15 != 0 {
            return Ok(FastPathOutcome {
                scan_result: None,
                duplicate_skipped: false,
                pipeline_ms,
                scan_ms: 0,
            });
        }
        let scan_started = Instant::now();
        let (scan_result, duplicate_skipped) = self
            .scan_tq_closed_15m_symbol(&event.symbol, &event.bar_end)
            .await?;
        Ok(FastPathOutcome {
            scan_result,
            duplicate_skipped,
            pipeline_ms,
            scan_ms: scan_started.elapsed().as_millis(),
        })
    }

    /// Run a scan for a previously persisted closed 15m bar. Never store the
    /// same 5m event again: the producer has already committed raw and derived data.
    pub async fn scan_tq_closed_15m_symbol(
        &self,
        symbol: &str,
        bar_end: &str,
    ) -> Result<(Option<ScanResult>, bool)> {
        self.scan_queued_15m_symbol(symbol, bar_end, CloseScanMode::Serial)
            .await
    }

    pub async fn scan_queued_15m_symbol(
        &self,
        symbol: &str,
        bar_end: &str,
        mode: CloseScanMode,
    ) -> Result<(Option<ScanResult>, bool)> {
        let dt = NaiveDateTime::parse_from_str(bar_end, "%Y-%m-%d %H:%M:%S")?;
        if dt.minute() % 15 != 0 || dt.second() != 0 {
            return Err(anyhow!("非15分钟闭合边界: {symbol}/{bar_end}"));
        }
        self.run_event_scan_symbol(symbol, bar_end, mode).await
    }

    /// Fetch only when an expected input of the target bucket is missing.
    /// The source applies its normal finality rules and the pipeline only fills holes.
    pub async fn repair_closed_scan_inputs(&self, symbol: &str, bar_end: &str) -> Result<()> {
        let end = NaiveDateTime::parse_from_str(bar_end, "%Y-%m-%d %H:%M:%S")?;
        let missing = self.missing_closed_scan_inputs(symbol, end).await?;
        if missing.is_empty() {
            if !repo::has_closed_15m(&self.db, symbol, bar_end).await? {
                self.pipeline.rebuild_derived(symbol).await?;
                anyhow::ensure!(
                    repo::has_closed_15m(&self.db, symbol, bar_end).await?,
                    "{symbol}/{bar_end} 无法恢复派生 15 分钟 K 线"
                );
            }
            return Ok(());
        }
        let now = Local::now().naive_local();
        anyhow::ensure!(
            crate::scheduler::symbol_scan_settled(symbol, end, now),
            "{symbol}/{bar_end} 尚未到达定时补拉时间"
        );
        let config = self.config().await;
        let oldest = parse_local_ts(&missing[0]).expect("formatted scan input timestamp");
        let count = (now.signed_duration_since(oldest).num_minutes().max(0) as usize / 5 + 3)
            .max(config.fetch.incremental_count)
            .min(config.fetch.backfill_count.max(3));
        let started = Instant::now();
        let mut rows = self.data_source.fetch_minute(symbol, "5", count).await?;
        rows.retain(|row| missing.contains(&row.datetime));
        let saved = self
            .pipeline
            .process_missing_raw_batch(symbol, &rows)
            .await?;
        tracing::info!(
            target: "scan_perf",
            symbol, bar_end, missing = missing.len(), saved,
            repair_ms = started.elapsed().as_millis(),
            "[SCAN] targeted input repair"
        );
        let remaining = self.missing_closed_scan_inputs(symbol, end).await?;
        anyhow::ensure!(
            remaining.is_empty(),
            "{symbol}/{bar_end} 补拉后仍缺少闭合 K 线 {remaining:?}"
        );
        Ok(())
    }

    pub async fn closed_scan_inputs_ready(&self, symbol: &str, bar_end: &str) -> Result<bool> {
        let end = NaiveDateTime::parse_from_str(bar_end, "%Y-%m-%d %H:%M:%S")?;
        Ok(self
            .missing_closed_scan_inputs(symbol, end)
            .await?
            .is_empty()
            && repo::has_closed_15m(&self.db, symbol, bar_end).await?)
    }

    async fn missing_closed_scan_inputs(
        &self,
        symbol: &str,
        end: NaiveDateTime,
    ) -> Result<Vec<String>> {
        anyhow::ensure!(
            end.minute() % 15 == 0
                && end.second() == 0
                && crate::scheduler::expected_5m_close(symbol, end),
            "{symbol}/{end} 不是交易日历上的 15 分钟闭合点"
        );
        let expected: Vec<_> = [10, 5, 0]
            .into_iter()
            .map(|offset| end - ChronoDuration::minutes(offset))
            .filter(|slot| crate::scheduler::expected_5m_close(symbol, *slot))
            .map(|slot| slot.format("%Y-%m-%d %H:%M:%S").to_string())
            .collect();
        let rows = repo::raw_klines_window(
            &self.db,
            symbol,
            &expected[0],
            expected.last().expect("the close was validated"),
        )
        .await?;
        Ok(expected
            .into_iter()
            .filter(|slot| !rows.iter().any(|row| row.ts == *slot))
            .collect())
    }

    /// Persist the final 5m bar before chart publication or scan dispatch.
    pub async fn store_tq_closed_bar_event(&self, event: &ClosedBarEvent) -> Result<()> {
        self.validate_tq_closed_bar_event(event).await?;
        self.pipeline
            .process_final_bar(&event.symbol, &event.kline)
            .await?;
        Ok(())
    }

    /// Persist the closure before enqueueing a scan. Chart materialization
    /// can happen afterwards without delaying the scan queue.
    pub async fn store_tq_chart_closure(
        &self,
        event: &ClosedBarEvent,
    ) -> Result<Option<ChartClosure>> {
        self.validate_tq_closed_bar_event(event).await?;
        let symbol = &event.symbol;
        let lock = self.pipeline.symbol_locks().get(symbol);
        let _guard = lock.lock().await;

        let before = self.db.begin().await?;
        let previous_revision = market_history_revision(&before, symbol).await?;
        let previous_end = repo::latest_raw_ts(&before, symbol).await?;
        before.commit().await?;
        let (_, initialized) = self
            .pipeline
            .write_raw_batch_locked(symbol, std::slice::from_ref(&event.kline), false)
            .await?;
        let series_revision = market_history_revision(&self.db, symbol).await?;
        if event.proof == crate::fetch::tq_client::BarCloseProof::NextBarStarted
            && previous_end
                .as_ref()
                .is_none_or(|end| end <= &event.bar_end)
        {
            self.tq_refresh_closures
                .write()
                .await
                .insert(symbol.clone(), (event.bar_end.clone(), series_revision));
        }
        if series_revision == previous_revision {
            return Ok(None);
        }
        Ok(Some(ChartClosure {
            symbol: symbol.clone(),
            previous_revision,
            series_revision,
            previous_end: previous_end.filter(|previous_end| {
                !initialized && chart_tail_is_contiguous(symbol, previous_end, &event.bar_end)
            }),
            end: event.bar_end.clone(),
        }))
    }

    pub async fn chart_history_update(
        &self,
        closure: ChartClosure,
    ) -> n_protocol::dto::ChartHistoryUpdate {
        let ChartClosure {
            symbol,
            previous_revision,
            series_revision,
            previous_end,
            end,
        } = closure;
        let mut update = n_protocol::dto::ChartHistoryUpdate {
            symbol,
            previous_revision,
            series_revision,
            full_reload_required: true,
            bars: Vec::new(),
        };
        let Some(previous_end) = previous_end else {
            return update;
        };
        // A concurrent commit invalidates the incremental patch. Read the
        // revision and its visible bars in a single snapshot.
        let read = async {
            let snapshot = self.db.begin().await?;
            let revision = market_history_revision(&snapshot, &update.symbol).await?;
            let bars = if revision == series_revision {
                Self::closed_chart_tail(&snapshot, &update.symbol, &previous_end, &end).await?
            } else {
                Vec::new()
            };
            snapshot.commit().await?;
            Ok::<_, anyhow::Error>((revision, bars))
        }
        .await;
        match read {
            Ok((revision, bars)) => {
                update.series_revision = revision;
                update.full_reload_required =
                    bars.iter().filter(|bar| bar.timeframe == "5m").count() != 1;
                update.bars = bars;
            }
            Err(error) => {
                tracing::warn!(symbol = %update.symbol, %error, "闭合K线已入库，图表改用历史请求恢复");
            }
        }
        update
    }

    async fn closed_chart_tail(
        db: &impl ConnectionTrait,
        symbol: &str,
        previous_end: &str,
        end: &str,
    ) -> Result<Vec<n_protocol::dto::KlineDto>> {
        let previous = NaiveDateTime::parse_from_str(previous_end, "%Y-%m-%d %H:%M:%S")?;
        let now = NaiveDateTime::parse_from_str(end, "%Y-%m-%d %H:%M:%S")?;
        let mut bars = Vec::new();
        for timeframe in Timeframe::supported() {
            let becomes_visible = |at| {
                let bucket = crate::derive::current_bucket_end_ts(at, timeframe);
                bucket.as_str() > previous_end && bucket.as_str() <= end
            };
            if timeframe != Timeframe::M5 && !becomes_visible(previous) && !becomes_visible(now) {
                continue;
            }
            bars.extend(
                Self::read_chart_rows(db, symbol, timeframe.as_str(), Some(4), None)
                    .await?
                    .into_iter()
                    .filter(|bar| bar.ts.as_str() > previous_end && bar.ts.as_str() <= end)
                    .map(n_protocol::dto::KlineDto::from),
            );
        }
        Ok(bars)
    }

    async fn validate_tq_closed_bar_event(&self, event: &ClosedBarEvent) -> Result<()> {
        if event.source != "tqsdk" || event.event_type != "bar_closed" || event.period != "5m" {
            return Err(anyhow!("非法闭合事件来源或类型"));
        }
        if event.kline.datetime != event.bar_end {
            return Err(anyhow!("闭合事件 bar_end 与 K 线时间不一致"));
        }
        if ![
            event.kline.open,
            event.kline.high,
            event.kline.low,
            event.kline.close,
            event.kline.volume,
            event.kline.hold,
        ]
        .iter()
        .all(|value| value.is_finite())
            || event.kline.high < event.kline.low
            || event.kline.open < event.kline.low
            || event.kline.open > event.kline.high
            || event.kline.close < event.kline.low
            || event.kline.close > event.kline.high
        {
            return Err(anyhow!("闭合事件 OHLC/成交数据无效"));
        }
        let bar_end = NaiveDateTime::parse_from_str(&event.bar_end, "%Y-%m-%d %H:%M:%S")
            .map_err(|_| anyhow!("闭合事件时间格式无效: {}", event.bar_end))?;
        if bar_end.minute() % 5 != 0 {
            return Err(anyhow!("闭合事件不在5分钟边界: {}", event.bar_end));
        }
        if bar_end.second() != 0 || bar_end > Local::now().naive_local() {
            return Err(anyhow!("闭合事件时间尚未到达或秒数无效: {}", event.bar_end));
        }
        match event.proof {
            crate::fetch::tq_client::BarCloseProof::NextBarStarted => {
                let next = event
                    .next_bar_start
                    .as_deref()
                    .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok());
                if !next.is_some_and(|next| next >= bar_end && next <= Local::now().naive_local()) {
                    return Err(anyhow!("闭合事件缺少有效下一根证明"));
                }
            }
            crate::fetch::tq_client::BarCloseProof::SessionNotTrading
            | crate::fetch::tq_client::BarCloseProof::SessionSettled => {
                if !crate::session::SessionCalendar::is_session_close(
                    &event.symbol,
                    bar_end.hour(),
                    bar_end.minute(),
                ) {
                    return Err(anyhow!("休市闭合事件不在品种会话末端"));
                }
                if event.proof == crate::fetch::tq_client::BarCloseProof::SessionSettled
                    && !crate::finality::FinalityJudger::default().is_bar_final(
                        &event.symbol,
                        &bar_end,
                        &Local::now().naive_local(),
                    )
                {
                    return Err(anyhow!("休市补偿事件尚未达到结算期"));
                }
            }
        }
        let enabled = repo::list_symbols(&self.db, true)
            .await?
            .into_iter()
            .any(|symbol| symbol.code == event.symbol);
        if !enabled {
            return Err(anyhow!("闭合事件品种未启用: {}", event.symbol));
        }

        Ok(())
    }

    /// 低频换月扫描入口：只处理有新增断点或仍待确认的品种，
    /// 首次会按本地连续 5m 全量回扫，之后按进度增量扫描。
    pub async fn sync_rollovers_if_needed(&self) -> Result<()> {
        self.sync_rollovers(false).await
    }

    async fn sync_rollovers(&self, scan_gate_held: bool) -> Result<()> {
        let symbols = repo::list_symbols(&self.db, true).await?;
        let codes: Vec<String> = symbols.into_iter().map(|s| s.code).collect();
        self.sync_rollovers_for_symbols_inner(&codes, scan_gate_held)
            .await
    }

    /// 只扫描指定品种（测试/运维用）。
    pub async fn sync_rollovers_for_symbols(&self, symbols: &[String]) -> Result<()> {
        self.sync_rollovers_for_symbols_inner(symbols, false).await
    }

    async fn sync_rollovers_for_symbols_inner(
        &self,
        symbols: &[String],
        scan_gate_held: bool,
    ) -> Result<()> {
        for code in symbols {
            if let Err(e) = self
                .sync_symbol_rollovers_if_needed(code, scan_gate_held)
                .await
            {
                tracing::warn!("{} 换月扫描失败: {e}", code);
            }
        }
        Ok(())
    }

    async fn sync_symbol_rollovers_if_needed(
        &self,
        symbol: &str,
        scan_gate_held: bool,
    ) -> Result<()> {
        let history_started = Instant::now();
        let revision = market_history_revision(&self.db, symbol).await?;
        let bars = self.shared_raw_for(symbol).await?;
        let history_ms = history_started.elapsed().as_millis();
        let candidate_started = Instant::now();
        let candidates = if bars.len() >= 3 {
            rollover::detect_candidates(symbol, &bars)
        } else {
            Vec::new()
        };
        tracing::info!(
            target: "scan_perf",
            symbol,
            history_ms,
            rows = bars.len(),
            candidate_ms = candidate_started.elapsed().as_millis(),
            candidates = candidates.len(),
            "[ROLLOVER] candidates checked"
        );
        if candidates.is_empty() {
            return Ok(());
        }

        let existing = repo::symbol_rollovers(&self.db, symbol).await?;
        let confirmed_ts: HashSet<String> = existing
            .iter()
            .filter(|r| r.confirmed)
            .map(|r| r.ts.clone())
            .collect();
        let pending_ts: HashSet<String> = existing
            .iter()
            .filter(|r| !r.confirmed)
            .map(|r| r.ts.clone())
            .collect();
        let mut confirmed_pairs: HashSet<(String, String)> = existing
            .iter()
            .filter(|r| r.confirmed && !r.from_contract.is_empty() && !r.to_contract.is_empty())
            .map(|r| (r.from_contract.clone(), r.to_contract.clone()))
            .collect();
        let progress_key = format!("{ROLLOVER_SCAN_SETTING_PREFIX}{symbol}");
        let progress = repo::get_setting(&self.db, &progress_key).await?;
        let pending: Vec<rollover::RolloverCandidate> = candidates
            .into_iter()
            .filter(|c| !confirmed_ts.contains(&c.ts))
            .filter(|c| {
                pending_ts.contains(&c.ts)
                    || progress.as_deref().map_or(true, |p| c.ts.as_str() > p)
            })
            .collect();
        if pending.is_empty() {
            return Ok(());
        }

        let prefix = contract_prefix(symbol);
        let search_started = Instant::now();
        let contracts = match crate::fetch::symbols::search_contracts(&self.client, &prefix).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(
                    symbol,
                    search_ms = search_started.elapsed().as_millis(),
                    "换月确认跳过（合约列表获取失败）: {e}"
                );
                return Ok(());
            }
        };
        let search_ms = search_started.elapsed().as_millis();
        let mut month_codes: Vec<String> = contracts
            .into_iter()
            .map(|r| r.code)
            .filter(|code| rollover::is_month_contract(code))
            .collect();
        month_codes.sort();
        month_codes.dedup();

        // 一次按最早断点估足抓取深度，避免对同一合约重复请求。
        let count = pending
            .iter()
            .map(|c| bars_needed_for(&c.before.datetime))
            .max()
            .unwrap_or(300)
            .max(300);
        let mut month_bars: HashMap<String, Vec<Kline>> = HashMap::new();
        let fetch_started = Instant::now();
        for code in &month_codes {
            match self.month_kline_cached(code, count).await {
                Ok(rows) => {
                    month_bars.insert(code.clone(), rows);
                }
                Err(e) => {
                    tracing::debug!("{code} 换月确认拉取失败（跳过）: {e}");
                }
            }
        }

        let fetch_ms = fetch_started.elapsed().as_millis();
        let confirm_started = Instant::now();
        let now = crate::analyze::time::now_display();
        let mut rows = Vec::new();
        let mut stale: Vec<(String, String)> = Vec::new();
        for c in &pending {
            match rollover::confirm_candidate(c, &month_bars) {
                Ok(rollover::ConfirmResult::Confirmed(from, to)) => {
                    if confirmed_pairs.contains(&(from.clone(), to.clone())) {
                        tracing::debug!("{symbol} 已记录过 {from} -> {to}，忽略重复点 @ {}", c.ts);
                        continue;
                    }
                    confirmed_pairs.insert((from.clone(), to.clone()));
                    tracing::info!("{symbol} 识别换月 {from} -> {to} @ {}", c.ts);
                    rows.push(rollover_row(
                        symbol,
                        &c.ts,
                        Some(&from),
                        Some(&to),
                        true,
                        &now,
                    ));
                }
                Ok(rollover::ConfirmResult::NotRollover) => {
                    tracing::debug!("{symbol} 候选断点 {} 判定为普通断点", c.ts);
                    if pending_ts.contains(&c.ts) {
                        stale.push((symbol.to_string(), c.ts.clone()));
                    }
                }
                Ok(rollover::ConfirmResult::InsufficientData) => {
                    if candidate_within_retention(&c.ts) {
                        tracing::debug!("{symbol} 候选断点 {} 月合约数据不足，保留待确认", c.ts);
                        rows.push(rollover_row(symbol, &c.ts, None, None, false, &now));
                    } else {
                        tracing::debug!("{symbol} 候选断点 {} 数据不足且已超期，不再保留", c.ts);
                        if pending_ts.contains(&c.ts) {
                            stale.push((symbol.to_string(), c.ts.clone()));
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("{symbol} 候选断点 {} 确认失败: {e}", c.ts);
                    rows.push(rollover_row(symbol, &c.ts, None, None, false, &now));
                }
            }
        }
        let confirm_ms = confirm_started.elapsed().as_millis();
        let persist_started = Instant::now();
        // Work on the fetched history outside the symbol lock. Check that
        // both price/rollover history and progress still match before writing.
        let _scan_guard = if scan_gate_held {
            None
        } else {
            Some(self.scan_lock.read().await)
        };
        let symbol_lock = self.pipeline.symbol_locks().get(symbol);
        let _symbol_guard = symbol_lock.lock().await;
        if market_history_revision(&self.db, symbol).await? != revision
            || repo::get_setting(&self.db, &progress_key).await? != progress
        {
            tracing::debug!(
                symbol,
                "[ROLLOVER] history or progress changed; defer confirmation"
            );
            return Ok(());
        }
        let tx = self.db.begin().await?;
        for (sym, ts) in stale {
            repo::delete_symbol_rollover(&tx, &sym, &ts).await?;
        }
        repo::upsert_rollovers(&tx, rows).await?;

        let latest = pending.iter().map(|c| c.ts.as_str()).max().unwrap_or("");
        if !latest.is_empty() {
            let mut map = HashMap::new();
            map.insert(progress_key, latest.to_string());
            repo::set_settings(&tx, &map).await?;
        }
        tx.commit().await?;
        tracing::info!(
            target: "scan_perf",
            symbol,
            pending = pending.len(),
            contracts = month_codes.len(),
            contracts_with_bars = month_bars.len(),
            search_ms,
            fetch_ms,
            confirm_ms,
            persist_ms = persist_started.elapsed().as_millis(),
            "[ROLLOVER] confirmation complete"
        );
        Ok(())
    }

    async fn month_kline_cached(&self, code: &str, count: usize) -> Result<Vec<Kline>> {
        let fresh = {
            let guard = self.month_kline_cache.read().await;
            guard
                .get(code)
                .filter(|(at, cached_count, _)| {
                    at.elapsed() < MONTH_KLINE_CACHE_TTL && *cached_count >= count
                })
                .map(|(_, _, rows)| rows.clone())
        };
        if let Some(rows) = fresh {
            return Ok(rows);
        }
        let rows = self.data_source.fetch_minute(code, "5", count).await?;
        self.month_kline_cache
            .write()
            .await
            .insert(code.to_string(), (Instant::now(), count, rows.clone()));
        Ok(rows)
    }

    /// 取某级别的分析用 bar；派生数据不足时从原始 5m 现场聚合兜底。
    pub async fn bars_for(&self, symbol: &str, timeframe: &str) -> Result<Vec<Bar>> {
        Ok(self
            .shared_bars_for(symbol, timeframe)
            .await?
            .as_ref()
            .clone())
    }

    async fn bars_for_tail(
        &self,
        db: &impl ConnectionTrait,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Bar>> {
        // Preserve the existing insufficient-derived-history fallback decision.
        let limit = limit.map(|n| n.max(ATR_PERIOD + 2));
        let cutoff = repo::latest_raw_ts(db, symbol).await?.unwrap_or_default();
        let rows = repo::klines(db, symbol, timeframe, limit, Some(&cutoff)).await?;
        let mut bars: Vec<Bar> = rows
            .iter()
            .filter(|r| r.ts.as_str() <= cutoff.as_str())
            .filter_map(model_to_bar)
            .collect();
        let rollovers = repo::symbol_rollovers(db, symbol).await?;
        mark_rollover_bars(&mut bars, &rollovers, timeframe);
        if bars.len() >= ATR_PERIOD + 2 {
            return Ok(bars);
        }
        let tf = Timeframe::parse(timeframe).ok_or_else(|| anyhow!("不支持的级别 {timeframe}"))?;
        let raw = repo::raw_klines_tail(db, symbol, aggregation_raw_limit(tf, limit)).await?;
        let fetch_bars: Vec<Kline> = raw.iter().map(model_to_fetch).collect();
        let fallback: Vec<Bar> = aggregate(&fetch_bars, tf)
            .iter()
            .filter(|r| r.datetime.as_str() <= cutoff.as_str())
            .filter_map(fetch_to_bar)
            .collect();
        if fallback.len() > bars.len() {
            bars = fallback;
            mark_rollover_bars(&mut bars, &rollovers, timeframe);
        }
        Ok(bars)
    }

    /// Manual levels use at most the last 30 bars (role, ATR20 and volume21).
    /// Keep the existing derived-data fallback when there are too few rows.
    async fn manual_level_bars(&self, symbol: &str, timeframe: &str) -> Result<Vec<Bar>> {
        let cutoff = repo::latest_raw_ts(&self.db, symbol)
            .await?
            .unwrap_or_default();
        let rows = repo::klines(
            &self.db,
            symbol,
            timeframe,
            Some(crate::analyze::manual_level::ROLE_WINDOW),
            Some(&cutoff),
        )
        .await?;
        if rows.len() >= ATR_PERIOD + 2 {
            return Ok(rows.iter().filter_map(model_to_bar).collect());
        }
        let mut bars = self
            .bars_for_tail(
                &self.db,
                symbol,
                timeframe,
                Some(crate::analyze::manual_level::ROLE_WINDOW),
            )
            .await?;
        let excess = bars
            .len()
            .saturating_sub(crate::analyze::manual_level::ROLE_WINDOW);
        bars.drain(..excess);
        Ok(bars)
    }

    /// 图表数据：5m 读原始库；15m/60m 优先读派生缓存；其余级别现场聚合。
    pub async fn get_klines(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
    ) -> Result<Vec<KlineDto>> {
        Self::read_chart_rows(&self.db, symbol, timeframe, limit, None).await
    }

    async fn timed_chart_rows(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
        trace_id: &str,
    ) -> Result<(Vec<KlineDto>, i64)> {
        use crate::storage::cache_revisions::{market_series_boundary, market_series_revisions};
        use history_reads::BarHistoryStamp;
        let tf = Timeframe::parse(timeframe).ok_or_else(|| anyhow!("不支持的级别 {timeframe}"))?;
        let timeframe = tf.as_str();
        let waiting = Instant::now();
        let mut slot = match limit.filter(|limit| *limit <= 1200) {
            Some(limit) => Some(
                self.chart_history
                    .lock((symbol.to_owned(), format!("{timeframe}/{limit}")))
                    .await,
            ),
            None => None,
        };
        let started = Instant::now();
        let conn = self.chart_db.begin().await?;
        tracing::info!(
            trace_id,
            slot_wait_ms = started.duration_since(waiting).as_millis(),
            acquire_ms = started.elapsed().as_millis(),
            "K线数据库连接就绪"
        );
        let revision = market_history_revision(&conn, symbol).await?;
        let stamp = if slot.is_some() {
            let (revisions, visible) = if matches!(tf, Timeframe::M15 | Timeframe::M60) {
                let view = market_series_boundary(&conn, symbol, timeframe).await?;
                (view.versions, view.visible)
            } else {
                (
                    market_series_revisions(&conn, symbol, timeframe).await?,
                    None,
                )
            };
            let uses_raw = tf != Timeframe::M5 && visible.is_none();
            Some(BarHistoryStamp::new(revisions, visible, uses_raw))
        } else {
            None
        };
        if let (Some(stamp), Some(Some((cached, rows)))) = (&stamp, slot.as_deref()) {
            if cached == stamp {
                conn.commit().await?;
                return Ok((rows.as_ref().clone(), revision));
            }
        }
        let rows = Self::read_chart_rows(&conn, symbol, timeframe, limit, Some(trace_id)).await?;
        conn.commit().await?;
        if let (Some(slot), Some(stamp)) = (slot.as_deref_mut(), stamp) {
            *slot = Some((stamp, Arc::new(rows.clone())));
        }
        Ok((rows, revision))
    }

    async fn read_chart_rows(
        db: &impl ConnectionTrait,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
        trace_id: Option<&str>,
    ) -> Result<Vec<KlineDto>> {
        let tf = Timeframe::parse(timeframe).ok_or_else(|| anyhow!("不支持的级别 {timeframe}"))?;
        let sql_started = Instant::now();
        let rollovers = repo::symbol_rollovers(db, symbol).await?;
        if tf == Timeframe::M5 {
            let rows = match trace_id {
                Some(trace) => {
                    repo::profiled_chart_klines(db, symbol, "5m", limit, None, false, trace).await?
                }
                None => repo::klines(db, symbol, "5m", limit, None).await?,
            };
            log_chart_sql(trace_id, sql_started, rows.len());
            return Ok(mark_rollover_models(rows, &rollovers, "5m"));
        }
        let raw_cutoff = repo::latest_raw_ts(db, symbol).await?.unwrap_or_default();
        if matches!(tf, Timeframe::M15 | Timeframe::M60) {
            // 截止时间和数量都下推到 SQL；派生库尾部的未闭合桶不能挤占显示数量。
            let rows = match trace_id {
                Some(trace) => {
                    repo::profiled_chart_klines(
                        db,
                        symbol,
                        tf.as_str(),
                        limit,
                        Some(&raw_cutoff),
                        false,
                        trace,
                    )
                    .await?
                }
                None => repo::klines(db, symbol, tf.as_str(), limit, Some(&raw_cutoff)).await?,
            };
            if !rows.is_empty() {
                log_chart_sql(trace_id, sql_started, rows.len());
                return Ok(mark_rollover_models(rows, &rollovers, tf.as_str()));
            }
        }
        // Two spare buckets cover a truncated leading bucket and the unfinished
        // trailing bucket. Even a full trading day contains at most 288 5m bars.
        let raw_limit = aggregation_raw_limit(tf, limit);
        let raw = match trace_id {
            Some(trace) => {
                repo::profiled_chart_klines(db, symbol, "5m", raw_limit, None, true, trace).await?
            }
            None => repo::raw_klines_tail(db, symbol, raw_limit).await?,
        };
        log_chart_sql(trace_id, sql_started, raw.len());
        let aggregate_started = Instant::now();
        let large_read = raw.len() >= 4096 && trace_id.is_some();
        let symbol = symbol.to_owned();
        let build = move || {
            let bars: Vec<Kline> = raw.iter().map(model_to_fetch).collect();
            let derived = aggregate(&bars, tf);
            let mut bars: Vec<Bar> = derived
                .iter()
                .filter(|r| r.datetime <= raw_cutoff)
                .filter_map(fetch_to_bar)
                .collect();
            mark_rollover_bars(&mut bars, &rollovers, tf.as_str());
            bars.iter()
                .map(|b| bar_to_kline_dto(&symbol, tf.as_str(), "derived", b))
                .collect()
        };
        let rows: Vec<KlineDto> = if large_read {
            let permit = CHART_AGGREGATION.acquire().await?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                build()
            })
            .await?
        } else {
            build()
        };
        if let Some(trace_id) = trace_id {
            tracing::info!(
                trace_id,
                aggregate_ms = aggregate_started.elapsed().as_millis(),
                "K线聚合完成"
            );
        }
        Ok(apply_limit_dto(rows, limit))
    }

    /// 图表专用K线入口：正式库只读天勤数据；天勤不可用时，新浪数据只在内存中临时拼接显示。
    /// 该路径绝不调用 RawPipeline，因此不会污染本地5m、15m、60m数据。
    pub async fn get_chart_klines(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
        trace_id: &str,
    ) -> Result<ChartKlineResponse> {
        let started = Instant::now();
        let config = self.config().await;
        tracing::info!(trace_id, elapsed_ms = started.elapsed().as_millis(), primary = %config.data_source.primary_source, "K线服务配置读取完成");
        let primary_is_tq = config.data_source.primary_source == "tqsdk";
        if !primary_is_tq {
            let (rows, revision) = self
                .timed_chart_rows(symbol, timeframe, limit, trace_id)
                .await?;
            tracing::info!(
                trace_id,
                elapsed_ms = started.elapsed().as_millis(),
                rows = rows.len(),
                "K线本地数据库查询完成"
            );
            return Ok(ChartKlineResponse {
                rows,
                series_revision: Some(revision),
                status: if config.data_source.primary_source == "offline" {
                    "offline_snapshot"
                } else {
                    "tqsdk"
                }
                .to_string(),
                message: if config.data_source.primary_source == "offline" {
                    "冻结的本地研究快照".into()
                } else {
                    String::new()
                },
                partial_bar: None,
            });
        }

        self.live_chart.request(symbol);

        let tq_ready = self.data_source.tq_is_available();
        if !tq_ready {
            self.data_source.request_chart_health_probe().await;
        }
        tracing::info!(
            trace_id,
            elapsed_ms = started.elapsed().as_millis(),
            tq_ready,
            "K线天勤健康检查完成"
        );

        if tq_ready {
            let recovery_pending = self.chart_fallback_cache.lock().await.contains_key(symbol);
            if recovery_pending {
                self.request_chart_recovery(symbol).await;
            }

            let (rows, revision) = self
                .timed_chart_rows(symbol, timeframe, limit, trace_id)
                .await?;
            tracing::info!(
                trace_id,
                elapsed_ms = started.elapsed().as_millis(),
                rows = rows.len(),
                "K线本地数据库查询完成"
            );
            let mut partial_bar = None;
            let now = chrono::Local::now();
            if crate::scheduler::is_symbol_trading_time(symbol, &now) {
                if let Some(p) = self.get_partial_kline(symbol, timeframe).await {
                    let latest_closed = rows.last().map(|r| r.ts.as_str());
                    if latest_closed.map_or(true, |last_ts| p.ts.as_str() > last_ts) {
                        partial_bar = Some(p);
                    }
                }
            }
            tracing::info!(
                trace_id,
                elapsed_ms = started.elapsed().as_millis(),
                has_partial = partial_bar.is_some(),
                "K线未完成柱检查完成"
            );

            return Ok(ChartKlineResponse {
                rows,
                series_revision: Some(revision),
                status: if recovery_pending {
                    "tqsdk_recovery_pending".to_string()
                } else {
                    "tqsdk".to_string()
                },
                message: if partial_bar.is_none()
                    && crate::scheduler::is_symbol_trading_time(symbol, &now)
                    && !recovery_pending
                {
                    "历史数据已获取，实时柱正在准备；就绪后自动推送更新。".into()
                } else {
                    if recovery_pending {
                        "天勤已恢复，正在后台补齐缺口；当前显示已入库历史。".into()
                    } else {
                        String::new()
                    }
                },
                partial_bar,
            });
        }

        if !config.data_source.fallback_enabled {
            let (rows, revision) = self
                .timed_chart_rows(symbol, timeframe, limit, trace_id)
                .await?;
            tracing::info!(
                trace_id,
                elapsed_ms = started.elapsed().as_millis(),
                rows = rows.len(),
                "K线数据源不可用，读取本地历史完成"
            );
            let mut partial_bar = None;
            let now = chrono::Local::now();
            if crate::scheduler::is_symbol_trading_time(symbol, &now) {
                if let Some(p) = self.get_partial_kline(symbol, timeframe).await {
                    let latest_closed = rows.last().map(|r| r.ts.as_str());
                    if latest_closed.map_or(true, |last_ts| p.ts.as_str() > last_ts) {
                        partial_bar = Some(p);
                    }
                }
            }
            return Ok(ChartKlineResponse {
                rows,
                series_revision: Some(revision),
                status: "tq_unavailable".to_string(),
                message: "天勤暂不可用，已关闭新浪临时图表回退；当前仅显示本地最后一段数据。"
                    .to_string(),
                partial_bar,
            });
        }

        // 新浪桥接变慢时先展示正式库中的历史K线，避免图表被外部请求卡住。
        tracing::info!(
            trace_id,
            elapsed_ms = started.elapsed().as_millis(),
            "K线新浪临时回退开始"
        );
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.get_chart_klines_from_sina(symbol, timeframe, limit),
        )
        .await
        {
            Ok(Ok(response)) => {
                tracing::info!(
                    trace_id,
                    elapsed_ms = started.elapsed().as_millis(),
                    rows = response.rows.len(),
                    "K线新浪临时回退完成"
                );
                Ok(response)
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    trace_id,
                    symbol,
                    timeframe,
                    elapsed_ms = started.elapsed().as_millis(),
                    "新浪临时图表获取失败，回退本地历史K线: {error:#}"
                );
                self.local_chart_fallback(symbol, timeframe, limit, trace_id)
                    .await
            }
            Err(_) => {
                tracing::warn!(
                    trace_id,
                    symbol,
                    timeframe,
                    elapsed_ms = started.elapsed().as_millis(),
                    "新浪临时图表超过2秒，回退本地历史K线"
                );
                self.local_chart_fallback(symbol, timeframe, limit, trace_id)
                    .await
            }
        }
    }

    async fn local_chart_fallback(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
        trace_id: &str,
    ) -> Result<ChartKlineResponse> {
        let (rows, revision) = self
            .timed_chart_rows(symbol, timeframe, limit, trace_id)
            .await?;
        let latest = rows
            .last()
            .map(|row| row.ts.as_str())
            .unwrap_or("无本地数据");
        Ok(ChartKlineResponse {
            message: format!("实时数据源响应缓慢，当前显示本地已入库历史K线（截至 {latest}）；请勿作为实时行情使用。"),
            rows,
            series_revision: Some(revision),
            status: "tq_unavailable".to_string(),
            partial_bar: None,
        })
    }

    async fn get_chart_klines_from_sina(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
    ) -> Result<ChartKlineResponse> {
        let cached = {
            let cache = self.chart_fallback_cache.lock().await;
            cache
                .get(symbol)
                .filter(|entry| entry.fetched_at.elapsed() < CHART_FALLBACK_CACHE_TTL)
                .cloned()
        };

        let entry = if let Some(entry) = cached {
            entry
        } else {
            let bars_5m = self
                .client
                .fetch_minute(symbol, "5", CHART_FALLBACK_COUNT)
                .await?;
            let local = match (
                bars_5m.iter().map(|bar| bar.datetime.as_str()).min(),
                bars_5m.iter().map(|bar| bar.datetime.as_str()).max(),
            ) {
                (Some(first), Some(last)) => {
                    repo::raw_klines_window(&self.chart_db, symbol, first, last)
                        .await?
                        .iter()
                        .map(model_to_fetch)
                        .collect::<Vec<_>>()
                }
                _ => Vec::new(),
            };
            let (status, message) = compare_chart_sources(&local, &bars_5m);
            let entry = ChartFallbackCache {
                bars_5m,
                status,
                message,
                fetched_at: Instant::now(),
            };
            self.chart_fallback_cache
                .lock()
                .await
                .insert(symbol.to_string(), entry.clone());
            entry
        };

        let tf = Timeframe::parse(timeframe).ok_or_else(|| anyhow!("不支持的级别 {timeframe}"))?;
        let temp_bars = aggregate(&entry.bars_5m, tf);
        let source = "sina_temp";
        let mut temp_rows: Vec<KlineDto> = temp_bars
            .iter()
            .map(|bar| KlineDto {
                symbol: symbol.to_string(),
                timeframe: tf.as_str().to_string(),
                ts: bar.datetime.clone(),
                open: bar.open,
                high: bar.high,
                low: bar.low,
                close: bar.close,
                volume: bar.volume,
                hold: bar.hold,
                source: source.to_string(),
                rollover: false,
            })
            .collect();

        let mut local_rows =
            Self::read_chart_rows(&self.chart_db, symbol, timeframe, limit, None).await?;
        if let Some(first_temp_ts) = temp_rows.first().map(|row| row.ts.as_str()) {
            // 异常模式允许视觉拼接，但用新浪最近100根替换同时间窗口，避免重复时间戳。
            local_rows.retain(|row| row.ts.as_str() < first_temp_ts);
        }
        local_rows.append(&mut temp_rows);
        let rows = apply_limit_dto(local_rows, limit);

        let message = match entry.status.as_str() {
            "sina_consistent" => {
                format!(
                    "天勤暂不可用，新浪与本地天勤重叠K线基本一致（{}）；当前仅临时绘图，不写入本地库、不参与策略。",
                    entry.message
                )
            }
            "sina_mismatch" => {
                format!(
                    "天勤暂不可用，新浪与本地天勤数据不一致（{}）；图表前段为本地天勤，后段为新浪最近100根临时数据，仅供行情观察。",
                    entry.message
                )
            }
            _ => format!(
                "天勤暂不可用，缺少足够重叠数据完成一致性确认（{}）；当前新浪数据仅供临时观察。",
                entry.message
            ),
        };

        Ok(ChartKlineResponse {
            rows,
            series_revision: None,
            status: entry.status,
            message,
            partial_bar: None,
        })
    }

    /// 获取今日开盘以来的分时图数据（基于 1 分钟序列与实时均价聚合）
    pub async fn get_intraday_chart(&self, symbol: &str) -> Result<IntradayChartResponse> {
        let quotes = self
            .data_source
            .fetch_quotes(&[symbol.to_string()])
            .await
            .unwrap_or_default();
        let prev_settle = quotes.get(symbol).map(|q| q.prev_settle).unwrap_or(0.0);

        let period = if self.data_source.tq_is_available() {
            "1m"
        } else {
            "1"
        };
        let klines = match self.data_source.fetch_minute_raw(symbol, period, 600).await {
            Ok(raw) if !raw.klines.is_empty() => raw.klines,
            _ => self.data_source.fetch_minute(symbol, period, 600).await?,
        };

        // 过滤超前于当前本地时间的未来幽灵 Bar（例如新浪夜盘后提前返回的次日 09:01 占位 Bar）
        let now_limit = chrono::Local::now().naive_local() + chrono::Duration::minutes(1);
        let klines: Vec<_> = klines
            .into_iter()
            .filter(|k| {
                if let Ok(dt) =
                    chrono::NaiveDateTime::parse_from_str(&k.datetime, "%Y-%m-%d %H:%M:%S")
                {
                    dt <= now_limit
                } else {
                    true
                }
            })
            .collect();

        if klines.is_empty() {
            return Ok(IntradayChartResponse {
                symbol: symbol.to_string(),
                prev_settle,
                points: Vec::new(),
            });
        }

        // 倒推寻找当前交易日的开盘起点（寻找相邻两根 bar 间隔超过 3 小时且发生于日盘收盘后的断档）
        let mut start_idx = 0;
        for i in (1..klines.len()).rev() {
            let prev_dt =
                chrono::NaiveDateTime::parse_from_str(&klines[i - 1].datetime, "%Y-%m-%d %H:%M:%S")
                    .ok();
            let curr_dt =
                chrono::NaiveDateTime::parse_from_str(&klines[i].datetime, "%Y-%m-%d %H:%M:%S")
                    .ok();
            if let (Some(p), Some(c)) = (prev_dt, curr_dt) {
                let diff_mins = (c - p).num_minutes();
                if diff_mins > 180 {
                    let p_hour = p.time().hour();
                    if (15..=18).contains(&p_hour) {
                        start_idx = i;
                        break;
                    }
                }
            }
        }

        let today_bars = &klines[start_idx..];

        let mut points = Vec::with_capacity(today_bars.len());
        let mut cum_volume = 0.0;
        let mut cum_turnover = 0.0;

        for bar in today_bars {
            cum_volume += bar.volume;
            let bar_avg = (bar.open + bar.high + bar.low + bar.close) / 4.0;
            cum_turnover += bar_avg * bar.volume;

            let avg_price = if cum_volume > 0.0 {
                cum_turnover / cum_volume
            } else {
                bar.close
            };

            points.push(IntradayPointDto {
                ts: bar.datetime.clone(),
                price: bar.close,
                avg_price,
                volume: bar.volume,
            });
        }

        // 若实时行情最新价有效，确保最后一根分时点价格与实时报价完全一致
        if let Some(q) = quotes.get(symbol) {
            if q.latest > 0.0 {
                if let Some(last_p) = points.last_mut() {
                    last_p.price = q.latest;
                }
            }
        }

        Ok(IntradayChartResponse {
            symbol: symbol.to_string(),
            prev_settle,
            points,
        })
    }

    /// 图表请求仅读取后台维护且未过期的完整实时柱，不请求桥接、不查历史、不现场补片。
    pub async fn get_partial_kline(&self, symbol: &str, timeframe: &str) -> Option<KlineDto> {
        let tf = Timeframe::parse(timeframe)?;
        if self.config().await.data_source.primary_source != "tqsdk"
            || !self.data_source.tq_is_available()
        {
            return None;
        }
        self.live_chart.request(symbol);
        let now = Local::now();
        if !crate::scheduler::is_symbol_trading_time(symbol, &now) {
            return None;
        }
        self.live_chart.get(symbol, tf, now.naive_local())
    }

    /// 当前周期长期趋势线：逐根 MA20 及方向，供图表叠加参考线使用。
    pub async fn trend_series(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
    ) -> Result<Vec<TrendPointDto>> {
        // MA direction also needs the preceding MA. Fetch its warmup together
        // with the visible tail instead of reading and calculating all history.
        let bars = self
            .bars_for_tail(
                &self.chart_db,
                symbol,
                timeframe,
                limit.map(|n| n.saturating_add(ATR_PERIOD)),
            )
            .await?;
        let ma = crate::analyze::indicators::ma_series(&bars, ATR_PERIOD);
        let mut out = Vec::with_capacity(bars.len());
        for i in 0..bars.len() {
            let Some(value) = ma[i] else {
                continue;
            };
            let prev = if i == 0 {
                value
            } else {
                ma[i - 1].unwrap_or(value)
            };
            let close = bars[i].close;
            let direction = if close > value && value > prev {
                "up"
            } else if close < value && value < prev {
                "down"
            } else {
                "neutral"
            };
            out.push(TrendPointDto {
                ts: format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:00",
                    bars[i].dt.year,
                    bars[i].dt.month,
                    bars[i].dt.day,
                    bars[i].dt.hour,
                    bars[i].dt.minute
                ),
                value,
                direction: direction.to_string(),
            });
        }
        Ok(apply_limit_dto(out, limit))
    }

    /// 全部品种的最新价与涨跌幅（供左侧品种列表展示）。
    pub async fn market_snapshot(&self) -> Result<Vec<MarketSnapshot>> {
        let symbols = repo::list_symbols(&self.db, false).await?;
        let mut out = Vec::with_capacity(symbols.len());
        for s in symbols {
            // 快照只需要“最新收盘价 + 上一交易日收盘价”，最近 200 根 5m 足够，
            // 不再把每个品种的全部K线读出来
            let rows = repo::klines(&self.db, &s.code, "5m", Some(200), None).await?;
            let (latest, change_pct) = Self::snapshot_stats(&rows);
            out.push(MarketSnapshot {
                code: s.code,
                latest,
                change_pct,
            });
        }
        Ok(out)
    }

    fn snapshot_stats(rows: &[klines::Model]) -> (Option<f64>, Option<f64>) {
        let fmt = "%Y-%m-%d %H:%M:%S";
        let mut by_day: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
        for r in rows {
            let Some(dt) = chrono::NaiveDateTime::parse_from_str(&r.ts, fmt).ok() else {
                continue;
            };
            let day = if dt.hour() >= 20 {
                (dt.date() + chrono::Days::new(1))
                    .format("%Y-%m-%d")
                    .to_string()
            } else {
                dt.date().format("%Y-%m-%d").to_string()
            };
            by_day.insert(day, r.close);
        }
        let Some(latest) = rows.last().map(|r| r.close) else {
            return (None, None);
        };
        if by_day.len() < 2 {
            return (Some(latest), None);
        }
        let days: Vec<&String> = by_day.keys().collect();
        let prev = by_day[days[days.len() - 2]];
        let pct = (latest - prev) / prev * 100.0;
        (Some(latest), Some(pct))
    }

    /// 实时现价快照：拉取启用品种的实时价（优先天勤，回退新浪）。
    /// 缺失/解析失败的品种返回 `latest: None`，由前端回退到库内旧数据。
    pub async fn realtime_quotes(&self) -> Result<Vec<MarketSnapshot>> {
        Ok(self.realtime_quotes_with_contracts(&[]).await?.0)
    }

    /// Fetch held contracts in the same market-data batch, but keep them separate
    /// from the enabled symbols used by chart aggregation and strategy scanning.
    pub async fn realtime_quotes_with_contracts(
        &self,
        contracts: &[String],
    ) -> Result<(Vec<MarketSnapshot>, Vec<MarketSnapshot>)> {
        // R5a: enabled symbols are read from the same cache as entry detection.
        let symbols = self.market_cache.symbols(&self.db).await?;
        let mut codes: Vec<String> = symbols
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.code.clone())
            .collect();
        for code in contracts {
            if !codes.iter().any(|c| c.eq_ignore_ascii_case(code)) {
                codes.push(code.clone());
            }
        }
        if codes.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let quotes = self.data_source.fetch_quotes(&codes).await?;
        let snapshot = |code: String| {
            let q = quotes.get(&code).or_else(|| {
                quotes
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(&code))
                    .map(|(_, quote)| quote)
            });
            MarketSnapshot {
                code,
                latest: q.map(|q| q.latest),
                change_pct: q.and_then(|q| q.change_pct),
            }
        };
        let enabled = symbols
            .iter()
            .filter(|s| s.enabled)
            .map(|s| snapshot(s.code.clone()))
            .collect();
        let held = contracts.iter().cloned().map(snapshot).collect();
        Ok((enabled, held))
    }

    /// 订阅数据源降级/恢复事件通知。
    pub fn subscribe_data_source_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::fetch::DataSourceEvent> {
        self.data_source.subscribe_events()
    }

    /// 获取当前生效的数据源展示名称（如 "天勤"、"新浪"、"天勤不可用"）
    pub async fn active_data_source_name(&self) -> String {
        let cfg = self.config().await;
        if cfg.data_source.primary_source == "sina" {
            "新浪".to_string()
        } else {
            let name = self.data_source.name();
            if name.contains("unavailable") {
                "天勤不可用".to_string()
            } else {
                "天勤".to_string()
            }
        }
    }

    /// 全品种扫描：15m 前向重放识别预警，插入 pattern_events 并推进在途事件。
    pub async fn run_scan(&self) -> Result<ScanResult> {
        let scan_lock_started = Instant::now();
        let _guard = self.scan_lock.write().await;
        let scan_lock_wait_ms = scan_lock_started.elapsed().as_millis();
        let data_lock_started = Instant::now();
        let _cycle_guard = self.data_cycle_lock.lock().await;
        tracing::info!(
            target: "scan_perf",
            scan_lock_wait_ms,
            data_lock_wait_ms = data_lock_started.elapsed().as_millis(),
            "[SCAN] full scan locks acquired"
        );
        self.run_scan_internal(true).await
    }

    /// Background maintenance has its own window and yields if scanning is busy.
    pub async fn try_scan_maintenance(&self, mode: CloseScanMode) -> Result<bool> {
        if !mode.uses_global_scan_locks() {
            self.sync_rollovers(false).await?;
            for symbol in repo::pattern_event_symbols(&self.db).await? {
                let Ok(_scan_guard) = self.scan_lock.try_read() else {
                    return Ok(true);
                };
                let lock = self.pipeline.symbol_locks().get(&symbol);
                let Ok(_symbol_guard) = lock.try_lock() else {
                    continue;
                };
                repo::delete_fast_pattern_events_by_symbol(&self.db, &symbol).await?;
                let events = repo::pattern_events_by_symbol(&self.db, &symbol, None).await?;
                self.cleanup_duplicate_event_rows(&events).await?;
            }
            return Ok(true);
        }
        let Ok(_scan_guard) = self.scan_lock.try_write() else {
            return Ok(false);
        };
        let Ok(_cycle_guard) = self.data_cycle_lock.try_lock() else {
            return Ok(false);
        };
        self.sync_rollovers(true).await?;
        repo::delete_fast_pattern_events(&self.db).await?;
        self.cleanup_duplicate_events().await?;
        Ok(true)
    }

    /// Read the full snapshot for the legacy round-completed event. Symbol
    /// workers already applied and published the individual scan changes.
    pub async fn scheduled_scan_snapshot(&self, scanned: i64) -> Result<ScanResult> {
        let signals = repo::all_pattern_events(&self.db).await?;
        let quality_by_event = crate::quality::store::display(&self.db, &signals).await;
        let active_count = signals
            .iter()
            .filter(|event| matches!(event.state.as_str(), "pending" | "triggered"))
            .count() as i64;
        let single_bars = self
            .active_single_bars
            .read()
            .await
            .values()
            .cloned()
            .collect();
        Ok(ScanResult {
            continuation_by_event: crate::storage::continuation::display(&self.db, &signals).await,
            energy_by_event: crate::storage::energy_regime::display(&self.db, &signals).await,
            summary: format!(
                "15m 定时兜底完成，检查 {scanned} 个品种，活跃事件 {active_count} 条。"
            ),
            scanned,
            active_count,
            signals,
            quality_by_event,
            new_warnings: Vec::new(),
            newly_triggered: Vec::new(),
            failed: Vec::new(),
            single_bars,
        })
    }

    /// 手工完整扫描：保留换月同步，但忙时立即拒绝，绝不在锁前排队。
    pub async fn run_scan_try(&self) -> Result<ScanResult> {
        let _guard = self
            .scan_lock
            .try_write()
            .map_err(|_| anyhow!("扫描进行中，请稍后再试"))?;
        let _cycle_guard = self
            .data_cycle_lock
            .try_lock()
            .map_err(|_| anyhow!("行情数据正在刷新，请稍后再试"))?;
        self.run_scan_internal(true).await
    }

    /// 手工快速扫描：跳过换月、try_lock防排队，定时任务会后台补换月
    pub async fn run_scan_fast(&self) -> Result<ScanResult> {
        let _guard = self
            .scan_lock
            .try_write()
            .map_err(|_| anyhow!("扫描进行中，请稍后再试"))?;
        let _cycle_guard = self
            .data_cycle_lock
            .try_lock()
            .map_err(|_| anyhow!("行情数据正在刷新，请稍后再试"))?;
        self.run_scan_internal(false).await
    }

    async fn run_scan_internal(&self, with_rollover: bool) -> Result<ScanResult> {
        if with_rollover {
            let started = Instant::now();
            self.sync_rollovers(true).await?;
            tracing::info!(
                target: "scan_perf",
                rollover_ms = started.elapsed().as_millis(),
                "[SCAN] rollover synchronization complete"
            );
        }
        let symbols = repo::list_symbols(&self.db, true).await?;
        self.run_scan_models(symbols, true, true, ScanResultMode::Full, None)
            .await
    }

    /// 天勤闭合事件快速路径：只扫描事件涉及的品种，不等待全市场最慢品种。
    pub async fn run_scan_symbols(&self, codes: &[String]) -> Result<ScanResult> {
        let _guard = self.scan_lock.write().await;
        let wanted: HashSet<&str> = codes.iter().map(String::as_str).collect();
        let symbols = repo::list_symbols(&self.db, true)
            .await?
            .into_iter()
            .filter(|symbol| wanted.contains(symbol.code.as_str()))
            .collect();
        self.run_scan_models(symbols, false, false, ScanResultMode::Full, None)
            .await
    }

    async fn run_event_scan_symbol(
        &self,
        symbol: &str,
        bar_end: &str,
        mode: CloseScanMode,
    ) -> Result<(Option<ScanResult>, bool)> {
        let scan_lock_started = Instant::now();
        // Full scans/rebuilds take the exclusive gate. Automatic scans in
        // symbol mode share it, then serialize only their symbol's history.
        let (_read_guard, _write_guard) = if mode.uses_global_scan_locks() {
            (None, Some(self.scan_lock.write().await))
        } else {
            (Some(self.scan_lock.read().await), None)
        };
        let scan_lock_wait_ms = scan_lock_started.elapsed().as_millis();
        let data_lock_started = Instant::now();
        let _cycle_guard = if mode.uses_global_scan_locks() {
            Some(self.data_cycle_lock.lock().await)
        } else {
            None
        };
        let data_lock_wait_ms = data_lock_started.elapsed().as_millis();
        let symbol_guard = self.pipeline.symbol_locks().get(symbol);
        let symbol_lock_started = Instant::now();
        let _symbol_guard = symbol_guard.lock().await;
        let symbol_lock_wait_ms = symbol_lock_started.elapsed().as_millis();
        let end = NaiveDateTime::parse_from_str(bar_end, "%Y-%m-%d %H:%M:%S")?;
        let missing = self.missing_closed_scan_inputs(symbol, end).await?;
        anyhow::ensure!(
            missing.is_empty(),
            "{symbol}/{bar_end} 缺少闭合 K 线 {missing:?}"
        );
        let history_started = Instant::now();
        let bars15 = self.shared_bars_for(symbol, "15m").await?;
        let history_ms = history_started.elapsed().as_millis();
        let symbols: Vec<_> = repo::list_symbols(&self.db, true)
            .await?
            .into_iter()
            .filter(|row| row.code == symbol)
            .collect();
        let Some(sym) = symbols.first() else {
            return Err(anyhow!("闭合事件扫描品种未启用: {symbol}"));
        };
        let tick = crate::precision::effective_tick(sym.tick_size, &sym.code, &sym.variety);
        let source = SharedSnapshot::closed(symbol, tick, bars15);
        let Some(target) = source.through_ts(bar_end) else {
            return Err(anyhow!(
                "闭合事件入库后未生成目标15m K线: {symbol}/{bar_end}"
            ));
        };
        let fingerprint = r3_history_fingerprint(target.view().bars15, tick);
        tracing::info!(
            target: "scan_perf",
            symbol,
            bar_end,
            ?mode,
            scan_lock_wait_ms,
            data_lock_wait_ms,
            symbol_lock_wait_ms,
            history_ms,
            rows = source.view().bars15.len(),
            history_fingerprint = %fingerprint,
            "[SCAN] closed event history ready"
        );
        // Late corrections must not advance event state on a prefix older
        // than the one already committed. Replay through that committed
        // endpoint only; later available candles still belong to other tasks.
        let cursor_key = format!("r3_scan_cursor_v1:{EVENT_LOGIC_VERSION}:{symbol}");
        let committed = repo::get_setting(&self.db, &cursor_key)
            .await?
            .and_then(|raw| serde_json::from_str::<R3ScanCursor>(&raw).ok());
        let snapshot = match committed.filter(|cursor| cursor.last_bar_end.as_str() > bar_end) {
            Some(cursor) => source
                .through_ts(&cursor.last_bar_end)
                .ok_or_else(|| anyhow!("{symbol} 已提交的扫描边界缺失: {}", cursor.last_bar_end))?,
            None => target,
        };
        if !repo::claim_scan_watermark(
            &self.db,
            symbol,
            "15m",
            bar_end,
            EVENT_LOGIC_VERSION,
            &fingerprint,
        )
        .await?
        {
            return Ok((None, true));
        }

        match self
            .run_scan_models(
                symbols,
                false,
                false,
                ScanResultMode::SymbolDelta,
                Some(snapshot),
            )
            .await
        {
            Ok(result) if result.scanned == 1 && result.failed.is_empty() => {
                repo::complete_scan_watermark(
                    &self.db,
                    symbol,
                    "15m",
                    bar_end,
                    EVENT_LOGIC_VERSION,
                    &fingerprint,
                )
                .await?;
                Ok((Some(result), false))
            }
            other => {
                // A successful call with insufficient bars is not a completed scan.
                // Release the watermark so the next closed event or scheduler retries.
                let _ = repo::release_scan_watermark(
                    &self.db,
                    symbol,
                    "15m",
                    bar_end,
                    EVENT_LOGIC_VERSION,
                    &fingerprint,
                )
                .await;
                match other {
                    Err(error) => Err(error),
                    Ok(result) => Err(anyhow!(
                        "15m事件扫描未完整完成: {symbol}/{bar_end}, scanned={}, failures={:?}",
                        result.scanned,
                        result.failed
                    )),
                }
            }
        }
    }

    async fn run_scan_models(
        &self,
        symbols: Vec<symbols::Model>,
        delete_fast_events: bool,
        cleanup_duplicates: bool,
        mode: ScanResultMode,
        preloaded: Option<SharedSnapshot>,
    ) -> Result<ScanResult> {
        let started = now_ts();
        let cfg = self.config().await;
        let min_score = cfg.notify.new_pattern_min_score;
        let mut failed: Vec<SymbolFailure> = Vec::new();
        let mut new_warnings: Vec<pattern_events::Model> = Vec::new();
        let mut newly_triggered: Vec<pattern_events::Model> = Vec::new();
        let mut signals: Vec<pattern_events::Model> = Vec::new();
        let mut scanned = 0i64;
        let mut single_bars: Vec<crate::analyze::model::SingleBarAlert> = Vec::new();

        if let Some(input) = &preloaded {
            anyhow::ensure!(
                input.view().state == BarState::Closed,
                "provisional bars cannot enter the closed scan"
            );
        }
        for sym in symbols {
            let history_started = Instant::now();
            let snapshot = match &preloaded {
                Some(input) if input.view().symbol == sym.code => input.clone(),
                _ => {
                    let bars = self.shared_bars_for(&sym.code, "15m").await?;
                    let tick = crate::precision::effective_tick(sym.tick_size, &sym.code, &sym.variety);
                    SharedSnapshot::closed(&sym.code, tick, bars)
                }
            };
            let market = snapshot.view();
            let bars15 = market.bars15;
            let tick = market.tick;
            let history_ms = history_started.elapsed().as_millis();
            if bars15.len() < ATR_PERIOD + 2 {
                failed.push(SymbolFailure {
                    symbol: sym.code,
                    reason: "K线数据不足".to_string(),
                });
                continue;
            }
            if let Some(sig) = crate::analyze::indicators::detect_bare_prev(&bars15) {
                let (kind_s, label) = match sig.kind {
                    crate::analyze::indicators::BareKind::Hammer => ("hammer", "下影锤"), // 长下影，实体在上
                    crate::analyze::indicators::BareKind::Needle => ("needle", "上影锤"), // 长上影，实体在下
                };
                let expire = crate::analyze::indicators::bare_expire_ts(&sig.bar_ts);
                single_bars.push(crate::analyze::model::SingleBarAlert {
                    symbol: sym.code.clone(),
                    timeframe: "15m".to_string(),
                    kind: kind_s.to_string(),
                    label: label.to_string(),
                    trigger_bar_ts: sig.bar_ts.clone(),
                    expire_bar_ts: expire,
                    price: sig.price,
                    high: sig.high,
                    low: sig.low,
                });
            }
            let history_hash = r3_history_fingerprint(bars15, tick);
            let watermark = if delete_fast_events {
                let latest = bars15.last().expect("bars15 length checked");
                let bar_end = latest.dt.to_bar_ts();
                // Include ALL historical 15m OHLCV and rollover flags in the
                // watermark; an older corrected bar must invalidate the scan.
                let fingerprint = history_hash.clone();
                if !repo::claim_scan_watermark(
                    &self.db,
                    &sym.code,
                    "15m",
                    &bar_end,
                    EVENT_LOGIC_VERSION,
                    &fingerprint,
                )
                .await?
                {
                    tracing::debug!(
                        "[SCAN_WATERMARK] {} {} duplicate_skipped=true",
                        sym.code,
                        bar_end
                    );
                    continue;
                }
                repo::delete_fast_pattern_events_by_symbol(&self.db, &sym.code).await?;
                Some((bar_end, fingerprint))
            } else {
                None
            };
            scanned += 1;
            // The persisted cursor skips already-scanned warning positions while
            // retaining the ENTIRE historical prefix for ATR/swings/N geometry.
            // A missing, malformed or invalidated cursor triggers a full replay.
            let cursor_key = format!("r3_scan_cursor_v1:{}:{}", EVENT_LOGIC_VERSION, sym.code);
            let mut events = repo::pattern_events_by_symbol(&self.db, &sym.code, None).await?;
            let existing_event_hash = r3_event_key_fingerprint(&events);
            let saved = repo::get_setting(&self.db, &cursor_key)
                .await?
                .and_then(|raw| serde_json::from_str::<R3ScanCursor>(&raw).ok());
            let from = r3_scan_start_index(&bars15, saved.as_ref(), tick, &existing_event_hash);
            tracing::info!(
                target: "scan_perf", symbol = %sym.code,
                bar_end = %bars15.last().expect("bars15 length checked").dt.to_bar_ts(),
                history_ms,
                total_bars = bars15.len(), replayed_warning_bars = bars15.len() - from,
                mode = if from == 0 { "full" } else { "incremental" },
                "[R3_SCAN] forward-only candidate range"
            );
            let replay_started = Instant::now();
            let candidates = if from == bars15.len() {
                Vec::new()
            } else {
                run_analysis(NPatternAnalyzer, &snapshot, from).await?
            };
            tracing::info!(
                target: "scan_perf", symbol = %sym.code,
                candidate_ms = replay_started.elapsed().as_millis(),
                "[R3_SCAN] candidate replay finished"
            );
            let mut seen: HashSet<(String, String)> = events
                .iter()
                .map(|e| (e.direction.clone(), e.warning_ts.clone()))
                .collect();
            let mut warning_insert_ms = 0;
            for c in candidates {
                let direction = if c.direction == Dir::Up { "up" } else { "down" };
                let warning_ts = bar_ts(&bars15[c.warning_index]);
                let key = (direction.to_string(), warning_ts);
                if seen.contains(&key) || has_similar_warning(&bars15, &c, &events)? {
                    continue;
                }
                let insert_started = Instant::now();
                let model = insert_warning_event(&self.db, &sym.code, &bars15, &c).await?;
                // Keep the read-only factor out of event rebuilds and research replays.
                crate::storage::energy_regime::observe_live(&self.db, &model).await;
                crate::storage::continuation::observe_live(&self.db, &model, &bars15[..=c.warning_index]).await;
                warning_insert_ms += insert_started.elapsed().as_millis();
                seen.insert(key);
                events.push(model.clone());
                new_warnings.push(model);
            }

            // The just inserted candidates are already in this vector; no
            // second SELECT of the entire symbol history is needed.
            let event_key_hash = r3_event_key_fingerprint(&events);
            // One O(N) index for all historical events instead of one O(N)
            // warning search per event. The cursor already proves the unchanged
            // prefix when `from == len`, including OHLCV and rollover flags.
            let mut bar_index: HashMap<String, usize> = HashMap::with_capacity(bars15.len());
            for (index, bar) in bars15.iter().enumerate() {
                // Preserve the old `.position()` behavior even if malformed
                // historical data somehow contains a duplicate timestamp.
                bar_index.entry(bar_ts(bar)).or_insert(index);
            }
            let latest_bar_ts = bars15.last().expect("bars15 length checked").dt.to_bar_ts();
            let unchanged_history = from == bars15.len();
            let mut prepared_replay: Option<PreparedEventReplay> = None;
            let mut replay_skipped = 0usize;
            let mut lifecycle_updated = 0usize;
            let symbol_event_count = events.len();
            // Only this symbol's changed events are needed by the closed-bar
            // realtime delta. The full-scan API still returns every event.
            let newly_inserted_ids: HashSet<i64> = if mode == ScanResultMode::SymbolDelta {
                new_warnings.iter().map(|w| w.id).collect()
            } else {
                HashSet::new()
            };
            let lifecycle_started = Instant::now();
            for event in events {
                let was_triggered = event.trigger_ts.is_some();
                let had_trigger_bar = event.trigger_bar_ts.is_some();
                let skip_replay = unchanged_history
                    && event.state == "triggered"
                    && event.last_advance_ts.as_deref() == Some(latest_bar_ts.as_str());
                if skip_replay {
                    replay_skipped += 1;
                }
                let mut replayed = EventReplayWrite {
                    changed: false,
                    was_triggered,
                    had_trigger_bar,
                    event,
                };
                if !skip_replay {
                    if let Some(&warning_index) = bar_index.get(&replayed.event.warning_ts) {
                        let result = persist_event_replay(&self.db, replayed.event, |current| {
                            if matches!(current.state.as_str(), "pending" | "triggered")
                                && prepared_replay.is_none()
                            {
                                prepared_replay = Some(PreparedEventReplay::new(&sym.code, bars15));
                            }
                            advance_event_model_indexed(
                                current,
                                bars15,
                                warning_index,
                                prepared_replay.as_ref(),
                            )
                        })
                        .await?;
                        let Some(result) = result else { continue };
                        replayed = result;
                    }
                }
                let EventReplayWrite {
                    event: e,
                    changed,
                    was_triggered,
                    had_trigger_bar,
                } = replayed;
                lifecycle_updated += usize::from(changed);
                // Quote-triggered events may already have trigger_ts before
                // the first closed 15m bar is available.  Retry only this
                // event when its trigger bar becomes available or its
                // champion prediction is missing; never run a full backfill
                // from the scan/UI hot path.
                let needs_prediction = if e.state == "triggered"
                    && e.trigger_ts.is_some()
                    && e.trigger_bar_ts.is_some()
                {
                    crate::v2::prediction::needs_prediction(&self.db, e.id)
                        .await
                        .unwrap_or(false)
                } else {
                    false
                };
                let mut prediction_refreshed = false;
                if e.trigger_ts.is_some()
                    && e.trigger_bar_ts.is_some()
                    && ((!was_triggered && e.trigger_ts.is_some())
                        || (!had_trigger_bar && e.trigger_bar_ts.is_some())
                        || needs_prediction)
                {
                    match crate::v2::prediction::predict_event(&self.db, &e, &bars15).await {
                        Ok(updated) => prediction_refreshed = updated > 0,
                        Err(error) => {
                            tracing::warn!(event_id = e.id, "V2 实时预测写入失败: {error:#}");
                        }
                    }
                    if !was_triggered {
                        newly_triggered.push(e.clone());
                    }
                }
                if mode == ScanResultMode::Full
                    || changed
                    || prediction_refreshed
                    || newly_inserted_ids.contains(&e.id)
                {
                    signals.push(e);
                }
            }
            tracing::info!(
                target: "scan_perf", symbol = %sym.code,
                total_events = symbol_event_count, replay_skipped, lifecycle_updated,
                warning_insert_ms,
                lifecycle_ms = lifecycle_started.elapsed().as_millis(),
                replay_input_bars = prepared_replay.as_ref().map_or(0, |p| p.raw.len()),
                "[R4B_LIFECYCLE] per-symbol lifecycle pass finished"
            );
            // Never advance the cursor before event lifecycle and V2 prediction
            // attempts have finished. A failed SQL write must leave it retryable.
            let cursor = R3ScanCursor {
                last_bar_end: bars15.last().expect("bars15 length checked").dt.to_bar_ts(),
                history_hash,
                event_key_hash,
            };
            let mut settings = HashMap::new();
            settings.insert(cursor_key, serde_json::to_string(&cursor)?);
            let persist_started = Instant::now();
            repo::set_settings(&self.db, &settings).await?;
            if let Some((bar_end, fingerprint)) = watermark {
                repo::complete_scan_watermark(
                    &self.db,
                    &sym.code,
                    "15m",
                    &bar_end,
                    EVENT_LOGIC_VERSION,
                    &fingerprint,
                )
                .await?;
            }
            tracing::info!(
                target: "scan_perf",
                symbol = %sym.code,
                bar_end = %cursor.last_bar_end,
                history_fingerprint = %cursor.history_hash,
                cursor_write_ms = persist_started.elapsed().as_millis(),
                "[SCAN] cursor persisted"
            );
        }

        if cleanup_duplicates {
            self.cleanup_duplicate_events().await?;
        }
        let result_started = Instant::now();
        // The event-triggered 15m path is a delta, never a full-market snapshot.
        // Manual and scheduled scans preserve the legacy full ScanResult contract.
        if mode == ScanResultMode::Full {
            signals = repo::all_pattern_events(&self.db).await?;
        }
        let finished = now_ts();
        let active_count = if mode == ScanResultMode::SymbolDelta {
            repo::count_active_pattern_events(&self.db).await? as i64
        } else {
            signals
                .iter()
                .filter(|e| matches!(e.state.as_str(), "pending" | "triggered"))
                .count() as i64
        };
        let summary = if mode == ScanResultMode::SymbolDelta {
            format!(
                "15m闭合事件增量扫描：扫描 {scanned} 个品种，本轮 {} 条事件变化；全市场活跃事件 {active_count} 条。",
                signals.len()
            )
        } else {
            build_scan_summary(
                &started,
                &finished,
                scanned,
                active_count,
                min_score,
                &signals,
                &failed,
            )
        };
        {
            let mut cache = self.active_single_bars.write().await;
            for sb in &single_bars {
                cache.insert(sb.symbol.clone(), sb.clone());
            }
            let now_str = crate::analyze::time::now_display();
            cache.retain(|_, v| v.expire_bar_ts > now_str);
            *self.last_single_bar_detect.write().await = Some(std::time::Instant::now());
        }

        let quality_by_event = crate::quality::store::display(&self.db, &signals).await;
        tracing::info!(
            target: "scan_perf",
            mode = if mode == ScanResultMode::SymbolDelta { "delta" } else { "full" },
            event_rows = signals.len(), active_count,
            result_ms = result_started.elapsed().as_millis(),
            "[R4C_RESULT] scan result assembled"
        );
        Ok(ScanResult {
            continuation_by_event: crate::storage::continuation::display(&self.db, &signals).await,
            energy_by_event: crate::storage::energy_regime::display(&self.db, &signals).await,
            quality_by_event,
            scanned,
            active_count,
            summary,
            signals,
            new_warnings,
            newly_triggered,
            failed,
            single_bars,
        })
    }

    /// 获取当前仍处于活跃有效期的单K（上影锤/下影锤）形态列表
    pub async fn get_active_single_bars(
        &self,
    ) -> Result<Vec<crate::analyze::model::SingleBarAlert>> {
        let now_str = crate::analyze::time::now_display();
        {
            let mut cache = self.active_single_bars.write().await;
            cache.retain(|_, v| v.expire_bar_ts > now_str);
            if !cache.is_empty() {
                return Ok(cache.values().cloned().collect());
            }
        }
        if let Some(last) = *self.last_single_bar_detect.read().await {
            if last.elapsed() < std::time::Duration::from_secs(60) {
                let cache = self.active_single_bars.read().await;
                return Ok(cache.values().cloned().collect());
            }
        }

        // 缓存为空且距上次检测超过 60 秒时（例如服务刚重启），尝试从已启用品种的最新15m K线直接检测
        *self.last_single_bar_detect.write().await = Some(std::time::Instant::now());
        let symbols = repo::list_symbols(&self.db, true).await?;
        let mut results = Vec::new();
        for sym in symbols {
            if let Ok(bars15) = self.bars_for(&sym.code, "15m").await {
                if bars15.len() >= ATR_PERIOD + 2 {
                    if let Some(sig) = crate::analyze::indicators::detect_bare_prev(&bars15) {
                        let expire = crate::analyze::indicators::bare_expire_ts(&sig.bar_ts);
                        if expire > now_str {
                            let (kind_s, label) = match sig.kind {
                                crate::analyze::indicators::BareKind::Hammer => {
                                    ("hammer", "下影锤")
                                }
                                crate::analyze::indicators::BareKind::Needle => {
                                    ("needle", "上影锤")
                                }
                            };
                            results.push(crate::analyze::model::SingleBarAlert {
                                symbol: sym.code,
                                timeframe: "15m".to_string(),
                                kind: kind_s.to_string(),
                                label: label.to_string(),
                                trigger_bar_ts: sig.bar_ts,
                                expire_bar_ts: expire,
                                price: sig.price,
                                high: sig.high,
                                low: sig.low,
                            });
                        }
                    }
                }
            }
        }
        let mut cache = self.active_single_bars.write().await;
        for sb in &results {
            cache.insert(sb.symbol.clone(), sb.clone());
        }
        Ok(results)
    }

    /// 清理历史遗留的重复事件：与复盘统计去重同口径，族内只保留首见一条，
    /// 其余物理删除，保证K线右侧与复盘明细不会再出现被去重信号。
    async fn cleanup_duplicate_events(&self) -> Result<usize> {
        let events = repo::all_pattern_events(&self.db).await?;
        self.cleanup_duplicate_event_rows(&events).await
    }

    async fn cleanup_duplicate_event_rows(
        &self,
        events: &[pattern_events::Model],
    ) -> Result<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        let mut symbols_with_events: Vec<&str> = Vec::new();
        for e in events {
            if !symbols_with_events.contains(&e.symbol.as_str()) {
                symbols_with_events.push(e.symbol.as_str());
            }
        }
        let mut warning_bar_index: outcome::WarningBarIndex = HashMap::new();
        for symbol in symbols_with_events {
            let bars = self.bars_for(symbol, "15m").await?;
            for (idx, bar) in bars.iter().enumerate() {
                warning_bar_index.insert((symbol.to_string(), bar_ts(bar)), idx);
            }
        }
        let ids = duplicate_event_ids(events, &warning_bar_index);
        let mut deleted = 0usize;
        for id in ids {
            repo::delete_pattern_event(&self.db, id).await?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// 清空旧事件后按当前全部 15m K 线重建：前向识别预警并插入，
    /// 再把每个事件推进到现在的真实状态（触发/失效/已了结）。
    pub async fn rebuild_events(&self) -> Result<usize> {
        let _guard = self.scan_lock.write().await;
        let mut inserted = 0;
        for sym in repo::list_symbols(&self.db, true).await? {
            self.pipeline.rebuild_derived(&sym.code).await?;
            let history = self.shared_bars_for(&sym.code, "15m").await?;
            let tick = crate::precision::effective_tick(sym.tick_size, &sym.code, &sym.variety);
            let snapshot = SharedSnapshot::closed(&sym.code, tick, history);
            let bars = snapshot.view().bars15;
            for c in run_analysis(NPatternAnalyzer, &snapshot, 0).await? {
                let dir = if c.direction == Dir::Up { "up" } else { "down" };
                let warning = bar_ts(&bars[c.warning_index]);
                if repo::pattern_event_by_warning(&self.db, &sym.code, dir, &warning)
                    .await?
                    .is_none()
                {
                    insert_warning_event(&self.db, &sym.code, bars, &c).await?;
                    inserted += 1;
                }
            }
            for old in repo::pattern_events_by_symbol(&self.db, &sym.code, None).await? {
                persist_event_replay(&self.db, old, |event| advance_event_model(event, bars))
                    .await?;
            }
        }
        Ok(inserted)
    }

    /// 复盘页“刷新”：只推进在途事件，不重新识别新预警。
    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn refresh_outcomes(&self) -> Result<OutcomeRefresh> {
        let _scan_guard = self.scan_lock.write().await;
        repo::delete_fast_pattern_events(&self.db).await?;
        let events = repo::all_pattern_events(&self.db).await?;
        let mut by_symbol: HashMap<String, Vec<pattern_events::Model>> = HashMap::new();
        for e in events {
            if matches!(e.state.as_str(), "pending" | "triggered") {
                by_symbol.entry(e.symbol.clone()).or_default().push(e);
            }
        }
        let mut updated = 0usize;
        for (symbol, list) in by_symbol {
            let bars15 = self.bars_for(&symbol, "15m").await?;
            for e in list {
                if persist_event_replay(&self.db, e, |event| advance_event_model(event, &bars15))
                    .await?
                    .is_some_and(|result| result.changed)
                {
                    updated += 1;
                }
            }
        }
        Ok(OutcomeRefresh { updated })
    }

    /// 复盘统计：直接汇总 pattern_events，不再回放补标。
    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn review_stats(
        &self,
        dimension: &str,
        scope: &str,
        version: Option<&str>,
        score_min: Option<f64>,
        score_max: Option<f64>,
    ) -> Result<outcome::ReviewStats> {
        let events = repo::all_pattern_events(&self.db).await?;
        let symbols = repo::list_symbols(&self.db, false).await?;
        let tick_by_symbol: HashMap<String, f64> = symbols
            .iter()
            .map(|sym| {
                (
                    sym.code.clone(),
                    crate::precision::effective_tick(sym.tick_size, &sym.code, &sym.variety),
                )
            })
            .collect();
        let rows: Vec<outcome::StatRow> = events
            .iter()
            .filter_map(|e| {
                if let Some(v) = version {
                    if EVENT_LOGIC_VERSION != v {
                        return None;
                    }
                }
                stat_row_from(e, tick_by_symbol.get(&e.symbol).copied())
            })
            .filter(|r| score_in_range(r.score, score_min, score_max))
            .collect();
        let symbols_with_events: HashSet<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
        let mut warning_bar_index: outcome::WarningBarIndex = HashMap::new();
        for sym in symbols
            .iter()
            .filter(|s| symbols_with_events.contains(s.code.as_str()))
        {
            let bars = self.bars_for(&sym.code, "15m").await?;
            for (idx, bar) in bars.iter().enumerate() {
                warning_bar_index.insert((sym.code.clone(), bar_ts(bar)), idx);
            }
        }
        Ok(outcome::aggregate_stats_scoped_with_bar_index(
            &rows,
            outcome::GroupBy::parse(dimension),
            outcome::StatsScope::parse(scope),
            &warning_bar_index,
        ))
    }

    /// 最近信号明细（复盘页明细表）：真实事件，按预警时间倒序（同时间按 event_id 倒序）。
    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn recent_outcomes(
        &self,
        limit: usize,
        filter: &OutcomeFilter,
    ) -> Result<Vec<OutcomeDetail>> {
        self.recent_review_rows(limit, filter).await
    }

    /// 复盘跳转K线图：按 event_id 返回完整事件 + 真实结局。
    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn review_signal(&self, event_id: i64) -> Result<Option<ReviewSignalDetail>> {
        let Some(row) = repo::pattern_event_by_id(&self.db, event_id).await? else {
            return Ok(None);
        };
        let symbols = repo::list_symbols(&self.db, false).await?;
        let tick = symbols.iter().find_map(|sym| {
            (sym.code == row.symbol)
                .then(|| crate::precision::effective_tick(sym.tick_size, &sym.code, &sym.variety))
        });
        let mut outcome = outcome_detail_from(&row, tick);
        let bars = self.bars_for(&row.symbol, "15m").await?;
        self.fill_review_scores(&row, &bars, tick.unwrap_or(0.), &mut outcome)
            .await;
        let atr20 = crate::analyze::indicators::atr(&bars, ATR_PERIOD);
        let index_by_ts: HashMap<String, usize> = bars
            .iter()
            .enumerate()
            .map(|(i, b)| (bar_ts(b), i))
            .collect();
        fill_leg_detail(&mut outcome, &bars, &atr20, &index_by_ts);
        let outcome = Some(outcome);
        let annotations = repo::signal_annotations_for_event(&self.db, event_id)
            .await?
            .into_iter()
            .map(|a| SignalAnnotationDto {
                id: a.id,
                event_id: a.event_id,
                content: a.content,
                created_at: a.created_at,
            })
            .collect();
        let opened = repo::signal_decision(&self.db, event_id)
            .await?
            .map(|d| d.opened);
        Ok(Some(ReviewSignalDetail {
            event: row,
            outcome,
            annotations,
            opened,
        }))
    }

    /// K线右侧卡片：读取单个信号的批注与开仓记录。
    pub async fn signal_user_data(&self, event_id: i64) -> Result<SignalUserData> {
        let annotations = repo::signal_annotations_for_event(&self.db, event_id)
            .await?
            .into_iter()
            .map(|a| SignalAnnotationDto {
                id: a.id,
                event_id: a.event_id,
                content: a.content,
                created_at: a.created_at,
            })
            .collect();
        let opened = repo::signal_decision(&self.db, event_id)
            .await?
            .map(|d| d.opened);
        Ok(SignalUserData {
            annotations,
            opened,
        })
    }

    pub async fn add_signal_annotation(
        &self,
        event_id: i64,
        content: &str,
    ) -> Result<SignalAnnotationDto> {
        let content = content.trim();
        if content.is_empty() {
            return Err(anyhow!("批注内容不能为空"));
        }
        let row = repo::add_signal_annotation(&self.db, event_id, content).await?;
        Ok(SignalAnnotationDto {
            id: row.id,
            event_id: row.event_id,
            content: row.content,
            created_at: row.created_at,
        })
    }

    pub async fn delete_signal_annotation(&self, id: i64) -> Result<()> {
        repo::delete_signal_annotation(&self.db, id).await
    }

    pub async fn set_signal_decision(
        &self,
        event_id: i64,
        opened: bool,
    ) -> Result<SignalDecisionDto> {
        let row = repo::set_signal_decision(&self.db, event_id, opened).await?;
        Ok(SignalDecisionDto {
            event_id: row.event_id,
            opened: row.opened,
            updated_at: row.updated_at,
        })
    }

    /// 启动 Finality 独立观测系统后台任务（零风险影子判定，接入统一协调层与全局 RateLimiter）。
    pub fn spawn_finality_observer(&self) -> tokio::task::JoinHandle<()> {
        let observer = Arc::new(crate::finality::FinalityObserver::new(
            self.db.clone(),
            crate::finality::FinalityConfig::default(),
            self.client.clone(),
        ));
        observer.start()
    }

    /// 获取当前 Finality 实测观测报告。
    pub async fn finality_report(&self) -> Result<crate::finality::FinalityReport> {
        let trials = repo::load_all_finality_trials(&self.db).await?;
        Ok(crate::finality::summarize_trials(&trials))
    }

    /// 获取多策略仿真结果对比。
    pub async fn finality_simulate_strategies(
        &self,
    ) -> Result<Vec<crate::finality::StrategySimulationResult>> {
        let observations = repo::load_all_observations(&self.db).await?;
        let strats = crate::finality::StrategyDef::default_strategies();
        Ok(crate::finality::simulate_strategies(&observations, &strats))
    }

    /// 评估哨兵批次定盘安全性。
    pub async fn finality_sentinel_eval(
        &self,
        sentinels: Option<&[String]>,
    ) -> Result<crate::finality::SentinelEvaluationResult> {
        let observations = repo::load_all_observations(&self.db).await?;
        let trials = repo::load_all_finality_trials(&self.db).await?;
        let default_list: Vec<String> = crate::finality::DEFAULT_SENTINELS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let target_sentinels = sentinels.unwrap_or(&default_list);
        Ok(crate::finality::evaluate_sentinels(
            &observations,
            &trials,
            target_sentinels,
        ))
    }

    /// 检查指定品种的 Raw 5m 数据完整性（Issue 05）。
    pub async fn check_symbol_integrity(
        &self,
        symbol: &str,
    ) -> Result<crate::integrity::SymbolIntegrityReport> {
        let s = self.config().await;
        crate::integrity::RawDataIntegrityChecker::inspect_symbol(
            &self.db,
            symbol,
            s.fetch.backfill_count,
        )
        .await
    }

    /// 检查全部监控品种的 Raw 5m 数据完整性（Issue 05）。
    pub async fn check_all_symbols_integrity(
        &self,
    ) -> Result<Vec<crate::integrity::SymbolIntegrityReport>> {
        let symbols = repo::list_symbols(&self.db, true).await?;
        let s = self.config().await;
        let mut reports = Vec::new();
        for sym in symbols {
            let rep = crate::integrity::RawDataIntegrityChecker::inspect_symbol(
                &self.db,
                &sym.code,
                s.fetch.backfill_count,
            )
            .await?;
            reports.push(rep);
        }
        Ok(reports)
    }

    /// 针对指定品种执行缺洞自愈修复（Issue 05）。
    pub async fn repair_symbol_integrity(
        &self,
        symbol: &str,
    ) -> Result<crate::integrity::RepairResult> {
        let s = self.config().await;
        crate::integrity::IntegrityRepairer::repair_symbol(
            &self.db,
            &self.pipeline,
            &self.data_source,
            symbol,
            s.fetch.backfill_count,
        )
        .await
    }

    /// 对全部有可恢复缺口的品种执行批量自愈修复（Issue 05）。
    pub async fn repair_all_symbols_integrity(
        &self,
    ) -> Result<Vec<crate::integrity::RepairResult>> {
        let _cycle_guard = self.data_cycle_lock.lock().await;
        let symbols = repo::list_symbols(&self.db, true).await?;
        let s = self.config().await;
        let mut results = Vec::new();
        for sym in symbols {
            let res = crate::integrity::IntegrityRepairer::repair_symbol(
                &self.db,
                &self.pipeline,
                &self.data_source,
                &sym.code,
                s.fetch.backfill_count,
            )
            .await?;
            results.push(res);
        }
        Ok(results)
    }
}

fn chart_tail_is_contiguous(symbol: &str, previous: &str, incoming: &str) -> bool {
    let (Some(previous), Some(incoming)) = (parse_local_ts(previous), parse_local_ts(incoming))
    else {
        return false;
    };
    // A replay/correction at or behind the existing tail needs a baseline.
    if incoming <= previous || incoming - previous > ChronoDuration::days(7) {
        return false;
    }
    let mut at = previous + ChronoDuration::minutes(5);
    while at < incoming {
        if crate::scheduler::expected_5m_close(symbol, at) {
            return false;
        }
        at += ChronoDuration::minutes(5);
    }
    at == incoming
}

fn aggregation_raw_limit(tf: Timeframe, limit: Option<usize>) -> Option<usize> {
    limit.map(|n| {
        n.saturating_add(2)
            .saturating_mul(tf.minutes().map_or(288, |minutes| (minutes / 5) as usize))
    })
}

fn build_scan_summary(
    started: &str,
    finished: &str,
    scanned: i64,
    active_count: i64,
    min_score: f64,
    signals: &[pattern_events::Model],
    failed: &[SymbolFailure],
) -> String {
    let qualifying_count = signals
        .iter()
        .filter(|e| e.entry_score >= min_score)
        .count();
    let pending = signals
        .iter()
        .filter(|e| e.state == "pending")
        .collect::<Vec<_>>();
    let triggered = signals
        .iter()
        .filter(|e| e.state != "pending")
        .collect::<Vec<_>>();
    let mut out = String::new();
    out.push_str("=== 综合结论 ===\n");
    out.push_str(&format!("扫描时间: {started}\n"));
    out.push_str(&format!("完成时间: {finished}\n"));
    out.push_str(&format!(
        "共扫描 {scanned} 个品种，{active_count} 条关注信号，其中 {qualifying_count} 条达到通知评分阈值（{min_score} 分）\n",
        qualifying_count = qualifying_count,
        min_score = min_score
    ));
    if !pending.is_empty() {
        out.push_str("\n=== 预警信号（等待触发）===\n");
        for (i, e) in pending.iter().enumerate() {
            out.push_str(&format_scan_signal(i + 1, e, min_score));
        }
    }
    if !triggered.is_empty() {
        out.push_str("\n=== 已触发信号 ===\n");
        for (i, e) in triggered.iter().enumerate() {
            out.push_str(&format_scan_signal(pending.len() + i + 1, e, min_score));
        }
    }
    if !failed.is_empty() {
        let list = failed
            .iter()
            .map(|f| format!("{}: {}", f.symbol, f.reason))
            .collect::<Vec<_>>()
            .join("; ");
        out.push_str(&format!("以下品种分析失败: {list}\n"));
    }
    out
}

fn format_scan_signal(index: usize, e: &pattern_events::Model, min_score: f64) -> String {
    let dir = if e.direction == "up" {
        "做多"
    } else {
        "做空"
    };
    let level = match e.level.as_str() {
        "fine" => "精细",
        "large" => "较大",
        "box" => "箱体",
        other => other,
    };
    let pattern = if e.level == "box" {
        level.to_string()
    } else {
        format!("{level}N")
    };
    let threshold_flag = if e.entry_score >= min_score {
        "达标"
    } else {
        "未达阈值"
    };
    let state = match e.state.as_str() {
        "pending" => "等待触发",
        "triggered" => "已触发",
        "expired" => "已失效",
        "closed" => "已平仓",
        other => other,
    };
    let warning_kind = match e.warning_kind.as_str() {
        "strong" => "强反转",
        // 历史落盘记录兼容：旧 engulf 与合并后的 strong 显示同一标签。
        "engulf" => "强反转",
        "wick" => "长影线",
        // 历史记录兼容；新扫描不再产生 fast，旧记录也会被清理。
        "fast" => "快速反转",
        "cumulative" => "累积反转",
        other => other,
    };
    format!(
        "{index}. {symbol} {dir} {pattern} | {grade} | {state} | 形态: {warning_kind} | 评分 {score:.2} | {threshold_flag}\n   入场: {entry:.1} | 止损: {stop:.1} | 目标: {target:.1} | R/R: {rr:.2}\n",
        index = index,
        symbol = e.symbol,
        dir = dir,
        pattern = pattern,
        grade = e.grade,
        state = state,
        warning_kind = warning_kind,
        score = e.entry_score,
        entry = e.entry,
        stop = e.stop,
        target = e.target,
        rr = e.rr,
        threshold_flag = threshold_flag,
    )
}

fn apply_limit_dto<T>(rows: Vec<T>, limit: Option<usize>) -> Vec<T> {
    match limit {
        Some(limit) if rows.len() > limit => {
            let skip = rows.len() - limit;
            rows.into_iter().skip(skip).collect()
        }
        _ => rows,
    }
}

fn bar_to_kline_dto(symbol: &str, timeframe: &str, source: &str, bar: &Bar) -> KlineDto {
    KlineDto {
        symbol: symbol.to_string(),
        timeframe: timeframe.to_string(),
        ts: format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:00",
            bar.dt.year, bar.dt.month, bar.dt.day, bar.dt.hour, bar.dt.minute
        ),
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
        volume: bar.volume,
        hold: bar.hold,
        source: source.to_string(),
        rollover: bar.rollover,
    }
}

fn mark_rollover_models(
    rows: Vec<klines::Model>,
    rollovers: &[crate::storage::entities::rollovers::Model],
    timeframe: &str,
) -> Vec<KlineDto> {
    let mut bars: Vec<Bar> = rows.iter().filter_map(model_to_bar).collect();
    mark_rollover_bars(&mut bars, rollovers, timeframe);
    rows.into_iter()
        .zip(bars)
        .map(|(m, b)| KlineDto {
            symbol: m.symbol,
            timeframe: m.timeframe,
            ts: m.ts,
            open: m.open,
            high: m.high,
            low: m.low,
            close: m.close,
            volume: m.volume,
            hold: m.hold,
            source: m.source,
            rollover: b.rollover,
        })
        .collect()
}

fn ts_gap_minutes(later: &str, earlier: &str) -> Option<i64> {
    let fmt = "%Y-%m-%d %H:%M:%S";
    let a = chrono::NaiveDateTime::parse_from_str(later, fmt).ok()?;
    let b = chrono::NaiveDateTime::parse_from_str(earlier, fmt).ok()?;
    Some((a - b).num_minutes())
}

/// 比较图表临时回退数据与本地天勤历史的重叠区间。
/// 不比较成交量/持仓量，避免不同供应商的更新时间差异造成误判。
fn compare_chart_sources(local: &[Kline], fallback: &[Kline]) -> (String, String) {
    let local_by_ts: HashMap<&str, &Kline> = local
        .iter()
        .map(|bar| (bar.datetime.as_str(), bar))
        .collect();
    let pairs: Vec<(&Kline, &Kline)> = fallback
        .iter()
        .rev()
        .filter_map(|bar| {
            local_by_ts
                .get(bar.datetime.as_str())
                .map(|local| (*local, bar))
        })
        .take(CHART_COMPARE_BARS)
        .collect();

    if pairs.len() < 10 {
        return (
            "sina_unverified".to_string(),
            format!("仅找到{}根重叠K线，无法完成双源一致性确认", pairs.len()),
        );
    }

    let matched = pairs
        .iter()
        .filter(|(local, fallback)| {
            [
                (local.open, fallback.open),
                (local.high, fallback.high),
                (local.low, fallback.low),
                (local.close, fallback.close),
            ]
            .iter()
            .all(|(a, b)| relative_price_error(*a, *b) <= 0.003)
        })
        .count();

    if matched * 5 >= pairs.len() * 4 {
        (
            "sina_consistent".to_string(),
            format!("{}根重叠K线中{}根价格一致", pairs.len(), matched),
        )
    } else {
        (
            "sina_mismatch".to_string(),
            format!("{}根重叠K线中仅{}根价格一致", pairs.len(), matched),
        )
    }
}

fn relative_price_error(a: f64, b: f64) -> f64 {
    let scale = a.abs().max(b.abs()).max(1.0);
    (a - b).abs() / scale
}

pub fn model_to_fetch(m: &klines::Model) -> Kline {
    Kline {
        datetime: m.ts.clone(),
        open: m.open,
        high: m.high,
        low: m.low,
        close: m.close,
        volume: m.volume,
        hold: m.hold,
    }
}

pub fn fetch_to_model(
    symbol: &str,
    timeframe: &str,
    source: &str,
    k: &Kline,
) -> klines::ActiveModel {
    klines::ActiveModel {
        symbol: Set(symbol.to_string()),
        timeframe: Set(timeframe.to_string()),
        ts: Set(k.datetime.clone()),
        open: Set(k.open),
        high: Set(k.high),
        low: Set(k.low),
        close: Set(k.close),
        volume: Set(k.volume),
        hold: Set(k.hold),
        source: Set(source.to_string()),
    }
}

fn model_to_bar(m: &klines::Model) -> Option<Bar> {
    let dt = parse_dt(&m.ts)?;
    Some(Bar {
        dt,
        open: m.open,
        high: m.high,
        low: m.low,
        close: m.close,
        volume: m.volume,
        hold: m.hold,
        rollover: false,
    })
}

fn ts_diff_bars(later: &str, earlier: &str) -> Option<usize> {
    ts_gap_minutes(later, earlier).map(|m| (m / 15).max(0) as usize)
}

/// 两条时间在同一 15m K线序列里的序号差；任一K线不在序列内时返回 None。
fn bar_gap(bars: &[Bar], later: &str, earlier: &str) -> Option<usize> {
    let li = bars.iter().position(|b| bar_ts(b) == later)?;
    let ei = bars.iter().position(|b| bar_ts(b) == earlier)?;
    Some(li.abs_diff(ei))
}

fn fetch_to_bar(k: &Kline) -> Option<Bar> {
    let dt = parse_dt(&k.datetime)?;
    Some(Bar {
        dt,
        open: k.open,
        high: k.high,
        low: k.low,
        close: k.close,
        volume: k.volume,
        hold: k.hold,
        rollover: false,
    })
}

/// 连续合约代码取品种前缀（BU0 -> BU；已存在的非连续代码原样返回）。
fn contract_prefix(symbol: &str) -> String {
    let trimmed = symbol.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.is_empty() {
        symbol.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 断点距今的分钟数折算成 5m 根数，保证月合约切片能覆盖断点两侧。
fn bars_needed_for(ts: &str) -> usize {
    let fmt = "%Y-%m-%d %H:%M:%S";
    let Ok(dt) = chrono::NaiveDateTime::parse_from_str(ts, fmt) else {
        return 300;
    };
    let now = chrono::Local::now().naive_local();
    let mins = (now - dt).num_minutes().max(0);
    ((mins / 5) as usize).max(300)
}

fn candidate_within_retention(ts: &str) -> bool {
    let fmt = "%Y-%m-%d %H:%M:%S";
    let Ok(dt) = chrono::NaiveDateTime::parse_from_str(ts, fmt) else {
        return false;
    };
    let now = chrono::Local::now().naive_local();
    (now - dt).num_days() <= ROLLOVER_PENDING_RETENTION_DAYS
}

fn rollover_row(
    symbol: &str,
    ts: &str,
    from: Option<&str>,
    to: Option<&str>,
    confirmed: bool,
    now: &str,
) -> crate::storage::entities::rollovers::ActiveModel {
    use crate::storage::entities::rollovers;
    use sea_orm::Set;
    rollovers::ActiveModel {
        symbol: Set(symbol.to_string()),
        ts: Set(ts.to_string()),
        from_contract: Set(from.unwrap_or("").to_string()),
        to_contract: Set(to.unwrap_or("").to_string()),
        confirmed: Set(confirmed),
        created_at: Set(now.to_string()),
        updated_at: Set(now.to_string()),
    }
}

/// 把 rollovers 表的时间戳标记到目标级别的 bar 上：5m 精确到该根，
/// 15m/60m 标记换月后第一根聚合 bar（如 21:05 -> 15m 的 21:15、60m 的 22:00）。
fn mark_rollover_bars(
    bars: &mut [Bar],
    rollovers: &[crate::storage::entities::rollovers::Model],
    timeframe: &str,
) {
    if bars.is_empty() || rollovers.is_empty() {
        return;
    }
    let is_5m = timeframe == "5m";
    let mut ri = 0usize;
    for bar in bars.iter_mut() {
        while ri < rollovers.len() {
            if !rollovers[ri].confirmed {
                ri += 1;
                continue;
            }
            let ts = &rollovers[ri].ts;
            let bar_start = format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:00",
                bar.dt.year, bar.dt.month, bar.dt.day, bar.dt.hour, bar.dt.minute
            );
            let hit = if is_5m {
                bar_start == *ts
            } else {
                bar_start >= *ts
            };
            if hit {
                bar.rollover = true;
                ri += 1;
            } else if bar_start < *ts {
                break;
            } else {
                ri += 1;
            }
        }
    }
}

fn parse_dt(s: &str) -> Option<DT> {
    let mut parts = s.split_whitespace();
    let date = parts.next()?;
    let time = parts.next().unwrap_or("00:00:00");
    let mut dp = date.split(|c: char| c == '-' || c == '/');
    let year = dp.next()?.parse().ok()?;
    let month = dp.next()?.parse().ok()?;
    let day = dp.next()?.parse().ok()?;
    let mut tp = time.split(':');
    let hour: i32 = tp.next()?.parse().ok()?;
    let minute: i32 = tp.next().unwrap_or("0").parse().ok()?;
    Some(DT {
        year,
        month,
        day,
        hour,
        minute,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_scans_in_symbol_mode_ignore_refresh_and_other_symbol_locks() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Arc::new(
            Services::new(
                db,
                config,
                std::env::temp_dir().join("symbol-scan-lock-test.json"),
            )
            .await
            .unwrap(),
        );
        services.seed_symbols("MA0\nEG0").await.unwrap();
        let mut bars = Vec::new();
        for day in [19, 20] {
            let date = chrono::NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
            for minute in (9 * 60 + 5..=14 * 60 + 45).step_by(5) {
                let dt = date.and_hms_opt(minute / 60, minute % 60, 0).unwrap();
                if crate::scheduler::expected_5m_close("MA0", dt) {
                    bars.push(source_test_bar(
                        &dt.to_string(),
                        100.0 + (bars.len() % 7) as f64,
                    ));
                }
            }
        }
        for symbol in ["MA0", "EG0"] {
            services.process_raw_batch(symbol, &bars).await.unwrap();
        }
        let end = &*bars.last().unwrap().datetime;
        let refresh = services.data_cycle_lock.lock().await;
        let ma_lock = services.pipeline.symbol_locks().get("MA0");
        let ma_write = ma_lock.lock().await;
        let ma_scan = services.scan_queued_15m_symbol("MA0", end, CloseScanMode::Parallel);
        tokio::pin!(ma_scan);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut ma_scan)
                .await
                .is_err()
        );
        let (eg, _) = tokio::time::timeout(
            Duration::from_secs(5),
            services.scan_queued_15m_symbol("EG0", end, CloseScanMode::Parallel),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(eg.is_some());
        drop(ma_write);
        assert!(tokio::time::timeout(Duration::from_secs(5), ma_scan)
            .await
            .unwrap()
            .unwrap()
            .0
            .is_some());
        assert!(tokio::time::timeout(
            Duration::from_millis(20),
            services.scan_queued_15m_symbol("EG0", end, CloseScanMode::Serial),
        )
        .await
        .is_err());
        drop(refresh);
        assert!(
            services
                .scan_queued_15m_symbol("EG0", end, CloseScanMode::Serial)
                .await
                .unwrap()
                .1
        );
    }

    #[tokio::test]
    async fn n_snapshot_persists_legacy_warning_once_and_rejects_provisional_input() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db.clone(),
            config,
            std::env::temp_dir().join("n-snapshot-scan-test.json"),
        )
        .await
        .unwrap();
        services.seed_symbols("BU0").await.unwrap();
        let symbols = repo::list_symbols(&db, true).await.unwrap();
        let bars = Arc::new(event::bu0_series());
        let source = SharedSnapshot::closed("BU0", 1.0, Arc::clone(&bars));
        let legacy = event::replay_warnings("BU0", &bars, 1.0);
        let first = legacy.first().expect("fixture must emit warnings");
        let end = bars[first.warning_index].dt.to_bar_ts();
        let target = source.through_ts(&end).unwrap();
        let scan = |snapshot| {
            services.run_scan_models(
                symbols.clone(),
                false,
                false,
                ScanResultMode::SymbolDelta,
                Some(snapshot),
            )
        };
        let preview = SharedSnapshot::provisional("BU0", 1.0, target.view().bars15.to_vec());
        assert!(scan(preview).await.is_err());
        let key = format!("r3_scan_cursor_v1:{EVENT_LOGIC_VERSION}:BU0");
        assert!(repo::get_setting(&db, &key).await.unwrap().is_none());
        assert!(repo::all_pattern_events(&db).await.unwrap().is_empty());

        let result = scan(target.clone()).await.unwrap();
        assert_eq!(result.scanned, 1);
        let row = &result.new_warnings[0];
        assert_eq!(row.warning_ts, end);
        assert_eq!(row.s0_ts, bar_ts(&bars[first.s0_index]));
        assert_eq!(row.s1_ts, bar_ts(&bars[first.s1_index]));
        assert_eq!(row.s2_ts, bar_ts(&bars[first.s2_index]));
        assert_eq!(row.entry_score, first.entry_score);
        assert_eq!(
            (row.entry, row.stop, row.target),
            (first.entry, first.stop, first.target)
        );
        let count = repo::all_pattern_events(&db).await.unwrap().len();
        assert!(scan(target).await.unwrap().new_warnings.is_empty());
        assert_eq!(repo::all_pattern_events(&db).await.unwrap().len(), count);
        scan(source).await.unwrap();
        let cursor: R3ScanCursor =
            serde_json::from_str(&repo::get_setting(&db, &key).await.unwrap().unwrap()).unwrap();
        assert_eq!(cursor.last_bar_end, bars.last().unwrap().dt.to_bar_ts());
        assert_eq!(cursor.history_hash, r3_history_fingerprint(&bars, 1.0));
    }

    #[tokio::test]
    async fn closed_scan_caps_the_snapshot_and_preserves_a_newer_committed_cursor() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db.clone(),
            config,
            std::env::temp_dir().join("closed-scan-prefix-test.json"),
        )
        .await
        .unwrap();
        services.seed_symbols("RB0").await.unwrap();
        let mut raw = Vec::new();
        for day in [19, 20] {
            let date = chrono::NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
            for minute in (9 * 60 + 5..=15 * 60).step_by(5) {
                let timestamp = date.and_hms_opt(minute / 60, minute % 60, 0).unwrap();
                if crate::scheduler::expected_5m_close("RB0", timestamp)
                    && timestamp.to_string() != "2026-11-20 14:40:00"
                {
                    raw.push(source_test_bar(
                        &timestamp.to_string(),
                        100.0 + (raw.len() % 7) as f64,
                    ));
                }
            }
        }
        services.process_raw_batch("RB0", &raw).await.unwrap();
        let early = "2026-11-20 14:45:00";
        let late = "2026-11-20 15:00:00";
        let key = format!("r3_scan_cursor_v1:{EVENT_LOGIC_VERSION}:RB0");
        assert!(!services
            .closed_scan_inputs_ready("RB0", early)
            .await
            .unwrap());
        assert!(services
            .scan_tq_closed_15m_symbol("RB0", early)
            .await
            .is_err());
        assert!(repo::get_setting(&db, &key).await.unwrap().is_none());
        assert!(services
            .repair_closed_scan_inputs("RB0", early)
            .await
            .is_err());

        services
            .pipeline
            .process_missing_raw_batch(
                "RB0",
                &[
                    source_test_bar("2026-11-20 14:40:00", 103.0),
                    source_test_bar("2026-11-20 14:45:00", 999.0),
                ],
            )
            .await
            .unwrap();
        let input = repo::raw_klines_window(&db, "RB0", early, early)
            .await
            .unwrap();
        assert_ne!(input[0].close, 999.0);
        assert!(services
            .closed_scan_inputs_ready("RB0", early)
            .await
            .unwrap());
        assert!(services
            .scan_tq_closed_15m_symbol("RB0", early)
            .await
            .unwrap()
            .0
            .is_some());
        let cursor: R3ScanCursor =
            serde_json::from_str(&repo::get_setting(&db, &key).await.unwrap().unwrap()).unwrap();
        assert_eq!(cursor.last_bar_end, early);
        assert!(services
            .scan_tq_closed_15m_symbol("RB0", late)
            .await
            .unwrap()
            .0
            .is_some());

        services
            .process_raw_batch("RB0", &[source_test_bar("2026-11-20 14:40:00", 104.0)])
            .await
            .unwrap();
        assert!(services
            .scan_tq_closed_15m_symbol("RB0", early)
            .await
            .unwrap()
            .0
            .is_some());
        let cursor: R3ScanCursor =
            serde_json::from_str(&repo::get_setting(&db, &key).await.unwrap().unwrap()).unwrap();
        assert_eq!(cursor.last_bar_end, late);
        assert!(
            services
                .scan_tq_closed_15m_symbol("RB0", early)
                .await
                .unwrap()
                .1
        );
    }

    #[tokio::test]
    async fn analysis_history_ignores_unrelated_period_changes_and_repairs_the_tail() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(db.clone(), config, "chart-series-test.json".into())
            .await
            .unwrap();
        let first = chrono::NaiveDate::from_ymd_opt(2026, 1, 5)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        let bar = |minutes, price| {
            let ts = first + chrono::Duration::minutes(minutes);
            source_test_bar(&ts.format("%Y-%m-%d %H:%M:%S").to_string(), price)
        };
        let mut initial = Vec::new();
        for index in 0..26 {
            let sample = bar(index * 15, 100. + index as f64);
            initial.push(fetch_to_model("RB0", "5m", "raw", &sample));
            initial.push(fetch_to_model("RB0", "15m", "derived", &sample));
        }
        repo::upsert_klines(&db, initial).await.unwrap();
        let derived_before = services.shared_bars_for("RB0", "15m").await.unwrap();
        let raw_before = services.shared_raw_for("RB0").await.unwrap();
        repo::upsert_klines(
            &db,
            vec![
                fetch_to_model("RB0", "5m", "raw", &bar(380, 126.)),
                fetch_to_model("RB0", "5m", "raw", &bar(385, 127.)),
            ],
        )
        .await
        .unwrap();
        let derived_after = services.shared_bars_for("RB0", "15m").await.unwrap();
        assert!(Arc::ptr_eq(&derived_before, &derived_after));
        let raw_after = services.shared_raw_for("RB0").await.unwrap();
        assert_eq!(raw_after.len(), raw_before.len() + 2);
        assert_eq!(raw_after.capacity(), raw_after.len());
        assert_eq!(raw_before.len(), 26);
        assert_eq!(raw_before.last().unwrap().close, 125.);
        assert_eq!(raw_after[raw_after.len() - 2].close, 126.);
        assert_eq!(raw_after.last().unwrap().close, 127.);
        repo::upsert_klines(
            &db,
            vec![fetch_to_model("RB0", "15m", "derived", &bar(45, 105.5))],
        )
        .await
        .unwrap();
        let corrected = services.shared_bars_for("RB0", "15m").await.unwrap();
        let baseline = services
            .bars_for_tail(&db, "RB0", "15m", None)
            .await
            .unwrap();
        assert_eq!(corrected[3].close, 105.5);
        assert_eq!(
            corrected
                .iter()
                .map(|bar| (bar.dt, bar.close))
                .collect::<Vec<_>>(),
            baseline
                .iter()
                .map(|bar| (bar.dt, bar.close))
                .collect::<Vec<_>>(),
        );
        assert_eq!(derived_before[3].close, 103.);
        repo::upsert_klines(
            &db,
            vec![fetch_to_model("RB0", "15m", "derived", &bar(390, 128.))],
        )
        .await
        .unwrap();
        // A derived bar is invisible until the raw 5m cutoff reaches it.
        let pending = services.shared_bars_for("RB0", "15m").await.unwrap();
        assert_eq!(pending.len(), corrected.len());
        repo::upsert_klines(
            &db,
            vec![fetch_to_model("RB0", "5m", "raw", &bar(390, 128.))],
        )
        .await
        .unwrap();
        let appended = services.shared_bars_for("RB0", "15m").await.unwrap();
        assert_eq!(appended.len(), corrected.len() + 1);
        assert_eq!(appended.capacity(), appended.len());
        assert_eq!(appended[3].close, 105.5);
        assert_eq!(appended.last().unwrap().close, 128.);
        assert_eq!(corrected.last().unwrap().close, 125.);
    }

    #[tokio::test]
    async fn chart_tail_and_ma_match_full_history_across_session_boundaries() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db,
            config,
            std::env::temp_dir().join("chart-tail-test.json"),
        )
        .await
        .unwrap();
        services.seed_symbols("RB0").await.unwrap();
        let mut raw = Vec::new();
        let first = chrono::NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        for day in 0..40 {
            let date = first + chrono::Days::new(day);
            // Day/night sessions, breaks, a partial latest bucket and enough
            // history that even the daily query cuts through its first bucket.
            for (start, count) in [
                (9 * 60 + 5, 15),
                (10 * 60 + 35, 12),
                (13 * 60 + 35, 18),
                (21 * 60 + 5, 23),
            ] {
                for i in 0..count {
                    let dt = date.and_hms_opt(0, 0, 0).unwrap()
                        + chrono::Duration::minutes(start + i * 5);
                    raw.push(source_test_bar(
                        &dt.format("%Y-%m-%d %H:%M:%S").to_string(),
                        100.0 + (raw.len() % 73) as f64,
                    ));
                }
            }
        }
        services
            .pipeline
            .process_raw_batch("RB0", &raw)
            .await
            .unwrap();
        for tf in Timeframe::supported() {
            let full = services.get_klines("RB0", tf.as_str(), None).await.unwrap();
            let full_ma = services
                .trend_series("RB0", tf.as_str(), None)
                .await
                .unwrap();
            for limit in [0, 1, 7, 25, 1200] {
                let tail = services
                    .get_klines("RB0", tf.as_str(), Some(limit))
                    .await
                    .unwrap();
                let expected = &full[full.len().saturating_sub(limit)..];
                assert_eq!(
                    serde_json::to_value(&tail).unwrap(),
                    serde_json::to_value(expected).unwrap(),
                    "Kline {tf:?} limit={limit}"
                );
                let tail_ma = services
                    .trend_series("RB0", tf.as_str(), Some(limit))
                    .await
                    .unwrap();
                let expected_ma = &full_ma[full_ma.len().saturating_sub(limit)..];
                assert_eq!(tail_ma.len(), expected_ma.len(), "MA {tf:?} limit={limit}");
                for (actual, expected) in tail_ma.iter().zip(expected_ma) {
                    assert_eq!(actual.ts, expected.ts);
                    assert!((actual.value - expected.value).abs() < 1e-9);
                    assert_eq!(actual.direction, expected.direction);
                }
            }
        }
    }

    #[tokio::test]
    async fn closed_event_persists_final_5m_and_15m_without_starting_a_scan() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db,
            config,
            std::env::temp_dir().join("close-event-test.json"),
        )
        .await
        .unwrap();
        services.seed_symbols("RB0").await.unwrap();
        let raw = vec![
            source_test_bar("2026-01-05 11:20:00", 100.0),
            source_test_bar("2026-01-05 11:25:00", 101.0),
        ];
        services
            .pipeline
            .process_raw_batch("RB0", &raw)
            .await
            .unwrap();
        assert!(services
            .get_klines("RB0", "15m", None)
            .await
            .unwrap()
            .is_empty());
        let mut event = ClosedBarEvent {
            event_id: 1,
            event_type: "bar_closed".into(),
            source: "tqsdk".into(),
            proof: crate::fetch::tq_client::BarCloseProof::SessionSettled,
            symbol: "RB0".into(),
            tq_symbol: "KQ.m@SHFE.rb".into(),
            period: "5m".into(),
            bar_end: "2026-01-05 11:30:00".into(),
            next_bar_start: None,
            kline: source_test_bar("2026-01-05 11:30:00", 105.0),
            market_event_time: String::new(),
            emitted_at: String::new(),
            event_lag_ms: 0,
        };
        services.store_tq_closed_bar_event(&event).await.unwrap();
        services.store_tq_closed_bar_event(&event).await.unwrap();
        let raw = repo::raw_klines(&services.db, "RB0").await.unwrap();
        assert_eq!(raw.len(), 3);
        let bars = services.get_klines("RB0", "15m", None).await.unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].ts, event.bar_end);
        assert_eq!(bars[0].close, 105.0);
        assert_eq!(bars[0].volume, 300.0);
        use sea_orm::ConnectionTrait;
        let count = services
            .db
            .query_one(sea_orm::Statement::from_string(
                sea_orm::DatabaseBackend::Sqlite,
                "SELECT COUNT(*) AS n FROM pattern_events".to_string(),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.try_get::<i64>("", "n").unwrap(), 0);
        event.kline.high = 1.0;
        assert!(services.store_tq_closed_bar_event(&event).await.is_err());
        event.kline = source_test_bar("2026-01-05 11:30:00", 110.0);
        event.proof = crate::fetch::tq_client::BarCloseProof::NextBarStarted;
        assert!(services.store_tq_closed_bar_event(&event).await.is_err());
        assert_eq!(
            services.get_klines("RB0", "15m", None).await.unwrap()[0].close,
            105.0
        );
    }

    #[tokio::test]
    async fn scheduled_refresh_skips_confirmed_bar_but_repairs_a_real_middle_gap() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let symbol = "RB0";
        let mut slot = parse_local_ts("2026-01-05 09:05:00").unwrap();
        let mut bars = Vec::new();
        for _ in 0..55 {
            bars.push(source_test_bar(
                &slot.format("%Y-%m-%d %H:%M:%S").to_string(),
                100.0,
            ));
            slot = crate::integrity::next_expected_5m_slot(symbol, slot).unwrap();
        }
        let target = bars[bars.len() - 2].clone();
        let close = parse_local_ts(&target.datetime).unwrap();
        let missing = bars[bars.len() - 4].datetime.clone();
        let body = serde_json::json!({"klines": bars, "includes_current": true}).to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let reads = requests.clone();
        let bridge = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let reply = if line.starts_with("GET /health ") {
                    r#"{"status":"ok","tq_connected":true,"worker_alive":true}"#
                } else {
                    assert!(line.starts_with("GET /api/kline?"), "{line}");
                    reads.fetch_add(1, Ordering::SeqCst);
                    &body
                };
                loop {
                    line.clear();
                    if stream.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
                stream
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });

        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "tqsdk".into();
        config.data_source.fallback_enabled = false;
        config.fetch.backfill_count = 50;
        let services = Services::new(
            db,
            config,
            std::env::temp_dir().join("scheduled-refresh-test.json"),
        )
        .await
        .unwrap();
        services.seed_symbols(symbol).await.unwrap();
        services.data_source.update_bridge_port(port).await;
        assert!(services.data_source.probe_and_activate("test", false).await);
        services
            .process_raw_batch(symbol, &bars[..bars.len() - 2])
            .await
            .unwrap();
        let event = ClosedBarEvent {
            event_id: 1,
            event_type: "bar_closed".into(),
            source: "tqsdk".into(),
            proof: crate::fetch::tq_client::BarCloseProof::NextBarStarted,
            symbol: symbol.into(),
            tq_symbol: "KQ.m@SHFE.rb".into(),
            period: "5m".into(),
            bar_end: target.datetime.clone(),
            next_bar_start: Some(target.datetime.clone()),
            kline: target,
            market_event_time: String::new(),
            emitted_at: String::new(),
            event_lag_ms: 0,
        };
        services.store_tq_chart_closure(&event).await.unwrap();
        services
            .refresh_symbol_data(symbol, false, Some(close))
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 0);

        use sea_orm::{DbBackend, Statement};
        let deleted = services.db.execute(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "DELETE FROM klines WHERE symbol = ? AND timeframe = '5m' AND ts = ? AND source = 'raw'",
            [symbol.into(), missing.as_str().into()],
        )).await.unwrap();
        assert_eq!(deleted.rows_affected(), 1);
        // The current close is still proven at the current revision. The
        // missing interior bar must nevertheless take the repair path.
        services.store_tq_chart_closure(&event).await.unwrap();
        services
            .refresh_symbol_data(symbol, false, Some(close))
            .await
            .unwrap();
        assert!(requests.load(Ordering::SeqCst) > 0);
        let repaired = repo::raw_klines_window(&services.db, symbol, &missing, &missing)
            .await
            .unwrap();
        assert_eq!(repaired.len(), 1);
        bridge.abort();
    }

    #[tokio::test]
    async fn chart_closures_publish_a_version_chain_and_invalidate_on_corrections_or_gaps() {
        async fn push(
            services: &Services,
            event: &ClosedBarEvent,
        ) -> Option<n_protocol::dto::ChartHistoryUpdate> {
            let closure = services.store_tq_chart_closure(event).await.unwrap()?;
            Some(services.chart_history_update(closure).await)
        }

        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db,
            config,
            std::env::temp_dir().join("chart-history-patch-test.json"),
        )
        .await
        .unwrap();
        services.seed_symbols("RB0").await.unwrap();
        services
            .process_raw_batch(
                "RB0",
                &[
                    source_test_bar("2026-01-05 09:05:00", 100.0),
                    source_test_bar("2026-01-05 09:10:00", 101.0),
                    source_test_bar("2026-01-05 09:15:00", 102.0),
                    source_test_bar("2026-01-05 09:20:00", 103.0),
                ],
            )
            .await
            .unwrap();
        let initial = services
            .get_chart_klines("RB0", "15m", Some(1200), "initial")
            .await
            .unwrap();
        let event = |end: &str, price| ClosedBarEvent {
            event_id: 1,
            event_type: "bar_closed".into(),
            source: "tqsdk".into(),
            proof: crate::fetch::tq_client::BarCloseProof::NextBarStarted,
            symbol: "RB0".into(),
            tq_symbol: "KQ.m@SHFE.rb".into(),
            period: "5m".into(),
            bar_end: end.into(),
            next_bar_start: Some(end.into()),
            kline: source_test_bar(end, price),
            market_event_time: String::new(),
            emitted_at: String::new(),
            event_lag_ms: 0,
        };
        let first = push(&services, &event("2026-01-05 09:25:00", 104.0))
            .await
            .unwrap();
        assert_eq!(initial.series_revision, Some(first.previous_revision));
        assert!(!first.full_reload_required);
        assert_eq!(first.bars.len(), 1);
        assert_eq!(first.bars[0].timeframe, "5m");

        let closed = event("2026-01-05 09:30:00", 105.0);
        let second = push(&services, &closed).await.unwrap();
        assert_eq!(first.series_revision, second.previous_revision);
        assert!(!second.full_reload_required);
        let after = services
            .get_chart_klines("RB0", "15m", Some(1200), "after")
            .await
            .unwrap();
        assert_eq!(after.series_revision, Some(second.series_revision));
        let updated = second
            .bars
            .iter()
            .find(|bar| bar.timeframe == "15m")
            .unwrap();
        assert_eq!(
            *updated,
            n_protocol::dto::KlineDto::from(after.rows.last().unwrap().clone())
        );
        assert!(push(&services, &closed).await.is_none());

        let corrected = push(&services, &event("2026-01-05 09:10:00", 108.0))
            .await
            .unwrap();
        assert!(corrected.full_reload_required);
        assert!(corrected.bars.is_empty());
        let baseline = services
            .get_chart_klines("RB0", "15m", Some(1200), "correction")
            .await
            .unwrap();
        assert_eq!(baseline.series_revision, Some(corrected.series_revision));
        assert!(baseline.rows[0].high > initial.rows[0].high);

        let missed = push(&services, &event("2026-01-05 09:40:00", 106.0))
            .await
            .unwrap();
        assert!(missed.full_reload_required);
        let pending = services
            .store_tq_chart_closure(&event("2026-01-05 09:45:00", 109.0))
            .await
            .unwrap()
            .unwrap();
        services
            .process_raw_batch("RB0", &[source_test_bar("2026-01-05 09:10:00", 110.0)])
            .await
            .unwrap();
        let crossed = services.chart_history_update(pending).await;
        assert!(crossed.full_reload_required);
        assert!(crossed.bars.is_empty());
        assert!(chart_tail_is_contiguous(
            "RB0",
            "2026-01-05 11:30:00",
            "2026-01-05 13:35:00"
        ));
    }

    #[tokio::test]
    async fn chart_limit_uses_only_finalized_raw_history() {
        use sea_orm::Set;
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let row = |symbol: &str, tf: &str, ts: &str, source: &str| {
            crate::storage::entities::klines::ActiveModel {
                symbol: Set(symbol.into()),
                timeframe: Set(tf.into()),
                ts: Set(ts.into()),
                open: Set(100.0),
                high: Set(101.0),
                low: Set(99.0),
                close: Set(100.0),
                volume: Set(1.0),
                hold: Set(1.0),
                source: Set(source.into()),
            }
        };
        repo::upsert_klines(
            &db,
            vec![
                row("RB0", "5m", "2026-01-05 11:25:00", "raw"),
                row("RB0", "5m", "2026-01-05 11:30:00", "live_quote"),
                row("SR0", "5m", "2026-01-05 11:35:00", "raw"),
                row("RB0", "15m", "2026-01-05 10:45:00", "derived"),
                row("RB0", "15m", "2026-01-05 11:00:00", "derived"),
                row("RB0", "15m", "2026-01-05 11:15:00", "derived"),
                row("RB0", "15m", "2026-01-05 11:30:00", "derived"),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            repo::latest_raw_ts(&db, "RB0").await.unwrap().as_deref(),
            Some("2026-01-05 11:25:00")
        );
        assert_eq!(repo::latest_raw_ts(&db, "missing").await.unwrap(), None);
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db,
            config,
            std::env::temp_dir().join("chart-limit-no-config.json"),
        )
        .await
        .unwrap();
        let rows = services.get_klines("RB0", "15m", Some(2)).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.ts.as_str()).collect::<Vec<_>>(),
            vec!["2026-01-05 11:00:00", "2026-01-05 11:15:00"]
        );
    }

    fn source_test_bar(ts: &str, price: f64) -> Kline {
        Kline {
            datetime: ts.to_string(),
            open: price,
            high: price + 1.0,
            low: price - 1.0,
            close: price,
            volume: 100.0,
            hold: 200.0,
        }
    }

    #[test]
    fn chart_source_comparison_accepts_matching_overlap() {
        let local: Vec<Kline> = (0..12)
            .map(|i| source_test_bar(&format!("2026-09-15 10:{:02}:00", i * 5), 3000.0 + i as f64))
            .collect();
        let fallback = local.clone();
        let (status, _) = compare_chart_sources(&local, &fallback);
        assert_eq!(status, "sina_consistent");
    }

    #[test]
    fn chart_source_comparison_rejects_different_price_family() {
        let local: Vec<Kline> = (0..12)
            .map(|i| source_test_bar(&format!("2026-09-15 10:{:02}:00", i * 5), 3400.0 + i as f64))
            .collect();
        let fallback: Vec<Kline> = (0..12)
            .map(|i| source_test_bar(&format!("2026-09-15 10:{:02}:00", i * 5), 3000.0 + i as f64))
            .collect();
        let (status, _) = compare_chart_sources(&local, &fallback);
        assert_eq!(status, "sina_mismatch");
    }

    #[test]
    fn chart_source_comparison_requires_enough_overlap() {
        let local = vec![source_test_bar("2026-09-15 10:00:00", 3000.0)];
        let fallback = local.clone();
        let (status, _) = compare_chart_sources(&local, &fallback);
        assert_eq!(status, "sina_unverified");
    }

    fn pattern_event(id: i64, score: f64, state: &str) -> pattern_events::Model {
        pattern_events::Model {
            id,
            symbol: "MA0".to_string(),
            direction: "up".to_string(),
            grade: "A".to_string(),
            level: "fine".to_string(),
            s0_ts: "2026-08-11 09:15:00".to_string(),
            s0_price: 2550.0,
            s1_ts: "2026-08-11 09:30:00".to_string(),
            s1_price: 2590.0,
            s2_ts: "2026-08-11 09:45:00".to_string(),
            s2_price: 2570.0,
            a_move: 40.0,
            b_move: 20.0,
            a_bars: 1,
            b_bars: 1,
            retracement: 0.5,
            warning_ts: "2026-08-11 09:45:00".to_string(),
            detected_at: "2026-08-11 09:45:00".to_string(),
            warning_kind: "wick".to_string(),
            entry_score: score,
            entry_score_dims: serde_json::json!({
                "dim_a": 3.8,
                "dim_b": 3.4,
                "dim_warning": 3.5,
            })
            .to_string(),
            entry: 2577.0,
            stop: 2564.0,
            target: 2584.0,
            risk: 13.0,
            rr: 0.54,
            state: state.to_string(),
            last_advance_ts: Some("2026-08-11 09:45:00".to_string()),
            trigger_ts: None,
            trigger_bar_ts: None,
            trigger_price: None,
            trigger_score: None,
            trigger_volume_ratio: None,
            overshoot_r: None,
            hold_score: None,
            hold_score_history: "[]".to_string(),
            outcome: None,
            exit_reason: None,
            exit_ts: None,
            exit_price: None,
            r_multiple: None,
            mfe_r: None,
            mae_r: None,
            created_at: "2026-08-11 09:45:00".to_string(),
            updated_at: "2026-08-11 09:45:00".to_string(),
        }
    }

    fn bar_model(ts: &str, o: f64, h: f64, l: f64, c: f64) -> Bar {
        let mut b = dt_to_bar(parse_dt(ts).unwrap());
        b.open = o;
        b.high = h;
        b.low = l;
        b.close = c;
        b
    }

    fn scan_result(scores: &[f64]) -> ScanResult {
        ScanResult {
            continuation_by_event: HashMap::new(),
            energy_by_event: HashMap::new(),
            quality_by_event: HashMap::new(),
            scanned: 0,
            active_count: scores.len() as i64,
            summary: String::new(),
            signals: scores
                .iter()
                .map(|&s| pattern_event(1, s, "pending"))
                .collect(),
            new_warnings: scores
                .iter()
                .map(|&s| pattern_event(1, s, "pending"))
                .collect(),
            newly_triggered: Vec::new(),
            failed: Vec::new(),
            single_bars: Vec::new(),
        }
    }

    #[test]
    fn r4b_cached_replay_matches_original_event_path() {
        let bars = vec![
            bar_model("2026-08-11 09:45:00", 2570.0, 2582.0, 2569.0, 2574.0),
            bar_model("2026-08-11 10:00:00", 2574.0, 2580.0, 2570.0, 2577.0),
            bar_model("2026-08-11 10:15:00", 2577.0, 2581.0, 2572.0, 2578.0),
        ];
        let mut original = pattern_event(501, 4.0, "triggered");
        original.trigger_ts = Some("2026-08-11 10:00:00".to_string());
        let mut cached = original.clone();
        let old_changed = advance_event_model(&mut original, &bars);
        let replay = PreparedEventReplay::new(&cached.symbol, &bars);
        let new_changed = advance_event_model_indexed(&mut cached, &bars, 0, Some(&replay));
        assert_eq!(old_changed, new_changed);
        // The two calls may straddle a wall-clock second: updated_at is metadata.
        cached.updated_at = original.updated_at.clone();
        assert_eq!(original, cached);
        assert_eq!(
            original.last_advance_ts.as_deref(),
            Some("2026-08-11 10:15:00")
        );
    }

    #[test]
    fn r4b_terminal_event_without_missing_features_has_no_write() {
        let bars = vec![bar_model(
            "2026-08-11 09:45:00",
            2570.0,
            2582.0,
            2569.0,
            2574.0,
        )];
        let mut terminal = pattern_event(502, 4.0, "unpriced");
        terminal.trigger_volume_ratio = Some(1.2);
        terminal.overshoot_r = Some(0.5);
        let before = terminal.clone();
        assert!(!advance_event_model_indexed(&mut terminal, &bars, 0, None));
        assert_eq!(terminal, before);
    }

    #[test]
    fn preclose_observation_waits_until_horizon_is_covered() {
        let horizon_end = parse_local_ts("2026-09-07 10:00:00").unwrap();
        let before_end = vec![kline_model("2026-09-07 09:55:00")];
        let at_end = vec![
            kline_model("2026-09-07 09:55:00"),
            kline_model("2026-09-07 10:00:00"),
        ];
        assert!(!preclose_horizon_covered(&before_end, horizon_end));
        assert!(preclose_horizon_covered(&at_end, horizon_end));
    }

    #[test]
    fn provisional_5m_bucket_keeps_last_unclosed_bar_in_close_bucket() {
        assert_eq!(
            provisional_5m_bucket_ts(parse_local_ts("2026-09-07 14:57:30").unwrap()),
            parse_local_ts("2026-09-07 14:55:00").unwrap()
        );
        assert_eq!(
            provisional_5m_bucket_ts(parse_local_ts("2026-09-07 10:12:30").unwrap()),
            parse_local_ts("2026-09-07 10:10:00").unwrap()
        );
    }

    #[test]
    fn pattern_endpoint_prices_use_swing_extremes_not_closes() {
        let bars = vec![
            bar_model("2026-08-12 22:15:00", 2222.0, 2223.0, 2221.0, 2222.0),
            bar_model("2026-08-13 14:15:00", 2232.0, 2233.0, 2229.0, 2230.0),
            bar_model("2026-08-14 09:30:00", 2228.0, 2230.0, 2227.0, 2230.0),
        ];
        let candidate = event::WarningCandidate {
            direction: Dir::Up,
            grade: "A级".to_string(),
            level: "large",
            s0_index: 0,
            s1_index: 1,
            s2_index: 2,
            a_move: 11.0,
            b_move: 6.0,
            a_bars: 15,
            b_bars: 13,
            retracement: 0.545,
            warning_index: 2,
            warning_kind: "strong",
            entry_score: 2.99,
            dim_a: 3.0,
            dim_b: 3.0,
            dim_warning: 2.5,
            entry: 2231.0,
            stop: 2226.0,
            target: 2233.0,
            risk: 5.0,
            rr: 0.4,
            trend_state: String::new(),
            trend_bonus: 0.0,
        };

        assert_eq!(
            pattern_endpoint_prices(&bars, &candidate),
            (2221.0, 2233.0, 2227.0)
        );

        let down = event::WarningCandidate {
            direction: Dir::Down,
            s0_index: 0,
            s1_index: 1,
            s2_index: 2,
            ..candidate
        };
        assert_eq!(
            pattern_endpoint_prices(&bars, &down),
            (2223.0, 2229.0, 2230.0)
        );
    }

    #[test]
    fn fill_leg_detail_calculates_q_net_move_and_gap() {
        let bars = vec![
            bar_model("2026-08-11 09:15:00", 100.0, 100.0, 100.0, 100.0),
            bar_model("2026-08-11 09:30:00", 110.0, 140.0, 110.0, 138.0),
            bar_model("2026-08-11 09:45:00", 130.0, 132.0, 128.0, 130.0),
        ];
        let atr20 = vec![Some(10.0); bars.len()];
        let index_by_ts: HashMap<String, usize> = bars
            .iter()
            .enumerate()
            .map(|(i, b)| (bar_ts(b), i))
            .collect();
        let mut e = pattern_event(1, 3.0, "pending");
        e.s0_ts = "2026-08-11 09:15:00".to_string();
        e.s0_price = 100.0;
        e.s1_ts = "2026-08-11 09:30:00".to_string();
        e.s1_price = 140.0;
        e.s2_ts = "2026-08-11 09:45:00".to_string();
        e.s2_price = 130.0;
        e.a_move = 40.0;
        e.a_bars = 2;
        e.b_move = 10.0;
        e.b_bars = 1;
        let mut row = outcome_detail_from(&e, None);
        fill_leg_detail(&mut row, &bars, &atr20, &index_by_ts);

        assert_eq!(row.a_net_move, Some(30.0));
        assert_eq!(row.a_gap_count, Some(1));
        assert!((row.a_gap_sum.unwrap() - 10.0).abs() < 1e-9);
        assert!(row.a_q.unwrap() > 0.0);
        assert!(row.a_atr.unwrap() > 0.0);
    }

    #[test]
    fn scan_result_email_gate_respects_min_score() {
        assert!(!scan_result(&[2.0, 2.4]).has_notifiable_signal(2.5));
        assert!(scan_result(&[2.0, 2.5]).has_notifiable_signal(2.5));
        assert!(scan_result(&[3.0]).has_notifiable_signal(2.5));
    }

    #[test]
    fn score_in_range_respects_closed_and_open_bounds() {
        assert!(score_in_range(2.8, Some(2.8), Some(3.6)));
        assert!(score_in_range(3.6, Some(2.8), Some(3.6)));
        assert!(!score_in_range(2.79, Some(2.8), Some(3.6)));
        assert!(!score_in_range(3.61, Some(2.8), Some(3.6)));
        assert!(score_in_range(3.5, None, Some(3.6)));
        assert!(score_in_range(3.6, Some(3.6), None));
        assert!(score_in_range(2.0, None, None));
    }

    #[test]
    fn scan_summary_lists_all_signals_with_threshold_flags() {
        let mut fine = pattern_event(1, 3.8, "pending");
        fine.direction = "down".to_string();
        let low = pattern_event(2, 2.3, "pending");
        let summary = build_scan_summary(
            "2026-08-14 09:30",
            "2026-08-14 09:35",
            23,
            2,
            2.5,
            &[fine, low],
            &[],
        );

        assert!(
            summary.contains("共扫描 23 个品种，2 条关注信号，其中 1 条达到通知评分阈值（2.5 分）")
        );
        assert!(summary.contains("=== 预警信号（等待触发）==="));
        assert!(summary.contains("MA0 做空 精细N | A | 等待触发 | 形态: 长影线 | 评分 3.80 | 达标"));
        assert!(
            summary.contains("MA0 做多 精细N | A | 等待触发 | 形态: 长影线 | 评分 2.30 | 未达阈值")
        );
        assert!(summary.contains("入场: 2577.0 | 止损: 2564.0 | 目标: 2584.0 | R/R: 0.54"));
    }

    #[test]
    fn filtered_breakout_does_not_leave_a_triggered_signal_without_time() {
        let bars = vec![
            bar_model("2026-08-11 09:45:00", 2572.0, 2576.0, 2566.0, 2570.0),
            bar_model("2026-08-11 10:00:00", 2577.0, 2580.0, 2575.0, 2579.0),
        ];
        for state in ["pending", "triggered"] {
            for (score, risk) in [(2.3, 13.0), (3.8, 3.0)] {
                let mut e = pattern_event(1, score, state);
                e.risk = risk;
                assert!(advance_event_model(&mut e, &bars));
                assert_eq!(
                    e.state, "filtered",
                    "initial state={state}, score={score}, risk={risk}"
                );
                assert_eq!(e.exit_reason.as_deref(), Some("filtered"));
                assert!(e.trigger_ts.is_none());
                assert!(e.trigger_bar_ts.is_none());
                assert!(e.outcome.is_none());
            }
        }
    }

    #[test]
    fn eligible_breakout_keeps_trigger_state_and_time_together() {
        let bars = vec![
            bar_model("2026-08-11 09:45:00", 2572.0, 2576.0, 2566.0, 2570.0),
            bar_model("2026-08-11 10:00:00", 2577.0, 2580.0, 2575.0, 2579.0),
        ];
        let mut e = pattern_event(1, 3.8, "pending");
        assert!(advance_event_model(&mut e, &bars));
        assert_eq!(e.state, "triggered");
        assert_eq!(e.trigger_ts.as_deref(), Some("2026-08-11 10:00:00"));
        assert_eq!(e.trigger_bar_ts, e.trigger_ts);
        assert!((e.overshoot_r.unwrap() - 3.0 / 13.0).abs() < 1e-6);
    }

    #[test]
    fn trigger_features_populate_volume_ratio_and_overshoot() {
        let mut bars = Vec::new();
        for i in 0..20 {
            let mut b = bar_model(
                &format!("2026-08-11 {:02}:{:02}:00", 9 + i / 4, (i % 4) * 15),
                2570.0,
                2575.0,
                2565.0,
                2570.0,
            );
            b.volume = 1000.0;
            bars.push(b);
        }
        let mut warn_b = bar_model("2026-08-11 14:00:00", 2572.0, 2576.0, 2566.0, 2570.0);
        warn_b.volume = 1000.0;
        bars.push(warn_b);
        let mut trig_b = bar_model("2026-08-11 14:15:00", 2577.0, 2580.0, 2575.0, 2579.0);
        trig_b.volume = 2500.0;
        bars.push(trig_b);

        let mut e = pattern_event(1, 3.8, "pending");
        e.warning_ts = "2026-08-11 14:00:00".to_string();
        assert!(advance_event_model(&mut e, &bars));
        assert_eq!(e.state, "triggered");
        assert_eq!(e.trigger_bar_ts.as_deref(), Some("2026-08-11 14:15:00"));
        assert_eq!(e.trigger_volume_ratio, Some(2.5));
        assert!((e.overshoot_r.unwrap() - 3.0 / 13.0).abs() < 1e-6);
    }

    #[test]
    fn pending_stop_breach_expires_without_trigger() {
        let mut e = pattern_event(1, 3.8, "pending");
        let bars = vec![
            bar_model("2026-08-11 09:45:00", 2572.0, 2576.0, 2566.0, 2570.0),
            bar_model("2026-08-11 10:00:00", 2568.0, 2570.0, 2563.0, 2564.0),
        ];

        assert!(advance_event_model(&mut e, &bars));
        assert_eq!(e.state, "expired");
        assert_eq!(e.outcome.as_deref(), Some("no_trigger"));
        assert_eq!(e.exit_reason.as_deref(), Some("no_trigger"));
        assert_eq!(e.exit_ts.as_deref(), Some("2026-08-11 10:00:00"));
    }

    #[test]
    fn parse_dt_handles_common_formats() {
        let dt = parse_dt("2026-08-03 09:15:00").unwrap();
        assert_eq!(dt.year, 2026);
        assert_eq!(dt.month, 8);
        assert_eq!(dt.day, 3);
        assert_eq!(dt.hour, 9);
        assert_eq!(dt.minute, 15);
        assert!(parse_dt("bad").is_none());
    }

    #[test]
    fn gap_minutes_works() {
        assert_eq!(
            ts_gap_minutes("2026-08-03 10:00:00", "2026-08-03 08:00:00"),
            Some(120)
        );
    }

    #[test]
    fn bar_gap_counts_actual_bars_across_lunch_and_night() {
        let bars = vec![
            bar_model("2026-07-23 11:15:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-23 11:30:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-23 13:45:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-23 14:00:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-23 21:00:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-23 21:15:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-24 09:00:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-07-24 09:15:00", 0.0, 0.0, 0.0, 0.0),
        ];
        assert_eq!(
            bar_gap(&bars, "2026-07-23 14:00:00", "2026-07-23 11:15:00"),
            Some(3)
        );
        assert_eq!(
            bar_gap(&bars, "2026-07-24 09:15:00", "2026-07-23 21:00:00"),
            Some(3)
        );
        assert_eq!(
            bar_gap(&bars, "2026-07-24 09:15:00", "2026-07-23 11:15:00"),
            Some(7)
        );
    }

    #[test]
    fn similar_warning_suppresses_existing_events_in_any_state() {
        let bars = vec![
            bar_model("2026-08-14 22:30:00", 14160.0, 14180.0, 14150.0, 14170.0),
            bar_model("2026-08-14 22:45:00", 14165.0, 14185.0, 14155.0, 14175.0),
        ];
        let candidate = event::WarningCandidate {
            direction: Dir::Up,
            grade: "A级".to_string(),
            level: "fine",
            s0_index: 0,
            s1_index: 0,
            s2_index: 1,
            a_move: 20.0,
            b_move: 10.0,
            a_bars: 1,
            b_bars: 1,
            retracement: 0.5,
            warning_index: 1,
            warning_kind: "strong",
            entry_score: 3.8,
            dim_a: 3.0,
            dim_b: 3.0,
            dim_warning: 3.5,
            entry: 14175.0,
            stop: 14140.0,
            target: 14210.0,
            risk: 35.0,
            rr: 1.0,
            trend_state: String::new(),
            trend_bonus: 0.0,
        };
        let mut existing = pattern_event(397, 3.8, "triggered");
        existing.warning_ts = "2026-08-14 22:30:00".to_string();
        existing.entry = 14170.0;
        existing.risk = 38.675;
        assert!(has_similar_warning(&bars, &candidate, &[existing]).unwrap());
    }

    #[test]
    fn similar_warning_suppresses_active_event_even_when_entry_far() {
        let bars = vec![
            bar_model("2026-08-14 22:30:00", 14160.0, 14180.0, 14150.0, 14170.0),
            bar_model("2026-08-14 22:45:00", 14165.0, 14185.0, 14155.0, 14175.0),
        ];
        let candidate = event::WarningCandidate {
            direction: Dir::Up,
            grade: "A级".to_string(),
            level: "fine",
            s0_index: 0,
            s1_index: 0,
            s2_index: 1,
            a_move: 20.0,
            b_move: 10.0,
            a_bars: 1,
            b_bars: 1,
            retracement: 0.5,
            warning_index: 1,
            warning_kind: "strong",
            entry_score: 3.8,
            dim_a: 3.0,
            dim_b: 3.0,
            dim_warning: 3.5,
            entry: 15000.0,
            stop: 14950.0,
            target: 15100.0,
            risk: 50.0,
            rr: 1.0,
            trend_state: String::new(),
            trend_bonus: 0.0,
        };
        let mut existing = pattern_event(397, 3.8, "triggered");
        existing.warning_ts = "2026-08-14 22:30:00".to_string();
        existing.entry = 14170.0;
        existing.risk = 38.675;
        existing.trigger_ts = Some("2026-08-14 22:30:00".to_string());
        assert!(has_similar_warning(&bars, &candidate, &[existing]).unwrap());
    }

    #[test]
    fn similar_warning_requires_entry_closeness_after_exit() {
        let bars = vec![
            bar_model("2026-08-14 22:30:00", 14160.0, 14180.0, 14150.0, 14170.0),
            bar_model("2026-08-14 22:45:00", 14165.0, 14185.0, 14155.0, 14175.0),
            bar_model("2026-08-14 23:00:00", 14170.0, 14190.0, 14160.0, 14180.0),
        ];
        let candidate = event::WarningCandidate {
            direction: Dir::Up,
            grade: "A级".to_string(),
            level: "fine",
            s0_index: 0,
            s1_index: 0,
            s2_index: 2,
            a_move: 20.0,
            b_move: 10.0,
            a_bars: 1,
            b_bars: 1,
            retracement: 0.5,
            warning_index: 2,
            warning_kind: "strong",
            entry_score: 3.8,
            dim_a: 3.0,
            dim_b: 3.0,
            dim_warning: 3.5,
            entry: 15000.0,
            stop: 14950.0,
            target: 15100.0,
            risk: 50.0,
            rr: 1.0,
            trend_state: String::new(),
            trend_bonus: 0.0,
        };
        let mut existing = pattern_event(397, 3.8, "closed");
        existing.warning_ts = "2026-08-14 22:30:00".to_string();
        existing.entry = 14170.0;
        existing.risk = 38.675;
        existing.trigger_ts = Some("2026-08-14 22:30:00".to_string());
        existing.exit_ts = Some("2026-08-14 22:45:00".to_string());
        assert!(!has_similar_warning(&bars, &candidate, &[existing]).unwrap());
    }

    #[test]
    fn duplicate_event_ids_keeps_active_family_even_when_entry_far() {
        let mut first = pattern_event(1179, 3.8, "closed");
        first.symbol = "SA0".to_string();
        first.direction = "up".to_string();
        first.warning_ts = "2026-07-23 09:45:00".to_string();
        first.entry = 1015.0;
        first.risk = 6.0;
        first.trigger_ts = Some("2026-07-23 10:00:00".to_string());
        first.exit_ts = Some("2026-07-23 13:45:00".to_string());

        let mut second = pattern_event(1180, 3.6, "closed");
        second.symbol = "SA0".to_string();
        second.direction = "up".to_string();
        second.warning_ts = "2026-07-23 10:00:00".to_string();
        second.entry = 1017.0;
        second.risk = 7.0;
        second.trigger_ts = Some("2026-07-23 10:15:00".to_string());
        second.exit_ts = Some("2026-07-23 13:45:00".to_string());

        let mut bar_index: outcome::WarningBarIndex = HashMap::new();
        bar_index.insert(
            ("SA0".to_string(), "2026-07-23 09:45:00".to_string()),
            0usize,
        );
        bar_index.insert(
            ("SA0".to_string(), "2026-07-23 10:00:00".to_string()),
            1usize,
        );

        let mut ids = duplicate_event_ids(&[first, second], &bar_index);
        ids.sort_unstable();
        assert_eq!(ids, vec![1180]);
    }

    #[test]
    fn duplicate_event_ids_keeps_family_first_and_drops_rest() {
        let mut first = pattern_event(397, 3.8, "closed");
        first.symbol = "SS0".to_string();
        first.direction = "up".to_string();
        first.warning_ts = "2026-08-14 22:30:00".to_string();
        first.entry = 14170.0;
        first.risk = 38.675;
        first.trigger_ts = Some("2026-08-14 22:30:00".to_string());
        first.exit_ts = Some("2026-08-14 22:45:00".to_string());

        let mut second = pattern_event(1712, 3.6, "triggered");
        second.symbol = "SS0".to_string();
        second.direction = "up".to_string();
        second.warning_ts = "2026-08-14 22:45:00".to_string();
        second.entry = 14175.0;
        second.risk = 28.65;

        let mut far = pattern_event(1713, 3.4, "pending");
        far.symbol = "SS0".to_string();
        far.direction = "up".to_string();
        far.warning_ts = "2026-08-14 23:00:00".to_string();
        far.entry = 14250.0;
        far.risk = 30.0;

        let bars = vec![
            bar_model("2026-08-14 22:30:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-08-14 22:45:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-08-14 23:00:00", 0.0, 0.0, 0.0, 0.0),
        ];
        let mut bar_index: outcome::WarningBarIndex = HashMap::new();
        for (idx, bar) in bars.iter().enumerate() {
            bar_index.insert(("SS0".to_string(), bar_ts(bar)), idx);
        }

        let mut ids = duplicate_event_ids(&[first, second, far], &bar_index);
        ids.sort_unstable();
        // 1712 在 1713 预警时仍处于 triggered 持仓，入场价差再大也并入同一族。
        assert_eq!(ids, vec![1712, 1713]);
    }

    #[test]
    fn duplicate_event_ids_requires_entry_closeness_after_family_exits() {
        let mut first = pattern_event(397, 3.8, "closed");
        first.symbol = "SS0".to_string();
        first.direction = "up".to_string();
        first.warning_ts = "2026-08-14 22:30:00".to_string();
        first.entry = 14170.0;
        first.risk = 38.675;
        first.trigger_ts = Some("2026-08-14 22:30:00".to_string());
        first.exit_ts = Some("2026-08-14 22:45:00".to_string());

        let mut second = pattern_event(1712, 3.6, "closed");
        second.symbol = "SS0".to_string();
        second.direction = "up".to_string();
        second.warning_ts = "2026-08-14 22:45:00".to_string();
        second.entry = 14175.0;
        second.risk = 28.65;
        second.trigger_ts = Some("2026-08-14 22:45:00".to_string());
        second.exit_ts = Some("2026-08-14 23:00:00".to_string());

        let mut far = pattern_event(1713, 3.4, "pending");
        far.symbol = "SS0".to_string();
        far.direction = "up".to_string();
        far.warning_ts = "2026-08-14 23:15:00".to_string();
        far.entry = 14250.0;
        far.risk = 30.0;

        let bars = vec![
            bar_model("2026-08-14 22:30:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-08-14 22:45:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-08-14 23:00:00", 0.0, 0.0, 0.0, 0.0),
            bar_model("2026-08-14 23:15:00", 0.0, 0.0, 0.0, 0.0),
        ];
        let mut bar_index: outcome::WarningBarIndex = HashMap::new();
        for (idx, bar) in bars.iter().enumerate() {
            bar_index.insert(("SS0".to_string(), bar_ts(bar)), idx);
        }

        let mut ids = duplicate_event_ids(&[first, second, far], &bar_index);
        ids.sort_unstable();
        assert_eq!(ids, vec![1712]);
    }

    #[test]
    fn mark_rollover_bars_5m_exact_and_aggregated_first_after() {
        use crate::storage::entities::rollovers;
        let rollover = |ts: &str| rollovers::Model {
            symbol: "BU0".to_string(),
            ts: ts.to_string(),
            from_contract: "BU2609".to_string(),
            to_contract: "BU2610".to_string(),
            confirmed: true,
            created_at: "2026-08-05 21:10:00".to_string(),
            updated_at: "2026-08-05 21:10:00".to_string(),
        };
        let mut bars = vec![
            parse_dt("2026-08-05 15:00:00").map(dt_to_bar),
            parse_dt("2026-08-05 21:00:00").map(dt_to_bar),
            parse_dt("2026-08-05 21:15:00").map(dt_to_bar),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        mark_rollover_bars(&mut bars, &[rollover("2026-08-05 21:05:00")], "5m");
        assert!(bars.iter().all(|b| !b.rollover)); // 5m 没有 21:05 这根时不标记

        let mut bars = vec![
            parse_dt("2026-08-05 15:00:00").map(dt_to_bar),
            parse_dt("2026-08-05 21:00:00").map(dt_to_bar),
            parse_dt("2026-08-05 21:15:00").map(dt_to_bar),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        mark_rollover_bars(&mut bars, &[rollover("2026-08-05 21:05:00")], "15m");
        assert!(!bars[0].rollover);
        assert!(!bars[1].rollover);
        assert!(bars[2].rollover);
    }

    #[test]
    fn mark_rollover_models_marks_aggregated_first_bar() {
        use crate::storage::entities::rollovers;
        let rows = vec![
            kline_model("2026-08-05 15:00:00"),
            kline_model("2026-08-05 21:00:00"),
            kline_model("2026-08-05 21:15:00"),
        ];
        let rollovers = vec![rollovers::Model {
            symbol: "BU0".to_string(),
            ts: "2026-08-05 21:05:00".to_string(),
            from_contract: "BU2609".to_string(),
            to_contract: "BU2610".to_string(),
            confirmed: true,
            created_at: "2026-08-05 21:10:00".to_string(),
            updated_at: "2026-08-05 21:10:00".to_string(),
        }];
        let out = mark_rollover_models(rows, &rollovers, "15m");
        assert!(!out[0].rollover);
        assert!(!out[1].rollover);
        assert!(out[2].rollover);
        assert_eq!(out[2].ts, "2026-08-05 21:15:00");
        assert_eq!(out[2].source, "derived");
    }

    #[test]
    fn contract_prefix_strips_continuous_digits() {
        assert_eq!(contract_prefix("BU0"), "BU");
        assert_eq!(contract_prefix("RB2610"), "RB");
        assert_eq!(contract_prefix("0"), "0");
    }

    #[test]
    fn coordinator_limits_from_config_calculates_sensible_values() {
        let cfg = Config::default();
        let (interval_ms, budget) = coordinator_limits_from_config(&cfg);
        assert_eq!(interval_ms, 200); // min(400, 200)
        assert_eq!(budget, 240); // 60 + 120 + 60 = 240
    }

    #[tokio::test]
    async fn quote_trigger_and_closed_scan_recompute_from_the_winning_event_snapshot() {
        use sea_orm::ActiveModelTrait;

        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        let services = Services::new(
            db.clone(),
            config,
            std::env::temp_dir().join("event-write-conflict-test.json"),
        )
        .await
        .unwrap();
        let now = Local::now().naive_local();
        let end = now
            .date()
            .and_hms_opt(now.hour(), now.minute() / 15 * 15, 0)
            .unwrap();
        let warning = (end - ChronoDuration::minutes(15)).to_string();
        let bar_end = end.to_string();
        let quote_at = (end - ChronoDuration::seconds(5)).to_string();
        let warning_bar = bar_model(&warning, 2572.0, 2576.0, 2566.0, 2570.0);
        let bars = [
            warning_bar.clone(),
            bar_model(&bar_end, 2577.0, 2580.0, 2575.0, 2579.0),
        ];
        let mut pending = pattern_event(201, 3.8, "pending");
        pending.warning_ts = warning.clone();
        pending.detected_at = warning.clone();
        pending.last_advance_ts = Some(warning.clone());
        pending.created_at = warning.clone();
        pending.updated_at = now_ts();
        let model: pattern_events::ActiveModel = pending.clone().into();
        repo::insert_pattern_event(&db, model.reset_all())
            .await
            .unwrap();

        // The scanner read pending before the quote committed its trigger.
        let stale_scan = pending.clone();
        let triggered = services
            .apply_entry_quote(pending.clone(), 2578.0, Some(&bars[..1]), &quote_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(triggered.trigger_ts.as_deref(), Some(quote_at.as_str()));
        let mut attempted_states = Vec::new();
        let replayed = persist_event_replay(&db, stale_scan, |event| {
            attempted_states.push(event.state.clone());
            advance_event_model(event, &bars)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attempted_states, ["pending", "triggered"]);
        assert!(replayed.changed && replayed.was_triggered && !replayed.had_trigger_bar);
        let stored = repo::pattern_event_by_id(&db, pending.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, "triggered");
        assert_eq!(stored.trigger_ts.as_deref(), Some(quote_at.as_str()));
        assert_eq!(stored.trigger_bar_ts.as_deref(), Some(bar_end.as_str()));

        // A same-second change to replay progress also invalidates the snapshot.
        let mut updated = stored.clone();
        updated.last_advance_ts = Some((end + ChronoDuration::minutes(15)).to_string());
        assert!(repo::update_pattern_event_if_current(&db, &stored, updated)
            .await
            .unwrap());
        assert!(
            !repo::update_pattern_event_if_current(&db, &stored, stored.clone())
                .await
                .unwrap()
        );

        // Reverse order: an old quote snapshot must not revive an expired setup.
        let mut other = pending;
        other.id = 202;
        other.symbol = "FG0".into();
        let model: pattern_events::ActiveModel = other.clone().into();
        repo::insert_pattern_event(&db, model.reset_all())
            .await
            .unwrap();
        let stop_bars = [
            warning_bar,
            bar_model(&bar_end, 2568.0, 2570.0, 2563.0, 2564.0),
        ];
        persist_event_replay(&db, other.clone(), |event| {
            advance_event_model(event, &stop_bars)
        })
        .await
        .unwrap();
        assert!(services
            .apply_entry_quote(other, 2578.0, Some(&stop_bars[..1]), &quote_at)
            .await
            .unwrap()
            .is_none());
        let expired = repo::pattern_event_by_id(&db, 202).await.unwrap().unwrap();
        assert_eq!(expired.state, "expired");
        assert!(expired.trigger_ts.is_none());

        let rows = db
            .query_all(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Sqlite,
                "SELECT event_id, action FROM signal_delivery_outbox
             WHERE action IN ('register_warning','notice_trigger','email_trigger')
             ORDER BY event_id, action",
            ))
            .await
            .unwrap();
        let actions: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.try_get::<i64>("", "event_id").unwrap(),
                    row.try_get::<String>("", "action").unwrap(),
                )
            })
            .collect();
        assert_eq!(
            actions,
            [
                (201, "email_trigger".into()),
                (201, "notice_trigger".into()),
                (201, "register_warning".into()),
                (202, "register_warning".into()),
            ]
        );
    }

    #[tokio::test]
    async fn stale_pending_signal_expires_and_never_triggers() {
        use sea_orm::ConnectionTrait;
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        config.notify.in_app_entry_trigger = true;
        let services = Services::new(
            db.clone(),
            config,
            std::env::temp_dir().join(format!("test-stale-pending-{}.json", std::process::id())),
        )
        .await
        .unwrap();
        services.seed_symbols("RB0").await.unwrap();

        let sixty_days_ago = (chrono::Utc::now().naive_utc() + chrono::Duration::hours(8)
            - chrono::Duration::days(60))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

        db.execute_unprepared(&format!(
            "INSERT INTO pattern_events (
                id, symbol, direction, grade, level, s0_ts, s0_price, s1_ts, s1_price,
                s2_ts, s2_price, a_move, b_move, a_bars, b_bars, retracement,
                warning_ts, detected_at, warning_kind, entry_score, entry_score_dims,
                entry, stop, target, risk, rr, state, last_advance_ts,
                hold_score_history, created_at, updated_at
             ) VALUES (
                201, 'RB0', 'up', 'A级', 'fine', '2025-01-01 09:15:00', 3000,
                '2025-01-01 09:30:00', 3050, '2025-01-01 09:45:00', 3020,
                50, 30, 1, 1, 0.6, '{sixty_days_ago}', '{sixty_days_ago}',
                'wick', 4.0, '{{}}', 3100, 3020, 3200, 80, 1.25, 'pending',
                '{sixty_days_ago}', '[]', '{sixty_days_ago}', '{sixty_days_ago}'
             )"
        ))
        .await
        .unwrap();

        let snapshots = vec![MarketSnapshot {
            code: "RB0".into(),
            latest: Some(3150.0),
            change_pct: Some(1.0),
        }];

        let hits = services.entry_trigger_hits(&snapshots).await.unwrap();
        assert!(hits.is_empty(), "过期pending信号不得产生trigger hits");

        let updated = repo::pattern_event_by_id(&db, 201).await.unwrap().unwrap();
        assert_eq!(updated.state, "expired");
        assert_eq!(updated.outcome.as_deref(), Some("no_trigger"));
        assert_eq!(updated.exit_reason.as_deref(), Some("no_trigger"));
        assert!(updated.trigger_ts.is_none());
        assert!(updated.trigger_price.is_none());
    }
}

#[cfg(test)]
fn dt_to_bar(dt: DT) -> Bar {
    Bar {
        dt,
        open: 0.0,
        high: 0.0,
        low: 0.0,
        close: 0.0,
        volume: 0.0,
        hold: 0.0,
        rollover: false,
    }
}

#[cfg(test)]
fn kline_model(ts: &str) -> klines::Model {
    klines::Model {
        symbol: "BU0".to_string(),
        timeframe: "15m".to_string(),
        ts: ts.to_string(),
        open: 0.0,
        high: 0.0,
        low: 0.0,
        close: 0.0,
        volume: 0.0,
        hold: 0.0,
        source: "derived".to_string(),
    }
}
