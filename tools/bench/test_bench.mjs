#!/usr/bin/env node
/** Tests for the measuring parts of the mock gateway: node tools/bench/test_bench.mjs */
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { EventEmitter, on, once } from 'node:events'
import http from 'node:http'
import path from 'node:path'
import readline from 'node:readline'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'

import { benchTurn, Deflate, tokens, Traffic } from './gateway_bench.mjs'

const GATEWAY = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../mock_gateway.mjs')
const TOKEN = 'synthetic-bench-token'
const LIST = '/api/sessions?limit=100&profile=primary-agent'

async function gateway(t, ...flags) {
  const child = spawn(process.execPath, [GATEWAY, '--token', TOKEN, ...flags], { stdio: ['ignore', 'pipe', 'inherit'] })
  t.after(() => child.kill())
  const [line] = await new Promise((ok) => readline.createInterface({ input: child.stdout }).once('line', (l) => ok([l])))
  return JSON.parse(line)
}

function get(url, headers = {}) {
  return new Promise((ok, fail) => {
    const req = http.get(url, { agent: false, headers: { 'X-Hermes-Session-Token': TOKEN, ...headers } }, (res) => {
      const parts = []
      res.on('data', (d) => parts.push(d))
      res.on('end', () => ok({ status: res.statusCode, headers: res.headers, body: Buffer.concat(parts) }))
    })
    req.on('error', fail)
  })
}

function upgrade(ready) {
  const headers = {
    Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': '13', 'Sec-WebSocket-Key': Buffer.alloc(16).toString('base64'),
    'Sec-WebSocket-Extensions': 'permessage-deflate; client_max_window_bits', 'X-Hermes-Session-Token': TOKEN,
  }
  return new Promise((ok, fail) => {
    const req = http.get(`${ready.url}/api/ws?token=${TOKEN}`, { headers })
    req.on('upgrade', (res, socket) => ok({ res, socket }))
    req.on('response', (res) => fail(new Error(`status ${res.statusCode}`)))
    req.on('error', fail)
  })
}

test('usage follows token offsets even when one flush spans multiple seconds', (t) => {
  t.mock.timers.enable({ apis: ['Date', 'setInterval', 'setTimeout'], now: 10000 })
  for (const ticks of [[2033], [990, 33, 990]]) {
    const turn = { timers: [], partialText: '' }
    const usage = []
    let offset = 0
    let duration
    benchTurn('bench stream 2 75', turn, {
      event(type, p) {
        if (type === 'message.delta') offset++
        if (type === 'session.usage') usage.push([offset, p.usage])
      },
      usage: (_, output) => output,
      changed() {},
      finish(text, ms) {
        for (const timer of turn.timers) clearInterval(timer)
        assert.equal(text, tokens(150).join(''))
        duration = ms
      },
    })
    for (const ms of ticks) t.mock.timers.tick(ms)
    assert.deepEqual(usage, [[75, 75], [150, 150]])
    assert.equal(duration, 2000) // Fixture time, not observed latency.
  }
})

test('only a turn’s own final broadcast qualifies; resetting detaches earlier timers', (t) => {
  t.mock.timers.enable({ apis: ['Date', 'setInterval', 'setTimeout'], now: 10000 })
  const traffic = new Traffic()
  const server = new EventEmitter()
  const socket = new EventEmitter()
  traffic.attach(server)
  server.emit('connection', socket)
  const changed = () => traffic.frame('out', 'sessions.changed', 1, 1)
  const run = () => {
    const turn = { conn: { socket }, timers: [], partialText: '' }
    benchTurn('bench stream 1 1', turn, {
      changed, event: (type) => traffic.frame('out', type, 1, 1), usage() {},
      finish() { for (const timer of turn.timers) clearInterval(timer) },
    })
    t.mock.timers.tick(1001)
  }
  run()
  traffic.reset()
  run()
  changed()
  t.mock.timers.tick(1000) // The previous turn's broadcast.
  assert.equal(traffic.snapshot().turn?.tail_frames, 0)
  t.mock.timers.tick(1000)
  assert.equal(traffic.snapshot().turn.tail_frames, 1)
  assert.equal(traffic.snapshot().ws_out['sessions.changed'].n, 4)
})

