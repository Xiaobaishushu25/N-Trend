<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { NButton, NIcon, NInputNumber, NSelect } from 'naive-ui'
import { Refresh } from '@vicons/tabler'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { defaultReviewFilters, reviewScoreOptions } from '../../utils/reviewFilters'
import { fmtShortTime } from '../../utils/format'
import type { RecentOutcomeFilters } from '../../types'

const props = defineProps<{
  /** 交易票据页签已有阶段切换，不再重复显示状态 chip。 */
  hideStageStates?: boolean
}>()
const published = usePublishedReviewStore()

const STAGE_STATE_KEYS = new Set(['closed', 'open', 'pending', 'closed,open'])
function isStageStates(states?: string[]): boolean {
  if (!states?.length) return false
  return STAGE_STATE_KEYS.has([...states].sort().join(','))
}

const directionOptions = [
  { label: '做多', value: 'up' },
  { label: '做空', value: 'down' },
]
const levelOptions = [
  { label: '精细', value: 'fine' },
  { label: '较大', value: 'large' },
  { label: '箱体', value: 'box' },
]
const gradeOptions = [
  { label: 'A级', value: 'A级' },
  { label: 'B级', value: 'B级' },
  { label: 'C级', value: 'C级' },
]
const outcomeOptions = [
  { label: '盈利', value: 'win' },
  { label: '亏损', value: 'loss' },
  { label: '持仓中', value: 'open' },
  { label: '等待触发', value: 'pending' },
  { label: '未触发', value: 'no_trigger' },
  { label: '已过滤', value: 'filtered' },
  { label: '数据不足', value: 'missing_data' },
  { label: '换月', value: 'rollover' },
  { label: '同根歧义', value: 'ambiguous' },
]
const sortOptions = [
  { label: '时间 ↓', value: 'time_desc' },
  { label: '时间 ↑', value: 'time_asc' },
  { label: '评分 ↓', value: 'score_desc' },
  { label: '评分 ↑', value: 'score_asc' },
  { label: '净R ↓', value: 'net_r_desc' },
  { label: '净R ↑', value: 'net_r_asc' },
  { label: '净金额 ↓', value: 'net_amount_desc' },
  { label: '净金额 ↑', value: 'net_amount_asc' },
  { label: '持仓K ↓', value: 'bars_held_desc' },
]

const filters = computed(() => published.browserFilters)
const symbolOptions = computed(() => (published.metadata?.symbols ?? []).map((symbol) => ({ label: symbol, value: symbol })))
const selectedSymbols = computed(() =>
  filters.value.symbols?.length ? filters.value.symbols : filters.value.symbol ? [filters.value.symbol] : [],
)
const metricLabel = computed(
  () => reviewScoreOptions.find((option) => option.value === filters.value.qualityMetric)?.label || '评分',
)
const scoreMax = computed(() => (filters.value.qualityMetric === 'old' ? 5 : 100))

let timer: ReturnType<typeof setTimeout> | undefined
function schedule() {
  if (timer) clearTimeout(timer)
  timer = setTimeout(() => void published.loadReviewPage(), 220)
}

function apply(patch: Partial<RecentOutcomeFilters>) {
  published.updateBrowserFilterDraft(patch)
  schedule()
}

function reset() {
  published.updateBrowserFilterDraft(defaultReviewFilters())
  schedule()
}

interface ActiveChip {
  key: string
  text: string
  patch: Partial<RecentOutcomeFilters>
}
const activeChips = computed<ActiveChip[]>(() => {
  const value = filters.value
  const chips: ActiveChip[] = []
  const reason = (code: string, terminal = false) =>
    (terminal ? published.metadata?.terminal_reasons?.[code] : published.metadata?.exit_reasons?.[code]) ?? code
  if (value.level) chips.push({ key: 'level', text: `级别 ${value.level}`, patch: { level: null } })
  if (value.grade) chips.push({ key: 'grade', text: `等级 ${value.grade}`, patch: { grade: null } })
  for (const state of props.hideStageStates && isStageStates(value.states) ? [] : value.states ?? []) {
    chips.push({ key: `state-${state}`, text: `状态 ${state}`, patch: { states: (value.states ?? []).filter((item) => item !== state) } })
  }
  for (const code of value.exitReasons ?? []) {
    chips.push({
      key: `exit-${code}`,
      text: `出场 ${reason(code)}`,
      patch: { exitReasons: (value.exitReasons ?? []).filter((item) => item !== code) },
    })
  }
  for (const code of value.terminalReasons ?? []) {
    chips.push({
      key: `terminal-${code}`,
      text: `终结 ${reason(code, true)}`,
      patch: { terminalReasons: (value.terminalReasons ?? []).filter((item) => item !== code) },
    })
  }
  if (value.hourStart || value.hourEnd) {
    chips.push({
      key: 'hour',
      text: `时段 ${value.hourStart || '00:00'}–${value.hourEnd || '23:59'}`,
      patch: { hourStart: null, hourEnd: null },
    })
  }
  if (value.timeStart || value.timeEnd) {
    chips.push({
      key: 'time',
      text: `时间 ${fmtShortTime(value.timeStart)} – ${fmtShortTime(value.timeEnd)}`,
      patch: { timeStart: null, timeEnd: null },
    })
  }
  if (value.qualityStatus && value.qualityStatus !== 'all') {
    chips.push({
      key: 'score-status',
      text: value.qualityStatus === 'unscored' ? '待评分' : '已评分',
      patch: { qualityStatus: 'all' },
    })
  }
  return chips
})
const hasActive = computed(() => activeChips.value.length > 0)
const hasFilters = computed(() => {
  const value = filters.value
  const stateFilter = props.hideStageStates && isStageStates(value.states) ? false : value.states?.length
  return !!(
    value.symbol || value.symbols?.length || value.direction || value.outcome ||
    value.qualityMin != null || value.qualityMax != null ||
    (value.qualityStatus && value.qualityStatus !== 'all') ||
    value.timeStart || value.timeEnd || value.hourStart || value.hourEnd ||
    value.level || value.grade || stateFilter || value.outcomes?.length ||
    value.exitReasons?.length || value.terminalReasons?.length ||
    (value.sortBy && value.sortBy !== 'time_desc')
  )
})

