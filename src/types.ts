// 与 Rust 侧 DTO/实体一一对应的类型定义

export interface SymbolRow {
  code: string
  name: string
  variety: string
  exchange: string
  node: string
  watchlist: boolean
  enabled: boolean
  /** 最小变动价位（tick）；0 表示未显式设置，扫描时用内置默认表兜底 */
  tick_size: number
  /** 是否关注该品种 */
  is_followed?: boolean
  created_at: string
  updated_at: string
}

/** 新浪期货合约搜索结果（标题栏搜索提示用），可能包含不同月份的合约 */
export interface ContractSuggestion {
  code: string
  name: string
  variety: string
  exchange: string
  node: string
}

export interface GroupRow {
  id: number
  name: string
  sort_index: number
}

export interface KlineRow {
  symbol: string
  timeframe: string
  ts: string
  open: number
  high: number
  low: number
  close: number
  volume: number
  hold: number
  source: string
  /** 连续合约换月后的第一根K线 */
  rollover: boolean
}

export interface ChartKlineResponse {
  rows: KlineRow[]
  status: 'tqsdk' | 'tq_unavailable' | 'sina_consistent' | 'sina_mismatch' | 'sina_unverified' | 'tqsdk_recovery_pending' | string
  message: string
  series_revision?: number | null
  partial_bar?: KlineRow | null
}

export interface ChartHistoryUpdate {
  symbol: string
  previous_revision?: number
  series_revision?: number
  full_reload_required: boolean
  bars?: KlineRow[]
}

/** 当前周期 MA20 长期趋势线的一个数据点 */
export interface TrendPointDto {
  ts: string
  value: number
  direction: string
}

export interface IntradayPoint {
  ts: string
  price: number
  avg_price: number
  volume: number
}

export interface IntradayChartResponse {
  symbol: string
  prev_settle: number
  points: IntradayPoint[]
}

export interface SwingDto {
  index: number
  price: number
  is_high: boolean
  ts: string
}

/** 箱体信号元数据：上下轨价格、触碰次数与箱体首末时间 */
export interface BoxDto {
  upper: number
  lower: number
  upper_touches: number
  lower_touches: number
  first_ts: string
  last_ts: string
}

/** 用户手工绘制的单一价位区域。 */
export interface ManualLevelDto {
  id: number
  symbol: string
  timeframe: string
  name: string
  start_ts: string
  end_ts: string | null
  zone_low: number
  zone_high: number
  role: 'unknown' | 'support' | 'resistance' | string
  role_override: 'auto' | 'support' | 'resistance' | string
  role_confidence: number
  status: 'active' | 'paused' | 'broken' | 'archived' | string
  monitor_enabled: boolean
  current_phase: string
  last_event_ts: string | null
  created_at: string
  updated_at: string
}

export interface ManualLevelEvent {
  id: number
  level_id: number
  symbol: string
  timeframe: string
  event_type: string
  role: string | null
  bar_ts: string | null
  price: number | null
  reason: string
  phase: string
  role_confidence: number
  volume_ratio: number | null
  created_at: string
}

export interface ManualLevelAlert {
  level_id: number
  symbol: string
  timeframe: string
  name: string
  event_type: string
  role: string
  role_confidence: number
  bar_ts: string | null
  price: number | null
  reason: string
  phase: string
  volume_ratio: number | null
}

export interface ManualLevelInput {
  symbol: string
  timeframe: string
  name: string
  start_ts: string
  end_ts: string | null
  zone_low: number
  zone_high: number
  role_override: 'auto' | 'support' | 'resistance'
  monitor_enabled: boolean
}

export interface PatternDto {
  quality?: SignalQualityDto | null
  number: number
  level: string
  /** 分析版本：1 = 原逻辑，2 = 严格N字 + 箱体；旧记录默认视为 1 */
  logic_version: string
  /** 2026-08-14：预警K线类型；质量分已计入 score */
  warning_kind?: string
  direction: string
  grade: string
  s0: SwingDto
  s1: SwingDto
  s2: SwingDto
  a_bars: number
  b_bars: number
  a_move: number
  b_move: number
  retracement: number
  state: string
  category: string
  entry: number
  stop: number
  target: number
  risk: number
  space: number
  rr: number
  score: number
  warning_ts: string | null
  trigger_ts: string | null
  /** 触发bar量能：成交量 / 前20根15m均量 */
  vol_ratio: number | null
  /** 触发bar之后还有K线，量能已走完可确认 */
  vol_confirmed: boolean
  /** 触发K线相对入场价的追价深度（按R归一化），触发K线收盘前只有实时值 */
  trigger_overshoot_r?: number | null
  /** 箱体信号元数据（仅 level="box" 时存在） */
  box?: BoxDto | null
  note: string
  active: boolean
  trend_state: string
  trend_bonus: number
  trend_label: string
  outcome?: string
  exit_reason?: string
  r_multiple?: number | null
}

export interface TrendDto {
  direction: string
  direction_label: string
  ma20: number
  slope: number
  price_vs_ma: number
  higher_highs: boolean
  higher_lows: boolean
  lower_highs: boolean
  lower_lows: boolean
}

export interface AnalysisDetail {
  symbol: string
  trend60: TrendDto
  signals: PatternDto[]
  full_report: string
}

/** 前向信号事件：预警K线收盘即创建，AB端点/预警K线/入场评分落库后永不回改 */
export interface EnergyRegime {
  peers_pct?: Record<string, number>
  version: string
  observed_at: string
  as_of: string | null
  status: 'risk' | 'normal' | 'unavailable'
  reason: string | null
  efficiency: number | null
  reversed: boolean | null
  openings: [string, number][]
}

export interface EnergyBarObservation {
  bar_end: string
  snapshot: EnergyRegime
}

export interface PatternEvent {
  continuation?: import('./utils/continuation').Continuation | null
  energy_regime?: EnergyRegime | null
  quality?: SignalQualityDto | null
  id: number
  symbol: string
  direction: string
  grade: string
  level: string
  s0_ts: string
  s0_price: number
  s1_ts: string
  s1_price: number
  s2_ts: string
  s2_price: number
  a_move: number
  b_move: number
  a_bars: number
  b_bars: number
  retracement: number
  warning_ts: string
  detected_at: string
  warning_kind: string
  entry_score: number
  entry_score_dims: string
  entry: number
  stop: number
  target: number
  risk: number
  rr: number
  state: string
  last_advance_ts: string | null
  trigger_ts: string | null
  trigger_bar_ts: string | null
  trigger_price: number | null
  trigger_score: number | null
  trigger_volume_ratio: number | null
  overshoot_r: number | null
  hold_score: number | null
  hold_score_history: string
  outcome: string | null
  exit_reason: string | null
  exit_ts: string | null
  exit_price: number | null
  r_multiple: number | null
  mfe_r: number | null
  mae_r: number | null
  created_at: string
  updated_at: string
}

