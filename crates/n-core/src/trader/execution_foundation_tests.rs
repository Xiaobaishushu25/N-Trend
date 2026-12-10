//! Counter-driven acceptance cases for shared execution, independent of P3 signals.
use super::*;
use std::sync::atomic::AtomicUsize;

#[tokio::test]
async fn unchanged_counter_replay_updates_funds_without_rewriting_state() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let id = e
        .register_plan(
            plan("persist-on-changes", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    let working = vec![order(&open, "queueing", 0)];
    ready(&e, working.clone(), vec![]).await;
    let path = counter.directory.join("trader_execution.json");
    let connection = rusqlite::Connection::open(path.with_extension("sqlite3")).unwrap();
    let data_version = || {
        connection
            .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before_replay = data_version();
    let before = e.state.lock().await.clone();
    ready_with_funds(&e, working, vec![], 49000., 20.).await;
    assert_eq!(data_version(), before_replay);
    {
        let current = e.state.lock().await;
        assert!(Arc::ptr_eq(
            before.broker_trade_replay.as_ref().unwrap(),
            current.broker_trade_replay.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            before.broker_order_replay.as_ref().unwrap(),
            current.broker_order_replay.as_ref().unwrap()
        ));
        assert!(std::ptr::eq(&*before.orders, &*current.orders));
    }
    assert_eq!(
        e.state.lock().await.entry_funds.as_ref().unwrap().available,
        49000.
    );

    // A terminal order that precedes the fill is itself a durable change.
    let filled = vec![order(&open, "all_traded", 2)];
    ready(&e, filled.clone(), vec![]).await;
    let after_terminal = data_version();
    assert_ne!(after_terminal, before_replay);
    let fill = trade(&open, "counter-fill", 2, 1000.);
    ready(&e, filled.clone(), vec![fill.clone()]).await;
    let after_fill = data_version();
    assert_ne!(after_fill, after_terminal);
    ready(&e, filled, vec![fill]).await;
    assert_eq!(data_version(), after_fill);
    drop(connection);
    drop(e);
    let restored = counter.engine(ExecutionMode::FullAuto, 2);
    assert_eq!(restored.state.lock().await.positions[&id].volume, 2);
}

#[tokio::test]
async fn zero_sizing_through_dispatch_commits_strategy_state_without_pausing() {
    struct EmitZero;
    impl Strategy for EmitZero {
        fn on_event(
            &self,
            _: &StrategyEvent,
            _: &StrategyContext<'_>,
            state: &mut Value,
        ) -> Result<Vec<TradeIntent>> {
            let count = state.as_u64().unwrap_or(0) + 1;
            *state = json!(count);
            let mut p = plan("dispatch-zero", Direction::Long, 990.);
            p.requested_volume = 0;
            Ok(vec![TradeIntent::Open(p)])
        }
    }
    let counter = Counter::new();
    let mut r = registry();
    r.register_strategy("foundation-test", "1", |_| Ok(Box::new(EmitZero)));
    let e = setup(&counter, "fixed_v1", "protect_only_v1", r).await;
    e.dispatch(StrategyEvent::Timer {
        timestamp: chrono::Utc::now().timestamp(),
    })
    .await
    .unwrap();
    e.dispatch(StrategyEvent::Timer {
        timestamp: chrono::Utc::now().timestamp(),
    })
    .await
    .unwrap();
    let s = e.state.lock().await;
    assert!(!s.paused && s.strategy_error.is_none());
    assert_eq!(s.strategy_states[&s.definition.revision], 2);
    assert_eq!(s.entry_decisions.len(), 1);
    assert!(s.conditions.is_empty());
}

#[tokio::test]
async fn late_open_fill_after_first_position_closed_is_still_flattened_after_restart() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let id = e
        .register_plan(
            plan("late-after-close", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    let first = trade(&open, "first-entry", 1, 1000.);
    ready(
        &e,
        vec![order(&open, "part_traded", 1)],
        vec![first.clone()],
    )
    .await;
    quote(&e, 989.).await;
    let close = counter.inserts()[1].clone();
    let first_exit = trade(&close, "first-exit", 1, 988.);
    ready(
        &e,
        vec![
            order(&open, "part_traded", 1),
            order(&close, "all_traded", 1),
        ],
        vec![first.clone(), first_exit.clone()],
    )
    .await;
    assert!(e.state.lock().await.positions[&id].is_closed);
    drop(e);
    let mut e = counter.engine(ExecutionMode::FullAuto, 2);
    e.registry = Arc::new(registry());
    let late = trade(&open, "late-entry", 1, 1002.);
    let orders = vec![order(&open, "canceled", 2), order(&close, "all_traded", 1)];
    let fills = vec![first, first_exit, late];
    ready(&e, orders.clone(), fills.clone()).await;
    ready(&e, orders, fills).await;
    assert_eq!(e.state.lock().await.positions[&id].volume, 1);
    quote(&e, 1001.).await;
    assert_eq!(counter.inserts().len(), 3);
    assert_eq!(counter.inserts()[2]["volume"], 1);
    assert_eq!(
        counter
            .inserts()
            .iter()
            .filter(|o| o["offset"] == "open")
            .count(),
        1
    );
}

#[tokio::test]
async fn sizing_failure_after_real_fill_keeps_the_fill_and_protects_it() {
    struct FailOnFill;
    impl SizingPolicy for FailOnFill {
        fn volume(&self, _: &EntryPlan, _: &ExecutionConfig, _: &Value) -> Result<i32> {
            Ok(2)
        }
        fn volume_at_price(
            &self,
            _: &EntryPlan,
            _: &ExecutionConfig,
            _: &Value,
            c: &SizingContext<'_>,
        ) -> Result<i32> {
            anyhow::ensure!(c.filled_volume == 0, "test risk provider unavailable");
            Ok(2)
        }
    }
    let counter = Counter::new();
    let mut r = registry();
    r.register_sizing("fail-test", Arc::new(FailOnFill));
    let e = setup(&counter, "fail-test", "protect_only_v1", r).await;
    let id = e
        .register_plan(
            plan("provider-failed", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    ready(
        &e,
        vec![order(&open, "all_traded", 2)],
        vec![trade(&open, "real-fill", 2, 1000.)],
    )
    .await;
    {
        let s = e.state.lock().await;
        assert_eq!(s.positions[&id].volume, 2);
        assert!(
            s.paused
                && s.strategy_error
                    .as_deref()
                    .unwrap()
                    .contains("test risk provider unavailable")
        );
        assert_eq!(s.closes[&id].reason, "risk_budget");
    }
    quote(&e, 999.).await;
    assert_eq!(counter.inserts()[1]["volume"], 2);
    let persisted: ExecutionState = serde_json::from_value(
        export_execution_state(&counter.directory.join("trader_execution.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted.positions[&id].volume, 2);
    assert_eq!(persisted.seen_trades.len(), 1);
}

#[tokio::test]
async fn repeated_partial_requests_do_not_increase_the_task_quantity() {
    let counter = Counter::new();
    let (e, id, _, transitions, _) = split(&counter).await;
    quote(&e, 1012.).await;
    quote(&e, 1015.).await;
    assert_eq!(e.state.lock().await.closes[&id].target, 1);
    assert_eq!(counter.inserts().len(), 2);
    assert_eq!(transitions.load(Ordering::Relaxed), 0);
    quote(&e, 989.).await;
    assert_eq!(e.state.lock().await.closes[&id].reason, "stop");
    quote(&e, 1015.).await;
    assert_eq!(e.state.lock().await.closes[&id].reason, "stop");
    assert_eq!(e.state.lock().await.closes[&id].target, 2);
}

#[tokio::test]
async fn entry_cost_changes_rebase_observed_mfe_and_stop_moves_do_not_change_r() {
    struct Protect;
    impl Strategy for Protect {
        fn on_event(
            &self,
            event: &StrategyEvent,
            c: &StrategyContext<'_>,
            _: &mut Value,
        ) -> Result<Vec<TradeIntent>> {
            Ok(if matches!(event, StrategyEvent::Timer { .. }) {
                c.positions
                    .iter()
                    .filter(|p| !p.is_closed)
                    .map(|p| TradeIntent::Protect {
                        position_id: p.id.clone(),
                        stop_price: p.fill_price,
                    })
                    .collect()
            } else {
                vec![]
            })
        }
    }
    let counter = Counter::new();
    let mut r = registry();
    r.register_strategy("foundation-test", "1", |_| Ok(Box::new(Protect)));
    let e = setup(&counter, "fixed_v1", "protect_only_v1", r).await;
    let id = e
        .register_plan(
            plan("rebase", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    let first = trade(&open, "first", 1, 1000.);
    ready(
        &e,
        vec![order(&open, "part_traded", 1)],
        vec![first.clone()],
    )
    .await;
    quote(&e, 1020.).await;
    assert_eq!(e.state.lock().await.positions[&id].max_mfe_r, 2.);
    ready(
        &e,
        vec![order(&open, "all_traded", 2)],
        vec![first, trade(&open, "second", 1, 1002.)],
    )
    .await;
    {
        let s = e.state.lock().await;
        let p = &s.positions[&id];
        assert_eq!(p.risk, 11.);
        assert!((p.max_mfe_r - 19. / 11.).abs() < 1e-9);
    }
    e.dispatch(StrategyEvent::Timer {
        timestamp: chrono::Utc::now().timestamp(),
    })
    .await
    .unwrap();
    let s = e.state.lock().await;
    assert_eq!(s.positions[&id].current_stop_price, 1001.);
    assert_eq!(s.positions[&id].risk, 11.);
}

struct Passive;
impl Strategy for Passive {
    fn on_event(
        &self,
        _: &StrategyEvent,
        _: &StrategyContext<'_>,
        _: &mut Value,
    ) -> Result<Vec<TradeIntent>> {
        Ok(vec![])
    }
}

fn plan(key: &str, direction: Direction, stop: f64) -> EntryPlan {
    EntryPlan {
        signal_id: key.into(),
        symbol: "PB0".into(),
        instrument_id: "pb2611".into(),
        direction,
        reference_price: 1000.,
        trigger: EntryTrigger::Breakout { price: 1000. },
        stop_price: Some(stop),
        target_price: Some(if direction == Direction::Long {
            1200.
        } else {
            800.
        }),
        risk_per_unit: (1000. - stop).abs(),
        requested_volume: 2,
        created_at: chrono::Utc::now().timestamp(),
        expires_at: None,
        reason: "foundation test".into(),
        evidence: Value::Null,
    }
}

fn definition(sizing: &str, exit: &str) -> StrategyDefinition {
    StrategyDefinition {
        strategy_id: "foundation-test".into(),
        code_version: "1".into(),
        revision: "1".into(),
        sizing_policy: sizing.into(),
        exit_policy: exit.into(),
        parameters: Value::Null,
    }
}

async fn setup(
    counter: &Counter,
    sizing: &str,
    exit: &str,
    registry: StrategyRegistry,
) -> ExecutionEngine {
    let mut e = counter.engine(ExecutionMode::FullAuto, 2);
    e.registry = Arc::new(registry);
    e.set_definition(definition(sizing, exit)).await.unwrap();
    ready(&e, vec![], vec![]).await;
    e
}

fn registry() -> StrategyRegistry {
    let mut r = StrategyRegistry::default();
    r.register_strategy("foundation-test", "1", |_| Ok(Box::new(Passive)));
    r
}

#[tokio::test]
async fn zero_sizing_is_a_persisted_normal_rejection_without_condition_or_pause() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let mut p = plan("zero", Direction::Long, 990.);
    p.requested_volume = 0;
    for _ in 0..2 {
        assert!(e
            .register_plan(p.clone(), e.definition().await, e.get_config().await)
            .await
            .unwrap()
            .is_none());
    }
    quote(&e, 1000.).await;
    let s = e.state.lock().await;
    assert!(!s.paused && s.strategy_error.is_none());
    assert!(s.conditions.is_empty() && s.orders.is_empty());
    assert_eq!(s.entry_decisions.len(), 1);
    assert_eq!(
        s.entry_decisions.values().next().unwrap()["reason"],
        "zero_volume"
    );
    drop(s);
    drop(e);
    let mut restored = counter.engine(ExecutionMode::FullAuto, 2);
    restored.registry = Arc::new(registry());
    assert!(restored
        .register_plan(p, restored.definition().await, restored.get_config().await)
        .await
        .unwrap()
        .is_none());
    assert_eq!(restored.state.lock().await.entry_decisions.len(), 1);
    assert!(counter.inserts().is_empty());
}

struct Budget;
impl SizingPolicy for Budget {
    fn volume(&self, _: &EntryPlan, _: &ExecutionConfig, _: &Value) -> Result<i32> {
        Ok(2)
    }
    fn volume_at_price(
        &self,
        p: &EntryPlan,
        _: &ExecutionConfig,
        _: &Value,
        c: &SizingContext<'_>,
    ) -> Result<i32> {
        let d = if p.direction == Direction::Long {
            1.
        } else {
            -1.
        };
        let exit = p.stop_price.unwrap() - d; // one adverse exit tick
        let used = d * (c.filled_notional - exit * c.filled_volume as f64) * 10.
            + 6. * c.filled_volume as f64;
        if used > 600. {
            return Ok(0);
        }
        let loss = d * (c.proposed_price - exit) * 10. + 6.;
        assert!(loss > 0. && loss.is_finite());
        Ok((c.filled_volume + ((600. - used) / loss).floor() as i32).min(2))
    }
}

#[tokio::test]
async fn proposed_limit_reduces_two_lots_to_one_in_both_directions() {
    for (direction, stop, expected) in [
        (Direction::Long, 973., 1003.),
        (Direction::Short, 1027., 997.),
    ] {
        let counter = Counter::new();
        let mut r = registry();
        r.register_sizing("budget-test", Arc::new(Budget));
        let e = setup(&counter, "budget-test", "protect_only_v1", r).await;
        // 入场穿价独立成字段后，显式给 2 tick，等价于改造前的 slippage_ticks=2。
        let mut cfg = e.get_config().await;
        cfg.entry_offset_ticks = 2;
        e.update_config(cfg).await.unwrap();
        let id = e
            .register_plan(
                plan("budget", direction, stop),
                e.definition().await,
                e.get_config().await,
            )
            .await
            .unwrap()
            .unwrap();
        quote(&e, 1000.).await;
        assert_eq!(counter.inserts().len(), 1);
        assert_eq!(counter.inserts()[0]["volume"], 1);
        assert_eq!(counter.inserts()[0]["price"], expected);
        assert_eq!(e.state.lock().await.conditions[&id].volume, 1);
    }
}

#[tokio::test]
async fn actual_entry_cash_survives_replay_and_excess_risk_latches_full_exit() {
    let counter = Counter::new();
    let mut r = registry();
    r.register_sizing("budget-test", Arc::new(Budget));
    let mut e = setup(&counter, "budget-test", "protect_only_v1", r.clone()).await;
    let mut cfg = e.get_config().await;
    cfg.exit_offset_ticks = 0;
    e.configure_strategy(definition("budget-test", "protect_only_v1"), cfg.clone())
        .await
        .unwrap();
    let id = e
        .register_plan(
            plan("actual", Direction::Long, 973.),
            e.definition().await,
            cfg,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    assert_eq!(open["volume"], 2);
    let fills = vec![
        trade(&open, "entry-a", 1, 1004.),
        trade(&open, "entry-b", 1, 1005.),
    ];
    ready(&e, vec![order(&open, "all_traded", 2)], fills.clone()).await;
    ready(&e, vec![order(&open, "all_traded", 2)], fills.clone()).await;
    assert_eq!(
        e.state
            .lock()
            .await
            .orders
            .values()
            .find(|o| o.reason.is_none())
            .unwrap()
            .entry_fill_notional,
        2009.
    );
    assert_eq!(e.state.lock().await.closes[&id].reason, "risk_budget");
    drop(e);
    e = counter.engine(ExecutionMode::FullAuto, 2);
    e.registry = Arc::new(r);
    ready(&e, vec![order(&open, "all_traded", 2)], fills).await;
    quote(&e, 1004.).await;
    assert_eq!(counter.inserts().len(), 2);
    assert_eq!(counter.inserts()[1]["offset"], "auto");
    assert_eq!(counter.inserts()[1]["volume"], 2);
}

struct SplitExit {
    transitions: Arc<AtomicUsize>,
}
impl ExitPolicy for SplitExit {
    fn on_quote(&self, p: &ManagedPosition, q: &ExecutionQuote, _: &Value) -> ExitUpdate {
        ExitUpdate {
            stop: p.current_stop_price,
            close: (!p.lot1_closed && q.last >= 1010.).then(|| ("first_s1".into(), Some(1))),
        }
    }
    fn on_partial_close(
        &self,
        p: &ManagedPosition,
        reason: &str,
        filled: i32,
        _: &Value,
        _: Option<&ExecutionQuote>,
    ) -> PartialExitUpdate {
        assert_eq!(reason, "first_s1");
        assert_eq!(filled, 1);
        self.transitions.fetch_add(1, Ordering::Relaxed);
        PartialExitUpdate {
            stop: p.fill_price,
            first_target_completed: true,
        }
    }
}

async fn split(
    counter: &Counter,
) -> (
    ExecutionEngine,
    String,
    Value,
    Arc<AtomicUsize>,
    StrategyRegistry,
) {
    let transitions = Arc::new(AtomicUsize::new(0));
    let mut r = registry();
    r.register_exit(
        "split-test",
        Arc::new(SplitExit {
            transitions: transitions.clone(),
        }),
    );
    let e = setup(counter, "fixed_v1", "split-test", r.clone()).await;
    let id = e
        .register_plan(
            plan("split", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    ready(
        &e,
        vec![order(&open, "all_traded", 2)],
        vec![trade(&open, "opened", 2, 1000.)],
    )
    .await;
    age(&e).await;
    quote(&e, 1010.).await;
    (e, id, open, transitions, r)
}

#[tokio::test]
async fn any_exit_policy_can_complete_a_partial_task_without_waiting_for_another_tick() {
    let counter = Counter::new();
    let (mut e, id, open, transitions, r) = split(&counter).await;
    let close = counter.inserts()[1].clone();
    let fills = vec![
        trade(&open, "opened", 2, 1000.),
        trade(&close, "first", 1, 1010.),
    ];
    let orders = vec![
        order(&open, "all_traded", 2),
        order(&close, "all_traded", 1),
    ];
    ready(&e, orders.clone(), fills.clone()).await;
    ready(&e, orders.clone(), fills.clone()).await;
    assert_eq!(transitions.load(Ordering::Relaxed), 1);
    {
        let s = e.state.lock().await;
        assert!(!s.closes.contains_key(&id));
        assert_eq!(s.positions[&id].volume, 1);
        assert!(s.positions[&id].lot1_closed);
        assert_eq!(s.positions[&id].current_stop_price, 1000.);
        assert_eq!(s.positions[&id].risk, 10.);
    }
    drop(e);
    e = counter.engine(ExecutionMode::FullAuto, 2);
    e.registry = Arc::new(r);
    ready(&e, orders, fills).await;
    assert_eq!(transitions.load(Ordering::Relaxed), 1);
    e.pause(true).await.unwrap();
    quote(&e, 999.).await;
    assert_eq!(counter.inserts().len(), 3);
    assert_eq!(counter.inserts()[2]["volume"], 1);
    assert_eq!(e.state.lock().await.closes[&id].reason, "breakeven");
}

#[tokio::test]
async fn stop_reserves_working_profit_order_and_immediately_closes_the_unreserved_lot() {
    let counter = Counter::new();
    let (e, id, open, transitions, _) = split(&counter).await;
    let profit = counter.inserts()[1].clone();
    let opened = trade(&open, "opened", 2, 1000.);
    ready(
        &e,
        vec![order(&open, "all_traded", 2), order(&profit, "queueing", 0)],
        vec![opened.clone()],
    )
    .await;
    quote(&e, 989.).await;
    assert_eq!(counter.inserts().len(), 3);
    let protective = counter.inserts()[2].clone();
    assert_eq!(protective["volume"], 1); // the other lot is reserved by the S1 order
    assert_eq!(e.state.lock().await.closes[&id].reason, "stop");
    e.drive().await.unwrap();
    assert!(counter
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(route, r)| route == "/order/cancel" && r["order_ref"] == profit["order_ref"]));
    let orders = vec![
        order(&open, "all_traded", 2),
        order(&profit, "all_traded", 1),
        order(&protective, "all_traded", 1),
    ];
    let fills = vec![
        opened,
        trade(&profit, "late-profit", 1, 1010.),
        trade(&protective, "stop-fill", 1, 988.),
    ];
    ready(&e, orders.clone(), fills.clone()).await;
    ready(&e, orders, fills).await;
    quote(&e, 1015.).await;
    assert!(e.state.lock().await.positions[&id].is_closed);
    assert_eq!(e.get_trade_history().await.len(), 2);
    assert_eq!(counter.inserts().len(), 3);
    assert_eq!(transitions.load(Ordering::Relaxed), 0); // full stop preempted the partial transition
}

#[tokio::test]
async fn entry_wait_seconds_applies_to_every_strategy() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let mut cfg = e.get_config().await;
    cfg.entry_wait_seconds = 10;
    e.update_config(cfg).await.unwrap();
    let id = e
        .register_plan(
            plan("wait", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    assert_eq!(counter.inserts().len(), 1);
    {
        let mut s = e.state.lock().await;
        s.orders.values_mut().next().unwrap().submitted_at -= 4; // 4s < 10s
    }
    e.drive().await.unwrap();
    assert!(!e.state.lock().await.entry_stopped(&id));
    {
        let mut s = e.state.lock().await;
        s.orders.values_mut().next().unwrap().submitted_at -= 11; // 15s > 10s
    }
    e.drive().await.unwrap();
    assert!(e.state.lock().await.entry_stopped(&id));
    assert_eq!(
        counter.requests.lock().unwrap().last().unwrap().0,
        "/order/cancel"
    );
}

#[tokio::test]
async fn timeout_without_price_change_cancels_remainder_and_survives_restart() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let id = e
        .register_plan(
            plan("timeout", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    let first = trade(&open, "first-entry", 1, 1000.);
    ready(
        &e,
        vec![order(&open, "part_traded", 1)],
        vec![first.clone()],
    )
    .await;
    {
        let mut s = e.state.lock().await;
        let o = s.orders.values_mut().next().unwrap();
        o.submitted_at -= 4;
        o.action_at = chrono::Utc::now().timestamp(); // retry/activity must not extend the deadline
    }
    e.drive().await.unwrap();
    assert_eq!(
        counter.requests.lock().unwrap().last().unwrap().0,
        "/order/cancel"
    );
    assert!(e.state.lock().await.entry_stopped(&id));
    assert_eq!(e.state.lock().await.positions[&id].volume, 1);
    drop(e);
    let mut e = counter.engine(ExecutionMode::FullAuto, 2);
    e.registry = Arc::new(registry());
    ready(&e, vec![order(&open, "canceled", 1)], vec![first]).await;
    assert_eq!(e.state.lock().await.conditions[&id].volume, 1);
    age(&e).await;
    quote(&e, 1001.).await;
    assert_eq!(counter.inserts().len(), 1);
    quote(&e, 989.).await;
    assert_eq!(counter.inserts().len(), 2);
    assert_eq!(counter.inserts()[1]["volume"], 1);
}

#[tokio::test]
async fn partial_entry_stop_does_not_wait_for_the_open_order_cancel_ack() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let id = e
        .register_plan(
            plan("partial-stop", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    quote(&e, 1000.).await;
    let open = counter.inserts()[0].clone();
    ready(
        &e,
        vec![order(&open, "part_traded", 1)],
        vec![trade(&open, "first", 1, 1000.)],
    )
    .await;
    quote(&e, 989.).await;
    assert_eq!(counter.inserts().len(), 2);
    assert_eq!(counter.inserts()[1]["volume"], 1);
    assert_eq!(e.state.lock().await.closes[&id].reason, "stop");
    e.drive().await.unwrap();
    assert!(counter
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(route, _)| route == "/order/cancel"));
}

#[test]
fn strategy_registry_caches_instances_and_clears_on_reregistration() {
    let builds = Arc::new(AtomicUsize::new(0));
    let mut r = registry();
    let counter_a = builds.clone();
    r.register_strategy("cached-foundation-test", "1", move |_| {
        counter_a.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Passive))
    });
    let def = StrategyDefinition {
        strategy_id: "cached-foundation-test".into(),
        code_version: "1".into(),
        revision: "rev-1".into(),
        sizing_policy: "fixed_v1".into(),
        exit_policy: "protect_only_v1".into(),
        parameters: Value::Null,
    };
    r.validate(&def).unwrap();
    let first = r.shared_strategy(&def).unwrap();
    let second = r.shared_strategy(&def).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(builds.load(Ordering::Relaxed), 1);

    let counter_b = builds.clone();
    r.register_strategy("cached-foundation-test", "1", move |_| {
        counter_b.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Passive))
    });
    let third = r.shared_strategy(&def).unwrap();
    assert!(!Arc::ptr_eq(&first, &third));
    assert_eq!(builds.load(Ordering::Relaxed), 2);

    let original = r.clone();
    let original_strategy = original.shared_strategy(&def).unwrap();
    r.register_strategy("cached-foundation-test", "1", |_| Ok(Box::new(Passive)));
    let replacement = r.shared_strategy(&def).unwrap();
    let original_again = original.shared_strategy(&def).unwrap();
    assert!(!Arc::ptr_eq(&replacement, &original_again));
    assert!(Arc::ptr_eq(&original_strategy, &original_again));
}

#[tokio::test]
async fn wait_decision_leaves_trigger_ts_unset_and_rejected_condition_stops_waiting() {
    struct WaitThenReject;
    impl Strategy for WaitThenReject {
        fn entry_constraints(&self) -> EntryConstraints {
            EntryConstraints {
                one_per_symbol: true,
                ..Default::default()
            }
        }
        fn check_entry(
            &self,
            plan: &EntryPlan,
            q: &ExecutionQuote,
            fill: f64,
            now: i64,
        ) -> EntryDecision {
            if !(0..=2).contains(&(now - q.timestamp)) {
                return EntryDecision::Wait("unavailable_quote".into());
            }
            if fill > plan.reference_price + 5. {
                return EntryDecision::Reject("unfilled".into());
            }
            EntryDecision::Allow
        }
        fn on_event(
            &self,
            _: &StrategyEvent,
            _: &StrategyContext<'_>,
            _: &mut Value,
        ) -> Result<Vec<TradeIntent>> {
            Ok(vec![])
        }
    }

    let counter = Counter::new();
    let mut r = registry();
    r.register_strategy("foundation-test", "1", |_| Ok(Box::new(WaitThenReject)));
    let e = setup(&counter, "fixed_v1", "protect_only_v1", r).await;
    let id = e
        .register_plan(
            plan("wait-then-reject", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();

    // A breakout price carried by a stale quote triggers Wait("unavailable_quote")
    // and must NOT freeze trigger_ts on the still-Pending condition.
    let now = e.now_utc().timestamp();
    let stale_q = ExecutionQuote {
        instrument_id: "pb2611".into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "PB0".into(),
        last: 1001.,
        bid: 1000.,
        ask: 1002.,
        tick: 1.,
        lower: 500.,
        upper: 2000.,
        timestamp: now - 10,
    };
    e.on_received_quote_batch(vec![ReceivedExecutionQuote {
        symbol: "PB2611".into(),
        quote: stale_q,
        received_at: now,
    }])
    .await
    .unwrap();
    {
        let s = e.state.lock().await;
        let cond = &s.conditions[&id];
        assert_eq!(cond.state, ConditionState::Pending);
        assert!(cond.trigger_ts.is_none());
    }

    // Subsequent fresh gap quote fails check_entry -> stamps trigger_ts at rejection time.
    let fresh_now = e.now_utc().timestamp();
    let fresh_gap = ExecutionQuote {
        instrument_id: "pb2611".into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "PB0".into(),
        last: 1020.,
        bid: 1019.,
        ask: 1021.,
        tick: 1.,
        lower: 500.,
        upper: 2000.,
        timestamp: fresh_now,
    };
    e.on_received_quote_batch(vec![ReceivedExecutionQuote {
        symbol: "PB2611".into(),
        quote: fresh_gap,
        received_at: fresh_now,
    }])
    .await
    .unwrap();
    {
        let s = e.state.lock().await;
        let cond = &s.conditions[&id];
        assert_eq!(cond.state, ConditionState::Rejected);
        assert_eq!(cond.note, "unfilled");
        assert!(cond.trigger_ts.is_some());
        assert_eq!(cond.bars_waited, 0);
    }

    // Rejected conditions must not continue accumulating bars_waited across new bars.
    e.on_price_update("PB0", 1025., 1015., 1020., "2026-10-16 10:15:00", true)
        .await
        .unwrap();
    e.reconcile_entry_age("PB0", &["2026-10-16 10:30:00".into()])
        .await
        .unwrap();
    assert_eq!(e.state.lock().await.conditions[&id].bars_waited, 0);
    assert!(counter.inserts().is_empty());
}

#[tokio::test]
async fn on_received_quote_batch_dispatches_multiple_symbols_in_one_batch() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let pb_id = e
        .register_plan(
            plan("batch-pb", Direction::Long, 990.),
            e.definition().await,
            e.get_config().await,
        )
        .await
        .unwrap()
        .unwrap();
    let mut rb_plan = plan("batch-rb", Direction::Long, 2990.);
    rb_plan.symbol = "RB0".into();
    rb_plan.instrument_id = "rb2611".into();
    rb_plan.reference_price = 3000.;
    rb_plan.trigger = EntryTrigger::Breakout { price: 3000. };
    rb_plan.target_price = Some(3200.);
    rb_plan.risk_per_unit = 10.;
    let rb_id = e
        .register_plan(rb_plan, e.definition().await, e.get_config().await)
        .await
        .unwrap()
        .unwrap();

    e.reconcile_entry_age("RB0", &["2026-10-16 10:00:00".into()])
        .await
        .unwrap();

    let now = e.now_utc().timestamp();
    let pb_q = ExecutionQuote {
        instrument_id: "pb2611".into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "PB0".into(),
        last: 1001.,
        bid: 1000.,
        ask: 1001.,
        tick: 1.,
        lower: 500.,
        upper: 2000.,
        timestamp: now,
    };
    let rb_q = ExecutionQuote {
        instrument_id: "rb2611".into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "RB0".into(),
        last: 3001.,
        bid: 3000.,
        ask: 3001.,
        tick: 1.,
        lower: 2000.,
        upper: 4000.,
        timestamp: now,
    };
    e.on_received_quote_batch(vec![
        ReceivedExecutionQuote {
            symbol: "PB2611".into(),
            quote: pb_q,
            received_at: now,
        },
        ReceivedExecutionQuote {
            symbol: "RB2611".into(),
            quote: rb_q,
            received_at: now,
        },
    ])
    .await
    .unwrap();
    {
        let s = e.state.lock().await;
        assert!(s.conditions[&pb_id].trigger_ts.is_some());
        assert!(s.conditions[&rb_id].trigger_ts.is_some());
    }
    age(&e).await;
    e.drive().await.unwrap();
    assert_eq!(counter.inserts().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_quote_batch_yields_the_state_lock_between_slices() {
    struct SlowQuote {
        observations: Arc<AtomicUsize>,
    }
    impl Strategy for SlowQuote {
        fn handles_event(&self, event: &StrategyEvent) -> bool {
            matches!(event, StrategyEvent::Quote(_))
        }
        fn on_event(
            &self,
            _: &StrategyEvent,
            _: &StrategyContext<'_>,
            _: &mut Value,
        ) -> Result<Vec<TradeIntent>> {
            self.observations.fetch_add(1, Ordering::Release);
            std::thread::sleep(std::time::Duration::from_millis(2));
            Ok(vec![])
        }
    }

    let counter = Counter::new();
    let observations = Arc::new(AtomicUsize::new(0));
    let mut r = registry();
    let strategy_observations = observations.clone();
    r.register_strategy("foundation-test", "1", move |_| {
        Ok(Box::new(SlowQuote {
            observations: strategy_observations.clone(),
        }))
    });
    let engine = Arc::new(setup(&counter, "fixed_v1", "protect_only_v1", r).await);
    let now = engine.now_utc().timestamp();
    let events = (0..128)
        .map(|_| ReceivedExecutionQuote {
            symbol: "PB2611".into(),
            quote: ExecutionQuote {
                instrument_id: "pb2611".into(),
                exchange_id: "SHFE".into(),
                underlying_symbol: "PB0".into(),
                last: 1000.,
                bid: 999.,
                ask: 1001.,
                tick: 1.,
                lower: 500.,
                upper: 2000.,
                timestamp: now,
            },
            received_at: now,
        })
        .collect();
    let batch_engine = engine.clone();
    let batch = tokio::spawn(async move { batch_engine.on_received_quote_batch(events).await });

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while observations.load(Ordering::Acquire) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        engine.strategy_diagnostics(),
    )
    .await
    .expect("quote batch must release the state lock before it finishes");
    assert!(observations.load(Ordering::Acquire) < 128);
    batch.await.unwrap().unwrap();
}

#[tokio::test]
async fn reconcile_and_dispatch_delivers_execution_update_and_skips_steady_state_churn() {
    struct ExecWatcher;
    impl Strategy for ExecWatcher {
        fn handles_event(&self, event: &StrategyEvent) -> bool {
            matches!(event, StrategyEvent::ExecutionUpdate(_))
        }
        fn on_event(
            &self,
            event: &StrategyEvent,
            _: &StrategyContext<'_>,
            state: &mut Value,
        ) -> Result<Vec<TradeIntent>> {
            if let StrategyEvent::ExecutionUpdate(snap) = event {
                let count = state["count"].as_u64().unwrap_or(0) + 1;
                *state = json!({
                    "count": count,
                    "last_avail": snap["account"]["available"].as_f64().unwrap_or(0.0),
                });
            }
            Ok(vec![])
        }
    }

    let counter = Counter::new();
    let mut r = registry();
    r.register_strategy("foundation-test", "1", |_| Ok(Box::new(ExecWatcher)));
    let e = setup(&counter, "fixed_v1", "protect_only_v1", r).await;

    let snap = |available: f64, updated_at: f64| {
        json!({
            "bridge_online": true,
            "health": {
                "ready": true, "logged_in": true, "sync_pending": false,
                "trading_day": "20261016", "broker_id": "fake", "user_id": "offline-test"
            },
            "account": { "available": available, "curr_margin": 0.0, "updated_at": updated_at },
            "orders": [],
            "trades": [],
            "broker_positions": []
        })
    };

    let now_f = e.now_utc().timestamp() as f64;
    e.reconcile_and_dispatch(&snap(48000.0, now_f))
        .await
        .unwrap();
    {
        let s = e.state.lock().await;
        let rev = s.definition.revision.clone();
        assert_eq!(s.strategy_states[&rev]["count"], 1);
        assert_eq!(s.strategy_states[&rev]["last_avail"], 48000.0);
    }

    // When the active strategy ignores ExecutionUpdate (like candidate/B5 strategies),
    // repeating steady-state reconcile_and_dispatch with only updated_at ticking performs
    // zero saves and zero ExecutionUpdate dispatches.
    struct NoExecUpdate;
    impl Strategy for NoExecUpdate {
        fn handles_event(&self, event: &StrategyEvent) -> bool {
            !matches!(event, StrategyEvent::ExecutionUpdate(_))
        }
        fn on_event(
            &self,
            _: &StrategyEvent,
            _: &StrategyContext<'_>,
            _: &mut Value,
        ) -> Result<Vec<TradeIntent>> {
            Ok(vec![])
        }
    }
    let counter2 = Counter::new();
    let mut r2 = registry();
    r2.register_strategy("foundation-test", "1", |_| Ok(Box::new(NoExecUpdate)));
    let e2 = setup(&counter2, "fixed_v1", "protect_only_v1", r2).await;
    let (_, first_timings) = execution_timing::ExecutionTimings::measure(
        e2.reconcile_and_dispatch(&snap(50000.0, now_f + 1.0)),
    )
    .await;
    assert_eq!(first_timings.save_count, 0);
    assert_eq!(first_timings.strategy_handler, std::time::Duration::ZERO);
    let (_, steady_timings) = execution_timing::ExecutionTimings::measure(
        e2.reconcile_and_dispatch(&snap(50000.0, now_f + 2.0)),
    )
    .await;
    assert_eq!(steady_timings.save_count, 0);
    assert_eq!(steady_timings.strategy_handler, std::time::Duration::ZERO);
}

#[tokio::test]
async fn snapshot_fields_reuses_comparison_and_calendar_arcs_across_unchanged_publishes() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let mut cache = execution_snapshot::ExecutionSnapshotCache::default();

    let first = e.snapshot_fields(&mut cache, true).await.unwrap();
    let second = e.snapshot_fields(&mut cache, true).await.unwrap();

    assert!(std::ptr::eq(
        first.get("strategy_comparison").unwrap(),
        second.get("strategy_comparison").unwrap(),
    ));
    assert!(std::ptr::eq(
        first.get("managed_positions").unwrap(),
        second.get("managed_positions").unwrap(),
    ));
    assert!(std::ptr::eq(
        first.get("history").unwrap(),
        second.get("history").unwrap(),
    ));
    assert!(std::ptr::eq(
        first.get("statistics").unwrap(),
        second.get("statistics").unwrap(),
    ));
    assert!(std::ptr::eq(
        first
            .object("strategy_diagnostics")
            .unwrap()
            .get("calendar_health")
            .unwrap(),
        second
            .object("strategy_diagnostics")
            .unwrap()
            .get("calendar_health")
            .unwrap(),
    ));
    assert!(std::ptr::eq(
        first
            .object("strategy_diagnostics")
            .unwrap()
            .get("symbol_slots")
            .unwrap(),
        second
            .object("strategy_diagnostics")
            .unwrap()
            .get("symbol_slots")
            .unwrap(),
    ));

    // Registering a condition updates conditions and comparison, invalidating strategy_comparison.
    e.register_plan(
        plan("snapshot-cache-invalidate", Direction::Long, 990.),
        e.definition().await,
        e.get_config().await,
    )
    .await
    .unwrap();
    let third = e.snapshot_fields(&mut cache, true).await.unwrap();
    assert!(!std::ptr::eq(
        second.get("strategy_comparison").unwrap(),
        third.get("strategy_comparison").unwrap(),
    ));
}

#[tokio::test]
async fn snapshot_fields_tracks_position_quotes_validity_and_clears_when_flat() {
    let counter = Counter::new();
    let e = setup(&counter, "fixed_v1", "protect_only_v1", registry()).await;
    let mut cache = execution_snapshot::ExecutionSnapshotCache::default();

    let initial = e.snapshot_fields(&mut cache, false).await.unwrap();
    assert_eq!(initial.get("position_quotes").unwrap(), &json!({}));

    let now = chrono::Utc::now().timestamp();
    {
        let mut s = e.state.lock().await;
        s.broker_positions.push(TraderPosition {
            instrument_id: "pb2611".into(),
            direction: "buy".into(),
            position: 2,
            yd_position: 0,
            today_position: 2,
            open_cost: 160000.0,
            position_profit: 0.0,
            margin: 16000.0,
        });
        s.quotes.insert(
            "PB2611".into(),
            ExecutionQuote {
                instrument_id: "PB2611".into(),
                exchange_id: "SHFE".into(),
                underlying_symbol: "PB".into(),
                last: 16125.0,
                bid: 16120.0,
                ask: 16130.0,
                tick: 5.0,
                lower: 15000.0,
                upper: 17000.0,
                timestamp: now,
            },
        );
    }

    let active = e.snapshot_fields(&mut cache, false).await.unwrap();
    let second = e.snapshot_fields(&mut cache, false).await.unwrap();
    assert_eq!(
        active.get("position_quotes").unwrap(),
        &json!({ "PB2611": { "price": 16125.0, "timestamp": now, "valid": true } })
    );
    assert!(std::ptr::eq(
        active.get("position_quotes").unwrap(),
        second.get("position_quotes").unwrap(),
    ));

    // Market error immediately invalidates the quote validity flag.
    e.state.lock().await.market_error = Some("feed down".into());
    let disconnected = e.snapshot_fields(&mut cache, false).await.unwrap();
    assert_eq!(
        disconnected.get("position_quotes").unwrap()["PB2611"]["valid"],
        json!(false)
    );

    // Clearing market error with an expired timestamp stays invalid.
    {
        let mut s = e.state.lock().await;
        s.market_error = None;
        s.quotes.get_mut("PB2611").unwrap().timestamp = now - EXECUTION_QUOTE_MAX_AGE_SECONDS - 1;
    }
    let stale = e.snapshot_fields(&mut cache, false).await.unwrap();
    assert_eq!(
        stale.get("position_quotes").unwrap()["PB2611"]["valid"],
        json!(false)
    );

    // Closing the last position clears position_quotes back to empty.
    e.state.lock().await.broker_positions.clear();
    let flat = e.snapshot_fields(&mut cache, false).await.unwrap();
    assert_eq!(flat.get("position_quotes").unwrap(), &json!({}));

    // Verify statistics.today_closed_count counts today's Shanghai closes only.
    let today_exit = crate::trader::candidates::label(now);
    let yesterday_exit = crate::trader::candidates::label(now - 86400);
    {
        let mut s = e.state.lock().await;
        s.history.push(TradeRecord {
            origin: Default::default(),
            signal_evidence: None,
            id: "t-today".into(),
            condition_order_id: "c1".into(),
            symbol: "PB".into(),
            instrument_id: "pb2611".into(),
            direction: "up".into(),
            tier: PositionTier::Small,
            volume: 1,
            fill_price: 16000.0,
            exit_price: 16050.0,
            risk: 50.0,
            initial_stop_price: 15950.0,
            target_price: 16050.0,
            open_ts: today_exit.clone(),
            exit_ts: today_exit,
            exit_reason: "target".into(),
            realized_pnl_pts: 50.0,
            realized_pnl_amount: 250.0,
            r_multiple: 1.0,
            max_mfe_r: 1.0,
            max_mae_r: 0.0,
            bars_held: 1,
            event_id: None,
            planned_entry_price: None,
            score: None,
            warning_bar_ts: None,
            trigger_ts: None,
            order_insert_ts: None,
            user_note: None,
            is_manual: false,
            execution_assessment: None,
        });
        s.history.push(TradeRecord {
            origin: Default::default(),
            signal_evidence: None,
            id: "t-yday".into(),
            condition_order_id: "c2".into(),
            symbol: "PB".into(),
            instrument_id: "pb2611".into(),
            direction: "up".into(),
            tier: PositionTier::Small,
            volume: 1,
            fill_price: 16000.0,
            exit_price: 16050.0,
            risk: 50.0,
            initial_stop_price: 15950.0,
            target_price: 16050.0,
            open_ts: yesterday_exit.clone(),
            exit_ts: yesterday_exit,
            exit_reason: "target".into(),
            realized_pnl_pts: 50.0,
            realized_pnl_amount: 250.0,
            r_multiple: 1.0,
            max_mfe_r: 1.0,
            max_mae_r: 0.0,
            bars_held: 1,
            event_id: None,
            planned_entry_price: None,
            score: None,
            warning_bar_ts: None,
            trigger_ts: None,
            order_insert_ts: None,
            user_note: None,
            is_manual: false,
            execution_assessment: None,
        });
    }
    let with_stats = e.snapshot_fields(&mut cache, false).await.unwrap();
    assert_eq!(with_stats.get("statistics").unwrap()["total_trades"], json!(2));
    assert_eq!(with_stats.get("statistics").unwrap()["today_closed_count"], json!(1));
}
