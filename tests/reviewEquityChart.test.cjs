const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')
const vue = require('vue')
const { parse, compileScript } = require('@vue/compiler-sfc')
const { renderToString } = require('@vue/server-renderer')

function evaluate(file) {
  const module = { exports: {} }
  const code = ts.transpileModule(fs.readFileSync(file, 'utf8'), { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, { module, exports: module.exports, console, require })
  return module.exports
}

const format = evaluate('src/utils/format.ts')
const equity = evaluate('src/utils/reviewEquity.ts')

function point(eventId, ts, netR, netAmount = netR * 100) {
  return {
    event_id: eventId,
    exit_ts: ts,
    gross_amount: netAmount,
    net_amount: netAmount,
    gross_r: netR,
    net_r: netR,
  }
}

async function render(points, selectNetR = false) {
  const { descriptor } = parse(fs.readFileSync('src/components/review/ReviewEquityChart.vue', 'utf8'))
  const source = compileScript(descriptor, { id: 'review-equity-chart', inlineTemplate: true }).content
  const module = { exports: {} }
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText
  vm.runInNewContext(code, {
    module,
    exports: module.exports,
    console,
    require: (name) => {
      if (name === 'vue') return vue
      if (name === '../../utils/format') return format
      if (name === '../../utils/reviewEquity') return equity
      return require(name)
    },
  })
  // Exercise the actual chart button before rendering the second view.
  const component = module.exports.default
  if (selectNetR) {
    const setup = component.setup
    component.setup = (props, context) => {
      const draw = setup(props, context)
      function findButton(node) {
        if (node?.type === 'button' && node.children === '净R曲线') return node
        if (Array.isArray(node?.children)) {
          for (const child of node.children) {
            const button = findButton(child)
            if (button) return button
          }
        }
      }
      return (...args) => {
        const button = findButton(draw(...args))
        assert.ok(button, '净R曲线 button')
        button.props.onClick()
        return draw(...args)
      }
    }
  }
  const app = vue.createSSRApp(component, { points })
  app.config.warnHandler = () => {}
  return (await renderToString(app)).replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ')
}

test('equity chart footer exposes peak, drawdown and an all-negative streak', async () => {
  const points = [
    point(1, '2026-11-02 10:00:00', -1),
    point(2, '2026-12-03 10:00:00', -3),
  ]
  const text = await render(points)
  assert.match(text, /累计盈亏曲线/)
  assert.match(text, /峰值/)
  assert.match(text, /当前/)
  assert.match(text, /最大回撤/)
  assert.match(text, /全程未回到 0 以上/)
  assert.match(text, /2 个月全部为负/)
  assert.match(text, /最差 12月 ¥-200/)
  assert.match(await render(points, true), /最差 12月 -2\.00R/)
  assert.match(text, /回撤/)
})

test('equity chart keeps the profit tone and no streak note when cumulative makes a new high', async () => {
  const points = [
    point(1, '2026-11-02 10:00:00', 1.2),
    point(2, '2026-12-03 10:00:00', 2.4),
  ]
  const text = await render(points)
  assert.match(text, /当前 ¥240/)
  assert.match(await render(points, true), /\+2\.40R/)
  assert.doesNotMatch(text, /全程未回到 0 以上/)
  assert.doesNotMatch(text, /个月全部为负/)
})
