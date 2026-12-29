#!/usr/bin/env node
// Which agent the embedded pages show and which one their requests reach, while the window moves
// between agents: real bundle, the document-start script Rust generates, headless Chromium and
// `mock_gateway.mjs`. The app's messages are sent in the order the app sends them.
//
//   node tools/test_page_agent.mjs --webapp <dist-webapp> --emit-bin <emit_embed_script>
//        [--shots <dir>] [--theme dark|light] [--playwright <path>] [--only <case,case>] [--pause-ms <ms>]
//
// Prints one JSON report; exits 1 when a check failed.
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { confirmInbox } from './inbox_host.mjs'

import {
  createBridgeDispatcher, createWsTicketStore, detectBrowserExe, killProcessByPid, loadPlaywright,
  makeRouteState, resolveEmitBin, startMockGateway, startStaticServer
} from './test_embed_bridge.mjs'

const [HOME, OPS, LAB] = ['primary-agent', 'bot-agent', 'secondary-agent']
const AGENTS = [HOME, OPS, LAB]
const NAMES = { [HOME]: 'Hermes', [OPS]: 'Atlas', [LAB]: 'Scout' }
const PER_AGENT = 6
const PAGES = ['/settings', '/settings?tab=config:model', '/settings?tab=config:memory', '/artifacts', '/capabilities', '/cron', '/connections', '/profiles']

const opts = { theme: 'dark' }
for (let i = 2; i < process.argv.length; i += 2) {
  opts[process.argv[i].replace(/^--/, '').replace(/-(\w)/g, (_, c) => c.toUpperCase())] = process.argv[i + 1]
}
const webapp = path.resolve(opts.webapp || '')
if (!fs.existsSync(path.join(webapp, 'index.html'))) throw new Error('--webapp <dist-webapp> is required')
const emitBin = resolveEmitBin(opts.emitBin)
const { pw } = await loadPlaywright(opts.playwright)

const checks = []
const check = (name, actual, expected) => {
  const ok = JSON.stringify(actual) === JSON.stringify(expected)
  checks.push(ok ? { name, ok } : { name, ok, actual, expected })
}
const runOf = (agent, i) => opts.pauseMs && agent !== HOME && i === 1 ? 'cron_twin' : `cron_${agent}_${i}`
const now = Math.floor(Date.now() / 1000)

/** One gateway with the results of three agents, and any number of windows on it. */
async function withGateway(run) {
  let gateway
  const windows = []
  const browser = await pw.chromium.launch({
    executablePath: detectBrowserExe(opts.browserExe), headless: true,
    args: ['--disable-dev-shm-usage', '--mute-audio', '--no-sandbox']
  })
  try {
    gateway = await startMockGateway(webapp, 15_000, child => { gateway = { pid: child.pid } })
    const post = async (what, body = {}) => {
      const reply = await fetch(`${gateway.url}/__wings__/${what}`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-hermes-session-token': gateway.token },
        body: JSON.stringify(body)
      })
      if (!reply.ok) throw new Error(`${what}: ${reply.status}`)
    }
    await post('inbox', {
      items: AGENTS.flatMap((profile, a) => Array.from({ length: PER_AGENT }, (_, i) => ({
        profile, id: runOf(profile, i), job_name: `Report ${i} of ${profile}`, preview: 'Synthetic.',
        delivered_at: now - 600 * (i + 1) - a, unread: true
      })))
    })
    await run({ post, open: async agent => {
      const win = await openWindow(browser, gateway, agent)
      windows.push(win)
      return win
    } })
  } finally {
    for (const win of windows) await win.server.close().catch(() => {})
    await browser.close().catch(() => {})
    if (gateway) await killProcessByPid(gateway.pid)
  }
}

