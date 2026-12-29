//! Closed-bar scheduling. The outer scan gate / symbol lock serializes a
//! symbol. Never hold the cursor writer across analysis, network or event IO.
use super::*;
use crate::analyze::model::SingleBarAlert;
use crate::analyze::strategy::{MarketSnapshot, SingleBarAnalyzer};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

pub(super) struct Scheduler {
    cpu: Arc<tokio::sync::Semaphore>,
    writer: Mutex<()>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            // Same upper bound as CloseScanMode::Parallel, including previews.
            cpu: Arc::new(tokio::sync::Semaphore::new(2)),
            writer: Mutex::new(()),
        }
    }
}

impl Scheduler {
    pub(super) async fn run<A>(
        &self,
        analyzer: A,
        snapshot: &SharedSnapshot,
        from: usize,
    ) -> Result<A::Output>
    where
        A: StrategyAnalyzer + Send + 'static,
        A::Output: Send + 'static,
    {
        let worker = snapshot.clone();
        self.compute(move || analyzer.analyze(worker.view(), from))
            .await
    }

    async fn compute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        let permit = self.cpu.clone().acquire_owned().await?;
        Ok(tokio::task::spawn_blocking(move || {
            // A cancelled waiter must not free capacity while its CPU job runs.
            let _permit = permit;
            work()
        })
        .await?)
    }

    pub(super) async fn save(
        &self,
        db: &DatabaseConnection,
        key: String,
        value: String,
    ) -> Result<()> {
        let settings = HashMap::from([(key, value)]);
        let _write = self.writer.lock().await;
        repo::set_settings(db, &settings).await
    }
}

pub fn n_cursor_key(symbol: &str) -> String {
    format!("r3_scan_cursor_v1:{EVENT_LOGIC_VERSION}:{symbol}")
}

// Compact latest-state analyzers only. Event streams such as N keep their
// own durable event tables and commit their cursor after lifecycle writes.
pub(super) trait LatestAnalysis: StrategyAnalyzer {
    const ID: &'static str;
    const VERSION: u32;

    fn key(symbol: &str) -> String {
        format!("analysis:15m:{}:v{}:{symbol}", Self::ID, Self::VERSION)
    }
}

impl LatestAnalysis for SingleBarAnalyzer {
    const ID: &'static str = "single_bar";
    const VERSION: u32 = 1;
}

#[derive(Serialize, Deserialize)]
struct Checkpoint<T> {
    last_bar_end: String,
    history_hash: String,
    output: T,
}

pub(super) struct Plan {
    pub snapshot: SharedSnapshot,
    pub hash: String,
    pub saved: Option<R3ScanCursor>,
    pub start: usize,
    pub single: Option<SingleBarAlert>,
}

impl Plan {
    pub async fn claim_n(
        &self,
        db: &DatabaseConnection,
        end: &str,
        fingerprint: &str,
    ) -> Result<bool> {
        let market = self.snapshot.view();
        if self.start < market.bars15.len() {
            repo::begin_scan_watermark(
                db,
                market.symbol,
                "15m",
                end,
                EVENT_LOGIC_VERSION,
                fingerprint,
            )
            .await?;
            return Ok(true);
        }
        repo::claim_scan_watermark(
            db,
            market.symbol,
            "15m",
            end,
            EVENT_LOGIC_VERSION,
            fingerprint,
        )
        .await
    }

    pub fn from(&self, events_hash: &str) -> usize {
        if self
            .saved
            .as_ref()
            .is_some_and(|c| c.event_key_hash == events_hash)
        {
            self.start
        } else {
            0
        }
    }
}

/// Compute all requested hashes in one pass. No per-bar strings are kept.
fn fingerprints(market: MarketSnapshot<'_>, mut ends: Vec<usize>) -> HashMap<usize, String> {
    ends.sort_unstable();
    ends.dedup();
    let mut hashes = HashMap::with_capacity(ends.len());
    let mut hash = blake3::Hasher::new();
    hash.update(b"N-Trend/R3/forward-cursor-v1");
    hash.update(&market.tick.to_bits().to_le_bytes());
    use std::fmt::Write;
    let mut timestamp = String::with_capacity(19);
    let mut start = 0;
    for end in ends {
        for bar in &market.bars15[start..end] {
            timestamp.clear();
            write!(timestamp, "{}:00", bar.dt).expect("writing to a String cannot fail");
            hash.update(timestamp.as_bytes());
            for value in [bar.open, bar.high, bar.low, bar.close, bar.volume, bar.hold] {
                hash.update(&value.to_bits().to_le_bytes());
            }
            hash.update(&[u8::from(bar.rollover)]);
        }
        hashes.insert(end, hash.finalize().to_hex().to_string());
        start = end;
    }
    hashes
}

