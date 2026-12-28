#!/usr/bin/env node
/**
 * Find in the embedded pages, in a real browser: finds, counts, marks and steps through matches.
 *
 * node tools/test_page_find.mjs --emit-bin <emit_embed_script> [--browser <chromium|webkit>]
 *   [--browser-exe <path>] [--playwright <module>] [--shot <png>]
 */
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

const opts = { browser: 'chromium' }
for (let i = 2; i < process.argv.length; i += 2) opts[process.argv[i].slice(2)] = process.argv[i + 1]

const PAGE = `<!doctype html><html><head><title>Alpha title</title></head><body>
<div id="page">
  <h1>Alpha settings</h1>
  <p id="split">Al<b>pha</b> beta</p>
  <p>al</p><p>pha</p>
  <p style="display:none">alpha hidden</p>
  <p style="visibility:hidden">alpha unseen</p>
  <p inert>alpha inert</p>
  <span style="position:absolute;width:1px;height:1px;overflow:hidden">alpha for readers</span>
  <input id="field" value="alpha typed"><script type="text/plain">alpha script</script>
  <div style="height:3000px"></div>
  <p id="last">The İstanbul ALPHA
     end</p>
</div></body></html>`

async function loadPlaywright() {
  const root = path.join(os.homedir(), '.hermes', 'hermes-agent', 'node_modules')
  const found = [opts.playwright, 'playwright-core', path.join(root, 'playwright-core', 'index.mjs')]
  for (const name of found.filter(Boolean)) {
    try {
      const mod = await import(name.startsWith('/') ? pathToFileURL(name).href : name)
      return mod.chromium ? mod : mod.default
    } catch { /* try the next one */ }
  }
  throw new Error('playwright-core not found; pass --playwright <module>')
}

function browserExe() {
  if (opts['browser-exe'] || opts.browser !== 'chromium') return opts['browser-exe']
  const cache = path.join(os.homedir(), '.cache', 'ms-playwright')
  const names = fs.existsSync(cache) ? fs.readdirSync(cache).filter(n => n.startsWith('chromium-')).sort() : []
  return names.length ? path.join(cache, names.at(-1), 'chrome-linux64', 'chrome') : undefined
}

const server = http.createServer((_, res) => {
  res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' })
  res.end(PAGE)
})
await new Promise(done => server.listen(0, '127.0.0.1', done))
const pw = await loadPlaywright()
const browser = await pw[opts.browser].launch({ executablePath: browserExe() })
const script = execFileSync(opts['emit-bin'], ['--route', '/settings'], { encoding: 'utf8' })

async function open(prepare) {
  const page = await browser.newPage({ viewport: { width: 900, height: 600 } })
  if (prepare) await page.addInitScript(prepare)
  await page.addInitScript(script)
  await page.goto(`http://127.0.0.1:${server.address().port}/#/settings`)
  await page.waitForFunction(() => window.hermesDesktop && document.body)
  return page
}
const count = page => page.evaluate(() => document.getElementById('wings-find')?.shadowRoot.querySelector('.count').textContent)
const until = (page, text) =>
  page.waitForFunction(t => document.getElementById('wings-find')?.shadowRoot.querySelector('.count').textContent === t, text)
const marked = page => page.evaluate(() => {
  const text = name => [...(CSS.highlights.get(name) || [])].map(r => r.toString())
  return { all: text('wings-find'), active: text('wings-find-active') }
})

