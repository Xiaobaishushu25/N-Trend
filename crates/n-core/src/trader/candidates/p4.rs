//! P4 V1: 1-lot systematic strategy combining V3-Clean (>=38), Far-S1 (min_net_rr>=1.0),
//! target<=3.5 ATR, a volatility floor (ATR14/entry), a trend-continuation mode for near-S1
//! signals in strong trends, Soft No-Follow (-0.60R), and two-stage S1-Lock (0.7T) + delayed
//! trailing (1.8R / 0.8R) across all active varieties.
use super::contract_guard::ContractGuard;
use super::p3::risk_budget::{self, BudgetSettings, RiskBudget};
use super::*;
use crate::trader::policy::align_protection;
use crate::trader::model::ExecutionQuote;

pub const ID: &str = "n_p4_v1";
pub const VERSION: &str = "1";
pub const EXIT: &str = "p4_exit_v1";
pub const SIZING: &str = "p4_risk_budget_v1";
const MAX_TARGET_ATR: f64 = 3.5;
const DEFAULT_MIN_V3_CLEAN: f64 = 38.0;
const DEFAULT_MIN_NET_RR: f64 = 1.0;
const DEFAULT_NO_FOLLOW_STOP_R: f64 = -0.60;
const DEFAULT_S1_LOCK_RATIO: f64 = 0.70;
const DEFAULT_TRAIL_ACTIVATE_R: f64 = 1.8;
const DEFAULT_TRAIL_DISTANCE_R: f64 = 0.8;
/// 15m ATR14 / entry 的下限（0.0025 = 0.25%）。2026-07~11 复盘：在 P4 准入口径
/// （old>=2.5、净 RR>=1、目标<=3.5 ATR）的 1,240 个信号里，ATR% 低于 0.25% 的占 31%，
/// 平均 -0.538R；剔除后其余信号从 -0.279R 升到 -0.164R。该下限与 target<=3.5 ATR
/// 不重复：目标上限按 ATR 归一化，恰好抹掉了绝对波动率信息。
const DEFAULT_MIN_ATR_PCT: f64 = 0.0025;
/// 趋势延续模式：近 S1（net_rr 低于 min_net_rr）但前一交易日处于强势同向（收盘在日线
/// MA20 一侧且贴近 20 日高/低点）时，不设固定目标，改用 1R 激活、0.8R 回撤的追踪退出。
const DEFAULT_TREND_MIN_NET_RR: f64 = 0.1;
const DEFAULT_TREND_TRAIL_ACTIVATE_R: f64 = 1.0;
const DEFAULT_TREND_TRAIL_DISTANCE_R: f64 = 0.8;
const WEEKEND_EXIT_LEAD_SECONDS: i64 = 5 * 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct P4Parameters {
    pub fees: FeeProfile,
    pub calendar: HolidayCalendar,
    #[serde(default = "default_risk_budget_yuan")]
    pub risk_budget_yuan: f64,
    #[serde(default = "default_max_lots")]
    pub max_lots: i32,
    #[serde(default = "default_min_v3_clean")]
    pub min_v3_clean: f64,
    #[serde(default = "default_min_net_rr")]
    pub min_net_rr: f64,
    #[serde(default = "default_max_target_atr")]
    pub max_target_atr: f64,
    /// ATR14/entry 的绝对波动率下限，0 表示关闭。
    #[serde(default = "default_min_atr_pct")]
    pub min_atr_pct: f64,
    /// 趋势延续模式开关。
    #[serde(default = "default_trend_mode")]
    pub trend_mode: bool,
    /// 趋势延续模式允许的最低净盈亏比（低于 min_net_rr 的近 S1 信号）。
    #[serde(default = "default_trend_min_net_rr")]
    pub trend_min_net_rr: f64,
    /// 趋势延续模式的追踪激活阈值（R）。
    #[serde(default = "default_trend_trail_activate_r")]
    pub trend_trail_activate_r: f64,
    /// 趋势延续模式的追踪回撤距离（R）。
    #[serde(default = "default_trend_trail_distance_r")]
    pub trend_trail_distance_r: f64,
    #[serde(default = "default_no_follow_stop_r")]
    pub no_follow_stop_r: f64,
    #[serde(default = "default_s1_lock_ratio")]
    pub s1_lock_ratio: f64,
    #[serde(default = "default_trail_activate_r")]
    pub trail_activate_r: f64,
    #[serde(default = "default_trail_distance_r")]
    pub trail_distance_r: f64,
    #[serde(default)]
    pub entry_cutoffs: BTreeMap<String, String>,
}