test('the click needs one accepted open on the original connection across measurement resets', () => {
  const ids = ['bench-long', 'bench-1', 'bench-2']
  let store = {
    sessionsById: new Map(ids.map((id) => [id, {}])),
    subscriptions: new Map(ids.map((id) => [id, 'private'])),
    generations: new Map(),
    getGeneration(id) { return this.generations.get(id) ?? 1 },
  }
  const traffic = new Traffic(() => store)
  const conn = { socket: new EventEmitter() }, peer = { socket: new EventEmitter() }
  const send = (method = 'session.resume', stored = 'bench-long', profile = 'default', fault = {}, edge = {}) => {
    const runtime = `rt:${stored}`
    const frame = { method, id: 1, params: { session_id: method === 'session.activate' ? runtime : stored }, ...edge.frame }
    traffic.frame('in', method, 1, 1, edge.sender ?? conn)
    traffic.frame('out', `reply ${method}`, 1, 1, edge.recipient ?? conn)
    traffic.reply(edge.recipient ?? conn, frame, { session_id: runtime, stored_session_id: stored, subscription_id: 'private',
      execution_generation: 1, info: { profile_name: 'default', stored_session_id: stored }, ...fault }, profile)
  }
  const start = () => traffic.reset({ open: 'start' })
  const read = () => traffic.snapshot().open ?? null
  traffic.frame('out', 'gateway.ready', 1, 1, conn)
  for (const [method, stored, chat] of [['session.resume', 'bench-long', 'long'],
    ['session.activate', 'bench-1', 'first'], ['session.resume', 'bench-2', 'other']]) {
    traffic.armOpen()
    send(method, stored)
    start()
    assert.deepEqual(read(), { method, fixture_chat: chat, primary_owner: true, owner_connected: true,
      subscription_current: true, generation_current: true })
    assert.equal(traffic.snapshot().ws_calls, 0)
    traffic.reset({ open: 'continue' })
    assert.equal(read().fixture_chat, chat)
    traffic.reset({ open: 'continue' })
    assert.equal(read(), null)
  }
  for (const [profile, actual] of [['other', 'default'], ['default', 'other'], ['other', 'other']]) {
    traffic.armOpen()
    send('session.resume', 'bench-1', profile, { info: { profile_name: actual, stored_session_id: 'bench-1' } })
    start()
    assert.equal(read().primary_owner, false)
  }
  for (const edge of [{ sender: peer }, { recipient: peer }, { frame: { id: null } },
    { frame: { params: { session_id: 'other' } } }, { result: { session_id: 'rt:other' } },
    { result: { info: { profile_name: 'default' } } }, { result: { subscription_id: '' } }]) {
    traffic.armOpen()
    if (edge.result?.subscription_id === '') store.subscriptions.set('bench-long', '')
    send('session.resume', 'bench-long', 'default', edge.result, edge)
    start()
    assert.equal(read(), null)
    store.subscriptions.set('bench-long', 'private')
  }
  for (const fault of ['hover', 'history', 'error', 'double', 'late', 'switched', 'detached', 'created', 'reset']) {
    traffic.reset()
    if (fault === 'hover') send()
    traffic.armOpen()
    if (fault === 'history') send('session.history')
    if (fault === 'error') traffic.frame('in', 'session.resume', 1, 1, conn)
    if (!['hover', 'history', 'late'].includes(fault)) send()
    if (fault === 'double') send('session.activate', 'bench-1')
    if (fault === 'reset') traffic.reset()
    start()
    if (fault === 'late' || fault === 'switched') send()
    if (fault === 'detached') traffic.frame('in', 'session.detach', 1, 1, conn)
    if (fault === 'created') traffic.frame('in', 'session.create', 1, 1, conn)
    assert.equal(read(), null, fault)
  }
  // A listener for the same chat is not the original socket's handle.
  const id = 'bench-long'
  const view = { session_id: `rt:${id}`, subscription_id: 'private', profile: 'default' }
  const views = new Map([[peer, { ...view }]])
  store.subscriptions.set(id, views)
  for (const fault of ['store', 'row', 'view', 'peer only', 'token', 'alias', 'profile', 'generation']) {
    store.generations.clear()
    views.set(conn, { ...view })
    traffic.armOpen()
    send()
    views.delete(peer)
    start()
    assert.equal(read().subscription_current, true)
    assert.equal(read().generation_current, true)
    views.set(peer, { ...view })
    if (fault === 'store') store = { ...store }
    if (fault === 'row') store.sessionsById.set(id, {})
    if (fault === 'view') views.set(conn, { ...view })
    if (fault === 'peer only') views.delete(conn)
    if (fault === 'token') views.get(conn).subscription_id = 'other'
    if (fault === 'alias') views.get(conn).session_id = 'rt:other'
    if (fault === 'profile') views.get(conn).profile = 'other'
    if (fault === 'generation') store.generations.set(id, 2)
    assert.equal(read(), null, fault)
  }
  store.generations.clear()
  // Malformed or missing generation metadata fails closed even when the store echoes the bad value.
  for (const bad of [undefined, null, 0, -1, 1.5, '1', true, Number.NaN]) {
    store.generations.set(id, bad)
    views.set(conn, { ...view })
    traffic.armOpen()
    send('session.resume', id, 'default', { execution_generation: bad })
    start()
    assert.equal(read(), null, String(bad))
  }
  store.generations.clear()
  // Strict numeric equality on generation: a stringified '1' is not integer 1.
  views.set(conn, { ...view })
  traffic.armOpen()
  send()
  start()
  store.generations.set(id, '1')
  assert.equal(read(), null)
  store.generations.clear()
  const savedGetGen = store.getGeneration
  delete store.getGeneration
  views.set(conn, { ...view })
  traffic.armOpen()
  assert.doesNotThrow(() => send())
  start()
  assert.equal(read(), null)
  store.getGeneration = savedGetGen
  // A stale generation at reply cannot be repaired before start.
  store.generations.set(id, 2)
  views.set(conn, { ...view })
  traffic.armOpen()
  send('session.resume', id, 'default', { execution_generation: 1 })
  store.generations.set(id, 1)
  start()
  assert.equal(read(), null)
  store.generations.clear()
  // Disconnect preserves accurate per-flag diagnostics on pruned views, generation loss, and dead row.
  for (const [kind, subOk, genOk] of [
    ['none', true, true], ['prune', false, true], ['bump', true, false], ['row', false, false],
  ]) {
    store.generations.clear()
    views.set(conn, { ...view })
    traffic.armOpen()
    send()
    start()
    const origRow = store.sessionsById.get(id)
    if (kind === 'prune') views.delete(conn)
    if (kind === 'bump') store.generations.set(id, 2)
    if (kind === 'row') store.sessionsById.delete(id)
    conn.socket.readableEnded = true
    const seen = read()
    assert.deepEqual([seen.owner_connected, seen.subscription_current, seen.generation_current], [false, subOk, genOk], kind)
    assert.equal(read() === null, kind !== 'none', kind)
    conn.socket.readableEnded = false
    if (kind === 'row') store.sessionsById.set(id, origRow)
  }
  store.generations.clear()
  views.set(conn, { ...view, subscription_id: 'other' })
  traffic.armOpen()
  send()
  views.get(conn).subscription_id = 'private'
  start()
  assert.equal(read(), null) // The receipt did not match when written.
  // Restoring even the same token or generation must not repair a failed check.
  for (const phase of ['reply', 'start', 'continue', 'sample']) {
    for (const kind of ['token', 'generation']) {
      store.subscriptions.set(id, 'private')
      store.generations.clear()
      traffic.armOpen()
      if (kind === 'token') send('session.resume', id, 'default', phase === 'reply' ? { subscription_id: 'other' } : {})
      else send('session.resume', id, 'default', phase === 'reply' ? { execution_generation: 2 } : {})
      if (phase === 'start') {
        if (kind === 'token') store.subscriptions.delete(id)
        else store.generations.set(id, 2)
      }
      start()
      if (phase === 'continue' || phase === 'sample') {
        assert.equal(read().subscription_current, true)
        assert.equal(read().generation_current, true)
        if (kind === 'token') store.subscriptions.delete(id)
        else store.generations.set(id, 2)
        if (phase === 'continue') traffic.reset({ open: 'continue' })
        else assert.equal(read(), null)
      }
      store.subscriptions.set(id, 'private')
      store.generations.set(id, 1)
      assert.equal(read(), null, `${phase}:${kind}`)
    }
  }
  // An unrelated session generation bump leaves the measured open intact.
  store.generations.clear()
  traffic.armOpen()
  send()
  start()
  store.generations.set('bench-2', 2)
  assert.equal(read().generation_current, true)
  store.generations.clear()
  traffic.armOpen()
  send()
  start()
  conn.socket.readableEnded = true
  assert.equal(read().owner_connected, false)
  conn.socket.readableEnded = false
  traffic.frame('out', 'gateway.ready', 1, 1, peer)
  assert.equal(read(), null)
  traffic.armOpen()
  send()
  start()
  assert.equal(read(), null)
})

