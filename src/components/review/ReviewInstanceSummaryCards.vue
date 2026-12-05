<script setup lang="ts">
import { computed } from 'vue'
import { NRadioButton, NRadioGroup, NSpin } from 'naive-ui'
import type { ReviewInstanceAggregate } from '../../types/review'
import { instanceReasonLabel, instanceShortLabel } from '../../utils/instanceTrace'
import { fmtCount, fmtPct, fmtR, pnlTone } from '../../utils/format'

const props = defineProps<{
  instances: ReviewInstanceAggregate[]
  totalSignals: number
  scope: 'page' | 'snapshot'
  loading: boolean
  available: boolean
  error: string
  generatedAt: string
  selected: string
}>()
const emit = defineEmits<{
  (event: 'select', instanceId: string): void
  (event: 'update:scope', scope: 'page' | 'snapshot'): void
}>()

const hasData = computed(() => props.available && props.instances.length > 0)

function segments(item: ReviewInstanceAggregate) {
  const total = Math.max(item.total, 1)
  return [
    { key: 'opened', label: '已开仓', count: item.opened, color: '#1677ff' },
    { key: 'holding', label: '持仓中', count: item.holding, color: '#d97706' },
    { key: 'conditional', label: '条件中', count: item.conditional, color: '#7c3aed' },
    { key: 'blocked', label: '未通过/失效', count: item.rejected + item.expired, color: '#e05b5b' },
    { key: 'idle', label: '未参与', count: item.not_routed + item.unknown, color: '#c3c9d4' },
  ]
    .filter((segment) => segment.count > 0)
    .map((segment) => ({ ...segment, width: `${(segment.count / total) * 100}%` }))
}

function topReasons(item: ReviewInstanceAggregate) {
  return Object.entries(item.reason_counts)
    .filter(([code, count]) => count > 0 && code !== 'opened' && code !== 'holding')
    .sort((a, b) => b[1] - a[1])
    .slice(0, 2)
    .map(([code, count]) => `${instanceReasonLabel(code)} ${count}`)
}

function tone(value: number | null | undefined) {
  return `rv-${pnlTone(value)}`
}
</script>

<template>
  <section class="summary">
    <div class="summary-head">
      <div class="head-left">
        <strong>实例表现</strong>
        <span class="sub rv-num">
          {{ scope === 'page' ? `当前页 ${fmtCount(totalSignals)} 个信号` : `快照全量 ${fmtCount(totalSignals)} 个信号` }}
        </span>
        <span v-if="generatedAt" class="weak rv-num">更新于 {{ generatedAt }}</span>
        <span v-if="loading" class="weak">更新中…</span>
      </div>
      <n-radio-group
        :value="scope"
        size="small"
        @update:value="(value: 'page' | 'snapshot') => emit('update:scope', value)"
      >
        <n-radio-button value="page">当前页</n-radio-button>
        <n-radio-button value="snapshot">全快照</n-radio-button>
      </n-radio-group>
    </div>

    <div v-if="loading && !hasData" class="summary-state">
      <n-spin size="small" />
      <span>正在构建实例索引，首次约需 1–2 秒…</span>
    </div>

    <div v-else-if="error" class="summary-state error">{{ error }}</div>

    <div v-else-if="!available" class="summary-state">
      服务端未启用策略实例，无法对照实盘结果。生命周期仍可在信号详情中查看。
    </div>

    <div v-else-if="!instances.length" class="summary-state">当前范围内没有可对照的策略实例。</div>

    <div v-else class="summary-grid" :class="{ loading }">
      <button
        v-for="item in instances"
        :key="item.instance_id"
        type="button"
        class="inst-card"
        :class="{ active: selected === item.instance_id }"
        @click="emit('select', selected === item.instance_id ? '' : item.instance_id)"
      >
        <div class="ic-head">
          <span class="ic-short">{{ instanceShortLabel(item) }}</span>
          <span class="ic-name">{{ item.instance_name }}</span>
          <span class="ic-strategy">{{ item.strategy_id }}</span>
        </div>

        <div class="ic-metrics">
          <div class="ic-metric">
            <b class="rv-num">{{ fmtPct(item.opened_rate) }}</b>
            <span>开仓率</span>
          </div>
          <div class="ic-metric">
            <b class="rv-num">{{ fmtPct(item.win_rate) }}</b>
            <span>胜率</span>
          </div>
          <div class="ic-metric">
            <b class="rv-num" :class="tone(item.avg_r)">{{ fmtR(item.avg_r) }}</b>
            <span>平均R</span>
          </div>
          <div class="ic-metric">
            <b class="rv-num" :class="tone(item.total_r)">{{ fmtR(item.total_r) }}</b>
            <span>累计R</span>
          </div>
        </div>

        <div class="ic-bar">
          <i
            v-for="segment in segments(item)"
            :key="segment.key"
            class="ic-seg"
            :style="{ width: segment.width, background: segment.color }"
            :title="`${segment.label} ${segment.count}`"
          ></i>
        </div>

        <div class="ic-legend rv-num">
          <span>开 {{ item.opened + item.holding }}</span>
          <span>条 {{ item.conditional }}</span>
          <span>拒/失 {{ item.rejected + item.expired }}</span>
          <span>未参与 {{ item.not_routed + item.unknown }}</span>
          <span class="ic-total">共 {{ item.total }}</span>
        </div>

        <div v-if="topReasons(item).length" class="ic-reason">
          主要未开仓原因：{{ topReasons(item).join(' · ') }}
        </div>
        <div v-else class="ic-reason muted">所有信号均已进入交易或条件阶段</div>
      </button>
    </div>
  </section>
