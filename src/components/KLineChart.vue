<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NIcon, NSpin, NTooltip } from 'naive-ui'
import { Maximize } from '@vicons/tabler'
import {
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  HistogramSeries,
  LineSeries,
  LineStyle,
  TrackingModeExitMode,
  createChart,
  createSeriesMarkers,
  type CandlestickData,
  type HistogramData,
  type IPrimitivePaneRenderer,
  type IPrimitivePaneView,
  type ISeriesPrimitive,
  type PrimitivePaneViewZOrder,
  type SeriesAttachedParameter,
  type IChartApi,
  type IPriceLine,
  type ISeriesMarkersPluginApi,
  type ISeriesApi,
  type SeriesMarker,
  type Time,
  type UTCTimestamp,
} from 'lightweight-charts'
import type { CanvasRenderingTarget2D, MediaCoordinatesRenderingScope } from 'fancy-canvas'
import type { KlineRow, ManualLevelDto, ManualLevelInput, PatternDto, ReviewExitOverlay, TrendPointDto, SingleBarEvent } from '../types'
import { SINGLE_BAR_COLORS } from '../utils/singleBar'
import { computePriceGaps, gapBoundaryCoordinate, type PriceGapSegment } from '../utils/priceGaps'
import { useSettingsStore } from '../stores/settings'
import { reportPerformance } from '../utils/performanceLog'
import { detectResearchBoxes, researchBoxTimeframes, researchChartTime, type ResearchBoxPeriod } from '../utils/researchBoxes'
import { researchBoxOverlay } from '../utils/researchBoxOverlay'
import { liveZoneOverlay, type ZoneLayer } from '../utils/zoneMonitor'
import { zoneReplayOverlay, type ZoneReplayOverlay } from '../utils/zoneReplay'

const props = defineProps<{
  symbol: string
  timeframe: string
  rows: KlineRow[]
  signals: PatternDto[]
  singleBars?: SingleBarEvent[]
  /** 是否在当前可视区间标注最高价/最低价 */
  showExtremes?: boolean
  loading?: boolean
  /** 复盘跳转模式：额外绘制出场价位与出场标记 */
  reviewExit?: ReviewExitOverlay | null
  /** 复盘模式：需要自动定位到该K线时间（优先触发/预警） */
  focusTs?: string | null
  /** 复盘信号唯一标识：用于同时间戳重复聚焦时强制触发 */
  focusKey?: number | string | null
  /** 当前周期 MA20 长期趋势线数据点 */
  trendPoints?: TrendPointDto[]
  manualLevels?: ManualLevelDto[]
  /** Closed bars only: keep the live, unfinished candle out of research recognition. */
  researchRows?: KlineRow[]
  zoneReplay?: ZoneReplayOverlay | null
  zoneLayer?: ZoneLayer
  researchCanSwitchTimeframe?: boolean
  isMobile?: boolean
  isFullscreen?: boolean
}>()

const emit = defineEmits<{
  (e: 'create-manual-level', input: ManualLevelInput): void
  (e: 'update-manual-level', id: number, input: ManualLevelInput, settled: (saved: ManualLevelDto | null) => void): void
  (e: 'preview-manual-level', id: number, input: ManualLevelInput | null): void
  (e: 'manual-level-draw-mode', active: boolean): void
  (e: 'toggle-fullscreen'): void
  (e: 'crosshair-candle', candle: { time: string; open: number; high: number; low: number; close: number } | null): void
  (e: 'request-research-5m'): void
}>()

const container = ref<HTMLDivElement | null>(null)
const legend = ref<HTMLDivElement | null>(null)
const timeLeft = ref<HTMLDivElement | null>(null)
const trendVisible = ref(true)
const researchPeriod = ref<ResearchBoxPeriod | 0>(48)
const researchTimeframe = computed(() => researchBoxTimeframes.find(tf => tf === props.timeframe))
const researchClosedRows = computed(() => (props.researchRows ?? props.rows).filter(row =>
  row.symbol === props.symbol && row.timeframe === props.timeframe &&
  (researchChartTime(row.ts) - 8 * 3600) * 1000 <= Date.now(),
))
const researchBoxes = computed(() => researchTimeframe.value && researchPeriod.value
  ? detectResearchBoxes(researchClosedRows.value, researchPeriod.value, props.symbol, researchTimeframe.value) : [])
const researchStatus = computed(() => {
  if (!researchPeriod.value) return '临时标记已关闭'
  if (!researchTimeframe.value) return '切到5、15或30分钟图查看箱体'
  const latest = researchBoxes.value[researchBoxes.value.length - 1]
  if (!latest) return `已加载${researchClosedRows.value.length}根收盘K线，暂无符合条件的箱体`
  const label = { active: '仍有效', breakout: '已突破', expired: '已到期', gap: '数据断点终止', rollover: '换月终止' }[latest.endReason]
  return `${props.timeframe} · 共${researchBoxes.value.length}个 · 最近${label} · 确认后${latest.endIndex - latest.confirmedIndex}根 · 上轨${latest.upper} / 下轨${latest.lower}`
})
const settingsStore = useSettingsStore()
const minBarSpacing = computed(() => {
  const ui = settingsStore.settings?.ui as any
  const spacing = Number(ui?.min_bar_spacing ?? ui?.minBarSpacing)
  return Number.isFinite(spacing) && spacing > 0 ? spacing : 6
})

interface EventLabelData {
  time: Time
  text: string
  color: string
  price: number | null
  priority: number
  side: 'above' | 'below'
  marker?: 'dot' | 'square'
}

class EventLabelPaneRenderer implements IPrimitivePaneRenderer {
  private chart: IChartApi
  private source: ISeriesApi<'Candlestick'>
  private labels: EventLabelData[]
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, labels: EventLabelData[]) {
    this.chart = chart
    this.source = source
    this.labels = labels
  }
  draw(target: CanvasRenderingTarget2D) {
    if (!this.labels.length) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context, mediaSize } = scope
      const timeScale = this.chart.timeScale()
      const boxH = 18
      const rowGap = 4
      const priceAxisWidth = getRightAxisWidth(this.chart)
      const rightEdge = Math.max(2, mediaSize.width - priceAxisWidth - 4)
      context.font = '600 12px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
      context.textBaseline = 'middle'
      context.textAlign = 'center'

      const drawn: {
        label: EventLabelData
        x: number
        anchorY: number
        boxX: number
        boxY: number
        boxW: number
        boxH: number
      }[] = []
      let aboveRows = 0
      let belowRows = 0

      const sorted = [...this.labels].sort((a, b) => a.priority - b.priority)
      for (const label of sorted) {
        const x = timeScale.timeToCoordinate(label.time)
        if (x == null) continue
        const anchorY = label.price == null ? null : this.source.priceToCoordinate(label.price)
        if (anchorY == null) continue

        const textWidth = context.measureText(label.text).width
        const boxW = Math.min(Math.max(0, rightEdge - 2), textWidth + 12)
        if (boxW <= 0) continue
        const boxX = Math.min(Math.max(2, x - boxW / 2), Math.max(2, rightEdge - boxW))
        const boxY =
          label.side === 'below'
            ? mediaSize.height - 4 - boxH - belowRows * (boxH + rowGap)
            : 4 + aboveRows * (boxH + rowGap)
        if (label.side === 'below') belowRows += 1
        else aboveRows += 1

        drawn.push({
          label,
          x,
          anchorY,
          boxX,
          boxY,
          boxW,
          boxH,
        })
      }

      for (const d of drawn) {
        context.strokeStyle = d.label.color
        context.globalAlpha = 0.55
        context.lineWidth = 1
        context.beginPath()
        const lineFromY = d.boxY + d.boxH <= d.anchorY ? d.boxY + d.boxH : d.boxY
        context.moveTo(d.x, lineFromY)
        context.lineTo(d.x, d.anchorY)
        context.stroke()
        context.globalAlpha = 1

        context.fillStyle = d.label.color
        if (d.label.marker === 'square') {
          const halfSize = 2
          context.fillRect(d.x - halfSize, d.anchorY - halfSize, halfSize * 2, halfSize * 2)
        } else {
          context.beginPath()
          context.arc(d.x, d.anchorY, 3, 0, Math.PI * 2)
          context.fill()
        }

        context.fillStyle = 'rgba(255, 255, 255, 0.86)'
        context.strokeStyle = 'rgba(100, 116, 139, 0.55)'
        context.lineWidth = 1
        context.shadowColor = 'rgba(15, 23, 42, 0.22)'
        context.shadowBlur = 5
        context.fillRect(d.boxX, d.boxY, d.boxW, d.boxH)
        context.shadowBlur = 0
        context.strokeRect(d.boxX + 0.5, d.boxY + 0.5, d.boxW - 1, d.boxH - 1)
        context.fillStyle = d.label.color
        context.fillText(d.label.text, d.boxX + d.boxW / 2, d.boxY + d.boxH / 2 + 1)
      }
    })
  }
}

class EventLabelPaneView implements IPrimitivePaneView {
  private paneRenderer: EventLabelPaneRenderer
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, labels: EventLabelData[]) {
    this.paneRenderer = new EventLabelPaneRenderer(chart, source, labels)
  }
  renderer(): IPrimitivePaneRenderer | null {
    return this.paneRenderer
  }
  zOrder(): PrimitivePaneViewZOrder {
    return 'top'
  }
}

class EventLabelPrimitive implements ISeriesPrimitive<Time> {
  private view: EventLabelPaneView
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, labels: EventLabelData[]) {
    this.view = new EventLabelPaneView(chart, source, labels)
  }
  paneViews(): readonly IPrimitivePaneView[] {
    return [this.view]
  }
}

class GapPaneRenderer implements IPrimitivePaneRenderer {
  private chart: IChartApi
  private source: ISeriesApi<'Candlestick'>
  private gaps: PriceGapSegment[]
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, gaps: PriceGapSegment[]) {
    this.chart = chart
    this.source = source
    this.gaps = gaps
  }
  draw(target: CanvasRenderingTarget2D) {
    if (!this.gaps.length) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context } = scope
      const timeScale = this.chart.timeScale()
      const candles = this.source.data()
      const boundary = (index: number) => gapBoundaryCoordinate(
        candles, index, (time) => timeScale.timeToCoordinate(time),
      )
      for (const gap of this.gaps) {
        const x1 = boundary(gap.fromIndex)
        const yTop = this.source.priceToCoordinate(gap.top)
        const yBottom = this.source.priceToCoordinate(gap.bottom)
        if (x1 == null || yTop == null || yBottom == null) continue
        const left = Math.max(0, x1)
        const width = scope.mediaSize.width - left
        const topY = Math.min(yTop, yBottom)
        const height = Math.abs(yTop - yBottom)
        if (height <= 0 || width <= 0) continue
        context.fillStyle = '#E5E7EE'
        context.fillRect(left, topY, width, height)
      }
    })
  }
}

class GapPaneView implements IPrimitivePaneView {
  private paneRenderer: GapPaneRenderer
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, gaps: PriceGapSegment[]) {
    this.paneRenderer = new GapPaneRenderer(chart, source, gaps)
  }
  renderer(): IPrimitivePaneRenderer | null {
    return this.paneRenderer
  }
  zOrder(): PrimitivePaneViewZOrder {
    return 'bottom'
  }
}

class GapPrimitive implements ISeriesPrimitive<Time> {
  private view: GapPaneView
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, gaps: PriceGapSegment[]) {
    this.view = new GapPaneView(chart, source, gaps)
  }
  paneViews(): readonly IPrimitivePaneView[] {
    return [this.view]
  }
}

function hexToRgba(color: string, alpha: number): string {
  if (!color) return `rgba(0, 0, 0, ${alpha})`
  if (color.startsWith('rgba')) return color
  if (color.startsWith('rgb(')) {
    return color.replace('rgb(', 'rgba(').replace(')', `, ${alpha})`)
  }
  let clean = color.replace('#', '')
  if (clean.length === 3) {
    clean = clean.split('').map((c) => c + c).join('')
  }
  if (clean.length === 6) {
    const r = parseInt(clean.substring(0, 2), 16)
    const g = parseInt(clean.substring(2, 4), 16)
    const b = parseInt(clean.substring(4, 6), 16)
    return `rgba(${r}, ${g}, ${b}, ${alpha})`
  }
  return color
}

class InnerPriceAxisGridPaneRenderer implements IPrimitivePaneRenderer {
  constructor(
    private chart: IChartApi,
    private source: ISeriesApi<'Candlestick'>,
    private isMobile: () => boolean,
  ) {}

  draw(target: CanvasRenderingTarget2D) {
    if (!this.isMobile()) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context, mediaSize } = scope
      const width = mediaSize.width
      const height = mediaSize.height

      const priceApi = this.chart.priceScale('right')
      const priceRange = priceApi.getVisibleRange()
      if (!priceRange || priceRange.to <= priceRange.from) return

      context.save()
      const yRatios = [0.12, 0.34, 0.56, 0.78, 0.95]
      for (const ratio of yRatios) {
        const y = height * ratio
        const p = this.source.coordinateToPrice(y)
        if (p == null) continue
        const yRound = Math.round(y) + 0.5
        // Faint horizontal dashed grid line across the whole chart width
        context.strokeStyle = 'rgba(226, 232, 240, 0.75)'
        context.lineWidth = 1
        context.setLineDash([3, 4])
        context.beginPath()
        context.moveTo(0, yRound)
        context.lineTo(width, yRound)
        context.stroke()
      }
      context.restore()
    })
  }
}

class InnerPriceAxisGridPaneView implements IPrimitivePaneView {
  constructor(private paneRenderer: InnerPriceAxisGridPaneRenderer) {}
  renderer(): IPrimitivePaneRenderer | null {
    return this.paneRenderer
  }
  zOrder(): PrimitivePaneViewZOrder {
    return 'bottom'
  }
}

class InnerPriceAxisBadgePaneRenderer implements IPrimitivePaneRenderer {
  constructor(
    private chart: IChartApi,
    private source: ISeriesApi<'Candlestick'>,
    private isMobile: () => boolean,
    private latestPrice: () => number | null,
    private precision: () => number,
    private crosshairY: () => number | null,
    private crosshairPrice: () => number | null,
    private priceLines?: () => { price: number; color: string; title: string }[],
  ) {}

  draw(target: CanvasRenderingTarget2D) {
    if (!this.isMobile()) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context, mediaSize } = scope
      const width = mediaSize.width
      const height = mediaSize.height

      const priceApi = this.chart.priceScale('right')
      const priceRange = priceApi.getVisibleRange()
      if (!priceRange || priceRange.to <= priceRange.from) return

      const prec = this.precision()
      const formatP = (p: number) => p.toFixed(prec)

      context.save()

      // 1. Subtle price label on the left edge inside the chart (for the 5 grid lines)
      const yRatios = [0.12, 0.34, 0.56, 0.78, 0.95]
      context.font = '500 9.5px Consolas, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
      context.textAlign = 'left'
      context.textBaseline = 'middle'

      for (const ratio of yRatios) {
        const y = height * ratio
        const p = this.source.coordinateToPrice(y)
        if (p == null) continue

        const yRound = Math.round(y) + 0.5
        const text = formatP(p)
        const textW = context.measureText(text).width
        context.fillStyle = 'rgba(255, 255, 255, 0.85)'
        context.fillRect(4, yRound - 6, textW + 4, 12)
        context.fillStyle = '#64748b'
        context.fillText(text, 6, yRound)
      }

      // 2. Active price lines (最高, 最低, 入场, 目标, 止损等) placed on LEFT with transparency
      const lines = this.priceLines ? this.priceLines() : []
      for (const line of lines) {
        if (!line.price || !Number.isFinite(line.price)) continue
        const y = this.source.priceToCoordinate(line.price)
        if (y != null && y >= 0 && y <= height) {
          context.setLineDash([])
          const text = `${line.title} ${formatP(line.price)}`
          context.font = '600 9px Consolas, -apple-system, sans-serif'
          const tagW = Math.max(34, context.measureText(text).width + 6)
          const tagH = 13
          const tagX = 4
          const tagY = Math.max(2, Math.min(height - tagH - 2, y - tagH / 2))

          context.fillStyle = hexToRgba(line.color, 0.82)
          context.beginPath()
          if (typeof (context as any).roundRect === 'function') {
            ;(context as any).roundRect(tagX, tagY, tagW, tagH, 2.5)
          } else {
            context.rect(tagX, tagY, tagW, tagH)
          }
          context.fill()

          context.fillStyle = '#ffffff'
          context.textAlign = 'center'
          context.textBaseline = 'middle'
          context.fillText(text, tagX + tagW / 2, tagY + tagH / 2 + 0.5)
        }
      }

