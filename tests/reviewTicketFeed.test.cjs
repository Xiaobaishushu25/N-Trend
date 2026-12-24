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
const Pass = vue.defineComponent({
  inheritAttrs: false,
  setup: (_, { slots }) => () => vue.h('div', null, [slots.header?.(), slots.default?.(), slots.footer?.(), slots.extra?.()].flat().filter(Boolean)),
})
const Table = vue.defineComponent({
  props: { columns: Array, data: Array },
  setup: (props, { slots }) => () => vue.h('div', null, [
    ...props.columns.map((column) => vue.h('div', null, typeof column.title === 'function' ? column.title() : column.title)),
    ...props.data.flatMap((row) => props.columns.map((column) => vue.h('div', null, column.render ? column.render(row) : ''))),
    slots.empty?.(),
  ].filter(Boolean)),
})
const Pagination = vue.defineComponent({
  props: { pageSize: Number, pageSizes: Array },
  setup: (props) => () => vue.h('div', [
    `page-size=${props.pageSize}`,
    `sizes=${(props.pageSizes ?? []).join(',')}`,
  ]),
})
const Empty = vue.defineComponent({
  inheritAttrs: false,
  props: { description: String },
  setup: (props, { slots }) => () => vue.h('div', [props.description, slots.extra?.()]),
})
const Select = vue.defineComponent({
  props: { placeholder: String, options: Array, multiple: Boolean },
  setup: props => () => vue.h('div', null, [
    props.placeholder, props.multiple ? 'multiple' : 'single',
    ...(props.options || []).map(option => option.label),
  ]),
})
const Naive = new Proxy({}, {
  get: (_target, key) => key === 'NSelect' ? Select : key === 'NDataTable' ? Table : key === 'NPagination' ? Pagination : key === 'NEmpty' ? Empty : Pass,
})
const Noop = vue.defineComponent({ render: () => null })

async function render(file, props, mocks, id) {
  const { descriptor } = parse(fs.readFileSync(file, 'utf8'))
  const source = compileScript(descriptor, { id, inlineTemplate: true }).content
  const component = evaluate('', { vue, ...mocks }, source).default
  const app = vue.createSSRApp(component, props)
  app.config.warnHandler = () => {}
  return (await renderToString(app)).replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ')
}

const row = {
  event_id: 7057, result_version: 'v1', family_id: 7057, family_size: 1, symbol: 'RB0', direction: 'up',
  level: 'fine', grade: 'A级', warning_ts: '2026-11-01 10:00:00', entry_ts: '2026-11-01 10:05:00', exit_ts: '2026-11-01 11:00:00',
  state: 'closed', exit_reason: 'target_1r', terminal_reason: null, scores: { old: 3.2, quality_v2: 78 },
  score_status: 'ok', score_explanations: [], plan: { entry: 100, stop: 90, reference_target: 120, risk: 10, rr: 2 },
  entry_price: 100, exit_price: 112, mfe: null, mae: null, risk_points: 10, risk_amount: 100,
  gross_amount: 120, net_amount: 110, gross_r: 1.2, net_r: 1.1, mfe_r: 1.4, mae_r: -0.2,
  bars_held: 5, wait_bars: 1, coverage: [], diagnostics: {},
}

function publishedStore(rows) {
  return {
    browserFilters: { states: rows.length ? ['closed'] : [], qualityMetric: 'quality_v2', exitReasons: [], instanceTriggered: false },
    browserRows: rows, browserTotal: rows.length, browserLoading: false,
    browserScored: rows.length, browserUnscored: 0, browserError: '',
    metadata: {
      coverage: { published_signals: rows.length, source_signals: rows.length },
      exit_reasons: { target_1r: '止盈 1R' },
      terminal_reasons: {},
      jobs: [],
    },
    overview: {
      metrics: {
        win_rate_net_r: { value: 1 }, total_net_r: { value: 1.1 }, total_net_amount: { value: 110 },
        payoff_net_r: { value: 2 }, avg_bars_held: { value: 5 },
      },
      counts: { settled: 1, open: 0, pending: 0 },
    },
    currentSnapshotId: 'snap', browserPage: 1, browserPageSize: 100, displayLots: 1, query: {},
    loadReviewPage: async () => {},
    updateBrowserFilterDraft() {},
  }
}

