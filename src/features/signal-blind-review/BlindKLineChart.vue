<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import {
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  HistogramSeries,
  LineSeries,
  LineStyle,
  createChart,
  createSeriesMarkers,
  type CandlestickData,
  type HistogramData,
  type IChartApi,
  type IPriceLine,
  type ISeriesApi,
  type ISeriesMarkersPluginApi,
  type LineData,
  type SeriesMarker,
  type Time,
  type UTCTimestamp,
} from 'lightweight-charts'
import type { BlindSignal, ChartZoomState, CompactBar } from './types'

const props = defineProps<{
  signal: BlindSignal
  bars: CompactBar[]
  blindMeta: boolean
  showPattern: boolean
  showPriceLines: boolean
  showMa20: boolean
  savedZoom?: ChartZoomState | null
}>()

const emit = defineEmits<{
  (e: 'zoom-change', zoom: ChartZoomState): void
}>()

const container = ref<HTMLDivElement | null>(null)
const hoverInfo = ref<{
  timeLabel: string
  open: number
  high: number
  low: number
  close: number
  volume: number
  isUp: boolean
  pct: number | null
} | null>(null)

let chart: IChartApi | null = null
let candleSeries: ISeriesApi<'Candlestick'> | null = null
let volumeSeries: ISeriesApi<'Histogram'> | null = null
let ma20Series: ISeriesApi<'Line'> | null = null
let patternSeries: ISeriesApi<'Line'> | null = null
let markersApi: ISeriesMarkersPluginApi<Time> | null = null
let priceLines: IPriceLine[] = []
let resizeObserver: ResizeObserver | null = null

let timeToBar = new Map<number, { idx: number; total: number; bar: CompactBar; prevClose: number | null }>()
let currentTotal = 0
let suppressZoomCapture = false
let releaseCaptureTimer: number | null = null
let zoomEmitTimer: number | null = null
let lastUserZoomAt = 0
let pendingZoom: ChartZoomState | null = null

function markUserInteraction() {
  lastUserZoomAt = performance.now()
}

function flushPendingZoom() {
  if (zoomEmitTimer != null) {
    window.clearTimeout(zoomEmitTimer)
    zoomEmitTimer = null
  }
  if (pendingZoom) {
    const z = pendingZoom
    pendingZoom = null
    emit('zoom-change', z)
  }
}

function applyVisibleRange(realTotal: number) {
  if (!chart) return
  if (realTotal <= 0) {
    chart.timeScale().fitContent()
    return
  }
  const saved = props.savedZoom
  if (saved && Number.isFinite(saved.visibleBars) && Number.isFinite(saved.rightOffset)) {
    const to = realTotal - 1 + saved.rightOffset
    const from = to - saved.visibleBars
    chart.timeScale().setVisibleLogicalRange({ from, to })
  } else {
    const visibleCount = Math.min(realTotal, 100)
    chart.timeScale().setVisibleLogicalRange({
      from: Math.max(0, realTotal - visibleCount),
      to: realTotal + 6,
    })
  }
}

/** 将 "YYYY-MM-DD HH:mm:ss" 转为伪 UTC 秒戳（避免本地时区偏移） */
function toTs(s: string): UTCTimestamp {
  const m = s.match(/^(\d{4})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2})(?::(\d{2}))?/)
  if (!m) return 0 as UTCTimestamp
  const ms = Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +(m[6] || 0))
  return Math.floor(ms / 1000) as UTCTimestamp
}

function formatTimeLabel(t: number): string {
  const meta = timeToBar.get(t)
  if (!meta) return ''
  if (props.blindMeta) {
    const rel = meta.idx - (meta.total - 1)
    return rel === 0 ? 'T0 · 预警' : `T${rel}`
  }
  const ts = meta.bar[0]
  return ts.slice(5, 16)
}

function formatPrice(v: number): string {
  if (!Number.isFinite(v)) return '—'
  if (Math.abs(v) >= 1000) return v.toFixed(1)
  if (Math.abs(v) >= 10) return v.toFixed(2)
  return v.toFixed(3)
}

