import { defineStore } from 'pinia'
import { api } from '../services/api'
import type {
  ReviewInstanceBrief,
  ReviewInstanceOverviewResponse,
  ReviewInstanceSummaryResponse,
  ReviewSignalInstances,
  ReviewSummary,
  SignalRef,
} from '../types/review'

/** 服务端轨迹索引 45 秒过期；前端保持同样节奏，避免反复穿透。 */
const BRIEFS_TTL_MS = 45_000
const BRIEFS_LIMIT = 1000
const DETAIL_TTL_MS = 45_000
const DETAIL_LRU = 50

function signalRef(row: ReviewSummary): SignalRef {
  return {
    event_id: row.event_id,
    symbol: row.symbol,
    direction: row.direction,
    warning_ts: row.warning_ts,
    entry_score: row.scores?.old ?? null,
  }
}

function batchError(e: unknown): string {
  const text = (e instanceof Error ? e.message : String(e)).replace(/^Error:\s*/, '')
  return text.includes('not found') || text.includes('未知命令')
    ? '当前客户端不支持实例对照，请将客户端与服务端升级到同一版本。'
    : text
}

let briefsInFlight: Promise<void> | null = null
let briefsInFlightKey = ''
let briefsRequest = 0
let summaryInFlight: Promise<void> | null = null
let summaryInFlightKey = ''
const detailInFlight = new Map<number, Promise<void>>()

const ORDER_STORAGE_KEY = 'ntrend.review.instanceOrder.v1'
function loadSavedOrder(): string[] {
  try {
    const parsed = JSON.parse(localStorage.getItem(ORDER_STORAGE_KEY) || '[]')
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === 'string') : []
  } catch {
    return []
  }
}

/** 绩效总览当前视角：记住上次选中的实例（空串表示基准回放）。 */
const PERSPECTIVE_STORAGE_KEY = 'ntrend.review.instancePerspective.v1'
function loadSavedPerspective(): string {
  try {
    const saved = localStorage.getItem(PERSPECTIVE_STORAGE_KEY)
    return typeof saved === 'string' ? saved : ''
  } catch {
    return ''
  }
}

