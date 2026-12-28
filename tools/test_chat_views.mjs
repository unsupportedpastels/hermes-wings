/** Synthetic loopback only. Run with node --test tools/test_chat_views.mjs (Node 22+). */
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { on, once } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import test from 'node:test'

const fixture = JSON.parse(fs.readFileSync(new URL('../fixtures/golden-state.json', import.meta.url)))
const profile = 'primary-agent', peer = 'secondary-agent', id = 'chat-rich'
const empty = { subagents: [], delegations: [], outcomes: [] }
const refused = (reason, code = 4001) => ({ code, data: { reason } })
const outcome = ({ delegation_id, task_index, status }) => ({ delegation_id, task_index, status })
const summary = ({ subagent_id, goal, status, started_at }) => ({ subagent_id, goal, status, started_at })

async function gateway(t, data, flags = ['--bench']) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'chat-views-'))
  const file = path.join(dir, 'fixture.json')
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }))
  if (data) fs.writeFileSync(file, JSON.stringify(data))
  else execFileSync(process.execPath, [path.join(import.meta.dirname, 'bench/gen_fixture.mjs'), file])
  const child = spawn(process.execPath, ['--unhandled-rejections=strict', '--throw-deprecation',
    path.join(import.meta.dirname, 'mock_gateway.mjs'), '--fixture', file, ...flags], { stdio: ['ignore', 'pipe', 'inherit'] })
  const closed = once(child, 'close')
  t.after(async () => { child.kill(); await closed })
  const lines = readline.createInterface({ input: child.stdout })
  const { value } = await lines[Symbol.asyncIterator]().next()
  assert.ok(value, 'gateway exited before readiness')
  const { ws_url, token, control } = JSON.parse(value)
  async function connect(bound = 'default') {
    const ws = new WebSocket(`${ws_url}?token=${token}&profile=${bound}`)
    t.after(() => ws.close())
    const signal = AbortSignal.any([t.signal, AbortSignal.timeout(15_000)])
    const frames = on(ws, 'message', { signal })
    await once(ws, 'open', { signal })
    const events = []
    let seq = 0
    async function next() {
      const frame = JSON.parse((await frames.next()).value[0].data)
      if (frame.method === 'event') events.push(frame.params)
      return frame
    }
    async function rpc(method, params = {}) {
      ws.send(JSON.stringify({ jsonrpc: '2.0', id: ++seq, method, params }))
      let frame
      do { frame = await next() } while (frame.method === 'event')
      assert.equal(frame.id, seq)
      if (frame.error) throw Object.assign(new Error(frame.error.message), frame.error)
      return frame.result
    }
    async function until(type, offset = 0) {
      for (let i = offset; ; i++) {
        if (i === events.length) assert.equal((await next()).method, 'event')
        if (events[i].type === type) return events[i]
      }
    }
    const resume = (session_id, profile) => rpc('session.resume', { session_id, profile, omit_messages: true })
    const list = ({ session_id }, profile) => rpc('subagent.list', { session_id, profile })
    const close = async () => { ws.close(); await once(ws, 'close', { signal }) }
    return { resume, rpc, list, close, until, events }
  }
  async function counts(expected) {
    const { ws_in, ws_out, turn } = await (await fetch(`${control}/traffic`)).json()
    const calls = Object.fromEntries(Object.entries(ws_in).map(([name, entry]) => [name, entry.n]))
    t.diagnostic(JSON.stringify({ calls, ordered: turn?.owner_ordered }))
    assert.deepEqual(calls, expected)
    return { ws_out, turn }
  }
  return { connect, counts }
}

