use super::*;
use crate::trader::ExecutionConfig;
use std::collections::HashMap;

fn parameters() -> P4Parameters {
    let mut p = P4Parameters::reference_snapshot();
    p.fees.products.insert(
        "PB".into(),
        serde_json::from_value(json!({"roundtrip_fixed_yuan_per_lot":6.})).unwrap(),
    );
    p.fees.products.insert(
        "RB".into(),
        serde_json::from_value(json!({"roundtrip_fixed_yuan_per_lot":6.})).unwrap(),
    );
    p
}

fn signal() -> Value {
    json!({
        "symbol": "PB0",
        "instrument_id": "pb2701",
        "direction": "up",
        "s0_ts": "s0",
        "s1_ts": "s1",
        "s2_ts": "s2",
        "warning_ts": "2026-11-12 09:15:00",
        "created_at_epoch": parse_time("2026-11-12 09:15:00").unwrap(),
        "entry": 1000.,
        "stop": 980.,
        "target": 1050.,
        "risk": 20.,
        "tick_size": 1.,
        "multiplier": 10.,
        "entry_score": 1.5,
        "grade": "A级",
        "s1_atr20": 3.0,
        "v3_clean": 42.0,
        "warning_context": {
            "as_of": "2026-11-12 09:15:00",
            "complete": true,
            "atr14": 30.
        }
    })
}

fn run(
    strategy: &dyn Strategy,
    event: StrategyEvent,
    state: &mut Value,
    positions: &[ManagedPosition],
    conditions: &[super::super::super::ConditionOrder],
) -> Vec<TradeIntent> {
    let cfg = ExecutionConfig::default();
    let quotes = HashMap::new();
    strategy
        .on_event(
            &event,
            &StrategyContext {
                instance_id: "test",
                positions,
                conditions,
                orders: &[],
                account: None,
                quotes: &quotes,
                config: &cfg,
                allow_entries: true,
            },
            state,
        )
        .unwrap()
}

fn signal_decision(strategy: &dyn Strategy, payload: Value) -> (Vec<TradeIntent>, Value) {
    let mut state = Value::Null;
    let actions = run(
        strategy,
        StrategyEvent::Signal {
            source: N_STRATEGY.into(),
            payload,
        },
        &mut state,
        &[],
        &[],
    );
    let key = state["decisions"]
        .as_object()
        .and_then(|map| map.keys().next())
        .cloned()
        .unwrap();
    (actions, state["decisions"][key].clone())
}

fn make_plan(p: Value) -> EntryPlan {
    let s = P4Strategy::new(parameters()).unwrap();
    let (actions, decision) = signal_decision(&s, p);
    match actions.into_iter().next() {
        Some(TradeIntent::Open(plan)) => plan,
        other => panic!("expected open plan, got {other:?}, decision={decision}"),
    }
}

fn position(short: bool) -> ManagedPosition {
    serde_json::from_value(json!({
        "id": "position",
        "condition_order_id": "position",
        "symbol": "PB0",
        "instrument_id": "pb2701",
        "direction": if short { "down" } else { "up" },
        "tier": "small",
        "fill_price": 1000.,
        "initial_stop_price": if short { 1020. } else { 980. },
        "target_price": if short { 970. } else { 1030. },
        "risk": 20.,
        "volume": 1,
        "open_ts": "2026-11-12 09:16:00",
        "bars_held": 0,
        "max_mfe_r": 0.,
        "max_mae_r": 0.,
        "trailing_grade": 0,
        "current_stop_price": if short { 1020. } else { 980. },
        "lot1_closed": false,
        "is_closed": false
    }))
    .unwrap()
}

fn quote(price: f64) -> ExecutionQuote {
    ExecutionQuote {
        instrument_id: "pb2701".into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "PB0".into(),
        last: price,
        bid: price - 1.,
        ask: price + 1.,
        tick: 1.,
        lower: 500.,
        upper: 2000.,
        timestamp: parse_time("2026-11-12 09:20:00").unwrap(),
    }
}

