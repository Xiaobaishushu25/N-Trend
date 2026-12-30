use super::trader::ApiResponse;
use crate::{
    auth::{AuthDevice, RequireAdmin},
    state::ServerContext,
};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use n_core::trader::{
    broker::BrokerClient, instances::*, strategy::*, AssessmentTargetKind, CtpTraderClient,
    EvaluationStatus, ExecutionClass, ExecutionConfig, QuoteSource,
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
fn manager(ctx: &ServerContext) -> anyhow::Result<&Arc<InstanceManager>> {
    ctx.instances
        .get()
        .ok_or_else(|| anyhow::anyhow!("策略实例管理器不可用"))
}

async fn reconcile_unknown_order(
    runtime: &InstanceRuntime,
    client: &CtpTraderClient,
    order_ref: &str,
) -> anyhow::Result<bool> {
    let refs = vec![order_ref.to_owned()];
    let journal = client.submission_journal(&refs).await?;
    let snapshot = client.snapshot().await?;
    runtime.engine.reconcile(&snapshot).await?;
    let proof = journal
        .records
        .get(order_ref)
        .ok_or_else(|| anyhow::anyhow!("桥接未返回该委托的日志证据"))?;
    let changed = runtime
        .engine
        .reconcile_unknown_submission(order_ref, &snapshot, proof, journal.journal_count)
        .await?;
    *runtime.snapshot.write().await = snapshot;
    *runtime.published.write().await = Default::default();
    Ok(changed)
}

pub async fn list(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
) -> Json<ApiResponse<Value>> {
    response(async { Ok(manager(&ctx)?.list().await) }.await)
}
#[derive(Deserialize)]
pub struct OverviewQuery {
    #[serde(default)]
    ids: Option<String>,
}
pub async fn overview(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
    Query(query): Query<OverviewQuery>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let ids = query.ids.as_deref().map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            });
            Ok(manager(&ctx)?.overview(ids.as_deref()).await)
        }
        .await,
    )
}
/// 实例级行情健康：配置的行情源 + 实际是否在持续收到行情。
pub async fn market_health(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let m = manager(&ctx)?;
            let mut metas = Vec::new();
            for r in m.all().await {
                let config = r.engine.get_config().await;
                let mut contracts: std::collections::BTreeSet<String> = r
                    .engine
                    .requested_contracts()
                    .await
                    .into_iter()
                    .map(|c| c.to_uppercase())
                    .collect();
                for sub in r.engine.market_subscriptions().await {
                    contracts.insert(sub.symbol.to_uppercase());
                }
                let port = match &r.account.kind {
                    AccountKind::Ctp { port, .. } => Some(*port),
                    AccountKind::Paper { .. } => None,
                };
                metas.push(crate::market_watch::InstanceMeta {
                    id: r.definition.id.clone(),
                    quote_source: match config.quote_source {
                        QuoteSource::Ctp => "ctp".into(),
                        QuoteSource::Tianqin => "tianqin".into(),
                    },
                    paused: r.engine.paused().await,
                    contracts: contracts.len(),
                    port,
                });
            }
            Ok(ctx.market_watch.view(metas, ctx.quote_route.view()).await)
        }
        .await,
    )
}
#[derive(Deserialize)]
pub struct QuoteRouteSwitchRequest {
    /// "ctp" | "tianqin"
    pub kind: String,
    /// `kind=ctp` 时必填：要钉死的行情桥端口。
    #[serde(default)]
    pub port: Option<u16>,
}

