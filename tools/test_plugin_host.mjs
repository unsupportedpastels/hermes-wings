/**
 * Drives the checked-in plugin host document in Chromium with a scripted native side.
 *
 *   node tools/test_plugin_host.mjs --playwright <path to a playwright package>
 *
 * WINGS_TEST_ENGINE=webkit         runs in WebKit instead of Chromium.
 * WINGS_PLUGIN_SCRIPT=<file.mjs>   default export runs against the plugin under test: ({ page, native, until }).
 * WINGS_CHAT_OVERLAY_JS=<chat_overlay.js>  uses the real overlay module instead of a stand-in.
 * WINGS_PLUGIN_UNDER_TEST=<plugin.js>  also loads that file, read-only, and checks it comes and goes cleanly.
 */
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import { createRequire } from 'node:module'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const assets = path.join(here, '../crates/wings-webview/src/embed/plugin_host_assets')
const at = process.argv.indexOf('--playwright')
const playwright = createRequire(import.meta.url)(at > 0 ? path.resolve(process.argv[at + 1]) : 'playwright')

const ROOT = '/plugins'
const types = { '.css': 'text/css', '.html': 'text/html', '.js': 'text/javascript' }

const SYNTHETIC = `
import { jsx } from 'react/jsx-runtime'
import { useState } from 'react'
import { COMPOSER_AREAS, PALETTE_AREA, KEYBINDS_AREA, ROUTES_AREA, SIDEBAR_NAV_AREA, STATUSBAR_AREAS, TITLEBAR_AREAS,
  CHAT_OVERLAY_AREA, useChatOverlay, host, useValue, Button, Codicon } from '@hermes/plugin-sdk'
globalThis.log = globalThis.log || []
const log = (...a) => globalThis.log.push(a.join(' '))
function Status() { const [n, set] = useState(0); return jsx('button', { title: 'Tip', onClick: () => set(n + 1), children: 'hits ' + n }) }
function Model() { return jsx('span', { children: useValue(host.state.model) }) }
function Overlay() { const c = useChatOverlay(40); return jsx('i', { className: 'ov', children: c.sessionId + ':' + c.width }) }
export default { id: 'synth', name: 'Synthetic', register(ctx) {
  log('register')
  globalThis.live = (globalThis.live || 0) + 1
  ctx.onDispose(() => { globalThis.live -= 1; log('dispose') })
  ctx.register({ id: 'st', area: STATUSBAR_AREAS.left, order: 2, render: Status })
  ctx.register({ id: 'model', area: STATUSBAR_AREAS.right, render: Model })
  ctx.register({ id: 'tool', area: TITLEBAR_AREAS.right, render: () => jsx(Button, { 'aria-label': 'Tool', onClick: () => log('tool'), children: jsx(Codicon, { name: 'gear' }) }) })
  ctx.register({ id: 'nav', area: SIDEBAR_NAV_AREA, data: { path: '/synth', label: 'Synth', codicon: 'project' } })
  ctx.register({ id: 'page', area: ROUTES_AREA, title: 'Synth', data: { path: '/synth' }, render: () => jsx('h2', { children: 'Synth page' }) })
  ctx.register({ id: 'cmd', area: PALETTE_AREA, data: { id: 'cmd', label: 'Do it', keywords: ['now'], detail: () => 'ready', run: () => log('cmd') } })
  ctx.register({ id: 'bad', area: PALETTE_AREA, data: { id: 'bad', label: 'Throws', run: () => { throw new Error('boom') } } })
  ctx.register({ id: 'key', area: KEYBINDS_AREA, data: { id: 'synth.key', label: 'Key', defaults: ['mod+shift+y'], run: () => log('key') } })
  ctx.register({ id: 'pane', area: 'panes', render: () => null })
  ctx.register({ id: 'ov', area: CHAT_OVERLAY_AREA, render: Overlay })
  ctx.register({ id: 'mw2', area: COMPOSER_AREAS.middleware, order: 2, data: { handler: async d => d.text === 'stop' ? null : ({ ...d, text: d.text + ' [2]' }) } })
  ctx.register({ id: 'mw1', area: COMPOSER_AREAS.middleware, order: 1, data: { handler: d => { if (d.text === 'throw') throw new Error('x'); return { ...d, text: d.text + ' [1]', userText: d.text } } } })
  ctx.registerSettingsPage({ id: 'prefs', title: 'Synth prefs', render: () => jsx('p', { children: 'prefs body' }) })
  ctx.storage.set('n', ctx.storage.get('n', 0) + 1)
  ctx.onEvent('message.delta', e => log('event', e.type))
  host.state.busyBySession.subscribe(b => log('busy', JSON.stringify(b)))
  host.request('ping', { a: 1 }).then(r => log('rpc', r.pong), e => log('rpc failed', e.message))
  ctx.rest('/board').then(r => log('rest', r.ok))
} }`
const MISSING = `import { Streamdown } from '@hermes/plugin-sdk'
export default { id: 'missing', register() { Streamdown } }`
const HANGS = `import { COMPOSER_AREAS } from '@hermes/plugin-sdk'
export default { id: 'hangs', register(ctx) { ctx.register({ id: 'm', area: COMPOSER_AREAS.middleware, data: { handler: () => new Promise(() => {}) } }) } }`

