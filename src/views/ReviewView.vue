<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { NButton, NIcon, NTabPane, NTabs } from 'naive-ui'
import { AlertTriangle, Binary, ChartLine, Columns, List, Receipt, Refresh } from '@vicons/tabler'
import ReviewOverview from '../components/review/ReviewOverview.vue'
import ReviewModelsPanel from '../components/review/ReviewModelsPanel.vue'
import ReviewFilterBar from '../components/review/ReviewFilterBar.vue'
import ReviewSignalTable from '../components/review/ReviewSignalTable.vue'
import { usePublishedReviewStore } from '../stores/publishedReview'
import { onReviewChanged } from '../services/api'
import { isRebuildingAllSignals, runRebuildAllSignals } from '../utils/reviewRebuild'
import { notify } from '../utils/notify'
import { openTradeReviewWindow } from '../utils/openTradeReviewWindow'
import type { RecentOutcomeFilters } from '../types'
import { fmtNumber } from '../utils/format'

type TabKey = 'overview' | 'signals' | 'tickets' | 'instances' | 'models'
const TABS: TabKey[] = ['overview', 'signals', 'tickets', 'instances', 'models']

const route = useRoute()
const router = useRouter()
const published = usePublishedReviewStore()
const tab = ref<TabKey>('overview')

function readTab(): TabKey {
  const value = typeof route.query.tab === 'string' ? route.query.tab : ''
  return TABS.includes(value as TabKey) ? (value as TabKey) : 'overview'
}

function syncTab(value: TabKey) {
  tab.value = value
  const query = { ...route.query }
  if (value === 'overview') delete query.tab
  else query.tab = value
  void router.replace({ query })
}

function onTabUpdate(value: string | number) {
  syncTab(value as TabKey)
}

function reload(force = false) {
  void published.loadReviewPage(!force && !!published.currentSnapshotId)
}

async function rebuild() {
  const success = await runRebuildAllSignals()
  if (success) {
    notify.success('已提交重建，完成后会自动刷新复盘中心')
    reload(true)
  }
}

function onDrill(patch: Partial<RecentOutcomeFilters>) {
  published.updateBrowserFilterDraft(patch)
  syncTab('signals')
}

function goInstances() {
  syncTab('instances')
}

let unlistenReview: (() => void) | null = null
onMounted(async () => {
  tab.value = readTab()
  if (tab.value !== 'signals') reload()
  try {
    unlistenReview = await onReviewChanged((change) => {
      if (change.status === 'completed') reload(true)
    })
  } catch {
    // 只读订阅失败不影响手动刷新
  }
})
onBeforeUnmount(() => unlistenReview?.())
watch(() => route.query.tab, () => { tab.value = readTab() })
</script>

