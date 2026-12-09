import type { ReviewInstanceBrief } from '../types/review'
import { fmtR } from './format'

export interface InstanceStatusMeta {
  label: string
  /** 徽标底色、文字色与边框色 */
  color: string
  background: string
  border: string
  /** 列表筛选/图例用的分组色调 */
  group: 'traded' | 'pending' | 'blocked' | 'idle'
}

export const INSTANCE_STATUS_META: Record<string, InstanceStatusMeta> = {
  opened: { label: '已开仓', color: '#1d4ed8', background: '#eff6ff', border: '#bfdbfe', group: 'traded' },
  holding: { label: '持仓中', color: '#b45309', background: '#fffbeb', border: '#fde68a', group: 'traded' },
  conditional: { label: '条件中', color: '#6d28d9', background: '#f5f3ff', border: '#ddd6fe', group: 'pending' },
  rejected: { label: '未通过', color: '#475569', background: '#f1f5f9', border: '#cbd5e1', group: 'blocked' },
  expired: { label: '已失效', color: '#64748b', background: '#f8fafc', border: '#e2e8f0', group: 'blocked' },
  not_routed: { label: '未参与', color: '#94a3b8', background: '#f8fafc', border: '#e2e8f0', group: 'idle' },
  unknown: { label: '未知', color: '#94a3b8', background: '#f8fafc', border: '#e2e8f0', group: 'idle' },
}

export function instanceStatus(status: string): InstanceStatusMeta {
  return INSTANCE_STATUS_META[status] ?? INSTANCE_STATUS_META.unknown
}

/** 胶囊视觉样式：已产生实盘盈亏时按红涨绿跌着色（盈利=红，亏损=绿），否则按状态中性着色。 */
export function instanceBadgeStyle(brief: Pick<ReviewInstanceBrief, 'status' | 'r_multiple' | 'reason_code'>): {
  color: string
  background: string
  borderColor: string
  dotColor: string
} {
  if (brief.r_multiple != null && Number.isFinite(brief.r_multiple)) {
    if (brief.r_multiple > 0) {
      return { color: '#dc2626', background: '#fef2f2', borderColor: '#fecaca', dotColor: '#dc2626' }
    }
    if (brief.r_multiple < 0) {
      return { color: '#15803d', background: '#f0fdf4', borderColor: '#bbf7d0', dotColor: '#15803d' }
    }
    return { color: '#334155', background: '#f1f5f9', borderColor: '#cbd5e1', dotColor: '#64748b' }
  }
  // 条件单已触发、正在等成交：和“等触发/没参与”区分开，避免被误读成完全没有动作。
  if (brief.status === 'conditional' && brief.reason_code === 'awaiting_fill') {
    return { color: '#b45309', background: '#fffbeb', borderColor: '#fde68a', dotColor: '#b45309' }
  }
  const meta = instanceStatus(brief.status)
  return { color: meta.color, background: meta.background, borderColor: meta.border, dotColor: meta.color }
}

const SHORT_REASON_LABELS: Record<string, string> = {
  score_below_min: '分低',
  not_routed_score_below_min: '分低',
  atr_out_of_range: 'ATR',
  filtered_net_rr_plan: '盈亏比',
  risk_ticks_below_min: '跳数',
  risk_budget_exceeded: '预算',
  friction_above20: '成本',
  unfilled: '未成',
  invalidated: '失效',
  untriggered: '未触',
  canceled: '已撤',
  awaiting_trigger: '待触',
  awaiting_fill: '待成',
  not_routed_paused: '暂停',
  not_routed_before_instance: '早于',
  not_routed_before_execution: '未接入',
}

/** 胶囊内展示的精简状态/原因文本 */
export function instanceBadgeCompactText(brief: ReviewInstanceBrief): string {
  if (brief.r_multiple != null && Number.isFinite(brief.r_multiple)) {
    return `${brief.r_multiple >= 0 ? '+' : ''}${brief.r_multiple.toFixed(2)}R`
  }
  if (brief.status === 'holding') return '持仓'
  if (brief.status === 'opened') return '开仓'
  if (brief.status === 'conditional') return SHORT_REASON_LABELS[brief.reason_code] || '条件'
  if (brief.reason_code && SHORT_REASON_LABELS[brief.reason_code]) {
    return SHORT_REASON_LABELS[brief.reason_code]
  }
  if (brief.status === 'rejected') return '拦截'
  if (brief.status === 'expired') return '失效'
  if (brief.status === 'not_routed') return '未入'
  return ''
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
  condition_note: '条件单备注',
  awaiting_trigger: '等待触发',
  awaiting_fill: '等待成交',
  condition_unknown: '条件状态未知',
  unknown: '未知',
}

/**
 * 条件单 note 形如 `entry_timeout: 停止开仓并撤销未成交剩余量`：
 * 冒号前是机器码，冒号后是原文。这里把机器码翻成"发生了什么"，
 * 而不是把原文直接摆在原因栏里。
 */
