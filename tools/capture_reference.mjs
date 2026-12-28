#!/usr/bin/env node
/**
 * Gate 4 reference capture runner for Wings.
 *
 * Drives headless Chromium via Playwright against Hermes Desktop's built Portal
 * React webapp (`dist-webapp/` or a gateway URL serving it) across the scripted
 * states declared in `fixtures/states.json`.
 *
 * For each state, saves `<out>/<id>.png` and `<out>/<id>.meta.json` containing
 * bounding boxes, parsed RGBA values for every color probe, assertion outcomes,
 * and captured console/page/network errors.
 */
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const DEFAULT_STATES_PATH = path.resolve(__dirname, '../fixtures/states.json')
const DEFAULT_CLOCK_ISO = '2026-12-18T00:00:00.000Z'
const DEFAULT_SKIN = 'portal'
const VALID_SKINS = new Set(['portal', 'noir', 'mono'])

const MIME_TYPES = {
  '.css': 'text/css; charset=utf-8',
  '.gif': 'image/gif',
  '.html': 'text/html; charset=utf-8',
  '.ico': 'image/x-icon',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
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

const PROXY_PREFIXES = ['/api', '/v1', '/ws', '/health', '/ready', '/__wings__', '/webapp/']

// Deterministic 1x1 solid #3b82f6 PNG for synthetic attach_fixture steps.
const SYNTHETIC_PNG_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mOwbvr2HwAFYgKzQLzFTwAAAABJRU5ErkJggg=='

function printHelp() {
  console.log(`Usage: node tools/capture_reference.mjs [options]

Options:
  --webapp <dir>          Path to built dist-webapp/ directory (served on 127.0.0.1:0)
  --gateway-url <url>     Gateway or mock_gateway URL (proxied when --webapp is set,
                          or navigated directly when --use-gateway-webapp is set / --webapp omitted)
  --use-gateway-webapp    Load the webapp directly from --gateway-url (when started with --serve-webapp)
  --serve-webapp          Alias for --use-gateway-webapp
  --token <token>         Gateway/webapp session token (exchanged via /webapp/launch -> /webapp/window-session
                          when supported, falling back to sessionStorage seeding otherwise)
  --base-path <path>      Optional base path (default: "")
  --profile <name>        Dashboard profile name (default: "default")
  --skin <name>           Theme skin: portal|noir|mono (default: "portal")
  --states <file>         Path to states.json (default: fixtures/states.json)
  --out <dir>             Output directory for PNGs and meta JSON (required)
  --only <id[,id...]>     Capture only matching state id(s) (repeatable)
  --browser-exe <path>    Explicit Chromium executable path (auto-detected if omitted)
  --playwright <path>     Explicit path to playwright-core or playwright module
  --timeout-ms <ms>       Per-step timeout in ms (default: 15000)
  --wait-ms <ms>          Extra post-rAF settle delay in ms (default: 0)
  --smoke                 Load index.html once and write smoke.png + smoke.meta.json
  --allow-step-errors     Record failed state steps and continue remaining states
  --help                  Show this message
`)
}

function parseArgs(argv) {
  const opts = {
    webapp: null,
    gatewayUrl: null,
    serveWebapp: false,
    token: '',
    basePath: '',
    profile: 'default',
    skin: DEFAULT_SKIN,
    states: DEFAULT_STATES_PATH,
    out: null,
    only: [],
    browserExe: null,
    playwright: null,
    timeoutMs: 15000,
    waitMs: 0,
    smoke: false,
    allowStepErrors: false,
    help: false
  }

  const take = (i, flag) => {
    if (i + 1 >= argv.length) throw new Error(`Missing value for ${flag}`)
    return argv[i + 1]
  }

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    switch (arg) {
      case '--webapp': opts.webapp = path.resolve(take(i++, arg)); break
      case '--gateway-url': opts.gatewayUrl = take(i++, arg).replace(/\/+$/, ''); break
      case '--use-gateway-webapp':
      case '--serve-webapp': opts.serveWebapp = true; break
      case '--token': opts.token = take(i++, arg); break
      case '--base-path': opts.basePath = take(i++, arg); break
      case '--profile': opts.profile = take(i++, arg); break
      case '--skin': opts.skin = take(i++, arg); break
      case '--states': opts.states = path.resolve(take(i++, arg)); break
      case '--out': opts.out = path.resolve(take(i++, arg)); break
      case '--only':
        opts.only.push(...take(i++, arg).split(',').map(s => s.trim()).filter(Boolean))
        break
      case '--browser-exe': opts.browserExe = path.resolve(take(i++, arg)); break
      case '--playwright': opts.playwright = path.resolve(take(i++, arg)); break
      case '--timeout-ms': opts.timeoutMs = Number(take(i++, arg)); break
      case '--wait-ms': opts.waitMs = Number(take(i++, arg)); break
      case '--smoke': opts.smoke = true; break
      case '--allow-step-errors': opts.allowStepErrors = true; break
      case '--help': case '-h': opts.help = true; break
      default: throw new Error(`Unknown argument: ${arg}`)
    }
  }
  return opts
}

