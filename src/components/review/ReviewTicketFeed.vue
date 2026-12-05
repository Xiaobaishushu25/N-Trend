<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import {
  NButton,
  NEmpty,
  NIcon,
  NPagination,
  NRadioButton,
  NRadioGroup,
  NSelect,
  NSpin,
} from 'naive-ui'
import { ChartLine, Download, Refresh } from '@vicons/tabler'
import { api } from '../../services/api'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { useSymbolsStore } from '../../stores/symbols'
import type { ReviewSummary } from '../../types/review'
import { fmtAmount, fmtCount, fmtNumber, fmtPct, fmtR, pnlTone } from '../../utils/format'
import { publishedScore, reviewState } from '../../utils/reviewPresentation'
import { reviewScoreOptions } from '../../utils/reviewFilters'
import { openReviewChartWindow } from '../../utils/openReviewChartWindow'
import { notify } from '../../utils/notify'
import ReviewDetailDrawer from './ReviewDetailDrawer.vue'

const published = usePublishedReviewStore()
const symbolsStore = useSymbolsStore()
const selected = ref<ReviewSummary | null>(null)
const showDetail = ref(false)
const exporting = ref(false)
/** 复盘结算固定一手；金额展示可按 N 手线性估算，R 不随手数变化。 */
const displayLots = ref(1)
const lotOptions = [1, 2, 5, 10].map((value) => ({ label: `${value} 手`, value }))

const LEVEL_LABELS: Record<string, string> = { fine: '精细', large: '较大', box: '箱体' }

const stage = computed(() => {
  const states = published.browserFilters.states ?? []
  if (states.length === 1 && states[0] === 'open') return 'open'
  if (states.length === 1 && states[0] === 'closed') return 'closed'
  if (states.length === 1 && states[0] === 'pending') return 'staged'
  return 'all'
})

const symbolNames = computed(() => {
  const map = new Map<string, string>()
  for (const item of symbolsStore.symbols) {
    map.set(item.code, item.name && item.name !== item.code ? item.name : item.code)
  }
  return map
})

const metric = computed(() => published.browserFilters.qualityMetric || 'quality_v2')
const metricDigits = computed(() => (metric.value === 'old' ? 1 : 0))
const metricLabel = computed(
  () => reviewScoreOptions.find((item) => item.value === metric.value)?.label || '评分',
)

const overviewMetrics = computed(() => published.overview?.metrics ?? {})
const overviewCounts = computed(() => published.overview?.counts ?? {})
const num = (key: string) => overviewMetrics.value[key]?.value ?? null
const cnt = (key: string) => overviewCounts.value[key] ?? 0

const kpi = computed(() => [
  { label: '已结算', value: fmtCount(cnt('settled')), tone: 'flat' as const },
  { label: '胜率', value: fmtPct(num('win_rate_net_r')), tone: 'flat' as const },
  { label: '累计净R', value: fmtR(num('total_net_r')), tone: pnlTone(num('total_net_r')) },
  {
    label: displayLots.value > 1 ? `累计净金额 · ${displayLots.value} 手估算` : '累计净金额',
    value: fmtAmount(scaled(num('total_net_amount')), 0),
    tone: pnlTone(scaled(num('total_net_amount'))),
  },
  { label: '盈亏比', value: fmtNumber(num('payoff_net_r'), 2), tone: 'flat' as const },
  { label: '平均持仓', value: num('avg_bars_held') == null ? '—' : `${fmtNumber(num('avg_bars_held'), 1)} K`, tone: 'flat' as const },
])

function scaled(value: number | null | undefined): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value)) return null
  return value * displayLots.value
}

const exitReason = computed(() => published.browserFilters.exitReasons?.[0] ?? '')
const exitReasonOptions = computed(() => [
  { label: '全部平仓原因', value: '' },
  ...Object.entries(published.metadata?.exit_reasons ?? {}).map(([value, label]) => ({ label, value })),
])

const emptyMessage = computed(() => {
  if (published.browserError) return published.browserError
  if (stage.value === 'staged') return '当前快照没有等待触发的预审信号'
  if (stage.value === 'open') return '当前快照没有持仓中的信号'
  if (stage.value === 'closed') return '当前筛选条件下没有已平仓信号'
  return '当前筛选条件下暂无已开仓或已平仓信号'
})

function price(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return '—'
  return Number.isInteger(value) ? value.toFixed(0) : value.toFixed(1)
}

function symbolName(symbol: string): string {
  return symbolNames.value.get(symbol) || ''
}