</template>

<style scoped>
.summary {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.summary-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 12px;
}
.head-left strong {
  font-size: 13px;
  color: var(--rv-text);
}
.sub {
  color: var(--rv-text-2);
  font-weight: 600;
}
.weak {
  color: var(--rv-text-3);
  font-size: 10px;
}
.summary-state {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  min-height: 72px;
  border: 1px dashed var(--rv-border-strong);
  border-radius: var(--rv-radius-sm);
  color: var(--rv-text-3);
  font-size: 11px;
  background: #fbfcfe;
}
.summary-state.error {
  color: #b42318;
  border-color: #f3c2c2;
  background: #fff5f5;
}
.summary-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
  gap: 10px;
  transition: opacity 0.15s ease;
}
.summary-grid.loading {
  opacity: 0.55;
  pointer-events: none;
}
.inst-card {
  text-align: left;
  background: #fff;
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius);
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 7px;
  cursor: pointer;
  transition: border-color 0.15s ease, box-shadow 0.15s ease;
  font: inherit;
  color: inherit;
}
.inst-card:hover {
  border-color: #bcd6ff;
}
.inst-card.active {
  border-color: var(--rv-primary);
  box-shadow: 0 0 0 2px rgba(22, 119, 255, 0.12);
}
.ic-head {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}
.ic-short {
  flex: none;
  min-width: 22px;
  height: 20px;
  padding: 0 5px;
  border-radius: 5px;
  background: var(--rv-primary-weak);
  color: #0f5ecf;
  font-size: 11px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.ic-name {
  font-size: 12px;
  font-weight: 600;
  color: var(--rv-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ic-strategy {
  margin-left: auto;
  font-size: 9px;
  color: var(--rv-text-3);
  white-space: nowrap;
}
.ic-metrics {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  gap: 6px;
}
.ic-metric {
  display: flex;
  flex-direction: column;
  gap: 1px;
}
.ic-metric b {
  font-size: 14px;
  font-weight: 650;
  color: var(--rv-text);
}
.ic-metric span {
  font-size: 9px;
  color: var(--rv-text-3);
}
.ic-bar {
  display: flex;
  height: 5px;
  border-radius: 999px;
  overflow: hidden;
  background: #f2f4f7;
}
.ic-seg {
  height: 100%;
}
.ic-legend {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  font-size: 9px;
  color: var(--rv-text-2);
}
.ic-total {
  margin-left: auto;
  color: var(--rv-text-3);
}
.ic-reason {
  font-size: 10px;
  color: var(--rv-text-2);
  border-top: 1px dashed #eef1f6;
  padding-top: 6px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ic-reason.muted {
  color: var(--rv-text-3);
}
</style>
