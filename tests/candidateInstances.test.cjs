const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')

function setup({ p3V4 = false, p4V5 = false } = {}) {
  const preset = { label: 'P2', definition: { strategy_id: 'n_p2', code_version: '1', revision: '1', exit_policy: 'p2_fixed_exit_v1', sizing_policy: 'candidate_one_lot_v1', parameters: { fees: { id: 'frozen' }, calendar: { id: 'frozen-calendar' } } } }
  const p2v2Preset = { label: 'P2 V2', definition: { strategy_id: 'n_p2', code_version: '2', revision: '1', exit_policy: 'p2_fixed_exit_v1', sizing_policy: 'candidate_one_lot_v1', parameters: { fees: { id: 'frozen' }, calendar: { id: 'frozen-calendar' } } } }
  const p3Preset = { label: p3V4 ? 'P3 V4' : 'P3', definition: { strategy_id: 'n_p3_v1', code_version: p3V4 ? '4' : '3', revision: '1', exit_policy: 'p3_exit_v1', sizing_policy: 'risk_budget_v1', parameters: { fees: { id: 'p3-fees' }, calendar: { id: 'p3-calendar' }, risk_budget_yuan: 600, max_lots: p3V4 ? 1 : 2, exit_mode: 'fixed_s1', min_net_rr: 1, entry_cutoffs: {} } } }
  const p4Preset = { label: 'P4 V3', definition: { strategy_id: 'n_p4_v1', code_version: '3', revision: '1', exit_policy: 'p4_fixed_s1_ak_exit_v1', sizing_policy: 'p4_risk_budget_v1', parameters: { fees: { id: 'p4-fees' }, calendar: { id: 'p4-calendar' }, risk_budget_yuan: 600, max_lots: 1, min_v3_clean: 38, min_net_rr: 0.6, max_target_atr: 3.5, no_follow_stop_r: -0.6, entry_cutoffs: {} } } }
  const p4New = { id: 'n_p4_v1', label: 'P4 V5', definition: { strategy_id: 'n_p4_v1', code_version: '5', revision: '1', exit_policy: 'n_exit_v1', sizing_policy: 'fixed_v1', parameters: null } }
  const p4Presets = p4V5 ? [p4New, { ...p4Preset, id: 'n_p4_v3' }] : [p4Preset]
  const calls = []
  const trader = { instanceCatalog: { instances: [], modules: { presets: [preset, p2v2Preset, p3Preset, ...p4Presets] } }, selectedInstanceId: 'default',
    async loadInstances() {}, async selectInstance(id) { this.selectedInstanceId = id } }
  const context = { exports: {}, Date, console, crypto: { randomUUID: () => 'fixture' }, defineEmits: () => () => {},
    require(name) {
      if (name === 'vue') return { ref: value => ({ value }), computed: getter => ({ get value() { return typeof getter === 'function' ? getter() : getter.get() }, set value(v) { getter.set(v) } }), watch() {}, onMounted() {}, onBeforeUnmount() {} }
      if (name === '../stores/liveTrader') return { useLiveTraderStore: () => trader }
      if (name === '../services/api') return { api: { async traderInstanceRequest(...args) { calls.push(args); return { instance_id: 'created' } } } }
      if (name === './SimnowLoginFields.vue') return {}
      if (name === '../utils/simnow') return { emptySimnowLogin: () => ({}), ctpConnectionLabel: () => '' }
      if (name === '../utils/contextMenu') return { openContextMenu: () => {} }
      if (name === 'sortablejs' || name === '../utils/marketFeed' || name === '../utils/confirm' || name === '../utils/sortableDom') return {}
      if (name === 'naive-ui') return { useMessage: () => ({ error: () => {}, success: () => {}, warning: () => {} }) }
      throw Error(name)
    } }
  const source = fs.readFileSync('src/components/TraderInstancesPanel.vue', 'utf8').match(/<script setup lang="ts">([\s\S]*?)<\/script>/)[1]
  const compiled = ts.transpileModule(source + '\nexport { zoneWeekendExit, zoneHolidayExit, applyPreset, strategy, parameters, config, createPreset, contracts, create, kind, error, dialog, dialogError, formatErrorMessage, p3ExitMode, p3Budget, p3MaxLots, p3MinNetRr, onStrategyVersionChanged, isP4V3, p4MinV3Clean, p4MaxTargetAtr, p4NoFollowStopR, p4S1LockRatio, p4TrailActivateR, p4TrailDistanceR, openDelete, deleteInstance, deleteConfirmation };', { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } })
  vm.runInNewContext(compiled.outputText, context)
  return { ui: context.exports, trader, preset, p3Preset, calls }
}