function normalizeBasePath(raw) {
  if (!raw || raw === '/') return ''
  const trimmed = raw.replace(/^\/+|\/+$/g, '')
  return trimmed ? `/${trimmed}` : ''
}

function parseViewport(spec) {
  if (spec && typeof spec === 'object' && Number.isFinite(spec.width) && Number.isFinite(spec.height)) {
    return { width: Math.round(spec.width), height: Math.round(spec.height) }
  }
  if (typeof spec === 'string') {
    const m = /^(\d+)x(\d+)$/.exec(spec.trim())
    if (m) return { width: Number(m[1]), height: Number(m[2]) }
  }
  return { width: 1440, height: 900 }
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

function shouldProxy(urlPath) {
  return PROXY_PREFIXES.some(prefix =>
    prefix.endsWith('/') ? urlPath.startsWith(prefix) : (urlPath === prefix || urlPath.startsWith(`${prefix}/`))
  )
}

function startStaticServer(webappDir, gatewayUrl, basePath) {
  const rootReal = fs.realpathSync(webappDir)
  const upstream = gatewayUrl ? new URL(gatewayUrl) : null
  const sockets = new Set()
  let localOrigin = ''

  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url || '/', 'http://127.0.0.1')
    let pathname = decodeURIComponent(reqUrl.pathname)
    if (basePath && (pathname === basePath || pathname.startsWith(`${basePath}/`))) {
      pathname = pathname.slice(basePath.length) || '/'
    }

    if (upstream && shouldProxy(pathname)) {
      const proxyHeaders = { ...req.headers, host: upstream.host }
      if (localOrigin && pathname === '/webapp/window-session' && req.headers.origin === localOrigin) {
        proxyHeaders.origin = upstream.origin
      }
      const proxyReq = http.request(
        {
          hostname: upstream.hostname,
          port: upstream.port || (upstream.protocol === 'https:' ? 443 : 80),
          method: req.method,
          path: `${pathname}${reqUrl.search}`,
          headers: proxyHeaders
        },
        proxyRes => {
          res.writeHead(proxyRes.statusCode || 502, proxyRes.headers)
          proxyRes.pipe(res)
        }
      )
      proxyReq.on('error', err => {
        if (!res.headersSent) res.writeHead(502, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ error: 'gateway_proxy_failed', detail: err.message }))
      })
      req.pipe(proxyReq)
      return
    }

    const rel = pathname.replace(/^\/+/, '')
    let filePath = path.resolve(rootReal, rel || 'index.html')
    if (!filePath.startsWith(rootReal + path.sep) && filePath !== rootReal) {
      res.writeHead(403)
      res.end('Forbidden')
      return
    }
    if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
      // SPA fallback for client-side routes; keep missing asset requests as 404.
      if (path.extname(rel)) {
        res.writeHead(404)
        res.end('Not found')
        return
      }
      filePath = path.join(rootReal, 'index.html')
    }
    const ext = path.extname(filePath).toLowerCase()
    res.writeHead(200, {
      'content-type': MIME_TYPES[ext] || 'application/octet-stream',
      'cache-control': 'no-store'
    })
    fs.createReadStream(filePath).pipe(res)
  })

  if (upstream) {
    server.on('upgrade', (req, clientSocket, head) => {
      const upSocket = net.connect(Number(upstream.port) || 80, upstream.hostname, () => {
        const headers = Object.entries(req.headers)
          .map(([k, v]) => `${k}: ${k.toLowerCase() === 'host' ? upstream.host : v}`)
          .join('\r\n')
        upSocket.write(`${req.method} ${req.url} HTTP/1.1\r\n${headers}\r\n\r\n`)
        if (head?.length) upSocket.write(head)
        clientSocket.pipe(upSocket).pipe(clientSocket)
      })
      upSocket.on('error', () => clientSocket.destroy())
      clientSocket.on('error', () => upSocket.destroy())
    })
  }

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
      localOrigin = `http://127.0.0.1:${addr.port}`
      resolve({ server, origin: localOrigin, port: addr.port, close })
    })
  })
}

