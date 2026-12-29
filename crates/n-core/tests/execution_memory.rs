//! Offline retained/peak allocation probe. Run this binary alone, single-threaded.
//! Only isolated copies of existing *offline* SQLite backups are opened by the
//! engine. Market replay uses local candles and an in-memory broker only.
use n_core::trader::{
    execution::ExecutionSnapshotCache, CtpTraderClient, ExecutionConfig, ExecutionEngine,
};
use n_protocol::trader_stream::TraderPublisher;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

struct Count;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);
fn add(n: usize) {
    TOTAL.fetch_add(n, Relaxed);
    PEAK.fetch_max(LIVE.fetch_add(n, Relaxed) + n, Relaxed);
}
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            add(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = System.realloc(p, l, n);
        if !q.is_null() {
            LIVE.fetch_sub(l.size(), Relaxed);
            add(n);
        }
        q
    }
}
#[global_allocator]
static HEAP: Count = Count;
fn measure<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let start = LIVE.load(Relaxed);
    PEAK.store(start, Relaxed);
    TOTAL.store(0, Relaxed);
    let value = f();
    let end = LIVE.load(Relaxed);
    let peak = PEAK.load(Relaxed);
    let total = TOTAL.load(Relaxed);
    println!(
        "{name}: retained_delta_KiB={} extra_peak_KiB={} allocated_KiB={} live_KiB={}",
        (end as i64 - start as i64) / 1024,
        peak.saturating_sub(start) / 1024,
        total / 1024,
        end / 1024
    );
    value
}
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
#[ignore = "set NTREND_MEMORY_BACKUP to an offline trader_instances directory"]
fn offline_execution_memory() {
    let root = PathBuf::from(std::env::var_os("NTREND_MEMORY_BACKUP").unwrap());
    let (scratch, sources, paths) = copy_backups(root);
    baseline(&scratch, sources, paths);
}

