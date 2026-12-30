//! SQLite-backed instance registry; all order state remains isolated on disk.
use super::{broker::*, model::ReceivedExecutionQuote, signal_trace, strategy::*, *};
use crate::{
    sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement},
    storage::repo,
};
use anyhow::{ensure, Context, Result};
use futures_util::TryStreamExt;
use n_protocol::review::{
    ReviewInstanceBatchResponse, ReviewInstanceOverviewResponse, ReviewInstanceSummaryResponse,
    ReviewSignalInstances, SignalRef,
};
use n_protocol::trader_stream::SharedTraderSnapshot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, RwLock};

#[path = "instance_comparison.rs"]
mod comparison;

pub const DEFAULT_INSTANCE: &str = "default";
const REGISTRY_KEY: &str = "trader_instance_registry_v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountKind {
    Ctp {
        port: u16,
        broker_id: String,
        user_id: String,
        credential_ref: Option<String>,
    },
    Paper {
        config: PaperConfig,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountDefinition {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: AccountKind,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceDefinition {
    pub id: String,
    pub name: String,
    pub account_id: String,
    pub created_at: i64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Catalog {
    accounts: BTreeMap<String, AccountDefinition>,
    instances: BTreeMap<String, InstanceDefinition>,
}
#[derive(Debug, Default)]
pub struct QuoteBatch {
    pub batch_id: u64,
    pub received: Option<std::time::Instant>,
    pub enqueued: Option<std::time::Instant>,
    pub dispatch_elapsed: std::time::Duration,
    pub events: Vec<ReceivedExecutionQuote>,
    pub checkpoint: Option<i64>,
}

pub struct InstanceRuntime {
    pub definition: InstanceDefinition,
    pub account: AccountDefinition,
    pub engine: Arc<ExecutionEngine>,
    pub broker: BrokerClient,
    pub control: Mutex<()>,
    pub published: RwLock<SharedTraderSnapshot>,
    pub snapshot: RwLock<Value>,
    pub error: RwLock<Option<String>>,
    pub runtime_error: RwLock<Option<String>>,
    pub quote_tx: tokio::sync::mpsc::Sender<QuoteBatch>,
    pub quote_rx: Mutex<Option<tokio::sync::mpsc::Receiver<QuoteBatch>>>,
    pub dropped_ticks: std::sync::atomic::AtomicU64,
    pub dropped_batches: std::sync::atomic::AtomicU64,
    pub quote_gap: Mutex<HashMap<String, i64>>,
}
pub struct InstanceManager {
    db: DatabaseConnection,
    root: PathBuf,
    catalog: Mutex<Catalog>,
    runtimes: RwLock<BTreeMap<String, Arc<InstanceRuntime>>>,
    // Cache only successful samples; SQLite remains the source of truth.
    equity_sampled_minutes: RwLock<HashMap<String, i64>>,
    pub registry: Arc<StrategyRegistry>,
    comparisons: Arc<comparison::Comparisons>,
    /// 复盘「信号 × 实例」只读索引；不参与交易状态，仅缓存展示所需字段。
    trace_cache: Arc<signal_trace::TraceCache>,
}

/// A completion marker is written only after validating and backing up all old files.
pub fn migrate_default(root: &Path) -> Result<PathBuf> {
    let dest = root.join("trader_instances").join(DEFAULT_INSTANCE);
    std::fs::create_dir_all(&dest)?;
    if dest.join("migration_complete.json").exists() {
        return Ok(dest);
    }
    let legacy_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("trader_execution.lock"))?;
    legacy_lock
        .try_lock()
        .context("旧执行状态正在使用，禁止迁移")?;
    let backup = root.join("legacy-trader-backup");
    std::fs::create_dir_all(&backup)?;
    for name in [
        "trader_config.json",
        "trader_execution.json",
        "strategy_comparison.jsonl",
        "overnight_snapshots.jsonl",
        "overnight_tracking.jsonl",
        "overnight_attribution.jsonl",
    ] {
        let source = root.join(name);
        if !source.exists() {
            continue;
        }
        let bytes = std::fs::read(&source)?;
        if name == "trader_execution.json" {
            ExecutionEngine::validate_saved_state(&bytes).context("旧执行状态损坏，迁移已停止")?;
        }
        if name == "trader_config.json" {
            let config: ExecutionConfig =
                serde_json::from_slice(&bytes).context("旧执行配置损坏，迁移已停止")?;
            ExecutionEngine::validate_config(&config)?;
        }
        let saved = backup.join(name);
        if saved.exists() {
            ensure!(
                std::fs::read(&saved)? == bytes,
                "旧状态与迁移备份不同，须先核对恢复"
            );
        } else {
            std::fs::copy(&source, &saved)?;
        }
        std::fs::copy(&source, dest.join(name))?;
    }
    atomic_write(
        &dest.join("migration_complete.json"),
        &json!({"version":1,"completed_at":chrono::Utc::now().timestamp()}),
    )?;
    Ok(dest)
}
impl InstanceManager {
    pub async fn open(
        db: DatabaseConnection,
        root: PathBuf,
        default: Arc<ExecutionEngine>,
        registry: Arc<StrategyRegistry>,
    ) -> Result<Arc<Self>> {
        db.execute(Statement::from_string(DbBackend::Sqlite,"CREATE TABLE IF NOT EXISTS trader_equity (instance_id TEXT NOT NULL, timestamp INTEGER NOT NULL, equity REAL NOT NULL, margin REAL NOT NULL, fees REAL, quality TEXT, trading_day TEXT, PRIMARY KEY(instance_id,timestamp))".to_string())).await?;
        let mut catalog = match repo::get_setting(&db, REGISTRY_KEY).await? {
            Some(s) => serde_json::from_str::<Catalog>(&s)?,
            None => Catalog::default(),
        };
        if !catalog.instances.contains_key(DEFAULT_INSTANCE) {
            let account_identity = default.account_identity().await;
            let identity = account_identity
                .as_deref()
                .and_then(|account| account.split_once(':'));
            let (broker, user) = identity.unwrap_or(("", ""));
            catalog.accounts.insert(
                "default".into(),
                AccountDefinition {
                    id: "default".into(),
                    name: "原实盘账户".into(),
                    kind: AccountKind::Ctp {
                        port: 8766,
                        broker_id: broker.into(),
                        user_id: user.into(),
                        credential_ref: None,
                    },
                },
            );
            catalog.instances.insert(
                DEFAULT_INSTANCE.into(),
                InstanceDefinition {
                    id: DEFAULT_INSTANCE.into(),
                    name: "现有 N 字形策略".into(),
                    account_id: "default".into(),
                    created_at: chrono::Utc::now().timestamp(),
                },
            );
        }
        let m = Arc::new(Self {
            db,
            root,
            catalog: Mutex::new(catalog),
            runtimes: RwLock::new(BTreeMap::new()),
            equity_sampled_minutes: RwLock::new(HashMap::new()),
            comparisons: Arc::new(comparison::Comparisons::default()),
            registry,
            trace_cache: Arc::new(signal_trace::TraceCache::default()),
        });
        let c = m.catalog.lock().await.clone();
        m.persist(&c).await?;
        for d in c.instances.values() {
            let account = c
                .accounts
                .get(&d.account_id)
                .context("策略实例引用了不存在的账户")?
                .clone();
            let runtime = if d.id == DEFAULT_INSTANCE {
                default.bind(&account.id, &d.id).await?;
                default.quote_routing().await;
                let (quote_tx, quote_rx) = tokio::sync::mpsc::channel(64);
                Arc::new(InstanceRuntime {
                    control: Mutex::new(()),
                    quote_tx,
                    quote_rx: Mutex::new(Some(quote_rx)),
                    dropped_ticks: Default::default(),
                    dropped_batches: Default::default(),
                    quote_gap: Mutex::new(HashMap::new()),
                    definition: d.clone(),
                    account,
                    engine: default.clone(),
                    broker: default.broker_client(),
                    published: RwLock::default(),
                    snapshot: RwLock::new(Value::Null),
                    error: RwLock::new(None),
                    runtime_error: RwLock::new(None),
                })
            } else {
                match m.load_runtime(d.clone(), account.clone(), None, None).await {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        m.blocked_runtime(
                            d.clone(),
                            account,
                            format!("账户恢复失败，请修复状态后重启: {e:#}"),
                        )
                        .await
                    }
                }
            };
            if let (
                AccountKind::Ctp {
                    broker_id, user_id, ..
                },
                BrokerClient::Ctp(client),
            ) = (&runtime.account.kind, &runtime.broker)
            {
                if !user_id.is_empty() {
                    client.expect_identity(broker_id, user_id);
                }
            }
            m.runtimes.write().await.insert(d.id.clone(), runtime);
        }
        m.validate_catalog(&c)?;
        Ok(m)
    }
    async fn blocked_runtime(
        &self,
        d: InstanceDefinition,
        account: AccountDefinition,
        reason: String,
    ) -> Arc<InstanceRuntime> {
        let broker = BrokerClient::Disabled(reason.clone());
        let config = ExecutionConfig {
            mode: ExecutionMode::MonitorOnly,
            ..Default::default()
        };
        let mut engine = ExecutionEngine::with_config_path(
            broker.clone(),
            config,
            Some(
                self.root
                    .join("trader_instances")
                    .join(&d.id)
                    .join("trader_config.json"),
            ),
        );
        engine.registry = self.registry.clone();
        let engine = Arc::new(engine);
        let _ = engine.pause(true).await;
        engine.quote_routing().await;
        let (quote_tx, quote_rx) = tokio::sync::mpsc::channel(64);
        Arc::new(InstanceRuntime {
            definition: d,
            account,
            engine,
            broker,
            control: Mutex::new(()),
            published: RwLock::default(),
            snapshot: RwLock::new(Value::Null),
            error: RwLock::new(Some(reason)),
            runtime_error: RwLock::new(None),
            quote_tx,
            quote_rx: Mutex::new(Some(quote_rx)),
            dropped_ticks: Default::default(),
            dropped_batches: Default::default(),
            quote_gap: Mutex::new(HashMap::new()),
        })
    }
    fn validate_catalog(&self, c: &Catalog) -> Result<()> {
        let mut identities = std::collections::HashSet::new();
        let mut ports = std::collections::HashSet::new();
        let mut accounts = std::collections::HashSet::new();
        for a in c.accounts.values() {
            Self::valid_id(&a.id)?;
            if let AccountKind::Ctp {
                port,
                broker_id,
                user_id,
                credential_ref,
            } = &a.kind
            {
                ensure!(*port > 0 && ports.insert(*port), "CTP端口重复或无效");
                ensure!(
                    broker_id.trim() == broker_id && user_id.trim() == user_id,
                    "CTP 账户身份不能包含前后空格"
                );
                if !user_id.is_empty() {
                    ensure!(
                        identities.insert((broker_id.clone(), user_id.clone())),
                        "同一 CTP 账户禁止重复配置（含 SimNow）"
                    );
                }
                if a.id != "default" {
                    ensure!(
                        !broker_id.is_empty() && !user_id.is_empty() && credential_ref.is_some(),
                        "新增实盘账户必须明确身份和服务端凭据引用"
                    );
                }
                if let Some(r) = credential_ref {
                    Self::valid_id(r)?;
                }
            } else if let AccountKind::Paper { config } = &a.kind {
                config.validate()?;
            }
        }
        for d in c.instances.values() {
            Self::valid_id(&d.id)?;
            ensure!(
                c.accounts.contains_key(&d.account_id) && accounts.insert(d.account_id.clone()),
                "一个账户只能绑定一个策略实例"
            );
        }
        Ok(())
    }
    fn valid_id(s: &str) -> Result<()> {
        ensure!(
            !s.is_empty()
                && s.len() <= 80
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "编号只能使用字母、数字、下划线和短横线"
        );
        Ok(())
    }
    async fn persist(&self, c: &Catalog) -> Result<()> {
        self.validate_catalog(c)?;
        repo::set_settings(
            &self.db,
            &HashMap::from([(REGISTRY_KEY.into(), serde_json::to_string(c)?)]),
        )
        .await
    }
    async fn load_runtime(
        &self,
        d: InstanceDefinition,
        account: AccountDefinition,
        config: Option<ExecutionConfig>,
        definition: Option<StrategyDefinition>,
    ) -> Result<Arc<InstanceRuntime>> {
        let dir = self.root.join("trader_instances").join(&d.id);
        std::fs::create_dir_all(&dir)?;
        let broker = match &account.kind {
            AccountKind::Ctp {
                port,
                broker_id,
                user_id,
                ..
            } => {
                let client = CtpTraderClient::for_port(*port);
                client.expect_identity(broker_id, user_id);
                BrokerClient::Ctp(client)
            }
            AccountKind::Paper { config } => BrokerClient::Paper(Arc::new(PaperBroker::open(
                account.id.clone(),
                config.clone(),
                dir.join("paper_account.json"),
            )?)),
        };
        let cfg = match config {
            Some(c) => c,
            None => serde_json::from_slice(&std::fs::read(dir.join("trader_config.json"))?)?,
        };
        ExecutionEngine::validate_config(&cfg)?;
        if !dir.join("trader_config.json").exists() {
            atomic_write(&dir.join("trader_config.json"), &cfg)?;
        }
        let mut engine = ExecutionEngine::with_config_path(
            broker.clone(),
            cfg,
            Some(dir.join("trader_config.json")),
        );
        engine.registry = self.registry.clone();
        let engine = Arc::new(engine);
        engine.bind(&account.id, &d.id).await?;
        if let Some(definition) = definition {
            engine.set_definition(definition).await?;
        }
        engine.quote_routing().await;
        let (quote_tx, quote_rx) = tokio::sync::mpsc::channel(64);
        Ok(Arc::new(InstanceRuntime {
            control: Mutex::new(()),
            quote_tx,
            quote_rx: Mutex::new(Some(quote_rx)),
            dropped_ticks: Default::default(),
            dropped_batches: Default::default(),
            quote_gap: Mutex::new(HashMap::new()),
            definition: d,
            account,
            engine,
            broker,
            published: RwLock::default(),
            snapshot: RwLock::new(Value::Null),
            error: RwLock::new(None),
            runtime_error: RwLock::new(None),
        }))
    }
    pub async fn get(&self, id: &str) -> Result<Arc<InstanceRuntime>> {
        self.runtimes
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("策略实例不存在: {id}"))
    }
    pub async fn all(&self) -> Vec<Arc<InstanceRuntime>> {
        self.runtimes.read().await.values().cloned().collect()
    }
    /// 复盘信号在全部实例上的完整轨迹（只读）。
    /// Run on a blocking worker. Existing readers retain their Arc until done.
    pub fn evict_expired_trace_indexes(&self) -> usize {
        self.trace_cache.evict_expired()
    }

    pub async fn signal_trace(
        &self,
        signal: &SignalRef,
        refresh: bool,
    ) -> Result<ReviewSignalInstances> {
        signal_trace::signal_trace(self, &self.trace_cache, signal, refresh).await
    }
    /// 信号清单/矩阵所需的逐实例简要状态（只读、批量）。
    pub async fn signal_trace_batch(
        &self,
        signals: &[SignalRef],
        refresh: bool,
    ) -> Result<ReviewInstanceBatchResponse> {
        signal_trace::signal_trace_batch(self, &self.trace_cache, signals, refresh).await
    }
    /// 当前筛选集合的逐实例聚合（只读）。
    pub async fn signal_trace_summary(
        &self,
        signals: &[SignalRef],
        refresh: bool,
    ) -> Result<ReviewInstanceSummaryResponse> {
        signal_trace::signal_trace_summary(self, &self.trace_cache, signals, refresh).await
    }
    /// 单个实例在当前筛选集合下的总览统计、权益曲线与多维分组（只读）。
    pub async fn signal_trace_overview(
        &self,
        signals: &[SignalRef],
        instance_id: &str,
        dimension: Option<&str>,
        refresh: bool,
    ) -> Result<ReviewInstanceOverviewResponse> {
        signal_trace::signal_trace_overview(
            self,
            &self.trace_cache,
            signals,
            instance_id,
            dimension,
            refresh,
        )
        .await
    }
    /// 账户真实手续费样本：`trader_equity.fees` 是券商回报的当日累计手续费，
    /// 每交易日结算后归零，所以只能按交易日做增量。
    pub(crate) async fn equity_fee_samples(&self, id: &str) -> Result<Vec<(i64, f64, String)>> {
        let mut samples = sea_orm::sqlx::query_as::<_, (i64, f64, Option<String>)>(
            "SELECT timestamp,fees,trading_day FROM trader_equity WHERE instance_id=? AND fees IS NOT NULL ORDER BY timestamp",
        )
        .bind(id)
        .fetch(self.db.get_sqlite_connection_pool());
        let mut out = Vec::new();
        while let Some((timestamp, fees, day)) = samples.try_next().await? {
            out.push((timestamp, fees, day.unwrap_or_default()));
        }
        Ok(out)
    }
    /// 任一实例已开仓或持仓的信号 event_id 集合（只读、复用缓存索引）。
    pub async fn triggered_event_ids(&self, refresh: bool) -> Result<Vec<i64>> {
        signal_trace::triggered_event_ids(self, &self.trace_cache, refresh).await
    }
    /// 按指定实例集合查询已开仓或持仓的信号 event_id 集合。
    pub async fn triggered_event_ids_for(
        &self,
        instance_ids: &[String],
        match_all: bool,
        refresh: bool,
    ) -> Result<Vec<i64>> {
        signal_trace::triggered_event_ids_for(
            self,
            &self.trace_cache,
            instance_ids,
            match_all,
            refresh,
        )
        .await
    }
    /// 实盘信号接入时间；早于它的预警不属于该实例的“漏开仓”。
    pub(crate) async fn execution_not_before(&self) -> i64 {
        repo::get_setting(&self.db, "execution_signal_not_before")
            .await
            .ok()
            .flatten()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0)
    }
    pub async fn account(&self, id: &str) -> Result<AccountDefinition> {
        let catalog = self.catalog.lock().await;
        let definition = catalog.instances.get(id).context("实例不存在")?;
        catalog
            .accounts
            .get(&definition.account_id)
            .cloned()
            .context("账户不存在")
    }
    /// Login can update credentials for the same account; it can never rebind
    /// an instance with existing orders or positions to another investor.
    pub async fn set_ctp_credentials(
        &self,
        id: &str,
        broker: &str,
        user: &str,
        reference: &str,
    ) -> Result<()> {
        Self::valid_id(reference)?;
        let runtime = self.get(id).await?;
        let mut catalog = self.catalog.lock().await;
        let account_id = catalog
            .instances
            .get(id)
            .context("实例不存在")?
            .account_id
            .clone();
        let mut next = catalog.clone();
        match &mut next
            .accounts
            .get_mut(&account_id)
            .context("账户不存在")?
            .kind
        {
            AccountKind::Ctp {
                broker_id,
                user_id,
                credential_ref,
                ..
            } => {
                ensure!(
                    broker_id.is_empty() || broker_id == broker,
                    "不能将实例切换为另一个券商，请创建新实例"
                );
                ensure!(
                    user_id.is_empty() || user_id == user,
                    "不能将实例切换为另一个账户，请创建新实例"
                );
                if user_id.is_empty() {
                    ensure!(
                        !runtime.engine.has_unfinished().await,
                        "账户归属未确认且有未完成交易，须先核对"
                    );
                }
                *broker_id = broker.into();
                *user_id = user.into();
                *credential_ref = Some(reference.into());
            }
            AccountKind::Paper { .. } => anyhow::bail!("本地模拟账户不支持 CTP 登录"),
        }
        self.persist(&next).await?;
        *catalog = next;
        if let BrokerClient::Ctp(client) = &runtime.broker {
            client.expect_identity(broker, user);
        }
        Ok(())
    }
    pub async fn rename(&self, id: &str, new_name: String) -> Result<()> {
        let trimmed = new_name.trim();
        ensure!(!trimmed.is_empty() && trimmed.len() <= 160, "实例名称无效");
        let mut c = self.catalog.lock().await;
        let mut next = c.clone();
        let inst = next.instances.get_mut(id).context("实例不存在")?;
        inst.name = trimmed.to_string();
        self.validate_catalog(&next)?;
        self.persist(&next).await?;
        *c = next;
        Ok(())
    }
    pub async fn list(&self) -> Value {
        let mut rows = vec![];
        let (instances, accounts) = {
            let c = self.catalog.lock().await;
            (c.instances.clone(), c.accounts.clone())
        };
        for r in self.all().await {
            let def = instances
                .get(&r.definition.id)
                .cloned()
                .unwrap_or_else(|| r.definition.clone());
            let acc = accounts
                .get(&def.account_id)
                .cloned()
                .unwrap_or_else(|| r.account.clone());
            rows.push(json!({"instance":def,"account":acc,"strategy":r.engine.definition().await,"config":r.engine.get_config().await,"paused":r.engine.paused().await,"error":r.error.read().await.clone().or(r.runtime_error.read().await.clone()).or(r.engine.execution_error().await)}));
        }
        json!({"default_instance_id":DEFAULT_INSTANCE,"instances":rows,"modules":self.registry.catalog()})
    }

    /// Lightweight per-instance overview read strictly from each runtime's
    /// latest published `SharedTraderSnapshot` without cloning history or conditions.
    pub async fn overview(&self, ids: Option<&[String]>) -> Value {
        let filter: Option<std::collections::HashSet<&str>> = ids
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(String::as_str).collect());
        let (instances, accounts) = {
            let c = self.catalog.lock().await;
            (c.instances.clone(), c.accounts.clone())
        };
        let mut rows = Vec::new();
        for r in self.all().await {
            if let Some(filter) = &filter {
                if !filter.contains(r.definition.id.as_str()) {
                    continue;
                }
            }
            let def = instances
                .get(&r.definition.id)
                .cloned()
                .unwrap_or_else(|| r.definition.clone());
            let acc = accounts
                .get(&def.account_id)
                .cloned()
                .unwrap_or_else(|| r.account.clone());
            let published = r.published.read().await.clone();
            let account_kind = match acc.kind {
                AccountKind::Ctp { .. } => "ctp",
                AccountKind::Paper { .. } => "paper",
            };
            let trading_environment = match &acc.kind {
                AccountKind::Paper { .. } => "paper",
                AccountKind::Ctp { broker_id, .. } => {
                    let b = published
                        .get("health")
                        .and_then(|h| h["broker_id"].as_str())
                        .unwrap_or(broker_id.as_str());
                    if b == "9999" {
                        "simnow"
                    } else {
                        "real"
                    }
                }
            };
            let account_identity = match &acc.kind {
                AccountKind::Paper { .. } => format!("paper:{}", acc.id),
                AccountKind::Ctp {
                    broker_id, user_id, ..
                } => {
                    let b = published
                        .get("health")
                        .and_then(|h| h["broker_id"].as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(broker_id.as_str());
                    let u = published
                        .get("health")
                        .and_then(|h| h["user_id"].as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(user_id.as_str());
                    if !u.is_empty() {
                        format!("ctp:{b}:{u}")
                    } else {
                        format!("account:{}", acc.id)
                    }
                }
            };
            if published.is_empty() {
                let err = r
                    .error
                    .read()
                    .await
                    .clone()
                    .or(r.runtime_error.read().await.clone())
                    .or(r.engine.execution_error().await);
                rows.push(json!({
                    "instance_id": def.id,
                    "name": def.name,
                    "account_id": acc.id,
                    "account_kind": account_kind,
                    "trading_environment": trading_environment,
                    "account_identity": account_identity,
                    "paused": r.engine.paused().await,
                    "overview_ready": false,
                    "bridge_online": false,
                    "execution_error": err,
                    "health": Value::Null,
                    "account": Value::Null,
                    "broker_positions": [],
                    "managed_positions": [],
                    "position_quotes": {},
                    "statistics": Value::Null,
                }));
                continue;
            }
            let active_managed: Vec<Value> = published
                .get("managed_positions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| {
                    !p["is_closed"].as_bool().unwrap_or(false)
                        && p["volume"].as_i64().unwrap_or(0) > 0
                })
                .map(|p| {
                    json!({
                        "id": p["id"],
                        "instrument_id": p["instrument_id"],
                        "symbol": p["symbol"],
                        "direction": p["direction"],
                        "volume": p["volume"],
                        "fill_price": p["fill_price"],
                        "initial_stop_price": p["initial_stop_price"],
                        "current_stop_price": p["current_stop_price"],
                        "target_price": p["target_price"],
                        "risk": p["risk"],
                        "is_closed": false,
                    })
                })
                .collect();
            let strategy = published
                .get("strategy")
                .map(|s| {
                    json!({
                        "strategy_id": s["strategy_id"],
                        "code_version": s["code_version"],
                        "revision": s["revision"],
                    })
                })
                .unwrap_or(Value::Null);
            rows.push(json!({
                "instance_id": def.id,
                "name": def.name,
                "account_id": acc.id,
                "account_kind": account_kind,
                "trading_environment": trading_environment,
                "account_identity": account_identity,
                "overview_ready": true,
                "_stream_id": published.get("_stream_id").cloned().unwrap_or(Value::Null),
                "_revision": published.get("_revision").cloned().unwrap_or(Value::Null),
                "paused": published.get("paused").cloned().unwrap_or(Value::Bool(false)),
                "bridge_online": published.get("bridge_online").cloned().unwrap_or(Value::Bool(true)),
                "execution_error": published.get("execution_error").cloned().unwrap_or(Value::Null),
                "strategy": strategy,
                "health": published.get("health").cloned().unwrap_or(Value::Null),
                "account": published.get("account").cloned().unwrap_or(Value::Null),
                "broker_positions": published.get("broker_positions").cloned().unwrap_or_else(|| json!([])),
                "managed_positions": active_managed,
                "position_quotes": published.get("position_quotes").cloned().unwrap_or_else(|| json!({})),
                "statistics": published.get("statistics").cloned().unwrap_or(Value::Null),
            }));
        }
        json!({ "instances": rows })
    }

    /// Apply a server-wide fee schedule to every instance that has a frozen fee
    /// table. Instances without one are skipped; per-instance failures are
    /// reported instead of aborting the whole update.
    pub async fn apply_fee_profile(&self, fees: &super::candidates::FeeProfile) -> Vec<Value> {
        let runtimes = {
            self.runtimes
                .read()
                .await
                .values()
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut results = Vec::with_capacity(runtimes.len());
        for r in runtimes {
            let id = r.definition.id.clone();
            let name = r.definition.name.clone();
            let _control = r.control.lock().await;
            let entry =
                match super::candidates::replace_fee_profile(&r.engine.definition().await, fees) {
                    Ok(None) => json!({
                        "instance_id": id,
                        "name": name,
                        "status": "skipped",
                        "detail": "该策略未冻结费用表",
                    }),
                    Ok(Some(super::candidates::FeeProfileReplacement {
                        changed: false,
                        fee_version,
                        ..
                    })) => json!({
                        "instance_id": id,
                        "name": name,
                        "status": "unchanged",
                        "fee_version": fee_version,
                    }),
                    Ok(Some(super::candidates::FeeProfileReplacement {
                        definition,
                        changed: true,
                        previous_fee_version,
                        fee_version,
                    })) => match r
                        .engine
                        .configure_strategy_with_note(
                            definition,
                            r.engine.get_config().await,
                            Some(format!(
                                "跟随全局费用表：{} → {}",
                                previous_fee_version.as_deref().unwrap_or("未知"),
                                fee_version
                            )),
                        )
                        .await
                    {
                        Ok(()) => {
                            *r.published.write().await = Default::default();
                            json!({
                                "instance_id": id,
                                "name": name,
                                "status": "updated",
                                "previous_fee_version": previous_fee_version,
                                "fee_version": fee_version,
                            })
                        }
                        Err(error) => json!({
                            "instance_id": id,
                            "name": name,
                            "status": "error",
                            "fee_version": fee_version,
                            "detail": error.to_string(),
                        }),
                    },
                    Err(error) => json!({
                        "instance_id": id,
                        "name": name,
                        "status": "error",
                        "detail": error.to_string(),
                    }),
                };
            results.push(entry);
        }
        results
    }

    /// Apply a validated global holiday calendar to every eligible candidate
    /// instance. Strategies without a frozen calendar and B5 (explicitly pinned
    /// to its frozen schedule) are skipped with a clear status.
    pub async fn apply_holiday_calendar(
        &self,
        calendar: &super::candidates::HolidayCalendar,
    ) -> Vec<Value> {
        let runtimes = {
            self.runtimes
                .read()
                .await
                .values()
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut results = Vec::with_capacity(runtimes.len());
        for r in runtimes {
            let id = r.definition.id.clone();
            let name = r.definition.name.clone();
            let _control = r.control.lock().await;
            let entry = match super::candidates::replace_calendar_profile(
                &r.engine.definition().await,
                calendar,
            ) {
                Ok(super::candidates::CalendarProfileOutcome::Missing) => json!({
                    "instance_id": id,
                    "name": name,
                    "status": "skipped",
                    "detail": "该策略未冻结交易日历",
                }),
                Ok(super::candidates::CalendarProfileOutcome::Frozen {
                    current_version,
                    reason,
                }) => json!({
                    "instance_id": id,
                    "name": name,
                    "status": "skipped",
                    "calendar_version": current_version,
                    "detail": reason,
                }),
                Ok(super::candidates::CalendarProfileOutcome::Replaced(
                    super::candidates::CalendarProfileReplacement {
                        changed: false,
                        calendar_version,
                        ..
                    },
                )) => json!({
                    "instance_id": id,
                    "name": name,
                    "status": "unchanged",
                    "calendar_version": calendar_version,
                }),
                Ok(super::candidates::CalendarProfileOutcome::Replaced(
                    super::candidates::CalendarProfileReplacement {
                        definition,
                        changed: true,
                        previous_calendar_version,
                        calendar_version,
                    },
                )) => match r
                    .engine
                    .configure_strategy_with_note(
                        definition,
                        r.engine.get_config().await,
                        Some(format!(
                            "跟随全局交易日历：{} → {}",
                            previous_calendar_version.as_deref().unwrap_or("未知"),
                            calendar_version
                        )),
                    )
                    .await
                {
                    Ok(()) => {
                        *r.published.write().await = Default::default();
                        json!({
                            "instance_id": id,
                            "name": name,
                            "status": "updated",
                            "previous_calendar_version": previous_calendar_version,
                            "calendar_version": calendar_version,
                        })
                    }
                    Err(error) => json!({
                        "instance_id": id,
                        "name": name,
                        "status": "error",
                        "calendar_version": calendar_version,
                        "detail": error.to_string(),
                    }),
                },
                Err(error) => json!({
                    "instance_id": id,
                    "name": name,
                    "status": "error",
                    "detail": error.to_string(),
                }),
            };
            results.push(entry);
        }
        results
    }

    pub async fn create(
        &self,
        name: String,
        account: AccountDefinition,
        strategy: StrategyDefinition,
        config: ExecutionConfig,
    ) -> Result<String> {
        ensure!(!name.trim().is_empty() && name.len() <= 160, "实例名称无效");
        Self::valid_id(&account.id)?;
        self.registry.validate(&strategy)?;
        ExecutionEngine::validate_config(&config)?;
        let mut c = self.catalog.lock().await;
        ensure!(!c.accounts.contains_key(&account.id), "账户编号已存在");
        let id = uuid::Uuid::new_v4().to_string();
        let d = InstanceDefinition {
            id: id.clone(),
            name,
            account_id: account.id.clone(),
            created_at: chrono::Utc::now().timestamp(),
        };
        let mut next = c.clone();
        next.accounts.insert(account.id.clone(), account.clone());
        next.instances.insert(id.clone(), d.clone());
        self.validate_catalog(&next)?;
        if let AccountKind::Ctp {
            credential_ref: Some(reference),
            broker_id,
            user_id,
            ..
        } = &account.kind
        {
            let credentials: Value = serde_json::from_slice(
                &std::fs::read(
                    self.root
                        .join("ctp_credentials")
                        .join(format!("{reference}.json")),
                )
                .context("服务端账户凭据文件不存在")?,
            )?;
            ensure!(
                credentials["BrokerID"].as_str() == Some(broker_id)
                    && credentials["UserID"].as_str() == Some(user_id),
                "凭据中的券商/用户与账户配置不一致"
            );
        }
        let runtime = self
            .load_runtime(d, account, Some(config), Some(strategy))
            .await?;
        runtime.engine.pause(true).await?;
        self.persist(&next).await?;
        *c = next;
        self.runtimes.write().await.insert(id.clone(), runtime);
        Ok(id)
    }
    pub async fn remove(&self, id: &str) -> Result<()> {
        ensure!(id != DEFAULT_INSTANCE, "默认兼容实例不能删除");
        let r = self.get(id).await?;
        ensure!(
            r.engine.paused().await && !r.engine.has_unfinished().await,
            "需先暂停并结束全部条件单、委托和持仓"
        );
        let mut c = self.catalog.lock().await;
        let mut next = c.clone();
        next.instances.remove(id);
        next.accounts.remove(&r.account.id);
        self.persist(&next).await?;
        *c = next;
        self.runtimes.write().await.remove(id);
        Ok(()) // Disk history is deliberately retained.
    }
    pub async fn validate_snapshot(&self, id: &str, snapshot: &Value) -> Result<()> {
        let mut c = self.catalog.lock().await;
        let account_id = c
            .instances
            .get(id)
            .context("实例不存在")?
            .account_id
            .clone();
        let account = c.accounts.get(&account_id).context("账户不存在")?;
        if let AccountKind::Ctp {
            broker_id, user_id, ..
        } = &account.kind
        {
            let h = &snapshot["health"];
            if !h["logged_in"].as_bool().unwrap_or(false) {
                return Ok(());
            }
            let b = h["broker_id"].as_str().unwrap_or("");
            let u = h["user_id"].as_str().unwrap_or("");
            ensure!(!b.is_empty() && !u.is_empty(), "柜台身份缺失");
            if user_id.is_empty() && id == DEFAULT_INSTANCE {
                let mut next = c.clone();
                if let AccountKind::Ctp {
                    broker_id, user_id, ..
                } = &mut next.accounts.get_mut(&account_id).unwrap().kind
                {
                    *broker_id = b.into();
                    *user_id = u.into();
                }
                self.persist(&next).await?;
                *c = next;
            } else {
                ensure!(
                    b == broker_id && u == user_id,
                    "柜台身份与实例账户配置不一致"
                );
            }
            if let BrokerClient::Ctp(client) = &self.get(id).await?.broker {
                client.expect_identity(b, u);
            }
        }
        Ok(())
    }
    pub async fn snapshot(&self, id: &str) -> Result<Value> {
        let r = self.get(id).await?;
        let cached = r.published.read().await.clone();
        if !cached.is_empty() {
            Ok(cached.to_value())
        } else {
            self.build_snapshot(id).await
        }
    }
    pub async fn build_snapshot(&self, id: &str) -> Result<Value> {
        Ok(self
            .build_shared_snapshot(id, &mut execution::ExecutionSnapshotCache::default())
            .await?
            .to_value())
    }

    pub async fn build_shared_snapshot(
        &self,
        id: &str,
        cache: &mut execution::ExecutionSnapshotCache,
    ) -> Result<SharedTraderSnapshot> {
        let r = self.get(id).await?;
        let mut s = r.snapshot.read().await.clone();
        if !s.is_object() {
            s = json!({"health":{},"bridge_online":false});
        }
        s["instance_id"] = json!(id);
        s["account_id"] = json!(r.account.id);
        s["account_kind"] = json!(match r.account.kind {
            AccountKind::Ctp { .. } => "ctp",
            AccountKind::Paper { .. } => "paper",
        });
        s["trading_environment"] = json!(match &r.account.kind {
            AccountKind::Paper { .. } => "paper",
            AccountKind::Ctp { broker_id, .. } => {
                if s["health"]["broker_id"].as_str().unwrap_or(broker_id) == "9999" {
                    "simnow"
                } else {
                    "real"
                }
            }
        });
        let mut snapshot = SharedTraderSnapshot::from_value(s);
        snapshot.extend(r.engine.snapshot_fields(cache, true).await?);
        if let Some(error) = r
            .error
            .read()
            .await
            .clone()
            .or(r.runtime_error.read().await.clone())
        {
            snapshot.insert("execution_error", json!(error));
        }
        Ok(snapshot)
    }
    pub async fn sample_equity(&self, id: &str, s: &Value) -> Result<()> {
        let Some(equity) = s["account"]["balance"].as_f64().filter(|v| v.is_finite()) else {
            return Ok(());
        };
        if s["bridge_online"] == false || !s["health"]["ready"].as_bool().unwrap_or(false) {
            return Ok(());
        }
        let wall = chrono::Utc::now().timestamp();
        if !s["account"]["updated_at"]
            .as_f64()
            .is_some_and(|t| (-1.0..=60.0).contains(&(wall as f64 - t)))
        {
            return Ok(());
        }
        let now = wall / 60 * 60;
        if self.equity_sampled_minutes.read().await.get(id).copied() == Some(now) {
            return Ok(());
        }
        let margin = s["account"]["curr_margin"].as_f64().unwrap_or(0.0);
        let fees = s["account"]["commission"].as_f64();
        self.db.execute(Statement::from_sql_and_values(DbBackend::Sqlite,"INSERT OR IGNORE INTO trader_equity(instance_id,timestamp,equity,margin,fees,quality,trading_day) VALUES(?,?,?,?,?,?,?)",[id.into(),now.into(),equity.into(),margin.into(),fees.into(),if fees.is_some(){"ok"}else{"fees_unconfirmed"}.into(),s["health"]["trading_day"].as_str().unwrap_or("").into()])).await?;
        self.equity_sampled_minutes
            .write()
            .await
            .insert(id.to_owned(), now);
        Ok(())
    }
}
