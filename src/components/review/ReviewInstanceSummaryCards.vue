<script setup lang="ts">
import { computed } from 'vue'
import { NRadioButton, NRadioGroup, NSpin } from 'naive-ui'
import type { ReviewInstanceAggregate, ReviewSummary } from '../../types/review'
import { instanceReasonLabel, instanceShortLabel } from '../../utils/instanceTrace'
import { usePublishedReviewStore } from '../../stores/publishedReview'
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

const published = usePublishedReviewStore()

/** 基准回放的状态与实盘实例状态对齐：已平仓→已开仓，持仓中、等待触发、其余为未通过/失效。 */
const BASELINE_STATE_LABELS: Record<string, string> = {
  closed: '已平仓',
  open: '持仓中',
  pending: '等待触发',
  untriggered: '未触发',
  expired: '已到期',
  invalidated: '入场前失效',
  filtered: '已过滤',
  unfilled: '未成交',
  ambiguous: '同根价格歧义',
  rollover: '换月终结',
  missing_data: '行情不足',
  missing_calendar: '缺交易日历',
  missing_parameters: '缺合约参数',
}

function baselineReasonText(code: string): string {
  return (
    BASELINE_STATE_LABELS[code] ??
    published.metadata?.terminal_reasons?.[code] ??
    published.metadata?.exit_reasons?.[code] ??
    code
  )
}

function baselineStatsFromRows(rows: ReviewSummary[]) {
  let opened = 0
  let holding = 0
  let conditional = 0
  let rejected = 0
  let expired = 0
  let unknown = 0
  const reasonCounts: Record<string, number> = {}
  const netR: number[] = []

  for (const row of rows) {
    switch (row.state) {
      case 'closed':
        opened += 1
        if (typeof row.net_r === 'number' && Number.isFinite(row.net_r)) netR.push(row.net_r)
        break
      case 'open':
        holding += 1
        break
      case 'pending':
        conditional += 1
        break
      case 'expired':
        expired += 1
        break
      case 'untriggered':
      case 'invalidated':
      case 'filtered':
      case 'unfilled':
        rejected += 1
        break
      default:
        unknown += 1
    }
    const reason = row.terminal_reason || row.state
    if (reason && !['closed', 'open', 'pending'].includes(reason)) {
      reasonCounts[reason] = (reasonCounts[reason] ?? 0) + 1
    }
  }

  const wins = netR.filter((value) => value > 1e-9).length
  return {
    opened,
    holding,
    conditional,
    rejected,
    expired,
    unknown,
    reasonCounts,
    winRate: netR.length ? wins / netR.length : null,
    avgR: netR.length ? netR.reduce((sum, value) => sum + value, 0) / netR.length : null,
    totalR: netR.length ? netR.reduce((sum, value) => sum + value, 0) : null,
  }
}

/** 基准回放不是策略实例，单独按同一口径聚合，便于与右侧实例卡片直接对照。 */
const baseline = computed<ReviewInstanceAggregate | null>(() => {
  if (!published.overviewReady || !props.totalSignals) return null
  const stats = published.overview
  const counts = stats?.counts ?? {}
  const value = (key: string) => counts[key] ?? 0
  const source =
    props.scope === 'page'
      ? baselineStatsFromRows(published.browserRows)
      : {
          opened: value('closed'),
          holding: value('open'),
          conditional: value('pending'),
          rejected: ['untriggered', 'invalidated', 'filtered', 'unfilled'].reduce(
            (sum, key) => sum + value(key),
            0,
          ),
          expired: value('expired'),
          unknown: Object.entries(counts)
            .filter(
              ([key, count]) =>
                !key.includes(':') &&
                count > 0 &&
                !['closed', 'open', 'pending', 'triggered', 'settled', 'untriggered', 'invalidated', 'filtered', 'unfilled', 'expired'].includes(key),
            )
            .reduce((sum, [, count]) => sum + count, 0),
          reasonCounts: Object.fromEntries(
            Object.entries(counts).filter(
              ([key, count]) =>
                !key.includes(':') &&
                count > 0 &&
                !['closed', 'open', 'pending', 'triggered', 'settled'].includes(key),
            ),
          ),
          winRate: stats?.metrics?.win_rate_net_r?.value ?? null,
          avgR: stats?.metrics?.avg_net_r?.value ?? null,
          totalR: stats?.metrics?.total_net_r?.value ?? null,
        }
  const total = props.scope === 'page' ? published.browserRows.length : props.totalSignals
  if (!total) return null
  return {
    instance_id: '__benchmark__',
    instance_name: '基准回放',
    strategy_id: '1手·1R·5m',
    total,
    opened: source.opened,
    holding: source.holding,
    conditional: source.conditional,
    rejected: source.rejected,
    expired: source.expired,
    not_routed: 0,
    unknown: source.unknown,
    opened_rate: (source.opened + source.holding) / total,
    win_rate: source.winRate,
    avg_r: source.avgR,
    total_r: source.totalR,
    reason_counts: source.reasonCounts,
  }
})