async function openWindow(browser, gateway, agent, route = '/inbox') {
  const state = makeRouteState()
  const wsTickets = createWsTicketStore()
  const server = await startStaticServer(webapp, gateway, () => {}, wsTickets)
  const script = execFileSync(emitBin, [
    '--origin', server.origin, '--route', route, '--theme', opts.theme, '--skin', 'portal',
    '--profile', agent, '--setup', 'settled', '--webapp-dir', webapp
  ], { encoding: 'utf8', maxBuffer: 4 << 20 })
  const bridge = createBridgeDispatcher({ origin: server.origin, gateway, profile: agent, theme: opts.theme, skin: 'portal', wsTickets })
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: opts.theme, serviceWorkers: 'block' })
  const page = await context.newPage()
  const send = msg => page.evaluate(m => window.__wingsRecv(m), msg).catch(() => {})
  const calls = [], opened = new Set([agent])
  let front = agent
  await context.exposeFunction('__wingsNativePost', async raw => {
    const msg = typeof raw === 'string' ? JSON.parse(raw) : raw
    if (msg.type === 'guest.api') {
      const req = msg.payload.request || {}, target = new URL(String(req.path), 'http://x')
      calls.push({ web: true, method: `${req.method || 'GET'} ${target.pathname}`, named: target.searchParams.get('profile') || req.profile || null })
    }
    const reply = await bridge.dispatch(raw, state)
    if (reply) await send(reply)
  })
  await context.addInitScript(() => {
    window.webkit = { messageHandlers: { wingsBridge: { postMessage: msg => { void window.__wingsNativePost(msg) } } } }
  })
  await context.addInitScript({ content: script })
  // A socket is served for the agent its ticket was made for (`wsTickets.dialed`).
  let socketCount = 0, closed = 0
  const liveSockets = new Set()
  page.on('websocket', ws => {
    const nr = socketCount++
    ws.on('framereceived', () => liveSockets.add(nr))
    ws.on('close', () => { liveSockets.delete(nr); closed++ })
    ws.on('framesent', frame => {
      let msg = null
      try { msg = JSON.parse(String(frame.payload)) } catch { return }
      if (msg?.method) calls.push({ method: msg.method, named: msg.params?.profile || null, socket: nr, ...msg.params })
    })
  })
  page.on('pageerror', err => state.pageErrors.push(String(err)))
  const wait = ms => page.waitForTimeout(ms)
  const visible = shown => send({ type: 'host.visibilityChanged', payload: { visible: shown } })
  const scope = sid => send({
    type: 'host.scopeChanged',
    payload: { connectionId: 'local', profile: front, activeSessionId: sid, activeCwd: null, gatewayDisplayUrl: server.origin, authGeneration: 0 }
  })
  /** As the app does it: `sync_scope`, the first connection of an agent, `chatOpened`, the chat in front. */
  const switchTo = async (owner, sid) => {
    front = owner
    bridge.follow(owner)
    await scope(sid)
    if (!opened.has(owner)) {
      opened.add(owner)
      await send({ type: 'host.authRotated', payload: { connectionId: 'local', authGeneration: opened.size } })
      await send({ type: 'host.connectionsChanged', payload: { connectionId: 'local', reason: 'updated' } })
    }
  }
  const confirm = (owner, sid, ok = true) => confirmInbox(gateway, state, send, calls, owner, sid, ok)
  const chat = async (owner, sid, { ok = true, fromPage = false } = {}) => {
    await switchTo(owner, sid)
    await wait(150)
    if (fromPage) await confirm(owner, sid, ok)
    if (ok) await visible(false)
    await wait(600)
  }
  const show = async (to, settle = 2000) => {
    await visible(true)
    await send({ type: 'host.navigate', payload: { to } })
    await wait(settle)
  }
  const rows = () => page.evaluate(() => [...document.querySelectorAll('.inbox-body li')].map(li => {
    const [name, owner] = li.querySelectorAll('button > span:last-child > span:first-child > span')
    return { name: name.textContent, agent: owner?.textContent || '', unread: Boolean(li.querySelector('[role=status]')) }
  }))
  await page.goto(`${server.origin}/index.html?shell=redesign&peer=1#${route}`, { waitUntil: 'domcontentloaded' })
  await wait(4000)
  return {
    server, state, page, calls, dialed: wsTickets.dialed, wait, visible, chat, show, rows, scope,
    front: () => front, closed: () => closed, connected: () => liveSockets.size > 0, switchTo, confirm,
    opened: () => state.events.filter(e => e.type === 'guest.navigateToChatSession').map(e => [e.payload.profile, e.payload.sessionId]),
    click: async (owner, i) => {
      await page.locator('.inbox-body li button', { hasText: `Report ${i} of ${owner}` }).first().click({ timeout: 3000 }).catch(() => {})
      await wait(100)
    },
    shot: async name => {
      if (!opts.shots) return
      fs.mkdirSync(opts.shots, { recursive: true })
      await page.screenshot({ path: path.join(opts.shots, `${name}-${opts.theme}.png`) })
    }
  }
}

