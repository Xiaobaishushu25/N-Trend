<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import KLineChart from '../components/KLineChart.vue'
import { api } from '../services/api'
import { health, states, reactionText, zoneLayer, type ZoneMonitor, type ZoneSnapshot } from '../utils/zoneMonitor'

const route = useRoute()
const router = useRouter()
const monitor = shallowRef<ZoneMonitor>()
const detail = shallowRef<ZoneSnapshot>()
const filter = ref('')
const pendingOnly = ref(false)
const busy = ref(false)
const error = ref('')
const at = ref('')
const updated = ref('')
const list = computed(() => monitor.value?.rows ?? [])
const selected = computed(() => list.value.find(r => r.symbol === route.params.symbol) ?? list.value[0])
const symbol = computed(() => selected.value?.symbol ?? '')
const visible = computed(() => list.value.filter(r => (!pendingOnly.value || r.state !== 'ready') &&
  r.symbol.toUpperCase().includes(filter.value.trim().toUpperCase())))
const ready = computed(() => list.value.filter(r => r.state === 'ready').length)
const retries = computed(() => list.value.filter(r => r.state === 'retry').length)
// Keep a single immutable event view until the user explicitly returns to live.
const pinned = shallowRef<ZoneSnapshot>()
const snapshot = computed(() => {
  const s = pinned.value ?? detail.value
  return s?.symbol === symbol.value ? s : undefined
})
function inspect(ts = '') {
  pinned.value = ts ? snapshot.value : undefined
  at.value = ts
}
const events = computed(() => snapshot.value?.events ?? [])
const event = computed(() => events.value.find(e => e.bar_end === at.value))
const end = computed(() => event.value?.bar_end || snapshot.value?.bar_end || '')
const reaction = computed(() => event.value?.observation ?? snapshot.value?.latest)
const mode = ref<'smart'|'actual'|'continuous'>('smart')
 const rows = computed(() => {
   const s = snapshot.value
   if (!s) return []
   const actual = s.rows.filter(r => r.ts <= end.value)
   if (!s.continuous || mode.value === 'actual') return actual
   if (mode.value === 'continuous') return s.continuous.filter(r => r.ts <= end.value)
   if (!actual.length) return []
   const left = s.continuous.filter(r => r.ts < actual[0].ts)
   return left.length ? [...left, {...actual[0], rollover:true}, ...actual.slice(1)] : actual
 })
const chartReady = computed(() => rows.value.length && rows.value[rows.value.length-1].ts === end.value)
const layer = computed(() => snapshot.value && chartReady.value && mode.value !== "continuous"
  ? zoneLayer(snapshot.value, end.value, rows.value[0].ts) : undefined)
const stamp = (ts?: string | null) => ts?.slice(5, 16) || '—'
let timer: ReturnType<typeof setTimeout> | undefined
let active = false
let again = false
let lastKey = ''
function select(code: string) {
  void router.replace({ name: 'zone-monitor', params: { symbol: code } })
}
async function refresh(force = false) {
  clearTimeout(timer)
  if (!active || document.hidden) return
  if (busy.value) { again = true; return }
  busy.value = true
  try {
    const next = await api.getZoneMonitor()
    if (!active) return
    monitor.value = next
    const item = selected.value
    if (!item || item.state === 'empty' || !item.generation) {
      detail.value = undefined
      lastKey = ''
    } else {
      const key = [item.symbol, item.generation, item.input_revision, item.state, next.version].join('/')
      if (force || key !== lastKey) {
        const data = await api.getZoneSnapshot(item.symbol)
        if (!active || item.symbol !== symbol.value) return
        if (data && (data.symbol !== item.symbol || data.timeframe !== '15m' || !Array.isArray(data.rows)))
          throw Error('服务端版本不支持区域图表')
        detail.value = data ?? undefined
        lastKey = data && data.generation === item.generation ? key : ''
      }
    }
    updated.value = new Date().toLocaleTimeString('zh-CN', { hour12: false })
    error.value = ''
  } catch (e) {
    error.value = '刷新失败，显示上次结果 · ' + String(e)
  } finally {
    busy.value = false
    if (active && !document.hidden) timer = setTimeout(refresh, again ? 0 : 5000)
    again = false
  }
}
watch(() => route.params.symbol, () => {
  detail.value = undefined
  inspect()
  lastKey = ''
  void refresh()
})
function visibility() { if (document.hidden) clearTimeout(timer); else void refresh() }
onMounted(() => {
  active = true
  document.addEventListener('visibilitychange', visibility)
  void refresh()
})
onBeforeUnmount(() => {
  active = false
  clearTimeout(timer)
  document.removeEventListener('visibilitychange', visibility)
})
</script>

