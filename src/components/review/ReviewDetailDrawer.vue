<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  NAlert,
  NButton,
  NDrawer,
  NDrawerContent,
  NIcon,
  NSpin,
  NTabPane,
  NTabs,
} from 'naive-ui'
import { ChartLine } from '@vicons/tabler'
import type { ReviewLifecycleNode, ReviewScoreMetric, ReviewSummary } from '../../types/review'
import { useReviewDetail } from '../../utils/useReviewDetail'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import { qualityText } from '../../utils/signalQuality'
import { reviewScoreStatus } from '../../utils/reviewFilters'
import { costExplanation, excursionText, publishedScore, reviewState } from '../../utils/reviewPresentation'
import { fmtAmount, fmtNumber, fmtR, pnlTone } from '../../utils/format'
import ContinuationBadge from '../ContinuationBadge.vue'
import EnergyRegimeBadge from '../EnergyRegimeBadge.vue'
import ReviewInstancePanel from './ReviewInstancePanel.vue'

type DrawerTab = 'lifecycle' | 'instances' | 'scores' | 'cost'
const props = defineProps<{
  show: boolean
  summary: ReviewSummary | null
  /** 从矩阵格子打开时直接定位到实例页签。 */
  initialTab?: DrawerTab
  /** 需要预选的实例 ID（例如矩阵点击的那一列）。 */
  focusInstance?: string
}>()
const emit = defineEmits<{
  (event: 'update:show', value: boolean): void
  (event: 'open-chart', row: ReviewSummary): void
}>()

const { detail, loading, error, load, cancel } = useReviewDetail()
const instances = useReviewInstancesStore()
const tab = ref<DrawerTab>('lifecycle')

const metricLabels: { key: ReviewScoreMetric; label: string; max: number }[] = [
  { key: 'quality_v2', label: 'v2 综合', max: 100 },
  { key: 'morphology_v2', label: 'v2 形态', max: 100 },
  { key: 'a_score', label: 'v2 A段', max: 100 },
  { key: 'b_score', label: 'v2 B段', max: 100 },
  { key: 'quality_v1', label: 'v1 综合', max: 100 },
  { key: 'morphology_v1', label: 'v1 形态', max: 100 },
  { key: 'old', label: '旧入场', max: 5 },
]
const STAGE_LABELS: Record<string, string> = {
  warning: '预警拟定',
  waiting: '等待触发',
  trigger: '触发',
  holding: '持仓',
  exit: '平仓',
  terminal: '终态',
}

const state = computed(() => reviewState(props.summary))
const instanceTrace = computed(() => (props.summary ? instances.details[props.summary.event_id] ?? null : null))
const instanceLoading = computed(() => {
  if (!props.summary) return false
  const id = props.summary.event_id
  if (instances.details[id]) return !!instances.detailLoading[id]
  // 抽屉已打开但还没有任何轨迹：视为冷加载，避免先闪一帧空白。
  return props.show && !instances.detailError
})
const instanceError = computed(() => instances.detailError)
const instanceBadge = computed(() => {
  const list = instanceTrace.value?.instances ?? []
  if (!list.length) return ''
  const traded = list.filter((item) => item.status === 'opened' || item.status === 'holding').length
  return `${traded}/${list.length}`
})

watch(
  () => [props.show, props.summary?.event_id, props.summary?.result_version] as const,
  ([show]) => {
    if (!show || !props.summary) return
    tab.value = props.initialTab ?? 'lifecycle'
    void load(props.summary.event_id, props.summary.result_version)
    void instances.loadDetail(props.summary)
  },
  { immediate: true },
)

const rClass = (value: number | null | undefined) => `rv-${pnlTone(value)}`
const fillPrice = computed(() => (props.summary?.entry_ts ? detail.value?.entry_price ?? props.summary?.entry_price ?? null : null))
const exitPrice = computed(() => (props.summary?.exit_ts ? detail.value?.exit_price ?? props.summary?.exit_price ?? null : null))
const mfeText = computed(() => excursionText(detail.value?.mfe ?? props.summary?.mfe, props.summary?.mfe_r))
const maeText = computed(() => excursionText(detail.value?.mae ?? props.summary?.mae, props.summary?.mae_r))
const cost = computed(() => detail.value?.cost ?? null)
const costStatus = computed(() => costExplanation(detail.value))
const costAlertType = computed(() => (costStatus.value.type === 'success' ? 'success' : costStatus.value.type === 'warning' ? 'warning' : 'info'))

