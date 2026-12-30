use super::*;

impl ExecutionEngine {
    /// A single bounded batch per account. Never hold an execution lock during
    /// SQL, history loading or the quote RPC. Old batches cannot cross a switch.
    pub async fn apply_zone_window(
        &self,
        expected: &str,
        not_before: i64,
        rows: &[crate::trader::key_zone::Routed],
    ) -> Result<()> {
        use crate::trader::key_zone::ID;
        let identity = self.identity.read().await.clone();
        let fallback = self.get_config().await;
        let mut s = self.state.lock().await;
        if s.definition.strategy_id != ID || s.definition.revision != expected || s.paused {
            return Ok(());
        }
        if rows.is_empty() {
            s.zone_checks.clear();
            return Ok(());
        }
        let now = self.now_utc().timestamp();
        let d = s.definition.clone();
        let cfg = s.active_config.as_ref().unwrap_or(&fallback);
        let strategy = self.registry.shared_strategy(&d)?;
        let context = StrategyContext {
            instance_id: &identity.1,
            positions: &[],
            orders: &[],
            conditions: &[],
            account: s.account_snapshot.as_ref(),
            quotes: &s.quotes,
            config: cfg,
            allow_entries: true,
        };
        let mut approvals = HashMap::new();
        let mut plans = vec![];

        let mut selected = std::collections::BTreeMap::<
            &str,
            (&crate::trader::key_zone::Routed, Option<&str>),
        >::new();
        let mut cancel = Vec::new();
        // Rows are oldest-first, BASE before RE1 before RC5. Successive closes can replace
        // a pending plan. A secondary route cannot displace a primary order.
        let mut terminal = HashSet::new();
        let mut last_exit = HashMap::<&str, &str>::new();
        let first = rows
            .iter()
            .map(|r| r.signal.warning_ts.as_str())
            .min()
            .unwrap();
        for c in s.conditions.values().filter(|c| {
            c.origin.strategy_id == ID
                && c.state.is_terminal()
                && !matches!(s.entry_stops.get(&c.id), Some(EntryStop::Abort { reason }) if reason == "zone_replaced")
                && c.warning_bar_ts.as_str() >= first
        }) {
            // A canceled or filled primary must not expose a lower-priority
            // route for the same close on the next refresh.
            terminal.insert((c.symbol.as_str(), c.warning_bar_ts.as_str()));
        }
        for p in s
            .history
            .iter()
            .rev()
            .filter(|p| p.exit_ts.as_str() > first)
        {
            last_exit
                .entry(&p.symbol)
                .and_modify(|t| *t = (*t).max(&p.exit_ts))
                .or_insert(&p.exit_ts);
        }
        for row in rows {
            let a = &row.signal;
            let ts = super::super::candidates::parse_time(&a.warning_ts)?;
            if row.age >= 2
                || now < ts
                || !(0..=15).contains(&(now - row.quote_at))
                || ts < not_before
                || crate::trader::key_zone::cutoff(now).is_some()
                || crate::trader::key_zone::cutoff(ts).is_some()
            {
                continue;
            }
            if terminal.contains(&(a.symbol.as_str(), a.warning_ts.as_str())) {
                continue;
            }
            let waiting = selected.get(a.symbol.as_str()).map(|p| &p.0.signal);
            if waiting.is_some_and(|w| {
                w.warning_ts == a.warning_ts
                    || (a.kind == "RC5" || a.kind == "RE1") && w.kind != "RC5"
            }) {
                continue;
            }
            if s.positions
                .values()
                .any(|p| p.symbol == a.symbol && !p.is_closed && p.volume > 0)
            {
                continue;
            }
            // The position at the signal close matters even when recovering after it closed.
            if last_exit
                .get(a.symbol.as_str())
                .is_some_and(|exit| *exit > a.warning_ts.as_str())
            {
                continue;
            }
            let parent = if a.kind == "RE1" {
                let Some(parent) =
                    crate::trader::key_zone::retry_parent(row, &s.history, &s.conditions)
                else {
                    continue;
                };
                Some(parent)
            } else {
                None
            };
            selected.insert(&a.symbol, (row, parent));
        }
        for c in s.conditions.values().filter(|c| c.origin.strategy_id == ID) {
            let Some((row, parent)) = selected.get(c.symbol.as_str()).copied() else {
                continue;
            };
            if c.origin.signal_id == row.signal.key {
                if !c.state.is_terminal()
                    && c.instrument_id.eq_ignore_ascii_case(&row.contract)
                    && c.frozen.as_ref().is_some_and(|f| {
                        let evidence = &f.plan.evidence;
                        evidence["parent"].as_str() == parent
                            && evidence["zone"] == serde_json::json!(row.signal.zone)
                            && evidence["band"] == serde_json::json!(row.signal.band)
                            && evidence["visit"] == serde_json::json!(row.signal.visit)
                            && evidence["tick_size"].as_f64() == Some(row.signal.tick)
                    })
                    && c.entry_price == row.signal.entry
                    && c.stop_price == row.signal.stop
                    && (c.direction == "down") == row.signal.short
                {
                    approvals.insert(row.signal.key.clone(), row.quote_at);
                }
                selected.remove(c.symbol.as_str());
            } else if !c.state.is_terminal() && c.warning_bar_ts <= row.signal.warning_ts {
                if matches!(
                    c.state,
                    ConditionState::Pending
                        | ConditionState::Triggered
                        | ConditionState::WaitingConfirm
                ) {
                    cancel.push(c.id.clone());
                } else {
                    selected.remove(c.symbol.as_str());
                }
            }
        }
        for (row, parent) in selected.into_values() {
            let event = StrategyEvent::Signal {
                source: ID.into(),
                payload: serde_json::json!({
                "candidate":row.signal,"age":row.age,"instrument_id":row.contract,"parent":parent}),
            };
            for intent in strategy.on_event(&event, &context, &mut serde_json::Value::Null)? {
                if let TradeIntent::Open(plan) = intent {
                    approvals.insert(plan.signal_id.clone(), row.quote_at);
                    plans.push(plan);
                }
            }
        }
        let cfg = cfg.clone();
        // A validated window already includes the age check, including on restart.
        for row in rows {
            if approvals.contains_key(&row.signal.key) {
                s.entry_symbols_ready.insert(row.signal.symbol.clone());
            }
        }
        if plans.is_empty() && cancel.is_empty() {
            s.zone_checks = approvals;
            return Ok(());
        }
        let mut next = s.clone();
        next.zone_checks = approvals;
        for id in cancel {
            next.abort_entry(&id, "zone_replaced");
            if let Some(c) = next.conditions.get(&id) {
                // Only pre-submission plans can release their slot here.
                if next.symbol_slots.get(&c.symbol) == Some(&id) && !next.is_entry_started(&id) {
                    let symbol = c.symbol.clone();
                    next.symbol_slots.remove(&symbol);
                }
            }
            let c = next.conditions.get_mut(&id).unwrap();
            c.state = ConditionState::Canceled;
            c.note = "关键区域新信号替换旧挂单".into();
        }
        for plan in plans {
            self.insert_plan(&mut next, plan, d.clone(), cfg.clone(), identity.clone())?;
        }
        self.commit_state(&mut s, next)
    }

