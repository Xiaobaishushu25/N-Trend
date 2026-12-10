<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { NButton, NSelect, NSpin } from 'naive-ui'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import { api } from '../../services/api'
import type { RecentOutcomeFilters } from '../../types'
import type { ReviewGroup, ReviewInstanceAggregate, ReviewStatistics } from '../../types/review'
import { fmtNumber, fmtPct, fmtR, pnlTone } from '../../utils/format'
import { instanceReasonLabel, instanceShortLabel } from '../../utils/instanceTrace'
import {
  DEFAULT_REVIEW_GROUPS,
  DRILLABLE_REVIEW_GROUPS,
  REVIEW_GROUP_DIMENSIONS,
  exitReasonRows,
  netRBands,
  reviewGroupDrill,
  reviewGroupLabel,
  sortReviewGroups,
} from '../../utils/reviewGroups'
import ReviewKpiCards from './ReviewKpiCards.vue'
import ReviewEquityChart from './ReviewEquityChart.vue'
import ReviewGroupTable from './ReviewGroupTable.vue'

const emit = defineEmits<{ (event: 'drill', patch: Partial<RecentOutcomeFilters>): void }>()

const published = usePublishedReviewStore()
const instances = useReviewInstancesStore()
const dimensions = REVIEW_GROUP_DIMENSIONS.map((item) => ({ ...item }))

const dimension = ref('symbol')
const distMode = ref<'exit' | 'block' | 'band'>('exit')
/** 视角随实例记忆：上次选中的实例（或基准回放）下次打开自动还原。 */
const selectedInstanceId = ref(instances.perspective)
const extraGroups = ref<Record<string, ReviewGroup[]>>({})
const extraLoading = ref(false)
const extraError = ref('')

const result = computed(() => published.result)
const activeInstance = computed(() =>
  selectedInstanceId.value
    ? sortedInstances.value.find((i) => i.instance_id === selectedInstanceId.value) ?? null
    : null,
)
const activeInstanceOverview = computed(() => {
  if (!selectedInstanceId.value || !published.currentSnapshotId) return null
  const key = `${published.currentSnapshotId}:${selectedInstanceId.value}:${dimension.value || ''}`
  return instances.overviews[key] ?? null
})
const statistics = computed<ReviewStatistics | null>(() =>
  selectedInstanceId.value
    ? activeInstanceOverview.value?.overview ?? null
    : result.value?.overview ?? null,
)
const activeEquity = computed(() =>
  selectedInstanceId.value
    ? activeInstanceOverview.value?.equity ?? []
    : result.value?.equity ?? [],
)
const activeSymbolGroups = computed(() =>
  selectedInstanceId.value
    ? activeInstanceOverview.value?.groups?.symbol ?? []
    : published.groups.symbol ?? [],
)
const activeTotal = computed(() =>
  selectedInstanceId.value
    ? activeInstanceOverview.value?.total_signals ?? activeInstance.value?.total ?? 0
    : result.value?.total ?? 0,
)
const loading = computed(() =>
  selectedInstanceId.value ? instances.overviewLoading : published.browserLoading,
)
const firstLoading = computed(() => published.browserLoading && !result.value)

/** 按用户自定义的实例顺序排列战绩榜 */
const sortedInstances = computed<ReviewInstanceAggregate[]>(() => {
  const list = instances.summary?.available ? instances.summary.instances : []
  const order = instances.instanceOrder
  const orderMap = order.length ? new Map(order.map((id, idx) => [id, idx])) : null
  return [...list].sort((a, b) => {
    if (orderMap) {
      const ia = orderMap.get(a.instance_id)
      const ib = orderMap.get(b.instance_id)
      if (ia != null && ib != null) return ia - ib
      if (ia != null) return -1
      if (ib != null) return 1
    }
    if (a.instance_id === 'default' && b.instance_id !== 'default') return -1
    if (b.instance_id === 'default' && a.instance_id !== 'default') return 1
    return (a.instance_name || a.instance_id).localeCompare(b.instance_name || b.instance_id, 'zh-CN')
  })
})

