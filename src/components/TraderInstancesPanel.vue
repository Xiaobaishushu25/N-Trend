<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Sortable from 'sortablejs'
import { NDropdown, NPopover, useMessage } from 'naive-ui'
import { api } from '../services/api'
import { useLiveTraderStore } from '../stores/liveTrader'
import type { CtpConnectionSettings, ExecutionConfig, FeeScheduleView, HolidayCalendarView, LiveTraderSnapshot, MarketRouteCandidate, MarketRouteSource, StrategyDefinition, TraderInstanceRow } from '../types'
import MarketRouteStats from './MarketRouteStats.vue'
import SimnowLoginFields from './SimnowLoginFields.vue'
import { emptySimnowLogin, ctpConnectionLabel } from '../utils/simnow'
import { formatAge, formatClock, liveAge, marketState, marketTooltip } from '../utils/marketFeed'
import { openContextMenu } from '../utils/contextMenu'
import { confirmAction } from '../utils/confirm'
import { extractAndRestoreInstanceOrder } from '../utils/sortableDom'


let message: ReturnType<typeof useMessage> | null = null
try {
  message = useMessage()
} catch {
  message = null
}

function formatErrorMessage(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e)
  if (msg.includes('422') || msg.includes('Unprocessable Entity')) {
    return '提交失败 (422 Unprocessable Entity)：当前连接的服务端版本较旧，尚未支持 BrokerID 等新增字段。请部署升级服务端程序。'
  }
  if (msg.includes('Failed to fetch') || msg.includes('NetworkError')) {
    return '网络通信异常：无法连接至服务端，请检查网络或确认服务端运行状态。'
  }
  return msg
}

const trader = useLiveTraderStore()
const orderedInstances = computed(() => {
  const ordered = trader.orderedCatalogInstances
  if (Array.isArray(ordered) && ordered.length > 0) return ordered
  return trader.instanceCatalog?.instances || []
})
const selected = computed(() => trader.instanceCatalog?.instances.find(r => r.instance.id === trader.selectedInstanceId))

// ── 实例级行情健康：配置的源 ≠ 行情在流动，必须看"最后一笔行情距今多久" ──
const selectedMarketRow = computed(() => trader.marketHealth?.instances.find(r => r.instance_id === selected.value?.instance.id) || null)
const selectedMarketAge = computed(() => liveAge(selectedMarketRow.value, trader.marketHealthAt, trader.now))
const selectedMarket = computed(() => marketState(
  selectedMarketRow.value,
  selectedMarketAge.value,
  trader.marketHealth?.ok_seconds,
  trader.marketHealth?.lag_seconds,
))
const selectedMarketTip = computed(() => marketTooltip(selectedMarketRow.value, selectedMarketAge.value, trader.marketHealth))
const marketRouteHint = computed(() => {
  const route = trader.marketHealth?.route
  const own = selectedMarketRow.value?.port
  if (!route?.port || !own || route.port === own) return ''
  return `全局执行行情流由 ${route.port} 供数`
})

// ── 行情路由：全自动切换默认关闭（observe 只输出影子决策），手动切换=钉死到某个源 ──
const ROUTE_STATE_TEXT: Record<string, string> = {
  idle: '空闲',
  active: '正常',
  degraded: '行情停滞',
  switching: '切换中',
  fallback_tianqin: '切换中',
  alert_only: '无可用行情',
}
const ROUTE_MODE_TEXT: Record<string, string> = {
  disabled: '不自动切换',
  observe: '影子观测',
  auto: '自动切换',
}
const routeInfo = computed(() => trader.marketHealth?.route ?? null)
const routeStateText = computed(() => {
  if (routeInfo.value?.state === 'active' && routeInfo.value?.using_backup) return '备用供数'
  return ROUTE_STATE_TEXT[routeInfo.value?.state || ''] || (routeInfo.value?.state || '—')
})
const routeModeText = computed(() => ROUTE_MODE_TEXT[routeInfo.value?.mode || ''] || '')
const routeTone = computed(() => {
  const state = routeInfo.value?.state
  if (routeInfo.value?.down) return 'bad'
  if (state === 'active') return 'ok'
  if (state === 'switching' || state === 'fallback_tianqin') return 'warn'
  if (state === 'degraded' || state === 'alert_only') return 'bad'
  return 'idle'
})
const routeForced = computed(() => {
  const route = routeInfo.value
  if (!route) return false
  return (route.forced_source || '').trim() !== '' || (route.forced_ctp_port || 0) !== 0
})

const marketRouteSummaryTone = computed(() => {
  if (routeInfo.value?.down || routeTone.value === 'bad' || selectedMarket.value.tone === 'bad' || trader.marketHealthError) {
    return 'bad'
  }
  if (routeTone.value === 'warn' || selectedMarket.value.tone === 'warn' || routeForced.value) {
    return 'warn'
  }
  if (selectedMarket.value.tone === 'ok' && (!routeInfo.value || routeTone.value === 'ok')) {
    return 'ok'
  }
  return selectedMarket.value.tone || 'idle'
})

const hasRouteCriticalWarning = computed(() => {
  return Boolean(routeInfo.value?.down || routeBlocked.value.length || trader.marketHealthError)
})

const manageMenuOptions = computed(() => {
  const cur = selected.value
  const isCtp = cur?.account.kind === 'ctp'
  const isDefault = cur?.instance.id === trader.instanceCatalog?.default_instance_id
  const canDelete = Boolean(cur && cur.paused && !isDefault)
  const items: Array<Record<string, unknown>> = [
    { label: '重命名实例', key: 'rename', disabled: busy.value || !cur },
  ]
  if (isCtp) {
    items.push({
      label: cur?.account.broker_id === '9999' ? 'SimNow 登录 / 认证' : 'CTP 登录 / 认证',
      key: 'login',
      disabled: busy.value,
    })
  }
  items.push(
    { label: '配置策略与风控', key: 'configure', disabled: busy.value || !cur },
    { label: '克隆到新实例', key: 'clone', disabled: busy.value || !cur },
    { type: 'divider', key: 'd1' },
    {
      label: !cur?.paused ? '删除实例（请先暂停）' : isDefault ? '删除实例（默认实例不可删）' : '删除实例',
      key: 'delete',
      disabled: busy.value || !canDelete,
      props: canDelete ? { style: 'color: #dc2626;' } : undefined,
    },
  )
  return items
})

function onManageSelect(key: string) {
  if (key === 'rename') openRename()
  else if (key === 'login') openLogin()
  else if (key === 'configure') openConfigure()
  else if (key === 'clone') openCreate(true)
  else if (key === 'delete') openDelete()
}
const routeForcedText = computed(() => {
  const route = routeInfo.value
  if (!route || !routeForced.value) return ''
  if (route.forced_source === 'tianqin') return '手动绑定：天勤'
  return route.forced_ctp_port ? `手动绑定：${route.forced_ctp_port}` : '手动绑定'
})
const routeBlocked = computed(() => routeInfo.value?.blocked_contracts || [])
const routeCandidates = computed(() => (routeInfo.value?.candidates || []).filter(c => Boolean(c?.source)))
const routeExchangePairs = computed(
  () => Object.entries(routeInfo.value?.coverage?.by_exchange || {}) as Array<[string, number]>,
)
/** 逐合约判定：非 valid 的合约就是"这个源拿不到的有效新行情"，直接列出来方便定位。 */
const ROUTE_VERDICT_TEXT: Record<string, string> = {
  missing: '无 tick',
  silent: '无新行情',
  stale: '陈旧快照',
  baseline: '建立基线',
}
const routeUnvalid = computed(() => {
  const verdicts = routeInfo.value?.coverage?.verdicts
  if (!verdicts) return [] as Array<{ contract: string; text: string }>
  return Object.entries(verdicts)
    .filter(([, verdict]) => verdict !== 'valid')
    .map(([contract, verdict]) => ({ contract, text: ROUTE_VERDICT_TEXT[verdict] || verdict }))
})
const routeUnvalidText = computed(() => {
  const items = routeUnvalid.value
  if (!items.length) return ''
  const head = items.slice(0, 8).map(item => `${item.contract}（${item.text}）`).join('、')
  return items.length > 8 ? `${head} 等 ${items.length} 个` : head
})
/** 影子/自动语义：observe 只观测，不影响交易。 */
const routeShadowHint = computed(() => (routeInfo.value?.mode === 'auto' ? '' : '仅观测，不改源、不阻断开仓'))
const routeBusy = ref(false)
const routeNotice = ref('')
const routeNoticeTarget = ref<MarketRouteSource | null>(null)

function routeSourceLabel(source?: MarketRouteSource | null): string {
  if (!source) return '—'
  return source.kind === 'tianqin' ? '天勤' : `CTP ${source.port ?? '?'}`
}
function candidateKey(candidate: MarketRouteCandidate): string {
  return candidate.source.kind === 'ctp' ? `ctp:${candidate.source.port}` : 'tianqin'
}
function isActiveSource(candidate: MarketRouteCandidate): boolean {
  const route = routeInfo.value
  if (!route || route.source !== candidate.source.kind) return false
  return candidate.source.kind === 'ctp' ? route.port === candidate.source.port : true
}
function candidateHint(candidate: MarketRouteCandidate): string {
  if (isActiveSource(candidate)) return '当前正在供数'
  if (!candidate.eligible) {
    const reason = candidate.reason || 'ineligible'
    const text: Record<string, string> = {
      capability_legacy: '旧桥没有逐合约遥测（重启桥接后可用）',
      disconnected: '未连接',
      not_logged_in: '未登录',
      blacklisted: '预检失败被临时封禁',
      disabled_by_config: '行情已由配置排除，交易柜台不受影响',
      unreachable: '不可达',
    }
    return text[reason] || reason
  }
  return candidate.probe_coverage != null
    ? `预检覆盖 ${Math.round(candidate.probe_coverage * 100)}%`
    : '可切换'
}
function pct(value?: number | null): string {
  return value == null || !Number.isFinite(value) ? '—' : `${Math.round(value * 100)}%`
}
function routeMatchesTarget(route: typeof routeInfo.value, target: MarketRouteSource): boolean {
  if (!route || !route.stream_id || route.source !== target.kind) return false
  return target.kind === 'tianqin' || route.port === target.port
}

// 天勤只在首条有效 tick 后提交 source + stream_id；CTP 则在目标事件流
// 建立后提交。轮询观察到服务端提交事实时，清除已经过期的等待提示。
watch([routeInfo, routeNoticeTarget], ([route, target]) => {
  if (!target || !routeMatchesTarget(route, target)) return
  routeNotice.value = ''
  routeNoticeTarget.value = null
})
async function switchRoute(candidate: MarketRouteCandidate) {
  if (routeBusy.value || isActiveSource(candidate)) return
  const label = routeSourceLabel(candidate.source)
  const confirmed = await confirmAction({
    title: '手动切换行情源',
    type: 'info',
    content: `将把全局执行行情流钉死到 ${label} 并立即切换。自动路由的冷却与封禁对此不生效；连不上或没有新行情的候选会在提交阶段被放弃。`,
    positiveText: '切换',
  })
  if (!confirmed) return
  routeBusy.value = true
  routeNotice.value = ''
  try {
    await trader.switchQuoteRoute(candidate.source.kind, candidate.source.port)
    routeNoticeTarget.value = { ...candidate.source }
    routeNotice.value = `已提交切换到 ${label}，等待首条新行情`
    message?.success(`已提交切换到 ${label}`)
  } catch (e) {
    routeNoticeTarget.value = null
    error.value = formatErrorMessage(e)
  } finally {
    routeBusy.value = false
  }
}
async function releaseRoute() {
  if (routeBusy.value) return
  const confirmed = await confirmAction({
    title: '解除手动绑定',
    type: 'info',
    content: '将清空 forced_source / forced_ctp_port，行情源回到配置的 mode 规则（observe 不自动切，auto 恢复自动判定）。',
    positiveText: '解除',
  })
  if (!confirmed) return
  routeBusy.value = true
  routeNotice.value = ''
  routeNoticeTarget.value = null
  try {
    await trader.releaseQuoteRoute()
    routeNotice.value = '已解除手动绑定'
    message?.success('已解除手动绑定')
  } catch (e) {
    error.value = formatErrorMessage(e)
  } finally {
    routeBusy.value = false
  }
}
/** 标签页上的小圆点：一眼看出哪个实例的行情停了。 */
const marketByInstance = computed(() => {
  const map = new Map<string, { tone: string; label: string; tip: string }>()
  for (const row of trader.instanceCatalog?.instances || []) {
    const feed = trader.marketHealth?.instances.find(r => r.instance_id === row.instance.id) || null
    const age = liveAge(feed, trader.marketHealthAt, trader.now)
    const state = marketState(feed, age, trader.marketHealth?.ok_seconds, trader.marketHealth?.lag_seconds)
    map.set(row.instance.id, {
      tone: state.tone,
      label: state.label,
      tip: `${marketTooltip(feed, age, trader.marketHealth)}`,
    })
  }
  return map
})
const dialog = ref<'create' | 'configure' | 'login' | 'rename' | 'delete' | null>(null)
const busy = ref(false)
const error = ref('')
const dialogError = ref('')
const dialogStatus = ref('')
const name = ref('')
const renameInstanceName = ref('')
const deleteTarget = ref<{ id: string; name: string } | null>(null)
const deleteConfirmation = ref('')
const kind = ref<'paper' | 'ctp' | 'simnow'>('paper')
const simnow = ref(emptySimnowLogin())
const savedCredentials = ref(false)
const loginTarget = ref('')
const loginSelected = computed(() => trader.instanceCatalog?.instances.find(r => r.instance.id === loginTarget.value) || selected.value)
const notice = ref('')
const accountLabel = (account?: { kind: string; broker_id?: string }) => account?.kind === 'paper' ? '本地模拟' : account?.broker_id === '9999' ? 'SimNow 仿真（CTP）' : 'CTP 实盘'

function setDialogError(e: unknown) {
  const formatted = formatErrorMessage(e)
  dialogError.value = formatted
  if (message?.error) {
    message.error(formatted, { duration: 6000 })
  }
}

function setInstanceError(e: unknown) {
  const formatted = formatErrorMessage(e)
  error.value = formatted
  if (message?.error) {
    message.error(formatted, { duration: 6000 })
  }
}

function setNotice(msg: string) {
  notice.value = msg
  if (message?.success) {
    message.success(msg, { duration: 4000 })
  }
}

