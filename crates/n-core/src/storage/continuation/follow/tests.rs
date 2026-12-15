use super::*;
use serde_json::json;

#[tokio::test]
async fn continuation_live_freezes_before_instances_ignores_future_and_history() -> Result<()> {
    use sea_orm::{EntityTrait, IntoActiveModel};
    let db = crate::storage::connect(std::path::Path::new(":memory:")).await?;
    let fixture: Value =
        serde_json::from_str(include_str!("../../../quality/fixtures/four-signals.json"))?;
    let mut e: Event = serde_json::from_value(fixture["cases"][0]["event"].clone())?;
    e.state = "pending".into();
    e.symbol = "EB0".into();
    e.direction = "up".into();
    let start = parse_time("2026-12-14 09:00:00")?;
    let times: Vec<_> = (0..3)
        .flat_map(|i| schedule("EB0", start + i * 86400))
        .collect();
    let now = times[14];
    e.warning_ts = label(now);
    e.s0_ts = label(times[5]);
    e.s1_ts = label(times[10]);
    e.s2_ts = label(times[13]);
    e.s0_price = 970.;
    e.s1_price = 1010.;
    e.s2_price = 1000.;
    e.entry = 1005.;
    e.a_move = 40.;
    e.b_move = 10.;
    e.a_bars = 6;
    e.b_bars = 3;
    pattern_events::Entity::insert(e.clone().into_active_model())
        .exec(&db)
        .await?;
    let mut bars = vec![];
    for (i, &end) in times.iter().take(16).enumerate() {
        let high = if end > now { 2000. } else { 1010. };
        for offset in [600, 300, 0] {
            db.execute(sql(
                "INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source)
                VALUES('EB0','5m',?,1000,?,1000,1000,100,0,'raw')",
                vec![label(end - offset).into(), high.into()],
            ))
            .await?;
        }
        let x = 1000. + i as f64;
        bars.push(Bar {
            dt: DT::from_bar_ts(&label(end)).unwrap(),
            open: x,
            close: x,
            high: x + if i <= 10 { 4. } else { 2. },
            low: x,
            volume: if i <= 10 { 200. } else { 50. },
            hold: 0.,
            rollover: false,
        });
    }
    let events = std::slice::from_ref(&e);
    observe_at(&db, &e, &bars, now + 121).await;
    repo::set_settings(
        &db,
        &HashMap::from([("signal_origin".into(), "historical_rebuild".into())]),
    )
    .await?;
    observe_at(&db, &e, &bars, now).await;
    assert!(display(&db, events).await.is_empty());
    repo::set_settings(
        &db,
        &HashMap::from([("signal_origin".into(), "live".into())]),
    )
    .await?;
    observe_at(&db, &e, &bars, now + 1).await;
    let got = display(&db, events).await;
    let c = &got[&e.id];
    assert_eq!(c.group, "candidate");
    assert_eq!(c.atr14, Some(10.));
    assert_eq!(c.efficiency, Some(1.));
    assert_eq!(c.volume_ratio, Some(0.25));
    assert_eq!(c.volatility_ratio, Some(0.5));
    assert!(c.follow.is_none());
    Ok(())
}

fn warning() -> Warning {
    Warning {
        id: 1,
        created: "".into(),
        key: "".into(),
        symbol: "EB0".into(),
        dir: "down".into(),
        ts: "2026-12-14 10:15:00".into(),
        shape: Continuation {
            atr14: Some(10.),
            s1: 100.,
            ..Default::default()
        },
    }
}

#[test]
fn continuation_group_uses_planned_space_and_unrounded_boundaries() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../quality/fixtures/four-signals.json")).unwrap();
    let mut e: Event = serde_json::from_value(fixture["cases"][0]["event"].clone()).unwrap();
    e.direction = "up".into();
    e.s1_price = 110.;
    e.entry = 100.;
    e.a_move = 36.;
    e.b_move = 12.;
    e.a_bars = 9;
    e.b_bars = 6;
    assert_eq!(shape(&e, &[], Some(10.), 0).group, "candidate");
    e.b_move += 0.000001;
    assert_eq!(shape(&e, &[], Some(10.), 0).group, "control");
    e.entry = 99.;
    assert_eq!(shape(&e, &[], Some(10.), 0).group, "regular");
    e.entry = 111.;
    assert_eq!(shape(&e, &[], Some(10.), 0).group, "unavailable");
    e.direction = "down".into();
    e.b_move = 10.;
    assert_eq!(shape(&e, &[], Some(10.), 0).group, "candidate");
    assert_eq!(shape(&e, &[], None, 0).group, "unavailable");
    assert_eq!(shape(&e, &[], Some(0.), 0).group, "unavailable");
}

