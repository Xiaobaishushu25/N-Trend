use super::*;

impl ExecutionEngine {
    pub async fn needs_market_history(&self) -> bool {
        let s = self.state.lock().await;
        self.registry
            .strategy(&s.definition)
            .is_ok_and(|p| p.uses_history())
    }
    pub async fn on_market_history(
        &self,
        symbol: &str,
        raw: &[crate::fetch::kline::Kline],
        rollovers: Vec<crate::derive::rollover::RolloverRecord>,
    ) -> Result<()> {
        let now = self.now_utc().timestamp();
        let latest = raw
            .iter()
            .rev()
            .find(|b| super::super::candidates::parse_time(&b.datetime).is_ok_and(|t| t <= now));
        let Some(latest) = latest else {
            return Ok(());
        };
        {
            let s = self.state.lock().await;
            if !self
                .registry
                .strategy(&s.definition)
                .is_ok_and(|p| p.uses_history())
            {
                return Ok(());
            }
            if s.strategy_states
                .get(&s.definition.revision)
                .and_then(|v| v["raw_cursor"][symbol].as_str())
                .is_some_and(|t| t >= latest.datetime.as_str())
            {
                return Ok(());
            }
        }
        self.dispatch(StrategyEvent::History5m {
            symbol: symbol.into(),
            bars: raw.to_vec(),
            rollovers,
            timestamp: now,
        })
        .await
    }
    pub(super) fn portfolio_decision(
        &self,
        s: &ExecutionState,
        c: &ConditionOrder,
        now: i64,
    ) -> EntryDecision {
        let Some(f) = &c.frozen else {
            return EntryDecision::Allow;
        };
        let Ok(strategy) = self.registry.shared_strategy(&f.definition) else {
            return EntryDecision::Reject("strategy_unavailable".into());
        };
        strategy.check_portfolio(
            &f.plan,
            &EntryPortfolio {
                conditions: &s.conditions,
                positions: &s.positions,
                orders: &s.orders,
                history: &s.history,
                state: s
                    .strategy_states
                    .get(&f.definition.revision)
                    .unwrap_or(&serde_json::Value::Null),
            },
            now,
        )
    }
    fn completed_bar_condition(&self, s: &ExecutionState, c: &ConditionOrder) -> bool {
        c.frozen.as_ref().is_some_and(|f| {
            self.registry
                .strategy(&f.definition)
                .is_ok_and(|p| p.entry_constraints().complete_15m)
        }) && (matches!(
            c.state,
            ConditionState::Pending
                | ConditionState::Triggered
                | ConditionState::WaitingConfirm
                | ConditionState::Working
                | ConditionState::Unknown
                | ConditionState::PartFilled
                | ConditionState::Closing
        ) || s.positions.get(&c.id).is_some_and(|p| !p.is_closed)
            || s.orders.values().any(|o| {
                o.condition_id == c.id
                    && (!matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                        || o.filled < o.reported_filled)
            }))
    }
    pub async fn needs_completed_15m(&self) -> bool {
        let s = self.state.lock().await;
        self.registry
            .strategy(&s.definition)
            .is_ok_and(|p| p.entry_constraints().complete_15m)
            || s.conditions
                .values()
                .any(|c| self.completed_bar_condition(&s, c))
    }
    pub async fn on_completed_15m(
        &self,
        symbol: &str,
        raw: &[crate::fetch::kline::Kline],
    ) -> Result<()> {
        let start = {
            let s = self.state.lock().await;
            let mut revisions = HashMap::<String, String>::new();
            for c in s
                .conditions
                .values()
                .filter(|c| c.symbol == symbol && self.completed_bar_condition(&s, c))
            {
                let start = s
                    .positions
                    .get(&c.id)
                    .filter(|p| !p.is_closed)
                    .and_then(|p| super::super::candidates::parse_time(&p.open_ts).ok())
                    .map(super::super::candidates::label)
                    .unwrap_or_else(|| c.warning_bar_ts.clone());
                revisions
                    .entry(c.origin.strategy_version.clone())
                    .and_modify(|v| *v = v.clone().min(start.clone()))
                    .or_insert(start);
            }
            let starts = revisions
                .into_iter()
                .map(|(rev, start)| {
                    let key = format!("{rev}:{symbol}:candidate15m");
                    s.strategy_bars
                        .get(&key)
                        .map_or(start.clone(), |cursor| start.max(cursor.clone()))
                })
                .collect::<Vec<_>>();
            starts.into_iter().min()
        };
        let bars = super::super::candidates::completed_bars_from(
            raw,
            self.now_utc().timestamp(),
            start.as_deref(),
        )?;
        for b in bars {
            self.dispatch(StrategyEvent::BarClosed {
                symbol: symbol.into(),
                timeframe: "candidate15m".into(),
                timestamp: b.datetime,
                high: b.high,
                low: b.low,
                close: b.close,
            })
            .await?;
        }
        Ok(())
    }

    /// Combine persisted comparisons with live exits, including after a strategy switch.
    pub async fn collect_contract_history(
        &self,
        now: i64,
        due: &mut std::collections::BTreeSet<String>,
        five_minute: &mut std::collections::BTreeSet<String>,
    ) -> std::collections::BTreeSet<String> {
        due.extend(self.p3_shadow_history_due(now).await);
        let mut symbols = self.p3_shadow_history_symbols().await;
        symbols.extend(self.exit_history_symbols().await);
        let fast = self.target_ak_history_symbols().await;
        five_minute.extend(fast.iter().cloned());
        symbols.extend(fast);
        symbols
    }

    pub async fn dispatch_contract_history(
        &self,
        symbol: &str,
        bars: &[crate::fetch::kline::Kline],
        fast: bool,
    ) {
        // A failed comparison must never prevent dispatch to the live exit policy.
        if fast {
            if let Err(error) = self.on_target_ak_history(symbol, bars).await {
                tracing::warn!(%symbol, %error, "S1 反向 5 分钟 K 线保护处理失败");
            }
        }
        if let Err(error) = self.on_p3_shadow_history(symbol, bars).await {
            tracing::warn!(%symbol, %error, "P3影子收盘行情保存失败");
        }
        if let Err(error) = self.on_exit_history(symbol, bars).await {
            tracing::warn!(%symbol, %error, "持仓退出策略历史行情处理失败");
        }
    }

    pub async fn exit_history_symbols(&self) -> std::collections::BTreeSet<String> {
        let s = self.state.lock().await;
        s.positions
            .values()
            .filter_map(|p| {
                let frozen = s.conditions.get(&p.condition_order_id)?.frozen.as_ref()?;
                let policy = self.registry.exit(&frozen.definition.exit_policy).ok()?;
                if s.closes.contains_key(&p.id)
                    || !policy.needs_contract_history(
                        p,
                        s.strategy_states
                            .get(&frozen.definition.revision)
                            .unwrap_or(&serde_json::Value::Null),
                    )
                {
                    return None;
                }
                let exchange = s
                    .quotes
                    .get(&p.instrument_id.to_ascii_uppercase())
                    .map(|q| q.exchange_id.as_str())
                    .filter(|exchange| !exchange.is_empty())
                    .or_else(|| {
                        s.orders
                            .values()
                            .filter(|o| {
                                o.condition_id == p.condition_order_id && o.request.offset == "open"
                            })
                            .find_map(|o| {
                                o.request.exchange_id.as_deref().filter(|id| !id.is_empty())
                            })
                    })?
                    .to_ascii_uppercase();
                let contract = if exchange == "CZCE" {
                    p.instrument_id.to_ascii_uppercase()
                } else {
                    p.instrument_id.to_ascii_lowercase()
                };
                Some(format!("{exchange}.{contract}"))
            })
            .collect()
    }

    pub async fn on_exit_history(
        &self,
        symbol: &str,
        raw: &[crate::fetch::kline::Kline],
    ) -> Result<()> {
        if raw.is_empty() || !self.exit_history_symbols().await.contains(symbol) {
            return Ok(());
        }
        let received_at = self.now_utc().timestamp();
        let bars = super::super::candidates::completed_bars(raw, received_at)?;
        if bars.is_empty() {
            return Ok(());
        }
        self.dispatch(StrategyEvent::ContractBarsClosed {
            symbol: symbol.into(),
            bars,
            received_at,
        })
        .await
    }

