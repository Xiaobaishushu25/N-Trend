use super::*;
use crate::analyze::model::{Bar, DT};
use crate::trader::key_zone::{self, Routed};

const TS: &str = "2026-10-16 10:00:00";
fn row(kind: &str) -> Routed {
    Routed {
        signal: crate::analyze::zone::Candidate {
            symbol: "PB0".into(),
            key: format!("PB0/{TS}/{kind}"),
            warning_ts: TS.into(),
            entry: 1000.,
            stop: 980.,
            tick: 1.,
            short: false,
            band: None,
            zone: Some([989, 993]),
            visit: Some(480),
            kind: kind.into(),
        },
        quote_at: candidates::parse_time(TS).unwrap(),
        contract: "pb2611".into(),
        age: 0,
    }
}
async fn setup(counter: &Counter) -> (ExecutionEngine, Arc<ReplayClock>, String) {
    let clock = Arc::new(ReplayClock::new(candidates::parse_time(TS).unwrap() + 1));
    let e = counter
        .engine(ExecutionMode::FullAuto, 3)
        .with_clock(clock.clone());
    e.bind("test", "test").await.unwrap();
    let cfg = e.get_config().await;
    let rev = e.definition().await.revision;
    e.pause(false).await.unwrap();
    assert!(e
        .configure_account(key_zone::definition(), cfg.clone(), None, Some(&rev))
        .await
        .is_err());
    e.pause(true).await.unwrap();
    e.configure_account(key_zone::definition(), cfg.clone(), None, Some(&rev))
        .await
        .unwrap();
    assert!(e
        .configure_account(key_zone::definition(), cfg, None, Some(&rev))
        .await
        .is_err());
    let d = e.definition().await;
    assert!(!d.accepts_source("n_pattern"));
    e.pause(false).await.unwrap();
    ready(&e, vec![], vec![]).await;
    (e, clock, d.revision)
}
#[tokio::test]
async fn zone_switch_window_restart_and_age() {
    let c = Counter::new();
    let (e, clock, rev) = setup(&c).await;
    e.apply_zone_window("stale", 0, &[row("D")]).await.unwrap();
    e.apply_zone_window(&rev, 0, &[row("RE1")]).await.unwrap();
    assert!(e.list_conditions().await.is_empty());
    for _ in 0..2 {
        e.apply_zone_window(&rev, 0, &[row("D"), row("RC5")])
            .await
            .unwrap();
    }
    let orders = e.list_conditions().await;
    assert_eq!(orders.len(), 1);
    assert!(orders[0].origin.signal_id.ends_with("/D"));
    assert_eq!(orders[0].volume, 1);
    drop(e);
    let e = c.engine(ExecutionMode::FullAuto, 3).with_clock(clock);
    e.bind("test", "test").await.unwrap();
    ready(&e, vec![], vec![]).await;
    assert!(e.state.lock().await.zone_checks.is_empty());
    e.apply_zone_window(&rev, 0, &[row("D")]).await.unwrap();
    assert_eq!(e.list_conditions().await.len(), 1);
    e.pause(true).await.unwrap();
    let cfg = e.get_config().await;
    assert!(e
        .configure_account(StrategyDefinition::default(), cfg.clone(), None, Some(&rev))
        .await
        .is_err());
    e.reconcile_entry_age(
        "PB0",
        &["2026-10-16 10:15:00".into(), "2026-10-16 10:45:00".into()],
    )
    .await
    .unwrap();
    assert_eq!(e.list_conditions().await[0].state, ConditionState::Expired);
    e.configure_account(StrategyDefinition::default(), cfg, None, Some(&rev))
        .await
        .unwrap();
    assert!(e.paused().await);
    assert!(c.inserts().is_empty());
}

#[tokio::test]
async fn zone_real_fill_structural_protection() {
    let c = Counter::new();
    let (e, clock, rev) = setup(&c).await;
    e.apply_zone_window(&rev, 0, &[row("D")]).await.unwrap();
    quote(&e, 1000.).await;
    assert!(c.inserts().is_empty());
    let at = candidates::parse_time(TS).unwrap();
    clock.advance(at + 2).unwrap();
    age(&e).await;
    quote(&e, 1001.).await;
    assert_eq!(c.inserts().len(), 1, "{:?}", e.list_conditions().await);
    let open = c.inserts()[0].clone();
    let mut filled = trade(&open, "open", 1, 1002.);
    filled["trade_time"] = json!("10:00:03");
    clock.advance(at + 3).unwrap();
    ready(&e, vec![order(&open, "all_traded", 1)], vec![filled]).await;
    let pos = e.list_positions().await.remove(0);
    assert_eq!(pos.initial_stop_price, 980.);
    quote(&e, 1026.).await;
    assert_eq!(c.inserts().len(), 1);
    clock.advance(at + 901).unwrap();
    let bars = vec![Bar {
        dt: DT::from_bar_ts("2026-10-16 10:15:00").unwrap(),
        open: 1001.,
        high: 1029.,
        low: 999.,
        close: 1026.,
        volume: 1.,
        hold: 1.,
        rollover: false,
    }];
    e.zone_protection("PB0", Arc::new(bars)).await.unwrap();
    assert_eq!(e.list_positions().await[0].current_stop_price, 998.);
    age(&e).await;
    quote(&e, 997.).await;
    assert_eq!(c.inserts().len(), 2);
}

