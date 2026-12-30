<script setup lang="ts">
import TraderInstancesPanel from '../components/TraderInstancesPanel.vue'
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { openLiveTraderWindow } from '../utils/openLiveTraderWindow'
import { traderWindowTitle } from '../utils/traderWindowTitle'
import { isTauri } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { emit } from '@tauri-apps/api/event'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import {
  NAlert,
  NBadge,
  NButton,
  NDivider,
  NEmpty,
  NIcon,
  NInput,
  NInputNumber,
  NModal,
  NPagination,
  NPopconfirm,
  NPopover,
  NSelect,
  NSpin,
  NTag,
  NTooltip,
} from 'naive-ui'
import {
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  Bolt,
  Check,
  CircleCheck,
  CircleX,
  Clock,
  ExternalLink,
  Eye,
  Flame,
  History,
  InfoCircle,
  LayersSubtract,
  Pencil,
  Refresh,
  ShieldCheck,
  Target,
  Trash,
  X,
} from '@vicons/tabler'
import { useLiveTraderStore } from '../stores/liveTrader'
import StrategyComparisonPanel from '../components/StrategyComparisonPanel.vue'
import RetracementShadowPanel from '../components/RetracementShadowPanel.vue'
import P3RunnerComparisonPanel from '../components/P3RunnerComparisonPanel.vue'
import P3V4ComparisonPanel from '../components/P3V4ComparisonPanel.vue'
import P2AkComparisonPanel from '../components/P2AkComparisonPanel.vue'
import P3StallComparisonPanel from '../components/P3StallComparisonPanel.vue'
import TradePnlCalendarPopover from '../components/TradePnlCalendarPopover.vue'
import StrategyRevisionPanel from '../components/StrategyRevisionPanel.vue'
import TraderOverviewPanel from '../components/TraderOverviewPanel.vue'
import { api } from '../services/api'
import { notify } from '../utils/notify'
import { confirmAction } from '../utils/confirm'
import { chaseRejectionFallback } from '../utils/conditionPool'
import {
  calcSlippage,
  calcTradeRecordPnlAmount,
  formatPnlAmount,
  formatPnlPoints,
  formatRMultiple,
  getSymbolMultiplier,
} from '../utils/multipliers'
import { dailyTradePnl, getTradeRecordPnl, formatTradeDateTime, summarizeTradeFees, summarizeTradeFeesWithEstimate } from '../utils/tradeTime'
import {
  originRevisionKey, strategyLabel, strategyOverview, strategyRevisionKey, unassignedStrategy, versionTradeStats,
} from '../utils/traderStrategyVersions'
import type { LiveConditionOrder, LiveTradeRecord, OpenReviewChartPayload, PositionCloseProgress,
  ReviewSignalDetail, StrategyOriginFields, StrategyRevision, ExecutionClass, EvaluationStatus,
  ExecutionOrder, LiveManagedPosition } from '../types'

const trader = useLiveTraderStore()
const selectedInstance = computed(() => trader.instanceCatalog?.instances.find(r => r.instance.id === trader.selectedInstanceId))
const isPaper = computed(() => trader.tradingEnvironment === 'paper' || selectedInstance.value?.account.kind === 'paper')
const isSimNow = computed(() => trader.tradingEnvironment === 'simnow' || trader.health?.broker_id === '9999')
const executionLabel = computed(() => isSimNow.value ? 'SimNow ' : isPaper.value ? '模拟' : '实盘')
const feeSourceLabel = computed(() => isSimNow.value ? '模拟结算' : '柜台实收')
const feeEstimate = computed(() => summarizeTradeFeesWithEstimate(trader.history))
const strategyFees = computed(() => trader.strategyStatistics?.fee_reconciliation || {
  confirmed_count: 0, total_count: 0, commission_cents: null, net_pnl_cents: null,
})
const realizedNetComplete = computed(() =>
  feeEstimate.value.confirmed_count === feeEstimate.value.total_count)
const netPnlLabel = computed(() => {
  if (realizedNetComplete.value) return '累计净盈亏'
  return feeEstimate.value.estimated_count > 0 ? '累计净盈亏（含预估）' : '已对账净盈亏'
})

function feeMoney(cents?: number | null): string {
  return cents == null ? '—' : (cents / 100).toLocaleString('zh-CN', { style: 'currency', currency: 'CNY' })
}

function netMoney(cents?: number | null): string {
  return formatPnlAmount(cents == null ? null : cents / 100, { decimals: 2 })
}

function settlementStatus(record: LiveTradeRecord): string {
  const status = record.fee_reconciliation?.status
  if (status === 'confirmed') return feeSourceLabel.value
  if (status === 'missing_detail') return '缺结算明细'
  if (status === 'unmatched') return '待对账'
  return '待结算'
}

function settlementDay(record: LiveTradeRecord): string {
  return record.fee_reconciliation?.trading_day.replace(/^(\d{4})(\d{2})(\d{2})$/, '$1-$2-$3') || '—'
}
const closeStatusLabels: Record<PositionCloseProgress['status'], string> = {
  waiting_submit: '平仓任务已登记，等待报单',
  waiting_broker: '等待柜台就绪',
  waiting_quote: '等待有效合约行情',
  waiting_ack: '报单结果未知，已停止重复报单',
  working: '柜台已受理，尚未成交',
  waiting_cancel: '等待撤单确认',
  cancel_unconfirmed: '报单/撤单结果未知，已停止补报',
  waiting_fills: '等待成交明细核对',
  rejected: '柜台已拒绝，确认未成交；限频后重试',
  blocked: '平仓报单暂缓',
}
const closeRows = computed(() => trader.closeProgress)
const hasUnknownCloseOrder = computed(() => closeRows.value.some(
  row => ['waiting_ack', 'cancel_unconfirmed'].includes(row.status) && !!row.order_ref,
))
const closeTotals = computed(() => closeRows.value.reduce(
  (totals, row) => ({
    remaining: totals.remaining + row.remaining,
    reserved: totals.reserved + row.reserved,
    unreserved: totals.unreserved + row.unreserved,
  }),
  { remaining: 0, reserved: 0, unreserved: 0 },
))
const requestedPositionsClosed = computed(() => {
  const ids = trader.closeRequest?.positionIds
  if (!ids?.length) return false
  const closed = new Set(trader.managedPositions.filter(row => row.is_closed || row.volume === 0).map(row => row.id))
  return ids.every(id => closed.has(id) || trader.confirmedClosed.includes(id))
})
const closeAlertType = computed(() => {
  if (trader.closeRequest?.status === 'failed') return 'error'
  if (closeRows.value.some(row => ['blocked', 'waiting_ack', 'cancel_unconfirmed', 'rejected'].includes(row.status))) return 'warning'
  if (requestedPositionsClosed.value && !closeRows.value.length) return 'success'
  return 'info'
})

const closeStatusBadgeText = computed(() => {
  if (trader.closeRequest?.status === 'submitting') return '正在提交'
  if (trader.closeRequest?.status === 'failed') return '请求未确认'
  if (requestedPositionsClosed.value && !closeRows.value.length) return '已全部平仓'
  if (!closeRows.value.length && trader.closeRequest?.positionIds?.length === 0) return '无需平仓'
  if (closeRows.value.some(row => ['waiting_ack', 'cancel_unconfirmed'].includes(row.status))) return '报单结果未知'
  if (closeRows.value.some(row => row.status === 'rejected')) return '柜台拒单·未成交'
  if (closeRows.value.some(row => row.status === 'working')) return '柜台已受理·待成交'
  if (closeRows.value.some(row => row.status === 'blocked')) return '报单已暂缓'
  if (closeRows.value.length) return '执行平仓中'
  return '处理中'
})

function handleDismissCloseProgress() {
  trader.closeRequest = null
  trader.closeProgress = []
}

async function handleReconcileUnknownOrder(row: PositionCloseProgress) {
  if (!row.order_ref) return
  const confirmed = await confirmAction({
    title: '核验并解除幽灵委托',
    content: `系统将核对桥接持久化日志、最新柜台订单/成交和当前持仓。只有确认委托 #${row.order_ref} 未到柜台且未成交，才会解除防重复占用；未完成的平仓任务随后可能重新报单。`,
    positiveText: '核验并解除占用',
    type: 'warning',
  })
  if (confirmed) await trader.reconcileUnknownOrder(row.order_ref)
}

const currentStrategyOverviewItems = computed(() => {
  if (!trader.currentStrategy) return []
  const overview = strategyOverview(trader.currentStrategy, trader.config)
  if (!overview) return []
  return overview.split(' · ').map(s => s.trim()).filter(Boolean)
})

// 平仓流水分页与统计状态
const historyPage = ref(1)
const historyPageSize = ref(20)
const traderInitialized = ref(false)

// 活跃条件单池分页：一次只渲染一页卡片，避免数百条条件单同时挂载造成卡顿
const conditionPage = ref(1)
const conditionPageSize = ref(50)
const conditionPageCount = computed(() =>
  Math.max(1, Math.ceil(trader.conditionPool.length / conditionPageSize.value)))
const pagedConditionPool = computed(() => {
  const start = (conditionPage.value - 1) * conditionPageSize.value
  return trader.conditionPool.slice(start, start + conditionPageSize.value)
})
const conditionRange = computed(() => {
  const total = trader.conditionPool.length
  if (!total) return { start: 0, end: 0 }
  const start = (conditionPage.value - 1) * conditionPageSize.value + 1
  return { start, end: Math.min(total, start + conditionPageSize.value - 1) }
})
const contentBoxRef = ref<HTMLElement | null>(null)

function focusWaitingConfirmPage() {
  if (!trader.waitingConfirmConditions.length) return
  const waiting = new Set(trader.waitingConfirmConditions.map((row) => row.id))
  const index = trader.conditionPool.findIndex((row) => waiting.has(row.id))
  if (index >= 0) conditionPage.value = Math.floor(index / conditionPageSize.value) + 1
}

function onConditionPageChange(page: number) {
  conditionPage.value = page
  contentBoxRef.value?.scrollTo({ top: 0, behavior: 'smooth' })
}
const historyVersion = ref<string | null>(null)
const showRevisionHistory = ref(false)
const focusedRevision = ref<string>()

const activeRevisionKey = computed(() => {
  const definition = trader.currentStrategy
  return definition ? strategyRevisionKey(definition.strategy_id, definition.revision) : undefined
})
const revisionRows = computed(() => {
  const definition = trader.currentStrategy
  if (!definition || trader.strategyRevisions.some(row =>
    strategyRevisionKey(row.strategy_id, row.revision) === activeRevisionKey.value)) {
    return trader.strategyRevisions
  }
  const current: StrategyRevision = {
    strategy_id: definition.strategy_id, revision: definition.revision, definition,
    execution: trader.config, effective_at: null, first_condition_at: null,
    first_fill_at: null, previous: null, note: null,
  }
  return [...trader.strategyRevisions, current]
})
const revisionByKey = computed(() => new Map(revisionRows.value.map(row =>
  [strategyRevisionKey(row.strategy_id, row.revision), row])))
const revisionLabels = computed(() => {
  const counts = new Map<string, number>()
  const labels: Record<string, string> = { [unassignedStrategy]: '策略归属待核' }
  for (const row of revisionRows.value) {
    const label = strategyLabel(row.strategy_id, row.definition?.code_version)
    const index = (counts.get(label) || 0) + 1
    counts.set(label, index)
    labels[strategyRevisionKey(row.strategy_id, row.revision)] = `${label} / 配置 ${index}`
  }
  return labels
})
const conditionById = computed(() => new Map([...trader.detailConditions, ...trader.conditions].map(row => [row.id, row])))

function conditionRevision(row?: Pick<LiveConditionOrder, 'origin' | 'frozen'> & StrategyOriginFields) {
  const definition = row?.frozen?.definition
  return originRevisionKey(row) || originRevisionKey(row?.origin) ||
    (definition ? strategyRevisionKey(definition.strategy_id, definition.revision) : undefined)
}

function tradeRevision(row: StrategyOriginFields & { condition_order_id?: string }) {
  return originRevisionKey(row) || conditionRevision(conditionById.value.get(row.condition_order_id || '')) ||
    unassignedStrategy
}

const positionRevisions = computed(() => {
  const byContract = new Map<string, Map<string, number>>()
  let oldPositions = 0
  for (const row of trader.managedPositions) {
    if (row.is_closed || row.volume <= 0) continue
    const contract = row.instrument_id.toLowerCase() + ':' + (row.direction === 'up' ? 'buy' : 'sell')
    const batches = byContract.get(contract) || new Map<string, number>()
    const version = tradeRevision(row)
    batches.set(version, (batches.get(version) || 0) + row.volume)
    byContract.set(contract, batches)
    if (activeRevisionKey.value && version !== unassignedStrategy && version !== activeRevisionKey.value) oldPositions++
  }
  return { byContract, oldPositions }
})
const revisionStats = computed(() => versionTradeStats(trader.history, tradeRevision,
  new Set(trader.managedPositions.filter(row => !row.is_closed && row.volume > 0).map(row => row.condition_order_id || row.id))))
const revisionOptions = computed(() => Object.keys(revisionStats.value).map(key => ({
  value: key, label: revisionLabels.value[key] || '版本待核',
})))
const versionFilteredHistory = computed(() => {
  const selected = historyVersion.value
  return selected ? trader.filteredHistory.filter(row => tradeRevision(row) === selected) : trader.filteredHistory
})
const versionCalendarPnl = computed(() => historyVersion.value
  ? dailyTradePnl(trader.history.filter(row => tradeRevision(row) === historyVersion.value))
  : trader.dailyPnlMap)

function openRevisions(key?: string) {
  focusedRevision.value = key || activeRevisionKey.value
  showRevisionHistory.value = true
}

function openRevisionTrades(key: string) {
  clearHistoryFilters()
  historyVersion.value = key
  trader.setActiveTab('history')
  showRevisionHistory.value = false
}

function onFilterDateChange() {
  historyPage.value = 1
}

function clearHistoryFilters() {
  trader.filterDate = ''
  trader.filterReason = ''
  trader.filterEvaluation = ''
  trader.filterIncident = ''
  historyVersion.value = null
  historyPage.value = 1
}

function getExitReasonLabel(reason: string): string {
  const item = exitReasonOptions.find((o) => o.value === reason)
  return item?.label || reason
}

watch(() => trader.filterReason, () => {
  historyPage.value = 1
})

watch(() => trader.filterDate, () => {
  historyPage.value = 1
})

watch([() => trader.filterEvaluation, () => trader.filterIncident], () => {
  historyPage.value = 1
})

watch(() => trader.selectedInstanceId, () => {
  historyVersion.value = null
  showRevisionHistory.value = false
  historyPage.value = 1
  conditionPage.value = 1
})

watch(historyVersion, () => { historyPage.value = 1 })
watch([() => trader.viewMode === 'instance' && trader.activeTab === 'history'
  ? versionFilteredHistory.value.length : null, historyPageSize], ([total]) => {
  if (total == null) return
  const maxPage = Math.max(1, Math.ceil(total / historyPageSize.value))
  if (historyPage.value > maxPage) {
    historyPage.value = maxPage
  }
})

// 条件单池随行情实时增删，条目减少时把页码夹回最后一页
watch([() => trader.viewMode === 'instance' && trader.activeTab === 'conditions'
  ? trader.conditionPool.length : null, conditionPageSize], ([total]) => {
  if (total == null) return
  const maxPage = Math.max(1, Math.ceil(total / conditionPageSize.value))
  if (conditionPage.value > maxPage) {
    conditionPage.value = maxPage
  }
})

const historySlice = computed(() => {
  const start = (historyPage.value - 1) * historyPageSize.value
  return versionFilteredHistory.value.slice(start, start + historyPageSize.value)
})

const historyPageKey = computed(() => trader.viewMode === 'instance' && trader.activeTab === 'history' && !trader.suspended
  && trader.historyVersion && trader.historyVersion === trader.historyTarget
  ? JSON.stringify([trader.selectedInstanceId, trader.historyVersion, historySlice.value.map(r => r._index)]) : '')
watch(historyPageKey, key => { void trader.loadHistoryDetails(key ? historySlice.value : []) }, { immediate: true })
const paginatedHistory = computed(() => {
  if (!trader.historyVersion) return historySlice.value
  return historySlice.value.map(row => trader.detailRows[row.id]).filter(Boolean)
})

const filteredTotalPnl = computed(() => {
  return versionFilteredHistory.value.reduce((sum, rec) => sum + getTradeRecordPnl(rec), 0)
})
const filteredFees = computed(() => summarizeTradeFees(versionFilteredHistory.value))
watch(() => trader.activeTab, (tab) => {
  if (tab === 'orders' && traderInitialized.value) void trader.loadExecutionOrders(1)
  if (tab === 'conditions') focusWaitingConfirmPage()
})

function onHeaderMouseDown(e: MouseEvent) {
  if (!isTauri() || e.button !== 0) return
  const target = e.target as Element | null
  if (target?.closest('button, input, select, [role="button"], a, .n-base-selection, .n-radio-group')) return
  e.preventDefault()
  const win = getCurrentWindow()
  if (e.detail === 2) {
    void win.toggleMaximize()
  } else {
    void win.startDragging()
  }
}

const exitReasonOptions = [
  { label: '全部平仓原因', value: '' },
  { label: '✋ 主观手动平仓', value: 'manual' },
  { label: '📱 外部手动平仓', value: 'external_manual' },
  { label: '⚖ 柜台对齐核销', value: 'reconciled_broker' },
  { label: '🏖 周末前平仓', value: 'pre_weekend' },
  { label: '🎯 P3 首手 S1 止盈', value: 'p3_first_s1' },
  { label: '🎯 P3 首手 1R 止盈', value: 'p3_first_1r' },
  { label: '🎯 第一手 1.0R 止盈', value: 'target_1r' },
  { label: '📈 追踪移动止盈', value: 'trailing' },
  { label: '🔒 S1 锁盈保护退出', value: 's1_lock' },
  { label: '🛡️ 成本线保本出场', value: 'breakeven' },
  { label: '🛑 初始硬止损', value: 'stop' },
  { label: '🛡️ 软无跟随紧止损', value: 'no_follow_stop' },
  { label: '反向 K 线保护退出', value: 'ak_stop' },
  { label: '⚠️ 第5根无跟随离场', value: 'no_follow' },
  { label: '⏳ 60根Bar超时出场', value: 'time_exit' },
  { label: '🏁 原形态目标S1', value: 'target_s1' },
]

const executionClassOptions: Array<{ label: string; value: ExecutionClass }> = [
  { label: '正常执行', value: 'normal' },
  { label: '手动干预', value: 'manual_intervention' },
  { label: '基础设施事故', value: 'infrastructure_incident' },
  { label: '柜台核销', value: 'broker_reconciliation' },
  { label: '待复核', value: 'unreviewed' },
]
const evaluationOptions: Array<{ label: string; value: EvaluationStatus }> = [
  { label: '纳入策略评估', value: 'included' },
  { label: '排除策略评估', value: 'excluded' },
]
const evaluationFilterOptions = [
  { label: '全部评估状态', value: '' },
  ...evaluationOptions,
]
const incidentFilterOptions = computed(() => [
  { label: '全部事故', value: '' },
  ...trader.executionIncidents.map(incident => ({ label: incident.title, value: incident.id })),
])

function inferredExecutionClass(rec: LiveTradeRecord): ExecutionClass {
  if (rec.execution_assessment?.execution_class) return rec.execution_assessment.execution_class
  if (rec.id.startsWith('sync_broker:') || rec.exit_reason === 'reconciled_broker') return 'broker_reconciliation'
  if (rec.is_manual || rec.exit_reason === 'external_manual' || rec.exit_reason.startsWith('manual')) return 'manual_intervention'
  return 'normal'
}

function assessmentBadge(item?: { execution_assessment?: { execution_class: ExecutionClass; evaluation_status: EvaluationStatus } | null }) {
  const executionClass = item?.execution_assessment?.execution_class || 'normal'
  const row = executionClassOptions.find(option => option.value === executionClass)
  const type = executionClass === 'normal' ? 'success' : executionClass === 'unreviewed' ? 'warning' : 'error'
  return { text: row?.label || executionClass, type: type as 'success' | 'warning' | 'error' }
}

const CHINESE_FUTURES_NAMES: Record<string, string> = {
  pb: '沪铅',
  rb: '螺纹钢',
  cu: '沪铜',
  al: '沪铝',
  zn: '沪锌',
  ni: '沪镍',
  sn: '沪锡',
  au: '沪金',
  ag: '沪银',
  hc: '热轧卷板',
  ss: '不锈钢',
  i: '铁矿石',
  j: '焦炭',
  jm: '焦煤',
  jd: '鸡蛋',
  m: '豆粕',
  y: '豆油',
  p: '棕榈油',
  c: '玉米',
  cs: '淀粉',
  v: 'PVC',
  pp: '聚丙烯',
  l: '塑料',
  eg: '乙二醇',
  eb: '苯乙烯',
  sa: '纯碱',
  fg: '玻璃',
  ma: '甲醇',
  ta: 'PTA',
  sc: '原油',
  fu: '燃料油',
  lu: '低硫燃料油',
  bu: '沥青',
  sp: '纸浆',
  ru: '天然橡胶',
  nr: '20号胶',
  br: '丁二烯橡胶',
  ec: '集运指数欧线',
  si: '工业硅',
  lc: '碳酸锂',
  lh: '生猪',
  ap: '苹果',
  pk: '花生',
  cj: '红枣',
  cf: '棉花',
  sr: '白糖',
  oi: '菜籽油',
  rm: '菜籽粕',
  a: '豆一',
  b: '豆二',
  ao: '氧化铝',
  wr: '线材',
  pg: '液化石油气',
  ur: '尿素',
  sf: '硅铁',
  sm: '锰硅',
  sh: '烧碱',
  px: '对二甲苯',
  pf: '短纤',
  bc: '国际铜',
  ps: '多晶硅',
  if: '沪深300股指',
  ih: '上证50股指',
  ic: '中证500股指',
  im: '中证1000股指',
  ts: '2年期国债',
  tf: '5年期国债',
  t: '10年期国债',
  tl: '30年期国债',
}

function getInstrumentName(inst: string): string {
  const code = inst.toLowerCase()
  let prefix = ''
  for (const ch of code) {
    if (ch >= 'a' && ch <= 'z') prefix += ch
    else break
  }
  const name = CHINESE_FUTURES_NAMES[prefix]
  if (name) {
    return `${name} ${code.slice(prefix.length).toUpperCase()}`
  }
  return inst.toUpperCase()
}



// --- 主观平仓 Modal 状态 ---
const showManualCloseModal = ref(false)
const manualCloseTarget = ref<any>(null)
const manualCloseVolume = ref(1)
const manualCloseMaxVolume = ref(1)
const manualCloseReasonTag = ref('周末避险')
const manualCloseReasonTags = ['周末避险', '盘感止盈', '主观止损', '外部纠偏', '锁定利润', '其它']
const manualCloseNote = ref('')
const manualCloseSubmitting = ref(false)

