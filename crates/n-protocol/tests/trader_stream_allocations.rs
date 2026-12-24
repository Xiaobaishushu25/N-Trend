use n_protocol::trader_stream::{SharedTraderSnapshot, TraderPublisher};
use serde_json::{json, Map, Value};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::Instant;

struct CountingAllocator;
thread_local! {
    static ALLOCATIONS: Cell<Option<usize>> = const { Cell::new(None) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| {
            if let Some(n) = count.get() {
                count.set(Some(n + 1));
            }
        });
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, old: Layout, new: usize) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| {
            if let Some(n) = count.get() {
                count.set(Some(n + 1));
            }
        });
        System.realloc(ptr, old, new)
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn measure<T>(f: impl FnOnce() -> T) -> (T, usize, std::time::Duration) {
    ALLOCATIONS.with(|n| n.set(Some(0)));
    let start = Instant::now();
    let result = f();
    let elapsed = start.elapsed();
    let allocations = ALLOCATIONS.with(|n| n.replace(None).unwrap());
    (result, allocations, elapsed)
}

// Frozen pre-fix update for an unchanged business snapshot. Constructing the
// caller's input is outside both measurements, as it is in production.
fn legacy_unchanged_update(latest: &mut Value, mut snapshot: Value) -> Value {
    fn semantic(key: &str, value: &Value) -> Value {
        let mut out = value.clone();
        let ignored: &[&str] = match key {
            "health" => &[
                "uptime",
                "account_updated_at",
                "positions_updated_at",
                "orders_updated_at",
                "trades_updated_at",
            ],
            "account" => &["updated_at"],
            _ => &[],
        };
        if let Some(object) = out.as_object_mut() {
            for key in ignored {
                object.remove(*key);
            }
        }
        out
    }
    let object = snapshot.as_object_mut().unwrap();
    for key in ["execution_orders", "revision", "_stream_id", "_revision"] {
        object.remove(key);
    }
    let mut changes = Map::new();
    for (key, value) in object.iter() {
        if latest.get(key).map(|old| semantic(key, old)) != Some(semantic(key, value)) {
            changes.insert(key.clone(), value.clone());
        }
    }
    assert!(changes.is_empty());
    object.insert("_stream_id".into(), "boot".into());
    object.insert("_revision".into(), 1.into());
    *latest = snapshot.clone();
    snapshot
}

#[test]
fn unchanged_large_snapshot_avoids_comparison_deep_copies() {
    let evidence = json!({"reason":"frozen strategy evidence", "levels":vec![json!({
        "label":"confirmed zone", "prices":[100.0,101.0,102.0], "context":"historical evidence"
    });24]});
    let snapshot = json!({"health":{"ready":true,"uptime":1},
        "account":{"balance":1000,"updated_at":1},
        "conditions":vec![json!({"id":"condition","frozen":evidence});300]});
    let mut publisher = TraderPublisher::new("boot".into());
    let (mut legacy, _) = publisher.update(snapshot.clone());
    let mut updated = snapshot;
    updated["health"]["uptime"] = json!(2);
    updated["account"]["updated_at"] = json!(2);
    let legacy_input = updated.clone();
    let ((baseline, delta), allocations, elapsed) = measure(|| publisher.update(updated));
    let (expected, old_allocations, old_elapsed) =
        measure(|| legacy_unchanged_update(&mut legacy, legacy_input));
    assert!(delta.is_none());
    assert_eq!(baseline, expected);
    println!(
        "snapshot={} bytes; allocations old={} new={}; elapsed old={:?} new={:?}",
        serde_json::to_vec(&baseline).unwrap().len(),
        old_allocations,
        allocations,
        old_elapsed,
        elapsed
    );
    assert!(allocations * 10 < old_allocations * 6,
        "comparison must stop copying both complete snapshots: old={old_allocations}, new={allocations}");
}

#[test]
fn shared_baseline_reuses_large_fields_across_heartbeat_and_account_change() {
    let archive = Arc::new(json!(vec![
        json!({
            "signal": "historical trade",
            "proof": vec![json!({"price": 1200, "context": "frozen evidence"}); 20],
        });
        8800
    ]));
    let build = |uptime: i32, balance: i32| {
        let mut snapshot = SharedTraderSnapshot::default();
        snapshot.insert_shared("history", archive.clone());
        snapshot.insert("health", json!({"ready":true,"uptime":uptime}));
        snapshot.insert("account", json!({"balance":balance}));
        snapshot
    };
    let mut publisher = TraderPublisher::new("boot".into());
    publisher.update_shared(build(1, 1000), true);
    let ((baseline, delta, _), allocations, _) =
        measure(|| publisher.update_shared(build(2, 1000), true));
    assert!(delta.is_none());
    assert!(std::ptr::eq(
        baseline.get("history").unwrap(),
        archive.as_ref()
    ));
    assert_eq!(baseline.get("health").unwrap()["uptime"], 2);
    assert!(
        allocations < 100,
        "unexpected archive copy: {allocations} allocations"
    );
    let (baseline, delta, _) = publisher.update_shared(build(3, 999), true);
    assert_eq!(
        delta.unwrap().changes,
        json!({"account":{"balance":999}})
            .as_object()
            .unwrap()
            .clone()
    );
    assert_eq!(
        baseline.get("history").unwrap().as_array().unwrap().len(),
        8800
    );
}

