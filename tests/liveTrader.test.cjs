const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')

// Exercise the actual store with mocked native IPC; no Tauri or trading connection.
function setup(listenOverride, clock) {
  const timeModule = { exports: {}, Date, Intl, require: () => ({ calcTradeRecordPnlAmount: () => 0 }) }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/tradeTime.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, timeModule)
  const poolModule = { exports: {} }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/conditionPool.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, poolModule)
  const events = new Map()
  const api = { getTraderSnapshot: async () => snapshot() }
  const context = {
    exports: {}, Date: clock?.Date ?? Date, console,
    localStorage: { getItem: () => null },
    setInterval: clock?.setInterval ?? (() => 1), clearInterval: () => {},
    require(name) {
      if (name === 'pinia') return { defineStore: (_, options) => () => {
        const store = options.state()
        for (const [key, action] of Object.entries(options.actions)) store[key] = action.bind(store)
        for (const [key, getter] of Object.entries(options.getters)) {
          Object.defineProperty(store, key, { get: () => getter.call(store, store) })
        }
        return store
      } }
      if (name === '@tauri-apps/api/event') return { listen: listenOverride || (async (name, handler) => {
        if (!/^[a-zA-Z0-9_:/-]+$/.test(name)) throw Error('Illegal Tauri event name')
        events.set(name, handler)
        return () => events.delete(name)
      }) }
      if (name === '../services/api') return { api }
      if (name === '../utils/notify') return { notify: { success() {}, error() {} } }
      if (name === '../utils/tradingHours') return { isMarketTradingWindow: () => clock?.trading ?? true }
      if (name === '../utils/conditionPool') return poolModule.exports
      if (name === '../utils/tradeTime') return timeModule.exports
      if (name === '../utils/multipliers') return {
        DEFAULT_MULTIPLIERS: { PB: 5 }, getSymbolPrefix: (s) => s.match(/^[a-z]+/i)?.[0].toUpperCase(),
      }
      throw Error(`Unexpected module ${name}`)
    },
  }
  const source = fs.readFileSync('src/stores/liveTrader.ts', 'utf8')
  const compiled = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } })
  vm.runInNewContext(compiled.outputText, context)
  return { store: context.exports.useLiveTraderStore(), events, api, pool: poolModule.exports, time: timeModule.exports }
}

function snapshot() {
  return { source: 'server', bridge_online: true, health: { ready: true, healthy: true },
    account: { balance: 1000 }, broker_positions: [] }
}

test('scoped heartbeats prevent redundant HTTP snapshots and stale streams still recover', async () => {
  for (const trading of [false, true]) {
    let now = 1700000000000
    let tick
    const { store, events } = setup(undefined, {
      trading, Date: class extends Date { static now() { return now } },
      setInterval(callback) { tick = callback; return 1 },
    })
    await store.startRealtime()
    assert.ok(events.has('trader-resync-needed'))
    assert.ok(events.has('connection-status-changed'))
    let reads = 0
    store.refresh = async () => { reads++ }
    store.loadMarketHealth = async () => {}
    Object.assign(store, { selectedInstanceId: 'paper', viewMode: 'instance', suspended: false,
      instanceStreamId: 's', instanceRevision: 3, lastPushAt: now, tradeStale: false,
      bridgeOnline: true, account: { balance: 1000 } })
    const beat = (id, revision) => events.get('trader-instance-heartbeat')({
      payload: { instance_id: id, heartbeat: { stream_id: 's', revision } },
    })
    for (let i = 1; i <= 180; i++) {
      now += 1000
      if (i % 15 === 0) beat('paper', 3)
      tick()
    }
    assert.equal(reads, 0)
    now += trading ? 46000 : 61000
    beat('other', 3)
    beat('paper', 2)
    tick()
    tick()
    assert.equal(reads, 1)
    store.stopRealtime()
  }
})

test('fee ledger keeps gross minus fee equal to net for the same record scope', () => {
  const { time } = setup()
  const record = (id, instrument, amount, fee) => ({
    id, instrument_id: instrument, symbol: instrument, volume: 1,
    realized_pnl_amount: amount, realized_pnl_pts: 0, fee_reconciliation: fee,
  })
  const confirmed = { status: 'confirmed', commission_cents: 350, net_pnl_cents: -250 }
  const pending = { status: 'pending', commission_cents: null, net_pnl_cents: null }

  // 已对账 + 预估：毛、费、净必须来自同一记录集，保证 净 = 毛 − 费。
  const mixed = time.summarizeTradeFeesWithEstimate([
    record('a', 'pb2701', 1, confirmed),
    record('b', 'pb2701', 20, pending),
  ])
  assert.equal(mixed.estimated_count, 1)
  assert.equal(mixed.combined_net_pnl_cents, 1400)
  assert.equal(mixed.combined_commission_cents, 700)
  assert.equal(mixed.combined_gross_pnl_cents, 2100)
  assert.equal(mixed.combined_gross_pnl_cents, mixed.combined_net_pnl_cents + mixed.combined_commission_cents)

  // 缺同品种样本的单不进毛/费/净，三者仍自洽。
  const partial = time.summarizeTradeFeesWithEstimate([
    record('a', 'pb2701', 1, confirmed),
    record('c', 'jd2701', 5, pending),
  ])
  assert.equal(partial.unestimated_count, 1)
  assert.equal(partial.combined_net_pnl_cents, -250)
  assert.equal(partial.combined_commission_cents, 350)
  assert.equal(partial.combined_gross_pnl_cents, 100)
  assert.equal(partial.combined_gross_pnl_cents, partial.combined_net_pnl_cents + partial.combined_commission_cents)

  assert.equal(time.summarizeTradeFeesWithEstimate([]).combined_gross_pnl_cents, null)
})

test('net PnL preserves confirmed zero fees and does not mix accounts or unconfirmed records', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  const exitTs = '2026-11-25 21:05:00'
  const entries = [
    { id: 'confirmed', exit_ts: exitTs, realized_pnl_amount: -10,
      fee_reconciliation: { status: 'confirmed', commission_cents: 0, net_pnl_cents: -1000 } },
    { id: 'pending', exit_ts: exitTs, realized_pnl_amount: 50,
      fee_reconciliation: { status: 'pending', commission_cents: 100, net_pnl_cents: null } },
  ]
  store.applySnapshot({ ...snapshot(), trading_environment: 'simnow', history: entries })
  assert.equal(store.tradingEnvironment, 'simnow')
  assert.equal(store.realizedTradeFees.confirmed_count, 1)
  assert.equal(store.realizedTradeFees.total_count, 2)
  assert.equal(store.realizedTradeFees.commission_cents, 0)
  assert.equal(store.dailyPnlMap['2026-11-25'].fees.net_pnl_cents, -1000)
  api.traderInstanceRequest = async () => ({ ...snapshot(), instance_id: 'ctp-real', trading_environment: 'real', history: [] })
  await store.selectInstance('ctp-real')
  store.applySnapshot({ ...snapshot(), trading_environment: 'simnow', history: entries })
  assert.equal(store.tradingEnvironment, 'real')
  assert.equal(store.realizedTradeFees.net_pnl_cents, null)
})

test('instance flatten keeps the request and updates close progress from the live stream', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'ctp-a'
  const base = { ...snapshot(), instance_id: 'ctp-a', _stream_id: 'ctp', _revision: 1 }
  const blocked = { position_id: 'p1', remaining: 5, reserved: 5, unreserved: 0, status: 'cancel_unconfirmed' }
  api.traderInstanceRequest = async (operation, id, payload) => {
    if (operation === 'list') return { instances: [], default_instance_id: 'default' }
    assert.equal(id, 'ctp-a')
    if (operation === 'action') {
      assert.equal(payload.action, 'close_all')
      assert.equal(store.closeRequest.status, 'submitting')
      return { accepted: true, position_ids: ['p1'] }
    }
    return { ...base, managed_positions: [{ id: 'p1', volume: 5 }], close_progress: [blocked] }
  }
  await store.emergencyCloseAll()
  assert.equal(store.closeRequest.status, 'accepted')
  assert.equal(store.closeRequest.positionIds[0], 'p1')
  assert.equal(store.closeProgress[0].unreserved, 0)
  store.applyInstanceDelta({ instance_id: 'ctp-a', delta: {
    stream_id: 'ctp', base_revision: 1, revision: 2, changes: { broker_positions: [] },
  } })
  assert.equal(store.closeProgress[0].status, 'cancel_unconfirmed')
  store.applyInstanceDelta({ instance_id: 'ctp-a', delta: {
    stream_id: 'ctp', base_revision: 2, revision: 3,
    changes: { managed_positions: [{ id: 'p1', is_closed: true, volume: 0 }], close_progress: [] },
  } })
  assert.equal(store.closeProgress.length, 0)
  assert.equal(store.managedPositions[0].is_closed, true)

  api.traderInstanceRequest = async operation => {
    if (operation === 'action') throw Error('连接中断')
    return { ...snapshot(), instance_id: 'ctp-b' }
  }
  await store.emergencyCloseAll()
  assert.equal(store.closeRequest.error, '连接中断')
  await store.selectInstance('ctp-b')
  assert.equal(store.closeRequest, null)
})

test('ghost-order reconciliation uses the guarded instance action and refreshes state', async () => {
  const { store } = setup()
  let payload, refreshed = 0
  store.instanceAction = async action => {
    payload = action
    return { reconciled: true }
  }
  store.refresh = async () => { refreshed += 1 }
  assert.equal(await store.reconcileUnknownOrder('179613200600'), true)
  assert.equal(payload.action, 'reconcile_unknown_order')
  assert.equal(payload.order_ref, '179613200600')
  assert.equal(refreshed, 1)
})