      // 3. Latest price line & left badge on mobile (solid opaque)
      const curPrice = this.latestPrice()
      if (curPrice != null && Number.isFinite(curPrice)) {
        const curY = this.source.priceToCoordinate(curPrice)
        if (curY != null && curY >= 0 && curY <= height) {
          const curYRound = Math.round(curY) + 0.5
          const data = this.source.data()
          const lastCandle = data.length > 0 ? (data[data.length - 1] as any) : null
          const isUp = lastCandle ? curPrice >= lastCandle.open : true
          const color = isUp ? '#e03131' : '#0f9d58'
          const lineColor = isUp ? '#e03131' : '#0f9d58'

          // Horizontal price line
          context.strokeStyle = lineColor
          context.lineWidth = 1
          context.setLineDash([2, 3])
          context.beginPath()
          context.moveTo(0, curYRound)
          context.lineTo(width, curYRound)
          context.stroke()

          // Price badge on the LEFT edge (solid opaque, high contrast)
          context.setLineDash([])
          const text = formatP(curPrice)
          context.font = '700 9.5px Consolas, -apple-system, sans-serif'
          const textW = context.measureText(text).width
          const tagW = Math.max(38, textW + 8)
          const tagH = 15
          const tagX = 4
          const tagY = Math.max(2, Math.min(height - tagH - 2, curY - tagH / 2))

          context.shadowColor = 'rgba(0, 0, 0, 0.25)'
          context.shadowBlur = 3
          context.fillStyle = color
          context.beginPath()
          if (typeof (context as any).roundRect === 'function') {
            ;(context as any).roundRect(tagX, tagY, tagW, tagH, 2.5)
          } else {
            context.rect(tagX, tagY, tagW, tagH)
          }
          context.fill()
          context.shadowBlur = 0

          context.fillStyle = '#ffffff'
          context.textAlign = 'center'
          context.textBaseline = 'middle'
          context.fillText(text, tagX + tagW / 2, tagY + tagH / 2 + 0.5)
        }
      }

      // 4. Hovered crosshair price badge on LEFT edge (放在顶层渲染，尺寸精简更小巧，避免被K线遮挡)
      const chY = this.crosshairY()
      const chPrice = this.crosshairPrice()
      if (chY != null && chPrice != null && chY >= 0 && chY <= height) {
        context.setLineDash([])
        const text = formatP(chPrice)
        context.font = '600 9.5px Consolas, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
        const textW = context.measureText(text).width
        const tagW = Math.max(38, textW + 8)
        const tagH = 15
        const tagX = 4
        const tagY = Math.max(2, Math.min(height - tagH - 2, chY - tagH / 2))

        // Solid opaque background with crisp shadow
        context.shadowColor = 'rgba(15, 23, 42, 0.45)'
        context.shadowBlur = 4
        context.shadowOffsetY = 1
        context.fillStyle = '#0f172a'
        context.beginPath()
        if (typeof (context as any).roundRect === 'function') {
          ;(context as any).roundRect(tagX, tagY, tagW, tagH, 2.5)
        } else {
          context.rect(tagX, tagY, tagW, tagH)
        }
        context.fill()
        context.shadowBlur = 0
        context.shadowOffsetY = 0

        // Crisp white border
        context.strokeStyle = 'rgba(255, 255, 255, 0.4)'
        context.lineWidth = 0.8
        context.stroke()

        // Right indicator triangle pointing to the crosshair line
        const arrowX = tagX + tagW
        const arrowY = tagY + tagH / 2
        context.fillStyle = '#0f172a'
        context.beginPath()
        context.moveTo(arrowX, arrowY - 2.5)
        context.lineTo(arrowX + 2.5, arrowY)
        context.lineTo(arrowX, arrowY + 2.5)
        context.closePath()
        context.fill()

        // High-contrast white text
        context.fillStyle = '#ffffff'
        context.textAlign = 'center'
        context.textBaseline = 'middle'
        context.fillText(text, tagX + tagW / 2, tagY + tagH / 2 + 0.5)
      }

      context.restore()
    })
  }
}

class InnerPriceAxisBadgePaneView implements IPrimitivePaneView {
  constructor(private paneRenderer: InnerPriceAxisBadgePaneRenderer) {}
  renderer(): IPrimitivePaneRenderer | null {
    return this.paneRenderer
  }
  zOrder(): PrimitivePaneViewZOrder {
    return 'top'
  }
}

class InnerPriceAxisPrimitive implements ISeriesPrimitive<Time> {
  private gridView: InnerPriceAxisGridPaneView
  private badgeView: InnerPriceAxisBadgePaneView
  private _requestUpdate?: () => void
  constructor(
    chart: IChartApi,
    source: ISeriesApi<'Candlestick'>,
    isMobile: () => boolean,
    latestPrice: () => number | null,
    precision: () => number,
    crosshairY: () => number | null,
    crosshairPrice: () => number | null,
    priceLines?: () => { price: number; color: string; title: string }[],
  ) {
    const gridRenderer = new InnerPriceAxisGridPaneRenderer(chart, source, isMobile)
    const badgeRenderer = new InnerPriceAxisBadgePaneRenderer(
      chart,
      source,
      isMobile,
      latestPrice,
      precision,
      crosshairY,
      crosshairPrice,
      priceLines,
    )
    this.gridView = new InnerPriceAxisGridPaneView(gridRenderer)
    this.badgeView = new InnerPriceAxisBadgePaneView(badgeRenderer)
  }
  attached(param: SeriesAttachedParameter<Time>) {
    this._requestUpdate = param.requestUpdate
  }
  detached() {
    this._requestUpdate = undefined
  }
  update() {
    this._requestUpdate?.()
  }
  paneViews(): readonly IPrimitivePaneView[] {
    return [this.gridView, this.badgeView]
  }
}

class InnerVolumeAxisPaneRenderer implements IPrimitivePaneRenderer {
  constructor(
    private chart: IChartApi,
    private isMobile: () => boolean,
  ) {}

  draw(target: CanvasRenderingTarget2D) {
    if (!this.isMobile()) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context } = scope
      const volApi = this.chart.priceScale('vol', 1)
      const range = volApi.getVisibleRange()
      if (!range || range.to <= 0) return

      context.save()
      context.font = '500 10px Consolas, -apple-system, BlinkMacSystemFont, sans-serif'
      context.fillStyle = '#94a3b8'
      context.textAlign = 'left'
      context.textBaseline = 'top'

      const maxVol = Math.round(range.to)
      const volText = maxVol >= 10000 ? `${(maxVol / 10000).toFixed(1)}万` : String(maxVol)
      context.fillText(volText, 6, 4)
      context.restore()
    })
  }
}

class InnerVolumeAxisPaneView implements IPrimitivePaneView {
  private paneRenderer: InnerVolumeAxisPaneRenderer
  constructor(renderer: InnerVolumeAxisPaneRenderer) {
    this.paneRenderer = renderer
  }
  renderer(): IPrimitivePaneRenderer | null {
    return this.paneRenderer
  }
  zOrder(): PrimitivePaneViewZOrder {
    return 'bottom'
  }
}

class InnerVolumeAxisPrimitive implements ISeriesPrimitive<Time> {
  private view: InnerVolumeAxisPaneView
  constructor(
    chart: IChartApi,
    isMobile: () => boolean,
  ) {
    const renderer = new InnerVolumeAxisPaneRenderer(chart, isMobile)
    this.view = new InnerVolumeAxisPaneView(renderer)
  }
  paneViews(): readonly IPrimitivePaneView[] {
    return [this.view]
  }
}

class ManualLevelPaneRenderer implements IPrimitivePaneRenderer {
  constructor(
    private chart: IChartApi,
    private source: ISeriesApi<'Candlestick'>,
    private levels: ManualLevelDto[],
    private rows: KlineRow[],
  ) {}

  draw(target: CanvasRenderingTarget2D) {
    if (!this.levels.length || !this.rows.length) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context, mediaSize } = scope
      const timeScale = this.chart.timeScale()
      for (const level of this.levels) {
        const start = toTs(level.start_ts) as Time
        const end = toTs(this.rows[this.rows.length - 1].ts) as Time
        const x1 = timeScale.timeToCoordinate(start)
        const x2 = timeScale.timeToCoordinate(end)
        const top = this.source.priceToCoordinate(level.zone_high)
        const bottom = this.source.priceToCoordinate(level.zone_low)
        if (x1 == null || x2 == null || top == null || bottom == null) continue
        const left = Math.min(x1, x2)
        const right = Math.max(x1, x2, mediaSize.width - getRightAxisWidth(this.chart))
        const width = Math.max(2, right - left)
        const active = level.status === 'active' && level.monitor_enabled
        const color = level.role_override === 'support' || level.role === 'support'
          ? '#16a34a'
          : level.role_override === 'resistance' || level.role === 'resistance'
            ? '#dc2626'
            : '#7c3aed'
        context.fillStyle = active ? `${color}0d` : 'rgba(148, 163, 184, 0.045)'
        context.fillRect(left, Math.min(top, bottom), width, Math.abs(bottom - top))
        context.strokeStyle = active ? `${color}80` : `${color}55`
        context.lineWidth = active ? 0.9 : 0.75
        context.setLineDash(active ? [] : [5, 4])
        for (const y of [top, bottom]) {
          context.beginPath()
          context.moveTo(left, y)
          context.lineTo(left + width, y)
          context.stroke()
        }
        context.setLineDash([])
        context.fillStyle = active ? `${color}b0` : '#94a3b8'
        context.font = '500 10px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
        const role = level.role_override === 'support' || level.role === 'support'
          ? '支撑'
          : level.role_override === 'resistance' || level.role === 'resistance'
            ? '压力'
            : '待确认'
        context.fillText(`#K${level.id} · ${role}`, Math.max(4, left + 4), Math.max(14, Math.min(mediaSize.height - 6, Math.min(top, bottom) - 4)))
      }
    })
  }
}

class ManualLevelPaneView implements IPrimitivePaneView {
  private paneRenderer: ManualLevelPaneRenderer
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, levels: ManualLevelDto[], rows: KlineRow[]) {
    this.paneRenderer = new ManualLevelPaneRenderer(chart, source, levels, rows)
  }
  renderer(): IPrimitivePaneRenderer | null { return this.paneRenderer }
  zOrder(): PrimitivePaneViewZOrder { return 'bottom' }
}

class ManualLevelPrimitive implements ISeriesPrimitive<Time> {
  private view: ManualLevelPaneView
  constructor(chart: IChartApi, source: ISeriesApi<'Candlestick'>, levels: ManualLevelDto[], rows: KlineRow[]) {
    this.view = new ManualLevelPaneView(chart, source, levels, rows)
  }
  paneViews(): readonly IPrimitivePaneView[] { return [this.view] }
}

class RolloverPaneRenderer implements IPrimitivePaneRenderer {
  private chart: IChartApi
  private times: Time[]
  constructor(chart: IChartApi, times: Time[]) {
    this.chart = chart
    this.times = times
  }
  draw(target: CanvasRenderingTarget2D) {
    if (!this.times.length) return
    target.useMediaCoordinateSpace((scope: MediaCoordinatesRenderingScope) => {
      const { context, mediaSize } = scope
      const timeScale = this.chart.timeScale()

      // 橙色粗虚线，压过白色背景和普通网格线
      context.strokeStyle = '#f97316'
      context.lineWidth = 3
      context.setLineDash([10, 6])
      context.beginPath()
      for (const t of this.times) {
        const x = timeScale.timeToCoordinate(t)
        if (x == null) continue
        context.moveTo(x, 0)
        context.lineTo(x, mediaSize.height)
      }
      context.stroke()

      context.setLineDash([])
    })
  }
}

class RolloverPaneView implements IPrimitivePaneView {
  private paneRenderer: RolloverPaneRenderer
  constructor(chart: IChartApi, times: Time[]) {
    this.paneRenderer = new RolloverPaneRenderer(chart, times)
  }
  renderer(): IPrimitivePaneRenderer | null {
    return this.paneRenderer
  }
  zOrder(): PrimitivePaneViewZOrder {
    return 'bottom'
  }
}

class RolloverPrimitive implements ISeriesPrimitive<Time> {
  private view: RolloverPaneView
  constructor(chart: IChartApi, times: Time[]) {
    this.view = new RolloverPaneView(chart, times)
  }
  paneViews(): readonly IPrimitivePaneView[] {
    return [this.view]
  }
}

/** 同一品种/级别内的缩放/平移状态：切换品种或级别时沿用同样的横向视图，避免跳变 */
interface ChartViewState {
  from: number
  to: number
  totalAtCapture: number
  symbol: string
  timeframe: string
  /** 手动缩放后的价格区间；自动缩放状态下仅作快照，不强制恢复。 */
  priceRange: { from: number; to: number } | null
  priceAutoScale: boolean
}

let lastView: ChartViewState | null = null
let isRestoringView = false

interface SavedPortraitViewState {
  from: number
  to: number
  span: number
  symbol: string
  timeframe: string
  totalAtCapture: number
}
/** 保存进入全屏前竖屏模式的视图状态（视口跨度与位置），用于退出全屏时精准恢复，防止重置或缩水 */
let portraitSavedView: SavedPortraitViewState | null = null
/** 全屏切换过渡状态：entering 表示进入全屏过渡期，exiting 表示退出全屏过渡期 */
let fsTransitionState: 'entering' | 'exiting' | null = null
let fsTransitionTimer: ReturnType<typeof setTimeout> | null = null
let lastObservedWidth = 0
let lastObservedHeight = 0
/** 最近一次写入图表的数据量：captureView 用它标记视图取自多长的数据，
 *  用于识别“数据不足被撑满”的短数据瞬态（详见 dropStaleView） */
let lastDataCount = 0

let chart: IChartApi | null = null
let candleSeries: ISeriesApi<'Candlestick'> | null = null
let volumeSeries: ISeriesApi<'Histogram'> | null = null
let resizeObserver: ResizeObserver | null = null
let countdownTimer: ReturnType<typeof setInterval> | null = null
let priceLines: IPriceLine[] = []
let extremeLines: IPriceLine[] = []
let markersApi: ISeriesMarkersPluginApi<Time> | null = null
let innerPricePrimitive: InnerPriceAxisPrimitive | null = null
let innerVolumePrimitive: InnerVolumeAxisPrimitive | null = null
const crosshairY = ref<number | null>(null)
const crosshairPrice = ref<number | null>(null)
let gapPrimitive: GapPrimitive | null = null
let rolloverPrimitive: RolloverPrimitive | null = null
let eventLabelPrimitive: EventLabelPrimitive | null = null
let manualLevelPrimitive: ManualLevelPrimitive | null = null
let researchPrimitive: ISeriesPrimitive<Time> | null = null
const drawMode = ref(false)
const drawing = ref<{ x: number; y: number; x2: number; y2: number } | null>(null)
const selectedManualLevelId = ref<number | null>(null)
const levelDrag = ref<{
  id: number
  handle: 'move' | 'top' | 'bottom' | 'left' | 'right' | 'top-left' | 'top-right' | 'bottom-left' | 'bottom-right'
  startX: number
  startY: number
  pointerId: number
  original: ManualLevelDto
  grabIndex: number
  originalStartIndex: number
  originalEndIndex: number
  startPrice: number | null
  hasMoved: boolean
} | null>(null)
let levelDragPointerTarget: (Element & { releasePointerCapture?: (pointerId: number) => void }) | null = null
let focusIndex = -1
let focusFollowsLatest = true
/** 显式固定的焦点K线时间戳（通过点击、键盘方向键或复盘定位），即使行情跳动或鼠标移开也保持固定 */
let pinnedTs: string | null = null
let pendingFocusTs: string | null = null
/** 鼠标悬停在K线上的时间戳 */
let hoveredTime: Time | null = null
let isHovering = false
let isPointerInside = false
let patternLines: ISeriesApi<'Line'>[] = []
let trendSeries: ISeriesApi<'Line'> | null = null
let priceExtent = 1

// 已修复：进入K线图被放大成巨大K线的根因是空图表上执行视图设置导致 barSpacing 污染（详见 git 历史）；保留修复逻辑，已移除调试面板代码

/** 进入图表时默认展示的K线根数（从最新一根往前数），由设置界面配置；全屏时优先使用移动端全屏配置 */
const displayKNum = computed(() => {
  const ui = settingsStore.settings?.ui as any
  if (props.isFullscreen) {
    const fsBars = Number(ui?.mobile_chart_fullscreen_bars ?? ui?.mobileChartFullscreenBars)
    if (Number.isFinite(fsBars) && fsBars > 0) return Math.round(fsBars)
  }
  const defBars = Number(ui?.chart_display_bars ?? ui?.chartDisplayBars)
  if (Number.isFinite(defBars) && defBars > 0) return Math.round(defBars)
  return 140
})
/** 默认视图右侧留出的空白上限（以K线根数为单位），相当于把图表向左拖一段，由设置界面配置 */
const displayRightGap = computed(() => {
  const ui = settingsStore.settings?.ui as any
  const gap = Number(ui?.chart_right_gap ?? ui?.chartRightGap)
  return Number.isFinite(gap) && gap >= 0 ? Math.round(gap) : 10
})
/** 右侧留白占可见K线根数的比例上限：数据量少的品种留白按此比例缩水，避免右侧出现大片空白 */
const right_gap_ratio = 0.1

/** 计算右侧留白根数：数据量足够时保持 displayRightGap 根；
 *  数据量少时按可见根数的 right_gap_ratio 缩到0，避免右侧出现大片空白 */
function rightGapBars(visible: number): number {
  if (visible <= 0) return displayRightGap.value
  return Math.min(displayRightGap.value, Math.max(0, Math.round(visible * right_gap_ratio)))
}
/** N形态连线/标记颜色：与K线自身的红绿区分开并带透明度，减少对K线的遮挡 */
const PATTERN_UP_COLOR = 'rgba(255, 135, 135, 0.9)' // 上涨：浅红
const PATTERN_DOWN_COLOR = 'rgba(32, 201, 151, 0.9)' // 下跌：青绿
const BOX_COLOR = '#ff6d00' // 箱体：亮橘色，与N形态红绿区分开
const ZOOM_SENSITIVITY = 0.0015
const isMobileChart = () => (props.isMobile !== undefined ? props.isMobile : (typeof window !== 'undefined' && window.innerWidth <= 768))

