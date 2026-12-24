use super::*;

async fn seeded(engine: &ExecutionEngine, count: usize) -> String {
    ready(engine, vec![], vec![]).await;
    let id = register(engine, 1000., 990.).await;
    let mut s = engine.state.lock().await;
    let template = s.conditions[&id].clone();
    for n in 1..count {
        let mut c = template.clone();
        c.id = format!("archived-{n}");
        c.origin.signal_id = n.to_string();
        c.instrument_id = format!("old{n}");
        c.state = ConditionState::Closed;
        s.abort_entry(&c.id, "closed");
        s.authorized_entries.insert(c.id.clone());
        s.conditions.insert(c.id.clone(), c);
    }
    id
}

async fn reference_routes(engine: &ExecutionEngine) -> HashSet<String> {
    engine
        .requested_contracts()
        .await
        .into_iter()
        .chain(
            engine
                .market_subscriptions()
                .await
                .into_iter()
                .map(|s| s.symbol),
        )
        .map(|s| s.to_uppercase())
        .collect()
}

#[tokio::test]
async fn indexed_candidates_and_routes_match_full_scans_after_mutation_and_restore() {
    let counter = Counter::new();
    let engine = counter.engine(ExecutionMode::FullAuto, 2);
    let id = seeded(&engine, 80).await;
    let first = engine.quote_route_symbols().await;
    assert!(Arc::ptr_eq(&first, &engine.quote_route_symbols().await));
    let saved = engine.state.lock().await.clone();
    use ConditionState::*;
    let states = [
        Pending,
        WaitingConfirm,
        Triggered,
        Filled,
        Expired,
        Canceled,
        Invalidated,
        Working,
        PartFilled,
        Closing,
        Closed,
        Rejected,
        Unknown,
    ];
    for n in 0..260 {
        {
            let mut s = engine.state.lock().await;
            let key = format!("archived-{}", n % 79 + 1);
            s.conditions.get_mut(&key).unwrap().state = states[n % states.len()];
            if n % 2 == 0 {
                s.authorized_entries.remove(&key);
            } else {
                s.authorized_entries.insert(key.clone());
            }
            if n % 3 == 0 {
                s.entry_stops.remove(&key);
            } else {
                s.abort_entry(&key, "test");
            }
            let order = s.condition_order();
            assert_eq!(s.quote_candidate_ids(), s.filter_quote_candidates(&order));
        }
        let (_, plan) = engine.quote_routing().await;
        assert_eq!(*plan.contracts, engine.requested_contracts().await);
        assert_eq!(*plan.mapping, engine.contract_symbol_map().await);
        assert_eq!(
            *engine.quote_route_symbols().await,
            reference_routes(&engine).await
        );
    }
    *engine.state.lock().await = saved;
    assert_eq!(*first, *engine.quote_route_symbols().await);
    {
        let mut s = engine.state.lock().await;
        // The original contract may still be required by a shadow book.
        let c = s.conditions.get_mut(&id).unwrap();
        c.instrument_id = "test9999".into();
        c.state = Rejected;
        s.authorized_entries.remove(&id);
        s.abort_entry(&id, "rejected");
    }
    assert_eq!(
        *engine.quote_route_symbols().await,
        reference_routes(&engine).await
    );
    assert!(!engine.quote_route_symbols().await.contains("TEST9999"));
    engine
        .state
        .lock()
        .await
        .authorized_entries
        .insert(id.clone());
    assert!(engine.quote_route_symbols().await.contains("TEST9999"));
    assert_eq!(
        *engine.quote_route_symbols().await,
        reference_routes(&engine).await
    );
    let mut s = engine.state.lock().await;
    let bytes = serde_json::to_vec(&*s).unwrap();
    let mut restored: ExecutionState = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(restored.quote_candidate_ids(), s.quote_candidate_ids());
}

fn ticks(engine: &ExecutionEngine, n: usize) -> Vec<ReceivedExecutionQuote> {
    let now = engine.now_utc().timestamp();
    (0..n)
        .map(|i| ReceivedExecutionQuote {
            symbol: "PB0".into(),
            received_at: now,
            quote: ExecutionQuote {
                instrument_id: "pb2611".into(),
                exchange_id: "SHFE".into(),
                underlying_symbol: "PB0".into(),
                last: 995. + (i % 3) as f64,
                bid: 994.,
                ask: 998.,
                tick: 1.,
                lower: 500.,
                upper: 2000.,
                timestamp: now,
            },
        })
        .collect()
}