test('relogin invalidates a pending old snapshot and still refreshes the selected account', async () => {
  const { store, api } = setup()
  store.instancesSupported = true; store.selectedInstanceId = 'sim-a'
  let resolveOld, reads = 0
  const pending = new Promise(resolve => { resolveOld = resolve })
  const credentials = { user_id: '123456', password: 'fixture-password', td_front: 'tcp://localhost:12345', app_id: 'fixture', auth_code: 'fixture' }
  api.traderInstanceRequest = async (operation, id, payload) => {
    if (operation === 'snapshot') return ++reads === 1 ? pending : { ...snapshot(), instance_id: 'sim-a', health: { ready: false, connected: false }, account: null }
    if (operation === 'login') { assert.equal(id, 'sim-a'); assert.equal(payload.password, 'fixture-password'); return { accepted: true } }
    if (operation === 'list') return { instances: [], modules: {}, default_instance_id: 'default' }
    throw Error(operation)
  }
  const old = store.refresh()
  await store.loginSimnow('sim-a', credentials)
  assert.equal(reads, 2)
  assert.equal(store.refreshing, false)
  resolveOld({ ...snapshot(), instance_id: 'sim-a', account: { balance: 999 } })
  await old
  assert.equal(store.account, null)
  assert.equal(store.health.ready, false)
  assert.ok(!JSON.stringify(store).includes('fixture-password'))
})

test('a late login response for another instance leaves the active account intact', async () => {
  const { store, api } = setup()
  let resolveLogin
  api.traderInstanceRequest = async operation => {
    assert.equal(operation, 'login')
    return new Promise(resolve => { resolveLogin = resolve })
  }
  const request = store.loginSimnow('sim-a', { user_id: '123456', password: 'fixture-password' })
  store.selectedInstanceId = 'sim-b'; store.applySnapshot({ ...snapshot(), instance_id: 'sim-b', account: { balance: 222 } })
  resolveLogin({ accepted: true })
  await request
  assert.equal(store.account.balance, 222)
  assert.equal(store.health.ready, true)
})

test('changing the live comparison lane preserves all other execution settings', async () => {
  const { store, api } = setup()
  store.config = { mode: 'FullAuto', max_risk_percent: 0.5, default_large_volume: 2,
    default_small_volume: 1, daily_loss_limit_r: 3, min_entry_risk_ticks: 0, slippage_ticks: 2 }
  let sent
  api.updateTraderConfig = async (config) => { sent = config }
  await store.setEntryRiskFilter(10)
  assert.equal(sent.mode, 'FullAuto')
  assert.equal(sent.max_risk_percent, 0.5)
  assert.equal(sent.default_large_volume, 2)
  assert.equal(store.config.min_entry_risk_ticks, 10)
  api.updateTraderConfig = async () => { throw new Error('offline') }
  await store.setEntryRiskFilter(0)
  assert.equal(store.config.min_entry_risk_ticks, 10)
  assert.equal(store.updatingEntryFilter, false)
})

test('switching to local account data clears the server-only strategy comparison', () => {
  const { store } = setup()
  store.applySnapshot({ ...snapshot(), strategy_comparison: { runs: [] } })
  assert.ok(store.strategyComparison)
  store.applySnapshot({ ...snapshot(), source: 'local' })
  assert.equal(store.strategyComparison, null)
})

test('push replaces snapshot without HTTP reads and listeners are removed on close', async () => {
  const { store, events, api } = setup()
  let reads = 0
  api.getTraderSnapshot = async () => { reads++; return snapshot() }
  await store.startRealtime()
  events.get('trader-updated')({ payload: snapshot() })
  assert.equal(store.account.balance, 1000)
  assert.equal(reads, 0)
  assert.ok(store.lastPushAt)
  store.stopRealtime()
  assert.equal(events.size, 0)
  assert.equal(store.pollTimer, null)
})

test('a late HTTP response cannot overwrite a newer pushed snapshot', async () => {
  const { store, api, events } = setup()
  let resolve
  api.getTraderSnapshot = () => new Promise((r) => { resolve = r })
  await store.startRealtime()
  const read = store.refresh()
  const current = snapshot()
  current.account.balance = 2000
  events.get('trader-updated')({ payload: current })
  resolve(snapshot())
  await read
  assert.equal(store.account.balance, 2000)
})

test('default deltas and heartbeats keep unchanged archives and update only affected data', async () => {
  const { store, events, api } = setup()
  let reads = 0
  api.getTraderSnapshot = async () => { reads++; return { ...snapshot(), _stream_id: 'boot', _revision: 5 } }
  await store.startRealtime()
  const delta = (base_revision, changes, conditions_patch) => events.get('trader-delta')({ payload: {
    stream_id: 'boot', base_revision, revision: base_revision + 1, changes, conditions_patch,
  } })
  delta(0, { ...snapshot(), history: [{ id: 'trade' }], conditions: [{ id: 'first' }, { id: 'second' }] })
  const history = store.history
  const conditions = store.conditions
  delta(1, { account: { balance: 2000 } })
  events.get('trader-heartbeat')({ payload: {
    stream_id: 'boot', revision: 2, health: { ready: true, healthy: true }, account_updated_at: 100,
  } })
  assert.equal(store.account.balance, 2000)
  assert.equal(store.account.updated_at, 100)
  assert.equal(store.history, history)
  assert.equal(store.conditions, conditions)
  store.applySnapshot({ ...snapshot(), _stream_id: 'boot', _revision: 2,
    history: [{ id: 'trade' }], conditions: [{ id: 'first' }, { id: 'second' }] })
  assert.equal(store.history, history)
  assert.equal(store.conditions, conditions)
  delta(2, {}, { upsert: [{ id: 'second', state: 'Working' }], remove: [] })
  assert.equal(store.history, history)
  assert.equal(store.conditions[0], conditions[0])
  assert.equal(store.conditions[1].state, 'Working')
  const updatedConditions = store.conditions
  delta(2, { history: [{ id: 'stale' }] })
  assert.equal(store.history, history)
  delta(3, { history: [] })
  assert.equal(store.history.length, 0)
  assert.equal(store.conditions, updatedConditions)
  assert.equal(reads, 0)
  delta(5, { account: { balance: 5000 } })
  assert.equal(reads, 1)
  store.stopRealtime()
})

test('a failed snapshot read retains account values but removes ready state', async () => {
  const { store, api } = setup()
  store.applySnapshot(snapshot())
  api.getTraderSnapshot = async () => { throw new Error('offline') }
  await store.refresh()
  assert.equal(store.account.balance, 1000)
  assert.equal(store.isReady, false)
  assert.equal(store.bridgeOnline, false)
})

test('floating profit requires exact, valid position_quotes, stream liveness, and synchronized positions', () => {
  const { store } = setup()
  store.applySnapshot({
    ...snapshot(),
    broker_positions: [{
      instrument_id: 'pb2611', direction: 'buy',
      position: 2, today_position: 2, yd_position: 0, open_cost: 1000, position_cost: 1000,
      position_profit: 5, margin: 10,
    }],
    position_quotes: { PB0: { price: 110, timestamp: 1000, valid: true } },
  })
  assert.equal(store.combinedPositions[0].profit_is_estimated, false)
  store.positionQuotes = { PB2611: { price: 110, timestamp: 1000, valid: true } }
  assert.equal(store.combinedPositions[0].position_profit, 100)
  assert.equal(store.combinedPositions[0].profit_is_estimated, true)
  store.brokerPositions[0].direction = 'sell'
  assert.equal(store.combinedPositions[0].position_profit, -100)
  // Same-price updates exceeding 15s do not drop estimation while stream liveness (45s) holds.
  store.now += 20000
  assert.equal(store.combinedPositions[0].profit_is_estimated, true)
  // Server-side invalidation immediately falls back to counter profit.
  store.positionQuotes.PB2611.valid = false
  assert.equal(store.combinedPositions[0].position_profit, 5)
  assert.equal(store.combinedPositions[0].profit_is_estimated, false)
  store.positionQuotes.PB2611.valid = true
  store.health.sync_pending = true
  assert.equal(store.combinedPositions[0].position_profit, 5)
  store.health.sync_pending = false
  // Exceeding 45s stream liveness falls back to counter profit.
  store.now += 26000
  assert.equal(store.combinedPositions[0].profit_is_estimated, false)
})

test('closing during listener registration cleans up all late listeners', async () => {
  let release
  let removed = 0
  let count = 0
  const { store } = setup(async () => {
    if (++count === 1) await new Promise((r) => { release = r })
    return () => removed++
  })
  const opening = store.startRealtime()
  store.stopRealtime()
  release()
  await opening
  assert.equal(store.realtimeListeners.length, 0)
  assert.equal(store.pollTimer, null)
  assert.equal(removed, count)
})

test('history is fetched only on demand and legacy pushes cannot replace the selected page', async () => {
  const { store, api, events } = setup()
  let calls = 0
  api.getExecutionOrders = async (page, pageSize) => {
    calls++
    return { items: [{ note: `page ${page}` }], total: 4031, page, page_size: pageSize }
  }
  await store.startRealtime()
  await store.loadAll()
  assert.equal(calls, 0)
  await store.loadExecutionOrders(2)
  assert.equal(calls, 1)
  assert.equal(store.executionOrdersPage, 2)
  events.get('trader-updated')({ payload: { ...snapshot(), execution_orders: [{ note: 'entire archive' }] } })
  assert.equal(store.executionOrders[0].note, 'page 2')
  assert.equal(store.executionOrdersTotal, 4031)
})

test('late page responses and failures cannot overwrite a newer page', async () => {
  const { store, api } = setup()
  let resolveFirst
  api.getExecutionOrders = () => new Promise((resolve) => { resolveFirst = resolve })
  const first = store.loadExecutionOrders(1)
  api.getExecutionOrders = async () => ({ items: [{ note: 'new page' }], total: 30, page: 2, page_size: 20 })
  await store.loadExecutionOrders(2)
  resolveFirst({ items: [{ note: 'old page' }], total: 30, page: 1, page_size: 20 })
  await first
  assert.equal(store.executionOrders[0].note, 'new page')
  assert.equal(store.executionOrdersLoading, false)
  api.getExecutionOrders = async () => { throw new Error('offline') }
  await store.loadExecutionOrders(1)
  assert.equal(store.executionOrdersPage, 2)
  assert.equal(store.executionOrdersError, 'offline')
  assert.equal(store.executionOrders[0].note, 'new page')
})

