<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { NButton, NIcon, NSpin } from 'naive-ui'
import { Refresh } from '@vicons/tabler'
import type { ReviewInstanceTrace, ReviewSignalInstances } from '../../types/review'
import {
  instanceReasonLabel,
  instanceReasonShort,
  instanceShortLabel,
  instanceStatus,
} from '../../utils/instanceTrace'
import { fmtAmount, fmtNumber, fmtR } from '../../utils/format'
import ReviewInstanceTimeline from './ReviewInstanceTimeline.vue'

const props = defineProps<{
  trace: ReviewSignalInstances | null
  loading: boolean
  error: string
  focusInstance?: string
}>()
const emit = defineEmits<{ (event: 'refresh'): void }>()

const selectedId = ref('')

const instances = computed(() => props.trace?.instances ?? [])
const selected = computed<ReviewInstanceTrace | null>(
  () => instances.value.find((item) => item.instance_id === selectedId.value) ?? instances.value[0] ?? null,
)
const counts = computed(() => {
  const result = { opened: 0, holding: 0, conditional: 0, blocked: 0, idle: 0 }
  for (const item of instances.value) {
    const group = instanceStatus(item.status).group
    if (group === 'traded') {
      if (item.status === 'holding') result.holding += 1
      else result.opened += 1
    } else if (group === 'pending') result.conditional += 1
    else if (group === 'blocked') result.blocked += 1
    else result.idle += 1
  }
  return result
})

watch(
  [instances, () => props.focusInstance],
  ([list, focus]) => {
    if (!list.length) {
      selectedId.value = ''
      return
    }
    if (focus && list.some((item) => item.instance_id === focus)) {
      selectedId.value = focus
      return
    }
    if (list.some((item) => item.instance_id === selectedId.value)) return
    const preferred = list.find((item) => item.status === 'holding' || item.status === 'opened') ?? list[0]
    selectedId.value = preferred.instance_id
  },
  { immediate: true },
)

const reasonText = computed(() => {
  const item = selected.value
  if (!item) return '—'
  if (!item.reason_code || item.reason_code === 'opened' || item.reason_code === 'holding') return ''
  return instanceReasonLabel(item.reason_code, item.reason_text)
})
const inferred = computed(() => selected.value?.reason_source === 'inferred')

const EVIDENCE_LABELS: Record<string, string> = {
  condition_state: '条件状态',
  condition_note: '条件单备注',
  condition_created_at: '条件创建',
  bars_waited: '等待K线',
  decision_reason: '决策原因',
  condition_count: '条件单数',
  trade_id: '成交编号',
  entry_price: '成交价',
  exit_reason: '出场原因',
  r_multiple: 'R 倍数',
  mfe_r: 'MFE',
  mae_r: 'MAE',
  bars_held: '持仓K线',
  volume: '手数',
  risk: '风险',
  score: '评分',
  instance_created_at: '实例创建',
  execution_not_before: '实盘接入',
  instance_paused: '实例暂停',
}
const evidenceRows = computed(() => {
  const evidence = selected.value?.evidence ?? {}
  return Object.entries(evidence)
    .filter(([, value]) => value != null && value !== '')
    .map(([key, value]) => {
      const text = typeof value === 'object' ? JSON.stringify(value) : String(value)
      return { key, label: EVIDENCE_LABELS[key] ?? key, value: text.length > 160 ? `${text.slice(0, 160)}…` : text }
    })
    .slice(0, 24)
})

function pick(id: string) {
  selectedId.value = id
}
function rowClass(item: ReviewInstanceTrace) {
  return item.instance_id === selected.value?.instance_id ? 'row active' : 'row'
}
</script>

