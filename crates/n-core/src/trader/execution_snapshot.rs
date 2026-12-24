use super::execution_settlement::ReconciledFee;
use super::execution_versions::RevisionSource;
use super::*;
use n_protocol::trader_stream::{ConditionRows, SharedTraderSnapshot};
use serde_json::{json, Value};
use std::collections::BTreeMap;

struct CachedField<T> {
    data: T,
    json: Arc<Value>,
}

enum FieldUpdate<T> {
    Reuse(Arc<Value>),
    Changed(T),
}

impl<T: Clone + PartialEq> FieldUpdate<T> {
    fn capture(cache: &Option<CachedField<T>>, data: &T) -> Self {
        if let Some(cached) = cache.as_ref().filter(|cached| cached.data == *data) {
            Self::Reuse(cached.json.clone())
        } else {
            Self::Changed(data.clone())
        }
    }

    fn render(
        self,
        cache: &mut Option<CachedField<T>>,
        project: impl FnOnce(&T) -> serde_json::Result<Value>,
    ) -> Result<Arc<Value>> {
        match self {
            Self::Reuse(json) => Ok(json),
            Self::Changed(data) => {
                let json = Arc::new(project(&data)?);
                *cache = Some(CachedField {
                    data,
                    json: json.clone(),
                });
                Ok(json)
            }
        }
    }

    fn render_json(self, cache: &mut Option<CachedField<T>>) -> Result<Arc<Value>>
    where
        T: serde::Serialize,
    {
        self.render(cache, |data| serde_json::to_value(data))
    }
}

#[derive(Clone)]
struct SharedArc<T>(Arc<T>);

impl<T: PartialEq> PartialEq for SharedArc<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

#[derive(Clone, PartialEq)]
struct ComparisonSummaryKey {
    comparison_version: u64,
    p3_runner_version: u64,
    p3_stall_version: u64,
    target_ak_version: u64,
    definition: StrategyDefinition,
    positions: SharedState<HashMap<String, ManagedPosition>>,
    history: SharedState<Vec<TradeRecord>>,
}

#[derive(Clone, PartialEq)]
struct CalendarHealthKey {
    definition: StrategyDefinition,
    conditions: SharedState<HashMap<String, ConditionOrder>>,
    positions: SharedState<HashMap<String, ManagedPosition>>,
    orders_revision: u64,
    minute: i64,
}

#[derive(Clone, PartialEq, serde::Serialize)]
struct PositionQuoteSnapshot {
    price: f64,
    timestamp: i64,
    valid: bool,
}

/// Owned by a single account publisher. Compare typed fields under the
/// execution lock and serialize changed fields after releasing it.
#[derive(Default)]
pub struct ExecutionSnapshotCache {
    conditions: SharedState<HashMap<String, ConditionOrder>>,
    condition_rows: Arc<ConditionRows>,
    history_version: String,
    rejected_version: Option<String>,
    positions: Option<CachedField<SharedState<HashMap<String, ManagedPosition>>>>,
    position_quotes: Option<CachedField<BTreeMap<String, PositionQuoteSnapshot>>>,
    history: Option<
        CachedField<(
            SharedState<Vec<TradeRecord>>,
            Option<SharedArc<HashMap<String, ReconciledFee>>>,
            chrono::NaiveDate,
        )>,
    >,
    statistics: Arc<Value>,
    strategy_statistics: Arc<Value>,
    execution_quality_summary: Arc<Value>,
    comparison_summary: Option<CachedField<ComparisonSummaryKey>>,
    calendar_health: Option<CachedField<CalendarHealthKey>>,
    strategy_revisions: Option<CachedField<RevisionSource>>,
    symbol_slots: Option<CachedField<SharedState<HashMap<String, String>>>>,
}

