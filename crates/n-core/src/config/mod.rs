//! 应用配置：JSON 文件持久化 + 默认值 + 旧版 DB 设置迁移。
//!
//! 配置只存于 `<app_data_dir>/config.json` 单个文件，不写入数据库；
//! 数据库 settings 表仅保留调度/补全等运行时键。

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};

use crate::notify::email::EmailSettings;
use crate::scheduler::SchedulerConfig;
use crate::storage::repo;

const PRECLOSE_CONFIG_SCHEMA_VERSION: u32 = 2;

/// 全部支持的K线周期（顺序即展示顺序）。
pub const DEFAULT_TIMEFRAMES: [&str; 7] = ["5m", "15m", "30m", "60m", "120m", "240m", "1d"];

/// 旧版 DB 设置表中属于“配置”的键；迁移成功后整体删除，仅保留运行时键。
const LEGACY_KEYS: [&str; 16] = [
    "refresh_interval_secs",
    "scan_interval_secs",
    "trading_only",
    "request_interval_ms",
    "minutely_budget",
    "backfill_count",
    "incremental_count",
    "auto_start_scheduler",
    "log_level",
    "email.enabled",
    "email.to",
    "email.from",
    "email.smtp_host",
    "email.smtp_port",
    "email.smtp_user",
    "email.smtp_password",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 应用级开关（启动行为）
    pub app_config: AppConfig,
    /// 定时任务（复用调度器配置结构）
    pub scheduler: SchedulerConfig,
    /// 数据抓取限速与回填
    pub fetch: FetchConfig,
    /// 实时行情轮询与限速
    pub quote: QuoteConfig,
    /// 邮件通知
    pub email: EmailSettings,
    /// 通知开关
    pub notify: NotifyConfig,
    /// 收盘前预检测策略配置
    pub preclose: PrecloseConfig,
    /// 日志
    pub log: LogConfig,
    /// 界面细节
    pub ui: UiConfig,
    /// 数据源配置（天勤/新浪双轨制）
    pub data_source: DataSourceConfig,
    /// 行情源分级与自动切换（默认 observe：只观测、不改源）
    pub quote_route: QuoteRouteConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            app_config: AppConfig::default(),
            scheduler: SchedulerConfig::default(),
            fetch: FetchConfig::default(),
            quote: QuoteConfig::default(),
            email: EmailSettings::default(),
            notify: NotifyConfig::default(),
            preclose: PrecloseConfig::default(),
            log: LogConfig::default(),
            ui: UiConfig::default(),
            data_source: DataSourceConfig::default(),
            quote_route: QuoteRouteConfig::default(),
        }
    }
}

