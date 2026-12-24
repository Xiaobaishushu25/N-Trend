//! Exercise real account loops while one UI publisher is stalled. No CTP,
//! outbound sockets, credentials or external market source.
use super::*;
use n_core::trader::{broker::PaperConfig, model::ExecutionQuote, strategy::*, ExecutionConfig};
struct QuoteCounter;
impl Strategy for QuoteCounter {
    fn handles_event(&self, e: &StrategyEvent) -> bool {
        matches!(e, StrategyEvent::Quote(_))
    }
    fn on_event(
        &self,
        _: &StrategyEvent,
        _: &StrategyContext<'_>,
        v: &mut serde_json::Value,
    ) -> anyhow::Result<Vec<TradeIntent>> {
        v["count"] = json!(v["count"].as_u64().unwrap_or(0) + 1);
        Ok(vec![])
    }
}

#[tokio::test]
async fn stalled_instance_publication_does_not_block_its_quotes_or_another_account() {
    exercise_consumers(2, 8, 1, 16).await;
}

#[tokio::test]
#[ignore = "multi-account release stress run"]
async fn six_accounts_bursty_quotes_with_blocked_publisher() {
    exercise_consumers(6, 20, 32, 8).await;
}

async fn exercise_consumers(accounts: usize, rounds: u64, burst: u64, batch_size: usize) {
    let mut registry = StrategyRegistry::default();
    registry.register_strategy(N_STRATEGY, N_VERSION, |_| Ok(Box::new(QuoteCounter)));
    let (root, ctx, instances) = paper_instances(accounts, registry).await;
    // Force the actual publisher to wait indefinitely on its cache write.
    // Before isolation this lock stalled run_account after its first batch.
    let cache_gate = instances[0].published.write().await;
    let pool = crate::runtime::ExecutionPool::new().unwrap();
    let tasks = instances
        .iter()
        .map(|r| {
            pool.handle().spawn(run_account(
                ctx.clone(),
                r.clone(),
                tokio::runtime::Handle::current(),
            ))
        })
        .collect::<Vec<_>>();
    let q = test_quote();
    // Several rounds force the consumer to return to its queue while the UI
    // remains blocked, instead of passing by draining one initial batch.
    let mut completion = Vec::new();
    let started = Instant::now();
    for round in 0..rounds {
        let mut q = q.clone();
        q.timestamp = chrono::Utc::now().timestamp();
        let issued = Instant::now();
        for _ in 0..burst {
            for r in &instances {
                r.quote_tx
                    .try_send(n_core::trader::instances::QuoteBatch {
                        enqueued: Some(Instant::now()),
                        events: vec![
                            n_core::trader::model::ReceivedExecutionQuote {
                                symbol: "PB0".into(),
                                quote: q.clone(),
                                received_at: q.timestamp,
                            };
                            batch_size
                        ],
                        checkpoint: None,
                        ..Default::default()
                    })
                    .unwrap();
            }
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut all = true;
                for r in &instances {
                    let s = r.engine.strategy_diagnostics().await;
                    let revision = r.engine.definition().await.revision;
                    all &= s["states"][&revision]["count"].as_u64().unwrap_or(0)
                        >= (round + 1) * burst * batch_size as u64;
                }
                if all {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("UI cache blocking must not stall either quote consumer");
        completion.push(issued.elapsed());
    }
    completion.sort();
    eprintln!("accounts={accounts} rounds={rounds} burst={burst} ticks={batch_size} elapsed={:?} median={:?} max={:?}",
        started.elapsed(),completion[completion.len()/2],completion.last().unwrap());
    for r in &instances {
        let revision = r.engine.definition().await.revision;
        assert_eq!(
            r.engine.strategy_diagnostics().await["states"][&revision]["count"],
            rounds * burst * batch_size as u64
        );
        assert_eq!(r.quote_tx.capacity(), 64);
        assert!(r.quote_gap.lock().await.is_empty());
        assert!(r.engine.get_trade_history().await.is_empty());
    }
    assert!(cache_gate.is_empty());
    drop(cache_gate);
    ctx.is_shutting_down.store(true, Ordering::Relaxed);
    for task in tasks {
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
    }
    drop(instances);
    drop(ctx);
    tokio::task::yield_now().await;
    let resolved = root.canonicalize().unwrap();
    assert!(resolved.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    // SQLite pools may close asynchronously on Windows; the unique test
    // directory can remain if the OS still has a database handle open.
    let _ = std::fs::remove_dir_all(resolved);
}

fn test_quote() -> ExecutionQuote {
    ExecutionQuote {
        instrument_id: "pb2701".into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "PB0".into(),
        last: 1000.,
        bid: 999.,
        ask: 1001.,
        tick: 1.,
        lower: 500.,
        upper: 2000.,
        timestamp: chrono::Utc::now().timestamp(),
    }
}

async fn paper_instances(
    accounts: usize,
    registry: StrategyRegistry,
) -> (
    std::path::PathBuf,
    Arc<ServerContext>,
    Vec<Arc<InstanceRuntime>>,
) {
    let root =
        std::env::temp_dir().join(format!("ntrend-market-isolation-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let db = n_core::storage::connect(&root.join("test.db"))
        .await
        .unwrap();
    let mut cfg = n_core::config::Config::default();
    cfg.data_source.primary_source = "offline".into();
    cfg.data_source.auto_spawn_bridge = false;
    let services = Arc::new(
        n_core::service::Services::new(db.clone(), cfg, root.join("config.json"))
            .await
            .unwrap(),
    );
    let ctx = ServerContext::new(
        db.clone(),
        services,
        root.clone(),
        crate::secrets::ServerSecrets::default(),
    );
    let manager = InstanceManager::open(
        db,
        root.clone(),
        ctx.execution_engine.clone(),
        Arc::new(registry),
    )
    .await
    .unwrap();
    ctx.instances.set(manager.clone()).ok().unwrap();
    let mut instances = vec![];
    for number in 0..accounts {
        let name = format!("paper-{number}");
        let id = name.as_str();
        let id = manager
            .create(
                id.into(),
                AccountDefinition {
                    id: id.into(),
                    name: id.into(),
                    kind: AccountKind::Paper {
                        config: PaperConfig {
                            initial_balance: 50000.,
                            contracts: Default::default(),
                        },
                    },
                },
                StrategyDefinition::default(),
                ExecutionConfig::default(),
            )
            .await
            .unwrap();
        instances.push(manager.get(&id).await.unwrap());
    }
    (root, ctx, instances)
}

struct StallUnderStateLock(std::sync::mpsc::Sender<()>);
impl Strategy for StallUnderStateLock {
    fn subscriptions(&self) -> Vec<MarketSubscription> {
        vec![MarketSubscription {
            symbol: "pb2701".into(),
            timeframe: None,
        }]
    }
    fn handles_event(&self, e: &StrategyEvent) -> bool {
        matches!(e, StrategyEvent::Quote(_))
    }
    fn on_event(
        &self,
        _: &StrategyEvent,
        _: &StrategyContext<'_>,
        _: &mut serde_json::Value,
    ) -> anyhow::Result<Vec<TradeIntent>> {
        self.0.send(()).unwrap();
        std::thread::sleep(Duration::from_secs(4));
        Ok(vec![])
    }
}

#[tokio::test]
async fn stalled_state_lock_does_not_stop_subscription_refresh_recovery_or_fifo_dispatch() {
    use crate::runtime::{
        collect_ctp_subscriptions, dispatch_quote_events, handle_market_recovered,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let mut registry = StrategyRegistry::default();
    registry.register_strategy(N_STRATEGY, N_VERSION, move |_| {
        Ok(Box::new(StallUnderStateLock(tx.clone())))
    });
    let (root, ctx, mut accounts) = paper_instances(5, registry).await;
    accounts.sort_by_key(|r| r.definition.id.clone());
    handle_market_recovered(&ctx).await;
    let slow = accounts[0].engine.clone();
    let handle = tokio::runtime::Handle::current();
    let holder = tokio::task::spawn_blocking(move || {
        handle
            .block_on(slow.dispatch(StrategyEvent::Quote(test_quote())))
            .unwrap()
    });
    rx.recv_timeout(Duration::from_secs(3))
        .expect("entered callback under state lock");
    let start = Instant::now();
    let mut cache = HashMap::new();
    let mut last_id = 0;
    for seq in 0..65 {
        let started = Instant::now();
        if seq % 16 == 0 {
            let plan = collect_ctp_subscriptions(&ctx, &mut cache).await;
            assert!(plan.raw_codes.contains(&"pb2701".to_string()));
        }
        handle_market_recovered(&ctx).await;
        let mut q = test_quote();
        q.last += seq as f64;
        let checkpoint = (seq % 7 == 0).then_some(seq);
        dispatch_quote_events(
            &ctx,
            vec![("PB0".into(), q.clone())],
            q.timestamp,
            started,
            checkpoint,
        )
        .await;
        let mut id = None;
        for r in &accounts[1..] {
            let b = r
                .quote_rx
                .lock()
                .await
                .as_mut()
                .unwrap()
                .try_recv()
                .unwrap();
            assert_eq!(b.events.len(), 1);
            assert_eq!(b.events[0].quote.last, q.last);
            assert_eq!(b.checkpoint, checkpoint);
            assert_eq!(*id.get_or_insert(b.batch_id), b.batch_id);
            assert!(b.batch_id > last_id);
            assert!(r.quote_gap.lock().await.is_empty());
        }
        last_id = id.unwrap();
        assert!(started.elapsed() < Duration::from_millis(200));
    }
    eprintln!(
        "65 batches including 5 subscription refreshes: {:?}",
        start.elapsed()
    );
    assert!(!holder.is_finished());
    assert_eq!(accounts[0].dropped_batches.load(Ordering::Relaxed), 1);
    assert_eq!(accounts[0].dropped_ticks.load(Ordering::Relaxed), 1);
    assert!(accounts[0].quote_gap.lock().await.contains_key("PB2701"));
    holder.await.unwrap();
    drop(accounts);
    drop(ctx);
    let _ = std::fs::remove_dir_all(root);
}
