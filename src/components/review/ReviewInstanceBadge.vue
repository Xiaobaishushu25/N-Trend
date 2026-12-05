<script setup lang="ts">
import { computed } from 'vue'
import type { ReviewInstanceBrief } from '../../types/review'
import {
  instanceBadgeTitle,
  instanceShortLabel,
  instanceStatus,
  sortInstanceBriefs,
} from '../../utils/instanceTrace'

const props = withDefaults(
  defineProps<{
    briefs?: ReviewInstanceBrief[]
    loading?: boolean
    available?: boolean
    max?: number
  }>(),
  { max: 5 },
)

const sorted = computed(() => sortInstanceBriefs(props.briefs ?? []))
const shown = computed(() => sorted.value.slice(0, props.max))
const rest = computed(() => Math.max(0, sorted.value.length - props.max))
const moreTitle = computed(() =>
  sorted.value
    .slice(props.max)
    .map((brief) => instanceBadgeTitle(brief))
    .join('\n'),
)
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
        v-for="brief in shown"
        :key="brief.instance_id"
        class="badge"
        :style="{ color: instanceStatus(brief.status).color, background: instanceStatus(brief.status).background }"
        :title="instanceBadgeTitle(brief)"
      >
        <i class="badge-dot" :style="{ background: instanceStatus(brief.status).color }" />
        {{ instanceShortLabel(brief) }}
      </span>
      <span v-if="rest" class="badge badge-more" :title="moreTitle">+{{ rest }}</span>
    </template>
  </div>
</template>

<style scoped>
.badges {
  display: flex;
  align-items: center;
  gap: 3px;
  flex-wrap: nowrap;
  overflow: hidden;
}
.badge {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 18px;
  padding: 0 5px;
  border-radius: 5px;
  font-size: 10px;
  line-height: 18px;
  font-weight: 500;
  white-space: nowrap;
  cursor: default;
}
.badge-dot {
  width: 4px;
  height: 4px;
  border-radius: 50%;
  flex: none;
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