const scoreCards = computed(() =>
  metricLabels.map((item) => ({
    ...item,
    value: publishedScore(props.summary, item.key),
  })),
)
const explanations = computed(() => {
  const merged = [
    ...(props.summary?.score_explanations ?? []),
    ...(detail.value?.review_scores?.explanations ?? []),
    ...(detail.value?.quality?.explanations ?? []),
  ]
  return [...new Set(merged)]
})
const modules = computed(() => {
  const source = detail.value?.review_scores?.evidence?.modules ?? {}
  return Object.entries(source).map(([key, module]) => ({ key, ...module }))
})

function nodeFacts(node: ReviewLifecycleNode) {
  return Object.entries(node.evidence ?? {})
    .filter(([, value]) => typeof value === 'number' || typeof value === 'string' || typeof value === 'boolean')
    .slice(0, 6)
    .map(([key, value]) => ({ key, value: String(value).slice(0, 80) }))
}
function refreshInstances() {
  if (props.summary) void instances.loadDetail(props.summary, true)
}
function openChart() {
  if (props.summary) emit('open-chart', props.summary)
}
function retryDetail() {
  if (props.summary) void load(props.summary.event_id, props.summary.result_version)
}
function onShow(value: boolean) {
  emit('update:show', value)
  if (!value) cancel()
}
</script>

