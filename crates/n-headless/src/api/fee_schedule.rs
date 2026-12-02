use super::trader::ApiResponse;
use crate::{
    auth::{AuthDevice, RequireAdmin},
    state::ServerContext,
};
use axum::{extract::State, Json};
use n_core::trader::{
    candidates::FeeProfile,
    fee_schedule::{self, FeeSchedule},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn response(result: anyhow::Result<Value>) -> Json<ApiResponse<Value>> {
    Json(match result {
        Ok(v) => ApiResponse::ok(v),
        Err(e) => ApiResponse::err(e.to_string()),
    })
}

fn schedule_json(schedule: &FeeSchedule) -> Value {
    json!({
        "version": schedule.version(),
        "fees": schedule.fees,
        "source": schedule.source,
        "created_at": schedule.created_at,
    })
}

pub async fn get(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
) -> Json<ApiResponse<Value>> {
    response(async { Ok(schedule_json(&*ctx.fee_schedule.read().await)) }.await)
}

#[derive(Deserialize)]
pub struct Update {
    fees: Value,
    source: Option<String>,
}

/// Append a new immutable fee version, activate it, and apply it to every
/// candidate instance that freezes a fee table.
pub async fn update(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Json(input): Json<Update>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let _update = ctx.fee_schedule_update.lock().await;
            let fees: FeeProfile =
                serde_json::from_value(input.fees).map_err(|e| anyhow::anyhow!("费用表 JSON 无法解析: {e}"))?;
            fee_schedule::validate(&fees)?;
            let schedule = FeeSchedule {
                fees,
                source: input.source.or_else(|| Some("client".into())),
                created_at: chrono::Utc::now().timestamp(),
            };
            let stored = fee_schedule::persist(&ctx.db, &schedule).await?;
            *ctx.fee_schedule.write().await = stored.clone();
            let instances = match ctx.instances.get() {
                Some(manager) => manager.apply_fee_profile(&stored.fees).await,
                None => Vec::new(),
            };
            Ok(json!({
                "schedule": schedule_json(&stored),
                "instances": instances,
            }))
        }
        .await,
    )
}
