use super::trader::ApiResponse;
use crate::{auth::AuthDevice, state::ServerContext};
use anyhow::Result;
use axum::{extract::State, Json};
use n_core::{
    storage::retracement_shadow::{self, Warning, MAX_RETRACEMENT, VERSION},
    trader::{execution::RetracementExecution, instances::AccountKind},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

const DAYS: i64 = 30;
const RECENT_LIMIT: usize = 30;

#[derive(Deserialize)]
struct ResearchScope {
    discarded: Vec<Discarded>,
}

#[derive(Deserialize)]
struct Discarded {
    instance_id: String,
    condition_ids: Vec<String>,
}

async fn research_scope(ctx: &ServerContext) -> Result<ResearchScope> {
    match tokio::fs::read(ctx.data_dir.join("execution-research-scope.json")).await {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(ResearchScope { discarded: vec![] })
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Default, Serialize)]
struct Totals {
    positions: usize,
    completed: usize,
    known_fees: usize,
    net_wins: usize,
    net_losses: usize,
    gross_wins: usize,
    gross_losses: usize,
    gross_yuan: f64,
    settled_net_yuan: Option<f64>,
}

impl Totals {
    fn add(&mut self, row: &RetracementExecution) {
        self.positions += 1;
        if row.remaining_lots > 0 || row.closed_lots == 0 {
            return;
        }
        self.completed += 1;
        self.gross_yuan += row.gross_yuan;
        self.gross_wins += usize::from(row.gross_yuan > 1e-6);
        self.gross_losses += usize::from(row.gross_yuan < -1e-6);
        if let Some(net) = row.net_yuan {
            self.known_fees += 1;
            self.net_wins += usize::from(net > 1e-6);
            self.net_losses += usize::from(net < -1e-6);
            self.settled_net_yuan = Some(self.settled_net_yuan.unwrap_or(0.) + net);
        }
    }
}

#[derive(Serialize)]
struct Group {
    instance_id: String,
    instance_name: String,
    environment: &'static str,
    strategy_id: String,
    code_version: Option<String>,
    retained: Totals,
    blocked: Totals,
}

#[derive(Serialize)]
struct Execution {
    instance_id: String,
    instance_name: String,
    environment: &'static str,
    #[serde(flatten)]
    row: RetracementExecution,
}

#[derive(Serialize)]
struct Signal {
    #[serde(flatten)]
    warning: Warning,
    executions: Vec<Execution>,
}

async fn summary(ctx: &ServerContext) -> Result<Value> {
    let now = chrono::Utc::now().timestamp();
    let (started_at, warnings) = retracement_shadow::warnings(&ctx.db, now - DAYS * 86400).await?;
    let scope = research_scope(ctx).await?;
    let known: HashMap<_, _> = warnings
        .iter()
        .map(|w| (w.signal_key.as_str(), w.passes))
        .collect();
    let keys: HashSet<_> = known.keys().copied().collect();
    let mut per_signal = HashMap::<String, Vec<Execution>>::new();
    let mut groups = BTreeMap::new();
    if !keys.is_empty() {
        let manager = ctx
            .instances
            .get()
            .ok_or_else(|| anyhow::anyhow!("策略实例管理器不可用"))?;
        for rt in manager.all().await {
            let instance = &rt.definition;
            let excluded = scope
                .discarded
                .iter()
                .filter(|r| r.instance_id == instance.id)
                .flat_map(|r| r.condition_ids.iter().map(String::as_str))
                .collect();
            let environment = match &rt.account.kind {
                AccountKind::Ctp { broker_id, .. } if broker_id == "9999" => "simnow",
                AccountKind::Ctp { .. } => "real",
                AccountKind::Paper { .. } => "paper",
            };
            for row in rt
                .engine
                .retracement_shadow_executions(&keys, &excluded)
                .await
            {
                let group = groups
                    .entry((
                        instance.id.clone(),
                        row.strategy_id.clone(),
                        row.code_version.clone(),
                    ))
                    .or_insert_with(|| Group {
                        instance_id: instance.id.clone(),
                        instance_name: instance.name.clone(),
                        environment,
                        strategy_id: row.strategy_id.clone(),
                        code_version: row.code_version.clone(),
                        retained: Totals::default(),
                        blocked: Totals::default(),
                    });
                let totals = if known[row.signal_key.as_str()] {
                    &mut group.retained
                } else {
                    &mut group.blocked
                };
                totals.add(&row);
                per_signal
                    .entry(row.signal_key.clone())
                    .or_default()
                    .push(Execution {
                        instance_id: instance.id.clone(),
                        instance_name: instance.name.clone(),
                        environment,
                        row,
                    });
            }
        }
    }
    let warnings_count = warnings.len();
    let blocked_warnings = warnings.iter().filter(|w| !w.passes).count();
    let executed_warnings = per_signal.len();
    let blocked_executed_warnings = per_signal.keys().filter(|key| !known[key.as_str()]).count();
    let recent = warnings
        .into_iter()
        .filter_map(|warning| {
            let executions = per_signal.remove(&warning.signal_key)?;
            Some(Signal {
                warning,
                executions,
            })
        })
        .take(RECENT_LIMIT)
        .collect::<Vec<_>>();
    Ok(json!({
        "version": VERSION, "threshold": MAX_RETRACEMENT, "started_at": started_at,
        "days": DAYS, "warnings": warnings_count, "blocked_warnings": blocked_warnings,
        "executed_warnings": executed_warnings,
        "blocked_executed_warnings": blocked_executed_warnings,
        "groups": groups.into_values().collect::<Vec<_>>(), "recent": recent
    }))
}

pub async fn get(State(ctx): State<Arc<ServerContext>>, _: AuthDevice) -> Json<ApiResponse<Value>> {
    Json(match summary(&ctx).await {
        Ok(value) => ApiResponse::ok(value),
        Err(e) => ApiResponse::err(e.to_string()),
    })
}
