const {test} = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')
const {parse,compileScript} = require('@vue/compiler-sfc')
const {createSSRApp} = require('vue')
const {renderToString} = require('@vue/server-renderer')

function load(path, mocks = {}) {
  const file = fs.readFileSync(path, 'utf8')
  const code = path.endsWith('.vue')
    ? compileScript(parse(file).descriptor, {id: 'continuation', inlineTemplate:true}).content
    : file
  const module = {exports:{}}
  const js = ts.transpileModule(code, {compilerOptions:{target:ts.ScriptTarget.ES2022,module:ts.ModuleKind.CommonJS}}).outputText
  vm.runInNewContext(js, {module, exports:module.exports, require: key => mocks[key] ?? require(key)})
  return module.exports
}
const study = load('src/utils/continuation.ts')
const snapshot = {
  group:'candidate', version:'continuation_v1', space:0.32, retracement:0.26667, atr14:34.36, b_bars:2,
  follow:{
    window:'missing', missing:'缺少合约收盘', closes:[], first_hit:null,
    decisions:{ instance4:{strategy:'n_p4_v1',net_rr:0.24568,status:'rejected',failures:['filtered_net_rr_plan']} },
    trade:{contract:'eb2701',volume:2,net:-514,fee_source:'estimate:test',exits:['stop'],included:true,exit_ts:'2026-12-15 09:00:12'}
  }
}
test('continuation CSV keeps a stable schema, missing windows are never failures',()=>{
  const row=study.continuationExport(snapshot)
  assert.deepEqual(Object.keys(row), Object.keys(study.continuationExport()))
  assert.equal(row.original_net,-514)
  assert.equal(row.p4_net_rr,'0.24568')
  assert.equal(row.cont_hit,null)
  assert.equal(study.continuationExport({...snapshot,follow:{...snapshot.follow,window:'complete'}}).cont_hit,false)
  const query=load('src/utils/reviewPresentation.ts',{'./reviewFilters':load('src/utils/reviewFilters.ts')}).publishedQuery({continuationGroup:'small',sampleScope:'all'},100)
  assert.equal(query.filters.continuation_group,'small')
  assert.equal(query.filters.sample_scope,'all')
})
test('continuation detail exposes observation, decision evidence and incomplete window',async()=>{
  const badge=load('src/components/ContinuationBadge.vue',{
    '../utils/continuation':study, '../utils/instanceTrace':{instanceReasonLabel:()=> '净盈亏比不足'}
  }).default
  const html=await renderToString(createSSRApp(badge,{snapshot,detailed:true}))
  for(const text of ['强趋势浅回撤','26.67%','净盈亏比不足','缺少合约收盘','-514.00','估算手续费'])assert.ok(html.includes(text), text)
  assert.ok(!html.includes('未达标'))
})
test('summary displays complete-window rates and signed percentage point gap',async()=>{
  const summary=load('src/components/review/ContinuationSummary.vue',{'../../utils/continuation':study}).default
  const a={group:'candidate',environment:'all',warnings:8,complete:4,hits:2}
  const b={...a,group:'control',hits:1}
  const html=await renderToString(createSSRApp(summary,{rows:[a,b]}))
  assert.ok(html.includes('+25.0 个百分点'))
  assert.ok(html.includes('2/4 (50.0%)'))
})