function clearPriceLines() {
  if (!candleSeries) return
  for (const l of priceLines) {
    try {
      candleSeries.removePriceLine(l)
    } catch {}
  }
  priceLines = []
}

function getStrictBars(): CompactBar[] {
  // 二次硬性截断保护：任何超过 signal.warning_ts 的 K 线都绝不允许进入图表
  const w = props.signal.warning_ts
  return props.bars.filter((b) => b[0] <= w)
}

function renderData() {
  if (!chart || !candleSeries || !volumeSeries || !ma20Series || !patternSeries || !markersApi) return

  // 在切换信号重置图表前，先提交尚未落盘的用户缩放调整
  flushPendingZoom()
  suppressZoomCapture = true
  if (releaseCaptureTimer != null) {
    window.clearTimeout(releaseCaptureTimer)
    releaseCaptureTimer = null
  }

  const sig = props.signal
  const strictBars = getStrictBars()
  timeToBar = new Map()

  const candles: CandlestickData<Time>[] = []
  const volumes: HistogramData<Time>[] = []
  const ma20: LineData<Time>[] = []

  const total = strictBars.length
  let rollingSum = 0
  const closes: number[] = []
  const barTsList: { ts: string; t: UTCTimestamp; bar: CompactBar }[] = []

  // 去重并保证时间戳严格递增
  let lastT = -1
  for (let i = 0; i < strictBars.length; i++) {
    const b = strictBars[i]
    const t = toTs(b[0])
    if (t <= lastT) continue
    lastT = t
    const prevClose = i > 0 ? strictBars[i - 1][4] : null
    timeToBar.set(t, { idx: barTsList.length, total, bar: b, prevClose })
    barTsList.push({ ts: b[0], t, bar: b })

    const isUp = b[4] >= b[1]
    candles.push({
      time: t,
      open: b[1],
      high: b[2],
      low: b[3],
      close: b[4],
    })
    volumes.push({
      time: t,
      value: b[5],
      color: isUp ? 'rgba(224, 49, 49, 0.35)' : 'rgba(67, 188, 124, 0.42)',
    })

    closes.push(b[4])
    rollingSum += b[4]
    if (closes.length > 20) rollingSum -= closes[closes.length - 21]
    if (closes.length >= 20) {
      ma20.push({ time: t, value: rollingSum / 20 })
    }
  }

  // 修正 total 为去重后真实长度
  const realTotal = barTsList.length
  currentTotal = realTotal
  for (const meta of timeToBar.values()) meta.total = realTotal

  // 根据 tick/价格量级设置价格精度
  const lastPrice = barTsList.length ? barTsList[barTsList.length - 1].bar[4] : 100
  const precision = lastPrice >= 1000 ? 0 : lastPrice >= 100 ? 1 : 2
  const minMove = Number(Math.pow(10, -precision).toFixed(precision))
  candleSeries.applyOptions({
    priceFormat: { type: 'price', precision, minMove },
  })

  candleSeries.setData(candles)
  volumeSeries.setData(volumes)
  ma20Series.setData(props.showMa20 ? ma20 : [])

  // 构建 N 字形折线 S0 -> S1 -> S2 -> 预警柱
  const patColor = sig.direction === 'up' ? 'rgba(224, 49, 49, 0.88)' : 'rgba(15, 157, 88, 0.9)'
  const patPoints: LineData<Time>[] = []
  const markers: SeriesMarker<Time>[] = []

  const findBarTime = (targetTs: string): { t: UTCTimestamp; bar: CompactBar } | null => {
    const exact = barTsList.find((x) => x.ts === targetTs)
    if (exact) return exact
    let best: { t: UTCTimestamp; bar: CompactBar } | null = null
    for (const x of barTsList) {
      if (x.ts <= targetTs) best = x
      else break
    }
    return best
  }

  if (props.showPattern && sig.s0 && sig.s1 && sig.s2) {
    const p0 = findBarTime(sig.s0.ts)
    const p1 = findBarTime(sig.s1.ts)
    const p2 = findBarTime(sig.s2.ts)
    const warnBar = barTsList.length ? barTsList[barTsList.length - 1] : null

    const rawPts: { t: UTCTimestamp; value: number }[] = []
    if (p0) rawPts.push({ t: p0.t, value: sig.s0.price })
    if (p1) rawPts.push({ t: p1.t, value: sig.s1.price })
    if (p2) rawPts.push({ t: p2.t, value: sig.s2.price })
    if (warnBar) rawPts.push({ t: warnBar.t, value: warnBar.bar[4] })

    const dedup = new Map<number, number>()
    for (const p of rawPts) dedup.set(p.t, p.value)
    const sorted = [...dedup.entries()].sort((a, b) => a[0] - b[0])
    for (const [t, value] of sorted) patPoints.push({ time: t as UTCTimestamp, value })

    if (p0) {
      markers.push({
        time: p0.t,
        position: sig.direction === 'up' ? 'belowBar' : 'aboveBar',
        color: patColor,
        shape: sig.direction === 'up' ? 'arrowUp' : 'arrowDown',
        text: 'S0',
      })
    }
    if (p1) {
      markers.push({
        time: p1.t,
        position: sig.direction === 'up' ? 'aboveBar' : 'belowBar',
        color: patColor,
        shape: 'circle',
        size: 0.6,
        text: 'S1',
      })
    }
    if (p2) {
      markers.push({
        time: p2.t,
        position: sig.direction === 'up' ? 'belowBar' : 'aboveBar',
        color: patColor,
        shape: 'circle',
        size: 0.6,
        text: 'S2',
      })
    }
  }

  // 无论是否显示 N 字线，始终明确标出最后一根预警 K 线
  if (barTsList.length) {
    const warnBar = barTsList[barTsList.length - 1]
    markers.push({
      time: warnBar.t,
      position: sig.direction === 'up' ? 'belowBar' : 'aboveBar',
      color: '#d97706',
      shape: sig.direction === 'up' ? 'arrowUp' : 'arrowDown',
      text: '预警',
    })
  }

  // lightweight-charts 要求 markers 按 time 升序
  markers.sort((a, b) => Number(a.time) - Number(b.time))
  patternSeries.applyOptions({ color: patColor })
  patternSeries.setData(patPoints)
  markersApi.setMarkers(markers)

  // 入场 / 止损 / 目标水平虚线
  clearPriceLines()
  if (props.showPriceLines) {
    const defs: { price: number | null; color: string; title: string; style: LineStyle }[] = [
      { price: sig.entry, color: '#1565c0', title: '计划入场', style: LineStyle.Dashed },
      { price: sig.stop, color: '#e53935', title: '止损', style: LineStyle.Dashed },
      { price: sig.target, color: '#2e7d32', title: '目标 S1', style: LineStyle.Dotted },
    ]
    for (const d of defs) {
      if (d.price != null && Number.isFinite(d.price) && d.price > 0) {
        priceLines.push(
          candleSeries.createPriceLine({
            price: d.price,
            color: d.color,
            lineWidth: 1,
            lineStyle: d.style,
            axisLabelVisible: true,
            title: d.title,
          }),
        )
      }
    }
  }

  // 刷新时间轴格式化以响应 blindMeta 切换
  chart.applyOptions({
    localization: {
      timeFormatter: (time: Time) => formatTimeLabel(Number(time)),
    },
    timeScale: {
      tickMarkFormatter: (time: Time) => formatTimeLabel(Number(time)),
    },
  })

  // 应用记住的缩放比例（或首次默认视野）
  applyVisibleRange(realTotal)
  releaseCaptureTimer = window.setTimeout(() => {
    suppressZoomCapture = false
    releaseCaptureTimer = null
  }, 80)

  // 默认悬浮信息显示最后一根预警 K 线
  if (barTsList.length) {
    const last = barTsList[barTsList.length - 1]
    const prev = barTsList.length > 1 ? barTsList[barTsList.length - 2].bar[4] : null
    const b = last.bar
    hoverInfo.value = {
      timeLabel: formatTimeLabel(last.t),
      open: b[1],
      high: b[2],
      low: b[3],
      close: b[4],
      volume: b[5],
      isUp: b[4] >= b[1],
      pct: prev ? ((b[4] - prev) / prev) * 100 : null,
    }
  } else {
    hoverInfo.value = null
  }
}

