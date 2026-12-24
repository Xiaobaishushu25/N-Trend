<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import {
  NAlert,
  NButton,
  NCheckbox,
  NDropdown,
  NInput,
  NProgress,
  NRadioButton,
  NRadioGroup,
  NSpin,
  NTag,
  useDialog,
  useMessage,
  type DropdownOption,
} from 'naive-ui'
import BlindKLineChart from './BlindKLineChart.vue'
import BlindReviewStatsDrawer from './BlindReviewStatsDrawer.vue'
import { useBlindReviewStore } from './useBlindReviewStore'
import { RATING_META, RATING_ORDER, type ContextWindow, type DatasetScope, type Rating } from './types'

const store = useBlindReviewStore()
const dialog = useDialog()
const message = useMessage()

const showStats = ref(false)
const statsSnapshot = ref<ReturnType<typeof store.computeStats> | null>(null)
const noteInput = ref('')
const fileInputRef = ref<HTMLInputElement | null>(null)

const current = computed(() => store.currentSignal.value)
const decision = computed(() => store.currentDecision.value)
const idxDisplay = computed(() => (store.totalCount.value > 0 ? store.state.value.cursor + 1 : 0))

const directionLabel = computed(() => (current.value?.direction === 'up' ? '做多' : '做空'))
const levelLabel = computed(() => {
  const lv = current.value?.level
  if (lv === 'fine') return '小级别'
  if (lv === 'large') return '大级别'
  return '—'
})
const warningKindLabel = computed(() => {
  const wk = current.value?.warning_kind
  if (wk === 'strong') return '强势突破'
  if (wk === 'cumulative') return '累计推进'
  if (wk === 'wick') return '影线预警'
  return '—'
})

const scopeOptions = computed(() => {
  const c = store.dataset.value?.counts
  return [
    { label: `正常成交 (${c?.clean ?? 0})`, value: 'clean' as DatasetScope },
    { label: `全部含异常 (${c?.exported ?? 0})`, value: 'all' as DatasetScope },
  ]
})

const ctxOptions: { label: string; value: ContextWindow }[] = [
  { label: '80根', value: 80 },
  { label: '120根', value: 120 },
  { label: '180根', value: 180 },
  { label: '全部', value: 0 },
]

const backupMenuOptions: DropdownOption[] = [
  { label: '导出进度 JSON 备份', key: 'export' },
  { label: '导入进度 JSON 备份', key: 'import' },
  { type: 'divider', key: 'd1' },
  { label: '重新洗牌（保留已评记录）', key: 'reshuffle-keep' },
  { label: '清空全部进度并重新洗牌', key: 'reshuffle-reset' },
]

watch(
  () => [current.value?.id, decision.value?.note],
  () => {
    noteInput.value = decision.value?.note ?? ''
  },
  { immediate: true },
)

function openStats() {
  statsSnapshot.value = store.computeStats()
  showStats.value = true
}

function handleRate(r: Rating) {
  const sig = current.value
  if (!sig) return
  const hadNext = store.state.value.cursor < store.totalCount.value - 1
  const pendingNote = noteInput.value.trim()
  store.rateCurrent(r)
  if (pendingNote) {
    const saved = store.state.value.ratings[sig.id]
    if (saved) {
      store.state.value.ratings[sig.id] = { ...saved, note: pendingNote }
      store.persistNow()
    }
  }
  if (store.state.value.autoAdvance && !hadNext) {
    message.success('已到达当前队列最后一条！可点击「统计结果」查看胜率')
  }
}

function onNoteBlur() {
  if (decision.value) {
    store.setCurrentNote(noteInput.value)
  }
}

function jumpUnreviewed() {
  const found = store.jumpToNextUnreviewed(true)
  if (!found) message.success('当前范围内所有信号已全部复盘完成！')
}

