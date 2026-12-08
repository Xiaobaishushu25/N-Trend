use serde::{Deserialize, Serialize};

pub const EXECUTION_QUOTE_MAX_AGE_SECONDS: i64 = 15;

pub fn is_actual_futures_contract(code: &str) -> bool {
    let prefix = code.bytes().take_while(u8::is_ascii_alphabetic).count();
    prefix > 0
        && matches!(code.len() - prefix, 3 | 4)
        && code.as_bytes()[prefix..].iter().all(u8::is_ascii_digit)
}

pub(super) fn max_entry_price_deviation(risk: f64, tick: f64) -> f64 {
    (risk * 0.2).max(2.0 * tick)
}

/// Entry limit and the market dislocation at which the entry is abandoned.
///
/// The submitted limit is the tightest of three prices: the touch plus the
/// configured entry offset, the configured chase cap relative to the planned
/// entry, and the risk-based 0.2R guard. `chase_ticks == 0` is a real setting
/// meaning "no extra cap": it collapses onto the 0.2R guard rather than being a
/// deprecated branch, so legacy conditions keep their previous behaviour.
pub(super) fn entry_price_limits(
    entry: f64,
    risk: f64,
    tick: f64,
    buy: bool,
    opposite: f64,
    offset_ticks: u32,
    chase_ticks: u32,
) -> (f64, f64) {
    let sign = if buy { 1.0 } else { -1.0 };
    let risk_guard = max_entry_price_deviation(risk, tick);
    let cap = if chase_ticks == 0 {
        risk_guard
    } else {
        (chase_ticks as f64 * tick).min(risk_guard)
    };
    let give_up = entry + sign * risk_guard;
    let ceiling = entry + sign * cap;
    let touch = opposite + sign * offset_ticks as f64 * tick;
    let limit = if buy {
        touch.min(ceiling)
    } else {
        touch.max(ceiling)
    };
    let limit = if tick.is_finite() && tick > 0.0 {
        // Never round through the ceiling: buys floor, sells ceil.
        if buy {
            (limit / tick).floor() * tick
        } else {
            (limit / tick).ceil() * tick
        }
    } else {
        limit
    };
    (limit, give_up)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionQuote {
    pub instrument_id: String,
    pub exchange_id: String,
    pub underlying_symbol: String,
    pub last: f64,
    pub bid: f64,
    pub ask: f64,
    pub tick: f64,
    pub lower: f64,
    pub upper: f64,
    pub timestamp: i64,
}

/// Receipt time at the execution feed, before an instance queues this tick.
#[derive(Debug, Clone)]
pub struct ReceivedExecutionQuote {
    pub symbol: String,
    pub quote: ExecutionQuote,
    pub received_at: i64,
}

impl ExecutionQuote {
    pub fn valid(&self) -> bool {
        self.valid_at(chrono::Utc::now().timestamp())
    }

    pub fn valid_at(&self, now: i64) -> bool {
        now.checked_sub(self.timestamp)
            .is_some_and(|age| (0..=EXECUTION_QUOTE_MAX_AGE_SECONDS).contains(&age))
            && self.book_sane()
    }

    /// 盘口本身是否可定价（不含新鲜度）。
    ///
    /// 保护性平仓允许用"过期但结构完好"的盘口：止损不能因为单一源断流就
    /// 完全失去报价能力（2026-12-08 夜盘就是这样整段静默的）。
    /// 新鲜度判定仍由 `valid_at` 负责，两者刻意分开，避免放宽时效性。
    pub fn book_sane(&self) -> bool {
        self.last.is_finite()
            && self.last > 0.0
            && self.tick.is_finite()
            && self.tick > 0.0
            && self.lower.is_finite()
            && self.upper.is_finite()
            && self.lower > 0.0
            && self.upper >= self.lower
            && self.upper < 1e100
            && self.last >= self.lower
            && self.last <= self.upper
            && is_actual_futures_contract(&self.instrument_id)
            && !self.exchange_id.is_empty()
    }

    pub fn order_price(
        &self,
        buy: bool,
        reference: f64,
        ticks: u32,
        max_ticks: u32,
    ) -> Option<f64> {
        self.order_price_at(
            buy,
            reference,
            ticks,
            max_ticks,
            chrono::Utc::now().timestamp(),
        )
    }

    pub fn order_price_at(
        &self,
        buy: bool,
        reference: f64,
        ticks: u32,
        max_ticks: u32,
        now: i64,
    ) -> Option<f64> {
        self.order_price_at_allow_stale(buy, reference, ticks, max_ticks, now, false)
    }

    /// `allow_stale` 只放宽新鲜度，不放松盘口结构校验。
    ///
    /// 仅用于平仓路径：撤单改价曾因 `valid_at` 恒为假而永不触发，导致
    /// 盘口失效期间连"按最后有效价重报"都做不到。
    pub fn order_price_at_allow_stale(
        &self,
        buy: bool,
        reference: f64,
        ticks: u32,
        max_ticks: u32,
        now: i64,
        allow_stale: bool,
    ) -> Option<f64> {
        if !self.book_sane() || (!allow_stale && !self.valid_at(now)) {
            return None;
        }
        let opposite = if buy { self.ask } else { self.bid };
        let base = if opposite.is_finite() && opposite >= self.lower && opposite <= self.upper {
            opposite
        } else if buy {
            self.upper
        } else {
            self.lower
        };
        let price = base
            + if buy {
                ticks as f64 * self.tick
            } else {
                -(ticks as f64) * self.tick
            };
        let price = if max_ticks == 0 {
            price
        } else if buy {
            price.min(reference + max_ticks as f64 * self.tick)
        } else {
            price.max(reference - max_ticks as f64 * self.tick)
        };
        Some(((price / self.tick).round() * self.tick).clamp(self.lower, self.upper))
    }

    /// 保护性平仓价：买用涨停、卖用跌停。
    ///
    /// 限价单会按当前最优对手价撮合，只有封板时才会真的按停板价成交，
    /// 所以这是"保证成交"而不是"一定会吃到停板"。不校验新鲜度，只校验盘口结构。
    pub fn protective_price(&self, buy: bool) -> Option<f64> {
        if !self.book_sane() {
            return None;
        }
        Some(if buy { self.upper } else { self.lower })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionMode {
    /// 仅监控/模拟：不向柜台发送任何真实开平仓委托
    #[serde(
        alias = "dry_run",
        alias = "DryRun",
        alias = "MonitorOnly",
        alias = "monitor_only"
    )]
    MonitorOnly,
    /// 半自动：触发突破时弹窗提示，待人工确认后才报单；成交后平仓全自动
    #[serde(alias = "semi_auto", alias = "SemiAuto")]
    SemiAuto,
    /// 全自动：触发后严格按交易规则无人值守全自动报单开平仓
    #[serde(alias = "full_auto", alias = "FullAuto")]
    FullAuto,
}

impl Default for ExecutionMode {
    fn default() -> Self {
        Self::SemiAuto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraderHealth {
    pub service: String,
    pub healthy: bool,
    pub pid: Option<u32>,
    pub uptime: f64,
    pub connected: bool,
    pub authenticated: bool,
    pub logged_in: bool,
    pub ready: bool,
    pub trading_day: Option<String>,
    pub broker_id: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TraderAccount {
    pub balance: f64,
    pub available: f64,
    pub curr_margin: f64,
    pub close_profit: f64,
    pub position_profit: f64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraderPosition {
    pub instrument_id: String,
    pub direction: String, // "buy" or "sell"
    pub position: i32,
    pub yd_position: i32,
    pub today_position: i32,
    pub open_cost: f64,
    pub position_profit: f64,
    pub margin: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderInsertRequest {
    pub instrument_id: String,
    pub direction: String, // "buy" or "sell"
    #[serde(default = "default_offset")]
    pub offset: String, // "open", "close", "close_today", "auto"
    pub price: f64,
    pub volume: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_ref: Option<String>,
}

fn default_offset() -> String {
    "auto".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderInsertResponse {
    pub success: bool,
    #[serde(default)]
    pub order_ref: String,
    pub msg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmissionJournalRecord {
    pub found: bool,
    pub covered: bool,
    #[serde(default)]
    pub predates_journal: bool,
    pub result: Option<OrderInsertResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmissionJournalResponse {
    pub journal_count: usize,
    pub min_order_ref: Option<String>,
    pub max_order_ref: Option<String>,
    pub records: std::collections::HashMap<String, SubmissionJournalRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderCancelRequest {
    pub order_ref: String,
    pub instrument_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderCancelResponse {
    pub success: bool,
    pub msg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraderOrderRecord {
    pub order_ref: String,
    pub instrument_id: String,
    pub exchange_id: String,
    pub direction: String,
    pub offset: String,
    pub limit_price: f64,
    pub volume_total_original: i32,
    pub volume_traded: i32,
    pub volume_total: i32,
    pub status: String, // "all_traded", "queueing", "canceled", "part_traded"
    pub status_msg: String,
    pub insert_time: String,
    pub update_time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraderTradeRecord {
    pub trade_id: String,
    pub order_ref: String,
    pub instrument_id: String,
    pub exchange_id: String,
    pub direction: String,
    pub offset: String,
    pub price: f64,
    pub volume: i32,
    pub trade_time: String,
    pub trade_date: String,
    #[serde(default)]
    pub trading_day: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEvent {
    pub id: u64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub data: serde_json::Value,
    pub ts: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatesResponse {
    pub events: Vec<UpdateEvent>,
    pub last_id: u64,
}

#[cfg(test)]
mod price_limit_tests {
    use super::entry_price_limits;

    #[test]
    fn entry_limit_uses_touch_offset_chase_cap_and_risk_guard() {
        // entry 3363, risk 20.785 → 0.2R = 4.157 (rounded prices are tick based)
        let (limit, give_up) = entry_price_limits(3363., 20.785, 1., true, 3364., 0, 2);
        assert_eq!(limit, 3364.); // touch entry+1, cap entry+2 → touch wins
        assert!((give_up - 3367.157).abs() < 1e-9);

        let (limit, _) = entry_price_limits(3363., 20.785, 1., true, 3364., 1, 2);
        assert_eq!(limit, 3365.); // touch entry+2 equals the cap

        let (limit, _) = entry_price_limits(3363., 20.785, 1., true, 3366., 0, 2);
        assert_eq!(limit, 3365.); // market gapped, cap binds

        let (limit, _) = entry_price_limits(3363., 20.785, 1., true, 3364., 1, 1);
        assert_eq!(limit, 3364.); // one-tick cap absorbs the one-tick offset

        let (limit, _) = entry_price_limits(3363., 20.785, 1., true, 3364., 1, 0);
        assert_eq!(limit, 3365.); // no cap: only the 0.2R guard applies

        let (limit, _) = entry_price_limits(3363., 20.785, 1., true, 3364., 10, 20);
        assert_eq!(limit, 3367.); // still limited by the risk guard
    }

    #[test]
    fn short_entry_mirrors_the_same_bounds() {
        let (limit, give_up) = entry_price_limits(3363., 20.785, 1., false, 3362., 0, 2);
        assert_eq!(limit, 3362.);
        assert!((give_up - 3358.843).abs() < 1e-9);

        let (limit, _) = entry_price_limits(3363., 20.785, 1., false, 3362., 1, 2);
        assert_eq!(limit, 3361.);

        let (limit, _) = entry_price_limits(3363., 20.785, 1., false, 3360., 0, 2);
        assert_eq!(limit, 3361.);
    }
}
