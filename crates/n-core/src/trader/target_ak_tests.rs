use super::*;
use crate::fetch::kline::Kline;

fn ts(time: &str) -> i64 {
    candidates::parse_time(&format!("2026-10-16 {time}")).unwrap()
}

fn bar(at: i64, open: f64, close: f64) -> Kline {
    Kline {
        datetime: candidates::label(at),
        open,
        high: open.max(close) + 1.,
        low: open.min(close) - 1.,
        close,
        volume: 10.,
        hold: 1.,
    }
}

async fn position(
    counter: &Counter,
    version: &str,
    sign: f64,
    space: f64,
) -> (ExecutionEngine, Arc<ReplayClock>, String, Value, Value) {
    let mut engine = counter.engine(ExecutionMode::FullAuto, 1);
    let at = ts("10:00:00");
    let clock = Arc::new(ReplayClock::new(at));
    engine.clock = clock.clone();
    let params = parameters(ExitMode::FixedS1);
    let def = match version {
        p3::V6 => p3::definition_v6(params),
        p3::V5 => p3::definition_v5(params),
        _ => {
            let mut p = candidates::Parameters::reference_snapshot();
            p.fees = params.fees;
            candidates::definition_v3(candidates::P2, p)
        }
    };
    let mut cfg = engine.get_config().await;
    cfg.exit_offset_ticks = 0;
    engine.configure_strategy(def, cfg).await.unwrap();
    ready(&engine, vec![], vec![]).await;
    let mut payload = signal("target-ak", sign < 0., 20., space);
    let warning = candidates::label(at - 900);
    payload["created_at_epoch"] = json!(at);
    payload["warning_ts"] = json!(warning);
    payload["warning_context"]["as_of"] = json!(warning);
    payload["grade"] = json!("A级");
    payload["s1_atr20"] = json!(3.);
    send(&engine, payload).await;
    quote(&engine, 1000.).await;
    clock.advance(at + 1).unwrap();
    age(&engine).await;
    quote(&engine, 1000. + sign).await;
    let open = counter.inserts()[0].clone();
    let mut filled = trade(&open, "open", 1, 1000. + 2. * sign);
    filled["trade_time"] = json!("10:00:02");
    let opened = order(&open, "all_traded", 1);
    clock.advance(at + 2).unwrap();
    ready(&engine, vec![opened.clone()], vec![filled.clone()]).await;
    let pos = engine.list_positions().await.remove(0);
    assert_eq!(pos.open_ts, "2026-10-16 10:00:02");
    (engine, clock, pos.id, opened, filled)
}

async fn before_open(e: &ExecutionEngine, clock: &ReplayClock) {
    clock.advance(ts("15:00:01")).unwrap();
    e.on_target_ak_history("SHFE.pb2611", &[bar(ts("15:00:00"), 1000., 1000.)])
        .await
        .unwrap();
    clock.advance(ts("21:00:00")).unwrap();
}

#[tokio::test]
async fn live_ak_uses_closed_bars_tightens_only_and_survives_restart() {
    for sign in [1., -1.] {
        let c = Counter::new();
        let (e, clock, id, opened, fill) = position(&c, p3::V6, sign, 36.).await;
        assert!(e.target_ak_history_symbols().await.contains("SHFE.pb2611"));
        before_open(&e, &clock).await;
        let open = ts("21:00:00");
        let price = |points: f64| 1000. + points * sign;
        quote(&e, price(30.)).await;
        clock.advance(open + 60).unwrap();
        age(&e).await;
        quote(&e, price(36.)).await;
        assert!(!e.state.lock().await.closes.contains_key(&id));
        assert_eq!(c.inserts().len(), 1);
        assert_eq!(e.comparison_summary().await["p3_ak"][&id], "waiting");
        drop(e);
        let mut e = c.engine(ExecutionMode::FullAuto, 1);
        e.clock = clock.clone();
        clock.advance(open + 61).unwrap();
        ready(&e, vec![opened], vec![fill]).await;
        age(&e).await;
        quote(&e, price(42.)).await;
        assert!(!e.state.lock().await.closes.contains_key(&id));
        let bars = [
            bar(open + 300, price(30.), price(48.)),
            bar(open + 600, price(48.), price(45.)),
            bar(open + 900, price(45.), price(44.)),
            bar(open + 1200, price(51.), price(50.)),
        ];
        for (seconds, stop) in [(599, -20.), (600, 43.), (900, 43.), (1200, 48.)] {
            clock.advance(open + seconds).unwrap();
            e.on_target_ak_history("SHFE.pb2611", &bars).await.unwrap();
            assert_eq!(e.list_positions().await[0].current_stop_price, price(stop));
        }
        assert_eq!(e.comparison_summary().await["p3_ak"][&id], "protected");
        quote(&e, price(48.)).await;
        assert_eq!(e.state.lock().await.closes[&id].reason, "ak_stop");
        assert_eq!(c.inserts().len(), 2);
    }
}

