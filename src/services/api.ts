// 后端命令与事件的一层类型化封装

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { reviewFilterQuery } from '../utils/reviewFilters'
import type { ReviewPage } from '../types'
import type {
  ReviewMetadata, ReviewQuery, ReviewQueryResponse, ReviewPageRequest, ReviewItemsPage,
  ReviewAggregateRequest, ReviewAggregateResponse, ReviewResultDetail, ReviewHoldingPage,
  ReviewRebuildRequest, ReviewJob,
  ReviewChanged,
  ReviewSignalInstances, ReviewInstanceBatchRequest, ReviewInstanceBatchResponse,
  ReviewInstanceSummaryRequest, ReviewInstanceSummaryResponse,
  ReviewInstanceOverviewRequest, ReviewInstanceOverviewResponse,
} from '../types/review'
import type {
  V2ModelRow,
  V2PredictionRow,
  V2ReportBundle,
  AppInfo,
  Config,
  ContractSuggestion,
  ChartKlineResponse,
  IntradayChartResponse,
  EntryTriggerHit,
  GroupRow,
  KlineRow,
  ChartHistoryUpdate,
  ManualLevelAlert,
  ManualLevelDto,
  ManualLevelEvent,
  ManualLevelInput,
  PatternEvent,
  EnergyBarObservation,
  PrecloseCandidate,
  PrecloseSignal,
  MarketSnapshot,
  NewNotificationHistoryItem,
  NotificationHistoryItem,
  OutcomeDetail,
  OutcomeRefresh,
  RecentOutcomeFilters,
  RefreshStats,
  ReviewSignalDetail,
  ReviewStats,
  ScanResult,
  SymbolScanDelta,
  SchedulerStatus,
  SignalAnnotation,
  SignalDecision,
  SignalUserData,
  SingleBarEvent,
  SymbolRow,
  TrendPointDto,
  ConnectionStatus,
  ConnectionStateDto,
  AuthRecord,
  ClientLocalSettings,
  MetaDto,
  ServerStatusDto,
  ServerSettingsDto,
  ServerSettingsUpdate,
  ConfigApplyResult,
  DeviceItemDto,
  DeviceRegisterRequest,
  DeviceRegisterResponse,
  BackupStatus,
  CtpHealth,
  ExecutionConfig,
  TraderAccount,
  LiveBrokerPosition,
  LiveConditionOrder,
  LiveManagedPosition,
  LiveTradeRecord,
  LiveTradeStatistics,
} from '../types'

import type { ZoneMonitor, ZoneSnapshot } from '../utils/zoneMonitor'