function getRightAxisWidth(chart: IChartApi): number {
  const scale = chart.priceScale('right')
  return scale.options().visible ? (scale.width() || 64) : 0
}

function getPricePrecision(rows: KlineRow[]): number {
  if (!rows.length) return 1
  for (let i = rows.length - 1; i >= Math.max(0, rows.length - 30); i--) {
    const s = String(rows[i].close)
    const dot = s.indexOf('.')
    if (dot !== -1) {
      return Math.min(3, s.length - dot - 1)
    }
  }
  return 0
}

/** 价格轴上下留白：K线最高/最低点与图表边框之间的空隙比例。手机端图例已独占一行，设为紧凑的 8% 避免浪费空间 */
function getPriceScaleTop(): number {
  return isMobileChart() ? 0.08 : 0.09
}
const PRICE_SCALE_BOTTOM = 0.06

const toTs = (s: string): UTCTimestamp =>
  Math.floor(new Date(s.replace(' ', 'T') + 'Z').getTime() / 1000) as UTCTimestamp

/** 时间浮标格式：2026-07-30 15:00 */
function formatTime(t: Time): string {
  if (typeof t === 'number') {
    const d = new Date(t * 1000)
    const p = (n: number) => String(n).padStart(2, '0')
    return `${d.getUTCFullYear()}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())} ${p(d.getUTCHours())}:${p(d.getUTCMinutes())}`
  }
  if (typeof t === 'string') return t
  const bd = t as { year: number; month: number; day: number }
  return `${bd.year}-${String(bd.month).padStart(2, '0')}-${String(bd.day).padStart(2, '0')}`
}

/** 周期字符串转毫秒：5m/15m/60m/1d 等 */
function timeframeMs(tf: string): number {
  if (tf === '1d') return 24 * 60 * 60 * 1000
  const m = /^(\d+)m$/.exec(tf)
  if (m) return Number(m[1]) * 60 * 1000
  const h = /^(\d+)h$/.exec(tf)
  if (h) return Number(h[1]) * 60 * 60 * 1000
  return 0
}

/** 分钟周期的当前K线结束时间：按自然日分钟网格取整，与后端桶末语义一致 */
function currentBucketEnd(date: Date, periodMs: number): Date | null {
  const minutes = periodMs / 60000
  if (!Number.isInteger(minutes) || minutes <= 0 || minutes >= 24 * 60) return null
  const elapsed = date.getHours() * 60 + date.getMinutes() + date.getSeconds() / 60
  const endMin = Math.max(1, Math.ceil(elapsed / minutes)) * minutes
  return new Date(date.getFullYear(), date.getMonth(), date.getDate(), 0, endMin, 0, 0)
}

/** 与后端一致：仅在国内期货日盘/夜盘窗口显示倒计时 */
function isTradingTime(date: Date): boolean {
  const weekday = (date.getDay() + 6) % 7 // 0=周一
  const t = date.getHours() * 60 + date.getMinutes() + date.getSeconds() / 60
  const friNight = weekday === 4 && t >= 21 * 60
  const earlySat = weekday === 5 && t < 2 * 60 + 31
  if (friNight || earlySat) return true
  if (weekday >= 5) return false
  return (
    (t >= 9 * 60 && t < 10 * 60 + 16) ||
    (t >= 10 * 60 + 30 && t < 11 * 60 + 31) ||
    (t >= 13 * 60 + 30 && t < 15 * 60 + 1) ||
    (t >= 21 * 60 && t < 23 * 60 + 31)
  )
}

/** 十字光标下的K线信息：时间 + 开高低收 */
function formatLegend(d: CandlestickData, time: Time): string {
  const up = d.close >= d.open
  const color = up ? '#e03131' : '#43BC7C'
  const item = (label: string, value: number) =>
    `<span class="lg-item"><span class="lg-label">${label}</span><span class="lg-value" style="color:${color}">${value}</span></span>`
  const trend = trendBadgeHtml()
  const timeStr = typeof window !== 'undefined' && window.innerWidth <= 768
    ? formatTime(time).replace(/^\d{4}-/, '')
    : formatTime(time)
  return `<span class="lg-time">${timeStr}</span><span class="lg-sep"></span>${item('开', d.open)}${item('高', d.high)}${item('低', d.low)}${item('收', d.close)}${trend}`
}

/** 当前周期 MA20 趋势方向徽标；无数据时不显示 */
function trendBadgeHtml(): string {
  if (!trendVisible.value) return ''
  const dir = props.trendPoints?.length ? props.trendPoints[props.trendPoints.length - 1].direction : null
  if (!dir) return ''
  if (dir === 'up') {
    return `<span class="lg-sep"></span><span class="lg-trend trend-up">MA20多</span>`
  }
  if (dir === 'down') {
    return `<span class="lg-sep"></span><span class="lg-trend trend-down">MA20空</span>`
  }
  return `<span class="lg-sep"></span><span class="lg-trend trend-flat">MA20震荡</span>`
}

/** 把趋势点按时间落到当前周期每根K线，保证切换周期后仍有连续参考线 */
function buildTrendData(): { time: Time; value: number }[] {
  if (!props.trendPoints?.length) return []
  const out: { time: Time; value: number }[] = []
  let idx = 0
  for (const row of props.rows) {
    const rowTs = toTs(row.ts)
    while (idx + 1 < props.trendPoints.length && toTs(props.trendPoints[idx + 1].ts) <= rowTs) {
      idx += 1
    }
    if (idx >= props.trendPoints.length || toTs(props.trendPoints[idx].ts) > rowTs) continue
    out.push({ time: rowTs as Time, value: props.trendPoints[idx].value })
  }
  return out
}

/** 当前K线收盘倒计时：显示在时间轴上方、最新K线正下方 */
function updateCountdown() {
  const el = timeLeft.value
  if (!el) return
  if (!chart || !container.value || !props.rows.length) {
    el.style.display = 'none'
    return
  }
  const last = props.rows[props.rows.length - 1]
  const period = timeframeMs(last.timeframe || props.timeframe)
  if (period <= 0) {
    el.style.display = 'none'
    return
  }
  const now = new Date()
  const endDate = currentBucketEnd(now, period)
  // 时间戳为桶末（K线收盘时间），按当前自然分钟桶计算剩余时间；
  // 没有实时报价时也能显示，但仅限交易时段，避免休市时出现无效倒计时
  if (!endDate || !isTradingTime(now)) {
    el.style.display = 'none'
    return
  }
  const remaining = endDate.getTime() - now.getTime()
  if (remaining <= 0 || remaining > period) {
    el.style.display = 'none'
    return
  }
  const pad = (n: number) => String(n).padStart(2, '0')
  const totalSec = Math.ceil(remaining / 1000)
  const hh = Math.floor(totalSec / 3600)
  const mm = Math.floor((totalSec % 3600) / 60)
  const ss = totalSec % 60
  el.textContent = hh > 0 ? `剩余 ${pad(hh)}:${pad(mm)}:${pad(ss)}` : `剩余 ${pad(mm)}:${pad(ss)}`
  const pad2 = (n: number) => String(n).padStart(2, '0')
  const endLabel = `${endDate.getFullYear()}-${pad2(endDate.getMonth() + 1)}-${pad2(endDate.getDate())} ${pad2(endDate.getHours())}:${pad2(endDate.getMinutes())}:00`
  let x: number | null = chart.timeScale().timeToCoordinate(toTs(endLabel))
  if (x == null) {
    const lastX = chart.timeScale().timeToCoordinate(toTs(last.ts))
    if (lastX == null) {
      el.style.display = 'none'
      return
    }
    const barSpacing = chart.timeScale().options().barSpacing || 8
    x = lastX + barSpacing
  }
  if (x == null) {
    el.style.display = 'none'
    return
  }
  const width = container.value.clientWidth
  // 如果最新K线完全脱离可视区域（例如用户向左翻看较远的历史K线），则隐藏倒计时
  if (x < 0 || x > width + 40) {
    el.style.display = 'none'
    return
  }
  el.style.top = 'auto'
  el.style.right = 'auto'
  el.style.left = `${Math.min(Math.max(56, x), Math.max(56, width - 56))}px`
  el.style.bottom = `${chart.timeScale().height() + 6}px`
  el.style.display = 'block'
}

function buildCandles(): CandlestickData[] {
  return props.rows.map((r) => ({
    time: toTs(r.ts) as Time,
    open: r.open,
    high: r.high,
    low: r.low,
    close: r.close,
  }))
}

function buildVolumes(): HistogramData[] {
  return props.rows.map((r) => ({
    time: toTs(r.ts) as Time,
    value: r.volume,
    color: r.close >= r.open ? 'rgba(224, 49, 49, 0.45)' : 'rgba(15, 157, 88, 0.45)',
  }))
}

/** 当前可视区间内的最高价/最低价所在K线 */
function visibleExtremes(): { high: KlineRow | null; low: KlineRow | null } {
  if (!chart || !props.rows.length) return { high: null, low: null }
  const logical = chart.timeScale().getVisibleLogicalRange()
  const from = Math.max(0, Math.floor(logical?.from ?? 0))
  const to = Math.min(props.rows.length - 1, Math.ceil(logical?.to ?? props.rows.length - 1))
  if (to < from) return { high: null, low: null }
  let high = props.rows[from]
  let low = props.rows[from]
  for (let i = from + 1; i <= to; i++) {
    const r = props.rows[i]
    if (r.high > high.high) high = r
    if (r.low < low.low) low = r
  }
  return { high, low }
}

function buildMarkers(): SeriesMarker<Time>[] {
  const markers: SeriesMarker<Time>[] = []
  const ex = props.reviewExit
  if (props.showExtremes) {
    const { high, low } = visibleExtremes()
    if (high) {
      markers.push({
        time: toTs(high.ts),
        position: 'aboveBar',
        color: '#e03131',
        shape: 'arrowDown',
        text: '最高',
      })
    }
    if (low) {
      markers.push({
        time: toTs(low.ts),
        position: 'belowBar',
        color: '#0f9d58',
        shape: 'arrowUp',
        text: '最低',
      })
    }
  }
  for (const s of props.signals) {
    const color = s.direction === 'up' ? PATTERN_UP_COLOR : PATTERN_DOWN_COLOR
    if (s.level === 'box') {
      if (s.warning_ts) {
        markers.push({
          time: toTs(s.warning_ts),
          position: s.direction === 'up' ? 'belowBar' : 'aboveBar',
          color: BOX_COLOR,
          shape: 'circle',
          size: 0.5,
          text: 'BOX',
        })
      }
      if (s.trigger_ts) {
        markers.push({
          time: toTs(s.trigger_ts),
          position: s.direction === 'up' ? 'belowBar' : 'aboveBar',
          color: '#e53935',
          shape: 'arrowDown',
          text: '触发',
        })
      }
      continue
    }
    markers.push({
      time: toTs(s.s0.ts),
      position: 'belowBar',
      color,
      shape: 'arrowUp',
    })
    markers.push({
      time: toTs(s.s1.ts),
      position: s.direction === 'up' ? 'belowBar' : 'aboveBar',
      color,
      shape: 'circle',
      size: 0.5,
    })
    if (s.warning_ts) {
      markers.push({
        time: toTs(s.warning_ts),
        position: 'aboveBar',
        color: '#f9a825',
        shape: 'circle',
        size: 0.5,
      })
    }
    if (s.trigger_ts) {
      markers.push({
        time: toTs(s.trigger_ts),
        position: 'aboveBar',
        color: '#e53935',
        shape: 'arrowDown',
      })
    }
  }
  if (ex?.ts) {
    markers.push({
      time: toTs(ex.ts),
      position: 'aboveBar',
      color: '#7c3aed',
      shape: 'circle',
    })
  }
  return markers
}

function getActivePriceLines(): { price: number; color: string; title: string }[] {
  const list: { price: number; color: string; title: string }[] = []
  if (props.showExtremes) {
    const { high, low } = visibleExtremes()
    if (high) list.push({ price: high.high, color: '#e03131', title: '最高' })
    if (low) list.push({ price: low.low, color: '#0f9d58', title: '最低' })
  }
  for (const s of props.signals) {
    if (s.entry > 0) list.push({ price: s.entry, color: '#1565c0', title: '入场' })
    if (s.stop > 0) list.push({ price: s.stop, color: '#e53935', title: '止损' })
    if (s.target > 0) list.push({ price: s.target, color: '#2e7d32', title: '目标' })
  }
  const ex = props.reviewExit
  if (ex?.price && ex.price > 0) {
    list.push({ price: ex.price, color: '#7c3aed', title: '出场' })
  }
  return list
}

function syncPriceLines() {
  if (!candleSeries) return
  for (const line of priceLines) candleSeries.removePriceLine(line)
  priceLines = []
  const lines: { price: number; color: string; title: string }[] = []
  for (const s of props.signals) {
    if (s.entry > 0) lines.push({ price: s.entry, color: '#1565c0', title: '入场' })
    if (s.stop > 0) lines.push({ price: s.stop, color: '#e53935', title: '止损' })
    if (s.target > 0) lines.push({ price: s.target, color: '#2e7d32', title: '目标' })
  }
  const ex = props.reviewExit
  if (ex?.price && ex.price > 0) {
    lines.push({ price: ex.price, color: '#7c3aed', title: '出场' })
  }
  const isM = isMobileChart()
  priceLines = lines.map((l) =>
    candleSeries!.createPriceLine({
      price: l.price,
      color: l.color,
      lineWidth: 1,
      lineStyle: 2,
      axisLabelVisible: !isM,
      title: isM ? '' : l.title,
    }),
  )
  innerPricePrimitive?.update()
}

/** 在当前可视区间画出最高价/最低价虚线 */
function syncExtremes() {
  if (!candleSeries) return
  for (const line of extremeLines) candleSeries.removePriceLine(line)
  extremeLines = []
  if (!props.showExtremes) return
  const { high, low } = visibleExtremes()
  const lines: { price: number; color: string; title: string }[] = []
  if (high) lines.push({ price: high.high, color: '#e03131', title: '最高' })
  if (low) lines.push({ price: low.low, color: '#0f9d58', title: '最低' })
  const isM = isMobileChart()
  extremeLines = lines.map((l) =>
    candleSeries!.createPriceLine({
      price: l.price,
      color: l.color,
      lineWidth: 1,
      lineStyle: LineStyle.Dashed,
      axisLabelVisible: !isM,
      title: isM ? '' : l.title,
    }),
  )
  innerPricePrimitive?.update()
}

/** 可视区间变化时重算最高/最低点，并记录用户手动缩放与平移状态 */
function onVisibleRangeChange() {
  syncFocusFollowWithView()
  refreshManualLevelOverlay()
  if (props.showExtremes) {
    syncExtremes()
    markersApi?.setMarkers(buildMarkers())
  }
  innerPricePrimitive?.update()
  updateCountdown()

  if (!isRestoringView && chart && candleSeries && candleSeries.data().length > 0) {
    const logical = chart.timeScale().getVisibleLogicalRange()
    if (logical && Number.isFinite(logical.from) && Number.isFinite(logical.to)) {
      updateLastViewFromRange(logical)
      if (isMobileChart() && !props.isFullscreen) {
        capturePortraitView()
      }
    }
  }
}

/** 画出每个N形态的 S0→S1→S2 连线；箱体只画上下轨横线 */
function syncPatternLines() {
  if (!chart) return
  for (const line of patternLines) chart.removeSeries(line)
  patternLines = []
  const seenBoxRails = new Set<string>()
  for (const sig of props.signals) {
    if (sig.level === 'box') {
      if (!sig.box) continue
      const addRail = (price: number) => {
        const key = `${price}|${sig.box!.first_ts}|${sig.box!.last_ts}`
        if (seenBoxRails.has(key)) return
        seenBoxRails.add(key)
        const line = chart!.addSeries(LineSeries, {
          color: BOX_COLOR,
          lineWidth: 1,
          lineStyle: LineStyle.Solid,
          lastValueVisible: false,
          priceLineVisible: false,
          crosshairMarkerVisible: false,
        })
        line.setData([
          { time: toTs(sig.box!.first_ts) as Time, value: price },
          { time: toTs(sig.box!.last_ts) as Time, value: price },
        ])
        patternLines.push(line)
      }
      addRail(sig.box.upper)
      addRail(sig.box.lower)
      continue
    }
    const pts = [sig.s0, sig.s1, sig.s2]
    if (pts.some((p) => !p.ts || p.price <= 0)) continue
    const line = chart.addSeries(LineSeries, {
      color: sig.direction === 'up' ? PATTERN_UP_COLOR : PATTERN_DOWN_COLOR,
      lineWidth: 1,
      lineStyle: LineStyle.Solid,
      lastValueVisible: false,
      priceLineVisible: false,
      crosshairMarkerVisible: false,
    })
    line.setData(pts.map((p) => ({ time: toTs(p.ts) as Time, value: p.price })))
    patternLines.push(line)
  }
}

