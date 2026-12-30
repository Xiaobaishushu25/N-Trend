//! P4 V2 and V3 share admission, sizing and soft no-follow. V3 exits at the
//! native S1 and can tighten protection once on a completed adverse bar.
use super::contract_guard::ContractGuard;
use super::p3::risk_budget::{self, BudgetSettings, RiskBudget};
use super::*;
use crate::trader::model::ExecutionQuote;
use crate::trader::policy::align_protection;

pub const ID: &str = "n_p4_v1";
pub const VERSION: &str = "2";
pub const EXIT: &str = "p4_exit_v1";
pub const V3: &str = "3";
pub const V4: &str = "4";
pub const V5: &str = "5";
pub const AK_EXIT: &str = "p4_fixed_s1_ak_exit_v1";
pub const SIZING: &str = "p4_risk_budget_v1";
const MAX_TARGET_ATR: f64 = 3.5;
const DEFAULT_MIN_V3_CLEAN: f64 = 38.0;
const DEFAULT_MIN_NET_RR: f64 = 0.6;
const DEFAULT_NO_FOLLOW_STOP_R: f64 = -0.60;
const DEFAULT_S1_LOCK_RATIO: f64 = 0.70;
const DEFAULT_TRAIL_ACTIVATE_R: f64 = 1.8;
const DEFAULT_TRAIL_DISTANCE_R: f64 = 0.8;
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
    #[serde(default = "default_no_follow_stop_r")]
    pub no_follow_stop_r: f64,
    #[serde(default = "default_s1_lock_ratio")]
    pub s1_lock_ratio: f64,
    #[serde(default = "default_trail_activate_r")]
    pub trail_activate_r: f64,
    #[serde(default = "default_trail_distance_r")]
    pub trail_distance_r: f64,
    /// 15m ATR20/ATR60 下限；0 表示关闭（仅记录，供影子观察）。仅 P4 V4 支持。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub min_atr_ratio: f64,
    #[serde(default)]
    pub entry_cutoffs: BTreeMap<String, String>,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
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
            no_follow_stop_r: default_no_follow_stop_r(),
            s1_lock_ratio: default_s1_lock_ratio(),
            trail_activate_r: default_trail_activate_r(),
            trail_distance_r: default_trail_distance_r(),
            min_atr_ratio: 0.,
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
        ensure!(self.max_lots == 1, "P4 V2 固定最多一手");
        ensure!(
            self.min_v3_clean.is_finite() && self.min_v3_clean > 0. && self.min_v3_clean <= 100.,
            "P4 V3-Clean门槛必须在 (0, 100] 区间"
        );
        ensure!(
            self.min_net_rr.is_finite() && self.min_net_rr > 0.,
            "P4 净盈亏比门槛必须为正有限数"
        );
        ensure!(
            (self.min_net_rr - DEFAULT_MIN_NET_RR).abs() < 1e-12,
            "P4 V2 的净盈亏比门槛固定为0.6"
        );
        ensure!(
            self.max_target_atr.is_finite() && self.max_target_atr > 0.,
            "P4 目标ATR上限必须为正有限数"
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
        ensure!(
            self.min_atr_ratio.is_finite() && (0.0..=5.0).contains(&self.min_atr_ratio),
            "P4 ATR扩张态门槛必须在 [0, 5] 区间（0为关闭/仅记录）"
        );
        ContractGuard::validate_cutoffs(&self.entry_cutoffs, "P4")?;
        Ok(())
    }
}

pub struct P4Strategy {
    base: CandidateStrategy,
    first_ak: bool,
    budget: BudgetSettings,
    min_v3_clean: f64,
    min_net_rr: f64,
    max_target_atr: f64,
    min_atr_ratio: f64,
    entry_cutoffs: BTreeMap<String, String>,
}

impl P4Strategy {
    pub fn new(p: P4Parameters) -> Result<Self> {
        Self::for_version(p, VERSION)
    }

