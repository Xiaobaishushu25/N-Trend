//! Account-independent zone analysis. Each contract has its own one-based Q1
//! clock. The only inputs are finalized 15m bars and the minimum price tick.
mod native;
mod scanner;
mod selection;
use super::{
    common::ClosedHistory,
    strategy::{BarState, MarketSnapshot, StrategyAnalyzer},
};
use anyhow::{ensure, Context, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use scanner::{Row, Scanner};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{Read, Write};
#[cfg(test)]
use std::time::Instant;

pub const VERSION: &str = "T1.9.1-actual-1m";
const CHUNK: usize = 128;
const MAX_JSON: usize = 8 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
struct State {
    scanner: Scanner,
    engine: native::Engine,
}

pub(crate) struct ZoneAnalyzer {
    pub prior: Vec<u8>,
    pub history_hash: String,
}
pub(crate) struct Update {
    pub origin: String,
    pub end: String,
    pub count: usize,
    pub hash: String,
    pub checkpoint: Vec<u8>,
    pub latest: String,
    pub events: Vec<(String, String)>,
    pub reset: bool,
    pub caught_up: bool,
}

fn decode(bytes: &[u8]) -> Result<State> {
    ensure!(bytes.len() >= 32, "short zone checkpoint");
    ensure!(
        blake3::hash(&bytes[32..]).as_bytes() == &bytes[..32],
        "invalid zone checkpoint"
    );
    let mut data = Vec::new();
    ZlibDecoder::new(&bytes[32..])
        .take(MAX_JSON as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= MAX_JSON, "oversize zone state");
    Ok(serde_json::from_slice(&data)?)
}
fn encode(state: &State) -> Result<Vec<u8>> {
    let data = serde_json::to_vec(state)?;
    ensure!(data.len() <= MAX_JSON, "oversize zone state");
    let mut encoder = ZlibEncoder::new(vec![0; 32], Compression::fast());
    encoder.write_all(&data)?;
    let mut bytes = encoder.finish()?;
    let hash = blake3::hash(&bytes[32..]);
    bytes[..32].copy_from_slice(hash.as_bytes());
    Ok(bytes)
}

fn ticks(m: MarketSnapshot<'_>) -> Result<Vec<Row>> {
    let to_tick = |p: f64| -> Result<i64> {
        let q = p / m.tick;
        ensure!(
            q.is_finite() && q.abs() <= 1e10 && (q - q.round()).abs() <= 1e-5,
            "off-grid price {p} for tick {}",
            m.tick
        );
        Ok(q.round() as i64)
    };
    m.bars15
        .iter()
        .enumerate()
        .map(|(i, b)| {
            ensure!(
                i == 0 || m.bars15[i - 1].dt < b.dt,
                "unordered contract history"
            );
            let (o, h, l, c) = (
                to_tick(b.open)?,
                to_tick(b.high)?,
                to_tick(b.low)?,
                to_tick(b.close)?,
            );
            ensure!(
                l <= o.min(c) && h >= o.max(c) && h - l <= 4096,
                "invalid or excessive 15m range at {}",
                b.dt
            );
            Ok([i as i64, o, h, l, c])
        })
        .collect()
}

impl State {
    fn advance(
        &mut self,
        prefix: &[Row],
        tick: f64,
    ) -> Option<(serde_json::Value, Option<serde_json::Value>)> {
        let proposals = self.scanner.step(prefix);
        (prefix.len() >= 460).then(|| self.engine.step(prefix, tick, proposals, None))
    }
}

/// Walk finalized history with the live Q1 clock, restarting at contract boundaries.
pub(crate) fn review_history(
    m: MarketSnapshot<'_>,
    mut emit: impl FnMut(String, serde_json::Value) -> Result<()>,
) -> Result<()> {
    ensure!(
        m.state == BarState::Closed && m.tick.is_finite() && m.tick > 0.0,
        "invalid review input"
    );
    let mut rest = m.bars15;
    while !rest.is_empty() {
        let len = rest
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, b)| b.rollover)
            .map_or(rest.len(), |(i, _)| i);
        ensure!(len <= 16384, "oversized review contract");
        let (bars, tail) = rest.split_at(len);
        rest = tail;
        if len < 460 {
            continue;
        }
        let rows = ticks(MarketSnapshot::closed(m.symbol, m.tick, bars))?;
        let mut state = State::default();
        for n in 115..=len {
            if let Some((_, Some(event))) = state.advance(&rows[..n], m.tick) {
                emit(bars[n - 1].dt.to_bar_ts(), event)?;
            }
        }
    }
    Ok(())
}