/// 手动切换行情源：钉死到指定源并立即生效（绑定 `forced_source` / `forced_ctp_port`）。
///
/// 手动动作不受自动路由的冷却/封禁约束，但目标必须当下真的可用：
/// 桥接要 connected + logged_in；连不上或没有新行情的候选仍会在提交阶段被放弃。
pub async fn switch_quote_route(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Json(request): Json<QuoteRouteSwitchRequest>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let kind = request.kind.trim().to_ascii_lowercase();
            let target = match kind.as_str() {
                "ctp" => {
                    let port = request
                        .port
                        .filter(|port| *port > 0)
                        .ok_or_else(|| anyhow::anyhow!("切换到 CTP 必须指定 port"))?;
                    let config = ctx.services.config().await;
                    anyhow::ensure!(
                        !config.quote_route.market_port_disabled(port),
                        "行情桥 {port} 已被 disabled_ctp_market_ports 禁用，仅保留交易柜台能力"
                    );
                    let health = tokio::time::timeout(
                        std::time::Duration::from_millis(800),
                        n_core::trader::CtpTraderClient::for_port(port).market_health(),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("行情桥 {port} 健康检查超时"))?
                    .map_err(|error| anyhow::anyhow!("行情桥 {port} 不可达: {error}"))?;
                    anyhow::ensure!(health.connected, "行情桥 {port} 未连接");
                    anyhow::ensure!(health.logged_in, "行情桥 {port} 未登录");
                    crate::quote_route::SourceId::Ctp(port)
                }
                "tianqin" => {
                    let config = ctx.services.config().await;
                    anyhow::ensure!(
                        config.quote_route.allow_tianqin,
                        "quote_route.allow_tianqin=false，禁止切到天勤"
                    );
                    anyhow::ensure!(
                        ctx.services.data_source.tq_is_available(),
                        "天勤桥当前不可用"
                    );
                    crate::quote_route::SourceId::Tianqin
                }
                other => anyhow::bail!("未知的行情源类型: {other}"),
            };

            let mut config = ctx.services.config().await;
            if request.kind.trim().eq_ignore_ascii_case("tianqin") {
                config.quote_route.forced_source = "tianqin".into();
                config.quote_route.forced_ctp_port = 0;
            } else {
                config.quote_route.forced_source = "ctp".into();
                config.quote_route.forced_ctp_port = target.ctp_port().unwrap_or(0);
            }
            let queued = ctx.quote_route.request_manual_switch(target, "manual");
            ctx.services
                .apply_config(config)
                .await
                .map_err(|error| anyhow::anyhow!("持久化行情路由配置失败: {error}"))?;
            let revision = n_core::storage::repo::bump_revision(&ctx.db, "settings")
                .await
                .unwrap_or(0);
            tracing::info!(target: "audit", source = %target, "手动切换行情源");
            Ok(json!({
                "accepted": true,
                "queued": queued,
                "target": target.to_json(),
                "revision": revision,
            }))
        }
        .await,
    )
}

/// 解除手动绑定：清空 `forced_*`，回到 `mode` 决定的选源规则。
pub async fn release_quote_route(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let mut config = ctx.services.config().await;
            let had_force = !config.quote_route.forced_source.trim().is_empty()
                || config.quote_route.forced_ctp_port != 0;
            anyhow::ensure!(had_force, "当前没有手动绑定（forced_* 为空）");
            config.quote_route.forced_source = String::new();
            config.quote_route.forced_ctp_port = 0;
            ctx.services
                .apply_config(config)
                .await
                .map_err(|error| anyhow::anyhow!("持久化行情路由配置失败: {error}"))?;
            let revision = n_core::storage::repo::bump_revision(&ctx.db, "settings")
                .await
                .unwrap_or(0);
            tracing::info!(target: "audit", "解除行情源手动绑定");
            Ok(json!({"released": true, "revision": revision}))
        }
        .await,
    )
}

#[derive(Deserialize)]
pub struct Create {
    name: String,
    account: Option<AccountDefinition>,
    simnow: Option<crate::ctp_login::SimnowLogin>,
    strategy: Option<StrategyDefinition>,
    config: Option<ExecutionConfig>,
    copy_from: Option<String>,
}
pub async fn create(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Json(input): Json<Create>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let _login_control = ctx.ctp_login_control.lock().await;
            let m = manager(&ctx)?;
            let source = if let Some(id) = &input.copy_from {
                Some(m.get(id).await?)
            } else {
                None
            };
            let strategy = match input.strategy {
                Some(s) => s,
                None => {
                    if let Some(r) = &source {
                        r.engine.definition().await
                    } else {
                        StrategyDefinition::default()
                    }
                }
            };
            // 新实例一律跟随服务端当前活动的全局费用表与日历（B5 保持冻结日历）。
            let fees = ctx.fee_schedule.read().await.fees.clone();
            let strategy = n_core::trader::candidates::replace_fee_profile(&strategy, &fees)?
                .map(|replacement| replacement.definition)
                .unwrap_or(strategy);
            let calendar = ctx.holiday_calendar.read().await.calendar.clone();
            let strategy = match n_core::trader::candidates::replace_calendar_profile(
                &strategy, &calendar,
            )? {
                n_core::trader::candidates::CalendarProfileOutcome::Replaced(replacement) => {
                    replacement.definition
                }
                _ => strategy,
            };
            let config = match input.config {
                Some(c) => c,
                None => {
                    if let Some(r) = &source {
                        r.engine.get_config().await
                    } else {
                        ExecutionConfig::default()
                    }
                }
            };
            anyhow::ensure!(input.account.is_some() != input.simnow.is_some(), "请选择一种账户配置方式");
            let (account, new_credential) = if let Some(login) = input.simnow {
                let (account, path) = crate::ctp_login::new_account(&ctx, &input.name, &login).await?;
                (account, Some(path))
            } else { (input.account.unwrap(), None) };
            let result = m.create(input.name, account, strategy, config).await;
            match result {
                Ok(id) => Ok(json!({"instance_id":id,"login_status":if new_credential.is_some(){"connecting"}else{"not_requested"}})),
                Err(error) => {
                    if let Some(path) = new_credential { let _ = std::fs::remove_file(path); }
                    Err(error)
                }
            }
        }
        .await,
    )
}
pub async fn connection_settings(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Path(id): Path<String>,
) -> Json<ApiResponse<Value>> {
    response(crate::ctp_login::settings(&ctx, &id).await)
}
pub async fn login(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Path(id): Path<String>,
    Json(input): Json<crate::ctp_login::SimnowLogin>,
) -> Json<ApiResponse<Value>> {
    response(crate::ctp_login::login(&ctx, &id, input).await)
}
#[derive(Deserialize)]
pub struct SnapshotQuery {
    live: Option<u8>,
}