#[test]
fn registry_preset_is_paired_and_invalid_parameters_are_rejected() {
    let r = StrategyRegistry::default();
    let mut d = definition(parameters());
    r.validate(&d).unwrap();
    assert_eq!(d.strategy_id, ID);
    assert_eq!(d.code_version, VERSION);
    assert_eq!(d.exit_policy, EXIT);
    assert_eq!(d.sizing_policy, SIZING);
    assert_eq!(preset()["id"], ID);
    assert_eq!(d.parameters["max_lots"], 1);
    assert_eq!(d.parameters["min_v3_clean"], 38.0);
    assert_eq!(d.parameters["min_net_rr"], 0.6);
    assert!(d.parameters.get("min_atr_pct").is_none());
    assert_eq!(d.parameters["max_target_atr"], 3.5);
    assert_eq!(d.parameters["no_follow_stop_r"], -0.6);
    assert_eq!(d.parameters["s1_lock_ratio"], 0.7);
    assert_eq!(d.parameters["trail_activate_r"], 1.8);
    assert_eq!(d.parameters["trail_distance_r"], 0.8);

    let v3 = definition_v3(parameters());
    r.validate(&v3).unwrap();
    assert_eq!(v3.code_version, V3);
    assert_eq!(v3.exit_policy, AK_EXIT);
    let v5 = definition_v5();
    r.validate(&v5).unwrap();
    assert_eq!(preset()["definition"], serde_json::to_value(&v5).unwrap());
    assert_eq!(v5.strategy_id, ID);
    assert_eq!(v5.code_version, "5");
    assert_eq!(v5.exit_policy, "n_exit_v1");
    assert_eq!(v5.sizing_policy, "fixed_v1");
    let mut mixed_v5 = v5.clone();
    mixed_v5.parameters = v3.parameters.clone();
    assert!(r.validate(&mixed_v5).is_err());
    let mut mixed_v5 = v5;
    mixed_v5.exit_policy = AK_EXIT.into();
    assert!(r.validate(&mixed_v5).is_err());
    let p = legacy_preset();
    assert_eq!(p["definition"]["code_version"], V3);
    assert_eq!(p["definition"]["exit_policy"], AK_EXIT);
    for key in V2_EXIT_PARAMETERS {
        assert!(v3.parameters.get(key).is_none());
        assert!(p["definition"]["parameters"].get(key).is_none());
    }
    let mut mismatched = v3.clone();
    mismatched.exit_policy = EXIT.into();
    assert!(r.validate(&mismatched).is_err());
    let mut legacy_settings = v3;
    legacy_settings.parameters["s1_lock_ratio"] = json!(0.7);
    assert!(r.validate(&legacy_settings).is_err());

    d.sizing_policy = ONE_LOT.into();
    assert!(r.validate(&d).is_err());
    let mut mixed = StrategyDefinition::default();
    mixed.sizing_policy = SIZING.into();
    assert!(r.validate(&mixed).is_err());
    let mut mixed_exit = StrategyDefinition::default();
    mixed_exit.exit_policy = EXIT.into();
    assert!(r.validate(&mixed_exit).is_err());

    for mut bad in [
        {
            let mut p = parameters();
            p.max_lots = 2;
            p
        },
        {
            let mut p = parameters();
            p.min_v3_clean = 0.;
            p
        },
        {
            let mut p = parameters();
            p.min_net_rr = 0.;
            p
        },
        {
            let mut p = parameters();
            p.max_target_atr = 0.;
            p
        },
        {
            let mut p = parameters();
            p.no_follow_stop_r = -1.0;
            p
        },
        {
            let mut p = parameters();
            p.no_follow_stop_r = 0.0;
            p
        },
        {
            let mut p = parameters();
            p.s1_lock_ratio = 1.1;
            p
        },
        {
            let mut p = parameters();
            p.trail_activate_r = 0.9;
            p
        },
        {
            let mut p = parameters();
            p.trail_distance_r = 1.8;
            p
        },
    ] {
        let _ = &mut bad;
        assert!(P4Strategy::new(bad).is_err());
    }
}

