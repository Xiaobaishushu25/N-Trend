<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch, type Ref } from 'vue'
import { onBeforeRouteLeave, useRoute, useRouter } from 'vue-router'
import { isTauri } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import draggable from 'vuedraggable'
import {
  NButton,
  NCheckbox,
  NEmpty,
  NIcon,
  NPopover,
  NScrollbar,
} from 'naive-ui'
import { Adjustments, ArrowLeft, ChevronDown, ChevronLeft, ChevronRight, ChevronsRight, Eye, EyeOff, GridDots, Heart, Help, InfoCircle, List, Maximize, Pencil, Plus, Settings, Star, X } from '@vicons/tabler'
import KLineChart from '../components/KLineChart.vue'
import IntradayChart from '../components/IntradayChart.vue'
import ReorderToggle from '../components/ReorderToggle.vue'
import { api, onDataSourceFailover, onDataUpdated, onEntryTrigger, onKlineClosed, onKlineHistory, onKlinePartial, onQuotesUpdated, onScanCompleted } from '../services/api'
import { useIntradayStore } from '../stores/intraday'
import OverflowText from '../components/OverflowText.vue'
import SignalNotes from '../components/SignalNotes.vue'
import SignalQuality from '../components/SignalQuality.vue'
import SignalQualityControls from '../components/SignalQualityControls.vue'
import ReviewFilters from '../components/ReviewFilters.vue'
import ReviewScoreDetail from '../components/ReviewScoreDetail.vue'
import { defaultReviewFilters, reviewScore } from '../utils/reviewFilters'
import { compareQuality } from '../utils/signalQuality'
import { useSignalQualityStore } from '../stores/signalQuality'
import { useGroupsStore } from '../stores/groups'
import { useSymbolsStore } from '../stores/symbols'
import { useKlinesStore } from '../stores/klines'
import { useScansStore } from '../stores/scans'
import { singleBarBadgeStyle, singleBarTitle } from '../utils/singleBar'
import { useReviewModelsStore } from '../stores/reviewModels'
import { useSettingsStore } from '../stores/settings'
import { useManualLevelsStore } from '../stores/manualLevels'
import { useAppStore } from '../stores/app'
import { fmtR } from '../utils/format'
import { confirmAction } from '../utils/confirm'
import { notify } from '../utils/notify'
import { manualLevelEventLabel, manualLevelPhaseLabel, manualLevelRoleLabel } from '../utils/manualLevel'
import { openSymbolContextMenu } from '../utils/symbolMenu'
import { usePlatform } from '../utils/platform'
import { reportPerformance } from '../utils/performanceLog'
import type {
  GroupRow,
  KlineRow,
  ManualLevelAlert,
  ManualLevelDto,
  MarketSnapshot,
  OutcomeDetail,
  PatternEvent,
  PatternDto,
  ReviewExitOverlay,
  ReviewSignalDetail,
  SymbolRow,
  Timeframe,
  TrendPointDto,
  ManualLevelInput,
} from '../types'

const route = useRoute()
const router = useRouter()
const appStore = useAppStore()
const symbolsStore = useSymbolsStore()
const klinesStore = useKlinesStore()
const scansStore = useScansStore()
const groupsStore = useGroupsStore()
const manualLevelsStore = useManualLevelsStore()

const qualityDisplay = useSignalQualityStore()
const qualitySort = ref(false)
const displayedReviewRows = computed(() => reviewRows.value)
const reviewFiltersOpen = ref(false)
const chartReviewFilters = computed(() => ({ ...defaultReviewFilters(), ...reviewListFilters.value }))
const chartReviewSymbolOptions = computed(() => symbolsStore.symbols.map(s => ({ label: `${s.name || s.code} · ${s.code}`, value: s.code })))
const VueDraggable = draggable

const symbol = computed(() => String(route.params.symbol || ''))
const recentZoneProduct = computed(() => /^(?:CZCE\.|DCE\.)?(CF|EG)\d*$/i.exec(symbol.value)?.[1]?.toUpperCase())
const getSingleBar = (code: string) => scansStore.singleBars.get(code) ?? null
const chartSingleBars = computed(() => { const sb = scansStore.singleBars.get(symbol.value); return sb ? [sb] : [] })
const allTimeframes: Timeframe[] = ['5m', '15m', '30m', '60m', '120m', '240m', '1d']
const routeTimeframe = String(route.query.tf || '') as Timeframe
const timeframe = ref<Timeframe>(allTimeframes.includes(routeTimeframe) ? routeTimeframe : '15m')
const intradayStore = useIntradayStore()
const isIntradayMode = ref(false)
const settingsStore = useSettingsStore()
/** 图表加载的历史K线根数：至少保留现有 1200 根窗口，展示根数调大时同步扩容 */
const chartLoadLimit = computed(() => {
  const ui = settingsStore.settings?.ui as any
  const defBars = Number(ui?.chart_display_bars ?? ui?.chartDisplayBars) || 140
  const fsBars = Number(ui?.mobile_chart_fullscreen_bars ?? ui?.mobileChartFullscreenBars) || 180
  return Math.max(1200, defBars * 2, fsBars * 2)
})
/** 按配置勾选过滤后显示的周期；全部未勾选时回退为全部 */
const visibleTimeframes = computed<Timeframe[]>(() => {
  const enabled = settingsStore.settings.ui.timeframes
  const list = allTimeframes.filter((t) => enabled.includes(t))
  return list.length ? list : allTimeframes
})

/** 弹层勾选周期：立即生效并落盘，至少保留一个 */
function toggleTimeframe(t: Timeframe, checked: boolean) {
  const cur = settingsStore.settings.ui.timeframes
  const next = checked
    ? [...new Set([...cur, t])]
    : cur.filter((x) => x !== t)
  if (!next.length) return
  settingsStore.settings.ui.timeframes = next
  api.setTimeframes(next).catch(() => {})
}

const currentSymbol = computed(() => symbolsStore.symbols.find((s) => s.code === symbol.value))
const manualLevelChartPreviews = ref<Record<number, ManualLevelInput>>({})
const editingManualLevelId = ref<number | null>(null)
const manualLevelDraft = ref<ManualLevelInput | null>(null)
/** 图表拖拽和右侧表单共用同一份显示数据，实现双向实时联动。 */
const manualLevels = computed(() => manualLevelsStore.forChart(symbol.value, timeframe.value).map((level) => {
  const chartPreview = manualLevelChartPreviews.value[level.id]
  const editPreview = editingManualLevelId.value === level.id ? manualLevelDraft.value : null
  const preview = editPreview ?? chartPreview
  if (!preview) return level
  const low = Number(preview.zone_low)
  const high = Number(preview.zone_high)
  return {
    ...level,
    ...preview,
    zone_low: Number.isFinite(low) ? low : level.zone_low,
    zone_high: Number.isFinite(high) ? high : level.zone_high,
  }
}))
const hiddenManualLevelIds = ref<Set<number>>(new Set())
const visibleManualLevels = computed(() => manualLevels.value.filter((level) => !hiddenManualLevelIds.value.has(level.id)))
const manualLevelDrawMode = ref(false)

/** 完整性自检/补全：当前品种 5m 缺口检测与一键修复 */
const integrityChecking = ref(false)
const integrityRepairing = ref(false)
const integrityReport = ref<any>(null)
const lastRepairResult = ref<any>(null)
const reviewModels = useReviewModelsStore()
const v2PwinByEvent = computed(() => {
  const result = new Map<number, number>()
  const rows = [...reviewModels.marketPredictions].sort((a, b) => {
    const aLogistic = a.model_id.startsWith('logistic-') ? 0 : 1
    const bLogistic = b.model_id.startsWith('logistic-') ? 0 : 1
    return aLogistic - bLogistic
  })
  for (const row of rows) {
    if (row.p_win != null && !result.has(row.event_id)) result.set(row.event_id, row.p_win)
  }
  return result
})
function pwinFor(eventId: number) {
  return v2PwinByEvent.value.get(eventId) ?? null
}
async function refreshV2Predictions() {
  try {
    await reviewModels.loadMarketPredictions()
  } catch {
    reviewModels.marketPredictions = []
  }
}
function integrityGapsOf(report: any): any[] {
  const gaps = report?.missing_gaps ?? report?.gaps ?? report?.missingGaps ?? []
  return Array.isArray(gaps) ? gaps : []
}

const integrityCheckSeq = ref(0)
const integrityCache = new Map<string, { revision: number; report: any }>()
let autoIntegritySymbol = ''
const integrityGaps = computed(() => integrityGapsOf(integrityReport.value))
const integrityHasGaps = computed(() => integrityGaps.value.length > 0)
const integrityUnexpectedCount = computed(() => integrityReport.value?.unexpected_bars?.length ?? 0)
const integrityCorruptedCount = computed(() => integrityReport.value?.corrupted_bars?.length ?? 0)
const integrityHasIssues = computed(() =>
  integrityReport.value != null &&
  (integrityHasGaps.value || integrityUnexpectedCount.value > 0 || integrityCorruptedCount.value > 0 || integrityReport.value.is_clean === false),
)
const integrityStatusText = computed(() => {
  if (!integrityReport.value) return ''
  if (integrityHasGaps.value) return `${integrityGaps.value.length}段缺口`
  if (integrityHasIssues.value) {
    const parts = []
    if (integrityUnexpectedCount.value) parts.push(`非法时段 ${integrityUnexpectedCount.value}`)
    if (integrityCorruptedCount.value) parts.push(`坏数据 ${integrityCorruptedCount.value}`)
    return parts.length ? `异常 · ${parts.join(' / ')}` : '有异常'
  }
  return '完整'
})

async function handleCheckIntegrity(showNotice = true) {
  if (!symbol.value) return
  const checkedSymbol = symbol.value
  const checkSeq = ++integrityCheckSeq.value
  integrityChecking.value = true
  integrityReport.value = null
  try {
    const cached = integrityCache.get(checkedSymbol)
    const knownRevision = klinesStore.symbol === checkedSymbol ? klinesStore.seriesRevision : null
    const r = !showNotice && cached && knownRevision === cached.revision
      ? cached.report : await api.checkSymbolIntegrity(checkedSymbol)
    if (typeof r?.history_revision === 'number') {
      integrityCache.set(checkedSymbol, { revision: r.history_revision, report: r })
    }
    if (checkSeq !== integrityCheckSeq.value || checkedSymbol !== symbol.value) return
    integrityReport.value = r
    const gaps = integrityGapsOf(r)
    const gapsLen = gaps.length
    const totalMissing = (r && (r.missing_count ?? r.missingCount ?? 0)) || gaps.reduce((a:number,g:any)=>a+(g.missing_count??g.missingCount??1),0)
    const unexpectedCount = r?.unexpected_bars?.length ?? 0
    const corruptedCount = r?.corrupted_bars?.length ?? 0
    if (showNotice && gapsLen === 0 && r?.is_clean === false) {
      const details = [
        unexpectedCount ? `非法时段 ${unexpectedCount} 条` : '',
        corruptedCount ? `坏数据 ${corruptedCount} 条` : '',
      ].filter(Boolean).join('，')
      notify.warning(`${checkedSymbol} 未发现时间缺口，但发现${details || '数据异常'}，请查看完整性状态`, { duration: 8000 } as any)
      console.log(`[完整性检测] ${checkedSymbol}`, r)
    } else if (showNotice && gapsLen === 0) {
      notify.success(checkedSymbol + " 5m 数据完整，无缺口")
    } else if (showNotice) {
      const fmtGap = (g:any) => {
        if (Array.isArray(g)) return g[0] + " ~ " + g[1]
        if (g && typeof g === "object" && "start_ts" in g) return `${g.start_ts} ~ ${g.end_ts} 缺${g.missing_count}根${g.recoverable_by_api ? "可恢复" : "不可恢复"}`
        if (g && typeof g === "object" && "startTs" in g) return `${(g as any).startTs} ~ ${(g as any).endTs} 缺${(g as any).missingCount}根`
        return String(g)
      }
      const preview = gaps.slice(0,3).map(fmtGap).join(" | ")
      const more = gapsLen > 3 ? ` 等${gapsLen}段` : ""
      notify.warning(checkedSymbol + ` 发现 ${gapsLen}段缺口(共${totalMissing}根): ${preview}${more}`, { duration: 8000 } as any)
      // 同时在控制台打印完整缺口明细
      console.log(`[完整性检测] ${checkedSymbol}`, r)
      gaps.forEach((g:any,i:number)=> console.log(`  缺口${i+1}:`, fmtGap(g)))
    }
  } catch (e) {
    if (checkSeq === integrityCheckSeq.value && showNotice) notify.error("检测失败: " + String(e))
  } finally {
    if (checkSeq === integrityCheckSeq.value) integrityChecking.value = false
  }
}

async function handleRepairIntegrity() {
  if (!symbol.value) return
  if (!integrityReport.value) {
    await handleCheckIntegrity(true)
    const gaps = integrityGapsOf(integrityReport.value)
    if (gaps.length === 0) return
  }
  const ok = await confirmAction({
    title: "补全缺口",
    content: "确定为 " + symbol.value + " 补全缺口吗？将使用天勤拉取缺失的 5m K线并重算 15m/60m 派生；天勤不可用时不会使用新浪写入本地库。",
    positiveText: "开始补全",
    negativeText: "取消",
    type: "info",
  })
  if (!ok) return
  integrityRepairing.value = true
  try {
    const res = await api.repairSymbolIntegrity(symbol.value)
    lastRepairResult.value = res
        const cnt = res ? (res.repaired_count ?? res.repairedCount ?? res.inserted ?? res.repaired ?? res.fixed ?? 0) : 0
    const initMissing = res ? (res.initial_missing ?? (res as any).initialMissing ?? 0) : 0
    const remainMissing = res ? (res.remaining_missing ?? (res as any).remainingMissing ?? 0) : 0
    const msg = res ? (res.message ?? "") : ""
    // 右下角通知写明：缺了哪些、补了哪些
    if (cnt > 0) {
      notify.success(`${symbol.value} 补全完成：${msg} | 初始缺${initMissing}根 → 补${cnt}根 → 剩余${remainMissing}根`, { duration: 8000 } as any)
    } else if (res && res.is_fully_repaired) {
      notify.success(`${symbol.value} ${msg}`, { duration: 6000 } as any)
    } else {
      notify.warning(`${symbol.value} 补全完成：${msg} | 初始缺${initMissing}根 补${cnt}根 剩余${remainMissing}根 (本次未新增，可能是接口未返回该区间)`, { duration: 9000 } as any)
    }
    console.log(`[补全结果] ${symbol.value}`, res)
    if (integrityReport.value) {
      console.log(`  补前缺口:`, integrityGapsOf(integrityReport.value).map((g:any)=> `${g.start_ts} ~ ${g.end_ts} 缺${g.missing_count}根`))
    }
    integrityReport.value = null
    await refreshChartHistory(res?.history_revision)
    await handleCheckIntegrity(false)
  } catch (e) {
    notify.error("补全失败: " + String(e))
  } finally {
    integrityRepairing.value = false
  }
}

/** 复盘跳转模式：从 /chart/:symbol?review=<eventId> 进入时重绘该事件形态与进出场点位 */
const reviewOverlay = ref<ReviewSignalDetail | null>(null)
/** 复盘模式下被点击隐藏绘制的信号ID */
const reviewHidden = ref<Set<number>>(new Set())
const reviewSignalId = computed(() => {
  const q = route.query.review
  return q ? Number(q) : null
})
const reviewMode = computed(() => reviewSignalId.value != null)
const reviewRows = ref<OutcomeDetail[]>([])
const reviewLoading = ref(false)
const reviewListKey = ref('')
const reviewTotal = ref(0)
const reviewOffset = ref(0)
const reviewPageSize = ref(80)
// 默认列表跟随当前品种；从复盘统计带来的筛选则允许跨品种切换。
const reviewListFilters = computed(() =>
  appStore.reviewJumpFilters ?? (symbol.value ? { symbol: symbol.value } : undefined),
)
const reviewListContextKey = computed(() => JSON.stringify(reviewListFilters.value ?? {}))
const reviewIndex = computed(() =>
  reviewSignalId.value == null
    ? -1
    : reviewRows.value.findIndex((r) => r.event_id === reviewSignalId.value),
)
const reviewExit = computed<ReviewExitOverlay | null>(() => {
  const o = reviewOverlay.value?.outcome
  if (!o || reviewHidden.value.has(reviewSignalId.value ?? -1)) return null
  return {
    price: o.exit_price,
    ts: o.exit_ts,
    outcome: o.outcome,
    r: o.r_multiple,
  }
})
const activeReviewRow = computed(() =>
  reviewRows.value.find((r) => r.event_id === reviewSignalId.value) ?? null,
)
/** 复盘模式自动定位点：优先触发K线，未触发时用预警K线 */
const reviewFocusTs = computed<string | null>(() => {
  const row = activeReviewRow.value
  if (row?.trigger_ts || row?.warning_ts) return row.trigger_ts || row.warning_ts
  const ev = reviewOverlay.value?.event
  return ev?.trigger_ts || ev?.warning_ts || null
})
const reviewFocusKey = computed<number | null>(() => reviewSignalId.value)

let reviewOverlaySeq = 0
async function loadReviewOverlay() {
  const id = reviewSignalId.value
  const seq = ++reviewOverlaySeq
  if (!id || !symbol.value) {
    reviewOverlay.value = null
    return
  }
  try {
    const detail = await api.getReviewSignal(id)
    if (seq !== reviewOverlaySeq) return
    reviewOverlay.value = detail ?? null
    // 形态基于 15m，复盘视图固定到 15m
    if (detail) timeframe.value = '15m'
  } catch {
    if (seq === reviewOverlaySeq) reviewOverlay.value = null
  }
}

let reviewListSeq = 0
/** 按实际筛选条件缓存列表；切换到列表外的信号时补入当前事件。 */
async function loadReviewList(force = false) {
  const id = reviewSignalId.value
  const seq = ++reviewListSeq
  if (id == null) {
    reviewRows.value = []
    reviewListKey.value = ''
    reviewLoading.value = false
    return
  }
  const key = reviewListContextKey.value
  const reuseRows = !force && reviewListKey.value === key
  // 即使命中缓存，也要作废上次补拉事件的请求。
  if (reuseRows && reviewRows.value.some((r) => r.event_id === id)) {
    reviewLoading.value = false
    return
  }
  const isCurrent = () => seq === reviewListSeq
    && id === reviewSignalId.value && key === reviewListContextKey.value
  reviewLoading.value = true
  if (!reuseRows) {
    reviewRows.value = []
    reviewListKey.value = ''
  }
  try {
    // 优先带上当前品种以走单品种极速路径（~100ms），避免无筛选时全量扫描50+品种SQLite（~8秒）
    let rows: OutcomeDetail[]
    if (reuseRows) rows = [...reviewRows.value]
    else if (reviewListFilters.value?.pageOffset != null) {
      const page = await api.getReviewPage(reviewListFilters.value.pageSize || 80, reviewListFilters.value.pageOffset, reviewListFilters.value)
      if (!isCurrent()) return
      rows = page.items
      reviewTotal.value = page.total
      reviewOffset.value = page.offset
      reviewPageSize.value = page.limit
    } else {
      rows = await api.getRecentOutcomes(150, reviewListFilters.value)
      if (!isCurrent()) return
      reviewTotal.value = rows.length
      reviewOffset.value = 0
    }
    if (!isCurrent()) return
    // 目标信号不在筛选结果里时，单查当前信号并补入列表头部，保证滚轮能覆盖当前信号而无需重拉全量
    if (!rows.some((r) => r.event_id === id) && reviewListFilters.value?.pageOffset == null) {
      try {
        const detail = await api.getReviewSignal(id)
        if (detail?.outcome) {
          rows = [{ ...detail.outcome, annotations: detail.annotations, opened: detail.opened }, ...rows]
        }
      } catch {
        // 忽略补拉失败
      }
    }
    if (!isCurrent()) return
    reviewRows.value = rows
    reviewListKey.value = key
  } catch {
    if (isCurrent()) {
      reviewRows.value = []
      reviewListKey.value = ''
    }
  } finally {
    if (isCurrent()) reviewLoading.value = false
  }
}

function selectReviewSignal(row: OutcomeDetail) {
  if (!row) return
  reviewHidden.value.delete(row.event_id)
  if (row.event_id === reviewSignalId.value && row.symbol === symbol.value) return
  void router.replace({
    name: 'chart',
    params: { symbol: row.symbol },
    query: { review: String(row.event_id) },
  })
}

/** 复盘卡片：点击当前信号切换隐藏/显示，点击其他信号则先切过去并显示 */
function toggleReviewSignal(row: OutcomeDetail) {
  if (!row) return
  if (row.event_id === reviewSignalId.value && row.symbol === symbol.value) {
    const next = new Set(reviewHidden.value)
    if (next.has(row.event_id)) {
      next.delete(row.event_id)
    } else {
      next.add(row.event_id)
    }
    reviewHidden.value = next
    return
  }
  selectReviewSignal(row)
}

function isReviewHidden(id: number) {
  return reviewHidden.value.has(id)
}

/** 复盘模式：在筛选列表内循环切换上/下一个信号 */
function switchReviewSignal(dir: number) {
  const rows = reviewRows.value
  if (!rows.length) return
  const cur = reviewIndex.value
  if (reviewListFilters.value?.pageOffset != null) {
    if (dir > 0 && cur === rows.length - 1) { if (reviewOffset.value + rows.length < reviewTotal.value) void changeReviewPage(1); return }
    if (dir < 0 && cur === 0) { if (reviewOffset.value > 0) void changeReviewPage(-1); return }
  }
  const base = cur >= 0 ? cur : dir > 0 ? -1 : 0
  const next = rows[(base + dir + rows.length) % rows.length]
  selectReviewSignal(next)
}

function updateChartReviewFilters(patch: Partial<import('../types').RecentOutcomeFilters>) {
  appStore.reviewJumpFilters = { ...chartReviewFilters.value, ...patch, pageOffset: 0, pageSize: reviewPageSize.value }
}
async function changeReviewPage(direction: number) {
  if (reviewLoading.value) return
  const contextKey = reviewListContextKey.value
  const activeId = reviewSignalId.value
  const isCurrent = () => contextKey === reviewListContextKey.value && activeId === reviewSignalId.value
  const offset = Math.max(0, reviewOffset.value + direction * reviewPageSize.value)
  const filters = { ...chartReviewFilters.value, pageOffset: offset, pageSize: reviewPageSize.value }
  reviewLoading.value = true
  try {
    const page = await api.getReviewPage(reviewPageSize.value, offset, filters)
    if (!isCurrent()) return
    reviewLoading.value = false
    if (!page.items.length) return
    appStore.reviewJumpFilters = filters
    reviewRows.value = page.items
    reviewListKey.value = JSON.stringify(filters)
    reviewTotal.value = page.total
    reviewOffset.value = page.offset
    selectReviewSignal(direction < 0 ? page.items[page.items.length - 1] : page.items[0])
  } catch (error) {
    if (isCurrent()) { reviewLoading.value = false; notify.error(`加载复盘页失败：${error}`) }
  }
}

/** 返回导航：如果是独立历史复盘图表窗口，则关闭独立窗口；若是主窗口则返回仪表盘 */
async function handleBack() {
  if (isTauri()) {
    try {
      const win = getCurrentWindow()
      if (win.label === 'history-chart') {
        await win.close()
        return
      }
    } catch {}
  }
  void router.push({ name: 'dashboard' })
}

/** 手动或重试重新拉取K线数据 */
async function retryLoadKlines() {
  if (!symbol.value) return
  liveBars.value = []
  await klinesStore.load(symbol.value, timeframe.value, chartLoadLimit.value, false)
  if (klinesStore.rows.length > 0) {
    notify.success(`已成功加载 [${symbol.value}] ${timeframe.value} K线数据 (${klinesStore.rows.length} 根)`)
  }
}

/** 切换周期或点击当前周期刷新 */
function handleTimeframeClick(t: Timeframe) {
  isIntradayMode.value = false
  if (timeframe.value === t) {
    liveBars.value = []
    void klinesStore.load(symbol.value, t, chartLoadLimit.value, false)
    return
  }
  timeframe.value = t
}

/** 退出复盘模式：移除 review 参数，回到当前品种的普通图表 */
function exitReviewMode() {
  appStore.reviewJumpFilters = null
  reviewRows.value = []
  reviewListKey.value = ''
  const query = { ...route.query }
  delete query.review
  if (symbol.value) {
    void router.replace({
      name: 'chart',
      params: { symbol: symbol.value },
      query,
    })
  }
}

function onReviewKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    if (isMobileFullscreen.value) {
      exitMobileFullscreen()
      return
    }
    if (reviewMode.value) {
      exitReviewMode()
      return
    }
  }
  if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
  if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return
  const target = e.target as HTMLElement | null
  if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)) {
    return
  }
  e.preventDefault()
  chartRef.value?.stepCandles(e.key === 'ArrowLeft' ? -1 : 1)
}

/** 按识别时间倒序，同一识别时间按触发时间、编号倒序；缺少识别时间时回退到触发时间。 */
function compareSignalTime(a: PatternDto, b: PatternDto): number {
  const timeA = a.warning_ts || a.trigger_ts || ''
  const timeB = b.warning_ts || b.trigger_ts || ''
  return timeB.localeCompare(timeA)
    || (b.trigger_ts || '').localeCompare(a.trigger_ts || '')
    || b.number - a.number
}

/** 把新事件表记录转换成图表组件使用的旧形态结构 */
function parseTrendDims(dims: string): {state: string; bonus: number} { try{ const o=JSON.parse(dims); return {state: o.trend_state || "", bonus: Number(o.trend_bonus)||0 } }catch{ return {state:"",bonus:0} } }
function toChartSignal(e: PatternEvent): PatternDto {
  const s0High = e.direction === 'down'
  return {
    number: e.id,
    quality: e.quality,
    level: e.level,
    logic_version: '4',
    warning_kind: e.warning_kind,
    direction: e.direction,
    grade: e.grade,
    s0: { index: 0, price: e.s0_price, is_high: s0High, ts: e.s0_ts },
    s1: { index: 0, price: e.s1_price, is_high: !s0High, ts: e.s1_ts },
    s2: { index: 0, price: e.s2_price, is_high: s0High, ts: e.s2_ts },
    a_bars: e.a_bars,
    b_bars: e.b_bars,
    a_move: e.a_move,
    b_move: e.b_move,
    retracement: e.retracement,
    state: e.state,
    category: '',
    entry: e.entry,
    stop: e.stop,
    target: e.target,
    risk: e.risk,
    space: 0,
    rr: e.rr,
    score: e.entry_score,
    warning_ts: e.warning_ts,
    trigger_ts: e.trigger_ts,
    vol_ratio: e.trigger_volume_ratio,
    vol_confirmed: e.trigger_volume_ratio != null || e.trigger_bar_ts != null,
    trigger_overshoot_r: e.overshoot_r,
    box: null,
    note: '',
    trend_state: parseTrendDims(e.entry_score_dims).state,
    trend_bonus: parseTrendDims(e.entry_score_dims).bonus,
    trend_label: trendText(parseTrendDims(e.entry_score_dims).state),
    active: true,
  }
}

/** 把复盘/历史明细行转换成图表组件使用的形态结构 */
function toChartSignalFromOutcome(row: OutcomeDetail): PatternDto {
  const s0High = row.direction === 'down'
  return {
    number: row.event_id,
    quality: row.quality,
    level: row.level,
    logic_version: row.logic_version,
    warning_kind: row.warning_kind,
    direction: row.direction,
    grade: row.grade,
    s0: { index: 0, price: row.s0_price, is_high: s0High, ts: row.s0_ts },
    s1: { index: 0, price: row.s1_price, is_high: !s0High, ts: row.s1_ts },
    s2: { index: 0, price: row.s2_price, is_high: s0High, ts: row.s2_ts },
    a_bars: row.a_bars ?? 0,
    b_bars: row.b_bars ?? 0,
    a_move: row.a_move ?? 0,
    b_move: row.b_move ?? 0,
    retracement: row.retracement ?? 0,
    state: row.state,
    category: '',
    entry: row.entry,
    stop: row.stop,
    target: row.target,
    risk: row.risk,
    space: 0,
    rr: row.rr,
    score: row.entry_score,
    warning_ts: row.warning_ts,
    trigger_ts: row.trigger_ts,
    vol_ratio: row.trigger_volume_ratio,
    vol_confirmed: row.trigger_volume_ratio != null || row.trigger_bar_ts != null,
    trigger_overshoot_r: row.overshoot_r,
    box: null,
    note: '',
    trend_state: parseTrendDims(row.entry_score_dims).state,
    trend_bonus: parseTrendDims(row.entry_score_dims).bonus,
    trend_label: trendText(parseTrendDims(row.entry_score_dims).state),
    active: false,
    outcome: row.outcome,
    exit_reason: row.exit_reason,
    r_multiple: row.r_multiple,
  }
}

/** 当前品种仍在途的形态，按识别、触发时间从新到旧展示。 */
const signals = computed<PatternDto[]>(() => {
  return scansStore.latestSignals
    .filter((s) => s.symbol === symbol.value && (s.state === 'pending' || s.state === 'triggered'))
    .map(toChartSignal)
    .sort((a,b) => qualitySort.value && qualityDisplay.enabled ? compareQuality(a.quality,b.quality) || compareSignalTime(a,b) : compareSignalTime(a,b))
})

const recentSignals = ref<PatternDto[]>([])
const recentLoading = ref(false)
let recentSeq = 0
let recentSymbol = ''
let recentRequest: { symbol: string; promise: Promise<void> } | null = null

