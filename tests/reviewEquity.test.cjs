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
const equity = evaluate('src/utils/reviewEquity.ts')

function point(eventId, netR, netAmount = netR * 100) {
  return {
    event_id: eventId,
    exit_ts: `2026-11-0${eventId} 10:00:00`,
    gross_amount: netAmount,
    net_amount: netAmount,
    gross_r: netR,
    net_r: netR,
  }
}

test('drawdown series starts from zero peak and reports the full fall', () => {
  const points = [point(1, 0.9), point(2, -0.2), point(3, -1.0)]
  const view = equity.equityView(points, 'drawdown')
  assert.deepEqual(Array.from(view, (item) => item.value), [0, -1.1, -1.9])
  assert.deepEqual(Array.from(view, (item) => item.peak), [0.9, 0.9, 0.9])
  const stats = equity.equityStats(points)
  assert.equal(stats.final, -1.0)
  assert.equal(stats.peak, 0.9)
  assert.ok(Math.abs(stats.maxDrawdown - 1.9) < 1e-9)
})

test('all-negative equity has zero peak and drawdown equal to the total loss', () => {
  const points = [point(1, -0.4), point(2, -2.6), point(3, -7.1)]
  const stats = equity.equityStats(points)
  assert.equal(stats.final, -7.1)
  assert.equal(stats.peak, 0)
  assert.ok(Math.abs(stats.maxDrawdown - 7.1) < 1e-9)
  assert.deepEqual(Array.from(equity.equityView(points, 'net_r'), (item) => item.value), [-0.4, -2.6, -7.1])
})

test('amount mode and missing values keep the same drawdown semantics', () => {
  const points = [point(1, 0.9, 90), { ...point(2, -0.2, -20), net_r: null }, point(3, -1.0, -100)]
  const view = equity.equityView(points, 'net_amount')
  assert.deepEqual(Array.from(view, (item) => item.value), [90, -20, -100])
  const stats = equity.equityStats(points, 'net_amount')
  assert.equal(stats.final, -100)
  assert.equal(stats.peak, 90)
  assert.equal(stats.maxDrawdown, 190)
})

test('monthly pnl restores month deltas from cumulative points', () => {
  const points = [
    { ...point(1, 1), exit_ts: '2026-10-31 10:00:00' },
    { ...point(2, -1), exit_ts: '2026-11-02 10:00:00' },
    { ...point(3, -2), exit_ts: '2026-11-20 10:00:00' },
  ]
  const months = Array.from(equity.monthlyPnl(points))
  assert.deepEqual(Array.from(months, (item) => item.month), ['2026-10', '2026-11'])
  assert.equal(months[0].value, 1)
  assert.equal(months[1].value, -3)
})
