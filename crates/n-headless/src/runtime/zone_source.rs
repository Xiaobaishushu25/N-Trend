//! One bounded read and one quote request for all active key-zone accounts.
use super::*;
use n_core::{
    storage::zone,
    trader::signals::{contract_matches, SignalBatch, SignalSource, ZoneSignal},
};

pub(super) fn spawn(ctx: Arc<ServerContext>) {
    let weak = Arc::downgrade(&ctx);
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(3));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            let Some(ctx) = weak.upgrade() else { break };
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if n_core::scheduler::is_trading_time(&Local::now()) {
                if let Err(e) = refresh(&ctx).await {
                    tracing::warn!("关键区域执行校验失败: {e:#}");
                }
            }
        }
    });
}

fn elapsed_closes(symbol: &str, end: &str, now: i64) -> Option<usize> {
    let mut at = chrono::NaiveDateTime::parse_from_str(end, "%Y-%m-%d %H:%M:%S").ok()?;
    let drift = now - (at.and_utc().timestamp() - 28800);
    if !(0..=7 * 86400).contains(&drift) {
        return None;
    }
    let mut count = 0;
    for _ in 0..drift / 900 {
        at += chrono::Duration::minutes(15);
        if n_core::scheduler::expected_5m_close(symbol, at) {
            count += 1;
        }
    }
    Some(count)
}
fn current(symbol: &str, end: &str, now: i64) -> bool {
    elapsed_closes(symbol, end, now) == Some(0)
}

async fn refresh(ctx: &ServerContext) -> anyhow::Result<()> {
    let targets = super::signal_hub::Subscribers::for_source(ctx, SignalSource::Zone).await;
    if targets.is_empty() {
        return Ok(());
    }
    let db = ctx.services.chart_reader();
    let tail = zone::execution_tail(db, targets.zone_lookback()).await?;
    let mut rows = vec![];
    let mut cutoff = 0;
    if !tail.is_empty() {
        cutoff = super::signal_hub::not_before(ctx).await?;
        let codes = tail
            .iter()
            .map(|r| r.0.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let tq = ctx.services.data_source.tq_client().await;
        let quotes =
            tokio::time::timeout(Duration::from_secs(3), tq.execution_quotes(&codes)).await??;
        let mut checked = Vec::new();
        for (symbol, generation, end, signal, age) in tail {
            let Some(q) = quotes
                .get(&symbol.to_uppercase())
                .filter(|q| q.valid() && q.tick == signal.tick)
            else {
                continue;
            };
            let contract = if q.underlying_symbol.is_empty() {
                &q.instrument_id
            } else {
                q.underlying_symbol.rsplit('.').next().unwrap_or("")
            };
            let Some((actual, _, first)) = n_core::storage::actual::head(db, &symbol).await? else {
                continue;
            };
            if (!q.underlying_symbol.is_empty()
                && !actual.eq_ignore_ascii_case(&q.underlying_symbol))
                || !actual
                    .rsplit('.')
                    .next()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(contract)
                || first.is_empty()
                || signal.warning_ts < first
                || !contract_matches(&symbol, contract)
                || !current(&symbol, &end, chrono::Utc::now().timestamp())
            {
                continue;
            }
            // n and bar_end were committed atomically and are contract-local.
            // Count scheduled closes only, without fetching per-symbol history.
            let last_close = n_core::trader::candidates::parse_time(&end)?;
            if (age == 0 && signal.warning_ts != end)
                || (age > 0
                    && (signal.warning_ts >= end
                        || elapsed_closes(&symbol, &signal.warning_ts, last_close - 1)
                            != Some(age - 1)))
            {
                continue;
            }
            checked.push((
                generation,
                ZoneSignal {
                    last_close,
                    signal,
                    contract: contract.into(),
                    age,
                    quote_at: q.timestamp,
                },
            ));
        }
        let generations = zone::current_generations(db).await?;
        for (generation, row) in checked {
            if generations.get(&row.signal.symbol) == Some(&generation) {
                rows.push(row);
            }
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.age));
    targets.publish(SignalBatch::Zones(&rows), cutoff).await;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_history_rejects_gaps_without_imposing_strategy_cutoffs() {
        let ts = |s: &str| n_core::trader::candidates::parse_time(s).unwrap();
        let end = "2026-10-16 10:00:00";
        assert!(current("PB0", end, ts(end) + 899));
        assert!(!current("PB0", end, ts(end) + 900));
        assert!(current(
            "PB0",
            "2026-10-16 14:45:00",
            ts("2026-10-16 14:58:00")
        ));
    }
}