test('subagent.list follows actual spawn, tools and completion; reconnect retains the finished batch', async (t) => {
  const { connect, counts } = await gateway(t)
  const a = await connect()
  const snap = await a.resume('bench-2')
  assert.deepEqual(await a.list(snap), empty)
  const receipt = await a.rpc('prompt.submit', { session_id: snap.session_id, text: 'bench subagents 3 2' })
  const tool = await a.until('subagent.tool')
  assert.equal(tool.admission_id, receipt.admission_id)
  const live = await a.list(snap)
  const starts = a.events.filter((e) => e.type === 'subagent.start')
  assert.equal(starts.length, 3)
  const snapshot = starts.map(({ payload: k }) => {
    const last = a.events.findLast((e) => e.type === 'subagent.tool' && e.payload.subagent_id === k.subagent_id)?.payload
    const { task_count, ...fields } = k
    return { ...fields, started_at: null, parent_id: null, accepting_steer: null,
      last_tool: last?.tool_name ?? null, tool_count: last?.tool_count ?? 0 }
  })
  assert.deepEqual(live, { ...empty, subagents: snapshot })
  assert.deepEqual(await a.rpc('subagent.roster'), { sessions: [{ session_id: 'bench-2', background: 0,
    subagents: 3, tasks: snapshot.map(summary) }] })
  await a.until('message.complete')
  const outcomes = a.events.filter((e) => e.type === 'subagent.complete').map((e) => outcome(e.payload))
  assert.equal(outcomes.length, 3)
  assert.deepEqual(await a.list(snap), { ...empty, outcomes })
  assert.deepEqual(await a.rpc('subagent.roster'), { sessions: [] })
  await a.close()
  const b = await connect()
  assert.deepEqual(await b.list(await b.resume(snap.session_id)), { ...empty, outcomes })
  assert.deepEqual(await b.list(await b.resume('bench-3')), empty)
  const { ws_out, turn } = await counts({ 'session.resume': 3, 'prompt.submit': 1, 'subagent.list': 5, 'subagent.roster': 2 })
  assert.equal(ws_out['subagent.complete'].n, 3)
  assert.equal(ws_out['message.complete'].n, 1)
  if (turn) assert.equal(turn.owner_ordered, true)
})

const task = { subagent_id: 'worker', parent_id: null, depth: 0, goal: 'Review', delegation_id: 'call-1',
  task_index: 1, model: 'local', started_at: 20, status: 'running', tool_count: 2, last_tool: 'read_file',
  accepting_steer: true, child_session_id: 'child' }
const owner = { session_id: id, profile }
const unit = (delegation_id, completed_at, status) => ({ ...owner, delegation_id, dispatched_at: 1, completed_at,
  tasks: [{ task_index: 0, status, goal: 'Inspect', error: 'Not ready' }] })

test('subagent.list includes descendants and queued tasks, not unrelated rows or pruned calls', async (t) => {
  const queued = { ...task, subagent_id: 'waiting', parent_id: 'worker', depth: 1, status: 'queued',
    delegation_id: 'nested', task_index: 0, accepting_steer: false, started_at: null, child_session_id: null }
  const failed = { ...unit('call-0', 30, 'failed'), call_task_indexes: [0, 1] }
  const { connect } = await gateway(t, { ...fixture, live_work_roster: [
    { ...owner, subagents: 1, background: 1, tasks: [task, { ...queued, started_at: 11 }] },
    { ...owner, profile: peer, subagents: 1, tasks: [{ ...task, goal: 'Wrong profile' }] }],
    finished_delegations: [failed, unit('second', 40, 'timeout'), { ...unit('peer', 28, 'failed'), profile: peer },
      { ...unit('cut-0', 25, 'completed'), call_task_indexes: [0, 1] }, unit('first', 9, 'completed')] })
  const a = await connect()
  const snap = await a.resume(id)
  const live = await a.list(snap)
  assert.deepEqual(live.subagents, [task, queued])
  assert.deepEqual(live.delegations, [unit('second', 40, 'timeout'), failed].map((u) => ({
    ...u.tasks[0], delegation_id: u.delegation_id, dispatched_at: 1, completed_at: u.completed_at })))
  assert.deepEqual(live.outcomes, [{ delegation_id: 'first', task_index: 0, status: 'completed' },
    ...live.delegations.map(outcome).reverse()])
  assert.deepEqual(await a.rpc('subagent.roster'), { sessions: [{ session_id: id, subagents: 1, background: 1, tasks: [summary(task)] }] })
  assert.deepEqual(await a.list(await a.resume('scout-chat-001', peer), peer), empty)
})

