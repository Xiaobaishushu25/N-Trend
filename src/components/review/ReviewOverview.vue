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
    <div class="overview-meta">
      <span v-if="result" class="rv-pill rv-pill-primary"><i class="rv-dot" />快照 r{{ result.revision }}</span>
      <span v-if="result" class="rv-pill">匹配 {{ fmtNumber(result.total, 0) }} · 去重前 {{ fmtNumber(result.raw_count, 0) }}</span>
      <span v-if="coverage.published_signals != null" class="rv-pill">
        已发布 {{ fmtNumber(coverage.published_signals, 0) }} / 源信号 {{ fmtNumber(coverage.source_signals ?? 0, 0) }}
      </span>
      <span class="rv-pill">固定一手 · 1R止盈 · 5分钟回放 · 成本 {{ published.metadata?.cost_version || '—' }}</span>
      <span v-if="jobTone" class="rv-pill" :class="{ 'rv-pill-primary': jobTone.type === 'primary' }">{{ jobTone.text }}</span>
    </div>

    <div v-if="published.browserError" class="rv-error">
      <span>{{ published.browserError }}</span>
      <n-button size="tiny" secondary @click="published.loadReviewPage()">重试</n-button>
    </div>

    <n-spin :show="firstLoading">
      <div class="overview-body" :class="{ 'overview-placeholder': !result && !loading }">
        <ReviewKpiCards :statistics="statistics" :total="result?.total ?? 0" :loading="loading" />

        <div v-if="expectancyText" class="overview-diagnosis">
          <span class="diag-dot" />
          {{ expectancyText }}
        </div>

        <div class="overview-main">
          <section class="rv-card equity-card">
            <ReviewEquityChart :points="result?.equity ?? []" :loading="loading" />
          </section>

          <section class="rv-card dist-card">
            <div class="rv-card-head">
              <div v-if="showExit">
                <span class="rv-card-title">出场结构</span>
                <span class="rv-card-sub">{{ exitTotal }} 笔结算 · 按回放规则</span>
              </div>
              <div v-else>
                <span class="rv-card-title">{{ usingGross ? '毛R分布' : '净R分布' }}</span>
                <span class="rv-card-sub">{{ bandTotal }} 笔结算</span>
              </div>
            </div>
            <div v-if="showExit" class="dist-body">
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
                回放固定 1R 止盈，净 R 上限低于 1R；1–2R / ≥2R 恒为 0，不是缺样本。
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
              <span class="rv-card-title">分组统计</span>
              <span class="rv-card-sub">点击任意一行，下钻到对应信号清单</span>
            </div>
            <n-select
              v-model:value="dimension"
              size="small"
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
          尚未生成复盘数据。后台回填完成后会自动出现；也可以在右上角执行「重建全部信号」。
        </div>
      </div>
    </n-spin>
  </div>
</template>

<style scoped>
.overview {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-height: 0;
}
.overview-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  flex: none;
}
.overview-body {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.overview-placeholder {
  opacity: 0.6;
}
.overview-diagnosis {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 7px 11px;
  border-radius: 8px;
  background: var(--rv-warn-weak);
  color: var(--rv-warn);
  font-size: 11px;
  line-height: 1.5;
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
  grid-template-columns: minmax(0, 1.75fr) minmax(260px, 1fr);
  gap: 12px;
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
.dist-body {
  padding: 12px 16px 14px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dist-row {
  display: grid;
  grid-template-columns: 72px minmax(0, 1fr) 40px 48px;
  align-items: center;
  gap: 8px;
  font-size: 11px;
}
.dist-label {
  color: var(--rv-text-2);
  font-variant-numeric: tabular-nums;
}
.dist-track {
  height: 8px;
  border-radius: 4px;
  background: #f1f4f9;
  overflow: hidden;
}
.dist-bar {
  height: 100%;
  border-radius: 4px;
  transition: width 0.25s ease;
}
.dist-up {
  background: var(--rv-up);
  opacity: 0.75;
}
.dist-down {
  background: var(--rv-down);
  opacity: 0.75;
}
.dist-flat {
  background: #98a2b3;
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
  padding: 6px 8px;
  border-radius: 6px;
  background: var(--rv-warn-weak);
  color: var(--rv-warn);
  font-size: 10.5px;
  line-height: 1.55;
}
.exit-note-tag {
  display: inline-block;
  margin-right: 4px;
  padding: 0 4px;
  border-radius: 3px;
  background: rgba(217, 119, 6, 0.14);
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
  min-height: 320px;
}
</style>