export interface PrecloseSignal {
  id: number
  symbol: string
  direction: string
  session_close_ts: string
  emitted_at: string
  reference_price: number
  parent_event_id: number
  entry: number
  stop: number
  target: number
  risk: number
  state: 'precheck' | 'confirmed' | 'invalidated' | 'superseded' | 'observed' | string
  confirmed_at: string | null
  invalid_reason: string | null
  next_open_ts: string | null
  next_open_price: number | null
  gap_pct: number | null
  mfe_r: number | null
  mae_r: number | null
  outcome: 'win' | 'loss' | 'timeout' | 'ambiguous' | string | null
  outcome_ts: string | null
  horizon_minutes: number
  created_at: string
  updated_at: string
}

/** 基于当前未收盘15m K线临时推演的潜在预警候选 */
export interface PrecloseCandidate {
  id: number
  symbol: string
  direction: string
  level: string
  grade: string
  warning_ts: string
  session_close_ts: string
  emitted_at: string
  last_seen_at: string
  reference_price: number
  entry_score: number
  entry_score_dims: string
  warning_kind: string
  s0_ts: string
  s0_price: number
  s1_ts: string
  s1_price: number
  s2_ts: string
  s2_price: number
  a_move: number
  b_move: number
  a_bars: number
  b_bars: number
  retracement: number
  entry: number
  stop: number
  target: number
  risk: number
  rr: number
  provisional_fingerprint: string
  state: 'provisional' | 'confirmed' | 'invalidated' | string
  parent_event_id: number | null
  invalid_reason: string | null
  created_at: string
  updated_at: string
}

export interface SymbolFailure {
  symbol: string
  reason: string
}

export type SingleBarKind = "hammer" | "needle"

export interface SingleBarEvent {
  symbol: string
  timeframe: "15m"
  kind: SingleBarKind
  label: string
  trigger_bar_ts: string
  expire_bar_ts: string
  triggerTime: number
  expireTime: number
  price: number
  high: number
  low: number
}

export interface ScanResult {
  continuation_by_event?: Record<string, import('./utils/continuation').Continuation>
  energy_by_event?: Record<string, EnergyRegime>
  quality_by_event?: Record<string, SignalQualityDto>
  scanned: number
  active_count: number
  summary: string
  signals: PatternEvent[]
  new_warnings: PatternEvent[]
  newly_triggered: PatternEvent[]
  failed: SymbolFailure[]
  single_bars?: SingleBarEvent[]
}

/** Closed-bar fast-path delta. result.signals contains changed rows only, not
 * a full market snapshot; do not feed it to applyScanResult(). */
export interface SymbolScanDelta {
  symbol: string
  bar_end: string
  result: ScanResult
}

export interface RefreshStats {
  succeeded: number
  failures: number
  history_revisions?: Record<string, number>
}

export interface EmailSettings {
  enabled: boolean
  to: string
  from: string
  smtp_host: string
  smtp_port: number
  smtp_user: string
  smtp_password?: string
  signal_warning_enabled?: boolean
  signal_trigger_enabled?: boolean
  signal_preclose_enabled?: boolean
  signal_single_bar_enabled?: boolean
  trade_open_enabled?: boolean
  trade_close_enabled?: boolean
  trade_instances?: string[]
}

export interface AppConfig {
  auto_start_scheduler: boolean
  /** 信号分析版本：1 = 原逻辑，2 = 严格N字 + 箱体 */
  logic_version: string
}

export interface SchedulerConfig {
  refresh_interval_secs: number
  scan_interval_secs: number
  trading_only: boolean
}

export interface FetchConfig {
  request_interval_ms: number
  minutely_budget: number
  backfill_count: number
  incremental_count: number
}

export interface QuoteConfig {
  poll_interval_ms: number
  request_interval_ms: number
  minutely_budget: number
}

export interface NotifyConfig {
  /** 局内新形态通知：扫描发现新的即将触发形态时弹卡片通知 */
  in_app_new_pattern: boolean
  /** 新形态通知的最低形态评分：低于该阈值的即将触发形态不提醒 */
  new_pattern_min_score: number
  /** 局内触发价通知：实时行情触及形态入场价时弹右下角通知（持久，需手动关闭） */
  in_app_entry_trigger: boolean
  /** 系统级触发价通知：入场价提醒同时发送系统通知 */
  system_entry_trigger: boolean
}

export interface PrecloseConfig {
  schema_version: number
  enabled: boolean
  lead_secs: number
  horizon_minutes: number
  in_app_notify: boolean
}

export interface LogConfig {
  level: string
}

export interface UiConfig {
  flash_ms: number
  breathe_hold_ms: number
  min_bar_spacing: number
  /** 点击进入K线图时默认展示的K线根数 */
  chart_display_bars: number
  /** 移动端全屏时默认展示的K线根数 */
  mobile_chart_fullscreen_bars?: number
  /** K线图默认向左移动距离（根） */
  chart_right_gap: number
  /** 进入K线图时默认显示首个信号形态 */
  chart_show_first_signal: boolean
  /** 列表页/表格状态胶囊完整显示的最低评分；每低 0.2 分缩小变浅一档 */
  score_pill_full_score: number
  /** 启用的K线周期，K线页切换栏只显示勾选的周期 */
  timeframes: string[]
  /** 上次打开的分组表格（null=全部品种），应用启动后恢复 */
  last_group_id: number | null
  chart_review_focus_right: boolean
}

export interface DataSourceConfig {
  /** 主力数据源: "tqsdk" 或 "sina" */
  primary_source: string
  /** 是否允许图表在天勤不可用时临时使用新浪；临时数据不入库 */
  fallback_enabled: boolean
  /** 快期账户 */
  tq_account: string
  /** 快期密码 */
  tq_password: string
  /** Python 桥接服务端口 (默认 8765) */
  bridge_port: number
  /** 是否由主程序自动启动 Python Sidecar 桥接进程 */
  auto_spawn_bridge: boolean
  /** Python 可执行文件路径 (可选，留空则自动搜索系统环境) */
  python_path: string | null
}

export interface Config {
  app_config: AppConfig
  scheduler: SchedulerConfig
  fetch: FetchConfig
  quote: QuoteConfig
  email: EmailSettings
  notify: NotifyConfig
  preclose: PrecloseConfig
  log: LogConfig
  ui: UiConfig
  data_source: DataSourceConfig
}

