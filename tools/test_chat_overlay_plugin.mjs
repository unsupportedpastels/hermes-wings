#!/usr/bin/env node
/**
 * Plays a real overlay plugin end to end: the plugin host page, the chat overlay module and
 * the plugin file, with a scripted native side. The plugin is read from WINGS_ICARUS_PLUGIN
 * and never copied; the run is skipped when it, or the host page, is missing.
 *
 *   WINGS_ICARUS_PLUGIN=<plugin.js> node tools/test_chat_overlay_plugin.mjs \
 *     --playwright <playwright-core dir> [--host-assets <dir>] [--webkit <executable>] [--out <dir>]
 */
import fs from 'node:fs'
import http from 'node:http'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const EMBED = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../crates/wings-webview/src/embed')
const arg = name => {
  const at = process.argv.indexOf(`--${name}`)
  return at > 0 ? process.argv[at + 1] : undefined
}
const assets = path.resolve(arg('host-assets') ?? path.join(EMBED, 'plugin_host_assets'))
const plugin = process.env.WINGS_ICARUS_PLUGIN
const out = arg('out')
if (!plugin || !fs.existsSync(path.join(assets, 'runtime.js')) || !arg('playwright')) {
  console.log('SKIP: needs WINGS_ICARUS_PLUGIN, --playwright and the plugin host assets')
  process.exit(0)
}
const { chromium, webkit } = await import(pathToFileURL(path.join(path.resolve(arg('playwright')), 'index.mjs')))
const FILE = '/plugins/under-test/plugin.js'
const PANE = { busy: false, composer: { left: 16, top: 598, width: 860 }, focused: true, height: 664, id: 'chat:s-1', landing: false, left: 0, scrolledUp: false, sessionId: 's-1', top: 0, width: 892 }

function serve() {
  const types = { css: 'text/css', html: 'text/html', js: 'text/javascript' }
  const server = http.createServer((req, res) => {
    const { pathname } = new URL(req.url, 'http://x')
    if (pathname === '/__wings_plugin_source') {
      return res.end(fs.readFileSync(plugin))
    }
    const name = pathname === '/__wings/plugin-host' ? 'page.html' : path.basename(pathname)
    if (!['page.html', 'runtime.css', 'runtime.js'].includes(name)) {
      return res.writeHead(404).end()
    }
    res.setHeader('content-type', types[name.split('.').pop()])
    return res.end(fs.readFileSync(path.join(assets, name)))
  })
  return new Promise(done => server.listen(0, '127.0.0.1', () => done(server)))
}

/** What the host page may ask of native, reduced to serving one plugin file. */
function answer({ args = [], method }) {
  const row = (file, isDirectory) => ({ isDirectory, name: path.basename(file), path: file })
  switch (method) {
    case 'desktopPluginsRoot':
      return '/plugins'
    case 'readDir':
      return { entries: args[0] === '/plugins' ? [row(path.dirname(FILE), true)] : [row(FILE, false)] }
    case 'readFileText':
      return { path: FILE, text: fs.readFileSync(plugin, 'utf8') }
    case 'readPluginSourceTicket':
      return { byteSize: fs.statSync(plugin).size, path: FILE, ticket: 't' }
    case 'watchDirectory':
    case 'watchPreviewFile':
      return { id: 'w', path: args[0] }
    default:
      return method === 'reconcileDesktopPlugins' ? [] : null
  }
}

