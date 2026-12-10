import type { ReviewEquityPoint } from '../types/review'

export type EquityMode = 'net_r' | 'net_amount' | 'drawdown'
export type EquityUnit = 'net_r' | 'net_amount'
/** `net` 为扣过成本的净额/净R，`gross` 为未扣成本的毛额/毛R。 */
export type EquityBasis = 'net' | 'gross'

export interface EquityViewPoint {
  event_id: number
  ts: string
  /** 当前模式下的绘制值：权益，或从峰值回落的回撤（≤0）。 */
  value: number
  /** 对应的累计权益；回撤模式下用于提示原始权益。 */
  equity: number
  /** 截至该点的历史峰值，起点按 0 计。 */
  peak: number
}

export interface EquityStats {
  final: number
  peak: number
  /** 正数，表示从峰值回落了多少。 */
  maxDrawdown: number
}

/**
 * 把快照的累计点转成绘图序列。
 * 回撤模式以 0 为初始峰值，所以第一笔亏损就会立刻显示回撤，
 * 与后端 max_drawdown 的口径保持一致。
 */
export function equityView(
  points: ReviewEquityPoint[],
  mode: EquityMode,
  basis: EquityBasis = 'net',
): EquityViewPoint[] {
  let peak = 0
  const out: EquityViewPoint[] = []
  for (const point of points) {
    const equity =
      basis === 'gross'
        ? mode === 'net_amount'
          ? point.gross_amount
          : point.gross_r
        : mode === 'net_amount'
          ? point.net_amount
          : point.net_r
    if (equity == null || !Number.isFinite(equity)) continue
    peak = Math.max(peak, equity)
    out.push({
      event_id: point.event_id,
      ts: point.exit_ts,
      equity,
      peak,
      value: mode === 'drawdown' ? equity - peak : equity,
    })
  }
  return out
}

export function equityStats(points: ReviewEquityPoint[], unit: EquityUnit = 'net_r'): EquityStats {
  let last = 0
  let peak = 0
  let maxDrawdown = 0
  for (const point of points) {
    const value = unit === 'net_amount' ? point.net_amount : point.net_r
    if (value == null || !Number.isFinite(value)) continue
    last = value
    peak = Math.max(peak, value)
    maxDrawdown = Math.max(maxDrawdown, peak - value)
  }
  return { final: last, peak, maxDrawdown }
}

export interface MonthPnl {
  month: string
  value: number
}

/** 从累计点还原月度盈亏；点按平仓时间升序，跨月差值归入新月份。 */
export function monthlyPnl(points: ReviewEquityPoint[], unit: EquityUnit = 'net_r'): MonthPnl[] {
  const months = new Map<string, number>()
  let previous = 0
  for (const point of points) {
    const value = unit === 'net_amount' ? point.net_amount : point.net_r
    if (value == null || !Number.isFinite(value)) continue
    const month = point.exit_ts.slice(0, 7)
    months.set(month, (months.get(month) ?? 0) + (value - previous))
    previous = value
  }
  return [...months.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([month, value]) => ({ month, value }))
}
