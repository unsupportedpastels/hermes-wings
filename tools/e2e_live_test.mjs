#!/usr/bin/env node
/**
 * End-to-end live-protocol verification test for `tools/mock_gateway.mjs`.
 *
 * Pure Node.js stdlib (zero external npm deps; Node >= 22).
 * Spawns `tools/mock_gateway.mjs --port 0 --serve-webapp <dir>` as a child
 * process, verifies auth enforcement, single-use WS ticket handoff & replay
 * rejection, WebSocket JSON-RPC methods (including streaming turns and
 * cancellation), and REST mutation endpoints, then terminates the gateway by
 * exact PID in `finally`.
 *
 * Usage:
 *   node tools/e2e_live_test.mjs [--webapp <path/to/dist-webapp>]
 */

import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const MOCK_GATEWAY = path.join(__dirname, 'mock_gateway.mjs')
const WS_MAGIC_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
const GATEWAY_WS_PROTOCOL = 'hermes-gateway-v1'
const GATEWAY_WS_TICKET_PREFIX = 'hermes-gateway-ticket.'

function parseArgs(argv) {
  let webappDir = process.env.WINGS_WEBAPP_DIR || ''
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--webapp' && i + 1 < argv.length) {
      webappDir = path.resolve(argv[++i])
    } else if (arg === '--help' || arg === '-h') {
      console.log('Usage: node tools/e2e_live_test.mjs [--webapp <path/to/dist-webapp>]')
      process.exit(0)
    } else {
      throw new Error(`Unknown argument: ${arg}`)
    }
  }
  return { webappDir }
}

function encodeClientFrame(opcode, payloadBuf) {
  const mask = crypto.randomBytes(4)
  const len = payloadBuf.length
  let header
  if (len < 126) {
    header = Buffer.alloc(2)
    header[0] = 0x80 | opcode
    header[1] = 0x80 | len
  } else if (len < 65536) {
    header = Buffer.alloc(4)
    header[0] = 0x80 | opcode
    header[1] = 0x80 | 126
    header.writeUInt16BE(len, 2)
  } else {
    header = Buffer.alloc(10)
    header[0] = 0x80 | opcode
    header[1] = 0x80 | 127
    header.writeBigUInt64BE(BigInt(len), 2)
  }
  const masked = Buffer.allocUnsafe(len)
  for (let i = 0; i < len; i += 1) {
    masked[i] = payloadBuf[i] ^ mask[i & 3]
  }
  return Buffer.concat([header, mask, masked])
}

class SimpleWsClient {
  constructor(socket, head) {
    this.socket = socket
    this.buffer = head && head.length > 0 ? Buffer.from(head) : Buffer.alloc(0)
    this.closed = false
    this.nextId = 1
    this.pending = new Map()
    this.events = []
    this.eventWaiters = []
    this.fragments = []
    this.fragmentOpcode = 0

    socket.on('data', (chunk) => this._onData(chunk))
    socket.on('error', () => this._failAll('WebSocket error'))
    socket.on('close', () => this._failAll('WebSocket closed'))
    if (this.buffer.length > 0) {
      queueMicrotask(() => this._drain())
    }
  }

  _failAll(reason) {
    if (this.closed) return
    this.closed = true
    for (const { reject, timer } of this.pending.values()) {
      clearTimeout(timer)
      reject(new Error(reason))
    }
    this.pending.clear()
    for (const waiter of this.eventWaiters) {
      clearTimeout(waiter.timer)
      waiter.reject(new Error(reason))
    }
    this.eventWaiters.length = 0
  }

  _onData(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk])
    this._drain()
  }

  _drain() {
    while (this.buffer.length >= 2 && !this.closed) {
      const b0 = this.buffer[0]
      const b1 = this.buffer[1]
      const fin = (b0 & 0x80) !== 0
      const opcode = b0 & 0x0f
      const masked = (b1 & 0x80) !== 0
      let payloadLen = b1 & 0x7f
      let offset = 2
      if (payloadLen === 126) {
        if (this.buffer.length < 4) return
        payloadLen = this.buffer.readUInt16BE(2)
        offset = 4
      } else if (payloadLen === 127) {
        if (this.buffer.length < 10) return
        payloadLen = Number(this.buffer.readBigUInt64BE(2))
        offset = 10
      }
      const maskLen = masked ? 4 : 0
      if (this.buffer.length < offset + maskLen + payloadLen) return
      let maskKey = null
      if (masked) {
        maskKey = this.buffer.subarray(offset, offset + 4)
        offset += 4
      }
      const payload = Buffer.from(this.buffer.subarray(offset, offset + payloadLen))
      this.buffer = this.buffer.subarray(offset + payloadLen)
      if (masked) {
        for (let i = 0; i < payload.length; i += 1) payload[i] ^= maskKey[i & 3]
      }
      if (opcode === 0x8) {
        this.close()
        return
      }
      if (opcode === 0x9) {
        if (!this.closed && !this.socket.destroyed) {
          this.socket.write(encodeClientFrame(0xa, payload))
        }
        continue
      }
      if (opcode === 0xa) continue
      if (opcode === 0x0) {
        this.fragments.push(payload)
        if (fin) {
          const full = Buffer.concat(this.fragments)
          const op = this.fragmentOpcode
          this.fragments = []
          this.fragmentOpcode = 0
          if (op === 0x1) this._onText(full.toString('utf8'))
        }
        continue
      }
      if (opcode === 0x1) {
        if (fin) {
          this._onText(payload.toString('utf8'))
        } else {
          this.fragmentOpcode = 0x1
          this.fragments = [payload]
        }
      }
    }
  }

  _onText(raw) {
    const msg = JSON.parse(raw)
    if (Object.prototype.hasOwnProperty.call(msg, 'id') && this.pending.has(msg.id)) {
      const entry = this.pending.get(msg.id)
      this.pending.delete(msg.id)
      clearTimeout(entry.timer)
      if (msg.error) {
        const err = new Error(`RPC error ${msg.error.code}: ${msg.error.message}`)
        err.rpcError = msg.error
        entry.reject(err)
      } else {
        entry.resolve(msg.result)
      }
      return
    }
    this.events.push(msg)
    for (let i = 0; i < this.eventWaiters.length; i += 1) {
      const waiter = this.eventWaiters[i]
      if (waiter.predicate(msg)) {
        this.eventWaiters.splice(i, 1)
        const idx = this.events.indexOf(msg)
        if (idx !== -1) this.events.splice(idx, 1)
        clearTimeout(waiter.timer)
        waiter.resolve(msg)
        return
      }
    }
  }

  call(method, params = {}, timeoutMs = 5000) {
    const id = this.nextId++
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        reject(new Error(`RPC timeout: ${method}`))
      }, timeoutMs)
      timer.unref()
      this.pending.set(id, { resolve, reject, timer })
      const payload = Buffer.from(JSON.stringify({ jsonrpc: '2.0', id, method, params }), 'utf8')
      this.socket.write(encodeClientFrame(0x1, payload))
    })
  }

  nextEvent(predicate, timeoutMs = 5000, label = 'event') {
    const existingIdx = this.events.findIndex(predicate)
    if (existingIdx !== -1) {
      return Promise.resolve(this.events.splice(existingIdx, 1)[0])
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.eventWaiters.indexOf(waiter)
        if (idx !== -1) this.eventWaiters.splice(idx, 1)
        reject(new Error(`Timed out waiting for ${label}`))
      }, timeoutMs)
      timer.unref()
      const waiter = { predicate, resolve, reject, timer }
      this.eventWaiters.push(waiter)
    })
  }

  close() {
    if (this.closed) return
    this._failAll('closed by client')
    try {
      this.socket.write(encodeClientFrame(0x8, Buffer.from([0x03, 0xe8])))
      this.socket.end()
    } catch {
      this.socket.destroy()
    }
  }
}

function dialWs(baseUrl, wsPath, headers = {}, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    const u = new URL(wsPath, baseUrl)
    const key = crypto.randomBytes(16).toString('base64')
    const expectedAccept = crypto.createHash('sha1').update(key + WS_MAGIC_GUID).digest('base64')
    const req = http.request({
      hostname: u.hostname,
      port: u.port,
      path: `${u.pathname}${u.search}`,
      method: 'GET',
      headers: {
        Connection: 'Upgrade',
        Upgrade: 'websocket',
        'Sec-WebSocket-Version': '13',
        'Sec-WebSocket-Key': key,
        ...headers,
      },
    })
    const timer = setTimeout(() => {
      req.destroy(new Error(`WS dial timeout: ${wsPath}`))
    }, timeoutMs)
    timer.unref()
    req.once('upgrade', (res, socket, head) => {
      clearTimeout(timer)
      if (res.headers['sec-websocket-accept'] !== expectedAccept) {
        socket.destroy()
        reject(new Error('Invalid Sec-WebSocket-Accept'))
        return
      }
      resolve({ status: 101, headers: res.headers, client: new SimpleWsClient(socket, head) })
    })
    req.once('response', (res) => {
      clearTimeout(timer)
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => {
        resolve({ status: res.statusCode || 0, headers: res.headers, body: Buffer.concat(chunks).toString('utf8') })
      })
    })
    req.once('error', (err) => {
      clearTimeout(timer)
      reject(err)
    })
    req.end()
  })
}

async function httpReq(baseUrl, method, reqPath, { token, headerMode = 'bearer', body, headers: extraHeaders } = {}) {
  const headers = { ...(extraHeaders || {}) }
  if (token) {
    if (headerMode === 'session') headers['X-Hermes-Session-Token'] = token
    else headers.Authorization = `Bearer ${token}`
  }
  let payload
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json'
    payload = JSON.stringify(body)
  }
  const res = await fetch(new URL(reqPath, baseUrl), { method, headers, body: payload })
  const text = await res.text()
  let json = null
  try {
    json = text ? JSON.parse(text) : null
  } catch {
    json = null
  }
  return { status: res.status, headers: res.headers, text, json }
}