/** 入场价触发命中：最新价已触及某形态入场点（做空=跌破，做多=突破） */
export interface EntryTriggerHit {
  event_id: number
  symbol: string
  name: string
  direction: string
  level: string
  grade: string
  entry: number
  latest: number
}

export interface SchedulerStatus {
  running: boolean
  last_refresh: string | null
  last_scan: string | null
  active_data_source?: string
}

export interface MarketSnapshot {
  code: string
  latest: number | null
  change_pct: number | null
}

export interface AppInfo {
  name: string
  version: string
  platform?: string
  is_mobile?: boolean
}

/** 复盘统计：单个分组（总体或某个维度分组） */
export interface GroupStat {
  key: string
  /** 实例数（结构键去重后） */
  n: number
  /** 未结算（open/数据不足） */
  pending: number
  no_trigger: number
  /** 已结算（win + loss，含 time_exit/no_follow 按 R 正负计入） */
  settled: number
  wins: number
  losses: number
  /** 窗口内跨过换月、不计入盈亏统计 */
  rollover: number
  /** 入场被跳空穿越的笔数 */
  gap_entry: number
  /** 止损被跳空穿越的笔数 */
  gap_exit: number
  win_rate: number | null
  avg_r: number | null
  avg_bars: number | null
  avg_win_r: number | null
  avg_loss_r: number | null
  payoff: number | null
  profit_factor: number | null
  r_ge1_rate: number | null
  r_ge2_rate: number | null
  mfe_ge1_rate: number | null
  mae_le_neg1_rate: number | null
  avg_r_mfe_ge1: number | null
  avg_r_mae_le_neg1: number | null
  avg_net_r: number | null
  ext_target_n: number
  tp1_exits: number
  tp2_exits: number
  tp2_conversion: number | null
  tp2_of_ext_rate: number | null
}

export interface ReviewStats {
  sim_version: number
  overall: GroupStat
  groups: GroupStat[]
}

/** 复盘页明细表一行 */
export interface OutcomeDetail {
  quality?: SignalQualityDto | null
  review_scores?: ReviewScoreDto | null
  event_id: number
  symbol: string
  logic_version: string
  warning_kind: string
  warning_ts: string
  detected_at: string
  direction: string
  level: string
  grade: string
  entry_score: number
  entry_score_dims: string
  s0_ts: string
  s0_price: number
  s1_ts: string
  s1_price: number
  s2_ts: string
  s2_price: number
  entry: number
  stop: number
  target: number
  risk: number
  rr: number
  created_at: string
  state: string
  outcome: string
  exit_reason: string
  trigger_ts: string | null
  trigger_bar_ts: string | null
  trigger_price: number | null
  trigger_score: number | null
  trigger_volume_ratio: number | null
  overshoot_r: number | null
  hold_score: number | null
  exit_ts: string | null
  exit_price: number | null
  r_multiple: number | null
  mfe_r: number | null
  mae_r: number | null
  bars_held: number | null
  a_move: number | null
  b_move: number | null
  a_bars: number | null
  b_bars: number | null
  retracement: number | null
  a_q: number | null
  a_net_move: number | null
  a_gap_sum: number | null
  a_gap_count: number | null
  a_atr: number | null
  a_too_long: boolean | null
  b_too_long: boolean | null
  b_fast: boolean | null
  b_weakening: boolean | null
  b_weakening_ratio: number | null
  net_r: number | null
  rollover_crossed: boolean
  gap_crossed_entry: boolean
  gap_crossed_exit: boolean
  /** 用户批注，按创建时间正序 */
  annotations: SignalAnnotation[]
  /** 用户是否按建议开仓；未记录为 null */
  opened: boolean | null
}

export interface OutcomeRefresh {
  updated: number
}

/** 复盘明细跳转K线图：完整形态结构 + 结局 */
export interface ReviewSignalDetail {
  event: PatternEvent
  outcome: OutcomeDetail | null
  annotations: SignalAnnotation[]
  opened: boolean | null
}

/** 用户给信号写的批注 */
export interface SignalAnnotation {
  id: number
  event_id: number
  content: string
  created_at: string
}

/** 用户是否按建议开仓的记录 */
export interface SignalDecision {
  event_id: number
  opened: boolean
  updated_at: string
}

/** 单个信号的用户记录聚合 */
export interface SignalUserData {
  annotations: SignalAnnotation[]
  opened: boolean | null
}

/** K线图上重绘复盘点位所需的出场信息 */
export interface ReviewExitOverlay {
  price: number | null
  ts: string | null
  outcome: string
  r: number | null
}

/** 最近信号明细筛选条件（全部可选，空值不过滤） */
export interface RecentOutcomeFilters {
  symbol?: string | null
  version?: string | null
  direction?: string | null
  level?: string | null
  grade?: string | null
  outcome?: string | null
  /** 多选口径：设置后优先于 outcome，支持同时看多种状态/结果/出场原因。 */
  states?: string[]
  outcomes?: ('win' | 'loss' | 'flat')[]
  exitReasons?: string[]
  terminalReasons?: string[]
  scoreMin?: number | null
  scoreMax?: number | null
  symbols?: string[]
  qualityMetric?: ReviewScoreMetric
  qualityMin?: number | null
  qualityMax?: number | null
  qualityStatus?: 'all' | 'scored' | 'unscored'
  timeField?: 'warning' | 'trigger'
  timeStart?: string | null
  timeEnd?: string | null
  /** 时间范围端点开闭：默认 [)，可切换为 (]。 */
  timeBoundary?: 'left_closed_right_open' | 'left_open_right_closed'
  hourStart?: string | null
  hourEnd?: string | null
  sortBy?: 'score_desc' | 'score_asc' | 'time_desc' | 'time_asc' | 'net_r_desc' | 'net_r_asc' | 'net_amount_desc' | 'net_amount_asc' | 'bars_held_desc' | 'bars_held_asc'
  continuationGroup?: import('./utils/continuation').ContinuationFilter | null
  sampleScope?: 'deduplicated' | 'all'
  /** 只看至少有一个策略实例已开仓或持仓的信号（服务端按实例轨迹解析）。 */
  instanceTriggered?: boolean
  /** 多选触发来源组合过滤：可包含 'benchmark' 及任意实例 ID。 */
  triggeredSources?: string[]
  /** 多选触发来源组合模式：false=并集，true=交集。 */
  triggeredMatchAll?: boolean
  /** Navigation context only; never a signal admission condition. */
  pageOffset?: number
  pageSize?: number
}