async function startupClient(t, ...flags) {
  const { ws_url, control } = await gateway(t, ...flags)
  const ws = new WebSocket(`${ws_url}?token=${TOKEN}`)
  t.after(() => ws.close())
  const messages = on(ws, 'message', { signal: t.signal })
  const next = async () => JSON.parse((await messages.next()).value[0].data)
  assert.equal((await next()).params.type, 'gateway.ready')
  const call = async (id, method, params) => {
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    const frame = await next()
    assert.equal(frame.id, id)
    return frame
  }
  const traffic = async () => JSON.parse((await get(`${control}/traffic`)).body)
  return { call, traffic }
}

test('startup counts empty provider snapshots without hiding RPC failures', { timeout: 15000 }, async (t) => {
  const { call, traffic } = await startupClient(t, '--bench')
  const status = 'provider.auth.status'
  for (const [id, params] of [[1, { profile: 'primary-agent' }], [2, {}]]) {
    assert.deepEqual(await call(id, status, params), { jsonrpc: '2.0', id, result: { providers: [] } })
  }
  const launch = await traffic()
  assert.deepEqual([launch.ws_calls, launch.rpc_errors], [2, 0])
  assert.equal(launch.ws_in[status].n, 2)
  assert.equal(launch.ws_out[`reply ${status}`].n, 2)
  assert.equal((await call(3, 'provider.auth.refresh', { provider: 'unknown' })).error.code, -32601)
  assert.equal((await call(4, status, { profile: 'missing' })).error.data.reason, 'profile_mismatch')
  for (const [id, params] of [[5, { profile: 1 }], [6, { provider: 'unknown' }], [7, []]]) {
    assert.equal((await call(id, status, params)).error.data.reason, 'invalid_params')
  }
  const after = await traffic()
  assert.deepEqual([after.ws_calls, after.rpc_errors], [7, 5])
})

