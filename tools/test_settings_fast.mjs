#!/usr/bin/env node
// End-to-end check for fast Settings opening (Model > Subagents) against the real
// built webapp bundle, Rust-emitted document-start script, headless Chromium, and
// tools/mock_gateway.mjs behind a delay + fixture overlay.
//
//   node tools/test_settings_fast.mjs --webapp <dist-webapp> --emit-bin <emit_embed_script>
//        [--playwright <path>] [--browser-exe <path>] [--theme dark|light]
//        [--delays default|slow|<json>] [--shots <dir>]
//
// Prints one JSON report; exits 1 when any check fails.
import { execFileSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import path from 'node:path'

import {
  detectBrowserExe, killProcessByPid, loadPlaywright, resolveEmitBin, startMockGateway
} from './test_embed_bridge.mjs'

const ROUTE = '/settings?tab=config:model&page=delegation'
const MIME = {
  '.css': 'text/css; charset=utf-8', '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8', '.json': 'application/json; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8', '.png': 'image/png',
  '.svg': 'image/svg+xml', '.woff': 'font/woff', '.woff2': 'font/woff2', '.wasm': 'application/wasm'
}
const SCHEMA_FIELDS = {
  'delegation.model': { type: 'string', description: 'Model used for delegated subagents' },
  'delegation.provider': { type: 'string', description: 'Provider used for delegated subagents' },
  'delegation.max_iterations': { type: 'number', description: 'Max iterations per subagent' },
  'delegation.reasoning_effort': { type: 'select', description: 'Reasoning effort', options: ['', 'low', 'medium', 'high'] }
}
const ROUTING_BASE = {
  configured: 'default', blocked_reason: null,
  backends: [
    { name: 'default', label: 'Default', description: 'One provider and model.', available: true, reason: '', builtin: true },
    { name: 'model_map', label: 'Model routes', description: 'Named route per task.', available: true, reason: '', builtin: false }
  ],
  model_map: { options: [], default: null },
  profile_routes: { profiles: [], default: null },
  profiles: ['default', 'research']
}
const MODELS_V1 = {
  provider: 'alpha', model: 'alpha-1',
  providers: [
    { slug: 'alpha', name: 'Alpha Lab', authenticated: true, models: ['alpha-1', 'alpha-2'], featured_models: ['alpha-1'], capabilities: {} },
    { slug: 'beta', name: 'Beta Cloud', authenticated: true, models: ['beta-1'], featured_models: ['beta-1'], capabilities: {} }
  ]
}
const MODELS_V2 = {
  ...MODELS_V1,
  providers: [
    ...MODELS_V1.providers,
    { slug: 'refresh', name: 'Refresh Lab', authenticated: true, models: ['refresh-1'], featured_models: [], capabilities: {} }
  ]
}

const opts = { theme: 'dark', delays: 'default' }
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i].replace(/^--/, '').replace(/-(\w)/g, (_, c) => c.toUpperCase())
  opts[key] = process.argv[i + 1]
}
const webapp = path.resolve(opts.webapp || '')
if (!fs.existsSync(path.join(webapp, 'index.html'))) throw new Error('--webapp <dist-webapp> is required')

function resolveDelays(spec) {
  if (spec === 'slow') return { '/api/config/schema': 3000, '/api/config': 2000, '/api/delegation/routing': 5000, '/api/model/options': 10000 }
  if (spec === 'default') return { '/api/config/schema': 600, '/api/config': 400, '/api/delegation/routing': 900, '/api/model/options': 4500 }
  return JSON.parse(spec)
}

function prepaintHash(html) {
  const m = /<script\b(?![^>]*\bsrc\s*=)[^>]*>([\s\S]*?)<\/script>/i.exec(html)
  return m ? crypto.createHash('sha256').update(m[1], 'utf8').digest('base64') : null
}

