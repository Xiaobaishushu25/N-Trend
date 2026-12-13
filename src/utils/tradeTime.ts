import type { LiveTradeRecord, TradeFeeEstimateSummary, TradeFeeSummary } from '../types'
import { calcTradeRecordPnlAmount } from './multipliers'

const tradeDateTimeFormat = new Intl.DateTimeFormat('sv-SE', {
  timeZone: 'Asia/Shanghai', year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
})

// Dates supplied by the backend are natural Shanghai timestamps. Presentation
// must never infer a date from compact formatting, entry time, or warning time.
export function parseTradeTimestamp(ts?: string | null, _refTs?: string | null): number {
  if (!ts?.trim()) return 0
  let value = ts.trim().replace(/^(\d{4})(\d{2})(\d{2})(?=[ T])/, '$1-$2-$3').replace(' ', 'T')
  const wall = value.match(/^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2}))?$/)
  if (wall) {
    const [, y, m, d, h, min, sec = '00'] = wall
    const check = new Date(Date.UTC(Number(y), Number(m) - 1, Number(d), Number(h), Number(min), Number(sec)))
    if (check.getUTCFullYear() !== Number(y) || check.getUTCMonth() + 1 !== Number(m) ||
        check.getUTCDate() !== Number(d) || check.getUTCHours() !== Number(h) ||
        check.getUTCMinutes() !== Number(min) || check.getUTCSeconds() !== Number(sec)) return 0
    value = `${y}-${m}-${d}T${h}:${min}:${sec}+08:00`
  } else if (!/(?:Z|[+-]\d{2}:?\d{2})$/i.test(value)) {
    return 0
  }
  const timestamp = Date.parse(value)
  return Number.isFinite(timestamp) ? timestamp : 0
}

export function formatTradeDateTime(ts?: string | null, _refTs?: string | null): string {
  const timestamp = parseTradeTimestamp(ts)
  if (!timestamp) return ts?.trim() || '—'
  return tradeDateTimeFormat.format(timestamp)
}

export function extractTradeDate(ts?: string | null, _refTs?: string | null): string | null {
  const timestamp = parseTradeTimestamp(ts)
  return timestamp ? tradeDateTimeFormat.format(timestamp).slice(0, 10) : null
}

/**
 * 计算单笔平仓记录的真实实现盈亏（元）
 */
export function getTradeRecordPnl(rec: LiveTradeRecord): number {
  if (rec.realized_pnl_amount != null && !Number.isNaN(rec.realized_pnl_amount) && rec.realized_pnl_amount !== 0) {
    return rec.realized_pnl_amount
  }
  return calcTradeRecordPnlAmount(rec.instrument_id || rec.symbol, rec.realized_pnl_pts, rec.volume)
}

export function addConfirmedTradeFee(summary: TradeFeeSummary, record: LiveTradeRecord): void {
  summary.total_count += 1
  const fee = record.fee_reconciliation
  if (fee?.status !== 'confirmed' || fee.commission_cents == null || fee.net_pnl_cents == null) return
  summary.confirmed_count += 1
  summary.commission_cents = (summary.commission_cents ?? 0) + fee.commission_cents
  summary.net_pnl_cents = (summary.net_pnl_cents ?? 0) + fee.net_pnl_cents
}

export function summarizeTradeFees(records: readonly LiveTradeRecord[]): TradeFeeSummary {
  const result: TradeFeeSummary = { confirmed_count: 0, total_count: 0, commission_cents: null, net_pnl_cents: null }
  for (const record of records) addConfirmedTradeFee(result, record)
  return result
}

/** 品种代码：去掉月份后的字母前缀（pb2701 → PB，TA2601 → TA）。 */
function productCode(instrument: string): string {
  const match = (instrument || '').trim().toUpperCase().match(/^[A-Z]+/)
  return match ? match[0] : ''
}

/**
 * 结算单按交易日出账，当天平仓（以及隔夜刚收盘）的单子要等到柜台结算后才“已对账”，
 * 若只累加已对账行，展示的净盈亏会长期滞后于真实成交。
 * 这里对尚未出结算单的单子，按同品种已对账行的“手续费/手”均值补一个预估值，
 * 并把实收与预估分开计数，便于界面同时给出实时净额与对账进度。
 */