test('composer warm-up reads are scoped, counted and benchmark-only', { timeout: 15000 }, async (t) => {
  const { call, traffic } = await startupClient(t, '--bench')
  const profile = 'primary-agent'
  const { result } = await call(1, 'session.resume', {
    session_id: 'chat-rich', profile, omit_messages: true, defer_history: true,
  })
  const scope = { session_id: result.session_id, profile }
  const file = { ...scope, word: '@file:', cwd: result.info.cwd }
  const catalog = 'commands.catalog'
  const paths = 'complete.path'
  const palette = await call(2, catalog, scope)
  const suggestions = await call(3, paths, file)
  const emptyCatalog = {
    pairs: [], sub: {}, canon: {}, commands: {}, categories: [], skills: {}, skill_count: 0, warning: '',
    plugin_discovery_error: '', plugin_commands: {}, plugin_busy_commands: [], retired: {},
  }
  assert.deepEqual([palette, suggestions], [
    { jsonrpc: '2.0', id: 2, result: emptyCatalog },
    { jsonrpc: '2.0', id: 3, result: { items: [] } },
  ])
  const launch = await traffic()
  assert.deepEqual([launch.ws_calls, launch.rpc_errors], [3, 0])
  for (const method of [catalog, paths]) {
    assert.equal(launch.ws_in[method].n, 1)
    assert.equal(launch.ws_out[`reply ${method}`].n, 1)
  }
  assert.deepEqual((await call(4, catalog, { profile })).result, emptyCatalog)
  assert.deepEqual((await call(5, paths, { word: '@folder:notes' })).result, { items: [] })
  assert.equal((await call(6, 'complete.slash', scope)).error.code, -32601)
  assert.equal((await call(7, catalog, file)).error.data.reason, 'invalid_params')
  assert.equal((await call(8, paths, { ...file, cwd: 1 })).error.data.reason, 'invalid_params')
  assert.equal((await call(9, paths, [])).error.data.reason, 'invalid_params')
  assert.equal((await call(10, catalog, { session_id: 'missing' })).error.data.reason, 'not_found')
  assert.equal((await call(11, paths, { ...file, profile: 'bot-agent' })).error.data.reason, 'profile_mismatch')
  assert.equal((await call(12, catalog, { profile: 'missing' })).error.data.reason, 'profile_mismatch')
  assert.equal((await traffic()).rpc_errors, 7)

  const ordinary = await startupClient(t)
  assert.equal((await ordinary.call(1, catalog, scope)).error.code, -32601)
  assert.equal((await ordinary.call(2, paths, file)).error.code, -32601)
})

test('a fixture reset or deletion retires an accepted open on a surviving socket', { timeout: 15000 }, async (t) => {
  const { ws_url, control, url } = await gateway(t, '--bench-plain')
  const ws = new WebSocket(`${ws_url}?token=${TOKEN}&profile=primary-agent`)
  t.after(() => ws.close())
  const messages = on(ws, 'message', { signal: t.signal })
  const next = async () => JSON.parse((await messages.next()).value[0].data)
  assert.equal((await next()).params.type, 'gateway.ready')
  const ask = async (route) => JSON.parse((await get(`${control}/${route}`)).body).open
  const headers = { 'X-Hermes-Session-Token': TOKEN }
  const [chat, other] = JSON.parse((await get(url + LIST)).body).sessions
  const remove = async ({ id }) => {
    const res = await fetch(`${url}/api/sessions/${id}?profile=primary-agent`, { method: 'DELETE', headers })
    assert.deepEqual((await res.json()).deleted_ids, [id])
  }
  const open = async () => {
    await ask('arm-open')
    ws.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'session.resume', params: { session_id: chat.id } }))
    let frame
    do { frame = await next() } while (frame.method === 'event')
    assert.ok(frame.result.subscription_id)
    return frame.result.subscription_id
  }
  const original = await open()
  assert.ok(await ask('reset?open=start'))
  await remove(other)
  assert.ok(await ask('traffic'))
  const reset = await fetch(`${url}/__wings__/scenario`, { method: 'POST', headers, body: '{"reset":true}' })
  assert.equal((await reset.json()).reset, true)
  assert.equal(await ask('reset?open=continue'), null)
  assert.equal(await open(), original) // The new store can reuse both IDs.
  assert.equal((await ask('reset?open=start')).subscription_current, true)
  assert.equal((await ask('traffic')).generation_current, true)
  await remove(chat)
  assert.equal((await ask('traffic')) ?? null, null)
})

