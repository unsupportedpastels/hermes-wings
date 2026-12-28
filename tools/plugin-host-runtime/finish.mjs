/** Stylesheet, SDK coverage report, and the write-or-compare step of build.mjs. */
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

const importFrom = (need, name) => import(pathToFileURL(need.resolve(name)))

/** Desktop's stylesheet, with utilities generated only for classes the bundled sources mention. */
async function stylesheet({ modules, need, result, src }) {
  const vite = need.resolve('@tailwindcss/vite')
  const { createRequire } = await import('node:module')
  const from = createRequire(fs.realpathSync(vite))
  const { compile, optimize } = await importFrom(from, '@tailwindcss/node')
  const { Scanner } = await importFrom(from, '@tailwindcss/oxide')
  const input = fs
    .readFileSync(path.join(src, 'styles.css'), 'utf8')
    .replace(/^@import '(katex|@vscode|tw-shimmer|\.\/app\/chat)[^\n]*\n/gm, '')
    .replace(/@font-face\s*\{[^}]*\}/g, '')
    .replace(/url\('\.\/assets[^)]*\)/g, 'none')
  const css = `${input}\n@import './app/redesign/tokens/index.css';\n`
  // Imports must lead the file.
  const lines = css.split('\n')
  const imports = lines.filter(l => /^@import /.test(l))
  const body = lines.filter(l => !/^@import /.test(l))
  const compiler = await compile([...imports, ...body].join('\n'), {
    base: src,
    onDependency: () => undefined,
    customCssResolver: async id => (id.startsWith('.') ? undefined : need.resolve(id === 'tailwindcss' ? 'tailwindcss/index.css' : id)),
    customJsResolver: async id => (id.startsWith('.') ? undefined : need.resolve(id))
  })
  const scanner = new Scanner({ sources: [] })
  const files = Object.keys(result.metafile.inputs)
    .map(f => path.resolve(f.replace(/^[a-z-]+:/, '')))
    .filter(f => !f.includes('node_modules') && /\.tsx?$/.test(f) && fs.existsSync(f))
  const candidates = scanner.scanFiles(files.map(f => ({ content: fs.readFileSync(f, 'utf8'), extension: 'tsx' })))
  void modules
  const extra = result.outputFiles.find(f => f.path.endsWith('.css'))?.text ?? ''
  return optimize(`${compiler.build([...new Set(candidates)].sort())}\n${extra}`, { minify: true }).code
}

/** Runtime names Desktop's SDK exports, compared with ours. */
async function coverage({ esbuild, here, src }) {
  const names = async entry => {
    const { metafile } = await esbuild.build({
      entryPoints: [entry],
      bundle: true,
      format: 'esm',
      write: false,
      metafile: true,
      outdir: '/',
      logLevel: 'silent',
      plugins: [
        {
          name: 'names',
          setup: b => b.onResolve({ filter: /.*/ }, a => (a.kind === 'entry-point' || a.path === './areas' ? undefined : { external: true, path: a.path }))
        }
      ]
    })
    return Object.values(metafile.outputs)[0].exports.sort()
  }
  const desktop = await names(path.join(src, 'sdk/index.ts'))
  const wings = new Set(await names(path.join(here, 'src/sdk.ts')))
  return {
    provided: desktop.filter(n => wings.has(n)),
    missing: desktop.filter(n => !wings.has(n)),
    extra: [...wings].filter(n => !desktop.includes(n))
  }
}

/** Every contribution area and `host` member Desktop has, which support.json must describe. */
function desktopSurface(src) {
  const files = fs.readdirSync(src, { recursive: true }).filter(f => /\.tsx?$/.test(f) && !/\.test\./.test(f))
  const areas = files.flatMap(f => {
    const text = fs.readFileSync(path.join(src, f), 'utf8')
    return [...text.matchAll(/export const (\w*AREAS?)\b[^=\n]*= (\{[^}]*\}|'[^']+')/g)]
      .filter(([, name]) => name !== 'ROOM_COMPOSER_AREAS')
      .flatMap(([, , value]) => [...value.replace(/\/\*.*?\*\//gs, '').matchAll(/'([^']+)'/g)].map(m => m[1]))
  })
  const read = file => fs.readFileSync(path.join(src, 'sdk', file), 'utf8')
  const body = read('index.ts').split('export const host = {')[1].split(/^\}/m)[0]
  const host = [...body.matchAll(/^  (\w+)(?=[:,(]|$)/gm)].map(m => m[1])
  const spread = read('profile-backend.ts').match(/profileBackendHost = \{([^}]*)\}/)[1].match(/\w+/g)
  return { areas, host: [...host, ...spread] }
}

function support(ctx) {
  const said = JSON.parse(fs.readFileSync(path.join(ctx.here, 'support.json'), 'utf8'))
  for (const [part, names] of Object.entries(desktopSurface(ctx.src))) {
    const found = new Set(names)
    const wrong = [
      ...[...found].filter(n => !said[part][n]).map(n => `missing ${n}`),
      ...Object.keys(said[part]).filter(n => !found.has(n)).map(n => `unknown ${n}`)
    ]
    if (wrong.length) {
      throw new Error(`support.json, ${part}: ${wrong.join(', ')}`)
    }
  }
  return Object.fromEntries(
    Object.entries(said).map(([part, rows]) => [
      part,
      Object.fromEntries(
        ['works', 'partly', 'no'].map(state => [state, Object.keys(rows).filter(n => rows[n][0] === state).sort()])
      )
    ])
  )
}

export async function finish(ctx) {
  const report = await coverage(ctx)
  if (report.extra.length) {
    throw new Error(`sdk.ts exports names Desktop does not: ${report.extra.join(', ')}`)
  }
  const outputs = {
    [path.join(ctx.out, 'runtime.js')]: ctx.result.outputFiles.find(f => f.path.endsWith('.js')).text,
    [path.join(ctx.out, 'runtime.css')]: await stylesheet(ctx),
    [path.join(ctx.here, 'sdk-coverage.json')]: `${JSON.stringify({ ...support(ctx), provided: report.provided, missing: report.missing }, null, 2)}\n`
  }
  let stale = 0
  for (const [file, text] of Object.entries(outputs)) {
    const same = fs.existsSync(file) && fs.readFileSync(file, 'utf8') === text
    if (!same && ctx.check) {
      stale += 1
    } else if (!same) {
      fs.writeFileSync(file, text)
    }
    console.log(`${same ? 'same   ' : ctx.check ? 'STALE  ' : 'written'} ${path.basename(file)} ${Buffer.byteLength(text)}`)
  }
  console.log(`SDK exports: ${report.provided.length} provided, ${report.missing.length} missing`)
  process.exitCode = stale ? 1 : 0
}