#[test]
fn v5_uses_original_entry_floor_and_split_exit_in_both_directions() {
    let registry = StrategyRegistry::default();
    let d = definition_v5();
    let strategy = registry.strategy(&d).unwrap();
    let exit = registry.exit(&d.exit_policy).unwrap();
    let mut payload = signal();
    payload["id"] = json!(123);
    payload["grade"] = json!("C级");
    payload["v3_clean"] = Value::Null;
    let intents = |p: &Value| {
        run(strategy.as_ref(), StrategyEvent::Signal {
            source: N_STRATEGY.into(), payload: p.clone(),
        }, &mut Value::Null, &[], &[])
    };
    payload["entry_score"] = json!(4.1);
    assert!(intents(&payload).is_empty());
    payload["symbol"] = json!("BU0");
    payload["instrument_id"] = json!("bu2701");
    payload["entry_score"] = json!(2.49);
    assert!(intents(&payload).is_empty());
    for score in [2.5, 3.49, 3.5, 4.1] {
        payload["entry_score"] = json!(score);
        let actions = intents(&payload);
        let [TradeIntent::Open(plan)] = actions.as_slice() else {
            panic!("P4 V5 expected a single entry plan");
        };
        assert_eq!(plan.requested_volume, 2);
    }
    for short in [false, true] {
        let sign = if short { -1. } else { 1. };
        let mut p = position(short);
        p.tier = crate::trader::PositionTier::Large;
        p.volume = 2;
        p.target_price = 1000. + sign * 60.;
        let first = exit.on_quote(&p, &quote(1000. + sign * 20.), &d.parameters);
        assert_eq!(first.close, Some(("target_1r".into(), Some(1))));
        p.volume = 1;
        let filled = exit.on_partial_close(&p, "target_1r", 1, &d.parameters, None);
        assert!(filled.first_target_completed);
        assert_eq!(filled.stop, p.fill_price);
        p.lot1_closed = true;
        p.current_stop_price = filled.stop;
        p.max_mfe_r = 1.6;
        let trail = exit.on_quote(&p, &quote(1000. + sign * 32.), &d.parameters);
        assert_eq!(trail.stop, 1000. + sign * 16.);
        assert!(trail.close.is_none());
        let target = exit.on_quote(&p, &quote(p.target_price), &d.parameters);
        assert_eq!(target.close, Some(("target_s1".into(), None)));
    }
}

#[test]
fn v3_exits_all_at_native_s1_even_below_one_r() {
    let registry = StrategyRegistry::default();
    let exit = registry.exit(AK_EXIT).unwrap();
    for short in [false, true] {
        let mut p = position(short);
        let sign = if short { -1.0 } else { 1.0 };
        p.target_price = p.fill_price + sign * 15.0;
        let plan = make_plan(signal());
        assert_eq!(exit.target_on_fill(&p, &plan), plan.target_price);
        assert_eq!(
            exit.on_quote(&p, &quote(p.target_price), &Value::Null)
                .close,
            Some(("target_s1".into(), None))
        );
        assert_eq!(
            exit.on_quote(&p, &quote(p.fill_price), &Value::Null).stop,
            p.initial_stop_price
        );
    }
}

