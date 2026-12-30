//! T1.8.1 protection.cjs. All prices are integer ticks normalized to short.
//! Rebuild from the fill on a new closed bar, so a restart needs no second cursor.
use crate::analyze::model::Bar;
use anyhow::{ensure, Result};

#[derive(Clone, Copy)]
struct Candle {
    o: i64,
    h: i64,
    l: i64,
    c: i64,
}
pub(crate) struct Update {
    pub stop: f64,
    pub crossed: bool,
}

pub(crate) fn trace(
    bars: &[Bar],
    at: usize,
    short: bool,
    tick: f64,
    fill: f64,
    stop: f64,
    band: Option<[i64; 2]>,
) -> Result<Update> {
    ensure!(
        at < bars.len() && tick.is_finite() && tick > 0.,
        "invalid protection input"
    );
    let s = if short { 1 } else { -1 };
    let price = |p: f64| -> Result<i64> {
        let q = p / tick;
        ensure!(
            q.is_finite() && q.abs() < 1e10 && (q - q.round()).abs() < 1e-5,
            "off-grid zone protection"
        );
        Ok(s * q.round() as i64)
    };
    let entry = price(fill)?;
    let mut guard = price(stop)?;
    let risk = guard - entry;
    ensure!(risk > 0, "invalid protection risk");
    let band = band.map(|[lo, hi]| if short { (hi, lo) } else { (-lo, -hi) });
    let mut first = None::<i64>;
    let mut bounce = false;
    let mut structure = i64::MIN;
    let mut p2 = false;
    let mut impulse = None::<(i64, i64)>;
    let mut pull = None::<(usize, i64, i64)>;
    let (mut protected, mut broken, mut rolling, mut armed) = (false, false, false, false);
    let mut retest = None::<i64>;
    let mut history = std::collections::VecDeque::<Candle>::with_capacity(23);
    for (k, b) in bars.iter().enumerate().skip(at.saturating_sub(23)) {
        let (mut h, l) = if short {
            (price(b.high)?, price(b.low)?)
        } else {
            (price(b.low)?, price(b.high)?)
        };
        let (o, c) = (price(b.open)?, price(b.close)?);
        if k == at {
            h = h.min(guard - 1)
        }
        if k >= at {
            if h >= guard {
                return Ok(Update {
                    stop: (guard * s) as f64 * tick,
                    crossed: true,
                });
            }
            if let Some((near, far)) = band {
                if !broken {
                    if !protected && l <= near && entry - c >= risk && c < o {
                        protected = true;
                        if c >= far {
                            guard = guard.min(h + 1)
                        }
                    }
                    if protected && c < far {
                        broken = true;
                        guard = guard.min(near.max(h) + 1)
                    }
                } else if h >= far || retest.is_some() {
                    let peak = h.max(retest.unwrap_or(h));
                    retest = Some(peak);
                    if c < far {
                        guard = guard.min(peak + 1);
                        retest = None
                    }
                }
            } else {
                if !armed && impulse.is_none() && !p2 && entry - c < risk {
                    if let Some(low) = first.as_mut() {
                        structure = structure.max(h);
                        if !bounce {
                            *low = (*low).min(l);
                            bounce = c > o && 2 * (c - *low) >= risk;
                        } else if entry - l >= risk {
                            guard = guard.min(structure + 1);
                            p2 = true
                        }
                    } else if entry - l >= risk {
                        first = Some(l)
                    }
                }
                if let Some((anchor, low)) = impulse {
                    if pull.is_none() && c > o && history.back().is_some_and(|b| c > b.c) {
                        pull = Some((k, h, l.min(low)))
                    }
                    if let Some((start, peak, trough)) = pull {
                        let peak = peak.max(h);
                        if k > start && l < trough && c < anchor {
                            guard = guard.min(peak + 1);
                            impulse = Some((c, l));
                            pull = None;
                        } else {
                            pull = Some((start, peak, trough.min(l)))
                        }
                    } else {
                        impulse = Some(if c < anchor {
                            (c, l)
                        } else {
                            (anchor, low.min(l))
                        })
                    }
                } else if entry - c >= risk && c < o {
                    guard = guard.min(h + 1);
                    impulse = Some((c, l))
                }
            }
            rolling |= entry - c >= 3 * risk;
            if rolling && history.len() >= 4 {
                guard = guard.min(history.iter().rev().take(4).fold(h, |a, b| a.max(b.h)) + 1);
            }
            if armed && k >= at + 3 && history.len() == 23 && c > o {
                let mut ranges = [0; 23];
                for (v, b) in ranges.iter_mut().zip(&history) {
                    *v = b.h - b.l
                }
                let v = *ranges.select_nth_unstable(11).1;
                if 2 * (c - o) >= v {
                    let mut rejected = 0;
                    let (mut peak, mut body) = (i64::MIN, i64::MIN);
                    for j in 20..23 {
                        let x = history[j];
                        let prior = (j - 3..j).map(|m| history[m].l).min().unwrap();
                        let wick = x.o.min(x.c) - x.l;
                        if x.l <= prior + 1
                            && wick >= 1.max((x.o - x.c).abs())
                            && 10 * wick >= 3 * v
                        {
                            rejected += 1
                        }
                        peak = peak.max(x.h);
                        body = body.max(x.o.max(x.c));
                    }
                    if rejected >= 2 && c >= body && c <= peak && peak + 1 < entry {
                        guard = guard.min(peak + 1)
                    }
                }
            }
            armed |= entry - c >= risk;
        }
        if history.len() == 23 {
            history.pop_front();
        }
        history.push_back(Candle { o, h, l, c });
    }
    Ok(Update {
        stop: (guard * s) as f64 * tick,
        crossed: false,
    })
}