async function startProxy(gatewayPort, state) {
  const log = []
  let t0 = Date.now()
  const server = http.createServer(async (req, res) => {
    const u = new URL(req.url, 'http://127.0.0.1')
    const p = u.pathname
    const delay = state.delays[p] || 0
    const entry = { method: req.method, path: p, query: u.search.slice(1), tAsked: Date.now() - t0, tAnswered: null, status: 0 }
    log.push(entry)
    const chunks = []
    for await (const c of req) chunks.push(c)
    const body = Buffer.concat(chunks)
    if (delay > 0) await new Promise(r => setTimeout(r, delay))
    const send = (status, obj) => {
      const buf = Buffer.from(typeof obj === 'string' || Buffer.isBuffer(obj) ? obj : JSON.stringify(obj))
      entry.status = status
      entry.tAnswered = Date.now() - t0
      res.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'content-length': buf.length })
      res.end(buf)
    }
    if (req.method === 'GET' && p === '/api/config/schema') return send(200, { category_order: ['delegation'], fields: SCHEMA_FIELDS })
    if (req.method === 'GET' && p === '/api/delegation/routing') return send(200, ROUTING_BASE)
    if (req.method === 'GET' && p === '/api/model/options') {
      state.modelCalls += 1
      if (state.failModels) return send(502, { detail: 'catalog error' })
      return send(200, state.models)
    }
    if (req.method !== 'GET' && req.method !== 'HEAD' && (p === '/api/config' || p.startsWith('/api/delegation/'))) {
      state.writes.push({ method: req.method, path: p, t: Date.now() - t0 })
    }
    try {
      const hdrs = { ...req.headers }
      delete hdrs.host; delete hdrs['content-length']
      const up = await fetch(`http://127.0.0.1:${gatewayPort}${req.url}`, {
        method: req.method, headers: hdrs, body: ['GET', 'HEAD'].includes(req.method) ? undefined : body,
        signal: AbortSignal.timeout(30000)
      })
      const buf = Buffer.from(await up.arrayBuffer())
      if (req.method === 'GET' && p === '/api/config' && up.status === 200) {
        const cfg = JSON.parse(buf.toString('utf8'))
        cfg.delegation = { model: state.delegationModel || 'alpha-1', provider: 'alpha', max_iterations: 40, reasoning_effort: 'medium', ...(cfg.delegation || {}) }
        return send(200, cfg)
      }
      entry.status = up.status; entry.tAnswered = Date.now() - t0
      res.writeHead(up.status, { 'content-type': up.headers.get('content-type') || 'application/octet-stream', 'content-length': buf.length })
      res.end(buf)
    } catch (err) { send(502, { error: String(err) }) }
  })
  server.on('upgrade', (req, sock, head) => {
    const up = net.connect(gatewayPort, '127.0.0.1', () => {
      const hdrs = [`GET ${req.url} HTTP/1.1`, `Host: 127.0.0.1:${gatewayPort}`]
      for (let i = 0; i < req.rawHeaders.length; i += 2) {
        if (req.rawHeaders[i].toLowerCase() !== 'host') hdrs.push(`${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}`)
      }
      up.write(hdrs.join('\r\n') + '\r\n\r\n')
      if (head?.length) up.write(head)
      up.pipe(sock); sock.pipe(up)
    })
    up.on('error', () => sock.destroy()); sock.on('error', () => up.destroy())
  })
  await new Promise(r => server.listen(0, '127.0.0.1', r))
  return {
    port: server.address().port,
    close: () => new Promise(r => server.close(r)),
    reset(now) { t0 = now; log.length = 0 },
    snapshot() { return log.slice() }
  }
}