#[tokio::test]
async fn zone_recovery_overprice_and_confirmed_stop_retry() {
    let c = Counter::new();
    let (e, clock, rev) = setup(&c).await;
    let at = candidates::parse_time(TS).unwrap();
    e.apply_zone_window(&rev, 0, &[row("R")]).await.unwrap();
    quote(&e, 1010.).await;
    age(&e).await;
    quote(&e, 1010.).await;
    assert!(c.inserts().is_empty());
    clock.advance(at + 17).unwrap();
    quote(&e, 1000.).await;
    assert!(c.inserts().is_empty());
    let mut a = row("R");
    a.quote_at = at + 17;
    e.apply_zone_window(&rev, 0, &[a]).await.unwrap();
    quote(&e, 1000.).await;
    clock.advance(at + 18).unwrap();
    age(&e).await;
    quote(&e, 1001.).await;
    assert_eq!(c.inserts().len(), 1, "{:?}", e.list_conditions().await);
    let open = c.inserts()[0].clone();
    let mut buy = trade(&open, "open", 1, 1002.);
    buy["trade_time"] = json!("10:00:19");
    clock.advance(at + 19).unwrap();
    ready(&e, vec![order(&open, "all_traded", 1)], vec![buy.clone()]).await;
    clock.advance(at + 121).unwrap();
    age(&e).await;
    quote(&e, 979.).await;
    let close = c.inserts()[1].clone();
    let mut sell = trade(&close, "close", 1, 978.);
    sell["trade_time"] = json!("10:02:02");
    clock.advance(at + 122).unwrap();
    ready(
        &e,
        vec![
            order(&open, "all_traded", 1),
            order(&close, "all_traded", 1),
        ],
        vec![buy, sell],
    )
    .await;
    let parent = e.get_trade_history().await.remove(0);
    assert_eq!(parent.exit_reason, "stop");
    clock.advance(at + 901).unwrap();
    let mut retry = row("RE1");
    retry.signal.warning_ts = "2026-10-16 10:15:00".into();
    retry.signal.key = format!("PB0/{}/RE1", retry.signal.warning_ts);
    retry.quote_at = at + 901;
    retry.signal.visit = Some(481);
    e.apply_zone_window(&rev, 0, std::slice::from_ref(&retry))
        .await
        .unwrap();
    assert_eq!(e.list_conditions().await.len(), 1);
    retry.signal.visit = Some(480);
    for _ in 0..2 {
        e.apply_zone_window(&rev, 0, std::slice::from_ref(&retry))
            .await
            .unwrap();
    }
    let orders = e.list_conditions().await;
    assert_eq!(orders.len(), 2);
    let child = orders
        .iter()
        .find(|o| o.origin.signal_id == retry.signal.key)
        .unwrap();
    assert_eq!(
        child.frozen.as_ref().unwrap().plan.evidence["parent"],
        parent.id
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn zone_all_accounts_share_immutable_window() {
    let symbols = crate::fetch::kline::parse_symbol_list(include_str!("../../../../symbols.txt"));
    let rows = symbols
        .iter()
        .map(|symbol| {
            let mut a = row("D");
            a.contract = format!("{}2701", symbol.trim_end_matches('0'));
            a.signal.symbol = symbol.clone();
            a.signal.key = format!("{symbol}/{TS}/D");
            a
        })
        .collect::<Vec<_>>();
    let mut accounts = Vec::new();
    for _ in 0..6 {
        let c = Counter::new();
        let (e, _, rev) = setup(&c).await;
        accounts.push((c, e, rev))
    }
    let start = std::time::Instant::now();
    let mut jobs = tokio::task::JoinSet::new();
    let rows = Arc::new(rows);
    for (c, e, rev) in accounts {
        let rows = rows.clone();
        jobs.spawn(async move {
            for _ in 0..50 {
                e.apply_zone_window(&rev, 0, &rows).await.unwrap();
            }
            assert_eq!(e.list_conditions().await.len(), rows.len());
            assert!(c.inserts().is_empty());
        });
    }
    while let Some(r) = jobs.join_next().await {
        r.unwrap()
    }
    eprintln!(
        "zone accounts=6 symbols={} windows=50 elapsed_ms={}",
        symbols.len(),
        start.elapsed().as_millis()
    );
}

#[tokio::test]
async fn zone_cancel_does_not_revive_secondary_and_correction_revokes_lease() {
    let counter = Counter::new();
    let (e, _, rev) = setup(&counter).await;
    e.apply_zone_window(&rev, 0, &[row("D"), row("RC5")])
        .await
        .unwrap();
    let o = e.list_conditions().await.remove(0);
    let mut changed = row("D");
    changed.signal.band = Some([1060, 1070]);
    e.apply_zone_window(&rev, 0, &[changed]).await.unwrap();
    assert!(e.state.lock().await.zone_checks.is_empty());
    assert!(e.cancel_condition(&o.id).await.unwrap());
    e.apply_zone_window(&rev, 0, &[row("D"), row("RC5")])
        .await
        .unwrap();
    assert_eq!(e.list_conditions().await.len(), 1);
    assert!(e.state.lock().await.zone_checks.is_empty());
}
