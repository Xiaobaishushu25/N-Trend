//! Persistent 1.88 identities and Q1 admission, in one-based contract time.
use super::scanner::{Proposal, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;

#[derive(Default, Serialize, Deserialize)]
pub struct Book {
    records: Vec<Record>,
    serial: usize,
    slots: [Option<usize>; 3],
    ranges: Vec<i64>,
}
#[derive(Default, Serialize, Deserialize)]
struct Record {
    id: usize,
    p: Proposal,
    role: i64,
    confirmed: Option<usize>,
    switched: Option<usize>,
    broken: Option<usize>,
    away: bool,
    tests: Vec<usize>,
    weak: Option<usize>,
    visits: usize,
    strong: bool,
    pass: Option<Admission>,
}
#[derive(Serialize, Deserialize)]
struct Admission {
    at: usize,
    span: usize,
    segments: usize,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub struct Level {
    pub s: i64,
    pub lo: i64,
    pub hi: i64,
    pub broken: Option<usize>,
}
impl Level {
    pub fn key(self) -> [i64; 2] {
        [self.lo, self.hi]
    }
    pub fn array(self) -> Vec<i64> {
        let mut a = vec![self.s, self.lo, self.hi];
        if let Some(n) = self.broken {
            a.push(n as i64)
        }
        a
    }
}
#[derive(Serialize, Deserialize)]
pub struct Obstacle {
    pub zone: Level,
    pub core: [i64; 2],
    pub weak: Option<usize>,
}
pub struct Selection {
    pub zones: Vec<Level>,
    pub obstacles: Vec<Obstacle>,
    pub bands: Vec<Value>,
    pub changes: Vec<Value>,
    pub signature: Vec<(usize, char, i64, [i64; 4], Option<usize>)>,
}
fn visits(h: &[usize]) -> usize {
    usize::from(!h.is_empty()) + h.windows(2).filter(|w| w[1] - w[0] >= 6).count()
}
fn common(a: &Proposal, b: &Proposal) -> usize {
    let mut shared: Vec<_> = a
        .before
        .iter()
        .chain(&a.hits)
        .copied()
        .filter(|i| b.before.contains(i) || b.hits.contains(i))
        .collect();
    shared.sort_unstable();
    shared.dedup();
    visits(&shared)
}
fn same(a: &Proposal, b: &Proposal) -> bool {
    a.e[0] == b.e[0] && a.e[3] == b.e[3]
}
fn overlap(a: &Proposal, b: &Proposal) -> i64 {
    a.e[3].min(b.e[3]) - a.e[0].max(b.e[0])
}
fn merge(a: &mut Vec<usize>, b: impl IntoIterator<Item = usize>) {
    a.extend(b);
    a.sort_unstable();
    a.dedup()
}
fn recent(p: &Proposal, n: usize) -> &[usize] {
    &p.hits[p.hits.partition_point(|i| *i <= n - 160)..]
}
fn change(out: &mut Vec<Value>, z: &Record, why: &str) {
    out.push(json!({"id":z.id,"e":z.p.e,"why":format!("1.88 · {why}")}))
}
impl Record {
    fn level(&self) -> Level {
        Level {
            s: self.p.s,
            lo: self.p.e[0],
            hi: self.p.e[3],
            broken: self.broken,
        }
    }
    fn obstacle(&self) -> Obstacle {
        Obstacle {
            zone: self.level(),
            core: [self.p.e[1], self.p.e[2]],
            weak: self.weak,
        }
    }
    fn update(
        &mut self,
        b: &[Row],
        ranges: &[i64],
        candidate: Option<&Proposal>,
        new: bool,
        out: &mut Vec<Value>,
    ) -> bool {
        let n = b.len();
        let [lo, _, _, hi] = self.p.e;
        if !new && candidate.is_none() && self.confirmed.is_none() {
            change(out, self, "未入选的候选已撤回");
            return false;
        }
        let mut fresh = Vec::new();
        if let Some(p) = candidate.filter(|p| p.s == self.role) {
            for &i in &p.hits {
                if self.switched.is_some_and(|k| i < k) && !self.p.hits.contains(&i) {
                    continue;
                }
                if (lo..=hi).contains(&b[i - 1][if self.role == 1 { 2 } else { 3 }]) {
                    fresh.push(i)
                }
            }
        }
        let renewed = self.weak.is_some_and(|k| {
            fresh.iter().any(|&i| {
                i > k
                    && !self.p.hits.contains(&i)
                    && i - self
                        .p
                        .hits
                        .iter()
                        .rev()
                        .find(|&&h| h < i)
                        .copied()
                        .unwrap_or(0)
                        >= 6
            })
        });
        merge(&mut self.p.hits, fresh);
        if self.p.hits.last().is_some_and(|&x| x <= n - 160) {
            change(out, self, "160 根内无有效依据，归档");
            return false;
        }
        let price = b[n - 1][4];
        let through = |c| if self.p.s == 1 { c > hi } else { c < lo };
        if self.broken.is_none() && through(price) && (new || !through(b[n - 2][4])) {
            self.broken = Some(n);
            change(out, self, "首次收破原框")
        }
        let d = self.role * (price - if self.role == 1 { hi } else { lo });
        if d <= 0 {
            self.away = false;
            self.tests.clear()
        } else if !self.away {
            self.away = d >= ranges[ranges.len() - 1]
        } else if (lo..=hi).contains(&b[n - 1][if self.role == 1 { 3 } else { 2 }]) {
            self.tests.push(n);
            if self.tests.len() >= 2
                && (self.tests.len() >= 3 || n - self.tests[0] >= 3 || self.p.hits.len() >= 3)
            {
                merge(&mut self.p.before, self.p.hits.drain(..));
                self.p.hits = std::mem::take(&mut self.tests);
                self.role = -self.role;
                self.switched = Some(n);
                self.away = false;
                change(out, self, "离开 1V 后回试确认换侧")
            }
        }
        let (mut side, mut cross, mut inside) = (0, 0, 0);
        for (r, &v) in b[n - 160..].iter().zip(ranges) {
            let c = r[4];
            let next = if c > hi {
                1
            } else if c < lo {
                -1
            } else {
                inside += 1;
                continue;
            };
            if (c - hi).max(lo - c) < v {
                continue;
            }
            if side != 0 && side != next {
                cross += 1
            }
            side = next;
        }
        if cross >= 3 && inside >= 16 {
            if self.weak.is_none() {
                self.weak = Some(n);
                change(out, self, "有效贯穿和停留达到弱化条件")
            }
            self.pass = None;
        } else if renewed {
            self.weak = None;
            change(out, self, "新增独立依据，重新确认")
        }
        true
    }
}
impl Book {
    pub fn step(&mut self, b: &[Row], mut pool: Vec<Proposal>) -> Selection {
        let n = b.len();
        if self.ranges.len() == 160 {
            self.ranges.remove(0);
        }
        let missing = 160 - self.ranges.len();
        for i in n - missing..n {
            self.ranges.push(super::scanner::vol(b, i + 1).max(1));
        }
        pool.retain(|p| {
            p.level == 2
                || matches!(
                    p.reason.as_str(),
                    "间距不足" | "两侧空间不足" | "长期边界优先" | "空间冲突"
                )
        });
        let mut changes = vec![];
        let mut pairs = vec![];
        for (i, z) in self.records.iter().enumerate() {
            for (j, p) in pool.iter().enumerate() {
                let exact = same(&z.p, p);
                let inter = overlap(&z.p, p);
                if !exact && (inter <= 0 || (z.p.s != p.s && z.role != p.s)) {
                    continue;
                }
                let shared = common(&z.p, p);
                if !exact && shared < 2 {
                    continue;
                }
                let width = z.p.e[3].max(p.e[3]) - z.p.e[0].min(p.e[0]);
                let iou = if width == 0 {
                    1.
                } else {
                    inter as f64 / width as f64
                };
                pairs.push((exact, shared, iou, z.id, i, j));
            }
        }
        pairs.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(b.1.cmp(&a.1))
                .then(b.2.total_cmp(&a.2))
                .then(a.3.cmp(&b.3))
        });
        let mut matched = vec![None; self.records.len()];
        let mut used = vec![false; pool.len()];
        for (_, _, _, _, i, j) in pairs {
            if !used[j] && matched[i].is_none() {
                matched[i] = Some(&pool[j]);
                used[j] = true
            }
        }
        let mut next = vec![];
        for (mut r, p) in self.records.drain(..).zip(matched) {
            if r.update(b, &self.ranges, p, false, &mut changes) {
                next.push(r)
            }
        }
        for (p, used) in pool.into_iter().zip(used) {
            if used
                || p.hits.last().is_some_and(|&x| x <= n - 160)
                || next.iter().any(|r| {
                    same(&r.p, &p)
                        || ((r.p.s == p.s || r.role == p.s)
                            && overlap(&r.p, &p) > 0
                            && common(&r.p, &p) >= 2)
                })
            {
                continue;
            }
            self.serial += 1;
            let mut r = Record {
                id: self.serial,
                role: p.s,
                p,
                ..Default::default()
            };
            change(&mut changes, &r, "登记候选");
            if r.update(b, &self.ranges, None, true, &mut changes) {
                next.push(r)
            }
        }
        next.sort_by_key(|r| (r.confirmed.unwrap_or(usize::MAX), r.id));
        for z in next {
            if let Some(a) = self
                .records
                .iter_mut()
                .find(|a| a.role == z.role && overlap(&a.p, &z.p) > 0 && common(&a.p, &z.p) >= 2)
            {
                let [lo, _, _, hi] = a.p.e;
                let extra = z.p.hits.iter().copied().filter(|&i| {
                    i >= a.switched.unwrap_or(0)
                        && (lo..=hi).contains(&b[i - 1][if z.role == 1 { 2 } else { 3 }])
                });
                merge(&mut a.p.hits, extra);
                changes.push(json!({"id":z.id,"e":z.p.e,"mergedInto":a.id,"why":format!("1.88 · 同侧共同依据，合入 #{}",a.id)}));
            } else {
                self.records.push(z)
            }
        }
        for z in &mut self.records {
            let h = recent(&z.p, n);
            z.visits = visits(h);
            z.strong = z.visits >= 2 && h[h.len() - 1] - h[0] >= 8;
        }
        self.select(n, b[n - 1][4], changes)
    }
    fn select(&mut self, n: usize, c: i64, mut changes: Vec<Value>) -> Selection {
        let records = &self.records;
        let v = self.ranges[159];
        let active = || records.iter().enumerate().filter(|(_, z)| z.weak.is_none());
        let [mut mid, mut upper, mut lower] = self
            .slots
            .map(|id| active().find(|(_, z)| Some(z.id) == id).map(|(i, _)| i));
        let edge = |i: usize| records[i].p.e;
        let gap = |i: usize, j: usize| (edge(i)[0] - edge(j)[3]).max(edge(j)[0] - edge(i)[3]);
        let fits = |i: usize, j: usize| {
            gap(i, j) >= 2 * v || gap(i, j) >= v && records[i].strong && records[j].strong
        };
        let mut action = "";
        if mid.is_none() {
            mid = active()
                .min_by_key(|(_, z)| {
                    (
                        (z.p.e[0] - c).max(c - z.p.e[3]).max(0),
                        Reverse(z.visits),
                        z.id,
                    )
                })
                .map(|(i, _)| i);
            if let Some(m) = mid {
                action = if self.slots[0].is_some() {
                    "核心退出，重新定位"
                } else {
                    "初选核心"
                };
                upper = upper.filter(|&i| edge(i)[0] > edge(m)[3] && fits(i, m));
                lower = lower.filter(|&i| edge(i)[3] < edge(m)[0] && fits(i, m));
            } else {
                upper = None;
                lower = None
            }
        } else if upper.is_some_and(|i| c >= edge(i)[0]) {
            lower = mid;
            mid = upper.take();
            action = "收盘到达 A，上移"
        } else if lower.is_some_and(|i| c <= edge(i)[3]) {
            upper = mid;
            mid = lower.take();
            action = "收盘到达 C，下移"
        }
        if let Some(m) = mid {
            let neighbor = |above: bool| {
                active()
                    .filter(|&(i, _)| fits(m, i) && (edge(i)[0] > edge(m)[3]) == above)
                    .min_by_key(|&(i, z)| (gap(i, m), Reverse(z.visits), z.id))
                    .map(|(i, _)| i)
            };
            upper = upper.or_else(|| neighbor(true));
            lower = lower.or_else(|| neighbor(false));
            if !action.is_empty() {
                change(&mut changes, &records[m], &format!("{action} · B"))
            }
        }
        let chosen = [mid, upper, lower];
        let ids = chosen.map(|idx| idx.map(|i| records[i].id));
        let mut local = vec![];
        let mut faint = vec![];
        for (i, z) in records.iter().enumerate() {
            if chosen.contains(&Some(i)) {
                continue;
            }
            if z.weak.is_some() || chosen.iter().flatten().any(|&j| !fits(i, j)) {
                local.push(i)
            } else {
                faint.push(i)
            }
        }
        for id in self.slots.iter().flatten() {
            if ids.contains(&Some(*id)) {
                continue;
            }
            if let Some((i, z)) = records.iter().enumerate().find(|(_, z)| z.id == *id) {
                let why = if z.weak.is_some() {
                    "结构弱化"
                } else if local.contains(&i) {
                    "间距不足"
                } else {
                    "主区未更换，保留障碍"
                };
                change(&mut changes, z, &format!("退出主图 · {why}"))
            }
        }
        for &i in chosen.iter().flatten() {
            let z = &mut self.records[i];
            let fresh = z.confirmed.is_none();
            z.confirmed.get_or_insert(n);
            if !self.slots.contains(&Some(z.id)) {
                change(
                    &mut changes,
                    z,
                    if fresh {
                        "首次入选并锁定"
                    } else {
                        "重新入选"
                    },
                )
            }
        }
        self.slots = ids;
        let mut obstacles: Vec<_> = local
            .into_iter()
            .chain(faint)
            .filter(|&i| {
                !chosen
                    .iter()
                    .flatten()
                    .any(|&j| same(&self.records[i].p, &self.records[j].p))
            })
            .map(|i| self.records[i].obstacle())
            .collect();
        let mut result = Selection {
            zones: vec![],
            bands: vec![],
            changes,
            obstacles: vec![],
            signature: vec![],
        };
        for (idx, slot) in chosen.into_iter().zip(['B', 'A', 'C']) {
            let Some(i) = idx else { continue };
            let z = &mut self.records[i];
            if z.pass.is_none() && z.strong {
                let h = recent(&z.p, n);
                let span = h[h.len() - 1] - h[0];
                z.pass = Some(Admission {
                    at: n,
                    segments: z.visits,
                    span,
                });
                result.changes.push(json!({"id":z.id,"e":z.p.e,"why":format!("Q1 通过 · {} 段，跨度 {span} 根",z.visits)}))
            }
            if z.pass.is_none() {
                obstacles.push(z.obstacle());
                continue;
            }
            let mut band = json!({"id":z.id,"s":z.p.s,"e":z.p.e,"role":z.role,"slot":slot,"pass":z.pass,"hits":z.p.hits,"before":z.p.before,"visits":z.visits,"confirmed":z.confirmed});
            if let Some(t) = z.broken {
                band["broken"] = json!(t)
            }
            if let Some(t) = z.switched {
                band["switched"] = json!(t)
            }
            result.bands.push(band);
            result.signature.push((z.id, slot, z.role, z.p.e, z.broken));
            result.zones.push(z.level());
        }
        result.obstacles = obstacles;
        result.zones.sort_by_key(|z| z.broken.is_some());
        result
    }
}
