<script setup lang="ts">
import { computed, h, onMounted, ref } from 'vue'
import {
  NButton,
  NCard,
  NDataTable,
  NEmpty,
  NIcon,
  NSelect,
  NSpace,
  NTag,
  NText,
  type DataTableColumns,
} from 'naive-ui'
import { ChevronDown, ChevronUp, Refresh } from '@vicons/tabler'
import { useReviewModelsStore } from '../../stores/reviewModels'
import type { V2PredictionRow } from '../../types'
import { fmtNumber } from '../../utils/format'

const models = useReviewModelsStore()
const showReport = ref(false)

const modelOptions = computed(() =>
  models.models.map((model) => ({
    label: `${model.model_id}${model.name ? ` · ${model.name}` : ''}`,
    value: model.model_id,
  })),
)

const reportText = computed(() => {
  const summary = models.report?.summary ?? null
  if (!summary) return ''
  try {
    return JSON.stringify(summary, null, 2).slice(0, 6000)
  } catch {
    return ''
  }
})

const columns: DataTableColumns<V2PredictionRow> = [
  { title: '事件', key: 'event_id', width: 84 },
  {
    title: '模型',
    key: 'model_id',
    minWidth: 180,
    ellipsis: { tooltip: true },
  },
  {
    title: 'P(win)',
    key: 'p_win',
    width: 84,
    align: 'right',
    render: (row) =>
      h(
        'span',
        { class: `rv-num ${row.p_win == null ? 'rv-weak' : row.p_win >= 0.5 ? 'rv-up' : 'rv-down'}` },
        row.p_win == null ? '—' : row.p_win.toFixed(3),
      ),
  },
  {
    title: 'logit',
    key: 'logit',
    width: 80,
    align: 'right',
    render: (row) => h('span', { class: 'rv-num' }, fmtNumber(row.logit, 2)),
  },
  {
    title: '预测时间',
    key: 'predicted_at',
    width: 150,
    render: (row) => h('span', { class: 'rv-num rv-muted' }, row.predicted_at),
  },
]

onMounted(() => {
  void models.load()
})
</script>

<template>
  <div class="models-panel">
    <div class="models-head">
      <div>
        <div class="models-title">概率模型诊断</div>
        <div class="models-sub">
          仅使用预警确认时已知特征；候选模型未通过前瞻验证时，不参与日常交易决策。
        </div>
      </div>
      <n-button size="small" quaternary :loading="models.refreshing" @click="models.refresh()">
        <template #icon><n-icon :component="Refresh" /></template>
        刷新模型
      </n-button>
    </div>

    <n-card size="small" class="model-card">
      <n-space align="center" :size="8" wrap>
        <n-text depth="3" style="font-size: 12px">模型</n-text>
        <n-select
          v-model:value="models.selectedModel"
          :options="modelOptions"
          placeholder="选择模型查看预测"
          clearable
          size="small"
          style="width: 300px"
          @update:value="(value: string) => models.loadPredictions(value || '')"
        />
        <n-button
          size="small"
          type="primary"
          secondary
          :loading="models.loading"
          :disabled="!models.selectedModel"
          @click="models.loadPredictions()"
        >
          加载预测
        </n-button>
        <n-tag v-if="models.models.length" type="info" size="small">
          {{ models.models.length }} 个模型
        </n-tag>
        <n-tag v-else type="warning" size="small">暂无经验证概率</n-tag>
        <n-text v-if="models.error" type="error" style="font-size: 12px">{{ models.error }}</n-text>
      </n-space>
    </n-card>

    <n-card size="small" class="model-card">
      <template #header>
        <div class="card-head">
          <div>
            <span class="card-title">最新预测</span>
            <span class="card-sub">按事件查看各模型的净盈利概率；仅作诊断，不改变复盘统计口径。</span>
          </div>
          <n-tag v-if="models.predictions.length" size="small" :bordered="false">
            {{ models.predictions.length }} 条
          </n-tag>
        </div>
      </template>
      <n-data-table
        :columns="columns"
        :data="models.predictions"
        :loading="models.loading"
        :pagination="{ pageSize: 8 }"
        :bordered="false"
        size="small"
        max-height="360"
      >
        <template #empty>
          <n-empty
            :description="
              models.models.length
                ? '当前模型暂无预测记录；候选模型可能仍在影子观察'
                : '暂无经验证的概率模型'
            "
          />
        </template>
      </n-data-table>
    </n-card>

    <n-card v-if="models.report" size="small" class="model-card">
      <template #header>
        <div class="card-head">
          <div>
            <span class="card-title">数据集报告</span>
            <span class="card-sub">训练窗口、验证指标与候选状态</span>
          </div>
          <n-button size="tiny" quaternary @click="showReport = !showReport">
            <template #icon><n-icon :component="showReport ? ChevronUp : ChevronDown" /></template>
            {{ showReport ? '收起' : '展开' }}
          </n-button>
        </div>
      </template>
      <pre v-if="showReport" class="report">{{ reportText || '报告为空' }}</pre>
      <n-text v-else depth="3" class="report-hint">
        报告包含 {{ Object.keys(models.report.summary ?? {}).length }} 个字段，展开查看原始内容。
      </n-text>
    </n-card>

    <div class="models-foot">
      <span>历史重建与实时预测分别记录；模型结果不参与总览的信号胜率、净 R 与权益曲线。</span>
    </div>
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
.model-card {
  border-radius: var(--rv-radius);
}
.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.card-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--rv-text);
}
.card-sub {
  margin-left: 8px;
  font-size: 11px;
  color: var(--rv-text-3);
  font-weight: 400;
}
.report {
  margin: 0;
  max-height: 260px;
  overflow: auto;
  padding: 10px;
  border-radius: 6px;
  background: #f8f9fb;
  color: var(--rv-text-2);
  font-size: 11px;
  line-height: 1.6;
  white-space: pre-wrap;
  scrollbar-width: thin;
}
.report-hint {
  font-size: 11px;
}
.models-foot {
  font-size: 10px;
  color: var(--rv-text-3);
  padding: 0 2px;
}
:deep(.n-data-table) {
  --n-th-color: #f8fafd;
  --n-th-text-color: #667085;
  --n-td-text-color: #1f2329;
  --n-border-color: #eef1f6;
  font-size: 12px;
}
</style>