/** 重建当前周期 MA20 长期趋势线（独立 series，不混入 N 形态连线） */
function syncTrendSeries() {
  if (!chart) return
  if (!trendVisible.value) {
    trendSeries?.applyOptions({ visible: false })
    return
  }
  const data = buildTrendData()
  if (!trendSeries && !data.length) return
  if (!trendSeries) trendSeries = chart.addSeries(LineSeries, {
    color: 'rgba(37, 99, 235, 0.85)',
    lineWidth: 1,
    lineStyle: LineStyle.Solid,
    lastValueVisible: true,
    priceLineVisible: false,
    crosshairMarkerVisible: false,
  })
  trendSeries.applyOptions({ visible: true })
  trendSeries.setData(data)
}

function updateLastViewFromRange(range: { from: number; to: number } | null) {
  if (!range || !chart) return
  const priceApi = chart.priceScale('right')
  const priceRange = priceApi.getVisibleRange()
  lastView = {
    from: range.from,
    to: range.to,
    totalAtCapture: props.rows.length,
    symbol: props.symbol,
    timeframe: props.timeframe,
    priceRange: priceRange ? { from: priceRange.from, to: priceRange.to } : null,
    priceAutoScale: priceApi.options().autoScale,
  }
}

function capturePortraitView() {
  if (!chart || !candleSeries || props.rows.length === 0) return
  const logical = chart.timeScale().getVisibleLogicalRange()
  if (logical) {
    portraitSavedView = {
      from: logical.from,
      to: logical.to,
      span: Math.max(1, logical.to - logical.from),
      symbol: props.symbol,
      timeframe: props.timeframe,
      totalAtCapture: props.rows.length,
    }
  }
}

function restorePortraitView(): { from: number; to: number } | null {
  if (!chart || !candleSeries || props.rows.length === 0) return null
  const total = props.rows.length
  if (
    portraitSavedView &&
    portraitSavedView.symbol === props.symbol &&
    portraitSavedView.timeframe === props.timeframe
  ) {
    const span = Math.min(portraitSavedView.span, total)
    const maxTo = total - 0.5 + rightGapBars(span)
    let to: number
    let from: number
    const wasAtLatest =
      portraitSavedView.totalAtCapture > 0 &&
      portraitSavedView.to >= portraitSavedView.totalAtCapture - 1 - rightGapBars(span) - 1e-3
    if (wasAtLatest) {
      to = maxTo
      from = Math.max(-0.5, to - span)
    } else {
      to = Math.min(maxTo, portraitSavedView.to)
      from = Math.max(-0.5, to - span)
    }
    isRestoringView = true
    chart.timeScale().setVisibleLogicalRange({ from, to })
    isRestoringView = false
    const result = { from, to }
    updateLastViewFromRange(result)
    return result
  } else {
    return applyDefaultView()
  }
}

function applyDefaultView(): { from: number; to: number } | null {
  if (!chart) return null
  // 空图表（数据尚未写入）上设置视图会污染时间轴的间距状态，等数据就位后再校准
  if (!candleSeries || candleSeries.data().length === 0) return null
  const total = props.rows.length
  if (total === 0) return null
  const visible = Math.min(displayKNum.value, total)
  // 右边界放在最后一根K线右侧留出空白（最后一根K线中心在逻辑坐标 total-1 处）
  const to = total - 0.5 + rightGapBars(visible)
  const from = Math.max(-0.5, to - visible)
  isRestoringView = true
  chart.timeScale().setVisibleLogicalRange({ from, to })
  clampMinBarSpacing({ from, to })
  isRestoringView = false
  const result = { from, to }
  updateLastViewFromRange(result)
  return result
}

/** 兜底：若K线间距小于 MIN_BAR_SPACING，收窄可见范围直到间距达标（右边缘不动）。
 *  pendingRange：刚调用 setVisibleLogicalRange 请求、尚未生效的范围。
 *  必须基于“待应用的范围”而不是 setVisibleLogicalRange 之后立刻读取的旧范围，
 *  否则旧范围（无右侧留白）会覆盖掉刚请求的带留白范围，导致右侧留白失效。 */
function clampMinBarSpacing(pendingRange?: { from: number; to: number }) {
  if (!chart || !container.value) return
  if (!candleSeries || candleSeries.data().length === 0) return
  const width = container.value.clientWidth
  const total = props.rows.length
  if (!width || total <= 0) return
  const ts = chart.timeScale()
  const logical = pendingRange ?? ts.getVisibleLogicalRange()
  if (!logical) return
  // 手机端屏幕较窄，间距必须允许展示用户配置的默认根数；桌面端也至少保证 displayKNum 不被强制截断
  const minSpacing = isMobileChart()
    ? Math.min(1.5, width / Math.max(1, displayKNum.value))
    : minBarSpacing.value
  const maxSpan = Math.max(displayKNum.value, width / minSpacing)
  const span = logical.to - logical.from
  if (span <= maxSpan) return
  const from = Math.max(-0.5, logical.to - maxSpan)
  ts.setVisibleLogicalRange({ from, to: logical.to })
}

function updatePriceExtent() {
  if (!props.rows.length) {
    priceExtent = 1
    return
  }
  let hi = -Infinity
  let lo = Infinity
  for (const r of props.rows) {
    if (r.high > hi) hi = r.high
    if (r.low < lo) lo = r.low
  }
  priceExtent = Math.max(1e-9, hi - lo)
}

const volPaneTop = ref(0)

function updateVolPaneTop() {
  if (!chart || !container.value) return
  const h = container.value.clientHeight
  if (h <= 0) return
  const ratio = props.isFullscreen ? 0.86 : 0.82
  try {
    const pane0 = chart.paneSize(0)
    if (pane0 && pane0.height > h * 0.65 && pane0.height < h * 0.95) {
      volPaneTop.value = pane0.height
      return
    }
  } catch {}
  volPaneTop.value = Math.round(h * ratio)
}

/** 分配窗格高度：全屏时 86%/14% 最大化K线高度与优良宽高比；默认 82%/18% */
function applyPaneHeights() {
  if (!chart) return
  const panes = chart.panes()
  if (panes.length < 2) return

  const isFs = props.isFullscreen
  panes[0].setStretchFactor(isFs ? 860 : 820)
  panes[1].setStretchFactor(isFs ? 140 : 180)

  updateVolPaneTop()
}

/** 保存当前视图作为全局缩放状态（横轴 + 价格轴）。 */
function captureView() {
  if (!chart || !props.rows.length) return
  const logical = chart.timeScale().getVisibleLogicalRange()
  if (!logical) return
  const priceApi = chart.priceScale('right')
  const priceRange = priceApi.getVisibleRange()
  lastView = {
    from: logical.from,
    to: logical.to,
    totalAtCapture: lastDataCount,
    symbol: props.symbol,
    timeframe: props.timeframe,
    priceRange: priceRange ? { from: priceRange.from, to: priceRange.to } : null,
    priceAutoScale: priceApi.options().autoScale,
  }
}

/** 丢弃短数据瞬态留下的缩放状态：
 *  保存视图时数据量不足默认显示根数、且视图覆盖了当时全部K线（被“撑满”），
 *  而现在数据明显变多——说明那是临时短数据（品种切换中间态/初始数据很少等）。
 *  若继续沿用该跨度，图表会卡在“几根巨大K线”的放大状态。此时回到默认视图。 */
function dropStaleView(total: number) {
  if (!lastView) return
  // 同一品种与周期且只是实时拼桶数据正常增长，绝不能丢弃用户视图
  if (
    lastView.symbol === props.symbol &&
    lastView.timeframe === props.timeframe &&
    total - lastView.totalAtCapture < Math.max(10, displayKNum.value / 2)
  ) {
    return
  }
  const span = lastView.to - lastView.from
  const capturedTotal = lastView.totalAtCapture
  if (
    capturedTotal > 0 &&
    capturedTotal < displayKNum.value &&
    span >= capturedTotal - 0.5 &&
    total > capturedTotal
  ) {
    lastView = null
  }
}

/** 把全局视图套用到当前数据：优先保持原窗口位置（含右侧空白），数据不足时贴右端显示同样数量的K线。
 *  同品种实时数据更新时也恢复手动价格区间，避免正在形成的K线一到来就重置 Ctrl+滚轮缩放。 */
function restoreView(): { from: number; to: number } | null {
  if (!chart) return null
  if (!candleSeries || candleSeries.data().length === 0) return null
  const priceApi = chart.priceScale('right')
  dropStaleView(props.rows.length)
  if (!lastView) {
    priceApi.setAutoScale(true)
    return applyDefaultView()
  }
  const total = props.rows.length
  const span = lastView.to - lastView.from
  let from = lastView.from
  let to = lastView.to
  if (total > 0) {
    const maxTo = total - 0.5 + rightGapBars(Math.min(span, total))
    const wasMaxToCapture = lastView.totalAtCapture - 0.5 + rightGapBars(Math.min(span, lastView.totalAtCapture))
    const wasAtLatest =
      lastView.totalAtCapture > 0 &&
      lastView.to >= wasMaxToCapture - 1.5
    if (wasAtLatest) {
      to = maxTo
      from = Math.max(-0.5, to - span)
    } else {
      from = Math.max(-0.5, Math.min(maxTo - span, from))
      to = from + span
    }
  }
  isRestoringView = true
  chart.timeScale().setVisibleLogicalRange({ from, to })
  isRestoringView = false

  // 跨品种时绝对不能恢复旧品种的价格区间，强制开启自动缩放
  if (lastView.symbol !== props.symbol) {
    priceApi.setAutoScale(true)
  } else if (!lastView.priceAutoScale && lastView.priceRange) {
    priceApi.setAutoScale(false)
    priceApi.setVisibleRange(lastView.priceRange)
  } else {
    priceApi.setAutoScale(true)
  }
  const result = { from, to }
  updateLastViewFromRange(result)
  return result
}

/** 切换品种/周期时：保留当前缩放级别（可见K线根数），但视图贴到新数据最右端并留出右侧空白 */
function applySwitchView(span: number): { from: number; to: number } | null {
  if (!chart) return null
  if (!candleSeries || candleSeries.data().length === 0) return null
  const total = props.rows.length
  if (total === 0) return null
  const visible = Math.min(span, total)
  const to = total - 0.5 + rightGapBars(visible)
  const from = Math.max(-0.5, to - span)
  isRestoringView = true
  chart.timeScale().setVisibleLogicalRange({ from, to })
  isRestoringView = false
  // 纵轴自动适配新品种的价格区间，避免因价格水平不同导致画面空白
  chart.priceScale('right').setAutoScale(true)
  const result = { from, to }
  updateLastViewFromRange(result)
  return result
}

function focusRow(): KlineRow | null {
  return focusIndex >= 0 && focusIndex < props.rows.length ? props.rows[focusIndex] : null
}

/** 图例显示当前焦点K线的开高低收，并向外同步当前高亮K线数据 */
function renderFocusLegend() {
  const row = focusRow()
  if (!row) {
    if (legend.value) legend.value.innerHTML = 'N趋势 K线'
    emit('crosshair-candle', null)
    return
  }
  const time = toTs(row.ts) as Time
  if (legend.value) {
    legend.value.innerHTML = formatLegend(
      { time, open: row.open, high: row.high, low: row.low, close: row.close },
      time,
    )
  }
  if (pinnedTs) {
    emit('crosshair-candle', {
      time: row.ts,
      open: row.open,
      high: row.high,
      low: row.low,
      close: row.close,
    })
  } else {
    emit('crosshair-candle', null)
  }
}

/** 更新焦点K线的十字光标与图例；数据尚未就绪时清除光标 */
function syncFocus() {
  if (!chart || !candleSeries) return
  const row = focusRow()
  if (!row) {
    chart.clearCrosshairPosition()
    renderFocusLegend()
    return
  }
  chart.setCrosshairPosition(row.close, toTs(row.ts) as Time, candleSeries)
  renderFocusLegend()
}

/** 焦点到可视区边缘时，让画面自动跟随一根，保持焦点K线可见 */
function ensureFocusVisible(pendingRange?: { from: number; to: number }) {
  if (!chart) return
  if (focusIndex < 0 || focusIndex >= props.rows.length) return
  const ts = chart.timeScale()
  // setVisibleLogicalRange() 只会在 lightweight-charts 下一轮绘制时生效。
  // 实时追加一根K线后，优先基于 restoreView() 刚提交的目标范围计算跟随，
  // 避免读到 setData() 后的旧范围并用第二次调用覆盖掉用户的缩放状态。
  const logical = pendingRange ?? ts.getVisibleLogicalRange()
  if (!logical) return
  const total = props.rows.length
  const span = logical.to - logical.from
  const maxTo = total - 0.5 + rightGapBars(Math.min(span, total))
  let from = Number(logical.from)
  let to = Number(logical.to)
  if (focusIndex < logical.from) {
    to = Math.min(maxTo, logical.to - (logical.from - focusIndex))
    from = Math.max(-0.5, to - span)
  } else if (focusIndex > logical.to) {
    from = Math.min(maxTo - span, logical.from + (focusIndex - logical.to))
    to = from + span
  } else {
    return
  }
  ts.setVisibleLogicalRange({ from, to })
}

/** 手动拖动/缩放离开最新K线后停止自动跟随；回到最新区域时再恢复跟随 */
function syncFocusFollowWithView() {
  if (!chart || props.rows.length === 0) return
  if (pinnedTs) return
  const logical = chart.timeScale().getVisibleLogicalRange()
  if (!logical) return
  const span = logical.to - logical.from
  const maxTo = props.rows.length - 0.5 + rightGapBars(Math.min(span, props.rows.length))
  focusFollowsLatest = Number(logical.to) >= maxTo - 1.5
}

/** 定位复盘形态：优先精确匹配，匹配不到时取时间上最接近的K线 */
function nearestRowIndex(ts: string): number {
  const target = toTs(ts)
  let best = -1
  let bestDiff = Number.POSITIVE_INFINITY
  for (let i = 0; i < props.rows.length; i++) {
    const diff = Math.abs(toTs(props.rows[i].ts) - target)
    if (diff < bestDiff) {
      bestDiff = diff
      best = i
    }
  }
  return best
}

/** 把目标K线放到可视区中央，保留当前缩放级别；开启“右侧聚焦”时则将目标置于最右侧（无后视） */
function centerFocusView(index: number) {
  if (!chart || props.rows.length === 0) return
  const ts = chart.timeScale()
  const replay = props.zoneReplay
  if (replay) {
    const first = nearestRowIndex(replay.viewStart ?? (props.timeframe === '5m' && (replay.trade || replay.viewEnd)
      ? replay.trade?.entry ?? replay.visit : replay.formed))
    const last = nearestRowIndex(replay.viewEnd ?? replay.trade?.exit ?? replay.reaction?.ts ?? replay.visit)
    if (first >= 0 && last >= first) {
      const padding = Math.max(6, Math.ceil((last - first) * .12))
      ts.setVisibleLogicalRange({ from: Math.max(-.5, first - padding), to: last + padding })
      return
    }
  }
  const logical = ts.getVisibleLogicalRange()
  const total = props.rows.length
  const span = Math.max(1, Math.min(logical ? Number(logical.to - logical.from) : displayKNum.value, total))
  const maxTo = total - 0.5 + rightGapBars(Math.min(span, total))
  let from: number
  let to: number
  if (settingsStore.settings.ui.chart_review_focus_right) {
    const gap = rightGapBars(Math.min(span, total))
    const rightMaxTo = total - 0.5 + gap + 2
    to = index + 0.5 + gap + 2
    from = to - span
    if (from < -0.5) {
      from = -0.5
      to = from + span
    }
    if (to > rightMaxTo) {
      to = rightMaxTo
      from = Math.max(-0.5, to - span)
    }
  } else {
    const half = span / 2
    from = Math.max(-0.5, index - half)
    to = Math.min(maxTo, index + half)
    if (to - from < span - 1e-6) {
      if (from <= -0.5 + 1e-6) to = from + span
      else from = to - span
    }
  }
  isRestoringView = true
  ts.setVisibleLogicalRange({ from, to })
  isRestoringView = false
  const priceApi = chart.priceScale('right')
  const priceRange = priceApi.getVisibleRange()
  lastView = {
    from,
    to,
    totalAtCapture: total,
    symbol: props.symbol,
    timeframe: props.timeframe,
    priceRange: priceRange ? { from: priceRange.from, to: priceRange.to } : null,
    priceAutoScale: priceApi.options().autoScale,
  }
}

