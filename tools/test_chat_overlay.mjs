#!/usr/bin/env node
/**
 * Runs crates/wings-webview/src/embed/assets/chat_overlay.js in real browser engines with
 * a synthetic overlay plugin: Chromium through Playwright (with real mouse and keyboard
 * input) and, when installed, WebKitGTK's MiniBrowser under Xvfb, the engine family macOS
 * uses.
 *
 *   node tools/test_chat_overlay.mjs --playwright <playwright-core dir> [--shot <png>]
 */
import { execFileSync, spawn } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const MODULE = path.join(ROOT, 'crates/wings-webview/src/embed/assets/chat_overlay.js')
const MINI_BROWSER = '/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/MiniBrowser'
const arg = name => {
  const at = process.argv.indexOf(`--${name}`)
  return at > 0 ? process.argv[at + 1] : undefined
}

/** Runs inside the page, in every engine. */
async function pageTests() {
  const results = []
  const posted = []
  window.__wingsChatOverlayPost = raw => posted.push(JSON.parse(raw))
  const api = window.__wingsChatOverlay
  const root = document.getElementById('wings-chat-overlay')
  const check = (name, ok, detail) => results.push({ name, ok: !!ok, detail: ok ? undefined : JSON.stringify(detail) })
  const sleep = ms => new Promise(done => setTimeout(done, ms))
  const frame = () => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))
  const take = type => {
    const found = posted.filter(m => m.type === type)
    for (const m of found) posted.splice(posted.indexOf(m), 1)
    return found
  }
  const pane = (id, more = {}) => ({
    busy: false, composer: { left: 40, top: 300, width: 520 }, focused: true, height: 400, id, landing: false,
    left: 0, scrolledUp: false, sessionId: id, top: 0, width: 600, ...more
  })
  const update = (panes, paused = false) => api.update({ panes, paused })
  const quietly = fn => {
    const error = console.error
    let calls = 0
    console.error = () => { calls++ }
    try { fn() } finally { console.error = error }
    return calls
  }
  document.hasFocus = () => false

  api.mount(root)
  check('mount is announced', take('mounted').length === 1)
  check('the page shows what is behind it', getComputedStyle(root).pointerEvents === 'none' &&
    [document.documentElement, document.body, root].every(e => getComputedStyle(e).backgroundColor === 'rgba(0, 0, 0, 0)'))

  let seen = 0
  const off = api.subscribe(() => seen++)
  update([pane('a'), pane('b', { left: 600 })])
  update([pane('a'), pane('b', { left: 600 })])
  const slots = [...root.querySelectorAll('[data-wings-slot="chat.overlay"]')]
  check('one element per chat, told once', seen === 1 && slots.length === 2 && slots[0].dataset.sessionId === 'a', { seen })
  const box = slots[1].getBoundingClientRect()
  check('elements sit on their chats', box.left === 600 && box.width === 600 && box.height === 400, box)
  await frame()
  check('no use, no demand', take('demand').every(m => !m.used && !m.activity))

  const [a, b] = api.panes()
  const one = a.createOwner()
  const two = a.createOwner()
  const leaveOne = one.mount()
  const leaveTwo = two.mount()
  check('use is announced', take('demand').at(-1)?.used === true)
  const heard = []
  one.actions.onActivity(() => { throw new Error('synthetic') })
  const offTwo = two.actions.onActivity(e => heard.push(e))
  check('listening is announced', take('demand').at(-1)?.activity === true)
  api.activity('a', { type: 'pointer', x: 1, y: 1 })
  api.activity('a', { type: 'pointer', x: 7, y: 9 })
  api.activity('b', { type: 'input' })
  let errors = 0
  const consoleError = console.error
  console.error = () => { errors++ }
  await frame()
  console.error = consoleError
  check('one pointer event per frame, past a failing listener',
    errors === 1 && JSON.stringify(heard) === '[{"type":"pointer","x":7,"y":9}]', { errors, heard })
  heard.length = 0
  quietly(() => {
    api.activity('a', { type: 'pointer', x: 2, y: 2 })
    api.activity('a', { type: 'leave' })
    api.activity('a', { type: 'input' })
  })
  await frame()
  check('leaving drops the queued move', JSON.stringify(heard) === '[{"type":"leave"},{"type":"input"}]', heard)
  offTwo()

  const free = [a.reserve(40), a.reserve(500), b.reserve(10), a.reserve(-3), a.reserve(NaN)]
  free[1]()
  free[1]()
  free[0]()
  check('the largest clearance wins, up to 120',
    JSON.stringify(take('clearance').map(m => [m.pane, m.pixels])) === '[["a",40],["a",120],["b",10],["a",40],["a",0]]')

  const cancel = one.actions.playTextEffect({ mode: 'scatter', x: 5, y: 6 })
  two.actions.playTextEffect({ durationMs: -1, radius: 90, x: 1, y: 2 })
  one.actions.playTextEffect({ x: 8, y: 9 })
  cancel()
  const played = take('textEffect')
  check('effects pass on their options', played.map(m => m.mode).join() === 'scatter,ripple,ripple' &&
    played[1].radius === 90 && played[1].durationMs === null, played)
  check('an owner replaces only its own effect',
    JSON.stringify(take('cancelTextEffect').map(m => m.id)) === JSON.stringify([played[0].id]))
  one.cancelScatter()
  check('a ripple survives a resize', take('cancelTextEffect').length === 0)
  one.actions.playTextEffect({ x: NaN, y: 1 })
  take('cancelTextEffect')
  check('bad points are ignored', take('textEffect').length === 0)

  const button = document.createElement('button')
  button.id = 'plugin'
  button.style.cssText = 'position:absolute;left:20px;top:30px;width:50px;height:20px;padding:0;border:0;pointer-events:auto;background:#35f'
  const art = document.createElement('canvas')
  art.style.cssText = 'position:absolute;inset:0;pointer-events:none'
  a.element.append(art, button)
  await frame()
  const regions = () => take('regions').at(-1)?.regions
  check('only the control takes clicks', JSON.stringify(regions()) === '[[20,30,50,20]]')
  check('the engine agrees', document.elementFromPoint(25, 35) === button && !root.contains(document.elementFromPoint(200, 200)))
  button.style.transition = 'transform 120ms linear'
  button.style.transform = 'translateX(100px)'
  await sleep(400)
  const path = take('regions').map(m => m.regions[0][0])
  check('areas follow motion to its end', path.length > 2 && path.at(-1) === 120, path)
  button.style.left = '560px'
  button.style.transition = 'none'
  button.style.transform = 'none'
  await frame()
  check('areas stop at the edge of the chat', JSON.stringify(regions()) === '[[560,30,40,20]]')
  for (const [name, set, undo] of [
    ['hidden', () => { button.style.visibility = 'hidden' }, () => { button.style.visibility = '' }],
    ['inert', () => { button.inert = true }, () => { button.inert = false }],
    ['paused', () => update([pane('a'), pane('b', { left: 600 })], true), () => update([pane('a'), pane('b', { left: 600 })])]
  ]) {
    set()
    await frame()
    const gone = JSON.stringify(regions()) === '[]'
    undo()
    await frame()
    check(`a ${name} control takes no clicks`, gone && regions()?.length === 1)
  }
  const many = document.createElement('div')
  many.innerHTML = Array.from({ length: 80 }, (_, i) =>
    `<i style="position:absolute;pointer-events:auto;width:4px;height:4px;left:${(i % 10) * 9}px;top:${100 + Math.floor(i / 10) * 9}px"></i>`).join('')
  a.element.append(many)
  await frame()
  const merged = regions()
  check('too many controls become one area', merged?.length === 1 && merged[0][0] === 0 && merged[0][3] >= 80, merged)
  many.remove()
  await frame()

  posted.length = 0
  button.tabIndex = 0
  button.focus()
  button.style.left = '20px'
  await frame()
  button.style.left = '21px'
  await frame()
  check('keyboard focus is asked for once', take('wantKeyboard').length === 1)
  update([pane('a'), pane('b', { left: 600 })], true)
  await frame()
  update([pane('a'), pane('b', { left: 600 })])
  await frame()
  check('and again once a native menu is gone', take('wantKeyboard').length === 1)
  const press = key => button.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key }))
  press('x')
  check('other keys stay with the plugin', take('releaseKeyboard').length === 0)
  press('Escape')
  check('Escape goes back to the composer', take('releaseKeyboard').length === 1)
  button.addEventListener('keydown', e => e.preventDefault(), { once: true })
  press('Escape')
  check('unless the plugin claims it', take('releaseKeyboard').length === 0)
  let outside = 0
  document.addEventListener('pointerdown', e => { outside += e.target === document.body && e.clientX === 611 ? 1 : 0 }, { once: true })
  api.activity('b', { type: 'press', x: 11, y: 5 })
  check('a press on the chat closes overlays', outside === 1)

  posted.length = 0
  let frames = 0
  const raf = window.requestAnimationFrame
  window.requestAnimationFrame = fn => { frames++; return raf.call(window, fn) }
  await sleep(500)
  window.requestAnimationFrame = raf
  check('an idle overlay does nothing', frames === 0 && posted.length === 0, { frames, posted })

  one.actions.onActivity(() => {})
  one.actions.playTextEffect({ mode: 'scatter', x: 5, y: 6 })
  posted.length = 0
  leaveOne()
  leaveOne()
  check('disposing ends its effects', take('cancelTextEffect').length === 1)
  one.actions.playTextEffect({ x: 1, y: 1 })
  one.actions.focusComposer()
  check('a disposed owner is powerless', take('textEffect').length + take('focusComposer').length === 0)
  two.actions.focusComposer()
  check('others go on', take('focusComposer')[0]?.pane === 'a')
  leaveTwo()

  update([pane('c')])
  check('a chat switch replaces its element', !a.element.isConnected && root.childElementCount === 1)
  const late = a.createOwner()
  late.mount()
  late.actions.playTextEffect({ x: 1, y: 1 })
  check('an old chat cannot act', take('textEffect').length === 0)
  posted.length = 0
  api.unmount()
  update([pane('d')])
  await frame()
  check('unmount leaves nothing', root.childElementCount === 0 && posted.map(m => m.type).join() === 'unmounted', posted)
  off()
  return results
}

