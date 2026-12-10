<script setup lang="ts">
import { computed, ref } from 'vue'
import {
  NAlert,
  NButton,
  NCheckbox,
  NEmpty,
  NIcon,
  NPopover,
  NSpin,
  NTag,
} from 'naive-ui'
import {
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Plus,
  Refresh,
  X,
} from '@vicons/tabler'
import {
  inferInstanceEnvironment,
  useLiveTraderStore,
  type CombinedPositionRow,
} from '../stores/liveTrader'
import type { OverviewManagedPosition, TraderInstanceRow, TraderOverviewInstance } from '../types'
import { strategyLabel } from '../utils/traderStrategyVersions'

const props = defineProps<{
  getInstrumentName: (inst: string) => string
  onlyWithPositions: boolean
}>()

const emit = defineEmits<{
  (e: 'jump-instance', instanceId: string): void
}>()

const trader = useLiveTraderStore()
const collapsedMap = ref<Record<string, boolean>>({})

const catalogRows = computed(() => trader.instanceCatalog?.instances || [])

const groupedCatalog = computed(() => {
  const groups: Array<{
    env: 'real' | 'simnow' | 'paper'
    title: string
    rows: TraderInstanceRow[]
  }> = [
    { env: 'real', title: '实盘账户', rows: [] },
    { env: 'simnow', title: 'SimNow 仿真账户', rows: [] },
    { env: 'paper', title: '本地模拟账户', rows: [] },
  ]
  for (const row of catalogRows.value) {
    const env = inferInstanceEnvironment(row)
    const target = groups.find((g) => g.env === env)
    if (target) target.rows.push(row)
  }
  return groups.filter((g) => g.rows.length > 0)
})

const selectedChipRows = computed(() => {
  const catalogById = new Map(catalogRows.value.map((r) => [r.instance.id, r]))
  return trader.overviewSelectedIds.map((id) => {
    const cat = catalogById.get(id)
    const live = trader.overviewById[id]
    const env = live?.trading_environment || (cat ? inferInstanceEnvironment(cat) : 'real')
    const name = live?.name || cat?.instance.name || id
    const paused = live?.paused ?? cat?.paused ?? false
    return { id, env, name, paused }
  })
})

const visibleOverviewRows = computed(() => {
  if (!props.onlyWithPositions) return trader.overviewRows
  return trader.overviewRows.filter((row) => row.positions.length > 0)
})

function isExpanded(row: { instance: TraderOverviewInstance; positions: CombinedPositionRow<OverviewManagedPosition>[] }): boolean {
  const id = row.instance.instance_id
  if (id in collapsedMap.value) return !collapsedMap.value[id]
  return row.positions.length > 0
}

function toggleRowCollapse(id: string, currentExpanded: boolean) {
  collapsedMap.value[id] = currentExpanded
}

function setAllCollapsed(collapsed: boolean) {
  const next: Record<string, boolean> = {}
  for (const row of trader.overviewRows) {
    next[row.instance.instance_id] = collapsed
  }
  collapsedMap.value = next
}

defineExpose({ setAllCollapsed })

function envLabel(env: 'real' | 'simnow' | 'paper'): string {
  if (env === 'real') return '实盘'
  if (env === 'simnow') return 'SimNow'
  return '模拟'
}

function fmtMoney(val?: number | null, signed = false): string {
  if (val == null || Number.isNaN(val)) return '—'
  const abs = Math.abs(val).toLocaleString('zh-CN', { minimumFractionDigits: 2, maximumFractionDigits: 2 })
  if (signed) {
    return `${val >= 0 ? '+' : '-'}${abs}`
  }
  return val < 0 ? `-${abs}` : abs
}

function fmtPrice(v?: number | null): string {
  if (v == null || !Number.isFinite(v) || v <= 0) return '—'
  return Number.isInteger(v) ? v.toFixed(0) : v.toFixed(1)
}

