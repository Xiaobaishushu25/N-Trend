use crate::realtime::RealtimeHub;
use crate::secrets::ServerSecrets;
use n_core::sea_orm::DatabaseConnection;
use n_core::service::Services;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};

pub struct ServerContext {
    pub spec_refresh: tokio::sync::Notify,
    pub db: DatabaseConnection,
    pub(crate) device_activity: crate::auth::DeviceActivity,
    pub services: Arc<Services>,
    pub review: Arc<n_core::review::ReviewEngine>,
    pub data_dir: PathBuf,
    pub secrets: Arc<RwLock<ServerSecrets>>,
    pub realtime_hub: Arc<RealtimeHub>,
    pub event_seq: AtomicU64,
    pub start_time: Instant,
    pub is_shutting_down: AtomicBool,
    #[allow(dead_code)]
    pub trigger_email_scheduled: Mutex<HashSet<i64>>,
    /// Serialize fallback registration and Outbox retry across instances.
    pub execution_registration_lock: Mutex<()>,
    pub last_refresh: RwLock<Option<chrono::NaiveDateTime>>,
    pub last_scan: RwLock<Option<chrono::NaiveDateTime>>,
    /// Order automatic snapshots and symbol deltas on the realtime stream.
    pub(crate) scan_publication: Mutex<()>,
    pub scheduler_running: AtomicBool,
    pub execution_engine: Arc<n_core::trader::ExecutionEngine>,
    /// Serialize global fee-schedule updates (persist + fan-out) across admins.
    pub fee_schedule_update: Mutex<()>,
    /// Active server-wide fee schedule; immutable versions live in SQLite and
    /// this is the hot copy used for updates and the settings screen.
    pub fee_schedule: RwLock<n_core::trader::fee_schedule::FeeSchedule>,
    /// Serialize global holiday-calendar updates (persist + optional fan-out).
    pub holiday_calendar_update: Mutex<()>,
    /// Active server-wide holiday calendar; immutable versions live in SQLite.
    pub holiday_calendar: RwLock<n_core::trader::holiday_calendar::HolidayCalendarRecord>,
    pub instances: tokio::sync::OnceCell<Arc<n_core::trader::instances::InstanceManager>>,
    pub ctp_sidecars: Mutex<std::collections::HashMap<String, crate::ctp_sidecar::CtpSidecar>>,
    pub ctp_login_control: Mutex<()>,
    pub trader_snapshot: RwLock<n_protocol::trader_stream::SharedTraderSnapshot>,
    pub backup_download: Arc<tokio::sync::Semaphore>,
    pub(crate) history_cache: crate::instance_runtime::HistoryCache,
    /// 实例级行情健康：把"桥接登录成功"和"行情真的在推"分开观测。
    pub market_watch: crate::market_watch::MarketWatch,
    /// 行情源分级与自动切换：配置快照 + 状态机 + 逐合约判定（单向推送入场阻断）。
    pub quote_route: crate::quote_route::RouteRuntime,
}

impl ServerContext {
    pub fn new(
        db: DatabaseConnection,
        services: Arc<Services>,
        data_dir: PathBuf,
        secrets: ServerSecrets,
    ) -> Arc<Self> {
        Self::new_with_review(db.clone(), db, services, data_dir, secrets)
    }

    pub fn new_with_review(
        db: DatabaseConnection,
        review_db: DatabaseConnection,
        services: Arc<Services>,
        data_dir: PathBuf,
        secrets: ServerSecrets,
    ) -> Arc<Self> {
        let realtime_hub = Arc::new(RealtimeHub::new());
        let trader_client = n_core::trader::CtpTraderClient::for_port(8766);
        let instance_dir =
            n_core::trader::instances::migrate_default(&data_dir).unwrap_or_else(|e| {
                tracing::error!("交易状态迁移失败: {e:#}");
                data_dir.join("trader_instances/default")
            });
        let config_path = instance_dir.join("trader_config.json");
        let mut config_error = None;
        let initial_config = if config_path.exists() {
            match std::fs::read_to_string(&config_path) {
                Ok(content) => {
                    match serde_json::from_str::<n_core::trader::ExecutionConfig>(&content) {
                        Ok(cfg) => {
                            tracing::info!(
                                "💾 成功从磁盘加载交易执行配置: {}",
                                config_path.display()
                            );
                            cfg
                        }
                        Err(e) => {
                            config_error = Some(format!("解析交易配置失败，禁止交易: {e}"));
                            n_core::trader::ExecutionConfig::default()
                        }
                    }
                }
                Err(e) => {
                    config_error = Some(format!("读取交易配置失败，禁止交易: {e}"));
                    n_core::trader::ExecutionConfig::default()
                }
            }
        } else {
            n_core::trader::ExecutionConfig::default()
        };

        let mut engine = n_core::trader::ExecutionEngine::with_config_path(
            trader_client,
            initial_config,
            Some(config_path),
        );
        if let Some(error) = config_error {
            engine.disable_loading(error);
        }
        let execution_engine = Arc::new(engine);
        let quote_route = crate::quote_route::RouteRuntime::new(Some(&data_dir));
        Arc::new(Self {
            review: Arc::new(n_core::review::ReviewEngine::new(review_db)),
            db,
            device_activity: Default::default(),
            services,
            data_dir,
            secrets: Arc::new(RwLock::new(secrets)),
            realtime_hub,
            event_seq: AtomicU64::new(1),
            start_time: Instant::now(),
            is_shutting_down: AtomicBool::new(false),
            trigger_email_scheduled: Mutex::new(HashSet::new()),
            execution_registration_lock: Mutex::new(()),
            last_refresh: RwLock::new(None),
            last_scan: RwLock::new(None),
            scan_publication: Mutex::new(()),
            scheduler_running: AtomicBool::new(true),
            execution_engine,
            fee_schedule_update: Mutex::new(()),
            fee_schedule: RwLock::new(n_core::trader::fee_schedule::FeeSchedule::builtin()),
            holiday_calendar_update: Mutex::new(()),
            holiday_calendar: RwLock::new(
                n_core::trader::holiday_calendar::HolidayCalendarRecord::builtin(),
            ),
            instances: tokio::sync::OnceCell::new(),
            ctp_sidecars: Mutex::new(std::collections::HashMap::new()),
            ctp_login_control: Mutex::new(()),
            spec_refresh: tokio::sync::Notify::new(),
            trader_snapshot: RwLock::default(),
            backup_download: Arc::new(tokio::sync::Semaphore::new(1)),
            history_cache: Default::default(),
            market_watch: crate::market_watch::MarketWatch::new(),
            quote_route,
        })
    }

    pub fn next_event_seq(&self) -> u64 {
        self.event_seq.fetch_add(1, Ordering::SeqCst)
    }

    pub fn uptime_secs(&self) -> u64 {
        self.start_time.elapsed().as_secs()
    }
}
