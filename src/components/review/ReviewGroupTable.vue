<script setup lang="ts">
import { computed, h } from 'vue'
import { NDataTable, type DataTableColumns } from 'naive-ui'
import type { ReviewGroup } from '../../types/review'
import { fmtPct, fmtR, fmtNumber, pnlTone } from '../../utils/format'

const props = defineProps<{
  rows: ReviewGroup[]
  total: number
  loading?: boolean
  clickable?: boolean
  label?: (row: ReviewGroup) => string
}>()
const emit = defineEmits<{ (event: 'drill', group: ReviewGroup): void }>()

const toneClass = (value: number | null | undefined) => `rv-${pnlTone(value)}`

const columns = computed<DataTableColumns<ReviewGroup>>(() => [
  {
    title: '分组',
    key: 'key',
    minWidth: 110,
    ellipsis: { tooltip: true },
    render: (row) => h('span', { class: 'group-key' }, props.label ? props.label(row) : row.key.join(' / ')),
  },
  {
    title: '样本',
    key: 'count',
    width: 72,
    align: 'right',
    render: (row) => h('span', { class: 'rv-num' }, fmtNumber(row.statistics.count, 0)),
  },
  {
    title: '已结算',
    key: 'settled',
    width: 78,
    align: 'right',
    render: (row) => h('span', { class: 'rv-num rv-muted' }, fmtNumber(row.statistics.counts?.settled ?? 0, 0)),
  },
  {
    title: '胜率',
    key: 'win_rate',
    width: 80,
    align: 'right',
    render: (row) => {
      const value = row.statistics.metrics?.win_rate_net_r?.value
      return h('span', { class: `rv-num ${value == null ? 'rv-weak' : value >= 0.5 ? 'rv-up' : 'rv-down'}` }, fmtPct(value))
    },
  },
  {
    title: '平均净R',
    key: 'avg_r',
    width: 92,
    align: 'right',
    render: (row) => {
      const value = row.statistics.metrics?.avg_net_r?.value
      return h('span', { class: `rv-num ${toneClass(value)}` }, fmtR(value))
    },
  },
  {
    title: '累计净R',
    key: 'total_r',
    width: 92,
    align: 'right',
    render: (row) => {
      const value = row.statistics.metrics?.total_net_r?.value
      return h('span', { class: `rv-num ${toneClass(value)}` }, fmtR(value))
    },
  },
  {
    title: '盈亏比',
    key: 'payoff',
    width: 78,
    align: 'right',
    render: (row) => {
      const value = row.statistics.metrics?.payoff_net_r?.value
      return h('span', { class: 'rv-num rv-muted' }, value == null ? '—' : fmtNumber(value, 2))
    },
  },
  {
    title: '最大回撤',
    key: 'drawdown',
    width: 88,
    align: 'right',
    render: (row) => {
      const value = row.statistics.metrics?.max_drawdown_net_r?.value
      return h('span', { class: 'rv-num rv-down' }, value == null ? '—' : `-${fmtNumber(value, 2)}R`)
    },
  },
  {
    title: '占比',
    key: 'share',
    width: 70,
    align: 'right',
    render: (row) =>
      h('span', { class: 'rv-num rv-weak' }, props.total ? fmtPct(row.statistics.count / props.total) : '—'),
  },
])

function rowProps(row: ReviewGroup) {
  if (props.clickable === false) return { class: 'group-row' }
  return {
    class: 'group-row',
    style: 'cursor:pointer',
    title: '点击查看该分组信号',
    onClick: () => emit('drill', row),
  }
}
</script>

<template>
  <div class="group-table" :class="{ 'rv-loading': loading }">
    <n-data-table
      v-if="rows.length"
      :columns="columns"
      :data="rows"
      :row-props="rowProps"
      :bordered="false"
      :single-line="false"
      size="small"
      :max-height="286"
    />
    <div v-else class="rv-empty">{{ loading ? '正在加载分组统计…' : '当前筛选下暂无可分组信号' }}</div>
  </div>
</template>

<style scoped>
.group-table {
  min-width: 0;
}
:deep(.n-data-table) {
  --n-th-color: #f8fafd;
  --n-th-text-color: #667085;
  --n-td-text-color: #1f2329;
  --n-border-color: #eef1f6;
  font-size: 12px;
}
:deep(.n-data-table-th) {
  font-size: 11px;
  font-weight: 500;
}
:deep(.n-data-table-td) {
  height: 32px;
}
:deep(.group-row:hover td) {
  background: #f5f9ff !important;
}
:deep(.group-key) {
  font-weight: 500;
}
</style>
