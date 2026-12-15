<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { NButton, NDatePicker, NIcon, NInput, NInputNumber, NSelect } from 'naive-ui'
import { AdjustmentsHorizontal, RotateClockwise } from '@vicons/tabler'
import { usePublishedReviewStore } from '../../stores/publishedReview'
import { useSymbolsStore } from '../../stores/symbols'
import {
  defaultReviewFilters,
  normalizeReviewTime,
  reviewScoreOptions,
  reviewTimePresetMs,
  reviewTimePresetRange,
  reviewTimePresets,
  type ReviewTimePreset,
} from '../../utils/reviewFilters'
import { fmtShortTime } from '../../utils/format'
import { buildSymbolNameMap } from '../../utils/symbolName'
import type { RecentOutcomeFilters } from '../../types'

const props = defineProps<{
  /** 交易票据页签已有阶段切换，不再重复显示状态 chip。 */
  hideStageStates?: boolean
}>()
const published = usePublishedReviewStore()
const symbolsStore = useSymbolsStore()
const showAdvanced = ref(false)

const STAGE_STATE_KEYS = new Set(['closed', 'open', 'pending', 'closed,open'])
function isStageStates(states?: string[]): boolean {
  if (!states?.length) return false
  return STAGE_STATE_KEYS.has([...states].sort().join(','))
}

const continuationOptions = [
  { label: '已记录形态', value: 'observed' },
  { label: '候选与对照', value: 'small' },
  { label: '强趋势浅回撤', value: 'candidate' },
  { label: '普通小空间', value: 'control' },
  { label: '常规空间', value: 'regular' },
  { label: '形态数据不足', value: 'unavailable' },
]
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
const timeBoundaryOptions = [
  { label: '[) 前闭后开', value: 'left_closed_right_open' },
  { label: '(] 前开后闭', value: 'left_open_right_closed' },
]
/** 日期选择器面板里的快捷键与下方快捷按钮共用同一套区间定义。 */
const timeShortcuts = Object.fromEntries(
  reviewTimePresets.map((preset) => [preset.label, () => reviewTimePresetMs(preset)]),
)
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
const symbolOptions = computed(() => {
  const names = buildSymbolNameMap(symbolsStore.symbols)
  return (published.metadata?.symbols ?? []).map((symbol) => {
    const name = names.get(symbol)
    return { label: name ? `${symbol} ${name}` : symbol, value: symbol }
  })
})
const selectedSymbols = computed(() =>
  filters.value.symbols?.length ? filters.value.symbols : filters.value.symbol ? [filters.value.symbol] : [],
)
const metricLabel = computed(
  () => reviewScoreOptions.find((option) => option.value === filters.value.qualityMetric)?.label || '评分',
)
const scoreMax = computed(() => (filters.value.qualityMetric === 'old' ? 5 : 100))
const timeRange = computed<[string, string] | null>(() =>
  filters.value.timeStart && filters.value.timeEnd
    ? [filters.value.timeStart, filters.value.timeEnd]
    : null,
)
function changeTimeRange(value: [string, string] | null) {
  apply({ timeStart: value?.[0] || null, timeEnd: value?.[1] || null })
}

