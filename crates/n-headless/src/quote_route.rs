//! 行情源分级与自动切换。
//!
//! 对应 `docs/2026-12-03 行情源分级与自动切换方案-v2.md`。这个模块只负责
//! **判定与决策**，不直接碰事件流：
//!
//! 1. [`SourceId`]：把 CTP 端口与天勤统一成一个可排序、可观测的标识，
//!    执行上仍然分别分支（协议、游标、健康模型都不同）。
//! 2. [`ctp_port_order`] / [`select_source`]：确定性选源（强制 > 偏好顺序 >
//!    沿用当前），不再有 `broker_id != "9999"` 这种隐式偏好。
//! 3. [`Coverage`]：L1(关键 100%) / L2(逐交易所) / L3(总体) 三层覆盖，
//!    禁止跨层加权平均；分母按逐合约交易时段计算。
//! 4. [`SourceTelemetry`]：逐合约遥测的基线推进；`R1 序号前进 ∧ R2 交易所
//!    时间前进` 才算有效新行情，所以陈旧快照不会把"健康"骗过去。
//! 5. [`ProbeTracker`]：预检的三种结论（强合格 / 弱合格 / 不合格），
//!    弱合格只放开切换、不放开入场（§3.5）。
//! 6. [`TickGate`]：排序水位（按 `(源, 合约)`，换源清空）+ 最后已接受指纹
//!    （按合约，换源保留一条），挡住切换缝上的重复与乱序行情。
//! 7. [`SubscriptionLease`]：只退订差集，绝不退订正在供数的合约。
//! 8. [`RouteEvaluator`]：状态机 + 冷却 + 封禁 + route history。

mod opening;
pub(crate) mod stats;

use chrono::{DateTime, Local};
use n_core::config::{QuoteRouteConfig, QuoteRouteMode};
use n_core::trader::client::{Capability, CtpMarketHealth, InstrumentHealth};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

// ───────────────────────────── 1. SourceId ─────────────────────────────

/// 统一的行情源标识。
///
/// 天勤不是"8765 这个普通端口"：协议（long-poll vs SSE）、游标
/// （event_id vs seq_id）、健康模型都不同。建模统一、执行分支。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SourceId {
    Ctp(u16),
    Tianqin,
}

impl SourceId {
    pub fn ctp_port(self) -> Option<u16> {
        match self {
            Self::Ctp(port) => Some(port),
            Self::Tianqin => None,
        }
    }

    /// 日志与 route history 里的稳定标识，例如 `ctp:8769` / `tianqin`。
    pub fn label(self) -> String {
        match self {
            Self::Ctp(port) => format!("ctp:{port}"),
            Self::Tianqin => "tianqin".into(),
        }
    }

    /// `Section 8.3` 的结构化输出：`{"kind":"ctp","port":8769}`。
    pub fn to_json(self) -> serde_json::Value {
        match self {
            Self::Ctp(port) => serde_json::json!({"kind": "ctp", "port": port}),
            Self::Tianqin => serde_json::json!({"kind": "tianqin"}),
        }
    }
}

impl std::fmt::Display for SourceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label())
    }
}

/// 一个可被选中的 CTP 端口。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortCandidate {
    pub port: u16,
    pub broker_id: String,
    /// 端口背后是否有可用的 CTP 账户（禁用账户不参与供数）。
    pub enabled: bool,
}

/// SimNow 的柜台标识，用于配置过滤及实盘质量比较。
const SIMNOW_BROKER_ID: &str = "9999";
/// 没有任何账户配置时的默认桥接端口，保持旧行为。
const DEFAULT_BRIDGE_PORT: u16 = 8766;

pub fn is_simnow(broker_id: &str) -> bool {
    broker_id.trim() == SIMNOW_BROKER_ID
}

/// 选源结果：把"为什么选它"和"有没有被强制"分开，便于观测与审计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceSelection {
    /// `forced_source` / `forced_ctp_port` 生效。
    Forced(SourceId),
    /// 按确定性顺序选出。
    Chosen(SourceId),
    /// 没有可用源。
    Unavailable,
}

impl SourceSelection {
    /// 选出的源；`Unavailable` 表示没有可用源。
    pub fn source(&self) -> Option<SourceId> {
        match self {
            Self::Forced(source) | Self::Chosen(source) => Some(*source),
            Self::Unavailable => None,
        }
    }
}

/// CTP 端口尝试顺序（确定性，无隐式加权）。
///
/// - `forced_ctp_port` 非 0：只允许该端口（强制拥有最高优先级）。
/// - `preferred_ports` 非空：**严格**按配置顺序，只保留确实可用的端口；
///   没写进配置的桥接不会插到前面，也不会被后半段偷偷用上（行为可审计）。
/// - 空：沿用当前已生效的端口；没有当前端口时按端口号升序。
/// - 一个候选都没有（实例尚未初始化）：退回默认桥接端口，保持旧行为。
pub fn ctp_port_order(
    cfg: &QuoteRouteConfig,
    ports: &[PortCandidate],
    current: Option<u16>,
) -> Vec<u16> {
    if let Some(forced) = cfg.forced_port() {
        return (!cfg.market_port_disabled(forced))
            .then_some(vec![forced])
            .unwrap_or_default();
    }

    let mut usable: Vec<u16> = ports
        .iter()
        .filter(|candidate| candidate.enabled)
        .filter(|candidate| !cfg.market_port_disabled(candidate.port))
        .filter(|candidate| cfg.allow_simnow || !is_simnow(&candidate.broker_id))
        .map(|candidate| candidate.port)
        .collect();
    usable.sort_unstable();
    usable.dedup();

    if !cfg.preferred_ports.is_empty() {
        let mut ordered: Vec<u16> = Vec::new();
        for port in &cfg.preferred_ports {
            if usable.contains(port) && !ordered.contains(port) {
                ordered.push(*port);
            }
        }
        return ordered;
    }

    let mut ordered = Vec::new();
    if let Some(current) = current.filter(|port| usable.contains(port)) {
        ordered.push(current);
        ordered.extend(usable.iter().copied().filter(|port| *port != current));
    } else {
        ordered = usable;
    }
    if ordered.is_empty() {
        ordered.push(DEFAULT_BRIDGE_PORT);
    }
    ordered
}

/// 四层优先级（§9.1）：强制 > disabled > observe > auto。
///
/// `disabled` / `observe` 的实际选源规则完全相同，区别只在"要不要真的切"。
pub fn select_source(
    cfg: &QuoteRouteConfig,
    ports: &[PortCandidate],
    tianqin_available: bool,
    current: Option<SourceId>,
) -> SourceSelection {
    let tianqin_ok = tianqin_available && cfg.allow_tianqin;
    if cfg.forced_kind() == Some("tianqin") {
        return if tianqin_ok {
            SourceSelection::Forced(SourceId::Tianqin)
        } else {
            SourceSelection::Unavailable
        };
    }
    if let Some(forced) = cfg.forced_port() {
        let available = ports.iter().any(|candidate| {
            candidate.port == forced
                && candidate.enabled
                && !cfg.market_port_disabled(forced)
                && (cfg.allow_simnow || !is_simnow(&candidate.broker_id))
        });
        return if available {
            SourceSelection::Forced(SourceId::Ctp(forced))
        } else {
            SourceSelection::Unavailable
        };
    }
    let ordered = ctp_port_order(cfg, ports, current.and_then(SourceId::ctp_port));
    match ordered.first() {
        Some(port) => {
            let source = SourceId::Ctp(*port);
            if cfg.forced_port().is_some() {
                SourceSelection::Forced(source)
            } else {
                SourceSelection::Chosen(source)
            }
        }
        None if tianqin_ok => SourceSelection::Chosen(SourceId::Tianqin),
        None => SourceSelection::Unavailable,
    }
}

// ─────────────────────── 2. 逐合约判定与覆盖 ───────────────────────

/// 单个合约的一次判定结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TickVerdict {
    /// R1 ∧ R2 ∧ R3 全部满足：有效新行情。
    Valid,
    /// 无基线时的第 1 条：只记基线，不计有效（§3.5）。
    BaselineOnly,
    /// 有 tick 但交易所时间没前进：陈旧快照（P6）。
    Stale,
    /// 窗口内没有新 tick。
    Silent,
    /// 桥接遥测里没有这个合约。
    Missing,
}

impl TickVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::BaselineOnly => "baseline",
            Self::Stale => "stale",
            Self::Silent => "silent",
            Self::Missing => "missing",
        }
    }
}

/// 一个待判定的合约，以及它在风险分层里的位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractExpectation {
    /// 合约代码（大写比较）。
    pub contract: String,
    /// CTP 订阅时必须使用的标准写法。
    ///
    /// CTP 的 `InstrumentID` 大小写随交易所而定：郑商所 / 中金所是**大写**
    /// （`MA701`、`IF2701`），上期所 / 大商所 / 能源中心 / 广期所是**小写**
    /// （`fu2701`、`pp2701`、`sc2701`、`si2701`）。国泰实盘对写法严格校验：
    /// 写法不对时 `SubscribeMarketData` 照样返回 `ErrorID=0`，但**一个 tick
    /// 都不推**。2026-12-09 上午 8770 全天只有 CZCE 有数据就是这个原因。
    ///
    /// 内部所有比对仍用 `contract`（大写），只有下发订阅用 `wire`。
    pub wire: String,
    /// 交易所（SHFE / DCE / CZCE / CFFEX / INE / GFEX）。
    pub exchange: String,
    /// L1 风险关键合约（持仓 / 活动委托 / 挂单）。
    pub key: bool,
    /// 哨兵合约（各活跃交易所的高流动性主力），不允许弱合格。
    pub sentinel: bool,
}

/// 按交易所把合约代码转成 CTP 标准写法。
///
/// 不做"混排原样保留"：`Fu2701` 一类一定不是合法 `InstrumentID`，
/// 保留它只会在下一次排查时继续误导人。
pub fn wire_instrument_case(contract: &str, exchange: &str) -> String {
    let trimmed = contract.trim();
    match exchange.trim().to_ascii_uppercase().as_str() {
        "CZCE" | "CFFEX" => trimmed.to_ascii_uppercase(),
        _ => trimmed.to_ascii_lowercase(),
    }
}

impl ContractExpectation {
    pub fn new(
        contract: impl Into<String>,
        exchange: impl Into<String>,
        key: bool,
        sentinel: bool,
    ) -> Self {
        let contract = contract.into().trim().to_ascii_uppercase();
        let exchange = exchange.into().trim().to_ascii_uppercase();
        let wire = wire_instrument_case(&contract, &exchange);
        Self {
            contract,
            wire,
            exchange,
            key,
            sentinel,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExchangeCoverage {
    pub required: usize,
    pub valid: usize,
    pub ratio: f64,
}

impl ExchangeCoverage {
    fn new(required: usize, valid: usize) -> Self {
        Self {
            required,
            valid,
            ratio: if required == 0 {
                1.0
            } else {
                valid as f64 / required as f64
            },
        }
    }
}

/// 天勤回切判据：首选 CTP 的在交易哨兵连续 5 次采样有效（约 10 秒）。
const TIANQIN_FAILBACK_STREAK: u32 = 5;

/// 一次健康判定的完整结果。
///
/// `known=false` 表示这个源没有逐合约遥测（天勤 / 旧桥），此时不做覆盖判定：
/// 拿全局水位冒充逐合约覆盖，正是 P4 的错误。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Coverage {
    pub known: bool,
    /// L1：风险关键合约覆盖率。
    pub l1: f64,
    /// L3：总体覆盖率。
    pub l3: f64,
    pub by_exchange: BTreeMap<String, ExchangeCoverage>,
    pub per_contract: BTreeMap<String, TickVerdict>,
    /// 受影响的合约（L1 缺失 ∪ 失效交易所的全部合约）。
    pub blocked: BTreeSet<String>,
    /// 有新 tick，但全部是陈旧快照。
    pub stale_only: bool,
    /// 基线尚未建立（启动/换源后的首轮），此轮不判故障。
    pub warming: bool,
    /// 仅诊断：`now - max(last_recv_at)`。
    pub staleness: Option<f64>,
    /// 仅诊断：`last_recv_at - last_exchange_ts`。
    pub skew: Option<f64>,
    pub expected: usize,
    pub valid: usize,
    pub key_expected: usize,
    pub key_valid: usize,
    /// 只有跨源对照确认后的故障才允许触发自动切换；普通覆盖率仅用于诊断。
    pub confirmed_fault: Option<String>,
    /// CTP sources that can corroborate the same contract in this sample.
    pub contract_witnesses: BTreeSet<SourceId>,
    /// 自证静默：key 合约级（只拦该合约新开仓，不切源）。
    pub silent_keys: BTreeSet<String>,
    /// 自证静默：整源级（在交易哨兵 ∪ key 全部无有效 tick）。
    pub source_silent: bool,
    /// 静默期开仓护栏：只拦新开仓，**不进** `blocked` / `was_blocked`，
    /// 避免切源回到 `Active` 时让全市场再冻一次 `warmup_ticks`。
    pub silent_guard: BTreeSet<String>,
    /// 天勤回切：首选 CTP 的在交易哨兵连续有效采样数。
    pub tianqin_failback_streak: u32,
    pub verified_live: Option<SourceId>,
    pub active_simnow: bool,
}

impl Coverage {
    /// 天勤回切就绪：首选 CTP 的在交易哨兵已连续有效一段时间。
    ///
    /// 只看哨兵不看 key——冷门 key 十几秒没成交很正常，用它当门槛会让
    /// 计数器反复清零，主源明明恢复了也切不回来。
    pub fn tianqin_failback_ready(&self) -> bool {
        self.tianqin_failback_streak >= TIANQIN_FAILBACK_STREAK
    }

    /// 无逐合约遥测的源：覆盖率未知，不参与判定。
    pub fn unknown() -> Self {
        Self {
            known: false,
            l1: 1.0,
            l3: 1.0,
            ..Self::default()
        }
    }

    pub fn ok(&self, cfg: &QuoteRouteConfig) -> bool {
        if !self.known || self.warming {
            return true;
        }
        if self.l1 + 1e-9 < cfg.key_coverage_min() {
            return false;
        }
        if self
            .by_exchange
            .values()
            .any(|row| row.ratio + 1e-9 < cfg.exchange_coverage_min())
        {
            return false;
        }
        self.l3 + 1e-9 >= cfg.overall_coverage_min()
    }

    /// 判定不合格的原因（稳定字符串，可直接进 audit）。
    pub fn reasons(&self, cfg: &QuoteRouteConfig) -> Vec<String> {
        let mut reasons = Vec::new();
        if !self.known {
            return reasons;
        }
        if self.key_expected > 0 && self.l1 + 1e-9 < cfg.key_coverage_min() {
            reasons.push("l1_coverage_missing".to_string());
        }
        for (exchange, row) in &self.by_exchange {
            if row.required > 0 && row.ratio + 1e-9 < cfg.exchange_coverage_min() {
                reasons.push(format!("exchange_coverage_missing:{exchange}"));
            }
        }
        if self.expected > 0 && self.l3 + 1e-9 < cfg.overall_coverage_min() {
            reasons.push("overall_coverage_missing".to_string());
        }
        if self.stale_only {
            reasons.push("stale_snapshots_only".to_string());
        }
        reasons
    }

    pub fn to_json(&self) -> serde_json::Value {
        if !self.known {
            return serde_json::json!({"known": false});
        }
        let by_exchange: BTreeMap<&str, f64> = self
            .by_exchange
            .iter()
            .map(|(exchange, row)| (exchange.as_str(), row.ratio))
            .collect();
        let verdicts: BTreeMap<&str, &str> = self
            .per_contract
            .iter()
            .map(|(contract, verdict)| (contract.as_str(), verdict.as_str()))
            .collect();
        serde_json::json!({
            "known": true,
            "l1": self.l1,
            "l3": self.l3,
            "by_exchange": by_exchange,
            "expected": self.expected,
            "valid": self.valid,
            "key_expected": self.key_expected,
            "key_valid": self.key_valid,
            "confirmed_fault": self.confirmed_fault,
            "stale_only": self.stale_only,
            "warming": self.warming,
            "staleness": self.staleness,
            "skew": self.skew,
            "verdicts": verdicts,
        })
    }
}

/// 逐合约遥测的滚动基线：每个源一份。
///
/// 基线比较的是"同一合约上一份状态"，不与本机时钟对时（§3.4），
/// 因此本机与交易所的时钟偏差不会造成误判。
#[derive(Clone, Debug, Default)]
pub struct SourceTelemetry {
    baseline: BTreeMap<String, InstrumentHealth>,
}

impl SourceTelemetry {
    /// 用一份最新 health 求逐合约判定，并推进基线。
    pub fn observe(&mut self, health: &CtpMarketHealth) -> BTreeMap<String, TickVerdict> {
        let mut verdicts = BTreeMap::new();
        for row in &health.instruments {
            let key = row.id.trim().to_ascii_uppercase();
            if key.is_empty() {
                continue;
            }
            // 订阅了但一条 tick 都没收到：没有可用基线，不能拿它当"订阅前状态"，
            // 否则第一条陈旧缓存会因为 "ts > 0" 被误判为前进（P6）。
            let usable_baseline = row.count > 0 && row.last_exchange_ts > 0.0;
            let verdict = if !usable_baseline {
                TickVerdict::Missing
            } else {
                match self.baseline.get(&key) {
                    None => {
                        // 无基线：无论看起来多新，第一条只记基线。
                        TickVerdict::BaselineOnly
                    }
                    Some(previous) => {
                        if row.advanced_since(previous) {
                            TickVerdict::Valid
                        } else if row.last_recv_at > previous.last_recv_at {
                            // 收到了新包，但交易所时间没前进：陈旧快照。
                            TickVerdict::Stale
                        } else {
                            TickVerdict::Silent
                        }
                    }
                }
            };
            verdicts.insert(key.clone(), verdict);
            if usable_baseline {
                self.baseline.insert(key, row.clone());
            }
        }
        verdicts
    }
}

/// 三层覆盖判定（§4.1）。分母只含当前确实处于交易时段的合约（§4.2）。
pub fn evaluate_coverage(
    _cfg: &QuoteRouteConfig,
    expected: &[ContractExpectation],
    verdicts: &BTreeMap<String, TickVerdict>,
    health: Option<&CtpMarketHealth>,
    now: f64,
    local: &DateTime<Local>,
) -> Coverage {
    let mut coverage = Coverage {
        known: true,
        ..Coverage::default()
    };
    let mut stale_seen = false;
    let mut valid_seen = false;
    let mut silent_seen = false;
    let mut baseline_seen = false;
    let mut exchanges: BTreeMap<String, (usize, usize)> = BTreeMap::new();

    for row in expected {
        // 休市/已收盘合约不判故障，也不进分母。
        if !n_core::scheduler::is_symbol_trading_time(&row.contract, local) {
            continue;
        }
        let verdict = verdicts
            .get(&row.contract)
            .copied()
            .unwrap_or(TickVerdict::Missing);
        coverage.per_contract.insert(row.contract.clone(), verdict);
        coverage.expected += 1;
        if row.key {
            coverage.key_expected += 1;
        }
        let entry = exchanges
            .entry(row.exchange.clone())
            .or_insert((0_usize, 0_usize));
        entry.0 += 1;
        match verdict {
            TickVerdict::Valid => {
                coverage.valid += 1;
                entry.1 += 1;
                valid_seen = true;
                if row.key {
                    coverage.key_valid += 1;
                }
            }
            TickVerdict::Stale => {
                stale_seen = true;
            }
            TickVerdict::BaselineOnly => baseline_seen = true,
            TickVerdict::Silent => silent_seen = true,
            TickVerdict::Missing => {}
        }
    }

    // 没有任何应交易合约：休市，不判故障。
    if coverage.expected == 0 {
        coverage.l1 = 1.0;
        coverage.l3 = 1.0;
        coverage.warming = false;
        return coverage;
    }

    coverage.l1 = if coverage.key_expected == 0 {
        1.0
    } else {
        coverage.key_valid as f64 / coverage.key_expected as f64
    };
    coverage.l3 = coverage.valid as f64 / coverage.expected as f64;
    for (exchange, (required, valid)) in exchanges {
        coverage
            .by_exchange
            .insert(exchange, ExchangeCoverage::new(required, valid));
    }
    coverage.stale_only = stale_seen && !valid_seen;
    // 启动/换源后的首轮：已经收到 tick、但还没有可比较的基线。
    // 如果连一条 tick 都没有（全是 Missing），那是真故障，不能借 warming 拖延。
    coverage.warming = baseline_seen && !valid_seen && !stale_seen && !silent_seen;

    // 只有真实风险敞口缺行情才进入开仓阻断；普通/低流动性合约和逐所覆盖
    // 继续展示诊断，但不能单独判死整个行情源。
    for row in expected {
        let Some(verdict) = coverage.per_contract.get(&row.contract) else {
            continue;
        };
        let l1_missing = row.key && *verdict != TickVerdict::Valid;
        if l1_missing {
            coverage.blocked.insert(row.contract.clone());
        }
    }

    if let Some(health) = health {
        let mut latest_recv = 0.0_f64;
        let mut worst_skew: Option<f64> = None;
        for row in &health.instruments {
            if row.last_recv_at > 0.0 {
                latest_recv = latest_recv.max(row.last_recv_at);
            }
            if row.last_recv_at > 0.0 && row.last_exchange_ts > 0.0 {
                let skew = row.last_recv_at - row.last_exchange_ts;
                worst_skew = Some(worst_skew.map_or(skew, |current| current.max(skew)));
            }
        }
        if latest_recv > 0.0 && now >= latest_recv {
            coverage.staleness = Some(now - latest_recv);
        }
        coverage.skew = worst_skew;
    }

    coverage
}

// ───────────────────────── 3. 预检（探针） ─────────────────────────

/// 预检单个样本的结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeVerdict {
    /// 强合格：预检窗口内至少拿到两条交易所时间前进的新 tick。
    Strong,
    /// 弱合格：无基线、窗口内只有 1 条且在绝对时间窗内。
    /// 允许切换提交，但**不解除该合约的入场阻断**。
    Weak,
    /// 不合格。
    Fail,
}

impl ProbeVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strong => "strong",
            Self::Weak => "weak",
            Self::Fail => "fail",
        }
    }

    pub fn passed(self) -> bool {
        !matches!(self, Self::Fail)
    }
}

#[derive(Clone, Debug)]
pub struct ProbeSample {
    pub contract: String,
    pub key: bool,
    pub sentinel: bool,
    pub verdict: ProbeVerdict,
    pub detail: String,
}

impl ProbeSample {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "contract": self.contract,
            "key": self.key,
            "sentinel": self.sentinel,
            "verdict": self.verdict.as_str(),
            "detail": self.detail,
        })
    }
}

/// 一次预检窗口内的逐样本追踪器。
#[derive(Clone, Debug, Default)]
pub struct ProbeTracker {
    samples: Vec<ProbeState>,
    stale_limit_secs: f64,
}

#[derive(Clone, Debug)]
struct ProbeState {
    contract: String,
    key: bool,
    sentinel: bool,
    /// 订阅前读到的基线（None = 该源从未见过这个合约）。
    baseline: Option<InstrumentHealth>,
    /// 窗口内第一次观测。
    first: Option<InstrumentHealth>,
    latest: Option<InstrumentHealth>,
    verdict: ProbeVerdict,
    detail: String,
}

/// 哨兵的绝对时间检查：时间戳必须真的接近现在。
///
/// "时间在走但成交量冻结"的假活、以及停在几个小时前的缓存快照，
/// 都不能用来证明"通道活着"。
fn sentinel_is_fresh(last_exchange_ts: f64, now: f64, stale_limit_secs: f64) -> bool {
    last_exchange_ts > 0.0 && now - last_exchange_ts <= stale_limit_secs
}

impl ProbeTracker {
    pub fn new(
        expected: &[ContractExpectation],
        health_before: Option<&CtpMarketHealth>,
        stale_limit_secs: f64,
    ) -> Self {
        let samples = expected
            .iter()
            .map(|row| ProbeState {
                contract: row.contract.clone(),
                key: row.key,
                sentinel: row.sentinel,
                // 订阅了但一条 tick 都没有的合约没有可用基线：
                // 拿它当基线会让订阅后第一条陈旧缓存直接"前进"（P6）。
                baseline: health_before
                    .and_then(|health| health.instrument(&row.contract))
                    .filter(|row| row.count > 0 && row.last_exchange_ts > 0.0)
                    .cloned(),
                first: None,
                latest: None,
                // 初始态与定级规则一致：哨兵未验证 = Fail（源级），
                // key 合约未验证 = Weak（合约级，不否决整源）。
                verdict: if row.sentinel {
                    ProbeVerdict::Fail
                } else {
                    ProbeVerdict::Weak
                },
                detail: "no_tick".into(),
            })
            .collect();
        Self {
            samples,
            stale_limit_secs: stale_limit_secs.max(0.0),
        }
    }