fn position(source: &SharedSnapshot, last: Option<&str>) -> usize {
    last.and_then(|ts| source.through_ts(ts))
        .map_or(0, |s| s.view().bars15.len())
}

fn resume(hashes: &HashMap<usize, String>, pos: usize, old: Option<&str>) -> usize {
    if pos > 0 && hashes.get(&pos).map(String::as_str) == old {
        pos
    } else {
        0
    }
}

pub(super) struct Round {
    pub plan: Plan,
    pub target_hash: String,
    pub retry: Option<anyhow::Error>,
}

impl Services {
    // A latest-state result and its cursor are a single SQLite value. A failed
    // write leaves the old prefix recoverable. No append-only result backlog.
    async fn latest<A>(
        &self,
        analyzer: A,
        snapshot: &SharedSnapshot,
        from: usize,
        hash: &str,
        old: Option<Checkpoint<A::Output>>,
    ) -> Result<A::Output>
    where
        A: LatestAnalysis + Send + 'static,
        A::Output: Serialize + Send + 'static,
    {
        let market = snapshot.view();
        if from == market.bars15.len() {
            return Ok(old.ok_or_else(|| anyhow!("missing checkpoint"))?.output);
        }
        let output = self.analysis.run(analyzer, snapshot, from).await?;
        let checkpoint = Checkpoint {
            last_bar_end: market.bars15.last().unwrap().dt.to_bar_ts(),
            history_hash: hash.to_owned(),
            output: &output,
        };
        let value = serde_json::to_string(&checkpoint)?;
        anyhow::ensure!(value.len() <= 16384, "oversized {} checkpoint", A::ID);
        self.analysis
            .save(&self.db, A::key(market.symbol), value)
            .await?;
        Ok(output)
    }

