//! Subscription snapshot per delivery. The account rechecks its version under lock.
use super::*;
use n_core::trader::signals::{SignalBatch, SignalPolicy, SignalSource};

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

#[cfg(test)]
mod tests {
    use super::*;
    use n_core::trader::instances::InstanceManager;
    use serde_json::json;

    async fn offline(root: &std::path::Path) -> Arc<ServerContext> {
        let db = n_core::storage::connect(&root.join("test.db"))
            .await
            .unwrap();
        let mut cfg = n_core::config::Config::default();
        cfg.data_source.primary_source = "offline".into();
        cfg.data_source.auto_spawn_bridge = false;
        let services = Arc::new(
            n_core::service::Services::new(db.clone(), cfg, root.join("config.json"))
                .await
                .unwrap(),
        );
        let ctx = ServerContext::new(db.clone(), services, root.into(), Default::default());
        ctx.execution_engine.pause(true).await.unwrap();
        let manager = InstanceManager::open(
            db,
            root.into(),
            ctx.execution_engine.clone(),
            ctx.execution_engine.registry.clone(),
        )
        .await
        .unwrap();
        ctx.instances.set(manager).ok().unwrap();
        ctx
    }

    #[tokio::test]
    async fn paper_accounts_isolate_switch_replay_and_restart() {
        let root = std::env::temp_dir().join(format!("signal-hub-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = offline(&root).await;
        let manager = ctx.instances.get().unwrap();
        let mut ids = Vec::new();
        for name in ["first", "second", "switching"] {
            let account = serde_json::from_value(json!({
                "name": name, "id": name, "kind": "paper",
                "config": {"initial_balance": 50000, "contracts": {}}
            }))
            .unwrap();
            let id = manager
                .create(name.into(), account, Default::default(), Default::default())
                .await
                .unwrap();
            manager
                .get(&id)
                .await
                .unwrap()
                .engine
                .pause(false)
                .await
                .unwrap();
            ids.push(id);
        }
        let pending = Subscribers::for_source(&ctx, SignalSource::Pattern).await;
        assert_eq!(pending.0.len(), 3);
        let switching = manager.get(&ids[2]).await.unwrap();
        let engine = &switching.engine;
        let old = engine.definition().await.revision;
        let zone = n_core::trader::t181::definition();
        engine.pause(true).await.unwrap();
        engine
            .configure_account(zone, engine.get_config().await, None, Some(&old))
            .await
            .unwrap();
        engine.pause(false).await.unwrap();
        let now = chrono::Utc::now();
        let payload = json!({
            "id": 701, "symbol": "PB0", "instrument_id": "pb2611", "direction": "up",
            "entry": 1000., "stop": 980., "target": 1100., "entry_score": 4.,
            "created_at_epoch": now.timestamp(), "tick_size": 1.,
            "warning_ts": now.with_timezone(&chrono::FixedOffset::east_opt(28800).unwrap())
                .format("%Y-%m-%d %H:%M:%S").to_string()
        });
        let batch = SignalBatch::Pattern {
            payload: &payload,
            contract: "pb2611",
        };
        pending.publish(batch, i64::MAX).await;
        for t in &pending.0 {
            assert!(t.engine.list_conditions().await.is_empty());
        }
        pending.publish(batch, 0).await;
        pending.publish(batch, 0).await;
        drop(pending);
        drop(switching);
        // A pending order prevents the same switch, even on a paused account.
        let first = manager.get(&ids[0]).await.unwrap();
        let engine = &first.engine;
        assert_eq!(engine.list_conditions().await.len(), 1);
        engine.pause(true).await.unwrap();
        let revision = engine.definition().await.revision;
        assert!(engine
            .configure_account(
                n_core::trader::t181::definition(),
                engine.get_config().await,
                None,
                Some(&revision),
            )
            .await
            .is_err());
        assert_eq!(engine.definition().await.revision, revision);
        let active = Subscribers::for_source(&ctx, SignalSource::Pattern).await;
        assert_eq!(active.0.len(), 1);
        assert!(active.0[0].registered.contains(&701));
        drop(active);
        drop(first);
        drop(ctx);
        let restored = offline(&root).await;
        let manager = restored.instances.get().unwrap();
        for id in &ids {
            manager
                .get(id)
                .await
                .unwrap()
                .engine
                .pause(false)
                .await
                .unwrap();
        }
        let active = Subscribers::for_source(&restored, SignalSource::Pattern).await;
        assert_eq!(active.0.len(), 2);
        assert!(active.0.iter().all(|t| t.registered.contains(&701)));
        active.publish(batch, 0).await;
        for t in active.0 {
            assert_eq!(t.engine.list_conditions().await.len(), 1);
        }
        let zones = Subscribers::for_source(&restored, SignalSource::Zone).await;
        assert_eq!(zones.0.len(), 1);
        assert!(zones.0[0].engine.list_conditions().await.is_empty());
        drop(zones);
        drop(restored);
        let _ = std::fs::remove_dir_all(root);
    }
}
