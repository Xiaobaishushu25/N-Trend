import type { MarketFeedLevel, MarketFeedRow, MarketHealthResponse } from '../types'

export type MarketTone = 'ok' | 'warn' | 'bad' | 'idle'

/** 颜色分级：绿 / 黄 / 红 / 灰。 */
export function marketTone(level: MarketFeedLevel): MarketTone {
  switch (level) {
    case 'ok':
      return 'ok'
    case 'lagging':
      return 'warn'
    case 'stalled':
    case 'silent':
    case 'disconnected':
      return 'bad'
    default:
      return 'idle'
  }
}

export function formatAge(seconds?: number | null): string {
  if (seconds == null || !Number.isFinite(seconds)) return '—'
  if (seconds < 60) return `${Math.round(seconds)}s`
  if (seconds < 3600) {
    const minutes = Math.floor(seconds / 60)
    const rest = Math.round(seconds % 60)
    return `${minutes}分${rest}秒`
  }
  return `${Math.floor(seconds / 3600)}小时`
}

/** 服务端时代秒 → 本地时分秒。 */
export function formatClock(epochSeconds?: number | null): string {
  if (!epochSeconds) return '—'
  const date = new Date(epochSeconds * 1000)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
}

/**
 * 用本地时钟把服务端给出的"距今秒数"继续往前推，
 * 这样两次轮询之间标签仍会从 5s 走到 6s，不会看起来卡住。
 */
export function liveAge(row: MarketFeedRow | null, fetchedAt: number, now: number): number | null {
  if (!row || row.secs_since_quote == null) return null
  const drift = fetchedAt > 0 ? Math.max(0, (now - fetchedAt) / 1000) : 0
  return row.secs_since_quote + drift
}

/**
 * 判定规则与服务端保持一致（服务端用于日志/接口，前端用于每秒重绘）：
 * 休市/暂停/无订阅 → 灰；≤5s 绿；5~15s 黄；>15s 红。
 */
export function marketState(
  row: MarketFeedRow | null,
  age: number | null,
  okSeconds = 5,
  lagSeconds = 15,
): { level: MarketFeedLevel; label: string; tone: MarketTone } {
  if (!row) return { level: 'idle', label: '行情未观测', tone: 'idle' }
  if (!row.session_open) return { level: 'closed', label: '休市', tone: 'idle' }
  if (row.paused) return { level: 'paused', label: '实例已暂停', tone: 'idle' }
  if (row.contracts === 0) return { level: 'idle', label: '无订阅合约', tone: 'idle' }
  const bridge = row.bridge
  // 只有"本实例桥接就是当前供数方"时，桥接状态才参与判定。
  // 否则用天勤、或由别的实例端口供数时，桥接好坏会造成假红。
  if (row.bridge_is_feed && bridge && bridge.observed && (!bridge.connected || !bridge.logged_in)) {
    return { level: 'disconnected', label: '行情断开', tone: 'bad' }
  }
  if (age == null) return { level: 'stalled', label: '尚未收到行情', tone: 'bad' }
  if (age <= okSeconds) {
    return { level: 'ok', label: `行情正常 ${Math.round(age)}s`, tone: 'ok' }
  }
  if (age <= lagSeconds) {
    return { level: 'lagging', label: `行情延迟 ${formatAge(age)}`, tone: 'warn' }
  }
  if (row.bridge_is_feed && bridge?.seq_advancing) {
    return { level: 'silent', label: `本实例无行情 ${formatAge(age)}`, tone: 'bad' }
  }
  return { level: 'stalled', label: `已登录但行情停更 ${formatAge(age)}`, tone: 'bad' }
}

/** 悬停详情：把判定依据全部摊开，避免"看起来正常但其实是空转"。 */
export function marketTooltip(
  row: MarketFeedRow | null,
  age: number | null,
  health: MarketHealthResponse | null,
): string {
  if (!row) return '尚未取得该实例的行情观测数据（服务端可能仍在启动）'
  const lines = [
    `执行行情：${row.quote_source === 'ctp' ? 'CTP 极速行情' : '天勤行情'}`,
    `最近一笔行情：${formatClock(row.last_quote_at)}（${formatAge(age)}前）`,
    `最近一笔合约：${row.last_instrument || '—'}`,
    `近 1 分钟收到：${row.quotes_last_minute} 笔`,
    `订阅合约：${row.contracts} 个`,
  ]
  if (row.bridge) {
    const b = row.bridge
    lines.push(
      `桥接端口：${b.port}（${b.logged_in ? '已登录' : b.connected ? '已连接未登录' : '未连接'}${row.bridge_is_feed ? '' : '，非当前供数方'}）`,
      `桥接最近 tick：${formatClock(b.last_tick_at)}（${formatAge(b.secs_since_tick)}前）`,
      `事件序列号：${b.latest_seq_id}（近 10 秒${b.seq_advancing ? '在增长' : '无增长'}，近 1 分钟 +${b.seq_delta_60s}）`,
      `桥接订阅：${b.subscribed_count} 个`,
    )
  } else if (row.port) {
    lines.push(`桥接端口：${row.port}（未采到行情健康）`)
  }
  if (row.quote_source === 'tianqin') {
    lines.push('该实例使用天勤行情，CTP 桥接状态仅供参考')
  }
  if (health?.route?.port && row.port && health.route.port !== row.port) {
    lines.push(`注意：全局执行行情流由 ${health.route.port} 供数，不是本实例的 ${row.port}`)
  }
  return lines.join('\n')
}
