use super::trader::ApiResponse;
use crate::{
    auth::{AuthDevice, RequireAdmin},
    state::ServerContext,
};
use axum::{extract::State, Json};
use n_core::{storage::instrument_specs as specs, trader::broker::BrokerClient};
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc};

fn response(r: anyhow::Result<Value>) -> Json<ApiResponse<Value>> {
    Json(match r {
        Ok(v) => ApiResponse::ok(v),
        Err(e) => ApiResponse::err(e.to_string()),
    })
}
pub async fn get(State(ctx): State<Arc<ServerContext>>, _: AuthDevice) -> Json<ApiResponse<Value>> {
    response(
        async {
            let items = specs::list(&ctx.db).await?;
            let mut defaults = std::collections::BTreeMap::new();
            for &(name, tick) in n_core::precision::DEFAULT_TICKS {
                if name.bytes().all(|c| c.is_ascii_uppercase()) {
                    if let Some((_, m)) = n_core::precision::DEFAULT_MULTIPLIERS
                        .iter()
                        .find(|(p, _)| *p == name)
                    {
                        defaults.insert(name, json!({"tick":tick,"multiple":m}));
                    }
                }
            }
            Ok(json!({"items":items,"defaults":defaults}))
        }
        .await,
    )
}
pub async fn history(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
) -> Json<ApiResponse<Value>> {
    response(specs::history(&ctx.db).await.map(|v| json!(v)))
}
pub async fn refresh(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
) -> Json<ApiResponse<Value>> {
    ctx.spec_refresh.notify_one();
    response(Ok(json!({"queued":true})))
}
async fn sync(ctx: &ServerContext, force: bool) -> anyhow::Result<()> {
    let Some(manager) = ctx.instances.get() else {
        return Ok(());
    };
    let ids = specs::list(&ctx.db)
        .await?
        .into_iter()
        .filter_map(|s| s.contract.split_once('.').map(|(_, id)| id.to_owned()))
        .collect::<Vec<_>>();
    let mut clients = vec![];
    let mut seen = std::collections::BTreeSet::new();
    for r in manager.all().await {
        if let BrokerClient::Ctp(c) = &r.broker {
            if let n_core::trader::instances::AccountKind::Ctp { port, .. } = &r.account.kind {
                if !seen.insert(*port) {
                    continue;
                }
            }
            let c = c.clone();
            let ids = ids.clone();
            clients.push(tokio::spawn(async move {
                let rep = c.query_specs(&ids, force).await;
                (c, rep)
            }));
        }
    }
    let mut reports = vec![];
    let mut brokers = vec![];
    for task in clients {
        let (client, rep) = task.await?;
        match rep {
            Ok(r) => {
                reports.push(r);
                brokers.push(client);
            }
            Err(e) => tracing::debug!("CTP 合约参数暂不可用 {e}"),
        }
    }
    if !reports.is_empty() {
        let items = specs::ingest(&ctx.db, &reports).await?;
        for (client, rep) in brokers.iter().zip(&reports) {
            client.apply_specs(rep, &items);
        }
    }
    Ok(())
}
pub fn spawn(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        let mut force = false;
        while !ctx.is_shutting_down.load(Ordering::Relaxed) {
            if let Err(e) = sync(&ctx, force).await {
                tracing::warn!("合约参数刷新失败 {e:#}");
            }
            force = tokio::select! {
             _=ctx.spec_refresh.notified()=>true,
             _=tokio::time::sleep(std::time::Duration::from_secs(10))=>false,
            };
        }
    });
}