const ticketMocks = (store) => ({
  'naive-ui': Naive,
  '@vicons/tabler': {},
  '../../services/api': { api: { reviewItems: async () => ({ items: [], next_cursor: null }) } },
  '../../stores/publishedReview': { usePublishedReviewStore: () => store },
  '../../stores/reviewInstances': {
    useReviewInstancesStore: () => ({
      instanceOrder: [],
      knownInstances: [{ instance_id: 'paper', instance_name: '模拟实例', strategy_id: 'p2' }],
      briefs: {}, briefsLoading: false, briefsAvailable: true,
      loadBriefs() {}, setInstanceOrder() {}, resetInstanceOrder() {},
    }),
  },
  '../../stores/symbols': { useSymbolsStore: () => ({ symbols: [{ code: 'RB0', name: '螺纹钢' }], load: async () => {} }) },
  '../../utils/format': format,
  '../../utils/reviewPresentation': presentation,
  '../../utils/reviewFilters': filters,
  '../../utils/openReviewChartWindow': { openReviewChartWindow: async () => {} },
  '../../utils/notify': { notify: { success() {}, error() {}, warning() {} } },
  './ReviewDetailDrawer.vue': Noop,
  '../../utils/instanceTrace': trace,
  '../../utils/symbolName': evaluate('src/utils/symbolName.ts'),
  '../../utils/continuation': evaluate('src/utils/continuation.ts'),
  '../ContinuationBadge.vue': Noop,
  '../EnergyRegimeBadge.vue': Noop,
  './ContinuationSummary.vue': Noop,
  './ReviewInstanceSummaryCards.vue': Noop,
  './ReviewInstanceBadge.vue': Noop,
})

test('signal table renders the full lifecycle, net result and 50/100/150 pagination', async () => {
  const text = await render('src/components/review/ReviewSignalTable.vue', {}, ticketMocks(publishedStore([row])), 'signal-table')
  for (const value of [
    'RB0', '止盈 1R', '100 / 90 / 112', '+1.10R', '¥110',
    '基准净额', '点击任意行打开右侧生命周期与成本拆解抽屉',
    'page-size=100', 'sizes=50,100,150',
    '触发来源(多选)', 'multiple', '基准回放触发', '模拟实例 (p2)',
  ]) {
    assert.ok(text.includes(value), value)
  }
  assert.ok(!text.includes('未触发·过滤'), '旧阶段按钮不应再出现')
})

test('signal table keeps an explicit empty state for an empty snapshot', async () => {
  const text = await render('src/components/review/ReviewSignalTable.vue', {}, ticketMocks(publishedStore([])), 'signal-table-empty')
  assert.match(text, /尚无已发布复盘结果/)
  assert.match(text, /sizes=50,100,150/)
})

const aggregate = (id, name, strategy, changes = {}) => ({
  instance_id: id, instance_name: name, strategy_id: strategy,
  total: 10, opened: 4, holding: 1, conditional: 2, rejected: 2, expired: 1, not_routed: 0, unknown: 0,
  opened_rate: 0.5, win_rate: 0.6, avg_r: 0.4, total_r: 1.6,
  reason_counts: { opened: 5, filtered_net_rr_plan: 2, risk_budget_exceeded: 1 }, ...changes,
})

test('instance summary cards show aggregate performance and top rejection reasons', async () => {
  const text = await render('src/components/review/ReviewInstanceSummaryCards.vue', {
    instances: [aggregate('default', '默认实例', 'n_pattern'), aggregate('p3', 'P3 实例', 'n_p3', { reason_counts: { opened: 3, atr_out_of_range: 2 } })],
    totalSignals: 10, scope: 'page', loading: false, available: true, error: '', generatedAt: '2026-11-01 12:00:00', selected: '',
  }, {
    'naive-ui': Naive, '../../utils/instanceTrace': trace, '../../utils/format': format,
    '../../stores/publishedReview': { usePublishedReviewStore: () => publishedStore([]) },
  }, 'instance-summary')
  for (const value of ['实例表现', '当前页 10 个信号', '默认实例', '开仓率', '50.0%', '胜率', '+1.60R', '净盈亏比不足', 'ATR 不在区间', '拒/失 3']) {
    assert.ok(text.includes(value), value)
  }
})