#[test]
fn v3_uses_first_complete_contract_bar_and_keeps_one_shot_state() {
    let cfg = ExecutionConfig::default();
    let v3 = definition_v3(parameters());
    let strategy = StrategyRegistry::default().strategy(&v3).unwrap();
    for short in [false, true] {
        let mut p = position(short);
        let mut plan = make_plan(signal());
        plan.direction = if short {
            Direction::Short
        } else {
            Direction::Long
        };
        let c = serde_json::from_value::<super::super::super::ConditionOrder>(json!({
            "id": p.condition_order_id,
            "symbol": p.symbol,
            "instrument_id": p.instrument_id,
            "direction": p.direction,
            "tier": "small",
            "entry_price": p.fill_price,
            "stop_price": p.initial_stop_price,
            "target_price": p.target_price,
            "risk": p.risk, "score": 3., "volume": p.volume,
            "warning_bar_ts": "2026-11-12 09:00:00",
            "bars_waited": 0, "max_wait_bars": 0,
            "state": "filled", "created_at": 0, "note": "",
            "frozen": {"definition": v3, "execution": cfg, "plan": plan}
        }))
        .unwrap();
        let bar = |time: &str, high, low| Kline {
            datetime: format!("2026-11-12 {time}:00"),
            open: 1000.,
            close: if short { 1001. } else { 999. },
            high,
            low,
            volume: 1.,
            hold: 1.,
        };
        let partial = bar("09:30", 1019., 981.);
        let first = bar("09:45", 1005., 995.);
        let later = bar("10:00", 1003., 997.);
        let event = |symbol: &str, bars: Vec<Kline>| StrategyEvent::ContractBarsClosed {
            symbol: symbol.into(),
            bars,
            received_at: parse_time("2026-11-12 10:00:03").unwrap(),
        };
        let send = |p: &ManagedPosition, event, state: &mut Value| {
            run(
                &*strategy,
                event,
                state,
                std::slice::from_ref(p),
                std::slice::from_ref(&c),
            )
        };
        let mut state = Value::Null;
        assert!(send(&p, event("SHFE.pb2702", vec![first.clone()]), &mut state).is_empty());
        assert!(send(
            &p,
            event("SHFE.pb2701", vec![partial.clone(), later.clone()]),
            &mut state
        )
        .is_empty());

        let stop = if short { 1006. } else { 994. };
        let history = vec![partial, first.clone(), later.clone()];
        let out = send(&p, event("SHFE.pb2701", history.clone()), &mut state);
        assert!(
            matches!(out.as_slice(), [TradeIntent::Protect { stop_price, .. }] if *stop_price == stop)
        );
        p.current_stop_price = stop;
        let mut restored = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert!(send(&p, event("SHFE.pb2701", history), &mut restored).is_empty());
        assert_eq!(stop_reason(&p, &restored), AK_STOP);

        // A pre-existing tighter stop consumes this first AK without loosening it.
        p.current_stop_price = if short { 1005. } else { 995. };
        let mut tighter = Value::Null;
        assert!(send(
            &p,
            event("SHFE.pb2701", vec![first.clone(), later.clone()]),
            &mut tighter
        )
        .is_empty());
        assert!(!needs_history(&p, &tighter));

        let crossing = bar("09:45", 1020., 980.);
        let mut one_r = Value::Null;
        assert!(send(
            &p,
            event("SHFE.pb2701", vec![crossing, later.clone()]),
            &mut one_r
        )
        .is_empty());
        assert!(!needs_history(&p, &one_r));
        p.max_mfe_r = 1.0;
        assert!(send(
            &p,
            event("SHFE.pb2701", vec![first, later]),
            &mut Value::Null
        )
        .is_empty());
    }
}

#[test]
fn v3_clean_gate_replaces_legacy_score_and_computes_from_quality_dto() {
    let strategy = P4Strategy::new(parameters()).unwrap();

    // Legacy 5-point score 1.5 (< 2.5) is accepted when v3_clean >= 38.
    let mut pass = signal();
    pass["entry_score"] = json!(1.5);
    pass["v3_clean"] = json!(38.0);
    let plan = make_plan(pass);
    assert_eq!(plan.requested_volume, 1);
    assert_eq!(plan.evidence["p4"]["min_v3_clean"], json!(38.0));

    // Legacy 4.8 is still rejected if v3_clean < 38.
    let mut low_v3 = signal();
    low_v3["entry_score"] = json!(4.8);
    low_v3["v3_clean"] = json!(37.9);
    let (actions, decision) = signal_decision(&strategy, low_v3);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "v3_score_below_min");

    // Missing v3_clean without quality DTO is rejected cleanly.
    let mut missing_v3 = signal();
    missing_v3.as_object_mut().unwrap().remove("v3_clean");
    let (actions, decision) = signal_decision(&strategy, missing_v3);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "v3_clean_unavailable");

    // When top-level v3_clean is omitted, quality DTO sub-scores compute V3-Clean via score_v3.
    let mut dto_payload = signal();
    dto_payload.as_object_mut().unwrap().remove("v3_clean");
    dto_payload["quality"] = json!({
        "event_id": 10,
        "event_key": "test",
        "warning_ts": "2026-11-12 09:15:00",
        "timeframe": "15m",
        "feature_version": crate::quality::FEATURE_VERSION,
        "rules_version": "quality-rules-v1",
        "parameter_hash": "test",
        "input_hash": "test",
        "origin": "live_frozen",
        "status": "ok",
        "trend_score": 80.0,
        "features": {
            "warning_close_ma_atr": 0.5,
            "B_part_1_score": 40.0,
            "B_part_3_score": 50.0,
            "b_decay": null
        },
        "contributions": [],
        "explanations": [],
        "flags": []
    });
    let plan = make_plan(dto_payload);
    assert_eq!(plan.requested_volume, 1);
}