fn copy_backups(root: PathBuf) -> (Scratch, Vec<PathBuf>, Vec<PathBuf>) {
    let dir = std::env::temp_dir().join(format!("ntrend-memory-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let scratch = Scratch(dir);
    let mut sources = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("trader_execution.sqlite3").is_file())
        .collect::<Vec<_>>();
    sources.sort();
    assert!(!sources.is_empty());
    let mut paths = Vec::new();
    for (i, source) in sources.iter().enumerate() {
        let tmp = scratch.0.join(i.to_string());
        std::fs::create_dir(&tmp).unwrap();
        assert_eq!(
            source
                .join("trader_execution.sqlite3-wal")
                .metadata()
                .map_or(0, |m| m.len()),
            0,
            "use checkpointed backups only"
        );
        for name in ["trader_execution.json", "trader_execution.sqlite3"] {
            std::fs::copy(source.join(name), tmp.join(name)).unwrap();
        }
        paths.push(tmp.join("trader_config.json"));
    }
    (scratch, sources, paths)
}

fn baseline(scratch: &Scratch, sources: Vec<PathBuf>, paths: Vec<PathBuf>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    let client = CtpTraderClient::for_port(1);
    let engines = measure("engines", || {
        paths
            .into_iter()
            .map(|path| {
                ExecutionEngine::with_config_path(
                    client.clone(),
                    ExecutionConfig::default(),
                    Some(path),
                )
            })
            .collect::<Vec<_>>()
    });
    let mut caches: Vec<_> = engines
        .iter()
        .map(|_| ExecutionSnapshotCache::default())
        .collect();
    let mut publishers: Vec<_> = engines
        .iter()
        .map(|_| TraderPublisher::new("offline".into()))
        .collect();
    let render = |i: usize, cache: &mut ExecutionSnapshotCache| {
        runtime
            .block_on(
                engines[i].snapshot_fields(cache, sources[i].file_name().unwrap() != "default"),
            )
            .unwrap()
    };
    let snapshots = measure("snapshot_caches", || {
        caches
            .iter_mut()
            .enumerate()
            .map(|(i, c)| render(i, c))
            .collect::<Vec<_>>()
    });
    let mut count = 0;
    for s in &snapshots {
        assert!(
            s.get("execution_error").is_none_or(|v| v.is_null()),
            "backup failed to load"
        );
        count += s.condition_rows().unwrap().len();
    }
    println!("instances={} conditions={count}", engines.len());
    for name in [
        "strategy_diagnostics",
        "history",
        "managed_positions",
        "comparison_summary",
    ] {
        measure(name, || {
            for s in &snapshots {
                if let Some(v) = s.object(name) {
                    std::hint::black_box(v.to_value());
                }
                if let Some(v) = s.get(name) {
                    std::hint::black_box(v.clone());
                }
            }
        });
    }
    measure("first_publish", || {
        for (s, p) in snapshots.iter().zip(&mut publishers) {
            std::hint::black_box(p.update_shared(s.clone(), true));
        }
    });
    measure("unchanged_5_cycles", || {
        for _ in 0..5 {
            for (i, p) in publishers.iter_mut().enumerate() {
                std::hint::black_box(p.update_shared(render(i, &mut caches[i]), true));
            }
        }
    });
    measure("materialize_rest", || {
        for s in &snapshots {
            std::hint::black_box(s.to_value());
        }
    });
    measure("live_response_legacy", || {
        for s in &snapshots {
            let mut s = s.clone();
            s.remove_field("history");
            s.remove_field("conditions");
            std::hint::black_box(serde_json::to_vec(&s.to_value()).unwrap());
        }
    });
    measure("live_response_shared", || {
        for s in &snapshots {
            let mut s = s.clone();
            s.remove_field("history");
            s.remove_field("conditions");
            std::hint::black_box(serde_json::to_vec(&s).unwrap());
        }
    });
    for s in &snapshots {
        let direct: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(s).unwrap()).unwrap();
        let old: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(&s.to_value()).unwrap()).unwrap();
        assert!(direct == old, "REST projection changed");
    }
    measure("list_conditions", || {
        for e in &engines {
            std::hint::black_box(runtime.block_on(e.list_conditions()));
        }
    });
    measure("release_ui", || drop((publishers, caches, snapshots)));
    measure("release_engines", || drop(engines));
    use n_core::trader::execution::{export_execution_state, write_execution_state};
    let largest = (0..sources.len())
        .map(|i| scratch.0.join(i.to_string()))
        .max_by_key(|d| d.join("trader_execution.sqlite3").metadata().unwrap().len())
        .unwrap()
        .join("trader_execution.json");
    measure("export_legacy", || {
        let state = export_execution_state(&largest).unwrap();
        serde_json::to_writer(std::io::sink(), &state).unwrap();
    });
    measure("export_stream", || {
        write_execution_state(&largest, std::io::sink()).unwrap()
    });
    let mut bytes = Vec::new();
    write_execution_state(&largest, &mut bytes).unwrap();
    let mut direct: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let mut old: serde_json::Value = serde_json::from_slice(
        &serde_json::to_vec(&export_execution_state(&largest).unwrap()).unwrap(),
    )
    .unwrap();
    // Two independent loads can iterate unordered sets in different orders.
    for key in [
        "seen_trades",
        "aborted_entries",
        "authorized_entries",
        "recorded_checkpoints",
    ] {
        for data in [&mut direct, &mut old] {
            if let Some(a) = data.get_mut(key).and_then(|v| v.as_array_mut()) {
                a.sort_by_cached_key(|v| v.to_string());
            }
        }
    }
    for (key, v) in old.as_object().unwrap() {
        assert!(direct.get(key) == Some(v), "export mismatch in {key}");
    }
    assert!(direct == old);
}