test('subagent.list follows only compression ancestry; stale routes and count-only data are not empty success', async (t) => {
  const sample = fixture.sessions.find((s) => s.id === id)
  const tip = { ...sample, id: 'tip', continuation_kind: 'compression', parent_session_id: id }
  const { connect } = await gateway(t, { ...fixture,
    sessions: [{ ...sample, end_reason: 'compression' }, tip, { ...tip, id: 'branch', continuation_kind: 'branch' },
      { ...sample, id: 'moved' }, { ...sample, id: 'incomplete' }],
    live_sessions: [{ profile, id: 'tip' }, { profile, id: 'moved', stored_session_id: 'other' }],
    live_work_roster: [{ ...owner, subagents: 1, tasks: [task] }, { profile, session_id: 'incomplete', subagents: 1 }],
    finished_delegations: [unit('first', 9, 'completed'), { ...unit('inline', 11, 'failed'), session_id: 'tip', inline: true }] })
  const a = await connect()
  assert.deepEqual(await a.list({ session_id: 'rt:tip' }), { subagents: [task], delegations: [], outcomes: [
    { delegation_id: 'first', task_index: 0, status: 'completed' }, { delegation_id: 'inline', task_index: 0, status: 'failed' }] })
  assert.deepEqual(await a.list(await a.resume('branch')), empty)
  await assert.rejects(a.list(await a.resume('moved')), refused('stale_generation'))
  await assert.rejects(a.list(await a.resume('incomplete')), refused('unsupported_projection'))
})

test('roster adds only live children to a summary-only seed without inventing details', async (t) => {
  const seed = { session_id: id, subagents: 2, background: 1 }
  const { connect } = await gateway(t, { ...fixture, live_work_roster: [{ ...seed, profile }] })
  const a = await connect(), x = await a.resume(id)
  const roster = () => a.rpc('subagent.roster')
  assert.deepEqual(await roster(), { sessions: [{ ...seed, tasks: [] }] })
  const receipt = await a.rpc('prompt.submit', { session_id: x.session_id, text: 'bench subagents 2 30' })
  const live = await roster()
  const tasks = a.events.filter((e) => e.type === 'subagent.start').map((e) => summary({ ...e.payload, started_at: null }))
  assert.equal(tasks.length, 2)
  assert.deepEqual(live, { sessions: [{ ...seed, subagents: 4, tasks }] })
  await assert.rejects(a.list(x), refused('unsupported_projection'))
  await a.rpc('prompt.cancel', { session_id: x.session_id, admission_id: receipt.admission_id })
  assert.deepEqual(await roster(), { sessions: [{ ...seed, tasks: [] }] })
})

test('subagent.list bounds units, never cuts a batch or reports a partially expired call', async (t) => {
  const units = Array.from({ length: 513 }, (_, i) => unit(`unit${i}`, i, 'failed'))
  units[0] = unit('split-0', 0, 'failed')
  units[0].tasks[0].task_index = 1
  units[1] = { ...unit('split-1', 1, 'failed'), call_task_indexes: [0, 1] }
  units[512].tasks.push({ task_index: 1, status: 'completed' }, { task_index: 2, status: 'completed' })
  units[511].tasks[0].status = 'completed'
  const { connect } = await gateway(t, { ...fixture, finished_delegations: units })
  const a = await connect()
  const live = await a.list(await a.resume(id))
  assert.equal(live.outcomes.length, 513)
  assert.equal(live.outcomes[0].delegation_id, 'unit2')
  assert.equal(live.outcomes.at(-1).task_index, 2)
  assert.equal(live.delegations.length, 19)
  assert.equal(live.delegations.at(-1).delegation_id, 'unit493')
})

