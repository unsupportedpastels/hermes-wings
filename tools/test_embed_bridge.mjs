#!/usr/bin/env node
/**
 * Real headless Playwright E2E test for Hermes Desktop's `dist-webapp` booted
 * through `wings-webview`'s exact Rust-generated `AtDocumentStart`
 * `window.hermesDesktop` bridge script and a `webkit.messageHandlers.wingsBridge`
 * shim mirroring `crates/wings-webview/src/host_bridge.rs` against
 * `tools/mock_gateway.mjs`.
 */
import { execFileSync, spawn } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import { fileURLToPath, pathToFileURL } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = path.resolve(__dirname, '..')
const DEFAULT_WEBAPP_DIR = path.join(
  os.homedir(),
  '.hermes',
  'hermes-agent',
  'apps',
  'desktop',
  'dist-webapp'
)
const DEFAULT_ROUTES = [
  '/agents',
  '/connections',
  '/capabilities',
  '/artifacts',
  '/cron',
  '/inbox',
  '/settings'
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
  '.otf': 'font/otf',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
  '.ttf': 'font/ttf',
  '.txt': 'text/plain; charset=utf-8',
  '.wasm': 'application/wasm',
  '.webp': 'image/webp',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2'
}
const STRIPPED_REQ_HEADERS = new Set([
  'host',
  'origin',
  'cookie',
  'authorization',
  'x-hermes-session-token',
  'connection',
  'content-length',
  'transfer-encoding'
])
const OUTER_RAIL_SELECTORS = [
  '[data-slot="global-nav"]',
  '[data-slot="global-nav-badge"]',
  '[data-global-nav-badge]',
  '.global-nav-badge'
]

function printHelp() {
  console.log(`Usage: node tools/test_embed_bridge.mjs [options]

Options:
  --webapp <dir>        Path to dist-webapp (default: ~/.hermes/hermes-agent/apps/desktop/dist-webapp)
  --emit-bin <path>     Path to compiled emit_embed_script binary (auto-detected if omitted)
  --routes <r1,r2,...>  Comma-separated routes (default: ${DEFAULT_ROUTES.join(',')})
  --profile <name>      Active profile name (default: default)
  --theme <mode>        Theme mode: dark|light|system (default: dark)
  --skin <name>         Theme skin name (default: portal)
  --wait-ms <ms>        Settle delay per route in ms (default: 3000)
  --timeout-ms <ms>     Navigation/request timeout in ms (default: 15000)
  --browser-exe <path>  Explicit Chromium executable path
  --playwright <path>   Explicit playwright-core/playwright module path
  --setup <kind>        Provider setup told to the page: off|settled|later|open (default: settled)
  --steps <file>        Run this module's default export on every opened page; a throw fails the route
  --reuse-page          Reuse one page and navigate via host.navigate/goto instead of fresh page per route
  --json <path>         Optional path to write full JSON report
  --shots <dir>         Save one screenshot and the visible text per route into this directory
  --idle-ms <ms>        Leave each page open and idle this long after it settles (default: 0)
  --hidden-ms <ms>      Then send host.visibilityChanged(visible=false) and wait this long (default: 0)
  --push-ms <ms>        While idle and hidden, push one sessions.changed event this often (default: 0, off)
  --help                Show this message
`)
}

function parseArgs(argv) {
  const opts = {
    webapp: DEFAULT_WEBAPP_DIR,
    emitBin: null,
    routes: [...DEFAULT_ROUTES],
    profile: 'default',
    theme: 'dark',
    skin: 'portal',
    waitMs: 3000,
    timeoutMs: 15000,
    browserExe: null,
    playwright: null,
    reusePage: false,
    jsonOut: null,
    shots: null,
    idleMs: 0,
    hiddenMs: 0,
    pushMs: 0,
    help: false
  }
  const take = (i, flag) => {
    if (i + 1 >= argv.length) throw new Error(`Missing value for ${flag}`)
    return argv[i + 1]
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    switch (arg) {
      case '--webapp': opts.webapp = path.resolve(take(i++, arg)); break
      case '--emit-bin': opts.emitBin = path.resolve(take(i++, arg)); break
      case '--routes':
        opts.routes = take(i++, arg).split(',').map(s => s.trim()).filter(Boolean)
        break
      case '--profile': opts.profile = take(i++, arg); break
      case '--theme': opts.theme = take(i++, arg); break
      case '--skin': opts.skin = take(i++, arg); break
      case '--setup': opts.setup = take(i++, arg); break
      case '--steps': opts.steps = take(i++, arg); break
      case '--wait-ms': opts.waitMs = Number(take(i++, arg)); break
      case '--timeout-ms': opts.timeoutMs = Number(take(i++, arg)); break
      case '--browser-exe': opts.browserExe = path.resolve(take(i++, arg)); break
      case '--playwright': opts.playwright = path.resolve(take(i++, arg)); break
      case '--reuse-page': opts.reusePage = true; break
      case '--json': opts.jsonOut = path.resolve(take(i++, arg)); break
      case '--shots': opts.shots = path.resolve(take(i++, arg)); break
      case '--idle-ms': opts.idleMs = Number(take(i++, arg)); break
      case '--hidden-ms': opts.hiddenMs = Number(take(i++, arg)); break
      case '--push-ms': opts.pushMs = Number(take(i++, arg)); break
      case '--help': case '-h': opts.help = true; break
      default: throw new Error(`Unknown argument: ${arg}`)
    }
  }
  return opts
}

function detectBrowserExe(explicit) {
  const candidates = []
  if (explicit) candidates.push(explicit)
  if (process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH) {
    candidates.push(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH)
  }
  const cacheRoot = path.join(os.homedir(), '.cache', 'ms-playwright')
  if (fs.existsSync(cacheRoot)) {
    const entries = fs.readdirSync(cacheRoot)
    const revNum = name => {
      const m = /-(\d+)$/.exec(name)
      return m ? Number(m[1]) : 0
    }
    const full = entries.filter(e => e.startsWith('chromium-')).sort((a, b) => revNum(b) - revNum(a))
    const shell = entries.filter(e => e.startsWith('chromium_headless_shell-')).sort((a, b) => revNum(b) - revNum(a))
    for (const dir of full) {
      candidates.push(path.join(cacheRoot, dir, 'chrome-linux64', 'chrome'))
      candidates.push(path.join(cacheRoot, dir, 'chrome-linux', 'chrome'))
      candidates.push(path.join(cacheRoot, dir, 'chrome-mac-arm64', 'Google Chrome for Testing.app', 'Contents', 'MacOS', 'Google Chrome for Testing'))
    }
    for (const dir of shell) {
      candidates.push(path.join(cacheRoot, dir, 'chrome-headless-shell-linux64', 'chrome-headless-shell'))
      candidates.push(path.join(cacheRoot, dir, 'chrome-linux', 'headless_shell'))
      candidates.push(path.join(cacheRoot, dir, 'chrome-headless-shell-mac-arm64', 'chrome-headless-shell'))
    }
  }
  for (const cand of candidates) {
    if (cand && fs.existsSync(cand)) return cand
  }
  throw new Error(
    `No Chromium binary found. Checked: ${candidates.slice(0, 6).join(', ') || '(none)'}. Pass --browser-exe <path>.`
  )
}