// Project only the display fields. Never change the execution or persistence type.
fn display_condition(row: &ConditionOrder) -> serde_json::Result<Arc<serde_json::value::RawValue>> {
    let mut display = row.clone();
    let plan = display.frozen.take();
    let mut value = serde_json::to_value(display)?;
    if let Some(plan) = plan {
        value["frozen"] = json!({"definition": {
            "strategy_id": plan.definition.strategy_id, "revision": plan.definition.revision
        }});
    }
    Ok(Arc::from(serde_json::value::to_raw_value(&value)?))
}

impl ExecutionState {
    pub(super) fn close_progress(&self, now: i64) -> Value {
        let mut rows = Vec::new();
        for (id, task) in &self.closes {
            let Some(position) = self
                .positions
                .get(id)
                .filter(|position| !position.is_closed)
            else {
                continue;
            };
            let remaining = (task.target - task.filled).min(position.volume);
            if remaining <= 0 {
                continue;
            }
            let mut reserved = 0i32;
            let mut pending = None;
            // Use the authoritative order store here as well as in the
            // reservation calculation. Otherwise a stale derived
            // `unsettled_orders` index can block a close without exposing the
            // blocking order or its error to the UI.
            for (reference, order) in self.orders.iter() {
                if order.condition_id != *id || order.reason.is_none() {
                    continue;
                }
                let quantity = order.reserved_quantity();
                if quantity == 0 {
                    continue;
                }
                reserved = reserved.saturating_add(quantity);
                let (priority, status) = match order.phase {
                    OrderPhase::Unknown if order.cancel_attempts >= 3 => (5, "cancel_unconfirmed"),
                    OrderPhase::CancelPending => (4, "waiting_cancel"),
                    OrderPhase::Unknown => (3, "waiting_ack"),
                    OrderPhase::Terminal | OrderPhase::Rejected => (2, "waiting_fills"),
                    OrderPhase::Working => (1, "working"),
                };
                let key = (priority, order.action_at, reference);
                if pending.as_ref().is_none_or(|(latest, _, _)| key > *latest) {
                    pending = Some((key, status, order));
                }
            }
            let unreserved = (remaining - reserved).max(0);
            let (status, reference, detail) =
                if let Some(error) = self.persistence_error.as_deref().or(self.error.as_deref()) {
                    ("blocked", None, Some(error))
                } else if let Some(((_, _, reference), status, order)) =
                    pending.filter(|_| unreserved == 0)
                {
                    (status, Some(reference.as_str()), Some(order.note.as_str()))
                } else if !self.broker_ready || !self.broker_connected {
                    ("waiting_broker", None, None)
                } else if self.market_error.is_some()
                    || !self
                        .quotes
                        .get(&position.instrument_id.to_uppercase())
                        .is_some_and(|quote| quote.valid_at(now))
                {
                    ("waiting_quote", None, self.market_error.as_deref())
                } else {
                    let rejections = self.rejected_submission_state();
                    let rejection = rejections
                        .latest_exit_rejections
                        .get(id)
                        .and_then(|reference| self.orders.get_key_value(reference));
                    match rejection {
                        Some((reference, order)) => (
                            "rejected",
                            Some(reference.as_str()),
                            Some(order.note.as_str()),
                        ),
                        None => ("waiting_submit", None, None),
                    }
                };
            rows.push(json!({
                "position_id": id,
                "instrument_id": position.instrument_id,
                "direction": position.direction,
                "remaining": remaining,
                "reserved": reserved.min(remaining),
                "unreserved": unreserved,
                "status": status,
                "order_ref": reference,
                "detail": detail,
            }));
        }
        rows.sort_unstable_by(|left, right| {
            left["instrument_id"]
                .as_str()
                .cmp(&right["instrument_id"].as_str())
                .then_with(|| {
                    left["position_id"]
                        .as_str()
                        .cmp(&right["position_id"].as_str())
                })
        });
        Value::Array(rows)
    }
}