test('subagent.list refuses cold, ambiguous, malformed and unsupported reads; transient failure can recover', async (t) => {
  const sample = fixture.sessions.find((s) => s.id === id)
  const { connect } = await gateway(t, { ...fixture, sessions: [...fixture.sessions,
    { ...sample, id: 'same', profile: peer }, { ...sample, id: 'same' }],
    chat_reads: { [profile]: { fail_once: ['subagent.list'] }, [peer]: { unsupported: ['subagent.list'] } } },
  ['--bench-plain', '--legacy-history'])
  const a = await connect()
  await assert.rejects(a.list(owner), refused('not_found'))
  const snap = await a.resume(id)
  await assert.rejects(a.list(snap), refused('storage_unavailable', 5001))
  assert.deepEqual(await a.list(snap), empty)
  await assert.rejects(a.list(await a.resume('same')), refused('profile_mismatch'))
  await assert.rejects(a.list(snap, 'missing'), refused('profile_mismatch'))
  await assert.rejects(a.list(await a.resume('scout-chat-001', peer)), refused('profile_mismatch'))
  await assert.rejects(a.list({ session_id: 'rt:scout-chat-001' }, peer), { code: -32601 })
  await assert.rejects(a.rpc('subagent.list', { ...owner, limit: 1 }), refused('invalid_params'))
  await assert.rejects(a.rpc('subagent.list', { session_id: 42 }), refused('invalid_params'))
})

const handle = ({ session_id, subscription_id }) => ({ session_id, subscription_id })
async function detach(socket, snap, detached, profile) {
  assert.deepEqual(await socket.rpc('session.detach', { ...handle(snap), profile }), { ...handle(snap), detached })
}

test('session.detach retires exactly one handle; duplicate opens and stale or foreign requests cannot drop another', async (t) => {
  const { connect, counts } = await gateway(t, fixture)
  const a = await connect(), b = await connect()
  const x = await a.resume(id)
  await detach(a, { ...x, session_id: id }, false)
  await detach(a, x, false, peer)
  await detach(b, x, false)
  assert.deepEqual(handle(await a.rpc('session.activate', { session_id: x.session_id })), handle(x))
  const y = await b.resume(id)
  assert.notEqual(x.subscription_id, y.subscription_id)
  await detach(a, y, false)
  await detach(a, x, true, profile)
  await detach(a, x, false)
  const replacement = await a.resume(id)
  assert.notEqual(replacement.subscription_id, x.subscription_id)
  await detach(a, x, false)
  await detach(a, replacement, true)
  assert.deepEqual(handle(await b.resume(id)), handle(y))
  await detach(b, y, true)
  await counts({ 'session.resume': 4, 'session.activate': 1, 'session.detach': 9 })
})

test('session.detach stops a running stream only on that view and keeps its other chat and global notifications', async (t) => {
  const { connect, counts } = await gateway(t)
  const a = await connect(), b = await connect()
  const x = await a.resume('bench-2'), y = await b.resume(x.session_id)
  const other = await a.resume('bench-3')
  const receipt = await a.rpc('prompt.submit', { session_id: x.session_id, text: 'bench stream 1 8' })
  assert.equal((await a.until('message.start')).subscription_id, x.subscription_id)
  await detach(a, x, true)
  const retired = a.events.length
  const done = await b.until('message.complete')
  assert.equal(done.payload.status, 'ok')
  const stream = b.events.filter((e) => e.session_id)
  assert.equal(stream.filter((e) => e.type === 'message.delta').length, 8)
  assert.equal(stream.filter((e) => e.type === 'message.complete').length, 1)
  assert.equal(stream.filter((e) => e.type === 'message.delta').map((e) => e.payload.text).join(''), done.payload.text)
  stream.forEach((e, i) => {
    assert.equal(e.seq, y.last_sequence + i + 1)
    assert.equal(e.session_id, y.session_id)
    assert.equal(e.subscription_id, y.subscription_id)
    assert.equal(e.admission_id, receipt.admission_id)
  })
  const change = await a.until('sessions.changed', retired)
  assert.deepEqual(change.payload.changes[0].session_ids, ['bench-2'])
  assert.deepEqual(change, await b.until('sessions.changed', b.events.indexOf(done) + 1))
  assert.deepEqual(a.events.slice(retired).filter((e) => e.session_id), [])
  const { ws_out, turn } = await counts({ 'session.resume': 3, 'prompt.submit': 1, 'session.detach': 1 })
  assert.equal(ws_out['message.complete'].n, 1)
  assert.equal(ws_out['sessions.changed'].n, 4)
  if (turn) {
    assert.equal(turn.owner_ordered, false) // A peer delivery isn't a successful owner write.
    assert.equal(turn.owner_tail, true)
  }
  const offset = a.events.length
  await a.rpc('prompt.submit', { session_id: other.session_id, text: 'Still open' })
  assert.equal((await a.until('message.complete', offset)).subscription_id, other.subscription_id)
  const reopened = await a.rpc('session.resume', { session_id: 'bench-2' })
  assert.notEqual(reopened.subscription_id, x.subscription_id)
  assert.equal(reopened.messages.at(-1).text, done.payload.text)
  assert.equal(reopened.last_sequence, done.seq)
  await b.rpc('ping')
  assert.deepEqual(b.events.filter((e) => e.session_id), stream)
  await counts({ 'session.resume': 4, 'prompt.submit': 2, 'session.detach': 1, ping: 1 })
})

