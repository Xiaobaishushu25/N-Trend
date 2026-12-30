mod api;
mod auth;
mod cli;
mod ctp_login;
mod ctp_sidecar;
mod daily_backup;
mod instance_runtime;
mod lock;
mod market_watch;
#[cfg(any(target_os = "linux", test))]
mod memory;
mod quote_route;
mod realtime;
mod runtime;
mod secrets;
mod state;
mod trader_view;

use chrono::Local;
use lock::ProcessLock;
use n_core::config::Config;
use n_core::service::Services;
use n_core::storage;
use secrets::ServerSecrets;
use state::ServerContext;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing_subscriber::prelude::*;

#[derive(Clone, Debug)]
struct LocalTime;

impl tracing_subscriber::fmt::time::FormatTime for LocalTime {
    fn format_time(&self, w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        write!(w, "{}", Local::now().format("%Y-%m-%d %H:%M:%S%.3f"))
    }
}

fn log_filter(level: &str) -> tracing_subscriber::EnvFilter {
    if std::env::var("RUST_LOG").is_ok() {
        return tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    }
    // market_trace 是逐品种 K 线诊断（KLINE_TRACE/SOURCE/ANOMALY/PIPELINE），
    // 默认关闭；需要时用 RUST_LOG=...,market_trace=info 临时打开，不必重新编译。
    // audit=info 让审计台账不受全局级别影响：即使日志调成 warn，状态变更仍要留档。
    let base = format!(
        "{level},audit=info,market_trace=warn,sqlx=warn,sqlx::query=error,sea-orm=warn,sea_orm=warn,hyper=warn,reqwest=warn,rustls=warn,h2=warn,tower_http=warn"
    );
    tracing_subscriber::EnvFilter::try_new(&base)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sqlx=warn,sea-orm=warn"))
}

fn peek_log_level(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("log")?.get("level")?.as_str().map(|s| s.to_string())
}

fn resolve_data_dir() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--data-dir" {
            if let Some(v) = args.next() {
                return PathBuf::from(v);
            }
        }
        if a.starts_with("--data-dir=") {
            return PathBuf::from(a.trim_start_matches("--data-dir="));
        }
    }
    if let Ok(v) = std::env::var("NTREND_DATA_DIR").or_else(|_| std::env::var("DATA_DIR")) {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from("./data")
}

fn resolve_listen_addr() -> SocketAddr {
    let mut args = std::env::args().skip(1);
    let mut host = "127.0.0.1".to_string();
    let mut port = 8081u16;

    while let Some(a) = args.next() {
        if a == "--port" {
            if let Some(v) = args.next() {
                if let Ok(p) = v.parse::<u16>() {
                    port = p;
                }
            }
        } else if a == "--host" {
            if let Some(v) = args.next() {
                host = v;
            }
        }
    }

    if let Ok(v) = std::env::var("NTREND_LISTEN_ADDR").or_else(|_| std::env::var("BIND_ADDR")) {
        if let Ok(addr) = v.parse::<SocketAddr>() {
            return addr;
        }
    }

    format!("{host}:{port}")
        .parse()
        .unwrap_or_else(|_| "127.0.0.1:8081".parse().unwrap())
}