test('P3 mode and budget controls edit frozen parameters without mutating the preset', () => {
  const { ui, p3Preset } = setup()
  ui.config.value = { mode: 'MonitorOnly', order_wait_seconds: 9 }
  ui.applyPreset('n_p3_v1')
  assert.equal(ui.strategy.value.exit_policy, 'p3_exit_v1')
  assert.equal(ui.strategy.value.sizing_policy, 'risk_budget_v1')
  assert.equal(ui.config.value.order_wait_seconds, 3)
  assert.equal(ui.config.value.mode, 'MonitorOnly')
  ui.p3ExitMode.value = 'hybrid_s1'; ui.p3Budget.value = 450; ui.p3MaxLots.value = 1; ui.p3MinNetRr.value = 0.8
  const params = JSON.parse(ui.parameters.value)
  assert.equal(params.exit_mode, 'hybrid_s1'); assert.equal(params.risk_budget_yuan, 450); assert.equal(params.max_lots, 1)
  assert.equal(params.min_net_rr, 0.8)
  assert.equal(p3Preset.definition.parameters.exit_mode, 'fixed_s1')
  assert.equal(p3Preset.definition.parameters.risk_budget_yuan, 600)
  assert.equal(p3Preset.definition.parameters.min_net_rr, 1)
})

test('P3 V4 creation uses the single-lot fixed-exit preset', async () => {
  const { ui, calls } = setup({ p3V4: true })
  ui.createPreset.value = 'n_p3_v1'
  ui.contracts.value = [{ symbol: 'pb2701', multiplier: '5', margin: '10', open: '3', close: '3', today: '3' }]
  await ui.create()
  assert.equal(calls.length, 1)
  const payload = calls[0][2]
  assert.equal(payload.strategy.strategy_id, 'n_p3_v1')
  assert.equal(payload.strategy.code_version, '4')
  assert.equal(payload.strategy.parameters.exit_mode, 'fixed_s1')
  assert.equal(payload.strategy.parameters.max_lots, 1)
  assert.equal(payload.strategy.parameters.risk_budget_yuan, 600)
  assert.equal(payload.strategy.parameters.min_net_rr, 1)
  assert.equal(payload.strategy.sizing_policy, 'risk_budget_v1')
  assert.equal(payload.config.order_wait_seconds, 3)
  assert.equal(payload.config.mode, 'SemiAuto')
})

test('switching a P3 instance to V4 locks the exit and lots while preserving its admission parameters', () => {
  const { ui } = setup()
  ui.config.value = { mode: 'MonitorOnly' }
  ui.applyPreset('n_p3_v1')
  ui.p3ExitMode.value = 'hybrid_s1'
  ui.p3MinNetRr.value = 0.1
  ui.p3Budget.value = 450
  ui.strategy.value.code_version = '4'
  ui.onStrategyVersionChanged()
  const parameters = JSON.parse(ui.parameters.value)
  assert.equal(parameters.exit_mode, 'fixed_s1')
  assert.equal(parameters.max_lots, 1)
  assert.equal(parameters.min_net_rr, 0.1)
  assert.equal(parameters.risk_budget_yuan, 450)
})

test('zone preset clears inherited stop filters and keeps calendar exits independent', () => {
  const { ui, trader } = setup()
  trader.instanceCatalog.modules.presets.push({ id: 'key_zone', definition: {
    strategy_id: 'key_zone', parameters: { flat_before_weekend: false, flat_before_holiday: false },
  } })
  ui.config.value = { mode: 'MonitorOnly', min_entry_risk_ticks: 10 }
  ui.applyPreset('key_zone')
  assert.equal(ui.config.value.min_entry_risk_ticks, 0)
  assert.equal(ui.zoneWeekendExit.value, false)
  ui.zoneHolidayExit.value = true
  assert.equal(ui.zoneWeekendExit.value, false)
  assert.equal(ui.zoneHolidayExit.value, true)
  ui.parameters.value = 'null'
  assert.equal(ui.zoneWeekendExit.value, true)
  ui.zoneWeekendExit.value = false
  assert.equal(ui.zoneHolidayExit.value, true)
})

