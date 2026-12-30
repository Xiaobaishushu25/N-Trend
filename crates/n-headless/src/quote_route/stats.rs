//! Daily per-source aggregates. Network and disk I/O never run under the route mutex.
use super::*;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};

const WINDOWS: [i64; 5] = [1, 7, 30, 90, 365];

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct Timing {
    count: u64,
    sum_ms: u64,
    max_ms: u64,
    over_1s: u64,
}
impl Timing {
    fn add(&mut self, ms: u64) {
        self.count += 1;
        self.sum_ms += ms;
        self.max_ms = self.max_ms.max(ms);
        self.over_1s += u64::from(ms >= 1000);
    }
    pub(crate) fn quote(&mut self, recv_ms: i64, exchange_ms: i64) {
        if exchange_ms > 0 && recv_ms >= exchange_ms {
            self.add((recv_ms - exchange_ms) as u64);
        }
    }
    fn merge(&mut self, x: &Self) {
        self.count += x.count;
        self.sum_ms += x.sum_ms;
        self.max_ms = self.max_ms.max(x.max_ms);
        self.over_1s += x.over_1s;
    }
    fn summary(&self) -> Value {
        json!({"count":self.count,"avg_ms":(self.count>0).then(||self.sum_ms as f64/self.count as f64),
        "max_ms":(self.count>0).then_some(self.max_ms),"over_1s":self.over_1s})
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct Row {
    latency: Timing,
    outages: u64,
    switched: Timing,
    failed: u64,
    timeouts: u64,
    probe_failed: u64,
}
impl Row {
    fn merge(&mut self, x: &Self) {
        self.latency.merge(&x.latency);
        self.switched.merge(&x.switched);
        self.outages += x.outages;
        self.failed += x.failed;
        self.timeouts += x.timeouts;
        self.probe_failed += x.probe_failed;
    }
    fn summary(&self, source: &str) -> Value {
        json!({"source":source,"latency":self.latency.summary(),"outages":self.outages,
            "switched":self.switched.summary(),"failed":self.failed,"timeouts":self.timeouts,
            "probe_failed":self.probe_failed})
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    days: BTreeMap<NaiveDate, BTreeMap<String, Row>>,
    // Persist outage latches so a restart during one incident does not count it twice.
    down: BTreeSet<String>,
    #[serde(skip)]
    dirty: bool,
    #[serde(skip)]
    write_error: bool,
    #[serde(skip)]
    unreadable: bool,
}
impl Book {
    pub fn load(path: &Path) -> Self {
        let loaded: std::io::Result<Self> = fs::read(path)
            .and_then(|data| serde_json::from_slice(&data).map_err(std::io::Error::other));
        match loaded {
            Ok(mut book) => {
                book.prune(Local::now().date_naive());
                book
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                tracing::error!(%error,?path,"统计文件读取失败，保留原文件，本次仅在内存统计");
                Self {
                    unreadable: true,
                    ..Default::default()
                }
            }
        }
    }
    fn prune(&mut self, today: NaiveDate) {
        let start = today - chrono::Duration::days(364);
        while self
            .days
            .first_key_value()
            .is_some_and(|(date, _)| *date < start)
        {
            self.days.pop_first();
            self.dirty = true;
        }
    }
    fn row(&mut self, day: NaiveDate, source: SourceId) -> &mut Row {
        self.prune(day);
        self.dirty = true;
        self.days
            .entry(day)
            .or_default()
            .entry(source.label())
            .or_default()
    }
    fn connection(&mut self, day: NaiveDate, source: SourceId, down: bool) {
        if down {
            if self.down.insert(source.label()) {
                self.row(day, source).outages += 1;
            }
        } else if !self.down.is_empty() && self.down.remove(&source.label()) {
            self.dirty = true;
        }
    }
    pub fn interrupt(&mut self, source: SourceId) {
        let local = Local::now();
        if n_core::scheduler::is_trading_time(&local) && !in_close_boundary_minute(&local) {
            self.connection(local.date_naive(), source, true);
        }
    }
    pub fn recovered(&mut self, source: SourceId) {
        if !self.down.is_empty() {
            self.connection(Local::now().date_naive(), source, false);
        }
    }
    pub fn switched(&mut self, attempt: SwitchAttempt, now: Instant, failed: Option<&str>) {
        let row = self.row(Local::now().date_naive(), attempt.target);
        if let Some(reason) = failed {
            row.failed += 1;
            row.timeouts += u64::from(reason == "commit_timeout");
        } else {
            row.switched
                .add(now.saturating_duration_since(attempt.started).as_millis() as u64);
        }
    }
    pub fn probe_failed(&mut self, target: SourceId) {
        self.row(Local::now().date_naive(), target).probe_failed += 1;
    }
    pub fn windows(&self, today: NaiveDate) -> Value {
        let mut totals = BTreeMap::<&str, Row>::new();
        let mut days = self.days.range(..=today).rev().peekable();
        let mut windows = json!({});
        for n in WINDOWS {
            let from = today - chrono::Duration::days(n - 1);
            while days.peek().is_some_and(|(date, _)| **date >= from) {
                for (source, row) in days.next().unwrap().1 {
                    totals.entry(source).or_default().merge(row);
                }
            }
            windows[n.to_string()] = json!(totals
                .iter()
                .map(|(source, row)| row.summary(source))
                .collect::<Vec<_>>());
        }
        json!({"windows":windows,"since":self.days.first_key_value().map(|(d,_)|d),
            "storage_error":self.write_error || self.unreadable})
    }
    fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)?;
        Ok(())
    }
}

impl RouteRuntime {
    pub fn flush_stats(&self) {
        let Some(path) = self
            .snapshot_path
            .as_ref()
            .map(|p| p.with_file_name("quote_route_stats.json"))
        else {
            return;
        };
        let _writer = self.stats_writer.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = {
            let mut inner = self.lock();
            if !inner.stats.dirty || inner.stats.unreadable {
                return;
            }
            inner.stats.dirty = false;
            inner.stats.clone()
        };
        let result = snapshot.save(&path);
        let mut inner = self.lock();
        inner.stats.write_error = result.is_err();
        if let Err(error) = result {
            inner.stats.dirty = true;
            tracing::error!(%error,?path,"行情长期统计写入失败，下轮重试");
        }
    }
    pub(crate) fn tq_latency(&self, timing: Timing) {
        if timing.count > 0 {
            self.lock()
                .stats
                .row(Local::now().date_naive(), SourceId::Tianqin)
                .latency
                .merge(&timing);
        }
    }
}

#[derive(Default)]
pub(super) struct Observer {
    quiet_since: HashMap<SourceId, Instant>,
}
impl Observer {
    pub fn observe(
        &mut self,
        route: &RouteRuntime,
        sample: &opening::Sample<'_>,
        candidates: &[Candidate],
        cfg: &QuoteRouteConfig,
        coverage: &Coverage,
        now: Instant,
    ) {
        let local = sample.local;
        if !n_core::scheduler::is_trading_time(local) || in_close_boundary_minute(local) {
            self.quiet_since.clear();
            return;
        }
        let day = local.date_naive();
        let mut observations = Vec::new();
        let mut quiet = HashMap::new();
        for c in candidates {
            let source = c.source;
            let active = Some(source) == sample.active;
            let mut latency = Timing::default();
            let mut advancing = false;
            let mut monitored = false;
            if let Some(port) = source.ctp_port() {
                if cfg.market_port_disabled(port) {
                    continue;
                }
                if let Some(h) = sample.health.get(&port) {
                    if let Some(v) = sample.verdicts.get(&source) {
                        for row in &h.instruments {
                            if !n_core::scheduler::is_symbol_trading_time(&row.id, local) {
                                continue;
                            }
                            monitored = true;
                            if v.get(&row.id.to_ascii_uppercase()) != Some(&TickVerdict::Valid) {
                                continue;
                            }
                            if row.last_recv_at.is_finite() && row.last_exchange_ts.is_finite() {
                                latency.quote(
                                    (row.last_recv_at * 1000.).round() as i64,
                                    (row.last_exchange_ts * 1000.).round() as i64,
                                );
                            }
                            advancing |=
                                fresh_contract_quote(row, local.timestamp_millis() as f64 / 1000.);
                        }
                    }
                }
            } else if active {
                monitored = sample
                    .expected
                    .iter()
                    .any(|r| n_core::scheduler::is_symbol_trading_time(&r.contract, local));
                advancing = route
                    .active_progress_age(now)
                    .is_some_and(|age| age < Duration::from_secs(5));
            } else {
                continue;
            }
            let disconnected = !c.connected || !c.logged_in;
            let confirmed = active
                && matches!(
                    coverage.confirmed_fault.as_deref(),
                    Some(
                        "active_source_silent"
                            | "active_source_silent_open"
                            | "global_sequence_stalled_confirmed"
                    )
                );
            // A single missing health response isn't an outage. Require continued silence
            // for the full grace interval, or the router's own whole-feed evidence.
            let state = if confirmed && !advancing {
                Some(true)
            } else if advancing && !disconnected {
                Some(false)
            } else if disconnected || monitored {
                let since = *self.quiet_since.get(&source).unwrap_or(&now);
                quiet.insert(source, since);
                (now.saturating_duration_since(since) >= Duration::from_secs(SILENT_GRACE_SECS))
                    .then_some(true)
            } else {
                None
            };
            observations.push((source, latency, state));
        }
        self.quiet_since = quiet;
        let mut inner = route.lock();
        for (source, latency, state) in observations {
            if latency.count > 0 {
                inner.stats.row(day, source).latency.merge(&latency);
            }
            if let Some(down) = state {
                if sample.active != inner.active
                    && (Some(source) == sample.active || Some(source) == inner.active)
                {
                    continue;
                }
                if !down && inner.active == Some(source) && inner.down {
                    continue;
                }
                inner.stats.connection(day, source, down);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    const CTP: SourceId = SourceId::Ctp(8770);

    #[test]
    fn windows_are_weighted_skip_bad_clocks_and_prune_old_days() {
        let today = Local::now().date_naive();
        let mut book = Book::default();
        for (ago, lag) in [
            (365, 9999),
            (364, 1600),
            (7, 1000),
            (6, 400),
            (0, 100),
            (0, 100),
        ] {
            book.row(today - chrono::Duration::days(ago), CTP)
                .latency
                .quote(10000 + lag, 10000);
        }
        let timing = &mut book.row(today, CTP).latency;
        timing.quote(1, 2);
        timing.quote(100, 0);
        assert_eq!(book.days.len(), 4);
        let w = &book.windows(today)["windows"];
        assert_eq!(w["1"][0]["latency"]["count"], 2);
        assert_eq!(w["7"][0]["latency"]["avg_ms"], 200.);
        assert_eq!(w["30"][0]["latency"]["over_1s"], 1);
        assert_eq!(w["365"][0]["latency"]["max_ms"], 1600);
        assert!(w["365"][0]["switched"]["avg_ms"].is_null());
    }

    #[test]
    fn restart_keeps_latches_and_does_not_double_count_switches() {
        let dir = std::env::temp_dir().join(format!(
            "ntrend-stats-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let today = Local::now().date_naive();
        let route = RouteRuntime::new(Some(&dir));
        route.commit_stream(SourceId::Tianqin, "same", None);
        route.lock().stats.connection(today, CTP, true);
        route.request_manual_switch(CTP, "manual");
        let p = route.attempt();
        assert_eq!(route.commit_stream(CTP, "ctp", p), Some(true));
        assert_eq!(route.commit_stream(CTP, "ctp", p), None);
        assert_eq!(route.commit_stream(CTP, "ctp", None), Some(false));
        route.request_manual_switch(SourceId::Tianqin, "manual");
        let pending = route.attempt().unwrap();
        route.lock().expire(pending.deadline);
        route.abandon_target(pending);
        route.flush_stats();
        drop(route);
        let route = RouteRuntime::new(Some(&dir));
        route.lock().stats.connection(today, CTP, true);
        let rows = &route.view()["statistics"]["windows"]["1"];
        assert_eq!(rows[0]["source"], "ctp:8770");
        assert_eq!(rows[0]["outages"], 1);
        assert_eq!(rows[0]["switched"]["count"], 1);
        assert_eq!(rows[1]["failed"], 1);
        assert_eq!(rows[1]["timeouts"], 1);
        assert_eq!(rows[1]["switched"]["count"], 0);
        route.note_progress(CTP);
        route.lock().stats.connection(today, CTP, true);
        assert_eq!(route.view()["statistics"]["windows"]["1"][0]["outages"], 2);
        let path = dir.join("quote_route_stats.json");
        fs::write(&path, b"invalid").unwrap();
        let bad = RouteRuntime::new(Some(&dir));
        bad.lock().stats.probe_failed(CTP);
        bad.flush_stats();
        assert!(bad.view()["statistics"]["storage_error"] == true);
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
        fs::remove_file(path).unwrap();
        fs::remove_file(dir.join("quote_route.json")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn standby_sampling_excludes_replay_and_counts_silence_once() {
        let local = Local.with_ymd_and_hms(2026, 12, 8, 9, 10, 0).unwrap();
        let ts = local.timestamp() as f64;
        let health = CtpMarketHealth {
            connected: true,
            logged_in: true,
            stream_id: "s".into(),
            capability: Capability::Full,
            subscribed: vec!["bu2701".into()],
            subscribed_count: 1,
            buffer_size: 0,
            latest_seq_id: 1,
            last_tick_time: ts,
            instruments: vec![InstrumentHealth {
                id: "bu2701".into(),
                count: 1,
                last_recv_at: ts,
                last_exchange_ts: ts - 0.125,
                ..Default::default()
            }],
        };
        let c = Candidate::from_health(CTP, Some(&health), false, false);
        let health = BTreeMap::from([(8770, health)]);
        let route = RouteRuntime::new(None);
        let now = Instant::now();
        let mut observer = Observer::default();
        for (offset, verdict) in [
            (0, TickVerdict::BaselineOnly),
            (2, TickVerdict::Valid),
            (4, TickVerdict::Stale),
            (24, TickVerdict::Silent),
            (26, TickVerdict::Silent),
        ] {
            let verdicts =
                BTreeMap::from([(CTP, BTreeMap::from([("BU2701".to_owned(), verdict)]))]);
            let sample = opening::Sample {
                local: &local,
                active: None,
                expected: &[],
                health: &health,
                verdicts: &verdicts,
            };
            observer.observe(
                &route,
                &sample,
                std::slice::from_ref(&c),
                &QuoteRouteConfig::default(),
                &Coverage::unknown(),
                now + Duration::from_secs(offset),
            );
        }
        let row = &route.lock().stats.windows(local.date_naive())["windows"]["1"][0];
        assert_eq!(row["latency"]["count"], 1);
        assert_eq!(row["latency"]["avg_ms"], 125.);
        assert_eq!(row["outages"], 1);
    }

    #[test]
    fn switch_timer_includes_probe_but_not_failed_attempts() {
        let mut book = Book::default();
        let start = Instant::now();
        let p = SwitchAttempt {
            started: start,
            deadline: start + Duration::from_secs(6),
            generation: 1,
            target: CTP,
        };
        book.switched(p, start + Duration::from_millis(3456), None);
        book.switched(p, p.deadline, Some("commit_timeout"));
        book.probe_failed(CTP);
        let row = &book.windows(Local::now().date_naive())["windows"]["1"][0];
        assert_eq!(row["switched"]["avg_ms"], 3456.);
        assert_eq!(row["failed"], 1);
        assert_eq!(row["probe_failed"], 1);
    }
}