fn default_risk_budget_yuan() -> f64 {
    600.
}
fn default_max_lots() -> i32 {
    1
}
fn default_min_v3_clean() -> f64 {
    DEFAULT_MIN_V3_CLEAN
}
fn default_min_net_rr() -> f64 {
    DEFAULT_MIN_NET_RR
}
fn default_max_target_atr() -> f64 {
    MAX_TARGET_ATR
}
fn default_min_atr_pct() -> f64 {
    DEFAULT_MIN_ATR_PCT
}
fn default_trend_mode() -> bool {
    true
}
fn default_trend_min_net_rr() -> f64 {
    DEFAULT_TREND_MIN_NET_RR
}
fn default_trend_trail_activate_r() -> f64 {
    DEFAULT_TREND_TRAIL_ACTIVATE_R
}
fn default_trend_trail_distance_r() -> f64 {
    DEFAULT_TREND_TRAIL_DISTANCE_R
}
fn default_no_follow_stop_r() -> f64 {
    DEFAULT_NO_FOLLOW_STOP_R
}
fn default_s1_lock_ratio() -> f64 {
    DEFAULT_S1_LOCK_RATIO
}
fn default_trail_activate_r() -> f64 {
    DEFAULT_TRAIL_ACTIVATE_R
}
fn default_trail_distance_r() -> f64 {
    DEFAULT_TRAIL_DISTANCE_R
}

impl P4Parameters {
    pub fn reference_snapshot() -> Self {
        let mut p = Parameters::reference_snapshot();
        p.calendar.id = format!("p4-10m-{}", p.calendar.id);
        for window in &mut p.calendar.windows {
            let cutoff = label(parse_time(&window.last_close).unwrap() - 600);
            window.block_from = cutoff.clone();
            window.flat_at = cutoff;
        }
        Self {
            fees: p.fees,
            calendar: p.calendar,
            risk_budget_yuan: default_risk_budget_yuan(),
            max_lots: default_max_lots(),
            min_v3_clean: default_min_v3_clean(),
            min_net_rr: default_min_net_rr(),
            max_target_atr: default_max_target_atr(),
            min_atr_pct: default_min_atr_pct(),
            trend_mode: default_trend_mode(),
            trend_min_net_rr: default_trend_min_net_rr(),
            trend_trail_activate_r: default_trend_trail_activate_r(),
            trend_trail_distance_r: default_trend_trail_distance_r(),
            no_follow_stop_r: default_no_follow_stop_r(),
            s1_lock_ratio: default_s1_lock_ratio(),
            trail_activate_r: default_trail_activate_r(),
            trail_distance_r: default_trail_distance_r(),
            entry_cutoffs: BTreeMap::new(),
        }
    }

    fn common(&self) -> Parameters {
        Parameters {
            fees: self.fees.clone(),
            calendar: self.calendar.clone(),
        }
    }

    fn budget(&self) -> Result<BudgetSettings> {
        BudgetSettings::new(self.risk_budget_yuan, self.max_lots)
    }