/** 点快捷区间：直接写入解析好的起止时间，并沿用当前区间端点口径。 */
function applyTimePreset(preset: ReviewTimePreset) {
  const [start, end] = reviewTimePresetRange(preset)
  apply({ timeStart: start, timeEnd: end })
}
/** 当前时间范围正好等于某个快捷区间时高亮。 */
const activePreset = computed(() => {
  const start = normalizeReviewTime(filters.value.timeStart)
  const end = normalizeReviewTime(filters.value.timeEnd, true)
  if (!start && !end) return 'all'
  const hit = reviewTimePresets.find((preset) => {
    const [presetStart, presetEnd] = reviewTimePresetRange(preset)
    return presetStart === start && presetEnd === end
  })
  return hit?.key ?? ''
})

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
    const openStart = value.timeBoundary === 'left_open_right_closed'
    chips.push({
      key: 'time',
      text: `时间 ${openStart ? '(' : '['}${fmtShortTime(value.timeStart)} – ${fmtShortTime(value.timeEnd)}${openStart ? ']' : ')'}`,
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
    value.continuationGroup || value.symbol || value.symbols?.length || value.direction || value.outcome ||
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
        size="tiny"
        placeholder="全部品种"
        :options="symbolOptions"
        :max-tag-count="1"
        style="width: 158px"
        @update:value="(value: string[]) => apply({ symbols: value, symbol: value.length ? value[0] : '' })"
      />
      <n-select
        :value="filters.direction"
        size="tiny"
        clearable
        placeholder="方向"
        :options="directionOptions"
        style="width: 76px"
        @update:value="(value) => apply({ direction: value })"
      />
      <n-select
        :value="filters.outcome"
        size="tiny"
        clearable
        placeholder="全部结局"
        :options="outcomeOptions"
        style="width: 96px"
        @update:value="(value) => apply({ outcome: value, states: [], outcomes: [], terminalReasons: [] })"
      />
      <n-select
        :value="filters.qualityMetric || 'quality_v2'"
        size="tiny"
        :options="reviewScoreOptions"
        style="width: 120px"
        @update:value="(value) => apply({ qualityMetric: value, qualityMin: null, qualityMax: null })"
      />
      <n-input-number
        :value="filters.qualityMin ?? null"
        size="tiny"
        clearable
        :show-button="false"
        placeholder="分≥"
        :min="0"
        :max="scoreMax"
        :step="filters.qualityMetric === 'old' ? 0.1 : 1"
        style="width: 60px"
        @update:value="(value) => apply({ qualityMin: value ?? null })"
      />
      <span class="filter-sep">-</span>
      <n-input-number
        :value="filters.qualityMax ?? null"
        size="tiny"
        clearable
        :show-button="false"
        placeholder="分≤"
        :min="0"
        :max="scoreMax"
        :step="filters.qualityMetric === 'old' ? 0.1 : 1"
        style="width: 60px"
        @update:value="(value) => apply({ qualityMax: value ?? null })"
      />
      <n-select
        :value="filters.sortBy || 'time_desc'"
        size="tiny"
        :options="sortOptions"
        style="width: 96px"
        @update:value="(value) => apply({ sortBy: value })"
      />
      <n-select
        :value="filters.continuationGroup ?? null"
        size="tiny"
        placeholder="延续形态"
        clearable
        :options="continuationOptions"
        style="width: 130px"
        @update:value="(value) => apply({ continuationGroup: value })"
      />
      <div class="scope-switch" title="去重：同族信号仅保留锚点；全量：包含全部重复预警">
        <button
          type="button"
          class="scope-btn"
          :class="{ 'is-active': (filters.sampleScope || 'deduplicated') === 'deduplicated' }"
          @click="apply({ sampleScope: 'deduplicated' })"
        >
          去重
        </button>
        <button
          type="button"
          class="scope-btn"
          :class="{ 'is-active': filters.sampleScope === 'all' }"
          @click="apply({ sampleScope: 'all' })"
        >
          全量
        </button>
      </div>

      <div class="filter-actions">
        <n-button
          size="tiny"
          quaternary
          :type="showAdvanced ? 'primary' : 'default'"
          @click="showAdvanced = !showAdvanced"
        >
          <template #icon><n-icon :component="AdjustmentsHorizontal" /></template>
          高级
        </n-button>
        <n-button size="tiny" quaternary :disabled="!hasFilters" @click="clearAll">
          <template #icon><n-icon :component="RotateClockwise" /></template>
          重置
        </n-button>
      </div>
    </div>

    <div v-if="showAdvanced" class="filter-advanced">
      <n-select
        :value="filters.level"
        size="tiny"
        clearable
        placeholder="结构级别"
        :options="levelOptions"
        style="width: 92px"
        @update:value="(value) => apply({ level: value })"
      />
      <n-select
        :value="filters.grade"
        size="tiny"
        clearable
        placeholder="信号等级"
        :options="gradeOptions"
        style="width: 92px"
        @update:value="(value) => apply({ grade: value })"
      />
      <div class="adv-group">
        <span class="adv-label">时段</span>
        <n-input
          :value="filters.hourStart ?? ''"
          size="tiny"
          clearable
          placeholder="09:00"
          style="width: 68px"
          @update:value="(value) => apply({ hourStart: value || null })"
        />
        <span class="filter-sep">-</span>
        <n-input
          :value="filters.hourEnd ?? ''"
          size="tiny"
          clearable
          placeholder="15:00"
          style="width: 68px"
          @update:value="(value) => apply({ hourEnd: value || null })"
        />
      </div>
      <div class="adv-group">
        <span class="adv-label">时间范围</span>
        <n-date-picker
          :formatted-value="timeRange"
          type="datetimerange"
          value-format="yyyy-MM-dd HH:mm:ss"
          format="yyyy-MM-dd HH:mm:ss"
          size="small"
          clearable
          :shortcuts="timeShortcuts"
          start-placeholder="开始时间"
          end-placeholder="结束时间"
          style="width: 330px"
          @update:formatted-value="changeTimeRange"
        />
        <n-select
          :value="filters.timeBoundary || 'left_closed_right_open'"
          size="tiny"
          :options="timeBoundaryOptions"
          title="区间端点：前闭后开 [) 或前开后闭 (]"
          style="width: 118px"
          @update:value="(value: NonNullable<RecentOutcomeFilters['timeBoundary']>) => apply({ timeBoundary: value })"
        />
      </div>
      <div class="adv-group">
        <span class="adv-label">快捷</span>
        <div class="preset-chips">
          <button
            v-for="preset in reviewTimePresets"
            :key="preset.key"
            type="button"
            class="preset-btn"
            :class="{ 'is-active': activePreset === preset.key }"
            :title="`${reviewTimePresetRange(preset)[0]} ~ ${reviewTimePresetRange(preset)[1]}`"
            @click="applyTimePreset(preset)"
          >
            {{ preset.label }}
          </button>
          <button
            type="button"
            class="preset-btn"
            :class="{ 'is-active': activePreset === 'all' }"
            title="不限时间"
            @click="apply({ timeStart: null, timeEnd: null })"
          >
            全部
          </button>
        </div>
      </div>
    </div>

    <div v-if="hasActive" class="chip-row">
      <span class="chip-label">已选条件</span>
      <span v-for="chip in activeChips" :key="chip.key" class="rv-badge chip">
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
  gap: 6px;
  padding: 7px 10px;
}
.filter-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.filter-advanced {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding-top: 6px;
  border-top: 1px dashed var(--rv-border);
}
.adv-group {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.adv-label {
  font-size: 11px;
  color: var(--rv-text-3);
}
.preset-chips {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  flex-wrap: wrap;
}
.preset-btn {
  border: 1px solid var(--rv-border);
  background: #ffffff;
  color: var(--rv-text-2);
  font-size: 11px;
  font-weight: 500;
  line-height: 18px;
  padding: 0 7px;
  border-radius: 4px;
  cursor: pointer;
  transition: all 0.12s ease;
}
.preset-btn:hover {
  border-color: var(--rv-primary-border);
  color: var(--rv-primary);
}
.preset-btn.is-active {
  border-color: var(--rv-primary-border);
  background: var(--rv-primary-weak);
  color: var(--rv-primary);
  font-weight: 600;
}
.filter-sep {
  font-size: 11px;
  color: var(--rv-text-4);
}
.scope-switch {
  display: inline-flex;
  align-items: center;
  background: var(--rv-bg-subtle);
  border: 1px solid var(--rv-border);
  border-radius: 4px;
  padding: 1px;
}
.scope-btn {
  border: 0;
  background: transparent;
  color: var(--rv-text-3);
  font-size: 11px;
  font-weight: 500;
  padding: 1px 7px;
  border-radius: 3px;
  cursor: pointer;
  transition: all 0.12s ease;
}
.scope-btn.is-active {
  background: #ffffff;
  color: var(--rv-primary);
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.06);
}
.filter-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  margin-left: auto;
}
.chip-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  padding-top: 5px;
  border-top: 1px dashed var(--rv-border);
}
.chip-label {
  font-size: 11px;
  color: var(--rv-text-3);
}
.chip {
  gap: 4px;
  height: 20px;
  padding: 0 6px;
  font-size: 11px;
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