function topReasons(item: ReviewInstanceAggregate): string[] {
  return Object.entries(item.reason_counts)
    .filter(([code, count]) => count > 0 && code !== 'opened' && code !== 'holding')
    .sort((a, b) => b[1] - a[1])
    .slice(0, 2)
    .map(([code, count]) => `${instanceReasonLabel(code)} ${count}`)
}

const blockRows = computed(() => {
  const counts = new Map<string, number>()
  for (const inst of sortedInstances.value) {
    for (const [code, cnt] of Object.entries(inst.reason_counts)) {
      if (cnt > 0 && code !== 'opened' && code !== 'holding') {
        counts.set(code, (counts.get(code) ?? 0) + cnt)
      }
    }
  }
  const list = [...counts.entries()]
    .map(([code, count]) => ({ code, label: instanceReasonLabel(code), count }))
    .sort((a, b) => b.count - a.count)
    .slice(0, 6)
  const total = list.reduce((s, x) => s + x.count, 0)
  return list.map((x) => ({ ...x, share: total ? x.count / total : 0 }))
})
const blockMax = computed(() => Math.max(1, ...blockRows.value.map((r) => r.count)))

const ORDERED_DIMENSIONS = new Set(['score_band', 'hour', 'exit_reason', 'direction'])
const rows = computed<ReviewGroup[]>(() => {
  if (selectedInstanceId.value) {
    const source = activeInstanceOverview.value?.groups?.[dimension.value] ?? []
    return ORDERED_DIMENSIONS.has(dimension.value) ? source : sortReviewGroups(source)
  }
  if (!result.value) return []
  const source = published.groups[dimension.value] ?? extraGroups.value[dimension.value] ?? []
  return ORDERED_DIMENSIONS.has(dimension.value) ? source : sortReviewGroups(source)
})
const tableLoading = computed(() =>
  selectedInstanceId.value ? instances.overviewLoading : loading.value || extraLoading.value,
)
const canDrill = computed(() => DRILLABLE_REVIEW_GROUPS.has(dimension.value))

function groupLabel(row: ReviewGroup) {
  return reviewGroupLabel(dimension.value, row.key[0] ?? '', {
    exit: published.metadata?.exit_reasons,
    terminal: published.metadata?.terminal_reasons,
  })
}

const bands = computed(() =>
  netRBands(statistics.value?.net_r_histogram ?? statistics.value?.gross_r_histogram),
)
const bandMax = computed(() => Math.max(1, ...bands.value.map((band) => band.count)))
const bandTotal = computed(() => bands.value.reduce((sum, band) => sum + band.count, 0))
const usingGross = computed(() => !statistics.value?.net_r_histogram && !!statistics.value?.gross_r_histogram)

const exitRows = computed(() => {
  const source = selectedInstanceId.value
    ? activeInstanceOverview.value?.groups?.exit_reason
    : published.groups.exit_reason
  return exitReasonRows(source, published.metadata?.exit_reasons)
})
const exitTotal = computed(() => exitRows.value.reduce((sum, row) => sum + row.count, 0))
const exitMax = computed(() => Math.max(1, ...exitRows.value.map((row) => row.count)))
const showExit = computed(() => exitRows.value.length > 0)

const expectancy = computed(() => {
  const avg = statistics.value?.metrics.avg_net_r?.value
  const win = statistics.value?.metrics.win_rate_net_r?.value
  const payoff = statistics.value?.metrics.payoff_net_r?.value
  if (avg == null || win == null || payoff == null || payoff <= 0) return null
  const breakeven = 1 / (1 + payoff)
  return avg < 0 && win < breakeven ? { avg, win, payoff, breakeven } : null
})
const expectancyText = computed(() => {
  if (selectedInstanceId.value) return ''
  const value = expectancy.value
  if (!value) return ''
  return `基准回放（固定1R止盈上限）负期望：均 ${fmtR(value.avg)}/笔；胜率 ${fmtPct(value.win)} 低于盈亏比 ${fmtNumber(value.payoff, 2)} 所需的 ${fmtPct(value.breakeven)}。请结合上方实盘战绩与品种贡献评估实际表现。`
})