const HTML = `<!doctype html><meta charset="utf-8"><title>running</title>
<style>html,body{margin:0;background:transparent;height:100%}</style>
<div id="wings-chat-overlay"></div><script src="/module.js"></script>`
const DRIVER = `(${pageTests})().catch(e => [{ name: 'page', ok: false, detail: String(e && e.stack || e) }])
  .then(r => fetch('/report', { method: 'POST', body: JSON.stringify(r) }))`

function serve() {
  let report
  const reported = new Promise(done => { report = done })
  const server = http.createServer((req, res) => {
    if (req.method === 'POST') {
      let body = ''
      req.on('data', chunk => { body += chunk })
      req.on('end', () => { res.end(); report(JSON.parse(body)) })
      return
    }
    const js = req.url === '/module.js'
    res.setHeader('content-type', js ? 'text/javascript' : 'text/html')
    res.end(js ? fs.readFileSync(MODULE) : req.url === '/auto' ? `${HTML}<script>${DRIVER}</script>` : HTML)
  })
  return new Promise(done => server.listen(0, '127.0.0.1', () =>
    done({ reported, server, url: `http://127.0.0.1:${server.address().port}` })))
}

/** Real clicks, a drag that leaves the control, and Escape, over a stand-in native chat. */
async function realInput(page, url, shot) {
  await page.goto(url)
  return page.evaluate(() => {
    window.posted = []
    window.__wingsChatOverlayPost = raw => window.posted.push(JSON.parse(raw))
    document.body.insertAdjacentHTML('afterbegin', '<p id="native" style="margin:0;height:400px;font:16px sans-serif">Synthetic native text behind the layer.</p>')
    const api = window.__wingsChatOverlay
    api.mount(document.getElementById('wings-chat-overlay'))
    api.update({ paused: false, panes: [{ busy: false, composer: { left: 40, top: 300, width: 520 }, focused: true, height: 400, id: 'a', landing: false, left: 0, scrolledUp: false, sessionId: 'a', top: 0, width: 600 }] })
    const pane = api.panes()[0]
    window.log = []
    const owner = pane.createOwner()
    owner.mount()
    owner.actions.onActivity(e => window.log.push(e))
    const button = document.createElement('button')
    button.textContent = 'fly'
    button.style.cssText = 'position:absolute;left:100px;top:100px;width:60px;height:30px;pointer-events:auto'
    button.addEventListener('pointerdown', e => button.setPointerCapture(e.pointerId))
    button.addEventListener('pointermove', e => { if (e.buttons) { button.style.left = `${e.clientX - 30}px` } })
    button.addEventListener('click', () => window.log.push('click'))
    pane.element.append(button)
    document.getElementById('native').addEventListener('click', () => window.log.push('native'))
  }).then(async () => {
    const results = []
    const check = (name, ok, detail) => results.push({ name, ok: !!ok, detail: ok ? undefined : JSON.stringify(detail) })
    const log = () => page.evaluate(() => window.log.splice(0))
    await page.mouse.click(300, 40)
    check('a click beside the control reaches the chat', JSON.stringify(await log()) === '["native"]')
    await page.mouse.click(130, 115)
    await page.waitForTimeout(400)
    const clicked = await log()
    check('a click on the control stays with the plugin', clicked.includes('click') && !clicked.includes('native'), clicked)
    check('moves over a control count as chat activity', clicked.some(e => e.type === 'pointer' && e.x === 130 && e.y === 115), clicked)
    const kept = await page.evaluate(() => window.posted.filter(m => m.type === 'releaseKeyboard').length)
    check('a focused control keeps the keyboard', kept === 0, kept)
    await page.mouse.move(130, 115)
    await page.mouse.down()
    for (let x = 140; x <= 420; x += 20) {
      await page.mouse.move(x, 390)
    }
    await page.waitForTimeout(60)
    const left = await page.evaluate(() => window.posted.filter(m => m.type === 'regions').at(-1).regions[0][0])
    await page.mouse.up()
    check('a drag keeps its control, and the area follows', left === 390, left)
    if (shot) {
      await page.screenshot({ path: shot })
    }
    await page.keyboard.press('Escape')
    const released = await page.evaluate(() => window.posted.filter(m => m.type === 'releaseKeyboard').length)
    check('Escape hands the keyboard back', released === 1, released)
    return results
  })
}

