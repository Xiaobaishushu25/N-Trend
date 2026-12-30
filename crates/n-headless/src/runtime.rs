mod outbox_dispatch;
mod scan_queue;

use crate::quote_route::{SourceId, SwitchAttempt};
use crate::state::ServerContext;
use chrono::{Local, Timelike};
use n_core::notify::email::{
    event_email_payload_with_model, preclose_candidate_email_payload, preclose_email_payload,
    single_bar_email_payload, EventEmailKind,
};
use n_core::scheduler::CloseScanMode;
use n_core::service::{RefreshStats, ScanResult};
use n_core::trader::instances::QuoteBatch;
use n_core::trader::model::{ExecutionQuote, ReceivedExecutionQuote};
use n_protocol::NewNotificationHistoryItem;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Drain only the batches already waiting; retain every tick and its order.
pub(crate) fn drain_quote_batches(
    rx: &mut tokio::sync::mpsc::Receiver<QuoteBatch>,
    mut delivery: QuoteBatch,
) -> QuoteBatch {
    let waiting = rx.len();
    for _ in 0..waiting {
        if let Ok(batch) = rx.try_recv() {
            delivery.events.extend(batch.events);
            delivery.checkpoint = delivery.checkpoint.max(batch.checkpoint);
        } else {
            break;
        }
    }
    delivery
}

fn filter_quote_events(
    events: &[ReceivedExecutionQuote],
    subscriptions: &std::collections::HashSet<String>,
) -> Vec<ReceivedExecutionQuote> {
    events
        .iter()
        .filter(|event| {
            subscriptions.contains(&event.symbol.to_uppercase())
                || subscriptions.contains(&event.quote.instrument_id.to_uppercase())
        })
        .cloned()
        .collect()
}

async fn handle_quote_gap(quote_ctx: &ServerContext, reason: &str, since: Option<i64>) {
    quote_ctx.quote_route.note_gap();
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            if let Err(e) = r.engine.quote_gap_since(reason, since).await {
                tracing::error!("实例 {} 行情缺口保存失败: {e}", r.definition.id);
            }
        }
    } else if let Err(e) = quote_ctx
        .execution_engine
        .quote_gap_since(reason, since)
        .await
    {
        tracing::error!("行情缺口保存失败: {e}");
    }
}

pub(crate) async fn handle_market_recovered(quote_ctx: &ServerContext) {
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            if r.engine.market_recovered().await {
                tracing::info!(
                    instance_id = %r.definition.id,
                    "执行行情连接恢复，报单仍需本合约有效新盘口"
                );
            }
        }
    } else if quote_ctx.execution_engine.market_recovered().await {
        tracing::info!("执行行情连接恢复，报单仍需本合约有效新盘口");
    }
}

async fn handle_market_unavailable(quote_ctx: &ServerContext, since: Option<i64>) {
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            r.engine.market_unavailable_since(since).await;
        }
    } else {
        quote_ctx
            .execution_engine
            .market_unavailable_since(since)
            .await;
    }
}

async fn handle_market_poll_failed(quote_ctx: &ServerContext) {
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            r.engine.market_poll_failed().await;
        }
    } else {
        quote_ctx.execution_engine.market_poll_failed().await;
    }
}

async fn handle_shadow_quote_gap(quote_ctx: &ServerContext, since: Option<i64>) {
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            if let Err(e) = r.engine.shadow_quote_gap(since).await {
                tracing::error!(instance_id = %r.definition.id, "影子行情缺口保存失败: {e}");
            }
        }
    } else if let Err(e) = quote_ctx.execution_engine.shadow_quote_gap(since).await {
        tracing::error!("影子行情缺口保存失败: {e}");
    }
}

pub(crate) async fn dispatch_quote_events(
    quote_ctx: &ServerContext,
    events: Vec<(String, ExecutionQuote)>,
    received_at: i64,
    received: Instant,
    checkpoint: Option<i64>,
) {
    if events.is_empty() && checkpoint.is_none() {
        return;
    }
    static NEXT_BATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let batch_id = NEXT_BATCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dispatch = Instant::now();
    let events: Vec<_> = events
        .into_iter()
        .map(|(symbol, quote)| ReceivedExecutionQuote {
            symbol,
            quote,
            received_at,
        })
        .collect();
    if let Some(manager) = quote_ctx.instances.get() {
        let listing = Instant::now();
        let accounts = manager.all().await;
        let list_us = listing.elapsed().as_micros();
        let mut stages = Vec::with_capacity(accounts.len());
        for r in &accounts {
            let lookup = Instant::now();
            let (revision, plan) = r.engine.quote_routing().await;
            let filtering = Instant::now();
            let events = filter_quote_events(&events, &plan.symbols);
            let enqueue = Instant::now();
            let count = events.len();
            let stage = |send_us| (r.definition.id.as_str(), revision, count,
                (filtering - lookup).as_micros(), (enqueue - filtering).as_micros(), send_us);
            if events.is_empty() && checkpoint.is_none() {
                stages.push(stage(0));
                continue;
            }
            match r.quote_tx.try_send(QuoteBatch {
                batch_id, received: Some(received),
                events, checkpoint, dispatch_elapsed: enqueue - dispatch, enqueued: Some(enqueue),
            }) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(batch))
                    if !batch.events.is_empty() =>
                {
                    let mut dropped = r.quote_gap.lock().await;
                    r.dropped_ticks.fetch_add(batch.events.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    r.dropped_batches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if dropped.is_empty() {
                        tracing::warn!(
                            instance_id = %r.definition.id,
                            dropped_ticks = batch.events.len(),
                            "本实例行情消费队列已满，启动缺口保护"
                        );
                    }
                    for event in batch.events {
                        let quote = event.quote;
                        let at = dropped
                            .entry(quote.instrument_id.to_ascii_uppercase())
                            .or_insert(quote.timestamp);
                        *at = (*at).max(quote.timestamp);
                    }
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    tracing::warn!(instance_id = %r.definition.id, "实例行情消费者已关闭");
                }
            }
            stages.push(stage(enqueue.elapsed().as_micros()));
        }
        if received.elapsed() >= Duration::from_millis(20) {
            tracing::warn!(batch_id, pre_dispatch_us = (dispatch - received).as_micros(),
                list_us, dispatch_us = dispatch.elapsed().as_micros(),
                account_revision_ticks_lookup_filter_send_us = ?stages, "EXEC_SLOW_DISPATCH");
        }
    }
    if quote_ctx.instances.get().is_none() {
        if let Err(e) = apply_execution_quote_batch(
            &quote_ctx.execution_engine,
            QuoteBatch { batch_id, received: Some(received), events, checkpoint, ..Default::default() },
        )
        .await
        {
            tracing::warn!("执行行情推进失败: {e}");
        }
    }
}

pub(crate) async fn apply_execution_quote_batch(
    engine: &n_core::trader::ExecutionEngine,
    batch: QuoteBatch,
) -> anyhow::Result<()> {
    if !batch.events.is_empty() {
        if let Err(error) = engine.on_received_quote_batch(batch.events).await {
            engine.shadow_quote_gap(None).await?;
            return Err(error);
        }
    }
    if let Some(at) = batch.checkpoint {
        engine.record_shadow_market_checkpoint(at).await?;
    }
    Ok(())
}

fn market_checkpoint(last: &mut i64, at: i64) -> Option<i64> {
    if at - *last >= 60 {
        *last = at;
        Some(at)
    } else {
        None
    }
}

struct SignalRegistrationTarget {
    engine: Arc<n_core::trader::ExecutionEngine>,
    definition: n_core::trader::strategy::StrategyDefinition,
    created_at: Option<i64>,
    registered: std::collections::HashSet<i64>,
}

impl SignalRegistrationTarget {
    fn accepts(&self, symbol: &str, score: f64) -> bool {
        self.definition.accepts_symbol(symbol) && (score >= 2.5 || self.definition.uses_v3_clean())
    }

    fn needs(&self, id: i64, warning_ts: &str) -> bool {
        !self.registered.contains(&id)
            && self.created_at.is_none_or(|created| {
                chrono::NaiveDateTime::parse_from_str(warning_ts, "%Y-%m-%d %H:%M:%S")
                    .ok()
                    .and_then(|d| d.and_local_timezone(Local).single())
                    .is_some_and(|d| d.timestamp() >= created)
            })
    }
}

fn registered_event_ids(
    conditions: Vec<n_core::trader::ConditionOrder>,
    strategy_id: &str,
) -> std::collections::HashSet<i64> {
    conditions
        .into_iter()
        .filter(|c| c.origin.strategy_id == strategy_id)
        .filter_map(|c| c.event_id)
        .collect()
}

/// Owned by main until the server has finished shutting down. Never drop a
/// Tokio Runtime directly inside an async context (its Drop would block).
pub(crate) struct ExecutionPool(Option<tokio::runtime::Runtime>);

impl ExecutionPool {
    pub(crate) fn new() -> std::io::Result<Self> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ntrend-exec")
            .enable_all()
            .build()
            .map(|rt| Self(Some(rt)))
    }

    pub(crate) fn handle(&self) -> tokio::runtime::Handle {
        self.0.as_ref().unwrap().handle().clone()
    }
}

impl Drop for ExecutionPool {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

pub fn spawn_runtime_tasks(ctx: Arc<ServerContext>, close_scan_mode: CloseScanMode, execution: tokio::runtime::Handle) {
    spawn_scheduler_lag_monitor(ctx.clone());
    if !n_core::storage::outbox::LEGACY_DIRECT_PUBLISH {
        outbox_dispatch::spawn(ctx.clone());
    }
    let scan_wake = Arc::new(tokio::sync::Notify::new());
    scan_queue::spawn(ctx.clone(), scan_wake.clone(), close_scan_mode);
    spawn_review_worker(ctx.clone());
    spawn_scheduler(ctx.clone());
    spawn_scan_maintenance(ctx.clone(), close_scan_mode);
    spawn_quote_poller(ctx.clone());
    spawn_live_chart_publisher(ctx.clone());
    spawn_chart_recovery_publisher(ctx.clone());
    spawn_tq_bar_event_consumer(ctx.clone(), scan_wake);
    spawn_tq_warmup(ctx.clone());
    spawn_trader_stream(ctx.clone());
    spawn_execution(ctx.clone(), &execution);
    crate::quote_route::spawn_route_watch(ctx.clone());
    spawn_entry_factor_history(ctx.clone());
    spawn_execution_contract_history(ctx.clone());
    spawn_continuation_observer(ctx.clone());
    crate::instance_runtime::spawn(ctx, execution);
}

fn spawn_scheduler_lag_monitor(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let scheduled = timer.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let lag = scheduled.elapsed();
            if lag >= Duration::from_millis(500) {
                tracing::warn!(
                    scheduler_lag_ms = lag.as_millis(),
                    "服务端 Tokio 定时任务唤醒延迟"
                );
            }
        }
    });
}

fn spawn_chart_recovery_publisher(ctx: Arc<ServerContext>) {
    let mut updates = ctx.services.subscribe_chart_recovery();
    let owner = Arc::downgrade(&ctx);
    tokio::spawn(async move {
        loop {
            let update = updates.recv().await;
            let Some(ctx) = owner.upgrade() else { break };
            match update {
                Ok(update) => {
                    let symbol = update.symbol.clone();
                    ctx.realtime_hub
                        .broadcast_chart_history(
                            ctx.next_event_seq(),
                            &symbol,
                            serde_json::json!(update),
                        )
                        .await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    broadcast_data_updated(&ctx, 0, 0).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

fn spawn_entry_factor_history(ctx: Arc<ServerContext>) {
    use n_core::analyze::model::Bar;
    use n_core::storage::repo;
    use n_core::trader::{instances::DEFAULT_INSTANCE, strategy::N_STRATEGY};
    use std::collections::HashMap;

    tokio::spawn(async move {
        let mut applied = HashMap::<String, Arc<Vec<Bar>>>::new();
        let mut timer = tokio::time::interval(Duration::from_secs(15));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let Some(manager) = ctx.instances.get() else {
                continue;
            };
            let Ok(runtime) = manager.get(DEFAULT_INSTANCE).await else {
                continue;
            };
            let engine = &runtime.engine;
            if engine.definition().await.strategy_id != N_STRATEGY {
                applied.clear();
                continue;
            }
            let Ok(symbols) = repo::list_symbols(&ctx.db, true).await else {
                continue;
            };
            for symbol in symbols {
                let Ok(Ok(bars)) = tokio::time::timeout(
                    Duration::from_secs(2),
                    ctx.services.shared_bars_for(&symbol.code, "60m"),
                )
                .await
                else {
                    continue;
                };
                if !applied
                    .get(&symbol.code)
                    .is_some_and(|old| Arc::ptr_eq(old, &bars))
                {
                    engine
                        .update_entry_factor_history(&symbol.code, &bars)
                        .await;
                    applied.insert(symbol.code, bars);
                }
            }
        }
    });
}

fn spawn_continuation_observer(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(15));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            if ctx.is_shutting_down.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            if let Some(manager) = ctx.instances.get() {
                let fees = ctx.fee_schedule.read().await.fees.clone();
                if let Err(error) = n_core::storage::continuation::refresh(
                    &ctx.db, manager, &ctx.services.data_source, &fees,
                ).await {
                    tracing::warn!(%error, "浅回撤观察刷新失败，将自动重试");
                }
            }
        }
    });
}

fn spawn_execution_contract_history(ctx: Arc<ServerContext>) {
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    use n_core::fetch::kline::Kline;
    use n_core::session::SessionCalendar;
    use n_core::trader::ExecutionEngine;

    tokio::spawn(async move {
        let mut history = HashMap::<String, (i64, Vec<Kline>)>::new();
        let mut retry_at = HashMap::<String, Instant>::new();
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let shanghai = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        loop {
            interval.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let engines = if let Some(manager) = ctx.instances.get() {
                manager
                    .all()
                    .await
                    .into_iter()
                    .map(|r| r.engine.clone())
                    .collect::<Vec<_>>()
            } else {
                vec![ctx.execution_engine.clone()]
            };
            let now = chrono::Utc::now().timestamp();
            let mut subscriptions = BTreeMap::<String, Vec<Arc<ExecutionEngine>>>::new();
            let mut history_due = BTreeSet::new();
            let mut five_minute = BTreeSet::new();
            for engine in engines {
                history_due.extend(engine.p3_shadow_history_due(now).await);
                let mut symbols = engine.p3_shadow_history_symbols().await;
                symbols.extend(engine.p4_ak_history_symbols().await);
                let ak = engine.target_ak_history_symbols().await;
                five_minute.extend(ak.iter().cloned());
                symbols.extend(ak);
                for symbol in symbols {
                    subscriptions
                        .entry(symbol)
                        .or_default()
                        .push(engine.clone());
                }
            }
            history.retain(|symbol, _| subscriptions.contains_key(symbol));
            retry_at.retain(|symbol, _| subscriptions.contains_key(symbol));

            for (symbol, watchers) in subscriptions {
                let needs_ak = five_minute.contains(&symbol);
                let bucket = now - now.rem_euclid(if needs_ak { 300 } else { 900 });
                let before_close = chrono::DateTime::from_timestamp(bucket - 1, 0)
                    .unwrap()
                    .with_timezone(&shanghai)
                    .naive_local();
                let instrument = symbol
                    .split_once('.')
                    .map_or(symbol.as_str(), |(_, code)| code);
                let due = history_due.contains(&symbol)
                    || history.get(&symbol).is_none_or(|(loaded, _)| {
                        *loaded < bucket
                            && SessionCalendar::get(instrument)
                                .is_in_trading_time_naive(&before_close)
                    });
                if due
                    && retry_at
                        .get(&symbol)
                        .is_none_or(|time| Instant::now() >= *time)
                {
                    retry_at.insert(symbol.clone(), Instant::now() + Duration::from_secs(10));
                    let fetch = ctx.services.data_source.fetch_tq_minute(&symbol, "5m", 240);
                    if let Ok(Ok(mut raw)) =
                        tokio::time::timeout(Duration::from_secs(5), fetch).await
                    {
                        // Cache only bars that were complete when this request started.
                        raw.retain(|bar| {
                            n_core::trader::candidates::parse_time(&bar.datetime)
                                .is_ok_and(|end| end <= now)
                        });
                        let latest = raw.last().and_then(|bar| {
                            n_core::trader::candidates::parse_time(&bar.datetime).ok()
                        });
                        if let Some(latest) = latest {
                            history.insert(symbol.clone(), (latest, raw));
                        }
                    }
                }
                let bars = history
                    .get(&symbol)
                    .map_or(&[][..], |(_, bars)| bars.as_slice());
                for engine in watchers {
                    if needs_ak {
                        if let Err(error) = engine.on_target_ak_history(&symbol, bars).await {
                            tracing::warn!(%symbol, %error, "S1 反向 5 分钟 K 线保护处理失败");
                        }
                    }
                    if let Err(error) = engine.on_p3_shadow_history(&symbol, bars).await {
                        tracing::warn!(%symbol, %error, "P3影子收盘行情保存失败");
                    }
                    if let Err(error) = engine.on_p4_ak_history(&symbol, bars).await {
                        tracing::warn!(%symbol, %error, "P4反向K线保护处理失败");
                    }
                }
            }
        }
    });
}

fn spawn_review_worker(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        let mut calendar_check = Instant::now() - Duration::from_secs(60);
        let mut previous = String::new();
        loop {
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                break;
            }
            if calendar_check.elapsed() >= Duration::from_secs(60) {
                let review = ctx.review.clone();
                let manager = ctx.instances.get().cloned();
                if let Err(error) = tokio::task::spawn_blocking(move || {
                    let snapshots = review.evict_expired_snapshots();
                    let indexes = manager.map_or(0, |m| m.evict_expired_trace_indexes());
                    if snapshots + indexes > 0 {
                        tracing::info!(snapshots, indexes, "已回收过期复盘缓存");
                    }
                })
                .await
                {
                    tracing::warn!(%error, "复盘缓存清理任务失败");
                }
                if let Err(e) = ctx.review.initialize().await {
                    tracing::error!("review initialize: {e:#}");
                }
                calendar_check = Instant::now();
            }
            let mut busy = false;
            match ctx.review.worker_step().await {
                Ok(Some(job)) => {
                    busy = job.status == "running";
                    let key = format!("{}:{}:{}", job.id, job.status, job.completed_symbols);
                    if key != previous {
                        previous = key;
                        let seq = ctx.next_event_seq();
                        ctx.realtime_hub.broadcast(seq,"review.changed",serde_json::json!({"job_id":job.id,"status":job.status,"completed_symbols":job.completed_symbols,"total_symbols":job.total_symbols,"revision":job.revision})).await;
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::error!("review worker: {e:#}"),
            }
            tokio::time::sleep(Duration::from_millis(if busy { 100 } else { 5000 })).await;
        }
    });
}

