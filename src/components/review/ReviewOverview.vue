<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { NButton, NSelect, NSpin } from 'naive-ui'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { api } from '../../services/api'
import type { RecentOutcomeFilters } from '../../types'
import type { ReviewGroup, ReviewStatistics } from '../../types/review'
import { fmtNumber, fmtPct, fmtR } from '../../utils/format'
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
const dimensions = REVIEW_GROUP_DIMENSIONS.map((item) => ({ ...item }))

const dimension = ref('score_band')
const distMode = ref<'exit' | 'band'>('exit')
const extraGroups = ref<Record<string, ReviewGroup[]>>({})
const extraLoading = ref(false)
const extraError = ref('')

const result = computed(() => published.result)
const statistics = computed<ReviewStatistics | null>(() => result.value?.overview ?? null)
const loading = computed(() => published.browserLoading)
const firstLoading = computed(() => loading.value && !result.value)

const ORDERED_DIMENSIONS = new Set(['score_band', 'hour', 'exit_reason', 'direction'])
const rows = computed<ReviewGroup[]>(() => {
  if (!result.value) return []
  const source = published.groups[dimension.value] ?? extraGroups.value[dimension.value] ?? []
  return ORDERED_DIMENSIONS.has(dimension.value) ? source : sortReviewGroups(source)
})
const tableLoading = computed(() => loading.value || extraLoading.value)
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

const exitRows = computed(() => exitReasonRows(published.groups.exit_reason, published.metadata?.exit_reasons))
const exitTotal = computed(() => exitRows.value.reduce((sum, row) => sum + row.count, 0))
const exitMax = computed(() => Math.max(1, ...exitRows.value.map((row) => row.count)))
const showExit = computed(() => exitRows.value.length > 0)
/** 固定 1R 止盈时，净R 天然到不了 1R；用直方图上半段为空来确认，而不是写死文案。 */
const capped = computed(() => {
  const histogram = statistics.value?.net_r_histogram
  if (!histogram || !exitRows.value.some((row) => row.key === 'target_1r')) return false
  return !(histogram['[1, 2)'] || histogram['>=2'])
})

/** 负期望时给一句可核对的诊断，避免用户把“曲线一路向下”当成图表故障。 */
const expectancy = computed(() => {
  const avg = statistics.value?.metrics.avg_net_r?.value
  const win = statistics.value?.metrics.win_rate_net_r?.value
  const payoff = statistics.value?.metrics.payoff_net_r?.value
  if (avg == null || win == null || payoff == null || payoff <= 0) return null
  const breakeven = 1 / (1 + payoff)
  return avg < 0 && win < breakeven ? { avg, win, payoff, breakeven } : null
})
const expectancyText = computed(() => {
  const value = expectancy.value
  if (!value) return ''
  return `负期望：平均 ${fmtR(value.avg)}/笔；胜率 ${fmtPct(value.win)} 低于盈亏比 ${fmtNumber(value.payoff, 2)} 所需的 ${fmtPct(value.breakeven)}。`
})

const coverage = computed(() => published.metadata?.coverage ?? {})
const lastJob = computed(() => published.metadata?.jobs?.[0] ?? null)
const jobTone = computed(() => {
  const status = lastJob.value?.status
  if (status === 'failed') return { text: '最近任务失败', type: 'warn' }
  if (status === 'running' || status === 'queued') return { text: '重建进行中', type: 'primary' }
  return null
})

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
        <ReviewKpiCards :statistics="statistics" :total="result?.total ?? 0" :loading="loading" />

        <div v-if="expectancyText" class="overview-diagnosis">
          <span class="diag-dot" />
          <span>{{ expectancyText }}</span>
        </div>

        <div class="overview-main">
          <section class="rv-card equity-card">
            <ReviewEquityChart :points="result?.equity ?? []" :loading="loading" />
          </section>

          <section class="rv-card dist-card">
            <div class="rv-card-head">
              <div>
                <span class="rv-card-title">{{ distMode === 'exit' && showExit ? '出场结构' : usingGross ? '毛R分布' : '净R分布' }}</span>
                <span class="rv-card-sub rv-num">{{ distMode === 'exit' && showExit ? `${exitTotal} 笔` : `${bandTotal} 笔` }}</span>
              </div>
              <div v-if="showExit" class="dist-switch">
                <button type="button" class="dist-btn" :class="{ 'is-active': distMode === 'exit' }" @click="distMode = 'exit'">出场</button>
                <button type="button" class="dist-btn" :class="{ 'is-active': distMode === 'band' }" @click="distMode = 'band'">分布</button>
              </div>
            </div>
            <div v-if="distMode === 'exit' && showExit" class="dist-body">
              <div
                v-for="row in exitRows"
                :key="row.key"
                class="dist-row"
                :title="`${row.label} · ${row.count} 笔 · 占比 ${fmtPct(row.share, 0)}`"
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
              <div v-if="capped" class="exit-note">
                <span class="exit-note-tag">1R 上限</span>
                回放固定 1R 止盈，净 R 上限低于 1R；1–2R / ≥2R 恒为 0。
              </div>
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
  grid-template-columns: minmax(0, 1.8fr) minmax(260px, 1fr);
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
.groups-card {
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
  gap: 7px;
}
.dist-row {
  display: grid;
  grid-template-columns: 72px minmax(0, 1fr) 38px 48px;
  align-items: center;
  gap: 8px;
  font-size: 11px;
}
.dist-label {
  color: var(--rv-text-2);
  font-variant-numeric: tabular-nums;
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
  opacity: 0.8;
}
.dist-down {
  background: var(--rv-down);
  opacity: 0.8;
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
.exit-note {
  margin-top: 2px;
  padding: 5px 8px;
  border-radius: 4px;
  border: 1px solid var(--rv-warn-border);
  background: var(--rv-warn-weak);
  color: var(--rv-warn);
  font-size: 11px;
  line-height: 1.45;
}
.exit-note-tag {
  display: inline-block;
  margin-right: 4px;
  padding: 0 4px;
  border-radius: 3px;
  background: rgba(180, 83, 9, 0.14);
  font-weight: 600;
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