/** 复盘模式自动定位：数据未就绪时先记下，等K线到位后再聚焦；带重试避免时序竞态（50%不聚焦） */
let focusRetryTimer: ReturnType<typeof setTimeout> | null = null
let focusRetryCount = 0
function tryApplyPendingFocus(): boolean {
  if (!pendingFocusTs || !chart || props.rows.length === 0) return false
  if (!rowsMatchRequest()) {
    const t = toTs(pendingFocusTs)
    const firstTs = props.rows.length ? toTs(props.rows[0].ts) : t
    const lastTs = props.rows.length ? toTs(props.rows[props.rows.length-1].ts) : t
    if (t < firstTs - 7*24*3600 || t > lastTs + 7*24*3600) {
      return false
    }
  }
  const idx = nearestRowIndex(pendingFocusTs)
  if (idx < 0) return false
  pendingFocusTs = null
  focusRetryCount = 0
  focusIndex = idx
  pinnedTs = props.rows[idx].ts
  focusFollowsLatest = false
  syncFocus()
  centerFocusView(focusIndex)
  nextTick(() => {
    if (focusIndex === idx && chart) {
      centerFocusView(focusIndex)
      const lr = chart!.timeScale().getVisibleLogicalRange()
      if (lr && (idx < lr.from || idx > lr.to)) {
        centerFocusView(focusIndex)
      }
    }
  })
  return true
}
function scheduleFocusRetry() {
  if (focusRetryTimer) clearTimeout(focusRetryTimer)
  if (focusRetryCount >= 50) {
    focusRetryCount = 0
    return
  }
  focusRetryCount++
  focusRetryTimer = setTimeout(() => {
    focusRetryTimer = null
    if (!pendingFocusTs) return
    if (tryApplyPendingFocus()) return
    scheduleFocusRetry()
  }, 60)
}
function focusAtTs(ts: string | null) {
  pendingFocusTs = ts || null
  focusRetryCount = 0
  if (!pendingFocusTs) {
    if (focusRetryTimer) { clearTimeout(focusRetryTimer); focusRetryTimer = null }
    pinnedTs = null
    focusFollowsLatest = true
    chart?.clearCrosshairPosition()
    if (props.rows.length) {
      focusIndex = props.rows.length - 1
      renderFocusLegend()
    }
    return
  }
  if (tryApplyPendingFocus()) {
    if (focusRetryTimer) { clearTimeout(focusRetryTimer); focusRetryTimer = null }
    return
  }
  scheduleFocusRetry()
}
function stepCandles(dir: number) {
  if (!chart) return
  if (!candleSeries || candleSeries.data().length === 0) return
  if (props.rows.length <= 0) return
  if (focusIndex < 0 || focusIndex >= props.rows.length) focusIndex = props.rows.length - 1
  const next = focusIndex + (dir < 0 ? -1 : 1)
  if (next < 0 || next >= props.rows.length) return
  focusIndex = next
  pinnedTs = props.rows[next].ts
  focusFollowsLatest = next === props.rows.length - 1
  syncFocus()
  ensureFocusVisible()
}

/** 重建跳空灰底图层 */
function syncGaps() {
  if (!chart || !candleSeries) return
  if (gapPrimitive) {
    candleSeries.detachPrimitive(gapPrimitive)
    gapPrimitive = null
  }
  const gaps = computePriceGaps(props.rows, props.timeframe)
  if (!gaps.length) return
  gapPrimitive = new GapPrimitive(chart, candleSeries, gaps)
  candleSeries.attachPrimitive(gapPrimitive)
}

function syncManualLevels() {
  if (!chart || !candleSeries) return
  if (manualLevelPrimitive) {
    candleSeries.detachPrimitive(manualLevelPrimitive)
    manualLevelPrimitive = null
  }
  const levels = drawableManualLevels()
  if (!levels.length || !props.rows.length) return
  manualLevelPrimitive = new ManualLevelPrimitive(chart, candleSeries, levels, props.rows)
  candleSeries.attachPrimitive(manualLevelPrimitive)
}

function computeRollovers(): Time[] {
  return props.rows.filter((r) => !!r.rollover).map((r) => toTs(r.ts) as Time)
}

/** 重建换月竖线图层 */
function syncRollovers() {
  if (!chart || !candleSeries) return
  if (rolloverPrimitive) {
    candleSeries.detachPrimitive(rolloverPrimitive)
    rolloverPrimitive = null
  }
  const times = computeRollovers()
  if (!times.length) return
  rolloverPrimitive = new RolloverPrimitive(chart, times)
  candleSeries.attachPrimitive(rolloverPrimitive)
}

function rowAt(ts: string): KlineRow | undefined {
  const target = toTs(ts)
  return props.rows.find((r) => toTs(r.ts) === target)
}

/** 事件文字统一走带避让的标签层，避免S0/S1/S2与预警/触发/出场互相压住 */
function buildEventLabels(): EventLabelData[] {
  const labels: EventLabelData[] = []
  const ex = props.reviewExit
  const seenBoxLabels = new Set<string>()
  for (const s of props.signals) {
    const color = s.direction === 'up' ? '#d64545' : '#0e9f6e'
    const swingSide = (isHigh: boolean): 'above' | 'below' => (isHigh ? 'above' : 'below')
    if (s.level === 'box' && s.box) {
      const boxKey = `${s.box.upper}|${s.box.lower}|${s.box.first_ts}|${s.box.last_ts}`
      if (!seenBoxLabels.has(boxKey)) {
        seenBoxLabels.add(boxKey)
        labels.push({
          time: toTs(s.box.first_ts),
          text: '下轨',
          color: BOX_COLOR,
          price: s.box.lower,
          priority: 0,
          side: 'below',
        })
        labels.push({
          time: toTs(s.box.last_ts),
          text: '上轨',
          color: BOX_COLOR,
          price: s.box.upper,
          priority: 0,
          side: 'above',
        })
      }
    } else if (s.level !== 'box') {
      labels.push({
        time: toTs(s.s0.ts),
        text: 'S0',
        color,
        price: s.s0.price,
        priority: 0,
        side: swingSide(s.s0.is_high),
      })
      labels.push({
        time: toTs(s.s1.ts),
        text: 'S1',
        color,
        price: s.s1.price,
        priority: 0,
        side: swingSide(s.s1.is_high),
      })
      labels.push({
        time: toTs(s.s2.ts),
        text: 'S2',
        color,
        price: s.s2.price,
        priority: 0,
        side: swingSide(s.s2.is_high),
        marker: 'square',
      })
    }

    if (s.warning_ts) {
      const row = rowAt(s.warning_ts)
      if (row) {
        labels.push({
          time: toTs(s.warning_ts),
          text: s.level === 'box' ? '箱体预警' : '预警',
          color: s.level === 'box' ? BOX_COLOR : '#b45309',
          price: s.direction === 'up' ? row.low : row.high,
          priority: 1,
          side: s.direction === 'up' ? 'below' : 'above',
        })
      }
    }

    const triggerTs = s.trigger_ts
    if (triggerTs) {
      const row = rowAt(triggerTs)
      if (row) {
        labels.push({
          time: toTs(triggerTs),
          text: '触发',
          color: '#c0392b',
          price: s.direction === 'up' ? row.high : row.low,
          priority: 2,
          side: s.direction === 'up' ? 'above' : 'below',
        })
      }
    }

    if (s.trigger_ts && s.vol_ratio != null && s.vol_confirmed) {
      const row = rowAt(s.trigger_ts)
      if (row) {
        labels.push({
          time: toTs(s.trigger_ts),
          text: `量能${s.vol_ratio.toFixed(1)}×`,
          color: '#0f766e',
          price: row.high,
          priority: 3,
          side: 'above',
        })
      }
    }
  }

  // 单K裸K独立提醒：锤/针 在形态所在K线上方/下方打点 priority 5
  const sbList = props.singleBars
  if (sbList?.length) {
    const now = Date.now()
    for (const sb of sbList) {
      if (!sb || sb.timeframe !== props.timeframe) continue
      if (now > sb.expireTime) continue
      const row = rowAt(sb.trigger_bar_ts)
      const time = toTs(sb.trigger_bar_ts) as Time
      const isHammer = sb.kind === 'hammer'
      const price = isHammer
        ? (row ? row.low : (sb.low || null))
        : (row ? row.high : (sb.high || null))
      labels.push({
        time,
        text: isHammer ? '下影锤' : '上影锤',
        color: SINGLE_BAR_COLORS[sb.kind].chart,
        price,
        priority: 5,
        side: isHammer ? 'below' : 'above',
      })
    }
  }

  if (ex?.ts && ex.price != null && ex.price > 0) {
    const rText = ex.r == null ? '' : ` ${ex.r >= 0 ? '+' : ''}${ex.r.toFixed(2)}R`
    labels.push({
      time: toTs(ex.ts),
      text: `出场${rText}`,
      color: '#6d28d9',
      price: ex.price,
      priority: 4,
      side: 'above',
    })
  }
  return labels
}

watch(() => props.singleBars, () => { syncEventLabels() })

watch(() => props.isMobile, (mobile) => {
  if (!chart) return
  const isM = mobile ?? isMobileChart()
  chart.applyOptions({
    rightPriceScale: { visible: !isM },
  })
  chart.priceScale('vol', 1).applyOptions({ visible: !isM })
})

watch(() => props.isFullscreen, (fs) => {
  if (!chart || !container.value) return
  if (fs) {
    // 进入全屏前，妥善保存当前竖屏视图跨度与位置
    capturePortraitView()
    fsTransitionState = 'entering'
  } else {
    // 退出全屏，标记过渡期以在尺寸变回竖屏时恢复竖屏视图
    fsTransitionState = 'exiting'
  }

  if (fsTransitionTimer) clearTimeout(fsTransitionTimer)
  fsTransitionTimer = setTimeout(() => {
    fsTransitionState = null
    fsTransitionTimer = null
  }, 800)

  nextTick(() => {
    if (!chart || !container.value) return
    const width = container.value.clientWidth
    const height = container.value.clientHeight
    if (width > 0 && height > 0) {
      lastObservedWidth = width
      lastObservedHeight = height
      chart.applyOptions({
        width,
        height,
        layout: {
          fontSize: fs ? 10 : (isMobileChart() ? 10 : 12),
        },
      })
      applyPaneHeights()
    }
    if (fs) {
      applyDefaultView()
    } else {
      restorePortraitView()
    }
  })
})

function syncEventLabels() {
  if (!chart || !candleSeries) return
  if (eventLabelPrimitive) {
    candleSeries.detachPrimitive(eventLabelPrimitive)
    eventLabelPrimitive = null
  }
  const labels = buildEventLabels()
  const aboveCount = labels.filter((l) => l.side === 'above').length
  const belowCount = labels.filter((l) => l.side === 'below').length
  const baseTop = getPriceScaleTop()
  chart.priceScale('right').applyOptions({
    scaleMargins: {
      top: Math.min(0.28, Math.max(baseTop, baseTop + aboveCount * 0.025)),
      bottom: Math.min(0.2, Math.max(PRICE_SCALE_BOTTOM, 0.04 + belowCount * 0.02)),
    },
  })
  if (!labels.length) return
  eventLabelPrimitive = new EventLabelPrimitive(chart, candleSeries, labels)
  candleSeries.attachPrimitive(eventLabelPrimitive)
}

let prevSymbol: string | null = null
let prevTimeframe: string | null = null

/** 当前 rows 是否真的属于 props 指定的品种/周期。
 *  切换品种/周期时后端尚未返回新数据前，组件会先收到「旧数据+新品种」的中间态，
 *  用它判断可以避免中间态提前消耗掉切换状态、导致新数据到达后被当成普通刷新 */
function rowsMatchRequest(): boolean {
  if (!props.rows.length) return false
  const first = props.rows[0]
  const last = props.rows[props.rows.length - 1]
  if (!first || first.timeframe !== props.timeframe) return false
  if (!last || last.timeframe !== props.timeframe) return false

  // 换月/连续合约：品种字母前缀相同即视为同一品种（如 MA001 vs MA、MA2409 vs MA001）
  const b = props.symbol.replace(/[^A-Za-z]/g, '')
  const checkSym = (sym: string) => {
    if (sym === props.symbol) return true
    const a = sym.replace(/[^A-Za-z]/g, '')
    return !!a && !!b && a === b
  }
  return checkSym(first.symbol) && checkSym(last.symbol)
}

/** 数据变化时：沿用当前缩放/平移状态（无记录则默认视图）；
 *  切换品种/周期则贴到新数据最右端并留出右侧空白，避免最新K线紧贴右边界。
 *  数据与请求的品种/周期不一致（切换中间态）时跳过视图处理，等新数据到达再切换 */
function renderData() {
  if (!chart || !candleSeries || !volumeSeries) return
  // 空数据时清空图表，避免残留旧品种
  if (!props.rows.length) {
    candleSeries.setData([])
    volumeSeries.setData([])
    if (gapPrimitive && candleSeries) {
      candleSeries.detachPrimitive(gapPrimitive)
      gapPrimitive = null
    }
    if (rolloverPrimitive && candleSeries) {
      candleSeries.detachPrimitive(rolloverPrimitive)
      rolloverPrimitive = null
    }
    return
  }
  if (!rowsMatchRequest()) {
    //   `== 跳过渲染: 行${props.rows.length} 首行${props.rows[0] ? props.rows[0].symbol + '/' + props.rows[0].timeframe : '-'} 请求${props.symbol}/${props.timeframe}`,
    // )
    return
  }
  const renderStarted = performance.now()
  const isSwitch = prevSymbol !== props.symbol || prevTimeframe !== props.timeframe
  prevSymbol = props.symbol
  prevTimeframe = props.timeframe

  // 判断是否可以进行轻量级单根更新/追加（实时拼桶场景，避免整表重建打断缩放手势或重置画布）
  const seriesData = candleSeries.data()
  const seriesLen = seriesData.length
  const rowsLen = props.rows.length
  const isIncrementalUpdate =
    !isSwitch &&
    seriesLen > 0 &&
    rowsLen >= seriesLen &&
    rowsLen - seriesLen <= 1 &&
    lastDataCount === seriesLen &&
    (rowsLen === seriesLen
      ? (toTs(props.rows[rowsLen - 1].ts) as Time) === seriesData[seriesLen - 1].time
      : (toTs(props.rows[rowsLen - 2].ts) as Time) === seriesData[seriesLen - 1].time)

  let targetRange: { from: number; to: number } | null = null

  if (isIncrementalUpdate) {
    updatePriceExtent()
    if (rowsLen === seriesLen) {
      // 场景 1：当前拼桶K线内部价格跳动（同一根K线的高/低/收变动）
      const lastRow = props.rows[rowsLen - 1]
      candleSeries.update({
        time: toTs(lastRow.ts) as Time,
        open: lastRow.open,
        high: lastRow.high,
        low: lastRow.low,
        close: lastRow.close,
      })
      volumeSeries.update({
        time: toTs(lastRow.ts) as Time,
        value: lastRow.volume,
        color: lastRow.close >= lastRow.open ? 'rgba(224, 49, 49, 0.45)' : 'rgba(15, 157, 88, 0.45)',
      })
    } else {
      // 场景 2：新桶成形（追加了一根新K线），同时前一根K线已收盘落定
      if (rowsLen >= 2) {
        const prevRow = props.rows[rowsLen - 2]
        candleSeries.update({
          time: toTs(prevRow.ts) as Time,
          open: prevRow.open,
          high: prevRow.high,
          low: prevRow.low,
          close: prevRow.close,
        })
        volumeSeries.update({
          time: toTs(prevRow.ts) as Time,
          value: prevRow.volume,
          color: prevRow.close >= prevRow.open ? 'rgba(224, 49, 49, 0.45)' : 'rgba(15, 157, 88, 0.45)',
        })
      }
      const lastRow = props.rows[rowsLen - 1]
      candleSeries.update({
        time: toTs(lastRow.ts) as Time,
        open: lastRow.open,
        high: lastRow.high,
        low: lastRow.low,
        close: lastRow.close,
      })
      volumeSeries.update({
        time: toTs(lastRow.ts) as Time,
        value: lastRow.volume,
        color: lastRow.close >= lastRow.open ? 'rgba(224, 49, 49, 0.45)' : 'rgba(15, 157, 88, 0.45)',
      })

      // 追加新K线后：如果用户之前处于最右侧最新K线，平滑推进1格并保留用户的缩放跨度
      const span = lastView ? Math.max(1, lastView.to - lastView.from) : Math.min(displayKNum.value, rowsLen)
      const wasMaxToCapture = (lastView?.totalAtCapture ?? 0) - 0.5 + rightGapBars(Math.min(span, lastView?.totalAtCapture ?? rowsLen))
      const wasAtLatest =
        lastView != null &&
        lastView.totalAtCapture > 0 &&
        lastView.to >= wasMaxToCapture - 1.5
      if (wasAtLatest) {
        const maxTo = rowsLen - 0.5 + rightGapBars(Math.min(span, rowsLen))
        const to = maxTo
        const from = Math.max(-0.5, to - span)
        isRestoringView = true
        chart.timeScale().setVisibleLogicalRange({ from, to })
        isRestoringView = false
        targetRange = { from, to }
        updateLastViewFromRange(targetRange)
      }
    }
    lastDataCount = rowsLen
    refreshManualLevelOverlay()
  } else {
    isRestoringView = true
    captureView()
    updatePriceExtent()
    candleSeries.setData(buildCandles())
    volumeSeries.setData(buildVolumes())
    lastDataCount = props.rows.length
    syncGaps()
    syncRollovers()
    syncManualLevels()
    refreshManualLevelOverlay()

    if (isSwitch) {
      dropStaleView(props.rows.length)
      const span = lastView
        ? Math.min(lastView.to - lastView.from, props.rows.length)
        : Math.min(displayKNum.value, props.rows.length)
      targetRange = applySwitchView(span)
    } else {
      targetRange = restoreView()
    }
    isRestoringView = false
  }

  // 维护焦点K线：若用户显式固定了K线，按时间戳稳定追踪，绝不抢焦
  if (pinnedTs) {
    const idx = props.rows.findIndex((r) => r.ts === pinnedTs)
    if (idx >= 0) {
      focusIndex = idx
    } else {
      // 找不到原时间戳（如跨品种切换），解除固定
      pinnedTs = null
      focusFollowsLatest = true
      focusIndex = props.rows.length - 1
    }
  } else if (isSwitch || focusFollowsLatest || focusIndex < 0 || focusIndex >= props.rows.length) {
    focusIndex = props.rows.length - 1
    if (isSwitch) {
      focusFollowsLatest = true
      pinnedTs = null
    }
  }

  let focusNeedsCenter = false
  let focusIdxForCenter = -1
  if (pendingFocusTs) {
    const idx = nearestRowIndex(pendingFocusTs)
    if (idx >= 0) {
      pendingFocusTs = null
      focusRetryCount = 0
      if (focusRetryTimer) { clearTimeout(focusRetryTimer); focusRetryTimer = null }
      focusIndex = idx
      pinnedTs = props.rows[idx].ts
      focusFollowsLatest = false
      focusNeedsCenter = true
      focusIdxForCenter = idx
    }
  }

  // 状态同步：
  // 1. 若鼠标正在悬停：保持该K线图例与顶栏更新，决不调用 setCrosshairPosition 抢夺鼠标十字坐标！
  // 2. 若焦点已固定：保持固定K线的十字光标与图例
  // 3. 既无悬停也无固定（日常行情跳动）：仅刷新图例文字，不强加十字光标
  if (isHovering && hoveredTime != null) {
    const hoveredRow = props.rows.find((r) => (toTs(r.ts) as Time) === hoveredTime)
    if (hoveredRow) {
      if (legend.value) {
        legend.value.innerHTML = formatLegend(
          { time: hoveredTime, open: hoveredRow.open, high: hoveredRow.high, low: hoveredRow.low, close: hoveredRow.close } as CandlestickData,
          hoveredTime,
        )
      }
      emit('crosshair-candle', {
        time: hoveredRow.ts,
        open: hoveredRow.open,
        high: hoveredRow.high,
        low: hoveredRow.low,
        close: hoveredRow.close,
      })
    }
  } else if (pinnedTs) {
    syncFocus()
  } else {
    renderFocusLegend()
  }

  if (focusNeedsCenter) {
    centerFocusView(focusIdxForCenter)
    const savedIdx = focusIdxForCenter
    nextTick(() => {
      if (focusIndex === savedIdx && chart) centerFocusView(savedIdx)
    })
  } else if (pendingFocusTs) {
    // 数据已就绪但仍有未消耗的 pending（极端时序），再约一次
    scheduleFocusRetry()
  }
  const renderMs = performance.now() - renderStarted
  if (isSwitch || renderMs >= 100) {
    const symbol = props.symbol
    const timeframe = props.timeframe
    const rows = props.rows.length
    requestAnimationFrame(() => reportPerformance('chart_render_finished', performance.now() - renderStarted, { symbol, timeframe, rows }))
  }
}