/** 该品种最近 5 个历史信号：排除仍在途的信号，按识别、触发时间倒序。 */
const recentHistorySignals = computed<PatternDto[]>(() => {
  const activeNumbers = new Set(signals.value.map((s) => s.number))
  return recentSignals.value
    .filter((s) => s.state !== 'pending' && s.state !== 'triggered' && !activeNumbers.has(s.number))
    .slice()
    .sort((a,b) => qualitySort.value && qualityDisplay.enabled ? compareQuality(a.quality,b.quality) || compareSignalTime(a,b) : compareSignalTime(a,b))
    .slice(0, 5)
})

function loadRecentPatterns(): Promise<void> {
  const sym = symbol.value
  if (recentRequest?.symbol === sym) return recentRequest.promise
  const promise = fetchRecentPatterns(sym)
  const request = { symbol: sym, promise }
  recentRequest = request
  void promise.finally(() => { if (recentRequest === request) recentRequest = null })
  return promise
}

async function fetchRecentPatterns(sym: string) {
  const started = performance.now()
  const seq = ++recentSeq
  if (recentSymbol !== sym) recentSignals.value = []
  recentSymbol = sym
  if (!sym) {
    recentSignals.value = []
    recentLoading.value = false
    return
  }
  recentLoading.value = true
  try {
    const rows = await api.getRecentOutcomes(20, { symbol: sym })
    if (seq !== recentSeq || sym !== symbol.value) return
    recentSignals.value = rows.map(toChartSignalFromOutcome).sort((a,b) => qualitySort.value && qualityDisplay.enabled ? compareQuality(a.quality,b.quality) || compareSignalTime(a,b) : compareSignalTime(a,b))
    reportPerformance('chart_recent_signals_finished', performance.now() - started, { symbol: sym, rows: rows.length })
  } catch {
    if (seq === recentSeq && sym === symbol.value) recentSignals.value = []
    reportPerformance('chart_recent_signals_failed', performance.now() - started, { symbol: sym })
  } finally {
    if (seq === recentSeq) recentLoading.value = false
  }
}

/** 被点击隐藏的形态编号（用于控制K线图上的展示） */
const hiddenNumbers = ref<Set<number>>(new Set())

/** 最近历史形态中用户主动点开绘制到K线图上的编号 */
const shownRecentNumbers = ref<Set<number>>(new Set())

/** 多信号绘制是终端本地偏好，关闭后活跃信号与最近信号共用同一个绘制名额。 */
const allowMultipleSignalDrawings = computed(
  () => settingsStore.clientSettings.chartAllowMultipleSignals ?? true,
)

/** 是否在K线图上标记当前视图的最高价/最低价 */
const showExtremes = ref(true)

/** 当前周期 MA20 长期趋势线（叠加在当前周期K线图上） */
const trendPoints = ref<TrendPointDto[]>([])
let trendSeq = 0
let chartLoadSeq = 0
async function loadTrendLine() {
  const sym = symbol.value
  const tf = timeframe.value
  const seq = ++trendSeq
  const chartSeq = chartLoadSeq
  const isCurrent = () => seq === trendSeq && chartSeq === chartLoadSeq
    && sym === symbol.value && tf === timeframe.value
  if (!sym) {
    trendPoints.value = []
    return
  }
  if (klinesStore.chartStatus !== 'tqsdk') {
    trendPoints.value = []
    return
  }
  try {
    const points = await api.getTrendSeries(sym, tf, chartLoadLimit.value)
    if (isCurrent()) trendPoints.value = points
  } catch {
    if (isCurrent()) trendPoints.value = []
  }
}

/** 记录“默认隐藏规则”是否已应用到当前 品种+周期+设置 */
const hiddenApplied = ref('')

/**
 * 默认隐藏规则：设置开启时保留排序最靠前的首个信号，其余隐藏；
 * 设置关闭时全部隐藏，避免画线/标点堆叠看不清。
 * 用户手动点开/隐藏后不再自动重置；切换品种、周期或修改设置时重新按默认应用。
 */
function applyDefaultHidden() {
  const showFirst = settingsStore.settings.ui.chart_show_first_signal ?? true
  const key = `${symbol.value}|${timeframe.value}|${showFirst}`
  if (hiddenApplied.value === key) return
  const nums = signals.value.map((s) => s.number)
  if (!nums.length) return
  hiddenApplied.value = key
  hiddenNumbers.value = showFirst ? new Set(nums.slice(1)) : new Set(nums)
}

/** 移动端/窄屏模式感知 */
/** 多端与平台感知（Android原生 / 开发者手机仿真 / 窄屏降级） */
const { isMobile } = usePlatform()
const showMobileInfo = ref(false)

watch(isMobile, (mobile) => {
  if (mobile) {
    showList.value = false
    showMobileInfo.value = false
  }
})

/** 触控手势滑动切换品种（绑定至红框概要卡片区域，支持防误触） */
let touchStartX = 0
let touchStartY = 0
let touchStartTime = 0
const isSwipingCard = ref(false)
let suppressCardClick = false

function handleCardTouchStart(e: TouchEvent) {
  if (e.touches.length === 1) {
    touchStartX = e.touches[0].clientX
    touchStartY = e.touches[0].clientY
    touchStartTime = Date.now()
    isSwipingCard.value = false
  }
}

function handleCardTouchMove(e: TouchEvent) {
  if (e.touches.length === 1) {
    const dx = e.touches[0].clientX - touchStartX
    const dy = e.touches[0].clientY - touchStartY
    if (Math.abs(dx) > 25 && Math.abs(dx) > Math.abs(dy) * 1.2) {
      isSwipingCard.value = true
    }
  }
}

function handleCardTouchEnd(e: TouchEvent) {
  if (e.changedTouches.length === 1) {
    const dx = e.changedTouches[0].clientX - touchStartX
    const dy = e.changedTouches[0].clientY - touchStartY
    const dt = Date.now() - touchStartTime
    if (Math.abs(dx) > 35 && Math.abs(dx) > Math.abs(dy) * 1.2 && dt < 800) {
      // 成功判定为横滑切换品种
      suppressCardClick = true
      setTimeout(() => {
        suppressCardClick = false
        isSwipingCard.value = false
      }, 300)
      if (dx < 0) {
        switchSymbol(1)
      } else {
        switchSymbol(-1)
      }
    } else {
      isSwipingCard.value = false
    }
  }
}

function handleCardClickCapture(e: MouseEvent) {
  if (suppressCardClick) {
    e.stopPropagation()
    e.preventDefault()
  }
}

/** 触控手势滑动切换品种（绑定至移动端底部决策看板区域） */
let panelTouchStartX = 0
let panelTouchStartY = 0
let panelTouchStartTime = 0
const isSwipingPanel = ref(false)
let suppressPanelClick = false

function handlePanelTouchStart(e: TouchEvent) {
  if (e.touches.length === 1) {
    panelTouchStartX = e.touches[0].clientX
    panelTouchStartY = e.touches[0].clientY
    panelTouchStartTime = Date.now()
    isSwipingPanel.value = false
  }
}

function handlePanelTouchMove(e: TouchEvent) {
  if (e.touches.length === 1) {
    const dx = e.touches[0].clientX - panelTouchStartX
    const dy = e.touches[0].clientY - panelTouchStartY
    if (Math.abs(dx) > 25 && Math.abs(dx) > Math.abs(dy) * 1.2) {
      isSwipingPanel.value = true
    }
  }
}

function handlePanelTouchEnd(e: TouchEvent) {
  if (e.changedTouches.length === 1) {
    const dx = e.changedTouches[0].clientX - panelTouchStartX
    const dy = e.changedTouches[0].clientY - panelTouchStartY
    const dt = Date.now() - panelTouchStartTime
    if (Math.abs(dx) > 35 && Math.abs(dx) > Math.abs(dy) * 1.2 && dt < 800) {
      // 成功判定为横滑切换品种
      suppressPanelClick = true
      setTimeout(() => {
        suppressPanelClick = false
        isSwipingPanel.value = false
      }, 300)
      if (dx < 0) {
        switchSymbol(1)
      } else {
        switchSymbol(-1)
      }
    } else {
      isSwipingPanel.value = false
    }
  }
}

function handlePanelClickCapture(e: MouseEvent) {
  if (suppressPanelClick) {
    e.stopPropagation()
    e.preventDefault()
  }
}

/** 移动端底部决策看板状态与数据 */
const mobilePanelTab = ref<'signal' | 'market' | 'levels'>('signal')
const mobilePanelCollapsed = ref(false)

const mobileMarketStats = computed(() => {
  const rows = displayRows.value
  if (!rows || !rows.length) return null
  const last = rows[rows.length - 1]
  const todayStr = last.ts ? last.ts.split(' ')[0] : ''
  const todayRows = todayStr ? rows.filter((r) => r.ts && r.ts.startsWith(todayStr)) : []
  const high = todayRows.length ? Math.max(...todayRows.map((r) => r.high)) : last.high
  const low = todayRows.length ? Math.min(...todayRows.map((r) => r.low)) : last.low
  const open = todayRows.length ? todayRows[0].open : last.open
  const prevClose = todayRows.length > 1 ? todayRows[0].open : (last.close - (quotePoints.value || 0))
  const amplitude = prevClose ? ((high - low) / prevClose) * 100 : 0
  return {
    open,
    high,
    low,
    prevClose: Number.isFinite(prevClose) ? Number(prevClose).toFixed(1) : '—',
    volume: last.volume,
    openInterest: last.hold,
    amplitude: amplitude.toFixed(2),
  }
})

function fmtVol(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v)) return '—'
  if (Math.abs(v) >= 10000) {
    return (v / 10000).toFixed(1) + '万'
  }
  return String(Math.round(v))
}

const mobileDailyHoldDelta = computed(() => {
  const rows = displayRows.value
  if (!rows || rows.length < 2) return null
  const last = rows[rows.length - 1]
  const todayStr = last.ts ? last.ts.split(' ')[0] : ''
  const todayRows = todayStr ? rows.filter((r) => r.ts && r.ts.startsWith(todayStr)) : []
  if (todayRows.length >= 2 && todayRows[todayRows.length - 1].hold != null && todayRows[0].hold != null) {
    return todayRows[todayRows.length - 1].hold! - todayRows[0].hold!
  }
  return null
})

/** 移动端全屏看盘状态与交互控制 */
const isMobileFullscreen = ref(false)
const mfsSearchQuery = ref('')

const filteredMfsSymbols = computed(() => {
  const list = visibleSymbols.value
  const q = mfsSearchQuery.value.trim().toLowerCase()
  if (!q) return list
  return list.filter((s) => s.code.toLowerCase().includes(q) || s.name.toLowerCase().includes(q))
})

function switchSymbolTo(code: string) {
  if (code === symbol.value) return
  router.replace({ name: 'chart', params: { symbol: code } })
}

async function enterMobileFullscreen() {
  if (isMobileFullscreen.value) return
  isMobileFullscreen.value = true
  try {
    // 压入全屏历史记录状态：以便系统手势/物理返回键能精准拦截退出全屏，而不是直接跳回首页主列表
    window.history.pushState({ ...(window.history.state || {}), mobileFullscreen: true }, '')
  } catch {}
  try {
    if (window.AndroidBridge && typeof window.AndroidBridge.setOrientation === 'function') {
      window.AndroidBridge.setOrientation('landscape')
    }
  } catch {}
  try {
    if (document.documentElement.requestFullscreen) {
      await document.documentElement.requestFullscreen()
    }
  } catch {}
  try {
    const orientation = (screen as any).orientation
    if (orientation && orientation.lock) {
      await orientation.lock('landscape').catch(() => {})
    }
  } catch {}
}

async function exitMobileFullscreen(syncHistory: boolean | unknown = true) {
  if (!isMobileFullscreen.value) return
  isMobileFullscreen.value = false
  const shouldSync = typeof syncHistory === 'boolean' ? syncHistory : true
  if (shouldSync) {
    try {
      if (window.history.state?.mobileFullscreen) {
        window.history.back()
      }
    } catch {}
  }
  try {
    if (window.AndroidBridge && typeof window.AndroidBridge.setOrientation === 'function') {
      window.AndroidBridge.setOrientation('portrait')
    }
  } catch {}
  try {
    if (document.fullscreenElement && document.exitFullscreen) {
      await document.exitFullscreen()
    }
  } catch {}
  try {
    const orientation = (screen as any).orientation
    if (orientation && orientation.unlock) {
      orientation.unlock()
    }
  } catch {}
}

function onPopState(_event: PopStateEvent) {
  if (isMobileFullscreen.value) {
    // 拦截系统返回：先退出横屏全屏，保留在当前品种竖屏图表界面
    void exitMobileFullscreen(false)
  }
}

function onDocumentFullscreenChange() {
  if (!document.fullscreenElement && isMobileFullscreen.value) {
    void exitMobileFullscreen(true)
  }
}

onBeforeRouteLeave((_to, _from) => {
  if (isMobileFullscreen.value) {
    // 路由准备离开时（若触发了后退）：先退出全屏，留在当前品种竖屏K线界面
    void exitMobileFullscreen(false)
    return false
  }
})

const mobileNearestLevels = computed(() => {
  const cur = quotePrice.value
  if (cur == null || !Number.isFinite(cur)) return []
  const levels = activeManualLevels.value.map((l) => {
    const mid = (l.zone_low + l.zone_high) / 2
    const diff = mid - cur
    const role = manualLevelEffectiveRole(l)
    return {
      id: l.id,
      name: manualLevelDisplayName(l.name),
      roleText: manualLevelRoleText(role),
      role,
      zone: `${l.zone_low.toFixed(1)} ~ ${l.zone_high.toFixed(1)}`,
      mid,
      diff,
      diffText: diff > 0 ? `+${diff.toFixed(1)}` : diff.toFixed(1),
    }
  })
  return levels.sort((a, b) => Math.abs(a.diff) - Math.abs(b.diff)).slice(0, 3)
})

/** 左侧品种列表开关与行情快照（手机端默认收起） */
const showList = ref(!isMobile.value)
const chartRef = ref<{
  stepCandles: (dir: number) => void
  toggleManualLevelDraw: () => boolean
  trendVisible?: boolean
  toggleTrendVisible?: () => boolean
  scrollLogical?: (delta: number) => void
  resetView?: () => { from: number; to: number } | null
} | null>(null)

const isTrendVisible = computed(() => chartRef.value?.trendVisible ?? true)
function toggleChartTrend() {
  chartRef.value?.toggleTrendVisible?.()
}

const topActivePattern = computed<PatternDto | null>(() => {
  return signals.value.length ? signals.value[0] : null
})

const topRecentPattern = computed<PatternDto | null>(() => {
  return recentHistorySignals.value.length ? recentHistorySignals.value[0] : null
})

interface ActiveCandleInfo {
  time: string
  open: number
  high: number
  low: number
  close: number
}
const hoveredCandle = ref<ActiveCandleInfo | null>(null)
function handleCrosshairCandle(c: ActiveCandleInfo | null) {
  hoveredCandle.value = c
}

const activeCandle = computed(() => {
  if (hoveredCandle.value) {
    return {
      ...hoveredCandle.value,
      isHover: true,
      up: hoveredCandle.value.close >= hoveredCandle.value.open,
    }
  }
  const rows = displayRows.value
  if (!rows || rows.length === 0) return null
  const last = rows[rows.length - 1]
  return {
    time: last.ts,
    open: last.open,
    high: last.high,
    low: last.low,
    close: last.close,
    isHover: false,
    up: last.close >= last.open,
  }
})

function fmtCandleTime(ts?: string): string {
  if (!ts) return '--'
  return ts.replace(/^\d{4}-/, '')
}

function fmtCandlePrice(val?: number): string {
  if (val == null || !Number.isFinite(val)) return '--'
  const s = String(val)
  return s.includes('.') ? val.toFixed(1) : String(val)
}

function recentPatternStatus(p: PatternDto): { text: string; cls: string } {
  if (p.outcome === 'win') {
    const r = p.r_multiple != null ? ` +${p.r_multiple.toFixed(1)}R` : ''
    return { text: `止盈${r}`, cls: 'status-win' }
  }
  if (p.outcome === 'loss') {
    const r = p.r_multiple != null ? ` ${p.r_multiple.toFixed(1)}R` : ''
    return { text: `止损${r}`, cls: 'status-loss' }
  }
  if (p.exit_reason === 'target') {
    const r = p.r_multiple != null ? ` +${p.r_multiple.toFixed(1)}R` : ''
    return { text: `已止盈${r}`, cls: 'status-win' }
  }
  if (p.exit_reason === 'stop') {
    const r = p.r_multiple != null ? ` ${p.r_multiple.toFixed(1)}R` : ''
    return { text: `已止损${r}`, cls: 'status-loss' }
  }
  if (p.outcome === 'no_trigger' || p.outcome === 'invalidated') {
    return { text: '未触发', cls: 'status-muted' }
  }
  if (p.outcome === 'rollover' || p.exit_reason === 'rollover') {
    return { text: '换月', cls: 'status-warn' }
  }
  if (p.state === 'closed') {
    return { text: '已了结', cls: 'status-muted' }
  }
  if (p.state === 'triggered' || p.state === '当前已触发') {
    return { text: '已触发', cls: 'status-triggered' }
  }
  if (p.state === 'pending' || p.state === '即将触发') {
    return { text: '待触发', cls: 'status-warn' }
  }
  return { text: sigLabel(p.state) || '已了结', cls: 'status-muted' }
}

const topSingleBar = computed(() => {
  return chartSingleBars.value.length ? chartSingleBars.value[0] : null
})
const snapshots = ref<Record<string, MarketSnapshot>>({})
/** 品种行闪烁方向：up=上涨(红) / down=下跌(绿)，由实时行情跳动驱动 */
const rowFlash = ref<Record<string, 'up' | 'down'>>({})
const flashTimers = new Map<string, ReturnType<typeof setTimeout>>()
const FLASH_MS = 1000
/** 图表只使用服务端校准的实时柱；报价仍用于盘口和分时图。 */
const liveBars = ref<KlineRow[]>([])
const chartClock = ref(Date.now())
let chartClockTimer: ReturnType<typeof setInterval> | undefined
const chartDataStatus = computed(() => {
  if (!klinesStore.dataReceivedAt) return klinesStore.loading ? '正在获取服务端数据…' : ''
  const received = new Date(klinesStore.dataReceivedAt).toLocaleTimeString('zh-CN', { hour12: false })
  const prefix = `服务端数据收到于 ${received}`
  if (klinesStore.loading) return `${prefix} · 正在刷新…`
  if (klinesStore.error && klinesStore.rows.length) {
    return `刷新失败（${klinesStore.error}） · 已收盘数据截至 ${klinesStore.latestClosedTs || received}`
  }
  if (klinesStore.partialReceivedAt) {
    const time = new Date(klinesStore.partialReceivedAt).toLocaleTimeString('zh-CN', { hour12: false })
    return chartClock.value - klinesStore.partialReceivedAt > 10_000
      ? `${prefix} · 实时柱更新已暂停（最后收到 ${time}）`
      : `${prefix} · 实时柱最近收到于 ${time}${klinesStore.partialBar?.source === 'live_quote_calibrating' ? '（报价更新，成交量与持仓量待校准）' : ''}`
  }
  return `${prefix} · ${klinesStore.partialExpected ? '实时柱尚未就绪，等待后台更新' : '当前无未完成柱'}`
})

/** 展示序列：正式历史 + 服务端校准的实时柱。 */
// Vue caches this boolean: clock ticks only invalidate the series when freshness changes.
const partialIsFresh = computed(() => !!klinesStore.partialBar
  && chartClock.value - klinesStore.partialReceivedAt <= 10_000)
const displayRows = computed<KlineRow[]>(() => {
  const sym = symbol.value
  const tf = timeframe.value
  // 必须严格校验 store 内的数据是否属于当前品种与周期，若仍在加载或属于旧品种，决不能返回给当前图表
  const isStoreMatch =
    klinesStore.symbol === sym &&
    klinesStore.timeframe === tf &&
    klinesStore.rows.length > 0 &&
    klinesStore.rows[0].symbol === sym &&
    klinesStore.rows[0].timeframe === tf

  const rows = isStoreMatch ? klinesStore.rows : []
  // 基础历史K线尚未就绪时，决不能仅凭实时临时桶拼成单根伪K线展示，避免图表空白与错误
  if (!rows.length) return []

  // 实时K线也必须严格过滤出当前品种与周期
  const partial = klinesStore.partialBar
  const live = partial && partialIsFresh.value
    ? [...liveBars.value.filter((b) => b.symbol === sym && b.timeframe === tf && b.ts < partial.ts), partial]
      .filter((b) => b.ts > klinesStore.latestClosedTs)
    : []
  if (!live.length) return rows
  // 正式库中的柱子已经确认收盘，同时间戳的实时缓存不能覆盖它。
  const out = rows.slice()
  for (const bar of live) {
    if (bar.ts > out[out.length - 1].ts) {
      out.push(bar)
    }
  }
  return out
})


/** 顶栏/信息卡回退用的最新收盘价，优先取实时拼出的正在形成的K线 */
const latestClose = computed(() =>
  displayRows.value.length ? displayRows.value[displayRows.value.length - 1].close : null,
)

/** 当前分组的成员（按组内 sort_index 顺序）；全部视图下为全部品种 */
const groupSymbols = ref<SymbolRow[]>([])
/** 拖拽结束后浏览器可能补发一次 click，用它临时抑制行点击跳转 */
let symbolSuppressClick = false
/** 插入线：将要插入到该代码行之前；null 表示插入到列表末尾 */
const insertBeforeCode = ref<string | null>(null)
const LIST_REORDER_KEY = 'ntrend_chart_list_reorder_enabled'
const reorderEnabled = ref(localStorage.getItem(LIST_REORDER_KEY) === '1')
watch(reorderEnabled, (v) => {
  try { localStorage.setItem(LIST_REORDER_KEY, v ? '1' : '0') } catch {}
})
const isListDragDisabled = computed(() => reviewMode.value || !reorderEnabled.value)
const listDragging = ref(false)

/** 拉取当前分组的成员（按组内 sort_index 顺序） */
async function loadGroupSymbols() {
  if (groupsStore.selectedId == null) {
    // 全部品种视图：以服务端全局顺序为准（拖拽/别处重排后重拉）
    await symbolsStore.load()
    groupSymbols.value = [...symbolsStore.symbols]
    return
  }
  groupSymbols.value = await api.getGroupSymbols(groupsStore.selectedId)
}

/** 左侧列表：分组视图按组内顺序，全部视图按代码序 */
const visibleSymbols = computed(() => groupSymbols.value)

/**
 * 拖拽结束落库：vuedraggable 已把 groupSymbols 调整为新顺序，
 * 这里把顺序持久化并广播，让列表页表格同步重拉。
 */
async function persistListOrder() {
  listDragging.value = false
  insertBeforeCode.value = null
  // 拖拽结束后浏览器可能补发一次 click，这里临时抑制行点击跳转
  symbolSuppressClick = true
  setTimeout(() => {
    symbolSuppressClick = false
  }, 0)
  const groupId = groupsStore.selectedId
  const codes = groupSymbols.value.map((s) => s.code)
  try {
    // 分组视图写组内顺序；全部品种视图写全局顺序
    if (groupId != null) {
      await api.reorderGroupSymbols(groupId, codes)
    } else {
      await api.reorderSymbols(codes)
    }
    groupsStore.bumpRevision()
  } catch (err) {
    notify.error(String(err))
    await loadGroupSymbols() // 落库失败则回滚为服务端顺序
  }
}

/** 拖拽开始：清掉上一次的插入线 */
function onListDragStart() {
  listDragging.value = true
  insertBeforeCode.value = null
}

/**
 * SortableJS 的移动判定：按「光标在目标行上半 → 插到该行之前；下半 → 插到该行之后」
 * 主动决定插入方向，并让蓝线与该规则完全一致，实现所见即所得。
 * 不能依赖 Sortable 默认的 willInsertAfter：它默认是交换语义（把拖拽项插到目标行所在的
 * 位置），与按行边界理解的直觉差一行；返回 1/-1 会覆盖 Sortable 内部的插入方向。
 */
function onListMove(evt: {
  related: HTMLElement | null
  relatedRect: { top: number; bottom: number; height: number } | null
  willInsertAfter?: boolean
  originalEvent?: Event | null
}): boolean | 1 | -1 {
  const related = evt.related as HTMLElement | null
  const isRow = !!related?.closest?.('.sl-row')
  if (!isRow || !related) {
    // 目标是容器本身（列表末尾的空区域）：按默认逻辑插到末尾
    const boundary = evt.willInsertAfter ? related?.nextElementSibling : related
    insertBeforeCode.value =
      (boundary as HTMLElement | null)?.getAttribute('data-code') ?? null
    return true
  }
  const rect =
    evt.relatedRect ??
    (related.getBoundingClientRect() as { top: number; bottom: number; height: number })
  const mouseY = (evt.originalEvent as MouseEvent | null)?.clientY ?? rect.top + rect.height / 2
  const after = mouseY > rect.top + rect.height / 2
  // 插入 related 之后时，边界是 related 的下一行；插入 related 之前时，边界就是 related
  const boundary = after ? related.nextElementSibling : related
  insertBeforeCode.value =
    (boundary as HTMLElement | null)?.getAttribute('data-code') ?? null
  return after ? 1 : -1
}

/** 行点击进入K线图；拖拽结束后紧接着的 click 不触发跳转 */
function onSymbolRowClick(code: string) {
  if (reviewMode.value) return
  if (symbolSuppressClick) return
  router.replace({ name: 'chart', params: { symbol: code } })
  if (isMobile.value) {
    showList.value = false
  }
}

/** 左侧品种行右键菜单：与表格行一致（分组操作 + 彻底删除） */
async function onSymbolContextMenu(row: { code: string; is_followed?: boolean }, e: MouseEvent) {
  if (reviewMode.value) {
    e.preventDefault()
    return
  }
  // 先同步阻止浏览器默认菜单，再异步查分组归属，避免原生菜单闪现
  e.preventDefault()
  let memberGroups: GroupRow[] = []
  try {
    memberGroups = await api.listSymbolGroups(row.code)
  } catch {
    // 查询失败不影响菜单弹出，仅少了对勾标识
  }
  openSymbolContextMenu(e, {
    groups: groupsStore.groups,
    selectedGroupId: groupsStore.selectedId,
    symbol: row.code,
    isFollowed: !!row.is_followed,
    memberGroupIds: new Set(memberGroups.map((g) => g.id)),
    onToggleFollow: () => handleToggleFollow(row),
    onRemoveFromGroup: () => handleRemoveFromGroup(row.code),
    onCopyToGroup: (g) => handleCopyToGroup(row.code, g),
    onMoveToGroup: (g) => handleMoveToGroup(row.code, g),
    onDeleteSymbol: () => handleDeleteSymbol(row.code),
  })
}

async function handleToggleFollow(row: { code: string; is_followed?: boolean }) {
  const code = row.code
  const next = !row.is_followed
  row.is_followed = next
  try {
    await symbolsStore.setFollowed(code, next)
    groupsStore.bumpRevision()
    notify.success(next ? `已关注 ${code}` : `已取消关注 ${code}`)
  } catch (err) {
    row.is_followed = !next
    notify.error(String(err))
  }
}

async function reloadSymbolList() {
  await symbolsStore.load()
  await loadGroupSymbols()
}

async function handleRemoveFromGroup(code: string) {
  const groupId = groupsStore.selectedId
  if (groupId == null) return
  try {
    await api.removeSymbolFromGroup(code, groupId)
    notify.success(`${code} 已从该组删除`)
    await reloadSymbolList()
  } catch (err) {
    notify.error(String(err))
  }
}

async function handleCopyToGroup(code: string, group: GroupRow) {
  try {
    await api.addSymbolToGroup(code, group.id)
    notify.success(`${code} 已复制到「${group.name}」`)
  } catch (err) {
    notify.error(String(err))
  }
}

async function handleMoveToGroup(code: string, group: GroupRow) {
  const fromId = groupsStore.selectedId
  if (fromId == null) return
  try {
    // 先加入目标组，再从原组移除：即使第二步失败，品种也不会丢失
    await api.addSymbolToGroup(code, group.id)
    await api.removeSymbolFromGroup(code, fromId)
    notify.success(`${code} 已移动到「${group.name}」`)
    await reloadSymbolList()
  } catch (err) {
    notify.error(String(err))
  }
}

async function handleDeleteSymbol(code: string) {
  const ok = await confirmAction({
    title: '删除品种',
    content: `确定删除 ${code} 吗？将同时删除其K线数据。`,
    positiveText: '删除',
    negativeText: '取消',
    type: 'warning',
  })
  if (!ok) return
  try {
    await symbolsStore.remove(code)
    notify.success(`${code} 已删除`)
    await reloadSymbolList()
    // 删除的正是当前查看的品种时，跳到组内第一个品种；组空了回列表页
    if (symbol.value === code) {
      const first = visibleSymbols.value[0]
      if (first) router.replace({ name: 'chart', params: { symbol: first.code } })
      else router.replace({ name: 'dashboard' })
    }
  } catch (err) {
    notify.error(String(err))
  }
}