export const api = {
  getZoneMonitor: () => invoke<ZoneMonitor>('get_zone_monitor'),
  getZoneSnapshot: (symbol: string) => invoke<ZoneSnapshot | null>('get_zone_snapshot', { symbol }),
  reviewMetadata: () => invoke<ReviewMetadata>('review_metadata'),
  reviewStrategy: (request: import('../types/review').StrategyReviewQuery) =>
    invoke<import('../types/review').StrategyReviewPage>('review_strategy', { request }),
  reviewQuery: (request: ReviewQuery = {}) => invoke<ReviewQueryResponse>('review_query', { request }),
  reviewItems: (snapshotId: string, request: ReviewPageRequest = {}) => invoke<ReviewItemsPage>('review_items', { snapshotId, request }),
  reviewAggregate: (request: ReviewAggregateRequest) => invoke<ReviewAggregateResponse>('review_aggregate', { request }),
  reviewDetail: (eventId: number, version?: string) => invoke<ReviewResultDetail>('review_detail', { eventId, version: version ?? null }),
  reviewHolding: (eventId: number, version: string, request: ReviewPageRequest = {}) => invoke<ReviewHoldingPage>('review_holding', { eventId, version, request }),
  reviewRebuild: (request: ReviewRebuildRequest = {}) => invoke<ReviewJob>('review_rebuild', { request }),
  reviewJob: (jobId: string) => invoke<ReviewJob>('review_job', { jobId }),
  reviewSignalInstances: (eventId: number, refresh = false) => invoke<ReviewSignalInstances>('review_signal_instances', { eventId, refresh }),
  reviewInstancesBatch: (request: ReviewInstanceBatchRequest) => invoke<ReviewInstanceBatchResponse>('review_instances_batch', { request }),
  reviewInstancesSummary: (request: ReviewInstanceSummaryRequest) => invoke<ReviewInstanceSummaryResponse>('review_instances_summary', { request }),
  reviewInstanceOverview: (request: ReviewInstanceOverviewRequest) => invoke<ReviewInstanceOverviewResponse>('review_instance_overview', { request }),
  appInfo: () => invoke<AppInfo>('app_info'),
  setWindowSize: (width: number, height: number) =>
    invoke<void>('set_window_size', { width, height }),
  recordNotification: (item: NewNotificationHistoryItem) =>
    invoke<NotificationHistoryItem[]>('record_notification', { item }),
  getNotificationHistory: () =>
    invoke<NotificationHistoryItem[]>('get_notification_history'),

  getSymbols: () => invoke<SymbolRow[]>('get_symbols'),
  listGroups: () => invoke<GroupRow[]>('list_groups'),
  createGroup: (name: string) => invoke<GroupRow>('create_group', { name }),
  renameGroup: (id: number, name: string) => invoke<void>('rename_group', { id, name }),
  deleteGroup: (id: number) => invoke<void>('delete_group', { id }),
  reorderGroups: (ids: number[], allPosition: number) =>
    invoke<void>('reorder_groups', { ids, allPosition }),
  getGroupAllPosition: () => invoke<number>('get_group_all_position'),
  getGroupSymbols: (groupId: number) =>
    invoke<SymbolRow[]>('get_group_symbols', { groupId }),
  listSymbolGroups: (symbol: string) =>
    invoke<GroupRow[]>('list_symbol_groups', { symbol }),
  addSymbolToGroup: (symbol: string, groupId: number) =>
    invoke<void>('add_symbol_to_group', { symbol, groupId }),
  removeSymbolFromGroup: (symbol: string, groupId: number) =>
    invoke<void>('remove_symbol_from_group', { symbol, groupId }),
  reorderGroupSymbols: (groupId: number, codes: string[]) =>
    invoke<void>('reorder_group_symbols', { groupId, codes }),
  reorderSymbols: (codes: string[]) => invoke<void>('reorder_symbols', { codes }),
  addSymbol: (code: string) => invoke<number>('add_symbol', { code }),
  searchContracts: (keyword: string) =>
    invoke<ContractSuggestion[]>('search_contracts', { keyword }),
  removeSymbol: (code: string) => invoke<void>('remove_symbol', { code }),
  setSymbolFlags: (code: string, watchlist: boolean, enabled: boolean) =>
    invoke<void>('set_symbol_flags', { code, watchlist, enabled }),
  setSymbolTick: (code: string, tick: number) =>
    invoke<void>('set_symbol_tick', { code, tick }),
  setSymbolFollowed: (code: string, followed: boolean) =>
    invoke<void>('set_symbol_followed', { code, followed }),
  refreshSymbolList: () => invoke<number>('refresh_symbol_list'),
  enrichSymbolNames: () => invoke<number>('enrich_symbol_names'),

  getKlines: (symbol: string, timeframe: string, limit?: number) =>
    invoke<KlineRow[]>('get_klines', { symbol, timeframe, limit }),
  getChartKlines: (symbol: string, timeframe: string, limit?: number) =>
    invoke<ChartKlineResponse>('get_chart_klines', { symbol, timeframe, limit }),
  getIntradayChart: (symbol: string) =>
    invoke<IntradayChartResponse>('get_intraday_chart', { symbol }),
  getTrendSeries: (symbol: string, timeframe: string, limit?: number) =>
    invoke<TrendPointDto[]>('get_trend_series', { symbol, timeframe, limit }),

  refreshDataNow: () => invoke<RefreshStats>('refresh_data_now'),
  getLatestEnergy: () => invoke<EnergyBarObservation | null>('get_latest_energy'),
  getActiveEvents: () => invoke<PatternEvent[]>('get_active_events'),
  getActiveSingleBars: () => invoke<SingleBarEvent[]>('get_active_single_bars'),
  getActivePrecloseSignals: () => invoke<PrecloseSignal[]>('get_active_preclose_signals'),
  getActivePrecloseCandidates: () => invoke<PrecloseCandidate[]>('get_active_preclose_candidates'),
  getPrecloseSignals: () => invoke<PrecloseSignal[]>('get_preclose_signals'),
  getPrecloseCandidates: () => invoke<PrecloseCandidate[]>('get_preclose_candidates'),
  getMarketSnapshot: () => invoke<MarketSnapshot[]>('get_market_snapshot'),
  listManualLevels: (symbol?: string, timeframe?: string, activeOnly = false) =>
    invoke<ManualLevelDto[]>('list_manual_levels', {
      symbol: symbol || null,
      timeframe: timeframe || null,
      activeOnly,
    }),
  createManualLevel: (input: ManualLevelInput) =>
    invoke<ManualLevelDto>('create_manual_level', { input }),
  updateManualLevel: (id: number, input: ManualLevelInput) =>
    invoke<ManualLevelDto>('update_manual_level', { id, input }),
  setManualLevelMonitoring: (id: number, enabled: boolean) =>
    invoke<ManualLevelDto>('set_manual_level_monitoring', { id, enabled }),
  archiveManualLevel: (id: number) => invoke<void>('archive_manual_level', { id }),
  deleteManualLevel: (id: number) => invoke<void>('delete_manual_level', { id }),
  getManualLevelEvents: (id: number) =>
    invoke<ManualLevelEvent[]>('get_manual_level_events', { id }),
  runScanNow: () => invoke<ScanResult>('run_scan_now'),
  runScanFastNow: () => invoke<ScanResult>('run_scan_fast_now'),
  rebuildEventsNow: () => invoke<ScanResult>('rebuild_events_now'),

  // LEGACY_REVIEW_API: current store/workbench/chart still call this block.
  // Replacements: reviewQuery/Items/Aggregate/Detail/Rebuild; docs/review-api.md.
  // Remove after callers migrate and usage validation completes; tests/reviewBrowser.test.cjs.
  refreshOutcomesNow: () => invoke<OutcomeRefresh>('refresh_outcomes_now'),
  getReviewStats: (
    dimension: string,
    scope: string,
    version?: string | null,
    scoreMin?: number | null,
    scoreMax?: number | null,
  ) =>
    invoke<ReviewStats>('get_review_stats', {
      dimension,
      scope,
      version: version || null,
      scoreMin: scoreMin ?? null,
      scoreMax: scoreMax ?? null,
    }),
  getRecentOutcomes: (limit?: number, filters?: RecentOutcomeFilters) =>
    invoke<OutcomeDetail[]>('get_recent_outcomes', {
      limit,
      symbol: filters?.symbol || null,
      version: filters?.version || null,
      direction: filters?.direction || null,
      level: filters?.level || null,
      grade: filters?.grade || null,
      scoreMin: filters?.scoreMin ?? null,
      scoreMax: filters?.scoreMax ?? null,
      outcome: filters?.outcome || null,
      filters: reviewFilterQuery(filters),
    }),
  getReviewPage: (limit: number, offset: number, filters: RecentOutcomeFilters) =>
    invoke<ReviewPage>('get_review_page', { limit, offset, filters: reviewFilterQuery(filters) }),
  getReviewSignal: (eventId: number) =>
    invoke<ReviewSignalDetail | null>('get_review_signal', { eventId }),
  getSignalUserData: (eventId: number) =>
    invoke<SignalUserData>('get_signal_user_data', { eventId }),
  addSignalAnnotation: (eventId: number, content: string) =>
    invoke<SignalAnnotation>('add_signal_annotation', { eventId, content }),
  deleteSignalAnnotation: (id: number) =>
    invoke<void>('delete_signal_annotation', { id }),
  setSignalDecision: (eventId: number, opened: boolean) =>
    invoke<SignalDecision>('set_signal_decision', { eventId, opened }),

  getConfig: () => invoke<Config>('get_config'),
  updateConfig: (config: Config) => invoke<Config>('update_config', { config }),
  resetConfig: () => invoke<Config>('reset_config'),
  setLastGroup: (groupId: number | null) =>
    invoke<void>('set_last_group', { groupId }),
  setTimeframes: (timeframes: string[]) =>
    invoke<void>('set_timeframes', { timeframes }),
  openLogDirectory: () => invoke<void>('open_log_directory'),
  schedulerStatus: () => invoke<SchedulerStatus>('scheduler_status'),
  setSchedulerRunning: (running: boolean) =>
    invoke<SchedulerStatus>('set_scheduler_running', { running }),
  checkSymbolIntegrity: (symbol: string) => invoke<any>('check_symbol_integrity', { symbol }),
  checkAllSymbolsIntegrity: () => invoke<any[]>('check_all_symbols_integrity'),
  repairSymbolIntegrity: (symbol: string) => invoke<any>('repair_symbol_integrity', { symbol }),
  getV2Models: () => invoke<V2ModelRow[]>('get_v2_models'),
  getV2Predictions: (modelId?: string | null) => invoke<V2PredictionRow[]>('get_v2_predictions', { modelId: modelId || null }),
  getV2Report: () => invoke<V2ReportBundle>('get_v2_dataset_report'),

  // ---- Multi-terminal & Server Architecture ----
  getConnectionStatus: () => invoke<ConnectionStateDto>('get_connection_status'),
  getAuthRecord: () => invoke<AuthRecord>('get_auth_record'),
  updateAuthRecord: (record: AuthRecord) => invoke<void>('update_auth_record', { record }),
  getClientSettings: () => invoke<ClientLocalSettings>('get_client_settings'),
  updateClientSettings: (settings: ClientLocalSettings) =>
    invoke<void>('update_client_settings', { settings }),
  getMeta: () => invoke<MetaDto>('get_meta'),
  getServerStatus: () => invoke<ServerStatusDto>('get_server_status'),
  getServerSettings: () => invoke<ServerSettingsDto>('get_server_settings'),
  updateServerSettings: (req: ServerSettingsUpdate) => invoke<ConfigApplyResult>('update_server_settings', { req }),
  getFeeSchedule: () => invoke<import('../types').FeeScheduleView>('get_fee_schedule'),
  updateFeeSchedule: (fees: unknown, source?: string) =>
    invoke<import('../types').FeeScheduleUpdateResult>('update_fee_schedule', { fees, source }),
  getHolidayCalendar: () => invoke<import('../types').HolidayCalendarView>('get_holiday_calendar'),
  updateHolidayCalendar: (calendar: unknown, source?: string, apply = false) =>
    invoke<import('../types').HolidayCalendarUpdateResult>('update_holiday_calendar', { calendar, source, apply }),
  listDevices: () => invoke<DeviceItemDto[]>('list_devices'),
  revokeDevice: (deviceId: string) => invoke<void>('revoke_device', { deviceId }),
  updateDeviceRole: (deviceId: string, role: string) => invoke<void>('update_device_role', { deviceId, role }),
  pairDevice: (req: DeviceRegisterRequest) => invoke<DeviceRegisterResponse>('pair_device', { req }),
  restartServer: () => invoke<void>('restart_server'),
  restartBridge: () => invoke<void>('restart_bridge'),
  getBackupStatus: () => invoke<BackupStatus>('get_backup_status'),
  triggerDatabaseBackup: () => invoke<string>('trigger_database_backup'),
  openBackupDirectory: () => invoke<void>('open_backup_directory'),

  // ---- Live Trader ----
  setTraderScope: (instances: string[], overview: string[]) => invoke<void>('set_trader_scope', { instances, overview }),
  traderInstanceRequest: <T = any>(operation: string, instanceId?: string, payload?: unknown) => invoke<T>('trader_instance_request', { operation, instanceId, payload }),
  /** 手动切换并钉死行情源（写入 forced_source / forced_ctp_port，立即生效）。 */
  switchQuoteRoute: (kind: 'ctp' | 'tianqin', port?: number) =>
    invoke<{ accepted: boolean; queued: boolean; target: import('../types').MarketRouteSource }>(
      'trader_instance_request',
      { operation: 'quote_route_switch', instanceId: 'default', payload: { kind, port: kind === 'ctp' ? port : null } },
    ),
  /** 解除手动绑定，回到 mode 决定的选源规则。 */
  releaseQuoteRoute: () =>
    invoke<{ released: boolean }>('trader_instance_request',
      { operation: 'quote_route_release', instanceId: 'default', payload: {} }),
  getTraderStatus: () => invoke<{ health: CtpHealth; config: ExecutionConfig }>('get_trader_status'),
  getTraderSnapshot: () => invoke<import('../types').LiveTraderSnapshot>('get_trader_snapshot'),
  getExecutionOrders: (page = 1, pageSize = 20) =>
    invoke<import('../types').ExecutionOrdersPage>('get_execution_orders', { page, pageSize }),
  getTraderAccount: () => invoke<TraderAccount>('get_trader_account'),
  getTraderPositions: () =>
    invoke<{ broker_positions: LiveBrokerPosition[]; managed_positions: LiveManagedPosition[] }>('get_trader_positions'),
  getConditionOrders: () => invoke<LiveConditionOrder[]>('get_condition_orders'),
  cancelConditionOrder: (id: string) => invoke<any>('cancel_condition_order', { id }),
  confirmConditionOrder: (id: string) => invoke<any>('confirm_condition_order', { id }),
  updateTraderConfig: (config: ExecutionConfig) => invoke<ExecutionConfig>('update_trader_config', { config }),
  emergencyCancelAll: () => invoke<any>('emergency_cancel_all'),
  emergencyCloseAll: () => invoke<any>('emergency_close_all'),
  getTradeHistory: () => invoke<LiveTradeRecord[]>('get_trade_history'),
  getTradeStatistics: () => invoke<LiveTradeStatistics>('get_trade_statistics'),
}

