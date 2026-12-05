<script setup lang="ts">
import { h, onBeforeUnmount, onMounted, ref } from 'vue'
import {
  NButton,
  NCard,
  NDataTable,
  NEmpty,
  NInputNumber,
  NIcon,
  NSelect,
  NSpace,
  NTag,
  NText,
  type DataTableColumns,
} from 'naive-ui'
import { api, onScanCompleted } from '../../services/api'
import {
  REVIEW_DIMENSIONS,
  REVIEW_STATS_SCOPES,
  fmtPct,
  fmtR,
  useReviewStore,
  type StatsScopeKey,
} from '../../stores/review'
import { AlertTriangle, ChevronDown, ChevronUp } from '@vicons/tabler'
import { notify } from '../../utils/notify'
import type { GroupStat } from '../../types'
import { isRebuildingAllSignals, runRebuildAllSignals } from '../../utils/reviewRebuild'

/** 旧统计与概率模型：保持原有口径，Step 9 再决定去留；不参与新复盘快照统计。 */
const review = useReviewStore()
const v2Columns: any = [
  { title: "event", key: "event_id", width: 90 },
  { title: "model", key: "model_id", width: 160, ellipsis: { tooltip: true } },
  { title: "P(win)", key: "p_win", width: 90, render: (row: any) => row.p_win == null ? "—" : (row.p_win as number).toFixed(3) },
  { title: "logit", key: "logit", width: 90, render: (row: any) => row.logit == null ? "—" : (row.logit as number).toFixed(2) },
  { title: "predicted_at", key: "predicted_at", width: 160 },
]
const loading = ref(false)
const error = ref('')
const showV2Details = ref(false)
const scoreMinInput = ref<number | null>(null)
const scoreMaxInput = ref<number | null>(null)

/** 绿跌红涨：盈利/正向用红，亏损/负向用绿 */
const rColor = (v: number | null | undefined) => (v == null || v >= 0 ? '#e03131' : '#0f9d58')

function sampleTag(n: number) {
  if (n < 20) {
    return h(NTag, { type: 'warning', size: 'tiny', bordered: false }, { default: () => `样本${n}` })
  }
  return h(NText, { depth: 3, style: 'font-size:12px' }, { default: () => `${n}` })
}