/** 行情快照：右侧信息卡的实时价与涨跌幅 */
const snapshot = computed(() => snapshots.value[symbol.value] ?? null)
/** 信息卡主价格：优先用实时快照，缺失时回退到K线最新收盘 */
const quotePrice = computed(() => snapshot.value?.latest ?? latestClose.value)
function distanceToManualLevel(level: ManualLevelDto, price: number | null) {
  if (price == null || !Number.isFinite(price)) return Number.POSITIVE_INFINITY
  if (price < level.zone_low) return level.zone_low - price
  if (price > level.zone_high) return price - level.zone_high
  return 0
}
const nearestManualLevel = computed<ManualLevelDto | null>(() => {
  const levels = manualLevels.value.slice()
  if (!levels.length) return null
  const price = quotePrice.value
  return levels.sort((a, b) => {
    const distance = distanceToManualLevel(a, price) - distanceToManualLevel(b, price)
    return distance || a.id - b.id
  })[0] ?? null
})
const activeManualLevels = computed(() => nearestManualLevel.value ? [nearestManualLevel.value] : [])
const recentManualLevels = computed(() => {
  const nearestId = nearestManualLevel.value?.id
  return manualLevels.value.filter((level) => level.id !== nearestId)
})
/** 涨跌颜色：与左侧品种列表一致，取自快照涨跌幅 */
const quoteColor = computed(() => trendColor(snapshot.value?.change_pct ?? null))
/** 涨跌点数：由最新价与涨跌幅反推上一根收盘价再相减，保证与涨跌幅口径一致 */
const quotePoints = computed(() => {
  const latest = snapshot.value?.latest
  const pct = snapshot.value?.change_pct
  if (latest == null || pct == null) return null
  return (latest * pct) / (100 + pct)
})
/** 涨跌胶囊的背景色（浅色tint，跟随涨跌方向） */
function quoteBg(v: number | null) {
  if (v == null || v === 0) return 'rgba(148, 163, 184, 0.12)'
  return v > 0 ? 'rgba(224, 49, 49, 0.12)' : 'rgba(15, 157, 88, 0.12)'
}
/** 带符号数字格式：+1.5 / -0.3 */
function fmtSigned(v: number | null) {
  if (v == null) return '—'
  return `${v >= 0 ? '+' : ''}${v.toFixed(1)}`
}

/** 每个品种取优先级最高的信号：与表格页同源同规则 */
const signalBySymbol = computed<Record<string, PatternEvent | null>>(() => {
  const out: Record<string, PatternEvent | null> = {}
  const latest = scansStore.latestSignals
  if (!latest.length) return out
  const rankOf = (s: PatternEvent): number => {
    if (s.state === 'pending') return 0
    if (s.state === 'triggered') return 1
    if (s.state === 'closed') return 2
    if (s.state === 'expired') return 3
    return 4
  }
  for (const s of latest) {
    const prev = out[s.symbol]
    if (!prev) {
      out[s.symbol] = s
      continue
    }
    const a = rankOf(s)
    const b = rankOf(prev)
    if (a < b) {
      out[s.symbol] = s
    } else if (a === b) {
      if (s.entry_score > prev.entry_score || (s.entry_score === prev.entry_score && s.id < prev.id)) {
        out[s.symbol] = s
      }
    }
  }
  return out
})

/** 每个品种最近一次关键区域动态，供左侧列表显示简短状态。 */
const manualAlertBySymbol = computed<Record<string, ManualLevelAlert | null>>(() => {
  const out: Record<string, ManualLevelAlert | null> = {}
  for (const alert of appStore.manualLevelAlerts) {
    if (!out[alert.symbol]) out[alert.symbol] = alert
  }
  return out
})

const manualAlertByLevel = computed<Record<number, ManualLevelAlert>>(() => {
  const out: Record<number, ManualLevelAlert> = {}
  for (const alert of appStore.manualLevelAlerts) {
    if (!out[alert.level_id]) out[alert.level_id] = alert
  }
  return out
})

function manualAlertForLevel(levelId: number) {
  return manualAlertByLevel.value[levelId] ?? null
}

function manualAlertTitle(alert: ManualLevelAlert) {
  return `#K${alert.level_id} · ${manualLevelEventLabel(alert.event_type)} · ${manualLevelRoleLabel(alert.role)} · ${manualLevelPhaseLabel(alert.phase)}${alert.price == null ? '' : ` · 价 ${alert.price.toFixed(1)}`}\n${alert.reason}`
}

/** 信号状态 → 列表里的短标签 */
function sigLabel(state: string) {
  switch (state) {
    case 'pending':
      return '等待触发'
    case 'triggered':
      return '已触发'
    case 'closed':
      return '已了结'
    case 'expired':
      return '已失效'
    case 'filtered':
      return '已过滤'
    default:
      return state
  }
}

