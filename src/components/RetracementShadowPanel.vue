<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { NButton, NSwitch, NTag } from 'naive-ui'
import { api } from '../services/api'

interface Totals {
  positions: number
  completed: number
  known_fees: number
  gross_wins: number
  gross_losses: number
  net_wins: number
  net_losses: number
  gross_yuan: number
  settled_net_yuan: number | null
}

type Environment = 'real' | 'simnow' | 'paper'

interface Group {
  instance_id: string
  instance_name: string
  environment: Environment
  strategy_id: string
  code_version: string | null
  retained: Totals
  blocked: Totals
}

interface Execution {
  instance_id: string
  instance_name: string
  environment: Environment
  condition_id: string
  strategy_id: string
  code_version: string | null
  instrument: string
  closed_at: string | null
  closed_lots: number
  remaining_lots: number
  gross_yuan: number
  commission_cents: number | null
  net_yuan: number | null
  exit_reasons: string[]
}

interface Summary {
  threshold: number
  started_at: number
  days: number
  warnings: number
  blocked_warnings: number
  executed_warnings: number
  blocked_executed_warnings: number
  groups: Group[]
  recent: {
    signal_key: string
    symbol: string
    direction: 'up' | 'down'
    warning_ts: string
    retracement: number
    passes: boolean
    executions: Execution[]
  }[]
}

const environments = { real: '实盘', simnow: 'SimNow', paper: '模拟盘' }
const strategyNames: Record<string, string> = { n_pattern: '原型', n_p2: 'P2', n_p3_v1: 'P3', n_p4_v1: 'P4' }
const summary = ref<Summary>()
const loading = ref(false)
const error = ref('')
const blockedOnly = ref(false)

const groups = computed(() => (summary.value?.groups ?? []).flatMap(group => [
  { group, passes: true, totals: group.retained },
  { group, passes: false, totals: group.blocked },
].filter(row => row.totals.positions > 0)))
const signals = computed(() => (summary.value?.recent ?? []).filter(signal => !blockedOnly.value || !signal.passes))

const number = new Intl.NumberFormat('zh-CN', { minimumFractionDigits: 2, maximumFractionDigits: 2 })
const clock = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short', timeZone: 'Asia/Shanghai' })
const money = (value: number | null) => value == null ? '—' : number.format(value)
const strategy = (row: Group | Execution) => [
  strategyNames[row.strategy_id] ?? row.strategy_id,
  row.code_version && `V${row.code_version}`,
].filter(Boolean).join(' ')

async function refresh() {
  loading.value = true
  error.value = ''
  try {
    summary.value = await api.traderInstanceRequest<Summary>('retracement_shadow')
  } catch (err) {
    error.value = typeof err === 'string' ? err : (err as Error)?.message ?? '请求失败'
  } finally {
    loading.value = false
  }
}

onMounted(refresh)
</script>

