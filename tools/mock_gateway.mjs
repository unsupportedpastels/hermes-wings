#!/usr/bin/env node
/**
 * Deterministic mock Hermes gateway implementing the HTTP REST and WebSocket
 * JSON-RPC contracts used by Hermes Desktop's 5 hot-path surfaces.
 *
 * Requirements:
 *   - Node.js >= 22.0.0 (tested on Node 22.23.1 and Node 26.12.1; zero external deps).
 *   - Implements a compact RFC 6455 WebSocket server over `node:http` + `node:crypto`
 *     so it runs without resolving pnpm's internal `ws` store.
 *
 * Usage:
 *   node tools/mock_gateway.mjs [--port 0] [--fixture path/to/golden-state.json]
 *                               [--token <secret>] [--serve-webapp path/to/dist-webapp]
 *                               [--host address] [--bench | --bench-plain] [--legacy-history]
 * --legacy-history omits /timeline and /messages/around only; ordinary paging and
 * transport settings are independent. See test_history_gateway.mjs for a 10k fixture.
 *
 * Prints one JSON line to stdout when ready:
 *   {"port":N,"token":"...","url":"http://127.0.0.1:N","ws_url":"ws://127.0.0.1:N/api/ws"}
 * (plus "launch_url" when --serve-webapp is enabled).
 */

import crypto from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'
import { benchTurn, Deflate, DEFLATE_REPLY, offersDeflate, startControl, Traffic } from './bench/gateway_bench.mjs'

import { createChatReader } from './mock_chat_reads.mjs'
import { createChatViews } from './mock_chat_views.mjs'
import { previewTools, promptHistory, toolPreviewLimit } from './mock_history.mjs'
import { createSetup, isSetupPath, patchSetup, setupHttp, setupRpc } from './mock_setup.mjs'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const DEFAULT_FIXTURE = path.resolve(__dirname, '..', 'fixtures', 'golden-state.json')

/** List routes leave these out of every row, as the gateway does; `/api/sessions/{id}` sends them. */
const listRow = ({ system_prompt: _prompt, model_config: _config, ...row }) => row

const WS_MAGIC_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
const GATEWAY_WS_PROTOCOL = 'hermes-gateway-v1'
const GATEWAY_WS_TICKET_PREFIX = 'hermes-gateway-ticket.'
const DESKTOP_BACKEND_CONTRACT = 8
const REPLAY_EPOCH = 'golden-epoch-1'
const TICKET_TTL_SECONDS = 30
const STREAM_STEP_MS = 40
const MAX_BODY_BYTES = 1024 * 1024
const MAX_AUDIO_TRANSCRIBE_BYTES = 25 * 1024 * 1024
const MAX_AUDIO_TRANSCRIBE_BODY_BYTES = 36 * 1024 * 1024
const MAX_BATCH_TICKETS = 64

/** `--bench` switches. `plain` is a gateway without gzip, ETag and socket compression. */
const bench = { on: false, plain: false, traffic: null }
const MAX_BATCH_TICKET_BODY_BYTES = 8 * 1024
const PLUGIN_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/
const VALID_SOCKETS = new Set(['gateway', 'host-terminal', 'speak-stream', 'transcribe-stream', 'relay', 'plugin'])
const REASONING_EFFORTS = new Set(['none', 'false', 'disabled', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'])
const GENERATION_REQUIRED_OPS = new Set(['delete', 'rewind', 'reset', 'branch', 'model', 'compress', 'reasoning', 'workspace', 'edit_policy'])
const DISPLAY_TOGGLE_KEYS = new Set(['display.message_reactions', 'display.in_app_tips', 'display.in_app_tours'])
const DETAIL_SECTIONS = new Set(['thinking', 'tools', 'subagents', 'activity'])
const DETAIL_MODES = new Set(['hidden', 'collapsed', 'expanded'])
const APPROVAL_MODES = new Set(['manual', 'smart', 'off'])
const STATUSBAR_MODES = new Set(['off', 'top', 'bottom'])
const SERVICE_TIERS = new Set(['normal', 'fast', 'auto', 'cold', 'ultrafast', 'priority'])
const BOOL_WORDS = new Map([
  ['1', true],
  ['on', true],
  ['true', true],
  ['yes', true],
  ['0', false],
  ['off', false],
  ['false', false],
  ['no', false],
])
const SECRET_CONFIG_KEY_RE = /(?:^|\.)(?:api_key|apikey|token|access_token|refresh_token|secret|password|passwd|credential|credentials|private_key|auth|env)(?:\.|$)/i
const IMAGE_MIME_BY_EXT = {
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
}
const MEDIA_MIME_BY_EXT = {
  '.mp3': 'audio/mpeg',
  '.wav': 'audio/wav',
  '.m4a': 'audio/mp4',
  '.aac': 'audio/aac',
  '.ogg': 'audio/ogg',
  '.oga': 'audio/ogg',
  '.opus': 'audio/opus',
  '.flac': 'audio/flac',
  '.weba': 'audio/webm',
  '.aiff': 'audio/aiff',
  '.aif': 'audio/aiff',
  '.amr': 'audio/amr',
  '.mp4': 'video/mp4',
  '.m4v': 'video/mp4',
  '.mov': 'video/quicktime',
  '.mkv': 'video/x-matroska',
  '.avi': 'video/x-msvideo',
  '.mpeg': 'video/mpeg',
  '.mpg': 'video/mpeg',
  '.3gp': 'video/3gpp',
  '.wmv': 'video/x-ms-wmv',
  '.flv': 'video/x-flv',
  '.webm': 'video/webm',
}
const BASE64_STRICT_RE = /^[A-Za-z0-9+/]*={0,2}$/
const E_NO_PROJECT = 5062
const E_PROJECT_ARG = 5063
const E_DISPLAY = 5300
const CRON_UPDATABLE_FIELDS = new Set([
  'name',
  'prompt',
  'schedule',
  'deliver',
  'failure_deliver',
  'skills',
  'skill',
  'repeat',
  'enabled',
  'model',
  'provider',
  'base_url',
  'reasoning_effort',
  'pinned',
  'script',
  'monitor_script',
  'monitor_url',
  'interpreter',
  'context_from',
  'enabled_toolsets',
  'attach_to_session',
  'workdir',
  'no_agent',
  'timezone',
  'grace_minutes',
  'catch_up',
  'wrap_response',
])

// Matches hermes_cli/dashboard_auth/public_paths.py (PUBLIC_API_PATHS) plus
// /api/auth/providers from dashboard_auth/middleware.py (_GATE_PUBLIC_PREFIXES).
const PUBLIC_API_PATHS = new Set([
  '/api/health',
  '/api/status',
  '/api/auth/providers',
  '/api/config/defaults',
  '/api/config/schema',
  '/api/model/info',
  '/api/dashboard/themes',
  '/api/dashboard/plugins',
])

const WEBAPP_SIGNED_OUT_STATUS_KEYS = new Set([
  'version',
  'release_date',
  'gateway_running',
  'gateway_state',
  'overall',
  'components',
  'auth_required',
  'auth_providers',
  'auth_flows',
])

// Matches hermes_cli/logs.py (LOG_FILES) at 28e866ada7 (unchanged from c78524ca96).
const KNOWN_LOG_FILES = new Set([
  'agent',
  'errors',
  'gateway',
  'gui',
  'desktop',
  'update',
  'handoff',
  'mcp',
])

// Matches hermes_cli/web_server_config.py (_AUX_TASK_SLOTS) at 28e866ada7 (unchanged from c78524ca96).
const AUX_TASK_SLOTS = [
  'vision',
  'compression',
  'approval',
  'mcp',
  'title_generation',
  'review',
  'voice_chat',
  'triage_specifier',
  'kanban_decomposer',
  'profile_describer',
  'curator',
]

const MIME_TYPES = {
  '.css': 'text/css; charset=utf-8',
  '.gif': 'image/gif',
  '.html': 'text/html; charset=utf-8',
  '.ico': 'image/x-icon',
  '.jpeg': 'image/jpeg',
  '.jpg': 'image/jpeg',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
  '.ttf': 'font/ttf',
  '.txt': 'text/plain; charset=utf-8',
  '.wasm': 'application/wasm',
  '.webp': 'image/webp',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
}

function parseArgs(argv) {
  const opts = {
    port: 0,
    fixture: DEFAULT_FIXTURE,
    token: '',
    serveWebapp: null,
    legacyHistory: false,
    host: '127.0.0.1',
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--port' && i + 1 < argv.length) {
      opts.port = Number(argv[++i])
    } else if (arg === '--fixture' && i + 1 < argv.length) {
      opts.fixture = path.resolve(argv[++i])
    } else if (arg === '--token' && i + 1 < argv.length) {
      opts.token = String(argv[++i])
    } else if (arg === '--ticket-dir' && i + 1 < argv.length) {
      nativeTicketDir = path.resolve(argv[++i])
    } else if (arg === '--serve-webapp' && i + 1 < argv.length) {
      opts.serveWebapp = path.resolve(argv[++i])
    } else if (arg === '--host' && i + 1 < argv.length) {
      opts.host = String(argv[++i])
    } else if (arg === '--bench') {
      bench.on = true
    } else if (arg === '--bench-plain') {
      bench.on = true
      bench.plain = true
    } else if (arg === '--legacy-history') {
      opts.legacyHistory = true
    } else if (arg === '--help' || arg === '-h') {
      console.log(
        'Usage: node tools/mock_gateway.mjs [--port 0] [--fixture <path>] [--token <token>] [--serve-webapp <dist-webapp>] [--host <address>] [--bench | --bench-plain] [--legacy-history]'
      )
      process.exit(0)
    } else {
      throw new Error(`Unknown argument: ${arg}`)
    }
  }
  if (!Number.isInteger(opts.port) || opts.port < 0 || opts.port > 65535) {
    throw new Error(`Invalid --port: ${opts.port}`)
  }
  if (!opts.token) {
    opts.token = crypto.randomBytes(32).toString('base64url')
  }
  return opts
}

function timingSafeEqualStr(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string' || !a || !b) {
    return false
  }
  const ba = Buffer.from(a, 'utf8')
  const bb = Buffer.from(b, 'utf8')
  if (ba.length !== bb.length) {
    return false
  }
  return crypto.timingSafeEqual(ba, bb)
}

function extractHeaderToken(headers) {
  const sessionHeader = headers['x-hermes-session-token']
  if (typeof sessionHeader === 'string' && sessionHeader.trim()) {
    return sessionHeader.trim()
  }
  const auth = headers.authorization
  if (typeof auth === 'string' && auth.startsWith('Bearer ')) {
    return auth.slice(7).trim()
  }
  return ''
}

// `--ticket-dir`: one file per one-use ticket, named after it and holding its
// purpose, stands in for the gateway's own ticket store (SSH tests).
let nativeTicketDir = ''
function spendNativeTicket(ticket, socket) {
  if (!nativeTicketDir || typeof ticket !== 'string' || !/^[\w-]{16,64}$/.test(ticket)) return false
  const file = path.join(nativeTicketDir, ticket)
  try {
    const purpose = fs.readFileSync(file, 'utf8')
    fs.unlinkSync(file)
    return (purpose === 'interactive') === socket
  } catch {
    return false
  }
}

function hasValidToken(headers, expectedToken) {
  return timingSafeEqualStr(extractHeaderToken(headers), expectedToken)
}

function isLoopbackOrigin(origin) {
  if (!origin) return false
  try {
    const u = new URL(origin)
    return (
      (u.protocol === 'http:' || u.protocol === 'https:') &&
      (u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '[::1]')
    )
  } catch {
    return false
  }
}

function applyCors(req, res) {
  const origin = req.headers.origin
  if (origin && isLoopbackOrigin(origin)) {
    res.setHeader('Access-Control-Allow-Origin', origin)
    res.setHeader('Vary', 'Origin')
    res.setHeader('Access-Control-Allow-Credentials', 'true')
    res.setHeader(
      'Access-Control-Allow-Headers',
      'Authorization, Content-Type, X-Hermes-Session-Token, X-Hermes-Window-Ticket, X-Hermes-Background, If-None-Match'
    )
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, PUT, PATCH, DELETE, OPTIONS')
    res.setHeader('Access-Control-Expose-Headers', 'ETag')
  }
}

function sendJson(res, status, payload, extraHeaders = {}) {
  const body = Buffer.from(JSON.stringify(payload), 'utf8')
  res._plainBytes = body.length
  const wire = bench.on && !bench.plain && body.length >= 1024 && res._offersGzip ? zlib.gzipSync(body, { level: 5 }) : null
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': (wire || body).length,
    ...(wire ? { 'Content-Encoding': 'gzip', Vary: 'Accept-Encoding' } : {}),
    ...extraHeaders,
  })
  res.end(wire || body)
}

function sendConditionalJson(req, res, payload) {
  // Private to the meter: the actual representation, including on a validator hit.
  if (bench.traffic && Array.isArray(payload.messages)) res._benchMessages = payload
  if (bench.plain) {
    sendJson(res, 200, payload)
    return
  }
  const body = Buffer.from(JSON.stringify(payload), 'utf8')
  const gzip = body.length >= 1024 && /\bgzip\b/.test(String(req.headers['accept-encoding'] || ''))
  const etag = `"${crypto.createHash('sha256').update(body).digest('hex')}${gzip ? '-gzip' : ''}"`
  const inm = req.headers['if-none-match']
  if (typeof inm === 'string') {
    const hit =
      inm.trim() === '*' ||
      inm
        .split(',')
        .map((t) => t.trim().replace(/^W\//, ''))
        .includes(etag)
    if (hit) {
      if (inm.trim() === '*') delete res._benchMessages // Existence alone proves no cached body.
      res.writeHead(304, { ETag: etag, 'Cache-Control': 'no-cache' })
      res.end()
      return
    }
  }
  const wire = gzip ? zlib.gzipSync(body, { level: 5 }) : body
  res._plainBytes = body.length
  res.writeHead(200, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': wire.length,
    ETag: etag,
    'Cache-Control': 'no-cache',
    ...(gzip ? { 'Content-Encoding': 'gzip', Vary: 'Accept-Encoding' } : {}),
  })
  res.end(wire)
}

function readRawBody(req, limit = MAX_BODY_BYTES) {
  return new Promise((resolve, reject) => {
    const rawLen = req.headers['content-length']
    if (rawLen !== undefined) {
      const declared = Number(rawLen)
      if (!Number.isInteger(declared) || declared < 0) {
        reject(Object.assign(new Error('Invalid Content-Length'), { status: 400 }))
        return
      }
      if (declared > limit) {
        reject(Object.assign(new Error('Payload too large'), { status: 413 }))
        return
      }
    }
    const chunks = []
    let total = 0
    let done = false
    req.on('data', (chunk) => {
      if (done) return
      total += chunk.length
      if (total > limit) {
        done = true
        req.pause()
        reject(Object.assign(new Error('Payload too large'), { status: 413 }))
        return
      }
      chunks.push(chunk)
    })
    req.on('end', () => {
      if (!done) {
        done = true
        resolve(Buffer.concat(chunks))
      }
    })
    req.on('error', (err) => {
      if (!done) {
        done = true
        reject(err)
      }
    })
  })
}

async function readBody(req, limit = MAX_BODY_BYTES) {
  const buf = await readRawBody(req, limit)
  return buf.toString('utf8')
}

function parseMultipartSingleFile(rawBuf, contentType) {
  const m = /boundary=(?:"([^"]+)"|([^;\s]+))/i.exec(String(contentType || ''))
  if (!m) return null
  const boundary = m[1] || m[2]
  const delim = Buffer.from(`--${boundary}`)
  let pos = rawBuf.indexOf(delim)
  while (pos !== -1) {
    pos += delim.length
    if (rawBuf.subarray(pos, pos + 2).equals(Buffer.from('--'))) break
    if (rawBuf.subarray(pos, pos + 2).equals(Buffer.from('\r\n'))) pos += 2
    const headerEnd = rawBuf.indexOf(Buffer.from('\r\n\r\n'), pos)
    if (headerEnd === -1) break
    const headerText = rawBuf.subarray(pos, headerEnd).toString('utf8')
    const dataStart = headerEnd + 4
    const nextDelim = rawBuf.indexOf(delim, dataStart)
    if (nextDelim === -1) break
    let dataEnd = nextDelim
    if (rawBuf.subarray(dataEnd - 2, dataEnd).equals(Buffer.from('\r\n'))) dataEnd -= 2
    if (/filename="/i.test(headerText)) {
      const fnMatch = /filename="([^"]*)"/i.exec(headerText)
      const ctMatch = /^content-type:\s*([^\r\n]+)/im.exec(headerText)
      return {
        filename: fnMatch ? fnMatch[1] : 'attachment',
        mime: ctMatch ? ctMatch[1].trim() : 'application/octet-stream',
        buffer: Buffer.from(rawBuf.subarray(dataStart, dataEnd)),
      }
    }
    pos = nextDelim
  }
  return null
}

function sanitizeUploadName(rawName, fallback = 'attachment.bin') {
  const base = path.posix.basename(String(rawName || '').replace(/\\/g, '/')).replace(/[^A-Za-z0-9._-]/g, '_')
  return base && base !== '.' && base !== '..' ? base : fallback
}

async function readJsonBody(req, limit = MAX_BODY_BYTES) {
  const raw = await readBody(req, limit)
  if (!raw.trim()) return {}
  try {
    return JSON.parse(raw)
  } catch {
    throw Object.assign(new Error('Invalid JSON body'), { status: 400 })
  }
}

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v)
}

function decodePathParam(raw) {
  try {
    return decodeURIComponent(raw)
  } catch {
    throw Object.assign(new Error('Invalid percent-encoding in path'), { status: 400 })
  }
}

function rpcRefusal(reason, extra = {}) {
  return { code: 4001, message: reason, data: { reason, ...extra } }
}

function stableStringify(v) {
  if (v === null || typeof v !== 'object') return JSON.stringify(v)
  if (Array.isArray(v)) return `[${v.map(stableStringify).join(',')}]`
  const keys = Object.keys(v).sort()
  return `{${keys.map((k) => `${JSON.stringify(k)}:${stableStringify(v[k])}`).join(',')}}`
}

function strictBase64DecodedLen(encoded) {
  if (typeof encoded !== 'string') return -1
  if (encoded.length === 0) return 0
  if (encoded.length % 4 !== 0 || !BASE64_STRICT_RE.test(encoded)) return -1
  const pad = encoded.endsWith('==') ? 2 : encoded.endsWith('=') ? 1 : 0
  return (encoded.length / 4) * 3 - pad
}

function sniffImageExt(buf, hintName = '') {
  if (buf.length >= 8 && buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47) return '.png'
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) return '.jpg'
  if (buf.length >= 6 && buf.subarray(0, 4).toString('ascii') === 'GIF8') return '.gif'
  if (
    buf.length >= 12 &&
    buf.subarray(0, 4).toString('ascii') === 'RIFF' &&
    buf.subarray(8, 12).toString('ascii') === 'WEBP'
  ) {
    return '.webp'
  }
  const ext = path.posix.extname(String(hintName || '').toLowerCase())
  return Object.prototype.hasOwnProperty.call(IMAGE_MIME_BY_EXT, ext) ? ext : null
}

function isSilentOrEmptyWav(buf) {
  if (buf.length <= 44) return true
  if (buf.subarray(0, 4).toString('ascii') !== 'RIFF' || buf.subarray(8, 12).toString('ascii') !== 'WAVE') {
    return false
  }
  let offset = 12
  while (offset + 8 <= buf.length) {
    const id = buf.subarray(offset, offset + 4).toString('ascii')
    const size = buf.readUInt32LE(offset + 4)
    const start = offset + 8
    const end = Math.min(buf.length, start + size)
    if (id === 'data') {
      if (size === 0 || end <= start) return true
      for (let i = start; i < end; i += 1) {
        if (buf[i] !== 0) return false
      }
      return true
    }
    offset = start + size + (size & 1)
  }
  return true
}

function viewerHash(viewerId) {
  if (!viewerId) return null
  return crypto.createHash('sha256').update(viewerId, 'utf8').digest('hex').slice(0, 12)
}

function stripProjectProfile(project) {
  const { profile: _p, ...rest } = project
  return rest
}

function parseBoolWord(value) {
  if (typeof value === 'boolean') return value
  if (value === null || value === undefined || typeof value === 'object') return undefined
  return BOOL_WORDS.get(String(value).trim().toLowerCase())
}

function csvParam(value) {
  if (!value) return []
  return String(value)
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
}

// ── Minimal RFC 6455 WebSocket server (zero dependencies) ────────────────────

function encodeWsFrame(opcode, payloadBuf, rsv = 0) {
  const len = payloadBuf.length
  let header
  if (len < 126) {
    header = Buffer.alloc(2)
    header[0] = 0x80 | rsv | opcode
    header[1] = len
  } else if (len < 65536) {
    header = Buffer.alloc(4)
    header[0] = 0x80 | rsv | opcode
    header[1] = 126
    header.writeUInt16BE(len, 2)
  } else {
    header = Buffer.alloc(10)
    header[0] = 0x80 | rsv | opcode
    header[1] = 127
    header.writeBigUInt64BE(BigInt(len), 2)
  }
  return Buffer.concat([header, payloadBuf])
}

class SimpleWsConnection {
  constructor(socket, handlers) {
    this.socket = socket
    this.handlers = handlers
    this.buffer = Buffer.alloc(0)
    this.closed = false
    this.fragments = []
    this.fragmentOpcode = 0

    socket.on('data', (chunk) => this._onData(chunk))
    socket.on('error', () => this._markClosed())
    socket.on('close', () => this._markClosed())
  }

  sendText(text, label = 'text', params) {
    if (this.closed || this.socket.destroyed) return false
    const buf = Buffer.from(text, 'utf8')
    const wire = this.deflate ? encodeWsFrame(0x1, this.deflate.pack(buf), 0x40) : encodeWsFrame(0x1, buf)
    this.socket.write(wire)
    if (bench.traffic) bench.traffic.frame('out', label, buf.length, wire.length, this, params)
    return true
  }

  sendJson(obj) {
    const label = obj.method === 'event' ? obj.params?.type : obj.method || `reply ${this.lastMethod || ''}`
    if (bench.traffic && obj.error) bench.traffic.rpcErrors++
    return this.sendText(JSON.stringify(obj), label, obj.params)
  }

  close(code = 1000, reason = '') {
    if (this.closed) return
    this._markClosed()
    if (this.socket.destroyed) return
    const reasonBuf = Buffer.from(reason, 'utf8').subarray(0, 123)
    const payload = Buffer.alloc(2 + reasonBuf.length)
    payload.writeUInt16BE(code, 0)
    reasonBuf.copy(payload, 2)
    try {
      this.socket.write(encodeWsFrame(0x8, payload))
      this.socket.end()
    } catch {
      this.socket.destroy()
    }
  }

  _markClosed() {
    if (!this.closed) {
      this.closed = true
      this.handlers.onClose?.()
    }
  }

  _onData(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk])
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
        const big = this.buffer.readBigUInt64BE(2)
        if (big > BigInt(4 * 1024 * 1024)) {
          this.close(1009, 'Message too big')
          return
        }
        payloadLen = Number(big)
        offset = 10
      }

      const maskLen = masked ? 4 : 0
      if (this.buffer.length < offset + maskLen + payloadLen) return

      let maskKey = null
      if (masked) {
        maskKey = this.buffer.subarray(offset, offset + 4)
        offset += 4
      }
      let payload = Buffer.from(this.buffer.subarray(offset, offset + payloadLen))
      this.buffer = this.buffer.subarray(offset + payloadLen)

      if (!masked) {
        this.close(1002, 'Client frames must be masked')
        return
      }
      for (let i = 0; i < payload.length; i += 1) {
        payload[i] ^= maskKey[i & 3]
      }
      if (this.deflate && fin && opcode === 0x1 && (b0 & 0x40) !== 0) {
        payload = this.deflate.unpack(payload)
      }

      if (opcode === 0x8) {
        const code = payload.length >= 2 ? payload.readUInt16BE(0) : 1000
        this.close(code)
        return
      }
      if (opcode === 0x9) {
        if (!this.closed && !this.socket.destroyed) {
          this.socket.write(encodeWsFrame(0xa, payload))
        }
        continue
      }
      if (opcode === 0xa) {
        continue
      }
      if (opcode === 0x0) {
        if (!this.fragmentOpcode) {
          this.close(1002, 'Unexpected continuation frame')
          return
        }
        this.fragments.push(payload)
        if (fin) {
          const full = Buffer.concat(this.fragments)
          const op = this.fragmentOpcode
          this.fragments = []
          this.fragmentOpcode = 0
          if (op === 0x1) this.handlers.onText(full.toString('utf8'))
        }
        continue
      }
      if (opcode === 0x1 || opcode === 0x2) {
        if (fin) {
          if (opcode === 0x1) this.handlers.onText(payload.toString('utf8'))
        } else {
          this.fragmentOpcode = opcode
          this.fragments = [payload]
        }
        continue
      }
      this.close(1003, 'Unsupported opcode')
      return
    }
  }
}

function rejectUpgrade(socket, status, message, extraHeaders = {}) {
  const lines = [`HTTP/1.1 ${status} ${message}`, 'Connection: close', 'Content-Type: application/json']
  const body = JSON.stringify({ detail: message })
  lines.push(`Content-Length: ${Buffer.byteLength(body)}`)
  for (const [k, v] of Object.entries(extraHeaders)) {
    lines.push(`${k}: ${v}`)
  }
  socket.write(`${lines.join('\r\n')}\r\n\r\n${body}`)
  socket.destroy()
}

// ── Fixture Store & Query Helpers ────────────────────────────────────────────

class FixtureStore {
  constructor(data) {
    this.meta = data.meta
    this.agents = data.agents
    this.defaultProfile = (this.agents.find((a) => a.is_default) || this.agents[0]).name
    this.agentNames = new Set(this.agents.map((a) => a.name))
    this.displayStatus = data.display_status
    this.projects = data.projects
    this.projectsById = new Map(this.projects.map((p) => [p.id, p]))
    this.routines = data.routines.map((r) => ({ ...r }))
    this.sessions = data.sessions.map((s) => ({ ...s }))
    this.sessionsById = new Map(this.sessions.map((s) => [s.id, s]))
    // Keep one display order for tail, jump and continuation. Rewound rows are not display slots.
    this.messages = new Map(Object.entries(data.messages || {}).map(([sid, rows]) =>
      [sid, rows.filter((m) => m.active == null || m.active || m.compacted)]))
    this.timelineFirstIds = data.timeline_first_ids
    this.liveSessions = data.live_sessions || []
    this.liveWorkRoster = data.live_work_roster || []
    this.pendingApprovals = data.pending_approvals || {}
    this.pendingClarifies = {}
    this.githubPrs = new Map(Object.entries(data.github_prs || {}).map(([k, v]) => [k.toLowerCase(), v]))
    this.linearIssues = new Map(Object.entries(data.linear_issues || {}).map(([k, v]) => [k.toLowerCase(), v]))
    this.models = data.models
    this.files = new Map(Object.entries(data.files || {}))
    this.activeProjectId = null
    this.activeProfile = this.defaultProfile
    this.activeSessionId = null
    this.activeTheme = 'dark'
    this.activeScenario = null
    this.pendingToast = null
    this.uiPreferences = { version: 1, generation: '1', values: {} }
    this.config = {
      model: {
        default: this.models.model,
        provider: this.models.provider,
        reasoning_effort: 'medium',
      },
      dashboard: { theme: 'default', font: 'theme' },
      terminal: { backend: 'local' },
      display: { skin: 'default', timestamps: false, tool_progress: true },
      approvals: { mode: 'manual' },
      stt: { enabled: true },
      voice: { max_recording_seconds: 120, voice_chat_mode: 'default' },
      agent: { daybreak: false },
      busy: 'interrupt',
    }
    this.revisions = new Map()
    this.generations = new Map()
    this.sequences = new Map()
    this.subscriptions = new Map()
    this.createdByRequestId = new Map()
    this.branchByIdempotencyKey = new Map()
    this.mutationReceipts = new Map()
    this.stagedAttachments = new Map()
    this.displayViewerIds = new WeakMap()
    this.fallbackViewerIds = new Set()
    this.displayLeaseHolders = new Map()
    this.activeTurns = new Map()
    this.profileSouls = new Map()
    this.profileUiMetaRevisions = new Map()
    this.profileCapabilities = new Map()
    this.nextSessionSeq = 0
    this.nextAdmissionSeq = 0
    this.nextTurnSeq = 0
    this.nextSubSeq = 0
    this.nextAttachSeq = 0
    this.nextProjectSeq = 0
    this.nextDisplaySeq = 0
    this.readChat = createChatReader(this, data, { rpcRefusal, stableStringify })
    this.chatViews = createChatViews(this, data, rpcRefusal)
  }

