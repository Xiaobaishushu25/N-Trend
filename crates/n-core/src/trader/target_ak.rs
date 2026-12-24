//! P3 V6 opening extension and paired P2 observations. Only the live lane
//! may suppress target_s1 or tighten a managed position's protection.
use super::{ExecutionEngine, ExecutionState, ManagedPosition, StrategyDefinition, TradeRecord};
use crate::{
    fetch::kline::Kline,
    session::SessionCalendar,
    trader::{
        candidates::{self, p3, p4},
        model::ExecutionQuote,
        shadow_market::{is_session_bar, is_trading_instant, QuoteGap, BAR_GRACE},
    },
};
use chrono::Timelike;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

const BAR: i64 = 300;
const IMPULSE_R: f64 = 0.24357569114602456;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Lane {
    Live,
    Opening,
    Impulse,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Book(BTreeMap<String, Sample>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Sample {
    lane: Lane,
    instrument: String,
    symbol: String,
    sign: f64,
    risk: f64,
    tick: f64,
    target: f64,
    triggered: i64,
    trigger_price: f64,
    opening: Option<Opening>,
    impulse_r: Option<f64>,
    stop: f64,
    last_bar: i64,
    #[serde(default)]
    history_late: bool,
    tightened_at: Option<i64>,
    last_quote: i64,
    deadline: Option<i64>,
    exit: Option<(i64, f64)>,
    invalid: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Opening {
    session: i64,
    first_at: i64,
    previous: f64,
    first: f64,
}

// Never restore a partially observed pre-trigger tape after a restart.
#[derive(Clone, Default)]
pub(super) struct Market {
    closes: HashMap<String, (i64, f64)>,
    windows: HashMap<String, Window>,
}

#[derive(Clone, Default)]
struct Window {
    session: Option<i64>,
    opening: Option<Opening>,
    tape: VecDeque<(i64, f64)>,
    instrument: String,
}

fn symbol(exchange: &str, contract: &str) -> String {
    let exchange = exchange.to_ascii_uppercase();
    let code = if exchange == "CZCE" {
        contract.to_ascii_uppercase()
    } else {
        contract.to_ascii_lowercase()
    };
    format!("{exchange}.{code}")
}

fn main_open(at: i64) -> Option<i64> {
    let local = candidates::local(at);
    let seconds = i64::from(local.minute() * 60 + local.second());
    (matches!(local.hour(), 9 | 21) && seconds <= 60).then_some(at - seconds)
}

fn eligible(d: &StrategyDefinition) -> bool {
    d.strategy_id == candidates::P2 || (d.strategy_id == p3::ID && d.code_version == p3::V6)
}

impl Window {
    fn interrupt(&mut self) {
        self.tape.clear();
        self.opening = None;
    }

    fn observe(
        &mut self,
        q: &ExecutionQuote,
        previous: Option<(i64, f64)>,
        opened: i64,
        sign: f64,
        target: f64,
    ) {
        let at = q.timestamp;
        let session = SessionCalendar::get(&q.instrument_id);
        if !is_trading_instant(&session, at) {
            self.interrupt();
            return;
        }
        if let Some(&(last, _)) = self.tape.back() {
            if at < last {
                self.interrupt();
                return;
            }
            if at - last > 15 {
                self.tape.clear();
            }
        }
        if let Some(start) = main_open(at) {
            if self.session != Some(start) {
                self.session = Some(start);
                self.opening = None;
                if let Some((end, close)) = previous {
                    // Use the actual delivery contract's last completed session,
                    // never settlement, a main alias, or an earlier stale close.
                    if at - start < 3
                        && opened < start
                        && end < start
                        && start - end <= 35 * 86400
                        && (q.last - close) * sign > 0.
                        && (target - q.last) * sign > 0.
                        && !(end + BAR..=start)
                            .step_by(BAR as usize)
                            .any(|t| is_session_bar(&session, t))
                    {
                        self.opening = Some(Opening {
                            session: start,
                            first_at: at,
                            previous: close,
                            first: q.last,
                        });
                    }
                }
            }
        } else {
            self.opening = None;
        }
        if self.tape.back().is_some_and(|p| p.0 == at) {
            self.tape.pop_back();
        }
        self.tape.push_back((at, q.last));
        while self.tape.get(1).is_some_and(|p| p.0 <= at - 60) {
            self.tape.pop_front();
        }
    }

    fn impulse(&self, at: i64, sign: f64, risk: f64) -> Option<f64> {
        if main_open(at).is_some() || self.tape.front()?.0 > at - 60 {
            return None;
        }
        let before = self.tape.iter().rev().find(|p| p.0 <= at - 30)?.1;
        let r = (self.tape.back()?.1 - before) * sign / risk;
        (r >= IMPULSE_R).then_some(r)
    }
}

impl ExecutionState {
    // Returns (suppress this fixed target, persist newly armed state).
    pub(super) fn observe_target_ak(
        &mut self,
        pos: &ManagedPosition,
        d: &StrategyDefinition,
        q: &ExecutionQuote,
        fresh: bool,
        target: bool,
    ) -> (bool, bool) {
        if !eligible(d) || self.closes.contains_key(&pos.id) {
            return (false, false);
        }
        if let Some(sample) = self.target_ak.0.get(&pos.id) {
            return (
                target && sample.lane == Lane::Live && d.strategy_id == p3::ID,
                false,
            );
        }
        if !fresh
            || pos.volume != 1
            || !pos.is_strategy_evaluation_included()
            || pos.lot1_closed
            || !(pos.risk > 0. && pos.risk.is_finite() && pos.current_stop_price > 0.)
        {
            return (false, false);
        }
        if d.strategy_id == p3::ID && main_open(q.timestamp).is_none() {
            return (false, false);
        }
        let Ok(opened) = candidates::parse_time(&pos.open_ts) else {
            return (false, false);
        };
        let sign = if pos.direction == "up" { 1. } else { -1. };
        let key = symbol(&q.exchange_id, &q.instrument_id);
        let w = self
            .ak_market
            .windows
            .entry(pos.id.clone())
            .or_insert_with(|| Window {
                instrument: pos.instrument_id.clone(),
                ..Default::default()
            });
        w.observe(
            q,
            self.ak_market.closes.get(&key).copied(),
            opened,
            sign,
            pos.target_price,
        );
        if !target {
            return (false, false);
        }
        let impulse_r = w.impulse(q.timestamp, sign, pos.risk);
        let lane = match (d.strategy_id.as_str(), w.opening, impulse_r) {
            (p3::ID, Some(_), _) => Lane::Live,
            (candidates::P2, Some(_), _) => Lane::Opening,
            (candidates::P2, None, Some(_)) => Lane::Impulse,
            _ => return (false, false),
        };
        let deadline = if lane == Lane::Live {
            None
        } else {
            serde_json::from_value::<candidates::Parameters>(d.parameters.clone())
                .ok()
                .and_then(|params| params.shadow_deadline(&pos.instrument_id, opened))
        };
        self.target_ak.0.insert(
            pos.id.clone(),
            Sample {
                lane,
                instrument: pos.instrument_id.clone(),
                symbol: key,
                sign,
                risk: pos.risk,
                tick: q.tick,
                target: pos.target_price,
                triggered: q.timestamp,
                trigger_price: q.last,
                opening: w.opening,
                impulse_r,
                stop: pos.current_stop_price,
                last_bar: q.timestamp - q.timestamp.rem_euclid(BAR),
                history_late: false,
                tightened_at: None,
                last_quote: q.timestamp,
                deadline,
                exit: None,
                invalid: None,
            },
        );
        (lane == Lane::Live, true)
    }

    pub(super) fn interrupt_target_ak(&mut self, reason: &str, gap: &QuoteGap<'_>) {
        for w in self.ak_market.windows.values_mut() {
            if let Some(&(at, _)) = w.tape.back() {
                if gap.affects(&w.instrument, at, None) {
                    w.interrupt();
                }
            }
        }
        self.target_ak.modify(|book| {
            let mut changed = false;
            for row in book.0.values_mut().filter(|r| r.watching()) {
                if gap.affects(&row.instrument, row.triggered, Some(row.last_quote)) {
                    row.invalid = Some(reason.into());
                    changed = true;
                }
            }
            changed
        });
    }

    pub(super) fn advance_ak_shadows(
        &mut self,
        quotes: &HashMap<String, ExecutionQuote>,
        now: i64,
    ) -> bool {
        self.ak_market
            .windows
            .retain(|id, _| self.positions.get(id).is_some_and(|p| !p.is_closed));
        let mut finished = false;
        self.quote_observations_dirty |= self.target_ak.modify(|book| {
            let mut changed = false;
            for row in book.0.values_mut().filter(|r| r.watching()) {
                for q in quotes.values() {
                    if !q.instrument_id.eq_ignore_ascii_case(&row.instrument)
                        || !q.valid_at(now)
                        || q.timestamp < row.last_quote.max(row.last_bar)
                        || symbol(&q.exchange_id, &q.instrument_id) != row.symbol
                    {
                        continue;
                    }
                    changed |= row.last_quote != q.timestamp;
                    row.last_quote = q.timestamp;
                    if row.try_shadow_exit(q) {
                        finished = true;
                        changed = true;
                        break;
                    }
                }
            }
            changed
        });
        finished
    }
}

impl Sample {
    fn watching(&self) -> bool {
        self.lane != Lane::Live && self.exit.is_none() && self.invalid.is_none()
    }

    fn try_shadow_exit(&mut self, q: &ExecutionQuote) -> bool {
        let due = self.deadline.is_some_and(|at| q.timestamp >= at);
        if !due && (q.last - self.stop) * self.sign > 0. {
            return false;
        }
        let price = if self.sign > 0. { q.bid } else { q.ask };
        if (q.lower..=q.upper).contains(&price) {
            self.exit = Some((q.timestamp, price));
        } else {
            self.invalid = Some("missing_opposite_price".into());
        }
        true
    }

    fn on_bars(&mut self, bars: &BTreeMap<i64, &Kline>, now: i64) -> bool {
        let session = SessionCalendar::get(&self.instrument);
        let old = self.last_bar;
        let was_late = self.history_late;
        for end in (old + BAR..=now).step_by(BAR as usize) {
            if !is_session_bar(&session, end) {
                continue;
            }
            let Some(bar) = bars.get(&end) else {
                if now - end > BAR_GRACE && self.watching() {
                    self.invalid = Some("missing_bar".into());
                    return true;
                }
                // A live position retains its last protection. Never invent
                // a bar or backdate a fill on recovery.
                if now - end <= BAR_GRACE {
                    break;
                }
                if !self.history_late {
                    tracing::warn!(contract=%self.symbol, end, "P3 开盘 AK 缺少已收盘的 5 分钟线，保留现有保护价");
                    self.history_late = true;
                }
                continue;
            };
            self.history_late = false;
            self.last_bar = end;
            if (bar.close - bar.open) * self.sign >= 0. {
                continue;
            }
            let extreme = if self.sign > 0. { bar.low } else { bar.high };
            let candidate = if self.sign > 0. {
                ((extreme / self.tick + 1e-8).floor() - 1.) * self.tick
            } else {
                ((extreme / self.tick - 1e-8).ceil() + 1.) * self.tick
            };
            if candidate.is_finite() && candidate > 0. && (candidate - self.stop) * self.sign > 1e-8
            {
                self.stop = candidate;
                self.tightened_at = Some(end);
            }
        }
        self.last_bar != old || was_late != self.history_late
    }
}

impl Book {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn live_status(&self, id: &str) -> Option<&'static str> {
        let row = self.0.get(id).filter(|r| r.lane == Lane::Live)?;
        Some(if row.history_late {
            "late"
        } else if row.tightened_at.is_some() {
            "protected"
        } else {
            "waiting"
        })
    }

    pub(super) fn tightened_live(&self, id: &str) -> bool {
        self.0
            .get(id)
            .is_some_and(|r| r.lane == Lane::Live && r.tightened_at.is_some())
    }
    pub(super) fn contracts(&self) -> impl Iterator<Item = &str> {
        self.0
            .values()
            .filter(|r| r.watching())
            .map(|r| r.instrument.as_str())
    }
    pub(super) fn has_shadows(&self) -> bool {
        self.0.values().any(|r| r.lane != Lane::Live)
    }
    pub(super) fn summary(&self, history: &[TradeRecord]) -> Value {
        // Only trades with an AK record can contribute to either lane.
        let actual: HashMap<_, _> = history
            .iter()
            .filter(|r| self.0.contains_key(&r.condition_order_id))
            .map(|r| (r.condition_order_id.as_str(), r))
            .collect();
        let summarize = |lane| {
            let (mut count, mut active, mut invalid, mut paired, mut better, mut worse) =
                (0, 0, 0, 0, 0, 0);
            let (mut sum, mut amount) = (0., 0.);
            for (id, r) in self.0.iter().filter(|(_, r)| r.lane == lane) {
                count += 1;
                let trade = actual.get(id.as_str());
                if r.invalid.is_some()
                    || trade.is_some_and(|t| {
                        t.exit_reason != "target_s1"
                            || !t.is_strategy_evaluation_included()
                            || t.volume != 1
                            || !t.instrument_id.eq_ignore_ascii_case(&r.instrument)
                    })
                {
                    invalid += 1;
                    continue;
                }
                let (Some((_, price)), Some(t)) = (r.exit, trade) else {
                    active += 1;
                    continue;
                };
                let points = (price - t.exit_price) * r.sign;
                let delta = points / r.risk;
                paired += 1;
                better += i32::from(delta > 1e-8);
                worse += i32::from(delta < -1e-8);
                sum += delta;
                amount += points * crate::precision::effective_multiplier(&r.instrument, "");
            }
            json!({"count":count,"active":active,"invalid":invalid,"paired":paired,"better":better,"worse":worse,
                "total_delta_r":sum,"mean_delta_r":(paired>0).then(||sum/paired as f64),"delta_yuan":amount})
        };
        json!({"opening":summarize(Lane::Opening),"impulse":summarize(Lane::Impulse),"impulse_threshold_r":IMPULSE_R})
    }
}

impl ExecutionEngine {
    pub async fn target_ak_history_symbols(&self) -> BTreeSet<String> {
        let s = self.state.lock().await;
        let mut symbols: BTreeSet<_> = s
            .target_ak
            .0
            .values()
            .filter(|r| r.watching())
            .map(|r| r.symbol.clone())
            .collect();
        for p in s
            .positions
            .values()
            .filter(|p| !p.is_closed && !s.closes.contains_key(&p.id))
        {
            let Some(f) = s
                .conditions
                .get(&p.condition_order_id)
                .and_then(|c| c.frozen.as_ref())
            else {
                continue;
            };
            if !eligible(&f.definition) {
                continue;
            }
            if let Some(row) = s.target_ak.0.get(&p.id) {
                symbols.insert(row.symbol.clone());
                continue;
            }
            let exchange = s
                .quote_for(&p.instrument_id)
                .map(|q| q.exchange_id.as_str())
                .filter(|x| !x.is_empty())
                .or_else(|| {
                    s.orders
                        .values()
                        .filter(|o| {
                            o.condition_id == p.condition_order_id && o.request.offset == "open"
                        })
                        .find_map(|o| o.request.exchange_id.as_deref().filter(|x| !x.is_empty()))
                });
            if let Some(exchange) = exchange {
                symbols.insert(symbol(exchange, &p.instrument_id));
            }
        }
        symbols
    }

    // Raw TQ 5m bars have end labels. The caller discards forming bars at
    // fetch time so a cached partial bar cannot mature into a confirmed one.
    pub async fn on_target_ak_history(&self, key: &str, raw: &[Kline]) -> anyhow::Result<()> {
        let now = self.now_utc().timestamp();
        let mut bars = BTreeMap::new();
        for b in raw {
            let end = candidates::parse_time(&b.datetime)?;
            if end > now {
                continue;
            }
            anyhow::ensure!(
                end.rem_euclid(BAR) == 0
                    && b.low > 0.
                    && b.low <= b.open
                    && b.low <= b.close
                    && b.high.is_finite()
                    && b.high >= b.open
                    && b.high >= b.close,
                "无效的 5m K 线"
            );
            anyhow::ensure!(bars.insert(end, b).is_none(), "重复的 5m K 线");
        }
        let Some((_, instrument)) = key.split_once('.') else {
            return Ok(());
        };
        let session = SessionCalendar::get(instrument);
        let mut state = self.state.lock().await;
        let s = &mut *state;
        if let Some((&end, b)) = bars.iter().rev().find(|(end, _)| {
            let t = candidates::local(**end);
            session.is_session_close(t.hour(), t.minute()) && is_session_bar(&session, **end)
        }) {
            s.ak_market.closes.insert(key.into(), (end, b.close));
        }
        let quote = s
            .quote_for(instrument)
            .filter(|q| q.valid_at(now) && symbol(&q.exchange_id, &q.instrument_id) == key)
            .cloned();
        let mut stops = vec![];
        let changed = s.target_ak.modify(|book| {
            let mut changed = false;
            for (id, r) in book.0.iter_mut().filter(|(_, r)| r.symbol == key) {
                if r.lane == Lane::Live {
                    if !s.positions.get(id).is_some_and(|p| {
                        !p.is_closed && p.instrument_id.eq_ignore_ascii_case(instrument)
                    }) || s.closes.contains_key(id)
                    {
                        continue;
                    }
                } else if !r.watching() {
                    continue;
                }
                if r.on_bars(&bars, now) {
                    changed = true;
                    if r.lane == Lane::Live && r.tightened_at.is_some() {
                        stops.push((id.clone(), r.stop, r.sign));
                    } else if r.watching() {
                        if let Some(q) = quote
                            .as_ref()
                            .filter(|q| q.timestamp >= r.last_quote.max(r.last_bar))
                        {
                            r.try_shadow_exit(q);
                        }
                    }
                }
            }
            changed
        });
        for (id, stop, sign) in stops {
            let p = s.positions.get_mut(&id).unwrap();
            if (stop - p.current_stop_price) * sign <= 0. {
                continue;
            }
            p.current_stop_price = stop;
            if quote.as_ref().is_some_and(|q| {
                q.timestamp >= s.target_ak.0[&id].last_bar && (q.last - stop) * sign <= 0.
            }) {
                Self::latch_exit(s, &id, p4::AK_STOP, stop, true);
            }
        }
        if changed {
            self.save(s)?;
        }
        Ok(())
    }
}