/** 只刷新形态标注与价位线，保留当前缩放/平移状态 */
function renderOverlays() {
  if (!chart || !candleSeries) return
  markersApi?.setMarkers(buildMarkers())
  syncPriceLines()
  syncExtremes()
  syncPatternLines()
  syncTrendSeries()
  syncEventLabels()
  syncManualLevels()
  refreshManualLevelOverlay()
  syncResearchBoxes()
}

function syncResearchBoxes() {
  if (!chart || !candleSeries) return
  if (researchPrimitive) candleSeries.detachPrimitive(researchPrimitive)
  researchPrimitive = null
  if (props.zoneLayer) {
    researchPrimitive = liveZoneOverlay(chart, candleSeries, props.zoneLayer)
  } else if (props.zoneReplay) {
    researchPrimitive = zoneReplayOverlay(chart, candleSeries, props.zoneReplay)
  } else {
    if (!researchBoxes.value.length) return
    researchPrimitive = researchBoxOverlay(chart, candleSeries, researchClosedRows.value, researchBoxes.value)
  }
  candleSeries.attachPrimitive(researchPrimitive)
}

function focusLatestResearchBox() {
  const box = researchBoxes.value[researchBoxes.value.length - 1]
  if (!box || !chart) return
  const first = researchClosedRows.value[box.startIndex]?.ts
  const last = researchClosedRows.value[box.endIndex]?.ts
  const firstIndex = props.rows.findIndex(row => row.ts === first)
  const lastIndex = props.rows.findIndex(row => row.ts === last)
  if (firstIndex < 0 || lastIndex < 0) return
  chart.timeScale().setVisibleLogicalRange({ from: firstIndex - 6, to: lastIndex + 12 })
}

function handlePointerEnter() {
  isPointerInside = true
}

function handlePointerLeave() {
  isPointerInside = false
  isHovering = false
  hoveredTime = null
  crosshairY.value = null
  crosshairPrice.value = null
  innerPricePrimitive?.update()
  if (pinnedTs) {
    syncFocus()
  } else {
    chart?.clearCrosshairPosition()
    renderFocusLegend()
    emit('crosshair-candle', null)
  }
}

function handleDblClick() {
  if (drawMode.value || levelDrag.value) return
  pinnedTs = null
  focusFollowsLatest = true
  chart?.clearCrosshairPosition()
  if (props.rows.length) {
    focusIndex = props.rows.length - 1
    renderFocusLegend()
  }
  emit('crosshair-candle', null)
}

/** Ctrl+滚轮缩放：向上(deltaY<0)放大、向下(deltaY>0)缩小；时间轴与价格轴按光标位置同步缩放。
 *  普通滚轮不在此处理，交给父容器切换品种。 */
function handleWheel(e: WheelEvent) {
  if (!e.ctrlKey) return
  if (!chart || !container.value) return
  e.preventDefault()
  const rect = container.value.getBoundingClientRect()
  const width = rect.width || 1
  const height = rect.height || 1
  const xRatio = Math.min(1, Math.max(0, (e.clientX - rect.left) / width))
  const yRatio = Math.min(1, Math.max(0, (e.clientY - rect.top) / height))

  let dy = e.deltaY
  if (e.deltaMode === 1) dy *= 16
  else if (e.deltaMode === 2) dy *= height
  // 向上滚：deltaY<0 -> factor<1 -> 可见范围变小 = 放大
  const factor = Math.exp(dy * ZOOM_SENSITIVITY)

  const timeScale = chart.timeScale()
  const logical = timeScale.getVisibleLogicalRange()
  const total = props.rows.length
  if (!logical || total <= 0) return

  const minSpan = 1
  const maxSpan = total
  const requested = (logical.to - logical.from) * factor
  const span = Math.min(maxSpan, Math.max(minSpan, requested))
  const clamped = requested < minSpan || requested > maxSpan
  const center = logical.from + (logical.to - logical.from) * xRatio
  let from = center - span * xRatio
  let to = from + span
  from = Math.max(-0.5, from)
  const maxTo = total - 0.5 + rightGapBars(Math.min(span, total))
  to = Math.min(maxTo, to)
  if (to - from < minSpan) {
    from = Math.max(-0.5, to - minSpan)
  }
  timeScale.setVisibleLogicalRange({ from, to })

  // 横轴已到极限时纵轴同步停止，避免无限缩放
  if (clamped) {
    updateLastViewFromRange({ from, to })
    return
  }

  const priceApi = chart.priceScale('right')
  const pr = priceApi.getVisibleRange()
  if (!pr || pr.to <= pr.from || priceExtent <= 0) {
    updateLastViewFromRange({ from, to })
    return
  }
  const minP = priceExtent * 0.002
  const maxP = priceExtent * 1.2
  const spanP = Math.min(maxP, Math.max(minP, (pr.to - pr.from) * factor))
  const centerP = pr.to - (pr.to - pr.from) * yRatio
  const fromP = centerP - spanP * (1 - yRatio)
  priceApi.setAutoScale(false)
  priceApi.setVisibleRange({ from: fromP, to: fromP + spanP })
  updateLastViewFromRange({ from, to })
}

function rowIndexAtCoordinate(x: number): number {
  if (!chart || !props.rows.length) return -1
  const logical = chart.timeScale().coordinateToLogical(x)
  if (logical == null) return -1
  return Math.max(0, Math.min(props.rows.length - 1, Math.round(logical)))
}

function rowIndexAtTimestamp(ts: string | null | undefined, fallback: number): number {
  if (!ts || !props.rows.length) return fallback
  const exact = props.rows.findIndex((row) => row.ts === ts)
  if (exact >= 0) return exact
  const target = Number(toTs(ts))
  if (!Number.isFinite(target)) return fallback
  let nearest = fallback
  let nearestDistance = Number.POSITIVE_INFINITY
  props.rows.forEach((row, index) => {
    const distance = Math.abs(Number(toTs(row.ts)) - target)
    if (distance < nearestDistance) {
      nearest = index
      nearestDistance = distance
    }
  })
  return nearest
}

function manualLevelDragLog(phase: string, detail: Record<string, unknown>) {
  if (!import.meta.env.DEV) return
  console.info(`[manual-level-drag:${phase}]`, detail)
}

interface ManualLevelOverlayRect {
  level: ManualLevelDto
  x: number
  anchorX: number
  y: number
  width: number
  height: number
}

const overlayRects = ref<ManualLevelOverlayRect[]>([])
const dragPreview = ref<ManualLevelInput | null>(null)
const pendingLevelUpdates = ref(new Map<number, ManualLevelInput>())

function roundManualPrice(value: number) {
  return Number(value.toFixed(2))
}

function levelInput(level: ManualLevelDto): ManualLevelInput {
  return {
    symbol: level.symbol,
    timeframe: level.timeframe,
    name: level.name,
    start_ts: level.start_ts,
    end_ts: level.end_ts,
    zone_low: roundManualPrice(level.zone_low),
    zone_high: roundManualPrice(level.zone_high),
    role_override: level.role_override === 'support' || level.role_override === 'resistance' ? level.role_override : 'auto',
    monitor_enabled: level.monitor_enabled,
  }
}

function activeOverlayLevels(): ManualLevelDto[] {
  const levels = props.manualLevels ?? []
  return levels.map((level) => {
    const pending = pendingLevelUpdates.value.get(level.id)
    const dragging = levelDrag.value?.id === level.id ? dragPreview.value : null
    return pending || dragging ? { ...level, ...(pending ?? {}), ...(dragging ?? {}) } : level
  })
}

/** 拖动中的区域由 SVG 编辑层独占绘制，避免 Canvas 旧位置与预览位置同时出现双影。 */
function drawableManualLevels(): ManualLevelDto[] {
  const draggingId = levelDrag.value?.id
  return activeOverlayLevels().filter((level) => level.id !== draggingId)
}

function refreshManualLevelOverlay() {
  if (!chart || !candleSeries || !container.value) {
    overlayRects.value = []
    return
  }
  const latest = props.rows[props.rows.length - 1]
  if (!latest) {
    overlayRects.value = []
    return
  }
  const width = container.value.clientWidth
  overlayRects.value = activeOverlayLevels().flatMap((level) => {
    const x1 = chart!.timeScale().timeToCoordinate(toTs(level.start_ts) as Time)
    const x2 = chart!.timeScale().timeToCoordinate(toTs(latest.ts) as Time)
    const anchorTime = level.end_ts || latest.ts
    const anchorX = chart!.timeScale().timeToCoordinate(toTs(anchorTime) as Time)
    const y1 = candleSeries!.priceToCoordinate(level.zone_high)
    const y2 = candleSeries!.priceToCoordinate(level.zone_low)
    if (x1 == null || x2 == null || anchorX == null || y1 == null || y2 == null) return []
    return [{
      level,
      x: Math.min(x1, x2),
      anchorX,
      y: Math.min(y1, y2),
      width: Math.max(2, Math.max(x1, x2, width - getRightAxisWidth(chart!)) - Math.min(x1, x2)),
      height: Math.max(4, Math.abs(y2 - y1)),
    }]
  })
}

function updateDrawingPreview(event: PointerEvent) {
  if (!drawMode.value || !drawing.value || !container.value) return
  const rect = container.value.getBoundingClientRect()
  drawing.value.x2 = Math.max(0, Math.min(rect.width, event.clientX - rect.left))
  drawing.value.y2 = Math.max(0, Math.min(rect.height, event.clientY - rect.top))
}

function beginManualLevelDraw(event: PointerEvent) {
  if (!drawMode.value || !container.value) return
  event.preventDefault()
  const rect = container.value.getBoundingClientRect()
  drawing.value = {
    x: event.clientX - rect.left,
    y: event.clientY - rect.top,
    x2: event.clientX - rect.left,
    y2: event.clientY - rect.top,
  }
}

function finishManualLevelDraw(event: PointerEvent) {
  if (!drawMode.value || !drawing.value || !container.value || !chart) return
  event.preventDefault()
  updateDrawingPreview(event)
  const x2 = drawing.value.x2
  const y2 = drawing.value.y2
  const start = drawing.value
  drawing.value = null
  const i1 = rowIndexAtCoordinate(Math.min(start.x, x2))
  const i2 = rowIndexAtCoordinate(Math.max(start.x, x2))
  const p1 = candleSeries?.coordinateToPrice(start.y)
  const p2 = candleSeries?.coordinateToPrice(y2)
  if (i1 < 0 || i2 <= i1 || p1 == null || p2 == null) return
  const high = roundManualPrice(Math.max(p1, p2))
  const low = roundManualPrice(Math.min(p1, p2))
  if (high <= low) return
  emit('create-manual-level', {
    symbol: props.symbol,
    timeframe: props.timeframe,
    name: '关键区域',
    start_ts: props.rows[i1].ts,
    end_ts: props.rows[i2].ts,
    zone_low: low,
    zone_high: high,
    role_override: 'auto',
    monitor_enabled: true,
  })
  setManualLevelDrawMode(false)
}

function handleLevelPointerDown(event: PointerEvent, id: number, handle: typeof levelDrag.value extends infer T ? T extends { handle: infer H } ? H : never : never) {
  if (drawMode.value) return
  // 必须从当前实际显示值取起点；上一次保存未返回时 props 仍可能是旧值。
  const level = activeOverlayLevels().find((item) => item.id === id)
  if (!level) return
  event.preventDefault()
  event.stopPropagation()
  selectedManualLevelId.value = id
  dragPreview.value = levelInput(level)
  const bounds = container.value?.getBoundingClientRect()
  const localX = bounds ? event.clientX - bounds.left : 0
  const localY = bounds ? event.clientY - bounds.top : 0
  const grabIndex = rowIndexAtCoordinate(localX)
  const originalStartIndex = rowIndexAtTimestamp(level.start_ts, 0)
  const originalEndIndex = rowIndexAtTimestamp(level.end_ts, props.rows.length - 1)
  levelDrag.value = {
    id,
    handle: handle as NonNullable<typeof levelDrag.value>['handle'],
    startX: event.clientX,
    startY: event.clientY,
    pointerId: event.pointerId,
    original: { ...level },
    grabIndex,
    originalStartIndex,
    originalEndIndex,
    startPrice: candleSeries?.coordinateToPrice(localY) ?? null,
    hasMoved: false,
  }
  manualLevelDragLog('start', {
    id,
    handle,
    pointer: { x: event.clientX, y: event.clientY },
    localPointer: { x: localX, y: localY },
    grabIndex,
    originalStartIndex,
    originalEndIndex,
    level: levelInput(level),
    pending: pendingLevelUpdates.value.has(id),
  })
  const pointerTarget = event.currentTarget as (Element & { setPointerCapture?: (pointerId: number) => void }) | null
  levelDragPointerTarget = pointerTarget
  pointerTarget?.setPointerCapture?.(event.pointerId)
  window.addEventListener('pointermove', updateLevelDrag, true)
  window.addEventListener('pointerup', finishLevelDrag, true)
  window.addEventListener('pointercancel', cancelLevelDrag, true)
  emit('preview-manual-level', id, { ...dragPreview.value })
  syncManualLevels()
  refreshManualLevelOverlay()
}