function fmtClock(sec?: number | null): string {
  if (!sec || !Number.isFinite(sec)) return '未确认'
  const d = new Date(sec * 1000)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}

function strategyBadge(row: TraderOverviewInstance): string {
  if (!row.strategy?.strategy_id) return ''
  return strategyLabel(row.strategy.strategy_id, row.strategy.code_version)
}

function cardToneClass(entry: typeof trader.overviewRows[number]): string {
  if (entry.instance.execution_error || !entry.streamAlive || !entry.fundsValid) return 'tone-warn'
  if (entry.instance.paused) return 'tone-paused'
  return 'tone-ok'
}

function liveQuotePrice(row: TraderOverviewInstance, instId: string): number | null {
  const pq = row.position_quotes?.[instId.trim().toUpperCase()]
  if (!pq || pq.valid !== true || !Number.isFinite(pq.price) || pq.price <= 0) return null
  return pq.price
}

function profitBadgeLabel(pos: CombinedPositionRow<OverviewManagedPosition>): string {
  if (pos.profit_source === 'estimated') return '估算'
  if (pos.profit_source === 'paper') return '模拟账本'
  if (pos.profit_source === 'counter') return '柜台'
  return '未同步'
}

function profitBadgeClass(pos: CombinedPositionRow<OverviewManagedPosition>): string {
  if (pos.profit_source === 'estimated') return 'badge-est'
  if (pos.profit_source === 'paper') return 'badge-paper'
  return 'badge-counter'
}

function rowMargin(acc: TraderOverviewInstance['account']): number | null {
  if (!acc) return null
  return acc.margin ?? acc.curr_margin ?? 0
}
</script>

