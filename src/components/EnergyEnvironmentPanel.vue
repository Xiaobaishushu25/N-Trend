<script setup lang="ts">
import { computed, ref } from 'vue'
import type { EnergyBarObservation } from '../types'
import {
  ENERGY_BASKET,
  ENERGY_FIXED_THRESHOLD,
  ENERGY_NAMES,
  energyBasketPct,
  energyRegimeLabel,
  formatSignedPct,
  legacyStatusLabel,
} from '../utils/energyRegime'

const props = defineProps<{
  observation: EnergyBarObservation | null
  error?: boolean
}>()

const expanded = ref(false)

const snapshot = computed(() => props.observation?.snapshot ?? null)
const efficiency = computed(() => snapshot.value?.efficiency ?? null)
const isHigh = computed(() => efficiency.value != null && efficiency.value >= ENERGY_FIXED_THRESHOLD)
const basketPct = computed(() => energyBasketPct(snapshot.value?.peers_pct))
const hasPeers = computed(() => {
  const peers = snapshot.value?.peers_pct
  return !!peers && ENERGY_BASKET.some((sym) => typeof peers[sym] === 'number' && Number.isFinite(peers[sym]))
})

const updatedShort = computed(() => {
  const raw = props.observation?.bar_end
  if (!raw) return ''
  return raw.length >= 16 ? raw.slice(5, 16) : raw
})

const updatedFull = computed(() => {
  const raw = props.observation?.bar_end
  if (!raw) return ''
  return raw.length >= 16 ? raw.slice(0, 16) : raw
})

const basketDirection = computed(() => {
  const v = basketPct.value
  if (v == null) return null
  if (v > 0) return { arrow: '↑', text: '上涨', cls: 'is-up', pct: formatSignedPct(v) }
  if (v < 0) return { arrow: '↓', text: '下跌', cls: 'is-down', pct: formatSignedPct(v) }
  return { arrow: '→', text: '持平', cls: 'is-flat', pct: '0.00%' }
})

const rows = computed(() => {
  const s = snapshot.value
  const peers = s?.peers_pct
  const er = s?.efficiency ?? null
  return ENERGY_BASKET.map((sym) => {
    const pct = peers && typeof peers[sym] === 'number' && Number.isFinite(peers[sym]) ? peers[sym] : null
    const arrow = pct == null ? '' : pct > 0 ? '↑' : pct < 0 ? '↓' : '→'
    const dirCls = pct == null ? '' : pct > 0 ? 'is-up' : pct < 0 ? 'is-down' : 'is-flat'
    return {
      symbol: sym,
      name: ENERGY_NAMES[sym] ?? sym,
      pct,
      arrow,
      dirCls,
      pctText: pct == null ? '—' : formatSignedPct(pct),
      longEnv: energyRegimeLabel(er, pct, 'up') ?? '—',
      shortEnv: energyRegimeLabel(er, pct, 'down') ?? '—',
    }
  })
})

const legacyReversedText = computed(() => {
  const rev = snapshot.value?.reversed
  if (rev == null) return ''
  return rev ? '两次开盘反向' : '两次开盘未反向'
})

const legacyStatus = computed(() => legacyStatusLabel(snapshot.value))

const cardTitle = computed(() => {
  const s = snapshot.value
  if (!s) return ''
  return [
    s.as_of ? `行情截至 ${s.as_of}` : '',
    `记录于 ${s.observed_at}`,
    `固定线 ${ENERGY_FIXED_THRESHOLD.toFixed(6)}`,
    s.version,
  ].filter(Boolean).join(' · ')
})

function envPillClass(label: string): string {
  if (label === '高顺') return 'pill-hi-aligned'
  if (label === '低顺') return 'pill-lo-aligned'
  if (label === '高逆') return 'pill-hi-counter'
  if (label === '低逆') return 'pill-lo-counter'
  return 'pill-neutral'
}
</script>

