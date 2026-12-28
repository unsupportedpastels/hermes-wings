/**
 * Measuring parts of the mock gateway, used only when `--bench` is given:
 * traffic counting, permessage-deflate (what the gateway negotiates on a
 * non-loopback listener), long streaming replies and running subagents.
 *
 * A prompt that starts with `bench stream <seconds> <tokens per second>` or
 * `bench subagents <count> <seconds>` starts that load as a normal turn.
 */
import http from 'node:http'
import zlib from 'node:zlib'

const TAIL = Buffer.from([0, 0, 0xff, 0xff])
/** The gateway holds streamed tokens for at most this long and then sends them together. */
const TOKEN_FLUSH_MS = 33
/** The gateway sends `sessions.changed` at most this often. */
const CHANGED_FLOOR_MS = 2000
const TURN_SLOTS = new Map([['bench-1', 1], ['bench-2', 2]])

const OUT = Buffer.allocUnsafe(1024 * 1024)

/** One synchronous step that keeps the stream open; the public sync calls close it. */
function run(z, buf) {
  const parts = []
  let at = 0
  let left = buf.length
  let room
  do {
    z._handle.writeSync(zlib.constants.Z_SYNC_FLUSH, buf, at, left, OUT, 0, OUT.length)
    const rest = z._writeState[1]
    room = z._writeState[0]
    parts.push(Buffer.from(OUT.subarray(0, OUT.length - room)))
    at += left - rest
    left = rest
  } while (room === 0 || left > 0)
  return Buffer.concat(parts)
}

/** One connection's RFC 7692 state, both directions with context takeover. */
export class Deflate {
  constructor() {
    // The gateway's WebSocket library uses 12 window bits and memory level 5.
    this.out = zlib.createDeflateRaw({ windowBits: 12, memLevel: 5 })
    this.in = zlib.createInflateRaw({ windowBits: 15 })
  }
  pack(buf) {
    return run(this.out, buf).subarray(0, -4)
  }
  unpack(buf) {
    return run(this.in, Buffer.concat([buf, TAIL]))
  }
}

export const DEFLATE_REPLY = 'Sec-WebSocket-Extensions: permessage-deflate; server_max_window_bits=12'
export const offersDeflate = (req) => /permessage-deflate/.test(String(req.headers['sec-websocket-extensions'] || ''))

// The data listener and its loopback alias both call attach's connection handler.
const trafficBySocket = new WeakMap()

function matchesEvent({ turn, name, payload }, params, history) {
  if (name === 'sessions.changed') {
    return params.payload?.changes?.some((change) =>
      change.profile === history.profile && change.session_ids?.includes(turn.storedId))
  }
  if (params.session_id !== turn.sessionId || params.admission_id !== turn.admissionId) return false
  if (name === 'message.complete') return params.payload?.status === 'ok' && params.payload.text === history.answer
  return params.payload === payload
}

// Keep identity private. Resetting the fixture can reuse every wire ID on
// the same socket, and in-place mutations can bump execution generation
// without changing the subscription. A single-listener store has one token
// per row; with multiple viewers, only this connection's original view
// qualifies.
function watchOpen(getStore, conn, id, token, profile, generation) {
  const store = getStore?.()
  const row = store?.sessionsById.get(id)
  if (!row || typeof store.getGeneration !== 'function' || !Number.isInteger(generation) || generation < 1) return null
  const entry = store.subscriptions.get(id)
  const view = entry instanceof Map ? entry.get(conn) : null
  const state = () => {
    const alive = getStore() === store && store.sessionsById.get(id) === row
    const subscription_current = alive && store.subscriptions.get(id) === entry && (!(entry instanceof Map)
      ? entry === token
      : Boolean(view && entry.get(conn) === view && view.subscription_id === token &&
          view.profile === profile && view.session_id === `rt:${id}`))
    const generation_current = alive && store.getGeneration(id) === generation
    return { subscription_current, generation_current }
  }
  const initial = state()
  return initial.subscription_current && initial.generation_current ? state : null
}