test('in-place session reset, compress and rewind retire an accepted open while preserving reopen and benign changes', { timeout: 15000 }, async (t) => {
  const { ws_url, control, url } = await gateway(t, '--bench-plain')
  const ws = new WebSocket(`${ws_url}?token=${TOKEN}&profile=primary-agent`)
  t.after(() => ws.close())
  const messages = on(ws, 'message', { signal: t.signal })
  const next = async () => JSON.parse((await messages.next()).value[0].data)
  assert.equal((await next()).params.type, 'gateway.ready')
  let seq = 1
  const rpcRaw = async (method, params) => {
    const id = seq++
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    let frame
    do { frame = await next() } while (frame.method === 'event')
    assert.equal(frame.id, id)
    return frame
  }
  const rpc = async (method, params) => {
    const frame = await rpcRaw(method, params)
    assert.ok('result' in frame, JSON.stringify(frame))
    return frame.result
  }
  const ask = async (route) => JSON.parse((await get(`${control}/${route}`)).body).open ?? null
  const headers = { 'X-Hermes-Session-Token': TOKEN }
  const snap = async (sid) => JSON.parse((await get(`${url}/api/sessions/${sid}/mutation-snapshot?profile=primary-agent`)).body)
  const resetStore = async () => {
    const res = await fetch(`${url}/__wings__/scenario`, { method: 'POST', headers, body: '{"reset":true}' })
    assert.equal((await res.json()).reset, true)
  }
  const [chat, other] = JSON.parse((await get(url + LIST)).body).sessions
  const open = async (sid, armed = true) => {
    if (armed) await ask('arm-open')
    const res = await rpc('session.resume', { session_id: sid, omit_messages: true })
    assert.ok(res.subscription_id)
    return res
  }
  const first = await open(chat.id)
  assert.equal((await ask('reset?open=start')).generation_current, true)
  // Unrelated reset, stale rejected writes, and revision-only rename keep the open valid.
  const otherSnap = await snap(other.id)
  await rpc('session.mutate', { session_id: `rt:${other.id}`, request_id: 'other-reset', operation: 'reset', payload: {},
    expected_revision: otherSnap.revision, expected_generation: otherSnap.generation })
  assert.equal((await ask('traffic')).generation_current, true)
  const staleRev = await rpcRaw('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'stale-rev', operation: 'reset',
    payload: {}, expected_revision: first.revision + 99, expected_generation: first.execution_generation })
  assert.equal(staleRev.error.data.reason, 'revision_conflict')
  const staleGen = await rpcRaw('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'stale-gen', operation: 'reset',
    payload: {}, expected_revision: first.revision, expected_generation: first.execution_generation + 99 })
  assert.equal(staleGen.error.data.reason, 'stale_generation')
  await rpc('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'rename-1', operation: 'rename',
    payload: { title: 'Renamed' }, expected_revision: first.revision })
  assert.equal((await ask('traffic')).generation_current, true)
  // In-place reset bumps generation without replacing the subscription handle.
  const beforeReset = await snap(chat.id)
  const resetRes = await rpc('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'reset-1', operation: 'reset',
    payload: {}, expected_revision: beforeReset.revision, expected_generation: beforeReset.generation })
  assert.equal(resetRes.execution_generation, beforeReset.generation + 1)
  assert.equal((await rpc('session.history', { session_id: `rt:${chat.id}` })).message_count, 0)
  assert.equal(await ask('reset?open=continue'), null)
  assert.equal(await ask('traffic'), null)
  // Un-armed resume cannot revive the retired open.
  const unarmed = await open(chat.id, false)
  assert.equal(unarmed.subscription_id, first.subscription_id)
  assert.equal(await ask('reset?open=start'), null)
  // Fresh deliberate re-open succeeds at the new generation; idempotent replay of the old reset stays valid.
  const reopened = await open(chat.id, true)
  assert.equal(reopened.subscription_id, first.subscription_id)
  assert.equal(reopened.execution_generation, resetRes.execution_generation)
  const receipt = await ask('reset?open=start')
  assert.ok(receipt)
  assert.deepEqual([receipt.subscription_current, receipt.generation_current], [true, true])
  assert.doesNotMatch(JSON.stringify(receipt), /bench-|rt:|sub:|session_id|subscription_id|execution_generation|primary-agent|default/)
  await rpc('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'reset-1', operation: 'reset',
    payload: {}, expected_revision: beforeReset.revision, expected_generation: beforeReset.generation })
  assert.equal((await ask('traffic')).generation_current, true)
  // A second reset retires the re-opened generation too.
  await rpc('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'reset-2', operation: 'reset',
    payload: {}, expected_revision: reopened.revision, expected_generation: reopened.execution_generation })
  assert.equal(await ask('traffic'), null)
  // Store reset after an in-place reset (returning generation to 1) still retires the open without an intermediate read.
  await resetStore()
  const third = await open(chat.id, true)
  assert.equal((await ask('reset?open=start')).generation_current, true)
  await rpc('session.mutate', { session_id: `rt:${chat.id}`, request_id: 'reset-3', operation: 'reset',
    payload: {}, expected_revision: third.revision, expected_generation: third.execution_generation })
  await resetStore()
  assert.equal(await ask('traffic'), null)
  // Compress and rewind also bump generation and retire the measured open.
  for (const op of ['compress', 'rewind']) {
    await resetStore()
    const opened = await open(other.id, true)
    assert.equal((await ask('reset?open=start')).generation_current, true)
    let payload = {}
    if (op === 'rewind') {
      const userMsg = (await rpc('session.history', { session_id: `rt:${other.id}` })).messages.find((m) => m.role === 'user')
      payload = { target_message_id: userMsg.row_id ?? userMsg.id }
    }
    await rpc('session.mutate', { session_id: `rt:${other.id}`, request_id: `op-${op}`, operation: op,
      payload, expected_revision: opened.revision, expected_generation: opened.execution_generation })
    assert.equal(await ask('traffic'), null, op)
  }
})

