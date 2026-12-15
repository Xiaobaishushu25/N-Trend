import { defineStore } from 'pinia'
import { api } from '../services/api'
import { notify } from '../utils/notify'
import { useSettingsStore } from './settings'
import { useSymbolsStore } from './symbols'
import type { PatternEvent, ScanResult, SingleBarEvent, SymbolScanDelta } from '../types'
import { normalizeSingleBar, isExpired } from '../utils/singleBar'
import { isV3MidFavorable } from '../utils/signalQuality'

const ACTIVE_STATES = new Set(['pending', 'triggered'])

function activeSignals(rows: PatternEvent[]): PatternEvent[] {
  return rows.filter((e) => ACTIVE_STATES.has(e.state))
}

let cleanupInterval: ReturnType<typeof setInterval> | null = null
let latestRefreshPromise: Promise<void> | null = null

function ensureCleanup(store: { cleanupSingleBars: () => void }) {
  if (cleanupInterval != null || typeof window === 'undefined') return
  cleanupInterval = setInterval(() => store.cleanupSingleBars(), 30_000)
}

function toNotificationSignal(e: PatternEvent, name: string, quality?: PatternEvent['quality']) {
  return {
    code: e.symbol,
    name,
    direction: e.direction,
    level: e.level,
    grade: e.grade,
    score: e.entry_score,
    v3_score: quality?.v3?.v3_clean ?? null,
    v3_mid_favorable: isV3MidFavorable(quality),
    entry: e.entry,
    stop: e.stop,
    target: e.target,
  }
}