test('concurrent loads of the same order page share one request', async () => {
  const { store, api } = setup()
  let resolvePage
  let requests = 0
  api.getExecutionOrders = () => {
    requests++
    return new Promise(resolve => { resolvePage = resolve })
  }
  const pending = store.loadExecutionOrders(2)
  void store.loadExecutionOrders(2)
  assert.equal(requests, 1)
  resolvePage({ items: [], total: 21, page: 2, page_size: 20 })
  await pending
  assert.equal(store.executionOrdersPage, 2)
  assert.equal(store.executionOrdersLoading, false)
})

test('closing or switching account source invalidates an outstanding history request', async () => {
  const { store, api } = setup()
  store.applySnapshot(snapshot())
  let resolve
  api.getExecutionOrders = () => new Promise((r) => { resolve = r })
  const pending = store.loadExecutionOrders(2)
  store.applySnapshot({ ...snapshot(), source: 'local' })
  resolve({ items: [{ note: 'server archive' }], total: 10, page: 2, page_size: 20 })
  await pending
  assert.equal(store.executionOrders.length, 0)
  assert.equal(store.executionOrdersPage, 1)
  assert.equal(store.executionOrdersLoading, false)
  const closed = store.loadExecutionOrders(1)
  store.stopRealtime()
  resolve({ items: [{ note: 'closed page' }], total: 10, page: 1, page_size: 20 })
  await closed
  assert.equal(store.executionOrders.length, 0)
})

test('switching instance clears all account state and rejects the old in-flight response', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.applySnapshot({ ...snapshot(), instance_id: 'default', history: [{ id: 'old' }], conditions: [{ id: 'old' }] })
  let resolveOld
  api.traderInstanceRequest = async (operation, id) => id === 'default'
    ? new Promise(resolve => { resolveOld = resolve })
    : { ...snapshot(), instance_id: id, account: { balance: 2000 }, history: [], conditions: [] }
  const old = store.refresh()
  await store.selectInstance('paper-b')
  assert.equal(store.account.balance, 2000)
  assert.equal(store.history.length, 0)
  resolveOld({ ...snapshot(), instance_id: 'default', account: { balance: 9000 } })
  await old
  assert.equal(store.account.balance, 2000)
  store.applySnapshot({ ...snapshot(), instance_id: 'default', account: { balance: 8000 } })
  assert.equal(store.account.balance, 2000)
})

test('instance actions explicitly target the selected account and never use legacy writes', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'paper-b'
  const writes = []
  api.traderInstanceRequest = async (operation, id, payload) => {
    if (operation === 'action') writes.push({ id, payload })
    if (operation === 'list') return { instances: [] }
    if (operation === 'snapshot') return { ...snapshot(), instance_id: id }
  }
  api.confirmConditionOrder = () => { throw Error('must not call default endpoint') }
  await store.confirmCondition('condition-b')
  assert.equal(writes[0].id, 'paper-b')
  assert.equal(writes[0].payload.action, 'confirm')
  assert.equal(writes[0].payload.condition_id, 'condition-b')
})

test('instance deltas require the selected stream and a contiguous revision', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'paper-b'
  store.applySnapshot({ ...snapshot(), instance_id: 'paper-b', _stream_id: 'b', _revision: 2 })
  store.applyInstanceDelta({ instance_id: 'other', delta: { stream_id: 'other', base_revision: 2, revision: 3, changes: { account: { balance: 9999 } } } })
  assert.equal(store.account.balance, 1000)
  store.applyInstanceDelta({ instance_id: 'paper-b', delta: { stream_id: 'b', base_revision: 2, revision: 3, changes: { account: { balance: 1200 } } } })
  assert.equal(store.account.balance, 1200)
  let reads = 0
  api.traderInstanceRequest = async () => { reads++; return { ...snapshot(), instance_id: 'paper-b', account: { balance: 1300 }, _stream_id: 'b', _revision: 5 } }
  store.applyInstanceDelta({ instance_id: 'paper-b', delta: { stream_id: 'b', base_revision: 4, revision: 5, changes: { account: { balance: 7777 } } } })
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(reads, 1)
  assert.equal(store.account.balance, 1300)
  assert.equal(store.instanceRevision, 5)
})

test('compact diagnostics update individual fields and preserve untouched history', () => {
  const { store } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'paper-b'
  const preserved = { decisions: { existing: { reason: 'audit' } } }
  store.applySnapshot({ ...snapshot(), instance_id: 'paper-b', _stream_id: 'b', _revision: 2,
    strategy_diagnostics: { states: { older: preserved }, entry_decisions: { changed: 1, removed: 2 } } })
  store.applyInstanceDelta({
    instance_id: 'paper-b',
    delta: { stream_id: 'b', base_revision: 2, revision: 3, changes: {} },
    diagnostic_changes: [
      { path: ['entry_decisions', 'changed'], value: 3 },
      { path: ['entry_decisions', 'inserted'], value: null },
      { path: ['entry_decisions', 'removed'] },
    ],
  })
  assert.equal(store.instanceRevision, 3)
  assert.equal(store.strategyDiagnostics.states.older, preserved)
  assert.equal(store.strategyDiagnostics.entry_decisions.changed, 3)
  assert.equal(store.strategyDiagnostics.entry_decisions.inserted, null)
  assert.equal(Object.hasOwn(store.strategyDiagnostics.entry_decisions, 'removed'), false)
})

test('strategy revisions follow the selected instance and survive unrelated stream deltas', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'ctp-a'
  const first = { strategy_id: 'n_p3_v1', revision: 'v3' }
  const second = { strategy_id: 'n_p3_v1', revision: 'v4' }
  store.applySnapshot({ ...snapshot(), source: 'server', instance_id: 'ctp-a', _stream_id: 'a',
    _revision: 1, strategy_revisions: [first] })
  store.applyInstanceDelta({ instance_id: 'ctp-a', delta: { stream_id: 'a', base_revision: 1,
    revision: 2, changes: { strategy_revisions: [first, second] } } })
  store.applyInstanceDelta({ instance_id: 'ctp-a', delta: { stream_id: 'a', base_revision: 2,
    revision: 3, changes: { bridge_online: true } } })
  assert.deepEqual(store.strategyRevisions, [first, second])
  api.traderInstanceRequest = async () => ({ ...snapshot(), instance_id: 'ctp-b' })
  await store.selectInstance('ctp-b')
  assert.equal(store.strategyRevisions.length, 0)
})

test('an old server reports missing multi-account support and can be retried after deployment', async () => {
  const { store, api } = setup()
  api.traderInstanceRequest = async () => { throw '服务端返回错误状态码: 404 Not Found' }
  await store.loadInstances()
  assert.equal(store.instancesSupported, false)
  assert.equal(store.instancesLoading, false)
  assert.match(store.instancesError, /更新服务端/)
  api.traderInstanceRequest = async () => ({ instances: [], default_instance_id: 'default' })
  await store.loadInstances()
  assert.equal(store.instancesSupported, true)
  assert.equal(store.instancesError, '')
})

test('temporary catalog failure retains the selected account and its instance routing', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'paper-b'
  store.instanceCatalog = { instances: [{ instance: { id: 'paper-b' } }] }
  api.traderInstanceRequest = async () => { throw Error('连接失败') }
  await store.loadInstances()
  assert.equal(store.instancesSupported, true)
  assert.equal(store.selectedInstanceId, 'paper-b')
  assert.equal(store.instanceCatalog.instances.length, 1)
  assert.match(store.instancesError, /连接失败/)
})

test('a missing native command identifies the client update instead of hiding the panel', async () => {
  const { store, api } = setup()
  api.traderInstanceRequest = async () => { throw 'Command trader_instance_request not found' }
  await store.loadInstances()
  assert.match(store.instancesError, /重新编译并启动客户端/)
  assert.equal(store.instancesLoading, false)
})

test('activeConditions and waitingConfirmConditions support both snake_case and PascalCase states', () => {
  const { store } = setup()
  store.conditions = [
    { id: '1', state: 'pending' },
    { id: '2', state: 'waiting_confirm' },
    { id: '3', state: 'triggered' },
    { id: '4', state: 'working' },
    { id: '5', state: 'part_filled' },
    { id: '6', state: 'closing' },
    { id: '7', state: 'rejected' },
    { id: '8', state: 'unknown' },
    { id: '9', state: 'closed' },
    { id: '10', state: 'expired' },
    { id: '11', state: 'canceled' },
    { id: '12', state: 'invalidated' },
    { id: '13', state: 'filled' },
    { id: '14', state: 'WaitingConfirm' },
    { id: '15', state: 'Pending' },
  ]

  assert.equal(store.activeConditions.length, 10)
  const activeIds = store.activeConditions.map(c => c.id)
  assert.deepEqual(activeIds, ['1', '2', '3', '4', '5', '6', '7', '8', '14', '15'])

  assert.equal(store.waitingConfirmConditions.length, 2)
  const waitingIds = store.waitingConfirmConditions.map(c => c.id)
  assert.deepEqual(waitingIds, ['2', '14'])
})

test('activeConditions sorts by trigger_ts/warning_bar_ts/created_at descending', () => {
  const { store } = setup()
  store.conditions = [
    { id: 'older', state: 'pending', warning_bar_ts: '2026-10-23 20:00:00' },
    { id: 'newest', state: 'pending', trigger_ts: '2026-10-23 21:45:00' },
    { id: 'middle', state: 'pending', warning_bar_ts: '2026-10-23 21:00:00' },
  ]
  const activeIds = store.activeConditions.map(c => c.id)
  assert.deepEqual(activeIds, ['newest', 'middle', 'older'])
})

function candidateAudit(reason = 'risk_ticks_below_min') {
  return { states: { p2: { decisions: {
    'PB0|up|s0|s1|s2|2026-10-26 10:15:00': { reason, values: {
      warning: { id: 123 },
      snapshot: { symbol: 'PB0', instrument: 'pb2611', direction: 'long',
        warning_ts: '2026-10-26 10:15:00', available_at: 1792980900,
        entry: 1000, stop: 991, target: 1100, risk: 9, tick: 1, score: 3.5 },
    } },
    accepted: { reason: 'accepted_warning', values: {} },
  } } } }
}

