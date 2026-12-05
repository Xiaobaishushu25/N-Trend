<script setup lang="ts">
import { computed, h, onMounted, ref, watch } from 'vue'
import {
  NButton,
  NDataTable,
  NEmpty,
  NIcon,
  NPagination,
  NSpace,
  type DataTableColumns,
} from 'naive-ui'
import { AlertTriangle, ChartLine } from '@vicons/tabler'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import type { ReviewSummary } from '../../types/review'
import PublishedReviewDetail from '../PublishedReviewDetail.vue'
import ReviewInstanceBadge from './ReviewInstanceBadge.vue'
import { fmtAmount, fmtNumber, fmtR, fmtShortTime, pnlTone } from '../../utils/format'
import { publishedScore, reviewState } from '../../utils/reviewPresentation'
import { reviewScoreOptions } from '../../utils/reviewFilters'
import { openReviewChartWindow } from '../../utils/openReviewChartWindow'
import { notify } from '../../utils/notify'

const published = usePublishedReviewStore()
const instances = useReviewInstancesStore()
const expanded = ref<number[]>([])

const metricLabel = computed(
  () => reviewScoreOptions.find((option) => option.value === published.browserFilters.qualityMetric)?.label || '评分',
)
const metric = computed(() => published.browserFilters.qualityMetric || 'quality_v2')
const scoreDigits = computed(() => (metric.value === 'old' ? 1 : 0))
const highScore = computed(() => (metric.value === 'old' ? 3.5 : 70))

const emptyMessage = computed(() => {
  if (published.browserError) return published.browserError
  const meta = published.metadata
  if (!meta || meta.coverage.published_signals > 0) return '当前筛选条件下暂无已发布信号'
  const job = meta.jobs.find((item) => item.status === 'running' || item.status === 'queued')
  if (job) return `复盘计算中：${job.completed_symbols}/${job.total_symbols} 个品种`
  if (meta.jobs[0]?.status === 'failed') return `复盘任务失败：${meta.jobs[0].errors.join('；')}`
  return '尚无已发布复盘结果，请检查服务端后台任务'
})

const columns = computed<DataTableColumns<ReviewSummary>>(() => [
  { type: 'expand', width: 34, renderExpand: (row) => h(PublishedReviewDetail, { row }) },
  {
    title: '时间',
    key: 'warning_ts',
    width: 104,
    render: (row) => h('span', { class: 'rv-num time', title: row.warning_ts }, fmtShortTime(row.warning_ts)),
  },
  {
    title: '品种',
    key: 'symbol',
    width: 64,
    render: (row) => h('span', { class: 'sym rv-num' }, row.symbol),
  },
  {
    title: '方向',
    key: 'direction',
    width: 50,
    render: (row) =>
      h('span', { class: row.direction === 'up' ? 'dir dir-up' : 'dir dir-down' }, row.direction === 'up' ? '多' : '空'),
  },
  {
    title: '评分',
    key: 'score',
    width: 62,
    align: 'right',
    render: (row) => {
      const value = publishedScore(row, metric.value)
      return h(
        'span',
        { class: `rv-num score ${value == null ? 'rv-weak' : value >= highScore.value ? 'score-high' : ''}` },
        value == null ? '—' : fmtNumber(value, scoreDigits.value),
      )
    },
  },
  {
    title: '结果',
    key: 'state',
    width: 90,
    render: (row) => {
      const state = reviewState(row)
      const tone = state.type === 'error' ? 'rv-up' : state.type === 'success' ? 'rv-down' : state.type === 'warning' ? 'result-warn' : 'rv-muted'
      return h('span', { class: `result ${tone}`, title: row.terminal_reason || row.exit_reason || row.state }, state.text)
    },
  },
  {
    title: '净R',
    key: 'net_r',
    width: 66,
    align: 'right',
    render: (row) => h('span', { class: `rv-num ${`rv-${pnlTone(row.net_r)}`}` }, fmtR(row.net_r)),
  },
  {
    title: '净金额',
    key: 'net_amount',
    width: 86,
    align: 'right',
    render: (row) => h('span', { class: `rv-num ${`rv-${pnlTone(row.net_amount)}`}` }, fmtAmount(row.net_amount, 0)),
  },
  {
    title: '持仓',
    key: 'bars',
    width: 54,
    align: 'right',
    render: (row) => h('span', { class: 'rv-num rv-muted' }, row.entry_ts ? `${row.bars_held}` : '—'),
  },
  {
    title: '实例',
    key: 'instances',
    minWidth: 150,
    render: (row) =>
      h(ReviewInstanceBadge, {
        briefs: instances.briefs[row.event_id],
        loading: instances.briefsLoading,
        available: instances.briefsAvailable,
      }),
  },
  {
    title: '',
    key: 'action',
    width: 42,
    render: (row) =>
      h(
        NButton,
        {
          size: 'tiny',
          quaternary: true,
          title: '打开复盘K线',
          onClick: (event: MouseEvent) => {
            event.stopPropagation()
            void openChart(row)
          },
        },
        { icon: () => h(NIcon, { component: ChartLine }) },
      ),
  },
])