/** What is wrong with the list: rows under another agent's name, missing rows, wrong read marks. */
function faults(list, read) {
  const out = []
  for (const agent of AGENTS) {
    const own = list.filter(r => r.name.endsWith(` of ${agent}`))
    const names = [...new Set(own.map(r => r.agent))]
    if (names.join() !== NAMES[agent]) out.push(`${NAMES[agent]} listed as ${names.join(' and ') || 'nothing'}`)
    if (own.length !== PER_AGENT) out.push(`${own.length} rows of ${NAMES[agent]}`)
    const seen = own.filter(r => !r.unread).map(r => r.name).sort()
    const want = read.filter(([a]) => a === agent).map(([a, i]) => `Report ${i} of ${a}`).sort()
    if (seen.join() !== want.join()) out.push(`read of ${NAMES[agent]}: ${seen.join(', ') || 'none'}`)
  }
  return out
}

const cases = {
  async 'Settings search edit menu is above the results'({ open }) {
    const win = await open(HOME)
    await win.show('/settings')
    const { page } = win
    await page.getByText(/^Search settings/).first().click({ timeout: 5000 })
    const input = page.getByPlaceholder('Search all settings…')
    await input.fill('model', { timeout: 5000 })
    await page.locator('[cmdk-item]').first().waitFor({ timeout: 5000 })
    for (const [width, height, edge] of [[1280, 800, false], [520, 420, true]]) {
      await page.setViewportSize({ width, height })
      await win.wait(350)
      await input.selectText({ timeout: 3000 })
      const rect = await input.boundingBox()
      await page.mouse.click(rect.x + (edge ? rect.width - 3 : 20), rect.y + rect.height / 2, { button: 'right' })
      await win.wait(400)
      const hit = await page.getByRole('menuitem').evaluateAll(items => items.filter(item => {
        const r = item.getBoundingClientRect()
        return r.x >= 0 && r.right <= innerWidth && r.y >= 0 && r.bottom <= innerHeight &&
          item.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2))
      }).map(item => item.innerText.split('\n')[0]))
      check(`reachable edit commands at ${width}`, hit, ['Cut', 'Copy', 'Paste', 'Select all'])
      await win.shot(`edit-${width}`)
      await page.keyboard.press('Escape')
    }
  },

  async 'the default badge is not the foreground agent'({ open }) {
    const win = await open(OPS)
    const badges = () => win.page.evaluate(() => [...document.querySelectorAll('.agent-directory-card')]
      .filter(card => card.querySelector('.agent-directory-card-meta')?.textContent.startsWith('Default'))
      .map(card => card.querySelector('.agent-directory-card-name')?.textContent))
    await win.show('/profiles')
    check('no saved route uses the default in the roster', await badges(), [NAMES[HOME]])
    await win.chat(LAB, 'another-chat')
    await win.show('/profiles')
    check('another foreground chat changes nothing', await badges(), [NAMES[HOME]])
    await win.page.evaluate(profile => window.__wingsRecv({ type: 'host.defaultProfileChanged',
      payload: { route: { connectionId: 'local', profile }, change: 'chosen' } }), OPS)
    await win.wait(300)
    check('a saved choice from another window wins', await badges(), [NAMES[OPS]])
  },

  async 'a refused read is reported and never retried'({ open, post }) {
    const win = await open(HOME)
    await post('inbox', { faults: { [OPS]: 'reject-read' } })
    await win.click(OPS, 0)
    await win.chat(OPS, runOf(OPS, 0), { fromPage: true })
    await win.show('/inbox', 100)
    check('the error stays visible', await win.page.getByText(/Could not mark the result as read/i).first().isVisible(), true)
    await win.wait(2000)
    check('the result stays unread', faults(await win.rows(), []), [])
    check('no replay on another socket', win.calls.filter(c => c.method === 'inbox.read').map(c => [c.named || win.dialed[c.socket], c.session_id]), [[OPS, runOf(OPS, 0)]])
  },

  async 'the Inbox loses its socket while opening a result'({ open, post }) {
    const win = await open(LAB)
    const read = []
    for (const [i, step] of ['before click', 'after click', 'after scope', 'while hidden', 'after reply'].entries()) {
      const owner = [LAB, OPS, HOME, OPS, LAB][i]
      const sid = runOf(owner, i)
      const from = win.calls.length
      const writes = () => win.calls.slice(from).filter(c => c.method === 'inbox.read')
        .map(c => [c.named || win.dialed[c.socket], c.session_id, c.read])
      const drop = async at => {
        if (at !== step) return
        // Switching agents can already have retired the old page socket. Drop a live one.
        for (let n = 0; n < 150 && !win.connected(); n++) await win.wait(40)
        const closed = win.closed()
        await post('drop')
        for (let n = 0; n < 50 && closed === win.closed(); n++) await win.wait(40)
        check(`${step}: the gateway closed the page socket`, win.closed() > closed, true)
      }
      await drop('before click')
      const prior = win.opened().length
      await win.click(owner, i)
      check(`${step}: the right chat opens`, win.opened().slice(prior), [[owner, sid]])
      await drop('after click')
      await win.switchTo(owner, sid)
      await drop('after scope')
      await win.visible(false)
      await drop('while hidden')
      check(`${step}: no write before success`, writes(), [])
      await win.confirm(owner, sid)
      for (let n = 0; n < 80 && !writes().length; n++) await win.wait(100)
      check(`${step}: the host sends the read while hidden`, writes(), [[owner, sid, true]])
      await win.wait(300)
      await drop('after reply')
      await win.show('/inbox')
      read.push([owner, i])
      check(`${step}: exactly one write`, writes(), [[owner, sid, true]])
      check(`${step}: results after reconnect`, faults(await win.rows(), read), [])
    }
    check('no page error', win.state.pageErrors, [])
  },

  async 'results of several agents one after the other'({ open }) {
    const win = await open(HOME), read = []
    check('the list at the start', faults(await win.rows(), read), [])
    for (const [owner, i] of [[OPS, 0], [LAB, 0], [HOME, 0], [OPS, 1], [HOME, 1], [HOME, 2], [LAB, 1]]) {
      const before = win.opened().length
      await win.click(owner, i)
      check(`result ${i} of ${NAMES[owner]} opens its own chat`, win.opened().slice(before), [[owner, runOf(owner, i)]])
      await win.chat(owner, runOf(owner, i), { fromPage: true })
      read.push([owner, i])
      await win.show('/inbox')
      check(`the list after result ${i} of ${NAMES[owner]}`, faults(await win.rows(), read), [])
    }
    check('no read leaves over a page socket', win.calls.filter(c => c.method === 'inbox.read' && !c.native), [])
    await win.shot('one-after-the-other')
    check('no page error', win.state.pageErrors, [])
  },

  async 'the first result belongs to the agent of the window'({ open }) {
    const win = await open(HOME)
    for (const i of [0, 1]) {
      await win.click(HOME, i)
      await win.chat(HOME, runOf(HOME, i), { fromPage: true })
      await win.show('/inbox')
    }
    check('both are read', faults(await win.rows(), [[HOME, 0], [HOME, 1]]), [])
  },

  async 'chats opened from the chat list'({ open }) {
    const win = await open(HOME)
    for (const owner of [OPS, HOME, LAB, OPS]) {
      await win.chat(owner, `chat-of-${owner}`)
      await win.show('/inbox')
      check(`the list beside a chat of ${NAMES[owner]}`, faults(await win.rows(), []), [])
    }
  },

  async 'a window that starts under another agent'({ open }) {
    const win = await open(OPS)
    check('the list at the start', faults(await win.rows(), []), [])
    await win.click(HOME, 0)
    await win.chat(HOME, runOf(HOME, 0), { fromPage: true })
    await win.show('/inbox')
    check('the list after a result of another agent', faults(await win.rows(), [[HOME, 0]]), [])
  },

  async 'two windows'({ open }) {
    const a = await open(HOME), b = await open(LAB)
    await a.click(OPS, 0)
    await a.chat(OPS, runOf(OPS, 0), { fromPage: true })
    await b.click(HOME, 1)
    await b.chat(HOME, runOf(HOME, 1), { fromPage: true })
    await a.show('/inbox')
    await b.show('/inbox')
    const read = [[OPS, 0], [HOME, 1]]
    check('first window', faults(await a.rows(), read), [])
    check('second window', faults(await b.rows(), read), [])
  },

  async 'the connection drops after a switch'({ open, post }) {
    const win = await open(HOME)
    await win.click(OPS, 0)
    await win.chat(OPS, runOf(OPS, 0), { fromPage: true })
    await win.show('/inbox')
    await post('drop')
    await win.wait(4000)
    check('the list after the reconnect', faults(await win.rows(), [[OPS, 0]]), [])
    await win.chat(HOME, 'chat-of-home')
    await post('drop')
    await win.wait(3000)
    await win.show('/inbox')
    check('dropped while hidden, after a switch back', faults(await win.rows(), [[OPS, 0]]), [])
  },

  async 'a switch while answers are on their way'({ open, post }) {
    const win = await open(HOME)
    await post('inbox', { delays: { [HOME]: 1200, [OPS]: 700, [LAB]: 300 } })
    for (const owner of [OPS, LAB, HOME]) {
      await win.page.getByRole('button', { name: /^Refresh/ }).first().click().catch(() => {})
      await win.wait(100)
      await win.chat(owner, `chat-of-${owner}`)
      await win.show('/inbox')
    }
    await win.wait(3000)
    check('late answers are listed under their own agent', faults(await win.rows(), []), [])
  },

  async 'a failed opening'({ open }) {
    const win = await open(HOME)
    await win.click(OPS, 0)
    await win.chat(OPS, runOf(OPS, 0), { fromPage: true, ok: false })
    await win.wait(2000)
    check('nothing is read and nothing moves', faults(await win.rows(), []), [])
  },

  // The pages behind the rail: they show the window's agent, and everything they ask or change for
  // "the" agent reaches that one.
  async 'every page works for the agent of the window'({ open }) {
    const win = await open(HOME)
    for (const owner of [OPS, HOME, LAB, HOME, OPS]) {
      await win.chat(owner, `chat-of-${owner}`)
      await win.show('/inbox')
      const wrong = new Set()
      let seen = 0
      for (const to of PAGES) {
        const from = win.calls.length
        await win.show(to)
        for (const c of win.calls.slice(from)) {
          // One list of all agents, one read per agent, and the machine's own business name others.
          if (/sessions|^client\.|^display\.|^gateway\.|^projects|^provider\.auth|^inbox\.list/.test(c.method) || c.named === 'all') continue
          const reached = c.named || (c.web ? null : win.dialed[c.socket])
          if (reached === null) continue
          seen += 1
          if (reached !== owner) wrong.add(`${to}: ${c.method} -> ${NAMES[reached] || reached}`)
        }
      }
      check(`requests with ${NAMES[owner]} in front`, [...wrong], [])
      check(`and there were some (${NAMES[owner]})`, seen > 10, true)
      await win.show('/settings?tab=config:safety')
      const shown = await win.page.evaluate(() => [...document.querySelectorAll('[data-slot=scope-chip][aria-pressed=true]')].map(e => e.textContent))
      check(`Settings name ${NAMES[owner]}`, shown, [NAMES[owner]])
      const from = win.calls.length
      await win.page.locator('main input[type=radio]:not(:checked)').first().click({ force: true, timeout: 3000 }).catch(() => {})
      await win.wait(2000)
      check(`and a change is saved for ${NAMES[owner]}`,
        win.calls.slice(from).filter(c => /^(PUT|POST|PATCH|DELETE) |\.set$/.test(c.method)).map(c => [c.method, c.named]), [['PUT /api/config', owner]])
    }
    check('no page error', win.state.pageErrors, [])
  }
}

