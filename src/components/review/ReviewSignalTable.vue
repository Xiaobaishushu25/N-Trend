<script setup lang="ts">
import { computed, h, onMounted, ref, watch } from 'vue'
import {
  NButton,
  NDataTable,
  NEmpty,
  NIcon,
  NPagination,
  NPopover,
  NSelect,
  NSpace,
  type DataTableColumns,
} from 'naive-ui'
import { AlertTriangle, ArrowDown, ArrowsSort, ArrowUp, ChartLine, Columns, Download } from '@vicons/tabler'
import ContinuationBadge from '../ContinuationBadge.vue'
import ContinuationSummary from './ContinuationSummary.vue'
import { continuationExport } from '../../utils/continuation'
import EnergyRegimeBadge from '../EnergyRegimeBadge.vue'
import { api } from '../../services/api'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import { useSymbolsStore } from '../../stores/symbols'
import type { ReviewSummary } from '../../types/review'
import ReviewInstanceBadge from './ReviewInstanceBadge.vue'
import ReviewInstanceSummaryCards from './ReviewInstanceSummaryCards.vue'
import ReviewDetailDrawer from './ReviewDetailDrawer.vue'
import { fmtAmount, fmtNumber, fmtR, fmtShortTime, pnlTone } from '../../utils/format'
import { publishedScore, reviewState } from '../../utils/reviewPresentation'
import { sortInstanceBriefs } from '../../utils/instanceTrace'
import { buildSymbolNameMap } from '../../utils/symbolName'
import { reviewScoreOptions } from '../../utils/reviewFilters'
import { openReviewChartWindow } from '../../utils/openReviewChartWindow'
import { notify } from '../../utils/notify'

const published = usePublishedReviewStore()
const instances = useReviewInstancesStore()
const symbolsStore = useSymbolsStore()
const selected = ref<ReviewSummary | null>(null)
const showDetail = ref(false)
const detailTab = ref<'lifecycle' | 'instances'>('lifecycle')
const focusInstance = ref('')
const selectedInstance = ref('')
const showInstanceSummary = ref(false)
const instanceScope = ref<'page' | 'snapshot'>('page')
const exporting = ref(false)

type StageKey = 'all' | 'closed' | 'open' | 'pending'
const STAGE_OPTIONS: { key: StageKey; label: string }[] = [
  { key: 'all', label: '全部信号' },
  { key: 'closed', label: '已平仓' },
  { key: 'open', label: '持仓中' },
  { key: 'pending', label: '待触发' },
]

const stage = computed<StageKey>(() => {
  const states = published.browserFilters.states ?? []
  if (states.length === 1 && states[0] === 'closed') return 'closed'
  if (states.length === 1 && states[0] === 'open') return 'open'
  if (states.length === 1 && states[0] === 'pending') return 'pending'
  return 'all'
})

async function setStage(next: StageKey) {
  if (next === stage.value) return
  const states =
    next === 'closed'
      ? ['closed']
      : next === 'open'
        ? ['open']
        : next === 'pending'
          ? ['pending']
          : []
  published.updateBrowserFilterDraft({
    states,
    outcomes: [],
    outcome: null,
    exitReasons: [],
    terminalReasons: [],
  })
  await published.loadReviewPage()
}

const triggeredSources = computed(() => published.browserFilters.triggeredSources ?? [])
const triggeredMatchAll = computed(() => !!published.browserFilters.triggeredMatchAll)
const triggerSourceOptions = computed(() => {
  const opts = [{ label: '基准回放触发', value: 'benchmark' }]
  const list = instances.knownInstances.length
    ? instances.knownInstances
    : (instances.summary?.instances ?? []).map((i) => ({
        instance_id: i.instance_id,
        instance_name: i.instance_name,
        strategy_id: i.strategy_id,
      }))
  for (const item of list) {
    opts.push({
      label: `${item.instance_name || item.instance_id} (${item.strategy_id})`,
      value: item.instance_id,
    })
  }
  return opts
})

async function setTriggeredSources(values: string[]) {
  published.updateBrowserFilterDraft({
    triggeredSources: values,
    instanceTriggered: false,
  })
  await published.loadReviewPage()
}

async function toggleTriggeredMatchAll() {
  published.updateBrowserFilterDraft({
    triggeredMatchAll: !triggeredMatchAll.value,
  })
  await published.loadReviewPage()
}