<template>
  <div class="overview-panel">
    <!-- 1. 已选实例快捷管理条 -->
    <div class="overview-selector-bar">
      <div class="selector-chips">
        <span class="selector-title">汇总范围</span>
        <span
          v-for="chip in selectedChipRows"
          :key="chip.id"
          class="inst-chip"
          :class="[`env-${chip.env}`, { 'is-paused': chip.paused }]"
        >
          <span class="chip-env-tag">{{ envLabel(chip.env) }}</span>
          <span class="chip-name">{{ chip.name }}</span>
          <button
            type="button"
            class="chip-remove-btn"
            title="从总览中移出该实例"
            @click="trader.toggleOverviewInstance(chip.id)"
          >
            <n-icon :component="X" :size="11" />
          </button>
        </span>

        <n-popover trigger="click" placement="bottom-start" :width="340">
          <template #trigger>
            <button type="button" class="add-inst-btn">
              <n-icon :component="Plus" :size="13" />
              <span>添加 / 管理实例</span>
            </button>
          </template>
          <div class="inst-picker-popover">
            <div class="picker-header">
              <span class="picker-title">选择纳入总览的实例</span>
              <div class="picker-quick-actions">
                <n-button size="tiny" quaternary @click="trader.selectOverviewPreset('real')">仅实盘</n-button>
                <n-button size="tiny" quaternary @click="trader.selectOverviewPreset('all')">全选</n-button>
                <n-button size="tiny" quaternary @click="trader.selectOverviewPreset('clear')">清空</n-button>
              </div>
            </div>
            <div v-if="!groupedCatalog.length" class="picker-empty">暂无可用实例</div>
            <div v-else class="picker-groups">
              <div v-for="group in groupedCatalog" :key="group.env" class="picker-group">
                <div class="picker-group-lbl">{{ group.title }}</div>
                <div
                  v-for="cat in group.rows"
                  :key="cat.instance.id"
                  class="picker-item"
                  @click="trader.toggleOverviewInstance(cat.instance.id)"
                >
                  <n-checkbox
                    :checked="trader.overviewSelectedIds.includes(cat.instance.id)"
                    @update:checked="() => trader.toggleOverviewInstance(cat.instance.id)"
                    @click.stop
                  />
                  <span class="picker-item-name">{{ cat.instance.name }}</span>
                  <span class="picker-item-sub font-num">
                    {{ cat.account.kind === 'paper' ? '模拟' : (cat.account.user_id || cat.account.id) }}
                  </span>
                  <span class="picker-item-state" :class="cat.paused ? 'is-paused' : 'is-running'">
                    {{ cat.paused ? '已暂停' : '运行中' }}
                  </span>
                </div>
              </div>
            </div>
          </div>
        </n-popover>
      </div>

      <div class="selector-alerts">
        <span v-if="trader.overviewSummary.hasMixedSim" class="mix-warning-pill">
          <n-icon :component="AlertTriangle" :size="12" />
          <span>含{{ trader.overviewSummary.hasSimnow && trader.overviewSummary.hasPaper ? '仿真与模拟' : trader.overviewSummary.hasSimnow ? '仿真' : '模拟' }}资金</span>
          <button
            type="button"
            class="mix-filter-btn"
            @click="trader.selectOverviewPreset('real')"
          >
            仅保留实盘
          </button>
        </span>
        <span v-if="trader.overviewSummary.dedupedAccounts" class="dedup-pill">
          同账户资金已去重
        </span>
      </div>
    </div>

    <n-alert v-if="trader.overviewError" type="warning" closable style="margin-bottom: 8px;" @close="trader.overviewError = ''">
      {{ trader.overviewError }}
    </n-alert>

    <!-- 2. 跨实例汇总资金横条（复用 account-strip 白底视觉风格） -->
    <div v-if="trader.overviewSelectedIds.length > 0" class="overview-summary-strip">
      <div class="acc-col">
        <span class="acc-label">汇总实例</span>
        <span class="acc-val font-num">{{ trader.overviewSummary.selectedCount }} 个</span>
        <span class="acc-sub font-num">
          已汇总 {{ trader.overviewSummary.validAccountCount }}/{{ trader.overviewSummary.totalAccountCount }} 个有效资金账户
        </span>
      </div>
      <div class="acc-divider" />
      <div class="acc-col">
        <span class="acc-label">汇总权益 (元)</span>
        <span class="acc-val font-num is-bold">
          {{ fmtMoney(trader.overviewSummary.balance) }}
        </span>
      </div>
      <div class="acc-divider" />
      <div class="acc-col">
        <span class="acc-label">汇总可用资金 (元)</span>
        <span class="acc-val font-num is-available">
          {{ fmtMoney(trader.overviewSummary.available) }}
        </span>
      </div>
      <div class="acc-divider" />
      <div class="acc-col">
        <span class="acc-label">保证金占用 (元)</span>
        <span class="acc-val font-num is-margin">
          {{ fmtMoney(trader.overviewSummary.margin) }}
        </span>
      </div>
      <div class="acc-divider" />
      <div class="acc-col">
        <span class="acc-label">柜台浮动盈亏</span>
        <span
          class="acc-val font-num"
          :class="trader.overviewSummary.brokerPositionProfit == null ? '' : trader.overviewSummary.brokerPositionProfit >= 0 ? 'is-up' : 'is-down'"
        >
          {{ fmtMoney(trader.overviewSummary.brokerPositionProfit, true) }}
        </span>
        <span class="acc-sub">柜台确认汇总</span>
      </div>
      <div class="acc-divider" />
      <div class="acc-col">
        <span class="acc-label">持仓估算合计</span>
        <span
          class="acc-val font-num"
          :class="trader.overviewSummary.estimatedTotal == null ? '' : trader.overviewSummary.estimatedTotal >= 0 ? 'is-up' : 'is-down'"
        >
          {{ fmtMoney(trader.overviewSummary.estimatedTotal, true) }}
        </span>
        <span class="acc-sub font-num">
          <template v-if="trader.overviewSummary.brokerCount > 0">
            {{
              trader.overviewSummary.estimatedCount === 0
                ? '待执行行情'
                : trader.overviewSummary.estimatedCount < trader.overviewSummary.brokerCount
                  ? `已估算 ${trader.overviewSummary.estimatedCount}/${trader.overviewSummary.brokerCount} 个持仓方向`
                  : `1Hz·已估算 ${trader.overviewSummary.estimatedCount}/${trader.overviewSummary.brokerCount} 方向`
            }}
          </template>
          <template v-else-if="trader.overviewSummary.paperLedgerTotal != null">
            模拟账本浮盈 {{ fmtMoney(trader.overviewSummary.paperLedgerTotal, true) }}
          </template>
          <template v-else>—</template>
        </span>
      </div>
      <div class="acc-divider" />
      <div class="acc-col">
        <span class="acc-label">当日平仓笔数</span>
        <span class="acc-val font-num">
          {{ trader.overviewSummary.todayClosedCount }} <span class="acc-unit">笔</span>
        </span>
        <span class="acc-sub">上海自然日已平仓</span>
      </div>
    </div>

    <!-- 3. 空状态 -->
    <div v-if="trader.overviewSelectedIds.length === 0" class="empty-holder">
      <n-empty description="暂未选择需要汇总的实盘或模拟实例">
        <template #extra>
          <div style="display: flex; gap: 8px; justify-content: center;">
            <n-button size="small" type="primary" @click="trader.selectOverviewPreset('real')">添加全部实盘实例</n-button>
            <n-button size="small" @click="trader.selectOverviewPreset('all')">添加全部实例</n-button>
          </div>
        </template>
      </n-empty>
    </div>

    <div v-else-if="trader.overviewLoading && trader.overviewRows.length === 0" class="empty-holder">
      <n-spin size="small" />
      <span style="margin-left: 10px; color: #64748b; font-size: 13px;">正在拉取各实例总览快照…</span>
    </div>

    <div v-else-if="visibleOverviewRows.length === 0" class="empty-holder">
      <n-empty description="当前勾选实例均无持仓" />
    </div>

    <!-- 4. 逐实例资金与精简持仓卡片列表 -->
    <div v-else class="overview-cards-list">
      <div
        v-for="entry in visibleOverviewRows"
        :key="entry.instance.instance_id"
        class="overview-inst-card"
        :class="cardToneClass(entry)"
      >
        <!-- 实例摘要头 -->
        <div class="ov-card-head">
          <div class="ov-head-left">
            <button
              type="button"
              class="ov-collapse-btn"
              :title="isExpanded(entry) ? '收起持仓明细' : '展开持仓明细'"
              @click="toggleRowCollapse(entry.instance.instance_id, isExpanded(entry))"
            >
              <n-icon :component="isExpanded(entry) ? ChevronDown : ChevronRight" :size="14" />
            </button>

            <button
              type="button"
              class="ov-inst-name-btn"
              title="跳转到该实例的当前在手持仓"
              @click="emit('jump-instance', entry.instance.instance_id)"
            >
              <span>{{ entry.instance.name }}</span>
              <n-icon :component="ExternalLink" :size="12" class="ov-jump-icon" />
            </button>

            <span class="ov-env-badge" :class="`env-${entry.instance.trading_environment}`">
              {{ envLabel(entry.instance.trading_environment) }}
            </span>

            <span class="ov-state-pill" :class="entry.instance.paused ? 'is-paused' : 'is-running'">
              {{ entry.instance.paused ? '已暂停' : '运行中' }}
            </span>

            <span v-if="!entry.instance.overview_ready || entry.needsResync" class="ov-warn-pill">
              待同步
            </span>
            <span v-else-if="!entry.streamAlive" class="ov-err-pill" title="流连接已断开或超时，显示最后一次缓存快照">
              断线（末次快照）
            </span>
            <span v-else-if="!entry.fundsValid" class="ov-warn-pill">
              柜台未就绪
            </span>

            <span v-if="strategyBadge(entry.instance)" class="ov-strat-tag">
              {{ strategyBadge(entry.instance) }}
            </span>

            <span v-if="entry.instance.execution_error" class="ov-err-text" :title="entry.instance.execution_error">
              {{ entry.instance.execution_error }}
            </span>
          </div>

          <div class="ov-head-metrics font-num">
            <div class="ov-metric">
              <span class="m-lbl">权益</span>
              <span class="m-val is-bold">{{ fmtMoney(entry.instance.account?.balance) }}</span>
            </div>
            <div class="ov-metric">
              <span class="m-lbl">可用</span>
              <span class="m-val is-available">{{ fmtMoney(entry.instance.account?.available) }}</span>
            </div>
            <div class="ov-metric">
              <span class="m-lbl">保证金</span>
              <span class="m-val is-margin">{{ fmtMoney(rowMargin(entry.instance.account)) }}</span>
            </div>
            <div class="ov-metric">
              <span class="m-lbl">柜台浮盈</span>
              <span
                class="m-val"
                :class="entry.instance.account?.position_profit == null ? '' : entry.instance.account.position_profit >= 0 ? 'is-up' : 'is-down'"
              >
                {{ fmtMoney(entry.instance.account?.position_profit, true) }}
              </span>
            </div>
            <div class="ov-metric">
              <span class="m-lbl">{{ entry.instance.trading_environment === 'paper' ? '模拟账本' : '1Hz估算' }}</span>
              <span
                v-if="entry.instance.trading_environment === 'paper'"
                class="m-val"
                :class="entry.paperLedgerTotal == null ? '' : entry.paperLedgerTotal >= 0 ? 'is-up' : 'is-down'"
              >
                {{ fmtMoney(entry.paperLedgerTotal, true) }}
              </span>
              <span
                v-else
                class="m-val"
                :class="entry.estimatedTotal == null ? '' : entry.estimatedTotal >= 0 ? 'is-up' : 'is-down'"
              >
                {{ fmtMoney(entry.estimatedTotal, true) }}
                <small v-if="entry.brokerCount > 0 && entry.estimatedCount < entry.brokerCount && entry.estimatedCount > 0" class="m-cov">
                  ({{ entry.estimatedCount }}/{{ entry.brokerCount }})
                </small>
              </span>
            </div>
            <div class="ov-metric">
              <span class="m-lbl">今日平仓</span>
              <span class="m-val">{{ entry.instance.statistics?.today_closed_count ?? 0 }}笔</span>
            </div>
            <div class="ov-metric ov-metric-time" title="最近一次资金确认时间">
              <span class="m-lbl">资金确认</span>
              <span class="m-val-muted">{{ fmtClock(entry.instance.account?.updated_at) }}</span>
            </div>
          </div>

          <div class="ov-head-actions">
            <button
              type="button"
              class="ov-remove-btn"
              title="从总览移除（不影响实例运行）"
              @click="trader.toggleOverviewInstance(entry.instance.instance_id)"
            >
              <n-icon :component="X" :size="13" />
            </button>
          </div>
        </div>

        <!-- 折叠时卸载精简持仓表格；仅在展开且有持仓时渲染 -->
        <div v-if="isExpanded(entry) && entry.positions.length > 0" class="ov-positions-wrap">
          <table class="ov-pos-table">
            <thead>
              <tr>
                <th>合约</th>
                <th>方向 / 手数</th>
                <th>开仓均价 → 最新执行价</th>
                <th>止损 / 目标</th>
                <th class="num-col">占用保证金</th>
                <th class="num-col">浮动盈亏</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="pos in entry.positions" :key="`${pos.instrument_id}:${pos.direction}:${pos.is_broker}`">
                <td>
                  <span class="pos-inst-name">{{ props.getInstrumentName(pos.instrument_id) }}</span>
                  <span class="pos-inst-code font-num">{{ pos.instrument_id }}</span>
                </td>
                <td>
                  <n-tag
                    :type="pos.direction === 'buy' || pos.direction === 'up' ? 'error' : 'success'"
                    size="tiny"
                    round
                  >
                    <template #icon>
                      <n-icon :component="pos.direction === 'buy' || pos.direction === 'up' ? ArrowUp : ArrowDown" />
                    </template>
                    {{ pos.direction === 'buy' || pos.direction === 'up' ? '做多' : '做空' }}
                  </n-tag>
                  <span class="pos-vol font-num">
                    {{ pos.position }}手 (今{{ pos.today_position }}/昨{{ pos.yd_position }})
                  </span>
                  <span v-if="!pos.is_broker" class="pos-tag-muted">未同步柜台</span>
                  <span v-else-if="pos.matched_managed_count === 0" class="pos-tag-muted">账户直持</span>
                </td>
                <td class="font-num">
                  <span>{{ pos.avg_price > 0 ? fmtPrice(pos.avg_price) : '—' }}</span>
                  <template v-if="liveQuotePrice(entry.instance, pos.instrument_id) != null">
                    <span class="price-arrow">→</span>
                    <span class="live-px">{{ fmtPrice(liveQuotePrice(entry.instance, pos.instrument_id)) }}</span>
                  </template>
                </td>
                <td class="font-num">
                  <span v-if="pos.matched_managed_count > 1" class="pos-multi-badge" title="同合约同方向存在多笔托管持仓">
                    多笔 ({{ pos.matched_managed_count }})
                  </span>
                  <template v-else-if="pos.managed">
                    <span class="stop-px">{{ fmtPrice(pos.managed.current_stop_price) }}</span>
                    <span class="price-arrow">→</span>
                    <span class="target-px">{{ fmtPrice(pos.managed.target_price) }}</span>
                  </template>
                  <span v-else class="text-muted">—</span>
                </td>
                <td class="num-col font-num">
                  {{ fmtMoney(pos.margin) }}
                </td>
                <td class="num-col font-num">
                  <span
                    class="pnl-val"
                    :class="pos.profit_source === 'none' ? 'text-muted' : pos.position_profit >= 0 ? 'is-up' : 'is-down'"
                  >
                    {{ pos.profit_source === 'none' ? '—' : fmtMoney(pos.position_profit, true) }}
                  </span>
                  <span class="pnl-src-badge" :class="profitBadgeClass(pos)">
                    {{ profitBadgeLabel(pos) }}
                  </span>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <div v-else-if="isExpanded(entry) && entry.positions.length === 0" class="ov-empty-pos">
          当前无在手持仓
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.overview-panel {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-bottom: 24px;
}