// Optional real-time check. Each repetition starts a new app page, gateway and three agents.
if (opts.pauseMs !== undefined) {
  const pause = Number(opts.pauseMs)
  if (!Number.isFinite(pause) || pause < 0) throw new Error('--pause-ms must be a nonnegative number')
  cases['five results with pauses'] = async ({ open }) => {
    const win = await open(LAB)
    const read = []
    const expected = []
    const sent = () => win.calls.filter(c => c.method === 'inbox.read')
      .map(c => [c.named || win.dialed[c.socket], c.session_id, c.read])
    for (const [owner, i] of [[LAB, 0], [OPS, 1], [LAB, 1], [HOME, 0], [OPS, 0]]) {
      if (read.length) {
        await win.wait(pause)
        await win.show('/inbox', 0)
      }
      const sid = runOf(owner, i)
      const prior = win.opened().length
      await win.click(owner, i)
      check(`${owner} ${i}: chat`, win.opened().slice(prior), [[owner, sid]])
      check(`${owner} ${i}: no early write`, sent(), expected.slice())
      await win.chat(owner, sid, { fromPage: true })
      expected.push([owner, sid, true])
      for (let n = 0; n < 80 && sent().length < expected.length; n++) await win.wait(100)
      check(`${owner} ${i}: read once while away`, sent(), expected.slice())
      read.push([owner, i])
    }
    await win.show('/inbox')
    check('all writes after returning', sent(), expected)
    check('all five read', faults(await win.rows(), read), [])
    check('no page error', win.state.pageErrors, [])
  }
}

const only = opts.only?.split(',')
for (const [name, run] of Object.entries(cases)) {
  if (only && !only.some(part => name.includes(part))) continue
  const from = checks.length
  await withGateway(run).catch(err => check('the case ran', String(err?.stack || err), ''))
  for (const c of checks.slice(from)) c.name = `${name}: ${c.name}`
}
const failed = checks.filter(c => !c.ok)
console.log(JSON.stringify({ theme: opts.theme, passed: checks.length - failed.length, failed, checks: checks.map(c => `${c.ok ? 'ok  ' : 'FAIL'} ${c.name}`) }, null, 2))
if (failed.length) process.exitCode = 1