function scoreText(row: ReviewSummary): string {
  const value = publishedScore(row, metric.value)
  return value == null ? '—' : fmtNumber(value, metricDigits.value)
}

function statusTone(row: ReviewSummary): 'up' | 'down' | 'flat' | 'open' | 'pending' {
  if (row.state === 'closed') return pnlTone(row.net_amount ?? row.net_r)
  if (row.state === 'open') return 'open'
  return 'pending'
}

function stageLabel(row: ReviewSummary): string {
  if (row.state === 'closed') return '已平仓'
  if (row.state === 'open') return '持仓中'
  if (row.state === 'pending') return '待触发'
  return reviewState(row).text
}

function exitLabel(row: ReviewSummary): string {
  const reason = row.exit_reason || row.terminal_reason || ''
  return (
    published.metadata?.exit_reasons?.[reason] ??
    published.metadata?.terminal_reasons?.[reason] ??
    reviewState(row).text
  )
}

async function setStage(value: string | number) {
  const next = String(value)
  if (next === stage.value) return
  const states =
    next === 'open'
      ? ['open']
      : next === 'closed'
        ? ['closed']
        : next === 'staged'
          ? ['pending']
          : ['open', 'closed']
  published.updateBrowserFilterDraft({
    states,
    outcomes: [],
    outcome: null,
    exitReasons: [],
    terminalReasons: [],
  })
  await published.loadReviewPage()
}

async function setExitReason(value: string) {
  published.updateBrowserFilterDraft({ exitReasons: value ? [value] : [] })
  await published.loadReviewPage()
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

async function reload() {
  await published.loadReviewPage(!!published.currentSnapshotId)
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
      metric: metric.value,
    })
  } catch (error) {
    notify.error(`打开独立复盘图表失败：${error}`)
  }
}

function openDetail(row: ReviewSummary) {
  selected.value = row
  showDetail.value = true
}

function csvCell(value: unknown): string {
  if (value == null) return ''
  const text = String(value)
  return /[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text
}

/** 导出当前快照的全部匹配信号；分页 500 条读取，避免一次性占用内存。 */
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
    const header = [
      'event_id',
      'symbol',
      'direction',
      'state',
      'exit_reason',
      'warning_ts',
      'entry_ts',
      'exit_ts',
      'entry_price',
      'exit_price',
      'plan_entry',
      'plan_stop',
      'plan_target',
      'risk_points',
      'net_r',
      'net_amount',
      'display_lots',
      'net_amount_display',
      'gross_r',
      'bars_held',
      'wait_bars',
      'mfe_r',
      'mae_r',
      'quality_v2',
      'old_score',
      'result_version',
    ]
    const lines = rows.map((row) =>
      [
        row.event_id,
        row.symbol,
        row.direction,
        row.state,
        row.exit_reason || row.terminal_reason || '',
        row.warning_ts,
        row.entry_ts,
        row.exit_ts,
        row.entry_price,
        row.exit_price,
        row.plan.entry,
        row.plan.stop,
        row.plan.reference_target,
        row.risk_points,
        row.net_r,
        row.net_amount,
        displayLots.value,
        scaled(row.net_amount),
        row.gross_r,
        row.bars_held,
        row.wait_bars,
        row.mfe_r,
        row.mae_r,
        row.scores.quality_v2,
        row.scores.old,
        row.result_version,
      ]
        .map(csvCell)
        .join(','),
    )
    const csv = '\uFEFF' + [header.join(','), ...lines].join('\n')
    const blob = new Blob([csv], { type: 'text/csv;charset=utf-8;' })
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')
    link.href = url
    link.download = `ntrend_review_tickets_${new Date().toISOString().slice(0, 10)}.csv`
    document.body.appendChild(link)
    link.click()
    document.body.removeChild(link)
    URL.revokeObjectURL(url)
    notify.success(`已导出 ${rows.length} 条信号`)
  } catch (error) {
    notify.error(`导出失败：${error}`)
  } finally {
    exporting.value = false
  }
}

onMounted(async () => {
  if (!symbolsStore.symbols.length) void symbolsStore.load().catch(() => {})
  const filters = published.browserFilters
  const stageFiltered =
    !!filters.states?.length ||
    !!filters.outcomes?.length ||
    !!filters.outcome ||
    !!filters.terminalReasons?.length
  if (!stageFiltered) {
    // 原工作台「全部交易」只展示已入场与已平仓，避免未触发信号淹没票据流。
    published.updateBrowserFilterDraft({ states: ['open', 'closed'] })
    await published.loadReviewPage()
  } else if (!published.browserRows.length) {
    await published.loadReviewPage(!!published.currentSnapshotId)
  }
})
</script>