export function onConnectionStatusChanged(cb: (status: ConnectionStatus) => void) {
  return listen<ConnectionStatus>('connection-status-changed', (e) => cb(e.payload))
}

export function onBackupCompleted(cb: (filename: string) => void) {
  return listen<string>('backup-completed', (e) => cb(e.payload))
}

export function onServerStatus(cb: (status: ServerStatusDto) => void) {
  return listen<ServerStatusDto>('server-status', (e) => cb(e.payload))
}

export function onServerDelay(cb: (delay: number | null) => void) {
  return listen<number | null>('server-delay', (e) => cb(e.payload))
}

export function onKlinePartial(cb: (payload: { symbol: string; timeframe: string; bar: any }) => void) {
  return listen<{ symbol: string; timeframe: string; bar: any }>('kline-partial', (e) => cb(e.payload))
}

export function onKlineClosed(cb: (payload: { symbol: string; timeframe: string; bar: KlineRow; series_revision?: number }) => void) {
  return listen<{ symbol: string; timeframe: string; bar: KlineRow; series_revision?: number }>('kline-closed', (e) => cb(e.payload))
}

export function onKlineHistory(cb: (payload: ChartHistoryUpdate) => void) {
  return listen<ChartHistoryUpdate>('kline-history', (e) => cb(e.payload))
}