export type ReviewScoreMetric = 'old' | 'quality_v1' | 'morphology_v1' | 'quality_v2' | 'morphology_v2' | 'a_score' | 'b_score' | 'v3_clean'
export interface ReviewScoreDto {
  candidate_version: string
  status: string
  morphology_score: number | null
  quality_score: number | null
  a_score: number | null
  b_score: number | null
  levels_score: number | null
  levels_partial: boolean
  explanations: string[]
  evidence: { modules: Record<string, { title: string; facts: string[]; reading: string; limitations: string }> } | null
}
export interface ReviewPage {
  items: OutcomeDetail[]
  total: number
  scored: number
  unscored: number
  offset: number
  limit: number
  symbols: string[]
}

/** 复盘明细跳转K线图时从复盘窗口带往主窗口的上下文 */
export interface OpenReviewChartPayload {
  symbol: string
  eventId: number
  filters?: RecentOutcomeFilters
}

export type NotifyKind = 'success' | 'info' | 'warning' | 'error'

export interface NotificationSignal {
  code: string
  name: string
  direction: string
  level: string
  grade: string
  score: number
  v3_score?: number | null
  v3_mid_favorable?: boolean | null
  entry: number
  stop: number
  target: number
  time?: string | null
}

export interface NotificationEntryTrigger {
  symbol: string
  name: string
  direction: string
  entry: number
  latest: number
}

export interface NotificationSingleBar {
  symbol: string
  name: string
  label: string
  kind: string
  time: string
  price: number
}

export interface NotificationPreclose {
  symbol: string
  name?: string | null
  direction: string
  session_close_ts: string
  reference_price: number
  kind: string // 'formal_precheck' | 'provisional_candidate'
  entry_score?: number | null
  state: string
  parent_event_id?: number | null
}

export interface NewNotificationHistoryItem {
  kind: NotifyKind
  title?: string | null
  content: string
  signal?: NotificationSignal | null
  entry_trigger?: NotificationEntryTrigger | null
  single_bar?: NotificationSingleBar | null
  manual_level?: ManualLevelAlert | null
  preclose?: NotificationPreclose | null
}

export interface NotificationHistoryItem {
  id: number
  created_at: string
  kind: NotifyKind
  title?: string | null
  content: string
  signal?: NotificationSignal | null
  entry_trigger?: NotificationEntryTrigger | null
  single_bar?: NotificationSingleBar | null
  manual_level?: ManualLevelAlert | null
  preclose?: NotificationPreclose | null
}

export const TIMEFRAMES = ['5m', '15m', '30m', '60m', '120m', '240m', '1d'] as const
export type Timeframe = (typeof TIMEFRAMES)[number]

// ---- Multi-terminal & Server Architecture ----
export type ConnectionStatus = 'connected' | 'reconnecting' | 'unauthorized' | 'version_mismatch' | 'disconnected'

export interface ConnectionStateDto {
  status: ConnectionStatus
  server_url: string
  quote_delay_ms: number | null
  last_event_seq: number
}

export interface AuthRecord {
  server_url: string
  device_id: string
  device_token: string
  device_role: string
  device_name: string
}

export interface ClientLocalSettings {
  serverUrl: string
  deviceId: string
  deviceName: string
  theme: string
  chartDisplayBars: number
  mobileChartFullscreenBars?: number
  mobile_chart_fullscreen_bars?: number
  chartRightGap: number
  minBarSpacing: number
  /** 是否允许K线图同时绘制多个信号；关闭后新选择的信号会替换当前绘制 */
  chartAllowMultipleSignals: boolean
  timeframes: string[]
  lastGroupId: number | null
  desktopNotificationEnabled: boolean
  inAppNotificationEnabled?: boolean
  in_app_notification_enabled?: boolean
  notificationMinScore?: number
  notification_min_score?: number
  entryTriggerNotificationEnabled?: boolean
  entry_trigger_notification_enabled?: boolean
  manualLevelEvents?: string[]
  manual_level_events?: string[]
  backupDir?: string | null
  lastBackupDate?: string | null
  logLevel?: string
}

export interface MetaDto {
  api_version: string
  server_version: string
  required_client_version: string
  server_time: number
}

export interface ServerStatusDto {
  tq_available: boolean
  db_available: boolean
  last_refresh: string | null
  last_scan: string | null
  quote_delay_ms: number | null
  symbol_count: number
  uptime_secs: number
  active_connections: number
}

export interface ServerSettingsDto {
  configRevision: number
  appConfig: AppConfig
  scheduler: SchedulerConfig
  fetch: FetchConfig
  quote: QuoteConfig
  notify: NotifyConfig
  preclose: PrecloseConfig
  log: LogConfig
  dataSource: DataSourceConfig & { tqPasswordConfigured?: boolean }
  email: EmailSettings & { smtpPasswordConfigured?: boolean }
}

export interface ServerSettingsUpdate {
  configRevision: number
  appConfig?: Partial<AppConfig>
  scheduler?: Partial<SchedulerConfig>
  fetch?: Partial<FetchConfig>
  quote?: Partial<QuoteConfig>
  notify?: Partial<NotifyConfig>
  preclose?: Partial<PrecloseConfig>
  log?: Partial<LogConfig>
  dataSource?: Partial<DataSourceConfig> & { tqPassword?: string }
  email?: Partial<EmailSettings> & { smtpPassword?: string }
}

/** 服务端全局费用表（版本库里的活动版本）。 */
export interface FeeProfileDto {
  id: string
  products: Record<string, ContractFeesDto>
  [key: string]: unknown
}

export interface FeeRuleDto {
  fixed_yuan_per_lot: number
  notional_rate: number
}

export interface ContractFeesDto {
  open?: FeeRuleDto | null
  close_today?: FeeRuleDto | null
  close_yesterday?: FeeRuleDto | null
  roundtrip_fixed_yuan_per_lot?: number | null
}

export interface FeeScheduleView {
  version: string
  fees: FeeProfileDto
  source?: string | null
  created_at: number
}

export interface FeeScheduleInstanceResult {
  instance_id: string
  name: string
  status: 'updated' | 'unchanged' | 'skipped' | 'error'
  fee_version?: string
  previous_fee_version?: string | null
  detail?: string
}

export interface FeeScheduleUpdateResult {
  schedule: FeeScheduleView
  instances: FeeScheduleInstanceResult[]
}

export interface HolidayWindowDto {
  name: string
  block_from: string
  flat_at: string
  last_close: string
  reopen: string
}

