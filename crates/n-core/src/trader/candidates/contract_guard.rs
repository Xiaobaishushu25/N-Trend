//! Shared contract-month, expiry-cutoff, trading-session, and rollover guards
//! used by budget-managed candidate strategies (P3 and P4).
use super::*;
use crate::session::SessionCalendar;
use crate::trader::model::{is_actual_futures_contract, ExecutionQuote};

pub(super) struct ContractGuard<'a> {
    pub calendar: &'a HolidayCalendar,
    pub entry_cutoffs: &'a BTreeMap<String, String>,
    pub weekend_lead_seconds: i64,
}

impl<'a> ContractGuard<'a> {
    pub fn validate_cutoffs(entry_cutoffs: &BTreeMap<String, String>, label: &str) -> Result<()> {
        for (instrument, timestamp) in entry_cutoffs {
            ensure!(
                is_actual_futures_contract(instrument),
                "{label}合约截止配置必须使用实际月份合约"
            );
            ensure!(
                instrument == &instrument.to_uppercase(),
                "{label}合约截止配置必须使用大写合约编号"
            );
            parse_time(timestamp)?;
        }
        Ok(())
    }

    pub fn contract_month(instrument: &str, now: i64) -> Option<(i32, u32)> {
        if !is_actual_futures_contract(instrument) {
            return None;
        }
        let prefix = SessionCalendar::contract_prefix(instrument);
        let digits = &instrument[prefix.len()..];
        let day = SessionCalendar::get(instrument).trading_day(&local(now).naive_local());
        let month = digits[digits.len() - 2..].parse::<u32>().ok()?;
        if !(1..=12).contains(&month) {
            return None;
        }
        let year = if digits.len() == 4 {
            2000 + digits[..2].parse::<i32>().ok()?
        } else {
            let digit = digits[..1].parse::<i32>().ok()?;
            (day.year() - 1..=day.year() + 8).find(|year| year % 10 == digit)?
        };
        Some((year, month))
    }

    pub fn expiry_cutoff(&self, instrument: &str, now: i64) -> Option<i64> {
        let (year, month) = Self::contract_month(instrument, now)?;
        let first = chrono::NaiveDate::from_ymd_opt(year, month, 1)?;
        for days in 1..=31 {
            let day = first - Duration::days(days);
            if !SessionCalendar::is_trading_day(&day) {
                continue;
            }
            let close = shanghai()
                .from_local_datetime(&day.and_hms_opt(15, 0, 0)?)
                .single()?
                .timestamp();
            if self.calendar.windows.iter().any(|h| {
                parse_time(&h.last_close).is_ok_and(|c| close > c)
                    && parse_time(&h.reopen).is_ok_and(|r| close < r)
            }) {
                continue;
            }
            return Some(close - 600);
        }
        None
    }

    pub fn forced_flat_reason(&self, instrument: &str, now: i64) -> Option<&'static str> {
        if parse_time(&self.calendar.coverage_end).is_ok_and(|end| now >= end - 600) {
            Some("pre_calendar_end")
        } else if self
            .expiry_cutoff(instrument, now)
            .is_some_and(|cut| now >= cut)
        {
            Some("contract_expiry")
        } else {
            None
        }
    }

    pub fn comparison_flat_boundary(
        &self,
        base: &CandidateStrategy,
        instrument: &str,
        opened: i64,
    ) -> Option<(i64, &'static str)> {
        let holiday = self.calendar.windows.iter().filter_map(|window| {
            (opened < parse_time(&window.reopen).ok()?)
                .then(|| {
                    parse_time(&window.flat_at)
                        .ok()
                        .map(|at| (at, "pre_holiday"))
                })
                .flatten()
        });
        let weekend = base
            .parameters
            .weekend_windows(instrument, opened + 7 * 86400, self.weekend_lead_seconds)
            .into_iter()
            .filter(move |&(_, reopen)| opened < reopen)
            .map(|(cutoff, _)| (cutoff, "pre_weekend"));
        let expiry = self
            .expiry_cutoff(instrument, opened)
            .map(|at| (at, "contract_expiry"));
        let calendar_end = parse_time(&self.calendar.coverage_end)
            .ok()
            .map(|at| (at - 600, "pre_calendar_end"));
        holiday
            .chain(weekend)
            .chain(calendar_end)
            .chain(expiry)
            .min_by_key(|&(at, _)| at)
    }

    pub fn contract_block(&self, instrument: &str, now: i64) -> Option<&'static str> {
        let Some((year, month)) = Self::contract_month(instrument, now) else {
            return Some("invalid_actual_contract");
        };
        let day = SessionCalendar::get(instrument).trading_day(&local(now).naive_local());
        if (year, month) <= (day.year(), day.month()) {
            return Some("delivery_month");
        }
        if let Some(reason) = self.forced_flat_reason(instrument, now) {
            return Some(if reason == "contract_expiry" {
                "contract_expiry_window"
            } else {
                "calendar_coverage_ending"
            });
        }
        self.entry_cutoffs
            .get(&instrument.to_uppercase())
            .filter(|cut| parse_time(cut).is_ok_and(|t| now >= t))
            .map(|_| "contract_entry_cutoff")
    }

    pub fn check_entry(
        &self,
        base: &CandidateStrategy,
        plan: &EntryPlan,
        q: &ExecutionQuote,
        fill: f64,
        now: i64,
    ) -> EntryDecision {
        let cal_now = base.calendar_time(now);
        if let Some(reason) = self.contract_block(&plan.instrument_id, cal_now) {
            return EntryDecision::Reject(reason.into());
        }
        let dt = local(cal_now).naive_local();
        let session = SessionCalendar::get(&plan.instrument_id);
        if !session.is_in_trading_time_naive(&dt)
            || (dt.second() > 0 && session.is_session_close(dt.hour(), dt.minute()))
        {
            return EntryDecision::Wait("outside_trading_session".into());
        }
        base.check_entry(plan, q, fill, now)
    }

    pub fn push_rollover_and_forced_flats(
        &self,
        base: &CandidateStrategy,
        event: &StrategyEvent,
        c: &StrategyContext<'_>,
        result: &mut Vec<TradeIntent>,
    ) {
        let event_time = match event {
            StrategyEvent::Quote(q) => Some(base.calendar_time(q.timestamp)),
            StrategyEvent::Timer { timestamp } => Some(base.calendar_time(*timestamp)),
            _ => None,
        };
        let Some(now) = event_time else { return };
        for condition in c.conditions.iter().filter(|o| {
            matches!(
                o.state,
                ConditionState::Pending
                    | ConditionState::WaitingConfirm
                    | ConditionState::Triggered
                    | ConditionState::Working
                    | ConditionState::Unknown
                    | ConditionState::PartFilled
            )
        }) {
            let roll = matches!(event, StrategyEvent::Quote(_))
                && c.quotes.get(&condition.symbol).is_some_and(|q| {
                    !q.instrument_id
                        .eq_ignore_ascii_case(&condition.instrument_id)
                });
            if let Some(reason) = self
                .forced_flat_reason(&condition.instrument_id, now)
                .or(roll.then_some("contract_rollover"))
            {
                result.push(TradeIntent::CancelEntry {
                    condition_id: condition.id.clone(),
                    reason: reason.into(),
                });
            }
        }
        for p in c.positions.iter().filter(|p| !p.is_closed && p.volume > 0) {
            if let Some(reason) = self.forced_flat_reason(&p.instrument_id, now) {
                result.push(TradeIntent::Close {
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
    }
}