    /// 用窗口内的一次 health 采样推进判定。可以反复调用，结论只升不降。
    ///
    /// 定级分两类证据：
    /// - **源级**（哨兵）：必须是 `Strong`，否则整源 `Fail`。哨兵是高流动性主力，
    ///   5 秒 2 条 tick 是合理预期；它不合格才说明"这条通道坏了"。
    /// - **合约级**（key 合约）：达不到 `Strong` 只降为 `Weak`，**不通杀整源**。
    ///   冷门合约十几秒没有成交通常正常，用一个冷合约否掉整条健康通道，
    ///   会让"想切的时候切不动、还把它封 10 分钟"（2026-12-08 评审）。
    pub fn observe(&mut self, health: &CtpMarketHealth, now: f64) {
        for sample in &mut self.samples {
            let shortfall = if sample.sentinel {
                ProbeVerdict::Fail
            } else {
                ProbeVerdict::Weak
            };
            let Some(current) = health.instrument(&sample.contract).cloned() else {
                if sample.verdict != ProbeVerdict::Fail {
                    continue;
                }
                sample.detail = "missing".into();
                sample.verdict = shortfall;
                continue;
            };
            if current.count == 0 {
                sample.detail = "no_tick".into();
                sample.latest = Some(current);
                sample.verdict = shortfall;
                continue;
            }
            let verdict = match (&sample.baseline, &sample.first) {
                // 已有基线：至少两条新 tick 且交易所时间前进才算通过。
                (Some(baseline), _) => {
                    if current.count.saturating_sub(baseline.count) >= 2
                        && current.last_exchange_ts > baseline.last_exchange_ts
                        && current.seq >= baseline.seq
                    {
                        sample.detail = "two_ticks_advanced_since_baseline".into();
                        ProbeVerdict::Strong
                    } else if current.advanced_since(baseline) {
                        sample.detail = "waiting_second_tick".into();
                        shortfall
                    } else if current.last_recv_at > baseline.last_recv_at {
                        sample.detail = "stale_snapshot".into();
                        shortfall
                    } else {
                        sample.detail = "no_new_tick".into();
                        shortfall
                    }
                }
                // 无基线：第 1 条只记基线；其后至少再来两条新 tick。
                (None, None) => {
                    sample.first = Some(current.clone());
                    sample.detail = "baseline_recorded".into();
                    shortfall
                }
                (None, Some(first)) => {
                    if current.count.saturating_sub(first.count) >= 2
                        && current.last_exchange_ts > first.last_exchange_ts
                    {
                        sample.detail = "two_ticks_advanced".into();
                        ProbeVerdict::Strong
                    } else if current.advanced_since(first) {
                        sample.detail = "waiting_second_tick".into();
                        shortfall
                    } else {
                        sample.detail = "stale_snapshot".into();
                        shortfall
                    }
                }
            };
            // 只升不降：强合格一旦达成不会被后续噪声打回；
            // 弱合格则必须随窗口过期而降级（§3.5 的绝对时间窗）。
            sample.verdict = match (sample.verdict, verdict) {
                (ProbeVerdict::Strong, _) | (_, ProbeVerdict::Strong) => ProbeVerdict::Strong,
                (_, verdict) => verdict,
            };
            // 哨兵的绝对量纲检查（§3.4）：通道活不活不能用相对基线证明。
            // 时间戳停在几个小时前的"假活"（时间在走、成交量冻结）必须被拦下。
            if sample.sentinel
                && sample.verdict == ProbeVerdict::Strong
                && !sentinel_is_fresh(current.last_exchange_ts, now, self.stale_limit_secs)
            {
                sample.verdict = ProbeVerdict::Fail;
                sample.detail = "sentinel_stale_timestamp".into();
            }
            sample.latest = Some(current);
        }
    }

    /// 预检通过的判据：**没有任何源级失败**，且至少有强证据。
    ///
    /// 以前要求"全部样本 Strong"，等于让一个冷门合约否决整条通道；
    /// 现在哨兵（源级）才是硬门槛，key 合约只到 `Weak` 也能切过去，
    /// 代价是那些合约继续保持入场阻断（`weak_contracts()` → `blocks`）。
    pub fn passed(&self) -> bool {
        !self.samples.is_empty()
            && self.samples.iter().all(|sample| sample.verdict.passed())
            && self
                .samples
                .iter()
                .any(|sample| sample.verdict == ProbeVerdict::Strong)
    }

    fn verified_contract(&self, contract: &str, now: f64) -> bool {
        self.samples
            .iter()
            .find(|sample| sample.contract == contract)
            .and_then(|sample| {
                sample
                    .latest
                    .as_ref()
                    .zip(sample.baseline.as_ref().or(sample.first.as_ref()))
            })
            .is_some_and(|(latest, baseline)| {
                fresh_contract_quote(latest, now) && latest.advanced_since(baseline)
            })
    }

    pub fn coverage(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let passed = self
            .samples
            .iter()
            .filter(|sample| sample.verdict.passed())
            .count();
        passed as f64 / self.samples.len() as f64
    }

    /// 弱合格通过的合约：可以切过去，但这些合约必须继续保持入场阻断（§3.5）。
    pub fn weak_contracts(&self) -> BTreeSet<String> {
        self.samples
            .iter()
            .filter(|sample| sample.verdict == ProbeVerdict::Weak)
            .map(|sample| sample.contract.clone())
            .collect()
    }

    pub fn rows(&self) -> Vec<ProbeSample> {
        self.samples
            .iter()
            .map(|sample| ProbeSample {
                contract: sample.contract.clone(),
                key: sample.key,
                sentinel: sample.sentinel,
                verdict: sample.verdict,
                detail: sample.detail.clone(),
            })
            .collect()
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "coverage": self.coverage(),
            "passed": self.passed(),
            "samples": self.rows().iter().map(ProbeSample::to_json).collect::<Vec<_>>(),
        })
    }
}

// ───────────────────────── 4. TickGate ─────────────────────────

/// 一笔行情的去重指纹。
///
/// `volume=None` 表示该源不提供成交量（天勤事件流），此时指纹退化为
/// `(交易所时间, 价格)`，仍然能挡住"完全重复"的那一拍。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TickFingerprint {
    pub exchange_ts: f64,
    pub volume: Option<f64>,
    pub price: f64,
}

impl TickFingerprint {
    pub fn new(exchange_ts: f64, volume: Option<f64>, price: f64) -> Self {
        Self {
            exchange_ts,
            volume,
            price,
        }
    }

    fn same_tick(&self, other: &Self) -> bool {
        const EPS: f64 = 1e-9;
        (self.exchange_ts - other.exchange_ts).abs() < EPS
            && (self.price - other.price).abs() < EPS
            && match (self.volume, other.volume) {
                (Some(left), Some(right)) => (left - right).abs() < 1e-9,
                // 一方没有成交量时只比时间与价格：宁可多挡一次重复。
                _ => true,
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    Accept,
    /// 与最后一条已接受的行情完全相同（跨源仍然拦截）。
    Duplicate,
    /// `exchange_ts` 回退：乱序 tick。
    OutOfOrder,
}

/// 去重状态拆成两份（§6.3）：
///
/// - `order`：排序水位，按 `(源, 合约)`；换源时**清空**，否则天勤首帧会被
///   CTP 的水位整批丢掉，表现成"切过去没数据"。
/// - `last_accepted`：最后已接受指纹，按合约；换源时**保留一条**，否则
///   新源首条与旧源末条完全相同会被当成新 bar 放行。
#[derive(Debug, Default)]
pub struct TickGate {
    order: HashMap<(SourceId, String), TickFingerprint>,
    last_accepted: HashMap<String, TickFingerprint>,
}

impl TickGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn accept(
        &mut self,
        source: SourceId,
        contract: &str,
        fingerprint: TickFingerprint,
    ) -> GateVerdict {
        let contract = normalize_gate_contract(contract);
        if let Some(last) = self.last_accepted.get(&contract) {
            if last.same_tick(&fingerprint) {
                return GateVerdict::Duplicate;
            }
        }
        if let Some(mark) = self.order.get(&(source, contract.clone())) {
            if fingerprint.exchange_ts < mark.exchange_ts {
                return GateVerdict::OutOfOrder;
            }
        }
        self.order.insert((source, contract.clone()), fingerprint);
        self.last_accepted.insert(contract, fingerprint);
        GateVerdict::Accept
    }

    /// 换源提交：清排序水位，保留一条最后指纹。
    pub fn on_source_commit(&mut self) {
        self.order.clear();
    }
}

/// 跨源统一的合约键：天勤事件可能带 `SHFE.rb2701` 这样的前缀，
/// 而 CTP 只给 `rb2701`。不归一化的话，"跨源保留最后指纹"就形同虚设。
fn normalize_gate_contract(contract: &str) -> String {
    contract
        .trim()
        .rsplit('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase()
}

// ─────────────────────── 5. 订阅租约 ───────────────────────

/// 探针/预订阅租约。
///
/// 探针结束（成功或失败）只退订 `租约集合 - 目标集合` 的差集，
/// 绝不退订正在供数的合约；失败的候选到期强制清理，避免坏源堆积订阅。
#[derive(Clone, Debug)]
pub struct SubscriptionLease {
    pub source: SourceId,
    pub contracts: BTreeSet<String>,
    pub expires_at: Instant,
}

impl SubscriptionLease {
    pub fn new(
        source: SourceId,
        contracts: impl IntoIterator<Item = String>,
        ttl: Duration,
        now: Instant,
    ) -> Self {
        Self {
            source,
            contracts: contracts.into_iter().collect(),
            expires_at: now + ttl,
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }

    /// 应当退订的合约：租约里有、但目标集合里没有（大小写不敏感）。
    pub fn release_diff(&self, desired: &BTreeSet<String>) -> Vec<String> {
        let desired: BTreeSet<String> = desired
            .iter()
            .map(|contract| contract.trim().to_ascii_uppercase())
            .collect();
        self.contracts
            .iter()
            .filter(|contract| !desired.contains(&contract.to_ascii_uppercase()))
            .cloned()
            .collect()
    }
}

// ─────────────────────── 6. 候选与状态机 ───────────────────────

/// 一个候选源的观测与资格。
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub source: SourceId,
    pub capability: Capability,
    pub connected: bool,
    pub logged_in: bool,
    pub eligible: bool,
    /// 不合格原因；合格时为空串。
    pub reason: String,
    pub probe_coverage: Option<f64>,
    pub probe: Option<serde_json::Value>,
}

impl Candidate {
    /// 由桥接 health 生成候选；`capability=legacy` 只展示、不可被自动选中。
    pub fn from_health(
        source: SourceId,
        health: Option<&CtpMarketHealth>,
        blacklisted: bool,
        disabled: bool,
    ) -> Self {
        let Some(health) = health else {
            return Self {
                source,
                capability: Capability::Legacy,
                connected: false,
                logged_in: false,
                eligible: false,
                reason: if disabled {
                    "disabled_by_config".into()
                } else {
                    "unreachable".into()
                },
                probe_coverage: None,
                probe: None,
            };
        };
        let (eligible, reason) = if disabled {
            (false, "disabled_by_config")
        } else if health.capability == Capability::Legacy {
            (false, "capability_legacy")
        } else if !health.connected {
            (false, "disconnected")
        } else if !health.logged_in {
            (false, "not_logged_in")
        } else if blacklisted {
            (false, "blacklisted")
        } else {
            (true, "")
        };
        Self {
            source,
            capability: health.capability,
            connected: health.connected,
            logged_in: health.logged_in,
            eligible,
            reason: reason.to_string(),
            probe_coverage: None,
            probe: None,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "source": self.source.to_json(),
            "capability": self.capability.as_str(),
            "connected": self.connected,
            "logged_in": self.logged_in,
            "eligible": self.eligible,
            "reason": self.reason,
        });
        if let Some(coverage) = self.probe_coverage {
            value["probe_coverage"] = serde_json::json!(coverage);
        }
        if let Some(probe) = &self.probe {
            value["probe"] = probe.clone();
        }
        value
    }
}

/// 路由状态机（§6.1）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteState {
    /// 没有订阅，不需要行情。
    Idle,
    /// 当前源健康。
    Active,
    /// 当前源不达标（连续失败达阈值）。
    Degraded,
    /// 已选定目标，正在等首条有效 tick。
    Switching,
    /// 全部 CTP 候选不合格，退到天勤。
    FallbackTianqin,
    /// 无路可走，只告警。
    AlertOnly,
}

impl RouteState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Active => "active",
            Self::Degraded => "degraded",
            Self::Switching => "switching",
            Self::FallbackTianqin => "fallback_tianqin",
            Self::AlertOnly => "alert_only",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteHistoryEntry {
    pub at: i64,
    pub from: Option<SourceId>,
    pub to: Option<SourceId>,
    pub reason: String,
    pub emergency: bool,
}

impl RouteHistoryEntry {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "at": self.at,
            "from": self.from.map(SourceId::label),
            "to": self.to.map(SourceId::label),
            "reason": self.reason,
            "emergency": self.emergency,
        })
    }
}

/// 冷却/封禁拒绝原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchBlocked {
    Blacklisted,
    Cooldown,
    EmergencyCooldown,
}

impl SwitchBlocked {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blacklisted => "blacklisted",
            Self::Cooldown => "cooldown",
            Self::EmergencyCooldown => "emergency_cooldown",
        }
    }
}

/// 一次采样后的路由决策。
#[derive(Clone, Debug, PartialEq)]
pub struct RouteDecision {
    pub state: RouteState,
    /// `observe`/`disabled` 下"若 auto 会切到谁"；不改变实际源。
    pub shadow_target: Option<SourceId>,
    /// `auto` 下真正要切过去的目标。
    pub switch_to: Option<SourceId>,
    pub reason: String,
    pub emergency: bool,
    pub blocked: BTreeSet<String>,
}

impl RouteDecision {
    pub fn idle() -> Self {
        Self {
            state: RouteState::Idle,
            shadow_target: None,
            switch_to: None,
            reason: String::new(),
            emergency: false,
            blocked: BTreeSet::new(),
        }
    }
}

/// 路由状态机。
pub struct RouteEvaluator {
    cfg: QuoteRouteConfig,
    mode: QuoteRouteMode,
    state: RouteState,
    epoch: u64,
    active: Option<SourceId>,
    failures: u32,
    down_failures: u32,
    last_switch_at: Option<Instant>,
    last_from: Option<SourceId>,
    blacklist: HashMap<SourceId, Instant>,
    history: VecDeque<RouteHistoryEntry>,
    max_history: usize,
}

/// 启动/热更新时报告"auto 被静默降级"。以前只返回一个字符串、无人打印，
/// 结果配了 auto 却按 observe 跑，用户以为开了自动切换。
fn report_mode_downgrade(reason: Option<&'static str>) {
    if let Some(reason) = reason {
        tracing::error!(reason, "quote_route 配置降级：不会自动切换行情源");
    }
}

impl RouteEvaluator {
    /// 模式由配置决定；`auto` 缺少显式候选顺序时降级为 `observe`（§9.2）。
    pub fn new(cfg: QuoteRouteConfig) -> Self {
        let (mode, downgrade) = cfg.effective_mode();
        report_mode_downgrade(downgrade);
        Self {
            cfg,
            mode,
            state: RouteState::Idle,
            epoch: 0,
            active: None,
            failures: 0,
            down_failures: 0,
            last_switch_at: None,
            last_from: None,
            blacklist: HashMap::new(),
            history: VecDeque::new(),
            max_history: 32,
        }
    }

    /// 配置热更新：阈值/冷却即时生效，模式重新按 §9.2 归一化。
    pub fn set_config(&mut self, cfg: QuoteRouteConfig) {
        let (mode, downgrade) = cfg.effective_mode();
        report_mode_downgrade(downgrade);
        self.mode = mode;
        self.cfg = cfg;
    }

    /// 从磁盘快照恢复 epoch 与 route history（重启后观测连续）。
    pub fn restore(&mut self, epoch: u64, history: Vec<RouteHistoryEntry>) {
        self.epoch = self.epoch.max(epoch);
        self.history = history
            .into_iter()
            .rev()
            .take(self.max_history)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
    }

    #[cfg(test)]
    pub fn mode(&self) -> QuoteRouteMode {
        self.mode
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn active(&self) -> Option<SourceId> {
        self.active
    }

    #[cfg(test)]
    pub fn failures(&self) -> u32 {
        self.failures
    }

    pub fn history(&self) -> &VecDeque<RouteHistoryEntry> {
        &self.history
    }

    /// 首次绑定（启动时恢复上次生效的源）：不写 history、不推进 epoch。
    pub fn bind(&mut self, source: Option<SourceId>) {
        self.active = source;
        self.failures = 0;
        self.down_failures = 0;
        self.state = if source.is_some() {
            RouteState::Active
        } else {
            RouteState::Idle
        };
        if self.epoch == 0 && source.is_some() {
            self.epoch = 1;
        }
    }

    pub fn blacklist(&mut self, source: SourceId, now: Instant) {
        self.blacklist.insert(source, now);
    }

    /// 提前解除封禁：被封端口恢复健康后不必等满 `blacklist_secs`。
    ///
    /// 一次瞬时抖动不该放大成十分钟不可切；重新切回仍受
    /// `emergency_cooldown_secs` 约束，不会来回抖。
    pub fn clear_blacklist(&mut self, source: SourceId) {
        self.blacklist.remove(&source);
    }

    pub fn is_blacklisted(&self, source: SourceId, now: Instant) -> bool {
        self.blacklist.get(&source).is_some_and(|at| {
            now.duration_since(*at) < Duration::from_secs(self.cfg.blacklist_secs)
        })
    }

    /// 冷却语义（§6.4）：常规迁移受冷却约束，断流/持续失效绕过并标记 emergency；
    /// 同源反复切回始终受 `emergency_cooldown_secs` 约束，防抖动。
    pub fn can_switch(
        &self,
        target: SourceId,
        now: Instant,
        emergency: bool,
    ) -> Result<(), SwitchBlocked> {
        if self.is_blacklisted(target, now) {
            return Err(SwitchBlocked::Blacklisted);
        }
        if self.last_from == Some(target) {
            if let Some(at) = self.last_switch_at {
                if now.duration_since(at) < Duration::from_secs(self.cfg.emergency_cooldown_secs) {
                    return Err(SwitchBlocked::EmergencyCooldown);
                }
            }
        }
        if emergency {
            return Ok(());
        }
        if let Some(at) = self.last_switch_at {
            if now.duration_since(at) < Duration::from_secs(self.cfg.cooldown_secs) {
                return Err(SwitchBlocked::Cooldown);
            }
        }
        Ok(())
    }

    /// 切换提交成功。
    pub fn commit(&mut self, target: SourceId, reason: &str, emergency: bool, at: i64) {
        let from = self.active;
        self.history.push_back(RouteHistoryEntry {
            at,
            from,
            to: Some(target),
            reason: reason.to_string(),
            emergency,
        });
        while self.history.len() > self.max_history {
            self.history.pop_front();
        }
        self.active = Some(target);
        self.epoch = self.epoch.saturating_add(1);
        self.last_switch_at = Some(Instant::now());
        self.last_from = from;
        self.failures = 0;
        self.down_failures = 0;
        self.state = RouteState::Active;
    }

    /// 放弃候选：封禁一段时间，状态回到 Degraded。
    pub fn abandon(&mut self, target: SourceId, now: Instant) {
        self.blacklist(target, now);
        self.state = RouteState::Degraded;
    }

    fn eligible_ctp_candidate<'a>(
        &self,
        candidates: &'a [Candidate],
        now: Instant,
        witnesses: Option<&BTreeSet<SourceId>>,
    ) -> Option<&'a Candidate> {
        candidates.iter().find(|candidate| {
            candidate.source != SourceId::Tianqin
                // 当前生效源不能作为切换目标：覆盖不足是"这个源拿不到某些合约"，
                // 切到自己身上既解决不了问题，也会让状态卡在 Switching。
                && Some(candidate.source) != self.active
                && candidate.eligible
                && !self.is_blacklisted(candidate.source, now)
                && witnesses.is_none_or(|sources| sources.contains(&candidate.source))
        })
    }

    /// 天勤回切专用冷却：只受封禁与独立冷却约束。
    ///
    /// 不复用 `emergency_cooldown_secs`——那一项防的是"同一条源来回切"，
    /// 混用会让兜底期间的回切被无关的阈值卡住。
    fn can_failback(&self, target: SourceId, now: Instant) -> Result<(), SwitchBlocked> {
        if self.is_blacklisted(target, now) {
            return Err(SwitchBlocked::Blacklisted);
        }
        if let Some(at) = self.last_switch_at {
            if now.duration_since(at)
                < Duration::from_secs(self.cfg.tianqin_failback_cooldown_secs)
            {
                return Err(SwitchBlocked::Cooldown);
            }
        }
        Ok(())
    }

    fn eligible_tianqin<'a>(&self, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
        if self.active == Some(SourceId::Tianqin) {
            return None;
        }
        candidates
            .iter()
            .find(|candidate| candidate.source == SourceId::Tianqin && candidate.eligible)
    }

    /// 一次采样后的状态推进与"该切到谁"。
    ///
    /// `current_down`：当前源本身断流（连接失败 / 未登录 / 事件流断开），
    /// 这种情形必须绕过冷却（§6.4）。
    pub fn observe(
        &mut self,
        coverage: &Coverage,
        candidates: &[Candidate],
        current_down: bool,
        now: Instant,
    ) -> RouteDecision {
        let mut decision = RouteDecision {
            state: self.state,
            shadow_target: None,
            switch_to: None,
            reason: String::new(),
            emergency: false,
            blocked: BTreeSet::new(),
        };
        if self.active.is_none() {
            // 还没有生效源：交给选源路径，状态机不介入。
            decision.state = RouteState::Idle;
            return decision;
        }

        // 连接/事件流故障必须连续两次 2 秒采样确认；覆盖率下降本身只做
        // 诊断，只有跨源对照写入 confirmed_fault 后才能触发自动切换。
        if current_down {
            self.down_failures = self.down_failures.saturating_add(1);
        } else {
            self.down_failures = 0;
        }
        self.failures = self.down_failures;
        // 阈值来自配置（`fail_threshold`，2s/次采样）。以前写死 2，配置项形同虚设，
        // 界面又单独渲染一个 2，三处口径不一致。
        let degraded =
            self.down_failures >= self.cfg.fail_threshold() || coverage.confirmed_fault.is_some();

        // ── 天勤兜底回切 ────────────────────────────────────────────────
        //
        // 天勤本身健康时 `degraded` 为 false，旧逻辑会直接回 `Active`
        // ——但 `active` 仍是天勤，从此永久赖在兜底源上还对外显示正常
        // （`FallbackTianqin` 只在一处赋值、没有任何分支消费它）。
        if !degraded
            && self.active == Some(SourceId::Tianqin)
            && coverage.tianqin_failback_ready()
        {
            if let Some(candidate) = self.eligible_ctp_candidate(candidates, now, None) {
                decision.shadow_target = Some(candidate.source);
                match self.can_failback(candidate.source, now) {
                    Ok(()) => {
                        decision.emergency = false;
                        decision.reason = "tianqin_failback_to_ctp".into();
                        // `switch_to` 只能在 auto 下填：observe 模式只做影子观测，
                        // 漏到外面会让 route_tick 真的去 probe 并切源（§9.3 升级不变性）。
                        if self.mode == QuoteRouteMode::Auto {
                            self.state = RouteState::Switching;
                            decision.state = self.state;
                            decision.switch_to = Some(candidate.source);
                        }
                    }
                    Err(blocked) => {
                        decision.shadow_target = None;
                        decision.reason = format!("tianqin_failback_to_ctp:{}", blocked.as_str());
                    }
                }
            }
            return decision;
        }

        // 质量迁移只在健康时进行，故障路径仍要求原有的逐合约反证。
        if !degraded
            && coverage.active_simnow
            && !current_down
            && self.cfg.forced_kind().is_none()
            && self.cfg.forced_port().is_none()
        {
            if let Some(target) = coverage.verified_live.filter(|target| {
                Some(*target) != self.active
                    && candidates.iter().any(|c| c.source == *target && c.eligible)
                    && self.can_switch(*target, now, false).is_ok()
            }) {
                decision.reason = "verified_live_preferred".into();
                decision.shadow_target = Some(target);
                if self.mode == QuoteRouteMode::Auto {
                    decision.switch_to = Some(target);
                    self.state = RouteState::Switching;
                } else {
                    self.state = RouteState::Active;
                }
                decision.state = self.state;
                return decision;
            }
        }

        if !degraded {
            // 恢复健康即回到 Active：未提交的 Switching/Degraded 一律作废，
            // 真正的切换提交由 runtime 在拿到首条有效 tick 后调用 `commit`。
            self.state = RouteState::Active;
            decision.state = self.state;
            return decision;
        }

        self.state = RouteState::Degraded;
        decision.state = self.state;
        decision.blocked = coverage.blocked.clone();
        let source_down = self.down_failures >= self.cfg.fail_threshold();
        decision.reason = if source_down {
            "current_source_down".into()
        } else {
            coverage
                .confirmed_fault
                .clone()
                .unwrap_or_else(|| "confirmed_market_stall".into())
        };
        let witnesses = contract_fault(&decision.reason).map(|_| &coverage.contract_witnesses);
        let emergency = true;

        let Some(candidate) = self.eligible_ctp_candidate(candidates, now, witnesses) else {
            if witnesses.is_some() {
                return decision;
            }
            // 全部 CTP 候选不合格：天勤兜底只在天勤可用且允许时。
            let fallback = self.eligible_tianqin(candidates);
            if fallback.is_some() && self.cfg.allow_tianqin {
                self.state = RouteState::FallbackTianqin;
                decision.state = self.state;
                decision.shadow_target = Some(SourceId::Tianqin);
                if self.mode == QuoteRouteMode::Auto
                    && self.can_switch(SourceId::Tianqin, now, true).is_ok()
                {
                    decision.switch_to = Some(SourceId::Tianqin);
                    decision.emergency = true;
                }
            } else {
                self.state = RouteState::AlertOnly;
                decision.state = self.state;
                decision.reason = "no_eligible_candidate".into();
            }
            return decision;
        };

        let target = candidate.source;
        decision.shadow_target = Some(target);
        match self.can_switch(target, now, emergency) {
            Ok(()) => {
                decision.emergency = emergency;
                if self.mode == QuoteRouteMode::Auto {
                    self.state = RouteState::Switching;
                    decision.state = self.state;
                    decision.switch_to = Some(target);
                }
            }
            Err(blocked) => {
                decision.shadow_target = None;
                decision.reason = format!("{}:{}", decision.reason, blocked.as_str());
            }
        }
        decision
    }

    /// `Section 8.3` 的 route 观测对象；保留旧的 `source`/`port` 字段兼容前端。
    pub fn view(
        &self,
        coverage: &Coverage,
        candidates: &[Candidate],
        decision: &RouteDecision,
        stream_id: &str,
    ) -> serde_json::Value {
        let (source_kind, port) = match self.active {
            Some(SourceId::Ctp(port)) => ("ctp", Some(port)),
            Some(SourceId::Tianqin) => ("tianqin", None),
            None => ("", None),
        };
        let next_candidate = candidates
            .iter()
            .find(|candidate| candidate.eligible && Some(candidate.source) != self.active)
            .map(|candidate| candidate.source.to_json());
        let configured_primary = self
            .cfg
            .preferred_ports
            .iter()
            .copied()
            .find(|port| !self.cfg.market_port_disabled(*port))
            .map(SourceId::Ctp);
        let primary_source = if self.mode == QuoteRouteMode::Auto
            && self.cfg.forced_kind().is_none()
            && self.cfg.forced_port().is_none()
        {
            coverage.verified_live.or(configured_primary)
        } else {
            configured_primary
        };
        let using_backup =
            self.active.is_some() && primary_source.is_some() && self.active != primary_source;
        serde_json::json!({
            // 兼容字段：前端按字符串 source + 数字 port 判断"由谁供数"。
            "source": source_kind,
            "port": port,
            "stream_id": stream_id,
            "source_id": self.active.map(SourceId::to_json),
            "epoch": self.epoch,
            "mode": self.mode.as_str(),
            "forced_source": self.cfg.forced_source,
            "forced_ctp_port": self.cfg.forced_ctp_port,
            "preferred_ports": self.cfg.preferred_ports,
            "disabled_ctp_market_ports": self.cfg.disabled_ctp_market_ports,
            "next_candidate": next_candidate,
            "primary_source": primary_source.map(SourceId::to_json),
            "verified_live": coverage.verified_live.map(SourceId::to_json),
            "using_backup": using_backup,
            "state": decision.state.as_str(),
            "reason": decision.reason,
            "emergency": decision.emergency,
            "shadow_target": decision.shadow_target.map(SourceId::to_json),
            "switch_target": decision.switch_to.map(SourceId::to_json),
            "failures": self.failures,
            "fail_threshold": self.cfg.fail_threshold(),

            "coverage": coverage.to_json(),
            "blocked_contracts": coverage.blocked.iter().cloned().collect::<Vec<_>>(),
            "candidates": candidates.iter().map(Candidate::to_json).collect::<Vec<_>>(),
            "history": self.history.iter().map(RouteHistoryEntry::to_json).collect::<Vec<_>>(),
            "since": chrono::Utc::now().timestamp(),
        })
    }
}

