//! Reaction 02. All prices are integer ticks normalized to a short while
//! checking distances. Visits are keyed by edges, not by the current role.
use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Visit {
    from: i64,
    start: usize,
    inside: bool,
    shallow: i64,
    done: bool,
    away: u8,
    depth: i64,
    touch: Option<usize>,
    break_side: i64,
    retest: bool,
    peak: Option<usize>,
    tight: bool,
}
type Visits = Vec<([i64; 2], Visit)>;

#[derive(Default)]
struct Decision {
    zone: [i64; 3],
    gap: i64,
    side: i64,
    visit: Option<usize>,
    kind: &'static str,
    state: &'static str,
    reason: String,
    valid: &'static str,
    retest: bool,
    entry: Option<i64>,
    stop: Option<i64>,
    space: Option<i64>,
    obstacle: bool,
    replacement: bool,
    blocked: bool,
}
impl Decision {
    fn key(&self) -> [i64; 2] {
        [self.zone[1], self.zone[2]]
    }
    fn signal(&self) -> bool {
        self.state.starts_with("考虑")
    }
    fn finish(&mut self, state: &'static str, why: impl Into<String>) {
        self.state = state;
        self.reason = why.into()
    }
    fn priority(&self, c: i64) -> (u8, bool, i64, i64) {
        let rank = match self.state {
            "考虑做多" | "考虑做空" => 0,
            _ if self.replacement => 1,
            "待复核" => 2,
            "放弃" => 3,
            "等进区" => 4,
            "等确认" => 5,
            "观察" => 6,
            "等接近" => 7,
            _ => 8,
        };
        (
            rank,
            self.valid.is_empty(),
            (self.zone[1] - c).max(c - self.zone[2]).max(0),
            self.gap,
        )
    }
}
fn atr14(b: &[Row], end: usize) -> i64 {
    (end - 14..end)
        .map(|k| b[k][2].max(b[k - 1][4]) - b[k][3].min(b[k - 1][4]))
        .sum()
}
fn min_body(v: i64) -> i64 {
    ((v + 4) / 5).max(1)
}
fn minimum(half: i64, tr: i64) -> i64 {
    half.max((3 * tr + 70) / 140)
}

#[derive(Clone, Copy)]
struct Candle {
    o: i64,
    h: i64,
    l: i64,
    c: i64,
}
impl Candle {
    fn new([_, o, h, l, c]: Row, s: i64) -> Self {
        let [l, h] = bounds([l, h], s);
        Self {
            o: s * o,
            h,
            l,
            c: s * c,
        }
    }
    fn body(self) -> i64 {
        (self.o - self.c).abs()
    }
}
enum Exit {
    Same(i64),
    Skipped,
    Depart {
        sum: i64,
        depth: i64,
        required: i64,
        delay: usize,
        waiting: bool,
    },
}
impl Context<'_> {
    fn departure(&self, key: [i64; 2], s: i64, half: i64) -> Option<Exit> {
        let b = self.b;
        let end = b.len() - 1;
        let [edge, far] = bounds(key, s);
        let depth = edge - s * b[end][4];
        let sum = atr14(b, end);
        let required = minimum(half, sum);
        let (mut start, mut waiting, mut forward) = (end, false, false);
        while s * b[start - 1][4] < edge {
            start -= 1;
            if !self.history.has(start, key) {
                return None;
            }
            let d = edge - s * b[start][4];
            let tr = atr14(b, start);
            let body = s * (b[start][1] - b[start][4]);
            if !forward && body > 0 {
                forward = body >= min_body(vol(b, start))
            }
            if d * 14 > tr {
                return None;
            }
            if tr > 0 && d >= minimum(half, tr) {
                if forward {
                    return None;
                }
                waiting = true;
            }
        }
        let directional = s * (b[end][1] - b[end][4]) > 0;
        if !directional && !waiting && depth < required {
            return None;
        }
        let mut entered = false;
        let mut returned = 0;
        for k in (0..=end).rev() {
            let [_, _, h, l, c] = b[k];
            if k < start - 1 && !self.history.has(k + 1, key) {
                break;
            }
            if k < start && outside(c, key) != 0 {
                if s * c < edge {
                    let mut unfinished = false;
                    for j in (15..=k).rev() {
                        if !self.history.has(j + 1, key) {
                            break;
                        }
                        let p = s * b[j][4];
                        if p > far {
                            unfinished = true;
                            break;
                        }
                        if p < edge && edge - p >= minimum(half, atr14(b, j)) {
                            break;
                        }
                    }
                    if !unfinished {
                        return directional.then_some(Exit::Same(returned));
                    }
                }
                break;
            }
            if l < key[1] && h > key[0] {
                entered = true;
                returned = returned.max((if s == 1 { h } else { -l }) - edge);
            }
        }
        if !entered {
            return directional.then_some(Exit::Skipped);
        }
        Some(Exit::Depart {
            sum,
            depth,
            required,
            delay: end - start,
            waiting,
        })
    }
}

