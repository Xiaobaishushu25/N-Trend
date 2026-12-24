import { computed, ref, shallowRef, watch } from 'vue'
import {
  RATING_META,
  RATING_ORDER,
  type BlindSignal,
  type BucketStats,
  type ChartZoomState,
  type CompactBar,
  type ContextWindow,
  type CrossTabRow,
  type DatasetScope,
  type KlinesDataset,
  type PersistedReviewState,
  type Rating,
  type SignalsDataset,
} from './types'

export const STORAGE_KEY = 'ntrend.signalBlindReview.v1'

/** Mulberry32 deterministic PRNG */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a |= 0
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

function shuffleWithSeed<T>(items: T[], seed: number): T[] {
  const arr = items.slice()
  const rng = mulberry32(seed)
  for (let i = arr.length - 1; i > 0; i--) {
    const j = Math.floor(rng() * (i + 1))
    ;[arr[i], arr[j]] = [arr[j], arr[i]]
  }
  return arr
}

function randomSeed(): number {
  if (typeof crypto !== 'undefined' && crypto.getRandomValues) {
    const buf = new Uint32Array(1)
    crypto.getRandomValues(buf)
    return buf[0] || 20261222
  }
  return Math.floor(Math.random() * 0xffffffff) >>> 0
}

function loadRawState(): Partial<PersistedReviewState> | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return null
    const parsed = JSON.parse(raw)
    return parsed && typeof parsed === 'object' ? parsed : null
  } catch {
    return null
  }
}

function computeBucket(key: string, label: string, rows: BlindSignal[], totalBase: number): BucketStats {
  const count = rows.length
  let netWins = 0
  let grossWins = 0
  let losses = 0
  let flat = 0
  let rSum = 0
  let rCount = 0
  let winRSum = 0
  let winRCount = 0
  let lossRSum = 0
  let lossRCount = 0
  let grossAmount = 0
  let feeAmount = 0
  let netAmount = 0

  for (const s of rows) {
    const o = s.outcome
    if (o.net_win) netWins++
    if (o.gross_win) grossWins++
    if (o.net_amount < 0) losses++
    else if (o.net_amount === 0) flat++
    grossAmount += o.gross_amount
    feeAmount += o.fee_amount
    netAmount += o.net_amount
    if (o.r_multiple != null && Number.isFinite(o.r_multiple)) {
      rSum += o.r_multiple
      rCount++
      if (o.r_multiple > 0) {
        winRSum += o.r_multiple
        winRCount++
      } else if (o.r_multiple < 0) {
        lossRSum += o.r_multiple
        lossRCount++
      }
    }
  }

  return {
    key,
    label,
    count,
    sharePct: totalBase > 0 ? (count / totalBase) * 100 : 0,
    netWins,
    grossWins,
    losses,
    flat,
    netWinRate: count > 0 ? (netWins / count) * 100 : 0,
    grossWinRate: count > 0 ? (grossWins / count) * 100 : 0,
    avgR: rCount > 0 ? rSum / rCount : null,
    totalR: rSum,
    avgWinR: winRCount > 0 ? winRSum / winRCount : null,
    avgLossR: lossRCount > 0 ? lossRSum / lossRCount : null,
    grossAmount,
    feeAmount,
    netAmount,
    avgNetAmount: count > 0 ? netAmount / count : 0,
  }
}

