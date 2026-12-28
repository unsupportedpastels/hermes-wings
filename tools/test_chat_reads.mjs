/** node --test tools/test_chat_reads.mjs (Node 22+) */
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { on, once } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import test from 'node:test'

const fixture = JSON.parse(fs.readFileSync(new URL('../fixtures/golden-state.json', import.meta.url)))
const sample = fixture.sessions.find((s) => s.id === 'chat-rich')
const { profile, id } = sample
const peer = 'secondary-agent'
const context = 'session.context_breakdown', controls = 'session.control.read'
const inbox = 'inbox.list', history = 'prompt.history.list', addHistory = 'prompt.history.add'
const empty = { control: { goal: null, loop: null, heartbeat: null, revision: '', updated_at: 0 } }
const refused = (reason, code = 4001) => ({ code, data: { reason } })

async function gateway(t, data, flags = ['--bench'], bound = 'default') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'chat-reads-'))
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }))
  const file = path.join(dir, 'fixture.json')
  if (data) fs.writeFileSync(file, JSON.stringify(data))
  else execFileSync(process.execPath, [path.join(import.meta.dirname, 'bench/gen_fixture.mjs'), file])
  const child = spawn(process.execPath, [path.join(import.meta.dirname, 'mock_gateway.mjs'), '--fixture', file, ...flags],
    { stdio: ['ignore', 'pipe', 'inherit'] })
  const closed = once(child, 'close')
  t.after(async () => { child.kill(); await closed })
  const lines = readline.createInterface({ input: child.stdout })
  const { value } = await lines[Symbol.asyncIterator]().next()
  assert.ok(value, 'gateway exited before readiness')
  const ready = JSON.parse(value)
  const { url, ws_url, token, control } = ready
  async function connect(profileName = bound) {
    const ws = new WebSocket(`${ws_url}?token=${token}&profile=${profileName}`)
    t.after(() => ws.close())
    const signal = AbortSignal.any([t.signal, AbortSignal.timeout(15_000)])
    const messages = on(ws, 'message', { signal })
    await once(ws, 'open', { signal })
    let seq = 0
    const events = []
    const next = async () => JSON.parse((await messages.next()).value[0].data)
    async function sendRaw(frame) {
      ws.send(JSON.stringify(frame))
      for (;;) {
        const reply = await next()
        if (reply.method === 'event') {
          events.push(reply.params)
          assert.notEqual(reply.params.type, 'message.complete', 'expected active read before completion')
          continue
        }
        assert.equal(reply.id, frame.id)
        if (reply.error) throw Object.assign(new Error(reply.error.message), reply.error)
        return reply.result
      }
    }
    const rpc = (method, params) => sendRaw({ jsonrpc: '2.0', id: ++seq, method, params })
    async function complete() {
      for (;;) {
        const { params } = await next()
        events.push(params)
        if (params.type === 'message.complete') return params
      }
    }
    const resume = (session_id, owner) => rpc('session.resume', { session_id, profile: owner, omit_messages: true })
    return { ws, rpc, sendRaw, resume, complete, events }
  }
  const primary = await connect(bound)
  const counts = async () => {
    const { ws_in } = await (await fetch(`${control}/traffic`)).json()
    const calls = Object.fromEntries(Object.entries(ws_in).map(([method, value]) => [method, value.n]))
    t.diagnostic(JSON.stringify(calls))
    return calls
  }
  return { ...primary, connect, url, token, control, counts }
}

