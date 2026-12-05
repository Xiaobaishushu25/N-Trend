<script setup lang="ts">
import { computed } from 'vue'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import type { ReviewStatistics } from '../../types/review'
import { fmtAmount, fmtNumber, fmtPct, fmtR, pnlTone } from '../../utils/format'

const props = defineProps<{
  statistics: ReviewStatistics | null
  total: number
  loading?: boolean
}>()

const published = usePublishedReviewStore()

type Tone = '' | 'up' | 'down' | 'flat' | 'warn'

interface Card {
  label: string
  value: string
  sub: string
  tone: Tone
  hint: string
}

const metric = (key: string) => props.statistics?.metrics?.[key] ?? null
const count = (key: string) => props.statistics?.counts?.[key] ?? 0
const toneOf = (value: number | null | undefined): Tone => {
  const tone = pnlTone(value)
  return tone === 'up' ? 'up' : tone === 'down' ? 'down' : 'flat'
}

const cards = computed<Card[]>(() => {
  const lots = published.displayLots || 1
  const settled = count('settled')
  const triggered = count('triggered')
  const triggerRate = props.total > 0 ? triggered / props.total : null
  const wins = count('net_r:wins')
  const losses = count('net_r:losses')
  const avgR = metric('avg_net_r')?.value ?? null
  const totalR = metric('total_net_r')?.value ?? null
  const totalAmt = metric('total_net_amount')?.value ?? null
  const avgAmt = metric('avg_net_amount')?.value ?? null
  const scaledTotalAmt = totalAmt != null ? totalAmt * lots : null
  const scaledAvgAmt = avgAmt != null ? avgAmt * lots : null
  const winRate = metric('win_rate_net_r')?.value ?? null
  const payoff = metric('payoff_net_r')?.value ?? null
  const pf = metric('profit_factor_net_r')?.value ?? null
  const drawdown = metric('max_drawdown_net_r')?.value ?? null
  const bars = metric('avg_bars_held')?.value ?? null
  const wait = metric('avg_wait_bars')?.value ?? null
  return [
    {
      label: '信号样本',
      value: fmtNumber(props.total, 0),
      sub: `触发 ${triggered} (${fmtPct(triggerRate)}) · 结算 ${settled}`,
      tone: '',
      hint: '当前筛选与样本口径下的信号总数及触发率',
    },
    {
      label: '净R胜率',
      value: fmtPct(winRate),
      sub: `胜 ${wins} / 负 ${losses} · 盈亏比 ${payoff == null ? '—' : fmtNumber(payoff, 2)}`,
      tone: winRate == null ? '' : winRate >= 0.5 ? 'up' : 'down',
      hint: '按已平仓净R口径统计，盈亏比 = 平均盈利R / 平均亏损R',
    },
    {
      label: '累计净R',
      value: fmtR(totalR),
      sub: `单笔均值 ${fmtR(avgR)}`,
      tone: toneOf(totalR),
      hint: '扣除滑点与估算手续费后的累计净R与单笔期望R',
    },
    {
      label: lots > 1 ? `累计净金额 (${lots}手)` : '累计净金额',
      value: fmtAmount(scaledTotalAmt, 0),
      sub: `单笔均值 ${fmtAmount(scaledAvgAmt, 0)}`,
      tone: toneOf(scaledTotalAmt),
      hint: '按当前手数估算的累计净盈亏金额',
    },
    {
      label: '最大回撤',
      value: drawdown == null ? '—' : `-${fmtNumber(drawdown, 2)}R`,
      sub: `盈利因子 ${pf == null ? '—' : fmtNumber(pf, 2)}`,
      tone: drawdown == null ? '' : 'down',
      hint: '累计净R曲线峰值最大回落；盈利因子 = 总盈利 / 总亏损',
    },
    {
      label: '持仓效率',
      value: bars == null ? '—' : `${fmtNumber(bars, 1)} K`,
      sub: `平均等待 ${wait == null ? '—' : fmtNumber(wait, 1)} K`,
      tone: '',
      hint: '15分钟K线计数：持仓K线与预警到触发等待K线',
    },
  ]
})
</script>

<template>
  <div class="kpi-strip" :class="{ 'rv-loading': loading }">
    <div
      v-for="card in cards"
      :key="card.label"
      class="kpi-cell rv-card"
      :class="card.tone ? `tone-${card.tone}` : ''"
      :title="card.hint"
    >
      <div class="kpi-label">{{ card.label }}</div>
      <div class="kpi-value rv-num" :class="card.tone ? `rv-${card.tone}` : ''">{{ card.value }}</div>
      <div class="kpi-sub rv-num">{{ card.sub }}</div>
    </div>
  </div>
</template>

<style scoped>
.kpi-strip {
  display: grid;
  grid-template-columns: repeat(6, minmax(0, 1fr));
  gap: 8px;
}
.kpi-cell {
  padding: 9px 11px 8px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  border-top: 2px solid var(--rv-border-strong);
}
.kpi-cell.tone-up {
  border-top-color: var(--rv-up);
}
.kpi-cell.tone-down {
  border-top-color: var(--rv-down);
}
.kpi-label {
  font-size: 11px;
  font-weight: 500;
  color: var(--rv-text-3);
}
.kpi-value {
  font-size: 18px;
  font-weight: 700;
  line-height: 1.25;
  color: var(--rv-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.kpi-sub {
  font-size: 11px;
  color: var(--rv-text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
@media (max-width: 1100px) {
  .kpi-strip {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
}
@media (max-width: 640px) {
  .kpi-strip {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}
</style>