watch(dialog, value => {
  dialogError.value = ''
  dialogStatus.value = ''
  if (!value) { simnow.value = emptySimnowLogin(); savedCredentials.value = false }
})
watch(() => trader.selectedInstanceId, () => {
  error.value = ''
  notice.value = ''
  scrollToActiveTab()
})
const broker = ref('')
const user = ref('')
const port = ref(8767)
const credential = ref('')
const balance = ref(50000)
const copyFrom = ref<string | undefined>()
const contracts = ref([{ symbol: '', multiplier: '', margin: '', open: '', close: '', today: '' }])
const config = ref<ExecutionConfig | null>(null)
const strategy = ref<StrategyDefinition | null>(null)
const parameters = ref('{}')
const strategyChangeNote = ref('')
const createPreset = ref('')
const presets = computed(() => trader.instanceCatalog?.modules?.presets || [])
const strategyIds = computed(() => [...new Set(trader.instanceCatalog?.modules?.strategies?.map(s => s.id))])
const isCandidate = computed(() => ['n_p2', 'n_b5_six', 'n_p3_v1', 'n_p4_v1'].includes(strategy.value?.strategy_id || ''))
const isB5 = computed(() => strategy.value?.strategy_id === 'n_b5_six')
const isP3 = computed(() => strategy.value?.strategy_id === 'n_p3_v1')
const isP4 = computed(() => strategy.value?.strategy_id === 'n_p4_v1')
const isP4V3 = computed(() => isP4.value && ['3', '4'].includes(strategy.value?.code_version || ''))
const isP4V4 = computed(() => isP4.value && strategy.value?.code_version === '4')
const isP4V5 = computed(() => isP4.value && strategy.value?.code_version === '5')
const isBudgeted = computed(() => isP3.value || (isP4.value && !isP4V5.value))
const isP3Single = computed(() => isP3.value && ['4', '5', '6'].includes(strategy.value?.code_version || ''))
const isP3FixedRr = computed(() => isP3.value && ['5', '6'].includes(strategy.value?.code_version || ''))
const isP3V6 = computed(() => isP3.value && strategy.value?.code_version === '6')
function singleLotParameters(params: Record<string, unknown>) {
  return { ...params, max_lots: 1, exit_mode: 'fixed_s1', ...(isP3FixedRr.value ? { min_net_rr: 0.6 } : {}) }
}
function lockP3SingleParameters() {
  if (!isP3Single.value) return
  try {
    const next = JSON.parse(parameters.value)
    parameters.value = JSON.stringify(singleLotParameters(next), null, 2)
  } catch { setDialogError('请先修正策略参数中的 JSON。') }
}
function onStrategyVersionChanged() {
  lockP3SingleParameters()
  if (!strategy.value || !isP4.value) return
  if (isP4V5.value) {
    applyPreset('n_p4_v1')
    return
  }
  if (strategy.value.sizing_policy === 'fixed_v1') {
    const version = strategy.value.code_version
    applyPreset('n_p4_v3')
    strategy.value.code_version = version
  }
  strategy.value.exit_policy = isP4V3.value ? 'p4_fixed_s1_ak_exit_v1' : 'p4_exit_v1'
  try {
    const next = JSON.parse(parameters.value)
    if (!isP4V4.value) delete next.min_atr_ratio
    if (isP4V3.value) {
      delete next.s1_lock_ratio
      delete next.trail_activate_r
      delete next.trail_distance_r
    }
    parameters.value = JSON.stringify(next, null, 2)
  } catch { setDialogError('请先修正策略参数中的 JSON。') }
}
function p3Parameter(key: string, fallback: string | number | boolean): string | number | boolean {
  try { return JSON.parse(parameters.value)[key] ?? fallback } catch { return fallback }
}
function updateP3Parameter(key: string, value: string | number | boolean) {
  try {
    const next = JSON.parse(parameters.value)
    next[key] = value
    parameters.value = JSON.stringify(next, null, 2)
  } catch { setDialogError('请先修正策略参数中的 JSON，再调整 P3 设置。') }
}
const p3ExitMode = computed({ get: () => String(p3Parameter('exit_mode', 'fixed_s1')), set: (v: string) => updateP3Parameter('exit_mode', v) })
const p3Budget = computed({ get: () => Number(p3Parameter('risk_budget_yuan', 600)), set: (v: number) => updateP3Parameter('risk_budget_yuan', v) })
const p3MaxLots = computed({ get: () => Number(p3Parameter('max_lots', 2)), set: (v: number) => updateP3Parameter('max_lots', v) })
const p3MinNetRr = computed({ get: () => Number(p3Parameter('min_net_rr', 1)), set: (v: number) => updateP3Parameter('min_net_rr', v) })
const p4MinV3Clean = computed({ get: () => Number(p3Parameter('min_v3_clean', 38)), set: (v: number) => updateP3Parameter('min_v3_clean', v) })
const p4MaxTargetAtr = computed({ get: () => Number(p3Parameter('max_target_atr', 3.5)), set: (v: number) => updateP3Parameter('max_target_atr', v) })
const p4NoFollowStopR = computed({ get: () => Number(p3Parameter('no_follow_stop_r', -0.6)), set: (v: number) => updateP3Parameter('no_follow_stop_r', v) })
const p4MinAtrRatio = computed({ get: () => Number(p3Parameter('min_atr_ratio', 0)), set: (v: number) => updateP3Parameter('min_atr_ratio', v) })
const p4S1LockRatio = computed({ get: () => Number(p3Parameter('s1_lock_ratio', 0.7)), set: (v: number) => updateP3Parameter('s1_lock_ratio', v) })
const p4TrailActivateR = computed({ get: () => Number(p3Parameter('trail_activate_r', 1.8)), set: (v: number) => updateP3Parameter('trail_activate_r', v) })
const p4TrailDistanceR = computed({ get: () => Number(p3Parameter('trail_distance_r', 0.8)), set: (v: number) => updateP3Parameter('trail_distance_r', v) })
const compareOpen = ref(false)
const compareBusy = ref(false)
const compare = ref<any>(null)
function openRename() {
  if (!selected.value) return
  renameInstanceName.value = selected.value.instance.name
  dialogError.value = ''
  dialog.value = 'rename'
}
function openDelete() {
  if (!selected.value || !selected.value.paused || selected.value.instance.id === trader.instanceCatalog?.default_instance_id) return
  deleteTarget.value = { id: selected.value.instance.id, name: selected.value.instance.name }
  deleteConfirmation.value = ''
  dialogError.value = ''
  dialog.value = 'delete'
}
async function deleteInstance() {
  const target = deleteTarget.value
  if (busy.value || !target || deleteConfirmation.value !== target.name) return
  busy.value = true; dialogError.value = ''
  try {
    await api.traderInstanceRequest('action', target.id, { action: 'delete' })
    dialog.value = null
    await trader.selectInstance(trader.instanceCatalog?.default_instance_id || 'default')
    await trader.loadInstances()
    setNotice(`实例【${target.name}】已从活动列表移除，服务端历史文件保留。`)
  } catch (e) { setDialogError(e) }
  finally { busy.value = false }
}
async function commitRename() {
  if (busy.value || !selected.value) return
  const trimmed = renameInstanceName.value.trim()
  if (!trimmed) { setDialogError('实例名称不能为空'); return }
  busy.value = true; dialogError.value = ''
  try {
    await trader.instanceAction({ action: 'rename', name: trimmed })
    dialog.value = null
    setNotice(`实例已重命名为【${trimmed}】`)
  } catch (e) {
    setDialogError(e)
  } finally {
    busy.value = false
  }
}
const localDate = (timestamp: number) => {
  const d = new Date(timestamp); return new Date(d.getTime() - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16)
}
const from = ref(localDate(Date.now() - 30 * 86400000))
const to = ref(localDate(Date.now()))
const number = (v: unknown, digits = 2) => typeof v === 'number' && Number.isFinite(v) ? v.toFixed(digits) : '—'
const moduleLabel = (id: string) => ({ key_zone: '关键区域', zone_structure_v1: 'T1.8.1 结构保护', n_b5_six: '六品种 B5', b5_structural_exit_v1: 'B5 结构目标与固定止损', n_pattern: 'N 字形', n_exit_v1: '现有 N 字形退出', n_score_v1: '现有评分分档', fixed_v1: '计划手数', protect_only_v1: '保护价退出', n_p2: 'P2 · ATR / 原 S1', p2_fixed_exit_v1: 'P2 固定止损与原 S1', candidate_one_lot_v1: 'P2 固定一手', n_p3_v1: 'P3 · 金额预算', p3_exit_v1: 'P3 S1 / 分批追踪', risk_budget_v1: '含成本金额预算', n_p4_v1: 'P4', p4_exit_v1: 'P4 S1锁盈与延迟追踪', p4_fixed_s1_ak_exit_v1: 'P4 原生 S1 全平与反向 K 保护', p4_risk_budget_v1: 'P4 单手金额预算' }[id] || id)

const connectionTooltip = computed(() => {
  if (trader.errorMsg) return trader.errorMsg
  if (!trader.bridgeOnline) return '交易桥后台服务未启动或未连接'
  if (!trader.health?.connected) {
    return '正在连接 CTP 交易前置机。\n提示：在盘后结算、夜盘停盘、周末或节假日休市期间，期货公司/SimNow 通常会关闭前置服务端口，属正常重试状态；开市前会自动恢复连通。'
  }
  if (!trader.health?.authenticated || !trader.health?.logged_in) {
    return '交易前置机已连通，正在进行穿透式认证与资金账号登录…'
  }
  if (!trader.health?.ready) {
    return '已登录 CTP 柜台，正在同步资金账户与持仓记录…'
  }
  return 'CTP 柜台通信正常，资金与持仓已同步完成。'
})

function presetKey(p: { id?: string; definition: { strategy_id: string; code_version?: string } }): string {
  if (p.id) return p.id
  if (p.definition.strategy_id === 'n_p2' && p.definition.code_version === '2') return 'n_p2_v2'
  return p.definition.strategy_id
}

function zoneExitToggle(key: 'flat_before_weekend' | 'flat_before_holiday') {
  // Saved null parameters are the original strategy with both exits enabled.
  const read = () => JSON.parse(parameters.value) ?? { flat_before_weekend: true, flat_before_holiday: true }
  return computed({
    get: () => read()[key] === true,
    set: (enabled: boolean) => {
      parameters.value = JSON.stringify({ ...read(), [key]: enabled }, null, 2)
    },
  })
}
const zoneWeekendExit = zoneExitToggle('flat_before_weekend')
const zoneHolidayExit = zoneExitToggle('flat_before_holiday')
const isZone = computed(() => strategy.value?.strategy_id === 'key_zone')
const editing = ref({ id: '', revision: '' })
function selectStrategy(id: string) {
  const saved = trader.selectedInstanceId === editing.value.id
    && [...trader.strategyRevisions].reverse().find(row => row.strategy_id === id && row.definition && row.execution)
  if (saved && saved.definition && saved.execution) {
    strategy.value = { ...saved.definition }
    parameters.value = JSON.stringify(saved.definition.parameters ?? null, null, 2)
    config.value = { ...saved.execution }
  } else {
    applyPreset(id)
  }
}
function applyPreset(id: string) {
  const preset = presets.value.find(p => presetKey(p) === id || (id !== 'n_pattern' && p.definition.strategy_id === id))
  if (!preset) {
    if (id === 'n_pattern' && strategy.value) {
      strategy.value = { ...strategy.value, strategy_id: id, code_version: '1', exit_policy: 'n_exit_v1', sizing_policy: 'n_score_v1', parameters: null }
      parameters.value = 'null'
    }
    return
  }
  strategy.value = JSON.parse(JSON.stringify(preset.definition)) as StrategyDefinition
  parameters.value = JSON.stringify(strategy.value.parameters, null, 2)
  if (isZone.value) {
    if (config.value) Object.assign(config.value, {
      mode: config.value.mode === 'MonitorOnly' ? 'MonitorOnly' : 'SemiAuto',
      default_large_volume: 1, default_small_volume: 1, min_entry_risk_ticks: 0, filter_long_s1_wick: false,
    })
    return
  }
  if (isP4V5.value) {
    const catalog = trader.instanceCatalog
    const original = catalog?.instances.find(row => row.instance.id === catalog.default_instance_id)
    if (config.value && original?.config) {
      const { mode, quote_source } = config.value
      config.value = { ...original.config, mode, quote_source }
    }
    return
  }
  if (config.value) Object.assign(config.value, { min_entry_risk_ticks: 0, default_large_volume: 1, default_small_volume: 1, entry_offset_ticks: 0, exit_offset_ticks: 0, max_chase_ticks: 0, entry_wait_seconds: 3, order_wait_seconds: 3 })
}

const hasFeeProfile = computed(() => {
  const parameters = strategy.value?.parameters as Record<string, unknown> | null | undefined
  return Boolean(parameters && typeof parameters === 'object' && 'fees' in parameters && parameters.fees)
})
const hasCalendarProfile = computed(() => {
  const parameters = strategy.value?.parameters as Record<string, unknown> | null | undefined
  return Boolean(parameters && typeof parameters === 'object' && 'calendar' in parameters && parameters.calendar)
})
const latestFeeSchedule = ref<FeeScheduleView | null>(null)
const latestHolidayCalendar = ref<HolidayCalendarView | null>(null)
const currentFeeVersion = computed(() => {
  const parameters = strategy.value?.parameters as Record<string, any> | null | undefined
  const id = parameters?.fees?.id
  return typeof id === 'string' ? id : ''
})
const currentCalendar = computed(() => {
  const parameters = strategy.value?.parameters as Record<string, any> | null | undefined
  const cal = parameters?.calendar
  return cal && typeof cal === 'object' ? cal : null
})
const currentCalendarVersion = computed(() => {
  const id = currentCalendar.value?.id
  return typeof id === 'string' ? id : ''
})
const expectedCalendarVersion = computed(() => {
  const base = latestHolidayCalendar.value?.version || ''
  if (!base) return ''
  if (isP3.value && !base.startsWith('p3-10m-')) return `p3-10m-${base}`
  return base
})
const feeOutdated = computed(() => {
  const latest = latestFeeSchedule.value?.version
  return Boolean(latest && currentFeeVersion.value && latest !== currentFeeVersion.value)
})
const calendarOutdated = computed(() => {
  const expected = expectedCalendarVersion.value
  return Boolean(!isB5.value && expected && currentCalendarVersion.value && expected !== currentCalendarVersion.value)
})
const calendarCoverageInfo = computed(() => {
  const endStr = currentCalendar.value?.coverage_end
  if (typeof endStr !== 'string' || !endStr) return { text: '未声明', level: 'warn' as const }
  const parsed = Date.parse(endStr.replace(' ', 'T') + '+08:00')
  if (!Number.isFinite(parsed)) return { text: endStr, level: 'warn' as const }
  const days = Math.floor((parsed - Date.now()) / 86400000)
  if (parsed < Date.now()) return { text: `${endStr}（已过期）`, level: 'err' as const }
  if (days <= 3) return { text: `${endStr}（剩 ${Math.max(days, 0)} 天）`, level: 'warn' as const }
  return { text: `${endStr}（剩 ${days} 天）`, level: 'ok' as const }
})

async function loadReferenceVersions() {
  const [feeRes, calRes] = await Promise.allSettled([
    api.getFeeSchedule(),
    api.getHolidayCalendar(),
  ])
  if (feeRes.status === 'fulfilled') latestFeeSchedule.value = feeRes.value
  if (calRes.status === 'fulfilled') latestHolidayCalendar.value = calRes.value
}

async function refreshFees() {
  if (busy.value || !selected.value) return
  const confirmed = await confirmAction({
    title: '只刷新费用表',
    content: '将以服务端当前策略版本为基础，只把费用表替换为服务端全局活动费用表，并生成一个新的策略版本。手数、预算、出场等其它参数保持不变；本页未保存的修改不会带入。已有条件单与持仓继续按各自冻结的版本运行。',
    positiveText: '刷新费用表',
    type: 'warning',
  })
  if (!confirmed) return
  busy.value = true
  dialogError.value = ''
  try {
    const result = await trader.instanceAction<{
      refreshed: boolean
      fee_version: string
      previous_fee_version?: string | null
      strategy?: StrategyDefinition
    }>({ action: 'refresh_fees' })
    if (result?.strategy) {
      strategy.value = result.strategy
      parameters.value = JSON.stringify(result.strategy.parameters ?? {}, null, 2)
    }
    if (result?.refreshed) {
      setNotice(`费用表已刷新：${result.previous_fee_version || '旧版本'} → ${result.fee_version}，已生成新的策略版本。`)
    } else {
      setNotice(`当前费用表已是最新版本（${result?.fee_version || '参考版本'}），无需生成新版本。`)
    }
  } catch (e) {
    setDialogError(e)
  } finally {
    busy.value = false
  }
}