impl Default for RouteState {
    fn default() -> Self {
        RouteState::Idle
    }
}

/// 合约代码 → 交易所。与 `python-bridge/ctp_trader.py` 的前缀表一致。
pub fn exchange_of_contract(contract: &str) -> &'static str {
    let prefix = n_core::session::SessionCalendar::contract_prefix(contract);
    match prefix.as_str() {
        "CU" | "AL" | "ZN" | "PB" | "NI" | "SN" | "AU" | "AG" | "RB" | "WR" | "HC" | "SS"
        | "BU" | "RU" | "SP" | "FU" | "BR" | "AD" => "SHFE",
        "SC" | "NR" | "LU" | "BC" | "EC" => "INE",
        "C" | "CS" | "A" | "B" | "M" | "Y" | "P" | "FB" | "BB" | "JD" | "RR" | "L" | "V" | "PP"
        | "J" | "JM" | "I" | "EG" | "EB" | "PG" | "LH" => "DCE",
        "SR" | "CF" | "CY" | "PM" | "WH" | "RI" | "LR" | "JR" | "OI" | "RS" | "RM" | "TA"
        | "MA" | "FG" | "SF" | "SM" | "UR" | "SA" | "CZ" | "PF" | "PK" | "SH" | "PX" | "AP"
        | "CJ" => "CZCE",
        "IF" | "IH" | "IC" | "IM" | "TF" | "T" | "TS" | "TL" => "CFFEX",
        "SI" | "LC" => "GFEX",
        _ => "SHFE",
    }
}

// ─────────────────── 7. 运行时：配置快照 + 单向推送 ───────────────────

/// 每次排队生成独立编号，防止同一目标的旧响应提交到新请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchAttempt {
    pub target: SourceId,
    pub deadline: Instant,
    started: Instant,
    generation: u64,
}

/// 供数、健康采样与监控共用同一份路由状态。
pub struct RouteRuntime {
    pub(crate) wake: tokio::sync::Notify,
    inner: std::sync::Mutex<RuntimeInner>,
    snapshot_path: Option<std::path::PathBuf>,
    stats_writer: std::sync::Mutex<()>,
}

impl Default for RouteRuntime {
    fn default() -> Self {
        Self::new(None)
    }
}

struct RuntimeInner {
    stats: stats::Book,
    cfg: QuoteRouteConfig,
    evaluator: RouteEvaluator,
    coverage: Coverage,
    candidates: Vec<Candidate>,
    decision: RouteDecision,
    /// runtime 报告的生效源。
    active: Option<SourceId>,
    stream_id: String,
    /// 当前源断流（连接/登录/事件流中断）。
    down: bool,
    /// watch 已经预检通过、等 runtime 提交的目标。
    pending: Option<SwitchAttempt>,
    generation: u64,
    pending_reason: String,
    pending_emergency: bool,
    /// 预检留下的订阅租约：提交后只退订差集。
    leases: Vec<SubscriptionLease>,
    blocks: BTreeSet<String>,
    /// 逐合约解除阻断的连续有效 tick 计数（§7.2）。
    warm: HashMap<String, u32>,
    /// 曾被阻断过的合约：只有它们需要走 warmup 解冻流程。
    was_blocked: BTreeSet<String>,
    probe: Option<serde_json::Value>,
    committed_at: Option<Instant>,
    /// 当前执行源最后一次真正放行有效 tick 的单调时刻。
    last_progress_at: Option<Instant>,
    preopen: Option<serde_json::Value>,
    /// 最近一次开盘就绪结论，供界面/接口读取。
    open_check: Option<serde_json::Value>,
}

impl RuntimeInner {
    fn queue(&mut self, target: SourceId, reason: &str, emergency: bool, started: Instant) {
        self.generation += 1;
        self.pending = Some(SwitchAttempt {
            target,
            generation: self.generation,
            started,
            deadline: Instant::now() + self.cfg.commit_timeout(),
        });
        self.pending_reason = reason.into();
        self.pending_emergency = emergency;
    }

    fn clear_pending(&mut self) {
        self.pending = None;
        self.pending_reason.clear();
        self.pending_emergency = false;
    }

    fn fail(&mut self, attempt: SwitchAttempt, now: Instant, reason: &str) {
        if self.pending != Some(attempt) {
            return;
        }
        let target = attempt.target;
        self.stats.switched(attempt, now, Some(reason));
        tracing::warn!(%target, reason, active = ?self.active, "行情源切换失败，保留原源");
        self.clear_pending();
        for lease in &mut self.leases {
            if lease.source == target {
                lease.expires_at = now;
            }
        }
        self.evaluator.abandon(target, now);
        self.decision = RouteDecision {
            state: RouteState::Degraded,
            reason: reason.into(),
            ..RouteDecision::idle()
        };
    }

    fn expire(&mut self, now: Instant) {
        if let Some(attempt) = self.pending.filter(|p| now >= p.deadline) {
            self.fail(attempt, now, "commit_timeout");
        }
    }

    fn fresh(cfg: QuoteRouteConfig, active: Option<SourceId>) -> Self {
        let mut evaluator = RouteEvaluator::new(cfg.clone());
        evaluator.bind(active);
        Self {
            cfg,
            evaluator,
            coverage: Coverage::unknown(),
            candidates: Vec::new(),
            decision: RouteDecision::idle(),
            active,
            stream_id: String::new(),
            down: false,
            stats: Default::default(),
            pending: None,
            generation: 0,
            pending_reason: String::new(),
            pending_emergency: false,
            leases: Vec::new(),
            blocks: BTreeSet::new(),
            warm: HashMap::new(),
            was_blocked: BTreeSet::new(),
            probe: None,
            committed_at: None,
            last_progress_at: active.map(|_| Instant::now()),
            preopen: None,
            open_check: None,
        }
    }
}

impl RouteRuntime {
    pub fn new(data_dir: Option<&std::path::Path>) -> Self {
        let snapshot_path = data_dir.map(|dir| dir.join("quote_route.json"));
        let mut inner = RuntimeInner::fresh(QuoteRouteConfig::default(), None);
        if let Some(path) = snapshot_path.as_deref() {
            inner.stats = stats::Book::load(&path.with_file_name("quote_route_stats.json"));
            if let Some((active, epoch, history)) = load_route_snapshot(path) {
                inner.active = active;
                inner.evaluator.bind(active);
                inner.evaluator.restore(epoch, history);
            }
        }
        Self {
            stats_writer: Default::default(),
            wake: Default::default(),
            inner: std::sync::Mutex::new(inner),
            snapshot_path,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RuntimeInner> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.expire(Instant::now());
        inner
    }

    // ── runtime 侧 ──

    /// 强制源（`forced_source`）；`None` 表示沿用实例配置。
    pub fn forced_quote_source(&self) -> Option<n_core::trader::QuoteSource> {
        let inner = self.lock();
        match inner.cfg.forced_kind() {
            Some("ctp") => Some(n_core::trader::QuoteSource::Ctp),
            Some("tianqin") => Some(n_core::trader::QuoteSource::Tianqin),
            _ => None,
        }
    }

    /// 自动模式下，回切由 evaluator 决定。磁盘恢复的源必须先重新连通。
    pub fn auto_source(&self) -> Option<SourceId> {
        let inner = self.lock();
        if inner.evaluator.mode() != QuoteRouteMode::Auto
            || inner.stream_id.is_empty()
            || inner.cfg.forced_kind().is_some()
            || inner.cfg.forced_port().is_some()
        {
            return None;
        }
        inner.active.filter(|source| match source {
            SourceId::Tianqin => inner.cfg.allow_tianqin,
            SourceId::Ctp(port) => !inner.cfg.market_port_disabled(*port),
        })
    }

    /// 手动钉源失败后保留原供数源。封禁结束再走正常提交检查。
    pub fn forced_target(&self, cfg: &QuoteRouteConfig) -> Option<SourceId> {
        let inner = self.lock();
        let target = if cfg.forced_kind() == Some("tianqin") {
            SourceId::Tianqin
        } else {
            SourceId::Ctp(cfg.forced_port()?)
        };
        if inner.evaluator.is_blacklisted(target, Instant::now()) {
            return inner.active.filter(|s| match s {
                SourceId::Ctp(port) => !cfg.market_port_disabled(*port),
                SourceId::Tianqin => cfg.allow_tianqin,
            });
        }
        Some(target)
    }

    pub fn queue_forced(&self, target: SourceId) {
        let mut inner = self.lock();
        if inner.pending.is_none()
            && inner.active.is_some_and(|active| active != target)
            && !inner.evaluator.is_blacklisted(target, Instant::now())
        {
            inner.queue(target, "forced_source", false, Instant::now());
        }
    }

    /// 当前生效的 CTP 端口；用于"空 preferred_ports 时沿用当前源"。
    pub fn current_port(&self) -> Option<u16> {
        self.lock().active.and_then(SourceId::ctp_port)
    }

    /// 待提交的切换目标（含强制源以外的 auto 指令）。
    pub fn pending_target(&self) -> Option<SourceId> {
        self.attempt().map(|p| p.target)
    }

    pub fn attempt(&self) -> Option<SwitchAttempt> {
        self.lock().pending
    }

    pub fn pending_contract(&self, target: SourceId) -> Option<String> {
        let inner = self.lock();
        (inner.pending.map(|p| p.target) == Some(target))
            .then(|| contract_fault(&inner.pending_reason))
            .flatten()
            .map(|(_, contract)| contract.to_owned())
    }

    /// 运维手动切换：把目标排进待提交队列。
    ///
    /// 手动动作绕过冷却与封禁（人的决定优先），但仍然要过 runtime 的
    /// `commit_timeout_ms` 提交检查——连不上或没有新行情照样会放弃。
    /// 返回 `false` 表示目标已经是当前生效源。
    pub fn request_manual_switch(&self, target: SourceId, reason: &str) -> bool {
        let mut inner = self.lock();
        if inner.active == Some(target) {
            inner.clear_pending();
            self.wake.notify_one();
            return false;
        }
        inner.queue(target, reason, false, Instant::now());
        self.wake.notify_one();
        true
    }

    // None 表示响应已过期或被替换，调用方必须丢弃，不能更新游标水位或分发。
    pub fn commit_stream(
        &self,
        source: SourceId,
        stream_id: &str,
        attempt: Option<SwitchAttempt>,
    ) -> Option<bool> {
        let mut inner = self.lock();
        if inner.pending != attempt || attempt.is_some_and(|p| p.target != source) {
            return None;
        }
        if inner.stream_id != stream_id {
            stream_id.clone_into(&mut inner.stream_id);
        }
        inner.down = false;
        if inner.active == Some(source) {
            inner.clear_pending();
            return Some(false);
        }
        let reason = if let Some(p) = attempt {
            inner.stats.switched(p, Instant::now(), None);
            std::mem::take(&mut inner.pending_reason)
        } else {
            "source_reconnect".to_string()
        };
        let emergency = inner.pending_emergency;
        inner.clear_pending();
        inner.decision = RouteDecision {
            state: RouteState::Active,
            reason: reason.clone(),
            ..RouteDecision::idle()
        };
        inner.active = Some(source);
        inner
            .evaluator
            .commit(source, &reason, emergency, chrono::Utc::now().timestamp());
        inner.committed_at = Some(Instant::now());
        inner.last_progress_at = inner.committed_at;
        inner.coverage = Coverage::unknown();
        save_snapshot(
            self.snapshot_path.as_deref(),
            inner.evaluator.active(),
            inner.evaluator.epoch(),
            inner.evaluator.history(),
        );
        Some(true)
    }

    pub fn note_gap(&self) {
        let mut inner = self.lock();
        if let Some(source) = inner.active {
            inner.stats.interrupt(source);
        }
    }

    /// 事件流/连接状态变化。
    pub fn note_current_down(&self, down: bool) {
        let mut inner = self.lock();
        if let Some(source) = inner.active.filter(|_| down) {
            inner.stats.interrupt(source);
        }
        inner.down = down;
    }

    /// 行情热路径在至少一条有效、去重后的 tick 放行后调用。
    pub fn note_progress(&self, source: SourceId) {
        let mut inner = self.lock();
        if inner.active == Some(source) {
            inner.stats.recovered(source);
            inner.last_progress_at = Some(Instant::now());
            inner.down = false;
        }
    }

    pub fn active_progress_age(&self, now: Instant) -> Option<Duration> {
        self.lock()
            .last_progress_at
            .map(|at| now.saturating_duration_since(at))
    }

    pub fn active(&self) -> Option<SourceId> {
        self.lock().active
    }

    /// 候选是否处在封禁期（`blacklist_secs`）。
    pub fn is_blacklisted(&self, source: SourceId) -> bool {
        let inner = self.lock();
        inner.evaluator.is_blacklisted(source, Instant::now())
    }

    /// 提前解除封禁（哨兵已恢复有效行情）。
    pub fn clear_blacklist(&self, source: SourceId) {
        let mut inner = self.lock();
        inner.evaluator.clear_blacklist(source);
    }

    /// 切换目标在 `commit_timeout_ms` 内没有新行情：放弃候选、清掉待提交状态，
    /// 并让它的预检租约立即到期（下一次外层循环按差集退订）。
    pub fn abandon_target(&self, attempt: SwitchAttempt) {
        self.lock().fail(attempt, Instant::now(), "commit_failed");
    }

    /// 当前应阻断新增开仓的合约集合（由 watch 计算）。
    pub fn blocks(&self) -> BTreeSet<String> {
        self.lock().blocks.clone()
    }

    // ── watch 侧 ──

    /// 一次采样：推进状态机、重算阻断集合与观测对象。
    pub fn apply_sample(
        &self,
        sampled_active: Option<SourceId>,
        cfg: QuoteRouteConfig,
        coverage: Coverage,
        candidates: Vec<Candidate>,
        now: Instant,
    ) -> RouteDecision {
        let mut inner = self.lock();
        if inner.active != sampled_active {
            return RouteDecision::idle();
        }
        inner.cfg = cfg.clone();
        inner.evaluator.set_config(cfg.clone());
        let active = inner.active;
        if inner.evaluator.active() != active {
            inner.evaluator.bind(active);
        }
        inner.coverage = coverage.clone();
        inner.candidates = candidates.clone();
        let down = inner.down;
        let mut decision = inner.evaluator.observe(&coverage, &candidates, down, now);
        if cfg.forced_kind().is_some() || cfg.forced_port().is_some() {
            decision.switch_to = None;
        }
        if decision.reason.starts_with("tianqin_failback_to_ctp") {
            match decision.switch_to {
                Some(target) => tracing::info!(
                    target_source = %target.label(),
                    "天勤兜底结束：首选 CTP 哨兵已连续有效，回切常规源"
                ),
                None => tracing::debug!(
                    reason = %decision.reason,
                    "天勤回切已判定，但被封禁或冷却挡住"
                ),
            }
        }
        inner.decision = decision.clone();
        let blocks = compute_blocks(&mut *inner, &cfg, &decision);
        inner.blocks = blocks;
        decision
    }

    /// 预检结束：通过则排队切换指令，失败则封禁该候选。
    pub fn note_probe_result(
        &self,
        target: SourceId,
        passed: bool,
        reason: &str,
        emergency: bool,
        probe: serde_json::Value,
        lease: Option<SubscriptionLease>,
        weak: BTreeSet<String>,
        now: Instant,
    ) {
        let mut inner = self.lock();
        inner.probe = Some(probe);
        if passed {
            if inner.pending.is_some()
                || inner.active == Some(target)
                || inner.decision.switch_to != Some(target)
            {
                if let Some(mut lease) = lease {
                    lease.expires_at = Instant::now();
                    inner.leases.push(lease);
                }
                return;
            }
            inner.queue(target, reason, emergency, now);
            self.wake.notify_one();
            if let Some(lease) = lease {
                inner.leases.push(lease);
            }
            if !weak.is_empty() {
                for contract in weak {
                    inner.blocks.insert(contract);
                }
            }
        } else {
            inner.evaluator.abandon(target, now);
        }
    }

    /// 提交后清理预检租约：只退订差集，绝不退订正在供数的合约。
    pub fn take_expired_leases(
        &self,
        desired: &BTreeSet<String>,
        now: Instant,
    ) -> Vec<(SourceId, Vec<String>)> {
        let mut inner = self.lock();
        let active = inner.active;
        let mut releases = Vec::new();
        inner.leases.retain(|lease| {
            let committed = active == Some(lease.source);
            if committed || lease.expired(now) {
                let diff = lease.release_diff(desired);
                if !diff.is_empty() {
                    releases.push((lease.source, diff));
                }
                false
            } else {
                true
            }
        });
        releases
    }

    /// 当前观测对象（route）。
    pub fn view(&self) -> serde_json::Value {
        let inner = self.lock();
        let mut view = inner.evaluator.view(
            &inner.coverage,
            &inner.candidates,
            &inner.decision,
            &inner.stream_id,
        );
        view["blocked_contracts"] =
            serde_json::json!(inner.blocks.iter().cloned().collect::<Vec<_>>());
        view["pending_target"] = serde_json::json!(inner.pending.map(|p| p.target.label()));
        view["down"] = serde_json::json!(inner.down);
        view["statistics"] = inner.stats.windows(Local::now().date_naive());
        if let Some(probe) = &inner.probe {
            view["probe"] = probe.clone();
        }
        view["committed_at"] =
            serde_json::json!(inner.committed_at.map(|at| at.elapsed().as_secs()));
        if let Some(check) = &inner.preopen {
            view["preopen"] = check.clone();
        }
        if let Some(check) = &inner.open_check {
            view["open_check"] = check.clone();
        }
        view
    }
}

fn compute_blocks(
    inner: &mut RuntimeInner,
    cfg: &QuoteRouteConfig,
    decision: &RouteDecision,
) -> BTreeSet<String> {
    if cfg.effective_mode().0 != QuoteRouteMode::Auto {
        // observe / disabled 只观测，绝不改变入场行为（§9.3 升级不变性）。
        inner.warm.clear();
        inner.was_blocked.clear();
        return BTreeSet::new();
    }
    let mut blocks = BTreeSet::new();
    if decision.state == RouteState::Active {
        // 恢复栅栏：逐合约连续 warmup_ticks 条有效 tick + 该所 L2 达标才解冻（§7.2）。
        // 从未被阻断过的合约不进入这个流程，避免启动后无谓地冻结几秒。
        let warmup = cfg.warmup_ticks.max(1);
        for (contract, verdict) in inner.coverage.per_contract.iter() {
            if !inner.was_blocked.contains(contract) {
                continue;
            }
            let counter = inner.warm.entry(contract.clone()).or_insert(0);
            if *verdict == TickVerdict::Valid {
                *counter = counter.saturating_add(1);
            } else {
                *counter = 0;
            }
            if *counter < warmup {
                blocks.insert(contract.clone());
            } else {
                inner.was_blocked.remove(contract);
                inner.warm.remove(contract);
            }
        }
        inner
            .warm
            .retain(|contract, _| inner.coverage.per_contract.contains_key(contract));
    } else {
        blocks = inner.coverage.blocked.clone();
        for contract in blocks.iter() {
            inner.was_blocked.insert(contract.clone());
        }
        inner.warm.clear();
    }
    // 静默护栏：叠加在结果上，但**不写 `was_blocked`**。
    // 写进去的话，切源回到 Active 后每个合约都要再过 `warmup_ticks` 条有效
    // tick 才解冻，等于在开盘静默之后又人为冻一次。静默恢复即自动解除。
    for contract in inner.coverage.silent_guard.iter() {
        blocks.insert(contract.clone());
    }
    blocks
}

fn save_snapshot(
    path: Option<&std::path::Path>,
    active: Option<SourceId>,
    epoch: u64,
    history: &VecDeque<RouteHistoryEntry>,
) {
    let Some(path) = path else { return };
    let value = serde_json::json!({
        "active": active.map(SourceId::label),
        "epoch": epoch,
        "history": history.iter().map(RouteHistoryEntry::to_json).collect::<Vec<_>>(),
    });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _ = std::fs::write(path, text);
    }
}

