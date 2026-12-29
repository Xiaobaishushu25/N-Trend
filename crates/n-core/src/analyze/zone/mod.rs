//! T1.8.2-eng.1 observation only. Each contract has its own one-based Q1
//! clock. The only inputs are finalized 15m bars and the minimum price tick.
mod scanner;
use super::{
    common::ClosedHistory,
    strategy::{BarState, MarketSnapshot, StrategyAnalyzer},
};
use anyhow::{anyhow, ensure, Context, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use scanner::{Row, Scanner};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const VERSION: &str = "T1.8.2-eng.1";
const CHUNK: usize = 128;
const MAX_JSON: usize = 8 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
struct State {
    scanner: Scanner,
    js: Value,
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

// Fixed, bundled source. No paths or profile variables are supplied by the
// research checkout. JSON is a quoted string literal, never executable input.
fn kernel(input: &[u8]) -> Result<Value> {
    ensure!(input.len() <= MAX_JSON, "zone kernel input too large");
    let mut cmd = Command::new("node");
    cmd.args(["--max-old-space-size=96", "-"])
        .env_remove("NODE_OPTIONS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .spawn()
        .context("Q1 observation requires node on PATH")?;
    let mut stdin = std::io::BufWriter::new(child.stdin.take().unwrap());
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let started = Instant::now();
    std::thread::scope(|scope| -> Result<Value> {
        let send = scope.spawn(move || -> Result<()> {
            stdin.write_all(
                concat!(
                    include_str!("kernel.cjs"),
                    "\n",
                    include_str!("observe.cjs"),
                    "\nprocess.stdout.write(JSON.stringify(observe(JSON.parse("
                )
                .as_bytes(),
            )?;
            serde_json::to_writer(&mut stdin, std::str::from_utf8(input)?)?;
            stdin.write_all(b"))))\n")?;
            stdin.flush()?;
            Ok(())
        });
        let recv = scope.spawn(move || {
            let mut bytes = vec![];
            stdout
                .take(MAX_JSON as u64 + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let error = scope.spawn(move || {
            let mut text = String::new();
            let _ = stderr.take(2048).read_to_string(&mut text);
            text
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < Duration::from_secs(20) => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(anyhow!("zone worker timeout or lost process"));
                }
            }
        };
        ensure!(
            status.success(),
            "zone kernel failed: {}",
            error.join().unwrap_or_default()
        );
        send.join()
            .map_err(|_| anyhow!("zone input worker failed"))??;
        let output = recv.join().map_err(|_| anyhow!("zone reader failed"))??;
        ensure!(output.len() <= MAX_JSON, "zone kernel output too large");
        Ok(serde_json::from_slice(&output)?)
    })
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
                .filter(|s| prior < 460 || s.js["through"].as_u64() == Some(prior as u64))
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
        let mut pools = Vec::with_capacity(CHUNK);
        for n in (start + 1).max(115)..=end {
            let proposals = state.scanner.step(&rows[..n]);
            if n >= 460 {
                pools.push(proposals)
            }
        }
        let mut events = Vec::new();
        let latest = if end < 460 {
            json!({"n":end,"warmup":460-end,"bands":[]})
        } else {
            #[derive(Serialize)]
            struct Request<'a> {
                tick: f64,
                b: &'a [Row],
                pools: &'a [Vec<scanner::Proposal>],
                state: &'a Value,
            }
            let payload = serde_json::to_vec(&Request {
                tick: input.tick,
                b: &rows,
                pools: &pools,
                state: &state.js,
            })?;
            let mut result = kernel(&payload)?;
            state.js = result["state"].take();
            ensure!(
                state.js["through"].as_u64() == Some(end as u64),
                "incomplete Q1 state"
            );
            for e in result["events"].as_array().context("missing zone events")? {
                let n = e["n"].as_u64().context("missing zone index")? as usize;
                ensure!(n > start && n <= end, "event outside zone prefix");
                events.push((bars[n - 1].dt.to_bar_ts(), serde_json::to_string(e)?));
            }
            result["latest"].take()
        };
        Ok(Some(Update {
            origin: bars[0].dt.to_bar_ts(),
            end: bars[end - 1].dt.to_bar_ts(),
            count: end,
            hash: hashes[&end].clone(),
            checkpoint: encode(&state)?,
            latest: serde_json::to_string(&latest)?,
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
    #[ignore = "requires Node on PATH"]
    fn zone_worker_resume() {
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