watch(
  [selectedInstanceId, dimension, () => published.currentSnapshotId],
  ([instId, dim, snapshot]) => {
    if (instId && snapshot) {
      void instances.loadOverview(snapshot, instId, dim)
    }
  },
  { immediate: true },
)

function selectPerspective(instanceId: string) {
  selectedInstanceId.value = selectedInstanceId.value === instanceId ? '' : instanceId
}

watch(selectedInstanceId, (instanceId) => instances.setPerspective(instanceId))

/** 存储里记着的实例可能已被删除：实例榜加载后校验一次，不存在就退回基准回放。 */
watch(
  () => instances.summary,
  (summary) => {
    if (!summary?.available || !summary.instances.length) return
    const saved = selectedInstanceId.value
    if (saved && !summary.instances.some((item) => item.instance_id === saved)) {
      selectedInstanceId.value = ''
    }
  },
  { immediate: true },
)

watch(
  () => published.currentSnapshotId,
  (snapshot) => {
    if (snapshot) {
      void instances.loadSummary(snapshot)
    }
  },
  { immediate: true },
)

watch(
  [dimension, () => published.currentSnapshotId],
  async ([value, snapshot], previous) => {
    if (previous && previous[1] !== snapshot) extraGroups.value = {}
    if (!snapshot || DEFAULT_REVIEW_GROUPS.has(value) || extraGroups.value[value]) return
    extraLoading.value = true
    extraError.value = ''
    try {
      const response = await api.reviewAggregate({ snapshot_id: snapshot, dimensions: [value] })
      extraGroups.value = { ...extraGroups.value, [value]: response.groups }
    } catch (error) {
      extraError.value = String(error)
    } finally {
      extraLoading.value = false
    }
  },
  { immediate: true },
)

function drill(group: ReviewGroup) {
  if (!canDrill.value) return
  const patch = reviewGroupDrill(dimension.value, group.key[0] ?? '')
  if (patch) emit('drill', patch)
}
</script>