const checks = {
  async 'finds, counts, marks and steps'(page) {
    await page.focus('#field')
    await page.keyboard.press('Control+f')
    await page.keyboard.type('alpha')
    await until(page, '1/3')
    assert.deepEqual(await marked(page), { all: ['Alpha', 'ALPHA'], active: ['Alpha'] })
    assert.equal(await page.evaluate(() => window.scrollY), 0)
    await page.keyboard.press('Enter')
    await page.keyboard.press('Enter')
    await until(page, '3/3')
    assert.ok(await page.evaluate(() => document.getElementById('last').getBoundingClientRect().top < innerHeight), 'the match is scrolled to')
    if (opts.shot) await page.screenshot({ path: opts.shot })
    await page.keyboard.press('Control+g')
    await until(page, '1/3')
    await page.keyboard.press('Control+Shift+G')
    await until(page, '3/3')
    await page.keyboard.press('Escape')
    assert.equal(await count(page), undefined)
    assert.deepEqual(await marked(page), { all: [], active: [] })
    assert.equal(await page.evaluate(() => document.activeElement.id), 'field', 'the field has the keyboard again')
    assert.equal(await page.evaluate(() => document.getElementById('page').querySelectorAll('mark').length), 0)
  },
  async 'says so when nothing matches, and spaces match line breaks'(page) {
    await page.keyboard.press('Control+f')
    await page.keyboard.type('nothing here')
    await until(page, '0/0')
    await page.keyboard.press('Control+f')
    await page.keyboard.type('alpha end')
    await until(page, '1/1')
  },
  async 'follows a page that changes and closes on another page'(page) {
    await page.keyboard.press('Control+f')
    await page.keyboard.type('alpha')
    await until(page, '1/3')
    await page.evaluate(() => document.getElementById('split').remove())
    await until(page, '1/2')
    await page.evaluate(() => { location.hash = '#/artifacts'; document.getElementById('page').append('new') })
    await page.waitForFunction(() => !document.getElementById('wings-find'))
  },
  async 'keeps its typing from the page and follows a changed shortcut'(page) {
    await page.evaluate(() => {
      window.keys = []
      window.addEventListener('keydown', e => window.keys.push(e.key), true)
      localStorage.setItem('hermes.desktop.keybinds', JSON.stringify({ 'view.findInPage': ['mod+shift+k'] }))
    })
    await page.keyboard.press('Control+f')
    assert.equal(await count(page), undefined, 'the old shortcut is free')
    await page.keyboard.press('Control+Shift+K')
    await page.keyboard.type('x')
    assert.deepEqual(await page.evaluate(() => window.keys.filter(k => k.length === 1)), ['f'])
  },
  async 'works over a dialog that keeps the keyboard'(page) {
    // What the Settings dialog does (Radix FocusScope and DismissableLayer).
    await page.evaluate(() => {
      const box = document.getElementById('page'), field = document.getElementById('field')
      const back = to => { if (to && !box.contains(to)) field.focus() }
      document.addEventListener('focusin', e => back(e.target))
      document.addEventListener('focusout', e => back(e.relatedTarget))
      document.addEventListener('pointerdown', e => { if (!box.contains(e.target)) box.remove() })
      field.addEventListener('focusout', () => { window.saved = (window.saved || 0) + 1 })
      field.focus()
    })
    await page.keyboard.press('Control+f')
    await page.keyboard.type('alpha')
    await until(page, '1/3')
    assert.equal(await page.evaluate(() => window.saved), 1, 'the field was left and could save')
    await page.evaluate(() => document.getElementById('field').focus())
    await page.mouse.click(700, 28)
    await page.keyboard.type(' s')
    await until(page, '1/1')
  },
  async 'answers the page bridge'(page) {
    const seen = await page.evaluate(async () => {
      const d = window.hermesDesktop, got = []
      const off = d.onFoundInPage(r => got.push(r))
      const first = await d.findInPage('alpha', { forward: true, findNext: false })
      await d.findInPage('alpha', { forward: true, findNext: true })
      await d.findInPage('alpha', { forward: false, findNext: true })
      off()
      await d.stopFindInPage()
      return { first, got }
    })
    assert.deepEqual(seen, {
      first: { count: 3 },
      got: [1, 2, 1].map(n => ({ activeMatchOrdinal: n, count: 3 }))
    })
  }
}
async function withoutHighlights(page) {
  await page.keyboard.press('Control+f')
  await page.keyboard.type('alpha')
  await until(page, '1/3')
  const frame = () => page.evaluate(() => {
    const f = document.getElementById('wings-find').shadowRoot.querySelector('.frame')
    return { shown: f.style.display, top: parseFloat(f.style.top) }
  })
  const first = await frame()
  assert.equal(first.shown, 'block')
  await page.keyboard.press('Enter')
  assert.ok((await frame()).top > first.top)
}

let failed = 0
const run = async (name, test, prepare) => {
  const page = await open(prepare)
  try { await test(page); console.log(`ok   ${name}`) } catch (err) { failed += 1; console.log(`FAIL ${name}\n${err.stack}`) }
  await page.close()
}
for (const [name, test] of Object.entries(checks)) await run(name, test)
await run('frames the match where a web view has no highlights', withoutHighlights, () => { delete window.Highlight })
await browser.close()
server.close()
process.exit(failed ? 1 : 0)