export class Traffic {
  constructor(getStore) {
    this.getStore = getStore
    this.sockets = new Set()
    this.clients = new Set()
    this.pending = 0
    // Unmetered fixture diagnostics inspect exact pagination requests. Every
    // benchmark interval starts with reset() and retains only route names.
    this.reset({ diagnostic: true })
  }
  // A fresh marker immediately before the click excludes expansion and hover
  // prefetch. There is one app per gateway. Don't guess between connections.
  armOpen() {
    this.open = this.clients.size === 1 ? { conn: this.clients.values().next().value } : null
  }
  openReceipt() {
    if (!this.open?.phase) return null
    const { conn, receipt, state } = this.open
    const connected = this.clients.has(conn) && !conn.closed && !conn.socket.destroyed && !conn.socket.readableEnded
    const { subscription_current, generation_current } = state()
    if (!subscription_current || !generation_current) {
      this.open = null
      // Preserve the disconnect diagnostic even when closing pruned the view.
      if (connected) return null
    }
    return { ...receipt, owner_connected: connected, subscription_current, generation_current }
  }
  reset({ diagnostic = false, open } = {}) {
    // Only an accepted open *before* the interval can cross this reset. Quiet
    // can continue that same attachment once, without a second selection.
    const previous = this.open?.phase
    const current = this.open?.state?.()
    if (current?.subscription_current && current.generation_current &&
        ((open === 'start' && !previous) || (open === 'continue' && previous === 'start'))) {
      this.open.phase = open
    } else this.open = null
    this.diagnostic = diagnostic
    this.t0 = Date.now()
    this.closedIn = 0
    this.closedOut = 0
    this.http = {}
    this.wsIn = {}
    this.wsOut = {}
    this.log = []
    this.firstHello = null
    this.turn = null
    this.submit = null
    this.owner = null
    this.sender = null
    this.ackRecipient = null
    this.expected = null
    this.history = null
    this.rpcErrors = 0
    this.statuses = {}
    this.aborted = 0
    this.recovered = 0
    this.probes = new Map()
    for (const s of this.sockets) {
      s._baseIn = s.bytesRead
      s._baseOut = s.bytesWritten
    }
  }
  attach(server) {
    server.on('connection', (s) => {
      s._baseIn = 0
      s._baseOut = 0
      this.sockets.add(s)
      trafficBySocket.set(s, this)
      s.on('close', () => {
        this.sockets.delete(s)
        this.closedIn += s.bytesRead - s._baseIn
        this.closedOut += s.bytesWritten - s._baseOut
      })
    })
  }
  request(req, res, store) {
    const s = req.socket
    const before = s.bytesWritten
    const at = Date.now()
    this.pending++
    res.on('close', () => {
      this.pending--
      const status = res.statusCode
      this.statuses[status] = (this.statuses[status] || 0) + 1
      if (!res.writableFinished) this.aborted++
      else if (req.method === 'GET') this.checkFallback(req.url, res, store)
      const path = (req.url || '/').split('?')[0]
        .replace(/^\/api\/sessions\/(?!(?:search|stats|empty|owner-backfill)(?:\/|$))[^/]+/, '/api/sessions/:id')
        .replace(/^\/api\/profiles\/[^/]+\/soul$/, '/api/profiles/:id/soul')
        .replace(/\/(chat|bench|rt)[^/]*/g, '/:id')
      const key = `${req.method} ${path}`
      const e = (this.http[key] ??= { n: 0, wire: 0, body: 0, n304: 0 })
      const wire = s.bytesWritten - before
      e.n += 1
      e.wire += wire
      e.body += res._plainBytes || 0
      if (res.statusCode === 304) e.n304 += 1
      if (this.log.length < 5000) {
        const route = this.diagnostic && !this.turn ? req.url : path
        this.log.push([at - this.t0, res.statusCode, req.method, route, wire])
      }
    })
  }
  // A turn has one history owner. A loaded rail survives an unavailable timeline;
  // an unsuccessful jump never does. Do not infer route absence from status alone.
  checkFallback(url, res, store) {
    const { statusCode: status, _benchMessages: page } = res
    const miss = res._benchUnavailable && (status === 404 || status === 405)
    if (!miss && !page && !this.probes.has('sidebar')) return
    const { pathname, searchParams } = new URL(url, 'http://127.0.0.1')
    if (miss && pathname === '/api/profiles/sessions/sidebar') this.probe('sidebar')
    if ((status === 200 || status === 304) && pathname === '/api/profiles/sessions') this.recover('sidebar')

    const route = /^\/api\/sessions\/([^/]+)\/(timeline|messages)$/.exec(pathname)
    if (!route || !this.history) return
    const profile = store.resolveProfile(searchParams.get('profile')?.toLowerCase())
    if (profile !== this.history.profile) return
    // A route which didn't exist never passed through the path decoder.
    try {
      if (decodeURIComponent(route[1]) !== this.history.id) return
    } catch { return }
    if (miss) {
      this.probe(route[2])
      if (this.history.loaded) this.recover('timeline')
    } else if (route[2] === 'messages' && (status === 200 || status === 304) && page?.profile === profile) {
      this.acceptHistory(page)
    }
  }
  probe(key) {
    this.probes.set(key, (this.probes.get(key) || 0) + 1)
  }
  recover(key) {
    this.recovered += this.probes.get(key) || 0
    this.probes.delete(key)
  }
  acceptHistory(result) {
    const h = this.history
    if (!h?.answer || (result.stored_session_id ?? result.session_id) !== h.id ||
        result.messages_omitted || !Array.isArray(result.messages)) return false
    // Not a freshness read, a stale page, or an empty success.
    const prompt = result.messages.at(-2), answer = result.messages.at(-1)
    if (prompt?.role !== 'user' || prompt.content !== h.prompt || answer?.role !== 'assistant' ||
        answer.content !== h.answer || (answer.row_id ?? answer.id) !== h.replyId) return false
    h.loaded = true
    this.recover('timeline')
    return true
  }
  // Called only after writing a result, never for an error or notification.
  reply(conn, frame, result, profile) {
    const open = this.open
    if (open && open.conn === conn && open.method === frame.method && frame.id != null) {
      const stored = result?.stored_session_id
      const requested = frame.params?.session_id
      if (typeof stored === 'string' && stored && result.info?.stored_session_id === stored &&
          result.session_id === `rt:${stored}` && typeof requested === 'string' &&
          [stored, result.session_id].includes(requested.trim()) &&
          typeof result.subscription_id === 'string' && result.subscription_id) {
        open.state = watchOpen(this.getStore, conn, stored, result.subscription_id, profile, result.execution_generation)
        open.receipt = {
          method: frame.method,
          primary_owner: profile === 'default' && result.info.profile_name === profile,
          fixture_chat: stored === 'bench-long' ? 'long' : stored === 'bench-1' ? 'first' : 'other',
        }
      }
    }
    if (frame.method === 'prompt.submit' && frame.id != null && result?.status === 'started' &&
        conn === this.sender && conn === this.ackRecipient && frame.params?.session_id === result.session_id) {
      this.submit = { conn, profile, admission: result.admission_id, session: result.session_id }
    }
    if (conn === this.owner && ['session.resume', 'session.activate', 'session.history'].includes(frame.method) &&
        this.history && profile === this.history.profile &&
        (frame.method === 'session.history' || result?.info?.profile_name === profile) && this.acceptHistory(result)) {
      this.recover('messages')
    }
  }
  // Each synchronous emission must write its own event once to the submitter.
  // Checking here catches drops, reordering and delivery to only another listener.
  observe(turn, name, send, payload) {
    this.expected = { turn, name, payload, writes: 0 }
    send()
    const ok = this.expected.writes === 1
    this.expected = null
    if (!ok) this.turn.owner_ordered = false
    return ok
  }
  frame(dir, name, plain, wire, conn, params) {
    if (dir === 'out' && name === 'gateway.ready') {
      this.clients.add(conn)
      conn.socket.once('close', () => this.clients.delete(conn))
      this.open = null
    }
    // An error or notification has no successful reply hook. Count attempts,
    // not just successes: a second attach cannot repair an ambiguous click.
    if (dir === 'in' && this.open) {
      if (name === 'session.resume' || name === 'session.activate') {
        if (this.open.method || this.open.conn !== conn) this.open = null
        else this.open.method = name
      } else if (name === 'session.create' || (this.open.method && name === 'session.detach')) {
        this.open = null
      }
    }
    if (dir === 'in' && name === 'prompt.submit') this.sender = conn
    if (dir === 'out' && name === 'reply prompt.submit') this.ackRecipient = conn
    if (dir === 'out' && this.expected && conn === this.owner) {
      const e = this.expected
      if (name !== e.name || (params && !matchesEvent(e, params, this.history))) this.turn.owner_ordered = false
      else e.writes++
    }
    if (name === 'client.hello' && dir === 'in') this.firstHello ??= Date.now() - this.t0
    const e = ((dir === 'in' ? this.wsIn : this.wsOut)[name] ??= { n: 0, plain: 0, wire: 0 })
    e.n += 1
    e.plain += plain
    e.wire += wire
  }
  snapshot() {
    let down = this.closedOut
    let up = this.closedIn
    for (const s of this.sockets) {
      down += s.bytesWritten - s._baseOut
      up += s.bytesRead - s._baseIn
    }
    const sum = (o, k) => Object.values(o).reduce((a, e) => a + e[k], 0)
    return {
      ms: Date.now() - this.t0,
      down,
      up,
      first_hello: this.firstHello,
      ...(this.open?.phase ? { open: this.openReceipt() } : {}),
      turn: this.turn && {
        ...this.turn,
        owner_connected: !this.owner.closed && !this.owner.socket.destroyed && !this.owner.socket.readableEnded,
      },
      rpc_errors: this.rpcErrors,
      logged_statuses: this.statuses,
      http_aborted: this.aborted,
      http_recovered: this.recovered,
      http_pending: this.pending,
      http_requests: sum(this.http, 'n'),
      http_304: sum(this.http, 'n304'),
      http_wire: sum(this.http, 'wire'),
      http_body: sum(this.http, 'body'),
      ws_calls: sum(this.wsIn, 'n'),
      ws_frames_out: sum(this.wsOut, 'n'),
      ws_plain_out: sum(this.wsOut, 'plain'),
      ws_wire_out: sum(this.wsOut, 'wire'),
      http: this.http,
      ws_in: this.wsIn,
      ws_out: this.wsOut,
      log: this.log,
    }
  }
}