export function onChartKlinesRefreshed(cb: (payload: { symbol: string; timeframe: string; response: ChartKlineResponse }) => void) {
  return listen<{ symbol: string; timeframe: string; response: ChartKlineResponse }>('chart-klines-refreshed', (e) => cb(e.payload))
}

export function onStateChanged(cb: (payload: { scope: string; revision: number }) => void) {
  return listen<{ scope: string; revision: number }>('state-changed', (e) => cb(e.payload))
}

export function onReviewChanged(cb: (payload: ReviewChanged) => void) {
  return listen<ReviewChanged>('review.changed', (event) => cb(event.payload))
}

export function onDataUpdated(cb: (stats: RefreshStats) => void) {
  return listen<RefreshStats>('data-updated', (e) => cb(e.payload))
}

export function onDataSourceFailover(
  cb: (event: { from: string; to: string; reason: string }) => void,
) {
  return listen<{ from: string; to: string; reason: string }>('data-source-failover', (e) => cb(e.payload))
}

export function onQuotesUpdated(cb: (snapshots: MarketSnapshot[]) => void) {
  return listen<MarketSnapshot[]>('quote-updated', (e) => cb(e.payload))
}

export function onScanCompleted(cb: (result: ScanResult) => void) {
  return listen<ScanResult>('scan-completed', (e) => cb(e.payload))
}