fn load_route_snapshot(
    path: &std::path::Path,
) -> Option<(Option<SourceId>, u64, Vec<RouteHistoryEntry>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let active = value["active"].as_str().and_then(parse_source_label);
    let epoch = value["epoch"].as_u64().unwrap_or(0);
    let history = value["history"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(RouteHistoryEntry {
                        at: row["at"].as_i64().unwrap_or(0),
                        from: row["from"].as_str().and_then(parse_source_label),
                        to: row["to"].as_str().and_then(parse_source_label),
                        reason: row["reason"].as_str().unwrap_or_default().to_string(),
                        emergency: row["emergency"].as_bool().unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some((active, epoch, history))
}

fn parse_source_label(label: &str) -> Option<SourceId> {
    let label = label.trim();
    if label.eq_ignore_ascii_case("tianqin") {
        return Some(SourceId::Tianqin);
    }
    label
        .strip_prefix("ctp:")
        .and_then(|port| port.parse::<u16>().ok())
        .map(SourceId::Ctp)
}

// ─────────────────── 8. watch：采样、判定、预检、推送 ───────────────────

/// 与 `market_watch` 相同的采样节奏：交易时段 2s，休市 15s。
fn route_sample_interval() -> Duration {
    if n_core::scheduler::is_trading_time(&Local::now()) {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(15)
    }
}

/// 周期性判定路由健康并单向推送结论。
pub fn spawn_route_watch(ctx: std::sync::Arc<crate::state::ServerContext>) {
    let writer = ctx.clone();
    tokio::spawn(async move {
        while !writer.is_shutting_down.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let ctx = writer.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || ctx.quote_route.flush_stats()).await {
                tracing::error!(%error, "行情长期统计写入任务异常");
            }
        }
    });
    tokio::spawn(async move {
        let mut clients: HashMap<u16, n_core::trader::CtpTraderClient> = HashMap::new();
        let mut watch = RouteWatchState::default();
        loop {
            tokio::time::sleep(route_sample_interval()).await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if let Err(error) = route_tick(&ctx, &mut clients, &mut watch).await {
                tracing::warn!("行情路由采样失败: {error:#}");
            }
        }
    });
}

#[derive(Default)]
struct RouteWatchState {
    opening: opening::OpeningWatch,
    stats: stats::Observer,
    live_quality: opening::LiveQuality,
    telemetry: HashMap<SourceId, SourceTelemetry>,
    open_quotes: OpenQuotes,
    active: Option<SourceId>,
    last_active_progress: Option<Instant>,
    last_contract_fault_log: Option<(Option<SourceId>, Instant)>,
    backup_sentinel_streak: u32,
    backup_key_streak: HashMap<String, u32>,
    /// 哨兵 / key 合约「连续无 Valid tick」的采样计数（自证静默用）。
    silent_streak: HashMap<String, u32>,
    /// 本轮判定出的 key 合约静默集合（供 S3 护栏消费）。
    silent_keys: BTreeSet<String>,
    /// 本轮是否判定为整源静默。
    source_silent: bool,
    /// 天勤兜底期间，首选 CTP 在交易哨兵上的连续 Valid 采样数。
    tianqin_failback_streak: u32,
    /// 本交易节已触发过的自证切源次数。
    silent_switch_count: u32,
    /// 上一次已计过数的自证故障原因。
    ///
    /// `confirmed_fault` 每 2 秒调用一次，同一次静默会连续返回同一个 fault。
    /// 没有这个去重，次数会在预检结束前就被烧光（2 次额度 4 秒用完）。
    last_silent_fault: Option<String>,
    /// 计数所属的交易节标识（`YYYYMMDD-day/afternoon/night`），跨节归零。
    silent_switch_session: String,
    /// 被封禁端口"哨兵连续有效"的采样计数：用于提前解封。
    blacklist_streak: HashMap<SourceId, u32>,
}

/// First valid open quotes are facts about a source's stream, independent of
/// its active/standby role and of whether the next sample advances.
#[derive(Default)]
struct OpenQuotes {
    open_ts: Option<f64>,
    seen: BTreeMap<SourceId, (String, BTreeSet<String>)>,
}

impl OpenQuotes {
    fn observe(&mut self, open_ts: f64, health_by_port: &BTreeMap<u16, CtpMarketHealth>) {
        if self.open_ts != Some(open_ts) {
            self.open_ts = Some(open_ts);
            self.seen.clear();
        }
        for (&port, health) in health_by_port {
            let (stream, contracts) = self.seen.entry(SourceId::Ctp(port)).or_default();
            if *stream != health.stream_id {
                stream.clone_from(&health.stream_id);
                contracts.clear();
            }
            for row in &health.instruments {
                if has_open_quote(row, open_ts) {
                    contracts.insert(row.id.to_ascii_uppercase());
                }
            }
        }
    }

    fn contains(&self, source: SourceId, contract: &str) -> bool {
        self.seen
            .get(&source)
            .is_some_and(|(_, contracts)| contracts.contains(contract))
    }
}

fn has_open_quote(row: &InstrumentHealth, open_ts: f64) -> bool {
    row.count > 0 && row.last_exchange_ts >= open_ts && row.last_recv_at >= open_ts
}

pub(crate) fn fresh_contract_quote(row: &InstrumentHealth, now: f64) -> bool {
    let max_age = n_core::trader::model::EXECUTION_QUOTE_MAX_AGE_SECONDS as f64;
    row.count > 0
        && (0.0..=max_age).contains(&(now - row.last_exchange_ts))
        && (0.0..=max_age).contains(&(now - row.last_recv_at))
}

impl RouteWatchState {
    fn reset_for_active(&mut self, active: Option<SourceId>, now: Instant) {
        if self.active == active {
            return;
        }
        self.active = active;
        self.last_active_progress = active.map(|_| now);
        self.backup_sentinel_streak = 0;
        self.backup_key_streak.clear();
        self.silent_streak.clear();
        self.silent_keys.clear();
        self.tianqin_failback_streak = 0;
        // active 变了说明上一轮切源已落地，同一次静默的计数中断就此结束。
        self.last_silent_fault = None;
        self.source_silent = false;
    }

    /// 交易节标识：用于「每节最多切 N 次」的计数归零。
    fn session_key(local: &DateTime<Local>) -> String {
        use chrono::Timelike;
        let slot = match local.hour() {
            9 | 10 | 11 => "day",
            13 | 14 => "afternoon",
            21 | 22 | 23 | 0 | 1 | 2 => "night",
            _ => "closed",
        };
        format!("{}-{}", local.format("%Y%m%d"), slot)
    }

    fn tianqin_failback(&mut self, ready: bool) {
        if ready {
            self.tianqin_failback_streak = self.tianqin_failback_streak.saturating_add(1);
        } else {
            self.tianqin_failback_streak = 0;
        }
    }

    fn backup_quote_is_newer(&self, active: SourceId, backup: SourceId, contract: &str) -> bool {
        let latest = |source| self.telemetry.get(&source)?.baseline.get(contract);
        latest(backup).is_some_and(|backup| {
            latest(active).is_none_or(|active| backup.last_exchange_ts > active.last_exchange_ts)
        })
    }

    fn confirmed_fault(
        &mut self,
        cfg: &QuoteRouteConfig,
        active: Option<SourceId>,
        active_verdicts: &BTreeMap<String, TickVerdict>,
        candidate_verdicts: &BTreeMap<SourceId, BTreeMap<String, TickVerdict>>,
        expected: &[ContractExpectation],
        local: &DateTime<Local>,
        active_progress_age: Option<Duration>,
        now: Instant,
    ) -> Option<String> {
        self.reset_for_active(active, now);
        let Some(active) = active else {
            return None;
        };
        let trading: Vec<&ContractExpectation> = expected
            .iter()
            .filter(|row| n_core::scheduler::is_symbol_trading_time(&row.contract, local))
            .collect();
        if trading.is_empty() {
            self.last_active_progress = Some(now);
            self.backup_sentinel_streak = 0;
            self.backup_key_streak.clear();
            self.silent_streak.clear();
            self.silent_keys.clear();
            self.tianqin_failback_streak = 0;
            self.source_silent = false;
            return None;
        }

        // 自证静默：只看自己，不要求备源反证。无论下面走哪个出口，
        // `silent_keys` 都要先更新——S3 的开仓护栏靠它。
        let source_silent = self.observe_silence(cfg, active, active_verdicts, &trading);

        let active_progress = if active == SourceId::Tianqin {
            active_progress_age.is_some_and(|age| age < Duration::from_secs(5))
        } else {
            trading
                .iter()
                .any(|row| active_verdicts.get(&row.contract) == Some(&TickVerdict::Valid))
        };
        if active_progress {
            self.last_active_progress = Some(now);
        }

        let sentinels: Vec<&str> = trading
            .iter()
            .filter(|row| row.sentinel)
            .map(|row| row.contract.as_str())
            .collect();
        let backup_sentinels_advanced = !sentinels.is_empty()
            && candidate_verdicts.iter().any(|(source, verdicts)| {
                *source != active
                    && sentinels
                        .iter()
                        .all(|contract| verdicts.get(*contract) == Some(&TickVerdict::Valid))
            });
        self.backup_sentinel_streak = if backup_sentinels_advanced {
            self.backup_sentinel_streak.saturating_add(1)
        } else {
            0
        };

        let mut confirmed_key = None;
        let live_keys: BTreeSet<String> = trading
            .iter()
            .filter(|row| row.key)
            .map(|row| row.contract.clone())
            .collect();
        self.backup_key_streak
            .retain(|contract, _| live_keys.contains(contract));
        for contract in live_keys {
            if active == SourceId::Tianqin {
                break;
            }
            let active_missing = active_verdicts.get(&contract) != Some(&TickVerdict::Valid);
            // A backup advancing from an older snapshot cannot improve the current book.
            let backup_advanced = candidate_verdicts.iter().any(|(&source, verdicts)| {
                source != active
                    && verdicts.get(&contract) == Some(&TickVerdict::Valid)
                    && self.backup_quote_is_newer(active, source, &contract)
            });
            let streak = self.backup_key_streak.entry(contract.clone()).or_default();
            *streak = if active_missing && backup_advanced {
                streak.saturating_add(1)
            } else {
                0
            };
            if *streak >= 2 {
                confirmed_key = Some(contract);
                break;
            }
        }
        if let Some(contract) = confirmed_key {
            return Some(format!("key_contract_stalled:{contract}"));
        }

        let stalled_for = self
            .last_active_progress
            .map(|at| now.saturating_duration_since(at))
            .unwrap_or_default();
        if stalled_for >= Duration::from_secs(15) && self.backup_sentinel_streak >= 2 {
            return Some("global_sequence_stalled_confirmed".into());
        }

        // ── 天勤兜底回切计数 ─────────────────────────────────────────────
        //
        // 优先只看**在交易哨兵**：哨兵是各所主力，tick 密度高；若要求冷门 key
        // 也连续每 2s 出一次成交，计数器会被反复清零，主源明明恢复了也切不回来。
        // 冷门 key 的安全性由正式切换时的 probe 负责（Weak 通道收进 blocks）。
        //
        // 但哨兵本身也会收盘：23:00 之后 rb/bu 已停，只剩有色（ao/pb）在交易，
        // 此时 `trading` 里可能一个哨兵都没有。坚持"全部哨兵 Valid"会让集合恒空、
        // 计数永远不涨——23:00 切走之后整晚回不来。故哨兵为空时退化为
        // "该源在 trading 里至少有一个合约 Valid"。
        let tianqin_sentinels: Vec<&str> = trading
            .iter()
            .filter(|row| row.sentinel)
            .map(|row| row.contract.as_str())
            .collect();
        let tianqin_ready = active == SourceId::Tianqin
            && candidate_verdicts.iter().any(|(source, verdicts)| {
                if *source == active {
                    return false;
                }
                if tianqin_sentinels.is_empty() {
                    trading
                        .iter()
                        .any(|row| verdicts.get(&row.contract) == Some(&TickVerdict::Valid))
                } else {
                    tianqin_sentinels
                        .iter()
                        .all(|contract| verdicts.get(*contract) == Some(&TickVerdict::Valid))
                }
            });
        self.tianqin_failback(tianqin_ready);

        // ── 自证静默 ─────────────────────────────────────────────────────
        //
        // 旧逻辑三个出口全都要求"备源在同合约上已有 Valid tick"，备源被封
        // 或同源哑火时判据全哑，主源停推也报平安（2026-12-09 09:00 事故）。
        // 这里补一条只看自己的判据。
        // 收盘边界分钟不算静默：这一分钟里日历仍判"交易中"，但本该收盘的
        // 合约已经停推，跨交易所收盘时会把"正常收盘"误判成整源停推。
        if source_silent
            && !in_close_boundary_minute(local)
            && stalled_for >= Duration::from_secs(SILENT_GRACE_SECS)
        {
            let key = Self::session_key(local);
            if self.silent_switch_session != key {
                self.silent_switch_session = key;
                self.silent_switch_count = 0;
                self.last_silent_fault = None;
            }
            if self.silent_switch_count < cfg.silent_switch_max_per_session {
                let reason = if open_fault_window(local).is_some() {
                    "active_source_silent_open"
                } else {
                    "active_source_silent"
                };
                // 同一次静默会连续返回同一个 fault（2s/轮），只在"新事件"时计一次，
                // 否则 2 次额度会在 5 秒预检结束前就烧光。
                if self.last_silent_fault.as_deref() != Some(reason) {
                    self.silent_switch_count = self.silent_switch_count.saturating_add(1);
                    self.last_silent_fault = Some(reason.to_string());
                }
                return Some(reason.into());
            }
        }
        None
    }

    /// 自证静默：只看自己，不要求备源反证。
    ///
    /// 返回 `true` 表示整源静默（在交易哨兵 ∪ key 全部连续无有效 tick）。
    ///
    /// 三条必须同时成立：
    /// 1. 生效源是 CTP —— 天勤没有逐合约遥测，`active_verdicts` 恒为空，
    ///    按这套判据会把它全判缺失（`check_open_readiness` 里同样的坑）；
    /// 2. 判定集合（哨兵 ∪ key）**非空** —— `.all()` 对空集恒真，不判空
    ///    会在空仓时每 20s 误判一次整源静默；
    /// 3. 每个合约连续 `silent_streak_samples` 次采样都没有 `Valid`。
    fn observe_silence(
        &mut self,
        cfg: &QuoteRouteConfig,
        active: SourceId,
        active_verdicts: &BTreeMap<String, TickVerdict>,
        trading: &[&ContractExpectation],
    ) -> bool {
        self.silent_keys.clear();
        self.source_silent = false;
        if active == SourceId::Tianqin {
            self.silent_streak.clear();
            return false;
        }
        let watch: Vec<&ContractExpectation> = trading
            .iter()
            .copied()
            .filter(|row| row.key || row.sentinel)
            .collect();
        if watch.is_empty() {
            self.silent_streak.clear();
            return false;
        }
        let watch_keys: BTreeSet<String> =
            watch.iter().map(|row| row.contract.clone()).collect();
        self.silent_streak
            .retain(|contract, _| watch_keys.contains(contract));
        for row in &watch {
            let alive = active_verdicts.get(&row.contract) == Some(&TickVerdict::Valid);
            let streak = self.silent_streak.entry(row.contract.clone()).or_default();
            *streak = if alive { 0 } else { streak.saturating_add(1) };
        }
        let limit = cfg.silent_streak_samples.max(1);
        for row in &watch {
            if row.key && self.silent_streak.get(&row.contract).copied().unwrap_or(0) >= limit {
                self.silent_keys.insert(row.contract.clone());
            }
        }
        let all = watch
            .iter()
            .all(|row| self.silent_streak.get(&row.contract).copied().unwrap_or(0) >= limit);
        self.source_silent = all;
        all
    }
}

async fn collect_ports(ctx: &crate::state::ServerContext) -> Vec<PortCandidate> {
    use n_core::trader::instances::AccountKind;
    let mut ports = Vec::new();
    if let Some(manager) = ctx.instances.get() {
        for runtime in manager.all().await {
            if matches!(
                runtime.broker,
                n_core::trader::broker::BrokerClient::Disabled(_)
            ) {
                continue;
            }
            if let AccountKind::Ctp {
                port, broker_id, ..
            } = &runtime.account.kind
            {
                if *port == 0 {
                    continue;
                }
                let snapshot_broker = runtime
                    .snapshot
                    .read()
                    .await
                    .get("health")
                    .and_then(|health| health["broker_id"].as_str())
                    .map(str::to_owned)
                    .unwrap_or_default();
                ports.push(PortCandidate {
                    port: *port,
                    broker_id: if snapshot_broker.is_empty() {
                        broker_id.clone()
                    } else {
                        snapshot_broker
                    },
                    enabled: true,
                });
            }
        }
    }
    ports
}

/// L1 关键合约（持仓 / 活动委托 / 挂单）与全部订阅合约。
async fn collect_expected(
    ctx: &crate::state::ServerContext,
    health: Option<&CtpMarketHealth>,
) -> Vec<ContractExpectation> {
    let mut engines = vec![ctx.execution_engine.clone()];
    if let Some(manager) = ctx.instances.get() {
        for runtime in manager.all().await {
            engines.push(runtime.engine.clone());
        }
    }
    let mut keys = BTreeSet::new();
    let mut subscribed = BTreeSet::new();
    for engine in engines {
        for contract in engine.route_key_contracts().await {
            let contract = contract.trim().to_ascii_uppercase();
            if !contract.is_empty() && n_core::trader::model::is_actual_futures_contract(&contract)
            {
                keys.insert(contract);
            }
        }
        for sub in engine.market_subscriptions().await {
            let contract = sub.symbol.trim().to_ascii_uppercase();
            if !contract.is_empty() && n_core::trader::model::is_actual_futures_contract(&contract)
            {
                subscribed.insert(contract);
            }
        }
    }
    // 哨兵：每个交易所选一个成交量最大的合约（遥测缺省时按代码序取第一个）。
    let mut sentinels: BTreeMap<&'static str, (f64, String)> = BTreeMap::new();
    for contract in keys.iter().chain(subscribed.iter()) {
        let exchange = exchange_of_contract(contract);
        let volume = health
            .and_then(|health| health.instrument(contract))
            .map(|row| row.last_volume)
            .unwrap_or(0.0);
        let entry = sentinels
            .entry(exchange)
            .or_insert_with(|| (volume, contract.clone()));
        if volume > entry.0 {
            *entry = (volume, contract.clone());
        }
    }
    let sentinel_contracts: BTreeSet<String> = sentinels
        .into_values()
        .map(|(_, contract)| contract)
        .collect();

    let mut expectations = Vec::new();
    for contract in keys.iter().chain(subscribed.iter()) {
        let expectation = ContractExpectation::new(
            contract.clone(),
            exchange_of_contract(contract),
            keys.contains(contract),
            sentinel_contracts.contains(contract),
        );
        if !expectations.contains(&expectation) {
            expectations.push(expectation);
        }
    }
    expectations
}

/// 开盘就绪检查窗口：连续竞价开盘后 5 秒起的 55 秒。
///
/// 20:59:00–20:59:59 是集合竞价撮合期，本来就不推 tick，在那里检查只会
/// 满屏误报；而 21:00:05 之后仍无新 tick，才是真的"开盘了但没行情"。
/// 不查交易日历——这两个分钟点在没有夜盘/非交易日时 `is_trading_time` 已过滤。
fn open_check_window(local: &DateTime<Local>) -> Option<(&'static str, f64)> {
    let (session, open_ts) = open_session_bounds(local)?;
    // 首次发现窗口。已经发现的故障继续跟踪到恢复或节次结束。
    if !(5..=59).contains(&(local.timestamp() - open_ts as i64)) {
        return None;
    }
    Some((session, open_ts))
}

/// 故障判据窗口：开盘后 5 秒到 3 分钟。
///
/// 比告警窗口长，是因为"主源没开盘 tick"这个事实不会在 1 分钟后自动消失：
/// 2026-12-08 那次整整持续 2 分 21 秒。窗口内只要还看不到开盘后的快照，
/// 判据就一直成立；一旦拿到就立刻解除，不需要等窗口结束。
fn open_fault_window(local: &DateTime<Local>) -> Option<(&'static str, f64)> {
    let (session, open_ts) = open_session_bounds(local)?;
    if !(5..=180).contains(&(local.timestamp() - open_ts as i64)) {
        return None;
    }
    Some((session, open_ts))
}

/// 收盘边界分钟：日历上仍算"交易中"，但实际已经停推。
///
/// `SessionCalendar` 的时段判定按 `(hour, minute)` 做，收盘那一分钟仍落在
/// 交易区间内（如 23:00 整分钟 `t_mins = 1380` 命中 `1260..=1380`；11:30 的
/// 690、15:00 的 900 同理）。在这 59 秒里，本该收盘的合约已经一条 tick 都不推，
/// 而如果另一个交易所仍在交易（`trading` 非空、不会走空集早退），静默判据
/// 就会把"正常收盘"当成"整源停推"。
///
/// 2026-12-09 23:00:27 误切天勤即由此产生：SHFE 有色（ao/pb，夜盘到 01:00）
/// 仍在推，于是 `trading` 把已收盘的 fu/eb/pp/rb 一并算成"在交易且无 tick"。
fn in_close_boundary_minute(local: &DateTime<Local>) -> bool {
    use chrono::Timelike;
    matches!(
        (local.hour(), local.minute()),
        (10, 15) | (11, 30) | (15, 0) | (23, 0) | (1, 0) | (2, 30)
    )
}

/// 自证静默的开盘宽限（秒）。
///
/// 09:00:00 / 13:30:00 / 21:00:00 开盘后几秒内本来就可能一条 tick 都没有，
/// 这段时间判故障只会每天误切一次源。
const SILENT_GRACE_SECS: u64 = 20;

/// 日盘、下午盘、跨午夜的夜盘分别跟踪，过了首分钟仍可报告恢复。
fn open_session_bounds(local: &DateTime<Local>) -> Option<(&'static str, f64)> {
    use chrono::Timelike;
    let date = local.date_naive();
    let (date, hour, minute, session) = match (local.hour(), local.minute()) {
        (21..=23, _) => (date, 21, 0, "night"),
        (0..=1, _) | (2, 0..=30) => (date.pred_opt()?, 21, 0, "night"),
        (9..=10, _) | (11, 0..=30) => (date, 9, 0, "day"),
        (13, 30..=59) | (14, _) | (15, 0) => (date, 13, 30, "afternoon"),
        _ => return None,
    };
    let open = date
        .and_hms_opt(hour, minute, 0)?
        .and_local_timezone(Local)
        .single()?;
    Some((session, open.timestamp() as f64))
}

/// 开盘首 tick 缺失（R1）。
///
/// 三条必须同时成立才判故障：
/// 1. key 合约此刻处于交易时段（休市合约本来就不该有 tick）；
/// 2. 生效源的当前流尚未收到该合约的开盘行情；
/// 3. **某个备选 CTP 源已经收到该合约的开盘行情**（反证）。
///
/// 第 3 条是硬约束。没有它，冷门合约开盘本身没成交会引发连环切源：
/// 切到备源后依旧没 tick，同一条判据在新源上再次成立，再切下一个。
/// 切换候选还必须有该合约的新鲜推进。交易所时间早于开盘的竞价快照不计入。
///
/// 第 3 条的"备选"只认 `eligible`（见 `backup_candidates`）：被禁用、
/// 被封禁、legacy 的端口即使连着并收到新 tick，也不能给主源定罪。
fn open_tick_missing_fault(
    expected: &[ContractExpectation],
    active: Option<SourceId>,
    open_quotes: &OpenQuotes,
    backups: &[(SourceId, Option<&CtpMarketHealth>)],
    open_ts: f64,
    local: &DateTime<Local>,
) -> Option<String> {
    // 天勤没有逐合约遥测，这套判据不适用。
    let Some(active @ SourceId::Ctp(_)) = active else {
        return None;
    };
    for row in expected.iter().filter(|row| row.key) {
        if !n_core::scheduler::is_symbol_trading_time(&row.contract, local) {
            continue;
        }
        if open_quotes.contains(active, &row.contract) {
            continue;
        }
        let backup_evidence = backups.iter().any(|(source, health)| {
            *source != active
                && health
                    .and_then(|health| health.instrument(&row.contract))
                    .is_some_and(|row| has_open_quote(row, open_ts))
        });
        if backup_evidence {
            return Some(format!("open_tick_missing:{}", row.contract));
        }
    }
    None
}

/// 收集 R1 可用作反证的备源。
///
/// 只认 `Candidate::eligible`：`disabled_by_config` / `blacklisted` / `capability_legacy`
/// 的端口会连着、登录着、甚至还在收 tick（R3 刻意让被封端口保留哨兵订阅），
/// 但它们**本来就不允许被切过去**。拿它们当反证，等于用一条不可用的通道
/// 给主源定罪，随后切到天勤或退回 AlertOnly——方向是反的。
fn backup_candidates<'a>(
    candidates: &'a [Candidate],
    health_by_port: &'a BTreeMap<u16, CtpMarketHealth>,
    active: Option<SourceId>,
) -> Vec<(SourceId, Option<&'a CtpMarketHealth>)> {
    candidates
        .iter()
        .filter(|candidate| candidate.eligible)
        .filter(|candidate| Some(candidate.source) != active)
        .filter_map(|candidate| {
            candidate
                .source
                .ctp_port()
                .map(|port| (candidate.source, health_by_port.get(&port)))
        })
        .collect()
}