async function notifyScenario(origin, basePath, state, token, skin = DEFAULT_SKIN) {
  if (!state.fixture_scenario) return { attempted: false }
  const url = `${origin}${basePath}/__wings__/scenario`
  try {
    const headers = { 'content-type': 'application/json' }
    if (token) headers['X-Hermes-Session-Token'] = token
    const existingPrefs = state.ui_preferences && typeof state.ui_preferences === 'object' && !Array.isArray(state.ui_preferences)
      ? state.ui_preferences
      : {}
    const resp = await fetch(url, {
      method: 'POST',
      headers,
      body: JSON.stringify({
        scenario: state.fixture_scenario,
        state_id: state.id,
        theme: state.theme,
        ui_preferences: {
          ...existingPrefs,
          'hermes-desktop-theme-v2': skin
        }
      }),
      signal: AbortSignal.timeout(4000)
    })
    let data = null
    try {
      data = await resp.json()
    } catch {
      data = null
    }
    return { attempted: true, status: resp.status, ok: resp.ok, data }
  } catch (err) {
    return { attempted: true, ok: false, error: err.message }
  }
}

async function mintWindowTicket(origin, basePath, token) {
  if (!token) return { ok: false, reason: 'no_token' }
  const url = `${origin}${basePath}/api/webapp/window-ticket`
  try {
    const resp = await fetch(url, {
      method: 'POST',
      headers: { 'X-Hermes-Session-Token': token },
      signal: AbortSignal.timeout(4000)
    })
    if (!resp.ok) {
      return { ok: false, status: resp.status, reason: `http_${resp.status}` }
    }
    const data = await resp.json().catch(() => null)
    const ticket = typeof data?.ticket === 'string' ? data.ticket : ''
    if (!/^[A-Za-z0-9_-]{43}$/.test(ticket)) {
      return { ok: false, status: resp.status, reason: 'invalid_ticket_shape' }
    }
    return { ok: true, ticket }
  } catch (err) {
    return { ok: false, reason: 'fetch_error', error: err.message }
  }
}

async function installDeterministicInit(page, { theme, skin = DEFAULT_SKIN, token, basePath, profile, clockIso, injectBootstrap }) {
  if (page.clock?.install) {
    await page.clock.install({ time: new Date(clockIso) })
  }
  await page.addInitScript(cfg => {
    if (cfg.injectBootstrap) {
      if (window.__HERMES_UI_SURFACE__ === undefined) window.__HERMES_UI_SURFACE__ = 'webapp'
      if (window.__HERMES_AUTH_REQUIRED__ === undefined) window.__HERMES_AUTH_REQUIRED__ = false
      if (window.__HERMES_BASE_PATH__ === undefined) window.__HERMES_BASE_PATH__ = cfg.basePath
      if (window.__HERMES_DASHBOARD_PROFILE__ === undefined) window.__HERMES_DASHBOARD_PROFILE__ = cfg.profile
    }
    try {
      const bootBg = cfg.theme === 'dark' ? '#07071a' : '#f2f2f2'
      window.localStorage.setItem('hermes.desktop.agentShell.v1', 'true')
      window.localStorage.setItem('hermes-desktop-mode-v1', cfg.theme)
      window.localStorage.setItem('hermes-desktop-theme-v2', cfg.skin)
      if (cfg.skin !== 'portal') {
        window.localStorage.removeItem('hermes-desktop-profile-themes-v1')
      }
      window.localStorage.setItem('hermes-boot-color-scheme', cfg.theme)
      window.localStorage.setItem('hermes-boot-background', bootBg)
      window.localStorage.setItem(
        'hermes.desktop.guidance.v1',
        JSON.stringify({ firstTimeSplash: 'seen', renameSplash: 'not_applicable' })
      )
      if (cfg.token) {
        const key = `hermes.webapp.session.v1:${JSON.stringify([window.location.origin, cfg.basePath])}`
        window.sessionStorage.setItem(key, cfg.token)
      }
    } catch {
      // Storage blocked on opaque origin.
    }
  }, { theme, skin, token, basePath, profile, injectBootstrap })
}

function stepLocator(page, selector, textMatch) {
  let loc = page.locator(selector)
  if (textMatch) loc = loc.filter({ hasText: textMatch })
  return loc.first()
}