async function startStatic(dir, proxyPort) {
  const html = fs.readFileSync(path.join(dir, 'index.html'), 'utf8')
  const hash = prepaintHash(html)
  let port = 0
  const server = http.createServer((req, res) => {
    const u = new URL(req.url, 'http://127.0.0.1')
    const rel = u.pathname === '/' ? 'index.html' : u.pathname.replace(/^\/+/, '')
    let file = path.join(dir, rel)
    if (!fs.existsSync(file) || fs.statSync(file).isDirectory()) file = path.join(dir, 'index.html')
    const csp = [
      "default-src 'none'", `script-src 'self' blob: 'wasm-unsafe-eval'${hash ? ` 'sha256-${hash}'` : ''}`,
      "script-src-attr 'none'", "style-src 'self' 'unsafe-inline'", "font-src 'self' data:",
      `connect-src 'self' ws://127.0.0.1:${port} data: blob:`, "img-src 'self' data: blob: https: http:", "worker-src 'self' blob:"
    ].join('; ')
    res.writeHead(200, { 'content-type': MIME[path.extname(file)] || 'application/octet-stream', 'content-security-policy': csp })
    fs.createReadStream(file).pipe(res)
  })
  server.on('upgrade', (req, sock, head) => {
    const u = new URL(req.url, 'http://127.0.0.1')
    const up = net.connect(proxyPort, '127.0.0.1', () => {
      const hdrs = [`GET /api/ws${u.search} HTTP/1.1`, `Host: 127.0.0.1:${proxyPort}`]
      for (let i = 0; i < req.rawHeaders.length; i += 2) {
        if (req.rawHeaders[i].toLowerCase() !== 'host') hdrs.push(`${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}`)
      }
      up.write(hdrs.join('\r\n') + '\r\n\r\n')
      if (head?.length) up.write(head)
      up.pipe(sock); sock.pipe(up)
    })
    up.on('error', () => sock.destroy()); sock.on('error', () => up.destroy())
  })
  await new Promise(r => server.listen(0, '127.0.0.1', r))
  port = server.address().port
  return { port, origin: `http://127.0.0.1:${port}`, close: () => new Promise(r => server.close(r)) }
}

// Host-side cache mirroring GatewayPortalUpstream's SettingsCache contract.
function createCache() {
  let visit = 1; let epoch = 1
  const swr = new Map(); const previews = new Map(); const flights = new Map()
  const listeners = new Set()
  const READ_ONLY_POST = new Set(['/api/webapp/experiments/evaluate', '/api/webapp/socket-ticket', '/api/auth/ws-ticket', '/api/sessions/owner-backfill'])
  const normQ = q => [...new URLSearchParams(q || '').entries()].filter(([k]) => k !== 'profile').sort().map(([k, v]) => v ? `${k}=${v}` : k).join('&')
  const keyOf = (cid, prof, p, q) => JSON.stringify([cid || 'local', prof || 'default', p, normQ(q)])
  const isSwr = (p, q) => p === '/api/config/schema' || (p === '/api/model/options' && !/(?:^|&)(?:refresh|picker_usage)=(?:1|true)(?:&|$)/i.test(q))
  const isPrev = (p, q) => (p === '/api/delegation/routing' && !q) || (p === '/api/config' && !/(?:^|&)include_defaults=(?:0|false)(?:&|$)/i.test(q))
  const run = (cid, prof, p, q, fetcher, notifyPrev) => {
    const k = keyOf(cid, prof, p, q)
    const fk = `${epoch}\0${k}`
    if (flights.has(fk)) return flights.get(fk)
    const myE = epoch; const myV = visit
    const prom = (async () => {
      const r = await fetcher()
      if (r.status === 200 && myE === epoch) {
        if (isSwr(p, normQ(q))) {
          swr.set(k, { body: r.body, text: r.text, visit: myV })
          if (notifyPrev !== null && notifyPrev !== r.text) {
            for (const fn of listeners) fn({ path: p, query: normQ(q), profile: prof, connectionId: cid })
          }
        }
        if (isPrev(p, normQ(q))) previews.set(k, { body: r.body })
      }
      return r
    })().finally(() => { if (flights.get(fk) === prom) flights.delete(fk) })
    flights.set(fk, prom)
    return prom
  }
  return {
    beginVisit() { visit += 1 },
    clear() { epoch += 1; swr.clear(); previews.clear(); flights.clear() },
    onUpdate(fn) { listeners.add(fn); return () => listeners.delete(fn) },
    preview(cid, prof, p, q) { return previews.get(keyOf(cid, prof, p, q))?.body ?? null },
    prefetchSubagents(cid, prof, make) {
      for (const [p, q] of [['/api/config/schema', ''], ['/api/config', ''], ['/api/delegation/routing', ''], ['/api/model/options', 'explicit_only=1']]) {
        const hit = swr.get(keyOf(cid, prof, p, q))
        if (hit && hit.visit === visit) continue
        run(cid, prof, p, q, make(p, q), hit ? hit.text : null).catch(() => {})
      }
    },
    fetch(cid, prof, method, p, q, fetcher) {
      if (method !== 'GET' && method !== 'HEAD') {
        if (!READ_ONLY_POST.has(p)) { epoch += 1; swr.clear(); previews.clear(); flights.clear() }
        return fetcher()
      }
      const k = keyOf(cid, prof, p, q)
      if (isSwr(p, normQ(q))) {
        const hit = swr.get(k)
        if (hit) {
          if (hit.visit < visit) run(cid, prof, p, q, fetcher, hit.text).catch(() => {})
          return Promise.resolve({ status: 200, body: structuredClone(hit.body), text: hit.text, fromCache: true })
        }
      }
      if (isSwr(p, normQ(q)) || isPrev(p, normQ(q)) || p === '/api/config' || p === '/api/profiles') {
        return run(cid, prof, p, q, fetcher, null)
      }
      return fetcher()
    }
  }
}