const NOTE_CODE_LABELS: Record<string, { label: string; hint: string }> = {
  entry_timeout: {
    label: '入场挂单超时',
    hint: '入场单挂出后到等待时限仍未成交，已撤销剩余挂单并停止继续开仓',
  },
}

/** 没有机器码前缀的备注（直接写入的中文句子），按包含的关键片段匹配。 */
const NOTE_TEXT_LABELS: Array<{ match: string; label: string }> = [
  { match: '报单前行情已越过止损', label: '入场前已破止损' },
  { match: '超入场滑点限制', label: '入场价超出追价上限' },
  { match: '入场筛选', label: '止损距离不足' },
  { match: '撤单未确认', label: '撤单未确认' },
  { match: '提交结果未知', label: '报单结果未知' },
]

const NOTE_PREFIX = /^([a-z][a-z0-9_]*)\s*[:：]\s*([\s\S]*)$/

/** 拆解条件单备注；认得就翻成"发生了什么"，认不得就用备忘记述本身当原因。 */
function noteReason(note?: string): { label: string; detail: string } {
  const raw = (note ?? '').trim()
  if (!raw) return { label: '条件单备注', detail: '条件单备注' }
  const matched = NOTE_PREFIX.exec(raw)
  const body = (matched ? matched[2].trim() : raw) || raw
  const byCode = matched ? NOTE_CODE_LABELS[matched[1]] : undefined
  if (byCode) return { label: byCode.label, detail: `${byCode.label}：${byCode.hint}` }
  const byText = NOTE_TEXT_LABELS.find((item) => body.includes(item.match))
  if (byText) return { label: byText.label, detail: `${byText.label}：${body}` }
  // 自由文本：取第一个短句当原因名，整句留作展开说明，避免把字段名当原因。
  const clause = (body.split(/[，,；;。！？!?、]/)[0].trim() || body).slice(0, 18)
  return { label: clause, detail: body }
}

/** 原因短名：表格列用，避免长句撑破列宽。 */
export function instanceReasonShort(code: string, text?: string): string {
  if (!code) return text || '—'
  if (code === 'condition_note') return noteReason(text).label
  return REASON_LABELS[code] ?? code
}

/** 该原因码是否有中文短语可映射；没有就保留服务端原码，避免瞎猜。 */
export function isKnownReasonCode(code: string): boolean {
  return code === 'condition_note' || Object.prototype.hasOwnProperty.call(REASON_LABELS, code)
}

/** 机器原因码 → 中文；未知码原样返回，避免吞掉服务端新增原因。 */
export function instanceReasonLabel(code: string, text?: string): string {
  if (!code) return text || '—'
  if (code === 'condition_note') return noteReason(text).detail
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
  if (brief.reason_code) parts.push(instanceReasonLabel(brief.reason_code, brief.reason_text))
  if (brief.r_multiple != null) parts.push(fmtR(brief.r_multiple))
  if (brief.opened_at) parts.push(brief.opened_at)
  return parts.join(' · ')
}

export interface InstanceSummary {
  total: number
  /** 已开仓或持仓 */
  traded: number
  /** 条件中：等待触发或等待成交 */
  pending: number
  /** 条件中里已经触发、正在等成交的数量 */
  fillPending: number
  label: string
}

/** 当前页徽标汇总：x 个实例中 y 个有交易（开仓或持仓），z 个仍在条件中。 */
export function instanceSummary(briefs: ReviewInstanceBrief[] | undefined): InstanceSummary {
  const list = briefs ?? []
  const traded = list.filter((brief) => brief.status === 'opened' || brief.status === 'holding').length
  const pending = list.filter((brief) => brief.status === 'conditional').length
  const fillPending = list.filter(
    (brief) => brief.status === 'conditional' && brief.reason_code === 'awaiting_fill',
  ).length
  return {
    total: list.length,
    traded,
    pending,
    fillPending,
    label: list.length ? `${traded}/${list.length} 成${pending ? ` · ${pending} 待` : ''}` : '—',
  }
}

/** 按用户自定义顺序或默认固定顺序排列实例，确保表格胶囊、实例表现卡与战绩榜的顺序一致。 */
export function sortInstanceBriefs<
  T extends Pick<ReviewInstanceBrief, 'instance_id' | 'instance_name' | 'strategy_id'>,
>(briefs: T[], customOrder?: string[]): T[] {
  const orderMap = customOrder?.length ? new Map(customOrder.map((id, idx) => [id, idx])) : null
  return [...briefs].sort((a, b) => {
    if (orderMap) {
      const ia = orderMap.get(a.instance_id)
      const ib = orderMap.get(b.instance_id)
      if (ia != null && ib != null) return ia - ib
      if (ia != null) return -1
      if (ib != null) return 1
    }
    if (a.instance_id === 'default' && b.instance_id !== 'default') return -1
    if (b.instance_id === 'default' && a.instance_id !== 'default') return 1
    return (a.instance_name || a.instance_id).localeCompare(b.instance_name || b.instance_id, 'zh-CN')
  })
}