#[test]
fn accepts_all_varieties_without_core8_and_enforces_rr_target_atr_and_budget() {
    let strategy = P4Strategy::new(parameters()).unwrap();

    // Non-core-8 symbol RB0 is allowed (no Core-8 whitelist).
    let mut rb = signal();
    rb["symbol"] = json!("RB0");
    rb["instrument_id"] = json!("rb2701");
    let plan = make_plan(rb);
    assert_eq!(plan.symbol, "RB0");
    assert_eq!(plan.requested_volume, 1);

    // V2 min_net_rr = 0.6 rejects a plan whose fee-adjusted RR is below 0.6.
    let mut low_rr = signal();
    low_rr["target"] = json!(1015.);
    let (actions, decision) = signal_decision(&strategy, low_rr);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "filtered_net_rr_plan");

    // target_atr > 3.5 rejects oversized targets; target_atr == 3.5 passes (105 / 30 = 3.5).
    let mut high_target_atr = signal();
    high_target_atr["target"] = json!(1106.);
    let (actions, decision) = signal_decision(&strategy, high_target_atr);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "target_atr_above_max");

    let mut exact_target_atr = signal();
    exact_target_atr["target"] = json!(1105.);
    assert_eq!(make_plan(exact_target_atr).requested_volume, 1);

    // without_atr_floor allows tight stop (risk/atr14 = 15/30 = 0.50 < 0.75) while keeping 10-tick & <=20% friction.
    let mut no_floor = signal();
    no_floor["stop"] = json!(985.);
    no_floor["risk"] = json!(15.);
    no_floor["target"] = json!(1035.);
    assert_eq!(make_plan(no_floor).requested_volume, 1);

    // Risk budget 600 yuan rejects > 600 yuan unit loss (70 * 10 = 700 > 600).
    let mut over_budget = signal();
    over_budget["stop"] = json!(930.);
    over_budget["risk"] = json!(70.);
    over_budget["target"] = json!(1100.);
    over_budget["warning_context"]["atr14"] = json!(40.);
    let (actions, decision) = signal_decision(&strategy, over_budget);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "risk_budget_exceeded");
}

#[test]
fn grade_and_s1_atr20_pct_gates_are_frozen_in_v2() {
    let strategy = P4Strategy::new(parameters()).unwrap();

    let mut grade_c = signal();
    grade_c["grade"] = json!("C级");
    let (actions, decision) = signal_decision(&strategy, grade_c);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "grade_not_allowed");

    // Same geometry and warning ATR14, only the S1-point ATR20 factor differs.
    let mut low = signal();
    low["s1_atr20"] = json!(2.99);
    let (actions, decision) = signal_decision(&strategy, low);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "s1_atr_pct_below_min");
    assert!((decision["values"]["s1_atr_pct"].as_f64().unwrap() - 0.00299).abs() < 1e-12);
    assert_eq!(decision["values"]["min_s1_atr_pct"], 0.003);

    let mut high = signal();
    high["s1_atr20"] = json!(3.0);
    let (actions, decision) = signal_decision(&strategy, high);
    match actions.as_slice() {
        [TradeIntent::Open(plan)] => {
            assert_eq!(plan.requested_volume, 1);
            assert_eq!(plan.evidence["candidate"]["s1_atr20"], 3.0);
            assert!(plan.evidence["p4"].get("atr_pct").is_none());
            assert!(plan.evidence["p4"].get("min_atr_pct").is_none());
        }
        other => panic!("expected open plan, got {other:?}, decision={decision}"),
    }
}

