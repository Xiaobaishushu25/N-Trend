//! Frozen P2 decisions on the common multi-account executor.
//! Live book execution is versioned separately from research-v5 OHLC replay.
use super::{
    model::max_entry_price_deviation, shadow_market::is_trading_instant, strategy::*,
    ConditionState, ManagedPosition,
};
use crate::{
    analyze::outcome::{NO_FOLLOW_BAR, NO_FOLLOW_MFE_R, TIME_HORIZON_BARS},
    fetch::kline::Kline,
    session::{NightSessionType, SessionCalendar},
};
use anyhow::{ensure, Context, Result};
use chrono::{Datelike, Duration, FixedOffset, NaiveDateTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub const P2: &str = "n_p2";
pub const CODE_VERSION: &str = "1";
pub const CODE_VERSION_2: &str = "2";
pub const CODE_VERSION_3: &str = "3";
pub const EXECUTION_VERSION: &str = "candidate-book-v1";
pub const ONE_LOT: &str = "candidate_one_lot_v1";

mod contract_guard;
pub mod p3;
pub mod p4;

fn shanghai() -> FixedOffset {
    FixedOffset::east_opt(28800).unwrap()
}
pub fn parse_time(s: &str) -> Result<i64> {
    let text = if s.len() == 17 && s.as_bytes().get(8) == Some(&b' ') {
        NaiveDateTime::parse_from_str(s, "%Y%m%d %H:%M:%S")?
    } else {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")?
    };
    Ok(shanghai()
        .from_local_datetime(&text)
        .single()
        .context("invalid Shanghai timestamp")?
        .timestamp())
}
pub(super) fn local(ts: i64) -> chrono::DateTime<FixedOffset> {
    chrono::DateTime::from_timestamp(ts, 0)
        .unwrap()
        .with_timezone(&shanghai())
}
pub(crate) fn label(ts: i64) -> String {
    local(ts).format("%Y-%m-%d %H:%M:%S").to_string()
}
/// Correct midnight bucket: 00:00 remains the preceding interval's endpoint.
fn bucket(ts: i64) -> String {
    let dt = local(ts);
    let secs = dt.num_seconds_from_midnight() as i64;
    label(ts - secs + ((secs + 899) / 900) * 900)
}

fn observation_bucket(ts: i64, instrument: &str) -> String {
    let dt = local(ts);
    if dt.second() == 0 && dt.minute() % 15 == 0 {
        let session = SessionCalendar::get(instrument);
        if session.is_in_trading_time_naive(&dt.naive_local())
            && !session.is_in_trading_time_naive(&(dt - Duration::minutes(1)).naive_local())
        {
            // The reopening quote belongs to the first interval after the break.
            return bucket(ts + 1);
        }
    }
    bucket(ts)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FeeRule {
    pub fixed_yuan_per_lot: f64,
    pub notional_rate: f64,
}
impl FeeRule {
    fn charge(&self, price: f64, mult: f64) -> f64 {
        self.fixed_yuan_per_lot + self.notional_rate * price * mult
    }
    fn valid(&self) -> bool {
        [self.fixed_yuan_per_lot, self.notional_rate]
            .iter()
            .all(|x| x.is_finite() && *x >= 0.)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Fees {
    pub open: Option<FeeRule>,
    pub close_today: Option<FeeRule>,
    pub close_yesterday: Option<FeeRule>,
    pub roundtrip_fixed_yuan_per_lot: Option<f64>,
}
impl Fees {
    pub(crate) fn bound(&self, fill: f64, close: f64, mult: f64) -> f64 {
        self.roundtrip_fixed_yuan_per_lot.unwrap_or_else(|| {
            self.open.as_ref().unwrap().charge(fill, mult)
                + self
                    .close_today
                    .as_ref()
                    .unwrap()
                    .charge(close, mult)
                    .max(self.close_yesterday.as_ref().unwrap().charge(close, mult))
        })
    }
    pub(in crate::trader) fn valid(&self) -> bool {
        [&self.open, &self.close_today, &self.close_yesterday]
            .iter()
            .all(|r| r.as_ref().is_none_or(FeeRule::valid))
            && self
                .roundtrip_fixed_yuan_per_lot
                .is_none_or(|x| x.is_finite() && x >= 0.)
            && (self.roundtrip_fixed_yuan_per_lot.is_some()
                || [&self.open, &self.close_today, &self.close_yesterday]
                    .iter()
                    .all(|r| r.is_some()))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeProfile {
    pub id: String,
    pub products: BTreeMap<String, Fees>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HolidayWindow {
    pub name: String,
    pub block_from: String,
    pub flat_at: String,
    pub last_close: String,
    pub reopen: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HolidayCalendar {
    pub id: String,
    pub coverage_start: String,
    pub coverage_end: String,
    pub windows: Vec<HolidayWindow>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Parameters {
    pub fees: FeeProfile,
    pub calendar: HolidayCalendar,
}
/// 费用表替换结果：只替换定义里的 `fees`，其它参数保持不变。
#[derive(Clone, Debug)]
pub struct FeeProfileReplacement {
    pub definition: StrategyDefinition,
    pub changed: bool,
    pub previous_fee_version: Option<String>,
    pub fee_version: String,
}

/// 仅替换策略定义中的费用表；没有冻结费用表的策略返回 `None`。
pub fn replace_fee_profile(
    definition: &StrategyDefinition,
    fees: &FeeProfile,
) -> Result<Option<FeeProfileReplacement>> {
    let Some(parameters) = definition.parameters.as_object() else {
        return Ok(None);
    };
    let Some(current) = parameters.get("fees") else {
        return Ok(None);
    };
    let previous_fee_version = current.get("id").and_then(Value::as_str).map(str::to_owned);
    let latest_value = serde_json::to_value(fees)?;
    let changed = current != &latest_value;
    let mut next = definition.clone();
    if changed {
        next.parameters
            .as_object_mut()
            .expect("parameters 已确认是对象")
            .insert("fees".into(), latest_value);
    }
    Ok(Some(FeeProfileReplacement {
        definition: next,
        changed,
        previous_fee_version,
        fee_version: fees.id.clone(),
    }))
}

/// 仅把策略定义中的费用表替换为当前编译进服务端的参考费用表，其它参数保持不变。
pub fn refresh_reference_fees(definition: &StrategyDefinition) -> Result<FeeProfileReplacement> {
    let latest = Parameters::reference_snapshot().fees;
    replace_fee_profile(definition, &latest)?
        .ok_or_else(|| anyhow::anyhow!("该策略未冻结费用表，仅 P2/P3/P4/B5 等候选策略支持刷新"))
}

/// 交易日历替换结果：只替换定义里的 `calendar`，其它参数保持不变。
#[derive(Clone, Debug)]
pub struct CalendarProfileReplacement {
    pub definition: StrategyDefinition,
    pub changed: bool,
    pub previous_calendar_version: Option<String>,
    pub calendar_version: String,
}

/// 交易日历替换判定。B5 固定使用冻结日历，必须显式拒绝或跳过。
#[derive(Clone, Debug)]
pub enum CalendarProfileOutcome {
    /// 策略未冻结 `calendar` 字段。
    Missing,
    /// 策略显式冻结日历，不跟随全局日历刷新（如 B5）。
    Frozen {
        current_version: Option<String>,
        reason: &'static str,
    },
    Replaced(CalendarProfileReplacement),
}

/// 校验节假日日历的版本号非空、覆盖区间有效且各窗口不重叠。
pub fn validate_holiday_calendar(calendar: &HolidayCalendar) -> Result<()> {
    ensure!(!calendar.id.is_empty(), "候选策略必须声明日历版本");
    let first = parse_time(&calendar.coverage_start)?;
    let last = parse_time(&calendar.coverage_end)?;
    ensure!(first < last, "日历覆盖区间无效");
    let mut end = first;
    for h in &calendar.windows {
        let (b, f, c, r) = (
            parse_time(&h.block_from)?,
            parse_time(&h.flat_at)?,
            parse_time(&h.last_close)?,
            parse_time(&h.reopen)?,
        );
        ensure!(
            end <= b && b <= f && f < c && c < r && r <= last,
            "长假窗口顺序或覆盖范围无效"
        );
        end = r;
    }
    Ok(())
}

/// 按策略规则派生目标日历。P3 使用 `p3-10m-` 前缀并将禁开/强平窗口提前 10 分钟。
pub fn derive_calendar_for_strategy(strategy_id: &str, base: &HolidayCalendar) -> HolidayCalendar {
    if strategy_id != p3::ID {
        return base.clone();
    }
    let mut calendar = base.clone();
    if !calendar.id.starts_with("p3-10m-") {
        calendar.id = format!("p3-10m-{}", calendar.id);
    }
    for window in &mut calendar.windows {
        if let Ok(close) = parse_time(&window.last_close) {
            let cutoff = label(close - 600);
            window.block_from = cutoff.clone();
            window.flat_at = cutoff;
        }
    }
    calendar
}

/// 仅替换策略定义中的交易日历，其它自定义参数（手数、预算、净RR等）保持不变。
/// B5 显式冻结旧日历，返回 `CalendarProfileOutcome::Frozen`。
pub fn replace_calendar_profile(
    definition: &StrategyDefinition,
    base_calendar: &HolidayCalendar,
) -> Result<CalendarProfileOutcome> {
    let Some(parameters) = definition.parameters.as_object() else {
        return Ok(CalendarProfileOutcome::Missing);
    };
    let Some(current) = parameters.get("calendar") else {
        return Ok(CalendarProfileOutcome::Missing);
    };
    let previous_calendar_version = current.get("id").and_then(Value::as_str).map(str::to_owned);
    if definition.strategy_id == super::b5::ID {
        return Ok(CalendarProfileOutcome::Frozen {
            current_version: previous_calendar_version,
            reason: "B5 策略固定使用冻结日历，不支持跟随全局日历刷新",
        });
    }
    let derived = derive_calendar_for_strategy(&definition.strategy_id, base_calendar);
    validate_holiday_calendar(&derived)?;
    let latest_value = serde_json::to_value(&derived)?;
    let changed = current != &latest_value;
    let mut next = definition.clone();
    if changed {
        next.parameters
            .as_object_mut()
            .expect("parameters 已确认是对象")
            .insert("calendar".into(), latest_value);
    }
    Ok(CalendarProfileOutcome::Replaced(
        CalendarProfileReplacement {
            definition: next,
            changed,
            previous_calendar_version,
            calendar_version: derived.id,
        },
    ))
}

impl Parameters {
    /// Explicit UI preset, never a silently fetched or mutable broker fee schedule.
    pub fn reference_snapshot() -> Self {
        Self {
            fees: serde_json::from_str(include_str!("candidates/reference-fees-20261201.json"))
                .unwrap(),
            calendar: serde_json::from_str(include_str!(
                "candidates/reference-holidays-2026-2027-v1.json"
            ))
            .unwrap(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.fees.id.is_empty() && !self.fees.products.is_empty(),
            "候选策略必须冻结费用版本与费率"
        );
        ensure!(
            self.fees.products.values().all(Fees::valid),
            "候选策略费率无效"
        );
        validate_holiday_calendar(&self.calendar)?;
        Ok(())
    }
    pub(crate) fn fee(&self, symbol: &str, instrument: &str) -> Option<&Fees> {
        self.fees
            .products
            .get(&instrument.to_uppercase())
            .or_else(|| {
                self.fees
                    .products
                    .get(&SessionCalendar::contract_prefix(symbol))
            })
    }
    pub(crate) fn block(&self, symbol: &str, now: i64) -> Option<&'static str> {
        if now < parse_time(&self.calendar.coverage_start).ok()?
            || now > parse_time(&self.calendar.coverage_end).ok()?
        {
            return Some("calendar_uncovered");
        }
        if self.calendar.windows.iter().any(|h| {
            now >= parse_time(&h.block_from).unwrap() && now < parse_time(&h.reopen).unwrap()
        }) {
            return Some("filtered_holiday_window");
        }
        self.weekend_windows(symbol, now, DEFAULT_WEEKEND_LEAD_SECONDS)
            .iter()
            .any(|(cut, reopen)| now >= *cut && now < *reopen)
            .then_some("filtered_weekend_window")
    }
    /// Once P2 has actually closed, its shadow no longer receives holding
    /// events. Reconstruct the original time and calendar limits at S1.
    pub(super) fn shadow_deadline(&self, instrument: &str, opened: i64) -> Option<i64> {
        let session = SessionCalendar::get(instrument);
        let first = parse_time(&observation_bucket(opened, instrument)).ok()?;
        let horizon = (first..=first + 35 * 86400)
            .step_by(900)
            .filter(|end| super::shadow_market::is_session_bar(&session, *end))
            .nth(TIME_HORIZON_BARS - 1);
        let holidays = self.calendar.windows.iter().filter_map(|window| {
            (opened < parse_time(&window.reopen).ok()?)
                .then(|| parse_time(&window.flat_at).ok())
                .flatten()
        });
        self.weekend_windows(instrument, opened + 7 * 86400, DEFAULT_WEEKEND_LEAD_SECONDS)
            .into_iter()
            .filter_map(|(cutoff, reopen)| (opened < reopen).then_some(cutoff))
            .chain(holidays)
            .chain(horizon)
            .min()
    }

    fn flat_reason(
        &self,
        symbol: &str,
        opened: i64,
        now: i64,
        weekend_exit_lead_seconds: i64,
    ) -> Option<&'static str> {
        if self.calendar.windows.iter().any(|h| {
            opened < parse_time(&h.reopen).unwrap() && now >= parse_time(&h.flat_at).unwrap()
        }) {
            return Some("pre_holiday");
        }
        self.weekend_windows(symbol, now, weekend_exit_lead_seconds)
            .iter()
            .any(|(cut, reopen)| opened < *reopen && now >= *cut)
            .then_some("pre_weekend")
    }

    /// Exchange wall-clock windows, selected from the bound contract rather than
    /// the broker's trading-day label (Friday night is often labelled Monday).
    /// Frozen holiday closures can remove the nominal Friday night session.
    pub(super) fn weekend_windows(
        &self,
        instrument: &str,
        now: i64,
        lead_seconds: i64,
    ) -> Vec<(i64, i64)> {
        weekend_sessions(instrument, now)
            .into_iter()
            .map(|(nominal_close, reopen)| {
                self.calendar
                    .windows
                    .iter()
                    .filter_map(|h| {
                        let close = parse_time(&h.last_close).ok()?;
                        let holiday_reopen = parse_time(&h.reopen).ok()?;
                        (close <= nominal_close && nominal_close < holiday_reopen).then_some((
                            close - DEFAULT_WEEKEND_LEAD_SECONDS,
                            holiday_reopen.max(reopen),
                        ))
                    })
                    .min_by_key(|(cut, _)| *cut)
                    .unwrap_or((nominal_close - lead_seconds, reopen))
            })
            .collect()
    }
}

/// Report coverage for the supplied frozen definition; never rewrite its calendar.
/// Three days' notice allows an operator to install a new, explicit revision.
pub fn calendar_health(definition: &StrategyDefinition, now: i64) -> Option<Value> {
    let calendar = definition.parameters.get("calendar")?;
    let first = calendar["coverage_start"]
        .as_str()
        .and_then(|s| parse_time(s).ok());
    let last = calendar["coverage_end"]
        .as_str()
        .and_then(|s| parse_time(s).ok());
    let remaining = last.map(|end| end.saturating_sub(now));
    let status = match (first, last) {
        (Some(start), Some(end)) if start < end && start <= now && now <= end => {
            if end - now <= 3 * 24 * 60 * 60 {
                "expiring"
            } else {
                "ok"
            }
        }
        (Some(start), Some(end)) if start < end => "uncovered",
        _ => "invalid",
    };
    Some(
        json!({"strategy_id":definition.strategy_id,"revision":definition.revision,
        "calendar_version":calendar["id"],"coverage_start":calendar["coverage_start"],
        "coverage_end":calendar["coverage_end"],"status":status,"remaining_seconds":remaining,
        "warning_lead_seconds":3*24*60*60}),
    )
}
const DEFAULT_WEEKEND_LEAD_SECONDS: i64 = 10 * 60;

/// Last and current weekly session close and reopening times.
fn weekend_sessions(instrument: &str, now: i64) -> Vec<(i64, i64)> {
    let today = local(now).date_naive();
    let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    let night = SessionCalendar::get(instrument).night_type;
    [-1, 0]
        .into_iter()
        .map(|weeks| {
            let friday = monday + Duration::days(4 + weeks * 7);
            let (day, hour, min) = match night {
                NightSessionType::None => (friday, 15, 0),
                NightSessionType::Close2300 => (friday, 23, 0),
                NightSessionType::Close2330 => (friday, 23, 30),
                NightSessionType::Close0100 => (friday + Duration::days(1), 1, 0),
                NightSessionType::Close0230 => (friday + Duration::days(1), 2, 30),
            };
            let close = shanghai()
                .from_local_datetime(&day.and_hms_opt(hour, min, 0).unwrap())
                .single()
                .unwrap()
                .timestamp();
            let reopen = shanghai()
                .from_local_datetime(&(friday + Duration::days(3)).and_hms_opt(9, 0, 0).unwrap())
                .single()
                .unwrap()
                .timestamp();
            (close, reopen)
        })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WarningContext {
    pub as_of: String,
    pub atr14: Option<f64>,
    pub complete: bool,
}
/// Build only complete triples from the prefix, with no future bucket or Wilder smoothing.
pub fn completed_bars(raw: &[Kline], cutoff: i64) -> Result<Vec<Kline>> {
    completed_bars_from(raw, cutoff, Some(""))
}

/// Some(start) includes that endpoint and all subsequent complete bars.
/// None keeps only the latest complete bar for an executor without a cursor.
/// Validate the entire prefix even if none of it will be dispatched.
pub(super) fn completed_bars_from(
    raw: &[Kline],
    cutoff: i64,
    start: Option<&str>,
) -> Result<Vec<Kline>> {
    let mut result = Vec::new();
    let (mut previous, mut penultimate) = (None, None);
    let mut latest = None;
    for (i, b) in raw.iter().enumerate() {
        let ts = parse_time(&b.datetime)?;
        ensure!(previous.is_none_or(|p| p < ts), "原始行情时间重复或乱序");
        let dt = local(ts);
        ensure!(
            dt.second() == 0 && dt.minute() % 5 == 0,
            "原始行情不是5分钟结束标签"
        );
        if ts > cutoff {
            break;
        }
        ensure!(
            [b.open, b.high, b.low, b.close]
                .iter()
                .all(|v| v.is_finite())
                && b.low <= b.open.min(b.close)
                && b.high >= b.open.max(b.close)
                && b.low <= b.high,
            "原始行情价格无效"
        );
        // Strictly ordered five-minute labels imply exactly three rows
        // in an end-labelled quarter iff the two preceding slots exist.
        // A midnight label closes the previous day just like any other end.
        if dt.minute() % 15 == 0
            && previous == Some(ts - 300)
            && penultimate == Some(ts - 600)
            && start.is_none_or(|first| b.datetime.as_str() >= first)
            && canonical_endpoint(&b.datetime, ts)
        {
            if start.is_some() {
                result.push(merge_complete_triple(&raw[i - 2..=i]));
            } else {
                latest = Some(i);
            }
        }
        penultimate = previous;
        previous = Some(ts);
    }
    if let Some(i) = latest {
        result.push(merge_complete_triple(&raw[i - 2..=i]));
    }
    Ok(result)
}

// parse_time already validated the instant. Check the exact zero-padded
// shape without allocating a formatted String on every completed quarter.
// Preserve the original comparison for compact or extended-year input.
fn canonical_endpoint(text: &str, ts: i64) -> bool {
    const SHAPE: &[u8] = b"0000-00-00 00:00:00";
    (text.len() == SHAPE.len()
        && text.bytes().zip(SHAPE).all(|(b, &mask)| {
            if mask == b'0' {
                b.is_ascii_digit()
            } else {
                b == mask
            }
        }))
        || text == label(ts)
}

fn merge_complete_triple(bs: &[Kline]) -> Kline {
    Kline {
        datetime: bs[2].datetime.clone(),
        open: bs[0].open,
        high: bs.iter().map(|b| b.high).fold(f64::NEG_INFINITY, f64::max),
        low: bs.iter().map(|b| b.low).fold(f64::INFINITY, f64::min),
        close: bs[2].close,
        volume: bs.iter().map(|b| b.volume).sum(),
        hold: bs[2].hold,
    }
}

pub fn warning_context(raw: &[Kline], warning_ts: &str) -> Result<Option<WarningContext>> {
    let bars = completed_bars(raw, parse_time(warning_ts)?)?;
    let mut tr = Vec::new();
    let mut close: Option<f64> = None;
    for b in &bars {
        tr.push(close.map_or(b.high - b.low, |c| {
            (b.high - b.low)
                .max((b.high - c).abs())
                .max((b.low - c).abs())
        }));
        close = Some(b.close);
    }
    Ok(bars.last().map(|b| WarningContext {
        complete: b.datetime == warning_ts,
        as_of: b.datetime.clone(),
        atr14: (tr.len() >= 14).then(|| tr[tr.len() - 14..].iter().sum::<f64>() / 14.),
    }))
}

pub const ATR_RATIO_FAST: usize = 20;
pub const ATR_RATIO_SLOW: usize = 60;

/// 预警K线之前（不含预警K线本身）的 15m ATR20/ATR60，口径与 2026-12-20 复核脚本一致。
/// 只使用预警K线之前已经收盘的 bar；历史不足 60 根时返回 None。
pub fn atr_ratio_before_warning(
    bars: &[crate::analyze::model::Bar],
    warning_ts: &str,
) -> Option<f64> {
    let warning = crate::analyze::model::DT::from_bar_ts(warning_ts)?;
    let end = bars.partition_point(|bar| bar.dt < warning);
    if end < ATR_RATIO_SLOW {
        return None;
    }
    let history = &bars[..end];
    let idx = end - 1;
    let fast = crate::analyze::indicators::atr_iter(history, ATR_RATIO_FAST).nth(idx)??;
    let slow = crate::analyze::indicators::atr_iter(history, ATR_RATIO_SLOW).nth(idx)??;
    (fast.is_finite() && fast > 0. && slow.is_finite() && slow > 0.).then_some(fast / slow)
}

/// 前一交易日的日线趋势快照。只使用预警日之前的完整交易日，供 P4 的强势延续判断使用。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DailyTrend {
    pub as_of: String,
    pub close: f64,
    pub ma20: f64,
    pub high20: f64,
    pub low20: f64,
}

pub fn daily_trend(raw: &[Kline], warning_ts: &str) -> Option<DailyTrend> {
    let cutoff = parse_time(warning_ts).ok()?;
    let warning_day = local(cutoff).date_naive();
    let mut by_day: BTreeMap<chrono::NaiveDate, (f64, f64, f64)> = BTreeMap::new();
    for b in raw {
        let t = parse_time(&b.datetime).ok()?;
        if t > cutoff {
            break;
        }
        let day = local(t).date_naive();
        let e = by_day.entry(day).or_insert((b.close, b.high, b.low));
        e.0 = b.close;
        e.1 = e.1.max(b.high);
        e.2 = e.2.min(b.low);
    }
    let prior: Vec<_> = by_day
        .iter()
        .filter(|(day, _)| **day < warning_day)
        .collect();
    if prior.len() < 20 {
        return None;
    }
    let window = &prior[prior.len() - 20..];
    let ma20 = window.iter().map(|(_, v)| v.0).sum::<f64>() / 20.;
    let high20 = window.iter().map(|(_, v)| v.1).fold(f64::MIN, f64::max);
    let low20 = window.iter().map(|(_, v)| v.2).fold(f64::MAX, f64::min);
    let (as_of, last) = prior.last()?;
    Some(DailyTrend {
        as_of: as_of.to_string(),
        close: last.0,
        ma20,
        high20,
        low20,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Snapshot {
    key: String,
    symbol: String,
    instrument: String,
    direction: Direction,
    warning_ts: String,
    available_at: i64,
    entry: f64,
    stop: f64,
    target: f64,
    risk: f64,
    tick: f64,
    multiplier: f64,
    score: f64,
    #[serde(default)]
    grade: String,
    #[serde(default)]
    s1_atr20: f64,
    atr14: f64,
    fees: Fees,
    fee_version: String,
    calendar_version: String,
}
impl Snapshot {
    fn sign(&self) -> f64 {
        if self.direction == Direction::Long {
            1.
        } else {
            -1.
        }
    }
    fn net_reward_loss(&self, fill: f64) -> (f64, f64) {
        let target = self.target - self.sign() * self.tick;
        let stop = self.stop - self.sign() * self.tick;
        let reward = (target - fill) * self.sign() * self.multiplier
            - self.fees.bound(fill, target, self.multiplier);
        let loss = (fill - stop) * self.sign() * self.multiplier
            + self.fees.bound(fill, stop, self.multiplier);
        (reward, loss)
    }
    fn net_space(&self, fill: f64, min_net_rr: f64) -> bool {
        let (reward, loss) = self.net_reward_loss(fill);
        reward.is_finite() && loss.is_finite() && loss > 0. && reward + 1e-7 >= min_net_rr * loss
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Clock {
    buckets: BTreeMap<String, f64>,
    #[serde(default)]
    no_follow_checked: bool,
    #[serde(default)]
    basis: Option<(f64, f64)>,
    #[serde(default)]
    session_open_buckets_corrected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_ak: Option<p4::AkDecision>,
}
impl Clock {
    fn correct_session_open_buckets(&mut self, instrument: &str) {
        if self.session_open_buckets_corrected {
            return;
        }
        for (end, mfe) in std::mem::take(&mut self.buckets) {
            let corrected = parse_time(&end).map_or(end, |ts| observation_bucket(ts, instrument));
            let current = self.buckets.entry(corrected).or_insert(0.0);
            *current = current.max(mfe);
        }
        self.session_open_buckets_corrected = true;
    }

    fn align_holding(&mut self, p: &ManagedPosition) {
        if let Some((fill, risk)) = self.basis {
            if fill != p.fill_price || risk != p.risk {
                let sign = if p.direction == "up" { 1. } else { -1. };
                for r in self.buckets.values_mut() {
                    *r = ((fill + sign * (*r) * risk - p.fill_price) * sign / p.risk).max(0.);
                }
            }
        }
        self.basis = Some((p.fill_price, p.risk));
    }
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    seen: BTreeSet<String>,
    decisions: BTreeMap<String, Value>,
    pending: BTreeMap<String, Clock>,
    holding: BTreeMap<String, Clock>,
}
impl State {
    fn record(&mut self, key: &str, reason: &str, values: Value) {
        self.seen.insert(key.into());
        self.decisions
            .insert(key.into(), json!({"reason":reason,"values":values}));
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ScoreRule {
    LegacyMin(f64),
    V3CleanMin(f64),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum NoFollowMode {
    Close,
    TightenStop { stop_r: f64 },
}

fn extract_v3_clean(p: &Value) -> Option<f64> {
    if let Some(v) = p["v3_clean"].as_f64().filter(|v| v.is_finite()) {
        return Some(v);
    }
    if let Some(v) = p["v3"]["v3_clean"].as_f64().filter(|v| v.is_finite()) {
        return Some(v);
    }
    p.get("quality")
        .and_then(|q| {
            serde_json::from_value::<n_protocol::quality::SignalQualityDto>(q.clone()).ok()
        })
        .and_then(|dto| crate::quality::score_v3::score(&dto).v3_clean)
        .filter(|v| v.is_finite())
}

pub struct CandidateStrategy {
    parameters: Parameters,
    score_rule: ScoreRule,
    min_risk_atr: f64,
    min_net_rr: f64,
    require_grade_ab: bool,
    min_s1_atr_pct: f64,
    min_atr_ratio: f64,
    no_follow_mode: NoFollowMode,
    weekend_exit_lead_seconds: i64,
    #[cfg(test)]
    calendar_time_override: Option<i64>,
}
impl CandidateStrategy {
    pub fn new(parameters: Parameters) -> Result<Self> {
        Self::with_min_score(parameters, 3.)
    }
    pub fn v2(parameters: Parameters) -> Result<Self> {
        Self::with_min_score(parameters, 2.5)
    }
    pub fn v3(parameters: Parameters) -> Result<Self> {
        Self::with_min_score(parameters, 2.5)?.with_min_net_rr(0.6)
    }
    pub fn for_version(parameters: Parameters, version: &str) -> Result<Self> {
        match version {
            CODE_VERSION => Self::new(parameters),
            CODE_VERSION_2 => Self::v2(parameters),
            CODE_VERSION_3 => Self::v3(parameters),
            _ => anyhow::bail!("未知的 P2 代码版本: {version}"),
        }
    }
    fn with_min_score(parameters: Parameters, min_score: f64) -> Result<Self> {
        parameters.validate()?;
        Ok(Self {
            parameters,
            score_rule: ScoreRule::LegacyMin(min_score),
            min_risk_atr: 0.75,
            min_net_rr: 1.,
            require_grade_ab: false,
            min_s1_atr_pct: 0.,
            min_atr_ratio: 0.,
            no_follow_mode: NoFollowMode::Close,
            weekend_exit_lead_seconds: DEFAULT_WEEKEND_LEAD_SECONDS,
            #[cfg(test)]
            calendar_time_override: None,
        })
    }
    fn with_min_v3_clean(parameters: Parameters, min_v3_clean: f64) -> Result<Self> {
        parameters.validate()?;
        ensure!(
            min_v3_clean.is_finite() && min_v3_clean > 0. && min_v3_clean <= 100.,
            "V3-Clean门槛必须在 (0, 100] 区间"
        );
        Ok(Self {
            parameters,
            score_rule: ScoreRule::V3CleanMin(min_v3_clean),
            min_risk_atr: 0.75,
            min_net_rr: 1.,
            require_grade_ab: false,
            min_s1_atr_pct: 0.,
            min_atr_ratio: 0.,
            no_follow_mode: NoFollowMode::Close,
            weekend_exit_lead_seconds: DEFAULT_WEEKEND_LEAD_SECONDS,
            #[cfg(test)]
            calendar_time_override: None,
        })
    }
    /// P3 v2 keeps the S1/cost selection while removing only the ATR floor.
    fn without_atr_floor(mut self) -> Self {
        self.min_risk_atr = 0.;
        self
    }
    fn with_min_net_rr(mut self, min_net_rr: f64) -> Result<Self> {
        ensure!(
            min_net_rr.is_finite() && min_net_rr > 0.,
            "净盈亏比门槛必须为正有限数"
        );
        self.min_net_rr = min_net_rr;
        Ok(self)
    }
    fn with_grade_ab(mut self) -> Self {
        self.require_grade_ab = true;
        self
    }
    fn with_min_s1_atr_pct(mut self, min_s1_atr_pct: f64) -> Result<Self> {
        ensure!(
            min_s1_atr_pct.is_finite() && min_s1_atr_pct > 0. && min_s1_atr_pct < 0.05,
            "S1 ATR20/入场价门槛必须在 (0, 0.05) 区间"
        );
        self.min_s1_atr_pct = min_s1_atr_pct;
        Ok(self)
    }
    fn with_min_atr_ratio(mut self, min_atr_ratio: f64) -> Result<Self> {
        ensure!(
            min_atr_ratio.is_finite() && (0.0..=5.0).contains(&min_atr_ratio),
            "ATR扩张态门槛必须在 [0, 5] 区间（0为关闭/仅记录）"
        );
        self.min_atr_ratio = min_atr_ratio;
        Ok(self)
    }
    fn with_soft_no_follow(mut self, stop_r: f64) -> Result<Self> {
        ensure!(
            stop_r.is_finite() && stop_r > -1. && stop_r < 0.,
            "软无跟随止损倍数必须在 (-1, 0) 之间"
        );
        self.no_follow_mode = NoFollowMode::TightenStop { stop_r };
        Ok(self)
    }
    #[cfg(test)]
    pub(crate) fn with_test_calendar_time(mut self, timestamp: i64) -> Self {
        self.calendar_time_override = Some(timestamp);
        self
    }
    fn calendar_time(&self, now: i64) -> i64 {
        #[cfg(test)]
        if let Some(timestamp) = self.calendar_time_override {
            return timestamp;
        }
        now
    }
    fn signal(
        &self,
        p: &Value,
        c: &StrategyContext<'_>,
        state: &mut State,
    ) -> Result<Vec<TradeIntent>> {
        if !c.allow_entries {
            return Ok(vec![]);
        }
        let now = p["created_at_epoch"]
            .as_i64()
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        let warn = p["warning_ts"].as_str().unwrap_or("");
        if parse_time(warn).is_ok_and(|t| t > now) {
            return Ok(vec![]);
        }
        let key = [
            "symbol",
            "direction",
            "s0_ts",
            "s1_ts",
            "s2_ts",
            "warning_ts",
        ]
        .map(|k| p[k].as_str().unwrap_or(""))
        .join("|");
        if state.seen.contains(&key) {
            return Ok(vec![]);
        }
        let values = json!({"id":p["id"],"symbol":p["symbol"],"instrument_id":p["instrument_id"],
            "direction":p["direction"],"warning_ts":p["warning_ts"],"created_at_epoch":now,
            "entry":p["entry"],"stop":p["stop"],"target":p["target"],"risk":p["risk"],
            "score":p["entry_score"],"tick":p["tick_size"],"multiplier":p["multiplier"],"warning_context":p["warning_context"],
            "fee_version":self.parameters.fees.id,"calendar_version":self.parameters.calendar.id,"execution_version":EXECUTION_VERSION});
        let snapshot = (|| -> Result<Snapshot> {
            let number = |k: &str| {
                p[k].as_f64()
                    .filter(|v| v.is_finite())
                    .with_context(|| format!("missing finite {k}"))
            };
            ensure!(
                ["symbol", "s0_ts", "s1_ts", "s2_ts", "instrument_id"]
                    .iter()
                    .all(|k| p[*k].as_str().is_some_and(|s| !s.is_empty())),
                "signal identity missing"
            );
            parse_time(warn)?;
            let direction = match p["direction"].as_str() {
                Some("up") => Direction::Long,
                Some("down") => Direction::Short,
                _ => anyhow::bail!("invalid direction"),
            };
            let legacy_score = match self.score_rule {
                ScoreRule::LegacyMin(_) => number("entry_score")?,
                ScoreRule::V3CleanMin(_) => number("entry_score").unwrap_or(0.),
            };
            let (entry, stop, target, risk, tick, multiplier, score) = (
                number("entry")?,
                number("stop")?,
                number("target")?,
                number("risk")?,
                number("tick_size")?,
                number("multiplier")?,
                legacy_score,
            );
            let sign = if direction == Direction::Long {
                1.
            } else {
                -1.
            };
            ensure!(
                tick > 0.
                    && multiplier > 0.
                    && risk > 0.
                    && entry > 0.
                    && stop > 0.
                    && target > 0.
                    && (entry - stop) * sign > 0.
                    && (target - entry) * sign > 0.
                    && ((entry - stop) * sign - risk).abs() < 1e-6,
                "invalid geometry"
            );
            let symbol = p["symbol"].as_str().unwrap();
            let instrument = p["instrument_id"].as_str().unwrap();
            ensure!(
                !crate::precision::stale_point_value(instrument, multiplier),
                "stale_contract_point_value"
            );
            let fees = self
                .parameters
                .fee(symbol, instrument)
                .context("fee_unavailable")?
                .clone();
            let atr = p["warning_context"]["atr14"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.)
                .unwrap_or(0.);
            Ok(Snapshot {
                key: key.clone(),
                symbol: symbol.into(),
                instrument: instrument.into(),
                direction,
                warning_ts: warn.into(),
                available_at: now,
                entry,
                stop,
                target,
                risk,
                tick,
                multiplier,
                score,
                grade: p["grade"].as_str().unwrap_or("").to_string(),
                s1_atr20: p["s1_atr20"]
                    .as_f64()
                    .filter(|v| v.is_finite() && *v > 0.)
                    .unwrap_or(0.),
                atr14: atr,
                fees,
                fee_version: self.parameters.fees.id.clone(),
                calendar_version: self.parameters.calendar.id.clone(),
            })
        })();
        let s = match snapshot {
            Ok(s) => s,
            Err(e) => {
                state.record(&key, &format!("invalid_input:{e}"), values);
                return Ok(vec![]);
            }
        };
        let forecast = s.entry + s.sign() * s.tick;
        let friction = 2. * s.tick * s.multiplier
            + s.fees
                .bound(forecast, s.stop - s.sign() * s.tick, s.multiplier);
        let v3_clean = extract_v3_clean(p);
        let atr_ratio = p["atr_ratio"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.);
        let score_reason = match self.score_rule {
            ScoreRule::LegacyMin(min_score) => (s.score < min_score).then_some("score_below_min"),
            ScoreRule::V3CleanMin(min_v3) => match v3_clean {
                None => Some("v3_clean_unavailable"),
                Some(v3) if v3 < min_v3 => Some("v3_score_below_min"),
                Some(_) => None,
            },
        };
        let grade_allowed = matches!(s.grade.as_str(), "A级" | "B级" | "A" | "B");
        let s1_atr_pct = if s.entry > 0. {
            s.s1_atr20 / s.entry
        } else {
            0.
        };
        let reason = if let Some(reason) = score_reason {
            Some(reason)
        } else if self.require_grade_ab && !grade_allowed {
            Some("grade_not_allowed")
        } else if self.min_s1_atr_pct > 0. && s.s1_atr20 <= 0. {
            Some("s1_atr20_unavailable")
        } else if self.min_s1_atr_pct > 0. && s1_atr_pct + 1e-12 < self.min_s1_atr_pct {
            Some("s1_atr_pct_below_min")
        } else if s.risk / s.tick + 1e-6 < 10. {
            Some("risk_ticks_below_min")
        } else if friction > 0.20 * s.risk * s.multiplier + 1e-7 {
            Some("friction_above20")
        } else if p["warning_context"]["as_of"].as_str() != Some(warn)
            || p["warning_context"]["complete"] != true
            || s.atr14 <= 0.
        {
            Some("atr_unavailable")
        } else if !(self.min_risk_atr..=2.5).contains(&(s.risk / s.atr14)) {
            Some("atr_out_of_range")
        } else if self.min_atr_ratio > 0. && atr_ratio.is_none() {
            Some("atr_ratio_unavailable")
        } else if self.min_atr_ratio > 0.
            && atr_ratio.is_some_and(|v| v + 1e-12 < self.min_atr_ratio)
        {
            Some("atr_ratio_below_min")
        } else if !s.net_space(forecast, self.min_net_rr) {
            Some("filtered_net_rr_plan")
        } else {
            self.parameters
                .block(&s.instrument, self.calendar_time(now))
        };
        let (net_reward, net_loss) = s.net_reward_loss(forecast);
        let mut values = json!({"warning":values,"snapshot":s,"friction_yuan":friction,
            "risk_atr":s.risk/s.atr14,
            "min_risk_atr":self.min_risk_atr,"max_risk_atr":2.5,
            "min_net_rr":self.min_net_rr,"planned_net_rr":net_reward/net_loss});
        values["grade"] = json!(s.grade);
        values["require_grade_ab"] = json!(self.require_grade_ab);
        values["s1_atr20"] = json!(s.s1_atr20);
        values["s1_atr_pct"] = json!(s1_atr_pct);
        values["min_s1_atr_pct"] = json!(self.min_s1_atr_pct);
        values["atr_ratio"] = json!(atr_ratio);
        values["min_atr_ratio"] = json!(self.min_atr_ratio);
        match self.score_rule {
            ScoreRule::LegacyMin(min_score) => {
                values["min_score"] = json!(min_score);
            }
            ScoreRule::V3CleanMin(min_v3) => {
                values["v3_clean"] = json!(v3_clean);
                values["min_v3_clean"] = json!(min_v3);
            }
        }
        if let Some(reason) = reason {
            state.record(&key, reason, values);
            return Ok(vec![]);
        }
        state.record(&key, "accepted_warning", values);
        state.pending.insert(key.clone(), Clock::default());
        Ok(vec![TradeIntent::Open(EntryPlan {
            signal_id: key,
            symbol: s.symbol.clone(),
            instrument_id: s.instrument.clone(),
            direction: s.direction,
            reference_price: s.entry,
            trigger: EntryTrigger::Breakout { price: s.entry },
            stop_price: Some(s.stop),
            target_price: Some(s.target),
            risk_per_unit: s.risk,
            requested_volume: 1,
            created_at: now,
            expires_at: None,
            reason: "候选策略条件单，固定一手与原结构止损".into(),
            evidence: json!({"id":p["id"],"entry_score":s.score,"warning_ts":s.warning_ts,
                "candidate":s,"execution_version":EXECUTION_VERSION,"source_evidence":p.get("source_evidence").unwrap_or(p)}),
        })])
    }
}
impl Strategy for CandidateStrategy {
    fn signal_policy(&self) -> crate::trader::signals::SignalPolicy {
        crate::trader::signals::SignalPolicy::pattern()
    }
    fn timer_uses_live_context(&self) -> bool {
        true
    }
    fn handles_event(&self, event: &StrategyEvent) -> bool {
        matches!(event, StrategyEvent::Signal { source, .. } if source == N_STRATEGY)
            || matches!(event, StrategyEvent::Quote(_) | StrategyEvent::Timer { .. })
            || matches!(event, StrategyEvent::BarClosed { timeframe, .. } if timeframe == "candidate15m")
    }
    fn event_state_scope(&self, event: &StrategyEvent) -> EventStateScope {
        if matches!(event, StrategyEvent::Signal { .. }) {
            EventStateScope::Full
        } else {
            EventStateScope::Fields(&["pending", "holding"])
        }
    }
    fn entry_constraints(&self) -> EntryConstraints {
        EntryConstraints {
            one_per_symbol: true,
            next_quote: true,
            terminal_rejections: true,
            complete_15m: true,
            // 撤单重试与出场重报节奏统一 3 秒；入场等待是 entry_wait_seconds，不受此约束。
            cancel_retry_seconds: Some(3),
        }
    }
    fn check_entry(
        &self,
        plan: &EntryPlan,
        q: &super::model::ExecutionQuote,
        fill: f64,
        now: i64,
    ) -> EntryDecision {
        let Ok(s) = serde_json::from_value::<Snapshot>(plan.evidence["candidate"].clone()) else {
            return EntryDecision::Reject("invalid_candidate_snapshot".into());
        };
        if !q.instrument_id.eq_ignore_ascii_case(&s.instrument)
            || (q.tick - s.tick).abs() > 1e-7
            || crate::precision::stale_point_value(&s.instrument, s.multiplier)
        {
            return EntryDecision::Reject("contract_metadata_mismatch".into());
        }
        if !q.valid_at(now)
            || !(0..=2).contains(&(now - q.timestamp))
            || q.timestamp < s.available_at
            || !q.bid.is_finite()
            || !q.ask.is_finite()
            || q.bid < q.lower
            || q.ask > q.upper
            || q.bid > q.ask
        {
            return EntryDecision::Wait("unavailable_quote".into());
        }
        if let Some(reason) = self
            .parameters
            .block(&s.instrument, self.calendar_time(now))
        {
            return EntryDecision::Reject(reason.into());
        }
        if !fill.is_finite()
            || (fill - s.entry) * s.sign() > max_entry_price_deviation(s.risk, s.tick) + 1e-6
        {
            return EntryDecision::Reject("unfilled".into());
        }
        if (s.target - fill) * s.sign() <= 0. {
            return EntryDecision::Reject("invalid_target".into());
        }
        if !s.net_space(fill, self.min_net_rr) {
            return EntryDecision::Reject("filtered_net_rr_fill".into());
        }
        if (fill - s.stop) * s.sign() / s.tick + 1e-6 < 10. {
            return EntryDecision::Reject("filtered_actual_risk".into());
        }
        EntryDecision::Allow
    }
    fn on_event(
        &self,
        event: &StrategyEvent,
        c: &StrategyContext<'_>,
        value: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        let mut state: State = if value.is_null() {
            State::default()
        } else {
            State::deserialize(&*value)?
        };
        let mut actions = vec![];
        match event {
            StrategyEvent::Signal { source, payload } if source == N_STRATEGY => {
                actions = self.signal(payload, c, &mut state)?
            }
            StrategyEvent::Quote(q) => {
                for cond in c
                    .conditions
                    .iter()
                    .filter(|o| o.instrument_id.eq_ignore_ascii_case(&q.instrument_id))
                {
                    if !matches!(
                        cond.state,
                        ConditionState::Pending
                            | ConditionState::WaitingConfirm
                            | ConditionState::Triggered
                            | ConditionState::Working
                            | ConditionState::Unknown
                    ) || c.positions.iter().any(|p| p.id == cond.id && !p.is_closed)
                    {
                        continue;
                    }
                    if q.timestamp < cond.created_at
                        || parse_time(&cond.warning_bar_ts).map_or(true, |t| q.timestamp <= t)
                        || !is_trading_instant(
                            &SessionCalendar::get(&cond.instrument_id),
                            q.timestamp,
                        )
                    {
                        continue;
                    }
                    let clock = state
                        .pending
                        .entry(cond.origin.signal_id.clone())
                        .or_default();
                    clock.correct_session_open_buckets(&cond.instrument_id);
                    clock
                        .buckets
                        .entry(observation_bucket(q.timestamp, &cond.instrument_id))
                        .or_insert(0.);
                    if clock.buckets.len() > 12 {
                        actions.push(TradeIntent::CancelEntry {
                            condition_id: cond.id.clone(),
                            reason: "untriggered:12_buckets".into(),
                        });
                    }
                }
                for p in c.positions.iter().filter(|p| {
                    !p.is_closed && p.instrument_id.eq_ignore_ascii_case(&q.instrument_id)
                }) {
                    if parse_time(&p.open_ts).is_ok_and(|t| q.timestamp >= t)
                        && is_trading_instant(&SessionCalendar::get(&p.instrument_id), q.timestamp)
                    {
                        let r = (q.last - p.fill_price)
                            * if p.direction == "up" { 1. } else { -1. }
                            / p.risk;
                        let clock = state.holding.entry(p.id.clone()).or_default();
                        clock.correct_session_open_buckets(&p.instrument_id);
                        clock.align_holding(p);
                        let mfe = clock
                            .buckets
                            .entry(observation_bucket(q.timestamp, &p.instrument_id))
                            .or_insert(0.);
                        *mfe = mfe.max(r);
                    }
                }
            }
            StrategyEvent::BarClosed {
                symbol,
                timeframe,
                timestamp,
                ..
            } if timeframe == "candidate15m" => {
                for cond in c.conditions.iter().filter(|o| {
                    o.symbol == *symbol
                        && matches!(
                            o.state,
                            ConditionState::Pending
                                | ConditionState::Triggered
                                | ConditionState::WaitingConfirm
                                | ConditionState::Working
                                | ConditionState::Unknown
                        )
                        && !c.positions.iter().any(|p| p.id == o.id && !p.is_closed)
                }) {
                    if timestamp > &cond.warning_bar_ts {
                        let clock = state
                            .pending
                            .entry(cond.origin.signal_id.clone())
                            .or_default();
                        clock.correct_session_open_buckets(&cond.instrument_id);
                        clock.buckets.entry(timestamp.clone()).or_insert(0.);
                        if clock.buckets.len() > 12 {
                            actions.push(TradeIntent::CancelEntry {
                                condition_id: cond.id.clone(),
                                reason: "untriggered:12_buckets".into(),
                            });
                        }
                    }
                }
                for p in c
                    .positions
                    .iter()
                    .filter(|p| !p.is_closed && p.symbol == *symbol)
                {
                    let start = observation_bucket(parse_time(&p.open_ts)?, &p.instrument_id);
                    if timestamp < &start {
                        continue;
                    }
                    let clock = state.holding.entry(p.id.clone()).or_default();
                    clock.correct_session_open_buckets(&p.instrument_id);
                    clock.align_holding(p);
                    clock.buckets.entry(start).or_insert(0.);
                    clock.buckets.entry(timestamp.clone()).or_insert(0.);
                    let completed = clock
                        .buckets
                        .range(..=timestamp.clone())
                        .collect::<Vec<_>>();
                    // Inspect only the first five observed trading buckets, even
                    // when bar-close delivery catches up after the fifth one.
                    // Later quotes cannot rescue an earlier no-follow failure.
                    let no_follow_due =
                        !clock.no_follow_checked && completed.len() >= NO_FOLLOW_BAR;
                    let first_mfe = completed
                        .iter()
                        .take(NO_FOLLOW_BAR)
                        .map(|(_, r)| **r)
                        .fold(0., f64::max);
                    if no_follow_due {
                        clock.no_follow_checked = true;
                    }
                    let dir = if p.direction == "up" {
                        Direction::Long
                    } else {
                        Direction::Short
                    };
                    if completed.len() >= TIME_HORIZON_BARS {
                        actions.push(TradeIntent::Close {
                            position_id: p.id.clone(),
                            direction: dir,
                            volume: None,
                            reason: "time_exit".into(),
                        });
                    } else if no_follow_due && first_mfe < NO_FOLLOW_MFE_R {
                        match self.no_follow_mode {
                            NoFollowMode::Close => {
                                actions.push(TradeIntent::Close {
                                    position_id: p.id.clone(),
                                    direction: dir,
                                    volume: None,
                                    reason: "no_follow".into(),
                                });
                            }
                            NoFollowMode::TightenStop { stop_r } => {
                                let sign = if p.direction == "up" { 1. } else { -1. };
                                let raw_stop = p.fill_price + sign * stop_r * p.risk;
                                let tick = c
                                    .quotes
                                    .iter()
                                    .find(|(_, q)| {
                                        q.instrument_id.eq_ignore_ascii_case(&p.instrument_id)
                                    })
                                    .map(|(_, q)| q.tick)
                                    .or_else(|| {
                                        c.conditions
                                            .iter()
                                            .find(|o| o.id == p.id)
                                            .and_then(|o| o.frozen.as_ref())
                                            .and_then(|f| {
                                                f.plan.evidence["candidate"]["tick_size"].as_f64()
                                            })
                                    })
                                    .filter(|t| t.is_finite() && *t > 0.);
                                let aligned = tick.map_or(raw_stop, |t| {
                                    super::policy::align_protection(raw_stop, sign, t)
                                });
                                let tighter = p.current_stop_price <= 0.
                                    || if sign > 0. {
                                        aligned > p.current_stop_price + 1e-9
                                    } else {
                                        aligned < p.current_stop_price - 1e-9
                                    };
                                let effective_stop = if tighter {
                                    actions.push(TradeIntent::Protect {
                                        position_id: p.id.clone(),
                                        stop_price: aligned,
                                    });
                                    aligned
                                } else {
                                    p.current_stop_price
                                };
                                let breached = c
                                    .quotes
                                    .iter()
                                    .find(|(_, q)| {
                                        q.instrument_id.eq_ignore_ascii_case(&p.instrument_id)
                                    })
                                    .is_some_and(|(_, q)| {
                                        q.last.is_finite() && (q.last - effective_stop) * sign <= 0.
                                    });
                                if breached {
                                    actions.push(TradeIntent::Close {
                                        position_id: p.id.clone(),
                                        direction: dir,
                                        volume: None,
                                        reason: "no_follow_stop".into(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            StrategyEvent::Timer { timestamp } => {
                // Only live tasks need observed-bucket clocks. Keep the signal
                // decision/dedup archive, but do not carry finished trades'
                // per-bucket MFE through every future quote callback.
                let pending = c
                    .conditions
                    .iter()
                    .filter(|o| {
                        matches!(
                            o.state,
                            ConditionState::Pending
                                | ConditionState::WaitingConfirm
                                | ConditionState::Triggered
                                | ConditionState::Working
                                | ConditionState::Unknown
                                | ConditionState::PartFilled
                                | ConditionState::Closing
                        )
                    })
                    .map(|o| o.origin.signal_id.as_str())
                    .collect::<BTreeSet<_>>();
                state
                    .pending
                    .retain(|key, _| pending.contains(key.as_str()));
                let holding = c
                    .positions
                    .iter()
                    .filter(|p| !p.is_closed || p.volume > 0)
                    .map(|p| p.id.as_str())
                    .collect::<BTreeSet<_>>();
                state
                    .holding
                    .retain(|key, _| holding.contains(key.as_str()));
                for p in c.positions.iter().filter(|p| !p.is_closed && p.volume > 0) {
                    if let Some(reason) = self.parameters.flat_reason(
                        &p.instrument_id,
                        parse_time(&p.open_ts)?,
                        *timestamp,
                        self.weekend_exit_lead_seconds,
                    ) {
                        actions.push(TradeIntent::Close {
                            position_id: p.id.clone(),
                            direction: if p.direction == "up" {
                                Direction::Long
                            } else {
                                Direction::Short
                            },
                            volume: None,
                            reason: reason.into(),
                        });
                    }
                }
                for cond in c.conditions.iter().filter(|o| {
                    matches!(
                        o.state,
                        ConditionState::Pending
                            | ConditionState::Triggered
                            | ConditionState::WaitingConfirm
                            | ConditionState::Working
                            | ConditionState::Unknown
                    ) && !c.positions.iter().any(|p| p.id == o.id && !p.is_closed)
                }) {
                    if let Some(reason) = self.parameters.block(&cond.instrument_id, *timestamp) {
                        actions.push(TradeIntent::CancelEntry {
                            condition_id: cond.id.clone(),
                            reason: reason.into(),
                        });
                    }
                }
            }
            _ => {}
        }
        *value = serde_json::to_value(state)?;
        Ok(actions)
    }
}
struct OneLot;
impl SizingPolicy for OneLot {
    fn volume(&self, p: &EntryPlan, _: &super::ExecutionConfig, _: &Value) -> Result<i32> {
        ensure!(p.requested_volume == 1, "候选策略只允许固定一手");
        Ok(1)
    }
}
struct FixedExit;
impl ExitPolicy for FixedExit {
    fn s1_filter(&self) -> S1Filter {
        S1Filter::Fixed
    }
    fn target_on_fill(&self, _: &ManagedPosition, plan: &EntryPlan) -> Option<f64> {
        let s: Snapshot = serde_json::from_value(plan.evidence["candidate"].clone()).ok()?;
        Some(s.target)
    }
    fn on_quote(
        &self,
        p: &ManagedPosition,
        q: &super::model::ExecutionQuote,
        _: &Value,
    ) -> ExitUpdate {
        let sign = if p.direction == "up" { 1. } else { -1. };
        ExitUpdate {
            stop: p.initial_stop_price,
            close: if (q.last - p.initial_stop_price) * sign <= 0. {
                Some(("stop".into(), None))
            } else if (q.last - p.target_price) * sign >= 0. {
                Some(("target_s1".into(), None))
            } else {
                None
            },
        }
    }
}
pub fn definition(id: &str, parameters: Parameters) -> StrategyDefinition {
    definition_for_version(id, CODE_VERSION, parameters)
}
pub fn definition_v2(id: &str, parameters: Parameters) -> StrategyDefinition {
    definition_for_version(id, CODE_VERSION_2, parameters)
}
pub fn definition_v3(id: &str, parameters: Parameters) -> StrategyDefinition {
    definition_for_version(id, CODE_VERSION_3, parameters)
}
pub fn definition_for_version(
    id: &str,
    version: &str,
    parameters: Parameters,
) -> StrategyDefinition {
    StrategyDefinition {
        strategy_id: id.into(),
        code_version: version.into(),
        revision: "1".into(),
        exit_policy: "p2_fixed_exit_v1".into(),
        sizing_policy: ONE_LOT.into(),
        parameters: serde_json::to_value(parameters).unwrap(),
    }
}
pub fn validate_definition(d: &StrategyDefinition) -> Result<()> {
    if d.strategy_id == P2 {
        ensure!(
            [CODE_VERSION, CODE_VERSION_2, CODE_VERSION_3].contains(&d.code_version.as_str())
                && d.sizing_policy == ONE_LOT
                && d.exit_policy == "p2_fixed_exit_v1",
            "P2必须使用对应固定目标退出和固定一手模块"
        );
    }
    Ok(())
}
pub fn register(r: &mut StrategyRegistry) {
    for version in [CODE_VERSION, CODE_VERSION_2, CODE_VERSION_3] {
        r.register_strategy(P2, version, move |p| {
            Ok(Box::new(CandidateStrategy::for_version(
                serde_json::from_value(p.clone())?,
                version,
            )?))
        });
    }
    r.register_exit("p2_fixed_exit_v1", Arc::new(FixedExit));
    r.register_sizing(ONE_LOT, Arc::new(OneLot));
}
pub fn presets() -> Value {
    json!([
        {
            "id": "n_p2",
            "label": "P2 · ATR过滤 / 原S1目标 (3.0分)",
            "definition": definition(P2, Parameters::reference_snapshot())
        },
        {
            "id": "n_p2_v2",
            "label": "P2 V2 · 评分2.5准入 / 原S1目标",
            "definition": definition_v2(P2, Parameters::reference_snapshot())
        },
        {
            "id": "n_p2_v3",
            "label": "P2 V3 · 评分2.5 / 净RR 0.6 / 保留ATR14过滤",
            "definition": definition_v3(P2, Parameters::reference_snapshot())
        }
    ])
}

#[cfg(test)]
#[path = "candidates/tests.rs"]
mod tests;