<template>
  <div class="instance-panel">
    <div class="panel-head">
      <div class="head-left">
        <span class="title">策略实例</span>
        <span v-if="trace" class="sub rv-num">{{ instances.length }} 个实例 · {{ counts.opened + counts.holding }} 个有交易</span>
      </div>
      <n-button size="tiny" quaternary :loading="loading" @click="emit('refresh')">
        <template #icon><n-icon :component="Refresh" /></template>
        刷新
      </n-button>
    </div>

    <div v-if="!trace && loading" class="loading-block">
      <n-spin size="small" />
      <span>首次读取实例状态，构建索引约需 1–2 秒…</span>
    </div>

    <div v-else-if="error" class="error-block">
      <span>{{ error }}</span>
      <n-button size="tiny" secondary @click="emit('refresh')">重试</n-button>
    </div>

    <div v-else-if="trace && !trace.available" class="empty-block">
      服务端未启用策略实例，无法对照实盘结果。复盘模拟结果仍可在「生命周期」页签查看。
    </div>

    <template v-else-if="trace">
      <div class="panel-note">实例结果为账户实际成交，与「生命周期」的固定一手 1R 止盈回放分开统计。</div>
      <div class="status-strip">
        <span v-if="counts.opened" class="pill pill-opened">已开仓 {{ counts.opened }}</span>
        <span v-if="counts.holding" class="pill pill-holding">持仓中 {{ counts.holding }}</span>
        <span v-if="counts.conditional" class="pill pill-conditional">条件中 {{ counts.conditional }}</span>
        <span v-if="counts.blocked" class="pill pill-blocked">未通过/失效 {{ counts.blocked }}</span>
        <span v-if="counts.idle" class="pill pill-idle">未参与 {{ counts.idle }}</span>
        <span class="generated">更新于 {{ trace.generated_at || '—' }}</span>
      </div>

      <div class="chips">
        <button
          v-for="item in instances"
          :key="item.instance_id"
          type="button"
          class="chip"
          :class="{ active: item.instance_id === selected?.instance_id }"
          :style="{ borderColor: instanceStatus(item.status).color }"
          :title="`${item.instance_name} · ${instanceStatus(item.status).label}`"
          @click="pick(item.instance_id)"
        >
          <i class="chip-dot" :style="{ background: instanceStatus(item.status).color }" />
          <span class="chip-name">{{ instanceShortLabel(item) }}</span>
          <span v-if="item.r_multiple != null" class="chip-r rv-num">{{ fmtR(item.r_multiple) }}</span>
        </button>
      </div>

      <div v-if="selected" class="selected-card">
        <div class="sel-head">
          <span class="sel-name">{{ selected.instance_name }}</span>
          <span
            class="sel-status"
            :style="{ color: instanceStatus(selected.status).color, background: instanceStatus(selected.status).background }"
          >{{ instanceStatus(selected.status).label }}</span>
          <span v-if="inferred" class="inferred" title="实例侧没有该信号的记录，原因按创建时间、实盘接入时间、暂停状态或评分门槛推断">推断</span>
          <span class="sel-strategy">{{ selected.strategy_id }}<template v-if="selected.strategy_version"> · {{ selected.strategy_version }}</template></span>
        </div>

        <div v-if="reasonText" class="reason-line">
          <span class="reason-label">原因</span>
          <span class="reason-text">{{ reasonText }}</span>
        </div>

        <div class="kv-grid rv-num">
          <div class="kv"><span>手数</span><b>{{ selected.volume ?? '—' }}</b></div>
          <div class="kv"><span>成交价</span><b>{{ fmtNumber(selected.entry_price, 1) }}</b></div>
          <div class="kv"><span>平仓价</span><b>{{ fmtNumber(selected.exit_price, 1) }}</b></div>
          <div class="kv"><span>净R</span><b :class="selected.r_multiple == null ? '' : selected.r_multiple >= 0 ? 'rv-up' : 'rv-down'">{{ fmtR(selected.r_multiple) }}</b></div>
          <div class="kv"><span>净金额</span><b :class="selected.pnl_amount == null ? '' : selected.pnl_amount >= 0 ? 'rv-up' : 'rv-down'">{{ fmtAmount(selected.pnl_amount, 0) }}</b></div>
          <div class="kv"><span>持仓K</span><b>{{ selected.bars_held ?? '—' }}</b></div>
          <div class="kv"><span>MFE</span><b>{{ fmtR(selected.mfe_r) }}</b></div>
          <div class="kv"><span>MAE</span><b>{{ fmtR(selected.mae_r) }}</b></div>
          <div class="kv wide"><span>开仓</span><b>{{ selected.opened_at || '—' }}</b></div>
          <div class="kv wide"><span>平仓</span><b>{{ selected.closed_at || '—' }}</b></div>
          <div class="kv"><span>出场</span><b>{{ selected.exit_reason || '—' }}</b></div>
          <div class="kv"><span>条件单</span><b class="mono">{{ selected.condition_id || '—' }}</b></div>
        </div>

        <div class="section-title">全周期时间线</div>
        <ReviewInstanceTimeline :nodes="selected.timeline" />

        <details v-if="evidenceRows.length" class="evidence">
          <summary>原因证据（{{ evidenceRows.length }}）</summary>
          <div class="evidence-list">
            <div v-for="row in evidenceRows" :key="row.key" class="evidence-row">
              <span class="evidence-key">{{ row.label }}</span>
              <span class="evidence-value">{{ row.value }}</span>
            </div>
          </div>
        </details>
      </div>

      <div class="section-title">实例对照</div>
      <div class="compare-wrap">
        <table class="compare">
          <thead>
            <tr>
              <th>实例</th>
              <th>状态</th>
              <th>原因</th>
              <th class="right">净R</th>
              <th>开仓时间</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="item in instances" :key="item.instance_id" :class="rowClass(item)" @click="pick(item.instance_id)">
              <td>
                <span class="compare-name">{{ item.instance_name }}</span>
                <span class="compare-short">{{ instanceShortLabel(item) }}</span>
              </td>
              <td>
                <span class="dot" :style="{ background: instanceStatus(item.status).color }" />
                {{ instanceStatus(item.status).label }}
                <span v-if="item.reason_source === 'inferred'" class="inferred-mini">推断</span>
              </td>
              <td :title="item.reason_code ? instanceReasonLabel(item.reason_code, item.reason_text) : '—'">{{ item.reason_code ? instanceReasonShort(item.reason_code, item.reason_text) : '—' }}</td>
              <td class="right rv-num" :class="item.r_multiple == null ? '' : item.r_multiple >= 0 ? 'rv-up' : 'rv-down'">{{ fmtR(item.r_multiple) }}</td>
              <td class="rv-num time">{{ item.opened_at || '—' }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
  </div>
</template>

<style scoped>
.instance-panel {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.panel-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.title {
  font-size: 13px;
  font-weight: 600;
}
.sub {
  font-size: 10px;
  color: var(--rv-text-3);
}
.loading-block,
.error-block,
.empty-block {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 14px;
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius-sm);
  background: #fbfcfe;
  font-size: 11px;
  color: var(--rv-text-2);
  line-height: 1.6;
}
.error-block {
  border-color: #f3c2c2;
  background: #fff5f5;
  color: #b42318;
  justify-content: space-between;
}
.panel-note {
  font-size: 10px;
  color: var(--rv-text-3);
  line-height: 1.5;
}
.status-strip {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.pill {
  height: 20px;
  padding: 0 8px;
  border-radius: 999px;
  font-size: 10px;
  line-height: 20px;
  font-weight: 500;
}
.pill-opened { color: #0f5ecf; background: #eaf3ff; }
.pill-holding { color: #b45309; background: #fff7e6; }
.pill-conditional { color: #6d28d9; background: #f3efff; }
.pill-blocked { color: #b42318; background: #fff1f0; }
.pill-idle { color: #667085; background: #f2f4f7; }
.generated {
  margin-left: auto;
  font-size: 10px;
  color: var(--rv-text-3);
}
.chips {
  display: flex;
  gap: 6px;
  overflow-x: auto;
  padding-bottom: 2px;
}
.chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 9px;
  border: 1px solid var(--rv-border-strong);
  border-radius: 7px;
  background: #fff;
  cursor: pointer;
  white-space: nowrap;
  flex: none;
}
.chip.active {
  background: #f5f9ff;
  box-shadow: 0 0 0 2px #dbeafe inset;
}
.chip-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
}
.chip-name {
  font-size: 11px;
  color: var(--rv-text);
  font-weight: 500;
}
.chip-r {
  font-size: 10px;
  color: var(--rv-text-2);
}
.selected-card {
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius-sm);
  background: #fbfcfe;
  padding: 10px 12px;
}
.sel-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.sel-name {
  font-size: 12px;
  font-weight: 600;
}
.sel-status {
  height: 18px;
  line-height: 18px;
  padding: 0 7px;
  border-radius: 5px;
  font-size: 10px;
  font-weight: 500;
}
.inferred {
  display: inline-flex;
  align-items: center;
  height: 18px;
  padding: 0 6px;
  border-radius: 4px;
  border: 1px dashed #d0a23a;
  background: #fffaf0;
  color: #b45309;
  font-size: 10px;
  cursor: help;
}
.sel-strategy {
  margin-left: auto;
  font-size: 10px;
  color: var(--rv-text-3);
}
.reason-line {
  display: flex;
  gap: 6px;
  align-items: baseline;
  margin-top: 6px;
  font-size: 11px;
  line-height: 1.6;
}
.reason-label {
  color: var(--rv-text-3);
  flex: none;
}
.reason-text {
  color: var(--rv-text);
}
.kv-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 6px 10px;
  margin: 9px 0 4px;
}
.kv {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}
.kv span {
  font-size: 10px;
  color: var(--rv-text-3);
}
.kv b {
  font-size: 11px;
  font-weight: 600;
  color: var(--rv-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.kv.wide {
  grid-column: span 2;
}
.mono {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 10px !important;
  font-weight: 500 !important;
}
.section-title {
  margin: 12px 0 6px;
  font-size: 11px;
  font-weight: 600;
  color: var(--rv-text-2);
}
.evidence {
  margin-top: 8px;
  border-top: 1px dashed var(--rv-border);
  padding-top: 6px;
}
.evidence summary {
  font-size: 11px;
  color: var(--rv-text-2);
  cursor: pointer;
}
.evidence-list {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 3px 12px;
  margin-top: 6px;
}
.evidence-row {
  display: flex;
  gap: 6px;
  font-size: 10px;
  line-height: 1.5;
  min-width: 0;
}
.evidence-key {
  color: var(--rv-text-3);
  flex: none;
}
.evidence-value {
  color: var(--rv-text);
  word-break: break-all;
}
.compare-wrap {
  overflow-x: auto;
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius-sm);
}
.compare {
  width: 100%;
  border-collapse: collapse;
  font-size: 11px;
}
.compare th {
  background: #f8fafd;
  color: var(--rv-text-3);
  font-weight: 500;
  text-align: left;
  padding: 6px 8px;
  white-space: nowrap;
  border-bottom: 1px solid var(--rv-border);
}
.compare td {
  padding: 6px 8px;
  border-bottom: 1px solid #f1f4f9;
  color: var(--rv-text-2);
  white-space: nowrap;
}
.compare tr:last-child td {
  border-bottom: 0;
}
.compare .row {
  cursor: pointer;
}
.compare .row:hover td,
.compare .row.active td {
  background: #f5f9ff;
}
.compare .right {
  text-align: right;
}
.compare-name {
  color: var(--rv-text);
  font-weight: 500;
}
.compare-short {
  margin-left: 5px;
  font-size: 9px;
  color: var(--rv-text-3);
}
.compare .dot {
  display: inline-block;
  width: 5px;
  height: 5px;
  border-radius: 50%;
  margin-right: 4px;
  vertical-align: middle;
}
.inferred-mini {
  margin-left: 3px;
  font-size: 9px;
  color: #b45309;
}
.time {
  color: var(--rv-text-3);
}
</style>