<template>
  <main class="zones">
    <header>
      <button @click="router.push(symbol ? {name:'chart',params:{symbol}} : {name:'dashboard'})">‹ 返回行情</button>
      <h2>关键区域</h2><span class="badge">15 分钟 · 只读</span>
      <strong :class="{ warn: error || monitor?.health !== 'online' }">
        {{ error ? '连接异常' : monitor ? health[monitor.health] : '连接中' }}
      </strong>
      <span v-if="monitor?.age_s != null">心跳 {{ monitor.age_s }} 秒前</span>
      <span>已追平 {{ ready }}/{{ list.length }} · 重试 {{ retries }}</span>
      <small>{{ updated ? '刷新于 ' + updated : '' }}</small>
      <button :disabled="busy" @click="refresh(true)">{{ busy ? '刷新中' : '刷新' }}</button>
    </header>
    <div v-if="error" class="notice" role="alert">{{ error }}</div>
    <div class="workspace">
      <aside>
        <div class="tools">
          <input v-model="filter" placeholder="搜索品种" aria-label="搜索品种" />
          <label><input v-model="pendingOnly" type="checkbox" /> 未追平</label>
        </div>
        <div class="scroll">
          <button v-for="r in visible" :key="r.symbol" class="row" :class="{chosen:r.symbol===symbol}"
            :aria-pressed="r.symbol===symbol" @click="select(r.symbol)">
            <b>{{ r.symbol }}</b><span :class="{warn:r.state==='retry',good:r.state==='ready'}">{{ states[r.state] }}</span>
            <small>{{ stamp(r.bar_end) }}</small><small>{{ r.elapsed_ms == null ? '—' : r.elapsed_ms+' ms' }}</small>
          </button>
          <p v-if="!visible.length">{{ list.length ? '没有匹配品种' : '暂无启用品种' }}</p>
        </div>
      </aside>
      <section v-if="selected">
        <div class="headline">
          <h2>{{ symbol }}</h2>
           <select v-if="snapshot?.contract" v-model="mode" aria-label="行情视图">
             <option value="smart">智能连续</option>
             <option value="actual">实际合约</option>
             <option value="continuous">主连历史</option>
           </select>
           <span v-if="snapshot?.contract">{{ snapshot.contract }} · 主力首根 {{ stamp(snapshot.first_main) }} · 最小跳动 {{ snapshot.tick }}</span>
          <span>{{ event ? '历史快照' : states[selected.state] + ' · ' + selected.n + ' 根' }}</span>
          <span>{{ event ? '事件截点' : '分析截至' }} {{ end || '—' }}</span>
          <button v-if="event" @click="inspect()">回到最新</button>
        </div>
        <div v-if="selected.error" class="notice">{{ selected.error }} · {{ selected.retry_s }} 秒后可重试</div>
        <div v-if="!event && snapshot && !snapshot.caught_up" class="notice">尚未追平 · 库内最新收线 {{ snapshot.latest_closed || '未知' }}</div>
        <div class="plot">
          <KLineChart v-if="chartReady" :key="symbol+mode" :symbol="symbol" timeframe="15m"
            :rows="rows" :signals="[]" :zone-layer="layer" :focus-ts="end" :focus-key="symbol+end" />
          <p v-else>{{ busy ? '正在读取收线数据…' : event ? '当前视图未覆盖该事件' : '暂无匹配的已收线行情，等待分析更新' }}</p>
        </div>
        <div class="foot">
          <span v-if="mode === 'continuous'">主连仅供观察，已隐藏区域。右侧分析基于实际合约。</span>
           <span v-else>实际合约从 {{ stamp(snapshot?.rows[0]?.ts) }} 开始{{ mode === 'smart' ? ' · 更早部分为主连历史' : '' }} · 虚线区域已收破</span>
          <span>{{ monitor?.version }} · 累计失败 {{ selected.failures }} 次</span>
        </div>
      </section>
      <section v-else><p>等待服务器提供分析状态</p></section>
      <aside class="detail">
        <h3>区域与反应</h3>
        <div class="summary">
          <p v-if="snapshot?.latest.warmup">还需 {{ snapshot.latest.warmup }} 根同合约收线</p>
          <div v-for="area in layer?.areas" :key="area.label" class="band" :style="{color:area.color}">
            <b>{{ area.label }}</b> {{ area.prices[0] }} – {{ area.prices[3] }}
            <small>核心 {{ area.prices[1] }} – {{ area.prices[2] }}</small>
          </div>
          <p v-if="layer && !layer.areas.length">当根无主区域</p>
          <p v-if="reaction">{{ reactionText(reaction) || '当根无候选' }}</p>
          <small>{{ reaction?.verdict?.reason }}</small>
          <small v-if="!event && snapshot?.latest.changes?.length" class="changes">
            {{ snapshot.latest.changes.map(c => c.why).join(' / ') }}
          </small>
        </div>
        <h3>近期事件 <small>{{ events.length }} 条</small></h3>
        <div class="scroll">
          <button v-for="e in events" :key="e.bar_end" class="event" :class="{chosen:at===e.bar_end}"
            @click="inspect(e.bar_end)">
            <small>{{ stamp(e.bar_end) }}</small>
            {{ reactionText(e.observation) || '区域变化' }}
          </button>
          <p v-if="!events.length">暂无事件</p>
        </div>
      </aside>
    </div>
  </main>