    pub fn validate(&self) -> Result<()> {
        self.common().validate()?;
        self.budget()?;
        ensure!(self.max_lots == 1, "P4 V1 固定最多一手");
        ensure!(
            self.min_v3_clean.is_finite()
                && self.min_v3_clean > 0.
                && self.min_v3_clean <= 100.,
            "P4 V3-Clean门槛必须在 (0, 100] 区间"
        );
        ensure!(
            self.min_net_rr.is_finite() && self.min_net_rr > 0.,
            "P4 净盈亏比门槛必须为正有限数"
        );
        ensure!(
            self.max_target_atr.is_finite() && self.max_target_atr > 0.,
            "P4 目标ATR上限必须为正有限数"
        );
        ensure!(
            self.min_atr_pct.is_finite() && self.min_atr_pct >= 0. && self.min_atr_pct < 0.05,
            "P4 波动率门槛必须为 [0, 0.05) 之间的 ATR14/价格比例"
        );
        ensure!(
            self.trend_min_net_rr.is_finite()
                && self.trend_min_net_rr > 0.
                && self.trend_min_net_rr <= self.min_net_rr + 1e-9,
            "P4 趋势延续净盈亏比下限必须在 (0, min_net_rr] 区间"
        );
        ensure!(
            self.trend_trail_activate_r.is_finite()
                && (0.2..=5.).contains(&self.trend_trail_activate_r),
            "P4 趋势延续追踪激活必须在 [0.2, 5] R"
        );
        ensure!(
            self.trend_trail_distance_r.is_finite()
                && self.trend_trail_distance_r > 0.
                && self.trend_trail_distance_r < self.trend_trail_activate_r,
            "P4 趋势延续追踪距离必须为正且小于激活阈值"
        );
        ensure!(
            self.no_follow_stop_r.is_finite()
                && self.no_follow_stop_r > -1.
                && self.no_follow_stop_r < 0.,
            "P4 软无跟随止损R倍数必须在 (-1, 0) 之间"
        );
        ensure!(
            self.s1_lock_ratio.is_finite() && self.s1_lock_ratio > 0. && self.s1_lock_ratio <= 1.,
            "P4 S1锁盈比例必须在 (0, 1] 之间"
        );
        ensure!(
            self.trail_activate_r.is_finite() && self.trail_activate_r >= 1.,
            "P4 追踪激活阈值必须至少为 1.0R"
        );
        ensure!(
            self.trail_distance_r.is_finite()
                && self.trail_distance_r > 0.
                && self.trail_distance_r < self.trail_activate_r,
            "P4 追踪回撤距离必须为正且小于激活阈值"
        );
        ContractGuard::validate_cutoffs(&self.entry_cutoffs, "P4")?;
        Ok(())
    }
}

pub struct P4Strategy {
    base: CandidateStrategy,
    budget: BudgetSettings,
    min_v3_clean: f64,
    min_net_rr: f64,
    max_target_atr: f64,
    min_atr_pct: f64,
    trend_mode: bool,
    trend_min_net_rr: f64,
    entry_cutoffs: BTreeMap<String, String>,
}

impl P4Strategy {
    pub fn new(p: P4Parameters) -> Result<Self> {
        p.validate()?;
        // 趋势模式下基础策略先按更宽的净 RR 放行，真正的模式判定在 on_event 里做。
        let base_min_rr = if p.trend_mode {
            p.trend_min_net_rr
        } else {
            p.min_net_rr
        };
        let mut base = CandidateStrategy::with_min_v3_clean(p.common(), p.min_v3_clean)?
            .without_atr_floor()
            .with_min_net_rr(base_min_rr)?
            .with_soft_no_follow(p.no_follow_stop_r)?;
        base.weekend_exit_lead_seconds = WEEKEND_EXIT_LEAD_SECONDS;
        Ok(Self {
            base,
            budget: p.budget()?,
            min_v3_clean: p.min_v3_clean,
            min_net_rr: p.min_net_rr,
            max_target_atr: p.max_target_atr,
            min_atr_pct: p.min_atr_pct,
            trend_mode: p.trend_mode,
            trend_min_net_rr: p.trend_min_net_rr,
            entry_cutoffs: p.entry_cutoffs,
        })
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn with_test_calendar_time(mut self, timestamp: i64) -> Self {
        self.base = self.base.with_test_calendar_time(timestamp);
        self
    }

    fn guard(&self) -> ContractGuard<'_> {
        ContractGuard {
            calendar: &self.base.parameters.calendar,
            entry_cutoffs: &self.entry_cutoffs,
            weekend_lead_seconds: WEEKEND_EXIT_LEAD_SECONDS,
        }
    }
}