.overview-selector-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-radius: 7px;
  padding: 6px 12px;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.03);
}

.selector-chips {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.selector-title {
  font-size: 11.5px;
  font-weight: 700;
  color: #64748b;
  margin-right: 2px;
}

.inst-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 6px 2px 5px;
  border-radius: 5px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  font-size: 12px;
  color: #0f172a;
}

.inst-chip.is-paused {
  opacity: 0.72;
}

.chip-env-tag,
.ov-env-badge {
  font-size: 10px;
  font-weight: 700;
  padding: 1px 5px;
  border-radius: 4px;
  line-height: 1.3;
}

.env-real .chip-env-tag,
.ov-env-badge.env-real {
  background: #fee2e2;
  color: #b91c1c;
}

.env-simnow .chip-env-tag,
.ov-env-badge.env-simnow {
  background: #dbeafe;
  color: #1d4ed8;
}

.env-paper .chip-env-tag,
.ov-env-badge.env-paper {
  background: #dcfce7;
  color: #15803d;
}

.chip-name {
  font-weight: 600;
}

.chip-remove-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  border: none;
  background: transparent;
  color: #94a3b8;
  border-radius: 3px;
  cursor: pointer;
  padding: 0;
}

.chip-remove-btn:hover {
  background: #e2e8f0;
  color: #0f172a;
}

