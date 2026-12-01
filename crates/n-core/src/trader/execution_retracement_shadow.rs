use super::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub struct RetracementExecution {
    pub signal_key: String,
    pub condition_id: String,
    pub strategy_id: String,
    pub strategy_version: String,
    pub code_version: Option<String>,
    pub instrument: String,
    pub opened_at: String,
    pub closed_at: Option<String>,
    pub closed_lots: i32,
    pub remaining_lots: i32,
    pub gross_yuan: f64,
    pub commission_cents: Option<i64>,
    pub net_yuan: Option<f64>,
    pub exit_reasons: BTreeSet<String>,
}

fn supported(strategy: &str) -> bool {
    matches!(
        strategy,
        N_STRATEGY
            | super::super::candidates::P2
            | super::super::candidates::p3::ID
            | super::super::candidates::p4::ID
    )
}

fn evidence_key(evidence: &serde_json::Value) -> Option<String> {
    let source = evidence
        .get("source_evidence")
        .filter(|x| x.is_object())
        .unwrap_or(evidence);
    let source = source
        .get("signal")
        .filter(|x| x.is_object())
        .unwrap_or(source);
    [
        "symbol",
        "direction",
        "s0_ts",
        "s1_ts",
        "s2_ts",
        "warning_ts",
    ]
    .into_iter()
    .map(|name| source.get(name)?.as_str())
    .collect::<Option<Vec<_>>>()
    .map(|parts| parts.join("|"))
}

fn matching_key(
    keys: &HashSet<&str>,
    origin: &TradeOrigin,
    condition: Option<&ConditionOrder>,
    evidence: Option<&serde_json::Value>,
) -> Option<String> {
    if !supported(&origin.strategy_id) {
        return None;
    }
    // The original strategy uses the row ID rather than the structure key.
    if origin.strategy_id != N_STRATEGY && keys.contains(origin.signal_id.as_str()) {
        return Some(origin.signal_id.clone());
    }
    evidence
        .and_then(evidence_key)
        .filter(|key| keys.contains(key.as_str()))
        .or_else(|| {
            evidence_key(&condition?.frozen.as_ref()?.plan.evidence)
                .filter(|key| keys.contains(key.as_str()))
        })
}

impl RetracementExecution {
    fn new(
        signal_key: String,
        condition_id: &str,
        origin: &TradeOrigin,
        condition: Option<&ConditionOrder>,
        instrument: &str,
        opened_at: &str,
    ) -> Self {
        Self {
            signal_key,
            condition_id: condition_id.into(),
            strategy_id: origin.strategy_id.clone(),
            strategy_version: origin.strategy_version.clone(),
            code_version: condition
                .and_then(|c| c.frozen.as_ref())
                .map(|f| f.definition.code_version.clone()),
            instrument: instrument.into(),
            opened_at: opened_at.into(),
            closed_at: None,
            closed_lots: 0,
            remaining_lots: 0,
            gross_yuan: 0.,
            commission_cents: Some(0),
            net_yuan: None,
            exit_reasons: BTreeSet::new(),
        }
    }
}

impl ExecutionEngine {
    pub async fn retracement_shadow_executions(
        &self,
        keys: &HashSet<&str>,
        discarded: &HashSet<&str>,
    ) -> Vec<RetracementExecution> {
        let projection = self.settlement_projection.read().await.clone();
        let (conditions, positions, history, account) = {
            let state = self.state.lock().await;
            (
                state.conditions.clone(),
                state.positions.clone(),
                state.history.clone(),
                state.account.clone(),
            )
        };
        let fees = projection
            .as_ref()
            .filter(|p| p.belongs_to(account.as_deref()));
        let mut executions = BTreeMap::new();

        for trade in history.iter() {
            let id = trade.condition_order_id.as_str();
            if discarded.contains(id) {
                continue;
            }
            let condition = conditions.get(id);
            let Some(key) = matching_key(
                keys,
                &trade.origin,
                condition,
                trade.signal_evidence.as_ref(),
            ) else {
                continue;
            };
            let row = executions.entry(id).or_insert_with(|| {
                RetracementExecution::new(
                    key,
                    id,
                    &trade.origin,
                    condition,
                    &trade.instrument_id,
                    &trade.open_ts,
                )
            });
            if trade.open_ts < row.opened_at {
                row.opened_at = trade.open_ts.clone();
            }
            if row.closed_at.as_ref().is_none_or(|at| trade.exit_ts > *at) {
                row.closed_at = Some(trade.exit_ts.clone());
            }
            row.closed_lots += trade.volume;
            row.gross_yuan += trade.realized_pnl_amount;
            row.exit_reasons.insert(trade.exit_reason.clone());
            let commission = fees
                .and_then(|p| p.rows.get(&trade.id))
                .filter(|f| f.status == "confirmed")
                .and_then(|f| f.commission_cents);
            row.commission_cents = row
                .commission_cents
                .zip(commission)
                .and_then(|(sum, fee)| sum.checked_add(fee));
        }

        for position in positions.values().filter(|p| !p.is_closed && p.volume > 0) {
            let id = position.condition_order_id.as_str();
            if discarded.contains(id) {
                continue;
            }
            let condition = conditions.get(id);
            let Some(key) = matching_key(keys, &position.origin, condition, None) else {
                continue;
            };
            executions
                .entry(id)
                .or_insert_with(|| {
                    RetracementExecution::new(
                        key,
                        id,
                        &position.origin,
                        condition,
                        &position.instrument_id,
                        &position.open_ts,
                    )
                })
                .remaining_lots = position.volume;
        }
        executions
            .into_values()
            .map(|mut row| {
                if row.closed_lots == 0 {
                    row.commission_cents = None;
                }
                row.net_yuan = row
                    .commission_cents
                    .map(|cents| row.gross_yuan - cents as f64 / 100.);
                row
            })
            .collect()
    }
}