async function refreshCalendar() {
  if (busy.value || !selected.value || isB5.value) return
  const confirmed = await confirmAction({
    title: '只刷新交易日历',
    content: `将以服务端当前策略版本为基础，只把交易日历替换为全局活动日历${isP3.value ? '（P3 自动派生 p3-10m- 前缀并将禁开/强平提前 10 分钟）' : ''}，并生成一个新的策略版本。手数、预算、净RR、出场等其它自定义参数保持不变；本页未保存的修改不会带入。已有条件单与持仓继续按各自冻结的版本运行。`,
    positiveText: '刷新交易日历',
    type: 'warning',
  })
  if (!confirmed) return
  busy.value = true
  dialogError.value = ''
  try {
    const result = await trader.instanceAction<{
      refreshed: boolean
      calendar_version: string
      previous_calendar_version?: string | null
      strategy?: StrategyDefinition
    }>({ action: 'refresh_calendar' })
    if (result?.strategy) {
      strategy.value = result.strategy
      parameters.value = JSON.stringify(result.strategy.parameters ?? {}, null, 2)
    }
    if (result?.refreshed) {
      setNotice(`交易日历已刷新：${result.previous_calendar_version || '旧版本'} → ${result.calendar_version}，已生成新的策略版本。`)
    } else {
      setNotice(`当前交易日历已是最新版本（${result?.calendar_version || '参考版本'}），无需生成新版本。`)
    }
  } catch (e) {
    setDialogError(e)
  } finally {
    busy.value = false
  }
}

function openCreate(copy: boolean) {
  name.value = copy ? `${selected.value?.instance.name || '策略'} 副本` : 'N 字形策略'
  copyFrom.value = copy ? trader.selectedInstanceId : undefined
  createPreset.value = ''
  kind.value = 'paper'; simnow.value = emptySimnowLogin(); dialogError.value = ''; dialog.value = 'create'
}
async function openLogin() {
  if (!selected.value || busy.value) return
  const id = trader.selectedInstanceId
  loginTarget.value = id; dialogError.value = ''; simnow.value = emptySimnowLogin()
  simnow.value.user_id = selected.value.account.user_id || ''
  simnow.value.broker_id = selected.value.account.broker_id || '9999'
  savedCredentials.value = false; dialog.value = 'login'; busy.value = true
  try {
    const connection = await api.traderInstanceRequest<CtpConnectionSettings>('connection', id)
    simnow.value.broker_id = connection.broker_id || simnow.value.broker_id
    simnow.value.user_id = connection.user_id || simnow.value.user_id
    simnow.value.td_front = connection.td_front || simnow.value.td_front
    simnow.value.md_front = connection.md_front || ''
    simnow.value.app_id = connection.app_id || simnow.value.app_id
    savedCredentials.value = !!connection.password_saved && !!connection.auth_code_saved
    if (savedCredentials.value) simnow.value.auth_code = ''
  } catch (e) { setDialogError(`读取连接配置失败：${formatErrorMessage(e)}`) }
  finally { busy.value = false }
}
async function login() {
  if (busy.value) return
  busy.value = true; dialogError.value = ''; dialogStatus.value = '正在等待柜台验证账号、密码和认证码…'
  try {
    await trader.loginSimnow(loginTarget.value, { ...simnow.value })
    const result = await verifyCtpConnection(loginTarget.value)
    if (result.status === 'ready') {
      dialog.value = null
      setNotice('柜台登录成功，账号凭据已验证，资金与持仓已同步；策略启用状态未改变。')
    } else if (result.status === 'rejected') {
      throw new Error(result.message)
    } else {
      setDialogError(result.message)
    }
  } catch (e) { setDialogError(e) }
  finally { simnow.value.password = ''; dialogStatus.value = ''; busy.value = false }
}

type CtpVerification =
  | { status: 'ready' }
  | { status: 'rejected' | 'unconfirmed'; message: string }

async function verifyCtpConnection(instanceId: string, timeoutMs = 30000): Promise<CtpVerification> {
  const deadline = Date.now() + timeoutMs
  let lastProblem = ''
  while (Date.now() < deadline) {
    try {
      // Directly query the target instance so an overlapping store refresh or a
      // tab selection change cannot hide the login result.
      const snapshot = await api.traderInstanceRequest<LiveTraderSnapshot>('snapshot', instanceId)
      const health = snapshot.health
      if (health?.login_error && !health?.retry_pending) {
        const code = health.login_error_code == null ? '' : `（错误码 ${health.login_error_code}）`
        return { status: 'rejected', message: `柜台拒绝登录${code}：${health.login_error}。请核对交易密码、认证码和 AppID 后重试。` }
      }
      if (health?.ready) return { status: 'ready' }
      lastProblem = snapshot.execution_error || health?.sync_error || health?.message || lastProblem
    } catch (e) {
      lastProblem = formatErrorMessage(e)
    }
    await new Promise(resolve => window.setTimeout(resolve, 500))
  }
  return {
    status: 'unconfirmed',
    message: `实例已保持暂停，但 30 秒内未能确认柜台登录结果${lastProblem ? `：${lastProblem}` : '。可能处于休市或前置不可用状态'}。账号信息尚未验证，请稍后重新连接；确认成功前不要启用策略。`,
  }
}
function openConfigure() {
  strategyChangeNote.value = ''
  if (!selected.value) return
  editing.value = { id: selected.value.instance.id, revision: selected.value.strategy.revision }
  const saved = { ...(selected.value.config ?? {}) } as ExecutionConfig & { slippage_ticks?: number }
  const exitOffset = saved.exit_offset_ticks ?? saved.slippage_ticks ?? 2
  delete saved.slippage_ticks
  config.value = {
    quote_source: 'ctp',
    entry_offset_ticks: 0,
    max_chase_ticks: 0,
    entry_wait_seconds: 3,
    ...saved,
    exit_offset_ticks: exitOffset,
  }
  if (!config.value.quote_source) {
    config.value.quote_source = 'ctp'
  }
  strategy.value = { ...selected.value.strategy }
  parameters.value = JSON.stringify(selected.value.strategy.parameters ?? null, null, 2)
  renameInstanceName.value = selected.value.instance.name
  dialogError.value = ''
  dialog.value = 'configure'
  loadReferenceVersions().catch(() => {})
}
async function create() {
  if (busy.value) return
  busy.value = true; dialogError.value = ''; dialogStatus.value = ''; error.value = ''
  const creatingSimnow = kind.value === 'simnow'
  let createdInstanceId: string | null = null
  try {
    const id = `account-${crypto.randomUUID()}`
    let account: Record<string, unknown> = { id, name: name.value, kind: kind.value }
    if (kind.value === 'ctp') {
      account = { ...account, port: port.value, broker_id: broker.value.trim(), user_id: user.value.trim(), credential_ref: credential.value.trim() }
    } else if (kind.value === 'paper') {
      const mapping: Record<string, unknown> = {}
      for (const row of contracts.value) {
        if (!row.symbol.trim() || [row.multiplier, row.margin, row.open, row.close, row.today].some(v => v === '' || !Number.isFinite(Number(v)))) throw Error('请完整填写每个合约的乘数、保证金和手续费；费用可以明确填写 0')
        const symbol = row.symbol.trim().toUpperCase()
        if (mapping[symbol]) throw Error('模拟合约重复')
        mapping[symbol] = { multiplier: Number(row.multiplier), margin_rate: Number(row.margin) / 100,
          open_fee_per_lot: Number(row.open), close_fee_per_lot: Number(row.close), close_today_fee_per_lot: Number(row.today) }
      }
      account.config = { initial_balance: balance.value, contracts: mapping }
    }
    const preset = presets.value.find(p => presetKey(p) === createPreset.value || p.definition.strategy_id === createPreset.value)
    const candidateConfig: ExecutionConfig = { mode: 'SemiAuto', max_risk_percent: 1, daily_loss_limit_r: 3, default_large_volume: 1, default_small_volume: 1, order_wait_seconds: 3, entry_offset_ticks: 0, exit_offset_ticks: 0, max_chase_ticks: 0, entry_wait_seconds: 3, max_exit_slippage_ticks: 0, min_entry_risk_ticks: 0, quote_source: 'ctp' }
    if (creatingSimnow) dialogStatus.value = '正在创建暂停实例，并等待柜台验证账号、密码和认证码…'
    const result = await api.traderInstanceRequest<{ instance_id: string }>('create', undefined, { name: name.value, ...(creatingSimnow ? { simnow: { ...simnow.value } } : { account }), copy_from: copyFrom.value,
      ...(preset ? { strategy: preset.definition, ...(preset.definition.strategy_id === 'n_p4_v1' && preset.definition.code_version === '5' ? { copy_from: 'default' } : { config: candidateConfig }) } : {}) })
    // Record this before follow-up refreshes: the server may already have
    // created the instance even if a later client refresh fails.
    createdInstanceId = result.instance_id
    await trader.loadInstances(); await trader.selectInstance(result.instance_id)
    if (creatingSimnow) {
      const result = await verifyCtpConnection(createdInstanceId)
      if (result.status === 'ready') {
        dialog.value = null
        setNotice('已创建 CTP 策略实例，柜台已确认账号凭据且资金与持仓已同步；策略保持暂停，请核对配置后手动启用。')
      } else {
        loginTarget.value = createdInstanceId
        savedCredentials.value = false
        simnow.value.password = ''
        dialog.value = 'login'
        await nextTick()
        setDialogError(result.message)
      }
    } else {
      dialog.value = null
      setNotice('策略实例创建成功。')
    }
  } catch (e) {
    if (createdInstanceId && creatingSimnow) {
      loginTarget.value = createdInstanceId
      savedCredentials.value = false
      simnow.value.password = ''
      dialog.value = 'login'
      await nextTick()
      setDialogError(`实例已创建并保持暂停，但柜台登录验证未完成：${formatErrorMessage(e)}。请核对密码或认证码后重新连接。`)
    } else {
      setDialogError(e)
    }
  } finally { simnow.value.password = ''; dialogStatus.value = ''; busy.value = false }
}
async function save() {
  if (busy.value || !config.value || !strategy.value) return
  busy.value = true; dialogError.value = ''
  try {
    const verifyAccount = () => {
      if (!selected.value || trader.selectedInstanceId !== editing.value.id || selected.value.strategy.revision !== editing.value.revision)
        throw new Error('账户或策略版本已变化，请重新打开配置。')
      if (strategy.value?.strategy_id !== selected.value.strategy.strategy_id && !selected.value.paused)
        throw new Error('切换策略前请先暂停账户，处理未完成委托和持仓。')
    }
    verifyAccount()
    const trimmedRename = renameInstanceName.value.trim()
    if (!trimmedRename) throw new Error('实例名称不能为空')
    if (selected.value && trimmedRename !== selected.value.instance.name) {
      await trader.instanceAction({ action: 'rename', name: trimmedRename })
    }
    verifyAccount()
    const next = {
      ...strategy.value,
      parameters: JSON.parse(parameters.value),
    }
    if (isP3Single.value) {
      next.parameters = singleLotParameters(next.parameters)
    }
    // One operation commits module selection and execution parameters together.
    await trader.instanceAction({
      action: 'configure_strategy', expected_revision: editing.value.revision, strategy: next, config: config.value,
      note: strategyChangeNote.value.trim() || undefined,
    })
    dialog.value = null
    setNotice('配置已保存。')
  } catch (e) { setDialogError(e) } finally { busy.value = false }
}
async function togglePause() {
  if (!selected.value || busy.value) return
  busy.value = true; error.value = ''
  try { await trader.instanceAction({ action: selected.value.paused ? 'resume' : 'pause' }) }
  catch (e) { setInstanceError(e) } finally { busy.value = false }
}
async function loadComparison() {
  compareBusy.value = true; error.value = ''
  try {
    compare.value = await api.traderInstanceRequest('comparison', undefined, {
      from: Math.floor(new Date(from.value).getTime() / 1000), to: Math.floor(new Date(to.value).getTime() / 1000),
    })
  } catch (e) { setInstanceError(e) } finally { compareBusy.value = false }
}
async function showComparison() { compareOpen.value = !compareOpen.value; if (compareOpen.value) await loadComparison() }
function curve(samples: { equity: number; timestamp: number }[]) {
  if (samples.length < 2) return ''
  const low = Math.min(...samples.map(p => p.equity)), high = Math.max(...samples.map(p => p.equity))
  const start = samples[0].timestamp, duration = samples[samples.length - 1].timestamp - start
  return samples.map((p, i) => {
    const x = duration > 0 ? (p.timestamp - start) / duration : i / (samples.length - 1)
    return `${x * 160},${32 - (p.equity - low) / (high - low || 1) * 28}`
  }).join(' ')
}

const emit = defineEmits<{
  (e: 'open-window', instanceId: string, name?: string): void
}>()

function popOutWindow(instanceId?: string, instanceName?: string) {
  if (!instanceId) return
  emit('open-window', instanceId, instanceName)
  if (typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent('open-live-trader-window', { detail: { instanceId, name: instanceName } }))
  }
}

const instancePositionCounts = ref<Record<string, number>>({})

watch(
  [() => trader.selectedInstanceId, () => trader.activePositions.length],
  ([id, count]) => {
    if (id) {
      instancePositionCounts.value[id] = count
    }
  },
  { immediate: true },
)

function getActivePositionCount(instanceId: string): number {
  if (instanceId === trader.selectedInstanceId) {
    return trader.activePositions.length
  }
  return instancePositionCounts.value[instanceId] ?? 0
}

function onTabContextMenu(row: TraderInstanceRow, e: MouseEvent) {
  openContextMenu(e, {
    items: [
      {
        label: `在新窗口独立打开【${row.instance.name}】`,
        onClick: () => popOutWindow(row.instance.id, row.instance.name),
      },
      {
        label: '重命名实例',
        onClick: () => {
          if (row.instance.id !== trader.selectedInstanceId) {
            void trader.selectInstance(row.instance.id).then(() => openRename())
          } else {
            openRename()
          }
        },
      },
      {
        label: row.paused ? '恢复策略运行 (开始入场)' : '暂停策略新入场 (继续盯仓)',
        onClick: async () => {
          if (row.instance.id !== trader.selectedInstanceId) {
            await trader.selectInstance(row.instance.id)
          }
          await togglePause()
        },
      },
      {
        label: '克隆当前策略配置',
        divided: true,
        onClick: () => {
          if (row.instance.id !== trader.selectedInstanceId) {
            void trader.selectInstance(row.instance.id).then(() => openCreate(true))
          } else {
            openCreate(true)
          }
        },
      },
      {
        label: '配置策略与风控参数',
        onClick: () => {
          if (row.instance.id !== trader.selectedInstanceId) {
            void trader.selectInstance(row.instance.id).then(() => openConfigure())
          } else {
            openConfigure()
          }
        },
      },
      {
        label: '删除实例（保留历史文件）',
        disabled: row.instance.id === trader.instanceCatalog?.default_instance_id || !row.paused,
        onClick: async () => {
          if (row.instance.id !== trader.selectedInstanceId) await trader.selectInstance(row.instance.id)
          openDelete()
        },
      },
    ],
  })
}

// 标签栏横向滚动、滚轮平滑响应与激活实例视口自适应
const tabsTrackRef = ref<HTMLElement | null>(null)
const tabsSortableRef = ref<HTMLElement | null>(null)
const canScrollLeft = ref(false)
const canScrollRight = ref(false)
const hasOverflow = ref(false)
let tabsSortable: Sortable | null = null
let suppressTabClick = false
let suppressTabClickTimer: ReturnType<typeof setTimeout> | null = null