pub async fn register_execution_signals(
    ctx: &Arc<ServerContext>,
    signals: &[n_core::storage::entities::pattern_events::Model],
) {
    // Covers both the periodic fallback and R4a delivery worker. It ensures
    // both callers re-check persisted conditions before dispatching a signal.
    let _registration_guard = ctx.execution_registration_lock.lock().await;
    // Deduplication is per instance, never global across accounts.
    let not_before =
        match n_core::storage::repo::get_setting(&ctx.db, "execution_signal_not_before").await {
            Ok(Some(value)) => match value.parse::<i64>() {
                Ok(ts) => ts,
                Err(_) => {
                    tracing::error!("执行预警时间界限无效，停止注册新入场");
                    return;
                }
            },
            Ok(None) => 0,
            Err(error) => {
                tracing::error!("无法读取执行预警时间界限: {error}");
                return;
            }
        };
    let enabled = n_core::storage::repo::list_symbols(&ctx.db, true)
        .await
        .unwrap_or_default();
    let engines = if let Some(manager) = ctx.instances.get() {
        manager
            .all()
            .await
            .into_iter()
            .map(|r| {
                let created = (r.definition.id != "default").then_some(r.definition.created_at);
                (r.engine.clone(), created)
            })
            .collect::<Vec<_>>()
    } else {
        vec![(ctx.execution_engine.clone(), None)]
    };
    let mut targets = Vec::new();
    for (engine, created_at) in engines {
        if engine.paused().await {
            continue;
        }
        let definition = engine.definition().await;
        let registered = registered_event_ids(engine.list_conditions().await, &definition.strategy_id);
        targets.push(SignalRegistrationTarget {
            engine,
            definition,
            created_at,
            registered,
        });
    }
    let signals = signals
        .iter()
        .filter(|s| {
            n_core::trader::candidates::parse_time(&s.warning_ts).is_ok_and(|ts| ts >= not_before)
                && matches!(s.direction.as_str(), "up" | "down")
                && enabled.iter().any(|e| e.code == s.symbol)
                && targets.iter().any(|t| {
                    t.needs(s.id, &s.warning_ts)
                        && t.accepts(&s.symbol, s.entry_score)
                })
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
                n_core::analyze::indicators::atr(bars, n_core::analyze::model::ATR_PERIOD)[i]
            });
        // 预警K线之前（不含预警K线）的 15m ATR20/ATR60；与 2026-12-20 复核脚本同口径。
        let atr_ratio =
            n_core::trader::candidates::atr_ratio_before_warning(bars, &signal.warning_ts);
        let quality = quality_by_event.get(&signal.id);
        let v3_clean = quality.and_then(|q| q.v3.as_ref().and_then(|v| v.v3_clean));
        for target in &targets {
            let engine = &target.engine;
            if !target.needs(signal.id, &signal.warning_ts)
                || engine.paused().await
                || !target.accepts(&signal.symbol, signal.entry_score)
            {
                continue;
            }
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
            payload["multiplier"] = serde_json::json!(engine.broker_client().multiplier(actual));
            payload["warning_context"] = serde_json::json!(warning_context);
            if let Err(e) = engine
                .dispatch(n_core::trader::strategy::StrategyEvent::Signal {
                    source: n_core::trader::strategy::N_STRATEGY.into(),
                    payload,
                })
                .await
            {
                tracing::warn!("预警 {} 注册交易任务失败: {e}", signal.id);
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CtpSubscriptionPlan {
    subscribe_contracts: Vec<String>,
    pub(crate) raw_codes: Vec<String>,
    contract_to_symbol: std::collections::HashMap<String, String>,
    /// Only the current main contract for each continuous symbol (e.g. `EB2701` -> `EB0`).
    /// Keeps held/old contracts out of `live_chart` updates.
    main_contract_to_symbol: std::collections::HashMap<String, String>,
}

fn actual_contract_from_quote(q: &ExecutionQuote) -> Option<String> {
    let from_underlying = q.underlying_symbol.rsplit('.').next().unwrap_or("");
    if n_core::trader::model::is_actual_futures_contract(from_underlying) {
        return Some(from_underlying.to_string());
    }
    if n_core::trader::model::is_actual_futures_contract(&q.instrument_id) {
        return Some(q.instrument_id.clone());
    }
    None
}

fn latest_rollover_contracts(
    rollovers: &[n_core::storage::entities::rollovers::Model],
) -> std::collections::HashMap<String, String> {
    use n_core::trader::model::is_actual_futures_contract;
    let mut latest_by_sym = std::collections::HashMap::<String, (bool, String, String)>::new();
    for row in rollovers {
        if !is_actual_futures_contract(&row.to_contract) {
            continue;
        }
        let sym = row.symbol.to_uppercase();
        let replace = latest_by_sym.get(&sym).is_none_or(|(confirmed, ts, _)| {
            (row.confirmed, row.ts.as_str()) > (*confirmed, ts.as_str())
        });
        if replace {
            latest_by_sym.insert(
                sym,
                (row.confirmed, row.ts.clone(), row.to_contract.clone()),
            );
        }
    }
    latest_by_sym
        .into_iter()
        .map(|(sym, (_, _, contract))| (sym, contract))
        .collect()
}

fn ctp_chart_symbol_for_tick<'a>(
    main_contract_to_symbol: &'a std::collections::HashMap<String, String>,
    instrument_id: &str,
) -> Option<&'a str> {
    main_contract_to_symbol
        .get(&instrument_id.to_uppercase())
        .map(String::as_str)
}

fn advance_ctp_cursor(cursor: u64, event: &n_core::trader::CtpMarketEvent) -> u64 {
    cursor.max(event.seq_id())
}

/// CTP 端口候选：被禁用/停用的账户不参与供数。
async fn ctp_port_candidates(quote_ctx: &ServerContext) -> Vec<crate::quote_route::PortCandidate> {
    let mut candidates = Vec::new();
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            if matches!(r.broker, n_core::trader::broker::BrokerClient::Disabled(_)) {
                continue;
            }
            let n_core::trader::instances::AccountKind::Ctp {
                port, broker_id, ..
            } = &r.account.kind
            else {
                continue;
            };
            if *port == 0 {
                continue;
            }
            // 桥接自报的 broker_id 优先：账户文件里的可能是模板值（如 9999）。
            let snapshot_broker = r
                .snapshot
                .read()
                .await
                .get("health")
                .and_then(|h| h["broker_id"].as_str())
                .map(str::to_owned)
                .unwrap_or_default();
            candidates.push(crate::quote_route::PortCandidate {
                port: *port,
                broker_id: if snapshot_broker.is_empty() {
                    broker_id.clone()
                } else {
                    snapshot_broker
                },
                enabled: true,
            });
        }
    }
    candidates
}

/// 确定性端口顺序（文档 §9.2）：强制端口 > `preferred_ports` > 沿用当前源 > 端口升序。
///
/// 这里不再有任何"实盘优先于 SimNow"的隐式加权：顺序只由配置和当前生效源决定。
async fn ordered_ctp_ports(quote_ctx: &ServerContext, pinned: Option<u16>) -> Vec<u16> {
    let cfg = quote_ctx.services.config().await.quote_route;
    let candidates = ctp_port_candidates(quote_ctx).await;
    let current = quote_ctx.quote_route.current_port();
    let ports = crate::quote_route::ctp_port_order(&cfg, &candidates, pinned.or(current));
    if let Some(pinned) = pinned {
        return vec![pinned]
            .into_iter()
            .filter(|port| !cfg.market_port_disabled(*port))
            .collect();
    }
    ports
}

async fn resolve_quote_source(quote_ctx: &ServerContext) -> n_core::trader::QuoteSource {
    // 强制源是最高优先级，任何 mode 都不得覆盖。
    if let Some(source) = quote_ctx.quote_route.forced_quote_source() {
        return source;
    }
    if let Ok(val) = std::env::var("NTREND_QUOTE_SOURCE") {
        if val.eq_ignore_ascii_case("ctp") {
            return n_core::trader::QuoteSource::Ctp;
        }
        if val.eq_ignore_ascii_case("tianqin") {
            return n_core::trader::QuoteSource::Tianqin;
        }
    }
    if let Some(source) = quote_ctx.quote_route.auto_source() {
        return match source {
            SourceId::Tianqin => n_core::trader::QuoteSource::Tianqin,
            SourceId::Ctp(_) => n_core::trader::QuoteSource::Ctp,
        };
    }
    if let Some(manager) = quote_ctx.instances.get() {
        let runtimes = manager.all().await;
        if runtimes.is_empty() {
            return quote_ctx.execution_engine.get_config().await.quote_source;
        }
        let has_ctp_account = runtimes.iter().any(|r| {
            matches!(
                r.account.kind,
                n_core::trader::instances::AccountKind::Ctp { .. }
            ) && !matches!(r.broker, n_core::trader::broker::BrokerClient::Disabled(_))
        });
        if !has_ctp_account {
            return n_core::trader::QuoteSource::Tianqin;
        }
        let mut wants_ctp = false;
        for r in &runtimes {
            if r.engine.get_config().await.quote_source == n_core::trader::QuoteSource::Ctp {
                wants_ctp = true;
                break;
            }
        }
        if !wants_ctp {
            return n_core::trader::QuoteSource::Tianqin;
        }
        // 实例要 CTP 时，再由确定性选源决定 CTP 是否真的可用
        // （例如 allow_simnow=false 且只剩 SimNow 账户 → 才退天勤）。
        let cfg = quote_ctx.services.config().await.quote_route;
        let candidates = ctp_port_candidates(quote_ctx).await;
        let tianqin = quote_ctx.services.data_source.tq_is_available();
        let selection = crate::quote_route::select_source(
            &cfg,
            &candidates,
            tianqin,
            quote_ctx
                .quote_route
                .current_port()
                .map(crate::quote_route::SourceId::Ctp),
        );
        if selection.source() == Some(crate::quote_route::SourceId::Tianqin) {
            n_core::trader::QuoteSource::Tianqin
        } else {
            n_core::trader::QuoteSource::Ctp
        }
    } else {
        quote_ctx.execution_engine.get_config().await.quote_source
    }
}

// 所有网络步骤共享排队时确定的截止时间。长轮询也要能被新指令唤醒。
async fn route_io<T>(
    route: &crate::quote_route::RouteRuntime,
    attempt: Option<SwitchAttempt>,
    io: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let interrupted = async {
        while route.attempt() == attempt {
            route.wake.notified().await;
        }
    };
    tokio::select! {
        result = io => result,
        _ = interrupted => anyhow::bail!("路由指令已更新"),
        _ = async {
            if let Some(p) = attempt {
                tokio::time::sleep_until(p.deadline.into()).await;
            } else {
                std::future::pending::<()>().await;
            }
        } => anyhow::bail!("行情切换提交超时"),
    }
}

async fn retry_delay(route: &crate::quote_route::RouteRuntime, delay: Duration) {
    tokio::select! {
        _ = tokio::time::sleep(delay) => {},
        _ = route.wake.notified() => {},
    }
}

fn record_quote_route(
    route: &crate::quote_route::RouteRuntime,
    source: SourceId,
    stream_id: &str,
    attempt: Option<SwitchAttempt>,
    gate: &mut crate::quote_route::TickGate,
) -> bool {
    let Some(changed) = route.commit_stream(source, stream_id, attempt) else {
        return false;
    };
    if changed {
        tracing::info!(source = %source, "执行行情源已提交，重置 TickGate 排序水位");
        tracing::info!(target: "audit", source = %source, "执行行情源提交");
        gate.on_source_commit();
    }
    true
}

