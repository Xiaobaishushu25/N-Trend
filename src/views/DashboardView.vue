<script setup lang="ts">
import { computed, h, nextTick, onActivated, onDeactivated, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { singleBarBadgeStyle, singleBarTitle } from '../utils/singleBar'
import { useRouter } from 'vue-router'
import Sortable from 'sortablejs'
import {
  NButton,
  NDataTable,
  NIcon,
  NInput,
  NModal,
  NPopover,
  NSpace,
  NSwitch,
  NTab,
  NTabs,
  NText,
  useMessage,
  type DataTableColumn,
  type DataTableColumns,
} from 'naive-ui'
import {
  ArrowDown,
  ArrowUp,
  DeviceFloppy,
  Eye,
  EyeOff,
  FolderPlus,
  GripVertical,
  LayoutColumns,
  List,
  Lock,
  RotateClockwise,
  Settings,
  Star,
  Trash,
} from '@vicons/tabler'
import { api, onDataUpdated, onPrecloseCandidate, onPrecloseSignal, onQuotesUpdated, onScanCompleted } from '../services/api'
import { useGroupsStore } from '../stores/groups'
import { useSettingsStore } from '../stores/settings'
import { useSymbolsStore } from '../stores/symbols'
import { useScansStore } from '../stores/scans'
import { useActionsStore } from '../stores/actions'
import { useAppStore } from '../stores/app'
import { confirmAction } from '../utils/confirm'
import { notify } from '../utils/notify'
import { reportPerformance } from '../utils/performanceLog'
import { openSymbolContextMenu } from '../utils/symbolMenu'
import { getSymbolSector, reconcileOrder, sortCodesBySector } from '../utils/sectors'
import { usePlatform } from '../utils/platform'
import ContinuationBadge from '../components/ContinuationBadge.vue'
import EnergyRegimeBadge from '../components/EnergyRegimeBadge.vue'
import EnergyEnvironmentPanel from '../components/EnergyEnvironmentPanel.vue'
import { isV3MidFavorable, qualityText } from '../utils/signalQuality'
import ReorderToggle from '../components/ReorderToggle.vue'
import type { EnergyBarObservation, GroupRow, MarketSnapshot, PatternEvent, PrecloseCandidate, PrecloseSignal, SingleBarEvent, SymbolRow } from '../types'

// 显式声明组件名：配合 AppLayout 里的 keep-alive include 缓存本页面
defineOptions({ name: 'DashboardView' })

const router = useRouter()
const message = useMessage()
const { isMobile } = usePlatform()
const appStore = useAppStore()
const symbolsStore = useSymbolsStore()
const scansStore = useScansStore()
const settingsStore = useSettingsStore()
const groupsStore = useGroupsStore()
const actionsStore = useActionsStore()

interface WatchRow {
  symbol: SymbolRow
  latest: number | null
  changePct: number | null
  changePts: number | null
  signal: PatternEvent | null
  /** 最近一次行情跳动的方向：up=上涨(红) / down=下跌(绿)，用于行呼吸闪烁 */
  flash: 'up' | 'down' | null
}

const rows = ref<WatchRow[]>([])
let dashboardInitialized = false
const precloseSignals = ref<PrecloseSignal[]>([])
const precloseCandidates = ref<PrecloseCandidate[]>([])
const precloseClock = ref(Date.now())
/** 收盘前预检测与推演最多保留1天（24小时），更早的数据无意义直接隐藏 */
const PRECLOSE_RETENTION_MS = 24 * 60 * 60 * 1000

function isPrecloseWithinRetention(
  item: PrecloseSignal | PrecloseCandidate,
  clockMs: number = Date.now(),
): boolean {
  const ts = item.session_close_ts || item.emitted_at
  if (!ts) return false
  const closeMs = new Date(ts.replace(' ', 'T')).getTime()
  if (!Number.isFinite(closeMs)) return false
  return clockMs - closeMs <= PRECLOSE_RETENTION_MS
}

const visiblePrecloseSignals = computed<Array<PrecloseSignal | PrecloseCandidate>>(() => {
  const now = precloseClock.value
  return [
    ...precloseSignals.value.filter((signal) => {
      if (!isPrecloseWithinRetention(signal, now)) return false
      const closeMs = new Date(signal.session_close_ts.replace(' ', 'T')).getTime()
      if (signal.state === 'precheck') return now < closeMs + 80_000
      if (signal.state === 'confirmed' || signal.state === 'observed') return true
      return false
    }),
    ...precloseCandidates.value.filter((candidate) => {
      if (!isPrecloseWithinRetention(candidate, now)) return false
      const closeMs = new Date(candidate.session_close_ts.replace(' ', 'T')).getTime()
      if (candidate.state === 'provisional') return now < closeMs + 80_000
      if (candidate.state === 'confirmed') return true
      return false
    }),
  ]
})
let precloseTimer: ReturnType<typeof setInterval> | null = null
const loading = ref(false)
const groupModal = ref<'create' | 'manage' | null>(null)
const newGroupName = ref('')
const groupNameDrafts = ref<Record<number, string>>({})
/** 管理分组弹窗里的分组列表容器（Sortable 挂载到它上面） */
const groupListEl = ref<HTMLElement | null>(null)
let groupSortable: Sortable | null = null
/** 拖拽中：显示插入线提示 */
const groupDragging = ref(false)
/** 插入线：将要插入到该行（'all'=全部品种 / 分组 id）之前；null 表示插入到列表末尾 */
const insertBeforeKey = ref<string | null>(null)
/** 标签页/管理列表的统一顺序：「全部品种」插在 allPosition 处，与真实分组一起排序 */
const groupTabs = computed<Array<{ kind: 'all' } | { kind: 'group'; g: GroupRow }>>(() => {
  const groups = groupsStore.groups
  const pos = Math.min(Math.max(groupsStore.allPosition, 0), groups.length)
  const items: Array<{ kind: 'all' } | { kind: 'group'; g: GroupRow }> = []
  for (let i = 0; i < groups.length; i++) {
    if (i === pos) items.push({ kind: 'all' })
    items.push({ kind: 'group', g: groups[i] })
  }
  if (pos >= groups.length) items.push({ kind: 'all' })
  return items
})
/** 分组头像取色板：按 id 稳定取色 */
const GROUP_COLORS = ['#1677ff', '#0f9d58', '#f5a623', '#7c5cff', '#e03131', '#0ca5e9', '#f272b0', '#18a058']
function groupColor(g: GroupRow) {
  return GROUP_COLORS[g.id % GROUP_COLORS.length]
}
/** 表格外层容器（Sortable 挂载到其内部 tbody 上） */
const tableWrapEl = ref<HTMLElement | null>(null)
let tableSortable: Sortable | null = null
/** 拖拽中：暂停行情/数据刷新，避免表格重渲染打断正在进行的拖拽 */
const listDragging = ref(false)
/** 插入线：将要插入到该代码行之前；null 表示插入到表格末尾 */
const TABLE_REORDER_KEY = 'ntrend_dashboard_table_reorder_enabled'
const tableReorderEnabled = ref(localStorage.getItem(TABLE_REORDER_KEY) === '1')
watch(tableReorderEnabled, (v) => {
  try { localStorage.setItem(TABLE_REORDER_KEY, v ? '1' : '0') } catch {}
  if (tableSortable) tableSortable.option('disabled', !v)
  else if (v) nextTick(() => setupTableSortable())
})
const insertBeforeCode = ref<string | null>(null)
/** 拖拽结束后短暂抑制双击跳转，避免松手时误开K线图 */
let suppressOpenChart = false
let unlisteners: (() => void)[] = []
/** 行闪烁清除计时器：动画结束后把 flash 归零，保证下一次跳动能重新触发动画 */
const flashTimers = new Map<string, ReturnType<typeof setTimeout>>()

/** 信号状态优先级：即将触发 > 当前已触发 > 接近时效边界 > 过时 > 失效/异常 */
function signalStateRank(state: string): number {
  if (state === 'pending') return 0
  if (state === 'triggered') return 1
  if (state === 'closed') return 2
  if (state === 'expired') return 3
  return 4
}

/** 每个品种取优先级最高的形态：先按状态（即将触发 > 已触发 > 接近时效），同状态按评分从高到低 */
function bestSignal(signals: PatternEvent[]): PatternEvent | null {
  if (!signals.length) return null
  return [...signals].sort((a, b) => {
    const rankA = signalStateRank(a.state)
    const rankB = signalStateRank(b.state)
    if (rankA !== rankB) return rankA - rankB
    if (b.entry_score !== a.entry_score) return b.entry_score - a.entry_score
    return a.id - b.id
  })[0]
}

const activeSignalsBySymbol = computed(() => {
  const bySymbol = new Map<string, PatternEvent[]>()
  for (const signal of scansStore.latestSignals) {
    const signals = bySymbol.get(signal.symbol) ?? []
    signals.push(signal)
    bySymbol.set(signal.symbol, signals)
  }
  return bySymbol
})

watch([activeSignalsBySymbol, listDragging], ([bySymbol, dragging]) => {
  if (dragging) return
  rows.value = rows.value.map(row => ({
    ...row,
    signal: bestSignal(bySymbol.get(row.symbol.code) ?? []),
  }))
})

async function loadAll() {
  const started = performance.now()
  reportPerformance('dashboard_load_started', started)
  // Keep existing rows visible during refresh; the first load shows the table
  // as soon as symbols arrive, without waiting for every remote signal API.
  loading.value = rows.value.length === 0
  try {
    await symbolsStore.load()
    reportPerformance('dashboard_symbols_loaded', performance.now() - started, { rows: symbolsStore.symbols.length })
    let symbols = symbolsStore.symbols
    if (groupsStore.selectedId != null) {
      symbols = await api.getGroupSymbols(groupsStore.selectedId)
    }
    if (rows.value.length !== symbols.length || symbols.some((sym, index) => rows.value[index]?.symbol.code !== sym.code)) {
      const previous = new Map(rows.value.map((row) => [row.symbol.code, row]))
      rows.value = symbols.map((sym) => {
        const old = previous.get(sym.code)
        return {
          symbol: sym,
          latest: old?.latest ?? null,
          changePct: old?.changePct ?? null,
          changePts: old?.changePts ?? null,
          signal: old?.signal ?? null,
          flash: null,
        }
      })
      loading.value = false
      reportPerformance('dashboard_rows_ready', performance.now() - started, { rows: rows.value.length })
    }
    // 信号（缓存秒级）与行情快照并行，互不阻塞
    const [, snapshots, preclose, candidates, activeSingleBars] = await Promise.all([
      scansStore.refreshLatestSignals(),
      api.getMarketSnapshot().catch(() => [] as MarketSnapshot[]),
      api.getActivePrecloseSignals().catch(() => [] as PrecloseSignal[]),
      api.getActivePrecloseCandidates().catch(() => [] as PrecloseCandidate[]),
      api.getActiveSingleBars().catch(() => [] as SingleBarEvent[]),
    ])
    reportPerformance('dashboard_data_loaded', performance.now() - started, { rows: snapshots.length })
    if (activeSingleBars?.length) {
      scansStore.upsertSingleBars(activeSingleBars)
    }
    precloseSignals.value = preclose.filter((s) => isPrecloseWithinRetention(s))
    precloseCandidates.value = candidates.filter((c) => isPrecloseWithinRetention(c))
    const bySymbol = activeSignalsBySymbol.value
    const byCode = new Map(snapshots.map((s) => [s.code, s]))
    const list = symbols.map((sym) => {
      const snap = byCode.get(sym.code)
      const latest = snap?.latest ?? null
      const changePct = snap?.change_pct ?? null
      // 涨跌点数由最新价与涨跌幅反推，保证与涨跌幅口径一致
      const changePts =
        latest != null && changePct != null ? (latest * changePct) / (100 + changePct) : null
      return {
        symbol: sym,
        latest,
        changePct,
        changePts,
        signal: bestSignal(bySymbol.get(sym.code) || []),
        flash: null,
      }
    })
    rows.value = list
  } catch (error) {
    reportPerformance('dashboard_load_failed', performance.now() - started)
    throw error
  } finally {
    loading.value = false
    reportPerformance('dashboard_load_finished', performance.now() - started, { rows: rows.value.length })
  }
}

/** 实时现价事件：只更新行情列（最新价/涨跌幅/涨跌点数），不重拉数据库 */
function applyQuotes(snapshots: MarketSnapshot[]) {
  if (!snapshots.length || !rows.value.length || listDragging.value) return
  const byCode = new Map(snapshots.map((s) => [s.code, s]))
  rows.value = rows.value.map((r) => {
    const snap = byCode.get(r.symbol.code)
    if (!snap || snap.latest == null) return r
    const oldLatest = r.latest
    const changePts =
      snap.latest != null && snap.change_pct != null
        ? (snap.latest * snap.change_pct) / (100 + snap.change_pct)
        : null
    // 只有价格实际跳动才闪烁：上涨红、下跌绿；首笔报价（无旧值）不闪
    const flash =
      oldLatest != null && snap.latest !== oldLatest
        ? snap.latest > oldLatest
          ? 'up'
          : 'down'
        : r.flash
    if (flash && flash !== r.flash) {
      const prev = flashTimers.get(r.symbol.code)
      if (prev) clearTimeout(prev)
      flashTimers.set(
        r.symbol.code,
        setTimeout(() => {
          if (listDragging.value) return
          rows.value = rows.value.map((x) =>
            x.symbol.code === r.symbol.code && x.flash === flash ? { ...x, flash: null } : x,
          )
          flashTimers.delete(r.symbol.code)
        }, settingsStore.settings.ui.flash_ms),
      )
    }
    return { ...r, latest: snap.latest, changePct: snap.change_pct, changePts, flash }
  })
}

function openChart(row: WatchRow) {
  router.push({ name: 'chart', params: { symbol: row.symbol.code } })
}

interface SectorHeaderRow {
  __kind: 'sector-header'
  key: string
  label: string
  color: string
  count: number
  isFirst: boolean
}
type TableRow = WatchRow | SectorHeaderRow
function isSectorHeader(row: TableRow): row is SectorHeaderRow {
  return '__kind' in row && row.__kind === 'sector-header'
}

const tableRows = computed<TableRow[]>(() => {
  const list = rows.value
  if (activeOrderMode.value !== 'sector') return list
  const out: TableRow[] = []
  let i = 0
  while (i < list.length) {
    const sector = getSymbolSector(list[i].symbol.code)
    let j = i + 1
    while (j < list.length && getSymbolSector(list[j].symbol.code).id === sector.id) {
      j++
    }
    out.push({
      __kind: 'sector-header',
      key: `__sector__:${sector.id}:${i}`,
      label: sector.label,
      color: sector.color,
      count: j - i,
      isFirst: i === 0,
    })
    for (let k = i; k < j; k++) out.push(list[k])
    i = j
  }
  return out
})

const sectorBoundaryInfo = computed(() => {
  const ends = new Set<string>()
  if (activeOrderMode.value !== 'sector') return { ends }
  const list = rows.value
  for (let i = 0; i < list.length; i++) {
    const code = list[i].symbol.code
    const cur = getSymbolSector(code).id
    if (i < list.length - 1 && getSymbolSector(list[i + 1].symbol.code).id !== cur) {
      ends.add(code)
    }
  }
  return { ends }
})

function rowProps(row: TableRow): Record<string, unknown> {
  if (isSectorHeader(row)) {
    return {
      style: `--sector-color: ${row.color};`,
      class: ['sector-header-row', { 'is-first-sector': row.isFirst }],
      'data-sector-key': row.key,
    }
  }
  const code = row.symbol.code
  const inSector = activeOrderMode.value === 'sector'
  const sector = getSymbolSector(code)
  const { ends } = sectorBoundaryInfo.value
  return {
    style: inSector
      ? `cursor: ${!tableReorderEnabled.value ? 'pointer' : listDragging.value ? 'grabbing' : 'grab'}; --sector-color: ${sector.color};`
      : `cursor: ${!tableReorderEnabled.value ? 'pointer' : listDragging.value ? 'grabbing' : 'grab'};`,
    class: [
      row.flash ? (row.flash === 'up' ? 'row-flash-up' : 'row-flash-down') : '',
      row.symbol.is_followed ? 'row-followed' : '',
      {
        'insert-before': listDragging.value && insertBeforeCode.value === code,
        'in-sector-mode': inSector,
        'sector-block-end': inSector && ends.has(code),
      },
    ],
    'data-code': code,
    'data-sector': inSector ? sector.label : undefined,
    onClick: () => {
      // 移动端/手机仿真模式：非拖拽模式下单触直接进K线图；拖拽开启时禁止跳转避免误触
      if (isMobile.value) {
        if (suppressOpenChart || listDragging.value || tableReorderEnabled.value) return
        openChart(row)
      }
    },
    onDblclick: () => {
      if (suppressOpenChart || tableReorderEnabled.value) return
      openChart(row)
    },
    onContextmenu: (e: MouseEvent) => onRowContextMenu(row, e),
  }
}

/**
 * Sortable 直接挂载到表格 tbody：行顺序变化后读取 DOM 新顺序落库并广播。
 * 分组视图写组内顺序，全部品种视图写全局顺序，与K线页左侧列表一致。
 */
function setupTableSortable() {
  const tbody = tableWrapEl.value?.querySelector<HTMLElement>('.watch-table tbody')
  if (!tbody) return
  // 数据重载导致 tbody 被重建时，先销毁旧实例再挂到新 tbody 上
  if (tableSortable?.el === tbody) return
  tableSortable?.destroy()
  tableSortable = Sortable.create(tbody, {
    animation: 150,
    draggable: 'tr[data-code]',
    disabled: !tableReorderEnabled.value,
    delay: 120,
    delayOnTouchOnly: true,
    touchStartThreshold: 3,
    // 排除启用开关等交互控件：点击开关正常切换，不触发拖拽
    filter: '.n-switch, input, button, textarea, select, a',
    preventOnFilter: false,
    forceFallback: true,
    fallbackClass: 'sl-table-fallback',
    fallbackOnBody: true,
    ghostClass: 'sl-table-ghost',
    chosenClass: 'sl-table-chosen',
    onStart: () => {
      listDragging.value = true
      insertBeforeCode.value = null
    },
    onMove: onTableMove,
    onEnd: () => persistTableOrder(),
  })
}

/**
 * 拖拽移动判定：与K线页左侧列表同一套「光标在目标行上半 → 插到该行之前；
 * 下半 → 插到该行之后」规则，蓝线提示与实际落点完全一致。
 */
function nextDataCode(el: Element | null | undefined): string | null {
  let cur: Element | null | undefined = el
  while (cur) {
    const code = cur.getAttribute?.('data-code')
    if (code) return code
    cur = cur.nextElementSibling
  }
  return null
}

function onTableMove(evt: {
  related: HTMLElement | null
  relatedRect: { top: number; bottom: number; height: number } | null
  willInsertAfter?: boolean
  originalEvent?: Event | null
}): boolean | 1 | -1 {
  const related = evt.related as HTMLElement | null
  const isRow = !!related?.closest?.('tr[data-code]')
  if (!isRow || !related) {
    // 经过板块标题行或末尾空白区域：跳过标题行找到下一个数据行作为蓝线边界
    const boundary = evt.willInsertAfter ? related?.nextElementSibling : related
    insertBeforeCode.value = nextDataCode(boundary)
    return true
  }
  const rect =
    evt.relatedRect ??
    (related.getBoundingClientRect() as { top: number; bottom: number; height: number })
  const mouseY = (evt.originalEvent as MouseEvent | null)?.clientY ?? rect.top + rect.height / 2
  const after = mouseY > rect.top + rect.height / 2
  const boundary = after ? related.nextElementSibling : related
  insertBeforeCode.value = nextDataCode(boundary)
  return after ? 1 : -1
}

async function persistTableOrder() {
  listDragging.value = false
  insertBeforeCode.value = null
  // 松手后短暂抑制双击跳转，避免误开K线图
  suppressOpenChart = true
  setTimeout(() => {
    suppressOpenChart = false
  }, 200)
  const tbody = tableWrapEl.value?.querySelector<HTMLElement>('.watch-table tbody')
  if (!tbody) return
  const codes = [...tbody.querySelectorAll<HTMLElement>('tr[data-code]')]
    .map((tr) => tr.dataset.code)
    .filter((c): c is string => c != null)
  const currentCodes = rows.value.map((r) => r.symbol.code)
  // 关键：Sortable 已直接移动了 DOM，Vue 并不知道。先把 tbody（含板块标题行）
  // 恢复成 Vue 当前渲染的顺序，随后 Vue 再基于新的数据顺序自己完成重排。
  const trsByKey = new Map<string, HTMLElement>()
  for (const tr of [...tbody.querySelectorAll<HTMLElement>('tr[data-code], tr[data-sector-key]')]) {
    const key = tr.dataset.code ?? tr.dataset.sectorKey ?? ''
    if (!key || trsByKey.has(key)) {
      tr.remove()
    } else {
      trsByKey.set(key, tr)
    }
  }
  for (const row of tableRows.value) {
    const key = isSectorHeader(row) ? row.key : row.symbol.code
    const tr = trsByKey.get(key)
    if (tr) tbody.appendChild(tr)
  }
  // 防御：codes 必须是当前行的完整排列（无重复、无缺失），否则回滚为服务端顺序
  if (!codes.length || codes.length !== rows.value.length) {
    await loadAll()
    return
  }
  const uniqueCodes = new Set(codes)
  if (!currentCodes.every((c) => uniqueCodes.has(c))) {
    await loadAll()
    return
  }
  // 让 Vue 数据与 DOM 新顺序保持一致
  const byCode = new Map(rows.value.map((r) => [r.symbol.code, r]))
  const next = codes.map((c) => byCode.get(c)).filter((r): r is WatchRow => r != null)
  if (next.length !== rows.value.length) return
  rows.value = next
  const groupId = groupsStore.selectedId
  try {
    // 分组视图写组内顺序；全部品种视图写全局顺序
    if (groupId != null) {
      await api.reorderGroupSymbols(groupId, codes)
    } else {
      await api.reorderSymbols(codes)
    }
    recordCurrentModeOrder(codes)
    groupsStore.bumpRevision()
  } catch (err) {
    notify.error(String(err))
    await loadAll() // 落库失败则回滚为服务端顺序
  }
}

type OrderMode = 'custom' | 'sector'
interface ScopeOrderState {
  mode: OrderMode
  customOrder?: string[]
  sectorOrder?: string[]
}

const ORDER_MODES_KEY = 'ntrend_dashboard_order_modes_v1'
const LEGACY_SECTOR_UNDO_KEY = 'ntrend_sector_sort_undo_v1'

function loadOrderModesMap(): Record<string, ScopeOrderState> {
  try {
    const raw = localStorage.getItem(ORDER_MODES_KEY)
    if (raw) {
      const parsed = JSON.parse(raw)
      if (parsed && typeof parsed === 'object') return parsed
    }
    // 兼容迁移：如果之前点过「按板块整理」，自动把原序迁为自由模式顺序
    const legacyRaw = localStorage.getItem(LEGACY_SECTOR_UNDO_KEY)
    if (legacyRaw) {
      const legacy = JSON.parse(legacyRaw)
      if (legacy && typeof legacy === 'object') {
        const migrated: Record<string, ScopeOrderState> = {}
        for (const [scope, codes] of Object.entries(legacy)) {
          if (Array.isArray(codes) && codes.length) {
            migrated[scope] = { mode: 'sector', customOrder: codes.map(String) }
          }
        }
        return migrated
      }
    }
    return {}
  } catch {
    return {}
  }
}

function saveOrderModesMap(map: Record<string, ScopeOrderState>) {
  try {
    localStorage.setItem(ORDER_MODES_KEY, JSON.stringify(map))
  } catch {
    // 忽略受限环境写入失败
  }
}

const orderModesMap = ref<Record<string, ScopeOrderState>>(loadOrderModesMap())
const sectorSorting = ref(false)
const orderScope = computed(() =>
  groupsStore.selectedId == null ? 'all' : `group:${groupsStore.selectedId}`,
)
const activeOrderMode = computed<OrderMode>(
  () => orderModesMap.value[orderScope.value]?.mode ?? 'custom',
)

function updateScopeOrderState(scope: string, patch: Partial<ScopeOrderState>) {
  const prev = orderModesMap.value[scope] ?? { mode: 'custom' }
  const nextMap = { ...orderModesMap.value, [scope]: { ...prev, ...patch } }
  orderModesMap.value = nextMap
  saveOrderModesMap(nextMap)
}

function recordCurrentModeOrder(codes: string[]) {
  const scope = orderScope.value
  const mode = orderModesMap.value[scope]?.mode ?? 'custom'
  if (mode === 'sector') {
    updateScopeOrderState(scope, { sectorOrder: [...codes] })
  } else {
    updateScopeOrderState(scope, { customOrder: [...codes] })
  }
}

async function persistRowOrder(codes: string[]): Promise<boolean> {
  const byCode = new Map(rows.value.map((r) => [r.symbol.code, r]))
  const next = codes.map((c) => byCode.get(c)).filter((r): r is WatchRow => r != null)
  if (next.length !== rows.value.length) return false
  rows.value = next
  const groupId = groupsStore.selectedId
  try {
    if (groupId != null) {
      await api.reorderGroupSymbols(groupId, codes)
    } else {
      await api.reorderSymbols(codes)
    }
    groupsStore.bumpRevision()
    return true
  } catch (err) {
    notify.error(String(err))
    await loadAll()
    return false
  }
}

async function switchOrderMode(target: OrderMode) {
  if (sectorSorting.value) return
  const scope = orderScope.value
  const currentCodes = rows.value.map((r) => r.symbol.code)
  const state = orderModesMap.value[scope] ?? { mode: 'custom' }
  if (state.mode === target) return

  // 切走前先把当前模式正在使用的顺序固化下来
  const updatedState: ScopeOrderState = { ...state }
  if (state.mode === 'custom') {
    updatedState.customOrder = [...currentCodes]
  } else {
    updatedState.sectorOrder = [...currentCodes]
  }

  const nextCodes = target === 'sector'
    ? (updatedState.sectorOrder?.length
        ? reconcileOrder(currentCodes, updatedState.sectorOrder)
        : sortCodesBySector(currentCodes))
    : reconcileOrder(currentCodes, updatedState.customOrder)

  if (target === 'sector') {
    updatedState.sectorOrder = [...nextCodes]
  } else {
    updatedState.customOrder = [...nextCodes]
  }
  updatedState.mode = target

  const prevMap = orderModesMap.value
  const nextMap = { ...prevMap, [scope]: updatedState }
  orderModesMap.value = nextMap
  saveOrderModesMap(nextMap)

  if (currentCodes.length < 2 || nextCodes.every((c, i) => c === currentCodes[i])) {
    return
  }
  sectorSorting.value = true
  try {
    const ok = await persistRowOrder(nextCodes)
    if (!ok) {
      orderModesMap.value = prevMap
      saveOrderModesMap(prevMap)
    }
  } finally {
    sectorSorting.value = false
  }
}

async function resetSectorOrder() {
  if (sectorSorting.value || rows.value.length < 2) return
  const scope = orderScope.value
  const currentCodes = rows.value.map((r) => r.symbol.code)
  const defaultCodes = sortCodesBySector(currentCodes)
  const prev = orderModesMap.value[scope]
  updateScopeOrderState(scope, { mode: 'sector', sectorOrder: [...defaultCodes] })
  if (defaultCodes.every((c, i) => c === currentCodes[i])) {
    message?.info?.('当前已是默认板块顺序')
    return
  }
  sectorSorting.value = true
  try {
    const ok = await persistRowOrder(defaultCodes)
    if (!ok && prev) {
      const rollback = { ...orderModesMap.value, [scope]: prev }
      orderModesMap.value = rollback
      saveOrderModesMap(rollback)
      return
    }
    message?.success?.('已重置为默认 7 板块顺序（自由模式顺序不受影响）')
  } finally {
    sectorSorting.value = false
  }
}

/** 行右键菜单：分组操作 + 彻底删除品种 */
async function onRowContextMenu(row: WatchRow, e: MouseEvent) {
  // 先同步阻止浏览器默认菜单，再异步查分组归属，避免原生菜单闪现
  e.preventDefault()
  let memberGroups: GroupRow[] = []
  try {
    memberGroups = await api.listSymbolGroups(row.symbol.code)
  } catch {
    // 查询失败不影响菜单弹出，仅少了对勾标识
  }
  openSymbolContextMenu(e, {
    groups: groupsStore.groups,
    selectedGroupId: groupsStore.selectedId,
    symbol: row.symbol.code,
    isFollowed: !!row.symbol.is_followed,
    memberGroupIds: new Set(memberGroups.map((g) => g.id)),
    onToggleFollow: () => handleToggleFollow(row),
    onRemoveFromGroup: () => handleRemoveFromGroup(row),
    onCopyToGroup: (g) => handleCopyToGroup(row, g),
    onMoveToGroup: (g) => handleMoveToGroup(row, g),
    onDeleteSymbol: () => handleDelete(row),
  })
}

/** 切换品种关注状态 */
async function handleToggleFollow(row: WatchRow) {
  const code = row.symbol.code
  const next = !row.symbol.is_followed
  row.symbol.is_followed = next
  try {
    await symbolsStore.setFollowed(code, next)
    groupsStore.bumpRevision()
    notify.success(next ? `已关注 ${code}` : `已取消关注 ${code}`)
  } catch (err) {
    row.symbol.is_followed = !next
    notify.error(String(err))
  }
}

/** 删除品种：先弹确认框，确认后再删除并刷新表格 */
async function handleDelete(row: WatchRow) {
  const ok = await confirmAction({
    title: '删除品种',
    content: `确定删除 ${row.symbol.code} 吗？将同时删除其K线数据。`,
    positiveText: '删除',
    negativeText: '取消',
    type: 'warning',
  })
  if (!ok) return
  try {
    await symbolsStore.remove(row.symbol.code)
    notify.success(`${row.symbol.code} 已删除`)
    await loadAll()
  } catch (err) {
    notify.error(String(err))
  }
}

async function handleRemoveFromGroup(row: WatchRow) {
  const groupId = groupsStore.selectedId
  if (groupId == null) return
  try {
    await api.removeSymbolFromGroup(row.symbol.code, groupId)
    notify.success(`${row.symbol.code} 已从该组删除`)
    await loadAll()
  } catch (err) {
    notify.error(String(err))
  }
}

async function handleCopyToGroup(row: WatchRow, group: GroupRow) {
  try {
    await api.addSymbolToGroup(row.symbol.code, group.id)
    notify.success(`${row.symbol.code} 已复制到「${group.name}」`)
  } catch (err) {
    notify.error(String(err))
  }
}

async function handleMoveToGroup(row: WatchRow, group: GroupRow) {
  const fromId = groupsStore.selectedId
  if (fromId == null) return
  try {
    // 先加入目标组，再从原组移除：即使第二步失败，品种也不会丢失
    await api.addSymbolToGroup(row.symbol.code, group.id)
    await api.removeSymbolFromGroup(row.symbol.code, fromId)
    notify.success(`${row.symbol.code} 已移动到「${group.name}」`)
    await loadAll()
  } catch (err) {
    notify.error(String(err))
  }
}

async function onSelectGroup(name: string) {
  await groupsStore.select(name === 'all' ? null : Number(name))
  await loadAll()
}

function openCreateGroup() {
  newGroupName.value = ''
  groupModal.value = 'create'
}

async function doCreateGroup() {
  const name = newGroupName.value.trim()
  if (!name) return
  try {
    await groupsStore.create(name)
    notify.success(`已创建分组「${name}」`)
    groupModal.value = null
    await loadAll()
  } catch (err) {
    notify.error(String(err))
  }
}

function openManageGroup() {
  groupNameDrafts.value = Object.fromEntries(
    groupsStore.groups.map((g) => [g.id, g.name]),
  ) as Record<number, string>
  groupModal.value = 'manage'
  // 等弹窗内容渲染完成后，再给分组列表挂载拖拽排序
  nextTick(() => setupGroupSortable())
}

async function doRenameGroup(g: GroupRow) {
  const name = (groupNameDrafts.value[g.id] ?? '').trim()
  // 以 store 里的最新名称为准，避免失焦保存与点击保存图标重复提交
  const current = groupsStore.groups.find((x) => x.id === g.id)?.name ?? g.name
  if (!name || name === current) {
    // 未修改或名称为空：还原为当前名称，避免输入框显示空白
    groupNameDrafts.value[g.id] = current
    return
  }
  try {
    await groupsStore.rename(g.id, name)
    notify.success(`已重命名为「${name}」`)
  } catch (err) {
    notify.error(String(err))
    groupNameDrafts.value[g.id] = current
  }
}

async function doDeleteGroup(g: GroupRow) {
  const ok = await confirmAction({
    title: '删除分组',
    content: `确定删除分组「${g.name}」吗？分组内的品种不会被删除。`,
    positiveText: '删除',
    negativeText: '取消',
    type: 'warning',
  })
  if (!ok) return
  try {
    await groupsStore.remove(g.id)
    notify.success(`已删除分组「${g.name}」`)
    await loadAll()
  } catch (err) {
    notify.error(String(err))
  }
}

/**
 * Sortable 挂载到管理弹窗的分组列表：拖动手柄重排分组。
 * 顺序变化后先本地更新（标签页立即跟随），再落库并广播。
 */
function setupGroupSortable() {
  const el = groupListEl.value
  if (!el) return
  if (groupSortable?.el === el) return
  groupSortable?.destroy()
  groupSortable = Sortable.create(el, {
    animation: 150,
    draggable: '.group-manage-row',
    // 只允许拖动手柄触发拖拽，输入框/按钮不受影响
    handle: '.group-drag-handle',
    filter: 'input, button, textarea, select',
    preventOnFilter: false,
    forceFallback: true,
    fallbackClass: 'group-row-fallback',
    fallbackOnBody: true,
    ghostClass: 'group-row-ghost',
    chosenClass: 'group-row-chosen',
    onStart: () => {
      groupDragging.value = true
      insertBeforeKey.value = null
    },
    onMove: onGroupMove,
    onEnd: () => persistGroupOrder(),
  })
}

/** 拖拽移动判定：与品种列表/表格同一套「上半插前、下半插后」规则 */
function onGroupMove(evt: {
  related: HTMLElement | null
  relatedRect: { top: number; bottom: number; height: number } | null
  willInsertAfter?: boolean
  originalEvent?: Event | null
}): boolean | 1 | -1 {
  const related = evt.related as HTMLElement | null
  const isRow = !!related?.closest?.('.group-manage-row')
  if (!isRow || !related) {
    // 目标是列表容器本身（末尾空区域）：按默认逻辑插到末尾
    const boundary = evt.willInsertAfter ? related?.nextElementSibling : related
    insertBeforeKey.value =
      (boundary as HTMLElement | null)?.getAttribute('data-key') ?? null
    return true
  }
  const rect =
    evt.relatedRect ??
    (related.getBoundingClientRect() as { top: number; bottom: number; height: number })
  const mouseY = (evt.originalEvent as MouseEvent | null)?.clientY ?? rect.top + rect.height / 2
  const after = mouseY > rect.top + rect.height / 2
  // 插入 related 之后时，边界是 related 的下一行；插入之前时，边界就是 related
  const boundary = after ? related.nextElementSibling : related
  insertBeforeKey.value =
    (boundary as HTMLElement | null)?.getAttribute('data-key') ?? null
  return after ? 1 : -1
}

async function persistGroupOrder() {
  groupDragging.value = false
  insertBeforeKey.value = null
  const el = groupListEl.value
  if (!el) return
  // 读取拖拽后的 DOM 新顺序：'all' 代表「全部品种」虚拟行，其余为分组 id
  const order: Array<number | 'all'> = []
  for (const row of el.querySelectorAll<HTMLElement>('.group-manage-row')) {
    const key = row.getAttribute('data-key')
    if (key === 'all') {
      order.push('all')
    } else if (key != null && /^\d+$/.test(key)) {
      order.push(Number(key))
    }
  }
  // 关键：Sortable 已直接移动了 DOM，Vue 并不知道。先把行恢复成 Vue 当前渲染的顺序
  // （groupTabs 即 store 顺序），随后 Vue 再基于新的 store 顺序自己完成重排；
  // 否则 Vue 的 keyed diff 会拿“被手动移动过的 DOM”对比，产生重复/丢失的行。
  // 顺带做防御性去重，清理历史脏状态。
  const rowsByKey = new Map<string, HTMLElement>()
  for (const row of [...el.querySelectorAll<HTMLElement>('.group-manage-row')]) {
    const key = row.getAttribute('data-key') ?? ''
    if (rowsByKey.has(key)) {
      row.remove()
    } else {
      rowsByKey.set(key, row)
    }
  }
  const expectedKeys = groupTabs.value.map((t) =>
    t.kind === 'all' ? 'all' : String(t.g.id),
  )
  for (const key of expectedKeys) {
    const row = rowsByKey.get(key)
    if (row) el.appendChild(row)
  }
  for (const row of [...el.querySelectorAll<HTMLElement>('.group-manage-row')]) {
    if (!expectedKeys.includes(row.getAttribute('data-key') ?? '')) {
      row.remove()
    }
  }
  if (order.length !== groupsStore.groups.length + 1) return
  const allPosition = order.indexOf('all')
  if (allPosition < 0) return
  const ids = order.filter((x): x is number => x !== 'all')
  if (!ids.length) return
  try {
    await groupsStore.reorder(ids, allPosition)
  } catch (err) {
    notify.error(String(err))
  }
}

const fmt = (v: number | null | undefined, digits = 1) =>
  v == null ? '—' : v.toFixed(digits)

const trendColor = (v: number | null) =>
  v == null || v === 0 ? '#94a3b8' : v > 0 ? '#e03131' : '#0f9d58'

/** 涨跌点数：按量级自适应小数位（几百点 1 位、几点 2 位、零点几 3 位） */
const fmtPoints = (v: number | null | undefined) => {
  if (v == null) return '—'
  const a = Math.abs(v)
  const digits = a >= 100 ? 1 : a >= 1 ? 2 : 3
  return `${v >= 0 ? '+' : ''}${v.toFixed(digits)}`
}

function dirLabel(s: PatternEvent) {
  return s.direction === 'up' ? '做多' : s.direction === 'down' ? '做空' : s.direction
}

function levelLabel(s: PatternEvent) {
  return s.level === 'fine' ? '精细' : s.level === 'large' ? '较大' : s.level === 'box' ? '箱体' : s.level
}

function patternLabel(s: PatternEvent) {
  return `${dirLabel(s)} ${levelLabel(s)}${s.level === 'box' ? '' : 'N'}`
}

function precloseCountdown(signal: { session_close_ts: string; state: string }) {
  if (signal.state !== 'precheck' && signal.state !== 'provisional') return signal.session_close_ts.slice(11, 16)
  const closeMs = new Date(signal.session_close_ts.replace(' ', 'T')).getTime()
  const seconds = Math.max(0, Math.floor((closeMs - precloseClock.value) / 1000))
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

function precloseOutcome(signal: PrecloseSignal | PrecloseCandidate) {
  return 'outcome' in signal && signal.outcome ? signal.outcome : '已观察'
}

function isCandidate(s: PrecloseSignal | PrecloseCandidate): s is PrecloseCandidate {
  return 'warning_kind' in s
}

function precloseTypeTitle(s: PrecloseSignal | PrecloseCandidate) {
  return isCandidate(s) ? '未收盘临时推演 (机制二)' : '正式候选预检测 (机制一)'
}

function precloseStateBadge(state: string) {
  switch (state) {
    case 'precheck':
      return { text: '预检测中', color: '#b45309', bg: 'rgba(245, 158, 11, 0.15)' }
    case 'provisional':
      return { text: '临时预判', color: '#b45309', bg: 'rgba(245, 158, 11, 0.15)' }
    case 'confirmed':
      return { text: '已确认', color: '#1677ff', bg: 'rgba(22, 119, 255, 0.15)' }
    case 'observed':
      return { text: '已观察', color: '#0f9d58', bg: 'rgba(15, 157, 88, 0.15)' }
    case 'invalidated':
      return { text: '已失效', color: '#94a3b8', bg: 'rgba(148, 163, 184, 0.15)' }
    case 'superseded':
      return { text: '已提前触发', color: '#6366f1', bg: 'rgba(99, 102, 241, 0.15)' }
    default:
      return { text: state, color: '#64748b', bg: 'rgba(100, 116, 139, 0.12)' }
  }
}

function goToChart(symbol: string) {
  router.push({ name: 'chart', params: { symbol } })
}

/** 状态胶囊的短标签（与 K 线图左侧品种列表一致） */
function stateLabel(state: string) {
  switch (state) {
    case 'pending':
      return '等待触发'
    case 'triggered':
      return '已触发'
    case 'closed':
      return '已了结'
    case 'expired':
      return '过时'
    default:
      return state
  }
}

/** 状态胶囊配色：与 K 线图左侧品种列表一致 */
function stateCls(state: string): string {
  if (state === 'pending') return 'pending'
  if (state === 'triggered') return 'triggered'
  if (state === 'closed') return 'stale'
  if (state === 'expired') return 'expired'
  return 'muted'
}

/** 评分分档：达到配置门槛按完整样式显示，每低 0.2 分缩小变浅一档 */
function scoreTier(score: number | null | undefined) {
  const fullScore = settingsStore.settings.ui.score_pill_full_score ?? 3.5
  if (score == null) return 'score-0'
  if (score >= fullScore) return 'score-5'
  if (score >= fullScore - 0.2) return 'score-4'
  if (score >= fullScore - 0.4) return 'score-3'
  if (score >= fullScore - 0.6) return 'score-2'
  if (score >= fullScore - 0.8) return 'score-1'
  return 'score-0'
}

const latestEnergy = ref<EnergyBarObservation | null>(null)
const energyError = ref(false)
let energyTimer: ReturnType<typeof setInterval> | undefined
let readingEnergy = false
async function refreshEnergy() {
  if (readingEnergy || document.hidden) return
  readingEnergy = true
  try {
    latestEnergy.value = await api.getLatestEnergy()
    energyError.value = false
  } catch {
    energyError.value = true
  } finally {
    readingEnergy = false
  }
}
function startEnergyUpdates() {
  if (energyTimer != null) return
  void refreshEnergy()
  energyTimer = setInterval(refreshEnergy, 20_000)
}
function stopEnergyUpdates() {
  clearInterval(energyTimer)
  energyTimer = undefined
}
onMounted(startEnergyUpdates)
onActivated(startEnergyUpdates)
onDeactivated(stopEnergyUpdates)
onBeforeUnmount(stopEnergyUpdates)

const continuationColumn: DataTableColumn<WatchRow> = {
  title: '延续形态',
  key: 'continuation',
  width: 98,
  align: 'center',
  render: (r) => r.signal ? h(ContinuationBadge, { snapshot: r.signal.continuation }) : '—',
}

const energyLegacyColumn: DataTableColumn<WatchRow> = {
  title: '反转震荡',
  key: 'energy_legacy',
  width: 86,
  align: 'center',
  render: (r) => r.signal
    ? h(EnergyRegimeBadge, { symbol: r.signal.symbol, direction: r.signal.direction, snapshot: r.signal.energy_regime, mode: 'legacy' })
    : '—',
}

const energyErColumn: DataTableColumn<WatchRow> = {
  title: 'ER23',
  key: 'energy_er',
  width: 96,
  align: 'center',
  render: (r) => r.signal
    ? h(EnergyRegimeBadge, { symbol: r.signal.symbol, direction: r.signal.direction, snapshot: r.signal.energy_regime, mode: 'er' })
    : '—',
}

const energyPeerColumn: DataTableColumn<WatchRow> = {
  title: '板块方向',
  key: 'energy_peer',
  width: 98,
  align: 'center',
  render: (r) => r.signal
    ? h(EnergyRegimeBadge, { symbol: r.signal.symbol, direction: r.signal.direction, snapshot: r.signal.energy_regime, mode: 'peer' })
    : '—',
}

const energyColumn: DataTableColumn<WatchRow> = {
  title: '预警环境',
  key: 'energy',
  width: 156,
  align: 'center',
  render: (r) => r.signal
    ? h(EnergyRegimeBadge, { symbol: r.signal.symbol, direction: r.signal.direction, snapshot: r.signal.energy_regime })
    : '—',
}

const columns: DataTableColumns<WatchRow> = [
  {
    title: '代码',
    key: 'code',
    width: 100,
    render: (r) => {
      const sector = getSymbolSector(r.symbol.code)
      return h('div', { class: 'cell-code-wrap', title: `板块：${sector.label}` }, [
        r.symbol.is_followed ? h(Star, { class: 'cell-star-icon' }) : null,
        h('span', { class: 'cell-code' }, r.symbol.code),
      ])
    },
  },
  {
    title: '名称',
    key: 'name',
    width: 112,
    ellipsis: { tooltip: true },
    render: (r) =>
      h(
        'span',
        { class: 'cell-name' },
        r.symbol.name && r.symbol.name !== r.symbol.code ? r.symbol.name : '—',
      ),
  },
  {
    title: '最新价',
    key: 'latest',
    width: 92,
    align: 'right',
    render: (r) =>
      h(
        'span',
        { class: 'cell-price', style: { color: trendColor(r.changePct) } },
        fmt(r.latest, 1),
      ),
  },
  {
    title: '涨跌幅',
    key: 'change',
    width: 92,
    align: 'right',
    render: (r) =>
      r.changePct == null
        ? h('span', { class:'cell-empty' }, '—')
      // placeholder
        : h(
            'span',
            { class: 'cell-pct', style: { color: trendColor(r.changePct) } },
            `${r.changePct >= 0 ? '+' : ''}${r.changePct.toFixed(2)}%`,
          ),
  },
  {
    title: '涨跌点数',
    key: 'change_pts',
    width: 92,
    align: 'right',
    render: (r) =>
      r.changePts == null
        ? h('span', { class:'cell-empty' }, '—')
      // placeholder
        : h(
            'span',
            { class: 'cell-pts', style: { color: trendColor(r.changePct) } },
            fmtPoints(r.changePts),
          ),
  },
  {
    title: '形态',
    key: 'pattern',
    width: 132,
    maxWidth: 150,
    render: (r) => {
      const s = r.signal
      if (!s) return h('span', { class:'cell-empty' }, '—')
      // placeholder
      const tip = `${patternLabel(s)} · ${s.grade} · 评分 ${s.entry_score.toFixed(2)}`
      return h(
        'div',
        { class: 'pattern-pills', title: tip },
        [
          h(
            'span',
            { class: `pill pill-dir ${s.direction === 'up' ? 'is-up' : 'is-down'}` },
            patternLabel(s),
          ),
          h('span', { class: 'pill pill-grade' }, s.grade),
        ],
      )
    },
  },
  {
    title: '单K',
    key: 'singleBar',
    width: 84, // 原 56 → 84 防止挤到涨跌点数
    align: 'center',
    render: (r) => {
      const sb = scansStore.singleBars.get(r.symbol.code)
      if (!sb) return h('span', { class:'cell-empty' }, '—')
      return h('span', { 
      class: 'cell-singlebar',
      style: singleBarBadgeStyle(sb.kind)+'padding:1px 7px;font-size:11px;white-space:nowrap;line-height:16px;display:inline-block',
      title: singleBarTitle(sb)
    }, sb.label)
    },
  },
  {
    title: '状态',
    key: 'state',
    width: 104,
    render: (r) => {
      const sig = r.signal
      return sig
        ? h(
            'span',
            {
              class: `state-pill is-${stateCls(sig.state)} is-${scoreTier(sig.entry_score)}`,
              title: sig.state,
            },
            [h('span', { class: 'state-dot' }), stateLabel(sig.state)],
          )
        : h('span', { class:'cell-empty' }, '—')
      // placeholder
    },
  },
  {
    title: '评分',
    key: 'score',
    width: 132,
    align: 'right',
    render: (r) => {
      if (!r.signal) return h('span', { class: 'cell-empty' }, '—')
      const favorable = isV3MidFavorable(r.signal.quality)
      const v3Text = qualityText(r.signal.quality?.v3?.v3_clean)
      return h('div', { class: 'cell-score-wrap' }, [
        h('span', { class: 'cell-score-main' }, r.signal.entry_score.toFixed(2)),
        h(
          'span',
          {
            class: ['cell-score-v3', { 'v3-mid-favorable': favorable }],
            title: `V3 质量分：${v3Text}${favorable ? '（偏优区间）' : ''}`,
          },
          [h('span', { class: 'cell-score-v3-lbl' }, 'V3'), v3Text],
        ),
      ])
    },
  },
  energyLegacyColumn,
  energyErColumn,
  energyPeerColumn,
  continuationColumn,
  {
    title: '启用',
    key: 'enabled',
    width: 64,
    render: (r) =>
      h(NSwitch, {
        size: 'small',
        value: r.symbol.enabled,
        onUpdateValue: (v: boolean) => symbolsStore.setFlags(r.symbol.code, r.symbol.watchlist, v),
      }),
  },
]

onMounted(async () => {
  const mountedAt = performance.now()
  reportPerformance('dashboard_mounted', mountedAt)
  precloseTimer = setInterval(() => { precloseClock.value = Date.now() }, 1000)
  // 设置与分组并行加载，不串行阻塞首绘
  const settingsP = settingsStore.load().catch(() => {})
  const groupsP = groupsStore.load().catch(() => {})
  unlisteners.push(
    await onDataUpdated(() => {
      if (listDragging.value) return
      loadAll()
    }),
  )
  unlisteners.push(await onQuotesUpdated(applyQuotes))
  unlisteners.push(await onPrecloseSignal((updates) => {
    const byId = new Map(precloseSignals.value.map((x) => [x.id, x]))
    for (const update of updates) {
      const old = byId.get(update.id)
      if (update.state === 'precheck' || update.state === 'confirmed') {
        byId.set(update.id, update)
      } else {
        byId.delete(update.id)
      }
      if (!old && update.state === 'precheck' && settingsStore.settings.preclose.in_app_notify) {
        notify.info(`${update.symbol} 收盘前预检测：${update.direction === 'up' ? '做多' : '做空'}，来源正式候选 #${update.parent_event_id}`, { duration: 8000 })
      }
    }
    precloseSignals.value = [...byId.values()]
      .filter((s) => isPrecloseWithinRetention(s))
      .sort((a, b) => b.emitted_at.localeCompare(a.emitted_at))
  }))
  unlisteners.push(await onPrecloseCandidate((updates) => {
    const byId = new Map(precloseCandidates.value.map((x) => [x.id, x]))
    for (const update of updates) {
      const old = byId.get(update.id)
      if (update.state === 'provisional' || update.state === 'confirmed') {
        byId.set(update.id, update)
      } else {
        byId.delete(update.id)
      }
      if (!old && update.state === 'provisional' && settingsStore.settings.preclose.in_app_notify) {
        notify.info(`${update.symbol} 临时未收盘扫描：${update.direction === 'up' ? '预做多' : '预做空'}，评分 ${update.entry_score.toFixed(2)}，待收盘确认`, { duration: 8000 })
      }
    }
    precloseCandidates.value = [...byId.values()]
      .filter((c) => isPrecloseWithinRetention(c))
      .sort((a, b) => b.emitted_at.localeCompare(a.emitted_at))
  }))
  // 扫描完成时同步更新内存里的最新扫描结果，避免图表页「全部N形态」停留在旧扫描
  unlisteners.push(
    await onScanCompleted((result) => {
      scansStore.ingest(result)
      if (!listDragging.value) loadAll()
    }),
  )
  reportPerformance('dashboard_events_ready', performance.now() - mountedAt)
  await Promise.all([settingsP, groupsP])
  reportPerformance('dashboard_settings_ready', performance.now() - mountedAt)
  // 恢复上次打开的分组表格；分组已不存在时回退到“全部品种”
  const last = settingsStore.settings.ui.last_group_id
  groupsStore.selectedId =
    last != null && groupsStore.groups.some((g) => g.id === last) ? last : null
  try {
    await loadAll()
  } finally {
    dashboardInitialized = true
  }
  await nextTick()
  setupTableSortable()
})

// 组内顺序在别处被改动（如K线页左侧拖拽）时，重拉表格
watch(() => groupsStore.revision, () => {
  if (listDragging.value) return
  loadAll()
})
// 标题栏操作完成（刷新/添加品种/刷新名称）后重拉表格；扫描由 scan-completed 事件驱动
watch(
  () => actionsStore.reloadTick,
  () => {
    if (!dashboardInitialized || listDragging.value) return
    loadAll()
  },
)
// 数据从空到有、或 keep-alive 重新激活时 tbody 可能被重建，重建 Sortable
watch(
  () => rows.value.length,
  async (len) => {
    if (!len) return
    await nextTick()
    setupTableSortable()
  },
)
// 关闭管理分组弹窗时销毁拖拽实例，避免占用已卸载的 DOM
watch(groupModal, (v) => {
  if (v !== 'manage') {
    groupSortable?.destroy()
    groupSortable = null
  }
})
// keep-alive 缓存页面：从K线图返回时重拉数据，避免表格停留在旧扫描结果
onActivated(() => {
  setupTableSortable()
  if (dashboardInitialized) loadAll()
})

onBeforeUnmount(() => {
  if (precloseTimer) clearInterval(precloseTimer)
  precloseTimer = null
  tableSortable?.destroy()
  tableSortable = null
  columnSortable?.destroy()
  columnSortable = null
  for (const timer of flashTimers.values()) clearTimeout(timer)
  flashTimers.clear()
  for (const fn of unlisteners) fn()
})

// ── 移动端表格列配置与自定义顺序 ──
export type MobileColumnKey = 'symbol_info' | 'latest' | 'change' | 'pattern' | 'state' | 'energy' | 'continuation' | 'singleBar'

const MOBILE_COLUMN_ORDER_KEY = 'ntrend_mobile_col_order_v1'
const MOBILE_COLUMN_VISIBILITY_KEY = 'ntrend_mobile_col_vis_v1'

const DEFAULT_MOBILE_COLUMN_ORDER: MobileColumnKey[] = [
  'symbol_info',
  'latest',
  'change',
  'pattern',
  'state',
  'energy',
  'continuation',
  'singleBar',
]

const MOBILE_COLUMN_META: Record<MobileColumnKey, { title: string; desc: string }> = {
  symbol_info: { title: '品种', desc: '品种名称与合约代码' },
  latest: { title: '最新价', desc: '最新成交价及涨跌色' },
  change: { title: '涨跌幅', desc: '当日涨跌百分比胶囊' },
  pattern: { title: '形态', desc: 'N字/箱体形态识别信号' },
  state: { title: '状态', desc: '信号触发与时效状态' },
  continuation: { title: '延续形态', desc: '强趋势浅回撤 V1，仅观察' },
  energy: { title: '预警环境', desc: '预警时冻结的板块环境，仅观察' },
  singleBar: { title: '十字星', desc: '十字星/单K形态识别' },
}

function loadMobileColumnOrder(): MobileColumnKey[] {
  try {
    const saved = localStorage.getItem(MOBILE_COLUMN_ORDER_KEY)
    if (saved) {
      const parsed = JSON.parse(saved)
      if (Array.isArray(parsed)) {
        // 兼容旧版键名
        const normalized = parsed.map((k) => (k === 'pattern_or_sig' ? 'pattern' : k))
        const validKeys = normalized.filter((k): k is MobileColumnKey =>
          DEFAULT_MOBILE_COLUMN_ORDER.includes(k as MobileColumnKey),
        )
        const uniqueKeys = [...new Set(validKeys)]
        // 自动补充新增的列（如 state、singleBar）
        for (const defKey of DEFAULT_MOBILE_COLUMN_ORDER) {
          if (!uniqueKeys.includes(defKey)) {
            uniqueKeys.push(defKey)
          }
        }
        return uniqueKeys
      }
    }
  } catch {}
  return [...DEFAULT_MOBILE_COLUMN_ORDER]
}

function loadMobileColumnVisibility(): Record<MobileColumnKey, boolean> {
  try {
    const saved = localStorage.getItem(MOBILE_COLUMN_VISIBILITY_KEY)
    if (saved) {
      const parsed = JSON.parse(saved)
      if (typeof parsed === 'object' && parsed !== null) {
        const res = {} as Record<MobileColumnKey, boolean>
        for (const key of DEFAULT_MOBILE_COLUMN_ORDER) {
          res[key] = (parsed as Record<string, boolean>)[key] !== false
        }
        return res
      }
    }
  } catch {}
  return {
    symbol_info: true,
    latest: true,
    change: true,
    pattern: true,
    state: true,
    energy: true,
    continuation: true,
    singleBar: true,
  }
}

const mobileColumnOrder = ref<MobileColumnKey[]>(loadMobileColumnOrder())
const mobileColumnVisible = ref<Record<MobileColumnKey, boolean>>(loadMobileColumnVisibility())
const showMobileColumnModal = ref(false)
const columnListEl = ref<HTMLElement | null>(null)
let columnSortable: Sortable | null = null

watch(
  mobileColumnOrder,
  (val) => {
    try {
      localStorage.setItem(MOBILE_COLUMN_ORDER_KEY, JSON.stringify(val))
    } catch {}
  },
  { deep: true },
)

watch(
  mobileColumnVisible,
  (val) => {
    try {
      localStorage.setItem(MOBILE_COLUMN_VISIBILITY_KEY, JSON.stringify(val))
    } catch {}
  },
  { deep: true },
)

watch(showMobileColumnModal, async (open) => {
  if (open) {
    await nextTick()
    if (columnListEl.value) {
      columnSortable?.destroy()
      columnSortable = Sortable.create(columnListEl.value, {
        animation: 150,
        handle: '.col-drag-handle',
        draggable: '.col-edit-item',
        ghostClass: 'col-item-ghost',
        onEnd: (evt) => {
          if (evt.oldIndex == null || evt.newIndex == null || evt.oldIndex === evt.newIndex) return
          const arr = [...mobileColumnOrder.value]
          const [moved] = arr.splice(evt.oldIndex, 1)
          arr.splice(evt.newIndex, 0, moved)
          mobileColumnOrder.value = arr
        },
      })
    }
  } else {
    columnSortable?.destroy()
    columnSortable = null
  }
})

function moveMobileColumn(index: number, direction: 'up' | 'down') {
  const targetIndex = direction === 'up' ? index - 1 : index + 1
  if (targetIndex < 0 || targetIndex >= mobileColumnOrder.value.length) return
  const arr = [...mobileColumnOrder.value]
  const item = arr.splice(index, 1)[0]
  arr.splice(targetIndex, 0, item)
  mobileColumnOrder.value = arr
}

function toggleMobileColumnVisible(key: MobileColumnKey) {
  const current = mobileColumnVisible.value[key] !== false
  if (current) {
    const visibleCount = mobileColumnOrder.value.filter(
      (k) => mobileColumnVisible.value[k] !== false,
    ).length
    if (visibleCount <= 1) {
      message?.warning?.('至少需要保留一列显示')
      return
    }
  }
  mobileColumnVisible.value = {
    ...mobileColumnVisible.value,
    [key]: !current,
  }
}

function resetMobileColumns() {
  mobileColumnOrder.value = [...DEFAULT_MOBILE_COLUMN_ORDER]
  mobileColumnVisible.value = {
    symbol_info: true,
    latest: true,
    change: true,
    pattern: true,
    state: true,
    energy: true,
    continuation: true,
    singleBar: true,
  }
  message?.success?.('已恢复默认列展现顺序')
}

const mobileColumnDefs: Record<MobileColumnKey, DataTableColumn<WatchRow>> = {
  energy: energyColumn,
  continuation: continuationColumn,
  symbol_info: {
    title: '品种',
    key: 'symbol_info',
    minWidth: 80,
    width: 88,
    render: (r) => {
      const sector = getSymbolSector(r.symbol.code)
      return h('div', { class: 'mobile-sym-cell', title: `板块：${sector.label}` }, [
        h('div', { class: 'mobile-sym-name-row' }, [
          r.symbol.is_followed ? h(Star, { class: 'cell-star-icon mobile-star' }) : null,
          h(
            'span',
            { class: 'mobile-sym-name' },
            r.symbol.name && r.symbol.name !== r.symbol.code ? r.symbol.name : r.symbol.code,
          ),
        ]),
        h('span', { class: 'mobile-sym-code' }, r.symbol.code),
      ])
    },
  },
  latest: {
    title: '最新价',
    key: 'latest',
    width: 72,
    align: 'right',
    render: (r) =>
      h(
        'span',
        { class: 'mobile-price', style: { color: trendColor(r.changePct) } },
        fmt(r.latest, 1),
      ),
  },
  change: {
    title: '涨跌幅',
    key: 'change',
    width: 70,
    align: 'right',
    render: (r) => {
      if (r.changePct == null) return h('span', { class: 'cell-empty' }, '—')
      const isUp = r.changePct >= 0
      return h(
        'span',
        {
          class: ['mobile-pill-pct', isUp ? 'is-up' : 'is-down'],
        },
        `${isUp ? '+' : ''}${r.changePct.toFixed(2)}%`,
      )
    },
  },
  pattern: {
    title: '形态',
    key: 'pattern',
    width: 72,
    align: 'center',
    render: (r) => {
      const s = r.signal
      if (!s) return h('span', { class: 'cell-empty' }, '—')
      return h(
        'span',
        {
          class: ['mobile-sig-pill', s.direction === 'up' ? 'is-up' : 'is-down'],
          title: `${patternLabel(s)} · ${stateLabel(s.state)} · 评分 ${s.entry_score.toFixed(1)}`,
        },
        patternLabel(s),
      )
    },
  },
  state: {
    title: '状态',
    key: 'state',
    width: 76,
    align: 'center',
    render: (r) => {
      const sig = r.signal
      if (!sig) return h('span', { class: 'cell-empty' }, '—')
      return h(
        'span',
        {
          class: ['mobile-state-pill', `is-${stateCls(sig.state)}`],
          title: `${sig.state} · 评分 ${sig.entry_score.toFixed(1)}`,
        },
        stateLabel(sig.state),
      )
    },
  },
  singleBar: {
    title: '十字星',
    key: 'singleBar',
    width: 70,
    align: 'center',
    render: (r) => {
      const sb = scansStore.singleBars.get(r.symbol.code)
      if (!sb) return h('span', { class: 'cell-empty' }, '—')
      return h(
        'span',
        {
          class: 'cell-singlebar mobile-singlebar-badge',
          style:
            singleBarBadgeStyle(sb.kind) +
            'padding: 1px 5px; font-size: 10.5px; white-space: nowrap; line-height: 16px; border-radius: 4px; display: inline-block;',
          title: singleBarTitle(sb),
        },
        sb.label,
      )
    },
  },
}

const mobileColumns = computed<DataTableColumns<WatchRow>>(() => {
  return mobileColumnOrder.value
    .filter((k) => mobileColumnVisible.value[k] !== false)
    .map((k) => mobileColumnDefs[k])
})

const mobileTableScrollX = computed(() => {
  return mobileColumns.value.reduce((acc, col) => acc + (Number(col.width) || 75), 0)
})

const displayColumns = computed<DataTableColumns<TableRow>>(() => {
  const base = isMobile.value ? mobileColumns.value : columns
  const span = base.length
  return base.map((col, idx) => {
    const origRender = 'render' in col ? col.render : undefined
    return {
      ...col,
      ...(idx === 0
        ? { colSpan: (row: TableRow) => (isSectorHeader(row) ? span : 1) }
        : {}),
      render: (row: TableRow, rowIndex: number) => {
        if (isSectorHeader(row)) {
          if (idx !== 0) return null
          return h('div', { class: 'sector-header-cell' }, [
            h('span', { class: 'sector-header-dot', style: { backgroundColor: row.color } }),
            h('span', { class: 'sector-header-title', style: { color: row.color } }, row.label),
            h('span', { class: 'sector-header-count' }, `${row.count}`),
          ])
        }
        return origRender ? origRender(row, rowIndex) : null
      },
    } as DataTableColumn<TableRow>
  })
})
</script>

<template>
  <div class="page" :class="{ 'is-mobile-layout': isMobile }">
    <div v-if="visiblePrecloseSignals.length" class="preclose-strip">
      <span class="preclose-strip-title">收盘前预检测</span>
      <n-popover
        v-for="signal in visiblePrecloseSignals"
        :key="isCandidate(signal) ? `candidate-${signal.id}` : `signal-${signal.id}`"
        :trigger="isMobile ? 'click' : 'hover'"
        placement="bottom"
        :show-arrow="true"
        style="max-width: 320px; padding: 10px 12px;"
      >
        <template #trigger>
          <span
            class="preclose-chip"
            :class="`is-${signal.state}`"
            :title="`识别时间：${signal.emitted_at}`"
          >
            <span class="preclose-chip-time">{{ signal.emitted_at && signal.emitted_at.length >= 16 ? signal.emitted_at.slice(11, 16) : signal.emitted_at }}</span>
            {{ signal.symbol }} {{ signal.direction === 'up' ? '多' : '空' }} ·
            {{ signal.state === 'precheck' ? `距收盘 ${precloseCountdown(signal)} · 预检测` : signal.state === 'provisional' ? `距收盘 ${precloseCountdown(signal)} · 临时预判` : signal.state === 'confirmed' ? '已确认' : signal.state === 'observed' ? `开盘${precloseOutcome(signal)}` : signal.state }}
          </span>
        </template>
        <div class="preclose-detail-card">
          <div class="preclose-card-header">
            <div class="preclose-card-title">
              <span class="symbol-name">{{ signal.symbol }}</span>
              <span class="dir-tag" :class="signal.direction">{{ signal.direction === 'up' ? '做多' : '做空' }}</span>
              <span class="type-tag">{{ precloseTypeTitle(signal) }}</span>
            </div>
            <span
              class="state-badge"
              :style="{
                color: precloseStateBadge(signal.state).color,
                backgroundColor: precloseStateBadge(signal.state).bg,
              }"
            >
              {{ precloseStateBadge(signal.state).text }}
            </span>
          </div>

          <div class="preclose-card-rows">
            <div class="preclose-row highlight-row">
              <span class="row-label">识别时间</span>
              <span class="row-val time-val">{{ signal.emitted_at }}</span>
            </div>
            <div class="preclose-row">
              <span class="row-label">预计收盘</span>
              <span class="row-val">{{ signal.session_close_ts }}</span>
            </div>
            <div class="preclose-row">
              <span class="row-label">参考现价</span>
              <span class="row-val price-val">{{ fmt(signal.reference_price, 1) }}</span>
            </div>
            <div class="preclose-row">
              <span class="row-label">入场目标</span>
              <span class="row-val">入场 {{ fmt(signal.entry, 1) }} · 止损 {{ fmt(signal.stop, 1) }}</span>
            </div>

            <template v-if="isCandidate(signal)">
              <div class="preclose-row">
                <span class="row-label">推演评分</span>
                <span class="row-val">{{ signal.entry_score.toFixed(2) }} 分 ({{ signal.level }} / {{ signal.grade }})</span>
              </div>
              <div class="preclose-row">
                <span class="row-label">K线基准</span>
                <span class="row-val">{{ signal.warning_ts }}</span>
              </div>
            </template>

            <template v-else>
              <div class="preclose-row">
                <span class="row-label">来源候选</span>
                <span class="row-val">正式形态 #{{ signal.parent_event_id }}</span>
              </div>
              <div v-if="signal.next_open_price != null" class="preclose-row">
                <span class="row-label">次时段开盘</span>
                <span class="row-val">
                  {{ fmt(signal.next_open_price, 1) }}
                  <span v-if="signal.gap_pct != null" :style="{ color: trendColor(signal.gap_pct) }">
                    ({{ signal.gap_pct >= 0 ? '+' : '' }}{{ signal.gap_pct.toFixed(2) }}%)
                  </span>
                </span>
              </div>
              <div v-if="signal.mfe_r != null || signal.mae_r != null" class="preclose-row">
                <span class="row-label">开盘后波动</span>
                <span class="row-val">
                  有利 +{{ fmt(signal.mfe_r, 2) }}R / 不利 -{{ fmt(signal.mae_r, 2) }}R
                </span>
              </div>
            </template>
          </div>

          <div class="preclose-card-actions">
            <button class="view-chart-btn" @click="goToChart(signal.symbol)">
              查看 {{ signal.symbol }} K线图
            </button>
          </div>
        </div>
      </n-popover>
    </div>
    <EnergyEnvironmentPanel :observation="latestEnergy" :error="energyError" />
    <div class="group-bar">
      <n-tabs
        :value="groupsStore.selectedId == null ? 'all' : String(groupsStore.selectedId)"
        type="line"
        size="small"
        class="group-tabs"
        @update:value="onSelectGroup"
      >
        <template v-for="t in groupTabs" :key="t.kind === 'all' ? 'all' : t.g.id">
          <n-tab v-if="t.kind === 'all'" name="all">全部品种</n-tab>
          <n-tab v-else :name="String(t.g.id)">{{ t.g.name }}</n-tab>
        </template>
      </n-tabs>
      <div v-if="!isMobile" class="group-actions-desktop">
        <span class="group-hint">双击行打开K线图</span>
        <span class="group-divider" />
        <div class="group-btn-cluster">
          <ReorderToggle
            v-model="tableReorderEnabled"
            title="拖拽排序开关；开启后可拖动表格行排序"
          />
          <div class="order-seg" role="group" aria-label="排序模式">
            <button
              type="button"
              class="order-seg-btn"
              :class="{ 'is-active': activeOrderMode === 'custom' }"
              :disabled="sectorSorting"
              title="自由排序模式：独立记忆拖拽顺序，平铺展示"
              @click="switchOrderMode('custom')"
            >
              自由
            </button>
            <button
              type="button"
              class="order-seg-btn"
              :class="{ 'is-active': activeOrderMode === 'sector' }"
              :disabled="sectorSorting"
              title="板块排序模式：分块展示且左侧带色带，仍可自由拖拽并独立记忆顺序"
              @click="switchOrderMode('sector')"
            >
              板块
            </button>
          </div>
          <button
            v-if="activeOrderMode === 'sector'"
            type="button"
            class="order-reset-btn"
            :disabled="sectorSorting || rows.length < 2"
            title="重置为默认 7 板块顺序（不影响自由模式）"
            @click="resetSectorOrder"
          >
            <n-icon :component="RotateClockwise" :size="13" />
            <span>重置</span>
          </button>
        </div>
        <span class="group-divider" />
        <div class="group-btn-cluster">
          <n-button size="small" class="gb-btn gb-btn-primary" @click="openCreateGroup">
            <template #icon>
              <n-icon :component="FolderPlus" :size="14" />
            </template>
            新建分组
          </n-button>
          <n-button
            size="small"
            class="gb-btn"
            :disabled="!groupsStore.groups.length"
            @click="openManageGroup"
          >
            <template #icon>
              <n-icon :component="Settings" :size="14" />
            </template>
            管理分组
          </n-button>
        </div>
      </div>
      <div v-else class="group-actions-mobile">
        <ReorderToggle
          v-model="tableReorderEnabled"
          title="拖拽排序开关；开启后可拖动表格行排序"
        />
        <n-button
          size="tiny"
          quaternary
          circle
          :loading="sectorSorting"
          :disabled="rows.length < 2"
          :title="activeOrderMode === 'sector' ? '切回自由模式' : '切到板块模式'"
          class="mobile-grp-btn"
          :class="{ 'is-active-mode': activeOrderMode === 'sector' }"
          @click="switchOrderMode(activeOrderMode === 'sector' ? 'custom' : 'sector')"
        >
          <template #icon>
            <n-icon :component="List" size="16" />
          </template>
        </n-button>
        <n-button
          v-if="activeOrderMode === 'sector'"
          size="tiny"
          quaternary
          circle
          :loading="sectorSorting"
          title="重置为默认 7 板块顺序"
          class="mobile-grp-btn"
          @click="resetSectorOrder"
        >
          <template #icon>
            <n-icon :component="RotateClockwise" size="16" />
          </template>
        </n-button>
        <n-button
          size="tiny"
          quaternary
          circle
          title="自定义列展现顺序与显隐"
          class="mobile-grp-btn"
          @click="showMobileColumnModal = true"
        >
          <template #icon>
            <n-icon :component="LayoutColumns" size="16" />
          </template>
        </n-button>
        <n-button
          size="tiny"
          quaternary
          circle
          title="新建分组"
          class="mobile-grp-btn"
          @click="openCreateGroup"
        >
          <template #icon>
            <n-icon :component="FolderPlus" size="16" />
          </template>
        </n-button>
        <n-button
          size="tiny"
          quaternary
          circle
          title="管理分组"
          class="mobile-grp-btn"
          :disabled="!groupsStore.groups.length"
          @click="openManageGroup"
        >
          <template #icon>
            <n-icon :component="Settings" size="16" />
          </template>
        </n-button>
      </div>
    </div>
    <div
      ref="tableWrapEl"
      class="watch-table-wrap"
      :class="{ 'insert-at-end': listDragging && insertBeforeCode === null, 'reorder-enabled': tableReorderEnabled }"
    >
      <n-data-table
        class="watch-table"
        :columns="displayColumns"
        :data="tableRows"
        :loading="loading"
        :row-props="rowProps"
        :row-key="(r: TableRow) => isSectorHeader(r) ? r.key : r.symbol.code"
        :scroll-x="isMobile ? mobileTableScrollX : undefined"
        size="small"
        :bordered="false"
        flex-height
      />
    </div>

    <n-modal
      :show="groupModal === 'create'"
      preset="card"
      title="新建分组"
      style="width: 360px"
      @update:show="(v: boolean) => { if (!v) groupModal = null }"
    >
      <n-input
        v-model:value="newGroupName"
        placeholder="分组名称，如：黑色系"
        @keyup.enter="doCreateGroup"
      />
      <template #footer>
        <n-space justify="end">
          <n-button size="small" @click="groupModal = null">取消</n-button>
          <n-button
            size="small"
            type="primary"
            :disabled="!newGroupName.trim()"
            @click="doCreateGroup"
          >
            创建
          </n-button>
        </n-space>
      </template>
    </n-modal>

    <n-modal
      :show="groupModal === 'manage'"
      preset="card"
      title="管理分组"
      style="width: 480px"
      @update:show="(v: boolean) => { if (!v) groupModal = null }"
    >
      <div class="group-manage-wrap">
        <div class="group-manage-hint">
          <n-icon :component="GripVertical" />
          <n-text depth="3" style="font-size: 12px">
            拖动手柄调整分组顺序；输入名称后回车或点击保存
          </n-text>
        </div>
        <div
          ref="groupListEl"
          class="group-manage-list"
          :class="{ 'insert-at-end': groupDragging && insertBeforeKey === null }"
        >
          <template v-for="t in groupTabs" :key="t.kind === 'all' ? 'all' : t.g.id">
            <div
              v-if="t.kind === 'all'"
              class="group-manage-row group-manage-row-default"
              :data-key="'all'"
              :class="{ 'insert-before': groupDragging && insertBeforeKey === 'all' }"
            >
              <span class="group-drag-handle" title="拖动「全部品种」调整顺序">
                <n-icon :component="GripVertical" />
              </span>
              <span class="group-avatar group-avatar-all">全</span>
              <span class="group-name-static">全部品种</span>
              <span class="group-default-badge">
                <n-icon :component="Lock" />
                默认分组
              </span>
            </div>
            <div
              v-else
              class="group-manage-row"
              :data-key="String(t.g.id)"
              :class="{ 'insert-before': groupDragging && insertBeforeKey === String(t.g.id) }"
            >
              <span class="group-drag-handle" :title="`拖动「${t.g.name}」调整顺序`">
                <n-icon :component="GripVertical" />
              </span>
              <span class="group-avatar" :style="{ background: groupColor(t.g) }">
                {{ t.g.name.charAt(0) }}
              </span>
              <n-input
                v-model:value="groupNameDrafts[t.g.id]"
                size="small"
                class="group-name-input"
                :placeholder="t.g.name"
                @keyup.enter="doRenameGroup(t.g)"
                @blur="doRenameGroup(t.g)"
              />
              <n-button
                size="small"
                text
                type="primary"
                class="group-save-btn"
                title="保存名称"
                @click="doRenameGroup(t.g)"
              >
                <template #icon>
                  <n-icon :component="DeviceFloppy" />
                </template>
              </n-button>
              <n-button
                size="small"
                text
                type="error"
                class="group-del-btn"
                title="删除分组"
                @click="doDeleteGroup(t.g)"
              >
                <template #icon>
                  <n-icon :component="Trash" />
                </template>
              </n-button>
            </div>
          </template>
        </div>
        <div v-if="!groupsStore.groups.length" class="group-manage-empty">
          <n-text depth="3">暂无分组，先在上方新建一个吧</n-text>
        </div>
      </div>
      <template #footer>
        <n-space justify="end">
          <n-button size="small" type="primary" ghost @click="groupModal = null">
            完成
          </n-button>
        </n-space>
      </template>
    </n-modal>

    <!-- 移动端自定义列展现顺序与显隐弹窗 -->
    <n-modal
      v-model:show="showMobileColumnModal"
      preset="card"
      title="自定义列展现顺序"
      size="small"
      style="width: calc(100vw - 32px); max-width: 360px; border-radius: 12px"
    >
      <div class="col-modal-wrap">
        <div class="col-modal-hint">
          <n-icon :component="GripVertical" :size="14" />
          <span>长按手柄拖拽或点击上下箭头调整列顺序</span>
        </div>
        <div ref="columnListEl" class="col-edit-list">
          <div
            v-for="(key, index) in mobileColumnOrder"
            :key="key"
            class="col-edit-item"
            :class="{ 'is-hidden-item': mobileColumnVisible[key] === false }"
          >
            <div class="col-drag-handle" title="按住拖拽排序">
              <n-icon :component="GripVertical" :size="18" />
            </div>
            <div class="col-item-info">
              <div class="col-item-title-row">
                <span class="col-item-title">{{ MOBILE_COLUMN_META[key].title }}</span>
                <span v-if="key === 'singleBar'" class="col-item-badge">单K</span>
                <span v-if="mobileColumnVisible[key] === false" class="col-item-hidden-badge">已隐藏</span>
              </div>
              <span class="col-item-desc">{{ MOBILE_COLUMN_META[key].desc }}</span>
            </div>
            <div class="col-item-actions">
              <button
                type="button"
                class="col-btn-arrow"
                :disabled="index === 0"
                title="上移"
                @click.stop="moveMobileColumn(index, 'up')"
              >
                <n-icon :component="ArrowUp" :size="15" />
              </button>
              <button
                type="button"
                class="col-btn-arrow"
                :disabled="index === mobileColumnOrder.length - 1"
                title="下移"
                @click.stop="moveMobileColumn(index, 'down')"
              >
                <n-icon :component="ArrowDown" :size="15" />
              </button>
              <button
                type="button"
                class="col-btn-vis"
                :class="{ 'is-hidden': mobileColumnVisible[key] === false }"
                :title="mobileColumnVisible[key] === false ? '点击显示' : '点击隐藏'"
                @click.stop="toggleMobileColumnVisible(key)"
              >
                <n-icon :component="mobileColumnVisible[key] === false ? EyeOff : Eye" :size="16" />
              </button>
            </div>
          </div>
        </div>
      </div>
      <template #footer>
        <div class="col-modal-footer">
          <n-button size="small" quaternary @click="resetMobileColumns">
            <template #icon>
              <n-icon :component="RotateClockwise" />
            </template>
            恢复默认
          </n-button>
          <n-button size="small" type="primary" @click="showMobileColumnModal = false">
            完成
          </n-button>
        </div>
      </template>
    </n-modal>
  </div>
</template>

<style scoped>
.preclose-strip {
  display: flex;
  align-items: center;
  gap: 8px;
  min-height: 34px;
  padding: 0 12px;
  margin-bottom: 8px;
  border: 1px solid rgba(22, 119, 255, 0.14);
  border-radius: 8px;
  background: linear-gradient(90deg, rgba(22, 119, 255, 0.06), rgba(15, 157, 88, 0.04));
  overflow-x: auto;
  white-space: nowrap;
  scrollbar-width: none;
}
.preclose-strip::-webkit-scrollbar {
  display: none;
}
.preclose-strip-title {
  color: #1677ff;
  font-size: 12px;
  font-weight: 650;
  white-space: nowrap;
}
.preclose-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 8px;
  border-radius: 999px;
  color: #475569;
  background: rgba(148, 163, 184, 0.12);
  font-size: 12px;
  white-space: nowrap;
  cursor: pointer;
  user-select: none;
  transition: all 0.15s ease;
}
.preclose-chip:hover {
  filter: brightness(0.96);
  transform: translateY(-1px);
  box-shadow: 0 2px 4px rgba(0, 0, 0, 0.08);
}
.preclose-chip:active {
  transform: translateY(0);
}
.preclose-chip-time {
  font-size: 11px;
  font-weight: 600;
  padding: 0 4px;
  border-radius: 3px;
  background: rgba(0, 0, 0, 0.06);
  font-family: monospace;
}
.preclose-chip.is-precheck { color: #b45309; background: rgba(245, 158, 11, 0.13); }
.preclose-chip.is-provisional { color: #b45309; background: rgba(245, 158, 11, 0.13); }
.preclose-chip.is-confirmed { color: #1677ff; background: rgba(22, 119, 255, 0.12); }
.preclose-chip.is-observed { color: #0f9d58; background: rgba(15, 157, 88, 0.12); }

.preclose-detail-card {
  display: flex;
  flex-direction: column;
  gap: 7px;
  font-size: 12px;
  color: #334155;
  min-width: 240px;
}
.preclose-card-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 6px;
  border-bottom: 1px solid rgba(226, 232, 240, 0.8);
}
.preclose-card-title {
  display: flex;
  align-items: center;
  gap: 6px;
}
.preclose-card-title .symbol-name {
  font-weight: 700;
  font-size: 13px;
  color: #0f172a;
}
.preclose-card-title .dir-tag {
  font-size: 11px;
  font-weight: 600;
  padding: 1px 5px;
  border-radius: 4px;
}
.preclose-card-title .dir-tag.up {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
}
.preclose-card-title .dir-tag.down {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.1);
}
.preclose-card-title .type-tag {
  font-size: 10px;
  color: #64748b;
  background: #f1f5f9;
  padding: 1px 4px;
  border-radius: 3px;
}
.state-badge {
  font-size: 11px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
  white-space: nowrap;
}
.preclose-card-rows {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.preclose-row {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.preclose-row.highlight-row {
  background: rgba(22, 119, 255, 0.05);
  padding: 3px 6px;
  border-radius: 4px;
  margin: 1px -6px;
}
.row-label {
  color: #64748b;
  flex-shrink: 0;
}
.row-val {
  color: #1e293b;
  font-weight: 500;
  text-align: right;
  word-break: break-all;
}
.time-val {
  color: #1677ff;
  font-weight: 600;
  font-family: monospace;
}
.price-val {
  font-family: monospace;
  font-weight: 600;
}
.preclose-card-actions {
  margin-top: 4px;
  padding-top: 6px;
  border-top: 1px solid rgba(226, 232, 240, 0.8);
}
.view-chart-btn {
  width: 100%;
  padding: 5px 0;
  background: #1677ff;
  color: #ffffff;
  border: none;
  border-radius: 4px;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: background 0.15s ease;
}
.view-chart-btn:hover {
  background: #0958d9;
}
.page {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
  min-height: 0;
}

.group-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 5px 12px;
  border: 1px solid #eef1f5;
  border-radius: 10px;
  background: #fbfcfe;
}
.group-tabs {
  flex: 1;
  min-width: 0;
  --n-tab-text-color: #475569;
  --n-tab-text-color-hover: #0f172a;
  --n-tab-text-color-active: #1677ff;
  --n-bar-color: #1677ff;
  --n-tab-border-color: transparent;
  --n-tab-font-weight-active: 600;
}
.group-actions-desktop {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-shrink: 0;
}
.group-btn-cluster {
  display: flex;
  align-items: center;
  gap: 6px;
}
.group-hint {
  font-size: 11.5px;
  color: #94a3b8;
  white-space: nowrap;
}
.group-divider {
  width: 1px;
  height: 16px;
  background: #e2e8f0;
  flex-shrink: 0;
}
.order-seg {
  display: inline-flex;
  align-items: center;
  height: 28px;
  padding: 2px;
  border: 1px solid #e2e8f0;
  border-radius: 7px;
  background: #f1f5f9;
  flex-shrink: 0;
}
.order-seg-btn {
  height: 22px;
  padding: 0 10px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: #64748b;
  font-size: 12px;
  font-weight: 500;
  line-height: 1;
  cursor: pointer;
  white-space: nowrap;
  transition: background 0.15s, color 0.15s, box-shadow 0.15s;
}
.order-seg-btn:hover:not(:disabled):not(.is-active) {
  color: #0f172a;
}
.order-seg-btn.is-active {
  background: #fff;
  color: #1677ff;
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}
.order-seg-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.order-reset-btn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 28px;
  padding: 0 8px;
  border: 1px solid #e2e8f0;
  border-radius: 6px;
  background: #fff;
  color: #64748b;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.15s;
}
.order-reset-btn:hover:not(:disabled) {
  color: #1677ff;
  border-color: #93c5fd;
  background: #f0f7ff;
}
.order-reset-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}
.mobile-grp-btn.is-active-mode {
  color: #1677ff !important;
  background: rgba(22, 119, 255, 0.1) !important;
}
.group-bar :deep(.gb-btn) {
  height: 28px;
  padding: 0 10px;
  border-radius: 6px;
  font-size: 12px;
  font-weight: 500;
  color: #334155;
  background: #fff;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.03);
}
.group-bar :deep(.gb-btn .n-button__border),
.group-bar :deep(.gb-btn .n-button__state-border) {
  border-color: #e2e8f0 !important;
}
.group-bar :deep(.gb-btn:hover:not(.n-button--disabled)) {
  color: #0f172a;
  background: #f8fafc;
}
.group-bar :deep(.gb-btn:hover:not(.n-button--disabled) .n-button__state-border) {
  border-color: #cbd5e1 !important;
}
.group-bar :deep(.gb-btn:focus-visible .n-button__state-border) {
  border-color: #93c5fd !important;
}
.group-bar :deep(.gb-btn-primary) {
  color: #1677ff;
  background: #f0f7ff;
}
.group-bar :deep(.gb-btn-primary .n-button__border),
.group-bar :deep(.gb-btn-primary .n-button__state-border) {
  border-color: rgba(22, 119, 255, 0.32) !important;
}
.group-bar :deep(.gb-btn-primary:hover:not(.n-button--disabled)) {
  color: #0958d9;
  background: #e0efff;
}
.group-bar :deep(.gb-btn-primary:hover:not(.n-button--disabled) .n-button__state-border),
.group-bar :deep(.gb-btn-primary:focus-visible .n-button__state-border) {
  border-color: rgba(22, 119, 255, 0.65) !important;
}
.group-bar :deep(.gb-btn.n-button--disabled) {
  opacity: 0.45;
  box-shadow: none;
}
.group-manage-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.group-manage-hint {
  display: flex;
  align-items: center;
  gap: 6px;
  color: #94a3b8;
}
.group-manage-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 360px;
  overflow-y: auto;
  padding: 2px;
}
.group-manage-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  border: 1px solid #eef1f5;
  border-radius: 8px;
  background: #fff;
  user-select: none;
  transition:
    background 0.15s,
    border-color 0.15s,
    box-shadow 0.15s;
}
.group-manage-row:hover {
  background: #f8fafc;
  border-color: #dbe4ee;
}
.group-manage-row :deep(.n-input) {
  user-select: text;
}
.group-drag-handle {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 4px;
  border-radius: 6px;
  color: #94a3b8;
  cursor: grab;
}
.group-drag-handle:hover {
  color: #1677ff;
  background: #eaf2ff;
}
.group-drag-handle:active {
  cursor: grabbing;
}
.group-avatar {
  flex: none;
  width: 28px;
  height: 28px;
  border-radius: 8px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 13px;
  font-weight: 700;
  color: #fff;
}
.group-avatar-all {
  background: linear-gradient(135deg, #1677ff, #69b1ff);
}
.group-name-input {
  flex: 1;
  min-width: 0;
}
.group-name-static {
  flex: 1;
  min-width: 0;
  font-size: 14px;
  font-weight: 600;
  color: #1f2329;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.group-default-badge {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 12px;
  font-weight: 600;
  line-height: 1;
  padding: 4px 8px;
  border-radius: 999px;
  color: #64748b;
  background: #f1f5f9;
}
.group-manage-row-default {
  background: #f8faff;
  border-color: #dbe9ff;
}
.group-save-btn,
.group-del-btn {
  flex: none;
}
.group-manage-empty {
  display: flex;
  justify-content: center;
  padding: 18px 0;
}
/* 拖拽插入线：提示将要插入到该行之前（或列表末尾） */
.group-manage-row.insert-before {
  box-shadow: inset 0 2px 0 #1677ff;
}
.group-manage-list.insert-at-end::after {
  content: '';
  display: block;
  height: 2px;
  margin: 0 8px;
  border-radius: 1px;
  background: #1677ff;
}
.group-row-ghost {
  opacity: 0.45;
  background: #eaf2ff;
}
.group-row-chosen {
  background: #dbe9ff;
}
.watch-table-wrap:not(.reorder-enabled) :deep(tr[data-code]) {
  cursor: pointer !important;
}
.watch-table-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  position: relative;
}
.watch-table {
  flex: 1;
  min-height: 0;
  /* 只保留极淡的横向分隔线，去掉列间竖线 */
  --n-border-color: #eef1f5;
  --n-th-text-color: #475569;
  --n-td-text-color: #334155;
  --n-td-color-hover: #f7f9fc;
}
.watch-table :deep(.n-data-table-th) {
  background: #fafbfc;
  font-size: 13px;
  font-weight: 600;
  letter-spacing: 0.3px;
}
.watch-table :deep(.n-data-table-td) {
  font-size: 14px;
}
/* 表格行拖拽：与K线页左侧列表一致的视觉反馈 */
.watch-table :deep(tbody tr) {
  user-select: none;
}
/* 板块标题行 + 整块连续无缝左侧色带：用 ::before bottom:-1px 覆盖 td 横线，彻底消除断点 */
.watch-table :deep(tbody tr.sector-header-row td) {
  padding: 5px 12px 5px 16px;
  background: #f4f6fa !important;
  border-top: 10px solid #eef2f6;
  border-bottom: 1px solid #e2e8f0;
  user-select: none;
  cursor: default;
}
.watch-table :deep(tbody tr.sector-header-row.is-first-sector td) {
  border-top: none;
}
.watch-table :deep(tbody tr.sector-header-row td:first-child),
.watch-table :deep(tbody tr.in-sector-mode td:first-child) {
  position: relative;
  padding-left: 16px;
}
.watch-table :deep(tbody tr.sector-header-row td:first-child::before),
.watch-table :deep(tbody tr.in-sector-mode td:first-child::before) {
  content: '';
  position: absolute;
  left: 0;
  top: 0;
  bottom: -1px;
  width: 4px;
  background: var(--sector-color, transparent);
  pointer-events: none;
  z-index: 2;
}
.watch-table :deep(tbody tr.sector-block-end td:first-child::before),
.watch-table :deep(tbody tr:last-child td:first-child::before) {
  bottom: 0;
}
.watch-table :deep(tbody tr.sector-block-end td) {
  border-bottom-color: #dbe3ed;
}
.watch-table :deep(.sector-header-cell) {
  display: flex;
  align-items: center;
  gap: 6px;
  line-height: 1.3;
}
.watch-table :deep(.sector-header-dot) {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
}
.watch-table :deep(.sector-header-title) {
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.2px;
}
.watch-table :deep(.sector-header-count) {
  font-size: 11px;
  color: #64748b;
  background: #e8edf4;
  padding: 0 5px;
  border-radius: 999px;
  font-weight: 500;
}
.watch-table :deep(tbody tr.sl-table-ghost td) {
  opacity: 0.45;
  background: #eaf2ff;
}
.watch-table :deep(tbody tr.sl-table-chosen td) {
  background: #dbe9ff;
}
/* 拖拽插入线：提示将要插入到该行之前（或表格末尾） */
.watch-table :deep(tbody tr.insert-before td) {
  box-shadow: inset 0 2px 0 #1677ff;
}
.watch-table-wrap.insert-at-end :deep(.watch-table tbody tr:last-child td) {
  box-shadow: inset 0 -2px 0 #1677ff;
}

