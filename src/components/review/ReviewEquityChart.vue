<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import type { ReviewEquityPoint } from '../../types/review'
import { equityStats, equityView, monthlyPnl, type EquityMode, type EquityUnit } from '../../utils/reviewEquity'
import { fmtAmount, fmtNumber, fmtR, fmtShortTime, pnlTone } from '../../utils/format'

const props = defineProps<{ points: ReviewEquityPoint[]; loading?: boolean }>()

const metric = ref<EquityMode>('net_r')
const wrap = ref<HTMLElement | null>(null)
const width = ref(680)
const hover = ref<number | null>(null)

const HEIGHT = 212
const PAD = { left: 46, right: 14, top: 14, bottom: 22 }

const series = computed(() => equityView(props.points, metric.value))
const unit = computed<EquityUnit>(() => (metric.value === 'net_amount' ? 'net_amount' : 'net_r'))
const stats = computed(() => equityStats(props.points, unit.value))
const months = computed(() => monthlyPnl(props.points, unit.value))

const innerW = computed(() => Math.max(40, width.value - PAD.left - PAD.right))
const innerH = HEIGHT - PAD.top - PAD.bottom

const range = computed(() => {
  if (!series.value.length) return { min: -1, max: 1 }
  const min = Math.min(0, ...series.value.map((point) => point.value))
  const max = Math.max(0, ...series.value.map((point) => point.value))
  if (Math.abs(max - min) < 1e-9) {
    return { min: -1, max: 1 }
  }
  // 全负时不再给 0 上方留白，避免把空白误读成“曾经盈利”。
  if (max <= 0) {
    return { min: min - Math.max(1e-6, -min * 0.06), max: 0 }
  }
  if (min >= 0) {
    return { min: 0, max: max + Math.max(1e-6, max * 0.06) }
  }
  const pad = (max - min) * 0.06
  return { min: min - pad, max: max + pad }
})

const xAt = (index: number) =>
  PAD.left + (series.value.length <= 1 ? innerW.value / 2 : (index / (series.value.length - 1)) * innerW.value)
const yAt = (value: number) =>
  PAD.top + innerH - ((value - range.value.min) / (range.value.max - range.value.min)) * innerH
const zeroY = computed(() => yAt(0))

const linePath = computed(() =>
  series.value.map((point, index) => `${index ? 'L' : 'M'}${xAt(index).toFixed(2)},${yAt(point.value).toFixed(2)}`).join(' '),
)
const areaPath = computed(() => {
  if (!series.value.length) return ''
  const lastX = xAt(series.value.length - 1)
  const firstX = xAt(0)
  return `${linePath.value} L${lastX.toFixed(2)},${zeroY.value.toFixed(2)} L${firstX.toFixed(2)},${zeroY.value.toFixed(2)} Z`
})

const ticks = computed(() => {
  const { min, max } = range.value
  const mid = (min + max) / 2
  const values = [max, mid, min, 0]
  const unique = values.filter((value, index) => values.findIndex((v) => Math.abs(v - value) < 1e-6) === index)
  return unique.map((value) => ({ value, y: yAt(value) }))
})

const last = computed(() => series.value[series.value.length - 1] ?? null)
const lastClass = computed(() =>
  metric.value === 'drawdown' ? 'rv-warn' : `rv-${pnlTone(last.value?.value ?? null)}`,
)
const fmtValue = (value: number) => (metric.value === 'net_amount' ? fmtAmount(value, 0) : fmtR(value))
const fmtStat = (value: number) => (unit.value === 'net_amount' ? fmtAmount(value, 0) : fmtR(value))
const monthNote = computed(() => {
  if (months.value.length < 2 || months.value.some((item) => item.value >= -1e-9)) return ''
  const worst = months.value.reduce((a, b) => (a.value <= b.value ? a : b))
  return `${months.value.length} 个月全部为负 · 最差 ${worst.month.slice(5)}月 ${fmtStat(worst.value)}`
})

const hoverPoint = computed(() => {
  if (hover.value == null) return null
  const point = series.value[hover.value]
  if (!point) return null
  return { ...point, x: xAt(hover.value), y: yAt(point.value) }
})

const subtitle = computed(() =>
  metric.value === 'drawdown'
    ? `从历史峰值回落 · ${series.value.length} 个结算点`
    : `按平仓时间累计 · ${series.value.length} 个结算点`,
)

