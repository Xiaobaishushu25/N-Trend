<script setup lang="ts">
import type { StrategyComparisonSummary } from '../types'

defineProps<{ comparison: NonNullable<StrategyComparisonSummary['p2_ak']> }>()
const lanes = [
  { key: 'opening', label: '开盘快速到价' },
  { key: 'impulse', label: '盘中急冲' },
] as const
const signed = (n: number, unit: string) => `${n > 0 ? '+' : ''}${n.toFixed(2)}${unit}`
</script>

<template>
  <section class="ak" aria-label="P2 反向 K 线影子退出">
    <strong>P2 · 5 分钟 AK 影子退出</strong>
    <p>开盘快速到价限开盘前持仓、有利跳空且开盘未到 S1，60 秒内首次触及 S1。盘中急冲要求到价前 30 秒顺向净位移至少 {{ comparison.impulse_threshold_r.toFixed(4) }}R，排除开盘首分钟。</p>
    <div class="scroll">
      <table>
        <thead>
          <tr><th>触发类型</th><th>触发</th><th>待配对</th><th>无效</th><th>已配对</th><th>改善 / 持平 / 变差</th><th>平均增量</th><th>累计增量</th><th>估算毛差额</th></tr>
        </thead>
        <tbody>
          <tr v-for="{ key, label } in lanes" :key="key">
            <th>{{ label }}</th>
            <td>{{ comparison[key].count }}</td>
            <td>{{ comparison[key].active }}</td>
            <td>{{ comparison[key].invalid }}</td>
            <td>{{ comparison[key].paired }}</td>
            <td>{{ comparison[key].better }} / {{ comparison[key].paired - comparison[key].better - comparison[key].worse }} / {{ comparison[key].worse }}</td>
            <td>{{ comparison[key].mean_delta_r == null ? '—' : signed(comparison[key].mean_delta_r, 'R') }}</td>
            <td>{{ comparison[key].paired ? signed(comparison[key].total_delta_r, 'R') : '—' }}</td>
            <td>{{ comparison[key].paired ? signed(comparison[key].delta_yuan, ' 元') : '—' }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <p>原单照常平仓。影子保留初始止损，按反向 5 分钟 K 线极值外一跳收紧。触发后按买一平多、卖一平空估算，与同笔 S1 实际成交比较，未另扣手续费及滑点。行情中断的样本不计入收益。</p>
  </section>
</template>

<style scoped>
.ak { background: #fff; border: 1px solid #dbe4ef; border-radius: 12px; padding: 18px; margin-bottom: 12px; color: #1e293b; }
p { font-size: 12px; line-height: 1.6; color: #64748b; }
p:last-child { margin-bottom: 0; }
.scroll { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; white-space: nowrap; font-size: 12px; font-variant-numeric: tabular-nums; }
th, td { padding: 9px; text-align: right; border-bottom: 1px solid #e2e8f0; }
th:first-child { text-align: left; }
thead { background: #f8fafc; }
</style>