    /// Shared immutable 15m history, no SQL and no execution lock during computation.
    pub async fn zone_protection(
        &self,
        symbol: &str,
        bars: Arc<Vec<crate::analyze::model::Bar>>,
    ) -> Result<()> {
        use crate::trader::{key_zone::ID, zone_protection};
        let work = {
            let s = self.state.lock().await;
            s.positions
                .values()
                .filter(|p| {
                    p.origin.strategy_id == ID
                        && p.symbol == symbol
                        && !p.is_closed
                        && p.volume > 0
                        && !s.closes.contains_key(&p.id)
                })
                .filter_map(|p| Some((p.clone(), s.conditions.get(&p.id)?.frozen.clone()?)))
                .collect::<Vec<_>>()
        };
        if work.is_empty() {
            return Ok(());
        }
        let updates = tokio::task::spawn_blocking(move || -> Result<Vec<_>> {
            let mut updates = vec![];
            for (p, f) in work {
                let opened = super::super::candidates::parse_time(&p.open_ts)?;
                let local = chrono::DateTime::from_timestamp(opened, 0)
                    .unwrap()
                    .naive_utc()
                    + chrono::Duration::hours(8);
                let start = local.format("%Y-%m-%d %H:%M:%S").to_string();
                let at = bars.partition_point(|b| b.dt.to_bar_ts() <= start);
                if at >= bars.len() {
                    continue;
                }
                if bars[at..].iter().any(|b| b.rollover) {
                    updates.push((p, None));
                    continue;
                }
                let evidence = &f.plan.evidence;
                let tick = evidence["tick_size"].as_f64().unwrap_or_default();
                let band = serde_json::from_value(evidence["band"].clone())?;
                let update = zone_protection::trace(
                    &bars,
                    at,
                    p.direction == "down",
                    tick,
                    p.fill_price,
                    p.initial_stop_price,
                    band,
                )?;
                updates.push((p, Some(update)));
            }
            Ok(updates)
        })
        .await??;
        let mut s = self.state.lock().await;
        let mut changed = false;
        for (old, update) in updates {
            let Some(p) = s.positions.get(&old.id).filter(|p| {
                !p.is_closed
                    && p.volume > 0
                    && p.fill_price == old.fill_price
                    && p.current_stop_price == old.current_stop_price
            }) else {
                continue;
            };
            let Some(update) = update else {
                changed |= Self::latch_exit(&mut s, &old.id, "rollover", old.fill_price, true);
                continue;
            };
            let sign = if p.direction == "up" { 1. } else { -1. };
            if (update.stop - p.current_stop_price) * sign > 1e-8 {
                s.positions.get_mut(&old.id).unwrap().current_stop_price = update.stop;
                changed = true;
            }
            if update.crossed {
                let reason = if (update.stop - old.initial_stop_price).abs() < 1e-8 {
                    "stop"
                } else {
                    "trailing"
                };
                changed |= Self::latch_exit(&mut s, &old.id, reason, update.stop, true);
            }
        }
        if changed {
            self.save(&mut s)?;
        }
        Ok(())
    }
}