pub(crate) async fn collect_ctp_subscriptions(
    quote_ctx: &ServerContext,
    continuous_cache: &mut std::collections::HashMap<String, (String, Instant)>,
) -> CtpSubscriptionPlan {
    use n_core::trader::model::is_actual_futures_contract;
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    let started = Instant::now();
    let mut raw_set = BTreeSet::<String>::new();
    let mut contracts_by_upper = BTreeMap::<String, String>::new();
    let mut contract_to_symbol = HashMap::<String, String>::new();
    let mut main_contract_to_symbol = HashMap::<String, String>::new();
    let mut continuous_symbols = BTreeSet::<String>::new();

    let mut record_engine = |plan: &n_core::trader::execution::QuoteRoutingSnapshot| {
        for code in plan.contracts.iter().chain(plan.subscriptions.iter().map(|s| &s.symbol)) {
            raw_set.insert(code.clone());
            if is_actual_futures_contract(code) {
                contracts_by_upper.entry(code.to_uppercase()).or_insert_with(|| code.clone());
            } else {
                continuous_symbols.insert(code.to_uppercase());
            }
        }
        for (contract, symbol) in plan.mapping.iter() {
            contract_to_symbol.entry(contract.clone()).or_insert_with(|| symbol.clone());
        }
    };

    record_engine(&quote_ctx.execution_engine.quote_routing().await.1);
    if let Some(manager) = quote_ctx.instances.get() {
        for r in manager.all().await {
            record_engine(&r.engine.quote_routing().await.1);
        }
    }
    let account_plans = started.elapsed();
    for sym in quote_ctx.realtime_hub.chart_symbols().await {
        if !is_actual_futures_contract(&sym) {
            continuous_symbols.insert(sym.to_uppercase());
        }
    }

    // Resolve continuous symbols (e.g. EB0 -> eb2701).
    // 优先使用已确认换月记录：它正是图表连续序列实际拼接的合约，天勤主连报价的
    // underlying_symbol 在换月窗口可能滞后，若优先采用会把旧合约 Tick 注入新主连。
    // 没有确认换月记录时再走缓存 -> 实时天勤报价兜底。
    let rollover_contracts = match n_core::storage::repo::all_rollovers(&quote_ctx.db).await {
        Ok(rows) => latest_rollover_contracts(&rows),
        Err(error) => {
            tracing::warn!(%error, "读取换月合约失败，暂用行情报价解析主连");
            HashMap::new()
        }
    };
    let mut unresolved = Vec::new();
    for sym in &continuous_symbols {
        if let Some(contract) = rollover_contracts.get(sym) {
            let upper = contract.to_uppercase();
            continuous_cache.insert(sym.clone(), (contract.clone(), Instant::now()));
            contracts_by_upper
                .entry(upper.clone())
                .or_insert_with(|| contract.clone());
            contract_to_symbol.insert(upper.clone(), sym.clone());
            main_contract_to_symbol.insert(upper, sym.clone());
            continue;
        }
        if let Some((contract, cached_at)) = continuous_cache.get(sym) {
            if cached_at.elapsed() < Duration::from_secs(300) {
                let upper = contract.to_uppercase();
                contracts_by_upper
                    .entry(upper.clone())
                    .or_insert_with(|| contract.clone());
                contract_to_symbol.insert(upper.clone(), sym.clone());
                main_contract_to_symbol.insert(upper, sym.clone());
                continue;
            }
        }
        unresolved.push(sym.clone());
    }

    if !unresolved.is_empty() && quote_ctx.services.data_source.tq_is_available() {
        let tq = quote_ctx.services.data_source.tq_client().await;
        if let Ok(Ok(quotes)) =
            tokio::time::timeout(Duration::from_secs(3), tq.execution_quotes(&unresolved)).await
        {
            let now_inst = Instant::now();
            unresolved.retain(|sym| {
                let Some(contract) = quotes.get(sym).and_then(actual_contract_from_quote) else {
                    return true;
                };
                let upper = contract.to_uppercase();
                continuous_cache.insert(sym.clone(), (contract.clone(), now_inst));
                contracts_by_upper.entry(upper.clone()).or_insert(contract);
                contract_to_symbol.insert(upper.clone(), sym.clone());
                main_contract_to_symbol.insert(upper, sym.clone());
                false
            });
        }
    }

    let chart_contracts: std::collections::HashMap<String, String> = main_contract_to_symbol
        .iter()
        .map(|(contract, symbol)| (symbol.clone(), contract.clone()))
        .collect();
    quote_ctx
        .services
        .live_chart
        .sync_contracts(&chart_contracts);

    if started.elapsed() >= Duration::from_millis(50) {
        tracing::warn!(accounts_us = account_plans.as_micros(), total_ms = started.elapsed().as_millis(), "EXEC_SUBSCRIPTION_PLAN");
    }
    CtpSubscriptionPlan {
        subscribe_contracts: contracts_by_upper.into_values().collect(),
        raw_codes: raw_set.into_iter().collect(),
        contract_to_symbol,
        main_contract_to_symbol,
    }
}

/// Exponential backoff for a single event-stream reconnect loop.
struct StreamBackoff {
    initial: Duration,
    max: Duration,
    current: Duration,
}

impl StreamBackoff {
    fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max,
            current: initial,
        }
    }
    fn reset(&mut self) {
        self.current = self.initial;
    }
    fn next(&mut self) -> Duration {
        let delay = self.current;
        self.current = (self.current * 2).min(self.max);
        delay
    }
}

/// Collapses identical repeated log lines into at most one per window.
///
/// A flapping upstream must not turn into a log flood: every suppressed line
/// is counted and reported on the next line that is actually emitted.
struct RepeatLimiter {
    window: Duration,
    last_at: Option<Instant>,
    last_key: String,
    suppressed: u64,
}

impl RepeatLimiter {
    fn new(window: Duration) -> Self {
        Self {
            window,
            last_at: None,
            last_key: String::new(),
            suppressed: 0,
        }
    }
    /// Returns `Some(suppressed)` when the line should be logged now.
    fn allow(&mut self, key: &str) -> Option<u64> {
        let now = Instant::now();
        let due = self
            .last_at
            .is_none_or(|at| now.duration_since(at) >= self.window);
        if due || key != self.last_key {
            let suppressed = std::mem::take(&mut self.suppressed);
            self.last_at = Some(now);
            self.last_key = key.to_string();
            Some(suppressed)
        } else {
            self.suppressed += 1;
            None
        }
    }
}

/// 热路径的分钟摘要：把每秒数条的心跳折叠成每分钟一行。
///
/// 只改打印频率，不改可见性：rounds/avg/max 都在一行里，单次超过硬阈值的
/// 样本仍由调用方立刻 WARN。正常运行时这条日志每分钟只有一行，出问题时
/// max 会先跳起来。
struct Heartbeat {
    window: Duration,
    started: Instant,
    rounds: u64,
    samples: Vec<(&'static str, u128, u128)>, // (指标名, 累计, 最大)
}

impl Heartbeat {
    fn new(window: Duration) -> Self {
        Self {
            window,
            started: Instant::now(),
            rounds: 0,
            samples: Vec::new(),
        }
    }

    fn observe(&mut self, name: &'static str, ms: u128) {
        match self.samples.iter_mut().find(|(key, _, _)| *key == name) {
            Some((_, total, max)) => {
                *total += ms;
                *max = (*max).max(ms);
            }
            None => self.samples.push((name, ms, ms)),
        }
    }

    fn finish_round(&mut self) {
        self.rounds += 1;
    }

    /// 到窗口边界返回 (轮次数, 渲染好的指标串)，否则返回 None。
    fn drain(&mut self) -> Option<(u64, String)> {
        if self.started.elapsed() < self.window {
            return None;
        }
        if self.rounds == 0 {
            self.started = Instant::now();
            self.samples.clear();
            return None;
        }
        let rounds = self.rounds;
        let mut text = String::new();
        for (name, total, max) in self.samples.drain(..) {
            let avg = total as f64 / rounds as f64;
            let _ = write!(text, " {name}_avg={avg:.1} {name}_max={max}");
        }
        self.started = Instant::now();
        self.rounds = 0;
        Some((rounds, text))
    }
}

/// SSE 连接摘要：单条连接日志已被 RepeatLimiter 折叠，重建风暴只能靠计数发现。
///
/// connects / connect_failures 一分钟内双双为个位数属正常；上百次即为风暴。
struct SseDigest {
    started: Instant,
    connects: u64,
    connect_failures: u64,
    stream_errors: u64,
    subscribed_contracts: u64,
    gap_resets: u64,
}

impl SseDigest {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            connects: 0,
            connect_failures: 0,
            stream_errors: 0,
            subscribed_contracts: 0,
            gap_resets: 0,
        }
    }

    fn idle(&self) -> bool {
        self.connects == 0
            && self.connect_failures == 0
            && self.stream_errors == 0
            && self.subscribed_contracts == 0
            && self.gap_resets == 0
    }

    /// 到窗口边界且有活动时返回 (是否风暴, 一行摘要)。
    fn drain_if_due(&mut self) -> Option<(bool, String)> {
        if self.started.elapsed() < Duration::from_secs(60) || self.idle() {
            return None;
        }
        let storm = self.connects + self.connect_failures >= 10;
        let text = format!(
            "[SSE_DIGEST] window=60s connects={} connect_failures={} stream_errors={} \
             subscribed_contracts={} gap_resets={}",
            self.connects,
            self.connect_failures,
            self.stream_errors,
            self.subscribed_contracts,
            self.gap_resets
        );
        self.connects = 0;
        self.connect_failures = 0;
        self.stream_errors = 0;
        self.subscribed_contracts = 0;
        self.gap_resets = 0;
        self.started = Instant::now();
        Some((storm, text))
    }
}