const exitReason = computed(() => published.browserFilters.exitReasons?.[0] ?? '')
const exitReasonOptions = computed(() => [
  { label: '全部出场原因', value: '' },
  ...Object.entries(published.metadata?.exit_reasons ?? {}).map(([value, label]) => ({ label, value })),
])
async function setExitReason(value: string) {
  published.updateBrowserFilterDraft({ exitReasons: value ? [value] : [] })
  await published.loadReviewPage()
}

const symbolNames = computed(() => buildSymbolNameMap(symbolsStore.symbols))

const metricLabel = computed(
  () => reviewScoreOptions.find((option) => option.value === published.browserFilters.qualityMetric)?.label || '评分',
)
const metric = computed(() => published.browserFilters.qualityMetric || 'quality_v2')
const scoreDigits = computed(() => (metric.value === 'old' ? 1 : 0))
const highScore = computed(() => (metric.value === 'old' ? 3.5 : metric.value === 'v3_clean' ? 50 : 70))

function fmtPrice(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return '—'
  return Number.isInteger(value) ? value.toFixed(0) : value.toFixed(1)
}

function scaledAmount(value: number | null | undefined): number | null {
  if (value == null || !Number.isFinite(value)) return null
  return value * (published.displayLots || 1)
}

const emptyMessage = computed(() => {
  if (published.browserError) return published.browserError
  const meta = published.metadata
  if (!meta || meta.coverage.published_signals > 0) return '当前筛选条件下暂无信号记录'
  const job = meta.jobs.find((item) => item.status === 'running' || item.status === 'queued')
  if (job) return `复盘计算中：${job.completed_symbols}/${job.total_symbols} 个品种`
  if (meta.jobs[0]?.status === 'failed') return `复盘任务失败：${meta.jobs[0].errors.join('；')}`
  return '尚无已发布复盘结果，请检查服务端后台任务'
})