test('P2 preset pairs its modules, preserves mode, and copies frozen parameters', () => {
  const { ui, preset } = setup()
  ui.config.value = { mode: 'MonitorOnly', slippage_ticks: 2, min_entry_risk_ticks: 0, default_large_volume: 8, default_small_volume: 4 }
  ui.applyPreset('n_p2')
  assert.equal(ui.strategy.value.exit_policy, 'p2_fixed_exit_v1')
  assert.equal(ui.strategy.value.sizing_policy, 'candidate_one_lot_v1')
  assert.equal(ui.config.value.mode, 'MonitorOnly')
  assert.equal(ui.config.value.min_entry_risk_ticks, 0)
  assert.equal(ui.config.value.default_large_volume, 1)
  ui.strategy.value.parameters.fees.id = 'edited'
  assert.equal(preset.definition.parameters.fees.id, 'frozen')
  ui.applyPreset('n_pattern')
  assert.equal(ui.strategy.value.exit_policy, 'n_exit_v1')
  assert.equal(ui.strategy.value.sizing_policy, 'n_score_v1')
})

test('creation sends a paired P2 definition and a conservative execution configuration', async () => {
  const { ui, calls, trader } = setup()
  ui.createPreset.value = 'n_p2'
  ui.contracts.value = [{ symbol: 'pb2611', multiplier: '5', margin: '10', open: '3', close: '3', today: '3' }]
  await ui.create()
  assert.equal(ui.error.value, '')
  assert.equal(calls.length, 1)
  const payload = calls[0][2]
  assert.equal(payload.strategy.strategy_id, 'n_p2')
  assert.equal(payload.config.mode, 'SemiAuto')
  assert.equal(payload.config.min_entry_risk_ticks, 0)
  assert.equal(payload.config.entry_offset_ticks, 0)
  assert.equal(payload.config.exit_offset_ticks, 0)
  assert.equal(payload.account.config.contracts.PB2611.open_fee_per_lot, 3)
  assert.equal(trader.selectedInstanceId, 'created')
})

test('creation with P2 V2 preset sets code_version 2 while P2 v1 remains code_version 1', async () => {
  const { ui, calls } = setup()
  ui.createPreset.value = 'n_p2_v2'
  ui.contracts.value = [{ symbol: 'pb2611', multiplier: '5', margin: '10', open: '3', close: '3', today: '3' }]
  await ui.create()
  assert.equal(calls.length, 1)
  const payload = calls[0][2]
  assert.equal(payload.strategy.strategy_id, 'n_p2')
  assert.equal(payload.strategy.code_version, '2')
  assert.equal(payload.strategy.exit_policy, 'p2_fixed_exit_v1')
  assert.equal(payload.strategy.sizing_policy, 'candidate_one_lot_v1')
})

test('creation failure scopes error to dialogError and provides friendly 422 explanation without polluting main panel error', async () => {
  const { ui } = setup()
  ui.kind.value = 'paper'
  ui.contracts.value = [{ symbol: '', multiplier: '', margin: '', open: '', close: '', today: '' }]
  await ui.create()
  assert.equal(ui.error.value, '', 'main panel error should remain empty')
  assert.match(ui.dialogError.value, /请完整填写每个合约/)

  // Verify 422 friendly formatting
  const formatted422 = ui.formatErrorMessage('服务端返回错误状态码: 422 Unprocessable Entity')
  assert.match(formatted422, /422 Unprocessable Entity/)
  assert.match(formatted422, /BrokerID/)
})

test('deletion requires a paused instance and exact name, then returns to default', async () => {
  const { ui, trader, calls } = setup()
  trader.instanceCatalog.default_instance_id = 'default'
  trader.instanceCatalog.instances = [{
    instance: { id: 'b5', name: '六品种', account_id: 'account-b5' },
    account: { id: 'account-b5', name: '六品种', kind: 'ctp' },
    paused: false,
  }]
  trader.selectedInstanceId = 'b5'
  ui.openDelete()
  assert.equal(ui.dialog.value, null)
  trader.instanceCatalog.instances[0].paused = true
  ui.openDelete()
  assert.equal(ui.dialog.value, 'delete')
  ui.deleteConfirmation.value = '错误名称'
  await ui.deleteInstance()
  assert.equal(calls.length, 0)
  ui.deleteConfirmation.value = '六品种'
  await ui.deleteInstance()
  assert.equal(calls[0][0], 'action')
  assert.equal(calls[0][1], 'b5')
  assert.equal(calls[0][2].action, 'delete')
  assert.equal(trader.selectedInstanceId, 'default')
  assert.equal(ui.dialog.value, null)
})