function initChart() {
  if (!container.value) return
  chart = createChart(container.value, {
    autoSize: true,
    layout: {
      background: { type: ColorType.Solid, color: '#ffffff' },
      textColor: '#475569',
      fontSize: 12,
    },
    grid: {
      vertLines: { color: 'rgba(148, 163, 184, 0.14)' },
      horzLines: { color: 'rgba(148, 163, 184, 0.18)' },
    },
    crosshair: {
      mode: CrosshairMode.Normal,
      vertLine: { color: 'rgba(71, 85, 105, 0.4)', style: LineStyle.Dashed, labelBackgroundColor: '#334155' },
      horzLine: { color: 'rgba(71, 85, 105, 0.4)', style: LineStyle.Dashed, labelBackgroundColor: '#334155' },
    },
    rightPriceScale: {
      borderColor: '#e2e8f0',
      scaleMargins: { top: 0.1, bottom: 0.24 },
    },
    timeScale: {
      borderColor: '#e2e8f0',
      rightOffset: 8,
      minBarSpacing: 3,
      timeVisible: true,
      secondsVisible: false,
      tickMarkFormatter: (time: Time) => formatTimeLabel(Number(time)),
    },
    localization: {
      timeFormatter: (time: Time) => formatTimeLabel(Number(time)),
    },
  })

  candleSeries = chart.addSeries(CandlestickSeries, {
    upColor: 'rgba(224, 49, 49, 0)',
    downColor: '#43BC7C',
    wickVisible: true,
    borderVisible: true,
    borderUpColor: '#e03131',
    borderDownColor: '#43BC7C',
    wickUpColor: '#e03131',
    wickDownColor: '#43BC7C',
  })

  volumeSeries = chart.addSeries(HistogramSeries, {
    priceFormat: { type: 'volume' },
    priceScaleId: 'volume',
  })
  chart.priceScale('volume').applyOptions({
    scaleMargins: { top: 0.78, bottom: 0 },
  })

  ma20Series = chart.addSeries(LineSeries, {
    color: '#7c3aed',
    lineWidth: 1,
    priceLineVisible: false,
    lastValueVisible: false,
    crosshairMarkerVisible: false,
  })

  patternSeries = chart.addSeries(LineSeries, {
    color: 'rgba(224, 49, 49, 0.88)',
    lineWidth: 2,
    lineStyle: LineStyle.Solid,
    priceLineVisible: false,
    lastValueVisible: false,
    crosshairMarkerVisible: false,
  })

  markersApi = createSeriesMarkers(candleSeries, [])

  chart.subscribeCrosshairMove((param) => {
    if (!param.time) return
    const meta = timeToBar.get(Number(param.time))
    if (!meta) return
    const b = meta.bar
    hoverInfo.value = {
      timeLabel: formatTimeLabel(Number(param.time)),
      open: b[1],
      high: b[2],
      low: b[3],
      close: b[4],
      volume: b[5],
      isUp: b[4] >= b[1],
      pct: meta.prevClose ? ((b[4] - meta.prevClose) / meta.prevClose) * 100 : null,
    }
  })

  chart.timeScale().subscribeVisibleLogicalRangeChange((range) => {
    if (suppressZoomCapture || !range || currentTotal <= 0) return
    // 仅记录用户滚轮/拖拽/双击等主动交互产生的缩放变化，避免窗口尺寸变动覆盖偏好
    if (performance.now() - lastUserZoomAt > 1200) return
    const visibleBars = range.to - range.from
    if (!Number.isFinite(visibleBars) || visibleBars < 10) return
    const rawRightOffset = range.to - (currentTotal - 1)
    // 若用户临时向左拖很久查看早期历史，保留上次舒适的右侧留白，只更新缩放疏密
    const prevRightOffset = pendingZoom?.rightOffset ?? props.savedZoom?.rightOffset ?? 8
    const rightOffset =
      rawRightOffset >= 0 && rawRightOffset <= 60 ? rawRightOffset : prevRightOffset
    pendingZoom = {
      visibleBars: Math.max(15, Math.min(800, Number(visibleBars.toFixed(2)))),
      rightOffset: Number(rightOffset.toFixed(2)),
    }
    if (zoomEmitTimer != null) window.clearTimeout(zoomEmitTimer)
    zoomEmitTimer = window.setTimeout(() => {
      flushPendingZoom()
    }, 150)
  })

  if (typeof ResizeObserver !== 'undefined') {
    resizeObserver = new ResizeObserver(() => {
      chart?.applyOptions({})
    })
    resizeObserver.observe(container.value)
  }

  renderData()
}