fn spawn_execution(ctx: Arc<ServerContext>, execution: &tokio::runtime::Handle) {
    let worker = ctx.clone();
    execution.spawn(async move {
        let Some(manager) = worker.instances.get() else {
            return;
        };
        let Ok(r) = manager.get("default").await else {
            return;
        };
        let Some(mut rx) = r.quote_rx.lock().await.take() else {
            return;
        };
        let mut heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut slow_batches = 0u64;
        let mut slow_log = RepeatLimiter::new(Duration::from_secs(60));
        while let Some(events) = rx.recv().await {
            let queue_age = events.enqueued.map(|t| t.elapsed()).unwrap_or_default();
            let dispatch_elapsed = events.dispatch_elapsed;
            let batch_id = events.batch_id;
            let receive_to_consumer = events.received.map(|t| t.elapsed()).unwrap_or_default();
            let queued_batches_at_start = rx.len().saturating_add(1);
            let events = drain_quote_batches(&mut rx, events);
            let batch_quotes = events.events.len();
            let now = chrono::Utc::now().timestamp();
            let oldest_feed_to_consumer_seconds = events
                .events
                .iter()
                .map(|event| now.saturating_sub(event.received_at).max(0))
                .max()
                .unwrap_or_default();
            if let Some(first) = events.events.first() {
                worker
                    .market_watch
                    .record_quotes("default", &first.quote.instrument_id, batch_quotes)
                    .await;
            }
            let processing_started = Instant::now();
            if worker
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let ((result, gap_ms), execution) =
                n_core::trader::execution::ExecutionTimings::measure(async {
                    let gap_started = Instant::now();
                    let dropped = std::mem::take(&mut *r.quote_gap.lock().await);
                    if !dropped.is_empty() {
                        if let Err(error) = r.engine.quote_queue_gap(&dropped).await {
                            tracing::error!(%error, "默认实例行情缺口保护保存失败");
                        }
                    }
                    let gap_ms = gap_started.elapsed().as_millis();
                    (apply_execution_quote_batch(&r.engine, events).await, gap_ms)
                })
                .await;
            if let Err(e) = result {
                tracing::warn!("默认实例行情推进失败: {e}");
            }
            let processing_ms = processing_started.elapsed().as_millis();
            heartbeat.observe("processing_ms", processing_ms);
            let phases = [
                ("queue_age_ms", queue_age.as_millis()),
                ("dispatch_ms", dispatch_elapsed.as_millis()),
                ("receive_to_consumer_ms", receive_to_consumer.as_millis()),
                ("yield_wait_ms", execution.yield_wait.as_millis()),
                ("yield_max_ms", execution.yield_max.as_millis()),
                ("candidates_us", execution.candidates.as_micros()),
                ("gap_ms", gap_ms),
                ("observe_quotes_ms", execution.observe_quotes.as_millis()),
                ("drive_ms", execution.drive_after_quotes.as_millis()),
                ("drive_lock_wait_ms", execution.drive_lock_wait.as_millis()),
                ("state_lock_wait_ms", execution.state_lock_wait.as_millis()),
                ("state_lock_hold_ms", execution.state_lock_hold.as_millis()),
                ("save_ms", execution.save_total.as_millis()),
                ("sqlite_write_ms", execution.sqlite_write.as_millis()),
                ("sqlite_commit_ms", execution.sqlite_commit.as_millis()),
                ("broker_request_ms", execution.broker_requests.as_millis()),
                (
                    "feed_to_consumer_seconds",
                    oldest_feed_to_consumer_seconds as u128,
                ),
            ];
            for (name, elapsed) in phases {
                heartbeat.observe(name, elapsed);
            }
            if processing_ms >= 250 {
                slow_batches = slow_batches.saturating_add(1);
            }
            heartbeat.finish_round();
            // 250ms~2s 只进分钟摘要；单批超过 2s 属于真异常，立即告警。
            if processing_ms >= 2000 {
                if let Some(suppressed) = slow_log.allow("default") {
                    tracing::warn!(
                        instance_id = "default",
                        batch_quotes,
                        processing_ms,
                        queue_age_ms = queue_age.as_millis(),
                        batch_id, receive_to_consumer_ms = receive_to_consumer.as_millis(),
                        dispatch_ms = dispatch_elapsed.as_millis(),
                        queued_batches_at_start,
                        quote_queue_batches = rx.len(),
                        oldest_feed_to_consumer_seconds,
                        gap_ms,
                        observe_quotes_ms = execution.observe_quotes.as_millis(),
                        yield_count = execution.yield_count,
                        yield_wait_ms = execution.yield_wait.as_millis(),
                        yield_max_ms = execution.yield_max.as_millis(),
                        config_wait_us = execution.config_wait.as_micros(),
                        identity_wait_us = execution.identity_wait.as_micros(),
                        slice_cpu_us = ?execution.slice_cpu.map(|t| t.as_micros()),
                        candidates_us = execution.candidates.as_micros(),
                        comparison_us = execution.comparison.as_micros(),
                        strategy_handler_ms = execution.strategy_handler.as_millis(),
                        flush_quotes_ms = execution.flush_quotes.as_millis(),
                        drive_after_quotes_ms = execution.drive_after_quotes.as_millis(),
                        drive_lock_wait_ms = execution.drive_lock_wait.as_millis(),
                        state_lock_wait_ms = execution.state_lock_wait.as_millis(),
                        state_lock_hold_ms = execution.state_lock_hold.as_millis(),
                        broker_request_ms = execution.broker_requests.as_millis(),
                        save_count = execution.save_count,
                        save_sites = ?execution.save_sites,
                        save_ms = execution.save_total.as_millis(),
                        sqlite_write_ms = execution.sqlite_write.as_millis(),
                        sqlite_commit_ms = execution.sqlite_commit.as_millis(),
                        suppressed,
                        "实例行情处理严重超时"
                    );
                }
            }
            if let Some((rounds, text)) = heartbeat.drain() {
                tracing::info!(
                    dropped_ticks_total = r.dropped_ticks.load(std::sync::atomic::Ordering::Relaxed),
                    dropped_batches_total = r.dropped_batches.load(std::sync::atomic::Ordering::Relaxed),
                    "[EXEC_DIGEST] window=60s rounds={} slow_batches={}{}",
                    rounds,
                    slow_batches,
                    text
                );
                slow_batches = 0;
            }
        }
    });
    let quote_ctx = ctx.clone();
    execution.spawn(async move {
        let mut cursor = 0u64;
        let mut stream_id = String::new();
        let mut active_source = None;
        let mut active_port: Option<u16> = None;
        let mut last_complete_poll = None;
        let mut last_checkpoint = 0i64;
        let mut ctp_disconnected = false;
        let mut continuous_cache = std::collections::HashMap::<String, (String, Instant)>::new();
        let mut ctp_stream: Option<(
            u16,
            n_core::trader::CtpTraderClient,
            n_core::trader::CtpMarketEventStream,
        )> = None;
        let mut ctp_subscribed = std::collections::HashSet::<String>::new();
        let mut stream_backoff =
            StreamBackoff::new(Duration::from_millis(500), Duration::from_secs(30));
        let mut stream_connect_log = RepeatLimiter::new(Duration::from_secs(60));
        let mut stream_error_log = RepeatLimiter::new(Duration::from_secs(30));
        let mut sse_digest = SseDigest::new();
        // 排序水位 + 最后指纹：挡住切换缝上的重复与乱序行情（文档 §6.3）。
        let mut tick_gate = crate::quote_route::TickGate::new();
        let mut gate_duplicates = 0u64;
        let mut gate_out_of_order = 0u64;
        let mut gate_log = RepeatLimiter::new(Duration::from_secs(60));

        loop {
            if quote_ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            // 连接风暴只能靠计数发现：单条连接日志已被 RepeatLimiter 折叠。
            if let Some((storm, line)) = sse_digest.drain_if_due() {
                if storm {
                    tracing::warn!("{line} 事件流重建过频");
                    tracing::warn!(target: "audit", "{line}");
                } else {
                    tracing::info!("{line}");
                }
            }
            let plan = collect_ctp_subscriptions(&quote_ctx, &mut continuous_cache).await;
            if plan.raw_codes.is_empty() {
                ctp_stream = None;
                ctp_subscribed.clear();
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            // 路由已预检通过的目标优先于"从实例配置推导出来的源"。
            let route = &quote_ctx.quote_route;
            let cfg = quote_ctx.services.config().await.quote_route;
            let forced = route.forced_target(&cfg);
            if let Some(target) = forced {
                route.queue_forced(target);
            }
            let attempt = route.attempt();
            let pending = attempt.map(|p| p.target);
            let quote_source = match pending.or(forced) {
                Some(crate::quote_route::SourceId::Tianqin) => n_core::trader::QuoteSource::Tianqin,
                Some(crate::quote_route::SourceId::Ctp(_)) => n_core::trader::QuoteSource::Ctp,
                None => resolve_quote_source(&quote_ctx).await,
            };

            if active_source != Some(quote_source) {
                tracing::info!(?quote_source, "准备连接执行行情源，重置事件流游标");
                tracing::info!(target: "audit", source = ?quote_source, "准备连接执行行情源");
                if active_source.is_some() {
                    handle_shadow_quote_gap(&quote_ctx, last_complete_poll).await;
                }
                active_source = Some(quote_source);
                active_port = None;
                ctp_stream = None;
                ctp_subscribed.clear();
                stream_id.clear();
                cursor = 0;
                ctp_disconnected = false;
            }
            // TTL 到期的预检租约按差集退订，绝不退订正在供数的合约。
            let desired: std::collections::BTreeSet<String> =
                plan.subscribe_contracts.iter().cloned().collect();
            for (source, contracts) in quote_ctx
                .quote_route
                .take_expired_leases(&desired, Instant::now())
            {
                if let Some(port) = source.ctp_port() {
                    let client = n_core::trader::CtpTraderClient::for_port(port);
                    if client.unsubscribe_market(&contracts).await.is_ok() {
                        tracing::info!(
                            port,
                            contracts = contracts.len(),
                            "预检租约到期，已退订差集"
                        );
                    }
                }
            }
            match quote_source {
                n_core::trader::QuoteSource::Tianqin => {
                    let tq = quote_ctx.services.data_source.tq_client().await;
                    let poll_started = chrono::Utc::now().timestamp();
                    match route_io(route, attempt, tq.execution_events(&plan.raw_codes, cursor, &stream_id)).await {
                        Ok(batch) => {
                            let received = Instant::now();
                            let received_ms = chrono::Utc::now().timestamp_millis();
                            let received_at = received_ms / 1000;
                            let (Some(id), Some(gap), Some(next), Some(events)) = (
                                batch["stream_id"].as_str().filter(|id| !id.is_empty()),
                                batch["gap"].as_bool(),
                                batch["latest_event_id"].as_u64(),
                                batch["events"].as_array(),
                            ) else {
                                if let Some(p) = attempt {
                                    route.abandon_target(p);
                                    continue;
                                }
                                handle_market_poll_failed(&quote_ctx).await;
                                tracing::warn!("天勤执行行情响应缺少事件流字段");
                                retry_delay(route, Duration::from_secs(3)).await;
                                continue;
                            };
                            let restarted = !stream_id.is_empty() && id != stream_id;
                            if gap || restarted || next < cursor {
                                let reason = if restarted {
                                    "天勤行情桥事件流已重启"
                                } else if next < cursor {
                                    "天勤行情源事件游标回退"
                                } else {
                                    "天勤行情源事件缓存已覆盖未消费数据"
                                };
                                tracing::warn!(
                                    cursor,
                                    stream_id,
                                    reason,
                                    "天勤执行行情源需要重新同步"
                                );
                                if let Some(p) = attempt {
                                    route.abandon_target(p);
                                } else {
                                    handle_quote_gap(&quote_ctx, reason, last_complete_poll).await;
                                }
                                stream_id.clear();
                                cursor = 0;
                                continue;
                            }
                            stream_id = id.into();
                            cursor = next;

                            let mut quotes = Vec::new();
                            let mut decoded = Vec::with_capacity(events.len());
                            for event in events {
                                let code = event["code"].as_str().unwrap_or("");
                                let (quote, exchange_ms) =
                                    n_core::fetch::tq_client::TqBridgeClient::decode_execution_quote_timed(
                                        code,
                                        &event["quote"],
                                    );
                                decoded.push((code, quote, exchange_ms));
                            }
                            let valid = decoded.iter().any(|(_, q, _)| q.valid_at(received_at));
                            if valid {
                                if !record_quote_route(route, SourceId::Tianqin, &stream_id, attempt, &mut tick_gate) {
                                    stream_id.clear();
                                    cursor = 0;
                                    continue;
                                }
                                handle_market_recovered(&quote_ctx).await;
                            } else if attempt.is_some() || route.active() != Some(SourceId::Tianqin) {
                                continue;
                            }
                            let mut progressed = false;
                            let mut latency = crate::quote_route::stats::Timing::default();
                            for (code, quote, exchange_ms) in decoded {
                                // 天勤事件流不提供成交量：指纹退化为 (交易所时间, 价格)。
                                match tick_gate.accept(
                                    crate::quote_route::SourceId::Tianqin,
                                    code,
                                    crate::quote_route::TickFingerprint::new(
                                        quote.timestamp as f64,
                                        None,
                                        quote.last,
                                    ),
                                ) {
                                    crate::quote_route::GateVerdict::Accept => {
                                        if quote.book_sane() {
                                            latency.quote(received_ms, exchange_ms);
                                        }
                                        progressed |= quote.valid_at(received_at);
                                        quotes.push((code.to_uppercase(), quote));
                                    }
                                    crate::quote_route::GateVerdict::Duplicate => {
                                        gate_duplicates += 1;
                                    }
                                    crate::quote_route::GateVerdict::OutOfOrder => {
                                        gate_out_of_order += 1;
                                    }
                                }
                            }
                            route.tq_latency(latency);
                            if progressed {
                                quote_ctx
                                    .quote_route
                                    .note_progress(crate::quote_route::SourceId::Tianqin);
                            }
                            let checkpoint = market_checkpoint(&mut last_checkpoint, poll_started);
                            dispatch_quote_events(&quote_ctx, quotes, received_at, received, checkpoint)
                                .await;
                            last_complete_poll = Some(poll_started);
                        }
                        Err(e) => {
                            if let Some(p) = attempt {
                                route.abandon_target(p);
                                continue;
                            }
                            if route.attempt().is_some() {
                                continue;
                            }
                            quote_ctx.quote_route.note_current_down(true);
                            handle_market_poll_failed(&quote_ctx).await;
                            tracing::warn!("天勤执行行情连接失败: {e}");
                            retry_delay(route, Duration::from_secs(3)).await;
                        }
                    }
                }
                n_core::trader::QuoteSource::Ctp => {
                    let mut contract_to_symbol = plan.contract_to_symbol;
                    let mut main_contract_to_symbol = plan.main_contract_to_symbol;
                    let mut first_tick = None;
                    if ctp_stream.is_none() {
                        let ports = ordered_ctp_ports(
                            &quote_ctx,
                            pending.or(forced).or_else(|| route.auto_source()).and_then(SourceId::ctp_port),
                        )
                        .await;
                        let mut chosen = None;
                        for port in ports {
                            let client = n_core::trader::CtpTraderClient::for_port(port);
                            if let Ok(Ok(health)) =
                                tokio::time::timeout(Duration::from_secs(2), route_io(route, attempt, client.market_health()))
                                    .await
                            {
                                if health.logged_in {
                                    chosen = Some((port, client, health));
                                    break;
                                }
                            }
                        }
                        let Some((port, ctp, health)) = chosen else {
                            if let Some(p) = attempt {
                                route.abandon_target(p);
                                continue;
                            }
                            if route.attempt().is_some() {
                                continue;
                            }
                            quote_ctx.quote_route.note_current_down(true);
                            if n_core::scheduler::is_trading_time(&Local::now()) {
                                if !ctp_disconnected {
                                    tracing::warn!("未找到已登录的 CTP 行情前置，标记行情暂不可用");
                                    ctp_disconnected = true;
                                    handle_market_unavailable(&quote_ctx, last_complete_poll).await;
                                }
                                retry_delay(route, Duration::from_secs(2)).await;
                            } else {
                                retry_delay(route, Duration::from_secs(3)).await;
                            }
                            continue;
                        };
                        if active_port != Some(port) {
                            stream_id.clear();
                            cursor = 0;
                            ctp_subscribed.clear();
                        }
                        // The bridge owns the durable desired set across SSE
                        // reconnects. Seed from its health snapshot and only
                        // request contracts that are genuinely missing.
                        ctp_subscribed = health
                            .subscribed
                            .iter()
                            .map(|contract| contract.to_uppercase())
                            .collect();
                        let missing: Vec<String> = plan
                            .subscribe_contracts
                            .iter()
                            .filter(|contract| !ctp_subscribed.contains(&contract.to_uppercase()))
                            .cloned()
                            .collect();
                        if !missing.is_empty() {
                            if route_io(route, attempt, ctp.subscribe_market(&missing)).await.is_ok() {
                                for c in &missing {
                                    ctp_subscribed.insert(c.to_uppercase());
                                }
                                sse_digest.subscribed_contracts += missing.len() as u64;
                            }
                        }
                        let restarted = !stream_id.is_empty() && health.stream_id != stream_id;
                        if restarted && n_core::scheduler::is_trading_time(&Local::now()) {
                            tracing::warn!(
                                port,
                                cursor,
                                old_stream = %stream_id,
                                new_stream = %health.stream_id,
                                "CTP行情桥事件流已重启，启动缺口保护"
                            );
                            handle_quote_gap(
                                &quote_ctx,
                                "CTP行情桥事件流已重启",
                                last_complete_poll,
                            )
                            .await;
                        }
                        let after_id =
                            (!restarted && !stream_id.is_empty() && cursor > 0).then_some(cursor);
                        match route_io(route, attempt, ctp.market_event_stream(&health.stream_id, after_id)).await {
                            Ok(mut stream) => {
                                sse_digest.connects += 1;
                                let log_key = format!("{port}:{}", health.stream_id);
                                if let Some(suppressed) = stream_connect_log.allow(&log_key) {
                                    tracing::info!(
                                        port,
                                        stream_id = %health.stream_id,
                                        after_id = ?after_id,
                                        subscribed = plan.subscribe_contracts.len(),
                                        suppressed,
                                        "已连接 CTP 直连 SSE 行情流"
                                    );
                                }
                                stream_id = health.stream_id;
                                if after_id.is_none() {
                                    cursor = health.latest_seq_id;
                                }
                                // 状态事件也会推进序号，必须看到该流真正可用的新 tick。
                                if let Some(p) = attempt {
                                    let required = route.pending_contract(p.target);
                                    let ready = route_io(route, attempt, async {
                                        loop {
                                            let ev = stream.next_event().await?;
                                            anyhow::ensure!(ev.stream_id() == stream_id, "候选流已重启");
                                            anyhow::ensure!(!matches!(ev, n_core::trader::CtpMarketEvent::Gap { .. }), "候选流缺口");
                                            if ev.seq_id() > health.latest_seq_id && ev.to_execution_quote().is_some_and(|q| {
                                                q.valid() && required.as_ref().is_none_or(|c| q.instrument_id.eq_ignore_ascii_case(c))
                                            }) {
                                                return Ok(ev);
                                            }
                                        }
                                    }).await;
                                    match ready {
                                        Ok(tick) => first_tick = Some(tick),
                                        Err(error) => {
                                            tracing::warn!(port, %error, "候选流未就绪");
                                            route.abandon_target(p);
                                            stream_id.clear();
                                            cursor = 0;
                                            continue;
                                        }
                                    }
                                }
                                if !record_quote_route(route, SourceId::Ctp(port), &stream_id, attempt, &mut tick_gate) {
                                    stream_id.clear();
                                    cursor = 0;
                                    continue;
                                }
                                active_port = Some(port);
                                ctp_disconnected = false;
                                handle_market_recovered(&quote_ctx).await;
                                ctp_stream = Some((port, ctp, stream));
                            }
                            Err(e) => {
                                sse_digest.connect_failures += 1;
                                if let Some(p) = attempt {
                                    route.abandon_target(p);
                                    continue;
                                }
                                if route.attempt().is_some() {
                                    continue;
                                }
                                quote_ctx.quote_route.note_current_down(true);
                                if n_core::scheduler::is_trading_time(&Local::now()) {
                                    handle_market_poll_failed(&quote_ctx).await;
                                }
                                let delay = stream_backoff.next();
                                if let Some(suppressed) =
                                    stream_error_log.allow(&format!("{port}:{e}"))
                                {
                                    tracing::warn!(
                                        port,
                                        delay_ms = delay.as_millis() as u64,
                                        suppressed,
                                        "CTP 直连 SSE 行情连接失败: {e}"
                                    );
                                }
                                retry_delay(route, delay).await;
                                continue;
                            }
                        }
                    }

                    let mut sync_tick = tokio::time::interval_at(
                        tokio::time::Instant::now() + Duration::from_secs(1),
                        Duration::from_secs(1),
                    );
                    sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    while !quote_ctx
                        .is_shutting_down
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        let Some((port, ctp, stream)) = ctp_stream.as_mut() else {
                            break;
                        };
                        let port = *port;
                        tokio::select! {
                            event_res = async {
                                match first_tick.take() {
                                    Some(ev) => Ok(ev),
                                    None => stream.next_event().await,
                                }
                            } => {
                                match event_res {
                                    Ok(first) => {
                                        // A TCP/HTTP handshake alone is not recovery: an
                                        // endpoint that accepts and immediately closes must
                                        // keep backing off. Reset only after a real SSE event.
                                        stream_backoff.reset();
                                        let received = Instant::now();
                                        let received_at = chrono::Utc::now().timestamp();
                                        let mut raw_events = vec![first];
                                        while raw_events.len() < 256 {
                                            match stream.try_next_buffered_event() {
                                                Some(Ok(next)) => raw_events.push(next),
                                                Some(Err(err)) => {
                                                    tracing::warn!(port, "CTP 行情事件解析失败: {err}");
                                                    break;
                                                }
                                                None => break,
                                            }
                                        }
                                        let mut events = Vec::new();
                                        let mut reset_stream = false;
                                        let mut reset_cursor = false;
                                        for ev in raw_events {
                                            // Status events share the same sequence space as
                                            // ticks. Checkpoint them before branching so a
                                            // later transport reconnect cannot replay one
                                            // stale disconnect forever.
                                            cursor = advance_ctp_cursor(cursor, &ev);
                                            match ev {
                                                n_core::trader::CtpMarketEvent::Gap { ref reason, .. } => {
                                                    tracing::warn!(port, cursor, %reason, "CTP执行行情源需要重新同步");
                                                    if n_core::scheduler::is_trading_time(&Local::now()) {
                                                        handle_quote_gap(&quote_ctx, reason, last_complete_poll).await;
                                                    }
                                                    reset_stream = true;
                                                    reset_cursor = true;
                                                    break;
                                                }
                                                n_core::trader::CtpMarketEvent::Status { ref status, .. } => {
                                                    if status == "disconnected" {
                                                        // 状态事件只改变“行情可用”标记，绝不重建事件流：
                                                        // 桥接端恢复时会继续在同一条流上推送 logged_in / tick。
                                                        // 旧实现每次断线都立刻重连，而重放快照仍带着 disconnected，
                                                        // 形成每秒数百次的重连风暴（曾一天刷出 1.3GB 日志）。
                                                        quote_ctx.quote_route.note_current_down(true);
                                                        if !ctp_disconnected {
                                                            ctp_disconnected = true;
                                                            tracing::warn!(port, "收到 CTP 行情前置断开事件，标记行情不可用（保留事件流，等待恢复）");
                                                            if n_core::scheduler::is_trading_time(&Local::now()) {
                                                                handle_market_unavailable(&quote_ctx, last_complete_poll).await;
                                                            }
                                                        }
                                                    } else if status == "logged_in" {
                                                        tracing::info!(port, "收到 CTP 行情前置登录成功事件");
                                                        ctp_disconnected = false;
                                                        quote_ctx.quote_route.note_current_down(false);
                                                        handle_market_recovered(&quote_ctx).await;
                                                    }
                                                }
                                                n_core::trader::CtpMarketEvent::Tick {
                                                    ref instrument_id,
                                                    last_price,
                                                    volume,
                                                    open_interest,
                                                    ref trading_day,
                                                    timestamp,
                                                    ..
                                                } => {
                                                    let inst_upper = instrument_id.to_uppercase();
                                                    if let Some(chart_symbol) = ctp_chart_symbol_for_tick(
                                                        &main_contract_to_symbol,
                                                        &inst_upper,
                                                    ) {
                                                        let now_dt = chrono::Local::now().naive_local();
                                                        let updated_bars = quote_ctx.services.live_chart.update_ctp_tick(
                                                            chart_symbol,
                                                            &inst_upper,
                                                            last_price,
                                                            volume,
                                                            open_interest,
                                                            trading_day,
                                                            now_dt,
                                                        );
                                                        for bar in updated_bars {
                                                            let sym = bar.symbol.clone();
                                                            let tf = bar.timeframe.clone();
                                                            quote_ctx
                                                                .realtime_hub
                                                                .broadcast_kline(
                                                                    quote_ctx.next_event_seq(),
                                                                    "kline.partial",
                                                                    &sym,
                                                                    &tf,
                                                                    serde_json::json!({ "symbol": sym, "timeframe": tf, "bar": bar }),
                                                                )
                                                                .await;
                                                        }
                                                    }

                                                    let mapped_symbol = contract_to_symbol
                                                        .get(&inst_upper)
                                                        .cloned()
                                                        .unwrap_or_else(|| {
                                                            let prefix = n_core::session::SessionCalendar::contract_prefix(instrument_id);
                                                            if prefix.is_empty() {
                                                                inst_upper.clone()
                                                            } else {
                                                                format!("{}0", prefix.to_uppercase())
                                                            }
                                                        });

                                                    if let Some(mut quote) = ev.to_execution_quote() {
                                                        quote.underlying_symbol = mapped_symbol.clone();
                                                        if quote.valid_at(quote.timestamp) {
                                                            // 排序水位 + 最后指纹：重复/乱序的 tick
                                                            // 绝不进入 quote_sequences（那会被当成新 bar）。
                                                            match tick_gate.accept(
                                                                crate::quote_route::SourceId::Ctp(port),
                                                                instrument_id,
                                                                crate::quote_route::TickFingerprint::new(
                                                                    timestamp,
                                                                    Some(volume as f64),
                                                                    quote.last,
                                                                ),
                                                            ) {
                                                                crate::quote_route::GateVerdict::Accept => {
                                                                    events.push((mapped_symbol, quote));
                                                                }
                                                                crate::quote_route::GateVerdict::Duplicate => {
                                                                    gate_duplicates += 1;
                                                                }
                                                                crate::quote_route::GateVerdict::OutOfOrder => {
                                                                    gate_out_of_order += 1;
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if reset_stream {
                                            sse_digest.gap_resets += 1;
                                            ctp_stream = None;
                                            ctp_subscribed.clear();
                                            if reset_cursor {
                                                stream_id.clear();
                                                cursor = 0;
                                            }
                                            break;
                                        }
                                        if !events.is_empty() {
                                            quote_ctx.quote_route.note_progress(
                                                crate::quote_route::SourceId::Ctp(port),
                                            );
                                            if ctp_disconnected {
                                                ctp_disconnected = false;
                                                handle_market_recovered(&quote_ctx).await;
                                            }
                                            last_complete_poll = Some(received_at);
                                            let checkpoint = market_checkpoint(&mut last_checkpoint, received_at);
                                            dispatch_quote_events(&quote_ctx, events, received_at, received, checkpoint).await;
                                        }
                                    }
                                    Err(e) => {
                                        sse_digest.stream_errors += 1;
                                        quote_ctx.quote_route.note_current_down(true);
                                        let delay = stream_backoff.next();
                                        if let Some(suppressed) = stream_error_log.allow(&format!("{port}:{e}")) {
                                            tracing::warn!(
                                                port,
                                                delay_ms = delay.as_millis() as u64,
                                                suppressed,
                                                "CTP 直连 SSE 行情流中断，准备重连: {e}"
                                            );
                                        }
                                        ctp_stream = None;
                                        ctp_subscribed.clear();
                                        retry_delay(route, delay).await;
                                        break;
                                    }
                                }
                            }
                            _ = sync_tick.tick() => {
                                if quote_ctx
                                    .is_shutting_down
                                    .load(std::sync::atomic::Ordering::Relaxed)
                                {
                                    ctp_stream = None;
                                    break;
                                }
                                // 强制源是最高优先级：配置热更新后必须立刻生效，
                                // 不能等下一次断流（否则手动钉端口要等到重连才看见）。
                                let route_cfg = quote_ctx.services.config().await.quote_route;
                                let forced_source = route.forced_target(&route_cfg);
                                {
                                    let forced = forced_source.and_then(SourceId::ctp_port);
                                    let forced_tianqin = forced_source == Some(SourceId::Tianqin);
                                    if forced_tianqin || forced.is_some_and(|p| p != port) {
                                        tracing::warn!(
                                            port,
                                            forced = ?forced,
                                            forced_tianqin,
                                            "强制行情源已变更，关闭当前事件流并立即切换"
                                        );
                                        ctp_stream = None;
                                        ctp_subscribed.clear();
                                        break;
                                    }
                                }
                                // 路由已预检通过的切换目标：只有它和当前端口不同才需要重建流。
                                if let Some(target) = quote_ctx.quote_route.pending_target() {
                                    if target != crate::quote_route::SourceId::Ctp(port) {
                                        tracing::warn!(
                                            from = %crate::quote_route::SourceId::Ctp(port),
                                            to = %target,
                                            "行情路由要求切换行情源，关闭当前事件流"
                                        );
                                        ctp_stream = None;
                                        ctp_subscribed.clear();
                                        break;
                                    }
                                }
                                if forced_source.is_none()
                                    && resolve_quote_source(&quote_ctx).await != n_core::trader::QuoteSource::Ctp {
                                    ctp_stream = None;
                                    ctp_subscribed.clear();
                                    break;
                                }
                                if let Some(suppressed) = gate_log.allow(&format!(
                                    "dup={gate_duplicates},ooo={gate_out_of_order}"
                                )) {
                                    if gate_duplicates + gate_out_of_order > 0 {
                                        tracing::info!(
                                            port,
                                            duplicates = gate_duplicates,
                                            out_of_order = gate_out_of_order,
                                            suppressed,
                                            "TickGate 已丢弃重复/乱序行情"
                                        );
                                    }
                                }
                                let next_plan = collect_ctp_subscriptions(&quote_ctx, &mut continuous_cache).await;
                                contract_to_symbol = next_plan.contract_to_symbol;
                                main_contract_to_symbol = next_plan.main_contract_to_symbol;
                                let missing: Vec<String> = next_plan
                                    .subscribe_contracts
                                    .into_iter()
                                    .filter(|c| !ctp_subscribed.contains(&c.to_uppercase()))
                                    .collect();
                                if !missing.is_empty() && ctp.subscribe_market(&missing).await.is_ok() {
                                    for c in missing {
                                        ctp_subscribed.insert(c.to_uppercase());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut next_sync = Instant::now();
        let mut history = None;
        loop {
            timer.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if let Err(e) = ctx
                .execution_engine
                .dispatch(n_core::trader::strategy::StrategyEvent::Timer {
                    timestamp: chrono::Utc::now().timestamp(),
                })
                .await
            {
                let _ = ctx.execution_engine.pause(true).await;
                tracing::error!("默认实例策略处理失败: {e}");
            }
            if let Err(e) = ctx.execution_engine.drive().await {
                tracing::warn!("委托维护失败: {e}");
            }
            if history.is_none() {
                if let Some(manager) = ctx.instances.get() {
                    if let Ok(runtime) = manager.get("default").await {
                        history = Some(crate::instance_runtime::DefaultHistory::spawn(
                            ctx.clone(),
                            runtime,
                        ));
                    }
                }
            }
            if let Some(history) = history.as_mut() {
                if let Err(error) = history.apply_ready(&ctx.execution_engine).await {
                    tracing::warn!(%error, "默认实例后台历史更新失败，将重试；继续维护委托");
                }
            }
            if Instant::now() < next_sync {
                continue;
            }
            next_sync = Instant::now() + Duration::from_secs(5);
            if !n_core::scheduler::is_trading_time(&Local::now()) {
                continue;
            }
            if let Ok(signals) = n_core::storage::repo::pending_execution_signals(&ctx.db).await {
                register_execution_signals(&ctx, &signals).await;
            }
        }
    });
}

fn spawn_trader_stream(ctx: Arc<ServerContext>) {
    // watch coalesces bursts: a slow consumer always receives the latest snapshot.
    let (tx, rx) = tokio::sync::watch::channel(serde_json::Value::Null);
    let bridge_ctx = ctx.clone();
    tokio::spawn(async move {
        let client = n_core::trader::CtpTraderClient::for_port(8766);
        let mut backoff = 1;
        loop {
            if bridge_ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let result: anyhow::Result<()> = async {
                let mut stream = client.event_stream().await?;
                loop {
                    let mut snapshot = stream.next_snapshot().await?;
                    // Uptime is transport metadata, not a trading state change.
                    if let Some(health) = snapshot["health"].as_object_mut() {
                        health.remove("uptime");
                    }
                    snapshot["bridge_online"] = serde_json::json!(true);
                    snapshot["source"] = serde_json::json!("server");
                    if let Some(manager) = bridge_ctx.instances.get() {
                        manager.validate_snapshot("default", &snapshot).await?;
                    }
                    let default_name = if let Some(manager) = bridge_ctx.instances.get() {
                        if let Ok(r) = manager.get("default").await {
                            let n = r.definition.name.trim();
                            if !n.is_empty() {
                                n.to_string()
                            } else {
                                "默认实盘".to_string()
                            }
                        } else {
                            "默认实盘".to_string()
                        }
                    } else {
                        "默认实盘".to_string()
                    };
                    match bridge_ctx
                        .execution_engine
                        .reconcile_and_dispatch(&snapshot)
                        .await
                    {
                        Ok(evs) => {
                            crate::instance_runtime::dispatch_live_trade_emails(
                                &bridge_ctx,
                                &default_name,
                                evs,
                            );
                        }
                        Err(e) => {
                            tracing::error!("柜台状态恢复失败，执行任务未完成: {e}");
                        }
                    }
                    tx.send_replace(snapshot);
                    backoff = 1;
                    if bridge_ctx
                        .is_shutting_down
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        return Ok(());
                    }
                }
            }
            .await;
            if let Err(error) = result {
                tracing::warn!("CTP 快照推送中断，{} 秒后重连: {}", backoff, error);
                let mut snapshot = tx.borrow().clone();
                if snapshot.is_null() {
                    snapshot = serde_json::json!({"health": {}, "broker_positions": []});
                }
                snapshot["source"] = serde_json::json!("server");
                snapshot["bridge_online"] = serde_json::json!(false);
                snapshot["health"]["ready"] = serde_json::json!(false);
                snapshot["health"]["healthy"] = serde_json::json!(false);
                snapshot["health"]["sync_error"] =
                    serde_json::json!("桥接服务连接中断，显示最后成功快照");
                let _ = bridge_ctx.execution_engine.reconcile(&snapshot).await;
                tx.send_replace(snapshot);
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(30);
        }
    });
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut publisher =
            n_protocol::trader_stream::TraderPublisher::new(uuid::Uuid::new_v4().to_string());
        let mut fields = n_core::trader::execution::ExecutionSnapshotCache::default();
        let mut calendar_warnings = std::collections::HashSet::new();
        let mut last_sent = Instant::now();
        loop {
            // Broker updates coalesce in watch; UI snapshots have a fixed
            // cadence instead of rebuilding the full archive on every update.
            ticker.tick().await;
            if rx.has_changed().is_err() {
                break;
            }
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let mut snapshot = rx.borrow().clone();
            if snapshot.is_null() {
                continue;
            }
            snapshot["instance_id"] = serde_json::json!("default");
            snapshot["account_id"] = serde_json::json!("default");
            snapshot["account_kind"] = serde_json::json!("ctp");
            snapshot["trading_environment"] = serde_json::json!(if snapshot["health"]["broker_id"]
                .as_str()
                == Some("9999")
            {
                "simnow"
            } else {
                "real"
            });
            if let Some(manager) = ctx.instances.get() {
                if let Ok(r) = manager.get("default").await {
                    *r.snapshot.write().await = snapshot.clone();
                }
                let _ = manager.sample_equity("default", &snapshot).await;
            }
            let execution_fields = match ctx
                .execution_engine
                .snapshot_fields(&mut fields, false)
                .await
            {
                Ok(fields) => fields,
                Err(error) => {
                    tracing::warn!(%error, "默认实例快照生成失败");
                    continue;
                }
            };
            let calendar = execution_fields
                .object("strategy_diagnostics")
                .and_then(|fields| fields.get("calendar_health"));
            crate::instance_runtime::warn_calendar_coverage(
                "default",
                calendar,
                &mut calendar_warnings,
            );
            let mut snapshot =
                n_protocol::trader_stream::SharedTraderSnapshot::from_value(snapshot);
            snapshot.extend(execution_fields);
            let (snapshot, delta, _) = publisher.update_shared(snapshot, false);
            if let Some(manager) = ctx.instances.get() {
                if let Ok(r) = manager.get("default").await {
                    *r.published.write().await = snapshot.clone();
                }
            }
            // Keep the REST/bootstrap baseline fresh, including query timestamps.
            *ctx.trader_snapshot.write().await = snapshot.clone();
            if let Some(delta) = delta {
                ctx.realtime_hub
                    .broadcast_trader(ctx.next_event_seq(), &delta, &snapshot)
                    .await;
                last_sent = Instant::now();
            } else if last_sent.elapsed() >= Duration::from_secs(15) {
                ctx.realtime_hub
                    .broadcast(
                        ctx.next_event_seq(),
                        "trader.heartbeat",
                        publisher.heartbeat(),
                    )
                    .await;
                last_sent = Instant::now();
            }
        }
    });
}

fn spawn_scheduler(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut startup_done = false;
        let mut last_trading_status: Option<n_core::session::TradingStatus> = None;
        let mut last_refresh: Option<chrono::DateTime<Local>> = None;

        loop {
            ticker.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if !ctx
                .scheduler_running
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                continue;
            }

            let now = Local::now();
            let cfg = ctx.services.config().await.scheduler.clone();

            let current_status = n_core::session::SessionCalendar::current_trading_status(&now);
            if last_trading_status != Some(current_status) {
                match current_status {
                    n_core::session::TradingStatus::Trading => {
                        tracing::info!(
                            "☀️ [服务端调度器] 交易时段已开启，恢复常规行情刷新与扫描调度"
                        );
                    }
                    n_core::session::TradingStatus::HolidayOff => {
                        tracing::info!(
                            "🌙 [服务端调度器] 当前处于法定节假日休市时段，进入静默休眠"
                        );
                    }
                    n_core::session::TradingStatus::PreHolidayNightOff => {
                        tracing::info!(
                            "🌙 [服务端调度器] 当前处于节假日前夕（今晚无夜盘），进入静默休眠"
                        );
                    }
                    n_core::session::TradingStatus::WeekendOff => {
                        tracing::info!("🌙 [服务端调度器] 当前处于周末休市时段，进入静默休眠");
                    }
                    n_core::session::TradingStatus::DailyIntermission => {
                        tracing::info!("🌙 [服务端调度器] 当前处于日常非交易时段，进入静默休眠");
                    }
                }
                last_trading_status = Some(current_status);
            }

            let startup_refresh = !startup_done && n_core::scheduler::is_trading_time(&now);
            startup_done = true;
            if startup_refresh || n_core::scheduler::regular_refresh_due(now, &cfg, last_refresh) {
                let scheduled_close = if startup_refresh {
                    None
                } else {
                    now.date_naive()
                        .and_hms_opt(now.hour(), now.minute() / 5 * 5, 0)
                };
                if let Ok(stats) = run_refresh(&ctx, scheduled_close).await {
                    last_refresh = Some(now);
                    broadcast_data_updated(&ctx, stats.succeeded, stats.failures).await;
                }
            }
        }
    });
}

fn spawn_scan_maintenance(ctx: Arc<ServerContext>, mode: CloseScanMode) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_maintenance = None;
        loop {
            ticker.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if !ctx
                .scheduler_running
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                continue;
            }
            // Keep full-history maintenance away from the 15m close.
            let now = Local::now();
            let minute = now.minute() % 15;
            let grid = now.timestamp() / 900;
            if (6..10).contains(&minute)
                && last_maintenance != Some(grid)
                && n_core::scheduler::is_trading_time(&now)
            {
                match ctx.services.try_scan_maintenance(mode).await {
                    Ok(true) => last_maintenance = Some(grid),
                    Ok(false) => {}
                    Err(err) => {
                        last_maintenance = Some(grid);
                        tracing::warn!("定时扫描维护失败: {err:#}");
                    }
                }
            }
        }
    });
}

pub(crate) async fn broadcast_data_updated(ctx: &ServerContext, succeeded: usize, failures: usize) {
    let mut payload = serde_json::json!({ "succeeded": succeeded, "failures": failures });
    match n_core::storage::cache_revisions::market_history_revisions(&ctx.db).await {
        Ok(revisions) => payload["history_revisions"] = serde_json::json!(revisions),
        Err(error) => tracing::warn!(%error, "无法读取行情刷新后的历史修订号"),
    }
    ctx.realtime_hub
        .broadcast(ctx.next_event_seq(), "data.updated", payload)
        .await;
}

async fn run_refresh(
    ctx: &Arc<ServerContext>,
    scheduled_close: Option<chrono::NaiveDateTime>,
) -> anyhow::Result<RefreshStats> {
    let t0 = Instant::now();
    tracing::info!("🔄 刷新触发 | {}", Local::now().format("%H:%M:%S"));
    let mut strategy_symbols = Vec::new();
    if let Some(manager) = ctx.instances.get() {
        for instance in manager.all().await {
            strategy_symbols.extend(
                instance
                    .engine
                    .market_subscriptions()
                    .await
                    .into_iter()
                    .map(|s| s.symbol),
            );
        }
    }
    strategy_symbols.sort();
    strategy_symbols.dedup();
    let result = match scheduled_close {
        Some(close) => {
            ctx.services
                .refresh_scheduled_data(&strategy_symbols, close)
                .await
        }
        None => {
            ctx.services
                .refresh_data_with_subscriptions(&strategy_symbols)
                .await
        }
    };
    match result {
        Ok(s) => {
            *ctx.last_refresh.write().await = Some(Local::now().naive_local());
            tracing::info!(
                "✓ 刷新完成 {}ms | 成功 {} 失败 {}",
                t0.elapsed().as_millis(),
                s.succeeded,
                s.failures
            );
            Ok(s)
        }
        Err(e) => {
            tracing::error!("刷新失败: {e}");
            Err(e)
        }
    }
}

/// Warning and trigger delivery are driven by durable Outbox rows.
async fn publish_scan_signals(ctx: &Arc<ServerContext>, res: &ScanResult) {
    // Emergency rollback switch. Never run both pathways simultaneously.
    if n_core::storage::outbox::LEGACY_DIRECT_PUBLISH {
        register_execution_signals(ctx, &res.new_warnings).await;
        // 将新预警和新触发持久化到服务端的 notification_history 并广播
        for w in &res.new_warnings {
            let item = NewNotificationHistoryItem {
                kind: "warning".to_string(),
                title: Some(format!("{} 出现新形态预警", w.symbol)),
                content: format!(
                    "{} {} 级形态 (评分: {:.1})",
                    w.direction, w.level, w.entry_score
                ),
                signal: Some(n_protocol::dto::NotificationSignal {
                    code: w.symbol.clone(),
                    name: w.symbol.clone(),
                    direction: w.direction.clone(),
                    level: w.level.clone(),
                    grade: w.grade.clone(),
                    score: w.entry_score,
                    v3_score: res
                        .quality_by_event
                        .get(&w.id)
                        .and_then(|quality| quality.v3.as_ref())
                        .and_then(|v3| v3.v3_clean),
                    v3_mid_favorable: Some(n_core::quality::v3_mid_favorable(
                        res.quality_by_event.get(&w.id),
                    )),
                    entry: w.entry,
                    stop: w.stop,
                    target: w.target,
                    time: Some(w.warning_ts.clone()),
                }),
                entry_trigger: None,
                single_bar: None,
                manual_level: None,
                preclose: None,
            };
            if let Ok(saved) =
                n_core::storage::repo::insert_notification_history(&ctx.db, &item).await
            {
                let seq = ctx.next_event_seq();
                ctx.realtime_hub
                    .broadcast(
                        seq,
                        "notification.created",
                        serde_json::to_value(&saved).unwrap_or_default(),
                    )
                    .await;
            }
        }

        for t in &res.newly_triggered {
            let item = NewNotificationHistoryItem {
                kind: "trigger".to_string(),
                title: Some(format!("{} 形态入场触发", t.symbol)),
                content: format!("{} {} 级形态触达入场价: {}", t.direction, t.level, t.entry),
                signal: Some(n_protocol::dto::NotificationSignal {
                    code: t.symbol.clone(),
                    name: t.symbol.clone(),
                    direction: t.direction.clone(),
                    level: t.level.clone(),
                    grade: t.grade.clone(),
                    score: t.entry_score,
                    v3_score: None,
                    v3_mid_favorable: None,
                    entry: t.entry,
                    stop: t.stop,
                    target: t.target,
                    time: t.trigger_bar_ts.clone(),
                }),
                entry_trigger: None,
                single_bar: None,
                manual_level: None,
                preclose: None,
            };
            if let Ok(saved) =
                n_core::storage::repo::insert_notification_history(&ctx.db, &item).await
            {
                let seq = ctx.next_event_seq();
                ctx.realtime_hub
                    .broadcast(
                        seq,
                        "notification.created",
                        serde_json::to_value(&saved).unwrap_or_default(),
                    )
                    .await;
            }
        }

        // 邮件发送
        let cfg = ctx.services.config().await;
        let min_score = cfg.notify.new_pattern_min_score;
        if cfg.email.enabled && cfg.email.sendable() {
            let triggered_ids: std::collections::HashSet<i64> =
                res.newly_triggered.iter().map(|e| e.id).collect();
            let mut emails = Vec::new();
            for e in res
                .new_warnings
                .iter()
                .filter(|e| e.entry_score >= min_score && !triggered_ids.contains(&e.id))
            {
                emails.push((EventEmailKind::Warning, e));
            }
            for e in res
                .newly_triggered
                .iter()
                .filter(|e| e.entry_score >= min_score)
            {
                emails.push((EventEmailKind::Trigger, e));
            }
            for (kind, e) in emails {
                let win_rate = if kind == EventEmailKind::Trigger {
                    n_core::v2::prediction::champion_win_rate(&ctx.db, e.id)
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                };
                let model = win_rate
                    .as_ref()
                    .map(|rate| (rate.model_id.as_str(), rate.p_win));
                let (subject, body) = event_email_payload_with_model(kind, e, model);
                let email_cfg = cfg.email.clone();
                tokio::task::spawn_blocking(move || {
                    let _ = n_core::notify::email::send_summary(&subject, &body, &email_cfg);
                });
            }
            if cfg.email.signal_single_bar_enabled {
                for sb in &res.single_bars {
                    let (subject, body) = single_bar_email_payload(sb);
                    let email_cfg = cfg.email.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = n_core::notify::email::send_summary(&subject, &body, &email_cfg);
                    });
                }
            }
        }
    } // Legacy publisher, disabled while R4a Outbox is active.

    // Single-bar notices are not pattern_events and remain on the old path.
    if !n_core::storage::outbox::LEGACY_DIRECT_PUBLISH {
        let cfg = ctx.services.config().await;
        if cfg.email.enabled && cfg.email.sendable() && cfg.email.signal_single_bar_enabled {
            for sb in &res.single_bars {
                let (subject, body) = single_bar_email_payload(sb);
                let email_cfg = cfg.email.clone();
                tokio::task::spawn_blocking(move || {
                    let _ = n_core::notify::email::send_summary(&subject, &body, &email_cfg);
                });
            }
        }
    }
}

async fn reconcile_preclose(ctx: &Arc<ServerContext>) {
    let now_naive = Local::now().naive_local();
    match ctx.services.reconcile_preclose_signals(now_naive).await {
        Ok(updates) if !updates.is_empty() => {
            let seq = ctx.next_event_seq();
            ctx.realtime_hub
                .broadcast(
                    seq,
                    "preclose-signal",
                    serde_json::to_value(&updates).unwrap_or_default(),
                )
                .await;
        }
        Err(error) => tracing::warn!("收盘前预检测结算失败: {error:#}"),
        _ => {}
    }
    match ctx.services.reconcile_preclose_candidates(now_naive).await {
        Ok(updates) if !updates.is_empty() => {
            let seq = ctx.next_event_seq();
            ctx.realtime_hub
                .broadcast(
                    seq,
                    "preclose-candidate",
                    serde_json::to_value(&updates).unwrap_or_default(),
                )
                .await;
        }
        Err(error) => tracing::warn!("临时未收盘候选结算失败: {error:#}"),
        _ => {}
    }
}

async fn record_preclose_notifications(
    ctx: &Arc<ServerContext>,
    updates: &[n_core::storage::entities::preclose_signals::Model],
) {
    for s in updates {
        if s.state != "precheck" {
            continue;
        }
        let dir_cn = if s.direction == "up" {
            "做多"
        } else {
            "做空"
        };
        let item = NewNotificationHistoryItem {
            kind: "warning".to_string(),
            title: Some(format!("{} 收盘前预检测【{}】", s.symbol, dir_cn)),
            content: format!(
                "预计收盘：{}，参考现价：{:.1}，入场：{:.1}，止损：{:.1}",
                s.session_close_ts, s.reference_price, s.entry, s.stop
            ),
            signal: None,
            entry_trigger: None,
            single_bar: None,
            manual_level: None,
            preclose: Some(n_protocol::dto::NotificationPreclose {
                symbol: s.symbol.clone(),
                name: Some(s.symbol.clone()),
                direction: s.direction.clone(),
                session_close_ts: s.session_close_ts.clone(),
                reference_price: s.reference_price,
                kind: "formal_precheck".to_string(),
                entry_score: None,
                state: s.state.clone(),
                parent_event_id: Some(s.parent_event_id),
            }),
        };
        if let Ok(saved) = n_core::storage::repo::insert_notification_history(&ctx.db, &item).await
        {
            let seq = ctx.next_event_seq();
            ctx.realtime_hub
                .broadcast(
                    seq,
                    "notification.created",
                    serde_json::to_value(&saved).unwrap_or_default(),
                )
                .await;
        }
    }
}

async fn record_preclose_candidate_notifications(
    ctx: &Arc<ServerContext>,
    updates: &[n_core::storage::entities::preclose_candidates::Model],
) {
    for c in updates {
        if c.state != "provisional" || c.emitted_at != c.last_seen_at {
            continue;
        }
        let dir_cn = if c.direction == "up" {
            "预做多"
        } else {
            "预做空"
        };
        let item = NewNotificationHistoryItem {
            kind: "warning".to_string(),
            title: Some(format!("{} 未收盘临时推演【{}】", c.symbol, dir_cn)),
            content: format!(
                "推演评分：{:.2}，预计收盘：{}，参考现价：{:.1}",
                c.entry_score, c.session_close_ts, c.reference_price
            ),
            signal: None,
            entry_trigger: None,
            single_bar: None,
            manual_level: None,
            preclose: Some(n_protocol::dto::NotificationPreclose {
                symbol: c.symbol.clone(),
                name: Some(c.symbol.clone()),
                direction: c.direction.clone(),
                session_close_ts: c.session_close_ts.clone(),
                reference_price: c.reference_price,
                kind: "provisional_candidate".to_string(),
                entry_score: Some(c.entry_score),
                state: c.state.clone(),
                parent_event_id: c.parent_event_id,
            }),
        };
        if let Ok(saved) = n_core::storage::repo::insert_notification_history(&ctx.db, &item).await
        {
            let seq = ctx.next_event_seq();
            ctx.realtime_hub
                .broadcast(
                    seq,
                    "notification.created",
                    serde_json::to_value(&saved).unwrap_or_default(),
                )
                .await;
        }
    }
}

fn spawn_preclose_emails(
    ctx: Arc<ServerContext>,
    updates: Vec<n_core::storage::entities::preclose_signals::Model>,
) {
    let signals = updates
        .into_iter()
        .filter(|signal| signal.state == "precheck")
        .collect::<Vec<_>>();
    if signals.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let cfg = ctx.services.config().await;
        if !cfg.email.enabled || !cfg.email.signal_preclose_enabled || !cfg.email.sendable() {
            return;
        }
        for signal in signals {
            let parent =
                match n_core::storage::repo::pattern_event_by_id(&ctx.db, signal.parent_event_id)
                    .await
                {
                    Ok(Some(parent)) => parent,
                    Ok(None) => {
                        tracing::warn!(
                            preclose_id = signal.id,
                            parent_event_id = signal.parent_event_id,
                            "预检测邮件对应的正式候选已不存在"
                        );
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(
                            preclose_id = signal.id,
                            "读取预检测邮件候选失败: {error:#}"
                        );
                        continue;
                    }
                };
            let (subject, body) = preclose_email_payload(&signal, &parent);
            tracing::info!(
                preclose_id = signal.id,
                symbol = signal.symbol,
                "准备发送收盘前预检测邮件"
            );
            let email_cfg = cfg.email.clone();
            tokio::task::spawn_blocking(move || {
                let _ = n_core::notify::email::send_summary(&subject, &body, &email_cfg);
            });
        }
    });
}

fn spawn_preclose_candidate_emails(
    ctx: Arc<ServerContext>,
    updates: Vec<n_core::storage::entities::preclose_candidates::Model>,
) {
    let candidates = updates
        .into_iter()
        .filter(|candidate| {
            candidate.state == "provisional" && candidate.emitted_at == candidate.last_seen_at
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let cfg = ctx.services.config().await;
        if !cfg.email.enabled || !cfg.email.signal_preclose_enabled || !cfg.email.sendable() {
            return;
        }
        for candidate in candidates {
            let (subject, body) = preclose_candidate_email_payload(&candidate);
            tracing::info!(
                candidate_id = candidate.id,
                symbol = candidate.symbol,
                "准备发送临时未收盘推演邮件"
            );
            let email_cfg = cfg.email.clone();
            tokio::task::spawn_blocking(move || {
                let _ = n_core::notify::email::send_summary(&subject, &body, &email_cfg);
            });
        }
    });
}

/// Separate from quote/execution polling: bridge waits never delay those loops or chart requests.
fn spawn_live_chart_publisher(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = ctx.services.live_chart.wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_millis(500)) => {},
            }
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let config = ctx.services.config().await;
            if config.data_source.primary_source != "tqsdk"
                || !ctx.services.data_source.tq_is_available()
            {
                ctx.services.live_chart.clear();
                continue;
            }
            for symbol in ctx.realtime_hub.chart_symbols().await {
                ctx.services.live_chart.request(&symbol);
            }
            // Four bounded local bridge reads at a time; the bridge already maintains 5m serials.
            let mut jobs = tokio::task::JoinSet::new();
            for symbol in ctx.services.live_chart.due_symbols(4) {
                if !n_core::scheduler::is_symbol_trading_time(&symbol, &Local::now()) {
                    continue;
                }
                let ctx = ctx.clone();
                let bridge_port = config.data_source.bridge_port;
                jobs.spawn(async move {
                    use n_core::fetch::MarketDataSource;
                    let tq = ctx.services.data_source.tq_client().await;
                    let requested_at = Instant::now();
                    match tokio::time::timeout(
                        Duration::from_millis(3000),
                        tq.fetch_minute_raw(&symbol, "5m", 300),
                    )
                    .await
                    {
                        Ok(Ok(raw)) => {
                            let current = ctx.services.config().await;
                            if current.data_source.primary_source != "tqsdk"
                                || current.data_source.bridge_port != bridge_port
                                || !ctx.services.data_source.tq_is_available()
                            {
                                return;
                            }
                            let now = Local::now();
                            let bars = ctx.services.live_chart.publish_after(
                                &symbol,
                                raw.klines,
                                now.naive_local(),
                                requested_at,
                            );
                            for tf in n_core::derive::Timeframe::supported() {
                                let bar = bars.iter().find(|bar| bar.timeframe == tf.as_str());
                                let payload = serde_json::json!({
                                    "symbol": symbol, "timeframe": tf.as_str(), "bar": bar,
                                    "updated_at": now.timestamp_millis(),
                                });
                                ctx.realtime_hub
                                    .broadcast_kline(
                                        ctx.next_event_seq(),
                                        "kline.partial",
                                        &symbol,
                                        tf.as_str(),
                                        payload,
                                    )
                                    .await;
                            }
                        }
                        _ => {
                            tracing::debug!(symbol, "后台实时柱更新未就绪，旧结果按新鲜度自动过期")
                        }
                    }
                });
            }
            while let Some(result) = jobs.join_next().await {
                if let Err(error) = result {
                    tracing::warn!(%error, "后台实时柱任务失败");
                }
            }
        }
    });
}