/** 信号状态 → 样式类型 */
function sigType(state: string) {
  if (state === 'pending') return 'pending'
  if (state === 'triggered') return 'triggered'
  if (state === 'closed') return 'stale'
  return 'expired'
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

/** 悬停提示：形态编号、方向、级别、状态与触发/预警时间 */
function sigTitle(s: PatternEvent) {
  const dir = s.direction === 'up' ? '做多' : s.direction === 'down' ? '做空' : s.direction
  const t = s.trigger_ts || s.warning_ts || ''
  return `#${s.id} ${dir} ${levelSuffix(s.level)} ${sigLabel(s.state)}${t ? ` ${t}` : ''} 评分 ${s.entry_score.toFixed(2)}`
}

function trendColor(v: number | null) {
  return v == null ? '#94a3b8' : v > 0 ? '#e03131' : v < 0 ? '#0f9d58' : '#94a3b8'
}
function fmtPrice(v: number | null) {
  return v == null ? '—' : v.toFixed(1)
}
function fmtChange(v: number | null) {
  return v == null ? '—' : `${v >= 0 ? '+' : ''}${v.toFixed(2)}%`
}

async function loadSnapshots() {
  // 拖拽中暂停快照刷新，避免列表重渲染打断正在进行的拖拽排序
  if (listDragging.value) return
  try {
    const list = await api.getMarketSnapshot()
    snapshots.value = Object.fromEntries(list.map((s) => [s.code, s]))
  } catch {
    // 快照加载失败不影响看图
  }
}

/** 让某个品种行闪烁一次，动画结束后自动熄灭，保证下一次跳动可重新触发 */
function setRowFlash(code: string, dir: 'up' | 'down') {
  rowFlash.value = { ...rowFlash.value, [code]: dir }
  const prev = flashTimers.get(code)
  if (prev) clearTimeout(prev)
  flashTimers.set(
    code,
    setTimeout(() => {
      if (listDragging.value) return
      const next = { ...rowFlash.value }
      delete next[code]
      rowFlash.value = next
      flashTimers.delete(code)
    }, FLASH_MS),
  )
}

const visibleSignals = computed<PatternDto[]>(() => {
  if (reviewOverlay.value) {
    return reviewHidden.value.has(reviewSignalId.value ?? -1)
      ? []
      : [toChartSignal(reviewOverlay.value.event)]
  }
  if (reviewMode.value) return []
  const active = signals.value.filter((s) => !hiddenNumbers.value.has(s.number))
  const recent = recentHistorySignals.value.filter((s) => shownRecentNumbers.value.has(s.number))
  return [...active, ...recent]
})

function isHidden(num: number) {
  return hiddenNumbers.value.has(num)
}

function isManualLevelHidden(id: number) {
  return hiddenManualLevelIds.value.has(id)
}

function toggleManualLevelVisibility(id: number) {
  const next = new Set(hiddenManualLevelIds.value)
  if (next.has(id)) next.delete(id)
  else next.add(id)
  hiddenManualLevelIds.value = next
}

function isRecentShown(num: number) {
  return shownRecentNumbers.value.has(num)
}

function toggleRecentPattern(num: number) {
  const next = new Set(shownRecentNumbers.value)
  if (next.has(num)) {
    next.delete(num)
  } else {
    if (!allowMultipleSignalDrawings.value) {
      hiddenNumbers.value = new Set(signals.value.map((signal) => signal.number))
      shownRecentNumbers.value = new Set([num])
      return
    }
    next.add(num)
  }
  shownRecentNumbers.value = next
}

/** 普通滚轮在图表区域累积滚动量并切换上下品种（按住Ctrl时交给图表缩放） */
const wheelAcc = ref(0)
let lastSwitchAt = 0
const WHEEL_SWITCH_THRESHOLD = 20
const WHEEL_SWITCH_INTERVAL = 150

function switchSymbol(dir: number) {
  const list = visibleSymbols.value
  if (!list.length || !symbol.value) return
  const idx = list.findIndex((s) => s.code === symbol.value)
  const next = list[(idx + dir + list.length) % list.length]
  if (next && next.code !== symbol.value) {
    router.replace({ name: 'chart', params: { symbol: next.code } })
  }
}

function handleChartWheel(e: WheelEvent) {
  if (e.ctrlKey || e.shiftKey || e.altKey || e.metaKey) return
  const now = Date.now()
  if (now - lastSwitchAt < WHEEL_SWITCH_INTERVAL) return
  wheelAcc.value += e.deltaY
  if (Math.abs(wheelAcc.value) < WHEEL_SWITCH_THRESHOLD) return
  const dir = wheelAcc.value > 0 ? 1 : -1
  wheelAcc.value = 0
  lastSwitchAt = now
  if (reviewMode.value) {
    switchReviewSignal(dir)
  } else {
    switchSymbol(dir)
  }
}

function togglePattern(num: number) {
  const next = new Set(hiddenNumbers.value)
  if (next.has(num)) {
    if (!allowMultipleSignalDrawings.value) {
      hiddenNumbers.value = new Set(
        signals.value.map((signal) => signal.number).filter((number) => number !== num),
      )
      shownRecentNumbers.value = new Set()
      return
    }
    next.delete(num)
  } else {
    next.add(num)
  }
  hiddenNumbers.value = next
}

function dirText(d: string) {
  return d === 'up' ? '做多' : d === 'down' ? '做空' : d
}

function levelText(l: string) {
  return l === 'fine' ? '精细' : l === 'large' ? '较大' : l === 'box' ? '箱体' : l
}

function levelSuffix(l: string) {
  return `${levelText(l)}${l === 'box' ? '' : 'N'}`
}

function trendText(state?: string) {
  switch (state) {
    case 'STRONG_UP': return '强多'
    case 'WEAK_UP': return '弱多'
    case 'STRONG_DOWN': return '强空'
    case 'WEAK_DOWN': return '弱空'
    case 'RANGE':
    case 'NEUTRAL': return '震荡'
    default: return state || '—'
  }
}
function trendClass(state?: string) {
  switch (state) {
    case 'STRONG_UP': return 'trend-strong-up'
    case 'WEAK_UP': return 'trend-weak-up'
    case 'STRONG_DOWN': return 'trend-strong-down'
    case 'WEAK_DOWN': return 'trend-weak-down'
    case 'RANGE':
    case 'NEUTRAL': return 'trend-range'
    default: return 'trend-unknown'
  }
}
function trendBonusText(s: PatternDto) {
  if (!s.trend_bonus || s.trend_bonus === 0) return ''
  return `+${s.trend_bonus.toFixed(1)}`
}

// 2026-08-14：预警质量分已计入 score，这里只显示类型标签，不再叠加显示加分。
function warningKindText(kind?: string) {
  switch (kind) {
    case 'strong':
      return '强反转'
    case 'engulf':
      return '强反转'
    case 'wick':
      return '长影线'
    case 'fast':
      // 历史记录兼容；新扫描不再产生 fast。
      return '快速路径'
    case 'cumulative':
      return '累计覆盖'
    default:
      return '—'
  }
}

const reviewOutcomeLabel: Record<string, { text: string; cls: 'win' | 'loss' | 'plain' | 'warn' }> = {
  win: { text: '盈利', cls: 'win' },
  loss: { text: '亏损', cls: 'loss' },
  no_trigger: { text: '未触发', cls: 'plain' },
  open: { text: '持仓中', cls: 'warn' },
  insufficient_data: { text: '数据不足', cls: 'plain' },
  rollover: { text: '换月', cls: 'warn' },
}

const reviewExitLabel: Record<string, string> = {
  stop: '止损',
  target: '止盈',
  no_follow: '无跟随退出',
  time_exit: '时间退出',
  rollover: '换月',
  '': '—',
}

function reviewOutcome(row: OutcomeDetail) {
  return reviewOutcomeLabel[row.outcome] ?? { text: row.outcome, cls: 'plain' as const }
}

function rvNum(v: number | null | undefined, digits = 2) {
  return v == null ? '—' : v.toFixed(digits)
}

function rvMult(v: number | null | undefined) {
  return v == null ? '—' : `${v.toFixed(2)}×`
}

function rvBool(v: boolean | null) {
  return v == null ? '—' : v ? '是' : '否'
}

function rvRClass(v: number | null | undefined) {
  return v == null ? 'is-neutral' : v >= 0 ? 'is-pos' : 'is-neg'
}

function rvGap(row: OutcomeDetail) {
  const parts: string[] = []
  if (row.gap_crossed_entry) parts.push('入')
  if (row.gap_crossed_exit) parts.push('出')
  return parts.length ? parts.join('/') : '—'
}

function rvSpeed(row: OutcomeDetail) {
  return row.a_move == null || row.b_move == null || row.a_move === 0
    ? '—'
    : (row.b_move / row.a_move).toFixed(2)
}

function rvBarRatio(row: OutcomeDetail) {
  return row.a_bars == null || row.b_bars == null || row.a_bars === 0
    ? '—'
    : (row.b_bars / row.a_bars).toFixed(2)
}

type RvDims = {
  dimA: number | null
  dimB: number | null
  dimWarning: number | null
}

const rvDimsCache = new WeakMap<OutcomeDetail, RvDims>()

function rvDims(row: OutcomeDetail): RvDims {
  const cached = rvDimsCache.get(row)
  if (cached) return cached
  const dims: RvDims = { dimA: null, dimB: null, dimWarning: null }
  try {
    const v = JSON.parse(row.entry_score_dims) as Record<string, unknown>
    if (typeof v.dim_a === 'number') dims.dimA = v.dim_a
    if (typeof v.dim_b === 'number') dims.dimB = v.dim_b
    if (typeof v.dim_warning === 'number') dims.dimWarning = v.dim_warning
  } catch {
    // 历史脏数据按缺失处理，显示为 —
  }
  rvDimsCache.set(row, dims)
  return dims
}

function rvDimClass(v: number | null) {
  if (v == null) return 'is-neutral'
  if (v >= 3.5) return 'is-good'
  if (v >= 3.0) return 'is-mid'
  return 'is-weak'
}

function rvLegPerBar(move: number | null | undefined, bars: number | null | undefined) {
  return move == null || bars == null || bars <= 0 ? '—' : `${(move / bars).toFixed(1)}点/根`
}

function rvQClass(v: number | null | undefined) {
  if (v == null) return 'is-neutral'
  if (v >= 0.5) return 'is-good'
  if (v >= 0.35) return 'is-mid'
  return 'is-weak'
}

function rvNetMove(row: OutcomeDetail) {
  return row.a_net_move == null ? '—' : `${row.a_net_move.toFixed(1)}点`
}

function rvNetTitle(row: OutcomeDetail) {
  if (row.a_move == null || row.a_net_move == null) return ''
  const gap = row.a_gap_sum ?? 0
  return gap > 0
    ? `账面 ${row.a_move.toFixed(1)}点 - 大跳空 ${gap.toFixed(1)}点`
    : `账面 ${row.a_move.toFixed(1)}点`
}

function rvGapDetail(row: OutcomeDetail) {
  if (row.a_gap_count == null) return '—'
  if (row.a_gap_count === 0) return '无'
  return `${row.a_gap_count}根/${rvNum(row.a_gap_sum)}点`
}

function rvAtrRatio(row: OutcomeDetail) {
  return row.a_net_move == null || row.a_atr == null || row.a_atr <= 0
    ? '—'
    : `${(row.a_net_move / row.a_atr).toFixed(2)}×`
}

function rvLegAtr(row: OutcomeDetail) {
  return row.a_net_move == null ||
    row.a_bars == null ||
    row.a_atr == null ||
    row.a_bars <= 0 ||
    row.a_atr <= 0
    ? '—'
    : `${((row.a_net_move / row.a_bars) / row.a_atr).toFixed(2)}×`
}

function rvWeakening(row: OutcomeDetail) {
  if (row.b_weakening == null) return '—'
  if (!row.b_weakening) return '否'
  return row.b_weakening_ratio == null ? '是' : `是(${row.b_weakening_ratio.toFixed(2)})`
}

function stateType(state: string): 'info' | 'success' | 'warning' | 'default' | 'error' {
  if (state === 'pending') return 'info'
  if (state === 'triggered') return 'success'
  if (state === 'closed') return 'warning'
  return 'default'
}

function manualLevelRoleText(role: string) {
  if (role === 'support') return '支撑'
  if (role === 'resistance') return '压力'
  return '待确认'
}

function manualLevelEffectiveRole(level: ManualLevelDto) {
  return level.role_override === 'support' || level.role_override === 'resistance'
    ? level.role_override
    : level.role
}

function manualLevelPhaseDisplay(level: ManualLevelDto) {
  if (level.current_phase === 'pending' && (level.role_override === 'support' || level.role_override === 'resistance')) {
    return `${manualLevelRoleText(level.role_override)}已指定`
  }
  return manualLevelPhaseText(level.current_phase)
}

function manualLevelDisplayName(name: string) {
  return name === '手工价位' || name === '手工关键区' || name === '手工' ? '关键区域' : name || '关键区域'
}

function manualLevelOverrideText(role: string) {
  if (role === 'support') return '支撑'
  if (role === 'resistance') return '压力'
  return '自动识别'
}

function manualLevelPhaseText(phase: string) {
  switch (phase) {
    case 'approaching': return '接近区域'
    case 'testing': return '测试中'
    case 'rejection_confirmed': return '拒绝确认'
    case 'breakout_confirmed': return '突破确认'
    case 'retest_confirmed': return '回踩确认'
    case 'pending': return '待确认'
    default: return phase || '待确认'
  }
}

function manualLevelStateType(phase: string): 'info' | 'success' | 'warning' | 'default' | 'error' {
  if (phase === 'pending' || phase === 'approaching' || phase === 'testing') return 'info'
  if (phase.includes('confirmed')) return 'success'
  return 'default'
}

const VOL_CONFIRM_RATIO = 2.0

function volStatusText(s: PatternDto): string {
  if (!s.vol_confirmed) return '量能待收盘'
  if (s.vol_ratio == null) return '量能缺失'
  return s.vol_ratio >= VOL_CONFIRM_RATIO ? '放量确认' : '未放量'
}

function volStatusClass(s: PatternDto): 'pending' | 'missing' | 'confirmed' | 'plain' {
  if (!s.vol_confirmed) return 'pending'
  if (s.vol_ratio == null) return 'missing'
  return s.vol_ratio >= VOL_CONFIRM_RATIO ? 'confirmed' : 'plain'
}

function overshootStatusText(s: PatternDto): string {
  if (!s.vol_confirmed) return '待收盘'
  if (s.trigger_overshoot_r == null) return '数据缺失'
  return '已确认'
}

function overshootStatusClass(s: PatternDto): 'pending' | 'missing' | 'done' {
  if (!s.vol_confirmed) return 'pending'
  if (s.trigger_overshoot_r == null) return 'missing'
  return 'done'
}

/** 与入场的点差绝对值（单位：点），不区分多空方向 */
function fmtDelta(delta: number) {
  return Math.abs(delta).toFixed(1)
}

/** 最近活跃信号时间显示：MM-DD HH:mm */
function fmtRecentTime(t: string) {
  return t.length >= 16 ? t.slice(5, 16) : t
}

async function handleCreateManualLevel(input: ManualLevelInput) {
  try {
    await manualLevelsStore.create(input)
    notify.success(`${input.symbol} ${input.timeframe} 关键区域已保存并开始监控`)
  } catch (error) {
    notify.error(`保存关键区域失败：${String(error)}`, { duration: 8000 })
  }
}

function toggleManualLevelDraw() {
  manualLevelDrawMode.value = chartRef.value?.toggleManualLevelDraw() ?? false
}

function onManualLevelDrawMode(active: boolean) {
  manualLevelDrawMode.value = active
}

function handleManualLevelPreview(id: number, input: ManualLevelInput | null) {
  if (input) {
    manualLevelChartPreviews.value = { ...manualLevelChartPreviews.value, [id]: input }
  } else {
    const next = { ...manualLevelChartPreviews.value }
    delete next[id]
    manualLevelChartPreviews.value = next
  }
}

function normalizeManualLevelDraft() {
  const draft = manualLevelDraft.value
  if (!draft) return
  draft.zone_low = Number(Number(draft.zone_low).toFixed(2))
  draft.zone_high = Number(Number(draft.zone_high).toFixed(2))
  if (draft.zone_low > draft.zone_high) {
    const swap = draft.zone_low
    draft.zone_low = draft.zone_high
    draft.zone_high = swap
  }
}

async function handleUpdateManualLevel(
  id: number,
  input: ManualLevelInput,
  settled: (saved: ManualLevelDto | null) => void,
) {
  try {
    const saved = await manualLevelsStore.update(id, input)
    settled(saved)
  } catch (error) {
    settled(null)
    notify.error(`更新关键区域失败：${String(error)}`, { duration: 8000 })
  }
}

async function toggleManualLevel(level: import('../types').ManualLevelDto) {
  try {
    await manualLevelsStore.setMonitoring(level.id, !level.monitor_enabled)
    notify.success(level.monitor_enabled ? '关键区域已暂停监控' : '关键区域已恢复监控')
  } catch (error) {
    notify.error(`更新关键区域失败：${String(error)}`)
  }
}

function editManualLevel(level: ManualLevelDto) {
  editingManualLevelId.value = level.id
  manualLevelDraft.value = {
    symbol: level.symbol,
    timeframe: level.timeframe,
    name: level.name,
    start_ts: level.start_ts,
    end_ts: level.end_ts,
    zone_low: level.zone_low,
    zone_high: level.zone_high,
    role_override: level.role_override === 'support' || level.role_override === 'resistance' ? level.role_override : 'auto',
    monitor_enabled: level.monitor_enabled,
  }
}

async function changeManualLevelRole(level: ManualLevelDto, event: Event) {
  const roleOverride = (event.target as HTMLSelectElement | null)?.value
  if (roleOverride !== 'auto' && roleOverride !== 'support' && roleOverride !== 'resistance') return
  try {
    const updated = await manualLevelsStore.update(level.id, {
      symbol: level.symbol,
      timeframe: level.timeframe,
      name: manualLevelDisplayName(level.name),
      start_ts: level.start_ts,
      end_ts: level.end_ts,
      zone_low: level.zone_low,
      zone_high: level.zone_high,
      role_override: roleOverride,
      monitor_enabled: level.monitor_enabled,
    })
    let savedRoleOverride: string | undefined = updated?.role_override
    if (savedRoleOverride !== roleOverride) {
      // 某些旧的运行实例可能在更新响应中遗漏新字段；重新读取一次，
      // 以数据库中的最终值为准，避免把“响应字段缺失”误报成版本问题。
      await manualLevelsStore.load(level.symbol, level.timeframe)
      savedRoleOverride = manualLevelsStore.levels.find((item) => item.id === level.id)?.role_override
    }
    if (savedRoleOverride !== roleOverride) {
      throw new Error(`保存后端返回的角色仍是${manualLevelRoleText(savedRoleOverride || 'auto')}，请查看后端日志中的“关键区域角色更新完成”记录`)
    }
    notify.success(roleOverride === 'auto' ? '已恢复自动识别' : `已手动指定为${manualLevelRoleText(roleOverride)}`)
  } catch (error) {
    notify.error(`更新关键区域角色失败：${String(error)}`)
  }
}

function cancelEditManualLevel() {
  editingManualLevelId.value = null
  manualLevelDraft.value = null
}

async function saveEditManualLevel() {
  if (editingManualLevelId.value == null || !manualLevelDraft.value) return
  try {
    await manualLevelsStore.update(editingManualLevelId.value, manualLevelDraft.value)
    notify.success('关键区域已更新')
    cancelEditManualLevel()
  } catch (error) {
    notify.error(`更新关键区域失败：${String(error)}`, { duration: 8000 })
  }
}

async function archiveManualLevel(level: import('../types').ManualLevelDto) {
  try {
    await manualLevelsStore.archive(level.id)
    notify.success('关键区域已归档')
  } catch (error) {
    notify.error(`归档关键区域失败：${String(error)}`)
  }
}

async function deleteManualLevel(level: import('../types').ManualLevelDto) {
  const ok = await confirmAction({
    title: '删除关键区域',
    content: `确定删除“${level.name || '关键区域'}”吗？删除后事件记录也会被移除。`,
    positiveText: '删除',
    type: 'error',
  })
  if (!ok) return
  try {
    await manualLevelsStore.remove(level.id)
    notify.success('关键区域已删除')
  } catch (error) {
    notify.error(`删除关键区域失败：${String(error)}`)
  }
}

let unlisteners: (() => void)[] = []

/** 将已有绘制收敛为一个；优先保留当前排序最靠前的活跃信号。 */
function enforceSingleSignalDrawing() {
  if (allowMultipleSignalDrawings.value) return
  const visibleActive = signals.value.filter((signal) => !hiddenNumbers.value.has(signal.number))
  if (visibleActive.length) {
    const keep = visibleActive[0].number
    hiddenNumbers.value = new Set(
      signals.value.map((signal) => signal.number).filter((number) => number !== keep),
    )
    shownRecentNumbers.value = new Set()
    return
  }
  const visibleRecent = recentHistorySignals.value.filter((signal) => shownRecentNumbers.value.has(signal.number))
  if (visibleRecent.length > 1) shownRecentNumbers.value = new Set([visibleRecent[0].number])
}

// 形态列表就绪后（含进入页面、扫描完成刷新）按默认规则隐藏非首个形态
watch(signals, () => {
  applyDefaultHidden()
  enforceSingleSignalDrawing()
}, { immediate: true })

// 从设置窗口关闭多信号绘制时立即整理当前图表，无需重新进入页面。
watch(allowMultipleSignalDrawings, enforceSingleSignalDrawing)

// 修改“默认显示首个信号”设置后，重新应用K线图上的默认隐藏规则
watch(() => settingsStore.settings.ui.chart_show_first_signal, () => {
  hiddenApplied.value = ''
  applyDefaultHidden()
})

// 复盘模式：query.review 变化（或切换品种）时重新加载复盘点位
watch([symbol, reviewSignalId], async () => {
  reviewHidden.value = new Set()
  await loadReviewOverlay()
}, { immediate: true })

// 复盘模式：首次进入或实际筛选变化时刷新列表，同一列表内切换信号直接复用。
watch(
  [reviewSignalId, reviewListContextKey],
  () => { void loadReviewList() },
  { immediate: true },
)

// 复盘模式：当前行变化时把高亮行滚进可视区
watch([reviewIndex, reviewRows], async () => {
  if (!reviewMode.value) return
  await nextTick()
  document.querySelector('.review-row.is-active')?.scrollIntoView({ block: 'nearest' })
})

watch([symbol, timeframe], async () => {
  const sym = symbol.value
  const tf = timeframe.value
  const seq = ++chartLoadSeq
  // 在等待新品种K线之前作废旧均线请求；否则旧响应会暂时拉歪新品种价格轴。
  ++trendSeq
  lastRepairResult.value = null
  manualLevelChartPreviews.value = {}
  editingManualLevelId.value = null
  manualLevelDraft.value = null
  hiddenManualLevelIds.value = new Set()
  hiddenApplied.value = ''
  applyDefaultHidden()
  liveBars.value = []
  shownRecentNumbers.value = new Set()
  trendPoints.value = []
  if (sym) {
    void manualLevelsStore.load(sym, tf)
    void scansStore.refreshLatestSignals()
    await klinesStore.load(sym, tf, chartLoadLimit.value)
    if (seq !== chartLoadSeq || sym !== symbol.value || tf !== timeframe.value) return
    if (klinesStore.partialBar && klinesStore.partialBar.symbol === symbol.value && klinesStore.partialBar.timeframe === timeframe.value) {
      liveBars.value = [klinesStore.partialBar]
    }
    void loadTrendLine()
  }
}, { immediate: true })

// 完整性检测与最近形态只针对当前品种。
watch(symbol, () => {
  ++integrityCheckSeq.value
  integrityChecking.value = false
  integrityReport.value = null
  autoIntegritySymbol = ''
  loadRecentPatterns()
}, { immediate: true })

watch(() => klinesStore.dataReceivedAt, (receivedAt) => {
  const sym = symbol.value
  if (!receivedAt || !sym || klinesStore.symbol !== sym || autoIntegritySymbol === sym) return
  autoIntegritySymbol = sym
  const seq = integrityCheckSeq.value
  // The animation frame draws the chart before the expensive check starts.
  requestAnimationFrame(() => setTimeout(() => {
    if (seq === integrityCheckSeq.value && sym === symbol.value) void handleCheckIntegrity(false)
  }, 0))
}, { flush: 'post' })

async function refreshChartHistory(revision?: number, resetVersion = false) {
  const sym = symbol.value
  const tf = timeframe.value
  if (!sym) return
  const seq = chartLoadSeq
  if (resetVersion && klinesStore.symbol === sym && klinesStore.timeframe === tf) {
    klinesStore.seriesRevision = null
  }
  const previous = klinesStore.rows
  await klinesStore.load(sym, tf, chartLoadLimit.value, true, revision)
  if (seq !== chartLoadSeq || sym !== symbol.value || tf !== timeframe.value || previous === klinesStore.rows) return
  liveBars.value = klinesStore.partialBar ? [klinesStore.partialBar] : []
  void loadTrendLine()
  if (integrityReport.value && integrityReport.value.history_revision !== klinesStore.seriesRevision) {
    integrityReport.value = null
    const check = ++integrityCheckSeq.value
    requestAnimationFrame(() => setTimeout(() => {
      if (check === integrityCheckSeq.value && sym === symbol.value) void handleCheckIntegrity(false)
    }, 0))
  }
}

let historyRefreshTimer: ReturnType<typeof setTimeout> | undefined
let scheduledHistoryRefresh: { seq: number; symbol: string; revision: number | undefined } | undefined

// 分组/组内顺序在别处被改动（如列表页表格拖拽）时，重拉本页列表
watch(() => groupsStore.revision, () => loadGroupSymbols())
watch(
  () => appStore.isOnline,
  async (online) => {
    if (online) {
      if (klinesStore.dataReceivedAt || klinesStore.error) void refreshChartHistory(undefined, true)
      await symbolsStore.load().catch(() => {})
      await groupsStore.load().catch(() => {})
      await loadGroupSymbols().catch(() => {})
      loadSnapshots()
    }
  },
)

onMounted(async () => {
  chartClockTimer = setInterval(() => { chartClock.value = Date.now() }, 1000)
  window.addEventListener('keydown', onReviewKeydown)
  window.addEventListener('popstate', onPopState)
  document.addEventListener('fullscreenchange', onDocumentFullscreenChange)
  void refreshV2Predictions()
  unlisteners.push(
    await onScanCompleted((result) => {
      scansStore.ingest(result)
      loadSnapshots()
      scansStore.refreshLatestSignals()
      loadRecentPatterns()
      void refreshV2Predictions()
    }),
  )
  unlisteners.push(
    await onEntryTrigger(() => {
      // The backend scores quote-confirmed events immediately.  Refresh only
      // the prediction rows; historical backfill is a separate maintenance
      // operation and must not delay the live card.
      void refreshV2Predictions()
    }),
  )
  unlisteners.push(
    await onDataSourceFailover((_event) => {
      void refreshChartHistory(undefined, true)
    }),
  )
  unlisteners.push(
    await onDataUpdated((stats) => {
      loadSnapshots()
      scansStore.refreshLatestSignals()
      loadRecentPatterns()
      const sym = symbol.value
      if (!sym) return
      const revision = stats.history_revisions ? stats.history_revisions[sym] ?? 0 : undefined
      const seq = chartLoadSeq
      const old = scheduledHistoryRefresh
      const target = old?.seq === seq && old.symbol === sym
        ? (old.revision != null && revision != null ? Math.max(old.revision, revision) : undefined)
        : revision
      scheduledHistoryRefresh = { seq, symbol: sym, revision: target }
      clearTimeout(historyRefreshTimer)
      historyRefreshTimer = setTimeout(() => {
        scheduledHistoryRefresh = undefined
        if (seq === chartLoadSeq && sym === symbol.value) void refreshChartHistory(target)
      }, 150)
    }),
  )
  // 实时现价：合并进快照表，缺失品种保留旧值，避免盘口跳动时整表闪空
  unlisteners.push(
    await onQuotesUpdated((list) => {
      if (!list.length) return
      // 拖拽中暂停快照/闪烁/实时K线更新，避免列表重渲染打乱正在拖拽的 DOM
      if (listDragging.value) return
      const next: Record<string, MarketSnapshot> = { ...snapshots.value }
      for (const s of list) {
        const prev = snapshots.value[s.code]
        // 价格实际跳动才闪烁：上涨红、下跌绿；首笔报价不闪
        if (s.latest != null && prev?.latest != null && s.latest !== prev.latest) {
          setRowFlash(s.code, s.latest > prev.latest ? 'up' : 'down')
        }
        // 分时图继续使用实时报价；K线图由服务端完整实时柱更新。
        if (s.latest != null && s.code === symbol.value) {
          intradayStore.onRealtimeTick(s)
        }
        next[s.code] = s
      }
      snapshots.value = next
    }),
  )
  unlisteners.push(
    await onKlinePartial((payload) => {
      if (!klinesStore.acceptPartial(payload.symbol, payload.timeframe as Timeframe, payload.bar ?? null)) return
      if (payload.symbol !== symbol.value || payload.timeframe !== timeframe.value) return
      if (!payload.bar) { liveBars.value = []; return }
      const bar = payload.bar as KlineRow
      const arr = liveBars.value.filter((b) => b.symbol === symbol.value && b.timeframe === timeframe.value)
      const idx = arr.findIndex((b) => b.ts === bar.ts)
      if (idx >= 0) arr[idx] = bar
      else arr.push(bar)
      liveBars.value = arr.slice(-12)
    }),
  )

  unlisteners.push(
    await onKlineHistory((update) => {
      if (update.symbol !== symbol.value || klinesStore.timeframe !== timeframe.value) return
      const result = klinesStore.acceptHistoryUpdate(update)
      if (result === 'reload') {
        const recovering = klinesStore.chartStatus === 'tqsdk_recovery_pending'
        void refreshChartHistory(recovering ? undefined : update.series_revision)
      } else if (result === 'appended') {
        liveBars.value = liveBars.value.filter(bar => bar.ts > klinesStore.latestClosedTs)
        void loadTrendLine()
      }
    }),
  )
  unlisteners.push(
    await onKlineClosed((event) => {
      if (event.series_revision == null && event.symbol === symbol.value && event.timeframe === timeframe.value) {
        void refreshChartHistory()
      }
    }),
  )
  await symbolsStore.load()
  await groupsStore.load()
  await loadGroupSymbols()
  // 进入页面立即拉一次行情快照，避免左侧价格/涨幅要等下一次刷新或扫描事件才显示
  loadSnapshots()
  // 进入页面立即刷新活跃信号（读 DB 活跃缓存仅需 ~100ms），绝不阻塞看图，绝不触发全市场26秒重扫描
  void scansStore.refreshLatestSignals()
  // 首屏K线只由上面的 immediate watcher 发起；失败时保留错误卡片供手动重试。
})

onBeforeUnmount(() => {
  clearInterval(chartClockTimer)
  clearTimeout(historyRefreshTimer)
  ++integrityCheckSeq.value
  ++chartLoadSeq
  ++trendSeq
  window.removeEventListener('keydown', onReviewKeydown)
  window.removeEventListener('popstate', onPopState)
  document.removeEventListener('fullscreenchange', onDocumentFullscreenChange)
  if (isMobileFullscreen.value) {
    void exitMobileFullscreen(false)
  }
  for (const timer of flashTimers.values()) clearTimeout(timer)
  flashTimers.clear()
  for (const fn of unlisteners) fn()
  liveBars.value = []
  klinesStore.clear()
})
</script>

<template>
  <div class="chart-page">
    <div class="topbar">
      <!-- 桌面端顶部导航栏：保持原有完整布局与全部按钮不变 -->
      <template v-if="!isMobile">
        <div class="topbar-left">
          <n-button quaternary size="small" class="nav-btn" @click="handleBack">
            <template #icon>
              <n-icon :component="ArrowLeft" />
            </template>
            返回
          </n-button>
          <n-button quaternary size="small" class="nav-btn" @click="showList = !showList">
            <template #icon>
              <n-icon :component="List" />
            </template>
            {{ showList ? '收起列表' : '品种列表' }}
          </n-button>
          <n-button
            v-if="reviewMode"
            secondary
            size="small"
            class="nav-btn review-exit-btn"
            @click="exitReviewMode"
          >
            <template #icon>
              <n-icon :component="X" />
            </template>
            退出复盘
          </n-button>
        </div>

        <div class="topbar-symbol">
          <span class="sym-code">{{ symbol }}</span>
          <span v-if="currentSymbol?.name && currentSymbol.name !== symbol" class="sym-name">
            {{ currentSymbol.name }}
          </span>
          <span class="sym-divider" />
          <span v-if="quotePrice !== null" class="sym-price" :style="{ color: quoteColor }">
            {{ quotePrice.toFixed(1) }}
          </span>
          <span
            v-if="snapshot?.change_pct != null"
            class="sym-change"
            :style="{ color: quoteColor, background: quoteBg(snapshot.change_pct) }"
          >
            {{ fmtChange(snapshot.change_pct) }}
          </span>
        </div>

        <ReorderToggle
          v-model="reorderEnabled"
          :disabled="reviewMode"
          :title="reviewMode ? '复盘模式下不可排序' : '拖拽排序开关；开启后可拖动左侧品种重排'"
        />

        <div class="topbar-timeframes">
          <button v-if="!reviewMode" type="button" class="tf-btn" @click="router.push({ name: 'zone-monitor', params: { symbol } })">关键区域监控</button>
          <button type="button" class="tf-btn" @click="router.push({ name: 'zone-replay', query: recentZoneProduct ? { product: recentZoneProduct } : {} })">区域研究复盘</button>
          <button type="button" class="tf-btn" @click="router.push({ name: 'breakout-replay' })">箱体突破复盘</button>
          <div class="tf-group">
            <button
              type="button"
              class="tf-btn"
              :class="{ active: isIntradayMode, 'is-disabled': reviewMode }"
              :disabled="reviewMode"
              title="分时走势图"
              @click="isIntradayMode = true"
            >
              分时
            </button>
            <button
              v-for="t in visibleTimeframes"
              :key="t"
              type="button"
              class="tf-btn"
              :class="{ active: !isIntradayMode && timeframe === t, 'is-disabled': reviewMode && t !== '15m' }"
              :disabled="reviewMode && t !== '15m'"
              :title="reviewMode ? (t === '15m' ? '复盘模式固定 15m（点击刷新K线）' : '复盘模式固定 15m') : t"
              @click="handleTimeframeClick(t)"
            >
              {{ t }}
            </button>
            <n-popover
              placement="bottom-end"
              trigger="click"
              :show-arrow="false"
              style="padding: 0"
            >
              <template #trigger>
                <button
                  type="button"
                  class="tf-more"
                  :disabled="reviewMode"
                  title="切换周期"
                  aria-label="切换周期"
                >
                  <n-icon :component="Adjustments" />
                </button>
              </template>
              <div class="tf-settings">
                <div class="tf-settings-title">更多周期选择</div>
                <div class="tf-settings-list">
                  <label v-for="t in allTimeframes" :key="t" class="tf-check">
                    <n-checkbox
                      :checked="settingsStore.settings.ui.timeframes.includes(t)"
                      @update:checked="(v: boolean) => toggleTimeframe(t, v)"
                    />
                    <span>{{ t }}</span>
                  </label>
                </div>
                <div class="tf-settings-hint">勾选后立即生效，切换栏只显示勾选的周期</div>
              </div>
            </n-popover>
          </div>
          <button
            type="button"
            class="tf-btn manual-level-create-btn"
            :class="{ active: manualLevelDrawMode }"
            title="在K线图上拖拽创建关键区域"
            aria-label="新建关键区域"
            @click="toggleManualLevelDraw"
          >
            <n-icon :component="Plus" />
            <span>{{ manualLevelDrawMode ? '取消绘制' : '新建关键区域' }}</span>
          </button>
          <button
            type="button"
            class="tf-btn hl-btn"
            :class="{ active: showExtremes }"
            :title="showExtremes ? '隐藏最高/最低点标记' : '标记当前视图最高/最低点'"
            @click="showExtremes = !showExtremes"
          >
            高低
          </button>
          <div class="integrity-bar">
            <button type="button" class="tf-btn integrity-btn" :class="{ 'is-loading': integrityChecking }" :disabled="reviewMode || integrityChecking" @click="handleCheckIntegrity(true)" title="检测当前品种 5m 缺口">
              <span v-if="integrityChecking" class="integrity-spinner" aria-hidden="true" />
              检测缺口
            </button>
            <button v-if="integrityHasGaps" type="button" class="tf-btn integrity-btn repair-btn" :class="{ 'is-loading': integrityRepairing }" :disabled="reviewMode || integrityRepairing || integrityChecking" @click="handleRepairIntegrity" title="一键补全缺失的 5m 并重算 15m/60m">
              <span v-if="integrityRepairing" class="integrity-spinner" aria-hidden="true" />
              补全缺口
            </button>
            <span v-if="integrityReport" class="integrity-badge" :class="{ 'has-issue': integrityHasIssues }" :title="`缺口 ${integrityReport.missing_count ?? 0}，非法时段 ${integrityUnexpectedCount}，坏数据 ${integrityCorruptedCount}`">
              {{ integrityStatusText }}
            </span>
          </div>
        </div>
      </template>

      <!-- 移动端精简顶部工具栏：左侧导航、中间周期、右侧工具弹窗与形态抽屉 -->
      <template v-else>
        <div class="m-topbar-left">
          <button type="button" class="m-tb-btn m-back-btn" @click="handleBack" title="返回仪表盘">
            <n-icon :component="ArrowLeft" :size="16" />
          </button>
          <button type="button" class="m-tb-btn" :class="{ active: showList }" @click="showList = !showList" title="切换品种列表">
            <n-icon :component="List" :size="16" />
            <span>品种</span>
          </button>
          <button
            v-if="reviewMode"
            type="button"
            class="m-tb-btn m-review-exit-btn"
            @click="exitReviewMode"
            title="退出复盘模式"
          >
            <n-icon :component="X" :size="15" />
            <span>退出</span>
          </button>
        </div>

        <div class="m-topbar-center">
          <div class="tf-group m-tf-group">
            <button
              type="button"
              class="tf-btn m-tf-btn"
              :class="{ active: isIntradayMode, 'is-disabled': reviewMode }"
              :disabled="reviewMode"
              title="分时走势图"
              @click="isIntradayMode = true"
            >
              分时
            </button>
            <button
              v-for="t in visibleTimeframes"
              :key="t"
              type="button"
              class="tf-btn m-tf-btn"
              :class="{ active: !isIntradayMode && timeframe === t, 'is-disabled': reviewMode && t !== '15m' }"
              :disabled="reviewMode && t !== '15m'"
              :title="reviewMode ? (t === '15m' ? '复盘模式固定 15m（点击刷新K线）' : '复盘模式固定 15m') : t"
              @click="handleTimeframeClick(t)"
            >
              {{ t }}
            </button>
            <n-popover
              placement="bottom-end"
              trigger="click"
              :show-arrow="false"
              style="padding: 0"
            >
              <template #trigger>
                <button
                  type="button"
                  class="tf-more m-tf-more"
                  :disabled="reviewMode"
                  title="选择显示周期"
                  aria-label="选择显示周期"
                >
                  <n-icon :component="Adjustments" :size="14" />
                </button>
              </template>
              <div class="tf-settings">
                <div class="tf-settings-title">周期显示设置</div>
                <div class="tf-settings-list">
                  <label v-for="t in allTimeframes" :key="t" class="tf-check">
                    <n-checkbox
                      :checked="settingsStore.settings.ui.timeframes.includes(t)"
                      @update:checked="(v: boolean) => toggleTimeframe(t, v)"
                    />
                    <span>{{ t }}</span>
                  </label>
                </div>
              </div>
            </n-popover>
          </div>
        </div>

        <div class="m-topbar-right">
          <!-- 移动端工具与操作菜单 -->
          <n-popover
            placement="bottom-end"
            trigger="click"
            :show-arrow="false"
            class="m-tools-popover-box"
          >
            <template #trigger>
              <button type="button" class="m-tb-btn m-tools-btn" title="图表与数据工具">
                <n-icon :component="Settings" :size="15" />
                <span>工具</span>
              </button>
            </template>
            <div class="m-tools-menu">
              <div class="m-tools-group-title">图表显示</div>
              <div class="m-tools-item" @click="enterMobileFullscreen">
                <span class="m-tools-label">全屏展示K线图</span>
                <span class="m-tools-badge is-active">全屏</span>
              </div>
              <div class="m-tools-item" @click="toggleChartTrend">
                <span class="m-tools-label">MA20 趋势线</span>
                <span class="m-tools-badge" :class="{ 'is-active': isTrendVisible }">
                  {{ isTrendVisible ? '已显示' : '已隐藏' }}
                </span>
              </div>
              <div class="m-tools-item" @click="showExtremes = !showExtremes">
                <span class="m-tools-label">最高/最低价标记</span>
                <span class="m-tools-badge" :class="{ 'is-active': showExtremes }">
                  {{ showExtremes ? '已标记' : '已隐藏' }}
                </span>
              </div>
              <div class="m-tools-item" @click="toggleManualLevelDraw">
                <span class="m-tools-label">手动关键区域</span>
                <span class="m-tools-badge" :class="{ 'is-active': manualLevelDrawMode }">
                  {{ manualLevelDrawMode ? '绘制中' : '新建绘制' }}
                </span>
              </div>

              <div class="m-tools-divider" />
              <div class="m-tools-group-title">数据完整性 (5m)</div>
              <div class="m-tools-integrity-actions">
                <button
                  type="button"
                  class="m-tools-action-btn"
                  :class="{ 'is-loading': integrityChecking }"
                  :disabled="reviewMode || integrityChecking"
                  @click="handleCheckIntegrity(true)"
                >
                  {{ integrityChecking ? '正在检测...' : '检测缺口' }}
                </button>
                <button
                  v-if="integrityHasGaps"
                  type="button"
                  class="m-tools-action-btn is-repair"
                  :class="{ 'is-loading': integrityRepairing }"
                  :disabled="reviewMode || integrityRepairing || integrityChecking"
                  @click="handleRepairIntegrity"
                >
                  {{ integrityRepairing ? '补全中...' : '补全缺口' }}
                </button>
              </div>
              <div v-if="integrityReport" class="m-tools-integrity-status" :class="{ 'has-issue': integrityHasIssues }">
                状态: {{ integrityStatusText }}
              </div>
            </div>
          </n-popover>

          <button
            type="button"
            class="m-tb-btn m-info-btn"
            :class="{ active: showMobileInfo }"
            @click="showMobileInfo = !showMobileInfo"
            title="查看全部形态与信息"
          >
            <n-icon :component="InfoCircle" :size="15" />
            <span>形态</span>
          </button>
        </div>
      </template>
    </div>

    <div class="main">
      <!-- 移动端抽屉遮罩背景 -->
      <div
        v-if="isMobile && (showList || showMobileInfo)"
        class="drawer-backdrop"
        @click="showList = false; showMobileInfo = false"
      />

      <div
        v-if="showList"
        class="symbol-list"
        :class="{
          'can-reorder': reorderEnabled && !reviewMode,
          'is-mobile-drawer': isMobile,
        }"
      >
        <div class="sl-title">
          <span>品种列表</span>
          <button
            v-if="isMobile"
            type="button"
            class="drawer-close-btn"
            title="关闭"
            @click="showList = false"
          >
            <n-icon :component="X" />
          </button>
        </div>
        <n-scrollbar style="flex: 1">
          <VueDraggable
            v-model="groupSymbols"
            item-key="code"
            :disabled="isListDragDisabled"
            class="sl-list"
            :class="{ 'insert-at-end': listDragging && insertBeforeCode === null }"
            :animation="150"
            :force-fallback="true"
            fallback-on-body
            fallback-class="sl-row-fallback"
            ghost-class="sl-row-ghost"
            chosen-class="sl-row-chosen"
            :move="onListMove"
            @start="onListDragStart"
            @end="persistListOrder"
          >
            <template #item="{ element }">
              <div
                class="sl-row"
                :data-code="element.code"
                :class="[
                  { active: element.code === symbol },
                  { 'is-followed': element.is_followed },
                  { 'insert-before': insertBeforeCode === element.code },
                  { 'is-flash-up': rowFlash[element.code] === 'up' },
                  { 'is-flash-down': rowFlash[element.code] === 'down' },
                  signalBySymbol[element.code]?.state === '即将触发' ? 'has-pending' : '',
                  signalBySymbol[element.code]?.state === '当前已触发' ? 'has-triggered' : '',
                  signalBySymbol[element.code]?.state === '已触发，接近时效边界' ? 'has-stale' : '',
                ]"
                @click="onSymbolRowClick(element.code)"
                @contextmenu="onSymbolContextMenu(element, $event)"
              >
                <div class="sl-main">
                  <div class="sl-name-wrap">
                    <NIcon v-if="element.is_followed" class="sl-star-icon" :size="13"><Star /></NIcon>
                    <OverflowText
                      class="sl-name"
                      :text="element.name !== element.code ? element.name : element.code"
                    />
                  </div>
                  <span class="sl-code">{{ element.code }}</span>
                </div>
                <span
                  v-if="signalBySymbol[element.code]"
                  class="sl-sig"
                  :class="[
                    'is-' + sigType(signalBySymbol[element.code]?.state ?? ''),
                    'is-' + scoreTier(signalBySymbol[element.code]?.entry_score),
                  ]"
                  :title="sigTitle(signalBySymbol[element.code]!)"
                >
                  {{ sigLabel(signalBySymbol[element.code]?.state ?? '') }}
                </span>
                <span
                  v-if="manualAlertBySymbol[element.code]"
                  class="sl-manual-sig"
                  :title="manualAlertTitle(manualAlertBySymbol[element.code]!)"
                >
                  {{ manualLevelEventLabel(manualAlertBySymbol[element.code]!.event_type) }}
                </span>
                <span v-if="getSingleBar(element.code)" :style="singleBarBadgeStyle(getSingleBar(element.code)!.kind) + 'margin-left:6px;padding:0 6px;font-size:10px;line-height:16px;display:inline-flex;align-items:center'" :title="singleBarTitle(getSingleBar(element.code)!)" >{{ getSingleBar(element.code)!.label }}</span>
                <div class="sl-quote">
                  <span
                    class="sl-price"
                    :style="{ color: trendColor(snapshots[element.code]?.change_pct ?? null) }"
                  >
                    {{ fmtPrice(snapshots[element.code]?.latest ?? null) }}
                  </span>
                  <span
                    class="sl-change"
                    :style="{ color: trendColor(snapshots[element.code]?.change_pct ?? null) }"
                  >
                    {{ fmtChange(snapshots[element.code]?.change_pct ?? null) }}
                  </span>
                </div>
              </div>
            </template>
          </VueDraggable>
        </n-scrollbar>
      </div>

      <div
        class="chart-col"
        :class="{ 'is-mobile-fullscreen': isMobileFullscreen }"
        @wheel.prevent="handleChartWheel"
      >
        <!-- 移动端全屏顶部沉浸栏 (参考截图) -->
        <div v-if="isMobileFullscreen" class="mfs-header">
          <div class="mfs-header-left">
            <button
              type="button"
              class="mfs-nav-btn"
              title="上一个品种"
              aria-label="上一个品种"
              @click="switchSymbol(-1)"
            >‹</button>

            <n-popover trigger="click" placement="bottom-start" class="mfs-sym-popover">
              <template #trigger>
                <div class="mfs-sym-box" title="点击快速切换品种">
                  <span class="mfs-sym-name">{{ currentSymbol?.name || symbol }}</span>
                  <div class="mfs-sym-meta">
                    <span class="mfs-sym-code">{{ symbol }}</span>
                    <span v-if="currentSymbol?.exchange" class="mfs-sym-badge">{{ currentSymbol.exchange }}</span>
                    <n-icon :component="ChevronDown" :size="12" class="mfs-sym-arrow" />
                  </div>
                </div>
              </template>
              <div class="mfs-sym-dropdown">
                <div class="mfs-dropdown-search">
                  <input v-model="mfsSearchQuery" placeholder="搜索品种..." class="mfs-search-input" />
                </div>
                <div class="mfs-dropdown-list">
                  <div
                    v-for="s in filteredMfsSymbols"
                    :key="s.code"
                    class="mfs-dropdown-item"
                    :class="{ active: s.code === symbol }"
                    @click="switchSymbolTo(s.code)"
                  >
                    <div class="mfs-di-left">
                      <span class="mfs-di-name">{{ s.name }}</span>
                      <span class="mfs-di-code">{{ s.code }}</span>
                    </div>
                    <div class="mfs-di-right">
                      <span v-if="s.exchange" class="mfs-di-exch">{{ s.exchange }}</span>
                      <n-icon v-if="s.is_followed" :component="Star" :size="12" class="mfs-di-star" />
                    </div>
                  </div>
                </div>
              </div>
            </n-popover>

            <button
              type="button"
              class="mfs-nav-btn"
              title="下一个品种"
              aria-label="下一个品种"
              @click="switchSymbol(1)"
            >›</button>
          </div>

          <div class="mfs-header-center">
            <div class="mfs-price-block">
              <span class="mfs-price-val" :style="{ color: quoteColor }">
                {{ quotePrice != null ? quotePrice.toFixed(1) : '—' }}
              </span>
              <div class="mfs-price-changes">
                <span class="mfs-change-pct" :style="{ color: quoteColor }">
                  {{ fmtChange(snapshot?.change_pct) }}
                </span>
                <span v-if="quotePoints != null" class="mfs-change-pts" :style="{ color: quoteColor }">
                  {{ fmtSigned(quotePoints) }}
                </span>
              </div>
            </div>
            <div v-if="mobileMarketStats" class="mfs-stats-grid">
              <div class="mfs-stat-col">
                <div class="mfs-stat-item"><span class="lbl">今开</span><span class="val">{{ mobileMarketStats.open.toFixed(1) }}</span></div>
                <div class="mfs-stat-item"><span class="lbl">成交量</span><span class="val">{{ fmtVol(mobileMarketStats.volume) }}</span></div>
              </div>
              <div class="mfs-stat-col">
                <div class="mfs-stat-item"><span class="lbl">最高</span><span class="val is-up">{{ mobileMarketStats.high.toFixed(1) }}</span></div>
                <div class="mfs-stat-item"><span class="lbl">持仓</span><span class="val">{{ fmtVol(mobileMarketStats.openInterest) }}</span></div>
              </div>
              <div class="mfs-stat-col">
                <div class="mfs-stat-item"><span class="lbl">最低</span><span class="val is-down">{{ mobileMarketStats.low.toFixed(1) }}</span></div>
                <div class="mfs-stat-item">
                  <span class="lbl">日增仓</span>
                  <span class="val" :class="mobileDailyHoldDelta && mobileDailyHoldDelta > 0 ? 'is-up' : mobileDailyHoldDelta && mobileDailyHoldDelta < 0 ? 'is-down' : ''">
                    {{ mobileDailyHoldDelta != null ? fmtSigned(mobileDailyHoldDelta) : '—' }}
                  </span>
                </div>
              </div>
            </div>
          </div>

          <div class="mfs-header-right">
            <div class="mfs-header-tfs">
              <button
                type="button"
                class="mfs-htf-btn"
                :class="{ active: isIntradayMode }"
                @click="isIntradayMode = true"
              >
                分时
              </button>
              <button
                v-for="t in visibleTimeframes"
                :key="t"
                type="button"
                class="mfs-htf-btn"
                :class="{ active: !isIntradayMode && timeframe === t }"
                @click="isIntradayMode = false; timeframe = t"
              >
                {{ t === '1d' ? '日K' : t }}
              </button>
            </div>

            <button
              type="button"
              class="mfs-icon-btn mfs-close-btn"
              @click="exitMobileFullscreen"
              title="退出全屏"
            >
              <n-icon :component="X" :size="15" />
            </button>
          </div>
        </div>

        <!-- 移动端全屏形态与指标副栏：一分为二，左边K线详细数据，右边形态数据 -->
        <div v-if="isMobileFullscreen" class="mfs-subbar">
          <!-- 左半边：K线详细数据（时间、开高低收） -->
          <div class="mfs-sub-kline" :title="activeCandle?.isHover ? '光标所在K线' : '最新K线'">
            <span class="mfs-kd-time">{{ fmtCandleTime(activeCandle?.time) }}</span>
            <div class="mfs-kd-ohlc">
              <span class="mfs-kd-item"><span class="mfs-kd-lbl">开</span><b :class="activeCandle?.up ? 'c-up' : 'c-down'">{{ fmtCandlePrice(activeCandle?.open) }}</b></span>
              <span class="mfs-kd-item"><span class="mfs-kd-lbl">高</span><b :class="activeCandle?.up ? 'c-up' : 'c-down'">{{ fmtCandlePrice(activeCandle?.high) }}</b></span>
              <span class="mfs-kd-item"><span class="mfs-kd-lbl">低</span><b :class="activeCandle?.up ? 'c-up' : 'c-down'">{{ fmtCandlePrice(activeCandle?.low) }}</b></span>
              <span class="mfs-kd-item"><span class="mfs-kd-lbl">收</span><b :class="activeCandle?.up ? 'c-up' : 'c-down'">{{ fmtCandlePrice(activeCandle?.close) }}</b></span>
            </div>
          </div>

          <!-- 中间细微竖向分割线 -->
          <div class="mfs-sub-divider"></div>

          <!-- 右半边：形态数据与操作 -->
          <div class="mfs-sub-pattern">
            <template v-if="topActivePattern">
              <n-popover trigger="click" placement="bottom-start" class="mfs-patterns-popover">
                <template #trigger>
                  <div class="mfs-pat-chip" :class="topActivePattern.direction === 'up' ? 'is-up' : 'is-down'">
                    <span>{{ dirText(topActivePattern.direction) }}形态 {{ levelSuffix(topActivePattern.level) }}</span>
                    <n-icon :component="ChevronDown" :size="11" />
                  </div>
                </template>
                <div class="mfs-patterns-dropdown">
                  <div class="mfs-pats-header">当前活跃形态信号 ({{ signals.length }}) <SignalQualityControls v-model:sort="qualitySort" /></div>
                  <div
                    v-for="sig in signals"
                    :key="sig.number"
                    class="mfs-pat-item"
                    :class="{ 'is-hidden-item': isHidden(sig.number) }"
                  >
                    <div class="mfs-pi-info">
                      <span class="mfs-pi-dir" :class="sig.direction === 'up' ? 'badge-up' : 'badge-down'">
                        {{ dirText(sig.direction) }} {{ levelSuffix(sig.level) }}
                      </span>
                      <span class="mfs-pi-state" :class="stateType(sig.state)">● {{ sigLabel(sig.state) }}</span>
                      <span class="mfs-pi-score">评分 <b>{{ sig.score.toFixed(1) }}</b></span>
                      <SignalQuality :quality="sig.quality" :old-score="sig.score" :rr="sig.rr" />
                    </div>
                    <div class="mfs-pi-levels">
                      <span>入 <b>{{ sig.entry.toFixed(1) }}</b></span>
                      <span>损 <b>{{ sig.stop.toFixed(1) }}</b></span>
                      <span>标 <b>{{ sig.target.toFixed(1) }}</b></span>
                      <span>RR <b>{{ sig.rr.toFixed(1) }}</b></span>
                    </div>
                    <button
                      type="button"
                      class="mfs-pi-draw-btn"
                      :class="{ active: !isHidden(sig.number) }"
                      @click.stop="togglePattern(sig.number)"
                    >
                      <n-icon :component="isHidden(sig.number) ? EyeOff : Eye" :size="13" />
                      <span>{{ isHidden(sig.number) ? '未绘' : '已绘' }}</span>
                    </button>
                  </div>
                  <div v-if="recentHistorySignals.length" class="mfs-pats-sub-header">历史形态回溯</div>
                  <div
                    v-for="hs in recentHistorySignals.slice(0, 3)"
                    :key="hs.number"
                    class="mfs-pat-item is-history"
                  >
                    <div class="mfs-pi-info">
                      <span class="mfs-pi-dir" :class="hs.direction === 'up' ? 'badge-up' : 'badge-down'">
                        {{ dirText(hs.direction) }} {{ levelSuffix(hs.level) }}
                      </span>
                      <span class="mfs-pi-score">评分 {{ hs.score.toFixed(1) }}</span>
                    </div>
                    <button
                      type="button"
                      class="mfs-pi-draw-btn"
                      :class="{ active: isRecentShown(hs.number) }"
                      @click.stop="toggleRecentPattern(hs.number)"
                    >
                      <n-icon :component="isRecentShown(hs.number) ? Eye : EyeOff" :size="13" />
                      <span>{{ isRecentShown(hs.number) ? '已绘' : '绘制' }}</span>
                    </button>
                  </div>
                </div>
              </n-popover>

              <span class="mfs-sub-state" :class="stateType(topActivePattern.state)">
                ● {{ sigLabel(topActivePattern.state) }}
              </span>

              <div class="mfs-sub-levels">
                <span>入 <b>{{ topActivePattern.entry.toFixed(1) }}</b></span>
                <span>损 <b>{{ topActivePattern.stop.toFixed(1) }}</b></span>
                <span>标 <b>{{ topActivePattern.target.toFixed(1) }}</b></span>
                <span>RR <b>{{ topActivePattern.rr.toFixed(1) }}</b></span>
                <span>评分 <b>{{ topActivePattern.score.toFixed(1) }}</b></span>
                <span v-if="pwinFor(topActivePattern.number) != null">
                  胜率 <b>{{ (pwinFor(topActivePattern.number)! * 100).toFixed(0) }}%</b>
                </span>
              </div>
            </template>

            <!-- 若无活跃形态，但有单K异动 -->
            <template v-else-if="topSingleBar">
              <span class="mfs-singlebar-chip" :style="singleBarBadgeStyle(topSingleBar.kind)">
                单K · {{ topSingleBar.label }}
              </span>
              <span class="mfs-singlebar-desc">{{ singleBarTitle(topSingleBar) }}</span>
            </template>

            <!-- 若无活跃形态，有最近形态 -->
            <template v-else-if="topRecentPattern">
              <span class="mfs-recent-chip">最近形态</span>
              <span class="mfs-recent-dir" :class="topRecentPattern.direction === 'up' ? 'badge-up' : 'badge-down'">
                {{ dirText(topRecentPattern.direction) }} {{ levelSuffix(topRecentPattern.level) }}
              </span>
              <span class="mfs-sub-score">评分 <b>{{ topRecentPattern.score.toFixed(1) }}</b></span>
              <span class="mfs-recent-stat" :class="recentPatternStatus(topRecentPattern).cls">
                {{ recentPatternStatus(topRecentPattern).text }}
              </span>
            </template>

            <!-- 都无时显示多空趋势 -->
            <template v-else>
              <span class="mfs-sub-neutral">多空趋势</span>
              <span class="mfs-sub-tip">MA20 趋势跟踪 · 暂无活跃形态</span>
            </template>

            <div class="mfs-sub-actions">
              <button
                v-if="topActivePattern"
                type="button"
                class="mfs-sub-btn mfs-draw-eye"
                :class="{ 'is-hidden-eye': isHidden(topActivePattern.number) }"
                @click="togglePattern(topActivePattern.number)"
                :title="isHidden(topActivePattern.number) ? '开启图表绘制' : '关闭图表绘制'"
              >
                <n-icon :component="isHidden(topActivePattern.number) ? EyeOff : Eye" :size="14" />
              </button>
              <button
                v-else-if="topRecentPattern"
                type="button"
                class="mfs-sub-btn mfs-draw-eye"
                :class="{ 'is-hidden-eye': !isRecentShown(topRecentPattern.number) }"
                @click="toggleRecentPattern(topRecentPattern.number)"
                :title="isRecentShown(topRecentPattern.number) ? '关闭图表绘制' : '开启图表绘制'"
              >
                <n-icon :component="isRecentShown(topRecentPattern.number) ? Eye : EyeOff" :size="14" />
              </button>

              <n-popover trigger="click" placement="bottom-end">
                <template #trigger>
                  <button type="button" class="mfs-sub-btn" title="形态决策说明与指南">
                    <n-icon :component="Help" :size="14" />
                  </button>
                </template>
                <div class="mfs-tip-popover">
                  <div v-if="topActivePattern">
                    <div class="mfs-tip-title">{{ dirText(topActivePattern.direction) }}形态决策建议</div>
                    <div class="mfs-tip-desc">
                      {{ topActivePattern.state === 'triggered' ? '已触发突破入场位，严格按照止损点防守，关注目标位止盈。' : '形态预警中，密切关注价格是否有效突破入场价。' }}
                    </div>
                    <div v-if="quotePrice != null" class="mfs-tip-stop">
                      当前价距止损约 {{ Math.abs(quotePrice - topActivePattern.stop).toFixed(1) }} 点
                    </div>
                  </div>
                  <div v-else>
                    当前周期暂无活跃形态，可尝试切换其他分析周期（如 15m / 30m / 1h / 1d）观察。
                  </div>
                </div>
              </n-popover>
            </div>
          </div>
        </div>

        <!-- 移动端顶部信息与形态卡片（红框区域：支持滑动切换品种并防误触，非全屏时显示） -->
        <div
          v-if="isMobile && !isMobileFullscreen"
          class="mobile-summary-card"
          :class="{ 'is-swiping': isSwipingCard }"
          @touchstart.passive="handleCardTouchStart"
          @touchmove.passive="handleCardTouchMove"
          @touchend.passive="handleCardTouchEnd"
          @click.capture="handleCardClickCapture"
        >
          <!-- 第1行：品种导航与行情概览 -->
          <div class="msc-symbol-row">
            <div class="msc-sym-nav">
              <button
                type="button"
                class="msc-nav-arrow"
                title="上一个品种"
                aria-label="上一个品种"
                @click="switchSymbol(-1)"
              >‹</button>
              <div class="msc-sym-title" @click="showList = true">
                <span class="msc-sym-name">{{ currentSymbol?.name || symbol }}</span>
                <span class="msc-sym-code">{{ symbol }}</span>
                <span v-if="currentSymbol?.exchange" class="msc-sym-exch">{{ currentSymbol.exchange }}</span>
              </div>
              <button
                type="button"
                class="msc-nav-arrow"
                title="下一个品种"
                aria-label="下一个品种"
                @click="switchSymbol(1)"
              >›</button>
            </div>

            <div class="msc-quote-group">
              <span v-if="quotePrice !== null" class="msc-price" :style="{ color: quoteColor }">
                {{ quotePrice.toFixed(1) }}
              </span>
              <span
                v-if="snapshot?.change_pct != null"
                class="msc-change-pill"
                :style="{ color: quoteColor, background: quoteBg(snapshot.change_pct) }"
              >
                {{ fmtChange(snapshot.change_pct) }}
              </span>
              <span v-if="snapshot?.change_pct != null" class="msc-points" :style="{ color: quoteColor }">
                {{ fmtSigned(quotePoints) }}点
              </span>
            </div>
          </div>

          <!-- 第2行：最新活跃形态 / 单K异动 / 历史形态 -->
          <div
            v-if="topActivePattern"
            class="msc-pattern-row"
            :class="[topActivePattern.direction === 'up' ? 'is-up' : 'is-down']"
            @click="showMobileInfo = true"
          >
            <div class="msc-pat-left">
              <span class="msc-pat-dir" :class="topActivePattern.direction === 'up' ? 'badge-up' : 'badge-down'">
                {{ dirText(topActivePattern.direction) }} {{ levelSuffix(topActivePattern.level) }}
              </span>
              <span class="msc-pat-state" :class="stateType(topActivePattern.state)">
                ● {{ sigLabel(topActivePattern.state) }}
              </span>
              <span class="msc-pat-score">
                评分 <b>{{ topActivePattern.score.toFixed(1) }}</b>
              </span>
            </div>
            <div class="msc-pat-levels">
              <span>入 <b>{{ topActivePattern.entry.toFixed(1) }}</b></span>
              <span>损 <b>{{ topActivePattern.stop.toFixed(1) }}</b></span>
              <span>标 <b>{{ topActivePattern.target.toFixed(1) }}</b></span>
              <span>RR <b>{{ topActivePattern.rr.toFixed(1) }}</b></span>
            </div>
            <div class="msc-pat-more">
              <n-icon :component="ChevronRight" :size="14" />
            </div>
          </div>

          <!-- 若无活跃形态，但有单K异动 -->
          <div
            v-else-if="topSingleBar"
            class="msc-pattern-row msc-pattern-singlebar"
            @click="showMobileInfo = true"
          >
            <div class="msc-pat-left">
              <span class="msc-singlebar-badge" :style="singleBarBadgeStyle(topSingleBar.kind)">
                单K · {{ topSingleBar.label }}
              </span>
              <span class="msc-pat-hint">{{ singleBarTitle(topSingleBar) }}</span>
            </div>
            <div class="msc-pat-more">
              <n-icon :component="ChevronRight" :size="14" />
            </div>
          </div>

          <!-- 若无活跃形态及单K，显示最近历史形态（省略编号，展示状态与评分） -->
          <div
            v-else-if="topRecentPattern"
            class="msc-pattern-row msc-pattern-recent"
            @click="showMobileInfo = true"
          >
            <div class="msc-pat-left">
              <span class="msc-recent-tag">最近形态</span>
              <span class="msc-pat-dir" :class="topRecentPattern.direction === 'up' ? 'badge-up' : 'badge-down'">
                {{ dirText(topRecentPattern.direction) }} {{ levelSuffix(topRecentPattern.level) }}
              </span>
              <span class="msc-status-pill" :class="recentPatternStatus(topRecentPattern).cls">
                {{ recentPatternStatus(topRecentPattern).text }}
              </span>
            </div>
            <div class="msc-pat-right">
              <span class="msc-pat-score">
                评分 <b>{{ topRecentPattern.score.toFixed(1) }}</b>
              </span>
              <span v-if="topRecentPattern.warning_ts || topRecentPattern.trigger_ts" class="msc-pat-time">
                {{ fmtRecentTime(topRecentPattern.warning_ts || topRecentPattern.trigger_ts || '') }}
              </span>
              <n-icon :component="ChevronRight" :size="14" class="msc-pat-arrow" />
            </div>
          </div>

          <!-- 都无时显示暂无形态占位 -->
          <div
            v-else
            class="msc-pattern-row msc-pattern-empty"
            @click="showMobileInfo = true"
          >
            <span class="msc-empty-hint">当前暂无活跃形态信号</span>
            <span class="msc-view-all">查看全部形态 ›</span>
          </div>
        </div>

        <div v-if="!isIntradayMode && chartDataStatus" class="chart-update-status" role="status">
          {{ chartDataStatus }}
        </div>
        <div
          v-if="klinesStore.chartStatus !== 'tqsdk' || klinesStore.chartMessage"
          class="chart-data-notice"
          :class="{
            'is-warning': klinesStore.chartStatus === 'sina_mismatch' || klinesStore.chartStatus === 'sina_unverified',
            'is-info': klinesStore.chartStatus === 'sina_consistent',
            'is-pending': klinesStore.chartStatus === 'tqsdk_recovery_pending',
          }"
        >
          {{ klinesStore.chartMessage || '当前图表使用临时数据源，数据不会写入本地库或参与策略。' }}
        </div>
        <div class="chart-canvas-wrapper" :class="{ 'is-fullscreen-canvas': isMobileFullscreen }">
          <IntradayChart
            v-if="isIntradayMode && symbol"
            :symbol="symbol"
          />
          <KLineChart
            v-else-if="symbol && (displayRows.length || klinesStore.loading)"
            ref="chartRef"
            :symbol="symbol"
            :timeframe="timeframe"
            :rows="displayRows"
            :research-rows="klinesStore.rows"
            :research-can-switch-timeframe="true"
            :signals="visibleSignals"
            :show-extremes="showExtremes"
            :review-exit="reviewExit"
            :focus-ts="reviewFocusTs" :focus-key="reviewFocusKey"
            :trend-points="trendPoints"
            :single-bars="chartSingleBars"
            :manual-levels="visibleManualLevels"
            :is-mobile="isMobile"
            :is-fullscreen="isMobileFullscreen"
            @toggle-fullscreen="enterMobileFullscreen"
            @request-research-5m="timeframe = '5m'"
            @create-manual-level="handleCreateManualLevel"
            @update-manual-level="handleUpdateManualLevel"
            @preview-manual-level="handleManualLevelPreview"
            @manual-level-draw-mode="onManualLevelDrawMode"
            @crosshair-candle="handleCrosshairCandle"
            :loading="klinesStore.loading && !displayRows.length"
          />
          <div
            v-else-if="klinesStore.error"
            class="chart-empty chart-error-card"
          >
            <n-empty
              :description="`获取 [${symbol}] ${timeframe} K线失败: ${klinesStore.error}`"
            >
              <template #extra>
                <n-button type="primary" size="small" :loading="klinesStore.loading" @click="retryLoadKlines">
                  重新加载K线数据
                </n-button>
              </template>
            </n-empty>
          </div>
          <n-empty
            v-else-if="!klinesStore.loading"
            class="chart-empty"
            description="暂无K线数据，请先在列表页刷新数据"
          >
            <template #extra>
              <n-button type="default" size="small" :loading="klinesStore.loading" @click="retryLoadKlines">
                重新加载K线
              </n-button>
            </template>
          </n-empty>

        </div>

        <!-- 移动端专属多维决策看板（利用缩减K线空白腾出的约五分之一高度，整合形态决策、盘口行情与关键支撑压力；支持左右滑动切换品种） -->
        <div
          v-if="isMobile && !reviewMode && !isMobileFullscreen"
          class="mobile-decision-panel"
          :class="{ 'is-collapsed': mobilePanelCollapsed, 'is-swiping': isSwipingPanel }"
          @touchstart.passive="handlePanelTouchStart"
          @touchmove.passive="handlePanelTouchMove"
          @touchend.passive="handlePanelTouchEnd"
          @click.capture="handlePanelClickCapture"
        >
          <div class="mdp-header">
            <div class="mdp-tabs">
              <button
                type="button"
                class="mdp-tab"
                :class="{ active: mobilePanelTab === 'signal' }"
                @click="mobilePanelTab = 'signal'; mobilePanelCollapsed = false"
              >
                <span>信号决策</span>
                <span v-if="topActivePattern" class="mdp-tab-dot" />
              </button>
              <button
                type="button"
                class="mdp-tab"
                :class="{ active: mobilePanelTab === 'market' }"
                @click="mobilePanelTab = 'market'; mobilePanelCollapsed = false"
              >
                <span>行情盘口</span>
              </button>
              <button
                type="button"
                class="mdp-tab"
                :class="{ active: mobilePanelTab === 'levels' }"
                @click="mobilePanelTab = 'levels'; mobilePanelCollapsed = false"
              >
                <span>支撑压力</span>
                <span v-if="activeManualLevels.length" class="mdp-tab-badge">{{ activeManualLevels.length }}</span>
              </button>
            </div>
            <button
              type="button"
              class="mdp-collapse-btn"
              :title="mobilePanelCollapsed ? '展开决策看板' : '折叠看板以增加K线显示高度'"
              @click="mobilePanelCollapsed = !mobilePanelCollapsed"
            >
              <span class="mdp-collapse-icon">{{ mobilePanelCollapsed ? '▲' : '▼' }}</span>
              <span>{{ mobilePanelCollapsed ? '展开看板' : '收起' }}</span>
            </button>
          </div>

          <div v-show="!mobilePanelCollapsed" class="mdp-body">
            <!-- Tab 1: 信号决策 -->
            <div v-if="mobilePanelTab === 'signal'" class="mdp-content">
              <div
                v-if="topActivePattern"
                class="mdp-signal-box is-clickable"
                :title="isHidden(topActivePattern.number) ? '点击在K线图上绘制该形态' : '点击关闭该形态在K线图的绘制'"
                @click="togglePattern(topActivePattern.number)"
              >
                <div class="mdp-box-top">
                  <div class="mdp-box-title">
                    <span
                      class="mdp-badge"
                      :class="[
                        topActivePattern.direction === 'up' ? 'badge-up' : 'badge-down',
                        { 'is-hidden-badge': isHidden(topActivePattern.number) },
                      ]"
                    >
                      {{ dirText(topActivePattern.direction) }} {{ levelSuffix(topActivePattern.level) }}
                    </span>
                    <span class="mdp-state" :class="stateType(topActivePattern.state)">
                      ● {{ sigLabel(topActivePattern.state) }}
                    </span>
                    <span v-if="pwinFor(topActivePattern.number) != null" class="mdp-pwin">
                      胜率 <b>{{ (pwinFor(topActivePattern.number)! * 100).toFixed(0) }}%</b>
                    </span>
                    <span v-else class="mdp-score">
                      评分 <b>{{ topActivePattern.score.toFixed(1) }}</b>
                    </span>
                  </div>
                  <div class="mdp-box-actions">
                    <button
                      type="button"
                      class="mdp-draw-toggle"
                      :class="{ 'is-hidden': isHidden(topActivePattern.number) }"
                      :title="isHidden(topActivePattern.number) ? '点击在K线图上开启绘制' : '点击关闭在K线图上的绘制'"
                      @click.stop="togglePattern(topActivePattern.number)"
                    >
                      <n-icon :component="isHidden(topActivePattern.number) ? EyeOff : Eye" :size="15" />
                    </button>
                    <button type="button" class="mdp-more-link" @click.stop="showMobileInfo = true">
                      全部({{ signals.length }}) ›
                    </button>
                  </div>
                </div>
                <div class="mdp-grid-4">
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">入场点位</span>
                    <b class="mdp-cell-val">{{ topActivePattern.entry.toFixed(1) }}</b>
                  </div>
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">止损价</span>
                    <b class="mdp-cell-val is-stop">{{ topActivePattern.stop.toFixed(1) }}</b>
                  </div>
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">目标价</span>
                    <b class="mdp-cell-val is-target">{{ topActivePattern.target.toFixed(1) }}</b>
                  </div>
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">盈亏比(RR)</span>
                    <b class="mdp-cell-val is-rr">{{ topActivePattern.rr.toFixed(1) }}</b>
                  </div>
                </div>
                <div class="mdp-tip-row">
                  <span class="mdp-tip-icon">💡</span>
                  <span class="mdp-tip-text">
                    {{ topActivePattern.state === 'triggered' ? '已触发区间，注意防守止损位' : '预警跟踪中，等待突破确认入场' }}
                    <template v-if="quotePrice != null">
                      · 距止损约 {{ Math.abs(quotePrice - topActivePattern.stop).toFixed(1) }} 点
                    </template>
                  </span>
                </div>
              </div>

              <div
                v-else-if="topRecentPattern"
                class="mdp-signal-box is-clickable"
                :title="isRecentShown(topRecentPattern.number) ? '点击在K线图上关闭该形态绘制' : '点击在K线图上绘制该形态'"
                @click="toggleRecentPattern(topRecentPattern.number)"
              >
                <div class="mdp-box-top">
                  <div class="mdp-box-title">
                    <span
                      class="mdp-badge"
                      :class="[
                        topRecentPattern.direction === 'up' ? 'badge-up' : 'badge-down',
                        { 'is-hidden-badge': !isRecentShown(topRecentPattern.number) },
                      ]"
                    >
                      {{ dirText(topRecentPattern.direction) }} {{ levelSuffix(topRecentPattern.level) }}
                    </span>
                    <span class="mdp-state" :class="recentPatternStatus(topRecentPattern).cls">
                      ● {{ recentPatternStatus(topRecentPattern).text }}
                    </span>
                    <span class="mdp-score">
                      评分 <b>{{ topRecentPattern.score.toFixed(1) }}</b>
                    </span>
                  </div>
                  <div class="mdp-box-actions">
                    <button
                      type="button"
                      class="mdp-draw-toggle"
                      :class="{ 'is-hidden': !isRecentShown(topRecentPattern.number) }"
                      :title="isRecentShown(topRecentPattern.number) ? '点击在K线图上关闭该形态绘制' : '点击在K线图上绘制该形态'"
                      @click.stop="toggleRecentPattern(topRecentPattern.number)"
                    >
                      <n-icon :component="isRecentShown(topRecentPattern.number) ? Eye : EyeOff" :size="15" />
                    </button>
                    <button type="button" class="mdp-more-link" @click.stop="showMobileInfo = true">
                      形态详情 ›
                    </button>
                  </div>
                </div>
                <div class="mdp-grid-4">
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">入场点位</span>
                    <b class="mdp-cell-val">{{ topRecentPattern.entry.toFixed(1) }}</b>
                  </div>
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">止损价</span>
                    <b class="mdp-cell-val is-stop">{{ topRecentPattern.stop.toFixed(1) }}</b>
                  </div>
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">目标价</span>
                    <b class="mdp-cell-val is-target">{{ topRecentPattern.target.toFixed(1) }}</b>
                  </div>
                  <div class="mdp-cell">
                    <span class="mdp-cell-lbl">盈亏比(RR)</span>
                    <b class="mdp-cell-val is-rr">{{ topRecentPattern.rr.toFixed(1) }}</b>
                  </div>
                </div>
                <div class="mdp-tip-row">
                  <span class="mdp-tip-icon">🕒</span>
                  <span class="mdp-tip-text">
                    历史形态 · {{ topRecentPattern.outcome === 'win' ? '已止盈' : topRecentPattern.outcome === 'loss' ? '已止损' : '已结束' }}
                    <template v-if="topRecentPattern.warning_ts || topRecentPattern.trigger_ts">
                      · {{ fmtRecentTime(topRecentPattern.warning_ts || topRecentPattern.trigger_ts || '') }}
                    </template>
                  </span>
                </div>
              </div>

              <div v-else-if="topSingleBar" class="mdp-signal-box">
                <div class="mdp-box-top">
                  <span class="mdp-badge is-singlebar" :style="singleBarBadgeStyle(topSingleBar.kind)">
                    单K · {{ topSingleBar.label }}
                  </span>
                  <button type="button" class="mdp-more-link" @click="showMobileInfo = true">
                    形态详情 ›
                  </button>
                </div>
                <div class="mdp-singlebar-desc">{{ singleBarTitle(topSingleBar) }}</div>
              </div>

              <div v-else class="mdp-empty-box">
                <span class="mdp-empty-text">当前暂无活跃形态，系统实时多周期自动扫描中</span>
                <button type="button" class="mdp-empty-btn" @click="showMobileInfo = true">查看历史形态</button>
              </div>
            </div>

            <!-- Tab 2: 行情盘口 -->
            <div v-else-if="mobilePanelTab === 'market'" class="mdp-content">
              <div v-if="mobileMarketStats" class="mdp-market-grid">
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">今开</span>
                  <span class="mkt-val">{{ mobileMarketStats.open.toFixed(1) }}</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">最高</span>
                  <span class="mkt-val is-up">{{ mobileMarketStats.high.toFixed(1) }}</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">最低</span>
                  <span class="mkt-val is-down">{{ mobileMarketStats.low.toFixed(1) }}</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">昨收</span>
                  <span class="mkt-val">{{ mobileMarketStats.prevClose }}</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">最新价</span>
                  <span class="mkt-val" :style="{ color: quoteColor }">{{ quotePrice != null ? quotePrice.toFixed(1) : '—' }}</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">日内振幅</span>
                  <span class="mkt-val">{{ mobileMarketStats.amplitude }}%</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">成交量</span>
                  <span class="mkt-val">{{ mobileMarketStats.volume ?? '—' }}</span>
                </div>
                <div class="mdp-mkt-item">
                  <span class="mkt-lbl">持仓量</span>
                  <span class="mkt-val">{{ mobileMarketStats.openInterest ?? '—' }}</span>
                </div>
              </div>
            </div>

            <!-- Tab 3: 支撑压力 -->
            <div v-else class="mdp-content">
              <div v-if="mobileNearestLevels.length" class="mdp-levels-list">
                <div v-for="l in mobileNearestLevels" :key="l.id" class="mdp-level-row">
                  <div class="mdp-lvl-left">
                    <span class="mdp-lvl-badge" :class="l.role === 'support' ? 'is-sup' : 'is-res'">
                      {{ l.roleText }}
                    </span>
                    <span class="mdp-lvl-name">#K{{ l.id }} {{ l.name }}</span>
                    <span class="mdp-lvl-zone">{{ l.zone }}</span>
                  </div>
                  <div class="mdp-lvl-right" :class="l.diff >= 0 ? 'is-above' : 'is-below'">
                    {{ l.diff >= 0 ? '高于现价' : '低于现价' }} {{ Math.abs(l.diff).toFixed(1) }}点
                  </div>
                </div>
              </div>
              <div v-else class="mdp-empty-box">
                <span class="mdp-empty-text">当前周期暂未绘制关键区域</span>
                <button type="button" class="mdp-empty-btn" @click="toggleManualLevelDraw">新建关键区域</button>
              </div>
            </div>
          </div>
        </div>


      </div>

      <div
        v-if="!isMobile || showMobileInfo"
        class="info-col"
        :class="{ 'is-mobile-drawer': isMobile }"
      >
        <div v-if="isMobile" class="drawer-header">
          <span class="drawer-title">形态与信息</span>
          <button
            type="button"
            class="drawer-close-btn"
            title="关闭"
            @click="showMobileInfo = false"
          >
            <n-icon :component="X" />
          </button>
        </div>
        <div class="info-card">
          <div class="info-head">
            <div class="info-head-left">
              <span class="info-symbol">{{ symbol }}</span>
              <span v-if="currentSymbol?.name && currentSymbol.name !== symbol" class="info-name">
                {{ currentSymbol.name }}
              </span>
            </div>
            <span class="info-exchange">{{ currentSymbol?.exchange || '—' }}</span>
          </div>
          <div class="info-quote">
            <div class="info-quote-item">
              <span class="info-latest-label">最新价</span>
              <span class="info-latest-value" :style="{ color: quoteColor }">
                {{ fmtPrice(quotePrice) }}
              </span>
            </div>
            <div v-if="snapshot?.change_pct != null" class="info-quote-item">
              <span class="info-latest-label">涨跌点</span>
              <span class="info-points" :style="{ color: quoteColor }">
                {{ fmtSigned(quotePoints) }}点
              </span>
            </div>
            <div v-if="snapshot?.change_pct != null" class="info-quote-item">
              <span class="info-latest-label">涨跌幅</span>
              <span
                class="info-change"
                :style="{ color: quoteColor, background: quoteBg(snapshot.change_pct) }"
              >
                {{ fmtChange(snapshot.change_pct) }}
              </span>
            </div>
          </div>
        </div>

        <div v-if="reviewMode" class="patterns-card review-card">
          <div class="patterns-title">评分复盘（{{ reviewTotal }}）<button class="review-filter-toggle" @click="reviewFiltersOpen = !reviewFiltersOpen">{{ reviewFiltersOpen ? '收起筛选' : '筛选 / 排序' }}</button></div>
          <ReviewFilters v-if="reviewFiltersOpen" compact :filters="chartReviewFilters" :symbols="chartReviewSymbolOptions" @change="updateChartReviewFilters" @reset="updateChartReviewFilters(defaultReviewFilters())" />
          <div v-if="reviewListFilters?.pageOffset != null" class="review-page-controls"><button :disabled="reviewOffset === 0 || reviewLoading" @click="changeReviewPage(-1)">上一页</button><span>{{ reviewOffset + 1 }}—{{ Math.min(reviewOffset + reviewRows.length, reviewTotal) }} / {{ reviewTotal }}</span><button :disabled="reviewOffset + reviewRows.length >= reviewTotal || reviewLoading" @click="changeReviewPage(1)">下一页</button></div>
          <n-scrollbar style="flex: 1">
            <div v-if="reviewLoading" class="patterns-empty">正在加载信号明细...</div>
            <div v-else-if="reviewRows.length" class="review-list">
              <div
                v-for="row in displayedReviewRows"
                :key="row.event_id"
                class="review-row"
                :class="[
                  row.direction === 'up' ? 'is-up' : 'is-down',
                  {
                    'is-active': row.event_id === reviewSignalId,
                    'is-hidden': isReviewHidden(row.event_id),
                  },
                ]"
                :title="
                  row.event_id === reviewSignalId
                    ? isReviewHidden(row.event_id)
                      ? '点击显示该信号绘制'
                      : '点击隐藏该信号绘制'
                    : '点击查看该信号'
                "
                @click="toggleReviewSignal(row)"
              >
                <div class="rv-head">
                  <span class="rv-id">#{{ row.event_id }}</span>
                  <span class="rv-symbol">{{ row.symbol }}</span>
                  <span class="rv-badge">
                    {{ dirText(row.direction) }} {{ levelSuffix(row.level) }}
                  </span>
                  <span class="rv-grade">{{ row.grade }}</span>
                  <span class="rv-warning">{{ warningKindText(row.warning_kind) }}</span>
                  <span class="rv-score">
                    <b>{{ row.entry_score.toFixed(2) }}</b>
                    <em>评分</em>
                  </span>
                  <span
                    v-if="row.event_id === reviewSignalId"
                    class="rv-eye"
                    :title="isReviewHidden(row.event_id) ? '点击显示该信号绘制' : '点击隐藏该信号绘制'"
                  >
                    <n-icon
                      :component="isReviewHidden(row.event_id) ? EyeOff : Eye"
                      :size="14"
                      :color="isReviewHidden(row.event_id) ? '#94a3b8' : '#f97316'"
                    />
                  </span>
                </div>

                <div class="rv-new-scores"><span>v2综合 <b>{{ reviewScore(row, 'quality_v2')?.toFixed(1) ?? '—' }}</b></span><span>v2形态 {{ reviewScore(row, 'morphology_v2')?.toFixed(1) ?? '—' }}</span><span>v1综合 {{ reviewScore(row, 'quality_v1')?.toFixed(1) ?? '—' }}</span></div>
                <details v-if="row.event_id === reviewSignalId" @click.stop><summary class="rv-score-expand">评分拆解与形态证据</summary><ReviewScoreDetail :row="row" /></details>
                <div class="rv-meta">
                  <span class="rv-time" :title="row.warning_ts">预警 {{ fmtRecentTime(row.warning_ts) }}</span>
                  <span class="rv-outcome" :class="reviewOutcome(row).cls">
                    {{ reviewOutcome(row).text }}
                  </span>
                  <span class="rv-exit">{{ reviewExitLabel[row.exit_reason] ?? row.exit_reason }}</span>
                </div>
                <div class="rv-user">
                  <!-- 第一行：开仓状态 + 批注数量 -->
                  <div class="rv-ann-header">
    <span
        class="rv-opened"
        :class="{
        'is-open': row.opened === true,
        'is-skip': row.opened === false
      }"
    >
      {{ row.opened == null ? '开仓未记录' : row.opened ? '已按建议开仓' : '未开仓' }}
    </span>

                    <span
                        v-if="row.annotations?.length"
                        class="rv-ann-count"
                    >
      共 {{ row.annotations.length }} 条批注
    </span>
                  </div>

                  <!-- 第二行开始：具体批注 -->
                  <div
                      v-if="row.annotations?.length"
                      class="rv-ann"
                  >
                    <div
                        v-for="(annotation, index) in row.annotations"
                        :key="index"
                        class="rv-ann-item"
                    >
      <span class="rv-ann-index">
        {{ index + 1 }}.
      </span>

                      <span class="rv-ann-content">
        {{ annotation.content }}
      </span>

                      <span class="rv-ann-time">
        {{ annotation.created_at }}
      </span>
                    </div>
                  </div>
                </div>
                <div class="rv-grid">
                  <div class="rv-item">
                    <span>预警时间</span>
                    <b>{{ fmtRecentTime(row.warning_ts) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>60m趋势</span>
                    <b :class="trendClass(parseTrendDims(row.entry_score_dims).state)">{{ trendText(parseTrendDims(row.entry_score_dims).state) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>触发时间</span>
                    <b>{{ row.trigger_ts ? fmtRecentTime(row.trigger_ts) : '—' }}</b>
                  </div>
                  <div class="rv-item">
                    <span>入场</span>
                    <b>{{ row.entry.toFixed(1) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>止损</span>
                    <b>{{ row.stop.toFixed(1) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>目标</span>
                    <b>{{ row.target.toFixed(1) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>RR</span>
                    <b>{{ row.rr.toFixed(2) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>触发价</span>
                    <b>{{ row.trigger_price == null ? '—' : row.trigger_price.toFixed(1) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>追价深度</span>
                    <b>{{ row.overshoot_r == null ? '—' : `${row.overshoot_r.toFixed(2)}R` }}</b>
                  </div>
                  <div class="rv-item">
                    <span>触发量能</span>
                    <b>{{ rvMult(row.trigger_volume_ratio) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>持仓评分</span>
                    <b>{{ rvNum(row.hold_score) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>出场价</span>
                    <b>{{ row.exit_price == null ? '—' : row.exit_price.toFixed(1) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>R</span>
                    <b :class="rvRClass(row.r_multiple)">{{ fmtR(row.r_multiple) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>MFE</span>
                    <b :class="rvRClass(row.mfe_r)">{{ rvNum(row.mfe_r) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>MAE</span>
                    <b :class="rvRClass(row.mae_r)">{{ rvNum(row.mae_r) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>K线</span>
                    <b>{{ row.bars_held ?? '—' }}</b>
                  </div>
                  <div class="rv-item">
                    <span>净R</span>
                    <b :class="rvRClass(row.net_r)">{{ fmtR(row.net_r) }}</b>
                  </div>
                  <div class="rv-section">ABC结构</div>
                  <div class="rv-item">
                    <span>A的q</span>
                    <b :class="rvQClass(row.a_q)">{{ rvNum(row.a_q, 3) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A净幅度</span>
                    <b :title="rvNetTitle(row)">{{ rvNetMove(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A跳空</span>
                    <b>{{ rvGapDetail(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A幅度ATR</span>
                    <b>{{ rvAtrRatio(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A速度</span>
                    <b>{{ rvLegPerBar(row.a_net_move, row.a_bars) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A速度ATR</span>
                    <b>{{ rvLegAtr(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>B速度</span>
                    <b>{{ rvLegPerBar(row.b_move, row.b_bars) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A过长</span>
                    <b>{{ rvBool(row.a_too_long) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>B过长</span>
                    <b>{{ rvBool(row.b_too_long) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>B过快</span>
                    <b>{{ rvBool(row.b_fast) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>B弱化</span>
                    <b>{{ rvWeakening(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A质量</span>
                    <b :class="rvDimClass(rvDims(row).dimA)">{{ rvNum(rvDims(row).dimA) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>B质量</span>
                    <b :class="rvDimClass(rvDims(row).dimB)">{{ rvNum(rvDims(row).dimB) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>预警质量</span>
                    <b :class="rvDimClass(rvDims(row).dimWarning)">{{ rvNum(rvDims(row).dimWarning) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>A段</span>
                    <b>{{ row.a_move == null ? '—' : `${row.a_move.toFixed(1)}点/${row.a_bars ?? '?'}根` }}</b>
                  </div>
                  <div class="rv-item">
                    <span>B段</span>
                    <b>{{ row.b_move == null ? '—' : `${row.b_move.toFixed(1)}点/${row.b_bars ?? '?'}根` }}</b>
                  </div>
                  <div class="rv-item">
                    <span>回撤</span>
                    <b>{{ row.retracement == null ? '—' : `${(row.retracement * 100).toFixed(1)}%` }}</b>
                  </div>
                  <div class="rv-item">
                    <span>b/a速度</span>
                    <b>{{ rvSpeed(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>根数比</span>
                    <b>{{ rvBarRatio(row) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>换月</span>
                    <b>{{ rvBool(row.rollover_crossed) }}</b>
                  </div>
                  <div class="rv-item">
                    <span>缺口</span>
                    <b>{{ rvGap(row) }}</b>
                  </div>
                </div>
              </div>
            </div>
            <div v-else class="patterns-empty">当前筛选下暂无信号</div>
          </n-scrollbar>
        </div>

        <div v-else class="patterns-card">
          <div class="patterns-title">活跃信号（{{ signals.length }}）<SignalQualityControls v-model:sort="qualitySort" /></div>
          <n-scrollbar style="flex: 1">
            <div v-if="signals.length" class="patterns-list">
              <div
                v-for="s in signals"
                :key="s.number"
                class="pattern-card"
                :class="[
                  s.direction === 'up' ? 'is-up' : 'is-down',
                  { 'is-active': s.active, 'is-hidden': isHidden(s.number) },
                ]"
                :title="isHidden(s.number) ? '点击在K线图上显示该形态' : '点击在K线图上隐藏该形态'"
                @click="togglePattern(s.number)"
              >
                <div class="pc-head">
                  <div class="pc-badges">
                    <span class="pc-num">#{{ s.number }}</span>
                    <span class="pc-dir">{{ dirText(s.direction) }} {{ levelSuffix(s.level) }}</span>
                    <span class="pc-grade">{{ s.grade }}</span>
                    <span class="pc-warning">{{ warningKindText(s.warning_kind) }}</span>
                    <span v-if="s.trend_state" class="pc-trend" :class="trendClass(s.trend_state)" :title="s.trend_state || ''">{{ trendText(s.trend_state) }}<em v-if="s.trend_bonus"> {{ trendBonusText(s) }}</em></span>
                  </div>
                  <n-icon
                  :component="isHidden(s.number) ? EyeOff : Eye"
                  size="17"
                  :color="isHidden(s.number) ? '#cbd5e1' : '#94a3b8'"
                  style="margin-top: 2px"
                />
                <div class="pc-score">
                    <span class="pc-score-num">{{ s.score.toFixed(2) }}</span>
                    <span class="pc-score-label">评分</span>
                  </div>
                </div>

                <SignalQuality :quality="s.quality" :old-score="s.score" :rr="s.rr" />
                <div class="pc-state" :class="stateType(s.state)">
                  <span class="dot"></span>{{ sigLabel(s.state) }}
                </div>

                <div v-if="pwinFor(s.number) != null" class="pc-v2-pwin">
                  <span>净盈利概率</span>
                  <b>{{ (pwinFor(s.number)! * 100).toFixed(1) }}%</b>
                </div>
                <div v-else class="pc-v2-pwin"><span>暂无经验证概率</span></div>

                <div class="pc-history">
                  <span class="pc-history-label">预警</span>
                  <span>{{ s.warning_ts ? fmtRecentTime(s.warning_ts) : '—' }}</span>
                  <span v-if="s.trigger_ts" class="pc-history-label"> / 触发</span>
                  <span v-if="s.trigger_ts">{{ fmtRecentTime(s.trigger_ts) }}</span>
                </div>

                <div v-if="s.trigger_ts" class="pc-vol" :class="volStatusClass(s)">
                  <span>触发量能</span>
                  <b v-if="s.vol_ratio != null">{{ s.vol_ratio.toFixed(2) }}×</b>
                  <em>{{ volStatusText(s) }}</em>
                </div>

                <div v-if="s.trigger_ts" class="pc-vol pc-overshoot" :class="overshootStatusClass(s)">
                  <span>追价深度</span>
                  <b v-if="s.trigger_overshoot_r != null">{{ s.trigger_overshoot_r.toFixed(2) }}R</b>
                  <em>{{ overshootStatusText(s) }}</em>
                </div>

                <div class="pc-prices">
                  <div class="pc-price">
                    <span>入场</span>
                    <b>{{ s.entry.toFixed(1) }}</b>
                  </div>
                  <div class="pc-price">
                    <span>止损</span>
                    <b>{{ s.stop.toFixed(1) }}</b>
                    <em class="pc-delta is-stop">{{ fmtDelta(s.stop - s.entry) }}点</em>
                  </div>
                  <div class="pc-price">
                    <span>目标</span>
                    <b>{{ s.target.toFixed(1) }}</b>
                    <em class="pc-delta is-target">{{ fmtDelta(s.target - s.entry) }}点</em>
                  </div>
                  <div class="pc-price">
                    <span>RR</span>
                    <b>{{ s.rr.toFixed(2) }}</b>
                  </div>
                </div>

                <div class="pc-legs">
                  <span>a段 {{ s.a_bars }}根 / {{ s.a_move.toFixed(1) }}点</span>
                  <span>b段 {{ s.b_bars }}根 / {{ s.b_move.toFixed(1) }}点</span>
                  <span>回撤 {{ (s.retracement * 100).toFixed(1) }}%</span>
                </div>

                <div class="pc-note">{{ s.note }}</div>
                <SignalNotes :event-id="s.number" />
              </div>
            </div>
            <div v-else class="patterns-empty">当前品种暂无活跃信号</div>

            <div class="patterns-title recent-title">最近5个信号（{{ recentHistorySignals.length }}）</div>
            <div v-if="recentLoading" class="patterns-empty">正在加载历史形态...</div>
            <div v-else-if="recentHistorySignals.length" class="patterns-list recent-list">
              <div
                v-for="r in recentHistorySignals"
                :key="`recent-${r.number}`"
                class="pattern-card is-recent"
                :class="[
                  r.direction === 'up' ? 'is-up' : 'is-down',
                  { 'is-hidden': !isRecentShown(r.number) },
                ]"
                :title="
                  isRecentShown(r.number)
                    ? '点击在K线图上隐藏该形态'
                    : '点击在K线图上显示该形态'
                "
                @click="toggleRecentPattern(r.number)"
              >
                <div class="pc-head">
                  <div class="pc-badges">
                    <span class="pc-num">#{{ r.number }}</span>
                    <span class="pc-dir">{{ dirText(r.direction) }} {{ levelSuffix(r.level) }}</span>
                    <span class="pc-grade">{{ r.grade }}</span>
                    <span class="pc-warning">{{ warningKindText(r.warning_kind) }}</span>
                    <span v-if="r.trend_state" class="pc-trend" :class="trendClass(r.trend_state)" :title="r.trend_state || ''">{{ trendText(r.trend_state) }}<em v-if="r.trend_bonus"> {{ trendBonusText(r) }}</em></span>
                  </div>
                  <n-icon
                    :component="isRecentShown(r.number) ? Eye : EyeOff"
                    size="17"
                    :color="isRecentShown(r.number) ? '#1677ff' : '#94a3b8'"
                    style="margin-top: 2px"
                  />
                  <div class="pc-score">
                    <span class="pc-score-num">{{ r.score.toFixed(2) }}</span>
                    <span class="pc-score-label">评分</span>
                  </div>
                </div>

                <SignalQuality :quality="r.quality" :old-score="r.score" :rr="r.rr" />
                <div class="pc-state" :class="stateType(r.state)">
                  <span class="dot"></span>{{ sigLabel(r.state) }}
                  <span v-if="r.trigger_ts" class="pc-state-time">{{ fmtRecentTime(r.trigger_ts) }}</span>
                </div>

                <div v-if="pwinFor(r.number) != null" class="pc-v2-pwin">
                  <span>净盈利概率</span>
                  <b>{{ (pwinFor(r.number)! * 100).toFixed(1) }}%</b>
                </div>
                <div v-else class="pc-v2-pwin"><span>暂无经验证概率</span></div>

                <div class="pc-history">
                  <span class="pc-history-label">预警</span>
                  <span>{{ r.warning_ts ? fmtRecentTime(r.warning_ts) : '—' }}</span>
                  <span v-if="r.trigger_ts" class="pc-history-label"> / 触发</span>
                  <span v-if="r.trigger_ts">{{ fmtRecentTime(r.trigger_ts) }}</span>
                </div>

                <div class="pc-prices">
                  <div class="pc-price">
                    <span>入场</span>
                    <b>{{ r.entry.toFixed(1) }}</b>
                  </div>
                  <div class="pc-price">
                    <span>止损</span>
                    <b>{{ r.stop.toFixed(1) }}</b>
                    <em class="pc-delta is-stop">{{ fmtDelta(r.stop - r.entry) }}点</em>
                  </div>
                  <div class="pc-price">
                    <span>目标</span>
                    <b>{{ r.target.toFixed(1) }}</b>
                    <em class="pc-delta is-target">{{ fmtDelta(r.target - r.entry) }}点</em>
                  </div>
                  <div class="pc-price">
                    <span>RR</span>
                    <b>{{ r.rr.toFixed(2) }}</b>
                  </div>
                </div>

                <div class="pc-legs">
                  <span>a段 {{ r.a_bars }}根 / {{ r.a_move.toFixed(1) }}点</span>
                  <span>b段 {{ r.b_bars }}根 / {{ r.b_move.toFixed(1) }}点</span>
                  <span>回撤 {{ (r.retracement * 100).toFixed(1) }}%</span>
                </div>
                <SignalNotes :event-id="r.number" />
              </div>
            </div>
            <div v-else class="patterns-empty">该品种暂无历史形态</div>

            <div v-if="manualLevels.length" class="patterns-title recent-title">关键区域（{{ manualLevels.length }}）</div>
            <div v-if="manualLevels.length" class="patterns-list">
              <div
                v-for="level in activeManualLevels"
                :key="`manual-${level.id}`"
                class="pattern-card manual-pattern-card"
                :class="[
                  manualLevelEffectiveRole(level) === 'support' ? 'manual-role-support' : manualLevelEffectiveRole(level) === 'resistance' ? 'manual-role-resistance' : 'manual-role-unknown',
                  { 'is-paused': !level.monitor_enabled, 'is-hidden': isManualLevelHidden(level.id) },
                ]"
                :title="isManualLevelHidden(level.id) ? '点击在K线图上显示该关键区域' : '点击在K线图上隐藏该关键区域'"
                @click="toggleManualLevelVisibility(level.id)"
              >
                <div class="pc-head">
                  <div class="pc-badges">
                    <span class="pc-num">#K{{ level.id }}</span>
                    <span v-if="manualLevelDisplayName(level.name) !== '关键区域'" class="pc-dir">{{ manualLevelDisplayName(level.name) }}</span>
                    <span class="pc-grade">{{ manualLevelRoleText(manualLevelEffectiveRole(level)) }}</span>
                    <span class="pc-warning">{{ level.monitor_enabled ? '监控中' : '已暂停' }}</span>
                  </div>
                  <n-icon
                    :component="isManualLevelHidden(level.id) ? EyeOff : Eye"
                    size="17"
                    :color="isManualLevelHidden(level.id) ? '#cbd5e1' : '#94a3b8'"
                    style="margin-top: 2px"
                  />
                </div>

                <div class="pc-state" :class="manualLevelStateType(level.current_phase)">
                  <span class="dot"></span>{{ manualLevelPhaseDisplay(level) }}
                </div>

                <div v-if="manualAlertForLevel(level.id)" class="pc-manual-event" :title="manualAlertTitle(manualAlertForLevel(level.id)!)">
                  <span class="pc-manual-event-badge">{{ manualLevelEventLabel(manualAlertForLevel(level.id)!.event_type) }}</span>
                  <span>{{ manualLevelPhaseLabel(manualAlertForLevel(level.id)!.phase) }}</span>
                  <span v-if="manualAlertForLevel(level.id)!.price != null">价 {{ manualAlertForLevel(level.id)!.price!.toFixed(1) }}</span>
                  <span class="pc-manual-event-time">{{ manualAlertForLevel(level.id)!.bar_ts || '最新事件' }}</span>
                </div>
                <div v-if="manualAlertForLevel(level.id)" class="pc-manual-event-reason">{{ manualAlertForLevel(level.id)!.reason }}</div>

                <div class="pc-history">
                  <span class="pc-history-label">区域</span>
                  <span>{{ level.zone_low.toFixed(2) }}–{{ level.zone_high.toFixed(2) }}</span>
                  <span class="pc-history-label manual-history-role">角色</span>
                  <span>{{ manualLevelRoleText(manualLevelEffectiveRole(level)) }}</span>
                  <select
                    class="manual-role-select"
                    :value="level.role_override === 'support' || level.role_override === 'resistance' ? level.role_override : 'auto'"
                    aria-label="关键区域角色识别方式"
                    @click.stop
                    @change.stop="changeManualLevelRole(level, $event)"
                  >
                    <option value="auto">自动识别</option>
                    <option value="support">支撑</option>
                    <option value="resistance">压力</option>
                  </select>
                </div>

                <div class="pc-prices manual-level-prices">
                  <div class="pc-price">
                    <span>区域低</span>
                    <b>{{ level.zone_low.toFixed(2) }}</b>
                  </div>
                  <div class="pc-price">
                    <span>区域高</span>
                    <b>{{ level.zone_high.toFixed(2) }}</b>
                  </div>
                  <div class="pc-price">
                    <span>判定方式</span>
                    <b>{{ manualLevelOverrideText(level.role_override) }}</b>
                  </div>
                  <div class="pc-price">
                    <span>监控</span>
                    <b>{{ level.monitor_enabled ? '开启' : '暂停' }}</b>
                  </div>
                </div>

                <div v-if="editingManualLevelId === level.id && manualLevelDraft" class="manual-level-edit" @click.stop>
                  <input v-model="manualLevelDraft.name" class="manual-level-input manual-level-input-wide" placeholder="价位名称" />
                  <div class="manual-level-edit-grid">
                    <label>区域低<input v-model.number="manualLevelDraft.zone_low" type="number" step="0.01" @blur="normalizeManualLevelDraft" /></label>
                    <label>区域高<input v-model.number="manualLevelDraft.zone_high" type="number" step="0.01" @blur="normalizeManualLevelDraft" /></label>
                  </div>
                  <div class="manual-level-actions">
                    <button type="button" @click.stop="saveEditManualLevel">保存</button>
                    <button type="button" @click.stop="cancelEditManualLevel">取消</button>
                  </div>
                </div>

                <div class="pc-note manual-level-note">{{ level.start_ts }} · {{ manualLevelPhaseDisplay(level) }}</div>
                <div class="manual-level-actions pc-actions">
                  <button type="button" @click.stop="editManualLevel(level)">编辑</button>
                  <button type="button" @click.stop="toggleManualLevel(level)">{{ level.monitor_enabled ? '暂停' : '监控' }}</button>
                  <button type="button" @click.stop="archiveManualLevel(level)">归档</button>
                  <button type="button" @click.stop="deleteManualLevel(level)">删除</button>
                </div>
              </div>

              <div
                v-for="level in recentManualLevels"
                :key="`recent-manual-${level.id}`"
                class="pattern-card manual-pattern-card is-recent"
                :class="[
                  manualLevelEffectiveRole(level) === 'support' ? 'manual-role-support' : manualLevelEffectiveRole(level) === 'resistance' ? 'manual-role-resistance' : 'manual-role-unknown',
                  { 'is-paused': !level.monitor_enabled, 'is-hidden': isManualLevelHidden(level.id) },
                ]"
                :title="isManualLevelHidden(level.id) ? '点击在K线图上显示该关键区域' : '点击在K线图上隐藏该关键区域'"
                @click="toggleManualLevelVisibility(level.id)"
              >
                <div class="pc-head">
                  <div class="pc-badges">
                    <span class="pc-num">#K{{ level.id }}</span>
                    <span v-if="manualLevelDisplayName(level.name) !== '关键区域'" class="pc-dir">{{ manualLevelDisplayName(level.name) }}</span>
                    <span class="pc-grade">{{ manualLevelRoleText(manualLevelEffectiveRole(level)) }}</span>
                    <span class="pc-warning">{{ level.monitor_enabled ? '监控中' : '已暂停' }}</span>
                  </div>
                  <n-icon
                    :component="isManualLevelHidden(level.id) ? EyeOff : Eye"
                    size="17"
                    :color="isManualLevelHidden(level.id) ? '#cbd5e1' : '#94a3b8'"
                    style="margin-top: 2px"
                  />
                </div>

                <div class="pc-state" :class="manualLevelStateType(level.current_phase)">
                  <span class="dot"></span>{{ manualLevelPhaseDisplay(level) }}
                </div>

                <div v-if="manualAlertForLevel(level.id)" class="pc-manual-event" :title="manualAlertTitle(manualAlertForLevel(level.id)!)">
                  <span class="pc-manual-event-badge">{{ manualLevelEventLabel(manualAlertForLevel(level.id)!.event_type) }}</span>
                  <span>{{ manualLevelPhaseLabel(manualAlertForLevel(level.id)!.phase) }}</span>
                  <span v-if="manualAlertForLevel(level.id)!.price != null">价 {{ manualAlertForLevel(level.id)!.price!.toFixed(1) }}</span>
                  <span class="pc-manual-event-time">{{ manualAlertForLevel(level.id)!.bar_ts || '最新事件' }}</span>
                </div>
                <div v-if="manualAlertForLevel(level.id)" class="pc-manual-event-reason">{{ manualAlertForLevel(level.id)!.reason }}</div>

                <div class="pc-history">
                  <span class="pc-history-label">区域</span>
                  <span>{{ level.zone_low.toFixed(2) }}–{{ level.zone_high.toFixed(2) }}</span>
                  <span class="pc-history-label manual-history-role">角色</span>
                  <span>{{ manualLevelRoleText(manualLevelEffectiveRole(level)) }}</span>
                  <select
                    class="manual-role-select"
                    :value="level.role_override === 'support' || level.role_override === 'resistance' ? level.role_override : 'auto'"
                    aria-label="关键区域角色识别方式"
                    @click.stop
                    @change.stop="changeManualLevelRole(level, $event)"
                  >
                    <option value="auto">自动识别</option>
                    <option value="support">支撑</option>
                    <option value="resistance">压力</option>
                  </select>
                </div>

                <div class="pc-prices manual-level-prices">
                  <div class="pc-price"><span>区域低</span><b>{{ level.zone_low.toFixed(2) }}</b></div>
                  <div class="pc-price"><span>区域高</span><b>{{ level.zone_high.toFixed(2) }}</b></div>
                  <div class="pc-price"><span>判定方式</span><b>{{ manualLevelOverrideText(level.role_override) }}</b></div>
                  <div class="pc-price"><span>监控</span><b>{{ level.monitor_enabled ? '开启' : '暂停' }}</b></div>
                </div>

                <div v-if="editingManualLevelId === level.id && manualLevelDraft" class="manual-level-edit" @click.stop>
                  <input v-model="manualLevelDraft.name" class="manual-level-input manual-level-input-wide" placeholder="区域名称" />
                  <div class="manual-level-edit-grid">
                    <label>区域低<input v-model.number="manualLevelDraft.zone_low" type="number" step="0.01" @blur="normalizeManualLevelDraft" /></label>
                    <label>区域高<input v-model.number="manualLevelDraft.zone_high" type="number" step="0.01" @blur="normalizeManualLevelDraft" /></label>
                  </div>
                  <div class="manual-level-actions">
                    <button type="button" @click.stop="saveEditManualLevel">保存</button>
                    <button type="button" @click.stop="cancelEditManualLevel">取消</button>
                  </div>
                </div>

                <div class="pc-note manual-level-note">{{ level.start_ts }} · {{ manualLevelPhaseDisplay(level) }}</div>
                <div class="manual-level-actions pc-actions">
                  <button type="button" @click.stop="editManualLevel(level)">编辑</button>
                  <button type="button" @click.stop="toggleManualLevel(level)">{{ level.monitor_enabled ? '暂停' : '监控' }}</button>
                  <button type="button" @click.stop="archiveManualLevel(level)">归档</button>
                  <button type="button" @click.stop="deleteManualLevel(level)">删除</button>
                </div>
              </div>

            </div>
          </n-scrollbar>
        </div>

      </div>
    </div>
  </div>
</template>

<style scoped>
.chart-page {
  display: flex;
  flex-direction: column;
  height: 100%;
  background: #f5f7fa;
}
.topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 8px 14px;
  background: #fff;
  border-bottom: 1px solid #e5e7eb;
}
.topbar-left {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}
.nav-btn {
  border-radius: 8px;
}
.topbar-symbol {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
  margin: 0 auto;
}
.sym-code {
  flex: none;
  font-size: 13px;
  font-weight: 500;
  color: #94a3b8;
  font-variant-numeric: tabular-nums;
}
.sym-name {
  flex: none;
  font-size: 18px;
  font-weight: 800;
  color: #1f2329;
  letter-spacing: 0.5px;
  max-width: 260px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sym-divider {
  flex: none;
  width: 1px;
  height: 18px;
  background: #e5e9ef;
}
.sym-price {
  font-size: 17px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.sym-change {
  font-size: 12px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  padding: 2px 8px;
  border-radius: 999px;
}
.topbar-timeframes {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}
.tf-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  background: #f1f5f9;
  border-radius: 8px;
}
.tf-btn {
  border: none;
  background: transparent;
  padding: 4px 11px;
  border-radius: 6px;
  font-size: 13px;
  font-weight: 500;
  color: #64748b;
  font-variant-numeric: tabular-nums;
  cursor: pointer;
  transition:
    background 0.15s,
    color 0.15s,
    box-shadow 0.15s;
}
.tf-btn:hover {
  color: #1f2329;
  background: rgba(255, 255, 255, 0.7);
}
.tf-btn.active {
  background: #fff;
  color: #1677ff;
  font-weight: 600;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.1);
}
.hl-btn {
  background: #f1f5f9;
}
.manual-level-create-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: #2563eb;
  background: rgba(239, 246, 255, 0.9);
  border: 1px solid rgba(37, 99, 235, 0.18);
}
.manual-level-create-btn:hover {
  color: #1d4ed8;
  background: rgba(219, 234, 254, 0.9);
}
.manual-level-create-btn.active {
  color: #1d4ed8;
  background: #dbeafe;
  box-shadow: inset 0 0 0 1px rgba(37, 99, 235, 0.16);
}
.tf-btn:disabled,
.tf-more:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.review-exit-btn {
  color: #b45309;
  border-color: rgba(180, 83, 9, 0.3);
  background: rgba(249, 168, 37, 0.1);
}
.integrity-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-left: 8px;
  padding-left: 8px;
  border-left: 1px solid #e8ecf1;
}
.integrity-btn {
  min-width: 72px;
  border: 1px solid #dbe3ec;
  background: #f8fafc;
  color: #475569;
}
.integrity-btn:hover {
  border-color: #b8c5d4;
  background: #eef2f7;
  color: #1f2937;
}
.integrity-btn.repair-btn {
  border-color: #b7dfc3;
  background: #eaf7ef;
  color: #16803c;
}
.integrity-btn.repair-btn:hover {
  border-color: #8fc99f;
  background: #dff1e6;
  color: #137333;
}
.integrity-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}
.integrity-spinner {
  width: 12px;
  height: 12px;
  border: 2px solid currentColor;
  border-top-color: transparent;
  border-radius: 50%;
  animation: integrity-spin 0.7s linear infinite;
}
@keyframes integrity-spin {
  to { transform: rotate(360deg); }
}
.integrity-badge {
  font-size: 11px;
  padding: 2px 6px;
  border-radius: 999px;
  background: #e6f4ea;
  color: #137333;
  font-weight: 600;
}
.integrity-badge.has-issue { background: #fce8e6; color: #c5221f; }
.tf-more {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 30px;
  height: 30px;
  border: none;
  border-radius: 8px;
  background: #f1f5f9;
  color: #64748b;
  cursor: pointer;
  transition:
    background 0.15s,
    color 0.15s;
}
.tf-more:hover {
  background: #e8edf3;
  color: #1f2329;
}
.tf-settings {
  width: 240px;
  padding: 12px 14px;
}
.tf-settings-title {
  font-size: 14px;
  font-weight: 700;
  color: #1f2329;
  padding: 0 2px 8px;
}
.tf-settings-list {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 2px 8px;
}
.tf-check {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 6px;
  border-radius: 6px;
  cursor: pointer;
  font-size: 13px;
  color: #3d4757;
}
.tf-check:hover {
  background: #f6f8fa;
}
.tf-settings-hint {
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px solid #eef1f5;
  font-size: 12px;
  color: #94a3b8;
}
.main {
  flex: 1;
  min-height: 0;
  display: flex;
  gap: 10px;
  padding: 10px;
}
.symbol-list {
  /* 字号整体放大一档后，容器同步加宽，避免文字挤在一起 */
  flex: 0 0 250px;
  width: 250px;
  min-width: 0;
  background: #fff;
  border-radius: 10px;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.06);
}
.sl-title {
  padding: 12px 10px 8px;
  font-size: 14px;
  font-weight: 600;
  color: #334155;
}
.sl-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 8px 14px 8px 10px;
  cursor: pointer;
  user-select: none;
  border-left: 3px solid transparent;
  transition: background 0.15s;
}
.sl-list {
  min-height: 100%;
}
.symbol-list.can-reorder .sl-row {
  cursor: grab;
}
.sl-row-ghost {
  opacity: 0.45;
  background: #eaf2ff;
}
.sl-row-chosen {
  background: #dbe9ff;
}
/* 拖拽插入线：提示将要插入到该行之前（或列表末尾） */
.sl-row.insert-before {
  box-shadow: inset 0 2px 0 #1677ff;
}
.sl-list.insert-at-end::after {
  content: '';
  display: block;
  height: 2px;
  margin: 0 10px;
  background: #1677ff;
}
.sl-row:hover {
  background: #f6f8fa;
}
.sl-row.is-flash-up {
  animation: sl-row-flash-up 0.9s ease-out;
}
.sl-row.is-flash-down {
  animation: sl-row-flash-down 0.9s ease-out;
}
@keyframes sl-row-flash-up {
  0% {
    background-color: rgba(224, 49, 49, 0.14);
  }
  100% {
    background-color: #fff;
  }
}
@keyframes sl-row-flash-down {
  0% {
    background-color: rgba(15, 157, 88, 0.14);
  }
  100% {
    background-color: #fff;
  }
}
.sl-row.active {
  background: rgba(22, 119, 255, 0.06);
  border-left-color: #1677ff;
}
.sl-row.is-followed {
  background-color: rgba(245, 158, 11, 0.08);
}
.sl-row.is-followed:hover {
  background-color: rgba(245, 158, 11, 0.14);
}
.sl-row.is-followed.active {
  background: rgba(245, 158, 11, 0.16);
  border-left-color: #f59e0b;
}
.sl-name-wrap {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  min-width: 0;
  max-width: 100%;
}
.sl-name {
  font-size: 14px;
  color: #1f2329;
  flex: 1 1 auto;
  min-width: 0;
}
.sl-star-icon {
  color: #f59e0b;
  flex-shrink: 0;
}
.sl-star-icon svg {
  fill: #f59e0b;
}
.sl-main {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-width: 0;
}
.sl-code {
  font-size: 12px;
  color: #94a3b8;
}
.sl-quote {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  font-variant-numeric: tabular-nums;
}
.sl-price {
  font-size: 14px;
  font-weight: 600;
}
.sl-change {
  font-size: 12px;
}
.sl-row.has-pending {
  background: rgba(22, 119, 255, 0.05);
}
.sl-row.has-triggered {
  background: rgba(15, 157, 88, 0.06);
}
.sl-row.has-stale {
  background: rgba(249, 168, 37, 0.08);
}
.sl-sig {
  --sl-font: 11px;
  --sl-font-weight: 550;
  --sl-gap: 3px;
  --sl-pad-y: 1.5px;
  --sl-pad-x: 5.5px;
  --sl-dot: 4px;
  --sl-opacity: 1;
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  gap: var(--sl-gap);
  font-size: var(--sl-font);
  font-weight: var(--sl-font-weight);
  line-height: 1;
  padding: var(--sl-pad-y) var(--sl-pad-x);
  border-radius: 999px;
  white-space: nowrap;
  opacity: var(--sl-opacity);
}
.sl-sig::before {
  content: '';
  width: var(--sl-dot);
  height: var(--sl-dot);
  border-radius: 50%;
  background: currentColor;
}
.sl-sig.is-pending {
  color: #1677ff;
  background: rgba(22, 119, 255, 0.12);
}
.sl-sig.is-triggered {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.12);
}
.sl-sig.is-stale {
  color: #b45309;
  background: rgba(249, 168, 37, 0.16);
}
.sl-sig.is-expired {
  color: #64748b;
  background: rgba(148, 163, 184, 0.14);
}
.sl-sig.is-score-0 {
  --sl-font: 6px;
  --sl-font-weight: 500;
  --sl-gap: 1.5px;
  --sl-pad-y: 1px;
  --sl-pad-x: 3px;
  --sl-dot: 2px;
  --sl-opacity: 0.5;
}
.sl-sig.is-score-1 {
  --sl-font: 7px;
  --sl-font-weight: 500;
  --sl-gap: 1.8px;
  --sl-pad-y: 1.2px;
  --sl-pad-x: 3.5px;
  --sl-dot: 2.5px;
  --sl-opacity: 0.6;
}
.sl-sig.is-score-2 {
  --sl-font: 8px;
  --sl-font-weight: 550;
  --sl-gap: 2px;
  --sl-pad-y: 1.5px;
  --sl-pad-x: 4px;
  --sl-dot: 3px;
  --sl-opacity: 0.7;
}
.sl-sig.is-score-3 {
  --sl-font: 9px;
  --sl-font-weight: 550;
  --sl-gap: 2.5px;
  --sl-pad-y: 1.8px;
  --sl-pad-x: 4.5px;
  --sl-dot: 3.5px;
  --sl-opacity: 0.8;
}
.sl-sig.is-score-4 {
  --sl-font: 10px;
  --sl-font-weight: 600;
  --sl-gap: 3px;
  --sl-pad-y: 1.8px;
  --sl-pad-x: 5px;
  --sl-dot: 4px;
  --sl-opacity: 0.9;
}
.sl-sig.is-score-5 {
  --sl-font: 11px;
  --sl-font-weight: 550;
  --sl-gap: 3px;
  --sl-pad-y: 2px;
  --sl-pad-x: 6px;
  --sl-dot: 4.5px;
  --sl-opacity: 1;
}
.sl-manual-sig {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  padding: 2px 6px;
  border-radius: 999px;
  color: #7c3aed;
  background: rgba(124, 58, 237, 0.1);
  font-size: 10px;
  font-weight: 600;
  line-height: 1;
  white-space: nowrap;
}
.chart-col {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.chart-update-status {
  flex: 0 0 auto;
  padding: 4px 10px;
  font-size: 12px;
  color: var(--text-color-2, #666);
}
.chart-data-notice {
  flex: 0 0 auto;
  margin: 5px 8px 0;
  padding: 6px 10px;
  border: 1px solid #f0c36d;
  border-radius: 6px;
  color: #8a5a00;
  background: rgba(255, 248, 225, 0.95);
  font-size: 12px;
  line-height: 1.45;
}
.chart-data-notice.is-info {
  border-color: #91caff;
  color: #0958d9;
  background: rgba(230, 244, 255, 0.95);
}
.chart-data-notice.is-pending {
  border-color: #c4b5fd;
  color: #6d28d9;
  background: rgba(245, 243, 255, 0.95);
}
.chart-empty {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
}
.info-col {
  /* 右侧信息栏固定宽度（原 400px，收窄到 350px 试试） */
  flex: 0 0 350px;
  width: 350px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow: hidden;
}
.manual-level-edit {
  margin-top: 7px;
  padding: 7px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.82);
}
.manual-level-input,
.manual-level-edit-grid input {
  box-sizing: border-box;
  width: 100%;
  min-width: 0;
  height: 24px;
  padding: 2px 5px;
  border: 1px solid rgba(148, 163, 184, 0.4);
  border-radius: 4px;
  background: #fff;
  color: #334155;
  font-size: 11px;
}
.manual-level-input-wide {
  margin-bottom: 6px;
}
.manual-level-edit-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 5px;
}
.manual-level-edit-grid label {
  color: #64748b;
  font-size: 10px;
}
.manual-level-edit-grid input {
  display: block;
  margin-top: 2px;
}
.manual-level-actions {
  display: flex;
  justify-content: flex-end;
  gap: 6px;
  margin-top: 6px;
}
.manual-level-actions button {
  padding: 2px 7px;
  border: 1px solid rgba(148, 163, 184, 0.35);
  border-radius: 4px;
  background: #fff;
  color: #475569;
  font-size: 11px;
  cursor: pointer;
}
.info-card {
  background: linear-gradient(180deg, #ffffff 0%, #f8fafc 100%);
  border: 1px solid #eef0f3;
  border-radius: 10px;
  padding: 14px 16px;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.06);
}
.info-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.info-head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}
.info-symbol {
  font-size: 20px;
  font-weight: 700;
  letter-spacing: 0.5px;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.info-name {
  font-size: 15px;
  font-weight: 600;
  color: #475569;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.info-exchange {
  flex: 0 0 auto;
  font-size: 11px;
  font-weight: 600;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #eef0f3;
  border-radius: 999px;
  padding: 3px 10px;
}
.info-quote {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 24px;
  margin-top: 12px;
}
.info-quote-item {
  flex: 1 1 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 3px;
}
.info-latest-label {
  font-size: 11px;
  color: #94a3b8;
}
.info-latest-value {
  font-size: 26px;
  line-height: 1.15;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  letter-spacing: 0.2px;
  white-space: nowrap;
}
.info-points {
  font-size: 16px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  line-height: 1.15;
  white-space: nowrap;
}
.info-change {
  font-size: 14px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  border-radius: 999px;
  padding: 3px 12px;
  line-height: 1.4;
  white-space: nowrap;
}
.patterns-card {
  flex: 1;
  min-height: 0;
  background: #fff;
  border-radius: 10px;
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.06);
}
.patterns-title {
  font-size: 13px;
  font-weight: 600;
  color: #334155;
  margin-bottom: 8px;
}
.recent-title {
  margin-top: 16px;
  padding-top: 12px;
  border-top: 1px solid #f1f5f9;
}
.review-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-right: 4px;
}
.review-row {
  position: relative;
  border: 1px solid #eef0f3;
  border-left-width: 4px;
  border-radius: 8px;
  padding: 8px 10px;
  background: #fff;
  cursor: pointer;
  transition:
    box-shadow 0.15s,
    border-color 0.15s,
    background 0.15s;
}
.review-row:hover {
  box-shadow: 0 2px 8px rgba(15, 23, 42, 0.1);
}
.review-row.is-up {
  border-left-color: #e03131;
}
.review-row.is-down {
  border-left-color: #0f9d58;
}
.review-row.is-active {
  border-color: #bfdbfe;
  background: #f5faff;
  box-shadow: 0 2px 8px rgba(22, 119, 255, 0.14);
}
.review-row.is-hidden {
  opacity: 0.45;
}
.rv-eye {
  display: inline-flex;
  align-items: center;
  margin-left: 6px;
}
.rv-head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px 7px;
}
.rv-id {
  font-size: 13px;
  font-weight: 800;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.rv-symbol {
  font-size: 12px;
  font-weight: 700;
  color: #475569;
}
.rv-badge {
  font-size: 11px;
  font-weight: 600;
  padding: 2px 7px;
  border-radius: 999px;
  background: #f1f5f9;
  color: #64748b;
}
.review-row.is-up .rv-badge {
  color: #e03131;
  background: rgba(224, 49, 49, 0.08);
}
.review-row.is-down .rv-badge {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.08);
}
.rv-grade {
  font-size: 11px;
  font-weight: 600;
  color: #7c5cff;
  background: rgba(124, 92, 255, 0.08);
  padding: 2px 7px;
  border-radius: 999px;
}
.rv-warning {
  font-size: 10px;
  font-weight: 700;
  color: #c2410c;
  background: rgba(249, 115, 22, 0.12);
  padding: 2px 7px;
  border-radius: 999px;
}
.rv-score {
  margin-left: auto;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  line-height: 1.1;
}
.rv-score b {
  font-size: 14px;
  font-weight: 800;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.rv-score em {
  font-style: normal;
  font-size: 9px;
  color: #94a3b8;
}
.rv-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 6px;
  font-size: 11px;
  color: #64748b;
}
.rv-time {
  font-variant-numeric: tabular-nums;
  color: #94a3b8;
}
.rv-outcome {
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 999px;
}
.rv-outcome.win {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
}
.rv-outcome.loss {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.1);
}
.rv-outcome.warn {
  color: #b45309;
  background: rgba(249, 168, 37, 0.16);
}
.rv-outcome.plain {
  color: #64748b;
  background: #f1f5f9;
}
.rv-exit {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: #64748b;
}
.rv-user {
  display: block;
  margin-top: 6px;
  font-size: 11px;
  min-width: 0;
}

.rv-ann-header {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.rv-opened {
  flex: 0 0 auto;
  color: #94a3b8;
  padding: 2px 7px;
  border-radius: 999px;
  background: #f1f5f9;
}

.rv-opened.is-open {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
  font-weight: 700;
}

.rv-opened.is-skip {
  color: #64748b;
}

.rv-ann-count {
  flex: 0 0 auto;
  color: #64748b;
  font-size: 12px;
}

.rv-ann {
  min-width: 0;
  margin-top: 6px;
  padding: 0;
  color: #64748b;
  font-size: 12px;
  line-height: 1.5;
  white-space: normal;
  word-break: break-word;
  overflow: visible;
}

.rv-ann-item {
  display: block;
  margin: 0 0 4px 0;
  padding: 0;
}

.rv-ann-item:last-child {
  margin-bottom: 0;
}

.rv-ann-index {
  margin-right: 4px;
  color: #94a3b8;
}
.rv-ann-time {
  flex: 0 0 auto;
  margin-left: 8px;
  color: #94a3b8;
  font-size: 11px;
}
.rv-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 3px 10px;
  margin-top: 7px;
  padding-top: 7px;
  border-top: 1px dashed #eef0f3;
}
.rv-section {
  grid-column: 1 / -1;
  margin-top: 4px;
  padding-top: 5px;
  border-top: 1px solid #f1f5f9;
  font-size: 10px;
  font-weight: 800;
  color: #7c5cff;
  letter-spacing: 0;
}
.rv-item {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px;
  min-width: 0;
  font-size: 11px;
}
.rv-item span {
  flex: 0 0 auto;
  color: #94a3b8;
}
.rv-item b {
  min-width: 0;
  text-align: right;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 700;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.rv-item b.is-pos {
  color: #e03131;
}
.rv-item b.is-neg {
  color: #0f9d58;
}
.rv-item b.is-good {
  color: #0f766e;
}
.rv-item b.is-mid {
  color: #2563eb;
}
.rv-item b.is-weak {
  color: #94a3b8;
}
.rv-item b.is-neutral {
  color: #94a3b8;
}
.patterns-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-right: 4px;
}
.recent-list {
  gap: 8px;
}
.patterns-empty {
  padding: 24px 0;
  text-align: center;
  font-size: 13px;
  color: #94a3b8;
}

.pattern-card {
  position: relative;
  border: 1px solid #eef0f3;
  border-left-width: 4px;
  border-radius: 10px;
  padding: 10px 12px;
  background: #fff;
  cursor: pointer;
  transition:
    box-shadow 0.2s,
    opacity 0.2s;
}
.pattern-card:hover {
  box-shadow: 0 3px 12px rgba(15, 23, 42, 0.12);
}
.pattern-card.is-hidden {
  opacity: 0.45;
}
.pattern-card.is-hidden:hover {
  opacity: 0.7;
}
.pattern-card.is-up {
  border-left-color: #e03131;
}
.pattern-card.is-down {
  border-left-color: #0f9d58;
}
.manual-pattern-card {
  cursor: default;
}
.manual-pattern-card.manual-role-support {
  border-left-color: #0f9d58;
}
.manual-pattern-card.manual-role-resistance {
  border-left-color: #e03131;
}
.manual-pattern-card.manual-role-unknown {
  border-left-color: #94a3b8;
}
.manual-pattern-card.is-paused {
  opacity: 0.72;
}
.manual-pattern-card .pc-dir {
  color: #475569;
  background: #f1f5f9;
}
.manual-pattern-card.manual-role-support .pc-grade {
  color: #15803d;
  background: rgba(15, 157, 88, 0.08);
}
.manual-pattern-card.manual-role-resistance .pc-grade {
  color: #dc2626;
  background: rgba(224, 49, 49, 0.08);
}
.manual-pattern-card.manual-role-unknown .pc-grade {
  color: #b45309;
  background: rgba(249, 168, 37, 0.16);
}
.manual-pattern-card .pc-warning {
  color: #64748b;
  background: #f1f5f9;
}
.manual-history-role {
  margin-left: 10px;
}
.manual-role-select {
  min-width: 68px;
  margin-left: 4px;
  padding: 2px 4px;
  border: 1px solid #e2e8f0;
  border-radius: 5px;
  background: #fff;
  color: #475569;
  font-size: 10px;
  cursor: pointer;
}
.manual-level-prices .pc-price b {
  font-size: 12px;
}
.manual-level-note {
  color: #64748b;
}
.pc-manual-event {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 8px;
  color: #64748b;
  font-size: 11px;
  line-height: 1.35;
}
.pc-manual-event-badge {
  padding: 2px 6px;
  border-radius: 999px;
  color: #7c3aed;
  background: rgba(124, 58, 237, 0.1);
  font-weight: 700;
}
.pc-manual-event-time {
  color: #94a3b8;
  font-variant-numeric: tabular-nums;
}
.pc-manual-event-reason {
  margin-top: 3px;
  color: #64748b;
  font-size: 11px;
  line-height: 1.45;
  word-break: break-word;
}
.pc-actions {
  justify-content: flex-end;
}
.pc-actions button {
  padding: 3px 8px;
  border: 1px solid #e2e8f0;
  border-radius: 5px;
  background: #fff;
  color: #475569;
  font-size: 11px;
  cursor: pointer;
}
.pc-actions button:hover {
  border-color: #94a3b8;
  color: #1f2937;
}
.pattern-card.is-active {
  box-shadow: 0 2px 10px rgba(15, 23, 42, 0.08);
}
.pattern-card.is-recent {
  cursor: pointer;
}
.pattern-card.is-recent:hover {
  box-shadow: 0 3px 12px rgba(15, 23, 42, 0.12);
}
.pc-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}
.pc-badges {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.pc-num {
  font-size: 13px;
  font-weight: 700;
  color: #1f2329;
}
.pc-dir {
  font-size: 12px;
  font-weight: 600;
  padding: 2px 8px;
  border-radius: 999px;
}
.pattern-card.is-up .pc-dir {
  color: #e03131;
  background: rgba(224, 49, 49, 0.08);
}
.pattern-card.is-down .pc-dir {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.08);
}
.pc-grade {
  font-size: 11px;
  font-weight: 600;
  color: #7c5cff;
  background: rgba(124, 92, 255, 0.08);
  padding: 2px 7px;
  border-radius: 999px;
}
.pc-trend { font-size: 11px; padding: 2px 6px; border-radius: 999px; font-weight: 600; border: 1px solid transparent; }
.pc-trend.trend-strong-up { background:#fee2e2; color:#dc2626; border-color:#fecaca; }
.pc-trend.trend-weak-up { background:#ffedd5; color:#ea580c; border-color:#fed7aa; }
.pc-trend.trend-range { background:#f1f5f9; color:#64748b; border-color:#e2e8f0; }
.pc-trend.trend-weak-down { background:#e0f2fe; color:#0284c7; border-color:#bae6fd; }
.pc-trend.trend-strong-down { background:#dbeafe; color:#1d4ed8; border-color:#bfdbfe; }
.pc-trend em { font-style:normal; margin-left:2px; font-weight:700; }
.pc-warning {
  font-size: 10px;
  font-weight: 700;
  color: #c2410c;
  background: rgba(249, 115, 22, 0.12);
  padding: 2px 7px;
  border-radius: 999px;
}
.pc-score {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  line-height: 1.1;
}
.pc-score-num {
  font-size: 16px;
  font-weight: 700;
  color: #1f2329;
}
.pattern-card.is-active .pc-score-num {
  color: #e03131;
}
.pc-score-label {
  font-size: 10px;
  color: #94a3b8;
}
.pc-state {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  margin-top: 8px;
  padding: 5px 12px;
  border-radius: 999px;
  font-size: 13px;
  font-weight: 700;
  letter-spacing: 0.5px;
  background: #f1f5f9;
  color: #475569;
}
.pc-state .dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: currentColor;
}
.pc-state-time {
  margin-left: auto;
  font-size: 11px;
  font-weight: 500;
  color: #94a3b8;
}
.pc-state.success {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.12);
}
.pc-state.info {
  color: #1677ff;
  background: rgba(22, 119, 255, 0.12);
}
.pc-state.warning {
  color: #b45309;
  background: rgba(249, 168, 37, 0.16);
}
.pc-state.error {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
}
.pc-v2-pwin {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin-top: 8px;
  padding: 5px 9px;
  border-radius: 6px;
  background: rgba(124, 92, 255, 0.08);
  color: #64748b;
  font-size: 12px;
}
.pc-v2-pwin b {
  color: #7c5cff;
  font-size: 15px;
  font-variant-numeric: tabular-nums;
}
.pc-vol {
  display: flex;
  align-items: center;
  gap: 7px;
  margin-top: 8px;
  font-size: 12px;
  color: #64748b;
}
.pc-vol span {
  color: #94a3b8;
}
.pc-vol b {
  font-weight: 700;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.pc-vol em {
  margin-left: auto;
  font-style: normal;
  font-weight: 600;
}
.pc-vol.confirmed em {
  color: #e03131;
}
.pc-vol.plain em {
  color: #64748b;
}
.pc-vol.pending em {
  color: #b45309;
}
.pc-vol.missing em {
  color: #94a3b8;
}
.pc-overshoot {
  margin-top: 4px;
}
.pc-vol.done em {
  color: #1677ff;
}
.pc-history {
  margin-top: 8px;
  font-size: 11px;
  line-height: 1.6;
  color: #94a3b8;
}
.pc-history-label {
  margin-right: 6px;
  font-weight: 600;
  color: #64748b;
}
.pc-prices {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  gap: 6px;
  margin-top: 10px;
}
.pc-price {
  background: #f6f8fa;
  border-radius: 8px;
  padding: 6px 8px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.pc-price span {
  font-size: 10px;
  color: #94a3b8;
}
.pc-price b {
  font-size: 13px;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.pc-delta {
  font-style: normal;
  font-size: 10px;
  font-weight: 600;
  line-height: 1.2;
  font-variant-numeric: tabular-nums;
}
.pc-delta.is-stop {
  color: #0f9d58;
}
.pc-delta.is-target {
  color: #e03131;
}
.pc-legs {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 12px;
  margin-top: 8px;
  font-size: 11px;
  color: #64748b;
}
.pc-note {
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px dashed #eef0f3;
  font-size: 11px;
  line-height: 1.6;
  color: #94a3b8;
}

.rv-ann {
  color: #334155;
  font-size: 12px;
  line-height: 1.5;
  white-space: normal;
  word-break: break-word;
}

.rv-ann-item {
  margin-bottom: 6px;
}

.rv-ann-item:last-child {
  margin-bottom: 0;
}

.rv-ann-index {
  margin-right: 4px;
  color: #94a3b8;
}

/* 移动端/抽屉模式与手势支持 */
.drawer-backdrop {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.45);
  backdrop-filter: blur(2px);
  z-index: 1000;
  animation: fadeIn 0.2s ease-out;
}

.drawer-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 14px;
  border-bottom: 1px solid #eef1f5;
  background: #fff;
}

.drawer-title {
  font-size: 15px;
  font-weight: 700;
  color: #1e293b;
}

.drawer-close-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border: none;
  border-radius: 6px;
  background: #f1f5f9;
  color: #64748b;
  cursor: pointer;
}
.drawer-close-btn:hover {
  background: #e2e8f0;
  color: #1e293b;
}

.sym-nav-arrow {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: 1px solid #e2e8f0;
  border-radius: 4px;
  background: #f8fafc;
  color: #475569;
  font-size: 13px;
  font-weight: 700;
  line-height: 1;
  cursor: pointer;
  user-select: none;
}
.sym-nav-arrow:active {
  background: #e2e8f0;
}

@keyframes fadeIn {
  from { opacity: 0; }
  to { opacity: 1; }
}

@media (max-width: 768px) {
  .chart-page {
    height: 100%;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .topbar {
    padding: 3px 4px;
    height: 36px;
    align-items: center;
    justify-content: space-between;
    overflow-x: hidden;
    gap: 2px;
    flex: 0 0 36px;
    box-sizing: border-box;
  }
  .m-topbar-left {
    display: flex;
    align-items: center;
    gap: 2px;
    flex: 0 0 auto;
    flex-shrink: 0;
  }
  .m-topbar-center {
    display: flex;
    align-items: center;
    justify-content: flex-start;
    flex: 1 1 auto;
    min-width: 0;
    overflow-x: auto;
    scrollbar-width: none;
    -webkit-overflow-scrolling: touch;
    padding: 0 1px;
  }
  .m-topbar-center::-webkit-scrollbar {
    display: none;
  }
  .m-topbar-right {
    display: flex;
    align-items: center;
    gap: 2px;
    flex: 0 0 auto;
    flex-shrink: 0;
  }
  .m-tb-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 1.5px;
    height: 26px;
    padding: 0 4.5px;
    border: 1px solid #e2e8f0;
    border-radius: 5px;
    background: #fff;
    color: #475569;
    font-size: 11px;
    font-weight: 500;
    cursor: pointer;
    transition: all 0.15s;
    user-select: none;
    line-height: 1;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .m-tb-btn span {
    white-space: nowrap;
  }
  .m-tb-btn:active {
    background: #f1f5f9;
    transform: scale(0.97);
  }
  .m-tb-btn.active {
    background: #eff6ff;
    color: #2563eb;
    border-color: #93c5fd;
  }
  .m-back-btn {
    width: 26px;
    padding: 0;
  }
  .m-review-exit-btn {
    background: #fff1f2;
    color: #e11d48;
    border-color: #fecdd3;
  }
  .m-tf-group {
    background: #f1f5f9;
    padding: 1.5px 2px;
    border-radius: 5px;
    gap: 1.5px;
    display: inline-flex;
    align-items: center;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .m-tf-btn {
    height: 23px;
    padding: 0 4.5px;
    min-width: 25px;
    font-size: 11px;
    border-radius: 3.5px;
    border: none;
    background: transparent;
    color: #64748b;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
    text-align: center;
  }
  .m-tf-btn.active {
    background: #fff;
    color: #2563eb;
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(0, 0, 0, 0.08);
  }
  .m-tf-more {
    height: 23px;
    width: 20px;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: none;
    background: transparent;
    color: #94a3b8;
    cursor: pointer;
    flex-shrink: 0;
  }

  /* 移动端工具弹出层 */
  .m-tools-menu {
    width: 210px;
    padding: 10px;
    background: #fff;
    border-radius: 8px;
  }
  .m-tools-group-title {
    font-size: 11px;
    font-weight: 600;
    color: #94a3b8;
    margin-bottom: 6px;
    padding: 0 4px;
  }
  .m-tools-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 6px 8px;
    border-radius: 6px;
    font-size: 12px;
    color: #334155;
    cursor: pointer;
    transition: background 0.15s;
    user-select: none;
  }
  .m-tools-item:hover,
  .m-tools-item:active {
    background: #f8fafc;
  }
  .m-tools-badge {
    font-size: 11px;
    padding: 1px 6px;
    border-radius: 4px;
    background: #f1f5f9;
    color: #64748b;
  }
  .m-tools-badge.is-active {
    background: #eff6ff;
    color: #2563eb;
    font-weight: 600;
  }
  .m-tools-divider {
    height: 1px;
    background: #f1f5f9;
    margin: 8px 0;
  }
  .m-tools-integrity-actions {
    display: flex;
    gap: 6px;
    margin-bottom: 6px;
  }
  .m-tools-action-btn {
    flex: 1;
    height: 28px;
    border: 1px solid #e2e8f0;
    border-radius: 6px;
    background: #f8fafc;
    color: #334155;
    font-size: 11px;
    cursor: pointer;
    transition: all 0.15s;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .m-tools-action-btn:active {
    background: #e2e8f0;
  }
  .m-tools-action-btn.is-repair {
    background: #eff6ff;
    border-color: #bfdbfe;
    color: #2563eb;
  }
  .m-tools-integrity-status {
    font-size: 11px;
    color: #10b981;
    padding: 2px 4px;
    font-weight: 500;
  }
  .m-tools-integrity-status.has-issue {
    color: #f59e0b;
  }

  /* 移动端顶部信息与形态卡片 */
  .mobile-summary-card {
    margin: 0 4px 5px 4px;
    background: #fff;
    border-radius: 8px;
    border: 1px solid #e2e8f0;
    box-shadow: 0 1px 3px rgba(15, 23, 42, 0.04);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    flex: 0 0 auto;
    transition: transform 0.12s ease-out, box-shadow 0.15s ease, border-color 0.15s ease;
    user-select: none;
    touch-action: pan-y;
  }
  .mobile-summary-card.is-swiping {
    box-shadow: 0 4px 12px rgba(37, 99, 235, 0.15);
    border-color: #93c5fd;
    transform: scale(0.99);
  }
  .msc-symbol-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 5px 8px;
    border-bottom: 1px solid #f1f5f9;
  }
  .msc-sym-nav {
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .msc-nav-arrow {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border: 1px solid #e2e8f0;
    border-radius: 4px;
    background: #f8fafc;
    color: #64748b;
    font-size: 14px;
    font-weight: 700;
    cursor: pointer;
    line-height: 1;
    user-select: none;
  }
  .msc-nav-arrow:active {
    background: #e2e8f0;
  }
  .msc-sym-title {
    display: flex;
    align-items: baseline;
    gap: 4px;
    cursor: pointer;
  }
  .msc-sym-name {
    font-size: 14px;
    font-weight: 700;
    color: #0f172a;
  }
  .msc-sym-code {
    font-size: 11.5px;
    color: #64748b;
    font-family: Consolas, monospace;
  }
  .msc-sym-exch {
    font-size: 9.5px;
    color: #94a3b8;
    background: #f1f5f9;
    padding: 1px 3px;
    border-radius: 3px;
  }
  .msc-quote-group {
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .msc-price {
    font-size: 15px;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
  }
  .msc-change-pill {
    font-size: 11px;
    font-weight: 600;
    padding: 1px 5px;
    border-radius: 4px;
    font-variant-numeric: tabular-nums;
  }
  .msc-points {
    font-size: 10.5px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .msc-pattern-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 6px 8px;
    background: #fafbfc;
    cursor: pointer;
    transition: background 0.15s;
    font-size: 11px;
    gap: 6px;
    min-height: 30px;
    box-sizing: border-box;
  }
  .msc-pattern-row:active {
    background: #f1f5f9;
  }
  .msc-pattern-row.is-up {
    border-left: 3px solid #ef4444;
    background: linear-gradient(90deg, rgba(239, 68, 68, 0.05) 0%, #fafbfc 30%);
  }
  .msc-pattern-row.is-down {
    border-left: 3px solid #10b981;
    background: linear-gradient(90deg, rgba(16, 185, 129, 0.05) 0%, #fafbfc 30%);
  }
  .msc-pat-left {
    display: flex;
    align-items: center;
    gap: 5px;
    flex-wrap: nowrap;
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
  }
  .msc-pat-right {
    display: flex;
    align-items: center;
    gap: 5px;
    flex: 0 0 auto;
  }
  .msc-pat-dir {
    font-size: 11px;
    font-weight: 600;
    padding: 1.5px 5px;
    border-radius: 4px;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .badge-up {
    background: rgba(239, 68, 68, 0.12);
    color: #ef4444;
  }
  .badge-down {
    background: rgba(16, 185, 129, 0.12);
    color: #059669;
  }
  .msc-pat-state {
    font-size: 10.5px;
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .msc-pat-score {
    font-size: 10.5px;
    color: #64748b;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .msc-pat-score b {
    color: #1e293b;
    font-weight: 700;
  }
  .msc-pat-levels {
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 10px;
    color: #64748b;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .msc-pat-levels span {
    background: rgba(241, 245, 249, 0.9);
    padding: 1px 4px;
    border-radius: 3px;
    border: 1px solid #e2e8f0;
  }
  .msc-pat-levels b {
    color: #0f172a;
    font-weight: 600;
  }
  .msc-pat-more {
    display: flex;
    align-items: center;
    color: #94a3b8;
    margin-left: 2px;
  }
  .msc-singlebar-badge {
    font-size: 10.5px;
    padding: 1.5px 5px;
    border-radius: 4px;
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .msc-recent-tag {
    font-size: 10px;
    padding: 1.5px 5px;
    border-radius: 4px;
    background: #e2e8f0;
    color: #475569;
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .msc-status-pill {
    font-size: 10.5px;
    font-weight: 600;
    padding: 1.5px 5px;
    border-radius: 4px;
    white-space: nowrap;
    line-height: 1.2;
    flex-shrink: 0;
  }
  .status-win {
    background: rgba(239, 68, 68, 0.1);
    color: #ef4444;
    border: 1px solid rgba(239, 68, 68, 0.25);
  }
  .status-loss {
    background: rgba(16, 185, 129, 0.1);
    color: #10b981;
    border: 1px solid rgba(16, 185, 129, 0.25);
  }
  .status-triggered {
    background: rgba(37, 99, 235, 0.1);
    color: #2563eb;
    border: 1px solid rgba(37, 99, 235, 0.25);
  }
  .status-warn {
    background: rgba(245, 158, 11, 0.1);
    color: #d97706;
    border: 1px solid rgba(245, 158, 11, 0.25);
  }
  .status-muted {
    background: #f1f5f9;
    color: #64748b;
    border: 1px solid #e2e8f0;
  }
  .msc-pat-time {
    color: #94a3b8;
    font-size: 10.5px;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .msc-pat-arrow {
    color: #cbd5e1;
    margin-left: 2px;
  }
  .msc-pat-hint {
    color: #64748b;
    font-size: 11px;
  }
  .msc-empty-hint {
    color: #94a3b8;
    font-size: 11px;
  }
  .msc-view-all {
    color: #2563eb;
    font-size: 11px;
    font-weight: 500;
  }




  .main {
    position: relative;
    padding: 0;
    gap: 0;
    flex: 1 1 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .symbol-list.is-mobile-drawer {
    position: fixed;
    top: 0;
    left: 0;
    bottom: 0;
    width: 280px;
    max-width: 80vw;
    z-index: 1001;
    border-radius: 0 12px 12px 0;
    box-shadow: 4px 0 24px rgba(0, 0, 0, 0.2);
    animation: slideInLeft 0.22s cubic-bezier(0.16, 1, 0.3, 1);
  }
  .symbol-list.is-mobile-drawer .sl-title {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 12px 14px 10px;
    border-bottom: 1px solid #eef1f5;
  }
  .info-col.is-mobile-drawer {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    width: 320px;
    max-width: 85vw;
    z-index: 1001;
    border-radius: 12px 0 0 12px;
    box-shadow: -4px 0 24px rgba(0, 0, 0, 0.2);
    animation: slideInRight 0.22s cubic-bezier(0.16, 1, 0.3, 1);
    background: #fff;
    overflow-y: auto;
  }
  .info-col.is-mobile-drawer .info-card {
    padding: 12px 14px;
  }
  .info-col.is-mobile-drawer .info-quote {
    gap: 8px;
    margin-top: 10px;
    justify-content: space-between;
  }
  .info-col.is-mobile-drawer .info-quote-item:first-child {
    flex: 1.35 1 0;
    align-items: flex-start;
  }
  .info-col.is-mobile-drawer .info-quote-item:nth-child(2) {
    flex: 0.95 1 0;
    align-items: center;
  }
  .info-col.is-mobile-drawer .info-quote-item:nth-child(3) {
    flex: 1.1 1 0;
    align-items: flex-end;
  }
  .info-col.is-mobile-drawer .info-latest-value {
    font-size: 22px;
    letter-spacing: -0.3px;
  }
  .info-col.is-mobile-drawer .info-points {
    font-size: 14px;
  }
  .info-col.is-mobile-drawer .info-change {
    font-size: 13px;
    padding: 2px 8px;
  }
  .chart-col {
    flex: 1 1 0;
    width: 100%;
    min-width: 0;
    min-height: 0;
    height: 100%;
    display: flex;
    flex-direction: column;
  }

  /* 移动端专属决策看板样式（固定178px统一高度，彻底杜绝Tab切换时K线缩放跳动） */
  .mobile-decision-panel {
    margin: 3px 4px 3px 4px;
    background: #fff;
    border-radius: 8px;
    border: 1px solid #e2e8f0;
    box-shadow: 0 -1px 4px rgba(15, 23, 42, 0.03);
    flex: 0 0 178px;
    height: 178px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    transition: height 0.2s cubic-bezier(0.16, 1, 0.3, 1), flex-basis 0.2s cubic-bezier(0.16, 1, 0.3, 1);
    user-select: none;
    -webkit-user-select: none;
    touch-action: pan-y;
  }
  .mobile-decision-panel.is-collapsed {
    flex: 0 0 30px;
    height: 30px;
    margin-bottom: 2px;
  }
  .mdp-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 2px 6px;
    height: 30px;
    flex: 0 0 30px;
    background: #fafbfc;
    border-bottom: 1px solid #f1f5f9;
    box-sizing: border-box;
  }
  .mdp-tabs {
    display: flex;
    gap: 3px;
  }
  .mdp-tab {
    position: relative;
    border: none;
    background: transparent;
    font-size: 11px;
    font-weight: 500;
    color: #64748b;
    padding: 3px 6px;
    border-radius: 4px;
    cursor: pointer;
    display: flex;
    align-items: center;
    gap: 3px;
    transition: all 0.15s;
    line-height: 1;
  }
  .mdp-tab.active {
    color: #2563eb;
    font-weight: 700;
    background: #eff6ff;
  }
  .mdp-tab-dot {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: #ef4444;
  }
  .mdp-tab-badge {
    font-size: 9px;
    padding: 1px 4px;
    border-radius: 99px;
    background: #e2e8f0;
    color: #475569;
    line-height: 1;
  }
  .mdp-collapse-btn {
    border: none;
    background: transparent;
    font-size: 10px;
    color: #94a3b8;
    cursor: pointer;
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 2px 4px;
    border-radius: 4px;
  }
  .mdp-collapse-btn:active {
    background: #f1f5f9;
    color: #64748b;
  }
  .mdp-collapse-icon {
    font-size: 8px;
  }
  .mdp-body {
    flex: 1 1 0;
    min-height: 0;
    height: 148px;
    padding: 7px 9px;
    box-sizing: border-box;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
  }
  .mdp-content {
    flex: 1 1 auto;
    display: flex;
    flex-direction: column;
    justify-content: center;
    min-height: 0;
  }
  .mdp-signal-box {
    display: flex;
    flex-direction: column;
    gap: 5px;
    border-radius: 6px;
    padding: 3px 4px;
    transition: background-color 0.15s ease;
  }
  .mdp-signal-box.is-clickable {
    cursor: pointer;
    -webkit-tap-highlight-color: transparent;
  }
  .mdp-signal-box.is-clickable:active {
    background: #f1f5f9;
  }
  .mdp-box-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .mdp-box-title {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .mdp-box-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .mdp-draw-toggle {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    line-height: 1;
    padding: 2.5px 4px;
    border-radius: 4px;
    border: 1px solid #bfdbfe;
    background: #eff6ff;
    color: #2563eb;
    cursor: pointer;
    transition: all 0.15s ease;
  }
  .mdp-draw-toggle:active {
    opacity: 0.8;
    transform: scale(0.96);
  }
  .mdp-draw-toggle.is-hidden {
    border-color: #cbd5e1;
    background: #f8fafc;
    color: #94a3b8;
  }
  .mdp-badge {
    font-size: 10.5px;
    font-weight: 700;
    padding: 1.5px 5px;
    border-radius: 4px;
    white-space: nowrap;
    cursor: pointer;
    transition: opacity 0.15s ease, filter 0.15s ease;
  }
  .mdp-badge.is-hidden-badge {
    opacity: 0.5;
    border: 1px dashed currentColor !important;
  }
  .mdp-badge.is-recent-badge {
    background: #f1f5f9;
    color: #475569;
    border: 1px solid #e2e8f0;
  }
  .mdp-state {
    font-size: 10.5px;
    font-weight: 600;
  }
  .mdp-pwin {
    font-size: 10.5px;
    color: #7c3aed;
    background: rgba(124, 58, 237, 0.08);
    padding: 1.5px 5px;
    border-radius: 4px;
    font-weight: 500;
  }
  .mdp-pwin b {
    font-weight: 700;
  }
  .mdp-score {
    font-size: 10.5px;
    color: #64748b;
  }
  .mdp-score b {
    color: #0f172a;
    font-weight: 700;
  }
  .mdp-more-link {
    border: none;
    background: transparent;
    color: #2563eb;
    font-size: 10.5px;
    font-weight: 500;
    cursor: pointer;
    padding: 0;
  }
  .mdp-grid-4 {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 4px;
  }
  .mdp-cell {
    background: #f8fafc;
    border: 1px solid #f1f5f9;
    border-radius: 4px;
    padding: 3px 4px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
  }
  .mdp-cell-lbl {
    font-size: 9px;
    color: #94a3b8;
    margin-bottom: 1px;
  }
  .mdp-cell-val {
    font-size: 11.5px;
    font-weight: 700;
    font-family: Consolas, monospace;
    color: #0f172a;
  }
  .mdp-cell-val.is-stop {
    color: #10b981;
  }
  .mdp-cell-val.is-target {
    color: #ef4444;
  }
  .mdp-cell-val.is-rr {
    color: #2563eb;
  }
  .mdp-tip-row {
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 10px;
    color: #475569;
    background: #f8fafc;
    padding: 3px 6px;
    border-radius: 4px;
  }
  .mdp-tip-icon {
    font-size: 11px;
  }
  .mdp-tip-text {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .mdp-singlebar-desc {
    font-size: 11px;
    color: #475569;
    padding: 4px 6px;
    background: #f8fafc;
    border-radius: 4px;
  }
  .mdp-empty-box {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 6px 4px;
  }
  .mdp-empty-text {
    font-size: 11px;
    color: #94a3b8;
  }
  .mdp-empty-btn {
    border: 1px solid #e2e8f0;
    background: #f8fafc;
    color: #2563eb;
    font-size: 10.5px;
    padding: 2px 6px;
    border-radius: 4px;
    cursor: pointer;
  }
  .mdp-market-grid {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 4px;
  }
  .mdp-mkt-item {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    padding: 4px 2px;
    background: #f8fafc;
    border: 1px solid #f1f5f9;
    border-radius: 4px;
    text-align: center;
  }
  .mkt-lbl {
    color: #94a3b8;
    font-size: 9.5px;
    margin-bottom: 2px;
  }
  .mkt-val {
    font-family: Consolas, monospace;
    font-weight: 700;
    color: #0f172a;
    font-size: 11px;
    line-height: 1.2;
  }
  .mkt-val.is-up {
    color: #ef4444;
  }
  .mkt-val.is-down {
    color: #10b981;
  }
  .mdp-levels-list {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .mdp-level-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 3px 6px;
    background: #f8fafc;
    border-radius: 4px;
    font-size: 10.5px;
  }
  .mdp-lvl-left {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .mdp-lvl-badge {
    font-size: 9px;
    padding: 1px 4px;
    border-radius: 3px;
    font-weight: 600;
  }
  .mdp-lvl-badge.is-sup {
    background: rgba(16, 185, 129, 0.12);
    color: #059669;
  }
  .mdp-lvl-badge.is-res {
    background: rgba(239, 68, 68, 0.12);
    color: #ef4444;
  }
  .mdp-lvl-name {
    color: #334155;
    font-weight: 600;
  }
  .mdp-lvl-zone {
    color: #94a3b8;
    font-size: 10px;
    font-family: Consolas, monospace;
  }
  .mdp-lvl-right {
    font-family: Consolas, monospace;
    font-weight: 600;
    font-size: 10px;
  }
  .mdp-lvl-right.is-above {
    color: #ef4444;
  }
  .mdp-lvl-right.is-below {
    color: #059669;
  }
}

@keyframes slideInLeft {
  from { transform: translateX(-100%); }
  to { transform: translateX(0); }
}

@keyframes slideInRight {
  from { transform: translateX(100%); }
  to { transform: translateX(0); }
}

/* ========================================================
   移动端沉浸式全屏看盘布局（参考交易终端全局视野）
   ======================================================== */
.chart-col.is-mobile-fullscreen {
  position: fixed !important;
  inset: 0 !important;
  z-index: 99999 !important;
  width: 100vw !important;
  height: 100vh !important;
  max-width: 100vw !important;
  max-height: 100vh !important;
  margin: 0 !important;
  padding: 0 !important;
  padding-left: max(22px, env(safe-area-inset-left)) !important;
  padding-right: max(8px, env(safe-area-inset-right)) !important;
  background-color: #ffffff !important;
  display: flex !important;
  flex-direction: column !important;
  overflow: hidden !important;
}

/* 顶部沉浸行情信息栏 - 超紧凑 32px 高度 (明亮清晰主题) */
.mfs-header {
  flex: 0 0 32px;
  height: 32px;
  background: #ffffff;
  border-bottom: 1px solid #e2e8f0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 6px;
  user-select: none;
  gap: 6px;
  z-index: 20;
}

.mfs-header-left {
  display: flex;
  align-items: center;
  gap: 3px;
  flex-shrink: 0;
}

.mfs-nav-btn {
  width: 20px;
  height: 22px;
  border-radius: 3px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  font-size: 13px;
  font-weight: 700;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: all 0.15s;
}

.mfs-nav-btn:hover,
.mfs-nav-btn:active {
  background: #e2e8f0;
  color: #0f172a;
}

.mfs-sym-box {
  display: flex;
  flex-direction: column;
  cursor: pointer;
  padding: 1px 4px;
  border-radius: 3px;
  transition: background 0.15s;
}

.mfs-sym-box:hover,
.mfs-sym-box:active {
  background: #f1f5f9;
}

.mfs-sym-name {
  font-size: 12px;
  font-weight: 700;
  color: #0f172a;
  line-height: 1.15;
  white-space: nowrap;
}

.mfs-sym-meta {
  display: flex;
  align-items: center;
  gap: 3px;
  line-height: 1;
}

.mfs-sym-code {
  font-size: 9px;
  color: #64748b;
  font-family: Consolas, monospace;
}

.mfs-sym-badge {
  font-size: 8px;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  border-radius: 2px;
  padding: 0 2px;
}

.mfs-sym-arrow {
  color: #94a3b8;
}

.mfs-header-center {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 1 1 auto;
  min-width: 0;
  justify-content: center;
}

.mfs-price-block {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  flex-shrink: 0;
  line-height: 1.05;
}

.mfs-price-val {
  font-size: 14px;
  font-weight: 800;
  font-family: Consolas, monospace;
}

.mfs-price-changes {
  display: flex;
  gap: 3px;
  font-size: 9px;
  font-weight: 600;
  font-family: Consolas, monospace;
}

.mfs-stats-grid {
  display: flex;
  gap: 8px;
  align-items: center;
  flex-wrap: nowrap;
  overflow: hidden;
}

.mfs-stat-col {
  display: flex;
  flex-direction: column;
  gap: 1px;
  flex-shrink: 0;
}

.mfs-stat-item {
  display: flex;
  gap: 3px;
  font-size: 8.5px;
  line-height: 1.15;
}

.mfs-stat-item .lbl {
  color: #64748b;
}

.mfs-stat-item .val {
  color: #1e293b;
  font-weight: 600;
  font-family: Consolas, monospace;
}

.mfs-stat-item .val.is-up {
  color: #ef4444;
}

.mfs-stat-item .val.is-down {
  color: #10b981;
}

.mfs-header-right {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

/* 顶部右上角时间周期切换 */
.mfs-header-tfs {
  display: flex;
  align-items: center;
  gap: 2px;
  background: #f1f5f9;
  padding: 1.5px;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
}

.mfs-htf-btn {
  height: 20px;
  padding: 0 6px;
  border: none;
  background: transparent;
  color: #64748b;
  font-size: 10px;
  font-weight: 600;
  border-radius: 3px;
  cursor: pointer;
  transition: all 0.15s;
  line-height: 20px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.mfs-htf-btn:hover {
  color: #0f172a;
  background: #e2e8f0;
}

.mfs-htf-btn.active {
  background: #ff6d00;
  color: #fff;
  font-weight: 700;
}

.mfs-icon-btn {
  width: 20px;
  height: 20px;
  border-radius: 3px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: all 0.15s;
}

.mfs-close-btn {
  border-radius: 50%;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  color: #475569;
}

.mfs-close-btn:hover,
.mfs-close-btn:active {
  background: #fee2e2;
  color: #ef4444;
  border-color: #fecaca;
}

/* 全屏形态与指标副栏 - 紧凑清晰明亮 25px 高度 */
.mfs-subbar {
  flex: 0 0 25px;
  height: 25px;
  background: #f8fafc;
  border-bottom: 1px solid #e2e8f0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 8px;
  font-size: 10px;
  z-index: 20;
  gap: 0;
  box-sizing: border-box;
}

/* 左半边：K线详细数据 */
.mfs-sub-kline {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 1 1 50%;
  min-width: 0;
  overflow-x: auto;
  scrollbar-width: none;
  user-select: none;
}

.mfs-sub-kline::-webkit-scrollbar {
  display: none;
}

.mfs-kd-time {
  color: #475569;
  font-size: 9.5px;
  font-family: Consolas, monospace;
  font-variant-numeric: tabular-nums;
  font-weight: 600;
  flex-shrink: 0;
}

.mfs-kd-ohlc {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
}

.mfs-kd-item {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  font-size: 9.5px;
  font-variant-numeric: tabular-nums;
}

.mfs-kd-lbl {
  color: #64748b;
  font-size: 9px;
  font-weight: 500;
}

.mfs-kd-item b {
  font-size: 10px;
  font-weight: 700;
  font-family: Consolas, monospace;
}

.mfs-kd-item b.c-up {
  color: #ef4444;
}

.mfs-kd-item b.c-down {
  color: #10b981;
}

/* 中间分割线 */
.mfs-sub-divider {
  width: 1px;
  height: 14px;
  background: #cbd5e1;
  margin: 0 6px;
  flex-shrink: 0;
}

/* 右半边：形态数据 */
.mfs-sub-pattern {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 5px;
  flex: 1 1 50%;
  min-width: 0;
  overflow-x: auto;
  scrollbar-width: none;
  user-select: none;
}

.mfs-sub-pattern::-webkit-scrollbar {
  display: none;
}

.mfs-pat-chip {
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 1px 5px;
  border-radius: 3px;
  font-size: 9.5px;
  font-weight: 700;
  cursor: pointer;
  flex-shrink: 0;
}

.mfs-pat-chip.is-up {
  background: rgba(239, 68, 68, 0.12);
  color: #ef4444;
  border: 1px solid rgba(239, 68, 68, 0.25);
}

.mfs-pat-chip.is-down {
  background: rgba(16, 185, 129, 0.12);
  color: #059669;
  border: 1px solid rgba(16, 185, 129, 0.25);
}

.mfs-sub-state {
  font-size: 9.5px;
  font-weight: 600;
  flex-shrink: 0;
}

.mfs-sub-levels {
  display: flex;
  align-items: center;
  gap: 3px;
  font-size: 9.5px;
  color: #64748b;
  flex-shrink: 0;
  font-variant-numeric: tabular-nums;
}

.mfs-sub-levels span {
  background: #ffffff;
  border: 1px solid #e2e8f0;
  padding: 0 3px;
  border-radius: 2px;
}

.mfs-sub-levels b {
  color: #0f172a;
  font-weight: 700;
  font-family: Consolas, monospace;
}

.mfs-singlebar-chip {
  padding: 1px 4px;
  border-radius: 2px;
  font-size: 9.5px;
  font-weight: 700;
  flex-shrink: 0;
}

.mfs-singlebar-desc {
  font-size: 9.5px;
  color: #475569;
  white-space: nowrap;
}

.mfs-recent-chip {
  background: #e2e8f0;
  color: #334155;
  padding: 1px 4px;
  border-radius: 2px;
  font-size: 9.5px;
  font-weight: 600;
  flex-shrink: 0;
}

.mfs-recent-dir {
  font-size: 9.5px;
  font-weight: 700;
  flex-shrink: 0;
}

.mfs-sub-score {
  font-size: 9.5px;
  color: #64748b;
  flex-shrink: 0;
}

.mfs-sub-score b {
  color: #0f172a;
  font-family: Consolas, monospace;
  font-weight: 700;
}

.mfs-recent-stat {
  font-size: 9.5px;
  padding: 0 3px;
  border-radius: 2px;
  flex-shrink: 0;
}

.mfs-sub-neutral {
  font-size: 9.5px;
  font-weight: 700;
  color: #475569;
  flex-shrink: 0;
}

.mfs-sub-tip {
  font-size: 9.5px;
  color: #94a3b8;
  white-space: nowrap;
}

.mfs-sub-actions {
  display: flex;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}

.mfs-sub-btn {
  width: 20px;
  height: 20px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #64748b;
  cursor: pointer;
  border-radius: 3px;
  transition: all 0.15s;
}

.mfs-sub-btn:hover,
.mfs-sub-btn:active {
  background: #f1f5f9;
  color: #0f172a;
}

.mfs-draw-eye {
  color: #d97706;
}

.mfs-draw-eye.is-hidden-eye {
  color: #94a3b8;
}

/* 图表主体 */
.chart-canvas-wrapper {
  position: relative;
  flex: 1 1 0;
  min-height: 0;
  width: 100%;
  display: flex;
  flex-direction: column;
}

.chart-canvas-wrapper.is-fullscreen-canvas {
  flex: 1 1 0%;
  min-height: 0;
  width: 100%;
  height: 100%;
  position: relative;
}

/* 全屏下拉弹窗样式 */
.mfs-sym-dropdown {
  width: 240px;
  max-height: 320px;
  display: flex;
  flex-direction: column;
}

.mfs-dropdown-search {
  padding: 6px;
  border-bottom: 1px solid #e2e8f0;
}

.mfs-search-input {
  width: 100%;
  box-sizing: border-box;
  background: #f8fafc;
  border: 1px solid #cbd5e1;
  border-radius: 4px;
  padding: 4px 8px;
  color: #0f172a;
  font-size: 12px;
  outline: none;
}

.mfs-dropdown-list {
  flex: 1;
  overflow-y: auto;
  max-height: 260px;
}

.mfs-dropdown-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 6px 10px;
  cursor: pointer;
  transition: background 0.15s;
}

.mfs-dropdown-item:hover,
.mfs-dropdown-item.active {
  background: #f1f5f9;
}

.mfs-di-left {
  display: flex;
  align-items: center;
  gap: 6px;
}

.mfs-di-name {
  font-size: 12px;
  color: #0f172a;
  font-weight: 600;
}

.mfs-di-code {
  font-size: 10px;
  color: #64748b;
  font-family: Consolas, monospace;
}

.mfs-di-right {
  display: flex;
  align-items: center;
  gap: 4px;
}

.mfs-di-exch {
  font-size: 10px;
  color: #94a3b8;
}

.mfs-di-star {
  color: #f59e0b;
}

.mfs-patterns-dropdown {
  width: 320px;
  max-height: 360px;
  overflow-y: auto;
  padding: 8px;
}

.mfs-pats-header {
  font-size: 12px;
  font-weight: 700;
  color: #334155;
  margin-bottom: 6px;
  border-bottom: 1px solid #e2e8f0;
  padding-bottom: 4px;
}

.mfs-pats-sub-header {
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
  margin: 8px 0 4px;
  border-top: 1px dashed #e2e8f0;
  padding-top: 6px;
}

.mfs-pat-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 6px;
  border-radius: 4px;
  background: #f8fafc;
  margin-bottom: 4px;
  border: 1px solid #e2e8f0;
}

.mfs-pat-item.is-hidden-item {
  opacity: 0.65;
}

.mfs-pi-info {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.mfs-pi-dir {
  font-size: 10px;
  font-weight: 700;
  padding: 1px 4px;
  border-radius: 2px;
}

.mfs-pi-state {
  font-size: 10px;
}

.mfs-pi-score {
  font-size: 10px;
  color: #64748b;
}

.mfs-pi-levels {
  display: flex;
  gap: 6px;
  font-size: 10px;
  color: #64748b;
}

.mfs-pi-levels b {
  color: #0f172a;
  font-family: Consolas, monospace;
}

.mfs-pi-draw-btn {
  align-self: flex-end;
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 2px 6px;
  border-radius: 3px;
  font-size: 10px;
  border: 1px solid #cbd5e1;
  background: #ffffff;
  color: #475569;
  cursor: pointer;
}

.mfs-pi-draw-btn.active {
  background: rgba(245, 158, 11, 0.15);
  color: #b45309;
  border-color: rgba(245, 158, 11, 0.4);
}

.mfs-tip-popover {
  max-width: 260px;
  font-size: 12px;
  line-height: 1.4;
}

.mfs-tip-title {
  font-weight: 700;
  color: #0f172a;
  margin-bottom: 4px;
}

.mfs-tip-desc {
  color: #475569;
  margin-bottom: 4px;
}

.mfs-tip-stop {
  color: #ef4444;
  font-weight: 600;
}

.mfs-depth-popover {
  width: 280px;
  padding: 4px;
}

.mfs-depth-title {
  font-size: 12px;
  font-weight: 700;
  color: #0f172a;
  margin-bottom: 8px;
  border-bottom: 1px solid #e2e8f0;
  padding-bottom: 4px;
}
.review-filter-toggle{float:right;border:0;background:#edf2ff;color:#5e73a9;border-radius:5px;padding:3px 7px;font-size:10px;cursor:pointer}.review-page-controls{display:flex;align-items:center;justify-content:space-between;gap:8px;font-size:10px;color:#94a3b8;margin:9px 0}.review-page-controls button{border:1px solid #e2e8f0;border-radius:4px;background:#fff;color:#637795;padding:3px 7px;cursor:pointer}.review-page-controls button:disabled{opacity:.4;cursor:default}.rv-new-scores{display:flex;gap:10px;flex-wrap:wrap;margin:8px 0;font-size:10px;color:#8b98ac}.rv-new-scores b{font-size:15px;color:#5970b0;font-variant-numeric:tabular-nums}.rv-score-expand{font-size:10px;color:#7d8ea8;cursor:pointer;margin:5px 0}
</style>
