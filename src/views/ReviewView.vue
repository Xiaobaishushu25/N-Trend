<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { NButton, NIcon, NTabPane, NTabs } from 'naive-ui'
import { AlertTriangle, Binary, ChartLine, Columns, List, Receipt, Refresh } from '@vicons/tabler'
import ReviewOverview from '../components/review/ReviewOverview.vue'
import ReviewModelsPanel from '../components/review/ReviewModelsPanel.vue'
import ReviewFilterBar from '../components/review/ReviewFilterBar.vue'
import ReviewSignalTable from '../components/review/ReviewSignalTable.vue'
import ReviewTicketFeed from '../components/review/ReviewTicketFeed.vue'
import ReviewInstanceMatrix from '../components/review/ReviewInstanceMatrix.vue'
import { usePublishedReviewStore } from '../stores/publishedReview'
import { useReviewInstancesStore } from '../stores/reviewInstances'
import { onReviewChanged } from '../services/api'
import { isRebuildingAllSignals, runRebuildAllSignals } from '../utils/reviewRebuild'
import { notify } from '../utils/notify'
import type { RecentOutcomeFilters } from '../types'
import { fmtNumber } from '../utils/format'

type TabKey = 'overview' | 'signals' | 'tickets' | 'instances' | 'models'
const TABS: TabKey[] = ['overview', 'signals', 'tickets', 'instances', 'models']

const route = useRoute()
const router = useRouter()
const published = usePublishedReviewStore()
const instances = useReviewInstancesStore()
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

let unlistenReview: (() => void) | null = null
let unlistenTab: (() => void) | null = null
onMounted(async () => {
  tab.value = readTab()
  // 信号清单、交易票据、实例对照由各自组件按需加载，避免打开窗口时重复查询。
  if (tab.value === 'overview') reload()
  if (isTauri()) {
    try {
      unlistenTab = await listen<{ tab?: string }>('review-tab', (event) => {
        const next = event.payload?.tab
        if (next && TABS.includes(next as TabKey)) syncTab(next as TabKey)
      })
    } catch {
      // 非独立窗口或旧客户端没有事件通道时忽略
    }
  }
  try {
    unlistenReview = await onReviewChanged((change) => {
      if (change.status === 'completed') {
        instances.invalidate()
        reload(true)
      }
    })
  } catch {
    // 只读订阅失败不影响手动刷新
  }
})
onBeforeUnmount(() => {
  unlistenTab?.()
  unlistenReview?.()
})
watch(() => route.query.tab, () => { tab.value = readTab() })
</script>

<template>
  <div class="review-shell">
    <header class="review-head">
      <div class="review-title">
        <div class="review-eyebrow">REVIEW CENTER</div>
        <h1>复盘中心</h1>
        <p>基准回放：固定一手、固定 1R 止盈、5 分钟；总览、信号、票据与实例对照共用同一快照口径。</p>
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
        <div class="review-pane review-pane-flush">
          <ReviewFilterBar hide-stage-states />
          <ReviewTicketFeed />
        </div>
      </n-tab-pane>

      <n-tab-pane name="instances">
        <template #tab><span class="review-tab"><n-icon :component="Columns" :size="14" />实例对照</span></template>
        <div class="review-pane">
          <ReviewInstanceMatrix />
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
@media (max-width: 860px) {
  .review-title p { display: none; }
  .review-actions .rv-pill { display: none; }
}
</style>