type SnapshotBatch = (Instant, Vec<n_core::service::MarketSnapshot>);

/// One ordered, bounded entry worker preserves every sampled crossing. Slow
/// closed-bar analysis consumes the latest frame, with at most one scan active.
fn spawn_quote_detectors(
    ctx: Arc<ServerContext>,
) -> (
    tokio::sync::mpsc::Sender<SnapshotBatch>,
    tokio::sync::watch::Sender<Option<SnapshotBatch>>,
) {
    let (entry_tx, mut entry_rx) = tokio::sync::mpsc::channel::<SnapshotBatch>(8);
    let (slow_tx, mut slow_rx) = tokio::sync::watch::channel::<Option<SnapshotBatch>>(None);
    let entry_ctx = ctx.clone();
    tokio::spawn(async move {
        let ctx = entry_ctx;
        let mut heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut hits_in_window = 0u64;
        let mut hard_log = RepeatLimiter::new(Duration::from_secs(60));
        while let Some((received_at, snapshots)) = entry_rx.recv().await {
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let queue_ms = received_at.elapsed().as_millis();
            let stage = Instant::now();
            // 检测入场价命中
            if let Ok(hits) = ctx
                .services
                .entry_trigger_hits(&snapshots)
                .await
                .map_err(|error| tracing::warn!("入场检测失败: {error:#}"))
            {
                if !hits.is_empty() {
                    hits_in_window += hits.len() as u64;
                    let seq = ctx.next_event_seq();
                    ctx.realtime_hub
                        .broadcast(
                            seq,
                            "entry.triggered",
                            serde_json::to_value(&hits).unwrap_or_default(),
                        )
                        .await;
                }
            }

            let entry_ms = stage.elapsed().as_millis();
            heartbeat.observe("queue_ms", queue_ms);
            heartbeat.observe("entry_ms", entry_ms);
            heartbeat.finish_round();
            // 常态只进分钟摘要；单轮超过 2 秒说明已经卡住，必须立刻看见。
            if entry_ms >= 2000 {
                if let Some(suppressed) = hard_log.allow("entry") {
                    tracing::warn!(entry_ms, queue_ms, suppressed, "入场检测单轮严重超时");
                }
            }
            if let Some((rounds, text)) = heartbeat.drain() {
                tracing::info!(
                    "[ENTRY_DIGEST] window=60s rounds={} hits={}{}",
                    rounds,
                    hits_in_window,
                    text
                );
                hits_in_window = 0;
            }
        }
    });
    tokio::spawn(async move {
        let mut heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut hard_log = RepeatLimiter::new(Duration::from_secs(60));
        while slow_rx.changed().await.is_ok() {
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let Some((received_at, snapshots)) = slow_rx.borrow_and_update().clone() else {
                continue;
            };
            let queue_ms = received_at.elapsed().as_millis();
            let stage = Instant::now();
            // 检测关键区域手工画线
            if let Ok(alerts) = ctx
                .services
                .manual_level_alerts(&snapshots)
                .await
                .map_err(|error| tracing::warn!("关键区域检测失败: {error:#}"))
            {
                if !alerts.is_empty() {
                    let seq = ctx.next_event_seq();
                    ctx.realtime_hub
                        .broadcast(
                            seq,
                            "manual_level.triggered",
                            serde_json::to_value(&alerts).unwrap_or_default(),
                        )
                        .await;
                }
            }

            let manual_ms = stage.elapsed().as_millis();
            let stage = Instant::now();
            // 收盘前预检测 (机制一)
            match ctx.services.preclose_tick(&snapshots).await {
                Ok(updates) if !updates.is_empty() => {
                    let seq = ctx.next_event_seq();
                    ctx.realtime_hub
                        .broadcast(
                            seq,
                            "preclose-signal",
                            serde_json::to_value(&updates).unwrap_or_default(),
                        )
                        .await;
                    record_preclose_notifications(&ctx, &updates).await;
                    spawn_preclose_emails(ctx.clone(), updates);
                }
                Err(error) => tracing::warn!("收盘前预检测轮询失败: {error:#}"),
                _ => {}
            }

            let preclose_ms = stage.elapsed().as_millis();
            let stage = Instant::now();
            // 临时未收盘推演扫描 (机制二)
            match ctx.services.preclose_candidate_tick(&snapshots).await {
                Ok(updates) if !updates.is_empty() => {
                    let seq = ctx.next_event_seq();
                    ctx.realtime_hub
                        .broadcast(
                            seq,
                            "preclose-candidate",
                            serde_json::to_value(&updates).unwrap_or_default(),
                        )
                        .await;
                    record_preclose_candidate_notifications(&ctx, &updates).await;
                    spawn_preclose_candidate_emails(ctx.clone(), updates);
                }
                Err(error) => tracing::warn!("临时未收盘推演轮询失败: {error:#}"),
                _ => {}
            }
            let candidate_ms = stage.elapsed().as_millis();
            heartbeat.observe("queue_ms", queue_ms);
            heartbeat.observe("manual_ms", manual_ms);
            heartbeat.observe("preclose_ms", preclose_ms);
            heartbeat.observe("candidate_ms", candidate_ms);
            heartbeat.finish_round();
            if candidate_ms >= 3000 {
                if let Some(suppressed) = hard_log.allow("slow") {
                    tracing::warn!(
                        candidate_ms,
                        manual_ms,
                        preclose_ms,
                        suppressed,
                        "后台行情检测单轮严重超时"
                    );
                }
            }
            if let Some((rounds, text)) = heartbeat.drain() {
                tracing::info!("[SLOW_DIGEST] window=60s rounds={}{}", rounds, text);
            }
        }
    });
    (entry_tx, slow_tx)
}