export function onScanSymbolCompleted(cb: (payload: SymbolScanDelta) => void) {
  return listen<SymbolScanDelta>('scan-symbol-completed', (e) => cb(e.payload))
}

export function onEntryTrigger(cb: (hits: EntryTriggerHit[]) => void) {
  return listen<EntryTriggerHit[]>('entry-trigger', (e) => cb(e.payload))
}

export function onManualLevelAlert(cb: (alerts: ManualLevelAlert[]) => void) {
  return listen<ManualLevelAlert[]>('manual-level-alert', (e) => cb(e.payload))
}

export function onPrecloseSignal(cb: (signals: PrecloseSignal[]) => void) {
  return listen<PrecloseSignal[]>('preclose-signal', (e) => cb(e.payload))
}

export function onPrecloseCandidate(cb: (candidates: PrecloseCandidate[]) => void) {
  return listen<PrecloseCandidate[]>('preclose-candidate', (e) => cb(e.payload))
}

export function onNotificationHistoryUpdated(
  cb: (items: NotificationHistoryItem[]) => void,
) {
  return listen<NotificationHistoryItem[]>('notification-history-updated', (e) =>
    cb(e.payload),
  )
}

export function onNotificationCreated(cb: (item: NotificationHistoryItem) => void) {
  return listen<NotificationHistoryItem>('notification-created', (e) => cb(e.payload))
}