impl Strategy for P4Strategy {
    fn handles_event(&self, event: &StrategyEvent) -> bool {
        self.base.handles_event(event)
    }

    fn event_state_scope(&self, event: &StrategyEvent) -> EventStateScope {
        self.base.event_state_scope(event)
    }

    fn entry_constraints(&self) -> EntryConstraints {
        EntryConstraints {
            entry_timeout_seconds: Some(3),
            ..self.base.entry_constraints()
        }
    }

    fn check_entry(
        &self,
        plan: &EntryPlan,
        q: &ExecutionQuote,
        fill: f64,
        now: i64,
    ) -> EntryDecision {
        let decision = self.guard().check_entry(&self.base, plan, q, fill, now);
        if !matches!(&decision, EntryDecision::Allow) {
            return decision;
        }
        let trend = plan.evidence["p4"]["exit_mode"].as_str() == Some("trend");
        let min_rr = if trend {
            self.trend_min_net_rr
        } else {
            self.min_net_rr
        };
        let Ok(s) = serde_json::from_value::<Snapshot>(plan.evidence["candidate"].clone()) else {
            return EntryDecision::Reject("invalid_candidate_snapshot".into());
        };
        let (reward, loss) = s.net_reward_loss(fill);
        if !(loss > 0. && reward + 1e-9 >= min_rr * loss) {
            return EntryDecision::Reject("filtered_net_rr_fill".into());
        }
        decision
    }

    fn on_event(
        &self,
        event: &StrategyEvent,
        c: &StrategyContext<'_>,
        state: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        let intents = self.base.on_event(event, c, state)?;
        let mut result = vec![];
        for intent in intents {
            let TradeIntent::Open(mut plan) = intent else {
                result.push(intent);
                continue;
            };
            let snapshot: Snapshot = serde_json::from_value(plan.evidence["candidate"].clone())?;
            let reason = if SessionCalendar::contract_prefix(&snapshot.symbol)
                != SessionCalendar::contract_prefix(&snapshot.instrument)
            {
                Some("contract_metadata_mismatch")
            } else {
                self.guard()
                    .contract_block(&snapshot.instrument, self.base.calendar_time(plan.created_at))
            };
            let lots = risk_budget::initial_volume(&snapshot, &self.budget)?;
            let target_atr = (snapshot.target - snapshot.entry) * snapshot.sign() / snapshot.atr14;
            let atr_pct = if snapshot.entry > 0. && snapshot.atr14.is_finite() {
                snapshot.atr14 / snapshot.entry
            } else {
                0.
            };
            // 净空间与退出模式：net_rr >= min_net_rr 走 S1 目标；近 S1 且顺强势走趋势延续。
            let forecast = snapshot.entry + snapshot.sign() * snapshot.tick;
            let (net_reward, net_loss) = snapshot.net_reward_loss(forecast);
            let net_rr = if net_loss > 0. {
                net_reward / net_loss
            } else {
                0.
            };
            let trend_aligned = serde_json::from_value::<DailyTrend>(
                plan.evidence["source_evidence"]["daily_trend"].clone(),
            )
            .ok()
            .is_some_and(|t| {
                if snapshot.direction == Direction::Long {
                    t.close > t.ma20 && t.close >= t.high20 * 0.995
                } else {
                    t.close < t.ma20 && t.close <= t.low20 * 1.005
                }
            });
            let exit_mode = if net_rr + 1e-9 >= self.min_net_rr {
                "s1"
            } else if self.trend_mode && net_rr + 1e-9 >= self.trend_min_net_rr && trend_aligned {
                "trend"
            } else {
                ""
            };
            let reason = reason
                .or((lots == 0).then_some("risk_budget_exceeded"))
                .or((target_atr - self.max_target_atr > 1e-9).then_some("target_atr_above_max"))
                .or((atr_pct + 1e-12 < self.min_atr_pct).then_some("atr_pct_below_min"))
                .or(exit_mode.is_empty().then_some("filtered_net_rr_plan"));
            if let Some(reason) = reason {
                let mut audit: State = serde_json::from_value(state.clone())?;
                if let Some(decision) = audit.decisions.get_mut(&plan.signal_id) {
                    decision["reason"] = json!(reason);
                    decision["values"]["risk_budget_yuan"] = json!(self.budget.yuan());
                    decision["values"]["min_v3_clean"] = json!(self.min_v3_clean);
                    decision["values"]["target_atr"] = json!(target_atr);
                    decision["values"]["max_target_atr"] = json!(self.max_target_atr);
                    decision["values"]["atr_pct"] = json!(atr_pct);
                    decision["values"]["min_atr_pct"] = json!(self.min_atr_pct);
                    decision["values"]["planned_net_rr"] = json!(net_rr);
                    decision["values"]["min_net_rr"] = json!(self.min_net_rr);
                    decision["values"]["exit_mode"] = json!(exit_mode);
                    decision["values"]["trend_aligned"] = json!(trend_aligned);
                }
                audit.pending.remove(&plan.signal_id);
                *state = serde_json::to_value(audit)?;
                continue;
            }
            plan.requested_volume = lots;
            plan.reason = if exit_mode == "trend" {
                "P4 趋势延续：无固定目标 + 追踪".into()
            } else {
                "P4 V3评分准入与S1锁盈延迟追踪".into()
            };
            plan.evidence["p4"] = json!({
                "risk_budget_yuan": self.budget.yuan(),
                "max_lots": self.budget.max_lots,
                "approved_lots": lots,
                "min_v3_clean": self.min_v3_clean,
                "max_target_atr": self.max_target_atr,
                "atr_pct": atr_pct,
                "min_atr_pct": self.min_atr_pct,
                "net_rr": net_rr,
                "exit_mode": exit_mode,
                "trend_aligned": trend_aligned,
            });
            result.push(TradeIntent::Open(plan));
        }
        self.guard()
            .push_rollover_and_forced_flats(&self.base, event, c, &mut result);
        Ok(result)
    }
}

