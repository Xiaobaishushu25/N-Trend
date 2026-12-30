//! One bounded read and one quote request for all active key-zone accounts.
use super::*;
use n_core::{
    storage::{repo, zone},
    trader::key_zone::{self, Routed},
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

fn current(symbol: &str, end: &str, now: i64) -> bool {
    let Ok(mut at) = chrono::NaiveDateTime::parse_from_str(end, "%Y-%m-%d %H:%M:%S") else {
        return false;
    };
    let epoch = at.and_utc().timestamp() - 28800;
    if key_zone::cutoff(epoch).is_some() {
        return false;
    }
    let drift = now - epoch;
    if !(0..=7 * 86400).contains(&drift) {
        return false;
    }
    for _ in 0..drift / 900 {
        at += chrono::Duration::minutes(15);
        if key_zone::cutoff(at.and_utc().timestamp() - 28800).is_some()
            || n_core::scheduler::expected_5m_close(symbol, at)
        {
            return false;
        }
    }
    true
}

async fn refresh(ctx: &ServerContext) -> anyhow::Result<()> {
    let Some(manager) = ctx.instances.get() else {
        return Ok(());
    };
    let mut targets = vec![];
    for r in manager.all().await {
        let d = r.engine.definition().await;
        if d.strategy_id == key_zone::ID && !r.engine.paused().await {
            targets.push((r, d.revision));
        }
    }
    if targets.is_empty() {
        return Ok(());
    }
    let db = ctx.services.chart_reader();
    let tail = zone::execution_tail(db).await?;
    let mut rows = vec![];
    let mut cutoff = 0;
    if !tail.is_empty() {
        cutoff = repo::get_setting(db, "execution_signal_not_before")
            .await?
            .map(|s| s.parse::<i64>())
            .transpose()?
            .unwrap_or(0);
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
            if !key_zone::contract_matches(&symbol, contract)
                || !current(&symbol, &end, chrono::Utc::now().timestamp())
            {
                continue;
            }
            // n and bar_end were committed atomically and are contract-local.
            // No history load per signal. Reject gaps before the second eligible bar.
            if (age == 0 && signal.warning_ts != end)
                || (age == 1
                    && (signal.warning_ts >= end
                        || !current(
                            &symbol,
                            &signal.warning_ts,
                            n_core::trader::candidates::parse_time(&end)? - 1,
                        )))
            {
                continue;
            }
            checked.push((
                generation,
                Routed {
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
        rows.sort_by_key(|r| {
            (
                std::cmp::Reverse(r.age),
                match r.signal.kind.as_str() {
                    "RE1" => 1,
                    "RC5" => 2,
                    _ => 0,
                },
            )
        });
    }
    for (r, revision) in targets {
        let start = if r.definition.id == "default" {
            cutoff
        } else {
            cutoff.max(r.definition.created_at)
        };
        if let Err(e) = r.engine.apply_zone_window(&revision, start, &rows).await {
            tracing::warn!(instance=%r.definition.id,"关键区域计划更新失败: {e:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zone_recovery_rejects_missing_closes_and_weekend_carry() {
        let ts = |s: &str| n_core::trader::candidates::parse_time(s).unwrap();
        let end = "2026-10-16 10:00:00";
        assert!(current("PB0", end, ts(end) + 899));
        assert!(!current("PB0", end, ts(end) + 900));
        assert!(!current(
            "PB0",
            "2026-10-16 15:00:00",
            ts("2026-10-19 09:01:00")
        ));
        assert!(key_zone::cutoff(ts("2026-10-16 14:57:59")).is_none());
        assert!(key_zone::cutoff(ts("2026-10-16 14:58:00")).is_some());
    }
}