<template>
  <div class="energy-v2-wrap">
    <div class="energy-bar" :title="cardTitle">
      <div class="energy-bar-left">
        <strong class="energy-title">能化环境 V2</strong>
        <template v-if="observation && snapshot">
          <time class="energy-time">{{ updatedShort }} 更新</time>
          <span v-if="efficiency != null" class="energy-metric">
            ER23 <b>{{ efficiency.toFixed(4) }}</b>
          </span>
          <span v-if="efficiency != null" class="eff-badge" :class="isHigh ? 'is-high' : 'is-low'">
            {{ isHigh ? '高效率' : '低效率' }}
          </span>
          <span v-if="basketDirection" class="dir-summary" :class="basketDirection.cls">
            板块 {{ basketDirection.arrow }} {{ basketDirection.text }} {{ basketDirection.pct }}
          </span>
          <span v-if="snapshot.status === 'risk'" class="risk-pill">反转震荡</span>
          <span v-else-if="snapshot.status === 'unavailable'" class="unavail-pill">数据不足</span>
          <span v-if="legacyReversedText" class="legacy-inline">{{ legacyReversedText }}</span>
          <span v-if="snapshot.reason" class="legacy-inline">{{ snapshot.reason }}</span>
        </template>
        <span v-else-if="!error" class="legacy-inline">等待首次收盘记录</span>
        <span v-if="error" class="error-inline">更新失败</span>
      </div>
      <button
        v-if="observation && snapshot"
        type="button"
        class="toggle-btn"
        @click="expanded = !expanded"
      >
        {{ expanded ? '收起 ▴' : '明细 ▾' }}
      </button>
    </div>

    <div v-if="expanded && observation && snapshot" class="energy-card">
      <div class="card-head">
        <strong>能化环境 V2</strong>
        <span class="card-time">{{ updatedFull }} 更新</span>
      </div>

      <div class="card-divider" />

      <div class="card-summary">
        <div class="summary-row">
          <span class="summary-label">ER23</span>
          <span class="summary-val">{{ efficiency != null ? efficiency.toFixed(4) : '—' }}</span>
          <span v-if="efficiency != null" class="eff-badge" :class="isHigh ? 'is-high' : 'is-low'">
            <span class="eff-dot" />{{ isHigh ? '高效率' : '低效率' }}
          </span>
        </div>
        <div class="summary-row">
          <span class="summary-label">固定线</span>
          <span class="summary-val">{{ ENERGY_FIXED_THRESHOLD.toFixed(4) }}</span>
        </div>
        <div class="summary-row">
          <span class="summary-label">板块方向</span>
          <span v-if="basketDirection" class="summary-val" :class="basketDirection.cls">
            {{ basketDirection.arrow }} {{ basketDirection.text }} {{ basketDirection.pct }}
          </span>
          <span v-else class="summary-muted">暂无同业数据</span>
        </div>
      </div>

      <div class="card-divider" />

      <table v-if="hasPeers" class="peer-table">
        <thead>
          <tr>
            <th class="col-name">品种</th>
            <th class="col-peer">剔除自身板块方向</th>
            <th class="col-env">做多环境</th>
            <th class="col-env">做空环境</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in rows" :key="row.symbol">
            <td class="col-name">
              <span class="sym-name">{{ row.name }}</span>
              <span class="sym-code">{{ row.symbol }}</span>
            </td>
            <td class="col-peer" :class="row.dirCls">
              {{ row.arrow ? `${row.arrow} ${row.pctText}` : '—' }}
            </td>
            <td class="col-env">
              <span class="env-pill" :class="envPillClass(row.longEnv)">{{ row.longEnv }}</span>
            </td>
            <td class="col-env">
              <span class="env-pill" :class="envPillClass(row.shortEnv)">{{ row.shortEnv }}</span>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-else class="no-peers-hint">
        当前快照未包含同业涨跌幅（<code>peers_pct</code>），升级后端后等待下一次 15 分钟收盘即可显示各品种剔除自身方向与高顺/高逆/低顺/低逆。
      </div>

      <div class="card-divider" />

      <div class="card-footer">
        <span class="summary-label">旧版指标</span>
        <span class="footer-val">
          {{ legacyReversedText || snapshot.reason || '—' }}
          <span v-if="snapshot.status === 'risk'" class="risk-pill">反转震荡</span>
          <span v-else class="footer-status">（{{ legacyStatus }}）</span>
        </span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.energy-v2-wrap {
  display: flex;
  flex-direction: column;
  gap: 6px;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}