#[test]
fn soft_no_follow_tightens_stop_and_skips_p3_stall_while_keeping_time_exit() {
    let strategy = P4Strategy::new(parameters()).unwrap();
    for short in [false, true] {
        let sign = if short { -1. } else { 1. };
        let pos = position(short);
        let mut state = Value::Null;
        let bucket_start = parse_time("2026-11-12 09:30:00").unwrap();

        // Advance 4 completed 15m buckets after open_ts (09:16:00): no protection tightening yet.
        for idx in 0..4 {
            let ts = bucket_start + idx * 900;
            let intents = run(
                &strategy,
                StrategyEvent::BarClosed {
                    symbol: "PB0".into(),
                    timeframe: "candidate15m".into(),
                    timestamp: label(ts),
                    high: 1004.,
                    low: 996.,
                    close: 1001.,
                },
                &mut state,
                std::slice::from_ref(&pos),
                &[],
            );
            assert!(intents.is_empty());
        }

        // 5th completed bucket with first_mfe < 0.5R emits Protect to -0.60R (988 Long / 1012 Short).
        let intents = run(
            &strategy,
            StrategyEvent::BarClosed {
                symbol: "PB0".into(),
                timeframe: "candidate15m".into(),
                timestamp: label(bucket_start + 4 * 900),
                high: 1004.,
                low: 996.,
                close: 1000.,
            },
            &mut state,
            std::slice::from_ref(&pos),
            &[],
        );
        let expected_stop = 1000. + sign * (-0.60) * 20.;
        assert!(intents.iter().any(|intent| matches!(
            intent,
            TradeIntent::Protect { stop_price, .. }
            if (*stop_price - expected_stop).abs() < 1e-9
        )));
        assert!(!intents
            .iter()
            .any(|intent| matches!(intent, TradeIntent::Close { .. })));

        // Advance past bucket 12..14 up to 59: P3 stall must NOT trigger.
        let mut updated_pos = pos.clone();
        updated_pos.current_stop_price = expected_stop;
        for idx in 5..59 {
            let intents = run(
                &strategy,
                StrategyEvent::BarClosed {
                    symbol: "PB0".into(),
                    timeframe: "candidate15m".into(),
                    timestamp: label(bucket_start + idx * 900),
                    high: 1005.,
                    low: 995.,
                    close: 1000.,
                },
                &mut state,
                std::slice::from_ref(&updated_pos),
                &[],
            );
            assert!(!intents.iter().any(|intent| matches!(
                intent,
                TradeIntent::Close { reason, .. } if reason == "p3_stall"
            )));
        }

        // 60th completed bucket closes via time_exit.
        let intents = run(
            &strategy,
            StrategyEvent::BarClosed {
                symbol: "PB0".into(),
                timeframe: "candidate15m".into(),
                timestamp: label(bucket_start + 59 * 900),
                high: 1005.,
                low: 995.,
                close: 1000.,
            },
            &mut state,
            std::slice::from_ref(&updated_pos),
            &[],
        );
        assert!(intents.iter().any(|intent| matches!(
            intent,
            TradeIntent::Close { reason, volume: None, .. } if reason == "time_exit"
        )));
    }
}

