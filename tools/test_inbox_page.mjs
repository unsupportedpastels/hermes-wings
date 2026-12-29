#!/usr/bin/env node
// The Inbox page of the embedded webapp with three agents of one gateway: real bundle, the
// document-start script Rust generates, headless Chromium, `mock_gateway.mjs`.
//
//   node tools/test_inbox_page.mjs --webapp <dist-webapp> --emit-bin <emit_embed_script> [--shots <dir>]
//        [--theme dark|light] [--playwright <path>] [--rest-ms 20000]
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

const AGENTS = ['primary-agent', 'bot-agent', 'secondary-agent']
const PER_AGENT = 24
const TWIN = 'cron_twin_20261228_090000'
const LONG = 'Nightly dependency, licence and security comparison across every synthetic repository of the team'

const opts = { theme: 'dark', restMs: 20_000 }
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i].replace(/^--/, '').replace(/-(\w)/g, (_, c) => c.toUpperCase())
  opts[key] = key === 'restMs' ? Number(process.argv[i + 1]) : process.argv[i + 1]
}
const webapp = path.resolve(opts.webapp || '')
if (!fs.existsSync(path.join(webapp, 'index.html'))) throw new Error('--webapp <dist-webapp> is required')

const checks = []
const check = (name, actual, expected) => {
  const ok = JSON.stringify(actual) === JSON.stringify(expected)
  checks.push(ok ? { name, ok } : { name, ok, actual, expected })
}

const now = Math.floor(Date.now() / 1000)
const seed = AGENTS.flatMap((profile, a) => [
  ...Array.from({ length: PER_AGENT }, (_, i) => ({
    profile,
    id: `cron_${profile}_${i}`,
    job_name: i === 1 ? `${LONG} (${profile})` : `Report ${i} of ${profile}`,
    preview: `Result ${i}: every synthetic check of ${profile} passed.`,
    delivered_at: now - 3600 - i * 600 - a * 60,
    unread: i < 5
  })),
  ...(a ? [{ profile, id: TWIN, job_name: `Twin of ${profile}`, preview: 'Same chat id.', delivered_at: now - 60 - a }] : [])
])
const TOTAL = seed.length
const UNREAD = 5 * AGENTS.length + 2