function onInstanceTabClick(id: string) {
  if (suppressTabClick) return
  void trader.selectInstance(id)
}

function setupTabsSortable(el: HTMLElement | null) {
  if (tabsSortable?.el === el) return
  tabsSortable?.destroy()
  tabsSortable = null
  if (!el) return
  tabsSortable = Sortable.create(el, {
    animation: 150,
    direction: 'horizontal',
    draggable: '.instance-tab-item[data-instance-id]',
    filter: '.tab-popout-btn',
    preventOnFilter: false,
    delay: 120,
    delayOnTouchOnly: true,
    touchStartThreshold: 3,
    forceFallback: true,
    fallbackTolerance: 6,
    fallbackOnBody: true,
    fallbackClass: 'instance-tab-fallback',
    ghostClass: 'instance-tab-ghost',
    chosenClass: 'instance-tab-chosen',
    onEnd: () => {
      suppressTabClick = true
      if (suppressTabClickTimer) clearTimeout(suppressTabClickTimer)
      suppressTabClickTimer = setTimeout(() => {
        suppressTabClick = false
        suppressTabClickTimer = null
      }, 150)
      const currentIds = orderedInstances.value.map((r) => r.instance.id)
      const newOrder = extractAndRestoreInstanceOrder(
        el,
        '.instance-tab-item[data-instance-id]',
        currentIds,
      )
      if (
        typeof trader.setInstanceOrder === 'function'
        && newOrder.length > 0
        && (newOrder.length !== currentIds.length || newOrder.some((id, idx) => id !== currentIds[idx]))
      ) {
        trader.setInstanceOrder(newOrder)
      }
      nextTick(() => updateScrollState())
    },
  })
}

watch(tabsSortableRef, (el) => setupTabsSortable(el), { immediate: true })

function updateScrollState() {
  const el = tabsTrackRef.value
  if (!el) return
  const { scrollLeft, scrollWidth, clientWidth } = el
  hasOverflow.value = scrollWidth > clientWidth + 2
  canScrollLeft.value = scrollLeft > 2
  canScrollRight.value = scrollLeft + clientWidth < scrollWidth - 2
}

function scrollTabs(direction: 'left' | 'right') {
  const el = tabsTrackRef.value
  if (!el) return
  const offset = direction === 'left' ? -220 : 220
  el.scrollBy({ left: offset, behavior: 'smooth' })
}

function scrollToActiveTab() {
  nextTick(() => {
    const el = tabsTrackRef.value?.querySelector('.instance-tab-item.is-active') as HTMLElement | null
    if (el) {
      el.scrollIntoView({ behavior: 'smooth', block: 'nearest', inline: 'nearest' })
    }
  })
}

function handleTabsWheel(e: WheelEvent) {
  const el = tabsTrackRef.value
  if (!el) return
  // 当存在横向溢出且常规垂直滚轮滚动时，直接转化为横向滑动，手感更顺畅
  if (e.deltaY !== 0 && el.scrollWidth > el.clientWidth) {
    el.scrollLeft += e.deltaY
    e.preventDefault()
    updateScrollState()
  }
}

let tabsResizeObserver: ResizeObserver | null = null

watch(tabsTrackRef, (el, prevEl) => {
  if (prevEl) {
    prevEl.removeEventListener('wheel', handleTabsWheel)
  }
  tabsResizeObserver?.disconnect()
  tabsResizeObserver = null
  if (el) {
    el.addEventListener('wheel', handleTabsWheel, { passive: false })
    tabsResizeObserver = new ResizeObserver(() => {
      updateScrollState()
    })
    tabsResizeObserver.observe(el)
    updateScrollState()
    scrollToActiveTab()
  }
}, { immediate: true })

onMounted(() => {
  updateScrollState()
  scrollToActiveTab()
})

onBeforeUnmount(() => {
  const el = tabsTrackRef.value
  if (el) {
    el.removeEventListener('wheel', handleTabsWheel)
  }
  tabsResizeObserver?.disconnect()
  tabsResizeObserver = null
  tabsSortable?.destroy()
  tabsSortable = null
  if (suppressTabClickTimer) clearTimeout(suppressTabClickTimer)
})

watch(
  orderedInstances,
  () => {
    nextTick(() => {
      updateScrollState()
    })
  },
  { deep: true },
)
</script>