.group-actions-mobile {
  display: flex;
  align-items: center;
  gap: 3px;
  flex-shrink: 0;
}
.group-actions-mobile :deep(.reorder-toggle) {
  padding: 2px 4px;
  gap: 3px;
}
.group-actions-mobile :deep(.reorder-toggle .n-switch) {
  --n-rail-height: 16px;
  --n-rail-width: 28px;
  --n-button-width: 12px;
  --n-button-height: 12px;
}
.mobile-grp-btn {
  color: #64748b;
}
.mobile-grp-btn:hover {
  color: #1677ff;
  background: rgba(22, 119, 255, 0.08);
}

.is-mobile-layout {
  gap: 6px;
}
.is-mobile-layout .preclose-strip {
  min-height: 28px;
  padding: 0 8px;
  margin-bottom: 0;
  gap: 6px;
}
.is-mobile-layout .group-bar {
  padding: 3px 6px;
  gap: 6px;
}
.is-mobile-layout .watch-table :deep(.n-data-table-td),
.is-mobile-layout .watch-table :deep(.n-data-table-th) {
  padding-left: 4px;
  padding-right: 4px;
  padding-top: 7px;
  padding-bottom: 7px;
}
.is-mobile-layout .watch-table :deep(.n-data-table-th:first-child),
.is-mobile-layout .watch-table :deep(.n-data-table-td:first-child) {
  padding-left: 6px;
}
.is-mobile-layout .watch-table :deep(tbody tr.sector-header-row td:first-child),
.is-mobile-layout .watch-table :deep(tbody tr.in-sector-mode td:first-child) {
  padding-left: 10px;
}
.is-mobile-layout .watch-table :deep(.n-data-table-th:last-child),
.is-mobile-layout .watch-table :deep(.n-data-table-td:last-child) {
  padding-right: 8px;
}

