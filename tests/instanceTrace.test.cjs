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
  vm.runInNewContext(code, { module, exports: module.exports, console, require: name => mocks[name] ?? require(name) })
  return module.exports
}

const format = evaluate('src/utils/format.ts')
const trace = evaluate('src/utils/instanceTrace.ts', { './format': format })

const brief = (instance_id, instance_name, strategy_id, status, changes = {}) => ({
  instance_id, instance_name, strategy_id, status, reason_code: '', r_multiple: null, opened_at: null, ...changes,
})

test('badge short names stay stable across strategy families', () => {
  assert.equal(trace.instanceShortLabel(brief('default', '默认实例', 'n_pattern', 'opened')), '默')
  assert.equal(trace.instanceShortLabel(brief('a', 'N 形态二号', 'n_pattern_v2', 'opened')), 'N')
  assert.equal(trace.instanceShortLabel(brief('b', 'P2 二十二品种', 'p2_v1', 'opened')), 'P2')
  assert.equal(trace.instanceShortLabel(brief('c', 'P3 v4', 'p3_v4', 'opened')), 'P3')
  assert.equal(trace.instanceShortLabel(brief('d', 'B5 六品种', 'b5_six', 'opened')), 'B5')
  assert.equal(trace.instanceShortLabel(brief('e', '自定义', 'custom', 'opened')), '自定')
})

test('status, reason and badge title carry enough context without opening the drawer', () => {
  assert.equal(trace.instanceStatus('holding').label, '持仓中')
  assert.equal(trace.instanceStatus('mystery').label, '未知')
  assert.equal(trace.instanceReasonLabel('score_below_min'), '评分低于门槛')
  assert.equal(trace.instanceReasonLabel('score_below_min', '评分 2.1'), '评分低于门槛（评分 2.1）')
  assert.equal(trace.instanceReasonLabel('brand_new_code'), 'brand_new_code')
  const title = trace.instanceBadgeTitle(brief('a', '默认实例', 'n_pattern', 'opened', {
    reason_code: 'not_routed_score_below_min', r_multiple: 1.2, opened_at: '2026-11-01 10:05:00',
  }))
  assert.match(title, /默认实例 · 已开仓/)
  assert.match(title, /\+1\.20R/)
  assert.match(title, /2026-11-01 10:05:00/)
})

test('summary counts traded instances and keeps an explicit, stable instance order', () => {
  const list = [
    brief('a', '未参与', 'n_pattern', 'not_routed'),
    brief('b', '已平仓', 'p2', 'opened'),
    brief('c', '持仓中', 'p3', 'holding'),
    brief('d', '条件中', 'b5', 'conditional', { reason_code: 'awaiting_fill' }),
  ]
  const summary = trace.instanceSummary(list)
  assert.equal(summary.total, 4)
  assert.equal(summary.traded, 2)
  assert.equal(summary.pending, 1)
  assert.equal(summary.fillPending, 1)
  assert.equal(summary.label, '2/4 成 · 1 待')
  assert.equal(
    trace.sortInstanceBriefs(list, ['d', 'c', 'b', 'a']).map((item) => item.instance_id).join(','),
    'd,c,b,a',
  )
  assert.equal(trace.instanceSummary([]).label, '—')
})

test('badge renders chips, overflow count and the unavailable fallback', async () => {
  const { descriptor } = parse(fs.readFileSync('src/components/review/ReviewInstanceBadge.vue', 'utf8'))
  const source = compileScript(descriptor, { id: 'instance-badge', inlineTemplate: true }).content
  const component = evaluate(
    '',
    {
      vue,
      '../../utils/instanceTrace': trace,
      '../../types/review': {},
      '../../stores/reviewInstances': { useReviewInstancesStore: () => ({ instanceOrder: [] }) },
    },
    source,
  ).default
  const render = async (props) => {
    const app = vue.createSSRApp(component, props)
    app.config.warnHandler = () => {}
    return (await renderToString(app)).replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ')
  }
  const many = [brief('default', '默认实例', 'n_pattern', 'opened'), brief('b', 'P2', 'p2', 'rejected'), brief('c', 'P3', 'p3', 'holding')]
  const text = await render({ briefs: many, available: true, max: 2 })
  assert.match(text, /默/)
  assert.match(text, /\+1/)
  assert.match(text, /2\/3成/)
  const pending = [brief('a', '默认', 'n_pattern', 'not_routed'), brief('b', 'P2', 'p2', 'conditional', { reason_code: 'awaiting_fill' })]
  const pendingText = await render({ briefs: pending, available: true, max: 8 })
  assert.match(pendingText, /0\/2成/)
  assert.match(pendingText, /1待/)
  const unavailable = await render({ briefs: [], available: false })
  assert.match(unavailable, /未启用/)
  const empty = await render({ briefs: [], available: true })
  assert.match(empty, /—/)
})

test('awaiting fill gets its own tone instead of generic conditional purple', () => {
  const fill = trace.instanceBadgeStyle(brief('a', 'P2', 'p2', 'conditional', { reason_code: 'awaiting_fill' }))
  const trigger = trace.instanceBadgeStyle(brief('b', 'P2', 'p2', 'conditional', { reason_code: 'awaiting_trigger' }))
  assert.equal(fill.color, '#b45309')
  assert.notEqual(fill.color, trigger.color)
})