/** Files, watches and replies the native side would own. */
class Native {
  files = new Map()
  watches = new Map()
  messages = []
  tickets = new Map()
  storage = {}
  closedSockets = 0
  constructor(page) {
    this.page = page
  }
  last = op => this.messages.filter(m => m.op === op).at(-1)
  send = (type, payload) => this.page.evaluate(m => window.__wingsPluginHostRecv(JSON.stringify(m)), { type, payload })
  reply = (id, value) => this.send('reply', { id, ok: true, value })
  async receive(p) {
    this.messages.push(p)
    if (p.op === 'storage') {
      Object.assign(this.storage, p.changes)
    }
    if (p.op === 'rpc') {
      return this.reply(p.id, { pong: p.method })
    }
    if (p.op === 'api' && !p.request.path.includes('never')) {
      return this.reply(p.id, { ok: p.request.path })
    }
    if (p.op === 'pluginSocket') {
      const { port } = new URL(this.page.url())
      return this.reply(p.id, { ok: true, wsUrl: `ws://127.0.0.1:${port}/socket${p.target.path}` })
    }
    if (p.op !== 'bridge') {
      return
    }
    const [file] = p.args
    const names = [...this.files.keys()]
    const row = (f, isDirectory) => ({ name: path.basename(f), path: f, isDirectory })
    const answers = {
      desktopPluginsRoot: () => ROOT,
      reconcileDesktopPlugins: () => [],
      readDir: () => ({
        entries:
          file === ROOT
            ? [...new Set(names.map(f => path.dirname(f)))].map(f => row(f, true))
            : names.filter(f => path.dirname(f) === file).map(f => row(f, false))
      }),
      readFileText: () => ({ text: this.files.get(file) ?? '', path: file }),
      readPluginSourceTicket: () => {
        const ticket = `t${this.tickets.size}`
        this.tickets.set(ticket, this.files.get(file))
        return { ticket, path: file, byteSize: this.files.get(file)?.length ?? 0 }
      },
      watchDirectory: () => this.watch(file),
      watchPreviewFile: () => this.watch(file),
      stopPreviewFileWatch: () => true,
      'pluginFiles.grants': () => [{ id: `${file}-folder`, name: 'Notes', path: '/notes' }],
      'pluginFiles.op': () => ({ ok: true, text: `${file}:${p.args[1].op}:${p.args[1].folder}:${p.args[1].path}` })
    }
    return this.reply(p.id, answers[p.method]?.() ?? null)
  }
  watch(target) {
    const id = `w${this.watches.size}`
    this.watches.set(id, target)
    return { id, path: target }
  }
  async write(folder, source) {
    const file = `${ROOT}/${folder}/plugin.js`
    const known = this.files.has(file)
    this.files.set(file, source)
    await this.changed(known ? file : ROOT)
  }
  async changed(target) {
    for (const [id, watched] of this.watches) {
      if (watched === target) {
        await this.send('previewFileChanged', { id, path: target, url: '' })
      }
    }
  }
}

async function until(what, check, ms = 8_000) {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const last = await check()
    if (last) {
      return last
    }
    await new Promise(r => setTimeout(r, 25))
  }
  assert.fail(`timed out: ${what}`)
}

const tests = []
const test = (name, run) => tests.push([name, run])
const browser = await playwright[process.env.WINGS_TEST_ENGINE ?? 'chromium'].launch()

/** Runs in the page before the runtime: the boot data, the message handler and a stand-in overlay module. */
function fakeNative(boot) {
  const state = { gateway: 'open', model: 'm-1', profile: 'default' }
  window.__wingsPluginHostBoot = { handlers: ['t'], storage: {}, decisions: {}, theme: {}, state, ...boot }
  window.webkit = { messageHandlers: { t: { postMessage: raw => void window.__nativePost(raw) } } }
  const composer = { left: 0, top: 200, width: 500 }
  const chat = { sessionId: 's1', busy: false, focused: true, landing: false, width: 500, height: 300, composer, scrolledUp: false }
  window.__reserved = []
  const real = window.__wingsChatOverlay
  if (real) {
    // The shipped overlay module was loaded first: feed it one pane.
    const mount = real.mount
    real.mount = root => {
      mount(root)
      real.update({ paused: false, panes: [{ id: 'p1', left: 0, top: 0, ...chat }] })
    }
    return
  }
  const element = document.createElement('div')
  element.dataset.wingsSlot = 'chat.overlay'
  element.dataset.sessionId = 's1'
  const pane = {
    id: 'p1',
    element,
    state: chat,
    reserve: px => {
      window.__reserved.push(px)
      return () => window.__reserved.pop()
    },
    createOwner: () => ({
      actions: { focusComposer() {}, onActivity: () => () => {}, playTextEffect: () => () => {} },
      cancelScatter() {},
      mount: () => () => {}
    })
  }
  window.__wingsChatOverlay = { mount: root => root.append(element), panes: () => [pane], subscribe: () => () => {} }
}

const csp = port =>
  `default-src 'none'; script-src 'self' blob: 'wasm-unsafe-eval'; script-src-attr 'none'; style-src 'self' 'unsafe-inline'; font-src 'self' data:; connect-src 'self' ws://127.0.0.1:${port} data: blob:; img-src 'self' data: blob: https: http:; media-src 'self' data: blob: https: http:; worker-src 'self' blob:; frame-src 'self' blob: data:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`

