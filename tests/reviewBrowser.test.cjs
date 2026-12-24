const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')
const { parse, compileScript } = require('@vue/compiler-sfc')
const { createSSRApp } = require('vue')
const { renderToString } = require('@vue/server-renderer')

function evaluate(path, requireMock = require, source) {
  const module = { exports: {} }
  const code = ts.transpileModule(source ?? fs.readFileSync(path, 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, { module, exports: module.exports, require: requireMock, console, setTimeout, clearTimeout })
  return module.exports
}
const filters = evaluate('src/utils/reviewFilters.ts')
const presentation = evaluate('src/utils/reviewPresentation.ts', name => name === './reviewFilters' ? filters : require(name))
function deferred() { let resolve, reject; const promise = new Promise((a, b) => { resolve = a; reject = b }); return { promise, resolve, reject } }

const metadata = { profile: 'p', cost_version: 'c', timezone: 'Asia/Shanghai', revision: 1, symbols: ['BU0', 'SA0'], states: [], exit_reasons: {}, terminal_reasons: {}, score_ranges: {}, dimensions: [], coverage: {}, jobs: [] }
const row = (id = 1) => ({ event_id: id, result_version: `v${id}`, symbol: 'BU0', direction: 'up', level: 'fine', grade: 'B级', warning_ts: '2026-11-01 09:00:00', state: 'closed', exit_reason: 'target_1r', terminal_reason: null, entry_ts: null, exit_ts: null, scores: {}, score_status: 'ok', score_explanations: [], plan: { entry: 1, stop: 0, reference_target: 2, risk: 1, rr: 1 }, entry_price: null, exit_price: null, mfe: null, mae: null, risk_points: null, risk_amount: null, gross_amount: null, net_amount: null, gross_r: null, net_r: null, mfe_r: null, mae_r: null, mfe_amount: null, mae_amount: null, bars_held: 0, wait_bars: 0, coverage: [], diagnostics: {} })
const response = (items = [], extra = {}) => ({ snapshot_id: 'snap', revision: 1, total: items.length, next_cursor: null, items, scored: items.length, unscored: 0, overview: { count: items.length, counts: {}, metrics: {} }, groups: {}, equity: [], expires_at: '', raw_count: items.length, deduplicated_count: items.length, ...extra })

function harness() {
  const requests = { metadata: [], query: [], items: [] }
  const storage = new Map()
  const api = {
    reviewMetadata() { const request = { ...deferred() }; requests.metadata.push(request); return request.promise },
    reviewQuery(query) { const request = { query, ...deferred() }; requests.query.push(request); return request.promise },
    reviewItems(snapshotId, paging) { const request = { snapshotId, ...paging, ...deferred() }; requests.items.push(request); return request.promise },
  }
  const module = { exports: {} }
  const code = ts.transpileModule(fs.readFileSync('src/stores/publishedReview.ts', 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, {
    module, exports: module.exports, console, Date, JSON, setTimeout, clearTimeout,
    localStorage: { getItem: (key) => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) },
    require: (name) => {
      if (name === 'pinia') return { defineStore: (_, options) => options }
      if (name.includes('reviewFilters')) return filters
      if (name.includes('reviewPresentation')) return presentation
      if (name.includes('services/api')) return { api }
      throw Error(name)
    },
  })
  const options = module.exports.usePublishedReviewStore
  const store = options.state()
  for (const [key, action] of Object.entries(options.actions)) store[key] = action.bind(store)
  store.metadata = metadata
  store.metadataAt = Date.now()
  return { store, requests, storage }
}

test('older results cannot overwrite a newer filter or clear its loading state', async () => {
  const { store, requests } = harness()
  const older = store.loadReviewPage()
  assert.equal(requests.query.length, 1)
  store.updateBrowserFilterDraft({ qualityMin: 80 })
  const newer = store.loadReviewPage()
  assert.equal(requests.query.length, 2)

  requests.query[0].resolve(response([row(1)]))
  await older
  assert.equal(store.browserRows.length, 0)
  assert.equal(store.browserLoading, true)

  requests.query[1].resolve(response([row(2)]))
  await newer
  assert.equal(store.browserRows[0].event_id, 2)
  assert.equal(store.browserLoading, false)
})

test('pagination reuses the snapshot and never re-runs the query', async () => {
  const { store, requests } = harness()
  const first = store.loadReviewPage()
  requests.query[0].resolve(response([row(1)], { total: 161, scored: 161 }))
  await first
  assert.equal(store.currentSnapshotId, 'snap')
  assert.equal(store.browserTotal, 161)

  store.browserPage = 2
  const second = store.loadReviewPage(true)
  assert.equal(requests.query.length, 1)
  assert.equal(requests.items.length, 1)
  assert.equal(requests.items[0].cursor, 100)
  requests.items[0].resolve({ snapshot_id: 'snap', revision: 1, total: 161, items: [row(81)], next_cursor: null })
  await second
  assert.equal(store.browserRows[0].event_id, 81)
  assert.equal(requests.query.length, 1)
})

test('invalid ranges fail before any request and keep the filter draft', async () => {
  const { store, requests } = harness()
  store.updateBrowserFilterDraft({ qualityMin: 90, qualityMax: 70 })
  await store.loadReviewPage()
  assert.equal(requests.query.length, 0)
  assert.equal(store.browserRows.length, 0)
  assert.match(store.browserError, /下限/)
  assert.equal(store.browserLoading, false)
  assert.equal(store.browserFilters.qualityMin, 90)
})

test('incomplete snapshot pages fail before reactive state is replaced', async () => {
  const { store, requests } = harness()
  const pending = store.loadReviewPage()
  requests.query[0].resolve({ ...response([{}]), items: [{}] })
  await pending
  assert.match(store.browserError, /事件编号|不完整/)
  assert.equal(store.browserLoading, false)
  assert.equal(store.browserRows.length, 0)
  assert.equal(store.currentSnapshotId, '')
})

test('score explanations render candidate identity, partial levels and escaped evidence', async () => {
  const { descriptor } = parse(fs.readFileSync('src/components/ReviewScoreDetail.vue', 'utf8'))
  const source = compileScript(descriptor, { id: 'review-detail-test', inlineTemplate: true }).content
  const module = { exports: {} }
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, { module, exports: module.exports, require: name => name === 'vue' ? require('vue') : name.includes('reviewFilters') ? filters : evaluate('src/utils/signalQuality.ts') })
  const row = { event_id: 1, symbol: 'BU0', entry_score: 3.5, rr: 1.2, quality: { status: 'ok', quality_score: 75, morphology_score: 80, explanations: [] }, review_scores: { status: 'ok', candidate_version: 'quality-rules-v2-candidate-01', quality_score: 70, morphology_score: 72, levels_partial: true, explanations: [], evidence: { modules: { a: { title: 'A段推动', facts: ['<script>unsafe</script>'], reading: '检查持续推进', limitations: '范围有限' } } } } }
  const html = await renderToString(createSSRApp(module.exports.default, { row }))
  for (const text of ['v2 综合 · 候选', '覆盖不足', 'quality-rules-v2-candidate-01', '当前历史行情重算']) assert.ok(html.includes(text), text)
  assert.ok(!html.includes('<script>unsafe</script>'))
  assert.ok(html.includes('&lt;script&gt;unsafe'))
})
