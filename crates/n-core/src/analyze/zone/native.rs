//! One closed bar per step. Reaction 02 consumes the previous published bands;
//! only the overlap veto may inspect the newly selected main bands.
use super::{
    scanner::{median2, vol, Proposal, Row},
    selection::{Book, Level, Obstacle},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[path = "filters.rs"]
mod filters;
#[path = "reaction.rs"]
mod reaction;
use reaction::Visit;

type Signature = Vec<(usize, char, i64, [i64; 4], Option<usize>)>;

#[derive(Default, Serialize, Deserialize)]
pub struct Engine {
    pub through: usize,
    book: Book,
    signature: Option<Signature>,
    visits: Vec<([i64; 2], Visit)>,
    history: History,
    obstacles: Vec<Obstacle>,
}
#[derive(Default, Serialize, Deserialize)]
struct History(Vec<(usize, Vec<Level>)>);
impl History {
    fn at(&self, n: usize) -> &[Level] {
        let count = self.0.partition_point(|(start, _)| *start <= n);
        if count == 0 {
            &[]
        } else {
            &self.0[count - 1].1
        }
    }
    fn has(&self, n: usize, key: [i64; 2]) -> bool {
        self.at(n).iter().any(|z| z.key() == key)
    }
}
impl Engine {
    pub fn step(
        &mut self,
        b: &[Row],
        tick: f64,
        pool: Vec<Proposal>,
        audit: Option<&mut Value>,
    ) -> (Value, Option<Value>) {
        let n = b.len();
        debug_assert!(n == 460 || self.through + 1 == n);
        let selected = self.book.step(b, pool);
        if self
            .history
            .0
            .last()
            .is_none_or(|(_, zones)| *zones != selected.zones)
        {
            self.history.0.push((n, selected.zones));
        }
        let context = Context {
            b,
            tick,
            history: &self.history,
            obstacles: &self.obstacles,
        };
        let (verdict, conflict, important) = context.reaction(&mut self.visits, audit);
        let rc5 = context.rc5();
        let changed = self.signature.as_ref() != Some(&selected.signature);
        let event = if changed || important || conflict || !rc5.is_null() {
            let mut e = json!({"n":n,"bands":selected.signature,"rc5":rc5,"conflict":conflict});
            if let Some(v) = &verdict {
                e["verdict"] = v.clone()
            }
            Some(e)
        } else {
            None
        };
        self.through = n;
        self.signature = Some(selected.signature);
        self.obstacles = selected.obstacles;
        let obstacles: Vec<_> = self
            .obstacles
            .iter()
            .map(|o| json!([o.zone.array(), o.core, o.weak]))
            .collect();
        let mut latest = json!({"n":n,"bands":selected.bands,"obstacles":obstacles,"changes":selected.changes,"conflict":conflict,"rc5":rc5});
        if let Some(v) = verdict {
            latest["verdict"] = v
        }
        (latest, event)
    }
}

struct Context<'a> {
    b: &'a [Row],
    tick: f64,
    history: &'a History,
    obstacles: &'a [Obstacle],
}
fn bounds([lo, hi]: [i64; 2], s: i64) -> [i64; 2] {
    if s == 1 {
        [lo, hi]
    } else {
        [-hi, -lo]
    }
}
fn role(c: i64, [lo, hi]: [i64; 2]) -> i64 {
    if c <= lo && c < hi {
        1
    } else if c >= hi && c > lo {
        -1
    } else {
        0
    }
}
fn outside(c: i64, [lo, hi]: [i64; 2]) -> i64 {
    if c < lo {
        1
    } else if c > hi {
        -1
    } else {
        0
    }
}
#[derive(Clone, Copy)]
struct Target {
    side: i64,
    outer: [i64; 2],
    core: [i64; 2],
    weak: bool,
    local: bool,
}
impl Context<'_> {
    fn targets(&self, local: bool) -> Vec<Target> {
        let i = self.b.len() - 1;
        let mut targets = vec![];
        let mut extras = vec![];
        for &z in self.history.at(i) {
            let key = z.key();
            let side = if z.broken.is_some() {
                role(self.b[i - 1][4], key)
            } else {
                z.s
            };
            let t = Target {
                side,
                outer: key,
                core: key,
                weak: false,
                local: false,
            };
            targets.push(t);
            let now = role(self.b[i][4], key);
            if z.broken.is_some() && now != 0 && now != side {
                extras.push(Target { side: now, ..t })
            }
        }
        targets.extend(extras);
        if local {
            for o in self.obstacles {
                let z = o.zone;
                let key = z.key();
                let side = if z.broken.is_some() {
                    role(self.b[i - 1][4], key)
                } else {
                    z.s
                };
                let t = Target {
                    side,
                    outer: key,
                    core: o.core,
                    weak: o.weak.is_some(),
                    local: true,
                };
                targets.push(t);
                let now = role(self.b[i][4], key);
                if now != 0 && now != side {
                    targets.push(Target { side: now, ..t })
                }
            }
        }
        targets
    }
}
fn nearest(all: &[Target], s: i64, edge: i64) -> Option<Target> {
    all.iter()
        .filter(|t| t.side == -s && bounds(t.outer, s)[1] < edge && bounds(t.core, s)[1] < edge)
        .min_by_key(|t| -bounds(t.core, s)[1])
        .copied()
}
// Match positive half-way ties in the research decimal labels.
fn fixed(x: f64) -> String {
    let a = x.abs();
    let n = if (a * 8.).fract() == 0. && (a * 8.) as i64 % 2 == 1 {
        format!("{:.2}", a + f64::EPSILON * a)
    } else {
        format!("{a:.2}")
    };
    if x < 0. {
        format!("-{n}")
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zone_ds1_threshold_and_mirror() {
        for (last, unresolved, group, pass) in [
            (8, false, "B", true),
            (8, true, "A", true),
            (9, false, "D", false),
            (9, true, "C", false),
        ] {
            for side in [1, -1] {
                let mut bars = vec![[0, 100, 105, 95, 100]; 470];
                bars[460] = [460, 90, 95, 85, 90];
                for (k, r) in bars.iter_mut().enumerate().take(469).skip(465) {
                    let p = if unresolved && k >= 467 { 90 } else { 100 };
                    *r = [k as i64, p, p + last - 4, p - 4, p];
                }
                bars[469] = [469, 100, 112, 100, 110];
                if side < 0 {
                    for r in &mut bars {
                        *r = [r[0], -r[1], -r[3], -r[2], -r[4]]
                    }
                }
                let key = bounds([98, 102], side);
                let history = History(vec![(
                    460,
                    vec![Level {
                        s: side,
                        lo: key[0],
                        hi: key[1],
                        broken: None,
                    }],
                )]);
                let context = Context {
                    b: &bars,
                    tick: 1.,
                    history: &history,
                    obstacles: &[],
                };
                let (m, _, ok) = context.ds1(461, key, side);
                assert_eq!(ok, pass, "{m}");
                assert_eq!(m["group"], group);
                assert_eq!(m["highQuality"], pass && unresolved)
            }
        }
    }

    #[test]
    fn zone_previous_band_only_and_overlap_veto() {
        let mut b = vec![[0, 105, 110, 100, 105]; 461];
        b[460] = [460, 101, 103, 94, 95];
        let zone = Level {
            s: -1,
            lo: 98,
            hi: 102,
            broken: None,
        };
        let current = Level {
            s: 1,
            lo: 94,
            hi: 99,
            broken: None,
        };
        let history = History(vec![(460, vec![zone]), (461, vec![current])]);
        let context = Context {
            b: &b,
            tick: 1.,
            history: &history,
            obstacles: &[],
        };
        let (r, conflict, _) = context.reaction(&mut vec![], None);
        let r = r.unwrap();
        assert!(!conflict);
        assert_eq!(r["z"], json!([-1, 98, 102]));
        assert_eq!(r["tags"], json!(["D"]));
        assert_eq!(r["state"], "观察");
        assert!(r.get("entry").is_none() && r.get("stop").is_none());
        assert!(r["reason"].as_str().unwrap().contains("重叠新主框"));
    }
}