async function open(files, boot = {}, packages = []) {
  const page = await browser.newPage()
  const native = new Native(page)
  const server = http.createServer((req, res) => {
    const { pathname } = new URL(req.url, 'http://x')
    if (pathname === '/hang') {
      return
    }
    if (pathname === '/__wings_plugin_source') {
      return res.end(native.tickets.get(req.headers['x-wings-plugin-ticket']))
    }
    const name = pathname === '/__wings/plugin-host' ? 'page.html' : path.basename(pathname)
    if (!['page.html', 'runtime.js', 'runtime.css'].includes(name)) {
      return res.writeHead(404).end()
    }
    res.setHeader('content-type', types[path.extname(name)])
    res.setHeader('content-security-policy', csp(server.address().port))
    res.end(fs.readFileSync(path.join(assets, name)))
  })
  // One JSON text frame per connection, naming the path that was dialed.
  server.on('upgrade', (req, socket) => {
    const accept = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
    const frame = Buffer.from(JSON.stringify({ path: req.url }))
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept.digest('base64')}\r\n\r\n`
    )
    socket.write(Buffer.concat([Buffer.from([0x81, frame.length]), frame]))
    socket.on('error', () => {})
    // The page only ever sends its close frame.
    socket.on('data', () => socket.end(Buffer.from([0x88, 0])))
    socket.on('close', () => native.closedSockets++)
  })
  await new Promise(r => server.listen(0, '127.0.0.1', r))
  Object.entries(files).forEach(([folder, source]) => native.files.set(`${ROOT}/${folder}/plugin.js`, source))
  packages.forEach(name => native.files.set(`${ROOT}/${name}/.hermes-package.json`, JSON.stringify({ package: name, source: '/x' })))
  const errors = []
  page.on('pageerror', e => errors.push(String(e)))
  await page.exposeFunction('__nativePost', raw => native.receive(JSON.parse(raw).payload))
  if (process.env.WINGS_CHAT_OVERLAY_JS) {
    await page.addInitScript({ path: process.env.WINGS_CHAT_OVERLAY_JS })
  }
  const { onNative, ...given } = boot
  await page.addInitScript(fakeNative, given)
  await page.goto(`http://127.0.0.1:${server.address().port}/__wings/plugin-host`)
  onNative?.(native)
  await until('ready', () => native.last('ready'))
  return { page, native, errors, close: async () => (await page.close(), server.close()) }
}

const contributions = (native, check) =>
  until('contributions', () => {
    const c = native.last('contributions')
    return c && check(c) && c
  })
const logs = page => page.evaluate(() => globalThis.log ?? [])

test('every native area is reported and runs from native', async () => {
  const { page, native, errors, close } = await open({ synth: SYNTHETIC }, { storage: { 'hermes.plugin.synth.n': '4' } })
  const c = await contributions(native, c => c.status.length === 2 && c.titlebar.length === 1 && c.overlay === 1)
  assert.deepEqual(c.nav.map(n => [n.pluginId, n.label, n.route, n.icon]), [['synth', 'Synth', '/synth', 'project']])
  assert.deepEqual(c.status.map(s => [s.id, s.text, s.side, s.clickable, s.tooltip]), [
    ['st', 'hits 0', 'left', true, 'Tip'],
    ['model', 'm-1', 'right', false, undefined]
  ])
  assert.deepEqual([c.titlebar[0].text, c.titlebar[0].icon, c.titlebar[0].clickable], ['Tool', 'gear', true])
  assert.deepEqual(c.palette.map(p => [p.id, p.label, p.detail, p.keywords]), [
    ['cmd', 'Do it', 'ready', ['now']],
    ['bad', 'Throws', '', []]
  ])
  assert.deepEqual(c.keybinds.map(k => [k.action, k.defaults]), [['synth.key', ['mod+shift+y']]])
  assert.deepEqual(
    [c.routes[0].path, c.settings[0].label, c.middleware, c.unsupported],
    ['/synth', 'Synth prefs', 2, ['panes']]
  )
  for (const [area, id] of [
    ['palette', 'cmd'],
    ['palette', 'bad'],
    ['keybinds', 'key'],
    ['titleBar.right', 'tool'],
    ['statusBar.left', 'st']
  ]) {
    await native.send('invoke', { area, pluginId: 'synth', id })
  }
  await contributions(native, c => c.status[0].text === 'hits 1')
  await native.send('state', { model: 'm-2', busyBySession: { a: true } })
  await contributions(native, c => c.status[1].text === 'm-2')
  await until('events wanted', () => native.last('events')?.types.includes('message.delta'))
  await native.send('event', { type: 'message.delta', payload: {} })
  const seen = await logs(page)
  for (const line of [
    'cmd',
    'key',
    'tool',
    'busy {}',
    'busy {"a":true}',
    'rpc ping',
    'rest /api/plugins/synth/board',
    'event message.delta'
  ]) {
    assert(seen.includes(line), `${line} in ${seen.join(' | ')}`)
  }
  await until('storage mirrored', () => native.storage['hermes.plugin.synth.n'] === '5')
  assert.deepEqual(errors, [])
  await close()
})

test('a route page and a settings page render here and leave', async () => {
  const { page, native, close } = await open({ synth: SYNTHETIC })
  await contributions(native, c => c.routes.length)
  await native.send('page', { route: '/synth?tab=1' })
  await page.getByText('Synth page').waitFor()
  await native.send('page', { settings: 'synth' })
  await page.getByText('prefs body').waitFor()
  await page.keyboard.press('Escape')
  await until('close asked', () => native.last('closePage'))
  await native.send('page', null)
  await page.locator('#wings-plugin-page').waitFor({ state: 'detached' })
  await close()
})

test('chat.overlay renders in the overlay element with its context', async () => {
  const { page, close } = await open({ synth: SYNTHETIC })
  await page.waitForFunction(() => document.querySelector('[data-session-id="s1"] .ov')?.textContent === 's1:500')
  if (!process.env.WINGS_CHAT_OVERLAY_JS) {
    assert.deepEqual(await page.evaluate(() => window.__reserved), [40])
  }
  await close()
})

test('the page is transparent and carries the theme', async () => {
  const { page, native, close } = await open({ synth: SYNTHETIC }, { theme: { resolvedMode: 'dark', skin: 'portal' } })
  const read = () =>
    page.evaluate(() => {
      const color = name => getComputedStyle(document.querySelector('.ov')).getPropertyValue(name).trim()
      const grounds = [document.documentElement, document.body].map(el => getComputedStyle(el).backgroundColor)
      return { grounds, text: color('--ui-text-primary'), dark: document.documentElement.classList.contains('dark') }
    })
  await page.locator('.ov').waitFor()
  const dark = await read()
  assert.deepEqual([dark.grounds, dark.dark], [['rgba(0, 0, 0, 0)', 'rgba(0, 0, 0, 0)'], true])
  assert(dark.text)
  await native.send('theme', { resolvedMode: 'light', skin: 'noir', accentColor: '#8a2be2' })
  const light = await read()
  assert(!light.dark && light.text && light.text !== dark.text, JSON.stringify([dark, light]))
  await close()
})

test('middleware keeps order, userText, cancel, and survives a throwing handler', async () => {
  const { native, close } = await open({ synth: SYNTHETIC })
  await contributions(native, c => c.middleware === 2)
  let seq = 0
  const send = async text => {
    const mine = ++seq
    await native.send('middleware', { seq: mine, draft: { text, attachments: [{ id: 'f1' }] } })
    return until(`middleware ${mine}`, () => native.messages.find(m => m.op === 'middleware' && m.seq === mine))
  }
  assert.deepEqual((await send('hi')).draft, { text: 'hi [1] [2]', userText: 'hi', attachments: ['f1'] })
  assert.equal((await send('throw')).draft.text, 'throw [2]')
  await native.write('synth', SYNTHETIC.replace("d.text === 'stop'", 'true'))
  await until('cancelled after the reload', async () => (await send('x')).cancelled)
  await close()
})

test('hot reload, disable, enable and removal leave exactly one or no instance', async () => {
  const { page, native, close } = await open({ synth: SYNTHETIC })
  await contributions(native, c => c.palette.length === 2)
  const live = () => page.evaluate(() => globalThis.live)
  for (let i = 0; i < 3; i++) {
    await native.write('synth', SYNTHETIC.replace('Do it', `Do it ${i}`))
    await contributions(native, c => c.palette[0]?.label === `Do it ${i}`)
    assert.equal(await live(), 1)
  }
  assert.equal(await page.locator('.ov').count(), 1)
  await native.send('decisions', { synth: false })
  await contributions(
    native,
    c => !c.palette.length && !c.status.length && !c.nav.length && !c.middleware && !c.overlay && !c.settings.length
  )
  assert.equal(await live(), 0)
  await until('events released', () => native.last('events')?.types.length === 0)
  await native.send('decisions', { synth: true })
  await contributions(native, c => c.palette.length === 2)
  assert.equal(await live(), 1)
  native.files.clear()
  await native.changed(ROOT)
  await contributions(native, c => !c.palette.length)
  assert.equal(await live(), 0)
  await close()
})

const door = id => `
export default { id: '${id}', name: '${id}', register(ctx) {
  const out = (globalThis.out ||= {})
  const mine = (out['${id}'] = { refused: 0 })
  ctx.storage.set('who', '${id}')
  mine.other = ctx.storage.get('../a.who', 'none')
  ctx.rest('/board?x=1', { method: 'POST', body: { n: 1 } }).then(r => (mine.rest = r.ok))
  for (const path of ['../b/board', '/../b/board', 'x/../../b']) {
    Promise.resolve().then(() => ctx.rest(path)).catch(() => (mine.refused += 1))
    try { ctx.socket(path, () => {}) } catch { mine.refused += 1 }
  }
  ctx.socket('/events', data => (mine.socket = data.path))
  ctx.files.readText('data', 'notes.txt').then(r => (mine.file = r.text))
  ctx.files.folders().then(r => (mine.folders = r.map(f => f.id)))
} }`

test('rest, socket, files and storage stay inside the plugin that uses them', async () => {
  const { page, native, close } = await open(
    { a: door('a'), b: door('b') },
    { state: { connectionId: 'conn-1', profile: 'work', gateway: 'open' }, storage: { 'hermes.plugin.a.who': '"earlier"' } }
  )
  const read = () => page.evaluate(() => globalThis.out)
  const done = o => ['a', 'b'].every(id => o?.[id]?.socket && o[id].file && o[id].folders && o[id].rest && o[id].refused === 6)
  await page.waitForFunction(`(${done})(globalThis.out)`)
  for (const [id, mine] of Object.entries(await read())) {
    assert.deepEqual(mine, {
      refused: 6,
      other: 'none',
      rest: `/api/plugins/${id}/board?x=1`,
      socket: '/socket/events',
      file: `${id}:readText:data:notes.txt`,
      folders: [`${id}-folder`]
    })
  }
  for (const { request } of native.messages.filter(m => m.op === 'api')) {
    assert.deepEqual([request.connectionId, request.profile], ['conn-1', 'work'])
  }
  const dialed = native.messages.filter(m => m.op === 'pluginSocket').map(m => m.target)
  assert.deepEqual(dialed.map(t => [t.pluginId, t.connectionId, t.path]).sort(), [['a', 'conn-1', '/events'], ['b', 'conn-1', '/events']])
  await until('stored', () => native.storage['hermes.plugin.a.who'] && native.storage['hermes.plugin.b.who'])
  assert.deepEqual([native.storage['hermes.plugin.a.who'], native.storage['hermes.plugin.b.who']], ['"a"', '"b"'])
  await native.send('decisions', { a: false })
  await until('socket closed with its plugin', () => native.closedSockets === 1)
  await close()
})

test('host.connections lists what native has saved and marks the primary one', async () => {
  const source = `import { host } from '@hermes/plugin-sdk'
export default { id: 'c', name: 'c', register() { host.connections().then(rows => (globalThis.rows = rows)) } }`
  const { page, native, close } = await open({ c: source })
  await until('asked', () => native.last('connections'))
  const connections = [{ id: 'local', kind: 'local' }, { id: 'box', kind: 'remote' }]
  await native.reply(native.last('connections').id, { version: 2, primary: 'box', connections })
  await page.waitForFunction(() => globalThis.rows)
  assert.deepEqual((await page.evaluate(() => globalThis.rows)).map(r => [r.id, r.primary]), [['local', false], ['box', true]])
  await close()
})

test('frames slow down out of sight, and a handler that waits for one still answers', async () => {
  const source = `export default { id: 'f', name: 'f', register(ctx) {
    globalThis.frames = 0
    const tick = () => { globalThis.frames += 1; requestAnimationFrame(tick) }
    tick()
    ctx.register({ id: 'm', area: 'composer.middleware', data: { handler: async draft => { await new Promise(requestAnimationFrame); return draft } } })
  } }`
  const { page, native, close } = await open({ f: source })
  const perSecond = async () => {
    const before = await page.evaluate(() => globalThis.frames)
    await page.waitForTimeout(2_000)
    return ((await page.evaluate(() => globalThis.frames)) - before) / 2
  }
  await native.send('shown', true)
  assert((await perSecond()) > 15, 'runs on screen')
  await native.send('shown', false)
  assert((await perSecond()) <= 1.5, 'one a second out of sight')
  await native.send('middleware', { seq: 5, draft: { text: 'unseen' } })
  await until('answer', () => native.messages.find(m => m.op === 'middleware' && m.seq === 5))
  assert.equal(native.last('middleware').draft.text, 'unseen')
  await native.send('shown', true)
  assert((await perSecond()) > 15, 'and picks up again')
  await close()
})

test('host.settings, host.sessions and host.listPersistedSessions reach native', async () => {
  const source = `import { host } from '@hermes/plugin-sdk'
export default { id: 's', name: 's', register() {
  globalThis.host = host
  globalThis.heard = []
  host.settings.subscribe('chatTextScale', v => globalThis.heard.push(v))
} }`
  const { page, native, close } = await open({ s: source }, { state: { gateway: 'open', connectionId: 'conn-1', settings: { chatTextScale: '125' } } })
  assert.equal(await page.evaluate(() => host.settings.get('chatTextScale')), 125)
  assert.equal(await page.evaluate(() => host.settings.get('sessionListDensity')), 'compact')
  await page.evaluate(() => host.settings.set('chatTextScale', 150))
  const set = await until('set', () => native.last('setSetting'))
  assert.deepEqual([set.key, set.value], ['chatTextScale', '150'])
  await native.send('state', { settings: { chatTextScale: '150' } })
  await native.reply(set.id, null)
  assert.deepEqual(await page.evaluate(() => globalThis.heard), [125, 150])
  for (const [key, value] of [['chatTextScale', 3], ['toString', true]]) {
    assert(await page.evaluate(([k, v]) => { try { host.settings.set(k, v); return false } catch { return true } }, [key, value]))
  }
  await page.evaluate(() => { host.sessions.pin('a', true, 1); host.sessions.setColor('a', null); host.sessions.reorder(['b', 'a']) })
  await until('session calls', () => native.messages.filter(m => m.op === 'session').length === 3)
  const apis = () => native.messages.filter(m => m.op === 'api')
  const both = page.evaluate(() => Promise.all([1, 2].map(() => host.listPersistedSessions(null, { profile: 'work', limit: 9999 }))))
  await both
  assert.equal(apis().length, 1, 'one read for two askers')
  assert(apis()[0].request.path.startsWith('/api/profiles/sessions?limit=500&'), apis()[0].request.path)
  await close()
})

const SLOTS = `
import { jsx, jsxs } from 'react/jsx-runtime'
import { COMPOSER_AREAS, CHAT_EMPTY_AREA, SESSION_ROW_AREAS, MODEL_MENU_ROW_AREA, THEMES_AREA, useComposerSession } from '@hermes/plugin-sdk'
globalThis.clicked = []
const Top = () => { const { sessionId, storedSessionId } = useComposerSession()
  return sessionId === 'quiet' ? null : jsx('button', { title: 'More', onClick: () => clicked.push(sessionId), children: 'Banner for ' + storedSessionId }) }
const palette = Object.fromEntries(['accent', 'accentForeground', 'background', 'border', 'card', 'cardForeground', 'destructive', 'destructiveForeground', 'foreground', 'input', 'muted', 'mutedForeground', 'popover', 'popoverForeground', 'primary', 'primaryForeground', 'ring', 'secondary', 'secondaryForeground'].map(k => [k, '#102030']))
export default { id: 'slots', name: 'slots', register(ctx) {
  ctx.register({ id: 'top', area: COMPOSER_AREAS.top, render: Top })
  ctx.register({ id: 'form', area: COMPOSER_AREAS.top, render: () => jsx('input', {}) })
  ctx.register({ id: 'row', area: COMPOSER_AREAS.attachments, data: { label: 'Ticket', run: c => c.insertText('ABC-1') } })
  ctx.register({ id: 'blank', area: CHAT_EMPTY_AREA, data: { render: ({ sessionId }) => sessionId === 'mine' ? jsxs('div', { children: [jsx('h2', { children: 'Say hi' }), jsx('p', { children: 'to the bot' })] }) : null } })
  ctx.register({ id: 'tag', area: SESSION_ROW_AREAS.trailing, data: { render: ({ sessionId }) => sessionId === 'r2' ? jsx('span', { children: 'VIP' }) : null } })
  ctx.register({ id: 'dot', area: SESSION_ROW_AREAS.leading, data: { render: ({ sessionId }) => sessionId === 'r1' ? jsx('i', { style: { background: 'rgb(255, 0, 10)' } }) : null } })
  ctx.register({ id: 'price', area: MODEL_MENU_ROW_AREA, data: { decorate: r => r.model === 'm1' ? { badge: '$3', icon: 'A' } : null } })
  ctx.register({ id: 'night', area: THEMES_AREA, data: { name: 'night', label: 'Night', colors: palette } })
  ctx.register({ id: 'broken', area: THEMES_AREA, data: { name: 'broken', label: 'Broken', colors: {} } })
} }`

test('per chat, per row and per model contributions become plain native data', async () => {
  const { page, native, close } = await open({ slots: SLOTS })
  const now = () => native.last('contributions')
  assert.deepEqual(now().wants, { chats: true, models: true, rows: true })
  assert.deepEqual(now().themes.map(t => t.name), ['night'])
  assert.deepEqual(now().attach, [{ pluginId: 'slots', id: 'row', text: 'Ticket' }])
  await native.send('views', {
    chats: [{ sessionId: 'mine', storedSessionId: 's-mine', empty: true }, { sessionId: 'quiet', storedSessionId: 'q', empty: true }],
    models: [{ label: 'One', model: 'm1', provider: 'p' }, { label: 'Two', model: 'm2', provider: 'p' }],
    rows: ['r1', 'r2']
  })
  await until('marks', () => now().marks.length >= 4 && now().models.length)
  const seen = Object.fromEntries(now().marks.map(m => [`${m.area} ${m.key}`, m]))
  assert.deepEqual(Object.keys(seen).sort(), ['chat.empty mine', 'composer.top mine', 'sessionRow.leading r1', 'sessionRow.trailing r2'])
  const top = seen['composer.top mine']
  assert.deepEqual([top.text, top.tooltip, top.clickable], ['Banner for s-mine', 'More', true])
  assert.deepEqual([seen['chat.empty mine'].text, seen['chat.empty mine'].detail], ['Say hi', 'to the bot'])
  assert.deepEqual([seen['sessionRow.leading r1'].color, seen['sessionRow.trailing r2'].text], [[255, 0, 10], 'VIP'])
  assert.deepEqual(now().models, [{ provider: 'p', model: 'm1', badge: '$3', icon: 'A' }])
  assert(now().unsupported.some(name => name.startsWith('composer.top (')), 'a form field is not plain text')
  await native.send('invoke', { area: 'composer.top', pluginId: top.pluginId, id: top.id })
  assert.deepEqual(await page.evaluate(() => globalThis.clicked), ['mine'])
  await native.send('invoke', { area: 'composer.attachments', pluginId: 'slots', id: 'row' })
  const insert = await until('insert', () => native.last('composer'))
  assert.deepEqual([insert.composerOp, insert.text], ['insertText', 'ABC-1'])
  await native.send('theme', { resolvedMode: 'dark', skin: 'night' })
  assert.equal(await page.evaluate(() => document.documentElement.dataset.hermesTheme), 'night')
  await native.send('decisions', { slots: false })
  await until('gone', () => !now().marks.length && !now().themes.length && !now().wants.rows)
  await close()
})

test('a plugin says how the rail is ordered, and takes it back when it goes', async () => {
  const source = `export default { id: 'tidy', name: 'tidy', register(ctx) {
  ctx.register({ id: 'p', area: 'sidebarNav.prefs', data: { hide: ['artifacts', '', 4], order: ['kb:my board', 'cron'] } })
} }`
  const { native, close } = await open({ tidy: source })
  const told = () => native.last('contributions')?.navPrefs ?? []
  await until('preferences', () => told().length)
  assert.deepEqual(told().map(p => [p.pluginId, p.hide, p.first]), [['tidy', ['artifacts'], ['kb:my_board', 'cron']]])
  await close()
})

test('support.json agrees with what the page does', async () => {
  const said = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, 'plugin-host-runtime/support.json'), 'utf8'))
  const off = Object.keys(said.areas).filter(area => said.areas[area][0] === 'no')
  const source = `import { host } from '@hermes/plugin-sdk'
export default { id: 'all', name: 'all', register(ctx) {
  globalThis.members = Object.keys(host);
  ${JSON.stringify(Object.keys(said.areas))}.forEach((area, i) => ctx.register({ id: 'a' + i, area, data: {} }))
  ctx.register({ id: 'odd', area: 'palette', data: { label: 'Odd', keywords: 5, run() {} } })
  ctx.register({ id: 'fine', area: 'palette', data: { label: 'Fine', run() {} } })
} }`
  const { page, native, close } = await open({ all: source })
  const told = () => native.last('contributions').unsupported
  await until('unsupported areas', () => told().length)
  assert.deepEqual([...told()].sort(), off.sort())
  assert.deepEqual(native.last('contributions').palette.map(p => p.label), ['Fine'], 'a malformed entry is left out alone')
  const members = await page.evaluate(() => globalThis.members)
  assert.deepEqual(members.filter(m => !said.host[m]), [])
  assert.deepEqual(Object.keys(said.host).filter(m => said.host[m][0] !== 'no' && !members.includes(m)), [])
  await close()
})

