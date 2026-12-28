/** node --test tools/test_project_gateway.mjs (Node 22+) */
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { on, once } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import test from 'node:test'

const fixture = JSON.parse(fs.readFileSync(new URL('../fixtures/golden-state.json', import.meta.url)))
const [project, other] = fixture.projects
const { profile, id: project_id } = project
const peer = 'secondary-agent'
const detail = 'projects.project_sessions'
const base = fixture.sessions.find((s) => s.project_id === project_id)
// Equal activity across both page boundaries. Store oldest first, expect activity then ID descending.
const rows = Array.from({ length: 53 }, (_, i) => ({
  ...base, id: `chat-${'cba'[i % 3]}-${i}`, last_active: base.last_active - Math.floor(i / 3),
  pinned: i === 30, is_active: i === 40,
}))
rows[49]._lineage_root_id = 'old-root'
rows[50]._lineage_ids = ['old-branch']
const ids = (sessions) => sessions.map((s) => s.id)
const lanes = (node) => node.repos.flatMap((r) => r.groups.flatMap((g) => g.sessions))
const expected = ids(rows)

async function gateway(t, flags = [], sample = data) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'project-'))
  const file = path.join(dir, 'fixture.json')
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }))
  fs.writeFileSync(file, JSON.stringify(sample))
  const child = spawn(process.execPath, [path.join(import.meta.dirname, 'mock_gateway.mjs'), '--fixture', file, ...flags],
    { stdio: ['ignore', 'pipe', 'inherit'] })
  const closed = once(child, 'close')
  t.after(async () => { child.kill(); await closed })
  const lines = readline.createInterface({ input: child.stdout })
  const { value } = await lines[Symbol.asyncIterator]().next()
  assert.ok(value, 'gateway exited before readiness')
  const { ws_url, token, control } = JSON.parse(value)
  const ws = new WebSocket(`${ws_url}?token=${token}`)
  t.after(() => ws.close())
  const signal = AbortSignal.any([t.signal, AbortSignal.timeout(10_000)])
  const messages = on(ws, 'message', { signal })
  await once(ws, 'open', { signal })
  let id = 0
  const rpc = async (method, params) => {
    ws.send(JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params }))
    for (;;) {
      const [event] = (await messages.next()).value
      const reply = JSON.parse(event.data)
      if (reply.method === 'event') continue
      assert.equal(reply.id, id)
      if (reply.error) throw Object.assign(new Error(reply.error.message), reply.error)
      return reply.result
    }
  }
  const page = async (params) => (await rpc(detail, { project_id, ...params })).project
  return { rpc, page, traffic: async () => (await fetch(`${control}/traffic`)).json() }
}

const data = { ...fixture, projects: [project, other], sessions: [
  ...rows.toReversed(), { ...base, id: 'other', project_id: other.id }, { ...base, id: 'foreign', profile: peer },
  { ...base, id: 'archived', archived: true }, { ...base, id: 'hidden', hidden: true },
] }

test('bench: two pages of 25 distinct chats, then the exact tail and no cursor', async (t) => {
  const { page, traffic } = await gateway(t, ['--bench'])
  const first = await page({ profile, limit: 25 })
  const second = await page({ profile, limit: 25, cursor: first.nextCursor })
  const head = [...ids(lanes(first)), ...ids(lanes(second))]
  t.diagnostic(`two pages: ${head.length} rows, ${new Set(head).size} unique, cursor advanced: ${first.nextCursor !== second.nextCursor}`)
  assert.equal(new Set(head).size, 50)
  for (const node of [first, second]) {
    assert.equal(lanes(node).length, 25)
    assert.equal(node.hasMore, true)
    assert.equal(typeof node.nextCursor, 'string')
    assert.ok(node.nextCursor.length)
  }
  assert.notEqual(second.nextCursor, first.nextCursor)
  const tail = await page({ profile, limit: 25, cursor: second.nextCursor })
  assert.equal(tail.hasMore, false)
  assert.equal(tail.nextCursor, null)
  assert.deepEqual([...head, ...ids(lanes(tail))], expected)
  for (const node of [first, second, tail]) {
    assert.equal(node.sessionCount, rows.length)
    assert.equal(node.repos[0].sessionCount, rows.length)
    assert.equal(node.repos[0].groups[0].sessionCount, rows.length)
    assert.deepEqual(node.previewSessions, [])
    assert.deepEqual(ids(node.shelfSessions), node === first ? [expected[30], expected[40]] : [])
    assert.deepEqual(node.sessionIds, [...ids(lanes(node)), ...ids(node.shelfSessions)])
  }
  assert.equal((await traffic()).ws_in[detail].n, 3)
})

