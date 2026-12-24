//! R0 v1. Only the current-thread test observes these thread-local timestamps.
//! No network client, external counter, production state or wall-clock trade time.
use super::*;
use crate::trader::{
    broker::ReplayBroker,
    candidates::{p3, p4, Parameters, P2},
};
use std::cell::Cell;

thread_local! {
    static DECISION: Cell<Option<Instant>> = const { Cell::new(None) };
    static REQUEST: Cell<Option<Instant>> = const { Cell::new(None) };
}
pub(crate) fn decision() {
    DECISION.set(Some(Instant::now()));
}
pub(crate) fn request() {
    REQUEST.set(Some(Instant::now()));
}

#[tokio::test]
async fn five_instances() {
    for (period, time) in [
        ("open", "09:00:00"),
        ("steady", "10:00:00"),
        ("close", "14:45:00"),
    ] {
        let mut p = Parameters::reference_snapshot();
        p.fees.products.insert(
            "PB".into(),
            serde_json::from_value(json!({"roundtrip_fixed_yuan_per_lot":6.})).unwrap(),
        );
        let mut three = p3::P3Parameters::reference_snapshot();
        three.fees = p.fees.clone();
        let mut four = p4::P4Parameters::reference_snapshot();
        four.max_lots = 1;
        four.risk_budget_yuan = 600.;
        three.risk_budget_yuan = 600.;
        four.fees = p.fees.clone();
        let mut trace = vec![];
        for (name, d) in [
            ("default", StrategyDefinition::default()),
            ("p2", candidates::definition_v3(P2, p.clone())),
            ("p3", p3::definition_v6(three)),
            ("p4", p4::definition_v3(four)),
            ("gt", candidates::definition_v2(P2, p)),
        ] {
            let root = std::env::temp_dir().join(format!("shadow-r0-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&root).unwrap();
            let ts = candidates::parse_time(&format!("2026-10-16 {time}")).unwrap();
            let clock = Arc::new(ReplayClock::new(ts));
            let b = Arc::new(ReplayBroker::default());
            b.set_multiplier("pb2611", 10.).unwrap();
            let e = ExecutionEngine::with_config_path(
                BrokerClient::Replay(b.clone()),
                ExecutionConfig {
                    mode: ExecutionMode::FullAuto,
                    default_large_volume: if name == "default" { 2 } else { 1 },
                    exit_offset_ticks: match name {
                        "default" => 2,
                        "p4" => 0,
                        _ => 1,
                    },
                    ..Default::default()
                },
                Some(root.join("trader_config.json")),
            )
            .with_clock(clock.clone());
            e.bind(name, name).await.unwrap();
            e.set_definition(d).await.unwrap();
            e.reconcile_entry_age("PB0", &[candidates::label(ts)])
                .await
                .unwrap();
            sync(&e, vec![], vec![]).await;
            {
                let warning = candidates::label(ts - 900);
                let payload = json!({
                "id":123,"signal_id":"PB0-S0","symbol":"PB0","instrument_id":"pb2611","direction":"up",
                "s0_ts":"s0","s1_ts":"s1","s2_ts":"s2","warning_ts":warning,
                "created_at_epoch":ts,"entry":1000.,"stop":980.,"target":1050.,"risk":20.,
                "tick_size":1.,"multiplier":10.,"entry_score":4.,"grade":"A级","s1_atr20":3.,"v3_clean":42.,
                "warning_context":{"as_of":warning,"complete":true,"atr14":20.}
                });
                if matches!(name, "p2" | "gt") {
                    let mut rejected = payload.clone();
                    rejected["id"] = json!(122);
                    rejected["s0_ts"] = json!("filtered");
                    rejected["warning_context"]["atr14"] = json!(30.);
                    e.dispatch(StrategyEvent::Signal {
                        source: N_STRATEGY.into(),
                        payload: rejected,
                    })
                    .await
                    .unwrap();
                    assert!(e.list_conditions().await.is_empty());
                    assert!(b.drain().is_empty());
                }
                e.dispatch(StrategyEvent::Signal {
                    source: N_STRATEGY.into(),
                    payload,
                })
                .await
                .unwrap();
            }
            let conditions = e.list_conditions().await;
            assert_eq!(conditions.len(), 1);
            let condition = &conditions[0];
            assert!(e
                .requested_contracts()
                .await
                .iter()
                .any(|v| v.eq_ignore_ascii_case("pb2611")));
            let mut orders = vec![];
            let mut trades = vec![];
            for (i, price) in [1000., 1001., 977., 976.].into_iter().enumerate() {
                clock.advance(ts + i as i64 * 3).unwrap();
                DECISION.set(None);
                REQUEST.set(None);
                let start = Instant::now();
                let (_, timings) = ExecutionTimings::measure(quote(&e, price)).await;
                println!("R0_IO {period} {}", timings.sqlite_commit.as_nanos());
                let batch = b.drain();
                assert!(batch.len() <= 1);
                for row in batch {
                    assert_eq!(row["action"], "insert");
                    let decision = DECISION.take().unwrap();
                    let request = REQUEST.take().unwrap();
                    println!(
                        "R0_TIME {period} {name} {i} {} {}",
                        (decision - start).as_nanos(),
                        (request - decision).as_nanos()
                    );
                    let r = &row["request"];
                    let reason = {
                        let state = e.state.lock().await;
                        let sent = &state.orders[r["order_ref"].as_str().unwrap()];
                        assert_eq!(sent.condition_id, condition.id);
                        sent.reason.clone()
                    };
                    trace.push(json!([
                        name,
                        "PB0-S0",
                        i,
                        r["instrument_id"],
                        r["direction"],
                        r["offset"],
                        r["price"],
                        r["volume"],
                        reason
                    ]));
                    let n = r["volume"].as_i64().unwrap() as i32;
                    orders.push(order(r, "all_traded", n));
                    let mut fill = trade(r, &format!("fill-{i}"), n, r["price"].as_f64().unwrap());
                    fill["trade_time"] =
                        json!(candidates::label(ts + i as i64 * 3)[11..].to_string());
                    trades.push(fill);
                    sync(&e, orders.clone(), trades.clone()).await;
                    if orders.len() == 1 {
                        assert!(e
                            .route_key_contracts()
                            .await
                            .iter()
                            .any(|v| v.eq_ignore_ascii_case("pb2611")));
                        assert_eq!(
                            e.list_positions()
                                .await
                                .iter()
                                .filter(|p| !p.is_closed)
                                .map(|p| p.volume)
                                .sum::<i32>(),
                            n
                        );
                    }
                }
            }
            let status = e.replay_condition_status().await;
            assert_eq!(status[0]["state"], "closed", "{period} {name}: {status:?}");
            assert!(e.route_key_contracts().await.is_empty());
            drop(e);
            std::fs::remove_dir_all(root).unwrap();
        }
        println!("R0_TRACE {period} {}", json!(trace));
        assert_eq!(
            json!(trace),
            json!([
                ["default", "PB0-S0", 0, "pb2611", "buy", "open", 1001., 2, null],
                ["default", "PB0-S0", 2, "pb2611", "sell", "auto", 974., 2, "stop"],
                ["p2", "PB0-S0", 1, "pb2611", "buy", "open", 1002.0, 1, null],
                ["p2", "PB0-S0", 2, "pb2611", "sell", "auto", 975.0, 1, "stop"],
                ["p3", "PB0-S0", 1, "pb2611", "buy", "open", 1002.0, 1, null],
                ["p3", "PB0-S0", 2, "pb2611", "sell", "auto", 975.0, 1, "stop"],
                ["p4", "PB0-S0", 1, "pb2611", "buy", "open", 1002.0, 1, null],
                ["p4", "PB0-S0", 2, "pb2611", "sell", "auto", 976.0, 1, "stop"],
                ["gt", "PB0-S0", 1, "pb2611", "buy", "open", 1002.0, 1, null],
                ["gt", "PB0-S0", 2, "pb2611", "sell", "auto", 975.0, 1, "stop"]
            ])
        );
    }
}

async fn sync(e: &ExecutionEngine, orders: Vec<Value>, trades: Vec<Value>) {
    e.reconcile(&json!({
"bridge_online":true,
"health":{"ready":true,"logged_in":true,"sync_pending":false,"trading_day":"20261016","broker_id":"fake","user_id":"offline-test"},
"account":{"available":50000.,"curr_margin":0.,"updated_at":e.now_utc().timestamp()},
"orders":orders,"trades":trades,"broker_positions":[]
})).await.unwrap();
}