#[test]
fn continuation_window_crosses_breaks_keeps_closes_after_exit_and_repairs_gaps() {
    let w = warning();
    let s = schedule("EB0", parse_time(&w.ts).unwrap());
    assert_eq!(label(s[0]), "2026-12-14 10:45:00");
    assert_eq!(label(s[4]), "2026-12-14 13:45:00");
    let mut f = ContinuationFollow {
        trade: Some(ContinuationTrade {
            exit_ts: Some(label(s[0] - 30)),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut raw = Vec::new();
    for (i, t) in s.iter().enumerate() {
        for m in [600, 300, 0] {
            let x = if i == 1 || i == 7 { 90. } else { 99. };
            raw.push(Kline {
                datetime: label(t - m),
                open: x,
                high: x,
                low: x,
                close: x,
                hold: 0.,
                volume: 0.,
            });
        }
    }
    update_window(&w, &mut f, &s, s[0] + 29, &raw);
    assert_eq!(f.window, "waiting");
    assert!(f.closes.is_empty());
    let mut gap = raw.clone();
    gap.remove(7);
    update_window(&w, &mut f, &s, s[7] + 240, &gap);
    assert_eq!(f.window, "missing");
    assert_eq!(f.closes.len(), 7);
    let mut f: ContinuationFollow =
        serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
    update_window(&w, &mut f, &s, s[7] + 300, &raw);
    assert_eq!(f.window, "complete");
    assert_eq!(f.closes.len(), 8);
    assert_eq!(f.first_hit, Some(2));
    assert_eq!(f.eighth, Some(1.));
    assert_eq!(f.hit_timing.as_deref(), Some("after_exit"));
    update_window(&w, &mut f, &s, s[7] + 900, &[]);
    assert_eq!(f.closes.len(), 8);
    assert_eq!(f.max_extension, Some(1.));
    assert_eq!(market_symbol("EB0", Some("DCE")), None);
    assert_eq!(
        market_symbol("eb2701", Some("DCE")).as_deref(),
        Some("DCE.eb2701")
    );
}

#[test]
fn continuation_records_concurrent_failures_and_distinguishes_no_evidence() {
    let v = json!({"planned_net_rr":0.2,"min_net_rr":0.6,"grade":"C级","require_grade_ab":true,
    "risk_atr":3,"max_risk_atr":2.5,"s1_atr_pct":0.002,"min_s1_atr_pct":0.003,"s1_atr20":1.});
    assert_eq!(
        failures(&v, &Value::Null, "grade_not_allowed"),
        [
            "grade_not_allowed",
            "s1_atr_pct_below_min",
            "atr_out_of_range",
            "filtered_net_rr_plan"
        ]
    );
    assert!(failures(&Value::Null, &Value::Null, "").is_empty());
    let w = warning();
    assert!(!matches_event(
        &w,
        Some(1),
        "1",
        "EB0",
        "down",
        "2026-12-14 10:30:00"
    ));
    assert!(matches_event(&w, Some(1), "1", "EB0", "down", &w.ts));
}

#[test]
fn continuation_split_exits_use_total_risk_and_confirmed_costs() {
    let leg:TradeRecord=serde_json::from_value(json!({
       "id":"trade1","condition_order_id":"order","symbol":"EB0","instrument_id":"eb2701","direction":"down",
       "tier":"small","volume":1,"fill_price":105.,"exit_price":95.,"risk":10.,"initial_stop_price":115.,
       "target_price":95.,"open_ts":"2026-12-14 10:45:11","exit_ts":"2026-12-14 11:01:00",
       "exit_reason":"target_1r","realized_pnl_pts":10.,"realized_pnl_amount":50.,"r_multiple":1.,
       "bars_held":1,"max_mfe_r":1.1,"max_mae_r":0.3
    })).unwrap();
    let mut second = leg.clone();
    second.id = "trade2".into();
    second.exit_price = 85.;
    second.realized_pnl_amount = 100.;
    second.max_mfe_r = 2.1;
    let t = aggregate(
        &warning(),
        None,
        &[&leg, &second],
        5.,
        Some(500),
        &candidates::Parameters::reference_snapshot().fees,
    )
    .unwrap();
    assert_eq!(t.volume, 2);
    assert_eq!(t.risk_cash, Some(100.));
    assert_eq!(t.peak, 84.);
    assert_eq!(t.net, Some(145.));
    assert_eq!(t.net_r, Some(1.45));
    assert!(t.included);
}