const groupColumns: DataTableColumns<GroupStat> = [
  { title: '分组', key: 'key', minWidth: 90, ellipsis: { tooltip: true } },
  {
    title: '实例',
    key: 'n',
    width: 90,
    align: 'right',
    render: (r) => sampleTag(r.n),
  },
  { title: '已结算', key: 'settled', width: 80, align: 'right' },
  { title: '胜', key: 'wins', width: 70, align: 'right', render: (r) => h('span', { style: 'color:#e03131' }, r.wins) },
  { title: '负', key: 'losses', width: 70, align: 'right', render: (r) => h('span', { style: 'color:#0f9d58' }, r.losses) },
  {
    title: '胜率',
    key: 'win_rate',
    width: 90,
    align: 'right',
    render: (r) => {
      if (!r.settled || r.win_rate == null) return '—'
      const color = r.win_rate >= 0.5 ? '#e03131' : '#0f9d58'
      return h('span', { style: `color:${color};font-weight:600` }, fmtPct(r.win_rate))
    },
  },
  {
    title: '平均R',
    key: 'avg_r',
    width: 100,
    align: 'right',
    render: (r) => {
      const v = r.avg_r
      if (v == null) return h(NText, { depth: 3 }, { default: () => '—' })
      return h('span', { style: `color:${rColor(v)};font-weight:600` }, fmtR(v))
    },
  },
  {
    title: '平均K线',
    key: 'avg_bars',
    width: 90,
    align: 'right',
    render: (r) => (r.avg_bars == null ? '—' : r.avg_bars.toFixed(1)),
  },
  {
    title: '均盈R',
    key: 'avg_win_r',
    width: 90,
    align: 'right',
    render: (r) => (r.avg_win_r == null ? '—' : fmtR(r.avg_win_r)),
  },
  {
    title: '均亏R',
    key: 'avg_loss_r',
    width: 90,
    align: 'right',
    render: (r) => (r.avg_loss_r == null ? '—' : fmtR(r.avg_loss_r)),
  },
  {
    title: '盈亏比',
    key: 'payoff',
    width: 80,
    align: 'right',
    render: (r) => (r.payoff == null ? '—' : r.payoff.toFixed(2)),
  },
  {
    title: '盈利因子',
    key: 'profit_factor',
    width: 90,
    align: 'right',
    render: (r) => (r.profit_factor == null ? '—' : r.profit_factor.toFixed(2)),
  },
  {
    title: 'R≥1',
    key: 'r_ge1_rate',
    width: 80,
    align: 'right',
    render: (r) => fmtPct(r.r_ge1_rate),
  },
  {
    title: 'R≥2',
    key: 'r_ge2_rate',
    width: 80,
    align: 'right',
    render: (r) => fmtPct(r.r_ge2_rate),
  },
  {
    title: 'MFE≥1',
    key: 'mfe_ge1_rate',
    width: 90,
    align: 'right',
    render: (r) => fmtPct(r.mfe_ge1_rate),
  },
  {
    title: 'MAE≤-1',
    key: 'mae_le_neg1_rate',
    width: 90,
    align: 'right',
    render: (r) => fmtPct(r.mae_le_neg1_rate),
  },
  {
    title: '均R(MFE≥1)',
    key: 'avg_r_mfe_ge1',
    width: 110,
    align: 'right',
    render: (r) => (r.avg_r_mfe_ge1 == null ? '—' : fmtR(r.avg_r_mfe_ge1)),
  },
  {
    title: '均R(MAE≤-1)',
    key: 'avg_r_mae_le_neg1',
    width: 115,
    align: 'right',
    render: (r) => (r.avg_r_mae_le_neg1 == null ? '—' : fmtR(r.avg_r_mae_le_neg1)),
  },
  {
    title: '净R',
    key: 'avg_net_r',
    width: 90,
    align: 'right',
    render: (r) => {
      if (r.avg_net_r == null) return '—'
      return h('span', { style: `color:${rColor(r.avg_net_r)};font-weight:600` }, fmtR(r.avg_net_r))
    },
  },
  { title: '扩展目标', key: 'ext_target_n', width: 90, align: 'right' },
  { title: 'TP1', key: 'tp1_exits', width: 70, align: 'right' },
  { title: 'TP2', key: 'tp2_exits', width: 70, align: 'right' },
  {
    title: 'TP2转化',
    key: 'tp2_conversion',
    width: 90,
    align: 'right',
    render: (r) => fmtPct(r.tp2_conversion),
  },
  {
    title: 'TP2/扩展止盈',
    key: 'tp2_of_ext_rate',
    width: 110,
    align: 'right',
    render: (r) => fmtPct(r.tp2_of_ext_rate),
  },
  { title: '在途', key: 'pending', width: 70, align: 'right' },
  { title: '未触发', key: 'no_trigger', width: 80, align: 'right' },
  { title: '换月', key: 'rollover', width: 70, align: 'right' },
  {
    title: '缺口成交',
    key: 'gap_entry',
    width: 90,
    align: 'right',
    render: (r) => (r.gap_entry || r.gap_exit ? `${r.gap_entry}/${r.gap_exit}` : '—'),
  },
]
async function load(dim?: string, scope?: StatsScopeKey) {
  loading.value = true
  error.value = ''
  try {
    await review.load(dim, scope)
  } catch (e) {
    error.value = String(e)
    notify.error(String(e))
  } finally {
    loading.value = false
  }
}

async function refresh() {
  try {
    await review.refresh()
    notify.success('复盘数据已刷新')
  } catch (e) {
    notify.error(String(e))
  }
}

async function handleRebuildAll() {
  const success = await runRebuildAllSignals()
  if (success) void load()
}