function openManualCloseModal(pos: any) {
  manualCloseTarget.value = pos
  const maxVol = pos.managed?.volume || pos.position || 1
  manualCloseMaxVolume.value = maxVol
  manualCloseVolume.value = maxVol
  manualCloseReasonTag.value = '周末避险'
  manualCloseNote.value = ''
  showManualCloseModal.value = true
}

async function handleConfirmManualClose() {
  if (!manualCloseTarget.value) return
  manualCloseSubmitting.value = true
  try {
    const posId = manualCloseTarget.value.managed?.id || manualCloseTarget.value.instrument_id
    const fullNote = manualCloseNote.value.trim()
      ? `[${manualCloseReasonTag.value}] ${manualCloseNote.value.trim()}`
      : `[${manualCloseReasonTag.value}]`
    const registered = await trader.closePosition(posId, manualCloseVolume.value, 'manual', fullNote)
    if (registered) showManualCloseModal.value = false
  } finally {
    manualCloseSubmitting.value = false
  }
}

// --- 编辑流水说明 Modal 状态 ---
const showEditNoteModal = ref(false)
const editNoteTarget = ref<LiveTradeRecord | null>(null)
const editNoteReason = ref('manual')
const editNoteContent = ref('')
const editExecutionClass = ref<ExecutionClass>('normal')
const editEvaluationStatus = ref<EvaluationStatus>('included')
const editIncidentId = ref<string | null>(null)
const editAssessmentNote = ref('')
const editNoteSubmitting = ref(false)

function openEditNoteModal(rec: LiveTradeRecord) {
  editNoteTarget.value = rec
  editNoteReason.value = rec.exit_reason || 'manual'
  editNoteContent.value = rec.user_note || ''
  editExecutionClass.value = inferredExecutionClass(rec)
  editEvaluationStatus.value = rec.execution_assessment?.evaluation_status ||
    (inferredExecutionClass(rec) === 'normal' ? 'included' : 'excluded')
  editIncidentId.value = rec.execution_assessment?.incident_id || null
  editAssessmentNote.value = rec.execution_assessment?.note || ''
  showEditNoteModal.value = true
}

async function handleConfirmEditNote() {
  if (!editNoteTarget.value) return
  editNoteSubmitting.value = true
  try {
    if (editExecutionClass.value === 'infrastructure_incident' && !editIncidentId.value) {
      notify.error('基础设施事故必须选择事故记录')
      return
    }
    await trader.updateTradeRecord(editNoteTarget.value.id, editNoteContent.value, editNoteReason.value)
    await trader.updateExecutionAssessment(
      'trade', editNoteTarget.value.id, editExecutionClass.value, editEvaluationStatus.value,
      editExecutionClass.value === 'infrastructure_incident' ? editIncidentId.value || undefined : undefined,
      editAssessmentNote.value,
    )
    showEditNoteModal.value = false
  } finally {
    editNoteSubmitting.value = false
  }
}

const showIncidentModal = ref(false)
const showStrategyKpi = ref(false)
const secondaryFilterCount = computed(() =>
  (historyVersion.value ? 1 : 0) + (trader.filterEvaluation ? 1 : 0) + (trader.filterIncident ? 1 : 0),
)
function resetSecondaryFilters() {
  historyVersion.value = null
  trader.filterEvaluation = ''
  trader.filterIncident = ''
}

const historyAllCollapsed = ref(false)
const expandedHistoryIds = ref<Record<string, boolean>>({})
function isHistoryExpanded(id: string): boolean {
  return expandedHistoryIds.value[id] ?? !historyAllCollapsed.value
}
function toggleHistoryCard(id: string) {
  expandedHistoryIds.value = {
    ...expandedHistoryIds.value,
    [id]: !isHistoryExpanded(id),
  }
}
function toggleAllHistoryCards() {
  historyAllCollapsed.value = !historyAllCollapsed.value
  expandedHistoryIds.value = {}
}

const positionsAllCollapsed = ref(true)
const expandedPositionKeys = ref<Record<string, boolean>>({})
function positionCardKey(pos: { instrument_id: string; direction: string }): string {
  return `${pos.instrument_id}_${pos.direction}`
}
function isPositionExpanded(key: string): boolean {
  return expandedPositionKeys.value[key] ?? !positionsAllCollapsed.value
}
function togglePositionCard(key: string) {
  expandedPositionKeys.value = {
    ...expandedPositionKeys.value,
    [key]: !isPositionExpanded(key),
  }
}
function toggleAllPositionCards() {
  positionsAllCollapsed.value = !positionsAllCollapsed.value
  expandedPositionKeys.value = {}
}

function onCardHeadClick(event: MouseEvent, toggle: () => void) {
  const target = event.target as HTMLElement | null
  if (target?.closest('button, a, .signal-badge-btn, .pnl-tip-trigger, .rev-pill.is-clickable, input, select')) {
    return
  }
  toggle()
}

function akStatus(managed: LiveManagedPosition) {
  const status = trader.strategyComparison?.p3_ak?.[managed.id]
  if (status === 'late') return '5 分钟行情延迟，沿用现有保护价'
  if (status === 'protected') return '5 分钟 AK 保护中'
  if (status === 'waiting') return '保留原止损，等待首根反向 5 分钟 K'
  return ''
}

function positionPriceMetrics(managed: LiveManagedPosition) {
  const isLong = managed.direction === 'up'
  const stopDelta = isLong
    ? managed.current_stop_price - managed.fill_price
    : managed.fill_price - managed.current_stop_price
  const targetDelta = isLong
    ? managed.target_price - managed.fill_price
    : managed.fill_price - managed.target_price
  const targetRr = managed.risk > 0 ? targetDelta / managed.risk : null
  const fmtSignedPts = (v: number) => `${v >= 0 ? '+' : ''}${Number(v.toFixed(1))} 点`
  return {
    stopDelta,
    stopDeltaText: fmtSignedPts(stopDelta),
    targetDelta,
    targetDeltaText: fmtSignedPts(targetDelta),
    targetRrText: targetRr != null && Number.isFinite(targetRr) ? `RR ${targetRr.toFixed(2)}` : null,
  }
}
const incidentTitle = ref('SimNow 服务异常')
const incidentStartedAt = ref('')
const incidentEndedAt = ref('')
const incidentNote = ref('')
const incidentSubmitting = ref(false)
const incidentOrderCandidates = ref<ExecutionOrder[]>([])
const incidentPositionCandidates = ref<LiveManagedPosition[]>([])
const incidentTradeCandidates = ref<LiveTradeRecord[]>([])
const selectedIncidentOrderRefs = ref<string[]>([])
const selectedIncidentPositionIds = ref<string[]>([])
const selectedIncidentTradeIds = ref<string[]>([])

function parseLifecycleTime(value?: string | null): number | null {
  if (!value) return null
  const normalized = /^\d{8} \d{2}:\d{2}:\d{2}$/.test(value)
    ? `${value.slice(0, 4)}-${value.slice(4, 6)}-${value.slice(6, 8)}T${value.slice(9)}`
    : value.replace(' ', 'T')
  const millis = Date.parse(normalized)
  return Number.isFinite(millis) ? Math.floor(millis / 1000) : null
}

function incidentWindow(): { start: number; end: number } | null {
  const start = Math.floor(Date.parse(incidentStartedAt.value) / 1000)
  const end = Math.floor(Date.parse(incidentEndedAt.value) / 1000)
  if (!Number.isFinite(start) || !Number.isFinite(end) || start > end) return null
  return { start, end }
}

async function loadIncidentOrderCandidates() {
  if (!trader.instancesSupported) return []
  const rows: ExecutionOrder[] = []
  for (let page = 1; page <= 100; page++) {
    const result = await api.traderInstanceRequest<{ items: ExecutionOrder[]; total: number }>(
      'orders', trader.selectedInstanceId, { page, page_size: 100 },
    )
    rows.push(...result.items)
    if (rows.length >= result.total || result.items.length === 0) break
  }
  return rows
}

async function previewIncidentTargets() {
  const window = incidentWindow()
  if (!window) {
    notify.error('请填写有效的事故开始和结束时间')
    return
  }
  incidentSubmitting.value = true
  try {
    incidentOrderCandidates.value = await loadIncidentOrderCandidates()
    selectedIncidentOrderRefs.value = incidentOrderCandidates.value
      .filter(order => order.action_at >= window.start && order.action_at <= window.end && !order.execution_assessment?.incident_id)
      .map(order => order.request.order_ref)
    incidentPositionCandidates.value = trader.managedPositions
      .filter(position => !position.is_closed && position.volume > 0 &&
        (parseLifecycleTime(position.open_ts) ?? Number.MAX_SAFE_INTEGER) <= window.end &&
        !position.execution_assessment?.incident_id)
    selectedIncidentPositionIds.value = incidentPositionCandidates.value.map(position => position.id)
    incidentTradeCandidates.value = trader.history
      .filter(trade => (parseLifecycleTime(trade.open_ts) ?? Number.MAX_SAFE_INTEGER) <= window.end &&
        (parseLifecycleTime(trade.exit_ts) ?? Number.MIN_SAFE_INTEGER) >= window.start &&
        !trade.execution_assessment?.incident_id)
    selectedIncidentTradeIds.value = incidentTradeCandidates.value.map(trade => trade.id)
  } finally {
    incidentSubmitting.value = false
  }
}

function toggleTarget(list: string[], value: string, checked: boolean) {
  const index = list.indexOf(value)
  if (checked && index < 0) list.push(value)
  if (!checked && index >= 0) list.splice(index, 1)
}

async function submitExecutionIncident() {
  const window = incidentWindow()
  if (!window || !incidentTitle.value.trim()) {
    notify.error('请填写事故标题和有效时间范围')
    return
  }
  incidentSubmitting.value = true
  try {
    await trader.createExecutionIncident({
      title: incidentTitle.value.trim(), started_at: window.start, ended_at: window.end,
      note: incidentNote.value.trim() || undefined,
      order_refs: [...selectedIncidentOrderRefs.value],
      position_ids: [...selectedIncidentPositionIds.value],
      trade_ids: [...selectedIncidentTradeIds.value],
    })
    showIncidentModal.value = false
  } finally {
    incidentSubmitting.value = false
  }
}

const showAssessmentModal = ref(false)
const assessmentTarget = ref<{ kind: 'order' | 'position' | 'trade'; id: string; label: string } | null>(null)
const targetExecutionClass = ref<ExecutionClass>('normal')
const targetEvaluationStatus = ref<EvaluationStatus>('included')
const targetIncidentId = ref<string | null>(null)
const targetAssessmentNote = ref('')
const assessmentSubmitting = ref(false)

function openAssessmentModal(
  kind: 'order' | 'position' | 'trade',
  item: { execution_assessment?: import('../types').ExecutionAssessment | null; is_manual?: boolean | null },
  id: string,
  label: string,
) {
  assessmentTarget.value = { kind, id, label }
  targetExecutionClass.value = item.execution_assessment?.execution_class ||
    (item.is_manual ? 'manual_intervention' : 'normal')
  targetEvaluationStatus.value = item.execution_assessment?.evaluation_status ||
    (targetExecutionClass.value === 'normal' ? 'included' : 'excluded')
  targetIncidentId.value = item.execution_assessment?.incident_id || null
  targetAssessmentNote.value = item.execution_assessment?.note || ''
  showAssessmentModal.value = true
}

async function submitTargetAssessment() {
  if (!assessmentTarget.value) return
  if (targetExecutionClass.value === 'infrastructure_incident' && !targetIncidentId.value) {
    notify.error('基础设施事故必须选择事故记录')
    return
  }
  assessmentSubmitting.value = true
  try {
    await trader.updateExecutionAssessment(
      assessmentTarget.value.kind, assessmentTarget.value.id,
      targetExecutionClass.value, targetEvaluationStatus.value,
      targetExecutionClass.value === 'infrastructure_incident' ? targetIncidentId.value || undefined : undefined,
      targetAssessmentNote.value,
    )
    showAssessmentModal.value = false
  } finally {
    assessmentSubmitting.value = false
  }
}

// A desktop close hides the WebView. Vue unmount is only one of the ways
// a window can give up its subscription. Serialize IPC updates per window.
let scopeQueue = Promise.resolve()
let disposed = false
let offFocus: (() => void) | undefined
let offClose: (() => void) | undefined
function updateScope(instances: string[], overview: string[]) {
  if (!isTauri()) return
  scopeQueue = scopeQueue.then(() => api.setTraderScope(instances, overview))
    .catch(() => { if (!disposed) trader.recoverTrader() })
}
function setSuspended(value: boolean) {
  if (disposed || trader.suspended === value) return
  trader.suspended = value
  if (!value && traderInitialized.value) {
    trader.recoverTrader()
    void trader.loadInstances()
  }
}
function onVisibility() { setSuspended(document.hidden) }
watch(() => JSON.stringify([traderInitialized.value, trader.suspended, trader.viewMode,
  trader.selectedInstanceId, trader.overviewSelectedIds]), () => {
  if (disposed || !traderInitialized.value) return
  updateScope(!trader.suspended && trader.viewMode === 'instance' ? [trader.selectedInstanceId] : [],
    !trader.suspended && trader.viewMode === 'overview' ? [...trader.overviewSelectedIds] : [])
})

onMounted(async () => {
  trader.suspended = document.hidden
  document.addEventListener('visibilitychange', onVisibility)
  if (isTauri()) {
    const win = getCurrentWindow()
    void win.onFocusChanged(({ payload }) => { if (payload) setSuspended(false) })
      .then(off => { if (disposed) off(); else offFocus = off })
    void win.listen('trader-window-hidden', () => setSuspended(true))
      .then(off => { if (disposed) off(); else offClose = off })
  }
  window.addEventListener('open-live-trader-window', onPopoutCustomEvent)
  const queryInstanceId = typeof route.query.instance_id === 'string' && route.query.instance_id.trim()
    ? route.query.instance_id.trim()
    : null
  if (queryInstanceId) {
    trader.viewStatePinnedToWindow = true
    trader.viewMode = 'instance'
    trader.selectedInstanceId = queryInstanceId
  } else {
    trader.restoreViewState()
  }
  await trader.startRealtime()
  if (disposed) return
  await trader.loadAll()
  if (disposed) return
  if (queryInstanceId) {
    await trader.selectInstance(queryInstanceId)
  }
  traderInitialized.value = true
  if (trader.viewMode === 'instance' && trader.activeTab === 'orders') void trader.loadExecutionOrders(1)
})

onBeforeUnmount(() => {
  window.removeEventListener('open-live-trader-window', onPopoutCustomEvent)
  disposed = true
  document.removeEventListener('visibilitychange', onVisibility)
  offFocus?.(); offClose?.()
  updateScope([], [])
  trader.stopRealtime()
})

function fmtPrice(v: number | null | undefined): string {
  if (v == null || Number.isNaN(v)) return '—'
  return Number.isInteger(v) ? v.toFixed(0) : v.toFixed(1)
}

function formatAccountUpdateTime(sec?: number | null): string {
  if (!sec) return '等待同步'
  const d = new Date(sec * 1000)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}

function dirLabel(direction: string): string {
  return direction === 'up' || direction === 'buy' ? '做多' : '做空'
}

function conditionLabel(state: string): string {
  const map: Record<string, string> = {
    pending: '等待突破',
    waiting_confirm: '等待确认开仓',
    triggered: '已触发，尚未提交',
    unknown: '提交结果待核实',
    working: '委托中，尚未成交',
    part_filled: '部分成交',
    closing: '自动平仓处理中',
    filled: '已成交',
    rejected: '已拒绝开仓',
    filtered: '已过滤，不开仓',
    canceled: '已取消后续开仓',
    closed: '已平仓',
    expired: '已过期',
    invalidated: '已失效',
  }
  const key = (state || '').toLowerCase()
  return map[key] || ({
    Pending: '等待突破', WaitingConfirm: '等待确认开仓', Triggered: '已触发，尚未提交',
    Unknown: '提交结果待核实', Working: '委托中，尚未成交', PartFilled: '部分成交',
    Closing: '自动平仓处理中', Filled: '已成交', Rejected: '已拒绝开仓',
    Canceled: '已取消后续开仓', Closed: '已平仓', Expired: '已过期', Invalidated: '已失效'
  } as Record<string, string>)[state] || state
}

function formatOrderActionTime(ts?: number | null): string {
  if (!ts) return ''
  const ms = ts > 1e11 ? ts : ts * 1000
  const d = new Date(ms)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}

function formatOffset(offset?: string): string {
  if (!offset) return ''
  switch (offset) {
    case 'open':
      return '开仓'
    case 'close':
      return '平仓'
    case 'close_today':
      return '平今'
    case 'close_yesterday':
      return '平昨'
    case 'auto':
      return '平仓'
    default:
      return ''
  }
}

function orderLabel(phase: string): string {
  return ({ Unknown: '等待柜台确认', Working: '柜台委托中', CancelPending: '等待撤单确认',
    Terminal: '委托已结束', Rejected: '提交失败' } as Record<string, string>)[phase] || phase
}

interface StrategyNoteMeta {
  category: string
  text: string
  tooltip: string
}

const STRATEGY_NOTE_MAP: Record<string, StrategyNoteMeta> = {
  zero_volume_at_price: { category: '金额风控', text: '拟报价格下允许手数为零', tooltip: '按当前拟报价格复核后没有可批准的开仓手数，本次信号终止。' },
  v3_score_below_min: { category: 'V3 评分筛选', text: 'V3-Clean 综合评分未达门槛', tooltip: '该信号按 score_v3 计算的 V3-Clean 综合评分低于 P4 设定的准入下限。' },
  energy_low_er: { category: '能化高顺', text: '板块 ER23 偏低', tooltip: '首次触价时，能化八品种最近 23 根 15 分钟线的路径效率低于 0.226527（显示值取整）。' },
  energy_not_aligned: { category: '能化高顺', text: '同行逆向或持平', tooltip: '剔除自身后的七品种累计等权收益须与交易方向一致。' },
  energy_unavailable: { category: '能化高顺', text: '缺少有效板块快照', tooltip: '首次触价前快照缺失、过期或数据不完整。本次跳过，不事后补开。' },
  v3_clean_unavailable: { category: 'V3 评分筛选', text: 'V3-Clean 评分数据不可用', tooltip: '预警产生时未能取得完整的 V3-Clean 特征或分值，P4 保守跳过该信号。' },
  s1_wick_at_least_half: { category: '入场筛选', text: 'S1 目标侧影线达到 50%', tooltip: '按拟报限价判断执行目标为 S1。做多看上影线，做空看下影线，影线占 S1 K 线振幅至少 50% 时拦截开仓。' },
  contract_rollover: { category: '换月保护', text: '主力合约已切换，撤销待开仓单', tooltip: '待开仓信号绑定的实际合约与当前主力合约不同，撤销剩余开仓意图。' },
  delivery_month: { category: '合约过滤', text: '避开交割月及过期合约', tooltip: 'P3 主动限制交割月及已过期月份合约开仓。' },
  outside_trading_session: { category: '会话保护', text: '等待实际合约交易会话', tooltip: '当前不在实际合约的连续交易会话，等待新鲜盘口。' },
  unfilled: chaseRejectionFallback,
  blocked_symbol_slot: {
    category: '品种风控',
    text: '同品种持仓或条件单槽位已占用',
    tooltip: '【品种槽位互斥】当前品种已有活跃条件单、在手持仓或尚未完成结算的委托，为防同一品种过度暴露风险，系统限制单品种并发入场。',
  },
  score_below_min: {
    category: '准入过滤',
    text: '信号评分低于入场门槛',
    tooltip: '【评分门槛过滤】预警形态的质量综合评分低于策略设定的入场门槛，不予开仓。',
  },
  risk_ticks_below_min: {
    category: '入场筛选',
    text: '止损保护距离过窄(<10 tick)',
    tooltip: '【入场空间筛选】当前信号计算出的止损保护距离小于最小保护阈值（10 tick），极易被盘口随机噪音频繁扫损，系统主动过滤该信号以减少磨损。',
  },
  filtered_net_rr_plan: {
    category: '盈亏比筛选',
    text: '计划净盈亏比不足',
    tooltip: '【计划盈亏比不足】扣除双边手续费与预估滑点摩擦后，计划净盈亏比低于门槛要求，期望收益不足以覆盖风险。',
  },
  filtered_net_rr_fill: {
    category: '盈亏比筛选',
    text: '实际对价净盈亏比不足',
    tooltip: '【对价盈亏比不足】结合盘口当前真实可成交对手价计算，扣除摩擦后的净空间不足，性价比过低，系统拒绝开仓。',
  },
  filtered_actual_risk: {
    category: '风控拦截',
    text: '盘口真实止损空间过窄(<10 tick)',
    tooltip: '【真实风险不足】以当前盘口对手价入场计算，到止损线的真实空间小于10 tick，不满足安全防守要求。',
  },
  invalid_target: {
    category: '风控拦截',
    text: '目标止盈位已无效或已被越过',
    tooltip: '【目标位失效】入场对价已超出或贴近目标止盈点位，丧失盈利空间，系统拒绝开仓。',
  },
  invalidated: {
    category: '形态失效',
    text: '入场前价格已越过止损线(失效)',
    tooltip: '【极速反向失效】在触及突破入场价前，行情已先反向击穿止损保护线，形态完全破坏，系统作废该条件单。',
  },
  unavailable_quote: {
    category: '行情异常',
    text: '盘口行情缺失或无效',
    tooltip: '【盘口不可用】当前合约盘口买卖价无效、出现倒挂或超出涨跌停板，为保障交易安全暂停报单。',
  },
  broker_rejected: {
    category: '柜台拒单',
    text: '期货公司柜台拒绝报单',
    tooltip: '【柜台拒单】向柜台提交委托后被柜台拒绝，请检查资金、交易权限或合约是否处于非交易时间。',
  },
  insufficient_margin: {
    category: '资金风控',
    text: '可用资金不足',
    tooltip: '【资金风控拦截】当前账户可用资金低于该合约开仓1手所需保证金与安全缓冲金，放弃报单以保障账户免于透支风险。',
  },
  filtered_holiday_window: {
    category: '假期避险',
    text: '临近长假休市窗口',
    tooltip: '【长假避险】长假休市前限制新开仓，防范长假期间外盘剧烈异动风险。',
  },
  filtered_weekend_window: {
    category: '周末避险',
    text: '临近周末休市窗口',
    tooltip: '【周末避险】周五夜盘收盘前限制新开仓，规避周末宏观事件跳空风险。',
  },
  calendar_uncovered: {
    category: '日历缺失',
    text: '交易日历未覆盖',
    tooltip: '【交易日历缺失】当前时间未在系统配置的交易日历范围内，暂停报单。',
  },
  target_cost_above10: {
    category: '成本筛选',
    text: '交易摩擦成本占比过高',
    tooltip: '【摩擦成本过高】该合约预估手续费与滑点成本占总毛利空间的比例偏高，系统主动放弃。',
  },
}