#[tokio::test]
async fn batch_slicing_is_measured_and_preserves_every_tick() {
    let counter = Counter::new();
    let engine = counter.engine(ExecutionMode::FullAuto, 2);
    seeded(&engine, 1).await;
    let (result, t) =
        ExecutionTimings::measure(engine.on_received_quote_batch(ticks(&engine, 97))).await;
    result.unwrap();
    assert!(t.yield_count >= 3 && t.yield_wait >= t.yield_max);
    assert_eq!(engine.state.lock().await.quote_sequence("pb2611"), 97);
    assert!(counter.inserts().is_empty());
}

#[tokio::test]
#[ignore = "release benchmark with local fake broker"]
async fn quote_index_load_profile() {
    use std::hint::black_box;
    for size in [2293, 10000] {
        let counter = Counter::new();
        let engine = counter.engine(ExecutionMode::FullAuto, 2);
        seeded(&engine, size).await;
        let mut s = engine.state.lock().await;
        let order = s.condition_order();
        assert_eq!(s.filter_quote_candidates(&order), s.quote_candidate_ids());
        let start = Instant::now();
        for _ in 0..500 {
            black_box(s.filter_quote_candidates(&order));
        }
        let scan = start.elapsed();
        let start = Instant::now();
        for _ in 0..500 {
            black_box(s.quote_candidate_ids());
        }
        let indexed = start.elapsed();
        drop(s);
        assert_eq!(
            *engine.quote_route_symbols().await,
            reference_routes(&engine).await
        );
        let start = Instant::now();
        for _ in 0..500 {
            black_box(reference_routes(&engine).await);
        }
        let routes = start.elapsed();
        let start = Instant::now();
        for _ in 0..500 {
            black_box(engine.quote_route_symbols().await);
        }
        let cached = start.elapsed();
        eprintln!("size={size} 500 calls scan={scan:?} index={indexed:?} routes={routes:?} cached={cached:?}");
        // Commit the synthetic history separately; it is not incoming tick work.
        let setup = Instant::now();
        engine
            .on_received_quote_batch(ticks(&engine, 1))
            .await
            .unwrap();
        eprintln!(
            "initial history commit and first tick={:?}",
            setup.elapsed()
        );
        for n in [9, 185, 413, 826] {
            let mut samples = vec![];
            for _ in 0..30 {
                let events = ticks(&engine, n);
                let start = Instant::now();
                let (result, _) =
                    ExecutionTimings::measure(engine.on_received_quote_batch(events)).await;
                result.unwrap();
                samples.push(start.elapsed());
            }
            samples.sort();
            eprintln!(
                "size={size} ticks={n} median={:?} p95={:?} max={:?}",
                samples[15], samples[28], samples[29]
            );
        }
        assert!(counter.inserts().is_empty());
        assert_eq!(
            engine.state.lock().await.quote_sequence("pb2611"),
            1 + 30 * (9 + 185 + 413 + 826)
        );
    }
}

#[tokio::test]
async fn published_route_is_coherent_on_unlock_and_rollback_and_recovery_is_not_lost() {
    let counter = Counter::new();
    let e = counter.engine(ExecutionMode::FullAuto, 2);
    let id = seeded(&e, 4).await;
    e.market_recovered().await;
    let (initial, original) = e.quote_routing().await;
    let saved = {
        let mut s = e.state.lock().await;
        let saved = s.clone();
        s.conditions.get_mut(&id).unwrap().instrument_id = "zz2701".into();
        let (rev, current) =
            tokio::time::timeout(std::time::Duration::from_millis(200), e.quote_routing())
                .await
                .unwrap();
        assert_eq!(rev, initial);
        assert!(Arc::ptr_eq(&current, &original));
        saved
    };
    let (updated, plan) = e.quote_routing().await;
    assert!(updated > initial);
    assert!(plan.symbols.contains("ZZ2701"));
    assert!(plan.mapping.contains_key("ZZ2701"));
    *e.state.lock().await = saved;
    let (restored, plan) = e.quote_routing().await;
    assert!(restored > updated);
    assert_eq!(plan.symbols, original.symbols);
    assert_eq!(plan.mapping, original.mapping);
    e.market_poll_failed().await;
    assert!(e.market_recovered().await);
    assert!(!e.market_recovered().await);
    e.shadow_quote_gap(Some(123)).await.unwrap();
    assert!(!e.market_recovered().await);
    assert!(e.state.lock().await.shadow_gap_since.is_none());
}
