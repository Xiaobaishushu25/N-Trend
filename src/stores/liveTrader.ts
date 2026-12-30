import { defineStore } from 'pinia'
import { api } from '../services/api'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { DEFAULT_MULTIPLIERS, getSymbolPrefix } from '../utils/multipliers'
import { notify } from '../utils/notify'
import { isMarketTradingWindow } from '../utils/tradingHours'
import { chaseRejectionNote, filteredConditionRows } from '../utils/conditionPool'
import { parseTradeTimestamp, extractTradeDate, dailyTradePnl, summarizeTradeFees } from '../utils/tradeTime'
import type {
  CtpHealth,
  LiveTraderSnapshot,
  ExecutionConfig,
  TraderAccount,
  LiveBrokerPosition,
  PositionQuoteSnapshot,
  LiveConditionOrder,
  LiveManagedPosition,
  OverviewManagedPosition,
  TraderOverviewInstance,
  PositionCloseProgress,
  LiveTradeRecord,
  LiveTradeStatistics,
  ExecutionOrder,
  TraderInstanceCatalog,
  TraderInstanceRow,
  SimnowLoginInput,
  StrategyDefinition,
  StrategyDiagnostics,
  ConditionPoolRow,
  TradeFeeSummary,
} from '../types'

export type LiveTraderTab = 'positions' | 'conditions' | 'history' | 'comparison' | 'orders'
export type LiveTraderViewMode = 'overview' | 'instance'

export interface CombinedPositionRow<M extends LiveManagedPosition | OverviewManagedPosition = LiveManagedPosition> {
  instrument_id: string
  direction: string
  position: number
  today_position: number
  yd_position: number
  open_cost: number
  avg_price: number
  position_profit: number
  open_profit: number | null
  has_overnight_basis_diff: boolean
  profit_is_estimated: boolean
  profit_source: 'estimated' | 'counter' | 'paper' | 'none'
  margin: number
  is_broker: boolean
  matched_managed_count: number
  managed?: M
}

const OVERVIEW_STORAGE_KEY = 'ntrend_overview_instance_ids'
const INSTANCE_ORDER_STORAGE_KEY = 'ntrend_trader_instance_order'
const VIEW_STATE_STORAGE_KEY = 'ntrend_trader_view_state'
const VALID_TRADER_TABS: ReadonlySet<LiveTraderTab> = new Set([
  'positions', 'conditions', 'history', 'comparison', 'orders',
])
const OVERVIEW_DELTA_KEYS = [
  'health',
  'account',
  'broker_positions',
  'managed_positions',
  'position_quotes',
  'statistics',
  'bridge_online',
  'paused',
  'execution_error',
  'strategy',
] as const

export function inferInstanceEnvironment(row: TraderInstanceRow): 'real' | 'simnow' | 'paper' {
  if (row.account.kind === 'paper') return 'paper'
  if (row.account.broker_id === '9999') return 'simnow'
  return 'real'
}

function buildCombinedPositions<M extends LiveManagedPosition | OverviewManagedPosition>(params: {
  tradingEnvironment?: 'real' | 'simnow' | 'paper'
  isReady: boolean
  syncPending: boolean
  streamAlive: boolean
  brokerPositions: LiveBrokerPosition[]
  managedPositions: M[]
  positionQuotes: Record<string, PositionQuoteSnapshot>
}): {
  rows: CombinedPositionRow<M>[]
  estimatedTotal: number | null
  estimatedCount: number
  brokerCount: number
  paperLedgerTotal: number | null
} {
  const rows: CombinedPositionRow<M>[] = []
  const isPaper = params.tradingEnvironment === 'paper'

  for (const bp of params.brokerPositions) {
    if (bp.position <= 0) continue
    const matched = params.managedPositions.filter(
      (m) => m.instrument_id.toLowerCase() === bp.instrument_id.toLowerCase() && !m.is_closed
        && (m.direction === 'up' ? 'buy' : 'sell') === bp.direction,
    )
    const inst = bp.instrument_id.toLowerCase()
    const verifiedMult = bp.volume_multiple != null && Number.isFinite(bp.volume_multiple) && bp.volume_multiple > 0
      ? bp.volume_multiple
      : undefined
    const mult = verifiedMult ?? DEFAULT_MULTIPLIERS[inst.toUpperCase()] ?? DEFAULT_MULTIPLIERS[getSymbolPrefix(inst)]
    const avgPrice = mult && bp.position > 0 && bp.open_cost > 0 ? bp.open_cost / (bp.position * mult) : 0
    // Never substitute a continuous/main contract for the actual held contract.
    const pq = params.positionQuotes[bp.instrument_id.trim().toUpperCase()]
    const canEstimate = Boolean(
      !isPaper
      && params.isReady
      && !params.syncPending
      && params.streamAlive
      && mult && mult > 0
      && bp.position_cost > 0
      && pq?.valid === true
      && Number.isFinite(pq.price)
      && pq.price > 0,
    )
    const sign = bp.direction === 'buy' ? 1 : -1
    const estimatedProfit = canEstimate
      ? sign * (pq!.price * mult! * bp.position - bp.position_cost)
      : bp.position_profit
    const openProfit = isPaper
      ? (Number.isFinite(bp.position_profit) ? bp.position_profit : null)
      : bp.open_cost > 0 && bp.position_cost > 0 && Number.isFinite(bp.open_cost) && Number.isFinite(bp.position_cost)
        ? (canEstimate && mult
            ? sign * (pq!.price * mult * bp.position - bp.open_cost)
            : bp.position_profit + sign * (bp.position_cost - bp.open_cost))
        : null
    const hasOvernightBasisDiff = Boolean(
      !isPaper
      && openProfit != null
      && (bp.yd_position > 0 || Math.abs(openProfit - estimatedProfit) >= 0.01),
    )
    rows.push({
      instrument_id: bp.instrument_id,
      direction: bp.direction,
      position: bp.position,
      today_position: bp.today_position,
      yd_position: bp.yd_position,
      open_cost: bp.open_cost,
      avg_price: avgPrice,
      position_profit: estimatedProfit,
      open_profit: openProfit,
      has_overnight_basis_diff: hasOvernightBasisDiff,
      profit_is_estimated: canEstimate,
      profit_source: isPaper ? 'paper' : canEstimate ? 'estimated' : 'counter',
      margin: bp.margin,
      is_broker: true,
      matched_managed_count: matched.length,
      managed: matched[0],
    })
  }

  for (const mp of params.managedPositions) {
    if (mp.is_closed) continue
    const direction = mp.direction === 'up' ? 'buy' : 'sell'
    const exists = rows.some(
      (item) => item.instrument_id.toLowerCase() === mp.instrument_id.toLowerCase() && item.direction === direction,
    )
    if (!exists) {
      rows.push({
        instrument_id: mp.instrument_id,
        direction,
        position: mp.volume,
        today_position: mp.volume,
        yd_position: 0,
        open_cost: mp.fill_price * mp.volume,
        avg_price: mp.fill_price,
        position_profit: 0,
        open_profit: null,
        has_overnight_basis_diff: false,
        profit_is_estimated: false,
        profit_source: 'none',
        margin: 0,
        is_broker: false,
        matched_managed_count: 1,
        managed: mp,
      })
    }
  }

  const brokerRows = rows.filter((p) => p.is_broker && p.position > 0)
  const estimatedRows = brokerRows.filter((p) => p.profit_is_estimated)
  const paperRows = brokerRows.filter((p) => p.profit_source === 'paper')
  return {
    rows,
    estimatedTotal: estimatedRows.length > 0
      ? estimatedRows.reduce((sum, p) => sum + p.position_profit, 0)
      : null,
    estimatedCount: estimatedRows.length,
    brokerCount: isPaper ? 0 : brokerRows.length,
    paperLedgerTotal: paperRows.length > 0
      ? paperRows.reduce((sum, p) => sum + p.position_profit, 0)
      : null,
  }
}

interface V3EvidenceMetrics { score: number | null; b1: number | null }

function extractV3MetricsFromEvidence(evidence: unknown, depth = 0): V3EvidenceMetrics {
  if (!evidence || typeof evidence !== 'object' || depth > 5) return { score: null, b1: null }
  const record = evidence as Record<string, unknown>
  let score = typeof record.v3_clean === 'number' && Number.isFinite(record.v3_clean) ? record.v3_clean : null
  let b1: number | null = null
  const v3 = record.v3 as Record<string, unknown> | undefined
  if (v3 && typeof v3.v3_clean === 'number' && Number.isFinite(v3.v3_clean)) score = v3.v3_clean
  if (v3 && Array.isArray(v3.factor_scores) && typeof v3.factor_scores[2] === 'number' && Number.isFinite(v3.factor_scores[2])) b1 = v3.factor_scores[2]
  const quality = record.quality as Record<string, unknown> | undefined
  const qv3 = quality?.v3 as Record<string, unknown> | undefined
  if (qv3 && typeof qv3.v3_clean === 'number' && Number.isFinite(qv3.v3_clean)) score = qv3.v3_clean
  if (qv3 && Array.isArray(qv3.factor_scores) && typeof qv3.factor_scores[2] === 'number' && Number.isFinite(qv3.factor_scores[2])) b1 = qv3.factor_scores[2]
  if (score != null && b1 != null) return { score, b1 }
  for (const key of ['source_evidence', 'signal']) {
    const nested = record[key]
    if (!nested || typeof nested !== 'object') continue
    const found = extractV3MetricsFromEvidence(nested, depth + 1)
    score ??= found.score
    b1 ??= found.b1
    if (score != null && b1 != null) break
  }
  return { score, b1 }
}

function isV3MidFavorableEvidence(evidence: unknown): boolean {
  const { score, b1 } = extractV3MetricsFromEvidence(evidence)
  return score != null && b1 != null && score >= 38 && score < 50 && b1 < 50
}

interface DiagnosticChange {
  path: string[]
  value?: unknown
}

interface ConditionsPatch {
  upsert: LiveConditionOrder[]
  remove: string[]
}

interface TraderDelta {
  stream_id: string
  base_revision: number
  revision: number
  changes: Partial<LiveTraderSnapshot>
  conditions_patch?: ConditionsPatch
}

interface TraderHeartbeat {
  stream_id: string
  revision: number
  health?: CtpHealth | null
  account_updated_at?: number | null
}

interface ArchivePage<T> {
  version: string
  total: number
  items: T[]
  conditions: LiveConditionOrder[]
}

interface CloseRequest {
  status: 'submitting' | 'accepted' | 'failed'
  positionIds?: string[]
  error?: string
}

function applyDiagnosticChanges(
  diagnostics: StrategyDiagnostics,
  changes: DiagnosticChange[],
): StrategyDiagnostics | null {
  let updated = diagnostics as unknown as Record<string, unknown>
  for (const change of changes) {
    if (!Array.isArray(change.path) || !change.path.length ||
      change.path.some((key) => typeof key !== 'string' || key === '__proto__' || key === 'constructor' || key === 'prototype')) return null
    const root = { ...updated }
    let parent = root
    for (const key of change.path.slice(0, -1)) {
      const child = Object.prototype.hasOwnProperty.call(parent, key) ? parent[key] : undefined
      if (!child || typeof child !== 'object' || Array.isArray(child)) return null
      const copy = { ...child } as Record<string, unknown>
      parent[key] = copy
      parent = copy
    }
    const key = change.path[change.path.length - 1]
    if (Object.prototype.hasOwnProperty.call(change, 'value')) parent[key] = change.value
    else delete parent[key]
    updated = root
  }
  return updated as unknown as StrategyDiagnostics
}