.add-inst-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 9px;
  border-radius: 5px;
  border: 1px dashed #cbd5e1;
  background: #ffffff;
  color: #2563eb;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.add-inst-btn:hover {
  background: #eff6ff;
  border-color: #93c5fd;
}

.selector-alerts {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.mix-warning-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: 999px;
  background: #fef3c7;
  border: 1px solid #fde68a;
  color: #b45309;
  font-size: 11px;
  font-weight: 600;
}

.mix-filter-btn {
  border: none;
  background: rgba(180, 83, 9, 0.12);
  color: #92400e;
  border-radius: 4px;
  padding: 1px 6px;
  font-size: 10.5px;
  font-weight: 700;
  cursor: pointer;
}

.mix-filter-btn:hover {
  background: rgba(180, 83, 9, 0.2);
}

.dedup-pill {
  font-size: 11px;
  font-weight: 600;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  border-radius: 999px;
  padding: 2px 8px;
}

.inst-picker-popover {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 360px;
  overflow-y: auto;
}

.picker-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  border-bottom: 1px solid #f1f5f9;
  padding-bottom: 6px;
}

.picker-title {
  font-size: 12px;
  font-weight: 700;
  color: #0f172a;
}

.picker-quick-actions {
  display: flex;
  gap: 2px;
}