<template>
  <section class="instances-panel" aria-label="策略实例与账户">
    <!-- 服务不支持或未准备好提示 -->
    <div v-if="!trader.instancesSupported || trader.instancesError" class="instance-status-banner" aria-live="polite">
      <div class="banner-content">
        <svg class="icon-svg banner-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
          <circle cx="12" cy="12" r="10" />
          <line x1="12" y1="8" x2="12" y2="12" />
          <line x1="12" y1="16" x2="12.01" y2="16" />
        </svg>
        <span>{{ trader.instancesLoading ? '正在检查多账户服务…' : trader.instancesError || '正在检查多账户服务…' }}</span>
      </div>
      <button type="button" class="btn btn-outline btn-sm" :disabled="trader.instancesLoading" @click="trader.loadInstances()">
        {{ trader.instancesLoading ? '检查中…' : '重新检查' }}
      </button>
    </div>

    <!-- 顶部综合控制工具栏（多实盘 Tab 切换 + 当前实例操作） -->
    <template v-if="trader.instancesSupported">
      <!-- 1. 实盘多 Tab 标签栏 -->
      <div class="instance-tabs-bar">
        <div class="instance-tabs-wrapper" :class="{ 'has-overflow-left': canScrollLeft, 'has-overflow-right': canScrollRight }">
          <div
            ref="tabsTrackRef"
            class="instance-tabs-track"
            @scroll="updateScrollState"
          >
            <!-- 顶层同级固定 Tab：账户总览 -->
            <div
              class="instance-tab-item overview-top-tab"
              :class="{ 'is-active': trader.viewMode === 'overview' }"
              title="多实例账户资金与持仓汇总视图"
              @click="trader.enterOverview()"
            >
              <svg class="icon-svg overview-tab-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <rect x="3" y="3" width="7" height="7" rx="1.2" />
                <rect x="14" y="3" width="7" height="7" rx="1.2" />
                <rect x="3" y="14" width="7" height="7" rx="1.2" />
                <rect x="14" y="14" width="7" height="7" rx="1.2" />
              </svg>
              <span class="tab-name">账户总览</span>
              <span
                v-if="trader.overviewSelectedIds.length > 0"
                class="tab-pos-badge font-num"
                title="已纳入汇总的实例数"
              >
                {{ trader.overviewSelectedIds.length }}
              </span>
            </div>

            <span class="tabs-overview-sep" />

            <div ref="tabsSortableRef" class="instance-tabs-sortable">
              <div
                v-for="row in orderedInstances"
                :key="row.instance.id"
                :data-instance-id="row.instance.id"
                class="instance-tab-item"
                :class="{
                  'is-active': trader.viewMode === 'instance' && row.instance.id === trader.selectedInstanceId,
                  'is-paused': row.paused,
                  'is-error': !!row.error,
                }"
                :title="`点击切换，左右拖动调整排序，右键查看更多操作\n实例：${row.instance.name}\n账号：${row.account.user_id || row.account.name || '本地模拟'}`"
                @click="onInstanceTabClick(row.instance.id)"
                @contextmenu="onTabContextMenu(row, $event)"
              >
                <!-- 运行状态指示点 -->
                <span
                  class="tab-dot"
                  :class="{
                    'is-running': !row.paused && !row.error,
                    'is-paused': row.paused,
                    'is-error': !!row.error,
                  }"
                />

                <!-- 行情状态点：配置的行情源正确不等于行情在推送 -->
                <span
                  class="tab-market-dot"
                  :class="`is-${marketByInstance.get(row.instance.id)?.tone || 'idle'}`"
                  :title="marketByInstance.get(row.instance.id)?.tip || '尚未取得行情观测'"
                />

                <!-- 实例名称（账号已移至下方资金卡及悬停提示，避免 Tab 拥挤） -->
                <span class="tab-name" :title="`${row.instance.name} · ${moduleLabel(row.strategy.strategy_id)} V${row.strategy.code_version}`">{{ row.instance.name }}</span>

                <!-- 账户类型小徽标 -->
                <span class="tab-kind" :class="row.account.kind">
                  {{ row.account.kind === 'paper' ? '模拟' : row.account.broker_id === '9999' ? 'SimNow' : 'CTP' }}
                </span>

                <!-- 在手持仓数量角标 -->
                <span
                  v-if="getActivePositionCount(row.instance.id) > 0"
                  class="tab-pos-badge font-num"
                  title="当前活跃在手持仓"
                >
                  {{ getActivePositionCount(row.instance.id) }}仓
                </span>

                <!-- 独立新窗口弹出盯盘小按钮 -->
                <button
                  type="button"
                  class="tab-popout-btn"
                  title="在独立新窗口打开此账户盯盘"
                  @click.stop="popOutWindow(row.instance.id, row.instance.name)"
                >
                  <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                    <path d="M12 6h-6a2 2 0 0 0 -2 2v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2 -2v-6" />
                    <path d="M11 13l9 -9" />
                    <path d="M15 4h5v5" />
                  </svg>
                </button>
              </div>
            </div>

            <!-- + 新建实盘快捷按钮 -->
            <button
              type="button"
              class="tab-new-btn"
              title="新建策略实例与交易账户"
              :disabled="busy"
              @click="openCreate(false)"
            >
              <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <line x1="12" y1="5" x2="12" y2="19" />
                <line x1="5" y1="12" x2="19" y2="12" />
              </svg>
              <span>新建实例</span>
            </button>
          </div>
        </div>

        <!-- 标签栏右侧全局操作 -->
        <div class="tabs-bar-right">
          <!-- 左右快速滚动翻页小按钮（仅在产生横向溢出时优雅呈现） -->
          <div v-if="hasOverflow" class="tab-scroll-nav-group">
            <button
              type="button"
              class="btn-tab-scroll"
              :disabled="!canScrollLeft"
              title="向左滚动实例标签"
              @click="scrollTabs('left')"
            >
              <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2">
                <polyline points="15 18 9 12 15 6" />
              </svg>
            </button>
            <button
              type="button"
              class="btn-tab-scroll"
              :disabled="!canScrollRight"
              title="向右滚动实例标签"
              @click="scrollTabs('right')"
            >
              <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2">
                <polyline points="9 18 15 12 9 6" />
              </svg>
            </button>
          </div>

          <button
            type="button"
            class="btn btn-sm btn-action"
            :class="{ 'is-active': compareOpen }"
            @click="showComparison"
          >
            <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <line x1="18" y1="20" x2="18" y2="10" />
              <line x1="12" y1="20" x2="12" y2="4" />
              <line x1="6" y1="20" x2="6" y2="14" />
            </svg>
            {{ compareOpen ? '收起对比' : '账户对比' }}
          </button>
        </div>
      </div>

      <!-- 2. 当前选中实盘的精简主工具条（仅在单实例模式展示） -->
      <div v-if="trader.viewMode === 'instance'" class="instance-active-toolbar">
        <div class="toolbar-left">
          <!-- 账户类型徽章 -->
          <span class="badge-kind" :class="selected?.account.kind">
            {{ accountLabel(selected?.account) }}
          </span>

          <!-- 实例运行 / 暂停状态快速切换 -->
          <button
            type="button"
            class="btn btn-sm btn-state"
            :class="selected?.paused ? 'is-paused' : 'is-running'"
            :disabled="busy"
            :title="selected?.paused ? '已暂停新入场，点击恢复运行' : '运行中，点击暂停新入场（继续管理现有持仓）'"
            @click="togglePause"
          >
            <span class="state-dot" />
            {{ selected?.paused ? '已暂停 (点击启用)' : '运行中 (点击暂停)' }}
          </button>

          <!-- 核心功能：在新窗口独立打开此账户盯盘 -->
          <button
            type="button"
            class="btn btn-sm btn-popout"
            title="在独立新窗口打开此账户，方便多屏或并排同时盯盘"
            :disabled="!selected"
            @click="popOutWindow(selected?.instance.id, selected?.instance.name)"
          >
            <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <path d="M12 6h-6a2 2 0 0 0 -2 2v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2 -2v-6" />
              <path d="M11 13l9 -9" />
              <path d="M15 4h5v5" />
            </svg>
            新窗口盯盘
          </button>
        </div>

        <!-- 右侧：前置连接状态、行情/路由诊断胶囊（点击展开详情）、以及低频实例管理下拉 -->
        <div class="toolbar-right">
          <!-- CTP 前置机连接状态徽章 -->
          <span
            v-if="selected?.account.kind === 'ctp'"
            class="badge-conn"
            :class="{
              'is-ready': trader.isReady,
              'is-syncing': trader.health?.sync_pending,
              'is-err': (trader.health?.login_error && !trader.health?.retry_pending) || trader.health?.sync_error,
            }"
            :title="connectionTooltip"
            role="status"
          >
            <span class="conn-dot" />
            {{ ctpConnectionLabel(trader.health, trader.bridgeOnline) }}
          </span>

          <!-- 行情与路由状态胶囊：常态紧凑单胶囊，异常时高亮，点击弹出完整链路诊断与切源面板 -->
          <n-popover v-if="selected" trigger="click" placement="bottom-end" :width="560" style="max-width: 92vw;">
            <template #trigger>
              <button
                type="button"
                class="market-route-pill"
                :class="`is-${marketRouteSummaryTone}`"
                :title="selectedMarketTip"
              >
                <span class="market-dot" />
                <span class="pill-main">{{ selectedMarket.label }}</span>
                <span class="pill-sep">·</span>
                <span class="pill-src font-num">
                  {{ routeInfo
                    ? routeSourceLabel(routeInfo.source_id || { kind: routeInfo.source as 'ctp' | 'tianqin', port: routeInfo.port ?? undefined })
                    : (selected?.config?.quote_source === 'ctp' ? 'CTP行情' : '天勤行情') }}
                </span>
                <template v-if="routeInfo">
                  <span class="pill-sep">·</span>
                  <span class="pill-state">{{ routeStateText }}</span>
                </template>
                <template v-if="selectedMarketRow">
                  <span class="pill-meta font-num">({{ selectedMarketRow.contracts }}合约 · {{ selectedMarketRow.quotes_last_minute }}笔/分)</span>
                </template>
                <span class="pill-caret">▾</span>
              </button>
            </template>

            <div class="market-route-popover">
              <!-- 实例级行情观测条 -->
              <div
                class="market-strip"
                :class="`is-${selectedMarket.tone}`"
                :title="selectedMarketTip"
                role="status"
              >
                <span class="market-dot" />
                <strong class="market-strip-label">{{ selectedMarket.label }}</strong>
                <template v-if="selectedMarketRow">
                  <span class="market-strip-sep">|</span>
                  <span>最后行情 <b class="font-num">{{ formatClock(selectedMarketRow.last_quote_at) }}</b></span>
                  <span v-if="selectedMarketRow.last_instrument" class="market-strip-dim">（{{ selectedMarketRow.last_instrument }}）</span>
                  <span class="market-strip-sep">|</span>
                  <span>近 1 分钟 <b class="font-num">{{ selectedMarketRow.quotes_last_minute }}</b> 笔</span>
                  <span class="market-strip-sep">|</span>
                  <span>订阅 <b class="font-num">{{ selectedMarketRow.contracts }}</b> 合约</span>
                </template>
                <template v-if="selectedMarketRow?.bridge">
                  <span class="market-strip-sep">|</span>
                  <span>
                    序列 <b class="font-num">{{ selectedMarketRow.bridge.latest_seq_id }}</b>
                    <span class="market-strip-seq" :class="selectedMarketRow.bridge.seq_advancing ? 'is-up' : 'is-flat'">
                      {{ selectedMarketRow.bridge.seq_advancing ? '↑' : '→' }}
                    </span>
                    （1 分钟 +{{ selectedMarketRow.bridge.seq_delta_60s }}）
                  </span>
                  <span class="market-strip-sep">|</span>
                  <span>
                    桥接 <b class="font-num">{{ selectedMarketRow.bridge.port }}</b>
                    <span v-if="!selectedMarketRow.bridge_is_feed" class="market-strip-dim">·仅参考</span>
                  </span>
                  <span class="market-strip-sep">|</span>
                  <span>桥接 tick {{ formatAge(selectedMarketRow.bridge.secs_since_tick) }}前</span>
                </template>
                <template v-else-if="selectedMarketRow?.port">
                  <span class="market-strip-sep">|</span>
                  <span class="market-strip-dim">桥接 {{ selectedMarketRow.port }}（未采到行情健康）</span>
                </template>
                <span v-if="marketRouteHint" class="market-strip-warn">{{ marketRouteHint }}</span>
                <span v-if="trader.marketHealthError" class="market-strip-warn">观测中断：{{ trader.marketHealthError }}</span>
              </div>

              <!-- 行情路由：全局单流由谁供数、健康判定结论、以及手动切换 -->
              <div v-if="routeInfo" class="route-panel" :class="`is-${routeTone}`" role="status">
                <div class="route-line">
                  <strong class="route-title">行情路由</strong>
                  <span class="route-badge">{{ routeStateText }}</span>
                  <span v-if="routeModeText" class="route-dim">{{ routeModeText }}</span>
                  <span v-if="routeInfo.epoch != null" class="route-dim">epoch {{ routeInfo.epoch }}</span>
                  <span class="route-source">当前 {{ routeSourceLabel(routeInfo.source_id || { kind: routeInfo.source as 'ctp' | 'tianqin', port: routeInfo.port ?? undefined }) }}</span>
                  <span v-if="routeInfo.next_candidate" class="route-dim">下一候选 {{ routeSourceLabel(routeInfo.next_candidate) }}</span>
                  <span v-if="routeForcedText" class="route-forced">{{ routeForcedText }}</span>
                  <span v-if="routeInfo.down" class="route-warn">当前源断流</span>
                  <span v-else-if="routeInfo.shadow_target" class="route-shadow">auto 会切到 {{ routeSourceLabel(routeInfo.shadow_target) }}</span>
                  <span v-if="routeInfo.pending_target" class="route-shadow">待提交 {{ routeInfo.pending_target }}</span>
                  <span v-if="routeInfo.failures != null && (routeInfo.fail_threshold || 0) > 0" class="route-dim">
                    连续失败 {{ routeInfo.failures }} 次（阈值 {{ routeInfo.fail_threshold }}）
                  </span>
                  <span v-if="routeShadowHint" class="route-dim">{{ routeShadowHint }}</span>
                  <button
                    v-if="routeForced"
                    type="button"
                    class="route-btn"
                    :disabled="routeBusy"
                    title="清空 forced_source / forced_ctp_port，回到配置的 mode 规则"
                    @click="releaseRoute"
                  >
                    解除手动绑定
                  </button>
                </div>

                <div v-if="routeInfo.coverage?.known" class="route-line route-coverage">
                  <span>L1 <b class="font-num">{{ pct(routeInfo.coverage.l1) }}</b></span>
                  <span>L3 <b class="font-num">{{ pct(routeInfo.coverage.l3) }}</b></span>
                  <span v-for="[exchange, ratio] in routeExchangePairs" :key="exchange">
                    {{ exchange }} <b class="font-num">{{ pct(ratio) }}</b>
                  </span>
                  <span v-if="routeInfo.coverage.stale_only" class="route-warn">全是陈旧快照</span>
                  <span v-else-if="routeInfo.coverage.warming" class="route-dim">建立基线中</span>
                </div>
                <div v-else-if="routeInfo.coverage" class="route-line route-dim">当前源没有逐合约遥测（天勤 / 旧桥），不做覆盖判定</div>

                <div v-if="routeUnvalid.length" class="route-line route-warn">
                  缺有效行情：{{ routeUnvalidText }}
                </div>

                <div v-if="routeBlocked.length" class="route-line route-warn">
                  阻断新增开仓：{{ routeBlocked.join('、') }}
                </div>

                <div class="route-line route-candidates">
                  <span class="route-dim">候选</span>
                  <button
                    v-for="candidate in routeCandidates"
                    :key="candidateKey(candidate)"
                    type="button"
                    class="route-chip"
                    :class="{
                      'is-active': isActiveSource(candidate),
                      'is-blocked': !candidate.eligible && !isActiveSource(candidate),
                    }"
                    :disabled="routeBusy || isActiveSource(candidate) || !candidate.eligible"
                    :title="candidateHint(candidate)"
                    @click="switchRoute(candidate)"
                  >
                    {{ routeSourceLabel(candidate.source) }}
                    <em v-if="isActiveSource(candidate)">当前</em>
                    <em v-else-if="candidate.probe_coverage != null">{{ pct(candidate.probe_coverage) }}</em>
                    <em v-else-if="candidate.reason === 'disabled_by_config'">已排除</em>
                    <em v-else-if="!candidate.eligible">不可用</em>
                  </button>
                  <span v-if="routeNotice" class="route-dim">{{ routeNotice }}</span>
                </div>
              </div>
              <MarketRouteStats v-if="routeInfo?.statistics" :stats="routeInfo.statistics" />
            </div>
          </n-popover>

          <!-- 低频实例管理菜单（重命名 / 登录认证 / 配置 / 克隆 / 删除） -->
          <n-dropdown
            trigger="click"
            placement="bottom-end"
            :options="manageMenuOptions"
            @select="onManageSelect"
          >
            <button type="button" class="btn btn-sm btn-action" :disabled="busy || !selected">
              <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <circle cx="12" cy="12" r="3" />
                <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z" />
              </svg>
              管理 ▾
            </button>
          </n-dropdown>
        </div>
      </div>

      <!-- 仅在行情断流 / 阻断开仓 / 观测中断时展示的紧凑告警条 -->
      <div v-if="trader.viewMode === 'instance' && selected && hasRouteCriticalWarning" class="route-critical-banner" role="alert">
        <span class="market-dot" />
        <span v-if="routeInfo?.down">当前行情源断流</span>
        <span v-if="routeBlocked.length">阻断新增开仓：{{ routeBlocked.join('、') }}</span>
        <span v-if="trader.marketHealthError">观测中断：{{ trader.marketHealthError }}</span>
        <span class="route-critical-hint">点击上方行情胶囊可查看详情或切换源</span>
      </div>

      <!-- 实例消息反馈横条（仅挂靠当前实例自身的操作提示） -->
      <div v-if="error" role="alert" class="alert-bar is-error">
        <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
          <circle cx="12" cy="12" r="10" />
          <line x1="15" y1="9" x2="9" y2="15" />
          <line x1="9" y1="9" x2="15" y2="15" />
        </svg>
        <span class="alert-text">{{ error }}</span>
        <button type="button" class="btn-dismiss" title="关闭提示" @click="error = ''">✕</button>
      </div>

      <div v-if="notice" role="status" class="alert-bar is-notice">
        <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
          <circle cx="12" cy="12" r="10" />
          <line x1="12" y1="16" x2="12" y2="12" />
          <line x1="12" y1="8" x2="12.01" y2="8" />
        </svg>
        <span class="alert-text">{{ notice }}</span>
        <button type="button" class="btn-dismiss" title="关闭提示" @click="notice = ''">✕</button>
      </div>

      <!-- 账户对比面板（优雅抽屉式展开） -->
      <div v-if="compareOpen" class="account-comparison-drawer">
        <div class="drawer-header">
          <div class="drawer-title">
            <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <line x1="18" y1="20" x2="18" y2="10" />
              <line x1="12" y1="20" x2="12" y2="4" />
              <line x1="6" y1="20" x2="6" y2="14" />
            </svg>
            <span>多策略/多账户实盘与模拟净值对比</span>
          </div>

          <div class="drawer-controls">
            <label class="date-label">开始 <input v-model="from" type="datetime-local" class="input-date"></label>
            <label class="date-label">结束 <input v-model="to" type="datetime-local" class="input-date"></label>
            <button type="button" class="btn btn-sm btn-primary" :disabled="compareBusy" @click="loadComparison">
              {{ compareBusy ? '计算中…' : '刷新对比' }}
            </button>
            <button type="button" class="btn btn-sm btn-outline" @click="compareOpen = false">收起</button>
          </div>
        </div>

        <div class="table-scroll">
          <table class="comparison-table">
            <thead>
              <tr>
                <th>策略 / 账户</th>
                <th>类型</th>
                <th>净值走势</th>
                <th>净值变化</th>
                <th>收益率</th>
                <th>最大回撤</th>
                <th>完整交易</th>
                <th>毛胜率</th>
                <th>毛盈亏因子</th>
                <th>最大保证金</th>
                <th>观察费用</th>
                <th>数据质量</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="row in compare?.instances" :key="row.instance.id" :class="{ 'row-active': row.instance.id === trader.selectedInstanceId }">
                <td>
                  <div class="inst-cell">
                    <span class="inst-name-text">{{ row.instance.name }}</span>
                    <small class="inst-sub-text">{{ row.account.name }}</small>
                  </div>
                </td>
                <td><span class="badge-kind" :class="row.account.kind">{{ accountLabel(row.account) }}</span></td>
                <td>
                  <svg v-if="row.sample_count > 1" viewBox="0 0 160 36" width="160" height="36" class="equity-chart" aria-label="账户净值走势">
                    <polyline :points="curve(row.equity_curve)" fill="none" stroke="#2563eb" stroke-width="1.8" />
                  </svg>
                  <span v-else class="text-muted">样本不足</span>
                </td>
                <td :class="(row.net_profit || 0) >= 0 ? 'text-up' : 'text-down'">{{ number(row.net_profit) }}</td>
                <td :class="(row.return_pct || 0) >= 0 ? 'text-up' : 'text-down'">{{ number(row.return_pct) }}%</td>
                <td>{{ number(row.max_drawdown_pct) }}%</td>
                <td>{{ row.trades }}</td>
                <td>{{ number(row.win_rate_pct) }}%</td>
                <td>{{ number(row.profit_factor) }}</td>
                <td>{{ number(row.max_margin) }}</td>
                <td>{{ number(row.observed_fees) }}</td>
                <td>
                  <span v-if="!row.quality_flags?.length" class="quality-badge is-good">完整</span>
                  <span v-else class="quality-badge is-warn">
                    {{ row.quality_flags.map((q: string) => ({ quote_gap: '行情有缺口', equity_sample_gap: '净值缺样本', fees_unconfirmed: '费用待确认', insufficient_samples: '样本不足' }[q] || q)).join('、') }}
                  </span>
                </td>
                <td>
                  <button
                    type="button"
                    class="btn btn-xs btn-popout-table"
                    title="新窗口独立盯盘"
                    @click="popOutWindow(row.instance.id, row.instance.name)"
                  >
                    新窗口盯盘
                  </button>
                </td>
              </tr>
            </tbody>
          </table>
        </div>

        <div v-if="compare?.signal_pairs?.length" class="drawer-pairs">
          <p v-for="pair in compare?.signal_pairs" :key="`${pair.baseline_instance_id}:${pair.candidate_instance_id}`" class="pair-hint">
            <strong>{{ trader.instanceCatalog?.instances.find(r => r.instance.id === pair.candidate_instance_id)?.instance.name }}</strong> 相对
            <strong>{{ trader.instanceCatalog?.instances.find(r => r.instance.id === pair.baseline_instance_id)?.instance.name }}</strong>：
            同源完整信号 {{ pair.paired_signals }} 笔，毛收益差额
            <span :class="(pair.gross_profit_difference || 0) >= 0 ? 'text-up' : 'text-down'">{{ number(pair.gross_profit_difference) }} 元</span>。
          </p>
        </div>
        <p class="drawer-footer-note">{{ compare?.note || '各账户可能只有部分区间的数据；交易胜率与盈亏因子按毛收益计算，未平仓交易不计入。净值样本每分钟保存一次。' }}</p>
      </div>

      <!-- 弹窗设计：创建 / 登录 / 配置 / 重命名 / 删除 -->
      <div v-if="dialog" class="modal-backdrop">
        <form class="instance-dialog" @submit.prevent="dialog === 'create' ? create() : dialog === 'login' ? login() : dialog === 'rename' ? commitRename() : dialog === 'delete' ? deleteInstance() : save()">
          <div class="dialog-header">
            <h3>{{ dialog === 'create' ? '创建策略实例' : dialog === 'login' ? (simnow.broker_id === '9999' || (!simnow.broker_id && loginSelected?.account.broker_id === '9999') ? 'SimNow 仿真账户登录' : 'CTP 账户登录 / 认证配置') : dialog === 'rename' ? '重命名策略实例' : dialog === 'delete' ? '删除策略实例' : '配置策略与执行参数' }}</h3>
            <button type="button" class="btn-close" :disabled="busy" @click="dialog = null">✕</button>
          </div>

          <div class="dialog-body">
            <!-- 弹窗专属错误提示：独立显示于弹窗内，绝不污染外层实例 Tab -->
            <div v-if="dialogError" role="alert" class="alert-bar is-error dialog-error-bar">
              <svg class="icon-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <circle cx="12" cy="12" r="10" />
                <line x1="15" y1="9" x2="9" y2="15" />
                <line x1="9" y1="9" x2="15" y2="15" />
              </svg>
              <span class="alert-text">{{ dialogError }}</span>
              <button type="button" class="btn-dismiss" title="关闭提示" @click="dialogError = ''">✕</button>
            </div>
            <div v-if="dialogStatus" role="status" class="alert-bar is-pending dialog-status-bar">
              <span class="status-spinner" aria-hidden="true" />
              <span class="alert-text">{{ dialogStatus }}</span>
            </div>

            <!-- 创建实例 -->
            <template v-if="dialog === 'create'">
              <div class="form-row">
                <label class="form-label">实例名称</label>
                <input v-model="name" class="form-input" required maxlength="160" placeholder="例如：N字形螺纹实盘">
              </div>
              <p v-if="copyFrom" class="field-hint">将复制当前所选策略的模块及参数；条件单、在手持仓、交易历史与资金均完全独立。</p>

              <div class="form-row">
                <label class="form-label">策略方案预设</label>
                <select v-model="createPreset" class="form-select">
                  <option value="">{{ copyFrom ? '沿用所选策略配置' : '现有 N 字形策略' }}</option>
                  <option v-for="p in presets" :key="presetKey(p)" :value="presetKey(p)">{{ p.label }}</option>
                </select>
              </div>
              <p v-if="createPreset === 'key_zone'" class="field-hint">T1.8.1 固定一手，默认半自动。按结构设置止损，默认允许跨周末和节假日持仓。</p>
              <p v-else-if="createPreset === 'n_p4_v1' && presets.some(p => p.definition.strategy_id === 'n_p4_v1' && p.definition.code_version === '5')" class="field-hint">P4 V5 高顺 B 固定两手。仅能化八品种，首次触价检查 ER23 和同行方向。1R 平一手，余仓保本追踪。其余执行配置沿用默认实例。</p>
              <p v-else-if="createPreset === 'n_p4_v3' || createPreset === 'n_p4_v1'" class="field-hint">P4 V3 固定一手，默认风险预算 600 元。到原生 S1 全平，+1R 前的首根完整反向 15m K 可收紧一次止损。</p>
              <p v-else-if="createPreset === 'n_p3_v1'" class="field-hint">P3 V6 按 600 元含成本预算最多开一手。沿用 V5 准入，符合开盘快速到价条件时转入 5 分钟 AK 保护。</p>
              <p v-else-if="createPreset === 'n_p2_v2'" class="field-hint">P2 V2 准入门槛评分为 2.5（原版 P2 为 3.0），其余固定一手、10 tick 最小风险与 ATR 过滤规则保持一致。</p>
              <p v-else-if="createPreset" class="field-hint">默认半自动，最小止损距离与休市前平仓由所选策略决定。创建后请核对费用与日历；六品种 B5 固定交易 EG、PP、PVC、JD、SR、CJ。</p>

              <div class="form-row">
                <label class="form-label">账户类型</label>
                <select v-model="kind" class="form-select">
                  <option value="paper">本地模拟账户（无柜台连接，独立账本撮合）</option>
                  <option value="simnow">CTP 柜台直连（实盘 / 仿真，在线填写凭据并自动连接）</option>
                  <option value="ctp">高级：引用服务端已有凭据（手动配置的 ctp_credentials 文件）</option>
                </select>
              </div>

              <SimnowLoginFields v-if="kind === 'simnow'" v-model="simnow" />

              <template v-if="kind === 'ctp'">
                <div class="form-grid">
                  <div class="form-row"><label class="form-label">券商编号 (BrokerID)</label><input v-model="broker" class="form-input" required></div>
                  <div class="form-row"><label class="form-label">用户编号 (UserID)</label><input v-model="user" class="form-input" required></div>
                  <div class="form-row"><label class="form-label">独立桥接端口</label><input v-model.number="port" type="number" min="1" max="65535" class="form-input" required></div>
                  <div class="form-row"><label class="form-label">服务端凭据名称</label><input v-model="credential" pattern="[A-Za-z0-9_-]+" class="form-input" required placeholder="如 account_b"></div>
                </div>
                <p class="field-hint">由服务端 ctp_credentials 目录中同名 JSON 文件提供凭据。页面只保存引用，账户身份必须与文件严格一致。</p>
              </template>

              <template v-else-if="kind === 'paper'">
                <div class="form-row">
                  <label class="form-label">初始资金 (元)</label>
                  <input v-model.number="balance" type="number" min="1" step="any" class="form-input" required>
                </div>
                <p class="field-hint">按实际合约填写撮合参数。手续费单位为元/手，填写 0 表示零手续费；未配置的合约拒绝开仓。</p>

                <fieldset v-for="(row, index) in contracts" :key="index" class="contract-fieldset">
                  <legend>合约配置 #{{ index + 1 }}</legend>
                  <div class="contract-fields">
                    <div class="form-row"><label class="form-label">实际合约</label><input v-model="row.symbol" class="form-input" placeholder="例如 rb2701" required></div>
                    <div class="form-row"><label class="form-label">合约乘数</label><input v-model="row.multiplier" type="number" min="0.000001" step="any" class="form-input" required></div>
                    <div class="form-row"><label class="form-label">保证金率 %</label><input v-model="row.margin" type="number" min="0.000001" max="100" step="any" class="form-input" required></div>
                    <div class="form-row"><label class="form-label">开仓费 (元/手)</label><input v-model="row.open" type="number" min="0" step="any" class="form-input" required></div>
                    <div class="form-row"><label class="form-label">平昨费 (元/手)</label><input v-model="row.close" type="number" min="0" step="any" class="form-input" required></div>
                    <div class="form-row"><label class="form-label">平今费 (元/手)</label><input v-model="row.today" type="number" min="0" step="any" class="form-input" required></div>
                  </div>
                  <button v-if="contracts.length > 1" type="button" class="btn btn-sm btn-danger mt-2" @click="contracts.splice(index, 1)">移除此合约</button>
                </fieldset>
                <button type="button" class="btn btn-sm btn-outline mt-2" @click="contracts.push({ symbol: '', multiplier: '', margin: '', open: '', close: '', today: '' })">+ 添加更多合约</button>
              </template>
              <p class="field-hint">新创建的实例默认保持暂停状态，核对配置无误后手动启用。新实例仅接收创建后的新信号。</p>
            </template>

            <!-- 登录 / 重新连接 CTP 柜台 -->
            <template v-else-if="dialog === 'login'">
              <div class="dialog-desc">
                当前正在连接 <strong>{{ loginSelected?.instance.name }}</strong>（{{ loginSelected?.account.name }}）。提交后将使用最新凭据重建账户专属通信桥，并重新同步资金、在手持仓与在途委托。
              </div>
              <SimnowLoginFields v-model="simnow" :saved="savedCredentials" :lock-user="!!loginSelected?.account.user_id" />
            </template>

            <!-- 快捷重命名策略实例 -->
            <template v-else-if="dialog === 'rename'">
              <div class="dialog-desc">
                重命名当前实例（席位显示名称）。此操作仅更改各窗口和下拉框的识别名称，不会影响底层交易或账户资金。
              </div>
              <div class="form-row">
                <label class="form-label">实例名称</label>
                <input
                  v-model="renameInstanceName"
                  class="form-input"
                  required
                  maxlength="160"
                  placeholder="例如：螺纹实盘1号、模拟测试A"
                  autofocus
                >
              </div>
            </template>

            <!-- 配置策略参数 -->
            <template v-else-if="dialog === 'delete' && deleteTarget">
              <p class="dialog-desc">将从活动列表移除 <strong>{{ deleteTarget.name }}</strong>。服务端历史文件会保留，但交易页不再显示这个实例。服务器仅允许删除已暂停且没有未完成条件单、委托或持仓的实例。</p>
              <div class="form-row">
                <label class="form-label">输入实例名称以确认：{{ deleteTarget.name }}</label>
                <input v-model="deleteConfirmation" class="form-input" autocomplete="off" required>
              </div>
            </template>

            <template v-else-if="config && strategy">
              <!-- 实例名称 -->
              <div class="form-row">
                <label class="form-label">
                  实例名称
                  <span class="label-tip">席位与盯盘显示名称</span>
                </label>
                <input
                  v-model="renameInstanceName"
                  class="form-input"
                  required
                  maxlength="160"
                  placeholder="例如：螺纹实盘1号"
                >
              </div>

              <!-- 快速套用策略模板 -->
              <div class="preset-load-row">
                <span class="ctrl-label">快速套用策略模板:</span>
                <div class="preset-buttons">
                  <button v-for="p in presets" :key="presetKey(p)" type="button" class="btn btn-xs btn-outline" @click="applyPreset(presetKey(p))">
                    {{ p.label }}
                  </button>
                </div>
              </div>

              <!-- 基础数据版本：局部刷新费用表或交易日历，不重置自定义策略参数 -->
              <div v-if="hasFeeProfile || hasCalendarProfile" class="preset-load-row ref-data-panel">
                <div class="ref-data-title">基础数据版本</div>
                <div v-if="hasFeeProfile" class="ref-data-item">
                  <span class="ctrl-label">费用表</span>
                  <div class="ref-data-meta">
                    <code class="ref-data-code">{{ currentFeeVersion || '未知版本' }}</code>
                    <span v-if="feeOutdated" class="ref-badge is-warn">可更新 → {{ latestFeeSchedule?.version }}</span>
                    <span v-else-if="latestFeeSchedule?.version" class="ref-badge is-ok">已最新</span>
                  </div>
                  <button
                    type="button"
                    class="btn btn-xs btn-outline"
                    :disabled="busy"
                    :title="`仅替换费用表为 ${latestFeeSchedule?.version || '服务端活动版本'}，不重置其它参数`"
                    @click="refreshFees"
                  >
                    刷新费用表
                  </button>
                </div>
                <div v-if="hasCalendarProfile" class="ref-data-item">
                  <span class="ctrl-label">交易日历</span>
                  <div class="ref-data-meta">
                    <code class="ref-data-code">{{ currentCalendarVersion || '未知版本' }}</code>
                    <span class="ref-badge" :class="`is-${calendarCoverageInfo.level}`">{{ calendarCoverageInfo.text }}</span>
                    <span v-if="isB5" class="ref-badge is-frozen">B5 已冻结</span>
                    <span v-else-if="calendarOutdated" class="ref-badge is-warn">可更新 → {{ expectedCalendarVersion }}</span>
                    <span v-else-if="expectedCalendarVersion" class="ref-badge is-ok">已最新</span>
                  </div>
                  <button
                    type="button"
                    class="btn btn-xs btn-outline"
                    :disabled="busy || isB5"
                    :title="isB5 ? 'B5 策略固定使用冻结日历，不支持跟随全局日历刷新' : `仅替换交易日历为 ${expectedCalendarVersion || '服务端活动版本'}，不重置手数/预算/净RR等参数`"
                    @click="refreshCalendar"
                  >
                    刷新日历
                  </button>
                </div>
                <span class="field-hint">局部刷新只替换对应表并生成新策略版本，保留手数、预算、净RR、出场等自定义参数；全局版本在「设置 → 全局费用表 / 全局交易日历」维护。</span>
              </div>

              <div class="form-row">
                <label class="form-label" for="strategy-change-note">变更备注（可选）</label>
                <input id="strategy-change-note" v-model="strategyChangeNote" class="form-input"
                  maxlength="240" placeholder="例如：切换到 P3 V4，观察单手全平表现">
              </div>

              <div class="form-grid">
                <div class="form-row">
                  <label class="form-label">信号模块</label>
                  <span class="field-hint">切换前请暂停账户并清理委托、条件单和持仓。切回时载入本账户上次配置，请核对运行模式后再恢复。</span>
                  <select v-model="strategy.strategy_id" class="form-select" @change="selectStrategy(strategy.strategy_id)">
                    <option v-for="id in strategyIds" :key="id" :value="id">{{ moduleLabel(id) }}</option>
                  </select>
                </div>

                <div class="form-row">
                  <label class="form-label">代码版本</label>
                  <select v-model="strategy.code_version" class="form-select" @change="onStrategyVersionChanged">
                    <option v-for="s in trader.instanceCatalog?.modules.strategies.filter(s => s.id === strategy?.strategy_id)" :key="s.version" :value="s.version">{{ s.version }}</option>
                  </select>
                  <span v-if="isZone" class="field-hint">固定一手，后两根 15 分钟线有效。1R 后按结构保护。休市前撤销待开仓单，已有持仓按下方设置处理。</span>
                  <span v-else-if="isP4V5" class="field-hint">高顺 B 只接收能化八品种，评分 ≥ 2.5，首次触价检查高 ER 和同行方向。固定两手，不按评分分档。套用时复制默认实例配置，保留本实例模式和行情源。</span>
                  <span v-else-if="isP4V4" class="field-hint">P4 V4（开发中）：V3 基础 + ATR20/ATR60 扩张态门槛；0=仅记录，&gt;0 拦截低于门槛的信号。</span>
                  <span v-else-if="isP4V3" class="field-hint">P4 V3：原生 S1 全平与首根反向 K 保护。</span>
                  <span v-else-if="isP4" class="field-hint">P4 V2：S1 锁盈与延迟追踪。</span>
                  <span v-else-if="isP3V6" class="field-hint">持仓有利跳空、开盘未达 S1，60 秒内首次触及原生 S1 时暂停固定止盈。完整反向 5 分钟 K 线极值外一跳保护，只收紧。</span>
                  <span v-else-if="isP3FixedRr" class="field-hint">V5 固定最多一手，净盈亏比门槛 0.6，到目标全平。</span>
                  <span v-else-if="isP3Single" class="field-hint">固定最多一手，到目标全平。成交后自动记录两套影子对比。</span>
                  <span v-else-if="isP3 && strategy.code_version === '3'" class="field-hint">计划目标距离大于 3.5 ATR 时过滤新开仓信号。</span>
                  <span v-else-if="strategy.strategy_id === 'n_p2' && strategy.code_version === '2'" class="field-hint">P2 V2：准入门槛评分为 2.5（v1 为 3.0）。</span>
                  <span v-else-if="strategy.strategy_id === 'n_p2' && strategy.code_version === '1'" class="field-hint">P2 原版：准入门槛评分为 3.0。</span>
                </div>

                <div class="form-row">
                  <label class="form-label">退出模块</label>
                  <select v-model="strategy.exit_policy" class="form-select" :disabled="isZone || isBudgeted || isP4V5">
                    <option v-for="id in trader.instanceCatalog?.modules.exit_policies" :key="id" :value="id">{{ moduleLabel(id) }}</option>
                  </select>
                </div>

                <div class="form-row">
                  <label class="form-label">仓位模块</label>
                  <select v-model="strategy.sizing_policy" class="form-select" :disabled="isZone || isBudgeted || isP4V5">
                    <option v-for="id in trader.instanceCatalog?.modules.sizing_policies" :key="id" :value="id">{{ moduleLabel(id) }}</option>
                  </select>
                </div>

                <div v-if="!isZone && !isP4V5" class="form-row">
                  <label class="form-label">大仓手数</label>
                  <input v-model.number="config.default_large_volume" type="number" min="1" class="form-input" :disabled="isBudgeted" required>
                </div>

                <div v-if="!isZone && !isP4V5" class="form-row">
                  <label class="form-label">小仓手数</label>
                  <input v-model.number="config.default_small_volume" type="number" min="1" class="form-input" :disabled="isBudgeted" required>
                </div>

                <div v-if="isZone" class="form-row full-width">
                  <label class="form-label"><input v-model="zoneWeekendExit" type="checkbox"> 周末前平仓</label>
                  <label class="form-label"><input v-model="zoneHolidayExit" type="checkbox"> 节假日前平仓</label>
                  <span class="field-hint">仅对新策略版本生效。已有条件单和持仓沿用各自冻结的设置。</span>
                </div>
                <div v-if="strategy.strategy_id === 'n_pattern'" class="form-row">
                  <label class="form-label">N 字形最小止损距离（跳，0 为不限）</label>
                  <input v-model.number="config.min_entry_risk_ticks" type="number" min="0" class="form-input" :disabled="isBudgeted" required>
                </div>

                <div v-if="['n_pattern', 'n_p2', 'n_p3_v1', 'n_p4_v1'].includes(strategy.strategy_id)" class="form-row">
                  <label class="form-label">
                    <input v-model="config.filter_long_s1_wick" type="checkbox">
                    过滤 S1 长影线
                  </label>
                  <span class="field-hint">新信号以 S1 为执行目标且目标侧影线占振幅至少 50% 时，拦截首笔开仓委托。</span>
                </div>

                <div class="form-row">
                  <label class="form-label">入场穿价 (tick)</label>
                  <input v-model.number="config.entry_offset_ticks" type="number" min="0" max="100" class="form-input">
                  <span class="field-hint">在卖一/买一价上多让几个 tick 报单；设置最大追价后通常会被上限吸收。0=按对手价报单。</span>
                </div>

                <div class="form-row">
                  <label class="form-label">最大追价 (tick)</label>
                  <input v-model.number="config.max_chase_ticks" type="number" min="0" max="10000" class="form-input">
                  <span class="field-hint">相对信号计划入场价最多偏离几个 tick，超过时挂在限价上等回踩、不再上追；0=不额外限制，仅受 0.2R 保护。</span>
                </div>

                <div class="form-row">
                  <label class="form-label">入场挂单等待 (秒)</label>
                  <input v-model.number="config.entry_wait_seconds" type="number" min="1" max="3600" class="form-input">
                  <span class="field-hint">入场单最长挂单时间，到期未成交即撤单结束、不向上重报。默认 3 秒；需要挂单等回踩时建议 30 秒。</span>
                </div>

                <div class="form-row">
                  <label class="form-label">出场穿价 (tick)</label>
                  <input v-model.number="config.exit_offset_ticks" type="number" min="0" max="100" class="form-input">
                  <span class="field-hint">平仓时向盘口内穿价的 tick 数，越大越容易成交，但成交价更差。</span>
                </div>

                <div class="form-row">
                  <label class="form-label">
                    行情执行来源
                    <span class="label-tip">用于条件单触发与实时分桶</span>
                  </label>
                  <select v-model="config.quote_source" class="form-select">
                    <option value="tianqin">天勤数据源 (TQSDK 增量流)</option>
                    <option value="ctp">CTP 官方极速行情 (MdFront 毫秒级推送)</option>
                  </select>
                </div>
              </div>

              <div v-if="isP4 && !isP4V5" class="form-grid">
                <div class="form-row">
                  <label class="form-label">单笔风险预算（元）</label>
                  <input v-model.number="p3Budget" type="number" min="1" step="any" class="form-input" required>
                </div>
                <div class="form-row">
                  <label class="form-label">最低 V3-Clean 评分</label>
                  <input v-model.number="p4MinV3Clean" type="number" min="1" max="100" step="0.1" class="form-input" required>
                </div>
                <div class="form-row">
                  <label class="form-label">S1 最低净盈亏比</label>
                  <input :value="0.6" type="number" class="form-input" disabled>
                </div>
                <div class="form-row">
                  <label class="form-label">目标最大 ATR</label>
                  <input v-model.number="p4MaxTargetAtr" type="number" min="0.1" step="0.01" class="form-input" required>
                </div>
                <div class="form-row">
                  <label class="form-label">软无跟随收紧止损（R）</label>
                  <input v-model.number="p4NoFollowStopR" type="number" min="-0.99" max="-0.01" step="0.01" class="form-input" required>
                </div>
                <div v-if="isP4V4" class="form-row">
                  <label class="form-label">ATR20/ATR60 扩张态门槛（0=仅记录）</label>
                  <input v-model.number="p4MinAtrRatio" type="number" min="0" max="5" step="0.01" class="form-input" required>
                </div>
                <div v-if="!isP4V3" class="form-row">
                  <label class="form-label">S1 锁盈比例（T）</label>
                  <input v-model.number="p4S1LockRatio" type="number" min="0.05" max="1" step="0.01" class="form-input" required>
                </div>
                <div v-if="!isP4V3" class="form-row">
                  <label class="form-label">延迟追踪激活（R）</label>
                  <input v-model.number="p4TrailActivateR" type="number" min="1" step="0.01" class="form-input" required>
                </div>
                <div v-if="!isP4V3" class="form-row">
                  <label class="form-label">追踪回撤距离（R）</label>
                  <input v-model.number="p4TrailDistanceR" type="number" min="0.1" step="0.01" class="form-input" required>
                </div>
              </div>

              <div v-if="isP3" class="form-grid">
                <div class="form-row">
                  <label class="form-label">P3 出场方式</label>
                  <select v-model="p3ExitMode" class="form-select" :disabled="isP3Single">
                    <option value="fixed_s1">{{ isP3V6 ? '固定目标，开盘快速到 S1 转 5 分钟 AK' : '模式 A：全部在目标位退出' }}</option>
                    <option value="hybrid_s1">模式 B：双手首手 S1，余仓保本追踪</option>
                  </select>
                  <span class="field-hint">首个执行止盈取原生 S1 与实际初始 1R 中较远的位置。</span>
                </div>
                <div class="form-row">
                  <label class="form-label">单笔计划风险预算（元）</label>
                  <input v-model.number="p3Budget" type="number" min="0.01" step="0.01" class="form-input" required>
                </div>
                <div class="form-row">
                  <label class="form-label">最多开仓手数</label>
                  <select v-model.number="p3MaxLots" class="form-select" :disabled="isP3Single"><option :value="1">1 手</option><option :value="2">2 手</option></select>
                </div>
                  <div class="form-row">
                    <label class="form-label">S1 最低净盈亏比</label>
                    <input v-model.number="p3MinNetRr" type="number" min="0.01" step="0.01" class="form-input" :disabled="strategy.code_version === '1' || isP3FixedRr" required>
                    <span class="field-hint">V1 固定为 1.0，V5 和 V6 固定为 0.6。</span>
                  </div>
              </div>

              <div v-if="!isZone && !isP4V5" class="form-row full-width">
                <label class="form-label">策略模块参数 (JSON)</label>
                <textarea v-model="parameters" rows="4" spellcheck="false" class="form-textarea font-mono" />
              </div>

              <p v-if="isB5" class="field-hint">六品种 B5：最近合格 A、不合并摆点、目标成本比≤10%、A 净实体同向；小时不顺向同组同向最多两单，同 A 两次原止损后停试。固定一手，独立生成新预警。</p>
              <p v-else-if="isP4V5" class="field-hint">1R 平一手，成交后余仓保本。浮盈达到 1.6R 后跟踪距离为 0.8R，保留远端 S1 目标。旧条件单和持仓沿用冻结版本。</p>
              <p v-else-if="isP4" class="field-hint">固定一手，Grade A/B、S1 ATR20% ≥0.30%、净 RR ≥0.6。已有条件单和持仓由各自冻结的版本管理。</p>
              <p v-else-if="isP3Single" class="field-hint">最多一手，原生 S1 不足 1R 时仍按实际 1R 全平。修改配置只影响之后的新信号。</p>
              <p v-else-if="isP3" class="field-hint">P3 按含成本风险预算开 0～2 手，入场委托三秒未全成撤销剩余量。双手分批模式确认首手成交后才保护余仓。S1 净盈亏比准入按原生结构计算。修改配置只影响之后的新信号。</p>
              <p v-else-if="isCandidate" class="field-hint">候选策略固定一手、原结构止损和 S1 目标。修改参数仅对保存后产生的新信号生效，已有条件单和持仓保留原版本运行。</p>
            </template>
          </div>

          <div class="dialog-actions">
            <button type="button" class="btn btn-outline" :disabled="busy" @click="dialog = null">取消</button>
            <button type="submit" class="btn" :class="dialog === 'delete' ? 'btn-danger' : 'btn-primary'" :disabled="busy || (dialog === 'delete' && deleteConfirmation !== deleteTarget?.name)">
              {{ busy ? '处理中…' : dialog === 'login' ? '登录 / 重新连接' : kind === 'simnow' && dialog === 'create' ? '创建并连接' : dialog === 'rename' ? '保存重命名' : dialog === 'delete' ? '确认删除' : '保存配置' }}
            </button>
          </div>
        </form>
      </div>
    </template>
  </section>
