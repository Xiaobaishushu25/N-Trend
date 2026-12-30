use super::*;
use crate::{fetch::kline::Kline, storage::entities::pattern_events};
use replay::{run, run_with_policy, CalendarInput, EligibilityPolicy};
use std::collections::{BTreeMap, HashSet};

fn event() -> pattern_events::Model {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../quality/fixtures/four-signals.json")).unwrap();
    let mut e: pattern_events::Model =
        serde_json::from_value(fixture["cases"][0]["event"].clone()).unwrap();
    e.id = 1;
    e.symbol = "RB0".into();
    e.direction = "up".into();
    e.warning_ts = "2026-01-05 09:45:00".into();
    e.detected_at = e.warning_ts.clone();
    e.entry = 100.;
    e.stop = 90.;
    e.risk = 10.;
    e.target = 130.;
    e.entry_score = 4.;
    e
}
fn bar(time: &str, o: f64, h: f64, l: f64, c: f64) -> Kline {
    Kline {
        datetime: format!("2026-01-05 {time}:00"),
        open: o,
        high: h,
        low: l,
        close: c,
        volume: 100.,
        hold: 1000.,
    }
}
fn calendar() -> CalendarInput {
    CalendarInput {
        days: BTreeMap::from([("2026-01-05".into(), true), ("2026-01-06".into(), true)]),
    }
}
fn replay(e: &pattern_events::Model, bars: &[Kline]) -> replay::ReplayOutput {
    run(
        e,
        bars,
        &HashSet::new(),
        &calendar(),
        Some(1.),
        Some(10.),
        "historical_rebuild",
        "2026-01-06T00:00:00Z",
    )
}

#[test]
fn one_lot_really_closes_at_one_r_and_does_not_double_charge_slippage() {
    let e = event();
    let before = serde_json::to_value(&e).unwrap();
    let r = replay(
        &e,
        &[
            bar("09:45", 95., 99., 94., 98.),
            bar("09:50", 100., 105., 99., 104.),
            bar("09:55", 105., 115., 104., 114.),
        ],
    );
    assert_eq!(r.summary.state, "closed");
    assert_eq!(r.summary.exit_reason.as_deref(), Some("target_1r"));
    assert_eq!(r.entry_price, Some(101.));
    assert_eq!(r.exit_price, Some(111.));
    assert_eq!(r.summary.gross_amount, Some(100.));
    assert_eq!(r.summary.net_amount, Some(95.));
    assert_eq!(r.summary.risk_amount, Some(110.));
    assert_eq!(r.mfe.r, Some(1.));
    assert_eq!(r.holding.len(), 2);
    assert_eq!(r.summary.bars_held, 1);
    assert_eq!(r.summary.plan.entry, Some(100.));
    assert_eq!(r.summary.entry_price, Some(101.));
    assert_eq!(r.summary.exit_price, Some(111.));
    assert_eq!(r.summary.mfe.as_ref().unwrap().r, r.mfe.r);
    assert_eq!(serde_json::to_value(&e).unwrap(), before);
}
#[test]
fn double_touch_and_pre_entry_stop_are_ambiguous_without_inventing_pnl() {
    for (open, high, low) in [(100., 115., 89.), (95., 105., 89.)] {
        let r = replay(
            &event(),
            &[
                bar("09:45", 95., 99., 94., 98.),
                bar("09:50", open, high, low, 100.),
            ],
        );
        assert_eq!(r.summary.state, "ambiguous");
        assert_eq!(r.summary.net_amount, None);
        assert_eq!(r.summary.net_r, None);
    }
}
#[test]
fn missing_five_minute_candle_and_calendar_are_explicit() {
    let bars = [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:55", 100., 105., 99., 104.),
    ];
    assert_eq!(
        replay(&event(), &bars).summary.terminal_reason.as_deref(),
        Some("missing_data")
    );
    let r = run(
        &event(),
        &bars,
        &HashSet::new(),
        &CalendarInput::default(),
        Some(1.),
        Some(10.),
        "historical_rebuild",
        "",
    );
    assert_eq!(
        r.summary.terminal_reason.as_deref(),
        Some("missing_calendar")
    );
}
#[test]
fn unknown_multiplier_never_becomes_a_default_currency_amount() {
    let bars = [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:50", 100., 105., 99., 104.),
        bar("09:55", 105., 115., 104., 114.),
    ];
    let r = run(
        &event(),
        &bars,
        &HashSet::new(),
        &calendar(),
        Some(1.),
        None,
        "historical_rebuild",
        "",
    );
    assert_eq!(r.summary.net_amount, None);
    assert!(r.summary.net_r.is_some());
    assert!(r.summary.coverage.contains(&"missing_multiplier".into()));
}
#[test]
fn score_time_and_multi_session_validation_reject_invalid_queries() {
    let mut q = ReviewQuery::default();
    q.filters.sessions = vec![ReviewSession {
        start: "21:00".into(),
        end: "02:30".into(),
    }];
    super::query::validate(&q).unwrap();
    q.filters.score_min = Some(101.);
    assert!(super::query::validate(&q).is_err());
    q.filters.score_min = None;
    q.filters.time_start = Some("2026-01-05".into());
    assert!(super::query::validate(&q).is_err());
    q.filters.time_start = None;
    q.sort_by = Some("DROP TABLE review_current".into());
    assert!(super::query::validate(&q).is_err());
}

#[test]
fn mirrored_short_has_identical_one_lot_r_and_money() {
    let e = event();
    let mut short = e.clone();
    short.direction = "down".into();
    short.stop = 110.;
    short.target = 70.;
    let long = [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:50", 100., 105., 99., 104.),
        bar("09:55", 105., 115., 104., 114.),
    ];
    let short_bars: Vec<_> = long
        .iter()
        .map(|b| Kline {
            datetime: b.datetime.clone(),
            open: 200. - b.open,
            high: 200. - b.low,
            low: 200. - b.high,
            close: 200. - b.close,
            volume: b.volume,
            hold: b.hold,
        })
        .collect();
    let l = replay(&e, &long);
    let s = replay(&short, &short_bars);
    assert_eq!(l.summary.gross_r, s.summary.gross_r);
    assert_eq!(l.summary.net_amount, s.summary.net_amount);
    assert_eq!(s.exit_price, Some(89.));
}

#[test]
fn exit_bar_extrema_are_clipped_and_entry_bar_adverse_excursion_is_bounded() {
    let r = replay(
        &event(),
        &[
            bar("09:45", 95., 99., 94., 98.),
            bar("09:50", 95., 105., 94., 104.),
            bar("09:55", 105., 150., 103., 140.),
        ],
    );
    assert_eq!(r.summary.exit_reason.as_deref(), Some("target_1r"));
    assert_eq!(r.mfe.r, Some(1.));
    assert_eq!(r.mae.precision, "bounded");
    assert_eq!(r.mae.r, None);
    assert!(r.mae.lower_r.unwrap() < r.mae.upper_r.unwrap());
}

#[test]
fn admission_and_rollover_are_not_loss_exits() {
    let mut e = event();
    e.entry_score = 2.4;
    assert_eq!(replay(&e, &[]).summary.state, "filtered");
    e.entry_score = 4.;
    e.risk = 9.;
    assert_eq!(replay(&e, &[]).summary.state, "filtered");
    e.risk = 10.;
    let bars = [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:50", 100., 105., 99., 104.),
    ];
    let r = run(
        &e,
        &bars,
        &HashSet::from([bars[1].datetime.clone()]),
        &calendar(),
        Some(1.),
        Some(10.),
        "historical_rebuild",
        "",
    );
    assert_eq!(r.summary.terminal_reason.as_deref(), Some("rollover"));
    assert!(r.summary.exit_reason.is_none());
    assert!(r.summary.net_r.is_none());
}

#[test]
fn no_follow_counts_fifteen_minute_buckets_not_five_minute_candles() {
    use chrono::{Duration, NaiveDateTime};
    let start = NaiveDateTime::parse_from_str("2026-01-05 09:45:00", "%Y-%m-%d %H:%M:%S").unwrap();
    let mut bars = vec![bar("09:45", 95., 99., 94., 98.)];
    for i in 1..=18 {
        let dt = start + Duration::minutes(i * 5);
        if dt.format("%H:%M").to_string() > "10:15".to_string()
            && dt.format("%H:%M").to_string() <= "10:30".to_string()
        {
            continue;
        }
        bars.push(Kline {
            datetime: dt.format("%Y-%m-%d %H:%M:%S").to_string(),
            open: 100.,
            high: 103.,
            low: 99.,
            close: 102.,
            volume: 100.,
            hold: 1000.,
        });
    }
    let r = replay(&event(), &bars);
    assert_eq!(r.summary.exit_reason.as_deref(), Some("no_follow"));
    assert_eq!(r.summary.bars_held, 5);
    assert_eq!(r.summary.exit_ts.as_deref(), Some("2026-01-05 11:15:00"));
    assert!(r.holding.len() > 5, "must not exit after five 5m candles");
}