#[test]
#[ignore = "set NTREND_MEMORY_BACKUP and NTREND_MEMORY_KLINES to offline SQLite backups"]
fn historical_replay_memory() {
    use n_core::{
        fetch::kline::Kline,
        trader::{
            broker::{BrokerClient, ReplayBroker},
            candidates,
            execution::ReplayClock,
        },
    };
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeMap, sync::Arc};
    let db = std::env::var_os("NTREND_MEMORY_KLINES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("NTREND_MEMORY_BACKUP").unwrap())
                .parent()
                .unwrap()
                .join("server_klines.sqlite3")
        });
    let db = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let mut raw = BTreeMap::<String, Vec<Kline>>::new();
    let mut query=db.prepare("SELECT symbol,ts,open,high,low,close,volume,hold FROM klines WHERE timeframe='5m' AND source='raw' ORDER BY symbol,ts").unwrap();
    let mut rows = query.query([]).unwrap();
    while let Some(r) = rows.next().unwrap() {
        raw.entry(r.get(0).unwrap()).or_default().push(Kline {
            datetime: r.get(1).unwrap(),
            open: r.get(2).unwrap(),
            high: r.get(3).unwrap(),
            low: r.get(4).unwrap(),
            close: r.get(5).unwrap(),
            volume: r.get(6).unwrap(),
            hold: r.get(7).unwrap(),
        });
    }
    let mut digest = Sha256::new();
    let mut bars = 0;
    assert!(!raw.is_empty());
    measure("complete_15m", || {
        for (symbol, series) in &raw {
            let converted = candidates::completed_bars(series, i64::MAX).unwrap();
            bars += converted.len();
            digest.update(symbol.as_bytes());
            for b in converted {
                digest.update(b.datetime.as_bytes());
                for n in [b.open, b.high, b.low, b.close, b.volume, b.hold] {
                    digest.update(n.to_le_bytes());
                }
            }
        }
    });
    println!(
        "symbols={} raw={} completed={} digest={:x}",
        raw.len(),
        raw.values().map(Vec::len).sum::<usize>(),
        bars,
        digest.finalize()
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = rt.enter();
    let replay = || BrokerClient::Replay(Arc::new(ReplayBroker::default()));
    let (symbol, series) = raw.iter().max_by_key(|(_, s)| s.len()).unwrap();
    let clock = Arc::new(ReplayClock::new(0));
    let engine = ExecutionEngine::with_config_path(replay(), ExecutionConfig::default(), None)
        .with_clock(clock.clone());
    rt.block_on(engine.set_definition(candidates::definition(
        candidates::P2,
        candidates::Parameters::reference_snapshot(),
    )))
    .unwrap();
    let start = series.len().saturating_sub(48);
    measure("p2_rolling_close", || {
        rt.block_on(async {
            for i in start..series.len() {
                clock
                    .advance(candidates::parse_time(&series[i].datetime).unwrap())
                    .unwrap();
                engine
                    .on_completed_15m(symbol, &series[..=i])
                    .await
                    .unwrap();
            }
        })
    });
    let state = rt.block_on(engine.replay_evidence()).unwrap();
    println!(
        "rolling_symbol={symbol} steps={} cursor={} orders={}",
        series.len() - start,
        state["strategy_bars"],
        state["orders"].as_object().unwrap().len()
    );
    assert!(!state["strategy_bars"].as_object().unwrap().is_empty());
    let root = PathBuf::from(std::env::var_os("NTREND_MEMORY_BACKUP").unwrap());
    let (_scratch, _, paths) = copy_backups(root);
    let mut labels = BTreeMap::<String, Vec<String>>::new();
    let mut q = db
        .prepare("SELECT symbol,ts FROM klines WHERE timeframe='15m' ORDER BY symbol,ts")
        .unwrap();
    let mut rows = q.query([]).unwrap();
    while let Some(r) = rows.next().unwrap() {
        labels
            .entry(r.get(0).unwrap())
            .or_default()
            .push(r.get(1).unwrap());
    }
    assert!(!labels.is_empty());
    let engines = paths
        .into_iter()
        .map(|path| {
            ExecutionEngine::with_config_path(replay(), ExecutionConfig::default(), Some(path))
        })
        .collect::<Vec<_>>();
    let mut caches: Vec<_> = engines
        .iter()
        .map(|_| ExecutionSnapshotCache::default())
        .collect();
    let reconcile = || {
        rt.block_on(async {
            for e in &engines {
                for (symbol, ts) in &labels {
                    e.reconcile_entry_age(symbol, ts).await.unwrap();
                }
            }
        })
    };
    reconcile();
    let conditions = || {
        rt.block_on(async {
            let mut rows = Vec::new();
            for e in &engines {
                let mut orders = e.list_conditions().await;
                orders.sort_by(|a, b| a.id.cmp(&b.id));
                for c in orders {
                    rows.push((c.id, c.bars_waited, c.state));
                }
            }
            serde_json::to_vec(&rows).unwrap()
        })
    };
    let before = conditions();
    for (e, cache) in engines.iter().zip(&mut caches) {
        rt.block_on(e.snapshot_fields(cache, true)).unwrap();
    }
    measure("published_age_recheck", reconcile);
    assert_eq!(before, conditions());
    println!(
        "age_instances={} symbols={} digest={:x}",
        engines.len(),
        labels.len(),
        Sha256::digest(&before)
    );
}

