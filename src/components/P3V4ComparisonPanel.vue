<script setup lang="ts">
import type { P3V4Comparison, P3ShadowExit } from '../types'

defineProps<{ comparison: P3V4Comparison }>()

const money = (value: number | null) => value == null
  ? '—'
  : `${value > 0 ? '+' : ''}${value.toFixed(2)} 元`
const shanghai = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', hour12: false,
})
const status = {
  paired: '已配对',
  pending: '观察中',
  over_budget: '预算仅够一手',
  unavailable: '无法配对',
}
const reasons: Record<string, string> = {
  quote_gap: '行情缺口', execution_restarted: '服务重启', risk_budget: '实盘预算复核',
  unavailable_close_book: '缺可成交盘口', entry_time_corrected: '开仓时间校正',
  actual_fill_unverified: '实盘平仓不可核实', missing_trigger_quote: '缺触发记录',
  baseline_exit_changed: '实盘最终采用了其他退出',
  bar_gap: '缺已收盘的持仓 K 线', quote_buffer_overflow: '等待 K 线时盘口缓存已满',
}
const showExit = (exit: P3ShadowExit | null) => exit ? exit.price.toFixed(2) : '—'
const exitVariants = [
  { key: 's1_lock', label: 'S1 锁盈 · 0.7T / 1.8R / 0.8R' },
  { key: 'soft_no_follow', label: '无跟随 · 收紧至 −0.60R' },
] as const
const exitStatus = { paired: '已配对', pending: '观察中', unchanged: '未触发改动', unavailable: '无法配对', excluded: '策略外平仓' }
const exitReasons: Record<string, string> = {
  stop: '止损', no_follow: '无跟随', target_s1: 'S1 止盈', target_1r: '1R 止盈',
  s1_lock_stop: '锁盈止损', soft_no_follow_stop: '收紧止损', fixed_target: '固定止盈', time_exit: '持仓到期',
  pre_weekend: '周末前平仓', pre_holiday: '假期前平仓', contract_expiry: '合约到期', pre_calendar_end: '交易日历到期',
  manual: '手动平仓', external_manual: '柜台手动平仓', market_gap: '行情缺口风控退出', risk_budget: '风险预算退出',
}
</script>

