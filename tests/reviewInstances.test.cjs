const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')

function evaluate(file, mocks = {}) {
  const module = { exports: {} }
  const code = ts.transpileModule(fs.readFileSync(file, 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, { module, exports: module.exports, console, setTimeout, clearTimeout, require: name => mocks[name] ?? require(name) })
  return module.exports
}
const row = (id) => ({
  event_id: id, result_version: `v${id}`, symbol: 'RB0', direction: 'up',
  warning_ts: '2026-11-01 10:00:00', scores: { old: 3.2 },
})
const brief = (id, instance = 'default') => ({
  instance_id: instance, instance_name: instance, strategy_id: 'n_pattern',
  status: 'opened', reason_code: '', r_multiple: 1.2, opened_at: '2026-11-01 10:05:00',
})

function harness(api) {
  const options = evaluate('src/stores/reviewInstances.ts', {
    pinia: { defineStore: (_, o) => o },
    '../services/api': { api },
  }).useReviewInstancesStore
  const store = options.state()
  for (const [key, action] of Object.entries(options.actions)) store[key] = action.bind(store)
  return store
}

test('batch fetch only requests missing signals and reuses the 45s cache', async () => {
  const calls = []
  const store = harness({
    reviewInstancesBatch: async (request) => {
      calls.push(request)
      return {
        available: true,
        generated_at: '',
        items: Object.fromEntries(request.signals.map((s) => [String(s.event_id), [brief(s.event_id)]])),
      }
    },
  })
  await store.loadBriefs([row(1), row(2)])
  assert.equal(calls.length, 1)
  assert.deepEqual(calls[0].signals.map((s) => s.event_id), [1, 2])
  assert.equal(calls[0].signals[0].entry_score, 3.2)
  assert.equal(store.briefs[1][0].status, 'opened')

  await store.loadBriefs([row(1), row(2)])
  assert.equal(calls.length, 1, 'fresh cache must not refetch')

  await store.loadBriefs([row(2), row(3)])
  assert.equal(calls.length, 2)
  assert.deepEqual(calls[1].signals.map((s) => s.event_id), [3], 'only the missing signal is requested')
  assert.equal(store.briefsAvailable, true)
})

test('batch failure keeps cached badges and reports the reason', async () => {
  const store = harness({ reviewInstancesBatch: async () => { throw new Error('instance index unavailable') } })
  await store.loadBriefs([row(1)])
  assert.equal(store.briefsError, 'instance index unavailable')
  assert.equal(store.briefsLoading, false)
})

test('detail loads once for concurrent callers and caches per event', async () => {
  let calls = 0
  let release
  const store = harness({
    reviewSignalInstances: (id) => {
      calls += 1
      return new Promise((resolve) => {
        release = () => resolve({
          event_id: id, warning_ts: '', symbol: 'RB0', direction: 'up', generated_at: '', available: true,
          instances: [{ instance_id: 'default', instance_name: '默认实例', strategy_id: 'n_pattern', strategy_version: '1', status: 'holding', reason_code: '', reason_text: '', reason_source: 'position', event_id: id, symbol: 'RB0', direction: 'up', condition_id: 'c1', condition_state: 'Filled', opened_at: null, closed_at: null, entry_price: 1, exit_price: null, volume: 1, r_multiple: null, pnl_amount: null, pnl_points: null, bars_held: null, exit_reason: null, mfe_r: null, mae_r: null, trade_count: 0, timeline: [], evidence: {} }],
        })
      })
    },
  })
  const first = store.loadDetail(row(7))
  const second = store.loadDetail(row(7))
  assert.equal(calls, 1, 'concurrent callers share one request')
  release()
  await Promise.all([first, second])
  assert.equal(store.details[7].instances[0].status, 'holding')
  await store.loadDetail(row(7))
  assert.equal(calls, 1, 'cached detail is reused')
})

test('detail cache keeps at most 50 events', async () => {
  const store = harness({
    reviewSignalInstances: async (id) => ({ event_id: id, warning_ts: '', symbol: 'RB0', direction: 'up', generated_at: '', available: true, instances: [] }),
  })
  for (let id = 1; id <= 51; id += 1) await store.loadDetail(row(id))
  assert.equal(store.detailOrder.length, 50)
  assert.equal(store.details[1], undefined)
  assert.ok(store.details[51])
})

test('summary caches by snapshot and event set; refresh bypasses the cache', async () => {
  const calls = []
  const store = harness({
    reviewInstancesSummary: async (request) => {
      calls.push(request)
      return { generated_at: '', available: true, total_signals: 3, instances: [] }
    },
  })
  await store.loadSummary('s1', [1, 2])
  await store.loadSummary('s1', [1, 2])
  assert.equal(calls.length, 1)
  await store.loadSummary('s1', [1, 2], true)
  assert.equal(calls.length, 2)
  assert.equal(calls[1].refresh, true)
  await store.loadSummary('s1', [1, 3])
  assert.equal(calls.length, 3)
  assert.equal(store.summary.total_signals, 3)
})

test('unavailable instance service is surfaced without throwing', async () => {
  const store = harness({
    reviewInstancesBatch: async (request) => ({ available: false, generated_at: '', items: Object.fromEntries(request.signals.map((s) => [String(s.event_id), []])) }),
  })
  await store.loadBriefs([row(1)])
  assert.equal(store.briefsAvailable, false)
  assert.deepEqual(store.briefs[1], [])
  assert.equal(store.briefsError, '')
})
