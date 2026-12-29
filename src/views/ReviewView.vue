<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { NButton, NIcon, NSelect } from 'naive-ui'
import { AlertTriangle, Binary, ChartLine, List, Refresh } from '@vicons/tabler'
import TitleBar from '../components/TitleBar.vue'
import StrategyReview from '../components/review/StrategyReview.vue'
import ReviewOverview from '../components/review/ReviewOverview.vue'
import ReviewModelsPanel from '../components/review/ReviewModelsPanel.vue'
import ReviewFilterBar from '../components/review/ReviewFilterBar.vue'
import ReviewSignalTable from '../components/review/ReviewSignalTable.vue'
import { usePublishedReviewStore } from '../stores/publishedReview'
import { useReviewInstancesStore } from '../stores/reviewInstances'
import { onReviewChanged } from '../services/api'
import { isRebuildingAllSignals, runRebuildAllSignals } from '../utils/reviewRebuild'
import { notify } from '../utils/notify'
import type { RecentOutcomeFilters } from '../types'
import { fmtNumber } from '../utils/format'

type TabKey = 'strategy' | 'overview' | 'signals' | 'models'
const TABS: TabKey[] = ['strategy', 'overview', 'signals', 'models']
const TAB_ITEMS: { key: TabKey; label: string; icon: typeof ChartLine }[] = [
  { key: 'strategy', label: '策略复盘', icon: ChartLine },
  { key: 'overview', label: 'N 字形总览', icon: ChartLine },
  { key: 'signals', label: 'N 字形票据', icon: List },
  { key: 'models', label: 'N 字形诊断', icon: Binary },
]
const LOT_OPTIONS = [1, 2, 5, 10].map((v) => ({ label: `${v} 手`, value: v }))

const route = useRoute()
const router = useRouter()
const published = usePublishedReviewStore()
const instances = useReviewInstancesStore()
const tab = ref<TabKey>(readTab())

function readTab(): TabKey {
  const value = typeof route.query.tab === 'string' ? route.query.tab : ''
  if (value === 'tickets' || value === 'instances') return 'signals'
  return TABS.includes(value as TabKey) ? (value as TabKey) : 'strategy'
}

function syncTab(value: TabKey | string) {
  const next: TabKey =
    value === 'tickets' || value === 'instances'
      ? 'signals'
      : TABS.includes(value as TabKey)
        ? (value as TabKey)
        : 'overview'
  tab.value = next
  const query = { ...route.query }
  if (next === 'strategy') delete query.tab
  else query.tab = next
  void router.replace({ query })
}

function reload(force = false) {
  if (tab.value === 'strategy') return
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
  void published.loadReviewPage()
}

const showFilterBar = computed(() => tab.value === 'signals' || tab.value === 'overview')
const coverage = computed(() => published.metadata?.coverage ?? {})
const activeJob = computed(() => published.metadata?.jobs?.find((j) => j.status === 'running' || j.status === 'queued') ?? null)