const PARAS = [
  'The scheduler keeps one queue per workspace, so a slow job in one project never holds up the others. ',
  'Each entry carries the time it was added, the number of tries so far and the identifier of the chat that asked for it. ',
  'When the worker restarts it reads the journal from the last checkpoint and replays only what was not confirmed. ',
]
const BLOCK = [
  '\n\n### Step {n}\n\n',
  ...PARAS,
  '\n\n- first check the **queue length** with `queue.len()`\n- then compare it with the *limit*\n- finally write the result to `/srv/workspaces/outputs/report-{n}.md`\n\n',
  '```rust\nfn drain_{n}(queue: &mut Queue, limit: usize) -> Vec<Job> {\n    let take = queue.len().min(limit);\n    // Oldest first, so a retry keeps its place.\n    queue.drain(..take).filter(|job| job.tries < 5).collect()\n}\n```\n\n',
  '| Measure | Before | After |\n| --- | ---: | ---: |\n| Requests | {n}20 | {n}4 |\n| Bytes | 81{n} KB | 9{n} KB |\n| Time | 4{n}0 ms | 6{n} ms |\n\n',
].join('')

/** Deterministic Markdown, cut into pieces of about four characters like model tokens. */
export function tokens(count) {
  const out = []
  for (let n = 1; out.length < count; n += 1) {
    out.push(...(BLOCK.replaceAll('{n}', String(n)).match(/[\s\S]{1,4}/g) || []))
  }
  return out.slice(0, count)
}

