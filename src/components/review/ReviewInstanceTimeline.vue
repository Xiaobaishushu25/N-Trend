<script setup lang="ts">
import type { ReviewInstanceNode } from '../../types/review'
import { instanceReasonLabel, isKnownReasonCode } from '../../utils/instanceTrace'

defineProps<{ nodes: ReviewInstanceNode[] }>()

const STAGE_LABELS: Record<string, string> = {
  signal: '信号',
  decision: '策略评估',
  condition: '条件单',
  trigger: '触发',
  fill: '成交',
  manage: '持仓管理',
  exit: '平仓',
  terminal: '终态',
}

const CODE_DETAIL = /^([a-z][a-z0-9_]*)\s*·\s*([\s\S]*)$/

/** 节点明细常常拼成 `原因码 · 原文`，把机器码换成中文，原文保留。 */
function nodeDetail(detail: string) {
  const raw = detail ?? ''
  const matched = CODE_DETAIL.exec(raw)
  if (!matched || !isKnownReasonCode(matched[1])) return raw
  return instanceReasonLabel(matched[1], matched[2])
}

function stageLabel(stage: string) {
  return STAGE_LABELS[stage] ?? stage
}
function toneColor(tone: string) {
  switch (tone) {
    case 'up':
      return 'var(--rv-up)'
    case 'down':
      return 'var(--rv-down)'
    case 'warning':
      return 'var(--rv-warn)'
    case 'info':
      return '#1677ff'
    default:
      return '#98a2b3'
  }
}
</script>

<template>
  <div v-if="nodes.length" class="timeline">
    <div v-for="(node, index) in nodes" :key="`${node.stage}-${index}`" class="node">
      <div class="rail">
        <i class="dot" :style="{ borderColor: toneColor(node.tone), background: toneColor(node.tone) }" />
        <i v-if="index < nodes.length - 1" class="line" />
      </div>
      <div class="content">
        <div class="node-head">
          <span class="stage" :style="{ color: toneColor(node.tone) }">{{ stageLabel(node.stage) }}</span>
          <span class="title">{{ node.title }}</span>
          <span class="at rv-num">{{ node.at || '—' }}</span>
        </div>
        <div v-if="node.detail" class="detail">{{ nodeDetail(node.detail) }}</div>
      </div>
    </div>
  </div>
  <div v-else class="empty">该实例没有可展示的生命周期节点</div>
</template>

<style scoped>
.timeline {
  display: flex;
  flex-direction: column;
}
.node {
  display: flex;
  gap: 8px;
  min-height: 34px;
}
.rail {
  width: 10px;
  display: flex;
  flex-direction: column;
  align-items: center;
  flex: none;
  padding-top: 5px;
}
.dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  border: 1.5px solid #98a2b3;
  flex: none;
}
.line {
  width: 1px;
  flex: 1;
  background: #e6eaf2;
  margin: 3px 0 0;
}
.content {
  padding-bottom: 10px;
  min-width: 0;
}
.node-head {
  display: flex;
  align-items: baseline;
  gap: 6px;
  flex-wrap: wrap;
}
.stage {
  font-size: 10px;
  font-weight: 600;
  letter-spacing: 0.2px;
}
.title {
  font-size: 12px;
  font-weight: 600;
  color: var(--rv-text);
}
.at {
  font-size: 10px;
  color: var(--rv-text-3);
  margin-left: auto;
}
.detail {
  margin-top: 1px;
  font-size: 11px;
  line-height: 1.6;
  color: var(--rv-text-2);
  word-break: break-word;
}
.empty {
  padding: 20px 0;
  text-align: center;
  font-size: 11px;
  color: var(--rv-text-3);
}
</style>
