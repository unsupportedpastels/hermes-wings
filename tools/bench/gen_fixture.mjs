#!/usr/bin/env node
/**
 * Writes the benchmark fixture: the golden fixture's shapes with 6 agents and
 * 1,760 chats, ten pinned chats of 60 messages and one of 2,000 messages with
 * code, tables, images and tool calls. The same input always gives the same file.
 *
 *   node tools/bench/gen_fixture.mjs <out.json>
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'

import { tokens } from './gateway_bench.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))
const golden = JSON.parse(fs.readFileSync(path.resolve(here, '../../fixtures/golden-state.json'), 'utf8'))
const out = process.argv[2]
if (!out) throw new Error('usage: gen_fixture.mjs <out.json>')

const AGENTS = [
  // The name every gateway gives its main agent, and names that sort after it.
  ['default', 900], ['research-agent', 380], ['release-agent', 220],
  ['support-agent', 140], ['writer-agent', 80], ['notes-agent', 40],
]
const WORDS = 'sync index cache retry report merge layout parser queue budget window export filter release journal metric'.split(' ')
const now = golden.meta.reference_epoch_s
let seed = 20261223
const rnd = (n) => {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0
  return Math.floor((seed / 2 ** 32) * n)
}
const words = (n) => Array.from({ length: n }, () => WORDS[rnd(WORDS.length)]).join(' ')

/** An 800 x 450 PNG with soft noise, about the size of a real screenshot. */
function png(tint) {
  const [w, h] = [800, 450]
  const raw = Buffer.alloc((w * 3 + 1) * h)
  for (let y = 0; y < h; y += 1) {
    for (let x = 0; x < w; x += 1) {
      const at = y * (w * 3 + 1) + 1 + x * 3
      const edge = x % 160 < 2 || y % 90 < 2 ? 60 : 0
      raw[at] = (tint * 40 + (x >> 3) + rnd(4) + edge) & 255
      raw[at + 1] = (80 + (y >> 2) + rnd(4) + edge) & 255
      raw[at + 2] = (120 + edge) & 255
    }
  }
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data])
    const frame = Buffer.alloc(8 + body.length)
    frame.writeUInt32BE(data.length, 0)
    body.copy(frame, 4)
    frame.writeUInt32BE(zlib.crc32(body), 4 + body.length)
    return frame
  }
  const head = Buffer.alloc(13)
  head.writeUInt32BE(w, 0)
  head.writeUInt32BE(h, 4)
  head.set([8, 2, 0, 0, 0], 8)
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', head), chunk('IDAT', zlib.deflateSync(raw, { level: 6 })), chunk('IEND', Buffer.alloc(0)),
  ])
}

const reply = tokens(12000).join('').split('\n\n### Step ').slice(1).map((part) => part.replace(/^\d+\n\n/, ''))

/** User question, tool call, tool result and Markdown answer, over and over. */
function chat(sid, count, base, images) {
  const rows = []
  const add = (row) => rows.push({ id: base + rows.length, row_id: base + rows.length, session_id: sid, ...row, timestamp: now - (count - rows.length) * 40 })
  for (let turn = 0; rows.length < count; turn += 1) {
    if (images && turn % 8 === 7) {
      const file = `/srv/workspaces/outputs/bench-${(turn >> 3) % 6}.png`
      // How the gateway stores an attached image; both apps then load the file on their own.
      add({ role: 'user', content: `@image:${file}\nScreenshot for step ${turn + 1}: ${words(8)}` })
    } else {
      add({ role: 'user', content: `Step ${turn + 1}: please check the ${words(6)} and tell me what changed.` })
    }
    for (let k = 0; k < 1 + (turn % 3); k += 1) {
      const id = `call_${sid}_${turn}_${k}`
      const terminal = k % 2 === 1
      const args = terminal ? { command: `cargo test -p ${WORDS[(turn + k) % WORDS.length]} --locked` } : { path: `/srv/workspaces/alpha-core/src/${WORDS[(turn + k) % WORDS.length]}.rs`, offset: 1, limit: 80 }
      const name = terminal ? 'terminal' : 'read_file'
      add({ role: 'assistant', content: '', tool_calls: [{ id, type: 'function', function: { name, arguments: JSON.stringify(args) } }] })
      const body = Array.from({ length: 24 }, (_, i) => `${i + 1}|    let ${WORDS[(turn + i) % WORDS.length]}_${i} = step(${turn}, ${i});`).join('\n')
      add({ role: 'tool', tool_call_id: id, tool_name: name, name, args, content: JSON.stringify(terminal ? { output: body, exit_code: 0 } : { path: args.path, total_lines: 24, content: body }) })
    }
    add({ role: 'assistant', content: `Answer ${turn + 1}. ${reply[turn % reply.length]}` })
  }
  rows.length = count
  // A cut in the middle of a turn still ends with an answer.
  rows[count - 1] = { ...rows[count - 1], role: 'assistant', content: `Last answer of ${sid}.\n\n${reply[0]}` }
  for (const key of ['tool_calls', 'tool_call_id', 'tool_name', 'name', 'args']) delete rows[count - 1][key]
  return rows
}

