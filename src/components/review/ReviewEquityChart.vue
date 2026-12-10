<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import type { ReviewEquityPoint, ReviewGroup } from '../../types/review'
import { equityStats, equityView, monthlyPnl, type EquityMode, type EquityUnit } from '../../utils/reviewEquity'
import { fmtAmount, fmtNumber, fmtR, fmtShortTime, pnlTone } from '../../utils/format'

type ChartMode = EquityMode | 'symbol_pnl' | 'monthly'
const props = defineProps<{
  points: ReviewEquityPoint[]
  symbolGroups?: ReviewGroup[]
  isInstance?: boolean
  loading?: boolean
}>()

/** 默认落在「净金额」：这是复盘里最常看的累计盈亏口径。 */
const mode = ref<ChartMode>('net_amount')
const metric = computed<EquityMode>(() =>
  mode.value === 'net_amount' || mode.value === 'drawdown' ? mode.value : 'net_r',
)
const wrap = ref<HTMLElement | null>(null)
const width = ref(680)
const hover = ref<number | null>(null)

const HEIGHT = 212
const PAD = { left: 46, right: 14, top: 14, bottom: 22 }

const series = computed(() => equityView(props.points, metric.value))
/** 毛曲线：未扣成本的同口径累计，与净曲线并排画在同一张图里。 */
const grossSeries = computed(() => equityView(props.points, metric.value, 'gross'))
const dual = computed(() => {
  if (metric.value === 'drawdown') return false
  const gross = grossSeries.value
  if (gross.length !== series.value.length || !gross.length) return false
  return gross.some((point, index) => Math.abs(point.value - series.value[index].value) > 1e-6)
})
/** 毛 − 净的差即累计成本（实盘为手续费）。 */
const costTotal = computed(() => {
  if (!dual.value) return 0
  const gross = grossSeries.value[grossSeries.value.length - 1]?.value ?? 0
  const net = series.value[series.value.length - 1]?.value ?? 0
  return gross - net
})
const unit = computed<EquityUnit>(() => (metric.value === 'net_amount' ? 'net_amount' : 'net_r'))
const stats = computed(() => equityStats(props.points, unit.value))
const months = computed(() => monthlyPnl(props.points, unit.value))

const symbolBars = computed(() => {
  const list = (props.symbolGroups ?? [])
    .map((g) => ({
      symbol: g.key[0] ?? '',
      totalR: g.statistics.metrics.total_net_r?.value ?? null,
      winRate: g.statistics.metrics.win_rate_net_r?.value ?? null,
      settled: g.statistics.counts?.settled ?? 0,
    }))
    .filter((item) => item.symbol && item.totalR != null && Number.isFinite(item.totalR))
    .sort((a, b) => (b.totalR ?? 0) - (a.totalR ?? 0))
  if (list.length <= 16) return list
  return [...list.slice(0, 8), ...list.slice(-8)]
})
const symbolMaxAbs = computed(() =>
  Math.max(1, ...symbolBars.value.map((s) => Math.abs(s.totalR ?? 0))),
)
const monthMaxAbs = computed(() =>
  Math.max(1, ...months.value.map((m) => Math.abs(m.value))),
)

const innerW = computed(() => Math.max(40, width.value - PAD.left - PAD.right))
const innerH = HEIGHT - PAD.top - PAD.bottom