  getRevision(sid) {
    return this.revisions.get(sid) || 0
  }

  getGeneration(sid) {
    return this.generations.get(sid) ?? 1
  }

  getSeq(sid) {
    return this.sequences.get(sid) || 0
  }

  nextSeq(sid) {
    const seq = this.getSeq(sid) + 1
    this.sequences.set(sid, seq)
    return seq
  }

  findRoutine(jobId) {
    return this.routines.find((j) => j.id === jobId || j.name === jobId) || null
  }

  clearTurn(sid) {
    const turn = this.activeTurns.get(sid)
    if (!turn) return null
    turn.cancelled = true
    for (const timer of turn.timers) {
      clearTimeout(timer)
    }
    turn.timers.length = 0
    this.activeTurns.delete(sid)
    return turn
  }

  clearAllTurns() {
    for (const sid of [...this.activeTurns.keys()]) {
      this.clearTurn(sid)
    }
  }

  getConfigValue(rawKey) {
    const key = String(rawKey || '').trim()
    if (!key) return undefined
    if (key === 'reasoning') return this.config.model?.reasoning_effort ?? 'medium'
    if (key === 'approvals.mode' || key === 'approval_mode') return this.config.approvals?.mode ?? 'manual'
    if (key === 'busy') return this.config.busy ?? 'interrupt'
    if (key === 'daybreak' || key === 'agent.daybreak') return Boolean(this.config.agent?.daybreak)
    if (key === 'theme') return this.config.display?.tui_theme ?? this.config.dashboard?.theme ?? 'default'
    let cur = this.config
    for (const part of key.split('.')) {
      if (!cur || typeof cur !== 'object' || !Object.prototype.hasOwnProperty.call(cur, part)) {
        return undefined
      }
      cur = cur[part]
    }
    return cur
  }

  findSession(rawSid) {
    const raw = String(rawSid || '').trim()
    if (!raw) return null
    const stripped = raw.replace(/^rt:/, '')
    return this.sessionsById.get(raw) || this.sessionsById.get(stripped) || null
  }

  deleteSession(sid) {
    this.clearTurn(sid)
    this.sessions = this.sessions.filter((s) => s.id !== sid)
    this.sessionsById.delete(sid)
    this.messages.delete(sid)
    this.revisions.delete(sid)
    this.generations.delete(sid)
    this.sequences.delete(sid)
    this.subscriptions.delete(sid)
    this.stagedAttachments.delete(sid)
    this.liveSessions = this.liveSessions.filter((s) => s.id !== sid)
    delete this.pendingApprovals[sid]
    delete this.pendingClarifies[sid]
    for (const [reqKey, mappedSid] of this.createdByRequestId.entries()) {
      if (mappedSid === sid) this.createdByRequestId.delete(reqKey)
    }
    for (const [idemKey, mappedSid] of this.branchByIdempotencyKey.entries()) {
      if (mappedSid === sid) this.branchByIdempotencyKey.delete(idemKey)
    }
    if (this.activeSessionId === sid) this.activeSessionId = null
  }

  branchSession(parentRow, { title = null, throughMessageId = null, count = null, source = null, cwd = null } = {}) {
    const srcMsgs = structuredClone(this.getMessages(parentRow.id) || [])
    let endIdx = srcMsgs.length
    if (throughMessageId !== null && throughMessageId !== undefined) {
      const idx = srcMsgs.findIndex((m) => (m.row_id ?? m.id) === throughMessageId)
      if (idx === -1) {
        throw rpcRefusal('invalid_params', { field: 'through_message_id' })
      }
      endIdx = idx + 1
      if (srcMsgs[idx]?.role === 'assistant') {
        while (endIdx < srcMsgs.length && srcMsgs[endIdx]?.role === 'tool') {
          endIdx += 1
        }
      }
    } else if (Number.isInteger(count) && count > 0) {
      endIdx = Math.min(srcMsgs.length, count)
    }
    const childId = `chat-live-${String(++this.nextSessionSeq).padStart(4, '0')}`
    const nowSec = this.meta.reference_epoch_s + this.nextSessionSeq
    const copied = srcMsgs.slice(0, endIdx).map((m, i) => ({
      ...m,
      id: (m.id ?? i + 1),
      row_id: (m.row_id ?? m.id ?? i + 1),
      session_id: childId,
    }))
    const lastMsg = copied.length > 0 ? copied[copied.length - 1] : null
    const preview =
      lastMsg && typeof lastMsg.content === 'string' ? lastMsg.content : (parentRow.preview || '')
    const child = {
      ...structuredClone(parentRow),
      id: childId,
      title: typeof title === 'string' && title.trim() ? title.trim() : (parentRow.title || ''),
      preview,
      source: typeof source === 'string' && source.trim() ? source.trim() : (parentRow.source || 'gui'),
      cwd: typeof cwd === 'string' && cwd.trim() ? cwd.trim() : (parentRow.cwd || '/srv/workspaces/home'),
      started_at: nowSec,
      last_active: nowSec,
      ended_at: null,
      message_count: copied.length,
      archived: false,
      hidden: false,
      pinned: false,
      unread: false,
      is_active: true,
      parent_session_id: parentRow.id,
      _branched_from: parentRow.id,
      _lineage_root_id: parentRow._lineage_root_id || parentRow.id,
    }
    this.sessions.unshift(child)
    this.sessionsById.set(childId, child)
    this.messages.set(childId, copied)
    this.revisions.set(childId, 0)
    this.generations.set(childId, 1)
    return child
  }

  getViewerIdsForConn(conn) {
    if (!conn || typeof conn !== 'object') return this.fallbackViewerIds
    let set = this.displayViewerIds.get(conn)
    if (!set) {
      set = new Set()
      this.displayViewerIds.set(conn, set)
    }
    return set
  }

  projectsPayload(profile) {
    return {
      projects: this.projects.filter((pr) => pr.profile === profile).map(stripProjectProfile),
      active_id: this.activeProjectId,
    }
  }

  resolveProfile(raw, { allowAll = false } = {}) {
    const trimmed = String(raw ?? '').trim()
    if (!trimmed || trimmed === 'current' || trimmed === 'default') {
      return this.defaultProfile
    }
    if (allowAll && trimmed === 'all') {
      return 'all'
    }
    return trimmed
  }

  hasProfile(name) {
    return this.agentNames.has(name)
  }

  isDelegatedSubagent(row) {
    return row.source === 'subagent' || row.is_internal_child === true
  }

  isActiveVisible(row) {
    return !row.archived && !row.hidden && !this.isDelegatedSubagent(row)
  }

  recency(row) {
    return Number(row.last_active ?? row.started_at ?? 0)
  }

  pinnedWindow(rows, offset, limit) {
    const window = rows.slice(offset, offset + limit)
    const seen = new Set(window.map((r) => r.id))
    for (const row of rows) {
      if (row.pinned && !seen.has(row.id)) {
        seen.add(row.id)
        window.push(row)
      }
    }
    return window
  }

  filterSessions({
    profile = 'all',
    archived = 'exclude',
    minMessages = 0,
    source = null,
    sources = [],
    excludeSources = [],
    includeHidden = false,
    includeSubagents = false,
    excludePinned = false,
    cwdPrefix = null,
    search = '',
    order = 'recent',
  }) {
    const wantSources = source ? [source] : sources
    const excludeSet = new Set(excludeSources)
    const needle = String(search || '').trim().toLowerCase()
    const explicitSubagent = includeSubagents || wantSources.includes('subagent')

    const matched = []
    for (const row of this.sessions) {
      if (profile !== 'all' && row.profile !== profile) continue
      if (!includeHidden && row.hidden) continue
      if (!explicitSubagent && this.isDelegatedSubagent(row)) continue
      if (archived === 'exclude' && row.archived) continue
      if (archived === 'only' && !row.archived) continue
      if (excludePinned && row.pinned) continue
      if ((row.message_count ?? 0) < minMessages) continue
      if (wantSources.length > 0 && !wantSources.includes(row.source)) continue
      if (excludeSet.has(row.source)) continue
      if (cwdPrefix && !(row.cwd || '').startsWith(cwdPrefix)) continue
      if (needle) {
        const hay = `${row.id} ${row.title || ''} ${row.preview || ''} ${row.profile || ''}`.toLowerCase()
        if (!hay.includes(needle)) continue
      }
      matched.push(row)
    }

    matched.sort((a, b) => {
      const ka = order === 'created' ? Number(a.started_at || 0) : this.recency(a)
      const kb = order === 'created' ? Number(b.started_at || 0) : this.recency(b)
      if (kb !== ka) return kb - ka
      return a.id.localeCompare(b.id)
    })
    return matched
  }

  profileTotals(rows) {
    const totals = {}
    for (const row of rows) {
      totals[row.profile] = (totals[row.profile] || 0) + 1
    }
    return totals
  }

  usageTotalsFor(profile) {
    let tokens = 0
    let cost = 0
    for (const row of this.sessions) {
      if (row.profile !== profile) continue
      tokens += (row.input_tokens || 0) + (row.output_tokens || 0)
      cost += row.actual_cost_usd || 0
    }
    const activeCount = this.filterSessions({
      profile,
      archived: 'exclude',
      minMessages: 1,
      excludeSources: ['cron'],
    }).length
    return { tokens, cost_usd: Number(cost.toFixed(6)), sessions: activeCount }
  }

  getMessages(sid) {
    if (this.messages.has(sid)) {
      return this.messages.get(sid)
    }
    const row = this.sessionsById.get(sid)
    if (!row) return null
    const baseId = 100000 + Math.abs(crypto.createHash('sha1').update(sid).digest().readInt32BE(0)) % 900000
    return [
      {
        id: baseId,
        row_id: baseId,
        session_id: sid,
        role: 'user',
        content: `Open discussion: ${row.title || sid}`,
        timestamp: row.started_at,
      },
      {
        id: baseId + 1,
        row_id: baseId + 1,
        session_id: sid,
        role: 'assistant',
        content: row.preview || `Synthetic reply for ${row.title || sid}.`,
        timestamp: row.last_active || row.started_at,
      },
    ]
  }

  buildProjectTreeNode(project, options) {
    const rows = this.filterSessions({
      profile: project.profile,
      archived: 'exclude',
      minMessages: 1,
      excludeSources: ['cron'],
    }).filter((r) => r.project_id === project.id)

    const { sessions, ...projection } = projectPage(project, rows, options)
    const totalTokens = rows.reduce((sum, r) => sum + (r.input_tokens || 0) + (r.output_tokens || 0), 0)
    const totalCostUsd = Number(rows.reduce((sum, r) => sum + (r.actual_cost_usd || 0), 0).toFixed(6))

    return {
      id: project.id,
      label: project.name,
      path: project.primary_path,
      color: project.color,
      icon: project.icon,
      isAuto: false,
      isNoProject: false,
      sessionCount: rows.length,
      lastActive: rows.length > 0 ? this.recency(rows[0]) : project.created_at,
      totalTokens,
      totalCostUsd,
      repos: [
        {
          id: `repo:${project.primary_path}`,
          label: project.name,
          path: project.primary_path,
          sessionCount: rows.length,
          groups: [
            {
              id: `lane:${project.primary_path}:main`,
              label: 'main',
              path: project.primary_path,
              isMain: true,
              isKanban: false,
              isGit: true,
              sessions,
              sessionCount: rows.length,
            },
          ],
        },
      ],
      ...projection,
      mergeKey: project.primary_path,
    }
  }

  buildProjectTree(profile, options) {
    const matching = this.projects.filter((p) => !p.archived && (profile === 'all' || p.profile === profile))
    const nodes = matching.map((p) => this.buildProjectTreeNode(p, options))
    const scopedSessionIds = nodes.flatMap((n) => n.sessionIds)
    return {
      projects: nodes,
      active_id: profile === 'all' ? null : this.activeProjectId,
      scoped_session_ids: scopedSessionIds,
    }
  }
}

// Overview pages carry previews; drilling in hydrates only the requested lane rows.
function projectPage(project, rows, { previewLimit = 3, limit, cursor, pinnedIds, hydrate = false } = {}) {
  if (limit == null && cursor == null) {
    return {
      sessions: hydrate || !bench.on ? rows : [],
      previewSessions: hydrate ? [] : rows.slice(0, previewLimit),
      sessionIds: rows.map((r) => r.id),
    }
  }

  // Resume strictly after the last (activity, id), even if a newer chat or the anchor was removed.
  const size = Math.max(1, Math.min(200, Number.isInteger(limit) ? limit : 25))
  const activity = (r) => Number(r.last_active || r.started_at || 0)
  const compare = (a, b) => activity(b) - activity(a) || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0)
  rows.sort(compare)
  let eligible = rows
  if (cursor != null) {
    let anchor
    try {
      if (typeof cursor === 'string') anchor = JSON.parse(Buffer.from(cursor, 'base64url').toString())
    } catch {
      throw { code: E_PROJECT_ARG, message: 'invalid cursor encoding' }
    }
    if (anchor?.profile !== project.profile || anchor?.project_id !== project.id ||
        !Number.isFinite(anchor.last_active) || typeof anchor.id !== 'string' || !anchor.id) {
      throw { code: E_PROJECT_ARG, message: 'invalid cursor for project' }
    }
    eligible = rows.filter((r) => compare(r, anchor) > 0)
  }
  const page = eligible.slice(0, size)
  const hasMore = eligible.length > size
  const last = page.at(-1)
  const nextCursor = hasMore ? Buffer.from(JSON.stringify({
    profile: project.profile, project_id: project.id, last_active: activity(last), id: last.id,
  })).toString('base64url') : null
  const pins = new Set(Array.isArray(pinnedIds) ? pinnedIds.filter((id) => typeof id === 'string' && id) : [])
  const shelfSessions = cursor != null ? [] : rows.slice(size).filter((r) =>
    r.pinned || r.is_active || pins.has(r.id) || pins.has(r._lineage_root_id) ||
    (Array.isArray(r._lineage_ids) && r._lineage_ids.some((id) => pins.has(id))))
  return {
    sessions: hydrate ? page : [],
    previewSessions: hydrate ? [] : page,
    sessionIds: [...page, ...shelfSessions].map((r) => r.id),
    hasMore, nextCursor, shelfSessions,
  }
}

// ── Ticket Manager (single-use, 30 s TTL) ────────────────────────────────────

class TicketStore {
  constructor() {
    this.socketTickets = new Map()
    this.windowTickets = new Map()
  }

  _digest(raw) {
    return crypto.createHash('sha256').update(raw, 'utf8').digest('hex')
  }

  _prune(map, now) {
    for (const [key, entry] of map.entries()) {
      if (entry.expiresAt <= now) map.delete(key)
    }
  }

  mintSocket(socketName, profile) {
    const now = Date.now()
    this._prune(this.socketTickets, now)
    const ticket = crypto.randomBytes(32).toString('base64url')
    this.socketTickets.set(this._digest(ticket), {
      socket: socketName,
      profile,
      expiresAt: now + TICKET_TTL_SECONDS * 1000,
    })
    return { ticket, ttl_seconds: TICKET_TTL_SECONDS }
  }

  consumeSocket(ticket, expectedSocket) {
    if (typeof ticket !== 'string' || !ticket) return null
    const key = this._digest(ticket)
    const entry = this.socketTickets.get(key)
    if (!entry) return null
    this.socketTickets.delete(key)
    if (entry.expiresAt <= Date.now()) return null
    if (entry.socket !== expectedSocket) return null
    return entry
  }

  mintWindow(ttlSeconds = 300) {
    const now = Date.now()
    this._prune(this.windowTickets, now)
    // Match _LAUNCH_SCRIPT regex /^[A-Za-z0-9_-]{43}$/ (32 bytes base64url = 43 chars).
    const ticket = crypto.randomBytes(32).toString('base64url')
    this.windowTickets.set(this._digest(ticket), { expiresAt: now + ttlSeconds * 1000 })
    return ticket
  }

  consumeWindow(ticket) {
    if (typeof ticket !== 'string' || !ticket) return false
    const key = this._digest(ticket)
    const entry = this.windowTickets.get(key)
    if (!entry) return false
    this.windowTickets.delete(key)
    return entry.expiresAt > Date.now()
  }
}

// ── Server Factory ───────────────────────────────────────────────────────────

function buildStatusPayload(store, verified, authRequired = false) {
  const host = store.meta.host
  const base = {
    version: host.version,
    release_date: host.release_date,
    import_keep_host: 1,
    config_version: 1,
    latest_config_version: 1,
    can_update_hermes: false,
    gateway_running: true,
    gateway_state: 'running',
    gateway_platforms: {},
    gateway_exit_reason: null,
    gateway_updated_at: store.meta.reference_timestamp,
    gateway_heartbeat_stale_s: null,
    gateway_shared_with: store.agents.map((a) => a.name),
    active_agents: store.liveSessions.length,
    gateway_busy: store.liveSessions.length > 0,
    gateway_drainable: true,
    restart_drain_timeout: 30,
    active_sessions: store.liveSessions.length,
    auth_required: authRequired,
    auth_providers: ['nous'],
    auth_flows: ['cookie', 'native_pkce'],
    peer_access: 0,
    nous_session_valid: 'valid',
    install_id: host.install_id,
    config_unset: [],
    overall: 'ok',
    components: {
      gateway: { status: 'ok', state: 'running' },
      dashboard: { status: 'ok' },
      storage: { status: 'ok' },
      platforms: { status: 'ok', configured: 0, connected: 0 },
    },
    profiles: store.agents.map((a) => a.name),
    parked_profiles: [],
    isolated_profile: null,
    gateway_mode: 'multiple',
    multiplex_standalone_reason: null,
  }
  if (!verified && authRequired) {
    return Object.fromEntries(Object.entries(base).filter(([k]) => WEBAPP_SIGNED_OUT_STATUS_KEYS.has(k)))
  }
  if (verified) {
    base.config_file_tooling = true
    base.real_browser_profile = false
    base.fs_rename = false
    base.hostname = host.hostname
  }
  return base
}

function buildRpcSessionSnapshot(store, row, viewer) {
  const msgs = store.getMessages(row.id) || []
  const live = store.liveSessions.find((s) => s.id === row.id)
  const activeTurn = store.activeTurns.get(row.id)
  const project = row.project_id ? store.projectsById.get(row.project_id) : null
  const pendingApproval = store.pendingApprovals[row.id] || null
  const pendingClarify = store.pendingClarifies[row.id] || null
  const runtimeId = `rt:${row.id}`
  const revision = store.getRevision(row.id)
  const generation = store.getGeneration(row.id)
  const lastSequence = store.getSeq(row.id)
  const subscriptionId = viewer && store.chatViews.attach(row, viewer.profile, viewer.conn, runtimeId)
  const openRequests = []
  const prompts = []
  if (pendingApproval) {
    const promptId = String(pendingApproval.prompt_id ?? pendingApproval.request_id ?? '').trim()
    if (promptId) {
      let choices
      if (Array.isArray(pendingApproval.choices) && pendingApproval.choices.length > 0) {
        choices = pendingApproval.choices
      } else if (pendingApproval.edit !== undefined && pendingApproval.edit !== null) {
        choices = ['once', 'deny']
      } else {
        choices = ['once']
        if (pendingApproval.allow_session !== false && pendingApproval.smart_denied !== true) {
          choices.push('session')
        }
        if (pendingApproval.allow_permanent !== false && pendingApproval.smart_denied !== true) {
          choices.push('always')
        }
        choices.push('deny')
      }
      const restApproval = { ...pendingApproval }
      delete restApproval.request_id
      delete restApproval.risk
      delete restApproval.tool_name
      delete restApproval.allow_session
      delete restApproval.allow_permanent
      delete restApproval.smart_denied
      delete restApproval.pattern_key
      delete restApproval.pattern_keys
      prompts.push({
        ...restApproval,
        prompt_id: promptId,
        kind: 'approval',
        execution_generation: generation,
        command: pendingApproval.command ?? '',
        description: pendingApproval.description ?? '',
        choices,
      })
    }
  }
  if (pendingClarify) {
    openRequests.push({
      id: pendingClarify.request_id,
      method: 'clarify',
      params: { session_id: runtimeId, questions: pendingClarify.questions },
    })
    prompts.push({
      prompt_id: pendingClarify.request_id,
      kind: 'clarify',
      execution_generation: generation,
      questions: pendingClarify.questions,
    })
  }
  const isRunning = Boolean(activeTurn && !activeTurn.cancelled) || Boolean(live?.running) || Boolean(pendingClarify?.running)
  return {
    session_id: runtimeId,
    stored_session_id: row.id,
    resumed: row.id,
    session_key: row.id,
    authority_epoch: 1,
    replay_epoch: REPLAY_EPOCH,
    last_sequence: lastSequence,
    subscription_id: subscriptionId,
    revision,
    execution_generation: generation,
    pending: [],
    message_count: msgs.length,
    messages: msgs.map((m) => ({
      ...m,
      text: typeof m.content === 'string' ? m.content : undefined,
      row_id: m.row_id ?? m.id,
    })),
    running: isRunning,
    status: pendingClarify ? 'waiting' : (activeTurn && !activeTurn.cancelled ? 'working' : (live?.status ?? 'idle')),
    started_at: row.started_at,
    turn_started_at: live?.turn_started_at ?? (pendingClarify ? store.meta.reference_epoch_s - 15 : null),
    pending_approval: pendingApproval,
    open_requests: openRequests,
    ...(prompts.length > 0 ? { prompts } : {}),
    info: {
      model: row.model || store.models.model,
      provider: row.provider || store.models.provider,
      reasoning_effort: row.reasoning_effort || 'medium',
      reasoning_effort_wire: row.reasoning_effort || 'medium',
      service_tier: row.service_tier || '',
      fast: Boolean(row.fast),
      yolo: Boolean(row.yolo),
      approval_mode: row.approval_mode || store.config.approvals?.mode || 'manual',
      archived: Boolean(row.archived),
      tools: {},
      skills: {},
      cwd: row.cwd || '/srv/workspaces/home',
      branch: row.git_branch || null,
      project: project
        ? { id: project.id, slug: project.slug, name: project.name, primary_path: project.primary_path }
        : null,
      terminal_backend: 'local',
      personality: 'default',
      running: isRunning,
      turn_started_at: live?.turn_started_at ?? (pendingClarify ? store.meta.reference_epoch_s - 15 : null),
      title: row.title || '',
      stored_session_id: row.id,
      desktop_contract: DESKTOP_BACKEND_CONTRACT,
      desktop_protocol: GATEWAY_WS_PROTOCOL,
      version: store.meta.host.version,
      release_date: store.meta.host.release_date,
      profile_name: row.profile,
      mcp_servers: [],
      usage: {
        model: row.model || store.models.model,
        input: row.input_tokens || 0,
        output: row.output_tokens || 0,
        total: (row.input_tokens || 0) + (row.output_tokens || 0),
        calls: Math.max(1, Math.floor((row.message_count || 2) / 2)),
        context_used: row.input_tokens || 0,
        context_max: 200000,
        context_percent: Math.min(100, Math.round(((row.input_tokens || 0) / 200000) * 100)),
        cost_usd: row.actual_cost_usd || 0,
      },
    },
  }
}

function sendSessionEvent(store, storedId, type, payload, extra = {}) {
  const params = {
    type,
    seq: store.nextSeq(storedId),
    replay_epoch: REPLAY_EPOCH,
    execution_generation: extra.generation ?? store.getGeneration(storedId),
    payload,
  }
  if (extra.admissionId) params.admission_id = extra.admissionId
  store.chatViews.publish(storedId, params, extra)
}

function sendGlobalEvent(conn, type, payload) {
  if (!conn || conn.closed) return
  conn.sendJson({ jsonrpc: '2.0', method: 'event', params: { type, payload } })
}