test('a successful ACK cannot be borrowed from another connection or admission', (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] })
  const traffic = new Traffic()
  const server = new EventEmitter()
  const conn = { socket: new EventEmitter() }
  traffic.attach(server)
  server.emit('connection', conn.socket)
  for (const [sender, session_id, admission_id, incoming = sender, outgoing = sender] of [
    [{}, 's', 'a'], [conn, 'other', 'a'], [conn, 's', 'other'], [conn, 's', 'a', {}], [conn, 's', 'a', conn, {}],
  ]) {
    traffic.reset()
    traffic.frame('in', 'prompt.submit', 1, 1, incoming)
    traffic.frame('out', 'reply prompt.submit', 1, 1, outgoing)
    const frame = { method: 'prompt.submit', id: 1, params: { session_id } }
    traffic.reply(sender, frame, { status: 'started', session_id, admission_id })
    const turn = { conn, sessionId: 's', admissionId: 'a', timers: [] }
    benchTurn('bench stream 1 1', turn, { event() {}, changed() {} })
    assert.equal(traffic.snapshot().turn.submit_ack, false)
  }
})

test('the resolved submit profile must own the chat; only measured fixture slots are public', (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] })
  const traffic = new Traffic()
  const server = new EventEmitter()
  const conn = { socket: new EventEmitter() }
  traffic.attach(server)
  server.emit('connection', conn.socket)
  for (const [storedId, profile, requested, ack, slot] of [
    ['bench-1', 'default', 'default', true, 1], ['bench-2', 'default', 'default', true, 2],
    ['bench-3', 'default', 'default', true, null], ['bench-2', 'other', 'other', true, null],
    ['bench-2', 'default', 'other', false, 2],
  ]) {
    traffic.reset()
    traffic.frame('in', 'prompt.submit', 1, 1, conn)
    traffic.frame('out', 'reply prompt.submit', 1, 1, conn)
    const session_id = `rt:${storedId}`
    const frame = { method: 'prompt.submit', id: 1, params: { session_id } }
    traffic.reply(conn, frame, { status: 'started', session_id, admission_id: 'a' }, requested)
    benchTurn('bench stream 1 1', { conn, sessionId: session_id, storedId, admissionId: 'a', timers: [] },
      { profile, event() {}, changed() {} })
    const { turn } = traffic.snapshot()
    assert.equal(turn.submit_ack, ack)
    assert.equal(turn.fixture_slot, slot)
    assert.doesNotMatch(JSON.stringify(turn), /bench-|default|other/)
  }
})

