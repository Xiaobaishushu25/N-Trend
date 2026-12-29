/** New fixed-one-lot review API; mirrors n-protocol/src/review.rs. */
import type { EnergyRegime, SignalQualityDto, ReviewScoreDto } from '../types'

export type ReviewScoreMetric = 'old' | 'quality_v1' | 'morphology_v1' | 'quality_v2' | 'morphology_v2' | 'a_score' | 'b_score' | 'v3_clean'
export interface ReviewSession { start: string; end: string }
export interface ReviewFiltersV2 {
  symbols?: string[]; directions?: ('up' | 'down')[]; levels?: string[]; grades?: string[]
  states?: string[]; outcomes?: ('win' | 'loss' | 'flat')[]; exit_reasons?: string[]; terminal_reasons?: string[]
  score_metric?: ReviewScoreMetric; score_min?: number | null; score_max?: number | null
  score_status?: 'all' | 'scored' | 'unscored'; time_field?: 'warning' | 'entry' | 'exit'
  time_start?: string | null; time_end?: string | null
  /** 时间范围边界：默认前闭后开；两者同时切换为前开后闭。 */
  time_start_inclusive?: boolean | null; time_end_inclusive?: boolean | null
  sessions?: ReviewSession[]
  continuation_group?: import('../utils/continuation').ContinuationFilter
  sample_scope?: 'deduplicated' | 'all'
  instance_triggered?: boolean
  triggered_sources?: string[]
  triggered_match_all?: boolean
}
export interface ReviewQuery {
  filters?: ReviewFiltersV2
  sort_by?: 'score' | 'time' | 'gross_amount' | 'net_amount' | 'gross_r' | 'net_r' | 'mfe_r' | 'mae_r' | 'bars_held'
  descending?: boolean; page_size?: number
}
export interface ReviewPageRequest { cursor?: number | null; limit?: number }
export interface ReviewBucket { label: string; min: number; max: number }
export interface ReviewTimeBucket { label: string; start: string; end: string }
export interface ReviewAggregateRequest { snapshot_id: string; dimensions: string[]; score_buckets?: ReviewBucket[]; time_buckets?: ReviewTimeBucket[] }
export interface ReviewSummary {
  continuation?: import('../utils/continuation').Continuation | null
  energy_regime?: EnergyRegime | null
  event_id: number; result_version: string; family_id: number; family_size: number
  symbol: string; direction: string; level: string; grade: string; warning_ts: string
  entry_ts: string | null; exit_ts: string | null; state: string; exit_reason: string | null; terminal_reason: string | null
  scores: Record<ReviewScoreMetric, number | null>; score_status: string
  score_explanations: string[]
  plan: { entry: number | null; stop: number | null; reference_target: number | null; risk: number | null; rr: number | null }
  entry_price: number | null; exit_price: number | null; mfe: ReviewExcursion | null; mae: ReviewExcursion | null
  risk_points: number | null; risk_amount: number | null; gross_amount: number | null; net_amount: number | null
  gross_r: number | null; net_r: number | null; mfe_r: number | null; mae_r: number | null
  mfe_amount: number | null; mae_amount: number | null; bars_held: number; wait_bars: number
  coverage: string[]; diagnostics: Record<string, number | null>
}
export interface ReviewMetric { value: number | null; n: number }
export interface ReviewStatistics {
  count: number; counts: Record<string, number>; metrics: Record<string, ReviewMetric>
  gross_r_histogram: Record<string, number>; net_r_histogram?: Record<string, number>
  mfe_r_histogram: Record<string, number>; mae_r_histogram: Record<string, number>
}
export interface ReviewGroup { key: string[]; statistics: ReviewStatistics }
export interface ReviewEquityPoint { event_id: number; exit_ts: string; gross_amount: number | null; net_amount: number | null; gross_r: number | null; net_r: number | null }
export interface ReviewItemsPage { snapshot_id: string; revision: number; total: number; items: ReviewSummary[]; next_cursor: number | null }
export interface ReviewQueryResponse extends ReviewItemsPage {
  continuation_stats?: import('../utils/continuation').ContinuationStats[]
  expires_at: string; raw_count: number; deduplicated_count: number; scored: number; unscored: number; overview: ReviewStatistics
  groups: Record<string, ReviewGroup[]>; equity: ReviewEquityPoint[]
}
export interface ReviewAggregateResponse { snapshot_id: string; groups: ReviewGroup[] }
export interface ReviewLifecycleNode {
  sequence: number; stage: string; occurred_at: string; known_at: string; recorded_at: string
  origin: string; comment: string; evidence: Record<string, unknown>
}
export interface ReviewExcursion {
  r: number | null; amount: number | null; price: number | null; interval_start: string | null; interval_end: string | null
  lower_r: number | null; upper_r: number | null; precision: string
}
export interface ReviewHoldingPoint {
  sequence: number; interval_start: string; interval_end: string; price: number
  floating_r: number | null; floating_amount: number | null; mfe: ReviewExcursion; mae: ReviewExcursion
  bars_held: number; hold_score: number | null; checks: Record<string, unknown>
}
export interface ReviewResultDetail {
  energy_triggers?: {
    instance_id: string; strategy_id: string; trigger_ts: string; bar_end: string | null
    er23: number | null; peer_pct: number | null; regime: string | null
  }[]
  summary: ReviewSummary; profile: string; cost_version: string; source_minutes: number; origin: string
  input_hash: string; calendar_version: string; parameter_hash: string; computed_at: string
  multiplier: number | null; multiplier_source: string; entry_price: number | null; exit_price: number | null
  cost: ReviewCost; original_event: Record<string, unknown>; quality: SignalQualityDto | null
  review_scores: ReviewScoreDto | null; lifecycle: ReviewLifecycleNode[]; mfe: ReviewExcursion; mae: ReviewExcursion; holding_count: number
}
export interface ReviewCost {
  estimated?: boolean; settled?: boolean; currency?: string; volume?: number
  tick_size?: number | null; entry_slippage_ticks?: number; exit_slippage_ticks?: number
  additional_roundtrip_fee_ticks?: number; total_friction_ticks?: number
  entry_slippage_amount?: number | null; exit_slippage_amount?: number | null; additional_fee_amount?: number | null
}
export interface ReviewHoldingPage { event_id: number; result_version: string; total: number; items: ReviewHoldingPoint[]; next_cursor: number | null }
export interface ReviewRebuildRequest { symbols?: string[] }
export interface ReviewJob {
  id: string; status: 'queued' | 'running' | 'completed' | 'failed'; origin: string; total_symbols: number
  completed_symbols: number; processed_signals: number; coverage: Record<string, number>; errors: string[]
  created_at: string; updated_at: string; revision: number | null
}
export interface ReviewMetadata {
  profile: string; cost_version: string; timezone: string; revision: number; symbols: string[]; states: string[]
  exit_reasons: Record<string, string>; terminal_reasons: Record<string, string>; score_ranges: Record<ReviewScoreMetric, [number, number]>
  dimensions: string[]; coverage: Record<string, number>; jobs: ReviewJob[]
}
export interface ReviewChanged { job_id: string; status: ReviewJob['status']; completed_symbols: number; total_symbols: number; revision: number | null }