const columns = computed<DataTableColumns<ReviewSummary>>(() => [
  {
    title: '信号ID',
    key: 'event_id',
    width: 72,
    render: (row) =>
      h(
        'span',
        {
          class: 'rv-num rv-weak id-cell',
          title: row.family_id && row.family_id !== row.event_id ? `event_id: ${row.event_id} · family_id: ${row.family_id}` : `event_id: ${row.event_id}`,
        },
        `#${row.event_id}`,
      ),
  },
  {
    title: '预警时间',
    key: 'warning_ts',
    width: 102,
    render: (row) => h('span', { class: 'rv-num time', title: row.warning_ts }, fmtShortTime(row.warning_ts)),
  },
  {
    title: '品种',
    key: 'symbol',
    width: 94,
    render: (row) => {
      const name = symbolNames.value.get(row.symbol) || ''
      return h('span', { class: 'sym-cell', title: name ? `${name}（${row.symbol}）` : row.symbol }, [
        h('span', { class: 'sym rv-num' }, row.symbol),
        name ? h('span', { class: 'sym-name' }, name) : null,
      ])
    },
  },
  {
    title: '方向',
    key: 'direction',
    width: 48,
    align: 'center',
    render: (row) =>
      h('span', { class: 'dir dir-neutral' }, row.direction === 'up' ? '多' : '空'),
  },
  {
    title: '延续形态',
    key: 'continuation',
    width: 104,
    align: 'center',
    render: (row) => h(ContinuationBadge, { snapshot: row.continuation, progress: true }),
  },
  {
    title: '反转震荡',
    key: 'energy_legacy',
    width: 86,
    align: 'center',
    render: (row) => h(EnergyRegimeBadge, { symbol: row.symbol, direction: row.direction, snapshot: row.energy_regime, mode: 'legacy' }),
  },
  {
    title: 'ER23',
    key: 'energy_er',
    width: 96,
    align: 'center',
    render: (row) => h(EnergyRegimeBadge, { symbol: row.symbol, direction: row.direction, snapshot: row.energy_regime, mode: 'er' }),
  },
  {
    title: '板块方向',
    key: 'energy_peer',
    width: 98,
    align: 'center',
    render: (row) => h(EnergyRegimeBadge, { symbol: row.symbol, direction: row.direction, snapshot: row.energy_regime, mode: 'peer' }),
  },
  {
    title: '评分',
    key: 'score',
    width: 56,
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
    title: '状态 / 结局',
    key: 'state',
    width: 92,
    render: (row) => {
      const st = reviewState(row)
      let cls = ''
      if (row.state === 'closed' && row.net_r != null) {
        const tone = pnlTone(row.net_r)
        cls = tone === 'up' ? 'rv-badge-up' : tone === 'down' ? 'rv-badge-down' : ''
      } else {
        cls =
          st.type === 'error'
            ? 'rv-badge-up'
            : st.type === 'success'
              ? 'rv-badge-down'
              : st.type === 'warning'
                ? 'rv-badge-warn'
                : st.type === 'info'
                  ? 'rv-badge-primary'
                  : ''
      }
      return h('span', { class: `rv-badge ${cls}`, title: row.terminal_reason || row.exit_reason || row.state }, st.text)
    },
  },
  {
    title: '入场 / 止损 / 平仓',
    key: 'prices',
    width: 156,
    render: (row) => {
      const entry = fmtPrice(row.entry_price ?? row.plan.entry)
      const stop = fmtPrice(row.plan.stop)
      const exit = row.exit_price != null ? fmtPrice(row.exit_price) : '—'
      return h('span', { class: 'rv-num price-cell' }, `${entry} / ${stop} / ${exit}`)
    },
  },
  {
    title: '基准净R',
    key: 'net_r',
    width: 72,
    align: 'right',
    render: (row) =>
      h('span', { class: `rv-num fw600 rv-${pnlTone(row.net_r)}`, title: '基准回放（固定1手·1R止盈·5m）净R' }, fmtR(row.net_r)),
  },
  {
    title: published.displayLots > 1 ? `基准净额(${published.displayLots}手)` : '基准净额',
    key: 'net_amount',
    width: 92,
    align: 'right',
    render: (row) => {
      const val = scaledAmount(row.net_amount)
      return h('span', { class: `rv-num fw600 rv-${pnlTone(val)}`, title: '基准回放（固定1手·1R止盈·5m）净盈亏金额' }, fmtAmount(val, 0))
    },
  },
  {
    title: 'MFE / MAE',
    key: 'excursion',
    width: 108,
    align: 'right',
    render: (row) => {
      const mfe = row.mfe?.r != null ? `+${row.mfe.r.toFixed(2)}R` : '—'
      const mae = row.mae?.r != null ? `${row.mae.r.toFixed(2)}R` : '—'
      return h('span', { class: 'rv-num price-cell', title: '持仓期间最大有利/不利波动 (R)' }, `${mfe} / ${mae}`)
    },
  },
  {
    title: '持仓',
    key: 'bars',
    width: 52,
    align: 'right',
    render: (row) => h('span', { class: 'rv-num rv-muted' }, row.entry_ts ? `${row.bars_held}K` : '—'),
  },
  {
    title: '实盘实例',
    key: 'instances',
    minWidth: 260,
    render: (row) =>
      h(ReviewInstanceBadge, {
        briefs: instances.briefs[row.event_id],
        loading: instances.briefsLoading,
        available: instances.briefsAvailable,
        focusInstance: selectedInstance.value,
        onSelect: (instanceId: string) => openInstanceDetail(row, instanceId),
      }),
  },
  {
    title: '',
    key: 'action',
    width: 40,
    align: 'center',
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

function openDetail(row: ReviewSummary) {
  selected.value = row
  detailTab.value = 'lifecycle'
  focusInstance.value = ''
  showDetail.value = true
}

function openInstanceDetail(row: ReviewSummary, instanceId: string) {
  selected.value = row
  detailTab.value = 'instances'
  focusInstance.value = instanceId
  showDetail.value = true
}

const summaryTotalSignals = computed(() =>
  instanceScope.value === 'page'
    ? published.browserRows.length
    : (instances.summary?.total_signals ?? published.browserTotal),
)

/** 实例表现卡片与表格「实盘实例」列共用同一份自定义顺序。 */
const orderedSummaryInstances = computed(() =>
  sortInstanceBriefs(
    instances.summary?.available ? instances.summary.instances : [],
    instances.instanceOrder,
  ),
)

function loadInstanceSummary(force = false) {
  if (!showInstanceSummary.value || !published.currentSnapshotId) return
  const ids = instanceScope.value === 'page' ? published.browserRows.map((r) => r.event_id) : undefined
  if (instanceScope.value === 'page' && !ids?.length) return
  void instances.loadSummary(published.currentSnapshotId, ids, force)
}

watch(
  [showInstanceSummary, instanceScope, () => published.currentSnapshotId, () => published.browserRows],
  () => {
    if (showInstanceSummary.value) loadInstanceSummary()
  },
)

function rowProps(row: ReviewSummary) {
  return {
    style: 'cursor: pointer',
    onClick: (event: MouseEvent) => {
      const target = event.target as HTMLElement | null
      if (target?.closest('button, a, .n-button, .n-tag, .n-base-icon, .badges')) return
      openDetail(row)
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

function csvCell(value: unknown): string {
  if (value == null) return ''
  const text = String(value)
  return /[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text
}

function moveInstance(index: number, delta: -1 | 1) {
  const list = instances.knownInstances.map((item) => item.instance_id)
  const target = index + delta
  if (target < 0 || target >= list.length) return
  ;[list[index], list[target]] = [list[target], list[index]]
  instances.setInstanceOrder(list)
}

async function exportCsv() {
  if (!published.currentSnapshotId) {
    notify.warning('复盘快照尚未加载，无法导出')
    return
  }
  if (exporting.value) return
  exporting.value = true
  try {
    const rows: ReviewSummary[] = []
    let cursor = 0
    for (let guard = 0; guard < 200; guard += 1) {
      const page = await api.reviewItems(published.currentSnapshotId, { cursor, limit: 500 })
      rows.push(...page.items)
      const next = page.next_cursor
      if (next == null || next <= cursor || !page.items.length) break
      cursor = next
    }
    if (!rows.length) {
      notify.warning('当前筛选没有可导出的信号')
      return
    }
    const lots = published.displayLots || 1
    const header = [
      'event_id', 'symbol', 'direction', 'state', 'exit_reason',
      'warning_ts', 'entry_ts', 'exit_ts', 'entry_price', 'exit_price',
      'plan_entry', 'plan_stop', 'plan_target', 'risk_points',
      'net_r', 'net_amount', 'display_lots', 'net_amount_display',
      'gross_r', 'bars_held', 'wait_bars', 'mfe_r', 'mae_r',
      'quality_v2', 'old_score', 'result_version',
      'energy_status', 'energy_er23', 'energy_reversed', 'energy_as_of',
      'energy_open1_ts', 'energy_open1_pct', 'energy_open2_ts', 'energy_open2_pct',
      'energy_version', 'energy_observed_at', 'energy_reason',
      'family_id', ...Object.keys(continuationExport()),
    ]
    const lines = rows.map((row) =>
      [
        row.event_id, row.symbol, row.direction, row.state,
        row.exit_reason || row.terminal_reason || '',
        row.warning_ts, row.entry_ts, row.exit_ts,
        row.entry_price, row.exit_price,
        row.plan.entry, row.plan.stop, row.plan.reference_target, row.risk_points,
        row.net_r, row.net_amount, lots,
        row.net_amount != null ? row.net_amount * lots : '',
        row.gross_r, row.bars_held, row.wait_bars, row.mfe?.r, row.mae?.r,
        row.scores?.quality_v2, row.scores?.old, row.result_version,
        row.energy_regime?.status, row.energy_regime?.efficiency,
        row.energy_regime?.reversed, row.energy_regime?.as_of,
        row.energy_regime?.openings[0]?.[0], row.energy_regime?.openings[0]?.[1],
        row.energy_regime?.openings[1]?.[0], row.energy_regime?.openings[1]?.[1],
        row.energy_regime?.version, row.energy_regime?.observed_at, row.energy_regime?.reason,
        row.family_id, ...Object.values(continuationExport(row.continuation)),
      ].map(csvCell).join(','),
    )
    const blob = new Blob(['\uFEFF' + [header.join(','), ...lines].join('\n')], { type: 'text/csv;charset=utf-8;' })
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')
    link.href = url
    link.download = `ntrend-review-r${published.revision}-${Date.now()}.csv`
    link.click()
    URL.revokeObjectURL(url)
    notify.success(`已导出 ${rows.length} 条复盘记录`)
  } catch (error) {
    notify.error(`导出失败：${error}`)
  } finally {
    exporting.value = false
  }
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
    <ContinuationSummary v-if="published.result?.continuation_stats?.length" :rows="published.result.continuation_stats" />
    <div class="table-head">
      <div class="head-left">
        <div class="stage-switch">
          <button
            v-for="opt in STAGE_OPTIONS"
            :key="opt.key"
            type="button"
            class="stage-btn"
            :class="{ 'is-active': stage === opt.key }"
            @click="setStage(opt.key)"
          >
            {{ opt.label }}
          </button>
        </div>
        <n-select
          :value="exitReason"
          size="tiny"
          :options="exitReasonOptions"
          style="width: 116px"
          @update:value="setExitReason"
        />
        <n-select
          :value="triggeredSources"
          multiple
          clearable
          size="tiny"
          placeholder="触发来源(多选)"
          :options="triggerSourceOptions"
          :max-tag-count="1"
          :consistent-menu-width="false"
          style="width: 184px"
          @update:value="setTriggeredSources"
        />
        <button
          v-if="triggeredSources.length >= 2"
          type="button"
          class="match-mode-btn"
          :class="{ 'is-and': triggeredMatchAll }"
          :title="triggeredMatchAll ? '当前：交集（所有已选来源均需触发）— 点击切换为并集' : '当前：并集（任一已选来源触发即可）— 点击切换为交集'"
          @click="toggleTriggeredMatchAll"
        >
          {{ triggeredMatchAll ? '交集' : '并集' }}
        </button>
        <span class="count rv-num">{{ published.browserLoading ? '…' : published.browserTotal.toLocaleString() }} 条</span>
        <span class="sub rv-num">{{ metricLabel }} · 已评 {{ published.browserScored }} / 待评 {{ published.browserUnscored }}</span>
      </div>
      <div class="head-right">
        <n-button
          size="tiny"
          :type="showInstanceSummary ? 'primary' : 'default'"
          secondary
          title="展开/收起当前筛选下的各实盘实例聚合表现"
          @click="showInstanceSummary = !showInstanceSummary"
        >
          <template #icon><n-icon :component="Columns" /></template>
          实例表现
        </n-button>
        <n-popover v-if="instances.knownInstances.length > 1" trigger="click" placement="bottom-end" :width="260">
          <template #trigger>
            <n-button size="tiny" secondary title="自定义实盘实例列的固定显示顺序">
              <template #icon><n-icon :component="ArrowsSort" /></template>
              实例顺序
            </n-button>
          </template>
          <div class="inst-order-pop">
            <div class="inst-order-head">
              <span>固定实例顺序</span>
              <n-button
                v-if="instances.instanceOrder.length"
                size="tiny"
                text
                type="primary"
                @click="instances.resetInstanceOrder()"
              >
                恢复默认
              </n-button>
            </div>
            <div class="inst-order-list">
              <div
                v-for="(item, idx) in instances.knownInstances"
                :key="item.instance_id"
                class="inst-order-row"
              >
                <span class="inst-order-name" :title="`${item.instance_name} (${item.strategy_id})`">
                  {{ item.instance_name || item.instance_id }}
                </span>
                <span class="inst-order-strat">{{ item.strategy_id }}</span>
                <div class="inst-order-btns">
                  <n-button size="tiny" quaternary :disabled="idx === 0" @click="moveInstance(idx, -1)">
                    <template #icon><n-icon :component="ArrowUp" /></template>
                  </n-button>
                  <n-button
                    size="tiny"
                    quaternary
                    :disabled="idx === instances.knownInstances.length - 1"
                    @click="moveInstance(idx, 1)"
                  >
                    <template #icon><n-icon :component="ArrowDown" /></template>
                  </n-button>
                </div>
              </div>
            </div>
          </div>
        </n-popover>
        <n-button size="tiny" secondary :loading="exporting" :disabled="!published.browserTotal" @click="exportCsv">
          <template #icon><n-icon :component="Download" /></template>
          导出 CSV
        </n-button>
        <n-button v-if="published.browserRows.length" size="tiny" secondary type="primary" @click="openChart(published.browserRows[0])">
          复盘K线 →
        </n-button>
      </div>
    </div>

    <ReviewInstanceSummaryCards
      v-if="showInstanceSummary"
      :instances="orderedSummaryInstances"
      :total-signals="summaryTotalSignals"
      :scope="instanceScope"
      :loading="instances.summaryLoading"
      :available="instances.summary?.available ?? true"
      :error="instances.summaryError"
      :generated-at="instances.summary?.generated_at ?? ''"
      :selected="selectedInstance"
      @select="selectedInstance = $event"
      @update:scope="instanceScope = $event"
    />

    <div class="table-body rv-card">
      <n-data-table
        :columns="columns"
        :data="published.browserRows"
        :row-key="(row: ReviewSummary) => row.event_id"
        :row-props="rowProps"
        :loading="published.browserLoading"
        :bordered="false"
        :single-line="false"
        :scroll-x="1442"
        flex-height
        size="small"
        class="table"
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
      <span class="hint">点击任意行打开右侧生命周期与成本拆解抽屉 · 翻页直接读取内存快照</span>
      <n-pagination
        size="small"
        :disabled="published.browserLoading"
        :page="published.browserPage"
        :page-size="published.browserPageSize"
        :item-count="published.browserTotal"
        :page-sizes="[50, 100, 150]"
        show-size-picker
        :page-slot="5"
        @update:page="changePage"
        @update:page-size="changeSize"
      />
    </div>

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
  gap: 10px;
  flex-wrap: wrap;
}
.head-left {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.stage-switch {
  display: inline-flex;
  align-items: center;
  background: var(--rv-bg-subtle);
  border: 1px solid var(--rv-border);
  border-radius: 4px;
  padding: 2px;
  gap: 2px;
}
.stage-btn {
  border: 0;
  background: transparent;
  color: var(--rv-text-3);
  font-size: 11px;
  font-weight: 500;
  padding: 2px 8px;
  border-radius: 3px;
  cursor: pointer;
  transition: all 0.12s ease;
}
.stage-btn:hover {
  color: var(--rv-text);
}
.stage-btn.is-active {
  background: #ffffff;
  color: var(--rv-primary);
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.06);
}
.match-mode-btn {
  border: 1px solid var(--rv-border);
  background: #ffffff;
  color: var(--rv-text-2);
  font-size: 11px;
  font-weight: 600;
  height: 22px;
  padding: 0 7px;
  border-radius: 4px;
  cursor: pointer;
}
.match-mode-btn.is-and {
  border-color: var(--rv-primary-border);
  background: var(--rv-primary-weak);
  color: var(--rv-primary);
}
.count {
  color: var(--rv-text);
  font-weight: 700;
  font-size: 12px;
}
.sub {
  color: var(--rv-text-3);
  font-size: 11px;
}
.head-right {
  display: flex;
  align-items: center;
  gap: 6px;
}
.hint {
  font-size: 11px;
  color: var(--rv-text-3);
}
.table-body {
  flex: 1;
  min-height: 0;
  overflow: hidden;
}
.table {
  height: 100%;
}
:deep(.n-data-table) {
  --n-th-color: #f8fafc;
  --n-th-text-color: #475569;
  --n-td-text-color: #0f172a;
  --n-border-color: #e2e8f0;
  font-size: 13px;
}
:deep(.n-data-table-th) {
  font-size: 12px;
  font-weight: 600;
  padding: 7px 9px;
}
:deep(.n-data-table-td) {
  min-height: 38px;
  padding: 6px 9px;
}
:deep(.id-cell) {
  font-size: 12px;
  white-space: nowrap;
}
:deep(.time) {
  color: var(--rv-text-2);
  white-space: nowrap;
  font-size: 12.5px;
}
:deep(.sym-cell) {
  display: inline-flex;
  align-items: baseline;
  gap: 4px;
  max-width: 100%;
  overflow: hidden;
}
:deep(.sym) {
  font-weight: 700;
  color: var(--rv-text);
  font-size: 13px;
}
:deep(.sym-name) {
  font-size: 11px;
  color: var(--rv-text-2);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
:deep(.price-cell) {
  font-size: 12.5px;
  color: var(--rv-text-2);
  white-space: nowrap;
}
:deep(.fw600) {
  font-weight: 600;
}
:deep(.dir) {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 20px;
  border-radius: 3px;
  font-size: 12px;
  font-weight: 600;
}
:deep(.dir-neutral) {
  color: var(--rv-text-2);
  background: var(--rv-bg-subtle);
  border: 1px solid var(--rv-border);
}
:deep(.score) {
  font-weight: 600;
}
:deep(.score-high) {
  color: var(--rv-primary);
}
:deep(.n-data-table-tr:hover td) {
  background: #eff6ff !important;
}
.table-foot {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 2px 2px 0;
}
.inst-order-pop {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.inst-order-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12px;
  font-weight: 700;
  color: #0f172a;
  padding-bottom: 6px;
  border-bottom: 1px solid #e2e8f0;
}
.inst-order-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 260px;
  overflow: auto;
}
.inst-order-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 6px;
  border-radius: 4px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  font-size: 12px;
}
.inst-order-name {
  font-weight: 600;
  color: #0f172a;
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.inst-order-strat {
  font-size: 11px;
  color: #64748b;
}
.inst-order-btns {
  display: inline-flex;
  align-items: center;
}
</style>