<template>
  <section class="ticket-feed">
    <div class="feed-head">
      <div class="head-left">
        <strong>交易票据</strong>
        <span class="count rv-num">{{ published.browserLoading ? '…' : fmtCount(published.browserTotal) }} 笔</span>
        <span class="sub">
          固定一手 · 1R止盈回放 · 含滑点与估算费用 · 与实例实际成交分开
          <template v-if="displayLots > 1"> · 金额按 {{ displayLots }} 手线性估算，R 不变</template>
        </span>
      </div>
      <div class="head-actions">
        <n-radio-group :value="stage" size="small" @update:value="setStage">
          <n-radio-button value="all">全部交易</n-radio-button>
          <n-radio-button value="open">持仓中</n-radio-button>
          <n-radio-button value="closed">已平仓</n-radio-button>
          <n-radio-button value="staged">待触发</n-radio-button>
        </n-radio-group>
        <n-select
          v-if="stage !== 'staged'"
          :value="exitReason"
          size="small"
          :options="exitReasonOptions"
          style="width: 150px"
          @update:value="setExitReason"
        />
        <n-select
          :value="displayLots"
          size="small"
          :options="lotOptions"
          style="width: 78px"
          title="复盘结算固定 1 手；这里只线性换算展示金额，R 不变"
          @update:value="(value: number) => (displayLots = value)"
        />
        <n-button size="small" quaternary :loading="published.browserLoading" @click="reload">
          <template #icon><n-icon :component="Refresh" /></template>
        </n-button>
        <n-button size="small" secondary type="primary" :loading="exporting" :disabled="!published.browserTotal" @click="exportCsv">
          <template #icon><n-icon :component="Download" /></template>
          导出 CSV
        </n-button>
      </div>
    </div>

    <div class="kpi-strip">
      <div v-for="item in kpi" :key="item.label" class="kpi-item">
        <span class="kpi-label">{{ item.label }}</span>
        <b class="kpi-value rv-num" :class="`rv-${item.tone}`">{{ item.value }}</b>
      </div>
      <div class="kpi-item kpi-stage">
        <span class="kpi-label">当前范围</span>
        <b class="kpi-value rv-num">持 {{ cnt('open') }} · 待 {{ cnt('pending') }}</b>
      </div>
    </div>

    <div class="feed-body">
      <div v-if="published.browserLoading && !published.browserRows.length" class="feed-state">
        <n-spin size="small" />
        <span>正在读取复盘快照…</span>
      </div>

      <div v-else-if="!published.browserRows.length" class="feed-state">
        <n-empty :description="emptyMessage">
          <template #extra>
            <n-button v-if="published.browserError" size="small" secondary type="primary" @click="reload">
              重试
            </n-button>
          </template>
        </n-empty>
      </div>

      <div v-else class="ticket-list">
        <article
          v-for="row in published.browserRows"
          :key="row.event_id"
          class="ticket"
          :class="`tone-${statusTone(row)}`"
        >
          <div class="t-head">
            <div class="t-id">
              <span class="t-symbol rv-num">{{ row.symbol }}</span>
              <span v-if="symbolName(row.symbol)" class="t-name">{{ symbolName(row.symbol) }}</span>
              <span class="t-dir" :class="row.direction === 'up' ? 'dir-up' : 'dir-down'">
                {{ row.direction === 'up' ? '多' : '空' }}
              </span>
              <span class="t-tag">{{ row.grade }} · {{ LEVEL_LABELS[row.level] || row.level }}</span>
              <span class="t-score rv-num" :title="metricLabel">评分 {{ scoreText(row) }}</span>
              <span class="t-state" :class="`st-${statusTone(row)}`">{{ stageLabel(row) }}</span>
            </div>
            <div class="t-pnl rv-num">
              <b :class="`rv-${statusTone(row)}`">{{ fmtR(row.net_r) }}</b>
              <span>{{ fmtAmount(scaled(row.net_amount), 0) }}</span>
            </div>
          </div>

          <div class="t-steps">
            <div class="t-step">
              <i class="t-node node-warn"></i>
              <div class="t-step-body">
                <div class="t-step-title">
                  预警拟定
                  <span class="t-time rv-num">{{ row.warning_ts }}</span>
                </div>
                <div class="t-step-desc rv-num">
                  计划入场 <b>{{ price(row.plan.entry) }}</b>
                  · 止损 <b>{{ price(row.plan.stop) }}</b>
                  · 参考目标 <b>{{ price(row.plan.reference_target) }}</b>
                  <template v-if="row.plan.risk != null"> · 风险 {{ fmtNumber(row.plan.risk, 1) }} 点</template>
                  <template v-if="row.plan.rr != null"> · 参考盈亏比 {{ fmtNumber(row.plan.rr, 2) }}</template>
                </div>
              </div>
            </div>

            <div v-if="row.state === 'pending'" class="t-step">
              <i class="t-node node-pending"></i>
              <div class="t-step-body">
                <div class="t-step-title">
                  等待触发
                  <span class="t-time rv-num">已等待 {{ row.wait_bars }} 根K</span>
                </div>
                <div class="t-step-desc">
                  价格突破 <b class="rv-num">{{ price(row.plan.entry) }}</b> 后按规则激活入场；未触发前不产生盈亏。
                </div>
              </div>
            </div>

            <div v-else-if="row.entry_ts" class="t-step">
              <i class="t-node node-entry"></i>
              <div class="t-step-body">
                <div class="t-step-title">
                  开仓执行
                  <span class="t-time rv-num">{{ row.entry_ts }}</span>
                </div>
                <div class="t-step-desc rv-num">
                  模拟成交 <b>{{ price(row.entry_price) }}</b>
                  · 等待 {{ row.wait_bars }} 根K后触发
                  <template v-if="row.risk_points != null"> · 初始风险 {{ fmtNumber(row.risk_points, 1) }} 点</template>
                  · 固定 1 手
                </div>
              </div>
            </div>

            <div v-else class="t-step">
              <i class="t-node node-blocked"></i>
              <div class="t-step-body">
                <div class="t-step-title">
                  未入场
                  <span class="t-time rv-num">{{ row.exit_ts || row.warning_ts }}</span>
                </div>
                <div class="t-step-desc">{{ exitLabel(row) }}</div>
              </div>
            </div>

            <div v-if="row.state === 'closed'" class="t-step">
              <i class="t-node" :class="statusTone(row) === 'up' ? 'node-win' : 'node-loss'"></i>
              <div class="t-step-body">
                <div class="t-step-title">
                  平仓归因
                  <span class="t-time rv-num">{{ row.exit_ts || '—' }}</span>
                </div>
                <div class="t-step-desc rv-num">
                  平仓 <b>{{ price(row.exit_price) }}</b>
                  · {{ exitLabel(row) }}
                  · 持仓 {{ row.bars_held }} 根K
                  <template v-if="row.mfe_r != null"> · MFE {{ fmtR(row.mfe_r) }}</template>
                  <template v-if="row.mae_r != null"> · MAE {{ fmtR(row.mae_r) }}</template>
                </div>
              </div>
            </div>

            <div v-else-if="row.state === 'open'" class="t-step">
              <i class="t-node node-open"></i>
              <div class="t-step-body">
                <div class="t-step-title">持仓跟踪</div>
                <div class="t-step-desc rv-num">
                  目标 <b>{{ price(row.plan.reference_target) }}</b>
                  · 保护止损 <b>{{ price(row.plan.stop) }}</b>
                  · 已持仓 {{ row.bars_held }} 根K
                  <template v-if="row.mfe_r != null"> · 最高浮盈 {{ fmtR(row.mfe_r) }}</template>
                </div>
              </div>
            </div>

            <div v-else-if="row.state !== 'pending'" class="t-step">
              <i class="t-node node-blocked"></i>
              <div class="t-step-body">
                <div class="t-step-title">终态</div>
                <div class="t-step-desc">{{ exitLabel(row) }}</div>
              </div>
            </div>
          </div>

          <div class="t-foot">
            <span class="t-meta rv-num">
              #{{ row.event_id }} · {{ row.result_version }}
              <template v-if="row.gross_r != null"> · 毛 {{ fmtR(row.gross_r) }}</template>
            </span>
            <div class="t-actions">
              <n-button size="tiny" quaternary @click="openChart(row)">
                <template #icon><n-icon :component="ChartLine" /></template>
                复盘K线
              </n-button>
              <n-button size="tiny" secondary type="primary" @click="openDetail(row)">全周期详情</n-button>
            </div>
          </div>
        </article>
      </div>
    </div>

    <div class="feed-foot">
      <span class="hint">翻页读取当前快照，不重新统计；切换阶段或平仓原因会重新查询</span>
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

    <ReviewDetailDrawer v-model:show="showDetail" :summary="selected" @open-chart="openChart" />
  </section>
