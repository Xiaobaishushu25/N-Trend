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
const trace = evaluate('src/utils/instanceTrace.ts', { './format': format })
const filters = evaluate('src/utils/reviewFilters.ts')
const presentation = evaluate('src/utils/reviewPresentation.ts', { './reviewFilters': filters })
const quality = evaluate('src/utils/signalQuality.ts')
const Pass = vue.defineComponent({ inheritAttrs: false, setup: (_, { slots }) => () => vue.h('div', [slots.header?.(), slots.default?.(), slots['header-extra']?.(), slots.footer?.(), slots.extra?.()].filter(Boolean)) })
const Noop = vue.defineComponent({ render: () => null })

async function render(file, props, mocks, id) {
  const { descriptor } = parse(fs.readFileSync(file, 'utf8'))
  const source = compileScript(descriptor, { id, inlineTemplate: true }).content
  const component = evaluate('', { vue, ...mocks }, source).default
  const app = vue.createSSRApp(component, props)
  app.config.warnHandler = () => {}
  return (await renderToString(app)).replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ')
}

const summary = {
  event_id: 7057, result_version: 'v1', family_id: 7057, family_size: 1, symbol: 'RB0', direction: 'up',
  level: 'fine', grade: 'A级', warning_ts: '2026-11-01 10:00:00', entry_ts: '2026-11-01 10:05:00', exit_ts: '2026-11-01 11:00:00',
  state: 'closed', exit_reason: 'target_1r', terminal_reason: null, scores: { old: 3.2, quality_v2: 78, a_score: 80, b_score: 75 },
  score_status: 'ok', score_explanations: ['B段回撤偏深'], plan: { entry: 100, stop: 90, reference_target: 120, risk: 10, rr: 2 },
  entry_price: 100, exit_price: 112, mfe: null, mae: null, risk_points: 10, risk_amount: 100,
  gross_amount: 120, net_amount: 110, gross_r: 1.2, net_r: 1.1, mfe_r: 1.4, mae_r: -0.2,
  bars_held: 5, wait_bars: 1, coverage: [], diagnostics: {},
}
const instance = (id, name, strategy, status, changes = {}) => ({
  instance_id: id, instance_name: name, strategy_id: strategy, strategy_version: '1', status,
  reason_code: '', reason_text: '', reason_source: 'condition', event_id: 7057, symbol: 'RB0', direction: 'up',
  condition_id: 'c1', condition_state: 'Closed', opened_at: '2026-11-01 10:05:00', closed_at: '2026-11-01 11:00:00',
  entry_price: 100, exit_price: 112, volume: 1, r_multiple: 1.1, pnl_amount: 110, pnl_points: 120,
  bars_held: 5, exit_reason: 'target_1r', mfe_r: 1.4, mae_r: -0.2, trade_count: 1,
  timeline: [{ stage: 'signal', at: '2026-11-01 10:00:00', title: '信号预警', detail: 'RB0 做多', tone: 'info' }],
  evidence: { condition_state: 'Closed', trade_id: 't1', nested: { a: 1 } },
  ...changes,
})

test('instance timeline renders stage labels, times and details', async () => {
  const text = await render('src/components/review/ReviewInstanceTimeline.vue', {
    nodes: [
      { stage: 'fill', at: '2026-11-01 10:05:00', title: '成交', detail: '成交 100 · 1 手', tone: 'info' },
      { stage: 'exit', at: '2026-11-01 11:00:00', title: '平仓', detail: 'target_1r · 净 +1.10R', tone: 'up' },
    ],
  }, { '../../utils/instanceTrace': trace }, 'instance-timeline')
  assert.match(text, /成交/)
  assert.match(text, /平仓/)
  assert.match(text, /\+1\.10R/)
  assert.match(text, /2026-11-01 11:00:00/)
})

