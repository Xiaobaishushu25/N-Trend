export type Rating = 'heavy' | 'medium' | 'light' | 'skip'
export type DatasetScope = 'clean' | 'all'
export type ContextWindow = 80 | 120 | 180 | 0

export interface PatternPoint {
  ts: string
  price: number
}

export interface BlindSignalOutcome {
  open_ts: string | null
  exit_ts: string | null
  exit_reason: string
  exit_reasons: string[]
  legs: number
  fill_price: number | null
  exit_price: number | null
  gross_amount: number
  fee_amount: number
  fee_confirmed_all: boolean
  net_amount: number
  r_multiple: number | null
  gross_win: boolean
  net_win: boolean
  max_mfe_r: number | null
  max_mae_r: number | null
  bars_held: number | null
}

export interface BlindSignal {
  id: string
  event_id: number | null
  symbol: string
  symbol_name: string
  direction: 'up' | 'down' | string
  warning_ts: string
  level: string | null
  grade: string | null
  warning_kind: string | null
  entry_score: number | null
  retracement: number | null
  a_bars: number | null
  b_bars: number | null
  a_move: number | null
  b_move: number | null
  entry: number | null
  stop: number | null
  target: number | null
  risk: number | null
  rr: number | null
  s0: PatternPoint | null
  s1: PatternPoint | null
  s2: PatternPoint | null
  tier: string
  volume: number
  is_clean: boolean
  execution_class: string
  is_manual: boolean
  outcome: BlindSignalOutcome
}

export interface SignalsDataset {
  schema_version: number
  dataset_version: string
  source: string
  captured_at: string
  backup_file: string
  date_range: string[]
  counts: {
    total_orders: number
    exported: number
    clean: number
    with_pattern_struct: number
    skipped_no_warning_ts: number
    skipped_no_kline: number
  }
  signals: BlindSignal[]
}

/** [ts, open, high, low, close, volume, hold] */
export type CompactBar = [string, number, number, number, number, number, number]

export interface KlinesDataset {
  timeframe: string
  symbols: Record<
    string,
    {
      name: string
      tick_size: number
      bars: CompactBar[]
    }
  >
}

export interface ReviewDecision {
  rating: Rating
  updatedAt: string
  note?: string
}

export interface ChartZoomState {
  /** 可视逻辑区间跨度（K 线根数，决定蜡烛疏密比例） */
  visibleBars: number
  /** 右侧预警 K 线到图右边界的空白 K 线根数 */
  rightOffset: number
}

export interface PersistedReviewState {
  schemaVersion: 1
  datasetVersion: string
  scope: DatasetScope
  shuffleSeed: number
  order: string[]
  cursor: number
  ratings: Record<string, ReviewDecision>
  blindMeta: boolean
  showPattern: boolean
  showPriceLines: boolean
  showMa20: boolean
  autoAdvance: boolean
  contextBars: ContextWindow
  chartZoom?: ChartZoomState | null
}

export interface BucketStats {
  key: string
  label: string
  count: number
  sharePct: number
  netWins: number
  grossWins: number
  losses: number
  flat: number
  netWinRate: number
  grossWinRate: number
  avgR: number | null
  totalR: number
  avgWinR: number | null
  avgLossR: number | null
  grossAmount: number
  feeAmount: number
  netAmount: number
  avgNetAmount: number
}

export interface CrossTabRow {
  dimension: string
  label: string
  acceptedCount: number
  acceptedNetWinRate: number
  acceptedAvgR: number | null
  acceptedNetAmount: number
  heavyCount: number
  heavyNetWinRate: number
  skipCount: number
  skipNetWinRate: number
  baseCount: number
  baseNetWinRate: number
}

export const RATING_META: Record<
  Rating,
  { label: string; short: string; key: string; weight: number; color: string; bg: string }
> = {
  heavy: { label: '重仓', short: '重', key: '1', weight: 3, color: '#cf1322', bg: 'rgba(207, 19, 34, 0.12)' },
  medium: { label: '中仓', short: '中', key: '2', weight: 2, color: '#1677ff', bg: 'rgba(22, 119, 255, 0.12)' },
  light: { label: '轻仓', short: '轻', key: '3', weight: 1, color: '#08979c', bg: 'rgba(8, 151, 156, 0.12)' },
  skip: { label: '不做', short: '弃', key: '4', weight: 0, color: '#64748b', bg: 'rgba(100, 116, 139, 0.12)' },
}

export const RATING_ORDER: Rating[] = ['heavy', 'medium', 'light', 'skip']
