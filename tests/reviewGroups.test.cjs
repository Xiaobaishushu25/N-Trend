const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')

function evaluate(file) {
  const module = { exports: {} }
  const code = ts.transpileModule(fs.readFileSync(file, 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, { module, exports: module.exports, console, require })
  return module.exports
}
const groups = evaluate('src/utils/reviewGroups.ts')

test('score bands map back to inclusive score filters without swallowing the next band', () => {
  const closed = groups.scoreBandRange('[60, 70)')
  assert.equal(closed.min, 60)
  assert.ok(closed.max < 70 && closed.max > 69.9)
  const below = groups.scoreBandRange('<2.5')
  assert.equal(below.min, null)
  assert.ok(below.max < 2.5 && below.max > 2.4)
  const above = groups.scoreBandRange('>=90')
  assert.equal(above.min, 90)
  assert.equal(above.max, null)
  assert.deepEqual({ ...groups.scoreBandRange('missing') }, { min: null, max: null })
})

test('group drill keeps the same population for symbol, hour, state and score band', () => {
  const symbol = groups.reviewGroupDrill('symbol', 'RB0')
  assert.equal(symbol.symbol, 'RB0')
  assert.equal(symbol.symbols[0], 'RB0')

  const hour = groups.reviewGroupDrill('hour', '09:00')
  assert.equal(hour.hourStart, '09:00')
  assert.equal(hour.hourEnd, '09:59')
  assert.equal(groups.reviewGroupDrill('hour', 'missing'), null)

  const missing = groups.reviewGroupDrill('score_band', 'missing')
  assert.equal(missing.qualityStatus, 'unscored')
  const scored = groups.reviewGroupDrill('score_band', '[80, 90)')
  assert.equal(scored.qualityStatus, 'scored')
  assert.equal(scored.qualityMin, 80)

  const state = groups.reviewGroupDrill('state', 'open')
  assert.equal(state.states[0], 'open')
  assert.equal(state.outcome, null)
})

test('exit reasons split settled exits from unsettled terminal reasons', () => {
  const stop = groups.reviewGroupDrill('exit_reason', 'stop')
  assert.equal(stop.exitReasons[0], 'stop')
  const untriggered = groups.reviewGroupDrill('exit_reason', 'unsettled:untriggered')
  assert.equal(untriggered.terminalReasons[0], 'untriggered')
  assert.equal(untriggered.exitReasons.length, 0)
  assert.equal(groups.reviewGroupLabel('exit_reason', 'stop', { exit: { stop: '止损' } }), '止损')
  assert.equal(groups.reviewGroupLabel('exit_reason', 'unsettled:untriggered', { terminal: { untriggered: '未触发' } }), '未触发（未结算）')
})

test('unsupported dimensions do not produce a misleading drill', () => {
  assert.equal(groups.reviewGroupDrill('holding_band', '[0, 4)'), null)
  assert.equal(groups.reviewGroupDrill('weekday', 'Monday'), null)
  assert.equal(groups.DRILLABLE_REVIEW_GROUPS.has('weekday'), false)
})

test('net R bands keep a fixed order and compute shares from the histogram', () => {
  const bands = groups.netRBands({ '<-1': 2, '[-1, 0)': 3, '[0, 1)': 1, '[1, 2)': 3, '>=2': 1 })
  assert.equal(bands.length, 5)
  assert.equal(bands[0].count, 2)
  assert.equal(bands[4].label, '≥ 2R')
  assert.ok(Math.abs(bands[0].share - 0.2) < 1e-9)
  const empty = groups.netRBands(undefined)
  assert.ok(empty.every((band) => band.count === 0 && band.share === 0))
})

test('groups are ordered by sample size descending', () => {
  const rows = [
    { key: ['A'], statistics: { count: 1 } },
    { key: ['B'], statistics: { count: 5 } },
  ]
  assert.equal(groups.sortReviewGroups(rows)[0].key[0], 'B')
})
