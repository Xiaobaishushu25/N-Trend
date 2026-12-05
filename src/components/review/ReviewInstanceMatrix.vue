<script setup lang="ts">
import { computed, h, onMounted, ref, watch } from 'vue'
import {
  NButton,
  NDataTable,
  NEmpty,
  NIcon,
  NSpin,
  type DataTableColumns,
} from 'naive-ui'
import { Refresh } from '@vicons/tabler'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import type { ReviewSummary } from '../../types/review'
import {
  instanceBadgeTitle,
  instanceShortLabel,
  instanceStatus,
} from '../../utils/instanceTrace'
import { fmtR, fmtShortTime } from '../../utils/format'
import { openReviewChartWindow } from '../../utils/openReviewChartWindow'
import { notify } from '../../utils/notify'
import ReviewInstanceSummaryCards from './ReviewInstanceSummaryCards.vue'
import ReviewDetailDrawer from './ReviewDetailDrawer.vue'

const published = usePublishedReviewStore()
const instances = useReviewInstancesStore()

const scope = ref<'page' | 'snapshot'>('page')
const selectedInstance = ref('')
const selected = ref<ReviewSummary | null>(null)
const showDetail = ref(false)
const detailTab = ref<'lifecycle' | 'instances'>('instances')
const focusInstance = ref('')

const rows = computed(() => published.browserRows)
const eventIds = computed(() => rows.value.map((row) => row.event_id))
const summary = computed(() => instances.summary)
const aggregates = computed(() => (summary.value?.available ? summary.value.instances : []))
const totalSignals = computed(() =>
  scope.value === 'page' ? eventIds.value.length : (summary.value?.total_signals ?? published.browserTotal),
)

/** 聚合未返回时先从当前页徽标推断实例列，避免首屏空表。 */
const instanceList = computed(() => {
  if (aggregates.value.length) {
    return aggregates.value.map((item) => ({
      id: item.instance_id,
      name: item.instance_name,
      strategy: item.strategy_id,
    }))
  }
  const seen = new Map<string, { id: string; name: string; strategy: string }>()
  for (const row of rows.value) {
    for (const brief of instances.briefs[row.event_id] ?? []) {
      if (!seen.has(brief.instance_id)) {
        seen.set(brief.instance_id, {
          id: brief.instance_id,
          name: brief.instance_name,
          strategy: brief.strategy_id,
        })
      }
    }
  }
  return [...seen.values()]
})

function cellFor(row: ReviewSummary, instanceId: string) {
  return (instances.briefs[row.event_id] ?? []).find((brief) => brief.instance_id === instanceId)
}

const columns = computed<DataTableColumns<ReviewSummary>>(() => {
  const fixed: DataTableColumns<ReviewSummary> = [
    {
      title: '信号',
      key: 'signal',
      width: 150,
      fixed: 'left',
      render: (row) =>
        h('div', { class: 'mx-sig' }, [
          h('span', { class: 'mx-sig-time rv-num' }, fmtShortTime(row.warning_ts)),
          h('span', { class: 'mx-sig-sym rv-num' }, row.symbol),
          h(
            'span',
            { class: `mx-sig-dir ${row.direction === 'up' ? 'rv-up' : 'rv-down'}` },
            row.direction === 'up' ? '多' : '空',
          ),
        ]),
    },
  ]
  const dynamic: DataTableColumns<ReviewSummary> = instanceList.value.map((item) => ({
    title: () =>
      h(
        'span',
        { class: 'mx-col-title', title: `${item.name} · ${item.strategy}` },
        instanceShortLabel({ instance_id: item.id, instance_name: item.name, strategy_id: item.strategy }),
      ),
    key: item.id,
    width: 92,
    align: 'center',
    render: (row) => {
      const brief = cellFor(row, item.id)
      if (!brief) {
        return h('span', { class: 'mx-blank' }, instances.briefsLoading ? '…' : '—')
      }
      const meta = instanceStatus(brief.status)
      return h(
        'button',
        {
          type: 'button',
          class: [
            'mx-cell',
            `g-${meta.group}`,
            selectedInstance.value === item.id ? 'focus' : '',
          ],
          title: instanceBadgeTitle(brief),
          onClick: (event: MouseEvent) => {
            event.stopPropagation()
            openCell(row, item.id)
          },
        },
        [
          h('i', { class: 'mx-dot', style: { background: meta.color } }),
          h('span', { class: 'mx-label' }, meta.label),
          h(
            'span',
            {
              class: `mx-r rv-num ${
                brief.r_multiple == null ? '' : brief.r_multiple >= 0 ? 'rv-up' : 'rv-down'
              }`,
            },
            brief.r_multiple == null ? '' : fmtR(brief.r_multiple),
          ),
        ],
      )
    },
  }))
  return [...fixed, ...dynamic]
})