export function useBlindReviewStore() {
  const loading = ref(false)
  const error = ref('')
  const dataset = shallowRef<SignalsDataset | null>(null)
  const klines = shallowRef<KlinesDataset | null>(null)

  const state = ref<PersistedReviewState>({
    schemaVersion: 1,
    datasetVersion: '',
    scope: 'clean',
    shuffleSeed: 0,
    order: [],
    cursor: 0,
    ratings: {},
    blindMeta: true,
    showPattern: true,
    showPriceLines: true,
    showMa20: true,
    autoAdvance: true,
    contextBars: 120,
    chartZoom: null,
  })

  const saveTimer = ref<number | null>(null)

  function persistNow() {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(state.value))
    } catch (e) {
      console.warn('保存信号盲测进度失败:', e)
    }
  }

  function schedulePersist() {
    if (saveTimer.value != null) window.clearTimeout(saveTimer.value)
    saveTimer.value = window.setTimeout(() => {
      saveTimer.value = null
      persistNow()
    }, 120)
  }

  watch(state, schedulePersist, { deep: true })

  const signalById = computed(() => {
    const map = new Map<string, BlindSignal>()
    for (const s of dataset.value?.signals ?? []) map.set(s.id, s)
    return map
  })

  const scopedIds = computed(() => {
    const all = dataset.value?.signals ?? []
    const filtered = state.value.scope === 'clean' ? all.filter((s) => s.is_clean) : all
    return new Set(filtered.map((s) => s.id))
  })

  /** 严格按持久化 order 返回当前 scope 内的信号序列 */
  const orderedSignals = computed<BlindSignal[]>(() => {
    const map = signalById.value
    const allowed = scopedIds.value
    const out: BlindSignal[] = []
    const seen = new Set<string>()
    for (const id of state.value.order) {
      if (allowed.has(id) && !seen.has(id)) {
        const s = map.get(id)
        if (s) {
          out.push(s)
          seen.add(id)
        }
      }
    }
    // 兜底：若未来数据新增了 id，附加到末尾不破坏原有顺序
    for (const s of dataset.value?.signals ?? []) {
      if (allowed.has(s.id) && !seen.has(s.id)) {
        out.push(s)
        seen.add(s.id)
      }
    }
    return out
  })

  const currentSignal = computed<BlindSignal | null>(() => {
    const list = orderedSignals.value
    if (!list.length) return null
    const idx = Math.max(0, Math.min(state.value.cursor, list.length - 1))
    return list[idx] ?? null
  })

  const currentDecision = computed(() => {
    const s = currentSignal.value
    return s ? state.value.ratings[s.id] ?? null : null
  })

  const reviewedCount = computed(() => {
    let n = 0
    for (const s of orderedSignals.value) {
      if (state.value.ratings[s.id]) n++
    }
    return n
  })

  const totalCount = computed(() => orderedSignals.value.length)
  const progressPct = computed(() => (totalCount.value > 0 ? (reviewedCount.value / totalCount.value) * 100 : 0))

  /** 当前信号严格截断到 warning_ts 的 15m K 线（硬性无后视镜保护） */
  const currentBars = computed<CompactBar[]>(() => {
    const s = currentSignal.value
    const symData = s ? klines.value?.symbols[s.symbol] : null
    if (!s || !symData) return []
    const raw = symData.bars
    // 二分找到最后一个 ts <= warning_ts 的位置（raw 已按 ts 升序排列）
    let lo = 0
    let hi = raw.length - 1
    let end = -1
    const target = s.warning_ts
    while (lo <= hi) {
      const mid = (lo + hi) >> 1
      if (raw[mid][0] <= target) {
        end = mid
        lo = mid + 1
      } else {
        hi = mid - 1
      }
    }
    if (end < 0) return []
    const sliced = raw.slice(0, end + 1)
    const ctx = state.value.contextBars
    if (!ctx || ctx <= 0) return sliced
    // 若存在 s0，保证窗口至少能完整看到 s0 前 15 根 K 线
    let start = Math.max(0, sliced.length - ctx)
    if (s.s0) {
      const s0Idx = sliced.findIndex((b) => b[0] >= s.s0!.ts)
      if (s0Idx >= 0) {
        start = Math.min(start, Math.max(0, s0Idx - 15))
      }
    }
    return sliced.slice(start)
  })

  function ensureOrder(ds: SignalsDataset, saved: Partial<PersistedReviewState> | null) {
    const allIds = ds.signals.map((s) => s.id)
    const validSet = new Set(allIds)
    const savedOrder = Array.isArray(saved?.order)
      ? saved!.order.filter((id): id is string => typeof id === 'string' && validSet.has(id))
      : []

    if (savedOrder.length > 0) {
      const seen = new Set(savedOrder)
      const extras = allIds.filter((id) => !seen.has(id))
      state.value.order = [...savedOrder, ...extras]
      state.value.shuffleSeed = typeof saved?.shuffleSeed === 'number' ? saved.shuffleSeed : 0
    } else {
      const seed = randomSeed()
      state.value.shuffleSeed = seed
      state.value.order = shuffleWithSeed(allIds, seed)
    }
    state.value.datasetVersion = ds.dataset_version
  }

  async function init() {
    if (loading.value || (dataset.value && klines.value)) return
    loading.value = true
    error.value = ''
    try {
      const base = `${import.meta.env.BASE_URL}research/signal-blind-review/`
      const [sigRes, klRes] = await Promise.all([
        fetch(`${base}signals.json`),
        fetch(`${base}klines-15m.json`),
      ])
      if (!sigRes.ok) throw new Error(`读取信号数据失败 (${sigRes.status})`)
      if (!klRes.ok) throw new Error(`读取 K 线数据失败 (${klRes.status})`)
      const ds = (await sigRes.json()) as SignalsDataset
      const kl = (await klRes.json()) as KlinesDataset

      dataset.value = ds
      klines.value = kl

      const saved = loadRawState()
      if (saved) {
        if (saved.scope === 'clean' || saved.scope === 'all') state.value.scope = saved.scope
        if (saved.ratings && typeof saved.ratings === 'object') {
          state.value.ratings = saved.ratings as Record<string, { rating: Rating; updatedAt: string; note?: string }>
        }
        if (typeof saved.blindMeta === 'boolean') state.value.blindMeta = saved.blindMeta
        if (typeof saved.showPattern === 'boolean') state.value.showPattern = saved.showPattern
        if (typeof saved.showPriceLines === 'boolean') state.value.showPriceLines = saved.showPriceLines
        if (typeof saved.showMa20 === 'boolean') state.value.showMa20 = saved.showMa20
        if (typeof saved.autoAdvance === 'boolean') state.value.autoAdvance = saved.autoAdvance
        if (saved.contextBars === 80 || saved.contextBars === 120 || saved.contextBars === 180 || saved.contextBars === 0) {
          state.value.contextBars = saved.contextBars
        }
        if (
          saved.chartZoom &&
          typeof saved.chartZoom.visibleBars === 'number' &&
          Number.isFinite(saved.chartZoom.visibleBars) &&
          typeof saved.chartZoom.rightOffset === 'number' &&
          Number.isFinite(saved.chartZoom.rightOffset)
        ) {
          state.value.chartZoom = {
            visibleBars: Math.max(15, Math.min(800, saved.chartZoom.visibleBars)),
            rightOffset: Math.max(-5, Math.min(60, saved.chartZoom.rightOffset)),
          }
        }
      }
      ensureOrder(ds, saved)

      const maxIdx = Math.max(0, orderedSignals.value.length - 1)
      if (typeof saved?.cursor === 'number' && Number.isFinite(saved.cursor)) {
        state.value.cursor = Math.max(0, Math.min(Math.floor(saved.cursor), maxIdx))
      } else {
        state.value.cursor = 0
      }
      persistNow()
    } catch (e: any) {
      error.value = e?.message || String(e)
    } finally {
      loading.value = false
    }
  }

  function setCursor(idx: number) {
    const maxIdx = Math.max(0, orderedSignals.value.length - 1)
    state.value.cursor = Math.max(0, Math.min(idx, maxIdx))
  }

  function prev() {
    if (state.value.cursor > 0) setCursor(state.value.cursor - 1)
  }

  function next() {
    if (state.value.cursor < orderedSignals.value.length - 1) setCursor(state.value.cursor + 1)
  }

  function jumpToNextUnreviewed(fromCurrent = true) {
    const list = orderedSignals.value
    if (!list.length) return false
    const start = fromCurrent ? state.value.cursor + 1 : 0
    for (let i = start; i < list.length; i++) {
      if (!state.value.ratings[list[i].id]) {
        setCursor(i)
        return true
      }
    }
    for (let i = 0; i < Math.min(start, list.length); i++) {
      if (!state.value.ratings[list[i].id]) {
        setCursor(i)
        return true
      }
    }
    return false
  }

  function rateCurrent(rating: Rating) {
    const s = currentSignal.value
    if (!s) return
    const existingNote = state.value.ratings[s.id]?.note
    state.value.ratings[s.id] = {
      rating,
      updatedAt: new Date().toISOString(),
      ...(existingNote ? { note: existingNote } : {}),
    }
    persistNow()
    if (state.value.autoAdvance) {
      if (state.value.cursor < orderedSignals.value.length - 1) {
        setCursor(state.value.cursor + 1)
      }
    }
  }

  function clearCurrentRating() {
    const s = currentSignal.value
    if (!s || !state.value.ratings[s.id]) return
    delete state.value.ratings[s.id]
    persistNow()
  }

  function setCurrentNote(note: string) {
    const s = currentSignal.value
    if (!s) return
    const cur = state.value.ratings[s.id]
    if (!cur) return
    const trimmed = note.trim()
    state.value.ratings[s.id] = {
      ...cur,
      note: trimmed || undefined,
      updatedAt: new Date().toISOString(),
    }
    persistNow()
  }

  function setScope(scope: DatasetScope) {
    if (state.value.scope === scope) return
    const currentId = currentSignal.value?.id
    state.value.scope = scope
    const list = orderedSignals.value
    const found = currentId ? list.findIndex((s) => s.id === currentId) : -1
    state.value.cursor = found >= 0 ? found : 0
    persistNow()
  }

  function setContextBars(ctx: ContextWindow) {
    state.value.contextBars = ctx
    persistNow()
  }

  function setChartZoom(zoom: ChartZoomState) {
    if (!Number.isFinite(zoom.visibleBars) || !Number.isFinite(zoom.rightOffset)) return
    state.value.chartZoom = {
      visibleBars: Math.max(15, Math.min(800, zoom.visibleBars)),
      rightOffset: Math.max(-5, Math.min(60, zoom.rightOffset)),
    }
    schedulePersist()
  }

  function reshuffle(keepRatings = true) {
    const ds = dataset.value
    if (!ds) return
    const seed = randomSeed()
    state.value.shuffleSeed = seed
    state.value.order = shuffleWithSeed(
      ds.signals.map((s) => s.id),
      seed,
    )
    if (!keepRatings) state.value.ratings = {}
    state.value.cursor = 0
    persistNow()
  }

  function jumpToSignalId(id: string) {
    const idx = orderedSignals.value.findIndex((s) => s.id === id)
    if (idx >= 0) setCursor(idx)
  }

  function exportProgressJson(): string {
    return JSON.stringify(
      {
        ...state.value,
        exportedAt: new Date().toISOString(),
      },
      null,
      2,
    )
  }

  function importProgressJson(raw: string): { ok: boolean; message: string } {
    try {
      const parsed = JSON.parse(raw) as Partial<PersistedReviewState>
      if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.order) || !parsed.ratings) {
        return { ok: false, message: 'JSON 格式无效，缺少 order 或 ratings 字段' }
      }
      const ds = dataset.value
      if (parsed.scope === 'clean' || parsed.scope === 'all') state.value.scope = parsed.scope
      state.value.ratings = parsed.ratings as Record<string, { rating: Rating; updatedAt: string; note?: string }>
      if (ds) {
        ensureOrder(ds, parsed)
      } else {
        state.value.order = parsed.order
      }
      if (typeof parsed.cursor === 'number') setCursor(parsed.cursor)
      persistNow()
      return { ok: true, message: `已导入 ${Object.keys(state.value.ratings).length} 条复盘记录并恢复原洗牌顺序` }
    } catch (e: any) {
      return { ok: false, message: `解析失败: ${e?.message || e}` }
    }
  }

  function computeStats() {
    const list = orderedSignals.value
    const byRating: Record<Rating, BlindSignal[]> = {
      heavy: [],
      medium: [],
      light: [],
      skip: [],
    }
    const reviewed: BlindSignal[] = []
    const accepted: BlindSignal[] = []
    for (const s of list) {
      const dec = state.value.ratings[s.id]
      if (!dec) continue
      reviewed.push(s)
      byRating[dec.rating].push(s)
      if (dec.rating !== 'skip') accepted.push(s)
    }

    const rTotal = reviewed.length
    const buckets: BucketStats[] = [
      ...RATING_ORDER.map((r) => computeBucket(r, RATING_META[r].label, byRating[r], rTotal)),
      computeBucket('accepted', '认可合计 (重/中/轻)', accepted, rTotal),
      computeBucket('reviewed', '已评合计', reviewed, rTotal),
      computeBucket('baseline', '全样本基线', list, list.length),
    ]

    // Simulated equity curve on reviewed items (in review order vs chronological order)
    const reviewedChrono = reviewed
      .slice()
      .sort((a, b) => a.warning_ts.localeCompare(b.warning_ts))
    let eqBase = 0
    let eqWeighted = 0
    let weightSum = 0
    const eqPoints: { ts: string; baseR: number; weightedR: number; rating: Rating }[] = []
    for (const s of reviewedChrono) {
      const dec = state.value.ratings[s.id]
      const r = s.outcome.r_multiple ?? 0
      const w = RATING_META[dec.rating].weight
      eqBase += r
      eqWeighted += r * w
      weightSum += w
      eqPoints.push({ ts: s.warning_ts, baseR: eqBase, weightedR: eqWeighted, rating: dec.rating })
    }
    // Normalized weighted R (scaled so average weight among accepted/reviewed equals 1 for visual comparison)
    const avgWeight = reviewedChrono.length > 0 && weightSum > 0 ? weightSum / reviewedChrono.length : 1

    const buildCrossTab = (dimension: string, getKey: (s: BlindSignal) => string, formatLabel: (k: string) => string): CrossTabRow[] => {
      const groups = new Map<string, BlindSignal[]>()
      for (const s of reviewed) {
        const k = getKey(s)
        const arr = groups.get(k)
        if (arr) arr.push(s)
        else groups.set(k, [s])
      }
      return [...groups.entries()]
        .sort(([a], [b]) => a.localeCompare(b, 'zh-CN'))
        .map(([k, rows]) => {
          const acc = rows.filter((s) => state.value.ratings[s.id]?.rating !== 'skip')
          const heavy = rows.filter((s) => state.value.ratings[s.id]?.rating === 'heavy')
          const skip = rows.filter((s) => state.value.ratings[s.id]?.rating === 'skip')
          const bAcc = computeBucket(k, k, acc, acc.length)
          const bHeavy = computeBucket(k, k, heavy, heavy.length)
          const bSkip = computeBucket(k, k, skip, skip.length)
          const bBase = computeBucket(k, k, rows, rows.length)
          return {
            dimension,
            label: formatLabel(k),
            acceptedCount: acc.length,
            acceptedNetWinRate: bAcc.netWinRate,
            acceptedAvgR: bAcc.avgR,
            acceptedNetAmount: bAcc.netAmount,
            heavyCount: heavy.length,
            heavyNetWinRate: bHeavy.netWinRate,
            skipCount: skip.length,
            skipNetWinRate: bSkip.netWinRate,
            baseCount: rows.length,
            baseNetWinRate: bBase.netWinRate,
          }
        })
    }

    const crossTabs = {
      direction: buildCrossTab('方向', (s) => s.direction || 'unknown', (k) => (k === 'up' ? '做多' : k === 'down' ? '做空' : '未知')),
      level: buildCrossTab('级别', (s) => s.level || 'unknown', (k) => (k === 'fine' ? '小级别 (fine)' : k === 'large' ? '大级别 (large)' : '未匹配')),
      warning_kind: buildCrossTab('预警类型', (s) => s.warning_kind || 'unknown', (k) =>
        k === 'strong' ? '强势突破 (strong)' : k === 'cumulative' ? '累计推进 (cumulative)' : k === 'wick' ? '影线预警 (wick)' : '未匹配',
      ),
      grade: buildCrossTab('原评级', (s) => s.grade || 'unknown', (k) => (k === 'unknown' ? '未匹配' : k)),
    }

    const reviewedRows = reviewed.map((s) => ({
      signal: s,
      decision: state.value.ratings[s.id],
    }))

    return {
      buckets,
      equityPoints: eqPoints.map((p) => ({
        ...p,
        weightedNormR: p.weightedR / avgWeight,
      })),
      avgWeight,
      crossTabs,
      reviewedRows,
      reviewedCount: reviewed.length,
      totalCount: list.length,
      ratingCounts: {
        heavy: byRating.heavy.length,
        medium: byRating.medium.length,
        light: byRating.light.length,
        skip: byRating.skip.length,
      },
    }
  }

  return {
    loading,
    error,
    dataset,
    klines,
    state,
    orderedSignals,
    currentSignal,
    currentDecision,
    currentBars,
    reviewedCount,
    totalCount,
    progressPct,
    init,
    setCursor,
    prev,
    next,
    jumpToNextUnreviewed,
    rateCurrent,
    clearCurrentRating,
    setCurrentNote,
    setScope,
    setContextBars,
    setChartZoom,
    reshuffle,
    jumpToSignalId,
    exportProgressJson,
    importProgressJson,
    computeStats,
    persistNow,
  }
}