function downloadBackup() {
  const content = store.exportProgressJson()
  const blob = new Blob([content], { type: 'application/json;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-')
  a.href = url
  a.download = `ntrend-signal-blind-review-${stamp}.json`
  a.click()
  URL.revokeObjectURL(url)
  message.success('已导出复盘进度备份 JSON')
}

function handleImportFile(e: Event) {
  const input = e.target as HTMLInputElement
  const file = input.files?.[0]
  if (!file) return
  const reader = new FileReader()
  reader.onload = () => {
    const res = store.importProgressJson(String(reader.result ?? ''))
    if (res.ok) message.success(res.message)
    else message.error(res.message)
  }
  reader.readAsText(file, 'utf-8')
  input.value = ''
}

function onBackupSelect(key: string) {
  if (key === 'export') {
    downloadBackup()
  } else if (key === 'import') {
    fileInputRef.value?.click()
  } else if (key === 'reshuffle-keep') {
    dialog.warning({
      title: '重新洗牌顺序？',
      content: '将生成新的随机顺序并回到第 1 条，但你已打分的所有记录会完整保留。',
      positiveText: '确认洗牌',
      negativeText: '取消',
      onPositiveClick: () => {
        store.reshuffle(true)
        message.success('已重新洗牌并保留已评记录')
      },
    })
  } else if (key === 'reshuffle-reset') {
    dialog.error({
      title: '清空全部进度并重新洗牌？',
      content: '此操作会删除本地所有已标记的重仓/中仓/轻仓/不做记录，建议先导出备份。',
      positiveText: '确认清空',
      negativeText: '取消',
      onPositiveClick: () => {
        store.reshuffle(false)
        message.success('已清空并重新洗牌')
      },
    })
  }
}

function onKeydown(e: KeyboardEvent) {
  if (showStats.value) return
  const target = e.target as HTMLElement | null
  if (target && ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName)) return
  if (e.ctrlKey || e.metaKey || e.altKey) return

  if (e.key === '1') {
    e.preventDefault()
    handleRate('heavy')
  } else if (e.key === '2') {
    e.preventDefault()
    handleRate('medium')
  } else if (e.key === '3') {
    e.preventDefault()
    handleRate('light')
  } else if (e.key === '4') {
    e.preventDefault()
    handleRate('skip')
  } else if (e.key === 'ArrowLeft') {
    e.preventDefault()
    store.prev()
  } else if (e.key === 'ArrowRight') {
    e.preventDefault()
    store.next()
  } else if (e.key === ' ') {
    e.preventDefault()
    jumpUnreviewed()
  } else if (e.key.toLowerCase() === 'm') {
    store.state.value.blindMeta = !store.state.value.blindMeta
  } else if (e.key.toLowerCase() === 'p') {
    store.state.value.showPattern = !store.state.value.showPattern
  } else if (e.key.toLowerCase() === 'l') {
    store.state.value.showPriceLines = !store.state.value.showPriceLines
  }
}

onMounted(() => {
  void store.init()
  window.addEventListener('keydown', onKeydown)
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown)
  store.persistNow()
})
</script>

