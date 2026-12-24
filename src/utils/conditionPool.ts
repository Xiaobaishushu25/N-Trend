import type { ConditionPoolRow, StrategyDiagnostics, StrategyEntryDecision } from '../types'

export const chaseRejectionFallback = {
  category: '追价保护',
  text: '报单前价格超追价限制，信号终止',
  tooltip: '报单前检查发现价格超出允许的追价范围，本信号已终止。',
}

const chasePriceFormat = new Intl.NumberFormat('zh-CN', { useGrouping: false, maximumFractionDigits: 6 })

function formatDecisionTimestamp(ts?: number): string | undefined {
  if (typeof ts !== 'number' || !Number.isFinite(ts) || ts <= 0) return undefined
  const shifted = new Date((ts + 8 * 3600) * 1000)
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${pad(shifted.getUTCMonth() + 1)}-${pad(shifted.getUTCDate())} ${pad(shifted.getUTCHours())}:${pad(shifted.getUTCMinutes())}:${pad(shifted.getUTCSeconds())}`
}

export function chaseRejectionNote(decision?: StrategyEntryDecision): ConditionPoolRow['chase_rejection_note'] {
  const detail = decision?.reason === 'unfilled' ? decision.chase_limit : undefined
  if (!detail) return undefined

  const phase = {
    trigger_quote: '触价检查',
    pre_submit_quote: '报单前盘口复核',
    proposed_limit: '拟报限价复核',
  }[detail.phase]
  const priceSource = { ask: '卖一价', bid: '买一价', last: '最新价', limit: '拟报限价' }[detail.price_source]
  const { checked_price, reference_price, limit_price, max_deviation, excess } = detail
  if (!phase || !priceSource || ![checked_price, reference_price, limit_price, max_deviation, excess].every(Number.isFinite)) {
    return undefined
  }

  const format = (price: number) => chasePriceFormat.format(price)
  const comparison = detail.side === 'buy' ? '高于追价上限' : '低于追价下限'
  const checkedAt = formatDecisionTimestamp(decision?.at)
  const quoteAt = formatDecisionTimestamp(detail.quote?.timestamp)
  const textSuffix = checkedAt ? `（检查于 ${checkedAt}）` : ''
  const tooltipTimes = [
    checkedAt ? `检查时间 ${checkedAt}` : '',
    quoteAt ? `盘口行情 ${quoteAt}` : '',
  ].filter(Boolean)
  const tooltipSuffix = tooltipTimes.length ? ` ${tooltipTimes.join('，')}。` : ''
  return {
    text: `${priceSource} ${format(checked_price)} ${comparison} ${format(limit_price)}，信号终止${textSuffix}`,
    tooltip: `${phase}。计划入场价 ${format(reference_price)}，允许偏离 ${format(max_deviation)} 点，本次超出 ${format(excess)} 点。${tooltipSuffix}`,
  }
}

function number(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : NaN
}

function metric(value: unknown): string {
  const n = number(value)
  return Number.isFinite(n) ? n.toFixed(2) : '未知'
}

function rejectionNote(reason: string, values: Record<string, any>): string {
  const s = values.snapshot || {}
  const warning = values.warning || values
  const risk = number(s.risk ?? warning.risk)
  const tick = number(s.tick ?? warning.tick)
  const minRiskAtr = number(values.min_risk_atr ?? 0.75)
  const maxRiskAtr = number(values.max_risk_atr ?? 2.5)
  const atrRange = minRiskAtr === 0
    ? `大于 0 且不超过 ${metric(maxRiskAtr)}`
    : `${metric(minRiskAtr)}～${metric(maxRiskAtr)}`
  const reasons: Record<string, string> = {
    risk_budget_exceeded: `单手含成本风险超过 ${metric(values.risk_budget_yuan)} 元预算，放弃开仓`,
    delivery_month: `${values.min_v3_clean != null ? 'P4' : 'P3'} 主动避开交割月及已过期合约`,
    contract_expiry_window: '已进入合约到期前的退出窗口，禁止开仓',
    calendar_coverage_ending: '即将超出交易日历覆盖范围，停止开仓',
    v3_score_below_min: `V3-Clean 综合评分 ${metric(values.v3_clean)} 低于 ${metric(values.min_v3_clean ?? 38)} 门槛`,
    energy_low_er: '触价时能化板块 ER23 低于高顺门槛',
    energy_not_aligned: '触价时其余七品种累计收益与交易方向不一致或持平',
    energy_unavailable: '触价时缺少有效的能化板块快照',
    v3_clean_unavailable: '预警时点的 V3-Clean 综合评分数据不可用',
    contract_entry_cutoff: '已到该实际合约配置的开仓截止时间',
    contract_metadata_mismatch: '信号与实际合约元数据不一致',
    invalid_actual_contract: '实际月份合约编号无效',
    score_below_min: `评分 ${metric(s.score ?? warning.score)}，低于准入门槛 ${metric(values.min_score ?? 3)}`,
    risk_ticks_below_min: `止损距离 ${metric(risk / tick)} tick，小于准入门槛 10 tick`,
    friction_above20: `预估往返摩擦成本 ${metric(values.friction_yuan)} 元，超过计划风险金额的 20%`,
    atr_unavailable: '预警时点的完整 ATR14 数据不可用',
    atr_out_of_range: `止损距离 / ATR14 为 ${metric(values.risk_atr)}，超出允许区间 ${atrRange}`,
    target_atr_above_max: `${values.min_v3_clean != null ? 'P4' : 'P3'} 计划入场价到 S1 的距离为 ${metric(values.target_atr)} ATR，超过 ${metric(values.max_target_atr)} ATR 上限`,
    atr_pct_below_min: `ATR14 仅占入场价的 ${metric(number(values.atr_pct) * 100)}%，低于波动率门槛 ${metric(number(values.min_atr_pct) * 100)}%`,
    filtered_net_rr_plan: `扣除手续费及滑点后，S1 目标净空间不足 ${metric(values.min_net_rr ?? 1)}R`,
    filtered_holiday_window: '处于节假日禁止开仓窗口',
    filtered_weekend_window: '处于周末禁止开仓窗口',
    calendar_uncovered: '交易日历未覆盖当前时点',
    target_cost_above10: `预估往返成本占计划毛目标空间 ${metric(number(values.cost_to_gross_space) * 100)}%，超过 10%`,
    a_body_net_nonpositive: `A 段排除起点柱后的方向净实体为 ${metric(values.a_body_net_ex_s0)}，未沿交易方向推进`,
    incomplete_warning_bar: '预警柱不是完整的 15 分钟行情',
    stale_warning: '预警超过新信号入场时效，不补开历史交易',
    hour_counter_pre_long_break: '小时强逆向，处于长休市前最后 10 分钟',
  }
  if (reason.startsWith('invalid_input:')) {
    const detail = reason.slice('invalid_input:'.length)
    const message = detail === 'fee_unavailable' ? '缺少该合约的费用参数'
      : detail === 'invalid geometry' ? '信号价格或止损、目标结构无效'
      : detail === 'signal identity missing' ? '信号标识或实际合约不完整'
      : detail.startsWith('missing finite ') ? `信号缺少有效数值：${detail.slice(15)}`
      : `信号输入数据无效（${detail}）`
    return `准入过滤：${message}；本信号不会开仓`
  }
  return `准入过滤：${reasons[reason] || reason}；本信号不会开仓`
}

// Audit rows never enter the execution engine or its confirm/cancel actions.
export function filteredConditionRows(diagnostics: StrategyDiagnostics | null, revision?: string): ConditionPoolRow[] {
  const states = diagnostics?.states
  if (!states || typeof states !== 'object') return []

  // Collect decisions across all revisions for this instance.
  // Prioritize decisions from the current active revision, then by latest timestamp.
  const decisionMap = new Map<string, {
    revision: string
    decision: { reason: string; values: Record<string, any> }
    isCurrent: boolean
    timestamp: number
  }>()

  for (const [rev, state] of Object.entries(states)) {
    const isCurrent = Boolean(revision && rev === revision)
    const decisions = state?.decisions || {}

    for (const [key, decision] of Object.entries(decisions)) {
      if (!decision || typeof decision !== 'object') continue
      const values = decision.values || {}
      const s = values.snapshot || {}
      const warning = values.warning || values
      const ts = number(s.available_at ?? warning.created_at_epoch) || 0

      const existing = decisionMap.get(key)
      if (!existing) {
        decisionMap.set(key, { revision: rev, decision, isCurrent, timestamp: ts })
      } else if (isCurrent && !existing.isCurrent) {
        decisionMap.set(key, { revision: rev, decision, isCurrent, timestamp: ts })
      } else if (!existing.isCurrent && ts >= existing.timestamp) {
        decisionMap.set(key, { revision: rev, decision, isCurrent, timestamp: ts })
      }
    }
  }

  const rows: ConditionPoolRow[] = []
  for (const [key, entry] of decisionMap.entries()) {
    const { revision: decRevision, decision } = entry
    if (decision.reason === 'accepted_warning') continue

    const values = decision.values || {}
    const s = values.snapshot || {}
    const warning = values.warning || values
    const [symbol, direction, , , , warningTs] = key.split('|')

    rows.push({
      id: `filtered:${decRevision}:${key}`,
      signal_key: key,
      event_id: typeof warning.id === 'number' ? warning.id : null,
      symbol: s.symbol || warning.symbol || symbol || '',
      instrument_id: s.instrument || warning.instrument_id || symbol || '',
      direction: s.direction === 'Long' || s.direction === 'long' ? 'up'
        : s.direction === 'Short' || s.direction === 'short' ? 'down' : warning.direction || direction,
      entry_price: number(s.entry ?? warning.entry),
      stop_price: number(s.stop ?? warning.stop),
      target_price: number(s.target ?? warning.target),
      risk: number(s.risk ?? warning.risk),
      score: number(s.score ?? warning.score),
      tier: 'small' as const,
      volume: 0,
      warning_bar_ts: s.warning_ts || warning.warning_ts || warningTs || '',
      created_at: number(s.available_at ?? warning.created_at_epoch) || 0,
      state: 'filtered' as const,
      display_only: true,
      note: rejectionNote(decision.reason, values),
    })
  }

  return rows
}
