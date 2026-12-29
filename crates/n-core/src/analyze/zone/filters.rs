//! Post-ranking D-S1 and independent R-C5 observation. No account state.
use super::*;
impl Context<'_> {
    pub(super) fn ds1(&self, visit: usize, key: [i64; 2], s: i64) -> (Value, String, bool) {
        let b = self.b;
        let i = b.len() - 1;
        let [lo, hi] = key;
        let edge = if s == 1 { hi } else { lo };
        let mut m = json!({"group":"缺值","pass":false,"highQuality":false,"shrink":null,"unresolved":null});
        let mut detail = "整轮收缩缺值".to_string();
        let mut tail = "";
        let mut end = i;
        while end > 0 && s * (b[end][4] - edge) > 0 {
            end -= 1
        }
        if visit >= 24 && visit <= i + 1 && end < i && s * (b[end][4] - edge) <= 0 {
            let v = vol(b, visit - 1).max(1);
            let mut start = i;
            while start > 460 && self.history.has(start - 1, key) {
                start -= 1
            }
            let mut near = None;
            for k in (start..=end).rev() {
                let [_, _, h, l, c] = b[k];
                if near.is_some() && (lo - c).max(c - hi) >= 2 * v {
                    break;
                }
                if 2 * (lo - h).max(l - hi) <= v {
                    near = Some(k)
                }
            }
            let limit = near.unwrap_or((visit - 1).min(end));
            let mut high = s * b[0][4];
            let mut low: Option<usize> = None;
            let mut whole = None;
            let mut attack = None;
            for k in 1..=end {
                let c = s * b[k][4];
                if let Some(j) = low {
                    if c <= s * b[j][4] {
                        low = Some(k)
                    } else if c - s * b[j][4] >= v {
                        if j <= limit {
                            whole = Some(j)
                        }
                        attack = Some(j);
                        low = None;
                        high = c;
                    }
                } else {
                    high = high.max(c);
                    if high - c >= v {
                        low = Some(k)
                    }
                }
            }
            let unresolved = low.is_some();
            tail = if unresolved {
                " · 末攻未决"
            } else {
                " · 末攻非未决"
            };
            m["v"] = json!(v);
            m["start"] = json!(start);
            m["near"] = json!(near);
            m["end"] = json!(end);
            m["whole"] = json!(whole);
            m["attack"] = json!(attack);
            m["unresolved"] = json!(unresolved);
            if let Some(w) = whole.filter(|&w| end - w >= 3) {
                let half = (end - w + 1) / 2;
                let median = |bars: &[Row]| median2(bars.iter().map(|r| r[2] - r[3]).collect());
                let first = median(&b[w..w + half]);
                let last = median(&b[end + 1 - half..=end]);
                if first > 0 {
                    let strong = 5 * last <= 4 * first;
                    let group = match (strong, unresolved) {
                        (true, true) => "A",
                        (true, false) => "B",
                        (false, true) => "C",
                        _ => "D",
                    };
                    let shrink = (first - last) as f64 / first as f64;
                    detail = format!(
                        "整轮收缩 {}%{}",
                        fixed(100. * shrink),
                        if strong { " ≥20%" } else { " <20%" }
                    );
                    m["group"] = json!(group);
                    m["first"] = json!(first as f64 / 2.);
                    m["last"] = json!(last as f64 / 2.);
                    m["shrink"] = json!(shrink);
                    m["strong"] = json!(strong);
                    m["pass"] = json!(strong);
                    m["highQuality"] = json!(strong && unresolved);
                }
            }
        }
        let pass = m["pass"] == true;
        let result = if !pass {
            "拦截"
        } else if m["highQuality"] == true {
            "通过 · 高质量"
        } else {
            "通过 · 普通"
        };
        let suffix = format!(
            " · D-S1 {} {result} · {detail}{tail}",
            m["group"].as_str().unwrap()
        );
        (m, suffix, pass)
    }

    pub(super) fn rc5(&self) -> Value {
        let b = self.b;
        let n = b.len();
        if n < 464 {
            return Value::Null;
        }
        let r = |k: usize| b[n - k];
        let [_, o, h, l, c] = r(1);
        let [_, po, ph, pl, pc] = r(2);
        let w = (pc - po).signum();
        let z = (pc - po).abs();
        if w == 0 || w * (o - c) <= 0 || 3 * if w > 0 { c - l } else { h - c } > h - l {
            return Value::Null;
        }
        let close = |k| w * r(k)[4];
        let body = |k| w * (r(k)[4] - r(k)[1]);
        let v = vol(b, n - 2).max(1);
        let (q, x, y) = (body(5), body(4), body(3));
        if close(2) - close(5) < 3 * v
            || 2 * z < 3 * v
            || z < x.abs().max(y.abs())
            || 2 * w * (o - c) < v
        {
            return Value::Null;
        }
        let run = x > 0 && y > 0;
        let flat = q.min(x).min(y) == 0 && [q, x, y].iter().filter(|&&a| a > 0).count() == 2;
        let (u, t) = (r(4), r(3));
        let width = (u[2] - u[3]).min(t[2] - t[3]);
        let stall = width > 0
            && (u[2].min(t[2]) - u[3].max(t[3])) * 10 >= 7 * width
            && x.abs().max(y.abs()) * 10 < 3 * v;
        let fresh = w * (po - r(if y != 0 { 3 } else { 4 })[1]) >= 0;
        let a = (run || flat)
            && 2 * z >= 3 * x.max(y)
            && fresh
            && 2 * (close(3) - close(if run { 5 } else { 6 })) >= v
            && !stall;
        let second = y >= v && z >= 2 * v && z > y && fresh;
        let third = w * po - close(3) >= 3 * v && z >= 2 * v;
        if !(a || second || third) {
            return Value::Null;
        }
        let min = (4..=8).map(close).min().unwrap();
        let max = (4..=8).map(close).max().unwrap();
        let lift = min - (9..=14).map(close).min().unwrap();
        if 2 * (max - min) <= 3 * v && lift >= 2 * v && close(3).max(close(2)) > max
            || w * o >= close(2) && close(1) <= w * po
            || 10 * (close(2) - close(1)) >= 9 * z
        {
            return Value::Null;
        }
        let high = (3..=14).map(|k| body(k).abs()).max().unwrap();
        if z < high && z < 3 * v || 10 * (o - c).abs() >= 7 * z {
            return Value::Null;
        }
        let added = close(3) - close(5) < v && !second && !third;
        if added && !(q.min(x).min(y) > 0 && close(3) - w * r(5)[1] >= v) {
            return Value::Null;
        }
        let edge = |z: &Level| bounds(z.key(), w)[0];
        let Some(p) = self
            .history
            .at(n - 4)
            .iter()
            .filter(|p| p.lo <= pc && pc <= p.hi && [5, 3, 1].iter().all(|&k| close(k) < edge(p)))
            .min_by_key(|p| (edge(p), p.lo, p.hi))
        else {
            return Value::Null;
        };
        let route = [(a, "A"), (second, "B"), (third, "C")]
            .into_iter()
            .filter_map(|(yes, k)| yes.then_some(k))
            .collect::<Vec<_>>()
            .join("+");
        let (entry, stop) = if w == 1 {
            (l - 1, p.hi.max(h).max(ph) + 1)
        } else {
            (h + 1, p.lo.min(l).min(pl) - 1)
        };
        let band = nearest(&self.targets(false), w, edge(p))
            .filter(|t| bounds(t.core, w)[1] < w * entry)
            .map(|t| t.core);
        json!({"z":[w,p.lo,p.hi],"route":route,"added":added,"entry":entry,"stop":stop,"band":band})
    }
}