struct Price {
    a: Candle,
    c: Candle,
    v: i64,
    // Sum of fourteen true ranges and close beyond edge, for D only.
    direct: Option<(i64, i64)>,
}
impl Price {
    fn apply(&self, r: &mut Decision, targets: &[Target]) {
        let Self { a, c, v, direct } = *self;
        let s = r.side;
        let [edge, far] = bounds(r.key(), s);
        let entry = if direct.is_some() { c.o.min(c.c) } else { c.l } - 1;
        let stop = if direct.is_some() {
            far.min(c.h)
        } else {
            far.max(a.h).max(c.h)
        } + 1;
        let risk = stop - entry;
        r.entry = Some(s * entry);
        r.stop = Some(s * stop);
        let wick = c.o.min(c.c) - c.l;
        let consider = if s == 1 {
            "考虑做空"
        } else {
            "考虑做多"
        };
        let evaluate = |target: Option<Target>| -> (&'static str, String, bool) {
            if direct.is_none() && wick > 0 && 2 * wick >= 3 * c.body() && 2 * wick >= v {
                return ("待复核", "确认线反向长影，保留形态，暂缓判断".into(), false);
            }
            if risk <= 0 || stop <= c.c {
                return ("待定", "止损参考应在当前收盘的风险侧".into(), false);
            }
            if let Some((sum, depth)) = direct {
                if 14 * depth > sum {
                    return ("放弃", "超过 1 ATR，不追价".into(), false);
                }
                if c.body() as f64 > 1.5 * (sum as f64 / 14.) {
                    return (
                        "放弃",
                        format!("实体 {} 跳，超过 1.5 ATR，不追价", c.body()),
                        false,
                    );
                }
            }
            if let Some(t) = target {
                let space = entry - bounds(t.core, s)[1];
                if space < risk {
                    return (
                        "放弃",
                        if space <= 0 {
                            "参考入场已到或越过目标"
                        } else {
                            "目标空间不足 1∶1"
                        }
                        .into(),
                        true,
                    );
                }
                return (consider, "目标空间达到 1∶1".into(), false);
            }
            if let Some((sum, depth)) = direct {
                return (
                    consider,
                    if 28 * depth > sum {
                        "未超过 1 ATR，目标未定"
                    } else {
                        "小幅突破，无明确目标"
                    }
                    .into(),
                    false,
                );
            }
            if 4 * c.body() > 5 * v {
                return ("放弃", "无明确目标，确认线实体过大，等回访".into(), false);
            }
            (consider, "无明确目标，暂以实体大小限制追价".into(), false)
        };
        let screen = |all: &[Target]| {
            let target = nearest(all, s, edge);
            let (state, reason, veto) = evaluate(target);
            if direct.is_some()
                && state == "放弃"
                && target.is_some_and(|t| t.local && entry - bounds(t.core, s)[1] < risk)
                && !all.iter().any(|t| !t.local && bounds(t.core, s)[1] < edge)
            {
                let (next, why, _) = evaluate(None);
                if next != "放弃" {
                    let [lo, hi] = target.unwrap().core;
                    return (
                        next,
                        format!("{why} · 方案 A 障碍仅提示 {lo}～{hi}（跳）"),
                        None,
                        false,
                    );
                }
            }
            (state, reason, target, veto)
        };
        let (mut state, mut why, mut target, veto) = screen(targets);
        if veto && target.is_some_and(|t| t.weak) {
            let keep: Vec<_> = targets
                .iter()
                .copied()
                .filter(|t| !t.weak || entry - bounds(t.core, s)[1] >= risk)
                .collect();
            (state, why, target, _) = screen(&keep);
            why.push_str(" · 结构弱化区不拦截");
        }
        r.space = target.map(|t| entry - bounds(t.core, s)[1]);
        r.obstacle = target.is_some_and(|t| targets.iter().any(|a| a.local && a.core == t.core));
        if direct.is_none() && edge - entry > 2 * v {
            if state == consider {
                state = "放弃"
            }
            why.push_str(&format!(
                " · R 挂单离框 {} 跳，超过 2V（{} 跳）",
                edge - entry,
                2 * v
            ))
        }
        r.finish(state, why)
    }
}