test('generated modern opens: full tool history, active prompt, completion and warm reopen', async (t) => {
  const { rpc, resume, counts, complete } = await gateway(t)
  const snap = await resume('bench-2')
  const target = { session_id: snap.session_id }
  assert.equal(snap.message_count, 60)
  assert.deepEqual(snap.messages, [])
  const before = await rpc(context, { ...target, profile: 'default' })
  assert.equal(before.model, snap.info.model)
  assert.equal(before.context_max, 200000)
  assert.notEqual(before.context_used, snap.info.usage.input)
  // Sum of the 60 model-facing text and tool records, before the two new rows.
  assert.equal(before.estimated_total, 8708)
  assert.equal(before.context_percent, 4)
  assert.deepEqual(before.categories, [{ id: 'conversation', label: 'Conversation',
    color: 'var(--context-usage-conversation)', tokens: before.estimated_total }])
  assert.deepEqual(await rpc(context, target), before)
  assert.deepEqual(await rpc(controls, target), empty)
  const accepted = await rpc('prompt.submit', { ...target, text: 'bench stream 1 64' })
  const active = await rpc(context, target)
  assert.equal(active.estimated_total, before.estimated_total + 12)
  const done = await complete()
  assert.equal(done.admission_id, accepted.admission_id)
  assert.equal(done.payload.text.length, 256)
  const after = await rpc(context, target)
  assert.equal(after.estimated_total, active.estimated_total + 74)
  assert.equal(after.context_used, after.estimated_total)
  assert.deepEqual(await rpc(controls, target), empty)
  assert.deepEqual(await rpc(history, { profile: 'default' }), { entries: [] })
  assert.deepEqual(await rpc(inbox, { limit: 200 }), { items: [], unread_count: 0 })
  const long = await resume('bench-long')
  const capped = await rpc(context, { session_id: long.session_id })
  assert.ok(capped.estimated_total > capped.context_max)
  assert.equal(capped.context_used, capped.context_max)
  assert.equal(capped.context_percent, 100)
  assert.equal((await resume(snap.session_id)).message_count, 62)
  assert.deepEqual(await rpc(context, { session_id: 'bench-2' }), after)
  t.diagnostic(`tokens ${before.estimated_total} -> ${active.estimated_total} -> ${after.estimated_total}; long ${capped.estimated_total}`)
  assert.deepEqual(await counts(), { 'session.resume': 3, [context]: 6, [controls]: 2,
    'prompt.submit': 1, [history]: 1, [inbox]: 1 })
})