function formatWaitBars(barsWaited?: number | null, maxWaitBars?: number | null): string {
  const waited = barsWaited ?? 0
  if (maxWaitBars == null || maxWaitBars >= 999999 || maxWaitBars <= 0) {
    return `已等待 ${waited} 根K线 (不限)`
  }
  return `已等待 ${waited} / ${maxWaitBars} 根K线`
}

function isWarningNote(note?: string | null): boolean {
  if (!note) return false
  const trimmed = note.trim()
  if (STRATEGY_NOTE_MAP[trimmed]) return true
  return /筛选|暂缓|小于|滑点|资金不足|风控|拦截|过滤|超入场|不可用|熔断|已越过止损|拒单|拒绝/i.test(note)
}

function getNoteCategory(note?: string | null): string {
  if (!note) return '说明'
  const trimmed = note.trim()
  if (STRATEGY_NOTE_MAP[trimmed]) {
    return STRATEGY_NOTE_MAP[trimmed].category
  }
  if (/入场筛选|小于.*tick/i.test(note)) return '入场筛选'
  if (/资金不足|资金/i.test(note)) return '资金风控'
  if (/滑点/i.test(note)) return '滑点保护'
  if (/平仓|退出/i.test(note)) return '平仓说明'
  if (/超时|过期/i.test(note)) return '状态提醒'
  if (/越过止损|拦截|风控/i.test(note)) return '风控拦截'
  if (/柜台|拒单/i.test(note)) return '柜台拒单'
  return '说明'
}

function formatNoteText(note?: string | null): string {
  if (!note) return ''
  const trimmed = note.trim()
  if (STRATEGY_NOTE_MAP[trimmed]) {
    return STRATEGY_NOTE_MAP[trimmed].text
  }
  return note.replace(/^(说明[:：]|入场筛选[:：])\s*/, '').trim()
}

function isConditionClosing(state?: string | null): boolean {
  if (!state) return false
  const s = state.toLowerCase()
  return s === 'closing' || s === 'closed'
}

function isConditionRejected(state?: string | null): boolean {
  if (!state) return false
  return state.toLowerCase() === 'rejected'
}

function getNoteTooltip(note?: string | null): string {
  if (!note) return ''
  const trimmed = note.trim()

  if (STRATEGY_NOTE_MAP[trimmed]) {
    return STRATEGY_NOTE_MAP[trimmed].tooltip
  }

  // 1. 退出任务已锁定: [reason]
  if (/退出任务已锁定/i.test(trimmed)) {
    const reasonMatch = trimmed.match(/退出任务已锁定[:：]\s*(\w+)/i)
    const reason = reasonMatch ? reasonMatch[1].toLowerCase() : ''

    const reasonMap: Record<string, string> = {
      market_gap: '【行情事件缺口风控】行情源事件缓存或本实例消费队列发生丢失，无法确认缺失期间是否触及止损。系统停止受影响任务的后续开仓，并锁定风险退出；待有效行情和柜台状态就绪后执行撤单、平仓。此提示不表示价格发生跳空，行情恢复也不会解除已锁定任务。',
      stop: '【触及硬止损】盘中价格击穿建仓时设定的初始止损保护线，按纪律坚决全平止损，严格控制单笔最大风险。',
      target_1r: '【+1.0R第1止盈位】浮盈达到1倍初始风险目标。若是1手则全平落袋；若是多手则平第1手止盈，并将剩余持仓止损线自动移至开仓成本线保本。',
      breakeven: '【成本保护离场】首手成交后，余仓触及成本保护线，系统发起平仓；实际盈亏按成交价格和费用计算。',
      trailing: '【追踪移动止盈】浮盈大幅扩大后，动态保护线随最高点持续跟进；当价格自高位回撤触及移动止损线时平仓，锁住大部分趋势波段利润。',
      s1_lock: '【S1 锁盈保护离场】持仓触及结构目标后未立即全平，按比例锁定部分浮盈；随后行情回撤触及锁盈线时全平兑现。',
      target_s1: '【结构阻力位止盈】行情冲刺触及前高/前低或战略结构位 S1，完成既定目标，全平获利了结。',
      no_follow_stop: '【软无跟随紧止损】开仓满5根15m K线最大浮盈不足0.5R后，已将止损收紧至-0.60R；行情触及该收紧止损线，控损离场。',
      ak_stop: '【反向 K 线保护退出】价格触及反向 K 线保护价后全平。P3 V6 采用开盘快速到 S1 后的 5 分钟 AK，P4 V3 采用 +1R 前的 15 分钟 AK。',
      no_follow: '【动能衰竭离场】开仓后持有满5根K线但最大浮盈依然小于0.5R，显示突破缺乏跟进动能、走势停滞，主动平仓微利或微损离场，释放资金槽位。',
      time_exit: '【时间窗口离场】持仓达到策略设定的时间周期上限（60根K线），强制退出，防范陷入无序震荡。',
      pre_close: '【日盘收盘避险】临近日盘收盘，主动平仓离场，规避休市期间外部市场异动带来的跳空风险。',
      pre_weekend: '【周末休市避险】周五夜盘收盘前主动清仓，规避周末长休市期间宏观消息面引发的周一大幅跳空风险。',
      pre_holiday: '【长假避险平仓】节假日前主动清仓，彻底防范长假期间外盘剧烈波动风险。',
    }

    if (reason && reasonMap[reason]) {
      return reasonMap[reason]
    }
    return `【平仓任务锁定】系统检测到持仓触发退出条件（${reason || '策略触发'}），已切断加仓通道并原子锁定平仓任务，正在向柜台提交平仓委托。`
  }

  // 2. 入场与风控筛选说明
  if (/止损距离.*小于.*tick/i.test(trimmed)) {
    return '【入场空间筛选】当前信号计算出的止损保护距离小于策略设定的最小保护阈值（如10 tick）。过窄的止损极易被盘口随机噪音频繁扫损，盈亏比与胜率性价比低，系统主动过滤该开仓信号以减少磨损。'
  }
  if (/资金不足/i.test(trimmed)) {
    return '【资金风控拦截】当前账户可用资金低于该合约开仓1手所需保证金与安全缓冲金，暂缓报单以保障账户免于透支与强平风险。'
  }
  if (/超入场滑点限制/i.test(trimmed)) {
    return '当前盘口超出追价范围，暂缓报单，条件单继续等待符合限价的行情。'
  }
  if (/越过止损/i.test(trimmed)) {
    return '【极速反向拦截】条件单触发瞬间盘口剧烈跳空，价格在发出报单前已跌破/涨破止损保护线，紧急终止本次入场，避免开仓即深套。'
  }
  if (/仅监控/i.test(trimmed)) {
    return '【监控模式】当前策略处于仅监控模式（MonitorOnly），仅记录信号触发与行情轨迹，不向柜台发送真实交易委托。'
  }
  if (/已确认.*等待有效盘口/i.test(trimmed)) {
    return '【等待盘口挂单】开仓已获得确认，系统正在等待买卖盘口出现符合滑点和深度要求的有效对价时自动报单。'
  }
  if (/已取消后续开仓/i.test(trimmed)) {
    return '【取消开仓确认】已向柜台撤销未成交的开仓报单，正在等待柜台回报完成状态结算。'
  }
  if (/撤单未确认/i.test(trimmed)) {
    return '【撤单防并发保护】撤单请求已发给柜台但尚未收到确认回报，为防重复开仓引发敞口超额，系统暂时锁定该品种槽位。'
  }
  if (/提交结果未知/i.test(trimmed)) {
    return '【提交异常核实】向柜台报单后返回异常或超时，禁止盲目重报以避免双倍持仓，系统正在核实委托状态。'
  }

  return trimmed
}

function formatCondTs(ts?: string | null): string {
  if (!ts) return ''
  const match = ts.match(/^\d{4}-(\d{2}-\d{2}\s+\d{2}:\d{2}(?::\d{2})?)/)
  if (match) return match[1]
  return ts
}

function conditionBadgeType(state?: string | null): 'default' | 'primary' | 'info' | 'success' | 'warning' | 'error' {
  const s = (state || '').toLowerCase()
  switch (s) {
    case 'waiting_confirm':
    case 'waitingconfirm':
      return 'warning'
    case 'triggered':
      return 'info'
    case 'working':
    case 'part_filled':
      return 'primary'
    case 'filled':
      return 'success'
    case 'closing':
      return 'warning'
    case 'rejected':
      return 'error'
    case 'filtered':
      return 'warning'
    default:
      return 'default'
  }
}

function exitReasonBadge(reason: string) {
  switch (reason) {
    case 'p3_first_1r':
      return { text: '🎯 P3 首手 1R', type: 'success' as const, tip: '近目标修正：首手以初始风险 1R 为止盈目标，成交后余仓进入保本与追踪管理；实际盈亏受成交价和费用影响' }
    case 'p3_first_s1':
      return { text: '🎯 P3 首手 S1', type: 'success' as const, tip: '首手在结构 S1 成交，余仓转入保本与追踪管理' }
    case 'contract_expiry':
      return { text: '合约到期窗口退出', type: 'warning' as const, tip: 'P3 在交割月前最后交易会话收盘前退出' }
    case 'pre_calendar_end':
      return { text: '日历覆盖到期退出', type: 'warning' as const, tip: '交易日历即将到期，停止开仓并发起平仓' }
    case 'risk_budget':
      return { text: '金额风控退出', type: 'warning' as const, tip: '成交后风险复核超额或异常，锁定风险退出' }
    case 'target_1r':
      return { text: '🎯 1.0R 锁定保本', type: 'success' as const, tip: '浮盈触及 1.0R，第一手平仓保本' }
    case 'trailing':
      return { text: '📈 追踪止盈', type: 'success' as const, tip: '回撤触及追踪止损线；当前规则为1.6R起按最高浮盈回撤0.8R连续追踪' }
    case 'breakeven':
      return { text: '🛡️ 成本线保护出场', type: 'info' as const, tip: '余仓触及成本保护线后平仓，实际盈亏按成交价格及费用计算' }
    case 's1_lock':
      return { text: '🔒 S1 锁盈退出', type: 'success' as const, tip: '到达 S1 目标后按 0.7T 锁定利润，回撤触及锁盈线全平兑现' }
    case 'stop':
      return { text: '🛑 触及初始止损', type: 'error' as const, tip: '触及 -1.0R 初始硬止损点' }
    case 'no_follow_stop':
      return { text: '🛡️ 软无跟随止损', type: 'warning' as const, tip: '第5根K线浮盈不足0.5R后已收紧止损至-0.60R，触发控损平仓' }
    case 'ak_stop':
      return { text: '反向 K 线保护退出', type: 'warning' as const, tip: '触及反向 K 线保护价后全平，P3 V6 采用 5 分钟线，P4 V3 采用 15 分钟线' }
    case 'no_follow':
      return { text: '⚠️ 无跟随出场', type: 'warning' as const, tip: '入场第 5 根 K 线浮盈不足 0.5R 提前离场' }
    case 'time_exit':
      return { text: '⏳ 60根Bar超时', type: 'warning' as const, tip: '持仓达 60 根 K 线自动清仓' }
    case 'target_s1':
      return { text: '🏁 触及原形态目标', type: 'success' as const, tip: '触及前高/前低 S1 阻力支撑位' }
    case 'manual':
      return { text: '✋ 主观手动平仓', type: 'warning' as const, tip: '交易员在终端手动操作平仓' }
    case 'external_manual':
      return { text: '📱 外部手动平仓', type: 'warning' as const, tip: '在手机等外部交易终端手动平仓' }
    case 'reconciled_broker':
      return { text: '⚖ 柜台对齐核销', type: 'info' as const, tip: '根据柜台实际持仓完成对齐核销' }
    case 'pre_weekend':
      return { text: '🏖 周末前平仓', type: 'warning' as const, tip: '周五夜盘收盘前自动清仓规避周末跳空风险' }
    default:
      return { text: reason || '平仓了结', type: 'default' as const, tip: '' }
  }
}



const router = useRouter()
const route = useRoute()

function handleOpenInstanceWindow(instanceId?: string, name?: string) {
  const targetId = instanceId || trader.selectedInstanceId
  const targetName = name || selectedInstance.value?.instance.name || targetId
  void openLiveTraderWindow(targetId, targetName)
}

function onPopoutCustomEvent(e: Event) {
  const detail = (e as CustomEvent).detail
  if (detail?.instanceId) {
    handleOpenInstanceWindow(detail.instanceId, detail.name)
  }
}

watch(() => route.query.instance_id, async (newId) => {
  if (typeof newId === 'string' && newId.trim() && newId.trim() !== trader.selectedInstanceId) {
    await trader.selectInstance(newId.trim())
  }
})

watch([selectedInstance, () => trader.currentStrategy], ([inst, strategy]) => {
  if (isTauri()) {
    void getCurrentWindow().setTitle(traderWindowTitle(strategy?.strategy_id || inst?.strategy.strategy_id, inst?.instance.name))
  }
}, { immediate: true })

/**
 * 活跃信号（当前在手持仓 / 活跃条件单）：
 * 在主窗口（main）中打开对应合约的实时 K 线图，呈现当前真实活跃盘口、K线与运行中的形态，不走历史复盘逻辑
 */
async function openActiveChart(symbol?: string | null) {
  const sym = symbol || 'FG0'
  if (!isTauri()) {
    void router.push({
      name: 'chart',
      params: { symbol: sym },
      query: { tf: '15m' },
    })
    return
  }
  try {
    await emit('open-active-chart', { symbol: sym, timeframe: '15m' })
    const main = await WebviewWindow.getByLabel('main')
    if (main != null) {
      await main.show()
      await main.unminimize()
      await main.setFocus()
    }
    notify.success(`已在主窗口打开 [${sym}] 实时活跃行情图表`)
  } catch (e: any) {
    notify.error(`打开主窗口图表失败: ${e?.message || e}`)
  }
}

/**
 * 历史平仓流水信号：
 * 在专门的独立历史复盘图表窗口（history-chart 单例）中打开，不污染主窗口，也不会每次重复新建
 */
async function openHistoryChart(symbol?: string | null, eventId?: number | null) {
  if (!eventId) return
  const sym = symbol || 'FG0'
  if (!isTauri()) {
    void router.push({
      name: 'chart',
      params: { symbol: sym },
      query: { review: String(eventId) },
    })
    return
  }
  try {
    const existing = await WebviewWindow.getByLabel('history-chart')
    if (existing != null) {
      await existing.show()
      await existing.unminimize()
      await existing.setFocus()
      await emit('open-history-chart', { symbol: sym, eventId })
      notify.success(`已在历史复盘窗口定位 [${sym}] Event #${eventId}`)
      return
    }

    const webview = new WebviewWindow('history-chart', {
      url: `/#/chart/${encodeURIComponent(sym)}?review=${encodeURIComponent(eventId)}`,
      title: `历史复盘图表 · ${sym}`,
      width: 1280,
      height: 820,
      minWidth: 960,
      minHeight: 640,
      resizable: true,
      decorations: false,
      dragDropEnabled: false,
      visible: false,
    })
    await webview.once('tauri://created', async () => {
      await webview.show()
      await webview.setFocus()
    })
    notify.success(`已新建历史复盘窗口定位 [${sym}] Event #${eventId}`)
  } catch (e: any) {
    console.warn('打开历史复盘独立窗口失败:', e)
    notify.error(`打开历史复盘窗口失败: ${e?.message || e}`)
  }
}

function getSlippageInfo(fillPrice: number, plannedPrice?: number | null, direction: string = 'up', instrumentId: string = '') {
  if (plannedPrice == null || plannedPrice <= 0 || fillPrice <= 0) return null
  return calcSlippage(fillPrice, plannedPrice, direction, instrumentId)
}

async function handleOverviewJumpInstance(instanceId: string) {
  trader.setActiveTab('positions')
  await trader.selectInstance(instanceId)
}
</script>

