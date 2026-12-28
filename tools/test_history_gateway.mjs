/** node --test tools/test_history_gateway.mjs
 *  To drive the same chat from a client, run this script with --write-fixture <new temp path>,
 *  then pass --fixture <path> --bench [--legacy-history] to mock_gateway.mjs.
 */
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import test from 'node:test'

const fixture = JSON.parse(fs.readFileSync(new URL('../fixtures/golden-state.json', import.meta.url)))
const base = fixture.sessions.find((s) => s.id === 'chat-one-item')
const sid = 'chat-history'
const root = `/api/sessions/${sid}`
const owner = { session_id: sid, profile: base.profile }
const rows = Array.from({ length: 10_000 }, (_, i) => {
  // A compacted prompt at the page boundary has a new address but keeps its first-row cursor.
  const id = i === 998 ? 50_000 : 10_000 + i
  const role = i % 2 ? 'assistant' : 'user'
  return { id, row_id: id, session_id: sid, role, content: `${role} ${i}`, timestamp: fixture.meta.reference_epoch_s - 10_000 + i }
})
fixture.sessions.unshift({ ...base, id: sid, title: 'History paging', preview: rows.at(-1).content,
  started_at: rows[0].timestamp, ended_at: rows.at(-1).timestamp, last_active: rows.at(-1).timestamp,
  message_count: rows.length })
fixture.messages[sid] = rows
fixture.timeline_first_ids = { [sid]: { 50000: 10998 } }

if (process.argv[2] === '--write-fixture') {
  fs.writeFileSync(process.argv[3], JSON.stringify(fixture), { flag: 'wx' })
  process.exit(0)
}

async function gateway(t, flags = [], data = fixture) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'history-'))
  const file = path.join(dir, 'fixture.json')
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }))
  fs.writeFileSync(file, JSON.stringify(data))
  const child = spawn(process.execPath, [path.join(import.meta.dirname, 'mock_gateway.mjs'), '--fixture', file, ...flags],
    { stdio: ['ignore', 'pipe', 'inherit'] })
  const closed = once(child, 'close')
  t.after(async () => { child.kill(); await closed })
  const lines = readline.createInterface({ input: child.stdout })
  const { value } = await lines[Symbol.asyncIterator]().next()
  assert.ok(value, 'gateway exited before readiness')
  const { url, control, token } = JSON.parse(value)
  const get = async (route, status = 200) => {
    const response = await fetch(url + route, { headers: { 'X-Hermes-Session-Token': token, 'Accept-Encoding': 'gzip' } })
    assert.equal(response.status, status, route)
    return response.json()
  }
  return { get, traffic: async () => (await fetch(`${control}/traffic`)).json() }
}

test('10k: follow metadata cursors in display order, then jump once without intervening body reads', async (t) => {
  const { get, traffic } = await gateway(t, ['--bench'])
  const paths = []
  let cursor = 0
  let anchor
  for (let i = 0; i < rows.length; i += 1000) {
    const route = `${root}/timeline?profile=${owner.profile}` + (cursor ? `&limit=500&after_row_id=${cursor}` : '')
    paths.push(route)
    const page = await get(route)
    assert.equal(page.entries.length, 500)
    const entries = rows.slice(i, i + 1000).filter((m) => m.role === 'user')
      .map(({ id, content, timestamp }) => ({ row_id: id, preview: content, timestamp }))
    const more = i + 1000 < rows.length
    assert.deepEqual(page, { ...owner, entries, pagination: { limit: 500, after_row_id: cursor, returned: 500,
      total: 5000, has_more: more, next_cursor: more ? 10998 + i : null } })
    cursor = page.pagination.next_cursor
    anchor ??= page.entries.at(-1).row_id
  }
  const route = `${root}/messages/around?profile=${owner.profile}&inline_images=false&row_id=${anchor}&limit=120&tool_preview_chars=2048`
  paths.push(route)
  const page = await get(route)
  assert.deepEqual(page, { ...owner, messages: rows.slice(998, 1118), pagination: { row_id: anchor, limit: 120,
    returned: 120, order: 'oldest', offset: 998, total: 10000, has_older: true, has_newer: true } })
  const seen = await traffic()
  assert.deepEqual(seen.log.map(([, status, method, path]) => [status, method, path]), paths.map((p) => [200, 'GET', p]))
  t.diagnostic(JSON.stringify(seen.http))
  const newer = await get(`${root}/messages?order=oldest&offset=1117&limit=3&include_compacted=true`)
  assert.deepEqual(newer.messages, rows.slice(1117, 1120))
})

