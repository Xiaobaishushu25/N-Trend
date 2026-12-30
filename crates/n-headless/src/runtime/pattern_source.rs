//! Enrich the immutable N observation once for the entire subscriber set.
use super::*;
use super::signal_hub::Subscribers;
use n_core::trader::signals::{SignalSource, SignalBatch};

pub async fn register_execution_signals(
    ctx: &Arc<ServerContext>,
    signals: &[n_core::storage::entities::pattern_events::Model],
) {
    // Covers both the periodic fallback and R4a delivery worker. It ensures
    // both callers re-check persisted conditions before dispatching a signal.
    let _registration_guard = ctx.execution_registration_lock.lock().await;
    let targets = Subscribers::for_source(ctx, SignalSource::Pattern).await;
    if targets.is_empty() {
        return;
    }
    let not_before = match super::signal_hub::not_before(ctx).await {
        Ok(ts) => ts,
        Err(e) => {
            tracing::error!("执行预警时间界限无效: {e}");
            return;
        }
    };
    let enabled = n_core::storage::repo::list_symbols(ctx.services.chart_reader(), true)
        .await
        .unwrap_or_default();
    let signals = signals
        .iter()
        .filter(|s| {
            n_core::trader::candidates::parse_time(&s.warning_ts).is_ok_and(|ts| ts >= not_before)
                && matches!(s.direction.as_str(), "up" | "down")
                && enabled.iter().any(|e| e.code == s.symbol)
                && targets.needs(s.id, &s.warning_ts, &s.symbol, s.entry_score)
        })
        .collect::<Vec<_>>();
    if signals.is_empty() {
        return;
    }
    let tq = ctx.services.data_source.tq_client().await;
    let codes = signals
        .iter()
        .map(|s| s.symbol.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let Ok(quotes) = tq.execution_quotes(&codes).await else {
        return;
    };
    let mut signal_bars = std::collections::HashMap::new();
    let mut raw_bars = std::collections::HashMap::new();
    for code in &codes {
        if let Ok(bars) = ctx.services.shared_bars_for(code, "15m").await {
            signal_bars.insert(code.clone(), bars);
        }
        if let Ok(rows) = ctx.services.shared_raw_for(code).await {
            raw_bars.insert(code.clone(), rows);
        }
    }
    let matched_models = signals.iter().map(|s| (*s).clone()).collect::<Vec<_>>();
    let quality_by_event = n_core::quality::store::display(&ctx.db, &matched_models).await;
    for signal in signals {
        let Some(bars) = signal_bars
            .get(&signal.symbol)
            .filter(|bars| !bars.is_empty())
        else {
            continue;
        };
        let Some(warning_time) = n_core::analyze::model::DT::from_bar_ts(&signal.warning_ts) else {
            continue;
        };
        if bars.len() - bars.partition_point(|bar| bar.dt <= warning_time)
            > n_core::analyze::outcome::PENDING_BARS
        {
            continue;
        }
        let Some(q) = quotes.get(&signal.symbol.to_uppercase()) else {
            continue;
        };
        let actual = if q.underlying_symbol.is_empty() {
            &q.instrument_id
        } else {
            q.underlying_symbol.rsplit('.').next().unwrap_or("")
        };
        let Ok(Some((contract, _, first))) =
            n_core::storage::actual::head(&ctx.db, &signal.symbol).await
        else {
            continue;
        };
        if first.is_empty()
            || signal.warning_ts < first
            || !contract.rsplit('.').next().is_some_and(|c| c.eq_ignore_ascii_case(actual))
        {
            continue;
        }
        if !n_core::trader::model::is_actual_futures_contract(actual)
            || !(0..=15).contains(&(chrono::Utc::now().timestamp() - q.timestamp))
        {
            continue;
        }
        let warning_context = raw_bars.get(&signal.symbol).and_then(|raw| {
            n_core::trader::candidates::warning_context(raw, &signal.warning_ts)
                .ok()
                .flatten()
        });
        let daily_trend = raw_bars
            .get(&signal.symbol)
            .and_then(|raw| n_core::trader::candidates::daily_trend(raw, &signal.warning_ts));
        let s1_wick_ratio = n_core::analyze::model::DT::from_bar_ts(&signal.s1_ts)
            .filter(|s1| *s1 < warning_time)
            .and_then(|s1| bars.binary_search_by_key(&s1, |bar| bar.dt).ok())
            .and_then(|i| {
                n_core::trader::strategy::s1_target_wick_ratio(
                    &bars[i],
                    &signal.direction,
                    signal.s1_price,
                )
            });
        // 冻结在 S1 拐点可得的 15m ATR20（SMA(TR), rollover-aware），避免以后重算口径漂移。
        let s1_atr20 = n_core::analyze::model::DT::from_bar_ts(&signal.s1_ts)
            .filter(|s1| *s1 < warning_time)
            .and_then(|s1| bars.binary_search_by_key(&s1, |bar| bar.dt).ok())
            .and_then(|i| {
                n_core::analyze::indicators::atr_iter(bars, n_core::analyze::model::ATR_PERIOD)
                    .nth(i)
                    .flatten()
            });
        // 预警K线之前（不含预警K线）的 15m ATR20/ATR60；与 2026-12-20 复核脚本同口径。
        let atr_ratio =
            n_core::trader::candidates::atr_ratio_before_warning(bars, &signal.warning_ts);
        let quality = quality_by_event.get(&signal.id);
        let v3_clean = quality.and_then(|q| q.v3.as_ref().and_then(|v| v.v3_clean));
        let mut payload = serde_json::to_value(signal).unwrap_or_default();
        payload["s1_wick_ratio"] = serde_json::json!(s1_wick_ratio);
        payload["s1_atr20"] = serde_json::json!(s1_atr20);
        payload["atr_ratio"] = serde_json::json!(atr_ratio);
        if let Some(v3) = v3_clean {
            payload["v3_clean"] = serde_json::json!(v3);
        }
        if let Some(q) = quality {
            payload["quality"] = serde_json::to_value(q).unwrap_or_default();
        }
        payload["source_evidence"] = payload.clone();
        if let Some(trend) = &daily_trend {
            if let Some(source) = payload["source_evidence"].as_object_mut() {
                source.insert(
                    "daily_trend".into(),
                    serde_json::to_value(trend).unwrap_or_default(),
                );
            }
        }
        payload["instrument_id"] = serde_json::json!(actual);
        payload["created_at_epoch"] = serde_json::json!(chrono::Utc::now().timestamp());
        payload["tick_size"] = serde_json::json!(q.tick);
        payload["warning_context"] = serde_json::json!(warning_context);
        targets
            .publish(
                SignalBatch::Pattern {
                    payload: &payload,
                    contract: actual,
                },
                not_before,
            )
            .await;
    }
}