fn spawn_quote_poller(ctx: Arc<ServerContext>) {
    let (entry_tx, slow_tx) = spawn_quote_detectors(ctx.clone());
    tokio::spawn(async move {
        let mut heartbeat = Heartbeat::new(Duration::from_secs(60));
        let mut hard_log = RepeatLimiter::new(Duration::from_secs(60));
        let mut period =
            Duration::from_millis(ctx.services.config().await.quote.poll_interval_ms.max(100));
        let mut ticker = tokio::time::interval(period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let interval_ms = ctx.services.config().await.quote.poll_interval_ms;
            let configured = Duration::from_millis(interval_ms.max(100));
            if configured != period {
                period = configured;
                ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            }
            ticker.tick().await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }

            let now = Local::now();
            if !n_core::scheduler::is_trading_time(&now) {
                continue;
            }

            let cycle_started = Instant::now();
            let contracts: Vec<String> = ctx
                .trader_snapshot
                .read()
                .await
                .get("broker_positions")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| p["instrument_id"].as_str().map(str::to_uppercase))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            match ctx
                .services
                .realtime_quotes_with_contracts(&contracts)
                .await
            {
                Ok((snapshots, held_quotes)) => {
                    let fetch_ms = cycle_started.elapsed().as_millis();
                    // Normal price updates maintain all seeded periods without SQL or bridge reads.
                    let cfg = ctx.services.config().await;
                    let updated_bars = if cfg.data_source.primary_source == "tqsdk"
                        && ctx.services.data_source.tq_is_available()
                    {
                        ctx.services
                            .live_chart
                            .update_prices(&snapshots, Local::now().naive_local())
                    } else {
                        Vec::new()
                    };
                    let seq = ctx.next_event_seq();
                    let mut display_quotes = snapshots.clone();
                    display_quotes.extend(held_quotes);
                    ctx.realtime_hub
                        .broadcast(
                            seq,
                            "quote.updated",
                            serde_json::to_value(&display_quotes).unwrap_or_default(),
                        )
                        .await;

                    let cycle_ms = cycle_started.elapsed().as_millis();
                    heartbeat.observe("fetch_ms", fetch_ms);
                    heartbeat.observe("cycle_ms", cycle_ms);
                    heartbeat.observe("interval_ms", interval_ms as u128);
                    heartbeat.finish_round();
                    // 单轮超过 3 秒说明轮询已经跟不上配置间隔，立刻告警。
                    if cycle_ms >= 3000 {
                        if let Some(suppressed) = hard_log.allow("quote") {
                            tracing::warn!(
                                fetch_ms,
                                cycle_ms,
                                interval_ms,
                                suppressed,
                                "行情采集单轮严重超时"
                            );
                        }
                    }
                    if let Some((rounds, text)) = heartbeat.drain() {
                        tracing::info!("[QUOTE_DIGEST] window=60s rounds={}{}", rounds, text);
                    }
                    for bar in updated_bars {
                        let sym = bar.symbol.clone();
                        let tf = bar.timeframe.clone();
                        ctx.realtime_hub
                            .broadcast_kline(
                                ctx.next_event_seq(),
                                "kline.partial",
                                &sym,
                                &tf,
                                serde_json::json!({ "symbol": sym, "timeframe": tf, "bar": bar }),
                            )
                            .await;
                    }

                    let received_at = Instant::now();
                    slow_tx.send_replace(Some((received_at, snapshots.clone())));
                    if entry_tx.capacity() == 0 {
                        tracing::warn!("入场检测队列已满，行情采集等待有界背压");
                    }
                    if entry_tx.send((received_at, snapshots)).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!("实时行情轮询失败: {e}");
                }
            }
        }
    });
}