<template>
  <div class="sbr-page">
    <input ref="fileInputRef" type="file" accept=".json,application/json" hidden @change="handleImportFile" />

    <!-- 顶部工具栏 -->
    <div class="sbr-toolbar">
      <div class="tb-group">
        <n-radio-group :value="store.state.value.scope" size="small" @update:value="store.setScope">
          <n-radio-button v-for="opt in scopeOptions" :key="opt.value" :value="opt.value">
            {{ opt.label }}
          </n-radio-button>
        </n-radio-group>

        <div class="progress-wrap" :title="`洗牌种子: ${store.state.value.shuffleSeed}`">
          <span class="progress-text">已评 <b>{{ store.reviewedCount.value }}</b> / {{ store.totalCount.value }}</span>
          <n-progress
            type="line"
            :percentage="Number(store.progressPct.value.toFixed(1))"
            :height="8"
            :show-indicator="false"
            style="width: 110px"
          />
          <span class="progress-pct">{{ store.progressPct.value.toFixed(1) }}%</span>
        </div>
      </div>

      <div class="tb-group">
        <n-radio-group :value="store.state.value.contextBars" size="small" @update:value="store.setContextBars">
          <n-radio-button v-for="opt in ctxOptions" :key="opt.value" :value="opt.value">
            {{ opt.label }}
          </n-radio-button>
        </n-radio-group>

        <n-button
          size="small"
          :type="store.state.value.blindMeta ? 'warning' : 'default'"
          :secondary="store.state.value.blindMeta"
          @click="store.state.value.blindMeta = !store.state.value.blindMeta"
          title="快捷键 M"
        >
          {{ store.state.value.blindMeta ? '盲测隐藏中' : '显示品种/日期' }}
        </n-button>
        <n-button
          size="small"
          :type="store.state.value.showPattern ? 'primary' : 'default'"
          :secondary="store.state.value.showPattern"
          @click="store.state.value.showPattern = !store.state.value.showPattern"
          title="快捷键 P"
        >
          N字结构
        </n-button>
        <n-button
          size="small"
          :type="store.state.value.showPriceLines ? 'primary' : 'default'"
          :secondary="store.state.value.showPriceLines"
          @click="store.state.value.showPriceLines = !store.state.value.showPriceLines"
          title="快捷键 L"
        >
          价位线
        </n-button>
        <n-button
          size="small"
          :type="store.state.value.showMa20 ? 'primary' : 'default'"
          :secondary="store.state.value.showMa20"
          @click="store.state.value.showMa20 = !store.state.value.showMa20"
        >
          MA20
        </n-button>

        <n-button size="small" @click="jumpUnreviewed" title="快捷键 Space">跳至未评</n-button>
        <n-dropdown trigger="click" :options="backupMenuOptions" @select="onBackupSelect">
          <n-button size="small">进度/洗牌</n-button>
        </n-dropdown>
        <n-button size="small" type="primary" @click="openStats">统计结果</n-button>
      </div>
    </div>

    <!-- 主内容 -->
    <div v-if="store.error.value" class="sbr-center">
      <n-alert type="error" title="数据加载失败">{{ store.error.value }}</n-alert>
    </div>

    <div v-else-if="store.loading.value" class="sbr-center">
      <n-spin size="large" description="正在加载原策略实盘信号与 15m K 线..." />
    </div>

    <template v-else-if="current">
      <!-- 信号事前特征条（绝不包含任何事后盈亏/出场字段） -->
      <div class="sbr-meta-bar">
        <n-tag size="small" :bordered="false" :type="current.direction === 'up' ? 'error' : 'success'" strong>
          {{ directionLabel }}
        </n-tag>
        <span class="meta-item">
          <b>{{ store.state.value.blindMeta ? '盲测品种 #隐藏' : `${current.symbol} ${current.symbol_name}` }}</b>
        </span>
        <span class="meta-item">
          {{ store.state.value.blindMeta ? '预警时间已隐藏' : `预警 ${current.warning_ts.slice(0, 16)}` }}
        </span>
        <span class="meta-sep" />
        <span class="meta-item">级别：<b>{{ levelLabel }}</b></span>
        <span class="meta-item">预警：<b>{{ warningKindLabel }}</b></span>
        <span v-if="current.grade" class="meta-item">原评级：<b>{{ current.grade }}</b></span>
        <span v-if="current.retracement != null" class="meta-item">
          回撤：<b>{{ (current.retracement * 100).toFixed(1) }}%</b>
        </span>
        <span v-if="current.a_bars != null && current.b_bars != null" class="meta-item">
          A/B 柱数：<b>{{ current.a_bars }} / {{ current.b_bars }}</b>
        </span>
        <span v-if="current.rr != null" class="meta-item">
          计划盈亏比：<b>{{ current.rr.toFixed(2) }}</b>
        </span>
        <span v-if="current.entry_score != null" class="meta-item">
          原评分：<b>{{ current.entry_score.toFixed(2) }}</b>
        </span>
        <span v-if="!current.s0" class="meta-warn">（该旧单未匹配到 S0/S1/S2 结构点，仅展示 K 线与价位线）</span>
        <span v-if="decision" class="meta-rated" :style="{ color: RATING_META[decision.rating].color, background: RATING_META[decision.rating].bg }">
          当前已标：{{ RATING_META[decision.rating].label }}
        </span>
      </div>

      <!-- K 线图主体 -->
      <div class="sbr-chart-area">
        <BlindKLineChart
          :signal="current"
          :bars="store.currentBars.value"
          :blind-meta="store.state.value.blindMeta"
          :show-pattern="store.state.value.showPattern"
          :show-price-lines="store.state.value.showPriceLines"
          :show-ma20="store.state.value.showMa20"
          :saved-zoom="store.state.value.chartZoom"
          @zoom-change="store.setChartZoom"
        />
      </div>

      <!-- 底部操作栏 -->
      <div class="sbr-action-bar">
        <div class="act-left">
          <n-button size="medium" :disabled="store.state.value.cursor <= 0" @click="store.prev()">
            ← 上一条
          </n-button>
          <span class="cursor-badge">#{{ idxDisplay }} / {{ store.totalCount.value }}</span>
          <n-button
            size="medium"
            :disabled="store.state.value.cursor >= store.totalCount.value - 1"
            @click="store.next()"
          >
            下一条 →
          </n-button>
          <n-input
            v-model:value="noteInput"
            size="medium"
            placeholder="可选备注（回车保存，不干扰快捷键）"
            style="width: 240px"
            @blur="onNoteBlur"
            @keydown.enter="($event.target as HTMLInputElement)?.blur()"
          />
          <n-checkbox v-model:checked="store.state.value.autoAdvance" size="small">
            评后自动下一条
          </n-checkbox>
        </div>

        <div class="act-right">
          <button
            v-for="r in RATING_ORDER"
            :key="r"
            type="button"
            class="rate-btn"
            :class="[`rate-${r}`, { selected: decision?.rating === r }]"
            @click="handleRate(r)"
          >
            <span class="rate-key">{{ RATING_META[r].key }}</span>
            <span class="rate-label">{{ RATING_META[r].label }}</span>
          </button>
          <n-button
            v-if="decision"
            size="small"
            quaternary
            @click="store.clearCurrentRating()"
          >
            清除
          </n-button>
        </div>
      </div>
    </template>

    <BlindReviewStatsDrawer
      v-model:show="showStats"
      :stats="statsSnapshot"
      @jump-signal="store.jumpToSignalId"
    />
  </div>