test('a plugin that draws only where Wings shows nothing is named, and its commands stay', async () => {
  const plugin = (id, body) => `import { createElement } from 'react'
export default { id: '${id}', name: '${id}', register(ctx) {
  ctx.register({ id: 'go', area: 'palette', data: { label: 'Go', run: () => (globalThis.ran = '${id}') } })
  ${body}
} }`
  const top = `ctx.register({ id: 't', area: 'composer.top', render: () => createElement('canvas') })`
  const { page, native, close } = await open({
    canvas: plugin('canvas', top),
    mixed: plugin('mixed', `${top}; ctx.register({ id: 'n', area: 'sidebar.nav', data: { label: 'N', path: '/n' } })`),
    pane: plugin('pane', `ctx.register({ id: 'p', area: 'panes', data: {} })`),
    commands: plugin('commands', '')
  })
  await native.send('views', { chats: [{ sessionId: 's', storedSessionId: 's', empty: false }], models: [], rows: [] })
  await until('named', () => native.last('contributions').undrawn.length === 2)
  assert.deepEqual([...native.last('contributions').undrawn].sort(), ['canvas', 'pane'])
  assert.deepEqual(native.last('contributions').palette.map(p => p.pluginId).sort(), ['canvas', 'commands', 'mixed', 'pane'])
  await native.send('invoke', { area: 'palette', pluginId: 'canvas', id: 'go' })
  assert.equal(await page.evaluate(() => globalThis.ran), 'canvas')
  await close()
})