<template>
  <div class="review-shell">
    <header class="review-head">
      <div class="review-title">
        <div class="review-eyebrow">REVIEW CENTER</div>
        <h1>复盘中心</h1>
        <p>固定一手、5 分钟回放；总览、信号清单与实例对照共用同一快照口径。</p>
      </div>
      <div class="review-actions">
        <span class="rv-pill rv-num">
          {{ published.result ? `快照 r${published.result.revision} · ${fmtNumber(published.browserTotal, 0)} 条` : '尚未加载快照' }}
        </span>
        <n-button size="small" quaternary :loading="published.browserLoading" @click="reload()">
          <template #icon><n-icon :component="Refresh" /></template>
          刷新
        </n-button>
        <n-button size="small" type="warning" secondary :loading="isRebuildingAllSignals" @click="rebuild">
          <template #icon><n-icon :component="AlertTriangle" /></template>
          重建全部信号
        </n-button>
      </div>
    </header>

    <n-tabs
      :value="tab"
      type="line"
      class="review-tabs"
      display-directive="if"
      @update:value="onTabUpdate"
    >
      <n-tab-pane name="overview">
        <template #tab><span class="review-tab"><n-icon :component="ChartLine" :size="14" />总览</span></template>
        <div class="review-pane">
          <ReviewOverview @drill="onDrill" />
        </div>
      </n-tab-pane>

      <n-tab-pane name="signals">
        <template #tab><span class="review-tab"><n-icon :component="List" :size="14" />信号清单</span></template>
        <div class="review-pane review-pane-flush">
          <ReviewFilterBar />
          <ReviewSignalTable />
        </div>
      </n-tab-pane>

      <n-tab-pane name="tickets">
        <template #tab><span class="review-tab"><n-icon :component="Receipt" :size="14" />交易票据</span></template>
        <div class="review-pane">
          <section class="rv-card placeholder-card">
            <div class="placeholder-icon"><n-icon :component="Receipt" :size="22" /></div>
            <h2>交易票据正在合并</h2>
            <p>原「量化复盘工作台」的票据卡片将在 Step 7 迁入本页签，统一使用固定一手复盘口径；旧工作台仍可继续使用。</p>
            <div class="placeholder-actions">
              <n-button size="small" type="primary" secondary @click="openTradeReviewWindow()">打开旧工作台</n-button>
              <n-button size="small" quaternary @click="syncTab('signals')">先看信号清单</n-button>
            </div>
          </section>
        </div>
      </n-tab-pane>

      <n-tab-pane name="instances">
        <template #tab><span class="review-tab"><n-icon :component="Columns" :size="14" />实例对照</span></template>
        <div class="review-pane">
          <section class="rv-card placeholder-card">
            <div class="placeholder-icon"><n-icon :component="Columns" :size="22" /></div>
            <h2>实例对照即将接入</h2>
            <p>后端已提供信号 × 策略实例的只读轨迹；Step 8 会在本页签接入逐实例聚合卡与开仓/未开仓矩阵。</p>
            <div class="placeholder-actions">
              <n-button size="small" type="primary" secondary @click="syncTab('signals')">查看信号清单</n-button>
            </div>
          </section>
        </div>
      </n-tab-pane>

      <n-tab-pane name="models">
        <template #tab><span class="review-tab"><n-icon :component="Binary" :size="14" />模型诊断</span></template>
        <div class="review-pane">
          <ReviewModelsPanel />
        </div>
      </n-tab-pane>
    </n-tabs>
  </div>
</template>

<style scoped>
.review-head {
  flex: none;
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  padding: 14px 20px 12px;
  background: #fff;
  border-bottom: 1px solid var(--rv-border);
}
.review-title {
  min-width: 0;
}
.review-eyebrow {
  font-size: 9px;
  letter-spacing: 2.1px;
  color: #8699b6;
  font-weight: 600;
}
.review-title h1 {
  margin: 3px 0 4px;
  font-size: 21px;
  line-height: 1.2;
  font-weight: 650;
  color: #273d5c;
  letter-spacing: 0.3px;
}
.review-title p {
  margin: 0;
  font-size: 11px;
  color: var(--rv-text-3);
}
.review-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
  padding-top: 2px;
}
.review-tabs {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}
.review-tabs :deep(.n-tabs-nav) {
  flex: none;
  padding: 0 20px;
  background: #fff;
  border-bottom: 1px solid var(--rv-border);
}
.review-tabs :deep(.n-tabs-tab) {
  font-size: 12px;
  padding: 9px 0;
}
.review-tabs :deep(.n-tabs-pane-wrapper) {
  flex: 1;
  min-height: 0;
}
.review-tabs :deep(.n-tab-pane) {
  height: 100%;
}
.review-tab {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.review-pane {
  height: 100%;
  overflow: auto;
  padding: 14px 20px 20px;
}
.review-pane-flush {
  display: flex;
  flex-direction: column;
  overflow: auto;
  padding: 12px 20px 16px;
}
.placeholder-card {
  max-width: 560px;
  margin: 48px auto;
  padding: 26px 28px;
  text-align: center;
}
.placeholder-icon {
  width: 44px;
  height: 44px;
  margin: 0 auto 12px;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 12px;
  background: var(--rv-primary-weak);
  color: var(--rv-primary);
}
.placeholder-card h2 {
  margin: 0 0 8px;
  font-size: 15px;
  font-weight: 600;
  color: var(--rv-text);
}
.placeholder-card p {
  margin: 0;
  font-size: 12px;
  line-height: 1.7;
  color: var(--rv-text-2);
}
.placeholder-actions {
  margin-top: 16px;
  display: flex;
  justify-content: center;
  gap: 8px;
}
@media (max-width: 860px) {
  .review-title p { display: none; }
  .review-actions .rv-pill { display: none; }
}
</style>
