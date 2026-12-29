//! Q1 column 3. Prices are integer ticks, evidence indices are one-based.
//! Only the previous scan02 display and active memory book cross closes.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Row = [i64; 5];
type Edge = [i64; 4];
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct Proposal {
    pub(super) s: i64,
    pub(super) e: Edge,
    pub(super) hits: Vec<usize>,
    pub(super) before: Vec<usize>,
    pub(super) level: i32,
    pub(super) reason: String,
    #[serde(skip)]
    peak: i64,
    #[serde(skip)]
    revisits: usize,
    #[serde(skip)]
    strict: usize,
    #[serde(skip)]
    tier: i32,
    #[serde(skip)]
    outer: bool,
    #[serde(skip)]
    cross: usize,
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Shown {
    z: Proposal,
    peak: i64,
    revisits: usize,
    strict: usize,
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Memory {
    z: Proposal,
    formed: usize,
    last: usize,
    parts: usize,
    state: u8,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Scanner {
    shown: Vec<Shown>,
    book: Vec<Memory>,
}
pub(super) fn median2(mut x: Vec<i64>) -> i64 {
    x.sort_unstable();
    x[x.len() / 2] + x[(x.len() - 1) / 2]
}
fn floor(x: i64) -> i64 {
    x.div_euclid(2)
}
fn ceil(x: i64) -> i64 {
    -floor(-x)
}
// Both research windows have odd lengths. Never apply the scanner's
// one-tick floor to the raw median used by the reaction engine.
fn amplitude<const N: usize>(b: &[Row]) -> i64 {
    debug_assert!(N % 2 == 1 && b.len() >= N);
    let mut values = [0; N];
    for (value, r) in values.iter_mut().zip(&b[b.len() - N..]) {
        *value = r[2] - r[3]
    }
    *values.select_nth_unstable(N / 2).1
}
pub(super) fn vol(b: &[Row], end: usize) -> i64 {
    amplitude::<23>(&b[..end])
}
fn high(r: &Row, s: i64) -> i64 {
    if s == 1 {
        r[2]
    } else {
        -r[3]
    }
}
fn edge(mut e: Edge, s: i64) -> Edge {
    for x in &mut e {
        *x *= s
    }
    e.sort_unstable();
    e
}
fn gap(a: &Proposal, b: &Proposal) -> i64 {
    (a.e[0] - b.e[3]).max(b.e[0] - a.e[3])
}
fn set(z: &mut Proposal, l: i32, why: &str) {
    z.level = l;
    z.reason = why.into()
}
fn last(z: &Proposal) -> usize {
    *z.hits.last().unwrap()
}

// Only test price ticks actually covered by an eligible wick. An empty
// gap between two candles must not turn into a price-range allocation.
fn scan(b: &[Row], s: i64, v: i64) -> Vec<Proposal> {
    let radius = ceil(v);
    let n = b.len();
    let rows = &b[n - 115..];
    let mut points = BTreeMap::<i64, Vec<usize>>::new();
    for (j, r) in rows.iter().enumerate() {
        let h = high(r, s);
        if h <= s * r[1] {
            continue;
        }
        for p in (s * r[1]).max(s * r[4]).max(h - radius)..=h {
            points.entry(p).or_default().push(n - 114 + j);
        }
    }
    let mut pool = vec![];
    for (p, mut hits) in points {
        if hits.len() < 3 {
            continue;
        }
        if let Some(k) = rows.iter().rposition(|r| s * r[4] > p) {
            hits.retain(|&i| i > n - 114 + k)
        }
        let strict = hits.iter().filter(|&&i| s * b[i - 1][4] < p).count();
        if hits.len() < 3 || strict < 2 {
            continue;
        }
        let revisits = hits
            .windows(2)
            .filter(|w| b[w[0] - 1..w[1] - 1].iter().any(|r| s * r[4] <= p - v))
            .count();
        let body: Vec<_> = hits
            .iter()
            .map(|&i| {
                let r = b[i - 1];
                (s * r[1]).max(s * r[4])
            })
            .collect();
        let h: Vec<_> = hits.iter().map(|&i| high(&b[i - 1], s)).collect();
        // Python 3.14 sum uses compensated addition. A last-bit difference
        // can change which overlapping candidate survives the tie-break.
        let (mut sum, mut residual) = (0.0_f64, 0.0_f64);
        for &x in &h {
            let y = 1.0 / (1 + x - p) as f64;
            let t = sum + y;
            residual += if sum >= y {
                (sum - t) + y
            } else {
                (y - t) + sum
            };
            sum = t;
        }
        let score = sum + residual;
        let e = edge(
            [
                *body.iter().min().unwrap(),
                floor(median2(body)),
                ceil(median2(h.clone())),
                *h.iter().max().unwrap(),
            ],
            s,
        );
        pool.push((
            score,
            Proposal {
                s,
                e,
                peak: p * s,
                hits,
                revisits,
                strict,
                ..Default::default()
            },
        ));
    }
    pool.sort_by(|(x, a), (y, b)| {
        y.total_cmp(x).then_with(|| {
            (b.hits.len(), last(b), s * b.peak).cmp(&(a.hits.len(), last(a), s * a.peak))
        })
    });
    let mut kept: Vec<Proposal> = vec![];
    for (_, z) in pool {
        if !kept
            .iter()
            .any(|y| (y.peak - z.peak).abs() <= radius || gap(&z, y) <= 0)
        {
            kept.push(z)
        }
    }
    kept
}
fn turns(b: &[Row], s: i64, v: i64) -> Vec<Proposal> {
    let n = b.len();
    let start = n.saturating_sub(460);
    let r = (v + 2) / 3;
    let d = ceil(v);
    let close = |i: usize| s * b[i][4];
    let points: BTreeSet<_> = b[n - 115..]
        .iter()
        .map(|x| (high(x, s), x[1] * s))
        .filter(|&(h, o)| h > o && h >= close(n - 1))
        .map(|x| x.0)
        .collect();
    let mut pool = vec![];
    for p in points.into_iter().rev() {
        let Some(mut j) = (start + 1..n).rev().find(|&i| close(i) > p) else {
            continue;
        };
        let mut k = j;
        while k > start && close(k - 1) >= p {
            k -= 1
        }
        while j + 1 < n && close(j + 1) == p {
            j += 1
        }
        if j - k < 3 || j + 3 >= n {
            continue;
        }
        let before: Vec<_> = (k..=j)
            .filter(|&i| {
                let l = -high(&b[i], -s);
                (p - r..=p + v).contains(&l) && l < (s * b[i][1]).max(close(i))
            })
            .map(|i| i + 1)
            .collect();
        if before.len() < 2
            || before.last().unwrap() - before[0] < 3
            || !(k..=j).any(|i| close(i) >= p + d)
        {
            continue;
        }
        let Some(away) = (j + 1..n).find(|&i| close(i) <= p - v) else {
            continue;
        };
        let hits: Vec<_> = ((away + 1).max(n - 115)..n)
            .filter(|&i| {
                let h = high(&b[i], s);
                let o = b[i][1] * s;
                o <= p && (p - r..=p).contains(&h) && h > o && close(i) <= p
            })
            .map(|i| i + 1)
            .collect();
        if hits.len() < 2
            || !hits.iter().any(|&i| high(&b[i - 1], s) == p)
            || !hits.iter().any(|&i| close(i - 1) < p)
        {
            continue;
        }
        let a: Vec<_> = before.iter().map(|&i| -high(&b[i - 1], -s)).collect();
        let h: Vec<_> = hits.iter().map(|&i| high(&b[i - 1], s)).collect();
        let lo = *a.iter().chain(&h).min().unwrap();
        let hi = *a.iter().chain(&h).max().unwrap();
        let (x, y) = (median2(a), median2(h));
        let g = high(&b[j + 1], s) < p && -high(&b[j], -s) > high(&b[j + 1], s);
        let ok = before.len().max(hits.len()) > 2 || g || hits.last().unwrap() - hits[0] >= 3;
        let mut z = Proposal {
            s,
            peak: s * p,
            e: edge([lo, floor(x.min(y)), ceil(x.max(y)), hi], s),
            before,
            hits,
            cross: j + 2,
            tier: g as i32,
            ..Default::default()
        };
        if ok {
            set(&mut z, 2, "换侧回试")
        } else {
            set(&mut z, 1, "两侧样本少")
        }
        pool.push(z);
    }
    pool.sort_by_key(|z| {
        std::cmp::Reverse((
            z.before.len().min(z.hits.len()),
            z.before.len() + z.hits.len(),
            last(z),
        ))
    });
    let mut kept: Vec<Proposal> = vec![];
    for z in pool {
        if !kept
            .iter()
            .any(|y| gap(y, &z) <= 0 || (y.peak - z.peak).abs() <= d)
        {
            kept.push(z)
        }
    }
    kept
}

fn grade(b: &[Row], base: &[Proposal], v: i64) -> Vec<Proposal> {
    let mut out = vec![];
    for s in [1, -1] {
        let picked = turns(b, s, v);
        out.extend(picked.iter().cloned());
        for mut z in base.iter().filter(|z| z.s == s).cloned() {
            let span = last(&z) - z.hits[0];
            if picked.iter().any(|y| gap(&z, y) <= 0) {
                set(&mut z, 0, "同侧换侧框覆盖")
            } else if z.revisits > 0 && span >= 8 {
                set(&mut z, 2, "跨段再访")
            } else if z.hits.len() >= 6 && span >= 5 && z.strict >= 3 {
                set(&mut z, 2, "持续冲击")
            } else if z.revisits == 0 && z.hits.len() <= 3 && span < 5 {
                set(&mut z, 0, "短时聚集")
            } else {
                set(&mut z, 1, "跨度或次数不足")
            }
            out.push(z)
        }
    }
    for z in &mut out {
        if b.len() - last(z) > 69 && z.level == 2 {
            set(z, 1, "近期未再命中")
        }
    }
    let mut idx: Vec<_> = (0..out.len()).filter(|&i| out[i].level == 2).collect();
    idx.sort_by_key(|&i| {
        let z = &out[i];
        std::cmp::Reverse((
            !z.before.is_empty(),
            z.revisits,
            last(z) - z.before.first().unwrap_or(&z.hits[0]),
            z.hits.len(),
            last(z),
        ))
    });
    let mut kept: Vec<usize> = vec![];
    for i in idx {
        if kept.iter().any(|&j| gap(&out[i], &out[j]) < ceil(v)) {
            set(&mut out[i], 1, "邻近更强区域")
        } else {
            kept.push(i)
        }
    }
    out
}
fn historical(b: &[Row], s: i64, v: i64, pts: &[(usize, i64)]) -> Vec<Proposal> {
    let n = b.len();
    let rad = ceil(v);
    let mut used = BTreeSet::new();
    let mut out = vec![];
    for &(i, p) in pts.iter().rev() {
        if n - i > 115 {
            break;
        }
        if used.contains(&i) {
            continue;
        }
        let mut group: Vec<_> = pts
            .iter()
            .copied()
            .filter(|(j, h)| !used.contains(j) && (h - p).abs() <= rad)
            .collect();
        group.sort_by_key(|&(j, h)| ((h - p).abs(), std::cmp::Reverse(j)));
        let (mut low, mut hi) = (p, p);
        group.retain(|&(_, h)| {
            if hi.max(h) - low.min(h) > rad {
                return false;
            }
            hi = hi.max(h);
            low = low.min(h);
            true
        });
        group.sort_unstable();
        while group.len() >= 2 {
            hi = group.iter().map(|x| x.1).max().unwrap();
            let Some(cut) = (group[0].0..=n).rev().find(|&k| s * b[k - 1][4] > hi) else {
                break;
            };
            group.retain(|&(k, _)| k > cut);
        }
        if group.len() < 2 {
            continue;
        }
        let first = group[0].0;
        low = group.iter().map(|x| x.1).min().unwrap();
        if i < first + 12
            || s * b[n - 1][4] > hi
            || !b[first - 1..i - 1].iter().any(|r| s * r[4] <= low - v)
        {
            continue;
        }
        let body: Vec<_> = group
            .iter()
            .map(|&(j, h)| (s * b[j - 1][1]).max(s * b[j - 1][4]).max(h - v))
            .collect();
        let hits: Vec<_> = group.iter().map(|x| x.0).collect();
        used.extend(hits.iter().copied());
        let e = edge(
            [
                *body.iter().min().unwrap(),
                floor(median2(body)),
                ceil(median2(group.iter().map(|x| x.1).collect())),
                hi,
            ],
            s,
        );
        let mut z = Proposal {
            s,
            e,
            hits,
            revisits: 1,
            ..Default::default()
        };
        if n - i <= 69 {
            set(&mut z, 2, "历史边界")
        } else {
            set(&mut z, 1, "历史久未触及")
        }
        out.push(z)
    }
    out
}
fn body_veto(b: &[Row], z: &Proposal) -> bool {
    let [a, _, _, u] = z.e;
    let end = z.hits[0] - 1;
    let (mut num, mut through, mut switch, mut prev, mut side) = (0, 0, 0, None, 0);
    for i in end.saturating_sub(23)..end {
        if i + 1 == z.cross {
            side = 0;
            continue;
        }
        let [_, o, _, _, c] = b[i];
        if o.min(c) < a && o.max(c) > u {
            if prev == Some(i) && (c - o).signum() * (b[i - 1][4] - b[i - 1][1]).signum() < 0 {
                prev = None
            } else {
                prev = Some(i + 1);
                num += 1;
                through += 1
            }
        } else if !z.before.contains(&(i + 1)) && u.min(o.max(c)) > a.max(o.min(c)) {
            num += 1
        }
        let pos = if c > u {
            1
        } else if c < a {
            -1
        } else {
            0
        };
        if pos != 0 {
            switch += (pos * side < 0) as i32;
            side = pos
        }
    }
    num >= 9 || through >= 2 || switch >= 3
}
fn grade03(b: &[Row], base: Vec<Proposal>, v: i64) -> Vec<Proposal> {
    let n = b.len();
    let c = b[n - 1][4];
    let mut pool = vec![];
    for s in [1, -1] {
        let pts: Vec<_> = (n.saturating_sub(460) + 2..n - 2)
            .filter(|&j| pivot(b, j, s))
            .map(|j| (j + 1, high(&b[j], s)))
            .collect();
        let extreme = b[n - 46..].iter().map(|r| high(r, s)).max().unwrap();
        let src = base
            .iter()
            .filter(|z| z.s == s)
            .cloned()
            .map(|z| (z, false))
            .chain(historical(b, s, v, &pts).into_iter().map(|z| (z, true)));
        for (mut z, history) in src {
            let [l, _, _, h] = z.e;
            let marks: Vec<_> = pts
                .iter()
                .filter(|(_, x)| (l..=h).contains(&(s * x)))
                .map(|x| x.0)
                .collect();
            if z.reason == "跨度或次数不足" && z.hits.len() >= 2 {
                let (a, u) = ((s * l).min(s * h), (s * l).max(s * h));
                let end = last(&z);
                if !b[end..].iter().any(|r| r[4] * s > u) {
                    let tests: Vec<_> = (end + 12..=n)
                        .filter(|&i| (a..=u).contains(&high(&b[i - 1], s)))
                        .collect();
                    let groups: BTreeSet<_> = tests
                        .windows(2)
                        .filter(|w| w[1] - w[0] < 6)
                        .flatten()
                        .copied()
                        .collect();
                    if groups.last().is_some_and(|i| n - i <= 69) {
                        z.hits.extend(groups);
                        set(&mut z, 2, "跨段合并")
                    }
                }
            }
            let span = marks.len() >= 2 && marks.last().unwrap() - marks[0] >= 12;
            let strong = !z.before.is_empty() || z.revisits >= 2;
            let bonus = z.before.last().is_some_and(|i| {
                i - z.before[0] >= 12 && z.before.windows(2).any(|w| w[1] - w[0] >= 6)
            });
            z.outer = last(&z) - z.hits[0] >= 12 && (extreme - (s * l).max(s * h)).abs() <= v;
            z.tier +=
                1 + if history {
                    (z.hits.len() >= 3) as i32
                } else {
                    span as i32 + strong as i32
                } + bonus as i32
                    + z.outer as i32;
            if z.reason == "邻近更强区域" {
                let reason = if z.before.is_empty() {
                    "重新入选"
                } else {
                    "换侧回试"
                };
                set(&mut z, 2, reason)
            }
            if z.level == 2 && body_veto(b, &z) {
                set(&mut z, 1, "实体穿行")
            }
            pool.push(z)
        }
    }
    let sign = b
        .iter()
        .rev()
        .find(|r| r[4] != c)
        .map_or(0, |r| (c - r[4]).signum());
    let mut kept: Vec<usize> = vec![];
    for level in [2, 1] {
        let mut idx: Vec<_> = (0..pool.len())
            .filter(|&i| pool[i].level == level)
            .collect();
        idx.sort_by_key(|&i| {
            let z = &pool[i];
            (
                -z.tier,
                !z.outer,
                (z.e[0] - c).max(c - z.e[3]).max(0),
                std::cmp::Reverse(z.hits.len() + z.before.len()),
                std::cmp::Reverse(last(z)),
                -sign * z.s,
            )
        });
        for i in idx {
            if kept
                .iter()
                .any(|&j| pool[j].s == pool[i].s && gap(&pool[i], &pool[j]) <= 0)
            {
                set(&mut pool[i], 0, "同向重合");
                continue;
            }
            if level == 2 && kept.iter().any(|&j| gap(&pool[i], &pool[j]) < 2 * v) {
                set(&mut pool[i], 1, "间距不足");
                continue;
            }
            kept.push(i);
        }
    }
    kept.retain(|&i| pool[i].level == 2);
    kept.sort_by_key(|&i| pool[i].e[0]);
    for w in kept.windows(3) {
        let (a, z, u) = (&pool[w[0]], &pool[w[1]], &pool[w[2]]);
        if !z.outer && gap(a, z).max(gap(z, u)) < 3 * v && z.tier <= a.tier.min(u.tier) {
            set(&mut pool[w[1]], 1, "两侧空间不足")
        }
    }
    pool
}
fn pivot(b: &[Row], j: usize, s: i64) -> bool {
    let h = high(&b[j], s);
    high(&b[j - 2], s) < h
        && high(&b[j - 1], s) < h
        && h >= high(&b[j + 1], s)
        && h >= high(&b[j + 2], s)
}

impl Scanner {
    fn remember(&mut self, b: &[Row], s: i64) {
        let n = b.len();
        let j = n - 3;
        if !pivot(b, j, s) {
            return;
        }
        let p = high(&b[j], s);
        let v = amplitude::<115>(b).max(1);
        let near: Vec<_> = (n.saturating_sub(160).max(2)..=j)
            .filter(|&k| pivot(b, k, s) && (high(&b[k], s) - p).abs() <= v)
            .map(|k| (k + 1, high(&b[k], s)))
            .collect();
        for a in near
            .iter()
            .map(|x| x.1)
            .filter(|&x| x <= p)
            .collect::<BTreeSet<_>>()
        {
            let (hits, mut vals): (Vec<_>, Vec<_>) = near
                .iter()
                .copied()
                .filter(|x| (a..=a + v).contains(&x.1))
                .unzip();
            let parts = 1 + hits.windows(2).filter(|w| w[1] - w[0] >= 6).count();
            if hits.len() < 4 || parts < 3 || hits.last().unwrap() - hits[0] < 46 {
                continue;
            }
            vals.sort_unstable();
            let top = (*vals.last().unwrap()).min(ceil(median2(vals.clone()) + v));
            if top <= a
                || b[hits[0] - 1..*hits.last().unwrap()]
                    .iter()
                    .any(|r| s * r[4] > top)
            {
                continue;
            }
            let q = (vals.len() - 1) / 4;
            let e = edge([a, vals[q], top.min(vals[vals.len() - 1 - q]), top], s);
            let m = Memory {
                formed: n,
                last: *hits.last().unwrap(),
                parts,
                state: 0,
                z: Proposal {
                    s,
                    e,
                    hits,
                    ..Default::default()
                },
            };
            if let Some(old) = self.book.iter_mut().find(|x| {
                x.z.s == s && x.z.hits[0] == m.z.hits[0] && (s * x.z.e[0]).min(s * x.z.e[3]) == a
            }) {
                *old = m
            } else {
                self.book.push(m)
            }
        }
    }
    pub fn step(&mut self, b: &[Row]) -> Vec<Proposal> {
        let n = b.len();
        if n < 115 {
            return vec![];
        }
        let v = vol(b, b.len()).max(1);
        let close = b[n - 1][4];
        let raw: Vec<_> = [1, -1].into_iter().flat_map(|s| scan(b, s, v)).collect();
        let (mut shown, folded): (Vec<_>, Vec<_>) = raw.iter().cloned().partition(|z| {
            !raw.iter().any(|p| {
                p.s != z.s
                    && z.revisits == 0
                    && z.hits.len() < p.hits.len()
                    && z.hits.iter().all(|i| p.hits.contains(i))
                    && p.e[0] <= z.e[1]
                    && z.e[2] <= p.e[3]
            })
        });
        for old in self.shown.drain(..) {
            let mut z = old.z;
            z.revisits = old.revisits;
            z.strict = old.strict;
            z.peak = old.peak;
            if z.revisits > 0
                && n - last(&z) <= 23
                && z.s * (close - if z.s == 1 { z.e[3] } else { z.e[0] }) <= 0
                && !folded.iter().any(|p| p.s == z.s && p.peak == z.peak)
                && !shown
                    .iter()
                    .any(|p| p.s == z.s && (p.peak == z.peak || gap(p, &z) <= 0))
            {
                shown.push(z)
            }
        }
        self.shown = shown
            .iter()
            .map(|z| Shown {
                z: z.clone(),
                peak: z.peak,
                revisits: z.revisits,
                strict: z.strict,
            })
            .collect();
        for s in [1, -1] {
            self.remember(b, s)
        }
        self.book.retain(|m| n - m.formed <= 115);
        self.book.sort_by_key(|m| -m.z.s);
        for m in &mut self.book {
            let s = m.z.s;
            let a = (s * m.z.e[0]).min(s * m.z.e[3]);
            let u = (s * m.z.e[0]).max(s * m.z.e[3]);
            if close * s > u {
                m.state = 1
            } else if m.state == 1 {
                if close * s < a {
                    m.state = 2
                }
            } else if high(&b[n - 1], s) >= a && close * s < a {
                if m.state == 2 {
                    m.state = 3
                }
                m.last = n
            }
        }
        if n < 460 {
            return vec![];
        }
        let mut out = grade03(b, grade(b, &shown, v), v);
        let base = out.len();
        let mut adds: Vec<_> = self.book.iter().enumerate().collect();
        adds.sort_by_key(|(_, m)| std::cmp::Reverse((m.parts, last(&m.z) - m.z.hits[0], m.formed)));
        let mut memory = vec![None; adds.len()];
        let mut top: Vec<_> = (0..base).filter(|&i| out[i].level == 2).collect();
        for (i, m) in adds {
            if m.state == 1 || m.state == 2 {
                continue;
            }
            let mut z = m.z.clone();
            if n - m.last > 23 {
                set(&mut z, 1, "近期未触及")
            } else if top
                .iter()
                .any(|&j| gap(&z, &out[j]) < 2 * v && (j >= base || out[j].tier >= 3))
            {
                set(&mut z, 1, "空间冲突")
            } else {
                top.retain(|&j| {
                    if gap(&z, &out[j]) < 2 * v {
                        set(&mut out[j], 1, "长期边界优先");
                        false
                    } else {
                        true
                    }
                });
                set(
                    &mut z,
                    2,
                    if m.state == 3 {
                        "长期恢复"
                    } else {
                        "长期有效"
                    },
                );
                top.push(out.len());
                out.push(z.clone());
            }
            memory[i] = Some(z)
        }
        out.truncate(base);
        out.extend(memory.into_iter().flatten());
        out.retain(|z| z.level > 0);
        out
    }
}
