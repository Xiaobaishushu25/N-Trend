const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')
const vue = require('vue')
const { parse, compileScript } = require('@vue/compiler-sfc')
const { renderToString } = require('@vue/server-renderer')

function evaluate(file, mocks = {}, source) {
  const module = { exports: {} }
  const code = ts.transpileModule(source ?? fs.readFileSync(file, 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, { module, exports: module.exports, console, setTimeout, clearTimeout, require: name => mocks[name] ?? require(name) })
  return module.exports
}

const format = evaluate('src/utils/format.ts')
const reviewGroups = evaluate('src/utils/reviewGroups.ts')
const Pass = vue.defineComponent({ inheritAttrs: false, setup: (_, { slots }) => () => vue.h('div', slots.default?.()) })
const Noop = vue.defineComponent({ render: () => null })

function statistics() {
  return {
    count: 3,
    counts: { settled: 3, triggered: 3, 'net_r:wins': 2, 'net_r:losses': 1 },
    metrics: {
      win_rate_net_r: { value: 2 / 3, n: 3 },
      avg_net_r: { value: 0.5, n: 3 },
      total_net_r: { value: 1.5, n: 3 },
      payoff_net_r: { value: 1.2, n: 3 },
      profit_factor_net_r: { value: 2.4, n: 3 },
      max_drawdown_net_r: { value: 0.8, n: 3 },
      avg_bars_held: { value: 4, n: 3 },
      avg_wait_bars: { value: 1, n: 3 },
    },
    net_r_histogram: { '<-1': 0, '[-1, 0)': 1, '[0, 1)': 2, '[1, 2)': 0, '>=2': 0 },
    gross_r_histogram: {},
    mfe_r_histogram: {},
    mae_r_histogram: {},
  }
}

function result(overrides = {}) {
  return {
    snapshot_id: 'snap',
    revision: 7,
    total: 3,
    raw_count: 4,
    scored: 3,
    unscored: 0,
    expires_at: '',
    items: [],
    next_cursor: null,
    overview: statistics(),
    groups: {
      score_band: [{ key: ['[60, 70)'], statistics: statistics() }],
      symbol: [{ key: ['RB0'], statistics: statistics() }],
      hour: [],
      exit_reason: [
        { key: ['stop'], statistics: { ...statistics(), count: 2, metrics: { ...statistics().metrics, avg_net_r: { value: -1.22, n: 2 } } } },
        { key: ['target_1r'], statistics: { ...statistics(), count: 1, metrics: { ...statistics().metrics, avg_net_r: { value: 0.88, n: 1 } } } },
      ],
    },
    equity: [
      { event_id: 1, exit_ts: '2026-11-01 10:10:00', gross_amount: 100, net_amount: 90, gross_r: 1, net_r: 0.9 },
      { event_id: 2, exit_ts: '2026-11-01 11:10:00', gross_amount: 0, net_amount: -20, gross_r: 0, net_r: -0.2 },
    ],
    ...overrides,
  }
}

async function render(store) {
  const { descriptor } = parse(fs.readFileSync('src/components/review/ReviewOverview.vue', 'utf8'))
  const source = compileScript(descriptor, { id: 'review-overview', inlineTemplate: true }).content
  const component = evaluate('', {
    vue,
    'naive-ui': new Proxy({}, { get: () => Pass }),
    '../../stores/publishedReview': { usePublishedReviewStore: () => store },
    '../../stores/reviewInstances': { useReviewInstancesStore: () => ({
      perspective: '', overviews: {}, instanceOrder: [], summary: null, setPerspective() {}, async loadSummary() {},
    }) },
    '../../utils/instanceTrace': evaluate('src/utils/instanceTrace.ts', { './format': format }),
    '../../services/api': { api: { reviewAggregate: async () => ({ groups: [] }) } },
    '../../utils/format': format,
    '../../utils/reviewGroups': reviewGroups,
    './ReviewKpiCards.vue': Noop,
    './ReviewEquityChart.vue': Noop,
    './ReviewGroupTable.vue': Noop,
  }, source).default
  const app = vue.createSSRApp(component)
  app.config.warnHandler = () => {}
  return (await renderToString(app)).replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ')
}

function store(overrides = {}) {
  return {
    result: result(),
    groups: result().groups,
    metadata: { coverage: { published_signals: 3, source_signals: 5 }, cost_version: 'cost-v1', exit_reasons: { stop: '止损' }, terminal_reasons: {}, jobs: [] },
    browserLoading: false,
    browserError: '',
    currentSnapshotId: 'snap',
    loadReviewPage() {},
    ...overrides,
  }
}

test('overview renders distribution and ordered groups', async () => {
  const text = await render(store())
  assert.match(text, /出场结构/)
  assert.match(text, /1R 止盈/)
  assert.match(text, /初始止损 2 -1\.22R.*1R 止盈 1 \+0\.88R/)
  assert.match(text, /多维归因透视/)
})

test('overview renders empty state without a snapshot and keeps the error visible', async () => {
  const empty = await render(store({ result: null, groups: {}, currentSnapshotId: '', browserError: '复盘快照过期' }))
  assert.match(empty, /复盘快照过期/)
  assert.match(empty, /尚未生成复盘数据/)
  assert.match(empty, /暂无已结算样本/)
})

test('overview falls back to net R distribution when exit groups are missing', async () => {
  const base = result()
  base.groups = { ...base.groups, exit_reason: [] }
  const text = await render(store({ result: base, groups: base.groups }))
  assert.match(text, /净R分布/)
  assert.doesNotMatch(text, /出场结构/)
})

test('overview explains a negative expectancy with the breakeven win rate', async () => {
  const negative = result()
  negative.overview = {
    ...statistics(),
    metrics: {
      ...statistics().metrics,
      avg_net_r: { value: -0.26, n: 2539 },
      win_rate_net_r: { value: 0.393, n: 2539 },
      payoff_net_r: { value: 0.85, n: 2539 },
    },
  }
  const text = await render(store({ result: negative, groups: negative.groups }))
  assert.match(text, /固定1R止盈上限/)
  assert.match(text, /负期望/)
  assert.match(text, /39\.3%/)
  assert.match(text, /54\.1%/)
})