export const useLiveTraderStore = defineStore('liveTrader', {
  state: () => ({
    selectedInstanceId: 'default',
    instanceCatalog: null as TraderInstanceCatalog | null,
    instancesSupported: false,
    instancesLoading: false,
    instancesError: '',
    instanceGeneration: 0,
    instanceStreamId: '',
    instanceRevision: 0,
    health: null as CtpHealth | null,
    tradingEnvironment: undefined as LiveTraderSnapshot['trading_environment'],
    config: null as ExecutionConfig | null,
    account: null as TraderAccount | null,
    brokerPositions: [] as LiveBrokerPosition[],
    managedPositions: [] as LiveManagedPosition[],
    closeProgress: [] as PositionCloseProgress[],
    closeRequest: null as CloseRequest | null,
    conditions: [] as LiveConditionOrder[],
    history: [] as LiveTradeRecord[],
    rejectedRows: [] as LiveConditionOrder[],
    rejectedVersion: '',
    rejectedSeq: 0,
    rejectedError: '',
    historyVersion: '',
    historyTarget: '',
    historyLoading: false,
    historyError: '',
    historySeq: 0,
    detailSeq: 0,
    detailError: '',
    detailLoading: false,
    detailRows: {} as Record<string, LiveTradeRecord>,
    detailConditions: [] as LiveConditionOrder[],
    confirmedClosed: [] as string[],
    closeCheckSeq: 0,
    tradeStale: false,
    recoveryPending: false,
    suspended: false,
    executionOrders: [] as ExecutionOrder[],
    executionOrdersTotal: 0,
    executionOrdersPage: 1,
    executionOrdersPageSize: 20,
    executionOrdersLoading: false,
    executionOrdersPendingPage: null as number | null,
    executionOrdersError: '',
    executionOrdersSeq: 0,
    statistics: null as LiveTradeStatistics | null,
    strategyStatistics: null as LiveTradeStatistics | null,
    executionQualitySummary: null as LiveTraderSnapshot['execution_quality_summary'],
    executionIncidents: [] as NonNullable<LiveTraderSnapshot['execution_incidents']>,
    strategyComparison: null as LiveTraderSnapshot['strategy_comparison'],
    updatingP3Runner: false,
    currentStrategy: null as StrategyDefinition | null,
    strategyRevisions: [] as NonNullable<LiveTraderSnapshot['strategy_revisions']>,
    strategyDiagnostics: null as StrategyDiagnostics | null,
    updatingEntryFilter: false,
    loading: false,
    refreshing: false,
    viewStatePinnedToWindow: false,
    viewMode: 'instance' as LiveTraderViewMode,
    activeTab: 'positions' as LiveTraderTab,
    filterReason: '' as string,
    filterDate: '' as string,
    filterEvaluation: '' as '' | 'included' | 'excluded',
    filterIncident: '' as string,
    errorMsg: null as string | null,
    pollTimer: null as ReturnType<typeof setInterval> | null,
    realtimeListeners: [] as UnlistenFn[],
    realtimeGeneration: 0,
    pushRevision: 0,
    lastPushAt: 0,
    bridgeOnline: false,
    snapshotSource: '' as string,
    lastRecoveryAt: 0,
    now: Date.now(),
    marketHealth: null as import('../types').MarketHealthResponse | null,
    marketHealthAt: 0,
    marketHealthError: '',
    marketHealthLoading: false,
    marketHealthUnsupported: false,
    lastMarketFetchAt: 0,
    marketWasTrading: null as boolean | null,
    positionQuotes: {} as Record<string, PositionQuoteSnapshot>,
    instanceOrder: [] as string[],
    instanceOrderInitialized: false,
    overviewSelectedIds: [] as string[],
    overviewSelectionInitialized: false,
    overviewById: {} as Record<string, TraderOverviewInstance>,
    overviewCursors: {} as Record<string, {
      streamId: string
      revision: number
      lastStreamAt: number
      needsResync: boolean
      pushGeneration: number
    }>,
    overviewLoading: false,
    overviewError: '',
    overviewSeq: 0,
    overviewResyncTimer: null as ReturnType<typeof setTimeout> | null,
    lastOverviewRecoveryAt: 0,
  }),

  getters: {
    isTradingWindow(): boolean {
      return isMarketTradingWindow(new Date(this.now))
    },
    isReady(): boolean {
      return !this.tradeStale && Boolean(this.health?.ready)
    },
    activePositions(): LiveManagedPosition[] {
      return this.managedPositions.filter((p) => !p.is_closed)
    },
    combinedPositions(): CombinedPositionRow[] {
      const streamAlive = Boolean(
        this.bridgeOnline
        && this.lastPushAt > 0
        && this.now - this.lastPushAt <= 45000,
      )
      return buildCombinedPositions({
        tradingEnvironment: this.tradingEnvironment,
        isReady: this.isReady,
        syncPending: Boolean(this.health?.sync_pending),
        streamAlive,
        brokerPositions: this.brokerPositions,
        managedPositions: this.managedPositions,
        positionQuotes: this.positionQuotes,
      }).rows
    },
    estimatedPositionSummary(): {
      totalProfit: number | null
      estimatedCount: number
      brokerCount: number
    } {
      const brokerRows = this.combinedPositions.filter((p) => p.is_broker && p.position > 0)
      const estimatedRows = brokerRows.filter((p) => p.profit_is_estimated)
      return {
        totalProfit: estimatedRows.length > 0
          ? estimatedRows.reduce((sum, p) => sum + p.position_profit, 0)
          : null,
        estimatedCount: estimatedRows.length,
        brokerCount: brokerRows.length,
      }
    },
    orderedCatalogInstances(): TraderInstanceRow[] {
      const instances = this.instanceCatalog?.instances
      if (!instances || instances.length === 0) return []
      const order = Array.isArray(this.instanceOrder) ? this.instanceOrder : []
      if (order.length === 0) return instances
      const rank = new Map<string, number>()
      order.forEach((id, idx) => rank.set(id, idx))
      return [...instances].sort((a, b) => {
        const ra = rank.get(a.instance.id)
        const rb = rank.get(b.instance.id)
        if (ra != null && rb != null) return ra - rb
        if (ra != null) return -1
        if (rb != null) return 1
        return 0
      })
    },
    overviewRows(): Array<{
      instance: TraderOverviewInstance
      streamAlive: boolean
      fundsValid: boolean
      positions: CombinedPositionRow<OverviewManagedPosition>[]
      estimatedTotal: number | null
      estimatedCount: number
      brokerCount: number
      paperLedgerTotal: number | null
      lastStreamAt: number
      needsResync: boolean
    }> {
      return this.overviewSelectedIds
        .map((id) => this.overviewById[id])
        .filter((row): row is TraderOverviewInstance => Boolean(row))
        .map((row) => {
          const cursor = this.overviewCursors[row.instance_id]
          const lastStreamAt = cursor?.lastStreamAt ?? 0
          const streamAlive = Boolean(
            row.overview_ready
            && row.bridge_online
            && lastStreamAt > 0
            && this.now - lastStreamAt <= 45000,
          )
          const fundsValid = Boolean(
            streamAlive
            && row.account != null
            && (row.trading_environment === 'paper' || row.health?.ready),
          )
          const computed = buildCombinedPositions({
            tradingEnvironment: row.trading_environment,
            isReady: Boolean(row.trading_environment === 'paper' || row.health?.ready),
            syncPending: Boolean(row.health?.sync_pending),
            streamAlive,
            brokerPositions: row.broker_positions || [],
            managedPositions: row.managed_positions || [],
            positionQuotes: row.position_quotes || {},
          })
          return {
            instance: row,
            streamAlive,
            fundsValid,
            positions: computed.rows,
            estimatedTotal: computed.estimatedTotal,
            estimatedCount: computed.estimatedCount,
            brokerCount: computed.brokerCount,
            paperLedgerTotal: computed.paperLedgerTotal,
            lastStreamAt,
            needsResync: Boolean(cursor?.needsResync || !row.overview_ready),
          }
        })
    },
    overviewSummary(): {
      selectedCount: number
      totalAccountCount: number
      validAccountCount: number
      dedupedAccounts: boolean
      hasReal: boolean
      hasSimnow: boolean
      hasPaper: boolean
      hasMixedSim: boolean
      balance: number | null
      available: number | null
      margin: number | null
      brokerPositionProfit: number | null
      estimatedTotal: number | null
      estimatedCount: number
      brokerCount: number
      paperLedgerTotal: number | null
      todayClosedCount: number
    } {
      const rows = this.overviewRows
      const byAccount = new Map<string, typeof rows[number]>()
      const score = (entry: typeof rows[number]) =>
        (entry.fundsValid ? 4 : 0)
        + (entry.instance.overview_ready ? 2 : 0)
        + (entry.instance.bridge_online ? 1 : 0)
      for (const entry of rows) {
        const key = entry.instance.account_identity || entry.instance.instance_id
        const existing = byAccount.get(key)
        if (!existing) {
          byAccount.set(key, entry)
          continue
        }
        const curScore = score(entry)
        const oldScore = score(existing)
        const curTs = entry.instance.account?.updated_at ?? 0
        const oldTs = existing.instance.account?.updated_at ?? 0
        if (curScore > oldScore || (curScore === oldScore && curTs > oldTs)) {
          byAccount.set(key, entry)
        }
      }
      const uniqueAccounts = [...byAccount.values()]
      const validAccounts = uniqueAccounts.filter((entry) => entry.fundsValid && entry.instance.account)
      let balance = 0
      let available = 0
      let margin = 0
      let brokerPositionProfit = 0
      for (const entry of validAccounts) {
        const acc = entry.instance.account!
        balance += acc.balance || 0
        available += acc.available || 0
        margin += acc.margin ?? acc.curr_margin ?? 0
        brokerPositionProfit += acc.position_profit || 0
      }

      let estimatedSum = 0
      let estimatedCount = 0
      let brokerCount = 0
      let paperSum = 0
      let hasPaperLedger = false
      for (const entry of uniqueAccounts) {
        if (entry.instance.trading_environment === 'paper') {
          if (entry.paperLedgerTotal != null) {
            paperSum += entry.paperLedgerTotal
            hasPaperLedger = true
          }
          continue
        }
        brokerCount += entry.brokerCount
        estimatedCount += entry.estimatedCount
        if (entry.estimatedTotal != null) estimatedSum += entry.estimatedTotal
      }

      const hasReal = rows.some((r) => r.instance.trading_environment === 'real')
      const hasSimnow = rows.some((r) => r.instance.trading_environment === 'simnow')
      const hasPaper = rows.some((r) => r.instance.trading_environment === 'paper')

      return {
        selectedCount: rows.length,
        totalAccountCount: uniqueAccounts.length,
        validAccountCount: validAccounts.length,
        dedupedAccounts: uniqueAccounts.length < rows.length,
        hasReal,
        hasSimnow,
        hasPaper,
        hasMixedSim: hasReal && (hasSimnow || hasPaper),
        balance: validAccounts.length > 0 ? balance : null,
        available: validAccounts.length > 0 ? available : null,
        margin: validAccounts.length > 0 ? margin : null,
        brokerPositionProfit: validAccounts.length > 0 ? brokerPositionProfit : null,
        estimatedTotal: estimatedCount > 0 ? estimatedSum : null,
        estimatedCount,
        brokerCount,
        paperLedgerTotal: hasPaperLedger ? paperSum : null,
        todayClosedCount: rows.reduce((sum, r) => sum + (r.instance.statistics?.today_closed_count ?? 0), 0),
      }
    },
    activeConditions(): LiveConditionOrder[] {
      const activeStates = new Set([
        'pending', 'waiting_confirm', 'triggered', 'unknown', 'working', 'part_filled', 'closing', 'rejected',
        'Pending', 'WaitingConfirm', 'Triggered', 'Unknown', 'Working', 'PartFilled', 'Closing', 'Rejected',
      ])
      const list = this.conditions.filter((c) => activeStates.has(c.state))
      if (this.rejectedRows.length) {
        const liveIds = new Set(list.map(c => c.id))
        list.push(...this.rejectedRows.filter(c => !liveIds.has(c.id)))
      }
      return list.sort((a, b) => {
        const timeA = a.trigger_ts || a.warning_bar_ts || a.created_at || 0
        const timeB = b.trigger_ts || b.warning_bar_ts || b.created_at || 0
        if (timeA && timeB) {
          if (typeof timeB === 'string' && typeof timeA === 'string') {
            const cmp = timeB.localeCompare(timeA)
            if (cmp !== 0) return cmp
          } else {
            const numA = typeof timeA === 'number' ? timeA : Number(new Date(timeA)) || 0
            const numB = typeof timeB === 'number' ? timeB : Number(new Date(timeB)) || 0
            if (numB !== numA) return numB - numA
          }
        }
        return 0
      })
    },
    filteredConditions(): ConditionPoolRow[] {
      const rows = filteredConditionRows(this.strategyDiagnostics, this.currentStrategy?.revision)
      const activeKeys = new Set(this.activeConditions.map((c) => c.signal_key).filter(Boolean))
      const activeEvents = new Set(
        this.activeConditions
          .map((c) => c.event_id)
          .filter((id): id is number => typeof id === 'number'),
      )
      return rows.filter((r) => {
        if (r.signal_key && activeKeys.has(r.signal_key)) return false
        if (r.event_id && activeEvents.has(r.event_id)) return false
        return true
      })
    },
    conditionPool(): ConditionPoolRow[] {
      const time = (row: ConditionPoolRow) => row.trigger_ts || row.warning_bar_ts || row.created_at || 0
      const decisions = this.strategyDiagnostics?.entry_decisions
      const activeRows = this.activeConditions.map((condition) => {
        if (condition.note !== 'unfilled' || condition.state.toLowerCase() !== 'rejected') return condition
        const note = chaseRejectionNote(decisions?.[condition.id])
        return note ? { ...condition, chase_rejection_note: note } : condition
      })
      return [...activeRows, ...this.filteredConditions].sort((a, b) => {
        const ta = time(a), tb = time(b)
        if (typeof ta === 'string' && typeof tb === 'string') return tb.localeCompare(ta)
        const epoch = (t: string | number) => typeof t === 'number' ? t * 1000 : Date.parse(t) || 0
        return epoch(tb) - epoch(ta)
      })
    },
    waitingConfirmConditions(): LiveConditionOrder[] {
      return this.conditions.filter((c) => c.state === 'waiting_confirm' || c.state === 'WaitingConfirm')
    },
    filteredHistory(): LiveTradeRecord[] {
      let list = this.history
      if (this.filterReason) {
        list = list.filter((h) => h.exit_reason === this.filterReason)
      }
      if (this.filterDate) {
        list = list.filter((h) => extractTradeDate(h.exit_ts) === this.filterDate)
      }
      if (this.filterEvaluation) {
        list = list.filter((h) => (h.execution_assessment?.evaluation_status || 'included') === this.filterEvaluation)
      }
      if (this.filterIncident) {
        list = list.filter((h) => h.execution_assessment?.incident_id === this.filterIncident)
      }
      return [...list].sort((a, b) => {
        const diff = parseTradeTimestamp(b.exit_ts) -
                     parseTradeTimestamp(a.exit_ts)
        if (diff !== 0) return diff
        return (b.id || '').localeCompare(a.id || '')
      })
    },
    dailyPnlMap(): ReturnType<typeof dailyTradePnl> {
      return dailyTradePnl(this.history)
    },
    realizedTradeFees(): TradeFeeSummary {
      return this.statistics?.fee_reconciliation ?? summarizeTradeFees(this.history)
    },
    totalRealizedPnlAmount(): number {
      if (this.statistics?.total_pnl != null && this.statistics.total_pnl !== 0) {
        return this.statistics.total_pnl
      }
      return this.history.reduce((sum, h) => {
        if (h.realized_pnl_amount != null && !Number.isNaN(h.realized_pnl_amount) && h.realized_pnl_amount !== 0) {
          return sum + h.realized_pnl_amount
        }
        const mult = DEFAULT_MULTIPLIERS[(h.instrument_id || h.symbol).toUpperCase()] ?? DEFAULT_MULTIPLIERS[getSymbolPrefix(h.instrument_id || h.symbol)] ?? Number.NaN
        return sum + (h.realized_pnl_pts || 0) * mult * (h.volume || 1)
      }, 0)
    },
    totalRealizedPnlPoints(): number {
      return this.history.reduce((sum, h) => sum + (h.realized_pnl_pts || 0), 0)
    },
    conditionMap(): Record<string, LiveConditionOrder> {
      const map: Record<string, LiveConditionOrder> = {}
      for (const c of this.detailConditions) map[c.id] = c
      for (const c of this.conditions) {
        map[c.id] = c
      }
      return map
    },
    resolveEventId(): (item?: { event_id?: number | null; condition_order_id?: string; signal_evidence?: unknown } | null) => number | null {
      return (item) => {
        if (!item) return null
        const evidence = item.signal_evidence as { origin?: string; id?: number; event_id?: number } | undefined | null
        if (evidence && evidence.origin === 'pre-v3-archive') return null
        if (item.event_id != null) return item.event_id
        if (evidence && typeof evidence.id === 'number') return evidence.id
        if (evidence && typeof evidence.event_id === 'number') return evidence.event_id
        return this.conditionMap[item.condition_order_id || '']?.event_id ?? null
      }
    },
    resolvePlannedEntryPrice(): (item?: { planned_entry_price?: number | null; condition_order_id?: string } | null) => number | null {
      return (item) => {
        if (!item) return null
        if (item.planned_entry_price != null) return item.planned_entry_price
        return this.conditionMap[item.condition_order_id || '']?.entry_price ?? null
      }
    },
    resolveScore(): (item?: { score?: number | null; condition_order_id?: string } | null) => number | null {
      return (item) => {
        if (!item) return null
        if (item.score != null) return item.score
        return this.conditionMap[item.condition_order_id || '']?.score ?? null
      }
    },
    resolveV3Score(): (item?: { id?: string; v3_score?: number | null; signal_evidence?: unknown; condition_order_id?: string | null } | null) => number | null {
      return (item) => {
        if (!item) return null
        if (typeof item.v3_score === 'number' && Number.isFinite(item.v3_score)) return item.v3_score
        const fromSelf = extractV3MetricsFromEvidence(item.signal_evidence).score
        if (fromSelf != null) return fromSelf
        const condId = item.condition_order_id || item.id || ''
        const cond = this.conditionMap[condId] as
          | { v3_score?: number | null; signal_evidence?: unknown }
          | undefined
        if (!cond) return null
        if (typeof cond.v3_score === 'number' && Number.isFinite(cond.v3_score)) return cond.v3_score
        return extractV3MetricsFromEvidence(cond.signal_evidence).score
      }
    },
    resolveV3MidFavorable(): (item?: { id?: string; v3_mid_favorable?: boolean | null; signal_evidence?: unknown; condition_order_id?: string | null } | null) => boolean {
      return (item) => {
        if (!item) return false
        if (item.v3_mid_favorable === true || isV3MidFavorableEvidence(item.signal_evidence)) return true
        const condId = item.condition_order_id || item.id || ''
        const cond = this.conditionMap[condId] as
          | { v3_mid_favorable?: boolean | null; signal_evidence?: unknown }
          | undefined
        return cond?.v3_mid_favorable === true || isV3MidFavorableEvidence(cond?.signal_evidence)
      }
    },
    resolveWarningBarTs(): (item?: { warning_bar_ts?: string | null; condition_order_id?: string } | null) => string | null {
      return (item) => {
        if (!item) return null
        if (item.warning_bar_ts) return item.warning_bar_ts
        return this.conditionMap[item.condition_order_id || '']?.warning_bar_ts ?? null
      }
    },
    resolveTargetPrice(): (item?: { target_price?: number | null; condition_order_id?: string } | null) => number | null {
      return (item) => {
        if (!item) return null
        if (item.target_price != null) return item.target_price
        return this.conditionMap[item.condition_order_id || '']?.target_price ?? null
      }
    },
    resolveInitialStopPrice(): (item?: { initial_stop_price?: number | null; condition_order_id?: string } | null) => number | null {
      return (item) => {
        if (!item) return null
        if (item.initial_stop_price != null) return item.initial_stop_price
        return this.conditionMap[item.condition_order_id || '']?.stop_price ?? null
      }
    },
    resolveTriggerTs(): (item?: { trigger_ts?: string | null; condition_order_id?: string } | null) => string | null {
      return (item) => {
        if (!item) return null
        if (item.trigger_ts) return item.trigger_ts
        return this.conditionMap[item.condition_order_id || '']?.trigger_ts ?? null
      }
    },
    resolveOrderInsertTs(): (item?: { order_insert_ts?: string | null; condition_order_id?: string } | null) => string | null {
      return (item) => {
        if (!item) return null
        if (item.order_insert_ts) return item.order_insert_ts
        return null
      }
    },
  },

  actions: {
    async loadAll() {
      this.loading = true
      this.errorMsg = null
      // 重连时重新探测行情观测接口，避免升级服务端后仍停留在"不支持"状态。
      this.marketHealthUnsupported = false
      const savedMode = localStorage.getItem('ntrend_trader_mode') as 'MonitorOnly' | 'SemiAuto' | 'FullAuto' | null
      if (savedMode && ['MonitorOnly', 'SemiAuto', 'FullAuto'].includes(savedMode)) {
        if (!this.config) {
          this.config = {
            mode: savedMode,
            max_risk_percent: 1.0,
            default_large_volume: 2,
            default_small_volume: 1,
            daily_loss_limit_r: 3.0,
          }
        } else {
          this.config.mode = savedMode
        }
      }
      await this.loadInstances()
      if (!this.instancesSupported) {
        this.viewMode = 'instance'
        this.selectedInstanceId = 'default'
      } else if (this.instanceCatalog) {
        const exists = this.instanceCatalog.instances.some((r) => r.instance.id === this.selectedInstanceId)
        if (!exists) {
          this.selectedInstanceId = this.instanceCatalog.default_instance_id || 'default'
        }
      }
      await this.loadMarketHealth()
      if (this.viewMode === 'overview' && this.instancesSupported) {
        await this.loadOverview(this.overviewSelectedIds)
      } else {
        await this.refresh()
      }
      this.loading = false
    },

    async loadInstances() {
      if (this.instancesLoading) return
      if (typeof api.traderInstanceRequest !== 'function') {
        this.instancesError = '当前客户端没有多账户接口，请更新并重新启动客户端。'
        return
      }
      this.instancesLoading = true
      this.instancesError = ''
      try {
        const catalog = await api.traderInstanceRequest<TraderInstanceCatalog>('list')
        if (!catalog || !Array.isArray(catalog.instances)) throw new Error('服务端返回的账户列表格式不正确')
        this.instanceCatalog = catalog
        this.instancesSupported = true
        this.syncInstanceOrder()
        this.initOverviewSelection()
      } catch (e: any) {
        const message = typeof e === 'string' ? e : e?.message || String(e)
        if (/\b404\b/.test(message)) {
          this.instancesError = '当前连接的服务端尚未提供多账户接口，需要更新服务端后使用。'
        } else if (/trader_instance_request.*not found|unknown command/i.test(message)) {
          this.instancesError = '当前客户端尚未加载多账户命令，请重新编译并启动客户端。'
        } else {
          this.instancesError = `多账户信息加载失败：${message}`
        }
        // Keep the selected instance and its routing on transient errors.
      } finally {
        this.instancesLoading = false
      }
    },
    async loadMarketHealth() {
      if (typeof api.traderInstanceRequest !== 'function') return
      // 一个请求没回来就不再叠加：慢网络下不能越积越多。
      if (this.marketHealthLoading || this.marketHealthUnsupported) return
      this.marketHealthLoading = true
      try {
        const data = await api.traderInstanceRequest<import('../types').MarketHealthResponse>('market')
        if (!data || !Array.isArray(data.instances)) return
        this.marketHealth = data
        this.marketHealthAt = Date.now()
        this.marketHealthError = ''
      } catch (e: any) {
        // 行情健康是辅助观测：失败时保留上一次数据，并在面板上标注"观测中断"。
        const message = typeof e === 'string' ? e : e?.message || String(e)
        if (/\b404\b|UPGRADE_REQUIRED|版本不匹配|INVALID_OPERATION|not found/i.test(message)) {
          // 旧服务端不支持该接口：停止轮询，避免每 2 秒一次无效请求。
          this.marketHealthUnsupported = true
          this.marketHealthError = '服务端尚未提供行情观测接口，需升级服务端'
        } else {
          this.marketHealthError = message
        }
      } finally {
        this.marketHealthLoading = false
      }
    },
    /** 手动切换行情源：钉死到目标源并立即生效（服务端走 forced_*）。 */
    async switchQuoteRoute(kind: 'ctp' | 'tianqin', port?: number) {
      await api.switchQuoteRoute(kind, port)
      // 下一次观测轮询会带回新的 route；这里不强刷，避免和 2s 轮询抢同一个请求。
    },
    async releaseQuoteRoute() {
      await api.releaseQuoteRoute()
    },
    async selectInstance(id: string) {
      const wasOverview = this.viewMode !== 'instance'
      this.viewMode = 'instance'
      if (id === this.selectedInstanceId) {
        this.persistViewState()
        if (wasOverview) this.recoverTrader()
        return
      }
      this.selectedInstanceId = id
      this.persistViewState()
      this.instanceGeneration++
      this.pushRevision++
      this.refreshing = false
      this.health = null; this.account = null; this.config = null
      this.tradingEnvironment = undefined
      this.brokerPositions = []; this.managedPositions = []; this.conditions = []; this.history = []
      this.resetArchive()
      this.tradeStale = false
      this.recoveryPending = false
      this.closeProgress = []; this.closeRequest = null
      this.statistics = null; this.strategyStatistics = null; this.executionQualitySummary = null
      this.executionIncidents = []; this.strategyComparison = null; this.positionQuotes = {}
      this.currentStrategy = null; this.strategyDiagnostics = null; this.strategyRevisions = []
      this.executionOrdersSeq++; this.executionOrders = []; this.executionOrdersTotal = 0
      this.executionOrdersPage = 1; this.executionOrdersError = ''; this.executionOrdersLoading = false
      this.executionOrdersPendingPage = null
      this.filterDate = ''; this.filterReason = ''; this.filterEvaluation = ''; this.filterIncident = ''
      this.errorMsg = null; this.bridgeOnline = false; this.lastPushAt = 0
      this.instanceStreamId = ''; this.instanceRevision = 0
      await this.refresh()
      if (this.activeTab === 'orders') await this.loadExecutionOrders()
    },
    async instanceAction<T = any>(action: Record<string, unknown>, refreshAfterAction = true) {
      const monitorOnly = action.action === 'configure' && (action.config as ExecutionConfig)?.mode === 'MonitorOnly'
      if (this.tradeStale && !monitorOnly && ['confirm', 'resume', 'configure', 'configure_strategy'].includes(String(action.action))) {
        throw Error('交易状态未同步，请等待刷新后再操作')
      }
      const id = this.selectedInstanceId
      const result = await api.traderInstanceRequest<T>('action', id, action)
      if (refreshAfterAction && id === this.selectedInstanceId) {
        await this.loadInstances()
        await this.refresh()
      }
      return result
    },
    async loginSimnow(id: string, credentials: SimnowLoginInput) {
      const result = await api.traderInstanceRequest('login', id, credentials)
      if (id === this.selectedInstanceId) {
        this.health = null; this.account = null; this.bridgeOnline = false
        this.brokerPositions = []; this.positionQuotes = {}; this.errorMsg = null
        this.resetArchive()
        this.closeProgress = []; this.closeRequest = null
        this.instanceGeneration++; this.pushRevision++
        this.refreshing = false
        await this.loadInstances()
        await this.refresh()
      }
      return result
    },
    applyInstanceDelta(payload: {
      instance_id: string
      delta: TraderDelta
      overview_only?: boolean
      diagnostic_changes?: DiagnosticChange[]
    }) {
      if (this.suspended || this.viewMode !== 'instance' || payload.instance_id !== this.selectedInstanceId) return
      if (payload.overview_only) { this.recoverTrader(); return }
      const delta = payload.delta
      if (delta.stream_id === this.instanceStreamId && delta.revision <= this.instanceRevision) return
      if (this.instanceStreamId !== delta.stream_id || delta.base_revision !== this.instanceRevision || delta.revision !== delta.base_revision + 1) {
        this.recoverTrader()
        return
      }
      let diagnostics = this.strategyDiagnostics
      if (payload.diagnostic_changes) {
        diagnostics = diagnostics && applyDiagnosticChanges(diagnostics, payload.diagnostic_changes)
        if (!diagnostics) {
          this.recoverTrader()
          return
        }
      }
      let conditions = this.conditions
      if (delta.conditions_patch) {
        const { upsert, remove } = delta.conditions_patch
        if ('conditions' in delta.changes || !Array.isArray(upsert) || !Array.isArray(remove) ||
          upsert.some(row => typeof row?.id !== 'string') || remove.some(id => typeof id !== 'string')) {
          this.recoverTrader()
          return
        }
        if (upsert.length || remove.length) {
          const indexed = new Map(conditions.map(row => [row.id, row]))
          for (const id of remove) indexed.delete(id)
          for (const row of upsert) indexed.set(row.id, row)
          conditions = [...indexed.values()]
        }
      }
      const baseline: LiveTraderSnapshot = {
        instance_id: this.selectedInstanceId, source: 'server', health: this.health, account: this.account,
        trading_environment: this.tradingEnvironment,
        broker_positions: this.brokerPositions, position_quotes: this.positionQuotes, config: this.config || undefined,
        managed_positions: this.managedPositions, conditions,
        history: this.historyTarget ? undefined : this.history,
        close_progress: this.closeProgress,
        statistics: this.statistics, strategy_statistics: this.strategyStatistics,
        execution_quality_summary: this.executionQualitySummary,
        execution_incidents: this.executionIncidents,
        strategy_comparison: this.strategyComparison,
        strategy: this.currentStrategy || undefined, strategy_diagnostics: diagnostics,
        strategy_revisions: this.strategyRevisions,
        bridge_online: this.bridgeOnline, execution_error: this.errorMsg,
        _stream_id: delta.stream_id, _revision: delta.revision,
      }
      this.applySnapshot({ ...baseline, ...delta.changes })
      this.pushRevision++; this.lastPushAt = Date.now()
    },
    applyInstanceHeartbeat(id: string, heartbeat: TraderHeartbeat) {
      if (this.suspended) return
      this.applyOverviewHeartbeat(id, heartbeat)
      if (this.viewMode !== 'instance' || id !== this.selectedInstanceId) return
      void this.verifyClosed()
      if (heartbeat.stream_id === this.instanceStreamId && heartbeat.revision < this.instanceRevision) return
      if (heartbeat.stream_id !== this.instanceStreamId || heartbeat.revision !== this.instanceRevision) {
        this.recoverTrader()
        return
      }
      this.lastPushAt = Date.now()
      if (id === 'default') this.pushRevision++
      if (heartbeat.health !== undefined) this.health = heartbeat.health
      if (heartbeat.account_updated_at != null && this.account) this.account.updated_at = heartbeat.account_updated_at
      if (id === 'default' && (!this.bridgeOnline || this.errorMsg || !this.account) && isMarketTradingWindow(new Date(this.now))) {
        this.recoverTrader()
      }
    },
    applySnapshot(snapshot: LiveTraderSnapshot) {
      if ((snapshot.instance_id || 'default') !== this.selectedInstanceId) return
      const sameStream = snapshot._stream_id && snapshot._stream_id === this.instanceStreamId
      if (sameStream && (snapshot._revision ?? 0) < this.instanceRevision) return
      const sameRevision = sameStream && snapshot._revision === this.instanceRevision
      if (snapshot._stream_id) { this.instanceStreamId = snapshot._stream_id; this.instanceRevision = snapshot._revision ?? 0 }
      else if (snapshot.source === 'local') { this.instanceStreamId = ''; this.instanceRevision = 0 }
      if (snapshot.source && snapshot.source !== this.snapshotSource) {
        if (this.snapshotSource) this.resetArchive()
        this.positionQuotes = {}
        this.closeProgress = []
        this.strategyStatistics = null
        this.executionQualitySummary = null
        this.executionIncidents = []
        this.strategyComparison = null
        this.currentStrategy = null; this.strategyDiagnostics = null; this.strategyRevisions = []
        this.executionOrdersSeq++
        this.executionOrders = []
        this.executionOrdersTotal = 0
        this.executionOrdersPage = 1
        this.executionOrdersError = ''
        this.executionOrdersLoading = false
        this.executionOrdersPendingPage = null
      }
      if (snapshot.source) this.snapshotSource = snapshot.source
      this.health = snapshot.health
      this.tradingEnvironment = snapshot.trading_environment
      this.bridgeOnline = snapshot.bridge_online !== false
      if (snapshot.account !== undefined) this.account = snapshot.account
      this.brokerPositions = snapshot.broker_positions || []
      if (snapshot.position_quotes !== undefined) this.positionQuotes = snapshot.position_quotes || {}
      if (snapshot.source !== 'local' && snapshot.bridge_online !== false) {
        this.lastPushAt = Date.now()
      }
      if (snapshot.config) this.config = snapshot.config
      if (snapshot.managed_positions) this.managedPositions = snapshot.managed_positions
      if (snapshot.close_progress !== undefined) this.closeProgress = snapshot.close_progress
      if (!sameRevision && snapshot.conditions) this.conditions = snapshot.conditions
      if (!sameRevision && snapshot.history) {
        if (this.historyTarget) this.resetArchive()
        this.history = snapshot.history
      } else if (snapshot.history_version) {
        void this.loadHistoryIndex(snapshot.history_version)
      }
      if (snapshot.rejected_version !== undefined && !snapshot.history) void this.loadRejections(snapshot.rejected_version)
      if (snapshot.managed_positions) void this.verifyClosed()
      if (snapshot.statistics !== undefined) this.statistics = snapshot.statistics
      if (snapshot.strategy_statistics !== undefined) this.strategyStatistics = snapshot.strategy_statistics
      if (snapshot.execution_quality_summary !== undefined) this.executionQualitySummary = snapshot.execution_quality_summary
      if (snapshot.execution_incidents !== undefined) this.executionIncidents = snapshot.execution_incidents
      if (snapshot.strategy_comparison !== undefined) this.strategyComparison = snapshot.strategy_comparison
      if (snapshot.source !== 'local') {
        this.currentStrategy = snapshot.strategy || null
        this.strategyDiagnostics = snapshot.strategy_diagnostics || null
        if (snapshot.strategy_revisions) this.strategyRevisions = snapshot.strategy_revisions
      }
      this.errorMsg = snapshot.execution_error || snapshot.health?.sync_error || null
    },

    resetArchive() {
      this.historySeq++; this.detailSeq++; this.closeCheckSeq++; this.rejectedSeq++
      this.rejectedVersion = ''; this.rejectedRows = []; this.rejectedError = ''
      this.history = []; this.detailRows = {}; this.detailConditions = []
      this.historyTarget = ''; this.historyVersion = ''; this.confirmedClosed = []
      this.historyError = ''; this.detailError = ''; this.historyLoading = false; this.detailLoading = false
    },

    async loadRejections(version: string | null) {
      if (this.suspended || (this.rejectedVersion === (version || '') && !this.rejectedError)) return
      const seq = ++this.rejectedSeq
      this.rejectedVersion = version || ''
      this.rejectedError = ''
      this.rejectedRows = []
      if (!version) return
      const rows: LiveConditionOrder[] = []
      try {
        for (let page = 1; ; page++) {
          const data: ArchivePage<LiveConditionOrder> = await api.traderInstanceRequest<ArchivePage<LiveConditionOrder>>('archive', this.selectedInstanceId,
            { kind: 'rejected', version, page, page_size: 250 })
          if (seq !== this.rejectedSeq) return
          if (data.version !== version || !data.items.length || !Number.isSafeInteger(data.total)) throw Error('拒单记录版本不一致')
          rows.push(...data.items)
          if (rows.length >= data.total) break
        }
        this.rejectedRows = rows
      } catch (error) {
        if (seq === this.rejectedSeq) {
          this.rejectedVersion = ''
          this.rejectedError = String(error)
        }
      }
    },

    // The fee estimate, calendar, version KPIs and filters span all pages. Fetch
    // only their columns and swap the index atomically once every page agrees.
    async loadHistoryIndex(version: string) {
      if (!version || this.suspended || (this.historyTarget === version && (this.historyLoading || this.historyVersion === version))) return
      const seq = ++this.historySeq
      const instance = this.selectedInstanceId
      this.historyTarget = version
      this.historyLoading = true
      this.historyError = ''
      this.detailSeq++; this.detailLoading = false
      try {
        const rows: LiveTradeRecord[] = []
        for (let page = 1; ; page++) {
          const data = await api.traderInstanceRequest<ArchivePage<LiveTradeRecord>>('archive', instance,
            { kind: 'index', version, page, page_size: 250 })
          if (seq !== this.historySeq || instance !== this.selectedInstanceId) return
          if (version !== data.version || !Array.isArray(data.items) || !Number.isSafeInteger(data.total)
            || data.items.some((r, i) => r._index !== rows.length + i)
            || rows.length + data.items.length > data.total) throw Error('流水索引版本或页码不一致')
          rows.push(...data.items)
          if (rows.length === data.total) break
          if (!data.items.length) throw Error('流水索引不完整')
        }
        this.detailRows = {}; this.detailConditions = []; this.detailError = ''
        this.history = rows
        this.historyVersion = version
      } catch (error) {
        if (seq === this.historySeq) this.historyError = String(error)
      } finally {
        if (seq === this.historySeq) this.historyLoading = false
      }
    },

    async loadHistoryDetails(rows: LiveTradeRecord[]) {
      const seq = ++this.detailSeq
      this.detailError = ''; this.detailLoading = false
      const version = this.historyVersion
      if (!version || !rows.length || this.suspended || version !== this.historyTarget) return
      const instance = this.selectedInstanceId
      this.detailLoading = true
      try {
        const data = await api.traderInstanceRequest<ArchivePage<LiveTradeRecord>>('archive', instance,
          { kind: 'history', version, indices: rows.map(r => r._index).join(',') })
        if (seq !== this.detailSeq || version !== this.historyVersion || instance !== this.selectedInstanceId) return
        if (data.version !== version || data.items.length !== rows.length
          || data.items.some((r, i) => r.id !== rows[i].id)) throw Error('流水明细版本不一致')
        this.detailRows = Object.fromEntries(data.items.map(row => [row.id, row]))
        this.detailConditions = data.conditions || []
      } catch (error) {
        if (seq === this.detailSeq) this.detailError = String(error)
      } finally {
        if (seq === this.detailSeq) this.detailLoading = false
      }
    },

    async verifyClosed() {
      const request = this.closeRequest
      if (!request?.positionIds?.length || !this.historyTarget || this.suspended) return
      const pending = request.positionIds.filter(id => !this.confirmedClosed.includes(id))
      if (!pending.length || pending.some(id => this.managedPositions.some(p => p.id === id && !p.is_closed && p.volume > 0))) return
      const seq = ++this.closeCheckSeq
      try {
        const closed = new Set<string>()
        for (let page = 1; ; page++) {
          const data = await api.traderInstanceRequest<ArchivePage<string>>('archive', this.selectedInstanceId,
            { kind: 'closed_ids', page, page_size: 250 })
          if (seq !== this.closeCheckSeq || this.closeRequest !== request) return
          for (const id of data.items) if (pending.includes(id)) closed.add(id)
          if (closed.size === pending.length || page * 250 >= data.total || !data.items.length) break
        }
        this.confirmedClosed = [...this.confirmedClosed, ...closed]
      } catch {
        // Absence from the active list never confirms a fill. Retry on heartbeat.
      }
    },

    async loadExecutionOrders(page?: number) {
      const requestedPage = page ?? this.executionOrdersPage
      if (this.executionOrdersLoading && this.executionOrdersPendingPage === requestedPage) return
      const seq = ++this.executionOrdersSeq
      this.executionOrdersLoading = true
      this.executionOrdersPendingPage = requestedPage
      this.executionOrdersError = ''
      try {
        const result = this.instancesSupported
          ? await api.traderInstanceRequest<{ items: ExecutionOrder[]; total: number; page: number; page_size: number }>('orders', this.selectedInstanceId, { page: requestedPage, page_size: this.executionOrdersPageSize })
          : await api.getExecutionOrders(requestedPage, this.executionOrdersPageSize)
        if (seq !== this.executionOrdersSeq) return
        this.executionOrders = result.items
        this.executionOrdersTotal = result.total
        this.executionOrdersPage = result.page
        this.executionOrdersPageSize = result.page_size
      } catch (e: any) {
        if (seq !== this.executionOrdersSeq) return
        this.executionOrdersError = typeof e === 'string' ? e : e?.message || '报单记录加载失败'
      } finally {
        if (seq === this.executionOrdersSeq) {
          this.executionOrdersLoading = false
          this.executionOrdersPendingPage = null
        }
      }
    },

    recoverTrader() {
      if (this.suspended) return
      if (this.viewMode === 'overview') {
        for (const id of this.overviewSelectedIds) {
          const cur = this.overviewCursors[id]
          if (cur) cur.needsResync = true
        }
        void this.loadOverview(this.overviewSelectedIds)
        return
      }
      this.tradeStale = true
      this.lastPushAt = 0
      this.lastRecoveryAt = Date.now()
      if (this.refreshing) this.recoveryPending = true
      else void this.refresh()
    },

    async refresh() {
      if (this.refreshing) return
      this.refreshing = true
      const revision = this.pushRevision
      const generation = this.instanceGeneration
      try {
        const res: any = this.instancesSupported
          ? await api.traderInstanceRequest<LiveTraderSnapshot>('snapshot', this.selectedInstanceId)
          : await api.getTraderSnapshot()
        if (generation !== this.instanceGeneration) return
        if (revision !== this.pushRevision && !this.tradeStale) return // New push supersedes an ordinary HTTP read.
        if (res?.success === false) throw new Error(res.error || '交易快照尚未就绪')
        const snapshot = res?.data !== undefined ? res.data : res
        if (snapshot) {
          // While the server is rebuilding a just-invalidated publication,
          // its immediate status read has no cursor. Never bind archive pages
          // to that temporary cache or apply older deltas on top of it.
          if (snapshot.history_version && !snapshot._stream_id && !snapshot.history) {
            if (revision !== this.pushRevision) return
            delete snapshot.history_version
            delete snapshot.rejected_version
            this.instanceStreamId = ''
            this.instanceRevision = 0
            this.tradeStale = true
            this.lastRecoveryAt = Date.now()
            this.applySnapshot(snapshot)
            return
          }
          if (revision !== this.pushRevision) {
            // A continuous stream must not starve recovery. A versioned response
            // already covered by newer contiguous events proves the gap is closed.
            if (snapshot._stream_id !== this.instanceStreamId || !snapshot._stream_id || snapshot._revision == null) return
            if (snapshot._revision <= this.instanceRevision) {
              if (!this.recoveryPending) this.tradeStale = false
              return
            }
          }
          this.now = Date.now()
          this.applySnapshot(snapshot)
          if ((snapshot.instance_id || 'default') === this.selectedInstanceId && !this.recoveryPending &&
            (!snapshot._stream_id || (snapshot._stream_id === this.instanceStreamId && snapshot._revision === this.instanceRevision))) {
            this.tradeStale = false
          }
        }
      } catch (e: any) {
        if (revision !== this.pushRevision || generation !== this.instanceGeneration) return
        this.errorMsg = typeof e === 'string' ? e : e?.message || '获取交易快照失败'
        this.tradeStale = true
        this.bridgeOnline = false
        if (this.health) this.health = { ...this.health, ready: false, healthy: false }
      } finally {
        if (generation === this.instanceGeneration) {
          this.refreshing = false
          if (this.recoveryPending && !this.suspended) {
            this.recoveryPending = false
            void this.refresh()
          }
        }
      }
    },

    async startRealtime() {
      this.stopRealtime()
      const generation = this.realtimeGeneration
      const add = async (listener: Promise<UnlistenFn>) => {
        const unlisten = await listener
        if (generation !== this.realtimeGeneration) unlisten()
        else this.realtimeListeners.push(unlisten)
      }
      try {
        const onDefaultSnapshot = (payload: LiveTraderSnapshot) => {
          if (this.suspended) return
          if (this.viewMode === 'overview' && this.overviewSelectedIds.includes('default')) {
            this.applyOverviewDefaultSnapshot(payload)
          }
          if (this.viewMode !== 'instance' || this.selectedInstanceId !== 'default') return
          this.pushRevision++
          this.lastPushAt = Date.now()
          this.applySnapshot(payload)
          if (payload.source === 'local' || !payload.history_version) this.tradeStale = false
        }
        await add(listen<LiveTraderSnapshot>('trader-updated', ({ payload }) => onDefaultSnapshot(payload)))
        const onDelta = (payload: Parameters<typeof this.applyInstanceDelta>[0]) => {
          if (this.suspended) return
          this.applyOverviewDelta(payload)
          this.applyInstanceDelta(payload)
        }
        await add(listen<TraderDelta>('trader-delta', ({ payload: delta }) => {
          // The publisher can send its initial baseline after the socket connects.
          if (delta.base_revision === 0 && delta.revision === 1 && !delta.conditions_patch) {
            onDefaultSnapshot({ health: null, broker_positions: [], ...delta.changes,
              instance_id: 'default', source: 'server', _stream_id: delta.stream_id, _revision: delta.revision })
          } else {
            onDelta({ instance_id: 'default', delta })
          }
        }))
        await add(listen<Parameters<typeof this.applyInstanceDelta>[0]>('trader-instance-delta', ({ payload }) => {
          onDelta(payload)
        }))
        await add(listen<{ instance_id: string; heartbeat: TraderHeartbeat }>('trader-instance-heartbeat', ({ payload }) => {
          this.applyInstanceHeartbeat(payload.instance_id, payload.heartbeat)
        }))
        await add(listen<TraderHeartbeat>('trader-heartbeat', ({ payload }) => {
          this.applyInstanceHeartbeat('default', payload)
        }))
        await add(listen('trader-resync-needed', () => this.recoverTrader()))
        await add(listen<string>('connection-status-changed', ({ payload }) => {
          if (this.suspended) return
          if (payload === 'connected') {
            // 重连后服务端可能已升级：重新探测行情观测接口。
            this.marketHealthUnsupported = false
            this.lastMarketFetchAt = 0
            void this.loadInstances()
            void this.loadMarketHealth()
            if (this.viewMode === 'overview' && this.overviewSelectedIds.length > 0) {
              void this.loadOverview(this.overviewSelectedIds)
            }
          }
          if (payload !== 'connected' && this.snapshotSource !== 'local') {
            this.tradeStale = true
            this.lastPushAt = 0
            this.bridgeOnline = false
            if (this.health) this.health = { ...this.health, ready: false, healthy: false }
            this.markOverviewDisconnected()
          }
        }))
        // Scoped streams are validated per instance against the HTTP baseline.
        // Global sequence gaps from chart filtering do not require a trader read.
        await add(listen('trader-stream-disconnected', () => {
          this.lastPushAt = 0
          this.bridgeOnline = false
          if (this.health) this.health = { ...this.health, ready: false, healthy: false }
          this.markOverviewDisconnected()
        }))
      } catch {
        // Browser preview or unavailable native events: use cache-only recovery reads.
      }
      if (generation !== this.realtimeGeneration) return
      this.pollTimer = setInterval(() => {
        if (this.suspended) return
        this.now = Date.now()
        const isTrading = isMarketTradingWindow(new Date(this.now))
        // 开盘/收盘切换时立刻补一次：否则休市的 30 秒低频会让界面在上一次
        // 响应里的 session_open=false 上多停留半分钟，误显示"休市"。
        if (this.marketWasTrading !== null && this.marketWasTrading !== isTrading) {
          this.lastMarketFetchAt = 0
        }
        this.marketWasTrading = isTrading
        // 行情健康：交易时段 5 秒一次，休市 30 秒一次。
        // 界面上的"距今几秒"由本地时钟逐秒推进，所以降频不会让红黄绿判定变迟钝，
        // 只是"近一分钟笔数/序列号"的采样粒度变粗。
        if (this.now - this.lastMarketFetchAt >= (isTrading ? 5000 : 30000)) {
          this.lastMarketFetchAt = this.now
          void this.loadMarketHealth()
        }
        // Healthy streams send a heartbeat every 15 s. Only recover via HTTP when stale.
        // When there is an error or the trader data is not yet synchronized, retry more actively (5s).
        const hasError = Boolean(this.errorMsg) || !this.bridgeOnline || !this.account
        const staleTimeout = !isTrading ? 60000 : hasError ? 5000 : 45000
        const minInterval = !isTrading ? 60000 : hasError ? 5000 : 15000
        if (this.viewMode === 'instance' && (((this.tradeStale || this.historyError || this.rejectedError) && this.now - this.lastRecoveryAt > 5000)
          || (this.now - this.lastPushAt > staleTimeout && this.now - this.lastRecoveryAt > minInterval))) {
          this.lastRecoveryAt = this.now
          void this.refresh()
        }
        if (this.viewMode === 'overview' && this.overviewSelectedIds.length > 0 && !this.overviewLoading) {
          const staleOrPending = this.overviewSelectedIds.filter((id) => {
            const entry = this.overviewById[id]
            const cur = this.overviewCursors[id]
            if (!entry || !entry.overview_ready || cur?.needsResync) return true
            if (!entry.bridge_online || !cur || cur.lastStreamAt === 0) return true
            return this.now - cur.lastStreamAt > staleTimeout
          })
          const ovInterval = staleOrPending.some((id) => this.overviewCursors[id]?.needsResync || !this.overviewById[id]?.overview_ready)
            ? 5000
            : 15000
          if (staleOrPending.length > 0 && this.now - this.lastOverviewRecoveryAt > ovInterval) {
            this.lastOverviewRecoveryAt = this.now
            void this.loadOverview(staleOrPending)
          }
        }
      }, 1000)
    },

    stopRealtime() {
      this.realtimeGeneration++
      this.executionOrdersSeq++
      this.executionOrdersLoading = false
      this.executionOrdersPendingPage = null
      if (this.pollTimer) clearInterval(this.pollTimer)
      this.pollTimer = null
      if (this.overviewResyncTimer) clearTimeout(this.overviewResyncTimer)
      this.overviewResyncTimer = null
      this.realtimeListeners.splice(0).forEach((unlisten) => unlisten())
    },

    sortIdsByInstanceOrder(ids: string[]): string[] {
      const deduped: string[] = []
      const seen = new Set<string>()
      for (const id of ids) {
        if (typeof id !== 'string' || !id || seen.has(id)) continue
        seen.add(id)
        deduped.push(id)
      }
      if (this.instanceOrder.length === 0) return deduped
      const rank = new Map<string, number>()
      this.instanceOrder.forEach((id, idx) => rank.set(id, idx))
      return deduped.sort((a, b) => {
        const ra = rank.get(a)
        const rb = rank.get(b)
        if (ra != null && rb != null) return ra - rb
        if (ra != null) return -1
        if (rb != null) return 1
        return 0
      })
    },

    persistInstanceOrder() {
      try {
        if (typeof localStorage !== 'undefined' && typeof localStorage.setItem === 'function') {
          localStorage.setItem(INSTANCE_ORDER_STORAGE_KEY, JSON.stringify(this.instanceOrder))
        }
      } catch {
        // Ignore storage write errors in restricted environments.
      }
    },

    syncInstanceOrder() {
      const catalogRows = this.instanceCatalog?.instances || []
      const validIds = catalogRows.map((r) => r.instance.id)
      const validSet = new Set(validIds)
      let baseOrder = this.instanceOrder
      let hasPersisted = false
      if (!this.instanceOrderInitialized) {
        try {
          const raw = typeof localStorage !== 'undefined' && typeof localStorage.getItem === 'function'
            ? localStorage.getItem(INSTANCE_ORDER_STORAGE_KEY)
            : null
          if (raw != null) {
            const parsed = JSON.parse(raw)
            if (Array.isArray(parsed)) {
              baseOrder = parsed.filter((id): id is string => typeof id === 'string')
              hasPersisted = true
            }
          }
        } catch {
          baseOrder = []
        }
        this.instanceOrderInitialized = true
      }
      const next: string[] = []
      const seen = new Set<string>()
      for (const id of baseOrder) {
        if (!validSet.has(id) || seen.has(id)) continue
        seen.add(id)
        next.push(id)
      }
      for (const id of validIds) {
        if (!seen.has(id)) {
          seen.add(id)
          next.push(id)
        }
      }
      this.instanceOrder = next
      if (hasPersisted) {
        this.persistInstanceOrder()
      }
    },

    setInstanceOrder(ids: string[]) {
      const catalogRows = this.instanceCatalog?.instances || []
      const validIds = catalogRows.map((r) => r.instance.id)
      const validSet = validIds.length > 0 ? new Set(validIds) : null
      const next: string[] = []
      const seen = new Set<string>()
      for (const id of ids) {
        if (typeof id !== 'string' || !id || seen.has(id)) continue
        if (validSet && !validSet.has(id)) continue
        seen.add(id)
        next.push(id)
      }
      for (const id of this.instanceOrder) {
        if (seen.has(id)) continue
        if (validSet && !validSet.has(id)) continue
        seen.add(id)
        next.push(id)
      }
      for (const id of validIds) {
        if (!seen.has(id)) {
          seen.add(id)
          next.push(id)
        }
      }
      this.instanceOrder = next
      this.instanceOrderInitialized = true
      this.persistInstanceOrder()
      if (this.overviewSelectedIds.length > 0) {
        this.setOverviewSelectedIds(this.overviewSelectedIds)
      }
    },

    applyOverviewSubsetOrder(subsetIds: string[]) {
      const cleanedSubset: string[] = []
      const subsetSet = new Set<string>()
      for (const id of subsetIds) {
        if (typeof id !== 'string' || !id || subsetSet.has(id)) continue
        subsetSet.add(id)
        cleanedSubset.push(id)
      }
      if (cleanedSubset.length === 0) return
      const currentFull = this.instanceOrder.length > 0
        ? [...this.instanceOrder]
        : (this.instanceCatalog?.instances || []).map((r) => r.instance.id)
      let cursor = 0
      const merged: string[] = []
      const placed = new Set<string>()
      for (const id of currentFull) {
        if (subsetSet.has(id)) {
          const replacement = cleanedSubset[cursor++]
          if (replacement && !placed.has(replacement)) {
            placed.add(replacement)
            merged.push(replacement)
          }
        } else if (!placed.has(id)) {
          placed.add(id)
          merged.push(id)
        }
      }
      while (cursor < cleanedSubset.length) {
        const extra = cleanedSubset[cursor++]
        if (extra && !placed.has(extra)) {
          placed.add(extra)
          merged.push(extra)
        }
      }
      this.setInstanceOrder(merged)
    },

    initOverviewSelection() {
      const catalogRows = this.instanceCatalog?.instances || []
      const validIds = new Set(catalogRows.map((r) => r.instance.id))
      if (!this.overviewSelectionInitialized) {
        let saved: string[] | null = null
        try {
          const raw = typeof localStorage !== 'undefined' && typeof localStorage.getItem === 'function'
            ? localStorage.getItem(OVERVIEW_STORAGE_KEY)
            : null
          if (raw != null) {
            const parsed = JSON.parse(raw)
            if (Array.isArray(parsed)) {
              saved = parsed.filter((id): id is string => typeof id === 'string' && validIds.has(id))
            }
          }
        } catch {
          saved = null
        }
        if (saved != null) {
          this.overviewSelectedIds = this.sortIdsByInstanceOrder(saved)
        } else {
          const realIds = catalogRows.filter((r) => inferInstanceEnvironment(r) === 'real').map((r) => r.instance.id)
          if (realIds.length > 0) {
            this.overviewSelectedIds = this.sortIdsByInstanceOrder(realIds)
          } else {
            const simnowIds = catalogRows.filter((r) => inferInstanceEnvironment(r) === 'simnow').map((r) => r.instance.id)
            this.overviewSelectedIds = this.sortIdsByInstanceOrder(
              simnowIds.length > 0
                ? simnowIds
                : catalogRows.map((r) => r.instance.id),
            )
          }
        }
        this.overviewSelectionInitialized = true
      } else if (catalogRows.length > 0) {
        const filtered = this.sortIdsByInstanceOrder(
          this.overviewSelectedIds.filter((id) => validIds.has(id)),
        )
        const orderChanged = filtered.length !== this.overviewSelectedIds.length
          || filtered.some((id, idx) => id !== this.overviewSelectedIds[idx])
        if (orderChanged) {
          this.setOverviewSelectedIds(filtered)
        }
      }
    },

    setOverviewSelectedIds(ids: string[]) {
      const catalogRows = this.instanceCatalog?.instances
      const validIds = catalogRows ? new Set(catalogRows.map((r) => r.instance.id)) : null
      const filtered: string[] = []
      for (const id of ids) {
        if (typeof id !== 'string' || !id || filtered.includes(id)) continue
        if (validIds && !validIds.has(id)) continue
        filtered.push(id)
      }
      const next = this.sortIdsByInstanceOrder(filtered)
      const nextSet = new Set(next)
      const added = next.filter((id) => !this.overviewById[id])
      for (const existingId of Object.keys(this.overviewById)) {
        if (!nextSet.has(existingId)) {
          delete this.overviewById[existingId]
          delete this.overviewCursors[existingId]
        }
      }
      this.overviewSelectedIds = next
      this.overviewSelectionInitialized = true
      try {
        if (typeof localStorage !== 'undefined' && typeof localStorage.setItem === 'function') {
          localStorage.setItem(OVERVIEW_STORAGE_KEY, JSON.stringify(next))
        }
      } catch {
        // Ignore storage write errors in restricted environments.
      }
      if (this.viewMode === 'overview' && added.length > 0) {
        void this.loadOverview(added)
      }
    },

    toggleOverviewInstance(id: string) {
      if (this.overviewSelectedIds.includes(id)) {
        this.setOverviewSelectedIds(this.overviewSelectedIds.filter((item) => item !== id))
      } else {
        this.setOverviewSelectedIds([...this.overviewSelectedIds, id])
      }
    },

    selectOverviewPreset(preset: 'real' | 'all' | 'clear') {
      if (preset === 'clear') {
        this.setOverviewSelectedIds([])
        return
      }
      const rows = this.instanceCatalog?.instances || []
      const ids = preset === 'real'
        ? rows.filter((r) => inferInstanceEnvironment(r) === 'real').map((r) => r.instance.id)
        : rows.map((r) => r.instance.id)
      this.setOverviewSelectedIds(ids)
    },

    persistViewState() {
      if (this.viewStatePinnedToWindow) return
      try {
        if (typeof localStorage !== 'undefined' && typeof localStorage.setItem === 'function') {
          localStorage.setItem(VIEW_STATE_STORAGE_KEY, JSON.stringify({
            viewMode: this.viewMode,
            instanceId: this.selectedInstanceId,
            activeTab: this.activeTab,
          }))
        }
      } catch {
        // Ignore storage write errors in restricted environments.
      }
    },

    restoreViewState() {
      try {
        const raw = typeof localStorage !== 'undefined' && typeof localStorage.getItem === 'function'
          ? localStorage.getItem(VIEW_STATE_STORAGE_KEY)
          : null
        if (!raw) return
        const parsed = JSON.parse(raw) as {
          viewMode?: string
          instanceId?: string
          activeTab?: string
        }
        if (parsed.viewMode === 'overview' || parsed.viewMode === 'instance') {
          this.viewMode = parsed.viewMode
        }
        if (typeof parsed.instanceId === 'string' && parsed.instanceId.trim()) {
          this.selectedInstanceId = parsed.instanceId.trim()
        }
        if (parsed.activeTab && VALID_TRADER_TABS.has(parsed.activeTab as LiveTraderTab)) {
          this.activeTab = parsed.activeTab as LiveTraderTab
        }
      } catch {
        // Ignore malformed localStorage state.
      }
    },

    async enterOverview() {
      this.viewMode = 'overview'
      this.persistViewState()
      if (!this.instanceCatalog) {
        await this.loadInstances()
      } else if (!this.overviewSelectionInitialized) {
        this.initOverviewSelection()
      }
      await this.loadOverview(this.overviewSelectedIds)
    },

    setActiveTab(tab: LiveTraderTab) {
      this.viewMode = 'instance'
      this.activeTab = tab
      this.persistViewState()
    },

    async loadOverview(ids?: string[]) {
      if (typeof api.traderInstanceRequest !== 'function') return
      const targetIds = (ids ?? this.overviewSelectedIds).filter((id) => this.overviewSelectedIds.includes(id))
      if (targetIds.length === 0) {
        this.overviewLoading = false
        this.overviewError = ''
        return
      }
      const seq = ++this.overviewSeq
      const startPushGen = new Map(
        targetIds.map((id) => [id, this.overviewCursors[id]?.pushGeneration ?? 0]),
      )
      this.overviewLoading = true
      this.overviewError = ''
      try {
        const res = await api.traderInstanceRequest<{ instances: TraderOverviewInstance[] }>(
          'overview',
          undefined,
          { ids: targetIds },
        )
        const rows = Array.isArray(res?.instances) ? res.instances : []
        const now = Date.now()
        this.now = Math.max(this.now, now)
        for (const row of rows) {
          const id = row.instance_id
          if (!this.overviewSelectedIds.includes(id)) continue
          const cur = this.overviewCursors[id]
          const startGen = startPushGen.get(id) ?? 0
          if (
            cur
            && cur.pushGeneration !== startGen
            && row._stream_id
            && cur.streamId === row._stream_id
            && cur.revision >= (row._revision ?? 0)
          ) {
            continue
          }
          const activeManaged = Array.isArray(row.managed_positions)
            ? row.managed_positions.filter((p) => !p.is_closed && p.volume > 0)
            : []
          this.overviewById[id] = {
            ...row,
            managed_positions: activeManaged,
            broker_positions: row.broker_positions || [],
            position_quotes: row.position_quotes || {},
          }
          this.overviewCursors[id] = {
            streamId: row._stream_id || '',
            revision: row._revision ?? 0,
            lastStreamAt: row.overview_ready && row.bridge_online ? now : 0,
            needsResync: !row.overview_ready,
            pushGeneration: cur?.pushGeneration ?? 0,
          }
        }
      } catch (e: any) {
        if (seq === this.overviewSeq) {
          this.overviewError = typeof e === 'string' ? e : e?.message || '账户总览加载失败'
        }
      } finally {
        if (seq === this.overviewSeq) this.overviewLoading = false
      }
    },

    scheduleOverviewResync() {
      if (this.overviewResyncTimer || this.viewMode !== 'overview') return
      this.overviewResyncTimer = setTimeout(() => {
        this.overviewResyncTimer = null
        if (this.viewMode !== 'overview') return
        const ids = this.overviewSelectedIds.filter((id) => this.overviewCursors[id]?.needsResync)
        if (ids.length > 0) void this.loadOverview(ids)
      }, 50)
    },

    markOverviewDisconnected() {
      for (const id of Object.keys(this.overviewCursors)) {
        this.overviewCursors[id].lastStreamAt = 0
        if (this.overviewById[id]) {
          this.overviewById[id] = { ...this.overviewById[id], bridge_online: false }
        }
      }
    },

    applyOverviewDelta(payload: {
      instance_id: string
      delta: TraderDelta
    }) {
      if (this.viewMode !== 'overview') return
      const id = payload.instance_id
      if (!this.overviewSelectedIds.includes(id)) return
      const delta = payload.delta
      const cur = this.overviewCursors[id]
      const entry = this.overviewById[id]
      if (cur?.streamId === delta.stream_id && delta.revision <= cur.revision) return
      if (
        !cur
        || !entry
        || !entry.overview_ready
        || cur.streamId !== delta.stream_id
        || delta.base_revision !== cur.revision
        || delta.revision !== delta.base_revision + 1
      ) {
        this.overviewCursors[id] = {
          streamId: cur?.streamId || '',
          revision: cur?.revision ?? 0,
          lastStreamAt: cur?.lastStreamAt ?? 0,
          needsResync: true,
          pushGeneration: (cur?.pushGeneration ?? 0) + 1,
        }
        this.scheduleOverviewResync()
        return
      }
      cur.revision = delta.revision
      cur.lastStreamAt = Date.now()
      cur.needsResync = false
      cur.pushGeneration++
      const changes = delta.changes || {}
      if (!OVERVIEW_DELTA_KEYS.some((key) => key in changes)) return
      const next: TraderOverviewInstance = { ...entry }
      if ('health' in changes) next.health = changes.health ?? null
      if ('account' in changes) next.account = changes.account ?? null
      if ('broker_positions' in changes) next.broker_positions = changes.broker_positions || []
      if ('position_quotes' in changes) next.position_quotes = changes.position_quotes || {}
      if ('statistics' in changes) next.statistics = changes.statistics ?? null
      if ('bridge_online' in changes) next.bridge_online = changes.bridge_online !== false
      if ('paused' in changes && changes.paused !== undefined) next.paused = Boolean(changes.paused)
      if ('execution_error' in changes) next.execution_error = changes.execution_error ?? null
      if ('strategy' in changes) {
        next.strategy = changes.strategy
          ? {
              strategy_id: changes.strategy.strategy_id,
              code_version: changes.strategy.code_version,
              revision: changes.strategy.revision,
            }
          : null
      }
      if ('managed_positions' in changes) {
        next.managed_positions = (changes.managed_positions || [])
          .filter((p) => !p.is_closed && p.volume > 0)
          .map((p) => ({
            id: p.id,
            instrument_id: p.instrument_id,
            symbol: p.symbol,
            direction: p.direction,
            volume: p.volume,
            fill_price: p.fill_price,
            initial_stop_price: p.initial_stop_price,
            current_stop_price: p.current_stop_price,
            target_price: p.target_price,
            risk: p.risk,
            is_closed: false,
          }))
      }
      this.overviewById[id] = next
    },

    applyOverviewHeartbeat(
      id: string,
      heartbeat: TraderHeartbeat,
    ) {
      if (this.viewMode !== 'overview' || !this.overviewSelectedIds.includes(id)) return
      const cur = this.overviewCursors[id]
      const entry = this.overviewById[id]
      if (cur?.streamId === heartbeat.stream_id && heartbeat.revision < cur.revision) return
      if (!cur || !entry || !entry.overview_ready || cur.streamId !== heartbeat.stream_id || heartbeat.revision !== cur.revision) {
        this.overviewCursors[id] = {
          streamId: cur?.streamId || '',
          revision: cur?.revision ?? 0,
          lastStreamAt: cur?.lastStreamAt ?? 0,
          needsResync: true,
          pushGeneration: (cur?.pushGeneration ?? 0) + 1,
        }
        this.scheduleOverviewResync()
        return
      }
      cur.lastStreamAt = Date.now()
      if (heartbeat.health !== undefined || heartbeat.account_updated_at != null) {
        const next: TraderOverviewInstance = { ...entry }
        if (heartbeat.health !== undefined) next.health = heartbeat.health
        if (heartbeat.account_updated_at != null && next.account) {
          next.account = { ...next.account, updated_at: heartbeat.account_updated_at }
        }
        this.overviewById[id] = next
      }
    },

    applyOverviewDefaultSnapshot(payload: LiveTraderSnapshot) {
      if (payload.source === 'local') return
      const existing = this.overviewById.default
      const catalogRow = this.instanceCatalog?.instances.find((r) => r.instance.id === 'default')
      const now = Date.now()
      const cur = this.overviewCursors.default
      if (
        cur
        && payload._stream_id
        && payload._stream_id === cur.streamId
        && (payload._revision ?? 0) < cur.revision
      ) {
        return
      }
      const next: TraderOverviewInstance = {
        instance_id: 'default',
        name: existing?.name || catalogRow?.instance.name || '现有 N 字形策略',
        account_id: payload.account_id || existing?.account_id || catalogRow?.account.id || 'default',
        account_kind: payload.account_kind || existing?.account_kind || catalogRow?.account.kind || 'ctp',
        trading_environment: payload.trading_environment
          || existing?.trading_environment
          || (catalogRow ? inferInstanceEnvironment(catalogRow) : 'real'),
        account_identity: existing?.account_identity
          || (catalogRow?.account.kind === 'paper'
            ? `paper:${catalogRow.account.id}`
            : `ctp:${payload.health?.broker_id || catalogRow?.account.broker_id || ''}:${payload.health?.user_id || catalogRow?.account.user_id || ''}`),
        overview_ready: true,
        _stream_id: payload._stream_id ?? null,
        _revision: payload._revision ?? null,
        paused: payload.paused ?? existing?.paused ?? catalogRow?.paused ?? false,
        bridge_online: payload.bridge_online !== false,
        execution_error: payload.execution_error ?? payload.health?.sync_error ?? null,
        strategy: payload.strategy
          ? {
              strategy_id: payload.strategy.strategy_id,
              code_version: payload.strategy.code_version,
              revision: payload.strategy.revision,
            }
          : existing?.strategy ?? null,
        health: payload.health ?? existing?.health ?? null,
        account: payload.account !== undefined ? payload.account : existing?.account ?? null,
        broker_positions: payload.broker_positions || [],
        managed_positions: (payload.managed_positions || [])
          .filter((p) => !p.is_closed && p.volume > 0)
          .map((p) => ({
            id: p.id,
            instrument_id: p.instrument_id,
            symbol: p.symbol,
            direction: p.direction,
            volume: p.volume,
            fill_price: p.fill_price,
            initial_stop_price: p.initial_stop_price,
            current_stop_price: p.current_stop_price,
            target_price: p.target_price,
            risk: p.risk,
            is_closed: false,
          })),
        position_quotes: payload.position_quotes || {},
        statistics: payload.statistics !== undefined ? payload.statistics : existing?.statistics ?? null,
      }
      this.overviewById.default = next
      this.overviewCursors.default = {
        streamId: payload._stream_id || '',
        revision: payload._revision ?? 0,
        lastStreamAt: next.bridge_online ? now : 0,
        needsResync: false,
        pushGeneration: (cur?.pushGeneration ?? 0) + 1,
      }
    },

    async confirmCondition(id: string) {
      if (this.tradeStale) { notify.error('交易状态正在同步，请等待更新后再确认'); return }
      try {
        if (this.instancesSupported) await this.instanceAction({ action: 'confirm', condition_id: id })
        else await api.confirmConditionOrder(id)
        notify.success('开仓任务已确认，等待柜台委托和成交回报')
        await this.refresh()
      } catch (e: any) {
        notify.error(`开仓确认失败: ${e}`)
      }
    },

    async cancelCondition(id: string) {
      try {
        if (this.instancesSupported) await this.instanceAction({ action: 'cancel', condition_id: id })
        else await api.cancelConditionOrder(id)
        notify.success('条件单已撤销')
        await this.refresh()
      } catch (e: any) {
        notify.error(`撤销失败: ${e}`)
      }
    },

    async setEntryRiskFilter(ticks: number) {
      if (!this.config || this.updatingEntryFilter || ![0, 10].includes(ticks)) return
      this.updatingEntryFilter = true
      const requestedInstance = this.selectedInstanceId
      const next = { ...this.config, min_entry_risk_ticks: ticks }
      try {
        if (this.instancesSupported) await this.instanceAction({ action: 'configure', config: next })
        else await api.updateTraderConfig(next)
        if (requestedInstance !== this.selectedInstanceId) return
        this.config = next
        notify.success(ticks ? '实际新开仓启用10 tick过滤；原规则继续影子观察' : '实际新开仓采用原规则；10 tick组继续影子观察')
      } catch (e: any) {
        notify.error(`修改入场过滤失败: ${e}`)
      } finally {
        this.updatingEntryFilter = false
      }
    },

    async setP3RunnerComparison(enabled: boolean) {
      if (this.updatingP3Runner) return
      this.updatingP3Runner = true
      try {
        await this.instanceAction({ action: 'p3_runner_comparison', enabled })
      } catch (error) {
        notify.error(`保存 P3 余仓对比失败: ${error}`)
      } finally {
        this.updatingP3Runner = false
      }
    },

    async setMode(mode: 'MonitorOnly' | 'SemiAuto' | 'FullAuto') {
      if (this.tradeStale && mode !== 'MonitorOnly') { notify.error('交易状态未同步，请稍后再启用交易'); return }
      const current = this.config || {
        mode: 'SemiAuto',
        max_risk_percent: 1.0,
        default_large_volume: 2,
        default_small_volume: 1,
        daily_loss_limit_r: 3.0,
      }
      const requestedInstance = this.selectedInstanceId
      const nextCfg = { ...current, mode }
      try {
        if (this.instancesSupported) await this.instanceAction({ action: 'configure', config: nextCfg })
        else await api.updateTraderConfig(nextCfg)
        if (requestedInstance !== this.selectedInstanceId) return
        this.config = nextCfg
        localStorage.setItem(this.instancesSupported ? `ntrend_trader_mode:${requestedInstance}` : 'ntrend_trader_mode', mode)
        const label = mode === 'FullAuto' ? '全自动执行' : mode === 'SemiAuto' ? '半自动确认' : '仅监控'
        notify.success(`已切换交易执行模式为: ${label}`)
      } catch (e: any) {
        notify.error(`修改执行模式失败: ${e}`)
      }
    },

    async emergencyCancelAll() {
      try {
        if (this.instancesSupported) await this.instanceAction({ action: 'cancel_all' })
        else await api.emergencyCancelAll()
        notify.warning('已向柜台发送全撤指令')
        await this.refresh()
      } catch (e: any) {
        notify.error(`紧急全撤失败: ${e}`)
      }
    },

    async emergencyCloseAll() {
      if (this.closeRequest?.status === 'submitting') return
      const generation = this.instanceGeneration
      this.closeRequest = { status: 'submitting' }
      try {
        if (this.instancesSupported) {
          const result = await this.instanceAction<{ position_ids?: string[] }>({ action: 'close_all' })
          if (generation !== this.instanceGeneration) return
          this.confirmedClosed = []
          this.closeRequest = { status: 'accepted', positionIds: result?.position_ids }
          void this.verifyClosed()
        } else {
          const result = await api.emergencyCloseAll()
          if (generation !== this.instanceGeneration) return
          if (result === false || result?.success === false) throw new Error(result?.error || '柜台未接受平仓请求')
          this.closeRequest = { status: 'accepted' }
          await this.refresh()
        }
      } catch (e: any) {
        if (generation !== this.instanceGeneration) return
        this.closeRequest = { status: 'failed', error: e?.message || String(e) }
      }
    },

    async closePosition(positionId: string, volume?: number, reason?: string, note?: string) {
      try {
        let progress: PositionCloseProgress | undefined
        let reconciledUnknown = false
        let reconcileError: string | undefined
        if (this.instancesSupported) {
          const result = await this.instanceAction<{
            close_progress?: PositionCloseProgress
            reconciled_unknown?: boolean
            reconcile_error?: string
          }>({
            action: 'close_position',
            position_id: positionId,
            volume,
            reason,
            note,
          }, false)
          progress = result?.close_progress
          reconciledUnknown = Boolean(result?.reconciled_unknown)
          reconcileError = result?.reconcile_error
          if (progress) {
            this.closeProgress = [
              ...this.closeProgress.filter(row => row.position_id !== positionId),
              progress,
            ]
          }
        }
        const current = progress || this.closeProgress.find(row => row.position_id === positionId)
        if (reconcileError && reconciledUnknown) {
          notify.warning(
            `旧未知委托已解除，但新平仓单未确认：${reconcileError}`,
            { title: '旧占用已解除，报单仍需确认', duration: 0 },
          )
        } else if (reconcileError) {
          notify.warning(
            `平仓任务已登记，但安全核验未通过，没有发出新报单：${reconcileError}`,
            { title: '未向柜台发出新报单', duration: 0 },
          )
        } else if (reconciledUnknown) {
          notify.success('旧未知委托已自动核验并解除占用，系统正在向柜台提交平仓单')
        } else if (current && ['waiting_ack', 'cancel_unconfirmed'].includes(current.status)) {
          notify.warning(
            `平仓请求已登记，但没有发出新报单：旧委托 #${current.order_ref || '未知'} 仍占用可平数量。`,
            { title: '未向柜台发出新报单', duration: 0 },
          )
        } else if (current?.status === 'working') {
          notify.success(`平仓委托 #${current.order_ref || '未知'} 已报到柜台，等待成交`)
        } else {
          notify.success('平仓任务已登记，系统正在等待报单条件；这不代表已经成交')
        }
        void this.refresh()
        return true
      } catch (e: any) {
        notify.error(`平仓失败: ${e?.message || e}`)
        return false
      }
    },

    async reconcileUnknownOrder(orderRef: string) {
      try {
        const result = await this.instanceAction<{ reconciled?: boolean }>({
          action: 'reconcile_unknown_order',
          order_ref: orderRef,
        })
        notify.success(result?.reconciled === false
          ? '该委托此前已完成对账，无需重复核销'
          : '已确认原委托未到柜台并解除占用；未完成的平仓任务会按风控重新报单')
        await this.refresh()
        return true
      } catch (e: any) {
        notify.error(`核销失败：${e?.message || e}`)
        return false
      }
    },

    async updateTradeRecord(tradeId: string, userNote?: string, exitReason?: string) {
      try {
        if (this.instancesSupported) {
          await this.instanceAction({
            action: 'update_trade_record',
            trade_id: tradeId,
            user_note: userNote,
            exit_reason: exitReason,
          })
        }
        const rec = this.history.find((h) => h.id === tradeId)
        if (rec) {
          if (userNote !== undefined) rec.user_note = userNote
          if (exitReason !== undefined) rec.exit_reason = exitReason
        }
        notify.success('备注已更新')
        await this.refresh()
      } catch (e: any) {
        notify.error(`更新备注失败: ${e?.message || e}`)
      }
    },

    async updateExecutionAssessment(
      targetKind: 'order' | 'position' | 'trade',
      targetId: string,
      executionClass: import('../types').ExecutionClass,
      evaluationStatus: import('../types').EvaluationStatus,
      incidentId?: string,
      note?: string,
    ) {
      await this.instanceAction({
        action: 'update_execution_assessment',
        target_kind: targetKind,
        target_id: targetId,
        execution_class: executionClass,
        evaluation_status: evaluationStatus,
        incident_id: incidentId || null,
        note: note || null,
      })
      notify.success('执行归因已更新')
    },

    async createExecutionIncident(input: {
      title: string
      started_at: number
      ended_at: number
      note?: string
      order_refs: string[]
      position_ids: string[]
      trade_ids: string[]
    }) {
      const incident = await this.instanceAction<import('../types').ExecutionIncident>({
        action: 'create_execution_incident',
        ...input,
        note: input.note || null,
      })
      notify.success('执行事故已归档')
      return incident
    },

    async syncBrokerPositions() {
      try {
        if (this.instancesSupported) {
          await this.instanceAction({
            action: 'sync_broker_positions',
          })
        }
        notify.success('已按柜台真实持仓完成对齐核销')
        await this.refresh()
      } catch (e: any) {
        notify.error(`对齐核销失败: ${e?.message || e}`)
      }
    },
  },
})