test('a plugin that is off by default registers nothing, whoever left it off', async () => {
  const plugin = (id, extra = '') => `export default { id: '${id}', name: '${id}', ${extra} register(ctx) {
  ;(globalThis.registered ||= []).push('${id}')
  ctx.register({ id: 'go', area: 'palette', data: { label: '${id}', run() {} } })
} }`
  const sources = { plain: plugin('plain'), shy: plugin('shy', 'defaultEnabled: false,'), pack: plugin('pack'), eager: plugin('eager', 'defaultEnabled: true,') }
  const marked = ['pack', 'eager']
  const first = await open(sources, {}, marked)
  assert.deepEqual(await first.page.evaluate(() => globalThis.registered), ['plain'], 'neither its own default nor the installer mark')
  const states = Object.fromEntries(first.native.last('inventory').records.map(r => [r.id, r.status]))
  assert.deepEqual(states, { plain: 'loaded', shy: 'disabled', pack: 'disabled', eager: 'disabled' })
  await first.close()
  // The user's choice wins both ways.
  const chosen = await open(sources, { decisions: { plain: false, shy: true, pack: true } }, marked)
  assert.deepEqual((await chosen.page.evaluate(() => globalThis.registered)).sort(), ['pack', 'shy'])
  await chosen.close()
})