test('history calendar and sorting use backend natural close dates without anchoring to entry', () => {
  const { store } = setup()
  store.history = [
    { id: 'night', open_ts: '2026-11-16 21:45:59', exit_ts: '2026-11-16 22:59:11', realized_pnl_amount: 235 },
    { id: 'next-night', open_ts: '2026-11-16 21:45:59', exit_ts: '2026-11-17 21:05:00', realized_pnl_amount: -50 },
  ]
  assert.equal(store.dailyPnlMap['2026-11-16'].totalPnl, 235)
  assert.equal(store.dailyPnlMap['2026-11-17'].totalPnl, -50)
  assert.equal(store.filteredHistory[0].id, 'next-night')
  store.filterDate = '2026-11-16'
  assert.equal(store.filteredHistory.length, 1)
  assert.equal(store.filteredHistory[0].id, 'night')
})

test('P2 pool lists filtered signals with concrete reasons without creating executable conditions', () => {
  const { store } = setup()
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: candidateAudit(), conditions: [] })
  assert.equal(store.conditionPool.length, 1)
  assert.equal(store.conditions.length, 0)
  assert.equal(store.activeConditions.length, 0)
  assert.equal(store.waitingConfirmConditions.length, 0)
  const row = store.conditionPool[0]
  assert.equal(row.instrument_id, 'pb2611')
  assert.equal(row.direction, 'up')
  assert.equal(row.event_id, 123)
  assert.equal(row.entry_price, 1000)
  assert.equal(row.volume, 0)
  assert.equal(row.display_only, true)
  assert.equal(row.state, 'filtered')
  assert.match(row.note, /止损距离 9.00 tick.*10 tick.*不会开仓/)
})

test('filtered audit survives account deltas, prefers the active revision and retains distinct old signals', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  store.selectedInstanceId = 'p2-account'
  const audits = candidateAudit()
  const [key, decision] = Object.entries(audits.states.p2.decisions)[0]
  audits.states.p3 = { decisions: { [key]: { ...decision, reason: 'score_below_min' },
    'EB0|up|s0|s1|s2|2026-10-26 10:00:00': { reason: 'friction_above20', values: {} } } }
  store.applySnapshot({ ...snapshot(), instance_id: 'p2-account', _stream_id: 'stream', _revision: 1,
    strategy: { revision: 'p2' }, strategy_diagnostics: audits })
  store.applyInstanceDelta({ instance_id: 'p2-account', delta: {
    stream_id: 'stream', base_revision: 1, revision: 2, changes: { account: { balance: 2000 } },
  } })
  assert.equal(store.conditionPool.length, 2)
  assert.match(store.conditionPool[0].id, /filtered:p2:/)
  assert.equal(store.account.balance, 2000)
  store.applyInstanceDelta({ instance_id: 'p2-account', delta: {
    stream_id: 'stream', base_revision: 2, revision: 3, changes: { strategy: { revision: 'p3' } },
  } })
  assert.equal(store.conditionPool.length, 2)
  assert.match(store.conditionPool[0].id, /filtered:p3:/)
  assert.equal(store.conditionPool[1].symbol, 'EB0')
  api.traderInstanceRequest = async () => { throw Error('offline') }
  await store.selectInstance('other-account')
  assert.equal(store.conditionPool.length, 0)
  assert.equal(store.strategyDiagnostics, null)
  store.applySnapshot({ ...snapshot(), instance_id: 'other-account', strategy: { revision: 'p2' }, strategy_diagnostics: candidateAudit() })
  assert.equal(store.conditionPool.length, 1)
  store.applySnapshot({ ...snapshot(), instance_id: 'other-account', source: 'local' })
  assert.equal(store.conditionPool.length, 0)
})

test('legacy invalid-input audits retain per-signal identity and show unavailable data safely', () => {
  const { store } = setup()
  const diagnostics = { states: { p2: { decisions: {
    'PB0|down|s0|s1|s2|2026-10-26 10:00:00': {
      reason: 'invalid_input:fee_unavailable', values: { entry: 1000, stop: 1020, target: 900, score: 3.8 },
    },
  } } } }
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: diagnostics,
    conditions: [{ id: 'real', state: 'pending', warning_bar_ts: '2026-10-26 10:15:00', created_at: 1 }] })
  assert.equal(store.conditionPool.length, 2)
  assert.equal(store.conditionPool[0].id, 'real')
  const row = store.conditionPool[1]
  assert.equal(row.symbol, 'PB0')
  assert.equal(row.direction, 'down')
  assert.equal(row.warning_bar_ts, '2026-10-26 10:00:00')
  assert.equal(row.entry_price, 1000)
  assert.ok(Number.isNaN(row.risk))
  assert.match(row.note, /缺少该合约的费用参数/)
})

test('B5 filtered signals retain their strategy identity without inventing an event ID', () => {
  const { store } = setup()
  const key = 'CJ0|up|2026-10-28 09:00:00|2026-10-28 09:15:00|2026-10-28 09:30:00|2026-10-28 09:30:00'
  store.applySnapshot({ ...snapshot(), strategy: { revision: '1' }, strategy_diagnostics: {
    states: { '1': { decisions: { [key]: { reason: 'target_cost_above10', values: {
      snapshot: { symbol: 'CJ0', instrument: 'CJ701', direction: 'Long', warning_ts: '2026-10-28 09:30:00' },
      cost_to_gross_space: 0.32,
    } } } } },
  } })
  assert.equal(store.conditionPool[0].signal_key, key)
  assert.equal(store.conditionPool[0].event_id, null)
  assert.equal(store.conditionPool[0].symbol, 'CJ0')
})

test('all candidate pre-entry filters have readable reasons', () => {
  const { store } = setup()
  for (const reason of ['score_below_min', 'risk_ticks_below_min', 'friction_above20', 'atr_unavailable',
    'atr_out_of_range', 'filtered_net_rr_plan', 'filtered_holiday_window', 'filtered_weekend_window', 'calendar_uncovered']) {
    store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: candidateAudit(reason) })
    assert.equal(store.conditionPool.length, 1)
    assert.ok(!store.conditionPool[0].note.includes(reason), reason)
    assert.match(store.conditionPool[0].note, /准入过滤.*本信号不会开仓/)
  }
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: null })
  assert.equal(store.conditionPool.length, 0)
})

test('P3 filter notes use the frozen net-RR threshold and ATR range', () => {
  const { store } = setup()
  const rr = candidateAudit('filtered_net_rr_plan')
  Object.values(rr.states.p2.decisions)[0].values.min_net_rr = 0.8
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: rr })
  assert.match(store.conditionPool[0].note, /0.80R/)
  const atr = candidateAudit('atr_out_of_range')
  Object.assign(Object.values(atr.states.p2.decisions)[0].values, { min_risk_atr: 0, max_risk_atr: 2.5, risk_atr: 3 })
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: atr })
  assert.match(store.conditionPool[0].note, /大于 0 且不超过 2.50/)
  const targetAtr = candidateAudit('target_atr_above_max')
  Object.assign(Object.values(targetAtr.states.p2.decisions)[0].values, { target_atr: 3.58838, max_target_atr: 3.5 })
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2', strategy_id: 'n_p3_v1', code_version: '3' }, strategy_diagnostics: targetAtr })
  assert.match(store.conditionPool[0].note, /P3 计划入场价到 S1 的距离为 3.59 ATR，超过 3.50 ATR 上限/)
  assert.equal(store.conditionPool[0].display_only, true)
})

test('actual condition-pool template shows blocked reasons and omits execution controls', async () => {
  const Vue = require('vue')
  const { compile } = require('@vue/compiler-dom')
  const { renderToString } = require('@vue/server-renderer')
  const { store } = setup()
  store.applySnapshot({ ...snapshot(), strategy: { revision: 'p2' }, strategy_diagnostics: candidateAudit() })
  store.activeTab = 'conditions'
  const source = fs.readFileSync('src/views/LiveTraderView.vue', 'utf8')
  const template = source.match(/<section v-else-if="trader.activeTab === 'conditions'"[\s\S]*?<\/section>/)[0]
    .replace('v-else-if', 'v-if')
  const render = new Function('Vue', compile(template).code)(Vue)
  const identity = value => value
  const context = { trader: store, getInstrumentName: identity, dirLabel: identity,
    revisionByKey: new Map(), revisionLabels: {},
    conditionBadgeType: () => 'warning', conditionLabel: () => '已过滤，不开仓',
    fmtPrice: identity, formatCondTs: identity, isWarningNote: () => true,
    getNoteCategory: () => '准入过滤', formatNoteText: identity, getNoteTooltip: identity,
    formatWaitBars: identity, isConditionRejected: () => false,
    conditionPage: 1, conditionPageSize: 50, conditionPageCount: 1,
    get pagedConditionPool() { return store.conditionPool },
    get conditionRange() { return { start: 1, end: store.conditionPool.length } },
    onConditionPageChange() {},
    AlertTriangle: {}, Bolt: {}, ExternalLink: {}, InfoCircle: {}, }
  function renderPool() {
    const app = Vue.createSSRApp({ render() { return render(context, []) } })
    for (const name of ['n-tag', 'n-tooltip', 'n-icon', 'n-button', 'n-empty']) {
      app.component(name, { setup(_, { slots }) {
        return () => Vue.h('span', slots.trigger ? slots.trigger() : slots.default?.())
      } })
    }
    return renderToString(app)
  }
  const html = await renderPool()
  assert.doesNotMatch(html, /P3 开仓过滤/)
  assert.match(html, /pb2611/)
  assert.match(html, /评分 3.50/)
  assert.match(html, /止损距离 9.00 tick/)
  assert.match(html, /已过滤，不开仓/)
  assert.ok(!html.includes('cond-actions'))
  assert.ok(!html.includes('行情触价触发'))
  assert.ok(!html.includes('立即确认开仓'))
  assert.ok(!html.includes('取消剩余开仓'))
  assert.ok(!html.includes('当前实例暂无条件单'))
  for (const [version, shown] of [['2', false], ['3', true]]) {
    store.applySnapshot({ ...snapshot(), strategy: { revision: 'p3', strategy_id: 'n_p3_v1', code_version: version }, conditions: [] })
    const emptyPool = await renderPool()
    assert.match(emptyPool, /当前实例暂无条件单/)
    assert.equal(emptyPool.includes('计划入场价到 S1 的距离大于 3.5 ATR 时过滤'), shown)
  }
})