#[test]
#[ignore = "five checkpointed offline accounts; run alone with --test-threads=1"]
fn night_timer_and_idle_bars() {
    use n_core::trader::{
        broker::{BrokerClient, ReplayBroker},
        execution::ReplayClock,
        strategy::StrategyEvent,
    };
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    let root = PathBuf::from(std::env::var_os("NTREND_MEMORY_BACKUP").unwrap());
    let (_scratch, sources, paths) = copy_backups(root);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = rt.enter();
    let now = n_core::trader::candidates::parse_time("2026-11-30 10:00:00").unwrap();
    let engines = paths
        .into_iter()
        .map(|path| {
            ExecutionEngine::with_config_path(
                BrokerClient::Replay(Arc::new(ReplayBroker::default())),
                ExecutionConfig::default(),
                Some(path),
            )
            .with_clock(Arc::new(ReplayClock::new(now)))
        })
        .collect::<Vec<_>>();
    let mut caches: Vec<_> = engines
        .iter()
        .map(|_| ExecutionSnapshotCache::default())
        .collect();
    for (e, c) in engines.iter().zip(&mut caches) {
        rt.block_on(e.quote_routing());
        rt.block_on(e.on_price_update("ZZPROBE0", 1., 1., 1., "2026-11-30 09:00:00", true))
            .unwrap();
        rt.block_on(e.snapshot_fields(c, true)).unwrap();
    }
    let timer = |e: &ExecutionEngine, i| {
        rt.block_on(e.dispatch(StrategyEvent::Timer { timestamp: now + i }))
            .unwrap()
    };
    for (index, e) in engines.iter().enumerate() {
        println!(
            "account={} strategy={}",
            index,
            rt.block_on(e.definition()).strategy_id
        );
        measure("timer20", || {
            for i in 0..20 {
                timer(e, i);
            }
        });
    }
    measure("idle_bar_5", || {
        for e in &engines {
            rt.block_on(e.on_price_update("ZZPROBE0", 1., 1., 1., "2026-11-30 09:15:00", true))
                .unwrap();
        }
    });
    measure("combined_5", || {
        for minute in [30, 45] {
            let ts = format!("2026-11-30 09:{minute}:00");
            for (e, c) in engines.iter().zip(&mut caches) {
                rt.block_on(e.snapshot_fields(c, true)).unwrap();
                timer(e, minute);
                rt.block_on(e.on_price_update("ZZPROBE0", 1., 1., 1., &ts, true))
                    .unwrap();
            }
        }
    });
    println!("workload_end");
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let sample = || {
            for line in std::fs::read_to_string("/proc/self/status")
                .unwrap()
                .lines()
            {
                if line.starts_with("VmRSS:")
                    || line.starts_with("VmHWM:")
                    || line.starts_with("VmSwap:")
                {
                    println!("{line}");
                }
            }
        };
        println!(
            "MALLOC_ARENA_MAX={:?}",
            std::env::var_os("MALLOC_ARENA_MAX")
        );
        sample();
        if std::env::var_os("NTREND_PROBE_TRIM").as_deref() == Some(std::ffi::OsStr::new("1")) {
            let start = std::time::Instant::now();
            // SAFETY: no pointers, glibc's process-local trim in the isolated test only.
            let released = unsafe { libc::malloc_trim(0) };
            println!(
                "idle_trim released={released} elapsed={:?}",
                start.elapsed()
            );
            sample();
        }
    }
    for (i, e) in engines.iter().enumerate() {
        let v = rt.block_on(e.replay_evidence()).unwrap();
        let mut hash = Sha256::new();
        for field in [
            "conditions",
            "positions",
            "orders",
            "closes",
            "strategy_states",
            "last_bars",
            "strategy_bars",
            "paused",
            "strategy_error",
            "entry_stops",
            "authorized_entries",
        ] {
            let mut part = v[field].clone();
            // Opening pre-assessment backups stamps migration wall time.
            // Normalize only that timestamp, never live/system classifications.
            if matches!(field, "positions" | "orders") {
                for row in part.as_object_mut().unwrap().values_mut() {
                    if row["execution_assessment"]["classified_by"] == "legacy_migration" {
                        row["execution_assessment"]["classified_at"] = 0.into();
                    }
                }
            }
            part.sort_all_objects();
            if let Some(a) = part.as_array_mut() {
                a.sort_by_key(|x| x.to_string());
            }
            hash.update(serde_json::to_vec(&part).unwrap());
        }
        println!("check={i} digest={:x}", hash.finalize());
    }
    assert_eq!(sources.len(), engines.len());
}

