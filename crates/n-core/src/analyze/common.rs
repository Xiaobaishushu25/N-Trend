//! Pure computations on an already finalized series. No broker or DB access.
use super::model::{Bar, DT};

impl Bar {
    pub fn upper_wick(&self) -> f64 {
        self.high - self.open.max(self.close)
    }

    pub fn lower_wick(&self) -> f64 {
        self.open.min(self.close) - self.low
    }

    /// The previous contract's close is not a price gap in this contract.
    pub fn true_range(&self, previous: Option<&Bar>) -> f64 {
        let range = self.high - self.low;
        match previous {
            Some(p) if !self.rollover => range
                .max((self.high - p.close).abs())
                .max((self.low - p.close).abs()),
            _ => range,
        }
    }
}

/// A borrowed prefix of ascending, finalized bars. The caller owns finality
/// and the revision of the underlying snapshot. Never round a missing cut.
#[derive(Clone, Copy, Debug)]
pub struct ClosedHistory<'a>(&'a [Bar]);

impl<'a> ClosedHistory<'a> {
    pub fn through(bars: &'a [Bar], end: DT) -> Option<Self> {
        let index = bars.partition_point(|b| b.dt < end);
        (bars.get(index)?.dt == end).then(|| Self(&bars[..=index]))
    }

    /// Keep the original scan cursor contract: YYYY-MM-DD HH:MM:00 exactly.
    pub fn through_ts(bars: &'a [Bar], ts: &str) -> Option<Self> {
        if ts.len() != 19 || !ts.is_ascii() {
            return None;
        }
        let dt = DT::from_bar_ts(ts)?;
        if dt.to_bar_ts() != ts {
            return None;
        }
        Self::through(bars, dt)
    }

    pub fn bars(self) -> &'a [Bar] {
        self.0
    }

    pub fn last(self) -> &'a Bar {
        &self.0[self.0.len() - 1]
    }

    /// Same-contract consumers may not warm up on a previous contract.
    /// Requires rollover flags from the finalized series.
    pub fn current_contract(self) -> &'a [Bar] {
        let first = self.0.iter().rposition(|bar| bar.rollover).unwrap_or(0);
        &self.0[first..]
    }
}

use super::strategy::MarketSnapshot;
use std::collections::HashMap;

/// Compute all requested hashes in one pass. No per-bar strings are kept.
pub(crate) fn fingerprints(
    market: MarketSnapshot<'_>,
    mut ends: Vec<usize>,
) -> HashMap<usize, String> {
    ends.sort_unstable();
    ends.dedup();
    let mut hashes = HashMap::with_capacity(ends.len());
    let mut hash = blake3::Hasher::new();
    hash.update(b"N-Trend/R3/forward-cursor-v1");
    hash.update(&market.tick.to_bits().to_le_bytes());
    use std::fmt::Write;
    let mut timestamp = String::with_capacity(19);
    let mut start = 0;
    for end in ends {
        for bar in &market.bars15[start..end] {
            timestamp.clear();
            write!(timestamp, "{}:00", bar.dt).expect("writing to a String cannot fail");
            hash.update(timestamp.as_bytes());
            for value in [bar.open, bar.high, bar.low, bar.close, bar.volume, bar.hold] {
                hash.update(&value.to_bits().to_le_bytes());
            }
            hash.update(&[u8::from(bar.rollover)]);
        }
        hashes.insert(end, hash.finalize().to_hex().to_string());
        start = end;
    }
    hashes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::indicators::atr;

    fn series() -> Vec<Bar> {
        let start = DT::from_bar_ts("2026-01-08 09:15").unwrap();
        (0..128)
            .map(|i| {
                let p = f64::from(i % 9) * 0.2 + if i < 70 { 300.0 } else { 370.0 };
                Bar {
                    dt: start.add_minutes(i * 15),
                    open: p,
                    high: p + 1.0,
                    low: p - 0.5,
                    close: p + 0.25,
                    volume: 0.0,
                    hold: 0.0,
                    rollover: i == 70,
                }
            })
            .collect()
    }

    #[test]
    fn cutoff_borrows_only_visible_rows_and_respects_rollover() {
        let bars = series();
        for i in 0..bars.len() {
            let view = ClosedHistory::through_ts(&bars, &bars[i].dt.to_bar_ts()).unwrap();
            assert_eq!(view.bars().len(), i + 1);
            assert!(std::ptr::eq(view.last(), &bars[i]));
            let start = if i < 70 { 0 } else { 70 };
            assert!(std::ptr::eq(view.current_contract(), &bars[start..=i]));
        }
    }

    #[test]
    fn missing_cut_and_malformed_cursor_do_not_expose_later_bars() {
        let bars = series();
        for ts in [
            "2026-01-08 09:15:01",
            "2026-01-08 09:15",
            "2026-01-08 09:16:00",
            "2026-01-08 09:00:00",
            "2026-01-12 09:15:00",
            "2026年01-08 09:15:00",
        ] {
            assert!(ClosedHistory::through_ts(&bars, ts).is_none());
        }
        assert!(ClosedHistory::through(&[], bars[0].dt).is_none());
    }

    #[test]
    fn rolling_atr_matches_previous_two_pass_order_bit_for_bit() {
        let bars = series();
        let tr: Vec<_> = bars
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let range = b.high - b.low;
                if i == 0 || b.rollover {
                    range
                } else {
                    let pc = bars[i - 1].close;
                    range.max((b.high - pc).abs()).max((b.low - pc).abs())
                }
            })
            .collect();
        for period in [1, 14, 20, 60, 128, 129] {
            let mut sum = 0.0;
            let actual = atr(&bars, period);
            for (i, x) in tr.iter().enumerate() {
                sum += x;
                if i >= period {
                    sum -= tr[i - period];
                }
                let expected = (i + 1 >= period).then(|| (sum / period as f64).to_bits());
                assert_eq!(actual[i].map(f64::to_bits), expected);
            }
        }
    }
}