#[tokio::test]
async fn pre_trigger_data_loss_falls_back_to_s1_and_post_trigger_keeps_original_stop() {
    for mode in ["late", "no_close", "gap", "armed"] {
        let c = Counter::new();
        let (e, clock, id, _, _) = position(&c, p3::V6, 1., 36.).await;
        let start = ts("21:00:00");
        if mode == "no_close" {
            clock.advance(start).unwrap();
        } else {
            before_open(&e, &clock).await;
        }
        if mode == "late" {
            clock.advance(start + 3).unwrap();
        }
        quote(&e, 1030.).await;
        if mode == "gap" {
            e.shadow_quote_gap(None).await.unwrap();
        }
        clock.advance(start + 4).unwrap();
        quote(&e, 1036.).await;
        if mode == "armed" {
            assert!(!e.state.lock().await.closes.contains_key(&id));
            clock.advance(start + 300).unwrap();
            e.on_target_ak_history("SHFE.pb2611", &[bar(start + 300, 1030., 1030.)])
                .await
                .unwrap();
            assert_eq!(e.list_positions().await[0].current_stop_price, 980.);
            quote(&e, 980.).await;
            assert_eq!(e.state.lock().await.closes[&id].reason, "stop");
        } else {
            assert_eq!(e.state.lock().await.closes[&id].reason, "target_s1");
        }
    }
}

#[tokio::test]
async fn p2_discontinuous_or_slow_tape_does_not_count_as_impulse() {
    for (step, last) in [(20, 1020.), (10, 1032.)] {
        let c = Counter::new();
        let (e, clock, id, _, _) = position(&c, candidates::P2, 1., 36.).await;
        let at = ts("10:05:00");
        for offset in (-60..0).step_by(step) {
            clock.advance(at + offset).unwrap();
            quote(&e, last).await;
        }
        clock.advance(at).unwrap();
        quote(&e, 1036.).await;
        assert_eq!(e.state.lock().await.closes[&id].reason, "target_s1");
        assert_eq!(e.comparison_summary().await["p2_ak"]["impulse"]["count"], 0);
    }
}

#[tokio::test]
async fn p2_shadow_gap_invalidates_only_the_affected_contract() {
    let c = Counter::new();
    let (e, clock, _, _, _) = position(&c, candidates::P2, -1., 36.).await;
    before_open(&e, &clock).await;
    quote(&e, 970.).await;
    clock.advance(ts("21:00:04")).unwrap();
    quote(&e, 964.).await;
    assert_eq!(
        e.comparison_summary().await["p2_ak"]["opening"]["active"],
        1
    );
    for (contract, invalid) in [("FU2611", 0), ("PB2611", 1)] {
        e.quote_queue_gap(&HashMap::from([(contract.to_owned(), ts("21:00:05"))]))
            .await
            .unwrap();
        let stats = e.comparison_summary().await;
        assert_eq!(stats["p2_ak"]["opening"]["invalid"], invalid);
        assert_eq!(stats["p2_ak"]["opening"]["paired"], 0);
    }
}

#[test]
fn p2_shadow_respects_friday_night_cutoff() {
    let params = candidates::Parameters::reference_snapshot();
    let at = candidates::parse_time("2026-10-17 00:50:00").unwrap();
    assert_eq!(params.shadow_deadline("pb2611", ts("10:00:02")), Some(at));
}

#[test]
fn p2_shadow_deadline_uses_holiday_flat_time() {
    let params = candidates::Parameters::reference_snapshot();
    let opened = candidates::parse_time("2026-09-30 10:00:02").unwrap();
    let at = candidates::parse_time("2026-09-30 14:45:00").unwrap();
    assert_eq!(params.shadow_deadline("pb2611", opened), Some(at));
}

#[tokio::test]
async fn p2_shadow_deadline_closes_after_original_without_extra_orders() {
    let c = Counter::new();
    let (e, clock, id, opened, filled) = position(&c, candidates::P2, 1., 36.).await;
    before_open(&e, &clock).await;
    quote(&e, 1030.).await;
    clock.advance(ts("21:00:04")).unwrap();
    quote(&e, 1036.).await;
    assert_eq!(e.state.lock().await.closes[&id].reason, "target_s1");
    let close = c.inserts()[1].clone();
    let mut exit = trade(&close, "actual", 1, 1036.);
    exit["trade_time"] = json!("21:00:04");
    ready(
        &e,
        vec![opened, order(&close, "all_traded", 1)],
        vec![filled, exit],
    )
    .await;
    clock.advance(ts("23:00:00")).unwrap();
    quote(&e, 1040.).await;
    assert_eq!(
        e.comparison_summary().await["p2_ak"]["opening"]["active"],
        1
    );
    // The original holding calendar ends the shadow even though its stop is
    // never touched; no additional order may be sent.
    let deadline = candidates::parse_time("2026-10-17 00:50:00").unwrap();
    clock.advance(deadline).unwrap();
    quote(&e, 1040.).await;
    let stats = e.comparison_summary().await["p2_ak"]["opening"].clone();
    assert_eq!(stats["paired"], 1, "{stats}");
    assert_eq!(stats["active"], 0);
    assert_eq!(stats["delta_yuan"], 15.);
    assert!(e.target_ak_history_symbols().await.is_empty());
    assert_eq!(c.inserts().len(), 2);
}

