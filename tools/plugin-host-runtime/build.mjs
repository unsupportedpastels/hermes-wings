/**
 * Builds the plugin host runtime from a Hermes Desktop source tree. Output is checked in.
 *
 *   node tools/plugin-host-runtime/build.mjs --desktop <src>/apps/desktop --modules <installed>/apps/desktop [--check]
 *
 * --desktop  source tree the SDK is taken from
 * --modules  an apps/desktop directory with its dependencies installed (may be the same tree)
 * --esbuild  path to an esbuild entry file when the module tree has none
 * --check    compare with the checked-in output instead of writing it
 * --stats    print the largest inputs
 */
import fs from 'node:fs'
import { createRequire } from 'node:module'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import { finish } from './finish.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))
const out = path.resolve(here, '../../crates/wings-webview/src/embed/plugin_host_assets')
const arg = name => {
  const at = process.argv.indexOf(`--${name}`)
  return at < 0 ? undefined : process.argv[at + 1]
}
if (!arg('desktop')) {
  console.error('--desktop is required')
  process.exit(2)
}
const desktop = path.resolve(arg('desktop'))
const modules = path.resolve(arg('modules') ?? desktop)
const src = path.join(desktop, 'src')
const shared = path.resolve(desktop, '../shared/src')
const need = createRequire(path.join(modules, 'package.json'))
const esbuild = arg('esbuild') ? need(path.resolve(arg('esbuild'))) : need('esbuild')

/** Desktop modules replaced by a native-backed or inert twin, by path under src/. */
const shim = JSON.parse(fs.readFileSync(path.join(here, 'shims.json'), 'utf8'))
const file = base =>
  ['', '.ts', '.tsx', '/index.ts', '/index.tsx'].map(s => base + s).find(f => fs.existsSync(f) && fs.statSync(f).isFile())
const keyOf = f => path.relative(src, f).replace(/\.tsx?$/, '')

const resolver = {
  name: 'desktop-source',
  setup(build) {
    const pick = (base, whole) => {
      const real = file(base)
      const to = !whole && real && shim[keyOf(real)]
      return to
        ? { path: path.join(here, 'src/shims', to) }
        : real
          ? { path: real }
          : { errors: [{ text: `cannot resolve ${base}` }] }
    }
    build.onResolve({ filter: /^reference:/ }, a => pick(path.join(src, a.path.slice(10)), true))
    build.onResolve({ filter: /^@\// }, a => pick(path.join(src, a.path.slice(2))))
    build.onResolve({ filter: /^@hermes\/shared(\/|$)/ }, a => {
      const sub = a.path.slice('@hermes/shared'.length + 1)
      return { path: file(path.join(shared, sub || 'index')) ?? file(path.join(shared, `${sub}-types`)) }
    })
    build.onResolve({ filter: /^\.\.?(\/|$)/ }, a =>
      a.importer.startsWith(src) ? pick(path.resolve(a.resolveDir, a.path)) : undefined
    )
    build.onResolve({ filter: /^[^./]/ }, a => {
      if (a.pluginData === 'bare' || /^(@\/|@hermes\/|reference:)/.test(a.path)) {
        return
      }
      if (a.path === 'nanostores' && !/\/node_modules\/|shims\/nanostores\.ts$/.test(a.importer)) {
        return { path: path.join(here, 'src/shims/nanostores.ts') }
      }
      const resolveDir = a.importer.includes('/node_modules/') ? a.resolveDir : modules
      return build.resolve(a.path, { kind: a.kind, pluginData: 'bare', resolveDir })
    })
    // One bundled language: the runtime starts in English and the other catalogs are megabytes.
    build.onLoad({ filter: /\/i18n\/(redesign\/)?(ar|de|es|fr|ja|ru|zh|zh-hant)([_-][a-z_-]+)?\.ts$/ }, a => ({
      contents: [...new Set(fs.readFileSync(a.path, 'utf8').match(/(?<=^export const )\w+/gm) ?? [])]
        .map(name => `export const ${name}: any = {}`)
        .join('\n'),
      loader: 'ts'
    }))
  }
}

const result = await esbuild.build({
  entryPoints: { runtime: path.join(here, 'src/main.tsx') },
  bundle: true,
  minify: true,
  format: 'esm',
  target: ['es2022', 'safari16.4'],
  outdir: out,
  write: false,
  metafile: true,
  legalComments: 'none',
  jsx: 'automatic',
  charset: 'utf8',
  define: {
    'import.meta.env': '{}',
    'import.meta.env.DEV': 'false',
    'import.meta.env.PROD': 'true',
    'process.env.NODE_ENV': '"production"'
  },
  loader: { '.png': 'dataurl', '.svg': 'dataurl', '.webp': 'dataurl' },
  plugins: [resolver],
  logLevel: 'warning',
  logLimit: 12
})
if (process.argv.includes('--stats')) {
  const sizes = {}
  const { inputs } = Object.values(result.metafile.outputs).find(o => o.entryPoint)
  for (const [name, input] of Object.entries(inputs)) {
    const pkg = name.match(/.*node_modules\/((?:@[^/]+\/)?[^/]+)/)?.[1] ?? name.replace(/.*\/src\//, '')
    sizes[pkg] = (sizes[pkg] ?? 0) + input.bytesInOutput
  }
  const top = Object.entries(sizes).sort((a, b) => b[1] - a[1])
  console.log(top.slice(0, 60).map(x => x.join(' ')).join('\n'))
}
await finish({ esbuild, check: process.argv.includes('--check'), here, modules, need, out, result, src })
