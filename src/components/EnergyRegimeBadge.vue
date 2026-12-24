<script setup lang="ts">
import { computed } from 'vue'
import type { EnergyRegime } from '../types'
import { ENERGY_FIXED_THRESHOLD } from '../utils/energyRegime'

const props = defineProps<{
  symbol?: string
  direction?: string
  snapshot?: EnergyRegime | null
  detailed?: boolean
  mode?: 'full' | 'legacy' | 'er' | 'peer'
}>()
const applicable = computed(() => props.symbol == null || /^(BU|EB|EG|MA|PP|L|V|SA|FU|PX|FG|UR|SH|SP)0$/.test(props.symbol))
const label = computed(() => {
  switch (props.snapshot?.status) {
    case 'risk': return '反转震荡'
    case 'normal': return '未触发'
    case 'unavailable': return '数据不足'
    default: return '未记录'
  }
})
const erInfo = computed(() => {
  const er = props.snapshot?.efficiency
  if (typeof er !== 'number' || !Number.isFinite(er)) return null
  const high = er >= ENERGY_FIXED_THRESHOLD
  return {
    high,
    text: high ? '高ER' : '低ER',
    value: er.toFixed(3),
    title: [
      `ER23 ${(er * 100).toFixed(2)}%`,
      `固定线 ${ENERGY_FIXED_THRESHOLD.toFixed(6)}`,
      props.snapshot?.as_of ? `行情截至 ${props.snapshot.as_of}` : '',
    ].filter(Boolean).join(' · '),
  }
})
const peerInfo = computed(() => {
  const s = props.snapshot
  const peer = props.symbol ? s?.peers_pct?.[props.symbol] : undefined
  if (typeof peer !== 'number' || !Number.isFinite(peer) || !props.direction) return null
  const dirText = props.direction === 'up' ? '做多' : '做空'
  const title = [
    `其余七品种累计 ${peer > 0 ? '+' : ''}${peer.toFixed(3)}%`,
    `方向 ${dirText}`,
    s?.as_of ? `行情截至 ${s.as_of}` : '',
  ].filter(Boolean).join(' · ')
  if (peer === 0) return { aligned: null, text: '持平', title }
  const aligned = (peer > 0) === (props.direction === 'up')
  return {
    aligned,
    text: `${peer > 0 ? '↑' : '↓'}${aligned ? '顺板块' : '逆板块'}`,
    title,
  }
})
const context = computed(() => {
  const s = props.snapshot
  if (s?.efficiency == null) return ''
  const level = s.efficiency >= ENERGY_FIXED_THRESHOLD ? '高效' : '低效'
  const peer = props.symbol && s.peers_pct?.[props.symbol]
  if (typeof peer !== 'number' || !props.direction) return level
  if (peer === 0) return level + ' · 持平'
  const aligned = (peer > 0) === (props.direction === 'up')
  return level + ' · ' + (peer > 0 ? '↑' : '↓') + (aligned ? '顺势' : '逆势')
})
const explanation = computed(() => {
  const s = props.snapshot
  if (!s) return '没有前向快照，历史信号不补算'
  const openings = s.openings.map(([ts, pct]) =>
    ts.slice(5, 16) + ' ' + (pct > 0 ? '+' : '') + pct.toFixed(3) + '%').join(' → ')
  return [
    s.reason,
    context.value && 'ER23 固定线 0.226527',
    props.symbol && s.peers_pct?.[props.symbol] != null
      ? '其余七品种累计 ' + s.peers_pct[props.symbol].toFixed(3) + '%'
      : props.symbol && s.efficiency != null ? '无对应板块方向，暂不判断顺逆' : '',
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
    <b v-if="context">{{ context }} · {{ direction === 'up' ? '做多' : '做空' }}</b>
    <div>{{ explanation }}</div>
    <div>{{ rule }}</div>
  </div>
  <span v-else-if="applicable && mode === 'legacy'" class="energy-label" :class="snapshot?.status"
    :title="explanation + '。' + rule">{{ label }}</span>
  <span v-else-if="applicable && mode === 'er' && erInfo" class="split-badge er-badge" :class="erInfo.high ? 'is-high-er' : 'is-low-er'"
    :title="erInfo.title">{{ erInfo.text }} {{ erInfo.value }}</span>
  <span v-else-if="applicable && mode === 'peer' && peerInfo" class="split-badge peer-badge"
    :class="peerInfo.aligned === true ? 'is-aligned' : peerInfo.aligned === false ? 'is-counter' : 'is-flat'"
    :title="peerInfo.title">{{ peerInfo.text }}</span>
  <span v-else-if="mode === 'er' || mode === 'peer'" class="cell-muted">—</span>
  <span v-else-if="applicable" class="energy-label" :class="snapshot?.status"
    :title="explanation + '。' + rule">
    <span v-if="context" class="fixed">{{ context }}<template v-if="symbol"> · {{ snapshot?.efficiency?.toFixed(3) }}</template></span>
    <span v-if="!context || snapshot?.status === 'risk' || !symbol">{{ label }}</span>
  </span>
  <span v-else-if="!detailed">—</span>
</template>

<style scoped>
.fixed { display: block; font-variant-numeric: tabular-nums; }
.energy-detail { padding: 8px 0; line-height: 1.65; font-size: 12px; overflow-wrap: anywhere; }
.energy-detail strong { margin-right: 8px; }
.energy-label { display: inline-block; white-space: nowrap; font-size: 12px; opacity: .72; }
.energy-label.risk { opacity: 1; font-weight: 600; color: #ba5705; background: #ffedd5; border-radius: 4px; padding: 2px 5px; }
.energy-label.unavailable { text-decoration: underline dotted; text-underline-offset: 3px; }
.split-badge {
  display: inline-block;
  white-space: nowrap;
  font-size: 11px;
  font-weight: 600;
  line-height: 1.4;
  border-radius: 4px;
  padding: 2px 6px;
  font-variant-numeric: tabular-nums;
}
.is-high-er { color: #cf1322; background: #fee2e2; }
.is-low-er { color: #64748b; background: #f1f5f9; font-weight: 500; }
.is-aligned { color: #cf1322; background: #fee2e2; }
.is-counter { color: #64748b; background: #f1f5f9; font-weight: 500; }
.is-flat { color: #64748b; background: #f8fafc; font-weight: 500; }
.cell-muted { opacity: 0.45; font-size: 12px; }
</style>