.energy-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 6px 12px;
  border: 1px solid #eef1f5;
  border-radius: 10px;
  background: #fbfcfe;
  line-height: 1.5;
}

.energy-bar-left {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 12px;
  min-width: 0;
}

.energy-title {
  color: #1f2937;
  font-weight: 600;
  white-space: nowrap;
}

.energy-time {
  color: #6b7280;
  white-space: nowrap;
}

.energy-metric {
  color: #374151;
  white-space: nowrap;
}

.energy-metric b {
  font-weight: 600;
  color: #111827;
}

.eff-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 1px 7px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
  white-space: nowrap;
}

.eff-badge.is-high {
  color: #15803d;
  background: #dcfce7;
}

.eff-badge.is-low {
  color: #b45309;
  background: #fef3c7;
}

.eff-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}

.dir-summary {
  font-weight: 500;
  white-space: nowrap;
}

.is-up { color: #cf1322; }
.is-down { color: #16a34a; }
.is-flat { color: #64748b; }

.risk-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 7px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  color: #ba5705;
  background: #ffedd5;
  white-space: nowrap;
}

.unavail-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 7px;
  border-radius: 4px;
  font-size: 11px;
  color: #64748b;
  background: #f1f5f9;
  white-space: nowrap;
}

.legacy-inline {
  color: #64748b;
  white-space: nowrap;
}

.error-inline {
  color: #cf1322;
  white-space: nowrap;
}

.toggle-btn {
  flex-shrink: 0;
  border: 1px solid #e2e8f0;
  background: #fff;
  color: #475569;
  border-radius: 6px;
  padding: 2px 9px;
  font-size: 11px;
  cursor: pointer;
  white-space: nowrap;
  transition: border-color 0.15s, color 0.15s;
}

.toggle-btn:hover {
  border-color: #94a3b8;
  color: #0f172a;
}

.energy-card {
  max-width: 520px;
  padding: 12px 14px;
  border: 1px solid #e5e7eb;
  border-radius: 10px;
  background: #fff;
  box-shadow: 0 2px 8px rgba(15, 23, 42, 0.05);
}

.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 13px;
  color: #111827;
}

.card-time {
  font-size: 12px;
  color: #6b7280;
}

.card-divider {
  height: 1px;
  background: #eef1f5;
  margin: 9px 0;
}

.card-summary {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.summary-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.summary-label {
  width: 64px;
  flex-shrink: 0;
  color: #64748b;
}

.summary-val {
  min-width: 58px;
  font-weight: 600;
  color: #1f2937;
}

.summary-muted {
  color: #94a3b8;
}

.peer-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}

.peer-table th {
  padding: 4px 6px 6px;
  font-weight: 500;
  color: #64748b;
  border-bottom: 1px solid #f1f5f9;
}

.peer-table td {
  padding: 5px 6px;
  border-bottom: 1px solid #f8fafc;
}

.peer-table tr:last-child td {
  border-bottom: none;
}

.col-name { text-align: left; white-space: nowrap; }
.col-peer { text-align: right; white-space: nowrap; font-weight: 500; }
.col-env { text-align: center; white-space: nowrap; }

.sym-name {
  color: #1f2937;
  font-weight: 500;
  margin-right: 6px;
}

.sym-code {
  color: #94a3b8;
  font-size: 11px;
}

.env-pill {
  display: inline-block;
  min-width: 40px;
  padding: 1px 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
}

.pill-hi-aligned { color: #15803d; background: #dcfce7; }
.pill-lo-aligned { color: #0369a1; background: #e0f2fe; }
.pill-hi-counter { color: #b45309; background: #fef3c7; }
.pill-lo-counter { color: #64748b; background: #f1f5f9; }
.pill-neutral { color: #94a3b8; background: #f8fafc; }

.no-peers-hint {
  color: #64748b;
  font-size: 12px;
  line-height: 1.6;
  padding: 4px 0;
}

.no-peers-hint code {
  background: #f1f5f9;
  padding: 0 4px;
  border-radius: 3px;
  font-size: 11px;
}

.card-footer {
  display: flex;
  align-items: center;
  gap: 10px;
}

.footer-val {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: #374151;
}

.footer-status {
  color: #64748b;
  font-size: 11px;
}
</style>