/// Single conversion boundary for the monitor's integer prices. Replay and
/// execution share the stable key, side, final veto and price units.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub key: String,
    pub symbol: String,
    pub warning_ts: String,
    pub kind: String,
    pub entry: f64,
    pub stop: f64,
    pub short: bool,
    pub tick: f64,
    pub band: Option<[i64; 2]>,
    pub zone: Option<[i64; 2]>,
    pub visit: Option<usize>,
}

pub fn candidates(
    symbol: &str,
    ts: &str,
    tick: f64,
    event: &serde_json::Value,
) -> Result<Vec<Candidate>> {
    let mut result = Vec::new();
    for (route, v) in [("reaction", &event["verdict"]), ("RC5", &event["rc5"])] {
        let short = if route == "RC5" {
            if v.is_null() {
                continue;
            }
            match v["z"][0].as_i64() {
                Some(1) => true,
                Some(-1) => false,
                _ => anyhow::bail!("invalid RC5 side"),
            }
        } else {
            if v["accepted"] != true || event["conflict"] == true {
                continue;
            }
            match v["direction"].as_str() {
                Some("空") => true,
                Some("多") => false,
                _ => anyhow::bail!("invalid zone direction"),
            }
        };
        let entry = v["entry"].as_i64().context("missing zone entry")? as f64 * tick;
        let stop = v["stop"].as_i64().context("missing zone stop")? as f64 * tick;
        let risk = (entry - stop) * if short { -1. } else { 1. };
        ensure!(risk > 0. && risk.is_finite(), "invalid zone risk");
        let kind = if route == "RC5" {
            "RC5"
        } else {
            v["tags"][0].as_str().unwrap_or("区域")
        };
        result.push(Candidate {
            key: format!("{symbol}/{ts}/{kind}"),
            symbol: symbol.into(),
            warning_ts: ts.into(),
            kind: kind.into(),
            entry,
            stop,
            short,
            tick,
            zone: v["z"][1]
                .as_i64()
                .zip(v["z"][2].as_i64())
                .map(|(a, b)| [a, b]),
            band: serde_json::from_value(v["band"].clone())?,
            visit: v["visit"].as_u64().map(|x| x as usize),
        });
    }
    Ok(result)
}