const scrollX = computed(() => 150 + instanceList.value.length * 92)

const emptySummary = computed(() => {
  if (instances.summaryError) return instances.summaryError
  if (summary.value && !summary.value.available) return '服务端未启用策略实例，无法对照实盘结果'
  return '暂无实例聚合数据'
})

async function ensureRows() {
  // 交易票据页签默认只保留已入场/已平仓；实例对照必须包含未开仓信号，
  // 否则看不到“同一信号为什么没进某个实例”。仅在是票据默认阶段时恢复全状态。
  const filters = published.browserFilters
  const ticketStage =
    filters.states?.length === 2 && filters.states.includes('open') && filters.states.includes('closed')
  if (ticketStage && !filters.outcomes?.length && !filters.outcome && !filters.terminalReasons?.length) {
    published.updateBrowserFilterDraft({ states: [] })
    await published.loadReviewPage()
    return
  }
  if (!published.currentSnapshotId) await published.loadReviewPage()
  else if (!published.browserRows.length) await published.loadReviewPage(true)
}

async function loadSummary(force = false) {
  if (!published.currentSnapshotId) return
  await instances.loadSummary(
    published.currentSnapshotId,
    scope.value === 'page' ? eventIds.value : [],
    force,
  )
}

async function refresh() {
  if (rows.value.length) void instances.loadBriefs(rows.value, true)
  await loadSummary(true)
}

function openCell(row: ReviewSummary, instanceId: string) {
  selected.value = row
  focusInstance.value = instanceId
  detailTab.value = 'instances'
  showDetail.value = true
  void instances.loadDetail(row)
}

function openDetail(row: ReviewSummary) {
  selected.value = row
  focusInstance.value = ''
  detailTab.value = 'lifecycle'
  showDetail.value = true
  void instances.loadDetail(row)
}

async function openChart(row: ReviewSummary) {
  try {
    await openReviewChartWindow({
      symbol: row.symbol,
      eventId: row.event_id,
      version: row.result_version,
      snapshotId: published.currentSnapshotId,
      query: published.query || undefined,
      cursor: (published.browserPage - 1) * published.browserPageSize,
      metric: published.browserFilters.qualityMetric || 'quality_v2',
    })
  } catch (error) {
    notify.error(`打开独立复盘图表失败：${error}`)
  }
}

function rowProps(row: ReviewSummary) {
  return {
    class: 'mx-row',
    style: 'cursor: pointer',
    onClick: (event: MouseEvent) => {
      const target = event.target as HTMLElement | null
      if (target?.closest('button, a')) return
      openDetail(row)
    },
  }
}

onMounted(async () => {
  await ensureRows()
  if (rows.value.length) void instances.loadBriefs(rows.value)
  await loadSummary()
})

watch(rows, (list) => {
  if (list.length) void instances.loadBriefs(list)
  if (scope.value === 'page') void loadSummary()
})

watch(scope, () => {
  void loadSummary()
})

watch(
  () => published.currentSnapshotId,
  () => {
    selectedInstance.value = ''
    void loadSummary()
  },
)
</script>