function updateLevelDrag(event: PointerEvent) {
  const drag = levelDrag.value
  if (!drag || !container.value || !candleSeries) return
  const rect = container.value.getBoundingClientRect()
  const x = Math.max(0, Math.min(rect.width, event.clientX - rect.left))
  const y = Math.max(0, Math.min(rect.height, event.clientY - rect.top))
  const input = dragPreview.value
  if (!input) return
  if (!drag.hasMoved) {
    if (Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY) < 2) return
    drag.hasMoved = true
    manualLevelDragLog('move-first', {
      id: drag.id,
      handle: drag.handle,
      pointer: { x: event.clientX, y: event.clientY },
      previewBefore: { ...input },
    })
  }
  const original = drag.original
  const originalHigh = Math.max(original.zone_low, original.zone_high)
  const originalLow = Math.min(original.zone_low, original.zone_high)
  const rawPrice = candleSeries.coordinateToPrice(y)
  const i = rowIndexAtCoordinate(x)
  if (rawPrice == null || i < 0) return
  const price = roundManualPrice(rawPrice)
  if (drag.handle.includes('top')) input.zone_high = Math.max(input.zone_low + Number.EPSILON, price)
  if (drag.handle.includes('bottom')) input.zone_low = Math.min(input.zone_high - Number.EPSILON, price)
  if (drag.handle === 'left' || drag.handle.endsWith('left')) input.start_ts = props.rows[i].ts
  if (drag.handle === 'right' || drag.handle.endsWith('right')) input.end_ts = props.rows[i].ts
  if (drag.handle === 'move') {
    const delta = drag.startPrice == null ? 0 : drag.startPrice - price
    input.zone_low = originalLow - delta
    input.zone_high = originalHigh - delta
    const requestedShift = i - drag.grabIndex
    // 两端一起限位，保持区域原来的时间宽度，不能在图表边缘被挤窄。
    const shift = Math.max(
      -drag.originalStartIndex,
      Math.min(props.rows.length - 1 - drag.originalEndIndex, requestedShift),
    )
    const start = drag.originalStartIndex + shift
    const end = drag.originalEndIndex + shift
    input.start_ts = props.rows[start]?.ts ?? original.start_ts
    input.end_ts = props.rows[end]?.ts ?? original.end_ts
  }
  if (input.zone_low > input.zone_high) {
    const swap = input.zone_low
    input.zone_low = input.zone_high
    input.zone_high = swap
  }
  const startIndex = props.rows.findIndex((row) => row.ts === input.start_ts)
  const endIndex = input.end_ts == null ? props.rows.length - 1 : props.rows.findIndex((row) => row.ts === input.end_ts)
  if (startIndex >= 0 && endIndex >= 0 && endIndex <= startIndex) {
    if (drag.handle === 'left' || drag.handle.endsWith('left')) {
      input.start_ts = props.rows[Math.max(0, endIndex - 1)]?.ts ?? input.start_ts
    } else {
      input.end_ts = props.rows[Math.min(props.rows.length - 1, startIndex + 1)]?.ts ?? input.end_ts
    }
  }
  refreshManualLevelOverlay()
  emit('preview-manual-level', drag.id, { ...input })
}

function removeLevelDragListeners() {
  window.removeEventListener('pointermove', updateLevelDrag, true)
  window.removeEventListener('pointerup', finishLevelDrag, true)
  window.removeEventListener('pointercancel', cancelLevelDrag, true)
}

function cancelLevelDrag() {
  const drag = levelDrag.value
  if (drag && levelDragPointerTarget?.releasePointerCapture) {
    try { levelDragPointerTarget.releasePointerCapture(drag.pointerId) } catch { /* pointer 已结束 */ }
  }
  levelDragPointerTarget = null
  levelDrag.value = null
  dragPreview.value = null
  removeLevelDragListeners()
  if (drag) emit('preview-manual-level', drag.id, null)
  syncManualLevels()
  refreshManualLevelOverlay()
}

function finishLevelDrag() {
  const drag = levelDrag.value
  const input = dragPreview.value
  if (drag && levelDragPointerTarget?.releasePointerCapture) {
    try { levelDragPointerTarget.releasePointerCapture(drag.pointerId) } catch { /* pointer 已结束 */ }
  }
  levelDragPointerTarget = null
  manualLevelDragLog('finish', {
    id: drag?.id,
    handle: drag?.handle,
    hasMoved: drag?.hasMoved,
    original: drag ? levelInput(drag.original) : null,
    result: input ? { ...input } : null,
  })
  if (drag && !drag.hasMoved) {
    levelDrag.value = null
    dragPreview.value = null
    removeLevelDragListeners()
    emit('preview-manual-level', drag.id, null)
    syncManualLevels()
    refreshManualLevelOverlay()
    return
  }
  let pendingInput: ManualLevelInput | null = null
  if (drag && input) {
    // 在父级异步保存完成前维持最终位置，避免松手瞬间按旧 props 重绘回去。
    pendingInput = { ...input }
    pendingLevelUpdates.value.set(drag.id, pendingInput)
  }
  levelDrag.value = null
  dragPreview.value = null
  removeLevelDragListeners()
  syncManualLevels()
  refreshManualLevelOverlay()
  if (drag && pendingInput) {
    const submittedInput = pendingInput
    emit('update-manual-level', drag.id, { ...submittedInput }, (saved) => {
      manualLevelDragLog('settled', {
        id: drag.id,
        saved: saved ? levelInput(saved) : null,
        submitted: submittedInput,
      })
      // 较早一次保存晚于新拖拽返回时，不应清掉新一次拖拽的待确认预览。
      if (pendingLevelUpdates.value.get(drag.id) === submittedInput) {
        pendingLevelUpdates.value.delete(drag.id)
      }
      emit('preview-manual-level', drag.id, null)
      syncManualLevels()
      refreshManualLevelOverlay()
    })
  }
}

function selectManualLevel(id: number) {
  selectedManualLevelId.value = id
}

function handleManualLevelCanvasPointerDown(event: PointerEvent) {
  if (drawMode.value) return
  const target = event.target as Element | null
  if (target?.closest('.manual-level-object, .manual-level-draw-layer')) return
  if (container.value) {
    const bounds = container.value.getBoundingClientRect()
    const x = event.clientX - bounds.left
    const y = event.clientY - bounds.top
    const hit = overlayRects.value.find((rect) =>
      x >= rect.x && x <= rect.x + rect.width && y >= rect.y && y <= rect.y + rect.height,
    )
    if (hit) {
      selectedManualLevelId.value = hit.level.id
      return
    }
  }
  selectedManualLevelId.value = null
}

function handleManualLevelKeydown(event: KeyboardEvent) {
  if (event.key !== 'Escape') return
  if (drawMode.value) {
    setManualLevelDrawMode(false)
    event.preventDefault()
    return
  }
  if (levelDrag.value) {
    cancelLevelDrag()
    event.preventDefault()
    return
  }
  if (selectedManualLevelId.value != null) {
    selectedManualLevelId.value = null
    event.preventDefault()
    return
  }
  if (pinnedTs) {
    pinnedTs = null
    focusFollowsLatest = true
    chart?.clearCrosshairPosition()
    if (props.rows.length) {
      focusIndex = props.rows.length - 1
      renderFocusLegend()
    }
    emit('crosshair-candle', null)
    event.preventDefault()
  }
}

function setManualLevelDrawMode(active: boolean) {
  drawMode.value = active
  drawing.value = null
  if (active) selectedManualLevelId.value = null
  emit('manual-level-draw-mode', active)
}

function toggleManualLevelDraw() {
  setManualLevelDrawMode(!drawMode.value)
  return drawMode.value
}

onMounted(() => {
  const mountStarted = performance.now()
  if (!container.value) return
  window.addEventListener('keydown', handleManualLevelKeydown)
  // 每次进入图表页先回到默认视图（最新 displayKNum 根）；页内切换品种/级别沿用缩放
  //     `行${props.rows.length} 首行${props.rows[0] ? props.rows[0].symbol + '/' + props.rows[0].timeframe : '-'} ` +
  //     `请求${props.symbol}/${props.timeframe} 匹配${rowsMatchRequest() ? 'Y' : 'N'} 旧图${chart ? '有' : '无'}`,
  // )
  lastView = null
  lastDataCount = 0
  prevSymbol = null
  prevTimeframe = null
  focusIndex = -1
  focusFollowsLatest = true
  pinnedTs = null
  hoveredTime = null
  isHovering = false
  isPointerInside = false
  chart = createChart(container.value, {
    layout: {
      background: { type: ColorType.Solid, color: '#ffffff' },
      textColor: '#64748b',
      fontSize: props.isFullscreen ? 10 : (isMobileChart() ? 10 : 12),
    },
    grid: {
      vertLines: { color: 'rgba(226, 232, 240, 0.6)' },
      horzLines: { color: 'rgba(226, 232, 240, 0.6)' },
    },
    rightPriceScale: {
      visible: !isMobileChart(),
      borderColor: 'rgba(197, 203, 215, 0.4)',
    },
    timeScale: {
      borderColor: 'rgba(197, 203, 215, 0.4)',
      timeVisible: true,
      secondsVisible: false,
    },
    crosshair: { mode: CrosshairMode.Normal },
    localization: {
      timeFormatter: (time: Time) => formatTime(time),
    },
    handleScroll: {
      mouseWheel: false,
      pressedMouseMove: true,
      horzTouchDrag: true,
      vertTouchDrag: true,
    },
    handleScale: {
      mouseWheel: false,
      pinch: true,
      axisPressedMouseMove: { time: true, price: true },
      axisDoubleClickReset: true,
    },
  })
  candleSeries = chart.addSeries(CandlestickSeries, {
    // 红涨空心：实体透明只留红色描边；绿跌实心
    upColor: 'rgba(224, 49, 49, 0)',
    downColor: '#43BC7C',
    borderVisible: true,
    borderUpColor: '#e03131',
    borderDownColor: '#43BC7C',
    wickUpColor: '#e03131',
    wickDownColor: '#43BC7C',
  })
  markersApi = createSeriesMarkers(candleSeries, [])
  // 成交量柱状图放在独立窗格（pane 1），与K线物理分离，放大不会互相压到
  volumeSeries = chart.addSeries(
    HistogramSeries,
    { priceFormat: { type: 'volume' }, priceScaleId: 'vol' },
    1,
  )
  // 默认 6% 上下留白；事件文字标签较多时会由 syncEventLabels 动态放宽
  chart.priceScale('right').applyOptions({
    scaleMargins: { top: getPriceScaleTop(), bottom: PRICE_SCALE_BOTTOM },
  })
  chart.priceScale('vol', 1).applyOptions({
    visible: !isMobileChart(),
    scaleMargins: { top: 0.08, bottom: 0.04 },
  })
  applyPaneHeights()
  chart.timeScale().subscribeVisibleLogicalRangeChange(onVisibleRangeChange)

  innerPricePrimitive = new InnerPriceAxisPrimitive(
    chart,
    candleSeries,
    isMobileChart,
    () => (props.rows.length ? props.rows[props.rows.length - 1].close : null),
    () => getPricePrecision(props.rows),
    () => crosshairY.value,
    () => crosshairPrice.value,
    getActivePriceLines,
  )
  candleSeries.attachPrimitive(innerPricePrimitive)

  if (volumeSeries) {
    innerVolumePrimitive = new InnerVolumeAxisPrimitive(
      chart,
      isMobileChart,
    )
    volumeSeries.attachPrimitive(innerVolumePrimitive)
  }

  container.value.addEventListener('pointerenter', handlePointerEnter)
  container.value.addEventListener('pointerleave', handlePointerLeave)
  container.value.addEventListener('dblclick', handleDblClick)

  chart.subscribeCrosshairMove((param) => {
    if (!candleSeries) return
    if (!param.time || !param.point) {
      if (!isPointerInside) {
        isHovering = false
        hoveredTime = null
        crosshairY.value = null
        crosshairPrice.value = null
        innerPricePrimitive?.update()
        if (pinnedTs) syncFocus()
        else {
          chart?.clearCrosshairPosition()
          renderFocusLegend()
          emit('crosshair-candle', null)
        }
      }
      return
    }
    isHovering = true
    hoveredTime = param.time as Time
    crosshairY.value = param.point.y
    crosshairPrice.value = candleSeries.coordinateToPrice(param.point.y)
    innerPricePrimitive?.update()
    const d = param.seriesData.get(candleSeries) as CandlestickData | undefined
    if (!d) return
    if (legend.value) {
      legend.value.innerHTML = formatLegend(d, param.time as Time)
    }
    emit('crosshair-candle', {
      time: formatTime(param.time as Time),
      open: d.open,
      high: d.high,
      low: d.low,
      close: d.close,
    })
  })

  chart.subscribeClick((param) => {
    if (!candleSeries) return
    if (drawMode.value || levelDrag.value) return
    if (param.time) {
      const row = props.rows.find((r) => (toTs(r.ts) as Time) === param.time)
      if (row) {
        if (pinnedTs === row.ts) {
          // 再次点击同一根已固定K线：解除固定
          pinnedTs = null
          focusFollowsLatest = true
          chart?.clearCrosshairPosition()
          if (props.rows.length) {
            focusIndex = props.rows.length - 1
            renderFocusLegend()
          }
          emit('crosshair-candle', null)
          return
        }
        pinnedTs = row.ts
        focusIndex = props.rows.indexOf(row)
        focusFollowsLatest = focusIndex === props.rows.length - 1
        syncFocus()
        return
      }
    }
    // 点击空白处/非K线区域：解除固定焦点，恢复跟随最新
    if (pinnedTs) {
      pinnedTs = null
      focusFollowsLatest = true
      chart?.clearCrosshairPosition()
      if (props.rows.length) {
        focusIndex = props.rows.length - 1
        renderFocusLegend()
      }
      emit('crosshair-candle', null)
    }
  })

  container.value.addEventListener('wheel', handleWheel, { passive: false })

  resizeObserver = new ResizeObserver((entries) => {
    const el = entries[0].target as HTMLElement
    const mobile = isMobileChart()
    const width = el.clientWidth
    const height = el.clientHeight
    if (width <= 0 || height <= 0) return

    const prevWidth = lastObservedWidth
    const widthChanged = prevWidth > 0 && Math.abs(width - prevWidth) > 2
    lastObservedWidth = width
    lastObservedHeight = height

    chart?.applyOptions({
      width,
      height,
      layout: {
        fontSize: props.isFullscreen ? 10 : (mobile ? 10 : 12),
      },
      rightPriceScale: { visible: !mobile },
    })
    chart?.priceScale('vol', 1).applyOptions({ visible: !mobile })
    chart?.priceScale('right').applyOptions({
      scaleMargins: { top: getPriceScaleTop(), bottom: PRICE_SCALE_BOTTOM },
    })
    applyPaneHeights()
    refreshManualLevelOverlay()

    // 若在全屏进入/退出过渡期，或移动端屏幕旋转导致宽度剧烈突变，重新根据当前实际容器尺寸校准目标视图
    if (fsTransitionState === 'entering') {
      applyDefaultView()
    } else if (fsTransitionState === 'exiting') {
      restorePortraitView()
    } else if (mobile && widthChanged && Math.abs(width - prevWidth) > 150) {
      if (props.isFullscreen) {
        applyDefaultView()
      } else {
        restorePortraitView()
      }
    }
  })
  resizeObserver.observe(container.value)
  reportPerformance('chart_created', performance.now() - mountStarted, { symbol: props.symbol, timeframe: props.timeframe })
  renderData()
  renderOverlays()
  // 兜底：确保图表拿到容器实际尺寸
  requestAnimationFrame(() => {
    if (container.value && chart) {
      //   `== 回退帧: 宽${container.value.clientWidth} 行${props.rows.length} 保存${lastView ? '有' : '无'}`,
      // )
      chart.applyOptions({
        width: container.value.clientWidth,
        height: container.value.clientHeight,
      })
      applyPaneHeights()
      // 可见范围已在 renderData 中一次性提交。这里不能再复位，否则首屏会先按
      // 临时范围绘制、下一帧再缩放到默认根数，形成明显的“进场缩放”。
      // requestAnimationFrame(() => {
      //   if (!chart) return
      //   const lr = chart.timeScale().getVisibleLogicalRange()
      //     `== 终态: 视图${lr ? lr.from.toFixed(2) + '~' + lr.to.toFixed(2) : 'null'} ` +
      //       `间距${Number(chart.timeScale().options().barSpacing.toFixed(2))}`,
      //   )
      // })
    }
  })
  updateCountdown()
  countdownTimer = setInterval(updateCountdown, 1000)
})

watch(
  () => props.rows,
  (rows, previousRows) => {
    if (chart) {
      renderData()
      markersApi?.setMarkers(buildMarkers())
      syncExtremes()
      syncEventLabels()
      // Prices/volume in the live tail do not change signal geometry, manual
      // levels or MA timestamps. Their own watchers handle actual changes.
      if (rows.length !== previousRows.length || rows[0]?.ts !== previousRows[0]?.ts
        || rows[rows.length - 1]?.ts !== previousRows[previousRows.length - 1]?.ts) {
        syncTrendSeries()
      }
    }
  },
  { deep: true },
)
watch(
  () => props.signals,
  () => {
    if (chart) renderOverlays()
  },
  { deep: true },
)
watch(
  () => props.manualLevels,
  () => {
    if (chart) {
      syncManualLevels()
      refreshManualLevelOverlay()
    }
  },
  { deep: true },
)
watch(
  () => props.trendPoints,
  () => {
    if (!chart) return
    syncTrendSeries()
    renderFocusLegend()
  },
  { deep: true },
)
watch(trendVisible, () => {
  if (!chart) return
  syncTrendSeries()
  renderFocusLegend()
})
watch([researchPeriod, researchBoxes, () => props.zoneReplay, () => props.zoneLayer], () => syncResearchBoxes())
watch(
  () => props.reviewExit,
  () => {
    if (chart) renderOverlays()
  },
)
watch(
  () => props.focusTs,
  (ts) => focusAtTs(ts ?? null),
  { immediate: true },
)
watch(
  () => props.focusKey,
  () => focusAtTs(props.focusTs ?? null),
)
watch(
  () => props.showExtremes,
  () => {
    syncExtremes()
    markersApi?.setMarkers(buildMarkers())
  },
)