#[test]
fn waiting_expiry_and_time_exit_use_completed_trading_buckets_across_breaks() {
    use chrono::{Duration, NaiveDateTime};
    let mut cal = calendar();
    for day in 5..=9 {
        cal.days.insert(format!("2026-01-{day:02}"), true);
    }
    let start = NaiveDateTime::parse_from_str("2026-01-05 09:45:00", "%Y-%m-%d %H:%M:%S").unwrap();
    for waiting in [true, false] {
        let mut bars = vec![bar("09:45", 95., 99., 94., 98.)];
        for i in 1..=3 * 24 * 12 {
            let dt = start + Duration::minutes(i * 5);
            if cal.expected("RB0", dt) != Ok(true) {
                continue;
            }
            bars.push(Kline {
                datetime: dt.format("%Y-%m-%d %H:%M:%S").to_string(),
                open: if waiting { 95. } else { 100. },
                high: if waiting { 99. } else { 107. },
                low: 94.,
                close: if waiting { 98. } else { 103. },
                volume: 100.,
                hold: 1000.,
            });
        }
        let result = run(
            &event(),
            &bars,
            &HashSet::new(),
            &cal,
            Some(1.),
            Some(10.),
            "historical_rebuild",
            "",
        );
        if waiting {
            assert_eq!(
                result.summary.terminal_reason.as_deref(),
                Some("untriggered")
            );
            assert_eq!(result.summary.wait_bars, 12);
            assert!(result.holding.is_empty());
        } else {
            assert_eq!(result.summary.exit_reason.as_deref(), Some("time_exit"));
            assert_eq!(result.summary.bars_held, 60);
            assert!(result.holding.len() > 150);
        }
    }
}