#[test]
fn soft_no_follow_closes_immediately_if_quote_already_crossed_tightened_stop() {
    let strategy = P4Strategy::new(parameters()).unwrap();
    let pos = position(false);
    let mut state = Value::Null;
    let mut quotes = HashMap::new();
    quotes.insert("pb2701".into(), quote(987.));
    let cfg = ExecutionConfig::default();
    let bucket_start = parse_time("2026-11-12 09:30:00").unwrap();
    let mut final_intents = vec![];
    for idx in 0..5 {
        final_intents = strategy
            .on_event(
                &StrategyEvent::BarClosed {
                    symbol: "PB0".into(),
                    timeframe: "candidate15m".into(),
                    timestamp: label(bucket_start + idx * 900),
                    high: 1004.,
                    low: 996.,
                    close: 998.,
                },
                &StrategyContext {
                    instance_id: "test",
                    positions: std::slice::from_ref(&pos),
                    conditions: &[],
                    orders: &[],
                    account: None,
                    quotes: &quotes,
                    config: &cfg,
                    allow_entries: true,
                },
                &mut state,
            )
            .unwrap();
    }
    assert!(final_intents.iter().any(|intent| matches!(
        intent,
        TradeIntent::Close { reason, volume: None, .. } if reason == "no_follow_stop"
    )));
}

#[test]
fn two_stage_s1_lock_and_delayed_wide_trail_work_for_long_and_short() {
    let params = serde_json::to_value(parameters()).unwrap();
    for short in [false, true] {
        let sign = if short { -1. } else { 1. };

        // 1) 不再把不足 1R 的原生目标抬到 1R：原生目标原样保留。
        let mut p = position(short);
        let mut plan = make_plan(signal());
        plan.direction = if short {
            Direction::Short
        } else {
            Direction::Long
        };
        plan.target_price = Some(p.fill_price + sign * 0.6 * p.risk);
        assert_eq!(P4Exit.target_on_fill(&p, &plan), plan.target_price);
        plan.target_price = Some(p.fill_price + sign * 2.5 * p.risk);
        assert_eq!(P4Exit.target_on_fill(&p, &plan), plan.target_price);

        // 2) Before reaching target (say T = 2.5R), 1.8R+ peak does NOT trigger trailing or s1_lock.
        p.target_price = p.fill_price + sign * 50.; // 2.5R
        p.max_mfe_r = 1.9;
        let pre_target = P4Exit.on_quote(&p, &quote(1000. + sign * 38.), &params);
        assert_eq!(pre_target.stop, p.initial_stop_price);
        assert!(pre_target.close.is_none());

        // 3) Reaching S1 (1.5R = 30 pts) does NOT close at target; locks 0.70 * 30 = 21 pts.
        let mut p_s1 = position(short); // target = 1.5R (30 pts)
        let hit_s1 = P4Exit.on_quote(&p_s1, &quote(p_s1.target_price), &params);
        assert!(hit_s1.close.is_none());
        let expected_lock = 1000. + sign * 21.;
        assert_eq!(hit_s1.stop, expected_lock);

        // Pullback to s1_lock closes with "s1_lock".
        p_s1.current_stop_price = hit_s1.stop;
        p_s1.max_mfe_r = 1.5;
        let stopped_s1 = P4Exit.on_quote(&p_s1, &quote(expected_lock), &params);
        assert_eq!(stopped_s1.close.unwrap().0, "s1_lock");

        // 4) Continuation beyond 1.8R activates peak_r - 0.8R trail and closes with "trailing".
        p_s1.max_mfe_r = 2.5;
        let trailed = P4Exit.on_quote(&p_s1, &quote(1000. + sign * 50.), &params);
        let expected_trail = 1000. + sign * (2.5 - 0.8) * 20.;
        assert_eq!(trailed.stop, expected_trail);
        assert!(trailed.close.is_none());

        p_s1.current_stop_price = trailed.stop;
        let stopped_trail = P4Exit.on_quote(&p_s1, &quote(expected_trail), &params);
        assert_eq!(stopped_trail.close.unwrap().0, "trailing");
    }
}

#[test]
fn soft_no_follow_stop_is_preserved_as_no_follow_stop_reason_when_crossed() {
    let params = serde_json::to_value(parameters()).unwrap();
    for short in [false, true] {
        let sign = if short { -1. } else { 1. };
        let mut p = position(short);
        p.current_stop_price = 1000. + sign * (-12.); // -0.60R tightened stop
        let hit = P4Exit.on_quote(&p, &quote(p.current_stop_price), &params);
        assert_eq!(hit.close.unwrap().0, "no_follow_stop");
    }
}