impl Config {
    /// 加载配置：优先读 JSON 文件；缺失/损坏时从旧版 DB 设置迁移并持久化。
    ///
    /// 损坏文件先改名为 `config.json.bak` 再重建；迁移成功后才删除旧配置键，
    /// 失败时旧键保留，保证可回退。
    pub async fn load(path: &Path, db: &DatabaseConnection) -> Result<Self> {
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(text) => match serde_json::from_str::<Config>(&text) {
                    Ok(mut config) => {
                        let stored_preclose_version =
                            serde_json::from_str::<serde_json::Value>(&text)
                                .ok()
                                .and_then(|value| {
                                    value.get("preclose")?.get("schema_version")?.as_u64()
                                })
                                .unwrap_or(1) as u32;
                        if stored_preclose_version < PRECLOSE_CONFIG_SCHEMA_VERSION {
                            // v1 的 30 分钟是旧默认值；升级为新的 60 分钟默认。
                            // schema_version 落盘后，用户日后主动改回 30 分钟不会再被覆盖。
                            if config.preclose.horizon_minutes == 30 {
                                config.preclose.horizon_minutes = 60;
                            }
                            config.preclose.schema_version = PRECLOSE_CONFIG_SCHEMA_VERSION;
                            config.save(path)?;
                        }
                        return Ok(config);
                    }
                    Err(e) => {
                        let bak = backup_path(path);
                        tracing::warn!("配置文件解析失败({e})，已备份到 {}", bak.display());
                        let _ = std::fs::rename(path, &bak);
                    }
                },
                Err(e) => {
                    tracing::warn!("读取配置文件失败({e})，尝试重建");
                }
            }
        }
        let legacy = repo::all_settings(db).await?;
        let config = Config::from_legacy_map(&legacy);
        config.save(path)?;
        let keys: Vec<String> = LEGACY_KEYS.iter().map(|s| s.to_string()).collect();
        repo::delete_settings(db, &keys).await?;
        Ok(config)
    }

    /// 写 JSON 配置文件（缺失目录自动创建；内容小，写入频率低）。
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .with_context(|| format!("打开配置文件失败: {}", path.display()))?;
        let json = serde_json::to_string_pretty(self).context("序列化配置失败")?;
        file.write_all(json.as_bytes())
            .with_context(|| format!("写入配置文件失败: {}", path.display()))?;
        Ok(())
    }

    /// 由旧版 DB settings 表构建配置（缺失键用默认值）。
    fn from_legacy_map(map: &HashMap<String, String>) -> Self {
        let d = Config::default();
        Config {
            app_config: AppConfig {
                logic_version: d.app_config.logic_version.clone(),
                auto_start_scheduler: get_bool(
                    map,
                    "auto_start_scheduler",
                    d.app_config.auto_start_scheduler,
                ),
            },
            scheduler: SchedulerConfig {
                refresh_interval_secs: get_u64(
                    map,
                    "refresh_interval_secs",
                    d.scheduler.refresh_interval_secs,
                ),
                scan_interval_secs: get_u64(
                    map,
                    "scan_interval_secs",
                    d.scheduler.scan_interval_secs,
                ),
                trading_only: get_bool(map, "trading_only", d.scheduler.trading_only),
                ..d.scheduler
            },
            fetch: FetchConfig {
                request_interval_ms: get_u64(
                    map,
                    "request_interval_ms",
                    d.fetch.request_interval_ms,
                ),
                minutely_budget: get_usize(map, "minutely_budget", d.fetch.minutely_budget),
                backfill_count: get_usize(map, "backfill_count", d.fetch.backfill_count),
                incremental_count: get_usize(map, "incremental_count", d.fetch.incremental_count),
            },
            quote: QuoteConfig::default(),
            email: EmailSettings {
                enabled: get_bool(map, "email.enabled", d.email.enabled),
                to: get_str(map, "email.to", &d.email.to),
                from: get_str(map, "email.from", &d.email.from),
                smtp_host: get_str(map, "email.smtp_host", &d.email.smtp_host),
                smtp_port: get_u16(map, "email.smtp_port", d.email.smtp_port),
                smtp_user: get_str(map, "email.smtp_user", &d.email.smtp_user),
                smtp_password: get_str(map, "email.smtp_password", &d.email.smtp_password),
                ..d.email
            },
            notify: NotifyConfig::default(),
            preclose: PrecloseConfig::default(),
            log: LogConfig {
                level: get_str(map, "log_level", &d.log.level),
            },
            ui: UiConfig::default(),
            data_source: DataSourceConfig::default(),
            quote_route: QuoteRouteConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    /// 局内新形态通知：扫描发现新的即将触发形态时弹卡片通知
    pub in_app_new_pattern: bool,
    /// 新形态通知的最低形态评分：低于该阈值的即将触发形态不弹卡片，且没有达标形态时也不发送扫描邮件
    pub new_pattern_min_score: f64,
    /// 局内触发价通知：实时行情触及形态入场价时弹右下角通知（持久，需手动关闭）
    pub in_app_entry_trigger: bool,
    /// 系统级触发价通知：入场价提醒同时发送系统通知
    pub system_entry_trigger: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrecloseConfig {
    /// 配置迁移版本；仅用于一次性升级旧默认值。
    pub schema_version: u32,
    /// 收盘前预检测总开关。仅提醒、不自动下单。
    pub enabled: bool,
    /// 提前检测秒数，只允许 120 或 180。
    pub lead_secs: u64,
    /// 下一交易时段开盘后的观察窗口。
    pub horizon_minutes: u64,
    /// 是否发送应用内预检测通知。
    pub in_app_notify: bool,
}

impl Default for PrecloseConfig {
    fn default() -> Self {
        Self {
            schema_version: PRECLOSE_CONFIG_SCHEMA_VERSION,
            enabled: true,
            lead_secs: 180,
            horizon_minutes: 60,
            in_app_notify: true,
        }
    }
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            in_app_new_pattern: true,
            new_pattern_min_score: 0.0,
            in_app_entry_trigger: true,
            system_entry_trigger: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// 应用启动时自动运行定时任务
    pub auto_start_scheduler: bool,
    /// 交易信号分析版本：1 = 保留原逻辑（默认），2 = 严格N字 + 箱体
    #[serde(default = "default_logic_version")]
    pub logic_version: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_start_scheduler: true,
            logic_version: default_logic_version(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FetchConfig {
    /// 单请求最小间隔（毫秒）
    pub request_interval_ms: u64,
    /// 每分钟请求预算
    pub minutely_budget: usize,
    /// 首抓/回补根数
    pub backfill_count: usize,
    /// 增量抓取根数
    pub incremental_count: usize,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            request_interval_ms: 400,
            minutely_budget: 60,
            backfill_count: 1000,
            incremental_count: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QuoteConfig {
    /// 实时行情轮询间隔（毫秒）
    pub poll_interval_ms: u64,
    /// 实时行情单请求最小间隔（毫秒）
    pub request_interval_ms: u64,
    /// 实时行情每分钟请求预算
    pub minutely_budget: usize,
}

impl Default for QuoteConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: 3000,
            request_interval_ms: 200,
            minutely_budget: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    /// 日志级别：trace/debug/info/warn/error（重启后生效）
    pub level: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// 自选表格行情跳动闪烁时长（毫秒）
    pub flash_ms: u64,
    /// 顶栏呼吸灯保持时长（毫秒）
    pub breathe_hold_ms: u64,
    /// K线图最小间距（像素）
    pub min_bar_spacing: u64,
    /// 点击进入K线图时默认展示的K线根数（从最新一根往前数）
    pub chart_display_bars: u64,
    /// 移动端全屏时默认展示的K线根数
    #[serde(default = "default_mobile_chart_fullscreen_bars")]
    pub mobile_chart_fullscreen_bars: u64,
    /// K线图默认向左移动距离（根），即默认视图右侧留出的空白上限
    pub chart_right_gap: u64,
    /// 进入K线图时默认显示排序最靠前的信号形态
    #[serde(default = "default_chart_show_first_signal")]
    pub chart_show_first_signal: bool,
    /// 列表页/表格状态胶囊完整显示的最低评分；每低 0.2 分缩小变浅一档
    #[serde(default = "default_score_pill_full_score")]
    pub score_pill_full_score: f64,
    /// 启用的K线周期（空时按全部处理）
    pub timeframes: Vec<String>,
    /// 上次打开的分组表格（null=全部品种），应用启动后恢复
    pub last_group_id: Option<i64>,
    /// 复盘聚焦时是否将预警K线置于最右侧（避免看到未来走势，默认居中）
    #[serde(default)]
    pub chart_review_focus_right: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            flash_ms: 900,
            breathe_hold_ms: 5000,
            min_bar_spacing: 8,
            chart_display_bars: 140,
            mobile_chart_fullscreen_bars: 180,
            chart_right_gap: 10,
            chart_show_first_signal: true,
            score_pill_full_score: 3.5,
            timeframes: DEFAULT_TIMEFRAMES.iter().map(|s| s.to_string()).collect(),
            last_group_id: None,
            chart_review_focus_right: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DataSourceConfig {
    /// 主力数据源: "tqsdk" 或 "sina"
    pub primary_source: String,
    /// 是否允许图表在主力天勤不可用时临时使用新浪（不写入本地库）
    pub fallback_enabled: bool,
    /// 快期账户
    pub tq_account: String,
    /// 快期密码
    pub tq_password: String,
    /// Python 桥接服务端口 (默认 8765)
    pub bridge_port: u16,
    /// 是否由主程序自动启动 Python Sidecar 桥接进程
    pub auto_spawn_bridge: bool,
    /// Python 可执行文件路径 (可选，留空则自动搜索系统环境)
    pub python_path: Option<String>,
}

impl Default for DataSourceConfig {
    fn default() -> Self {
        Self {
            primary_source: "tqsdk".to_string(),
            fallback_enabled: true,
            tq_account: String::new(),
            tq_password: String::new(),
            bridge_port: 8765,
            auto_spawn_bridge: true,
            python_path: None,
        }
    }
}

/// 行情路由模式。`§9.1` 的固定四层优先级：强制 > disabled > observe > auto。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteRouteMode {
    /// 不自动切换：有强制用强制，否则按 `preferred_ports` 的确定性顺序选源。
    Disabled,
    /// 默认：选源规则与 `disabled` 完全相同，只额外输出"若 auto 会切到谁"的影子决策。
    #[default]
    Observe,
    /// 健康检查 + 自动切换 + 风险栅栏。
    Auto,
}

impl QuoteRouteMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Observe => "observe",
            Self::Auto => "auto",
        }
    }
}

/// 行情源分级与自动切换配置。
///
/// 默认组合（`mode=observe` + `forced_*=空` + `preferred_ports=[]`）必须保证
/// **升级本身不改变任何在跑的行情源**（文档 §9.3 升级不变性）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QuoteRouteConfig {
    /// disabled | observe | auto
    pub mode: QuoteRouteMode,
    /// 人工指定的 CTP 端口尝试顺序；空 = 沿用当前已生效的源。
    pub preferred_ports: Vec<u16>,
    /// 仅禁止这些 CTP 端口参与行情路由，不影响相同端口的交易柜台。
    pub disabled_ctp_market_ports: Vec<u16>,
    /// 是否允许 SimNow（broker_id=9999）作为候选。
    pub allow_simnow: bool,
    /// 是否允许天勤作为候选/兜底。
    pub allow_tianqin: bool,

    /// 最高优先级强制："" | "ctp" | "tianqin"，任何 mode 都不得覆盖。
    pub forced_source: String,
    /// 0 = 不强制；非 0 时只允许该 CTP 端口。
    pub forced_ctp_port: u16,

    /// L1 风险关键合约覆盖率下限（硬门槛）。
    pub key_coverage_min: f64,
    /// L2 逐交易所覆盖率下限。
    pub exchange_coverage_min: f64,
    /// L3 普通合约总体覆盖率下限。
    pub overall_coverage_min: f64,
    /// 连续多少次采样判定失败才降级（2s/次）。
    pub fail_threshold: u32,

    /// 预检窗口。
    pub probe_window_secs: u64,
    /// 预检样本上限（哨兵优先保留；关键合约全量纳入，不截断）。
    pub probe_contracts_max: usize,
    /// 无基线时"弱合格"的绝对时间窗。
    pub first_probe_stale_limit_secs: f64,

    /// 切换提交前等待首条有效 tick 的超时。
    pub commit_timeout_ms: u64,
    /// 解除入场阻断前需要的连续有效 tick 数。
    pub warmup_ticks: u32,

    /// 仅约束常规迁移。
    pub cooldown_secs: u64,
    /// 同源反复切回的最小间隔，防抖动。
    pub emergency_cooldown_secs: u64,
    /// 预检失败候选的封禁时长。
    pub blacklist_secs: u64,

    /// 切换后是否保留旧源全量订阅。
    pub hot_standby: bool,

    /// 静默自证门槛：连续多少次采样「零有效 tick」判为主源停推。
    ///
    /// 采样是 2s/次，默认 10 = 20 秒。这个判据**不要求备源反证**——
    /// 2026-12-09 09:00 主源停推 36 秒，就因为备源被封、没人能给主源定罪，
    /// 系统一路报平安。
    pub silent_streak_samples: u32,
    /// 每个交易节最多触发几次「自证静默 → 切源」，防止在新源上反复震荡。
    pub silent_switch_max_per_session: u32,
    /// 天勤兜底后回切首选 CTP 的独立冷却（秒）。
    ///
    /// 不复用 `emergency_cooldown_secs`：那一项是防"同源来回切"的，
    /// 语义不同，混用会让兜底期间的回切被无关的冷却卡住。
    pub tianqin_failback_cooldown_secs: u64,
}

