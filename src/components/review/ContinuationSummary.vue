<script setup lang="ts">
import { computed } from 'vue'
import { groupLabels, type ContinuationStats } from '../../utils/continuation'
const props = defineProps<{ rows: ContinuationStats[] }>()
const totals = computed(() => props.rows.filter(r => r.environment === 'all'))
const count = computed(() => totals.value.reduce((sum, r) => sum + r.warnings, 0))
const candidate = computed(() => totals.value.find(r => r.group === 'candidate'))
const control = computed(() => totals.value.find(r => r.group === 'control'))
const lead = computed(() => {
  const a = candidate.value, b = control.value
  if (!a?.complete || !b?.complete) return ''
  const diff = a.hits / a.complete - b.hits / b.complete
  return '候选减对照 ' + (diff > 0 ? '+' : '') + (diff * 100).toFixed(1) + ' 个百分点'
})
const rate = (n: number, total: number) => total ? n + '/' + total + ' (' + (n * 100 / total).toFixed(1) + '%)' : '—'
const fmt = (n: number | null) => n == null ? '—' : n.toFixed(2)
const environments: Record<string,string> = { all: '全部', risk: '反转震荡', normal: '未触发', unavailable: '能化数据不足' }
</script>

<template>
  <details class="study">
    <summary>
      <b>延续观察 V1</b> · 已记录 {{ count }} 个预警 · 候选 {{ candidate?.warnings || 0 }} 个
      · 8 根内达标 {{ rate(candidate?.hits || 0, candidate?.complete || 0) }} {{ lead }}
    </summary>
    <p>当前筛选的全部页 · 原策略实际成交 · 8 根内任一收盘超出 S1 至少 1 ATR 算达标。未满、缺失和异常单不计入达标率。</p>
    <div class="scroll">
      <table>
        <thead><tr>
          <th>形态</th><th>环境</th><th>预警</th><th>成交</th><th>待满</th><th>缺失</th><th>排除</th>
          <th>8 根内达标</th><th>成交未到 S1 时达标</th><th>第 8 根达标</th>
          <th>已结算</th><th>估费</th><th>平均净 R</th><th>中位净 R</th><th>净额（元）</th><th>去前三（元）</th>
        </tr></thead>
        <tbody>
          <tr v-for="r in rows" :key="r.group + r.environment">
            <th>{{ groupLabels[r.group] }}</th><td>{{ environments[r.environment] || r.environment }}</td>
            <td>{{ r.warnings }}</td><td>{{ r.fills }}</td><td>{{ r.waiting }}</td><td>{{ r.missing }}</td><td>{{ r.excluded }}</td>
            <td>{{ rate(r.hits, r.complete) }}</td><td>{{ rate(r.before_s1_hits, r.before_s1) }}</td><td>{{ rate(r.sustained, r.complete) }}</td>
            <td>{{ r.settled }}</td><td>{{ r.estimated }}</td><td>{{ fmt(r.mean_r) }}</td><td>{{ fmt(r.median_r) }}</td>
            <td>{{ fmt(r.net) }}</td><td>{{ fmt(r.without_top3) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <p>环境分行仅含有对应快照的能化信号。净额按实际手数，含估费记录，与固定一手回放分开。</p>
  </details>
</template>
<style scoped>
.study { min-width: 0; font-size: 12px; padding: 5px 0; flex: none; }
summary { cursor: pointer; }
.scroll { overflow: auto; max-height: 200px; }
p { margin: 5px 0; opacity: .8; }
table { border-collapse: collapse; font-variant-numeric: tabular-nums; white-space: nowrap; }
th, td { padding: 4px 8px; text-align: right; border-bottom: 1px solid color-mix(in srgb,currentColor 10%,transparent); }
th:first-child { text-align: left; }
</style>