const OVERLAY = (id, more = '') => `import { COMPOSER_AREAS, CHAT_OVERLAY_AREA, KEYBINDS_AREA, useChatOverlay } from '@hermes/plugin-sdk'
import { createElement } from 'react'
const Draw = () => { const chat = useChatOverlay(); ${more}
  return createElement('button', { className: '${id}', style: { pointerEvents: 'auto' } }, '${id} ' + chat.sessionId) }
export default { id: '${id}', name: 'Same name', register(ctx) {
  ctx.register({ id: 'draw', area: CHAT_OVERLAY_AREA, render: () => createElement(Draw) })
  ctx.register({ id: 'key', area: KEYBINDS_AREA, data: { id: '${id}.key', label: 'Key', defaults: ['mod+shift+y'], run() {} } })
  ctx.register({ id: 'mw', area: COMPOSER_AREAS.middleware, data: { handler: d => ({ ...d, text: d.text + ' ${id}' }) } })
  ctx.setInterval(() => (globalThis.ticks_${id} = (globalThis.ticks_${id} ?? 0) + 1), 20)
} }`

test('two overlay plugins draw side by side, and one that fails takes nothing else down', async () => {
  const { page, native, close } = await open({ one: OVERLAY('one'), two: OVERLAY('two'), bad: OVERLAY('bad', `throw new Error('no drawing today')`) })
  await page.waitForSelector('button.one')
  await page.waitForSelector('button.two')
  assert.equal(native.last('contributions').overlay, 3)
  await native.send('middleware', { seq: 5, draft: { text: 'hi' } })
  const passed = await until('answer', () => native.messages.find(m => m.op === 'middleware' && m.seq === 5))
  assert.deepEqual(passed.draft.text.split(' ').sort(), ['bad', 'hi', 'one', 'two'])
  await close()
})