<template>
  <section class="v4-comparison" aria-label="P3 V4 影子对比">
    <h3>P3 V4 影子对比</h3>
    <template v-if="comparison.single_exits">
      <dl class="v4-summary">
        <div v-for="variant in exitVariants" :key="variant.key">
          <dt>{{ variant.label }}</dt>
          <dd>
            {{ comparison.single_exits[variant.key].paired }} 笔配对 ·
            相比固定退出 {{ comparison.single_exits[variant.key].paired ? money(comparison.single_exits[variant.key].delta_yuan) : '—' }}
          </dd>
          <dd class="muted">
            {{ comparison.single_exits[variant.key].triggered }} 笔触发 ·
            {{ comparison.single_exits[variant.key].pending }} 笔观察中 ·
            {{ comparison.single_exits[variant.key].unavailable }} 笔无法配对
            <template v-if="comparison.single_exits[variant.key].excluded"> · {{ comparison.single_exits[variant.key].excluded }} 笔策略外平仓</template>
          </dd>
        </div>
      </dl>
      <p class="muted">两个影子共用 V4 的实际开仓，各自只改一条退出规则。实盘平仓后，已触发的影子继续跟踪同一交割合约，按买一或卖一和参考手续费估算差额。</p>
      <p v-if="!comparison.single_exits.observed">等待启用后的首笔 V4 开仓成交。</p>
      <div v-else class="v4-table-scroll">
        <table>
          <thead><tr><th>合约 / 信号</th><th>V4 费后</th><th>S1 锁盈差额</th><th>无跟随收紧差额</th></tr></thead>
          <tbody>
            <tr v-for="row in comparison.single_exits.recent" :key="row.id">
              <td>{{ row.instrument }} / {{ row.event_id ?? '—' }}
                <small>{{ shanghai.format(row.opened_at * 1000) }} · 净 RR 门槛 {{ row.min_net_rr }}</small>
              </td>
              <td>{{ money(row.actual_net_yuan) }}<small v-if="row.actual_reason">{{ exitReasons[row.actual_reason] ?? row.actual_reason }}</small></td>
              <td v-for="variant in exitVariants" :key="variant.key">
                {{ row[variant.key].status === 'paired' ? money(row[variant.key].delta_yuan) : exitStatus[row[variant.key].status] }}
                <small v-if="row[variant.key].unavailable">{{ reasons[row[variant.key].unavailable!] ?? row[variant.key].unavailable }}</small>
                <small v-else-if="row[variant.key].fill">
                  {{ exitReasons[row[variant.key].fill!.reason] ?? row[variant.key].fill!.reason }} · {{ showExit(row[variant.key].fill) }}
                </small>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
    <details :open="!comparison.single_exits">
    <summary>V3 两手与远 S1 对照</summary>
    <dl class="v4-summary">
      <div>
        <dt>V3 两手 · 余仓追踪</dt>
        <dd>{{ comparison.v3_two_lot.paired }} 笔配对 · 相比 V4 {{ comparison.v3_two_lot.paired ? money(comparison.v3_two_lot.delta_yuan) : '—' }}</dd>
        <dd class="muted">
          {{ comparison.v3_two_lot.pending }} 笔观察中 · {{ comparison.v3_two_lot.over_budget }} 笔预算仅够一手 ·
          {{ comparison.v3_two_lot.unavailable }} 笔无法配对
        </dd>
      </div>
      <div>
        <dt>仅做原 S1 大于 1R</dt>
        <dd>{{ comparison.far_s1.kept }} 笔保留 · {{ comparison.far_s1.skipped }} 笔跳过</dd>
        <dd class="muted">
          已核实 {{ comparison.far_s1.comparable }} 笔 ·
          保留组 {{ comparison.far_s1.settled ? money(comparison.far_s1.net_yuan) : '—' }} ·
          差额 {{ comparison.far_s1.comparable ? money(comparison.far_s1.delta_yuan) : '—' }}
        </dd>
        <dd v-if="comparison.far_s1.excluded" class="muted">{{ comparison.far_s1.excluded }} 笔策略外平仓</dd>
      </div>
    </dl>
    <p class="muted">以 V4 的实际开仓为起点。两手影子按相同入场价估算，首手到目标，余仓按 V3 的 0.8R 距离追踪。远 S1 对照复用实际自动平仓结果。</p>
    <p v-if="!comparison.observed">等待 V4 的首笔开仓成交。</p>
    <div v-else class="v4-table-scroll">
      <table>
        <thead><tr><th>合约 / 信号</th><th>原 S1 距离</th><th>V4 费后</th><th>V3 两手费后</th><th>影子成交价</th></tr></thead>
        <tbody>
          <tr v-for="row in comparison.recent" :key="row.id">
            <td>{{ row.instrument }} / {{ row.event_id ?? '—' }}<small>{{ shanghai.format(row.opened_at * 1000) }}</small></td>
            <td>{{ row.s1_r.toFixed(2) }}R<small>{{ row.far_s1 ? '保留' : '跳过' }}</small></td>
            <td>{{ money(row.actual_net_yuan) }}</td>
            <td>
              {{ row.v3_status === 'paired' ? money(row.v3_net_yuan) : status[row.v3_status] }}
              <small v-if="row.v3_invalid">{{ reasons[row.v3_invalid] ?? row.v3_invalid }}</small>
            </td>
            <td v-if="row.v3_common_exit">全平 {{ showExit(row.v3_common_exit) }}</td>
            <td v-else>{{ showExit(row.v3_first) }} / {{ showExit(row.v3_tail) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    </details>
  </section>
</template>

<style scoped>
.v4-comparison { background: #fff; border: 1px solid #dbe4ef; border-radius: 12px; padding: 18px; color: #1e293b; }
h3 { margin: 0; font-size: 16px; }
details { margin-top: 14px; }
summary { cursor: pointer; font-weight: 600; }
.v4-summary { display: flex; flex-wrap: wrap; gap: 12px; }
.v4-summary > div { flex: 1 1 240px; background: #f1f5f9; border-radius: 8px; padding: 10px 12px; }
dt, th { font-weight: 600; }
dd { margin: 4px 0 0; }
.muted, small { color: #475569; font-size: 12px; }
small { display: block; }
.v4-table-scroll { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; white-space: nowrap; }
th, td { text-align: left; padding: 7px 8px; border-bottom: 1px solid #e2e8f0; }
</style>