.picker-groups {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.picker-group-lbl {
  font-size: 11px;
  font-weight: 700;
  color: #64748b;
  margin-bottom: 4px;
}

.picker-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 6px;
  border-radius: 5px;
  cursor: pointer;
  font-size: 12px;
}

.picker-item:hover {
  background: #f8fafc;
}

.picker-item-name {
  font-weight: 600;
  color: #0f172a;
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.picker-item-sub {
  font-size: 11px;
  color: #64748b;
}

.picker-item-state {
  font-size: 10.5px;
  font-weight: 600;
}

.picker-item-state.is-running {
  color: #15803d;
}

.picker-item-state.is-paused {
  color: #94a3b8;
}

.picker-empty {
  color: #94a3b8;
  font-size: 12px;
  padding: 12px 0;
  text-align: center;
}

.overview-summary-strip {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  background: #ffffff;
  padding: 8px 14px;
  border-radius: 7px;
  border: 1px solid #e2e8f0;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.03);
}

.acc-col {
  display: flex;
  flex-direction: column;
  gap: 1px;
  flex: 1;
  min-width: 110px;
}

.acc-label {
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
}

.acc-sub {
  font-size: 10px;
  color: #64748b;
  line-height: 1.2;
}

.acc-val {
  font-size: 15px;
  font-weight: 800;
  line-height: 1.2;
  color: #0f172a;
}

.acc-unit {
  font-size: 11.5px;
  font-weight: 500;
  color: #64748b;
}

.acc-divider {
  width: 1px;
  height: 24px;
  background: #e2e8f0;
  margin: 0 8px;
}

.is-available {
  color: #15803d;
}

.is-margin {
  color: #2563eb;
}

.is-up {
  color: #dc2626 !important;
}

.is-down {
  color: #16a34a !important;
}

.is-bold {
  font-weight: 800;
}

.overview-cards-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.overview-inst-card {
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.04);
  overflow: hidden;
}