async function loadPlaywright(explicit) {
  const home = os.homedir()
  const moduleCandidates = []
  if (explicit) moduleCandidates.push(explicit)
  if (process.env.PLAYWRIGHT_MODULE) moduleCandidates.push(process.env.PLAYWRIGHT_MODULE)
  moduleCandidates.push('playwright-core', 'playwright')
  for (const root of [
    path.join(home, '.hermes', 'hermes-agent', 'node_modules'),
    path.join(home, 'hermes-agent', 'node_modules')
  ]) {
    moduleCandidates.push(path.join(root, 'playwright-core', 'index.mjs'))
    moduleCandidates.push(path.join(root, 'playwright-core', 'index.js'))
    moduleCandidates.push(path.join(root, 'playwright', 'index.mjs'))
    moduleCandidates.push(path.join(root, 'playwright', 'index.js'))
  }
  const errors = []
  for (const cand of moduleCandidates) {
    try {
      const target = cand.startsWith('/') || cand.startsWith('.')
        ? (fs.existsSync(cand)
          ? (fs.statSync(cand).isDirectory()
            ? pathToFileURL(path.join(cand, 'index.mjs')).href
            : pathToFileURL(cand).href)
          : null)
        : cand
      if (!target) continue
      const mod = await import(target)
      const pw = mod.chromium ? mod : (mod.default?.chromium ? mod.default : null)
      if (pw?.chromium) return { pw, resolved: cand }
    } catch (err) {
      errors.push(`${cand}: ${err.message}`)
    }
  }
  throw new Error(
    `Could not load playwright-core or playwright. Pass --playwright <path>.\nAttempts:\n  ${errors.slice(0, 6).join('\n  ')}`
  )
}

function resolveEmitBin(explicit) {
  const candidates = []
  if (explicit) candidates.push(explicit)
  if (process.env.WINGS_EMIT_EMBED_BIN) candidates.push(process.env.WINGS_EMIT_EMBED_BIN)
  const exe = process.platform === 'win32' ? 'emit_embed_script.exe' : 'emit_embed_script'
  if (process.env.CARGO_TARGET_DIR) {
    candidates.push(path.join(process.env.CARGO_TARGET_DIR, 'debug', 'examples', exe))
    candidates.push(path.join(process.env.CARGO_TARGET_DIR, 'release', 'examples', exe))
  }
  candidates.push(path.join(REPO_ROOT, 'target', 'debug', 'examples', exe))
  candidates.push(path.join(REPO_ROOT, 'target', 'release', 'examples', exe))
  for (const cand of candidates) {
    if (cand && fs.existsSync(cand)) return cand
  }
  throw new Error(
    `Compiled emit_embed_script binary not found. Checked: ${candidates.join(', ')}. ` +
    'Build it with: cargo build -p wings-webview --example emit_embed_script --offline'
  )
}

