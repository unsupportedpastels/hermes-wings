// Writes the synthetic turn a gateway starts itself, as its history page and its live events, with
// the rows Hermes Desktop's own code makes of both. Needs an exported Desktop source tree:
//   node tools/gen_held_turn.mjs <desktop dir> <out.json>
import { createRequire } from 'node:module'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

const [desktop, out] = process.argv.slice(2).map(p => resolve(p))
const from = createRequire(join(desktop, 'package.json'))
const { build } = from('esbuild')

const at = 1_797_900_000
const read = (path, offset, limit) => ['read_file', { path: `/srv/work/demo/src/${path}`, ...(offset ? { offset, limit } : {}) }]
const run = (...cmds) => ['terminal', { command: ['TREE=/srv/work/demo', ...cmds].join('; ') }]
// Tool rounds: thought, text the gateway withholds, calls.
const rounds = [
  ['**Scrutinizing findings for real impact**\n\nEvery claim needs its own check.', '',
    [run('cd "$TREE"', 'git status --short', 'git diff --stat'), read('review.test.tsx'), read('index.tsx', 100, 90), read('index.ts', 1095, 60)]],
  ['', '', [read('open-chat.ts'), read('owner-open.ts'), read('states.ts', 1715, 90), read('inbox.ts', 295, 80)]],
  ['**Investigating the two stores**', 'Withheld note about the stores.',
    [read('unread.ts', 1160, 40), read('profile.ts', 1245, 30), run('git log -3')]],
  ['', '', [read('profile.ts', 1275, 25), run('git show --stat')]],
  ['**Investigating resolution logic**', '', [read('unread.ts', 245, 35), read('unread-remote.ts', 140, 40)]],
  ['**Investigating state methods**', '', [run('git grep -n owner'), read('unread-remote.ts', 1, 60)]],
  ['**Examining test files**', '', [read('open-chat.test.ts'), read('session.ts', 1675, 30)]]
]

let id = 0
let when = at
const row = fields => ({ id: ++id, session_id: 'held', timestamp: (when += 1), ...fields })
const messages = [
  row({ role: 'user', content: 'Build it.' }),
  row({ role: 'assistant', content: 'Built; the review is on its way.' }),
  row({
    role: 'user',
    content: '[ASYNC DELEGATION COMPLETE]\nThe review passed.',
    display_kind: 'async_delegation_complete',
    display_metadata: { display_text: 'Subagent Task Completed: Review the demo', gateway_input_owner: 'o1' }
  })
]
const events = [
  { type: 'message.start', payload: { turn_id: 'turn-2', display_kind: messages[2].display_kind, display_text: messages[2].display_metadata.display_text, text: messages[2].content } }
]
let n = 0
for (const [thought, text, calls] of rounds) {
  const ids = calls.map(() => `call-${++n}`)
  messages.push(
    row({
      role: 'assistant',
      content: text,
      ...(thought ? { reasoning: thought, reasoning_content: thought } : {}),
      tool_calls: calls.map(([name, args], i) => ({ id: ids[i], type: 'function', function: { name, arguments: JSON.stringify(args) } })),
      display_kind: 'hidden',
      display_metadata: { reasoning_tokens: 40, pending_silence_turn: 'turn-2', silence_admission_id: 'adm-2' }
    })
  )
  if (thought) events.push({ type: 'reasoning.delta', payload: { text: thought } })
  calls.forEach(([name, args], i) => {
    const lines = args.offset ? ` L${args.offset}-${args.offset + args.limit - 1}` : ''
    // agent/display.py: build_tool_preview
    const context = name === 'terminal' ? args.command.slice(0, 80) : args.path.split('/').pop() + lines
    const base = { tool_id: ids[i], tool_call_id: ids[i], name, tool_name: name, context, args }
    const result = JSON.stringify(name === 'terminal' ? { output: 'ok', exit_code: 0, error: null } : { content: '1|demo', total_lines: 2000 })
    messages.push(row({ role: 'tool', tool_name: name, tool_call_id: ids[i], content: result }))
    events.push({ type: 'tool.start', payload: base })
    events.push({ type: 'tool.complete', payload: { ...base, is_error: false, result, duration_s: (40 + 7 * (n + i)) / 1000, inline_diff: null, image_path: null } })
  })
}

const shared = JSON.parse(readFileSync(join(desktop, '../shared/package.json'), 'utf8'))
// Pictures only: no row text comes from an icon package.
const pinned = {
  name: 'pinned-tree',
  setup(b) {
    // The shared package of the same tree, not the one installed.
    b.onResolve({ filter: /^@hermes\/shared(\/|$)/ }, a => {
      const to = shared.exports[a.path.replace('@hermes/shared', '.')]
      return { path: join(desktop, '../shared', typeof to === 'string' ? to : (to.import ?? to.default)) }
    })
    b.onResolve({ filter: /^pixelarticons\// }, a => ({ path: a.path, namespace: 'icon' }))
    b.onLoad({ filter: /.*/, namespace: 'icon' }, () => ({ contents: 'module.exports = {}', loader: 'js' }))
  }
}
const dir = mkdtempSync(join(process.env.TMPDIR ?? '/var/tmp', 'held-turn-'))
try {
  const entry = join(dir, 'entry.ts')
  writeFileSync(entry, `
    export { toChatMessages, upsertToolPart, appendReasoningPart } from '@/lib/chat-messages'
    export { buildToolView } from '@/components/assistant-ui/tool/fallback-model'
  `)
  await build({
    entryPoints: [entry], bundle: true, format: 'esm', platform: 'node', outfile: join(dir, 'desktop.mjs'),
    tsconfig: join(desktop, 'tsconfig.json'), nodePaths: [join(desktop, 'node_modules')], logLevel: 'error', plugins: [pinned],
    define: { 'import.meta.env': '{}' }, jsx: 'automatic', loader: { '.svg': 'text', '.png': 'text', '.css': 'empty' }
  })
  const { window } = new (from('jsdom').JSDOM)('', { url: 'http://localhost/' })
  for (const key of Object.getOwnPropertyNames(window)) if (!(key in globalThis)) globalThis[key] = window[key]
  globalThis.window = window
  const d = await import(pathToFileURL(join(dir, 'desktop.mjs')).href)
  const shown = part => {
    if (part.type === 'reasoning') return ['thought', part.text]
    if (part.type === 'text') return ['text', part.text]
    const view = d.buildToolView(part, '')
    return ['tool', view.title, view.durationLabel ?? '']
  }
  const stored = d.toChatMessages(structuredClone(messages)).flatMap(m => m.parts.map(p => (m.role === 'assistant' ? shown(p) : [m.role, p.text])))
  let parts = []
  for (const { type, payload } of events) {
    if (type === 'reasoning.delta') parts = d.appendReasoningPart(parts, payload.text)
    if (type.startsWith('tool.')) parts = d.upsertToolPart(parts, payload, type === 'tool.start' ? 'running' : 'complete')
  }
  const wrap = rows => `[\n${rows.map(r => `    ${JSON.stringify(r)}`).join(',\n')}\n  ]`
  writeFileSync(out, `{\n  "messages": ${wrap(messages)},\n  "events": ${wrap(events)},\n  "stored": ${wrap(stored)},\n  "live": ${wrap(parts.map(shown))}\n}\n`)
} finally {
  rmSync(dir, { recursive: true })
}