fn recovery(b: &[Row], start: usize, s: i64) -> Option<(usize, i64, bool)> {
    let first = if start > 0 && s * (b[start][4] - b[start][1]) <= 0 {
        start - 1
    } else {
        start
    };
    let mut anchor: Option<(usize, i64, i64)> = None;
    for (k, &row) in b.iter().enumerate().skip(first) {
        let c = Candle::new(row, s);
        if c.c > c.o && anchor.is_none_or(|(_, _, x)| c.h > x) {
            anchor = Some((k, row[1], c.h))
        } else if let Some((j, level, extreme)) = anchor {
            anchor = Some((j, level, extreme.max(c.h)));
            if k - j <= 3 && s * (row[4] - level) <= 0 {
                if k == b.len() - 1 {
                    return Some((j, level, true));
                }
                anchor = None
            }
        }
    }
    anchor.map(|(j, l, _)| (j, l, false))
}

impl Context<'_> {
    fn evaluate_zone(
        &self,
        z: Level,
        slot: &mut Option<Visit>,
        targets: &[Target],
        v: i64,
    ) -> Decision {
        let b = self.b;
        let n = b.len();
        let i = n - 1;
        let row = b[i];
        let prev = b[i - 1][4];
        let key = z.key();
        let from = outside(prev, key);
        let to = outside(row[4], key);
        let gap = (z.lo - row[2]).max(row[3] - z.hi);
        let near = 2 * gap <= v;
        let role = if z.broken.is_some() {
            role(prev, key)
        } else {
            z.s
        };
        let mut r = Decision {
            zone: [role, z.lo, z.hi],
            gap,
            ..Default::default()
        };
        let fresh = || Visit {
            from,
            start: n,
            inside: from == 0,
            ..Default::default()
        };
        if slot.is_none() && (near || from == 0 || from != to) {
            *slot = Some(fresh())
        }
        let Some(visit) = slot else {
            r.finish("等接近", "尚未进入边界附近");
            return r;
        };
        r.visit = Some(visit.start);
        r.retest = visit.retest;
        if to == 0 {
            if visit.done {
                *visit = fresh();
                r.visit = Some(n);
                r.retest = false
            }
            visit.inside = true;
            visit.away = 0;
            r.finish(
                "观察",
                "收在框内或边界，等待脱离达到半框与 0.3 ATR 的较大值",
            );
            return r;
        }
        let half = ((z.hi - z.lo + 1) / 2).max(1);
        let c = Candle::new(row, to);
        match self.departure(key, to, half) {
            Some(Exit::Same(depth)) => {
                visit.inside = false;
                visit.from = to;
                visit.depth = visit.depth.max(depth);
                visit.touch.get_or_insert(n);
            }
            Some(Exit::Skipped) => {
                r.side = to;
                r.gap = 0;
                r.finish("观察", "本轮未进入区域内部，压线或跳过不算 D 突破");
                return r;
            }
            Some(Exit::Depart {
                sum,
                depth,
                required,
                delay,
                waiting,
            }) => {
                r.side = to;
                r.retest = false;
                r.gap = bounds(key, to)[0] - c.h;
                r.kind = if visit.shallow == -to {
                    "越界后反向收复"
                } else if visit.from == 0 {
                    "框内脱离"
                } else if visit.from == to {
                    "进区后退回"
                } else {
                    "穿越区域"
                };
                let forward = c.c < c.o;
                let distance = waiting || depth >= required;
                if sum == 0 {
                    r.finish("待定", "前置 ATR14 为零")
                } else if distance && forward && c.body() >= min_body(v) {
                    r.valid = "D";
                    Price {
                        a: c,
                        c,
                        v,
                        direct: Some((sum, depth)),
                    }
                    .apply(&mut r, targets)
                } else if !distance {
                    r.finish(
                        "等确认",
                        format!(
                            "半框与 0.3 ATR 取大，需 {required} 跳，还差 {} 跳",
                            required - depth
                        ),
                    )
                } else if depth * 14 > sum {
                    r.finish("放弃", "超过 1 ATR，不追价")
                } else if forward {
                    r.finish(
                        "等确认",
                        format!(
                            "突破成立，实体 {} 跳，低于 0.2V（至少 {} 跳），等待顺向确认",
                            c.body(),
                            min_body(v)
                        ),
                    )
                } else {
                    r.finish(
                        "等确认",
                        if to == 1 {
                            "跌破成立，等待阴线确认"
                        } else {
                            "突破成立，等待阳线确认"
                        },
                    )
                }
                if sum != 0 {
                    let mut prefix = String::new();
                    if delay > 0 {
                        prefix = format!("持续越界第 {} 根 · ", delay + 1)
                    }
                    if waiting && r.valid == "D" {
                        prefix.push_str("顺向确认 · ")
                    }
                    r.reason = format!(
                        "{prefix}收出 {depth} 跳（{} ATR） · {}",
                        fixed(depth as f64 / (sum as f64 / 14.)),
                        r.reason
                    )
                }
                if r.valid.is_empty() && r.state == "放弃" {
                    if !near {
                        *slot = None
                    }
                    return r;
                }
                if r.valid.is_empty() {
                    visit.shallow = to
                } else {
                    visit.done = true;
                    visit.shallow = 0;
                    visit.break_side = to
                }
                if visit.done && !near {
                    *slot = None
                }
                return r;
            }
            None => (),
        }
        if visit.done && visit.break_side == to && from == to && gap <= 0 {
            *visit = Visit {
                retest: true,
                ..fresh()
            };
            r.visit = Some(n);
            r.retest = true
        }
        if visit.inside || visit.done || visit.from != to {
            r.blocked = visit.done;
            r.finish(
                "观察",
                if visit.done {
                    "本轮已判断，等待离开后再访"
                } else {
                    "等待顺向收盘确认，持续在外不重复触发"
                },
            );
            if !near {
                *slot = None
            }
            return r;
        }
        let s = to;
        let edge = bounds(key, s)[0];
        let six = &b[i - 6..i];
        let closes: Vec<_> = six.iter().map(|x| s * x[4]).collect();
        let tight = closes.iter().max().unwrap() - closes.iter().min().unwrap() <= v
            && median2(closes.iter().map(|x| (edge - x).abs()).collect()) <= 2 * v;
        if gap <= 0 {
            visit.touch.get_or_insert(n);
            visit.depth = visit.depth.max(c.h - edge)
        }
        let distance = visit.touch.is_some() && c.c < c.o && edge - c.c >= half;
        if visit.peak.is_none() && !distance {
            visit.peak = Some(n);
            visit.tight = tight;
            r.finish(
                "等确认",
                format!(
                    "第 {n} 根首次试探，{}",
                    if visit.touch.is_some() {
                        "等顺向收出半框或收过试探线另一端"
                    } else {
                        "等待收过试探线另一端"
                    }
                ),
            );
            return r;
        }
        let a = visit.peak.map(|p| Candle::new(b[p - 1], s)).unwrap_or(c);
        let boxed = visit.tight || tight || n - visit.start >= 3;
        let limit = if boxed {
            six.iter().fold(a.l, |lo, &x| lo.min(Candle::new(x, s).l))
        } else {
            a.l
        };
        r.side = s;
        r.kind = if distance {
            if gap <= 0 {
                "单根触区返回"
            } else {
                "触区后逐根确认"
            }
        } else if boxed {
            "震荡后离开"
        } else if z.broken.is_some() {
            "原框回试排斥"
        } else {
            "边缘排斥"
        };
        let reached = distance || c.c < c.o && c.c < limit;
        let mut missing = vec![];
        if visit.touch.is_some() && visit.depth < half {
            missing.push(format!("进框 {} 跳，至少需 {half} 跳", visit.depth))
        }
        let mut note = String::new();
        let mut expired = false;
        if let Some((k, level, ok)) = recovery(b, visit.start - 1, s) {
            let age = i - k;
            expired = age >= 3 && !ok;
            let status = if expired {
                "三根未收复，本次试探到期".into()
            } else if ok {
                "已收复".into()
            } else {
                format!("待收复 {age}/3")
            };
            note = format!(
                "第 {} 根开盘 {} · {status}",
                k + 1,
                level as f64 * self.tick
            );
            if !ok {
                missing.push(note.clone())
            }
            note.push_str(" · ");
        }
        if c.body() < min_body(v) {
            missing.push(format!(
                "实体 {} 跳，低于 0.2V（至少 {} 跳）",
                c.body(),
                min_body(v)
            ))
        }
        let detail = if distance {
            format!(
                "试探 {} · 收出 {} 跳，半框需 {half} 跳",
                if gap <= 0 { n } else { visit.touch.unwrap() },
                edge - c.c
            )
        } else {
            format!(
                "试探 {}{}{}",
                visit.peak.unwrap(),
                if boxed { "，含前六根极值" } else { "" },
                if visit.touch.is_some() {
                    "，也可顺向收出半框"
                } else {
                    ""
                }
            )
        };
        if expired {
            r.finish("观察", format!("{note}{detail}"))
        } else if reached && !missing.is_empty() {
            if visit.peak.is_none() || c.h > a.h {
                visit.peak = Some(n);
                visit.tight |= tight
            }
            r.finish(
                "等确认",
                format!("{} · 继续逐根确认 · {detail}", missing.join(" · ")),
            )
        } else if reached {
            r.valid = "R";
            Price {
                a,
                c,
                v,
                direct: None,
            }
            .apply(&mut r, targets);
            r.reason = format!("{note}{detail} · {}", r.reason);
            visit.done = true;
            if !near {
                *slot = None
            }
            return r;
        } else if c.h > a.h && near {
            visit.peak = Some(n);
            r.finish("等确认", format!("第 {n} 根试探更深，下一根起更新确认价"))
        } else {
            r.finish("等确认", format!("{note}{detail} · 等顺向收盘越过"))
        }
        visit.away = if near { 0 } else { visit.away + 1 };
        if visit.away >= 2 {
            *slot = None
        }
        r
    }
}
struct Frame {
    results: Vec<Decision>,
    conflict: bool,
}
impl Frame {
    fn accepted(&self) -> bool {
        !self.conflict && self.results.first().is_some_and(Decision::signal)
    }
    fn stops(&mut self, b: &[Row], v: i64) {
        for r in &mut self.results {
            if !r.signal() || r.valid != "D" {
                continue;
            }
            let s = r.side;
            let [edge, far] = bounds(r.key(), s);
            let c = Candle::new(b[b.len() - 1], s);
            let prior = if c.o.max(c.c) < edge && 5 * (c.h - c.c) > 2 * v {
                c.h
            } else {
                s * r.stop.unwrap() - 1
            };
            let floor = if 5 * (far - edge) <= 4 * v {
                far
            } else {
                (edge + far + 1).div_euclid(2)
            };
            let stop = s * (prior.max(floor) + 1);
            r.stop = Some(stop);
            r.reason = r
                .reason
                .replace("目标空间达到 1∶1", "按原近止损通过空间检查");
            if r.space.is_some_and(|d| d < s * (stop - r.entry.unwrap())) {
                r.reason.push_str(" · 按新止损不足 1∶1")
            }
        }
    }
}