export interface HolidayCalendarDto {
  id: string
  coverage_start: string
  coverage_end: string
  windows: HolidayWindowDto[]
}

export interface HolidayCalendarView {
  version: string
  calendar: HolidayCalendarDto
  source?: string | null
  created_at: number
}

export interface HolidayCalendarInstanceResult {
  instance_id: string
  name: string
  status: 'updated' | 'unchanged' | 'skipped' | 'error'
  calendar_version?: string
  previous_calendar_version?: string | null
  detail?: string
}

export interface HolidayCalendarUpdateResult {
  record: HolidayCalendarView
  instances: HolidayCalendarInstanceResult[]
}

export interface ConfigApplyResult {
  applied: string[]
  restartRequired: string[]
  rejected: string[]
  newRevision: number
}

export interface DeviceItemDto {
  id: string
  name: string
  role: string
  createdAt: string
  lastSeenAt?: string | null
  revokedAt?: string | null
}

export interface DeviceRegisterRequest {
  deviceName: string
  adminKey: string
}

export interface DeviceRegisterResponse {
  deviceId: string
  token: string
  role: string
  serverTime: number
}

export interface BackupStatus {
  last_backup_date: string | null
  backup_count: number
  last_error: string | null
  running: boolean
  backup_dir: string
}


// ---- V2 ----
export interface V2ModelRow { model_id: string; name: string; schema_version: string; feature_whitelist: string; train_window: string; dataset_hash: string; coefficients: string; spline_knots: string | null; metrics: string; created_at: string; }
export interface V2PredictionRow { id: number; event_id: number; model_id: string; p_win: number | null; logit: number | null; feature_hash: string; predicted_at: string; }
export interface V2ReportBundle { summary: Record<string, unknown> }

// ---- Live Trader ----
export interface CtpHealth {
  healthy: boolean
  ready: boolean
  trading_day: string
  account_id?: string
  broker_id?: string
  message?: string
  sync_pending?: boolean
  sync_error?: string | null
  login_error?: string | null
  login_error_code?: number | null
  retry_pending?: boolean
  retry_attempt?: number
  retry_elapsed_seconds?: number
  settlement_confirmed?: boolean
  user_id?: string
  account_updated_at?: number
  positions_updated_at?: number
  connected?: boolean
  logged_in?: boolean
  authenticated?: boolean
}

export interface ExecutionConfig {
  mode: 'MonitorOnly' | 'SemiAuto' | 'FullAuto'
  max_risk_percent: number
  default_large_volume: number
  default_small_volume: number
  daily_loss_limit_r: number
  order_wait_seconds?: number
  entry_offset_ticks?: number
  exit_offset_ticks?: number
  max_chase_ticks?: number
  entry_wait_seconds?: number
  max_exit_slippage_ticks?: number
  min_entry_risk_ticks?: number
  filter_long_s1_wick?: boolean
  quote_source?: 'tianqin' | 'ctp'
}

export interface TraderAccount {
  account_id: string
  pre_balance: number
  balance: number
  available: number
  margin: number
  curr_margin?: number
  close_profit: number
  position_profit: number
  commission: number
  trading_day?: string
  risk_ratio: number
  updated_at?: number
}

export interface LiveBrokerPosition {
  instrument_id: string
  direction: string
  position: number
  today_position: number
  yd_position: number
  open_cost: number
  position_cost: number
  position_profit: number
  margin: number
  volume_multiple?: number
}

export interface PositionQuoteSnapshot {
  price: number
  timestamp: number
  valid: boolean
}

export interface StrategyDefinition {
  strategy_id: string
  code_version: string
  revision: string
  exit_policy: string
  sizing_policy: string
  parameters: unknown
}

export interface StrategyOriginFields {
  strategy_id?: string
  strategy_version?: string
}

export type ExecutionClass = 'normal' | 'manual_intervention' | 'infrastructure_incident' |
  'broker_reconciliation' | 'unreviewed'
export type EvaluationStatus = 'included' | 'excluded'
export type AssessmentActor = 'system' | 'operator' | 'legacy_migration'

export interface ExecutionAssessment {
  execution_class: ExecutionClass
  evaluation_status: EvaluationStatus
  incident_id?: string | null
  note?: string | null
  classified_at: number
  classified_by: AssessmentActor
}

export interface ExecutionIncident {
  id: string
  title: string
  started_at: number
  ended_at: number
  note?: string | null
  created_at: number
  created_by: AssessmentActor
}

export interface ExecutionQualitySummary {
  included_count: number
  excluded_count: number
  unreviewed_count: number
  excluded_pnl: number
  incident_pnl: number
  by_class: Record<ExecutionClass, number | undefined>
}

export interface StrategyRevision {
  strategy_id: string
  revision: string
  definition: StrategyDefinition | null
  execution: ExecutionConfig | null
  effective_at: number | null
  first_condition_at: number | null
  first_fill_at: number | null
  previous: { strategy_id: string; revision: string } | null
  note: string | null
}
export interface TraderInstanceRow {
  instance: { id: string; name: string; account_id: string; created_at: number }
  account: { id: string; name: string; kind: 'ctp' | 'paper'; port?: number; broker_id?: string; user_id?: string; credential_ref?: string; config?: unknown }
  strategy: StrategyDefinition
  config: ExecutionConfig
  paused: boolean
  error?: string | null
}
export interface TraderInstanceCatalog {
  default_instance_id: string
  instances: TraderInstanceRow[]
  modules: { strategies: { id: string; version: string }[]; exit_policies: string[]; sizing_policies: string[]; presets?: { label: string; definition: StrategyDefinition }[] }
}

/** 实例专属 CTP 桥接的行情健康（来自 /market/health）。 */
export interface MarketBridgeHealth {
  port: number
  stream_id: string
  connected: boolean
  logged_in: boolean
  last_tick_at: number
  secs_since_tick: number | null
  latest_seq_id: number
  seq_advancing: boolean
  seq_delta_60s: number
  subscribed_count: number
  sampled_age: number
  observed: boolean
  /** 该桥接是否就是当前执行行情流的供数方；false 时只作参考，不参与判定。 */
  is_feed: boolean
}

/**
 * 实例级行情状态。
 * ok/lagging/stalled/silent/disconnected 是交易时段内的真实判定，
 * closed/paused/idle 是灰态，避免在休市或空订阅时误报。
 */
export type MarketFeedLevel = 'ok' | 'lagging' | 'stalled' | 'silent' | 'disconnected' | 'closed' | 'paused' | 'idle'