test('overview cursor opens hydrated lanes with a default page even if the anchor disappears', async (t) => {
  const { rpc, page } = await gateway(t)
  const tree = await rpc('projects.tree', { profile, per_project_limit: 25, pinned_ids: [expected[51]] })
  const [node] = tree.projects
  assert.equal(lanes(node).length, 0)
  assert.deepEqual(ids(node.previewSessions), expected.slice(0, 25))
  assert.deepEqual(ids(node.shelfSessions), [expected[30], expected[40], expected[51]])
  assert.deepEqual(tree.scoped_session_ids, [...expected.slice(0, 25), expected[30], expected[40], expected[51], 'other'])
  const head = await page({ limit: 25, pinned_ids: [expected[0], 'old-root', 'old-branch'] })
  assert.equal(head.nextCursor, node.nextCursor)
  assert.deepEqual(ids(head.shelfSessions), [expected[30], expected[40], expected[49], expected[50]])
  await rpc('session.archive', { session_id: expected[24] })
  const second = await page({ cursor: node.nextCursor })
  assert.deepEqual(ids(lanes(second)), expected.slice(25, 50))
  assert.deepEqual(ids(lanes(await page({ limit: 3, cursor: second.nextCursor }))), expected.slice(50))
})

test('profile and project scope survive ID collisions; reject invalid and misdirected cursors', async (t) => {
  const { page, rpc } = await gateway(t, [], { ...data, projects: [...data.projects, { ...project, profile: peer }] })
  const first = await page({ profile, limit: 1 })
  assert.deepEqual(ids(lanes(first)), expected.slice(0, 1))
  assert.deepEqual(ids(lanes(await page({ profile: peer, limit: 1 }))), ['foreign'])
  assert.equal(await page({ profile: peer, project_id: other.id, limit: 1 }), null)
  for (const params of [{ cursor: first.nextCursor, profile: peer }, { cursor: first.nextCursor, project_id: other.id },
    { cursor: 'bad' }, { cursor: 25 }, { cursor: '' }, { project_id: '' }]) {
    await assert.rejects(page(params), { code: 5063 })
  }
  await rpc('projects.archive', { id: other.id })
  assert.equal(await page({ project_id: other.id, limit: 1 }), null)
})

test('page size bounds, exact boundary, and legacy requests without paging', async (t) => {
  const many = Array.from({ length: 201 }, (_, i) => ({ ...base, id: `long-${i}`, last_active: base.last_active - i }))
  const { page, rpc } = await gateway(t, ['--bench-plain'], { ...data, sessions: many })
  const [overview, empty] = (await rpc('projects.tree', { per_project_limit: 0 })).projects
  assert.equal(overview.previewSessions.length, 1)
  assert.equal(empty.hasMore, false)
  assert.equal(empty.nextCursor, null)
  const last = await page({ cursor: overview.nextCursor, limit: 500 })
  assert.deepEqual(ids(lanes(last)), ids(many.slice(1)))
  assert.equal(last.hasMore, false)
  assert.equal(last.nextCursor, null)
  const capped = await page({ limit: 500 })
  assert.equal(lanes(capped).length, 200)
  const legacy = await page({})
  assert.deepEqual(ids(lanes(legacy)), ids(many))
  assert.equal(legacy.hasMore, undefined)
  const tree = await rpc('projects.tree', {})
  assert.equal(tree.projects[0].previewSessions.length, 3)
  assert.deepEqual(lanes(tree.projects[0]), [])
  assert.deepEqual(tree.scoped_session_ids, ids(many))
})
