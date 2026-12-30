import type { KlineRow } from '../types'
import type { IChartApi, ISeriesApi, ISeriesPrimitive, IPrimitivePaneRenderer, Time, UTCTimestamp } from 'lightweight-charts'
import { researchChartTime } from './researchBoxes'

export const states = { ready: '已追平', warmup: '预热中', running: '计算中', queued: '排队中', retry: '待重试', empty: '无行情' }
export const health = { online: '运行中', waiting: '等待启动', stalled: '心跳超时', error: '调度异常' }
export interface Progress {
  input_revision?: number
  symbol: string
  state: keyof typeof states
  n: number
  bar_end: string | null
  generation: number
  elapsed_ms: number | null
  failures: number
  error: string | null
  retry_s: number | null
}
export interface ZoneMonitor {
  health: keyof typeof health
  age_s: number | null
  rows: Progress[]
  version: string
}
type Edges = [number, number, number, number]
type Band = { id: number; slot: string; role: number; e: Edges; broken?: number | null }
interface Reaction {
  verdict?: { kind?: string; state?: string; direction?: string; reason?: string; accepted?: boolean
    ds1?: { pass: boolean; highQuality: boolean } }
  rc5?: { route: string }
  conflict?: boolean
}
export interface ZoneSnapshot {
  continuous?: KlineRow[]
  contract?: string
  first_main?: string
  rows: KlineRow[]
  generation: number
  symbol: string
  timeframe: '15m'
  bar_end: string
  latest_closed: string | null
  caught_up: boolean
  tick: number
  origin: string
  latest: Reaction & { n: number; warmup?: number; bands: Band[]; changes?: { why: string }[] }
  events: { bar_end: string; observation: Reaction & { bands: [number,string,number,Edges,number|null][] } }[]
}
export function reactionText(r: Reaction) {
  const v = r.verdict
  return [r.conflict && '方向冲突', v?.direction, v?.kind, v?.accepted ? '常规候选' : v?.state,
    v?.ds1 && ('D-S1 ' + (v.ds1.highQuality ? '高质量' : v.ds1.pass ? '通过' : '未通过')),
    r.rc5 && 'R-C5 ' + r.rc5.route].filter(Boolean).join(' · ')
}

export type ZoneLayer = { end: string; areas: { label: string; color: string; broken: boolean; start: string; prices: number[] }[] }
// Use only the contiguous suffix of the selected area's observed identity and edges.
// A truncated event tail must never imply a zone was visible earlier.
export function zoneLayer(s: ZoneSnapshot, at: string, first: string): ZoneLayer {
  const events = s.events.filter(e => e.bar_end <= at)
  const bands: Band[] = at === s.bar_end ? s.latest.bands : events[0]?.bar_end === at
    ? events[0].observation.bands.map(([id, slot, role, e, broken]) => ({id, slot, role, e, broken})) : []
  const areas = bands.map(b => {
    let start = at
    for (const event of events) {
      if (!event.observation.bands.some(([id, slot, role, edges, broken]) =>
        id === b.id && slot === b.slot && role === b.role && (broken ?? null) === (b.broken ?? null)
        && b.e.every((price, i) => edges[i] === price))) break
      start = event.bar_end
    }
    return { start: start < first ? first : start, broken: !!b.broken,
      prices: b.e.map(x => Number((x * s.tick).toFixed(8))),
      color: b.broken ? '#64748b' : b.role === 1 ? '#c24d34' : '#087b77',
      label: b.slot + ' · ' + (b.broken ? '已收破' : b.role === 1 ? '压力' : '支撑') }
  })
  return { end: at, areas }
}

export function liveZoneOverlay(chart: IChartApi, candles: ISeriesApi<'Candlestick'>, layer: ZoneLayer): ISeriesPrimitive<Time> {
  const renderer: IPrimitivePaneRenderer = {
    draw(target) {
      target.useMediaCoordinateSpace(({context: ctx, mediaSize}) => {
        const x = (ts: string) => chart.timeScale().timeToCoordinate(researchChartTime(ts) as UTCTimestamp)
        const end = x(layer.end)
        if (end === null || end < 0) return
        ctx.save()
        ctx.font = 'bold 11px sans-serif'
        for (const area of layer.areas) {
          const start = x(area.start)
          const [lo, a, b, hi] = area.prices.map(p => candles.priceToCoordinate(p))
          if (start == null || start > mediaSize.width || lo == null || hi == null || a == null || b == null) continue
          const width = Math.max(4, end - start + 3)
          ctx.fillStyle = ctx.strokeStyle = area.color
          ctx.globalAlpha = .09
          ctx.fillRect(start, hi, width, Math.max(1, lo - hi))
          ctx.globalAlpha = .19
          ctx.fillRect(start, b, width, Math.max(1, a - b))
          ctx.globalAlpha = .85
          ctx.setLineDash(area.broken ? [4, 3] : [])
          ctx.strokeRect(start, hi, width, Math.max(1, lo - hi))
          if (end < mediaSize.width - 53) ctx.fillText(area.label, end + 6, (hi + lo) / 2 + 4)
        }
        ctx.restore()
      })
    },
  }
  return { paneViews: () => [{ renderer: () => renderer, zOrder: () => 'bottom' }] }
}