function buildFixtureFiles(step) {
  const specs = Array.isArray(step.files) && step.files.length > 0
    ? step.files
    : [{ filename: step.filename || 'synthetic-fixture.png', mime_type: step.mime_type || 'image/png', base64: step.base64 }]
  return specs.map(spec => ({
    name: spec.filename || 'synthetic-fixture.png',
    mimeType: spec.mime_type || 'image/png',
    buffer: spec.text !== undefined
      ? Buffer.from(String(spec.text), 'utf8')
      : Buffer.from(spec.base64 || SYNTHETIC_PNG_B64, 'base64')
  }))
}

async function runStep(page, step, timeoutMs) {
  const t = step.timeout_ms ?? timeoutMs
  switch (step.action) {
    case 'wait_for':
      await stepLocator(page, step.selector, step.text_match).waitFor({ state: step.state || 'visible', timeout: t })
      return
    case 'click':
      await stepLocator(page, step.selector, step.text_match).click({ timeout: t })
      if (step.park_mouse !== false && step.parkMouse !== false) {
        await page.mouse.move(0, 0)
      }
      return
    case 'right_click':
      await stepLocator(page, step.selector, step.text_match).click({ button: 'right', timeout: t })
      return
    case 'hover':
      await page.locator(step.selector).first().hover({ timeout: t })
      return
    case 'focus':
      await page.locator(step.selector).first().focus({ timeout: t })
      return
    case 'type':
      await page.locator(step.selector).first().fill(step.text || '', { timeout: t })
      return
    case 'press':
      await page.keyboard.press(step.key)
      return
    case 'scroll_to':
      await page.evaluate(({ selector, top, left }) => {
        const el = document.querySelector(selector)
        if (!el) throw new Error(`scroll_to target not found: ${selector}`)
        el.scrollTo({ top: top ?? 0, left: left ?? 0, behavior: 'instant' })
        el.dispatchEvent(new Event('scroll'))
      }, { selector: step.selector, top: step.top, left: step.left })
      return
    case 'wait_ms':
      await page.waitForTimeout(Number(step.ms || 100))
      return
    case 'assert_present': {
      const count = await page.locator(step.selector).count()
      if (count === 0) throw new Error(`Expected selector to be present: ${step.selector}`)
      return
    }
    case 'assert_absent': {
      const count = await page.locator(step.selector).filter({ visible: true }).count()
      if (count > 0) throw new Error(`Expected selector to be absent: ${step.selector} (found ${count})`)
      return
    }
    case 'attach_fixture': {
      const files = buildFixtureFiles(step)
      if (step.trigger_selector) {
        const [chooser] = await Promise.all([
          page.waitForEvent('filechooser', { timeout: t }),
          stepLocator(page, step.trigger_selector, step.text_match).click({ timeout: t })
        ])
        await chooser.setFiles(files)
        return
      }
      await page.locator(step.selector || 'input[type="file"]').first().setInputFiles(files, { timeout: t })
      return
    }
    case 'eval_hook':
      await page.evaluate(async ({ name, args }) => {
        const fn = window.__WINGS_FIXTURE__?.[name]
        if (typeof fn !== 'function') throw new Error(`Missing window.__WINGS_FIXTURE__.${name}`)
        await fn(...(args || []))
      }, { name: step.name, args: step.args })
      return
    default:
      throw new Error(`Unsupported step action: ${step.action}`)
  }
}

async function waitForStablePaint(page, extraWaitMs) {
  let networkidleTimedOut = false
  try {
    await page.waitForLoadState('networkidle', { timeout: 5000 })
  } catch {
    networkidleTimedOut = true
  }
  await page.evaluate(async () => {
    if (document.fonts?.ready) {
      await Promise.race([document.fonts.ready, new Promise(r => setTimeout(r, 4000))])
    }
    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))
  })
  if (extraWaitMs > 0) await page.waitForTimeout(extraWaitMs)
  return { networkidleTimedOut }
}