test('around starts on an exact prompt, not a centered window or a latest page', async (t) => {
  const { get } = await gateway(t, ['--bench-plain'])
  for (const [offset, limit] of [[0, 120], [250, 1], [9998, 7]]) {
    const row_id = rows[offset].id
    const page = await get(`${root}/messages/around?row_id=${row_id}` + (offset ? `&limit=${limit}` : ''))
    const messages = rows.slice(offset, offset + limit)
    assert.deepEqual(page, { ...owner, messages, pagination: { row_id, limit, returned: messages.length,
      order: 'oldest', offset, total: rows.length, has_older: offset > 0, has_newer: offset + limit < rows.length } })
  }
  for (const id of [10001, 10998, 6001, 99999]) {
    assert.deepEqual(await get(`${root}/messages/around?row_id=${id}`, 404), { detail: 'Prompt not found' })
  }
  const end = await get(`${root}/timeline?limit=2&after_row_id=99999`)
  assert.deepEqual(end.pagination, { limit: 2, after_row_id: 99999, returned: 0, total: 5000, has_more: false, next_cursor: null })
  const last = await get(`${root}/timeline?limit=3&after_row_id=19995`)
  assert.deepEqual(last.entries.map((entry) => entry.row_id), [19996, 19998])
  assert.deepEqual(last.pagination, { limit: 3, after_row_id: 19995, returned: 2, total: 5000, has_more: false, next_cursor: null })
})

test('session id and serving owner must both match, including with no profile query', async (t) => {
  const { get } = await gateway(t)
  for (const route of ['timeline?limit=1', 'messages/around?row_id=6001']) {
    const peer = `/api/sessions/scout-chat-001/${route}`
    await get(peer, 404)
    await get(`${peer}&profile=primary-agent`, 404)
    await get(`/api/sessions/scout-chat/${route}&profile=secondary-agent`, 404)
    const answer = await get(`${peer}&profile=secondary-agent`)
    assert.equal(answer.profile, 'secondary-agent')
    assert.equal(answer.session_id, 'scout-chat-001')
    assert.equal((answer.entries ?? answer.messages)[0].row_id, 6001)
  }
})

test('reject missing, invalid and out-of-range query values instead of clamping or returning a tail', async (t) => {
  const { get } = await gateway(t)
  for (const query of ['limit=0', 'limit=501', 'after_row_id=-1', 'after_row_id=1.5']) {
    await get(`${root}/timeline?${query}`, 422)
  }
  for (const query of ['', 'row_id=0', 'row_id=no', 'row_id=10000&limit=121', 'row_id=10000&limit=0',
    'row_id=10000&tool_preview_chars=0', 'row_id=10000&tool_preview_chars=65537']) {
    await get(`${root}/messages/around?${query}`, 422)
  }
})

test('rewound rows are absent; compacted prompts keep their slots across index, jump and continuation', async (t) => {
  const chat = [
    { ...rows[0], active: 0, compacted: 1 },
    { ...rows[1], active: 0, compacted: 1 },
    { ...rows[2], active: 0, compacted: 0 },
    rows[4], rows[5],
  ]
  const { get } = await gateway(t, [], { ...fixture, messages: { [sid]: chat } })
  const index = await get(`${root}/timeline`)
  assert.deepEqual(index.entries.map((entry) => entry.row_id), [10000, 10004])
  await get(`${root}/messages/around?row_id=10002`, 404)
  const page = await get(`${root}/messages/around?row_id=10004`)
  assert.deepEqual([page.pagination.offset, page.pagination.total], [2, 4])
  assert.deepEqual((await get(`${root}/messages?order=oldest&offset=2&include_compacted=true`)).messages, page.messages)
})