#[test]
fn stop_gap_prices_at_open_and_friday_night_calendar_handles_weekends() {
    let result = replay(
        &event(),
        &[
            bar("09:45", 95., 99., 94., 98.),
            bar("09:50", 100., 105., 99., 104.),
            bar("09:55", 85., 88., 80., 84.),
        ],
    );
    assert_eq!(result.summary.exit_reason.as_deref(), Some("stop"));
    assert_eq!(result.exit_price, Some(84.));
    assert_eq!(result.summary.gross_amount, Some(-170.));
    assert_eq!(result.summary.net_amount, Some(-175.));
    let cal = CalendarInput {
        days: BTreeMap::from([
            ("2026-01-09".into(), true),
            ("2026-01-10".into(), false),
            ("2026-01-11".into(), false),
            ("2026-01-12".into(), true),
        ]),
    };
    let at =
        chrono::NaiveDateTime::parse_from_str("2026-01-10 01:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
    assert_eq!(cal.expected("AU0", at), Ok(true));
    assert_eq!(cal.expected("RB0", at), Ok(false));
}

#[test]
fn gross_net_flat_denominators_and_zero_loss_profit_factor_are_explicit() {
    let rows = vec![
        ReviewSummary {
            state: "closed".into(),
            gross_r: Some(0.1),
            net_r: Some(-0.1),
            ..Default::default()
        },
        ReviewSummary {
            state: "closed".into(),
            gross_r: Some(0.),
            net_r: Some(0.),
            ..Default::default()
        },
        ReviewSummary {
            state: "ambiguous".into(),
            ..Default::default()
        },
    ];
    let stats = super::query::statistics(&rows);
    assert_eq!(stats.metrics["win_rate_gross_r"].value, Some(0.5));
    assert_eq!(stats.metrics["win_rate_net_r"].value, Some(0.));
    assert_eq!(stats.metrics["win_rate_net_r"].n, 2);
    assert_eq!(stats.metrics["profit_factor_gross_r"].value, None);
    assert_eq!(stats.metrics["avg_net_amount"].n, 0);
    assert_eq!(stats.metrics["avg_net_amount"].value, None);
}

async fn db() -> sea_orm::DatabaseConnection {
    crate::storage::connect(std::path::Path::new(":memory:"))
        .await
        .unwrap()
}

async fn seed(db: &sea_orm::DatabaseConnection, symbol: &str, id: i64) {
    use sea_orm::{EntityTrait, IntoActiveModel, Set};
    let mut e = event();
    e.id = id;
    e.symbol = symbol.into();
    pattern_events::Entity::insert(e.into_active_model())
        .exec(db)
        .await
        .unwrap();
    for b in [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:50", 100., 105., 99., 104.),
        bar("09:55", 105., 115., 104., 114.),
    ] {
        crate::storage::entities::klines::Entity::insert(
            crate::storage::entities::klines::ActiveModel {
                symbol: Set(symbol.into()),
                timeframe: Set("5m".into()),
                ts: Set(b.datetime),
                open: Set(b.open),
                high: Set(b.high),
                low: Set(b.low),
                close: Set(b.close),
                volume: Set(b.volume),
                hold: Set(b.hold),
                source: Set("raw".into()),
            },
        )
        .exec(db)
        .await
        .unwrap();
    }
}

async fn install_job_calendar(db: &sea_orm::DatabaseConnection, id: &str) {
    use sea_orm::ConnectionTrait;
    let calendar = calendar();
    let version = calendar.version();
    db.execute(store::sql(
        "INSERT INTO review_calendars(version,json) VALUES (?,?) ON CONFLICT(version) DO UPDATE SET json=excluded.json",
        vec![
            version.clone().into(),
            serde_json::to_string(&calendar).unwrap().into(),
        ],
    ))
    .await
    .unwrap();
    db.execute(store::sql(
        "UPDATE review_jobs SET calendar_version=? WHERE id=?",
        vec![version.into(), id.into()],
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn incremental_worker_reopens_only_dirty_revisions_failed_by_legacy_locks() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    seed(&db, "RB0", 1).await;
    seed(&db, "SA0", 2).await;
    seed(&db, "PB0", 3).await;
    let engine = ReviewEngine::new(db.clone());
    for (symbol, errors) in [
        (
            "RB0",
            vec!["RB0: Execution Error: (code: 517) database is locked"],
        ),
        ("SA0", vec!["publish: review staging has 1 missing results"]),
        ("PB0", vec!["PB0: database is locked", "invalid checkpoint"]),
    ] {
        let mut failed = engine
            .rebuild(ReviewRebuildRequest {
                symbols: vec![symbol.into()],
            })
            .await
            .unwrap();
        failed.status = "failed".into();
        failed.errors = errors.into_iter().map(str::to_string).collect();
        db.execute(store::sql(
            "UPDATE review_jobs SET status='failed',data=? WHERE id=?",
            vec![
                serde_json::to_string(&failed).unwrap().into(),
                failed.id.into(),
            ],
        ))
        .await
        .unwrap();
    }

    let next = engine.worker_step().await.unwrap().unwrap();
    assert_eq!(next.origin, "incremental");
    assert_eq!(next.status, "completed");
    assert_eq!(next.total_symbols, 1);
    let remaining = db
        .query_all(store::sql(
            "SELECT symbol FROM review_dirty ORDER BY symbol",
            vec![],
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.try_get::<String>("", "symbol").unwrap())
        .collect::<Vec<_>>();
    assert_eq!(remaining, ["PB0", "SA0"]);
    assert!(engine.worker_step().await.unwrap().is_none());
}

#[tokio::test]
async fn failed_symbol_checkpoint_keeps_the_job_unpublished_and_resumable() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    seed(&db, "RB0", 1).await;
    let engine = ReviewEngine::new(db.clone());
    let queued = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    db.execute_unprepared(
        "CREATE TRIGGER deny_review_checkpoint BEFORE UPDATE OF done ON review_job_symbols
         BEGIN SELECT RAISE(ABORT, 'injected checkpoint failure'); END",
    )
    .await
    .unwrap();
    assert!(engine.worker_step().await.is_err());
    let running = engine.get_job(&queued.id).await.unwrap();
    assert_eq!(running.status, "running");
    assert_eq!(running.completed_symbols, 0);
    assert_eq!(store::revision(&db).await.unwrap(), 0);
    db.execute_unprepared("DROP TRIGGER deny_review_checkpoint")
        .await
        .unwrap();
    let published = engine.worker_step().await.unwrap().unwrap();
    assert_eq!(published.id, queued.id);
    assert_eq!(published.status, "completed");
    assert_eq!(published.completed_symbols, 1);
    assert_eq!(published.revision, Some(1));
}

#[tokio::test]
async fn transactional_outbox_atomic_publication_resume_and_immutable_details() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    seed(&db, "RB0", 1).await;
    seed(&db, "SA0", 2).await;
    let engine = ReviewEngine::new(db.clone());
    let j = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &j.id).await;
    let first = engine.worker_step().await.unwrap().unwrap();
    assert_eq!(first.status, "running");
    assert_eq!(store::revision(&db).await.unwrap(), 0);
    assert_eq!(
        engine
            .query("device", ReviewQuery::default())
            .await
            .unwrap()
            .page
            .total,
        0
    );
    let finished = engine.worker_step().await.unwrap().unwrap();
    assert_eq!(finished.status, "completed");
    let initial = engine
        .query("device", ReviewQuery::default())
        .await
        .unwrap();
    assert_eq!(initial.page.total, 2);
    let old = initial
        .page
        .items
        .iter()
        .find(|r| r.symbol == "RB0")
        .unwrap()
        .clone();
    let detail = engine
        .detail(old.event_id, &old.result_version)
        .await
        .unwrap();
    assert_eq!(detail.summary.net_amount, Some(95.));
    // quality 不再内嵌 detail_json：写入时补进 V1 评价表，读取时回填。
    assert!(
        detail.quality.is_some(),
        "quality should be persisted into signal_quality_evaluations and rehydrated"
    );
    assert_eq!(detail.origin, "historical_rebuild");
    assert_eq!(detail.holding_count, 2);
    let resolved = engine.current_detail(old.event_id).await.unwrap();
    assert_eq!(resolved.summary.result_version, old.result_version);
    assert!(engine.current_detail(999999).await.is_err());
    assert!(engine.detail(old.event_id, PROFILE).await.is_err());
    assert!(detail.lifecycle.iter().any(|n| n.stage == "exit"));
    let holding = engine.holding(1, &old.result_version, 0, 1).await.unwrap();
    assert_eq!(holding.next_cursor, Some(1));
    let original_before = db
        .query_one(store::sql(
            "SELECT entry_score_dims FROM pattern_events WHERE id=1",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "entry_score_dims")
        .unwrap();
    db.execute(store::sql(
        "UPDATE klines SET high=110,close=109 WHERE symbol='RB0' AND ts='2026-01-05 09:55:00'",
        vec![],
    ))
    .await
    .unwrap();
    let j = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &j.id).await;
    engine.worker_step().await.unwrap();
    assert_eq!(
        engine
            .query("device", ReviewQuery::default())
            .await
            .unwrap()
            .page
            .revision,
        1
    );
    // Simulated process restart: running job resumes at its durable next symbol.
    let resumed = ReviewEngine::new(db.clone());
    let j = resumed.worker_step().await.unwrap().unwrap();
    assert_eq!(j.status, "completed");
    assert_eq!(j.completed_symbols, 2);
    let new = resumed
        .query("device", ReviewQuery::default())
        .await
        .unwrap();
    assert_eq!(new.page.revision, 2);
    assert_eq!(
        resumed.current_detail(1).await.unwrap().summary.state,
        "open"
    );
    assert_eq!(
        new.page
            .items
            .iter()
            .find(|r| r.symbol == "RB0")
            .unwrap()
            .state,
        "open"
    );
    assert_eq!(
        engine
            .items(
                "device",
                &initial.page.snapshot_id,
                ReviewPageRequest::default()
            )
            .await
            .unwrap()
            .items
            .iter()
            .find(|r| r.symbol == "RB0")
            .unwrap()
            .state,
        "closed"
    );
    // 只保留已发布的最新版本：第一轮快照的 result_version 已随重建回收，
    // 旧页面需要重新拉列表；当前 head 仍然可读。
    assert!(resumed.detail(1, &old.result_version).await.is_err());
    assert!(resumed.holding(1, &old.result_version, 0, 1).await.is_err());
    assert!(engine
        .items(
            "another_device",
            &initial.page.snapshot_id,
            ReviewPageRequest::default()
        )
        .await
        .is_err());
    let before = db
        .query_one(store::sql(
            "SELECT count(*) AS n FROM review_results",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    let j = resumed
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &j.id).await;
    resumed.worker_step().await.unwrap();
    resumed.worker_step().await.unwrap();
    let after = db
        .query_one(store::sql(
            "SELECT count(*) AS n FROM review_results",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(
        before, after,
        "identical replay must reuse immutable artifacts"
    );
    assert_eq!(
        original_before,
        db.query_one(store::sql(
            "SELECT entry_score_dims FROM pattern_events WHERE id=1",
            vec![]
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "entry_score_dims")
        .unwrap()
    );
}

#[tokio::test]
async fn orphan_review_artifacts_are_pruned_on_new_versions() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    seed(&db, "RB0", 1).await;
    let engine = ReviewEngine::new(db.clone());

    // 1st run
    let j1 = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &j1.id).await;
    engine.worker_step().await.unwrap();
    let count1 = db
        .query_one(store::sql(
            "SELECT count(*) AS n FROM review_results",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(count1, 1);

    // 2nd run with modified data
    db.execute(store::sql(
        "UPDATE klines SET high=110,close=109 WHERE symbol='RB0' AND ts='2026-01-05 09:55:00'",
        vec![],
    ))
    .await
    .unwrap();
    let j2 = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &j2.id).await;
    engine.worker_step().await.unwrap();
    let count2 = db
        .query_one(store::sql(
            "SELECT count(*) AS n FROM review_results",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(
        count2, 1,
        "only the published head is retained; previous versions are pruned"
    );

    // 3rd run with further modified data -> still exactly one version per event
    db.execute(store::sql(
        "UPDATE klines SET high=108,close=107 WHERE symbol='RB0' AND ts='2026-01-05 09:55:00'",
        vec![],
    ))
    .await
    .unwrap();
    let j3 = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &j3.id).await;
    engine.worker_step().await.unwrap();
    let count3 = db
        .query_one(store::sql(
            "SELECT count(*) AS n FROM review_results",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(
        count3, 1,
        "excess orphan versions are automatically pruned; only the published head remains"
    );
}

#[test]
fn node_evidence_is_stripped_only_when_module_evidence_exists() {
    use n_protocol::quality::ReviewScoreDto;
    let module = serde_json::json!({
        "facts":["事实"],"limitations":"限制","reading":"读法","metrics":{"a":1.0}
    });
    let scores: ReviewScoreDto = serde_json::from_value(serde_json::json!({
        "candidate_version":"quality-rules-v2-candidate-01",
        "status":"ok",
        "morphology_score":1.0,"quality_score":2.0,"a_score":3.0,"b_score":4.0,
        "levels_score":null,"levels_partial":true,
        "explanations":["理由一"],
        "evidence":{"modules":{"a_process":module.clone(),"b_process":module}}
    }))
    .unwrap();
    let node: ReviewLifecycleNode = serde_json::from_value(serde_json::json!({
        "sequence":1,"stage":"a_segment",
        "occurred_at":"2026-01-05 09:45:00","known_at":"2026-01-05 09:45:00",
        "recorded_at":"2026-01-05 09:45:00","origin":"historical_rebuild","comment":"",
        "evidence":{
            "process":{"facts":["事实"],"limitations":"限制","reading":"读法","metrics":{"a":1.0}},
            "score_explanations":["理由一"],
            "bars":3
        }
    }))
    .unwrap();
    let modules = scores.evidence.as_ref().and_then(|e| e.get("modules"));
    let stripped = store::strip_node_for_test(&node, modules);
    assert!(stripped["evidence"].get("process").is_none());
    assert!(stripped["evidence"].get("score_explanations").is_none());
    let mut nodes: Vec<ReviewLifecycleNode> = vec![serde_json::from_value(stripped).unwrap()];
    store::rehydrate_nodes_for_test(&mut nodes, Some(&scores));
    assert_eq!(nodes[0].evidence["process"]["metrics"]["a"], 1.0);
    assert_eq!(nodes[0].evidence["score_explanations"][0], "理由一");
    // 没有模块证据时不得剥离，否则数据不可恢复。
    let kept = store::strip_node_for_test(&node, None);
    assert!(kept["evidence"].get("process").is_some());
}

#[tokio::test]
async fn legacy_jobs_calendar_is_split_into_a_versioned_table() {
    use sea_orm::ConnectionTrait;
    let dir = std::env::temp_dir().join(format!("ntrend-legacy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("legacy.db");
    {
        let con = rusqlite::Connection::open(&path).unwrap();
        con.execute_batch(
            "CREATE TABLE review_jobs(id TEXT PRIMARY KEY,status TEXT NOT NULL,data TEXT NOT NULL,calendar_json TEXT NOT NULL,implementation_version TEXT NOT NULL)",
        )
        .unwrap();
        con.execute(
            "INSERT INTO review_jobs(id,status,data,calendar_json,implementation_version) VALUES ('j','completed','{}',?1,'v')",
            [serde_json::to_string(&calendar()).unwrap()],
        )
        .unwrap();
    }
    let db = crate::storage::connect(&path).await.unwrap();
    let version: String = db
        .query_one(store::sql(
            "SELECT calendar_version FROM review_jobs WHERE id='j'",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "calendar_version")
        .unwrap();
    assert_eq!(version, calendar().version());
    let stored: String = db
        .query_one(store::sql(
            "SELECT json FROM review_calendars WHERE version=?",
            vec![version.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "json")
        .unwrap();
    assert_eq!(stored, serde_json::to_string(&calendar()).unwrap());
    let legacy: String = db
        .query_one(store::sql(
            "SELECT calendar_json FROM review_jobs WHERE id='j'",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "calendar_json")
        .unwrap();
    assert!(
        legacy.is_empty(),
        "duplicate calendar payload should be cleared"
    );
    store::ensure(&db).await.unwrap(); // 幂等
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rollback_does_not_enqueue_or_leave_a_partial_signal() {
    use sea_orm::{ConnectionTrait, TransactionTrait};
    let db = db().await;
    seed(&db, "RB0", 1).await;
    db.execute(store::sql("DELETE FROM review_dirty", vec![]))
        .await
        .unwrap();
    let tx = db.begin().await.unwrap();
    tx.execute(store::sql(
        "UPDATE klines SET close=103 WHERE symbol='RB0' AND ts='2026-01-05 09:50:00'",
        vec![],
    ))
    .await
    .unwrap();
    assert_eq!(
        tx.query_one(store::sql("SELECT count(*) AS n FROM review_dirty", vec![]))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap(),
        1
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        db.query_one(store::sql("SELECT count(*) AS n FROM review_dirty", vec![]))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap(),
        0
    );
}

async fn seed_summaries(db: &sea_orm::DatabaseConnection, n: usize) -> Vec<ReviewSummary> {
    use chrono::{Duration, NaiveDateTime};
    use sea_orm::{ConnectionTrait, TransactionTrait};
    let start = NaiveDateTime::parse_from_str("2026-01-05 09:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
    let mut summaries = vec![];
    for i in 0..n {
        let dt = start + Duration::minutes(i as i64 * 5);
        let state = if i % 11 == 0 { "ambiguous" } else { "closed" };
        let gross = if i % 2 == 0 { 100. } else { -120. };
        let net = gross - 5.;
        let score = (i % 17 != 0).then_some(69. + (i % 32) as f64);
        let mut r = ReviewSummary {
            event_id: i as i64 + 1,
            result_version: format!("fixture-{i}"),
            family_id: ((i / 4) * 4 + 1) as i64,
            family_size: 4,
            symbol: format!("P{:02}", (i / 4) % 23),
            direction: if i % 2 == 0 { "up" } else { "down" }.into(),
            level: "fine".into(),
            grade: "A级".into(),
            warning_ts: dt.format("%Y-%m-%d %H:%M:%S").to_string(),
            entry_ts: Some(
                (dt + Duration::minutes(5))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string(),
            ),
            exit_ts: (state == "closed").then(|| {
                (dt + Duration::minutes(10))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            }),
            state: state.into(),
            exit_reason: (state == "closed")
                .then(|| if net > 0. { "target_1r" } else { "stop" }.into()),
            terminal_reason: (state != "closed").then(|| "ambiguous".into()),
            scores: BTreeMap::from([
                ("old".into(), Some(4.)),
                ("quality_v2".into(), score),
                ("a_score".into(), score),
                ("b_score".into(), score),
                // V3-Clean 与 quality_v2 反相关，确保筛选/排序确实走新 metric。
                ("v3_clean".into(), score.map(|v| 100. - v)),
            ]),
            score_status: if score.is_some() {
                "ok"
            } else {
                "missing_data"
            }
            .into(),
            risk_points: Some(11.),
            risk_amount: Some(110.),
            gross_amount: (state == "closed").then_some(gross),
            net_amount: (state == "closed").then_some(net),
            gross_r: (state == "closed").then_some(gross / 110.),
            net_r: (state == "closed").then_some(net / 110.),
            mfe_r: Some(1.),
            mae_r: Some(-0.5),
            mfe_amount: Some(110.),
            mae_amount: Some(-55.),
            bars_held: 2,
            wait_bars: 1,
            coverage: vec![],
            diagnostics: BTreeMap::new(),
            ..Default::default()
        };
        for key in [
            "retracement",
            "b_a_speed",
            "vol_ratio",
            "overshoot",
            "dim_a",
            "dim_b",
            "dim_warning",
            "gap_entry",
            "gap_exit",
            "trigger_lag",
        ] {
            r.diagnostics.insert(key.into(), Some(0.5));
        }
        summaries.push(r);
    }
    let tx = db.begin().await.unwrap();
    for chunk in summaries.chunks(50) {
        let mut values = vec![];
        for s in chunk {
            values.extend([
                s.result_version.clone().into(),
                s.event_id.into(),
                s.symbol.clone().into(),
                s.family_id.into(),
                s.warning_ts.clone().into(),
                s.entry_ts.clone().into(),
                s.exit_ts.clone().into(),
                s.direction.clone().into(),
                s.level.clone().into(),
                s.grade.clone().into(),
                s.state.clone().into(),
                s.exit_reason.clone().into(),
                s.terminal_reason.clone().into(),
                s.score_status.clone().into(),
                (s.bars_held as i64).into(),
                s.scores["quality_v2"].into(),
                serde_json::to_string(s).unwrap().into(),
                "{\"holding_count\":1}".into(),
            ]);
        }
        tx.execute(store::sql(&format!("INSERT INTO review_results(result_version,event_id,symbol,family_id,warning_ts,entry_ts,exit_ts,direction,level,grade,state,exit_reason,terminal_reason,score_status,bars_held,quality_v2,summary_json,detail_json) VALUES {}",vec!["(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)";chunk.len()].join(",")),values)).await.unwrap();
    }
    tx.execute(store::sql("INSERT INTO review_current(event_id,result_version) SELECT event_id,result_version FROM review_results",vec![])).await.unwrap();
    // Corresponding holding records prove list queries do not hydrate heavy tables.
    for s in &summaries {
        let point = ReviewHoldingPoint {
            sequence: 0,
            interval_start: s.warning_ts.clone(),
            interval_end: s.entry_ts.clone().unwrap(),
            price: 100.,
            floating_r: Some(0.),
            floating_amount: Some(0.),
            mfe: ReviewExcursion::default(),
            mae: ReviewExcursion::default(),
            bars_held: 1,
            hold_score: None,
            checks: serde_json::json!({"stop":90,"target_1r":112,"completed_15m":false}),
        };
        tx.execute(store::sql(
            "INSERT INTO review_holding(result_version,sequence,data) VALUES (?,0,?)",
            vec![
                s.result_version.clone().into(),
                serde_json::to_string(&point).unwrap().into(),
            ],
        ))
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    summaries
}

#[tokio::test]
async fn filters_sort_counts_groups_snapshot_expiry_and_paging_share_one_population() {
    let db = db().await;
    let all = seed_summaries(&db, 100).await;
    let engine = ReviewEngine::new(db);
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.score_min = Some(75.);
    q.filters.score_max = Some(90.);
    q.filters.symbols = vec!["P01".into(), "P02".into()];
    q.sort_by = Some("score".into());
    q.page_size = Some(3);
    let expected: Vec<_> = all
        .iter()
        .filter(|r| {
            q.filters.symbols.contains(&r.symbol)
                && r.scores["quality_v2"].is_some_and(|v| (75.0..=90.0).contains(&v))
        })
        .collect();
    let response = engine.query("device", q).await.unwrap();
    assert_eq!(response.page.total, expected.len());
    assert_eq!(response.scored + response.unscored, response.page.total);
    assert_eq!(response.scored, expected.len());
    assert_eq!(response.overview.count, expected.len());
    for groups in response.groups.values() {
        assert_eq!(
            groups.iter().map(|g| g.statistics.count).sum::<usize>(),
            expected.len()
        );
    }
    let mut ids = vec![];
    let mut cursor = Some(0);
    while let Some(c) = cursor {
        let p = engine
            .items(
                "device",
                &response.page.snapshot_id,
                ReviewPageRequest {
                    cursor: Some(c),
                    limit: Some(3),
                },
            )
            .await
            .unwrap();
        ids.extend(p.items.into_iter().map(|r| r.event_id));
        cursor = p.next_cursor;
    }
    assert_eq!(ids.len(), expected.len());
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    let group = engine
        .aggregate(
            "device",
            ReviewAggregateRequest {
                snapshot_id: response.page.snapshot_id.clone(),
                dimensions: vec!["symbol".into(), "hour".into()],
                score_buckets: vec![],
                time_buckets: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        group
            .groups
            .iter()
            .map(|g| g.statistics.count)
            .sum::<usize>(),
        expected.len()
    );
    let mut q = ReviewQuery::default();
    q.filters.score_min = Some(90.);
    let d = engine.query("device", q).await.unwrap();
    assert!(d.page.items.iter().all(|r| r.family_id == r.event_id));
    assert_eq!(
        d.page.total,
        all.iter()
            .filter(
                |r| r.event_id == r.family_id && r.scores["quality_v2"].is_some_and(|v| v >= 90.)
            )
            .count(),
        "do not replace a low-score family anchor with a high-score sibling"
    );
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.sort_by = Some("score".into());
    q.descending = Some(false);
    q.page_size = Some(100);
    let sorted = engine.query("device", q).await.unwrap();
    let last = sorted.page.items.last().unwrap();
    assert!(last.scores["quality_v2"].is_none());
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.time_field = Some("entry".into());
    q.filters.sessions = vec![ReviewSession {
        start: "09:00".into(),
        end: "11:00".into(),
    }];
    let timed = engine.query("device", q).await.unwrap();
    assert!(timed.page.items.iter().all(|r| {
        let t = &r.entry_ts.as_ref().unwrap()[11..16];
        t >= "09:00" && t < "11:00"
    }));
    Arc::get_mut(
        engine
            .snapshots
            .lock()
            .await
            .get_mut(&response.page.snapshot_id)
            .unwrap(),
    )
    .unwrap()
    .created =
        std::time::Instant::now() - std::time::Duration::from_secs(super::SNAPSHOT_TTL_SECS + 1);
    assert_eq!(
        engine
            .items(
                "device",
                &response.page.snapshot_id,
                ReviewPageRequest::default()
            )
            .await
            .unwrap_err()
            .downcast_ref::<ReviewError>()
            .unwrap()
            .code,
        "SNAPSHOT_EXPIRED"
    );
}

#[tokio::test]
async fn time_range_boundaries_support_both_closed_open_and_open_closed() {
    let db = db().await;
    let _ = seed_summaries(&db, 20).await;
    let engine = ReviewEngine::new(db);
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.time_start = Some("2026-01-05 09:00:00".into());
    q.filters.time_end = Some("2026-01-05 09:05:00".into());
    let closed_open = engine.query("device", q.clone()).await.unwrap();
    assert_eq!(
        closed_open.page.items.iter().map(|r| r.event_id).collect::<Vec<_>>(),
        vec![1]
    );
    q.filters.time_start_inclusive = Some(false);
    q.filters.time_end_inclusive = Some(true);
    let open_closed = engine.query("device", q).await.unwrap();
    assert_eq!(
        open_closed.page.items.iter().map(|r| r.event_id).collect::<Vec<_>>(),
        vec![2]
    );
}

#[tokio::test]
async fn v3_clean_filter_sort_and_score_status_use_json_scores() {
    let db = db().await;
    let all = seed_summaries(&db, 40).await;
    let engine = ReviewEngine::new(db);
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.score_metric = Some("v3_clean".into());
    q.filters.score_min = Some(60.);
    q.filters.score_status = Some("scored".into());
    q.page_size = Some(100);
    let response = engine.query("device", q).await.unwrap();
    let expected: Vec<_> = all
        .iter()
        .filter(|r| {
            r.family_id == r.event_id
                && r.scores["v3_clean"].is_some_and(|v| v >= 60.)
        })
        .collect();
    assert_eq!(response.page.total, expected.len());
    assert!(response.page.items.iter().all(|r| {
        r.scores
            .get("v3_clean")
            .copied()
            .flatten()
            .is_some_and(|v| v >= 60.)
    }));

    // 按 v3_clean 排序时，顺序应与该列一致，而不是 quality_v2。
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.score_metric = Some("v3_clean".into());
    q.sort_by = Some("score".into());
    q.page_size = Some(100);
    let sorted = engine.query("device", q).await.unwrap();
    let values: Vec<f64> = sorted
        .page
        .items
        .iter()
        .filter_map(|r| r.scores.get("v3_clean").copied().flatten())
        .collect();
    assert!(values.windows(2).all(|w| w[0] >= w[1]), "v3_clean 排序应降序");
}

#[tokio::test]
async fn streamed_review_preserves_counts_order_and_active_snapshot_readers() {
    let db = db().await;
    let all = seed_summaries(&db, 513).await;
    let engine = Arc::new(ReviewEngine::new(db));
    let mut q = ReviewQuery::default();
    q.page_size = Some(500);
    let unique = engine.query("owner", q.clone()).await.unwrap();
    assert_eq!(unique.raw_count, all.len());
    assert_eq!(unique.deduplicated_count, 129);
    assert_eq!(unique.page.total, 129);
    q.filters.sample_scope = Some("all".into());
    let full = engine.query("owner", q).await.unwrap();
    assert_eq!(full.raw_count, all.len());
    assert_eq!(full.deduplicated_count, 129);
    let reader = engine
        .snapshot("owner", &full.page.snapshot_id)
        .await
        .unwrap();
    let filtered = reader
        .rows
        .iter()
        .filter(|r| r.family_id == r.event_id)
        .map(|r| r.event_id)
        .collect::<Vec<_>>();
    assert_eq!(
        filtered,
        unique
            .page
            .items
            .iter()
            .map(|r| r.event_id)
            .collect::<Vec<_>>()
    );
    let mut snapshots = engine.snapshots.lock().await;
    Arc::make_mut(snapshots.get_mut(&unique.page.snapshot_id).unwrap()).created -=
        std::time::Duration::from_secs(SNAPSHOT_TTL_SECS);
    drop(snapshots);
    let held = engine.snapshots.lock().await[&unique.page.snapshot_id].clone();
    let worker = engine.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || worker.evict_expired_snapshots())
            .await
            .unwrap(),
        1
    );
    assert_eq!(held.rows.len(), 129);
    assert!(engine
        .snapshot("owner", &unique.page.snapshot_id)
        .await
        .is_err());
    assert!(engine
        .snapshot("owner", &full.page.snapshot_id)
        .await
        .is_ok());
}

#[tokio::test]
async fn metadata_cache_follows_revision_and_snapshot_signals_keep_identity() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    let all = seed_summaries(&db, 6).await;
    let engine = ReviewEngine::new(db.clone());
    let first = engine.metadata().await.unwrap();
    assert_eq!(first.coverage["published_signals"], 6);
    // 同一修订号命中缓存，不重新解析摘要。
    let cached = engine.metadata().await.unwrap();
    assert_eq!(cached.revision, first.revision);
    assert_eq!(cached.coverage, first.coverage);
    db.execute(store::sql(
        "UPDATE review_state SET revision=revision+1 WHERE id=1",
        vec![],
    ))
    .await
    .unwrap();
    let bumped = engine.metadata().await.unwrap();
    assert_eq!(bumped.revision, first.revision + 1);

    let response = engine.query("owner", ReviewQuery::default()).await.unwrap();
    let signals = engine
        .snapshot_signals("owner", &response.page.snapshot_id, &[all[0].event_id])
        .await
        .unwrap();
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].event_id, all[0].event_id);
    assert_eq!(signals[0].symbol, all[0].symbol);
    assert_eq!(signals[0].direction, all[0].direction);
    assert_eq!(signals[0].warning_ts, all[0].warning_ts);
    assert_eq!(signals[0].entry_score, Some(4.));
    // 空 event_ids 表示快照内全部去重信号。
    let all_signals = engine
        .snapshot_signals("owner", &response.page.snapshot_id, &[])
        .await
        .unwrap();
    assert_eq!(all_signals.len(), response.page.total);
    assert!(all_signals.iter().all(|s| s.event_id > 0));
}

#[tokio::test]
async fn published_outcome_filter_uses_only_closed_net_results() {
    let db = db().await;
    let all = seed_summaries(&db, 40).await;
    let engine = ReviewEngine::new(db);
    for outcome in ["win", "loss", "flat"] {
        let mut q = ReviewQuery::default();
        q.filters.sample_scope = Some("all".into());
        q.filters.outcomes = vec![outcome.into()];
        let expected = all
            .iter()
            .filter(|r| {
                r.state == "closed"
                    && r.net_r.is_some_and(|v| match outcome {
                        "win" => v > 0.,
                        "loss" => v < 0.,
                        _ => v == 0.,
                    })
            })
            .count();
        let page = engine.query("outcome-device", q).await.unwrap();
        assert_eq!(page.page.total, expected);
        assert_eq!(page.scored + page.unscored, expected);
    }
    let mut invalid = ReviewQuery::default();
    invalid.filters.outcomes = vec!["anything".into()];
    assert!(engine.query("outcome-device", invalid).await.is_err());
}

#[tokio::test]
#[ignore = "explicit 10k performance acceptance run"]
async fn benchmark_10000_precomputed_signals() {
    use sea_orm::ConnectionTrait;
    use std::{io::Write, time::Instant};
    let db = db().await;
    seed_summaries(&db, 10_000).await;
    db.execute(store::sql("WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<17) INSERT INTO review_holding(result_version,sequence,data) SELECT h.result_version,seq.n,json_set(h.data,'$.sequence',seq.n,'$.bars_held',seq.n/3+1,'$.interval_start',datetime(json_extract(h.data,'$.interval_start'),'+'||(seq.n*5)||' minutes'),'$.interval_end',datetime(json_extract(h.data,'$.interval_end'),'+'||(seq.n*5)||' minutes')) FROM review_holding h CROSS JOIN seq WHERE h.sequence=0",vec![])).await.unwrap();
    let records = db
        .query_one(store::sql(
            "SELECT count(*) AS n FROM review_holding",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(records, 180_000);
    let engine = ReviewEngine::new(db.clone());
    let start = Instant::now();
    engine.seed_paths().await.unwrap();
    let build = start.elapsed();
    let mut samples = vec![];
    for i in 0..30 {
        let mut q = strategy_query();
        q.offset = i * 50;
        let start = Instant::now();
        let page = engine.strategy_review(q).await.unwrap();
        samples.push(start.elapsed().as_micros());
        assert_eq!(page.total, 10000);
        assert_eq!(page.items.len(), 50);
        assert!(page.skipped > 0);
    }
    samples.sort_unstable();
    eprintln!(
        "unified 10000 build={build:?} queries=30 p95_us={} max_us={}",
        samples[28], samples[29]
    );
    let mut times = vec![];
    let mut payload = vec![];
    for i in 0..10 {
        let mut q = ReviewQuery::default();
        q.filters.sample_scope = Some("all".into());
        q.filters.time_end = Some(format!("2099-01-01 00:00:{i:02}"));
        let start = Instant::now();
        let result = engine.query("benchmark", q).await.unwrap();
        times.push(start.elapsed().as_secs_f64() * 1000.);
        assert_eq!(result.page.total, 10_000);
        assert_eq!(result.page.items.len(), 100);
        payload = serde_json::to_vec(&result).unwrap();
    }
    times.sort_by(f64::total_cmp);
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(&payload).unwrap();
    let zipped = gzip.finish().unwrap();
    let q = ReviewQuery::default();
    let (sql, values) = super::query::selection(&q);
    let plan = db
        .query_all(store::sql(&format!("EXPLAIN QUERY PLAN {sql}"), values))
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.try_get::<String>("", "detail").unwrap())
        .collect::<Vec<_>>();
    eprintln!("REVIEW_BENCH {{\"signals\":10000,\"holding_records\":180000,\"samples\":10,\"p50_ms\":{:.2},\"p95_ms\":{:.2},\"json_bytes\":{},\"gzip_bytes\":{},\"plan\":{:?}}}",times[4],times[9],payload.len(),zipped.len(),plan);
    assert!(
        zipped.len() <= 200 * 1024,
        "first response exceeds 200KiB gzip"
    );
}

#[tokio::test]
async fn midnight_multiple_sessions_exit_filters_and_custom_buckets_roundtrip() {
    let db = db().await;
    let all = seed_summaries(&db, 300).await;
    let engine = ReviewEngine::new(db);
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.time_field = Some("entry".into());
    q.page_size = Some(500);
    q.filters.sessions = vec![
        ReviewSession {
            start: "21:00".into(),
            end: "02:30".into(),
        },
        ReviewSession {
            start: "09:00".into(),
            end: "11:00".into(),
        },
    ];
    q.filters.exit_reasons = vec!["stop".into()];
    let expected = all
        .iter()
        .filter(|r| {
            r.exit_reason.as_deref() == Some("stop")
                && r.entry_ts.as_ref().is_some_and(|s| {
                    let h = &s[11..16];
                    h >= "21:00" || h < "02:30" || h >= "09:00" && h < "11:00"
                })
        })
        .count();
    let result = engine.query("device", q).await.unwrap();
    assert_eq!(result.page.total, expected);
    let mut q = ReviewQuery::default();
    q.filters.sample_scope = Some("all".into());
    q.filters.score_min = Some(90.);
    let result = engine.query("device", q).await.unwrap();
    let request = ReviewAggregateRequest {
        snapshot_id: result.page.snapshot_id.clone(),
        dimensions: vec!["score_band".into()],
        score_buckets: vec![
            ReviewBucket {
                label: "90-95".into(),
                min: 90.,
                max: 95.,
            },
            ReviewBucket {
                label: "95-100".into(),
                min: 95.,
                max: 100.,
            },
        ],
        time_buckets: vec![],
    };
    let groups = engine.aggregate("device", request).await.unwrap();
    let expected = all
        .iter()
        .filter(|r| r.scores["quality_v2"].is_some_and(|s| (95.0..=100.0).contains(&s)))
        .count();
    assert_eq!(
        groups
            .groups
            .iter()
            .find(|g| g.key == vec!["95-100"])
            .unwrap()
            .statistics
            .count,
        expected
    );
    let bad = ReviewAggregateRequest {
        snapshot_id: result.page.snapshot_id,
        dimensions: vec!["hour".into()],
        score_buckets: vec![],
        time_buckets: vec![
            ReviewTimeBucket {
                label: "a".into(),
                start: "21:00".into(),
                end: "02:30".into(),
            },
            ReviewTimeBucket {
                label: "b".into(),
                start: "01:00".into(),
                end: "03:00".into(),
            },
        ],
    };
    assert_eq!(
        engine
            .aggregate("device", bad)
            .await
            .unwrap_err()
            .downcast_ref::<ReviewError>()
            .unwrap()
            .code,
        "INVALID_QUERY"
    );
}

#[test]
fn test_p0_2_v2_high_score_not_filtered_by_legacy_score() {
    let mut e = event();
    e.entry_score = 2.2; // < 2.5, would be filtered under legacy
    e.entry = 100.;
    e.stop = 90.;
    e.risk = 10.; // 10 / 0.5 = 20 ticks >= min_risk_ticks(10)

    let bars = [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:50", 100., 105., 99., 104.),
        bar("09:55", 105., 115., 104., 114.),
    ];

    let mut scores = BTreeMap::new();
    scores.insert("quality_v2".to_string(), Some(75.0));

    let r = run_with_policy(
        &e,
        &bars,
        &HashSet::new(),
        &calendar(),
        Some(0.5),
        Some(10.),
        "historical_rebuild",
        "2026-01-06T00:00:00Z",
        &EligibilityPolicy::TradeEligibleV2 {
            min_v2_score: Some(60.0),
            min_risk_ticks: 10.0,
        },
        &scores,
        Some("scored"),
        &[],
    );
    // Under TradeEligibleV2, legacy score 2.2 is ignored, V2=75 and risk 20 ticks >= 10 ticks.
    // It should NOT be filtered! It should enter trade and simulate execution.
    assert_ne!(r.summary.state, "filtered");
    assert_eq!(r.summary.state, "closed");
    assert_eq!(
        r.summary.scores.get("quality_v2").copied().flatten(),
        Some(75.0)
    );
}

#[test]
fn test_p0_2_v2_low_risk_filtered_preserves_score_and_reason() {
    let mut e = event();
    e.entry_score = 4.0;
    e.entry = 100.;
    e.stop = 98.;
    e.risk = 2.; // 2 / 0.5 = 4 ticks < min_risk_ticks(10)

    let bars = [
        bar("09:45", 95., 99., 94., 98.),
        bar("09:50", 100., 105., 99., 104.),
    ];

    let mut scores = BTreeMap::new();
    scores.insert("quality_v2".to_string(), Some(80.0));

    let r = run_with_policy(
        &e,
        &bars,
        &HashSet::new(),
        &calendar(),
        Some(0.5),
        Some(10.),
        "historical_rebuild",
        "2026-01-06T00:00:00Z",
        &EligibilityPolicy::TradeEligibleV2 {
            min_v2_score: Some(60.0),
            min_risk_ticks: 10.0,
        },
        &scores,
        Some("scored"),
        &[],
    );
    // Under TradeEligibleV2, risk 4 ticks < 10 ticks => filtered_risk_too_small
    assert_eq!(r.summary.state, "filtered");
    assert_eq!(
        r.summary.terminal_reason.as_deref(),
        Some("风控未通过：风险距离不足最小跳数门槛")
    );
    // scores["quality_v2"] is preserved as 80.0
    assert_eq!(
        r.summary.scores.get("quality_v2").copied().flatten(),
        Some(80.0)
    );

    // Check reason_codes
    let last_node = r.nodes.last().unwrap();
    let reason_codes: Vec<String> = last_node
        .evidence
        .get("reason_codes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    assert!(reason_codes.contains(&"filtered_risk_too_small".to_string()));
    assert!(!reason_codes.contains(&"filtered_low_score".to_string()));
}

#[test]
fn test_p0_4_empty_pattern_events_produces_identical_review_candidates() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../quality/fixtures/four-signals.json")).unwrap();
    let case = &fixture["cases"][0];
    let tick = case["tick"].as_f64().unwrap_or(1.0);
    let bars: Vec<crate::analyze::model::Bar> = case["bars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            let ts = b[0].as_str().unwrap();
            crate::analyze::model::Bar {
                dt: crate::analyze::model::DT::from_bar_ts(ts).unwrap(),
                rollover: b[7].as_bool().unwrap_or(false),
                open: b[1].as_f64().unwrap(),
                high: b[2].as_f64().unwrap(),
                low: b[3].as_f64().unwrap(),
                close: b[4].as_f64().unwrap(),
                volume: b[5].as_f64().unwrap(),
                hold: b[6].as_f64().unwrap(),
            }
        })
        .collect();

    // 1. With empty pattern_events table
    let resolved_from_raw = store::resolve_events_for_replay("L0", Vec::new(), &bars, tick);
    assert!(
        !resolved_from_raw.is_empty(),
        "Should extract candidate warnings from raw bars"
    );

    // 2. With populated pattern_events table (using the extracted candidates as existing)
    let resolved_from_existing =
        store::resolve_events_for_replay("L0", resolved_from_raw.clone(), &bars, tick);

    // 3. Both must produce identical counts and deterministic attributes
    assert_eq!(resolved_from_raw.len(), resolved_from_existing.len());
    for (a, b) in resolved_from_raw.iter().zip(resolved_from_existing.iter()) {
        assert_eq!(a.id, b.id, "Event ID must be deterministically identical");
        assert!(
            a.id > 0 && a.id <= 9_007_199_254_740_991,
            "Event ID must be within JS MAX_SAFE_INTEGER"
        );
        assert_eq!(a.symbol, b.symbol);
        assert_eq!(a.direction, b.direction);
        assert_eq!(a.warning_ts, b.warning_ts);
        assert_eq!(a.entry, b.entry);
        assert_eq!(a.stop, b.stop);
        assert_eq!(a.target, b.target);
        assert_eq!(a.risk, b.risk);
    }
}

#[tokio::test]
async fn cleanup_preserves_versions_staged_by_an_unfinished_job() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    seed(&db, "RB0", 1).await;
    let engine = ReviewEngine::new(db.clone());
    let first = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &first.id).await;
    engine.worker_step().await.unwrap();
    let version: String = db
        .query_one(store::sql(
            "SELECT result_version FROM review_current",
            vec![],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "result_version")
        .unwrap();
    let pending = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    db.execute(store::sql(
        "INSERT INTO review_staging(job_id,event_id,result_version) VALUES (?,1,?)",
        vec![pending.id.clone().into(), version.clone().into()],
    ))
    .await
    .unwrap();
    // Create two newer versions so the staged version is neither current nor
    // the one retained historical version, exactly the interrupted-job case.
    for high in [110, 108] {
        db.execute(store::sql(
            "UPDATE klines SET high=?,close=? WHERE symbol='RB0' AND ts='2026-01-05 09:55:00'",
            vec![high.into(), (high - 1).into()],
        ))
        .await
        .unwrap();
        let job = engine
            .rebuild(ReviewRebuildRequest::default())
            .await
            .unwrap();
        install_job_calendar(&db, &job.id).await;
        // Skip pending while publishing the later job (simulates resume order).
        db.execute(store::sql(
            "UPDATE review_jobs SET status='paused' WHERE id=?",
            vec![pending.id.clone().into()],
        ))
        .await
        .unwrap();
        engine.worker_step().await.unwrap();
        db.execute(store::sql(
            "UPDATE review_jobs SET status='queued' WHERE id=?",
            vec![pending.id.clone().into()],
        ))
        .await
        .unwrap();
    }
    engine.prune_all_orphans().await.unwrap();
    let saved = engine.detail(1, &version).await.unwrap();
    assert!(!saved.lifecycle.is_empty());
    assert!(!engine
        .holding(1, &version, 0, 100)
        .await
        .unwrap()
        .items
        .is_empty());
    // The source can disappear after the input snapshot without invalidating
    // artifacts still needed by an atomic publication.
    db.execute(store::sql("DELETE FROM pattern_events WHERE id=1", vec![]))
        .await
        .unwrap();
    engine.prune_all_orphans().await.unwrap();
    assert!(engine.detail(1, &version).await.is_ok());
}

#[tokio::test]
async fn missing_staged_result_fails_once_without_replacing_published_heads() {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    seed(&db, "RB0", 1).await;
    seed(&db, "SA0", 2).await;
    let engine = ReviewEngine::new(db.clone());
    let initial = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &initial.id).await;
    engine.worker_step().await.unwrap();
    engine.worker_step().await.unwrap();
    let heads = db
        .query_all(store::sql(
            "SELECT result_version FROM review_current ORDER BY event_id",
            vec![],
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.try_get::<String>("", "result_version").unwrap())
        .collect::<Vec<_>>();
    let job = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &job.id).await;
    engine.worker_step().await.unwrap();
    db.execute(store::sql(
        "UPDATE review_staging SET result_version='missing-result' WHERE job_id=?",
        vec![job.id.clone().into()],
    ))
    .await
    .unwrap();
    let failed = engine.worker_step().await.unwrap().unwrap();
    assert_eq!(failed.status, "failed");
    assert!(failed.errors.iter().any(|s| s.contains("missing results")));
    assert_eq!(store::revision(&db).await.unwrap(), 1);
    let after = db
        .query_all(store::sql(
            "SELECT result_version FROM review_current ORDER BY event_id",
            vec![],
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.try_get::<String>("", "result_version").unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        after, heads,
        "failed publication preserves the entire previously published snapshot"
    );
    assert!(engine.worker_step().await.unwrap().is_none());
    let retry = engine
        .rebuild(ReviewRebuildRequest::default())
        .await
        .unwrap();
    install_job_calendar(&db, &retry.id).await;
    engine.worker_step().await.unwrap();
    assert_eq!(
        engine.worker_step().await.unwrap().unwrap().status,
        "completed"
    );
}

#[tokio::test]
async fn continuation_forward_only_join_filter_and_revision() {
    use crate::storage::continuation;
    use sea_orm::{ConnectionTrait, EntityTrait};
    let db = db().await;
    seed(&db, "RB0", 1).await;
    seed(&db, "MA0", 2).await;
    let mut e = pattern_events::Entity::find_by_id(1).one(&db).await.unwrap().unwrap();
    e.state = "pending".into();
    let c = Continuation { version: "continuation_v1".into(), group:"candidate".into(), ..Default::default() };
    continuation::save(&db,&e,&c).await.unwrap();
    let mut different = c.clone();
    different.group = "regular".into();
    continuation::save(&db,&e,&different).await.unwrap();
    assert_eq!(continuation::display(&db,std::slice::from_ref(&e)).await[&1], c);
    let engine = ReviewEngine::new(db.clone());
    let j = engine.rebuild(ReviewRebuildRequest::default()).await.unwrap();
    install_job_calendar(&db, &j.id).await;
    for _ in 0..3 { engine.worker_step().await.unwrap(); }
    let mut q = ReviewQuery::default();
    q.filters.continuation_group = Some("small".into());
    let snapshot = engine.query("device", q.clone()).await.unwrap();
    assert_eq!(snapshot.page.total,1);
    assert_eq!(snapshot.page.items[0].continuation.as_ref(),Some(&c));
    assert_eq!(snapshot.continuation_stats[0].complete,0);
    let f = ContinuationFollow {
        window:"complete".into(),first_hit:Some(3),closes:vec![ContinuationClose::default();8],
        trade:Some(ContinuationTrade {included:true,net_r:Some(1.2),net:Some(120.),exit_ts:Some("2026-01-05 10:00:00".into()),..Default::default()}),
        ..Default::default()
    };
    db.execute(store::sql("UPDATE continuation_warnings SET follow_json=?",vec![serde_json::to_string(&f).unwrap().into()])).await.unwrap();
    let fresh = engine.query("device",q).await.unwrap();
    assert!(fresh.page.revision>snapshot.page.revision);
    assert_eq!(fresh.continuation_stats[0].complete,1);
    assert_eq!(fresh.continuation_stats[0].hits,1);
    assert_eq!(fresh.continuation_stats[0].mean_r,Some(1.2));
    let row=&fresh.page.items[0];
    let detail=engine.detail(row.event_id,&row.result_version).await.unwrap();
    assert_eq!(detail.summary.continuation,row.continuation);
    assert_eq!(row.continuation.as_ref().unwrap().follow.as_ref(),Some(&f));
    db.execute_unprepared("UPDATE pattern_events SET created_at='2099-01-01 00:00:00' WHERE id=1").await.unwrap();
    assert!(continuation::display(&db,&[e]).await.is_empty());
}

#[tokio::test]
async fn energy_regime_is_shared_and_published_without_recomputation() {
    use crate::storage::energy_regime;
    use sea_orm::{ConnectionTrait, EntityTrait};
    let db = db().await;
    // Preceding slot is frozen even with no signals and absent market data.
    let now = chrono::NaiveDateTime::parse_from_str("2026-01-05 09:32:01", "%Y-%m-%d %H:%M:%S").unwrap();
    energy_regime::record_due_bar(&db, now, None).await.unwrap();
    let mut events = vec![];
    for (symbol, id) in [("BU0", 1), ("PX0", 2), ("RB0", 3)] {
        seed(&db, symbol, id).await;
        let mut e = pattern_events::Entity::find_by_id(id).one(&db).await.unwrap().unwrap();
        e.state = "pending".into();
        energy_regime::observe(&db, &e).await.unwrap();
        events.push(e);
    }
    let live = energy_regime::display(&db, &events).await;
    assert_eq!(live.len(), 2);
    assert_eq!(live[&1], live[&2]);
    assert_eq!(live[&1].status, "unavailable");
    let count = db.query_one(store::sql("SELECT count(*) AS n FROM energy_regime_bars",vec![])).await.unwrap().unwrap();
    assert_eq!(count.try_get::<i64>("","n").unwrap(),1);
    let engine = ReviewEngine::new(db.clone());
    let j = engine.rebuild(ReviewRebuildRequest::default()).await.unwrap();
    install_job_calendar(&db, &j.id).await;
    for _ in 0..3 { engine.worker_step().await.unwrap(); }
    let page = engine.query("device", ReviewQuery::default()).await.unwrap().page;
    assert_eq!(page.total, 3);
    for row in page.items {
        assert_eq!(row.energy_regime.as_ref(), live.get(&row.event_id));
        let detail = engine.detail(row.event_id, &row.result_version).await.unwrap();
        assert_eq!(detail.summary.energy_regime, row.energy_regime);
    }
    db.execute_unprepared("UPDATE pattern_events SET created_at='2099-01-01 00:00:00' WHERE id=1").await.unwrap();
    assert!(!energy_regime::display(&db, &events).await.contains_key(&1));
}

fn strategy_query() -> StrategyReviewQuery {
    serde_json::from_value(serde_json::json!({"strategy":"n_pattern","mode":"continuous"})).unwrap()
}

#[tokio::test]
async fn unified_filters_preserve_the_path_and_revision() {
    let db = db().await;
    seed_summaries(&db, 64).await;
    let engine = ReviewEngine::new(db);
    engine.seed_paths().await.unwrap();
    let mut q = strategy_query();
    let all = engine.strategy_review(q.clone()).await.unwrap();
    assert_eq!(all.items.len(), 50);
    assert!(all.skipped > 0);
    q.offset = 50;
    q.revision = Some(all.revision);
    assert_eq!(
        engine.strategy_review(q.clone()).await.unwrap().items.len(),
        14
    );
    q.offset = 0;
    q.symbol = Some("P00".into());
    q.direction = Some("up".into());
    q.from = Some("2026-01-05".into());
    q.through = q.from.clone();
    q.state = Some("skipped".into());
    let filtered = engine.strategy_review(q.clone()).await.unwrap();
    assert_eq!(
        (
            filtered.total,
            filtered.closed,
            filtered.skipped,
            filtered.net_r
        ),
        (1, 0, 1, None)
    );
    let skipped = &filtered.items[0];
    assert_eq!(skipped.key, "3");
    assert_eq!(skipped.blocked_by.as_deref(), Some("2"));
    assert_eq!(skipped.summary.entry_ts, None);
    assert_eq!(skipped.summary.net_r, None);
    q.mode = ReviewMode::Independent;
    q.state = None;
    let original = engine.strategy_review(q.clone()).await.unwrap();
    assert_eq!(original.closed, 1);
    assert_eq!(original.skipped, 0);
    assert!(original.items[0].summary.net_r.is_some());
    q.revision = Some(all.revision + 1);
    assert!(engine.strategy_review(q).await.is_err());
}

#[tokio::test]
async fn unified_zone_restart_retractions_and_daily_rebuild() -> anyhow::Result<()> {
    use sea_orm::ConnectionTrait;
    let db = db().await;
    let mut config = crate::config::Config::default();
    config.data_source.primary_source = "offline".into();
    let svc = crate::service::Services::new(
        db.clone(),
        config,
        std::env::temp_dir().join("review-zone-test.json"),
    )
    .await?;
    svc.seed_symbols("RB0").await?;
    seed(&db, "RB0", 42).await;
    db.execute_unprepared("INSERT INTO klines(symbol,timeframe,ts,open,high,low,close,volume,hold,source) VALUES('RB0','15m','2026-01-05 09:45:00',95,99,94,98,1,1,'derived')").await?;
    db.execute(store::sql("INSERT INTO zone_state SELECT 'RB0',?,0.5,1,1,coalesce(sum(revision),0),'2026-01-05 09:45:00','2026-01-05 09:45:00',1,'x',1,x'','{}' FROM market_series_revisions WHERE symbol='RB0' AND timeframe IN ('15m','rollovers')",vec![crate::analyze::zone::VERSION.into()])).await?;
    let payload = serde_json::json!({"n":460,"verdict":{"accepted":true,"direction":"多","tags":["D"],"entry":200,"stop":180},"rc5":{"z":[-1,10,20],"entry":200,"stop":180}});
    db.execute(store::sql(
        "INSERT INTO zone_observations VALUES('RB0','2026-01-05 09:45:00',?)",
        vec![payload.to_string().into()],
    ))
    .await?;
    db.execute_unprepared("UPDATE zone_state SET n=460").await?;
    db.execute_unprepared("UPDATE symbols SET tick_size=1 WHERE code='RB0'")
        .await?;
    assert!(crate::storage::zone::execution_tail(&db, 2)
        .await?
        .is_empty());
    db.execute_unprepared("UPDATE symbols SET tick_size=0.5 WHERE code='RB0'")
        .await?;
    let tail = crate::storage::zone::execution_tail(&db, 2).await?;
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0].3.kind, "D");
    assert_eq!(tail[1].3.kind, "RC5");
    db.execute_unprepared("UPDATE zone_state SET n=462").await?;
    assert!(crate::storage::zone::execution_tail(&db, 2)
        .await?
        .is_empty());
    db.execute_unprepared("UPDATE zone_state SET n=460").await?;
    let engine = ReviewEngine::new(db.clone());
    let mut cursor = String::new();
    assert!(
        engine
            .strategy_step_for(&svc, &mut cursor, String::new())
            .await?
    );
    let mut q = strategy_query();
    assert_eq!(engine.strategy_review(q.clone()).await?.total, 0);
    q.strategy = ReviewStrategy::KeyZone;
    q.mode = ReviewMode::Independent;
    let page = engine.strategy_review(q.clone()).await?;
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].summary.plan.entry, Some(100.));
    assert_eq!(page.items[0].summary.plan.stop, Some(90.));
    assert_eq!(page.items[0].summary.event_id, 0);
    let engine = ReviewEngine::new(db.clone());
    assert!(
        !engine
            .strategy_step_for(&svc, &mut cursor, String::new())
            .await?
    );
    db.execute_unprepared("UPDATE zone_observations SET payload=json_set(payload,'$.verdict.accepted',json('false'));UPDATE zone_state SET generation=2").await?;
    assert!(
        engine
            .strategy_step_for(&svc, &mut cursor, String::new())
            .await?
    );
    let revised = engine.strategy_review(q.clone()).await?;
    assert_eq!(revised.total, 1);
    assert_eq!(revised.items[0].summary.level, "RC5");
    assert!(revised.revision > page.revision);
    // The next contract replaces the live observation log. Do not leave
    // a dangling open position or fabricate a settlement across the gap.
    db.execute_unprepared("UPDATE review_zone SET summary_json=json_set(summary_json,'$.state','pending','$.exit_price',NULL,'$.exit_ts',NULL,'$.net_r',NULL);
        DELETE FROM zone_observations;
        UPDATE zone_state SET generation=3,origin='2026-01-05 10:00:00',bar_end='2026-01-05 10:00:00'").await?;
    assert!(
        engine
            .strategy_step_for(&svc, &mut cursor, String::new())
            .await?
    );
    let retired = engine.strategy_review(q.clone()).await?;
    assert_eq!(retired.items[0].summary.state, "rollover");
    assert!(retired.items[0].summary.exit_price.is_none());
    db.execute_unprepared("UPDATE zone_state SET generation=4,origin='2026-01-05 09:45:00',bar_end='2026-01-05 09:45:00'").await?;
    assert!(
        engine
            .strategy_step_for(&svc, &mut cursor, "2026-01-05".into())
            .await?
    );
    assert_eq!(engine.strategy_review(q).await?.total, 0);
    db.execute_unprepared("UPDATE review_schedule SET rebuild_day='1999-01-01'")
        .await?;
    assert_eq!(engine.worker_step().await?.unwrap().status, "cancelled");
    db.execute_unprepared("UPDATE review_schedule SET rebuild_day='2026-01-05'")
        .await?;
    assert!(
        !engine
            .strategy_step_for(&svc, &mut cursor, "2026-01-05".into())
            .await?
    );
    assert_eq!(
        db.query_one(store::sql("SELECT count(*) n FROM pattern_events", vec![]))
            .await?
            .unwrap()
            .try_get::<i64>("", "n")?,
        1
    );
    Ok(())
}