test('closing the sender preserves active children, reconnect and the peer completion with current handles', async (t) => {
  const { connect, counts } = await gateway(t, fixture)
  const a = await connect(), b = await connect()
  const x = await a.resume(id), y = await b.resume(id)
  assert.notEqual(x.subscription_id, y.subscription_id)
  await a.rpc('prompt.submit', { session_id: x.session_id, text: 'bench subagents 2 2' })
  await a.until('subagent.start')
  await a.close()
  const c = await connect()
  const z = await c.resume(id)
  assert.notEqual(z.subscription_id, x.subscription_id)
  assert.equal(z.running, true)
  await detach(c, x, false)
  assert.equal((await c.list(z)).subagents.length, 2)
  const end = await b.until('message.complete')
  await c.until('message.complete')
  const received = c.events.filter((e) => e.session_id)
  assert.deepEqual(received, b.events.filter((e) => e.session_id && e.seq > z.last_sequence)
    .map((e) => ({ ...e, subscription_id: z.subscription_id })))
  assert.equal(received.at(-1).seq, end.seq)
  assert.equal(end.subscription_id, y.subscription_id)
  assert.equal((await c.list(z)).outcomes.length, 2)
  const { ws_out } = await counts({ 'session.resume': 3, 'prompt.submit': 1, 'subagent.list': 2, 'session.detach': 1 })
  assert.equal(ws_out['message.complete'].n, 2)
})

test('a retired viewer cannot rejoin by sending; cancel and subsequent edits use only current handles', async (t) => {
  const { connect, counts } = await gateway(t, fixture)
  const a = await connect(), b = await connect()
  const x = await a.resume(id), y = await b.resume(id)
  await detach(a, x, true)
  const first = await a.rpc('prompt.submit', { session_id: id, text: 'bench subagents 2 30' })
  assert.equal((await b.until('message.start')).subscription_id, y.subscription_id)
  assert.equal((await b.list(y)).subagents.length, 2)
  const target = { session_id: y.session_id }
  const reads = async () => [await b.rpc('session.context_breakdown', target), await b.rpc('session.control.read', target)]
  const active = await reads()
  await detach(b, y, true)
  // The running chat stays readable, but neither poll should subscribe to its later events.
  assert.deepEqual(await reads(), active)
  assert.equal((await a.list(x)).subagents.length, 2)
  const z = await a.resume(id)
  assert.equal(z.running, true)
  assert.notEqual(z.subscription_id, x.subscription_id)
  assert.deepEqual(a.events.filter((e) => e.session_id), [])
  await a.rpc('prompt.cancel', { session_id: z.session_id, admission_id: first.admission_id })
  const cancelled = await a.until('message.complete')
  assert.equal(cancelled.subscription_id, z.subscription_id)
  assert.equal(cancelled.payload.status, 'interrupted')
  assert.deepEqual(await a.list(z), empty)
  await a.rpc('session.mutate', { session_id: z.session_id, request_id: 'rename',
    expected_revision: z.revision, operation: 'rename', payload: { title: 'Reopened' } })
  const update = await a.until('session.updated')
  assert.equal(update.subscription_id, z.subscription_id)
  assert.equal(update.payload.title, 'Reopened')
  await b.rpc('ping')
  assert.deepEqual(b.events.filter((e) => e.type === 'message.complete' || e.type === 'session.updated'), [])
  await counts({ 'session.resume': 3, 'session.detach': 2, 'prompt.submit': 1, 'prompt.cancel': 1,
    'session.context_breakdown': 2, 'session.control.read': 2, 'session.mutate': 1, 'subagent.list': 3, ping: 1 })
})