/* 自定义列与顺序弹窗样式 */
.col-modal-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.col-modal-hint {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: #64748b;
  background: #f8fafc;
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px solid #f1f5f9;
}
.col-edit-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 52vh;
  overflow-y: auto;
  padding: 2px 0;
}
.col-edit-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  transition: all 0.15s ease;
  user-select: none;
}
.col-edit-item.is-hidden-item {
  background: #f8fafc;
  opacity: 0.6;
  border-style: dashed;
}
.col-drag-handle {
  display: flex;
  align-items: center;
  justify-content: center;
  color: #94a3b8;
  cursor: grab;
  padding: 2px;
  touch-action: none;
}
.col-drag-handle:active {
  cursor: grabbing;
}
.col-item-info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.col-item-title-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.col-item-title {
  font-size: 13px;
  font-weight: 600;
  color: #1e293b;
}
.col-item-badge {
  font-size: 10px;
  color: #d97706;
  background: rgba(245, 158, 11, 0.12);
  padding: 0 4px;
  border-radius: 3px;
}
.col-item-hidden-badge {
  font-size: 10px;
  color: #94a3b8;
  background: #f1f5f9;
  padding: 0 4px;
  border-radius: 3px;
}
.col-item-desc {
  font-size: 11px;
  color: #64748b;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.col-item-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}
.col-btn-arrow,
.col-btn-vis {
  background: #f1f5f9;
  border: none;
  width: 28px;
  height: 28px;
  border-radius: 6px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: #475569;
  cursor: pointer;
  transition: all 0.15s ease;
  padding: 0;
}
.col-btn-arrow:disabled {
  opacity: 0.25;
  cursor: not-allowed;
}
.col-btn-arrow:not(:disabled):active,
.col-btn-vis:active {
  background: #e2e8f0;
}
.col-btn-vis.is-hidden {
  color: #94a3b8;
  background: #f8fafc;
}
.col-item-ghost {
  opacity: 0.5;
  background: #e0f2fe !important;
  border-color: #0284c7 !important;
}
.col-modal-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  width: 100%;
}
</style>

