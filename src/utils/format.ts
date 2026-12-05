/** 复盘中心的统一数字/时间格式化，保证列表、抽屉、图表口径一致。 */

export function fmtNumber(value: number | null | undefined, digits = 2): string {
  return typeof value === 'number' && Number.isFinite(value) ? value.toFixed(digits) : '—'
}

/** R 倍数：带符号两位小数；缺失显示破折号。 */
export function fmtR(value: number | null | undefined): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  return `${value >= 0 ? '+' : ''}${value.toFixed(2)}R`
}

/** 0–1 比例 → 百分比；>1 视为已是百分数。 */
export function fmtPct(value: number | null | undefined, digits = 1): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  const pct = Math.abs(value) <= 1 ? value * 100 : value
  return `${pct.toFixed(digits)}%`
}

/** 金额：默认人民币，整数不带小数。 */
export function fmtAmount(value: number | null | undefined, digits = 0): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  const text = value.toLocaleString('zh-CN', {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  })
  return `¥${text}`
}

/** 千分位整数。 */
export function fmtCount(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value) ? value.toLocaleString('zh-CN') : '—'
}

/** 只保留 MM-DD HH:mm，列表里够用且省宽度。 */
export function fmtShortTime(value: string | null | undefined): string {
  if (!value) return '—'
  const match = /^(\d{4})-(\d{2})-(\d{2})[ T](\d{2}:\d{2})/.exec(value)
  return match ? `${match[2]}-${match[3]} ${match[4]}` : value
}

/** 完整时间，抽屉与时间线使用。 */
export function fmtTime(value: string | null | undefined): string {
  return value || '—'
}

/** 涨跌方向：A 股/国内期货习惯，涨红跌绿。 */
export function pnlTone(value: number | null | undefined): 'up' | 'down' | 'flat' {
  if (typeof value !== 'number' || !Number.isFinite(value) || Math.abs(value) < 1e-9) return 'flat'
  return value > 0 ? 'up' : 'down'
}