const range = computed(() => {
  if (!series.value.length) return { min: -1, max: 1 }
  const values = dual.value
    ? [...series.value.map((point) => point.value), ...grossSeries.value.map((point) => point.value)]
    : series.value.map((point) => point.value)
  const min = Math.min(0, ...values)
  const max = Math.max(0, ...values)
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
/** 毛曲线用同一组 x 坐标，保证两条线严格对齐。 */
const grossPath = computed(() =>
  dual.value
    ? grossSeries.value.map((point, index) => `${index ? 'L' : 'M'}${xAt(index).toFixed(2)},${yAt(point.value).toFixed(2)}`).join(' ')
    : '',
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
const hoverGross = computed(() => (dual.value ? grossSeries.value[hover.value ?? -1] ?? null : null))

const subtitle = computed(() => {
  const prefix = props.isInstance ? '实盘成交' : '基准回放'
  if (mode.value === 'symbol_pnl') return `${prefix}各品种累计净R贡献（正负Top合计 ${symbolBars.value.length} 品种）`
  if (mode.value === 'monthly') return `按平仓月份汇总 · 共 ${months.value.length} 个月`
  return metric.value === 'drawdown'
    ? `从历史峰值回落 · ${series.value.length} 个结算点`
    : `${prefix}按平仓时间累计 · ${series.value.length} 个结算点`
})
const costLabel = computed(() => (props.isInstance ? '手续费' : '成本'))
/** 图例：实线净、虚线毛，两者之差就是手续费/成本。 */
const legend = computed(() =>
  dual.value
    ? { net: `${props.isInstance ? '净盈亏' : '净额'}（已扣${costLabel.value}）`, gross: `毛${props.isInstance ? '盈亏' : '额'}（未扣）` }
    : null,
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
        <span class="rv-card-title">{{ mode === 'symbol_pnl' ? '品种盈亏贡献' : mode === 'monthly' ? '月度盈亏分布' : props.isInstance ? '实盘累计盈亏曲线' : '基准累计盈亏曲线' }}</span>
        <span class="rv-card-sub">{{ subtitle }}</span>
        <span v-if="legend" class="equity-legend rv-num">
          <i class="lg-line lg-net" />{{ legend.net }}
          <i class="lg-line lg-gross" />{{ legend.gross }}
        </span>
      </div>
      <div class="equity-side">
        <span v-if="last && mode !== 'symbol_pnl' && mode !== 'monthly'" class="equity-last rv-num" :class="lastClass">{{ fmtValue(last.value) }}</span>
        <div class="seg">
          <button type="button" :class="{ active: mode === 'net_amount' }" @click="mode = 'net_amount'">净金额</button>
          <button type="button" :class="{ active: mode === 'symbol_pnl' }" @click="mode = 'symbol_pnl'">品种贡献</button>
          <button type="button" :class="{ active: mode === 'monthly' }" @click="mode = 'monthly'">月度</button>
          <button type="button" :class="{ active: mode === 'net_r' }" @click="mode = 'net_r'">净R曲线</button>
          <button
            type="button"
            title="从历史峰值回落；0 表示仍在历史新高"
            :class="{ active: mode === 'drawdown' }"
            @click="mode = 'drawdown'"
          >回撤</button>
        </div>
      </div>
    </div>
    <div v-if="mode === 'symbol_pnl'" class="bar-board">
      <div v-if="!symbolBars.length" class="rv-empty">{{ loading ? '正在统计品种贡献…' : '暂无品种结算数据' }}</div>
      <div v-else class="sym-bar-grid">
        <div
          v-for="item in symbolBars"
          :key="item.symbol"
          class="sym-bar-row"
          :title="`${item.symbol} · 结算 ${item.settled} 笔 · 胜率 ${item.winRate == null ? '—' : (item.winRate * 100).toFixed(1) + '%'} · 累计 ${fmtR(item.totalR)}`"
        >
          <span class="sym-bar-name rv-num">{{ item.symbol }}</span>
          <div class="sym-bar-track">
            <div
              class="sym-bar-fill"
              :class="(item.totalR ?? 0) >= 0 ? 'is-up' : 'is-down'"
              :style="{ width: `${Math.max(3, (Math.abs(item.totalR ?? 0) / symbolMaxAbs) * 100)}%` }"
            />
          </div>
          <span class="sym-bar-val rv-num" :class="(item.totalR ?? 0) >= 0 ? 'rv-up' : 'rv-down'">
            {{ fmtR(item.totalR) }}
          </span>
        </div>
      </div>
    </div>
    <div v-else-if="mode === 'monthly'" class="bar-board">
      <div v-if="!months.length" class="rv-empty">{{ loading ? '正在统计月度盈亏…' : '暂无月度结算数据' }}</div>
      <div v-else class="sym-bar-grid">
        <div v-for="m in months" :key="m.month" class="sym-bar-row">
          <span class="sym-bar-name rv-num">{{ m.month }}</span>
          <div class="sym-bar-track">
            <div
              class="sym-bar-fill"
              :class="m.value >= 0 ? 'is-up' : 'is-down'"
              :style="{ width: `${Math.max(3, (Math.abs(m.value) / monthMaxAbs) * 100)}%` }"
            />
          </div>
          <span class="sym-bar-val rv-num" :class="m.value >= 0 ? 'rv-up' : 'rv-down'">
            {{ fmtR(m.value) }}
          </span>
        </div>
      </div>
    </div>
    <div v-else-if="!series.length" class="rv-empty">{{ loading ? '正在加载权益曲线…' : '暂无可结算信号，暂无权益曲线' }}</div>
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
          <path v-if="grossPath" class="line-gross" :d="grossPath" />
          <path class="line" :class="{ 'line-dd': metric === 'drawdown' }" :d="linePath" />
          <template v-if="hoverPoint">
            <line class="cross" :x1="hoverPoint.x" :x2="hoverPoint.x" :y1="PAD.top" :y2="HEIGHT - PAD.bottom" />
            <circle v-if="hoverGross" class="dot dot-gross" :cx="hoverPoint.x" :cy="yAt(hoverGross.value)" r="3" />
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
          <div v-else-if="hoverGross" class="tooltip-sub">毛 {{ fmtValue(hoverGross.value) }}</div>
          <div class="tooltip-id">#{{ hoverPoint.event_id }}</div>
        </div>
      </div>
      <div class="equity-foot rv-num">
        <span>峰值 <b :class="`rv-${pnlTone(stats.peak)}`">{{ fmtStat(stats.peak) }}</b></span>
        <span>{{ metric === 'drawdown' ? '权益' : '当前' }} <b :class="`rv-${pnlTone(stats.final)}`">{{ fmtStat(stats.final) }}</b></span>
        <span>最大回撤 <b class="rv-down">{{ stats.maxDrawdown > 1e-9 ? fmtStat(-stats.maxDrawdown) : '—' }}</b></span>
        <span v-if="dual">累计{{ costLabel }} <b class="rv-warn">{{ fmtStat(Math.abs(costTotal)) }}</b></span>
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
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px 12px;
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
/* 毛曲线：同口径未扣成本，用灰色虚线压在净曲线后面。 */
.line-gross {
  fill: none;
  stroke: #94a3b8;
  stroke-width: 1.4;
  stroke-dasharray: 4 3;
  stroke-linejoin: round;
  stroke-linecap: round;
}
.dot-gross {
  fill: #94a3b8;
  stroke: #fff;
  stroke-width: 1.2;
}
.equity-legend {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  margin-left: 10px;
  color: var(--rv-text-3);
  font-size: 10.5px;
  white-space: nowrap;
}
.lg-line {
  display: inline-block;
  width: 14px;
  height: 0;
  border-top-width: 2px;
  border-top-style: solid;
}
.lg-net {
  border-top-color: #1d4ed8;
}
.lg-gross {
  border-top-color: #94a3b8;
  border-top-style: dashed;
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
.bar-board {
  padding: 4px 16px 12px;
  min-height: 212px;
}
.sym-bar-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px 18px;
}
@media (max-width: 780px) {
  .sym-bar-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}
.sym-bar-row {
  display: grid;
  grid-template-columns: 60px minmax(0, 1fr) 62px;
  align-items: center;
  gap: 8px;
  font-size: 11.5px;
}
.sym-bar-name {
  font-weight: 600;
  color: var(--rv-text-2);
}
.sym-bar-track {
  height: 8px;
  border-radius: 3px;
  background: var(--rv-bg-subtle);
  overflow: hidden;
}
.sym-bar-fill {
  height: 100%;
  border-radius: 3px;
}
.sym-bar-fill.is-up {
  background: var(--rv-up);
  opacity: 0.82;
}
.sym-bar-fill.is-down {
  background: var(--rv-down);
  opacity: 0.82;
}
.sym-bar-val {
  text-align: right;
  font-weight: 600;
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