const agent = golden.agents.find((a) => a.is_default)
const screen = golden.display_status[agent.name]
const agents = AGENTS.map(([name], i) => ({
  ...agent, name, is_default: i === 0, path: `/var/lib/hermes-sample/${name}`,
  display_name: i === 0 ? 'Hermes' : name.replace('-agent', '').replace(/^./, (c) => c.toUpperCase()),
  bot_title: i === 0 ? 'Hermes' : name, description: `Synthetic ${name} for the benchmark.`,
}))
// Two projects for the main agent, so that all measured chats fit on the screen below them.
const projects = golden.projects.map((p, i) => ({ ...p, profile: AGENTS[Math.max(0, i - 1)][0] }))
const shape = golden.sessions.find((s) => s.id === 'chat-rich')
const sessions = []
const messages = {}
for (const [profile, count] of AGENTS) {
  const own = projects.filter((p) => p.profile === profile)
  for (let i = 0; i < count; i += 1) {
    const id = `chat-${profile.slice(0, 3)}-${String(i + 1).padStart(4, '0')}`
    const project = own.length && i % 4 === 1 ? own[rnd(own.length)] : null
    const last = now - 600 - i * 1700 - rnd(900)
    sessions.push({
      ...shape, id, profile, is_default_profile: profile === 'default', title: `${words(4)} ${i + 1}`, preview: words(14),
      started_at: last - 1600, ended_at: last, last_active: last, message_count: 2 + rnd(80), tool_call_count: rnd(30),
      input_tokens: 1000 + rnd(90000), output_tokens: 200 + rnd(9000), actual_cost_usd: rnd(900) / 1000, estimated_cost_usd: rnd(900) / 1000,
      cwd: project?.primary_path ?? '/srv/workspaces/home', project_id: project?.id ?? null, git_branch: null, unread: i % 97 === 5,
    })
  }
}
// The measured chats are the primary agent's newest ones, so both apps show them near the top.
const measured = [['bench-long', 'Bench long chat', 2000], ...Array.from({ length: 10 }, (_, i) => [`bench-${i + 1}`, `Bench chat ${i + 1}`, 60])]
measured.forEach(([id, title, count], i) => {
  const row = sessions[i]
  Object.assign(row, { id, title, message_count: count, last_active: now - 60 * (i + 1), project_id: null, cwd: '/srv/workspaces/home', unread: false, preview: `Last answer of ${id}.` })
  messages[id] = chat(id, count, 1_000_000 * (i + 1), id === 'bench-long')
})
const files = { ...golden.files }
for (let i = 0; i < 6; i += 1) {
  const data = png(i)
  files[`/srv/workspaces/outputs/bench-${i}.png`] = { mime: 'image/png', base64: data.toString('base64'), size: data.length, mtime: now }
}
fs.writeFileSync(out, JSON.stringify({
  ...golden, agents, projects, sessions, messages, files, live_sessions: [], live_work_roster: [], pending_approvals: {},
  display_status: Object.fromEntries(agents.map((a) => [a.name, { ...screen, profile: a.name, profile_key: a.name }])),
}))
console.log(`${agents.length} agents, ${sessions.length} chats, ${messages['bench-long'].length} messages in the long chat, ${fs.statSync(out).size} bytes`)
