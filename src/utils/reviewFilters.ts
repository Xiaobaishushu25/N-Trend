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
export function defaultReviewFilters(): RecentOutcomeFilters {
  return { symbol: '', symbols: [], version: null, direction: null, level: null, grade: null, outcome: null,
    states: [], outcomes: [], exitReasons: [], terminalReasons: [],
    scoreMin: null, scoreMax: null, qualityMetric: 'quality_v2', qualityMin: null, qualityMax: null,
    qualityStatus: 'all', timeField: 'warning', timeStart: null, timeEnd: null,
    timeBoundary: 'left_closed_right_open',
    hourStart: null, hourEnd: null, sortBy: 'time_desc', instanceTriggered: false, triggeredSources: [], triggeredMatchAll: false }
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