pub async fn archive(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
    Path(id): Path<String>,
    Query(query): Query<crate::trader_view::ArchiveQuery>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let runtime = manager(&ctx)?.get(&id).await?;
            let published = runtime.published.read().await.clone();
            anyhow::ensure!(!published.is_empty(), "交易快照正在同步");
            crate::realtime::encode_background(move || crate::trader_view::archive(&published, query))
                .await?
        }
        .await,
    )
}

pub async fn snapshot(
    Query(query): Query<SnapshotQuery>,
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
    Path(id): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let result: anyhow::Result<_> = async {
        let manager = manager(&ctx)?;
        let runtime = manager.get(&id).await?;
        let mut published = runtime.published.read().await.clone();
        if published.is_empty() {
            published = manager
                .build_shared_snapshot(&id, &mut Default::default())
                .await?;
        }
        // Serialize the immutable baseline directly, outside the async workers.
        // Both the live and legacy endpoints retain the same response envelope.
        Ok(crate::realtime::encode_background(move || {
            let snapshot = if query.live == Some(1) {
                crate::trader_view::live(published)
            } else {
                published
            };
            Json(ApiResponse::ok(snapshot)).into_response()
        })
        .await?)
    }
    .await;
    result.unwrap_or_else(|error| response(Err(error)).into_response())
}
#[derive(Deserialize)]
pub struct Page {
    page: Option<usize>,
    page_size: Option<usize>,
}
pub async fn orders(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let r = manager(&ctx)?.get(&id).await?;
            Ok(serde_json::to_value(
                r.engine
                    .execution_orders_page(page.page.unwrap_or(1), page.page_size.unwrap_or(20))
                    .await,
            )?)
        }
        .await,
    )
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Pause,
    Resume,
    Delete,
    Rename {
        name: String,
    },
    Configure {
        config: ExecutionConfig,
    },
    Strategy {
        strategy: StrategyDefinition,
    },
    ConfigureStrategy {
        config: ExecutionConfig,
        strategy: StrategyDefinition,
        note: Option<String>,
        expected_revision: Option<String>,
    },
    /// 只把当前策略版本里的费用表替换为服务端最新参考费用表，其它参数不动。
    RefreshFees,
    /// 只把当前策略版本里的交易日历替换为服务端全局活动日历（P3 自动派生 `p3-10m-`，B5 拒绝刷新），其它参数不动。
    RefreshCalendar,
    P3RunnerComparison {
        enabled: bool,
    },
    Confirm {
        condition_id: String,
    },
    Cancel {
        condition_id: String,
    },
    CancelAll,
    CloseAll,
    ClosePosition {
        position_id: String,
        volume: Option<i32>,
        reason: Option<String>,
        note: Option<String>,
    },
    ReconcileUnknownOrder {
        order_ref: String,
    },
    UpdateTradeRecord {
        trade_id: String,
        user_note: Option<String>,
        exit_reason: Option<String>,
    },
    CreateExecutionIncident {
        title: String,
        started_at: i64,
        ended_at: i64,
        note: Option<String>,
        #[serde(default)]
        order_refs: Vec<String>,
        #[serde(default)]
        position_ids: Vec<String>,
        #[serde(default)]
        trade_ids: Vec<String>,
    },
    UpdateExecutionAssessment {
        target_kind: AssessmentTargetKind,
        target_id: String,
        execution_class: ExecutionClass,
        evaluation_status: EvaluationStatus,
        incident_id: Option<String>,
        note: Option<String>,
    },
    SyncBrokerPositions,
}
pub async fn action(
    State(ctx): State<Arc<ServerContext>>,
    _: RequireAdmin,
    Path(id): Path<String>,
    Json(action): Json<Action>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let m = manager(&ctx)?;
            let r = m.get(&id).await?;
            let _control = r.control.lock().await;
            match action {
                Action::Pause => r.engine.pause(true).await?,
                Action::Resume => {
                    anyhow::ensure!(
                        !matches!(r.broker, BrokerClient::Disabled(_)),
                        "账户恢复失败，修复后须重启服务"
                    );
                    r.engine.registry.validate(&r.engine.definition().await)?;
                    r.engine.pause(false).await?;
                }
                Action::Delete => m.remove(&id).await?,
                Action::Rename { name } => m.rename(&id, name).await?,
                Action::ConfigureStrategy {
                    config,
                    strategy,
                    note,
                    expected_revision,
                } => {
                    // 费用表是服务端全局表：配置时一律对齐活动版本，避免套用旧预设。
                    let fees = ctx.fee_schedule.read().await.fees.clone();
                    let strategy =
                        n_core::trader::candidates::replace_fee_profile(&strategy, &fees)?
                            .map(|replacement| replacement.definition)
                            .unwrap_or(strategy);
                    r.engine
                        .configure_account(strategy, config, note, expected_revision.as_deref())
                        .await?
                }
                Action::Configure { config } => r.engine.update_config(config).await?,
                Action::RefreshFees => {
                    // 单实例兜底：对齐服务端当前活动的全局费用表，而不是编译内置表。
                    let fees = ctx.fee_schedule.read().await.fees.clone();
                    let n_core::trader::candidates::FeeProfileReplacement {
                        definition,
                        changed,
                        previous_fee_version,
                        fee_version,
                    } = n_core::trader::candidates::replace_fee_profile(
                        &r.engine.definition().await,
                        &fees,
                    )?
                    .ok_or_else(|| {
                        anyhow::anyhow!("该策略未冻结费用表，仅 P2/P3/P4/B5 等候选策略支持刷新")
                    })?;
                    if changed {
                        r.engine
                            .configure_strategy_with_note(
                                definition,
                                r.engine.get_config().await,
                                Some(format!(
                                    "刷新费用表：{} → {}",
                                    previous_fee_version.as_deref().unwrap_or("未知"),
                                    fee_version
                                )),
                            )
                            .await?;
                        *r.published.write().await = Default::default();
                    }
                    return Ok(json!({
                        "instance_id": id,
                        "refreshed": changed,
                        "previous_fee_version": previous_fee_version,
                        "fee_version": fee_version,
                        "strategy": r.engine.definition().await,
                    }));
                }
                Action::RefreshCalendar => {
                    let calendar = ctx.holiday_calendar.read().await.calendar.clone();
                    let n_core::trader::candidates::CalendarProfileReplacement {
                        definition,
                        changed,
                        previous_calendar_version,
                        calendar_version,
                    } = match n_core::trader::candidates::replace_calendar_profile(
                        &r.engine.definition().await,
                        &calendar,
                    )? {
                        n_core::trader::candidates::CalendarProfileOutcome::Replaced(r) => r,
                        n_core::trader::candidates::CalendarProfileOutcome::Frozen {
                            reason,
                            ..
                        } => return Err(anyhow::anyhow!("{reason}")),
                        n_core::trader::candidates::CalendarProfileOutcome::Missing => {
                            return Err(anyhow::anyhow!(
                                "该策略未冻结交易日历，仅 P2/P3/P4 等候选策略支持刷新"
                            ))
                        }
                    };
                    if changed {
                        r.engine
                            .configure_strategy_with_note(
                                definition,
                                r.engine.get_config().await,
                                Some(format!(
                                    "刷新交易日历：{} → {}",
                                    previous_calendar_version.as_deref().unwrap_or("未知"),
                                    calendar_version
                                )),
                            )
                            .await?;
                        *r.published.write().await = Default::default();
                    }
                    return Ok(json!({
                        "instance_id": id,
                        "refreshed": changed,
                        "previous_calendar_version": previous_calendar_version,
                        "calendar_version": calendar_version,
                        "strategy": r.engine.definition().await,
                    }));
                }
                Action::Strategy { strategy } => {
                    let fees = ctx.fee_schedule.read().await.fees.clone();
                    let strategy =
                        n_core::trader::candidates::replace_fee_profile(&strategy, &fees)?
                            .map(|replacement| replacement.definition)
                            .unwrap_or(strategy);
                    r.engine
                        .configure_account(strategy, r.engine.get_config().await, None, None)
                        .await?
                }
                Action::P3RunnerComparison { enabled } => {
                    r.engine.set_p3_runner_comparison(enabled).await?;
                    *r.published.write().await = Default::default();
                }
                Action::Confirm { condition_id } => {
                    anyhow::ensure!(
                        r.engine.confirm_open(&condition_id).await?,
                        "条件单不存在或无法确认"
                    );
                }
                Action::Cancel { condition_id } => {
                    anyhow::ensure!(
                        r.engine.cancel_condition(&condition_id).await?,
                        "条件单不存在或无法撤销"
                    );
                }
                Action::CancelAll => {
                    for c in r.engine.list_conditions().await {
                        let _ = r.engine.cancel_condition(&c.id).await?;
                    }
                    if let BrokerClient::Ctp(c) = &r.broker {
                        c.emergency_cancel_all().await?;
                    }
                }
                Action::CloseAll => {
                    let position_ids = r.engine.flatten_positions().await?;
                    *r.published.write().await = Default::default();
                    return Ok(
                        json!({"instance_id":id,"accepted":true,"position_ids":position_ids}),
                    );
                }
                Action::ClosePosition {
                    position_id,
                    volume,
                    reason,
                    note,
                } => {
                    anyhow::ensure!(
                        r.engine
                            .close_managed_position(&position_id, volume, reason, note)
                            .await?,
                        "持仓不存在、已经平仓或可平数量为零"
                    );
                    *r.published.write().await = Default::default();
                    let blocking_ref =
                        r.engine
                            .close_progress_for(&position_id)
                            .await
                            .and_then(|row| {
                                matches!(
                                    row["status"].as_str(),
                                    Some("waiting_ack" | "cancel_unconfirmed")
                                )
                                .then(|| row["order_ref"].as_str().map(str::to_owned))
                                .flatten()
                            });
                    let mut reconciled_unknown = false;
                    let mut reconcile_error = None;
                    if let (Some(order_ref), BrokerClient::Ctp(client)) = (blocking_ref, &r.broker)
                    {
                        match reconcile_unknown_order(&r, client, &order_ref).await {
                            Ok(changed) => {
                                reconciled_unknown = changed;
                                if changed {
                                    if let Err(error) = r.engine.drive().await {
                                        reconcile_error =
                                            Some(format!("旧委托已解除，但立即报单失败：{error}"));
                                    }
                                }
                            }
                            Err(error) => reconcile_error = Some(error.to_string()),
                        }
                    }
                    return Ok(json!({
                        "instance_id": id,
                        "accepted": true,
                        "reconciled_unknown": reconciled_unknown,
                        "reconcile_error": reconcile_error,
                        "close_progress": r.engine.close_progress_for(&position_id).await,
                    }));
                }
                Action::ReconcileUnknownOrder { order_ref } => {
                    let BrokerClient::Ctp(client) = &r.broker else {
                        anyhow::bail!("仅 CTP 柜台实例支持幽灵委托核销")
                    };
                    let changed = reconcile_unknown_order(&r, client, &order_ref).await?;
                    if changed {
                        r.engine.drive().await?;
                    }
                    return Ok(json!({
                        "instance_id": id,
                        "accepted": true,
                        "reconciled": changed,
                        "order_ref": order_ref,
                    }));
                }
                Action::UpdateTradeRecord {
                    trade_id,
                    user_note,
                    exit_reason,
                } => {
                    r.engine
                        .update_trade_record(&trade_id, user_note, exit_reason)
                        .await?;
                    *r.published.write().await = Default::default();
                }
                Action::CreateExecutionIncident {
                    title,
                    started_at,
                    ended_at,
                    note,
                    order_refs,
                    position_ids,
                    trade_ids,
                } => {
                    let incident = r
                        .engine
                        .create_execution_incident(
                            title,
                            started_at,
                            ended_at,
                            note,
                            order_refs,
                            position_ids,
                            trade_ids,
                        )
                        .await?;
                    *r.published.write().await = Default::default();
                    return Ok(serde_json::to_value(incident)?);
                }
                Action::UpdateExecutionAssessment {
                    target_kind,
                    target_id,
                    execution_class,
                    evaluation_status,
                    incident_id,
                    note,
                } => {
                    r.engine
                        .update_execution_assessment(
                            target_kind,
                            target_id,
                            execution_class,
                            evaluation_status,
                            incident_id,
                            note,
                        )
                        .await?;
                    *r.published.write().await = Default::default();
                }
                Action::SyncBrokerPositions => {
                    r.engine.sync_broker_positions().await?;
                    *r.published.write().await = Default::default();
                }
            }
            Ok(json!({"instance_id":id,"accepted":true}))
        }
        .await,
    )
}
#[derive(Deserialize)]
pub struct Interval {
    from: Option<i64>,
    to: Option<i64>,
}
pub async fn comparison(
    State(ctx): State<Arc<ServerContext>>,
    _: AuthDevice,
    Query(q): Query<Interval>,
) -> Json<ApiResponse<Value>> {
    response(
        async {
            let to = q.to.unwrap_or_else(|| chrono::Utc::now().timestamp());
            manager(&ctx)?
                .comparison(q.from.unwrap_or_else(|| to.saturating_sub(30 * 86400)), to)
                .await
        }
        .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    async fn call(
        router: &axum::Router,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(
                n_protocol::version::RELEASE_HEADER,
                n_protocol::CURRENT_SERVER_VERSION,
            )
            .header(n_protocol::version::API_HEADER, n_protocol::API_VERSION)
            .header("content-type", "application/json");
        if let Some(t) = token {
            request = request.header("authorization", format!("Bearer {t}"));
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    // Use the actual handshake, auth middleware and a loopback-only socket.
    async fn scoped_stream_roundtrip(router: axum::Router, ctx: &Arc<ServerContext>) {
        use futures_util::{SinkExt, StreamExt};
        use n_protocol::ws::WsClientMessage;
        use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/api/v2/ws", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        *ctx.trader_snapshot.write().await =
            n_protocol::trader_stream::SharedTraderSnapshot::from_value(
                json!({"history":[{"id":"must_not_leak"}]}),
            );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            for _ in 0..2 {
                let mut request = url.as_str().into_client_request().unwrap();
                for (key, value) in [
                    ("authorization", "Bearer read-test"),
                    ("X-Ntrend-Trader-Scoped", "1"),
                    (
                        n_protocol::version::RELEASE_HEADER,
                        n_protocol::CURRENT_SERVER_VERSION,
                    ),
                    (n_protocol::version::API_HEADER, n_protocol::API_VERSION),
                ] {
                    request.headers_mut().insert(key, value.parse().unwrap());
                }
                let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
                for enabled in [true, false] {
                    let msg = WsClientMessage::TraderSubscribe {
                        instances: if enabled {
                            vec!["default".into()]
                        } else {
                            vec![]
                        },
                        overview: vec![],
                    };
                    socket
                        .send(Message::Text(serde_json::to_string(&msg).unwrap()))
                        .await
                        .unwrap();
                    let next = socket.next().await.unwrap().unwrap();
                    assert_eq!(
                        serde_json::from_str::<Value>(next.to_text().unwrap()).unwrap()["topic"],
                        "trader.subscribed"
                    );
                    ctx.realtime_hub
                        .broadcast(1, "trader.heartbeat", json!({"revision":5}))
                        .await;
                    ctx.realtime_hub
                        .broadcast_kline(2, "kline.partial", "PB0", "15m", json!({"close":101}))
                        .await;
                    if enabled {
                        let next = socket.next().await.unwrap().unwrap();
                        assert_eq!(
                            serde_json::from_str::<Value>(next.to_text().unwrap()).unwrap()
                                ["topic"],
                            "trader.heartbeat"
                        );
                    }
                    let chart = socket.next().await.unwrap().unwrap();
                    assert_eq!(
                        serde_json::from_str::<Value>(chart.to_text().unwrap()).unwrap()["topic"],
                        "kline.partial"
                    );
                }
                socket.close(None).await.unwrap();
            }
        })
        .await
        .expect("subscription must not wait for a baseline frame");
        task.abort();
        *ctx.trader_snapshot.write().await = Default::default();
    }

    #[tokio::test]
    async fn http_routes_authenticate_and_legacy_config_always_targets_default() {
        let root =
            std::env::temp_dir().join(format!("ntrend-instance-api-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let db = n_core::storage::connect(&root.join("test.db"))
            .await
            .unwrap();
        for (token, role) in [("admin-test", "admin"), ("read-test", "standard")] {
            n_core::storage::repo::create_device(
                &db,
                token,
                token,
                &crate::auth::hash_token(token),
                role,
            )
            .await
            .unwrap();
        }
        let mut config = n_core::config::Config::default();
        config.data_source.primary_source = "offline".into();
        config.data_source.auto_spawn_bridge = false;
        let services = Arc::new(
            n_core::service::Services::new(db.clone(), config, root.join("config.json"))
                .await
                .unwrap(),
        );
        let ctx = ServerContext::new(
            db.clone(),
            services,
            root.clone(),
            crate::secrets::ServerSecrets::default(),
        );
        let manager = InstanceManager::open(
            db,
            root,
            ctx.execution_engine.clone(),
            ctx.execution_engine.registry.clone(),
        )
        .await
        .unwrap();
        ctx.instances.set(manager).ok().unwrap();
        let router = crate::api::build_router(ctx.clone());
        scoped_stream_roundtrip(router.clone(), &ctx).await;
        assert_eq!(
            call(
                &router,
                "GET",
                "/api/v2/trader/instances",
                None,
                Value::Null
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let create = json!({"name":"paper","account":{"id":"paper","name":"paper","kind":"paper","config":{"initial_balance":50000,"contracts":{}}},"copy_from":"default"});
        assert_eq!(
            call(
                &router,
                "POST",
                "/api/v2/trader/instances",
                Some("read-test"),
                create.clone()
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (status, result) = call(
            &router,
            "POST",
            "/api/v2/trader/instances",
            Some("admin-test"),
            create,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["success"], true);
        let id = result["data"]["instance_id"].as_str().unwrap();
        // Exercise the real authenticated route: large instance snapshots used
        // to ignore Accept-Encoding even though the legacy endpoint compressed.
        let runtime = ctx.instances.get().unwrap().get(id).await.unwrap();
        let fixture = json!({"instance_id":id,"health":{"ready":true},
            "conditions":vec![json!({"id":"condition","frozen":{
                "evidence":"immutable strategy evidence", "prices":[100,101,102]
            }});2000]});
        *runtime.published.write().await =
            n_protocol::trader_stream::SharedTraderSnapshot::from_value(fixture.clone());
        for encoding in ["identity", "gzip"] {
            let request = Request::builder()
                .uri(format!("/api/v2/trader/instances/{id}/snapshot"))
                .header(
                    n_protocol::version::RELEASE_HEADER,
                    n_protocol::CURRENT_SERVER_VERSION,
                )
                .header(n_protocol::version::API_HEADER, n_protocol::API_VERSION)
                .header("authorization", "Bearer read-test")
                .header("accept-encoding", encoding)
                .body(Body::empty())
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let compressed = response
                .headers()
                .get("content-encoding")
                .is_some_and(|v| v == "gzip");
            assert_eq!(compressed, encoding == "gzip");
            let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap();
            let bytes = if compressed {
                use std::io::Read;
                let mut decoded = Vec::new();
                flate2::read::GzDecoder::new(bytes.as_ref())
                    .read_to_end(&mut decoded)
                    .unwrap();
                assert!(bytes.len() * 10 < decoded.len());
                decoded
            } else {
                bytes.to_vec()
            };
            let decoded: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(decoded["data"], fixture);
        }
        *runtime.published.write().await =
            n_protocol::trader_stream::SharedTraderSnapshot::from_value(json!({
                "instance_id":id,"history_version":"abc","history":[{"id":"one","signal_evidence":{"id":12}}],
                "conditions":[{"id":"ended","state":"expired"},{"id":"a","state":"working"}]
            }));
        let (_, live) = call(
            &router,
            "GET",
            &format!("/api/v2/trader/instances/{id}/snapshot?live=1"),
            Some("read-test"),
            Value::Null,
        )
        .await;
        assert!(live["data"].get("history").is_none());
        assert_eq!(live["data"]["conditions"].as_array().unwrap().len(), 1);
        let path =
            format!("/api/v2/trader/instances/{id}/archive?kind=history&version=abc&indices=0");
        assert_eq!(
            call(&router, "GET", &path, None, Value::Null).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (_, page) = call(&router, "GET", &path, Some("read-test"), Value::Null).await;
        assert_eq!(page["data"]["items"][0]["signal_evidence"]["id"], 12);
        *runtime.published.write().await = Default::default();
        let (_, snapshot) = call(
            &router,
            "GET",
            &format!("/api/v2/trader/instances/{id}/snapshot"),
            Some("read-test"),
            Value::Null,
        )
        .await;
        assert_eq!(snapshot["data"]["instance_id"], id);
        assert_eq!(snapshot["data"]["account_kind"], "paper");
        assert_eq!(snapshot["data"]["paused"], true);
        let mut config = ctx.execution_engine.get_config().await;
        config.default_large_volume = 7;
        let (_, changed) = call(
            &router,
            "POST",
            "/api/v2/trader/config",
            Some("admin-test"),
            serde_json::to_value(config).unwrap(),
        )
        .await;
        assert_eq!(changed["success"], true);
        assert_eq!(
            ctx.execution_engine.get_config().await.default_large_volume,
            7
        );
        assert_eq!(
            ctx.instances
                .get()
                .unwrap()
                .get(id)
                .await
                .unwrap()
                .engine
                .get_config()
                .await
                .default_large_volume,
            2
        );
        let (_, list) = call(
            &router,
            "GET",
            "/api/v2/trader/instances",
            Some("read-test"),
            Value::Null,
        )
        .await;
        assert_eq!(list["data"]["instances"].as_array().unwrap().len(), 2);
        // No runtime tasks are spawned in this test: account setup and all
        // denied login paths remain entirely offline.
        let setup = json!({"name":"SimNow fixture","simnow":{"user_id":"123456","password":"fixture-password","td_front":"tcp://127.0.0.1:12345","app_id":"simnow_client_test","auth_code":"0000000000000000"}});
        let (_, created) = call(
            &router,
            "POST",
            "/api/v2/trader/instances",
            Some("admin-test"),
            setup.clone(),
        )
        .await;
        assert_eq!(created["success"], true, "{created}");
        let sim_id = created["data"]["instance_id"].as_str().unwrap();
        let path = format!("/api/v2/trader/instances/{sim_id}/connection");
        assert_eq!(
            call(&router, "GET", &path, Some("read-test"), Value::Null)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (_, settings) = call(&router, "GET", &path, Some("admin-test"), Value::Null).await;
        assert_eq!(settings["data"]["password_saved"], true);
        assert!(!settings.to_string().contains("fixture-password"));
        assert!(settings["data"].get("Password").is_none());
        assert!(settings["data"].get("AuthCode").is_none());
        let original = ctx.instances.get().unwrap().account(sim_id).await.unwrap();
        let (_, duplicate) = call(
            &router,
            "POST",
            "/api/v2/trader/instances",
            Some("admin-test"),
            setup.clone(),
        )
        .await;
        assert_eq!(duplicate["success"], false);
        assert_eq!(
            std::fs::read_dir(ctx.data_dir.join("ctp_credentials"))
                .unwrap()
                .count(),
            1
        );
        let login_path = format!("/api/v2/trader/instances/{sim_id}/login");
        assert_eq!(
            call(
                &router,
                "POST",
                &login_path,
                Some("read-test"),
                setup["simnow"].clone()
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let mut wrong = setup["simnow"].clone();
        wrong["user_id"] = json!("654321");
        assert_eq!(
            call(&router, "POST", &login_path, Some("admin-test"), wrong)
                .await
                .1["success"],
            false
        );
        let (_, paper_login) = call(
            &router,
            "POST",
            &format!("/api/v2/trader/instances/{id}/login"),
            Some("admin-test"),
            setup["simnow"].clone(),
        )
        .await;
        assert_eq!(paper_login["success"], false);
        assert!(ctx.ctp_sidecars.lock().await.is_empty());
        assert_eq!(
            serde_json::to_value(ctx.instances.get().unwrap().account(sim_id).await.unwrap())
                .unwrap(),
            serde_json::to_value(original).unwrap()
        );
        assert!(
            ctx.instances
                .get()
                .unwrap()
                .get(sim_id)
                .await
                .unwrap()
                .engine
                .paused()
                .await
        );
        let (_, catalog) = call(
            &router,
            "GET",
            "/api/v2/trader/instances",
            Some("read-test"),
            Value::Null,
        )
        .await;
        assert!(!catalog.to_string().contains("fixture-password"));

        // Overview before publisher emits returns overview_ready=false without touching raw snapshot.
        let (_, empty_ov) = call(
            &router,
            "GET",
            "/api/v2/trader/instances/overview",
            Some("read-test"),
            Value::Null,
        )
        .await;
        assert_eq!(empty_ov["success"], true);
        let rows = empty_ov["data"]["instances"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows
            .iter()
            .all(|row| row["overview_ready"] == false && row["account"].is_null()));

        // Populate r.published for the paper instance and verify strict whitelist projection & ids filter.
        let mut pub_snap = n_protocol::trader_stream::SharedTraderSnapshot::default();
        pub_snap.insert("_stream_id", json!("stream-paper-1"));
        pub_snap.insert("_revision", json!(7));
        pub_snap.insert("paused", json!(false));
        pub_snap.insert("bridge_online", json!(true));
        pub_snap.insert(
            "health",
            json!({ "ready": true, "sync_pending": false, "account_updated_at": 100.0 }),
        );
        pub_snap.insert("account", json!({ "balance": 200000.0, "available": 180000.0, "margin": 20000.0, "position_profit": 350.0, "updated_at": 100.0 }));
        pub_snap.insert(
            "broker_positions",
            json!([{ "instrument_id": "pb2611", "direction": "buy", "position": 2 }]),
        );
        pub_snap.insert("managed_positions", json!([
            { "id": "active-1", "instrument_id": "pb2611", "direction": "up", "volume": 2, "fill_price": 16000.0, "is_closed": false },
            { "id": "closed-1", "instrument_id": "pb2611", "direction": "up", "volume": 0, "fill_price": 15900.0, "is_closed": true }
        ]));
        pub_snap.insert(
            "position_quotes",
            json!({ "PB2611": { "price": 16050.0, "timestamp": 100, "valid": true } }),
        );
        pub_snap.insert(
            "statistics",
            json!({ "total_trades": 5, "today_closed_count": 2 }),
        );
        pub_snap.insert("history", json!([{ "id": "should-not-appear" }]));
        pub_snap.insert("conditions", json!([{ "id": "cond-should-not-appear" }]));
        *ctx.instances
            .get()
            .unwrap()
            .get(id)
            .await
            .unwrap()
            .published
            .write()
            .await = pub_snap;

        let (_, filtered_ov) = call(
            &router,
            "GET",
            &format!("/api/v2/trader/instances/overview?ids={id}"),
            Some("read-test"),
            Value::Null,
        )
        .await;
        let filtered_rows = filtered_ov["data"]["instances"].as_array().unwrap();
        assert_eq!(filtered_rows.len(), 1);
        let row = &filtered_rows[0];
        assert_eq!(row["overview_ready"], true);
        assert_eq!(row["_stream_id"], "stream-paper-1");
        assert_eq!(row["_revision"], 7);
        assert_eq!(row["trading_environment"], "paper");
        assert_eq!(row["statistics"]["today_closed_count"], 2);
        assert_eq!(row["managed_positions"].as_array().unwrap().len(), 1);
        assert_eq!(row["managed_positions"][0]["id"], "active-1");
        assert!(row.get("history").is_none());
        assert!(row.get("conditions").is_none());
        assert!(row.get("strategy_diagnostics").is_none());
    }
}