export const useReviewInstancesStore = defineStore('review-instances', {
  state: () => ({
    briefs: {} as Record<number, ReviewInstanceBrief[]>,
    briefStamps: {} as Record<number, { time: number; key: string }>,
    briefsAvailable: true,
    briefsLoading: false,
    briefsError: '',
    instanceOrder: loadSavedOrder(),
    /** 绩效总览当前视角的实例 id；空串为基准回放。 */
    perspective: loadSavedPerspective(),

    details: {} as Record<number, ReviewSignalInstances>,
    detailAt: {} as Record<number, number>,
    detailOrder: [] as number[],
    detailLoading: {} as Record<number, boolean>,
    detailError: '',

    summary: null as ReviewInstanceSummaryResponse | null,
    summaryKey: '',
    summaryAt: 0,
    summaryLoading: false,
    summaryError: '',

    overviews: {} as Record<string, ReviewInstanceOverviewResponse>,
    overviewLoading: false,
    overviewError: '',
  }),
  getters: {
    knownInstances(state): { instance_id: string; instance_name: string; strategy_id: string }[] {
      const seen = new Map<string, { instance_id: string; instance_name: string; strategy_id: string }>()
      for (const list of Object.values(state.briefs)) {
        for (const b of list) {
          if (!seen.has(b.instance_id)) {
            seen.set(b.instance_id, {
              instance_id: b.instance_id,
              instance_name: b.instance_name,
              strategy_id: b.strategy_id,
            })
          }
        }
      }
      const all = [...seen.values()]
      const orderMap = new Map(state.instanceOrder.map((id, idx) => [id, idx]))
      return all.sort((a, b) => {
        const ia = orderMap.get(a.instance_id)
        const ib = orderMap.get(b.instance_id)
        if (ia != null && ib != null) return ia - ib
        if (ia != null) return -1
        if (ib != null) return 1
        if (a.instance_id === 'default') return -1
        if (b.instance_id === 'default') return 1
        return (a.instance_name || a.instance_id).localeCompare(b.instance_name || b.instance_id, 'zh-CN')
      })
    },
  },
  actions: {
    /** 记住绩效总览的视角；空串表示基准回放，直接清掉存储。 */
    setPerspective(instanceId: string) {
      this.perspective = instanceId || ''
      try {
        if (this.perspective) localStorage.setItem(PERSPECTIVE_STORAGE_KEY, this.perspective)
        else localStorage.removeItem(PERSPECTIVE_STORAGE_KEY)
      } catch {
        // ignore storage error
      }
    },
    setInstanceOrder(order: string[]) {
      this.instanceOrder = [...order]
      try {
        localStorage.setItem(ORDER_STORAGE_KEY, JSON.stringify(this.instanceOrder))
      } catch {
        // ignore storage error
      }
    },
    resetInstanceOrder() {
      this.instanceOrder = []
      try {
        localStorage.removeItem(ORDER_STORAGE_KEY)
      } catch {
        // ignore storage error
      }
    },
    signalRef(row: ReviewSummary) {
      return signalRef(row)
    },
    /** 当前页徽标：只请求缺失或过期的信号，结果按 event_id 合并。 */
    async loadBriefs(rows: ReviewSummary[], force = false) {
      if (!rows.length) return
      const now = Date.now()
      const signals = rows.map(signalRef).filter(signal => {
        const stamp = this.briefStamps[signal.event_id]
        return force || !stamp || now - stamp.time >= BRIEFS_TTL_MS || stamp.key !== JSON.stringify(signal)
      })
      if (!signals.length) return
      const key = JSON.stringify(signals)
      if (briefsInFlight && briefsInFlightKey === key) return briefsInFlight
      this.briefsLoading = true
      this.briefsError = ''
      const request = ++briefsRequest
      briefsInFlightKey = key
      briefsInFlight = (async () => {
        try {
          const response = await api.reviewInstancesBatch({ signals, refresh: force })
          if (request !== briefsRequest) return
          this.briefsAvailable = response.available
          const time = Date.now()
          for (const signal of signals) {
            this.briefs[signal.event_id] = response.items[signal.event_id] ?? []
            this.briefStamps[signal.event_id] = { time, key: JSON.stringify(signal) }
          }
          const ids = Object.keys(this.briefStamps).map(Number)
          if (ids.length > BRIEFS_LIMIT) {
            ids.sort((a, b) => this.briefStamps[b].time - this.briefStamps[a].time)
            for (const id of ids.slice(BRIEFS_LIMIT)) {
              delete this.briefStamps[id]
              delete this.briefs[id]
            }
          }
        } catch (e) {
          if (request === briefsRequest) this.briefsError = batchError(e)
        } finally {
          if (request === briefsRequest) {
            this.briefsLoading = false
            briefsInFlight = null
            briefsInFlightKey = ''
          }
        }
      })()
      return briefsInFlight
    },
    /** 单个信号的完整实例轨迹；详情抽屉按需加载，最多保留 50 条。 */
    async loadDetail(row: ReviewSummary, force = false) {
      const eventId = row.event_id
      const cached = this.details[eventId]
      if (!force && cached && Date.now() - (this.detailAt[eventId] || 0) < DETAIL_TTL_MS) return
      const running = detailInFlight.get(eventId)
      if (running) return running
      this.detailError = ''
      this.detailLoading[eventId] = true
      const task = (async () => {
        try {
          const detail = await api.reviewSignalInstances(eventId, force)
          this.details[eventId] = detail
          this.detailAt[eventId] = Date.now()
          this.detailOrder = [eventId, ...this.detailOrder.filter((id) => id !== eventId)].slice(0, DETAIL_LRU)
          for (const id of Object.keys(this.details).map(Number)) {
            if (!this.detailOrder.includes(id)) {
              delete this.details[id]
              delete this.detailAt[id]
            }
          }
        } catch (e) {
          this.detailError = batchError(e)
        } finally {
          delete this.detailLoading[eventId]
          detailInFlight.delete(eventId)
        }
      })()
      detailInFlight.set(eventId, task)
      return task
    },
    /** 实例对照页聚合；event_ids 为空表示快照内全部信号。 */
    async loadSummary(snapshotId: string, eventIds: number[] = [], force = false) {
      if (!snapshotId) return
      const key = `${snapshotId}:${eventIds.length ? eventIds.join(',') : '*'}`
      if (!force && this.summaryKey === key && this.summary && Date.now() - this.summaryAt < BRIEFS_TTL_MS) return
      if (!force && summaryInFlight && summaryInFlightKey === key) return summaryInFlight
      this.summaryLoading = true
      this.summaryError = ''
      summaryInFlightKey = key
      summaryInFlight = (async () => {
        try {
          const summary = await api.reviewInstancesSummary({
            snapshot_id: snapshotId,
            event_ids: eventIds,
            refresh: force,
          })
          this.summary = summary
          this.summaryKey = key
          this.summaryAt = Date.now()
        } catch (e) {
          this.summaryError = batchError(e)
        } finally {
          this.summaryLoading = false
          summaryInFlight = null
          summaryInFlightKey = ''
        }
      })()
      return summaryInFlight
    },
    /** 单个实盘实例在当前快照下的总览统计、权益曲线与多维分组。 */
    async loadOverview(snapshotId: string, instanceId: string, dimension?: string, force = false) {
      if (!snapshotId || !instanceId) return null
      const key = `${snapshotId}:${instanceId}:${dimension || ''}`
      if (!force && this.overviews[key]) return this.overviews[key]
      this.overviewLoading = true
      this.overviewError = ''
      try {
        const res = await api.reviewInstanceOverview({
          snapshot_id: snapshotId,
          instance_id: instanceId,
          dimension,
          refresh: force,
        })
        this.overviews[key] = res
        return res
      } catch (e) {
        this.overviewError = batchError(e)
        return null
      } finally {
        this.overviewLoading = false
      }
    },
    /** 复盘结果版本变化或手动刷新时整体失效。 */
    invalidate() {
      this.briefs = {}
      briefsRequest++
      this.briefStamps = {}
      this.briefsLoading = false
      briefsInFlightKey = ''
      briefsInFlight = null
      this.details = {}
      this.detailAt = {}
      this.detailOrder = []
      this.summary = null
      this.summaryKey = ''
      this.summaryAt = 0
      this.overviews = {}
      this.overviewError = ''
    },
  },
})