impl Default for QuoteRouteConfig {
    fn default() -> Self {
        Self {
            mode: QuoteRouteMode::Observe,
            preferred_ports: Vec::new(),
            disabled_ctp_market_ports: Vec::new(),
            allow_simnow: true,
            allow_tianqin: true,
            forced_source: String::new(),
            forced_ctp_port: 0,
            key_coverage_min: 1.0,
            exchange_coverage_min: 0.9,
            overall_coverage_min: 0.8,
            fail_threshold: 3,
            probe_window_secs: 5,
            probe_contracts_max: 5,
            first_probe_stale_limit_secs: 180.0,
            commit_timeout_ms: 3000,
            warmup_ticks: 2,
            cooldown_secs: 300,
            emergency_cooldown_secs: 60,
            blacklist_secs: 600,
            hot_standby: false,
            silent_streak_samples: 10,
            silent_switch_max_per_session: 2,
            tianqin_failback_cooldown_secs: 120,
        }
    }
}

impl QuoteRouteConfig {
    /// 归一化后的强制源类型：`None` = 不强制，`Some("ctp"|"tianqin")`。
    pub fn forced_kind(&self) -> Option<&'static str> {
        match self.forced_source.trim().to_ascii_lowercase().as_str() {
            "ctp" => Some("ctp"),
            "tianqin" => Some("tianqin"),
            _ => None,
        }
    }

    /// 强制 CTP 端口（`0` = 不强制；强制天勤时端口强制让位给类型强制）。
    pub fn forced_port(&self) -> Option<u16> {
        if self.forced_ctp_port == 0 || self.forced_kind() == Some("tianqin") {
            return None;
        }
        Some(self.forced_ctp_port)
    }

    /// 端口是否被明确禁止参与行情路由。
    pub fn market_port_disabled(&self, port: u16) -> bool {
        self.disabled_ctp_market_ports.contains(&port)
    }

    /// 实际生效的模式：`auto` 缺少显式候选顺序时降级为 `observe`（文档 §9.2）。
    pub fn effective_mode(&self) -> (QuoteRouteMode, Option<&'static str>) {
        if self.mode == QuoteRouteMode::Auto
            && self.preferred_ports.is_empty()
            && self.forced_port().is_none()
            && self.forced_kind() != Some("tianqin")
        {
            return (
                QuoteRouteMode::Observe,
                Some("quote_route.mode=auto 缺少 preferred_ports，已降级为 observe"),
            );
        }
        (self.mode, None)
    }

    /// 启动/装载时的可读告警；空表示配置自洽。
    pub fn validate(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let raw = self.forced_source.trim().to_ascii_lowercase();
        if !raw.is_empty() && !matches!(raw.as_str(), "ctp" | "tianqin") {
            warnings.push(format!(
                "quote_route.forced_source=\"{}\" 无效（只支持 \"ctp\" / \"tianqin\"），已忽略",
                self.forced_source
            ));
        }
        if self.forced_ctp_port != 0 && raw == "tianqin" {
            warnings.push(
                "quote_route.forced_ctp_port 与 forced_source=tianqin 冲突，端口强制已忽略".into(),
            );
        }
        if self.mode == QuoteRouteMode::Auto && self.preferred_ports.is_empty() {
            warnings.push("quote_route.mode=auto 缺少 preferred_ports，实际按 observe 运行".into());
        }
        for (name, value) in [
            ("key_coverage_min", self.key_coverage_min),
            ("exchange_coverage_min", self.exchange_coverage_min),
            ("overall_coverage_min", self.overall_coverage_min),
        ] {
            if !(0.0..=1.0).contains(&value) {
                warnings.push(format!(
                    "quote_route.{name}={value} 超出 [0,1]，已按边界值生效"
                ));
            }
        }
        if self.probe_window_secs == 0 {
            warnings.push("quote_route.probe_window_secs=0 会让预检必然超时，已按 1s 生效".into());
        }
        if self.commit_timeout_ms == 0 {
            warnings
                .push("quote_route.commit_timeout_ms=0 会禁止任何切换，已按 1000ms 生效".into());
        }
        if self.forced_ctp_port != 0 && !self.preferred_ports.contains(&self.forced_ctp_port) {
            // 强制端口优先于 preferred_ports，这里只是提示配置冗余/矛盾。
            warnings.push(format!(
                "quote_route.forced_ctp_port={} 不在 preferred_ports 中；强制端口拥有最高优先级",
                self.forced_ctp_port
            ));
        }
        if self.forced_ctp_port != 0 && self.market_port_disabled(self.forced_ctp_port) {
            warnings.push(format!(
                "quote_route.forced_ctp_port={} 同时位于 disabled_ctp_market_ports，强制绑定不会生效",
                self.forced_ctp_port
            ));
        }
        for port in &self.disabled_ctp_market_ports {
            if self.preferred_ports.contains(port) {
                warnings.push(format!(
                    "quote_route 端口 {port} 同时出现在 preferred_ports 与 disabled_ctp_market_ports，已按禁用处理"
                ));
            }
        }
        warnings
    }

    pub fn key_coverage_min(&self) -> f64 {
        self.key_coverage_min.clamp(0.0, 1.0)
    }

    pub fn exchange_coverage_min(&self) -> f64 {
        self.exchange_coverage_min.clamp(0.0, 1.0)
    }

    pub fn overall_coverage_min(&self) -> f64 {
        self.overall_coverage_min.clamp(0.0, 1.0)
    }

    pub fn probe_window(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.probe_window_secs.max(1))
    }

    pub fn commit_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.commit_timeout_ms.max(1000))
    }

    pub fn fail_threshold(&self) -> u32 {
        self.fail_threshold.max(1)
    }
}

