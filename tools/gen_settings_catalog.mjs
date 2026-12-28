#!/usr/bin/env node
// Writes crates/wings-i18n/src/settings_catalog.txt: the Settings rows of the command palette,
// taken from Hermes Desktop's own catalog code rather than copied by hand.
//
//   node tools/gen_settings_catalog.mjs --desktop <hermes-agent tree> --modules <node_modules> [--check]
//
// <node_modules> holds esbuild and the packages Desktop imports. One row per line, tab separated:
// kind, id, icon, query, label, context, description, keywords (joined by "|"), needs.
import { createRequire } from 'node:module'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const option = name => {
  const at = process.argv.indexOf(name)
  return at < 0 ? undefined : process.argv[at + 1]
}
const desktop = resolve(option('--desktop') ?? '.')
const modules = resolve(option('--modules') ?? join(desktop, 'node_modules'))
const target = join(dirname(fileURLToPath(import.meta.url)), '../crates/wings-i18n/src/settings_catalog.txt')
const app = join(desktop, 'apps/desktop')
const src = join(app, 'src')
const { build } = createRequire(join(modules, 'esbuild/package.json'))('esbuild')

const read = path => readFileSync(join(src, path), 'utf8')
// The palette module pulls in the whole app; its search terms are one pure function.
const palette = read('app/command-palette/index.tsx')
const terms = palette.slice(palette.indexOf('export function connectionsSearchTerms'))
const interfaces = palette.slice(palette.indexOf('interface ConnectionsSearchTermsOptions'))
const until = (text, end) => text.slice(0, text.indexOf(end) + end.length)
const names = [...read('lib/icons.ts').matchAll(/export const (\w+)/g)].map(m => m[1])

const entry = `
export { TRANSLATIONS } from '@/i18n/catalog'
export { redesignCatalog } from '@/i18n/redesign'
export { settingsDestinationItems } from '@/app/command-palette/settings-destinations'
export { connectionsSearchTerms } from 'palette-terms'
export { backupPaletteEntries, BACKUP_SETTINGS_HREF } from '@/app/settings/backup-palette'
export { redesignNavigationCopy } from '@/app/settings/redesign-navigation-copy'
export { SECTIONS, FIELD_LABELS } from '@/app/settings/constants'
export { fieldCopyForSchemaKey } from '@/app/settings/field-copy'
export { prettyName } from '@/lib/text'
export { OTHER_SUBPAGES } from '@/app/settings/other-subpages'
export { settingSearchTargets } from '@/app/settings/settings-manifest'
export { settingsSubpages } from '@/app/settings/subpages'
export { settingsSearchTargetQuery } from '@/app/settings/settings-search'
export { agentSettingsSearchDestinations } from '@/app/agent-settings/search-destinations'
export { AGENT_SETTINGS_PAGES } from '@/app/agent-settings/settings-routes'
export { $portalShell } from '@/store/shell-variant'
`
const virtual = {
  '@/lib/icons': names.map(name => `export const ${name} = ${JSON.stringify(name)}`).join('\n'),
  '@/components/ui/codicon': "export const codiconIcon = name => 'codicon:' + name\nexport const Codicon = () => null",
  'palette-terms': until(interfaces, '\n}') + '\n' + until(terms, '\n}\n')
}
const shared = JSON.parse(readFileSync(join(desktop, 'apps/shared/package.json'), 'utf8'))
const stubs = {
  name: 'stubs',
  setup(b) {
    b.onResolve({ filter: /.*/ }, args =>
      Object.hasOwn(virtual, args.path) ? { namespace: 'virtual', path: args.path } : undefined
    )
    b.onResolve({ filter: /^@hermes\/shared(\/|$)/ }, args => {
      const to = shared.exports['.' + args.path.slice('@hermes/shared'.length)]
      const file = typeof to === 'string' ? to : (to?.default ?? to?.import)
      // Two are only tsconfig paths of Desktop.
      return { path: join(desktop, 'apps/shared', file ?? `src${args.path.slice('@hermes/shared'.length)}.ts`) }
    })
    b.onLoad({ filter: /.*/, namespace: 'virtual' }, args => ({ contents: virtual[args.path], loader: 'ts' }))
    b.onLoad({ filter: /\.(css|svg|png|webp|avif|mp3|wav|ogg|gif|woff2?|html|md)$/ }, () => ({ contents: '', loader: 'text' }))
  }
}

// What the page finds in Wings on a machine that has everything Wings can offer. Rows that depend
// on one of these are tagged, so Wings lists them only where they work.
const OPTIONAL = { quickEntry: 'quick-entry', minimizeToTray: 'tray' }

async function load(work) {
  const out = join(work, 'catalog.mjs')
  await build({
    alias: { '@': src },
    banner: { js: "import { createRequire as __r } from 'node:module'; const require = __r(import.meta.url);" },
    bundle: true,
    define: { 'import.meta.env': '{}', __APP_VERSION__: '""' },
    format: 'esm',
    jsx: 'automatic',
    logLevel: 'error',
    nodePaths: [modules, join(modules, '../apps/desktop/node_modules')],
    outfile: out,
    platform: 'node',
    plugins: [stubs],
    stdin: { contents: entry, loader: 'ts', resolveDir: src, sourcefile: 'entry.ts' },
    target: 'node22'
  })
  return out
}