test('a control that moves a little every frame does not wake native every frame', async () => {
  if (!process.env.WINGS_CHAT_OVERLAY_JS) {
    return
  }
  const source = `import { CHAT_OVERLAY_AREA, useChatOverlay } from '@hermes/plugin-sdk'
import { createElement } from 'react'
const Draw = () => { useChatOverlay(); return createElement('button', { className: 'mover', style: { position: 'absolute', left: 0, top: 0, width: 60, height: 60, pointerEvents: 'auto', backdropFilter: 'blur(4px)' } }) }
export default { id: 'm', name: 'm', register(ctx) { ctx.register({ id: 'd', area: CHAT_OVERLAY_AREA, render: () => createElement(Draw) }) } }`
  const { page, close } = await open({ m: source })
  const button = await page.waitForSelector('button.mover')
  assert.equal(await button.evaluate(b => getComputedStyle(b).backdropFilter), 'none')
  await page.waitForTimeout(200)
  const told = await page.evaluate(async () => {
    const told = []
    window.__wingsChatOverlayPost = raw => { const m = JSON.parse(raw); if (m.type === 'regions') told.push([performance.now(), m.regions[0][0]]) }
    const b = document.querySelector('button.mover')
    const end = performance.now() + 1000
    let x = 0
    while (performance.now() < end) {
      await new Promise(r => setTimeout(r, 16))
      b.style.left = `${(x += 0.3)}px`
    }
    await new Promise(r => setTimeout(r, 250))
    const slow = told.length
    b.style.left = '200px'
    const jumped = performance.now()
    await new Promise(r => setTimeout(r, 60))
    return { slow, x, last: told[slow - 1][1], jump: told[slow]?.[0] - jumped, to: told[slow]?.[1] }
  })
  assert(told.slow > 3 && told.slow <= 13, `${told.slow} messages in a second`)
  assert(Math.abs(told.last - told.x) < 0.5, 'the final place always arrives')
  assert(told.to === 200 && told.jump < 60, 'a jump is told at once')
  await close()
})

test('switching a plugin off removes all of it and leaves the others', async () => {
  const { page, native, close } = await open({ one: OVERLAY('one'), two: OVERLAY('two') })
  await page.waitForSelector('button.two')
  await native.send('decisions', { one: false })
  await until('one is gone', () => native.last('contributions').middleware === 1)
  await page.waitForSelector('button.one', { state: 'detached' })
  const left = native.last('contributions')
  assert.deepEqual([left.overlay, left.keybinds.map(k => k.pluginId)], [1, ['two']])
  const ticks = await page.evaluate(() => globalThis.ticks_one)
  await page.waitForTimeout(120)
  assert.equal(await page.evaluate(() => globalThis.ticks_one), ticks, 'its timers stopped')
  await native.send('middleware', { seq: 6, draft: { text: 'hi' } })
  const passed = await until('answer', () => native.messages.find(m => m.op === 'middleware' && m.seq === 6))
  assert.equal(passed.draft.text, 'hi two')
  await native.send('decisions', { one: true })
  await page.waitForSelector('button.one')
  await close()
})

const PAGE = (id, more = '', render = '') => `import * as sdk from '@hermes/plugin-sdk'
import { createElement } from 'react'
const Page = () => { ${render}; return createElement('p', { className: 'own-page' }, 'Hello') }
export default { id: '${id}', name: '${id}', register(ctx) {
  ctx.registerSettingsPage({ id: 'page', title: 'Page', render: () => createElement(Page) })
  ${more}
} }`
const quiet = native => native.messages.filter(m => m.op === 'quiet')

test('only a plugin with nothing but a settings page lets its document go', async () => {
  const { native, close } = await open({ p: PAGE('p', `ctx.storage.get('x', 1)`) }, { quietAfterMs: 300 })
  await until('quiet', () => quiet(native).length)
  assert.deepEqual([quiet(native)[0].fresh, quiet(native)[0].why], [true, []])
  await close()
  const later = `() => ctx.register({ id: 'mw', area: 'composer.middleware', data: { handler: d => ({ ...d, text: d.text + '!' }) } })`
  const busy = {
    timer: `ctx.setTimeout(${later}, 1200)`,
    bareTimer: `Promise.resolve().then(globalThis.setTimeout.bind(globalThis, ${later}, 1200))`,
    interval: `setInterval(() => {}, 5000)`,
    setting: `sdk.host.settings.subscribe('chatTextScale', v => v === 90 && (${later})())`,
    listener: `window.addEventListener('x', ${later})`,
    handler: `window.onmessage = ${later}`,
    request: `ctx.rest('/never')`,
    fetch: `fetch('/hang').then(${later}, () => {})`,
    broken: `throw new Error('not today')`,
    socket: `new WebSocket('ws://127.0.0.1:9/')`,
    event: `ctx.onEvent('message.complete', () => {})`,
    request2: `ctx.onRequest('x', () => 1)`,
    observer: `new MutationObserver(() => {}).observe(document, { childList: true })`,
    script: `document.body.append(document.createElement('script'))`,
    unfinished: `return new Promise(() => {})`,
    palette: `ctx.register({ id: 'go', area: 'palette', data: { label: 'Go', run() {} } })`,
    hidden: `ctx.register({ id: 'go', area: 'keybinds', when: () => false, data: { id: 'x', label: 'Go', run() {} } })`
  }
  const wrong = []
  for (const [name, code] of Object.entries(busy)) {
    const it = await open({ p: PAGE('p', code) }, { quietAfterMs: 300 })
    await it.page.waitForTimeout(700)
    if (!quiet(it.native).length || quiet(it.native).some(m => !m.why.length)) {
      wrong.push([name, quiet(it.native)])
    }
    if (/imer$/.test(name)) {
      await until(`${name} registers`, () => it.native.last('contributions').middleware === 1)
      await it.page.waitForTimeout(500)
      assert(quiet(it.native).every(m => m.why.length), `${name} still stays`)
    }
    await it.close()
  }
  assert.deepEqual(wrong, [])
})

test('a settings page stops asking once it is closed, and its document may go again', async () => {
  const render = `sdk.useQuery({ queryKey: ['p'], queryFn: async () => (globalThis.asked = (globalThis.asked ?? 0) + 1), refetchInterval: 100 })`
  const { page, native, close } = await open({ p: PAGE('p', '', render) }, { quietAfterMs: 300 })
  await until('quiet', () => quiet(native).length === 1)
  await native.send('page', { settings: 'p' })
  // Playwright's own selector code would count as a stranger in the page.
  await until('drawn', () => page.evaluate(() => Boolean(document.querySelector('.own-page')) && globalThis.asked > 3))
  assert.equal(quiet(native).length, 1, 'not while it is open')
  await native.send('page', null)
  await until('quiet again', () => quiet(native).length === 2)
  assert.deepEqual([quiet(native)[1].fresh, quiet(native)[1].why], [false, []])
  const asked = await page.evaluate(() => globalThis.asked)
  await page.waitForTimeout(400)
  assert.equal(await page.evaluate(() => globalThis.asked), asked)
  await close()
})

