//! Offline retained/peak allocation probe. Run this binary alone, single-threaded.
//! Only isolated copies of existing *offline* SQLite backups are opened by the
//! engine. No account configuration, market updates, or broker calls.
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