<template>
  <n-drawer :show="show" placement="right" width="min(720px, 94vw)" @update:show="onShow">
    <n-drawer-content :native-scrollbar="false" closable :header-style="{ padding: '10px 16px' }" :body-content-style="{ padding: '0 16px 16px' }">
      <template #header>
        <div v-if="summary" class="dd-head">
          <div class="dd-title-row">
            <span class="dd-sym">{{ summary.symbol }}</span>
            <span class="dd-dir" :class="summary.direction === 'up' ? 'up' : 'down'">{{ summary.direction === 'up' ? '做多' : '做空' }}</span>
            <span class="dd-id rv-num">#{{ summary.event_id }}</span>
            <span class="dd-state" :class="`st-${state.type}`">{{ state.text }}</span>
            <n-button size="tiny" secondary type="primary" class="dd-chart" @click="openChart">
              <template #icon><n-icon :component="ChartLine" /></template>
              复盘K线
            </n-button>
          </div>
          <div class="dd-sub">
            预警 {{ summary.warning_ts }} · {{ summary.grade }} / {{ summary.level }} · 净R
            <b :class="rClass(summary.net_r)">{{ fmtR(summary.net_r) }}</b>
          </div>
        </div>
      </template>

      <div v-if="summary" class="dd-body">
        <EnergyRegimeBadge :symbol="summary.symbol" :direction="summary.direction" :snapshot="summary.energy_regime" detailed />
        <div v-for="t in detail?.energy_triggers" :key="t.instance_id + t.trigger_ts" class="dd-sub">
          触发前 · {{ t.strategy_id }} / {{ t.instance_id.slice(0, 8) }} · {{ t.trigger_ts.slice(5) }}
          <template v-if="t.er23 != null && t.peer_pct != null">
            <b>{{ t.regime }}</b> ER23 {{ t.er23.toFixed(4) }}
            · 其余七品种 {{ t.peer_pct > 0 ? '涨' : t.peer_pct < 0 ? '跌' : '平' }} {{ Math.abs(t.peer_pct).toFixed(3) }}%
            · 行情截至 {{ t.bar_end?.slice(5, 16) }}
          </template>
          <template v-else>暂无可用快照</template>
        </div>
        <ContinuationBadge v-if="summary.continuation" :snapshot="detail?.summary?.continuation ?? summary.continuation" detailed />
        <n-tabs v-model:value="tab" type="line" size="small" class="dd-tabs">
          <n-tab-pane name="lifecycle" tab="生命周期">
            <n-alert type="info" :show-icon="false" class="mode-alert">
              复盘模拟口径：固定一手、固定 1R 止盈、5 分钟回放、含滑点与估算费用；与「实例表现」中的实盘/模拟实例实际成交分开统计。
            </n-alert>

            <div class="kpi-grid rv-num">
              <div class="kpi"><span>计划入场</span><b>{{ fmtNumber(summary.plan?.entry, 1) }}</b></div>
              <div class="kpi"><span>初始止损</span><b>{{ fmtNumber(summary.plan?.stop, 1) }}</b></div>
              <div class="kpi"><span>参考止盈</span><b>{{ fmtNumber(summary.plan?.reference_target, 1) }}</b></div>
              <div class="kpi"><span>模拟成交</span><b>{{ fmtNumber(fillPrice, 1) }}</b></div>
              <div class="kpi"><span>模拟平仓</span><b>{{ fmtNumber(exitPrice, 1) }}</b></div>
              <div class="kpi"><span>风险</span><b>{{ summary.risk_points == null ? '—' : `${fmtNumber(summary.risk_points, 1)} 点` }}</b></div>
              <div class="kpi"><span>净R</span><b :class="rClass(summary.net_r)">{{ fmtR(summary.net_r) }}</b></div>
              <div class="kpi"><span>净金额</span><b :class="rClass(summary.net_amount)">{{ fmtAmount(summary.net_amount, 0) }}</b></div>
              <div class="kpi"><span>持仓K</span><b>{{ summary.entry_ts ? `${summary.bars_held}` : '—' }}</b></div>
              <div class="kpi"><span>等待K</span><b>{{ summary.wait_bars }}</b></div>
              <div class="kpi"><span>MFE</span><b>{{ mfeText }}</b></div>
              <div class="kpi"><span>MAE</span><b>{{ maeText }}</b></div>
            </div>

            <div class="section-title">复盘回放</div>
            <div v-if="loading && !detail" class="state-block"><n-spin size="small" /><span>正在加载同版本复盘详情…</span></div>
            <div v-else-if="error" class="state-block error">
              <span>{{ error }}</span>
              <n-button size="tiny" secondary @click="retryDetail">重试</n-button>
            </div>
            <div v-else-if="detail?.lifecycle?.length" class="life-list">
              <div v-for="node in detail.lifecycle" :key="node.sequence" class="life-node">
                <div class="life-rail"><i class="life-dot" /><i v-if="node.sequence !== detail.lifecycle[detail.lifecycle.length - 1].sequence" class="life-line" /></div>
                <div class="life-content">
                  <div class="life-head">
                    <span class="life-stage">{{ STAGE_LABELS[node.stage] ?? node.stage }}</span>
                    <span class="life-at rv-num">{{ node.occurred_at || '—' }}</span>
                  </div>
                  <div v-if="node.comment" class="life-comment">{{ node.comment }}</div>
                  <div v-if="nodeFacts(node).length" class="life-facts rv-num">
                    <span v-for="fact in nodeFacts(node)" :key="fact.key" class="fact">{{ fact.key }} {{ fact.value }}</span>
                  </div>
                </div>
              </div>
            </div>
            <div v-else class="state-block">暂无复盘生命周期记录</div>
          </n-tab-pane>

          <n-tab-pane name="instances">
            <template #tab>实例表现<span v-if="instanceBadge" class="tab-badge">{{ instanceBadge }}</span></template>
            <ReviewInstancePanel
              :trace="instanceTrace"
              :loading="instanceLoading"
              :error="instanceError"
              :focus-instance="focusInstance"
              @refresh="refreshInstances"
            />
          </n-tab-pane>

          <n-tab-pane name="scores" tab="A-B 细则">
            <div class="score-status-row">
              <span class="score-status">评分状态：{{ reviewScoreStatus(summary.score_status) }}</span>
              <span v-if="detail?.review_scores" class="score-status">v2 记录：{{ reviewScoreStatus(detail.review_scores.status) }}</span>
              <span v-if="summary.family_size > 1" class="score-status">同族 {{ summary.family_size }} 个，展示族首</span>
            </div>
            <div class="score-grid rv-num">
              <div v-for="card in scoreCards" :key="card.key" class="score-card">
                <span class="score-label">{{ card.label }} <i>/{{ card.max }}</i></span>
                <b class="score-value" :class="card.value == null ? 'rv-weak' : ''">{{ qualityText(card.value) }}</b>
              </div>
            </div>

            <template v-if="explanations.length">
              <div class="section-title">评分解释</div>
              <ul class="explain-list"><li v-for="(text, index) in explanations" :key="index">{{ text }}</li></ul>
            </template>

            <div v-if="loading && !detail" class="state-block"><n-spin size="small" /><span>正在加载评分证据…</span></div>
            <div v-else-if="modules.length">
              <div class="section-title">A/B 过程证据</div>
              <details v-for="module in modules" :key="module.key" class="module">
                <summary>{{ module.title || module.key }}</summary>
                <ul v-if="module.facts?.length" class="module-facts"><li v-for="(fact, index) in module.facts" :key="index">{{ fact }}</li></ul>
                <p v-if="module.reading" class="module-text"><b>解读：</b>{{ module.reading }}</p>
                <p v-if="module.limitations" class="module-text weak"><b>局限：</b>{{ module.limitations }}</p>
              </details>
            </div>
            <div v-else-if="!loading" class="state-block">暂无可展示的 A/B 过程证据；评分解释仍以上方为准。</div>
          </n-tab-pane>

          <n-tab-pane name="cost" tab="成本诊断">
            <n-alert :type="costAlertType" :show-icon="false" class="mode-alert">
              <b>{{ costStatus.title }}</b> · {{ costStatus.desc }}
            </n-alert>
            <div class="kpi-grid rv-num">
              <div class="kpi"><span>合约乘数</span><b>{{ detail?.multiplier == null ? '—' : fmtNumber(detail.multiplier, 1) }}</b></div>
              <div class="kpi"><span>手数</span><b>{{ cost?.volume ?? '—' }}</b></div>
              <div class="kpi"><span>最小跳动</span><b>{{ cost?.tick_size ?? '—' }}</b></div>
              <div class="kpi"><span>成本版本</span><b class="mono">{{ detail?.cost_version || summary.result_version }}</b></div>
              <div class="kpi"><span>毛R</span><b :class="rClass(summary.gross_r)">{{ fmtR(summary.gross_r) }}</b></div>
              <div class="kpi"><span>净R</span><b :class="rClass(summary.net_r)">{{ fmtR(summary.net_r) }}</b></div>
              <div class="kpi"><span>毛金额</span><b :class="rClass(summary.gross_amount)">{{ fmtAmount(summary.gross_amount, 0) }}</b></div>
              <div class="kpi"><span>净金额</span><b :class="rClass(summary.net_amount)">{{ fmtAmount(summary.net_amount, 0) }}</b></div>
              <div class="kpi"><span>入场滑点</span><b>{{ cost?.entry_slippage_ticks ?? '—' }} tick</b></div>
              <div class="kpi"><span>出场滑点</span><b>{{ cost?.exit_slippage_ticks ?? '—' }} tick</b></div>
              <div class="kpi"><span>附加费用</span><b>{{ cost?.additional_roundtrip_fee_ticks ?? '—' }} tick</b></div>
              <div class="kpi"><span>总摩擦</span><b>{{ cost?.total_friction_ticks ?? '—' }} tick</b></div>
            </div>
            <div class="section-title">金额拆分</div>
            <div class="cost-lines rv-num">
              <div class="cost-line"><span>入场滑点</span><b>{{ fmtAmount(cost?.entry_slippage_amount ?? null, 2) }}</b></div>
              <div class="cost-line"><span>出场滑点</span><b>{{ fmtAmount(cost?.exit_slippage_amount ?? null, 2) }}</b></div>
              <div class="cost-line"><span>附加费用</span><b>{{ fmtAmount(cost?.additional_fee_amount ?? null, 2) }}</b></div>
            </div>
            <p class="cost-note">
              净收益 = 毛收益 − 往返滑点 − 估算费用；金额只在乘数有效且成本已结算时给出，缺失不补零。
            </p>
          </n-tab-pane>
        </n-tabs>
      </div>
    </n-drawer-content>
  </n-drawer>
