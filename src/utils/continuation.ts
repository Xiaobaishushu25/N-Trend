export const groupLabels = {
  candidate: '强趋势浅回撤', control: '普通小空间', regular: '常规空间', unavailable: '数据不足',
}
export type ContinuationGroup = keyof typeof groupLabels
export type ContinuationFilter = ContinuationGroup | 'observed' | 'small'
type Maybe = number | null

interface Decision {
  strategy: string
  version: string
  revision: string
  status: string
  reason: string
  fill_reason: string | null
  net_rr: Maybe
  failures: string[]
}

interface Trade {
  contract: string
  market_symbol: string | null
  open_ts: string
  fill: number
  stop: number
  at_s1: boolean
  volume: number
  peak: number
  peak_extension: Maybe
  mfe_r: number
  mae_r: number
  exit_ts: string | null
  exits: string[]
  risk_cash: Maybe
  gross: Maybe
  fees: Maybe
  fee_source: string
  net: Maybe
  net_r: Maybe
  included: boolean
}

interface Follow {
  decisions: Record<string, Decision>
  trade: Trade | null
  window: 'no_fill' | 'waiting' | 'complete' | 'missing'
  missing: string | null
  closes: { ts: string; close: number; extension: number }[]
  first_hit: Maybe
  max_extension: Maybe
  eighth: Maybe
  hit_timing: 'holding' | 'after_exit' | 'unknown' | null
}

export interface Continuation {
  version: string
  observed_at: string
  group: ContinuationGroup
  reason: string | null
  entry: number
  stop: number
  s1: number
  a_bars: number
  b_bars: number
  atr14: Maybe
  a_atr: Maybe
  speed: Maybe
  retracement: Maybe
  space: Maybe
  b_atr: Maybe
  efficiency: Maybe
  volume_ratio: Maybe
  volatility_ratio: Maybe
  follow: Follow | null
}

export interface ContinuationStats {
  group: ContinuationGroup
  environment: string
  warnings: number
  fills: number
  excluded: number
  waiting: number
  missing: number
  complete: number
  hits: number
  sustained: number
  before_s1: number
  before_s1_hits: number
  settled: number
  estimated: number
  mean_r: Maybe
  median_r: Maybe
  net: Maybe
  without_top3: Maybe
}

export function windowLabel(f?: Follow | null) {
  if (!f) return '待关联'
  if (f.window === 'missing') return '窗口缺失'
  if (f.window === 'no_fill') return '暂无成交'
  if (f.window === 'complete') return f.first_hit ? '第' + f.first_hit + '根达标' : '未达标'
  return '观察 ' + f.closes.length + '/8'
}

export function continuationExport(c?: Continuation | null) {
  const f = c?.follow
  const t = f?.trade
  const complete = f?.window === 'complete'
  const fields: Record<string, unknown> = {
    cont_version: c?.version, cont_observed: c?.observed_at, cont_group: c?.group, cont_reason: c?.reason,
    cont_plan_entry: c?.entry, cont_plan_stop: c?.stop, cont_s1: c?.s1, cont_atr14: c?.atr14,
    cont_a_bars: c?.a_bars, cont_a_atr: c?.a_atr, cont_speed: c?.speed, cont_b_bars: c?.b_bars,
    cont_b_atr: c?.b_atr, cont_retracement: c?.retracement, cont_space: c?.space,
    cont_efficiency: c?.efficiency, cont_volume_ratio: c?.volume_ratio, cont_volatility_ratio: c?.volatility_ratio,
    original_contract: t?.contract, original_market: t?.market_symbol, original_open: t?.open_ts, original_fill: t?.fill, original_stop: t?.stop,
    original_at_s1: t?.at_s1, original_lots: t?.volume, original_peak: t?.peak, original_peak_atr: t?.peak_extension,
    original_mfe_r: t?.mfe_r, original_mae_r: t?.mae_r, original_exit: t?.exit_ts, original_exits: t?.exits.join(' | '),
    original_risk_cash: t?.risk_cash, original_gross: t?.gross, original_fees: t?.fees,
    original_fee_source: t?.fee_source, original_net: t?.net, original_net_r: t?.net_r, original_included: t?.included,
    cont_window: f?.window, cont_missing: f?.missing, cont_max_atr: f?.max_extension, cont_eighth_atr: f?.eighth,
    cont_hit: complete ? f.first_hit != null : null, cont_sustained: complete && f.eighth != null ? f.eighth >= 1 : null,
    cont_first_hit: f?.first_hit, cont_hit_timing: f?.hit_timing, cont_closes: f && JSON.stringify(f.closes),
  }
  for (const [key, strategy] of Object.entries({original:'n_pattern', p3:'n_p3_v1', p4:'n_p4_v1'})) {
    const ds = Object.entries(f?.decisions ?? {}).filter(([,d]) => d.strategy === strategy)
    for (const k of ['version','revision','status','reason','fill_reason','net_rr','failures'] as const) {
      fields[key + '_' + k] = ds.map(([,d]) => k === 'failures' ? d.failures.join('+') : d[k]).join(' | ')
    }
  }
  fields.cont_decisions = f && JSON.stringify(f.decisions)
  return fields
}
