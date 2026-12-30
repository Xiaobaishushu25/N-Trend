use super::*;
use crate::trader::signals::*;

impl ExecutionEngine {
    /// Snapshot just the subscription and relevant IDs, never clone the order book.
    pub async fn signal_target(
        &self,
        source: SignalSource,
    ) -> Option<(String, SignalPolicy, HashSet<i64>)> {
        let s = self.state.lock().await;
        if s.paused {
            return None;
        }
        let d = &s.definition;
        let policy = self.registry.shared_strategy(d).ok()?.signal_policy();
        if !policy.sources.contains(&source) {
            return None;
        }
        let registered = if source == SignalSource::Pattern {
            s.conditions
                .values()
                .filter(|c| has_receipt(c, d))
                .filter_map(|c| c.event_id)
                .collect()
        } else {
            HashSet::new()
        };
        Some((d.revision.clone(), policy, registered))
    }
    pub async fn needs_pattern_comparison(&self) -> bool {
        let s = self.state.lock().await;
        self.registry
            .shared_strategy(&s.definition)
            .is_ok_and(|p| p.signal_policy().compare_pattern)
    }

    pub async fn pattern_receipt(&self, symbol: &str, score: f64, id: i64) -> Option<bool> {
        let s = self.state.lock().await;
        let d = &s.definition;
        let policy = self.registry.shared_strategy(d).ok()?.signal_policy();
        (policy.require_pattern_receipt && policy.accepts(symbol, score)).then(|| {
            !s.paused
                && s.conditions
                    .values()
                    .any(|c| has_receipt(c, d) && c.event_id == Some(id))
        })
    }
    pub async fn subscribes_pattern(&self, symbol: &str, score: f64) -> bool {
        let s = self.state.lock().await;
        !s.paused
            && self
                .registry
                .shared_strategy(&s.definition)
                .is_ok_and(|p| p.signal_policy().accepts(symbol, score))
    }