/// 首次运行兼容导入旧 email.toml（文件不存在时返回默认设置）。
pub fn import_email_toml(path: &Path) -> Result<EmailSettings> {
    if !path.exists() {
        return Ok(EmailSettings::default());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("无法读取邮件配置 {}", path.display()))?;

    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    struct FileConfig {
        smtp: FileSmtp,
        mail: FileMail,
    }
    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    struct FileSmtp {
        host: String,
        port: Option<u16>,
        user: String,
        password: String,
        from: String,
    }
    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    struct FileMail {
        to: Vec<String>,
        enabled: Option<bool>,
    }

    let cfg: FileConfig =
        toml::from_str(&text).with_context(|| format!("解析邮件配置失败 {}", path.display()))?;

    let mut s = EmailSettings::default();
    if !cfg.smtp.host.trim().is_empty() {
        s.smtp_host = cfg.smtp.host;
    }
    if let Some(port) = cfg.smtp.port {
        s.smtp_port = port;
    }
    let first_recipient = cfg
        .mail
        .to
        .first()
        .cloned()
        .unwrap_or_else(|| EmailSettings::default().to);
    s.smtp_user = if cfg.smtp.user.trim().is_empty() {
        first_recipient.clone()
    } else {
        cfg.smtp.user
    };
    s.smtp_password = cfg.smtp.password;
    s.from = if cfg.smtp.from.trim().is_empty() {
        s.smtp_user.clone()
    } else {
        cfg.smtp.from
    };
    if !cfg.mail.to.is_empty() {
        s.to = cfg.mail.to.join(",");
    }
    if let Some(enabled) = cfg.mail.enabled {
        s.enabled = enabled;
    }
    Ok(s)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(".bak");
    path.with_file_name(name)
}

