import type { ReviewInstanceBrief } from '../types/review'
import { fmtR } from './format'

export interface InstanceStatusMeta {
  label: string
  /** 徽标底色与文字色 */
  color: string
  background: string
  /** 列表筛选/图例用的分组色调 */
  group: 'traded' | 'pending' | 'blocked' | 'idle'
}

export const INSTANCE_STATUS_META: Record<string, InstanceStatusMeta> = {
  opened: { label: '已开仓', color: '#0f5ecf', background: '#eaf3ff', group: 'traded' },
  holding: { label: '持仓中', color: '#b45309', background: '#fff7e6', group: 'traded' },
  conditional: { label: '条件中', color: '#6d28d9', background: '#f3efff', group: 'pending' },
  rejected: { label: '未通过', color: '#b42318', background: '#fff1f0', group: 'blocked' },
  expired: { label: '已失效', color: '#667085', background: '#f2f4f7', group: 'blocked' },
  not_routed: { label: '未参与', color: '#8a94a6', background: '#f7f8fa', group: 'idle' },
  unknown: { label: '未知', color: '#98a2b3', background: '#f7f8fa', group: 'idle' },
}

export function instanceStatus(status: string): InstanceStatusMeta {
  return INSTANCE_STATUS_META[status] ?? INSTANCE_STATUS_META.unknown
}

const REASON_LABELS: Record<string, string> = {
  opened: '已开仓',
  holding: '持仓中',
  not_routed_before_instance: '早于实例创建',
  not_routed_before_execution: '早于实盘接入',
  not_routed_paused: '实例暂停',
  not_routed_score_below_min: '评分低于门槛',
  not_routed_unknown: '未路由，原因未记录',
  score_below_min: '评分低于门槛',
  atr_out_of_range: 'ATR 不在区间',
  filtered_net_rr_plan: '净盈亏比不足',
  risk_ticks_below_min: '风险跳数不足',
  risk_budget_exceeded: '风险预算不足',
  friction_above20: '成本占比过高',
  unfilled: '未成交',
  invalidated: '入场前失效',
  untriggered: '未触发',
  canceled: '已撤销',
  plan_reason: '计划原因',
  condition_note: '条件备注',
  awaiting_trigger: '等待触发',
  awaiting_fill: '等待成交',
  condition_unknown: '条件状态未知',
  unknown: '未知',
}

/** 机器原因码 → 中文；未知码原样返回，避免吞掉服务端新增原因。 */
export function instanceReasonLabel(code: string, text?: string): string {
  if (!code) return text || '—'
  const label = REASON_LABELS[code] ?? code
  return text && text !== code ? `${label}（${text}）` : label
}

/** 徽标短名：优先策略系列，其次实例名，最后实例 ID。 */
export function instanceShortLabel(brief: Pick<ReviewInstanceBrief, 'instance_id' | 'instance_name' | 'strategy_id'>): string {
  const name = brief.instance_name || ''
  const sid = (brief.strategy_id || '').toLowerCase()
  if (brief.instance_id === 'default' || name.includes('默认')) return '默'
  if (sid.includes('p3')) return 'P3'
  if (sid.includes('p2')) return 'P2'
  if (sid.includes('p4')) return 'P4'
  if (sid.includes('b5')) return 'B5'
  if (sid.includes('n_pattern') || sid.includes('n-pattern')) return 'N'
  return name.trim().slice(0, 2) || brief.instance_id.slice(0, 2)
}

/** 徽标悬浮说明：实例、状态、原因、实际R与开仓时间。 */
export function instanceBadgeTitle(brief: ReviewInstanceBrief): string {
  const status = instanceStatus(brief.status)
  const parts = [brief.instance_name || brief.instance_id, status.label]
  if (brief.reason_code) parts.push(instanceReasonLabel(brief.reason_code))
  if (brief.r_multiple != null) parts.push(fmtR(brief.r_multiple))
  if (brief.opened_at) parts.push(brief.opened_at)
  return parts.join(' · ')
}

/** 当前页徽标汇总：x 个实例中 y 个有交易（开仓或持仓）。 */
export function instanceSummary(briefs: ReviewInstanceBrief[] | undefined): { total: number; traded: number; label: string } {
  const list = briefs ?? []
  const traded = list.filter((brief) => brief.status === 'opened' || brief.status === 'holding').length
  return { total: list.length, traded, label: list.length ? `${traded}/${list.length} 开仓` : '—' }
}

/** 状态排序：有交易 → 条件中 → 被拒/失效 → 未参与，保证多实例时高信息量在前。 */
export function sortInstanceBriefs(briefs: ReviewInstanceBrief[]): ReviewInstanceBrief[] {
  const weight = (status: string) => {
    switch (status) {
      case 'holding':
        return 0
      case 'opened':
        return 1
      case 'conditional':
        return 2
      case 'rejected':
        return 3
      case 'expired':
        return 4
      case 'not_routed':
        return 5
      default:
        return 6
    }
  }
  return [...briefs].sort((a, b) => weight(a.status) - weight(b.status))
}