function onMove(event: MouseEvent) {
  if (!series.value.length) return
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
  const px = Math.min(Math.max(event.clientX - rect.left, PAD.left), width.value - PAD.right)
  const ratio = series.value.length <= 1 ? 0 : (px - PAD.left) / innerW.value
  hover.value = Math.max(0, Math.min(series.value.length - 1, Math.round(ratio * (series.value.length - 1))))
}
function onLeave() {
  hover.value = null
}

let observer: ResizeObserver | null = null
onMounted(() => {
  if (!wrap.value) return
  const update = () => {
    if (wrap.value) width.value = Math.max(280, wrap.value.clientWidth)
  }
  update()
  observer = new ResizeObserver(update)
  observer.observe(wrap.value)
})
onBeforeUnmount(() => observer?.disconnect())
</script>

<template>
  <div ref="wrap" class="equity" :class="{ 'rv-loading': loading }">
    <div class="equity-head">
      <div class="equity-title">
        <span class="rv-card-title">累计盈亏曲线</span>
        <span class="rv-card-sub">{{ subtitle }}</span>
      </div>
      <div class="equity-side">
        <span v-if="last" class="equity-last rv-num" :class="lastClass">{{ fmtValue(last.value) }}</span>
        <div class="seg">
          <button type="button" :class="{ active: metric === 'net_r' }" @click="metric = 'net_r'">净R</button>
          <button type="button" :class="{ active: metric === 'net_amount' }" @click="metric = 'net_amount'">净金额</button>
          <button
            type="button"
            title="从历史峰值回落；0 表示仍在历史新高"
            :class="{ active: metric === 'drawdown' }"
            @click="metric = 'drawdown'"
          >回撤</button>
        </div>
      </div>
    </div>
    <div v-if="!series.length" class="rv-empty">{{ loading ? '正在加载权益曲线…' : '暂无可结算信号，暂无权益曲线' }}</div>
    <template v-else>
      <div class="equity-canvas" @mousemove="onMove" @mouseleave="onLeave">
        <svg :viewBox="`0 0 ${width} ${HEIGHT}`" :width="width" :height="HEIGHT" role="img" aria-label="累计盈亏曲线">
          <defs>
            <linearGradient id="rv-equity-fill" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stop-color="#1d4ed8" stop-opacity="0.16" />
              <stop offset="100%" stop-color="#1d4ed8" stop-opacity="0.01" />
            </linearGradient>
            <linearGradient id="rv-drawdown-fill" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stop-color="#d97706" stop-opacity="0.16" />
              <stop offset="100%" stop-color="#d97706" stop-opacity="0.02" />
            </linearGradient>
          </defs>
          <g class="grid">
            <line v-for="tick in ticks" :key="tick.value" :x1="PAD.left" :x2="width - PAD.right" :y1="tick.y" :y2="tick.y" />
          </g>
          <text
            v-for="tick in ticks"
            :key="`label-${tick.value}`"
            class="axis"
            :x="PAD.left - 7"
            :y="tick.y + 3.5"
            text-anchor="end"
          >{{ metric === 'net_amount' ? fmtNumber(tick.value, 0) : fmtNumber(tick.value, 1) + 'R' }}</text>
          <line class="zero" :x1="PAD.left" :x2="width - PAD.right" :y1="zeroY" :y2="zeroY" />
          <path
            class="area"
            :d="areaPath"
            :fill="metric === 'drawdown' ? 'url(#rv-drawdown-fill)' : 'url(#rv-equity-fill)'"
          />
          <path class="line" :class="{ 'line-dd': metric === 'drawdown' }" :d="linePath" />
          <template v-if="hoverPoint">
            <line class="cross" :x1="hoverPoint.x" :x2="hoverPoint.x" :y1="PAD.top" :y2="HEIGHT - PAD.bottom" />
            <circle class="dot" :class="{ 'dot-dd': metric === 'drawdown' }" :cx="hoverPoint.x" :cy="hoverPoint.y" r="3.5" />
          </template>
          <circle
            v-if="last"
            :cx="xAt(series.length - 1)"
            :cy="yAt(last.value)"
            r="3"
            :fill="metric === 'drawdown' ? 'var(--rv-warn)' : lastClass === 'rv-up' ? 'var(--rv-up)' : lastClass === 'rv-down' ? 'var(--rv-down)' : '#8a94a6'"
          />
          <text class="axis" :x="PAD.left" :y="HEIGHT - 5" text-anchor="start">{{ fmtShortTime(series[0].ts) }}</text>
          <text class="axis" :x="width - PAD.right" :y="HEIGHT - 5" text-anchor="end">{{ fmtShortTime(series[series.length - 1].ts) }}</text>
        </svg>
        <div
          v-if="hoverPoint"
          class="tooltip rv-num"
          :style="{ left: `${Math.min(Math.max(hoverPoint.x + 10, 8), width - 168)}px`, top: `${Math.max(hoverPoint.y - 54, 4)}px` }"
        >
          <div class="tooltip-time">{{ hoverPoint.ts }}</div>
          <div class="tooltip-value" :class="metric === 'drawdown' ? 'rv-warn' : `rv-${pnlTone(hoverPoint.value)}`">{{ fmtValue(hoverPoint.value) }}</div>
          <div v-if="metric === 'drawdown'" class="tooltip-sub">权益 {{ fmtR(hoverPoint.equity) }}</div>
          <div class="tooltip-id">#{{ hoverPoint.event_id }}</div>
        </div>
      </div>
      <div class="equity-foot rv-num">
        <span>峰值 <b :class="`rv-${pnlTone(stats.peak)}`">{{ fmtStat(stats.peak) }}</b></span>
        <span>{{ metric === 'drawdown' ? '权益' : '当前' }} <b :class="`rv-${pnlTone(stats.final)}`">{{ fmtStat(stats.final) }}</b></span>
        <span>最大回撤 <b class="rv-down">{{ stats.maxDrawdown > 1e-9 ? fmtStat(-stats.maxDrawdown) : '—' }}</b></span>
        <span v-if="stats.peak <= 1e-9 && stats.final < -1e-9" class="foot-note">全程未回到 0 以上</span>
        <span v-if="monthNote" class="foot-sub">{{ monthNote }}</span>
      </div>
    </template>
  </div>