fn clean_space(b: &[Row], r: &Decision) -> Option<(i64, i64, usize, bool)> {
    let i = b.len() - 1;
    if !r.obstacle || r.state != "放弃" {
        return None;
    }
    let entry = r.entry?;
    let stop = r.stop?;
    let risk = r.side * (stop - entry);
    if risk <= 0 || r.space? >= risk {
        return None;
    }
    let end = 2 * entry - stop;
    let lo = end.min(entry);
    let hi = end.max(entry);
    let mut count = 0;
    let mut last = 0;
    let mut repeat = false;
    for (j, &[_, o, h, l, c]) in b.iter().enumerate().take(i).skip(i - 60) {
        if hi.min(o.max(c)) > lo.max(o.min(c)) || (lo..=hi).contains(&c) {
            return None;
        }
        if l <= hi && h >= lo {
            count += 1;
            if count > 3 {
                return None;
            }
            if j > i - 10 && last == j - 1 {
                repeat = true
            }
            last = j;
        }
    }
    Some((lo, hi, count, repeat))
}
impl Context<'_> {
    fn evaluate(&self, visits: &mut Visits, targets: &[Target], v: i64) -> Frame {
        let n = self.b.len();
        let i = n - 1;
        let close = self.b[i][4];
        let mut results = vec![];
        let mut sides = [false; 2];
        let live = self.history.at(i);
        visits.retain(|(key, _)| live.iter().any(|z| z.key() == *key));
        for &z in live {
            let key = z.key();
            let mut visit = visits
                .iter()
                .position(|(k, _)| *k == key)
                .map(|j| visits.swap_remove(j).1);
            let mut r = self.evaluate_zone(z, &mut visit, targets, v);
            if let Some(next) = visit {
                visits.push((key, next))
            }
            if r.retest {
                r.reason.insert_str(0, "突破后回踩 · ")
            }
            if r.valid == "D"
                && r.signal()
                && self
                    .history
                    .at(n)
                    .iter()
                    .any(|x| x.lo <= close && close <= x.hi && x.lo <= z.hi && z.lo <= x.hi)
            {
                r.replacement = true;
                r.entry = None;
                r.stop = None;
                r.space = None;
                r.obstacle = false;
                r.finish("观察", "原框已收破，收盘仍在重叠新主框内，等待脱离新框")
            }
            if r.signal() {
                sides[usize::from(r.side > 0)] = true
            }
            results.push(r)
        }
        results.sort_by_key(|r| r.priority(close));
        Frame {
            results,
            conflict: sides == [true, true],
        }
    }
    fn base(&self, visits: &mut Visits, targets: &[Target], v: i64, original: &Visits) -> Frame {
        let mut frame = self.evaluate(visits, targets, v);
        if frame.conflict {
            return frame;
        }
        let Some(r) = frame.results.first_mut() else {
            return frame;
        };
        let Some((lo, hi, count, repeat)) = clean_space(self.b, r) else {
            return frame;
        };
        if repeat {
            r.reason.push_str(" · 近期连续试探，不予干净空间豁免");
            return frame;
        }
        let filtered: Vec<_> = targets
            .iter()
            .copied()
            .filter(|t| {
                !t.local
                    || if r.side == -1 {
                        t.core[0] <= r.zone[2] || t.core[0] >= hi
                    } else {
                        t.core[1] >= r.zone[1] || t.core[1] <= lo
                    }
            })
            .collect();
        let mut retry = self.evaluate(&mut original.clone(), &filtered, v);
        if retry.accepted() {
            let a = &mut retry.results[0];
            if a.side == r.side
                && a.key() == r.key()
                && a.entry == r.entry
                && a.stop == r.stop
                && a.valid == r.valid
            {
                a.reason
                    .push_str(&format!(" · 干净空间豁免（前60根触及 {count} 根）"));
                return retry;
            }
        }
        frame
    }

    // RE1 is an isolated diagnostic fork. Never promote its result or mutate
    // the live visit map. Skip materializing diagnostics without a consumer.
    fn audit(&self, frame: &Frame, prior: &Visits, targets: &[Target], v: i64) -> Value {
        let summary = |r: &Decision| {
            json!([r.zone, r.state, r.reason, r.visit, r.valid, r.entry, r.stop, r.blocked])
        };
        let rest: Vec<_> = frame.results.iter().skip(1).map(summary).collect();
        let mut probes = json!({});
        if !frame.conflict && !frame.accepted() {
            let [_, _, h, l, c] = self.b[self.b.len() - 1];
            for r in frame.results.iter().filter(|r| r.blocked) {
                let key = r.key();
                let [lo, hi] = key;
                if !(l < lo && c > hi || h > hi && c < lo)
                    || !prior
                        .iter()
                        .any(|(k, x)| *k == key && Some(x.start) == r.visit)
                {
                    continue;
                }
                let mut fork = prior.clone();
                fork.retain(|(k, _)| *k != key);
                let mut probe = self.base(&mut fork.clone(), targets, v, &fork);
                probe.stops(self.b, v);
                probes[format!("{lo}/{hi}")] = json!([
                    probe.conflict,
                    probe.results.iter().map(summary).collect::<Vec<_>>()
                ]);
            }
        }
        json!([rest, probes])
    }

    pub(super) fn reaction(
        &self,
        visits: &mut Visits,
        audit: Option<&mut Value>,
    ) -> (Option<Value>, bool, bool) {
        let b = self.b;
        let i = b.len() - 1;
        let v = vol(b, i);
        let targets = self.targets(true);
        let prior = visits.clone();
        let mut frame = self.base(visits, &targets, v, &prior);
        frame.stops(b, v);
        if let Some(out) = audit {
            *out = self.audit(&frame, &prior, &targets, v)
        }
        let accepted = frame.accepted();
        let conflict = frame.conflict;
        // RE1 probes are counterfactual only. Never mutate the scanner's live visits.
        let mut retries = Vec::new();
        if !accepted && !conflict && frame.results.iter().any(|x| x.blocked) {
            let [_, _, h, l, c] = b[i];
            for blocked in frame.results.iter().filter(|x| x.blocked) {
                let key = blocked.key();
                let [lo, hi] = key;
                if !(l < lo && c > hi || h > hi && c < lo)
                    || !prior
                        .iter()
                        .any(|(k, x)| *k == key && Some(x.start) == blocked.visit)
                {
                    continue;
                }
                let mut fork = prior.clone();
                fork.retain(|(k, _)| *k != key);
                let mut f = self.base(&mut fork.clone(), &targets, v, &fork);
                f.stops(b, v);
                if !f.accepted() {
                    continue;
                }
                let a = &f.results[0];
                if a.key() != key
                    || a.valid != "R"
                    || !(a.side == -1 && l < lo && c > hi || a.side == 1 && h > hi && c < lo)
                {
                    continue;
                }
                let band =
                    nearest(&self.targets(false), a.side, bounds(key, a.side)[0]).map(|t| t.core);
                retries.push(json!({"z":a.zone,"side":a.side,"visit":blocked.visit,"band":band,"entry":a.entry,"stop":a.stop}));
            }
        }
        let Some(mut r) = frame.results.into_iter().next() else {
            return (None, false, false);
        };
        let mut out = json!({"z":r.zone,"tags":if r.valid.is_empty(){vec![]}else{vec![r.valid]}});
        if r.side != 0 {
            out["direction"] = json!(if r.side == 1 { "空" } else { "多" })
        }
        if let Some(t) = r.visit {
            out["visit"] = json!(t)
        }
        if !r.kind.is_empty() {
            out["kind"] = json!(r.kind)
        }
        if let Some(entry) = r.entry {
            out["entry"] = json!(entry);
            out["stop"] = json!(r.stop)
        }
        if accepted && r.valid == "R" && !r.retest {
            let delta: i64 = b[i - 6..i]
                .iter()
                .enumerate()
                .map(|(j, x)| if j < 3 { -r.side * x[4] } else { r.side * x[4] })
                .sum();
            if delta >= 3 * v {
                r.state = "放弃";
                out["advanceVeto"] = json!(true);
                r.reason
                    .push_str(" · R 逆向推进过滤（近三根相对早三根向区域推进至少 1V）");
            }
        }
        if accepted && r.kind == "穿越区域" && r.valid == "D" {
            let (metrics, suffix, pass) = self.ds1(r.visit.unwrap(), r.key(), -r.side);
            out["ds1"] = metrics;
            r.reason.push_str(&suffix);
            if !pass {
                r.state = "放弃"
            }
        }
        if !retries.is_empty() {
            out["re1"] = json!(retries);
        }
        if !conflict && r.signal() {
            out["band"] = json!(
                nearest(&self.targets(false), r.side, bounds(r.key(), r.side)[0]).map(|t| t.core)
            );
        }
        out["accepted"] = json!(!conflict && r.signal());
        out["state"] = json!(r.state);
        out["reason"] = json!(r.reason);
        (Some(out), conflict, accepted || !retries.is_empty())
    }
}