fn contract_fault(reason: &str) -> Option<(&str, &str)> {
    let (rule, contract) = reason.split_once(':')?;
    matches!(rule, "open_tick_missing" | "key_contract_stalled").then_some((rule, contract))
}

fn tick_log(row: &InstrumentHealth) -> serde_json::Value {
    serde_json::json!({
        "id": row.id,
        "subscribed_at": row.subscribed_at,
        "last_exchange_ts": row.last_exchange_ts,
        "last_recv_at": row.last_recv_at,
        "seq": row.seq,
        "count": row.count,
    })
}

fn contract_fault_samples(
    contract: &str,
    witnesses: &BTreeSet<SourceId>,
    active: Option<SourceId>,
    candidates: &[Candidate],
    health_by_port: &BTreeMap<u16, CtpMarketHealth>,
    verdicts_by_source: &BTreeMap<SourceId, BTreeMap<String, TickVerdict>>,
) -> Vec<serde_json::Value> {
    candidates
        .iter()
        .filter_map(|candidate| {
            let port = candidate.source.ctp_port()?;
            let health = health_by_port.get(&port);
            let tick = health.and_then(|health| health.instrument(contract));
            let verdict = verdicts_by_source
                .get(&candidate.source)
                .and_then(|verdicts| verdicts.get(contract));
            Some(serde_json::json!({
                "port": port,
                "active": Some(candidate.source) == active,
                "connected": candidate.connected,
                "logged_in": candidate.logged_in,
                "eligible": candidate.eligible,
                "eligibility_reason": candidate.reason,
                "stream_id": health.map(|health| health.stream_id.as_str()),
                "latest_seq_id": health.map(|health| health.latest_seq_id),
                "verdict": verdict.map(|verdict| verdict.as_str()),
                "provides_evidence": witnesses.contains(&candidate.source),
                "tick": tick.map(tick_log),
            }))
        })
        .collect()
}

async fn route_tick(
    ctx: &std::sync::Arc<crate::state::ServerContext>,
    clients: &mut HashMap<u16, n_core::trader::CtpTraderClient>,
    watch: &mut RouteWatchState,
) -> anyhow::Result<()> {
    use futures_util::future::join_all;

    let app_cfg = ctx.services.config().await;
    let cfg = app_cfg.quote_route.clone();
    let ports = collect_ports(ctx).await;
    let order = ctp_port_order(&cfg, &ports, ctx.quote_route.current_port());
    let mut sampled_ports = order.clone();
    for port in &cfg.disabled_ctp_market_ports {
        if ports.iter().any(|row| row.port == *port) && !sampled_ports.contains(port) {
            sampled_ports.push(*port);
        }
    }
    clients.retain(|port, _| {
        sampled_ports.contains(port) && ports.iter().any(|row| row.port == *port)
    });

    let sampled_at = now_secs();
    let samples = join_all(sampled_ports.iter().take(8).map(|port| {
        let client = clients
            .entry(*port)
            .or_insert_with(|| n_core::trader::CtpTraderClient::for_port(*port))
            .clone();
        let port = *port;
        async move {
            let health = tokio::time::timeout(Duration::from_millis(800), client.market_health())
                .await
                .ok()
                .and_then(Result::ok);
            (port, health)
        }
    }))
    .await;

    let active = ctx.quote_route.active();
    let mut candidates = Vec::new();
    let mut health_by_port = BTreeMap::new();
    let mut verdicts_by_source = BTreeMap::new();
    for (port, health) in samples {
        let source = SourceId::Ctp(port);
        let blacklisted = ctx.quote_route.is_blacklisted(source);
        let disabled = cfg.market_port_disabled(port);
        candidates.push(Candidate::from_health(
            source,
            health.as_ref(),
            blacklisted,
            disabled,
        ));
        if let Some(health) = health {
            let verdicts = watch.telemetry.entry(source).or_default().observe(&health);
            verdicts_by_source.insert(source, verdicts);
            health_by_port.insert(port, health);
        }
    }
    // 天勤候选：没有逐合约遥测，只按可用性判定。
    if cfg.allow_tianqin && ctx.services.data_source.tq_is_available() {
        candidates.push(Candidate {
            source: SourceId::Tianqin,
            capability: Capability::Legacy,
            connected: true,
            logged_in: true,
            eligible: true,
            reason: String::new(),
            probe_coverage: None,
            probe: None,
        });
    }

    let active_health = active
        .and_then(SourceId::ctp_port)
        .and_then(|port| health_by_port.get(&port));
    let expected = collect_expected(ctx, active_health).await;
    if cfg.hot_standby {
        let standby_contracts: Vec<String> = expected
            .iter()
            .filter(|row| row.key || row.sentinel)
            .map(|row| row.wire.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let standby_ports: Vec<u16> = candidates
            .iter()
            // 只要端口"活着且未被配置禁用"就保持预订阅——包括暂时被封禁的端口。
            // 被封端口如果连哨兵都退订，"哨兵恢复即解封"永远等不到数据。
            .filter(|candidate| candidate.connected && candidate.logged_in)
            .filter(|candidate| Some(candidate.source) != active)
            .filter_map(|candidate| candidate.source.ctp_port())
            .filter(|port| !cfg.market_port_disabled(*port))
            .collect();
        for port in standby_ports {
            // 精确匹配桥接回报的写法：若它记着大写 `"FU2701"` 而我们期望
            // 小写 `"fu2701"`，必须把请求发下去——桥侧才会退订旧写法重订
            // （`ctp_trader.subscribe` 的 stale 分支）。用大小写不敏感比对
            // 会把这条自愈路径直接挡掉。
            let already: BTreeSet<String> = health_by_port
                .get(&port)
                .map(|health| health.subscribed.iter().cloned().collect())
                .unwrap_or_default();
            let missing: Vec<String> = standby_contracts
                .iter()
                .filter(|contract| !already.contains(*contract))
                .cloned()
                .collect();
            if !missing.is_empty() {
                let client = clients
                    .entry(port)
                    .or_insert_with(|| n_core::trader::CtpTraderClient::for_port(port))
                    .clone();
                if let Err(error) = client.subscribe_market(&missing).await {
                    tracing::warn!(port, contracts = missing.len(), "热备行情订阅失败: {error}");
                }
            }
        }
    }
    let local = Local::now();
    let mut coverage = match (active, active_health) {
        (Some(SourceId::Ctp(_)), Some(health)) => {
            let verdicts = verdicts_by_source
                .get(&active.unwrap())
                .cloned()
                .unwrap_or_default();
            evaluate_coverage(&cfg, &expected, &verdicts, Some(health), sampled_at, &local)
        }
        // 新源刚接上、还没有采样：warming，不判故障。
        (Some(SourceId::Ctp(_)), None) => Coverage {
            known: true,
            l1: 1.0,
            l3: 1.0,
            warming: true,
            ..Coverage::default()
        },
        _ => Coverage::unknown(),
    };
    let active_verdicts = active
        .and_then(|source| verdicts_by_source.get(&source))
        .cloned()
        .unwrap_or_default();
    let open_window = open_fault_window(&local);
    let sample = opening::Sample {
        local: &local,
        active,
        expected: &expected,
        health: &health_by_port,
        verdicts: &verdicts_by_source,
    };
    watch.opening.observe(
        &ctx.quote_route,
        &app_cfg.email,
        &cfg,
        &sample,
        &candidates,
        &mut watch.open_quotes,
    );
    watch
        .live_quality
        .rank(&sample, &ports, &mut candidates, &mut coverage);
    let eligible_verdicts: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = candidates
        .iter()
        .filter(|candidate| candidate.eligible)
        .filter_map(|candidate| {
            verdicts_by_source
                .get(&candidate.source)
                .cloned()
                .map(|verdicts| (candidate.source, verdicts))
        })
        .collect();
    coverage.confirmed_fault = watch.confirmed_fault(
        &cfg,
        active,
        &active_verdicts,
        &eligible_verdicts,
        &expected,
        &local,
        ctx.quote_route.active_progress_age(Instant::now()),
        Instant::now(),
    );
    coverage.silent_keys = watch.silent_keys.clone();
    coverage.source_silent = watch.source_silent;
    coverage.tianqin_failback_streak = watch.tianqin_failback_streak;
    // 整源静默时拦**全部在交易合约**：空仓待开仓时 `route_key_contracts()`
    // 是空集（只有持仓和活动委托），只拦 key 等于没拦——2026-12-09 09:00
    // 那笔 eb2701 竞价快照开仓正是这个形态。
    coverage.silent_guard = if coverage.source_silent {
        expected
            .iter()
            .filter(|row| n_core::scheduler::is_symbol_trading_time(&row.contract, &local))
            .map(|row| row.contract.clone())
            .collect()
    } else {
        coverage.silent_keys.clone()
    };
    if active
        .and_then(SourceId::ctp_port)
        .is_some_and(|port| cfg.market_port_disabled(port))
    {
        coverage.confirmed_fault = Some("active_source_disabled_by_config".into());
    }
    // R1：开盘首 tick 缺失。只在开盘后 3 分钟内、只判 key 合约，
    // 且必须有备源反证——否则冷门合约会引发连环切源。
    if coverage.confirmed_fault.is_none() {
        if let Some((_, open_ts)) = open_window {
            let backups = backup_candidates(&candidates, &health_by_port, active);
            if let Some(fault) = open_tick_missing_fault(
                &expected,
                active,
                &watch.open_quotes,
                &backups,
                open_ts,
                &local,
            ) {
                coverage.confirmed_fault = Some(fault);
            }
        }
    }
    if let Some((rule, contract)) = coverage.confirmed_fault.as_deref().and_then(contract_fault) {
        coverage.contract_witnesses = eligible_verdicts
            .iter()
            .filter_map(|(&source, verdicts)| {
                let row = source
                    .ctp_port()
                    .and_then(|port| health_by_port.get(&port))
                    .and_then(|health| health.instrument(contract))?;
                (Some(source) != active
                    && verdicts.get(contract) == Some(&TickVerdict::Valid)
                    && fresh_contract_quote(row, now_secs())
                    && if rule == "open_tick_missing" {
                        open_window.is_some_and(|(_, ts)| has_open_quote(row, ts))
                    } else {
                        active.is_some_and(|active| {
                            watch.backup_quote_is_newer(active, source, contract)
                        })
                    })
                .then_some(source)
            })
            .collect();
    }

    // R3：封禁提前解封。被封端口只要哨兵连续 2 次采样有效就重新可用；
    // 否则一次瞬时抖动会被放大成 10 分钟不可切。
    let trading_sentinels: Vec<&str> = expected
        .iter()
        .filter(|row| {
            row.sentinel && n_core::scheduler::is_symbol_trading_time(&row.contract, &local)
        })
        .map(|row| row.contract.as_str())
        .collect();
    if !trading_sentinels.is_empty() {
        for candidate in &candidates {
            let alive = candidate.connected
                && candidate.logged_in
                && candidate
                    .source
                    .ctp_port()
                    .is_some_and(|port| !cfg.market_port_disabled(port));
            if !alive {
                continue;
            }
            if !ctx.quote_route.is_blacklisted(candidate.source) {
                watch.blacklist_streak.remove(&candidate.source);
                continue;
            }
            let healthy = verdicts_by_source
                .get(&candidate.source)
                .is_some_and(|verdicts| {
                    trading_sentinels
                        .iter()
                        .all(|contract| verdicts.get(*contract) == Some(&TickVerdict::Valid))
                });
            let streak = watch.blacklist_streak.entry(candidate.source).or_default();
            *streak = if healthy { streak.saturating_add(1) } else { 0 };
            if *streak >= 2 {
                ctx.quote_route.clear_blacklist(candidate.source);
                watch.blacklist_streak.remove(&candidate.source);
                tracing::info!(source = %candidate.source, "被封端口哨兵已恢复，提前解除封禁");
            }
        }
    }

    watch.stats.observe(
        &ctx.quote_route, &sample, &candidates, &cfg, &coverage, Instant::now(),
    );
    let confirmed_fault = coverage.confirmed_fault.clone();
    let witnesses = coverage.contract_witnesses.clone();
    let decision = ctx.quote_route.apply_sample(
        active,
        cfg.clone(),
        coverage,
        candidates.clone(),
        Instant::now(),
    );

    // auto：预检并排队切换指令；observe 只输出影子决策。
    // 已有待提交目标时不重复预检，避免每 2s 订阅/退订同一个候选。
    let pending_target = ctx.quote_route.pending_target();
    let probe_target = decision.switch_to.filter(|_| pending_target.is_none());
    if let Some((rule, contract)) = confirmed_fault.as_deref().and_then(contract_fault) {
        let now = Instant::now();
        // 每次预检都保留证据。持续故障但未预检时，每条当前源最多每 30 秒记录一次。
        if probe_target.is_some()
            || watch.last_contract_fault_log.is_none_or(|(source, at)| {
                source != active || now.duration_since(at) >= Duration::from_secs(30)
            })
        {
            watch.last_contract_fault_log = Some((active, now));
            let open_ts = open_window.map(|(_, ts)| ts);
            let sources = contract_fault_samples(
                contract,
                &witnesses,
                active,
                &candidates,
                &health_by_port,
                &verdicts_by_source,
            );
            let message = if rule == "open_tick_missing" {
                "开盘首 tick 缺失：路由判据触发"
            } else {
                "关键合约行情停滞：路由判据触发"
            };
            tracing::warn!(
                fault = %format_args!("{rule}:{contract}"),
                rule,
                contract,
                sampled_at,
                open_ts,
                active = active.map(SourceId::label),
                shadow_target = decision.shadow_target.map(SourceId::label),
                probe_target = probe_target.map(SourceId::label),
                pending_target = pending_target.map(SourceId::label),
                reason = %decision.reason,
                sources = %serde_json::Value::Array(sources),
                "{message}"
            );
        }
    }
    if let Some(target) = probe_target {
        let passed = probe_and_schedule(
            ctx,
            &cfg,
            target,
            &expected,
            decision.reason.clone(),
            decision.emergency,
            clients,
        )
        .await;
        if !passed {
            ctx.quote_route.lock().stats.probe_failed(target);
            tracing::warn!(target = %target, reason = %decision.reason, "候选源未通过本轮预检");
        }
    }

    // 监控直接读取路由，这里只推送入场阻断集合。
    let blocks = ctx.quote_route.blocks();
    let mut engines = vec![ctx.execution_engine.clone()];
    if let Some(manager) = ctx.instances.get() {
        for runtime in manager.all().await {
            engines.push(runtime.engine.clone());
        }
    }
    for engine in engines {
        if let Err(error) = engine.set_route_entry_blocks(blocks.clone()).await {
            tracing::warn!("行情路由入场阻断写入失败: {error:#}");
        }
    }
    Ok(())
}

/// 预检一个候选源并登记结果。返回是否通过。
#[allow(clippy::too_many_arguments)]
async fn probe_and_schedule(
    ctx: &crate::state::ServerContext,
    cfg: &QuoteRouteConfig,
    target: SourceId,
    expected: &[ContractExpectation],
    reason: String,
    emergency: bool,
    clients: &mut HashMap<u16, n_core::trader::CtpTraderClient>,
) -> bool {
    let now = Instant::now();
    let required_contract = contract_fault(&reason).map(|(_, contract)| contract);
    // 天勤没有逐合约遥测：只按"能拉到事件流"判定，不套用 CTP 的预检语义。
    if target == SourceId::Tianqin {
        tracing::info!(%target, %reason, "天勤候选跳过 CTP 逐合约预检");
        ctx.quote_route.note_probe_result(
            target,
            true,
            &reason,
            true,
            serde_json::json!({"kind": "tianqin", "coverage": 1.0}),
            None,
            BTreeSet::new(),
            now,
        );
        return true;
    }
    let Some(port) = target.ctp_port() else {
        return false;
    };
    let client = clients
        .entry(port)
        .or_insert_with(|| n_core::trader::CtpTraderClient::for_port(port))
        .clone();

    // 样本 = 逐交易所哨兵 ∪ 风险关键合约。两类都全量纳入：交易所数量
    // 很小，不能为了省几个订阅而留下未验证的行情覆盖缺口。
    let mut samples: Vec<ContractExpectation> =
        expected.iter().filter(|row| row.key).cloned().collect();
    let sentinels: Vec<ContractExpectation> = expected
        .iter()
        .filter(|row| row.sentinel && !row.key)
        .cloned()
        .collect();
    samples.extend(sentinels);
    if samples.is_empty() {
        // 没有持仓也没有关键合约：用候选源自己的高流动性合约做哨兵。
        if let Ok(health) = client.market_health().await {
            let mut by_exchange: BTreeMap<&'static str, (f64, String)> = BTreeMap::new();
            for row in &health.instruments {
                let exchange = exchange_of_contract(&row.id);
                let entry = by_exchange
                    .entry(exchange)
                    .or_insert_with(|| (row.last_volume, row.id.to_ascii_uppercase()));
                if row.last_volume > entry.0 {
                    *entry = (row.last_volume, row.id.to_ascii_uppercase());
                }
            }
            for (_, (_, contract)) in by_exchange {
                samples.push(ContractExpectation::new(
                    contract.clone(),
                    exchange_of_contract(&contract),
                    false,
                    true,
                ));
            }
        }
    }

    let desired: BTreeSet<String> = expected
        .iter()
        .map(|row| row.contract.to_ascii_uppercase())
        .collect();

    // 只验证"此刻真的在交易"的样本：休市合约不可能出 tick，把它算进去
    // 会让预检必失败（夜盘里混进日盘哨兵就是典型）。
    let local_now = Local::now();
    samples.retain(|row| n_core::scheduler::is_symbol_trading_time(&row.contract, &local_now));
    if required_contract
        .is_some_and(|contract| !samples.iter().any(|sample| sample.contract == contract))
    {
        return false;
    }
    // 一条可验证样本都没有（全市场休市）：没有证据可验，也不该拦着切换。
    if samples.is_empty() {
        tracing::info!(%target, %reason, "预检跳过：当前没有处于交易时段的样本合约");
        ctx.quote_route.note_probe_result(
            target,
            true,
            &format!("{reason}:no_trading_samples"),
            emergency,
            serde_json::json!({"coverage": 1.0, "passed": true, "reason": "no_trading_samples"}),
            None,
            BTreeSet::new(),
            now,
        );
        return true;
    }
    let sentinel_contracts: BTreeSet<String> = samples
        .iter()
        .filter(|row| row.sentinel)
        .map(|row| row.contract.to_ascii_uppercase())
        .collect();

    let baseline = tokio::time::timeout(Duration::from_millis(800), client.market_health())
        .await
        .ok()
        .and_then(Result::ok);
    // 探测基线必须是"订阅前该源自己的状态"；没有基线就走 §3.5 的弱合格通道。
    let mut tracker = ProbeTracker::new(
        &samples,
        baseline.as_ref(),
        cfg.first_probe_stale_limit_secs,
    );
    let already: BTreeSet<String> = baseline
        .as_ref()
        .map(|health| health.subscribed.iter().cloned().collect())
        .unwrap_or_default();
    let to_subscribe: Vec<String> = samples
        .iter()
        .map(|row| row.wire.clone())
        .filter(|contract| !already.contains(contract))
        .collect();
    if !to_subscribe.is_empty() && client.subscribe_market(&to_subscribe).await.is_err() {
        tracing::warn!(%target, %reason, "行情候选预检订阅失败");
        ctx.quote_route.note_probe_result(
            target,
            false,
            "subscribe_failed",
            emergency,
            serde_json::json!({"coverage": 0.0, "passed": false, "reason": "subscribe_failed"}),
            None,
            BTreeSet::new(),
            now,
        );
        return false;
    }

    let deadline = Instant::now() + cfg.probe_window();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Ok(Ok(health)) =
            tokio::time::timeout(Duration::from_millis(800), client.market_health()).await
        else {
            continue;
        };
        tracker.observe(&health, now_secs());
    }

    let source_passed = tracker.passed();
    let passed = source_passed
        && required_contract.is_none_or(|contract| tracker.verified_contract(contract, now_secs()));
    if let Some((rule, contract)) = contract_fault(&reason) {
        let sample = tracker
            .samples
            .iter()
            .find(|sample| sample.contract == contract);
        let evidence = sample.map(|sample| {
            serde_json::json!({
                "sentinel": sample.sentinel,
                "verdict": sample.verdict.as_str(),
                "detail": sample.detail,
                "baseline": sample.baseline.as_ref().map(tick_log),
                "first": sample.first.as_ref().map(tick_log),
                "latest": sample.latest.as_ref().map(tick_log),
            })
        });
        tracing::info!(
            %target,
            rule,
            contract,
            passed,
            evidence = %evidence.unwrap_or(serde_json::Value::Null),
            "行情路由触发合约预检结果"
        );
    }
    let mut view = tracker.to_json();
    view["passed"] = serde_json::json!(passed);
    view["source_passed"] = serde_json::json!(source_passed);
    let lease = SubscriptionLease::new(
        target,
        to_subscribe,
        Duration::from_secs(cfg.blacklist_secs.max(1)),
        now,
    );
    // 预检失败按差集退订，但**保留哨兵订阅**：被封端口如果连哨兵都没有，
    // 就永远收不到新 tick，"哨兵恢复即解封"的判据会变成空转。
    if !passed {
        let mut diff = lease.release_diff(&desired);
        diff.retain(|contract| !sentinel_contracts.contains(&contract.to_ascii_uppercase()));
        if !diff.is_empty() {
            let _ = client.unsubscribe_market(&diff).await;
        }
        if source_passed {
            // A quiet contract alone must not blacklist a source for a
            // subsequent whole-source failure.
            ctx.quote_route.lock().probe = Some(view);
            return false;
        }
        ctx.quote_route.note_probe_result(
            target,
            false,
            &reason,
            emergency,
            view,
            None,
            BTreeSet::new(),
            now,
        );
        return false;
    }
    ctx.quote_route.note_probe_result(
        target,
        true,
        &reason,
        emergency,
        view,
        Some(lease),
        tracker.weak_contracts(),
        now,
    );
    true
}