</template>

<style scoped>
.ticket-feed {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 10px;
}
.feed-head {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 0 2px;
}
.head-left {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 12px;
  min-width: 0;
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
.head-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.kpi-strip {
  flex: none;
  display: flex;
  align-items: center;
  gap: 26px;
  padding: 8px 14px;
  background: #fff;
  border: 1px solid var(--rv-border);
  border-radius: var(--rv-radius-sm);
  overflow-x: auto;
}
.kpi-item {
  display: flex;
  flex-direction: column;
  gap: 1px;
  white-space: nowrap;
}
.kpi-label {
  font-size: 10px;
  color: var(--rv-text-3);
}
.kpi-value {
  font-size: 14px;
  font-weight: 650;
  color: var(--rv-text);
}
.kpi-stage {
  margin-left: auto;
}
.feed-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding-right: 2px;
}
.feed-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  min-height: 220px;
  color: var(--rv-text-3);
  font-size: 12px;
}
.ticket-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.ticket {
  background: #fff;
  border: 1px solid var(--rv-border);
  border-left: 3px solid var(--rv-border-strong);
  border-radius: 10px;
  padding: 10px 14px 9px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  transition: box-shadow 0.15s ease, border-color 0.15s ease;
}
.ticket:hover {
  border-color: var(--rv-border-strong);
  box-shadow: 0 3px 10px rgba(15, 23, 42, 0.05);
}
.ticket.tone-up {
  border-left-color: var(--rv-up);
}
.ticket.tone-down {
  border-left-color: var(--rv-down);
}
.ticket.tone-open {
  border-left-color: var(--rv-primary);
}
.ticket.tone-pending {
  border-left-color: var(--rv-warn);
}
.t-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.t-id {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}
.t-symbol {
  font-size: 14px;
  font-weight: 700;
  letter-spacing: 0.3px;
  color: var(--rv-text);
}
.t-name {
  font-size: 11px;
  color: var(--rv-text-3);
}
.t-dir {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 18px;
  border-radius: 4px;
  font-size: 10px;
  font-weight: 600;
}
.dir-up {
  color: var(--rv-up);
  background: var(--rv-up-weak);
}
.dir-down {
  color: var(--rv-down);
  background: var(--rv-down-weak);
}
.t-tag,
.t-score {
  font-size: 10px;
  color: var(--rv-text-2);
  background: #f4f6fa;
  border-radius: 4px;
  padding: 1px 6px;
}
.t-score {
  color: #0f5ecf;
  background: var(--rv-primary-weak);
}
.t-state {
  font-size: 10px;
  font-weight: 600;
  border-radius: 999px;
  padding: 1px 8px;
}
.t-state.st-up {
  color: var(--rv-up);
  background: var(--rv-up-weak);
}
.t-state.st-down {
  color: var(--rv-down);
  background: var(--rv-down-weak);
}
.t-state.st-open {
  color: #0f5ecf;
  background: var(--rv-primary-weak);
}
.t-state.st-pending {
  color: var(--rv-warn);
  background: var(--rv-warn-weak);
}
.t-state.st-flat {
  color: var(--rv-text-2);
  background: #f2f4f7;
}
.t-pnl {
  flex: none;
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.t-pnl b {
  font-size: 17px;
  line-height: 1;
}
.t-pnl span {
  font-size: 11px;
  color: var(--rv-text-3);
}
.t-steps {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding-left: 2px;
}
.t-step {
  display: flex;
  align-items: flex-start;
  gap: 8px;
}
.t-node {
  width: 6px;
  height: 6px;
  margin-top: 5px;
  border-radius: 50%;
  background: var(--rv-border-strong);
  flex: none;
}
.node-warn {
  background: var(--rv-warn);
}
.node-entry {
  background: var(--rv-primary);
}
.node-open {
  background: var(--rv-primary);
}
.node-pending {
  background: #b9c0cc;
}
.node-win {
  background: var(--rv-up);
}
.node-loss {
  background: var(--rv-down);
}
.node-blocked {
  background: #b9c0cc;
}
.t-step-body {
  min-width: 0;
}
.t-step-title {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 11px;
  font-weight: 600;
  color: var(--rv-text);
}
.t-time {
  font-size: 10px;
  font-weight: 400;
  color: var(--rv-text-3);
}
.t-step-desc {
  margin-top: 1px;
  font-size: 11px;
  line-height: 1.55;
  color: var(--rv-text-2);
}
.t-step-desc b {
  font-weight: 600;
  color: var(--rv-text);
}
.t-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding-top: 6px;
  border-top: 1px dashed #eef1f6;
}
.t-meta {
  font-size: 10px;
  color: var(--rv-text-3);
}
.t-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.feed-foot {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 2px 2px 0;
}
.hint {
  font-size: 10px;
  color: var(--rv-text-3);
}
</style>