export interface MarketFeedRow {
  instance_id: string
  quote_source: 'ctp' | 'tianqin'
  paused: boolean
  contracts: number
  port: number | null
  /** 本实例桥接是否为当前执行行情流的供数方（天勤实例恒为 false）。 */
  bridge_is_feed: boolean
  level: MarketFeedLevel
  label: string
  session_open: boolean
  last_quote_at: number
  secs_since_quote: number | null
  quotes_last_minute: number
  last_instrument: string
  bridge: MarketBridgeHealth | null
}

/** 行情路由里的一个源标识。 */
export interface MarketRouteSource {
  kind: 'ctp' | 'tianqin'
  port?: number
}

/** 三层覆盖判定（L1 关键 / L2 逐所 / L3 总体），禁止跨层加权。 */
export interface MarketRouteCoverage {
  known: boolean
  l1?: number
  l3?: number
  by_exchange?: Record<string, number>
  expected?: number
  valid?: number
  key_expected?: number
  key_valid?: number
  stale_only?: boolean
  warming?: boolean
  staleness?: number | null
  skew?: number | null
  verdicts?: Record<string, string>
}

/** 候选源：capability=legacy 只能展示，不会被自动选中。 */
export interface MarketRouteCandidate {
  source: MarketRouteSource
  capability: 'full' | 'legacy'
  connected: boolean
  logged_in: boolean
  eligible: boolean
  reason: string
  probe_coverage?: number
  probe?: Record<string, unknown>
}

export interface MarketRouteHistoryEntry {
  at: number
  from: string | null
  to: string | null
  reason: string
  emergency: boolean
}

/** 全局执行行情流的路由状态（state/mode 由服务端状态机给出）。 */
export interface MarketRouteTiming {
  count: number
  avg_ms: number | null
  max_ms: number | null
  over_1s: number
}

export interface MarketRouteStatistics {
  since: string | null
  storage_error: boolean
  windows: Record<string, Array<{
    source: string
    latency: MarketRouteTiming
    outages: number
    switched: MarketRouteTiming
    probe_failed: number
    failed: number
    timeouts: number
  }>>
}

export interface MarketRouteState {
  statistics?: MarketRouteStatistics
  source: string
  port: number | null
  stream_id: string
  since: number
  source_id?: MarketRouteSource | null
  epoch?: number
  mode?: string
  state?: string
  reason?: string
  emergency?: boolean
  shadow_target?: MarketRouteSource | null
  switch_target?: MarketRouteSource | null
  pending_target?: string | null
  next_candidate?: MarketRouteSource | null
  primary_source?: MarketRouteSource | null
  using_backup?: boolean
  failures?: number
  fail_threshold?: number
  down?: boolean
  forced_source?: string
  forced_ctp_port?: number
  preferred_ports?: number[]
  disabled_ctp_market_ports?: number[]
  coverage?: MarketRouteCoverage | null
  blocked_contracts?: string[]
  candidates?: MarketRouteCandidate[]
  history?: MarketRouteHistoryEntry[]
  probe?: Record<string, unknown> | null
  committed_at?: number | null
}

export interface MarketHealthResponse {
  server_time: number
  session_open: boolean
  ok_seconds: number
  lag_seconds: number
  /** 全局执行行情流实际使用的源；多实例时可能不是该实例自己的桥接。 */
  route: MarketRouteState | null
  instances: MarketFeedRow[]
}
export interface SimnowLoginInput {
  broker_id?: string
  user_id: string
  password: string
  td_front: string
  md_front?: string
  app_id: string
  auth_code: string
}
export interface CtpConnectionSettings {
  configured: boolean
  environment?: string
  user_id?: string
  broker_id?: string
  td_front?: string
  md_front?: string
  app_id?: string
  password_saved?: boolean
  auth_code_saved?: boolean
}
export interface LiveTraderSnapshot {
  history_version?: string
  rejected_version?: string | null
  instance_id?: string
  account_id?: string
  account_kind?: 'ctp' | 'paper'
  trading_environment?: 'real' | 'simnow' | 'paper'
  paused?: boolean
  strategy?: StrategyDefinition
  strategy_revisions?: StrategyRevision[]
  strategy_diagnostics?: StrategyDiagnostics | null
  _stream_id?: string
  _revision?: number
  strategy_comparison?: StrategyComparisonSummary | null
  source?: 'server' | 'local'
  health: CtpHealth | null
  account?: TraderAccount | null
  broker_positions: LiveBrokerPosition[]
  position_quotes?: Record<string, PositionQuoteSnapshot>
  bridge_online?: boolean
  config?: ExecutionConfig
  managed_positions?: LiveManagedPosition[]
  close_progress?: PositionCloseProgress[]
  conditions?: LiveConditionOrder[]
  history?: LiveTradeRecord[]
  statistics?: LiveTradeStatistics | null
  strategy_statistics?: LiveTradeStatistics | null
  execution_quality_summary?: ExecutionQualitySummary | null
  execution_incidents?: ExecutionIncident[]
  execution_error?: string | null
  execution_orders?: ExecutionOrder[] // Legacy servers only; never used as the paged archive.
}

export interface PositionCloseProgress {
  position_id: string
  instrument_id: string
  direction: string
  remaining: number
  reserved: number
  unreserved: number
  status: 'waiting_submit' | 'waiting_broker' | 'waiting_quote' | 'waiting_ack' | 'working' |
    'waiting_cancel' | 'cancel_unconfirmed' | 'waiting_fills' | 'rejected' | 'blocked'
  order_ref: string | null
  detail: string | null
}

export interface StrategyDiagnostics {
  states: Record<string, { decisions?: Record<string, { reason: string; values: Record<string, any> }> }>
  entry_decisions?: Record<string, StrategyEntryDecision>
}

export interface StrategyEntryDecision {
  reason: string
  at?: number
  chase_limit?: {
    phase: 'trigger_quote' | 'pre_submit_quote' | 'proposed_limit'
    side: 'buy' | 'sell'
    price_source: 'ask' | 'bid' | 'last' | 'limit'
    checked_price: number
    reference_price: number
    limit_price: number
    max_deviation: number
    excess: number
    quote?: {
      timestamp?: number
    }
  }
}

export type ConditionPoolRow = Omit<LiveConditionOrder, 'state'> & {
  state: LiveConditionOrder['state'] | 'filtered'
  display_only?: boolean
  chase_rejection_note?: { text: string; tooltip: string }
}