/// 单调时钟之外的墙钟秒。
pub fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn local_dt(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    fn instrument(
        id: &str,
        count: u64,
        seq: u64,
        recv_at: f64,
        exchange_ts: f64,
        volume: f64,
    ) -> InstrumentHealth {
        InstrumentHealth {
            id: id.into(),
            exchange: exchange_of(id).into(),
            subscribed_at: 1_000.0,
            last_recv_at: recv_at,
            last_exchange_ts: exchange_ts,
            last_volume: volume,
            last_price: 3000.0,
            seq,
            count,
        }
    }

    fn exchange_of(contract: &str) -> &'static str {
        let prefix = n_core::session::SessionCalendar::contract_prefix(contract);
        match prefix.as_str() {
            "RB" | "HC" | "BU" | "RU" | "AU" | "AG" | "CU" | "AL" | "ZN" | "NI" | "SN" => "SHFE",
            "MA" | "TA" | "SR" | "CF" | "FG" | "SA" | "UR" | "SF" | "SM" => "CZCE",
            "I" | "J" | "JM" | "PP" | "L" | "V" | "EG" | "JD" | "M" | "Y" | "P" | "C" | "CS" => {
                "DCE"
            }
            _ => "OTHER",
        }
    }

    fn health(instruments: Vec<InstrumentHealth>) -> CtpMarketHealth {
        CtpMarketHealth {
            connected: true,
            logged_in: true,
            stream_id: "s1".into(),
            latest_seq_id: 100,
            buffer_size: 1,
            subscribed_count: instruments.len(),
            subscribed: instruments.iter().map(|row| row.id.clone()).collect(),
            last_tick_time: 1_000.0,
            capability: Capability::Full,
            instruments,
        }
    }

    fn expectation(contract: &str, key: bool, sentinel: bool) -> ContractExpectation {
        ContractExpectation::new(contract, exchange_of(contract), key, sentinel)
    }

    /// CTP 的 InstrumentID 大小写随交易所而定：郑商所 / 中金所大写，其余小写。
    /// 2026-12-09 上午 8770 全天只有 CZCE 有数据，就是热备把 fu2701 写成了 FU2701。
    #[test]
    fn wire_uses_exchange_case() {
        assert_eq!(ContractExpectation::new("MA701", "CZCE", true, false).wire, "MA701");
        assert_eq!(ContractExpectation::new("IF2701", "CFFEX", false, true).wire, "IF2701");
        assert_eq!(ContractExpectation::new("FU2701", "SHFE", true, false).wire, "fu2701");
        assert_eq!(ContractExpectation::new("PP2701", "DCE", true, false).wire, "pp2701");
        assert_eq!(ContractExpectation::new("SC2701", "INE", true, false).wire, "sc2701");
        assert_eq!(ContractExpectation::new("SI2701", "GFEX", false, true).wire, "si2701");
    }

    /// 混排写法一定不是合法 InstrumentID，必须按交易所规则强制规范化；
    /// 内部比对用的 `contract` 仍然是全大写。
    #[test]
    fn wire_normalizes_mixed_case_and_keeps_internal_key_uppercase() {
        assert_eq!(wire_instrument_case("Fu2701", "SHFE"), "fu2701");
        assert_eq!(wire_instrument_case("ma701", "CZCE"), "MA701");
        let row = ContractExpectation::new("fu2701", "SHFE", true, true);
        assert_eq!(row.contract, "FU2701");
        assert_eq!(row.wire, "fu2701");
    }

    /// 预检失败按差集退订时，发出去的必须是 wire 写法，否则国泰侧那条订阅
    /// 永远退不掉，下次继续用错误写法"成功"订阅并静默。
    #[test]
    fn lease_releases_wire_spelling() {
        let row = ContractExpectation::new("fu2701", "SHFE", true, false);
        let lease = SubscriptionLease::new(
            SourceId::Ctp(8770),
            vec![row.wire.clone()],
            Duration::from_secs(60),
            Instant::now(),
        );
        let desired: BTreeSet<String> = BTreeSet::new();
        assert_eq!(lease.release_diff(&desired), vec!["fu2701".to_string()]);
    }

    /// 单 key 合约静默 20 秒：不需要任何备源反证也要记进 `silent_keys`，
    /// 但**不能**因此切源——切源解决不了"单个合约没数据"。
    #[test]
    fn key_silent_without_backup_does_not_switch_source() {
        let cfg = base_cfg();
        let expected = vec![
            expectation("fu2701", true, false),
            expectation("MA701", false, true),
        ];
        let local = local_dt(2026, 12, 9, 21, 5);
        let mut watch = RouteWatchState::default();
        let mut verdicts = BTreeMap::new();
        verdicts.insert("MA701".to_string(), TickVerdict::Valid);
        let empty: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let base = Instant::now();
        let mut fault = None;
        for step in 0..=cfg.silent_streak_samples {
            fault = watch.confirmed_fault(
                &cfg,
                Some(SourceId::Ctp(8766)),
                &verdicts,
                &empty,
                &expected,
                &local,
                None,
                base + Duration::from_secs(step as u64 * 2),
            );
        }
        assert!(watch.silent_keys.contains("FU2701"));
        assert!(!watch.source_silent);
        assert!(fault.is_none());
    }

    /// 整源静默且一个合格备源都没有：仍要在 20 秒后判 `active_source_silent`。
    /// 旧逻辑的三条判据全部要求备源反证，这种情况下永远报平安。
    #[test]
    fn active_source_silent_triggers_without_any_backup() {
        let cfg = base_cfg();
        let expected = vec![expectation("fu2701", true, true)];
        let local = local_dt(2026, 12, 9, 21, 5);
        let mut watch = RouteWatchState::default();
        let verdicts: BTreeMap<String, TickVerdict> = BTreeMap::new();
        let empty: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let base = Instant::now();
        let mut fault = None;
        for step in 0..=cfg.silent_streak_samples {
            fault = watch.confirmed_fault(
                &cfg,
                Some(SourceId::Ctp(8766)),
                &verdicts,
                &empty,
                &expected,
                &local,
                None,
                base + Duration::from_secs(step as u64 * 2),
            );
        }
        assert_eq!(fault.as_deref(), Some("active_source_silent"));
    }

    /// 空仓且没有活动委托时判定集合为空：`.all()` 对空集恒真，
    /// 不显式判空就会每 20 秒误判一次整源静默。
    #[test]
    fn empty_watch_set_never_reports_source_silent() {
        let cfg = base_cfg();
        let expected = vec![expectation("fu2701", false, false)];
        let local = local_dt(2026, 12, 9, 21, 5);
        let mut watch = RouteWatchState::default();
        let verdicts: BTreeMap<String, TickVerdict> = BTreeMap::new();
        let empty: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let base = Instant::now();
        let mut fault = None;
        for step in 0..=20u64 {
            fault = watch.confirmed_fault(
                &cfg,
                Some(SourceId::Ctp(8766)),
                &verdicts,
                &empty,
                &expected,
                &local,
                None,
                base + Duration::from_secs(step * 2),
            );
        }
        assert!(!watch.source_silent);
        assert!(fault.is_none());
    }

    /// 下午盘 13:30 也要进入开盘窗口，且 session 名必须与 09:00 区分开，
    /// 否则开盘检查会按 `{日期}-{session}` 去重把告警吞掉。
    #[test]
    fn afternoon_open_is_checked_and_named_distinctly() {
        let local = local_dt(2026, 12, 9, 13, 31);
        let (session, open_ts) = open_session_bounds(&local).expect("13:30 应进入开盘窗口");
        assert_eq!(session, "afternoon");
        assert_eq!(open_ts as i64, local_dt(2026, 12, 9, 13, 30).timestamp());
        assert!(open_fault_window(&local).is_some());
        let day = local_dt(2026, 12, 9, 9, 1);
        assert_eq!(open_session_bounds(&day).map(|row| row.0), Some("day"));
        assert_ne!(
            RouteWatchState::session_key(&local),
            RouteWatchState::session_key(&day)
        );
    }

    /// 天勤兜底后，首选 CTP 的哨兵连续 5 次有效 → 必须产出回切，
    /// 而不是继续停在天勤、把状态显示成 Active。
    #[test]
    fn tianqin_failback_switches_back_to_ctp() {
        let now = Instant::now();
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.active = Some(SourceId::Tianqin);
        evaluator.last_from = Some(SourceId::Ctp(8770));
        evaluator.last_switch_at = Some(now - Duration::from_secs(200));
        let coverage = Coverage {
            known: true,
            tianqin_failback_streak: TIANQIN_FAILBACK_STREAK,
            ..Coverage::default()
        };
        let candidates = vec![Candidate {
            source: SourceId::Ctp(8770),
            capability: Capability::Full,
            connected: true,
            logged_in: true,
            eligible: true,
            reason: String::new(),
            probe_coverage: None,
            probe: None,
        }];
        let decision = evaluator.observe(&coverage, &candidates, false, now);
        assert_eq!(decision.switch_to, Some(SourceId::Ctp(8770)));
        assert_eq!(decision.reason, "tianqin_failback_to_ctp");
        assert!(!decision.emergency);
    }

    /// 回切计数只看在交易哨兵：冷门 key 一直没成交也不能把计数器清零，
    /// 否则主源明明恢复了也永远切不回来。
    #[test]
    fn tianqin_failback_streak_ignores_cold_key() {
        let cfg = base_cfg();
        let expected = vec![
            expectation("fu2701", true, false),
            expectation("MA701", false, true),
        ];
        let local = local_dt(2026, 12, 9, 21, 5);
        let mut watch = RouteWatchState::default();
        watch.active = Some(SourceId::Tianqin);
        let active_verdicts: BTreeMap<String, TickVerdict> = BTreeMap::new();
        let mut backup: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let mut sentinel_verdicts = BTreeMap::new();
        sentinel_verdicts.insert("MA701".to_string(), TickVerdict::Valid);
        backup.insert(SourceId::Ctp(8770), sentinel_verdicts);
        let base = Instant::now();
        for step in 0..TIANQIN_FAILBACK_STREAK {
            watch.confirmed_fault(
                &cfg,
                Some(SourceId::Tianqin),
                &active_verdicts,
                &backup,
                &expected,
                &local,
                Some(Duration::from_secs(1)),
                base + Duration::from_secs(step as u64 * 2),
            );
        }
        assert_eq!(watch.tianqin_failback_streak, TIANQIN_FAILBACK_STREAK);
    }

    /// 静默护栏必须拦住**非 key** 合约（空仓时开仓候选来自策略订阅，
    /// `route_key_contracts()` 是空集），但**不能**写进 `was_blocked`——
    /// 写进去的话切源回 Active 后还要再过 `warmup_ticks` 条 tick 才解冻，
    /// 等于在开盘静默之后又人为冻一次。
    #[test]
    fn silent_guard_blocks_non_key_contracts_without_touching_was_blocked() {
        let cfg = auto_cfg();
        let mut inner = RuntimeInner::fresh(cfg.clone(), Some(SourceId::Ctp(8770)));
        let mut coverage = healthy_coverage();
        coverage.silent_guard.insert("EB2701".to_string());
        inner.coverage = coverage;
        let decision = RouteDecision {
            state: RouteState::Active,
            shadow_target: None,
            switch_to: None,
            reason: String::new(),
            emergency: false,
            blocked: BTreeSet::new(),
        };
        let blocks = compute_blocks(&mut inner, &cfg, &decision);
        assert!(blocks.contains("EB2701"), "{blocks:?}");
        assert!(inner.was_blocked.is_empty(), "{:?}", inner.was_blocked);
        assert!(!inner.coverage.blocked.contains("EB2701"));
    }

    /// 静默恢复后护栏随 `silent_guard` 清空而解除，不残留阻断。
    #[test]
    fn silent_guard_clears_when_silence_recovers() {
        let cfg = auto_cfg();
        let mut inner = RuntimeInner::fresh(cfg.clone(), Some(SourceId::Ctp(8770)));
        inner.coverage = healthy_coverage();
        let decision = RouteDecision {
            state: RouteState::Active,
            shadow_target: None,
            switch_to: None,
            reason: String::new(),
            emergency: false,
            blocked: BTreeSet::new(),
        };
        let blocks = compute_blocks(&mut inner, &cfg, &decision);
        assert!(!blocks.contains("EB2701"));
    }

    /// observe 模式只做影子观测：天勤回切条件成立也不能填 `switch_to`
    /// ——漏出去的话 `route_tick` 会真的去 probe 并切源，破坏升级不变性。
    #[test]
    fn observe_mode_never_switches_on_tianqin_failback() {
        let now = Instant::now();
        let mut evaluator = RouteEvaluator::new(base_cfg());
        assert_eq!(evaluator.mode, QuoteRouteMode::Observe);
        evaluator.active = Some(SourceId::Tianqin);
        evaluator.last_from = Some(SourceId::Ctp(8770));
        evaluator.last_switch_at = Some(now - Duration::from_secs(200));
        let coverage = Coverage {
            known: true,
            tianqin_failback_streak: TIANQIN_FAILBACK_STREAK,
            ..Coverage::default()
        };
        let candidates = vec![Candidate {
            source: SourceId::Ctp(8770),
            capability: Capability::Full,
            connected: true,
            logged_in: true,
            eligible: true,
            reason: String::new(),
            probe_coverage: None,
            probe: None,
        }];
        let decision = evaluator.observe(&coverage, &candidates, false, now);
        assert!(decision.switch_to.is_none(), "observe 模式不得切源");
        assert_eq!(decision.shadow_target, Some(SourceId::Ctp(8770)));
    }

    /// 同一次静默会连续返回同一个 fault（2s/轮），每节切源配额只能计一次，
    /// 否则 2 次额度会在 5 秒预检结束前就烧光。
    #[test]
    fn silent_switch_count_counts_once_per_silence_event() {
        let mut cfg = base_cfg();
        cfg.silent_switch_max_per_session = 2;
        let expected = vec![expectation("fu2701", true, true)];
        let local = local_dt(2026, 12, 9, 21, 5);
        let mut watch = RouteWatchState::default();
        let verdicts: BTreeMap<String, TickVerdict> = BTreeMap::new();
        let empty: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let base = Instant::now();
        let mut seen = 0;
        for step in 0..=(cfg.silent_streak_samples + 5) {
            if watch
                .confirmed_fault(
                    &cfg,
                    Some(SourceId::Ctp(8766)),
                    &verdicts,
                    &empty,
                    &expected,
                    &local,
                    None,
                    base + Duration::from_secs(step as u64 * 2),
                )
                .is_some()
            {
                seen += 1;
            }
        }
        assert!(seen > 1, "持续静默应持续上报故障");
        assert_eq!(watch.silent_switch_count, 1, "同一次静默只计一次");
    }

    /// 收盘边界分钟（23:00 整分钟仍命中日历的 `1260..=1380`）不得判静默：
    /// 这一分钟里本该收盘的合约已经停推，而另一个交易所还在交易，
    /// `trading` 非空、不会走空集早退——2026-12-09 23:00:27 误切天勤就是它。
    #[test]
    fn close_boundary_minute_does_not_trigger_silence() {
        let cfg = base_cfg();
        let expected = vec![expectation("fu2701", true, true)];
        let mut watch = RouteWatchState::default();
        let verdicts: BTreeMap<String, TickVerdict> = BTreeMap::new();
        let empty: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let base = Instant::now();
        // 23:00:27：分钟粒度上 fu2701 仍"在交易"，但实际已停推。
        let local = local_dt(2026, 12, 9, 23, 0);
        let mut fault = None;
        for step in 0..=(cfg.silent_streak_samples + 5) {
            fault = watch.confirmed_fault(
                &cfg,
                Some(SourceId::Ctp(8770)),
                &verdicts,
                &empty,
                &expected,
                &local,
                None,
                base + Duration::from_secs(step as u64 * 2),
            );
        }
        assert!(fault.is_none(), "收盘边界分钟不应判静默：{fault:?}");
        assert!(watch.source_silent, "判定本身成立，只是被边界分钟挡住");
    }

    /// 哨兵全部收盘（23:00 后只剩有色在交易）时，回切计数必须退化为
    /// "该源在 trading 里至少一个合约 Valid"，否则切走之后整晚回不来。
    #[test]
    fn tianqin_failback_streak_survives_closed_sentinels() {
        let cfg = base_cfg();
        let expected = vec![
            expectation("ao2701", false, false),
            expectation("fu2701", true, false),
        ];
        let local = local_dt(2026, 12, 9, 23, 5);
        let mut watch = RouteWatchState::default();
        watch.active = Some(SourceId::Tianqin);
        let active_verdicts: BTreeMap<String, TickVerdict> = BTreeMap::new();
        let mut backup: BTreeMap<SourceId, BTreeMap<String, TickVerdict>> = BTreeMap::new();
        let mut verdicts = BTreeMap::new();
        verdicts.insert("AO2701".to_string(), TickVerdict::Valid);
        backup.insert(SourceId::Ctp(8770), verdicts);
        let base = Instant::now();
        for step in 0..TIANQIN_FAILBACK_STREAK {
            watch.confirmed_fault(
                &cfg,
                Some(SourceId::Tianqin),
                &active_verdicts,
                &backup,
                &expected,
                &local,
                Some(Duration::from_secs(1)),
                base + Duration::from_secs(step as u64 * 2),
            );
        }
        assert_eq!(
            watch.tianqin_failback_streak, TIANQIN_FAILBACK_STREAK,
            "哨兵全收盘时应退化为 trading 内任一合约有效"
        );
    }

    fn base_cfg() -> QuoteRouteConfig {
        QuoteRouteConfig::default()
    }

    /// `auto` 必须具备显式候选顺序（§9.2），否则会被降级成 observe。
    fn auto_cfg() -> QuoteRouteConfig {
        QuoteRouteConfig {
            mode: QuoteRouteMode::Auto,
            preferred_ports: vec![8766, 8770],
            // 测试把阈值钉在 2：下面的用例按"连续两次采样"叙述。
            fail_threshold: 2,
            ..base_cfg()
        }
    }

    fn port(port: u16, broker: &str) -> PortCandidate {
        PortCandidate {
            port,
            broker_id: broker.into(),
            enabled: true,
        }
    }

    // ── 选源 ──

    #[test]
    fn preferred_ports_are_strict_and_have_no_implicit_simnow_bias() {
        let cfg = QuoteRouteConfig {
            preferred_ports: vec![8766, 8770, 8769],
            ..base_cfg()
        };
        let ports = vec![
            port(8769, "9999"), // SimNow
            port(8766, "1234"),
            port(8770, "5678"),
            port(8767, "1234"),
        ];
        // 只保留配置里写到、且确实可用的端口；8767 没写就不参与。
        assert_eq!(ctp_port_order(&cfg, &ports, None), vec![8766, 8770, 8769]);
        // 当前端口不影响显式配置顺序。
        assert_eq!(
            ctp_port_order(&cfg, &ports, Some(8767)),
            vec![8766, 8770, 8769]
        );
        // 删除隐式"非 SimNow 优先"：配置让 8769 先，就 8769 先。
        let simnow_first = QuoteRouteConfig {
            preferred_ports: vec![8769, 8766],
            ..base_cfg()
        };
        assert_eq!(
            ctp_port_order(&simnow_first, &ports, None),
            vec![8769, 8766]
        );
    }

    #[test]
    fn empty_preferred_ports_keep_the_current_source() {
        let mut cfg = base_cfg();
        cfg.preferred_ports.clear();
        let ports = vec![port(8766, "1234"), port(8769, "9999"), port(8770, "5678")];
        // 有当前源：沿用当前源。
        assert_eq!(
            ctp_port_order(&cfg, &ports, Some(8770)),
            vec![8770, 8766, 8769]
        );
        // 没有当前源：端口升序。
        assert_eq!(ctp_port_order(&cfg, &ports, None), vec![8766, 8769, 8770]);
        // 只有单个可用端口时不再隐式补 8766。
        let only_one = vec![port(8769, "9999")];
        assert_eq!(ctp_port_order(&cfg, &only_one, None), vec![8769]);
        // 一个候选都没有（实例尚未初始化）才退回默认桥接。
        assert_eq!(ctp_port_order(&cfg, &[], None), vec![8766]);
    }

    #[test]
    fn allow_simnow_filters_candidates_without_implicit_ordering() {
        let mut cfg = base_cfg();
        cfg.allow_simnow = false;
        let ports = vec![port(8766, "9999"), port(8767, "1234")];
        assert_eq!(ctp_port_order(&cfg, &ports, None), vec![8767]);
        // 强制端口不受 allow_simnow 影响：强制就是强制。
        cfg.forced_ctp_port = 8766;
        assert_eq!(ctp_port_order(&cfg, &ports, None), vec![8766]);
    }

    #[test]
    fn forced_source_wins_over_every_mode() {
        let mut cfg = QuoteRouteConfig {
            mode: QuoteRouteMode::Auto,
            preferred_ports: vec![8766],
            forced_source: "tianqin".into(),
            ..base_cfg()
        };
        let ports = vec![port(8766, "1234"), port(8770, "5678")];
        assert_eq!(
            select_source(&cfg, &ports, true, Some(SourceId::Ctp(8766))),
            SourceSelection::Forced(SourceId::Tianqin)
        );
        // 天勤不可用时强制源不可用，绝不偷偷换成 CTP。
        assert_eq!(
            select_source(&cfg, &ports, false, Some(SourceId::Ctp(8766))),
            SourceSelection::Unavailable
        );
        cfg.forced_source = "ctp".into();
        cfg.forced_ctp_port = 8770;
        assert_eq!(
            select_source(&cfg, &ports, true, None),
            SourceSelection::Forced(SourceId::Ctp(8770))
        );
    }

    #[test]
    fn default_config_never_moves_the_source() {
        // 默认配置 + 当前源 8770：选源结果仍是 8770。
        let cfg = QuoteRouteConfig::default();
        let ports = vec![port(8766, "1234"), port(8770, "5678")];
        assert_eq!(
            select_source(&cfg, &ports, true, Some(SourceId::Ctp(8770))),
            SourceSelection::Chosen(SourceId::Ctp(8770))
        );
        let evaluator = RouteEvaluator::new(cfg);
        assert_eq!(evaluator.mode(), QuoteRouteMode::Observe);
    }

    // ── 逐合约判定 ──

    #[test]
    fn stale_snapshot_is_not_counted_as_a_new_tick() {
        let mut telemetry = SourceTelemetry::default();
        let first = health(vec![instrument("RB2701", 1, 10, 1_000.0, 900.0, 100.0)]);
        let verdicts = telemetry.observe(&first);
        assert_eq!(verdicts["RB2701"], TickVerdict::BaselineOnly);
        // 订阅后立刻推的旧缓存：recv 前进，exchange_ts 不动。
        let stale = health(vec![instrument("RB2701", 2, 11, 1_002.0, 900.0, 100.0)]);
        let verdicts = telemetry.observe(&stale);
        assert_eq!(verdicts["RB2701"], TickVerdict::Stale);
        // 真正前进的 tick。
        let fresh = health(vec![instrument("RB2701", 3, 12, 1_004.0, 904.0, 120.0)]);
        assert_eq!(telemetry.observe(&fresh)["RB2701"], TickVerdict::Valid);
        // 没有新包。
        assert_eq!(telemetry.observe(&fresh)["RB2701"], TickVerdict::Silent);
    }

    #[test]
    fn subscribed_but_never_ticked_is_not_a_baseline() {
        let mut telemetry = SourceTelemetry::default();
        // 桥接知道这个合约（订阅了），但一条 tick 都没推过。
        let empty = health(vec![instrument("RB2701", 0, 0, 0.0, 0.0, 0.0)]);
        assert_eq!(telemetry.observe(&empty)["RB2701"], TickVerdict::Missing);
        // 然后推来一条陈旧缓存：只能记基线，不能算有效新行情（P6）。
        let stale = health(vec![instrument("RB2701", 1, 5, 1_999.0, 1_000.0, 0.0)]);
        assert_eq!(
            telemetry.observe(&stale)["RB2701"],
            TickVerdict::BaselineOnly
        );
        // 第 2 条前进才算有效。
        let fresh = health(vec![instrument("RB2701", 2, 6, 2_001.0, 2_000.0, 10.0)]);
        assert_eq!(telemetry.observe(&fresh)["RB2701"], TickVerdict::Valid);
    }

    #[test]
    fn zero_count_baseline_does_not_vouch_for_a_stale_snapshot() {
        let before = health(vec![instrument("RB2701", 0, 0, 0.0, 0.0, 0.0)]);
        let expected = vec![expectation("RB2701", true, false)];
        let mut tracker = ProbeTracker::new(&expected, Some(&before), 180.0);
        // 时间戳停在 1000s 前，超过弱合格窗 → 必须判不合格。
        let stale = health(vec![instrument("RB2701", 1, 5, 2_000.0, 1_000.0, 0.0)]);
        tracker.observe(&stale, 2_001.0);
        // 陈旧快照给不出强证据 → 整条预检不通过；该合约本身只算"证据不足"。
        assert!(!tracker.passed());
        assert_eq!(tracker.rows()[0].verdict, ProbeVerdict::Weak);
    }

    #[test]
    fn coverage_layers_cannot_be_averaged_away() {
        let mut cfg = base_cfg();
        cfg.exchange_coverage_min = 0.9;
        cfg.overall_coverage_min = 0.8;
        let expected = vec![
            expectation("RB2701", true, false),
            expectation("MA701", false, false),
            expectation("SR701", false, false),
            expectation("I2701", false, false),
        ];
        let verdicts: BTreeMap<String, TickVerdict> = [
            ("RB2701", TickVerdict::Valid),
            ("MA701", TickVerdict::Silent),
            ("SR701", TickVerdict::Silent),
            ("I2701", TickVerdict::Valid),
        ]
        .into_iter()
        .map(|(contract, verdict)| (contract.to_string(), verdict))
        .collect();
        let local = local_dt(2026, 12, 3, 10, 0);
        let coverage = evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local);
        // 总体 2/4 = 0.5 不合格；L1 只有 RB2701，合格。
        assert_eq!(coverage.l3, 0.5);
        assert_eq!(coverage.l1, 1.0);
        assert!(!coverage.ok(&cfg));
        // CZCE 整体断供必须逐所暴露，不能被 SHFE 拉平。
        assert_eq!(coverage.by_exchange["CZCE"].ratio, 0.0);
        assert_eq!(coverage.by_exchange["SHFE"].ratio, 1.0);
        // 普通合约只保留诊断，不再因为低流动性静默阻断开仓或触发切换。
        assert!(!coverage.blocked.contains("MA701"));
    }

    #[test]
    fn missing_key_contract_fails_even_with_high_overall_coverage() {
        let cfg = base_cfg();
        let expected = vec![
            expectation("RB2701", false, false),
            expectation("MA701", false, false),
            expectation("SR701", false, false),
            expectation("CF701", false, false),
            expectation("TA701", false, false),
            expectation("I2701", false, false),
            expectation("J2701", false, false),
            expectation("JM2701", false, false),
            expectation("PP2701", false, false),
            expectation("L2701", false, false),
            expectation("AU2702", true, false),
        ];
        let mut verdicts = BTreeMap::new();
        for row in &expected {
            verdicts.insert(
                row.contract.clone(),
                if row.contract == "AU2702" {
                    TickVerdict::Silent
                } else {
                    TickVerdict::Valid
                },
            );
        }
        let local = local_dt(2026, 12, 3, 10, 0);
        let coverage = evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local);
        assert!(coverage.l3 > 0.9);
        assert_eq!(coverage.l1, 0.0);
        assert!(!coverage.ok(&cfg));
        assert!(coverage.blocked.contains("AU2702"));
    }

    #[test]
    fn closed_exchanges_are_removed_from_the_denominator() {
        let cfg = base_cfg();
        // 23:30：AU 仍在交易，CZCE/DCE 已收盘。
        let local = local_dt(2026, 12, 3, 23, 30);
        let expected = vec![
            expectation("AU2702", true, false),
            expectation("MA701", false, false),
            expectation("I2701", false, false),
        ];
        let verdicts: BTreeMap<String, TickVerdict> = [
            ("AU2702", TickVerdict::Valid),
            ("MA701", TickVerdict::Silent),
            ("I2701", TickVerdict::Silent),
        ]
        .into_iter()
        .map(|(contract, verdict)| (contract.to_string(), verdict))
        .collect();
        let coverage = evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local);
        // 分母只剩 AU：不应因为 CZCE/DCE 收盘而报失效。
        assert_eq!(coverage.expected, 1);
        assert!(coverage.ok(&cfg));
        assert!(!coverage.blocked.contains("MA701"));
    }

    #[test]
    fn stale_only_source_is_named_explicitly() {
        let cfg = base_cfg();
        let expected = vec![expectation("RB2701", false, true)];
        let verdicts: BTreeMap<String, TickVerdict> = [("RB2701", TickVerdict::Stale)]
            .into_iter()
            .map(|(contract, verdict)| (contract.to_string(), verdict))
            .collect();
        let local = local_dt(2026, 12, 3, 10, 0);
        let coverage = evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local);
        assert!(coverage.stale_only);
        assert!(!coverage.ok(&cfg));
        assert!(coverage
            .reasons(&cfg)
            .contains(&"stale_snapshots_only".to_string()));
    }

    #[test]
    fn first_round_after_startup_is_warming_not_failing() {
        let cfg = base_cfg();
        let expected = vec![expectation("RB2701", true, true)];
        let verdicts: BTreeMap<String, TickVerdict> = [("RB2701", TickVerdict::BaselineOnly)]
            .into_iter()
            .map(|(contract, verdict)| (contract.to_string(), verdict))
            .collect();
        let local = local_dt(2026, 12, 3, 10, 0);
        let coverage = evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local);
        assert!(coverage.warming);
        assert!(coverage.ok(&cfg));
    }

    /// 一条 tick 都没有（桥接根本没有这个合约）不能借 warming 拖住判定。
    #[test]
    fn no_ticks_at_all_is_a_failure_not_a_warmup_round() {
        let cfg = base_cfg();
        let expected = vec![expectation("RB2701", true, true)];
        let verdicts: BTreeMap<String, TickVerdict> = [("RB2701", TickVerdict::Missing)]
            .into_iter()
            .map(|(contract, verdict)| (contract.to_string(), verdict))
            .collect();
        let local = local_dt(2026, 12, 3, 10, 0);
        let coverage = evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local);
        assert!(!coverage.warming);
        assert!(!coverage.ok(&cfg));
    }

    /// 入场阻断只在 auto 下存在，并且逐合约经过 warmup 才解冻（§7.2）。
    #[test]
    fn entry_blocks_only_exist_in_auto_and_need_a_per_contract_warmup() {
        let degraded = RouteDecision {
            state: RouteState::Degraded,
            ..RouteDecision::idle()
        };
        let active = RouteDecision {
            state: RouteState::Active,
            ..RouteDecision::idle()
        };

        // observe：无论多坏都不阻断入场。
        let mut observe_inner = RuntimeInner::fresh(base_cfg(), Some(SourceId::Ctp(8769)));
        observe_inner.coverage = failed_coverage();
        assert!(compute_blocks(&mut observe_inner, &base_cfg(), &degraded).is_empty());

        // auto + degraded：受影响合约全阻断。
        let cfg = auto_cfg();
        let mut inner = RuntimeInner::fresh(cfg.clone(), Some(SourceId::Ctp(8769)));
        inner.coverage = failed_coverage();
        let blocks = compute_blocks(&mut inner, &cfg, &degraded);
        assert!(blocks.contains("RB2701"), "{blocks:?}");

        // 恢复后必须连续 warmup_ticks 条有效 tick 才逐合约解冻。
        for round in 1..cfg.warmup_ticks {
            inner.coverage = healthy_coverage();
            let blocks = compute_blocks(&mut inner, &cfg, &active);
            assert!(
                blocks.contains("RB2701"),
                "第 {round} 轮不该提前解冻: {blocks:?}"
            );
        }
        inner.coverage = healthy_coverage();
        let blocks = compute_blocks(&mut inner, &cfg, &active);
        assert!(
            !blocks.contains("RB2701"),
            "warmup 完成后应解冻: {blocks:?}"
        );

        // 从未被阻断过的合约不做无谓的冻结。
        let mut fresh = RuntimeInner::fresh(cfg.clone(), Some(SourceId::Ctp(8769)));
        fresh.coverage = healthy_coverage();
        assert!(compute_blocks(&mut fresh, &cfg, &active).is_empty());
    }

    // ── 预检 §3.5 ──

    #[test]
    fn first_tick_without_baseline_only_records_the_baseline() {
        let expected = vec![expectation("MA701", true, true)];
        let before = health(vec![]);
        let mut tracker = ProbeTracker::new(&expected, Some(&before), 180.0);
        // 窗口里只有一条陈旧缓存：陈旧到超过弱合格窗。
        let now = 2_000.0;
        let stale = health(vec![instrument("MA701", 1, 5, 1_999.0, 1_000.0, 0.0)]);
        tracker.observe(&stale, now);
        let rows = tracker.rows();
        assert_eq!(rows[0].verdict, ProbeVerdict::Fail);
        assert!(!tracker.passed());
    }

    #[test]
    fn two_new_ticks_are_required_without_baseline() {
        let expected = vec![expectation("MA701", true, false)];
        let mut tracker = ProbeTracker::new(&expected, None, 180.0);
        let first = health(vec![instrument("MA701", 1, 5, 1_999.0, 1_900.0, 10.0)]);
        tracker.observe(&first, 2_000.0);
        // key 合约证据不足只降为 Weak（不通杀整源），但仍然不是 Strong。
        assert_eq!(tracker.rows()[0].verdict, ProbeVerdict::Weak);
        let second = health(vec![instrument("MA701", 2, 6, 2_001.0, 1_998.0, 24.0)]);
        tracker.observe(&second, 2_002.0);
        assert_eq!(tracker.rows()[0].verdict, ProbeVerdict::Weak);
        let third = health(vec![instrument("MA701", 3, 7, 2_002.0, 1_999.0, 30.0)]);
        tracker.observe(&third, 2_003.0);
        assert_eq!(tracker.rows()[0].verdict, ProbeVerdict::Strong);
        assert!(tracker.passed());
        assert!(tracker.weak_contracts().is_empty());
    }

    #[test]
    fn single_recent_tick_never_passes_probe() {
        let expected = vec![expectation("MA701", true, false)];
        let mut tracker = ProbeTracker::new(&expected, None, 180.0);
        let single = health(vec![instrument("MA701", 1, 5, 1_999.0, 1_950.0, 10.0)]);
        tracker.observe(&single, 2_000.0);
        // 一条 tick 构不成强证据：不允许切，但也不再否决整源（记入 weak，供入场阻断）。
        assert!(!tracker.passed());
        assert_eq!(
            tracker.weak_contracts(),
            ["MA701".to_string()].into_iter().collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn sentinel_is_never_allowed_to_pass_weakly() {
        let expected = vec![expectation("RB2701", false, true)];
        let mut tracker = ProbeTracker::new(&expected, None, 180.0);
        let single = health(vec![instrument("RB2701", 1, 5, 1_999.0, 1_950.0, 10.0)]);
        tracker.observe(&single, 2_000.0);
        assert!(!tracker.passed());
        // 后续至少再来两条前进 tick 才强合格。
        let second = health(vec![instrument("RB2701", 2, 6, 2_001.0, 1_999.0, 20.0)]);
        tracker.observe(&second, 2_002.0);
        assert!(!tracker.passed());
        let third = health(vec![instrument("RB2701", 3, 7, 2_002.0, 2_000.0, 30.0)]);
        tracker.observe(&third, 2_003.0);
        assert!(tracker.passed());
    }

    /// §3.4：R2 是"相对基线前进"，所以比订阅前更新一点就算前进；
    /// 哨兵额外的绝对量纲检查必须把"时间戳停在很久以前"的假活拦下来。
    #[test]
    fn stale_baseline_progress_is_strong_for_keys_but_rejected_for_sentinels() {
        let before = health(vec![instrument("RB2701", 10, 5, 1_000.0, 900.0, 100.0)]);
        let stale = health(vec![instrument("RB2701", 12, 7, 2_000.0, 902.0, 100.0)]);

        let key_expected = vec![expectation("RB2701", true, false)];
        let mut key_tracker = ProbeTracker::new(&key_expected, Some(&before), 180.0);
        key_tracker.observe(&stale, 2_001.0);
        assert_eq!(key_tracker.rows()[0].verdict, ProbeVerdict::Strong);

        let sentinel_expected = vec![expectation("RB2701", false, true)];
        let mut sentinel_tracker = ProbeTracker::new(&sentinel_expected, Some(&before), 180.0);
        sentinel_tracker.observe(&stale, 2_001.0);
        assert_eq!(sentinel_tracker.rows()[0].verdict, ProbeVerdict::Fail);
        assert!(!sentinel_tracker.passed());
    }

    // ── TickGate ──

    #[test]
    fn out_of_order_ticks_are_dropped() {
        let mut gate = TickGate::new();
        let source = SourceId::Ctp(8769);
        assert_eq!(
            gate.accept(
                source,
                "RB2701",
                TickFingerprint::new(100.0, Some(10.0), 3000.0)
            ),
            GateVerdict::Accept
        );
        assert_eq!(
            gate.accept(
                source,
                "RB2701",
                TickFingerprint::new(99.0, Some(9.0), 2999.0)
            ),
            GateVerdict::OutOfOrder
        );
        // 同一时间戳、不同成交量：是新行情。
        assert_eq!(
            gate.accept(
                source,
                "RB2701",
                TickFingerprint::new(100.0, Some(11.0), 3000.0)
            ),
            GateVerdict::Accept
        );
        // 同一时间戳、同量、同价：完全重复。
        assert_eq!(
            gate.accept(
                source,
                "RB2701",
                TickFingerprint::new(100.0, Some(11.0), 3000.0)
            ),
            GateVerdict::Duplicate
        );
    }

    #[test]
    fn source_commit_clears_watermarks_but_keeps_one_fingerprint() {
        let mut gate = TickGate::new();
        let old = SourceId::Ctp(8769);
        let new = SourceId::Ctp(8766);
        assert_eq!(
            gate.accept(
                old,
                "RB2701",
                TickFingerprint::new(100.0, Some(10.0), 3000.0)
            ),
            GateVerdict::Accept
        );
        gate.on_source_commit();
        // 新源首条与旧源末条完全相同：仍然被最后指纹拦下。
        assert_eq!(
            gate.accept(
                new,
                "RB2701",
                TickFingerprint::new(100.0, Some(10.0), 3000.0)
            ),
            GateVerdict::Duplicate
        );
        // 新源首条 exchange_ts 略早于旧源：排序水位已清，保留。
        assert_eq!(
            gate.accept(
                new,
                "RB2701",
                TickFingerprint::new(99.5, Some(10.0), 2999.5)
            ),
            GateVerdict::Accept
        );
    }

    #[test]
    fn missing_volume_still_catches_duplicates() {
        let mut gate = TickGate::new();
        let tq = SourceId::Tianqin;
        assert_eq!(
            gate.accept(tq, "RB0", TickFingerprint::new(100.0, None, 3000.0)),
            GateVerdict::Accept
        );
        assert_eq!(
            gate.accept(tq, "RB0", TickFingerprint::new(100.0, None, 3000.0)),
            GateVerdict::Duplicate
        );
        assert_eq!(
            gate.accept(tq, "RB0", TickFingerprint::new(101.0, None, 3001.0)),
            GateVerdict::Accept
        );
    }

    // ── 订阅租约 ──

    #[test]
    fn lease_release_only_unsubscribes_the_difference() {
        let lease = SubscriptionLease::new(
            SourceId::Ctp(8766),
            [
                "RB2701".to_string(),
                "MA701".to_string(),
                "I2701".to_string(),
            ],
            Duration::from_secs(5),
            Instant::now(),
        );
        let desired: BTreeSet<String> = ["rb2701".to_string()].into();
        assert_eq!(
            lease.release_diff(&desired),
            vec!["I2701".to_string(), "MA701".to_string()]
        );
        assert!(!lease.expired(Instant::now()));
    }

    // ── 状态机与冷却 ──

    fn failed_coverage() -> Coverage {
        let cfg = base_cfg();
        let expected = vec![expectation("RB2701", true, false)];
        let verdicts: BTreeMap<String, TickVerdict> = [("RB2701", TickVerdict::Silent)]
            .into_iter()
            .map(|(contract, verdict)| (contract.to_string(), verdict))
            .collect();
        let local = local_dt(2026, 12, 3, 10, 0);
        evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local)
    }

    fn healthy_coverage() -> Coverage {
        let cfg = base_cfg();
        let expected = vec![expectation("RB2701", true, false)];
        let verdicts: BTreeMap<String, TickVerdict> = [("RB2701", TickVerdict::Valid)]
            .into_iter()
            .map(|(contract, verdict)| (contract.to_string(), verdict))
            .collect();
        let local = local_dt(2026, 12, 3, 10, 0);
        evaluate_coverage(&cfg, &expected, &verdicts, None, 1_000.0, &local)
    }

    #[test]
    fn only_consistently_fresh_live_stream_can_replace_healthy_simnow() {
        let local = local_dt(2026, 12, 8, 9, 5);
        let ts = local.timestamp() as f64;
        let active = SourceId::Ctp(8766);
        let live = SourceId::Ctp(8770);
        let ports = [
            PortCandidate {
                port: 8766,
                broker_id: "9999".into(),
                enabled: true,
            },
            PortCandidate {
                port: 8770,
                broker_id: "live".into(),
                enabled: true,
            },
        ];
        let expected = [expectation("BU2701", true, true)];
        let healths =
            BTreeMap::from([(8770, health(vec![instrument("BU2701", 3, 3, ts, ts, 50.)]))]);
        let mut quality = opening::LiveQuality::default();
        let mut coverage = healthy_coverage();
        let mut candidates = eligible_candidates();
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(active));
        for (verdict, want) in [
            (TickVerdict::Valid, None),
            (TickVerdict::Silent, None),
            (TickVerdict::Valid, None),
            (TickVerdict::Valid, None),
            (TickVerdict::Valid, Some(live)),
        ] {
            let verdicts =
                BTreeMap::from([(live, BTreeMap::from([("BU2701".to_owned(), verdict)]))]);
            let sample = opening::Sample {
                local: &local,
                active: Some(active),
                expected: &expected,
                health: &healths,
                verdicts: &verdicts,
            };
            quality.rank(&sample, &ports, &mut candidates, &mut coverage);
            let decision = evaluator.observe(&coverage, &candidates, false, Instant::now());
            assert_eq!(decision.switch_to, want);
            assert!(!decision.emergency);
        }
        let mut forced = auto_cfg();
        forced.forced_ctp_port = 8766;
        evaluator.set_config(forced);
        assert_eq!(
            evaluator
                .observe(&coverage, &candidates, false, Instant::now())
                .switch_to,
            None
        );
        evaluator.set_config(base_cfg());
        assert_eq!(
            evaluator
                .observe(&coverage, &candidates, false, Instant::now())
                .switch_to,
            None
        );
    }

    #[tokio::test]
    async fn opening_watch_keeps_r1_and_tracks_recovery_beyond_first_minute() {
        let open = local_dt(2026, 12, 8, 9, 0);
        let route = RouteRuntime::new(None);
        let active = SourceId::Ctp(8766);
        route.commit_stream(active, "s1", None);
        let mut watch = opening::OpeningWatch::default();
        let mut quotes = OpenQuotes::default();
        let expected = [expectation("BU2701", true, true)];
        let email = n_core::notify::email::EmailSettings {
            enabled: false,
            ..Default::default()
        };
        for (elapsed, phase) in [
            (6, "delayed"),
            (20, "persistent"),
            (61, "persistent"),
            (185, "recovered"),
        ] {
            let local = open + chrono::Duration::seconds(elapsed);
            let now = local.timestamp() as f64;
            let ts = if elapsed == 185 {
                now
            } else {
                open.timestamp() as f64 - 1.
            };
            let healths = BTreeMap::from([
                (8766, health(vec![instrument("BU2701", 1, 1, ts, ts, 10.)])),
                (
                    8770,
                    health(vec![instrument("BU2701", 1, 1, now, now, 10.)]),
                ),
            ]);
            let sample = opening::Sample {
                local: &local,
                active: Some(active),
                expected: &expected,
                health: &healths,
                verdicts: &BTreeMap::new(),
            };
            watch.observe(&route, &email, &auto_cfg(), &sample, &[], &mut quotes);
            let report = &route.view()["open_check"];
            assert_eq!(report["phase"], phase);
            assert_eq!(report["elapsed_secs"], elapsed);
            assert!(quotes.contains(SourceId::Ctp(8770), "BU2701"));
        }
    }

    fn confirmed_failed_coverage() -> Coverage {
        let mut coverage = failed_coverage();
        coverage.confirmed_fault = Some("global_sequence_stalled_confirmed".into());
        coverage
    }

    fn eligible_candidates() -> Vec<Candidate> {
        vec![
            Candidate {
                source: SourceId::Ctp(8770),
                capability: Capability::Full,
                connected: true,
                logged_in: true,
                eligible: true,
                reason: String::new(),
                probe_coverage: Some(1.0),
                probe: None,
            },
            Candidate {
                source: SourceId::Tianqin,
                capability: Capability::Legacy,
                connected: true,
                logged_in: true,
                eligible: true,
                reason: String::new(),
                probe_coverage: None,
                probe: None,
            },
        ]
    }

    #[test]
    fn disconnect_needs_two_consecutive_samples() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let candidates = eligible_candidates();
        let now = Instant::now();
        let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
        assert_eq!(decision.state, RouteState::Active);
        assert_eq!(decision.switch_to, None);
        assert_eq!(evaluator.failures(), 1);
        let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
        assert_eq!(decision.state, RouteState::Switching);
        assert_eq!(decision.switch_to, Some(SourceId::Ctp(8770)));
        assert!(decision.emergency);
    }

    /// `fail_threshold` 是真生效的：配置写 4 就必须连续 4 次采样才降级，
    /// 而不是像以前那样无论配置什么都写死 2。
    #[test]
    fn fail_threshold_from_config_is_honoured() {
        let mut cfg = auto_cfg();
        cfg.fail_threshold = 4;
        let mut evaluator = RouteEvaluator::new(cfg);
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let candidates = eligible_candidates();
        let now = Instant::now();
        for expected in 1..=3 {
            let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
            assert_eq!(
                decision.state,
                RouteState::Active,
                "第 {expected} 次不应降级"
            );
            assert_eq!(evaluator.failures(), expected);
        }
        let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
        assert_eq!(decision.state, RouteState::Switching);
        assert_eq!(decision.switch_to, Some(SourceId::Ctp(8770)));
    }

    #[test]
    fn observe_mode_only_shadows_the_decision() {
        let mut evaluator = RouteEvaluator::new(base_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let candidates = eligible_candidates();
        let now = Instant::now();
        let decision = evaluator.observe(&confirmed_failed_coverage(), &candidates, false, now);
        assert_eq!(decision.shadow_target, Some(SourceId::Ctp(8770)));
        assert_eq!(decision.switch_to, None);
        assert_eq!(evaluator.active(), Some(SourceId::Ctp(8769)));
    }

    #[test]
    fn cooldown_blocks_regular_migration_but_not_emergency() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let now = Instant::now();
        evaluator.commit(SourceId::Ctp(8769), "initial", false, 1);

        // 常规迁移处在冷却期：拒绝。
        assert_eq!(
            evaluator.can_switch(SourceId::Ctp(8770), now, false),
            Err(SwitchBlocked::Cooldown)
        );
        // 紧急逃生：允许。
        assert_eq!(evaluator.can_switch(SourceId::Ctp(8770), now, true), Ok(()));
        // 同源反复切回：即使紧急也受 emergency_cooldown 约束。
        assert_eq!(
            evaluator.can_switch(SourceId::Ctp(8769), now, true),
            Err(SwitchBlocked::EmergencyCooldown)
        );
    }

    #[test]
    fn emergency_switch_bypasses_cooldown_and_is_flagged() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        evaluator.commit(SourceId::Ctp(8769), "initial", false, 1);
        let candidates = eligible_candidates();
        let now = Instant::now();
        // 当前源断流：冷却期内也立即放行，并标记 emergency。
        evaluator.observe(&failed_coverage(), &candidates, true, now);
        let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
        assert_eq!(decision.switch_to, Some(SourceId::Ctp(8770)));
        assert!(decision.emergency);
        evaluator.commit(SourceId::Ctp(8770), "ctp_disconnected", true, 2);
        assert!(evaluator.history().back().unwrap().emergency);
        // bind 计入首个 epoch（1），两次提交后 epoch = 3。
        assert_eq!(evaluator.epoch(), 3);
    }

    #[test]
    fn legacy_bridge_is_never_a_switch_target() {
        let legacy = CtpMarketHealth {
            capability: Capability::Legacy,
            ..health(vec![])
        };
        let candidate = Candidate::from_health(SourceId::Ctp(8770), Some(&legacy), false, false);
        assert!(!candidate.eligible);
        assert_eq!(candidate.reason, "capability_legacy");

        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let candidates = vec![candidate];
        let now = Instant::now();
        let decision = evaluator.observe(&confirmed_failed_coverage(), &candidates, false, now);
        // 全部候选 legacy：保持现状 + 告警，不踢。
        assert_eq!(decision.switch_to, None);
        assert_eq!(evaluator.active(), Some(SourceId::Ctp(8769)));
        assert_eq!(decision.state, RouteState::AlertOnly);
    }

    #[test]
    fn recovery_returns_to_active() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let candidates = eligible_candidates();
        let now = Instant::now();
        evaluator.observe(&confirmed_failed_coverage(), &candidates, false, now);
        let decision = evaluator.observe(&healthy_coverage(), &candidates, false, now);
        assert_eq!(decision.state, RouteState::Active);
        assert_eq!(evaluator.failures(), 0);
    }

    #[test]
    fn abandoned_candidate_is_blacklisted_for_the_configured_window() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        let now = Instant::now();
        evaluator.abandon(SourceId::Ctp(8770), now);
        let candidates = eligible_candidates();
        // 没有生效源时状态机不介入。
        let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
        assert_eq!(decision.state, RouteState::Idle);
        assert!(evaluator.is_blacklisted(SourceId::Ctp(8770), now));

        evaluator.bind(Some(SourceId::Ctp(8769)));
        evaluator.observe(&failed_coverage(), &candidates, true, now);
        let decision = evaluator.observe(&failed_coverage(), &candidates, true, now);
        // 8770 被封禁 → 退到天勤兜底，并标记 emergency。
        assert_eq!(decision.state, RouteState::FallbackTianqin);
        assert_eq!(decision.shadow_target, Some(SourceId::Tianqin));
        assert_eq!(decision.switch_to, Some(SourceId::Tianqin));
        assert!(decision.emergency);
    }

    #[test]
    fn route_view_keeps_legacy_fields_for_the_frontend() {
        let evaluator = RouteEvaluator::new(base_cfg());
        let view = evaluator.view(
            &healthy_coverage(),
            &eligible_candidates(),
            &RouteDecision::idle(),
            "s1",
        );
        assert_eq!(view["source"], "");
        assert!(view["port"].is_null());
        assert_eq!(view["state"], "idle");
        assert_eq!(view["mode"], "observe");
        assert!(view["candidates"].is_array());
    }

    /// 当前生效源不能作为切换目标：否则"已降级"时会显示/提交"切到自己"。
    #[test]
    fn the_active_source_is_never_offered_as_a_switch_target() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let now = Instant::now();
        let candidates = vec![
            Candidate {
                source: SourceId::Ctp(8769),
                capability: Capability::Full,
                connected: true,
                logged_in: true,
                eligible: true,
                reason: String::new(),
                probe_coverage: None,
                probe: None,
            },
            Candidate {
                source: SourceId::Ctp(8770),
                capability: Capability::Full,
                connected: true,
                logged_in: true,
                eligible: true,
                reason: String::new(),
                probe_coverage: None,
                probe: None,
            },
        ];
        let decision = evaluator.observe(&confirmed_failed_coverage(), &candidates, false, now);
        assert_eq!(decision.shadow_target, Some(SourceId::Ctp(8770)));
        assert_eq!(decision.switch_to, Some(SourceId::Ctp(8770)));

        // 只有当前源可用时，不再"切到自己"，退到天勤兜底（若可用）。
        let only_self = vec![candidates[0].clone()];
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(SourceId::Ctp(8769)));
        let decision = evaluator.observe(&confirmed_failed_coverage(), &only_self, false, now);
        assert_ne!(decision.shadow_target, Some(SourceId::Ctp(8769)));
        assert_eq!(decision.state, RouteState::AlertOnly);
    }

    #[test]
    fn disabled_market_port_is_never_selected_or_forced() {
        let ports = vec![port(8766, "9999"), port(8769, "2071"), port(8770, "7090")];
        let mut cfg = auto_cfg();
        cfg.preferred_ports = vec![8766, 8769, 8770];
        cfg.disabled_ctp_market_ports = vec![8769];
        assert_eq!(ctp_port_order(&cfg, &ports, None), vec![8766, 8770]);

        cfg.forced_source = "ctp".into();
        cfg.forced_ctp_port = 8769;
        assert_eq!(
            select_source(&cfg, &ports, true, None),
            SourceSelection::Unavailable
        );
    }

    #[test]
    fn global_stall_requires_backup_sentinels_to_advance_twice() {
        let active = SourceId::Ctp(8766);
        let backup = SourceId::Ctp(8770);
        let now = Instant::now();
        let mut watch = RouteWatchState::default();
        watch.reset_for_active(Some(active), now);
        watch.last_active_progress = Some(now - Duration::from_secs(16));
        let expected = vec![expectation("RB2701", false, true)];
        let candidates = BTreeMap::from([(
            backup,
            BTreeMap::from([("RB2701".into(), TickVerdict::Valid)]),
        )]);
        let local = local_dt(2026, 12, 3, 10, 0);

        assert_eq!(
            watch.confirmed_fault(
                &base_cfg(),
                Some(active),
                &BTreeMap::new(),
                &candidates,
                &expected,
                &local,
                Some(Duration::from_secs(16)),
                now,
            ),
            None
        );
        assert_eq!(
            watch.confirmed_fault(
                &base_cfg(),
                Some(active),
                &BTreeMap::new(),
                &candidates,
                &expected,
                &local,
                Some(Duration::from_secs(18)),
                now + Duration::from_secs(2),
            ),
            Some("global_sequence_stalled_confirmed".into())
        );
    }

    #[test]
    fn key_contract_stall_requires_two_samples_with_newer_backup_quotes() {
        // The recorded 09:53 BU and 09:55 SR exchange timestamps on 2026-12-11.
        for (contract, active_port, backup_port, active_ts, backup_ts, should_switch) in [
            ("BU2701", 8770, 8766, 1796953985.0, 1796953984.5, false),
            ("BU2701", 8770, 8766, 1796953985.0, 1796953985.0, false),
            ("SR701", 8766, 8770, 1796954119.5, 1796954126.0, true),
        ] {
            let active = SourceId::Ctp(active_port);
            let backup = SourceId::Ctp(backup_port);
            let now = Instant::now();
            let local = local_dt(2026, 12, 11, 9, 53);
            let mut watch = RouteWatchState::default();
            let expected = [expectation(contract, true, false)];
            let active_verdicts = BTreeMap::from([(contract.into(), TickVerdict::Silent)]);
            let candidates = BTreeMap::from([(
                backup,
                BTreeMap::from([(contract.into(), TickVerdict::Valid)]),
            )]);
            watch
                .telemetry
                .entry(active)
                .or_default()
                .observe(&health(vec![instrument(
                    contract, 10, 10, active_ts, active_ts, 10.0,
                )]));
            for (round, ts) in [backup_ts - 0.5, backup_ts].into_iter().enumerate() {
                watch
                    .telemetry
                    .entry(backup)
                    .or_default()
                    .observe(&health(vec![instrument(
                        contract,
                        11 + round as u64,
                        11 + round as u64,
                        ts,
                        ts,
                        10.0,
                    )]));
                assert_eq!(
                    watch.confirmed_fault(
                        &base_cfg(),
                        Some(active),
                        &active_verdicts,
                        &candidates,
                        &expected,
                        &local,
                        None,
                        now + Duration::from_secs(2 * round as u64),
                    ),
                    (round == 1 && should_switch)
                        .then(|| format!("key_contract_stalled:{contract}"))
                );
            }
        }
    }

    #[test]
    fn same_tianqin_stream_can_return_after_ctp_and_stay_until_failback() {
        let route = RouteRuntime::new(None);
        let tq = SourceId::Tianqin;
        let ctp = SourceId::Ctp(8766);
        assert_eq!(route.commit_stream(tq, "same", None), Some(true));
        route.apply_sample(
            Some(tq),
            auto_cfg(),
            Coverage::unknown(),
            vec![],
            Instant::now(),
        );
        assert!(route.request_manual_switch(ctp, "manual"));
        assert_eq!(route.commit_stream(ctp, "ctp", route.attempt()), Some(true));
        route.lock().decision.switch_to = Some(tq);
        route.note_probe_result(
            tq,
            true,
            "fallback",
            true,
            serde_json::Value::Null,
            None,
            BTreeSet::new(),
            Instant::now(),
        );
        assert_eq!(route.pending_target(), Some(tq));
        assert_eq!(route.commit_stream(tq, "same", route.attempt()), Some(true));
        assert_eq!(route.auto_source(), Some(tq));
        assert_eq!(route.commit_stream(tq, "same", None), Some(false));
        let view = route.view();
        assert!(view["pending_target"].is_null());
        assert!(view["switch_target"].is_null());
        assert_eq!(view["source"], "tianqin");
        assert_eq!(view["stream_id"], "same");
        assert_eq!(view["epoch"], 3);
        assert_eq!(view["history"][2]["reason"], "fallback");
    }

    #[test]
    fn failed_manual_pin_falls_back_until_the_target_can_retry() {
        let route = RouteRuntime::new(None);
        let original = SourceId::Ctp(8766);
        route.commit_stream(original, "original", None);
        let mut cfg = auto_cfg();
        cfg.forced_source = "tianqin".into();
        route.queue_forced(route.forced_target(&cfg).unwrap());
        route.abandon_target(route.attempt().unwrap());
        assert_eq!(route.forced_target(&cfg), Some(original));
        route.clear_blacklist(SourceId::Tianqin);
        route.queue_forced(route.forced_target(&cfg).unwrap());
        assert_eq!(route.pending_target(), Some(SourceId::Tianqin));
    }

    #[test]
    fn expired_switch_releases_queue_and_rejects_late_commit_for_both_sources() {
        for target in [SourceId::Tianqin, SourceId::Ctp(8770)] {
            let route = RouteRuntime::new(None);
            let original = SourceId::Ctp(8766);
            route.commit_stream(original, "original", None);
            route.request_manual_switch(target, "manual");
            let attempt = route.attempt().unwrap();
            route.lock().expire(attempt.deadline);
            assert_eq!(route.pending_target(), None);
            assert!(route.is_blacklisted(target));
            assert_eq!(route.commit_stream(target, "late", Some(attempt)), None);
            assert_eq!(route.active(), Some(original));
            assert_eq!(route.view()["stream_id"], "original");
            assert_eq!(route.view()["reason"], "commit_timeout");
            assert!(route.request_manual_switch(target, "retry"));
            let retry = route.attempt();
            route.abandon_target(attempt);
            assert_eq!(route.commit_stream(target, "late", Some(attempt)), None);
            assert_eq!(route.commit_stream(original, "old", None), None);
            assert_eq!(route.attempt(), retry);
            assert_eq!(route.commit_stream(target, "retry", retry), Some(true));
        }
    }

    /// 手动切换：绕过冷却/封禁排队目标，提交后 route history 记为 manual。
    #[test]
    fn manual_switch_queues_target_and_commits_with_manual_reason() {
        let runtime = RouteRuntime::new(None);
        assert_eq!(
            runtime.commit_stream(SourceId::Ctp(8769), "stream-a", None),
            Some(true)
        );
        assert!(runtime.request_manual_switch(SourceId::Ctp(8770), "manual"));
        assert_eq!(runtime.pending_target(), Some(SourceId::Ctp(8770)));

        // 目标成为新生效源后，pending 清空，history 记 manual。
        assert_eq!(
            runtime.commit_stream(SourceId::Ctp(8770), "stream-b", runtime.attempt()),
            Some(true)
        );
        assert_eq!(runtime.pending_target(), None);
        assert_eq!(runtime.active(), Some(SourceId::Ctp(8770)));
        let view = runtime.view();
        assert_eq!(view["history"][0]["reason"], "source_reconnect");
        assert_eq!(view["history"][1]["reason"], "manual");
        assert_eq!(view["history"][1]["to"], "ctp:8770");
        assert_eq!(view["epoch"], 2);

        // 已经是当前源：不再排队。
        assert!(!runtime.request_manual_switch(SourceId::Ctp(8770), "manual"));
        assert_eq!(runtime.pending_target(), None);
    }

    /// 开盘就绪检查只在"连续竞价开盘后 5–59 秒"触发：
    /// 20:59 撮合期不检查（本来就没 tick），21:00:05 之后才算真异常。
    #[test]
    fn open_check_window_covers_the_first_minute_after_the_open_only() {
        let at = |h, m, sec| Local.with_ymd_and_hms(2026, 12, 8, h, m, sec).unwrap();
        // 集合竞价撮合期：不检查
        assert!(open_check_window(&at(20, 59, 5)).is_none());
        assert!(open_check_window(&at(20, 59, 58)).is_none());
        // 开盘前最后一秒与开盘瞬间：还没到检查点
        assert!(open_check_window(&at(21, 0, 0)).is_none());
        assert!(open_check_window(&at(21, 0, 4)).is_none());
        // 开盘 5 秒后：检查，并给出以开盘时刻为基准的 epoch
        let (session, open_ts) = open_check_window(&at(21, 0, 5)).unwrap();
        assert_eq!(session, "night");
        assert_eq!(open_ts, at(21, 0, 0).timestamp() as f64);
        assert!(open_check_window(&at(21, 0, 59)).is_some());
        // 过了第一分钟：不再重复检查
        assert!(open_check_window(&at(21, 1, 5)).is_none());
        // 日盘同一规则
        assert_eq!(
            open_check_window(&at(9, 0, 6)).map(|row| row.0),
            Some("day")
        );
        assert!(open_check_window(&at(9, 30, 0)).is_none());
    }

    /// R1 必须有备源反证：没有反证时只告警，不判故障（否则冷门合约连环切源）。
    #[test]
    fn open_tick_missing_needs_a_backup_and_does_not_flip_when_roles_change() {
        let local = Local.with_ymd_and_hms(2026, 12, 11, 9, 0, 5).unwrap();
        let open_ts = local.timestamp() as f64 - 5.0;
        let expected = vec![expectation("BU2701", true, true)];
        let first = SourceId::Ctp(8766);
        let second = SourceId::Ctp(8770);
        let preopen = health(vec![instrument(
            "BU2701",
            4,
            102,
            open_ts - 57.4685,
            open_ts - 60.0,
            10.0,
        )]);
        let mut ports = BTreeMap::from([(8766, preopen.clone()), (8770, preopen.clone())]);
        let mut open = OpenQuotes::default();
        open.observe(open_ts, &ports);
        assert_eq!(
            open_tick_missing_fault(
                &expected,
                Some(first),
                &open,
                &[(second, ports.get(&8770))],
                open_ts,
                &local,
            ),
            None
        );

        ports.insert(
            8770,
            health(vec![instrument(
                "BU2701",
                14,
                82,
                open_ts + 5.5766,
                open_ts + 5.5,
                10.0,
            )]),
        );
        open.observe(open_ts, &ports);
        assert_eq!(
            open_tick_missing_fault(
                &expected,
                Some(first),
                &open,
                &[(second, ports.get(&8770))],
                open_ts,
                &local,
            ),
            Some("open_tick_missing:BU2701".into())
        );

        // The new active stream already proved its first tick, even when
        // the next sample has no progress or returns an out-of-order book.
        ports.get_mut(&8770).unwrap().instruments.clear();
        ports.insert(
            8766,
            health(vec![instrument(
                "BU2701",
                5,
                109,
                open_ts + 6.2,
                open_ts + 6.0,
                10.0,
            )]),
        );
        open.observe(open_ts, &ports);
        assert_eq!(
            open_tick_missing_fault(
                &expected,
                Some(second),
                &open,
                &[(first, ports.get(&8766))],
                open_ts,
                &local,
            ),
            None
        );
        ports.get_mut(&8770).unwrap().stream_id = "restarted".into();
        open.observe(open_ts, &ports);
        assert!(!open.contains(second, "BU2701"));
        open.observe(open_ts + 500.0, &ports);
        assert!(!open.contains(first, "BU2701"));
    }

    #[test]
    fn contract_fault_selects_only_a_witness_and_whole_source_down_can_still_fail_over() {
        let now = Instant::now();
        let active = SourceId::Ctp(8766);
        let preferred = SourceId::Ctp(8770);
        let witness = SourceId::Ctp(8768);
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        evaluator.bind(Some(active));
        let candidate =
            |source| Candidate::from_health(source, Some(&health(vec![])), false, false);
        let candidates = [candidate(preferred), candidate(witness)];
        let mut coverage = Coverage {
            confirmed_fault: Some("open_tick_missing:PB2701".into()),
            contract_witnesses: BTreeSet::from([witness]),
            ..Coverage::default()
        };
        assert_eq!(
            evaluator
                .observe(&coverage, &candidates, false, now)
                .switch_to,
            Some(witness)
        );
        coverage.contract_witnesses.clear();
        assert_eq!(
            evaluator
                .observe(&coverage, &candidates, false, now)
                .switch_to,
            None
        );
        let mut decision = RouteDecision::idle();
        for _ in 0..auto_cfg().fail_threshold() {
            decision = evaluator.observe(&coverage, &candidates, true, now);
        }
        assert_eq!(decision.switch_to, Some(preferred));
        assert_eq!(decision.reason, "current_source_down");
    }

    #[test]
    fn fault_log_reports_the_actual_eligible_witnesses() {
        let current = SourceId::Ctp(8770);
        let candidate = SourceId::Ctp(8766);
        let witness = SourceId::Ctp(8767);
        let health_by_port = BTreeMap::from([
            (
                8770,
                health(vec![instrument("PB2701", 12, 50, 1_012.2, 1_012.0, 10.0)]),
            ),
            (8766, health(vec![])),
            (
                8767,
                health(vec![instrument("PB2701", 10, 20, 1_011.2, 1_011.0, 10.0)]),
            ),
        ]);
        let candidates = [current, candidate, witness].map(|source| {
            Candidate::from_health(
                source,
                health_by_port.get(&source.ctp_port().unwrap()),
                false,
                false,
            )
        });
        let verdicts = [current, witness]
            .into_iter()
            .map(|source| {
                (
                    source,
                    BTreeMap::from([("PB2701".into(), TickVerdict::Silent)]),
                )
            })
            .collect();

        let samples = contract_fault_samples(
            "PB2701",
            &BTreeSet::from([witness]),
            Some(current),
            &candidates,
            &health_by_port,
            &verdicts,
        );
        assert_eq!(samples[0]["verdict"], "silent");
        assert_eq!(samples[0]["tick"]["last_exchange_ts"], 1_012.0);
        assert_eq!(samples[0]["provides_evidence"], false);
        assert_eq!(samples[1]["port"], 8766);
        assert!(samples[1]["tick"].is_null());
        assert_eq!(samples[1]["provides_evidence"], false);
        assert_eq!(samples[2]["port"], 8767);
        assert_eq!(samples[2]["verdict"], "silent");
        assert_eq!(samples[2]["provides_evidence"], true);

        let samples = contract_fault_samples(
            "PB2701",
            &BTreeSet::new(),
            Some(current),
            &candidates,
            &health_by_port,
            &verdicts,
        );
        assert_eq!(samples[2]["provides_evidence"], false);
    }

    /// 故障窗口比告警窗口长：开盘 3 分钟内都判，之后不再判。
    #[test]
    fn open_fault_window_covers_three_minutes_but_the_alert_window_does_not() {
        let at = |sec: u32| {
            Local
                .with_ymd_and_hms(2026, 12, 8, 21, 0, sec.min(59))
                .unwrap()
        };
        assert!(open_fault_window(&at(4)).is_none());
        assert!(open_fault_window(&at(5)).is_some());
        assert!(open_fault_window(&at(59)).is_some());
        let later = Local.with_ymd_and_hms(2026, 12, 8, 21, 2, 59).unwrap();
        assert!(open_fault_window(&later).is_some());
        let too_late = Local.with_ymd_and_hms(2026, 12, 8, 21, 3, 1).unwrap();
        assert!(open_fault_window(&too_late).is_none());
        // 告警窗口仍然只有开盘后的第一分钟
        assert!(open_check_window(&later).is_none());
    }

    /// 预检：key 合约只到 Weak 也能通过，哨兵才是源级硬门槛。
    #[test]
    fn probe_lets_key_contracts_be_weak_while_the_sentinel_decides() {
        let expected = vec![
            expectation("FU2701", true, false),
            expectation("RB2701", false, true),
        ];
        let before = health(vec![
            instrument("FU2701", 10, 10, 1_000.0, 1_000.0, 10.0),
            instrument("RB2701", 10, 10, 1_000.0, 1_000.0, 10.0),
        ]);
        let mut tracker = ProbeTracker::new(&expected, Some(&before), 180.0);
        tracker.observe(
            &health(vec![
                instrument("FU2701", 10, 10, 1_000.0, 1_000.0, 10.0),
                instrument("RB2701", 12, 12, 1_001.0, 1_001.0, 10.0),
            ]),
            1_001.0,
        );
        assert!(tracker.passed());
        assert!(!tracker.verified_contract("FU2701", 1_001.0));
        let after = health(vec![
            // key：只前进 1 条 → Weak
            instrument("FU2701", 11, 11, 1_001.0, 1_001.0, 10.0),
            // 哨兵：前进 2 条 → Strong
            instrument("RB2701", 12, 12, 1_001.0, 1_001.0, 10.0),
        ]);
        tracker.observe(&after, 1_001.0);
        assert!(tracker.passed(), "哨兵强合格即可切换，不该被冷合约否掉");
        assert!(tracker.verified_contract("FU2701", 1_001.0));
        assert!(!tracker.verified_contract("FU2701", 1_020.0));
        assert_eq!(
            tracker.weak_contracts(),
            ["FU2701".to_string()].into_iter().collect::<BTreeSet<_>>()
        );
    }

    /// 只有源级（哨兵）证据失败才判预检不合格。
    #[test]
    fn probe_fails_only_when_the_sentinel_has_no_evidence() {
        let expected = vec![
            expectation("FU2701", true, false),
            expectation("RB2701", false, true),
        ];
        let before = health(vec![
            instrument("FU2701", 10, 10, 1_000.0, 1_000.0, 10.0),
            instrument("RB2701", 10, 10, 1_000.0, 1_000.0, 10.0),
        ]);
        let mut tracker = ProbeTracker::new(&expected, Some(&before), 180.0);
        // 两个都没前进：哨兵 Fail、key Weak → 不通过
        let after = health(vec![
            instrument("FU2701", 10, 10, 1_000.0, 1_000.0, 10.0),
            instrument("RB2701", 10, 10, 1_000.0, 1_000.0, 10.0),
        ]);
        tracker.observe(&after, 1_000.0);
        assert!(!tracker.passed());
    }

    /// 封禁可以提前解除：不必等满 blacklist_secs。
    #[test]
    fn blacklisted_port_can_be_released_early() {
        let mut evaluator = RouteEvaluator::new(auto_cfg());
        let now = Instant::now();
        evaluator.abandon(SourceId::Ctp(8770), now);
        assert!(evaluator.is_blacklisted(SourceId::Ctp(8770), now));
        evaluator.clear_blacklist(SourceId::Ctp(8770));
        assert!(!evaluator.is_blacklisted(SourceId::Ctp(8770), now));
    }

    /// 被禁用 / 被封禁的端口不能给主源定罪：它们连着、也收到了开盘 tick，
    /// 但本来就不允许被切过去。拿它们当反证会把路由推向天勤或 AlertOnly。
    #[test]
    fn r1_backup_evidence_must_come_from_an_eligible_port() {
        let local = Local.with_ymd_and_hms(2026, 12, 8, 21, 0, 30).unwrap();
        let open_ts = Local
            .with_ymd_and_hms(2026, 12, 8, 21, 0, 0)
            .unwrap()
            .timestamp() as f64;
        let expected = vec![expectation("FU2701", true, true)];
        let active = Some(SourceId::Ctp(8766));

        let stale_health = health(vec![instrument(
            "FU2701",
            30,
            30,
            1_000.0,
            open_ts - 54.0,
            10.0,
        )]);
        let fresh_health = health(vec![instrument(
            "FU2701",
            31,
            31,
            open_ts + 1.2,
            open_ts + 1.0,
            10.0,
        )]);
        let mut by_port = BTreeMap::new();
        by_port.insert(8766u16, stale_health.clone());
        by_port.insert(8769u16, fresh_health.clone());
        by_port.insert(8770u16, fresh_health.clone());

        let mut open = OpenQuotes::default();
        open.observe(open_ts, &by_port);

        // 8769 被配置禁用、8770 处于封禁期：都连着且收到开盘 tick，但都不是合格备选。
        let candidates = vec![
            Candidate::from_health(SourceId::Ctp(8766), Some(&stale_health), false, false),
            Candidate::from_health(SourceId::Ctp(8769), Some(&fresh_health), false, true),
            Candidate::from_health(SourceId::Ctp(8770), Some(&fresh_health), true, false),
        ];
        assert!(
            backup_candidates(&candidates, &by_port, active).is_empty(),
            "不合格端口不得进入反证集合"
        );
        assert_eq!(
            open_tick_missing_fault(
                &expected,
                active,
                &open,
                &backup_candidates(&candidates, &by_port, active),
                open_ts,
                &local
            ),
            None,
            "只有不合格端口有开盘 tick 时，不能判主源故障"
        );

        // 8770 解封后，同一份数据才构成反证。
        let candidates = vec![
            Candidate::from_health(SourceId::Ctp(8766), Some(&stale_health), false, false),
            Candidate::from_health(SourceId::Ctp(8769), Some(&fresh_health), false, true),
            Candidate::from_health(SourceId::Ctp(8770), Some(&fresh_health), false, false),
        ];
        let backups = backup_candidates(&candidates, &by_port, active);
        assert_eq!(backups.len(), 1, "只应剩 8770");
        assert_eq!(backups[0].0, SourceId::Ctp(8770));
        assert_eq!(
            open_tick_missing_fault(&expected, active, &open, &backups, open_ts, &local),
            Some("open_tick_missing:FU2701".into())
        );
    }
}