fn ends_fifteen_minute_bar(bar_end: &str) -> bool {
    chrono::NaiveDateTime::parse_from_str(bar_end, "%Y-%m-%d %H:%M:%S")
        .is_ok_and(|dt| dt.minute() % 15 == 0 && dt.second() == 0)
}

#[cfg(test)]
mod closed_scan_boundary_tests {
    use super::ends_fifteen_minute_bar;

    #[test]
    fn only_closed_fifteen_minute_boundaries_enqueue_scan() {
        assert!(ends_fifteen_minute_bar("2026-11-03 21:15:00"));
        assert!(ends_fifteen_minute_bar("2026-11-03 23:30:00"));
        assert!(!ends_fifteen_minute_bar("2026-11-03 21:05:00"));
        assert!(!ends_fifteen_minute_bar("2026-11-03 21:10:00"));
        assert!(!ends_fifteen_minute_bar("2026-11-03 21:15:01"));
        assert!(!ends_fifteen_minute_bar("invalid"));
    }
}

fn spawn_tq_bar_event_consumer(ctx: Arc<ServerContext>, scan_wake: Arc<tokio::sync::Notify>) {
    tokio::spawn(async move {
        let mut is_first = true;
        let mut after_id = 0u64;
        let mut stream_id = String::new();
        let mut poll_backoff_ms = 500u64;
        loop {
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }

            let cfg = ctx.services.config().await;
            if cfg.data_source.primary_source != "tqsdk"
                || !ctx.services.data_source.tq_is_available()
            {
                // A missing source is not a long-poll response: avoid a busy loop.
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }

            if is_first {
                is_first = false;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }

            let tq = ctx.services.data_source.tq_client().await;
            let poll_started = Instant::now();
            let response = match tq.poll_closed_bar_events(after_id, 25).await {
                Ok(response) => {
                    poll_backoff_ms = 500;
                    response
                }
                Err(error) => {
                    tracing::warn!("天勤闭合事件长轮询失败: {error:#}");
                    tokio::time::sleep(Duration::from_millis(poll_backoff_ms)).await;
                    poll_backoff_ms = (poll_backoff_ms * 2).min(5_000);
                    continue;
                }
            };
            let empty_response = response.events.is_empty();
            let mut persist_failed = false;
            {
                if stream_id.is_empty() {
                    stream_id = response.stream_id.clone();
                } else if stream_id != response.stream_id {
                    stream_id = response.stream_id;
                    after_id = 0;
                    // Replay the new stream from the beginning after a bridge restart.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                let enabled = match n_core::storage::repo::list_symbols(&ctx.db, true).await {
                    Ok(symbols) => symbols,
                    Err(error) => {
                        tracing::warn!("读取闭合事件启用品种失败: {error:#}");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        continue;
                    }
                };
                for ev in response.events {
                    if !enabled.iter().any(|symbol| symbol.code == ev.symbol) {
                        after_id = after_id.max(ev.event_id);
                        continue;
                    }
                    // A closure notification is a commitment that the final bar
                    // and its derived candles are already readable in the DB.
                    let store_started = Instant::now();
                    let closure = match ctx.services.store_tq_chart_closure(&ev).await {
                        Ok(update) => update,
                        Err(error) => {
                            tracing::warn!(symbol = %ev.symbol, bar_end = %ev.bar_end, "闭合K线入库或图表更新准备失败，将重试: {error:#}");
                            persist_failed = true;
                            break;
                        }
                    };
                    if ends_fifteen_minute_bar(&ev.bar_end) {
                        match n_core::storage::scan_jobs::enqueue(
                            &ctx.db,
                            &ev.symbol,
                            &ev.bar_end,
                            Local::now().timestamp(),
                            true,
                        )
                        .await
                        {
                            Ok(true) => scan_wake.notify_waiters(),
                            Ok(false) => {}
                            Err(error) => {
                                tracing::warn!(
                                    symbol = %ev.symbol, bar_end = %ev.bar_end, event_id = ev.event_id,
                                    "闭合扫描任务写入失败，将重试: {error:#}"
                                );
                                persist_failed = true;
                            }
                        }
                    }
                    if let Some(closure) = closure {
                        let update = ctx.services.chart_history_update(closure).await;
                        ctx.realtime_hub
                            .broadcast_chart_history(
                                ctx.next_event_seq(),
                                &ev.symbol,
                                serde_json::json!(&update),
                            )
                            .await;
                        for bar in update.bars {
                            ctx.realtime_hub.broadcast_kline(
                                ctx.next_event_seq(), "kline.closed", &ev.symbol, &bar.timeframe,
                                serde_json::json!({"symbol":ev.symbol,"timeframe":bar.timeframe,"bar":bar,
                                    "series_revision":update.series_revision}),
                            ).await;
                        }
                    }
                    if persist_failed {
                        break;
                    }
                    after_id = after_id.max(ev.event_id);
                    tracing::info!(
                        source_emitted_at = %ev.emitted_at,
                        proof = ?ev.proof,
                        event_id = ev.event_id,
                        received_to_store_ms = store_started.elapsed().as_millis(),
                        "🔔 [FAST_PATH] 收到天勤闭合K线: {} {} {}",
                        ev.symbol,
                        ev.period,
                        ev.bar_end
                    );
                }
            }
            if persist_failed {
                // Keep after_id at the preceding committed event and retry the failed one.
                tokio::time::sleep(Duration::from_millis(500)).await;
            } else if empty_response && poll_started.elapsed() < Duration::from_millis(200) {
                // Defensive throttle for a misconfigured endpoint that immediately returns empty.
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    });
}

fn spawn_tq_warmup(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if ctx.services.config().await.data_source.primary_source != "tqsdk" {
                break;
            }
            if !ctx.services.data_source.tq_available_or_probe().await {
                continue;
            }
            let Ok(symbols) = n_core::storage::repo::list_symbols(&ctx.db, true).await else {
                continue;
            };
            let codes: Vec<String> = symbols.into_iter().map(|s| s.code).collect();
            if codes.is_empty() {
                break;
            }
            let tq = ctx.services.data_source.tq_client().await;
            match tq.subscribe_klines(&codes, "5m", 300).await {
                Ok(response)
                    if response.failed.is_empty() && response.subscribed.len() == codes.len() =>
                {
                    // Also works when the server starts during a break: no trading
                    // tick or scheduler refresh is required to recover the last bar.
                    let stats = ctx.services.reconcile_tq_finality(&codes).await;
                    tracing::info!(
                        "收盘订阅预热及补偿完成: 成功 {} 失败 {}",
                        stats.succeeded,
                        stats.failures
                    );
                    broadcast_data_updated(&ctx, stats.succeeded, stats.failures).await;
                    if stats.failures == 0 {
                        break;
                    }
                }
                Ok(response) => tracing::warn!(
                    "收盘订阅尚未就绪: 已订阅 {} 失败 {:?}",
                    response.subscribed.len(),
                    response.failed
                ),
                Err(error) => tracing::warn!("收盘订阅失败，将重试: {error:#}"),
            }
        }
    });
}