onMounted(initChart)

onBeforeUnmount(() => {
  flushPendingZoom()
  if (releaseCaptureTimer != null) window.clearTimeout(releaseCaptureTimer)
  resizeObserver?.disconnect()
  clearPriceLines()
  chart?.remove()
  chart = null
})

watch(
  () => [props.signal.id, props.bars, props.blindMeta, props.showPattern, props.showPriceLines, props.showMa20],
  () => renderData(),
)
</script>

<template>
  <div
    class="blind-chart-wrap"
    @wheel.capture="markUserInteraction"
    @pointerdown.capture="markUserInteraction"
    @dblclick.capture="markUserInteraction"
    @touchstart.capture="markUserInteraction"
    @touchmove.capture="markUserInteraction"
  >
    <div ref="container" class="blind-chart-canvas" />
    <div v-if="hoverInfo" class="blind-ohlc-bar">
      <span class="ohlc-time">{{ hoverInfo.timeLabel }}</span>
      <span class="ohlc-sep" />
      <span>开 <b :class="hoverInfo.isUp ? 'up' : 'down'">{{ formatPrice(hoverInfo.open) }}</b></span>
      <span>高 <b class="up">{{ formatPrice(hoverInfo.high) }}</b></span>
      <span>低 <b class="down">{{ formatPrice(hoverInfo.low) }}</b></span>
      <span>收 <b :class="hoverInfo.isUp ? 'up' : 'down'">{{ formatPrice(hoverInfo.close) }}</b></span>
      <span v-if="hoverInfo.pct != null" :class="hoverInfo.pct >= 0 ? 'up' : 'down'">
        {{ hoverInfo.pct >= 0 ? '+' : '' }}{{ hoverInfo.pct.toFixed(2) }}%
      </span>
      <span class="ohlc-sep" />
      <span>量 <b>{{ Math.round(hoverInfo.volume) }}</b></span>
    </div>
    <div class="blind-cutoff-badge">
      已截断至预警 K 线 · 无后续数据
    </div>
  </div>