test('stored submit uses its acknowledged id only on the submitting handle', async (t) => {
  const { connect, counts } = await gateway(t, fixture, ['--bench-plain', '--legacy-history'])
  const a = await connect(), b = await connect()
  const x = await a.resume(id), y = await b.resume(id)
  const receipt = await a.rpc('prompt.submit', { session_id: id, text: 'Stored send' })
  assert.equal(receipt.session_id, id)
  await a.until('message.complete')
  await b.until('message.complete')
  const mine = a.events.filter((e) => e.session_id)
  assert.deepEqual(mine.map((e) => e.type), ['message.start', 'message.delta', 'message.delta', 'message.delta', 'message.complete'])
  for (const e of mine) {
    assert.deepEqual(handle(e), { session_id: id, subscription_id: x.subscription_id })
    assert.equal(e.admission_id, receipt.admission_id)
  }
  assert.deepEqual(b.events.filter((e) => e.session_id), mine.map((e) => ({ ...e, ...handle(y) })))
  const offset = a.events.length
  const second = await a.rpc('prompt.submit', { session_id: id, text: 'bench subagents 2 30' })
  const start = await a.until('message.start', offset)
  assert.equal(start.session_id, id)
  await detach(a, x, true)
  const z = await a.resume(id)
  await a.rpc('prompt.cancel', { session_id: z.session_id, admission_id: second.admission_id })
  assert.deepEqual(handle(await a.until('message.complete', offset)), handle(z))
  await counts({ 'session.resume': 3, 'prompt.submit': 2, 'session.detach': 1, 'prompt.cancel': 1 })
})

test('detach on create rejects malformed or closing arguments and keeps profile boundaries', async (t) => {
  const { connect } = await gateway(t, { ...fixture, chat_reads: { [peer]: { unsupported: ['session.detach'] } } },
    ['--bench-plain', '--legacy-history'])
  const a = await connect()
  const x = await a.rpc('session.create', { request_id: 'new' })
  const y = await a.rpc('session.create', { request_id: 'new', profile: peer })
  assert.equal(y.info.profile_name, peer)
  assert.notEqual(x.session_id, y.session_id)
  assert.deepEqual(handle(await a.resume(x.session_id)), handle(x))
  for (const params of [{}, { session_id: x.session_id }, { ...handle(x), session_id: '' },
    { ...handle(x), subscription_id: 0 }, { ...handle(x), limit: 1 }, { ...handle(x), profile: null },
    { ...handle(x), profile: '' }, { ...handle(x), end_reason: 'cli_close' },
    { ...handle(x), reset_to_session_id: y.session_id }]) {
    await assert.rejects(a.rpc('session.detach', params), refused('invalid_params'))
  }
  await assert.rejects(a.rpc('session.detach', { ...handle(x), profile: 'missing' }), refused('profile_mismatch'))
  await assert.rejects(a.rpc('session.detach', { ...handle(y), profile: peer }), { code: -32601 })
  await assert.rejects(a.resume(y.session_id), refused('profile_mismatch'))
  await assert.rejects(a.rpc('prompt.submit', { session_id: y.session_id, text: 'wrong chat' }), refused('profile_mismatch'))
  await detach(a, x, true)
  assert.deepEqual(handle(await a.resume(y.session_id, peer)), handle(y))
})