    fn for_version(p: P4Parameters, version: &str) -> Result<Self> {
        p.validate()?;
        ensure!(
            version == V4 || p.min_atr_ratio == 0.,
            "只有 P4 V4 支持 ATR 扩张态门槛"
        );
        let mut base = CandidateStrategy::with_min_v3_clean(p.common(), p.min_v3_clean)?
            .without_atr_floor()
            .with_min_net_rr(p.min_net_rr)?
            .with_grade_ab()
            .with_min_s1_atr_pct(0.003)?
            .with_soft_no_follow(p.no_follow_stop_r)?;
        if version == V4 {
            base = base.with_min_atr_ratio(p.min_atr_ratio)?;
        }
        base.weekend_exit_lead_seconds = WEEKEND_EXIT_LEAD_SECONDS;
        Ok(Self {
            base,
            first_ak: version == V3 || version == V4,
            budget: p.budget()?,
            min_v3_clean: p.min_v3_clean,
            min_net_rr: p.min_net_rr,
            max_target_atr: p.max_target_atr,
            min_atr_ratio: p.min_atr_ratio,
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
    fn signal_policy(&self) -> crate::trader::signals::SignalPolicy {
        crate::trader::signals::SignalPolicy {
            pattern_filter: None,
            ..crate::trader::signals::SignalPolicy::pattern()
        }
    }
    fn handles_event(&self, event: &StrategyEvent) -> bool {
        self.base.handles_event(event)
            || (self.first_ak && matches!(event, StrategyEvent::ContractBarsClosed { .. }))
    }

    fn event_state_scope(&self, event: &StrategyEvent) -> EventStateScope {
        if matches!(event, StrategyEvent::ContractBarsClosed { .. }) {
            return EventStateScope::Fields(&["holding"]);
        }
        self.base.event_state_scope(event)
    }

    fn entry_constraints(&self) -> EntryConstraints {
        self.base.entry_constraints()
    }

    fn check_entry(
        &self,
        plan: &EntryPlan,
        q: &ExecutionQuote,
        fill: f64,
        now: i64,
    ) -> EntryDecision {
        self.guard().check_entry(&self.base, plan, q, fill, now)
    }

    fn on_event(
        &self,
        event: &StrategyEvent,
        c: &StrategyContext<'_>,
        state: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        if let StrategyEvent::ContractBarsClosed {
            symbol,
            bars,
            received_at,
        } = event
        {
            return if self.first_ak {
                ak::on_bars(symbol, bars, *received_at, c, state)
            } else {
                Ok(vec![])
            };
        }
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
                self.guard().contract_block(
                    &snapshot.instrument,
                    self.base.calendar_time(plan.created_at),
                )
            };
            let lots = risk_budget::initial_volume(&snapshot, &self.budget)?;
            let target_atr = (snapshot.target - snapshot.entry) * snapshot.sign() / snapshot.atr14;
            // 含成本净空间在计划价和拟成交价两次复核。
            let forecast = snapshot.entry + snapshot.sign() * snapshot.tick;
            let (net_reward, net_loss) = snapshot.net_reward_loss(forecast);
            let net_rr = if net_loss > 0. {
                net_reward / net_loss
            } else {
                0.
            };
            let reason = reason
                .or((lots == 0).then_some("risk_budget_exceeded"))
                .or((target_atr - self.max_target_atr > 1e-9).then_some("target_atr_above_max"))
                .or((net_rr + 1e-9 < self.min_net_rr).then_some("filtered_net_rr_plan"));
            if let Some(reason) = reason {
                let mut audit: State = serde_json::from_value(state.clone())?;
                if let Some(decision) = audit.decisions.get_mut(&plan.signal_id) {
                    decision["reason"] = json!(reason);
                    decision["values"]["risk_budget_yuan"] = json!(self.budget.yuan());
                    decision["values"]["min_v3_clean"] = json!(self.min_v3_clean);
                    decision["values"]["min_atr_ratio"] = json!(self.min_atr_ratio);
                    decision["values"]["target_atr"] = json!(target_atr);
                    decision["values"]["max_target_atr"] = json!(self.max_target_atr);
                    decision["values"]["planned_net_rr"] = json!(net_rr);
                    decision["values"]["min_net_rr"] = json!(self.min_net_rr);
                }
                audit.pending.remove(&plan.signal_id);
                *state = serde_json::to_value(audit)?;
                continue;
            }
            plan.requested_volume = lots;
            plan.reason = if self.first_ak {
                "P4 V3 原生S1全平与首根反向K线保护"
            } else {
                "P4 V3评分准入与S1锁盈延迟追踪"
            }
            .into();
            plan.evidence["p4"] = json!({
                "risk_budget_yuan": self.budget.yuan(),
                "max_lots": self.budget.max_lots,
                "approved_lots": lots,
                "min_v3_clean": self.min_v3_clean,
                "min_atr_ratio": self.min_atr_ratio,
                "max_target_atr": self.max_target_atr,
                "net_rr": net_rr,
                "exit_mode": if self.first_ak { "fixed_s1_ak" } else { "s1" },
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
    fn s1_filter(&self) -> S1Filter {
        S1Filter::AboveRisk
    }
    fn profit_locked(&self, p: &ManagedPosition, tick: f64, parameters: &Value) -> bool {
        matches!(
            protection_reason_at(p, p.current_stop_price, tick, parameters, p.max_mfe_r),
            "trailing" | "s1_lock"
        )
    }
    fn crossed_reason(
        &self,
        p: &ManagedPosition,
        q: &ExecutionQuote,
        parameters: &Value,
        _: &Value,
    ) -> Option<&'static str> {
        Some(protection_reason_at(
            p,
            p.current_stop_price,
            q.tick,
            parameters,
            p.max_mfe_r,
        ))
    }
    fn target_on_fill(&self, _p: &ManagedPosition, plan: &EntryPlan) -> Option<f64> {
        plan.target_price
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
        let target_dist = (p.target_price - p.fill_price) * sign;
        let reached_target = target_dist > 0.
            && p.risk > 0.
            && (peak_r + 1e-9 >= target_dist / p.risk || (q.last - p.target_price) * sign >= 0.);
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

pub fn definition_v3(parameters: P4Parameters) -> StrategyDefinition {
    let mut d = definition(parameters);
    d.code_version = V3.into();
    d.exit_policy = AK_EXIT.into();
    if let Some(parameters) = d.parameters.as_object_mut() {
        for key in V2_EXIT_PARAMETERS {
            parameters.remove(key);
        }
    }
    d
}

/// V4：准入与 V3 相同，额外支持 `min_atr_ratio` 门槛（0=关闭仅记录）。
pub fn definition_v4(parameters: P4Parameters) -> StrategyDefinition {
    let mut d = definition(parameters);
    d.code_version = V4.into();
    d.exit_policy = AK_EXIT.into();
    if let Some(parameters) = d.parameters.as_object_mut() {
        for key in V2_EXIT_PARAMETERS {
            parameters.remove(key);
        }
    }
    d
}

const V2_EXIT_PARAMETERS: [&str; 3] = ["s1_lock_ratio", "trail_activate_r", "trail_distance_r"];

pub fn definition_v5() -> StrategyDefinition {
    StrategyDefinition {
        strategy_id: ID.into(),
        code_version: V5.into(),
        sizing_policy: "fixed_v1".into(),
        ..Default::default()
    }
}

pub fn validate_definition(d: &StrategyDefinition) -> Result<()> {
    if d.is_p4_v5() {
        ensure!(
            d.exit_policy == "n_exit_v1" && d.sizing_policy == "fixed_v1" && d.parameters.is_null(),
            "P4 V5 高顺 B 固定两手，使用原策略分批退出，不接受旧版参数"
        );
        return Ok(());
    }
    if d.strategy_id != ID {
        ensure!(
            !matches!(d.exit_policy.as_str(), EXIT | AK_EXIT) && d.sizing_policy != SIZING,
            "P4退出与金额预算模块必须配套P4策略使用"
        );
    }
    if d.strategy_id == ID {
        ensure!(
            matches!(
                (d.code_version.as_str(), d.exit_policy.as_str()),
                (VERSION, EXIT) | (V3, AK_EXIT) | (V4, AK_EXIT)
            ) && d.sizing_policy == SIZING,
            "P4必须使用与代码版本配套的退出模块及单手金额预算"
        );
        ensure!(
            !matches!(d.code_version.as_str(), V3 | V4)
                || V2_EXIT_PARAMETERS
                    .iter()
                    .all(|key| d.parameters.get(key).is_none()),
            "P4 V3/V4 不接受 V2 的锁盈与追踪参数"
        );
        let parameters = serde_json::from_value::<P4Parameters>(d.parameters.clone())?;
        parameters.validate()?;
        ensure!(
            d.code_version == V4 || parameters.min_atr_ratio == 0.,
            "只有 P4 V4 支持 ATR 扩张态门槛"
        );
    }
    Ok(())
}

pub fn register(r: &mut StrategyRegistry) {
    r.register_strategy(ID, VERSION, |p| {
        Ok(Box::new(P4Strategy::new(serde_json::from_value(
            p.clone(),
        )?)?))
    });
    r.register_strategy(ID, V3, |p| {
        Ok(Box::new(P4Strategy::for_version(
            serde_json::from_value(p.clone())?,
            V3,
        )?))
    });
    r.register_strategy(ID, V4, |p| {
        Ok(Box::new(P4Strategy::for_version(
            serde_json::from_value(p.clone())?,
            V4,
        )?))
    });
    r.register_strategy(ID, V5, |_| Ok(crate::trader::strategy::p4_high_alignment()));
    r.register_sizing(SIZING, Arc::new(RiskBudget));
    r.register_exit(EXIT, Arc::new(P4Exit));
    r.register_exit(AK_EXIT, Arc::new(ak::FixedS1AkExit));
}

pub fn preset() -> Value {
    json!({
        "id": ID,
        "label": "P4 V5 · 高顺 B · 能化固定两手分批追踪",
        "definition": definition_v5()
    })
}

pub fn legacy_preset() -> Value {
    json!({
        "id": "n_p4_v3",
        "label": "P4 V3（旧版对照）· 原生 S1 全平 + 首根反向 K 保护",
        "definition": definition_v3(P4Parameters::reference_snapshot())
    })
}

mod ak;
pub(super) use ak::AkDecision;
pub(in crate::trader) use ak::AK_STOP;
#[cfg(test)]
use ak::needs_history;
#[cfg(test)]
use ak::stop_reason;

#[cfg(test)]
#[path = "p4/tests.rs"]
mod tests;