fn get_str(map: &HashMap<String, String>, key: &str, default: &str) -> String {
    map.get(key).cloned().unwrap_or_else(|| default.to_string())
}

fn get_bool(map: &HashMap<String, String>, key: &str, default: bool) -> bool {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn get_u64(map: &HashMap<String, String>, key: &str, default: u64) -> u64 {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn get_usize(map: &HashMap<String, String>, key: &str, default: usize) -> usize {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn get_u16(map: &HashMap<String, String>, key: &str, default: u16) -> u16 {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn default_logic_version() -> String {
    "1".to_string()
}

fn default_chart_show_first_signal() -> bool {
    true
}

fn default_mobile_chart_fullscreen_bars() -> u64 {
    180
}

fn default_score_pill_full_score() -> f64 {
    3.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_roundtrip_through_json() {
        let config = Config::default();
        let json = serde_json::to_string(&config).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.app_config.auto_start_scheduler, true);
        assert_eq!(back.app_config.logic_version, "1");
        assert_eq!(back.scheduler.refresh_interval_secs, 300);
        assert_eq!(back.scheduler.scan_interval_secs, 900);
        assert_eq!(back.scheduler.trading_only, true);
        assert_eq!(back.fetch.request_interval_ms, 400);
        assert_eq!(back.fetch.minutely_budget, 60);
        assert_eq!(back.fetch.backfill_count, 1000);
        assert_eq!(back.fetch.incremental_count, 10);
        assert_eq!(back.quote.poll_interval_ms, 3000);
        assert_eq!(back.quote.request_interval_ms, 200);
        assert_eq!(back.quote.minutely_budget, 120);
        assert_eq!(back.notify.in_app_new_pattern, true);
        assert_eq!(back.notify.new_pattern_min_score, 0.0);
        assert_eq!(back.notify.in_app_entry_trigger, true);
        assert_eq!(back.notify.system_entry_trigger, false);
        assert_eq!(back.preclose.enabled, true);
        assert_eq!(back.preclose.schema_version, PRECLOSE_CONFIG_SCHEMA_VERSION);
        assert_eq!(back.preclose.lead_secs, 180);
        assert_eq!(back.preclose.horizon_minutes, 60);
        assert_eq!(back.log.level, "info");
        assert_eq!(back.ui.flash_ms, 900);
        assert_eq!(back.ui.breathe_hold_ms, 5000);
        assert_eq!(back.ui.min_bar_spacing, 8);
        assert_eq!(back.ui.chart_display_bars, 140);
        assert_eq!(back.ui.mobile_chart_fullscreen_bars, 180);
        assert_eq!(back.ui.chart_right_gap, 10);
        assert_eq!(back.ui.chart_show_first_signal, true);
        assert_eq!(back.ui.score_pill_full_score, 3.5);
        assert_eq!(
            back.ui.timeframes,
            DEFAULT_TIMEFRAMES
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert!(back.ui.last_group_id.is_none());
    }

    #[test]
    fn empty_json_uses_defaults() {
        let config: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(config.app_config.auto_start_scheduler, true);
        assert_eq!(config.app_config.logic_version, "1");
        assert_eq!(config.fetch.request_interval_ms, 400);
        assert_eq!(config.quote.poll_interval_ms, 3000);
        assert_eq!(config.log.level, "info");
        assert_eq!(config.notify.new_pattern_min_score, 0.0);
        assert_eq!(config.preclose.lead_secs, 180);
        assert_eq!(config.preclose.horizon_minutes, 60);
        assert_eq!(
            config.preclose.schema_version,
            PRECLOSE_CONFIG_SCHEMA_VERSION
        );
        assert_eq!(config.ui.score_pill_full_score, 3.5);
    }

    #[test]
    fn partial_json_keeps_unknown_fields_out() {
        let json = r#"{"scheduler":{"refresh_interval_secs":600}}"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.scheduler.refresh_interval_secs, 600);
        assert_eq!(config.scheduler.scan_interval_secs, 900);
        assert_eq!(config.app_config.auto_start_scheduler, true);
    }

    #[test]
    fn notify_threshold_roundtrips_through_json() {
        let mut config = Config::default();
        config.notify.new_pattern_min_score = 3.5;
        let json = serde_json::to_string(&config).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.notify.new_pattern_min_score, 3.5);
    }

    #[tokio::test]
    async fn upgrades_old_preclose_default_to_one_hour_only_once() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let dir = std::env::temp_dir().join(format!(
            "ntrend-config-test-{}-preclose-v2",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"preclose":{"enabled":true,"lead_secs":180,"horizon_minutes":30,"in_app_notify":true}}"#,
        )
        .unwrap();

        let mut upgraded = Config::load(&path, &db).await.unwrap();
        assert_eq!(upgraded.preclose.horizon_minutes, 60);
        assert_eq!(
            upgraded.preclose.schema_version,
            PRECLOSE_CONFIG_SCHEMA_VERSION
        );

        // 版本标记已落盘后，30 分钟可作为用户的显式选择被保留。
        upgraded.preclose.horizon_minutes = 30;
        upgraded.save(&path).unwrap();
        let reloaded = Config::load(&path, &db).await.unwrap();
        assert_eq!(reloaded.preclose.horizon_minutes, 30);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn migrates_legacy_db_settings_and_keeps_runtime_keys() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let mut map = HashMap::new();
        map.insert("refresh_interval_secs".into(), "600".into());
        map.insert("scan_interval_secs".into(), "1800".into());
        map.insert("trading_only".into(), "false".into());
        map.insert("request_interval_ms".into(), "500".into());
        map.insert("minutely_budget".into(), "45".into());
        map.insert("backfill_count".into(), "500".into());
        map.insert("incremental_count".into(), "5".into());
        map.insert("auto_start_scheduler".into(), "false".into());
        map.insert("log_level".into(), "debug".into());
        map.insert("email.enabled".into(), "false".into());
        map.insert("email.to".into(), "a@b.com".into());
        map.insert("email.from".into(), "c@d.com".into());
        map.insert("email.smtp_host".into(), "smtp.test".into());
        map.insert("email.smtp_port".into(), "587".into());
        map.insert("email.smtp_user".into(), "user".into());
        map.insert("email.smtp_password".into(), "secret".into());
        // 运行时键：迁移后必须保留
        map.insert(
            "scheduler_last_refresh".into(),
            "2026-08-06 09:00:00".into(),
        );
        map.insert("names_enriched".into(), "1".into());
        repo::set_settings(&db, &map).await.unwrap();

        let dir =
            std::env::temp_dir().join(format!("ntrend-config-test-{}-migrate", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        let config = Config::load(&path, &db).await.unwrap();
        assert_eq!(config.scheduler.refresh_interval_secs, 600);
        assert_eq!(config.scheduler.scan_interval_secs, 1800);
        assert_eq!(config.scheduler.trading_only, false);
        assert_eq!(config.fetch.request_interval_ms, 500);
        assert_eq!(config.fetch.minutely_budget, 45);
        assert_eq!(config.fetch.backfill_count, 500);
        assert_eq!(config.fetch.incremental_count, 5);
        assert_eq!(config.app_config.auto_start_scheduler, false);
        assert_eq!(config.app_config.logic_version, "1");
        assert_eq!(config.log.level, "debug");
        assert_eq!(config.email.enabled, false);
        assert_eq!(config.email.to, "a@b.com");
        assert_eq!(config.email.smtp_password, "secret");
        assert_eq!(config.quote.poll_interval_ms, 3000);
        assert_eq!(config.ui.score_pill_full_score, 3.5);

        // 配置键已删除，运行时键保留
        let rest = repo::all_settings(&db).await.unwrap();
        assert!(!rest.contains_key("refresh_interval_secs"));
        assert!(!rest.contains_key("email.smtp_password"));
        assert_eq!(
            rest.get("scheduler_last_refresh").map(String::as_str),
            Some("2026-08-06 09:00:00")
        );
        assert_eq!(rest.get("names_enriched").map(String::as_str), Some("1"));
        assert!(path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn corrupt_config_is_backed_up_and_recreated() {
        let db = crate::storage::connect(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let dir =
            std::env::temp_dir().join(format!("ntrend-config-test-{}-corrupt", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ not json }").unwrap();

        let config = Config::load(&path, &db).await.unwrap();
        assert_eq!(config.log.level, "info");
        assert!(path.with_file_name("config.json.bak").exists());
        assert!(path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_email_toml_defaults_when_missing() {
        let s = import_email_toml(Path::new("__missing_email.toml")).unwrap();
        assert_eq!(s.to, EmailSettings::default().to);
    }

    /// §9.3 升级不变性：默认配置的结果必须是"源不动"。
    #[test]
    fn quote_route_defaults_never_move_the_source() {
        let route = QuoteRouteConfig::default();
        assert_eq!(route.mode, QuoteRouteMode::Observe);
        assert!(route.preferred_ports.is_empty());
        assert_eq!(route.forced_kind(), None);
        assert_eq!(route.forced_port(), None);
        assert_eq!(route.effective_mode().0, QuoteRouteMode::Observe);
        assert!(route.validate().is_empty(), "{:?}", route.validate());
    }

    #[test]
    fn quote_route_auto_without_candidates_degrades_to_observe() {
        let mut route = QuoteRouteConfig {
            mode: QuoteRouteMode::Auto,
            ..QuoteRouteConfig::default()
        };
        let (mode, reason) = route.effective_mode();
        assert_eq!(mode, QuoteRouteMode::Observe);
        assert!(reason.is_some());
        assert!(!route.validate().is_empty());

        // 强制端口本身就是显式候选顺序，auto 可以保留。
        route.forced_ctp_port = 8766;
        assert_eq!(route.effective_mode().0, QuoteRouteMode::Auto);

        // 显式 preferred_ports 同理。
        route.forced_ctp_port = 0;
        route.preferred_ports = vec![8769, 8766];
        assert_eq!(route.effective_mode().0, QuoteRouteMode::Auto);
    }

    #[test]
    fn quote_route_forced_source_and_port_precedence() {
        let mut route = QuoteRouteConfig {
            forced_source: "CTP".into(),
            forced_ctp_port: 8770,
            ..QuoteRouteConfig::default()
        };
        assert_eq!(route.forced_kind(), Some("ctp"));
        assert_eq!(route.forced_port(), Some(8770));

        // 强制天勤时端口强制让位给类型强制。
        route.forced_source = "tianqin".into();
        assert_eq!(route.forced_kind(), Some("tianqin"));
        assert_eq!(route.forced_port(), None);
        assert!(!route.validate().is_empty());

        // 无效取值被忽略而非静默生效。
        route.forced_source = "ctp-typo".into();
        assert_eq!(route.forced_kind(), None);
        assert!(route.validate().iter().any(|w| w.contains("无效")));
    }

    #[test]
    fn quote_route_roundtrips_through_json() {
        let mut config = Config::default();
        config.quote_route.mode = QuoteRouteMode::Auto;
        config.quote_route.preferred_ports = vec![8766, 8770];
        config.quote_route.hot_standby = true;
        let json = serde_json::to_string(&config).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.quote_route.mode, QuoteRouteMode::Auto);
        assert_eq!(back.quote_route.preferred_ports, vec![8766, 8770]);
        assert!(back.quote_route.hot_standby);
        assert_eq!(back.quote_route.probe_window_secs, 5);
        assert_eq!(back.quote_route.first_probe_stale_limit_secs, 180.0);
    }
}
