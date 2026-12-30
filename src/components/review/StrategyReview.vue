<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { NButton, NRadioButton, NRadioGroup } from 'naive-ui'
import { api } from '../../services/api'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import type { StrategyReviewPage, StrategyReviewQuery, StrategyReviewItem } from '../../types/review'
import { fmtNumber } from '../../utils/format'
import { reviewState } from '../../utils/reviewPresentation'
import { instanceStatus } from '../../utils/instanceTrace'
import ReviewInstanceBadge from './ReviewInstanceBadge.vue'

const instances = useReviewInstancesStore()
const strategy = ref<StrategyReviewQuery['strategy']>('n_pattern')
const mode = ref<StrategyReviewQuery['mode']>('independent')
const continuous = computed(() => mode.value === 'continuous')
const zone = computed(() => strategy.value === 'key_zone')
const symbol = ref('')
const direction = ref('')
const state = ref('')
const from = ref('')
const through = ref('')
const page = ref<StrategyReviewPage>()
const offset = ref(0)
const selected = ref<StrategyReviewItem>()
const loading = ref(false)
const error = ref('')
const trace = computed(() => {
  const s = selected.value?.summary
  if (!s || zone.value) return
  const d = instances.details[s.event_id]
  if (d?.symbol === s.symbol && d.warning_ts === s.warning_ts && d.direction === s.direction) return d
})
let applied: Omit<StrategyReviewQuery,'offset' | 'revision'> | undefined
let sequence = 0
let timer: number
function select(row: StrategyReviewItem) {
  selected.value = row
  if (!zone.value) void instances.loadDetail(row.summary)
}
async function load(start = 0, auto = false) {
  const id = ++sequence
  loading.value = true
  error.value = ''
  const revision = start ? page.value?.revision : undefined
  if (!auto) {
    selected.value = undefined
    page.value = undefined
  }
  try {
    if (!applied || (!auto && !start)) applied = {
      strategy: strategy.value, mode: mode.value,
      from: from.value || undefined, through: through.value || undefined,
      symbol: symbol.value.trim().toUpperCase() || undefined,
      direction: direction.value || undefined, state: state.value || undefined,
    }
    const data = await api.reviewStrategy({ ...applied, offset: start, revision })
    if (id !== sequence) return
    page.value = data
    offset.value = start
    if (!zone.value && data.items.length) void instances.loadBriefs(data.items.map(r => r.summary))
  } catch (e) {
    if (id === sequence) error.value = String(e)
  } finally {
    if (id === sequence) loading.value = false
  }
}
watch([strategy, mode], () => {
  if (!continuous.value && state.value === 'skipped') state.value = ''
  void load()
})
onMounted(() => {
  void load()
  timer = window.setInterval(() => {
    if (!document.hidden && !loading.value && !offset.value && !selected.value) void load(0, true)
  }, 60000)
})
onBeforeUnmount(() => { ++sequence; window.clearInterval(timer) })
</script>