<template>
  <div class="overview">
    <div v-if="published.browserError" class="rv-error">
      <span>{{ published.browserError }}</span>
      <n-button size="tiny" secondary @click="published.loadReviewPage()">重试</n-button>
    </div>

    <n-spin :show="firstLoading">
      <div class="overview-body" :class="{ 'overview-placeholder': !result && !loading }">
        <!-- 1. 实盘实例战绩榜（支持点击切换下方总览视角） -->
        <section v-if="sortedInstances.length || instances.summaryLoading" class="rv-card inst-board">
          <div class="rv-card-head">
            <div class="inst-head-left">
              <span class="rv-card-title">实盘实例战绩榜</span>
              <span class="rv-card-sub rv-num">
                {{ instances.summary?.total_signals ? `当前筛选 ${fmtNumber(instances.summary.total_signals, 0)} 个信号 · 点击实例卡片可切换下方总览视角` : '正在加载实例聚合…' }}
              </span>
            </div>
            <div class="inst-head-actions">
              <button
                type="button"
                class="perspective-btn"
                :class="{ 'is-active': !selectedInstanceId }"
                @click="selectedInstanceId = ''"
              >
                基准回放视角
              </button>
              <n-button size="tiny" quaternary @click="emit('drill', {})">查看信号与实例明细 →</n-button>
            </div>
          </div>
          <div class="inst-grid" :class="{ 'rv-loading': instances.summaryLoading && !sortedInstances.length }">
            <button
              v-for="item in sortedInstances"
              :key="item.instance_id"
              type="button"
              class="inst-card"
              :class="[
                `tone-${pnlTone(item.total_r)}`,
                { 'is-selected': selectedInstanceId === item.instance_id },
              ]"
              @click="selectPerspective(item.instance_id)"
            >
              <div class="ic-top">
                <span class="ic-badge">{{ instanceShortLabel(item) }}</span>
                <span class="ic-name">{{ item.instance_name }}</span>
                <span class="ic-strat">{{ item.strategy_id }}</span>
                <span class="ic-total rv-num" :class="`rv-${pnlTone(item.total_r)}`">
                  {{ fmtR(item.total_r) }}
                </span>
              </div>
              <div class="ic-stats rv-num">
                <span>开仓 <b>{{ item.opened + item.holding }}</b>/{{ item.total }} ({{ fmtPct(item.opened_rate) }})</span>
                <span>胜率 <b>{{ fmtPct(item.win_rate) }}</b></span>
                <span>均R <b :class="`rv-${pnlTone(item.avg_r)}`">{{ fmtR(item.avg_r) }}</b></span>
              </div>
              <div class="ic-reasons">
                <span v-for="r in topReasons(item)" :key="r" class="ic-reason-tag">{{ r }}</span>
                <span v-if="!topReasons(item).length" class="ic-reason-empty">无主要拦截</span>
              </div>
            </button>
          </div>
        </section>

        <!-- 2. 当前视角 KPI 条 -->
        <div v-if="activeInstance" class="perspective-banner">
          <span class="pb-tag">当前视角：{{ activeInstance.instance_name }} ({{ activeInstance.strategy_id }})</span>
          <span class="pb-sub">下方 KPI、品种贡献、权益曲线与多维透视均已切换为该实盘实例的真实成交数据</span>
          <button type="button" class="pb-reset" @click="selectedInstanceId = ''">切回基准回放</button>
        </div>
        <ReviewKpiCards :statistics="statistics" :total="activeTotal" :loading="loading" />

        <div v-if="expectancyText" class="overview-diagnosis">
          <span class="diag-dot" />
          <span>{{ expectancyText }}</span>
        </div>

        <!-- 3. 主分析区：左（品种贡献/月度/基准曲线）右（出场/拦截/分布） -->
        <div class="overview-main">
          <section class="rv-card equity-card">
            <ReviewEquityChart
              :points="activeEquity"
              :symbol-groups="activeSymbolGroups"
              :is-instance="!!selectedInstanceId"
              :loading="loading"
            />
          </section>

          <section class="rv-card dist-card">
            <div class="rv-card-head">
              <div>
                <span class="rv-card-title">
                  {{ distMode === 'exit' && showExit ? '出场结构' : distMode === 'block' ? '实盘拦截归因' : usingGross ? '毛R分布' : '净R分布' }}
                </span>
                <span class="rv-card-sub rv-num">
                  {{ distMode === 'exit' && showExit ? `${exitTotal} 笔` : distMode === 'block' ? '全实例累计' : `${bandTotal} 笔` }}
                </span>
              </div>
              <div class="dist-switch">
                <button v-if="showExit" type="button" class="dist-btn" :class="{ 'is-active': distMode === 'exit' }" @click="distMode = 'exit'">出场</button>
                <button v-if="blockRows.length" type="button" class="dist-btn" :class="{ 'is-active': distMode === 'block' }" @click="distMode = 'block'">拦截</button>
                <button type="button" class="dist-btn" :class="{ 'is-active': distMode === 'band' }" @click="distMode = 'band'">分布</button>
              </div>
            </div>

            <div v-if="distMode === 'exit' && showExit" class="dist-body">
              <div
                v-for="row in exitRows"
                :key="row.key"
                class="dist-row"
                :title="`${row.desc || row.label} · ${row.count} 笔 (${fmtPct(row.share, 0)}) · 均值 ${fmtR(row.avgR)}`"
              >
                <span class="dist-label">{{ row.label }}</span>
                <div class="dist-track">
                  <div
                    class="dist-bar"
                    :class="`dist-${row.tone}`"
                    :style="{ width: `${row.count ? Math.max(2, (row.count / exitMax) * 100) : 0}%` }"
                  />
                </div>
                <span class="dist-count rv-num">{{ row.count }}</span>
                <span class="dist-share rv-num" :class="`rv-${row.rTone}`">{{ fmtR(row.avgR) }}</span>
              </div>
            </div>

            <div v-else-if="distMode === 'block'" class="dist-body">
              <div
                v-for="row in blockRows"
                :key="row.code"
                class="dist-row dist-row-wide"
                :title="`${row.label} · 拦截 ${row.count} 次 (${fmtPct(row.share, 0)})`"
              >
                <span class="dist-label">{{ row.label }}</span>
                <div class="dist-track">
                  <div
                    class="dist-bar dist-primary"
                    :style="{ width: `${row.count ? Math.max(2, (row.count / blockMax) * 100) : 0}%` }"
                  />
                </div>
                <span class="dist-count rv-num">{{ row.count }}</span>
                <span class="dist-share rv-num">{{ fmtPct(row.share, 0) }}</span>
              </div>
              <div v-if="!blockRows.length" class="rv-empty">暂无实盘拦截统计</div>
            </div>

            <div v-else class="dist-body">
              <div v-for="band in bands" :key="band.key" class="dist-row">
                <span class="dist-label">{{ band.label }}</span>
                <div class="dist-track">
                  <div
                    class="dist-bar"
                    :class="`dist-${band.tone}`"
                    :style="{ width: `${band.count ? Math.max(2, (band.count / bandMax) * 100) : 0}%` }"
                  />
                </div>
                <span class="dist-count rv-num">{{ band.count }}</span>
                <span class="dist-share rv-num">{{ band.count ? fmtPct(band.share, 0) : '—' }}</span>
              </div>
              <div v-if="!bandTotal" class="rv-empty">{{ loading ? '正在统计分布…' : '暂无已结算样本' }}</div>
            </div>
          </section>
        </div>

        <!-- 4. 多维归因透视表（默认按品种） -->
        <section class="rv-card groups-card">
          <div class="rv-card-head">
            <div>
              <span class="rv-card-title">多维归因透视</span>
              <span class="rv-card-sub">点击任意行下钻至信号与票据明细</span>
            </div>
            <n-select
              v-model:value="dimension"
              size="tiny"
              :options="dimensions"
              style="width: 132px"
              :consistent-menu-width="false"
            />
          </div>
          <div class="groups-body">
            <div v-if="extraError" class="rv-error">{{ extraError }}</div>
            <ReviewGroupTable
              :rows="rows"
              :total="result?.total ?? 0"
              :loading="tableLoading"
              :clickable="canDrill"
              :label="groupLabel"
              @drill="drill"
            />
          </div>
        </section>

        <div v-if="!result && !loading" class="overview-empty">
          尚未生成复盘数据。后台回填完成后会自动出现；也可以在右上角执行「全量重建」。
        </div>
      </div>
    </n-spin>
  </div>