async function openChart(row: ReviewSummary) {
  try {
    await openReviewChartWindow({
      symbol: row.symbol,
      eventId: row.event_id,
      version: row.result_version,
      snapshotId: published.currentSnapshotId,
      query: published.query || undefined,
      cursor: (published.browserPage - 1) * published.browserPageSize,
      metric: metric.value,
    })
  } catch (error) {
    notify.error(`打开独立复盘图表失败：${error}`)
  }
}

function rowProps(row: ReviewSummary) {
  return {
    style: 'cursor: pointer',
    onClick: (event: MouseEvent) => {
      const target = event.target as HTMLElement | null
      if (target?.closest('.n-data-table-expand-trigger, button, a, .n-button, .n-tag, .n-base-icon, .badges')) return
      void openChart(row)
    },
  }
}

async function changePage(page: number) {
  published.browserPage = page
  await published.loadReviewPage(true)
}

async function changeSize(size: number) {
  published.browserPageSize = size
  published.browserPage = 1
  await published.loadReviewPage(true)
}

onMounted(() => {
  void published.loadReviewPage(!!published.currentSnapshotId)
})

watch(
  () => published.browserRows,
  (rows) => {
    if (rows.length) void instances.loadBriefs(rows)
  },
  { immediate: true },
)
</script>

<template>
  <section class="signal-table">
    <div class="table-head">
      <div class="head-left">
        <strong>复盘信号</strong>
        <span class="count rv-num">{{ published.browserLoading ? '…' : published.browserTotal.toLocaleString() }} 笔</span>
        <span class="sub rv-num">{{ metricLabel }} · 已评分 {{ published.browserScored }} · 待评分 {{ published.browserUnscored }}</span>
      </div>
      <div class="head-right">
        <span class="hint">展开看评分证据 · 点击行打开K线 · 实例徽标可悬停看原因</span>
        <n-button v-if="published.browserRows.length" size="tiny" secondary type="primary" @click="openChart(published.browserRows[0])">
          从本页第一条复盘 →
        </n-button>
      </div>
    </div>

    <div class="table-body">
      <n-data-table
        :columns="columns"
        :data="published.browserRows"
        :row-key="(row: ReviewSummary) => row.event_id"
        :expanded-row-keys="expanded"
        :row-props="rowProps"
        :loading="published.browserLoading"
        :bordered="false"
        :single-line="false"
        :scroll-x="960"
        flex-height
        size="small"
        class="table"
        @update:expanded-row-keys="(keys) => (expanded = keys as number[])"
      >
        <template #empty>
          <n-empty :description="published.browserLoading ? '正在读取复盘快照…' : emptyMessage">
            <template #extra>
              <n-space justify="center" size="small">
                <n-button
                  v-if="published.browserError || published.metadata?.jobs?.[0]?.status === 'failed'"
                  size="small"
                  type="warning"
                  secondary
                  :loading="published.browserLoading"
                  @click="published.loadReviewPage()"
                >
                  <template #icon><n-icon :component="AlertTriangle" /></template>
                  重试
                </n-button>
              </n-space>
            </template>
          </n-empty>
        </template>
      </n-data-table>
    </div>

    <div class="table-foot">
      <span class="hint">翻页读取当前快照，不重新统计；改筛选或排序才会重新查询</span>
      <n-pagination
        :disabled="published.browserLoading"
        :page="published.browserPage"
        :page-size="published.browserPageSize"
        :item-count="published.browserTotal"
        :page-sizes="[40, 80, 150]"
        show-size-picker
        :page-slot="5"
        @update:page="changePage"
        @update:page-size="changeSize"
      />
    </div>
  </section>
</template>

<style scoped>
.signal-table {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.table-head {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 0 2px;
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
.count {
  color: var(--rv-text);
  font-weight: 600;
}
.sub {
  color: var(--rv-text-3);
  font-size: 11px;
}
.head-right {
  display: flex;
  align-items: center;
  gap: 8px;
}
.hint {
  font-size: 10px;
  color: var(--rv-text-3);
}
.table-body {
  flex: 1;
  min-height: 0;
  background: #fff;
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius);
  overflow: hidden;
}
.table {
  height: 100%;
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
  height: 32px;
}
:deep(.time) {
  color: var(--rv-text-2);
  white-space: nowrap;
}
:deep(.sym) {
  font-weight: 600;
  letter-spacing: 0.2px;
}
:deep(.dir) {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 18px;
  border-radius: 4px;
  font-size: 10px;
  font-weight: 600;
}
:deep(.dir-up) {
  color: var(--rv-up);
  background: var(--rv-up-weak);
}
:deep(.dir-down) {
  color: var(--rv-down);
  background: var(--rv-down-weak);
}
:deep(.score) {
  font-weight: 600;
}
:deep(.score-high) {
  color: var(--rv-primary);
}
:deep(.result) {
  font-size: 11px;
  white-space: nowrap;
}
:deep(.result-warn) {
  color: var(--rv-warn);
}
:deep(.n-data-table-tr:hover td) {
  background: #f5f9ff !important;
}
.table-foot {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 2px 2px 0;
}
</style>
