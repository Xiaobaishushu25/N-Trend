<script setup lang="ts">
import { computed, ref } from 'vue'
import { NButton, NDrawer, NDrawerContent, NEmpty, NRadioButton, NRadioGroup, NTag } from 'naive-ui'
import { RATING_META, type BlindSignal, type BucketStats, type CrossTabRow, type Rating, type ReviewDecision } from './types'

const props = defineProps<{
  show: boolean
  stats: {
    buckets: BucketStats[]
    equityPoints: { ts: string; baseR: number; weightedR: number; weightedNormR: number; rating: Rating }[]
    avgWeight: number
    crossTabs: Record<'direction' | 'level' | 'warning_kind' | 'grade', CrossTabRow[]>
    reviewedRows: { signal: BlindSignal; decision: ReviewDecision }[]
    reviewedCount: number
    totalCount: number
    ratingCounts: Record<Rating, number>
  } | null
}>()

const emit = defineEmits<{
  (e: 'update:show', value: boolean): void
  (e: 'jump-signal', id: string): void
}>()

const filterRating = ref<'all' | Rating>('all')
const crossDim = ref<'direction' | 'level' | 'warning_kind' | 'grade'>('direction')

const fmtPct = (v: number) => `${v.toFixed(1)}%`
const fmtR = (v: number | null) => (v == null ? '—' : `${v >= 0 ? '+' : ''}${v.toFixed(3)}R`)
const fmtAmt = (v: number) => `${v >= 0 ? '+' : ''}${v.toFixed(0)} 元`

const filteredRows = computed(() => {
  const rows = props.stats?.reviewedRows ?? []
  const list = filterRating.value === 'all' ? rows : rows.filter((r) => r.decision.rating === filterRating.value)
  return list.slice().sort((a, b) => b.decision.updatedAt.localeCompare(a.decision.updatedAt))
})

const crossRows = computed(() => props.stats?.crossTabs[crossDim.value] ?? [])