    /// All analysis sources enter here. Revalidate after async market reads.
    pub async fn dispatch_signals(
        &self,
        expected: &str,
        not_before: i64,
        batch: SignalBatch<'_>,
    ) -> Result<()> {
        let identity = self.identity.read().await.clone();
        let fallback = self.get_config().await;
        let multiplier = match batch {
            SignalBatch::Pattern { contract, .. } => self.broker_client().multiplier(contract),
            _ => 0.,
        };
        let mut s = self.state.lock().await;
        if s.paused || s.definition.revision != expected {
            return Ok(());
        }
        let d = &s.definition;
        let strategy = self.registry.shared_strategy(d)?;
        let policy = strategy.signal_policy();
        let source = batch.source();
        if !policy.sources.contains(&source) {
            return Ok(());
        }
        if let SignalBatch::Pattern { payload, .. } = batch {
            if !policy.accepts(
                payload["symbol"].as_str().unwrap_or_default(),
                payload["entry_score"].as_f64().unwrap_or_default(),
            ) || !payload["warning_ts"]
                .as_str()
                .and_then(|ts| crate::trader::candidates::parse_time(ts).ok())
                .is_some_and(|ts| ts >= not_before)
            {
                return Ok(());
            }
        }
        // Each subscriber gets only its own horizon, even if another asks for more.
        let restricted;
        let batch = match batch {
            SignalBatch::Zones(rows) => {
                let rows =
                    &rows[rows.partition_point(|row| row.age >= policy.zone_lookback.max(1))..];
                // Normally the full slice is shared. A newly created account can have a
                // later start than some of the still-current observations.
                let allowed = |r: &ZoneSignal| {
                    crate::trader::candidates::parse_time(&r.signal.warning_ts)
                        .is_ok_and(|at| at >= not_before)
                };
                if not_before > 0 && !rows.iter().all(allowed) {
                    restricted = rows
                        .iter()
                        .filter(|r| allowed(r))
                        .cloned()
                        .collect::<Vec<_>>();
                    SignalBatch::Zones(&restricted)
                } else {
                    SignalBatch::Zones(rows)
                }
            }
            other => other,
        };
        let now = self.now_utc().timestamp();
        let cfg = s.active_config.as_ref().unwrap_or(&fallback);
        let prior = s
            .strategy_states
            .get(&d.revision)
            .unwrap_or(&serde_json::Value::Null);
        let mut state = prior.clone();
        let context = SignalContext {
            revision: expected,
            now,
            not_before,
            multiplier,
            aborted_by: &|id, why| matches!(s.entry_stops.get(id),Some(EntryStop::Abort{reason}) if reason==why),
            portfolio: EntryPortfolio {
                conditions: &s.conditions,
                positions: &s.positions,
                orders: &s.orders,
                history: &s.history,
                state: prior,
            },
            account: StrategyContext {
                instance_id: &identity.1,
                positions: &[],
                orders: &[],
                conditions: &[],
                account: s.account_snapshot.as_ref(),
                quotes: &s.quotes,
                config: cfg,
                allow_entries: true,
            },
        };
        let decision = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            strategy.on_signals(batch, &context, &mut state)
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("策略信号处理异常")));
        let decision = match decision {
            Ok(v) => v,
            Err(e) => {
                s.paused = true;
                s.strategy_error = Some(e.to_string());
                s.signal_checks.clear();
                self.save(&mut s)?;
                return Err(e);
            }
        };
        let changed = state != *prior;
        if !changed && decision.intents.is_empty() && decision.replacements.is_empty() {
            s.renew_signals(source, decision.approvals);
            return Ok(());
        }
        let d = d.clone();
        let cfg = cfg.clone();
        let mut next = s.clone();
        if changed {
            next.strategy_states.insert(d.revision.clone(), state);
        }
        for replacement in decision.replacements {
            let id = replacement.id;
            let Some(c) = next.conditions.get(&id) else {
                anyhow::bail!("待替换条件单不存在")
            };
            anyhow::ensure!(
                c.origin.strategy_id == d.strategy_id
                    && matches!(
                        c.state,
                        ConditionState::Pending
                            | ConditionState::Triggered
                            | ConditionState::WaitingConfirm
                    ),
                "禁止跨策略或替换在途单"
            );
            let symbol = c.symbol.clone();
            next.abort_entry(&id, &replacement.reason);
            if next.symbol_slots.get(&symbol) == Some(&id) && !next.is_entry_started(&id) {
                next.symbol_slots.remove(&symbol);
            }
            let c = next.conditions.get_mut(&id).unwrap();
            c.state = ConditionState::Canceled;
            c.note = replacement.note;
        }
        for intent in decision.intents {
            let result = match intent {
                TradeIntent::Open(plan) => self
                    .insert_plan(&mut next, plan, d.clone(), cfg.clone(), identity.clone())
                    .map(|_| ()),
                other => Self::apply_control_intent(&mut next, &d, other, now),
            };
            if let Err(e) = result {
                s.paused = true;
                s.strategy_error = Some(e.to_string());
                s.signal_checks.clear();
                self.save(&mut s)?;
                return Err(e);
            }
        }
        next.renew_signals(source, decision.approvals);
        self.commit_state(&mut s, next)
    }

    /// No SQL and no execution lock while computing the frozen exit policy.
    pub async fn apply_closed_history(
        &self,
        symbol: &str,
        bars: Arc<Vec<crate::analyze::model::Bar>>,
    ) -> Result<()> {
        let work = {
            let s = self.state.lock().await;
            s.positions
                .values()
                .filter(|p| {
                    p.symbol == symbol
                        && !p.is_closed
                        && p.volume > 0
                        && !s.closes.contains_key(&p.id)
                })
                .filter_map(|p| {
                    let f = s.conditions.get(&p.id)?.frozen.as_ref()?;
                    let rule = self
                        .registry
                        .exit(&f.definition.exit_policy)
                        .ok()?
                        .history_rule()?;
                    Some((p.clone(), f.clone(), rule))
                })
                .collect::<Vec<_>>()
        };
        if work.is_empty() {
            return Ok(());
        }
        let updates = tokio::task::spawn_blocking(move || -> Result<Vec<_>> {
            let mut updates = vec![];
            for (p, f, rule) in work {
                if let Some(update) = rule(&bars, &p, &f.plan)? {
                    updates.push((p, update));
                }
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
                    && !s.closes.contains_key(&old.id)
            }) else {
                continue;
            };
            let sign = if p.direction == "up" { 1. } else { -1. };
            if update.stop.is_finite()
                && update.stop > 0.
                && (update.stop - p.current_stop_price) * sign > 1e-8
            {
                s.positions.get_mut(&old.id).unwrap().current_stop_price = update.stop;
                changed = true;
            }
            if let Some((reason, reference)) = update.exit {
                changed |= Self::latch_exit(&mut s, &old.id, reason, reference, true);
            }
        }
        if changed {
            self.save(&mut s)?;
        }
        Ok(())
    }
}
impl ExecutionState {
    fn renew_signals(&mut self, source: SignalSource, updates: HashMap<String, i64>) {
        self.signal_checks.retain(|_, (s, _)| *s != source);
        if updates.is_empty() {
            return;
        }
        for c in self.conditions.values().filter(|c| {
            c.origin.strategy_id == self.definition.strategy_id
                && updates.contains_key(&c.origin.signal_id)
        }) {
            self.entry_symbols_ready.insert(c.symbol.clone());
        }
        self.signal_checks
            .extend(updates.into_iter().map(|(id, at)| (id, (source, at))));
    }
    pub(super) fn source_ready(
        &self,
        c: &ConditionOrder,
        strategy: Option<&Arc<dyn Strategy>>,
        now: i64,
        q: Option<&ExecutionQuote>,
    ) -> bool {
        let Some(f) = c.frozen.as_ref() else {
            return true;
        };
        let Some(strategy) = strategy else {
            return false;
        };
        let Some(check) = strategy.signal_policy().lease else {
            return true;
        };
        self.definition.strategy_id == f.definition.strategy_id
            && self
                .signal_checks
                .get(&c.origin.signal_id)
                .is_some_and(|(_, at)| check(&f.plan, *at, now, q))
    }
}