const emitBin = resolveEmitBin(opts.emitBin)
const { pw } = await loadPlaywright(opts.playwright)
let gateway, server, browser, atRest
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
  await post('inbox', { items: seed })

  const state = makeRouteState()
  const wsTickets = createWsTicketStore()
  server = await startStaticServer(webapp, gateway, () => {}, wsTickets)
  const script = execFileSync(emitBin, [
    '--origin', server.origin, '--route', '/inbox', '--theme', opts.theme, '--skin', 'portal',
    '--profile', AGENTS[0], '--setup', 'settled', '--webapp-dir', webapp
  ], { encoding: 'utf8', maxBuffer: 4 << 20 })
  const bridge = createBridgeDispatcher({
    origin: server.origin, gateway, profile: AGENTS[0], theme: opts.theme, skin: 'portal', wsTickets
  })

  browser = await pw.chromium.launch({
    executablePath: detectBrowserExe(opts.browserExe), headless: true,
    args: ['--disable-dev-shm-usage', '--mute-audio', '--no-sandbox']
  })
  const context = await browser.newContext({
    viewport: { width: 1280, height: 800 }, colorScheme: opts.theme, serviceWorkers: 'block'
  })
  const page = await context.newPage()
  const send = msg => page.evaluate(m => window.__wingsRecv(m), msg).catch(() => {})
  await context.exposeFunction('__wingsNativePost', async raw => {
    const reply = await bridge.dispatch(raw, state)
    if (reply) await send(reply)
  })
  await context.addInitScript(() => {
    window.webkit = { messageHandlers: { wingsBridge: { postMessage: msg => { void window.__wingsNativePost(msg) } } } }
  })
  await context.addInitScript({ content: script })

  const calls = []
  page.on('websocket', ws => ws.on('framesent', frame => {
    let msg = null
    try { msg = JSON.parse(String(frame.payload)) } catch { return }
    if (msg?.method) calls.push({ method: msg.method, ...msg.params })
  }))
  page.on('pageerror', err => state.pageErrors.push(String(err)))

  const wait = ms => page.waitForTimeout(ms)
  const shot = async name => {
    if (!opts.shots) return
    fs.mkdirSync(opts.shots, { recursive: true })
    await page.screenshot({ path: path.join(opts.shots, `${name}-${opts.theme}.png`) })
  }
  const rows = () => page.evaluate(() => [...document.querySelectorAll('.inbox-body li')].map(li => {
    const [name, agent] = li.querySelectorAll('button > span:last-child > span:first-child > span')
    return { name: name.textContent, agent: agent?.textContent || '', unread: Boolean(li.querySelector('[role=status]')) }
  }))
  const perAgent = list => AGENTS.map(p => list.filter(r => r.name.includes(p)).length)
  const unread = list => list.filter(r => r.unread).length
  const inboxCalls = () => calls.filter(c => c.method.startsWith('inbox.'))
  const scope = (profile, activeSessionId) => send({
    type: 'host.scopeChanged',
    payload: { connectionId: 'local', profile, activeSessionId, activeCwd: null, gatewayDisplayUrl: server.origin, authGeneration: 0 }
  })
  const visible = shown => send({ type: 'host.visibilityChanged', payload: { visible: shown } })
  const opened = () => state.events.filter(e => e.type === 'guest.navigateToChatSession').map(e => e.payload)
  const EVERY = [PER_AGENT, PER_AGENT + 1, PER_AGENT + 1]

  await page.goto(`${server.origin}/index.html?shell=redesign&peer=1#/inbox`, { waitUntil: 'domcontentloaded' })
  await wait(5000)
  await shot('all-agents')
  let list = await rows()
  check('every agent is listed', perAgent(list), EVERY)
  check('unread of every agent', unread(list), UNREAD)
  const cut = await page.evaluate(() => [...document.querySelectorAll('.inbox-body li button > span:last-child > span:first-child > span + span')]
    .filter(el => el.scrollWidth > el.clientWidth).map(el => el.textContent))
  check('no agent name is cut by a long job name', cut, [])
  check('each row names its agent', [...new Set(list.map(r => r.agent))].sort(), ['Atlas', 'Hermes', 'Scout'])

  // Another chat, then another agent's chat, becomes the active one of the window.
  await scope(AGENTS[1], 'chat-x')
  await wait(2500)
  list = await rows()
  check('every agent stays listed after an agent switch', perAgent(list), EVERY)
  await page.getByRole('button', { name: /^Refresh/ }).first().click().catch(() => {})
  await wait(1500)
  check('every agent stays listed after Refresh', perAgent(await rows()), EVERY)
  const beforeChats = calls.length
  await scope(AGENTS[1], 'chat-y')
  await wait(1500)
  check('another chat of the same agent reads no Inbox', calls.slice(beforeChats).filter(c => c.method === 'inbox.list').length, 0)

  let from = inboxCalls().length
  await wait(opts.restMs)
  // The agent the server runs for is asked without a name.
  atRest = AGENTS.map(p => inboxCalls().slice(from).filter(c => (c.profile || AGENTS[0]) === p).length)
  // The page reads each agent once a minute: the gateway may not tell of every agent's changes.
  check('at most one read a minute and agent at rest', atRest.every(n => n <= Math.ceil(opts.restMs / 60_000) - (opts.restMs < 60_000)), true)

  // One new result: one read, of that agent alone.
  from = inboxCalls().length
  await post('inbox', { items: [{ profile: AGENTS[2], id: 'cron_late', job_name: `Late of ${AGENTS[2]}`, delivered_at: now }] })
  await wait(4000)
  check('one change reads one agent', inboxCalls().slice(from).map(c => [c.method, c.profile]), [['inbox.list', AGENTS[2]]])
  check('the page raises no alert of its own', state.events.filter(e => e.type === 'guest.notify').length, 0)
  check('the new result is on top', (await rows())[0]?.name, `Late of ${AGENTS[2]}`)

  // Same chat id under two agents: each click names its own.
  for (const agent of [AGENTS[2], AGENTS[1]]) {
    from = inboxCalls().length
    const seen = opened().length
    await page.locator('.inbox-body li button', { hasText: `Twin of ${agent}` }).first().click({ timeout: 3000 }).catch(() => {})
    await wait(700)
    check(`a click opens the result of ${agent}`, opened().slice(seen).map(p => [p.connectionId, p.profile, p.sessionId]), [['local', agent, TWIN]])
    check(`${agent}: not marked as read before the chat opened`, inboxCalls().slice(from).filter(c => c.method === 'inbox.read').length, 0)
    const ok = agent === AGENTS[2]
    // As the app does it: the chat's agent comes to the front and the page is hidden while the chat
    // opens. The user looks at the Inbox again meanwhile and leaves it with Escape.
    await scope(agent, null)
    await visible(false)
    await wait(500)
    await visible(true)
    const left = () => state.events.filter(e => e.type === 'guest.escapeUnhandled').length
    const before = left()
    await page.keyboard.press('Escape')
    await wait(300)
    check(`${agent}: Escape leaves once while the chat opens`, left() - before, 1)
    check(`${agent}: and marks nothing as read`, inboxCalls().slice(from).filter(c => c.method === 'inbox.read').length, 0)
    await visible(false)
    await scope(agent, TWIN)
    await confirmInbox(gateway, state, send, calls, agent, TWIN, ok)
    await wait(2500)
    await visible(true)
    await wait(1500)
    check(`${agent}: ${ok ? 'an opened' : 'a failed'} chat ${ok ? 'is' : 'is not'} marked as read`,
      inboxCalls().slice(from).filter(c => c.method === 'inbox.read').map(c => [c.profile, c.session_id, c.read]), ok ? [[agent, TWIN, true]] : [])
    check(`${agent}: the row says so`, (await rows()).find(r => r.name === `Twin of ${agent}`)?.unread, !ok)
  }
  await shot('after-open')

  // Even when the owner is the active agent, the host waits for success and names it explicitly.
  await scope(AGENTS[0], null)
  await wait(2500)
  for (const [n, ok] of [[2, false], [3, true]]) {
    const name = `Report ${n} of ${AGENTS[0]}`, sessionId = `cron_${AGENTS[0]}_${n}`
    from = inboxCalls().length
    const reads = () => inboxCalls().slice(from).filter(c => c.method === 'inbox.read').map(c => [c.profile || '', c.session_id])
    await page.locator('.inbox-body li button', { hasText: name }).first().click({ timeout: 3000 }).catch(() => {})
    await wait(700)
    check(`own socket: not marked as read before the chat opened (${ok})`, reads(), [])
    await confirmInbox(gateway, state, send, calls, AGENTS[0], sessionId, ok)
    await wait(1500)
    check(`own socket: ${ok ? 'an opened' : 'a failed'} chat ${ok ? 'is' : 'is not'} marked as read`, reads(), ok ? [[AGENTS[0], sessionId]] : [])
    check(`own socket: the row says so (${ok})`, (await rows()).find(r => r.name === name)?.unread, !ok)
  }

  check('no read leaves over a page socket', calls.filter(c => c.method === 'inbox.read' && !c.native), [])

  // One agent fails: its last page stays, the others go on.
  await post('inbox', { faults: { [AGENTS[1]]: 'down' } })
  await page.getByRole('button', { name: /^Refresh/ }).first().click().catch(() => {})
  await wait(2000)
  check('one failing agent empties nothing', perAgent(await rows()), [PER_AGENT, PER_AGENT + 1, PER_AGENT + 2])
  await page.reload({ waitUntil: 'domcontentloaded' })
  await wait(5000)
  check('a fresh page shows the agents that answer', perAgent(await rows()), [PER_AGENT, 0, PER_AGENT + 2])

  // A server without `inbox.list`.
  await post('inbox', { faults: Object.fromEntries(AGENTS.map(p => [p, 'old'])) })
  await page.reload({ waitUntil: 'domcontentloaded' })
  await wait(5000)
  check('an older server shows no rows', (await rows()).length, 0)
  await shot('older-server')
  check('no page error', state.pageErrors, [])
  check('no unknown bridge method', [...state.unhandledBridgeMethods], [])
  await context.close()
} finally {
  await browser?.close().catch(() => {})
  await server?.close().catch(() => {})
  if (gateway) await killProcessByPid(gateway.pid)
}
const failed = checks.filter(c => !c.ok)
console.log(JSON.stringify({ total: TOTAL, theme: opts.theme, atRest: { ms: opts.restMs, reads: atRest }, passed: checks.length - failed.length, failed, checks: checks.map(c => `${c.ok ? 'ok  ' : 'FAIL'} ${c.name}`) }, null, 2))
if (failed.length) process.exitCode = 1