function clearAll() {
  reset()
}

onBeforeUnmount(() => {
  if (timer) clearTimeout(timer)
})
</script>

<template>
  <div class="filter-bar rv-card">
    <div class="filter-row">
      <n-select
        :value="selectedSymbols"
        multiple
        filterable
        clearable
        size="small"
        placeholder="品种"
        :options="symbolOptions"
        :max-tag-count="1"
        style="width: 170px"
        @update:value="(value: string[]) => apply({ symbols: value, symbol: value.length ? value[0] : '' })"
      />
      <n-select
        :value="filters.direction"
        size="small"
        clearable
        placeholder="方向"
        :options="directionOptions"
        style="width: 88px"
        @update:value="(value) => apply({ direction: value })"
      />
      <n-select
        :value="filters.level"
        size="small"
        clearable
        placeholder="级别"
        :options="levelOptions"
        style="width: 82px"
        @update:value="(value) => apply({ level: value })"
      />
      <n-select
        :value="filters.grade"
        size="small"
        clearable
        placeholder="等级"
        :options="gradeOptions"
        style="width: 86px"
        @update:value="(value) => apply({ grade: value })"
      />
      <n-select
        :value="filters.outcome"
        size="small"
        clearable
        placeholder="结局"
        :options="outcomeOptions"
        style="width: 100px"
        @update:value="(value) => apply({ outcome: value, states: [], outcomes: [], terminalReasons: [] })"
      />
      <n-select
        :value="filters.qualityMetric || 'quality_v2'"
        size="small"
        :options="reviewScoreOptions"
        style="width: 128px"
        @update:value="(value) => apply({ qualityMetric: value, qualityMin: null, qualityMax: null })"
      />
      <n-input-number
        :value="filters.qualityMin ?? null"
        size="small"
        clearable
        :show-button="false"
        placeholder="下限"
        :min="0"
        :max="scoreMax"
        :step="filters.qualityMetric === 'old' ? 0.1 : 1"
        style="width: 72px"
        @update:value="(value) => apply({ qualityMin: value ?? null })"
      />
      <span class="filter-sep">~</span>
      <n-input-number
        :value="filters.qualityMax ?? null"
        size="small"
        clearable
        :show-button="false"
        placeholder="上限"
        :min="0"
        :max="scoreMax"
        :step="filters.qualityMetric === 'old' ? 0.1 : 1"
        style="width: 72px"
        @update:value="(value) => apply({ qualityMax: value ?? null })"
      />
      <n-select
        :value="filters.sortBy || 'time_desc'"
        size="small"
        :options="sortOptions"
        style="width: 104px"
        @update:value="(value) => apply({ sortBy: value })"
      />
      <div class="filter-actions">
        <n-button size="small" secondary :disabled="!hasFilters" @click="clearAll">清空筛选</n-button>
        <n-button size="small" secondary type="primary" :loading="published.browserLoading" @click="published.loadReviewPage()">
          <template #icon><n-icon :component="Refresh" /></template>
          刷新
        </n-button>
      </div>
    </div>

    <div v-if="hasActive" class="chip-row">
      <span class="chip-label">下钻条件</span>
      <span v-for="chip in activeChips" :key="chip.key" class="rv-pill chip">
        {{ chip.text }}
        <button type="button" class="chip-close" title="移除" @click="apply(chip.patch)">×</button>
      </span>
    </div>
  </div>
</template>

<style scoped>
.filter-bar {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  margin-bottom: 10px;
}
.filter-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.filter-sep {
  font-size: 11px;
  color: var(--rv-text-3);
}
.filter-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-left: auto;
}
.chip-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  padding-top: 2px;
  border-top: 1px dashed var(--rv-border);
}
.chip-label {
  font-size: 10px;
  color: var(--rv-text-3);
}
.chip {
  gap: 4px;
  height: 20px;
  padding: 0 7px;
  font-size: 10px;
}
.chip-close {
  border: 0;
  background: transparent;
  color: var(--rv-text-3);
  font-size: 12px;
  line-height: 1;
  padding: 0;
  cursor: pointer;
}
.chip-close:hover {
  color: var(--rv-up);
}
</style>