async function openSubagents({ context, staticSrv, proxy, token, cache, embedScript, theme, profile = 'default', shots, shotTag, useCache = true, onBeforeRetry = null }) {
  const t0 = Date.now()
  proxy.reset(t0)
  const doFetch = async (method, p, q, headers, body) => {
    const r = await fetch(`http://127.0.0.1:${proxy.port}${p}${q ? `?${q}` : ''}`, {
      method, headers: { 'x-hermes-session-token': token, ...headers },
      body: ['GET', 'HEAD'].includes(method) ? undefined : body, signal: AbortSignal.timeout(30000)
    })
    const text = await r.text()
    let parsed; try { parsed = text ? JSON.parse(text) : undefined } catch { parsed = text }
    return { status: r.status, body: parsed, text }
  }
  let page = null
  const unsub = useCache ? cache.onUpdate(d => {
    if (page && !page.isClosed()) {
      page.evaluate(detail => window.__wingsRecv?.({ type: 'host.nativeEvent', payload: { name: 'wings.settingsCacheUpdated', detail } }), d).catch(() => {})
    }
  }) : () => {}
  if (useCache) {
    cache.beginVisit()
    cache.prefetchSubagents('local', profile, (p, q) => () => doFetch('GET', p, q, { 'x-hermes-profile': profile }, undefined))
  }
  page = await context.newPage()
  const pageErrors = []
  page.on('pageerror', e => pageErrors.push(String(e)))
  await page.exposeFunction('__sfPost', async raw => {
    const msg = typeof raw === 'string' ? JSON.parse(raw) : raw
    const p = msg.payload || {}; const id = msg.id ?? p.id
    let reply = null
    if (msg.type === 'guest.api') {
      const req = p.request || {}
      const method = String(req.method || 'GET').toUpperCase()
      const rawPath = String(req.path || '').split('#')[0]
      const qi = rawPath.indexOf('?')
      const apiPath = qi === -1 ? rawPath : rawPath.slice(0, qi)
      const q = req.query || (qi === -1 ? '' : rawPath.slice(qi + 1))
      const prof = req.profile || profile; const cid = req.connectionId || 'local'
      const hdrs = { 'x-hermes-profile': prof }
      let body
      if (req.body !== undefined && req.body !== null) {
        if (typeof req.body === 'string') body = req.body
        else { hdrs['content-type'] = 'application/json'; body = JSON.stringify(req.body) }
      }
      const r = useCache
        ? await cache.fetch(cid, prof, method, apiPath, q, () => doFetch(method, apiPath, q, hdrs, body))
        : await doFetch(method, apiPath, q, hdrs, body)
      reply = r.status >= 200 && r.status <= 299
        ? { type: 'host.apiResponse', payload: { id, ok: true, body: r.body } }
        : { type: 'host.apiResponse', payload: { id, ok: false, error: { code: `http_${r.status}`, message: `HTTP ${r.status}`, status: r.status } } }
    } else if (msg.type === 'guest.bridge') {
      const m = p.method; const args = p.args || []
      const ok = val => ({ type: 'host.bridgeResponse', payload: { id, ok: true, payload: val } })
      if (m === 'settings.preview' && useCache) {
        const a = args[0] || {}; const [ap, aq] = String(a.path || '').split('?')
        const data = cache.preview(a.connectionId || 'local', a.profile || profile, ap, aq || '')
        reply = ok(data !== null ? { ok: true, data } : { ok: false })
      } else if (m === 'settings.prefetch' && useCache) {
        const a = args[0] || {}
        if (String(a.route || '').includes('page=delegation')) {
          cache.prefetchSubagents(a.connectionId || 'local', a.profile || profile, (ap, aq) => () => doFetch('GET', ap, aq, { 'x-hermes-profile': a.profile || profile }, undefined))
        }
        reply = ok({ ok: true })
      } else if (m === 'getConnection' || m === 'getConnectionFor') {
        reply = ok({ baseUrl: staticSrv.origin, wsUrl: `ws://127.0.0.1:${staticSrv.port}/__wings_ws/gateway`, token: '', mode: 'local', authMode: 'native', profile, connectionId: 'local', isFullscreen: false, logs: [], nativeOverlayWidth: 0 })
      } else if (m === 'connections.list') {
        reply = ok({ version: 2, primary: 'local', launchMode: 'primary', secureTokenStorage: false, connections: [{ id: 'local', kind: 'local', label: 'This device', tokenSet: false, tokenPreview: null }] })
      } else if (m === 'getAgentRoster') {
        reply = ok({ agents: [], primaryConnectionId: 'local', sources: [{ connectionId: 'local', label: 'This device', kind: 'local', reachable: true }] })
      } else if (m === 'getProfileRoutes') reply = ok([])
      else if (m === 'uiPreferences.read') reply = ok({ exists: true, revision: 1, values: { 'hermes.desktop.agentShell.v1': 'true', 'hermes-desktop-mode-v1': theme, 'hermes-desktop-theme-v2': 'portal', 'hermes.desktop.guidance.v1': '{"firstTimeSplash":"seen","renameSplash":"not_applicable"}' } })
      else if (m === 'pluginDecisions.read') reply = ok({ exists: false, values: {} })
      else if (m === 'dataUrlReadMax.get') reply = ok({ maxMb: 16, defaultMaxMb: 16, maxBytes: 16 * 1048576 })
      else if (m === 'updates.check') reply = ok({ supported: false })
      else if (m === 'cloud.status') reply = ok({ portalBaseUrl: '', signedIn: false })
      else if (m === 'presence.get') reply = ok({ idleSeconds: null })
      else if (m === 'settings.getDefaultProjectDir') reply = ok({ defaultLabel: '', dir: null, resolvedCwd: '' })
      else if (m === 'getSecretStorageEncryption') reply = ok({ on: false })
      else if (m === 'profile.getDefault') reply = ok(null)
      else reply = ok({ ok: true })
    } else if (msg.type === 'guest.mintWsTicket') {
      const r = await doFetch('POST', '/api/auth/ws-ticket', `profile=${encodeURIComponent(profile)}`, {}, undefined)
      const tk = r.body?.ticket || 'mock-ticket'
      reply = { type: 'host.bridgeResponse', payload: { id, ok: true, payload: { ok: true, wsUrl: `ws://127.0.0.1:${staticSrv.port}/__wings_ws/gateway?native_dial=1&ticket=${tk}`, protocols: ['hermes-gateway-v1', `hermes-gateway-ticket.${tk}`] } } }
    }
    if (reply && !page.isClosed()) await page.evaluate(m => window.__wingsRecv?.(m), reply).catch(() => {})
  })
  await page.addInitScript(() => { window.webkit = { messageHandlers: { wingsBridge: { postMessage(m) { Promise.resolve(window.__sfPost(m)).catch(() => {}) } } } } })
  await page.addInitScript({ content: embedScript })
  await page.goto(`${staticSrv.origin}/index.html?shell=redesign&win=secondary#${ROUTE}`, { waitUntil: 'domcontentloaded', timeout: 25000 })

  const m = { firstTextAt: null, provVisAt: null, routingVisAt: null, readOnlySeen: false, readOnlyAtPaint: false, loadingSeen: false, loadingInMenuSeen: false, editableAt: null, errorSeen: false, retryClicked: false, sawOldModel: false }
  let shotLoading = false
  const deadline = t0 + 30000
  while (Date.now() < deadline) {
    const now = Date.now() - t0
    const s = await page.evaluate(() => {
      const txt = document.body?.innerText || ''
      const trig = document.querySelector('[aria-label="Subagent Provider"]')
      const radio = document.querySelector('[role="radiogroup"]')
      const ro = Boolean(document.querySelector('[data-slot="settings-preview-readonly"]')) || Boolean(trig?.closest('[inert]'))
      const loadHint = Boolean(document.querySelector('[data-slot="providers-loading-hint"]'))
      const err = txt.includes('Model catalog unavailable')
      const oldModel = txt.includes('alpha-1')
      return { len: txt.trim().length, trig: Boolean(trig), radio: Boolean(radio), ro, loadHint, err, oldModel }
    }).catch(() => null)
    if (!s) break
    if (s.len > 20 && m.firstTextAt === null) m.firstTextAt = now
    if (s.trig && m.provVisAt === null) { m.provVisAt = now; m.readOnlyAtPaint = s.ro }
    if (s.radio && m.routingVisAt === null) m.routingVisAt = now
    if (s.ro) m.readOnlySeen = true
    if (s.loadHint) m.loadingSeen = true
    if (s.trig && !s.ro && m.editableAt === null) m.editableAt = now
    if (s.err) m.errorSeen = true
    if (s.oldModel) m.sawOldModel = true
    if (s.loadHint && !m.loadingInMenuSeen && !s.ro) {
      await page.locator('[aria-label="Subagent Provider"]').click().catch(() => {})
      await page.waitForTimeout(100)
      m.loadingInMenuSeen = (await page.locator('[data-slot="providers-loading"]').count()) > 0
      if (shots && shotTag && !shotLoading) {
        fs.mkdirSync(shots, { recursive: true })
        await page.screenshot({ path: path.join(shots, `${shotTag}-loading-${theme}.png`) })
        shotLoading = true
      }
      await page.keyboard.press('Escape').catch(() => {})
    }
    if (onBeforeRetry && s.err && !m.retryClicked) {
      m.retryClicked = true
      onBeforeRetry()
      await page.getByRole('button', { name: /retry/i }).first().click()
    }
    const gw = proxy.snapshot()
    const modelsOk = gw.some(r => r.path === '/api/model/options' && r.tAnswered !== null && r.status === 200)
    if (m.provVisAt !== null && m.routingVisAt !== null && m.editableAt !== null && modelsOk && (!onBeforeRetry || m.retryClicked)) break
    await new Promise(r => setTimeout(r, 60))
  }
  await page.waitForTimeout(250)
  let menuItems = []
  try {
    await page.locator('[aria-label="Subagent Provider"]').click({ timeout: 2000 })
    await page.waitForTimeout(150)
    menuItems = await page.locator('[role="option"], [data-slot="select-item"]').allInnerTexts()
    if (shots && shotTag) {
      fs.mkdirSync(shots, { recursive: true })
      await page.screenshot({ path: path.join(shots, `${shotTag}-filled-${theme}.png`) })
    }
    await page.keyboard.press('Escape')
  } catch {}
  const gw = proxy.snapshot()
  unsub()
  await page.close()
  return { milestones: m, menuItems, gw, pageErrors }
}