impl StrategyAnalyzer for ZoneAnalyzer {
    type Output = Result<Option<Update>>;
    fn analyze(&self, market: MarketSnapshot<'_>, from: usize) -> Self::Output {
        ensure!(
            market.state == BarState::Closed && market.tick.is_finite() && market.tick > 0.0,
            "invalid Q1 input"
        );
        let last = market.bars15.last().context("empty zone history")?;
        let history =
            ClosedHistory::through(market.bars15, last.dt).context("invalid zone endpoint")?;
        ensure!(
            history.bars().len() == market.bars15.len(),
            "duplicate zone endpoint"
        );
        let bars = history.current_contract();
        ensure!(
            bars.len() <= 16384,
            "contract segment exceeds safety budget, check rollover history"
        );
        let input = MarketSnapshot::closed(market.symbol, market.tick, bars);
        let prior = if from > 0 && from <= bars.len() {
            from
        } else {
            0
        };
        let next = (prior.max(459) + CHUNK).min(bars.len());
        let cold = (459 + CHUNK).min(bars.len());
        let hashes = super::common::fingerprints(input, vec![prior, next, cold]);
        let mut state = if prior > 0 && hashes[&prior] == self.history_hash {
            decode(&self.prior)
                .ok()
                .filter(|s| s.engine.through == if prior < 460 { 0 } else { prior })
        } else {
            None
        };
        let start = if state.is_some() { prior } else { 0 };
        if start == bars.len() {
            return Ok(None);
        }
        let end = if start == 0 { cold } else { next };
        let mut state = state.take().unwrap_or_default();
        let rows = ticks(MarketSnapshot::closed(
            input.symbol,
            input.tick,
            &bars[..end],
        ))?;
        let mut latest = json!({"n":end,"warmup":460usize.saturating_sub(end),"bands":[]});
        let mut events = Vec::new();
        let mut bytes = 0;
        for n in (start + 1).max(115)..=end {
            let prefix = &rows[..n];
            let Some((view, event)) = state.advance(prefix, input.tick) else {
                continue;
            };
            latest = view;
            if let Some(e) = event {
                let payload = serde_json::to_string(&e)?;
                bytes += payload.len();
                ensure!(bytes <= MAX_JSON, "oversize zone events");
                events.push((bars[n - 1].dt.to_bar_ts(), payload));
            }
        }
        let latest = serde_json::to_string(&latest)?;
        ensure!(bytes + latest.len() <= MAX_JSON, "oversize zone output");
        Ok(Some(Update {
            origin: bars[0].dt.to_bar_ts(),
            end: bars[end - 1].dt.to_bar_ts(),
            count: end,
            hash: hashes[&end].clone(),
            checkpoint: encode(&state)?,
            latest,
            events,
            reset: start == 0,
            caught_up: end == bars.len(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::model::{Bar, DT};

    fn history() -> Vec<Bar> {
        let start = DT::from_bar_ts("2026-01-05 09:00:00").unwrap();
        (0..610)
            .map(|i| {
                let p = 1000. + ((i * 7) % 19) as f64;
                Bar {
                    dt: start.add_minutes(i * 15),
                    open: p,
                    high: p + 4.,
                    low: p - 2.,
                    close: p + 2.,
                    volume: 1.,
                    hold: 2.,
                    rollover: false,
                }
            })
            .collect()
    }
    fn fresh() -> ZoneAnalyzer {
        ZoneAnalyzer {
            prior: Vec::new(),
            history_hash: String::new(),
        }
    }
    fn snapshot(b: &[Bar]) -> MarketSnapshot<'_> {
        MarketSnapshot::closed("RB0", 1., b)
    }

    #[test]
    fn zone_rebuild_and_rollover() {
        let mut b = history();
        let mut invalid = snapshot(&b);
        invalid.state = BarState::ProvisionalLast;
        assert!(fresh().analyze(invalid, 0).is_err());
        let a = fresh().analyze(snapshot(&b[..150]), 0).unwrap().unwrap();
        let mut saved = ZoneAnalyzer {
            prior: a.checkpoint,
            history_hash: a.hash,
        };
        assert!(saved.analyze(snapshot(&b[..150]), 150).unwrap().is_none());
        saved.prior[0] ^= 1;
        assert!(
            saved
                .analyze(snapshot(&b[..150]), 150)
                .unwrap()
                .unwrap()
                .reset
        );
        saved.prior[0] ^= 1;
        b[10].high += 1.;
        assert!(
            saved
                .analyze(snapshot(&b[..151]), 150)
                .unwrap()
                .unwrap()
                .reset
        );
        b[550].rollover = true;
        let next = saved.analyze(snapshot(&b), 150).unwrap().unwrap();
        assert!(next.reset && next.caught_up && next.count == 60);
        b[560].close += 0.5;
        assert!(saved.analyze(snapshot(&b), 150).is_err());
    }

    #[test]
    fn zone_native_resume() {
        let begin = Instant::now();
        let b = history();
        let first = fresh().analyze(snapshot(&b), 0).unwrap().unwrap();
        assert_eq!(first.count, 459 + CHUNK);
        assert!(!first.caught_up);
        eprintln!(
            "cold {:?}, checkpoint {} bytes",
            begin.elapsed(),
            first.checkpoint.len()
        );
        let mut whole_events = first.events;
        let saved = ZoneAnalyzer {
            prior: first.checkpoint,
            history_hash: first.hash,
        };
        let last = saved.analyze(snapshot(&b), first.count).unwrap().unwrap();
        whole_events.extend(last.events);
        assert!(last.caught_up && !last.reset);
        let mut alt = fresh();
        let mut from = 0;
        let mut events = vec![];
        for cut in [459, 488, 610] {
            let u = alt.analyze(snapshot(&b[..cut]), from).unwrap().unwrap();
            assert_eq!(u.count, cut);
            events.extend(u.events);
            if cut == 610 {
                assert_eq!(u.latest, last.latest);
                assert_eq!(u.hash, last.hash);
            }
            from = cut;
            alt = ZoneAnalyzer {
                prior: u.checkpoint,
                history_hash: u.hash,
            };
        }
        assert_eq!(events, whole_events);
        let mut rebuilt = Vec::new();
        review_history(snapshot(&b), |ts, e| {
            rebuilt.push((ts, serde_json::to_string(&e)?));
            Ok(())
        })
        .unwrap();
        assert_eq!(rebuilt, whole_events);
        let start = Instant::now();
        for _ in 0..50 {
            assert!(alt.analyze(snapshot(&b), from).unwrap().is_none());
        }
        eprintln!(
            "unchanged mean {:?}, checkpoint {} bytes",
            start.elapsed() / 50,
            alt.prior.len()
        );
        let start = Instant::now();
        let mut extended = b;
        let mut tail = extended.last().unwrap().clone();
        tail.dt = tail.dt.add_minutes(15);
        extended.push(tail);
        let single = alt.analyze(snapshot(&extended), from).unwrap().unwrap();
        assert!(!single.reset && single.count == from + 1);
        eprintln!(
            "single {:?}, checkpoint {} bytes",
            start.elapsed(),
            single.checkpoint.len()
        );
    }
}