#[test]
fn contract_expiry_and_delivery_month_guards_enforce_cutoffs() {
    let mut p = parameters();
    p.entry_cutoffs
        .insert("PB2701".into(), "2026-11-12 10:00:00".into());
    let strategy = P4Strategy::new(p).unwrap();
    let before = parse_time("2026-11-12 09:59:59").unwrap();
    assert_eq!(strategy.guard().contract_block("pb2701", before), None);
    assert_eq!(
        strategy.guard().contract_block("pb2701", before + 1),
        Some("contract_entry_cutoff")
    );
    assert_eq!(
        strategy.guard().contract_block("pb2611", before),
        Some("delivery_month")
    );
}

#[test]
fn v4_atr_ratio_gate_is_version_scoped_and_audited() {
    let r = StrategyRegistry::default();
    let mut p = parameters();
    p.min_atr_ratio = 1.0;
    let d = definition_v4(p.clone());
    r.validate(&d).unwrap();
    assert_eq!(d.code_version, V4);
    assert_eq!(d.exit_policy, AK_EXIT);
    assert_eq!(d.parameters["min_atr_ratio"], 1.0);
    for key in V2_EXIT_PARAMETERS {
        assert!(d.parameters.get(key).is_none());
    }

    // V2/V3 cannot opt into the V4 gate.
    let mut legacy = definition_v3(parameters());
    legacy.parameters["min_atr_ratio"] = json!(1.0);
    assert!(r.validate(&legacy).is_err());
    let mut legacy_v2 = definition(parameters());
    legacy_v2.parameters["min_atr_ratio"] = json!(1.0);
    assert!(r.validate(&legacy_v2).is_err());

    let strategy = P4Strategy::for_version(p.clone(), V4).unwrap();
    let mut low = signal();
    low["atr_ratio"] = json!(0.95);
    let (actions, decision) = signal_decision(&strategy, low);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "atr_ratio_below_min");
    assert_eq!(decision["values"]["atr_ratio"], 0.95);
    assert_eq!(decision["values"]["min_atr_ratio"], 1.0);

    let mut missing = signal();
    missing.as_object_mut().unwrap().remove("atr_ratio");
    let (actions, decision) = signal_decision(&strategy, missing);
    assert!(actions.is_empty());
    assert_eq!(decision["reason"], "atr_ratio_unavailable");

    let mut ok = signal();
    ok["atr_ratio"] = json!(1.05);
    let (actions, decision) = signal_decision(&strategy, ok);
    assert!(matches!(actions.first(), Some(TradeIntent::Open(_))), "{decision}");

    // V3 stays unchanged even when a low ratio is present, and still records it for shadow stats.
    let v3 = P4Strategy::for_version(parameters(), V3).unwrap();
    let mut shadow = signal();
    shadow["atr_ratio"] = json!(0.5);
    let (actions, decision) = signal_decision(&v3, shadow);
    assert!(matches!(actions.first(), Some(TradeIntent::Open(_))), "{decision}");
    assert_eq!(decision["values"]["atr_ratio"], 0.5);
    assert_eq!(decision["values"]["min_atr_ratio"], 0.0);

    // min_atr_ratio=0 means record-only, never reject for ratio.
    let mut shadow_v4 = parameters();
    shadow_v4.min_atr_ratio = 0.0;
    let strategy = P4Strategy::for_version(shadow_v4, V4).unwrap();
    let mut low = signal();
    low["atr_ratio"] = json!(0.2);
    let (actions, _) = signal_decision(&strategy, low);
    assert!(matches!(actions.first(), Some(TradeIntent::Open(_))));

    // Range validation.
    for bad in [-0.1, 5.1, f64::NAN] {
        let mut bad_p = parameters();
        bad_p.min_atr_ratio = bad;
        assert!(P4Strategy::for_version(bad_p, V4).is_err());
    }
}