async function spawnGateway(webappDir, onSpawn) {
  const child = spawn(process.execPath, [MOCK_GATEWAY, '--port', '0', '--serve-webapp', webappDir], {
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  if (typeof onSpawn === 'function') onSpawn(child)
  const stderrLines = []
  child.stderr.on('data', (chunk) => stderrLines.push(chunk.toString('utf8')))

  let ready
  try {
    ready = await new Promise((resolve, reject) => {
      let settled = false
      const rl = readline.createInterface({ input: child.stdout })
      const finish = (err, val) => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        rl.close()
        child.removeListener('exit', onExit)
        child.removeListener('error', onError)
        if (err) reject(err)
        else resolve(val)
      }
      const onExit = (code, signal) => {
        finish(new Error(`mock_gateway exited early (code=${code}, signal=${signal}). stderr=${stderrLines.join('')}`))
      }
      const onError = (err) => {
        finish(new Error(`mock_gateway failed to start: ${err.message}`))
      }
      const timer = setTimeout(() => {
        finish(new Error(`Timed out waiting for mock_gateway readiness. stderr=${stderrLines.join('')}`))
      }, 10000)
      timer.unref()
      rl.once('line', (line) => {
        try {
          finish(null, JSON.parse(line))
        } catch (err) {
          finish(new Error(`Invalid ready JSON: ${line} (${err.message})`))
        }
      })
      child.once('exit', onExit)
      child.once('error', onError)
    })
  } catch (err) {
    await stopProcess(child)
    throw err
  }
  return { child, ready }
}

async function stopProcess(child) {
  if (!child || !child.pid || child.exitCode !== null || child.signalCode !== null) return
  const pid = child.pid
  const exited = new Promise((resolve) => child.once('exit', resolve))
  try {
    process.kill(pid, 'SIGTERM')
  } catch {
    return
  }
  const killTimer = setTimeout(() => {
    try {
      process.kill(pid, 'SIGKILL')
    } catch {
      // already exited
    }
  }, 2000)
  killTimer.unref()
  await exited
  clearTimeout(killTimer)
}

async function main() {
  const { webappDir: cliWebapp } = parseArgs(process.argv.slice(2))
  let tempWebappDir = ''
  const webappDir = cliWebapp || (() => {
    tempWebappDir = fs.mkdtempSync(path.join(os.tmpdir(), 'wings-e2e-webapp-'))
    fs.writeFileSync(
      path.join(tempWebappDir, 'index.html'),
      '<!doctype html><html><head><title>Wings E2E</title></head><body>ok</body></html>\n',
      'utf8'
    )
    return tempWebappDir
  })()

  let child = null
  const openSockets = []
  let passed = 0
  let failed = 0
  let cleanupPromise = null

  const cleanup = () => {
    if (!cleanupPromise) {
      cleanupPromise = (async () => {
        while (openSockets.length > 0) {
          openSockets.pop().close()
        }
        const proc = child
        child = null
        await stopProcess(proc)
        if (tempWebappDir) {
          const dir = tempWebappDir
          tempWebappDir = ''
          fs.rmSync(dir, { recursive: true, force: true })
        }
      })()
    }
    return cleanupPromise
  }

  const onSignal = (sig) => {
    console.error(`[e2e_live_test] received ${sig}, shutting down`)
    cleanup().finally(() => process.exit(sig === 'SIGTERM' ? 143 : 130))
  }
  process.once('SIGINT', onSignal)
  process.once('SIGTERM', onSignal)

  async function check(name, fn) {
    try {
      await fn()
      passed += 1
      console.log(`PASS ${name}`)
    } catch (err) {
      failed += 1
      console.error(`FAIL ${name}: ${err?.message || err}`)
    }
  }

  try {
    const spawned = await spawnGateway(webappDir, (c) => {
      child = c
    })
    child = spawned.child
    const { url: baseUrl, token, launch_url: launchUrl } = spawned.ready
    assert.ok(baseUrl && token, 'ready payload missing url/token')

    await check('health.version_aligned', async () => {
      const r = await httpReq(baseUrl, 'GET', '/api/health')
      assert.equal(r.status, 200)
      assert.equal(r.json.ok, true)
      assert.equal(r.json.version, '0.20.0')
      assert.equal(r.json.displayVersion, '0.20.0')
    })

    await check('webapp.no_token_leak', async () => {
      assert.ok(typeof launchUrl === 'string' && launchUrl.includes('/webapp/launch#ticket='))
      const index = await httpReq(baseUrl, 'GET', '/')
      assert.equal(index.status, 200)
      assert.ok(index.text.includes('__HERMES_UI_SURFACE__="webapp"'))
      assert.equal(index.text.includes(token), false, 'index.html leaked session token')
      const launch = await httpReq(baseUrl, 'GET', '/webapp/launch')
      assert.equal(launch.status, 200)
      assert.equal(launch.text.includes(token), false, 'launch page leaked session token')
    })

    await check('auth.reject_unauth_and_wrong_token', async () => {
      const protectedCalls = [
        ['POST', '/api/auth/ws-ticket'],
        ['GET', '/api/cron/jobs'],
        ['GET', '/api/cron/jobs/daily-health-check'],
        ['POST', '/api/cron/jobs/daily-health-check/pause'],
        ['POST', '/api/cron/jobs/daily-health-check/resume'],
        ['PUT', '/api/cron/jobs/daily-health-check', { updates: { prompt: 'x' } }],
        ['GET', '/api/sessions/chat-one-item/mutation-snapshot'],
        ['PATCH', '/api/sessions/chat-one-item', { pinned: true }],
        ['GET', '/api/git/github-pr?owner=acme&repo=widget-app&number=252'],
        ['GET', '/api/linear/issue?workspace=acme&identifier=ENG-418'],
      ]
      for (const [method, p, body] of protectedCalls) {
        const missing = await httpReq(baseUrl, method, p, { body })
        assert.equal(missing.status, 401, `${method} ${p} missing auth expected 401, got ${missing.status}`)
        const wrong = await httpReq(baseUrl, method, p, { token: 'wrong-token-value', body })
        assert.equal(wrong.status, 401, `${method} ${p} wrong auth expected 401, got ${wrong.status}`)
      }
      const wsNoAuth = await dialWs(baseUrl, '/api/ws')
      assert.equal(wsNoAuth.status, 401)
      const wsBadOrigin = await dialWs(baseUrl, '/api/ws', {
        Authorization: `Bearer ${token}`,
        Origin: 'https://evil.example.test',
      })
      assert.equal(wsBadOrigin.status, 403)
    })

    let ws = null
    await check('ws.ticket_subprotocol_and_replay_rejection', async () => {
      const minted = await httpReq(baseUrl, 'POST', '/api/auth/ws-ticket', { token, headerMode: 'bearer' })
      assert.equal(minted.status, 200)
      assert.equal(typeof minted.json.ticket, 'string')
      assert.ok(minted.json.ticket.length > 0 && minted.json.ticket.length <= 256)
      assert.match(minted.json.ticket, /^[A-Za-z0-9._-]+$/)
      assert.equal(minted.json.ttl_seconds, 30)
      assert.equal(minted.headers.get('cache-control'), 'no-store')

      const t1 = minted.json.ticket
      const up = await dialWs(baseUrl, '/api/ws', {
        'Sec-WebSocket-Protocol': `${GATEWAY_WS_PROTOCOL}, ${GATEWAY_WS_TICKET_PREFIX}${t1}`,
      })
      assert.equal(up.status, 101)
      assert.equal(up.headers['sec-websocket-protocol'], GATEWAY_WS_PROTOCOL)
      ws = up.client
      openSockets.push(ws)

      const readyEvt = await ws.nextEvent(
        (m) => m.method === 'event' && m.params?.type === 'gateway.ready',
        5000,
        'gateway.ready'
      )
      assert.equal(readyEvt.params.payload.session_authority, true)

      const replayProto = await dialWs(baseUrl, '/api/ws', {
        'Sec-WebSocket-Protocol': `${GATEWAY_WS_PROTOCOL}, ${GATEWAY_WS_TICKET_PREFIX}${t1}`,
      })
      assert.equal(replayProto.status, 401)
      const replayQuery = await dialWs(baseUrl, `/api/ws?ticket=${encodeURIComponent(t1)}`)
      assert.equal(replayQuery.status, 401)
    })

    await check('ws.ticket_query_and_replay_rejection', async () => {
      const minted = await httpReq(baseUrl, 'POST', '/api/auth/ws-ticket', { token, headerMode: 'session' })
      assert.equal(minted.status, 200)
      const t2 = minted.json.ticket
      const up = await dialWs(baseUrl, `/api/ws?ticket=${encodeURIComponent(t2)}`)
      assert.equal(up.status, 101)
      openSockets.push(up.client)
      await up.client.nextEvent(
        (m) => m.method === 'event' && m.params?.type === 'gateway.ready',
        5000,
        'gateway.ready (query ticket)'
      )
      up.client.close()

      const replay = await dialWs(baseUrl, `/api/ws?ticket=${encodeURIComponent(t2)}`)
      assert.equal(replay.status, 401)
    })

    await check('rpc.session_list_138', async () => {
      const res = await ws.call('session.list', {})
      assert.equal(res.sessions.length, 138)
      assert.equal(res.scope, 'stored')
      assert.equal(res.next_cursor, null)
      assert.ok(res.sessions[0].session_id === res.sessions[0].id)

      const live = await ws.call('session.list', { scope: 'live' })
      assert.equal(live.scope, 'live')
      assert.ok(live.sessions.some((s) => s.session_id === 'chat-branch-child-working'))

      for (const bad of [{ include_archived: true }, { search: 'x' }, { offset: 0 }, ['bad']]) {
        await assert.rejects(
          () => ws.call('session.list', bad),
          (err) =>
            err?.rpcError?.code === 4001 &&
            err?.rpcError?.message === 'invalid_params' &&
            err?.rpcError?.data?.reason === 'invalid_params',
          `session.list must reject ${JSON.stringify(bad)}`
        )
      }
    })

    await check('rpc.projects_tree_and_sessions', async () => {
      const tree = await ws.call('projects.tree', {})
      assert.equal(tree.projects.length, 5)
      const first = tree.projects[0]
      const ps = await ws.call('projects.project_sessions', { project_id: first.id, limit: 50 })
      assert.equal(ps.project.id, first.id)
      assert.equal(ps.project.sessionCount, first.sessionCount)
    })

    await check('rpc.models_profiles_and_config', async () => {
      const models = await ws.call('models.list', {})
      assert.ok(models.model && Array.isArray(models.providers) && models.providers.length >= 1)
      const roster = await ws.call('agents.roster', { include_sessions: true })
      assert.equal(roster.profiles.length, 3)
      assert.ok(Object.prototype.hasOwnProperty.call(roster.profiles[0], 'canonical_session'))
      assert.ok(Object.prototype.hasOwnProperty.call(roster.profiles[0], 'worker_session'))
      assert.ok(Object.prototype.hasOwnProperty.call(roster.profiles[0], 'last_session'))
      const profiles = await ws.call('profiles.list', {})
      assert.equal(profiles.profiles.length, 3)
      const cfgMode = await ws.call('config.get', { key: 'approvals.mode' })
      assert.equal(cfgMode.key, 'approvals.mode')
      assert.equal(cfgMode.value, 'manual')
      const cfgReason = await ws.call('config.get', { key: 'reasoning' })
      assert.equal(cfgReason.value, 'medium')
    })

    await check('rpc.session_resume_contract_and_activate', async () => {
      const snap = await ws.call('session.resume', { session_id: 'chat-rich' })
      assert.equal(snap.stored_session_id, 'chat-rich')
      assert.equal(snap.info.desktop_contract, 8)
      assert.equal(snap.info.desktop_protocol, GATEWAY_WS_PROTOCOL)
      assert.equal(snap.info.version, '0.20.0')
      assert.equal(snap.replay_epoch, 'golden-epoch-1')
      assert.ok(typeof snap.subscription_id === 'string' && snap.subscription_id.length > 0)
      assert.deepEqual(snap.open_requests, [])
      assert.equal(snap.pending_approval?.request_id, 'apr_rich_001')
      assert.ok(Array.isArray(snap.prompts) && snap.prompts.length === 1)
      assert.equal(snap.prompts[0].prompt_id, 'apr_rich_001')
      assert.equal(snap.prompts[0].kind, 'approval')
      assert.equal(snap.prompts[0].execution_generation, 1)
      assert.equal(snap.prompts[0].command, 'cargo test --workspace')
      assert.deepEqual(snap.prompts[0].choices, ['once', 'session', 'always', 'deny'])

      const act = await ws.call('session.activate', { session_id: 'chat-one-item' })
      assert.equal(act.stored_session_id, 'chat-one-item')
      assert.equal(act.info.desktop_contract, 8)
      assert.equal(act.info.desktop_protocol, GATEWAY_WS_PROTOCOL)
    })

    let created = null
    await check('rpc.session_create_and_idempotency', async () => {
      const reqId = 'e2e-create-req-001'
      created = await ws.call('session.create', { request_id: reqId, source: 'gui', title: 'Live E2E Chat' })
      assert.ok(created.session_id.startsWith('rt:chat-live-'))
      assert.equal(created.stored_session_id, created.session_id.slice(3))
      assert.equal(created.info.desktop_contract, 8)
      assert.equal(created.info.desktop_protocol, GATEWAY_WS_PROTOCOL)
      assert.equal(created.info.title, 'Live E2E Chat')

      const dup = await ws.call('session.create', { request_id: reqId, source: 'gui', title: 'Live E2E Chat' })
      assert.equal(dup.stored_session_id, created.stored_session_id)
    })

    await check('rpc.prompt_send_streaming_delta_and_complete', async () => {
      const receipt = await ws.call('prompt.send', {
        session_id: created.session_id,
        text: 'Hello Wings live stream',
        submission_id: 'sub-e2e-001',
      })
      assert.ok(receipt.admission_id)
      assert.equal(receipt.ref.session_id, created.session_id)
      assert.equal(receipt.status, 'started')

      const startEvt = await ws.nextEvent(
        (m) => m.method === 'event' && m.params?.session_id === created.session_id && m.params?.type === 'message.start',
        5000,
        'message.start'
      )
      assert.equal(startEvt.params.admission_id, receipt.admission_id)

      let streamed = ''
      let deltaCount = 0
      let completeEvt = null
      while (!completeEvt) {
        const evt = await ws.nextEvent(
          (m) =>
            m.method === 'event' &&
            m.params?.session_id === created.session_id &&
            (m.params?.type === 'message.delta' || m.params?.type === 'message.complete'),
          5000,
          'message.delta/complete'
        )
        if (evt.params.type === 'message.delta') {
          deltaCount += 1
          streamed += evt.params.payload.text
        } else {
          completeEvt = evt
        }
      }
      assert.ok(deltaCount >= 2, `expected >= 2 delta chunks, got ${deltaCount}`)
      assert.equal(completeEvt.params.payload.status, 'ok')
      assert.equal(streamed, completeEvt.params.payload.text)
      assert.ok(streamed.includes('Hello Wings live stream'))
    })

    await check('rpc.prompt_cancel_and_session_interrupt', async () => {
      const sub1 = await ws.call('prompt.submit', {
        session_id: created.session_id,
        text: 'Cancel this canonical turn',
        submission_id: 'sub-e2e-002',
      })
      const cancelRes = await ws.call('prompt.cancel', {
        session_id: created.session_id,
        admission_id: sub1.admission_id,
      })
      assert.equal(cancelRes.status, 'terminal')
      assert.equal(cancelRes.outcome, 'cancelled')
      assert.equal(cancelRes.ref.session_id, created.session_id)
      const done1 = await ws.nextEvent(
        (m) =>
          m.method === 'event' &&
          m.params?.session_id === created.session_id &&
          m.params?.type === 'message.complete' &&
          m.params?.admission_id === sub1.admission_id,
        5000,
        'cancelled message.complete'
      )
      assert.equal(done1.params.payload.status, 'interrupted')

      const sub2 = await ws.call('chat.send', {
        session_id: created.session_id,
        text: 'Interrupt this alias turn',
      })
      const intRes = await ws.call('session.interrupt', {
        session_id: created.session_id,
        execution_generation: sub2.execution_generation,
      })
      assert.equal(intRes.execution_state, 'idle')
      assert.equal(intRes.ref.session_id, created.session_id)
      const done2 = await ws.nextEvent(
        (m) =>
          m.method === 'event' &&
          m.params?.session_id === created.session_id &&
          m.params?.type === 'message.complete' &&
          m.params?.admission_id === sub2.admission_id,
        5000,
        'interrupted message.complete'
      )
      assert.equal(done2.params.payload.status, 'interrupted')
    })

    await check('rpc.approval_and_clarify_respond', async () => {
      const apr = await ws.call('approval.respond', {
        session_id: 'rt:chat-rich',
        prompt_id: 'apr_rich_001',
        execution_generation: 1,
        choice: 'once',
      })
      assert.deepEqual(apr, { status: 'resolved', prompt_id: 'apr_rich_001' })
      await ws.nextEvent(
        (m) => m.method === 'event' && m.params?.type === 'approval.settled' && m.params?.payload?.prompt_id === 'apr_rich_001',
        5000,
        'approval.settled'
      )
      const aprAgain = await ws.call('approval.respond', {
        session_id: 'rt:chat-rich',
        prompt_id: 'apr_rich_001',
        execution_generation: 1,
        choice: 'once',
      })
      assert.deepEqual(aprAgain, { status: 'already_resolved', prompt_id: 'apr_rich_001' })
      const resumedAfterApr = await ws.call('session.resume', { session_id: 'chat-rich' })
      assert.equal(resumedAfterApr.pending_approval, null)
      assert.deepEqual(resumedAfterApr.open_requests, [])
      assert.equal(resumedAfterApr.prompts, undefined)

      const scen = await httpReq(baseUrl, 'POST', '/__wings__/scenario', {
        token,
        body: { scenario: 'clarify-pending', reset: false },
      })
      assert.equal(scen.status, 200)
      const clr = await ws.call('clarify.respond', {
        session_id: 'rt:chat-rich',
        prompt_id: 'clr_rich_001',
        execution_generation: 1,
        answer: 'Both REST and sidebar caches (Recommended)',
      })
      assert.deepEqual(clr, { status: 'resolved', prompt_id: 'clr_rich_001' })
      await ws.nextEvent(
        (m) => m.method === 'event' && m.params?.type === 'clarify.settled' && m.params?.payload?.prompt_id === 'clr_rich_001',
        5000,
        'clarify.settled'
      )
    })

    await check('rpc.connectors_list', async () => {
      const account = await ws.call('connectors.list', { owner: { type: 'account' } })
      assert.deepEqual(account, { available: true, connectors: [] })

      const session = await ws.call('connectors.list', { owner: { type: 'session', session_id: 'chat-rich' } })
      assert.deepEqual(session, { available: true, connectors: [] })

      const catalog = await ws.call('connectors.catalog', {})
      assert.deepEqual(catalog, { connectors: [] })

      const accounts = await ws.call('connectors.accounts', {})
      assert.deepEqual(accounts, { accounts: [] })

      const mcpList = await ws.call('mcp.servers.list', {})
      assert.deepEqual(mcpList, { servers: [] })
    })

    await check('rpc.profiles_configure_and_ping', async () => {
      const pong = await ws.call('gateway.ping', {})
      assert.deepEqual(pong, { ok: true })

      await assert.rejects(
        () => ws.call('profiles.configure', { name: '' }),
        (err) => err?.rpcError?.code === 4063 && err?.rpcError?.message === 'name required'
      )
      await assert.rejects(
        () => ws.call('profiles.configure', { name: 'no-such-profile' }),
        (err) => err?.rpcError?.code === 4064 && err?.rpcError?.message === "profile 'no-such-profile' not found"
      )

      const noop = await ws.call('profiles.configure', { name: 'primary-agent' })
      assert.deepEqual(noop, { ok: true, applied: {} })

      const beforeList = await ws.call('profiles.list', { include_sessions: false })
      const beforeRow = beforeList.profiles.find((p) => p.name === 'primary-agent')
      assert.ok(beforeRow)
      assert.deepEqual(beforeRow.ui_meta_revisions, {})
      const origModel = beforeRow.model
      const origProvider = beforeRow.provider

      const setMeta = await ws.call('profiles.configure', {
        name: 'primary-agent',
        ui_meta: { 'hermes-bots': { color: 'cyan', title: 'Hermes' } },
      })
      assert.deepEqual(setMeta, {
        ok: true,
        applied: { ui_meta: true, ui_meta_revisions: { 'hermes-bots': 1 } },
      })

      const midList = await ws.call('profiles.list', { include_sessions: false })
      const midRow = midList.profiles.find((p) => p.name === 'primary-agent')
      assert.deepEqual(midRow.ui_meta_revisions, { 'hermes-bots': 1 })
      assert.deepEqual(midRow.ui_meta['hermes-bots'], { color: 'cyan', title: 'Hermes' })
      const rowKeys = Object.keys(midRow)
      assert.ok(
        rowKeys.indexOf('ui_meta_revisions') < rowKeys.indexOf('ui_meta'),
        'ui_meta_revisions must precede ui_meta'
      )

      const conflict = await ws.call('profiles.configure', {
        name: 'primary-agent',
        ui_meta: { 'hermes-bots': { color: 'amber' } },
        ui_meta_expected_revisions: { 'hermes-bots': 0 },
      })
      assert.deepEqual(conflict, {
        ok: false,
        applied: {
          ui_meta: false,
          ui_meta_conflicts: { 'hermes-bots': { expected: 0, actual: 1 } },
          ui_meta_revisions: { 'hermes-bots': 1 },
        },
      })

      const clearMeta = await ws.call('profiles.configure', {
        name: 'primary-agent',
        ui_meta: { 'hermes-bots': null },
        ui_meta_expected_revisions: { 'hermes-bots': 1 },
      })
      assert.deepEqual(clearMeta, {
        ok: true,
        applied: { ui_meta: true, ui_meta_revisions: { 'hermes-bots': 2 } },
      })

      const partialModel = await ws.call('profiles.configure', {
        name: 'primary-agent',
        model: 'mock-fast-mini',
      })
      assert.deepEqual(partialModel, { ok: true, applied: {} })

      const full = await ws.call('profiles.configure', {
        name: 'primary-agent',
        soul: 'Be concise.',
        description: 'Updated description',
        model: 'mock-fast-mini',
        provider: 'nous',
        disabled_skills: ['arxiv'],
        enabled_toolsets: ['core'],
        enabled_mcp_servers: ['docs'],
      })
      assert.deepEqual(full, {
        ok: true,
        applied: {
          soul: true,
          description: true,
          model: true,
          skills: true,
          toolsets: true,
          mcp_servers: true,
        },
      })
      const desc = await ws.call('profiles.describe', { name: 'primary-agent' })
      assert.equal(desc.soul, 'Be concise.')
      assert.equal(desc.profile.model, 'mock-fast-mini')

      const restore = await ws.call('profiles.configure', {
        name: 'primary-agent',
        soul: '',
        model: origModel,
        provider: origProvider,
      })
      assert.equal(restore.ok, true)
    })

    await check('rpc.billing_and_subscription_state', async () => {
      const billing = await ws.call('billing.state', {})
      assert.deepEqual(billing, {
        ok: true,
        logged_in: false,
        free_tier_account: false,
        free_tier_model: null,
        org_name: null,
        org_slug: null,
        role: null,
        is_admin: false,
        can_change_plan: false,
        can_charge: false,
        balance_usd: null,
        balance_display: '\u2014',
        cli_billing_enabled: false,
        charge_presets: [],
        charge_presets_display: [],
        min_usd: null,
        max_usd: null,
        card: null,
        payment_method: null,
        monthly_cap: null,
        auto_reload: null,
        keep_going_on_credits: null,
        portal_url: null,
        error: null,
        usage: { available: false },
        plan_usage: null,
      })

      const billingScoped = await ws.call('billing.state', { profile: 'primary-agent' })
      assert.deepEqual(billingScoped, billing)

      const subscription = await ws.call('subscription.state', {})
      assert.deepEqual(subscription, {
        ok: true,
        logged_in: false,
        is_admin: false,
        can_change_plan: false,
        org_name: null,
        org_id: null,
        paid_plan: null,
        role: null,
        context: 'personal',
        current: null,
        tiers: [],
        portal_url: null,
        error: null,
        usage: { available: false },
        plan_usage: null,
      })

      const subscriptionScoped = await ws.call('subscription.state', { profile: 'primary-agent' })
      assert.deepEqual(subscriptionScoped, subscription)
    })

    await check('rest.link_previews', async () => {
      const pr252 = await httpReq(baseUrl, 'GET', '/api/git/github-pr?owner=acme&repo=widget-app&number=252', { token })
      assert.equal(pr252.status, 200)
      assert.equal(pr252.json.number, 252)
      assert.equal(pr252.json.state, 'merged')
      assert.equal(pr252.json.isPrivate, true)

      const pr261 = await httpReq(baseUrl, 'GET', '/api/git/github-pr?owner=acme&repo=widget-app&number=261', { token })
      assert.equal(pr261.status, 200)
      assert.equal(pr261.json.number, 261)
      assert.equal(pr261.json.state, 'open')

      const eng418 = await httpReq(baseUrl, 'GET', '/api/linear/issue?workspace=acme&identifier=ENG-418', { token })
      assert.equal(eng418.status, 200)
      assert.equal(eng418.json.identifier, 'ENG-418')
      assert.equal(eng418.json.stateType, 'started')
    })

    await check('rest.cron_pause_resume_and_update', async () => {
      const list = await httpReq(baseUrl, 'GET', '/api/cron/jobs', { token })
      assert.equal(list.status, 200)
      assert.ok(Array.isArray(list.json))
      const job = list.json.find((j) => j.name === 'daily-health-check')
      assert.ok(job && job.enabled === true)

      const paused = await httpReq(baseUrl, 'POST', '/api/cron/jobs/daily-health-check/pause', { token })
      assert.equal(paused.status, 200)
      assert.equal(paused.json.enabled, false)
      assert.equal(paused.json.state, 'paused')

      const resumed = await httpReq(baseUrl, 'POST', '/api/cron/jobs/daily-health-check/resume', { token })
      assert.equal(resumed.status, 200)
      assert.equal(resumed.json.enabled, true)
      assert.equal(resumed.json.state, 'active')

      const updated = await httpReq(baseUrl, 'PUT', '/api/cron/jobs/daily-health-check', {
        token,
        body: { updates: { prompt: 'Updated synthetic health check prompt.' } },
      })
      assert.equal(updated.status, 200)
      assert.equal(updated.json.prompt, 'Updated synthetic health check prompt.')

      const after = await httpReq(baseUrl, 'GET', '/api/cron/jobs/routine-daily-health-check', { token })
      assert.equal(after.status, 200)
      assert.equal(after.json.prompt, 'Updated synthetic health check prompt.')
    })

    await check('rest.session_mutation_snapshot_and_pin_toggle', async () => {
      const sid = 'chat-one-item'
      const snap0 = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}/mutation-snapshot`, { token })
      assert.equal(snap0.status, 200)
      assert.equal(snap0.json.exists, true)
      assert.equal(typeof snap0.json.revision, 'number')
      assert.equal(snap0.json.revision, snap0.json.runtime_revision)
      assert.equal(typeof snap0.json.generation, 'number')
      assert.equal(snap0.json.generation, snap0.json.runtime_generation)
      assert.equal(snap0.json.pinned, false)
      const origTitle = snap0.json.title

      const patch1 = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: { expected_revision: snap0.json.revision, pinned: true, title: 'Pinned E2E Session' },
      })
      assert.equal(patch1.status, 200)
      assert.equal(patch1.json.ok, true)
      assert.equal(patch1.json.pinned, true)
      assert.equal(patch1.json.title, 'Pinned E2E Session')
      assert.equal(patch1.json.revision, snap0.json.revision + 1)

      const stale = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: { expected_revision: snap0.json.revision, pinned: false },
      })
      assert.equal(stale.status, 409)

      const snap1 = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}/mutation-snapshot`, { token })
      assert.equal(snap1.status, 200)
      assert.equal(snap1.json.revision, snap0.json.revision + 1)
      assert.equal(snap1.json.pinned, true)
      assert.equal(snap1.json.title, 'Pinned E2E Session')

      const patch2 = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: { pinned: false, title: origTitle },
      })
      assert.equal(patch2.status, 200)
      assert.equal(patch2.json.pinned, false)
      assert.equal(patch2.json.revision, snap1.json.revision + 1)
    })

    await check('rest.session_rename_and_conflict', async () => {
      const sid = 'chat-rich'
      const snap0 = await httpReq(
        baseUrl,
        'GET',
        `/api/sessions/${sid}/mutation-snapshot?profile=primary-agent`,
        { token }
      )
      assert.equal(snap0.status, 200)
      assert.equal(snap0.json.session_id, sid)
      assert.equal(snap0.json.exists, true)
      assert.equal(typeof snap0.json.runtime_revision, 'number')
      assert.equal(typeof snap0.json.runtime_generation, 'number')
      assert.equal(snap0.json.revision, snap0.json.runtime_revision)
      assert.equal(snap0.json.generation, snap0.json.runtime_generation)
      const origTitle = snap0.json.title
      const rev0 = snap0.json.runtime_revision
      const gen0 = snap0.json.runtime_generation

      const renamed = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: {
          profile: 'primary-agent',
          title: 'Renamed Rich Session E2E',
          request_id: 'wings-e2e-rename-1',
          expected_revision: rev0,
          expected_generation: gen0,
        },
      })
      assert.equal(renamed.status, 200)
      assert.equal(renamed.json.ok, true)
      assert.equal(renamed.json.id, sid)
      assert.equal(renamed.json.session_id, sid)
      assert.equal(renamed.json.title, 'Renamed Rich Session E2E')
      assert.equal(renamed.json.revision, rev0 + 1)
      assert.equal(renamed.json.generation, gen0)
      assert.equal(renamed.json.execution_generation, gen0)

      const detail = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}`, { token })
      assert.equal(detail.status, 200)
      assert.equal(detail.json.title, 'Renamed Rich Session E2E')

      const staleRev = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: {
          profile: 'primary-agent',
          title: 'Should Conflict Rev',
          request_id: 'wings-e2e-rename-2',
          expected_revision: rev0,
          expected_generation: gen0,
        },
      })
      assert.equal(staleRev.status, 409)
      assert.equal(staleRev.json.detail, 'revision_conflict')
      assert.equal(staleRev.json.revision, rev0 + 1)

      const staleGen = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: {
          profile: 'primary-agent',
          title: 'Should Conflict Gen',
          request_id: 'wings-e2e-rename-3',
          expected_revision: rev0 + 1,
          expected_generation: gen0 + 99,
        },
      })
      assert.equal(staleGen.status, 409)
      assert.equal(staleGen.json.detail, 'stale_generation')
      assert.equal(staleGen.json.execution_generation, gen0)

      const unchanged = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}/mutation-snapshot`, { token })
      assert.equal(unchanged.status, 200)
      assert.equal(unchanged.json.runtime_revision, rev0 + 1)
      assert.equal(unchanged.json.title, 'Renamed Rich Session E2E')

      const restore = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: {
          profile: 'primary-agent',
          title: origTitle,
          request_id: 'wings-e2e-rename-4',
          expected_revision: rev0 + 1,
          expected_generation: gen0,
        },
      })
      assert.equal(restore.status, 200)
      assert.equal(restore.json.title, origTitle)
      assert.equal(restore.json.revision, rev0 + 2)
    })

    await check('rest.session_delete', async () => {
      const targetSid = created.stored_session_id
      const snap = await httpReq(baseUrl, 'GET', `/api/sessions/${targetSid}/mutation-snapshot`, { token })
      assert.equal(snap.status, 200)
      assert.equal(snap.json.exists, true)

      const stale = await httpReq(
        baseUrl,
        'DELETE',
        `/api/sessions/${targetSid}?expected_revision=${snap.json.runtime_revision + 10}`,
        { token }
      )
      assert.equal(stale.status, 409)
      assert.equal(stale.json.detail, 'revision_conflict')

      const del = await httpReq(
        baseUrl,
        'DELETE',
        `/api/sessions/${targetSid}?expected_revision=${snap.json.runtime_revision}&expected_generation=${snap.json.runtime_generation}`,
        { token }
      )
      assert.equal(del.status, 200)
      assert.deepEqual(del.json, { ok: true, already_absent: false, deleted_ids: [targetSid] })

      const afterGet = await httpReq(baseUrl, 'GET', `/api/sessions/${targetSid}`, { token })
      assert.equal(afterGet.status, 404)

      const afterSnap = await httpReq(baseUrl, 'GET', `/api/sessions/${targetSid}/mutation-snapshot`, { token })
      assert.equal(afterSnap.status, 200)
      assert.equal(afterSnap.json.exists, false)
      assert.equal(afterSnap.json.runtime_revision, 0)
      assert.equal(afterSnap.json.runtime_generation, null)

      const delAgain = await httpReq(baseUrl, 'DELETE', `/api/sessions/${targetSid}`, { token })
      assert.equal(delAgain.status, 404)
    })

    await check('rpc.session_mutate_and_branch_stored', async () => {
      // Branch a stored session without putting messages on the wire.
      const br1 = await ws.call('session.branch_stored', {
        parent_session_id: 'chat-rich',
        idempotency_key: 'e2e-branch-stored-001',
        title: 'Mutate Sandbox',
      })
      assert.ok(br1.session_id.startsWith('rt:chat-live-'))
      assert.equal(br1.stored_session_id, br1.session_id.slice(3))
      assert.equal(br1.messages_omitted, true)
      assert.equal(Object.prototype.hasOwnProperty.call(br1, 'messages'), false)
      assert.ok(br1.message_count >= 2)
      assert.equal(br1.info.lazy, true)

      const brDup = await ws.call('session.branch_stored', {
        parent_session_id: 'chat-rich',
        idempotency_key: 'e2e-branch-stored-001',
      })
      assert.equal(brDup.stored_session_id, br1.stored_session_id)

      const sid = br1.session_id
      const storedId = br1.stored_session_id
      let rev = 0
      let gen = 1

      // Rename + exact retry idempotency + digest mismatch conflict.
      const ren = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-ren-1',
        expected_revision: rev,
        operation: 'rename',
        payload: { title: 'Mutated Title' },
      })
      assert.equal(ren.session_id, sid)
      assert.equal(ren.operation, 'rename')
      assert.equal(ren.title, 'Mutated Title')
      assert.equal(ren.revision, 1)
      rev = ren.revision

      const renReplay = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-ren-1',
        expected_revision: 0,
        operation: 'rename',
        payload: { title: 'Mutated Title' },
      })
      assert.deepEqual(renReplay, ren)

      await assert.rejects(
        () =>
          ws.call('session.mutate', {
            session_id: sid,
            request_id: 'mut-ren-1',
            expected_revision: 0,
            operation: 'rename',
            payload: { title: 'Different Title' },
          }),
        (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'admission_conflict'
      )

      // Revision conflict & stale generation.
      await assert.rejects(
        () =>
          ws.call('session.mutate', {
            session_id: sid,
            request_id: 'mut-ren-stale',
            expected_revision: 0,
            operation: 'rename',
            payload: { title: 'Stale' },
          }),
        (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'revision_conflict' && err?.rpcError?.data?.revision === rev
      )
      await assert.rejects(
        () =>
          ws.call('session.mutate', {
            session_id: sid,
            request_id: 'mut-model-stale-gen',
            expected_revision: rev,
            expected_generation: 99,
            operation: 'model',
            payload: { model: 'mock-fast-mini', provider: 'nous' },
          }),
        (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'stale_generation' && err?.rpcError?.data?.execution_generation === gen
      )

      // Model switch bumps revision and generation.
      const mod = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-model-1',
        expected_revision: rev,
        expected_generation: gen,
        operation: 'model',
        payload: { model: 'mock-fast-mini', provider: 'nous', reasoning: 'high' },
      })
      assert.equal(mod.model, 'mock-fast-mini')
      assert.equal(mod.provider, 'nous')
      assert.equal(mod.effort, 'high')
      assert.equal(mod.revision, rev + 1)
      assert.equal(mod.execution_generation, gen + 1)
      rev = mod.revision
      gen = mod.execution_generation

      // Reasoning effort + fast/service_tier toggles.
      const eff = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-reason-1',
        expected_revision: rev,
        expected_generation: gen,
        operation: 'reasoning',
        payload: { effort: 'low', fast: true, service_tier: 'priority' },
      })
      assert.equal(eff.effort, 'low')
      assert.equal(eff.fast, true)
      assert.equal(eff.service_tier, 'priority')
      rev = eff.revision
      gen = eff.execution_generation

      // Sidebar metadata + archive.
      const sb = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-sidebar-1',
        expected_revision: rev,
        operation: 'sidebar',
        payload: { pinned: true, unread: false },
      })
      assert.equal(sb.pinned, true)
      assert.equal(sb.unread, false)
      rev = sb.revision

      const arch = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-arch-1',
        expected_revision: rev,
        operation: 'archive',
        payload: { archived: true },
      })
      assert.equal(arch.archived, true)
      rev = arch.revision

      const unarch = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-arch-2',
        expected_revision: rev,
        operation: 'archive',
        payload: { archived: false },
      })
      assert.equal(unarch.archived, false)
      rev = unarch.revision

      // Verify runtime_revision & resumed snapshot fields match.
      const snap = await httpReq(baseUrl, 'GET', `/api/sessions/${storedId}/mutation-snapshot`, { token })
      assert.equal(snap.status, 200)
      assert.equal(snap.json.runtime_revision, rev)
      assert.equal(snap.json.runtime_generation, gen)
      const resumed = await ws.call('session.resume', { session_id: sid })
      assert.equal(resumed.info.title, 'Mutated Title')
      assert.equal(resumed.info.model, 'mock-fast-mini')
      assert.equal(resumed.info.reasoning_effort, 'low')
      assert.equal(resumed.info.fast, true)
      assert.equal(resumed.info.service_tier, 'priority')

      // Branch from a specific message.
      const hist = await ws.call('session.history', { session_id: storedId })
      const userMsg = hist.messages.find((m) => m.role === 'user')
      assert.ok(userMsg)
      const brMut = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-branch-1',
        expected_revision: rev,
        expected_generation: gen,
        operation: 'branch',
        payload: { title: 'Forked Child', through_message_id: userMsg.row_id ?? userMsg.id },
      })
      assert.ok(brMut.branched_session_id)
      assert.equal(brMut.copied_messages, 1)
      rev = brMut.revision

      // Compress preview (no revision bump) then real compress.
      const compPreview = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-comp-prev',
        expected_revision: rev,
        expected_generation: gen,
        operation: 'compress',
        payload: { preview: true },
      })
      assert.equal(compPreview.status, 'preview')
      assert.equal(Object.prototype.hasOwnProperty.call(compPreview, 'revision'), false)

      // Rewind child session to its first user message.
      const childSid = `rt:${brMut.branched_session_id}`
      const childHist = await ws.call('session.history', { session_id: brMut.branched_session_id })
      const firstUserId = childHist.messages[0].row_id ?? childHist.messages[0].id
      const rw = await ws.call('session.mutate', {
        session_id: childSid,
        request_id: 'mut-rewind-1',
        expected_revision: 0,
        expected_generation: 1,
        operation: 'rewind',
        payload: { target_message_id: firstUserId },
      })
      assert.equal(rw.rewound_count, 1)
      assert.equal(rw.new_head_id, null)
      assert.equal(rw.revision, 1)
      assert.equal(rw.execution_generation, 2)

      // Compress parent session (real commit).
      const comp = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-comp-1',
        expected_revision: rev,
        expected_generation: gen,
        operation: 'compress',
        payload: { focus: 'keep final turn' },
      })
      assert.equal(comp.status, 'compressed')
      assert.equal(comp.message_count, 2)
      assert.equal(comp.revision, rev + 1)
      assert.equal(comp.execution_generation, gen + 1)
      rev = comp.revision
      gen = comp.execution_generation

      // Delete both sessions (pinned guard respected on keep_pinned).
      await assert.rejects(
        () =>
          ws.call('session.mutate', {
            session_id: sid,
            request_id: 'mut-del-pinned',
            expected_revision: rev,
            expected_generation: gen,
            operation: 'delete',
            payload: { keep_pinned: true },
          }),
        (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'session_pinned'
      )
      const delParent = await ws.call('session.mutate', {
        session_id: sid,
        request_id: 'mut-del-parent',
        expected_revision: rev,
        expected_generation: gen,
        operation: 'delete',
        payload: {},
      })
      assert.deepEqual(delParent.deleted_ids, [storedId])
      const delChild = await ws.call('session.mutate', {
        session_id: childSid,
        request_id: 'mut-del-child',
        expected_revision: rw.revision,
        expected_generation: rw.execution_generation,
        operation: 'delete',
        payload: {},
      })
      assert.deepEqual(delChild.deleted_ids, [brMut.branched_session_id])
      const afterGone = await httpReq(baseUrl, 'GET', `/api/sessions/${storedId}`, { token })
      assert.equal(afterGone.status, 404)
    })

    await check('rpc.attachments_and_config_set', async () => {
      // GET /api/config carries 519585b stt/voice readiness fields.
      const cfgHttp = await httpReq(baseUrl, 'GET', '/api/config', { token })
      assert.equal(cfgHttp.status, 200)
      assert.equal(cfgHttp.json.stt?.enabled, true)
      assert.equal(cfgHttp.json.voice?.max_recording_seconds, 120)

      const fileRes = await ws.call('file.attach', {
        session_id: 'rt:chat-rich',
        name: 'notes.txt',
        data_url: `data:text/plain;base64,${Buffer.from('hello attachment', 'utf8').toString('base64')}`,
      })
      assert.equal(fileRes.attached, true)
      assert.equal(fileRes.name, 'notes.txt')
      assert.equal(fileRes.uploaded, true)
      assert.ok(fileRes.ref_text.startsWith('@file:'))
      assert.equal(fs.existsSync(fileRes.path), false, 'file.attach must not write to real disk')

      // Minimal 1x1 PNG header bytes (valid PNG signature).
      const pngBytes = Buffer.from([
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
      ])
      const imgRes = await ws.call('image.attach_bytes', {
        session_id: 'rt:chat-rich',
        filename: 'pixel.png',
        content_base64: pngBytes.toString('base64'),
      })
      assert.equal(imgRes.attached, true)
      assert.equal(imgRes.mime, 'image/png')
      assert.equal(imgRes.bytes, pngBytes.length)
      assert.ok(imgRes.count >= 1)
      assert.equal(fs.existsSync(imgRes.path), false, 'image.attach_bytes must not write to real disk')

      const wavBytes = Buffer.alloc(64, 0x12)
      const mediaRes = await ws.call('media.attach_bytes', {
        session_id: 'rt:chat-rich',
        filename: 'clip.wav',
        content_base64: wavBytes.toString('base64'),
      })
      assert.equal(mediaRes.attached, true)
      assert.equal(mediaRes.kind, 'audio')
      assert.equal(mediaRes.mime, 'audio/wav')
      assert.equal(mediaRes.bytes, wavBytes.length)
      assert.equal(fs.existsSync(mediaRes.path), false, 'media.attach_bytes must not write to real disk')

      await assert.rejects(
        () => ws.call('media.attach_bytes', { session_id: 'rt:chat-rich', filename: 'bad.exe', content_base64: 'AAAA' }),
        (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'invalid_params'
      )

      // config.set updates allowlisted keys and rejects secrets / invalid payloads.
      const setAppr = await ws.call('config.set', { key: 'approvals.mode', value: 'smart' })
      assert.deepEqual(setAppr, { key: 'approvals.mode', value: 'smart' })
      const getAppr = await ws.call('config.get', { key: 'approvals.mode' })
      assert.equal(getAppr.value, 'smart')

      const setDaybreak = await ws.call('config.set', { key: 'daybreak', value: true })
      assert.deepEqual(setDaybreak, { key: 'daybreak', value: true })
      const setAgentDaybreak = await ws.call('config.set', { key: 'agent.daybreak', value: false })
      assert.deepEqual(setAgentDaybreak, { key: 'agent.daybreak', value: false })
      const setTip = await ws.call('config.set', { key: 'display.in_app_tips', value: false })
      assert.deepEqual(setTip, { key: 'display.in_app_tips', value: false })
      const setTs = await ws.call('config.set', { key: 'timestamps', value: 'on' })
      assert.deepEqual(setTs, { key: 'timestamps', value: 'on' })

      for (const bad of [
        { key: 'api_key', value: 'sk-test' },
        { key: 'model.api_key', value: 'sk-test' },
        { key: 'env.OPENAI_API_KEY', value: 'sk-test' },
        { key: 'auth.token', value: 'tok' },
        { key: '__proto__.polluted', value: '1' },
        { key: 'approvals.mode', value: 'invalid-mode' },
        { key: 'unknown.setting', value: 'x' },
      ]) {
        await assert.rejects(
          () => ws.call('config.set', bad),
          (err) => err?.rpcError?.code === 4002,
          `expected 4002 for config.set ${bad.key}`
        )
      }

      // Restore config defaults.
      await ws.call('config.set', { key: 'approvals.mode', value: 'manual' })
      await ws.call('config.set', { key: 'timestamps', value: 'off' })
    })

    await check('rpc.projects_crud', async () => {
      const before = await ws.call('projects.list', {})
      const startCount = before.projects.length

      const createdProj = await ws.call('projects.create', {
        name: 'Wings Mock Lab',
        folders: ['/srv/workspaces/wings-mock-lab', '/srv/workspaces/wings-mock-extra'],
        primary_path: '/srv/workspaces/wings-mock-lab',
        color: '#22c55e',
        use: true,
      })
      assert.ok(createdProj.project?.id)
      assert.equal(createdProj.project.name, 'Wings Mock Lab')
      assert.equal(createdProj.project.primary_path, '/srv/workspaces/wings-mock-lab')
      assert.equal(createdProj.project.folders.length, 2)
      assert.equal(createdProj.project.archived, false)
      const pid = createdProj.project.id

      await assert.rejects(
        () =>
          ws.call('projects.create', {
            name: 'Duplicate Path',
            primary_path: '/srv/workspaces/wings-mock-lab',
          }),
        (err) => err?.rpcError?.code === 5063
      )

      const updated = await ws.call('projects.update', {
        id: pid,
        name: 'Wings Mock Renamed',
        color: '',
      })
      assert.equal(updated.project.name, 'Wings Mock Renamed')
      assert.equal(updated.project.color, null)

      const archived = await ws.call('projects.archive', { id: pid, restore: false })
      assert.equal(archived.active_id, null)
      assert.equal(archived.projects.find((p) => p.id === pid)?.archived, true)

      const restored = await ws.call('projects.archive', { id: pid, restore: true })
      assert.equal(restored.projects.find((p) => p.id === pid)?.archived, false)

      const deleted = await ws.call('projects.delete', { id: pid })
      assert.equal(deleted.projects.length, startCount)
      assert.equal(deleted.projects.some((p) => p.id === pid), false)

      await assert.rejects(
        () => ws.call('projects.get', { id: pid }),
        (err) => err?.rpcError?.code === 5062
      )
    })

    await check('rpc.display_lifecycle', async () => {
      // Unsupported profile fails cleanly with 5300.
      await assert.rejects(
        () => ws.call('display.start', { profile: 'primary-agent' }),
        (err) => err?.rpcError?.code === 5300
      )

      // Observe while stopped fails.
      await assert.rejects(
        () => ws.call('display.observe', { profile: 'bot-agent' }),
        (err) => err?.rpcError?.code === 5300
      )

      const started = await ws.call('display.start', { profile: 'bot-agent' })
      assert.equal(started.running, true)
      assert.ok(Number.isInteger(started.pid))
      assert.equal(started.display, ':99')
      const baseEpoch = started.lease.epoch

      // Idempotent second start.
      const startedAgain = await ws.call('display.start', { profile: 'bot-agent' })
      assert.equal(startedAgain.pid, started.pid)

      const obs = await ws.call('display.observe', { profile: 'bot-agent' })
      assert.ok(typeof obs.ticket === 'string' && obs.ticket.length > 0)
      assert.equal(obs.path, '/api/display/ws')
      assert.ok(typeof obs.viewer_id === 'string' && obs.viewer_id.length > 0)
      assert.equal(obs.lease.viewer_id, null)

      const obsSame = await ws.call('display.observe', { profile: 'bot-agent', viewer_id: obs.viewer_id })
      assert.equal(obsSame.viewer_id, obs.viewer_id)

      // Foreign viewer_id rejected.
      await assert.rejects(
        () => ws.call('display.lease.acquire', { profile: 'bot-agent', viewer_id: 'forged-viewer-id' }),
        (err) => err?.rpcError?.code === 5300 && err?.rpcError?.data?.code === 'viewer_mismatch'
      )

      const acq = await ws.call('display.lease.acquire', {
        profile: 'bot-agent',
        viewer_id: obs.viewer_id,
        reason: 'e2e takeover',
      })
      const expectedHash = crypto.createHash('sha256').update(obs.viewer_id, 'utf8').digest('hex').slice(0, 12)
      assert.equal(acq.lease.holder, 'human')
      assert.equal(acq.lease.viewer_id, null)
      assert.equal(acq.lease.viewer_hash, expectedHash)
      assert.equal(acq.lease.epoch, baseEpoch + 1)

      // Stop and bare release refused while human holds without force.
      await assert.rejects(
        () => ws.call('display.stop', { profile: 'bot-agent' }),
        (err) => err?.rpcError?.code === 5300 && err?.rpcError?.data?.code === 'viewer_mismatch'
      )
      await assert.rejects(
        () => ws.call('display.lease.release', { profile: 'bot-agent' }),
        (err) => err?.rpcError?.code === 5300 && err?.rpcError?.data?.code === 'viewer_mismatch'
      )

      const rel = await ws.call('display.lease.release', { profile: 'bot-agent', viewer_id: obs.viewer_id })
      assert.equal(rel.lease.holder, 'agent')
      assert.equal(rel.lease.viewer_hash, null)
      assert.equal(rel.lease.epoch, baseEpoch + 2)

      const stopped = await ws.call('display.stop', { profile: 'bot-agent' })
      assert.equal(stopped.running, false)
      assert.equal(stopped.stopped, true)
      const stoppedAgain = await ws.call('display.stop', { profile: 'bot-agent' })
      assert.equal(stoppedAgain.stopped, false)
    })

    await check('rest.audio_transcribe', async () => {
      const makeWav = (pcmBytes) => {
        const buf = Buffer.alloc(44 + pcmBytes.length)
        buf.write('RIFF', 0, 'ascii')
        buf.writeUInt32LE(36 + pcmBytes.length, 4)
        buf.write('WAVE', 8, 'ascii')
        buf.write('fmt ', 12, 'ascii')
        buf.writeUInt32LE(16, 16)
        buf.writeUInt16LE(1, 20)
        buf.writeUInt16LE(1, 22)
        buf.writeUInt32LE(16000, 24)
        buf.writeUInt32LE(32000, 28)
        buf.writeUInt16LE(2, 32)
        buf.writeUInt16LE(16, 34)
        buf.write('data', 36, 'ascii')
        buf.writeUInt32LE(pcmBytes.length, 40)
        pcmBytes.copy(buf, 44)
        return `data:audio/wav;base64,${buf.toString('base64')}`
      }
      const voicedUrl = makeWav(Buffer.from([0x01, 0x02, 0x7f, 0x00, 0x10, 0x04]))
      const silentUrl = makeWav(Buffer.alloc(32, 0))
      const tinyUrl = makeWav(Buffer.alloc(0))

      // Auth gate.
      const unauth = await httpReq(baseUrl, 'POST', '/api/audio/transcribe', {
        body: { data_url: voicedUrl, mime_type: 'audio/wav' },
      })
      assert.equal(unauth.status, 401)
      const wrongTok = await httpReq(baseUrl, 'POST', '/api/audio/transcribe', {
        token: 'wrong-token',
        body: { data_url: voicedUrl, mime_type: 'audio/wav' },
      })
      assert.equal(wrongTok.status, 401)

      // Valid voiced WAV -> 200 transcript.
      const ok = await httpReq(baseUrl, 'POST', '/api/audio/transcribe?profile=primary-agent', {
        token,
        body: { data_url: voicedUrl, mime_type: 'audio/wav' },
      })
      assert.equal(ok.status, 200)
      assert.deepEqual(ok.json, { ok: true, transcript: 'hello from mock voice', provider: 'mock' })

      // Unknown profile -> 404.
      const badProf = await httpReq(baseUrl, 'POST', '/api/audio/transcribe?profile=no-such-profile', {
        token,
        body: { data_url: voicedUrl, mime_type: 'audio/wav' },
      })
      assert.equal(badProf.status, 404)

      // Silent WAV, empty-data WAV, and X-Mock-Empty: 1 -> 200 empty transcript.
      for (const reqOpts of [
        { token, body: { data_url: silentUrl, mime_type: 'audio/wav' } },
        { token, body: { data_url: tinyUrl, mime_type: 'audio/wav' } },
        { token, headers: { 'X-Mock-Empty': '1' }, body: { data_url: voicedUrl, mime_type: 'audio/wav' } },
      ]) {
        const emptyRes = await httpReq(baseUrl, 'POST', '/api/audio/transcribe', reqOpts)
        assert.equal(emptyRes.status, 200)
        assert.deepEqual(emptyRes.json, { ok: true, transcript: '', provider: 'mock' })
      }

      // Invalid MIME / malformed base64 / empty recording -> 400.
      for (const badBody of [
        { data_url: 'data:text/plain;base64,aGVsbG8=', mime_type: 'text/plain' },
        { data_url: 'data:audio/wav,not-base64', mime_type: 'audio/wav' },
        { data_url: 'data:audio/wav;base64,not!valid!', mime_type: 'audio/wav' },
        { data_url: 'data:audio/wav;base64,', mime_type: 'audio/wav' },
      ]) {
        const badRes = await httpReq(baseUrl, 'POST', '/api/audio/transcribe', { token, body: badBody })
        assert.equal(badRes.status, 400, `expected 400 for ${badBody.data_url}`)
      }

      // Oversized (> 25 MiB decoded) -> 413.
      const overB64 = Buffer.alloc(25 * 1024 * 1024 + 3, 0x41).toString('base64')
      const overRes = await httpReq(baseUrl, 'POST', '/api/audio/transcribe', {
        token,
        body: { data_url: `data:audio/wav;base64,${overB64}`, mime_type: 'audio/wav' },
      })
      assert.equal(overRes.status, 413)

      // Socket-ticket 519585b checks: empty/{} + plugin/connection_id echo + bare {socket} body rejected.
      const stSingle = await httpReq(
        baseUrl,
        'POST',
        '/api/webapp/socket-ticket?socket=plugin&profile=primary-agent&plugin=kanban',
        { token, body: {} }
      )
      assert.equal(stSingle.status, 200)
      assert.equal(stSingle.json.ttl_seconds, 30)
      assert.equal(stSingle.json.plugin, 'kanban')

      const stRelay = await httpReq(
        baseUrl,
        'POST',
        '/api/webapp/socket-ticket?socket=relay&profile=atlas&plugin=kanban&connection_id=mini',
        { token }
      )
      assert.equal(stRelay.status, 200)
      assert.equal(stRelay.json.plugin, 'kanban')
      assert.equal(stRelay.json.connection_id, 'mini')

      const stBadBody = await httpReq(baseUrl, 'POST', '/api/webapp/socket-ticket', {
        token,
        body: { socket: 'gateway' },
      })
      assert.equal(stBadBody.status, 400)
    })

    await check('rpc.session_archive_and_rest_patch', async () => {
      await assert.rejects(
        () => ws.call('session.archive', {}),
        (err) => err?.rpcError?.code === 4006
      )
      await assert.rejects(
        () => ws.call('session.archive', { session_id: 'no-such-session' }),
        (err) => err?.rpcError?.code === 4001
      )

      const tmp = await ws.call('session.create', {
        request_id: 'e2e-archive-req-001',
        source: 'gui',
        title: 'Archive E2E Chat',
      })
      const sid = tmp.stored_session_id

      const arch = await ws.call('session.archive', { session_id: sid, archived: true, profile: 'default' })
      assert.equal(arch.ok, true)
      assert.equal(arch.session_id, sid)
      assert.equal(arch.session_key, sid)
      assert.equal(arch.archived, true)

      const detail1 = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}`, { token })
      assert.equal(detail1.status, 200)
      assert.equal(detail1.json.archived, true)

      const listClamped = await httpReq(baseUrl, 'GET', '/api/sessions?limit=150&profile=default', { token })
      assert.equal(listClamped.status, 200)
      assert.equal(listClamped.json.limit, 100)
      assert.equal(listClamped.json.sessions.some((s) => s.id === sid), false)

      const badLimit = await httpReq(baseUrl, 'GET', '/api/sessions?limit=abc', { token })
      assert.equal(badLimit.status, 400)

      const patchUnarch = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: { archived: false },
      })
      assert.equal(patchUnarch.status, 200)
      assert.equal(patchUnarch.json.ok, true)
      assert.equal(patchUnarch.json.archived, false)

      const patchArch = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
        token,
        body: { archived: true },
      })
      assert.equal(patchArch.status, 200)
      assert.equal(patchArch.json.ok, true)
      assert.equal(patchArch.json.archived, true)

      const detail2 = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}`, { token })
      assert.equal(detail2.status, 200)
      assert.equal(detail2.json.archived, true)

      const unarchRt = await ws.call('session.archive', { session_id: tmp.session_id, archived: false })
      assert.equal(unarchRt.ok, true)
      assert.equal(unarchRt.session_id, sid)
      assert.equal(unarchRt.archived, false)

      const del = await httpReq(baseUrl, 'DELETE', `/api/sessions/${sid}`, { token })
      assert.equal(del.status, 200)
    })

    await check('rest.session_archive_fenced_patch_and_profile_filter', async () => {
      const tmp = await ws.call('session.create', {
        request_id: 'e2e-fenced-arch-001',
        source: 'gui',
        title: 'Fenced Archive E2E',
        profile: 'primary-agent',
      })
      const sid = tmp.stored_session_id
      try {
        const snap0 = await httpReq(
          baseUrl,
          'GET',
          `/api/sessions/${sid}/mutation-snapshot?profile=primary-agent`,
          { token }
        )
        assert.equal(snap0.status, 200)
        assert.equal(snap0.json.exists, true)

        const snapDefault = await httpReq(
          baseUrl,
          'GET',
          `/api/sessions/${sid}/mutation-snapshot?profile=default`,
          { token }
        )
        assert.equal(snapDefault.status, 200)
        assert.equal(snapDefault.json.exists, true)

        const snapMismatch = await httpReq(
          baseUrl,
          'GET',
          `/api/sessions/${sid}/mutation-snapshot?profile=secondary-agent`,
          { token }
        )
        assert.equal(snapMismatch.status, 404)

        const pinRes = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
          token,
          body: {
            request_id: 'e2e-fenced-pin-1',
            expected_revision: snap0.json.runtime_revision,
            expected_generation: snap0.json.runtime_generation,
            pinned: true,
            profile: 'primary-agent',
          },
        })
        assert.equal(pinRes.status, 200)
        assert.equal(pinRes.json.pinned, true)

        const snap1 = await httpReq(
          baseUrl,
          'GET',
          `/api/sessions/${sid}/mutation-snapshot?profile=primary-agent`,
          { token }
        )
        assert.equal(snap1.status, 200)
        assert.equal(snap1.json.pinned, true)

        const archRes = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
          token,
          body: {
            request_id: 'e2e-fenced-arch-patch-1',
            expected_revision: snap1.json.runtime_revision,
            expected_generation: snap1.json.runtime_generation,
            archived: true,
            pinned: false,
            profile: 'primary-agent',
          },
        })
        assert.equal(archRes.status, 200)
        assert.equal(archRes.json.ok, true)
        assert.equal(archRes.json.archived, true)
        assert.equal(archRes.json.pinned, false)
        assert.equal(archRes.json.revision, snap1.json.runtime_revision + 1)

        const staleRes = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
          token,
          body: {
            request_id: 'e2e-fenced-arch-stale',
            expected_revision: snap1.json.runtime_revision,
            expected_generation: snap1.json.runtime_generation,
            archived: false,
            profile: 'primary-agent',
          },
        })
        assert.equal(staleRes.status, 409)
        assert.equal(staleRes.json.detail, 'revision_conflict')

        const mismatchPatch = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
          token,
          body: {
            request_id: 'e2e-fenced-arch-wrong-prof',
            expected_revision: archRes.json.revision,
            expected_generation: archRes.json.generation,
            archived: false,
            profile: 'secondary-agent',
          },
        })
        assert.equal(mismatchPatch.status, 404)

        const missingPatch = await httpReq(baseUrl, 'PATCH', '/api/sessions/no-such-session-e2e', {
          token,
          body: {
            request_id: 'e2e-fenced-arch-missing',
            expected_revision: 0,
            expected_generation: 1,
            archived: true,
            pinned: false,
            profile: 'primary-agent',
          },
        })
        assert.equal(missingPatch.status, 404)

        const snap2 = await httpReq(
          baseUrl,
          'GET',
          `/api/sessions/${sid}/mutation-snapshot?profile=primary-agent`,
          { token }
        )
        assert.equal(snap2.status, 200)
        const restoreRes = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
          token,
          body: {
            request_id: 'e2e-fenced-arch-patch-2',
            expected_revision: snap2.json.runtime_revision,
            expected_generation: snap2.json.runtime_generation,
            archived: false,
            profile: 'primary-agent',
          },
        })
        assert.equal(restoreRes.status, 200)
        assert.equal(restoreRes.json.ok, true)
        assert.equal(restoreRes.json.archived, false)
        assert.equal(restoreRes.json.pinned, false)
        assert.equal(restoreRes.json.revision, snap2.json.runtime_revision + 1)
      } finally {
        await httpReq(baseUrl, 'DELETE', `/api/sessions/${sid}`, { token })
      }
    })

    await check('rpc.slash_exec', async () => {
      const tmp = await ws.call('session.create', {
        request_id: 'e2e-slash-exec-001',
        source: 'gui',
        title: 'Slash Initial',
      })
      const sid = tmp.stored_session_id
      try {
        const st1 = await ws.call('slash.exec', { session_id: tmp.session_id, command: 'status' })
        assert.equal(st1.type, 'exec')
        assert.equal(typeof st1.output, 'string')
        assert.ok(st1.output.includes(sid), `expected session id in status output: ${st1.output}`)

        const st2 = await ws.call('slash.exec', { session_id: tmp.session_id, command: '/status' })
        assert.equal(st2.type, 'exec')
        assert.ok(st2.output.includes(sid))

        const titled = await ws.call('slash.exec', {
          session_id: tmp.session_id,
          command: 'title Slash Renamed E2E',
        })
        assert.equal(titled.type, 'exec')
        assert.ok(titled.output.includes('Slash Renamed E2E'))

        const detail = await httpReq(baseUrl, 'GET', `/api/sessions/${sid}`, { token })
        assert.equal(detail.status, 200)
        assert.equal(detail.json.title, 'Slash Renamed E2E')

        await assert.rejects(
          () => ws.call('slash.exec', { session_id: tmp.session_id, command: 'compress' }),
          (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'unsupported_command'
        )
        await assert.rejects(
          () => ws.call('slash.exec', { session_id: tmp.session_id, command: '/compact keep final' }),
          (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'unsupported_command'
        )
        await assert.rejects(
          () => ws.call('slash.exec', { session_id: tmp.session_id, command: '   ' }),
          (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'invalid_params'
        )
        await assert.rejects(
          () => ws.call('slash.exec', { session_id: 'no-such-session-e2e', command: 'status' }),
          (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'not_found'
        )
        await assert.rejects(
          () => ws.call('slash.exec', { session_id: tmp.session_id, command: 'status', profile: 'secondary-agent' }),
          (err) => err?.rpcError?.code === 4001 && err?.rpcError?.data?.reason === 'profile_mismatch'
        )
      } finally {
        await httpReq(baseUrl, 'DELETE', `/api/sessions/${sid}`, { token })
      }
    })

    await check('ws.change_events_broadcast', async () => {
      const up = await dialWs(baseUrl, '/api/ws?profile=primary-agent', {
        Authorization: `Bearer ${token}`,
      })
      assert.equal(up.status, 101)
      const listener = up.client
      openSockets.push(listener)
      let sid = null
      let projId = null
      let cronPaused = false
      try {
        const ready = await listener.nextEvent(
          (m) => m.method === 'event' && m.params?.type === 'gateway.ready',
          5000,
          'listener gateway.ready'
        )
        assert.equal(ready.params.payload.change_events, true)

        const createdTmp = await ws.call('session.create', {
          request_id: 'e2e-chg-sess-001',
          source: 'gui',
          title: 'Change Event E2E',
        })
        sid = createdTmp.stored_session_id
        const createEvt = await listener.nextEvent(
          (m) =>
            m.method === 'event' &&
            m.params?.type === 'sessions.changed' &&
            m.params?.payload?.changes?.some((c) => Array.isArray(c.session_ids) && c.session_ids.includes(sid)),
          5000,
          'sessions.changed on create'
        )
        assert.deepEqual(createEvt.params.payload.profiles, ['primary-agent'])
        assert.equal(typeof createEvt.params.payload.broadcast_id, 'string')
        const createEntry = createEvt.params.payload.changes[0]
        assert.equal(createEntry.profile, 'primary-agent')
        assert.equal(createEntry.full_refresh, false)
        assert.equal(createEntry.tree_changed, true)
        assert.ok(Number.isInteger(createEntry.seq) && createEntry.seq >= 1)

        // Idempotent replay must not emit a duplicate sessions.changed (verified by patchEntry.seq below).
        await ws.call('session.create', {
          request_id: 'e2e-chg-sess-001',
          source: 'gui',
          title: 'Change Event E2E',
        })

        const snap = await httpReq(
          baseUrl,
          'GET',
          `/api/sessions/${sid}/mutation-snapshot?profile=primary-agent`,
          { token }
        )
        const patchRes = await httpReq(baseUrl, 'PATCH', `/api/sessions/${sid}`, {
          token,
          body: {
            request_id: 'e2e-chg-patch-1',
            expected_revision: snap.json.runtime_revision,
            expected_generation: snap.json.runtime_generation,
            title: 'Change Event Patched',
            profile: 'primary-agent',
          },
        })
        assert.equal(patchRes.status, 200)
        const patchEvt = await listener.nextEvent(
          (m) =>
            m.method === 'event' &&
            m.params?.type === 'sessions.changed' &&
            m.params?.payload?.changes?.some((c) => Array.isArray(c.session_ids) && c.session_ids.includes(sid)),
          5000,
          'sessions.changed on patch'
        )
        const patchEntry = patchEvt.params.payload.changes[0]
        assert.equal(patchEntry.seq, createEntry.seq + 1)
        assert.equal(patchEntry.tree_changed, false)

        const delRes = await httpReq(baseUrl, 'DELETE', `/api/sessions/${sid}`, { token })
        assert.equal(delRes.status, 200)
        const deletedSid = sid
        sid = null
        const delEvt = await listener.nextEvent(
          (m) =>
            m.method === 'event' &&
            m.params?.type === 'sessions.changed' &&
            m.params?.payload?.changes?.some((c) => Array.isArray(c.deleted_ids) && c.deleted_ids.includes(deletedSid)),
          5000,
          'sessions.changed on delete'
        )
        const delEntry = delEvt.params.payload.changes[0]
        assert.equal(delEntry.seq, createEntry.seq + 2)
        assert.equal(delEntry.tree_changed, true)

        const proj = await ws.call('projects.create', {
          name: 'Change Event Proj',
          primary_path: '/srv/workspaces/change-event-proj',
        })
        projId = proj.project.id
        const projCreateEvt = await listener.nextEvent(
          (m) => m.method === 'event' && m.params?.type === 'projects.changed',
          5000,
          'projects.changed on create'
        )
        assert.deepEqual(projCreateEvt.params.payload.profiles, ['primary-agent'])
        assert.equal(projCreateEvt.params.payload.full_refresh, true)
        assert.equal(typeof projCreateEvt.params.payload.broadcast_id, 'string')
        const projSeq = projCreateEvt.params.payload.profile_seqs?.['primary-agent']
        assert.ok(Number.isInteger(projSeq) && projSeq >= 1)

        await ws.call('projects.delete', { id: projId })
        projId = null
        const projDelEvt = await listener.nextEvent(
          (m) => m.method === 'event' && m.params?.type === 'projects.changed',
          5000,
          'projects.changed on delete'
        )
        assert.equal(projDelEvt.params.payload.profile_seqs?.['primary-agent'], projSeq + 1)

        const pauseRes = await httpReq(baseUrl, 'POST', '/api/cron/jobs/daily-health-check/pause', { token })
        assert.equal(pauseRes.status, 200)
        cronPaused = true
        const cronPauseEvt = await listener.nextEvent(
          (m) => m.method === 'event' && m.params?.type === 'cron.changed',
          5000,
          'cron.changed on pause'
        )
        assert.deepEqual(cronPauseEvt.params.payload, {})

        const resumeRes = await httpReq(baseUrl, 'POST', '/api/cron/jobs/daily-health-check/resume', { token })
        assert.equal(resumeRes.status, 200)
        cronPaused = false
        const cronResumeEvt = await listener.nextEvent(
          (m) => m.method === 'event' && m.params?.type === 'cron.changed',
          5000,
          'cron.changed on resume'
        )
        assert.deepEqual(cronResumeEvt.params.payload, {})
      } finally {
        if (sid) await httpReq(baseUrl, 'DELETE', `/api/sessions/${sid}`, { token }).catch(() => {})
        if (projId) await ws.call('projects.delete', { id: projId }).catch(() => {})
        if (cronPaused) await httpReq(baseUrl, 'POST', '/api/cron/jobs/daily-health-check/resume', { token }).catch(() => {})
        listener.close()
      }
    })

    await check('rest.auth_me_token_validation', async () => {
      const missing = await httpReq(baseUrl, 'GET', '/api/auth/me')
      assert.equal(missing.status, 401)

      const wrongSession = await httpReq(baseUrl, 'GET', '/api/auth/me', {
        token: 'wrong-session-token',
        headerMode: 'session',
      })
      assert.equal(wrongSession.status, 401)

      const wrongBearer = await httpReq(baseUrl, 'GET', '/api/auth/me', {
        token: 'wrong-bearer-token',
        headerMode: 'bearer',
      })
      assert.equal(wrongBearer.status, 401)

      const okSession = await httpReq(baseUrl, 'GET', '/api/auth/me', { token, headerMode: 'session' })
      assert.equal(okSession.status, 200)
      assert.equal(okSession.json.ok, true)
      assert.equal(okSession.json.user_id, 'test-user')
      assert.equal(okSession.json.authenticated, true)

      const okBearer = await httpReq(baseUrl, 'GET', '/api/auth/me', { token, headerMode: 'bearer' })
      assert.equal(okBearer.status, 200)
      assert.equal(okBearer.json.ok, true)
      assert.equal(okBearer.json.user_id, 'test-user')
      assert.equal(okBearer.json.authenticated, true)

      const ticketRes = await httpReq(baseUrl, 'POST', '/api/auth/ws-ticket', { token, headerMode: 'session' })
      assert.equal(ticketRes.status, 200)
      assert.equal(ticketRes.json.ttl_seconds, 30)
      assert.match(ticketRes.json.ticket, /^[A-Za-z0-9_-]{43}$/)
    })

    await check('rest.status_and_auth_providers', async () => {
      const status = await httpReq(baseUrl, 'GET', '/api/status')
      assert.equal(status.status, 200)
      assert.equal(status.json.auth_required, false)
      assert.deepEqual(status.json.auth_flows, ['cookie', 'native_pkce'])
      assert.deepEqual(status.json.auth_providers, ['nous'])

      const providers = await httpReq(baseUrl, 'GET', '/api/auth/providers')
      assert.equal(providers.status, 200)
      assert.deepEqual(providers.json, {
        providers: [{ name: 'nous', display_name: 'Nous Research', supports_password: false }],
      })
    })
  } finally {
    process.removeListener('SIGINT', onSignal)
    process.removeListener('SIGTERM', onSignal)
    await cleanup()
  }

  const total = passed + failed
  const status = failed === 0 ? 'PASS' : 'FAIL'
  console.log(`E2E_SUMMARY status=${status} passed=${passed} failed=${failed} total=${total}`)
  process.exit(failed === 0 ? 0 : 1)
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