export function summarizeTradeFeesWithEstimate(records: readonly LiveTradeRecord[]): TradeFeeEstimateSummary {
  const perProduct = new Map<string, { commission: number; volume: number }>()
  for (const record of records) {
    const fee = record.fee_reconciliation
    if (fee?.status !== 'confirmed' || fee.commission_cents == null) continue
    const volume = record.volume > 0 ? record.volume : 1
    const code = productCode(record.instrument_id || record.symbol)
    const row = perProduct.get(code) ?? { commission: 0, volume: 0 }
    row.commission += fee.commission_cents
    row.volume += volume
    perProduct.set(code, row)
  }

  const result: TradeFeeEstimateSummary = {
    confirmed_count: 0,
    total_count: records.length,
    commission_cents: null,
    net_pnl_cents: null,
    estimated_count: 0,
    estimated_commission_cents: 0,
    estimated_net_pnl_cents: null,
    unestimated_count: 0,
    combined_net_pnl_cents: null,
    combined_commission_cents: null,
    combined_gross_pnl_cents: null,
  }

  for (const record of records) {
    const fee = record.fee_reconciliation
    if (fee?.status === 'confirmed') {
      result.confirmed_count += 1
      if (fee.commission_cents != null) {
        result.commission_cents = (result.commission_cents ?? 0) + fee.commission_cents
      }
      if (fee.net_pnl_cents != null) {
        result.net_pnl_cents = (result.net_pnl_cents ?? 0) + fee.net_pnl_cents
      }
      continue
    }

    const volume = record.volume > 0 ? record.volume : 1
    // 只按同品种已对账单的“手续费/手”均值外推；没有同品种样本时不跨品种硬估。
    const sample = perProduct.get(productCode(record.instrument_id || record.symbol))
    if (!sample || sample.volume <= 0) {
      result.unestimated_count += 1
      continue
    }
    const commission = Math.max(0, Math.round((sample.commission / sample.volume) * volume))
    const grossCents = Math.round(getTradeRecordPnl(record) * 100)
    result.estimated_count += 1
    result.estimated_commission_cents += commission
    result.estimated_net_pnl_cents = (result.estimated_net_pnl_cents ?? 0) + (grossCents - commission)
  }

  if (result.net_pnl_cents != null || result.estimated_net_pnl_cents != null) {
    result.combined_net_pnl_cents = (result.net_pnl_cents ?? 0) + (result.estimated_net_pnl_cents ?? 0)
  }
  if (result.commission_cents != null || result.estimated_count > 0) {
    result.combined_commission_cents = (result.commission_cents ?? 0) + result.estimated_commission_cents
  }
  // 毛盈亏与净额取同一记录集：净 = 毛 − 费 恒成立，避免展示层混用后端统计造成对不上。
  if (result.combined_net_pnl_cents != null) {
    result.combined_gross_pnl_cents = result.combined_net_pnl_cents + (result.combined_commission_cents ?? 0)
  }
  return result
}

export function dailyTradePnl(records: readonly LiveTradeRecord[]) {
  const days: Record<string, { totalPnl: number; count: number; winCount: number; lossCount: number; fees: TradeFeeSummary }> = {}
  for (const record of records) {
    const date = extractTradeDate(record.exit_ts)
    if (!date) continue
    const pnl = getTradeRecordPnl(record)
    const day = days[date] ??= { totalPnl: 0, count: 0, winCount: 0, lossCount: 0, fees: summarizeTradeFees([]) }
    day.totalPnl += pnl
    day.count += 1
    addConfirmedTradeFee(day.fees, record)
    if (pnl > 0) day.winCount += 1
    else if (pnl < 0) day.lossCount += 1
  }
  return days
}

/**
 * 格式化日历小格子内的紧凑金额展示
 */
export function formatCalendarPnl(amount: number): string {
  const sign = amount > 0 ? '+' : amount < 0 ? '-' : ''
  const abs = Math.abs(amount)
  if (abs >= 100000) {
    return `${sign}${(abs / 10000).toFixed(1)}w`
  }
  if (abs >= 10000) {
    return `${sign}${(abs / 10000).toFixed(1)}万`
  }
  return `${sign}¥${Math.round(abs).toLocaleString('zh-CN')}`
}