for (const mode of ['both', 'disconnect', 'wrong ACK']) {
  test(`a turn belongs to the submitter, not a second listener: ${mode}`, { timeout: 15000 }, async (t) => {
    const { ws_url, control, url } = await gateway(t, '--bench-plain')
    const owner = new WebSocket(`${ws_url}?token=${TOKEN}`)
    const peer = new WebSocket(`${ws_url}?token=${TOKEN}`)
    t.after(() => { owner.close(); peer.close() })
    const listen = (ws) => {
      const messages = on(ws, 'message', { signal: t.signal })
      return async () => JSON.parse((await messages.next()).value[0].data)
    }
    const read = listen(owner), other = listen(peer)
    assert.equal((await read()).params.type, 'gateway.ready')
    assert.equal((await other()).params.type, 'gateway.ready')
    const session_id = JSON.parse((await get(url + LIST)).body).sessions[0].id
    await get(`${control}/reset`)
    const method = mode === 'wrong ACK' ? 'prompt.send' : 'prompt.submit'
    owner.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method, params: { session_id, text: 'bench stream 1 1' } }))
    assert.equal((await read()).result.status, 'started')
    while ((await read()).params.type !== 'message.complete') { /* drain the stream */ }
    if (mode === 'disconnect') {
      owner.close()
      await once(owner, 'close')
    }
    for (let i = 0; i < 2; ++i) assert.equal((await other()).params.type, 'sessions.changed')
    if (mode === 'wrong ACK') {
      peer.send(JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'prompt.submit', params: { session_id: 'missing' } }))
      assert.equal((await other()).error.code, -32004)
    }
    const { turn, rpc_errors } = JSON.parse((await get(`${control}/traffic`)).body)
    assert.equal(turn.submit_ack, mode !== 'wrong ACK')
    assert.equal(turn.tail_frames, mode === 'disconnect' ? 1 : 2)
    assert.equal(turn.owner_tail, mode !== 'disconnect')
    assert.equal(turn.owner_connected, mode !== 'disconnect')
    assert.equal(rpc_errors, mode === 'wrong ACK' ? 1 : 0)
    if (mode === 'both') {
      assert.equal(turn.owner_ordered, true)
      const path = `${url}/api/sessions/${session_id}/messages`
      assert.equal((await get(`${path}/around?row_id=99999999&profile=primary-agent`)).status, 404)
      assert.equal((await get(`${path}?profile=primary-agent`)).status, 200)
      assert.equal(JSON.parse((await get(`${control}/traffic`)).body).http_recovered, 0)
    }
  })
}

test('ordered owner writes are required, not just matching aggregate counts', (t) => {
  t.mock.timers.enable({ apis: ['Date', 'setInterval', 'setTimeout'], now: 10000 })
  const traffic = new Traffic()
  const server = new EventEmitter()
  const conn = { socket: new EventEmitter() }
  traffic.attach(server)
  server.emit('connection', conn.socket)
  for (const fault of ['none', 'peer', 'late delta', 'wrong admission', 'wrong session', 'bad completion']) {
    traffic.reset()
    const turn = { conn, sessionId: 's', admissionId: 'a', timers: [], partialText: '' }
    const send = (name, target = conn) => traffic.frame('out', name, 1, 1, target)
    benchTurn('bench stream 1 1', turn, {
      changed: () => send('sessions.changed'), usage() {},
      event(name, payload) {
        if (fault === 'late delta' && name === 'message.delta') return
        traffic.frame('out', name, 1, 1, conn, {
          session_id: fault === 'wrong session' ? 'other' : 's',
          admission_id: fault === 'wrong admission' ? 'b' : 'a', payload,
        })
      },
      finish(text) {
        traffic.frame('out', 'message.complete', 1, 1, fault === 'peer' ? {} : conn, {
          session_id: 's', admission_id: 'a', payload: { text, status: fault === 'bad completion' ? 'error' : 'ok' },
        })
        if (fault === 'late delta') send('message.delta')
      },
    })
    t.mock.timers.tick(1001)
    t.mock.timers.tick(2000)
    const snapshot = traffic.snapshot()
    assert.equal(snapshot.turn.owner_ordered, fault === 'none', fault)
    assert.equal(snapshot.turn.tail_ms, snapshot.ms)
  }
})