async function main() {
  const loaded = await loadPlaywright(opts.playwright)
  const chromium = loaded.pw?.chromium || loaded.chromium
  const exe = opts.browserExe || detectBrowserExe()
  const emitBin = resolveEmitBin(opts.emitBin)
  const gwProc = await startMockGateway(webapp, 15000)
  const state = { delays: resolveDelays(opts.delays), models: MODELS_V1, modelCalls: 0, failModelsOnce: false, failAtCall: 0, writes: [] }
  const proxy = await startProxy(gwProc.port, state)
  const staticSrv = await startStatic(webapp, proxy.port)
  const embedScript = execFileSync(emitBin, [
    '--origin', staticSrv.origin, '--route', ROUTE, '--theme', opts.theme,
    '--skin', 'portal', '--profile', 'default', '--setup', 'settled', '--webapp-dir', webapp
  ], { encoding: 'utf8', maxBuffer: 4 * 1024 * 1024 })
  let browser = null
  const checks = []
  const check = (name, ok, detail) => checks.push(ok ? { name, ok } : { name, ok, detail })
  try {
    browser = await chromium.launch({ executablePath: exe, headless: true, args: ['--no-sandbox', '--disable-setuid-sandbox', '--disable-dev-shm-usage'] })
    const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: opts.theme, serviceWorkers: 'block' })
    const cache = createCache()
    // 1. Cold visit: parallel start, coalesced GETs, loading indicator visible, fills providers.
    const v1 = await openSubagents({ context, staticSrv, proxy, token: gwProc.token, cache, embedScript, theme: opts.theme, shots: opts.shots, shotTag: 'subagents' })
    const asked = p => v1.gw.filter(r => r.path === p && r.method === 'GET' && !r.query.includes('include_defaults=false'))
    const starts = ['/api/config/schema', '/api/config', '/api/delegation/routing', '/api/model/options'].map(p => asked(p)[0]?.tAsked)
    const spread = Math.max(...starts) - Math.min(...starts)
    check('v1.all_four_started_in_parallel', starts.every(Number.isFinite) && spread < 250, { starts, spread })
    check('v1.no_duplicate_model_options', asked('/api/model/options').length === 1, asked('/api/model/options'))
    check('v1.no_duplicate_schema', asked('/api/config/schema').length === 1, asked('/api/config/schema'))
    check('v1.loading_providers_shown', v1.milestones.loadingSeen && v1.milestones.loadingInMenuSeen, v1.milestones)
    check('v1.providers_filled', v1.menuItems.some(t => t.includes('Alpha Lab')) && v1.menuItems.some(t => t.includes('Beta Cloud')), v1.menuItems)
    check('v1.no_page_errors', v1.pageErrors.length === 0, v1.pageErrors)

    // 2. Dropped & reopened page: read-only preview at first paint, zero writes, background refresh adopts MODELS_V2.
    state.models = MODELS_V2
    const v2 = await openSubagents({ context, staticSrv, proxy, token: gwProc.token, cache, embedScript, theme: opts.theme })
    check('v2.rendered_readonly_preview_before_fresh_config', v2.milestones.readOnlyAtPaint && v2.milestones.readOnlySeen, v2.milestones)
    check('v2.no_writes_during_preview', state.writes.length === 0, state.writes)
    check('v2.provider_paint_fast_after_first_text', (v2.milestones.provVisAt - v2.milestones.firstTextAt) < 500, v2.milestones)
    check('v2.refresh_updates_provider_list', v2.menuItems.some(t => t.includes('Refresh Lab')), v2.menuItems)
    check('v2.no_page_errors', v2.pageErrors.length === 0, v2.pageErrors)

    // 3. Cache cleared (agent/gateway change): no preview or data leaked from old scope.
    cache.clear()
    state.delegationModel = 'research-model-9'
    state.delays = { '/api/config/schema': 50, '/api/config': 1800, '/api/delegation/routing': 50, '/api/model/options': 100 }
    const v3 = await openSubagents({ context, staticSrv, proxy, token: gwProc.token, cache, embedScript, theme: opts.theme, profile: 'research' })
    check('v3.no_stale_preview_after_clear', !v3.milestones.sawOldModel && v3.milestones.provVisAt >= 1500, v3.milestones)

    // 4. Failure & retry on model options.
    cache.clear()
    state.delays = { '/api/config/schema': 20, '/api/config': 20, '/api/delegation/routing': 20, '/api/model/options': 40 }
    state.failModels = true
    const v4 = await openSubagents({ context, staticSrv, proxy, token: gwProc.token, cache, embedScript, theme: opts.theme, onBeforeRetry: () => { state.failModels = false } })
    check('v4.error_and_retry_recovers', v4.milestones.errorSeen && v4.milestones.retryClicked && v4.menuItems.some(t => t.includes('Refresh Lab')), { m: v4.milestones, menuItems: v4.menuItems })
    console.log(JSON.stringify({ ok: checks.every(c => c.ok), theme: opts.theme, delays: opts.delays, checks, v1: v1.milestones, v2: v2.milestones }, null, 2))
    process.exitCode = checks.every(c => c.ok) ? 0 : 1
  } finally {
    if (browser) await browser.close()
    await staticSrv.close()
    await proxy.close()
    killProcessByPid(gwProc.child?.pid ?? gwProc.pid)
  }
}

main().catch(err => { console.error(err); process.exit(1) })