<template>
  <section class="instances-tab">
    <ReviewInstanceSummaryCards
      :instances="aggregates"
      :total-signals="totalSignals"
      :scope="scope"
      :loading="instances.summaryLoading"
      :available="summary?.available ?? true"
      :error="instances.summaryError"
      :generated-at="summary?.generated_at ?? ''"
      :selected="selectedInstance"
      @update:scope="(value) => (scope = value)"
      @select="(value) => (selectedInstance = value)"
    />

    <section class="matrix-card">
      <div class="matrix-head">
        <div class="head-left">
          <strong>信号 × 实例矩阵</strong>
          <span class="sub rv-num">
            当前页 {{ rows.length }} 个信号 · {{ instanceList.length }} 个实例
          </span>
          <span class="weak">点击格子查看该实例全周期；点击行看复盘生命周期</span>
        </div>
        <div class="head-actions">
          <n-button size="tiny" quaternary :loading="instances.summaryLoading" @click="refresh">
            <template #icon><n-icon :component="Refresh" /></template>
            刷新轨迹
          </n-button>
        </div>
      </div>

      <div class="legend">
        <span class="lg"><i style="background: #1677ff"></i>已开仓</span>
        <span class="lg"><i style="background: #d97706"></i>持仓中</span>
        <span class="lg"><i style="background: #7c3aed"></i>条件中</span>
        <span class="lg"><i style="background: #b42318"></i>未通过</span>
        <span class="lg"><i style="background: #667085"></i>已失效</span>
        <span class="lg"><i style="background: #8a94a6"></i>未参与</span>
        <span class="lg note">格子内为实例实际 R；未记录原因会在详情标“推断”</span>
      </div>

      <div class="matrix-body">
        <div v-if="instances.summaryLoading && !rows.length" class="matrix-state">
          <n-spin size="small" />
          <span>正在读取复盘与实例数据…</span>
        </div>

        <n-empty v-else-if="!rows.length" description="当前筛选没有信号，先调整筛选或刷新快照" />

        <n-empty v-else-if="!instanceList.length" :description="emptySummary" />

        <n-data-table
          v-else
          :columns="columns"
          :data="rows"
          :row-key="(row: ReviewSummary) => row.event_id"
          :row-props="rowProps"
          :loading="instances.briefsLoading || instances.summaryLoading"
          :bordered="false"
          :single-line="false"
          :scroll-x="scrollX"
          size="small"
          max-height="340"
          class="matrix-table"
        />
      </div>

      <div class="matrix-foot">
        <span>
          聚合口径：{{ scope === 'page' ? '当前页信号在各实例的表现' : '快照全部信号在各实例的表现（首次较慢）' }}
        </span>
        <n-button size="tiny" quaternary @click="openChart(rows[0])" :disabled="!rows.length">
          从本页第一条打开复盘K线
        </n-button>
      </div>
    </section>

    <ReviewDetailDrawer
      v-model:show="showDetail"
      :summary="selected"
      :initial-tab="detailTab"
      :focus-instance="focusInstance"
      @open-chart="openChart"
    />
  </section>
</template>

<style scoped>
.instances-tab {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.matrix-card {
  flex: none;
  background: #fff;
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius);
  padding: 10px 12px 8px;
}
.matrix-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
  flex-wrap: wrap;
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
.head-actions {
  flex: none;
}
.legend {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
  padding: 7px 0 8px;
  font-size: 10px;
  color: var(--rv-text-2);
}
.lg {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.lg i {
  width: 7px;
  height: 7px;
  border-radius: 50%;
}
.lg.note {
  margin-left: auto;
  color: var(--rv-text-3);
}
.matrix-body {
  min-height: 120px;
}
.matrix-state {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  min-height: 140px;
  color: var(--rv-text-3);
  font-size: 11px;
}
.matrix-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding-top: 6px;
  font-size: 10px;
  color: var(--rv-text-3);
}
:deep(.n-data-table) {
  --n-th-color: #f8fafd;
  --n-th-text-color: #667085;
  --n-td-text-color: #1f2329;
  --n-border-color: #eef1f6;
  font-size: 12px;
}
:deep(.n-data-table-th) {
  font-size: 11px;
  font-weight: 500;
}
:deep(.n-data-table-td) {
  height: 46px;
  padding-top: 3px;
  padding-bottom: 3px;
}
:deep(.mx-row:hover td) {
  background: #f5f9ff !important;
}
:deep(.mx-sig) {
  display: flex;
  align-items: center;
  gap: 6px;
  white-space: nowrap;
}
:deep(.mx-sig-time) {
  color: var(--rv-text-2);
  font-size: 11px;
}
:deep(.mx-sig-sym) {
  font-weight: 600;
}
:deep(.mx-sig-dir) {
  font-size: 10px;
  font-weight: 600;
}
:deep(.mx-col-title) {
  font-weight: 600;
  cursor: default;
}
:deep(.mx-blank) {
  color: #c3c9d4;
}
:deep(.mx-cell) {
  width: 80px;
  margin: 0 auto;
  padding: 3px 4px;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 3px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: #fafbfd;
  cursor: pointer;
  font: inherit;
  transition: border-color 0.12s ease, background 0.12s ease;
}
:deep(.mx-cell:hover) {
  border-color: #bcd6ff;
  background: #f4f9ff;
}
:deep(.mx-cell.focus) {
  border-color: var(--rv-primary);
  box-shadow: 0 0 0 1px rgba(22, 119, 255, 0.15);
}
:deep(.mx-cell.g-traded) {
  background: #f2f8ff;
}
:deep(.mx-cell.g-pending) {
  background: #faf7ff;
}
:deep(.mx-cell.g-blocked) {
  background: #fff8f7;
}
:deep(.mx-cell.g-idle) {
  background: #fafbfc;
}
:deep(.mx-dot) {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  flex: none;
}
:deep(.mx-label) {
  font-size: 10px;
  color: var(--rv-text-2);
  white-space: nowrap;
}
:deep(.mx-r) {
  font-size: 10px;
  font-weight: 600;
}
</style>
