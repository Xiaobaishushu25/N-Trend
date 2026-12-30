//! Subscription snapshot per delivery. The account rechecks its version under lock.
use super::*;
use n_core::trader::signals::{SignalSource, SignalPolicy, SignalBatch};

pub(super) struct SignalRegistrationTarget {
    pub(super) engine: Arc<n_core::trader::ExecutionEngine>,
    pub(super) revision: String,
    pub(super) created_at: Option<i64>,
    pub(super) policy: SignalPolicy,
    pub(super) registered: std::collections::HashSet<i64>,
}

impl SignalRegistrationTarget {
    pub(super) fn accepts(&self, symbol: &str, score: f64) -> bool {
        self.policy.accepts(symbol, score)
    }

    pub(super) fn needs(&self, id: i64, warning_ts: &str) -> bool {
        !self.registered.contains(&id)
            && self.created_at.is_none_or(|created| {
                chrono::NaiveDateTime::parse_from_str(warning_ts, "%Y-%m-%d %H:%M:%S")
                    .ok()
                    .and_then(|d| d.and_local_timezone(Local).single())
                    .is_some_and(|d| d.timestamp() >= created)
            })
    }
}

pub(super) struct Subscribers(Vec<SignalRegistrationTarget>);
impl Subscribers {
    pub(super) async fn for_source(ctx: &ServerContext, source: SignalSource) -> Self {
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
            if let Some((revision, policy, registered)) = engine.signal_target(source).await {
                targets.push(SignalRegistrationTarget {
                    engine,
                    revision,
                    policy,
                    created_at,
                    registered,
                });
            }
        }
        Self(targets)
    }
    pub(super) fn zone_lookback(&self) -> usize {
        self.0
            .iter()
            .map(|t| t.policy.zone_lookback.max(1))
            .max()
            .unwrap_or(1)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn needs(&self, id: i64, ts: &str, symbol: &str, score: f64) -> bool {
        self.0
            .iter()
            .any(|t| t.needs(id, ts) && t.accepts(symbol, score))
    }
    pub(super) async fn publish(&self, batch: SignalBatch<'_>, not_before: i64) {
        for t in &self.0 {
            if let SignalBatch::Pattern { payload, .. } = batch {
                let Some(id) = payload["id"].as_i64() else {
                    continue;
                };
                if !t.needs(id, payload["warning_ts"].as_str().unwrap_or_default())
                    || !t.accepts(
                        payload["symbol"].as_str().unwrap_or_default(),
                        payload["entry_score"].as_f64().unwrap_or_default(),
                    )
                {
                    continue;
                }
            }
            let start = t.created_at.unwrap_or_default().max(not_before);
            if let Err(e) = t.engine.dispatch_signals(&t.revision, start, batch).await {
                tracing::warn!(source=?batch.source(),revision=%t.revision,"策略信号分发失败: {e:#}");
            }
        }
    }
}
pub(super) async fn not_before(ctx: &ServerContext) -> anyhow::Result<i64> {
    Ok(n_core::storage::repo::get_setting(
        ctx.services.chart_reader(),
        "execution_signal_not_before",
    )
    .await?
    .map(|s| s.parse::<i64>())
    .transpose()?
    .unwrap_or(0))
}