</template>

<style scoped>
.equity {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.equity-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 16px 8px;
  flex: none;
}
.equity-title {
  min-width: 0;
}
.equity-side {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: none;
}
.equity-last {
  font-size: 16px;
  font-weight: 650;
}
.seg {
  display: inline-flex;
  padding: 2px;
  border: 1px solid var(--rv-border);
  border-radius: 7px;
  background: #f7f9fc;
}
.seg button {
  border: 0;
  background: transparent;
  color: var(--rv-text-3);
  font-size: 11px;
  line-height: 20px;
  padding: 0 8px;
  border-radius: 5px;
  cursor: pointer;
}
.seg button.active {
  background: #fff;
  color: var(--rv-text);
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}
.equity-canvas {
  position: relative;
  padding: 0 4px 4px;
}
.equity-canvas svg {
  display: block;
  overflow: visible;
}
.grid line {
  stroke: #eef1f6;
  stroke-width: 1;
}
.zero {
  stroke: #dfe4ed;
  stroke-width: 1;
  stroke-dasharray: 3 3;
}
.axis {
  fill: var(--rv-text-3);
  font-size: 10px;
  font-variant-numeric: tabular-nums;
}
.area {
  stroke: none;
}
.line {
  fill: none;
  stroke: #1d4ed8;
  stroke-width: 1.8;
  stroke-linejoin: round;
  stroke-linecap: round;
}
.line-dd {
  stroke: var(--rv-warn);
}
.cross {
  stroke: #cbd5e1;
  stroke-width: 1;
  stroke-dasharray: 3 3;
}
.dot {
  fill: #1d4ed8;
  stroke: #fff;
  stroke-width: 1.5;
}
.dot-dd {
  fill: var(--rv-warn);
}
.equity-foot {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 12px;
  padding: 2px 16px 10px;
  color: var(--rv-text-3);
  font-size: 10.5px;
}
.equity-foot b {
  font-weight: 600;
}
.foot-note {
  color: var(--rv-warn);
}
.foot-sub {
  color: var(--rv-text-3);
  opacity: 0.9;
}
.tooltip {
  position: absolute;
  pointer-events: none;
  background: rgba(31, 35, 41, 0.92);
  color: #fff;
  border-radius: 7px;
  padding: 6px 8px;
  font-size: 11px;
  line-height: 1.45;
  box-shadow: 0 6px 18px rgba(15, 23, 42, 0.18);
  white-space: nowrap;
}
.tooltip-time {
  opacity: 0.7;
  font-size: 10px;
}
.tooltip-value {
  font-size: 13px;
  font-weight: 650;
}
.tooltip-value.rv-up {
  color: #ff8a8a;
}
.tooltip-value.rv-down {
  color: #6fd6a3;
}
.tooltip-value.rv-warn {
  color: #ffc46b;
}
.tooltip-sub {
  opacity: 0.76;
  font-size: 10px;
}
.tooltip-id {
  opacity: 0.55;
  font-size: 9px;
}
</style>