test('before it is replaced the page saves, and waits for text being typed', async () => {
  const { page, native, close } = await open({ p: PAGE('p', `ctx.storage.set('late', 1)`) })
  await page.evaluate(() => {
    const field = document.createElement('input')
    document.body.append(field)
    field.value = 'half a sent'
    field.focus()
  })
  await native.send('leave')
  await page.waitForTimeout(300)
  assert(!native.last('left'))
  await page.evaluate(() => (localStorage.setItem('typed', '1'), document.activeElement.blur()))
  await until('left', () => native.last('left'))
  const order = native.messages.map(m => (m.op === 'storage' && m.changes.typed ? 'saved' : m.op)).filter(op => op === 'saved' || op === 'left')
  assert.deepEqual(order, ['saved', 'left'])
  await close()
})

test('a plugin that runs is never reported as off, however it starts', async () => {
  const plugin = (id, off = '') => `export default { id: '${id}', name: '${id}', ${off} register(ctx) {
  ctx.register({ id: 'mw', area: 'composer.middleware', data: { handler: d => d } }) } }`
  const { native, close } = await open({ on: plugin('on'), off: plugin('off', 'defaultEnabled: false,') })
  const states = id => native.messages.filter(m => m.op === 'inventory').flatMap(m => m.records.filter(r => r.id === id).map(r => r.status))
  await native.write('on', plugin('on', 'again: 1,'))
  await native.send('decisions', { off: true })
  await until('switched on', () => states('off').includes('loaded'))
  assert.deepEqual([...new Set(states('on'))], ['loaded'])
  // Its handler is known by the time it is.
  const at = native.messages.findIndex(m => m.op === 'inventory' && m.records.some(r => r.id === 'off' && r.status === 'loaded'))
  const known = native.messages.slice(0, at).filter(m => m.op === 'contributions').at(-1)
  assert.deepEqual(known.middlewareBy.sort(), ['off', 'on'])
  await close()
})

test('a choice made while plugins load counts for those still to come', async () => {
  const slow = `await new Promise(r => setTimeout(r, 600)); export default { id: 'a-slow', register() {} }`
  const late = `export default { id: 'b-late', register() { globalThis.lateRan = true } }`
  const opening = open({ 'a-slow': slow, 'b-late': late }, { onNative: native => setTimeout(() => native.send('decisions', { 'b-late': false }), 300) })
  const { page, native, close } = await opening
  await until('both', () => native.last('inventory').records.length === 2)
  assert.equal(await page.evaluate(() => Boolean(globalThis.lateRan)), false)
  assert.equal(native.last('inventory').records.find(r => r.id === 'b-late').status, 'disabled')
  await close()
})

test('native learns about handlers before the document says it is ready', async () => {
  const { native, close } = await open({ synth: SYNTHETIC })
  const ops = native.messages.map(m => m.op)
  const known = native.messages.findIndex(m => m.op === 'contributions' && m.middleware === 2)
  assert(known >= 0 && known < ops.indexOf('ready'), ops.join())
  await close()
})

test('a missing SDK export refuses that plugin, visibly, and no other', async () => {
  const { native, close } = await open({ missing: MISSING, synth: SYNTHETIC })
  await contributions(native, c => c.palette.length === 2)
  const row = native.last('inventory').records.find(r => r.id === 'missing')
  assert.equal(row.status, 'error')
  assert.match(row.error, /Streamdown/)
  assert.match(native.last('toast').message, /Streamdown/)
  await close()
})

test('a plugin that is off is listed but never registered', async () => {
  const { page, native, close } = await open({ synth: SYNTHETIC }, { decisions: { synth: false } })
  await until('listed', () => native.last('inventory')?.records.some(r => r.id === 'synth' && r.status === 'disabled'))
  assert.deepEqual(await logs(page), [])
  await close()
})

test('a handler that never settles does not stop the document answering', async () => {
  const { page, native, close } = await open({ hangs: HANGS, synth: SYNTHETIC })
  await contributions(native, c => c.middleware === 3 && c.palette.length === 2)
  await native.send('middleware', { seq: 9, draft: { text: 'x' } })
  await native.send('invoke', { area: 'palette', pluginId: 'synth', id: 'cmd' })
  await until('still alive', async () => (await logs(page)).includes('cmd'))
  assert(!native.messages.some(m => m.op === 'middleware'))
  await close()
})

const real = process.env.WINGS_PLUGIN_UNDER_TEST
if (real) {
  test('the plugin under test loads, runs, reloads and unloads', async () => {
    const source = fs.readFileSync(real, 'utf8')
    const { page, native, errors, close } = await open({ under: source })
    const c = await contributions(native, c => c.palette.length)
    const names = c.palette.map(p => p.label).join(', ')
    console.log(`     palette: ${names}; middleware ${c.middleware}; overlay ${c.overlay}; unsupported ${c.unsupported}`)
    const { pluginId } = c.palette[0]
    for (const row of c.palette) {
      await native.send('invoke', { area: 'palette', pluginId, id: row.id })
    }
    await native.send('state', { busyBySession: { s1: true } })
    await native.send('state', { busyBySession: { s1: false } })
    if (c.middleware) {
      await native.send('middleware', { seq: 1, draft: { text: 'hello' } })
      assert.equal((await until('middleware', () => native.last('middleware'))).draft.text, 'hello')
    }
    if (process.env.WINGS_PLUGIN_SHOT) {
      await page.waitForTimeout(500)
      await page.screenshot({ path: process.env.WINGS_PLUGIN_SHOT })
    }
    if (process.env.WINGS_PLUGIN_SCRIPT) {
      await (await import(path.resolve(process.env.WINGS_PLUGIN_SCRIPT))).default({ page, native, until })
    }
    const canvases = () => page.evaluate(() => document.querySelectorAll('canvas').length)
    const before = await canvases()
    await native.write('under', `${source}\n// touched\n`)
    await page.waitForTimeout(800)
    assert.equal(await canvases(), before, 'one instance after a reload')
    await native.send('decisions', { [pluginId]: false })
    await contributions(native, c => !c.palette.length && !c.middleware && !c.overlay)
    assert.equal(await canvases(), 0, 'nothing left after disable')
    console.log(`     canvases while on: ${before}; toasts: ${native.messages.filter(m => m.op === 'toast').length}`)
    assert.deepEqual(errors, [])
    await close()
  })
} else {
  console.log('SKIP plugin under test: WINGS_PLUGIN_UNDER_TEST is not set')
}

let failed = 0
for (const [name, run] of tests) {
  try {
    await run()
    console.log(`ok   ${name}`)
  } catch (error) {
    failed += 1
    console.log(`FAIL ${name}\n${error.stack}`)
  }
}
await browser.close()
console.log(`${tests.length - failed}/${tests.length} passed`)
process.exit(failed ? 1 : 0)