function browserStub(without) {
  const store = new Map([['hermes.desktop.agentShell.v1', 'true']])
  const listen = { addEventListener() {}, removeEventListener() {} }
  const bridge = {}
  for (const name of Object.keys(OPTIONAL)) {
    if (name !== without) bridge[name] = {}
  }
  const localStorage = {
    getItem: key => store.get(key) ?? null,
    key: () => null,
    length: 0,
    removeItem: key => store.delete(key),
    setItem: (key, value) => store.set(key, value)
  }
  // Answers any property and any call; the catalog reads none of it.
  const inert = new Proxy(() => undefined, {
    apply: () => inert,
    construct: () => inert,
    get: (_, key) => (key === Symbol.toPrimitive ? () => '' : key === 'then' || key === Symbol.iterator ? undefined : inert)
  })
  const page = { ...listen, body: inert, createElement: () => inert, documentElement: inert, head: inert,
    querySelector: () => null, querySelectorAll: () => [], visibilityState: 'visible' }
  const window = Object.assign(globalThis, {
    ...listen,
    document: page,
    hermesDesktop: bridge,
    history: { state: null },
    localStorage,
    location: new URL('http://127.0.0.1/?shell=redesign'),
    matchMedia: () => ({ ...listen, matches: false }),
    MutationObserver: inert,
    ResizeObserver: inert,
    sessionStorage: localStorage
  })
  window.window = window
}

function rows(m) {
  const t = m.redesignCatalog('en', m.TRANSLATIONS.en)
  const copy = m.redesignNavigationCopy('en')
  const out = []
  const push = row => out.push(row)
  const gatewayKeywords = m.connectionsSearchTerms({ capLabel: '', classicTitle: '', portal: true, redesignTitle: '' }).gateways
  for (const d of m.settingsDestinationItems({ copy, gatewayKeywords, idPrefix: 'set', portal: true, t })) {
    push({ kind: 'page', id: d.id, icon: d.icon, query: `tab=${d.tab}`, label: d.label, keywords: d.keywords })
  }
  for (const b of m.backupPaletteEntries(t)) {
    push({ kind: 'page', id: `set-${b.id}`, icon: b.icon, query: m.BACKUP_SETTINGS_HREF.split('?')[1], label: b.label, keywords: b.keywords })
  }
  const parents = [
    ...m.SECTIONS.map(s => ({ view: `config:${s.id}`, label: t.settings.sections[s.id] ?? s.label, icon: s.icon })),
    ...Object.keys(m.OTHER_SUBPAGES).map(view => ({ view, label: t.settings.nav[view], icon: 'Settings2' }))
  ]
  const parentOf = view => parents.find(p => p.view === view)
  const settings = m.settingSearchTargets(t, true, 'en').map(({ id, view, ...entry }) => {
    const parent = parentOf(view)
    return { kind: 'setting', id: `setting:${id}`, icon: parent?.icon ?? 'Settings2', query: m.settingsSearchTargetQuery({ setting: id, view }),
      label: entry.label, context: parent?.label ?? view, description: entry.description, keywords: entry.keywords }
  })
  const taken = new Set(settings.map(s => `${s.context}\0${s.label}`))
  for (const p of parents) {
    for (const page of m.settingsSubpages(p.view)) {
      const label = t.settings.subpages[page.labelKey]
      if (!taken.has(`${p.label}\0${label}`)) {
        push({ kind: 'subpage', id: `settings-page:${p.view}:${page.id}`, icon: p.icon, query: m.settingsSearchTargetQuery({ view: p.view, subpage: page.id }),
          label, context: p.label, keywords: [p.label, page.id] })
      }
    }
  }
  settings.forEach(push)
  for (const s of m.SECTIONS) {
    for (const key of s.keys) {
      push({ kind: 'config', id: key, icon: s.icon, query: m.settingsSearchTargetQuery({ field: key, view: `config:${s.id}` }),
        label: m.fieldCopyForSchemaKey(t.settings.fieldLabels, key) ?? m.fieldCopyForSchemaKey(m.FIELD_LABELS, key) ?? m.prettyName(key.split('.').pop() ?? key),
        context: t.settings.sections[s.id] ?? s.label, description: m.fieldCopyForSchemaKey(t.settings.fieldDescriptions, key),
        keywords: ['settings', s.id, s.label, key] })
    }
  }
  for (const a of m.agentSettingsSearchDestinations(t, 'en')) {
    push({ kind: 'agent', id: `sp-agent-${a.id}`, icon: 'Settings2', query: m.AGENT_SETTINGS_PAGES[a.id].configLink ? `config:${a.id}` : `agent:${a.id}`,
      label: a.label, context: a.description, keywords: [...a.keywords, a.description] })
  }
  return out
}

const work = mkdtempSync(join(tmpdir(), 'settings-catalog-'))
try {
  const file = pathToFileURL(await load(work)).href
  browserStub(undefined)
  const all = rows(await import(file))
  const needs = new Map()
  for (const [name, tag] of Object.entries(OPTIONAL)) {
    browserStub(name)
    const left = new Set(rows(await import(`${file}?${name}`)).map(r => r.kind + r.id))
    all.filter(r => !left.has(r.kind + r.id)).forEach(r => needs.set(r.kind + r.id, tag))
  }
  const line = r => {
    const cells = [r.kind, r.id, r.icon, r.query, r.label, r.context ?? '', r.description ?? '', r.keywords.join('|'), needs.get(r.kind + r.id) ?? '']
    if (cells.some(c => typeof c !== 'string' || /[\t\r\n]/.test(c))) throw new Error(`unusable row ${r.id}: ${JSON.stringify(cells)}`)
    return cells.join('\t')
  }
  const text = all.map(line).join('\n') + '\n'
  if (process.argv.includes('--check')) {
    if (readFileSync(target, 'utf8') !== text) throw new Error('settings_catalog.txt is out of date')
  } else {
    writeFileSync(target, text)
  }
  const count = kind => all.filter(r => r.kind === kind).length
  console.log(['page', 'subpage', 'setting', 'config', 'agent'].map(k => `${k}=${count(k)}`).join(' '))
  process.exitCode = 0
} finally {
  rmSync(work, { recursive: true })
}
process.exit()