/** Starts the load a bench prompt asks for. Returns false for any other prompt. */
export function benchTurn(text, turn, api) {
  const m = /^bench (stream|subagents) (\d+) (\d+)/.exec(text.trim())
  if (!m) return false
  const [a, b] = [Number(m[2]), Number(m[3])]
  const every = (ms, fn) => {
    const t = setInterval(() => (turn.cancelled ? clearInterval(t) : fn(t)), ms)
    turn.timers.push(t)
  }
  // A change is broadcast to all sockets. Neither two frames nor the next change
  // after completion identifies *this* turn's tail. Count its synchronous writes;
  // a reset detaches this receipt even if the callback is still pending.
  const traffic = trafficBySocket.get(turn.conn?.socket)
  const ack = traffic?.submit
  const receipt = {
    script: text.trim() === m[0] ? m[0] : null,
    submit_ack: !!ack && ack.conn === turn.conn && ack.admission === turn.admissionId &&
      ack.session === turn.sessionId && ack.profile === api.profile,
    // Only the generated primary agent's short chats are turn targets. Use the
    // stored owner, not the socket binding, runtime alias or answer text.
    fixture_slot: api.profile === 'default' ? TURN_SLOTS.get(turn.storedId) ?? null : null,
    tail_frames: 0,
    owner_tail: false,
    owner_ordered: true,
  }
  if (traffic) {
    traffic.turn = receipt
    traffic.owner = turn.conn
    traffic.history = { id: turn.storedId, profile: api.profile, prompt: text, replyId: api.replyId }
  }
  const observe = (name, send, payload) => {
    if (traffic?.turn === receipt) return traffic.observe(turn, name, send, payload)
    send() // A reset detached this turn.
    return false
  }
  const event = (name, payload) => observe(name, () => api.event(name, payload), payload)
  const finish = (text, elapsed) => {
    receipt.elapsed_ms = elapsed
    if (traffic?.turn === receipt) traffic.history.answer = text
    // Fixed input for paired streams. Only the control receipt reports actual elapsed time.
    observe('message.complete', () => api.finish(text, m[1] === 'stream' ? a * 1000 : elapsed))
    setTimeout(() => {
      const frames = () => traffic?.wsOut['sessions.changed']?.n ?? 0
      const before = frames()
      receipt.owner_tail = observe('sessions.changed', api.changed)
      receipt.tail_frames = frames() - before
      if (receipt.owner_tail) receipt.tail_ms = Date.now() - traffic.t0
    }, CHANGED_FLOOR_MS)
  }
  event('message.start', { turn_id: turn.turnId })
  let lastChanged = 0
  const changed = () => {
    if (Date.now() - lastChanged < CHANGED_FLOOR_MS) return
    lastChanged = Date.now()
    observe('sessions.changed', api.changed)
  }
  changed()
  const measured = { ...api, event, finish }
  if (m[1] === 'stream') stream(a, b, turn, measured, every)
  else subagents(a, b, measured, every, changed)
  return true
}