<template>
  <section class="shadow-panel" aria-labelledby="retracement-shadow-heading">
    <header class="panel-header">
      <div>
        <h3 id="retracement-shadow-heading">{{ summary?.threshold ?? 0.65 }} 回撤影子对比</h3>
        <p>共同预警一条，按原型、P2、P3 实际成交统计。门槛仅用于观察。</p>
      </div>
      <n-button size="small" :loading="loading" @click="refresh">刷新</n-button>
    </header>
    <p v-if="error" class="error" role="alert">读取失败 · {{ error }}</p>
    <p v-if="loading && !summary" role="status">正在读取影子对比…</p>
    <template v-if="summary">
      <dl class="metrics">
        <div><dt>共同预警</dt><dd>{{ summary.warnings }}</dd></div>
        <div><dt>拟拦预警</dt><dd>{{ summary.blocked_warnings }}</dd></div>
        <div><dt>有成交的预警</dt><dd>{{ summary.executed_warnings }}</dd></div>
        <div><dt>有成交且拟拦的预警</dt><dd>{{ summary.blocked_executed_warnings }}</dd></div>
      </dl>
      <p class="muted">自 {{ clock.format(summary.started_at * 1000) }} 起采集，显示最近 {{ summary.days }} 天生成的预警。</p>
      <p v-if="!groups.length" class="muted">暂无可关联的成交。</p>
      <template v-else>
        <h4>按账户与策略汇总</h4>
        <div class="table-wrap">
          <table>
            <thead>
              <tr>
                <th>账户 / 策略</th><th>影子判定</th><th>已平 / 成交</th>
                <th>毛盈利 / 毛亏损</th><th>毛盈亏（元）</th>
                <th>已确认手续费</th><th>净盈利 / 净亏损</th><th>已结算净盈亏（元）</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="{ group, passes, totals } in groups"
                :key="JSON.stringify([group.instance_id, group.strategy_id, group.code_version, passes])">
                <th scope="row">{{ group.instance_name }} · {{ environments[group.environment] }} · {{ strategy(group) }}</th>
                <td><n-tag size="small" :type="passes ? 'success' : 'warning'">{{ passes ? '保留' : '拟拦' }}</n-tag></td>
                <td>{{ totals.completed }} / {{ totals.positions }}</td>
                <td>{{ totals.gross_wins }} / {{ totals.gross_losses }}</td>
                <td>{{ totals.completed ? money(totals.gross_yuan) : '—' }}</td>
                <td>{{ totals.known_fees }} / {{ totals.completed }}</td>
                <td>{{ totals.known_fees ? `${totals.net_wins} / ${totals.net_losses}` : '—' }}</td>
                <td>{{ money(totals.settled_net_yuan) }}</td>
              </tr>
            </tbody>
          </table>
        </div>
        <div class="detail-header">
          <h4>最近有成交的预警（最多 30 条）</h4>
          <label><n-switch v-model:value="blockedOnly" size="small" /> 只看拟拦</label>
        </div>
        <p v-if="!signals.length" class="muted">当前列表无拟拦预警。</p>
        <details v-for="signal in signals" :key="signal.signal_key">
          <summary>
            {{ signal.warning_ts }} · {{ signal.symbol }} {{ signal.direction === 'up' ? '多' : '空' }}
            · 回撤 {{ signal.retracement.toFixed(4) }} · {{ signal.passes ? '保留' : '拟拦' }}
            · {{ signal.executions.length }} 笔成交
          </summary>
          <div class="table-wrap">
            <table>
              <thead>
                <tr><th>账户 / 策略</th><th>合约</th><th>已平 / 余仓（手）</th><th>最近退出</th>
                  <th>毛盈亏（元）</th><th>手续费（元）</th><th>净盈亏（元）</th></tr>
              </thead>
              <tbody>
                <tr v-for="row in signal.executions" :key="JSON.stringify([row.instance_id, row.condition_id])">
                  <th scope="row">{{ row.instance_name }} · {{ environments[row.environment] }} · {{ strategy(row) }}</th>
                  <td>{{ row.instrument }}</td>
                  <td>{{ row.closed_lots }} / {{ row.remaining_lots }}</td>
                  <td>{{ row.closed_at ?? '—' }} <span v-if="row.exit_reasons.length">{{ row.exit_reasons.join(' / ') }}</span></td>
                  <td>{{ row.closed_lots ? money(row.gross_yuan) : '—' }}</td>
                  <td>{{ row.commission_cents == null ? (row.closed_lots ? '未确认' : '—') : money(row.commission_cents / 100) }}</td>
                  <td>{{ money(row.net_yuan) }}</td>
                </tr>
              </tbody>
            </table>
          </div>
        </details>
      </template>
    </template>
  </section>
</template>

<style scoped>
.shadow-panel { background: #fff; border: 1px solid #e2e8f0; border-radius: 8px; padding: 16px; margin-bottom: 16px; color: #1e293b; }
.panel-header, .detail-header { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
h3, h4 { margin: 0; }
.panel-header p, .muted { color: #64748b; font-size: 13px; margin: 6px 0 12px; }
.error { color: #b91c1c; }
.metrics { display: flex; gap: 12px 32px; flex-wrap: wrap; margin: 12px 0; }
dt, .detail-header label { color: #475569; font-size: 13px; }
dd { margin: 2px 0 0; font-size: 20px; font-weight: 600; }
.table-wrap { overflow-x: auto; margin: 8px 0 12px; }
table { width: 100%; border-collapse: collapse; font-size: 13px; }
th, td { text-align: left; padding: 8px; white-space: nowrap; border-bottom: 1px solid #e2e8f0; }
thead { background: #f8fafc; }
tbody th { font-weight: 500; }
details { padding: 8px 0; border-bottom: 1px solid #e2e8f0; }
summary { cursor: pointer; font-size: 13px; }
</style>