export interface ExecutionOrder extends StrategyOriginFields {
  condition_id: string
  request: { instrument_id: string; direction: string; offset?: string; volume: number; price: number; order_ref: string }
  phase: 'Unknown' | 'Working' | 'CancelPending' | 'Terminal' | 'Rejected'
  filled: number
  note: string
  trading_day: string
  action_at: number
  execution_assessment?: ExecutionAssessment | null
}

export interface ExecutionOrdersPage {
  items: ExecutionOrder[]
  total: number
  page: number
  page_size: number
}

export interface EntryFactorPair {
  kept: number
  skipped: number
  missing: number
  baseline_net: number
  candidate_net: number
  estimated_net_delta: number
}

export interface P2AkLane {
  count: number
  active: number
  invalid: number
  paired: number
  better: number
  worse: number
  total_delta_r: number
  mean_delta_r: number | null
  delta_yuan: number
}

export interface StrategyComparisonSummary {
  p2_ak?: { opening: P2AkLane; impulse: P2AkLane; impulse_threshold_r: number }
  p3_ak?: Record<string, 'waiting' | 'protected' | 'late'>
  p3_runner?: P3RunnerComparison
  p3_stall?: P3StallComparison
  p3_v4?: P3V4Comparison
  archive_error?: string | null
  active_run: string | null
  archived_runs: number
  basis: string
  runs: Array<{
    definition: {
      id: string; version: string; started_at: number; config_hash: string
      execution_config: ExecutionConfig; candidate_min_risk_ticks: number
      extra_roundtrip_cost_ticks: number; close_minutes_before: number; basis: string
    }
    signals: number
    groups: Array<{
      id: string; label: string; signals: number; filtered: number; pending: number; opened: number
      closed: number; invalid: number; wins: number; losses: number; flat: number
      gross_amount: number; estimated_net_amount: number; sum_r: number; net_wins: number
      win_rate_pct: number | null; avg_r: number | null; quote_gap_signals: number
    }>
    pairs: Array<{ base: string; candidate: string; matched_signals: number; gross_delta: number; estimated_net_delta: number }>
    entry_factors?: {
      version: string
      min_risk_ticks: number
      stats: {
        waiting_or_open: number
        no_completed_entry: number
        quote_gap_signals: number
        exclude_counter: EntryFactorPair
        with_trend_only: EntryFactorPair
        exclude_grade_c: EntryFactorPair
        exclude_low_dim_b: EntryFactorPair
      }
    } | null
    recent: Array<{
      condition_id: string; event_id: number | null; instrument_id: string
      observed_at: number; risk_ticks: number | null; quote_gap_count: number
      variants: Array<{ id: string; status: string; reason: string }>
      entry_factor_evidence?: {
        trigger_quote_at: number
        trend: {
          alignment: 'with_trend' | 'mixed' | 'counter'
          bar: { end_at: number; close: number; ema20: number; ema60: number }
          available_at: number
        } | null
        grade: string | null
        dim_b: number | null
      } | null
    }>
  }>
}

export interface P3StallComparison {
  version: string
  observed: number
  active: number
  triggered: number
  paired: number
  unavailable: number
  target_later: number
  delta_net_r: number
  recent: Array<{
    id: string
    instrument: string
    event_id: number | null
    open: boolean
    opened_at: number
    target_seen: boolean
    s1: number
    target: number
    signal: { bar_at: number; confirmed_at: number; close: number; peak_r: number } | null
    reference: {
      quote_at: number; opposite_price: number; one_tick_price: number; two_tick_price: number
      one_tick_net_r: number; two_tick_net_r: number
    } | null
    actual: { price: number; at: string; reason: string; net_r: number | null } | null
    unavailable: string | null
    delta_net_r: number | null
    target_later: boolean
  }>
}

export interface P3V4Comparison {
  observed: number
  single_exits?: {
    observed: number
    s1_lock: P3SingleExitTotals
    soft_no_follow: P3SingleExitTotals
    recent: Array<{
      id: string; instrument: string; event_id: number | null; opened_at: number
      min_net_rr: number; actual_net_yuan: number | null; actual_reason: string | null
      s1_lock: P3SingleExitResult; soft_no_follow: P3SingleExitResult
    }>
  }
  v3_two_lot: {
    paired: number; pending: number; unavailable: number; over_budget: number
    net_yuan: number; v4_net_yuan: number; delta_yuan: number
  }
  far_s1: {
    kept: number; skipped: number; comparable: number; settled: number; unavailable: number
    excluded?: number
    net_yuan: number; v4_net_yuan: number; delta_yuan: number
  }
  recent: Array<{
    id: string; instrument: string; event_id: number | null; opened_at: number
    s1_r: number; far_s1: boolean; actual_net_yuan: number | null
    v3_status: 'paired' | 'pending' | 'over_budget' | 'unavailable'
    v3_net_yuan: number | null; v3_invalid: string | null
    v3_first: P3ShadowExit | null; v3_tail: P3ShadowExit | null; v3_common_exit: P3ShadowExit | null
  }>
}

interface P3SingleExitTotals {
  triggered: number; paired: number; pending: number; unchanged: number
  unavailable: number; delta_yuan: number
  excluded?: number
}

interface P3SingleExitResult {
  status: 'paired' | 'pending' | 'unchanged' | 'unavailable' | 'excluded'
  triggered_at: number | null
  fill: P3ShadowExit | null
  delta_yuan: number | null
  unavailable: string | null
}

export interface P3RunnerComparison {
  version: string
  eligible: boolean
  enabled: boolean
  started_at: number | null
  paired: number
  active: number
  unavailable: number
  no_runner: number
  delta_yuan: number
  interrupted_pairs: number
  interrupted_delta_yuan: number
  recent: Array<{
    id: string
    event_id: number | null
    instrument: string
    started_at: number
    first_fill: P3ShadowExit | null
    common_exit: P3ShadowExit | null
    active: boolean
    invalid: string | null
    atr: [number, number] | null
    base: P3ShadowExit | null
    dynamic: P3ShadowExit | null
    delta_yuan: number | null
    interventions: Array<{ at: string; price: number; lots: number; reason: string; broker_fill: boolean }>
  }>
}

export interface P3ShadowExit {
  at: number
  price: number
  reason: string
  net_yuan: number
  realized_r: number
  giveback_r: number
  atr_at: number | null
  atr: number | null
}