let scoreTimer: ReturnType<typeof setTimeout> | undefined
function onScoreRangeInput() {
  if (scoreTimer) clearTimeout(scoreTimer)
  scoreTimer = setTimeout(() => {
    void review.setScoreRange(scoreMinInput.value, scoreMaxInput.value)
  }, 400)
}

let unlisten: (() => void) | null = null
onMounted(async () => {
  void load()
  try {
    unlisten = await onScanCompleted(() => void load())
  } catch {
    // 旧构建/权限缺失时监听失败不应阻塞数据加载
  }
})
onBeforeUnmount(() => {
  if (scoreTimer) clearTimeout(scoreTimer)
  unlisten?.()
})
</script>

<template>
  <div class="models-panel">
    <div class="models-head">
      <div>
        <div class="models-title">概率模型与历史统计</div>
        <div class="models-sub">旧入场分口径，独立于上方新复盘快照；仅作诊断参考，不参与总览统计。</div>
      </div>
      <n-space align="center" :size="8">
        <n-button size="small" :loading="review.refreshing" @click="refresh">刷新统计</n-button>
        <n-button size="small" type="warning" secondary :loading="isRebuildingAllSignals" @click="handleRebuildAll">
          <template #icon><n-icon :component="AlertTriangle" /></template>
          重建全部信号
        </n-button>
      </n-space>
    </div>

    <n-space align="center" :size="8" wrap>
      <n-select
        v-model:value="review.statsScope"
        size="small"
        :options="REVIEW_STATS_SCOPES.map(s => ({ label: s.label, value: s.key }))"
        style="width: 140px"
        @update:value="(v: string) => load(undefined, v as StatsScopeKey)"
      />
      <n-select
        v-model:value="review.dimension"
        size="small"
        :options="REVIEW_DIMENSIONS.map(d => ({ label: d.label, value: d.key }))"
        style="width: 180px"
        @update:value="() => load()"
      />
      <span class="models-hint">评分区间</span>
      <n-input-number v-model:value="scoreMinInput" size="small" clearable :show-button="false" placeholder="下限" style="width: 84px" :min="0" :max="5" :step="0.1" @update:value="onScoreRangeInput" />
      <span class="models-hint">~</span>
      <n-input-number v-model:value="scoreMaxInput" size="small" clearable :show-button="false" placeholder="上限" style="width: 84px" :min="0" :max="5" :step="0.1" @update:value="onScoreRangeInput" />
      <n-text v-if="error" type="error" style="font-size: 12px">{{ error }}</n-text>
    </n-space>

    <n-card size="small" class="v2-card">
      <template #header>
        <div class="v2-header">
          <div>
            <span class="v2-title">突破前概率模型</span>
            <span class="v2-subtitle">预警确认时冻结；预测突破成交后按既定规则退出的净盈利概率</span>
          </div>
          <n-button v-if="review.v2Predictions.length || review.v2Report" secondary size="small" class="v2-toggle" @click="showV2Details = !showV2Details">
            <template #icon><n-icon :component="showV2Details ? ChevronUp : ChevronDown" /></template>
            {{ showV2Details ? '收起模型明细' : '展开模型明细' }}
          </n-button>
        </div>
      </template>
      <n-space vertical :size="12">
        <n-space align="center" :size="8" wrap>
          <n-text depth="3" style="font-size:12px">模型</n-text>
          <n-select v-model:value="review.v2SelectedModel" :options="review.v2Models.map(m => ({ label: `${m.model_id} (${m.name})`, value: m.model_id }))" placeholder="选择模型查看预测" clearable style="width: 280px" size="small" />
          <n-button size="small" type="primary" :disabled="!review.v2SelectedModel" @click="review.loadV2Predictions()">加载预测</n-button>
          <n-tag v-if="review.v2Models.length" type="info" size="small">{{ review.v2Models.length }} 个模型</n-tag>
          <n-tag v-else type="warning" size="small">暂无经验证概率</n-tag>
        </n-space>
        <div v-if="showV2Details" class="v2-details">
          <n-text v-if="review.v2Report" depth="3" class="v2-report">{{ JSON.stringify(review.v2Report.summary ?? {}, null, 2).slice(0, 6000) }}</n-text>
          <n-data-table v-if="review.v2Predictions.length" :columns="v2Columns" :data="review.v2Predictions" :pagination="{ pageSize: 5 }" size="small" striped />
          <n-empty v-else description="暂无经验证概率；候选模型继续影子观察" />
          <n-text depth="3" class="v2-help">仅使用预警确认时已知特征。历史重建与实时预测分别记录；候选模型未通过前瞻验证时，不用于日常决策。</n-text>
        </div>
      </n-space>
    </n-card>

    <n-card size="small" class="overall-card">
      <n-space size="large" wrap>
        <div class="stat-item"><div class="stat-label">实例数</div><div class="stat-value">{{ review.stats?.overall.n ?? 0 }}</div></div>
        <div class="stat-item"><div class="stat-label">已结算</div><div class="stat-value">{{ review.stats?.overall.settled ?? 0 }}</div></div>
        <div class="stat-item"><div class="stat-label">胜率</div><div class="stat-value">{{ review.stats?.overall.settled ? fmtPct(review.stats.overall.win_rate) : '—' }}</div></div>
        <div class="stat-item"><div class="stat-label">平均R</div><div class="stat-value" :style="{ color: rColor(review.stats?.overall.avg_r) }">{{ fmtR(review.stats?.overall.avg_r) }}</div></div>
        <div class="stat-item"><div class="stat-label">缺口成交</div><div class="stat-value">{{ (review.stats?.overall.gap_entry ?? 0) + (review.stats?.overall.gap_exit ?? 0) }}</div></div>
        <div class="stat-item"><div class="stat-label">平均持仓K线</div><div class="stat-value">{{ review.stats?.overall.avg_bars == null ? '—' : review.stats.overall.avg_bars.toFixed(1) }}</div></div>
        <div class="stat-item"><div class="stat-label">在途/未触发</div><div class="stat-value">{{ review.stats?.overall.pending ?? 0 }} / {{ review.stats?.overall.no_trigger ?? 0 }}</div></div>
      </n-space>
    </n-card>

    <n-card size="small" class="groups-card">
      <template #header>
        <div class="groups-header"><n-text strong>旧口径分组统计</n-text><n-text depth="3" style="font-size:12px">与上方新复盘分组无关，仅用于对照</n-text></div>
      </template>
      <n-data-table :columns="groupColumns" :data="review.stats?.groups ?? []" size="small" :bordered="false" :loading="loading" max-height="320" :scroll-x="2100" />
      <n-empty v-if="!loading && !review.stats?.groups.length" description="暂无已回填的结局" style="margin-top: 12px" />
    </n-card>
  </div>
</template>

<style scoped>
.models-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-bottom: 8px;
}
.models-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.models-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--rv-text);
}
.models-sub {
  margin-top: 3px;
  font-size: 11px;
  color: var(--rv-text-3);
}
.models-hint {
  font-size: 11px;
  color: var(--rv-text-3);
}
.v2-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.v2-title {
  font-weight: 600;
}
.v2-subtitle {
  margin-left: 8px;
  color: #97a0b3;
  font-size: 12px;
  font-weight: 400;
}
.v2-toggle {
  flex: none;
  border-radius: 7px;
  font-size: 12px;
  font-weight: 500;
}
.v2-details {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 2px;
}
.v2-report {
  display: block;
  max-height: 180px;
  overflow: auto;
  padding: 8px;
  border-radius: 6px;
  background: #f8f9fb;
  white-space: pre-wrap;
  font-size: 12px;
  scrollbar-width: thin;
}
.v2-help {
  font-size: 11px;
  line-height: 1.6;
}
.stat-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 100px;
}
.stat-label {
  font-size: 12px;
  color: #97a0b3;
}
.stat-value {
  font-size: 22px;
  font-weight: 700;
  color: #1f2329;
  font-variant-numeric: tabular-nums;
}
.groups-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
}
</style>