#[tokio::test]
async fn late_history_keeps_protection_and_checks_recovered_stop_against_fresh_book() {
    let c = Counter::new();
    let (e, clock, id, _, _) = position(&c, p3::V6, 1., 36.).await;
    before_open(&e, &clock).await;
    let start = ts("21:00:00");
    quote(&e, 1030.).await;
    clock.advance(start + 4).unwrap();
    quote(&e, 1036.).await;
    clock.advance(start + 421).unwrap();
    e.on_target_ak_history("SHFE.pb2611", &[]).await.unwrap();
    assert_eq!(e.comparison_summary().await["p3_ak"][&id], "late");
    assert_eq!(e.list_positions().await[0].current_stop_price, 980.);
    quote(&e, 1025.).await;
    e.on_target_ak_history("SHFE.pb2611", &[bar(start + 300, 1030., 1029.)])
        .await
        .unwrap();
    assert_eq!(e.list_positions().await[0].current_stop_price, 1027.);
    assert_eq!(e.state.lock().await.closes[&id].reason, "ak_stop");
}

#[tokio::test]
async fn ordinary_targets_remain_fixed() {
    for (version, first, delay, space, reason) in [
        (p3::V5, 1030., 4, 36., "target_s1"),
        (p3::V6, 1036., 0, 36., "target_s1"),
        (p3::V6, 999., 4, 36., "target_s1"),
        (p3::V6, 1030., 61, 36., "target_s1"),
        (p3::V6, 1020., 4, 24., "target_1r"),
    ] {
        let c = Counter::new();
        let (e, clock, id, _, _) = position(&c, version, 1., space).await;
        before_open(&e, &clock).await;
        quote(&e, first).await;
        if delay > 0 {
            clock.advance(ts("21:00:00") + delay).unwrap();
            quote(&e, 1000. + space).await;
        }
        assert_eq!(e.state.lock().await.closes[&id].reason, reason);
        assert!(e.state.lock().await.target_ak.is_empty());
    }
}

#[tokio::test]
async fn p2_separates_open_and_impulse_and_only_closes_the_real_trade_once() {
    for lane in ["opening", "impulse"] {
        let c = Counter::new();
        let (e, clock, id, opened, filled) = position(&c, candidates::P2, 1., 36.).await;
        let start = if lane == "opening" {
            before_open(&e, &clock).await;
            quote(&e, 1030.).await;
            ts("21:00:00")
        } else {
            let t = ts("10:05:00");
            for offset in (-60..=0).step_by(10) {
                clock.advance(t + offset).unwrap();
                quote(&e, 1028.).await;
            }
            t
        };
        clock.advance(start + 4).unwrap();
        age(&e).await;
        quote(&e, 1036.).await;
        assert_eq!(e.state.lock().await.closes[&id].reason, "target_s1");
        let close = c.inserts()[1].clone();
        let mut exit = trade(&close, "actual", 1, 1036.);
        exit["trade_time"] = json!(if lane == "opening" {
            "21:00:04"
        } else {
            "10:05:04"
        });
        ready(
            &e,
            vec![opened, order(&close, "all_traded", 1)],
            vec![filled, exit],
        )
        .await;
        assert!(e
            .requested_contracts()
            .await
            .iter()
            .any(|s| s.eq_ignore_ascii_case("pb2611")));
        assert!(e.target_ak_history_symbols().await.contains("SHFE.pb2611"));
        clock.advance(start + 300).unwrap();
        e.on_target_ak_history("SHFE.pb2611", &[bar(start + 300, 1050., 1046.)])
            .await
            .unwrap();
        quote(&e, 1044.).await;
        let stats = e.comparison_summary().await["p2_ak"].clone();
        assert_eq!(stats[lane]["paired"], 1, "{stats}");
        assert_eq!(stats[lane]["better"], 1);
        assert_eq!(stats[lane]["delta_yuan"], 35.);
        assert_eq!(
            stats[if lane == "opening" {
                "impulse"
            } else {
                "opening"
            }]["count"],
            0
        );
        assert!(e.target_ak_history_symbols().await.is_empty());
        assert_eq!(c.inserts().len(), 2);
    }
}
