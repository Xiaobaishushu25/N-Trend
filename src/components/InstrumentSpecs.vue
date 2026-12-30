<script setup lang="ts">
import { computed, ref } from 'vue'
import { NButton, NInput } from 'naive-ui'
import { invoke } from '@tauri-apps/api/core'
import { specRows, installSpecs, type SpecData, type SpecSource } from '../utils/multipliers'
defineProps<{ admin:boolean }>()
const search=ref(''), issues=ref(false), note=ref(''), busy=ref(false)
const history=ref<(SpecSource & {instrument:string;version:number})[]>([])
const labels:Record<string,string>={tq:'天勤',sim:'SimNow',live:'实盘 CTP',pending:'待刷新',conflict:'参数冲突'}
const filtered=computed(()=>specRows.filter(r=>(!issues.value||r.status!=='live'||r.tick!==r.configured)
 && (r.symbol+' '+r.contract).toLowerCase().includes(search.value.trim().toLowerCase())))
async function load(force=false){
 busy.value=true
 try{
  if(force) await invoke('instrument_specs',{action:'refresh'})
  installSpecs(await invoke<SpecData>('instrument_specs',{action:'list'}))
  history.value=await invoke('instrument_specs',{action:'history'})
  note.value=force?'刷新已排队，结果将自动更新。':'已加载最近 500 条变更。'
 } catch(e){note.value=String(e)}finally{busy.value=false}
}
</script>
<template>
<section class="specs">
 <h2>合约参数</h2>
 <p>按天勤实际主力核对。乘数为每手每报价点金额，查询日不代表交易所规则生效日。</p>
 <div class="tools"><n-input v-model:value="search" clearable placeholder="品种或合约" style="width:180px"/>
 <label><input type="checkbox" v-model="issues"/> 仅未实盘核验或配置有差异</label>
 <n-button size="small" :loading="busy" @click="load()">查询记录</n-button>
 <n-button v-if="admin" size="small" type="primary" :loading="busy" @click="load(true)">刷新柜台参数</n-button></div>
 <p role="status">{{note}}</p>
 <table><thead><tr><th>品种</th><th>主力合约</th><th>库内跳动</th><th>实际跳动</th><th>乘数</th><th>每跳元</th><th>来源与核验记录</th></tr></thead>
 <tbody><tr v-for="r in filtered" :key="r.symbol" :class="{warn:r.status==='conflict'||r.tick!==r.configured}">
 <td>{{r.symbol}}</td><td>{{r.contract||'—'}}</td><td>{{r.configured}}</td><td>{{r.instrument?r.tick:'—'}}</td>
 <td>{{r.status==='conflict'?'—':r.multiple||'—'}}</td><td>{{r.multiple&&r.status!=='conflict'?Number((r.tick*r.multiple).toFixed(8)):'—'}}</td>
 <td><details><summary>{{labels[r.status]}} · v{{r.version}}</summary>
 <div v-for="s in r.sources" :key="s.source">{{labels[s.source]}} {{s.tick}} × {{s.multiple||'—'}} · {{new Date(s.at*1000).toLocaleString('zh-CN')}}</div></details></td></tr></tbody></table>
 <p v-if="!filtered.length">暂无匹配的合约参数</p>
 <details v-if="history.length"><summary>参数变更记录</summary>
 <p v-for="h in history.filter(x=>x.instrument.toLowerCase().includes(search.trim().toLowerCase().replace(/0$/,'')))" :key="h.version">
 v{{h.version}} · {{h.instrument}} · {{labels[h.source]}} · {{h.tick}} × {{h.multiple||'—'}} · {{new Date(h.at*1000).toLocaleString('zh-CN')}}</p></details>
</section></template>
<style scoped>
.specs{overflow:auto;padding:12px 20px}.tools{display:flex;align-items:center;gap:14px;flex-wrap:wrap}
table{border-collapse:collapse;width:100%;font-variant-numeric:tabular-nums;white-space:nowrap}
th,td{text-align:left;padding:9px;border-bottom:1px solid #8999aa38}summary{cursor:pointer}.warn{color:#cb6717}
</style>