onBeforeUnmount(() => {
  if (researchPrimitive && candleSeries) candleSeries.detachPrimitive(researchPrimitive)
  researchPrimitive = null
  window.removeEventListener('keydown', handleManualLevelKeydown)
  removeLevelDragListeners()
  levelDrag.value = null
  dragPreview.value = null
  container.value?.removeEventListener('wheel', handleWheel)
  container.value?.removeEventListener('pointerenter', handlePointerEnter)
  container.value?.removeEventListener('pointerleave', handlePointerLeave)
  container.value?.removeEventListener('dblclick', handleDblClick)
  resizeObserver?.disconnect()
  if (gapPrimitive && candleSeries) {
    candleSeries.detachPrimitive(gapPrimitive)
    gapPrimitive = null
  }
  if (rolloverPrimitive && candleSeries) {
    candleSeries.detachPrimitive(rolloverPrimitive)
    rolloverPrimitive = null
  }
  if (eventLabelPrimitive && candleSeries) {
    candleSeries.detachPrimitive(eventLabelPrimitive)
    eventLabelPrimitive = null
  }
  if (manualLevelPrimitive && candleSeries) {
    candleSeries.detachPrimitive(manualLevelPrimitive)
    manualLevelPrimitive = null
  }
  focusIndex = -1
  pinnedTs = null
  pendingFocusTs = null
  focusRetryCount = 0
  if (focusRetryTimer) { clearTimeout(focusRetryTimer); focusRetryTimer = null }
  hoveredTime = null
  isHovering = false
  isPointerInside = false
  chart?.timeScale().unsubscribeVisibleLogicalRangeChange(onVisibleRangeChange)
  if (countdownTimer) {
    clearInterval(countdownTimer)
    countdownTimer = null
  }
  markersApi?.detach()
  markersApi = null
  if (innerPricePrimitive && candleSeries) {
    candleSeries.detachPrimitive(innerPricePrimitive)
    innerPricePrimitive = null
  }
  if (innerVolumePrimitive && volumeSeries) {
    volumeSeries.detachPrimitive(innerVolumePrimitive)
    innerVolumePrimitive = null
  }
  for (const line of extremeLines) candleSeries?.removePriceLine(line)
  extremeLines = []
  for (const line of patternLines) chart?.removeSeries(line)
  patternLines = []
  if (trendSeries) {
    chart?.removeSeries(trendSeries)
    trendSeries = null
  }
  if (fsTransitionTimer) {
    clearTimeout(fsTransitionTimer)
    fsTransitionTimer = null
  }
  chart?.remove()
  chart = null
  candleSeries = null
  volumeSeries = null
  priceLines = []
  lastView = null
})

function toggleTrendVisible() {
  trendVisible.value = !trendVisible.value
  return trendVisible.value
}

function resetView() {
  pinnedTs = null
  focusFollowsLatest = true
  chart?.clearCrosshairPosition()
  if (props.rows.length) {
    focusIndex = props.rows.length - 1
    renderFocusLegend()
  }
  emit('crosshair-candle', null)
  if (props.isFullscreen) {
    return applyDefaultView()
  }
  portraitSavedView = null
  return applyDefaultView()
}

function scrollLogical(deltaBars: number) {
  if (!chart) return
  const ts = chart.timeScale()
  const logical = ts.getVisibleLogicalRange()
  if (!logical) return
  ts.setVisibleLogicalRange({
    from: logical.from + deltaBars,
    to: logical.to + deltaBars,
  })
}

defineExpose({ stepCandles, toggleManualLevelDraw, trendVisible, toggleTrendVisible, scrollLogical, resetView })
</script>

<template>
  <div class="kline-wrap" @pointerdown="handleManualLevelCanvasPointerDown">
    <div v-if="!isFullscreen" ref="legend" class="legend">N趋势 K线</div>
    <div class="chart-canvas-area">
      <div ref="timeLeft" class="time-left"></div>
      <div ref="container" class="kline-canvas"></div>
      <svg
        class="manual-level-overlay"
        aria-label="关键区域编辑层"
        @click="selectedManualLevelId = null"
      >
      <rect
        v-if="drawMode && drawing"
        class="manual-level-draw-preview"
        :x="Math.min(drawing.x, drawing.x2)"
        :y="Math.min(drawing.y, drawing.y2)"
        :width="Math.abs(drawing.x2 - drawing.x)"
        :height="Math.abs(drawing.y2 - drawing.y)"
      />
      <g
        v-for="rect in overlayRects"
        :key="`manual-level-${rect.level.id}`"
        class="manual-level-object"
        :class="{
          selected: selectedManualLevelId === rect.level.id,
          dragging: levelDrag?.id === rect.level.id,
        }"
      >
        <line
          v-if="rect.anchorX > rect.x && rect.anchorX < rect.x + rect.width"
          class="manual-level-anchor"
          :x1="rect.anchorX"
          :x2="rect.anchorX"
          :y1="rect.y"
          :y2="rect.y + rect.height"
        />
        <rect
          class="manual-level-hit"
          :x="rect.x"
          :y="rect.y"
          :width="rect.width"
          :height="rect.height"
          @click.stop="selectManualLevel(rect.level.id)"
          @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'move')"
        />
        <template v-if="selectedManualLevelId === rect.level.id">
          <rect class="manual-level-handle manual-level-handle-corner" :x="rect.x - 4" :y="rect.y - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'top-left')" />
          <rect class="manual-level-handle manual-level-handle-vertical" :x="rect.x + rect.width / 2 - 4" :y="rect.y - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'top')" />
          <rect class="manual-level-handle manual-level-handle-corner" :x="rect.anchorX - 4" :y="rect.y - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'top-right')" />
          <rect class="manual-level-handle manual-level-handle-horizontal" :x="rect.x - 4" :y="rect.y + rect.height / 2 - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'left')" />
          <rect class="manual-level-handle manual-level-handle-horizontal" :x="rect.anchorX - 4" :y="rect.y + rect.height / 2 - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'right')" />
          <rect class="manual-level-handle manual-level-handle-corner" :x="rect.x - 4" :y="rect.y + rect.height - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'bottom-left')" />
          <rect class="manual-level-handle manual-level-handle-vertical" :x="rect.x + rect.width / 2 - 4" :y="rect.y + rect.height - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'bottom')" />
          <rect class="manual-level-handle manual-level-handle-corner" :x="rect.anchorX - 4" :y="rect.y + rect.height - 4" width="8" height="8" @pointerdown.stop="handleLevelPointerDown($event, rect.level.id, 'bottom-right')" />
        </template>
      </g>
    </svg>
    <div
      v-if="drawMode"
      class="manual-level-draw-layer"
      @pointerdown="beginManualLevelDraw"
      @pointermove="updateDrawingPreview"
      @pointerup="finishManualLevelDraw"
    ></div>
    <!-- 临时调试面板（已注释，见文件顶部说明；取消注释可复测“巨大K线”问题） -->
    <n-spin v-if="loading" class="spin-mask" />
    <div v-if="!zoneReplay && !zoneLayer" class="research-box-panel" @pointerdown.stop @wheel.stop>
      <div class="research-box-controls">
        <span>研究箱体 · 临时</span>
        <button v-for="n in ([24, 48, 96] as const)" :key="n" type="button"
          :class="{ active: researchPeriod === n }" @click="researchPeriod = n">{{ n }}根</button>
        <button v-if="!researchTimeframe && researchCanSwitchTimeframe" type="button" @click="emit('request-research-5m')">切至5分钟</button>
        <button v-if="researchTimeframe" type="button" :disabled="!researchBoxes.length" @click="focusLatestResearchBox">定位最近</button>
        <button type="button" :class="{ active: !researchPeriod }" @click="researchPeriod = 0">关闭</button>
      </div>
      <div>{{ researchStatus }}</div>
      <div v-if="researchPeriod && researchTimeframe" class="research-box-hint">紫色上轨 / 蓝色下轨 · 圆点为交替触轨 · 虚线为形成回看段，确认后实线</div>
      <div v-if="researchPeriod && researchTimeframe" class="research-box-hint">当前周期收盘K线识别预览 · 原回测使用5分钟</div>
    </div>
    <button
      v-if="!zoneLayer"
      class="trend-toggle"
      :class="{ active: trendVisible }"
      type="button"
      @click="trendVisible = !trendVisible"
    >
      MA20
    </button>
    <div v-if="!zoneLayer" class="help-hint">
      <n-tooltip trigger="hover" placement="bottom-end">
        <template #trigger>
          <span class="help-icon">?</span>
        </template>
        ←/→ 切换焦点K线<br />Ctrl+滚轮 缩放<br />滚轮 切换品种<br />拖拽 平移<br />双击价格轴 复位
      </n-tooltip>
    </div>
    <!-- 移动端成交量右上角全屏快捷按钮（仅保留图标，位于成交量区域右上角） -->
    <button
      v-if="!zoneLayer && isMobileChart() && !isFullscreen && volPaneTop > 0"
      type="button"
      class="kline-vol-fullscreen-btn"
      :style="{ top: `${volPaneTop + 4}px` }"
      @click.stop="emit('toggle-fullscreen')"
      @pointerdown.stop
      @touchstart.stop
      title="全屏看盘"
    >
      <n-icon :component="Maximize" :size="13" />
    </button>
    </div>
  </div>
</template>

<style scoped>
.research-box-panel {
  position: absolute;
  bottom: 36px;
  left: 12px;
  z-index: 6;
  max-width: calc(100% - 28px);
  padding: 6px 8px;
  border: 1px solid #cbd5e1;
  border-radius: 6px;
  background: rgba(255, 255, 255, .92);
  color: #475569;
  font-size: 11px;
  line-height: 1.6;
  pointer-events: auto;
}
.research-box-controls { display: flex; gap: 5px; flex-wrap: wrap; align-items: center; }
.research-box-controls > span { font-weight: 600; }
.research-box-controls button { border: 1px solid #cbd5e1; border-radius: 3px; background: white; color: #475569; padding: 1px 6px; cursor: pointer; font-size: 11px; }
.research-box-controls button.active { color: #6d28d9; border-color: #a78bfa; background: #f5f3ff; }
.research-box-controls button:disabled { opacity: .5; cursor: default; }
.research-box-hint { color: #64748b; font-size: 10px; }
.kline-wrap {
  position: relative;
  width: 100%;
  flex: 1 1 auto;
  min-height: 0;
  background: #fff;
  border-radius: 8px;
  overflow: hidden;
  touch-action: none;
}
.chart-canvas-area {
  position: absolute;
  inset: 0;
}
.kline-canvas {
  position: absolute;
  inset: 0;
  touch-action: none;
}
.legend {
  position: absolute;
  top: 8px;
  left: 12px;
  z-index: 5;
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: #334155;
  background: rgba(255, 255, 255, 0.88);
  border: 1px solid rgba(100, 116, 139, 0.28);
  box-shadow: 0 1px 4px rgba(15, 23, 42, 0.1);
  padding: 5px 10px;
  border-radius: 6px;
  pointer-events: none;
  white-space: nowrap;
}
.legend :deep(.lg-time) {
  color: #475569;
  font-variant-numeric: tabular-nums;
}
.legend :deep(.lg-sep) {
  width: 1px;
  height: 14px;
  background: rgba(148, 163, 184, 0.5);
}
.legend :deep(.lg-item) {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.legend :deep(.lg-label) {
  color: #94a3b8;
  font-size: 11px;
}
.legend :deep(.lg-value) {
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
.legend :deep(.lg-trend) {
  font-weight: 600;
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
}
.legend :deep(.trend-up) {
  color: #e03131;
  background: rgba(224, 49, 49, 0.1);
}
.legend :deep(.trend-down) {
  color: #0f9d58;
  background: rgba(15, 157, 88, 0.1);
}
.legend :deep(.trend-flat) {
  color: #64748b;
  background: rgba(100, 116, 139, 0.12);
}
.time-left {
  position: absolute;
  z-index: 5;
  display: none;
  transform: translateX(-50%);
  font-size: 11px;
  font-weight: 600;
  color: #334155;
  background: rgba(255, 255, 255, 0.9);
  border: 1px solid rgba(100, 116, 139, 0.3);
  box-shadow: 0 1px 4px rgba(15, 23, 42, 0.12);
  padding: 2px 8px;
  border-radius: 5px;
  pointer-events: none;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.trend-toggle {
  position: absolute;
  top: 8px;
  right: 40px;
  z-index: 5;
  display: inline-flex;
  align-items: center;
  height: 20px;
  padding: 0 8px;
  border: 1px solid rgba(100, 116, 139, 0.3);
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.9);
  color: #94a3b8;
  font-size: 11px;
  font-weight: 600;
  line-height: 1;
  cursor: pointer;
  user-select: none;
  transition: background 0.15s, border-color 0.15s, color 0.15s;
}
.trend-toggle:hover {
  border-color: rgba(37, 99, 235, 0.4);
  color: #2563eb;
}
.trend-toggle.active {
  border-color: rgba(37, 99, 235, 0.35);
  background: rgba(37, 99, 235, 0.08);
  color: #2563eb;
}
.help-hint {
  position: absolute;
  top: 8px;
  right: 12px;
  z-index: 5;
}
.help-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  border-radius: 50%;
  background: rgba(148, 163, 184, 0.2);
  color: #64748b;
  font-size: 11px;
  font-weight: 700;
  line-height: 1;
  cursor: help;
  user-select: none;
  transition: background 0.15s, color 0.15s;
}
.kline-vol-fullscreen-btn {
  position: absolute;
  right: 6px;
  z-index: 10;
  width: 22px;
  height: 20px;
  border-radius: 4px;
  background: rgba(241, 245, 249, 0.92);
  backdrop-filter: blur(4px);
  border: 1px solid rgba(148, 163, 184, 0.35);
  color: #475569;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  padding: 0;
  transition: all 0.15s ease;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.08);
}
.kline-vol-fullscreen-btn:active,
.kline-vol-fullscreen-btn:hover {
  background: #e2e8f0;
  color: #1e293b;
  border-color: rgba(100, 116, 139, 0.5);
  transform: scale(1.05);
}
.manual-level-overlay {
  position: absolute;
  inset: 0;
  z-index: 6;
  width: 100%;
  height: 100%;
  pointer-events: none;
  overflow: visible;
}
.manual-level-object {
  /* 普通区域只负责绘制，不能挡住底层K线的十字线、坐标和Tooltip。 */
  pointer-events: none;
}
.manual-level-hit {
  fill: transparent;
  stroke: transparent;
  pointer-events: none;
}
.manual-level-object.selected .manual-level-hit {
  fill: rgba(37, 99, 235, 0.04);
  stroke: rgba(37, 99, 235, 0.8);
  stroke-width: 1.5;
  stroke-dasharray: 5 3;
}
.manual-level-object.dragging .manual-level-hit {
  fill: rgba(37, 99, 235, 0.13);
  stroke: #2563eb;
  stroke-width: 1.5;
  stroke-dasharray: 5 3;
}
.manual-level-handle {
  fill: #fff;
  stroke: #2563eb;
  stroke-width: 1.5;
  pointer-events: auto;
}
.manual-level-handle-horizontal {
  cursor: ew-resize;
}
.manual-level-handle-vertical {
  cursor: ns-resize;
}
.manual-level-handle-corner {
  cursor: nwse-resize;
}
.manual-level-anchor {
  stroke: rgba(37, 99, 235, 0.65);
  stroke-width: 1;
  stroke-dasharray: 3 3;
  pointer-events: none;
}
.manual-level-draw-preview {
  fill: rgba(37, 99, 235, 0.13);
  stroke: #2563eb;
  stroke-width: 1.5;
  stroke-dasharray: 5 3;
}
.manual-level-draw-layer {
  position: absolute;
  inset: 0;
  z-index: 7;
  cursor: crosshair;
  background: rgba(239, 68, 68, 0.025);
}
.help-icon:hover {
  background: rgba(148, 163, 184, 0.35);
  color: #334155;
}
.spin-mask {
  position: absolute;
  inset: 0;
  background: rgba(255, 255, 255, 0.6);
  z-index: 6;
  display: flex;
  align-items: center;
  justify-content: center;
}
/* 临时调试面板样式（已注释，见文件顶部说明；取消注释可复测“巨大K线”问题） */
/* .debug-info {
  position: absolute;
  left: 8px;
  bottom: 30px;
  z-index: 9;
  max-width: calc(100% - 16px);
  padding: 4px 8px;
  background: rgba(30, 30, 30, 0.85);
  color: #ffd75e;
  font-size: 11px;
  line-height: 1.4;
  border-radius: 6px;
  white-space: pre-wrap;
  pointer-events: none;
  font-family: Consolas, monospace;
} */
@media (max-width: 768px) {
  .kline-wrap {
    display: flex;
    flex-direction: column;
    border-radius: 0;
    overflow: hidden;
  }
  .trend-toggle,
  .help-hint {
    display: none !important;
  }
  .legend {
    position: relative;
    top: auto;
    left: auto;
    right: auto;
    bottom: auto;
    width: 100%;
    flex: 0 0 28px;
    height: 28px;
    padding: 0 8px;
    margin: 0;
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: #475569;
    background: #ffffff;
    border: none;
    border-bottom: 1px solid #f1f5f9;
    box-shadow: none;
    border-radius: 0;
    max-width: 100%;
    overflow-x: auto;
    scrollbar-width: none;
    pointer-events: auto;
    user-select: none;
    z-index: 2;
  }
  .legend::-webkit-scrollbar {
    display: none;
  }
  .chart-canvas-area {
    position: relative;
    inset: auto;
    width: 100%;
    flex: 1 1 0;
    min-height: 0;
  }
  .kline-canvas {
    position: absolute;
    inset: 0;
    touch-action: none;
  }
  .time-left {
    font-size: 10px;
    padding: 2px 6px;
  }
}
</style>