</template>

<style scoped>
.instances-panel {
  background: #ffffff;
  border-bottom: 1px solid #e2e8f0;
  padding: 5px 16px;
  flex-shrink: 0;
  box-sizing: border-box;
}

/* 顶部状态提示条 */
.instance-status-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 12px;
  background: #f8fafc;
  border: 1px solid #cbd5e1;
  border-radius: 6px;
  font-size: 13px;
  color: #334155;
}
.banner-content {
  display: flex;
  align-items: center;
  gap: 8px;
}
.banner-icon {
  width: 16px;
  height: 16px;
  color: #0284c7;
}

/* 实盘多标签栏 (Instance Tabs) */
.instance-tabs-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 3px;
  margin-bottom: 5px;
  border-bottom: 1px solid #e2e8f0;
}

.instance-tabs-wrapper {
  position: relative;
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
}

/* 左右两端平滑渐变遮罩指示器 */
.instance-tabs-wrapper::before,
.instance-tabs-wrapper::after {
  content: '';
  position: absolute;
  top: 0;
  bottom: 6px;
  width: 24px;
  pointer-events: none;
  z-index: 2;
  opacity: 0;
  transition: opacity 0.2s ease;
}

.instance-tabs-wrapper::before {
  left: 0;
  background: linear-gradient(to right, rgba(255, 255, 255, 0.95), rgba(255, 255, 255, 0));
}