export const useScansStore = defineStore('scans', {
  state: () => ({
    latest: null as ScanResult | null,
    latestSignals: [] as PatternEvent[],
    singleBars: new Map<string, SingleBarEvent>(),
    running: false,
  }),
  actions: {
    async runScanFast(): Promise<boolean> {
      if (this.running) return false
      this.running = true
      try {
        const result = await api.runScanFastNow()
        this.applyScanResult(result)
        return true
      } finally {
        this.running = false
      }
    },
    async runScan(): Promise<boolean> {
      if (this.running) return false
      this.running = true
      try {
        const result = await api.runScanNow()
        this.applyScanResult(result)
        return true
      } finally {
        this.running = false
      }
    },
    async refreshLatestSignals() {
      if (this.latest) {
        // applyScanResult() already initialized latestSignals. Preserve any
        // subsequent authoritative reconnect sync and terminal-event deltas.
        if (this.singleBars.size === 0) {
          api.getActiveSingleBars().then((bars) => {
            if (bars?.length) this.upsertSingleBars(bars)
          }).catch(() => {})
        }
        return
      }
      if (latestRefreshPromise) return latestRefreshPromise

      latestRefreshPromise = (async () => {
        try {
          const [cached, activeSingleBars] = await Promise.all([
            api.getActiveEvents(),
            api.getActiveSingleBars().catch(() => [] as SingleBarEvent[]),
          ])
          this.latestSignals = activeSignals(cached as unknown as PatternEvent[])
          if (activeSingleBars?.length) {
            this.upsertSingleBars(activeSingleBars)
          }
        } catch {
          // 读取失败时保持空状态；显式扫描与服务端定时扫描负责更新。
          this.latestSignals = []
        }
      })().finally(() => {
        latestRefreshPromise = null
      })

      return latestRefreshPromise
    },
    applyScanResult(result: ScanResult) {
      const settingsStore = useSettingsStore()
      const client = settingsStore.clientSettings
      const inAppEnabled = client?.inAppNotificationEnabled ?? true
      const minScore = client?.notificationMinScore ?? 0.0
      const entryTriggerEnabled = client?.entryTriggerNotificationEnabled ?? true

      const symbolsStore = useSymbolsStore()
      const nameOf = (code: string) => {
        const sym = symbolsStore.symbols.find((x) => x.code === code)
        return sym && sym.name !== code ? sym.name : ''
      }
      const decorated = result.signals.map(e => ({
        ...e,
        quality: result.quality_by_event?.[String(e.id)] ?? e.quality,
        continuation: result.continuation_by_event?.[String(e.id)] ?? e.continuation,
        energy_regime: result.energy_by_event?.[String(e.id)] ?? e.energy_regime,
      }))
      this.latest = { ...result, signals: decorated }
      this.latestSignals = activeSignals(decorated)
      if (result.single_bars?.length) {
        ensureCleanup(this)
        // 单K锤/针：仅对本轮新增的 symbol+trigger_bar_ts 弹一次局内通知（15m内去重）
        const newBars: SingleBarEvent[] = []
        for (const raw of result.single_bars as SingleBarEvent[]) {
          const norm = normalizeSingleBar(raw as any)
          const key = norm.symbol
          const existed = this.singleBars.get(key)
          if (!existed || existed.trigger_bar_ts !== norm.trigger_bar_ts) {
            if (!isExpired(norm, Date.now())) newBars.push(norm)
          }
        }
        this.upsertSingleBars(result.single_bars)
        if (inAppEnabled) {
          for (const sb of newBars) {
            notify.singleBar({
              symbol: sb.symbol,
              name: nameOf(sb.symbol),
              label: sb.label,
              kind: sb.kind,
              time: sb.trigger_bar_ts.slice(11, 16),
              price: sb.price,
            })
          }
        }
      }

      for (const e of result.new_warnings) {
        const signal = toNotificationSignal(e, nameOf(e.symbol), result.quality_by_event?.[String(e.id)] ?? e.quality)
        if (inAppEnabled && e.entry_score >= minScore) {
          notify.signal(signal)
        } else {
          notify.recordSignal(signal)
        }
      }

      if (inAppEnabled && entryTriggerEnabled) {
        for (const e of result.newly_triggered) {
          notify.entryTrigger({
            symbol: e.symbol,
            name: nameOf(e.symbol),
            direction: e.direction,
            entry: e.entry,
            latest: e.trigger_price ?? e.entry,
          })
        }
      }
    },
    ingest(result: ScanResult) {
      this.applyScanResult(result)
    },
    /** Refresh only active signals on reconnect; keep a manually scanned
     * full-history snapshot untouched for the review/scan page. */
    async syncActiveSignals() {
      const rows = await api.getActiveEvents()
      this.latestSignals = activeSignals(rows as PatternEvent[])
    },
    /** Never pass a symbol delta to applyScanResult: that would erase all
     * other symbols. Outbox handles notification delivery separately. */
    ingestSymbolDelta(delta: SymbolScanDelta) {
      if (!delta || !delta.result || !Array.isArray(delta.result.signals)) return
      const changes = delta.result.signals
        .filter(e => e.symbol === delta.symbol)
        .map(e => ({
          ...e,
          continuation: delta.result.continuation_by_event?.[String(e.id)] ?? e.continuation,
          energy_regime: delta.result.energy_by_event?.[String(e.id)] ?? e.energy_regime,
          quality: delta.result.quality_by_event?.[String(e.id)] ?? e.quality,
        }))
      const merge = (rows: PatternEvent[]): PatternEvent[] => {
        const byId = new Map<number, PatternEvent>(rows.map(e => [e.id, e]))
        for (const event of changes) {
          const previous = byId.get(event.id)
          if (!previous || previous.updated_at <= event.updated_at) {
            byId.set(event.id, event)
          }
        }
        return [...byId.values()]
      }
      if (this.latest) {
        const merged = merge(this.latest.signals)
        this.latest = {
          ...this.latest,
          signals: merged,
          active_count: delta.result.active_count,
          continuation_by_event: { ...this.latest.continuation_by_event, ...delta.result.continuation_by_event },
          energy_by_event: { ...this.latest.energy_by_event, ...delta.result.energy_by_event },
          quality_by_event: {
            ...this.latest.quality_by_event,
            ...delta.result.quality_by_event,
          },
        }
      }
      this.latestSignals = activeSignals(merge(this.latestSignals))
      if (delta.result.single_bars?.length) {
        this.upsertSingleBars(delta.result.single_bars)
      }
    },
    upsertSingleBars(events: SingleBarEvent[]) {
      const now = Date.now()
      for (const raw of events) {
        if (!raw || raw.timeframe !== '15m') continue
        const e = normalizeSingleBar(raw)
        if (isExpired(e, now)) continue
        this.singleBars.set(e.symbol, e)
      }
      for (const [k, v] of this.singleBars.entries()) {
        if (isExpired(v, now)) this.singleBars.delete(k)
      }
    },
    injectMockHammer() {
      const symbolsStore = useSymbolsStore()
      const sym = symbolsStore.symbols[0]
      if (!sym) return null
      const now = new Date()
      const pad = (n: number) => String(n).padStart(2, '0')
      const ts = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ${pad(now.getHours())}:${pad(now.getMinutes())}:00`
      const expD = new Date(now.getTime() + 15 * 60 * 1000)
      const expTs = `${expD.getFullYear()}-${pad(expD.getMonth() + 1)}-${pad(expD.getDate())} ${pad(expD.getHours())}:${pad(expD.getMinutes())}:00`
      const mock: SingleBarEvent = {
        symbol: sym.code,
        timeframe: '15m',
        kind: 'hammer',
        label: '下影锤',
        trigger_bar_ts: ts,
        expire_bar_ts: expTs,
        triggerTime: now.getTime(),
        expireTime: expD.getTime(),
        price: 8785,
        high: 8785,
        low: 8725,
      }
      ensureCleanup(this)
      this.singleBars.set(mock.symbol, mock)
      notify.singleBar({
        symbol: mock.symbol,
        name: mock.symbol,
        label: mock.label,
        kind: 'hammer',
        time: ts.slice(11, 16),
        price: mock.price,
      })
      return mock
    },
    cleanupSingleBars() {
      const now = Date.now()
      for (const [k, v] of this.singleBars.entries()) {
        if (isExpired(v, now)) this.singleBars.delete(k)
      }
    },
  },
})