<template>
  <section class="strategy">
    <div class="controls">
      <n-radio-group v-model:value="strategy" size="small">
        <n-radio-button value="n_pattern">N 字形</n-radio-button>
        <n-radio-button value="key_zone">关键区域</n-radio-button>
      </n-radio-group>
      <n-radio-group v-model:value="mode" size="small">
        <n-radio-button value="independent">独立信号复盘</n-radio-button>
        <n-radio-button value="continuous">连续策略复盘</n-radio-button>
      </n-radio-group>
      <span>{{ continuous ? '同品种单仓 · 筛选保留原交易路径' : '逐条模拟 · 信号间互不占仓' }}</span>
      <span class="push">上海时间 · 每页 50 条</span>
    </div>
    <form class="controls" @submit.prevent="load()">
      <label>信号日期 <input v-model="from" type="date" aria-label="开始日期"></label>
      至 <input v-model="through" type="date" aria-label="结束日期">
      <input v-model="symbol" placeholder="全部品种" aria-label="品种代码" maxlength="32" size="10">
      <select v-model="direction" aria-label="方向"><option value="">全部方向</option><option value="up">做多</option><option value="down">做空</option></select>
      <select v-model="state" aria-label="状态">
        <option value="">全部状态</option><option value="closed">已平仓</option><option value="open">持仓中</option>
        <option value="pending">等待触发</option><option value="expired">已过期</option>
        <option v-if="continuous" value="skipped">占仓跳过</option>
        <option value="rollover">换月</option><option value="unfilled">超价未成交</option><option value="ambiguous">路径不明</option><option value="missing_data">缺少数据</option>
      </select>
      <n-button type="primary" size="small" attr-type="submit" :loading="loading">查询 / 刷新</n-button>
    </form>
    <div v-if="error" class="error">{{ error }}</div>
    <template v-if="page">
      <div class="stats">
        <span>信号 <b>{{ page.total }}</b></span><span>已平仓 <b>{{ page.closed }}</b></span>
        <span v-if="continuous">占仓跳过 <b>{{ page.skipped }}</b></span>
        <span>已平仓净 R 合计 <b>{{ fmtNumber(page.net_r) }}</b></span>
        <span class="push">{{ zone ? '1R 基准复盘 · 实际成交请查看交易账户' : '点击信号查看各账户成交' }}　·　修订 {{ page.revision }}</span>
      </div>
      <div v-if="!zone && instances.briefsError" class="error">{{ instances.briefsError }}</div>
      <div class="grid">
        <table>
          <thead><tr><th>信号时间</th><th>品种 / 方向</th><th>计划入场 / 止损</th><th>模拟入场</th><th>模拟出场</th><th>结果</th><th>净 R</th><th>实际成交对照</th></tr></thead>
          <tbody>
            <tr v-for="row in page.items" :key="row.key" :class="{ active: selected?.key === row.key }" tabindex="0" @click="select(row)" @keydown.enter="select(row)">
              <td>{{ row.summary.warning_ts }}<small>{{ zone ? row.summary.level : '#' + row.key }}</small></td>
              <td><strong>{{ row.summary.symbol }}</strong> {{ row.summary.direction === 'up' ? '多' : '空' }}</td>
              <td>{{ row.summary.plan.entry ?? '—' }} / {{ row.summary.plan.stop ?? '—' }}</td>
              <td>{{ row.summary.entry_price ?? '—' }}<small>{{ row.summary.entry_ts }}</small></td>
              <td>{{ row.summary.exit_price ?? '—' }}<small>{{ row.summary.exit_ts }}</small></td>
              <td>{{ row.blocked_by ? '占仓跳过' : reviewState(row.summary).text }}<small v-if="row.blocked_by">由 {{ row.blocked_by }} 占仓</small></td>
              <td>{{ fmtNumber(row.summary.net_r) }}</td>
              <td v-if="zone">未接入</td>
              <td v-else><ReviewInstanceBadge :briefs="instances.briefs[row.summary.event_id]" :available="instances.briefsAvailable" :loading="instances.briefsLoading" :max="3" @select="select(row)" /></td>
            </tr>
          </tbody>
        </table>
        <p v-if="!page.items.length">当前条件下暂无已发布信号</p>
      </div>
      <div v-if="selected" class="detail">
        <div class="controls"><strong>{{ selected.key }} · {{ selected.summary.symbol }}　实际成交对照</strong>
          <span>模拟入场 {{ selected.summary.entry_price ?? '—' }}　出场 {{ selected.summary.exit_price ?? '—' }}　净 R {{ fmtNumber(selected.summary.net_r) }}</span>
          <n-button size="tiny" class="push" @click="selected = undefined">收起</n-button>
        </div>
        <p v-if="zone">此处为独立基准，未模拟 T1.8.1 结构保护及账户风控。</p>
        <p v-else-if="instances.detailLoading[selected.summary.event_id]">读取账户记录中…</p>
        <p v-else-if="!trace?.available">{{ instances.detailError || '实例对照不可用或信号已更新' }}</p>
        <p v-else-if="!trace.instances.length">暂无账户轨迹</p>
        <table v-else>
          <thead><tr><th>实例 / 策略</th><th>状态</th><th>实际入场</th><th>实际出场</th><th>手数</th><th>实际 R</th><th>盈亏金额</th><th>原因</th></tr></thead>
          <tbody><tr v-for="t in trace.instances" :key="t.instance_id">
            <td>{{ t.instance_name }}<small>{{ t.strategy_id }}</small></td><td>{{ instanceStatus(t.status).label }}</td>
            <template v-if="t.reason_source === 'trade' || t.reason_source === 'position'">
              <td>{{ t.entry_price ?? '—' }}<small>{{ t.opened_at }}</small></td><td>{{ t.exit_price ?? '—' }}<small>{{ t.closed_at }}</small></td>
              <td>{{ t.volume ?? '—' }}</td><td>{{ fmtNumber(t.r_multiple) }}</td><td>{{ fmtNumber(t.pnl_amount) }}</td>
            </template>
            <td v-else colspan="5">无成交凭据</td><td>{{ t.reason_text }}</td>
          </tr></tbody>
        </table>
      </div>
      <div class="controls footer">
        <span>{{ page.total ? offset + 1 : 0 }} – {{ offset + page.items.length }} / {{ page.total }}</span>
        <n-button size="small" :disabled="!offset" @click="load(offset - 50)">上一页</n-button>
        <n-button size="small" :disabled="offset + 50 >= page.total" @click="load(offset + 50)">下一页</n-button>
      </div>
    </template>
    <p v-else-if="loading">正在读取已发布复盘…</p>
  </section>
</template>

<style scoped>
.strategy { display:flex; flex-direction:column; gap:10px; color:#475569; font-size:12px; font-variant-numeric:tabular-nums }
.controls,.stats { display:flex; align-items:center; flex-wrap:wrap; gap:8px }
.push { margin-left:auto }
input,select { border:1px solid #dbe2ea; background:white; color:#334155; border-radius:4px; height:28px; padding:0 7px; font:inherit }
.stats { background:#eff6ff; padding:9px 12px; border-radius:6px; gap:24px }
b { font-size:16px; margin-left:5px; color:#1e40af }
.grid,.detail { overflow:auto; background:white; border:1px solid #e2e8f0; border-radius:6px }
.grid { flex:1; min-height:150px }
.detail { padding:8px; max-height:32%; flex-shrink:0 }
table { width:100%; border-collapse:collapse; text-align:left; white-space:nowrap }
th,td { padding:8px 10px; border-bottom:1px solid #eef2f7 }
th { color:#64748b; font-weight:500; background:#f8fafc; position:sticky; top:0; z-index:1 }
.grid tbody tr { cursor:pointer }
.grid tbody tr:hover,.active { background:#eff6ff }
small { display:block; color:#64748b; font-size:11px }
strong { color:#0f172a }
.footer { justify-content:flex-end }
.error { color:#b91c1c }
p { text-align:center; padding:12px }
</style>