pub(in crate::trader) fn protection_reason_at(
    p: &ManagedPosition,
    stop: f64,
    tick: f64,
    parameters: &Value,
    peak_r: f64,
) -> &'static str {
    let sign = if p.direction == "up" { 1. } else { -1. };
    let activate_r = parameters["trail_activate_r"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 1.)
        .unwrap_or(DEFAULT_TRAIL_ACTIVATE_R);
    let breakeven = if tick.is_finite() && tick > 0. {
        align_protection(p.fill_price, sign, tick)
    } else {
        p.fill_price
    };
    let tol = tick.max(1e-6) * 1e-8;
    if (stop - breakeven) * sign > tol {
        if peak_r + 1e-9 >= activate_r {
            "trailing"
        } else {
            "s1_lock"
        }
    } else if (stop - p.initial_stop_price) * sign > tol {
        "no_follow_stop"
    } else {
        "stop"
    }
}

struct P4Exit;

impl ExitPolicy for P4Exit {
    fn target_on_fill(&self, p: &ManagedPosition, plan: &EntryPlan) -> Option<f64> {
        let native_target = plan.target_price?;
        // 趋势延续模式：把目标设为成交价（距离 0），退出完全交给追踪。
        // 同时不再把“不足 1R”的原生目标强推到 1R——那种结构已被证明是负期望。
        if plan.evidence["p4"]["exit_mode"].as_str() == Some("trend") {
            return Some(p.fill_price);
        }
        Some(native_target)
    }