test('rotated display order, prompt eligibility, Unicode preview and tool preview do not alter the source', async (t) => {
  const chat = [
    { id: 90, role: 'user', content: [{ text: '  first\n  prompt' }, { type: 'image' }] },
    { id: 91, role: 'tool', tool_name: 'terminal', content: JSON.stringify({ output: '📌'.repeat(12), exit_code: 0 }) },
    { id: 92, role: 'user', content: 'hidden', display_kind: 'hidden' },
    { id: 93, role: 'user', content: '   ' },
    { id: 94, role: 'user', content: '[ASYNC COMPLETE] done' },
    { id: 12, role: 'user', content: '📌'.repeat(121) },
  ].map((m, i) => ({ ...m, timestamp: 100 - i, session_id: sid }))
  const data = { ...fixture, messages: { [sid]: chat }, sessions: [{ ...base, id: sid, _lineage_ids: ['root', sid] }] }
  const { get } = await gateway(t, [], data)
  const first = await get(`${root}/timeline?limit=1`)
  assert.deepEqual(first.entries, [{ row_id: 90, preview: 'first prompt', timestamp: 100 }])
  assert.equal(first.pagination.total, 2)
  assert.equal(first.pagination.next_cursor, 90)
  const next = await get(`${root}/timeline?limit=1&after_row_id=90`)
  assert.deepEqual(next.entries, [{ row_id: 12, preview: '📌'.repeat(119) + '…', timestamp: 95 }])
  assert.deepEqual((await get(`${root}/timeline?limit=1&after_row_id=99`)).entries, first.entries)
  for (const id of [91, 92, 93, 94]) await get(`${root}/messages/around?row_id=${id}`, 404)
  const page = await get(`${root}/messages/around?row_id=90&tool_preview_chars=3`)
  const tool = page.messages[1]
  assert.deepEqual(JSON.parse(tool.content), { output: '📌📌📌', exit_code: 0 })
  assert.deepEqual([tool.content_truncated, tool.content_chars, tool.content_bytes],
    [true, [...chat[1].content].length, Buffer.byteLength(chat[1].content)])
  assert.deepEqual((await get(`${root}/messages/around?row_id=90`)).messages, chat)
})

test('tool previews match byte for byte across jump, forward overlap, tail and cursor pages', async (t) => {
  const limit = 120
  const cap = 2048
  const chat = rows.slice(0, limit + 4)
  const tool = (i, tool_name, content) => { chat[i] = { ...chat[i], role: 'tool', tool_name, content } }
  const file = { content: '🟦'.repeat(cap * 2), total_lines: 7, path: 'f.txt' }
  tool(limit - 1, 'terminal', JSON.stringify({ stdout: 'x'.repeat(cap), stderr: 'y'.repeat(cap), exit_code: 1 }))
  tool(limit, 'web_search', 'z'.repeat(cap * 2))
  tool(limit + 1, 'read_file', JSON.stringify(file))
  const boundary = chat[limit + 1]
  const { get, traffic } = await gateway(t, ['--bench'], { ...fixture, messages: { [sid]: chat } })
  const messages = `${root}/messages`
  const query = `profile=${owner.profile}&inline_images=false&tool_preview_chars=${cap}`
  const jump = await get(`${messages}/around?row_id=${chat[2].id}&limit=${limit}&${query}`)
  const offset = jump.pagination.offset + jump.pagination.returned - 1
  const page = `${messages}?include_compacted=true&${query}`
  const newer = await get(`${page}&order=oldest&offset=${offset}&limit=${limit}`)
  const tail = await get(`${page}&order=latest&limit=3`)
  const older = await get(`${page}&order=latest&limit=2&before_cursor=${tail.pagination.next_cursor}`)
  const preview = jump.messages.at(-1)
  assert.deepEqual(preview, { ...boundary, content: JSON.stringify({ ...file, content: '🟦'.repeat(cap) }),
    content_truncated: true, content_chars: [...boundary.content].length, content_bytes: Buffer.byteLength(boundary.content) })
  assert.deepEqual(JSON.parse(jump.messages.at(-3).content), { stdout: 'x'.repeat(cap / 2), stderr: 'y'.repeat(cap / 2), exit_code: 1 })
  assert.deepEqual(jump.messages.at(-2), chat[limit])
  assert.deepEqual(newer.messages.slice(1), chat.slice(offset + 1))
  const bytes = (row) => Buffer.byteLength(JSON.stringify(row))
  t.diagnostic(`offset ${offset}, row ${preview.id}, jump/forward/tail bytes: ${[preview, newer.messages[0], tail.messages[0]].map(bytes)}`)
  for (const row of [newer.messages[0], tail.messages[0]]) assert.ok(JSON.stringify(row) === JSON.stringify(preview))
  assert.deepEqual(older.messages, jump.messages.slice(-3, -1))
  assert.deepEqual((await get(`${messages}/${boundary.id}`)).message, boundary)
  assert.deepEqual((await get(`${messages}?order=oldest&offset=${offset}&limit=1`)).messages, [boundary])
  assert.equal((await traffic()).log.length, 6)
  await get(`${messages}?tool_preview_chars=0`, 422)
})