</template>

<style scoped>
.sbr-page {
  display: flex;
  flex-direction: column;
  height: 100%;
  box-sizing: border-box;
  padding: 10px 12px 12px;
  gap: 8px;
  background: #f5f7fa;
  overflow: hidden;
}
.sbr-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  background: #fff;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  padding: 8px 12px;
  flex: none;
}
.tb-group {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.progress-wrap {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 0 6px;
  font-size: 12px;
  color: #475569;
  font-variant-numeric: tabular-nums;
}
.progress-pct {
  font-weight: 600;
  color: #0f172a;
}
.sbr-meta-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  padding: 6px 12px;
  background: #fff;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  font-size: 12px;
  color: #475569;
  flex: none;
}
.meta-item b {
  color: #0f172a;
  font-variant-numeric: tabular-nums;
}
.meta-sep {
  width: 1px;
  height: 14px;
  background: #cbd5e1;
}
.meta-warn {
  color: #b45309;
  font-size: 11px;
}
.meta-rated {
  margin-left: auto;
  font-weight: 700;
  padding: 2px 10px;
  border-radius: 999px;
}
.sbr-chart-area {
  flex: 1 1 auto;
  min-height: 0;
}
.sbr-center {
  flex: 1 1 auto;
  display: flex;
  align-items: center;
  justify-content: center;
}
.sbr-action-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 10px 14px;
  background: #fff;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  flex: none;
}
.act-left {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.cursor-badge {
  font-size: 13px;
  font-weight: 700;
  color: #1e293b;
  min-width: 82px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}
.act-right {
  display: flex;
  align-items: center;
  gap: 10px;
}
.rate-btn {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 9px 20px;
  border-radius: 8px;
  border: 1.5px solid transparent;
  cursor: pointer;
  font-size: 15px;
  font-weight: 700;
  transition: transform 0.08s ease, box-shadow 0.12s ease, background 0.12s ease;
  background: #fff;
}
.rate-btn:active {
  transform: scale(0.97);
}
.rate-key {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: 4px;
  font-size: 12px;
  font-weight: 700;
  background: rgba(0, 0, 0, 0.08);
}
.rate-heavy {
  color: #cf1322;
  border-color: rgba(207, 19, 34, 0.35);
  background: rgba(207, 19, 34, 0.06);
}
.rate-heavy:hover,
.rate-heavy.selected {
  color: #fff;
  background: #cf1322;
  border-color: #cf1322;
  box-shadow: 0 3px 10px rgba(207, 19, 34, 0.28);
}
.rate-medium {
  color: #1677ff;
  border-color: rgba(22, 119, 255, 0.35);
  background: rgba(22, 119, 255, 0.06);
}
.rate-medium:hover,
.rate-medium.selected {
  color: #fff;
  background: #1677ff;
  border-color: #1677ff;
  box-shadow: 0 3px 10px rgba(22, 119, 255, 0.28);
}
.rate-light {
  color: #08979c;
  border-color: rgba(8, 151, 156, 0.35);
  background: rgba(8, 151, 156, 0.06);
}
.rate-light:hover,
.rate-light.selected {
  color: #fff;
  background: #08979c;
  border-color: #08979c;
  box-shadow: 0 3px 10px rgba(8, 151, 156, 0.28);
}
.rate-skip {
  color: #475569;
  border-color: rgba(100, 116, 139, 0.35);
  background: rgba(100, 116, 139, 0.08);
}
.rate-skip:hover,
.rate-skip.selected {
  color: #fff;
  background: #475569;
  border-color: #475569;
  box-shadow: 0 3px 10px rgba(71, 85, 105, 0.25);
}
.rate-btn.selected .rate-key {
  background: rgba(255, 255, 255, 0.22);
}
</style>