test('rejected conditions with unfilled reason show readable labels, no retry text and safe wait bars', async () => {
  const Vue = require('vue')
  const { compile } = require('@vue/compiler-dom')
  const { renderToString } = require('@vue/server-renderer')
  const { store, pool } = setup()
  store.activeTab = 'conditions'
  store.conditions = [
    {
      id: 'v2701-short-rejected',
      symbol: 'v2701',
      instrument_id: 'v2701',
      direction: 'down',
      tier: 'small',
      volume: 1,
      event_id: 7770,
      score: 3.0,
      bars_waited: 1,
      max_wait_bars: 18446744073709552000,
      state: 'rejected',
      entry_price: 5117,
      stop_price: 5138.5,
      target_price: 5060,
      risk: 21.5,
      warning_bar_ts: '2026-11-03 22:45:00',
      trigger_ts: null,
      note: 'unfilled',
      display_only: false,
      strategy_version: 'p3-v3',
    },
  ]
  store.conditions.push({
    ...store.conditions[0], id: 'bu2701-long-rejected', symbol: 'bu2701', instrument_id: 'bu2701', direction: 'up',
  }, {
    ...store.conditions[0], id: 'legacy-rejected',
  })
  store.strategyDiagnostics = {
    states: {},
    entry_decisions: {
      'v2701-short-rejected': {
        reason: 'unfilled',
        chase_limit: { phase: 'proposed_limit', side: 'sell', price_source: 'limit',
          checked_price: 5112, reference_price: 5117, limit_price: 5112.7, max_deviation: 4.3, excess: 0.7 },
      },
      'bu2701-long-rejected': {
        reason: 'unfilled',
        chase_limit: { phase: 'trigger_quote', side: 'buy', price_source: 'ask',
          checked_price: 4199, reference_price: 4187, limit_price: 4193.219, max_deviation: 6.219, excess: 5.781 },
      },
      'legacy-rejected': { reason: 'unfilled', stage: 'entry', at: 1795066202 },
    },
  }

  const source = fs.readFileSync('src/views/LiveTraderView.vue', 'utf8')
  const template = source.match(/<section v-else-if="trader.activeTab === 'conditions'"[\s\S]*?<\/section>/)[0]
    .replace('v-else-if', 'v-if')
  const render = new Function('Vue', compile(template).code)(Vue)
  const identity = value => value

  // Replicate LiveTraderView functions under test
  function conditionLabel(state) {
    const map = { rejected: '已拒绝开仓' }
    return map[(state || '').toLowerCase()] || state
  }
  function formatWaitBars(barsWaited, maxWaitBars) {
    const waited = barsWaited ?? 0
    if (maxWaitBars == null || maxWaitBars >= 999999 || maxWaitBars <= 0) {
      return `已等待 ${waited} 根K线 (不限)`
    }
    return `已等待 ${waited} / ${maxWaitBars} 根K线`
  }
  function isConditionRejected(state) {
    return (state || '').toLowerCase() === 'rejected'
  }
  function getNoteCategory(note) {
    if (note === 'unfilled') return pool.chaseRejectionFallback.category
    return '说明'
  }
  function formatNoteText(note) {
    if (note === 'unfilled') return pool.chaseRejectionFallback.text
    return note
  }
  function getNoteTooltip(note) {
    if (note === 'unfilled') return pool.chaseRejectionFallback.tooltip
    return note
  }

  const context = {
    trader: store,
    revisionByKey: new Map([['p3-v3', {}]]),
    revisionLabels: { 'p3-v3': 'P3 V3 / 配置 1' },
    conditionRevision: row => row.strategy_version,
    openRevisions() {},
    getInstrumentName: () => 'PVC 2701',
    dirLabel: (d) => (d === 'up' ? '做多' : '做空'),
    conditionBadgeType: () => 'error',
    conditionLabel,
    fmtPrice: (v) => (v != null ? String(v) : '—'),
    formatCondTs: identity,
    isWarningNote: () => true,
    getNoteCategory,
    formatNoteText,
    getNoteTooltip,
    formatWaitBars,
    isConditionRejected,
    isConditionClosing: () => false,
    conditionPage: 1, conditionPageSize: 50, conditionPageCount: 1,
    get pagedConditionPool() { return store.conditionPool },
    get conditionRange() { return { start: 1, end: store.conditionPool.length } },
    onConditionPageChange() {},
    AlertTriangle: {},
    Bolt: {},
    ExternalLink: {},
    InfoCircle: {},
  }

  const app = Vue.createSSRApp({ render() { return render(context, []) } })
  for (const name of ['n-tag', 'n-tooltip', 'n-icon', 'n-button', 'n-empty']) {
    app.component(name, {
      setup(_, { slots }) {
        return () => Vue.h('span', [...(slots.trigger?.() || []), ...(slots.default?.() || [])])
      },
    })
  }

  const html = await renderToString(app)
  assert.match(html, /PVC 2701/)
  assert.match(html, /P3 V3 \/ 配置 1/)
  assert.match(html, /已拒绝开仓/)
  assert.ok(!html.includes('等待重试'), 'Should not display misleading 等待重试')
  assert.match(html, /已等待 1 根K线 \(不限\)/)
  assert.ok(!html.includes('18446744073709552000'), 'Should not leak overflowed usize::MAX')
  assert.match(html, /追价保护/)
  assert.match(html, /报单前价格超追价限制，信号终止/)
  assert.match(html, /拟报限价 5112 低于追价下限 5112\.7，信号终止/)
  assert.match(html, /卖一价 4199 高于追价上限 4193\.219，信号终止/)
  assert.match(html, /触价检查。计划入场价 4187，允许偏离 6\.219 点，本次超出 5\.781 点。/)
  assert.match(html, /触价后被拒/)
})

test('resolveEventId resolves candidate strategy trades with signal_evidence but blocks pre-v3-archive', () => {
  const { store } = setup()
  const resolve = store.resolveEventId

  // 1. Candidate strategy trade with plan evidence and event_id (e.g. P3 id=8177)
  const candidateTrade = {
    event_id: 8177,
    signal_evidence: {
      id: 8177,
      entry_score: 3.33,
      p3: { approved_lots: 2 },
      candidate: { instrument: 'MA701' }
    }
  }
  assert.equal(resolve(candidateTrade), 8177)

  // 2. Candidate trade where event_id is only in signal_evidence.id
  const candidateTradeEvidenceOnly = {
    event_id: null,
    signal_evidence: {
      id: 8177,
      p3: {}
    }
  }
  assert.equal(resolve(candidateTradeEvidenceOnly), 8177)

  // 3. True pre-v3 archive where SQLite event was purged during upgrade
  const preV3Trade = {
    event_id: 2809,
    signal_evidence: {
      origin: 'pre-v3-archive',
      event_id: 2809,
      signal: { entry: 3140 }
    }
  }
  assert.equal(resolve(preV3Trade), null)

  // 4. Normal N_STRATEGY trade without signal_evidence
  const normalTrade = {
    event_id: 8142,
    signal_evidence: null
  }
  assert.equal(resolve(normalTrade), 8142)
})

test('chaseRejectionNote includes formatted rejection check and quote timestamps when available', () => {
  const { pool } = setup()
  // 2026-12-01 13:30:03 Asia/Shanghai = 2026-12-01T05:30:03Z -> 1796103003
  // 2026-12-01 13:30:01 Asia/Shanghai = 2026-12-01T05:30:01Z -> 1796103001
  const note = pool.chaseRejectionNote({
    reason: 'unfilled',
    at: 1796103003,
    chase_limit: {
      phase: 'trigger_quote',
      side: 'buy',
      price_source: 'ask',
      checked_price: 4373,
      reference_price: 4350,
      limit_price: 4355.159,
      max_deviation: 5.159,
      excess: 17.841,
      quote: { timestamp: 1796103001 },
    },
  })
  assert.ok(note)
  assert.match(note.text, /卖一价 4373 高于追价上限 4355\.159，信号终止（检查于 12-01 13:30:03）/)
  assert.match(note.tooltip, /触价检查。计划入场价 4350，允许偏离 5\.159 点，本次超出 17\.841 点。 检查时间 12-01 13:30:03，盘口行情 12-01 13:30:01。/)
})

test('positionQuotes survive unrelated deltas, reset on flat/switch, and aggregate broker coverage only', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  api.traderInstanceRequest = async (_op, id) => ({
    ...snapshot(),
    instance_id: id,
    _stream_id: 's1',
    _revision: 1,
    broker_positions: [
      {
        instrument_id: 'pb2611', direction: 'buy', position: 2, today_position: 2, yd_position: 0,
        open_cost: 1000, position_cost: 1000, position_profit: 10, margin: 10, volume_multiple: 10,
      },
      {
        instrument_id: 'zz2609', direction: 'sell', position: 1, today_position: 1, yd_position: 0,
        open_cost: 500, position_cost: 500, position_profit: -25, margin: 10,
      },
    ],
    managed_positions: [
      {
        id: 'managed-only', instrument_id: 'pb2611', direction: 'down', volume: 1,
        fill_price: 100, is_closed: false,
      },
    ],
    position_quotes: {
      PB2611: { price: 110, timestamp: 1797000000, valid: true },
      ZZ2609: { price: 480, timestamp: 1797000000, valid: true },
    },
  })

  await store.selectInstance('p3')
  // refresh() sets lastPushAt baseline from the REST snapshot immediately.
  assert.ok(store.lastPushAt > 0)
  // Verified volume_multiple (10) overrides DEFAULT_MULTIPLIERS.PB (5): (110*10*2 - 1000) = 1200.
  // Unknown product ZZ2609 without verified volume_multiple falls back to broker position_profit (-25).
  assert.equal(store.combinedPositions[0].position_profit, 1200)
  assert.equal(store.combinedPositions[0].profit_is_estimated, true)
  assert.equal(store.combinedPositions[1].position_profit, -25)
  assert.equal(store.combinedPositions[1].profit_is_estimated, false)
  // Unmatched managed row is excluded from both numerator and denominator.
  assert.deepEqual({ ...store.estimatedPositionSummary }, {
    totalProfit: 1200,
    estimatedCount: 1,
    brokerCount: 2,
  })

  // Unrelated diagnostic delta preserves positionQuotes.
  store.applyInstanceDelta({
    instance_id: 'p3',
    delta: {
      stream_id: 's1',
      base_revision: 1,
      revision: 2,
      changes: { execution_error: null },
    },
  })
  assert.equal(store.positionQuotes.PB2611.price, 110)
  assert.equal(store.estimatedPositionSummary.totalProfit, 1200)

  // Closing the last position clears position_quotes and summary resets to null / 0.
  store.applyInstanceDelta({
    instance_id: 'p3',
    delta: {
      stream_id: 's1',
      base_revision: 2,
      revision: 3,
      changes: { broker_positions: [], managed_positions: [], position_quotes: {} },
    },
  })
  assert.deepEqual({ ...store.positionQuotes }, {})
  assert.deepEqual({ ...store.estimatedPositionSummary }, {
    totalProfit: null,
    estimatedCount: 0,
    brokerCount: 0,
  })
})