<!--
  表格单元格（形态胶囊、状态胶囊等）由 naive 表格在运行时渲染，
  作用域样式（scoped）无法匹配这些动态节点，因此这里用全局样式，
  并以 .watch-table 限定作用范围避免影响其他页面。
-->
<style>
.watch-table .cell-code {
  color: #64748b;
  font-variant-numeric: tabular-nums;
  letter-spacing: 0.4px;
}
.watch-table .cell-name {
  color: #1f2329;
  font-weight: 500;
}
.watch-table .cell-price {
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.watch-table .cell-pct {
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
.watch-table .cell-pts {
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
.watch-table .cell-num {
  color: #334155;
  font-variant-numeric: tabular-nums;
}
.watch-table .cell-score-wrap {
  display: inline-flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}
.watch-table .cell-score-main {
  color: #5b4cf0;
  font-weight: 700;
  font-size: 13.5px;
  letter-spacing: 0.1px;
}
.watch-table .cell-score-v3 {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
  background: #f1f5f9;
  line-height: 1.4;
}
.watch-table .cell-score-v3-lbl {
  font-weight: 500;
  opacity: 0.72;
}
.watch-table .cell-score-v3.v3-mid-favorable {
  color: #7c3aed;
  background: #f3e8ff;
}
.watch-table .cell-empty {
  color: #c2c9d4;
}
.watch-table .pattern-pills {
  display: flex;
  align-items: center;
  gap: 4px;
  overflow: hidden;
}
.watch-table .pill {
  flex: none;
  display: inline-flex;
  align-items: center;
  font-size: 12px;
  font-weight: 600;
  line-height: 1;
  padding: 4px 8px;
  border-radius: 999px;
  white-space: nowrap;
}
.watch-table .pill-dir.is-up {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
}
.watch-table .pill-dir.is-down {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.1);
}
.watch-table .pill-grade {
  color: #7c5cff;
  background: rgba(124, 92, 255, 0.1);
}
.watch-table .state-pill {
  --tb-font: 13px;
  --tb-font-weight: 600;
  --tb-gap: 5px;
  --tb-pad-y: 4px;
  --tb-pad-x: 10px;
  --tb-dot: 6px;
  --tb-opacity: 1;
  display: inline-flex;
  align-items: center;
  gap: var(--tb-gap);
  font-size: var(--tb-font);
  font-weight: var(--tb-font-weight);
  line-height: 1;
  padding: var(--tb-pad-y) var(--tb-pad-x);
  border-radius: 999px;
  white-space: nowrap;
  opacity: var(--tb-opacity);
}
.watch-table .state-dot {
  width: var(--tb-dot);
  height: var(--tb-dot);
  border-radius: 50%;
  background: currentColor;
  flex: none;
}
.watch-table .state-pill.is-pending {
  color: #1677ff;
  background: rgba(22, 119, 255, 0.12);
}
.watch-table .state-pill.is-triggered {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.12);
}
.watch-table .state-pill.is-stale {
  color: #b45309;
  background: rgba(249, 168, 37, 0.16);
}
.watch-table .state-pill.is-expired {
  color: #64748b;
  background: rgba(148, 163, 184, 0.14);
}
.watch-table .state-pill.is-error {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
}
.watch-table .state-pill.is-muted {
  color: #64748b;
  background: rgba(148, 163, 184, 0.1);
}
.watch-table .state-pill.is-score-0 {
  --tb-font: 6.5px;
  --tb-font-weight: 500;
  --tb-gap: 2.5px;
  --tb-pad-y: 2px;
  --tb-pad-x: 5px;
  --tb-dot: 3px;
  --tb-opacity: 0.5;
}
.watch-table .state-pill.is-score-1 {
  --tb-font: 7.8px;
  --tb-font-weight: 550;
  --tb-gap: 3px;
  --tb-pad-y: 2.4px;
  --tb-pad-x: 6px;
  --tb-dot: 3.6px;
  --tb-opacity: 0.6;
}
.watch-table .state-pill.is-score-2 {
  --tb-font: 9.1px;
  --tb-font-weight: 600;
  --tb-gap: 3.5px;
  --tb-pad-y: 2.8px;
  --tb-pad-x: 7px;
  --tb-dot: 4.2px;
  --tb-opacity: 0.7;
}
.watch-table .state-pill.is-score-3 {
  --tb-font: 10.4px;
  --tb-font-weight: 650;
  --tb-gap: 4px;
  --tb-pad-y: 3.2px;
  --tb-pad-x: 8px;
  --tb-dot: 4.8px;
  --tb-opacity: 0.8;
}
.watch-table .state-pill.is-score-4 {
  --tb-font: 11.7px;
  --tb-font-weight: 700;
  --tb-gap: 4.5px;
  --tb-pad-y: 3.6px;
  --tb-pad-x: 9px;
  --tb-dot: 5.4px;
  --tb-opacity: 0.9;
}
.watch-table .state-pill.is-score-5 {
  --tb-font: 13px;
  --tb-font-weight: 600;
  --tb-gap: 5px;
  --tb-pad-y: 4px;
  --tb-pad-x: 10px;
  --tb-dot: 6px;
  --tb-opacity: 1;
}

/* 关注品种高亮：温润的琥珀金底色 */
.watch-table tr.row-followed td {
  background-color: rgba(245, 158, 11, 0.08) !important;
}
.watch-table tr.row-followed:hover td {
  background-color: rgba(245, 158, 11, 0.16) !important;
}
.cell-code-wrap {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.cell-star-icon {
  width: 14px;
  height: 14px;
  color: #f59e0b;
  fill: #f59e0b;
  flex-shrink: 0;
}

/* 行情跳动时的行闪烁：上涨红、下跌绿，透明背景淡入淡出 */
.watch-table tr.row-flash-up td {
  animation: row-flash-up 0.9s ease-out;
}
.watch-table tr.row-flash-down td {
  animation: row-flash-down 0.9s ease-out;
}
@keyframes row-flash-up {
  0% {
    background-color: rgba(224, 49, 49, 0.16);
  }
  100% {
    background-color: transparent;
  }
}
@keyframes row-flash-down {
  0% {
    background-color: rgba(15, 157, 88, 0.16);
  }
  100% {
    background-color: transparent;
  }
}

/* 移动端表格紧凑布局样式 */
.watch-table .mobile-sym-cell {
  display: flex;
  flex-direction: column;
  gap: 2px;
  justify-content: center;
}
.watch-table .mobile-sym-name-row {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  max-width: 100%;
}
.watch-table .mobile-star {
  width: 12px;
  height: 12px;
}
.watch-table .mobile-sym-name {
  font-weight: 600;
  font-size: 13px;
  color: #1e293b;
  line-height: 1.2;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.watch-table .mobile-sym-code {
  font-size: 11px;
  color: #94a3b8;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  line-height: 1;
}
.watch-table .mobile-price {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-weight: 700;
  font-size: 13px;
}
.watch-table .mobile-pill-pct {
  display: inline-block;
  padding: 3px 6px;
  border-radius: 4px;
  font-size: 11.5px;
  font-weight: 650;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  line-height: 1.1;
  text-align: center;
}
.watch-table .mobile-pill-pct.is-up {
  color: #e03131;
  background-color: rgba(224, 49, 49, 0.1);
}
.watch-table .mobile-pill-pct.is-down {
  color: #0f9d58;
  background-color: rgba(15, 157, 88, 0.1);
}
.watch-table .mobile-sig-pill {
  display: inline-block;
  padding: 2px 5px;
  border-radius: 4px;
  font-size: 10.5px;
  font-weight: 600;
  white-space: nowrap;
}
.watch-table .mobile-sig-pill.is-up {
  color: #c92a2a;
  background-color: rgba(224, 49, 49, 0.08);
  border: 1px solid rgba(224, 49, 49, 0.2);
}
.watch-table .mobile-sig-pill.is-down {
  color: #0b723e;
  background-color: rgba(15, 157, 88, 0.08);
  border: 1px solid rgba(15, 157, 88, 0.2);
}

/* 移动端状态胶囊 */
.watch-table .mobile-state-pill {
  display: inline-block;
  padding: 1px 5px;
  border-radius: 4px;
  font-size: 10.5px;
  font-weight: 500;
  white-space: nowrap;
}
.watch-table .mobile-state-pill.is-pending {
  color: #1677ff;
  background: rgba(22, 119, 255, 0.1);
  border: 1px solid rgba(22, 119, 255, 0.2);
}
.watch-table .mobile-state-pill.is-triggered {
  color: #059669;
  background: rgba(16, 185, 129, 0.1);
  border: 1px solid rgba(16, 185, 129, 0.2);
}
.watch-table .mobile-state-pill.is-stale {
  color: #d97706;
  background: rgba(245, 158, 11, 0.1);
  border: 1px solid rgba(245, 158, 11, 0.2);
}
.watch-table .mobile-state-pill.is-expired {
  color: #64748b;
  background: rgba(148, 163, 184, 0.1);
  border: 1px solid rgba(148, 163, 184, 0.2);
}
.watch-table .mobile-state-pill.is-muted {
  color: #94a3b8;
  background: rgba(148, 163, 184, 0.08);
  border: 1px solid rgba(148, 163, 184, 0.15);
}

/* 移动端单K / 十字星标签 */
.watch-table .mobile-singlebar-badge {
  font-size: 10.5px;
  font-weight: 500;
  display: inline-block;
}
</style>