</template>

<style scoped>
.zones {height:100%;display:flex;flex-direction:column;background:#eef2f6;color:#22344a;font:13px/1.5 system-ui,sans-serif;font-variant-numeric:tabular-nums}
header,.tools,.headline,.foot {display:flex;align-items:center;gap:12px;flex-wrap:wrap;padding:11px 14px;background:white}
header {border-bottom:1px solid #dae2eb}
header small {margin-left:auto}
h2,h3,p {margin:0}
h2 {font-size:17px}
h3 {font-size:14px;padding:12px;border-bottom:1px solid #e6ebf1}
strong,.good {color:#087b77}
.warn,.notice {color:#a14316}
.notice {background:#fff3df;padding:5px 14px;overflow-wrap:anywhere}
.badge {background:#e1f5ef;color:#066b61;padding:3px 9px;border-radius:5px}
button,input {font:inherit;color:inherit;background:white;border:1px solid #d5dfeb;border-radius:5px;padding:4px 9px}
button,label {cursor:pointer}
button:hover {background:#f0f6fb}
button:disabled {opacity:.6}
.workspace {flex:1;min-height:0;display:grid;grid-template-columns:200px minmax(0,1fr) 238px;gap:1px;padding-top:1px}
aside,section,.plot {background:white;display:flex;flex-direction:column;min-height:0;min-width:0}
.plot {flex:1}
.tools {padding:10px;gap:6px}
.tools>input {width:80px}
.scroll {overflow:auto;flex:1}
.row,.event {width:100%;text-align:left;border:0;border-bottom:1px solid #edf1f6;border-radius:0;padding:9px 12px}
.row {display:grid;grid-template-columns:1fr auto}
.row span,.row small:last-child {text-align:right}
.chosen {background:#e7f1fc;box-shadow:inset 3px 0 #2874be}
small,.foot {color:#63758a;font-size:12px}
.event small,.band small,.changes {display:block}
.foot {justify-content:space-between}
.summary {padding:10px;max-height:45%;overflow:auto}
.band {border-left:3px solid;padding:3px 8px;margin-bottom:8px;background:#f7f9fb}
p {padding:6px 10px}
.plot p {margin:auto;color:#63758a}
@media(max-width:920px){
  .workspace {grid-template-columns:160px 1fr;grid-template-rows:minmax(300px,1fr) 190px;overflow:auto}
  .detail {grid-column:1/-1;display:grid;grid-template-columns:1fr 1fr;grid-template-rows:auto 1fr}
  .summary {grid-area:2/1;max-height:none}
  .tools>input {width:110px}
}
@media(max-width:600px){
  .workspace {display:flex;flex-direction:column}
  aside:first-child {flex:none}
  .tools {padding:4px 10px}
  .tools+.scroll {display:flex}
  .row {min-width:170px}
  section {flex:none;min-height:380px}
  .detail {flex:none;height:220px}
  header,.headline,.foot {gap:6px;padding:6px 10px}
}
</style>