.instance-tabs-wrapper::after {
  right: 0;
  background: linear-gradient(to left, rgba(255, 255, 255, 0.95), rgba(255, 255, 255, 0));
}

.instance-tabs-wrapper.has-overflow-left::before {
  opacity: 1;
}

.instance-tabs-wrapper.has-overflow-right::after {
  opacity: 1;
}

.instance-tabs-track {
  display: flex;
  align-items: center;
  gap: 6px;
  overflow-x: auto;
  flex: 1;
  min-width: 0;
  padding: 2px 2px 5px 2px;
  /* 现代优雅精简横向滚动条 */
  scrollbar-width: thin;
  scrollbar-color: #cbd5e1 transparent;
  scroll-behavior: smooth;
}

.instance-tabs-track::-webkit-scrollbar {
  height: 5px;
}

.instance-tabs-track::-webkit-scrollbar-track {
  background: transparent;
  border-radius: 999px;
}

.instance-tabs-track::-webkit-scrollbar-thumb {
  background: #cbd5e1;
  border-radius: 999px;
  transition: background 0.15s ease;
}

.instance-tabs-track::-webkit-scrollbar-thumb:hover {
  background: #94a3b8;
}

.instance-tabs-track::-webkit-scrollbar-thumb:active {
  background: #64748b;
}

.instance-tabs-sortable {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.instance-tab-item {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 6px;
  background: #f8fafc;
  border: 1px solid #cbd5e1;
  font-size: 12px;
  font-weight: 500;
  color: #475569;
  cursor: pointer;
  transition: all 0.15s ease;
  user-select: none;
  white-space: nowrap;
  flex-shrink: 0;
}

.instance-tab-ghost {
  opacity: 0.45;
  background: #eff6ff !important;
  border-color: #93c5fd !important;
}

.instance-tab-chosen {
  box-shadow: 0 2px 8px rgba(37, 99, 235, 0.16);
}

:global(.instance-tab-fallback) {
  opacity: 0.92;
  cursor: grabbing !important;
  box-shadow: 0 6px 16px rgba(15, 23, 42, 0.16);
}

.instance-tab-item:hover {
  background: #f1f5f9;
  border-color: #94a3b8;
  color: #0f172a;
}

.instance-tab-item.is-active {
  background: #ffffff;
  border-color: #2563eb;
  color: #1e40af;
  font-weight: 600;
  box-shadow: 0 1px 3px rgba(37, 99, 235, 0.12), inset 0 0 0 1px #2563eb;
}

.instance-tab-item.is-paused:not(.is-active) {
  opacity: 0.85;
}

.overview-top-tab {
  background: #f1f5f9;
  font-weight: 600;
}

.overview-top-tab .overview-tab-icon {
  width: 13px;
  height: 13px;
  flex-shrink: 0;
  color: #475569;
}

.overview-top-tab.is-active .overview-tab-icon {
  color: #2563eb;
}

.tabs-overview-sep {
  width: 1px;
  height: 18px;
  background: #cbd5e1;
  margin: 0 2px;
  flex-shrink: 0;
}

/* Tab 内部指示灯 */
.tab-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  flex-shrink: 0;
}
.tab-dot.is-running {
  background: #16a34a;
  box-shadow: 0 0 4px rgba(22, 163, 74, 0.5);
}
.tab-dot.is-paused {
  background: #f59e0b;
}
.tab-dot.is-error {
  background: #ef4444;
}

.tab-name {
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tab-user {
  font-size: 11px;
  color: inherit;
  opacity: 0.8;
  margin-left: -2px;
}

.tab-kind {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 5px;
  border-radius: 3px;
  line-height: 1.2;
}
.tab-kind.paper {
  background: #e0e7ff;
  color: #3730a3;
}
.tab-kind.ctp, .tab-kind.simnow {
  background: #fef3c7;
  color: #92400e;
}

.tab-pos-badge {
  font-size: 10px;
  font-weight: 700;
  padding: 1px 5px;
  border-radius: 999px;
  background: #dbeafe;
  color: #1d4ed8;
  border: 1px solid #bfdbfe;
  line-height: 1.2;
}

.tab-popout-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  padding: 0;
  border-radius: 4px;
  border: none;
  background: transparent;
  color: #94a3b8;
  cursor: pointer;
  transition: all 0.15s ease;
  margin-left: 2px;
}
.tab-popout-btn:hover {
  background: #e2e8f0;
  color: #2563eb;
}

.tab-new-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 4px 8px;
  border-radius: 6px;
  background: #f8fafc;
  border: 1px dashed #cbd5e1;
  font-size: 12px;
  font-weight: 500;
  color: #64748b;
  cursor: pointer;
  transition: all 0.15s ease;
  white-space: nowrap;
  flex-shrink: 0;
}
.tab-new-btn:hover:not(:disabled) {
  border-color: #2563eb;
  border-style: solid;
  color: #2563eb;
  background: #eff6ff;
}

.tabs-bar-right {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

/* 左右翻页微调按钮组 */
.tab-scroll-nav-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  padding: 1px;
}

.btn-tab-scroll {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: none;
  background: transparent;
  color: #64748b;
  border-radius: 4px;
  cursor: pointer;
  transition: all 0.15s ease;
  padding: 0;
}

.btn-tab-scroll:hover:not(:disabled) {
  background: #ffffff;
  color: #2563eb;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.05);
}

.btn-tab-scroll:disabled {
  color: #cbd5e1;
  cursor: not-allowed;
}

.btn-tab-scroll .icon-svg {
  width: 12px;
  height: 12px;
}

/* 当前选中实盘工具栏 (Active Toolbar) */
.instance-active-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 14px;
}

.toolbar-left, .toolbar-right {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

/* 徽章胶囊 */
.badge-kind {
  display: inline-flex;
  align-items: center;
  padding: 3px 8px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
}
.badge-kind.paper {
  background: #dbeafe;
  color: #1e40af;
}
.badge-kind.ctp {
  background: #fef3c7;
  color: #92400e;
}
.badge-kind.simnow {
  background: #fef3c7;
  color: #92400e;
}

.badge-conn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 8px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 500;
  background: #f1f5f9;
  color: #475569;
  cursor: help;
}
.badge-conn.is-ready {
  background: #dcfce7;
  color: #166534;
}
.badge-conn.is-syncing {
  background: #fef9c3;
  color: #854d0e;
}
.badge-conn.is-err {
  background: #fee2e2;
  color: #991b1b;
}

.conn-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}

.badge-quote-source {
  display: inline-flex;
  align-items: center;
  padding: 3px 8px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 500;
  cursor: help;
}
.badge-quote-source.is-ctp {
  background: #e0e7ff;
  color: #3730a3;
  border: 1px solid #c7d2fe;
}
.badge-quote-source.is-tq {
  background: #f1f5f9;
  color: #475569;
}

/* 行情健康：绿=持续推送，黄=延迟，红=停更/断开，灰=休市或暂停 */
.badge-market {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
  border: 1px solid transparent;
  cursor: help;
  white-space: nowrap;
}
.badge-market.is-ok {
  background: #dcfce7;
  color: #15803d;
  border-color: #86efac;
}
.badge-market.is-warn {
  background: #fef3c7;
  color: #b45309;
  border-color: #fcd34d;
}
.badge-market.is-bad {
  background: #fee2e2;
  color: #b91c1c;
  border-color: #fca5a5;
}
.badge-market.is-idle {
  background: #f1f5f9;
  color: #64748b;
  border-color: #e2e8f0;
}
.market-route-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
  border: 1px solid transparent;
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.15s ease;
}
.market-route-pill:hover {
  filter: brightness(0.97);
}
.market-route-pill.is-ok {
  background: #f0fdf4;
  color: #15803d;
  border-color: #bbf7d0;
}
.market-route-pill.is-warn {
  background: #fffbeb;
  color: #b45309;
  border-color: #fde68a;
}
.market-route-pill.is-bad {
  background: #fef2f2;
  color: #b91c1c;
  border-color: #fecaca;
}
.market-route-pill.is-idle {
  background: #f8fafc;
  color: #475569;
  border-color: #cbd5e1;
}
.market-route-pill .pill-sep {
  opacity: 0.45;
}
.market-route-pill .pill-meta {
  font-weight: 500;
  opacity: 0.8;
}
.market-route-pill .pill-caret {
  font-size: 10px;
  opacity: 0.65;
  margin-left: 1px;
}

