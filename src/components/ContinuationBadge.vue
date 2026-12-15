<script setup lang="ts">
import { computed } from 'vue'
import { groupLabels, windowLabel, type Continuation } from '../utils/continuation'
import { instanceReasonLabel } from '../utils/instanceTrace'

const props = defineProps<{ snapshot?: Continuation | null; progress?: boolean; detailed?: boolean }>()
const c = computed(() => props.snapshot)
const f = computed(() => c.value?.follow)
const trade = computed(() => f.value?.trade)
const num = (v?: number | null, scale = 1) => v == null ? '—' : (v * scale).toFixed(2)
const metrics = computed(() => {
  const s = c.value
  if (!s) return []
  return [
    ['距 S1', num(s.space) + ' ATR'], ['A 段', num(s.a_atr) + ' ATR'], ['速度', num(s.speed) + ' ATR/根'],
    ['回撤', num(s.retracement, 100) + '%'], ['B 段', s.b_bars + ' 根'], ['B 幅度', num(s.b_atr) + ' ATR'],
    ['路径效率', num(s.efficiency, 100) + '%'], ['B/A 均量', num(s.volume_ratio)], ['B/A 平均振幅', num(s.volatility_ratio)],
  ]
})
const title = computed(() => [
  '延续观察 V1 · 不参与交易决策', c.value?.reason,
  ...metrics.value.map(([k,v]) => k + ' ' + v), f.value?.missing,
].filter(Boolean).join(' · '))
const status: Record<string, string> = {
  filled: '已成交', unfilled: '未成交', accepted: '通过', conditional: '条件单',
  rejected: '已拒绝', not_routed: '未参与（评分门槛）', paused: '实例暂停', unrecorded: '无决策记录',
}
const strategy: Record<string, string> = { n_pattern: '原策略', n_p3_v1: 'P3', n_p4_v1: 'P4' }
const timing = { holding: '持仓时', after_exit: '退出后', unknown: '先后未知' }
</script>

<template>
  <span v-if="!c" class="muted" title="没有前向快照，历史预警不回填">—</span>
  <span v-else-if="!detailed" :title="title" class="shape" :class="c.group">
    {{ groupLabels[c.group] }}
    <small v-if="progress">{{ windowLabel(f) }}</small>
  </span>
  <details v-else class="detail">
    <summary>
      <b :class="c.group">{{ groupLabels[c.group] }}</b> · 延续观察 V1 · {{ windowLabel(f) }}
    </summary>
    <p>预警记录 {{ c.observed_at }} · 仅观察 · ATR14 {{ num(c.atr14) }}</p>
    <p v-if="c.reason">{{ c.reason }}</p>
    <div class="metrics">
      <span v-for="[k, v] in metrics" :key="k">{{ k }} <strong>{{ v }}</strong></span>
    </div>
    <p>计划入场 {{ c.entry }} · 止损 {{ c.stop }} · S1 {{ c.s1 }}</p>
    <p v-for="(d, id) in f?.decisions" :key="id" :title="id + ' · ' + d.revision">
      <b>{{ strategy[d.strategy] || id }} {{ d.version && 'V' + d.version }}</b>
      · {{ status[d.status] ?? d.status }}
      <template v-if="d.net_rr != null"> · 计划净盈亏比 {{ num(d.net_rr) }}</template>
      <template v-if="d.failures.length"> · {{ d.failures.map(k => instanceReasonLabel(k) || k).join('、') }}</template>
      <template v-if="d.fill_reason"> · 入场 {{ instanceReasonLabel(d.fill_reason) || d.fill_reason }}</template>
    </p>
    <template v-if="trade">
      <h4>原策略实际成交 · {{ trade.contract }} · {{ trade.volume }} 手</h4>
      <p>{{ trade.open_ts }} · 成交 {{ trade.fill }} · 初始止损 {{ trade.stop }} {{ trade.at_s1 ? '· 成交已到 S1' : '' }}</p>
      <p>最大浮盈 {{ num(trade.mfe_r) }}R · 最大浮亏 {{ num(trade.mae_r) }}R · 最有利价 {{ num(trade.peak) }}</p>
      <p v-for="(exit, i) in trade.exits" :key="i">{{ exit }}</p>
      <p v-if="trade.exit_ts">
        净额 {{ num(trade.net) }} 元 · {{ num(trade.net_r) }}R ·
        {{ trade.fee_source === 'confirmed' ? '已核费' : trade.fee_source.startsWith('estimate:') ? '估算手续费' : '待核费' }}
        {{ num(trade.fees) }} 元
      </p>
      <p v-if="!trade.included">执行异常或非策略操作，统计已排除</p>
      <h4>成交后 8 根收盘 · 超出 S1 至少 1 ATR</h4>
      <p v-if="f?.missing">{{ f.missing }} · 不计入达标率</p>
      <p v-if="f?.window === 'complete'">
        {{ windowLabel(f) }} {{ f.hit_timing ? '· ' + timing[f.hit_timing] : '' }}
        · 最大 {{ num(f.max_extension) }} ATR · 第八根 {{ num(f.eighth) }} ATR
      </p>
      <div class="closes">
        <span v-for="bar in f?.closes" :key="bar.ts" :class="{ hit: bar.extension >= 1 }">
          {{ bar.ts.slice(5, 16) }} · {{ bar.close }} · {{ num(bar.extension) }} ATR
        </span>
      </div>
    </template>
  </details>
</template>

<style scoped>
.shape { display: inline-block; white-space: nowrap; font-size: 12px; }
.shape small { display: block; font-size: 11px; opacity: .8; }
.muted, .unavailable { opacity: .65; }
.candidate { color: var(--n-primary-color, #7c64cc); font-weight: 600; }
.detail { font-size: 12px; line-height: 1.65; padding: 8px 0; font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
summary { cursor: pointer; }
p, h4 { margin: 6px 0; }
h4 { margin-top: 12px; font-size: 13px; }
.metrics, .closes { display: grid; gap: 4px 12px; grid-template-columns: repeat(auto-fit, minmax(140px,1fr)); }
.closes { grid-template-columns: repeat(auto-fit, minmax(218px,1fr)); }
.hit { font-weight: 600; text-decoration: underline; }
</style>