function stream(seconds, rate, turn, api, every) {
  const toks = tokens(seconds * rate)
  const t0 = Date.now()
  let i = 0
  let offset = 0
  every(TOKEN_FLUSH_MS, (t) => {
    const due = Math.min(toks.length, Math.floor(((Date.now() - t0) / 1000) * rate))
    for (; i < due; i += 1) {
      api.event('message.delta', { text: toks[i], turn_id: turn.turnId, segment: 0, offset })
      offset += toks[i].length
      turn.partialText += toks[i]
      // One usage sample per nominal second, including the last, even on a delayed flush.
      if ((i + 1) % rate === 0) api.event('session.usage', { usage: api.usage(1200 + i + 1, i + 1) })
    }
    if (i >= toks.length) {
      clearInterval(t)
      api.finish(turn.partialText, Date.now() - t0)
    }
  })
}

function subagents(count, seconds, api, every, changed) {
  const TOOLS = ['read_file', 'terminal', 'search_files', 'patch']
  const kids = Array.from({ length: count }, (_, k) => ({
    goal: `Check part ${k + 1} of the synthetic report and list what differs`,
    task_count: count,
    task_index: k,
    subagent_id: `sub-${k + 1}`,
    child_session_id: `bench-child-${k + 1}`,
    delegation_id: 'deleg-bench',
    depth: 1,
    model: 'mock-reasoning-pro',
  }))
  const args = { tasks: kids.map((k) => ({ goal: k.goal })) }
  api.event('tool.start', { tool_id: 'call_bench_delegate', name: 'delegate_task', context: `${count} tasks`, args })
  for (const k of kids) api.event('subagent.spawn_requested', k)
  for (const k of kids) api.event('subagent.start', { ...k, status: 'running', tool_count: 0 })
  api.roster(count, kids)
  changed()
  const t0 = Date.now()
  let step = 0
  // Every child calls a tool about every two seconds and thinks in between.
  every(Math.max(10, Math.floor(1000 / count)), (t) => {
    const k = kids[step % count]
    const n = Math.floor(step / count)
    step += 1
    if (n % 2 === 0) {
      api.event('subagent.tool', {
        ...k,
        status: 'running',
        tool_name: TOOLS[n % 4],
        tool_count: n / 2 + 1,
        tool_preview: `/srv/workspaces/alpha-core/src/part_${n}.rs`,
        input_tokens: 900 * n,
        output_tokens: 40 * n,
      })
    } else {
      api.event('subagent.thinking', { ...k, status: 'running', text: `Comparing section ${n} with the previous run.` })
    }
    changed()
    if (Date.now() - t0 < seconds * 1000) return
    clearInterval(t)
    for (const c of kids) {
      api.event('subagent.complete', { ...c, status: 'completed', summary: 'No differences found.', duration_seconds: seconds })
    }
    api.roster(0, [])
    api.event('tool.complete', { tool_id: 'call_bench_delegate', name: 'delegate_task', args, duration_s: seconds, summary: `${count} done` })
    api.finish('All parts were checked. No differences found.', Date.now() - t0)
  })
}

/** Loopback-only control port, so that reading the counters never counts as traffic. */
export function startControl(traffic, actions) {
  const server = http.createServer((req, res) => {
    const [path, query] = (req.url || '/').split('?')
    let body = { ok: true }
    if (path === '/traffic') body = traffic.snapshot()
    else if (path === '/arm-open') traffic.armOpen()
    else if (path === '/reset') {
      const open = new URLSearchParams(query).get('open')
      traffic.reset({ open })
      if (open) body.open = traffic.openReceipt()
    } else if (actions[path.slice(1)]) body = actions[path.slice(1)](new URLSearchParams(query)) ?? body
    else res.statusCode = 404
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify(body))
  })
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok(server.address().port)))
}