test('only an unavailable route and a usable representation of this turn recover a miss', () => {
  const traffic = new Traffic()
  const store = { resolveProfile: (p) => p && p !== 'current' ? p : 'work' }
  const owner = {}
  const messages = [{ role: 'user', content: 'question' }, { role: 'assistant', row_id: 3, content: 'answer' }]
  const page = { session_id: 'a', profile: 'work', messages }
  const request = (url, statusCode, fields = {}) => {
    const res = Object.assign(new EventEmitter(), { statusCode, writableFinished: true }, fields)
    traffic.request({ method: 'GET', url, socket: { bytesWritten: 0 } }, res, store)
    res.emit('close')
  }
  const miss = { _benchUnavailable: true }
  const read = (body, status = 200) => request('/api/sessions/a/messages', status, { _benchMessages: body })
  const recovered = () => traffic.snapshot().http_recovered
  traffic.reset()
  traffic.owner = owner
  traffic.history = { id: 'a', profile: 'work', replyId: 3, prompt: 'question', answer: 'answer' }
  request('/api/sessions/a/timeline?profile=current', 404, miss)
  request('/api/profiles/work/soul', 200)
  assert.equal(/\/a\/|work|current/.test(JSON.stringify(traffic.snapshot())), false)
  request('/api/sessions/b/messages', 200, { _benchMessages: { ...page, session_id: 'b' } })
  request('/api/sessions/a/messages', 200, { writableFinished: false, _benchMessages: page })
  assert.equal(traffic.snapshot().http_aborted, 1)
  request('/api/sessions/a/messages', 304) // No validated representation.
  for (const bad of [{ profile: 'other' }, { session_id: 'b' }, { messages: [] }, { messages: messages.slice(-1) },
    { messages: [messages[0], { ...messages[1], content: 'old' }] },
    { messages: [messages[0], { ...messages[1], row_id: 2 }] }]) read({ ...page, ...bad })
  assert.equal(recovered(), 0)
  read(page, 304)
  assert.equal(recovered(), 1)
  request('/api/sessions/a/timeline', 404, miss) // Already loaded.
  assert.equal(recovered(), 2)
  request('/api/sessions/a/messages/around?row_id=7', 404, miss) // No jump fallback.
  request('/api/sessions/a/timeline', 404) // Missing session is not route absence.
  request('/api/sessions/a/timeline?profile=other', 404, miss)
  read(page)
  assert.equal(recovered(), 2)
  request('/api/profiles/sessions/sidebar', 404, miss)
  request('/api/profiles/sessions', 200)
  assert.equal(recovered(), 3)
  request('/api/sessions/a/messages?profile=work', 405, miss)
  const frame = { method: 'session.resume' }
  const result = { stored_session_id: 'a', info: { profile_name: 'work' }, messages }
  traffic.reply({}, frame, result, 'work')
  traffic.reply(owner, { method: 'session.history' }, page, 'other')
  traffic.reply(owner, frame, { ...result, info: { profile_name: 'other' } }, 'work')
  traffic.reply(owner, frame, { ...result, messages: [], messages_omitted: true }, 'work')
  assert.equal(recovered(), 3)
  traffic.reply(owner, frame, result, 'work')
  assert.equal(recovered(), 4)
})

test('compression keeps its history between messages and restores every message', () => {
  const [sender, reader] = [new Deflate(), new Deflate()]
  const sent = tokens(400).map((text) => Buffer.from(JSON.stringify({ type: 'message.delta', text })))
  const packed = sent.map((message) => sender.pack(message))
  packed.forEach((wire, i) => assert.deepEqual(reader.unpack(wire), sent[i]))
  const size = (list) => list.reduce((sum, b) => sum + b.length, 0)
  assert.ok(size(packed) < size(sent) / 2)
  const large = Buffer.from('ab'.repeat(3_000_000))
  assert.deepEqual(reader.unpack(sender.pack(large)), large)
})

test('a modern gateway answers with gzip, 304 and a compressed socket, and counts each', async (t) => {
  const ready = await gateway(t, '--bench')
  await get(`${ready.control}/reset`)
  const gzip = { 'Accept-Encoding': 'gzip' }
  const first = await get(ready.url + LIST, gzip)
  assert.equal(first.headers['content-encoding'], 'gzip')
  const body = zlib.gunzipSync(first.body)
  const again = await get(ready.url + LIST, { ...gzip, 'If-None-Match': first.headers.etag })
  assert.equal(again.status, 304)
  const seen = JSON.parse((await get(`${ready.control}/traffic`)).body)
  assert.deepEqual([seen.http_requests, seen.http_304, seen.http_body], [2, 1, body.length])
  assert.ok(seen.down > first.body.length && seen.down < body.length)

  assert.equal(/primary-agent|\?limit=/.test(JSON.stringify(seen)), false)
  const { res, socket } = await upgrade(ready)
  assert.match(res.headers['sec-websocket-extensions'], /permessage-deflate/)
  const closed = new Promise((ok) => socket.on('close', ok).on('error', () => {}).resume())
  await get(`${ready.control}/drop`)
  await closed
})

test('a plain gateway offers none of them', async (t) => {
  const ready = await gateway(t, '--bench-plain')
  const first = await get(ready.url + LIST, { 'Accept-Encoding': 'gzip' })
  assert.deepEqual([first.headers['content-encoding'], first.headers.etag], [undefined, undefined])
  const { res, socket } = await upgrade(ready)
  assert.equal(res.headers['sec-websocket-extensions'], undefined)
  socket.destroy()
})