<template>
  <div class="live-trader-page">
    <TraderInstancesPanel @open-window="handleOpenInstanceWindow" />
    <n-alert v-if="trader.viewMode === 'instance' && trader.tradeStale" type="warning">
      交易状态待同步，当前显示上次数据。同步前暂停确认开仓、恢复策略和修改交易配置。
      <n-button size="tiny" @click="trader.recoverTrader()">重新同步</n-button>
    </n-alert>
    <n-alert v-if="trader.viewMode === 'instance' && trader.historyError" type="warning">
      流水未同步，手续费与历史统计可能滞后。{{ trader.historyError }}
      <n-button size="tiny" @click="trader.refresh()">重试</n-button>
    </n-alert>
    <n-alert v-if="trader.viewMode === 'instance' && trader.rejectedError" type="warning">
      拒单记录未同步。{{ trader.rejectedError }} <n-button size="tiny" @click="trader.refresh()">重试</n-button>
    </n-alert>
    <!-- 1. 顶部控制栏（仅在单实例模式展示，总览模式隐藏以防误操作单实例） -->
    <header v-if="trader.viewMode === 'instance'" class="trader-header" @mousedown="onHeaderMouseDown">
      <div class="header-top-row">
        <div class="header-status-box">
          <!-- 策略配置与版本元信息（内联紧凑展示） -->
          <div v-if="trader.currentStrategy" class="strategy-meta-inline">
            <span class="strat-title-tag">
              <n-icon :component="Target" :size="12" />
              <span>策略</span>
            </span>
            <span class="strat-version-badge" :title="activeRevisionKey || ''">
              {{ revisionLabels[activeRevisionKey || ''] || '默认配置' }}
            </span>
            <div v-if="currentStrategyOverviewItems.length" class="strat-params-group">
              <span
                v-for="(item, idx) in currentStrategyOverviewItems"
                :key="idx"
                class="strat-param-chip font-num"
              >
                {{ item }}
              </span>
            </div>
            <span v-if="positionRevisions.oldPositions" class="strat-old-alert" title="当前存在按历史策略版本执行开仓的活跃持仓">
              <n-icon :component="AlertTriangle" :size="12" />
              旧版 {{ positionRevisions.oldPositions }} 笔
            </span>
            <button
              type="button"
              class="strat-history-btn"
              title="查看该实例的策略变更历史与各版本配置快照"
              @click="openRevisions()"
            >
              <n-icon :component="History" :size="12" />
              <span>变更历史</span>
            </button>
          </div>

          <span v-if="trader.errorMsg" class="error-inline">
            <span class="error-msg-text">{{ trader.errorMsg }}</span>
            <n-button text size="tiny" type="error" class="retry-btn" :loading="trader.refreshing" @click="trader.refresh">
              重试
            </n-button>
            <n-button
              v-if="trader.errorMsg.includes('小于托管持仓')"
              size="tiny"
              type="warning"
              secondary
              style="margin-left: 6px;"
              @click="trader.syncBrokerPositions"
            >
              按柜台核销
            </n-button>
          </span>
        </div>

        <div class="header-control-box">
          <!-- 执行模式快速切换 -->
          <div class="mode-switch-group">
            <span class="mode-label">执行模式:</span>
            <div class="mode-buttons">
              <button
                type="button"
                class="mode-btn"
                :class="{ 'is-active monitor': (trader.config?.mode || 'SemiAuto') === 'MonitorOnly' }"
                @click="trader.setMode('MonitorOnly')"
              >
                仅监控
              </button>
              <button
                type="button"
                class="mode-btn"
                :class="{ 'is-active semi': (trader.config?.mode || 'SemiAuto') === 'SemiAuto' }"
                @click="trader.setMode('SemiAuto')"
              >
                半自动确认
              </button>
              <button
                type="button"
                class="mode-btn"
                :class="{ 'is-active auto': (trader.config?.mode || 'SemiAuto') === 'FullAuto' }"
                @click="trader.setMode('FullAuto')"
              >
                <n-icon :component="Flame" size="13" style="margin-right: 2px" />
                全自动
              </button>
            </div>
            <n-tag
              size="small"
              round
              :type="(trader.config?.mode || 'SemiAuto') === 'FullAuto' ? 'warning' : (trader.config?.mode || 'SemiAuto') === 'SemiAuto' ? 'info' : 'default'"
              class="active-mode-tag"
            >
              {{ (trader.config?.mode || 'SemiAuto') === 'FullAuto' ? '⚡ 自动报单中' : (trader.config?.mode || 'SemiAuto') === 'SemiAuto' ? '🛡️ 待人工核准' : '👁️ 仅生成信号' }}
            </n-tag>
          </div>

          <n-divider vertical style="height: 22px; margin: 0 4px" />

          <!-- 紧急处置操作 -->
          <n-popconfirm @positive-click="trader.emergencyCancelAll">
            <template #trigger>
              <n-button size="small" secondary type="warning">
                <template #icon><n-icon :component="Trash" /></template>
                一键全撤
              </n-button>
            </template>
            确定要撤回当前所选账户的全部在途委托吗？
          </n-popconfirm>

          <n-popconfirm @positive-click="trader.emergencyCloseAll">
            <template #trigger>
              <n-button size="small" secondary type="error" :loading="trader.closeRequest?.status === 'submitting'">
                <template #icon><n-icon :component="AlertTriangle" /></template>
                {{ trader.instancesSupported ? '平本实例持仓' : '紧急全平' }}
              </n-button>
            </template>
            {{ trader.instancesSupported ? '确定要平掉当前实例的全部托管持仓吗？' : '确定要平掉当前账户的全部活跃持仓吗？' }}
          </n-popconfirm>

          <n-button size="small" secondary :loading="trader.refreshing" @click="trader.refresh">
            <template #icon><n-icon :component="Refresh" /></template>
            刷新
          </n-button>
        </div>
      </div>

      <!-- 平仓执行进度监控卡片 -->
      <div
        v-if="trader.closeRequest || closeRows.length"
        class="close-monitor-card"
        :class="['is-' + closeAlertType, { 'is-active': closeRows.length > 0 || trader.closeRequest?.status === 'submitting' }]"
        role="status"
        aria-live="polite"
      >
        <div class="close-card-header">
          <div class="close-card-title-group">
            <div class="close-status-icon-box">
              <n-spin v-if="trader.closeRequest?.status === 'submitting'" :size="14" />
              <n-icon v-else-if="closeAlertType === 'error'" :component="CircleX" :size="16" class="icon-error" />
              <n-icon v-else-if="closeAlertType === 'success'" :component="CircleCheck" :size="16" class="icon-success" />
              <n-icon v-else-if="closeAlertType === 'warning'" :component="AlertTriangle" :size="16" class="icon-warning" />
              <span v-else class="close-pulse-dot" />
            </div>
            <span class="close-card-title">平仓进度</span>
            <span class="close-state-badge" :class="'badge-' + closeAlertType">
              {{ closeStatusBadgeText }}
            </span>
          </div>

          <div v-if="closeRows.length" class="close-stats-chips">
            <span class="close-stat-chip chip-remaining">
              待平 <strong class="font-num">{{ closeTotals.remaining }}</strong> 手
            </span>
            <span class="close-stat-chip chip-reserved">
              安全占用（防重复平仓） <strong class="font-num">{{ closeTotals.reserved }}</strong> 手
            </span>
            <span class="close-stat-chip chip-unreserved" :class="{ 'is-warn': closeTotals.unreserved > 0 }">
              未占用 <strong class="font-num">{{ closeTotals.unreserved }}</strong> 手
            </span>
          </div>

          <div class="close-card-actions">
            <span v-if="!trader.bridgeOnline" class="close-offline-warning font-num">
              连接已断开，显示最后进度
            </span>
            <button
              type="button"
              class="close-dismiss-btn"
              title="关闭平仓进度卡片"
              @click="handleDismissCloseProgress"
            >
              <n-icon :component="X" :size="14" />
            </button>
          </div>
        </div>

        <div class="close-card-content">
          <div v-if="trader.closeRequest?.status === 'submitting'" class="close-message-row">
            <span class="close-text-muted">正在向柜台提交批量平仓请求，等待确认…</span>
          </div>
          <div v-else-if="trader.closeRequest?.status === 'failed'" class="close-message-row is-error">
            <span class="font-bold">平仓请求未确认：</span>
            <span>{{ trader.closeRequest.error }}</span>
          </div>
          <div v-else-if="!closeRows.length && trader.closeRequest?.positionIds?.length === 0" class="close-message-row">
            <span>受理时没有需要平仓的托管持仓。</span>
          </div>
          <div v-else-if="!closeRows.length && requestedPositionsClosed" class="close-message-row is-success">
            <n-icon :component="CircleCheck" :size="14" />
            <span>本次托管持仓已成功全部平仓归零。</span>
          </div>
          <div v-else-if="trader.closeRequest?.status === 'accepted' && !closeRows.length" class="close-message-row">
            <span>{{ trader.closeRequest.positionIds ? '平仓请求已受理，正在等待交易状态更新…' : '平仓请求已受理，服务端未返回进度明细，请查看委托记录。' }}</span>
          </div>

          <div v-if="hasUnknownCloseOrder" class="close-message-row is-warning close-unknown-explainer">
            <n-icon :component="AlertTriangle" :size="15" />
            <span><strong>报单结果未知，不等于报单成功。</strong> 系统已停止重复报单并保留安全占用；可逐笔核验桥接日志、柜台订单/成交与持仓后解除。</span>
          </div>

          <div v-if="closeRows.length" class="close-tasks-list">
            <div
              v-for="row in closeRows"
              :key="row.position_id"
              class="close-task-chip"
              :class="'status-' + row.status"
            >
              <span class="task-symbol-badge font-num">{{ row.instrument_id }}</span>
              <span class="task-action-badge font-num" :class="row.direction === 'up' ? 'action-sell' : 'action-buy'">
                {{ row.direction === 'up' ? '卖平' : '买平' }}
                <strong>{{ row.remaining }}</strong> 手
              </span>
              <span class="task-status-text">
                <span class="task-status-indicator" :class="'indicator-' + row.status" />
                {{ closeStatusLabels[row.status] || row.status }}
              </span>
              <span v-if="row.order_ref" class="task-order-pill font-num">
                委托 #{{ row.order_ref }}
              </span>
              <span v-if="row.detail" class="task-detail-pill">
                {{ row.detail }}
              </span>
              <button
                v-if="row.order_ref && ['waiting_ack', 'cancel_unconfirmed'].includes(row.status)"
                type="button"
                class="task-reconcile-btn"
                @click="handleReconcileUnknownOrder(row)"
              >
                核验并解除占用
              </button>
            </div>
          </div>
        </div>
      </div>

      <!-- 2. SimNow 真实账户资金横条（白色卡片条，大字号高清晰度） -->
      <div class="account-strip">
        <div class="acc-col">
          <span class="acc-label">投资者账号</span>
          <span class="acc-val font-num">{{ trader.account?.account_id || trader.health?.account_id || '—' }}</span>
        </div>
        <div class="acc-divider" />
        <div class="acc-col">
          <span class="acc-label">柜台权益 (元)</span>
          <span class="acc-val font-num is-bold">
            {{ trader.account?.balance != null ? Number(trader.account.balance).toLocaleString('zh-CN', { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—' }}
          </span>
        </div>
        <div class="acc-divider" />
        <div class="acc-col">
          <span class="acc-label">柜台可用资金 (元)</span>
          <span class="acc-val font-num is-available">
            {{ trader.account?.available != null ? Number(trader.account.available).toLocaleString('zh-CN', { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—' }}
          </span>
        </div>
        <div class="acc-divider" />
        <div class="acc-col">
          <span class="acc-label">保证金占用</span>
          <span class="acc-val font-num is-margin">
            {{ trader.account?.margin != null ? Number(trader.account.margin).toLocaleString('zh-CN', { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—' }}
          </span>
        </div>
        <div class="acc-divider" />
        <div class="acc-col">
          <span class="acc-label">柜台浮动盈亏</span>
          <span
            class="acc-val font-num"
            :class="(trader.account?.position_profit ?? 0) >= 0 ? 'is-up' : 'is-down'"
          >
            {{ (trader.account?.position_profit ?? 0) >= 0 ? '+' : '' }}{{ trader.account?.position_profit != null ? Number(trader.account.position_profit).toFixed(2) : '0.00' }}
          </span>
        </div>
        <div class="acc-divider" />
        <div class="acc-col">
          <span class="acc-label">持仓估算合计</span>
          <span
            class="acc-val font-num"
            :class="trader.estimatedPositionSummary.totalProfit == null ? '' : trader.estimatedPositionSummary.totalProfit >= 0 ? 'is-up' : 'is-down'"
          >
            <template v-if="trader.estimatedPositionSummary.totalProfit != null">
              {{ trader.estimatedPositionSummary.totalProfit >= 0 ? '+' : '' }}{{ trader.estimatedPositionSummary.totalProfit.toFixed(2) }}
            </template>
            <template v-else>—</template>
          </span>
          <span v-if="trader.estimatedPositionSummary.brokerCount > 0" class="acc-sub font-num">
            {{
              trader.estimatedPositionSummary.estimatedCount === 0
                ? '待执行行情（卡片已示柜台值）'
                : trader.estimatedPositionSummary.estimatedCount < trader.estimatedPositionSummary.brokerCount
                  ? `已估算 ${trader.estimatedPositionSummary.estimatedCount}/${trader.estimatedPositionSummary.brokerCount} 个持仓方向`
                  : `1Hz 执行盘口 · ${trader.estimatedPositionSummary.estimatedCount}/${trader.estimatedPositionSummary.brokerCount} 方向`
            }}
          </span>
        </div>
        <div class="acc-divider" />
        <div v-if="!isPaper" class="acc-col">
          <span class="acc-label">账户手续费 {{ trader.account?.trading_day || trader.health?.trading_day || '' }}</span>
          <span class="acc-val font-num">
            {{ feeMoney(trader.account?.commission == null ? null : Math.round(trader.account.commission * 100)) }}
          </span>
        </div>
        <div v-if="!isPaper" class="acc-divider" />
        <div class="acc-col">
          <span class="acc-label">风险度</span>
          <span class="acc-val font-num">
            {{ trader.account?.risk_ratio != null ? (trader.account.risk_ratio * 100).toFixed(2) + '%' : (trader.account?.balance ? (((trader.account.margin || 0) / trader.account.balance) * 100).toFixed(2) + '%' : '—') }}
          </span>
        </div>
      </div>

      <!-- 3. 实盘真实 KPI 看板 -->
      <div class="live-kpi-bar">
        <div class="kpi-box">
          <span class="kpi-name">{{ executionLabel }}成交单数</span>
          <span class="kpi-num font-num">{{ trader.statistics?.total_trades || 0 }} <span class="unit">笔</span></span>
          <span class="kpi-sub">大仓 {{ trader.statistics?.large_trades_count || 0 }} / 小仓 {{ trader.statistics?.small_trades_count || 0 }}</span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">{{ executionLabel }}真实胜率</span>
          <span
            class="kpi-num font-num"
            :class="(trader.statistics?.win_rate_pct || 0) >= 50 ? 'is-up' : 'is-down'"
          >
            {{ (trader.statistics?.win_rate_pct || 0).toFixed(1) }}%
          </span>
          <span class="kpi-sub">
            {{ trader.statistics?.win_trades || 0 }}胜 / {{ trader.statistics?.loss_trades || 0 }}负
          </span>
        </div>
        <div class="kpi-divider" />
        <div v-if="!isPaper" class="kpi-box">
          <span class="kpi-name">
            {{ netPnlLabel }}
            <n-tooltip trigger="hover" placement="top" :style="{ maxWidth: '380px' }">
              <template #trigger>
                <n-icon :component="InfoCircle" size="13" class="kpi-name-tip" />
              </template>
              <div class="fee-estimate-tip">
                <div class="fee-estimate-tip-title">净盈亏与对账明细（{{ feeSourceLabel }}）</div>
                <div>· 合计（已对账 + 预估同口径）：毛盈亏 {{ netMoney(feeEstimate.combined_gross_pnl_cents) }}，手续费 {{ feeMoney(feeEstimate.combined_commission_cents) }}<template v-if="feeEstimate.estimated_count > 0">（含预估 {{ feeMoney(feeEstimate.estimated_commission_cents) }}）</template></div>
                <div>· 已对账 {{ feeEstimate.confirmed_count }} / {{ feeEstimate.total_count }} 笔：实收净额 {{ netMoney(feeEstimate.net_pnl_cents) }}。</div>
                <div v-if="feeEstimate.estimated_count">
                  · 预估 {{ feeEstimate.estimated_count }} 笔：结算单尚未返回，按同品种已对账“手续费/手”均值估算，净额 {{ netMoney(feeEstimate.estimated_net_pnl_cents) }}。
                </div>
                <div v-if="feeEstimate.unestimated_count">
                  · {{ feeEstimate.unestimated_count }} 笔缺少同品种对账样本，暂未计入毛/费/净。
                </div>
                <div v-if="!realizedNetComplete">· 结算单返回后自动替换为实收金额，预估值会被修正。</div>
              </div>
            </n-tooltip>
          </span>
          <span class="kpi-num font-num"
            :class="feeEstimate.combined_net_pnl_cents == null ? '' : feeEstimate.combined_net_pnl_cents >= 0 ? 'is-up' : 'is-down'">
            {{ trader.historyLoading ? '同步中…' : netMoney(feeEstimate.combined_net_pnl_cents) }}
          </span>
          <span class="kpi-sub">
            毛 {{ netMoney(feeEstimate.combined_gross_pnl_cents) }} · 费 {{ feeMoney(feeEstimate.combined_commission_cents) }}
          </span>
        </div>
        <div v-else class="kpi-box">
          <span class="kpi-name">模拟平仓毛盈亏</span>
          <span
            class="kpi-num font-num"
            :class="trader.totalRealizedPnlAmount >= 0 ? 'is-up' : 'is-down'"
          >
            {{ formatPnlAmount(trader.totalRealizedPnlAmount, { decimals: 2 }) }}
          </span>
          <span class="kpi-sub">
            累计 {{ formatPnlPoints(trader.totalRealizedPnlPoints) }}
          </span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">{{ executionLabel }}累计 R 倍数</span>
          <span
            class="kpi-num font-num"
            :class="(trader.statistics?.total_r || 0) >= 0 ? 'is-up' : 'is-down'"
          >
            {{ formatRMultiple(trader.statistics?.total_r || 0) }}
          </span>
          <span class="kpi-sub">单笔期望 {{ (trader.statistics?.avg_r || 0).toFixed(2) }}R</span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">{{ executionLabel }}盈亏比</span>
          <span class="kpi-num font-num">
            {{ (trader.statistics?.profit_factor || 0).toFixed(2) }}
          </span>
          <span class="kpi-sub">获利金额/亏损金额</span>
        </div>
        <!--
        <button type="button" class="kpi-scope-side-btn" @click="showStrategyKpi = !showStrategyKpi">
          <span class="kpi-scope-side-label">{{ showStrategyKpi ? '收起策略口径' : '策略净口径' }}</span>
          <span
            v-if="(trader.executionQualitySummary?.excluded_count || 0) > 0 || (trader.executionQualitySummary?.unreviewed_count || 0) > 0"
            class="kpi-scope-chip"
          >
            排除 {{ trader.executionQualitySummary?.excluded_count || 0 }}
          </span>
          <span class="kpi-scope-arrow">{{ showStrategyKpi ? '▴' : '▾' }}</span>
        </button>
        -->
      </div>
      <!--
      <div v-if="showStrategyKpi" class="live-kpi-bar strategy-kpi-bar">
        <div class="kpi-box">
          <span class="kpi-name">策略有效样本</span>
          <span class="kpi-num font-num">{{ trader.strategyStatistics?.total_trades || 0 }} <span class="unit">笔</span></span>
          <span class="kpi-sub">排除 {{ trader.executionQualitySummary?.excluded_count || 0 }} 笔 · 待复核 {{ trader.executionQualitySummary?.unreviewed_count || 0 }} 笔</span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">策略有效胜率</span>
          <span class="kpi-num font-num" :class="(trader.strategyStatistics?.win_rate_pct || 0) >= 50 ? 'is-up' : 'is-down'">
            {{ (trader.strategyStatistics?.win_rate_pct || 0).toFixed(1) }}%
          </span>
          <span class="kpi-sub">{{ trader.strategyStatistics?.win_trades || 0 }}胜 / {{ trader.strategyStatistics?.loss_trades || 0 }}负</span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">策略样本盈亏</span>
          <span class="kpi-num font-num" :class="(trader.strategyStatistics?.total_pnl || 0) >= 0 ? 'is-up' : 'is-down'">
            {{ formatPnlAmount(trader.strategyStatistics?.total_pnl || 0, { decimals: 2 }) }}
          </span>
          <span class="kpi-sub" v-if="!isPaper">已对账净盈亏 {{ netMoney(strategyFees.net_pnl_cents) }} · {{ strategyFees.confirmed_count }}/{{ strategyFees.total_count }} 笔</span>
          <span class="kpi-sub">事故实际影响 {{ formatPnlAmount(trader.executionQualitySummary?.incident_pnl || 0, { decimals: 2 }) }}</span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">策略累计 R</span>
          <span class="kpi-num font-num" :class="(trader.strategyStatistics?.total_r || 0) >= 0 ? 'is-up' : 'is-down'">
            {{ formatRMultiple(trader.strategyStatistics?.total_r || 0) }}
          </span>
          <span class="kpi-sub">单笔期望 {{ (trader.strategyStatistics?.avg_r || 0).toFixed(2) }}R</span>
        </div>
        <div class="kpi-divider" />
        <div class="kpi-box">
          <span class="kpi-name">策略盈亏因子</span>
          <span class="kpi-num font-num">{{ (trader.strategyStatistics?.profit_factor || 0).toFixed(2) }}</span>
          <span class="kpi-sub">仅统计纳入评估样本</span>
        </div>
      </div>
      -->
    </header>

    <!-- 4. 单实例工作区分组标签页（仅在单实例模式展示） -->
    <div v-if="trader.viewMode === 'instance'" class="main-tabs-toolbar">
      <div class="tabs-buttons">
        <n-button
          :type="trader.activeTab === 'positions' ? 'primary' : 'default'"
          size="small"
          @click="trader.setActiveTab('positions')"
        >
          <template #icon><n-icon :component="Flame" /></template>
          当前在手持仓
          <n-badge
            v-if="trader.combinedPositions.length > 0"
            :value="trader.combinedPositions.length"
            type="info"
            style="margin-left: 6px"
          />
        </n-button>

        <n-button
          :type="trader.activeTab === 'conditions' ? 'primary' : 'default'"
          size="small"
          @click="trader.setActiveTab('conditions')"
        >
          <template #icon><n-icon :component="Target" /></template>
          活跃条件单池
          <n-badge
            v-if="trader.waitingConfirmConditions.length > 0"
            :value="`待确认 ${trader.waitingConfirmConditions.length}`"
            type="warning"
            style="margin-left: 6px"
          />
          <span v-else style="margin-left: 4px">({{ trader.conditionPool.length }})</span>
        </n-button>

        <n-button
          :type="trader.activeTab === 'history' ? 'primary' : 'default'"
          size="small"
          @click="trader.setActiveTab('history')"
        >
          <template #icon><n-icon :component="Clock" /></template>
          真实平仓流水 ({{ trader.history.length }})
        </n-button>

        <n-button
          :type="trader.activeTab === 'orders' ? 'primary' : 'default'"
          size="small"
          @click="trader.setActiveTab('orders')"
        >
          <template #icon><n-icon :component="Clock" /></template>
          报单记录
        </n-button>

        <n-button
          :type="trader.activeTab === 'comparison' ? 'primary' : 'default'"
          size="small"
          @click="trader.setActiveTab('comparison')"
        >
          <template #icon><n-icon :component="LayersSubtract" /></template>
          策略前瞻对比
        </n-button>
      </div>

      <!-- 仅在持仓页显示的展开/收起按钮 -->
      <div v-if="trader.activeTab === 'positions' && trader.combinedPositions.length > 0" class="history-filter">
        <n-button size="small" secondary @click="toggleAllPositionCards">
          {{ positionsAllCollapsed ? '全部展开' : '全部收起' }}
        </n-button>
      </div>

      <!-- 仅在流水页显示的过滤器 -->
      <div v-if="trader.activeTab === 'history'" class="history-filter">
        <TradePnlCalendarPopover
          v-model="trader.filterDate"
          :daily-pnl-map="versionCalendarPnl"
          :show-net="!isPaper"
          :latest-exit-ts="trader.history[0] ? formatTradeDateTime(trader.history[0].exit_ts) : undefined"
          @change="onFilterDateChange"
        />
        <n-select
          v-model:value="trader.filterReason"
          :options="exitReasonOptions"
          size="small"
          placeholder="筛选平仓原因"
          style="width: 170px"
        />
        <n-popover trigger="click" placement="bottom-end" :width="260">
          <template #trigger>
            <n-button size="small" :type="secondaryFilterCount > 0 ? 'primary' : 'default'" secondary>
              筛选与事故
              <n-badge v-if="secondaryFilterCount > 0" :value="secondaryFilterCount" type="info" style="margin-left: 6px" />
            </n-button>
          </template>
          <div class="history-more-popover">
            <div class="popover-field">
              <span class="popover-lbl">策略版本</span>
              <n-select v-model:value="historyVersion" :options="revisionOptions" clearable size="small"
                placeholder="全部策略版本" aria-label="按策略版本筛选平仓" />
            </div>
            <div class="popover-field">
              <span class="popover-lbl">评估状态</span>
              <n-select v-model:value="trader.filterEvaluation" :options="evaluationFilterOptions" size="small"
                placeholder="全部评估状态" />
            </div>
            <div class="popover-field">
              <span class="popover-lbl">执行事故</span>
              <n-select v-model:value="trader.filterIncident" :options="incidentFilterOptions" size="small"
                placeholder="全部事故" />
            </div>
            <div class="popover-actions">
              <n-button v-if="secondaryFilterCount > 0" size="small" text @click="resetSecondaryFilters">重置筛选</n-button>
              <n-button size="small" type="warning" secondary style="margin-left: auto" @click="showIncidentModal = true">
                登记执行事故
              </n-button>
            </div>
          </div>
        </n-popover>
        <n-button size="small" secondary @click="toggleAllHistoryCards">
          {{ historyAllCollapsed ? '全部展开' : '全部收起' }}
        </n-button>
      </div>
    </div>

    <!-- 5. 视图主体内容区（浅色背景卡片流） -->
    <main ref="contentBoxRef" class="trader-content-box">
      <section v-if="trader.viewMode === 'overview'" class="tab-pane">
        <TraderOverviewPanel
          :get-instrument-name="getInstrumentName"
          @jump-instance="handleOverviewJumpInstance"
        />
      </section>

      <template v-else>
      <section v-if="trader.activeTab === 'comparison'" class="tab-pane">
        <RetracementShadowPanel />
        <P2AkComparisonPanel v-if="trader.strategyComparison?.p2_ak"
          :comparison="trader.strategyComparison.p2_ak" />
        <template v-if="trader.currentStrategy?.strategy_id === 'n_p3_v1'">
          <P3V4ComparisonPanel v-if="trader.strategyComparison?.p3_v4"
            :comparison="trader.strategyComparison.p3_v4" />
          <P3StallComparisonPanel v-if="trader.strategyComparison?.p3_stall"
            :comparison="trader.strategyComparison.p3_stall" />
          <P3RunnerComparisonPanel
            v-if="trader.currentStrategy?.code_version !== '4' || trader.strategyComparison?.p3_runner?.started_at"
            :comparison="trader.strategyComparison?.p3_runner" :updating="trader.updatingP3Runner"
            @change="trader.setP3RunnerComparison" />
        </template>
        <StrategyComparisonPanel v-else :comparison="trader.strategyComparison" :live-config="trader.config"
          :updating="trader.updatingEntryFilter" @change-filter="trader.setEntryRiskFilter" />
      </section>

      <!-- A. 在手持仓标签页（展示 SimNow 柜台真实持仓如 pb2612 与托管策略持仓） -->
      <section v-if="trader.activeTab === 'positions'" class="tab-pane">
        <div v-if="!trader.combinedPositions.length" class="empty-holder">
          <n-empty description="当前账户与策略没有在手持仓" />
        </div>

        <template v-else>
          <div class="cards-grid">
            <div
              v-for="pos in trader.combinedPositions"
              :key="positionCardKey(pos)"
              class="pos-card"
              :class="pos.direction === 'buy' || pos.direction === 'up' ? 'border-up' : 'border-down'"
            >
              <div class="pos-card-head" @click="onCardHeadClick($event, () => togglePositionCard(positionCardKey(pos)))">
                <div class="head-left">
                  <span class="inst-name">{{ getInstrumentName(pos.instrument_id) }}</span>
                  <span class="inst-code font-num">({{ pos.instrument_id }})</span>
                  <n-tag
                    :type="pos.direction === 'buy' || pos.direction === 'up' ? 'error' : 'success'"
                    size="small"
                    round
                  >
                    <template #icon>
                      <n-icon :component="pos.direction === 'buy' || pos.direction === 'up' ? ArrowUp : ArrowDown" />
                    </template>
                    {{ dirLabel(pos.direction) }}
                  </n-tag>
                  <n-tag size="small" type="info">
                    在手 {{ pos.position }} 手 (今仓 {{ pos.today_position }} / 昨仓 {{ pos.yd_position }})
                  </n-tag>
                  <n-tag v-if="!pos.managed" size="small" type="default">
                    账户直接持仓
                  </n-tag>
                  <button
                    v-for="[key] in positionRevisions.byContract.get(pos.instrument_id.toLowerCase() + ':' +
                      (pos.direction === 'up' || pos.direction === 'buy' ? 'buy' : 'sell')) || []"
                    :key="key"
                    type="button"
                    class="rev-pill"
                    :class="{ 'is-clickable': revisionByKey.has(key) }"
                    :disabled="!revisionByKey.has(key)"
                    @click="openRevisions(key)"
                  >
                    {{ revisionLabels[key] || '版本待核' }}
                  </button>

                  <!-- 关联预警信号标签 (点击直达主窗口K线复盘打点) -->
                  <n-tag
                    v-if="trader.resolveEventId(pos.managed)"
                    size="small"
                    type="info"
                    round
                    class="signal-badge-btn"
                    @click="openActiveChart(pos.managed?.symbol || pos.instrument_id)"
                  >
                    <template #icon><n-icon :component="Bolt" /></template>
                    Event #{{ trader.resolveEventId(pos.managed) }}
                    <n-icon :component="ExternalLink" size="12" style="margin-left: 3px" />
                  </n-tag>
                  <span
                    v-if="trader.resolveScore(pos.managed) != null || trader.resolveV3Score(pos.managed) != null"
                    class="score-badge"
                  >
                    <template v-if="trader.resolveScore(pos.managed) != null">评分 {{ trader.resolveScore(pos.managed)?.toFixed(2) }}</template>
                    <span v-if="trader.resolveScore(pos.managed) != null && trader.resolveV3Score(pos.managed) != null" class="score-sep">|</span>
                    <span
                      v-if="trader.resolveV3Score(pos.managed) != null"
                      class="score-v3"
                      :class="{ 'is-mid-favorable': trader.resolveV3MidFavorable(pos.managed) }"
                    >V3 {{ trader.resolveV3Score(pos.managed)?.toFixed(1) }}</span>
                  </span>
                  <n-tag
                    v-if="pos.managed?.execution_assessment && ((pos.managed.execution_assessment.execution_class || 'normal') !== 'normal' || pos.managed.execution_assessment.evaluation_status === 'excluded')"
                    size="small"
                    :type="assessmentBadge(pos.managed).type"
                  >
                    {{ assessmentBadge(pos.managed).text }}
                  </n-tag>
                </div>

                <div class="head-right">
                  <span
                    v-if="pos.managed && !isPositionExpanded(positionCardKey(pos))"
                    class="pos-compact-risk font-num"
                    title="当前动态止损价与单笔 1.0R 风险"
                  >
                    止损 {{ fmtPrice(pos.managed.current_stop_price) }} · 1R {{ pos.managed.risk.toFixed(1) }}点
                  </span>
                  <span
                    class="pos-profit-pill font-num"
                    :class="(pos.position_profit ?? 0) >= 0 ? 'is-up' : 'is-down'"
                    :title="pos.has_overnight_basis_diff ? '当日逐日盯市浮盈（昨仓按昨结算价计算）' : undefined"
                  >
                    {{ pos.has_overnight_basis_diff ? '盯市' : '浮盈' }} {{ (pos.position_profit ?? 0) >= 0 ? '+' : '' }}{{ pos.position_profit != null ? Number(pos.position_profit).toFixed(2) : '0.00' }} 元{{ pos.profit_is_estimated ? '（估）' : '' }}
                  </span>
                  <span
                    v-if="pos.open_profit != null && pos.has_overnight_basis_diff"
                    class="pos-profit-pill is-open-pnl font-num"
                    :class="pos.open_profit >= 0 ? 'is-up' : 'is-down'"
                    title="按开仓均价计算的累计逐笔浮盈（与快期逐笔浮盈口径一致）"
                  >
                    逐笔 {{ pos.open_profit >= 0 ? '+' : '' }}{{ pos.open_profit.toFixed(2) }} 元
                  </span>
                  <span v-if="pos.managed?.lot1_closed" class="lot1-tag">
                    <n-icon :component="Check" size="14" /> 第一手已在 +1.0R 平仓锁定保本
                  </span>
                  <span v-if="pos.managed" class="held-bars">已持仓 {{ pos.managed.bars_held }} 根K线</span>
                  <span class="pos-expand-caret" :title="isPositionExpanded(positionCardKey(pos)) ? '收起明细' : '展开时间轴与止损明细'">
                    {{ isPositionExpanded(positionCardKey(pos)) ? '▾' : '▸' }}
                  </span>
                </div>
              </div>

              <div v-if="isPositionExpanded(positionCardKey(pos))" class="pos-card-body">
              <!-- 信号拟定 vs 实际开仓成交对比栏 (包含预警时间、触价时间、报单时间、成交时间) -->
              <div v-if="pos.managed" class="exec-plan-bar">
                <div class="plan-item">
                  <span class="plan-lbl">预警 K 线时间</span>
                  <span class="plan-val font-num">{{ trader.resolveWarningBarTs(pos.managed) || '—' }}</span>
                </div>
                <div class="plan-divider" />
                <div class="plan-item">
                  <span class="plan-lbl">行情触价触发</span>
                  <span class="plan-val font-num">{{ trader.resolveTriggerTs(pos.managed) || '已触发' }}</span>
                </div>
                <div v-if="trader.resolveOrderInsertTs(pos.managed)" class="plan-divider" />
                <div v-if="trader.resolveOrderInsertTs(pos.managed)" class="plan-item">
                  <span class="plan-lbl">报单委托时间</span>
                  <span class="plan-val font-num">{{ trader.resolveOrderInsertTs(pos.managed) }}</span>
                </div>
                <div class="plan-divider" />
                <div class="plan-item">
                  <span class="plan-lbl">柜台成交时间</span>
                  <span class="plan-val font-num highlight-fill">{{ formatTradeDateTime(pos.managed.open_ts) }}</span>
                </div>
                <div class="plan-divider" />
                <div class="plan-item">
                  <span class="plan-lbl">拟定突破入场</span>
                  <span class="plan-val font-num highlight-planned">{{ fmtPrice(trader.resolvePlannedEntryPrice(pos.managed)) }}</span>
                </div>
                <div class="plan-arrow">➔</div>
                <div class="plan-item">
                  <span class="plan-lbl">实际成交均价</span>
                  <span class="plan-val font-num highlight-fill">{{ fmtPrice(pos.managed.fill_price) }}</span>
                </div>
                <div class="plan-divider" />
                <div class="plan-item">
                  <span class="plan-lbl">入场执行滑点</span>
                  <span
                    v-if="getSlippageInfo(pos.managed.fill_price, trader.resolvePlannedEntryPrice(pos.managed), pos.managed.direction, pos.instrument_id)"
                    class="plan-val font-num"
                    :class="getSlippageInfo(pos.managed.fill_price, trader.resolvePlannedEntryPrice(pos.managed), pos.managed.direction, pos.instrument_id)?.isAdverse ? 'slip-adverse' : 'slip-favorable'"
                  >
                    {{ getSlippageInfo(pos.managed.fill_price, trader.resolvePlannedEntryPrice(pos.managed), pos.managed.direction, pos.instrument_id)?.label }}
                  </span>
                  <span v-else class="plan-val font-num text-muted">零滑点</span>
                </div>
                <div class="plan-divider" />
                <div class="plan-item">
                  <span class="plan-lbl">单笔 1.0R 风险</span>
                  <span class="plan-val font-num">{{ pos.managed.risk.toFixed(1) }} 点 (初损: {{ fmtPrice(pos.managed.initial_stop_price) }})</span>
                </div>
              </div>

              <!-- 价格流转轴 -->
              <div class="price-flow-row">
                <div v-if="pos.managed && trader.resolvePlannedEntryPrice(pos.managed)" class="flow-cell">
                  <span class="cell-label">拟定突破价</span>
                  <span class="cell-val font-num highlight-planned">
                    {{ fmtPrice(trader.resolvePlannedEntryPrice(pos.managed)) }}
                  </span>
                </div>
                <div v-if="pos.managed && trader.resolvePlannedEntryPrice(pos.managed)" class="flow-arrow">➔</div>
                <div class="flow-cell">
                  <span class="cell-label">真实开仓均价</span>
                  <span class="cell-val font-num">
                    {{ pos.managed ? fmtPrice(pos.managed.fill_price) : fmtPrice(pos.avg_price) }}
                  </span>
                  <span
                    v-if="pos.managed"
                    class="flow-sub-meta font-num"
                    :class="getSlippageInfo(pos.managed.fill_price, trader.resolvePlannedEntryPrice(pos.managed), pos.managed.direction, pos.instrument_id)?.isAdverse ? 'slip-adverse' : 'slip-favorable'"
                  >
                    {{ getSlippageInfo(pos.managed.fill_price, trader.resolvePlannedEntryPrice(pos.managed), pos.managed.direction, pos.instrument_id)?.label || '零滑点' }}
                  </span>
                </div>
                <div class="flow-arrow">➔</div>
                <div class="flow-cell" :class="pos.managed ? 'highlight-stop' : ''">
                  <span class="cell-label">{{ pos.managed ? '当前动态止损线' : '浮动盈亏 (元)' }}</span>
                  <span v-if="pos.managed" class="cell-val font-num">
                    {{ fmtPrice(pos.managed.current_stop_price) }}
                  </span>
                  <span
                    v-else
                    class="cell-val font-num"
                    :class="pos.position_profit >= 0 ? 'is-up' : 'is-down'"
                  >
                    {{ pos.position_profit >= 0 ? '+' : '' }}{{ pos.position_profit.toFixed(2) }}{{ pos.profit_is_estimated ? '（估算）' : '（柜台）' }}
                  </span>
                  <span
                    v-if="!pos.managed && pos.open_profit != null && pos.has_overnight_basis_diff"
                    class="flow-sub-meta font-num"
                    :class="pos.open_profit >= 0 ? 'is-up' : 'is-down'"
                  >
                    逐笔 {{ pos.open_profit >= 0 ? '+' : '' }}{{ pos.open_profit.toFixed(2) }}
                  </span>
                  <span v-if="pos.managed" class="flow-sub-meta font-num">
                    {{ positionPriceMetrics(pos.managed).stopDeltaText }} · {{ akStatus(pos.managed) || (pos.managed.lot1_closed ? (pos.managed.trailing_grade > 1 ? '连续追踪 · 最高浮盈回撤0.8R' : '成本线保本 · 1.6R起连续追踪') : '初始硬止损') }}
                  </span>
                </div>
                <div class="flow-arrow">➔</div>
                <div class="flow-cell">
                  <span class="cell-label">{{ pos.managed ? (akStatus(pos.managed) ? '已触及 S1 · 固定止盈暂停' : '形态第一目标位') : '占用保证金 (元)' }}</span>
                  <span class="cell-val font-num">
                    {{ pos.managed ? fmtPrice(pos.managed.target_price) : (pos.margin != null ? Number(pos.margin).toLocaleString('zh-CN', { minimumFractionDigits: 2 }) : '0.00') }}
                  </span>
                  <span v-if="pos.managed" class="flow-sub-meta font-num is-up">
                    {{ positionPriceMetrics(pos.managed).targetDeltaText }}<template v-if="positionPriceMetrics(pos.managed).targetRrText"> · {{ positionPriceMetrics(pos.managed).targetRrText }}</template>
                  </span>
                </div>
              </div>

              <div class="stats-mini-row">
                <div class="stat-bubble">
                  <span class="lbl">{{ pos.has_overnight_basis_diff ? '当日盯市浮盈' : '持仓浮动盈亏' }}</span>
                  <span class="val font-num" :class="(pos.position_profit ?? 0) >= 0 ? 'is-up' : 'is-down'">
                    {{ (pos.position_profit ?? 0) >= 0 ? '+' : '' }}{{ pos.position_profit != null ? Number(pos.position_profit).toFixed(2) : '0.00' }} 元{{ pos.profit_is_estimated ? '（估算）' : '（柜台）' }}
                  </span>
                </div>
                <div
                  v-if="pos.open_profit != null"
                  class="stat-bubble"
                  title="按开仓均价计算的累计逐笔浮盈（昨仓包含昨结前已实现盈亏；今仓与盯市一致）"
                >
                  <span class="lbl">逐笔浮盈</span>
                  <span class="val font-num" :class="pos.open_profit >= 0 ? 'is-up' : 'is-down'">
                    {{ pos.open_profit >= 0 ? '+' : '' }}{{ pos.open_profit.toFixed(2) }} 元{{ pos.profit_is_estimated ? '（估算）' : pos.profit_source === 'paper' ? '（模拟）' : '（柜台）' }}
                  </span>
                </div>
                <div class="stat-bubble">
                  <span class="lbl">占用保证金</span>
                  <span class="val font-num">{{ pos.margin != null ? Number(pos.margin).toLocaleString('zh-CN', { minimumFractionDigits: 2 }) : '0.00' }} 元</span>
                </div>
                <div v-if="pos.managed" class="stat-bubble">
                  <span class="lbl">最大有利浮盈 (MFE)</span>
                  <span class="val is-up">+{{ pos.managed.max_mfe_r.toFixed(2) }}R</span>
                </div>
                <div v-if="pos.managed" class="stat-bubble">
                  <span class="lbl">最大不利回撤 (MAE)</span>
                  <span class="val is-down">{{ pos.managed.max_mae_r.toFixed(2) }}R</span>
                </div>
                <div v-if="pos.managed" class="stat-bubble">
                  <span class="lbl">单笔风险 (1.0R)</span>
                  <span class="val">{{ pos.managed.risk.toFixed(1) }} 点</span>
                </div>
                <div v-if="pos.managed" class="pos-inline-actions">
                  <n-button
                    size="tiny"
                    quaternary
                    style="color: #64748b;"
                    @click="openAssessmentModal('position', pos.managed, pos.managed.id, pos.instrument_id)"
                  >
                    修改归因
                  </n-button>
                  <n-button
                    size="tiny"
                    type="warning"
                    secondary
                    @click="openManualCloseModal(pos)"
                  >
                    <template #icon><n-icon :component="AlertTriangle" /></template>
                    主观平仓
                  </n-button>
                </div>
              </div>
              </div>
            </div>
          </div>
        </template>
      </section>

      <!-- B. 活跃条件单标签页 -->
      <section v-else-if="trader.activeTab === 'conditions'" class="tab-pane">
        <div v-if="trader.currentStrategy?.strategy_id === 'n_p3_v1' && trader.currentStrategy.code_version === '3'"
          class="condition-pool-rule">
          <n-icon :component="InfoCircle" />
          <span><strong>P3 开仓过滤</strong>　计划入场价到 S1 的距离大于 3.5 ATR 时过滤。ATR14 取预警时已收盘的 15 分钟 K 线。</span>
        </div>
        <div v-if="!trader.conditionPool.length" class="empty-holder cond-empty-container">
          <n-empty description="当前实例暂无条件单或准入过滤记录">
            <template #extra>
              <div class="empty-hint-box">
                <div class="empty-hint-text">
                  <span class="empty-hint-main">收到信号后，将逐条列出等待状态或未开仓原因</span>
                  <span class="empty-hint-sub">
                    被准入规则拦截的信号会标记为“已过滤，不开仓”
                  </span>
                </div>
                <n-button
                  size="small"
                  secondary
                  type="primary"
                  @click="trader.activeTab = 'comparison'"
                >
                  <template #icon><n-icon :component="LayersSubtract" /></template>
                  查看策略前瞻对比
                </n-button>
              </div>
            </template>
          </n-empty>
        </div>

        <div v-else class="cards-grid">
          <div class="condition-pool-summary">
            活跃条件单 {{ trader.activeConditions.length }} 条 · 准入过滤 {{ trader.filteredConditions.length }} 条
            <span v-if="conditionPageCount > 1">第 {{ conditionPage }} / {{ conditionPageCount }} 页 · 每页 {{ conditionPageSize }} 条</span>
            <span v-if="trader.filteredConditions.length">过滤记录仅供查看，不会报单</span>
          </div>
          <div
            v-for="cond in pagedConditionPool"
            :key="cond.id"
            v-memo="[cond, revisionByKey, revisionLabels, trader.resolveV3Score(cond), trader.resolveV3MidFavorable(cond)]"
            class="cond-card"
            :class="[
              cond.direction === 'up' ? 'border-up' : 'border-down',
              cond.state === 'WaitingConfirm' || cond.state === 'waiting_confirm' ? 'pulse-confirm' : '',
            ]"
          >
            <div class="cond-head">
              <div class="head-left">
                <span class="inst-name">{{ getInstrumentName(cond.instrument_id) }}</span>
                <span class="inst-code font-num">({{ cond.instrument_id }})</span>
                <n-button v-if="!cond.display_only" size="small" text type="info"
                  :disabled="!revisionByKey.has(conditionRevision(cond) || '')"
                  @click="openRevisions(conditionRevision(cond))">
                  {{ revisionLabels[conditionRevision(cond) || ''] || '版本待核' }}
                </n-button>
                <n-tag
                  :type="cond.direction === 'up' ? 'error' : 'success'"
                  size="small"
                  round
                >
                  {{ dirLabel(cond.direction) }}
                </n-tag>
                <n-tag v-if="!cond.display_only" size="small" :type="cond.tier === 'large' ? 'warning' : 'default'">
                  {{ cond.tier === 'large' ? '大仓' : '小仓' }}（计划 {{ cond.volume }} 手）
                </n-tag>
                <!-- 关联预警信号标签 (点击直达主窗口K线复盘打点) -->
                <n-tag
                  v-if="cond.event_id"
                  size="small"
                  type="info"
                  round
                  class="signal-badge-btn"
                  @click="openActiveChart(cond.symbol)"
                >
                  <template #icon><n-icon :component="Bolt" /></template>
                  Event #{{ cond.event_id }}
                  <n-icon :component="ExternalLink" size="12" style="margin-left: 3px" />
                </n-tag>
                <n-tag v-else-if="cond.signal_key || cond.origin?.signal_id" size="small" type="info" round
                  class="signal-badge-btn" :title="`策略信号：${cond.signal_key || cond.origin?.signal_id}；点击打开实时行情图`"
                  @click="openActiveChart(cond.symbol)">
                  策略信号 {{ cond.signal_key || cond.origin?.signal_id }}
                  <n-icon :component="ExternalLink" size="12" style="margin-left: 3px" />
                </n-tag>
                <span class="score-badge">
                  评分 {{ Number.isFinite(cond.score) ? cond.score.toFixed(2) : '—' }}
                  <template v-if="trader.resolveV3Score(cond) != null">
                    <span class="score-sep">|</span>
                    <span
                      class="score-v3"
                      :class="{ 'is-mid-favorable': trader.resolveV3MidFavorable(cond) }"
                    >V3 {{ trader.resolveV3Score(cond)?.toFixed(1) }}</span>
                  </template>
                </span>
              </div>

              <div class="head-right">
                <span v-if="!cond.display_only" class="wait-progress font-num">
                  {{ formatWaitBars(cond.bars_waited, cond.max_wait_bars) }}
                </span>
                <n-tag
                  size="small"
                  :type="conditionBadgeType(cond.state)"
                >
                  {{ conditionLabel(cond.state) }}
                </n-tag>
              </div>
            </div>

            <div class="cond-body">
              <div class="cond-metrics-panel">
                <!-- 左半部：核心点位与风险 -->
                <div class="metrics-group-price">
                  <div class="metric-item">
                    <span class="lbl">突破买点 (Entry)</span>
                    <span class="val font-num highlight-entry">{{ fmtPrice(cond.entry_price) }}</span>
                  </div>
                  <div class="metric-item">
                    <span class="lbl">初始止损 (Stop)</span>
                    <span class="val font-num highlight-stop-val">{{ fmtPrice(cond.stop_price) }}</span>
                  </div>
                  <div class="metric-item">
                    <span class="lbl">目标止盈 (Target)</span>
                    <span class="val font-num text-success">{{ fmtPrice(cond.target_price) }}</span>
                  </div>
                  <div class="metric-item">
                    <span class="lbl">计划风险 (1.0R)</span>
                    <span class="val font-num">{{ fmtPrice(cond.risk) }} 点</span>
                  </div>
                </div>

                <div class="metrics-divider" />

                <!-- 右半部：时间线与触价进度 -->
                <div class="metrics-group-time">
                  <div class="metric-item">
                    <span class="lbl">预警 K 线时间</span>
                    <span class="val font-num font-time" :title="`预警时间: ${cond.warning_bar_ts || '—'}`">
                      {{ formatCondTs(cond.warning_bar_ts) || '—' }}
                    </span>
                  </div>
                  <div v-if="!cond.display_only" class="metric-item">
                    <span class="lbl">行情触价触发</span>
                    <span
                      class="val font-num font-time"
                      :class="cond.trigger_ts ? 'text-triggered' : (isConditionRejected(cond.state) ? 'text-warning' : 'text-muted')"
                      :title="`触价时间: ${cond.trigger_ts || (isConditionRejected(cond.state) ? '触价后被拒' : '等待突破触价')}`"
                    >
                      {{ formatCondTs(cond.trigger_ts) || (isConditionRejected(cond.state) ? '触价后被拒' : '等待突破触价') }}
                    </span>
                  </div>
                </div>
              </div>
            </div>

            <div class="cond-footer">
              <n-tooltip v-if="cond.note" trigger="hover" placement="top" :style="{ maxWidth: '420px' }">
                <template #trigger>
                  <div class="cond-note-banner" :class="isWarningNote(cond.note) ? 'is-warning' : 'is-info'">
                    <n-icon :component="isWarningNote(cond.note) ? AlertTriangle : InfoCircle" class="note-icon" />
                    <div class="note-content">
                      <span class="note-tag">{{ getNoteCategory(cond.note) }}</span>
                      <span class="note-text">{{ cond.chase_rejection_note?.text ?? formatNoteText(cond.note) }}</span>
                    </div>
                  </div>
                </template>
                <div class="note-tooltip-box">
                  <div class="note-tooltip-header">
                    <span class="note-tooltip-badge" :class="isWarningNote(cond.note) ? 'is-warning' : 'is-info'">
                      {{ getNoteCategory(cond.note) }}
                    </span>
                    <span class="note-tooltip-title">{{ cond.chase_rejection_note?.text ?? formatNoteText(cond.note) }}</span>
                  </div>
                  <div class="note-tooltip-body">{{ cond.chase_rejection_note?.tooltip ?? getNoteTooltip(cond.note) }}</div>
                </div>
              </n-tooltip>
              <div v-else class="cond-footer-spacer" />

              <div v-if="!cond.display_only" class="cond-actions">
                <n-button
                  v-if="cond.state === 'WaitingConfirm' || cond.state === 'waiting_confirm'"
                  type="primary"
                  size="small"
                  :disabled="trader.tradeStale"
                  @click="trader.confirmCondition(cond.id)"
                >
                  <template #icon><n-icon :component="CircleCheck" /></template>
                  立即确认开仓
                </n-button>
                <n-tooltip trigger="hover" placement="top" :style="{ maxWidth: '320px' }">
                  <template #trigger>
                    <span class="cond-btn-wrapper">
                      <n-button
                        size="small"
                        secondary
                        :type="isConditionClosing(cond.state) ? 'default' : 'error'"
                        :disabled="isConditionClosing(cond.state)"
                        @click="trader.cancelCondition(cond.id)"
                      >
                        <template #icon>
                          <n-icon :component="isConditionClosing(cond.state) ? ShieldCheck : CircleX" />
                        </template>
                        {{ isConditionClosing(cond.state) ? '平仓执行中' : '取消剩余开仓' }}
                      </n-button>
                    </span>
                  </template>
                  {{ isConditionClosing(cond.state)
                    ? '持仓已进入自动平仓阶段，开仓已全部完成，无需取消开仓。系统正按退出策略执行清仓委托。'
                    : '撤销该条件单未成交的剩余开仓委托，已成交持仓将继续受平仓策略保护。' }}
                </n-tooltip>
              </div>
            </div>
          </div>

          <div v-if="conditionPageCount > 1" class="condition-pool-footer">
            <span class="condition-pool-range font-num">
              {{ conditionRange.start }}–{{ conditionRange.end }} / 共 {{ trader.conditionPool.length }} 条
            </span>
            <n-pagination
              :page="conditionPage"
              :page-size="conditionPageSize"
              :item-count="trader.conditionPool.length"
              @update:page="onConditionPageChange"
            />
          </div>
        </div>
      </section>

      <section v-else-if="trader.activeTab === 'orders'" class="tab-pane">
        <div class="orders-toolbar">
          <span>报单记录 · 共 {{ trader.executionOrdersTotal }} 条（包含未成交、撤销与拒单）</span>
          <n-button size="small" :loading="trader.executionOrdersLoading" @click="trader.loadExecutionOrders()">
            <template #icon><n-icon :component="Refresh" /></template>
            刷新
          </n-button>
        </div>
        <div v-if="trader.executionOrdersError" class="cond-note">{{ trader.executionOrdersError }}</div>
        <n-spin :show="trader.executionOrdersLoading">
          <div v-if="!trader.executionOrders.length && !trader.executionOrdersLoading" class="empty-holder">
            <n-empty :description="trader.executionOrdersError ? '暂时无法读取报单记录，请刷新重试' : '暂无报单记录'" />
          </div>
          <div class="history-list">
            <div
              v-for="order in trader.executionOrders"
              :key="`${order.trading_day}-${order.request.order_ref}`"
              v-memo="[order, tradeRevision(order), revisionByKey, revisionLabels]"
              class="cond-card"
            >
              <div class="cond-head">
                <div class="head-left">
                  <span class="inst-name">{{ getInstrumentName(order.request.instrument_id) }}</span>
                  <span class="inst-code font-num">({{ order.request.instrument_id }})</span>
                  <n-button size="small" text type="info" :disabled="!revisionByKey.has(tradeRevision(order))"
                    @click="openRevisions(tradeRevision(order))">
                    {{ revisionLabels[tradeRevision(order)] || '版本待核' }}
                  </n-button>
                  <n-tag
                    :type="order.request.direction === 'buy' ? 'error' : 'success'"
                    size="small"
                    round
                  >
                    {{ order.request.direction === 'buy' ? '买入' : '卖出' }}{{ formatOffset(order.request.offset) }}
                  </n-tag>
                  <span v-if="order.action_at" class="order-time font-num">
                    {{ formatOrderActionTime(order.action_at) }}
                  </span>
                </div>
                <n-tag size="small">
                  {{ orderLabel(order.phase) }}
                </n-tag>
                <n-tag v-if="order.execution_assessment" size="small" :type="assessmentBadge(order).type">
                  {{ assessmentBadge(order).text }}
                </n-tag>
                <n-button size="tiny" text type="primary"
                  @click="openAssessmentModal('order', order, order.request.order_ref, order.request.instrument_id)">
                  修改归因
                </n-button>
              </div>
              <div class="cond-body">
                <div>委托 {{ order.request.volume }} 手 @ {{ fmtPrice(order.request.price) }} · 柜台成交 {{ order.filled }} 手</div>
                <div class="order-meta font-num">
                  <span v-if="order.action_at">时间 {{ formatOrderActionTime(order.action_at) }} · </span>
                  <span>交易日 {{ order.trading_day }}</span>
                  <span> · 报单号 {{ order.request.order_ref }}</span>
                </div>
                <div v-if="order.note" class="cond-note">{{ order.note }}</div>
              </div>
            </div>
          </div>
        </n-spin>
        <n-pagination class="orders-pagination" :page="trader.executionOrdersPage"
          :page-size="trader.executionOrdersPageSize" :item-count="trader.executionOrdersTotal"
          :disabled="trader.executionOrdersLoading" @update:page="trader.loadExecutionOrders" />
      </section>

      <!-- C. 真实成交平仓流水标签页 -->
      <section v-else-if="trader.activeTab === 'history'" class="tab-pane">
        <div v-if="trader.historyError" class="empty-holder">请先重新同步历史流水</div>
        <div v-else-if="trader.detailError" class="empty-holder">
          {{ trader.detailError }} <n-button size="small" @click="trader.loadHistoryDetails(historySlice)">重新加载明细</n-button>
        </div>
        <div v-else-if="trader.historyLoading || trader.detailLoading" class="empty-holder">正在加载平仓流水…</div>
        <div v-else-if="!versionFilteredHistory.length" class="empty-holder">
          <n-empty :description="trader.filterDate ? `${trader.filterDate} 暂无平仓流水记录` : '暂无符合筛选条件的真实平仓成交记录'">
            <template v-if="trader.filterDate || trader.filterReason || historyVersion" #extra>
              <n-button
                size="small"
                secondary
                type="primary"
                @click="clearHistoryFilters"
              >
                清除筛选条件
              </n-button>
            </template>
          </n-empty>
        </div>

        <div v-else class="history-list">
          <div
            v-for="rec in paginatedHistory"
            :key="rec.id"
            v-memo="[rec, rec.user_note, rec.exit_reason, isHistoryExpanded(rec.id), isPaper, feeSourceLabel,
              revisionByKey, revisionLabels, trader.conditionMap[rec.condition_order_id]]"
            class="history-card"
            :class="rec.r_multiple > 0 ? 'hist-win' : rec.r_multiple < 0 ? 'hist-loss' : 'hist-breakeven'"
          >
            <div class="hist-card-head" @click="onCardHeadClick($event, () => toggleHistoryCard(rec.id))">
              <div class="head-left">
                <span class="hist-inst">{{ getInstrumentName(rec.instrument_id) }}</span>
                <span class="hist-code font-num">({{ rec.instrument_id }})</span>
                <button
                  type="button"
                  class="rev-pill"
                  :class="{ 'is-clickable': revisionByKey.has(tradeRevision(rec)) }"
                  :disabled="!revisionByKey.has(tradeRevision(rec))"
                  @click="openRevisions(tradeRevision(rec))"
                >
                  {{ revisionLabels[tradeRevision(rec)] || '版本待核' }}
                </button>
                <span class="hist-dir" :class="rec.direction === 'up' ? 'is-up' : 'is-down'">
                  {{ dirLabel(rec.direction) }} {{ rec.volume }} 手
                </span>
                <n-tag
                  size="small"
                  :type="exitReasonBadge(rec.exit_reason).type"
                >
                  {{ exitReasonBadge(rec.exit_reason).text }}
                </n-tag>
                <n-tag
                  v-if="(rec.execution_assessment?.execution_class || 'normal') !== 'normal' || rec.execution_assessment?.evaluation_status === 'excluded'"
                  size="small"
                  :type="assessmentBadge(rec).type"
                >
                  {{ assessmentBadge(rec).text }} · {{ rec.execution_assessment?.evaluation_status === 'excluded' ? '不计评估' : '计入评估' }}
                </n-tag>
                <!-- 关联预警信号标签 (点击直达主窗口K线复盘打点) -->
                <n-tag
                  v-if="trader.resolveEventId(rec)"
                  size="small"
                  type="info"
                  round
                  class="signal-badge-btn"
                  @click="openHistoryChart(rec.symbol, trader.resolveEventId(rec))"
                >
                  <template #icon><n-icon :component="Bolt" /></template>
                  Event #{{ trader.resolveEventId(rec) }}
                  <n-icon :component="ExternalLink" size="12" style="margin-left: 3px" />
                </n-tag>
                <span
                  v-if="trader.resolveScore(rec) != null || trader.resolveV3Score(rec) != null"
                  class="score-badge"
                >
                  <template v-if="trader.resolveScore(rec) != null">评分 {{ trader.resolveScore(rec)?.toFixed(2) }}</template>
                  <span v-if="trader.resolveScore(rec) != null && trader.resolveV3Score(rec) != null" class="score-sep">|</span>
                  <span
                    v-if="trader.resolveV3Score(rec) != null"
                    class="score-v3"
                    :class="{ 'is-mid-favorable': trader.resolveV3MidFavorable(rec) }"
                  >V3 {{ trader.resolveV3Score(rec)?.toFixed(1) }}</span>
                </span>
              </div>

              <div class="head-right history-pnl-values font-num">
                <span class="head-exit-ts" title="平仓时间">{{ formatTradeDateTime(rec.exit_ts) }}</span>
                <n-tooltip v-if="!isPaper" trigger="hover" placement="top-end">
                  <template #trigger>
                    <span
                      v-if="rec.fee_reconciliation?.commission_cents != null || rec.fee_reconciliation?.net_pnl_cents != null"
                      class="pnl-amount pnl-tip-trigger"
                      :class="rec.fee_reconciliation?.net_pnl_cents == null ? '' : rec.fee_reconciliation.net_pnl_cents >= 0 ? 'is-up' : 'is-down'"
                    >
                      {{ netMoney(rec.fee_reconciliation?.net_pnl_cents) }}
                    </span>
                    <span
                      v-else
                      class="pnl-amount pnl-tip-trigger"
                      :class="getTradeRecordPnl(rec) >= 0 ? 'is-up' : 'is-down'"
                    >
                      {{ formatPnlAmount(getTradeRecordPnl(rec), { decimals: 2 }) }}
                      <n-icon :component="Clock" size="13" class="fee-pending-icon" />
                    </span>
                  </template>
                  <div class="fee-tooltip-box">
                    <div class="fee-tip-row"><span>毛盈亏</span><span>{{ formatPnlAmount(getTradeRecordPnl(rec), { decimals: 2 }) }}</span></div>
                    <div class="fee-tip-row"><span>总手续费</span><span>{{ feeMoney(rec.fee_reconciliation?.commission_cents) }}</span></div>
                    <div class="fee-tip-row"><span>开仓分摊 / 平仓</span><span>{{ feeMoney(rec.fee_reconciliation?.open_fee_cents) }} / {{ feeMoney(rec.fee_reconciliation?.close_fee_cents) }}</span></div>
                    <div class="fee-tip-row"><span>净盈亏</span><span>{{ netMoney(rec.fee_reconciliation?.net_pnl_cents) }}</span></div>
                    <div class="fee-tip-row"><span>结算状态</span><span>{{ settlementStatus(rec) }} · {{ settlementDay(rec) }}</span></div>
                  </div>
                </n-tooltip>
                <span v-else class="pnl-amount" :class="getTradeRecordPnl(rec) >= 0 ? 'is-up' : 'is-down'">
                  {{ formatPnlAmount(getTradeRecordPnl(rec), { decimals: 2 }) }}
                </span>
                <span class="pnl-r" :class="rec.r_multiple >= 0 ? 'is-up' : 'is-down'">
                  {{ formatRMultiple(rec.r_multiple) }}
                </span>
              </div>
            </div>

            <div v-if="isHistoryExpanded(rec.id)" class="hist-card-body">
              <!-- 全流程执行时间线 (预警拟定 -> 突破开仓 -> 动态平仓) -->
              <div class="hist-full-timeline">
                <!-- 阶段1: 预警拟定 -->
                <div class="timeline-node node-warning">
                  <div class="node-title">
                    <span class="node-badge">1. 预警拟定</span>
                    <span class="node-ts font-num">{{ trader.resolveWarningBarTs(rec) || '—' }}</span>
                  </div>
                  <div class="node-content">
                    <div class="node-field">
                      <span class="field-lbl">触价触发时间</span>
                      <span class="field-val font-num">{{ trader.resolveTriggerTs(rec) || '已触发' }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">计划突破入场</span>
                      <span class="field-val font-num highlight-planned">{{ fmtPrice(trader.resolvePlannedEntryPrice(rec) ?? rec.fill_price) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">初始硬止损</span>
                      <span class="field-val font-num text-danger">{{ fmtPrice(trader.resolveInitialStopPrice(rec) ?? rec.initial_stop_price) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">理论形态目标</span>
                      <span class="field-val font-num text-success">{{ fmtPrice(trader.resolveTargetPrice(rec) ?? rec.target_price) }}</span>
                    </div>
                  </div>
                </div>

                <div class="timeline-connector">➔</div>

                <!-- 阶段2: 突破开仓 -->
                <div class="timeline-node node-open">
                  <div class="node-title">
                    <span class="node-badge">2. 突破开仓</span>
                    <span class="node-ts font-num">{{ formatTradeDateTime(rec.open_ts) }}</span>
                  </div>
                  <div class="node-content">
                    <div v-if="trader.resolveOrderInsertTs(rec)" class="node-field">
                      <span class="field-lbl">报单委托时间</span>
                      <span class="field-val font-num">{{ trader.resolveOrderInsertTs(rec) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">实际成交时间</span>
                      <span class="field-val font-num">{{ formatTradeDateTime(rec.open_ts) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">实际成交均价</span>
                      <span class="field-val font-num highlight-fill">{{ fmtPrice(rec.fill_price) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">入场执行滑点</span>
                      <span
                        v-if="getSlippageInfo(rec.fill_price, trader.resolvePlannedEntryPrice(rec), rec.direction, rec.instrument_id)"
                        class="field-val font-num"
                        :class="getSlippageInfo(rec.fill_price, trader.resolvePlannedEntryPrice(rec), rec.direction, rec.instrument_id)?.isAdverse ? 'slip-adverse' : 'slip-favorable'"
                      >
                        {{ getSlippageInfo(rec.fill_price, trader.resolvePlannedEntryPrice(rec), rec.direction, rec.instrument_id)?.label }}
                      </span>
                      <span v-else class="field-val font-num text-muted">零滑点</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">实际 1R 风险</span>
                      <span class="field-val font-num">{{ rec.risk.toFixed(1) }} 点</span>
                    </div>
                  </div>
                </div>

                <div class="timeline-connector">➔</div>

                <!-- 阶段3: 动态平仓 -->
                <div class="timeline-node node-exit">
                  <div class="node-title">
                    <span class="node-badge">3. 动态平仓</span>
                    <span class="node-ts font-num">{{ formatTradeDateTime(rec.exit_ts) }}</span>
                  </div>
                  <div class="node-content">
                    <div class="node-field">
                      <span class="field-lbl">实际平仓时间</span>
                      <span class="field-val font-num">{{ formatTradeDateTime(rec.exit_ts) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">实际平仓价格</span>
                      <span class="field-val font-num font-bold">{{ fmtPrice(rec.exit_price) }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">平仓触发原因</span>
                      <span class="field-val exit-reason-text">{{ exitReasonBadge(rec.exit_reason).text }}</span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">平仓点数与 R 倍数</span>
                      <span class="field-val font-num font-bold" :class="rec.realized_pnl_pts >= 0 ? 'is-up' : 'is-down'">
                        {{ formatPnlPoints(rec.realized_pnl_pts) }} ({{ formatRMultiple(rec.r_multiple) }})
                      </span>
                    </div>
                    <div class="node-field">
                      <span class="field-lbl">持仓耗时</span>
                      <span class="field-val font-num">{{ rec.bars_held }} 根K线</span>
                    </div>
                  </div>
                </div>
              </div>

              <!-- 底部博弈关键指标: 仅针对真正的升级前归档历史记录展示 -->
              <pre v-if="rec.signal_evidence?.origin === 'pre-v3-archive'" style="white-space:pre-wrap;font-size:11px;max-height:180px;overflow:auto">原始信号依据（升级前归档）{{ JSON.stringify(rec.signal_evidence.signal, null, 2) }}</pre>
              <div class="hist-meta">
                <span>合约乘数 {{ getSymbolMultiplier(rec.instrument_id) || "待核验" }} 元/点</span>
                <span>持仓 {{ rec.bars_held }} 根K线</span>
                <span class="mfe-tag">最大有利 MFE +{{ rec.max_mfe_r.toFixed(2) }}R</span>
                <span class="mae-tag">最大不利 MAE {{ rec.max_mae_r.toFixed(2) }}R</span>
                <button
                  v-if="trader.resolveEventId(rec)"
                  class="chart-jump-link"
                  @click="openHistoryChart(rec.symbol, trader.resolveEventId(rec))"
                >
                  <n-icon :component="Eye" size="13" /> 在行情图表中复盘
                </button>
                <n-button
                  size="tiny"
                  quaternary
                  style="margin-left: auto; color: #64748b;"
                  @click="openAssessmentModal('trade', rec, rec.id, rec.instrument_id)"
                >
                  执行归因
                </n-button>
                <n-button
                  size="tiny"
                  quaternary
                  type="primary"
                  @click="openEditNoteModal(rec)"
                >
                  <template #icon><n-icon :component="Pencil" /></template>
                  {{ rec.user_note ? '修改说明' : '补充说明' }}
                </n-button>
              </div>

              <!-- 复盘备注展示区 -->
              <div v-if="rec.user_note" class="hist-user-note">
                <span class="note-lbl">📝 复盘说明:</span>
                <span class="note-txt">{{ rec.user_note }}</span>
              </div>
            </div>
          </div>

          <!-- 平仓流水分页栏 -->
          <div class="history-pagination-bar">
            <div class="history-pagination-info">
              共 <span class="font-num font-bold">{{ versionFilteredHistory.length }}</span> 条平仓成交
              <template v-if="trader.filterDate">
                · 日期: <span class="font-num font-bold filter-tag-text">{{ trader.filterDate }}</span>
              </template>
              <template v-if="trader.filterReason">
                · 原因: <span class="font-bold filter-tag-text">{{ getExitReasonLabel(trader.filterReason) }}</span>
              </template>
              · 筛选毛盈亏
              <span
                class="font-num font-bold"
                :class="filteredTotalPnl >= 0 ? 'is-up' : 'is-down'"
              >
                {{ formatPnlAmount(filteredTotalPnl, { decimals: 2 }) }}
              </span>
              <template v-if="!isPaper">
                · 手续费 <span class="font-num">{{ feeMoney(filteredFees.commission_cents) }}</span>
                · 已对账净盈亏 <span class="font-num font-bold">{{ netMoney(filteredFees.net_pnl_cents) }}</span>
                · 已对账 {{ filteredFees.confirmed_count }} / {{ filteredFees.total_count }} 笔
              </template>
            </div>

            <n-pagination
              v-model:page="historyPage"
              v-model:page-size="historyPageSize"
              :item-count="versionFilteredHistory.length"
              show-size-picker
              :page-sizes="[20, 50, 100]"
              size="medium"
            />
          </div>
        </div>
      </section>
      </template>
    </main>

    <!-- 底部全局状态栏（系统遥测与柜台心跳下沉，释放顶部可视空间） -->
    <footer v-if="trader.viewMode === 'instance'" class="global-status-bar" aria-label="系统运行状态">
      <div class="status-bar-left">
        <span class="live-status-pill" :class="trader.bridgeOnline ? 'is-online' : 'is-offline'"
          title="此处表示柜台通信状态；行情链路详情请点击顶部行情胶囊查看。">
          <span class="status-indicator-dot" />
          {{ trader.bridgeOnline ? '柜台通信正常' : '柜台通信中断' }}
        </span>
        <span class="status-bar-item font-num">
          柜台更新: {{ formatAccountUpdateTime(trader.account?.updated_at) }}
        </span>
        <span class="status-bar-sep">|</span>
        <span class="status-bar-item font-num">
          交易日: {{ trader.account?.trading_day || trader.health?.trading_day || '—' }}
        </span>
      </div>
      <div class="status-bar-right">
        <span v-if="trader.marketHealth?.route" class="status-bar-item font-num">
          行情路由: {{ trader.marketHealth.route.down ? '断流' : (trader.marketHealth.route.state || '—') }}
          ({{ trader.marketHealth.route.source?.toUpperCase() }}{{ trader.marketHealth.route.port ? ` ${trader.marketHealth.route.port}` : '' }})
        </span>
        <span v-if="trader.currentStrategy" class="status-bar-item font-num">
          · {{ trader.currentStrategy.strategy_id }} V{{ trader.currentStrategy.code_version }}
        </span>
      </div>
    </footer>

    <n-modal v-model:show="showRevisionHistory" preset="card" title="策略变更历史"
      style="width: 720px; max-width: 94vw;">
      <StrategyRevisionPanel :rows="revisionRows" :labels="revisionLabels" :stats="revisionStats"
        :active-key="activeRevisionKey" :focus-key="focusedRevision" @history="openRevisionTrades" />
    </n-modal>

    <!-- 主观手动平仓弹窗 -->
    <n-modal
      v-model:show="showManualCloseModal"
      preset="card"
      title="主观手动平仓"
      style="width: 480px; max-width: 92vw; border-radius: 12px;"
      :header-style="{ padding: '16px 20px 12px', borderBottom: '1px solid #f1f5f9' }"
      :content-style="{ padding: '16px 20px 20px' }"
      :bordered="false"
      size="medium"
    >
      <div v-if="manualCloseTarget" class="manual-close-form manual-close-modal-body">
        <div class="modal-info-bar">
          <div class="info-left">
            <span class="info-name">{{ getInstrumentName(manualCloseTarget.instrument_id) }}</span>
            <span class="info-code">{{ manualCloseTarget.instrument_id }}</span>
            <n-tag
              size="small"
              round
              :bordered="false"
              :type="manualCloseTarget.direction === 'buy' || manualCloseTarget.direction === 'up' ? 'error' : 'success'"
            >
              {{ dirLabel(manualCloseTarget.direction) }}
            </n-tag>
          </div>
          <span class="info-hold-pill">在手 {{ manualCloseMaxVolume }} 手</span>
        </div>

        <div class="form-row">
          <label class="form-lbl">平仓手数</label>
          <div class="form-field flex-row">
            <n-input-number
              v-model:value="manualCloseVolume"
              :min="1"
              :max="manualCloseMaxVolume"
              size="medium"
              style="width: 148px;"
            />
            <template v-if="manualCloseMaxVolume > 1">
              <button
                type="button"
                class="quick-vol-btn"
                :class="{ 'is-active': manualCloseVolume === 1 }"
                @click="manualCloseVolume = 1"
              >
                平 1 手
              </button>
              <button
                type="button"
                class="quick-vol-btn is-warning"
                :class="{ 'is-active': manualCloseVolume === manualCloseMaxVolume }"
                @click="manualCloseVolume = manualCloseMaxVolume"
              >
                全部平仓
              </button>
            </template>
            <span v-else class="vol-hint">当前仅持仓 1 手</span>
          </div>
        </div>

        <div class="form-row">
          <label class="form-lbl">出场原因</label>
          <div class="form-field">
            <div class="reason-chip-grid" role="radiogroup" aria-label="出场原因">
              <button
                v-for="tag in manualCloseReasonTags"
                :key="tag"
                type="button"
                role="radio"
                :aria-checked="manualCloseReasonTag === tag"
                class="reason-chip"
                :class="{ 'is-active': manualCloseReasonTag === tag }"
                @click="manualCloseReasonTag = tag"
              >
                {{ tag }}
              </button>
            </div>
          </div>
        </div>

        <div class="form-row">
          <label class="form-lbl">详细说明</label>
          <div class="form-field">
            <n-input
              v-model:value="manualCloseNote"
              type="textarea"
              placeholder="可输入具体复盘思考或操作原因（如：周末避险、盘面异动等）..."
              :autosize="{ minRows: 3, maxRows: 5 }"
            />
          </div>
        </div>

        <div class="modal-actions modal-actions-divider">
          <n-button size="medium" @click="showManualCloseModal = false">取消</n-button>
          <n-button
            size="medium"
            type="warning"
            :loading="manualCloseSubmitting"
            @click="handleConfirmManualClose"
          >
            确认平仓
          </n-button>
        </div>
      </div>
    </n-modal>

    <!-- 编辑流水复盘说明弹窗 -->
    <n-modal
      v-model:show="showEditNoteModal"
      preset="card"
      title="修改平仓流水说明"
      style="width: 480px; max-width: 90vw;"
      :bordered="false"
      size="medium"
    >
      <div v-if="editNoteTarget" class="manual-close-form">
        <div class="modal-info-bar">
          <span class="info-name">{{ getInstrumentName(editNoteTarget.instrument_id) }}</span>
          <span class="info-code">({{ editNoteTarget.instrument_id }})</span>
          <span>成交: {{ fmtPrice(editNoteTarget.exit_price) }} ({{ formatPnlPoints(editNoteTarget.realized_pnl_pts) }})</span>
        </div>

        <div class="form-row">
          <label class="form-lbl">平仓标签：</label>
          <div class="form-field">
            <n-select
              v-model:value="editNoteReason"
              :options="exitReasonOptions.filter(o => o.value)"
              size="small"
            />
          </div>
        </div>

        <div class="form-row">
          <label class="form-lbl">执行归因：</label>
          <div class="form-field">
            <n-select v-model:value="editExecutionClass" :options="executionClassOptions" size="small" />
          </div>
        </div>

        <div class="form-row">
          <label class="form-lbl">策略评估：</label>
          <div class="form-field">
            <n-select v-model:value="editEvaluationStatus" :options="evaluationOptions" size="small" />
          </div>
        </div>

        <div v-if="editExecutionClass === 'infrastructure_incident'" class="form-row">
          <label class="form-lbl">关联事故：</label>
          <div class="form-field">
            <n-select v-model:value="editIncidentId" :options="incidentFilterOptions.filter(option => option.value)"
              size="small" placeholder="请选择事故记录" />
          </div>
        </div>

        <div class="form-row">
          <label class="form-lbl">归因说明：</label>
          <div class="form-field">
            <n-input v-model:value="editAssessmentNote" placeholder="说明为何纳入或排除策略评估" />
          </div>
        </div>

        <div class="form-row">
          <label class="form-lbl">复盘说明：</label>
          <div class="form-field">
            <n-input
              v-model:value="editNoteContent"
              type="textarea"
              placeholder="输入该笔交易的复盘总结或操作原因..."
              :rows="3"
            />
          </div>
        </div>

        <div class="modal-actions">
          <n-button @click="showEditNoteModal = false">取消</n-button>
          <n-button
            type="primary"
            :loading="editNoteSubmitting"
            @click="handleConfirmEditNote"
          >
            保存说明
          </n-button>
        </div>
      </div>
    </n-modal>

    <n-modal v-model:show="showIncidentModal" preset="card" title="登记执行事故"
      style="width: 760px; max-width: 94vw;" :bordered="false" size="medium">
      <div class="manual-close-form">
        <div class="form-row">
          <label class="form-lbl">事故标题：</label>
          <div class="form-field"><n-input v-model:value="incidentTitle" placeholder="例如：SimNow 夜盘服务异常" /></div>
        </div>
        <div class="form-row">
          <label class="form-lbl">开始时间：</label>
          <div class="form-field"><input v-model="incidentStartedAt" class="native-datetime" type="datetime-local" /></div>
        </div>
        <div class="form-row">
          <label class="form-lbl">结束时间：</label>
          <div class="form-field"><input v-model="incidentEndedAt" class="native-datetime" type="datetime-local" /></div>
        </div>
        <div class="form-row">
          <label class="form-lbl">事故说明：</label>
          <div class="form-field"><n-input v-model:value="incidentNote" type="textarea" :rows="2"
            placeholder="记录柜台、网络或服务器异常现象" /></div>
        </div>
        <div class="modal-actions incident-preview-actions">
          <n-button :loading="incidentSubmitting" @click="previewIncidentTargets">按时间预选受影响记录</n-button>
          <span class="text-muted">最终只修改下面明确勾选的记录。</span>
        </div>
        <div class="incident-targets">
          <section>
            <strong>在手持仓（{{ selectedIncidentPositionIds.length }}）</strong>
            <label v-for="position in incidentPositionCandidates" :key="position.id" class="incident-target-row">
              <input type="checkbox" :checked="selectedIncidentPositionIds.includes(position.id)"
                @change="toggleTarget(selectedIncidentPositionIds, position.id, ($event.target as HTMLInputElement).checked)" />
              {{ position.instrument_id }} · {{ position.volume }}手 · {{ formatTradeDateTime(position.open_ts) }}
            </label>
          </section>
          <section>
            <strong>平仓成交（{{ selectedIncidentTradeIds.length }}）</strong>
            <label v-for="trade in incidentTradeCandidates" :key="trade.id" class="incident-target-row">
              <input type="checkbox" :checked="selectedIncidentTradeIds.includes(trade.id)"
                @change="toggleTarget(selectedIncidentTradeIds, trade.id, ($event.target as HTMLInputElement).checked)" />
              {{ trade.instrument_id }} · {{ trade.volume }}手 · {{ formatTradeDateTime(trade.exit_ts) }} · {{ formatPnlAmount(getTradeRecordPnl(trade), { decimals: 2 }) }}
            </label>
          </section>
          <section>
            <strong>执行委托（{{ selectedIncidentOrderRefs.length }}）</strong>
            <label v-for="order in incidentOrderCandidates.filter(row =>
              row.action_at >= (incidentWindow()?.start || Number.MAX_SAFE_INTEGER) &&
              row.action_at <= (incidentWindow()?.end || Number.MIN_SAFE_INTEGER) && !row.execution_assessment?.incident_id)"
              :key="order.request.order_ref" class="incident-target-row">
              <input type="checkbox" :checked="selectedIncidentOrderRefs.includes(order.request.order_ref)"
                @change="toggleTarget(selectedIncidentOrderRefs, order.request.order_ref, ($event.target as HTMLInputElement).checked)" />
              {{ order.request.instrument_id }} · {{ order.request.order_ref }} · {{ formatOrderActionTime(order.action_at) }}
            </label>
          </section>
        </div>
        <div class="modal-actions">
          <n-button @click="showIncidentModal = false">取消</n-button>
          <n-button type="warning" :loading="incidentSubmitting" @click="submitExecutionIncident">确认归档并排除评估</n-button>
        </div>
      </div>
    </n-modal>

    <n-modal v-model:show="showAssessmentModal" preset="card" title="修改执行归因"
      style="width: 500px; max-width: 92vw;" :bordered="false" size="medium">
      <div v-if="assessmentTarget" class="manual-close-form">
        <div class="modal-info-bar">
          <span class="info-name">{{ assessmentTarget.label }}</span>
          <span class="info-code">{{ assessmentTarget.kind }} · {{ assessmentTarget.id }}</span>
        </div>
        <div class="form-row">
          <label class="form-lbl">执行归因：</label>
          <div class="form-field"><n-select v-model:value="targetExecutionClass" :options="executionClassOptions" /></div>
        </div>
        <div class="form-row">
          <label class="form-lbl">策略评估：</label>
          <div class="form-field"><n-select v-model:value="targetEvaluationStatus" :options="evaluationOptions" /></div>
        </div>
        <div v-if="targetExecutionClass === 'infrastructure_incident'" class="form-row">
          <label class="form-lbl">关联事故：</label>
          <div class="form-field"><n-select v-model:value="targetIncidentId"
            :options="incidentFilterOptions.filter(option => option.value)" placeholder="请选择事故记录" /></div>
        </div>
        <div class="form-row">
          <label class="form-lbl">归因说明：</label>
          <div class="form-field"><n-input v-model:value="targetAssessmentNote" type="textarea" :rows="2" /></div>
        </div>
        <div class="modal-actions">
          <n-button @click="showAssessmentModal = false">取消</n-button>
          <n-button type="primary" :loading="assessmentSubmitting" @click="submitTargetAssessment">保存归因</n-button>
        </div>
      </div>
    </n-modal>
  </div>
</template>

<style scoped>
/* ==========================================================================
   策略配置与版本元信息横条 (Strategy Meta Bar)
   ========================================================================== */
.strategy-meta-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  padding: 5px 10px;
  margin-bottom: 8px;
  transition: all 0.15s ease-in-out;
}

.strategy-meta-bar:hover {
  border-color: #cbd5e1;
  background: #f1f5f9;
}

.strat-meta-main {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 8px;
}

.strat-title-tag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  font-weight: 700;
  color: #334155;
  background: #e2e8f0;
  padding: 2px 7px;
  border-radius: 4px;
  letter-spacing: 0.2px;
}

.strat-version-badge {
  display: inline-flex;
  align-items: center;
  font-size: 11px;
  font-weight: 600;
  color: #1d4ed8;
  background: #eff6ff;
  border: 1px solid #bfdbfe;
  padding: 2px 8px;
  border-radius: 4px;
  line-height: 1.3;
}

.strat-params-group {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}

.strat-param-chip {
  display: inline-flex;
  align-items: center;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  color: #475569;
  font-size: 11px;
  font-weight: 500;
  padding: 2px 7px;
  border-radius: 4px;
  line-height: 1.35;
  white-space: nowrap;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.02);
}

.strat-old-alert {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  font-weight: 600;
  color: #b45309;
  background: #fef3c7;
  border: 1px solid #fde68a;
  padding: 2px 8px;
  border-radius: 4px;
  animation: pulse-warn 2.5s infinite ease-in-out;
}

@keyframes pulse-warn {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.8; }
}

.strat-history-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  background: #ffffff;
  border: 1px solid #cbd5e1;
  color: #2563eb;
  font-size: 11px;
  font-weight: 600;
  padding: 3px 9px;
  border-radius: 4px;
  cursor: pointer;
  transition: all 0.15s ease-in-out;
  white-space: nowrap;
}

.strat-history-btn:hover {
  background: #eff6ff;
  border-color: #3b82f6;
  color: #1d4ed8;
  box-shadow: 0 1px 3px rgba(37, 99, 235, 0.15);
}

/* ==========================================================================
   平仓执行进度监控卡片 (Close Progress Monitor Card)
   ========================================================================== */
.close-monitor-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  background: #ffffff;
  border: 1px solid #bfdbfe;
  border-left: 4px solid #3b82f6;
  border-radius: 6px;
  padding: 7px 12px;
  margin-bottom: 8px;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.04);
  transition: all 0.2s ease-in-out;
}

.close-monitor-card.is-info {
  background: #f8fafc;
  border-color: #cbd5e1;
  border-left-color: #3b82f6;
}

.close-monitor-card.is-warning {
  background: #fffdf5;
  border-color: #fde68a;
  border-left-color: #f59e0b;
}

.close-monitor-card.is-error {
  background: #fef8f8;
  border-color: #fecaca;
  border-left-color: #ef4444;
}

.close-monitor-card.is-success {
  background: #f6fdf9;
  border-color: #bbf7d0;
  border-left-color: #10b981;
}

.close-card-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
}

.close-card-title-group {
  display: flex;
  align-items: center;
  gap: 7px;
}

.close-status-icon-box {
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.close-pulse-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: #3b82f6;
  box-shadow: 0 0 0 rgba(59, 130, 246, 0.4);
  animation: close-pulse 1.8s infinite ease-in-out;
}

@keyframes close-pulse {
  0% { transform: scale(0.9); box-shadow: 0 0 0 0 rgba(59, 130, 246, 0.6); }
  70% { transform: scale(1.1); box-shadow: 0 0 0 5px rgba(59, 130, 246, 0); }
  100% { transform: scale(0.9); box-shadow: 0 0 0 0 rgba(59, 130, 246, 0); }
}

.close-card-title {
  font-size: 12px;
  font-weight: 700;
  color: #0f172a;
  letter-spacing: 0.2px;
}

.close-state-badge {
  display: inline-flex;
  align-items: center;
  font-size: 11px;
  font-weight: 600;
  padding: 1px 7px;
  border-radius: 4px;
}

.badge-info {
  background: #eff6ff;
  color: #1d4ed8;
  border: 1px solid #bfdbfe;
}

.badge-warning {
  background: #fef3c7;
  color: #b45309;
  border: 1px solid #fde68a;
}

.badge-error {
  background: #fee2e2;
  color: #b91c1c;
  border: 1px solid #fca5a5;
}

.badge-success {
  background: #dcfce7;
  color: #15803d;
  border: 1px solid #86efac;
}

.close-stats-chips {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.close-stat-chip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 11px;
  color: #475569;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  padding: 2px 7px;
  border-radius: 4px;
  line-height: 1.3;
}

.close-stat-chip.chip-remaining strong {
  color: #dc2626;
  font-weight: 700;
}

.close-stat-chip.chip-reserved strong {
  color: #2563eb;
  font-weight: 700;
}

.close-stat-chip.chip-unreserved strong {
  color: #475569;
  font-weight: 700;
}

.close-stat-chip.chip-unreserved.is-warn {
  border-color: #fde68a;
  background: #fffbeb;
}

.close-stat-chip.chip-unreserved.is-warn strong {
  color: #d97706;
}

.close-card-actions {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.close-offline-warning {
  font-size: 11px;
  color: #b45309;
  background: #fef3c7;
  border: 1px solid #fde68a;
  padding: 1px 6px;
  border-radius: 3px;
}

.close-dismiss-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: none;
  background: transparent;
  color: #94a3b8;
  border-radius: 4px;
  cursor: pointer;
  transition: all 0.15s ease-in-out;
}

.close-dismiss-btn:hover {
  background: #e2e8f0;
  color: #334155;
}

.close-card-content {
  font-size: 12px;
}

.close-message-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 2px 0;
  color: #334155;
}

.close-message-row.is-error {
  color: #b91c1c;
}

.close-message-row.is-success {
  color: #15803d;
  font-weight: 600;
}

.close-message-row.is-warning {
  color: #92400e;
}

.close-unknown-explainer {
  margin: 2px 0 8px;
  padding: 7px 9px;
  background: #fffbeb;
  border: 1px solid #fcd34d;
  border-radius: 4px;
}

.close-text-muted {
  color: #64748b;
}

.close-tasks-list {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 2px;
}

.close-task-chip {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 8px;
  background: #ffffff;
  border: 1px solid #cbd5e1;
  border-radius: 4px;
  padding: 4px 8px;
  font-size: 11px;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.02);
  transition: all 0.15s ease-in-out;
}

.close-task-chip:hover {
  border-color: #94a3b8;
}

.task-symbol-badge {
  font-weight: 700;
  color: #0f172a;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  padding: 1px 6px;
  border-radius: 3px;
  font-size: 11px;
  letter-spacing: 0.3px;
}

.task-action-badge {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 6px;
  border-radius: 3px;
  font-size: 11px;
  font-weight: 600;
}

.action-sell {
  color: #0369a1;
  background: #f0f9ff;
  border: 1px solid #bae6fd;
}

.action-buy {
  color: #b45309;
  background: #fffbeb;
  border: 1px solid #fde68a;
}

.task-status-text {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: #475569;
  font-weight: 500;
}

.task-status-indicator {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #94a3b8;
}

.indicator-working,
.indicator-waiting_quote,
.indicator-waiting_submit,
.indicator-waiting_broker,
.indicator-waiting_cancel,
.indicator-waiting_fills {
  background: #3b82f6;
  animation: task-pulse 1.5s infinite;
}

.indicator-cancel_unconfirmed,
.indicator-waiting_ack,
.indicator-blocked {
  background: #f59e0b;
}

.indicator-rejected {
  background: #ef4444;
}

@keyframes task-pulse {
  0% { transform: scale(0.9); opacity: 0.6; }
  50% { transform: scale(1.2); opacity: 1; }
  100% { transform: scale(0.9); opacity: 0.6; }
}

.task-order-pill {
  color: #64748b;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  padding: 1px 5px;
  border-radius: 3px;
  font-size: 10px;
}

.task-detail-pill {
  color: #b45309;
  background: #fffbeb;
  border: 1px solid #fde68a;
  padding: 1px 5px;
  border-radius: 3px;
  font-size: 10px;
}

.task-reconcile-btn {
  border: 1px solid #d97706;
  background: #fff7ed;
  color: #9a3412;
  border-radius: 3px;
  padding: 2px 7px;
  font-size: 10px;
  font-weight: 700;
  cursor: pointer;
}

.task-reconcile-btn:hover {
  background: #ffedd5;
}

.icon-error {
  color: #ef4444;
}

.icon-warning {
  color: #f59e0b;
}

.icon-success {
  color: #10b981;
}
.orders-toolbar {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  margin-bottom: 16px;
}
.orders-pagination { margin-top: 20px; }
/* 全局页面：纯白/浅灰高雅现代风格 */
.live-trader-page {
  display: flex;
  flex-direction: column;
  height: 100%;
  max-height: 100%;
  overflow: hidden;
  background: #f8fafc;
  color: #1e293b;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  user-select: none;
  box-sizing: border-box;
}

/* 顶部 Header */
.trader-header {
  padding: 6px 16px;
  background: #ffffff;
  border-bottom: 1px solid #e2e8f0;
  flex-shrink: 0;
}

.header-top-row {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 12px;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 6px;
}

.strategy-meta-inline {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.header-status-box {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
.live-status-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 7px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
}
.live-status-pill.is-online {
  background: #f0fdf4;
  color: #166534;
  border: 1px solid #bbf7d0;
}
.live-status-pill.is-offline {
  background: #fef2f2;
  color: #991b1b;
  border: 1px solid #fecaca;
}
.status-indicator-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}
.header-title-box {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.title-with-badge {
  display: flex;
  align-items: center;
  gap: 8px;
}

.header-title {
  margin: 0;
  font-size: 19px;
  font-weight: 700;
  color: #0f172a;
}

.status-tag {
  font-weight: 600;
}

.header-subtitle {
  font-size: 12px;
  color: #64748b;
}

.header-control-box {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}

.mode-switch-group {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  background: #f8fafc;
  padding: 4px 10px;
  border-radius: 8px;
  border: 1px solid #cbd5e1;
}

.mode-label {
  font-size: 12px;
  color: #475569;
  font-weight: 600;
}

.mode-buttons {
  display: inline-flex;
  background: #e2e8f0;
  padding: 2px;
  border-radius: 6px;
  gap: 2px;
}

.mode-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: transparent;
  color: #475569;
  font-size: 12px;
  font-weight: 500;
  padding: 4px 10px;
  border-radius: 4px;
  cursor: pointer;
  transition: all 0.15s ease-in-out;
  outline: none;
}

.mode-btn:hover {
  background: rgba(255, 255, 255, 0.6);
  color: #0f172a;
}

.mode-btn.is-active.monitor {
  background: #ffffff;
  color: #334155;
  font-weight: 700;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.08);
}

.mode-btn.is-active.semi {
  background: #0284c7;
  color: #ffffff;
  font-weight: 700;
  box-shadow: 0 1px 3px rgba(2, 132, 199, 0.35);
}

.mode-btn.is-active.auto {
  background: #d97706;
  color: #ffffff;
  font-weight: 700;
  box-shadow: 0 1px 4px rgba(217, 119, 6, 0.4);
}

.active-mode-tag {
  font-weight: 600;
}

/* 资金横条（高对比度，紧缩高度） */
.account-strip {
  display: flex;
  align-items: center;
  background: #ffffff;
  padding: 5px 14px;
  border-radius: 7px;
  border: 1px solid #e2e8f0;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.03);
  margin-bottom: 5px;
}

.acc-col {
  display: flex;
  flex-direction: column;
  gap: 1px;
  flex: 1;
}

.acc-label {
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
}

.acc-sub {
  font-size: 10px;
  color: #64748b;
  line-height: 1.2;
}

.acc-val {
  font-size: 15px;
  font-weight: 800;
  line-height: 1.2;
  color: #0f172a;
  letter-spacing: -0.2px;
}

.is-available {
  color: #15803d;
}

.is-margin {
  color: #2563eb;
}

.is-up {
  color: #dc2626 !important;
}

.is-down {
  color: #16a34a !important;
}

.is-bold {
  font-weight: 800;
}

.acc-divider {
  width: 1px;
  height: 22px;
  background: #e2e8f0;
  margin: 0 10px;
}

/* 实盘 KPI 看板 */
.live-kpi-bar {
  min-width: 0;
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 10px;
  align-items: center;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-radius: 7px;
  padding: 5px 14px;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.03);
}

.strategy-kpi-bar {
  margin-top: 6px;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  background: #f8fafc;
  border-color: #cbd5e1;
}

.kpi-scope-side-btn {
  display: inline-flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 4px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  padding: 6px 10px;
  font-size: 11px;
  font-weight: 600;
  color: #475569;
  cursor: pointer;
  transition: all 0.15s ease;
  white-space: nowrap;
}

.kpi-scope-side-btn:hover {
  color: #0f172a;
  background: #f1f5f9;
  border-color: #cbd5e1;
}

.kpi-scope-side-label {
  line-height: 1.2;
}

.positions-toolbar {
  display: flex;
  justify-content: flex-end;
  margin-bottom: 8px;
}

.pos-inline-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-left: auto;
}

.flow-sub-meta {
  font-size: 11px;
  color: #64748b;
  margin-top: 2px;
  line-height: 1.3;
}

.collapse-chevron-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #64748b;
  border-radius: 4px;
  font-size: 12px;
  cursor: pointer;
  margin-left: 8px;
  transition: all 0.15s ease;
}

.collapse-chevron-btn:hover {
  background: #f1f5f9;
  color: #0f172a;
  border-color: #cbd5e1;
}

.head-exit-ts {
  font-size: 12px;
  color: #64748b;
  margin-right: 12px;
}

.pnl-tip-trigger {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: help;
}

.fee-pending-icon {
  color: #94a3b8;
  opacity: 0.85;
  flex-shrink: 0;
}

.fee-tooltip-box {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 200px;
  font-size: 12px;
}

.fee-tip-row {
  display: flex;
  justify-content: space-between;
  gap: 16px;
}

.fee-tip-row span:first-child {
  color: #94a3b8;
}

.kpi-scope-chip {
  font-size: 10px;
  font-weight: 600;
  color: #b45309;
  background: #fef3c7;
  padding: 0 6px;
  border-radius: 999px;
  line-height: 1.5;
}

.kpi-scope-arrow {
  font-size: 10px;
  opacity: 0.75;
}

.history-more-popover {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.popover-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.popover-lbl {
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
}

.popover-actions {
  display: flex;
  align-items: center;
  padding-top: 6px;
  border-top: 1px solid #f1f5f9;
}

.kpi-box {
  display: flex;
  flex-direction: column;
  flex: 1;
  gap: 2px;
}

.kpi-name {
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
}

.kpi-name-tip {
  margin-left: 3px;
  color: #94a3b8;
  vertical-align: -2px;
  cursor: help;
}

.fee-estimate-tip {
  font-size: 12px;
  line-height: 1.7;
}

.fee-estimate-tip-title {
  margin-bottom: 4px;
  font-weight: 700;
}

.kpi-num {
  font-size: 16px;
  font-weight: 800;
  line-height: 1.2;
  color: #0f172a;
  white-space: nowrap;
}

.kpi-num .unit {
  font-size: 12px;
  font-weight: 500;
  color: #64748b;
}

.kpi-sub {
  font-size: 11px;
  color: #94a3b8;
}

.kpi-divider {
  display: none;
}

/* 工具栏 Tabs */
.main-tabs-toolbar {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  justify-content: space-between;
  align-items: center;
  padding: 6px 16px;
  background: #ffffff;
  border-bottom: 1px solid #e2e8f0;
  flex-shrink: 0;
}

.tabs-buttons {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

/* 主内容区 */
.trader-content-box {
  flex: 1 1 0%;
  min-width: 0;
  min-height: 0;
  overflow-y: auto;
  padding: 10px 16px 20px 16px;
  box-sizing: border-box;
}

/* 持仓卡片紧凑模式 */
.pos-compact-risk {
  font-size: 11.5px;
  font-weight: 600;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  border-radius: 4px;
  padding: 1px 7px;
}

.pos-expand-caret {
  font-size: 11px;
  color: #94a3b8;
  margin-left: 2px;
  cursor: pointer;
}

/* 底部全局状态栏 */
.global-status-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 3px 16px;
  min-height: 26px;
  background: #f1f5f9;
  border-top: 1px solid #e2e8f0;
  font-size: 11.5px;
  color: #64748b;
  flex-shrink: 0;
}

.status-bar-left,
.status-bar-right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.status-bar-sep {
  color: #cbd5e1;
}


@media (max-width: 640px) {
  .live-kpi-bar {
    grid-template-columns: repeat(auto-fit, minmax(120px, 1fr));
  }
}

.trader-content-box::-webkit-scrollbar {
  width: 6px;
}

.trader-content-box::-webkit-scrollbar-track {
  background: transparent;
}

.trader-content-box::-webkit-scrollbar-thumb {
  background-color: rgba(140, 150, 170, 0.35);
  border-radius: 6px;
}

.trader-content-box::-webkit-scrollbar-thumb:hover {
  background-color: rgba(140, 150, 170, 0.65);
}

.empty-holder {
  display: flex;
  justify-content: center;
  align-items: center;
  min-height: 260px;
  background: #ffffff;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
}

.cond-empty-container {
  padding: 40px 16px;
}

.condition-pool-summary {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  color: #475569;
  font-size: 13px;
}

.condition-pool-summary span {
  color: #94a3b8;
}

.condition-pool-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 4px 0 8px;
}

.condition-pool-range {
  color: #64748b;
  font-size: 12px;
}

.condition-pool-rule {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin-bottom: 12px;
  padding: 10px 12px;
  border-radius: 8px;
  background: #eff6ff;
  color: #1e3a5f;
  font-size: 13px;
  line-height: 1.5;
}

.condition-pool-rule .n-icon {
  flex-shrink: 0;
  align-self: center;
}

.empty-hint-box {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 14px;
  margin-top: 12px;
}

.empty-hint-text {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  max-width: 520px;
  text-align: center;
}

.empty-hint-main {
  font-size: 13px;
  font-weight: 500;
  color: #475569;
}

.empty-hint-sub {
  font-size: 12px;
  color: #94a3b8;
  line-height: 1.5;
}

.cards-grid {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-bottom: 32px;
}

/* 持仓卡片（白色卡片，左侧红绿状态边框） */
.pos-card {
  background: #ffffff;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  padding: 12px 16px;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.04);
}

.pos-card.border-up {
  border-left: 4px solid #dc2626;
}

.pos-card.border-down {
  border-left: 4px solid #16a34a;
}

.pos-card-head {
  cursor: pointer;
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 12px;
}

.head-left {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  min-width: 0;
}

.inst-name {
  font-size: 16px;
  font-weight: 700;
  color: #0f172a;
  white-space: nowrap;
}

.inst-code {
  font-size: 13px;
  color: #64748b;
  font-weight: 500;
  white-space: nowrap;
}

.lot1-tag {
  font-size: 12px;
  color: #16a34a;
  display: flex;
  align-items: center;
  gap: 4px;
  background: #dcfce7;
  padding: 2px 8px;
  border-radius: 4px;
  font-weight: 600;
}

.held-bars {
  font-size: 12px;
  color: #64748b;
}

.pos-profit-pill {
  font-size: 13px;
  font-weight: 700;
  padding: 2px 8px;
  border-radius: 4px;
  background: #f1f5f9;
}

.pos-profit-pill.is-up {
  color: #dc2626 !important;
  background: #fef2f2;
}

.pos-profit-pill.is-down {
  color: #16a34a !important;
  background: #f0fdf4;
}

.pos-profit-pill.is-open-pnl {
  border: 1px dashed rgba(100, 116, 139, 0.35);
}

.price-flow-row {
  display: flex;
  align-items: center;
  background: #f8fafc;
  padding: 8px 14px;
  border-radius: 6px;
  gap: 14px;
  margin-bottom: 8px;
  border: 1px solid #f1f5f9;
}

.flow-cell {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.cell-label {
  font-size: 11px;
  color: #64748b;
}

.cell-val {
  font-size: 15px;
  font-weight: 700;
  color: #0f172a;
}

.flow-arrow {
  color: #cbd5e1;
  font-size: 14px;
}

.highlight-stop {
  background: #fefce8;
  padding: 4px 10px;
  border-radius: 4px;
  border: 1px dashed #facc15;
}

.stop-nature-tag {
  font-size: 11px;
  color: #ca8a04;
  font-weight: 600;
}

.stop-nature-tag.is-breakeven {
  color: #16a34a;
}

.stats-mini-row {
  display: flex;
  gap: 20px;
}

.stat-bubble {
  display: flex;
  gap: 6px;
  font-size: 12px;
}

.stat-bubble .lbl {
  color: #64748b;
}

.stat-bubble .val {
  color: #1e293b;
  font-weight: 600;
}

/* 条件单卡片 */
.cond-card {
  background: #ffffff;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  padding: 14px 18px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.04);
  transition: all 0.2s ease;
}

.cond-card:hover {
  box-shadow: 0 3px 8px rgba(0, 0, 0, 0.06);
}

.pulse-confirm {
  border-color: #facc15;
  box-shadow: 0 0 10px rgba(250, 204, 21, 0.3);
}

.cond-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px 16px;
}

.score-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: #b45309;
  background: #fef3c7;
  border: 1px solid #fde68a;
  padding: 1px 7px;
  border-radius: 4px;
  font-weight: 600;
  white-space: nowrap;
  line-height: 1.5;
}

.score-sep {
  color: #d97706;
  opacity: 0.45;
  font-weight: 400;
}

.score-v3 {
  color: #4338ca;
  font-weight: 700;
}

.score-v3.is-mid-favorable {
  color: #7c3aed;
  background: #f3e8ff;
  border-radius: 4px;
  padding: 0 3px;
}

.rev-pill {
  display: inline-flex;
  align-items: center;
  font-size: 11px;
  font-weight: 500;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  border-radius: 4px;
  padding: 1px 7px;
  line-height: 1.45;
  cursor: default;
}

.rev-pill.is-clickable {
  cursor: pointer;
}

.rev-pill.is-clickable:hover {
  color: #1d4ed8;
  background: #eff6ff;
  border-color: #bfdbfe;
}

.fee-pending-pill {
  font-size: 11px;
  color: #94a3b8;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  border-radius: 4px;
  padding: 1px 6px;
  margin-right: 10px;
  font-weight: 500;
}

.cond-metrics-panel {
  display: flex;
  align-items: center;
  justify-content: space-between;
  background: #f8fafc;
  padding: 10px 16px;
  border-radius: 6px;
  border: 1px solid #f1f5f9;
  gap: 20px;
  flex-wrap: wrap;
}

.metrics-group-price {
  display: flex;
  align-items: center;
  gap: 28px;
  flex: 1;
  min-width: 320px;
}

.metrics-divider {
  width: 1px;
  height: 28px;
  background: #e2e8f0;
  flex-shrink: 0;
}

.metrics-group-time {
  display: flex;
  align-items: center;
  gap: 24px;
  flex-shrink: 0;
}

.metric-item {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.metric-item .lbl {
  font-size: 11px;
  color: #64748b;
  font-weight: 500;
}

.metric-item .val {
  font-size: 14px;
  font-weight: 700;
  color: #0f172a;
  white-space: nowrap;
}

.font-time {
  font-size: 13px !important;
  font-weight: 600 !important;
  color: #334155;
}

.text-triggered {
  color: #0284c7 !important;
}

.highlight-entry {
  color: #d97706;
}

.highlight-stop-val {
  color: #16a34a;
}

.cond-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-top: 2px;
  min-height: 32px;
}

.cond-footer-spacer {
  flex: 1;
}

.cond-note {
  font-size: 12px;
  color: #64748b;
}

.cond-note-banner {
  flex: 1;
  margin-top: 0;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 12px;
  border-radius: 6px;
  font-size: 12px;
  line-height: 1.4;
  min-width: 0;
  transition: all 0.2s ease;
  cursor: help;
}

.cond-note-banner:hover {
  filter: brightness(0.97);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.06);
}

.note-tooltip-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 2px 0;
  line-height: 1.5;
}

.note-tooltip-header {
  display: flex;
  align-items: center;
  gap: 8px;
  font-weight: 600;
  font-size: 13px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.15);
  padding-bottom: 4px;
}

.note-tooltip-badge {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 3px;
  font-weight: 500;
}

.note-tooltip-badge.is-warning {
  background-color: rgba(234, 179, 8, 0.25);
  color: #fde047;
}

.note-tooltip-badge.is-info {
  background-color: rgba(56, 189, 248, 0.25);
  color: #7dd3fc;
}

.note-tooltip-title {
  color: #f8fafc;
  font-weight: 600;
}

.note-tooltip-body {
  font-size: 12px;
  color: #cbd5e1;
  white-space: normal;
  word-break: break-word;
}

.cond-btn-wrapper {
  display: inline-flex;
  align-items: center;
}

.cond-note-banner.is-warning {
  background-color: #fefce8;
  border: 1px solid #fef08a;
  color: #854d0e;
}

.cond-note-banner.is-info {
  background-color: #f0f9ff;
  border: 1px solid #bae6fd;
  color: #0369a1;
}

.note-icon {
  font-size: 15px;
  flex-shrink: 0;
}

.note-content {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.note-tag {
  font-size: 11px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 4px;
  letter-spacing: 0.2px;
}

.cond-note-banner.is-warning .note-tag {
  background-color: #fde047;
  color: #713f12;
}

.cond-note-banner.is-info .note-tag {
  background-color: #bae6fd;
  color: #0369a1;
}

.note-text {
  font-size: 12px;
  font-weight: 500;
}

.order-meta {
  font-size: 12px;
  color: #64748b;
  margin-top: 2px;
}

.order-time {
  font-size: 12px;
  color: #64748b;
  margin-left: 4px;
}

.cond-actions {
  display: flex;
  gap: 10px;
  align-items: center;
  justify-content: flex-end;
  flex-shrink: 0;
}

/* 平仓过滤器 */
.history-filter {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

/* 平仓流水分页栏 */
.history-pagination-bar {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
  margin-top: 16px;
  padding: 12px 16px;
  background: #ffffff;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.03);
}

.history-pagination-info {
  font-size: 13px;
  color: #475569;
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.filter-tag-text {
  color: #2563eb;
}

/* 流水卡片 */
.history-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-bottom: 32px;
}

.history-card {
  background: #ffffff;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  padding: 12px 16px;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.03);
}

.history-card.hist-win {
  border-left: 4px solid #dc2626;
}

.history-card.hist-loss {
  border-left: 4px solid #16a34a;
}

.history-card.hist-breakeven {
  border-left: 4px solid #2563eb;
}

.hist-card-head {
  cursor: pointer;
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 8px;
}

.hist-inst {
  font-size: 15px;
  font-weight: 700;
  color: #0f172a;
}

.hist-code {
  font-size: 12px;
  color: #64748b;
  margin-left: 4px;
}

.hist-dir {
  font-size: 12px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 3px;
}

.pnl-amount {
  font-size: 16px;
  font-weight: 800;
  margin-right: 12px;
}

.pnl-pts {
  font-size: 14px;
  font-weight: 600;
  margin-right: 10px;
  opacity: 0.9;
}

.pnl-r {
  font-size: 12px;
  font-weight: 600;
  opacity: 0.85;
}

.hist-timeline {
  display: flex;
  align-items: center;
  gap: 14px;
  background: #f8fafc;
  padding: 8px 14px;
  border-radius: 4px;
  font-size: 12px;
  border: 1px solid #f1f5f9;
}

.hist-step {
  display: flex;
  align-items: center;
  gap: 6px;
}

.step-lbl {
  color: #64748b;
}

.step-val {
  font-weight: 700;
  color: #0f172a;
}

.step-ts {
  font-size: 11px;
  color: #94a3b8;
}

.hist-arrow {
  color: #cbd5e1;
}

.hist-meta {
  margin-left: auto;
  display: flex;
  gap: 14px;
  color: #64748b;
  font-size: 11px;
}

.font-num {
  font-family: "JetBrains Mono", Consolas, Menlo, Monaco, monospace;
}

.is-up {
  color: #dc2626 !important;
}

.is-down {
  color: #16a34a !important;
}

.error-inline {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.error-msg-text {
  color: #ef4444;
}

.retry-btn {
  margin-left: 2px;
  font-weight: 600;
  text-decoration: underline;
  cursor: pointer;
}

/* 预警信号与执行透明度增强样式 */
.signal-badge-btn {
  cursor: pointer;
  font-weight: 600;
  transition: all 0.15s ease;
  user-select: none;
}

.signal-badge-btn:hover {
  filter: brightness(0.92);
  transform: translateY(-1px);
}

.warning-ts-tag,
.trigger-ts-tag {
  display: inline-flex;
  align-items: center;
  font-size: 11px;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  padding: 2px 7px;
  border-radius: 4px;
  white-space: nowrap;
  line-height: 1.5;
  flex-shrink: 0;
}

.trigger-ts-tag {
  color: #0284c7;
  background: #f0f9ff;
  border-color: #bae6fd;
  font-weight: 500;
}

.head-right {
  display: flex;
  align-items: center;
  gap: 10px;
  white-space: nowrap;
  flex-shrink: 0;
}

.history-pnl-values {
  flex-shrink: 1;
  flex-wrap: wrap;
  justify-content: flex-end;
}

.fee-inline-label {
  display: inline-block;
  margin-right: 4px;
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
}

.history-fee {
  font-size: 13px;
  color: #334155;
}

.history-fee-details {
  margin: 4px 0 10px;
  font-size: 12px;
  color: #475569;
}

.history-fee-details summary {
  width: fit-content;
  cursor: pointer;
}

.history-fee-lines {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
  padding-top: 5px;
  font-variant-numeric: tabular-nums;
}

.wait-progress {
  font-size: 12px;
  color: #64748b;
  white-space: nowrap;
}

/* 计划与实际执行比对栏 (持仓卡片) */
.exec-plan-bar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  padding: 8px 14px;
  margin-bottom: 10px;
}

.plan-item {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.plan-lbl {
  font-size: 11px;
  color: #64748b;
  font-weight: 500;
}

.plan-val {
  font-size: 13px;
  font-weight: 700;
  color: #0f172a;
}

.plan-divider {
  width: 1px;
  height: 22px;
  background: #e2e8f0;
}

.plan-arrow {
  color: #94a3b8;
  font-size: 12px;
}

.highlight-planned {
  color: #2563eb;
  font-weight: 700;
}

.highlight-fill {
  color: #0f172a;
  font-weight: 800;
}

.slip-adverse {
  color: #d97706;
  font-weight: 700;
}

.slip-favorable {
  color: #16a34a;
  font-weight: 700;
}

.text-muted {
  color: #94a3b8;
}

.text-danger {
  color: #dc2626;
}

.text-success {
  color: #16a34a;
}

.font-bold {
  font-weight: 700;
}

/* 真实平仓历史三段全生命周期时间线 */
.hist-full-timeline {
  display: flex;
  align-items: stretch;
  gap: 10px;
  background: #f8fafc;
  border: 1px solid #f1f5f9;
  border-radius: 6px;
  padding: 10px 12px;
  margin-top: 6px;
  margin-bottom: 8px;
}

.timeline-node {
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 8px;
  background: #ffffff;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  padding: 8px 10px;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.02);
}

.timeline-node.node-warning {
  border-top: 3px solid #6366f1;
}

.timeline-node.node-open {
  border-top: 3px solid #0284c7;
}

.timeline-node.node-exit {
  border-top: 3px solid #10b981;
}

.timeline-connector {
  display: flex;
  align-items: center;
  justify-content: center;
  color: #94a3b8;
  font-size: 13px;
  user-select: none;
  flex-shrink: 0;
}

.node-title {
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-bottom: 1px solid #f1f5f9;
  padding-bottom: 4px;
}

.node-badge {
  font-size: 11px;
  font-weight: 700;
  color: #334155;
}

.node-ts {
  font-size: 11px;
  color: #94a3b8;
}

.node-content {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.node-field {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 12px;
}

.field-lbl {
  color: #64748b;
  font-size: 11px;
}

.field-val {
  font-size: 12px;
  font-weight: 600;
  color: #0f172a;
}

.exit-reason-text {
  font-weight: 600;
  color: #475569;
}

.mfe-tag {
  color: #dc2626;
  font-weight: 600;
}

.mae-tag {
  color: #16a34a;
  font-weight: 600;
}

.chart-jump-link {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  background: #eff6ff;
  color: #2563eb;
  border: 1px solid #bfdbfe;
  padding: 2px 8px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  transition: all 0.15s ease;
  margin-left: auto;
}

.chart-jump-link:hover {
  background: #dbeafe;
  color: #1d4ed8;
  border-color: #93c5fd;
}

/* 预警信号全景复盘弹窗 */
.modal-loading-box {
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 48px 0;
}

.signal-modal-body {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.modal-signal-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  background: #f8fafc;
  padding: 10px 14px;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
}

.msh-left {
  display: flex;
  align-items: center;
  gap: 10px;
}

.msh-symbol {
  font-size: 16px;
  font-weight: 800;
  color: #0f172a;
}

.msh-grade {
  font-size: 13px;
  font-weight: 600;
  color: #475569;
}

.msh-right {
  font-size: 12px;
  color: #64748b;
}

.score-pill {
  font-size: 12px;
  font-weight: 700;
  color: #b45309;
  background: #fef3c7;
  padding: 2px 8px;
  border-radius: 12px;
  border: 1px solid #fde68a;
}

.modal-grid-sections {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.modal-section-card {
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  padding: 12px 14px;
}

.msc-title {
  font-size: 13px;
  font-weight: 700;
  color: #1e293b;
  margin-bottom: 10px;
  padding-bottom: 4px;
  border-bottom: 1px solid #f1f5f9;
}

.msc-grid {
  display: grid;
  grid-template-columns: repeat(2, 1fr);
  gap: 8px 16px;
}

.msc-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 12px;
}

.msc-item .lbl {
  color: #64748b;
}

.msc-item .val {
  font-weight: 600;
  color: #0f172a;
}

.modal-action-row {
  display: flex;
  justify-content: space-between;
  align-items: center;
  width: 100%;
}

.pos-card-footer {
  display: flex;
  justify-content: flex-end;
  padding-top: 10px;
  border-top: 1px dashed rgba(226, 232, 240, 0.8);
  margin-top: 10px;
}

.hist-user-note {
  margin-top: 10px;
  padding: 8px 12px;
  background: #f8fafc;
  border-left: 3px solid #3b82f6;
  border-radius: 0 4px 4px 0;
  display: flex;
  gap: 8px;
  font-size: 12px;
  line-height: 1.5;
}

.hist-user-note .note-lbl {
  color: #3b82f6;
  font-weight: 600;
  white-space: nowrap;
}

.hist-user-note .note-txt {
  color: #334155;
  word-break: break-all;
}

.manual-close-form {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.manual-close-modal-body :deep(.n-input),
.manual-close-modal-body :deep(.n-input-number),
.manual-close-modal-body :deep(.n-button) {
  --n-border-radius: 8px;
}

.manual-close-modal-body :deep(.n-button) {
  font-weight: 600;
}

.modal-info-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 14px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  font-size: 13px;
  font-weight: 500;
}

.modal-info-bar .info-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex-wrap: wrap;
}

.modal-info-bar .info-name {
  font-weight: 700;
  color: #0f172a;
}

.modal-info-bar .info-code {
  color: #64748b;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12px;
}

.modal-info-bar .info-hold {
  margin-left: auto;
  color: #475569;
  font-weight: 600;
}

.modal-info-bar .info-hold-pill {
  flex-shrink: 0;
  padding: 2px 9px;
  border-radius: 6px;
  background: #eff6ff;
  border: 1px solid #dbeafe;
  color: #1d4ed8;
  font-size: 12px;
  font-weight: 600;
}

.form-row {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.form-row .form-lbl {
  font-size: 12px;
  font-weight: 600;
  color: #475569;
}

.form-field.flex-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.vol-hint {
  font-size: 12px;
  color: #94a3b8;
}

.quick-vol-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 5px 11px;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.15s ease-in-out;
}

.quick-vol-btn:hover {
  background: #f1f5f9;
  border-color: #cbd5e1;
  color: #0f172a;
}

.quick-vol-btn.is-active {
  background: #eff6ff;
  border-color: #93c5fd;
  color: #1d4ed8;
  font-weight: 600;
}

.quick-vol-btn.is-warning.is-active {
  background: #fffbeb;
  border-color: #fcd34d;
  color: #b45309;
}

.reason-chip-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

.reason-chip {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 7px 10px;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.15s ease-in-out;
  white-space: nowrap;
}

.reason-chip:hover {
  background: #f1f5f9;
  border-color: #cbd5e1;
  color: #0f172a;
}

.reason-chip.is-active {
  background: #fffbeb;
  border-color: #d97706;
  color: #b45309;
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(217, 119, 6, 0.12);
}

.modal-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  margin-top: 10px;
}

.modal-actions-divider {
  margin-top: 2px;
  padding-top: 14px;
  border-top: 1px solid #f1f5f9;
}

.native-datetime {
  width: 100%;
  box-sizing: border-box;
  border: 1px solid #d1d5db;
  border-radius: 6px;
  padding: 7px 10px;
  color: #334155;
  background: #fff;
}

.incident-preview-actions {
  justify-content: flex-start;
  align-items: center;
}

.incident-targets {
  display: grid;
  gap: 10px;
  max-height: 300px;
  overflow: auto;
  margin-top: 12px;
  padding: 10px;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  background: #f8fafc;
}

.incident-targets section {
  display: grid;
  gap: 5px;
}

.incident-target-row {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  color: #475569;
}
</style>
