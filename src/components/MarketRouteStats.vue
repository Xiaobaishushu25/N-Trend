<script setup lang="ts">
import { computed, ref } from 'vue'
import type { MarketRouteStatistics } from '../types'

const props = defineProps<{ stats: MarketRouteStatistics }>()
const days = ref(30)
const rows = computed(() => props.stats.windows[String(days.value)] ?? [])
const label = (id: string) => id === 'tianqin' ? '天勤' : id.replace(/^ctp:/, 'CTP ')
function elapsed(ms: number | null) {
  if (ms == null) return '—'
  return ms >= 1000 ? (ms / 1000).toFixed(2) + ' s' : ms.toLocaleString('zh-CN', { maximumFractionDigits: 1 }) + ' ms'
}
</script>

<template>
  <details class="source-stats">
    <summary>行情源长期统计 <span v-if="stats.storage_error" class="err">存储异常，历史可能不完整</span></summary>
    <div class="filters">
      <span>{{ stats.since ? '最早记录 ' + stats.since : '等待首个样本' }}</span>
      <select v-model.number="days" aria-label="统计周期">
        <option v-for="n in [1, 7, 30, 90, 365]" :key="n" :value="n">{{ n === 1 ? '今天' : '近 ' + n + ' 天' }}</option>
      </select>
    </div>
    <template v-if="rows.length">
      <div class="scroll">
        <table>
          <caption>行情延迟与断流</caption>
          <thead><tr><th>行情源</th><th>样本</th><th>平均</th><th>最大</th><th>≥1 秒</th><th>断流</th></tr></thead>
          <tbody>
            <tr v-for="r in rows" :key="r.source">
              <th>{{ label(r.source) }}</th><td>{{ r.latency.count.toLocaleString() }}</td>
              <td>{{ elapsed(r.latency.avg_ms) }}</td><td>{{ elapsed(r.latency.max_ms) }}</td>
              <td>{{ r.latency.over_1s }}</td><td>{{ r.outages }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <p>CTP 采样交易所到桥接的延迟，天勤统计交易所到服务接收的延迟。仅统计有时间戳的有效推进，断流按连续事件计次。</p>
      <div class="scroll">
        <table>
          <caption>切入目标源</caption>
          <thead><tr><th>目标</th><th>成功</th><th>平均</th><th>最大</th><th>预检失败</th><th>提交失败</th><th>其中超时</th></tr></thead>
          <tbody>
            <tr v-for="r in rows" :key="r.source">
              <th>{{ label(r.source) }}</th><td>{{ r.switched.count }}</td>
              <td>{{ elapsed(r.switched.avg_ms) }}</td><td>{{ elapsed(r.switched.max_ms) }}</td>
              <td>{{ r.probe_failed }}</td><td>{{ r.failed }}</td><td>{{ r.timeouts }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <p>耗时只计成功切入，自动切换含预检，手动切换从排队开始。按服务器自然日汇总。</p>
    </template>
    <p v-else>所选时段没有统计记录。</p>
  </details>
</template>

<style scoped>
.source-stats { min-width: 0; padding: 6px 10px; border: 1px solid #dbe3ec; border-radius: 6px; background: #fff; color: #334155; font-size: 12px; }
summary { cursor: pointer; font-weight: 600; }
.err { color: #b91c1c; margin-left: 6px; }
.filters { display: flex; justify-content: space-between; align-items: center; margin-top: 8px; color: #64748b; }
select { padding: 2px 6px; border: 1px solid #cbd5e1; border-radius: 4px; background: white; color: #334155; }
.scroll { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; font-variant-numeric: tabular-nums; white-space: nowrap; font-size: 11.5px; }
caption { text-align: left; font-weight: 600; padding: 6px 0; }
th, td { text-align: right; padding: 4px; border-bottom: 1px solid #e2e8f0; }
th:first-child { text-align: left; }
thead { background: #f1f5f9; color: #475569; }
p { margin: 5px 0 2px; line-height: 1.5; font-size: 11px; color: #64748b; }
</style>