// 519585b: tui_gateway/contracts/canonical.py:86-116, gateway/session_mutations.py:21-28,
// gateway/session_controls.py:1068-1089, persistence/authority/runtime.py:44-85,360-455,
// persistence/sqlite/authority/{_mutation.py,_mutation_publish.py,_runtime_picks.py,_runtime_retirement.py}.
function handleSessionMutate(store, p, { afterSend }) {
  const allowedTop = new Set([
    'session_id',
    'request_id',
    'expected_revision',
    'operation',
    'payload',
    'expected_generation',
    'profile',
  ])
  for (const k of Object.keys(p)) {
    if (!allowedTop.has(k)) throw rpcRefusal('invalid_params', { field: k })
  }
  const rawSid = typeof p.session_id === 'string' ? p.session_id.trim() : ''
  const requestId = typeof p.request_id === 'string' ? p.request_id.trim() : ''
  const expectedRev = p.expected_revision
  const operation = p.operation
  const payload = p.payload
  const expectedGen = p.expected_generation === undefined ? null : p.expected_generation
  if (!rawSid || !requestId || typeof operation !== 'string' || !isPlainObject(payload)) {
    throw rpcRefusal('invalid_params')
  }
  if (!Number.isInteger(expectedRev) || expectedRev < 0) {
    throw rpcRefusal('invalid_params', { field: 'expected_revision' })
  }
  if (expectedGen !== null && (!Number.isInteger(expectedGen) || expectedGen < 0)) {
    throw rpcRefusal('invalid_params', { field: 'expected_generation' })
  }

  const sid = rawSid.replace(/^rt:/, '')
  const receiptKey = `${sid}:${requestId}`
  const digest = stableStringify({
    operation,
    payload,
    expected_revision: expectedRev,
    ...(expectedGen !== null ? { expected_generation: expectedGen } : {}),
  })
  const existingReceipt = store.mutationReceipts.get(receiptKey)
  if (existingReceipt) {
    if (existingReceipt.digest === digest) {
      return structuredClone(existingReceipt.result)
    }
    throw rpcRefusal('admission_conflict', { field: 'request_id' })
  }

  const row = store.findSession(rawSid)
  if (!row) {
    throw rpcRefusal('not_found')
  }
  if (GENERATION_REQUIRED_OPS.has(operation) && expectedGen === null) {
    throw rpcRefusal('invalid_params', { field: 'expected_generation' })
  }
  const currentRev = store.getRevision(row.id)
  const currentGen = store.getGeneration(row.id)
  if (expectedRev !== currentRev) {
    throw rpcRefusal('revision_conflict', { revision: currentRev, execution_generation: currentGen })
  }
  if (expectedGen !== null && expectedGen !== currentGen) {
    throw rpcRefusal('stale_generation', { revision: currentRev, execution_generation: currentGen })
  }

  const isBusy = () => {
    const turn = store.activeTurns.get(row.id)
    return Boolean(turn && !turn.cancelled)
  }
  const checkKeys = (allowed) => {
    for (const k of Object.keys(payload)) {
      if (!allowed.has(k)) throw rpcRefusal('invalid_params', { field: k })
    }
  }

  let bumpGen = false
  let projection = {}

  switch (operation) {
    case 'model': {
      checkKeys(new Set(['model', 'provider', 'confirm', 'reasoning']))
      if (typeof payload.model !== 'string' || !payload.model.trim()) {
        throw rpcRefusal('invalid_params', { field: 'model' })
      }
      for (const [k, v] of Object.entries(payload)) {
        if (typeof v !== 'string' || !v.trim()) throw rpcRefusal('invalid_params', { field: k })
      }
      if (payload.reasoning !== undefined && !REASONING_EFFORTS.has(payload.reasoning.trim().toLowerCase())) {
        throw rpcRefusal('invalid_params', { field: 'reasoning' })
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      row.model = payload.model.trim()
      if (payload.provider !== undefined) row.provider = payload.provider.trim()
      if (payload.reasoning !== undefined) row.reasoning_effort = payload.reasoning.trim().toLowerCase()
      bumpGen = true
      projection = {
        model: row.model,
        provider: row.provider || store.models.provider,
        ...(payload.reasoning !== undefined ? { effort: row.reasoning_effort } : {}),
      }
      break
    }

    case 'reasoning': {
      // Canonical `effort` (runtime.py:372) plus Wings `effort.rs:305,323` `fast`/`service_tier` toggles.
      checkKeys(new Set(['effort', 'fast', 'service_tier']))
      if (Object.keys(payload).length === 0) throw rpcRefusal('invalid_params')
      let nextEffort
      if (Object.prototype.hasOwnProperty.call(payload, 'effort')) {
        const eff = payload.effort
        if (eff !== null && (typeof eff !== 'string' || !REASONING_EFFORTS.has(eff.trim().toLowerCase()))) {
          throw rpcRefusal('invalid_params', { field: 'effort' })
        }
        nextEffort = eff === null ? 'medium' : eff.trim().toLowerCase()
      }
      if (Object.prototype.hasOwnProperty.call(payload, 'fast') && typeof payload.fast !== 'boolean') {
        throw rpcRefusal('invalid_params', { field: 'fast' })
      }
      let nextTier
      if (Object.prototype.hasOwnProperty.call(payload, 'service_tier')) {
        if (typeof payload.service_tier !== 'string') throw rpcRefusal('invalid_params', { field: 'service_tier' })
        const tier = payload.service_tier.trim().toLowerCase()
        if (tier && !SERVICE_TIERS.has(tier)) throw rpcRefusal('invalid_params', { field: 'service_tier' })
        nextTier = tier === 'normal' ? '' : tier
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      if (nextEffort !== undefined) row.reasoning_effort = nextEffort
      if (Object.prototype.hasOwnProperty.call(payload, 'fast')) {
        row.fast = payload.fast
        if (payload.fast && row.service_tier === 'ultrafast') row.service_tier = ''
      }
      if (nextTier !== undefined) row.service_tier = nextTier
      bumpGen = true
      const reportedEffort =
        Object.prototype.hasOwnProperty.call(payload, 'effort') && payload.effort === null
          ? null
          : (row.reasoning_effort || 'medium')
      projection = {
        effort: reportedEffort,
        ...(Object.prototype.hasOwnProperty.call(payload, 'fast') ? { fast: Boolean(row.fast) } : {}),
        ...(Object.prototype.hasOwnProperty.call(payload, 'service_tier') ? { service_tier: row.service_tier || '' } : {}),
      }
      break
    }

    case 'workspace': {
      checkKeys(new Set(['cwd']))
      if (typeof payload.cwd !== 'string' || !payload.cwd.trim()) {
        throw rpcRefusal('invalid_params', { field: 'cwd' })
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      row.cwd = payload.cwd.trim()
      bumpGen = true
      projection = { cwd: row.cwd, branch: row.git_branch || null, git_repo_root: row.git_repo_root || null }
      break
    }

    case 'edit_policy': {
      checkKeys(new Set(['policy']))
      if (typeof payload.policy !== 'string' || !['ask', 'workspace_session', 'session'].includes(payload.policy)) {
        throw rpcRefusal('invalid_params', { field: 'policy' })
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      row.edit_approval_policy = payload.policy
      bumpGen = true
      projection = { edit_approval_policy: payload.policy }
      break
    }

    case 'rename': {
      checkKeys(new Set(['title', 'voice_chat']))
      if (typeof payload.title !== 'string') throw rpcRefusal('invalid_params', { field: 'title' })
      if (Object.prototype.hasOwnProperty.call(payload, 'voice_chat')) {
        if (payload.voice_chat !== true || !payload.title.trim()) {
          throw rpcRefusal('invalid_params', { field: 'voice_chat' })
        }
      }
      row.title = payload.title.trim()
      projection = { title: row.title }
      break
    }

    case 'archive': {
      checkKeys(new Set(['archived']))
      if (typeof payload.archived !== 'boolean') throw rpcRefusal('invalid_params', { field: 'archived' })
      row.archived = payload.archived
      projection = { archived: row.archived }
      break
    }

    case 'sidebar': {
      checkKeys(new Set(['title', 'archived', 'hidden', 'pinned', 'unread', 'project_membership']))
      if (Object.keys(payload).length === 0) throw rpcRefusal('invalid_params')
      for (const key of ['archived', 'hidden', 'pinned', 'unread']) {
        if (Object.prototype.hasOwnProperty.call(payload, key) && typeof payload[key] !== 'boolean') {
          throw rpcRefusal('invalid_params', { field: key })
        }
      }
      if (Object.prototype.hasOwnProperty.call(payload, 'title') && typeof payload.title !== 'string') {
        throw rpcRefusal('invalid_params', { field: 'title' })
      }
      let membershipWire = null
      let nextProjectId
      if (Object.prototype.hasOwnProperty.call(payload, 'project_membership')) {
        const pm = payload.project_membership
        if (!isPlainObject(pm)) throw rpcRefusal('invalid_params', { field: 'project_membership' })
        if (pm.state === 'assigned') {
          if (
            Object.keys(pm).length !== 2 ||
            typeof pm.project_id !== 'string' ||
            !pm.project_id.trim() ||
            pm.project_id.length > 256
          ) {
            throw rpcRefusal('invalid_params', { field: 'project_membership' })
          }
          const proj = store.projectsById.get(pm.project_id)
          if (!proj || proj.archived) {
            throw rpcRefusal('invalid_project', {
              field: 'project_id',
              detail: `unknown or archived project: ${pm.project_id}`,
            })
          }
          membershipWire = { state: 'assigned', project_id: pm.project_id }
          nextProjectId = pm.project_id
        } else if (pm.state === 'detached' || pm.state === 'auto') {
          if (Object.keys(pm).length !== 1) throw rpcRefusal('invalid_params', { field: 'project_membership' })
          membershipWire = { state: pm.state }
          nextProjectId = pm.state === 'detached' ? '' : null
        } else {
          throw rpcRefusal('invalid_params', { field: 'project_membership' })
        }
      }
      for (const key of ['title', 'archived', 'hidden', 'pinned', 'unread']) {
        if (Object.prototype.hasOwnProperty.call(payload, key)) {
          row[key] = key === 'title' ? payload[key].trim() : payload[key]
          projection[key] = row[key]
        }
      }
      if (membershipWire) {
        row.project_id = nextProjectId
        projection.project_membership = membershipWire
        projection.project_id = nextProjectId
      }
      break
    }

    case 'branch': {
      checkKeys(new Set(['title', 'through_message_id', 'mcp_servers', 'count']))
      if (payload.title !== undefined && typeof payload.title !== 'string') {
        throw rpcRefusal('invalid_params', { field: 'title' })
      }
      if (
        payload.through_message_id !== undefined &&
        (!Number.isInteger(payload.through_message_id) || payload.through_message_id <= 0)
      ) {
        throw rpcRefusal('invalid_params', { field: 'through_message_id' })
      }
      if (payload.count !== undefined && (!Number.isInteger(payload.count) || payload.count <= 0)) {
        throw rpcRefusal('invalid_params', { field: 'count' })
      }
      if (payload.mcp_servers !== undefined) {
        if (
          !isPlainObject(payload.mcp_servers) ||
          Object.keys(payload.mcp_servers).length !== 1 ||
          typeof payload.mcp_servers.fingerprint !== 'string'
        ) {
          throw rpcRefusal('invalid_params', { field: 'mcp_servers' })
        }
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      const child = store.branchSession(row, {
        title: payload.title ?? null,
        throughMessageId: payload.through_message_id ?? null,
        count: payload.count ?? null,
      })
      projection = { branched_session_id: child.id, copied_messages: child.message_count }
      break
    }

    case 'compress': {
      checkKeys(new Set(['focus', 'preview', 'partial', 'keep_last']))
      if (payload.focus !== undefined && typeof payload.focus !== 'string') {
        throw rpcRefusal('invalid_params', { field: 'focus' })
      }
      if (payload.preview !== undefined && typeof payload.preview !== 'boolean') {
        throw rpcRefusal('invalid_params', { field: 'preview' })
      }
      if (payload.partial !== undefined && typeof payload.partial !== 'boolean') {
        throw rpcRefusal('invalid_params', { field: 'partial' })
      }
      if (payload.keep_last !== undefined) {
        if (!Number.isInteger(payload.keep_last) || payload.keep_last < 1 || payload.partial !== true) {
          throw rpcRefusal('invalid_params', { field: 'keep_last' })
        }
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      const msgs = structuredClone(store.getMessages(row.id) || [])
      if (payload.preview === true) {
        return {
          session_id: rawSid,
          operation: 'compress',
          status: 'preview',
          message_count: msgs.length,
          lines: ['Preview: synthetic compression would summarize older turns.'],
        }
      }
      if (msgs.length <= 1) {
        return {
          session_id: rawSid,
          operation: 'compress',
          status: 'noop',
          message_count: msgs.length,
        }
      }
      const keepLast = payload.partial && payload.keep_last ? Math.min(payload.keep_last, msgs.length - 1) : 1
      const dropped = msgs.length - keepLast
      const nextId = msgs.reduce((m, item) => Math.max(m, Number(item.id || item.row_id || 0)), 950000) + 1
      const summaryMsg = {
        id: nextId,
        row_id: nextId,
        session_id: row.id,
        role: 'assistant',
        content: `[Summary of ${dropped} earlier message(s)]`,
        timestamp: store.meta.reference_epoch_s,
      }
      // Carried tail copies receive fresh monotonic row IDs after the summary row.
      const tail = msgs.slice(msgs.length - keepLast).map((item, idx) => ({
        ...item,
        id: nextId + 1 + idx,
        row_id: nextId + 1 + idx,
      }))
      const nextMsgs = [summaryMsg, ...tail]
      store.messages.set(row.id, nextMsgs)
      row.message_count = nextMsgs.length
      bumpGen = true
      projection = {
        target_session_id: row.id,
        previous_target_session_id: row.id,
        message_count: nextMsgs.length,
        status: 'compressed',
        summary: { headline: 'Compressed conversation context (mock)', compacted_messages: dropped },
      }
      break
    }

    case 'rewind': {
      checkKeys(new Set(['target_message_id', 'preserve_compaction_handoff']))
      if (!Number.isInteger(payload.target_message_id) || payload.target_message_id <= 0) {
        throw rpcRefusal('invalid_params', { field: 'target_message_id' })
      }
      if (
        payload.preserve_compaction_handoff !== undefined &&
        typeof payload.preserve_compaction_handoff !== 'boolean'
      ) {
        throw rpcRefusal('invalid_params', { field: 'preserve_compaction_handoff' })
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      const msgs = structuredClone(store.getMessages(row.id) || [])
      const idx = msgs.findIndex((m) => (m.row_id ?? m.id) === payload.target_message_id && m.role === 'user')
      if (idx === -1) {
        throw rpcRefusal('invalid_params', {
          field: 'target_message_id',
          detail: 'target user message is no longer in session history',
        })
      }
      const target = msgs[idx]
      const kept = msgs.slice(0, idx)
      const rewoundCount = msgs.length - idx
      store.messages.set(row.id, kept)
      row.message_count = kept.length
      row.preview = kept.length > 0 && typeof kept[kept.length - 1].content === 'string' ? kept[kept.length - 1].content : ''
      bumpGen = true
      const newHeadId = kept.length > 0 ? (kept[kept.length - 1].row_id ?? kept[kept.length - 1].id) : null
      projection = {
        rewound_count: rewoundCount,
        target_message: target,
        new_head_id: newHeadId,
        replacement_message_id: null,
      }
      break
    }

    case 'reset': {
      if (Object.keys(payload).length !== 0) throw rpcRefusal('invalid_params')
      if (isBusy()) throw rpcRefusal('session_busy')
      store.messages.set(row.id, [])
      row.message_count = 0
      row.preview = ''
      bumpGen = true
      projection = { target_session_id: row.id, previous_target_session_id: row.id }
      break
    }

    case 'delete': {
      checkKeys(new Set(['keep_pinned']))
      if (payload.keep_pinned !== undefined && typeof payload.keep_pinned !== 'boolean') {
        throw rpcRefusal('invalid_params', { field: 'keep_pinned' })
      }
      if (payload.keep_pinned === true && row.pinned) {
        throw rpcRefusal('session_pinned', { revision: currentRev, execution_generation: currentGen })
      }
      if (isBusy()) throw rpcRefusal('session_busy')
      store.deleteSession(row.id)
      const deletedResult = {
        session_id: rawSid,
        revision: currentRev + 1,
        execution_generation: currentGen,
        operation: 'delete',
        deleted_ids: [row.id],
      }
      store.mutationReceipts.set(receiptKey, { digest, result: structuredClone(deletedResult) })
      return deletedResult
    }

    default:
      throw rpcRefusal('invalid_params', { field: 'operation' })
  }

  const nextRev = currentRev + 1
  const nextGen = bumpGen ? currentGen + 1 : currentGen
  store.revisions.set(row.id, nextRev)
  if (bumpGen) store.generations.set(row.id, nextGen)

  const result = {
    session_id: rawSid,
    revision: nextRev,
    execution_generation: nextGen,
    operation,
    ...projection,
  }
  store.mutationReceipts.set(receiptKey, { digest, result: structuredClone(result) })
  afterSend.push(() => {
    sendSessionEvent(store, row.id, 'session.updated', result, { generation: nextGen })
  })
  return result
}

// 519585b: tui_gateway/contracts/sessions.py:153-176, tui_gateway/methods_session.py:229-273,376-393.
function handleSessionBranchStored(store, p) {
  const parentSid = typeof p.parent_session_id === 'string' ? p.parent_session_id.trim() : ''
  if (!parentSid) {
    throw rpcRefusal('invalid_params', { field: 'parent_session_id' })
  }
  const idemKey = typeof p.idempotency_key === 'string' && p.idempotency_key.trim() ? p.idempotency_key.trim() : null
  const formatReply = (child) => {
    const snap = buildRpcSessionSnapshot(store, child)
    return {
      session_id: snap.session_id,
      stored_session_id: child.id,
      message_count: snap.message_count,
      messages_omitted: true,
      info: { ...snap.info, lazy: true },
    }
  }
  if (idemKey && store.branchByIdempotencyKey.has(idemKey)) {
    const existing = store.sessionsById.get(store.branchByIdempotencyKey.get(idemKey))
    if (existing) return formatReply(existing)
  }
  const parentRow = store.findSession(parentSid)
  if (!parentRow) {
    throw { code: -32004, message: 'Session not found', data: { reason: 'not_found' } }
  }
  const child = store.branchSession(parentRow, {
    source: p.source ?? null,
    cwd: p.cwd ?? null,
    title: typeof p.title === 'string' ? p.title : null,
  })
  if (idemKey) store.branchByIdempotencyKey.set(idemKey, child.id)
  return formatReply(child)
}

// 519585b: tui_gateway/contracts/prompt_voice.py:224-242, gateway/session_ancillary.py:140-198.
function handleFileAttach(store, p) {
  const allowed = new Set(['session_id', 'profile', 'path', 'data_url', 'name', 'staged_upload'])
  for (const [k, v] of Object.entries(p)) {
    if (!allowed.has(k)) throw rpcRefusal('invalid_params', { field: k })
    if (k === 'staged_upload') {
      if (v !== null && v !== undefined && !isPlainObject(v)) throw rpcRefusal('invalid_params', { field: k })
    } else if (v !== undefined && typeof v !== 'string') {
      throw rpcRefusal('invalid_params', { field: k })
    }
  }
  const rawSid = typeof p.session_id === 'string' ? p.session_id.trim() : ''
  if (!rawSid) throw rpcRefusal('invalid_params', { field: 'session_id' })
  const row = store.findSession(rawSid)
  if (!row) throw rpcRefusal('not_found')

  const hasPath = typeof p.path === 'string' && p.path.trim().length > 0
  const hasDataUrl = typeof p.data_url === 'string' && p.data_url.trim().length > 0
  const hasStaged = isPlainObject(p.staged_upload) && typeof p.staged_upload.path === 'string' && p.staged_upload.path.trim().length > 0
  if (!hasPath && !hasDataUrl && !hasStaged) {
    throw rpcRefusal('invalid_params', { field: 'data_url' })
  }

  let mime = 'application/octet-stream'
  let size = 0
  let base64 = ''
  if (hasDataUrl && !hasStaged) {
    const trimmed = p.data_url.trim()
    const comma = trimmed.indexOf(',')
    if (!trimmed.startsWith('data:') || comma === -1) {
      throw rpcRefusal('invalid_params', { field: 'data_url' })
    }
    const header = trimmed.slice(0, comma)
    const encoded = trimmed.slice(comma + 1)
    if (!header.includes(';base64')) {
      throw rpcRefusal('invalid_params', { field: 'data_url' })
    }
    const decodedLen = strictBase64DecodedLen(encoded)
    if (decodedLen < 0 || decodedLen > 16 * 1024 * 1024) {
      throw rpcRefusal('invalid_params', { field: 'data_url' })
    }
    mime = header.slice(5).split(';', 1)[0].trim() || 'application/octet-stream'
    size = decodedLen
    base64 = encoded
  } else if (hasPath && store.files.has(p.path)) {
    const existing = store.files.get(p.path)
    mime = existing.mime || mime
    size = existing.size || 0
    base64 = existing.base64 || ''
  }

  const hint = p.name || (hasStaged ? p.staged_upload.path : p.path) || 'attachment.bin'
  const safeName = sanitizeUploadName(hint, 'attachment.bin')
  const seq = ++store.nextAttachSeq
  const refPath = `attachments/${row.id}/${seq}-${safeName}`
  const vpath = `/srv/workspaces/${refPath}`
  store.files.set(vpath, { mime, size, mtime: store.meta.reference_epoch_s, base64 })
  return {
    attached: true,
    name: safeName,
    path: vpath,
    ref_path: refPath,
    ref_text: `@file:${refPath}`,
    uploaded: Boolean(hasDataUrl || hasStaged),
  }
}

// 519585b: tui_gateway/contracts/prompt_voice.py:100-185, gateway/session_images.py:10-100.
function handleAttachBytes(store, p, { media = false } = {}) {
  const allowed = new Set(['session_id', 'profile', 'content_base64', 'data', 'filename', 'ext'])
  for (const [k, v] of Object.entries(p)) {
    if (!allowed.has(k) || (v !== undefined && typeof v !== 'string')) {
      throw rpcRefusal('invalid_params', { field: k })
    }
  }
  const rawSid = typeof p.session_id === 'string' ? p.session_id.trim() : ''
  if (!rawSid) throw rpcRefusal('invalid_params', { field: 'session_id' })
  const row = store.findSession(rawSid)
  if (!row) throw rpcRefusal('not_found')

  let raw = (p.content_base64 || p.data || '').trim()
  if (raw.startsWith('data:')) {
    const comma = raw.indexOf(',')
    if (comma === -1 || !raw.slice(0, comma).includes(';base64')) {
      throw rpcRefusal('invalid_params', { field: 'content_base64' })
    }
    raw = raw.slice(comma + 1)
  }
  const maxBytes = media ? 64 * 1024 * 1024 : 25 * 1024 * 1024
  const decodedLen = strictBase64DecodedLen(raw)
  if (decodedLen <= 0 || decodedLen > maxBytes) {
    throw rpcRefusal('invalid_params', { field: 'content_base64' })
  }
  const buf = Buffer.from(raw, 'base64')
  const hintExt = (p.ext || '').trim().toLowerCase().replace(/^\.+/, '')
  const staged = store.stagedAttachments.get(row.id) || []
  const seq = ++store.nextAttachSeq

  if (media) {
    const ext = hintExt ? `.${hintExt}` : path.posix.extname((p.filename || '').toLowerCase())
    if (!Object.prototype.hasOwnProperty.call(MEDIA_MIME_BY_EXT, ext)) {
      throw rpcRefusal('invalid_params', { field: 'filename' })
    }
    const mime = MEDIA_MIME_BY_EXT[ext]
    const kind = mime.startsWith('video/') ? 'video' : 'audio'
    const fileName = `clip-${seq}${ext}`
    const vpath = `/srv/workspaces/cache/images/${fileName}`
    store.files.set(vpath, { mime, size: buf.length, mtime: store.meta.reference_epoch_s, base64: raw })
    staged.push({ path: vpath, mime })
    store.stagedAttachments.set(row.id, staged)
    return {
      attached: true,
      kind,
      path: vpath,
      mime,
      name: fileName,
      count: staged.length,
      remainder: '',
      text: `[User attached ${kind}: ${fileName}]`,
      bytes: buf.length,
    }
  }

  const hintName = p.filename || (hintExt ? `x.${hintExt}` : '')
  const ext = sniffImageExt(buf, hintName)
  if (!ext) {
    throw rpcRefusal('invalid_params', { field: 'content_base64' })
  }
  const mime = IMAGE_MIME_BY_EXT[ext]
  const fileName = `upload-${seq}${ext}`
  const vpath = `/srv/workspaces/cache/images/${fileName}`
  store.files.set(vpath, { mime, size: buf.length, mtime: store.meta.reference_epoch_s, base64: raw })
  staged.push({ path: vpath, mime })
  store.stagedAttachments.set(row.id, staged)
  return {
    attached: true,
    path: vpath,
    mime,
    name: fileName,
    count: staged.length,
    remainder: '',
    text: `[User attached image: ${fileName}]`,
    bytes: buf.length,
  }
}

// 519585b: tui_gateway/contracts/config_free_tier_control.py:67-96,
// tui_gateway/methods_config_set.py:326-586, gateway/session_tui_config.py:18-24,187-225.
function handleConfigSet(store, p) {
  const key = typeof p.key === 'string' ? p.key.trim() : ''
  if (!key) throw { code: 4002, message: 'config key required' }
  const parts = key.split('.')
  if (parts.some((seg) => !seg || seg === '__proto__' || seg === 'constructor' || seg === 'prototype')) {
    throw { code: 4002, message: `invalid config key: ${key}` }
  }
  if (SECRET_CONFIG_KEY_RE.test(key)) {
    throw { code: 4002, message: `secret config key cannot be set via config.set: ${key}` }
  }
  const value = p.value === undefined ? '' : p.value
  const scope = typeof p.scope === 'string' ? p.scope.trim().toLowerCase() : ''
  const rawSid = typeof p.session_id === 'string' ? p.session_id.trim() : ''
  const row = rawSid ? store.findSession(rawSid) : null
  const sessionScopedKeys = new Set(['model', 'fast', 'yolo', 'reasoning'])
  if (rawSid && !row && sessionScopedKeys.has(key) && scope !== 'global') {
    throw { code: 4001, message: 'Session not found', data: { reason: 'not_found' } }
  }
  const word = (v) => (v === null || v === undefined ? '' : String(v)).trim().toLowerCase()

  if (key === 'approvals.mode' || key === 'approval_mode') {
    const w = word(value)
    if (!APPROVAL_MODES.has(w)) {
      throw { code: 4002, message: `unknown approval mode: ${value}; pick one of manual|smart|off` }
    }
    store.config.approvals = { ...(store.config.approvals || {}), mode: w }
    return { key: 'approvals.mode', value: w }
  }
  if (key === 'busy') {
    const w = word(value)
    if (!['queue', 'steer', 'interrupt'].includes(w)) {
      throw { code: 4002, message: `unknown busy mode: ${value}` }
    }
    store.config.busy = w
    return { key: 'busy', value: w }
  }
  if (key === 'reasoning') {
    const w = word(value)
    if (!w || (!REASONING_EFFORTS.has(w) && !['reset', 'show', 'hide'].includes(w))) {
      throw { code: 4002, message: `unknown reasoning value: ${value}` }
    }
    const next = w === 'reset' ? 'medium' : w
    if (REASONING_EFFORTS.has(next)) {
      if (row && scope !== 'global') row.reasoning_effort = next
      else store.config.model.reasoning_effort = next
    }
    return { key: 'reasoning', value: w, ...(scope ? { scope } : {}) }
  }
  if (key === 'model') {
    const next = typeof value === 'string' ? value.trim() : ''
    if (!next) throw { code: 4002, message: 'model value required' }
    if (row && scope !== 'global') row.model = next
    else store.config.model.default = next
    return {
      key: 'model',
      value: next,
      warning: '',
      confirm_required: false,
      scope: scope === 'global' || !row ? 'global' : 'session',
    }
  }
  if (key === 'fast') {
    const w = word(value)
    const cur = Boolean(row ? row.fast : store.config.display?.fast)
    if (w === 'status') return { key: 'fast', value: cur ? 'fast' : 'normal' }
    let nextTier = w
    if (w === '' || w === 'toggle') nextTier = cur ? 'normal' : 'fast'
    else if (parseBoolWord(value) !== undefined) nextTier = parseBoolWord(value) ? 'fast' : 'normal'
    if (!SERVICE_TIERS.has(nextTier)) {
      throw { code: 4002, message: `unknown fast value: ${value}` }
    }
    const isFast = nextTier !== 'normal'
    if (row && scope !== 'global') {
      row.fast = isFast
      row.service_tier = nextTier === 'normal' ? '' : nextTier
    } else {
      store.config.display.fast = isFast
    }
    return { key: 'fast', value: nextTier }
  }
  if (key === 'service_tier') {
    const w = word(value)
    if (!SERVICE_TIERS.has(w)) throw { code: 4002, message: `unknown service_tier value: ${value}` }
    if (row && scope !== 'global') row.service_tier = w === 'normal' ? '' : w
    else store.config.model.service_tier = w
    return { key: 'service_tier', value: w }
  }
  if (key === 'yolo') {
    const parsed = parseBoolWord(value)
    const w = word(value)
    if (parsed === undefined && w !== '' && w !== 'toggle') {
      throw { code: 4002, message: `unknown yolo value: ${value}` }
    }
    if (scope === 'global') {
      const enable = parsed ?? store.config.approvals.mode !== 'off'
      store.config.approvals.mode = enable ? 'off' : 'manual'
      return { key: 'yolo', value: enable ? '1' : '0', scope: 'global' }
    }
    if (row) {
      row.yolo = parsed ?? !Boolean(row.yolo)
      return { key: 'yolo', value: row.yolo ? '1' : '0', scope: 'session' }
    }
    const enable = parsed ?? false
    return { key: 'yolo', value: enable ? '1' : '0', scope: 'session' }
  }
  if (key === 'daybreak' || key === 'agent.daybreak') {
    const on = parseBoolWord(value)
    if (on === undefined) throw { code: 4002, message: `${key} takes true or false` }
    store.config.agent = { ...(store.config.agent || {}), daybreak: on }
    return { key, value: on }
  }
  if (DISPLAY_TOGGLE_KEYS.has(key)) {
    const on = parseBoolWord(value)
    if (on === undefined) throw { code: 4002, message: `${key} takes true or false` }
    const leaf = parts[1]
    store.config.display[leaf] = on
    return { key, value: on }
  }
  if (key === 'density' || key === 'battery' || key === 'timestamps' || key === 'verbose' || key === 'show_reasoning' || key === 'focus') {
    const fieldMap = {
      density: 'tui_compact',
      battery: 'battery',
      timestamps: 'timestamps',
      verbose: 'verbose',
      show_reasoning: 'show_reasoning',
      focus: 'focus_view',
    }
    const w = word(value)
    const parsed = parseBoolWord(value)
    if (parsed === undefined && w !== '' && w !== 'toggle') {
      throw { code: 4002, message: `unknown ${key} value: ${value}` }
    }
    const field = fieldMap[key]
    const next = parsed ?? !Boolean(store.config.display[field])
    store.config.display[field] = next
    return {
      key,
      value: next ? 'on' : 'off',
      ...(key === 'focus' ? { tool_progress: next ? 'compact' : 'all' } : {}),
    }
  }
  if (key === 'statusbar') {
    const w = word(value)
    const cur = store.config.display.tui_statusbar || 'top'
    let next
    if (w === '' || w === 'toggle') next = cur === 'off' ? 'top' : 'off'
    else if (w === 'on') next = 'top'
    else if (STATUSBAR_MODES.has(w)) next = w
    else throw { code: 4002, message: `unknown statusbar value: ${value}` }
    store.config.display.tui_statusbar = next
    return { key: 'statusbar', value: next }
  }
  if (key === 'mouse') {
    const w = word(value)
    const cur = store.config.display.mouse_tracking || 'off'
    const parsed = parseBoolWord(value)
    let next
    if (w === '' || w === 'toggle') next = cur === 'off' ? 'all' : 'off'
    else if (w === 'all') next = 'all'
    else if (parsed !== undefined) next = parsed ? 'all' : 'off'
    else throw { code: 4002, message: `unknown mouse value: ${value}` }
    store.config.display.mouse_tracking = next
    return { key: 'mouse', value: next }
  }
  if (key === 'theme') {
    const w = word(value)
    if (!['auto', 'light', 'dark'].includes(w)) {
      throw { code: 4002, message: `unknown theme value: ${value} (use auto|light|dark)` }
    }
    store.config.display.tui_theme = w
    return { key: 'theme', value: w }
  }
  if (key === 'details_mode') {
    const w = word(value)
    if (!DETAIL_MODES.has(w)) throw { code: 4002, message: `unknown details_mode: ${value}` }
    store.config.display.details_mode = w
    return { key: 'details_mode', value: w }
  }
  if (key.startsWith('details_mode.') && parts.length === 2 && DETAIL_SECTIONS.has(parts[1])) {
    const w = word(value)
    if (w && !DETAIL_MODES.has(w)) throw { code: 4002, message: `unknown ${key}: ${value}` }
    store.config.display.sections = { ...(store.config.display.sections || {}) }
    if (w) store.config.display.sections[parts[1]] = w
    else delete store.config.display.sections[parts[1]]
    return { key, value: w }
  }
  if (key === 'thinking_mode') {
    const w = word(value)
    if (!['collapsed', 'truncated', 'full'].includes(w)) {
      throw { code: 4002, message: `unknown thinking_mode: ${value}` }
    }
    store.config.display.thinking_mode = w
    store.config.display.details_mode = w === 'full' ? 'expanded' : 'collapsed'
    return { key: 'thinking_mode', value: w }
  }
  if (key === 'voice.voice_chat_mode') {
    const w = word(value)
    if (!w) throw { code: 4002, message: `unknown voice chat mode: ${value}` }
    store.config.voice = { ...(store.config.voice || {}), voice_chat_mode: w }
    return { key: 'voice.voice_chat_mode', value: w }
  }
  if (key === 'skin' || key === 'personality' || key === 'prompt' || key === 'indicator') {
    const str = typeof value === 'string' ? value.trim() : ''
    if (!str || str.length > 4096) throw { code: 4002, message: `invalid ${key} value` }
    store.config.display[key] = str
    return { key, value: str }
  }
  if (key === 'cwd' || key === 'terminal.cwd' || key === 'workdir') {
    const str = typeof value === 'string' ? value.trim() : ''
    if (!str) throw { code: 4002, message: `invalid ${key} value` }
    if (row) row.cwd = str
    else store.config.terminal = { ...(store.config.terminal || {}), cwd: str }
    return { key, value: str, cwd: str, branch: 'main' }
  }
  throw { code: 4002, message: `unknown config key: ${key}` }
}

// 519585b: tui_gateway/contracts/projects_pets.py:70-136, tui_gateway/methods_projects.py:21-126.
function handleProjectsCreate(store, profile, p) {
  const name = typeof p.name === 'string' ? p.name.trim() : ''
  if (!name) throw { code: E_PROJECT_ARG, message: 'project name required' }
  if (p.folders !== undefined && p.folders !== null && !Array.isArray(p.folders)) {
    throw { code: E_PROJECT_ARG, message: 'folders must be a list of paths' }
  }
  const rawFolders = Array.isArray(p.folders) ? p.folders : []
  const folderPaths = []
  for (const f of rawFolders) {
    if (typeof f !== 'string' || !f.trim()) throw { code: E_PROJECT_ARG, message: 'folder path must be a non-empty string' }
    const norm = path.posix.normalize(f.trim())
    if (!folderPaths.includes(norm)) folderPaths.push(norm)
  }
  const primaryInput = typeof p.primary_path === 'string' && p.primary_path.trim() ? path.posix.normalize(p.primary_path.trim()) : null
  if (primaryInput && !folderPaths.includes(primaryInput)) folderPaths.unshift(primaryInput)
  const effectivePrimary = primaryInput || folderPaths[0] || null
  if (effectivePrimary) {
    const dup = store.projects.find((pr) => pr.profile === profile && !pr.archived && pr.primary_path === effectivePrimary)
    if (dup) throw { code: E_PROJECT_ARG, message: `duplicate primary_path: ${effectivePrimary}` }
  }
  const seq = ++store.nextProjectSeq
  const id = `proj-mock-${String(seq).padStart(4, '0')}`
  const slug =
    typeof p.slug === 'string' && p.slug.trim()
      ? p.slug.trim()
      : name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'project'
  const createdAt = store.meta.reference_epoch_s + seq
  const proj = {
    id,
    profile,
    slug,
    name,
    description: typeof p.description === 'string' ? p.description : null,
    icon: typeof p.icon === 'string' && p.icon ? p.icon : null,
    color: typeof p.color === 'string' && p.color ? p.color : null,
    board_slug: typeof p.board_slug === 'string' && p.board_slug ? p.board_slug : null,
    primary_path: effectivePrimary,
    archived: false,
    created_at: createdAt,
    folders: folderPaths.map((fp) => ({
      path: fp,
      label: path.posix.basename(fp) || fp,
      is_primary: fp === effectivePrimary,
      added_at: createdAt,
    })),
  }
  store.projects.push(proj)
  store.projectsById.set(id, proj)
  if (p.use === true) store.activeProjectId = id
  return { project: stripProjectProfile(proj) }
}

function requireProject(store, profile, p) {
  const id = typeof p.id === 'string' ? p.id.trim() : ''
  const proj = id ? store.projectsById.get(id) : null
  if (!proj || proj.profile !== profile) {
    throw { code: E_NO_PROJECT, message: 'no such project' }
  }
  return proj
}

function handleProjectsUpdate(store, profile, p) {
  const proj = requireProject(store, profile, p)
  if (p.name !== undefined && p.name !== null) {
    if (typeof p.name !== 'string' || !p.name.trim()) {
      throw { code: E_PROJECT_ARG, message: 'project name required' }
    }
    proj.name = p.name.trim()
  }
  if (p.description !== undefined) proj.description = p.description === null ? null : String(p.description)
  if (p.board_slug !== undefined) proj.board_slug = p.board_slug === null ? null : String(p.board_slug)
  if (p.icon !== undefined) proj.icon = p.icon === '' || p.icon === null ? null : String(p.icon)
  if (p.color !== undefined) proj.color = p.color === '' || p.color === null ? null : String(p.color)
  return { project: stripProjectProfile(proj) }
}

function handleProjectsArchive(store, profile, p) {
  const proj = requireProject(store, profile, p)
  const restore = p.restore === true
  proj.archived = !restore
  if (proj.archived && store.activeProjectId === proj.id) {
    store.activeProjectId = null
  }
  return store.projectsPayload(profile)
}

function handleProjectsDelete(store, profile, p) {
  const proj = requireProject(store, profile, p)
  store.projects = store.projects.filter((pr) => pr.id !== proj.id)
  store.projectsById.delete(proj.id)
  if (store.activeProjectId === proj.id) store.activeProjectId = null
  for (const row of store.sessions) {
    if (row.project_id === proj.id) row.project_id = null
  }
  return store.projectsPayload(profile)
}

// 519585b: tui_gateway/contracts/display.py:20-165, tui_gateway/methods_display.py:26-39,81-175,241-275,
// bots/desktop/lease.py:60-68.
function requireDisplayStatus(store, profile) {
  const st = store.displayStatus[profile]
  if (!st) throw { code: E_DISPLAY, message: `Display status unavailable for profile: ${profile}` }
  if (!st.lease) {
    st.lease = { holder: 'agent', viewer_id: null, viewer_hash: null, since: store.meta.reference_epoch_s, epoch: 0, reason: '' }
  }
  return st
}

function displaySnapshot(store, profile) {
  const st = requireDisplayStatus(store, profile)
  const snap = structuredClone(st)
  const holderId = store.displayLeaseHolders.get(profile) || null
  snap.lease.viewer_id = null
  snap.lease.viewer_hash = holderId ? viewerHash(holderId) : (snap.lease.holder === 'human' ? snap.lease.viewer_hash : null)
  return snap
}

function handleDisplayStart(store, profile, { conn, afterSend }) {
  const st = requireDisplayStatus(store, profile)
  if (!st.supported) throw { code: E_DISPLAY, message: 'Display is not supported for this profile' }
  if (!st.installed) throw { code: E_DISPLAY, message: 'Display packages are not installed for this profile' }
  if (!st.running) {
    const seq = ++store.nextDisplaySeq
    st.running = true
    st.pid = 42000 + seq
    st.display = ':99'
    st.socket = `/run/hermes-mock/display-${profile}.sock`
    const snap = displaySnapshot(store, profile)
    afterSend.push(() => sendGlobalEvent(conn, 'display.status', snap))
    return snap
  }
  return displaySnapshot(store, profile)
}

function handleDisplayStop(store, profile, p, { conn, afterSend }) {
  const st = requireDisplayStatus(store, profile)
  const force = p.force === true
  if (st.lease.holder === 'human' && !force) {
    throw {
      code: E_DISPLAY,
      message: 'a human holds this screen; pass force: true to stop it anyway',
      data: { code: 'viewer_mismatch' },
    }
  }
  if (st.lease.holder === 'human') {
    store.displayLeaseHolders.delete(profile)
    st.lease = {
      holder: 'agent',
      viewer_id: null,
      viewer_hash: null,
      since: store.meta.reference_epoch_s + (++store.nextDisplaySeq),
      epoch: (st.lease.epoch || 0) + 1,
      reason: '',
    }
    const leasePayload = { profile_key: st.profile_key || profile, lease: structuredClone(st.lease) }
    afterSend.push(() => sendGlobalEvent(conn, 'display.lease', leasePayload))
  }
  const wasRunning = Boolean(st.running)
  if (wasRunning) {
    st.running = false
    st.pid = null
    st.display = null
    st.socket = null
    const snap = displaySnapshot(store, profile)
    afterSend.push(() => sendGlobalEvent(conn, 'display.status', snap))
    return { ...snap, stopped: true }
  }
  return { ...displaySnapshot(store, profile), stopped: false }
}

function handleDisplayObserve(store, profile, p, { conn }) {
  const st = requireDisplayStatus(store, profile)
  if (!st.running) {
    throw { code: E_DISPLAY, message: "this profile's Bot Desktop is not running; call display.start first" }
  }
  const requested = typeof p.viewer_id === 'string' ? p.viewer_id.trim() : ''
  const mine = store.getViewerIdsForConn(conn)
  const viewerId = requested && mine.has(requested) ? requested : crypto.randomBytes(16).toString('base64url')
  mine.add(viewerId)
  const ticket = crypto.randomBytes(32).toString('base64url')
  return { ticket, path: '/api/display/ws', viewer_id: viewerId, ...displaySnapshot(store, profile) }
}

function handleDisplayLeaseAcquire(store, profile, p, { conn, afterSend }) {
  const st = requireDisplayStatus(store, profile)
  const viewerId = typeof p.viewer_id === 'string' ? p.viewer_id.trim() : ''
  if (!viewerId) throw { code: E_DISPLAY, message: 'viewer_id required' }
  const mine = store.getViewerIdsForConn(conn)
  if (!mine.has(viewerId)) {
    throw {
      code: E_DISPLAY,
      message: 'viewer_id was not minted for this connection; call display.observe first',
      data: { code: 'viewer_mismatch' },
    }
  }
  store.displayLeaseHolders.set(profile, viewerId)
  st.lease = {
    holder: 'human',
    viewer_id: null,
    viewer_hash: viewerHash(viewerId),
    since: store.meta.reference_epoch_s + (++store.nextDisplaySeq),
    epoch: (st.lease.epoch || 0) + 1,
    reason: typeof p.reason === 'string' ? p.reason : '',
  }
  const lease = structuredClone(st.lease)
  afterSend.push(() => sendGlobalEvent(conn, 'display.lease', { profile_key: st.profile_key || profile, lease }))
  return { lease }
}

function handleDisplayLeaseRelease(store, profile, p, { conn, afterSend }) {
  const st = requireDisplayStatus(store, profile)
  const viewerId = typeof p.viewer_id === 'string' && p.viewer_id.trim() ? p.viewer_id.trim() : null
  const force = p.force === true
  const mine = store.getViewerIdsForConn(conn)
  if (viewerId !== null && !force && !mine.has(viewerId)) {
    throw {
      code: E_DISPLAY,
      message: 'viewer_id was not minted for this connection; call display.observe first',
      data: { code: 'viewer_mismatch' },
    }
  }
  if (viewerId === null && !force && st.lease.holder === 'human') {
    throw {
      code: E_DISPLAY,
      message: "viewer_id required to release another viewer's lease (or pass force: true)",
      data: { code: 'viewer_mismatch' },
    }
  }
  const currentHolder = store.displayLeaseHolders.get(profile) || null
  if (st.lease.holder === 'human' && (force || (viewerId !== null && currentHolder === viewerId))) {
    store.displayLeaseHolders.delete(profile)
    st.lease = {
      holder: 'agent',
      viewer_id: null,
      viewer_hash: null,
      since: store.meta.reference_epoch_s + (++store.nextDisplaySeq),
      epoch: (st.lease.epoch || 0) + 1,
      reason: '',
    }
    const lease = structuredClone(st.lease)
    afterSend.push(() => sendGlobalEvent(conn, 'display.lease', { profile_key: st.profile_key || profile, lease }))
    return { lease }
  }
  return { lease: structuredClone(st.lease) }
}

/** What a `--bench` turn may do to the store and the connection. */
function benchTurnApi(store, row, turn, promptText, replyId, emitSessionsChanged) {
  const event = (type, payload) => {
    if (type.startsWith('subagent.')) store.chatViews.event(row, turn, type, payload)
    sendSessionEvent(store, row.id, type, payload, turn)
  }
  const usage = (input, output) => ({ model: row.model || store.models.model, input, output, total: input + output })
  return {
    event,
    usage,
    profile: store.resolveProfile(row.profile),
    replyId,
    changed: () => emitSessionsChanged?.(row.profile, { sessionIds: [row.id] }),
    roster: (count) => {
      if (!count) store.chatViews.settle(row, turn)
    },
    finish: (text, durationMs) => {
      for (const timer of turn.timers) clearInterval(timer)
      store.activeTurns.delete(row.id)
      const msgs = store.messages.get(row.id) || []
      const timestamp = row.last_active + 1
      msgs.push({ id: replyId, row_id: replyId, session_id: row.id, role: 'assistant', content: text, timestamp })
      row.message_count = msgs.length
      row.last_active = timestamp
      row.preview = text.slice(0, 120)
      store.revisions.set(row.id, store.getRevision(row.id) + 1)
      const out = Math.ceil(text.length / 4)
      event('message.complete', { text, status: 'ok', duration_ms: durationMs, usage: usage(promptText.length, out) })
    },
  }
}

function handleRpcMethod(store, method, params, ctx) {
  const { boundProfile, conn, afterSend } = typeof ctx === 'string' ? { boundProfile: ctx, conn: null, afterSend: [] } : ctx
  const p = params && typeof params === 'object' ? params : {}
  const profile = store.resolveProfile(p.profile ?? boundProfile)

  // Composer warm-up only: benchmarks have no command registry or workspace to scan.
  if (bench.on && (method === 'commands.catalog' || method === 'complete.path')) {
    const paths = method === 'complete.path'
    const allowed = paths ? ['session_id', 'profile', 'word', 'cwd'] : ['session_id', 'profile']
    if (!isPlainObject(params ?? {}) || Object.keys(p).some((k) => !allowed.includes(k) || typeof p[k] !== 'string')) {
      throw rpcRefusal('invalid_params')
    }
    if (!store.hasProfile(boundProfile) || !store.hasProfile(profile)) throw rpcRefusal('profile_mismatch')
    if (p.session_id) {
      const row = store.findSession(p.session_id)
      if (!row) throw rpcRefusal('not_found')
      if (row.profile !== profile) throw rpcRefusal('profile_mismatch')
    }
    if (paths) return { items: [] }
    return {
      pairs: [], sub: {}, canon: {}, commands: {}, categories: [], skills: {}, skill_count: 0, warning: '',
      plugin_discovery_error: '', plugin_commands: {}, plugin_busy_commands: [], retired: {},
    }
  }

  switch (method) {
    case 'ping':
      return { ok: true, pong: true, timestamp: store.meta.reference_epoch_s }

    // Reader-answered heartbeat (519585b: tui_gateway/ws.py:1021-1025).
    case 'gateway.ping':
      return { ok: true }

    case 'gateway.capabilities':
      return {
        change_events: true,
        heartbeat: true,
        resumed_handshake: true,
        session_authority: true,
        project_sessions_paging: true,
        server_requests: ['approval', 'clarify'],
      }

    case 'client.capabilities':
      return {
        server_requests: ['approval', 'clarify'],
        declines_not_shown: true,
        canonical_clarify_batch: true,
        client_activity: true,
        client_activity_connection: true,
        project_sessions_paging: true,
        device_bridge: false,
      }

    case 'client.hello':
      return {
        capabilities_result: {
          server_requests: ['approval', 'clarify'],
          declines_not_shown: true,
          canonical_clarify_batch: true,
          client_activity: true,
          client_activity_connection: true,
          project_sessions_paging: true,
          device_bridge: false,
        },
        skin_etag: 'golden-skin-v1',
        per_session_replay: [],
        open_requests: [],
      }

    case 'client.activity':
      return {}

    case 'session.list':
    case 'sessions.list': {
      // CanonicalListParams closed key set (28e866ada7); archived rows use REST archived=only.
      if (params !== undefined && params !== null && !isPlainObject(params)) {
        throw rpcRefusal('invalid_params')
      }
      const allowedListKeys = new Set([
        'profile',
        'scope',
        'limit',
        'title',
        'include_hidden',
        'workspace',
        'picker',
        'query',
        'cursor',
      ])
      const unknownKeys = Object.keys(p).filter((k) => !allowedListKeys.has(k))
      if (unknownKeys.length > 0) {
        throw rpcRefusal('invalid_params', { field: unknownKeys[0], fields: unknownKeys })
      }
      const limit = Number.isFinite(Number(p.limit)) ? Math.max(0, Math.min(500, Number(p.limit))) : 200
      if (p.scope === 'live') {
        const liveRows = store.liveSessions
          .filter((s) => p.profile === 'all' || !p.profile || s.profile === profile)
          .slice(0, limit)
          .map((s) => ({ ...s, session_id: s.stored_session_id || s.id }))
        return { sessions: liveRows, scope: 'live' }
      }
      const includeHidden = p.include_hidden === true
      const rows = store.filterSessions({
        profile: p.profile === 'all' ? 'all' : profile,
        archived: 'exclude',
        includeHidden,
        excludeSources: ['cron'],
        search: typeof p.query === 'string' ? p.query : '',
      })
      if (typeof p.title === 'string' && p.title.trim()) {
        const target = p.title.trim()
        const exact = rows.filter((r) => (r.title || '').trim() === target)
        return {
          sessions: exact.slice(0, limit).map((r) => ({ ...r, session_id: r.id })),
          scope: 'stored',
          next_cursor: null,
        }
      }
      const offset = typeof p.cursor === 'string' && /^\d+$/.test(p.cursor) ? Number(p.cursor) : 0
      const page = rows.slice(offset, offset + limit).map((r) => ({ ...r, session_id: r.id }))
      const nextCursor = offset + page.length < rows.length ? String(offset + page.length) : null
      return { sessions: page, scope: 'stored', next_cursor: nextCursor }
    }

    case 'session.create': {
      if (!store.hasProfile(profile)) {
        throw { code: -32004, message: `Unknown profile: ${profile}`, data: { reason: 'profile_mismatch' } }
      }
      const reqId = typeof p.request_id === 'string' && p.request_id.trim() ? JSON.stringify([profile, p.request_id.trim()]) : null
      if (reqId && store.createdByRequestId.has(reqId)) {
        const existingId = store.createdByRequestId.get(reqId)
        const existingRow = store.sessionsById.get(existingId)
        if (existingRow) {
          return buildRpcSessionSnapshot(store, existingRow, { profile, conn })
        }
      }
      const sid = `chat-live-${String(++store.nextSessionSeq).padStart(4, '0')}`
      const nowSec = store.meta.reference_epoch_s + store.nextSessionSeq
      const row = {
        id: sid,
        profile,
        title: typeof p.title === 'string' ? p.title.trim() : '',
        preview: '',
        source: typeof p.source === 'string' && p.source.trim() ? p.source.trim() : 'gui',
        model: typeof p.model === 'string' && p.model.trim() ? p.model.trim() : store.models.model,
        provider: typeof p.provider === 'string' && p.provider.trim() ? p.provider.trim() : store.models.provider,
        reasoning_effort: typeof p.reasoning === 'string' && p.reasoning.trim() ? p.reasoning.trim() : 'medium',
        cwd: typeof p.cwd === 'string' && p.cwd.trim() ? p.cwd.trim() : '/srv/workspaces/home',
        git_branch: null,
        project_id: typeof p.project_id === 'string' && p.project_id.trim() ? p.project_id.trim() : null,
        started_at: nowSec,
        last_active: nowSec,
        ended_at: null,
        message_count: 0,
        tool_call_count: 0,
        input_tokens: 0,
        output_tokens: 0,
        actual_cost_usd: 0,
        archived: false,
        hidden: p.hidden === true,
        pinned: false,
        unread: false,
        is_active: true,
        is_internal_child: false,
        parent_session_id: null,
        _branched_from: null,
        _lineage_root_id: null,
      }
      store.sessions.unshift(row)
      store.sessionsById.set(sid, row)
      store.messages.set(sid, [])
      store.revisions.set(sid, 0)
      store.generations.set(sid, 1)
      if (reqId) store.createdByRequestId.set(reqId, sid)
      return buildRpcSessionSnapshot(store, row, { profile, conn })
    }

    case 'prompt.submit':
    case 'prompt.send':
    case 'chat.send': {
      const rawSid = String(p.session_id || '').trim()
      const sid = rawSid.replace(/^rt:/, '')
      const row = store.sessionsById.get(rawSid) || store.sessionsById.get(sid)
      if (!row) {
        throw { code: -32004, message: 'Session not found', data: { reason: 'not_found' } }
      }
      const sessionId = rawSid || `rt:${row.id}`
      const submitter = store.chatViews.submit(row, profile, conn, sessionId)
      store.clearTurn(row.id)
      const promptText = String(p.text ?? p.message ?? p.prompt ?? p.content ?? '')
      const admissionId = `adm_${++store.nextAdmissionSeq}`
      const turnId = `turn_${++store.nextTurnSeq}`
      const generation = store.getGeneration(row.id)

      const existing = structuredClone(store.getMessages(row.id) || [])
      const nextMsgId = existing.reduce((m, msg) => Math.max(m, Number(msg.id || msg.row_id || 0)), 900000) + 1
      const nowSec = store.meta.reference_epoch_s + store.nextAdmissionSeq
      existing.push({
        id: nextMsgId,
        row_id: nextMsgId,
        session_id: row.id,
        role: 'user',
        content: promptText,
        timestamp: nowSec,
      })
      store.messages.set(row.id, existing)
      row.message_count = existing.length
      row.last_active = nowSec
      if (!row.title && promptText.trim()) {
        row.title = promptText.trim().slice(0, 64)
      }

      const snippet = promptText.trim().slice(0, 48) || 'empty prompt'
      const chunks = [
        'Acknowledged: ',
        `"${snippet}". `,
        'Mock gateway streaming turn complete.',
      ]
      const fullText = chunks.join('')
      const turn = {
        admissionId,
        turnId,
        sessionId,
        storedId: row.id,
        submitter,
        generation,
        conn,
        cancelled: false,
        partialText: '',
        timers: [],
      }
      store.activeTurns.set(row.id, turn)

      const benchApi = bench.on ? benchTurnApi(store, row, turn, promptText, nextMsgId + 1, ctx.emitSessionsChanged) : null
      afterSend.push(() => {
        if (turn.cancelled) return
        if (benchApi && benchTurn(promptText, turn, benchApi)) return
        const scheduleStep = (delayMs, fn) => {
          const t = setTimeout(() => {
            if (turn.cancelled) return
            fn()
          }, delayMs)
          t.unref()
          turn.timers.push(t)
        }
        scheduleStep(STREAM_STEP_MS, () => {
          sendSessionEvent(store, row.id, 'message.start', { turn_id: turnId }, turn)
        })
        let offset = 0
        chunks.forEach((chunk, idx) => {
          const chunkOffset = offset
          offset += chunk.length
          scheduleStep(STREAM_STEP_MS * (idx + 2), () => {
            turn.partialText += chunk
            sendSessionEvent(
              store,
              row.id,
              'message.delta',
              { text: chunk, turn_id: turnId, segment: 0, offset: chunkOffset },
              turn
            )
          })
        })
        scheduleStep(STREAM_STEP_MS * (chunks.length + 2), () => {
          store.activeTurns.delete(row.id)
          const msgs = store.messages.get(row.id) || []
          const replyId = nextMsgId + 1
          msgs.push({
            id: replyId,
            row_id: replyId,
            session_id: row.id,
            role: 'assistant',
            content: fullText,
            timestamp: nowSec + 1,
          })
          store.messages.set(row.id, msgs)
          row.message_count = msgs.length
          row.preview = fullText
          row.last_active = nowSec + 1
          store.revisions.set(row.id, store.getRevision(row.id) + 1)
          const inputTokens = Math.max(1, Math.ceil(promptText.length / 4))
          const outputTokens = Math.max(1, Math.ceil(fullText.length / 4))
          row.input_tokens = (row.input_tokens || 0) + inputTokens
          row.output_tokens = (row.output_tokens || 0) + outputTokens
          sendSessionEvent(
            store,
            row.id,
            'message.complete',
            {
              text: fullText,
              status: 'ok',
              duration_ms: STREAM_STEP_MS * (chunks.length + 2),
              usage: {
                model: row.model || store.models.model,
                input: inputTokens,
                output: outputTokens,
                total: inputTokens + outputTokens,
              },
            },
            turn
          )
        })
      })

      return {
        admission_id: admissionId,
        ref: { profile_id: row.profile, session_id: sessionId },
        sequence: store.getSeq(row.id),
        status: 'started',
        outcome: null,
        authority_epoch: 1,
        execution_generation: generation,
        session_id: sessionId,
        submission_id: p.submission_id ?? p.input_id ?? admissionId,
      }
    }

    case 'prompt.cancel':
    case 'session.interrupt': {
      const rawSid = String(p.session_id || '').trim()
      const sid = rawSid.replace(/^rt:/, '')
      const row = store.sessionsById.get(rawSid) || store.sessionsById.get(sid)
      if (!row) {
        throw { code: -32004, message: 'Session not found', data: { reason: 'not_found' } }
      }
      const sessionId = rawSid || `rt:${row.id}`
      const active = store.activeTurns.get(row.id)
      const wantAdmission = typeof p.admission_id === 'string' && p.admission_id.trim() ? p.admission_id.trim() : null
      let cancelledTurn = null
      if (active && (!wantAdmission || active.admissionId === wantAdmission)) {
        cancelledTurn = store.clearTurn(row.id)
        afterSend.push(() => {
          sendSessionEvent(
            store,
            row.id,
            'message.complete',
            { text: cancelledTurn.partialText, status: 'interrupted', outcome: 'cancelled' },
            cancelledTurn
          )
        })
      }
      const generation = store.getGeneration(row.id)
      if (method === 'prompt.cancel') {
        return {
          admission_id: wantAdmission || cancelledTurn?.admissionId || '',
          ref: { profile_id: row.profile, session_id: sessionId },
          sequence: store.getSeq(row.id),
          status: 'terminal',
          outcome: 'cancelled',
          authority_epoch: 1,
          execution_generation: generation,
          cancelled: Boolean(cancelledTurn),
        }
      }
      return {
        ref: { profile_id: row.profile, session_id: sessionId },
        instance_id: 'mock-instance-1',
        authority_epoch: 1,
        revision: store.getRevision(row.id),
        execution_generation: generation,
        execution_state: 'idle',
        interrupted: Boolean(cancelledTurn),
      }
    }

    case 'approval.pending': {
      // 6ecdb1f: gateway/session_ancillary.py:280-303 & tui_gateway/contracts/prompt_voice.py:366-375.
      if (!isPlainObject(params) || Object.keys(params).some((k) => k !== 'session_id' && k !== 'profile')) {
        throw rpcRefusal('invalid_params')
      }
      const rawSid = typeof params.session_id === 'string' ? params.session_id.trim() : ''
      if (!rawSid || (params.profile !== undefined && params.profile !== null && typeof params.profile !== 'string')) {
        throw rpcRefusal('invalid_params')
      }
      const row = store.findSession(rawSid)
      if (!row) {
        throw rpcRefusal('not_found')
      }
      const reqProf = typeof params.profile === 'string' ? params.profile.trim() : ''
      if (reqProf && row.profile && store.resolveProfile(reqProf) !== store.resolveProfile(row.profile)) {
        throw rpcRefusal('profile_mismatch')
      }
      const pending = Object.prototype.hasOwnProperty.call(store.pendingApprovals, row.id)
        ? store.pendingApprovals[row.id]
        : null
      const requestId = pending ? String(pending.prompt_id ?? pending.request_id ?? '').trim() : ''
      if (!requestId) {
        return { approvals: [] }
      }
      let choices
      if (Array.isArray(pending.choices) && pending.choices.length > 0) {
        choices = [...pending.choices]
      } else if (pending.edit !== undefined && pending.edit !== null) {
        choices = ['once', 'deny']
      } else {
        choices = ['once']
        if (pending.allow_session !== false && pending.smart_denied !== true) {
          choices.push('session')
        }
        if (pending.allow_permanent !== false && pending.smart_denied !== true) {
          choices.push('always')
        }
        choices.push('deny')
      }
      return {
        approvals: [
          {
            ...pending,
            request_id: requestId,
            choices,
            allow_permanent: pending.allow_permanent ?? choices.includes('always'),
          },
        ],
      }
    }

    case 'approval.respond':
    case 'clarify.respond': {
      const isApproval = method === 'approval.respond'
      const table = isApproval ? store.pendingApprovals : store.pendingClarifies
      const promptId = String(p.prompt_id ?? p.request_id ?? '').trim()
      const rawSid = String(p.session_id || '').trim()
      let targetSid = rawSid ? rawSid.replace(/^rt:/, '') : ''
      if (targetSid && !store.sessionsById.has(rawSid) && !store.sessionsById.has(targetSid)) {
        throw { code: -32004, message: 'Session not found', data: { reason: 'not_found' } }
      }
      if (!targetSid && promptId) {
        for (const [k, entry] of Object.entries(table)) {
          if (entry && (entry.request_id === promptId || entry.prompt_id === promptId)) {
            targetSid = k
            break
          }
        }
      }
      const pending = targetSid ? table[targetSid] : null
      const pendingId = pending ? String(pending.prompt_id ?? pending.request_id ?? '') : ''
      if (pending && (!promptId || pendingId === promptId)) {
        const resolvedId = pendingId || promptId
        delete table[targetSid]
        afterSend.push(() => {
          sendSessionEvent(
            store,
            targetSid,
            isApproval ? 'approval.settled' : 'clarify.settled',
            isApproval
              ? {
                  prompt_id: resolvedId,
                  choice: String(p.choice ?? ''),
                  ...(typeof p.reason === 'string' && p.reason ? { reason: p.reason } : {}),
                }
              : {
                  prompt_id: resolvedId,
                  ...(p.answer !== undefined ? { answer: p.answer } : {}),
                }
          )
        })
        return { status: 'resolved', prompt_id: resolvedId }
      }
      return { status: 'already_resolved', prompt_id: promptId }
    }

    case 'session.active_list':
      return {
        sessions: store.liveSessions
          .filter((s) => p.profile === 'all' || !p.profile || s.profile === profile)
          .map((s) => ({
            ...s,
            session_key: s.stored_session_id || s.id,
          })),
      }

    case 'session.most_recent': {
      if (store.activeSessionId) {
        const pinned = store.sessionsById.get(store.activeSessionId)
        if (pinned && (pinned.profile === profile || profile === store.activeProfile)) {
          return { session_id: pinned.id, title: pinned.title, started_at: pinned.started_at, source: pinned.source }
        }
      }
      const rows = store.filterSessions({ profile, archived: 'exclude', excludeSources: ['cron'] })
      const first = rows[0]
      return first
        ? { session_id: first.id, title: first.title, started_at: first.started_at, source: first.source }
        : { session_id: null }
    }

    case 'session.detach':
      return store.chatViews.detach(p, boundProfile, conn)

    case 'session.resume':
    case 'session.activate': {
      const rawSid = String(p.session_id || '').trim()
      const sid = rawSid.replace(/^rt:/, '')
      const row = store.sessionsById.get(rawSid) || store.sessionsById.get(sid)
      if (!row) {
        throw { code: -32004, message: 'Session not found', data: { reason: 'not_found' } }
      }
      const snap = buildRpcSessionSnapshot(store, row, { profile, conn })
      if (p.omit_messages) {
        snap.messages = []
        snap.messages_omitted = true
      }
      return snap
    }

    case 'session.status': {
      const sid = String(p.session_id || '').replace(/^rt:/, '')
      const live = store.liveSessions.find((s) => s.id === sid)
      return {
        session_id: p.session_id || '',
        running: Boolean(live?.running),
        status: live?.status ?? 'idle',
      }
    }

    case 'session.events.since':
      return {
        events: [],
        latest_seq: 0,
        truncated: false,
        epoch: 'golden-epoch-1',
        replay_epoch: 'golden-epoch-1',
        snapshot_required: false,
        open_requests: [],
      }

    case 'session.history': {
      const sid = String(p.session_id || '').replace(/^rt:/, '')
      const msgs = store.getMessages(sid) || []
      return { session_id: sid, messages: msgs, message_count: msgs.length }
    }

    case 'session.archive': {
      // 519585b: tui_gateway/methods_session.py:1145.
      const rawTarget =
        typeof p.session_id === 'string' && p.session_id.trim()
          ? p.session_id.trim()
          : typeof p.session_key === 'string'
            ? p.session_key.trim()
            : ''
      if (!rawTarget) {
        throw { code: 4006, message: 'session_id required' }
      }
      const parsedArchived = p.archived === undefined ? true : parseBoolWord(p.archived)
      const archived = parsedArchived === undefined ? Boolean(p.archived) : parsedArchived
      const row = store.findSession(rawTarget)
      if (!row) {
        throw { code: 4001, message: 'session not found' }
      }
      row.archived = archived
      store.revisions.set(row.id, store.getRevision(row.id) + 1)
      return { ok: true, session_id: row.id, session_key: row.id, archived }
    }

    case 'session.mutate':
      return handleSessionMutate(store, p, { afterSend })

    case 'session.branch_stored':
      return handleSessionBranchStored(store, p)

    case 'file.attach':
      return handleFileAttach(store, p)

    case 'image.attach_bytes':
      return handleAttachBytes(store, p, { media: false })

    case 'media.attach_bytes':
      return handleAttachBytes(store, p, { media: true })

    case 'projects.list': {
      return store.projectsPayload(profile)
    }

    case 'projects.get': {
      const proj = store.projectsById.get(String(p.id || ''))
      if (!proj) throw { code: 5062, message: 'Project not found' }
      return { project: stripProjectProfile(proj) }
    }

    case 'projects.create':
      return handleProjectsCreate(store, profile, p)

    case 'projects.update':
      return handleProjectsUpdate(store, profile, p)

    case 'projects.archive':
      return handleProjectsArchive(store, profile, p)

    case 'projects.delete':
      return handleProjectsDelete(store, profile, p)

    case 'projects.tree': {
      const previewLimit = Number.isFinite(Number(p.preview_limit)) ? Number(p.preview_limit) : 3
      return store.buildProjectTree(profile, { previewLimit, limit: p.per_project_limit, pinnedIds: p.pinned_ids })
    }

    case 'projects.project_sessions': {
      if (!p.project_id) throw { code: E_PROJECT_ARG, message: 'project_id required' }
      const proj = store.projects.find((pr) => pr.profile === profile && pr.id === p.project_id && !pr.archived)
      if (!proj) return { project: null }
      return { project: store.buildProjectTreeNode(proj, {
        hydrate: true, limit: p.limit, cursor: p.cursor, pinnedIds: p.pinned_ids,
      }) }
    }

    case 'projects.set_active':
      store.activeProjectId = p.id ? String(p.id) : null
      return { active_id: store.activeProjectId }

    case 'projects.discover_repos':
      return {
        repos: store.projects
          .filter((proj) => proj.profile === profile)
          .map((proj) => ({
            root: proj.primary_path,
            label: proj.name,
            sessions: store.filterSessions({ profile, archived: 'exclude' }).filter((s) => s.project_id === proj.id).length,
            last_active: store.meta.reference_epoch_s,
          })),
        discovery_policy: { enabled: false, roots: ['/srv/workspaces'], exclude_paths: [] },
      }

    case 'display.status': {
      const status = store.displayStatus[profile]
      if (!status) {
        throw { code: -32601, message: 'Display status unavailable for profile' }
      }
      return status
    }

    case 'display.thumbnail': {
      const status = store.displayStatus[profile]
      if (status?.lease?.holder === 'human') {
        return { data_url: null, suppressed: 'human_has_control' }
      }
      return { data_url: null, suppressed: null }
    }

    case 'display.start':
      return handleDisplayStart(store, profile, { conn, afterSend })

    case 'display.stop':
      return handleDisplayStop(store, profile, p, { conn, afterSend })

    case 'display.observe':
      return handleDisplayObserve(store, profile, p, { conn })

    case 'display.lease.acquire':
      return handleDisplayLeaseAcquire(store, profile, p, { conn, afterSend })

    case 'display.lease.release':
      return handleDisplayLeaseRelease(store, profile, p, { conn, afterSend })

    case 'subagent.list':
      return store.chatViews.list(p, boundProfile)
    case 'session.worktrees':
      return store.chatViews.worktrees(p, boundProfile)
    case 'subagent.roster':
      return store.chatViews.roster(profile)

    case 'delegation.status':
      return { active: [] }

    case 'provider.auth.status':
      if (!isPlainObject(params ?? {}) || Object.keys(p).some((k) => k !== 'profile') ||
          (p.profile != null && typeof p.profile !== 'string')) {
        throw rpcRefusal('invalid_params')
      }
      if (!store.hasProfile(boundProfile) || !store.hasProfile(profile)) throw rpcRefusal('profile_mismatch')
      // Synthetic profiles have no watched OAuth credentials. Absent providers are omitted.
      return { providers: [] }

    case 'models.list':
    case 'model.options':
      return store.models

    case 'config.get': {
      const key = typeof p.key === 'string' ? p.key.trim() : ''
      if (key) {
        return { key, value: store.getConfigValue(key), config: store.config, values: store.config }
      }
      return { config: store.config, values: store.config }
    }

    case 'config.set':
      return handleConfigSet(store, p)

    case 'pet.info':
    case 'pet.info.meta':
      return { enabled: false }

    case 'plugins.manage':
      return { plugins: [] }

    case 'skills.list':
      return { skills: [] }

    case 'mcp.list':
    case 'mcp.servers.list':
      return { servers: [] }

    case 'mcp.servers.status':
      return { servers: [] }

    case 'connectors.list':
      return { available: true, connectors: [] }

    case 'connectors.catalog':
      return { connectors: [] }

    case 'connectors.accounts':
      return { accounts: [] }

    case 'agents.roster':
    case 'profiles.list': {
      // Omit description so Portal's agent card shows the canonical count subtitle
      // (e.g. "5 projects · 138 chats") instead of overriding it with prose.
      // Key order: ui_meta_revisions precedes ui_meta (519585b: tui_gateway/methods_profiles.py:253).
      const includeSessions = p.include_sessions === true
      const profiles = store.agents.map(({ description: _d, ui_meta, ...rest }) => {
        const revisions = { ...(store.profileUiMetaRevisions.get(rest.name) || {}) }
        const base = {
          ...rest,
          ui_meta_revisions: revisions,
          ui_meta: ui_meta && typeof ui_meta === 'object' ? ui_meta : {},
        }
        return includeSessions
          ? { ...base, canonical_session: null, worker_session: null, last_session: null }
          : base
      })
      return { profiles }
    }

    case 'profiles.describe': {
      const targetName = store.resolveProfile(p.name || p.profile || profile)
      const found = store.agents.find((a) => a.name === targetName) || null
      const clean = found ? (({ description: _d, ...rest }) => rest)(found) : null
      return { name: targetName, profile: clean, soul: store.profileSouls.get(targetName) || '' }
    }

    case 'profiles.configure': {
      // 519585b: tui_gateway/methods_profiles.py:66-78, 387-413, 497-680;
      // tui_gateway/contracts/profiles_vault_complete_foreign_subagents.py:280-326.
      const rawName = String(p.name ?? '').trim()
      if (!rawName) {
        throw { code: 4063, message: 'name required' }
      }
      const targetName = store.resolveProfile(rawName)
      const agent = store.agents.find((a) => a.name === targetName)
      if (!agent) {
        throw { code: 4064, message: `profile '${rawName}' not found` }
      }
      const isPlainObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v)
      const applied = {}
      if (isPlainObj(p.ui_meta)) {
        const incoming = p.ui_meta
        const encodedBytes = Buffer.byteLength(JSON.stringify(incoming), 'utf8')
        const expected = p.ui_meta_expected_revisions
        if (encodedBytes > 65536 || (expected !== undefined && expected !== null && !isPlainObj(expected))) {
          applied.ui_meta = false
        } else {
          let revisions = store.profileUiMetaRevisions.get(agent.name)
          if (!revisions) {
            revisions = {}
            store.profileUiMetaRevisions.set(agent.name, revisions)
          }
          const keys = Object.keys(incoming).filter(
            (k) => k !== '__proto__' && k !== 'constructor' && k !== 'prototype'
          )
          const conflicts = {}
          if (isPlainObj(expected)) {
            for (const key of keys) {
              const wanted = Object.prototype.hasOwnProperty.call(expected, key) ? expected[key] : null
              const actual = revisions[key] ?? 0
              if (!Number.isInteger(wanted) || wanted < 0 || wanted !== actual) {
                conflicts[key] = { expected: wanted, actual }
              }
            }
          }
          if (Object.keys(conflicts).length > 0) {
            applied.ui_meta = false
            applied.ui_meta_conflicts = conflicts
            applied.ui_meta_revisions = Object.fromEntries(keys.map((k) => [k, revisions[k] ?? 0]))
          } else {
            if (!isPlainObj(agent.ui_meta)) agent.ui_meta = {}
            for (const key of keys) {
              const value = incoming[key]
              if (value === null) {
                delete agent.ui_meta[key]
              } else if (value !== undefined) {
                agent.ui_meta[key] = structuredClone(value)
              }
              revisions[key] = (revisions[key] ?? 0) + 1
            }
            applied.ui_meta = true
            applied.ui_meta_revisions = Object.fromEntries(keys.map((k) => [k, revisions[k]]))
          }
        }
      }
      if (typeof p.soul === 'string') {
        store.profileSouls.set(agent.name, p.soul)
        applied.soul = true
      }
      if (typeof p.description === 'string') {
        agent.description = p.description.trim()
        agent.description_auto = false
        applied.description = true
      }
      const nextModel = String(p.model ?? '').trim()
      const nextProvider = String(p.provider ?? '').trim()
      if (nextModel && nextProvider) {
        agent.model = nextModel
        agent.provider = nextProvider
        applied.model = true
      }
      const cleanNames = (arr) => [...new Set(arr.map((v) => String(v).trim()).filter(Boolean))]
      if (
        Array.isArray(p.disabled_skills) ||
        Array.isArray(p.enabled_toolsets) ||
        Array.isArray(p.enabled_mcp_servers)
      ) {
        const caps = store.profileCapabilities.get(agent.name) || {}
        if (Array.isArray(p.disabled_skills)) {
          caps.disabled_skills = cleanNames(p.disabled_skills)
          applied.skills = true
        }
        if (Array.isArray(p.enabled_toolsets)) {
          caps.enabled_toolsets = cleanNames(p.enabled_toolsets)
          applied.toolsets = true
        }
        if (Array.isArray(p.enabled_mcp_servers)) {
          caps.enabled_mcp_servers = cleanNames(p.enabled_mcp_servers)
          applied.mcp_servers = true
        }
        store.profileCapabilities.set(agent.name, caps)
      }
      const appliedValues = Object.values(applied)
      const ok =
        appliedValues.length === 0
          ? true
          : appliedValues.every((v) => (v !== null && typeof v === 'object' ? Object.keys(v).length > 0 : Boolean(v)))
      return { ok, applied }
    }

    case 'setup.status':
      return { provider_configured: true, configured: true }

    case 'setup.runtime_check':
      return { ok: true, free_tier_route: false }

    case 'free_tier.status':
      return { available: false, enabled: false, has_guest: false, label: '', model: '', notice_pending: false }

    // Fail-open logged-out billing/subscription views (519585b: tui_gateway/methods_session.py:1726-1746,
    // tui_gateway/billing_view.py:80-220, tui_gateway/contracts/billing_delegation_pets.py:140-231).
    case 'billing.state':
      return {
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
      }

    case 'subscription.state':
      return {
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
      }

    case 'session.context_breakdown':
    case 'session.control.read':
    case 'prompt.history.list':
    case 'prompt.history.add':
    case 'inbox.list':
      if (store.inboxFaults?.[store.resolveProfile(p.profile || boundProfile)] === 'old') {
        throw { code: -32601, message: `Method not found: ${method}` }
      }
      const fault = store.inboxFaults?.[store.resolveProfile(p.profile || boundProfile)]
      if (fault && fault !== 'reject-read') throw rpcRefusal('storage_unavailable')
      return store.readChat(method, params, boundProfile)

    // gateway/session_inbox.py mark_read: only the named agent's own result.
    case 'inbox.read': {
      const owner = store.resolveProfile(p.profile || boundProfile)
      if (store.inboxFaults?.[owner] === 'reject-read') throw rpcRefusal('storage_unavailable')
      if (typeof p.session_id !== 'string' || !['undefined', 'boolean'].includes(typeof p.read)) {
        throw rpcRefusal('invalid_params')
      }
      const row = store.sessions.find((s) => s.id === p.session_id && s.profile === owner && s.model_config?.cron_inbox)
      if (!row) throw rpcRefusal('not_found')
      const read = p.read ?? true
      Object.assign(row, { unread: !read, last_read_at: read ? Date.now() / 1000 : 0 })
      afterSend.push(() => ctx?.emitSessionsChanged?.(owner, { sessionIds: [row.id] }))
      return { session_id: row.id, unread: !read }
    }

    case 'groups.list':
    case 'groups.list_all':
      return { groups: [] }

    case 'i18n.languages':
      return { languages: [{ code: 'en', label: 'English' }], current: 'en' }

    case 'wake.status':
      return { enabled: false, supported: false }

    case 'shared_metrics.status':
      return { enabled: false }

    case 'bot_relay.roster.sync':
      return { ok: true, bots: [] }

    case 'process.list': {
      const processes = [
        {
          id: 'index-compact-01',
          session_id: 'chat-bg-job',
          command: 'hermes index compact --sample',
          status: 'running',
          started_at: store.meta.reference_epoch_s - 600,
        },
      ]
      const hasSessionId = typeof p?.session_id === 'string' && p.session_id.length > 0
      const sessionId = hasSessionId ? p.session_id.replace(/^rt:/, '') : null
      return {
        processes: hasSessionId
          ? processes.filter((proc) => proc.session_id === sessionId)
          : processes,
      }
    }

    case 'slash.exec': {
      // 28e866ada7: gateway/session_commands.py + tui_gateway/contracts/tools_commands.py.
      const allowedSlashKeys = new Set(['session_id', 'command', 'profile', 'ask_owner', 'attachments'])
      for (const k of Object.keys(p)) {
        if (!allowedSlashKeys.has(k)) throw rpcRefusal('invalid_params', { field: k })
        if (k !== 'attachments' && p[k] !== undefined && typeof p[k] !== 'string') {
          throw rpcRefusal('invalid_params', { field: k })
        }
      }
      const rawSid = typeof p.session_id === 'string' ? p.session_id.trim() : ''
      const rawCmd = typeof p.command === 'string' ? p.command.trim() : ''
      const stripped = rawCmd.replace(/^\/+/, '').trim()
      if (!rawSid || !stripped) {
        throw rpcRefusal('invalid_params')
      }
      const spaceIdx = stripped.search(/\s/)
      const cmdName = (spaceIdx === -1 ? stripped : stripped.slice(0, spaceIdx)).toLowerCase()
      const cmdArg = spaceIdx === -1 ? '' : stripped.slice(spaceIdx).trim()
      const row = store.findSession(rawSid)
      if (!row) {
        throw rpcRefusal('not_found')
      }
      const reqProf = typeof p.profile === 'string' ? p.profile.trim() : ''
      if (reqProf && row.profile && store.resolveProfile(reqProf) !== store.resolveProfile(row.profile)) {
        throw rpcRefusal('profile_mismatch')
      }
      if (cmdName === 'status') {
        const live = store.liveSessions.find((s) => s.id === row.id || s.stored_session_id === row.id)
        const status = live?.status ?? (live?.running ? 'running' : 'idle')
        const model = row.model || store.models?.model || 'unknown'
        return {
          type: 'exec',
          output: `Session: ${row.id}\nStatus: ${status}\nModel: ${model}\nMessages: ${row.message_count ?? 0}`,
        }
      }
      if (cmdName === 'title') {
        if (!cmdArg) {
          return { type: 'exec', output: row.title ? `Title: ${row.title}` : 'No title set.' }
        }
        row.title = cmdArg
        store.revisions.set(row.id, store.getRevision(row.id) + 1)
        const targetProfile = row.profile || profile
        afterSend.push(() => ctx?.emitSessionsChanged?.(targetProfile, { sessionIds: [row.id] }))
        return { type: 'exec', output: `Title set to "${cmdArg}".` }
      }
      if (cmdName === 'compress' || cmdName === 'compact') {
        throw rpcRefusal('unsupported_command')
      }
      throw rpcRefusal('unsupported_command')
    }

    default:
      throw { code: -32601, message: `Method not found: ${method}` }
  }
}

function serveWebappStatic(req, res, webappDir, pathname, store) {
  const rel = pathname === '/' ? 'index.html' : pathname.replace(/^\/+/, '')
  const resolved = path.resolve(webappDir, rel)
  const isInside = resolved === webappDir || resolved.startsWith(webappDir + path.sep)
  let target = isInside && fs.existsSync(resolved) && fs.statSync(resolved).isFile() ? resolved : null

  if (!target && !path.extname(rel)) {
    const fallback = path.join(webappDir, 'index.html')
    if (fs.existsSync(fallback)) target = fallback
  }
  if (!target) {
    sendJson(res, 404, { detail: 'Not found' })
    return
  }

  const ext = path.extname(target).toLowerCase()
  const mime = MIME_TYPES[ext] || 'application/octet-stream'

  if (path.basename(target) === 'index.html') {
    let html = fs.readFileSync(target, 'utf8')
    const servingProfile = JSON.stringify(store.activeProfile || store.defaultProfile).replace(/<\//g, '<\\/')
    // Do NOT inject the raw session token into anonymous HTML; match web_server_dashboard.py:211-238.
    const bootstrap =
      `<script>` +
      `window.__HERMES_DASHBOARD_EMBEDDED_CHAT__=true;` +
      `window.__HERMES_BASE_PATH__="";` +
      `window.__HERMES_AUTH_REQUIRED__=false;` +
      `window.__HERMES_INITIAL_PROFILE__=${servingProfile};` +
      `window.__HERMES_UI_SURFACE__="webapp";` +
      `window.__HERMES_DASHBOARD_PROFILE__=${servingProfile};` +
      `</script>`
    if (html.includes('<head>')) {
      html = html.replace('<head>', `<head>\n    ${bootstrap}`)
    } else {
      html = bootstrap + html
    }
    const buf = Buffer.from(html, 'utf8')
    res.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Content-Length': buf.length,
      'Cache-Control': 'no-store',
    })
    res.end(buf)
    return
  }

  const buf = fs.readFileSync(target)
  res.writeHead(200, {
    'Content-Type': mime,
    'Content-Length': buf.length,
    'Cache-Control': rel.startsWith('assets/') ? 'public, max-age=31536000, immutable' : 'no-cache',
  })
  res.end(buf)
}

function sendLaunchPage(res) {
  const nonce = crypto.randomBytes(16).toString('base64url')
  const html =
    '<!doctype html><meta charset="utf-8"><meta name="referrer" content="no-referrer">' +
    '<title>Opening Hermes</title><p id="status">Opening Hermes...</p>' +
    `<script nonce="${nonce}">` +
    'const params=new URLSearchParams(location.hash.slice(1));' +
    'history.replaceState(null,"",location.pathname);' +
    'const ticket=params.get("ticket")||"";' +
    'const fail=()=>document.getElementById("status").textContent="Launch link invalid or already used.";' +
    'if(!/^[A-Za-z0-9_-]{43}$/.test(ticket)){fail();}else{' +
    'fetch("/webapp/window-session",{method:"POST",credentials:"same-origin",headers:{"X-Hermes-Window-Ticket":ticket}})' +
    '.then(r=>r.ok?r.json():Promise.reject()).then(({token})=>{' +
    'if(typeof token!=="string"||!token)throw new Error();' +
    'sessionStorage.setItem("hermes.webapp.session.v1:"+JSON.stringify([location.origin,""]),token);' +
    'const target=new URL("/",location.origin);target.search=params.get("query")||"";location.replace(target.href);' +
    '}).catch(fail);}</script>'
  const buf = Buffer.from(html, 'utf8')
  res.writeHead(200, {
    'Content-Type': 'text/html; charset=utf-8',
    'Content-Length': buf.length,
    'Cache-Control': 'no-store',
    'Referrer-Policy': 'no-referrer',
    'Content-Security-Policy': `default-src 'none'; script-src 'nonce-${nonce}'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'`,
  })
  res.end(buf)
}

const SCENARIO_PRESETS = {
  'idle-workspace': { profile: 'primary-agent', activeSessionId: null },
  'sidebar-nested-working': { profile: 'primary-agent', activeSessionId: null },
  'sidebar-pinned-items': { profile: 'primary-agent', activeSessionId: null },
  'rich-transcript': { profile: 'primary-agent', activeSessionId: 'chat-rich' },
  'rich-transcript-links': { profile: 'primary-agent', activeSessionId: 'chat-rich' },
  'long-transcript': {
    profile: 'primary-agent',
    activeSessionId: 'chat-rich',
    clearPendingApprovals: true,
    longTranscriptTurns: 18,
  },
  'clarify-pending': {
    profile: 'primary-agent',
    activeSessionId: 'chat-rich',
    clearPendingApprovals: true,
    pendingClarify: {
      sessionId: 'chat-rich',
      request_id: 'clr_rich_001',
      running: true,
      questions: [
        {
          qid: 'q1',
          question: 'Which layer should enforce the visibility filter?',
          choices: [
            'Both REST and sidebar caches (Recommended)',
            'REST endpoints only',
            'Sidebar cache only',
          ],
          multi_select: false,
        },
      ],
    },
  },
  'composer-attachments': { profile: 'primary-agent', activeSessionId: 'chat-rich' },
  'overview-plain-1': { profile: 'primary-agent', activeSessionId: 'chat-one-item' },
  'overview-plain-36': { profile: 'primary-agent', activeSessionId: 'chat-many-items' },
  'overview-bot-screen-off': {
    profile: 'bot-agent',
    activeSessionId: 'bot-chat-001',
    displayStatus: {
      'bot-agent': { supported: true, installed: true, running: false },
    },
  },
  'toast-visible': {
    profile: 'primary-agent',
    activeSessionId: 'chat-rich',
    toast: { level: 'info', title: 'Synthetic notification', message: 'Fixture toast preview.' },
  },
  'full-chat-with-overview': { profile: 'primary-agent', activeSessionId: 'chat-rich' },
}

function buildGatewayConnectionsRegistry(store) {
  return {
    version: 1,
    primary: 'local',
    lastUsed: 'local',
    launchMode: 'local',
    connections: [
      {
        id: 'local',
        kind: 'local',
        label: store.meta.host.hostname,
        host: store.meta.host.hostname,
        installId: store.meta.host.install_id,
      },
    ],
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2))
  const rawFixture = fs.readFileSync(opts.fixture, 'utf8')
  const pristineFixture = JSON.parse(rawFixture)
  let store = new FixtureStore(structuredClone(pristineFixture))
  let scenarioSeq = 1
  const tickets = new TicketStore()
  const activeWs = new Set()
  let sessionsBroadcastSeq = 0
  let projectsBroadcastSeq = 0
  const sessionChangeSeqs = new Map()
  const projectChangeSeqs = new Map()

  function hasProfileMismatch(row, rawProfile) {
    const reqProf = typeof rawProfile === 'string' ? rawProfile.trim() : ''
    const rowProf = typeof row?.profile === 'string' ? row.profile.trim() : ''
    if (!reqProf || !rowProf) return false
    return store.resolveProfile(reqProf) !== store.resolveProfile(rowProf)
  }

  function broadcastGlobalEvent(type, payload) {
    for (const wsConn of activeWs) {
      sendGlobalEvent(wsConn, type, payload)
    }
  }

  function nextProfileChangeSeq(map, prof) {
    const next = (map.get(prof) || 0) + 1
    map.set(prof, next)
    return next
  }

  // 28e866ada7: tui_gateway/contracts/events.py + tui_gateway/change_watcher.py.
  function emitSessionsChanged(rawProfile, { sessionIds = [], deletedIds = [], treeChanged = false } = {}) {
    const prof = store.resolveProfile(rawProfile)
    const entry = {
      profile: prof,
      seq: nextProfileChangeSeq(sessionChangeSeqs, prof),
      full_refresh: false,
      tree_changed: Boolean(treeChanged),
    }
    if (sessionIds.length > 0) entry.session_ids = sessionIds
    if (deletedIds.length > 0) entry.deleted_ids = deletedIds
    broadcastGlobalEvent('sessions.changed', {
      profiles: [prof],
      changes: [entry],
      broadcast_id: `${REPLAY_EPOCH}:${++sessionsBroadcastSeq}`,
    })
  }

  function emitProjectsChanged(rawProfile) {
    const prof = store.resolveProfile(rawProfile)
    const seq = nextProfileChangeSeq(projectChangeSeqs, prof)
    broadcastGlobalEvent('projects.changed', {
      profiles: [prof],
      profile_seqs: { [prof]: seq },
      full_refresh: true,
      broadcast_id: `${REPLAY_EPOCH}:${++projectsBroadcastSeq}`,
    })
  }

  function emitCronChanged() {
    broadcastGlobalEvent('cron.changed', {})
  }

  if (opts.serveWebapp && !fs.existsSync(opts.serveWebapp)) {
    throw new Error(`--serve-webapp directory not found: ${opts.serveWebapp}`)
  }

  let setup = null
  const server = http.createServer(async (req, res) => {
    try {
      if (bench.traffic) {
        bench.traffic.request(req, res, store)
        res._offersGzip = /\bgzip\b/.test(String(req.headers['accept-encoding'] || ''))
      }
      applyCors(req, res)
      const method = req.method || 'GET'
      if (method === 'OPTIONS') {
        res.writeHead(204)
        res.end()
        return
      }

      const url = new URL(req.url || '/', 'http://127.0.0.1')
      const pathname = url.pathname
      const q = url.searchParams
      const verified =
        hasValidToken(req.headers, opts.token) || spendNativeTicket(req.headers['x-hermes-gateway-ticket'], false)

      // ── Wings scenario control hook (token-gated, resets fixture state) ────
      if (method === 'POST' && pathname === '/__wings__/scenario') {
        if (!verified) {
          sendJson(res, 401, { detail: 'Unauthorized' })
          return
        }
        const body = await readJsonBody(req)
        if (!isPlainObject(body)) {
          sendJson(res, 400, { detail: 'JSON body must be an object' })
          return
        }
        const shouldReset = body.reset !== false
        if (shouldReset) {
          store.clearAllTurns()
          store = new FixtureStore(structuredClone(pristineFixture))
        }
        scenarioSeq += 1
        const scenarioName = typeof body.scenario === 'string' ? body.scenario.trim() : ''
        const preset = scenarioName ? (SCENARIO_PRESETS[scenarioName] || null) : null
        const theme = body.theme === 'light' ? 'light' : body.theme === 'dark' ? 'dark' : store.activeTheme
        store.activeScenario = scenarioName || null
        store.activeTheme = theme

        const requestedProfile = body.profile ?? body.agent ?? preset?.profile
        if (requestedProfile !== undefined && requestedProfile !== null && requestedProfile !== '') {
          const resolved = store.resolveProfile(requestedProfile)
          if (store.hasProfile(resolved)) {
            store.activeProfile = resolved
          }
        }

        if (Object.prototype.hasOwnProperty.call(body, 'active_session_id')) {
          store.activeSessionId = body.active_session_id ? String(body.active_session_id) : null
        } else if (Object.prototype.hasOwnProperty.call(body, 'session_id')) {
          store.activeSessionId = body.session_id ? String(body.session_id) : null
        } else if (preset && Object.prototype.hasOwnProperty.call(preset, 'activeSessionId')) {
          store.activeSessionId = preset.activeSessionId
        }

        const displayPatches = [preset?.displayStatus, body.display_status].filter(
          (v) => v && typeof v === 'object' && !Array.isArray(v)
        )
        for (const patchMap of displayPatches) {
          for (const [pname, fields] of Object.entries(patchMap)) {
            if (fields && typeof fields === 'object' && store.displayStatus[pname]) {
              store.displayStatus[pname] = { ...store.displayStatus[pname], ...fields }
            }
          }
        }

        if (Object.prototype.hasOwnProperty.call(body, 'toast')) {
          store.pendingToast = body.toast || null
        } else if (preset && Object.prototype.hasOwnProperty.call(preset, 'toast')) {
          store.pendingToast = preset.toast
        }

        if (preset?.clearPendingApprovals) {
          store.pendingApprovals = {}
        }

        if (preset?.pendingClarify) {
          const targetSid = preset.pendingClarify.sessionId || store.activeSessionId
          if (targetSid) {
            store.pendingClarifies[targetSid] = {
              request_id: preset.pendingClarify.request_id,
              running: Boolean(preset.pendingClarify.running),
              questions: structuredClone(preset.pendingClarify.questions),
            }
            const row = store.sessionsById.get(targetSid)
            const existing = structuredClone(store.getMessages(targetSid) || [])
            const nextId = existing.reduce((m, msg) => Math.max(m, Number(msg.id || 0)), 3000) + 1
            existing.push({
              id: nextId,
              row_id: nextId,
              session_id: targetSid,
              role: 'user',
              content: 'Proceed with wiring the visibility filter across the app.',
              timestamp: store.meta.reference_epoch_s - 20,
            })
            existing.push({
              id: nextId + 1,
              row_id: nextId + 1,
              session_id: targetSid,
              role: 'assistant',
              content: '',
              tool_calls: [
                {
                  id: preset.pendingClarify.request_id,
                  type: 'function',
                  function: {
                    name: 'clarify',
                    arguments: JSON.stringify({ questions: preset.pendingClarify.questions }),
                  },
                },
              ],
              timestamp: store.meta.reference_epoch_s - 10,
            })
            store.messages.set(targetSid, existing)
            if (row) {
              row.message_count = existing.length
              if (preset.pendingClarify.running && !store.liveSessions.some((s) => s.id === targetSid)) {
                store.liveSessions.push({
                  current: true,
                  id: targetSid,
                  stored_session_id: targetSid,
                  session_key: `desktop:${row.profile}:${targetSid}`,
                  profile: row.profile,
                  title: row.title || '',
                  preview: row.preview || '',
                  source: row.source || 'desktop',
                  model: row.model || store.models.model,
                  started_at: row.started_at,
                  last_active: store.meta.reference_epoch_s - 10,
                  turn_started_at: store.meta.reference_epoch_s - 20,
                  message_count: existing.length,
                  status: 'working',
                  running: true,
                })
              }
            }
          }
        }

        if (preset?.longTranscriptTurns && store.activeSessionId) {
          const sid = store.activeSessionId
          const row = store.sessionsById.get(sid)
          const existing = structuredClone(store.getMessages(sid) || [])
          const baseEpoch = (row?.started_at || store.meta.reference_epoch_s - 3600) - preset.longTranscriptTurns * 120
          const generated = []
          let nextId = 800001
          for (let i = 1; i <= preset.longTranscriptTurns; i += 1) {
            const label = String(i).padStart(2, '0')
            generated.push({
              id: nextId,
              row_id: nextId,
              session_id: sid,
              role: 'user',
              content: `Checkpoint ${label}: verify deterministic ordering and pagination boundaries for batch ${label} across the cached sidebar projection.`,
              timestamp: baseEpoch + (i - 1) * 120,
            })
            nextId += 1
            generated.push({
              id: nextId,
              row_id: nextId,
              session_id: sid,
              role: 'assistant',
              content:
                `Completed synthetic audit for checkpoint ${label}.\n\n` +
                `- Confirmed \`is_visible_session()\` excludes archived, hidden, and delegated subagent entries before computing row totals.\n` +
                `- Verified pinned rows stay deduplicated against the recents page window when offset advances past slice ${label}.\n` +
                `- Recorded deterministic timestamp \`${baseEpoch + (i - 1) * 120 + 45}\` with zero stale cache diffs.`,
              timestamp: baseEpoch + (i - 1) * 120 + 45,
            })
            nextId += 1
          }
          const combined = [...generated, ...existing]
          store.messages.set(sid, combined)
          if (row) row.message_count = combined.length
        }

        const seededPrefs = {
          'hermes.desktop.agentShell.v1': 'true',
          'hermes-desktop-mode-v1': theme,
          'hermes-desktop-theme-v2': 'portal',
          'hermes.desktop.guidance.v1': JSON.stringify({ firstTimeSplash: 'seen', renameSplash: 'not_applicable' }),
        }
        if (body.ui_preferences && typeof body.ui_preferences === 'object') {
          for (const [k, v] of Object.entries(body.ui_preferences)) {
            if (v === null) delete seededPrefs[k]
            else seededPrefs[k] = String(v)
          }
        }
        store.uiPreferences = { version: 1, generation: String(scenarioSeq), values: seededPrefs }

        sendJson(
          res,
          200,
          {
            ok: true,
            scenario: store.activeScenario,
            known_scenario: Boolean(preset),
            state_id: typeof body.state_id === 'string' ? body.state_id : null,
            active_profile: store.activeProfile,
            active_session_id: store.activeSessionId,
            theme: store.activeTheme,
            toast: store.pendingToast,
            reset: shouldReset,
          },
          { 'Cache-Control': 'no-store' }
        )
        return
      }

      // ── A Hermes without a model provider (`mock_setup.mjs`), and what was asked of it ──
      if (pathname === '/__wings__/setup' && (method === 'POST' || method === 'GET')) {
        if (!verified) {
          sendJson(res, 401, { detail: 'Unauthorized' })
          return
        }
        if (method === 'POST') {
          const patch = await readJsonBody(req)
          if (setup && patch.reset === false) {
            delete patch.reset
            patchSetup(setup, patch)
          } else {
            delete patch.reset
            setup = createSetup(patch)
          }
        }
        sendJson(res, 200, setup ? { state: setup.state, seen: setup.seen, saved: setup.saved } : { state: null, seen: [], saved: [] })
        return
      }

      // ── A dropped network: every socket goes away without a close frame ──
      if (method === 'POST' && pathname === '/__wings__/drop' && verified) {
        for (const conn of [...activeWs]) conn.socket.destroy()
        sendJson(res, 200, { ok: true })
        return
      }

      // ── File, fail to read or answer late, Inbox results of one agent ──
      if (method === 'POST' && pathname === '/__wings__/inbox') {
        if (!verified) {
          sendJson(res, 401, { detail: 'Unauthorized' })
          return
        }
        const { items = [], faults, delays } = await readJsonBody(req)
        if (faults) store.inboxFaults = faults
        if (faults?.dropFirstRead) store.dropFirstRead = true
        if (delays) store.inboxDelays = delays
        for (const { profile, id, job_name, preview = '', delivered_at, unread = true, running = false } of items) {
          const row = {
            id, profile, title: job_name, preview, source: 'cron', started_at: delivered_at - 10,
            ended_at: running ? null : delivered_at, last_active: delivered_at, last_read_at: 0, message_count: 1,
            unread, archived: false, hidden: false,
            model_config: { cron_inbox: { job_id: `job-${id}`, job_name, delivered_at, preview } },
          }
          store.sessions.unshift(row)
          store.messages.set(id, [])
          emitSessionsChanged(profile, { sessionIds: [id] })
        }
        sendJson(res, 200, { ok: true })
        return
      }

      // ── Push one `sessions.changed` event, as a running chat elsewhere would ──
      if (method === 'POST' && pathname === '/__wings__/sessions-changed') {
        if (!verified) {
          sendJson(res, 401, { detail: 'Unauthorized' })
          return
        }
        emitSessionsChanged(store.activeProfile, { sessionIds: [store.activeSessionId].filter(Boolean) })
        sendJson(res, 200, { ok: true })
        return
      }

      // ── Webapp handoff & static routes (outside /api) ──────────────────────
      if (opts.serveWebapp && method === 'GET' && pathname === '/webapp/launch') {
        sendLaunchPage(res)
        return
      }
      if (opts.serveWebapp && method === 'POST' && pathname === '/webapp/window-session') {
        const origin = req.headers.origin
        const host = req.headers.host
        let originHost = ''
        if (origin) {
          try {
            originHost = new URL(origin).host
          } catch {
            originHost = ''
          }
        }
        if (!originHost || !host || originHost !== host) {
          sendJson(res, 403, { detail: 'Same-origin required' })
          return
        }
        const wt = String(req.headers['x-hermes-window-ticket'] || '')
        if (!tickets.consumeWindow(wt)) {
          sendJson(res, 403, { detail: 'Window ticket expired or already used' })
          return
        }
        sendJson(res, 200, { token: opts.token }, { 'Cache-Control': 'no-store' })
        return
      }

      // ── Public API routes (matches PUBLIC_API_PATHS) ───────────────────────
      if (method === 'GET' && pathname === '/api/health') {
        sendJson(res, 200, {
          ok: true,
          version: store.meta.host.version,
          displayVersion: store.meta.host.display_version,
          commit: store.meta.host.commit,
          auth_required: false,
        })
        return
      }
      if (method === 'GET' && pathname === '/api/status') {
        sendJson(res, 200, buildStatusPayload(store, verified, false))
        return
      }
      if (method === 'GET' && pathname === '/api/auth/providers') {
        sendJson(res, 200, {
          providers: [{ name: 'nous', display_name: 'Nous Research', supports_password: false }],
        })
        return
      }
      if (method === 'GET' && pathname === '/api/config/defaults') {
        sendJson(res, 200, store.config)
        return
      }
      if (method === 'GET' && pathname === '/api/config/schema') {
        sendJson(res, 200, { category_order: [], fields: {} })
        return
      }
      if (method === 'GET' && pathname === '/api/model/info') {
        const cap = store.models.providers[0].capabilities[store.models.model]
        sendJson(res, 200, {
          model: store.models.model,
          provider: store.models.provider,
          auto_context_length: cap.context_window,
          config_context_length: 0,
          effective_context_length: cap.context_window,
          capabilities: cap,
        })
        return
      }
      if (method === 'GET' && pathname === '/api/dashboard/themes') {
        sendJson(res, 200, {
          active: 'default',
          themes: [{ name: 'default', label: 'Default', description: 'Built-in default theme' }],
        })
        return
      }
      if (method === 'GET' && pathname === '/api/dashboard/plugins') {
        sendJson(res, 200, [])
        return
      }

      // ── Auth gate for all remaining /api/* routes ──────────────────────────
      if (pathname.startsWith('/api/')) {
        if (!PUBLIC_API_PATHS.has(pathname) && !verified) {
          sendJson(res, 401, { detail: 'Unauthorized' })
          return
        }

        // Auth & identity
        if (method === 'GET' && pathname === '/api/auth/me') {
          sendJson(res, 200, {
            ok: true,
            authenticated: true,
            user_id: 'test-user',
            email: 'user@example.test',
            provider: 'session-token',
          })
          return
        }

        // Single-use 30s WebSocket ticket (hermes_cli/dashboard_auth/routes.py:686,
        // wings-protocol::http_proxy::WS_TICKET_PATH, transport::connection::oauth_ticket_once).
        if (method === 'POST' && pathname === '/api/auth/ws-ticket') {
          await readRawBody(req)
          const reqProfile = q.get('profile') ? store.resolveProfile(q.get('profile')) : store.defaultProfile
          if (!store.hasProfile(reqProfile)) {
            sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
            return
          }
          const minted = tickets.mintSocket('gateway', reqProfile)
          sendJson(res, 200, minted, { 'Cache-Control': 'no-store' })
          return
        }

        // One-use window ticket minting for /webapp/launch handoff (webapp.py:135-142)
        if (method === 'POST' && pathname === '/api/webapp/window-ticket') {
          if (!opts.serveWebapp) {
            sendJson(res, 404, { detail: 'Webapp serving is not enabled' })
            return
          }
          const ticket = tickets.mintWindow(300)
          sendJson(res, 200, { ticket }, { 'Cache-Control': 'no-store' })
          return
        }

        // WebSocket ticket minting (single and batch; 519585b: web_session_sockets.py:76-119, webapp.py:208-224,332-364).
        if (method === 'POST' && pathname === '/api/webapp/socket-ticket') {
          const rawBuf = await readRawBody(req, MAX_BATCH_TICKET_BODY_BYTES)
          const rawText = rawBuf.toString('utf8').trim()
          let body = {}
          if (rawText) {
            try {
              body = JSON.parse(rawText)
            } catch {
              sendJson(res, 400, { detail: 'Batch ticket body is not JSON' })
              return
            }
            if (!isPlainObject(body)) {
              sendJson(res, 400, { detail: 'Batch ticket body must be an object' })
              return
            }
          }
          const querySocket = String(q.get('socket') || '').trim()
          const rawPlugin = q.get('plugin')
          const rawConnId = q.get('connection_id')
          const hasPlugin = rawPlugin !== null && rawPlugin !== ''
          const hasConnId = rawConnId !== null && rawConnId !== ''
          const bodyKeys = Object.keys(body)

          if (bodyKeys.length > 0) {
            const { count, sockets } = body
            let names
            if (count !== undefined && count !== null) {
              if (sockets !== undefined && sockets !== null) {
                sendJson(res, 400, { detail: 'Batch ticket takes {sockets: [...]} or {socket, count}, not both' })
                return
              }
              if (!Number.isInteger(count) || count < 1) {
                sendJson(res, 400, { detail: 'count must be a positive integer' })
                return
              }
              if (count > MAX_BATCH_TICKETS) {
                sendJson(res, 429, { detail: `at most ${MAX_BATCH_TICKETS} tickets per request` })
                return
              }
              const target = body.socket === undefined || body.socket === null || body.socket === '' ? querySocket : body.socket
              if (typeof target !== 'string' || !VALID_SOCKETS.has(target)) {
                sendJson(res, 400, { detail: 'Unknown socket' })
                return
              }
              names = Array.from({ length: count }, () => target)
            } else {
              if (!Array.isArray(sockets) || sockets.length === 0) {
                sendJson(res, 400, { detail: 'Batch ticket needs {sockets: [...]} or {socket, count}' })
                return
              }
              if (sockets.length > MAX_BATCH_TICKETS) {
                sendJson(res, 429, { detail: `at most ${MAX_BATCH_TICKETS} tickets per request` })
                return
              }
              for (const s of sockets) {
                if (typeof s !== 'string' || !VALID_SOCKETS.has(s)) {
                  sendJson(res, 400, { detail: `Unknown socket: ${s}` })
                  return
                }
              }
              names = sockets
            }
            if (rawPlugin !== null || rawConnId !== null) {
              sendJson(res, 400, { detail: 'Plugin and connection scopes are minted one ticket per request' })
              return
            }
            const reqProfile = q.get('profile') ? store.resolveProfile(q.get('profile')) : store.defaultProfile
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
            const minted = names.map((s) => ({ socket: s, ...tickets.mintSocket(s, reqProfile) }))
            sendJson(res, 200, { tickets: minted, ttl_seconds: TICKET_TTL_SECONDS }, { 'Cache-Control': 'no-store' })
            return
          }

          if (!VALID_SOCKETS.has(querySocket)) {
            sendJson(res, 400, { detail: 'Unknown socket' })
            return
          }
          if (hasPlugin && !PLUGIN_ID_RE.test(rawPlugin)) {
            sendJson(res, 400, { detail: 'Invalid plugin id' })
            return
          }
          let validatedConnId = null
          if (hasConnId) {
            if (querySocket !== 'relay' || !hasPlugin) {
              sendJson(res, 400, { detail: 'Connection scope is only valid for relayed plugin tickets' })
              return
            }
            const trimmedConn = rawConnId.trim()
            if (!trimmedConn || trimmedConn === 'local' || trimmedConn.length > 128 || /[/\\?#]/.test(trimmedConn)) {
              sendJson(res, 400, { detail: 'Invalid connection id' })
              return
            }
            validatedConnId = trimmedConn
          }
          const isRelayedPlugin = querySocket === 'relay' && hasPlugin
          const reqProfile = q.get('profile') ? store.resolveProfile(q.get('profile')) : store.defaultProfile
          if (!isRelayedPlugin && !store.hasProfile(reqProfile)) {
            sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
            return
          }
          const minted = tickets.mintSocket(querySocket, reqProfile)
          const payload = { ...minted }
          if (hasPlugin) payload.plugin = rawPlugin
          if (validatedConnId !== null) payload.connection_id = validatedConnId
          sendJson(res, 200, payload, { 'Cache-Control': 'no-store' })
          return
        }

        // Profiles / agents
        if (method === 'GET' && pathname === '/api/profiles') {
          sendJson(res, 200, { profiles: store.agents, unfinished_deletes: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/profiles/active') {
          sendJson(res, 200, { active: store.activeProfile, current: store.activeProfile })
          return
        }
        const profileSoulMatch = /^\/api\/profiles\/([^/]+)\/soul$/.exec(pathname)
        if (method === 'GET' && profileSoulMatch) {
          sendJson(res, 200, { content: '' })
          return
        }

        // Cross-profile batched sidebar sessions
        if (method === 'GET' && pathname === '/api/profiles/sessions/sidebar') {
          const recentsProfile = store.resolveProfile(q.get('recents_profile') || 'all', { allowAll: true })
          const recentsLimit = Math.min(500, Math.max(1, Number(q.get('recents_limit') || 200)))
          const cronLimit = Math.min(500, Math.max(1, Number(q.get('cron_limit') || 50)))
          const messagingLimit = Math.min(500, Math.max(1, Number(q.get('messaging_limit') || 100)))
          const recentsExclude = csvParam(q.get('recents_exclude'))
          const messagingExclude = csvParam(q.get('messaging_exclude'))

          const targetProfiles =
            recentsProfile === 'all' ? store.agents.map((a) => a.name) : store.hasProfile(recentsProfile) ? [recentsProfile] : []

          const recentsAll = []
          const cronAll = []
          const messagingAll = []
          const profilesTruncated = {}
          const profilesUsage = {}

          for (const pname of targetProfiles) {
            const rec = store.filterSessions({
              profile: pname,
              archived: 'exclude',
              minMessages: 1,
              excludeSources: recentsExclude,
            })
            profilesTruncated[pname] = rec.length > recentsLimit
            profilesUsage[pname] = store.usageTotalsFor(pname)
            recentsAll.push(...store.pinnedWindow(rec, 0, recentsLimit))

            const cr = store.filterSessions({
              profile: pname,
              archived: 'exclude',
              minMessages: 1,
              source: 'cron',
            })
            cronAll.push(...cr.slice(0, cronLimit))

            const msg = store.filterSessions({
              profile: pname,
              archived: 'exclude',
              minMessages: 1,
              excludeSources: messagingExclude,
            })
            messagingAll.push(...msg.slice(0, messagingLimit))
          }

          recentsAll.sort((a, b) => store.recency(b) - store.recency(a) || a.id.localeCompare(b.id))
          sendConditionalJson(req, res, {
            recents: {
              sessions: store.pinnedWindow(recentsAll, 0, recentsLimit),
              profiles_truncated: profilesTruncated,
              profiles_usage: profilesUsage,
            },
            cron: { sessions: cronAll.slice(0, cronLimit) },
            messaging: { sessions: messagingAll.slice(0, messagingLimit), total: messagingAll.length },
            errors: [],
            storage: {},
          })
          return
        }

        // Cross-profile sessions list
        if (method === 'GET' && pathname === '/api/profiles/sessions') {
          const archived = q.get('archived') || 'exclude'
          const order = q.get('order') || 'recent'
          if (!['exclude', 'only', 'include'].includes(archived)) {
            sendJson(res, 400, { detail: 'archived must be one of: exclude, only, include' })
            return
          }
          if (!['created', 'recent'].includes(order)) {
            sendJson(res, 400, { detail: 'order must be one of: created, recent' })
            return
          }
          const limit = Math.min(500, Math.max(0, Number(q.get('limit') ?? 20)))
          const offset = Math.max(0, Number(q.get('offset') ?? 0))
          const minMessages = Math.max(0, Number(q.get('min_messages') ?? 0))
          const profile = store.resolveProfile(q.get('profile') || 'all', { allowAll: true })
          const rows = store.filterSessions({
            profile,
            archived,
            minMessages,
            source: q.get('source') || null,
            sources: csvParam(q.get('sources')),
            excludeSources: csvParam(q.get('exclude_sources')),
            excludePinned: q.get('exclude_pinned') === 'true' || q.get('exclude_pinned') === '1',
            includeHidden: q.get('include_hidden') === 'true' || q.get('include_hidden') === '1',
            search: q.get('search') || '',
            order,
          })
          const window = store.pinnedWindow(rows, offset, limit)
          sendConditionalJson(req, res, {
            sessions: window.map(listRow),
            total: rows.length,
            profile_totals: store.profileTotals(rows),
            limit,
            offset,
            errors: [],
            storage: {},
            ...(q.get('search') ? { search: q.get('search').trim().toLowerCase() } : {}),
          })
          return
        }

        // Cross-profile project tree
        if (method === 'GET' && pathname === '/api/profiles/projects/tree') {
          const previewLimit = Math.max(0, Math.min(200, Number(q.get('preview_limit') ?? 3)))
          const profile = q.get('profile') ? store.resolveProfile(q.get('profile'), { allowAll: true }) : 'all'
          const tree = store.buildProjectTree(profile, { previewLimit })
          sendConditionalJson(req, res, { ...tree, active_id: null, errors: [] })
          return
        }

        if (method === 'POST' && pathname === '/api/profiles/sessions/pull-requests') {
          const body = await readJsonBody(req)
          const ids = Array.isArray(body.ids) ? body.ids : []
          const pullRequests = {}
          if (ids.includes('chat-rich')) {
            pullRequests['chat-rich'] = { number: 252, url: 'https://github.com/acme/widget-app/pull/252' }
          }
          sendJson(res, 200, { pull_requests: pullRequests, scanned: ids })
          return
        }

        // Single-profile sessions list
        if (method === 'GET' && pathname === '/api/sessions') {
          const archived = q.get('archived') || 'exclude'
          const order = q.get('order') || 'created'
          if (!['exclude', 'only', 'include'].includes(archived)) {
            sendJson(res, 400, { detail: 'archived must be one of: exclude, only, include' })
            return
          }
          if (!['created', 'recent'].includes(order)) {
            sendJson(res, 400, { detail: 'order must be one of: created, recent' })
            return
          }
          const rawLimit = q.get('limit')
          const parsedLimit = rawLimit === null || rawLimit === '' ? 20 : Number(rawLimit)
          if (!Number.isInteger(parsedLimit) || parsedLimit < 0) {
            sendJson(res, 400, { detail: 'limit must be a non-negative integer' })
            return
          }
          const limit = Math.min(100, parsedLimit)
          const offset = Math.max(0, Number(q.get('offset') ?? 0))
          const profile = store.resolveProfile(q.get('profile'))
          const rows = store.filterSessions({
            profile,
            archived,
            minMessages: Math.max(0, Number(q.get('min_messages') ?? 0)),
            source: q.get('source') || null,
            sources: csvParam(q.get('sources')),
            excludeSources: csvParam(q.get('exclude_sources')),
            includeHidden: q.get('include_hidden') === 'true' || q.get('include_hidden') === '1',
            cwdPrefix: q.get('cwd_prefix') || null,
            order,
          })
          sendConditionalJson(req, res, {
            sessions: store.pinnedWindow(rows, offset, limit).map(listRow),
            total: rows.length,
            limit,
            offset,
            storage: {},
          })
          return
        }

        if (method === 'GET' && pathname === '/api/sessions/search') {
          const queryText = (q.get('q') || '').trim()
          if (!queryText) {
            sendJson(res, 200, { results: [] })
            return
          }
          const profile = q.get('profile') ? store.resolveProfile(q.get('profile'), { allowAll: true }) : 'all'
          const limit = Math.min(100, Math.max(1, Number(q.get('limit') ?? 20)))
          const rows = store.filterSessions({
            profile,
            archived: 'include',
            search: queryText,
            order: 'recent',
          })
          sendJson(res, 200, {
            results: rows.slice(0, limit).map((r) => ({
              ...r,
              session_id: r.id,
              lineage_root: r._lineage_root_id || r.id,
              snippet: r.preview || r.title || r.id,
              session_started: r.started_at,
            })),
          })
          return
        }

        if (method === 'GET' && pathname === '/api/sessions/stats') {
          const profile = store.resolveProfile(q.get('profile'))
          const all = store.sessions.filter((s) => s.profile === profile)
          const bySource = {}
          for (const s of all) {
            bySource[s.source] = (bySource[s.source] || 0) + 1
          }
          sendJson(res, 200, {
            total: all.length,
            active_store: all.filter((s) => store.isActiveVisible(s)).length,
            archived: all.filter((s) => s.archived).length,
            hidden: all.filter((s) => s.hidden).length,
            subagent: all.filter((s) => store.isDelegatedSubagent(s)).length,
            messages: all.reduce((sum, s) => sum + (s.message_count || 0), 0),
            by_source: bySource,
          })
          return
        }

        if (method === 'GET' && pathname === '/api/sessions/empty/count') {
          sendJson(res, 200, { count: 0 })
          return
        }

        if (method === 'POST' && pathname === '/api/sessions/owner-backfill') {
          sendJson(res, 200, { ok: true, stamped: 0, profile: store.defaultProfile })
          return
        }

        // Session detail / messages / timeline / mutations
        const msgSingleMatch = /^\/api\/sessions\/([^/]+)\/messages\/(\d+)$/.exec(pathname)
        if (method === 'GET' && msgSingleMatch) {
          const sid = decodePathParam(msgSingleMatch[1])
          const mid = Number(msgSingleMatch[2])
          const row = store.sessionsById.get(sid)
          const msgs = store.getMessages(sid)
          const found = msgs?.find((m) => m.id === mid || m.row_id === mid)
          if (!row || !found) {
            sendJson(res, 404, { detail: 'Message not found' })
            return
          }
          sendJson(res, 200, { session_id: sid, profile: row.profile, message: found })
          return
        }

        const msgsMatch = /^\/api\/sessions\/([^/]+)\/messages$/.exec(pathname)
        if (method === 'GET' && msgsMatch) {
          const toolLimit = toolPreviewLimit(q)
          const sid = decodePathParam(msgsMatch[1])
          const row = store.sessionsById.get(sid)
          const msgs = store.getMessages(sid)
          if (!row || !msgs) {
            sendJson(res, 404, { detail: 'Session not found' })
            return
          }
          const rawLimit = q.get('limit')
          const cursor = q.get('before_cursor')
          const offset = Math.max(0, Number(cursor?.replace(/^off-/, '') ?? q.get('offset') ?? 0))
          const reqOrder = q.get('order')
          const latestPage = cursor !== null || reqOrder === 'latest' || (reqOrder === null && rawLimit === null)
          const limit = rawLimit === null ? 500 : Math.min(500, Math.max(0, Number(rawLimit)))

          let slice
          let hasMore = false
          if (latestPage) {
            const end = Math.max(0, msgs.length - offset)
            const start = Math.max(0, end - limit)
            slice = msgs.slice(start, end)
            hasMore = start > 0
          } else {
            slice = msgs.slice(offset, offset + limit)
          }
          const pagination = {
            limit,
            offset,
            order: reqOrder || (latestPage ? 'latest' : 'oldest'),
            returned: slice.length,
          }
          if (latestPage) {
            pagination.has_more = hasMore
            pagination.next_cursor = bench.on && hasMore ? `off-${offset + slice.length}` : null
          }
          sendConditionalJson(req, res, {
            session_id: sid,
            profile: row.profile,
            messages: previewTools(slice, toolLimit),
            pagination,
          })
          return
        }

        const snapMatch = /^\/api\/sessions\/([^/]+)\/mutation-snapshot$/.exec(pathname)
        if (method === 'GET' && snapMatch) {
          const sid = decodePathParam(snapMatch[1])
          const row = store.sessionsById.get(sid)
          if (row && hasProfileMismatch(row, q.get('profile'))) {
            sendJson(res, 404, { detail: 'Session not found' })
            return
          }
          const revision = row ? store.getRevision(sid) : 0
          const generation = row ? store.getGeneration(sid) : null
          sendJson(res, 200, {
            session_id: sid,
            exists: Boolean(row),
            runtime_revision: revision,
            runtime_generation: generation,
            // Compatibility aliases alongside canonical 519585b fields above.
            revision,
            generation,
            pinned: row ? Boolean(row.pinned) : false,
            title: row ? (row.title ?? '') : '',
            project_id: row ? row.project_id ?? null : null,
          })
          return
        }

        const historyMatch = /^\/api\/sessions\/([^/]+)\/(timeline|messages\/around)$/.exec(pathname)
        if (method === 'GET' && historyMatch && !opts.legacyHistory) {
          sendJson(res, 200, promptHistory(store, decodePathParam(historyMatch[1]), historyMatch[2], q))
          return
        }

        const detailMatch = /^\/api\/sessions\/([^/]+)$/.exec(pathname)
        if (detailMatch) {
          const sid = decodePathParam(detailMatch[1])
          const row = store.sessionsById.get(sid)
          if (method === 'GET') {
            if (!row) {
              sendJson(res, 404, { detail: 'Session not found' })
              return
            }
            sendConditionalJson(req, res, row)
            return
          }
          if (method === 'PATCH') {
            if (!row) {
              sendJson(res, 404, { detail: 'Session not found' })
              return
            }
            const body = await readJsonBody(req)
            if (hasProfileMismatch(row, body?.profile ?? q.get('profile'))) {
              sendJson(res, 404, { detail: 'Session not found' })
              return
            }
            const currentRev = store.getRevision(sid)
            const currentGen = store.getGeneration(sid)
            if (
              body.expected_revision !== undefined &&
              body.expected_revision !== null &&
              (!Number.isInteger(body.expected_revision) || body.expected_revision !== currentRev)
            ) {
              sendJson(res, 409, {
                detail: 'revision_conflict',
                revision: currentRev,
                execution_generation: currentGen,
              })
              return
            }
            if (
              body.expected_generation !== undefined &&
              body.expected_generation !== null &&
              (!Number.isInteger(body.expected_generation) || body.expected_generation !== currentGen)
            ) {
              sendJson(res, 409, {
                detail: 'stale_generation',
                revision: currentRev,
                execution_generation: currentGen,
              })
              return
            }
            for (const key of ['title', 'archived', 'hidden', 'pinned', 'unread']) {
              if (body[key] !== undefined && body[key] !== null) row[key] = body[key]
            }
            const rev = currentRev + 1
            store.revisions.set(sid, rev)
            const treeChanged =
              (body.archived !== undefined && body.archived !== null) ||
              (body.hidden !== undefined && body.hidden !== null) ||
              (body.pinned !== undefined && body.pinned !== null)
            sendJson(res, 200, {
              ok: true,
              id: sid,
              session_id: sid,
              title: row.title,
              pinned: Boolean(row.pinned),
              archived: Boolean(row.archived),
              hidden: Boolean(row.hidden),
              unread: Boolean(row.unread),
              revision: rev,
              generation: currentGen,
              execution_generation: currentGen,
              project_id: row.project_id ?? null,
            })
            emitSessionsChanged(row.profile, { sessionIds: [sid], treeChanged })
            return
          }
          if (method === 'DELETE') {
            if (!row) {
              sendJson(res, 404, { detail: 'Session not found' })
              return
            }
            const currentRev = store.getRevision(sid)
            const currentGen = store.getGeneration(sid)
            const rawExpRev = q.get('expected_revision')
            if (rawExpRev !== null && rawExpRev !== '') {
              const expRev = Number(rawExpRev)
              if (!Number.isInteger(expRev) || expRev !== currentRev) {
                sendJson(res, 409, {
                  detail: 'revision_conflict',
                  revision: currentRev,
                  execution_generation: currentGen,
                })
                return
              }
            }
            const rawExpGen = q.get('expected_generation')
            if (rawExpGen !== null && rawExpGen !== '') {
              const expGen = Number(rawExpGen)
              if (!Number.isInteger(expGen) || expGen !== currentGen) {
                sendJson(res, 409, {
                  detail: 'stale_generation',
                  revision: currentRev,
                  execution_generation: currentGen,
                })
                return
              }
            }
            if ((q.get('keep_pinned') === 'true' || q.get('keep_pinned') === '1') && row.pinned) {
              sendJson(res, 409, {
                detail: 'session_pinned',
                revision: currentRev,
                execution_generation: currentGen,
              })
              return
            }
            const deletedProfile = row.profile
            store.deleteSession(sid)
            sendJson(res, 200, { ok: true, already_absent: false, deleted_ids: [sid] })
            emitSessionsChanged(deletedProfile, { deletedIds: [sid], treeChanged: true })
            return
          }
        }

        // Routines / cron jobs (returns JSON array per apps/desktop/src/api/cron.ts:51)
        if (method === 'GET' && pathname === '/api/cron/jobs') {
          const profile = store.resolveProfile(q.get('profile') || 'all', { allowAll: true })
          const jobs = profile === 'all' ? store.routines : store.routines.filter((j) => j.profile === profile)
          sendJson(res, 200, jobs)
          return
        }
        const cronActionMatch = /^\/api\/cron\/jobs\/([^/]+)\/(pause|resume|trigger)$/.exec(pathname)
        if (method === 'POST' && cronActionMatch) {
          const jobId = decodePathParam(cronActionMatch[1])
          const action = cronActionMatch[2]
          const job = store.findRoutine(jobId)
          if (!job) {
            sendJson(res, 404, { detail: 'Routine not found' })
            return
          }
          if (action === 'pause') {
            job.enabled = false
            job.state = 'paused'
          } else if (action === 'resume') {
            job.enabled = true
            job.state = 'active'
          }
          sendJson(res, 200, job)
          if (action === 'pause' || action === 'resume') {
            emitCronChanged()
          }
          return
        }
        const cronDetailMatch = /^\/api\/cron\/jobs\/([^/]+)$/.exec(pathname)
        if (cronDetailMatch && (method === 'GET' || method === 'PUT')) {
          const jobId = decodePathParam(cronDetailMatch[1])
          const job = store.findRoutine(jobId)
          if (!job) {
            sendJson(res, 404, { detail: 'Routine not found' })
            return
          }
          if (method === 'GET') {
            sendJson(res, 200, job)
            return
          }
          const body = await readJsonBody(req)
          const rawUpdates =
            body && typeof body.updates === 'object' && body.updates !== null && !Array.isArray(body.updates)
              ? body.updates
              : body
          if (!rawUpdates || typeof rawUpdates !== 'object' || Array.isArray(rawUpdates)) {
            sendJson(res, 400, { detail: 'Invalid cron job updates payload' })
            return
          }
          for (const [key, value] of Object.entries(rawUpdates)) {
            if (!CRON_UPDATABLE_FIELDS.has(key)) continue
            job[key] = value
          }
          if (typeof rawUpdates.enabled === 'boolean') {
            job.state = rawUpdates.enabled ? 'active' : 'paused'
          }
          sendJson(res, 200, job)
          emitCronChanged()
          return
        }
        if (method === 'GET' && pathname === '/api/cron/delivery-targets') {
          sendJson(res, 200, { targets: [{ id: 'local', name: 'Local', home_env_var: null, home_target_set: true }] })
          return
        }

        // Git status & link previews: GitHub PR & Linear issue
        // Excludes workspace root, non-repo agent homes (tools/gen_golden_fixture.py:1060-1107),
        // and any session cwd explicitly recorded without git_repo_root/project_id, while keeping
        // known project/session git_repo_root paths and other synthetic repo paths intact.
        const isMockGitRepoPath = (reqPath) => {
          if (
            reqPath === '/srv/workspaces' ||
            reqPath === '/srv/workspaces/home' ||
            reqPath === '/srv/workspaces/bot-home' ||
            reqPath === '/srv/workspaces/scout-home'
          ) {
            return false
          }
          const matchesRoot = (raw) => {
            if (typeof raw !== 'string') return false
            const root = raw.replace(/\/+$/, '')
            return Boolean(root) && (reqPath === root || reqPath.startsWith(`${root}/`))
          }
          for (const s of store.sessions) {
            if (matchesRoot(s.git_repo_root)) return true
          }
          for (const p of store.projects) {
            if (matchesRoot(p.primary_path)) return true
            if (
              Array.isArray(p.folders) &&
              p.folders.some((f) => matchesRoot(typeof f === 'string' ? f : f?.path))
            ) {
              return true
            }
          }
          return !store.sessions.some(
            (s) =>
              typeof s.cwd === 'string' &&
              (s.cwd.replace(/\/+$/, '') || '/') === reqPath &&
              !s.git_repo_root &&
              !s.project_id,
          )
        }
        if (method === 'GET' && pathname === '/api/git/status') {
          const reqPath = (q.get('path') || '/srv/workspaces/home').replace(/\/+$/, '') || '/'
          const isRepo = isMockGitRepoPath(reqPath)
          // Matches hermes_cli/web_git.py:245-251 (repo_status -> None on non-repo)
          // and web_routers/git.py:65-67 (200 JSON null; identical at c78524ca & 28e866ada7).
          if (!isRepo) {
            sendJson(res, 200, null)
            return
          }
          sendJson(res, 200, {
            path: reqPath,
            is_git: true,
            branch: 'main',
            detached: false,
            dirty: false,
            ahead: 0,
            behind: 0,
            staged: 0,
            unstaged: 0,
            untracked: 0,
            files: [],
          })
          return
        }
        if (method === 'GET' && pathname === '/api/git/worktrees') {
          sendJson(res, 200, { worktrees: [] })
          return
        }
        if (method === 'POST' && pathname === '/api/git/review/pr-list') {
          await readJsonBody(req)
          sendJson(res, 200, { byBranch: {}, byNumber: {}, prs: [], available: false })
          return
        }
        if (method === 'GET' && pathname === '/api/git/review/rev-parse') {
          const reqPath = (q.get('path') || '/srv/workspaces/home').replace(/\/+$/, '') || '/'
          const isRepo = isMockGitRepoPath(reqPath)
          sendJson(res, 200, { sha: isRepo ? '0000000000000000000000000000000000000001' : null })
          return
        }
        if (method === 'GET' && pathname === '/api/git/github-pr') {
          const owner = (q.get('owner') || '').trim()
          const repo = (q.get('repo') || '').trim()
          const num = (q.get('number') || '').trim()
          if (!owner || !repo || !/^\d+$/.test(num)) {
            sendJson(res, 400, { detail: 'Invalid GitHub PR reference' })
            return
          }
          const key = `${owner}/${repo}#${num}`.toLowerCase()
          const pr = store.githubPrs.get(key)
          if (!pr) {
            sendJson(res, 404, { detail: 'Pull request not found' })
            return
          }
          sendJson(res, 200, pr)
          return
        }

        if (method === 'GET' && pathname === '/api/linear/issue') {
          const workspace = (q.get('workspace') || '').trim()
          const identifier = (q.get('identifier') || '').trim()
          if (!workspace || !identifier) {
            sendJson(res, 400, { detail: 'Invalid Linear issue reference' })
            return
          }
          const key = `${workspace}/${identifier}`.toLowerCase()
          const issue = store.linearIssues.get(key)
          if (!issue) {
            sendJson(res, 404, { detail: 'Linear issue not found' })
            return
          }
          sendJson(res, 200, issue)
          return
        }

        // Everything about a missing provider, once a test asked for it.
        const setupAnswer = setup && isSetupPath(pathname) ? setupHttp(setup, method, pathname, method === 'GET' ? null : await readJsonBody(req)) : undefined
        if (setupAnswer) {
          sendJson(res, setupAnswer[0], setupAnswer[1])
          return
        }

        // Models
        if (method === 'GET' && pathname === '/api/model/options') {
          sendJson(res, 200, store.models)
          return
        }
        if (method === 'GET' && pathname === '/api/model/recommended-default') {
          sendJson(res, 200, { provider: store.models.provider, model: store.models.model, free_tier: false })
          return
        }
        // Auxiliary task assignments (28e866ada7: hermes_cli/web_routers/models.py:257-309,
        // hermes_cli/web_server_config.py:542-545, apps/desktop/src/types/hermes.ts:1785-1812;
        // shape unchanged from c78524ca96).
        if (method === 'GET' && pathname === '/api/model/auxiliary') {
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          const mainProvider = String(store.config.model?.provider || store.models?.provider || '')
          const mainModel = String(store.config.model?.default || store.models?.model || '')
          sendJson(res, 200, {
            tasks: AUX_TASK_SLOTS.map((task) => ({
              task,
              provider: 'auto',
              model: '',
              base_url: '',
              reasoning_effort: null,
              local_endpoint: false,
            })),
            main: { provider: mainProvider, model: mainModel },
          })
          return
        }
        // Mixture-of-Agents preset config (28e866ada7: hermes_cli/web_routers/models.py:311-319,
        // hermes_cli/moa_config.py:209-299, apps/desktop/src/types/hermes.ts:1814-1849;
        // GET shape unchanged from c78524ca96).
        if (method === 'GET' && pathname === '/api/model/moa') {
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          const mainProvider = String(store.config.model?.provider || store.models?.provider || 'nous')
          const mainModel = String(store.config.model?.default || store.models?.model || 'mock-reasoning-pro')
          const providerEntry = Array.isArray(store.models?.providers)
            ? store.models.providers.find((p) => p?.slug === mainProvider) || store.models.providers[0]
            : null
          const altModel =
            (Array.isArray(providerEntry?.models) && providerEntry.models.find((m) => m && m !== mainModel)) ||
            mainModel
          const defaultPreset = {
            enabled: true,
            reference_models: [
              { provider: mainProvider, model: mainModel, enabled: true },
              { provider: mainProvider, model: altModel, enabled: true },
            ],
            aggregator: { provider: mainProvider, model: mainModel },
            reference_temperature: null,
            aggregator_temperature: null,
            reference_timeout: null,
            degraded_reference_policy: 'loud',
            fanout: 'user_turn',
          }
          sendJson(res, 200, {
            default_preset: 'default',
            active_preset: '',
            presets: { default: defaultPreset },
            reference_models: defaultPreset.reference_models.map((slot) => ({ ...slot })),
            aggregator: { ...defaultPreset.aggregator },
            reference_temperature: defaultPreset.reference_temperature,
            aggregator_temperature: defaultPreset.aggregator_temperature,
            reference_timeout: defaultPreset.reference_timeout,
            degraded_reference_policy: defaultPreset.degraded_reference_policy,
            fanout: defaultPreset.fanout,
            enabled: defaultPreset.enabled,
            privacy_filter: '',
          })
          return
        }

        // Local runtime endpoints (28e866ada7: hermes_cli/web_routers/local_models.py:548,600,681,1005,
        // apps/desktop/src/types/hermes.ts:1583-1611, apps/desktop/src/api/local-models.ts:13-96).
        if (method === 'GET' && pathname === '/api/local-models/status') {
          sendJson(res, 200, {
            enabled: false,
            tag: 'b0',
            configured_tag: 'b0',
            update_available: false,
            runtime_installed: false,
            runtime_backend: null,
            server_running: false,
            server_base_url: null,
            active_model_id: null,
            loaded_models: {},
            loading: {},
            placement: {},
            models: [],
            models_dir: '/var/lib/hermes-sample/models',
          })
          return
        }
        if (method === 'GET' && pathname === '/api/local-models/hardware') {
          sendJson(res, 200, {
            uma: false,
            vram_total_bytes: 0,
            vram_usable_bytes: 0,
            ram_total_bytes: 16 * 1024 * 1024 * 1024,
            ram_available_bytes: 8 * 1024 * 1024 * 1024,
            vram_label: '0 GB',
            gpu_name: null,
            gpu_util_percent: null,
            vram_used_bytes: null,
          })
          return
        }
        if (method === 'GET' && pathname === '/api/local-models/catalog') {
          sendJson(res, 200, { models: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/local-models/jobs') {
          sendJson(res, 200, { jobs: [] })
          return
        }

        // Files & media (synthetic virtual files for Overview items & image attachment)
        if (method === 'GET' && (pathname === '/api/files' || pathname === '/api/fs/list')) {
          const dir = (q.get('path') || '/srv/workspaces').replace(/\/+$/, '')
          const entries = []
          for (const [fpath, meta] of store.files.entries()) {
            if (path.posix.dirname(fpath) === dir) {
              entries.push({
                name: path.posix.basename(fpath),
                path: fpath,
                is_dir: false,
                size: meta.size,
                mtime: meta.mtime,
              })
            }
          }
          sendJson(res, 200, {
            path: dir || '/',
            parent: path.posix.dirname(dir || '/'),
            locked_root: false,
            can_change_path: true,
            entries,
          })
          return
        }

        if (method === 'GET' && (pathname === '/api/files/read' || pathname === '/api/fs/read-text')) {
          const fpath = q.get('path') || ''
          const entry = store.files.get(fpath)
          if (!entry) {
            sendJson(res, 404, { detail: 'File not found' })
            return
          }
          sendJson(res, 200, {
            path: fpath,
            mime: entry.mime,
            size: entry.size,
            content: entry.text ?? '',
          })
          return
        }

        if (method === 'GET' && pathname === '/api/fs/read-data-url') {
          const fpath = q.get('path') || ''
          const entry = store.files.get(fpath)
          if (!entry) {
            sendJson(res, 404, { detail: 'File not found' })
            return
          }
          const b64 = entry.base64 ?? Buffer.from(entry.text ?? '', 'utf8').toString('base64')
          const dataUrl = `data:${entry.mime};base64,${b64}`
          sendJson(res, 200, {
            dataUrl,
            // Compatibility fields alongside canonical 28e866ada7 files.py:1695 `dataUrl`.
            path: fpath,
            mime: entry.mime,
            data_url: dataUrl,
          })
          return
        }

        if (method === 'GET' && pathname === '/api/fs/stat') {
          const fpath = q.get('path') || ''
          const entry = store.files.get(fpath)
          if (!entry) {
            sendJson(res, 404, { detail: 'File not found' })
            return
          }
          sendJson(res, 200, { path: fpath, exists: true, is_file: true, is_dir: false, size: entry.size, mtime: entry.mtime })
          return
        }

        if (method === 'GET' && pathname === '/api/media') {
          const fpath = q.get('path') || ''
          const entry = store.files.get(fpath)
          if (!entry) {
            sendJson(res, 404, { detail: 'Media not found' })
            return
          }
          const buf = entry.base64 ? Buffer.from(entry.base64, 'base64') : Buffer.from(entry.text ?? '', 'utf8')
          res.writeHead(200, { 'Content-Type': entry.mime, 'Content-Length': buf.length, 'Cache-Control': 'no-cache' })
          res.end(buf)
          return
        }

        // Companion desktop boot endpoints (minimal deterministic shapes)
        if (method === 'GET' && pathname === '/api/ui-preferences') {
          sendJson(res, 200, store.uiPreferences)
          return
        }
        if (method === 'PATCH' && pathname === '/api/ui-preferences') {
          const body = await readJsonBody(req)
          if (!isPlainObject(body)) {
            sendJson(res, 400, { detail: 'JSON body must be an object' })
            return
          }
          if (body.values && typeof body.values === 'object') {
            for (const [k, v] of Object.entries(body.values)) {
              if (v === null) delete store.uiPreferences.values[k]
              else store.uiPreferences.values[k] = String(v)
            }
          }
          sendJson(res, 200, store.uiPreferences)
          return
        }
        if (method === 'GET' && pathname === '/api/gateway-connections') {
          sendJson(res, 200, buildGatewayConnectionsRegistry(store))
          return
        }
        if (method === 'POST' && pathname === '/api/gateway-connections/last-used') {
          await readJsonBody(req)
          sendJson(res, 200, { ok: true, registry: buildGatewayConnectionsRegistry(store) })
          return
        }
        if (method === 'GET' && pathname === '/api/config') {
          sendJson(res, 200, store.config)
          return
        }
        if (method === 'GET' && pathname === '/api/config/issues') {
          sendJson(res, 200, { issues: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/env') {
          sendJson(res, 200, {})
          return
        }
        // OAuth provider catalog (519585b: hermes_cli/web_routers/oauth.py:689,
        // apps/desktop/src/types/hermes.ts:155 OAuthProvidersResponse).
        if (method === 'GET' && pathname === '/api/providers/oauth') {
          sendJson(res, 200, { providers: [] })
          return
        }
        // Custom OpenAI-compatible endpoints (28e866ada7: hermes_cli/web_routers/config_env.py:576-638,957,
        // apps/desktop/src/types/hermes.ts:368 CustomEndpointsResponse).
        if (method === 'GET' && pathname === '/api/providers/custom-endpoints') {
          sendJson(res, 200, {
            endpoints: [],
            current: {
              provider: String(store.config.model?.provider || store.models.provider || ''),
              model: String(store.config.model?.default || store.models.model || ''),
              base_url: String(store.config.model?.base_url || ''),
            },
          })
          return
        }
        // Usage analytics (519585b: hermes_cli/web_routers/analytics.py:102-119,
        // apps/desktop/src/types/hermes.ts:1139-1190 AnalyticsResponse).
        if (method === 'GET' && pathname === '/api/analytics/usage') {
          const daysParam = q.get('days')
          const rawDays = daysParam === null || daysParam.trim() === '' ? 30 : Number(daysParam)
          const periodDays = Number.isFinite(rawDays) ? Math.min(365, Math.max(1, Math.floor(rawDays))) : 30
          sendJson(res, 200, {
            daily: [],
            by_model: [],
            by_task: [],
            totals: {
              total_input: 0,
              total_output: 0,
              total_cache_read: 0,
              total_reasoning: 0,
              total_estimated_cost: 0,
              total_actual_cost: 0,
              total_sessions: 0,
              total_api_calls: 0,
            },
            period_days: periodDays,
            skills: {
              summary: {
                total_skill_loads: 0,
                total_skill_edits: 0,
                total_skill_actions: 0,
                distinct_skills_used: 0,
              },
              top_skills: [],
            },
            tools: [],
          })
          return
        }
        if (method === 'POST' && pathname === '/api/chat/image-upload') {
          const body = await readJsonBody(req, 4 * 1024 * 1024)
          const dataUrl = typeof body.data_url === 'string' ? body.data_url : ''
          const match = /^data:([^;,]+);base64,([A-Za-z0-9+/=]+)$/.exec(dataUrl)
          if (!match) {
            sendJson(res, 400, { detail: 'Invalid image data_url' })
            return
          }
          const mime = match[1]
          const b64 = match[2]
          const buf = Buffer.from(b64, 'base64')
          const safeName = sanitizeUploadName(body.filename, 'upload.png')
          const vpath = `/srv/workspaces/uploads/${safeName}`
          store.files.set(vpath, { mime, size: buf.length, mtime: store.meta.reference_epoch_s, base64: b64 })
          sendJson(res, 200, {
            path: vpath,
            mime_type: mime,
            staged_upload: { path: vpath, name: safeName, mime_type: mime, size: buf.length },
          })
          return
        }
        if (method === 'POST' && pathname === '/api/chat/file-upload') {
          const rawBuf = await readRawBody(req, 4 * 1024 * 1024)
          const parsed = parseMultipartSingleFile(rawBuf, req.headers['content-type'])
          if (!parsed) {
            sendJson(res, 400, { detail: 'Invalid multipart file upload' })
            return
          }
          const safeName = sanitizeUploadName(parsed.filename, 'attachment.bin')
          const vpath = `/srv/workspaces/uploads/${safeName}`
          const isText = parsed.mime.startsWith('text/') || parsed.mime === 'application/json'
          store.files.set(vpath, {
            mime: parsed.mime,
            size: parsed.buffer.length,
            mtime: store.meta.reference_epoch_s,
            ...(isText ? { text: parsed.buffer.toString('utf8') } : { base64: parsed.buffer.toString('base64') }),
          })
          sendJson(res, 200, {
            path: vpath,
            mime_type: parsed.mime,
            staged_upload: { path: vpath, name: safeName, mime_type: parsed.mime, size: parsed.buffer.length },
          })
          return
        }
        if (method === 'GET' && pathname === '/api/portal') {
          sendJson(res, 200, { logged_in: true, free_tier: false, account_tier: 'pro', provider: 'nous', features: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/dashboard/font') {
          sendJson(res, 200, { font: 'theme' })
          return
        }
        if (method === 'GET' && pathname === '/api/dashboard/plugins/hub') {
          sendJson(res, 200, { plugins: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/desktop-plugins/list') {
          sendJson(res, 200, { plugins: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/desktop-plugins/root') {
          sendJson(res, 200, { root: '/var/lib/hermes-sample/desktop-plugins' })
          return
        }
        // 519585b: hermes_cli/web_routers/audio.py:53,90-150, hermes_cli/web_models.py:109-111.
        if (method === 'POST' && pathname === '/api/audio/transcribe') {
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          const body = await readJsonBody(req, MAX_AUDIO_TRANSCRIBE_BODY_BYTES)
          if (!isPlainObject(body)) {
            sendJson(res, 400, { detail: 'Invalid audio payload' })
            return
          }
          const dataUrl = typeof body.data_url === 'string' ? body.data_url.trim() : ''
          const commaIdx = dataUrl.indexOf(',')
          if (!dataUrl.startsWith('data:') || commaIdx === -1) {
            sendJson(res, 400, { detail: 'Invalid audio payload' })
            return
          }
          const header = dataUrl.slice(0, commaIdx)
          const encoded = dataUrl.slice(commaIdx + 1)
          if (!header.includes(';base64')) {
            sendJson(res, 400, { detail: 'Audio payload must be base64 encoded' })
            return
          }
          const rawMime =
            (typeof body.mime_type === 'string' && body.mime_type.trim()
              ? body.mime_type
              : header.slice(5).split(';', 1)[0]) || 'audio/webm'
          const normalizedMime = rawMime.trim().split(';', 1)[0].trim().toLowerCase()
          if (!(normalizedMime.startsWith('audio/') || normalizedMime === 'video/webm')) {
            sendJson(res, 400, { detail: 'Payload must be an audio recording' })
            return
          }
          const decodedLen = strictBase64DecodedLen(encoded)
          if (decodedLen < 0) {
            sendJson(res, 400, { detail: 'Audio payload is not valid base64' })
            return
          }
          if (decodedLen === 0) {
            sendJson(res, 400, { detail: 'Audio recording is empty' })
            return
          }
          if (decodedLen > MAX_AUDIO_TRANSCRIBE_BYTES) {
            sendJson(res, 413, { detail: 'Audio recording is too large' }, { Connection: 'close' })
            return
          }
          const forceEmpty = req.headers['x-mock-empty'] === '1' || q.get('empty') === '1'
          let silent = forceEmpty
          if (!silent && (normalizedMime === 'audio/wav' || normalizedMime === 'audio/wave' || normalizedMime === 'audio/x-wav')) {
            const audioBuf = Buffer.from(encoded, 'base64')
            silent = isSilentOrEmptyWav(audioBuf)
          }
          sendJson(res, 200, {
            ok: true,
            transcript: silent ? '' : 'hello from mock voice',
            provider: 'mock',
          })
          return
        }
        if (method === 'GET' && pathname === '/api/audio/voice-live/status') {
          sendJson(res, 200, { ok: false, enabled: false })
          return
        }
        // ElevenLabs voice catalog (28e866ada7: hermes_cli/web_routers/audio.py:278-350,
        // apps/desktop/src/types/hermes.ts:67-76; unchanged from c78524ca96).
        // Returns the unconfigured synthetic shape without touching disk, env, or network.
        if (method === 'GET' && pathname === '/api/audio/elevenlabs/voices') {
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          sendJson(res, 200, { available: false, voices: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/hermes/update/check') {
          sendJson(res, 200, {
            install_method: 'git',
            current_version: store.meta.host.version,
            behind: 0,
            update_available: false,
            can_apply: false,
            update_command: null,
            message: null,
            commits: [],
          })
          return
        }
        const actionStatusMatch = /^\/api\/actions\/([^/]+)\/status$/.exec(pathname)
        if (method === 'GET' && actionStatusMatch) {
          sendJson(res, 200, {
            name: decodePathParam(actionStatusMatch[1]),
            running: false,
            pid: null,
            exit_code: 0,
            lines: [],
          })
          return
        }
        if (method === 'GET' && pathname === '/api/fs/default-cwd') {
          sendJson(res, 200, { cwd: '/srv/workspaces/home', branch: 'main' })
          return
        }
        if (method === 'GET' && pathname === '/api/tools/terminal/backends') {
          sendJson(res, 200, {
            active: 'local',
            backends: [
              {
                name: 'local',
                label: 'Local',
                description: 'Local shell',
                active: true,
                status: 'ready',
                detail: '',
              },
            ],
          })
          return
        }
        if (method === 'GET' && pathname === '/api/skills') {
          sendJson(res, 200, [])
          return
        }
        if (method === 'GET' && pathname === '/api/tools/toolsets') {
          sendJson(res, 200, [])
          return
        }
        if (method === 'GET' && pathname === '/api/chat/workspaces') {
          sendJson(res, 200, { workspaces: [] })
          return
        }
        if (method === 'GET' && pathname === '/api/messaging/platforms') {
          sendJson(res, 200, { platforms: [], gateway_running: true, gateway_state: 'running' })
          return
        }
        if (method === 'GET' && pathname === '/api/system/stats') {
          sendJson(res, 200, {
            hostname: store.meta.host.hostname,
            hermes_version: store.meta.host.version,
            platform: 'Linux',
            arch: 'x86_64',
            cpu_count: 8,
            psutil: false,
          })
          return
        }
        // Hermes Cloud machines snapshot (28e866ada7: hermes_cli/web_routers/cloud.py:37-41,
        // hermes_cli/cloud_agents/machines.py:217-228,
        // apps/desktop/electron/cloud-machines-types.ts:138-145; shape unchanged from c78524ca96).
        if (method === 'GET' && pathname === '/api/cloud/machines') {
          sendJson(res, 200, {
            portalBaseUrl: 'https://portal.nousresearch.com',
            accounts: [],
            canDisconnect: true,
            self: { machineId: null },
          })
          return
        }
        // Synthetic log tail (28e866ada7: hermes_cli/web_routers/status.py:1097-1135,
        // hermes_cli/logs.py:37-58, apps/desktop/src/types/hermes.ts:1514-1517;
        // shape unchanged from c78524ca96). Never touches disk.
        if (method === 'GET' && pathname === '/api/logs') {
          const fileParam = q.get('file')
          const file = fileParam === null ? 'agent' : fileParam
          if (!KNOWN_LOG_FILES.has(file)) {
            sendJson(res, 400, { detail: `Unknown log file: ${file}` })
            return
          }
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          const linesParam = q.get('lines')
          const rawLines = linesParam === null || linesParam.trim() === '' ? 100 : Number(linesParam)
          const maxLines = Number.isFinite(rawLines) ? Math.min(500, Math.max(0, Math.floor(rawLines))) : 100
          const syntheticLines = []
          sendJson(res, 200, {
            file,
            lines: maxLines > 0 ? syntheticLines.slice(-maxLines) : [],
          })
          return
        }
        // Background skill curator status (28e866ada7: hermes_cli/web_routers/status.py:897-914,
        // agent/curator.py:42-43, apps/desktop/src/types/hermes.ts:1917-1925;
        // shape unchanged from c78524ca96).
        if (method === 'GET' && pathname === '/api/curator') {
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          sendJson(res, 200, {
            enabled: true,
            paused: false,
            interval_hours: 168,
            last_run_at: null,
            min_idle_hours: 2,
            stale_after_days: 14,
            archive_after_days: 30,
          })
          return
        }
        // Memory provider status (28e866ada7: hermes_cli/web_routers/ops.py:520-533,
        // apps/desktop/src/types/hermes.ts:1903-1914; shape unchanged from c78524ca96).
        if (method === 'GET' && pathname === '/api/memory') {
          const rawProfile = q.get('profile')
          if (rawProfile !== null && rawProfile.trim() !== '') {
            const reqProfile = store.resolveProfile(rawProfile)
            if (!store.hasProfile(reqProfile)) {
              sendJson(res, 404, { detail: `Unknown profile: ${reqProfile}` })
              return
            }
          }
          const rawProvider =
            store.config?.memory && typeof store.config.memory === 'object'
              ? store.config.memory.provider
              : ''
          const active = typeof rawProvider === 'string' ? rawProvider.trim().toLowerCase() : ''
          sendJson(res, 200, {
            active,
            providers: [],
            builtin_files: { memory: 0, user: 0 },
          })
          return
        }

        if (bench.traffic) res._benchUnavailable = true
        sendJson(res, 404, { detail: 'No such API endpoint' })
        return
      }

      // ── Static webapp fallback ─────────────────────────────────────────────
      if (opts.serveWebapp && (method === 'GET' || method === 'HEAD')) {
        serveWebappStatic(req, res, opts.serveWebapp, pathname, store)
        return
      }

      sendJson(res, 404, { detail: 'Not found' })
    } catch (err) {
      if (res.headersSent || res.writableEnded) return
      const status = err && Number.isInteger(err.status) ? err.status : 500
      const extraHeaders = status === 413 ? { Connection: 'close' } : {}
      sendJson(res, status, { detail: err?.message || 'Internal server error' }, extraHeaders)
    }
  })

  // ── WebSocket Upgrade Gate (/api/ws) ───────────────────────────────────────
  server.on('upgrade', (req, socket) => {
    let url
    try {
      url = new URL(req.url || '/', 'http://127.0.0.1')
    } catch {
      rejectUpgrade(socket, 400, 'Bad Request')
      return
    }
    if (url.pathname !== '/api/ws') {
      rejectUpgrade(socket, 404, 'Not Found')
      return
    }
    const origin = req.headers.origin
    if (origin && !isLoopbackOrigin(origin) && !(bench.on && origin === 'file://')) {
      rejectUpgrade(socket, 403, 'Forbidden Origin', { 'X-Hermes-WS-Close-Code': '4403' })
      return
    }

    const wsKey = req.headers['sec-websocket-key']
    if (typeof wsKey !== 'string' || !wsKey) {
      rejectUpgrade(socket, 400, 'Missing Sec-WebSocket-Key')
      return
    }

    // Parse Sec-WebSocket-Protocol for `hermes-gateway-v1, hermes-gateway-ticket.<ticket>`.
    const rawProto = String(req.headers['sec-websocket-protocol'] || '')
    const protos = rawProto
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
    const ticketProtos = protos.filter((p) => p.startsWith(GATEWAY_WS_TICKET_PREFIX))

    let selectedProtocol = null
    let subprotocolTicket = ''
    if (ticketProtos.length > 0) {
      if (!protos.includes(GATEWAY_WS_PROTOCOL) || ticketProtos.length !== 1) {
        rejectUpgrade(socket, 401, 'Unauthorized', { 'X-Hermes-WS-Close-Code': '4401' })
        return
      }
      subprotocolTicket = ticketProtos[0].slice(GATEWAY_WS_TICKET_PREFIX.length)
      selectedProtocol = GATEWAY_WS_PROTOCOL
    } else if (protos.includes(GATEWAY_WS_PROTOCOL)) {
      selectedProtocol = GATEWAY_WS_PROTOCOL
    }

    const queryTicket = url.searchParams.get('ticket') || ''
    const offeredTicket = subprotocolTicket || queryTicket
    const queryToken = url.searchParams.get('token') || ''

    let boundProfile = store.resolveProfile(url.searchParams.get('profile'))
    let authorized = false

    if (offeredTicket) {
      const consumed = tickets.consumeSocket(offeredTicket, 'gateway')
      if (consumed) {
        authorized = true
        boundProfile = consumed.profile || boundProfile
      } else {
        authorized = spendNativeTicket(offeredTicket, true)
      }
    } else if (hasValidToken(req.headers, opts.token) || timingSafeEqualStr(queryToken, opts.token)) {
      authorized = true
    }

    if (!authorized) {
      rejectUpgrade(socket, 401, 'Unauthorized', { 'X-Hermes-WS-Close-Code': '4401' })
      return
    }

    const acceptKey = crypto.createHash('sha1').update(wsKey + WS_MAGIC_GUID).digest('base64')
    const respHeaders = [
      'HTTP/1.1 101 Switching Protocols',
      'Upgrade: websocket',
      'Connection: Upgrade',
      `Sec-WebSocket-Accept: ${acceptKey}`,
    ]
    if (selectedProtocol) {
      // Never reflect the ticket-bearing subprotocol back to the client.
      respHeaders.push(`Sec-WebSocket-Protocol: ${selectedProtocol}`)
    }
    const deflate = bench.on && !bench.plain && offersDeflate(req) ? new Deflate() : null
    if (deflate) respHeaders.push(DEFLATE_REPLY)
    socket.write(`${respHeaders.join('\r\n')}\r\n\r\n`)

    // Whole-app Inbox test: correlate the native resume and write by actual socket. Never log
    // headers, tickets, message content or unrelated RPC parameters.
    const log = process.env.WINGS_MOCK_INBOX_LOG
    const port = socket.remotePort
    let native = false
    function record(method, params, result) {
      if (!log) return
      const row = { time: Date.now(), port, native, method, profile: params?.profile || boundProfile,
        id: params?.session_id, unread: result?.unread, read: params?.read }
      fs.appendFileSync(log, JSON.stringify(row) + '\n')
    }
    if (log) socket.on('close', () => record('closed'))
    const conn = new SimpleWsConnection(socket, {
      onText(raw) {
        let frame
        try {
          frame = JSON.parse(raw)
        } catch {
          conn.sendJson({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } })
          return
        }
        if (!frame || frame.jsonrpc !== '2.0' || typeof frame.method !== 'string') {
          conn.sendJson({
            jsonrpc: '2.0',
            id: frame?.id ?? null,
            error: { code: -32600, message: 'Invalid Request' },
          })
          return
        }
        const hasId = Object.prototype.hasOwnProperty.call(frame, 'id')
        const afterSend = []
        conn.lastMethod = frame.method
        if (log) {
          if (frame.id === 'native.hello' || frame.id === 'native.capabilities') native = true
          if (['session.resume', 'inbox.read', 'inbox.list', 'session.active_list', 'profiles.list',
            'projects.list', 'free_tier.status'].includes(frame.method)) record(frame.method, frame.params)
          if (frame.method === 'inbox.read' && store.dropFirstRead) {
            store.dropFirstRead = false
            socket.destroy()
            return
          }
        }
        if (bench.traffic) bench.traffic.frame('in', frame.method, raw.length, raw.length, conn)
        try {
          const prevSessionSeq = frame.method === 'session.create' ? store.nextSessionSeq : 0
          const setupReply = setup ? setupRpc(setup, frame.method, frame.params || {}) : undefined
          if (setupReply?.refused) {
            if (hasId) conn.sendJson({ jsonrpc: '2.0', id: frame.id, error: { code: -32000, message: setupReply.refused } })
            return
          }
          const result = setupReply ?? handleRpcMethod(store, frame.method, frame.params, {
            boundProfile,
            conn,
            afterSend,
            emitSessionsChanged,
          })
          if (frame.method === 'session.create' && store.nextSessionSeq > prevSessionSeq && result?.stored_session_id) {
            const createdSid = result.stored_session_id
            const createdProfile = store.sessionsById.get(createdSid)?.profile || frame.params?.profile || boundProfile
            afterSend.push(() => emitSessionsChanged(createdProfile, { sessionIds: [createdSid], treeChanged: true }))
          } else if (frame.method === 'session.archive' && result?.session_id) {
            const archSid = result.session_id
            const archProfile = store.sessionsById.get(archSid)?.profile || frame.params?.profile || boundProfile
            afterSend.push(() => emitSessionsChanged(archProfile, { sessionIds: [archSid], treeChanged: true }))
          } else if (
            frame.method === 'projects.create' ||
            frame.method === 'projects.update' ||
            frame.method === 'projects.archive' ||
            frame.method === 'projects.delete'
          ) {
            const projProfile = frame.params?.profile ?? boundProfile
            afterSend.push(() => emitProjectsChanged(projProfile))
          }
          if (log && frame.method === 'inbox.read') record('marked', frame.params, result)
          const lag = frame.method === 'inbox.list' && store.inboxDelays?.[store.resolveProfile(frame.params?.profile || boundProfile)]
          if (lag) {
            setTimeout(() => conn.sendJson({ jsonrpc: '2.0', id: frame.id, result }), lag)
          } else if (hasId) {
            const sent = conn.sendJson({ jsonrpc: '2.0', id: frame.id, result })
            if (sent && bench.traffic) {
              bench.traffic.reply(conn, frame, result, store.resolveProfile(frame.params?.profile ?? boundProfile))
            }
          }
          for (const fn of afterSend) {
            fn()
          }
        } catch (err) {
          if (hasId) {
            const code = Number.isInteger(err?.code) ? err.code : -32603
            const message = err?.message || 'Internal error'
            const errorObj = err?.data ? { code, message, data: err.data } : { code, message }
            conn.sendJson({ jsonrpc: '2.0', id: frame.id, error: errorObj })
          }
        }
      },
      onClose() {
        store.chatViews.close(conn)
        activeWs.delete(conn)
      },
    })
    conn.deflate = deflate
    activeWs.add(conn)

    // Emit initial gateway.ready notification matching tui_gateway/ws.py:957-975.
    conn.sendJson({
      jsonrpc: '2.0',
      method: 'event',
      params: {
        type: 'gateway.ready',
        payload: {
          skin: {},
          skin_etag: 'golden-skin-v1',
          change_events: true,
          heartbeat: true,
          replay_epoch: 'golden-epoch-1',
          resumed_handshake: true,
          session_authority: true,
          skin_profile: boundProfile,
          profile_skins: {},
        },
      },
    })
  })

  let controlPort = null
  if (bench.on) {
    bench.traffic = new Traffic(() => store)
    bench.traffic.attach(server)
    controlPort = await startControl(bench.traffic, {
      // A dropped network: every socket goes away without a close frame.
      drop: () => {
        for (const conn of [...activeWs]) conn.socket.destroy()
      },
      changed: (query) => emitSessionsChanged(query.get('profile'), { sessionIds: query.getAll('id') }),
    })
  }
  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(opts.port, opts.host, resolve)
  })
  // Wings accepts plain HTTP on loopback only; Desktop asks for gzip on other addresses only.
  const loopback = bench.on ? net.createServer((s) => server.emit('connection', s)) : null
  if (loopback) await new Promise((resolve) => loopback.listen(0, '127.0.0.1', resolve))

  const addr = server.address()
  const port = typeof addr === 'object' && addr ? addr.port : opts.port
  const ready = {
    port,
    token: opts.token,
    url: `http://${opts.host}:${port}`,
    ws_url: `ws://${opts.host}:${port}/api/ws`,
    ...(loopback ? { control: `http://127.0.0.1:${controlPort}`, loopback_url: `http://127.0.0.1:${loopback.address().port}` } : {}),
  }
  if (opts.serveWebapp) {
    const wt = tickets.mintWindow(3600)
    ready.launch_url = `http://127.0.0.1:${port}/webapp/launch#ticket=${wt}`
  }
  process.stdout.write(`${JSON.stringify(ready)}\n`)

  const shutdown = () => {
    store.clearAllTurns()
    for (const conn of activeWs) conn.close(1001, 'Server shutting down')
    server.close(() => process.exit(0))
    setTimeout(() => process.exit(0), 500).unref()
  }
  process.on('SIGINT', shutdown)
  process.on('SIGTERM', shutdown)
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