#[test]
fn updating_one_condition_only_serializes_that_record() {
    use n_protocol::trader_stream::{ConditionRows, TraderDelta, TraderSnapshotCache};
    use serde_json::value::to_raw_value;

    let evidence = "frozen strategy evidence ".repeat(155);
    let row = |id: &str, state: &str| {
        Arc::from(to_raw_value(&json!({"id":id,"state":state,"frozen":evidence})).unwrap())
    };
    let mut rows: ConditionRows = (0..1114)
        .map(|index| {
            let id = format!("condition-{index:04}");
            let record = row(&id, "pending");
            (id, record)
        })
        .collect();
    let mut publisher = TraderPublisher::new("boot".into());
    let build = |rows| {
        let mut snapshot = SharedTraderSnapshot::default();
        snapshot.insert_conditions(Arc::new(rows));
        snapshot
    };
    let (baseline, _, _) = publisher.update_shared(build(rows.clone()), false);
    let baseline = baseline.to_value();
    assert!(serde_json::to_vec(&baseline).unwrap().len() > 4_000_000);
    let mut client = TraderSnapshotCache::default();
    client.replace(baseline);

    for index in 0..120 {
        let id = format!("condition-{index:04}");
        rows.insert(id.clone(), row(&id, "closed"));
        let (snapshot, delta, _) = publisher.update_shared(build(rows.clone()), false);
        let delta = delta.unwrap();
        let bytes = serde_json::to_vec(&delta).unwrap();
        assert!(
            bytes.len() < 4_300,
            "single update sent {} bytes",
            bytes.len()
        );
        assert!(delta.changes.is_empty());
        let decoded = serde_json::from_slice::<TraderDelta>(&bytes).unwrap();
        assert!(client.apply(decoded).unwrap().is_some());
        if index == 119 {
            let mut legacy = delta;
            snapshot.expand_conditions_patch(&mut legacy);
            assert!(legacy.conditions_patch.is_none());
            assert_eq!(
                legacy.changes["conditions"],
                snapshot.to_value()["conditions"]
            );
        }
    }
    rows.remove("condition-0000");
    rows.insert("new".into(), row("new", "pending"));
    let (expected, delta, _) = publisher.update_shared(build(rows), false);
    assert_eq!(
        client.apply(delta.unwrap()).unwrap().unwrap(),
        expected.to_value()
    );
}

#[test]
fn one_diagnostic_change_does_not_copy_the_archive_or_mutate_a_held_baseline() {
    use std::collections::HashMap;
    let archive = Arc::new(HashMap::from([(
        "rev".into(),
        json!(vec![
            json!({"proof":"historical signal","prices":[101,102,103]});
            5000
        ]),
    )]));
    let build = |decisions: Value| {
        let mut diagnostics = SharedTraderSnapshot::default();
        diagnostics.insert_shared_map("states", archive.clone());
        diagnostics.insert_shared_map(
            "entry_decisions",
            Arc::new(serde_json::from_value(decisions).unwrap()),
        );
        let mut fields = SharedTraderSnapshot::default();
        fields.insert_object("strategy_diagnostics", diagnostics);
        fields
    };
    let mut publisher = TraderPublisher::new("shared".into());
    let (held, _, _) = publisher.update_for_broadcast(build(json!({"old":1,"keep":{"price":1}})));
    let before = serde_json::to_vec(&held).unwrap();
    let next = build(json!({"added":null,"keep":{"price":2}}));
    let ((current, delta, patch), allocs, _) = measure(|| publisher.update_for_broadcast(next));
    assert!(allocs < 150, "small patch made {allocs} allocations");
    let delta = delta.unwrap();
    assert_eq!((delta.base_revision, delta.revision), (1, 2));
    assert!(delta.changes.is_empty());
    assert_eq!(
        serde_json::to_value(patch.unwrap()).unwrap(),
        json!([
            {"path":["entry_decisions","added"],"value":null},
            {"path":["entry_decisions","keep","price"],"value":2},
            {"path":["entry_decisions","old"]}
        ])
    );
    assert_eq!(before, serde_json::to_vec(&held).unwrap());
    assert_eq!(
        current
            .object("strategy_diagnostics")
            .unwrap()
            .get("entry_decisions")
            .unwrap()["keep"]["price"],
        2
    );
    assert_eq!(serde_json::to_value(&current).unwrap(), current.to_value());
    let many: Map<_, _> = (0..130).map(|i| (format!("key{i}"), json!(i))).collect();
    let (_, fallback, patch) = publisher.update_for_broadcast(build(Value::Object(many)));
    assert!(patch.is_none());
    assert!(fallback
        .unwrap()
        .changes
        .contains_key("strategy_diagnostics"));
}