    /// Both views refer to the same revision. Each lane may extend a late
    /// correction only as far as its own previously committed endpoint.
    pub(super) async fn prepare_round(
        &self,
        source: &SharedSnapshot,
        target: SharedSnapshot,
    ) -> Result<Round> {
        use crate::storage::entities::settings;
        let market = source.view();
        let requested = target.view().bars15;
        anyhow::ensure!(
            market.state == BarState::Closed
                && target.view().state == BarState::Closed
                && target.view().symbol == market.symbol
                && target.view().tick.to_bits() == market.tick.to_bits()
                && !requested.is_empty()
                && requested.len() <= market.bars15.len()
                && std::ptr::eq(requested, &market.bars15[..requested.len()]),
            "invalid closed snapshot"
        );
        let n_key = n_cursor_key(market.symbol);
        let single_key = SingleBarAnalyzer::key(market.symbol);
        let rows = settings::Entity::find()
            .filter(settings::Column::Key.is_in([n_key.clone(), single_key.clone()]))
            .all(&self.db)
            .await?;
        let read = |key: &str| rows.iter().find(|r| r.key == key).map(|r| r.value.as_str());
        let valid_end = |ts: &str| {
            ts.len() == 19
                && ts.is_ascii()
                && ts.ends_with(":00")
                && NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S").is_ok()
        };
        let saved = read(&n_key)
            .and_then(|s| serde_json::from_str::<R3ScanCursor>(s).ok())
            .filter(|c| valid_end(&c.last_bar_end));
        let single = read(&single_key)
            .and_then(|s| serde_json::from_str::<Checkpoint<Option<SingleBarAlert>>>(s).ok())
            .filter(|c| {
                valid_end(&c.last_bar_end)
                    && c.output.as_ref().is_none_or(|alert| {
                        alert.symbol == market.symbol
                            && alert.trigger_bar_ts == c.last_bar_end
                            && alert.timeframe == "15m"
                    })
            });
        let n_last = saved.as_ref().map(|c| c.last_bar_end.as_str());
        let single_last = single.as_ref().map(|c| c.last_bar_end.clone());
        let n_pos = position(source, n_last);
        let single_pos = position(source, single_last.as_deref());
        let end = requested.len();
        let ts = requested.last().unwrap().dt.to_bar_ts();
        let later = |last: Option<&str>| -> Result<SharedSnapshot> {
            match last.filter(|s| *s > ts.as_str()) {
                Some(last) => source
                    .through_ts(last)
                    .ok_or_else(|| anyhow!("{} 已提交的扫描边界缺失: {last}", market.symbol)),
                None => Ok(target.clone()),
            }
        };
        let worker = source.clone();
        let hashes = self
            .analysis
            .compute(move || fingerprints(worker.view(), vec![end, n_pos, single_pos]))
            .await?;
        let single_from = resume(
            &hashes,
            single_pos,
            single.as_ref().map(|c| c.history_hash.as_str()),
        );
        let single_result = async {
            let input = later(single_last.as_deref())?;
            let len = input.view().bars15.len();
            let output = self
                .latest(
                    SingleBarAnalyzer,
                    &input,
                    single_from,
                    &hashes[&len],
                    single,
                )
                .await?;
            Ok::<_, anyhow::Error>((len, output))
        }
        .await;
        let snapshot = later(n_last)?;
        let len = snapshot.view().bars15.len();
        let start = resume(
            &hashes,
            n_pos,
            saved.as_ref().map(|c| c.history_hash.as_str()),
        );
        let retry = single_result
            .as_ref()
            .err()
            .map(|error| anyhow!("single_bar: {error:#}"));
        // Preserve the legacy notice at N's endpoint, even if an independent
        // checkpoint is ahead or SQLite temporarily refused its write.
        let alert = match single_result {
            Ok((at, value)) if at == len => value,
            _ => SingleBarAnalyzer.analyze(snapshot.view(), 0),
        };
        tracing::debug!(
            symbol = market.symbol,
            n_start = start,
            single_start = single_from,
            visible = len,
            retry = retry.is_some(),
            "[ANALYSIS] closed snapshot"
        );
        Ok(Round {
            plan: Plan {
                snapshot,
                hash: hashes[&len].clone(),
                saved,
                start,
                single: alert,
            },
            target_hash: hashes[&end].clone(),
            retry,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn service(db: &DatabaseConnection) -> Services {
        let mut config = Config::default();
        config.data_source.primary_source = "offline".into();
        Services::new(
            db.clone(),
            config,
            std::env::temp_dir().join("analysis-dispatch.json"),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn restart_preserves_independent_endpoints_and_repairs_only_dirty_checkpoints() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let first = service(&db).await;
        let mut bars = event::bu0_series();
        let last = bars.last_mut().unwrap();
        last.open = 4180.0;
        last.high = 4210.0;
        last.low = 4110.0;
        last.close = 4210.0;
        let source = SharedSnapshot::closed("BU0", 1.0, Arc::new(bars.clone()));
        let key = SingleBarAnalyzer::key("BU0");
        let n_key = n_cursor_key("BU0");
        let earlier = source.through_ts(&bars[34].dt.to_bar_ts()).unwrap();
        let initial = first.prepare_round(&source, source.clone()).await.unwrap();
        assert_eq!(initial.plan.single.unwrap().kind, "hammer");
        let n = R3ScanCursor {
            history_hash: r3_history_fingerprint(&bars[..35], 1.0),
            event_key_hash: "events".into(),
            last_bar_end: bars[34].dt.to_bar_ts(),
        };
        first
            .analysis
            .save(&db, n_key.clone(), serde_json::to_string(&n).unwrap())
            .await
            .unwrap();
        drop(first);
        let restarted = service(&db).await;
        // Any cursor write on an unchanged prefix (including a late task) fails.
        db.execute_unprepared(
            "CREATE TRIGGER reject_cursor BEFORE INSERT ON settings
            BEGIN SELECT RAISE(ABORT,'unexpected cursor write'); END",
        )
        .await
        .unwrap();
        let late = restarted.prepare_round(&source, earlier).await.unwrap();
        assert!(late.retry.is_none());
        assert_eq!(late.plan.snapshot.view().bars15.len(), 35);
        assert_eq!(late.plan.from("events"), 35);
        assert_eq!(late.plan.from("deleted"), 0);
        assert_eq!(late.target_hash, n.history_hash);
        let again = restarted
            .prepare_round(&source, source.clone())
            .await
            .unwrap();
        assert!(again.retry.is_none());
        assert_eq!(again.plan.single.as_ref().unwrap().price, 4210.0);
        assert_eq!(again.plan.from("events"), 35);
        let before = repo::get_setting(&db, &key).await.unwrap().unwrap();
        bars[3].rollover = true;
        let corrected = SharedSnapshot::closed("BU0", 1.0, Arc::new(bars));
        let failed = restarted
            .prepare_round(&corrected, corrected.clone())
            .await
            .unwrap();
        assert!(failed.retry.is_some());
        assert_eq!(failed.plan.from("events"), 0);
        assert_eq!(repo::get_setting(&db, &key).await.unwrap().unwrap(), before);
        db.execute_unprepared("DROP TRIGGER reject_cursor")
            .await
            .unwrap();
        let fixed = restarted
            .prepare_round(&corrected, corrected.clone())
            .await
            .unwrap();
        assert!(fixed.retry.is_none());
        assert_ne!(repo::get_setting(&db, &key).await.unwrap().unwrap(), before);
        assert_eq!(
            repo::get_setting(&db, &n_key).await.unwrap().unwrap(),
            serde_json::to_string(&n).unwrap()
        );
        let changed = SharedSnapshot::closed("BU0", 0.5, Arc::new(event::bu0_series()));
        assert_eq!(
            restarted
                .prepare_round(&changed, changed.clone())
                .await
                .unwrap()
                .plan
                .from("events"),
            0
        );
    }

    #[test]
    fn shared_fingerprints_match_legacy_at_ten_thousand_bars() {
        let mut bars = Vec::with_capacity(10_000);
        let mut bar = event::bu0_series().remove(0);
        for i in 0..10_000 {
            bar.dt = bar.dt.add_minutes(15);
            bar.rollover = i == 5000;
            bar.close += 0.125;
            bars.push(bar.clone());
        }
        let market = MarketSnapshot::closed("BU0", 0.5, &bars);
        let ends = vec![10_000, 9999, 0, 4999, 10_000];
        let start = Instant::now();
        let hashes = fingerprints(market, ends);
        let shared = start.elapsed();
        let start = Instant::now();
        for end in [0, 4999, 9999, 10_000] {
            assert_eq!(
                hashes[&end],
                r3_history_fingerprint(&bars[..end], market.tick)
            );
        }
        eprintln!(
            "10k history: shared={shared:?} separate={:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn wal_reader_reuses_checkpoint_while_another_connection_holds_writer() {
        let path = std::env::temp_dir().join(format!("dispatch-{}.db", uuid::Uuid::new_v4()));
        let db = crate::storage::connect(&path).await.unwrap();
        let services = service(&db).await;
        let source = SharedSnapshot::closed("BU0", 1.0, Arc::new(event::bu0_series()));
        let initial = services
            .prepare_round(&source, source.clone())
            .await
            .unwrap();
        assert!(initial.retry.is_none());
        let tx = db.begin().await.unwrap();
        tx.execute_unprepared("INSERT INTO settings(key,value) VALUES('test_writer','held')")
            .await
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            services.prepare_round(&source, source.clone()),
        )
        .await;
        tx.rollback().await.unwrap();
        let reused = result
            .expect("unchanged scan waited for SQLite writer")
            .unwrap();
        assert!(reused.retry.is_none());
        assert_eq!(initial.target_hash, reused.target_hash);
        drop(services);
        db.close().await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn cancelling_waiter_does_not_release_running_cpu_slot() {
        let pool = Arc::new(Scheduler::default());
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let other = pool.clone();
        let task = tokio::spawn(async move {
            other
                .compute(move || {
                    let _ = started.send(());
                    let _ = wait.recv_timeout(Duration::from_secs(5));
                })
                .await
        });
        ready.await.unwrap();
        task.abort();
        let _ = task.await;
        let second = pool.cpu.clone().try_acquire_owned().unwrap();
        assert!(pool.cpu.try_acquire().is_err());
        release.send(()).unwrap();
        let _returned = tokio::time::timeout(Duration::from_secs(2), pool.cpu.acquire())
            .await
            .unwrap()
            .unwrap();
        drop(second);
    }
}