/** 信号 × 策略实例只读轨迹；镜像 n-protocol/src/review.rs 的同名 DTO。 */
export interface SignalRef {
  event_id: number; symbol: string; direction: string; warning_ts: string; entry_score: number | null
}
/** opened | holding | conditional | rejected | expired | not_routed | unknown */
export type ReviewInstanceStatus = 'opened' | 'holding' | 'conditional' | 'rejected' | 'expired' | 'not_routed' | 'unknown'
/** trade | position | condition | decision | inferred | none */
export type ReviewReasonSource = 'trade' | 'position' | 'condition' | 'decision' | 'inferred' | 'none' | string
export interface ReviewInstanceNode {
  stage: string; at: string; title: string; detail: string; tone: string
}
export interface ReviewInstanceTrace {
  instance_id: string; instance_name: string; strategy_id: string; strategy_version: string
  status: ReviewInstanceStatus | string; reason_code: string; reason_text: string; reason_source: ReviewReasonSource
  event_id: number; symbol: string; direction: string
  condition_id: string | null; condition_state: string | null
  opened_at: string | null; closed_at: string | null
  entry_price: number | null; exit_price: number | null; volume: number | null
  r_multiple: number | null; pnl_amount: number | null; pnl_points: number | null
  bars_held: number | null; exit_reason: string | null; mfe_r: number | null; mae_r: number | null
  trade_count: number
  timeline: ReviewInstanceNode[]
  evidence: Record<string, unknown>
}
export interface ReviewInstanceBrief {
  instance_id: string; instance_name: string; strategy_id: string; status: ReviewInstanceStatus | string
  reason_code: string; reason_text: string; r_multiple: number | null; opened_at: string | null
}
export interface ReviewSignalInstances {
  event_id: number; warning_ts: string; symbol: string; direction: string; generated_at: string
  available: boolean; instances: ReviewInstanceTrace[]
}
export interface ReviewInstanceBatchRequest { signals: SignalRef[]; refresh?: boolean }
export interface ReviewInstanceBatchResponse {
  generated_at: string; available: boolean; items: Record<string, ReviewInstanceBrief[]>
}
export interface ReviewInstanceAggregate {
  instance_id: string; instance_name: string; strategy_id: string
  total: number; opened: number; holding: number; conditional: number; rejected: number
  expired: number; not_routed: number; unknown: number
  opened_rate: number | null; win_rate: number | null; avg_r: number | null; total_r: number | null
  reason_counts: Record<string, number>
}
export interface ReviewInstanceSummaryRequest { snapshot_id: string; event_ids?: number[]; refresh?: boolean }
export interface ReviewInstanceSummaryResponse {
  generated_at: string; available: boolean; total_signals: number; instances: ReviewInstanceAggregate[]
}
export interface ReviewInstanceOverviewRequest {
  snapshot_id: string; instance_id: string; dimension?: string; refresh?: boolean
}
export interface ReviewInstanceOverviewResponse {
  generated_at: string; available: boolean; instance_id: string; instance_name: string; strategy_id: string
  total_signals: number; overview: ReviewStatistics; equity: ReviewEquityPoint[]; groups: Record<string, ReviewGroup[]>
}

export interface StrategyReviewQuery {
  strategy: 'n_pattern' | 'key_zone'
  mode: 'independent' | 'continuous'
  symbol?: string
  from?: string
  through?: string
  direction?: string
  state?: string
  revision?: number
  offset: number
}
export interface StrategyReviewItem {
  key: string
  blocked_by: string | null
  summary: ReviewSummary
}
export interface StrategyReviewPage {
  revision: number
  total: number
  closed: number
  skipped: number
  net_r: number | null
  items: StrategyReviewItem[]
}