export interface LiveConditionOrder extends StrategyOriginFields {
  id: string
  signal_key?: string
  origin?: StrategyOriginFields & { signal_id?: string }
  frozen?: { definition: Pick<StrategyDefinition, 'strategy_id' | 'revision'>; execution?: ExecutionConfig } | null
  event_id?: number | null
  symbol: string
  instrument_id: string
  direction: string
  entry_price: number
  stop_price: number
  target_price: number
  risk: number
  score: number
  tier: 'large' | 'small'
  volume: number
  warning_bar_ts?: string
  trigger_ts?: string | null
  bars_waited?: number
  max_wait_bars?: number
  state:
    | 'pending'
    | 'waiting_confirm'
    | 'triggered'
    | 'filled'
    | 'canceled'
    | 'rejected'
    | 'unknown'
    | 'working'
    | 'part_filled'
    | 'closing'
    | 'closed'
    | 'expired'
    | 'invalidated'
    | 'Pending'
    | 'WaitingConfirm'
    | 'Triggered'
    | 'Filled'
    | 'Canceled'
    | 'Rejected'
    | 'Unknown'
    | 'Working'
    | 'PartFilled'
    | 'Closing'
    | 'Closed'
    | 'Expired'
    | 'Invalidated'
  created_at: number
  note: string
}

export interface LiveManagedPosition extends StrategyOriginFields {
  id: string
  condition_order_id: string
  symbol: string
  instrument_id: string
  direction: string
  tier: 'large' | 'small'
  fill_price: number
  initial_stop_price: number
  target_price: number
  risk: number
  volume: number
  open_ts: string
  bars_held: number
  max_mfe_r: number
  max_mae_r: number
  trailing_grade: number
  current_stop_price: number
  lot1_closed: boolean
  exit_reason?: string | null
  exit_price?: number | null
  is_closed: boolean
  realized_pnl_pts?: number | null
  r_multiple?: number | null
  event_id?: number | null
  planned_entry_price?: number | null
  score?: number | null
  warning_bar_ts?: string | null
  trigger_ts?: string | null
  order_insert_ts?: string | null
  user_note?: string | null
  is_manual?: boolean | null
  execution_assessment?: ExecutionAssessment | null
}

export interface LiveTradeRecord extends StrategyOriginFields {
  _index?: number
  signal_evidence?: {
    origin?: string
    event_id?: number
    archive_sha256?: string
    signal?: Record<string, unknown> | null
    [key: string]: unknown
  } | null
  id: string
  condition_order_id: string
  symbol: string
  instrument_id: string
  direction: string
  tier: 'large' | 'small'
  volume: number
  fill_price: number
  exit_price: number
  risk: number
  initial_stop_price: number
  target_price: number
  open_ts: string
  exit_ts: string
  exit_reason: string
  realized_pnl_pts: number
  realized_pnl_amount?: number
  fee_reconciliation?: TradeFeeReconciliation
  r_multiple: number
  max_mfe_r: number
  max_mae_r: number
  bars_held: number
  event_id?: number | null
  planned_entry_price?: number | null
  score?: number | null
  warning_bar_ts?: string | null
  trigger_ts?: string | null
  order_insert_ts?: string | null
  user_note?: string | null
  is_manual?: boolean | null
  execution_assessment?: ExecutionAssessment | null
}

export interface TradeFeeReconciliation {
  trading_day: string
  status: 'pending' | 'missing_detail' | 'unmatched' | 'confirmed'
  source: 'broker_settlement' | 'simnow_settlement'
  open_fee_cents?: number | null
  close_fee_cents?: number | null
  commission_cents?: number | null
  net_pnl_cents?: number | null
}

export interface TradeFeeSummary {
  confirmed_count: number
  total_count: number
  commission_cents: number | null
  net_pnl_cents: number | null
}

/** 已对账口径 + 未对账单按同品种手续费均值预估后的净盈亏视图（仅用于展示）。 */
export interface TradeFeeEstimateSummary extends TradeFeeSummary {
  /** 结算单尚未返回、已按同品种“手续费/手”均值预估的单数 */
  estimated_count: number
  /** 预估手续费合计（分） */
  estimated_commission_cents: number
  /** 预估单的净盈亏合计（毛盈亏 − 预估手续费，分） */
  estimated_net_pnl_cents: number | null
  /** 既未对账、也没有同品种对账样本可用的单数 */
  unestimated_count: number
  /** 已对账 + 预估的合计净盈亏（分） */
  combined_net_pnl_cents: number | null
  /** 已对账实收 + 预估的合计手续费（分） */
  combined_commission_cents: number | null
  /** 与净额同口径的毛盈亏合计（分）= 合计净盈亏 + 合计手续费，保证 净 = 毛 − 费 */
  combined_gross_pnl_cents: number | null
}

export interface LiveTradeStatistics {
  total_trades: number
  today_closed_count?: number
  win_trades: number
  loss_trades: number
  win_rate_pct: number
  total_r: number
  avg_r: number
  profit_factor: number
  large_trades_count: number
  small_trades_count: number
  exit_reason_breakdown: Record<string, number>
  total_pnl?: number
  fee_reconciliation?: TradeFeeSummary
}

export interface OverviewManagedPosition {
  id: string
  instrument_id: string
  symbol?: string
  direction: string
  volume: number
  fill_price: number
  initial_stop_price?: number
  current_stop_price?: number
  target_price?: number
  risk?: number
  is_closed?: boolean
}

export interface TraderOverviewInstance {
  instance_id: string
  name: string
  account_id: string
  account_kind: 'ctp' | 'paper'
  trading_environment: 'real' | 'simnow' | 'paper'
  account_identity: string
  overview_ready: boolean
  _stream_id?: string | null
  _revision?: number | null
  paused: boolean
  bridge_online: boolean
  execution_error?: string | null
  strategy?: { strategy_id: string; code_version?: string; revision?: string } | null
  health: CtpHealth | null
  account: TraderAccount | null
  broker_positions: LiveBrokerPosition[]
  managed_positions: OverviewManagedPosition[]
  position_quotes: Record<string, PositionQuoteSnapshot>
  statistics: LiveTradeStatistics | null
}

/** Independent display-only quality; never a win probability or execution score. */
export interface SignalQualityDto {
  event_id: number
  event_key: string
  warning_ts: string
  timeframe: string
  feature_version: string
  rules_version: string
  parameter_hash: string
  input_hash: string
  origin: string
  status: string
  morphology_score: number | null
  space_score: number | null
  quality_score: number | null
  trend_score: number | null
  a_score: number | null
  b_score: number | null
  v3?: {
    version: string
    v3_clean: number | null
    v3_equal: number | null
    v3_two_factor: number | null
    factor_scores: [number | null, number | null, number | null, number | null]
    b_decay_observed: boolean | null
  } | null
  features: Record<string, number | null>
  contributions: { name: string; score: number; weight: number; contribution: number }[]
  explanations: string[]
  flags: string[]
}
