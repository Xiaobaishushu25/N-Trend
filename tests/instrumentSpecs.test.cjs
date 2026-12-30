const {test} = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const ts = require('typescript')
const vm = require('node:vm')
function load(){
 const m={exports:{}}
 const js=ts.transpileModule(fs.readFileSync('src/utils/multipliers.ts','utf8'),{
  compilerOptions:{target:ts.ScriptTarget.ES2022,module:ts.ModuleKind.CommonJS}
 }).outputText
 vm.runInNewContext(js,{module:m,exports:m.exports,require})
 return m.exports
}
test('spec snapshots use exact contract, preserve unrelated fallback and drop old alias',()=>{
 const m=load()
 const defaults={JD:{tick:1,multiple:10},CF:{tick:5,multiple:5}}
 const row={contract:'CZCE.CF705',symbol:'CF0',tick:2,multiple:3,status:'live'}
 m.installSpecs({defaults,items:[row]})
 assert.equal(m.getSymbolTick('cf705'),2)
 assert.equal(m.getSymbolMultiplier('CF0'),3)
 assert.equal(m.getSymbolMultiplier('cf701'),5)
 assert.equal(m.calcTradeRecordPnlAmount('jd2701',100),1000)
 m.installSpecs({defaults,items:[]})
 assert.equal(m.calcSlippage(1010,1000,'up','CF705').ticks,2)
 assert.equal(m.getSymbolMultiplier('CF705'),5)
 assert.ok(Number.isNaN(m.getSymbolTick('unknown')))
 m.installSpecs({defaults,items:[{...row,status:'conflict'}]})
 assert.ok(Number.isNaN(m.getSymbolTick('CF705')))
})