.market-route-popover {
  max-height: 76vh;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.market-route-popover .market-strip,
.market-route-popover .route-panel {
  margin-top: 0;
}

.route-critical-banner {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-top: 5px;
  padding: 3px 10px;
  border-radius: 6px;
  background: #fef2f2;
  border: 1px solid #fecaca;
  color: #991b1b;
  font-size: 11.5px;
  font-weight: 600;
}
.route-critical-hint {
  margin-left: auto;
  font-weight: 500;
  opacity: 0.78;
}

.market-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}
.tab-market-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
}
.tab-market-dot.is-ok {
  background: #16a34a;
}
.tab-market-dot.is-warn {
  background: #f59e0b;
}
.tab-market-dot.is-bad {
  background: #ef4444;
  animation: market-pulse 1.4s ease-in-out infinite;
}
.tab-market-dot.is-idle {
  background: #cbd5e1;
}
@keyframes market-pulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.3;
  }
}
.market-strip {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  margin-top: 6px;
  padding: 4px 10px;
  border-radius: 6px;
  font-size: 11.5px;
  line-height: 1.7;
  border: 1px solid transparent;
  cursor: help;
}
.market-strip.is-ok {
  background: #f0fdf4;
  color: #166534;
  border-color: #bbf7d0;
}
.market-strip.is-warn {
  background: #fffbeb;
  color: #92400e;
  border-color: #fde68a;
}
.market-strip.is-bad {
  background: #fef2f2;
  color: #991b1b;
  border-color: #fecaca;
}
.market-strip.is-idle {
  background: #f8fafc;
  color: #64748b;
  border-color: #e2e8f0;
}
.market-strip-label {
  font-weight: 600;
}
.market-strip-sep {
  opacity: 0.35;
}
.market-strip-dim {
  opacity: 0.75;
}
.market-strip-seq.is-up {
  color: #16a34a;
  font-weight: 700;
}
.market-strip-seq.is-flat {
  color: #ef4444;
  font-weight: 700;
}
.market-strip-warn {
  color: #b91c1c;
  font-weight: 600;
}

/* 行情路由观测与手动切换 */
.route-panel {
  margin-top: 6px;
  padding: 6px 10px;
  border-radius: 6px;
  font-size: 11.5px;
  line-height: 1.8;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.route-panel.is-ok {
  background: #f0fdf4;
  border-color: #bbf7d0;
  color: #166534;
}
.route-panel.is-warn {
  background: #fffbeb;
  border-color: #fde68a;
  color: #92400e;
}
.route-panel.is-bad {
  background: #fef2f2;
  border-color: #fecaca;
  color: #991b1b;
}
.route-line {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}
.route-title {
  font-weight: 600;
}
.route-badge {
  padding: 0 6px;
  border-radius: 999px;
  background: rgba(15, 23, 42, 0.08);
  font-weight: 600;
}
.route-dim {
  opacity: 0.72;
}
.route-source {
  font-weight: 600;
}
.route-forced {
  padding: 0 6px;
  border-radius: 999px;
  border: 1px dashed currentColor;
  font-weight: 600;
}
.route-warn {
  color: #b91c1c;
  font-weight: 600;
}
.route-shadow {
  opacity: 0.85;
  font-style: italic;
}
.route-coverage b {
  font-weight: 600;
}
.route-candidates {
  gap: 6px;
}
.route-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 1px 8px;
  border-radius: 999px;
  border: 1px solid #cbd5e1;
  background: #fff;
  color: inherit;
  font-size: 11px;
  cursor: pointer;
}
.route-chip em {
  font-style: normal;
  opacity: 0.7;
}
.route-chip:hover:not(:disabled) {
  border-color: #2563eb;
  color: #1d4ed8;
}
.route-chip.is-active {
  border-color: #16a34a;
  color: #166534;
  font-weight: 600;
  cursor: default;
}
.route-chip.is-blocked {
  opacity: 0.55;
  cursor: not-allowed;
}
.route-chip:disabled {
  cursor: default;
}
.route-btn {
  margin-left: auto;
  padding: 1px 8px;
  border-radius: 999px;
  border: 1px solid currentColor;
  background: transparent;
  color: inherit;
  font-size: 11px;
  cursor: pointer;
}
.route-btn:disabled {
  opacity: 0.5;
  cursor: default;
}

/* 按钮基础风格 */
.btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 10px;
  font-size: 12px;
  font-weight: 500;
  border-radius: 6px;
  border: 1px solid transparent;
  cursor: pointer;
  outline: none;
  transition: all 0.15s ease;
  white-space: nowrap;
  user-select: none;
}
.btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.btn-sm {
  padding: 3px 9px;
  font-size: 12px;
}
.btn-xs {
  padding: 2px 7px;
  font-size: 11px;
}

.btn-outline {
  background: #ffffff;
  border-color: #cbd5e1;
  color: #334155;
}
.btn-outline:hover:not(:disabled) {
  border-color: #2563eb;
  color: #2563eb;
  background: #eff6ff;
}

.btn-primary {
  background: #2563eb;
  color: #ffffff;
}
.btn-primary:hover:not(:disabled) {
  background: #1d4ed8;
}

.btn-danger {
  background: #fee2e2;
  color: #dc2626;
  border-color: #fecaca;
}
.btn-danger:hover:not(:disabled) {
  background: #fca5a5;
}

/* 启停状态按钮 */
.btn-state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-weight: 600;
}
.btn-state.is-running {
  background: #ecfdf5;
  color: #047857;
  border: 1px solid #a7f3d0;
}
.btn-state.is-running:hover:not(:disabled) {
  background: #d1fae5;
  border-color: #6ee7b7;
}
.btn-state.is-paused {
  background: #fffbeb;
  color: #b45309;
  border: 1px solid #fde68a;
}
.btn-state.is-paused:hover:not(:disabled) {
  background: #fef3c7;
  border-color: #fcd34d;
}

.state-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: currentColor;
}

/* 核心：独立新窗口盯盘按钮 */
.btn-popout {
  background: #eff6ff;
  color: #1d4ed8;
  border: 1px solid #bfdbfe;
  font-weight: 600;
}
.btn-popout:hover:not(:disabled) {
  background: #dbeafe;
  border-color: #93c5fd;
  color: #1e40af;
}

.icon-svg {
  width: 14px;
  height: 14px;
  stroke: currentColor;
}

.label-tip {
  font-size: 11px;
  color: #94a3b8;
  font-weight: 400;
  margin-left: 6px;
}

/* 连接与认证状态组（独立右上角） */
.connection-group {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.divider-v {
  width: 1px;
  height: 18px;
  background: #e2e8f0;
  margin: 0 4px;
}

.btn-login {
  background: #ffffff;
  border-color: #cbd5e1;
  color: #334155;
  font-weight: 500;
}
.btn-login:hover:not(:disabled) {
  border-color: #2563eb;
  color: #2563eb;
  background: #eff6ff;
}

/* 右侧操作按钮组 */
.actions-group {
  display: flex;
  align-items: center;
  gap: 6px;
}

.btn-action {
  background: #ffffff;
  border-color: #cbd5e1;
  color: #334155;
}
.btn-action:hover:not(:disabled) {
  border-color: #94a3b8;
  background: #f8fafc;
  color: #0f172a;
}
.btn-action.is-active {
  background: #eff6ff;
  border-color: #2563eb;
  color: #2563eb;
  font-weight: 600;
}

/* 反馈横条 */
.alert-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 6px;
  padding: 6px 10px;
  border-radius: 6px;
  font-size: 12px;
}
.alert-bar.is-error {
  background: #fef2f2;
  border: 1px solid #fecaca;
  color: #b91c1c;
}
.alert-bar.is-notice {
  background: #f0fdf4;
  border: 1px solid #bbf7d0;
  color: #15803d;
}
.alert-bar.is-pending {
  background: #eff6ff;
  border: 1px solid #bfdbfe;
  color: #1d4ed8;
}
.status-spinner {
  width: 13px;
  height: 13px;
  flex: 0 0 auto;
  border: 2px solid #93c5fd;
  border-top-color: #2563eb;
  border-radius: 50%;
  animation: status-spin 0.8s linear infinite;
}
@keyframes status-spin { to { transform: rotate(360deg); } }
.alert-text {
  flex: 1;
  word-break: break-word;
  line-height: 1.4;
}
.btn-dismiss {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  margin-left: auto;
  background: transparent;
  border: none;
  border-radius: 3px;
  font-size: 13px;
  line-height: 1;
  color: inherit;
  opacity: 0.65;
  cursor: pointer;
  transition: opacity 0.15s, background-color 0.15s;
  flex-shrink: 0;
}
.btn-dismiss:hover {
  opacity: 1;
  background: rgba(0, 0, 0, 0.08);
}
.dialog-error-bar {
  margin-top: 0;
  margin-bottom: 14px;
}

/* 账户对比抽屉面板 */
.account-comparison-drawer {
  margin-top: 8px;
  padding: 12px 14px;
  background: #f8fafc;
  border: 1px solid #cbd5e1;
  border-radius: 8px;
}

.drawer-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 10px;
  margin-bottom: 10px;
}

.drawer-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  font-weight: 700;
  color: #0f172a;
}

.drawer-controls {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.date-label {
  display: flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  color: #475569;
}

.input-date {
  border: 1px solid #cbd5e1;
  border-radius: 4px;
  padding: 2px 6px;
  font-size: 11px;
  background: #ffffff;
  color: #0f172a;
}

.table-scroll {
  overflow-x: auto;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  background: #ffffff;
}

.comparison-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
  white-space: nowrap;
}

.comparison-table th {
  background: #f1f5f9;
  color: #475569;
  font-weight: 600;
  text-align: left;
  padding: 8px 10px;
  border-bottom: 1px solid #e2e8f0;
}

.comparison-table td {
  padding: 7px 10px;
  border-bottom: 1px solid #f1f5f9;
  color: #334155;
}

.comparison-table tr:hover td {
  background: #f8fafc;
}
.comparison-table tr.row-active td {
  background: #eff6ff;
}

.inst-cell {
  display: flex;
  flex-direction: column;
}
.inst-name-text {
  font-weight: 600;
  color: #0f172a;
}
.inst-sub-text {
  font-size: 11px;
  color: #64748b;
}

.equity-chart {
  display: block;
}

.text-up {
  color: #dc2626;
  font-weight: 700;
}
.text-down {
  color: #16a34a;
  font-weight: 700;
}
.text-muted {
  color: #94a3b8;
}

.quality-badge {
  display: inline-block;
  padding: 2px 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 500;
}
.quality-badge.is-good {
  background: #dcfce7;
  color: #166534;
}
.quality-badge.is-warn {
  background: #fef3c7;
  color: #92400e;
}

.btn-popout-table {
  background: #eff6ff;
  border: 1px solid #bfdbfe;
  color: #1d4ed8;
  font-size: 11px;
  padding: 2px 6px;
  border-radius: 4px;
  cursor: pointer;
}
.btn-popout-table:hover {
  background: #dbeafe;
}

.drawer-pairs {
  margin-top: 10px;
  padding: 8px 10px;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
}
.pair-hint {
  font-size: 12px;
  color: #334155;
  margin: 2px 0;
}
.drawer-footer-note {
  margin: 6px 0 0 0;
  font-size: 11px;
  color: #64748b;
  line-height: 1.5;
}

/* 现代化弹窗 (Modal) */
.modal-backdrop {
  position: fixed;
  inset: 0;
  z-index: 2100;
  background: rgba(15, 23, 42, 0.45);
  backdrop-filter: blur(4px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
}

.instance-dialog {
  background: #ffffff;
  border-radius: 12px;
  box-shadow: 0 20px 25px -5px rgba(0, 0, 0, 0.1), 0 8px 10px -6px rgba(0, 0, 0, 0.1);
  width: 680px;
  max-width: 100%;
  max-height: 85vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  border: 1px solid #cbd5e1;
}

.dialog-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 14px 20px;
  border-bottom: 1px solid #e2e8f0;
  background: #f8fafc;
}
.dialog-header h3 {
  margin: 0;
  font-size: 16px;
  font-weight: 700;
  color: #0f172a;
}
.btn-close {
  background: none;
  border: none;
  font-size: 16px;
  color: #64748b;
  cursor: pointer;
  padding: 4px;
  border-radius: 4px;
}
.btn-close:hover {
  background: #e2e8f0;
  color: #0f172a;
}

.dialog-body {
  padding: 18px 20px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.dialog-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  padding: 12px 20px;
  border-top: 1px solid #e2e8f0;
  background: #f8fafc;
}

.form-row {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.form-label {
  font-size: 12px;
  font-weight: 600;
  color: #334155;
}
.form-input, .form-select, .form-textarea {
  background: #ffffff;
  border: 1px solid #cbd5e1;
  border-radius: 6px;
  padding: 6px 10px;
  font-size: 13px;
  color: #0f172a;
  outline: none;
  transition: all 0.15s ease;
  width: 100%;
  box-sizing: border-box;
}
.form-input:focus, .form-select:focus, .form-textarea:focus {
  border-color: #2563eb;
  box-shadow: 0 0 0 2px rgba(37, 99, 235, 0.15);
}

.form-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px 14px;
}
.full-width {
  grid-column: 1 / -1;
}

.field-hint {
  font-size: 11px;
  color: #64748b;
  line-height: 1.5;
  margin: 2px 0 6px 0;
}

.contract-fieldset {
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  padding: 10px 14px;
  margin-top: 8px;
}
.contract-fieldset legend {
  font-size: 12px;
  font-weight: 600;
  color: #334155;
  padding: 0 6px;
}
.contract-fields {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 8px 10px;
}

.preset-load-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  background: #f8fafc;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
}
.ref-data-panel {
  margin-top: 8px;
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
}
.ref-data-title {
  font-size: 12px;
  font-weight: 600;
  color: #334155;
}
.ref-data-item {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.ref-data-item .ctrl-label {
  min-width: 56px;
}
.ref-data-meta {
  flex: 1;
  min-width: 180px;
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.ref-data-code {
  font-size: 11px;
  color: #1e293b;
  background: #e2e8f0;
  padding: 1px 6px;
  border-radius: 4px;
}
.ref-badge {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
}
.ref-badge.is-ok {
  color: #166534;
  background: #dcfce7;
}
.ref-badge.is-warn {
  color: #92400e;
  background: #fef3c7;
}
.ref-badge.is-err {
  color: #991b1b;
  background: #fee2e2;
}
.ref-badge.is-frozen {
  color: #475569;
  background: #e2e8f0;
}
.ref-data-panel .field-hint {
  margin: 0;
}
.preset-buttons {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.dialog-desc {
  font-size: 13px;
  color: #475569;
  line-height: 1.6;
  background: #eff6ff;
  border: 1px solid #bfdbfe;
  padding: 8px 12px;
  border-radius: 6px;
}

.mt-2 {
  margin-top: 8px;
}

@media (max-width: 640px) {
  .contract-fields {
    grid-template-columns: 1fr;
  }
  .form-grid {
    grid-template-columns: 1fr;
  }
}
</style>