async function play(engine, browser, theme) {
  const server = await serve()
  const page = await browser.newPage({ viewport: { height: PANE.height, width: PANE.width } })
  const errors = []
  const host = []
  const overlay = []
  const results = []
  const check = (name, ok, detail) => results.push({ detail, name, ok: !!ok })
  const started = Date.now()
  page.on('pageerror', e => errors.push(String(e)))
  await page.exposeFunction('__hostPost', raw => {
    const p = JSON.parse(raw).payload
    host.push(p)
    const value = p.op === 'bridge' ? answer(p) : null
    if (['api', 'bridge', 'rpc'].includes(p.op)) {
      void send('reply', { id: p.id, ok: true, value })
    }
  })
  await page.exposeFunction('__wingsChatOverlayPost', raw => overlay.push({ at: Date.now() - started, ...JSON.parse(raw) }))
  await page.addInitScript({ path: path.join(EMBED, 'assets/chat_overlay.js') })
  await page.addInitScript(({ pane, theme }) => {
    window.__wingsPluginHostBoot = { decisions: {}, handlers: ['t'], state: { gateway: 'open', model: 'm', profile: 'default' }, storage: {}, theme: { resolvedMode: theme } }
    window.webkit = { messageHandlers: { t: { postMessage: raw => void window.__hostPost(raw) } } }
    const api = window.__wingsChatOverlay
    const mount = api.mount
    api.mount = root => { mount(root); api.update({ panes: [pane], paused: false }) }
  }, { pane: PANE, theme })
  const send = (type, payload) => page.evaluate(m => window.__wingsPluginHostRecv(JSON.stringify(m)), { payload, type })
  const update = change => page.evaluate(p => window.__wingsChatOverlay.update({ panes: [p], paused: false }), { ...PANE, ...change })
  const until = async (what, test, ms = 15_000) => {
    const end = Date.now() + ms
    for (;;) {
      const value = await test()
      if (value) {
        return value
      }
      if (Date.now() > end) {
        throw new Error(`timed out: ${what}`)
      }
      await page.waitForTimeout(30)
    }
  }
  const sent = type => overlay.filter(m => m.type === type)
  const shot = name => out && page.screenshot({ omitBackground: true, path: path.join(out, `${engine}-${theme}-${name}.png`) })
  const game = key => page.evaluate(k => document.querySelector('[data-icarus-flight]')?.dataset[k], key)
  try {
    await page.goto(`http://127.0.0.1:${server.address().port}/__wings/plugin-host`)
    const bird = page.locator('[data-icarus] button').first()
    await bird.waitFor()
    await page.waitForTimeout(900)
    await shot('1-idle')
    const box = await bird.boundingBox()
    check('Iggy sits on the composer edge', Math.abs(box.y + box.height - PANE.composer.top) < 30, box)
    check('40 px are reserved', sent('clearance').at(-1)?.pixels === 40, sent('clearance'))
    const near = r => r && Math.abs(r[0] - box.x) < 4 && Math.abs(r[1] - box.y) < 4
    check('only Iggy takes clicks', sent('regions').at(-1)?.regions.length === 1 && near(sent('regions').at(-1).regions[0]), sent('regions').at(-1))

    const before = sent('regions').length
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
    await page.mouse.down()
    await page.mouse.move(500, 250, { steps: 12 })
    await page.waitForTimeout(200)
    check('a drag carries Iggy, and his clickable area', (await bird.getAttribute('data-action')) === 'carried' && sent('regions').length > before)
    await shot('2-drag')
    await page.mouse.up()
    await until('return flight', async () => !['carried', 'return'].includes(await bird.getAttribute('data-action')))
    const back = await bird.boundingBox()
    check('released, he flies back', Math.abs(back.y + back.height - PANE.composer.top) < 30, back)

    await update({ busy: true })
    await page.waitForTimeout(400)
    await update({ busy: false })
    const palette = host.filter(m => m.op === 'contributions').at(-1).palette
    const run = label => send('invoke', { area: 'palette', id: palette.find(p => p.label === label).id, pluginId: palette[0].pluginId })
    for (const mode of ['Icarus: Pause companion', 'Icarus: Work mode', 'Icarus: Playful mode']) {
      await run(mode)
    }
    check('mode commands run', palette.length === 4 && errors.length === 0, errors)
    await page.waitForTimeout(500)

    overlay.length = 0
    await run('Play Icarus')
    await until('game ready', async () => (await game('launch')) === 'ready')
    await page.waitForTimeout(100)
    await shot('3-ready')
    check('the game takes clicks down to the composer', JSON.stringify(sent('regions').at(-1)?.regions) === JSON.stringify([[0, 0, PANE.width, PANE.composer.top]]), sent('regions').at(-1))
    check('the game has the keyboard', await page.evaluate(() => document.activeElement?.closest('[data-wings-slot]') !== null))
    await page.keyboard.press('Space')
    await page.waitForTimeout(420)
    await shot('4-game')
    const effect = await until('impact', () => sent('textEffect').at(-1))
    check('a crash scatters the letters', effect.mode === 'scatter' && effect.radius === 480 && effect.durationMs === 5500, effect)
    for (const ms of [350, 1000, 2500, 4500]) {
      await page.waitForTimeout(Math.max(0, started + effect.at + ms - Date.now()))
      await shot(`5-letters-${ms}`)
    }
    await page.waitForTimeout(1500)
    check('the fall runs to its end', sent('cancelTextEffect').length === 0, sent('cancelTextEffect'))
    await page.keyboard.press('Escape')
    await until('closed', async () => (await game('mode')) === undefined)
    await until('focus back', () => sent('focusComposer').length + sent('releaseKeyboard').length > 0)
    check('Escape closes it and returns to the composer', true)
    await until('small area again', () => sent('regions').at(-1)?.regions.every(r => r[2] < 300))

    overlay.length = 0
    await run('Play Icarus')
    await until('second game', async () => (await game('launch')) === 'ready')
    await page.keyboard.press('Space')
    await until('second impact', () => sent('textEffect').at(-1))
    await send('decisions', { [palette[0].pluginId]: false })
    await until('gone', async () => (await page.locator('[data-icarus], canvas, [data-icarus-flight]').count()) === 0)
    await page.waitForTimeout(200)
    check('turning it off mid-fall leaves nothing', sent('cancelTextEffect').length === 1 && sent('clearance').at(-1)?.pixels === 0 &&
      sent('regions').at(-1)?.regions.length === 0 && sent('demand').at(-1)?.used === false, overlay.slice(-8))
    check('no page errors', errors.length === 0, errors)
    if (out) {
      fs.writeFileSync(path.join(out, `${engine}-${theme}-effect.json`), JSON.stringify(effect))
    }
  } catch (error) {
    check(String(error), false, { errors, last: overlay.slice(-5) })
  } finally {
    await page.close()
    server.closeAllConnections()
    server.close()
  }
  for (const r of results) {
    console.log(`${r.ok ? 'ok  ' : 'FAIL'} ${engine} ${theme}: ${r.name}${r.ok ? '' : ` ${JSON.stringify(r.detail)}`}`)
  }
  return results.every(r => r.ok)
}

let ok = true
const engines = [['chromium', () => chromium.launch()]]
if (arg('webkit')) {
  engines.push(['webkit', () => webkit.launch({ executablePath: arg('webkit') })])
}
for (const [name, launch] of engines) {
  const browser = await launch()
  for (const theme of ['dark', 'light']) {
    ok = (await play(name, browser, theme)) && ok
  }
  await browser.close()
}
process.exit(ok ? 0 : 1)
