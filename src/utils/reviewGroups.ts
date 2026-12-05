import type { RecentOutcomeFilters } from '../types'
import type { ReviewGroup } from '../types/review'

/** 总览可切换的分组维度；默认四组由 review/query 直接返回，其余走 aggregate。 */
export const REVIEW_GROUP_DIMENSIONS = [
  { label: '评分段', value: 'score_band' },
  { label: '品种', value: 'symbol' },
  { label: '入场小时', value: 'hour' },
  { label: '出场原因', value: 'exit_reason' },
  { label: '方向', value: 'direction' },
  { label: '等级', value: 'grade' },
  { label: '级别', value: 'level' },
  { label: '状态', value: 'state' },
  { label: '持仓K线', value: 'holding_band' },
  { label: '星期', value: 'weekday' },
] as const
export const DEFAULT_REVIEW_GROUPS = new Set(['score_band', 'symbol', 'hour', 'exit_reason'])
/** 能无损映射回筛选条件的维度；其余维度只展示不下钻。 */
export const DRILLABLE_REVIEW_GROUPS = new Set([
  'score_band',
  'symbol',
  'hour',
  'exit_reason',
  'direction',
  'grade',
  'level',
  'state',
])

const STATE_LABELS: Record<string, string> = {
  open: '持仓中',
  closed: '已平仓',
  pending: '等待触发',
  expired: '已到期',
  filtered: '已过滤',
  unfilled: '未成交',
  ambiguous: '歧义K',
  rollover: '换月',
  missing_data: '行情不足',
  missing_calendar: '缺日历',
  missing_parameters: '缺参数',
}

export function reviewStateLabel(key: string): string {
  return STATE_LABELS[key] ?? key
}

/** 评分段键（`[60, 70)`、`<60`、`>=90`）→ 分数上下限；保留 4 位小数避免把边界下一分算进来。 */
export function scoreBandRange(key: string): { min: number | null; max: number | null } {
  const closed = /^\[(-?\d+(?:\.\d+)?),\s*(-?\d+(?:\.\d+)?)\)$/.exec(key)
  if (closed) return { min: Number(closed[1]), max: Number(closed[2]) - 0.0001 }
  const below = /^<(-?\d+(?:\.\d+)?)$/.exec(key)
  if (below) return { min: null, max: Number(below[1]) - 0.0001 }
  const above = /^>=(-?\d+(?:\.\d+)?)$/.exec(key)
  if (above) return { min: Number(above[1]), max: null }
  return { min: null, max: null }
}

/** 分组行 → 可读标签；出场原因优先用 metadata 的中文映射。 */
export function reviewGroupLabel(
  dimension: string,
  key: string,
  labels?: { exit?: Record<string, string>; terminal?: Record<string, string> },
): string {
  switch (dimension) {
    case 'exit_reason': {
      const terminal = key.startsWith('unsettled:')
      const raw = terminal ? key.slice('unsettled:'.length) : key
      const text = labels?.exit?.[raw] ?? labels?.terminal?.[raw] ?? raw
      return terminal ? `${text}（未结算）` : text
    }
    case 'direction':
      return key === 'up' ? '做多' : key === 'down' ? '做空' : key
    case 'state':
      return reviewStateLabel(key)
    case 'hour':
      return key === 'missing' ? '未入场' : key
    default:
      return key
  }
}

/** 分组行 → 信号清单筛选补丁；不支持的维度返回 null。 */
export function reviewGroupDrill(dimension: string, key: string): Partial<RecentOutcomeFilters> | null {
  switch (dimension) {
    case 'symbol':
      return { symbol: key, symbols: [key] }
    case 'hour':
      return key === 'missing' ? null : { hourStart: key, hourEnd: `${key.slice(0, 2)}:59` }
    case 'exit_reason':
      return key.startsWith('unsettled:')
        ? { exitReasons: [], terminalReasons: [key.slice('unsettled:'.length)], outcome: null }
        : { terminalReasons: [], exitReasons: [key], outcome: null }
    case 'score_band': {
      if (key === 'missing') return { qualityStatus: 'unscored', qualityMin: null, qualityMax: null }
      const { min, max } = scoreBandRange(key)
      return { qualityStatus: 'scored', qualityMin: min, qualityMax: max }
    }
    case 'direction':
      return { direction: key }
    case 'grade':
      return { grade: key }
    case 'level':
      return { level: key }
    case 'state':
      return { states: [key], outcomes: [], outcome: null }
    default:
      return null
  }
}