    fn active_calendar_condition(
        &self,
        conditions_unsettled: &HashSet<String>,
        positions: &HashMap<String, ManagedPosition>,
        c: &ConditionOrder,
    ) -> bool {
        c.frozen.as_ref().is_some_and(|f| {
            self.registry
                .shared_strategy(&f.definition)
                .is_ok_and(|p| p.entry_constraints().complete_15m)
        }) && (matches!(
            c.state,
            ConditionState::Pending
                | ConditionState::Triggered
                | ConditionState::WaitingConfirm
                | ConditionState::Working
                | ConditionState::Unknown
                | ConditionState::PartFilled
                | ConditionState::Closing
        ) || positions.get(&c.id).is_some_and(|p| !p.is_closed)
            || conditions_unsettled.contains(&c.id))
    }
    pub(super) fn calendar_health_for_parts(
        &self,
        definition: &StrategyDefinition,
        conditions: &HashMap<String, ConditionOrder>,
        positions: &HashMap<String, ManagedPosition>,
        unsettled_conditions: &HashSet<String>,
        now: i64,
    ) -> Vec<serde_json::Value> {
        let mut definitions =
            std::collections::BTreeMap::from([(definition.revision.clone(), definition)]);
        for c in conditions
            .values()
            .filter(|c| self.active_calendar_condition(unsettled_conditions, positions, c))
        {
            if let Some(frozen) = &c.frozen {
                definitions.insert(frozen.definition.revision.clone(), &frozen.definition);
            }
        }
        definitions
            .values()
            .filter_map(|d| super::super::candidates::calendar_health(d, now))
            .collect()
    }
    pub(super) fn calendar_health_for_state(
        &self,
        s: &ExecutionState,
        now: i64,
    ) -> Vec<serde_json::Value> {
        let unsettled = s.unsettled_condition_ids();
        self.calendar_health_for_parts(&s.definition, &s.conditions, &s.positions, &unsettled, now)
    }
    pub async fn calendar_health(&self) -> Vec<serde_json::Value> {
        let s = self.state.lock().await;
        self.calendar_health_for_state(&s, self.now_utc().timestamp())
    }
    pub async fn strategy_diagnostics(&self) -> serde_json::Value {
        let s = self.state.lock().await;
        let calendars = self.calendar_health_for_state(&s, self.now_utc().timestamp());
        serde_json::json!({"states":s.strategy_states,"entry_decisions":s.entry_decisions,
            "symbol_slots":s.symbol_slots,"calendar_health":calendars})
    }
    pub(super) fn reject_strategy_entry<'a>(
        &self,
        s: &'a mut ExecutionState,
        id: &str,
        reason: &str,
    ) -> &'a mut serde_json::Value {
        s.abort_entry(id, reason);
        if let Some(c) = s.conditions.get_mut(id) {
            c.state = if reason == "invalidated" {
                ConditionState::Invalidated
            } else {
                ConditionState::Rejected
            };
            c.note = reason.into();
        }
        s.entry_decisions
            .entry(id.into())
            .insert_entry(serde_json::json!({
                "stage": "entry", "reason": reason, "at": self.now_utc().timestamp()
            }))
            .into_mut()
    }
    pub(super) fn reject_strategy_entry_at_price(
        &self,
        s: &mut ExecutionState,
        cond: &ConditionOrder,
        reason: &str,
        phase: EntryPriceCheckPhase,
        quote: &ExecutionQuote,
        checked_price: f64,
    ) {
        if reason != "unfilled" {
            self.reject_strategy_entry(s, &cond.id, reason);
            return;
        }

        let buy = cond.direction == "up";
        let (side, sign, book_side, book_price) = if buy {
            ("buy", 1.0, "ask", quote.ask)
        } else {
            ("sell", -1.0, "bid", quote.bid)
        };
        let price_source = match phase {
            EntryPriceCheckPhase::ProposedLimit => "limit",
            EntryPriceCheckPhase::PreSubmitQuote
                if !book_price.is_finite() || book_price <= 0.0 =>
            {
                "last"
            }
            _ => book_side,
        };
        let max_deviation = max_entry_price_deviation(cond.risk, quote.tick);
        let quote_sequence = s
            .quote_sequences
            .get(&quote.instrument_id.to_uppercase())
            .copied();
        self.reject_strategy_entry(s, &cond.id, reason)["chase_limit"] = serde_json::json!({
            "phase": phase,
            "side": side,
            "price_source": price_source,
            "checked_price": checked_price,
            "reference_price": cond.entry_price,
            "limit_price": cond.entry_price + sign * max_deviation,
            "max_deviation": max_deviation,
            "excess": sign * (checked_price - cond.entry_price) - max_deviation,
            "quote_sequence": quote_sequence,
            "quote": quote,
        });
    }
    pub(super) fn symbol_slot_blocked(s: &ExecutionState, c: &ConditionOrder) -> bool {
        let release_key = format!(
            "{}:{}",
            c.symbol.to_uppercase(),
            c.instrument_id.to_uppercase()
        );
        s.symbol_slots.get(&c.symbol).is_some_and(|id| id != &c.id)
            || s.symbol_release_after.get(&release_key).is_some_and(|seq| {
                s.quote_sequences
                    .get(&c.instrument_id.to_uppercase())
                    .copied()
                    .unwrap_or(0)
                    <= *seq
            })
            || s.positions
                .values()
                .any(|p| p.symbol == c.symbol && p.id != c.id && !p.is_closed && p.volume > 0)
            || s.orders.values().any(|o| {
                o.condition_id != c.id
                    && s.conditions
                        .get(&o.condition_id)
                        .is_some_and(|x| x.symbol == c.symbol)
                    && (!matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                        || o.filled < o.reported_filled)
            })
    }
    pub(super) fn release_symbol_slots(s: &mut ExecutionState, observed: &HashSet<String>) -> bool {
        let release = s
            .symbol_slots
            .iter()
            .filter_map(|(symbol, id)| {
                let pos_live = s
                    .positions
                    .get(id)
                    .is_some_and(|p| !p.is_closed && p.volume > 0);
                let unresolved = s.orders.values().any(|o| {
                    o.condition_id == *id
                        && (!matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                            || o.filled < o.reported_filled)
                });
                let terminal = s.entry_stopped(id)
                    || s.conditions.get(id).is_some_and(|c| {
                        matches!(
                            c.state,
                            ConditionState::Closed
                                | ConditionState::Canceled
                                | ConditionState::Expired
                                | ConditionState::Invalidated
                                | ConditionState::Rejected
                        )
                    });
                if pos_live || unresolved || !terminal {
                    return None;
                }
                let instrument = s.conditions.get(id)?.instrument_id.to_uppercase();
                Some((
                    symbol.clone(),
                    instrument.clone(),
                    s.quote_sequences.get(&instrument).copied().unwrap_or(0)
                        + u64::from(!observed.contains(&instrument)),
                ))
            })
            .collect::<Vec<_>>();
        let changed = !release.is_empty();
        for (symbol, instrument, seq) in release {
            s.symbol_slots.remove(&symbol);
            let symbol_upper = symbol.to_uppercase();
            let prefix = format!("{symbol_upper}:");
            s.symbol_release_after
                .retain(|k, _| !k.to_uppercase().starts_with(&prefix));
            s.symbol_release_after
                .insert(format!("{symbol_upper}:{instrument}"), seq);
        }
        changed
    }
    pub fn validate_saved_state(bytes: &[u8]) -> Result<()> {
        let _: ExecutionState = serde_json::from_slice(bytes)?;
        Ok(())
    }
    pub fn disable_loading(&mut self, message: String) {
        self.state.get_mut().persistence_error = Some(message);
    }
    pub fn broker_client(&self) -> BrokerClient {
        self.client.clone()
    }
    pub fn validate_config(c: &ExecutionConfig) -> Result<()> {
        anyhow::ensure!(
            c.max_risk_percent.is_finite()
                && c.max_risk_percent > 0.0
                && c.max_risk_percent <= 100.0
                && c.daily_loss_limit_r.is_finite()
                && c.daily_loss_limit_r >= 0.0
                && c.default_large_volume > 0
                && c.default_small_volume > 0
                && c.order_wait_seconds <= 3600
                && c.entry_offset_ticks <= 100
                && c.exit_offset_ticks <= 100
                && c.max_chase_ticks <= 10000
                && (1..=3600).contains(&c.entry_wait_seconds)
                && c.max_exit_slippage_ticks <= 10000,
            "执行参数无效"
        );
        Ok(())
    }
    pub async fn bind(&self, account_id: &str, instance_id: &str) -> Result<()> {
        self.state.instance.get_or_init(|| instance_id.to_owned());
        *self.identity.write().await = (account_id.into(), instance_id.into());
        let cfg = self.get_config().await;
        let mut s = self.state.lock().await;
        let definition = s.definition.clone();
        // Migration enriches old records without registering or reissuing any signal.
        for c in s.conditions.values_mut() {
            if c.origin.instance_id.is_empty() {
                c.origin = TradeOrigin {
                    account_id: account_id.into(),
                    instance_id: instance_id.into(),
                    strategy_id: N_STRATEGY.into(),
                    strategy_version: definition.revision.clone(),
                    signal_id: c
                        .event_id
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| c.id.clone()),
                };
            }
            if c.frozen.is_none() {
                c.frozen = Some(Arc::new(FrozenPlan {
                    definition: definition.clone(),
                    execution: cfg.clone(),
                    plan: EntryPlan {
                        signal_id: c.origin.signal_id.clone(),
                        symbol: c.symbol.clone(),
                        instrument_id: c.instrument_id.clone(),
                        direction: if c.direction == "up" {
                            Direction::Long
                        } else {
                            Direction::Short
                        },
                        reference_price: c.entry_price,
                        trigger: EntryTrigger::Breakout {
                            price: c.entry_price,
                        },
                        stop_price: Some(c.stop_price),
                        target_price: Some(c.target_price),
                        risk_per_unit: c.risk,
                        requested_volume: c.volume,
                        created_at: c.created_at,
                        expires_at: None,
                        reason: c.note.clone(),
                        evidence: serde_json::json!({"entry_score":c.score,"id":c.event_id,"warning_ts":c.warning_bar_ts}),
                    },
                }));
            }
        }
        let ready = s
            .conditions
            .values()
            .filter(|c| {
                c.frozen
                    .as_ref()
                    .is_some_and(|_| c.max_wait_bars == usize::MAX)
            })
            .map(|c| c.symbol.clone())
            .collect::<Vec<_>>();
        s.entry_symbols_ready.extend(ready);
        let origins = s
            .conditions
            .iter()
            .map(|(id, c)| (id.clone(), c.origin.clone()))
            .collect::<HashMap<_, _>>();
        for p in s.positions.values_mut() {
            if let Some(o) = origins.get(&p.condition_order_id) {
                p.origin = o.clone();
            }
        }
        for p in &mut s.history {
            if let Some(o) = origins.get(&p.condition_order_id) {
                p.origin = o.clone();
            }
        }
        let order_origin_updates: Vec<_> = s
            .orders
            .iter()
            .filter_map(|(reference, order)| {
                let origin = origins.get(&order.condition_id)?;
                (origin != &order.origin).then(|| (reference.clone(), origin))
            })
            .collect();
        for (reference, origin) in order_origin_updates {
            s.orders.get_mut(&reference).unwrap().origin = origin.clone();
        }
        self.save(&mut s)
    }
    pub async fn market_subscriptions(&self) -> Vec<MarketSubscription> {
        let s = self.state.lock().await;
        Self::market_subscriptions_locked(&self.registry, &s)
    }

    pub(super) fn market_subscriptions_locked(registry: &StrategyRegistry, s: &ExecutionState) -> Vec<MarketSubscription> {
        let mut definitions =
            HashMap::from([(s.definition.revision.clone(), s.definition.clone())]);
        for c in s
            .conditions
            .values()
            .filter(|c| {
                Self::condition_wants_quotes(registry, c, s.authorized_entries.contains(&c.id))
                    || s.positions.get(&c.id).is_some_and(|p| !p.is_closed)
            })
        {
            if let Some(f) = &c.frozen {
                definitions.insert(f.definition.revision.clone(), f.definition.clone());
            }
        }
        definitions
            .values()
            .filter_map(|d| registry.strategy(d).ok())
            .flat_map(|strategy| strategy.subscriptions())
            .collect()
    }
    pub async fn definition(&self) -> StrategyDefinition {
        self.state.lock().await.definition.clone()
    }
    pub async fn set_definition(&self, d: StrategyDefinition) -> Result<()> {
        self.configure_strategy(d, self.get_config().await).await
    }
    pub async fn configure_strategy(
        &self,
        d: StrategyDefinition,
        cfg: ExecutionConfig,
    ) -> Result<()> {
        self.configure_strategy_with_note(d, cfg, None).await
    }

    pub async fn configure_strategy_with_note(
        &self,
        d: StrategyDefinition,
        cfg: ExecutionConfig,
        note: Option<String>,
    ) -> Result<()> {
        self.commit_configuration(d, cfg, note, None, false).await
    }

    /// All admin entry points use the same transition under the execution lock.
    pub async fn configure_account(
        &self,
        d: StrategyDefinition,
        cfg: ExecutionConfig,
        note: Option<String>,
        expected: Option<&str>,
    ) -> Result<()> {
        self.commit_configuration(d, cfg, note, expected, true)
            .await
    }

    async fn commit_configuration(
        &self,
        mut d: StrategyDefinition,
        cfg: ExecutionConfig,
        note: Option<String>,
        expected: Option<&str>,
        account_change: bool,
    ) -> Result<()> {
        use super::execution_versions::{RevisionIdentity, SavedRevision};

        self.registry.validate(&d)?;
        Self::validate_config(&cfg)?;
        let note = note
            .map(|note| note.trim().to_owned())
            .filter(|note| !note.is_empty());
        anyhow::ensure!(
            note.as_ref().is_none_or(|note| note.chars().count() <= 240),
            "策略变更备注最多240字"
        );
        let constraints = self.registry.strategy(&d)?.entry_constraints();
        if let Some(wait) = constraints.cancel_retry_seconds {
            anyhow::ensure!(
                cfg.order_wait_seconds == wait,
                "策略撤单重试间隔必须为{wait}秒"
            );
        }
        if constraints.terminal_rejections {
            anyhow::ensure!(
                cfg.min_entry_risk_ticks == 10,
                "候选策略最小入场风险必须为10 tick"
            );
        }
        let mut current = self.config.write().await;
        let mut s = self.state.lock().await;
        anyhow::ensure!(
            expected.is_none_or(|r| r == s.definition.revision),
            "策略已被其他窗口修改，请刷新后重新配置"
        );
        let switching = d.strategy_id != s.definition.strategy_id;
        if switching && account_change {
            anyhow::ensure!(s.paused, "切换策略前请先暂停该账户");
            anyhow::ensure!(
                !Self::unfinished_locked(&s)
                    && s.broker_positions.iter().all(|p| p.position == 0)
                    && s.unresolved_open_observed_at.is_empty()
                    && s.closes.is_empty()
                    && !s.conditions.values().any(|c| Self::condition_wants_quotes(
                        &self.registry,
                        c,
                        s.authorized_entries.contains(&c.id)
                    )),
                "仍有条件单、委托、持仓或未核对成交，请处理完毕再切换策略"
            );
        }
        d.revision.clone_from(&s.definition.revision);
        if d == s.definition
            && s.active_config.as_ref() == Some(&cfg)
            && s.strategy_error.is_none()
            && s.persistence_error.is_none()
        {
            return Ok(());
        }
        d.revision = uuid::Uuid::new_v4().to_string();
        let mut next = s.clone();
        let had_previous = (account_change && switching)
            || s.active_config.is_some()
            || !s.conditions.is_empty()
            || !s.history.is_empty();
        if had_previous && next.strategy_revisions.is_empty() {
            next.strategy_revisions.push(SavedRevision {
                definition: s.definition.clone(),
                execution: current.clone(),
                effective_at: None,
                previous: None,
                note: None,
            });
        }
        next.strategy_revisions.push(SavedRevision {
            definition: d.clone(),
            execution: cfg.clone(),
            effective_at: Some(self.now_utc().timestamp()),
            previous: had_previous.then(|| RevisionIdentity::from(&s.definition)),
            note,
        });
        if switching {
            next.entry_symbols_ready.clear();
            next.signal_checks.clear();
        }
        next.definition = d;
        next.active_config = Some(cfg.clone());
        next.strategy_error = None;
        // The state file is authoritative. A failed mirror write cannot activate a new version.
        if let Some(path) = &self.config_path {
            atomic_json(path, &cfg)?;
        }
        if let Err(e) = self.save(&mut next) {
            s.persistence_error = next.persistence_error;
            return Err(e);
        }
        *s = next;
        *current = cfg;
        Ok(())
    }
    pub async fn quote_gaps_between(&self, from: i64, to: i64) -> usize {
        self.state
            .lock()
            .await
            .quote_gaps
            .iter()
            .filter(|t| **t >= from && **t <= to)
            .count()
    }
    pub async fn paused(&self) -> bool {
        self.state.lock().await.paused
    }
    pub async fn pause(&self, paused: bool) -> Result<()> {
        let mut s = self.state.lock().await;
        s.paused = paused;
        if paused {
            s.signal_checks.clear();
        }
        // Pause also prevents a working entry order from adding exposure.
        if paused {
            let ids = s.active_entry_condition_ids();
            for id in ids {
                s.abort_entry(&id, "paused");
            }
        }
        self.save(&mut s)
    }
    pub async fn flatten_positions(&self) -> Result<Vec<String>> {
        let mut s = self.state.lock().await;
        let positions = s
            .positions
            .values()
            .filter(|p| !p.is_closed && p.volume > 0)
            .cloned()
            .collect::<Vec<_>>();
        let ids = s.conditions.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            s.abort_entry(&id, "flatten_all");
        }
        for c in s.conditions.values_mut().filter(|c| {
            matches!(
                c.state,
                ConditionState::Pending
                    | ConditionState::WaitingConfirm
                    | ConditionState::Triggered
            )
        }) {
            c.state = ConditionState::Canceled;
            c.note = "紧急平仓已取消后续入场".into();
        }
        let position_ids = positions.iter().map(|p| p.id.clone()).collect();
        for p in positions {
            let actual: i32 = s
                .broker_positions
                .iter()
                .filter(|bp| {
                    bp.instrument_id.eq_ignore_ascii_case(&p.instrument_id)
                        && bp.direction == if p.direction == "up" { "buy" } else { "sell" }
                })
                .map(|bp| bp.position)
                .sum();

            if actual <= 0 {
                let mult = self.client.multiplier(&p.instrument_id);
                let exit_price = s
                    .quotes
                    .get(&p.instrument_id.to_uppercase())
                    .or_else(|| s.quotes.get(&p.symbol))
                    .map(|q| q.last)
                    .unwrap_or(p.fill_price);
                let points =
                    (exit_price - p.fill_price) * if p.direction == "up" { 1.0 } else { -1.0 };
                let pnl_amount = points * mult * p.volume as f64;
                let r = points / p.risk.max(1e-9);
                let cond = s.conditions.get(&p.id).cloned();
                let key = format!(
                    "manual_flatten:{}:{}",
                    p.id,
                    chrono::Utc::now().timestamp_millis()
                );
                let rec = TradeRecord {
                    origin: p.origin.clone(),
                    signal_evidence: None,
                    id: key,
                    condition_order_id: p.id.clone(),
                    symbol: p.symbol.clone(),
                    instrument_id: p.instrument_id.clone(),
                    direction: p.direction.clone(),
                    tier: p.tier,
                    volume: p.volume,
                    fill_price: p.fill_price,
                    exit_price,
                    risk: p.risk,
                    initial_stop_price: p.initial_stop_price,
                    target_price: p.target_price,
                    open_ts: p.open_ts.clone(),
                    exit_ts: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    exit_reason: "manual".into(),
                    realized_pnl_pts: points,
                    realized_pnl_amount: pnl_amount,
                    r_multiple: r,
                    max_mfe_r: p.max_mfe_r,
                    max_mae_r: p.max_mae_r,
                    bars_held: p.bars_held,
                    event_id: cond.as_ref().and_then(|c| c.event_id).or(p.event_id),
                    planned_entry_price: cond
                        .as_ref()
                        .map(|c| c.entry_price)
                        .or(p.planned_entry_price),
                    score: cond.as_ref().map(|c| c.score).or(p.score),
                    warning_bar_ts: cond
                        .as_ref()
                        .map(|c| c.warning_bar_ts.clone())
                        .or_else(|| p.warning_bar_ts.clone()),
                    trigger_ts: cond
                        .as_ref()
                        .and_then(|c| c.trigger_ts.clone())
                        .or_else(|| p.trigger_ts.clone()),
                    order_insert_ts: p.order_insert_ts.clone(),
                    user_note: Some("一键平仓（按柜台零持仓核销）".into()),
                    is_manual: true,
                    execution_assessment: Some(p.assessment_for_close(
                        ExecutionClass::ManualIntervention,
                        chrono::Utc::now().timestamp(),
                    )),
                };
                if let Some(pos) = s.positions.get_mut(&p.id) {
                    pos.volume = 0;
                    pos.is_closed = true;
                    pos.exit_price = Some(exit_price);
                    pos.exit_reason = Some("manual".into());
                }
                if let Some(c) = s.conditions.get_mut(&p.id) {
                    c.state = ConditionState::Closed;
                    c.note = "一键平仓已完成".into();
                }
                s.history.push(rec);
            } else {
                Self::latch_exit(&mut s, &p.id, "manual", p.fill_price, true);
            }
        }
        s.rebuild_indices();
        s.error = None;
        self.save(&mut s)?;
        Ok(position_ids)
    }

    pub async fn close_managed_position(
        &self,
        position_id: &str,
        volume: Option<i32>,
        reason: Option<String>,
        note: Option<String>,
    ) -> Result<bool> {
        let mut s = self.state.lock().await;
        let Some(p) = s
            .positions
            .get(position_id)
            .cloned()
            .filter(|p| !p.is_closed && p.volume > 0)
        else {
            return Ok(false);
        };
        let close_qty = volume.unwrap_or(p.volume).min(p.volume);
        if close_qty <= 0 {
            return Ok(false);
        }

        let actual: i32 = s
            .broker_positions
            .iter()
            .filter(|bp| {
                bp.instrument_id.eq_ignore_ascii_case(&p.instrument_id)
                    && bp.direction == if p.direction == "up" { "buy" } else { "sell" }
            })
            .map(|bp| bp.position)
            .sum();

        let final_reason = reason.unwrap_or_else(|| "manual".into());

        if actual <= 0 {
            // Broker position is 0: reconcile directly
            let mult = self.client.multiplier(&p.instrument_id);
            let exit_price = s
                .quotes
                .get(&p.instrument_id.to_uppercase())
                .or_else(|| s.quotes.get(&p.symbol))
                .map(|q| q.last)
                .unwrap_or(p.fill_price);
            let points = (exit_price - p.fill_price) * if p.direction == "up" { 1.0 } else { -1.0 };
            let pnl_amount = points * mult * close_qty as f64;
            let r = points / p.risk.max(1e-9);
            let cond = s.conditions.get(&p.id).cloned();
            let key = format!(
                "manual_close:{}:{}",
                p.id,
                chrono::Utc::now().timestamp_millis()
            );
            let rec = TradeRecord {
                origin: p.origin.clone(),
                signal_evidence: None,
                id: key,
                condition_order_id: p.id.clone(),
                symbol: p.symbol.clone(),
                instrument_id: p.instrument_id.clone(),
                direction: p.direction.clone(),
                tier: p.tier,
                volume: close_qty,
                fill_price: p.fill_price,
                exit_price,
                risk: p.risk,
                initial_stop_price: p.initial_stop_price,
                target_price: p.target_price,
                open_ts: p.open_ts.clone(),
                exit_ts: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                exit_reason: final_reason.clone(),
                realized_pnl_pts: points,
                realized_pnl_amount: pnl_amount,
                r_multiple: r,
                max_mfe_r: p.max_mfe_r,
                max_mae_r: p.max_mae_r,
                bars_held: p.bars_held,
                event_id: cond.as_ref().and_then(|c| c.event_id).or(p.event_id),
                planned_entry_price: cond
                    .as_ref()
                    .map(|c| c.entry_price)
                    .or(p.planned_entry_price),
                score: cond.as_ref().map(|c| c.score).or(p.score),
                warning_bar_ts: cond
                    .as_ref()
                    .map(|c| c.warning_bar_ts.clone())
                    .or_else(|| p.warning_bar_ts.clone()),
                trigger_ts: cond
                    .as_ref()
                    .and_then(|c| c.trigger_ts.clone())
                    .or_else(|| p.trigger_ts.clone()),
                order_insert_ts: p.order_insert_ts.clone(),
                user_note: note,
                is_manual: true,
                execution_assessment: Some(p.assessment_for_close(
                    ExecutionClass::ManualIntervention,
                    chrono::Utc::now().timestamp(),
                )),
            };
            let mut is_fully_closed = false;
            if let Some(pos) = s.positions.get_mut(position_id) {
                pos.volume -= close_qty;
                pos.is_closed = pos.volume == 0;
                pos.exit_price = Some(exit_price);
                pos.exit_reason = Some(final_reason);
                is_fully_closed = pos.is_closed;
            }
            if is_fully_closed {
                if let Some(c) = s.conditions.get_mut(position_id) {
                    c.state = ConditionState::Closed;
                    c.note = "手动平仓已完成".into();
                }
            }
            s.p3_runner.record_intervention(&rec);
            s.history.push(rec);
            s.rebuild_indices();
            s.error = None;
        } else {
            Self::latch_exit_with_note(
                &mut s,
                position_id,
                &final_reason,
                p.fill_price,
                Some(close_qty),
                note,
            );
        }
        self.save(&mut s)?;
        Ok(true)
    }

    pub async fn sync_broker_positions(&self) -> Result<usize> {
        let mut s = self.state.lock().await;
        let mut reconciled = 0;
        let unclosed_ids: Vec<String> = s
            .positions
            .iter()
            .filter(|(_, p)| !p.is_closed && p.volume > 0)
            .map(|(id, _)| id.clone())
            .collect();

        for id in unclosed_ids {
            let p = s.positions[&id].clone();
            let actual: i32 = s
                .broker_positions
                .iter()
                .filter(|bp| {
                    bp.instrument_id.eq_ignore_ascii_case(&p.instrument_id)
                        && bp.direction == if p.direction == "up" { "buy" } else { "sell" }
                })
                .map(|bp| bp.position)
                .sum();

            if actual < p.volume {
                let diff = p.volume - actual;
                let mult = self.client.multiplier(&p.instrument_id);
                let exit_price = s
                    .quotes
                    .get(&p.instrument_id.to_uppercase())
                    .or_else(|| s.quotes.get(&p.symbol))
                    .map(|q| q.last)
                    .unwrap_or(p.fill_price);
                let points =
                    (exit_price - p.fill_price) * if p.direction == "up" { 1.0 } else { -1.0 };
                let pnl_amount = points * mult * diff as f64;
                let r = points / p.risk.max(1e-9);
                let cond = s.conditions.get(&p.id).cloned();
                let key = format!(
                    "sync_broker:{}:{}",
                    p.id,
                    chrono::Utc::now().timestamp_millis()
                );
                let rec = TradeRecord {
                    origin: p.origin.clone(),
                    signal_evidence: None,
                    id: key,
                    condition_order_id: p.id.clone(),
                    symbol: p.symbol.clone(),
                    instrument_id: p.instrument_id.clone(),
                    direction: p.direction.clone(),
                    tier: p.tier,
                    volume: diff,
                    fill_price: p.fill_price,
                    exit_price,
                    risk: p.risk,
                    initial_stop_price: p.initial_stop_price,
                    target_price: p.target_price,
                    open_ts: p.open_ts.clone(),
                    exit_ts: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    exit_reason: "external_manual".into(),
                    realized_pnl_pts: points,
                    realized_pnl_amount: pnl_amount,
                    r_multiple: r,
                    max_mfe_r: p.max_mfe_r,
                    max_mae_r: p.max_mae_r,
                    bars_held: p.bars_held,
                    event_id: cond.as_ref().and_then(|c| c.event_id).or(p.event_id),
                    planned_entry_price: cond
                        .as_ref()
                        .map(|c| c.entry_price)
                        .or(p.planned_entry_price),
                    score: cond.as_ref().map(|c| c.score).or(p.score),
                    warning_bar_ts: cond
                        .as_ref()
                        .map(|c| c.warning_bar_ts.clone())
                        .or_else(|| p.warning_bar_ts.clone()),
                    trigger_ts: cond
                        .as_ref()
                        .and_then(|c| c.trigger_ts.clone())
                        .or_else(|| p.trigger_ts.clone()),
                    order_insert_ts: p.order_insert_ts.clone(),
                    user_note: Some("按柜台真实持仓核销".into()),
                    is_manual: true,
                    execution_assessment: Some(p.assessment_for_close(
                        ExecutionClass::BrokerReconciliation,
                        chrono::Utc::now().timestamp(),
                    )),
                };
                if let Some(pos) = s.positions.get_mut(&id) {
                    pos.volume = actual;
                    pos.is_closed = actual == 0;
                    pos.exit_price = Some(exit_price);
                    pos.exit_reason = Some("external_manual".into());
                }
                if let Some(c) = s.conditions.get_mut(&id) {
                    if actual == 0 {
                        c.state = ConditionState::Closed;
                        c.note = "按柜台真实持仓核销完成".into();
                    }
                }
                s.p3_runner.record_intervention(&rec);
                s.history.push(rec);
                reconciled += 1;
            }
        }

        // Reverse reconciliation: broker holds positions that the strategy mistakenly marked closed (e.g. false external_manual)
        let broker_positions = s.broker_positions.clone();
        for bp in &broker_positions {
            if bp.position <= 0 {
                continue;
            }
            let expected_direction = if bp.direction == "buy" { "up" } else { "down" };
            let managed_volume: i32 = s
                .positions
                .values()
                .filter(|p| {
                    !p.is_closed
                        && p.volume > 0
                        && p.instrument_id.eq_ignore_ascii_case(&bp.instrument_id)
                        && p.direction == expected_direction
                })
                .map(|p| p.volume)
                .sum();
            if bp.position > managed_volume {
                let diff = bp.position - managed_volume;
                let candidate_id = s
                    .positions
                    .iter()
                    .filter(|(_, p)| {
                        p.is_closed
                            && p.instrument_id.eq_ignore_ascii_case(&bp.instrument_id)
                            && p.direction == expected_direction
                            && p.exit_reason.as_deref() == Some("external_manual")
                    })
                    .max_by_key(|(_, p)| p.open_ts.clone())
                    .map(|(id, _)| id.clone());

                if let Some(revive_id) = candidate_id {
                    let pos = s.positions.get_mut(&revive_id).unwrap();
                    pos.volume = diff;
                    pos.is_closed = false;
                    pos.exit_price = None;
                    pos.exit_reason = None;
                    pos.realized_pnl_pts = None;
                    pos.r_multiple = None;
                    if let Some(cond) = s.conditions.get_mut(&revive_id) {
                        cond.state = ConditionState::Filled;
                        cond.note = format!("按柜台真实持仓恢复托管 ({}手)", diff);
                    }
                    s.history.retain(|t| {
                        !(t.condition_order_id == revive_id && t.exit_reason == "external_manual")
                    });
                    s.p3_runner.remove_reconciled_interventions(&revive_id);
                    reconciled += 1;
                    tracing::info!(instrument_id = %bp.instrument_id, revive_id = %revive_id, "按柜台真实持仓恢复被误平的持仓");
                }
            }
        }
        s.rebuild_indices();
        s.error = None;
        self.save(&mut s)?;
        Ok(reconciled)
    }

    pub async fn update_trade_record(
        &self,
        trade_id: &str,
        user_note: Option<String>,
        exit_reason: Option<String>,
    ) -> Result<bool> {
        let mut s = self.state.lock().await;
        if let Some(r) = s.history.iter_mut().find(|r| r.id == trade_id) {
            if let Some(note) = user_note {
                r.user_note = Some(note);
            }
            if let Some(reason) = exit_reason {
                r.exit_reason = reason;
            }
            self.save(&mut s)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn create_execution_incident(
        &self,
        title: String,
        started_at: i64,
        ended_at: i64,
        note: Option<String>,
        order_refs: Vec<String>,
        position_ids: Vec<String>,
        trade_ids: Vec<String>,
    ) -> Result<ExecutionIncident> {
        let title = title.trim().to_owned();
        anyhow::ensure!(!title.is_empty(), "事故标题不能为空");
        anyhow::ensure!(started_at <= ended_at, "事故结束时间不能早于开始时间");

        let mut s = self.state.lock().await;
        let existing = s
            .execution_incidents
            .iter()
            .find(|incident| {
                incident.title == title
                    && incident.started_at == started_at
                    && incident.ended_at == ended_at
                    && incident.note == note
            })
            .cloned();
        let now = chrono::Utc::now().timestamp();
        let incident = existing.clone().unwrap_or_else(|| ExecutionIncident {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            started_at,
            ended_at,
            note: note.clone(),
            created_at: now,
            created_by: AssessmentActor::Operator,
        });

        for reference in &order_refs {
            let order = s
                .orders
                .get(reference)
                .ok_or_else(|| anyhow::anyhow!("执行委托不存在: {reference}"))?;
            anyhow::ensure!(
                order
                    .execution_assessment
                    .as_ref()
                    .and_then(|assessment| assessment.incident_id.as_deref())
                    .is_none_or(|id| id == incident.id),
                "执行委托已关联其他事故: {reference}"
            );
        }
        for id in &position_ids {
            let position = s
                .positions
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("托管持仓不存在: {id}"))?;
            anyhow::ensure!(
                position
                    .execution_assessment
                    .as_ref()
                    .and_then(|assessment| assessment.incident_id.as_deref())
                    .is_none_or(|value| value == incident.id),
                "托管持仓已关联其他事故: {id}"
            );
        }
        for id in &trade_ids {
            let trade = s
                .history
                .iter()
                .find(|trade| trade.id == *id)
                .ok_or_else(|| anyhow::anyhow!("平仓成交不存在: {id}"))?;
            anyhow::ensure!(
                trade
                    .execution_assessment
                    .as_ref()
                    .and_then(|assessment| assessment.incident_id.as_deref())
                    .is_none_or(|value| value == incident.id),
                "平仓成交已关联其他事故: {id}"
            );
        }

        let incident_assessment = || ExecutionAssessment {
            execution_class: ExecutionClass::InfrastructureIncident,
            evaluation_status: EvaluationStatus::Excluded,
            incident_id: Some(incident.id.clone()),
            note: note.clone(),
            classified_at: now,
            classified_by: AssessmentActor::Operator,
        };
        let mut audit = Vec::new();
        for reference in order_refs {
            let order = s.orders.get_mut(&reference).unwrap();
            let before = order.execution_assessment.clone();
            let after = incident_assessment();
            if !before
                .as_ref()
                .is_some_and(|assessment| assessment.same_decision(&after))
            {
                order.execution_assessment = Some(after.clone());
                audit.push(ExecutionAssessmentAudit {
                    target_kind: AssessmentTargetKind::Order,
                    target_id: reference,
                    before,
                    after,
                    changed_at: now,
                    changed_by: AssessmentActor::Operator,
                });
            }
        }
        for id in position_ids {
            let position = s.positions.get_mut(&id).unwrap();
            let before = position.execution_assessment.clone();
            let after = incident_assessment();
            if !before
                .as_ref()
                .is_some_and(|assessment| assessment.same_decision(&after))
            {
                position.execution_assessment = Some(after.clone());
                audit.push(ExecutionAssessmentAudit {
                    target_kind: AssessmentTargetKind::Position,
                    target_id: id,
                    before,
                    after,
                    changed_at: now,
                    changed_by: AssessmentActor::Operator,
                });
            }
        }
        for id in trade_ids {
            let trade = s.history.iter_mut().find(|trade| trade.id == id).unwrap();
            let before = trade.execution_assessment.clone();
            let after = incident_assessment();
            if !before
                .as_ref()
                .is_some_and(|assessment| assessment.same_decision(&after))
            {
                trade.execution_assessment = Some(after.clone());
                audit.push(ExecutionAssessmentAudit {
                    target_kind: AssessmentTargetKind::Trade,
                    target_id: id,
                    before,
                    after,
                    changed_at: now,
                    changed_by: AssessmentActor::Operator,
                });
            }
        }
        if existing.is_none() {
            s.execution_incidents.push(incident.clone());
        }
        s.execution_assessment_audit.extend(audit);
        self.save(&mut s)?;
        Ok(incident)
    }

    pub async fn update_execution_assessment(
        &self,
        target_kind: AssessmentTargetKind,
        target_id: String,
        execution_class: ExecutionClass,
        evaluation_status: EvaluationStatus,
        incident_id: Option<String>,
        note: Option<String>,
    ) -> Result<bool> {
        anyhow::ensure!(
            (execution_class == ExecutionClass::InfrastructureIncident) == incident_id.is_some(),
            "基础设施事故必须关联事故记录，其他分类不能携带事故编号"
        );
        let mut s = self.state.lock().await;
        if let Some(id) = incident_id.as_deref() {
            anyhow::ensure!(
                s.execution_incidents
                    .iter()
                    .any(|incident| incident.id == id),
                "事故记录不存在: {id}"
            );
        }
        let now = chrono::Utc::now().timestamp();
        let after = ExecutionAssessment {
            execution_class,
            evaluation_status,
            incident_id,
            note,
            classified_at: now,
            classified_by: AssessmentActor::Operator,
        };
        let before = match target_kind {
            AssessmentTargetKind::Order => s
                .orders
                .get(&target_id)
                .ok_or_else(|| anyhow::anyhow!("执行委托不存在: {target_id}"))?
                .execution_assessment
                .clone(),
            AssessmentTargetKind::Position => s
                .positions
                .get(&target_id)
                .ok_or_else(|| anyhow::anyhow!("托管持仓不存在: {target_id}"))?
                .execution_assessment
                .clone(),
            AssessmentTargetKind::Trade => s
                .history
                .iter()
                .find(|trade| trade.id == target_id)
                .ok_or_else(|| anyhow::anyhow!("平仓成交不存在: {target_id}"))?
                .execution_assessment
                .clone(),
        };
        if before
            .as_ref()
            .is_some_and(|assessment| assessment.same_decision(&after))
        {
            return Ok(false);
        }
        match target_kind {
            AssessmentTargetKind::Order => {
                s.orders.get_mut(&target_id).unwrap().execution_assessment = Some(after.clone())
            }
            AssessmentTargetKind::Position => {
                s.positions
                    .get_mut(&target_id)
                    .unwrap()
                    .execution_assessment = Some(after.clone())
            }
            AssessmentTargetKind::Trade => {
                s.history
                    .iter_mut()
                    .find(|trade| trade.id == target_id)
                    .unwrap()
                    .execution_assessment = Some(after.clone())
            }
        }
        s.execution_assessment_audit.push(ExecutionAssessmentAudit {
            target_kind,
            target_id,
            before,
            after,
            changed_at: now,
            changed_by: AssessmentActor::Operator,
        });
        self.save(&mut s)?;
        Ok(true)
    }
    pub async fn has_unfinished(&self) -> bool {
        let s = self.state.lock().await;
        Self::unfinished_locked(&s)
    }
    fn unfinished_locked(s: &ExecutionState) -> bool {
        s.positions.values().any(|p| !p.is_closed && p.volume > 0)
            || s.orders.values().any(|o| {
                !matches!(o.phase, OrderPhase::Terminal | OrderPhase::Rejected)
                    || o.filled < o.reported_filled
            })
            || s.conditions.values().any(|c| {
                matches!(
                    c.state,
                    ConditionState::Pending
                        | ConditionState::WaitingConfirm
                        | ConditionState::Triggered
                        | ConditionState::Unknown
                        | ConditionState::Working
                        | ConditionState::PartFilled
                        | ConditionState::Closing
                )
            })
    }
    /// None means a normally rejected zero-size signal, recorded without an order.
    pub async fn register_plan(
        &self,
        plan: EntryPlan,
        definition: StrategyDefinition,
        cfg: ExecutionConfig,
    ) -> Result<Option<String>> {
        let identity = self.identity.read().await.clone();
        let mut guard = self.state.lock().await;
        let mut next = guard.clone();
        anyhow::ensure!(
            self.registry
                .shared_strategy(&definition)?
                .signal_policy()
                .lease
                .is_none()
                && self
                    .registry
                    .shared_strategy(&guard.definition)?
                    .signal_policy()
                    .lease
                    .is_none(),
            "此策略需要已核对的信号窗口"
        );
        let id = self.insert_plan(&mut next, plan, definition, cfg, identity)?;
        self.commit_state(&mut guard, next)?;
        Ok(id)
    }
    pub(super) fn commit_state(
        &self,
        current: &mut ExecutionState,
        mut next: ExecutionState,
    ) -> Result<()> {
        if let Err(e) = self.save(&mut next) {
            current.persistence_error = next.persistence_error;
            return Err(e);
        }
        *current = next;
        Ok(())
    }
    pub(super) fn insert_plan(
        &self,
        s: &mut ExecutionState,
        plan: EntryPlan,
        definition: StrategyDefinition,
        cfg: ExecutionConfig,
        identity: (String, String),
    ) -> Result<Option<String>> {
        self.registry.validate(&definition)?;
        Self::validate_config(&cfg)?;
        let constraints = self.registry.strategy(&definition)?.entry_constraints();
        if let Some(wait) = constraints.cancel_retry_seconds {
            anyhow::ensure!(
                cfg.order_wait_seconds == wait,
                "策略撤单重试间隔必须为{wait}秒"
            );
        }
        if constraints.terminal_rejections {
            anyhow::ensure!(
                cfg.min_entry_risk_ticks == 10,
                "候选策略最小入场风险固定为10 tick"
            );
        }
        anyhow::ensure!(
            !plan.signal_id.is_empty()
                && !plan.symbol.is_empty()
                && is_actual_futures_contract(&plan.instrument_id),
            "信号编号、品种或实际合约无效"
        );
        anyhow::ensure!(
            plan.reference_price.is_finite()
                && plan.reference_price > 0.0
                && plan.risk_per_unit.is_finite()
                && plan.risk_per_unit > 0.0,
            "价格或风险单位无效"
        );
        let sign = if plan.direction == Direction::Long {
            1.0
        } else {
            -1.0
        };
        anyhow::ensure!(
            plan.stop_price.is_none_or(|p| p.is_finite()
                && p > 0.0
                && (plan.reference_price - p) * sign > 0.0),
            "止损方向无效"
        );
        anyhow::ensure!(
            plan.target_price.is_none_or(|p| p.is_finite() && p > 0.0),
            "目标价格无效"
        );
        anyhow::ensure!(
            matches!(plan.trigger, EntryTrigger::Immediate)
                || matches!(plan.trigger,EntryTrigger::Breakout{price} if price.is_finite()&&price>0.0&&(price-plan.reference_price).abs()<1e-6),
            "突破价格必须等于入场参考价"
        );
        anyhow::ensure!(
            plan.created_at <= self.now_utc().timestamp() + 5
                && plan
                    .expires_at
                    .is_none_or(|t| t >= self.now_utc().timestamp()),
            "信号时间无效或已过期"
        );
        if let Some(c) = s.conditions.values().find(|c| {
            c.origin.strategy_id == definition.strategy_id && c.origin.signal_id == plan.signal_id
        }) {
            return Ok(Some(c.id.clone()));
        }
        let rejection_key = format!("signal:{}:{}", definition.strategy_id, plan.signal_id);
        if s.entry_decisions.contains_key(&rejection_key) {
            return Ok(None);
        }
        let volume = self.registry.sizing(&definition.sizing_policy)?.volume(
            &plan,
            &cfg,
            &definition.parameters,
        )?;
        anyhow::ensure!(volume >= 0, "仓位模块不能返回负手数");
        if volume == 0 {
            s.entry_decisions.insert(
                rejection_key,
                serde_json::json!({
                    "stage":"sizing", "reason":"zero_volume", "at":self.now_utc().timestamp(),
                    "signal_id":plan.signal_id, "strategy_id":definition.strategy_id,
                    "version":definition.revision, "plan":plan
                }),
            );
            return Ok(None);
        }
        let (account_id, instance_id) = identity;
        anyhow::ensure!(!s.paused, "实例已暂停新入场");
        let id = uuid::Uuid::new_v4().to_string();
        let score = plan.evidence["entry_score"].as_f64().unwrap_or(0.0);
        let policy = self.registry.shared_strategy(&definition)?.signal_policy();
        let expiry = policy.max_wait_bars;
        let tier = match policy.order_tier {
            Some(assign) => assign(score, volume)?,
            None => PositionTier::Small,
        };
        let c = ConditionOrder {
            origin: TradeOrigin {
                account_id,
                instance_id,
                strategy_id: definition.strategy_id.clone(),
                strategy_version: definition.revision.clone(),
                signal_id: plan.signal_id.clone(),
            },
            frozen: Some(Arc::new(FrozenPlan {
                definition,
                execution: cfg.clone(),
                plan: plan.clone(),
            })),
            id: id.clone(),
            event_id: plan.evidence["id"].as_i64(),
            symbol: plan.symbol.clone(),
            instrument_id: plan.instrument_id.clone(),
            direction: if sign > 0.0 { "up" } else { "down" }.into(),
            tier,
            entry_price: plan.reference_price,
            stop_price: plan.stop_price.unwrap_or(0.0),
            target_price: plan.target_price.unwrap_or(0.0),
            risk: plan.risk_per_unit,
            score,
            volume,
            warning_bar_ts: plan.evidence["warning_ts"].as_str().unwrap_or("").into(),
            trigger_ts: None,
            bars_waited: 0,
            max_wait_bars: expiry.unwrap_or(usize::MAX),
            state: ConditionState::Pending,
            created_at: plan.created_at,
            note: plan.reason.clone(),
        };
        if policy.compare_pattern {
            s.comparison.register(&c, &cfg, c.created_at);
            let evidence = plan
                .evidence
                .get("source_evidence")
                .filter(|v| !v.is_null())
                .unwrap_or(&plan.evidence);
            s.comparison.attach_evidence(&id, evidence.clone());
        }
        if expiry.is_none() {
            s.entry_symbols_ready.insert(plan.symbol.clone());
        }
        s.conditions.insert(id.clone(), c);
        Ok(Some(id))
    }
    pub async fn dispatch(&self, event: StrategyEvent) -> Result<()> {
        self.dispatch_observation(event, true).await
    }
    /// Pure quote observations commit at batch end under drive_lock. Intents,
    /// errors and every standalone event retain immediate durable commits.
    pub(super) async fn dispatch_observation(
        &self,
        event: StrategyEvent,
        persist: bool,
    ) -> Result<()> {
        let fallback = self.get_config().await;
        let identity = self.identity.read().await.clone();
        let mut guard = self.state.lock().await;
        self.dispatch_observation_locked(&mut guard, &event, &fallback, &identity, persist)
    }

    pub(super) fn handles_execution_update(
        &self,
        guard: &ExecutionState,
        fallback: &ExecutionConfig,
    ) -> bool {
        let active = &guard.definition;
        let config = guard.active_config.as_ref().unwrap_or(fallback);
        let mut definitions = vec![active];
        let unsettled_conditions = guard.unsettled_condition_ids();
        for c in guard.conditions.values().filter(|c| {
            matches!(
                c.state,
                ConditionState::Pending
                    | ConditionState::WaitingConfirm
                    | ConditionState::Triggered
                    | ConditionState::Unknown
                    | ConditionState::Working
                    | ConditionState::PartFilled
                    | ConditionState::Closing
            ) || guard
                .positions
                .get(&c.id)
                .is_some_and(|p| !p.is_closed || p.volume > 0)
                || unsettled_conditions.contains(&c.id)
        }) {
            if let Some(f) = &c.frozen {
                if !definitions
                    .iter()
                    .any(|d| d.revision == f.definition.revision)
                {
                    definitions.push(&f.definition);
                }
            }
        }
        let _ = config;
        let probe = StrategyEvent::ExecutionUpdate(serde_json::Value::Null);
        definitions.into_iter().any(|d| {
            self.registry
                .shared_strategy(d)
                .is_ok_and(|strategy| strategy.handles_event(&probe))
        })
    }

    pub(super) fn dispatch_observation_locked(
        &self,
        guard: &mut ExecutionState,
        event: &StrategyEvent,
        fallback: &ExecutionConfig,
        identity: &(String, String),
        persist: bool,
    ) -> Result<()> {
        let instance_id = identity.1.clone();
        if matches!(event, StrategyEvent::Quote(quote) if !quote.valid_at(self.now_utc().timestamp()))
        {
            return Ok(());
        }
        let active = guard.definition.clone();
        if let StrategyEvent::Signal { source, payload } = event {
            let policy = self.registry.shared_strategy(&active)?.signal_policy();
            if policy.lease.is_some()
                || source == N_STRATEGY
                    && (!policy
                        .sources
                        .contains(&crate::trader::signals::SignalSource::Pattern)
                        || payload["registration_revision"]
                            .as_str()
                            .is_some_and(|r| r != active.revision))
            {
                return Ok(());
            }
        }
        // Once configured, the state commit owns both the revision and its mode.
        let config = guard.active_config.as_ref().unwrap_or(fallback).clone();
        let mut versions = HashMap::from([(active.revision.clone(), (active.clone(), config))]);
        let unsettled_conditions = guard.unsettled_condition_ids();
        let scope = guard.quote_scope();
        for c in scope.iter().filter_map(|id| guard.conditions.get(id)).filter(|c| {
            matches!(
                c.state,
                ConditionState::Pending
                    | ConditionState::WaitingConfirm
                    | ConditionState::Triggered
                    | ConditionState::Unknown
                    | ConditionState::Working
                    | ConditionState::PartFilled
                    | ConditionState::Closing
            ) || guard
                .positions
                .get(&c.id)
                .is_some_and(|p| !p.is_closed || p.volume > 0)
                || unsettled_conditions.contains(&c.id)
        }) {
            if let Some(f) = &c.frozen {
                versions
                    .entry(f.definition.revision.clone())
                    .or_insert_with(|| (f.definition.clone(), f.execution.clone()));
            }
        }
        let handlers = versions
            .values()
            .map(|(d, config)| (d, config, self.registry.shared_strategy(d)))
            .collect::<Vec<_>>();
        // The N signal module does not consume quote events. Avoid cloning the
        // entire persistent order archive for a no-op dispatch on every tick.
        if handlers
            .iter()
            .all(|(_, _, strategy)| strategy.as_ref().is_ok_and(|p| !p.handles_event(event)))
        {
            return Ok(());
        }
        if let StrategyEvent::Quote(q) = event {
            guard
                .quotes
                .insert(q.instrument_id.to_uppercase(), q.clone());
        }
        let mut actions = vec![];
        let mut changed = false;
        let mut state_updates = vec![];
        let mut bar_updates = vec![];
        let mut strategy_error = None;
        for (d, version_config, strategy) in handlers {
            let strategy = match strategy {
                Ok(strategy) => strategy,
                Err(e) => {
                    guard.paused = true;
                    guard.strategy_error = Some(e.to_string());
                    changed = true;
                    strategy_error = Some(e.to_string());
                    tracing::error!("实例 {instance_id} 缺少策略实现: {e}");
                    continue;
                }
            };
            if !strategy.handles_event(event) {
                continue;
            }
            let bar_key = if let StrategyEvent::BarClosed {
                symbol,
                timeframe,
                timestamp,
                ..
            } = event
            {
                let key = format!("{}:{}:{}", d.revision, symbol, timeframe);
                if guard
                    .strategy_bars
                    .get(&key)
                    .is_some_and(|t| t >= timestamp)
                {
                    continue;
                }
                Some((key, timestamp.clone()))
            } else {
                None
            };
            let live_context = matches!(event, StrategyEvent::Quote(_))
                || (matches!(event, StrategyEvent::Timer { .. }) && strategy.timer_uses_live_context());
            let positions = guard
                .positions
                .values()
                .filter(|p| p.origin.strategy_version == d.revision)
                .filter(|p| {
                    !live_context || !p.is_closed || p.volume > 0
                })
                .filter(|p| {
                    !(matches!(event, StrategyEvent::ContractBarsClosed { .. })
                        || strategy.signal_policy().skip_closing_timer
                            && matches!(event, StrategyEvent::Timer { .. }))
                        || !guard.closes.contains_key(&p.id)
                })
                .cloned()
                .collect::<Vec<_>>();
            let orders = if live_context {
                guard.unsettled_orders_for_revision(&d.revision)
            } else {
                guard
                    .orders
                    .values()
                    .filter(|o| o.origin.strategy_version == d.revision)
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let conditions = if live_context {
                guard.active_conditions_for_revision(&d.revision, &unsettled_conditions)
            } else {
                guard
                    .conditions
                    .values()
                    .filter(|o| o.origin.strategy_version == d.revision)
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let scope = strategy.event_state_scope(event);
            let mut state = scope.select(
                guard
                    .strategy_states
                    .get(&d.revision)
                    .unwrap_or(&serde_json::Value::Null),
            );
            let context = StrategyContext {
                instance_id: &instance_id,
                positions: &positions,
                orders: &orders,
                conditions: &conditions,
                account: guard.account_snapshot.as_ref(),
                quotes: &guard.quotes,
                config: version_config,
                allow_entries: d.revision == active.revision && !guard.paused,
            };
            let handler_started = Instant::now();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                strategy.on_event(event, &context, &mut state)
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("策略模块发生panic")));
            execution_timing::record(|timings| {
                timings.strategy_handler += handler_started.elapsed()
            });
            match result {
                Ok(intents) => {
                    let state_changed = !scope.unchanged(
                        guard
                            .strategy_states
                            .get(&d.revision)
                            .unwrap_or(&serde_json::Value::Null),
                        &state,
                    );
                    changed |= state_changed || !intents.is_empty() || bar_key.is_some();
                    if state_changed {
                        state_updates.push((d.revision.clone(), scope, state));
                    }
                    if let Some((key, ts)) = bar_key {
                        bar_updates.push((key, ts));
                    }
                    for intent in intents {
                        actions.push((d.clone(), version_config.clone(), intent));
                    }
                }
                Err(e) => {
                    guard.paused = true;
                    guard.strategy_error = Some(e.to_string());
                    changed = true;
                    strategy_error = Some(e.to_string());
                    tracing::error!("策略实例 {instance_id} 已暂停新入场: {e}");
                }
            }
        }
        if !changed {
            return Ok(());
        }
        if actions.is_empty() && strategy_error.is_none() {
            // No orders, controls or configuration changed: do not deep-copy
            // the complete persisted trade archive for an MFE/clock update.
            for (rev, scope, update) in state_updates {
                scope.apply(guard.strategy_states.entry(rev).or_default(), update);
            }
            for (key, ts) in bar_updates {
                guard.strategy_bars.insert(key, ts);
            }
            return if persist {
                self.save(guard)
            } else {
                guard.quote_observations_dirty = true;
                Ok(())
            };
        }
        let mut s = guard.clone();
        if let Some(err) = strategy_error {
            s.paused = true;
            s.strategy_error = Some(err);
        }
        for (rev, scope, state) in state_updates {
            scope.apply(s.strategy_states.entry(rev).or_default(), state);
        }
        for (key, ts) in bar_updates {
            s.strategy_bars.insert(key, ts);
        }
        for (d, version_config, intent) in actions {
            let result = match intent {
                TradeIntent::Open(plan) => {
                    if d.revision == active.revision && !s.paused {
                        self.insert_plan(&mut s, plan, d, version_config, identity.clone())
                            .map(|_| ())
                    } else {
                        Ok(())
                    }
                }
                other => Self::apply_control_intent(&mut s, &d, other, self.now_utc().timestamp()),
            };
            if let Err(e) = result {
                guard.paused = true;
                guard.strategy_error = Some(e.to_string());
                let _ = self.save(guard);
                return Err(e);
            }
        }
        // Strategy state and its resulting intents commit together: no crash window can lose a signal.
        self.commit_state(guard, s)
    }
    pub(super) fn apply_control_intent(
        s: &mut ExecutionState,
        d: &StrategyDefinition,
        intent: TradeIntent,
        now: i64,
    ) -> Result<()> {
        let id = match &intent {
            TradeIntent::Close { position_id, .. } | TradeIntent::Protect { position_id, .. } => {
                position_id
            }
            TradeIntent::CancelEntry { condition_id, .. } => condition_id,
            _ => unreachable!(),
        };
        let c = s
            .conditions
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("不存在本实例单据"))?;
        anyhow::ensure!(
            c.origin.strategy_version == d.revision,
            "禁止跨版本操作持仓"
        );
        match intent {
            TradeIntent::Close {
                position_id,
                direction,
                volume,
                reason,
            } => {
                let p = s
                    .positions
                    .get(&position_id)
                    .ok_or_else(|| anyhow::anyhow!("本实例无此持仓"))?;
                anyhow::ensure!(!p.is_closed && p.volume > 0, "持仓已经平仓");
                anyhow::ensure!(
                    (p.direction == "up") == (direction == Direction::Long),
                    "平仓方向与持仓不符"
                );
                anyhow::ensure!(
                    volume.is_none_or(|v| v > 0 && v <= p.volume),
                    "平仓数量无效"
                );
                let reference = p.fill_price;
                let first_exit = !s.closes.contains_key(&position_id);
                Self::latch_exit_quantity(s, &position_id, &reason, reference, volume);
                if first_exit {
                    s.p3_runner
                        .on_v4_exit_trigger(&position_id, &reason, now, None);
                }
            }
            TradeIntent::Protect {
                position_id,
                stop_price,
            } => {
                let p = s
                    .positions
                    .get_mut(&position_id)
                    .ok_or_else(|| anyhow::anyhow!("本实例无此持仓"))?;
                anyhow::ensure!(stop_price.is_finite() && stop_price > 0.0, "保护价无效");
                anyhow::ensure!(
                    p.current_stop_price <= 0.0
                        || if p.direction == "up" {
                            stop_price >= p.current_stop_price
                        } else {
                            stop_price <= p.current_stop_price
                        },
                    "禁止放宽存量保护价"
                );
                p.current_stop_price = stop_price;
            }
            TradeIntent::CancelEntry {
                condition_id,
                reason,
            } => {
                s.abort_entry(&condition_id, &reason);
                if let Some(c) = s.conditions.get_mut(&condition_id) {
                    c.note = reason;
                    c.state = ConditionState::Canceled;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}
