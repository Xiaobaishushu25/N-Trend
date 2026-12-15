import type { OutcomeDetail, RecentOutcomeFilters, ReviewScoreMetric } from '../types'

export const reviewScoreOptions: { label: string; value: ReviewScoreMetric }[] = [
  { label: 'v2 综合 · 候选', value: 'quality_v2' },
  { label: 'v2 形态 · 候选', value: 'morphology_v2' },
  { label: 'v1 综合', value: 'quality_v1' },
  { label: 'v1 形态', value: 'morphology_v1' },
  { label: 'V3-Clean 综合', value: 'v3_clean' },
  { label: '旧入场分（0～5）', value: 'old' },
]
/** 兼容历史手工输入：把日期或「日期 时:分」补全为后端要求的秒级时间戳。 */
export function normalizeReviewTime(value: string | null | undefined, end = false): string | null {
  if (!value) return null
  const text = value.trim()
  if (!text) return null
  if (/^\d{4}-\d{2}-\d{2}$/.test(text)) return `${text} ${end ? '23:59:59' : '00:00:00'}`
  if (/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/.test(text)) return `${text}:${end ? '59' : '00'}`
  return /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/.test(text) ? text : null
}

/** 本地时间的 yyyy-MM-dd HH:mm:ss，与筛选器提交格式一致。 */
export function fmtReviewDateTime(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0')
  return (
    `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}` +
    ` ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
  )
}

function startOfDay(date = new Date()): Date {
  const next = new Date(date)
  next.setHours(0, 0, 0, 0)
  return next
}

function endOfDay(date = new Date()): Date {
  const next = new Date(date)
  next.setHours(23, 59, 59, 0)
  return next
}

function shiftDays(days: number): Date {
  const next = startOfDay()
  next.setDate(next.getDate() + days)
  return next
}

/** 往前推 N 个自然月；月末超出时退到当月最后一天，避免 3-31 变成 3-03。 */
function shiftMonths(months: number): Date {
  const today = startOfDay()
  const day = today.getDate()
  const target = new Date(today.getFullYear(), today.getMonth() - months, 1, 0, 0, 0, 0)
  const lastDay = new Date(target.getFullYear(), target.getMonth() + 1, 0).getDate()
  target.setDate(Math.min(day, lastDay))
  return target
}

/** 本周一 00:00（周一为一周起点）。 */
function startOfWeek(): Date {
  const today = startOfDay()
  const weekday = (today.getDay() + 6) % 7
  today.setDate(today.getDate() - weekday)
  return today
}

export interface ReviewTimePreset {
  key: string
  label: string
  /** 左闭右闭的本地时间区间，结束点固定到今天收盘。 */
  range: () => [Date, Date]
}

/** 复盘时间快捷区间：区间右端统一到今天 23:59:59。 */
export const reviewTimePresets: ReviewTimePreset[] = [
  { key: 'today', label: '今天', range: () => [startOfDay(), endOfDay()] },
  { key: 'yesterday', label: '昨天', range: () => [shiftDays(-1), endOfDay(shiftDays(-1))] },
  { key: 'week', label: '本周', range: () => [startOfWeek(), endOfDay()] },
  { key: 'last_week', label: '近一周', range: () => [shiftDays(-6), endOfDay()] },
  {
    key: 'month',
    label: '本月',
    range: () => {
      const first = startOfDay()
      first.setDate(1)
      return [first, endOfDay()]
    },
  },
  { key: 'last_month', label: '近一月', range: () => [shiftMonths(1), endOfDay()] },
  { key: 'last_quarter', label: '近三月', range: () => [shiftMonths(3), endOfDay()] },
  { key: 'last_half_year', label: '近半年', range: () => [shiftMonths(6), endOfDay()] },
]

/** 取快捷区间的毫秒端点，供日期选择器 shortcuts 使用。 */
export function reviewTimePresetMs(preset: ReviewTimePreset): [number, number] {
  const [start, end] = preset.range()
  return [start.getTime(), end.getTime()]
}

/** 取快捷区间的字符串端点，供筛选器直接写入。 */
export function reviewTimePresetRange(preset: ReviewTimePreset): [string, string] {
  const [start, end] = preset.range()
  return [fmtReviewDateTime(start), fmtReviewDateTime(end)]
}
export function defaultReviewFilters(): RecentOutcomeFilters {
  return { symbol: '', symbols: [], version: null, direction: null, level: null, grade: null, outcome: null,
    states: [], outcomes: [], exitReasons: [], terminalReasons: [],
    scoreMin: null, scoreMax: null, qualityMetric: 'quality_v2', qualityMin: null, qualityMax: null,
    qualityStatus: 'all', timeField: 'warning', timeStart: null, timeEnd: null,
    timeBoundary: 'left_closed_right_open',
    hourStart: null, hourEnd: null, continuationGroup: null, sortBy: 'time_desc', instanceTriggered: false, triggeredSources: [], triggeredMatchAll: false }
}
export function reviewFilterQuery(f: RecentOutcomeFilters = {}) {
  return {
    symbol: f.symbol || null, symbols: f.symbols?.length ? f.symbols.join(',') : null,
    version: f.version || null, direction: f.direction || null, level: f.level || null,
    grade: f.grade || null, outcome: f.outcome || null, score_min: f.scoreMin ?? null, score_max: f.scoreMax ?? null,
    quality_metric: f.qualityMetric || null, quality_min: f.qualityMin ?? null, quality_max: f.qualityMax ?? null,
    quality_status: f.qualityStatus || null, time_field: f.timeField || null,
    time_start: normalizeReviewTime(f.timeStart), time_end: normalizeReviewTime(f.timeEnd, true),
    hour_start: f.hourStart || null, hour_end: f.hourEnd || null, sort_by: f.sortBy || null,
  }
}
export function reviewScore(row: OutcomeDetail, metric: ReviewScoreMetric = 'quality_v2'): number | null {
  let value: number | null | undefined
  if (metric === 'old') value = row.entry_score
  else if (metric.endsWith('v2')) value = row.review_scores?.status === 'ok'
    ? metric === 'quality_v2' ? row.review_scores.quality_score : row.review_scores.morphology_score : null
  else value = row.quality?.status === 'ok'
    ? metric === 'quality_v1' ? row.quality.quality_score : row.quality.morphology_score : null
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}
export function reviewTime(row: OutcomeDetail, field: RecentOutcomeFilters['timeField'] = 'warning') {
  return field === 'trigger' ? row.trigger_ts || row.trigger_bar_ts : row.warning_ts
}
export function reviewScoreStatus(status?: string | null): string {
  const labels: Record<string, string> = { ok: '评分可用', insufficient_history: '历史K线不足', missing_endpoint: '缺少结构端点', missing_warning: '缺少预警K线', missing_data: '行情不连续', rollover: '评分窗口跨换月', partial_warning: '预警尚未收盘', invalid_geometry: '结构数据异常', invalid_bars: 'K线数据异常', invalid_atr: '均线或ATR预热不足', missing_tick: '缺少最小跳动', invalid_rules: '评分配置异常', diagnostic_unavailable: '过程指标不足' }
  return status ? labels[status] || '评分暂不可用' : '尚未计算'
}
export function validateReviewFilters(f: RecentOutcomeFilters): string | null {
  if (f.qualityMin != null && f.qualityMax != null && f.qualityMin > f.qualityMax) return '评分下限不能大于上限'
  const start = normalizeReviewTime(f.timeStart)
  const end = normalizeReviewTime(f.timeEnd, true)
  if ((f.timeStart && !start) || (f.timeEnd && !end)) return '时间格式应为 YYYY-MM-DD 或 YYYY-MM-DD HH:mm:ss'
  if (start && end && start > end) return '开始时间不能晚于结束时间'
  return null
}