</template>

<style scoped>
.blind-chart-wrap {
  position: relative;
  width: 100%;
  height: 100%;
  min-height: 0;
  background: #fff;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  overflow: hidden;
}
.blind-chart-canvas {
  position: absolute;
  inset: 0;
}
.blind-ohlc-bar {
  position: absolute;
  top: 10px;
  left: 12px;
  z-index: 5;
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 12px;
  color: #334155;
  background: rgba(255, 255, 255, 0.9);
  border: 1px solid rgba(100, 116, 139, 0.25);
  border-radius: 6px;
  padding: 4px 10px;
  pointer-events: none;
  font-variant-numeric: tabular-nums;
}
.ohlc-time {
  font-weight: 600;
  color: #0f172a;
}
.ohlc-sep {
  width: 1px;
  height: 12px;
  background: #cbd5e1;
}
.blind-ohlc-bar b.up,
.blind-ohlc-bar span.up {
  color: #d93025;
}
.blind-ohlc-bar b.down,
.blind-ohlc-bar span.down {
  color: #0f9d58;
}
.blind-cutoff-badge {
  position: absolute;
  right: 72px;
  top: 10px;
  z-index: 5;
  font-size: 11px;
  font-weight: 600;
  color: #b45309;
  background: rgba(254, 243, 199, 0.92);
  border: 1px solid rgba(245, 158, 11, 0.45);
  border-radius: 999px;
  padding: 3px 10px;
  pointer-events: none;
}
</style>
