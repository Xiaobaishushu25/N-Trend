<script setup lang="ts">
import { computed } from 'vue'
import { useReviewInstancesStore } from '../../stores/reviewInstances'
import type { ReviewInstanceBrief } from '../../types/review'
import {
  instanceBadgeStyle,
  instanceBadgeTitle,
  instanceReasonLabel,
  instanceReasonShort,
  instanceShortLabel,
  instanceStatus,
  instanceSummary,
  sortInstanceBriefs,
} from '../../utils/instanceTrace'

const props = withDefaults(
  defineProps<{
    briefs?: ReviewInstanceBrief[]
    loading?: boolean
    available?: boolean
    max?: number
    focusInstance?: string
  }>(),
  { max: 8, focusInstance: '' },
)
const emit = defineEmits<{
  (event: 'select', instanceId: string): void
}>()

const instances = useReviewInstancesStore()
const sorted = computed(() => sortInstanceBriefs(props.briefs ?? [], instances.instanceOrder))
const shown = computed(() => sorted.value.slice(0, props.max))
const rest = computed(() => Math.max(0, sorted.value.length - props.max))
const moreTitle = computed(() =>
  sorted.value
    .slice(props.max)
    .map((brief) => instanceBadgeTitle(brief))
    .join('\n'),
)

const summary = computed(() => instanceSummary(props.briefs))
const summaryTitle = computed(() => {
  const value = summary.value
  const rest = value.total - value.traded - value.pending
  const parts = [`共 ${value.total} 个实例`, `${value.traded} 个已开仓/持仓`]
  if (value.pending) parts.push(`${value.pending} 个条件中（${value.fillPending} 个等待成交）`)
  if (rest > 0) parts.push(`${rest} 个未参与/拦截/失效`)
  return parts.join('，')
})

function badgeLabel(brief: ReviewInstanceBrief): string {
  const name = brief.instance_name?.trim()
  if (name && name.length <= 6) return name
  return instanceShortLabel(brief)
}

function badgeDetail(brief: ReviewInstanceBrief): string {
  const parts: string[] = []
  if (brief.r_multiple != null && Number.isFinite(brief.r_multiple)) {
    parts.push(`${brief.r_multiple >= 0 ? '+' : ''}${brief.r_multiple.toFixed(2)}R`)
  } else if (brief.status === 'holding' || brief.status === 'opened') {
    parts.push(instanceStatus(brief.status).label)
  } else if (brief.reason_code) {
    parts.push(instanceReasonShort(brief.reason_code, brief.reason_text))
  } else {
    parts.push(instanceStatus(brief.status).label)
  }
  if (brief.opened_at && (brief.status === 'opened' || brief.status === 'holding')) {
    const hm = brief.opened_at.slice(11, 16)
    if (hm) parts.push(hm)
  }
  return parts.join(' ')
}
</script>

<template>
  <div class="badges" @click.stop>
    <span v-if="available === false" class="badge-empty" title="服务端未启用策略实例">未启用</span>
    <template v-else-if="!briefs && loading">
      <span v-for="index in 3" :key="index" class="badge-skeleton" />
    </template>
    <span v-else-if="!sorted.length" class="badge-empty">—</span>
    <template v-else>
      <span
        class="badge-summary rv-num"
        :class="{ 'has-traded': summary.traded > 0, 'is-pending': summary.traded === 0 && summary.pending > 0 }"
        :title="summaryTitle"
      >
        {{ summary.traded }}/{{ summary.total }}成
        <span v-if="summary.pending" class="badge-pending">· {{ summary.pending }}待</span>
      </span>
      <button
        v-for="brief in shown"
        :key="brief.instance_id"
        type="button"
        class="badge"
        :class="{
          'is-idle': brief.status === 'not_routed',
          'is-focused': focusInstance === brief.instance_id,
        }"
        :style="{
          color: instanceBadgeStyle(brief).color,
          background: instanceBadgeStyle(brief).background,
          borderColor: instanceBadgeStyle(brief).borderColor,
        }"
        :title="`${instanceBadgeTitle(brief)}（点击查看实例详情）`"
        @click.stop="emit('select', brief.instance_id)"
      >
        <i class="badge-dot" :style="{ background: instanceBadgeStyle(brief).dotColor }" />
        <span class="badge-name">{{ badgeLabel(brief) }}</span>
        <span class="badge-detail rv-num">{{ badgeDetail(brief) }}</span>
      </button>
      <span v-if="rest" class="badge badge-more" :title="moreTitle">+{{ rest }}</span>
    </template>
  </div>
</template>

<style scoped>
.badges {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}
.badge-summary {
  display: inline-flex;
  align-items: center;
  height: 22px;
  padding: 0 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  white-space: nowrap;
}
.badge-summary.has-traded {
  color: #1d4ed8;
  background: #eff6ff;
  border-color: #bfdbfe;
}
.badge-summary.is-pending {
  color: #b45309;
  background: #fffbeb;
  border-color: #fde68a;
}
.badge-pending {
  margin-left: 2px;
  color: #b45309;
  font-weight: 600;
}
.badge-summary.is-pending .badge-pending {
  color: #92400e;
}
.badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 22px;
  padding: 0 7px;
  border-radius: 4px;
  border: 1px solid transparent;
  font-size: 11.5px;
  line-height: 1;
  font-weight: 500;
  white-space: nowrap;
  cursor: pointer;
  transition: filter 0.12s ease, box-shadow 0.12s ease;
}
.badge:hover {
  filter: brightness(0.96);
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}
.badge.is-focused {
  outline: 1.5px solid #1d4ed8;
  outline-offset: 0;
}
.badge.is-idle {
  border-style: dashed;
  opacity: 0.78;
}
.badge-dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  flex: none;
}
.badge-name {
  font-weight: 700;
}
.badge-detail {
  font-weight: 500;
  opacity: 0.92;
}
.badge-more {
  color: #667085;
  background: #f2f4f7;
}
.badge-empty {
  font-size: 11px;
  color: #b0b7c3;
}
.badge-skeleton {
  width: 22px;
  height: 18px;
  border-radius: 5px;
  background: linear-gradient(90deg, #f1f4f9 25%, #e8edf5 37%, #f1f4f9 63%);
  background-size: 300% 100%;
  animation: badge-shimmer 1.2s ease infinite;
}
@keyframes badge-shimmer {
  0% { background-position: 100% 0; }
  100% { background-position: 0 0; }
}
</style>
