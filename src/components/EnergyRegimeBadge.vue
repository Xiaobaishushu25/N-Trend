<script setup lang="ts">
import { computed } from 'vue'
import type { EnergyRegime } from '../types'

const props = defineProps<{ symbol?: string; snapshot?: EnergyRegime | null; detailed?: boolean }>()
const applicable = computed(() => props.symbol == null || /^(BU|EB|EG|MA|PP|L|V|SA|FU|PX|FG|UR|SH|SP)0$/.test(props.symbol))
const label = computed(() => {
  switch (props.snapshot?.status) {
    case 'risk': return '反转震荡'
    case 'normal': return '未触发'
    case 'unavailable': return '数据不足'
    default: return '未记录'
  }
})
const explanation = computed(() => {
  const s = props.snapshot
  if (!s) return '没有前向快照，历史信号不补算'
  const openings = s.openings.map(([ts, pct]) =>
    ts.slice(5, 16) + ' ' + (pct > 0 ? '+' : '') + pct.toFixed(3) + '%').join(' → ')
  return [
    s.reason,
    s.efficiency == null ? '' : '23 根路径效率 ' + (s.efficiency * 100).toFixed(2) + '%',
    s.reversed == null ? '' : s.reversed ? '两次开盘反向' : '两次开盘未反向',
    openings,
    s.as_of && '行情截至 ' + s.as_of,
    '记录于 ' + s.observed_at,
    s.version,
  ].filter(Boolean).join(' · ')
})
const rule = '两次开盘反向且路径效率 ≤ 15% 时标记反转震荡，仅观察，不参与交易决策'
</script>

<template>
  <div v-if="applicable && detailed" class="energy-detail">
    <strong>预警时能化环境</strong>
    <span class="energy-label" :class="snapshot?.status">{{ label }}</span>
    <div>{{ explanation }}</div>
    <div>{{ rule }}</div>
  </div>
  <span v-else-if="applicable" class="energy-label" :class="snapshot?.status"
    :title="explanation + '。' + rule">{{ label }}</span>
  <span v-else-if="!detailed">—</span>
</template>

<style scoped>
.energy-detail { padding: 8px 0; line-height: 1.65; font-size: 12px; overflow-wrap: anywhere; }
.energy-detail strong { margin-right: 8px; }
.energy-label { white-space: nowrap; font-size: 12px; opacity: .72; }
.energy-label.risk { opacity: 1; font-weight: 600; color: #ba5705; background: #ffedd5; border-radius: 4px; padding: 2px 5px; }
.energy-label.unavailable { text-decoration: underline dotted; text-underline-offset: 3px; }
</style>