const hasInstances = computed(() => props.available && props.instances.length > 0)
const showGrid = computed(() => !!baseline.value || hasInstances.value)
const baselineTitle = '基准回放：固定 1 手 · 1R 止盈上限 · 5m 结算，按当前筛选与范围统计，作为实盘实例的对照基准'
const cardItems = computed(() => [
  ...(baseline.value ? [{ data: baseline.value, isBaseline: true }] : []),
  ...props.instances.map((item) => ({ data: item, isBaseline: false })),
])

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

function topReasons(item: ReviewInstanceAggregate, isBaseline = false) {
  return Object.entries(item.reason_counts)
    .filter(([code, count]) => count > 0 && code !== 'opened' && code !== 'holding')
    .sort((a, b) => b[1] - a[1])
    .slice(0, 2)
    .map(([code, count]) =>
      `${isBaseline ? baselineReasonText(code) : instanceReasonLabel(code)} ${count}`,
    )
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

    <div v-if="loading && !showGrid" class="summary-state">
      <n-spin size="small" />
      <span>正在构建实例索引，首次约需 1–2 秒…</span>
    </div>

    <div v-else-if="error && !baseline" class="summary-state error">{{ error }}</div>

    <div v-else-if="!available && !baseline" class="summary-state">
      服务端未启用策略实例，无法对照实盘结果。生命周期仍可在信号详情中查看。
    </div>

    <div v-else-if="!showGrid" class="summary-state">当前范围内没有可对照的策略实例。</div>

    <div v-else class="summary-grid" :class="{ loading }">
      <component
        v-for="item in cardItems"
        :key="item.data.instance_id"
        :is="item.isBaseline ? 'div' : 'button'"
        :type="item.isBaseline ? undefined : 'button'"
        class="inst-card"
        :class="{
          active: !item.isBaseline && selected === item.data.instance_id,
          baseline: item.isBaseline,
        }"
        :title="item.isBaseline ? baselineTitle : undefined"
        @click="item.isBaseline ? undefined : emit('select', selected === item.data.instance_id ? '' : item.data.instance_id)"
      >
        <div class="ic-head">
          <span class="ic-short">{{ item.isBaseline ? '基' : instanceShortLabel(item.data) }}</span>
          <span class="ic-name">{{ item.data.instance_name }}</span>
          <span class="ic-strategy">{{ item.data.strategy_id }}</span>
        </div>

        <div class="ic-metrics">
          <div class="ic-metric">
            <b class="rv-num">{{ fmtPct(item.data.opened_rate) }}</b>
            <span>开仓率</span>
          </div>
          <div class="ic-metric">
            <b class="rv-num">{{ fmtPct(item.data.win_rate) }}</b>
            <span>胜率</span>
          </div>
          <div class="ic-metric">
            <b class="rv-num" :class="tone(item.data.avg_r)">{{ fmtR(item.data.avg_r) }}</b>
            <span>平均R</span>
          </div>
          <div class="ic-metric">
            <b class="rv-num" :class="tone(item.data.total_r)">{{ fmtR(item.data.total_r) }}</b>
            <span>累计R</span>
          </div>
        </div>

        <div class="ic-bar">
          <i
            v-for="segment in segments(item.data)"
            :key="segment.key"
            class="ic-seg"
            :style="{ width: segment.width, background: segment.color }"
            :title="`${segment.label} ${segment.count}`"
          ></i>
        </div>

        <div class="ic-legend rv-num">
          <span>开 {{ item.data.opened + item.data.holding }}</span>
          <span>条 {{ item.data.conditional }}</span>
          <span>拒/失 {{ item.data.rejected + item.data.expired }}</span>
          <span>未参与 {{ item.data.not_routed + item.data.unknown }}</span>
          <span class="ic-total">共 {{ item.data.total }}</span>
        </div>

        <div v-if="topReasons(item.data, item.isBaseline).length" class="ic-reason">
          主要未开仓原因：{{ topReasons(item.data, item.isBaseline).join(' · ') }}
        </div>
        <div v-else class="ic-reason muted">所有信号均已进入交易或条件阶段</div>
      </component>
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
.inst-card.baseline {
  cursor: default;
  border-left: 3px solid var(--rv-primary);
  background: #f8fbff;
}
.inst-card.baseline:hover {
  border-color: var(--rv-border);
  border-left-color: var(--rv-primary);
}
.inst-card.baseline .ic-short {
  background: #e8f1ff;
  color: #0f5ecf;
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
