//! A strategy sees one immutable 15m history. Scheduling, cursors, storage
//! and account-specific actions stay outside the analyzer.
use super::{common::ClosedHistory, event, model::Bar};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarState {
    Closed,
    ProvisionalLast,
}

/// Borrowed view, also usable by review without copying its historical slice.
/// The caller supplies ascending bars with the correct rollover markers.
#[derive(Clone, Copy)]
pub struct MarketSnapshot<'a> {
    pub symbol: &'a str,
    pub tick: f64,
    pub bars15: &'a [Bar],
    pub state: BarState,
}

impl<'a> MarketSnapshot<'a> {
    pub fn closed(symbol: &'a str, tick: f64, bars15: &'a [Bar]) -> Self {
        Self {
            symbol,
            tick,
            bars15,
            state: BarState::Closed,
        }
    }
}

/// Owns the lifetime across blocking workers. Clones share the same cache
/// revision. The private backing array may extend beyond the visible endpoint.
#[derive(Clone)]
pub struct SharedSnapshot {
    symbol: Arc<str>,
    tick: f64,
    history: Arc<Vec<Bar>>,
    len: usize,
    state: BarState,
}

impl SharedSnapshot {
    pub fn closed(symbol: &str, tick: f64, history: Arc<Vec<Bar>>) -> Self {
        Self {
            symbol: symbol.into(),
            tick,
            len: history.len(),
            history,
            state: BarState::Closed,
        }
    }

    pub fn provisional(symbol: &str, tick: f64, bars: Vec<Bar>) -> Self {
        Self {
            state: BarState::ProvisionalLast,
            ..Self::closed(symbol, tick, Arc::new(bars))
        }
    }

    /// Restrict a closed snapshot. Re-slicing cannot reveal a hidden suffix.
    pub fn through_ts(&self, ts: &str) -> Option<Self> {
        if self.state != BarState::Closed {
            return None;
        }
        let prefix = ClosedHistory::through_ts(self.view().bars15, ts)?;
        Some(Self {
            len: prefix.bars().len(),
            ..self.clone()
        })
    }

    pub fn view(&self) -> MarketSnapshot<'_> {
        MarketSnapshot {
            symbol: &self.symbol,
            tick: self.tick,
            bars15: &self.history[..self.len],
            state: self.state,
        }
    }
}

/// `from` is the first decision index, never a truncation of the input history.
/// Outputs retain their native strategy types and original bar indices.
pub trait StrategyAnalyzer {
    type Output;
    fn analyze(&self, market: MarketSnapshot<'_>, from: usize) -> Self::Output;
}

pub struct NPatternAnalyzer;

impl StrategyAnalyzer for NPatternAnalyzer {
    type Output = Vec<event::WarningCandidate>;

    fn analyze(&self, market: MarketSnapshot<'_>, from: usize) -> Self::Output {
        let len = market.bars15.len();
        if from >= len {
            return Vec::new();
        }
        let start = match market.state {
            BarState::Closed => from,
            BarState::ProvisionalLast => len - 1,
        };
        // Standard N uses merged pivots. B5's nearest-A selection is separate.
        event::selected_warnings(market.symbol, market.bars15, market.tick, false, start)
    }
}