fn print_help() {
    println!(
        r#"ntrend-server (n-headless) - ntrend 权威服务端
用法:
  cargo run -p n-headless -- --data-dir ./data
  cargo run -p n-headless -- --data-dir /opt/ntrend/data --host 127.0.0.1 --port 8081
  cargo run -p n-headless -- --data-dir ./data --check-integrity
  cargo run -p n-headless -- --data-dir ./data --repair-integrity
  n-headless --export-execution-state ./data/trader_instances/default/trader_execution.json
"#
    );
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    cli::validate_args(std::env::args().skip(1))?;
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(());
    }
    let mut args = std::env::args_os().skip(1);
    if let Some(path) = args
        .find(|arg| arg == "--export-execution-state")
        .and_then(|_| args.next())
    {
        use std::io::Write;
        let mut output = std::io::BufWriter::new(std::io::stdout().lock());
        n_core::trader::execution::write_execution_state(Path::new(&path), &mut output)?;
        output.flush()?;
        return Ok(());
    }

    let data_dir = resolve_data_dir();
    std::fs::create_dir_all(&data_dir)?;
    let db_path = data_dir.join("ntrend.db");
    anyhow::ensure!(
        !data_dir.join("signal-v3-migration-in-progress").exists(),
        "incomplete data migration; inspect the archive before restarting"
    );
    let config_path = data_dir.join("config.json");
    let peek_level = peek_log_level(&config_path).unwrap_or_else(|| "info".to_string());
    init_logging(&data_dir, &peek_level)?;

    // 获取单实例排他进程锁，避免两个进程同时读写 SQLite WAL
    let _process_lock = ProcessLock::acquire(&data_dir)?;

    tracing::info!(
        "🚀 ntrend-server v{} 启动 | 数据目录: {}",
        env!("CARGO_PKG_VERSION"),
        data_dir.display()
    );
    tracing::info!(
        target: "audit",
        event = "startup",
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        "服务启动"
    );

    let db = storage::connect(&db_path).await?;
    if n_core::storage::repo::get_setting(&db, "signal_v3_prepared")
        .await?
        .as_deref()
        != Some("1")
    {
        use n_core::sea_orm::{ConnectionTrait, DbBackend, Statement};
        let count = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT count(*) AS n FROM pattern_events".to_string(),
            ))
            .await?
            .unwrap()
            .try_get::<i64>("", "n")?;
        anyhow::ensure!(
            count == 0,
            "legacy signal database requires the offline v3 migration; nothing was deleted"
        );
        n_core::storage::repo::set_settings(
            &db,
            &std::collections::HashMap::from([
                ("signal_generation".into(), uuid::Uuid::new_v4().to_string()),
                ("signal_v3_prepared".into(), "1".into()),
            ]),
        )
        .await?;
    }

    // 命令行单次维护动作（兼容原有 CLI）
    if std::env::args().any(|a| a == "--check-integrity") {
        let symbols = n_core::storage::repo::list_symbols(&db, true).await?;
        println!("\n=== Raw 5m 数据完整性体检报告 ===\n");
        for s in &symbols {
            let report =
                n_core::integrity::RawDataIntegrityChecker::inspect_symbol(&db, &s.code, 1000)
                    .await?;
            println!("{}", report.format_summary());
        }
        return Ok(());
    }

    if std::env::args().any(|a| a == "--repair-integrity") {
        let config = Config::load(&config_path, &db).await?;
        let services = Arc::new(Services::new(db.clone(), config, config_path.clone()).await?);
        println!("\n=== 启动 Raw 5m 数据缺洞自愈修复管道 ===\n");
        let results = services.repair_all_symbols_integrity().await?;
        for r in &results {
            if r.initial_missing > 0 {
                println!(
                    "🛠️ [{}] 初始缺失: {} 根 | 修复: {} 根 | 剩余: {} 根 | 结果: {}",
                    r.symbol, r.initial_missing, r.repaired_count, r.remaining_missing, r.message
                );
            }
        }
        return Ok(());
    }

    let mut config = Config::load(&config_path, &db).await?;
    let mut secrets = ServerSecrets::load_or_create(&data_dir)?;

    // 自动兼容与同步密码（若 config 中有密码而 secrets 中为空，迁移至 secrets）
    let mut secrets_need_save = false;
    if !config.data_source.tq_password.is_empty() && secrets.tq_password.is_empty() {
        secrets.tq_password = config.data_source.tq_password.clone();
        secrets_need_save = true;
    }
    if !config.email.smtp_password.is_empty() && secrets.smtp_password.is_empty() {
        secrets.smtp_password = config.email.smtp_password.clone();
        secrets_need_save = true;
    }
    if secrets_need_save {
        let _ = secrets.save(&data_dir);
    }

    // 确保运行时 config 具备 secrets 中的真实密码
    if config.data_source.tq_password.is_empty() && !secrets.tq_password.is_empty() {
        config.data_source.tq_password = secrets.tq_password.clone();
    }
    if config.email.smtp_password.is_empty() && !secrets.smtp_password.is_empty() {
        config.email.smtp_password = secrets.smtp_password.clone();
    }

    let chart_db = storage::connect_chart_reader(&db_path).await?;
    let review_db = storage::connect_review_pool(&db_path).await?;
    let services = Arc::new(
        Services::new(db.clone(), config.clone(), config_path.clone())
            .await?
            .with_chart_reader(chart_db),
    );

    if n_core::storage::repo::get_setting(&db, "signal_origin")
        .await?
        .as_deref()
        == Some("historical_rebuild")
    {
        services.rebuild_events().await?;
        n_core::storage::repo::set_settings(
            &db,
            &std::collections::HashMap::from([("signal_origin".into(), "live".into())]),
        )
        .await?;
    }

    // 启动天勤 Python Sidecar（若已配置自动拉起）
    if config.data_source.auto_spawn_bridge {
        let _ = n_core::process::SidecarManager::start(&config.data_source).await;
    }

    // 初始化全局上下文
    let ctx = ServerContext::new_with_review(db, review_db, services, data_dir, secrets);

    // 费用表是服务端全局版本库：启动时把活动版本读入内存。
    match n_core::trader::fee_schedule::load_active(&ctx.db).await {
        Ok(schedule) => {
            tracing::info!("费用表已加载: {}", schedule.version());
            *ctx.fee_schedule.write().await = schedule;
        }
        Err(error) => tracing::warn!("费用表加载失败，暂用内置参考: {error:#}"),
    }

    // 节假日交易日历同样由服务端全局版本库管理，不在启动时静默改写已有实例。
    match n_core::trader::holiday_calendar::load_active(&ctx.db).await {
        Ok(record) => {
            tracing::info!("全局交易日历已加载: {}", record.version());
            *ctx.holiday_calendar.write().await = record;
        }
        Err(error) => tracing::warn!("全局交易日历加载失败，暂用内置参考: {error:#}"),
    }

    n_core::trader::instances::migrate_default(&ctx.data_dir)?;
    let instances = n_core::trader::instances::InstanceManager::open(
        ctx.db.clone(),
        ctx.data_dir.clone(),
        ctx.execution_engine.clone(),
        ctx.execution_engine.registry.clone(),
    )
    .await?;
    ctx.instances
        .set(instances)
        .map_err(|_| anyhow::anyhow!("策略实例管理器已初始化"))?;

    // CTP 生命周期独立于天勤的连通状态；后台拉起，不以柜台登录阻塞 HTTP 启动。
    let default_account = ctx.instances.get().unwrap().account("default").await?;
    let default_sidecar = match default_account.kind {
        n_core::trader::instances::AccountKind::Ctp {
            port,
            broker_id,
            user_id,
            credential_ref: Some(reference),
        } => ctp_sidecar::CtpSidecar::start_account(
            config.data_source.python_path.as_deref(),
            port,
            ctx.data_dir
                .join("ctp_credentials")
                .join(format!("{reference}.json")),
            ctx.data_dir.join("trader_instances/default/flow_ctp"),
            broker_id,
            user_id,
        ),
        _ => ctp_sidecar::CtpSidecar::start(config.data_source.python_path.as_deref()),
    };
    match default_sidecar {
        Ok(sidecar) => {
            ctx.ctp_sidecars
                .lock()
                .await
                .insert("default".into(), sidecar);
        }
        Err(error) => tracing::warn!("CTP 自动启动不可用: {error:#}"),
    }

    // 启动后台运行时任务（调度器、实时现价轮询、天勤闭合事件消费）
    let close_scan_mode = ctx.services.scheduler_config().await.close_scan_mode;
    let execution_pool = runtime::ExecutionPool::new()?;
    runtime::spawn_runtime_tasks(ctx.clone(), close_scan_mode, execution_pool.handle());
    api::instrument_specs::spawn(ctx.clone());
    #[cfg(target_os = "linux")]
    memory::spawn(&ctx);
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            while !ctx.is_shutting_down.load(std::sync::atomic::Ordering::Relaxed) {
                let tq = ctx.services.data_source.tq_client().await;
                if ctx.services.data_source.tq_is_available()
                    && n_core::fetch::MarketDataSource::is_healthy(&tq).await
                {
                    if let Err(e) = n_core::storage::actual::cycle(&ctx.db, &tq).await {
                        tracing::warn!("实际合约同步失败: {e:#}");
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }
    daily_backup::spawn(&ctx);
    // 实例级行情观测：轮询每个 CTP 桥接的 /market/health，与实例消费时间合并判定。
    market_watch::spawn_bridge_poller(ctx.clone());

    // 构建 Axum REST API 与 WebSocket 路由
    let router = api::build_router(ctx.clone());
    let listen_addr = resolve_listen_addr();
    let listener = tokio::net::TcpListener::bind(listen_addr).await?;

    tracing::info!(
        "🌐 ntrend-server 服务就绪，监听地址: http://{}",
        listen_addr
    );

    let shutdown_ctx = ctx.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown_ctx
                .is_shutting_down
                .store(true, std::sync::atomic::Ordering::Release);
            tracing::info!("🛑 收到终止信号，正在优雅关闭服务...");
        })
        .await?;

    for (_, sidecar) in ctx.ctp_sidecars.lock().await.drain() {
        sidecar.stop().await;
    }
    ctx.quote_route.flush_stats();
    n_core::process::SidecarManager::stop();
    tracing::info!("👋 ntrend-server 已完全退出");
    tracing::info!(target: "audit", event = "shutdown", "服务退出");
    Ok(())
}