    fn on_quote(&self, p: &ManagedPosition, q: &ExecutionQuote, parameters: &Value) -> ExitUpdate {
        let Ok(params) = serde_json::from_value::<P4Parameters>(parameters.clone()) else {
            return ExitUpdate {
                stop: p.current_stop_price,
                close: Some(("invalid_configuration".into(), None)),
            };
        };
        let sign = if p.direction == "up" { 1. } else { -1. };
        let mut stop = p.current_stop_price;
        let peak_r = p.max_mfe_r.max((q.last - p.fill_price) * sign / p.risk);
        // 趋势延续：目标距离 0，不做目标锁，只在达到激活阈值后按回撤距离追踪。
        if p.target_price > 0. && (p.target_price - p.fill_price).abs() <= q.tick * 0.5 {
            if peak_r + 1e-9 >= params.trend_trail_activate_r {
                let trail_raw =
                    p.fill_price + sign * (peak_r - params.trend_trail_distance_r) * p.risk;
                let aligned = align_protection(trail_raw, sign, q.tick);
                stop = if sign > 0. {
                    stop.max(aligned)
                } else if stop <= 0. {
                    aligned
                } else {
                    stop.min(aligned)
                };
            }
            let close = if (q.last - stop) * sign <= 0. {
                let reason = if (stop - p.fill_price) * sign > 1e-9 {
                    "trailing"
                } else if (stop - p.initial_stop_price) * sign > 1e-9 {
                    "no_follow_stop"
                } else {
                    "stop"
                };
                Some((reason.into(), None))
            } else {
                None
            };
            return ExitUpdate { stop, close };
        }
        let target_dist = (p.target_price - p.fill_price) * sign;
        let reached_target = target_dist > 0.
            && p.risk > 0.
            && (peak_r + 1e-9 >= target_dist / p.risk
                || (q.last - p.target_price) * sign >= 0.);
        if reached_target {
            let lock_raw = p.fill_price + sign * params.s1_lock_ratio * target_dist;
            let candidate = if peak_r + 1e-9 >= params.trail_activate_r {
                let trail_raw = p.fill_price + sign * (peak_r - params.trail_distance_r) * p.risk;
                if sign > 0. {
                    lock_raw.max(trail_raw)
                } else {
                    lock_raw.min(trail_raw)
                }
            } else {
                lock_raw
            };
            let aligned = align_protection(candidate, sign, q.tick);
            stop = if sign > 0. {
                stop.max(aligned)
            } else if stop <= 0. {
                aligned
            } else {
                stop.min(aligned)
            };
        }
        let close = if (q.last - stop) * sign <= 0. {
            Some((
                protection_reason_at(p, stop, q.tick, parameters, peak_r).into(),
                None,
            ))
        } else {
            None
        };
        ExitUpdate { stop, close }
    }
}

pub fn definition(parameters: P4Parameters) -> StrategyDefinition {
    StrategyDefinition {
        strategy_id: ID.into(),
        code_version: VERSION.into(),
        revision: "1".into(),
        exit_policy: EXIT.into(),
        sizing_policy: SIZING.into(),
        parameters: serde_json::to_value(parameters).unwrap(),
    }
}

pub fn validate_definition(d: &StrategyDefinition) -> Result<()> {
    if d.strategy_id != ID {
        ensure!(
            d.exit_policy != EXIT && d.sizing_policy != SIZING,
            "P4退出与金额预算模块必须配套P4策略使用"
        );
    }
    if d.strategy_id == ID {
        ensure!(
            d.code_version == VERSION && d.exit_policy == EXIT && d.sizing_policy == SIZING,
            "P4必须使用配套单手金额预算和S1锁盈追踪退出模块"
        );
        let parameters = serde_json::from_value::<P4Parameters>(d.parameters.clone())?;
        parameters.validate()?;
    }
    Ok(())
}

pub fn register(r: &mut StrategyRegistry) {
    r.register_strategy(ID, VERSION, |p| {
        Ok(Box::new(P4Strategy::new(serde_json::from_value(p.clone())?)?))
    });
    r.register_sizing(SIZING, Arc::new(RiskBudget));
    r.register_exit(EXIT, Arc::new(P4Exit));
}

pub fn preset() -> Value {
    json!({
        "id": ID,
        "label": "P4 V1 · V3评分 / S1锁盈追踪",
        "definition": definition(P4Parameters::reference_snapshot())
    })
}

#[cfg(test)]
#[path = "p4/tests.rs"]
mod tests;