export interface NetRBand {
  key: string
  label: string
  tone: 'up' | 'down' | 'flat'
  count: number
  share: number
}

/** 净R直方图 → 固定顺序的展示行；老服务端没有 net_r_histogram 时退回毛R。 */
export function netRBands(
  histogram: Record<string, number> | undefined,
  total?: number,
): NetRBand[] {
  const source = histogram ?? {}
  const definition: { key: string; label: string; tone: NetRBand['tone'] }[] = [
    { key: '<-1', label: '< -1R', tone: 'down' },
    { key: '[-1, 0)', label: '-1 ~ 0R', tone: 'down' },
    { key: '[0, 1)', label: '0 ~ 1R', tone: 'flat' },
    { key: '[1, 2)', label: '1 ~ 2R', tone: 'up' },
    { key: '>=2', label: '≥ 2R', tone: 'up' },
  ]
  const sum = total ?? definition.reduce((acc, band) => acc + (source[band.key] ?? 0), 0)
  return definition.map((band) => ({
    ...band,
    count: source[band.key] ?? 0,
    share: sum ? (source[band.key] ?? 0) / sum : 0,
  }))
}

/** 分组行排序：样本多的在前，同数量按键名稳定排序。 */
export function sortReviewGroups(groups: ReviewGroup[]): ReviewGroup[] {
  return [...groups].sort(
    (a, b) => b.statistics.count - a.statistics.count || a.key.join('/').localeCompare(b.key.join('/')),
  )
}

export interface ExitReasonRow {
  key: string
  label: string
  count: number
  share: number
  /** 该出场方式的平均净R；没有成交样本时为 null。 */
  avgR: number | null
  /** 柱子颜色：1R止盈用涨色，止损类用跌色，未知原因中性。 */
  tone: 'up' | 'down' | 'flat'
  /** 平均净R的文字颜色。 */
  rTone: 'up' | 'down' | 'flat'
}

const EXIT_ORDER = ['stop', 'target_1r', 'no_follow', 'time_exit']
const EXIT_LABELS: Record<string, string> = {
  stop: '止损',
  target_1r: '1R 止盈',
  no_follow: '未跟随',
  time_exit: '时间退出',
}

/**
 * 出场原因分组 → 出场结构行。
 * 回放是固定 1R 止盈，R 分布的上半段天然为空，直接展示出场方式比空桶更有解释力。
 * `unsettled:*`（未结算）和 `none` 不属于已平仓出场，排除。
 */
export function exitReasonRows(
  groups: ReviewGroup[] | undefined,
  labels?: Record<string, string>,
): ExitReasonRow[] {
  const rows = (groups ?? []).filter((group) => {
    const key = group.key[0] ?? ''
    return !!key && key !== 'none' && !key.startsWith('unsettled:')
  })
  const total = rows.reduce((sum, group) => sum + group.statistics.count, 0)
  return rows
    .map((group) => {
      const key = group.key[0] ?? ''
      const avgR = group.statistics.metrics.avg_net_r?.value ?? null
      return {
        key,
        label: labels?.[key] ?? EXIT_LABELS[key] ?? key,
        count: group.statistics.count,
        share: total ? group.statistics.count / total : 0,
        avgR,
        tone: key === 'target_1r' ? ('up' as const) : EXIT_ORDER.includes(key) ? ('down' as const) : ('flat' as const),
        rTone: avgR == null || Math.abs(avgR) < 1e-9 ? ('flat' as const) : avgR > 0 ? ('up' as const) : ('down' as const),
      }
    })
    .sort((a, b) => {
      const ai = EXIT_ORDER.indexOf(a.key)
      const bi = EXIT_ORDER.indexOf(b.key)
      if (ai !== bi) return (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi)
      return b.count - a.count
    })
}