function computePrepaintHash(html) {
  const re = /<script\b([^>]*)>([\s\S]*?)<\/script/gi
  let m
  while ((m = re.exec(html)) !== null) {
    const attrs = m[1] || ''
    if (/\bsrc\s*=/i.test(attrs)) continue
    const typeMatch = /\btype\s*=\s*["']?([^"'\s>]+)/i.exec(attrs)
    if (typeMatch) {
      const t = typeMatch[1].toLowerCase()
      if (t !== 'text/javascript' && t !== 'application/javascript') continue
    }
    return crypto.createHash('sha256').update(m[2], 'utf8').digest('base64')
  }
  return null
}

function buildCspHeader(port, prepaintHash) {
  const hashPart = prepaintHash ? ` 'sha256-${prepaintHash}'` : ''
  return [
    "default-src 'none'",
    `script-src 'self' blob: 'wasm-unsafe-eval'${hashPart}`,
    "script-src-attr 'none'",
    "style-src 'self' 'unsafe-inline'",
    "font-src 'self' data:",
    `connect-src 'self' ws://127.0.0.1:${port} data: blob: https://nousresearch.github.io https://hermes-agent.nousresearch.com`,
    "img-src 'self' data: blob: https: http:",
    "media-src 'self' data: blob: https: http:",
    "worker-src 'self' blob:",
    "frame-src 'self' blob: data:",
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'none'",
    "frame-ancestors 'none'"
  ].join('; ')
}

const WS_TICKET_TTL_MS = 30_000
const WS_SOCKET_PATHS = {
  gateway: '/api/ws',
  'host-terminal': '/api/host-terminal',
  'speak-stream': '/api/audio/speak-stream',
  'transcribe-stream': '/api/audio/transcribe-stream'
}

function ticketPrefixForSocket(socket) {
  return socket === 'plugin' ? 'hermes-plugin-ticket.' : 'hermes-gateway-ticket.'
}

function publicProtocolForSocket(socket) {
  return socket === 'plugin' ? 'hermes-plugin-v1' : 'hermes-gateway-v1'
}

function createWsTicketStore() {
  const entries = new Map()
  const digest = token => crypto.createHash('sha256').update(String(token), 'utf8').digest('hex')
  const prune = now => {
    for (const [k, v] of entries.entries()) {
      if (v.expiresAt <= now) entries.delete(k)
    }
  }
  return {
    /** The agent of each socket that was opened, in order. */
    dialed: [],
    register(token, socket, agent) {
      const now = Date.now()
      prune(now)
      entries.set(digest(token), { socket, agent, expiresAt: now + WS_TICKET_TTL_MS })
    },
    consume(token, expectedSocket) {
      if (typeof token !== 'string' || !token) return false
      const now = Date.now()
      const key = digest(token)
      const entry = entries.get(key)
      if (!entry) return false
      entries.delete(key)
      if (entry.expiresAt <= now) return false
      this.dialed.push(entry.agent)
      return entry.socket === expectedSocket
    }
  }
}

function getSingleHeader(req, lowerName) {
  const raw = req.rawHeaders || []
  let found
  for (let i = 0; i < raw.length; i += 2) {
    if (raw[i].toLowerCase() === lowerName) {
      if (found !== undefined) return { duplicate: true, value: undefined }
      found = raw[i + 1].trim()
    }
  }
  return { duplicate: false, value: found }
}

function rejectUpgrade(sock, status, reason, errorCode) {
  const body = JSON.stringify({ error: errorCode })
  sock.end(
    `HTTP/1.1 ${status} ${reason}\r\n` +
    'Content-Type: application/json; charset=utf-8\r\n' +
    `Content-Length: ${Buffer.byteLength(body)}\r\n` +
    'Cache-Control: no-store\r\n' +
    'Connection: close\r\n\r\n' +
    body
  )
}

function stripDialQuery(search) {
  const raw = search.startsWith('?') ? search.slice(1) : search
  if (!raw) return ''
  const kept = []
  for (const seg of raw.split('&')) {
    if (!seg) continue
    const eq = seg.indexOf('=')
    const rawKey = eq === -1 ? seg : seg.slice(0, eq)
    let decodedKey = rawKey
    try {
      decodedKey = decodeURIComponent(rawKey.replace(/\+/g, ' '))
    } catch {
      // Keep raw key for fail-closed handling.
    }
    const lower = decodedKey.toLowerCase()
    if (lower === 'native_dial' || lower === 'ticket') continue
    kept.push(seg)
  }
  return kept.length > 0 ? `?${kept.join('&')}` : ''
}

function isApiProxyPath(pathname) {
  return pathname.startsWith('/api/') && pathname !== '/api/ws' && !pathname.startsWith('/api/ws/')
}

function isNoSpaFallbackPath(pathname) {
  return pathname.startsWith('/api/') || pathname.startsWith('/webapp/') || pathname.startsWith('/__wings_ws/') || pathname === '/ws'
}

function startStaticServer(webappDir, gateway, onDirectApi, wsTickets) {
  const rootReal = fs.realpathSync(webappDir)
  const indexHtml = fs.readFileSync(path.join(rootReal, 'index.html'), 'utf8')
  const prepaintHash = computePrepaintHash(indexHtml)
  const sockets = new Set()
  let cspHeader = ''
  let staticOrigin = ''

  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url || '/', 'http://127.0.0.1')
    let pathname = '/'
    try {
      pathname = decodeURIComponent(reqUrl.pathname)
    } catch {
      res.writeHead(400)
      res.end('Bad Request')
      return
    }

    const origin = getSingleHeader(req, 'origin')
    const site = getSingleHeader(req, 'sec-fetch-site')
    if (
      req.method === 'OPTIONS' ||
      origin.duplicate ||
      (origin.value !== undefined && origin.value !== staticOrigin) ||
      site.duplicate ||
      (site.value !== undefined && site.value !== 'same-origin' && site.value !== 'none')
    ) {
      res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8' })
      res.end('403 Forbidden\n')
      return
    }

    if (isNoSpaFallbackPath(pathname)) {
      if (isApiProxyPath(pathname) && onDirectApi) {
        onDirectApi(`${req.method} ${pathname}${reqUrl.search}`)
      }
      res.writeHead(404, {
        'content-type': 'application/json; charset=utf-8',
        'cache-control': 'no-store'
      })
      res.end(JSON.stringify({ error: 'not_found' }))
      return
    }

    if (req.method !== 'GET' && req.method !== 'HEAD') {
      res.writeHead(405, { allow: 'GET, HEAD' })
      res.end('Method Not Allowed')
      return
    }

    const rel = pathname.replace(/^\/+/, '')
    let filePath = path.resolve(rootReal, rel || 'index.html')
    if (!filePath.startsWith(rootReal + path.sep) && filePath !== rootReal) {
      res.writeHead(403)
      res.end('Forbidden')
      return
    }
    let isIndex = filePath === path.join(rootReal, 'index.html')
    if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
      if (path.extname(rel)) {
        res.writeHead(404)
        res.end('Not Found')
        return
      }
      filePath = path.join(rootReal, 'index.html')
      isIndex = true
    }

    const ext = path.extname(filePath).toLowerCase()
    const headers = {
      'content-type': MIME_TYPES[ext] || 'application/octet-stream',
      'cache-control': 'no-store',
      'x-content-type-options': 'nosniff'
    }
    if (isIndex && cspHeader) {
      headers['content-security-policy'] = cspHeader
    }
    res.writeHead(200, headers)
    if (req.method === 'HEAD') {
      res.end()
      return
    }
    fs.createReadStream(filePath).pipe(res)
  })

  server.on('upgrade', (req, clientSocket, head) => {
    const reqUrl = new URL(req.url || '/', 'http://127.0.0.1')
    const origin = getSingleHeader(req, 'origin')
    if (origin.duplicate || origin.value !== staticOrigin) {
      rejectUpgrade(clientSocket, 403, 'Forbidden', 'forbidden')
      return
    }
    if (req.method !== 'GET') {
      rejectUpgrade(clientSocket, 405, 'Method Not Allowed', 'method_not_allowed')
      return
    }
    if (!reqUrl.pathname.startsWith('/__wings_ws/')) {
      rejectUpgrade(clientSocket, 404, 'Not Found', 'not_found')
      return
    }
    const socketName = reqUrl.pathname.slice('/__wings_ws/'.length)
    let targetPath = WS_SOCKET_PATHS[socketName] || null
    if (socketName === 'plugin') {
      const pluginPath = (reqUrl.searchParams.get('path') || '').trim()
      if (!pluginPath.startsWith('/api/plugins/') || pluginPath.length <= '/api/plugins/'.length || pluginPath.includes('..') || pluginPath.includes('\\')) {
        rejectUpgrade(clientSocket, 400, 'Bad Request', 'invalid_request')
        return
      }
      targetPath = pluginPath
    }
    if (!targetPath) {
      rejectUpgrade(clientSocket, 404, 'Not Found', 'not_found')
      return
    }
    const rawProtoVals = []
    const rawHdrs = req.rawHeaders || []
    for (let i = 0; i < rawHdrs.length; i += 2) {
      if (rawHdrs[i].toLowerCase() === 'sec-websocket-protocol') rawProtoVals.push(rawHdrs[i + 1])
    }
    const splitProtos = rawProtoVals.flatMap(v => v.split(',')).map(s => s.trim())
    if (rawProtoVals.length > 0 && splitProtos.some(t => !t)) {
      rejectUpgrade(clientSocket, 400, 'Bad Request', 'invalid_protocol')
      return
    }
    const prefix = ticketPrefixForSocket(socketName)
    const ticketMatches = splitProtos.filter(p => p.startsWith(prefix) && p.length > prefix.length)
    const anyTicketMatches = splitProtos.filter(p => p.startsWith('hermes-gateway-ticket.') || p.startsWith('hermes-plugin-ticket.'))
    if (ticketMatches.length !== 1 || anyTicketMatches.length !== 1) {
      rejectUpgrade(clientSocket, 403, 'Forbidden', 'forbidden')
      return
    }
    const ticket = ticketMatches[0].slice(prefix.length)
    if (!wsTickets.consume(ticket, socketName)) {
      rejectUpgrade(clientSocket, 401, 'Unauthorized', 'unauthorized')
      return
    }
    const forwardedSearch = stripDialQuery(reqUrl.search)
    const upSocket = net.connect(gateway.port, '127.0.0.1', () => {
      const lines = [`GET ${targetPath}${forwardedSearch} HTTP/1.1`]
      for (const [k, v] of Object.entries(req.headers)) {
        if (v === undefined) continue
        const lower = k.toLowerCase()
        if (lower === 'host') {
          lines.push(`Host: 127.0.0.1:${gateway.port}`)
        } else if (lower === 'origin' || lower === 'cookie' || lower === 'authorization' || lower === 'x-hermes-session-token') {
          continue
        } else {
          lines.push(`${k}: ${Array.isArray(v) ? v.join(', ') : v}`)
        }
      }
      upSocket.write(`${lines.join('\r\n')}\r\n\r\n`)
      if (head?.length) upSocket.write(head)
      clientSocket.pipe(upSocket).pipe(clientSocket)
    })
    upSocket.on('error', () => clientSocket.destroy())
    clientSocket.on('error', () => upSocket.destroy())
  })

  server.on('connection', sock => {
    sockets.add(sock)
    sock.on('close', () => sockets.delete(sock))
  })

  const close = () => new Promise(resolve => {
    if (typeof server.closeAllConnections === 'function') server.closeAllConnections()
    for (const sock of sockets) sock.destroy()
    server.close(() => resolve())
  })

  return new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address()
      cspHeader = buildCspHeader(addr.port, prepaintHash)
      staticOrigin = `http://127.0.0.1:${addr.port}`
      resolve({
        server,
        port: addr.port,
        origin: staticOrigin,
        close
      })
    })
  })
}