test('instance panel shows status banner, inferred badge and comparison rows', async () => {
  const text = await render('src/components/review/ReviewInstancePanel.vue', {
    trace: {
      event_id: 7057, warning_ts: '', symbol: 'RB0', direction: 'up', generated_at: '2026-11-01 12:00:00', available: true,
      instances: [
        instance('default', '默认实例', 'n_pattern', 'opened'),
        instance('b', 'P2 组合', 'p2_v1', 'rejected', { reason_code: 'score_below_min', reason_source: 'decision', r_multiple: null, pnl_amount: null }),
        instance('c', 'P3 组合', 'p3_v1', 'not_routed', { reason_code: 'not_routed_before_execution', reason_source: 'inferred', r_multiple: null }),
      ],
    },
    loading: false,
    error: '',
  }, {
    'naive-ui': new Proxy({}, { get: () => Pass }),
    '@vicons/tabler': {},
    '../../utils/instanceTrace': trace,
    '../../utils/format': format,
    './ReviewInstanceTimeline.vue': Noop,
  }, 'instance-panel')
  assert.match(text, /3 个实例 · 1 个有交易/)
  assert.match(text, /实例结果为账户实际成交/)
  assert.match(text, /已开仓 1/)
  assert.match(text, /未通过\/失效 1/)
  assert.match(text, /未参与 1/)
  assert.match(text, /评分低于门槛/)
  assert.match(text, /推断/)
  assert.match(text, /实例对照/)
  assert.match(text, /原因证据/)
})

test('detail drawer separates simulation, instance, scores and cost tabs', async () => {
  const detailRef = vue.ref(null)
  const text = await render('src/components/review/ReviewDetailDrawer.vue', { show: true, summary }, {
    'naive-ui': new Proxy({}, { get: () => Pass }),
    '@vicons/tabler': {},
    '../../utils/useReviewDetail': { useReviewDetail: () => ({ detail: detailRef, loading: vue.ref(false), error: vue.ref(''), load: async () => null, cancel: () => {} }) },
    '../../stores/reviewInstances': { useReviewInstancesStore: () => ({ details: {}, detailLoading: {}, detailError: '', loadDetail: async () => {} }) },
    '../../utils/signalQuality': quality,
    '../../utils/reviewFilters': filters,
    '../../utils/reviewPresentation': presentation,
    '../../utils/format': format,
    '../../utils/instanceTrace': trace,
    '../ContinuationBadge.vue': Noop,
    '../EnergyRegimeBadge.vue': Noop,
    './ReviewInstancePanel.vue': Noop,
  }, 'detail-drawer')
  assert.match(text, /RB0/)
  assert.match(text, /做多/)
  assert.match(text, /7057/)
  assert.match(text, /生命周期/)
  assert.match(text, /实例表现/)
  assert.match(text, /评分状态：评分可用/)
  assert.match(text, /成本版本/)
  assert.match(text, /固定一手、固定 1R 止盈、5 分钟回放/)
  assert.match(text, /复盘K线/)
})

test('detail drawer opens with the unsettled state without pretending a fill', async () => {
  const detailRef = vue.ref(null)
  const text = await render('src/components/review/ReviewDetailDrawer.vue', {
    show: true,
    summary: { ...summary, state: 'expired', entry_ts: null, exit_ts: null, exit_reason: null, terminal_reason: 'untriggered', net_r: null, net_amount: null },
  }, {
    'naive-ui': new Proxy({}, { get: () => Pass }),
    '@vicons/tabler': {},
    '../../utils/useReviewDetail': { useReviewDetail: () => ({ detail: detailRef, loading: vue.ref(false), error: vue.ref(''), load: async () => null, cancel: () => {} }) },
    '../../stores/reviewInstances': { useReviewInstancesStore: () => ({ details: {}, detailLoading: {}, detailError: '', loadDetail: async () => {} }) },
    '../../utils/signalQuality': quality,
    '../../utils/reviewFilters': filters,
    '../../utils/reviewPresentation': presentation,
    '../../utils/format': format,
    '../../utils/instanceTrace': trace,
    '../ContinuationBadge.vue': Noop,
    '../EnergyRegimeBadge.vue': Noop,
    './ReviewInstancePanel.vue': Noop,
  }, 'detail-drawer-expired')
  assert.match(text, /未触发/)
  assert.match(text, /暂无复盘生命周期记录/)
})
test('instance panel degrades when the server has no instance manager', async () => {
  const text = await render('src/components/review/ReviewInstancePanel.vue', {
    trace: { event_id: 1, warning_ts: '', symbol: 'RB0', direction: 'up', generated_at: '', available: false, instances: [] },
    loading: false,
    error: '',
  }, {
    'naive-ui': new Proxy({}, { get: () => Pass }),
    '@vicons/tabler': {},
    '../../utils/instanceTrace': trace,
    '../../utils/format': format,
    './ReviewInstanceTimeline.vue': Noop,
  }, 'instance-panel-unavailable')
  assert.match(text, /服务端未启用策略实例/)
  assert.match(text, /复盘模拟结果仍可在「生命周期」页签查看/)
})