.overview-inst-card.tone-ok {
  border-left: 3.5px solid #2563eb;
}

.overview-inst-card.tone-paused {
  border-left: 3.5px solid #94a3b8;
}

.overview-inst-card.tone-warn {
  border-left: 3.5px solid #dc2626;
}

.ov-card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 10px;
  padding: 9px 12px;
  background: #f8fafc;
  border-bottom: 1px solid #f1f5f9;
}

.ov-head-left {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-width: 0;
}

.ov-collapse-btn,
.ov-remove-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #64748b;
  border-radius: 4px;
  cursor: pointer;
  padding: 0;
}

.ov-collapse-btn:hover,
.ov-remove-btn:hover {
  background: #f1f5f9;
  color: #0f172a;
}

.ov-inst-name-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: none;
  background: transparent;
  padding: 0;
  font-size: 13.5px;
  font-weight: 800;
  color: #0f172a;
  cursor: pointer;
}

.ov-inst-name-btn:hover {
  color: #2563eb;
}

.ov-jump-icon {
  color: #94a3b8;
}

.ov-state-pill,
.ov-warn-pill,
.ov-err-pill,
.ov-strat-tag {
  font-size: 10.5px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
}

.ov-state-pill.is-running {
  background: #ecfdf5;
  color: #15803d;
}