/// 审计台账的日志 target。带这个 target 的记录只落 ntrend.audit.log，
/// 不进主日志，也不受日志级别过滤（级别再高也保留状态变更）。
pub const AUDIT_TARGET: &str = "audit";

fn init_logging(dir: &Path, level: &str) -> anyhow::Result<()> {
    use tracing_subscriber::filter::FilterFn;
    use tracing_subscriber::Layer;

    std::fs::create_dir_all(dir)?;
    prune_application_logs(
        dir,
        "ntrend.log.",
        std::time::Duration::from_secs(14 * 24 * 3600),
        512 * 1024 * 1024,
    );
    prune_application_logs(
        dir,
        "ntrend.audit.log.",
        std::time::Duration::from_secs(90 * 24 * 3600),
        64 * 1024 * 1024,
    );
    let file_appender = tracing_appender::rolling::daily(dir, "ntrend.log");
    let (file_writer, guard) = tracing_appender::non_blocking(file_appender);
    std::mem::forget(guard);
    // 审计台账：只记状态变更（启停、行情源切换、连接建断、成交回报），
    // 一天几十到几百行，单独保留 90 天，回答"什么时候发生了什么"。
    let audit_appender = tracing_appender::rolling::daily(dir, "ntrend.audit.log");
    let (audit_writer, audit_guard) = tracing_appender::non_blocking(audit_appender);
    std::mem::forget(audit_guard);

    let filter = log_filter(level);
    let console = tracing_subscriber::fmt::layer()
        .with_timer(LocalTime)
        .with_target(false)
        .with_writer(std::io::stdout)
        .with_filter(FilterFn::new(|meta| meta.target() != AUDIT_TARGET));
    let file = tracing_subscriber::fmt::layer()
        .with_timer(LocalTime)
        .with_target(false)
        .with_ansi(false)
        .with_writer(file_writer)
        .with_filter(FilterFn::new(|meta| meta.target() != AUDIT_TARGET));
    let audit = tracing_subscriber::fmt::layer()
        .with_timer(LocalTime)
        .with_target(false)
        .with_ansi(false)
        .with_writer(audit_writer)
        .with_filter(FilterFn::new(|meta| meta.target() == AUDIT_TARGET));
    tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .with(file)
        .with(audit)
        .init();
    Ok(())
}

fn prune_application_logs(dir: &Path, prefix: &str, max_age: std::time::Duration, max_bytes: u64) {
    let now = std::time::SystemTime::now();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut logs = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(prefix) {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            Some((entry.path(), metadata.modified().ok()?, metadata.len()))
        })
        .collect::<Vec<_>>();
    logs.sort_by_key(|(_, modified, _)| *modified);
    logs.retain(|(path, modified, _)| {
        if now.duration_since(*modified).is_ok_and(|age| age > max_age) {
            let _ = std::fs::remove_file(path);
            false
        } else {
            true
        }
    });
    let mut total = logs.iter().map(|(_, _, bytes)| *bytes).sum::<u64>();
    for (path, _, bytes) in logs {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
}