function print(engine, results) {
  const failed = results.filter(r => !r.ok)
  for (const r of failed) {
    console.log(`FAIL ${engine}: ${r.name} ${r.detail ?? ''}`)
  }
  console.log(`${engine}: ${results.length - failed.length}/${results.length} passed`)
  return failed.length === 0 && results.length > 0
}

let ok = true
const playwright = arg('playwright')
if (playwright) {
  const { chromium } = await import(pathToFileURL(path.join(path.resolve(playwright), 'index.mjs')))
  const site = await serve()
  const browser = await chromium.launch()
  try {
    const page = await browser.newPage({ viewport: { height: 500, width: 1200 } })
    await page.goto(`${site.url}/auto`)
    ok = print('chromium', await site.reported) && ok
    ok = print('chromium, real input', await realInput(page, site.url, arg('shot'))) && ok
  } finally {
    await browser.close()
    site.server.close()
  }
} else {
  console.log('chromium: skipped, pass --playwright')
  ok = false
}

if (fs.existsSync(MINI_BROWSER)) {
  const site = await serve()
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'chat-overlay-'))
  const child = spawn('xvfb-run', ['-a', '-s', '-screen 0 1300x800x24', MINI_BROWSER, '--geometry=1280x760', `${site.url}/auto`], {
    detached: true,
    env: { ...process.env, HOME: home, WEBKIT_DISABLE_DMABUF_RENDERER: '1', XDG_CACHE_HOME: home, XDG_DATA_HOME: home },
    stdio: 'ignore'
  })
  const timeout = new Promise(done => setTimeout(() => done([{ detail: 'no report in 60 s', name: 'start', ok: false }]), 60_000).unref())
  try {
    ok = print('webkitgtk', await Promise.race([site.reported, timeout])) && ok
  } finally {
    try {
      process.kill(-child.pid)
    } catch {
      // Already gone.
    }
    site.server.closeAllConnections()
    site.server.close()
    execFileSync('sleep', ['1'])
    fs.rmSync(home, { force: true, maxRetries: 5, recursive: true })
  }
} else {
  console.log('webkitgtk: skipped, MiniBrowser is not installed')
}
process.exit(ok ? 0 : 1)