.ov-state-pill.is-paused {
  background: #f1f5f9;
  color: #64748b;
}

.ov-warn-pill {
  background: #fef3c7;
  color: #b45309;
}

.ov-err-pill {
  background: #fee2e2;
  color: #dc2626;
}

.ov-strat-tag {
  background: #eff6ff;
  color: #1d4ed8;
}

.ov-err-text {
  font-size: 11px;
  color: #dc2626;
  max-width: 240px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ov-head-metrics {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 14px;
  margin-left: auto;
}

.ov-metric {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 1px;
}

.m-lbl {
  font-size: 10px;
  font-weight: 600;
  color: #94a3b8;
}

.m-val {
  font-size: 13px;
  font-weight: 700;
  color: #0f172a;
}

.m-val-muted {
  font-size: 11.5px;
  color: #64748b;
}

.m-cov {
  font-size: 10px;
  font-weight: 600;
  color: #64748b;
}

.ov-positions-wrap {
  padding: 0 12px 8px 12px;
  overflow-x: auto;
}

.ov-pos-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}

.ov-pos-table th {
  text-align: left;
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
  padding: 7px 8px 5px;
  border-bottom: 1px solid #f1f5f9;
  white-space: nowrap;
}

.ov-pos-table td {
  padding: 7px 8px;
  border-bottom: 1px solid #f8fafc;
  color: #0f172a;
  vertical-align: middle;
  white-space: nowrap;
}

.ov-pos-table tr:last-child td {
  border-bottom: none;
}

.ov-pos-table .num-col {
  text-align: right;
}

.pos-inst-name {
  font-weight: 700;
  color: #0f172a;
  margin-right: 6px;
}

.pos-inst-code {
  font-size: 11px;
  color: #64748b;
}

.pos-vol {
  margin-left: 6px;
  font-size: 11.5px;
  color: #334155;
}

.pos-tag-muted {
  margin-left: 6px;
  font-size: 10.5px;
  color: #64748b;
  background: #f1f5f9;
  padding: 1px 5px;
  border-radius: 4px;
}

.price-arrow {
  margin: 0 4px;
  color: #94a3b8;
}

.live-px {
  font-weight: 700;
  color: #2563eb;
}

.stop-px {
  color: #b45309;
  font-weight: 600;
}

.target-px {
  color: #15803d;
  font-weight: 600;
}

.pos-multi-badge {
  font-size: 11px;
  font-weight: 600;
  color: #1d4ed8;
  background: #eff6ff;
  border: 1px solid #bfdbfe;
  padding: 1px 6px;
  border-radius: 4px;
}

.pnl-val {
  font-weight: 800;
  font-size: 13px;
}

.pnl-src-badge {
  margin-left: 5px;
  font-size: 10px;
  font-weight: 600;
  padding: 1px 4px;
  border-radius: 3px;
}

.pnl-src-badge.badge-est {
  background: #eff6ff;
  color: #1d4ed8;
}

.pnl-src-badge.badge-paper {
  background: #ecfdf5;
  color: #15803d;
}

.pnl-src-badge.badge-counter {
  background: #f1f5f9;
  color: #64748b;
}

.ov-empty-pos {
  padding: 8px 14px;
  font-size: 11.5px;
  color: #94a3b8;
}

.empty-holder {
  display: flex;
  justify-content: center;
  align-items: center;
  min-height: 220px;
  background: #ffffff;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
}

.text-muted {
  color: #94a3b8;
}
</style>