async function startMockGateway(webappDir, timeoutMs, onSpawn) {
  const scriptPath = path.join(__dirname, 'mock_gateway.mjs')
  const child = spawn(
    process.execPath,
    [scriptPath, '--port', '0', '--serve-webapp', webappDir],
    { cwd: REPO_ROOT, stdio: ['ignore', 'pipe', 'pipe'] }
  )
  if (typeof onSpawn === 'function') onSpawn(child)
  const stderrChunks = []
  child.stderr.on('data', chunk => stderrChunks.push(chunk.toString('utf8')))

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
        finish(new Error(`mock_gateway.mjs exited early (code=${code}, signal=${signal}). stderr: ${stderrChunks.join('')}`))
      }
      const onError = err => {
        finish(new Error(`mock_gateway.mjs failed to start: ${err.message}`))
      }
      const timer = setTimeout(() => {
        finish(new Error(`mock_gateway.mjs timed out waiting for ready JSON. stderr: ${stderrChunks.join('')}`))
      }, timeoutMs)
      rl.on('line', line => {
        const trimmed = line.trim()
        if (!trimmed.startsWith('{')) return
        try {
          const parsed = JSON.parse(trimmed)
          if (typeof parsed.port === 'number' && typeof parsed.token === 'string') {
            finish(null, parsed)
          }
        } catch {
          // Ignore non-ready JSON lines.
        }
      })
      child.once('exit', onExit)
      child.once('error', onError)
    })
  } catch (err) {
    await killProcessByPid(child.pid)
    throw err
  }

  return {
    pid: child.pid,
    child,
    port: ready.port,
    token: ready.token,
    url: ready.url || `http://127.0.0.1:${ready.port}`
  }
}

async function killProcessByPid(pid) {
  if (!pid || !Number.isInteger(pid)) return
  try {
    process.kill(pid, 'SIGTERM')
  } catch {
    return
  }
  const deadline = Date.now() + 2000
  while (Date.now() < deadline) {
    try {
      process.kill(pid, 0)
    } catch {
      return
    }
    await new Promise(r => setTimeout(r, 50))
  }
  try {
    process.kill(pid, 'SIGKILL')
  } catch {
    // Already exited.
  }
}

function nonEmpty(val) {
  if (typeof val !== 'string') return null
  const t = val.trim()
  return t.length > 0 ? t : null
}

// The gateway reads the agent from the address: `http_proxy/scope.rs`.
const PROFILE_LISTS = {
  active: ['GET', 'POST'], import: ['POST'], 'projects/tree': ['GET'], sessions: ['GET'],
  'sessions/pull-requests': ['POST'], 'sessions/sidebar': ['GET']
}
function withAgent(method, apiPath, query, agent) {
  const rest = apiPath.replace(/\/+$/, '').match(/^\/api\/profiles\/(.+)$/)?.[1]
  const pathNamesAgent = rest && !PROFILE_LISTS[rest]?.includes(method)
  if (pathNamesAgent || new URLSearchParams(query).has('profile')) return query
  return `${query}${query ? '&' : ''}profile=${encodeURIComponent(agent)}`
}