test('overview isolates real from simnow/paper by default, deduplicates accounts, tracks cursor gaps, and handles paper/multi-lot', async () => {
  const saved = new Map()
  const timeModule = { exports: {}, Date, Intl, require: () => ({ calcTradeRecordPnlAmount: () => 0 }) }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/tradeTime.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, timeModule)
  const poolModule = { exports: {} }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/conditionPool.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, poolModule)
  const events = new Map()
  let overviewCalls = []
  let resolveInflightOverview = null
  const api = {
    getTraderSnapshot: async () => snapshot(),
    traderInstanceRequest: async (op, _id, payload) => {
      if (op === 'list') {
        return {
          default_instance_id: 'default',
          instances: [
            { instance: { id: 'default', name: '实盘主策略' }, account: { id: 'a1', kind: 'ctp', broker_id: '8000', user_id: '1001' }, paused: false },
            { instance: { id: 'p3-sim', name: 'P3 SimNow' }, account: { id: 'a2', kind: 'ctp', broker_id: '9999', user_id: '2002' }, paused: false },
            { instance: { id: 'paper-1', name: '本地模拟' }, account: { id: 'a3', kind: 'paper' }, paused: false },
          ],
        }
      }
      if (op === 'overview') {
        overviewCalls.push(payload?.ids || [])
        if (resolveInflightOverview) {
          return await new Promise((resolve) => { resolveInflightOverview = resolve })
        }
        return {
          instances: [
            {
              instance_id: 'default', name: '实盘主策略', account_id: 'a1', account_kind: 'ctp',
              trading_environment: 'real', account_identity: 'ctp:8000:1001',
              overview_ready: true, _stream_id: 'st-real', _revision: 10, paused: false, bridge_online: true,
              health: { ready: true, sync_pending: false },
              account: { balance: 100000, available: 80000, margin: 20000, position_profit: 100, updated_at: 1000 },
              broker_positions: [
                { instrument_id: 'pb2611', direction: 'buy', position: 2, today_position: 2, yd_position: 0, open_cost: 1000, position_cost: 1000, position_profit: 10, margin: 500, volume_multiple: 5 },
              ],
              managed_positions: [
                { id: 'm1', instrument_id: 'pb2611', direction: 'up', volume: 1, fill_price: 100, is_closed: false },
                { id: 'm2', instrument_id: 'pb2611', direction: 'up', volume: 1, fill_price: 100, is_closed: false },
              ],
              position_quotes: { PB2611: { price: 115, timestamp: 1000, valid: true } },
              statistics: { total_trades: 8, today_closed_count: 3 },
            },
            {
              instance_id: 'p3-sim', name: 'P3 SimNow', account_id: 'a2', account_kind: 'ctp',
              trading_environment: 'simnow', account_identity: 'ctp:9999:2002',
              overview_ready: true, _stream_id: 'st-sim', _revision: 5, paused: false, bridge_online: true,
              health: { ready: true, sync_pending: false },
              account: { balance: 50000, available: 45000, margin: 5000, position_profit: 20, updated_at: 1000 },
              broker_positions: [], managed_positions: [], position_quotes: {},
              statistics: { total_trades: 2, today_closed_count: 1 },
            },
            {
              instance_id: 'paper-1', name: '本地模拟', account_id: 'a3', account_kind: 'paper',
              trading_environment: 'paper', account_identity: 'paper:a3',
              overview_ready: true, _stream_id: 'st-paper', _revision: 3, paused: false, bridge_online: true,
              health: { ready: true, sync_pending: false },
              account: { balance: 20000, available: 18000, curr_margin: 2000, position_profit: 330, updated_at: 1000 },
              broker_positions: [
                { instrument_id: 'pb2611', direction: 'buy', position: 1, today_position: 1, yd_position: 0, open_cost: 100, position_cost: 0, position_profit: 330, margin: 2000 },
              ],
              managed_positions: [], position_quotes: {},
              statistics: { total_trades: 4, today_closed_count: 2 },
            },
          ].filter((row) => !payload?.ids?.length || payload.ids.includes(row.instance_id)),
        }
      }
      return snapshot()
    },
  }
  const context = {
    exports: {}, Date, console, setTimeout, clearTimeout,
    localStorage: { getItem: (k) => saved.get(k) ?? null, setItem: (k, v) => saved.set(k, v) },
    setInterval: () => 1, clearInterval: () => {},
    require(name) {
      if (name === 'pinia') return { defineStore: (_, options) => () => {
        const store = options.state()
        for (const [key, action] of Object.entries(options.actions)) store[key] = action.bind(store)
        for (const [key, getter] of Object.entries(options.getters)) {
          Object.defineProperty(store, key, { get: () => getter.call(store, store) })
        }
        return store
      } }
      if (name === '@tauri-apps/api/event') return { listen: async (n, h) => { events.set(n, h); return () => events.delete(n) } }
      if (name === '../services/api') return { api }
      if (name === '../utils/notify') return { notify: { success() {}, error() {} } }
      if (name === '../utils/tradingHours') return { isMarketTradingWindow: () => true }
      if (name === '../utils/conditionPool') return poolModule.exports
      if (name === '../utils/tradeTime') return timeModule.exports
      if (name === '../utils/multipliers') return { DEFAULT_MULTIPLIERS: { PB: 5 }, getSymbolPrefix: (s) => s.match(/^[a-z]+/i)?.[0].toUpperCase() }
      throw Error(`Unexpected module ${name}`)
    },
  }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/stores/liveTrader.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, context)
  const store = context.exports.useLiveTraderStore()
  await store.startRealtime()
  await store.enterOverview()
  assert.equal(store.viewMode, 'overview')

  // Default selects ONLY real ('default'), never SimNow or Paper.
  assert.deepEqual([...store.overviewSelectedIds], ['default'])
  assert.equal(store.overviewSummary.hasMixedSim, false)
  assert.equal(store.overviewSummary.balance, 100000)
  assert.equal(store.overviewSummary.todayClosedCount, 3)
  assert.equal(store.overviewSummary.estimatedTotal, 150) // (115*5*2 - 1000) = 150
  assert.equal(store.overviewRows[0].positions[0].matched_managed_count, 2)

  // Non-overview delta advances revision without dropping quotes or forcing resync.
  await events.get('trader-instance-delta')({ payload: {
    instance_id: 'default',
    delta: { stream_id: 'st-real', base_revision: 10, revision: 11, changes: { conditions: [] } },
  } })
  assert.equal(store.overviewCursors.default.revision, 11)
  assert.equal(store.overviewCursors.default.needsResync, false)

  // Heartbeat with matching revision updates account.updated_at cleanly.
  await events.get('trader-instance-heartbeat')({ payload: {
    instance_id: 'default',
    heartbeat: { stream_id: 'st-real', revision: 11, account_updated_at: 1015 },
  } })
  assert.equal(store.overviewById.default.account.updated_at, 1015)

  // Adding SimNow and Paper marks mixed simulation funds and tracks Paper ledger separately.
  store.setOverviewSelectedIds(['default', 'p3-sim', 'paper-1'])
  await new Promise((r) => setTimeout(r, 10))
  assert.equal(store.overviewSummary.hasMixedSim, true)
  assert.equal(store.overviewSummary.balance, 170000)
  assert.equal(store.overviewSummary.margin, 27000)
  assert.equal(store.overviewSummary.brokerCount, 1) // paper excluded from 1Hz execution coverage
  assert.equal(store.overviewSummary.paperLedgerTotal, 330)
  assert.equal(store.overviewSummary.todayClosedCount, 6)

  // Preset 'real' strips SimNow & Paper and persists selection.
  store.selectOverviewPreset('real')
  assert.deepEqual([...store.overviewSelectedIds], ['default'])
  assert.equal(saved.get('ntrend_overview_instance_ids'), '["default"]')

  // Stream disconnect marks bridge_online false, retains last row numbers, excludes from valid totals.
  await events.get('trader-stream-disconnected')({})
  assert.equal(store.overviewById.default.account.balance, 100000)
  assert.equal(store.overviewSummary.validAccountCount, 0)
  assert.equal(store.overviewSummary.balance, null)

  // Revision gap triggers needsResync.
  await events.get('trader-instance-delta')({ payload: {
    instance_id: 'default',
    delta: { stream_id: 'st-real', base_revision: 99, revision: 100, changes: { bridge_online: true } },
  } })
  assert.equal(store.overviewCursors.default.needsResync, true)

  // Defensive whole-account dedup: duplicate account_identity picks freshest without doubling funds.
  store.overviewSelectedIds = ['default', 'dup-real']
  store.overviewById['dup-real'] = { ...store.overviewById.default, instance_id: 'dup-real' }
  store.overviewById.default = { ...store.overviewById.default, bridge_online: true }
  store.overviewCursors.default = { streamId: 'st-real', revision: 11, lastStreamAt: Date.now(), needsResync: false, pushGeneration: 1 }
  store.overviewCursors['dup-real'] = { streamId: 'st-dup', revision: 1, lastStreamAt: Date.now(), needsResync: false, pushGeneration: 0 }
  assert.equal(store.overviewSummary.dedupedAccounts, true)
  assert.equal(store.overviewSummary.totalAccountCount, 1)
  assert.equal(store.overviewSummary.balance, 100000)

  // Clicking back on the previously selected instance exits overview into instance mode.
  await store.selectInstance('default')
  assert.equal(store.viewMode, 'instance')
  assert.equal(store.selectedInstanceId, 'default')
})

