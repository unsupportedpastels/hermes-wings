/**
 * A real browser page for the native plugin host tests. Rust owns everything the page is told; this only relays,
 * one JSON object per line, and serves the plugin file (tests may not read the plugin folder).
 *
 *   node tools/plugin_host_live.mjs <playwright package> <plugin.js>[,<plugin.js>...] [chromium|webkit]
 *
 * In:  { open: { url, scripts, handlers } } first, then { script } | { size } | { click } | { key } | { ask, js }
 * Out: { handler, raw } for page messages, { ask, value } for answers
 */
import fs from 'node:fs'
import { createRequire } from 'node:module'
import path from 'node:path'
import readline from 'node:readline'

const [playwright, plugin, engine = 'chromium'] = process.argv.slice(2)
const browser = await createRequire(import.meta.url)(path.resolve(playwright))[engine].launch()
const page = await browser.newPage()
const say = line => process.stdout.write(`${JSON.stringify(line)}\n`)
const files = new Map(
  plugin.split(',').map(file => [`/plugins/${path.basename(path.dirname(file))}/plugin.js`, fs.readFileSync(file, 'utf8')])
)
const row = (file, isDirectory) => ({ isDirectory, name: path.basename(file), path: file })
const disk = {
  desktopPluginsRoot: () => '/plugins',
  readDir: dir => ({
    entries: [...files.keys()].flatMap(file =>
      dir === '/plugins' ? row(path.dirname(file), true) : dir === path.dirname(file) ? row(file, false) : []
    )
  }),
  readFileText: file => ({ path: file, text: files.get(file) }),
  readPluginSourceTicket: file => ({ byteSize: files.get(file).length, path: file, ticket: file }),
  reconcileDesktopPlugins: () => [],
  watchDirectory: () => ({ id: 'dir', path: '/plugins' }),
  watchPreviewFile: file => ({ id: file, path: file })
}
const tell = message => page.evaluate(raw => window.__wingsPluginHostRecv(raw), JSON.stringify(message))

page.on('pageerror', error => say({ error: String(error) }))
await page.exposeFunction('__relay', (handler, raw) => {
  const { payload } = JSON.parse(raw)
  if (payload?.op === 'bridge' && disk[payload.method]) {
    const value = disk[payload.method](...payload.args)
    return tell({ type: 'reply', payload: { id: payload.id, ok: true, value } })
  }
  say({ handler, raw })
})

for await (const line of readline.createInterface({ input: process.stdin })) {
  const { ask, click, js, key, open, script, size } = JSON.parse(line)
  if (open) {
    await page.route('**/__wings_plugin_source', route =>
      route.fulfill({ body: files.get(route.request().headers()['x-wings-plugin-ticket']) })
    )
    await page.addInitScript(names => {
      const handler = name => ({ postMessage: raw => void window.__relay(name, typeof raw === 'string' ? raw : JSON.stringify(raw)) })
      window.webkit = { messageHandlers: Object.fromEntries(names.map(name => [name, handler(name)])) }
    }, open.handlers)
    for (const content of open.scripts) {
      await page.addInitScript({ content })
    }
    await page.goto(open.url)
  } else if (script) {
    await page.evaluate(script)
  } else if (size) {
    await page.setViewportSize({ width: Math.round(size[0]), height: Math.round(size[1]) })
  } else if (click) {
    await page.mouse.click(...click)
  } else if (key) {
    await page.keyboard.press(key)
  } else if (ask) {
    say({ ask, value: await page.evaluate(js) })
  }
}
await browser.close()