function createBridgeDispatcher({ origin, gateway, profile, theme, skin, wsTickets }) {
  // As `sync_secondary_context`: the bridge answers for the agent the window shows now.
  const follow = next => { profile = next }
  const connectionId = 'local'
  const mode = 'local'
  const resolvedSkin = nonEmpty(skin) && skin.toLowerCase() !== 'default' ? skin.trim() : 'portal'
  const resolvedTheme = theme === 'light' ? 'light' : 'dark'
  const wsOrigin = origin.replace(/^http:\/\//, 'ws://').replace(/^https:\/\//, 'wss://')

  function connectionDescriptor(reqConnId, reqProfile) {
    return {
      baseUrl: origin,
      isFullscreen: false,
      logs: [],
      nativeOverlayWidth: 0,
      token: '',
      wsUrl: `${wsOrigin}/__wings_ws/gateway`,
      windowButtonPosition: null,
      mode,
      authMode: 'native',
      profile: reqProfile || profile,
      connectionId: reqConnId || connectionId,
      // As `host_bridge.rs`: one gateway serves all its agents over the page's own socket.
      sharedPrimary: (reqConnId || connectionId) === connectionId && (reqProfile || profile) !== profile
    }
  }

  function handleBridgeCall(method, args, state) {
    state.bridgeMethods.add(method)
    switch (method) {
      case 'gatewayService.get':
        return { supported: false }
      case 'setup.closed':
        return { ok: true }
      case 'getConnection':
        return connectionDescriptor(null, nonEmpty(args[0]))
      case 'getConnectionFor': {
        const target = (args[0] && typeof args[0] === 'object') ? args[0] : {}
        return {
          ...connectionDescriptor(nonEmpty(target.connectionId), nonEmpty(target.profile)),
          registryScoped: true
        }
      }
      case 'getProfileRoutes':
        return []
      case 'getVersion':
        return {
          appVersion: '0.1.0',
          backendVersion: '',
          electronVersion: '0.0.0',
          nodeVersion: '0.0.0',
          platform: process.platform,
          hermesRoot: ''
        }
      case 'getMachineProfile':
        return { arch: process.arch, locale: 'en-US', platform: process.platform }
      case 'profiles.snapshot':
        // The app holds no list, so the page asks the gateway itself.
        return { result: null }
      case 'revalidateConnection':
        return { ok: true, rebuilt: false }
      case 'connections.list':
        return {
          version: 2,
          primary: connectionId,
          launchMode: 'primary',
          secureTokenStorage: false,
          connections: [{
            id: connectionId,
            kind: mode,
            label: 'This device',
            tokenSet: false,
            tokenPreview: null
          }]
        }
      case 'getConnectionConfig':
        return {
          envOverride: false,
          mode,
          profile: nonEmpty(args[0]),
          remoteAuthMode: 'token',
          remoteOauthConnected: false,
          remoteTokenPreview: null,
          remoteTokenSet: false,
          secureTokenStorage: false,
          remoteTokenPlainText: false,
          remoteUrl: '',
          cloudOrg: '',
          sshHost: '',
          sshUser: '',
          sshPort: null,
          sshKeyPath: '',
          sshRemoteHermesPath: '',
          sshRemoteProfile: '',
          launcher: null
        }
      case 'getAgentRoster':
        return {
          agents: [],
          primaryConnectionId: connectionId,
          sources: [{
            connectionId,
            label: 'This device',
            kind: mode,
            reachable: true
          }]
        }
      case 'uiPreferences.write':
        return { ok: true }
      case 'uiPreferences.read':
        return {
          exists: true,
          revision: 1,
          values: {
            'hermes.desktop.agentShell.v1': 'true',
            'hermes-desktop-mode-v1': resolvedTheme,
            'hermes-desktop-theme-v2': resolvedSkin,
            'hermes.desktop.guidance.v1': JSON.stringify({
              firstTimeSplash: 'seen',
              renameSplash: 'not_applicable'
            })
          }
        }
      case 'desktopPluginsRoot':
        return ''
      case 'pluginDecisions.read':
        return { exists: false, values: {} }
      case 'pluginDecisions.write':
        return { ok: true }
      case 'signalDeepLinkReady':
        return { ok: true }
      case 'settings.getDefaultProjectDir':
        return { defaultLabel: '', dir: null, resolvedCwd: '' }
      case 'getSecretStorageEncryption':
        return { on: false }
      case 'cloud.status':
        return { portalBaseUrl: '', signedIn: false }
      case 'readFileDataUrl':
        return {
          ok: false,
          error: 'unsupported',
          message: 'Unavailable in embedded mode',
          path: typeof args[0] === 'string' ? args[0] : ''
        }
      case 'profile.getDefault':
        return { connectionId, profile }
      case 'profile.setDefault': {
        const arg = (args[0] && typeof args[0] === 'object') ? args[0] : {}
        return {
          connectionId: nonEmpty(arg.connectionId) || connectionId,
          profile: nonEmpty(arg.profile) || profile
        }
      }
      case 'profile.set':
      case 'profile.remember':
        return { profile: typeof args[0] === 'string' ? args[0] : null }
      case 'logLine':
        return { ok: true }
      case 'dataUrlReadMax.get':
        return { maxMb: 16, defaultMaxMb: 16, maxBytes: 16 * 1024 * 1024 }
      case 'fetchLinkTitle':
        return ''
      case 'presence.get':
        return { idleSeconds: null }
      case 'updates.check':
        return { supported: false }
      case 'setKeepAwake':
      case 'wingsShortcutRecorder':
        return { ok: true }
      case 'reportRendererError':
        state.rendererErrors.push(args[0])
        return { ok: true }
      default:
        state.unhandledBridgeMethods.add(method)
        return { ok: false, error: 'unsupported_in_native_embed' }
    }
  }

  async function handleApiRequest(id, request, state) {
    const req = (request && typeof request === 'object') ? request : {}
    const method = (nonEmpty(req.method) || 'GET').toUpperCase()
    const rawTarget = String(req.path ?? req.url ?? '').trim()
    const noFrag = rawTarget.split('#')[0]
    const qIdx = noFrag.indexOf('?')
    const apiPath = qIdx === -1 ? noFrag : noFrag.slice(0, qIdx)
    const inlineQuery = qIdx === -1 ? '' : noFrag.slice(qIdx + 1)
    if (!apiPath.startsWith('/')) {
      return {
        type: 'host.apiResponse',
        payload: {
          id,
          ok: false,
          error: { code: 'invalid_request', message: "API path must start with '/'", status: 400 }
        }
      }
    }
    let query = nonEmpty(req.query) || (inlineQuery || '')
    const headers = { 'x-hermes-session-token': gateway.token }
    if (req.headers && typeof req.headers === 'object') {
      for (const [k, v] of Object.entries(req.headers)) {
        const lower = k.toLowerCase()
        if (STRIPPED_REQ_HEADERS.has(lower) || typeof v !== 'string') continue
        if (/[\r\n\0]/.test(v)) continue
        headers[lower] = v
      }
    }
    const reqProfile = nonEmpty(req.profile)
    if (reqProfile && !/[\r\n\0]/.test(reqProfile)) {
      headers['X-Hermes-Profile'] = reqProfile
      query = withAgent(method, apiPath, query, reqProfile)
    }
    const reqConnId = nonEmpty(req.connectionId)
    if (reqConnId && !/[\r\n\0]/.test(reqConnId)) {
      headers['X-Hermes-Connection-Id'] = reqConnId
    }

    let body
    if (req.body !== undefined && req.body !== null) {
      if (typeof req.body === 'string') {
        body = req.body
      } else {
        if (!Object.keys(headers).some(k => k.toLowerCase() === 'content-type')) {
          headers['content-type'] = 'application/json'
        }
        body = JSON.stringify(req.body)
      }
    }

    const url = `http://127.0.0.1:${gateway.port}${apiPath}${query ? `?${query}` : ''}`
    state.apiCalls += 1
    try {
      const resp = await fetch(url, {
        method,
        headers,
        body: method === 'GET' || method === 'HEAD' ? undefined : body,
        signal: AbortSignal.timeout(10000)
      })
      const text = await resp.text()
      noteTraffic(state, method, `${apiPath}${query ? `?${query}` : ''}`, byteLen(text))
      if (resp.status >= 200 && resp.status <= 299) {
        let parsed
        if (text.length > 0) {
          try {
            parsed = JSON.parse(text)
          } catch {
            parsed = text
          }
        }
        return {
          type: 'host.apiResponse',
          payload: { id, ok: true, ...(parsed !== undefined ? { body: parsed } : {}) }
        }
      }
      state.apiErrors.push({ method, target: `${apiPath}${query ? `?${query}` : ''}`, status: resp.status, body: text.slice(0, 200) })
      return {
        type: 'host.apiResponse',
        payload: {
          id,
          ok: false,
          error: {
            code: `http_${resp.status}`,
            message: `upstream returned HTTP ${resp.status}`,
            status: resp.status,
            ...(text.length > 0 ? { body: text } : {})
          }
        }
      }
    } catch (err) {
      state.apiErrors.push({ method, target: apiPath, status: 502, body: err.message })
      return {
        type: 'host.apiResponse',
        payload: {
          id,
          ok: false,
          error: { code: 'bad_gateway', message: 'upstream transport error', status: 502 }
        }
      }
    }
  }

  async function handleMintWsTicket(id, payload, state) {
    const socket = nonEmpty(payload.socket) || 'gateway'
    const reqProfile = nonEmpty(payload.profile) || profile
    const reqPlugin = nonEmpty(payload.pluginId) || nonEmpty(payload.plugin)
    const mintParams = new URLSearchParams({ socket, profile: reqProfile })
    if (reqPlugin) mintParams.set('plugin', reqPlugin)
    state.wsCalls.push({ socket, profile: reqProfile, ...(reqPlugin ? { plugin: reqPlugin } : {}) })
    const formatMinted = ticket => {
      wsTickets.register(ticket, socket, reqProfile)
      const protocols = [publicProtocolForSocket(socket), `${ticketPrefixForSocket(socket)}${ticket}`]
      const wsUrl = `${wsOrigin}/__wings_ws/${encodeURIComponent(socket)}?native_dial=1&ticket=${encodeURIComponent(ticket)}`
      return {
        type: 'host.bridgeResponse',
        payload: { id, ok: true, payload: { ok: true, wsUrl, protocols } }
      }
    }
    try {
      const resp = await fetch(
        `http://127.0.0.1:${gateway.port}/api/webapp/socket-ticket?${mintParams.toString()}`,
        {
          method: 'POST',
          headers: {
            'x-hermes-session-token': gateway.token
          },
          signal: AbortSignal.timeout(5000)
        }
      )
      if (resp.ok) {
        const data = await resp.json().catch(() => null)
        const ticket = typeof data?.ticket === 'string' ? data.ticket : ''
        if (ticket) return formatMinted(ticket)
      }
      if (socket === 'gateway') {
        const authResp = await fetch(
          `http://127.0.0.1:${gateway.port}/api/auth/ws-ticket?profile=${encodeURIComponent(reqProfile)}`,
          {
            method: 'POST',
            headers: { 'x-hermes-session-token': gateway.token },
            signal: AbortSignal.timeout(5000)
          }
        )
        if (authResp.ok) {
          const data = await authResp.json().catch(() => null)
          const ticket = typeof data?.ticket === 'string' ? data.ticket : ''
          if (ticket) return formatMinted(ticket)
        }
      }
      return {
        type: 'host.bridgeResponse',
        payload: { id, ok: true, payload: { ok: false, error: `http_${resp.status}` } }
      }
    } catch {
      return {
        type: 'host.bridgeResponse',
        payload: { id, ok: true, payload: { ok: false, error: 'bad_gateway' } }
      }
    }
  }

  async function dispatch(raw, state) {
    let msg = raw
    if (typeof msg === 'string') {
      try {
        msg = JSON.parse(msg)
      } catch {
        return null
      }
    }
    if (!msg || typeof msg !== 'object') return null
    const payload = msg.payload && typeof msg.payload === 'object' ? msg.payload : {}
    const id = msg.id != null ? String(msg.id) : (payload.id != null ? String(payload.id) : '')
    const isReq = msg.kind === 'req' && id !== ''
    const label = msg.type === 'guest.bridge'
      ? `guest.bridge:${payload.method}`
      : (msg.type === 'guest.api' ? `guest.api:${payload.request?.path || payload.request?.url || ''}` : msg.type)

    if (isReq) state.inFlight.set(id, { label, startedAt: Date.now() })
    try {
      switch (msg.type) {
        case 'guest.bridge': {
          const result = handleBridgeCall(String(payload.method || ''), Array.isArray(payload.args) ? payload.args : [], state)
          return { type: 'host.bridgeResponse', payload: { id, ok: true, payload: result } }
        }
        case 'guest.api':
          return await handleApiRequest(id, payload.request, state)
        case 'guest.mintWsTicket':
          return await handleMintWsTicket(id, payload, state)
        case 'guest.openExternal':
          return { type: 'host.bridgeResponse', payload: { id, ok: true } }
        case 'guest.clipboard':
        case 'guest.dialog':
        case 'guest.notify':
          return { type: 'host.bridgeResponse', payload: { id, ok: true, payload: { ok: false, unsupported: true } } }
        default:
          state.events.push({ type: msg.type, payload })
          return null
      }
    } finally {
      if (isReq) state.inFlight.delete(id)
    }
  }

  return { dispatch, follow }
}

const byteLen = value => Buffer.byteLength(typeof value === 'string' ? value : String(value ?? ''), 'utf8')

/** Adds one exchange to the current phase of a route's traffic ledger. */
function noteTraffic(state, kind, name, bytes) {
  const phase = (state.traffic[state.phase] ??= { requests: 0, bytes: 0, by: {} })
  const row = (phase.by[`${kind} ${name}`] ??= { n: 0, bytes: 0 })
  if (kind !== 'event') {
    phase.requests += 1
    row.n += 1
  } else {
    row.n += 1
  }
  phase.bytes += bytes
  row.bytes += bytes
}

/** Records gateway WebSocket calls and replies, naming each reply by its request's method. */
function trackSocketTraffic(ws, state) {
  const methods = new Map()
  const parse = frame => {
    try { return JSON.parse(String(frame.payload)) } catch { return null }
  }
  noteTraffic(state, 'ws-open', new URL(ws.url()).pathname, 0)
  ws.on('framesent', frame => {
    const msg = parse(frame)
    if (msg?.id != null && msg.method) methods.set(msg.id, msg.method)
    if (msg?.method) noteTraffic(state, 'rpc', msg.method, byteLen(frame.payload))
  })
  ws.on('framereceived', frame => {
    const msg = parse(frame)
    const reply = msg?.id != null ? methods.get(msg.id) : null
    const phase = (state.traffic[state.phase] ??= { requests: 0, bytes: 0, by: {} })
    const name = reply ? `rpc ${reply}` : `event ${msg?.params?.type || msg?.method || 'other'}`
    const row = (phase.by[name] ??= { n: 0, bytes: 0 })
    if (!reply) row.n += 1
    row.bytes += byteLen(frame.payload)
    phase.bytes += byteLen(frame.payload)
  })
}

function makeRouteState() {
  return {
    phase: 'open',
    traffic: {},
    pageErrors: [],
    pageScripts: new Set(),
    consoleErrors: [],
    requestFailed: [],
    bridgeMethods: new Set(),
    unhandledBridgeMethods: new Set(),
    inFlight: new Map(),
    rendererErrors: [],
    apiCalls: 0,
    apiErrors: [],
    directApiCalls: [],
    wsCalls: [],
    events: []
  }
}

/** Waits `ms`, asking the mock gateway to push one `sessions.changed` event every `pushMs`. */
async function waitWithPushes(page, gateway, ms, pushMs) {
  const until = Date.now() + ms
  while (Date.now() < until) {
    await page.waitForTimeout(Math.min(pushMs > 0 ? pushMs : ms, until - Date.now()))
    if (pushMs > 0 && Date.now() < until) {
      await fetch(`http://127.0.0.1:${gateway.port}/__wings__/sessions-changed`, {
        method: 'POST',
        headers: { 'x-hermes-session-token': gateway.token }
      }).catch(() => {})
    }
  }
}

async function probePage(page, route) {
  return page.evaluate(({ selectors, expectedRoute }) => {
    const bodyText = document.body?.innerText || ''
    const hasDesktopIpcError =
      bodyText.includes('Desktop IPC bridge is unavailable') ||
      bodyText.includes("Hermes couldn't start") ||
      bodyText.includes('Hermes couldn\u2019t start')
    const hasSignInScreen = /\bSign in to Hermes(?!\s+Cloud\b)/.test(bodyText)
    const isVisible = el => {
      if (!el) return false
      const cs = getComputedStyle(el)
      if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false
      const r = el.getBoundingClientRect()
      return r.width > 0 && r.height > 0
    }
    const visibleOuterRail = []
    const matchedOuterRail = []
    for (const sel of selectors) {
      const nodes = [...document.querySelectorAll(sel)]
      for (const node of nodes) {
        const slot = node.getAttribute('data-slot') || sel
        matchedOuterRail.push(slot)
        if (isVisible(node)) {
          const r = node.getBoundingClientRect()
          visibleOuterRail.push({
            selector: sel,
            slot,
            width: Math.round(r.width),
            height: Math.round(r.height),
            display: getComputedStyle(node).display
          })
        }
      }
    }
    const styleEl = document.getElementById('wings-embed-chrome-hide')
    const visibleSlots = [...new Set(
      [...document.querySelectorAll('[data-slot]')].filter(isVisible).map(el => el.getAttribute('data-slot'))
    )].sort()
    const visibleNavs = [...document.querySelectorAll('nav')].filter(isVisible).map(el => {
      const r = el.getBoundingClientRect()
      return {
        slot: el.getAttribute('data-slot') || null,
        ariaLabel: el.getAttribute('aria-label') || null,
        x: Math.round(r.x),
        y: Math.round(r.y),
        width: Math.round(r.width),
        height: Math.round(r.height)
      }
    })
    return {
      route: expectedRoute,
      finalUrl: window.location.href,
      finalHash: window.location.hash,
      hasDesktopIpcError,
      hasSignInScreen,
      bodyTextLen: bodyText.trim().length,
      bodySnippet: bodyText.replace(/\s+/g, ' ').trim().slice(0, 240),
      rootChildCount: document.getElementById('root')?.children.length ?? 0,
      hasHermesDesktop: Boolean(window.hermesDesktop),
      uiSurfaceFlag: window.__HERMES_UI_SURFACE__ === undefined ? null : String(window.__HERMES_UI_SURFACE__),
      chromeHideStylePresent: Boolean(styleEl),
      matchedOuterRail,
      visibleOuterRail,
      visibleSlots,
      visibleNavs,
      outerRailHidden: visibleOuterRail.length === 0
    }
  }, { selectors: OUTER_RAIL_SELECTORS, expectedRoute: route })
}

function rawWsUpgradeStatus(port, reqPath, extraHeaders = {}) {
  return new Promise((resolve, reject) => {
    const sock = net.connect(port, '127.0.0.1')
    sock.setTimeout(3000)
    let buf = ''
    let settled = false
    const finish = (err, val) => {
      if (settled) return
      settled = true
      sock.destroy()
      if (err) reject(err)
      else resolve(val)
    }
    sock.once('connect', () => {
      const lines = [
        `GET ${reqPath} HTTP/1.1`,
        `Host: 127.0.0.1:${port}`,
        'Upgrade: websocket',
        'Connection: Upgrade',
        'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==',
        'Sec-WebSocket-Version: 13'
      ]
      for (const [k, v] of Object.entries(extraHeaders)) lines.push(`${k}: ${v}`)
      sock.write(`${lines.join('\r\n')}\r\n\r\n`)
    })
    sock.on('data', chunk => {
      buf += chunk.toString('latin1')
      const idx = buf.indexOf('\r\n\r\n')
      if (idx !== -1) {
        const statusLine = buf.slice(0, buf.indexOf('\r\n'))
        const m = /^HTTP\/1\.[01]\s+(\d{3})\b/.exec(statusLine)
        finish(null, { status: m ? Number(m[1]) : 0, head: buf.slice(0, idx) })
      }
    })
    sock.once('timeout', () => finish(new Error(`WS upgrade self-check timed out for ${reqPath}`)))
    sock.once('error', err => finish(err))
    sock.once('end', () => finish(new Error(`WS upgrade closed before headers for ${reqPath}`)))
  })
}

async function runSecuritySelfChecks(staticSrv, dispatcher, profile) {
  const checks = []
  const expect = (name, actual, expected) => {
    const ok = actual === expected
    checks.push({ name, expected, actual, ok })
    if (!ok) throw new Error(`security self-check failed [${name}]: expected ${expected}, got ${actual}`)
  }

  const noOrigin = await fetch(`${staticSrv.origin}/api/health`)
  expect('api_get_no_origin_404', noOrigin.status, 404)

  const postNoOrigin = await fetch(`${staticSrv.origin}/api/health`, {
    method: 'POST',
    headers: { 'sec-fetch-site': 'same-origin' }
  })
  expect('api_post_without_origin_404', postNoOrigin.status, 404)

  const evilOrigin = await fetch(`${staticSrv.origin}/api/health`, {
    headers: { origin: 'https://evil.example' }
  })
  expect('api_get_evil_origin_403', evilOrigin.status, 403)

  const wsNoTicket = await rawWsUpgradeStatus(staticSrv.port, '/__wings_ws/gateway', {
    Origin: staticSrv.origin
  })
  expect('ws_missing_ticket_403', wsNoTicket.status, 403)

  const wsNoOrigin = await rawWsUpgradeStatus(staticSrv.port, '/__wings_ws/gateway', {
    'Sec-WebSocket-Protocol': 'hermes-gateway-v1, hermes-gateway-ticket.forged'
  })
  expect('ws_missing_origin_403', wsNoOrigin.status, 403)

  const mintedReply = await dispatcher.dispatch(
    { kind: 'req', id: 'selfcheck-mint-1', type: 'guest.mintWsTicket', payload: { socket: 'gateway', profile } },
    makeRouteState()
  )
  const minted = mintedReply?.payload?.payload
  if (!minted?.ok || !Array.isArray(minted.protocols) || !String(minted.wsUrl || '').includes('native_dial=1')) {
    throw new Error(`security self-check failed [ws_mint_ticket]: ${JSON.stringify(mintedReply)}`)
  }
  const protoHeader = minted.protocols.join(', ')
  const wsFirst = await rawWsUpgradeStatus(staticSrv.port, '/__wings_ws/gateway?native_dial=1', {
    Origin: staticSrv.origin,
    'Sec-WebSocket-Protocol': protoHeader
  })
  expect('ws_valid_ticket_101', wsFirst.status, 101)

  const wsReplay = await rawWsUpgradeStatus(staticSrv.port, '/__wings_ws/gateway?native_dial=1', {
    Origin: staticSrv.origin,
    'Sec-WebSocket-Protocol': protoHeader
  })
  expect('ws_replayed_ticket_401', wsReplay.status, 401)

  const wsForged = await rawWsUpgradeStatus(staticSrv.port, '/__wings_ws/gateway', {
    Origin: staticSrv.origin,
    'Sec-WebSocket-Protocol': 'hermes-gateway-v1, hermes-gateway-ticket.forged'
  })
  expect('ws_unknown_ticket_401', wsForged.status, 401)

  return { passed: true, checks }
}

// Pages the bundle loads ahead for a sidebar Wings hides. `script_lean.rs` stops that by the words
// the bundle has for it, so a new bundle shows here when it changed them.
function spareScripts(route, loaded) {
  const own = { cron: '/cron', artifacts: '/artifacts', profiles: '/profiles' }
  return [...loaded].filter(name => !own[name] || !route.startsWith(own[name])).sort()
}

async function main() {
  const opts = parseArgs(process.argv.slice(2))
  if (opts.help) {
    printHelp()
    return
  }
  if (!fs.existsSync(path.join(opts.webapp, 'index.html'))) {
    throw new Error(`dist-webapp index.html not found at: ${opts.webapp}`)
  }

  const emitBin = resolveEmitBin(opts.emitBin)
  const browserExe = detectBrowserExe(opts.browserExe)
  const { pw, resolved: playwrightModule } = await loadPlaywright(opts.playwright)

  let gateway = null
  let staticSrv = null
  let browser = null
  let browserPid = null
  let activeState = makeRouteState()

  const cleanup = async () => {
    if (browser) {
      const b = browser
      browser = null
      await b.close().catch(() => {})
    }
    if (browserPid) {
      const pid = browserPid
      browserPid = null
      await killProcessByPid(pid)
    }
    if (staticSrv) {
      const s = staticSrv
      staticSrv = null
      await s.close().catch(() => {})
    }
    if (gateway) {
      const g = gateway
      gateway = null
      await killProcessByPid(g.pid)
    }
  }

  const onSignal = sig => {
    console.error(`[test_embed_bridge] received ${sig}, shutting down`)
    cleanup().finally(() => process.exit(sig === 'SIGTERM' ? 143 : 130))
  }
  process.once('SIGINT', onSignal)
  process.once('SIGTERM', onSignal)

  try {
    gateway = await startMockGateway(opts.webapp, opts.timeoutMs, child => {
      gateway = { pid: child.pid, child }
    })
    const wsTickets = createWsTicketStore()
    staticSrv = await startStaticServer(opts.webapp, gateway, entry => {
      activeState.directApiCalls.push(entry)
    }, wsTickets)

    const embedScript = execFileSync(
      emitBin,
      [
        '--origin', staticSrv.origin,
        '--route', opts.routes[0] || '/settings',
        '--theme', opts.theme,
        '--skin', opts.skin,
        '--profile', opts.profile,
        '--setup', opts.setup || 'settled',
        '--webapp-dir', opts.webapp
      ],
      { encoding: 'utf8', maxBuffer: 4 * 1024 * 1024 }
    )
    if (!embedScript.trim()) {
      throw new Error('emit_embed_script produced empty output')
    }

    const dispatcher = createBridgeDispatcher({
      origin: staticSrv.origin,
      gateway,
      profile: opts.profile,
      theme: opts.theme,
      skin: opts.skin,
      wsTickets
    })
    const securitySelfChecks = await runSecuritySelfChecks(staticSrv, dispatcher, opts.profile)

    browser = await pw.chromium.launch({
      executablePath: browserExe,
      headless: true,
      args: [
        '--disable-dev-shm-usage',
        '--mute-audio',
        ...(process.platform === 'linux' ? ['--no-sandbox', '--disable-setuid-sandbox'] : [])
      ]
    })
    browserPid = typeof browser.process === 'function' ? browser.process()?.pid ?? null : null

    const context = await browser.newContext({
      viewport: { width: 1280, height: 800 },
      colorScheme: opts.theme === 'light' ? 'light' : 'dark',
      serviceWorkers: 'block'
    })

    let activePage = null
    await context.exposeFunction('__wingsNativePost', async raw => {
      const stateRef = activeState
      const pageRef = activePage
      const reply = await dispatcher.dispatch(raw, stateRef)
      if (!reply || !pageRef || pageRef.isClosed()) return
      try {
        await pageRef.evaluate(msg => {
          if (typeof window.__wingsRecv === 'function') {
            window.__wingsRecv(msg)
          }
        }, reply)
      } catch {
        // Page navigated or closed while reply was in flight.
      }
    })

    await context.addInitScript(() => {
      window.webkit = window.webkit || {}
      window.webkit.messageHandlers = window.webkit.messageHandlers || {}
      window.webkit.messageHandlers.wingsBridge = {
        postMessage(msg) {
          if (typeof window.__wingsNativePost === 'function') {
            Promise.resolve(window.__wingsNativePost(msg)).catch(() => {})
          }
        }
      }
    })
    await context.addInitScript({ content: embedScript })

    const results = []
    let sharedPage = null
    const attachListeners = page => {
      page.on('websocket', ws => trackSocketTraffic(ws, activeState))
      page.on('pageerror', err => activeState.pageErrors.push(String(err)))
      page.on('request', req => {
        const other = /\/assets\/(cron|artifacts|profiles|workspace)-[^/]+\.js$/.exec(req.url())
        if (other) activeState.pageScripts.add(other[1])
      })
      page.on('console', msg => {
        if (msg.type() === 'error') activeState.consoleErrors.push(msg.text())
      })
      page.on('requestfailed', req => {
        activeState.requestFailed.push({
          url: req.url(),
          method: req.method(),
          failure: req.failure()?.errorText || 'unknown'
        })
      })
    }

    for (const route of opts.routes) {
      const normalized = route.startsWith('/') ? route : `/${route}`
      const routeState = makeRouteState()

      let page
      let isSubsequentReuse = false
      if (opts.reusePage) {
        if (!sharedPage) {
          sharedPage = await context.newPage()
          attachListeners(sharedPage)
        } else {
          isSubsequentReuse = true
        }
        page = sharedPage
      } else {
        page = await context.newPage()
        attachListeners(page)
      }
      activeState = routeState
      activePage = page

      const targetUrl = `${staticSrv.origin}/index.html?shell=redesign&peer=1#${normalized}`
      let navError = null
      try {
        if (isSubsequentReuse) {
          await page.evaluate(to => {
            if (typeof window.__wingsRecv === 'function') {
              window.__wingsRecv({ type: 'host.navigate', payload: { to, replace: false } })
            }
          }, normalized)
        } else {
          await page.goto(targetUrl, { waitUntil: 'domcontentloaded', timeout: opts.timeoutMs })
        }
        await page.waitForTimeout(opts.waitMs)
        if (opts.steps) {
          const steps = await import(pathToFileURL(path.resolve(opts.steps)).href)
          await steps.default({ page, gateway })
          await page.goto(targetUrl, { waitUntil: 'domcontentloaded', timeout: opts.timeoutMs })
          await page.waitForTimeout(opts.waitMs)
        }
        if (opts.shots) {
          fs.mkdirSync(opts.shots, { recursive: true })
          const name = `${normalized.replace(/[^A-Za-z0-9]+/g, '_').replace(/^_+/, '')}-${opts.theme}.png`
          await page.screenshot({ path: path.join(opts.shots, name) })
          const text = await page.evaluate(() => document.body.innerText)
          fs.writeFileSync(path.join(opts.shots, name.replace(/png$/, 'txt')), `${text}\n`)
        }
        for (const [phase, ms] of [['idle', opts.idleMs], ['hidden', opts.hiddenMs]]) {
          if (!(ms > 0)) continue
          routeState.phase = phase
          if (phase === 'hidden') {
            await page.evaluate(() => window.__wingsRecv?.({ type: 'host.visibilityChanged', payload: { visible: false, reason: 'hidden' } }))
          }
          await waitWithPushes(page, gateway, ms, opts.pushMs)
        }
      } catch (err) {
        navError = err.message
        routeState.pageErrors.push(`navigation_error: ${navError}`)
      }

      const probed = await probePage(page, normalized).catch(err => ({
        route: normalized,
        finalUrl: targetUrl,
        finalHash: '',
        hasDesktopIpcError: false,
        hasSignInScreen: false,
        bodyTextLen: 0,
        bodySnippet: `probe_error: ${err.message}`,
        rootChildCount: 0,
        hasHermesDesktop: false,
        uiSurfaceFlag: null,
        chromeHideStylePresent: false,
        matchedOuterRail: [],
        visibleOuterRail: [],
        outerRailHidden: false
      }))

      const timedOutCalls = [...routeState.inFlight.entries()].map(([id, info]) => ({
        id,
        label: info.label,
        elapsedMs: Date.now() - info.startedAt
      }))

      const row = {
        ...probed,
        pageErrors: routeState.pageErrors,
        spareScripts: spareScripts(route, routeState.pageScripts),
        consoleErrors: routeState.consoleErrors,
        unhandledBridgeMethods: [...routeState.unhandledBridgeMethods].sort(),
        bridgeMethods: [...routeState.bridgeMethods].sort(),
        timedOutCalls,
        traffic: routeState.traffic,
        apiCalls: routeState.apiCalls,
        apiErrors: routeState.apiErrors,
        directApiCalls: routeState.directApiCalls,
        wsCalls: routeState.wsCalls,
        rendererErrors: routeState.rendererErrors,
        requestFailed: routeState.requestFailed,
        events: routeState.events.map(e => ({ type: e.type, payload: e.payload }))
      }
      results.push(row)

      if (!opts.reusePage) {
        activePage = null
        await page.close().catch(() => {})
      }
    }

    if (sharedPage) {
      await sharedPage.close().catch(() => {})
    }
    await context.close().catch(() => {})

    const report = {
      schemaVersion: 1,
      webapp: opts.webapp,
      emitBin,
      embedScriptBytes: Buffer.byteLength(embedScript, 'utf8'),
      browserExe,
      playwrightModule,
      staticOrigin: staticSrv.origin,
      mockGatewayPort: gateway.port,
      reusePage: opts.reusePage,
      securitySelfChecks,
      routes: results
    }

    if (opts.jsonOut) {
      fs.mkdirSync(path.dirname(opts.jsonOut), { recursive: true })
      fs.writeFileSync(opts.jsonOut, JSON.stringify(report, null, 2) + '\n')
    }

    console.log(JSON.stringify(report, null, 2))

    const failed = results.filter(r =>
      r.hasDesktopIpcError ||
      r.hasSignInScreen ||
      r.pageErrors.length > 0 ||
      r.spareScripts.length > 0 ||
      r.consoleErrors.length > 0 ||
      r.rendererErrors.length > 0 ||
      r.requestFailed.length > 0 ||
      r.directApiCalls.length > 0 ||
      r.unhandledBridgeMethods.length > 0 ||
      r.timedOutCalls.length > 0 ||
      r.apiErrors.length > 0 ||
      r.events.some(e => e.type === 'guest.closeRequested' || e.type === 'guest.navigateToChatSession') ||
      !r.chromeHideStylePresent ||
      !r.outerRailHidden ||
      !r.hasHermesDesktop ||
      r.uiSurfaceFlag !== null
    )
    if (failed.length > 0) {
      process.exitCode = 1
    }
  } finally {
    process.removeListener('SIGINT', onSignal)
    process.removeListener('SIGTERM', onSignal)
    await cleanup()
  }
}

export {
  createBridgeDispatcher, createWsTicketStore, detectBrowserExe, killProcessByPid, loadPlaywright,
  makeRouteState, resolveEmitBin, startMockGateway, startStaticServer
}

if (process.argv[1] && import.meta.url === pathToFileURL(fs.realpathSync(process.argv[1])).href) {
  main().catch(err => {
    console.error(`[test_embed_bridge] fatal: ${err.stack || err.message}`)
    process.exit(1)
  })
}