test('P4 V5 stays in P4, switches back to V3 and leaves original N on v1', async () => {
  const { ui, trader, calls } = setup({ p4V5: true })
  trader.instanceCatalog.default_instance_id = 'default'
  trader.instanceCatalog.instances.push({ instance: { id: 'default' }, config: { mode: 'FullAuto', entry_wait_seconds: 7 } })
  ui.config.value = { mode: 'MonitorOnly', quote_source: 'ctp' }
  ui.applyPreset('n_p4_v3')
  ui.strategy.value.code_version = '5'
  ui.onStrategyVersionChanged()
  assert.equal(ui.strategy.value.strategy_id, 'n_p4_v1')
  assert.equal(ui.strategy.value.code_version, '5')
  assert.equal(ui.strategy.value.exit_policy, 'n_exit_v1')
  assert.equal(ui.strategy.value.sizing_policy, 'fixed_v1')
  assert.equal(ui.parameters.value, 'null')
  assert.equal(ui.config.value.entry_wait_seconds, 7)
  assert.equal(ui.config.value.mode, 'MonitorOnly')
  ui.strategy.value.code_version = '3'
  ui.onStrategyVersionChanged()
  assert.equal(ui.strategy.value.exit_policy, 'p4_fixed_s1_ak_exit_v1')
  assert.equal(ui.strategy.value.sizing_policy, 'p4_risk_budget_v1')
  assert.equal(JSON.parse(ui.parameters.value).max_lots, 1)
  ui.applyPreset('n_pattern')
  assert.equal(ui.strategy.value.code_version, '1')
  assert.equal(ui.strategy.value.sizing_policy, 'n_score_v1')
  ui.createPreset.value = 'n_p4_v1'
  ui.contracts.value = [{ symbol: 'bu2701', multiplier: '10', margin: '10', open: '3', close: '3', today: '3' }]
  await ui.create()
  assert.equal(calls[0][2].strategy.code_version, '5')
  assert.equal(calls[0][2].copy_from, 'default')
  assert.equal(calls[0][2].config, undefined)
})

test('P4 V3 creation and version switching pair the native S1 and AK exit', async () => {
  const { ui, calls } = setup()
  ui.config.value = { mode: 'MonitorOnly', order_wait_seconds: 9 }
  ui.applyPreset('n_p4_v1')
  assert.equal(ui.strategy.value.exit_policy, 'p4_fixed_s1_ak_exit_v1')
  assert.equal(ui.strategy.value.sizing_policy, 'p4_risk_budget_v1')
  assert.equal(ui.config.value.order_wait_seconds, 3)
  assert.equal(ui.isP4V3.value, true)
  ui.strategy.value.code_version = '2'
  ui.onStrategyVersionChanged()
  assert.equal(ui.strategy.value.exit_policy, 'p4_exit_v1')
  ui.p4MinV3Clean.value = 40
  ui.p4MaxTargetAtr.value = 3.2
  ui.p4NoFollowStopR.value = -0.55
  ui.p4S1LockRatio.value = 0.75
  ui.p4TrailActivateR.value = 2.0
  ui.p4TrailDistanceR.value = 0.9
  ui.strategy.value.code_version = '3'
  ui.onStrategyVersionChanged()
  assert.equal(ui.strategy.value.exit_policy, 'p4_fixed_s1_ak_exit_v1')
  const params = JSON.parse(ui.parameters.value)
  assert.equal(params.min_v3_clean, 40)
  assert.equal(params.min_net_rr, 0.6)
  assert.equal(params.max_target_atr, 3.2)
  assert.equal(params.no_follow_stop_r, -0.55)
  assert.equal(params.s1_lock_ratio, undefined)
  assert.equal(params.trail_activate_r, undefined)
  assert.equal(params.trail_distance_r, undefined)

  ui.createPreset.value = 'n_p4_v1'
  ui.contracts.value = [{ symbol: 'rb2701', multiplier: '10', margin: '10', open: '3', close: '3', today: '3' }]
  await ui.create()
  assert.equal(calls.length, 1)
  const payload = calls[0][2]
  assert.equal(payload.strategy.strategy_id, 'n_p4_v1')
  assert.equal(payload.strategy.code_version, '3')
  assert.equal(payload.strategy.exit_policy, 'p4_fixed_s1_ak_exit_v1')
  assert.equal(payload.strategy.sizing_policy, 'p4_risk_budget_v1')
  assert.equal(payload.strategy.parameters.min_v3_clean, 38)
  assert.equal(payload.strategy.parameters.min_net_rr, 0.6)
  assert.equal(payload.strategy.parameters.max_target_atr, 3.5)
  assert.equal(payload.strategy.parameters.no_follow_stop_r, -0.6)
  assert.equal(payload.strategy.parameters.s1_lock_ratio, undefined)
  assert.equal(payload.strategy.parameters.trail_activate_r, undefined)
  assert.equal(payload.strategy.parameters.trail_distance_r, undefined)
  assert.equal(payload.strategy.parameters.max_lots, 1)
  assert.equal(payload.config.order_wait_seconds, 3)
  assert.equal(payload.config.mode, 'SemiAuto')
})