test('view state localStorage remembers overview/instance/tab across reopen and protects pinned popout windows', async () => {
  const saved = new Map()
  const requested = []
  const timeModule = { exports: {}, Date, Intl, require: () => ({ calcTradeRecordPnlAmount: () => 0 }) }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/tradeTime.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, timeModule)
  const poolModule = { exports: {} }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/conditionPool.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, poolModule)
  const makeStore = () => {
    const api = {
      getTraderSnapshot: async () => snapshot(),
      traderInstanceRequest: async (op, id) => {
        requested.push([op, id])
        if (op === 'list') {
          return {
            default_instance_id: 'default',
            instances: [
              { instance: { id: 'default', name: '主策略' }, account: { id: 'a1', kind: 'ctp', broker_id: '8000', user_id: '1001' }, paused: false },
              { instance: { id: 'p3', name: 'P3' }, account: { id: 'a2', kind: 'ctp', broker_id: '8000', user_id: '1002' }, paused: false },
            ],
          }
        }
        if (op === 'overview') return { instances: [] }
        return { ...snapshot(), instance_id: id }
      },
    }
    const context = {
      exports: {}, Date, console, setTimeout, clearTimeout,
      localStorage: { getItem: (k) => saved.get(k) ?? null, setItem: (k, v) => saved.set(k, v) },
      setInterval: () => 1, clearInterval: () => {},
      require(name) {
        if (name === 'pinia') return { defineStore: (_, options) => () => {
          const store = options.state()
          for (const [key, action] of Object.entries(options.actions)) store[key] = action.bind(store)
          for (const [key, getter] of Object.entries(options.getters)) {
            Object.defineProperty(store, key, { get: () => getter.call(store, store) })
          }
          return store
        } }
        if (name === '@tauri-apps/api/event') return { listen: async () => () => {} }
        if (name === '../services/api') return { api }
        if (name === '../utils/notify') return { notify: { success() {}, error() {} } }
        if (name === '../utils/tradingHours') return { isMarketTradingWindow: () => true }
        if (name === '../utils/conditionPool') return poolModule.exports
        if (name === '../utils/tradeTime') return timeModule.exports
        if (name === '../utils/multipliers') return { DEFAULT_MULTIPLIERS: { PB: 5 }, getSymbolPrefix: (s) => s.match(/^[a-z]+/i)?.[0].toUpperCase() }
        throw Error(`Unexpected module ${name}`)
      },
    }
    vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/stores/liveTrader.ts', 'utf8'), {
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
    }).outputText, context)
    return context.exports.useLiveTraderStore()
  }

  // 1. Entering overview saves viewMode='overview'; reopening restores overview directly.
  const first = makeStore()
  await first.enterOverview()
  const reopenedOverview = makeStore()
  reopenedOverview.restoreViewState()
  assert.equal(reopenedOverview.viewMode, 'overview')
  requested.length = 0
  await reopenedOverview.loadAll()
  assert.ok(requested.some(([op]) => op === 'overview'))
  assert.ok(!requested.some(([op]) => op === 'snapshot'))

  // 2. Selecting instance p3 + sub-tab history persists and restores both.
  await first.selectInstance('p3')
  first.setActiveTab('history')
  const reopenedInstance = makeStore()
  reopenedInstance.restoreViewState()
  assert.equal(reopenedInstance.viewMode, 'instance')
  assert.equal(reopenedInstance.selectedInstanceId, 'p3')
  assert.equal(reopenedInstance.activeTab, 'history')

  // 3. Deleted saved instance falls back to default_instance_id cleanly.
  saved.set('ntrend_trader_view_state', JSON.stringify({ viewMode: 'instance', instanceId: 'deleted-id', activeTab: 'orders' }))
  const reopenedFallback = makeStore()
  reopenedFallback.restoreViewState()
  await reopenedFallback.loadAll()
  assert.equal(reopenedFallback.selectedInstanceId, 'default')
  assert.equal(reopenedFallback.activeTab, 'orders')

  // 4. Pinned popout window never overwrites main window's saved overview state.
  await first.enterOverview()
  const popout = makeStore()
  popout.viewStatePinnedToWindow = true
  await popout.selectInstance('p3')
  popout.setActiveTab('conditions')
  const checkMain = makeStore()
  checkMain.restoreViewState()
  assert.equal(checkMain.viewMode, 'overview')
})

test('shared manual instance order synchronizes top tabs, overview selection, subset drag, and localStorage', async () => {
  const saved = new Map()
  const timeModule = { exports: {}, Date, Intl, require: () => ({ calcTradeRecordPnlAmount: () => 0 }) }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/tradeTime.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, timeModule)
  const poolModule = { exports: {} }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/utils/conditionPool.ts', 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText, poolModule)

  let catalogIds = ['p2', 'p4', 'p3', 'proto']
  const buildRow = (id) => ({
    instance: { id, name: id.toUpperCase() },
    account: { id, kind: 'ctp', broker_id: id === 'p3' ? '8000' : '9999', user_id: id },
    strategy: { strategy_id: 'n_pattern', code_version: 1 },
    paused: false,
  })
  const makeStore = () => {
    const events = new Map()
    const api = {
      getTraderSnapshot: async () => snapshot(),
      traderInstanceRequest: async (op, _id, payload) => {
        if (op === 'list') {
          return { default_instance_id: 'p3', instances: catalogIds.map(buildRow) }
        }
        if (op === 'overview') {
          return {
            instances: (payload?.ids || catalogIds).map((id) => ({
              instance_id: id,
              name: id.toUpperCase(),
              account_id: id,
              account_kind: 'ctp',
              trading_environment: id === 'p3' ? 'real' : 'simnow',
              account_identity: `ctp:${id}`,
              overview_ready: true,
              _stream_id: `st-${id}`,
              _revision: 1,
              paused: false,
              bridge_online: true,
              health: { ready: true, sync_pending: false },
              account: { balance: 10000, available: 8000, margin: 2000, position_profit: 0, updated_at: 1000 },
              broker_positions: [],
              managed_positions: [],
              position_quotes: {},
              statistics: { total_trades: 0, today_closed_count: 0 },
            })),
          }
        }
        return snapshot()
      },
    }
    const context = {
      exports: {}, Date, console, setTimeout, clearTimeout,
      localStorage: { getItem: (k) => saved.get(k) ?? null, setItem: (k, v) => saved.set(k, v) },
      setInterval: () => 1, clearInterval: () => {},
      require(name) {
        if (name === 'pinia') return { defineStore: (_, options) => () => {
          const store = options.state()
          for (const [key, action] of Object.entries(options.actions)) store[key] = action.bind(store)
          for (const [key, getter] of Object.entries(options.getters)) {
            Object.defineProperty(store, key, { get: () => getter.call(store, store) })
          }
          return store
        } }
        if (name === '@tauri-apps/api/event') return { listen: async (n, h) => { events.set(n, h); return () => events.delete(n) } }
        if (name === '../services/api') return { api }
        if (name === '../utils/notify') return { notify: { success() {}, error() {} } }
        if (name === '../utils/tradingHours') return { isMarketTradingWindow: () => true }
        if (name === '../utils/conditionPool') return poolModule.exports
        if (name === '../utils/tradeTime') return timeModule.exports
        if (name === '../utils/multipliers') return { DEFAULT_MULTIPLIERS: { PB: 5 }, getSymbolPrefix: (s) => s.match(/^[a-z]+/i)?.[0].toUpperCase() }
        throw Error(`Unexpected module ${name}`)
      },
    }
    vm.runInNewContext(ts.transpileModule(fs.readFileSync('src/stores/liveTrader.ts', 'utf8'), {
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
    }).outputText, context)
    return context.exports.useLiveTraderStore()
  }

  const store = makeStore()
  await store.enterOverview()
  store.selectOverviewPreset('all')
  assert.deepEqual([...store.orderedCatalogInstances.map((r) => r.instance.id)], ['p2', 'p4', 'p3', 'proto'])
  assert.deepEqual([...store.overviewSelectedIds], ['p2', 'p4', 'p3', 'proto'])

  // 1. Reordering from top tabs updates both orderedCatalogInstances and overviewSelectedIds + overviewRows.
  store.setInstanceOrder(['p3', 'proto', 'p2', 'p4'])
  assert.deepEqual([...store.orderedCatalogInstances.map((r) => r.instance.id)], ['p3', 'proto', 'p2', 'p4'])
  assert.deepEqual([...store.overviewSelectedIds], ['p3', 'proto', 'p2', 'p4'])

  // 2. Unselecting 'proto' in overview, then dragging subset ['p4', 'p3', 'p2'] preserves 'proto' in its slot.
  store.toggleOverviewInstance('proto')
  assert.deepEqual([...store.overviewSelectedIds], ['p3', 'p2', 'p4'])
  store.applyOverviewSubsetOrder(['p4', 'p3', 'p2'])
  assert.deepEqual([...store.orderedCatalogInstances.map((r) => r.instance.id)], ['p4', 'proto', 'p3', 'p2'])
  assert.deepEqual([...store.overviewSelectedIds], ['p4', 'p3', 'p2'])

  // 3. Re-adding 'proto' puts it back in its shared ordered position instead of appending to the end.
  store.toggleOverviewInstance('proto')
  assert.deepEqual([...store.overviewSelectedIds], ['p4', 'proto', 'p3', 'p2'])

  // 4. Persisted order survives reopen and merges newly added / removes deleted instances cleanly.
  catalogIds = ['p2', 'p3', 'proto', 'new1'] // 'p4' removed, 'new1' added
  const reopened = makeStore()
  await reopened.loadInstances()
  assert.deepEqual([...reopened.orderedCatalogInstances.map((r) => r.instance.id)], ['proto', 'p3', 'p2', 'new1'])
  assert.deepEqual([...reopened.overviewSelectedIds], ['proto', 'p3', 'p2'])
})

