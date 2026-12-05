<script setup lang="ts">
import { computed } from 'vue'
import type { ReviewStatistics } from '../../types/review'
import { fmtNumber, fmtPct, fmtR, pnlTone } from '../../utils/format'

const props = defineProps<{
  statistics: ReviewStatistics | null
  total: number
  loading?: boolean
}>()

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
  const settled = count('settled')
  const triggered = count('triggered')
  const wins = count('net_r:wins')
  const losses = count('net_r:losses')
  const avgR = metric('avg_net_r')?.value ?? null
  const totalR = metric('total_net_r')?.value ?? null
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
      sub: `已触发 ${triggered} · 已结算 ${settled}`,
      tone: '',
      hint: '当前筛选与去重口径下的信号总数',
    },
    {
      label: '胜率',
      value: fmtPct(winRate),
      sub: `胜 ${wins} / 负 ${losses}`,
      tone: winRate == null ? '' : winRate >= 0.5 ? 'up' : 'down',
      hint: '按已平仓净R口径统计，盈亏平均计入分母',
    },
    {
      label: '平均净R',
      value: fmtR(avgR),
      sub: `累计 ${fmtR(totalR)}`,
      tone: toneOf(avgR),
      hint: '扣除滑点与估算费用后的每笔平均R',
    },
    {
      label: '盈亏比',
      value: payoff == null ? '—' : fmtNumber(payoff, 2),
      sub: `盈利因子 ${pf == null ? '—' : fmtNumber(pf, 2)}`,
      tone: payoff == null ? '' : payoff >= 1 ? 'up' : 'down',
      hint: '平均盈利R / 平均亏损R；盈利因子为总盈利 / 总亏损',
    },
    {
      label: '最大回撤',
      value: drawdown == null ? '—' : `-${fmtNumber(drawdown, 2)}R`,
      sub: '按平仓顺序峰值回落',
      tone: drawdown == null ? '' : 'down',
      hint: '累计净R曲线从峰值的最大回落，数值越小越好',
    },
    {
      label: '平均持仓',
      value: bars == null ? '—' : `${fmtNumber(bars, 1)} 根`,
      sub: `平均等待 ${wait == null ? '—' : fmtNumber(wait, 1)} 根`,
      tone: '',
      hint: '15分钟交易K计数；等待为预警到触发的K线数',
    },
  ]
})
</script>

<template>
  <div class="kpi-grid" :class="{ 'rv-loading': loading }">
    <div v-for="card in cards" :key="card.label" class="kpi-card rv-card" :title="card.hint">
      <div class="kpi-label">{{ card.label }}</div>
      <div class="kpi-value rv-num" :class="card.tone ? `rv-${card.tone}` : ''">{{ card.value }}</div>
      <div class="kpi-sub rv-num">{{ card.sub }}</div>
    </div>
  </div>
</template>

<style scoped>
.kpi-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(148px, 1fr));
  gap: 10px;
}
.kpi-card {
  padding: 12px 14px 11px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}
.kpi-label {
  font-size: 11px;
  color: var(--rv-text-3);
  letter-spacing: 0.2px;
}
.kpi-value {
  font-size: 22px;
  font-weight: 650;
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
</style>