#[test]
#[ignore = "global allocation counters require --test-threads=1"]
fn analysis_history_allocation_budget() {
    use n_core::analyze::{
        common::ClosedHistory,
        indicators::atr,
        model::{Bar, DT},
    };
    let start = DT::from_bar_ts("2026-01-01 09:00").unwrap();
    let bars: Vec<_> = (0..10_000)
        .map(|i| Bar {
            dt: start.add_minutes(i * 15),
            open: 100.0,
            high: 102.0,
            low: 99.0,
            close: 101.0,
            volume: 0.0,
            hold: 0.0,
            rollover: i == 5000,
        })
        .collect();
    let ts = bars.last().unwrap().dt.to_bar_ts();
    TOTAL.store(0, Relaxed);
    let old = bars.iter().position(|b| b.dt.to_bar_ts() == ts).unwrap();
    let previous = TOTAL.load(Relaxed);
    TOTAL.store(0, Relaxed);
    let history = ClosedHistory::through_ts(&bars, &ts).unwrap();
    let lookup = TOTAL.load(Relaxed);
    assert_eq!(history.bars().len(), old + 1);
    assert!(lookup <= 256, "cursor allocated {lookup} bytes");

    TOTAL.store(0, Relaxed);
    let values = atr(history.bars(), 20);
    let allocated = TOTAL.load(Relaxed);
    assert_eq!(values.len(), bars.len());
    assert_eq!(values.last(), Some(&Some(3.0)));
    let output = std::mem::size_of_val(values.as_slice());
    println!("cursor bytes: {previous} -> {lookup}, ATR bytes: {allocated}, output: {output}");
    assert!(allocated <= output + 20 * std::mem::size_of::<f64>());

    use n_core::analyze::strategy::{NPatternAnalyzer, SharedSnapshot, StrategyAnalyzer};
    let source = SharedSnapshot::provisional("TST", 1.0, bars);
    TOTAL.store(0, Relaxed);
    let worker = source.clone();
    let view = worker.view();
    let unchanged = NPatternAnalyzer.analyze(view, view.bars15.len());
    let snapshot_bytes = TOTAL.load(Relaxed);
    assert!(unchanged.is_empty());
    assert!(std::ptr::eq(view.bars15, source.view().bars15));
    assert_eq!(snapshot_bytes, 0, "snapshot clone and empty scan");
    println!("snapshot clone and empty scan bytes: {snapshot_bytes}");
}
