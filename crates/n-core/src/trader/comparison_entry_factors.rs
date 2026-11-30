use super::{PairedSignal, VariantTrade};
use crate::analyze::model::Bar;
use crate::trader::candidates;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const VERSION: &str = "n-entry-factors-v1";
const DIM_B_MIN: f64 = 3.5;

pub(super) fn baseline_lane(min_ticks: u32) -> &'static str {
    match min_ticks {
        0 => "base_hold",
        10 => "filter_hold",
        _ => "entry_factor_baseline",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct HourlyBar {
    end_at: i64,
    close: f64,
    ema20: f64,
    ema60: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Alignment {
    WithTrend,
    Mixed,
    Counter,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct TrendEvidence {
    alignment: Alignment,
    bar: HourlyBar,
    available_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct HourlyHistory(std::sync::Arc<[(HourlyBar, i64)]>);

// Match the study's EMA seeded at the first close. Retain the prior available
// timestamps for unchanged values so a newly published bar cannot label an
// earlier quote waiting in the execution queue.
impl HourlyHistory {
    pub(super) fn from_bars(bars: &[Bar], now: i64) -> Self {
        let mut history = Vec::new();
        let mut averages: Option<(f64, f64)> = None;
        let mut last_end = None;
        let mut count = 0;
        for bar in bars {
            let Ok(end_at) = candidates::parse_time(&bar.dt.to_bar_ts()) else {
                continue;
            };
            if end_at > now || last_end.is_some_and(|previous| end_at <= previous) {
                continue;
            }
            last_end = Some(end_at);
            if !bar.close.is_finite() || bar.close <= 0.0 {
                averages = None;
                count = 0;
                history.clear();
                continue;
            }
            let (ema20, ema60) = averages.map_or((bar.close, bar.close), |(fast, slow)| {
                (
                    fast + (bar.close - fast) * (2.0 / 21.0),
                    slow + (bar.close - slow) * (2.0 / 61.0),
                )
            });
            averages = Some((ema20, ema60));
            count += 1;
            if count >= 61 {
                history.push((
                    HourlyBar {
                        end_at,
                        close: bar.close,
                        ema20,
                        ema60,
                    },
                    now,
                ));
            }
        }
        // The engine accepts only fresh quotes. Retain several recent completed
        // bars so a quote around a publication boundary can use an older bar.
        let offset = history.len().saturating_sub(8);
        Self(history.split_off(offset).into())
    }

    pub(super) fn preserve_availability(&mut self, previous: &Self) {
        for (bar, available_at) in std::sync::Arc::make_mut(&mut self.0) {
            if let Some((_, observed_at)) = previous.0.iter().find(|(old, _)| old == bar) {
                *available_at = *observed_at;
            }
        }
    }

    fn alignment(&self, quote_at: i64, direction: &str) -> Option<TrendEvidence> {
        let &(bar, available_at) = self
            .0
            .iter()
            .rev()
            .find(|(bar, available_at)| bar.end_at < quote_at && *available_at < quote_at)?;
        let alignment = if bar.ema20 > bar.ema60 && bar.close > bar.ema20 {
            if direction == "up" {
                Alignment::WithTrend
            } else {
                Alignment::Counter
            }
        } else if bar.ema20 < bar.ema60 && bar.close < bar.ema20 {
            if direction == "down" {
                Alignment::WithTrend
            } else {
                Alignment::Counter
            }
        } else {
            Alignment::Mixed
        };
        Some(TrendEvidence {
            alignment,
            bar,
            available_at,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct EntryFactorEvidence {
    trigger_quote_at: i64,
    trend: Option<TrendEvidence>,
    grade: Option<String>,
    dim_b: Option<f64>,
}

impl EntryFactorEvidence {
    pub(super) fn freeze(
        signal: &PairedSignal,
        quote_at: i64,
        hourly: Option<&HourlyHistory>,
    ) -> Self {
        let evidence = signal.signal_evidence.as_ref().unwrap_or(&Value::Null);
        let grade = evidence["grade"]
            .as_str()
            .filter(|grade| matches!(*grade, "A级" | "B级" | "C级"))
            .map(str::to_owned);
        let dimensions = &evidence["entry_score_dims"];
        let parsed = dimensions
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let dim_b = parsed.as_ref().unwrap_or(dimensions)["dim_b"]
            .as_f64()
            .filter(|score| (0.0..=5.0).contains(score));
        Self {
            trigger_quote_at: quote_at,
            trend: hourly
                .and_then(|history| history.alignment(quote_at, &signal.condition.direction)),
            grade,
            dim_b,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct FactorPair {
    kept: usize,
    skipped: usize,
    missing: usize,
    baseline_net: f64,
    candidate_net: f64,
    estimated_net_delta: f64,
}

impl FactorPair {
    fn add(&mut self, take: Option<bool>, net: f64) {
        let Some(take) = take else {
            self.missing += 1;
            return;
        };
        self.baseline_net += net;
        if take {
            self.kept += 1;
            self.candidate_net += net;
        } else {
            self.skipped += 1;
            self.estimated_net_delta -= net;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct EntryFactorStats {
    waiting_or_open: usize,
    no_completed_entry: usize,
    quote_gap_signals: usize,
    exclude_counter: FactorPair,
    with_trend_only: FactorPair,
    exclude_grade_c: FactorPair,
    exclude_low_dim_b: FactorPair,
}

impl EntryFactorStats {
    pub(super) fn add(&mut self, signal: &PairedSignal, lane: &VariantTrade) {
        if signal.variant_has_gap(lane) {
            self.quote_gap_signals += 1;
            return;
        }
        match lane.status.as_str() {
            "pending" | "open" => self.waiting_or_open += 1,
            "closed" => self.add_closed(signal, lane),
            _ => self.no_completed_entry += 1,
        }
    }

    fn add_closed(&mut self, signal: &PairedSignal, lane: &VariantTrade) {
        let net = lane
            .fills
            .iter()
            .map(|f| f.gross_amount - f.estimated_extra_cost)
            .sum();
        let evidence = signal.entry_factor_evidence.as_ref();
        let trend = evidence.and_then(|e| e.trend.map(|t| t.alignment));
        self.exclude_counter
            .add(trend.map(|t| t != Alignment::Counter), net);
        self.with_trend_only
            .add(trend.map(|t| t == Alignment::WithTrend), net);

        let grade = evidence.and_then(|e| e.grade.as_deref());
        self.exclude_grade_c.add(grade.map(|g| g != "C级"), net);
        match grade {
            // Both alternatives rejected C before the incremental B comparison.
            Some("C级") => {}
            Some("A级") => self.exclude_low_dim_b.add(Some(true), net),
            Some("B级") => self.exclude_low_dim_b.add(
                evidence
                    .and_then(|e| e.dim_b)
                    .map(|score| score > DIM_B_MIN),
                net,
            ),
            _ => self.exclude_low_dim_b.add(None, net),
        }
    }
}
