use std::collections::HashMap;

use chrono::Timelike;

use super::candidates;
use crate::session::{SessionCalendar, TradingSessionSpec};

pub(super) enum QuoteGap<'a> {
    Unknown,
    Interval {
        since: i64,
        through: i64,
    },
    Restart {
        through: i64,
        checkpoint: Option<i64>,
    },
    Dropped(&'a HashMap<String, i64>),
}

impl QuoteGap<'_> {
    pub(super) fn affects(&self, instrument: &str, started: i64, observed: Option<i64>) -> bool {
        let (since, through) = match self {
            Self::Unknown => return true,
            Self::Dropped(dropped) => {
                return dropped
                    .get(&instrument.to_ascii_uppercase())
                    .is_some_and(|at| {
                        *at >= started && observed.is_none_or(|observed| *at >= observed)
                    });
            }
            Self::Interval { since, through } if through < since => return true,
            Self::Interval { since, through } => ((*since).max(started), *through),
            Self::Restart {
                through,
                checkpoint,
            } => (
                checkpoint
                    .filter(|at| at <= through)
                    .into_iter()
                    .chain(observed)
                    .fold(started, i64::max),
                *through,
            ),
        };
        let session = SessionCalendar::get(instrument);
        // Keep the calendar's inclusive closing minute when assessing gaps.
        // A session-closing quote can still be material to a shadow exit.
        let mut minute = since - since.rem_euclid(60);
        if since > through {
            return false;
        }
        while minute <= through {
            if session.is_in_trading_time_naive(&candidates::local(minute).naive_local()) {
                return true;
            }
            minute += 60;
        }
        false
    }
}

pub(super) const BAR: i64 = 15 * 60;
pub(super) const BAR_GRACE: i64 = 120;

pub(super) fn is_session_bar(session: &TradingSessionSpec, end: i64) -> bool {
    session.is_in_trading_time_naive(&candidates::local(end - 1).naive_local())
}

pub(super) fn next_session_bar(session: &TradingSessionSpec, start: i64, end: i64) -> Option<i64> {
    (start..=end)
        .step_by(BAR as usize)
        .find(|at| is_session_bar(session, *at))
}

pub(super) fn quote_window_elapsed(
    session: &TradingSessionSpec,
    from: i64,
    until: i64,
    limit: i64,
) -> bool {
    let mut at = from;
    let mut seconds = 0;
    while at < until {
        let next_minute = (at + 60 - at.rem_euclid(60)).min(until);
        if is_trading_instant(session, at) {
            seconds += next_minute - at;
            if seconds > limit {
                return true;
            }
        }
        at = next_minute;
    }
    false
}

pub(super) fn is_trading_instant(session: &TradingSessionSpec, at: i64) -> bool {
    let local = candidates::local(at).naive_local();
    session.is_in_trading_time_naive(&local)
        && !session.is_session_close(local.hour(), local.minute())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(value: &str) -> i64 {
        candidates::parse_time(value).unwrap()
    }

    #[test]
    fn gaps_use_the_entire_interval_and_the_contract_session() {
        let before = ts("2026-10-20 11:29:59");
        let during_break = ts("2026-10-20 12:15:00");
        let after_break = ts("2026-10-20 13:30:01");
        assert!(!QuoteGap::Interval {
            since: during_break,
            through: during_break + 30
        }
        .affects("pb2611", before, None));
        assert!(QuoteGap::Interval {
            since: before,
            through: during_break
        }
        .affects("pb2611", before, None));
        assert!(QuoteGap::Interval {
            since: during_break,
            through: after_break
        }
        .affects("pb2611", before, None));
        let night = ts("2026-10-20 22:00:00");
        let gap = QuoteGap::Interval {
            since: night,
            through: night + 10,
        };
        assert!(gap.affects("pb2611", before, None));
        assert!(!gap.affects("jd2611", before, None));
        let dropped = [("PB2611".into(), before)].into();
        assert!(QuoteGap::Dropped(&dropped).affects("pb2611", before, None));
        assert!(!QuoteGap::Dropped(&dropped).affects("jd2611", before, None));
        assert!(!QuoteGap::Restart {
            through: during_break + 60,
            checkpoint: Some(during_break)
        }
        .affects("pb2611", before, Some(before)));
        assert!(QuoteGap::Restart {
            through: during_break + 60,
            checkpoint: None
        }
        .affects("pb2611", before, Some(before)));
    }

    #[test]
    fn closing_bar_quote_window_starts_running_at_the_next_open() {
        let close = ts("2026-10-20 11:30:00");
        let reopen = ts("2026-10-20 13:30:00");
        let session = SessionCalendar::get("pb2611");
        assert!(!quote_window_elapsed(&session, close, reopen - 1, 60));
        assert!(!quote_window_elapsed(&session, close, reopen + 60, 60));
        assert!(quote_window_elapsed(&session, close, reopen + 61, 60));
    }
}
