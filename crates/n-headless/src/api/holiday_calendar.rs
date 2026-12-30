use super::trader::ApiResponse;
use crate::{
    auth::{AuthDevice, RequireAdmin},
    state::ServerContext,
};
use axum::{extract::State, Json};
use n_core::trader::{
    candidates::HolidayCalendar,
    holiday_calendar::{self, HolidayCalendarRecord},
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

fn calendar_json(record: &HolidayCalendarRecord) -> Value {
    json!({
        "version": record.version(),
        "calendar": record.calendar,
        "source": record.source,
        "created_at": record.created_at,
    })
}

pub async fn get(State(ctx): State<Arc<ServerContext>>, _: AuthDevice) -> Json<ApiResponse<Value>> {
    response(async { Ok(calendar_json(&*ctx.holiday_calendar.read().await)) }.await)
}

#[derive(Deserialize)]
pub struct Update {
    calendar: Value,
    source: Option<String>,
    /// Explicitly opt in to fanning out the new calendar to non-frozen
    /// candidate instances (B5 is always skipped). Defaults to `false`.
    #[serde(default)]
    apply: bool,
}

/// Append a new immutable holiday calendar version, activate it globally, and
/// optionally apply it to eligible candidate instances (skipping B5).
pub async fn update(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Json(input): Json<Update>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let _update = ctx.holiday_calendar_update.lock().await;
            let calendar: HolidayCalendar = serde_json::from_value(input.calendar)
                .map_err(|e| anyhow::anyhow!("交易日历 JSON 无法解析: {e}"))?;
            holiday_calendar::validate(&calendar)?;
            let record = HolidayCalendarRecord {
                calendar,
                source: input.source.or_else(|| Some("client".into())),
                created_at: chrono::Utc::now().timestamp(),
            };
            let stored = holiday_calendar::persist(&ctx.db, &record).await?;
            *ctx.holiday_calendar.write().await = stored.clone();
            let instances = if input.apply {
                match ctx.instances.get() {
                    Some(manager) => manager.apply_holiday_calendar(&stored.calendar).await,
                    None => Vec::new(),
                }
            } else {
                Vec::new()
            };
            Ok(json!({
                "record": calendar_json(&stored),
                "instances": instances,
            }))
        }
        .await,
    )
}