#[cfg(test)]
mod quote_delivery_tests {
    use super::*;

    #[tokio::test]
    async fn pending_switch_interrupts_idle_tianqin_long_poll() {
        let route = crate::quote_route::RouteRuntime::new(None);
        route.commit_stream(SourceId::Tianqin, "tq", None);
        let poll = route_io(&route, None, std::future::pending::<anyhow::Result<()>>());
        let switch = async {
            tokio::task::yield_now().await;
            route.request_manual_switch(SourceId::Ctp(8770), "manual");
        };
        let result = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(poll, switch).0
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(route.pending_target(), Some(SourceId::Ctp(8770)));
    }

    #[test]
    fn heartbeat_collapses_rounds_into_one_line() {
        let mut heartbeat = Heartbeat::new(Duration::from_millis(0));
        heartbeat.observe("entry_ms", 10);
        heartbeat.observe("entry_ms", 30);
        heartbeat.finish_round();
        heartbeat.observe("entry_ms", 50);
        heartbeat.finish_round();

        let (rounds, text) = heartbeat.drain().expect("窗口到期后应输出一行");
        assert_eq!(rounds, 2);
        // 两轮分别是 40ms 与 50ms：avg 按轮次摊平，max 保留最慢那次。
        assert!(text.contains("entry_ms_avg=45.0"), "{text}");
        assert!(text.contains("entry_ms_max=50"), "{text}");
        // 清零后没有新样本就不再输出。
        assert!(heartbeat.drain().is_none());
    }

    #[test]
    fn sse_digest_flags_reconnect_storm_with_counts() {
        let mut digest = SseDigest::new();
        digest.connects = 12;
        digest.subscribed_contracts = 312;
        digest.started = Instant::now() - Duration::from_secs(61);

        let (storm, line) = digest.drain_if_due().expect("窗口到期后应输出摘要");
        assert!(storm, "12 次建连/分钟属于重建风暴");
        assert!(line.contains("connects=12"), "{line}");
        assert!(line.contains("subscribed_contracts=312"), "{line}");
        // 摘要输出后计数归零，空闲窗口不再刷。
        assert!(digest.drain_if_due().is_none());
    }

    #[test]
    fn sse_digest_stays_quiet_on_healthy_reconnect() {
        let mut digest = SseDigest::new();
        digest.connects = 2;
        digest.started = Instant::now() - Duration::from_secs(61);

        let (storm, line) = digest.drain_if_due().expect("有活动就应输出");
        assert!(!storm);
        assert!(line.contains("connects=2"), "{line}");
    }

    fn registration_engine() -> Arc<n_core::trader::ExecutionEngine> {
        Arc::new(n_core::trader::ExecutionEngine::new(
            n_core::trader::CtpTraderClient::for_port(1),
            Default::default(),
        ))
    }

    #[tokio::test]
    async fn registered_signals_skip_reprocessing_without_suppressing_other_accounts_or_modules() {
        let engine = registration_engine();
        engine
            .register_condition(
                Some(42),
                "PB0",
                "pb2611",
                n_core::analyze::model::Dir::Up,
                1000.0,
                990.0,
                1200.0,
                3.6,
                "2026-10-27 10:00:00",
            )
            .await
            .unwrap();
        let conditions = engine.list_conditions().await;
        let definition = engine.definition().await;
        let first = SignalRegistrationTarget {
            engine: engine.clone(),
            definition: definition.clone(),
            created_at: None,
            registered: registered_event_ids(conditions.clone(), &definition.strategy_id),
        };
        let other = SignalRegistrationTarget {
            engine: registration_engine(),
            definition: Default::default(),
            created_at: None,
            registered: Default::default(),
        };
        assert!(!first.needs(42, "2026-10-27 10:00:00"));
        assert!(first.needs(43, "2026-10-27 10:00:00"));
        assert!(other.needs(42, "2026-10-27 10:00:00"));
        assert!(registered_event_ids(conditions, "another_strategy").is_empty());
    }

    #[test]
    fn new_instance_registration_keeps_its_original_creation_cutoff() {
        let created =
            chrono::NaiveDateTime::parse_from_str("2026-10-27 10:00:00", "%Y-%m-%d %H:%M:%S")
                .unwrap()
                .and_local_timezone(Local)
                .single()
                .unwrap()
                .timestamp();
        let target = SignalRegistrationTarget {
            engine: registration_engine(),
            definition: Default::default(),
            created_at: Some(created),
            registered: Default::default(),
        };
        assert!(!target.needs(42, "2026-10-27 09:59:59"));
        assert!(target.needs(42, "2026-10-27 10:00:00"));
        assert!(!target.needs(42, "invalid time"));
    }

    fn quote(code: &str, price: f64) -> ReceivedExecutionQuote {
        let received_at = chrono::Utc::now().timestamp();
        ReceivedExecutionQuote {
            symbol: code.into(),
            quote: ExecutionQuote {
                instrument_id: code.into(),
                exchange_id: "SHFE".into(),
                underlying_symbol: String::new(),
                last: price,
                bid: price - 1.0,
                ask: price + 1.0,
                tick: 1.0,
                lower: 1.0,
                upper: 2000.0,
                timestamp: received_at,
            },
            received_at,
        }
    }

    #[tokio::test]
    async fn drains_full_queue_without_discarding_intermediate_ticks() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let first = QuoteBatch {
            events: vec![quote("pb2611", 1000.0)],
            checkpoint: None,
            ..Default::default()
        };
        for price in 0..64 {
            let mut event = quote("pb2611", 990.0 + price as f64);
            event.received_at = price;
            tx.try_send(QuoteBatch {
                events: vec![event],
                checkpoint: (price == 63).then_some(64),
                ..Default::default()
            })
            .unwrap();
        }
        let batch = drain_quote_batches(&mut rx, first);
        assert_eq!(batch.checkpoint, Some(64));
        let events = batch.events;
        assert_eq!(events.len(), 65);
        assert_eq!(events[0].quote.last, 1000.0);
        assert_eq!(events[1].quote.last, 990.0);
        assert_eq!(events[64].quote.last, 1053.0);
        assert_eq!(events[64].received_at, 63);
        assert!(rx.is_empty());
        tx.try_send(QuoteBatch {
            events: vec![quote("pb2611", 1054.0)],
            checkpoint: None,
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn routes_only_subscribed_quotes_and_keeps_tick_order() {
        let events = vec![
            quote("pb2611", 1000.0),
            quote("cu2611", 1200.0),
            quote("pb2611", 990.0),
        ];
        let selected =
            filter_quote_events(&events, &std::collections::HashSet::from(["PB2611".into()]));
        assert_eq!(
            selected
                .iter()
                .map(|event| event.quote.last)
                .collect::<Vec<_>>(),
            vec![1000.0, 990.0]
        );
        assert!(filter_quote_events(&events, &Default::default()).is_empty());
        let mut alias = quote("pb2611", 1001.0);
        alias.symbol = "PB0".into();
        assert_eq!(
            filter_quote_events(
                &vec![alias],
                &std::collections::HashSet::from(["PB0".into()])
            )
            .len(),
            1
        );
    }

    /// P1 的回归：端口顺序只由配置决定，不再有"实盘优先于 SimNow"的隐式排序。
    #[test]
    fn ctp_port_order_is_configured_not_inferred_from_broker() {
        use crate::quote_route::{ctp_port_order, PortCandidate};
        let ports = vec![
            PortCandidate {
                port: 8767,
                broker_id: "9999".into(),
                enabled: true,
            },
            PortCandidate {
                port: 8768,
                broker_id: "9999".into(),
                enabled: false,
            },
            PortCandidate {
                port: 8769,
                broker_id: "2071".into(),
                enabled: true,
            },
            PortCandidate {
                port: 8770,
                broker_id: "7090".into(),
                enabled: true,
            },
        ];
        // 默认配置（空 preferred_ports）且没有当前源：端口升序。
        let cfg = n_core::config::QuoteRouteConfig::default();
        assert_eq!(ctp_port_order(&cfg, &ports, None), vec![8767, 8769, 8770]);
        // 当前源优先（升级不变性：重启不会换源）。
        assert_eq!(
            ctp_port_order(&cfg, &ports, Some(8770)),
            vec![8770, 8767, 8769]
        );
        // 显式配置顺序严格按照配置，与 broker_id 无关，且不追加未配置的端口。
        let configured = n_core::config::QuoteRouteConfig {
            preferred_ports: vec![8769, 8767],
            ..n_core::config::QuoteRouteConfig::default()
        };
        assert_eq!(
            ctp_port_order(&configured, &ports, Some(8770)),
            vec![8769, 8767]
        );
        assert_eq!(
            n_core::trader::QuoteSource::default(),
            n_core::trader::QuoteSource::Ctp
        );
    }

    #[test]
    fn ctp_status_events_advance_the_shared_stream_cursor() {
        let disconnected = n_core::trader::CtpMarketEvent::Status {
            seq_id: 42,
            stream_id: "stream-a".into(),
            status: "disconnected".into(),
            reason: Some(4097),
            error_id: None,
            error_msg: None,
            trading_day: None,
            timestamp: Some(1.0),
        };
        assert_eq!(super::advance_ctp_cursor(41, &disconnected), 42);
        assert_eq!(super::advance_ctp_cursor(50, &disconnected), 50);
    }

    #[test]
    fn ctp_stream_reconnect_backoff_caps_and_resets() {
        let mut backoff = super::StreamBackoff::new(
            std::time::Duration::from_millis(500),
            std::time::Duration::from_secs(2),
        );
        assert_eq!(backoff.next(), std::time::Duration::from_millis(500));
        assert_eq!(backoff.next(), std::time::Duration::from_secs(1));
        assert_eq!(backoff.next(), std::time::Duration::from_secs(2));
        assert_eq!(backoff.next(), std::time::Duration::from_secs(2));
        backoff.reset();
        assert_eq!(backoff.next(), std::time::Duration::from_millis(500));
    }

    #[test]
    fn actual_contract_from_quote_prefers_underlying_contract_and_handles_continuous_code() {
        let mut tq_continuous = quote("eb", 8522.0).quote;
        tq_continuous.underlying_symbol = "DCE.eb2701".into();
        assert_eq!(
            actual_contract_from_quote(&tq_continuous).as_deref(),
            Some("eb2701")
        );

        let mut explicit_contract = quote("pb2611", 16800.0).quote;
        explicit_contract.underlying_symbol = "PB0".into();
        assert_eq!(
            actual_contract_from_quote(&explicit_contract).as_deref(),
            Some("pb2611")
        );

        let mut unresolved = quote("eb", 8522.0).quote;
        unresolved.underlying_symbol = "EB0".into();
        assert_eq!(actual_contract_from_quote(&unresolved), None);
    }

    #[test]
    fn latest_rollover_contracts_picks_confirmed_latest_and_ignores_invalid_rows() {
        use n_core::storage::entities::rollovers::Model;
        let row = |symbol: &str, ts: &str, to_contract: &str, confirmed: bool| Model {
            symbol: symbol.into(),
            ts: ts.into(),
            from_contract: String::new(),
            to_contract: to_contract.into(),
            confirmed,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let resolved = latest_rollover_contracts(&[
            row("EB0", "2026-10-20 09:05:00", "", false),
            row("EB0", "2026-11-25 21:05:00", "eb2612", true),
            row("EB0", "2026-12-01 09:05:00", "eb2701", true),
            row("EB0", "2026-12-01 21:05:00", "eb2702", false),
        ]);
        assert_eq!(resolved.get("EB0").map(String::as_str), Some("eb2701"));
    }

    #[test]
    fn ctp_chart_symbol_for_tick_excludes_non_main_and_held_old_contracts() {
        let main_contract_to_symbol =
            std::collections::HashMap::from([("EB2701".to_string(), "EB0".to_string())]);
        assert_eq!(
            ctp_chart_symbol_for_tick(&main_contract_to_symbol, "eb2701"),
            Some("EB0")
        );
        assert_eq!(
            ctp_chart_symbol_for_tick(&main_contract_to_symbol, "EB2701"),
            Some("EB0")
        );
        // Old/held or far-month contracts must not update EB0's live chart candle
        assert_eq!(
            ctp_chart_symbol_for_tick(&main_contract_to_symbol, "eb2612"),
            None
        );
        assert_eq!(
            ctp_chart_symbol_for_tick(&main_contract_to_symbol, "eb2702"),
            None
        );
    }
}