impl ExecutionEngine {
    /// Return the close task status immediately after an operator action.
    /// This lets the UI distinguish "accepted locally" from "submitted to
    /// the broker" without waiting for a full account snapshot refresh.
    pub async fn close_progress_for(&self, position_id: &str) -> Option<Value> {
        let now = self.now_utc().timestamp();
        let s = self.state.lock().await;
        s.close_progress(now)
            .as_array()?
            .iter()
            .find(|row| row["position_id"].as_str() == Some(position_id))
            .cloned()
    }

    pub async fn snapshot_fields(
        &self,
        cache: &mut ExecutionSnapshotCache,
        include_strategy_details: bool,
    ) -> Result<SharedTraderSnapshot> {
        let cfg = self.config.read().await;
        let config_json = serde_json::to_value(&*cfg)?;
        let cfg_snapshot = include_strategy_details.then(|| cfg.clone());
        drop(cfg);
        let fee_projection = self.settlement_projection.read().await.clone();
        let now = self.now_utc().timestamp();

        let s = self.state.lock().await;
        let mut fields = SharedTraderSnapshot::default();
        fields.insert("config", config_json);
        let revisions = cfg_snapshot.as_ref().map(|cfg| {
            FieldUpdate::capture(&cache.strategy_revisions, &RevisionSource::capture(&s, cfg))
        });
        let conditions = s.conditions.clone();
        let positions = FieldUpdate::capture(&cache.positions, &s.positions);
        let mut position_quote_map = BTreeMap::new();
        for inst in s
            .broker_positions
            .iter()
            .filter(|bp| bp.position > 0)
            .map(|bp| bp.instrument_id.trim().to_ascii_uppercase())
            .chain(
                s.positions
                    .values()
                    .filter(|p| !p.is_closed && p.volume > 0)
                    .map(|p| p.instrument_id.trim().to_ascii_uppercase()),
            )
        {
            if inst.is_empty() || position_quote_map.contains_key(&inst) {
                continue;
            }
            if let Some(quote) = s.quote_for(&inst) {
                if quote.last.is_finite() && quote.last > 0.0 {
                    position_quote_map.insert(
                        inst,
                        PositionQuoteSnapshot {
                            price: quote.last,
                            timestamp: quote.timestamp,
                            valid: s.market_error.is_none() && quote.valid_at(now),
                        },
                    );
                }
            }
        }
        let position_quotes = FieldUpdate::capture(&cache.position_quotes, &position_quote_map);
        let settlement_rows = fee_projection
            .as_ref()
            .filter(|projection| projection.belongs_to(s.account.as_deref()))
            .map(|projection| SharedArc(projection.rows.clone()));
        let today_shanghai = crate::trader::candidates::local(now).date_naive();
        let history = FieldUpdate::capture(
            &cache.history,
            &(s.history.clone(), settlement_rows, today_shanghai),
        );
        let execution_incidents = Arc::new(serde_json::to_value(&s.execution_incidents)?);
        let execution_error = s.execution_error().map(str::to_owned);

        let comparison_key = ComparisonSummaryKey {
            comparison_version: s.comparison.version(),
            p3_runner_version: s.p3_runner.version(),
            p3_stall_version: s.p3_stall.version(),
            target_ak_version: s.target_ak.version(),
            definition: s.definition.clone(),
            positions: s.positions.clone(),
            history: s.history.clone(),
        };
        let comparison_summary = if let Some(cached) = cache
            .comparison_summary
            .as_ref()
            .filter(|cached| cached.data == comparison_key)
        {
            Ok(cached.json.clone())
        } else {
            let value = Self::comparison_summary_for_state(&s);
            let json = Arc::new(value);
            cache.comparison_summary = Some(CachedField {
                data: comparison_key,
                json: json.clone(),
            });
            Ok::<_, anyhow::Error>(json)
        }?;

        let calendar_key = CalendarHealthKey {
            definition: s.definition.clone(),
            conditions: s.conditions.clone(),
            positions: s.positions.clone(),
            orders_revision: s.orders.revision(),
            minute: now / 60,
        };
        enum CalendarCapture {
            Reuse(Arc<Value>),
            Compute(CalendarHealthKey, HashSet<String>),
        }
        let calendar_capture = if let Some(cached) = cache
            .calendar_health
            .as_ref()
            .filter(|cached| cached.data == calendar_key)
        {
            CalendarCapture::Reuse(cached.json.clone())
        } else {
            CalendarCapture::Compute(calendar_key, s.unsettled_condition_ids())
        };

        let details = if include_strategy_details {
            let close_progress = if s.closes.is_empty() {
                Value::Array(Vec::new())
            } else {
                s.close_progress(now)
            };
            Some((
                s.definition.clone(),
                s.paused,
                close_progress,
                s.strategy_states.0.clone(),
                s.entry_decisions.0.clone(),
                FieldUpdate::capture(&cache.symbol_slots, &s.symbol_slots),
            ))
        } else {
            None
        };
        drop(s);

        fields.insert("execution_error", json!(execution_error));
        fields.insert_shared("execution_incidents", execution_incidents);
        fields.insert_shared("strategy_comparison", comparison_summary);
        let calendar = match calendar_capture {
            CalendarCapture::Reuse(cached) => cached,
            CalendarCapture::Compute(key, unsettled) => {
                let value = self.calendar_health_for_parts(
                    &key.definition,
                    &key.conditions,
                    &key.positions,
                    &unsettled,
                    now,
                );
                let json = Arc::new(json!(value));
                cache.calendar_health = Some(CachedField {
                    data: key,
                    json: json.clone(),
                });
                json
            }
        };

        if !Arc::ptr_eq(&cache.conditions.0, &conditions.0) {
            let updates = conditions
                .iter()
                .filter(|(id, row)| cache.conditions.get(*id) != Some(*row))
                .map(|(id, row)| Ok((id.clone(), display_condition(row)?)))
                .collect::<Result<Vec<_>>>()?;
            if !updates.is_empty() || cache.conditions.len() != conditions.len() {
                // Rejections remain visible in the UI but may accumulate indefinitely.
                // Invalidate their HTTP list only on a change to a rejected row.
                let rejection_changed =
                    |before: &SharedState<HashMap<String, ConditionOrder>>,
                     after: &SharedState<HashMap<String, ConditionOrder>>| {
                        before.iter().any(|(id, row)| {
                            row.state == ConditionState::Rejected && after.get(id) != Some(row)
                        })
                    };
                if rejection_changed(&conditions, &cache.conditions)
                    || rejection_changed(&cache.conditions, &conditions)
                {
                    cache.rejected_version = conditions
                        .values()
                        .any(|c| c.state == ConditionState::Rejected)
                        .then(|| uuid::Uuid::new_v4().to_string());
                }
                let rows = Arc::make_mut(&mut cache.condition_rows);
                rows.retain(|id, _| conditions.contains_key(id));
                rows.extend(updates);
            }
            cache.conditions = conditions;
        }
        fields.insert_conditions(cache.condition_rows.clone());
        fields.insert("rejected_version", json!(cache.rejected_version));
        fields.insert_shared(
            "managed_positions",
            positions.render(&mut cache.positions, |items| {
                serde_json::to_value(items.values().collect::<Vec<_>>())
            })?,
        );
        fields.insert_shared(
            "position_quotes",
            position_quotes.render_json(&mut cache.position_quotes)?,
        );
        if matches!(&history, FieldUpdate::Changed(_)) {
            cache.history_version = uuid::Uuid::new_v4().to_string();
        }
        fields.insert("history_version", json!(cache.history_version));
        let history = history.render(&mut cache.history, |(data, fees, today)| {
            let mut history = serde_json::to_value(data)?;
            let mut statistics = serde_json::to_value(Self::trade_statistics(data))?;
            let today_closed_count = data
                .iter()
                .filter(|trade| {
                    crate::trader::candidates::parse_time(&trade.exit_ts)
                        .ok()
                        .map(|ts| crate::trader::candidates::local(ts).date_naive())
                        .or_else(|| {
                            chrono::DateTime::parse_from_rfc3339(&trade.exit_ts)
                                .ok()
                                .map(|dt| {
                                    crate::trader::candidates::local(dt.timestamp()).date_naive()
                                })
                        })
                        .is_some_and(|date| date == *today)
                })
                .count();
            statistics["today_closed_count"] = json!(today_closed_count);
            let mut strategy_statistics = serde_json::to_value(Self::trade_statistics_iter(
                data.iter()
                    .filter(|trade| trade.is_strategy_evaluation_included()),
            ))?;
            if let Some(fees) = fees {
                let mut confirmed = 0;
                let (mut commission, mut net_pnl) = (0_i64, 0_i64);
                let mut strategy_confirmed = 0;
                let (mut strategy_commission, mut strategy_net_pnl) = (0_i64, 0_i64);
                for (record, json) in data.iter().zip(history.as_array_mut().unwrap()) {
                    if let Some(fee) = fees.0.get(&record.id) {
                        json["fee_reconciliation"] = serde_json::to_value(fee)?;
                        if fee.status == "confirmed" {
                            confirmed += 1;
                            commission += fee.commission_cents.unwrap_or(0);
                            net_pnl += fee.net_pnl_cents.unwrap_or(0);
                            if record.is_strategy_evaluation_included() {
                                strategy_confirmed += 1;
                                strategy_commission += fee.commission_cents.unwrap_or(0);
                                strategy_net_pnl += fee.net_pnl_cents.unwrap_or(0);
                            }
                        }
                    }
                }
                statistics["fee_reconciliation"] = json!({
                    "confirmed_count": confirmed,
                    "total_count": data.len(),
                    "commission_cents": (confirmed > 0).then_some(commission),
                    "net_pnl_cents": (confirmed > 0).then_some(net_pnl),
                });
                strategy_statistics["fee_reconciliation"] = json!({
                    "confirmed_count": strategy_confirmed,
                    "total_count": data.iter().filter(|trade| trade.is_strategy_evaluation_included()).count(),
                    "commission_cents": (strategy_confirmed > 0).then_some(strategy_commission),
                    "net_pnl_cents": (strategy_confirmed > 0).then_some(strategy_net_pnl),
                });
            }
            cache.statistics = Arc::new(statistics);
            cache.strategy_statistics = Arc::new(strategy_statistics);
            cache.execution_quality_summary =
                Arc::new(serde_json::to_value(Self::execution_quality_summary(data))?);
            Ok(history)
        })?;
        fields.insert_shared("history", history);
        fields.insert_shared("statistics", cache.statistics.clone());
        fields.insert_shared("strategy_statistics", cache.strategy_statistics.clone());
        fields.insert_shared(
            "execution_quality_summary",
            cache.execution_quality_summary.clone(),
        );
        if let Some(revisions) = revisions {
            fields.insert_shared(
                "strategy_revisions",
                revisions.render(&mut cache.strategy_revisions, RevisionSource::render)?,
            );
        }
        let mut diagnostics = SharedTraderSnapshot::default();
        diagnostics.insert_shared("calendar_health", calendar);
        if let Some((definition, paused, close_progress, states, entry_decisions, symbol_slots)) =
            details
        {
            fields.insert("strategy", serde_json::to_value(&definition)?);
            fields.insert("paused", json!(paused));
            fields.insert("close_progress", close_progress);
            // These maps already contain JSON. SharedState uses copy-on-write,
            // so an outstanding REST request still observes its original revision.
            diagnostics.insert_shared_map("states", states);
            diagnostics.insert_shared_map("entry_decisions", entry_decisions);
            diagnostics.insert_shared(
                "symbol_slots",
                symbol_slots.render_json(&mut cache.symbol_slots)?,
            );
        }
        fields.insert_object("strategy_diagnostics", diagnostics);
        Ok(fields)
    }
}