test('combinedPositions computes open_profit alongside mark-to-market profit for overnight positions', () => {
  const { store } = setup()
  store.bridgeOnline = true
  store.lastPushAt = Date.now()
  store.now = store.lastPushAt
  store.tradingEnvironment = 'simnow'
  store.health = { ready: true, healthy: true, sync_pending: false }

  // 1. 1Hz estimated mode: OI701 short 1 yd lot, open_cost=99400 (9940), position_cost=98850 (9885), live=9790 -> MtM +950, open +1500.
  store.brokerPositions = [
    {
      instrument_id: 'OI701',
      direction: 'sell',
      position: 1,
      today_position: 0,
      yd_position: 1,
      open_cost: 99400,
      position_cost: 98850,
      position_profit: 940,
      margin: 13839,
      volume_multiple: 10,
    },
    {
      instrument_id: 'CJ705',
      direction: 'sell',
      position: 1,
      today_position: 1,
      yd_position: 0,
      open_cost: 27625,
      position_cost: 27625,
      position_profit: -50,
      margin: 4972.5,
      volume_multiple: 5,
    },
  ]
  store.positionQuotes = {
    OI701: { price: 9790, timestamp: Math.floor(Date.now() / 1000), valid: true },
    CJ705: { price: 5535, timestamp: Math.floor(Date.now() / 1000), valid: true },
  }
  const [oiEst, cjEst] = store.combinedPositions
  assert.equal(oiEst.profit_is_estimated, true)
  assert.equal(oiEst.position_profit, 950)
  assert.equal(oiEst.open_profit, 1500)
  assert.equal(oiEst.has_overnight_basis_diff, true)
  assert.equal(cjEst.position_profit, -50)
  assert.equal(cjEst.open_profit, -50)
  assert.equal(cjEst.has_overnight_basis_diff, false)

  // 2. Counter fallback mode (stale/invalid quote): OI701 counter MtM=940 -> open_profit=1490.
  store.positionQuotes = {
    OI701: { price: 9790, timestamp: Math.floor(Date.now() / 1000) - 20, valid: false },
  }
  const [oiCounter] = store.combinedPositions
  assert.equal(oiCounter.profit_is_estimated, false)
  assert.equal(oiCounter.position_profit, 940)
  assert.equal(oiCounter.open_profit, 1490)
  assert.equal(oiCounter.has_overnight_basis_diff, true)
})

test('scoped default uses a paged versioned index and retrieves only the requested full rows', async () => {
  const { store, api, events } = setup()
  store.instancesSupported = true
  const requests = []
  api.traderInstanceRequest = async (op, id, query) => {
    assert.equal(id, 'default')
    assert.equal(op, 'archive')
    requests.push(query)
    if (query.kind === 'index') {
      const n = query.page - 1
      return { version: 'v1', total: 2, items: [{ _index: n, id: String(n), condition_order_id: 'c' + n,
        exit_reason: n ? 'stop' : 'target', exit_ts: '2026-12-23 12:00:00', realized_pnl_amount: n ? 20 : 10 }] }
    }
    return { version: 'v1', total: 2, items: [{ id: '1', condition_order_id: 'c1', user_note: 'proof' }],
      conditions: [{ id: 'c1', event_id: 128 }] }
  }
  await store.startRealtime()
  store.applySnapshot({ ...snapshot(), _stream_id: 's', _revision: 1, history_version: 'v1', conditions: [{ id: 'live', state: 'pending' }] })
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(store.totalRealizedPnlAmount, 30)
  store.filterReason = 'stop'
  assert.equal(store.filteredHistory.length, 1)
  assert.equal(requests.length, 2)
  await store.loadHistoryDetails(store.filteredHistory)
  assert.equal(requests[2].indices, '1')
  assert.equal(store.detailRows['1'].user_note, 'proof')
  assert.equal(store.resolveEventId(store.detailRows['1']), 128)
  events.get('trader-instance-delta')({payload:{ instance_id: 'default', delta: {stream_id:'s', base_revision:1, revision:2,
    changes:{ account:{ balance: 2000 } }, conditions_patch:{remove:['live'],upsert:[]} } }})
  assert.equal(store.conditions.length, 0)
  assert.equal(store.history.length, 2)
  assert.equal(store.account.balance, 2000)
  assert.equal(requests.length, 3)
  store.stopRealtime()
})

test('late archive responses cannot mix instance generations or roll back a newer history version', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  let release
  api.traderInstanceRequest = async (op, id, q) => {
    if (op === 'snapshot') return { ...snapshot(), instance_id: id }
    if (q.version === 'old') return new Promise(resolve => { release = resolve })
    return { version: q.version, total: 1, items: [{ id: 'new', _index: 0 }] }
  }
  const old = store.loadHistoryIndex('old')
  await store.loadHistoryIndex('new')
  release({ version: 'old', total: 1, items: [{ id: 'old', _index: 0 }] })
  await old
  assert.equal(store.history[0].id, 'new')
  const stale = store.loadHistoryIndex('old')
  await store.selectInstance('other')
  release({ version: 'old', total: 1, items: [{ id: 'old', _index: 0 }] })
  await stale
  assert.equal(store.history.length, 0)
  assert.equal(store.historyVersion, '')
})

test('missing revision isolates trader, rejects new entry and keeps emergency cancellation available', async () => {
  const { store, api, events } = setup()
  store.instancesSupported = true
  const actions = []
  let release
  api.traderInstanceRequest = async (op, id, q) => {
    if (op === 'snapshot') return new Promise(resolve => { release = resolve })
    actions.push(q.action)
  }
  await store.startRealtime()
  store.applySnapshot({ ...snapshot(), _stream_id: 's', _revision: 2 })
  events.get('trader-instance-delta')({payload:{ instance_id: 'default', delta: {stream_id:'s', base_revision:4, revision:5,changes:{} } }})
  assert.equal(store.tradeStale, true)
  assert.equal(store.isReady, false)
  await store.confirmCondition('unsafe')
  await assert.rejects(store.instanceAction({ action: 'resume' }, false))
  await store.instanceAction({ action: 'cancel_all' }, false)
  assert.deepEqual(actions, ['cancel_all'])
  release({ ...snapshot(), _stream_id: 's', _revision: 5 })
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(store.isReady, true)
  assert.equal(store.tradeStale, false)
  assert.equal(store.instanceRevision, 5)
  store.stopRealtime()
})

test('absence from the live set is never enough to confirm a close', async () => {
  const { store, api } = setup()
  store.historyTarget = 'v1'
  store.closeRequest = { status: 'accepted', positionIds: ['a', 'b'] }
  let calls = 0
  api.traderInstanceRequest = async (op, id, q) => {
    assert.equal(q.kind, 'closed_ids')
    return { items: ++calls === 1 ? ['a'] : ['a','b'], total: 2 }
  }
  await store.verifyClosed()
  assert.equal(store.confirmedClosed.includes('b'), false)
  await store.verifyClosed()
  assert.equal(store.confirmedClosed.includes('b'), true)
})

test('summary-only updates never overwrite the detail cache and hidden windows do no recovery reads', async () => {
  const { store, api, events } = setup()
  let reads = 0
  api.getTraderSnapshot = async () => { reads++; return { ...snapshot(), _stream_id: 's', _revision: 2 } }
  await store.startRealtime()
  store.applySnapshot({ ...snapshot(), _stream_id:'s', _revision:1 })
  store.suspended = true
  events.get('trader-resync-needed')({})
  assert.equal(reads, 0)
  store.suspended = false
  events.get('trader-instance-delta')({payload:{instance_id:'default',overview_only:true,
    delta:{stream_id:'s',base_revision:1,revision:2,changes:{account:{balance:0}}}}})
  assert.equal(reads, 1)
  assert.equal(store.account.balance, 1000)
  store.stopRealtime()
})

test('rejections leave the live stream but stay visible once in the condition pool', async () => {
  const { store, api } = setup()
  let reads = 0
  api.traderInstanceRequest = async (op, instance, query) => {
    assert.equal(query.kind, 'rejected')
    reads++
    return { version: 'r1', total: 1, items: [{id:'rejected',state:'rejected'}] }
  }
  store.applySnapshot({ ...snapshot(), conditions: [{ id:'pending', state:'pending' }], rejected_version:'r1' })
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(store.activeConditions.length,2)
  assert.equal(store.conditions.length,1)
  await store.loadRejections('r1')
  assert.equal(reads,1)
  await store.loadRejections(null)
  assert.equal(store.activeConditions.length,1)
})

test('a failed second index page preserves the previous complete version and retries cleanly', async () => {
  const { store, api } = setup()
  store.history = [{ id:'prior' }]
  store.historyVersion = 'prior'
  let fail = true
  api.traderInstanceRequest = async (op, id, q) => {
    if (q.page === 2 && fail) throw Error('read failed')
    return { version:q.version, total:2, items:[{ id:String(q.page), _index:q.page-1 }] }
  }
  await store.loadHistoryIndex('next')
  assert.equal(store.historyVersion, 'prior')
  assert.equal(store.history[0].id, 'prior')
  assert.match(store.historyError, /read failed/)
  fail = false
  await store.loadHistoryIndex('next')
  assert.equal(store.historyVersion, 'next')
  assert.equal(store.history.length, 2)
  assert.equal(store.historyError, '')
})

test('invalidated server cache never starts an archive read with a temporary version', async () => {
  const { store, api } = setup()
  store.instancesSupported = true
  const requests = []
  api.traderInstanceRequest = async op => {
    requests.push(op)
    return { ...snapshot(), history_version:'temporary' }
  }
  await store.refresh()
  assert.equal(store.tradeStale, true)
  assert.deepEqual(requests, ['snapshot'])
  assert.equal(store.historyTarget, '')
  api.traderInstanceRequest = async op => op === 'snapshot'
    ? { ...snapshot(), _stream_id:'real', _revision:3, history_version:'published' }
    : { version:'published',total:0,items:[] }
  await store.refresh()
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(store.tradeStale, false)
  assert.equal(store.historyVersion, 'published')
})