const chartSvg = computed(() => {
  const pts = props.stats?.equityPoints ?? []
  if (pts.length < 2) return null
  const W = 720
  const H = 190
  const pad = { l: 44, r: 16, t: 14, b: 22 }
  const iw = W - pad.l - pad.r
  const ih = H - pad.t - pad.b
  const vals = [0, ...pts.flatMap((p) => [p.baseR, p.weightedNormR])]
  const minV = Math.min(...vals)
  const maxV = Math.max(...vals)
  const span = Math.max(0.5, maxV - minV)
  const sx = (i: number) => pad.l + (i / (pts.length - 1)) * iw
  const sy = (v: number) => pad.t + ((maxV - v) / span) * ih
  const basePath = pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${sx(i).toFixed(1)},${sy(p.baseR).toFixed(1)}`).join(' ')
  const weightedPath = pts
    .map((p, i) => `${i === 0 ? 'M' : 'L'}${sx(i).toFixed(1)},${sy(p.weightedNormR).toFixed(1)}`)
    .join(' ')
  const zeroY = sy(0)
  return {
    W,
    H,
    basePath,
    weightedPath,
    zeroY,
    maxLabel: `${maxV >= 0 ? '+' : ''}${maxV.toFixed(1)}R`,
    minLabel: `${minV >= 0 ? '+' : ''}${minV.toFixed(1)}R`,
    lastBase: pts[pts.length - 1].baseR,
    lastWeighted: pts[pts.length - 1].weightedNormR,
  }
})

function rowBucketClass(key: string): string {
  if (key === 'accepted') return 'row-accepted'
  if (key === 'reviewed' || key === 'baseline') return 'row-summary'
  return ''
}
</script>

<template>
  <n-drawer :show="show" :width="920" placement="right" @update:show="emit('update:show', $event)">
    <n-drawer-content title="盲测复盘统计报告（仅在打开本面板时结算展示）" closable>
      <div v-if="!stats || stats.reviewedCount === 0" class="empty-wrap">
        <n-empty description="还没有已评价的信号，先完成几笔盲测打分再来查看胜率吧" />
      </div>

      <template v-else>
        <!-- 顶部关键指标 -->
        <div class="kpi-grid">
          <div class="kpi-card">
            <div class="kpi-label">已复盘进度</div>
            <div class="kpi-val">{{ stats.reviewedCount }} / {{ stats.totalCount }}</div>
            <div class="kpi-sub">{{ ((stats.reviewedCount / Math.max(1, stats.totalCount)) * 100).toFixed(1) }}%</div>
          </div>
          <div class="kpi-card kpi-heavy">
            <div class="kpi-label">重仓胜率（净）</div>
            <div class="kpi-val">{{ fmtPct(stats.buckets[0].netWinRate) }}</div>
            <div class="kpi-sub">{{ stats.buckets[0].count }} 笔 · 均 {{ fmtR(stats.buckets[0].avgR) }}</div>
          </div>
          <div class="kpi-card kpi-accepted">
            <div class="kpi-label">认可合计（重/中/轻）</div>
            <div class="kpi-val">{{ fmtPct(stats.buckets[4].netWinRate) }}</div>
            <div class="kpi-sub">{{ stats.buckets[4].count }} 笔 · {{ fmtAmt(stats.buckets[4].netAmount) }}</div>
          </div>
          <div class="kpi-card kpi-skip">
            <div class="kpi-label">被筛掉（不做）胜率</div>
            <div class="kpi-val">{{ fmtPct(stats.buckets[3].netWinRate) }}</div>
            <div class="kpi-sub">{{ stats.buckets[3].count }} 笔 · 均 {{ fmtR(stats.buckets[3].avgR) }}</div>
          </div>
        </div>

        <!-- 四档明细表 -->
        <div class="section-title">各仓位档位胜率与期望对比（按实际成交净盈亏 / 含已确认手续费）</div>
        <div class="table-wrap">
          <table class="stat-table">
            <thead>
              <tr>
                <th class="left">分组</th>
                <th>样本数</th>
                <th>占比</th>
                <th>净胜 / 负 / 平</th>
                <th>净胜率</th>
                <th>毛胜率</th>
                <th>平均 R</th>
                <th>累计 R</th>
                <th>均盈 R / 均亏 R</th>
                <th>累计净盈亏</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="b in stats.buckets" :key="b.key" :class="rowBucketClass(b.key)">
                <td class="left font-bold">
                  <span
                    v-if="b.key in RATING_META"
                    class="dot"
                    :style="{ background: RATING_META[b.key as Rating].color }"
                  />
                  {{ b.label }}
                </td>
                <td>{{ b.count }}</td>
                <td>{{ b.key === 'baseline' ? '—' : fmtPct(b.sharePct) }}</td>
                <td>{{ b.netWins }} / {{ b.losses }} / {{ b.flat }}</td>
                <td :class="b.netWinRate >= 50 ? 'pos' : b.netWinRate > 0 ? 'warn' : ''">
                  <b>{{ fmtPct(b.netWinRate) }}</b>
                </td>
                <td>{{ fmtPct(b.grossWinRate) }}</td>
                <td :class="(b.avgR ?? 0) >= 0 ? 'pos' : 'neg'">{{ fmtR(b.avgR) }}</td>
                <td :class="b.totalR >= 0 ? 'pos' : 'neg'">{{ b.totalR >= 0 ? '+' : '' }}{{ b.totalR.toFixed(2) }}R</td>
                <td class="muted">{{ fmtR(b.avgWinR) }} / {{ fmtR(b.avgLossR) }}</td>
                <td :class="b.netAmount >= 0 ? 'pos' : 'neg'">{{ fmtAmt(b.netAmount) }}</td>
              </tr>
            </tbody>
          </table>
        </div>

        <!-- 模拟加权累计 R 对比曲线 -->
        <div v-if="chartSvg" class="chart-card">
          <div class="section-title" style="margin-top: 0">
            模拟加权累计 R 曲线（已评样本按时间顺序）
            <span class="chart-legend">
              <i class="lg-line lg-base" /> 原策略等权 ({{ chartSvg.lastBase >= 0 ? '+' : '' }}{{ chartSvg.lastBase.toFixed(2) }}R)
              <i class="lg-line lg-weighted" /> 人工权重归一 [重=3/中=2/轻=1/弃=0] ({{ chartSvg.lastWeighted >= 0 ? '+' : '' }}{{ chartSvg.lastWeighted.toFixed(2) }}R)
            </span>
          </div>
          <svg :viewBox="`0 0 ${chartSvg.W} ${chartSvg.H}`" class="eq-svg">
            <line
              x1="44"
              :x2="chartSvg.W - 16"
              :y1="chartSvg.zeroY"
              :y2="chartSvg.zeroY"
              stroke="#cbd5e1"
              stroke-dasharray="4 3"
            />
            <text x="4" y="18" class="axis-lbl">{{ chartSvg.maxLabel }}</text>
            <text x="4" :y="chartSvg.H - 22" class="axis-lbl">{{ chartSvg.minLabel }}</text>
            <path :d="chartSvg.basePath" fill="none" stroke="#94a3b8" stroke-width="1.8" />
            <path :d="chartSvg.weightedPath" fill="none" stroke="#cf1322" stroke-width="2.2" />
          </svg>
        </div>

        <!-- 交叉维度 -->
        <div class="section-header">
          <div class="section-title" style="margin: 0">交叉维度胜率拆解（看看你最擅长识别哪类形态）</div>
          <n-radio-group v-model:value="crossDim" size="small">
            <n-radio-button value="direction">方向</n-radio-button>
            <n-radio-button value="level">级别</n-radio-button>
            <n-radio-button value="warning_kind">预警类型</n-radio-button>
            <n-radio-button value="grade">原评级</n-radio-button>
          </n-radio-group>
        </div>
        <div class="table-wrap">
          <table class="stat-table">
            <thead>
              <tr>
                <th class="left">维度值</th>
                <th>基线 (笔 / 胜率)</th>
                <th>认可 (笔 / 胜率)</th>
                <th>认可均 R</th>
                <th>重仓 (笔 / 胜率)</th>
                <th>不做 (笔 / 胜率)</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="r in crossRows" :key="r.label">
                <td class="left font-bold">{{ r.label }}</td>
                <td>{{ r.baseCount }} / {{ fmtPct(r.baseNetWinRate) }}</td>
                <td>{{ r.acceptedCount }} / <b>{{ fmtPct(r.acceptedNetWinRate) }}</b></td>
                <td :class="(r.acceptedAvgR ?? 0) >= 0 ? 'pos' : 'neg'">{{ fmtR(r.acceptedAvgR) }}</td>
                <td>{{ r.heavyCount }} / {{ fmtPct(r.heavyNetWinRate) }}</td>
                <td>{{ r.skipCount }} / {{ fmtPct(r.skipNetWinRate) }}</td>
              </tr>
            </tbody>
          </table>
        </div>

        <!-- 已评明细回看 -->
        <div class="section-header">
          <div class="section-title" style="margin: 0">已评明细回看（点击可跳回对应 K 线）</div>
          <n-radio-group v-model:value="filterRating" size="small">
            <n-radio-button value="all">全部 ({{ stats.reviewedCount }})</n-radio-button>
            <n-radio-button value="heavy">重仓 ({{ stats.ratingCounts.heavy }})</n-radio-button>
            <n-radio-button value="medium">中仓 ({{ stats.ratingCounts.medium }})</n-radio-button>
            <n-radio-button value="light">轻仓 ({{ stats.ratingCounts.light }})</n-radio-button>
            <n-radio-button value="skip">不做 ({{ stats.ratingCounts.skip }})</n-radio-button>
          </n-radio-group>
        </div>
        <div class="table-wrap detail-wrap">
          <table class="stat-table">
            <thead>
              <tr>
                <th class="left">评分</th>
                <th class="left">品种</th>
                <th class="left">预警时间</th>
                <th>方向</th>
                <th>出场原因</th>
                <th>R 倍数</th>
                <th>净盈亏</th>
                <th class="left">备注</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="item in filteredRows" :key="item.signal.id">
                <td class="left">
                  <n-tag
                    size="small"
                    :bordered="false"
                    :style="{
                      color: RATING_META[item.decision.rating].color,
                      background: RATING_META[item.decision.rating].bg,
                      fontWeight: 600,
                    }"
                  >
                    {{ RATING_META[item.decision.rating].label }}
                  </n-tag>
                </td>
                <td class="left">{{ item.signal.symbol }} {{ item.signal.symbol_name }}</td>
                <td class="left mono">{{ item.signal.warning_ts.slice(5, 16) }}</td>
                <td>{{ item.signal.direction === 'up' ? '多' : '空' }}</td>
                <td>{{ item.signal.outcome.exit_reason }}</td>
                <td :class="(item.signal.outcome.r_multiple ?? 0) >= 0 ? 'pos' : 'neg'">
                  {{ fmtR(item.signal.outcome.r_multiple) }}
                </td>
                <td :class="item.signal.outcome.net_amount >= 0 ? 'pos' : 'neg'">
                  {{ fmtAmt(item.signal.outcome.net_amount) }}
                </td>
                <td class="left muted">{{ item.decision.note || '—' }}</td>
                <td>
                  <n-button size="tiny" quaternary type="primary" @click="emit('jump-signal', item.signal.id); emit('update:show', false)">
                    查看
                  </n-button>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>
    </n-drawer-content>
  </n-drawer>
</template>

<style scoped>
.empty-wrap {
  padding: 80px 0;
}
.kpi-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
  margin-bottom: 18px;
}
.kpi-card {
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  padding: 12px 14px;
  background: #f8fafc;
}
.kpi-heavy {
  border-color: rgba(207, 19, 34, 0.25);
  background: rgba(207, 19, 34, 0.04);
}
.kpi-accepted {
  border-color: rgba(22, 119, 255, 0.25);
  background: rgba(22, 119, 255, 0.04);
}
.kpi-skip {
  background: #f8fafc;
}
.kpi-label {
  font-size: 12px;
  color: #64748b;
}
.kpi-val {
  font-size: 22px;
  font-weight: 700;
  color: #0f172a;
  margin-top: 4px;
  font-variant-numeric: tabular-nums;
}
.kpi-sub {
  font-size: 12px;
  color: #475569;
  margin-top: 2px;
  font-variant-numeric: tabular-nums;
}
.section-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin: 18px 0 8px;
  flex-wrap: wrap;
}
.section-title {
  font-size: 13px;
  font-weight: 700;
  color: #1e293b;
  margin: 18px 0 8px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
}
.table-wrap {
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  overflow: auto;
}
.detail-wrap {
  max-height: 360px;
}
.stat-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.stat-table th,
.stat-table td {
  padding: 7px 10px;
  border-bottom: 1px solid #f1f5f9;
  text-align: right;
  white-space: nowrap;
}
.stat-table th {
  background: #f8fafc;
  color: #475569;
  font-weight: 600;
  position: sticky;
  top: 0;
  z-index: 1;
}
.stat-table th.left,
.stat-table td.left {
  text-align: left;
}
.row-accepted {
  background: rgba(22, 119, 255, 0.04);
}
.row-summary {
  background: #f8fafc;
}
.dot {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 50%;
  margin-right: 6px;
}
.pos {
  color: #cf1322;
}
.neg {
  color: #0f9d58;
}
.warn {
  color: #d97706;
}
.muted {
  color: #64748b;
}
.mono {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
}
.font-bold {
  font-weight: 600;
}
.chart-card {
  margin-top: 16px;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  padding: 12px 14px;
  background: #fff;
}
.chart-legend {
  font-weight: 400;
  font-size: 11px;
  color: #475569;
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.lg-line {
  display: inline-block;
  width: 14px;
  height: 2px;
  vertical-align: middle;
}
.lg-base {
  background: #94a3b8;
}
.lg-weighted {
  background: #cf1322;
}
.eq-svg {
  width: 100%;
  height: auto;
  display: block;
}
.axis-lbl {
  font-size: 10px;
  fill: #64748b;
}
</style>