async function sampleProbesAndAssertions(page, probes, assertions) {
  return page.evaluate(({ probesIn, assertionsIn }) => {
    const parseColor = raw => {
      if (!raw || typeof raw !== 'string') return { raw: raw ?? null }
      const s = raw.trim()
      if (s === 'transparent') return { raw: s, r: 0, g: 0, b: 0, a: 0 }
      let m = /^rgba?\(\s*([\d.]+)\s*[,\s]\s*([\d.]+)\s*[,\s]\s*([\d.]+)(?:\s*[,/]\s*([\d.]+%?))?\s*\)$/i.exec(s)
      if (m) {
        const aRaw = m[4]
        const a = aRaw === undefined ? 1 : (aRaw.endsWith('%') ? parseFloat(aRaw) / 100 : parseFloat(aRaw))
        return { raw: s, r: Math.round(Number(m[1])), g: Math.round(Number(m[2])), b: Math.round(Number(m[3])), a: Number(a.toFixed(4)) }
      }
      m = /^color\(srgb\s+([\d.eE+-]+)\s+([\d.eE+-]+)\s+([\d.eE+-]+)(?:\s*\/\s*([\d.]+%?))?\)$/i.exec(s)
      if (m) {
        const aRaw = m[4]
        const a = aRaw === undefined ? 1 : (aRaw.endsWith('%') ? parseFloat(aRaw) / 100 : parseFloat(aRaw))
        const clamp = v => Math.max(0, Math.min(255, Math.round(v * 255)))
        return { raw: s, r: clamp(Number(m[1])), g: clamp(Number(m[2])), b: clamp(Number(m[3])), a: Number(a.toFixed(4)) }
      }
      return { raw: s }
    }

    const findEl = (selector, textMatch) => {
      const nodes = [...document.querySelectorAll(selector)]
      if (!textMatch) return nodes[0] || null
      return nodes.find(el => (el.textContent || '').trim().includes(textMatch)) || null
    }

    const isVisible = el => {
      if (!el) return false
      const cs = getComputedStyle(el)
      if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false
      const r = el.getBoundingClientRect()
      return r.width > 0 && r.height > 0
    }

    const toRect = r => ({
      x: Number(r.x.toFixed(2)),
      y: Number(r.y.toFixed(2)),
      width: Number(r.width.toFixed(2)),
      height: Number(r.height.toFixed(2))
    })

    const colorProps = new Set([
      'backgroundColor', 'color', 'borderTopColor', 'borderRightColor',
      'borderBottomColor', 'borderLeftColor', 'borderColor', 'outlineColor'
    ])

    const probeResults = {}
    for (const p of probesIn || []) {
      const el = findEl(p.selector, p.text_match)
      if (!el) {
        probeResults[p.name] = { selector: p.selector, text_match: p.text_match || null, required: p.required !== false, found: false }
        continue
      }
      const cs = getComputedStyle(el)
      const styles = {}
      const colors = {}
      for (const prop of p.properties || ['backgroundColor', 'color', 'borderTopColor']) {
        const val = cs[prop] ?? cs.getPropertyValue(prop)
        styles[prop] = val
        if (colorProps.has(prop)) {
          const parsed = parseColor(val)
          if (typeof parsed.r === 'number') colors[prop] = parsed
        }
      }
      probeResults[p.name] = {
        selector: p.selector,
        text_match: p.text_match || null,
        required: p.required !== false,
        found: true,
        visible: isVisible(el),
        rect: toRect(el.getBoundingClientRect()),
        text: (el.textContent || '').trim().slice(0, 80),
        styles,
        colors
      }
    }

    const assertionResults = []
    if (assertionsIn) {
      for (const sel of assertionsIn.absent_selectors || []) {
        const visibleCount = [...document.querySelectorAll(sel)].filter(isVisible).length
        assertionResults.push({ kind: 'absent_selector', selector: sel, passed: visibleCount === 0, visible_count: visibleCount })
      }
      for (const sel of assertionsIn.present_selectors || []) {
        const visibleCount = [...document.querySelectorAll(sel)].filter(isVisible).length
        assertionResults.push({ kind: 'present_selector', selector: sel, passed: visibleCount > 0, visible_count: visibleCount })
      }
      for (const name of assertionsIn.no_strikethrough_probes || []) {
        const pr = probeResults[name]
        const dec = pr?.styles?.textDecorationLine || ''
        assertionResults.push({
          kind: 'no_strikethrough',
          probe: name,
          passed: Boolean(pr?.found) && !dec.includes('line-through'),
          textDecorationLine: dec
        })
      }
      if (assertionsIn.no_separator_overlap) {
        const spec = assertionsIn.no_separator_overlap
        const target = findEl(spec.target_selector, spec.target_text_match)
        if (!target) {
          assertionResults.push({ kind: 'no_separator_overlap', passed: false, reason: 'target_not_found' })
        } else {
          const tr = target.getBoundingClientRect()
          const seps = [...document.querySelectorAll(spec.separator_selector)].filter(isVisible)
          const overlaps = seps.filter(s => {
            const sr = s.getBoundingClientRect()
            return sr.right > tr.left && sr.left < tr.right && sr.bottom > tr.top && sr.top < tr.bottom
          }).map(s => toRect(s.getBoundingClientRect()))
          assertionResults.push({
            kind: 'no_separator_overlap',
            target_rect: toRect(tr),
            separator_count: seps.length,
            overlaps,
            passed: overlaps.length === 0
          })
        }
      }
    }

    return {
      title: document.title,
      url: window.location.href,
      shell_attr: document.documentElement.getAttribute('data-shell'),
      mode_attr: document.documentElement.getAttribute('data-hermes-mode'),
      theme_attr: document.documentElement.getAttribute('data-hermes-theme'),
      color_scheme: document.documentElement.style.colorScheme || getComputedStyle(document.documentElement).colorScheme,
      root_child_count: document.getElementById('root')?.children.length ?? 0,
      probes: probeResults,
      assertions: assertionResults
    }
  }, { probesIn: probes, assertionsIn: assertions })
}