</template>

<style scoped>
.overview {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 0;
}
.overview-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.overview-placeholder {
  opacity: 0.6;
}
.inst-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
  gap: 8px;
  padding: 10px 12px;
}
.inst-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border: 1px solid var(--rv-border);
  border-top: 2px solid var(--rv-border-strong);
  border-radius: var(--rv-radius-sm);
  background: var(--rv-bg);
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s ease, background 0.15s ease;
}
.inst-card:hover {
  background: #ffffff;
  border-color: var(--rv-primary-border);
}
.inst-card.tone-up {
  border-top-color: var(--rv-up);
}
.inst-card.tone-down {
  border-top-color: var(--rv-down);
}
.inst-card.is-selected {
  background: #eff6ff;
  border-color: #3b82f6;
  box-shadow: 0 0 0 1px rgba(59, 130, 246, 0.25);
}
.inst-head-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}
.perspective-btn {
  border: 1px solid var(--rv-border);
  background: #ffffff;
  color: var(--rv-text-2);
  font-size: 11px;
  font-weight: 500;
  padding: 2px 8px;
  border-radius: 4px;
  cursor: pointer;
}
.perspective-btn.is-active {
  border-color: var(--rv-primary-border);
  background: var(--rv-primary-weak);
  color: var(--rv-primary);
  font-weight: 600;
}
.perspective-banner {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  border-radius: var(--rv-radius-sm);
  border: 1px solid var(--rv-primary-border);
  background: var(--rv-primary-weak);
  font-size: 11.5px;
}
.pb-tag {
  font-weight: 700;
  color: var(--rv-primary);
}
.pb-sub {
  color: var(--rv-text-2);
}
.pb-reset {
  margin-left: auto;
  border: 1px solid var(--rv-primary-border);
  background: #ffffff;
  color: var(--rv-primary);
  font-size: 11px;
  font-weight: 600;
  padding: 1px 8px;
  border-radius: 4px;
  cursor: pointer;
}
.ic-top {
  display: flex;
  align-items: center;
  gap: 6px;
}
.ic-badge {
  font-size: 10.5px;
  font-weight: 700;
  color: var(--rv-primary);
  background: var(--rv-primary-weak);
  border: 1px solid var(--rv-primary-border);
  padding: 0 5px;
  border-radius: 3px;
  line-height: 18px;
}
.ic-name {
  font-size: 12px;
  font-weight: 700;
  color: var(--rv-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ic-strat {
  font-size: 11px;
  color: var(--rv-text-3);
}
.ic-total {
  margin-left: auto;
  font-size: 14px;
  font-weight: 700;
}
.ic-stats {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 11px;
  color: var(--rv-text-2);
}
.ic-stats b {
  font-weight: 600;
  color: var(--rv-text);
}
.ic-reasons {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}
.ic-reason-tag {
  font-size: 10.5px;
  color: var(--rv-text-3);
  background: #ffffff;
  border: 1px solid var(--rv-border);
  padding: 0 5px;
  border-radius: 3px;
  line-height: 17px;
}
.ic-reason-empty {
  font-size: 10.5px;
  color: var(--rv-text-4);
}
.overview-diagnosis {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 10px;
  border: 1px solid var(--rv-warn-border);
  border-left: 3px solid var(--rv-warn);
  border-radius: var(--rv-radius-sm);
  background: var(--rv-warn-weak);
  color: var(--rv-warn);
  font-size: 11px;
  line-height: 1.45;
}
.diag-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--rv-warn);
  flex: none;
}
.overview-main {
  display: grid;
  grid-template-columns: minmax(0, 1.8fr) minmax(280px, 1fr);
  gap: 10px;
  align-items: stretch;
}
@media (max-width: 1080px) {
  .overview-main {
    grid-template-columns: minmax(0, 1fr);
  }
}
.equity-card,
.dist-card,
.groups-card,
.inst-board {
  min-width: 0;
}
.dist-switch {
  display: inline-flex;
  background: var(--rv-bg-subtle);
  border: 1px solid var(--rv-border);
  border-radius: 4px;
  padding: 1px;
}
.dist-btn {
  border: 0;
  background: transparent;
  color: var(--rv-text-3);
  font-size: 11px;
  padding: 1px 7px;
  border-radius: 3px;
  cursor: pointer;
}
.dist-btn.is-active {
  background: #ffffff;
  color: var(--rv-primary);
  font-weight: 600;
}
.dist-body {
  padding: 10px 12px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dist-row {
  display: grid;
  grid-template-columns: 76px minmax(0, 1fr) 40px 52px;
  align-items: center;
  gap: 8px;
  font-size: 11.5px;
}
.dist-row-wide {
  grid-template-columns: 96px minmax(0, 1fr) 40px 44px;
}
.dist-label {
  color: var(--rv-text-2);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.dist-track {
  height: 7px;
  border-radius: 3px;
  background: var(--rv-bg-subtle);
  overflow: hidden;
}
.dist-bar {
  height: 100%;
  border-radius: 3px;
  transition: width 0.25s ease;
}
.dist-up {
  background: var(--rv-up);
  opacity: 0.82;
}
.dist-down {
  background: var(--rv-down);
  opacity: 0.82;
}
.dist-primary {
  background: var(--rv-primary);
  opacity: 0.78;
}
.dist-flat {
  background: var(--rv-text-4);
}
.dist-count {
  text-align: right;
  color: var(--rv-text);
  font-weight: 600;
}
.dist-share {
  text-align: right;
  color: var(--rv-text-3);
}
.groups-body {
  padding: 4px 8px 8px;
}
.overview-empty {
  padding: 14px;
  text-align: center;
  color: var(--rv-text-3);
  font-size: 12px;
}
:deep(.n-spin-container) {
  min-height: 280px;
}
</style>