</template>

<style scoped>
.dd-head {
  min-width: 0;
}
.dd-title-row {
  display: flex;
  align-items: center;
  gap: 7px;
}
.dd-sym {
  font-size: 15px;
  font-weight: 650;
  letter-spacing: 0.3px;
}
.dd-dir {
  height: 18px;
  line-height: 18px;
  padding: 0 6px;
  border-radius: 4px;
  font-size: 10px;
  font-weight: 600;
}
.dd-dir.up {
  color: var(--rv-up);
  background: var(--rv-up-weak);
}
.dd-dir.down {
  color: var(--rv-down);
  background: var(--rv-down-weak);
}
.dd-id {
  color: var(--rv-text-3);
  font-size: 11px;
}
.dd-state {
  margin-left: 4px;
  font-size: 11px;
  color: var(--rv-text-2);
}
.dd-state.st-error {
  color: var(--rv-up);
}
.dd-state.st-success {
  color: var(--rv-down);
}
.dd-state.st-warning {
  color: var(--rv-warn);
}
.dd-chart {
  margin-left: auto;
}
.dd-sub {
  margin-top: 3px;
  font-size: 10px;
  color: var(--rv-text-3);
}
.dd-body {
  padding-top: 2px;
}
.mode-alert {
  margin: 8px 0 10px;
  font-size: 11px;
  line-height: 1.6;
}
.kpi-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 8px 10px;
}
.kpi {
  display: flex;
  flex-direction: column;
  gap: 1px;
  padding: 7px 9px;
  border: 1px solid var(--rv-border);
  border-radius: 7px;
  background: #fbfcfe;
  min-width: 0;
}
.kpi span {
  font-size: 10px;
  color: var(--rv-text-3);
}
.kpi b {
  font-size: 12px;
  font-weight: 600;
  color: var(--rv-text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.section-title {
  margin: 14px 0 6px;
  font-size: 11px;
  font-weight: 600;
  color: var(--rv-text-2);
}
.state-block {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 14px;
  border: 1px solid var(--rv-border);
  border-radius: 7px;
  background: #fbfcfe;
  font-size: 11px;
  color: var(--rv-text-2);
  line-height: 1.6;
}
.state-block.error {
  border-color: #f3c2c2;
  background: #fff5f5;
  color: #b42318;
  justify-content: space-between;
}
.life-list {
  display: flex;
  flex-direction: column;
}
.life-node {
  display: flex;
  gap: 8px;
}
.life-rail {
  width: 9px;
  display: flex;
  flex-direction: column;
  align-items: center;
  padding-top: 4px;
  flex: none;
}
.life-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #1d4ed8;
  flex: none;
}
.life-line {
  width: 1px;
  flex: 1;
  background: #e6eaf2;
  margin-top: 3px;
}
.life-content {
  padding-bottom: 10px;
  min-width: 0;
}
.life-head {
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.life-stage {
  font-size: 11px;
  font-weight: 600;
  color: var(--rv-text);
}
.life-at {
  font-size: 10px;
  color: var(--rv-text-3);
}
.life-comment {
  margin-top: 1px;
  font-size: 11px;
  color: var(--rv-text-2);
  line-height: 1.6;
  word-break: break-word;
}
.life-facts {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 8px;
  margin-top: 3px;
}
.fact {
  font-size: 9px;
  color: var(--rv-text-3);
  background: #f4f6fa;
  border-radius: 4px;
  padding: 1px 5px;
}
.tab-badge {
  margin-left: 4px;
  font-size: 9px;
  color: #0f5ecf;
  background: #eaf3ff;
  border-radius: 999px;
  padding: 0 5px;
}
.score-status-row {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 14px;
  margin: 8px 0 10px;
}
.score-status {
  font-size: 10px;
  color: var(--rv-text-3);
}
.score-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 8px;
}
.score-card {
  padding: 8px 10px;
  border: 1px solid var(--rv-border);
  border-radius: 7px;
  background: #fbfcfe;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.score-label {
  font-size: 10px;
  color: var(--rv-text-3);
}
.score-label i {
  font-style: normal;
  color: #b0b7c3;
}
.score-value {
  font-size: 16px;
  font-weight: 650;
  color: var(--rv-text);
}
.explain-list {
  margin: 0;
  padding-left: 16px;
  font-size: 11px;
  line-height: 1.7;
  color: var(--rv-text-2);
}
.module {
  margin-bottom: 6px;
  border: 1px solid var(--rv-border);
  border-radius: 7px;
  background: #fbfcfe;
  padding: 6px 9px;
}
.module summary {
  font-size: 11px;
  font-weight: 600;
  color: var(--rv-text);
  cursor: pointer;
}
.module-facts {
  margin: 5px 0 0;
  padding-left: 16px;
  font-size: 10px;
  line-height: 1.7;
  color: var(--rv-text-2);
}
.module-text {
  margin: 5px 0 0;
  font-size: 10px;
  line-height: 1.6;
  color: var(--rv-text-2);
}
.module-text.weak {
  color: var(--rv-text-3);
}
.cost-lines {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.cost-line {
  display: flex;
  justify-content: space-between;
  padding: 6px 10px;
  border: 1px solid var(--rv-border);
  border-radius: 6px;
  background: #fbfcfe;
  font-size: 11px;
  color: var(--rv-text-2);
}
.cost-line b {
  color: var(--rv-text);
}
.cost-note {
  margin: 10px 0 0;
  font-size: 10px;
  line-height: 1.7;
  color: var(--rv-text-3);
}
.mono {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 10px !important;
  font-weight: 500 !important;
}
</style>