test('sidecar-only Steer stays visible but only the original prompt and inline Steer are jump targets', async (t) => {
  const marker = (text) => `[OUT-OF-BAND USER MESSAGE]\n${text}\n[/OUT-OF-BAND USER MESSAGE]`
  const sidecar = { ...rows[2], display_kind: 'steer', content: rows[0].content, timestamp: rows[0].timestamp,
    api_content: marker('sidecar'), display_content: 'sidecar' }
  const inline = { ...rows[4], display_kind: 'steer', content: marker('inline'), display_content: 'inline' }
  const chat = [rows[0], sidecar, inline, rows[5]]
  const { get } = await gateway(t, [], { ...fixture, messages: { [sid]: chat } })
  const index = await get(`${root}/timeline`)
  t.diagnostic(`timeline IDs: ${index.entries.map((e) => e.row_id)}, sidecar: ${sidecar.id}`)
  const jump = (id, status) => get(`${root}/messages/around?row_id=${id}`, status)
  assert.deepEqual((await get(`${root}/messages?order=oldest&include_compacted=true`)).messages, chat)
  assert.deepEqual((await jump(rows[0].id)).messages, chat)
  const page = await jump(inline.id)
  assert.deepEqual([page.pagination.offset, page.pagination.total], [chat.indexOf(inline), chat.length])
  assert.deepEqual(page.messages, chat.slice(chat.indexOf(inline)))
  assert.deepEqual(await jump(sidecar.id, 404), { detail: 'Prompt not found' })
  assert.deepEqual(index.entries.map((e) => [e.row_id, e.preview]), [[rows[0].id, rows[0].content], [inline.id, 'inline']])
  assert.equal(index.pagination.total, 2)
})

test('missing history routes are independent of compression; older messages remain reachable', async (t) => {
  const { get, traffic } = await gateway(t, ['--legacy-history', '--bench'])
  for (const route of ['timeline', 'messages/around?row_id=10000']) {
    assert.deepEqual(await get(`${root}/${route}`, 404), { detail: 'No such API endpoint' })
  }
  const tail = await get(`${root}/messages?order=latest&limit=30`)
  assert.deepEqual(tail.messages, rows.slice(-30))
  let cursor = tail.pagination.next_cursor
  let end = rows.length - 30
  while (end > 0) {
    assert.ok(cursor)
    const page = await get(`${root}/messages?order=latest&limit=500&before_cursor=${cursor}`)
    const start = Math.max(0, end - 500)
    assert.deepEqual(page.messages, rows.slice(start, end))
    end = start
    cursor = page.pagination.next_cursor
  }
  assert.equal(cursor, null)
  const counts = (await traffic()).http['GET /api/sessions/:id/messages']
  assert.equal(counts.n, 21)
  assert.ok(counts.wire < counts.body)
  t.diagnostic(JSON.stringify(counts))
})