test('model estimate uses the current segment, active rows and model window, not display slots', async (t) => {
  const tip = { ...sample, id: 'tip', parent_session_id: id, continuation_kind: 'compression',
    model: 'mock-fast-mini', system_prompt: 'note' }
  const live = { ...sample, id: 'live', system_prompt: 'a'.repeat(4000) }
  const messages = { ...fixture.messages, live: [], tip: [
    { role: 'session_meta', content: 'bookkeeping' }, { role: 'assistant', content: 'old', active: 0, compacted: 1 },
    { role: 'user', content: 'display only', api_content: 'ping', active: 1 },
    { role: 'assistant', content: '', tool_calls: [{ id: 'call-1', type: 'function', function: { name: 'sample', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'call-1', name: 'sample', content: 'ok' },
  ] }
  const { rpc, resume } = await gateway(t, { ...fixture, messages,
    sessions: [{ ...sample, end_reason: 'compression' }, tip, { ...tip, id: 'foreign', profile: peer }, live],
    live_sessions: [{ id: live.id, profile }],
    chat_reads: { [profile]: { controls: { tip: { heartbeat } } } },
  }, [])
  const { session_id } = await resume(id)
  assert.deepEqual(await rpc(context, { session_id }), {
    categories: [{ id: 'system_prompt', label: 'System prompt', color: 'var(--context-usage-system)', tokens: 1 },
      { id: 'conversation', label: 'Conversation', color: 'var(--context-usage-conversation)', tokens: 58 }],
    estimated_total: 59, context_used: 59, context_max: 128000, context_percent: 0,
    context_estimated: true, context_source: 'local_estimate', model: tip.model,
  })
  assert.deepEqual((await rpc(controls, { session_id })).control.heartbeat, heartbeat)
  const created = await rpc('session.create', { profile })
  const zero = await rpc(context, { session_id: created.session_id })
  assert.equal(zero.context_used, 0)
  assert.equal(zero.categories[0].tokens, 0)
  const half = await rpc(context, { session_id: live.id })
  assert.equal(half.context_used, 1000)
  assert.equal(half.context_percent, 0, 'exact half rounds to even')
})

const goal = { title: 'Sort café cards', status: 'active', turns_used: 2, max_turns: 5, created_at: 12, updated_at: 45,
  contract: { outcome: 'Sorted', verification: 'Review', constraints: '', boundaries: '', stop_when: '' },
  gates: [{ command: 'preview', timeout_seconds: 5, max_retries: 1, attempts: 0, last_exit_code: null }], subgoals: ['Sort'] }
const loop = { prompt: 'Check order', status: 'active', mode: 'interval', interval_seconds: 60, current_delay: 60,
  times: 5, until: '', max_ticks: 10, ticks_fired: 2, created_at: 18, last_fired_at: 36, next_due_at: 96, awaiting_response: false }
const heartbeat = { prompt: 'Check cards', status: 'paused', interval_seconds: 90, created_at: 5, last_fired_at: 43, fire_count: 2 }

test('persisted controls: exact visible state, stable revision, waiting, cleared and corrupt', async (t) => {
  const waiting = { ...goal, wait_barrier: { type: 'session', target: 'chat', reason: 'Paused' } }
  const states = { [id]: { loop, goal, heartbeat }, wait: { loop, goal: waiting },
    cleared: { goal: { status: 'cleared', created_at: 15 } }, broken: { goal: { ...goal, gates: [null] } } }
  const { rpc, resume, counts } = await gateway(t, { ...fixture,
    sessions: Object.keys(states).map((id) => ({ ...sample, id })), chat_reads: { [profile]: { controls: states } } })
  const read = async (sid) => rpc(controls, { session_id: (await resume(sid)).session_id })
  const first = await read(id)
  assert.deepEqual(first, { control: { goal, heartbeat, loop: { ...loop, deferred_by_goal: true }, updated_at: 45,
    revision: '91994e8482d6b87a8f15966aa78c4f83ecab16c47276f285f45c00a6b89d345d' } })
  const second = await read('wait')
  assert.equal(second.control.loop.deferred_by_goal, false)
  assert.notEqual(second.control.revision, first.control.revision)
  assert.deepEqual(await read(id), first)
  assert.deepEqual(await read('cleared'), { control: { ...empty.control, updated_at: 15 } })
  await assert.rejects(read('broken'), refused('storage_unavailable'))
  assert.deepEqual(await counts(), { 'session.resume': 5, [controls]: 5 })
})

test('Inbox counts the started window before slicing by delivery; not every routine is a delivery', async (t) => {
  const rows = Array.from({ length: 201 }, (_, i) => ({ ...sample, id: `item-${i}`, started_at: i,
    unread: i !== 1, ended_at: i === 1 ? null : 500,
    model_config: { cron_inbox: { job_id: `job-${i}`, delivered_at: 300 - i, preview: `Run ${i}` } } }))
  const continued = { ...rows[2], ended_at: null, last_read_at: 1,
    model_config: { ...rows[2].model_config, cron_inbox_continued: true } }
  rows[2] = continued
  rows[4].model_config.cron_inbox.job_name = 'Named run'
  rows[3] = { ...continued, id: 'explicit', started_at: 3, last_read_at: 0 }
  const { rpc, counts } = await gateway(t, { ...fixture, sessions: [...rows,
    { ...rows[0], id: 'compressed', started_at: 500, end_reason: 'compression' },
    { ...rows[0], id: 'peer', started_at: 600, profile: peer }, sample] })
  const badge = await rpc(inbox, { limit: 1 })
  assert.deepEqual(badge, { items: [{ session_id: 'item-1', job_id: 'job-1', job_name: 'job-1',
    delivered_at: 299, preview: 'Run 1', running: true, unread: false }], unread_count: 198 })
  const page = await rpc(inbox, { limit: 200 })
  assert.equal(page.items.length, 200)
  assert.equal(page.unread_count, badge.unread_count)
  assert.equal(page.items[3].job_name, 'Named run')
  assert.deepEqual(page.items.slice(1, 4).map((x) => [x.session_id, x.running, x.unread]),
    [['explicit', false, true], ['item-2', false, false], ['item-4', false, true]])
  assert.equal((await rpc(inbox)).items.length, 50)
  assert.deepEqual((await rpc(inbox, { profile: peer })).items.map((x) => x.session_id), ['peer'])
  assert.deepEqual(await counts(), { [inbox]: 4 })
})

test('only explicit typed history, newest distinct per served profile with Unicode and entry limits', async (t) => {
  const longest = '🎈'.repeat(2000)
  const entries = Array.from({ length: 1001 }, (_, i) => `Check card ${i}`)
  const { rpc, counts } = await gateway(t, { ...fixture, chat_reads: {
    [profile]: { typed_prompts: ['  Sort cards\nby color ', '  ', 'Sort cards\nby color', longest + 'x', longest, ...entries] },
    [peer]: { typed_prompts: ['Peer only'] },
  } }, ['--bench-plain', '--legacy-history'], peer)
  assert.deepEqual(await rpc(history), { entries: ['Peer only'] })
  assert.deepEqual(await rpc(history, { profile }), { entries: ['Sort cards\nby color', longest, ...entries.slice(0, 998)] })
  assert.deepEqual(await rpc(history, { profile: null }), { entries: ['Peer only'] })
  assert.deepEqual(await counts(), { [history]: 3 })
})

test('reject missing, cold, ambiguous and wrong-owner reads, invalid arguments and out-of-scope methods', async (t) => {
  const { rpc, resume } = await gateway(t, { ...fixture,
    sessions: [sample, { ...sample, id: 'same', profile: peer }, { ...sample, id: 'same' }] })
  for (const method of [context, controls]) {
    await assert.rejects(rpc(method, { session_id: `rt:${id}` }), refused('not_found'))
    await assert.rejects(rpc(method, { session_id: 'missing' }), refused('not_found'))
    await assert.rejects(rpc(method, { session_id: 1 }), refused('invalid_params'))
  }
  const { session_id } = await resume(id)
  await resume('same')
  for (const method of [context, controls]) {
    await assert.rejects(rpc(method, { session_id: 'rt:same' }), refused('profile_mismatch'))
    await assert.rejects(rpc(method, { session_id, profile: peer }), refused('profile_mismatch'))
    await assert.rejects(rpc(method, { session_id, limit: 1 }), refused('invalid_params'))
  }
  for (const method of [history, inbox]) {
    await assert.rejects(rpc(method, { profile: 'missing' }), refused('profile_mismatch'))
    await assert.rejects(rpc(method, { profile: 123 }), refused('invalid_params'))
    await assert.rejects(rpc(method, { session_id }), refused('invalid_params'))
  }
  for (const limit of [0, 201, true, '1', null, 1.5]) {
    await assert.rejects(rpc(inbox, { limit }), { code: 4001, data: { reason: 'invalid_params', field: 'limit',
      detail: 'must be an integer 1..200' } })
  }
  await assert.rejects(rpc(history, { limit: 1 }), refused('invalid_params'))
  for (const bad of [{}, { profile }, { text: null }, { text: 123 }, { text: true }, { text: [] },
    { text: 'x', profile: 123 }, { text: 'x', session_id }, { text: 'x', limit: 1 }, { text: '   ', extra: 1 },
    [], 'x', 0, false]) {
    await assert.rejects(rpc(addHistory, bad), refused('invalid_params'))
  }
  await assert.rejects(rpc(addHistory), refused('invalid_params'))
  await assert.rejects(rpc(addHistory, null), refused('invalid_params'))
  for (const badProfile of ['missing', 'all', '__proto__', 'constructor']) {
    await assert.rejects(rpc(addHistory, { text: '   ', profile: badProfile }), refused('profile_mismatch'))
  }
  assert.deepEqual(await rpc(history, { profile }), { entries: [] })
  await assert.rejects(rpc('inbox.read', { session_id: id }), { code: -32601 })
  await assert.rejects(rpc('session.control', { session_id, action: 'goal.pause' }), { code: -32601 })
})

test('bad fixture data cannot masquerade as an empty response or a delivery at time zero', async (t) => {
  const { rpc, resume } = await gateway(t, { ...fixture,
    sessions: [{ ...sample, model_config: { cron_inbox: { delivered_at: 'not a time' } } }],
    chat_reads: { [profile]: { controls: 'broken', typed_prompts: [null] }, [peer]: { typed_prompts: 'broken' } } })
  const { session_id } = await resume(id)
  await assert.rejects(rpc(controls, { session_id }), refused('storage_unavailable'))
  await assert.rejects(rpc(history), refused('storage_unavailable'))
  await assert.rejects(rpc(addHistory, { text: 'Check card' }), refused('storage_unavailable'))
  await assert.rejects(rpc(addHistory, { text: '   ' }), refused('storage_unavailable'))
  await assert.rejects(rpc(history), refused('storage_unavailable'))
  await assert.rejects(rpc(addHistory, { text: 'Check card', profile: peer }), refused('storage_unavailable'))
  await assert.rejects(rpc(inbox), refused('storage_unavailable'))
})

test('unsupported, transient and recovered reads stay distinct from transport and timeline compatibility', async (t) => {
  const methods = [context, controls, history, addHistory, inbox]
  const { rpc, resume, counts } = await gateway(t, { ...fixture, chat_reads: {
    [profile]: { fail_once: methods }, [peer]: { unsupported: methods },
  } }, ['--bench-plain', '--legacy-history'])
  const { session_id } = await resume(id)
  const other = await resume('scout-chat-001', peer)
  assert.equal(other.info.profile_name, peer)
  await assert.rejects(rpc(addHistory, { text: 42 }), refused('invalid_params'))
  for (const method of methods) {
    const scoped = method === context || method === controls
    const target = scoped ? { session_id } : method === addHistory ? { text: 'Check card' } : {}
    await assert.rejects(rpc(method, target), refused('storage_unavailable', 5001))
    if (method === addHistory) assert.deepEqual(await rpc(history), { entries: [] })
    await assert.rejects(rpc(method, { profile: peer, ...(scoped ? { session_id: other.session_id } : {}),
      ...(method === addHistory ? { text: 'Peer card' } : {}) }),
      { code: -32601, message: `Method not found: ${method}` })
    const result = await rpc(method, target)
    if (method === context) assert.ok(result.context_used > 0)
    if (method === controls) assert.deepEqual(result, empty)
    if (method === history) assert.deepEqual(result, { entries: [] })
    if (method === addHistory) {
      assert.deepEqual(result, { ok: true, remembered: true })
      assert.deepEqual(await rpc(history), { entries: ['Check card'] })
    }
    if (method === inbox) assert.deepEqual(result, { items: [], unread_count: 0 })
  }
  await assert.rejects(rpc('slash.exec', { session_id: other.session_id, profile: peer, command: 'goal status' }),
    refused('unsupported_command'))
  assert.deepEqual(await counts(), { 'session.resume': 2, [history]: 5, [addHistory]: 4, [controls]: 3,
    [context]: 3, [inbox]: 3, 'slash.exec': 1 })
})

test('prompt.history.add ordering, trimming, dedupe, isolation, reset and falsy id', async (t) => {
  const gw = await gateway(t, { ...fixture, chat_reads: {
    [profile]: { typed_prompts: ['fix the tests', 'deploy staging', 'fix the tests'] },
    [peer]: { typed_prompts: ['peer seed'] },
  } }, ['--bench-plain'], peer)
  const peerSock = gw
  const defaultA = await gw.connect(profile)
  const defaultB = await gw.connect(profile)
  const stray = await gw.connect('missing')

  assert.deepEqual(await defaultA.rpc(history), { entries: ['fix the tests', 'deploy staging'] })
  const eventsBefore = defaultA.events.length
  const added = await defaultA.sendRaw({ jsonrpc: '2.0', id: 0, method: addHistory,
    params: { profile, text: '  ship the desktop build\n' } })
  assert.deepEqual(added, { ok: true, remembered: true })
  assert.deepEqual(Object.keys(added).sort(), ['ok', 'remembered'])
  assert.equal(defaultA.events.filter((e) => e.type === 'sessions.changed').length, 0)
  assert.equal(defaultA.events.length, eventsBefore)

  // Repeat of newest keeps order without duplicating; blank is not remembered.
  assert.deepEqual(await defaultB.rpc(addHistory, { text: 'ship the desktop build' }), { ok: true, remembered: true })
  assert.deepEqual(await defaultB.rpc(addHistory, { text: '  ship the desktop build  ' }), { ok: true, remembered: true })
  assert.deepEqual(await defaultB.rpc(addHistory, { text: '' }), { ok: true, remembered: false })
  assert.deepEqual(await defaultB.rpc(addHistory, { text: '  \n\t  ' }), { ok: true, remembered: false })
  // Re-adding an older entry promotes it to index 0 without duplicating.
  assert.deepEqual(await defaultA.rpc(addHistory, { profile: 'current', text: 'deploy staging' }),
    { ok: true, remembered: true })
  assert.deepEqual(await defaultA.rpc(addHistory, { text: 'constructor' }), { ok: true, remembered: true })
  assert.deepEqual(await defaultA.rpc(addHistory, { text: '__proto__' }), { ok: true, remembered: true })
  const expectedDefault = ['__proto__', 'constructor', 'deploy staging', 'ship the desktop build', 'fix the tests']
  assert.deepEqual(await defaultB.rpc(history), { entries: expectedDefault })

  // Profile isolation across sockets and explicit routing.
  assert.deepEqual(await peerSock.rpc(history), { entries: ['peer seed'] })
  assert.deepEqual(await peerSock.rpc(addHistory, { text: 'peer implicit' }), { ok: true, remembered: true })
  assert.deepEqual(await peerSock.rpc(addHistory, { profile: null, text: 'peer null' }), { ok: true, remembered: true })
  assert.deepEqual(await peerSock.rpc(addHistory, { profile: '', text: 'peer empty' }), { ok: true, remembered: true })
  assert.deepEqual(await peerSock.rpc(history), { entries: ['peer empty', 'peer null', 'peer implicit', 'peer seed'] })
  assert.deepEqual(await defaultA.rpc(history), { entries: expectedDefault })
  assert.deepEqual(await peerSock.rpc(addHistory, { profile, text: 'from shared socket' }),
    { ok: true, remembered: true })
  assert.deepEqual(await defaultB.rpc(history), { entries: ['from shared socket', ...expectedDefault] })
  assert.deepEqual(await peerSock.rpc(history), { entries: ['peer empty', 'peer null', 'peer implicit', 'peer seed'] })
  await assert.rejects(stray.rpc(addHistory, { text: 'blocked' }), refused('profile_mismatch'))
  await assert.rejects(stray.rpc(addHistory, { profile, text: 'blocked' }), refused('profile_mismatch'))
  await assert.rejects(stray.rpc(history), refused('profile_mismatch'))
  await assert.rejects(stray.rpc(history, { profile }), refused('profile_mismatch'))

  // Session reset and scenario reset:false keep profile history; scenario reset:true restores seed.
  const snap = await defaultA.resume(id)
  await defaultA.rpc('session.mutate', { session_id: snap.session_id, operation: 'reset', payload: {},
    request_id: 'req-ph-1', expected_revision: snap.revision, expected_generation: snap.execution_generation })
  const postScenario = (body) => fetch(`${gw.url}/__wings__/scenario`, {
    method: 'POST', headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${gw.token}` },
    body: JSON.stringify(body),
  })
  assert.equal((await postScenario({ reset: false })).status, 200)
  assert.deepEqual(await defaultA.rpc(history), { entries: ['from shared socket', ...expectedDefault] })
  assert.equal((await postScenario({})).status, 200)
  assert.deepEqual(await defaultA.rpc(history), { entries: ['fix the tests', 'deploy staging'] })
  assert.deepEqual(await peerSock.rpc(history), { entries: ['peer seed'] })
})

test('prompt.history.add enforces bounded entries, Unicode code-point cap and credential shapes', async (t) => {
  const key = 'sk-proj-' + 'A1b2C3d4'.repeat(5)
  const pem = '-----BEGIN ' + 'PRIVATE ' + 'KEY-----\nabc'
  const withCred = [
    `use ${key} for the staging run`,
    'check the env file\nDB_PASSWORD=' + 'hunter2-not-real-9931' + '\nthen restart the worker',
    'psql postgres://app:' + 's3cretPass99' + '@db.example.test:5432/app',
    'set REGISTRY_LOGIN=deploy:' + 'Zx9qLmN4pT7v' + ' on the runner',
    'open https://app.example.test/launch?token=' + 'Zx9qLmN4pT7vK2w8' + ' and check the page',
    'Authorization: Bearer ' + 'eyJhbGciOiJIUzI1NiJ9' + '.payload',
    pem,
  ]
  const plain = [
    'why does the password field lose focus?',
    'rename the token counter',
    'set MAX_TOKENS=100 in the config',
    'call the vendor at +155****0123 about the invoice',
    'open https://example.test/search?q=sidebar+order&page=2',
    'IMAGE=redis:7-alpine',
    'CHECKSUM=sha256:abcdef0123456789',
    'token: true',
  ]
  const seeded = Array.from({ length: 1000 }, (_, i) => `p-${i}`)
  const { rpc } = await gateway(t, { ...fixture, chat_reads: {
    [profile]: { typed_prompts: [...withCred, ...plain, ...seeded] },
    [peer]: { typed_prompts: [] },
  } }, ['--bench-plain'])

  const initial = (await rpc(history)).entries
  assert.equal(initial.length, 1000)
  assert.deepEqual(initial.slice(0, plain.length), plain)
  assert.equal(initial[999], `p-${999 - plain.length}`)

  // Promoting an existing entry does not evict the tail.
  const tailBefore = initial[999]
  assert.deepEqual(await rpc(addHistory, { text: initial[500] }), { ok: true, remembered: true })
  const promoted = (await rpc(history)).entries
  assert.equal(promoted.length, 1000)
  assert.equal(promoted[0], initial[500])
  assert.equal(promoted[999], tailBefore)
  assert.equal(promoted.indexOf(initial[500], 1), -1)

  // Oversized, blank and credential-shaped prompts return remembered: false and do not evict.
  const rejected = [
    '   ',
    'a'.repeat(2001),
    '🎈'.repeat(2000) + 'x',
    'a'.repeat(2000) + '🎈',
    'a'.repeat(50_000),
    ...withCred,
    withCred[3], // repeat regex-state check
  ]
  for (const text of rejected) {
    assert.deepEqual(await rpc(addHistory, { text }), { ok: true, remembered: false })
  }
  assert.deepEqual((await rpc(history)).entries, promoted)

  // Exact 2000-code-point prompts (including surrogate pairs and whitespace-padded) are kept and evict oldest.
  const mixed2000 = 'a'.repeat(1999) + '🎈'
  const emoji2000 = '🎈'.repeat(2000)
  const padded2000 = `  ${'b'.repeat(2000)}\n`
  assert.deepEqual(await rpc(addHistory, { text: mixed2000 }), { ok: true, remembered: true })
  assert.deepEqual(await rpc(addHistory, { text: emoji2000 }), { ok: true, remembered: true })
  assert.deepEqual(await rpc(addHistory, { text: padded2000 }), { ok: true, remembered: true })
  const capped = (await rpc(history)).entries
  assert.equal(capped.length, 1000)
  assert.deepEqual(capped.slice(0, 3), ['b'.repeat(2000), emoji2000, mixed2000])
  assert.equal(capped[999], `p-${999 - plain.length - 3}`)

  // Plain prompts succeed on peer profile in reverse (newest-first) order.
  for (const text of [...plain.slice(0, 2), ...withCred, ...plain.slice(2)]) {
    assert.deepEqual(await rpc(addHistory, { profile: peer, text }),
      { ok: true, remembered: plain.includes(text) })
  }
  assert.deepEqual((await rpc(history, { profile: peer })).entries, [...plain].reverse())
})

test('prompt.history.add Desktop pre-submit sequence keeps history clean and avoids duplicate from submit', async (t) => {
  const { rpc, resume, complete, counts } = await gateway(t)
  const snap = await resume('bench-2')
  const script = 'bench stream 1 8'
  assert.deepEqual(await rpc(history, { profile: 'default' }), { entries: [] })
  assert.deepEqual(await rpc(addHistory, { profile: 'default', text: script }), { ok: true, remembered: true })
  await rpc('client.activity', { state: 'active' })
  const accepted = await rpc('prompt.submit', { session_id: snap.session_id, text: script })
  const done = await complete()
  assert.equal(done.admission_id, accepted.admission_id)
  assert.deepEqual(await rpc(history, { profile: 'default' }), { entries: [script] })
  const seen = await counts()
  assert.equal(seen[addHistory], 1)
  assert.equal(seen['prompt.submit'], 1)
})