let unlistenReview: (() => void) | null = null
let unlistenTab: (() => void) | null = null
onMounted(async () => {
  tab.value = readTab()
  if (route.query.tab === 'tickets') {
    published.updateBrowserFilterDraft({ states: ['closed', 'open'] })
  }
  reload()
  if (isTauri()) {
    try {
      unlistenTab = await listen<{ tab?: string }>('review-tab', (event) => {
        const next = event.payload?.tab
        if (next === 'tickets') {
          published.updateBrowserFilterDraft({ states: ['closed', 'open'] })
          syncTab('signals')
          void published.loadReviewPage()
        } else if (next === 'instances') {
          syncTab('signals')
        } else if (next && TABS.includes(next as TabKey)) {
          syncTab(next)
        }
      })
    } catch {
      // 非独立窗口或旧客户端没有事件通道时忽略
    }
  }
  try {
    unlistenReview = await onReviewChanged((change) => {
      if (change.status === 'completed') {
        if (tab.value !== 'strategy') {
          instances.invalidate()
          reload(true)
        }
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
watch(tab, (next, prev) => {
  if (prev === 'strategy' && next !== 'strategy') reload(true)
})
watch(() => route.query.tab, () => { tab.value = readTab() })
</script>

<template>
  <div class="review-shell">
    <!-- 1. 量化终端风格无边框顶栏 -->
    <!-- 窗口最小化/最大化/关闭按钮由 AppLayout 的标题栏统一提供，这里不再重复渲染 -->
    <TitleBar :height="38" :show-window-controls="false">
      <template #left>
        <div class="rv-topbar-left">
          <span class="rv-brand">复盘统计终端</span>
          <span class="rv-mode-tag">基准回放 · 1手 · 1R止盈 · 5m</span>
          <span
            v-if="tab !== 'strategy'" class="rv-snap-pill font-num"
            :class="{ 'is-ready': !!published.result }"
            :title="published.result ? `快照修订号 r${published.result.revision}；当前筛选命中 ${fmtNumber(published.browserTotal, 0)} 条，已发布 ${fmtNumber(coverage.published_signals ?? 0, 0)} 条 / 源信号 ${fmtNumber(coverage.source_signals ?? 0, 0)} 条` : '尚未加载复盘快照'"
          >
            <span class="rv-snap-dot" />
            <template v-if="activeJob">
              重建中 {{ activeJob.completed_symbols }}/{{ activeJob.total_symbols }}
            </template>
            <template v-else-if="published.result">
              快照 r{{ published.result.revision }} · 命中 {{ fmtNumber(published.browserTotal, 0) }} 条
            </template>
            <template v-else>尚未加载快照</template>
          </span>
        </div>
      </template>

      <template #right>
        <div v-if="tab !== 'strategy'" class="rv-topbar-actions" data-titlebar-ignore>
          <div class="rv-lot-wrap" title="复盘基准为固定1手，此处仅按手数线性估算金额">
            <span class="rv-lot-label">手数</span>
            <n-select
              v-model:value="published.displayLots"
              size="tiny"
              :options="LOT_OPTIONS"
              style="width: 70px"
            />
          </div>
          <n-button size="tiny" secondary :loading="published.browserLoading" @click="reload()">
            <template #icon><n-icon :component="Refresh" /></template>
            刷新
          </n-button>
          <n-button size="tiny" type="warning" secondary :loading="isRebuildingAllSignals" @click="rebuild">
            <template #icon><n-icon :component="AlertTriangle" /></template>
            全量重建
          </n-button>
        </div>
      </template>
    </TitleBar>

    <!-- 2. 终端页签导航栏 -->
    <nav class="rv-nav">
      <div class="rv-nav-tabs">
        <button
          v-for="item in TAB_ITEMS"
          :key="item.key"
          type="button"
          class="rv-nav-tab"
          :class="{ 'is-active': tab === item.key }"
          @click="syncTab(item.key)"
        >
          <n-icon :component="item.icon" :size="14" />
          <span>{{ item.label }}</span>
        </button>
      </div>
      <div v-if="tab !== 'strategy'" class="rv-nav-meta font-num">
        <span>成本 {{ published.metadata?.cost_version || '—' }}</span>
        <span class="rv-nav-sep">·</span>
        <span>{{ published.metadata?.timezone || 'Asia/Shanghai' }}</span>
      </div>
    </nav>

    <!-- 3. 全局统一筛选条（总览 / 信号与票据 / 实例对照 共享同一口径） -->
    <div v-if="showFilterBar" class="rv-filter-host">
      <ReviewFilterBar />
    </div>

    <!-- 4. 主工作区 -->
    <main class="rv-workspace">
      <StrategyReview v-if="tab === 'strategy'" class="rv-pane" />
      <div v-else-if="tab === 'overview'" class="rv-pane">
        <ReviewOverview @drill="onDrill" />
      </div>
      <div v-else-if="tab === 'signals'" class="rv-pane rv-pane-flush">
        <ReviewSignalTable />
      </div>
      <div v-else class="rv-pane">
        <ReviewModelsPanel />
      </div>
    </main>
  </div>
</template>

<style scoped>
.rv-topbar-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.rv-brand {
  font-size: 13px;
  font-weight: 700;
  color: #0f172a;
  letter-spacing: 0.2px;
  white-space: nowrap;
}
.rv-mode-tag {
  font-size: 11px;
  font-weight: 600;
  color: #475569;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  padding: 1px 7px;
  border-radius: 4px;
  white-space: nowrap;
}
.rv-snap-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  font-weight: 500;
  color: #64748b;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  padding: 1px 8px;
  border-radius: 4px;
  white-space: nowrap;
}
.rv-snap-pill.is-ready {
  color: #1e293b;
  background: #ffffff;
}
.rv-snap-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #94a3b8;
}
.rv-snap-pill.is-ready .rv-snap-dot {
  background: #16a34a;
}
.rv-topbar-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.rv-lot-wrap {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.rv-lot-label {
  font-size: 11px;
  color: #64748b;
}

.rv-nav {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 0 14px;
  height: 34px;
  background: #ffffff;
  border-bottom: 1px solid #e2e8f0;
}
.rv-nav-tabs {
  display: flex;
  align-items: stretch;
  gap: 2px;
  height: 100%;
}
.rv-nav-tab {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 0 12px;
  border: none;
  background: transparent;
  color: #64748b;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: color 0.15s ease, background 0.15s ease;
}
.rv-nav-tab:hover {
  color: #0f172a;
  background: #f8fafc;
}
.rv-nav-tab.is-active {
  color: #1d4ed8;
  font-weight: 600;
}
.rv-nav-tab.is-active::after {
  content: '';
  position: absolute;
  left: 8px;
  right: 8px;
  bottom: 0;
  height: 2px;
  background: #1d4ed8;
  border-radius: 2px 2px 0 0;
}
.rv-nav-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 11px;
  color: #64748b;
}
.rv-nav-sep {
  color: #cbd5e1;
}

.rv-filter-host {
  flex: none;
  padding: 8px 14px 0;
  background: #f8fafc;
}

.rv-workspace {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}
.rv-pane {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 10px 14px 14px;
}
.rv-pane-flush {
  display: flex;
  flex-direction: column;
  overflow: hidden;
  padding: 8px 14px 10px;
}

@media (max-width: 900px) {
  .rv-mode-tag,
  .rv-nav-meta {
    display: none;
  }
}
</style>