async function resolveClip(page, clipSpec, viewport) {
  if (!clipSpec) return undefined
  if (clipSpec.selector) {
    const pad = Number(clipSpec.padding || 0)
    const rect = await page.evaluate(sel => {
      const el = document.querySelector(sel)
      if (!el) return null
      const r = el.getBoundingClientRect()
      return r.width > 0 && r.height > 0 ? { x: r.x, y: r.y, width: r.width, height: r.height } : null
    }, clipSpec.selector)
    if (rect) {
      const x = Math.max(0, Math.floor(rect.x - pad))
      const y = Math.max(0, Math.floor(rect.y - pad))
      const width = Math.min(viewport.width - x, Math.ceil(rect.width + pad * 2))
      const height = Math.min(viewport.height - y, Math.ceil(rect.height + pad * 2))
      if (width > 0 && height > 0) return { x, y, width, height }
    }
  }
  return clipSpec.fallback || undefined
}

async function captureState(browser, state, ctx) {
  const viewport = parseViewport(state.viewport)
  const theme = state.theme === 'light' ? 'light' : 'dark'
  const consoleErrors = []
  const pageErrors = []
  const requestFailed = []
  const stepErrors = []

  const scenarioResp = ctx.hasGateway
    ? await notifyScenario(ctx.origin, ctx.basePath, state, ctx.token, ctx.skin)
    : { attempted: false }
  const scenarioData = scenarioResp.ok && scenarioResp.data ? scenarioResp.data : null
  const activeProfile = scenarioData?.active_profile || ctx.profile
  const activeSessionId = scenarioData?.active_session_id || null

  const ticketResp = ctx.hasGateway && ctx.token
    ? await mintWindowTicket(ctx.origin, ctx.basePath, ctx.token)
    : { ok: false, reason: ctx.token ? 'no_gateway' : 'no_token' }
  const useLaunchExchange = ticketResp.ok
  const authMode = !ctx.token
    ? 'none'
    : (useLaunchExchange ? 'window-session' : 'session-storage-fallback')

  const context = await browser.newContext({
    viewport,
    deviceScaleFactor: 1,
    colorScheme: theme,
    reducedMotion: 'reduce',
    locale: 'en-US',
    timezoneId: 'UTC',
    serviceWorkers: 'block',
    permissions: ['clipboard-read', 'clipboard-write']
  })

  try {
    const page = await context.newPage()
    page.on('console', msg => {
      if (msg.type() === 'error') consoleErrors.push(msg.text())
    })
    page.on('pageerror', err => pageErrors.push(String(err)))
    page.on('requestfailed', req => {
      requestFailed.push({ url: req.url(), method: req.method(), failure: req.failure()?.errorText || 'unknown' })
    })

    await installDeterministicInit(page, {
      theme,
      skin: ctx.skin,
      // When using the official /webapp/launch -> POST /webapp/window-session handoff,
      // leave sessionStorage unseeded so the launch page itself performs the exchange.
      token: useLaunchExchange ? '' : ctx.token,
      basePath: ctx.basePath,
      profile: activeProfile,
      clockIso: ctx.clockIso,
      injectBootstrap: ctx.injectBootstrap
    })

    const targetQuery = `?shell=redesign${state.fixture_scenario ? `&scenario=${encodeURIComponent(state.fixture_scenario)}` : ''}`
    const targetHash = activeSessionId
      ? `#/${encodeURIComponent(activeSessionId)}?profile=${encodeURIComponent(activeProfile)}`
      : ''
    const targetUrl = `${ctx.origin}${ctx.basePath}/${targetQuery}${targetHash}`

    if (useLaunchExchange) {
      const fragment = new URLSearchParams({ ticket: ticketResp.ticket, query: targetQuery }).toString()
      const launchUrl = `${ctx.origin}${ctx.basePath}/webapp/launch#${fragment}`
      await page.goto(launchUrl, { waitUntil: 'domcontentloaded', timeout: ctx.timeoutMs })
      await page.waitForURL(u => !u.pathname.endsWith('/webapp/launch'), { timeout: ctx.timeoutMs })
      const hasSessionToken = await page.evaluate(bp => {
        const key = `hermes.webapp.session.v1:${JSON.stringify([window.location.origin, bp])}`
        return Boolean(window.sessionStorage.getItem(key))
      }, ctx.basePath)
      if (!hasSessionToken) {
        throw new Error('Webapp launch handoff did not populate sessionStorage token')
      }
      if (targetHash) {
        await page.evaluate(hash => { window.location.hash = hash }, targetHash)
      }
    } else {
      await page.goto(targetUrl, { waitUntil: 'domcontentloaded', timeout: ctx.timeoutMs })
    }
    await waitForStablePaint(page, 0)

    if (state.fixture_scenario) {
      await page.evaluate(async scenario => {
        if (typeof window.__WINGS_FIXTURE__?.loadScenario === 'function') {
          await window.__WINGS_FIXTURE__.loadScenario(scenario)
        }
      }, state.fixture_scenario)
    }

    for (const [idx, step] of (state.interactive_steps || []).entries()) {
      try {
        await runStep(page, step, ctx.timeoutMs)
      } catch (err) {
        stepErrors.push({ index: idx, step, error: err.message })
        break
      }
    }

    const settle = await waitForStablePaint(page, ctx.waitMs)
    const clip = await resolveClip(page, state.clip, viewport)
    const sampled = await sampleProbesAndAssertions(page, state.color_probes, state.assertions)
    const signInScreenDetected = await page.evaluate(() => {
      const text = document.body?.innerText || ''
      return text.includes('Sign in to Hermes')
    })

    const pngPath = path.join(ctx.outDir, `${state.id}.png`)
    const metaPath = path.join(ctx.outDir, `${state.id}.meta.json`)
    await page.screenshot({ path: pngPath, clip, animations: 'disabled', caret: 'hide', timeout: ctx.timeoutMs })

    const stat = fs.statSync(pngPath)
    const assertionsFailed = sampled.assertions.filter(a => !a.passed).length
    const ok = stepErrors.length === 0 && assertionsFailed === 0

    const meta = {
      id: state.id,
      surface: state.surface || null,
      theme,
      skin: ctx.skin,
      viewport,
      clip: clip || null,
      fixture_scenario: state.fixture_scenario || null,
      auth_mode: authMode,
      use_gateway_webapp: ctx.useGatewayWebapp,
      sign_in_screen_detected: signInScreenDetected,
      scenario_hook: scenarioResp,
      captured_at_utc: new Date().toISOString(),
      fixed_clock_iso: ctx.clockIso,
      png_path: pngPath,
      png_bytes: stat.size,
      networkidle_timed_out: settle.networkidleTimedOut,
      status: ok ? 'ok' : 'error',
      ...sampled,
      step_errors: stepErrors,
      console_errors: consoleErrors,
      page_errors: pageErrors,
      request_failed: requestFailed,
      counts: {
        step_errors: stepErrors.length,
        assertions_failed: assertionsFailed,
        console_errors: consoleErrors.length,
        page_errors: pageErrors.length,
        request_failed: requestFailed.length
      }
    }
    fs.writeFileSync(metaPath, JSON.stringify(meta, null, 2) + '\n')
    return meta
  } finally {
    await context.close()
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2))
  if (opts.help) {
    printHelp()
    return
  }
  if (!VALID_SKINS.has(opts.skin)) {
    const err = new Error(`Invalid --skin value: "${opts.skin}". Expected one of: ${[...VALID_SKINS].join(', ')}`)
    err.exitCode = 2
    throw err
  }
  if (!opts.out) throw new Error('--out <dir> is required')
  if (!opts.webapp && !opts.gatewayUrl) throw new Error('Specify --webapp <dir> and/or --gateway-url <url>')
  if (opts.serveWebapp && !opts.gatewayUrl) throw new Error('--use-gateway-webapp requires --gateway-url <url>')
  if (opts.webapp && !fs.existsSync(path.join(opts.webapp, 'index.html')) && !opts.serveWebapp) {
    throw new Error(`--webapp directory does not contain index.html: ${opts.webapp}`)
  }

  fs.mkdirSync(opts.out, { recursive: true })
  const basePath = normalizeBasePath(opts.basePath)
  const browserExe = detectBrowserExe(opts.browserExe)
  const { pw, resolved: playwrightModule } = await loadPlaywright(opts.playwright)

  let states = []
  let clockIso = DEFAULT_CLOCK_ISO
  if (opts.smoke) {
    states = [{
      id: 'smoke',
      surface: 'wings-shell',
      theme: 'dark',
      viewport: '1440x900',
      description: 'Headless Chromium smoke load of dist-webapp/index.html without mock_gateway.',
      interactive_steps: [],
      color_probes: [
        { name: 'html', selector: 'html', properties: ['backgroundColor', 'color', 'colorScheme'] },
        { name: 'body', selector: 'body', properties: ['backgroundColor', 'color'] },
        { name: 'root', selector: '#root', properties: ['backgroundColor', 'color'] }
      ]
    }]
  } else {
    const raw = JSON.parse(fs.readFileSync(opts.states, 'utf8'))
    clockIso = raw.fixed_clock_iso || DEFAULT_CLOCK_ISO
    states = raw.states || []
    if (opts.only.length > 0) {
      const wanted = new Set(opts.only)
      states = states.filter(s => wanted.has(s.id))
      if (states.length === 0) throw new Error(`No states matched --only=${opts.only.join(',')}`)
    }
  }

  let staticSrv = null
  let browser = null
  const cleanup = async () => {
    if (browser) {
      const b = browser
      browser = null
      await b.close().catch(() => {})
    }
    if (staticSrv) {
      const s = staticSrv
      staticSrv = null
      await s.close().catch(() => {})
    }
  }

  const onSignal = sig => {
    console.error(`[capture_reference] received ${sig}, shutting down cleanly`)
    cleanup().finally(() => process.exit(sig === 'SIGTERM' ? 143 : 130))
  }
  process.once('SIGINT', onSignal)
  process.once('SIGTERM', onSignal)

  try {
    const useStatic = Boolean(opts.webapp) && !opts.serveWebapp
    if (useStatic) {
      staticSrv = await startStaticServer(opts.webapp, opts.gatewayUrl, basePath)
    }
    const origin = useStatic ? staticSrv.origin : new URL(opts.gatewayUrl).origin

    browser = await pw.chromium.launch({
      executablePath: browserExe,
      headless: true,
      args: [
        '--force-color-profile=srgb',
        '--font-render-hinting=none',
        '--disable-lcd-text',
        '--disable-dev-shm-usage',
        '--mute-audio',
        '--hide-scrollbars',
        ...(process.platform === 'linux' ? ['--no-sandbox', '--disable-setuid-sandbox'] : [])
      ]
    })

    const results = []
    for (const state of states) {
      const meta = await captureState(browser, state, {
        origin,
        basePath,
        token: opts.token,
        profile: opts.profile,
        skin: opts.skin,
        clockIso,
        outDir: opts.out,
        timeoutMs: opts.timeoutMs,
        waitMs: opts.waitMs,
        hasGateway: Boolean(opts.gatewayUrl),
        injectBootstrap: useStatic,
        useGatewayWebapp: !useStatic
      })
      results.push({
        id: meta.id,
        status: meta.status,
        png_bytes: meta.png_bytes,
        auth_mode: meta.auth_mode,
        sign_in_screen_detected: meta.sign_in_screen_detected,
        counts: meta.counts,
        shell_attr: meta.shell_attr,
        root_child_count: meta.root_child_count
      })
      const tag = meta.status === 'ok' ? 'OK' : 'ERR'
      console.log(
        `[${tag}] ${meta.id} (${meta.png_bytes} bytes, console_err=${meta.counts.console_errors}, page_err=${meta.counts.page_errors}, step_err=${meta.counts.step_errors}, assert_fail=${meta.counts.assertions_failed})`
      )
      if (meta.status !== 'ok' && !opts.allowStepErrors) {
        process.exitCode = 1
        break
      }
    }

    const manifest = {
      schema_version: 1,
      browser_exe: browserExe,
      playwright_module: playwrightModule,
      webapp: opts.webapp,
      gateway_url: opts.gatewayUrl,
      skin: opts.skin,
      smoke: opts.smoke,
      captured_count: results.length,
      ok_count: results.filter(r => r.status === 'ok').length,
      error_count: results.filter(r => r.status !== 'ok').length,
      results
    }
    fs.writeFileSync(path.join(opts.out, 'capture-manifest.json'), JSON.stringify(manifest, null, 2) + '\n')
    if (manifest.error_count > 0) process.exitCode = 1
  } finally {
    process.removeListener('SIGINT', onSignal)
    process.removeListener('SIGTERM', onSignal)
    await cleanup()
  }
}

main().catch(err => {
  console.error(`[capture_reference] fatal: ${err.message}`)
  process.exit(Number.isInteger(err?.exitCode) ? err.exitCode : 1)
})
