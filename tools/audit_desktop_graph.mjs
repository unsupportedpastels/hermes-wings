#!/usr/bin/env node
/**
 * Deterministic static TSX/TS/CSS import-graph audit (Gate 2) for Hermes Desktop's
 * 5 native hot-path surfaces: shell, sidebar, transcript, composer, overview.
 *
 * Zero external dependencies (Node >= 20 ESM).
 *
 * Usage:
 *   node tools/audit_desktop_graph.mjs
 *   node tools/audit_desktop_graph.mjs --upstream /path/to/hermes-agent --out docs/audit
 *   node tools/audit_desktop_graph.mjs --diff-base 519585b
 *   node tools/audit_desktop_graph.mjs --include-types --no-barrel-prune
 */

import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = path.resolve(__dirname, '..')
const DEFAULT_UPSTREAM = path.join(os.homedir(), '.hermes', 'hermes-agent')
const DEFAULT_OUT = path.join(REPO_ROOT, 'docs', 'audit')

// ---------------------------------------------------------------------------
// 5 native hot-path surface entrypoints (paths relative to upstream root)
// ---------------------------------------------------------------------------
const SURFACE_NAMES = ['shell', 'sidebar', 'transcript', 'composer', 'overview']

const SURFACE_ENTRYPOINTS = {
  shell: [
    'apps/desktop/src/entry.ts',
    'apps/desktop/src/main.tsx',
    'apps/desktop/src/app/index.tsx',
    'apps/desktop/src/app/contrib/index.ts',
    'apps/desktop/src/app/contrib/controller.tsx',
    'apps/desktop/src/app/contrib/wiring.tsx',
    'apps/desktop/src/app/contrib/surfaces.tsx',
    'apps/desktop/src/app/contrib/shell-frame.tsx',
    'apps/desktop/src/app/contrib/workspace-frame.tsx',
    'apps/desktop/src/app/contrib/simplified-navigation-surface.tsx',
    'apps/desktop/src/app/chat/sidebar/simplified-global-nav.tsx',
    'apps/desktop/src/app/shell/titlebar-controls.tsx',
    'apps/desktop/src/app/shell/window-controls.tsx',
    'apps/desktop/src/app/shell/statusbar-controls.tsx',
    'apps/desktop/src/app/redesign/portal-status-bar.tsx',
    'apps/desktop/src/app/redesign/portal-conversation-header.tsx',
    'apps/desktop/src/app/redesign/portal-settings-menu.tsx',
    'apps/desktop/src/app/redesign/portal-update-row.tsx',
    'apps/desktop/src/app/command-palette/index.tsx',
    'apps/desktop/src/components/notifications.tsx',
    'apps/desktop/src/components/pane-shell/index.ts',
    'apps/desktop/src/components/pane-shell/tree/renderer/index.tsx',
    'apps/desktop/src/app/redesign/portal-stylesheets.ts',
    'apps/desktop/src/app/redesign/tokens/index.css',
    'apps/desktop/src/styles.css'
  ],
  sidebar: [
    'apps/desktop/src/app/chat/sidebar/portal/portal-sidebar.tsx',
    'apps/desktop/src/app/chat/sidebar/simplified-new-session.tsx',
    'apps/desktop/src/app/chat/sidebar/simplified-pinned-sessions.tsx',
    'apps/desktop/src/app/chat/sidebar/portal/portal-group-chats.tsx',
    'apps/desktop/src/app/chat/sidebar/simplified-agent-list.tsx',
    'apps/desktop/src/app/chat/sidebar/portal/portal-agent-groups.tsx',
    'apps/desktop/src/app/chat/sidebar/portal/portal-agent-projects.tsx',
    'apps/desktop/src/app/chat/sidebar/simplified-session-list.tsx',
    'apps/desktop/src/app/chat/sidebar/session-actions-menu.tsx',
    'apps/desktop/src/app/chat/sidebar/portal/portal-agent-menu.tsx',
    'apps/desktop/src/app/chat/sidebar/portal/portal-filter-menu.tsx'
  ],
  transcript: [
    'apps/desktop/src/app/chat/index.tsx',
    'apps/desktop/src/app/chat/session-tile.tsx',
    'apps/desktop/src/components/assistant-ui/thread/index.tsx',
    'apps/desktop/src/components/assistant-ui/markdown-text.tsx',
    'apps/desktop/src/components/assistant-ui/github-pr-link.tsx',
    'apps/desktop/src/components/assistant-ui/linear-issue-link.tsx',
    'apps/desktop/src/components/assistant-ui/inline-preview-directive.tsx',
    'apps/desktop/src/components/chat/zoomable-image.tsx',
    'apps/desktop/src/app/chat/scroll-to-bottom-button.tsx'
  ],
  composer: [
    'apps/desktop/src/app/chat/composer/index.tsx',
    'apps/desktop/src/app/chat/composer/portal/portal-composer.tsx',
    'apps/desktop/src/app/chat/composer/portal/portal-composer-host.tsx',
    'apps/desktop/src/app/chat/composer/attachments.tsx',
    'apps/desktop/src/app/chat/composer/model-pill.tsx',
    'apps/desktop/src/app/chat/composer/reasoning-pill.tsx',
    'apps/desktop/src/app/shell/model-menu-panel.tsx',
    'apps/desktop/src/app/shell/reasoning-menu-panel.tsx',
    'apps/desktop/src/app/model-picker-overlay.tsx',
    'apps/desktop/src/app/redesign/composer-surface-backing.tsx',
    'apps/desktop/src/app/redesign/portal-composer.css',
    'apps/desktop/src/app/redesign/portal-floating.css'
  ],
  overview: [
    'apps/desktop/src/app/redesign/overview-pane.tsx',
    'apps/desktop/src/app/redesign/overview-pane.css',
    'apps/desktop/src/app/redesign/overview-status.ts',
    'apps/desktop/src/app/chat/items/use-chat-items.ts',
    'apps/desktop/src/app/chat/items/chat-items-pane.tsx',
    'apps/desktop/src/app/chat/sidebar/portal/portal-agent-screen.tsx'
  ]
}

// Root mount gates: when walking surface S, stop at another surface's root mount so
// shell doesn't swallow the entire sidebar/transcript/composer/overview UI subtrees.
// Shared leaf hooks, stores, libs, and UI primitives are NOT gated, so they naturally
// receive every surface tag that reaches them.
const SURFACE_ROOT_GATES = new Map([
  ['apps/desktop/src/app/chat/sidebar/portal/portal-sidebar.tsx', 'sidebar'],
  ['apps/desktop/src/app/chat/index.tsx', 'transcript'],
  ['apps/desktop/src/app/chat/session-tile.tsx', 'transcript'],
  ['apps/desktop/src/components/assistant-ui/thread/index.tsx', 'transcript'],
  ['apps/desktop/src/app/chat/composer/index.tsx', 'composer'],
  ['apps/desktop/src/app/chat/composer/portal/portal-composer.tsx', 'composer'],
  ['apps/desktop/src/app/shell/model-menu-panel.tsx', 'composer'],
  ['apps/desktop/src/app/shell/reasoning-menu-panel.tsx', 'composer'],
  ['apps/desktop/src/app/model-picker-overlay.tsx', 'composer'],
  ['apps/desktop/src/app/redesign/overview-pane.tsx', 'overview'],
  ['apps/desktop/src/app/chat/items/chat-items-pane.tsx', 'overview']
])

// ---------------------------------------------------------------------------
// Explicit secondary-route / webview-owned / legacy-fallback boundary allowlist
// The walker stops here and records the node as mapping_status: "webview-owned".
// ---------------------------------------------------------------------------
const WEBVIEW_BOUNDARIES = new Map([
  // Settings / Account / Billing / Local Models / Agent Settings
  ['apps/desktop/src/app/settings/index.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/settings/plugin-install-modal.tsx', 'secondary-route:plugins'],
  ['apps/desktop/src/app/settings/appearance-contrib.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/settings/browser-real-profile-panel.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/settings/toolset-config-panel.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/agent-settings/entry.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/agent-settings/index.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/agent-settings/overview-queries.ts', 'secondary-route:settings'],
  ['apps/desktop/src/app/agent-settings/new-agent-dialog.tsx', 'secondary-route:agents'],
  ['apps/desktop/src/app/agent-settings/agent-dialogs.tsx', 'secondary-route:agents'],
  ['apps/desktop/src/app/command-center/index.tsx', 'secondary-route:command-center'],
  ['apps/desktop/src/app/profiles/index.tsx', 'secondary-route:agents'],
  ['apps/desktop/src/app/agents/index.tsx', 'secondary-route:agents'],
  ['apps/desktop/src/app/model-visibility-overlay.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/components/model-visibility-dialog.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/components/free-tier/sign-in-dialog.tsx', 'secondary-route:account-billing'],
  ['apps/desktop/src/components/billing-banner.tsx', 'secondary-route:account-billing'],

  // Marketplace / Connectors / MCP / Plugins / Messaging / Webhooks / Starmap
  ['apps/desktop/src/app/capabilities/index.tsx', 'secondary-route:marketplace-connectors'],
  ['apps/desktop/src/app/capabilities/prefetch.ts', 'secondary-route:marketplace-connectors'],
  ['apps/desktop/src/app/capabilities/connectors/connectors-tab.tsx', 'secondary-route:connectors-mcp'],
  ['apps/desktop/src/app/messaging/index.tsx', 'secondary-route:connectors-messaging'],
  ['apps/desktop/src/app/webhooks/index.tsx', 'secondary-route:connectors-webhooks'],
  ['apps/desktop/src/app/starmap/index.tsx', 'secondary-route:starmap'],
  ['apps/desktop/src/app/contrib/mcp-install-deeplink-dialog.tsx', 'secondary-route:connectors-mcp'],
  ['apps/desktop/src/app/command-palette/marketplace-theme-page.tsx', 'secondary-route:marketplace-connectors'],
  ['apps/desktop/src/plugins/kanban/plugin.tsx', 'secondary-route:kanban'],
  ['apps/desktop/src/plugins/radio/plugin.js', 'secondary-route:plugins'],
  ['apps/desktop/src/plugins/hello-runtime/plugin.runtime.js', 'secondary-route:plugins'],
  ['apps/desktop/src/plugins/hermes-bots/plugin.tsx', 'secondary-route:plugins'],
  ['apps/desktop/src/contrib/runtime-loader.ts', 'secondary-route:plugins'],

  // Onboarding / Install / Updates / Diagnostics / Pets
  ['apps/desktop/src/components/onboarding/index.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/onboarding/onboarding-end.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/onboarding/first-run/assembly.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/onboarding/first-run/intro-copy.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/desktop-install-overlay.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/shared-metrics/consent-dialog.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/boot-failure-overlay.tsx', 'secondary-route:onboarding'],
  ['apps/desktop/src/components/send-diagnostics-dialog.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/updates-overlay.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/pet-generate/pet-generate-overlay.tsx', 'secondary-route:plugins'],
  ['apps/desktop/src/components/pet/floating-pet.tsx', 'secondary-route:plugins'],
  ['apps/desktop/src/app/command-palette/pet-palette-page.tsx', 'secondary-route:plugins'],

  // Inbox / Routines / Library / Session Import / Design System
  ['apps/desktop/src/app/inbox/index.tsx', 'secondary-route:inbox'],
  ['apps/desktop/src/app/cron/index.tsx', 'secondary-route:routines'],
  ['apps/desktop/src/app/artifacts/index.tsx', 'secondary-route:library'],
  ['apps/desktop/src/app/session-import/index.tsx', 'secondary-route:settings'],
  ['apps/desktop/src/app/redesign/design-system/index.tsx', 'secondary-route:design-system'],

  // Secondary tool panes (Terminal, Files, Review, Preview)
  ['apps/desktop/src/app/right-sidebar/terminal/chrome.tsx', 'secondary-route:terminal'],
  ['apps/desktop/src/app/right-sidebar/terminal/persistent.tsx', 'secondary-route:terminal'],
  ['apps/desktop/src/app/right-sidebar/terminal/terminal-font.ts', 'secondary-route:terminal'],
  ['apps/desktop/src/app/right-sidebar/terminal/terminals.ts', 'secondary-route:terminal'],
  ['apps/desktop/src/app/right-sidebar/index.tsx', 'secondary-route:files'],
  ['apps/desktop/src/app/right-sidebar/files/remote-picker.tsx', 'secondary-route:files'],
  ['apps/desktop/src/app/right-sidebar/file-actions.tsx', 'secondary-route:files'],
  ['apps/desktop/src/app/right-sidebar/review/index.tsx', 'secondary-route:review'],
  ['apps/desktop/src/app/chat/right-rail/preview-pane.tsx', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview.tsx', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview-act.ts', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview-popout-bridge.ts', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview-reader.ts', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview-script-runner.ts', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview-tour.ts', 'secondary-route:preview'],
  ['apps/desktop/src/app/chat/right-rail/preview-vault.ts', 'secondary-route:preview'],

  // Auxiliary windows & Classic shell fallbacks
  ['apps/desktop/src/app/hud/hud-shell.tsx', 'auxiliary-window:hud'],
  ['apps/desktop/src/app/hud/handoff.ts', 'auxiliary-window:hud'],
  ['apps/desktop/src/app/chat/browser-popout-shell.tsx', 'auxiliary-window:browser'],
  ['apps/desktop/src/app/pet-overlay/overlay-root.tsx', 'auxiliary-window:pet-overlay'],
  ['apps/desktop/src/app/quick-entry/quick-entry-root.tsx', 'auxiliary-window:quick-entry'],
  ['apps/desktop/src/app/wake-indicator/wake-indicator-root.tsx', 'auxiliary-window:wake-indicator'],
  ['apps/desktop/src/app/chat/sidebar/index.tsx', 'legacy-fallback:classic-sidebar'],
  ['apps/desktop/src/app/chat/composer/portal/classic-composer-body.tsx', 'legacy-fallback:classic-composer']
])

// Bundled plugins discovered dynamically via import.meta.glob in src/contrib/plugins.ts
const GLOB_PLUGIN_BOUNDARIES = [
  'apps/desktop/src/plugins/hello-runtime/plugin.runtime.js',
  'apps/desktop/src/plugins/hermes-bots/plugin.tsx',
  'apps/desktop/src/plugins/kanban/plugin.tsx',
  'apps/desktop/src/plugins/radio/plugin.js'
]

// Pure compatibility barrels whose `export *` we prune to imported symbol owners
// so importing `{ hermesApi }` doesn't drag every secondary REST client into a surface.
const SYMBOL_PRUNED_BARRELS = new Set([
  'apps/desktop/src/hermes.ts',
  'apps/shared/src/index.ts'
])

const EXCLUDED_PATH_RE =
  /(?:^|\/)(?:__tests__|__fixtures__|e2e|dist|dist-webapp|node_modules)\/|\.(?:test|test-d|spec|stories|story|fixture)\.[^/]+$/

const RESOLVE_EXTS = ['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs', '.css', '.json', '.svg']
const SOURCE_EXTS = new Set(['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs'])
const ICON_PACKAGES = new Set([
  'lucide-react',
  '@tabler/icons-react',
  '@vscode/codicons',
  '@icons-pack/react-simple-icons',
  'pixelarticons'
])

// Generated / schema / localization files skipped during RPC & HTTP literal scanning
const SKIP_PROTOCOL_SCAN = new Set([
  'apps/shared/src/gateway-contract.generated.ts',
  'apps/shared/src/gateway-contract.openrpc.json'
])
const SKIP_PROTOCOL_RE = /^apps\/desktop\/src\/i18n\//

// Non-RPC dot-separated prefixes (storage keys, keybinds, telemetry, CSS/DOM, etc.)
const NON_RPC_PREFIXES = new Set([
  'hermes',
  'view',
  'composer',
  'ia',
  'sidebar',
  'layout',
  'keybinds',
  'zones',
  'strip',
  'console',
  'window',
  'document',
  'object',
  'array',
  'error',
  'import',
  'meta',
  'data',
  'aria',
  'text',
  'node',
  'react',
  'radix',
  'vite',
  'tauri',
  'electron',
  'webkit',
  'moz',
  'application',
  'image',
  'audio',
  'video',
  'multipart',
  'font',
  'model-options'
])

// ---------------------------------------------------------------------------
// CLI argument parsing
// ---------------------------------------------------------------------------
function parseArgs(argv) {
  const opts = {
    upstream: DEFAULT_UPSTREAM,
    ref: null,
    outDir: DEFAULT_OUT,
    diffBase: null,
    includeTypes: false,
    barrelPrune: true
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--upstream' && argv[i + 1]) {
      opts.upstream = path.resolve(argv[++i])
    } else if (arg === '--ref' && argv[i + 1]) {
      opts.ref = argv[++i]
    } else if (arg === '--out' && argv[i + 1]) {
      opts.outDir = path.resolve(argv[++i])
    } else if (arg === '--diff-base' && argv[i + 1]) {
      opts.diffBase = argv[++i]
    } else if (arg === '--include-types') {
      opts.includeTypes = true
    } else if (arg === '--no-barrel-prune') {
      opts.barrelPrune = false
    } else if (arg === '--help' || arg === '-h') {
      console.log(
        'Usage: node tools/audit_desktop_graph.mjs [--upstream DIR] [--ref COMMIT] [--out DIR] [--diff-base COMMIT] [--include-types] [--no-barrel-prune]'
      )
      process.exit(0)
    } else {
      throw new Error(`Unknown argument: ${arg}`)
    }
  }
  return opts
}

// ---------------------------------------------------------------------------
// Comment stripping (preserves string literals and line count)
// ---------------------------------------------------------------------------
function stripComments(code, isCss) {
  let out = ''
  let i = 0
  const n = code.length
  while (i < n) {
    const ch = code[i]
    const next = code[i + 1]
    if (ch === "'" || ch === '"' || (!isCss && ch === '`')) {
      const quote = ch
      out += ch
      i += 1
      while (i < n) {
        const c = code[i]
        if (c === '\\') {
          out += c + (code[i + 1] ?? '')
          i += 2
          continue
        }
        out += c
        i += 1
        if (c === quote) break
      }
      continue
    }
    if (!isCss && ch === '/' && next === '/') {
      i += 2
      while (i < n && code[i] !== '\n') i += 1
      continue
    }
    if (ch === '/' && next === '*') {
      i += 2
      while (i < n && !(code[i] === '*' && code[i + 1] === '/')) {
        if (code[i] === '\n') out += '\n'
        i += 1
      }
      i += 2
      continue
    }
    out += ch
    i += 1
  }
  return out
}

// ---------------------------------------------------------------------------
// Path resolution
// ---------------------------------------------------------------------------
function toRel(upstream, absPath) {
  return path.relative(upstream, absPath).split(path.sep).join('/')
}

function tryResolveFile(basePath) {
  const tryOne = p => {
    try {
      const st = fs.statSync(p)
      return st.isFile() ? p : null
    } catch {
      return null
    }
  }

  // Exact match
  const exact = tryOne(basePath)
  if (exact) return exact

  // Extension swap for TS ESM `.js` -> `.ts`/`.tsx`
  if (/\.(?:mjs|cjs|js|jsx)$/.test(basePath)) {
    const stem = basePath.replace(/\.(?:mjs|cjs|js|jsx)$/, '')
    for (const ext of ['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs']) {
      const hit = tryOne(stem + ext)
      if (hit) return hit
    }
  }

  // Append extensions
  for (const ext of RESOLVE_EXTS) {
    const hit = tryOne(basePath + ext)
    if (hit) return hit
  }

  // Directory index
  try {
    if (fs.statSync(basePath).isDirectory()) {
      for (const ext of ['.ts', '.tsx', '.mts', '.js', '.jsx', '.mjs', '.css', '.json']) {
        const hit = tryOne(path.join(basePath, `index${ext}`))
        if (hit) return hit
      }
    }
  } catch {
    // ignore
  }

  return null
}

function createResolver(upstream) {
  const desktopSrc = path.join(upstream, 'apps', 'desktop', 'src')
  const sharedSrc = path.join(upstream, 'apps', 'shared', 'src')

  const exactAliases = new Map([
    ['@/debug/dev-only', path.join(desktopSrc, 'debug', 'dev-only.noop.ts')],
    ['@hermes/plugin-sdk', path.join(desktopSrc, 'sdk', 'index.ts')],
    ['@hermes/shared/ansi', path.join(sharedSrc, 'ansi.ts')],
    ['@hermes/shared/billing', path.join(sharedSrc, 'billing-types.ts')],
    ['@hermes/shared/color', path.join(sharedSrc, 'color.ts')],
    ['@hermes/shared/i18n', path.join(sharedSrc, 'i18n.ts')],
    ['@hermes/shared/translucency', path.join(sharedSrc, 'translucency.ts')],
    ['@hermes/shared', path.join(sharedSrc, 'index.ts')]
  ])

  const cache = new Map()

  return function resolveSpecifier(fromRel, rawSpec) {
    const cleanSpec = rawSpec.split(/[?#]/)[0]
    if (!cleanSpec || cleanSpec.startsWith('http://') || cleanSpec.startsWith('https://') || cleanSpec.startsWith('data:')) {
      return { kind: 'external', specifier: cleanSpec }
    }
    const key = `${fromRel}\0${cleanSpec}`
    if (cache.has(key)) return cache.get(key)

    let targetAbs = null
    if (exactAliases.has(cleanSpec)) {
      targetAbs = tryResolveFile(exactAliases.get(cleanSpec))
    } else if (cleanSpec.startsWith('@/')) {
      targetAbs = tryResolveFile(path.join(desktopSrc, cleanSpec.slice(2)))
    } else if (cleanSpec.startsWith('@hermes/shared/')) {
      targetAbs = tryResolveFile(path.join(sharedSrc, cleanSpec.slice('@hermes/shared/'.length)))
    } else if (cleanSpec.startsWith('.')) {
      const fromDir = path.dirname(path.join(upstream, fromRel))
      targetAbs = tryResolveFile(path.resolve(fromDir, cleanSpec))
    } else {
      const res = { kind: 'external', specifier: cleanSpec }
      cache.set(key, res)
      return res
    }

    const res = targetAbs
      ? { kind: 'local', rel: toRel(upstream, targetAbs), specifier: cleanSpec }
      : { kind: 'unresolved', specifier: cleanSpec }
    cache.set(key, res)
    return res
  }
}

// ---------------------------------------------------------------------------
// Import / export parser (static + dynamic + CSS @import)
// ---------------------------------------------------------------------------
function parseNamedList(inner) {
  const names = []
  let hasValue = false
  let hasTypeOnly = false
  for (const rawPart of inner.split(',')) {
    const part = rawPart.trim()
    if (!part) continue
    if (/^type\s+/.test(part)) {
      hasTypeOnly = true
      const m = part.replace(/^type\s+/, '').match(/^([A-Za-z_$][\w$]*)/)
      if (m) names.push({ name: m[1], isType: true })
    } else {
      hasValue = true
      const m = part.match(/^([A-Za-z_$][\w$]*)/)
      if (m) names.push({ name: m[1], isType: false })
    }
  }
  return { names, hasValue, hasTypeOnly }
}

function extractCssImports(stripped) {
  const edges = []
  const re = /@import\s+(?:url\(\s*)?['"]([^'"]+)['"]\s*\)?[^;]*;/g
  let m
  while ((m = re.exec(stripped)) !== null) {
    edges.push({ kind: 'css-import', specifier: m[1], isTypeOnly: false, symbols: null, isStar: true })
  }
  return edges
}

function extractJsImports(stripped) {
  const edges = []

  // 1. import ... from '...' (handles multiline clauses and semicolon-less style)
  const importFromRe =
    /(?:^|[;{}])[ \t]*import[ \t]+(type[ \t]+)?([\s\S]*?)[ \t\r\n]+from[ \t\r\n]*['"]([^'"]+)['"]/gm
  let m
  while ((m = importFromRe.exec(stripped)) !== null) {
    const stmtType = Boolean(m[1])
    const clause = m[2].trim()
    const specifier = m[3]
    // Guard against matching across statements (e.g., stray "import" in text)
    if (clause.includes(';')) continue

    let isStar = false
    const symbols = []
    let hasValue = !stmtType

    const braceMatch = clause.match(/\{([\s\S]*?)\}/)
    const starMatch = clause.match(/\*\s+as\s+([A-Za-z_$][\w$]*)/)
    const defaultPart = clause
      .replace(/\{[\s\S]*?\}/, '')
      .replace(/\*\s+as\s+[A-Za-z_$][\w$]*/, '')
      .replace(/,/g, '')
      .trim()

    if (starMatch) {
      isStar = true
    }
    if (defaultPart && /^[A-Za-z_$][\w$]*$/.test(defaultPart)) {
      symbols.push('default')
    }
    if (braceMatch) {
      const parsed = parseNamedList(braceMatch[1])
      for (const item of parsed.names) {
        if (!stmtType && !item.isType) symbols.push(item.name)
      }
      if (!stmtType && !defaultPart && !starMatch && !parsed.hasValue && parsed.hasTypeOnly) {
        hasValue = false
      }
    }

    edges.push({
      kind: 'import',
      specifier,
      isTypeOnly: !hasValue,
      symbols: symbols.length ? symbols : null,
      isStar
    })
  }

  // 2. Side-effect import '...'
  const sideEffectRe = /(?:^|[;{}])[ \t]*import[ \t]*['"]([^'"]+)['"]/gm
  while ((m = sideEffectRe.exec(stripped)) !== null) {
    edges.push({ kind: 'side-effect', specifier: m[1], isTypeOnly: false, symbols: null, isStar: false })
  }

  // 3. export { ... } from '...' and export * [as X] from '...'
  const exportFromRe =
    /(?:^|[;{}])[ \t]*export[ \t]+(type[ \t]+)?(\*(?:[ \t]+as[ \t]+[A-Za-z_$][\w$]*)?|\{[\s\S]*?\})[ \t\r\n]+from[ \t\r\n]*['"]([^'"]+)['"]/gm
  while ((m = exportFromRe.exec(stripped)) !== null) {
    const stmtType = Boolean(m[1])
    const clause = m[2].trim()
    const specifier = m[3]
    if (clause.includes(';')) continue

    const isStar = clause.startsWith('*')
    let hasValue = !stmtType
    const symbols = []
    if (!isStar) {
      const inner = clause.slice(1, -1)
      const parsed = parseNamedList(inner)
      for (const item of parsed.names) {
        if (!stmtType && !item.isType) symbols.push(item.name)
      }
      if (!stmtType && !parsed.hasValue && parsed.hasTypeOnly) {
        hasValue = false
      }
    }
    edges.push({
      kind: 'export-from',
      specifier,
      isTypeOnly: !hasValue,
      symbols: symbols.length ? symbols : null,
      isStar
    })
  }

  // 4. Dynamic import('...')
  const dynRe = /\bimport\s*\(\s*['"]([^'"]+)['"]\s*\)/g
  while ((m = dynRe.exec(stripped)) !== null) {
    edges.push({ kind: 'dynamic-import', specifier: m[1], isTypeOnly: false, symbols: null, isStar: true })
  }

  return edges
}

// ---------------------------------------------------------------------------
// Export index for symbol-pruned barrel files
// ---------------------------------------------------------------------------
function extractExportedNames(stripped) {
  const names = new Set()
  const declRe = /\bexport\s+(?:async\s+)?(?:function|const|let|var|class|enum)\s+([A-Za-z_$][\w$]*)/g
  let m
  while ((m = declRe.exec(stripped)) !== null) names.add(m[1])

  const typeRe = /\bexport\s+(?:type|interface)\s+([A-Za-z_$][\w$]*)/g
  while ((m = typeRe.exec(stripped)) !== null) names.add(m[1])

  const listRe = /\bexport\s+(?:type\s+)?\{([\s\S]*?)\}(?:\s*from\s*['"][^'"]+['"])?/g
  while ((m = listRe.exec(stripped)) !== null) {
    for (const part of m[1].split(',')) {
      const trimmed = part.trim().replace(/^type\s+/, '')
      if (!trimmed) continue
      const asMatch = trimmed.match(/^[A-Za-z_$][\w$]*\s+as\s+([A-Za-z_$][\w$]*)$/)
      if (asMatch) names.add(asMatch[1])
      else {
        const plain = trimmed.match(/^([A-Za-z_$][\w$]*)$/)
        if (plain) names.add(plain[1])
      }
    }
  }
  if (/\bexport\s+default\b/.test(stripped)) names.add('default')
  return names
}

function buildBarrelExportMap(upstream, barrelRel, resolveSpecifier, readStripped) {
  const map = new Map() // exportedName -> targetRel
  const stripped = readStripped(barrelRel)
  const edges = extractJsImports(stripped)
  for (const edge of edges) {
    if (edge.kind !== 'export-from' || edge.isTypeOnly) continue
    const resolved = resolveSpecifier(barrelRel, edge.specifier)
    if (resolved.kind !== 'local') continue
    if (edge.isStar) {
      const childStripped = readStripped(resolved.rel)
      for (const name of extractExportedNames(childStripped)) {
        if (!map.has(name)) map.set(name, resolved.rel)
      }
    } else if (edge.symbols) {
      for (const name of edge.symbols) {
        if (!map.has(name)) map.set(name, resolved.rel)
      }
    }
  }
  return map
}

// ---------------------------------------------------------------------------
// Icon, RPC, and HTTP extraction
// ---------------------------------------------------------------------------
function iconPackageOf(specifier) {
  if (ICON_PACKAGES.has(specifier)) return specifier
  if (specifier.startsWith('@vscode/codicons/')) return '@vscode/codicons'
  if (specifier.startsWith('pixelarticons/')) return 'pixelarticons'
  if (specifier.startsWith('lucide-react/')) return 'lucide-react'
  if (specifier.startsWith('@tabler/icons-react/')) return '@tabler/icons-react'
  return null
}

function extractIcons(rel, stripped, edges, resolveSpecifier) {
  const icons = [] // { package, name, kind }
  const seen = new Set()
  const add = (pkg, name, kind) => {
    const k = `${pkg}\0${name}\0${kind}`
    if (!seen.has(k)) {
      seen.add(k)
      icons.push({ package: pkg, name, kind })
    }
  }

  for (const edge of edges) {
    if (edge.isTypeOnly) continue
    const pkg = iconPackageOf(edge.specifier)
    if (pkg) {
      if (edge.symbols && edge.symbols.length > 0) {
        for (const sym of edge.symbols) add(pkg, sym, 'package-import')
      } else {
        add(pkg, edge.specifier, 'package-import')
      }
      continue
    }
    const clean = edge.specifier.split(/[?#]/)[0]
    if (clean.endsWith('.svg')) {
      const res = resolveSpecifier(rel, edge.specifier)
      add('local-svg', res.kind === 'local' ? res.rel : clean, 'svg-import')
      continue
    }
    if (clean === '@/lib/icons' || clean.endsWith('/lib/icons')) {
      for (const sym of edge.symbols ?? []) {
        if (sym !== 'iconSize' && sym !== 'IconComponent' && sym !== 'IconSize') {
          add('@/lib/icons', sym, 'alias-import')
        }
      }
    }
  }

  // Also record CSS @import of @vscode/codicons/dist/codicon.css (handled above) and
  // JSX/helper Codicon & PixelIcon literal references for exact coverage.
  const codiconNames = new Set()
  const pixelIconNames = new Set()
  if (SOURCE_EXTS.has(path.extname(rel))) {
    const codiconJsxRe = /<Codicon\b[^>]*\bname\s*=\s*['"]([a-z0-9-]+)['"]/g
    let m
    while ((m = codiconJsxRe.exec(stripped)) !== null) codiconNames.add(m[1])
    const codiconFnRe = /\bcodiconIcon\s*\(\s*['"]([a-z0-9-]+)['"]\s*\)/g
    while ((m = codiconFnRe.exec(stripped)) !== null) codiconNames.add(m[1])

    const pixelJsxRe = /<PixelIcon\b[^>]*\bname\s*=\s*['"]([a-z0-9-]+)['"]/g
    while ((m = pixelJsxRe.exec(stripped)) !== null) pixelIconNames.add(m[1])
  }

  return {
    icons: icons.sort((a, b) => a.package.localeCompare(b.package) || a.name.localeCompare(b.name)),
    codicon_names: [...codiconNames].sort(),
    pixel_icon_names: [...pixelIconNames].sort()
  }
}

function normalizeHttpPath(raw) {
  // Replace `${...}` query-only suffixes like `${ownerQuery}` or `${qs}` or `${org ? ... : ''}`
  const withoutQueryExpr = raw.replace(/\$\{[^}]*(?:query|qs|\?.*=|\bsuffix\b)[^}]*\}/gi, '')
  const withoutQuery = withoutQueryExpr.split(/[?#]/)[0]
  return (
    withoutQuery
      .replace(/\$\{[^}]*\}/g, '{param}')
      .replace(/\/+/g, '/')
      .replace(/\/+$/, '') || '/api'
  )
}

function extractProtocols(rel, stripped, openRpcMethods) {
  if (SKIP_PROTOCOL_SCAN.has(rel) || SKIP_PROTOCOL_RE.test(rel) || !SOURCE_EXTS.has(path.extname(rel))) {
    return { rpc_methods: [], http_endpoints: [] }
  }

  const rpc = new Set()
  const http = new Set()

  // 1. Explicit RPC invocation patterns (exclude event listeners `onEvent`/`emitGatewayEvent`)
  const rpcCallRe =
    /\b(?:request|requestGateway|requestProfile|requestForSessionProfile|requestGatewayForAgent|displayRequest|sendRequest|gatewayRequest|rpcRequest|callMethod)\s*(?:<[^>()]*>)?\s*\(\s*(?:(?:[A-Za-z_$][\w$.]*|'[^']*'|"[^"]*")\s*,\s*)?['"]([a-z][a-z0-9_]*\.[a-z][a-z0-9_.]*[a-z0-9_])['"]/g
  let m
  while ((m = rpcCallRe.exec(stripped)) !== null) {
    const candidate = m[1]
    const prefix = candidate.split('.')[0]
    if (!NON_RPC_PREFIXES.has(prefix) && !/\.(?:ts|tsx|js|jsx|css|json|svg|png|html|md|py)$/.test(candidate)) {
      rpc.add(candidate)
    }
  }

  // 2. String & template literals: OpenRPC method names and `/api/...` HTTP/WS endpoints.
  //    Ignore relative/alias module specifiers (`./api/...`, `@/api/...`).
  const strLiteralRe = /(['"`])((?:\\.|(?!\1)[^\\\n]){3,240})\1/g
  while ((m = strLiteralRe.exec(stripped)) !== null) {
    const lit = m[2]
    if (openRpcMethods.has(lit)) {
      rpc.add(lit)
      continue
    }
    if (lit.startsWith('./api/') || lit.startsWith('../api/') || lit.startsWith('@/api/')) continue
    const apiMatch = lit.match(
      /^(?:https?:\/\/[^/\s]+|wss?:\/\/[^/\s]+|\$\{[^}]+\})?(\/api\/(?:\$\{[^}]*\}|[A-Za-z0-9_./:-])+)/
    )
    if (apiMatch) {
      const normalized = normalizeHttpPath(apiMatch[1]).replace(/[),.;:]+$/, '')
      if (/^\/api\/[A-Za-z0-9_{}-]/.test(normalized) && !normalized.includes('..') && !/\{param\}$/.test(normalized.replace(/\/\{param\}$/, ''))) {
        http.add(normalized)
      }
    }
  }

  return {
    rpc_methods: [...rpc].sort(),
    http_endpoints: [...http].sort()
  }
}

function loadOpenRpcMethods(upstream) {
  const openRpcPath = path.join(upstream, 'apps', 'shared', 'src', 'gateway-contract.openrpc.json')
  try {
    const raw = JSON.parse(fs.readFileSync(openRpcPath, 'utf8'))
    return new Set((raw.methods ?? []).map(m => m.name).filter(Boolean))
  } catch {
    return new Set()
  }
}

function countLoc(content) {
  if (!content) return 0
  const lines = content.split('\n')
  return content.endsWith('\n') ? lines.length - 1 : lines.length
}

function gitInfo(gitRepo, ref) {
  const run = args => {
    try {
      return execFileSync('git', ['-C', gitRepo, ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim()
    } catch {
      return null
    }
  }
  const target = ref || 'HEAD'
  return {
    audited_ref: ref || 'HEAD (working tree)',
    audited_sha: run(['rev-parse', target]),
    audited_short: run(['rev-parse', '--short', target]),
    upstream_head_sha: run(['rev-parse', 'HEAD']),
    upstream_head_short: run(['rev-parse', '--short', 'HEAD']),
    desktop_last_commit: run(['log', '-n', '1', '--format=%h %s', target, '--', 'apps/desktop', 'apps/shared']),
    desktop_last_sha: run(['log', '-n', '1', '--format=%H', target, '--', 'apps/desktop', 'apps/shared']),
    dirty_desktop: ref ? false : Boolean(run(['status', '--short', '--', 'apps/desktop', 'apps/shared']))
  }
}

function gitDiffFiles(gitRepo, base, targetRef) {
  const target = targetRef || 'HEAD'
  const out = execFileSync('git', ['-C', gitRepo, 'diff', '--name-only', `${base}..${target}`, '--', 'apps/desktop', 'apps/shared'], {
    encoding: 'utf8'
  }).trim()
  return out ? out.split('\n').filter(Boolean).sort() : []
}

function exportRefToTemp(gitRepo, ref) {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'wings-audit-ref-'))
  const tarBuf = execFileSync('git', ['-C', gitRepo, 'archive', '--format=tar', ref, 'apps/desktop', 'apps/shared'], {
    maxBuffer: 512 * 1024 * 1024
  })
  execFileSync('tar', ['-x', '-C', tmpDir], { input: tarBuf })
  return tmpDir
}

// ---------------------------------------------------------------------------
// Main graph walk
// ---------------------------------------------------------------------------
function main() {
  const opts = parseArgs(process.argv.slice(2))
  const gitRepo = opts.upstream
  let tmpDir = null
  if (opts.ref) {
    tmpDir = exportRefToTemp(gitRepo, opts.ref)
    opts.upstream = tmpDir
  }
  try {
    runAudit(opts, gitRepo)
  } finally {
    if (tmpDir) {
      fs.rmSync(tmpDir, { recursive: true, force: true })
    }
  }
}

function runAudit(opts, gitRepo) {
  const resolveSpecifier = createResolver(opts.upstream)
  const openRpcMethods = loadOpenRpcMethods(opts.upstream)

  const rawCache = new Map()
  const strippedCache = new Map()
  const readRaw = rel => {
    if (!rawCache.has(rel)) {
      rawCache.set(rel, fs.readFileSync(path.join(opts.upstream, rel), 'utf8'))
    }
    return rawCache.get(rel)
  }
  const readStripped = rel => {
    if (!strippedCache.has(rel)) {
      const isCss = rel.endsWith('.css')
      const ext = path.extname(rel)
      const raw = readRaw(rel)
      strippedCache.set(rel, isCss || SOURCE_EXTS.has(ext) ? stripComments(raw, isCss) : '')
    }
    return strippedCache.get(rel)
  }

  // Verify entrypoints exist
  const missingEntrypoints = []
  for (const surface of SURFACE_NAMES) {
    for (const rel of SURFACE_ENTRYPOINTS[surface]) {
      if (!fs.existsSync(path.join(opts.upstream, rel))) {
        missingEntrypoints.push({ surface, rel })
      }
    }
  }
  if (missingEntrypoints.length > 0) {
    console.error('Missing entrypoints:', JSON.stringify(missingEntrypoints, null, 2))
    process.exit(1)
  }

  // Pre-build barrel export maps
  const barrelMaps = new Map()
  if (opts.barrelPrune) {
    for (const barrelRel of SYMBOL_PRUNED_BARRELS) {
      if (fs.existsSync(path.join(opts.upstream, barrelRel))) {
        barrelMaps.set(barrelRel, buildBarrelExportMap(opts.upstream, barrelRel, resolveSpecifier, readStripped))
      }
    }
  }

  // Per-file state
  const nodes = new Map()
  const boundaries = new Map()
  const unresolved = new Map()
  const crossSurfaceRefs = []

  function ensureNode(rel, surface, isEntrypoint) {
    let node = nodes.get(rel)
    if (!node) {
      const raw = readRaw(rel)
      node = {
        path: rel,
        loc: countLoc(raw),
        surfaces: new Set(),
        entrypoint_for: new Set(),
        mapping_status: 'unmapped',
        boundary: false,
        imports: new Set(),
        icons: [],
        codicon_names: [],
        pixel_icon_names: [],
        rpc_methods: [],
        http_endpoints: [],
        parsed: false
      }
      nodes.set(rel, node)
    }
    node.surfaces.add(surface)
    if (isEntrypoint) node.entrypoint_for.add(surface)
    return node
  }

  function recordBoundary(rel, surface, fromRel) {
    let b = boundaries.get(rel)
    if (!b) {
      const exists = fs.existsSync(path.join(opts.upstream, rel))
      b = {
        path: rel,
        loc: exists ? countLoc(readRaw(rel)) : 0,
        category: WEBVIEW_BOUNDARIES.get(rel) ?? 'secondary-route',
        mapping_status: 'webview-owned',
        boundary: true,
        surfaces: new Set(),
        reached_from: new Set()
      }
      boundaries.set(rel, b)
    }
    b.surfaces.add(surface)
    if (fromRel) b.reached_from.add(fromRel)
  }

  for (const surface of SURFACE_NAMES) {
    const visited = new Set()
    const barrelSymbolsSeen = new Map() // barrelRel -> Set<symbol | '*'>
    const queue = []

    const enqueue = (rel, isEntrypoint = false) => {
      if (EXCLUDED_PATH_RE.test(rel)) return
      if (!fs.existsSync(path.join(opts.upstream, rel))) return
      if (!isEntrypoint && WEBVIEW_BOUNDARIES.has(rel)) {
        return
      }
      const gateOwner = SURFACE_ROOT_GATES.get(rel)
      if (!isEntrypoint && gateOwner && gateOwner !== surface) {
        return
      }
      ensureNode(rel, surface, isEntrypoint)
      if (!visited.has(rel)) {
        visited.add(rel)
        queue.push(rel)
      }
    }

    for (const rel of SURFACE_ENTRYPOINTS[surface]) {
      enqueue(rel, true)
    }

    while (queue.length > 0) {
      const rel = queue.shift()
      const node = nodes.get(rel)
      const ext = path.extname(rel)
      const isCss = ext === '.css'
      const isSource = SOURCE_EXTS.has(ext)
      const stripped = readStripped(rel)

      const edges = isCss ? extractCssImports(stripped) : isSource ? extractJsImports(stripped) : []

      if (!node.parsed) {
        const iconInfo = extractIcons(rel, stripped, edges, resolveSpecifier)
        node.icons = iconInfo.icons
        node.codicon_names = iconInfo.codicon_names
        node.pixel_icon_names = iconInfo.pixel_icon_names
        const proto = extractProtocols(rel, stripped, openRpcMethods)
        node.rpc_methods = proto.rpc_methods
        node.http_endpoints = proto.http_endpoints
        node.parsed = true
      }

      // Record Vite import.meta.glob bundled plugins from src/contrib/plugins.ts
      if (rel === 'apps/desktop/src/contrib/plugins.ts') {
        for (const pluginRel of GLOB_PLUGIN_BOUNDARIES) {
          recordBoundary(pluginRel, surface, rel)
          node.imports.add(pluginRel)
        }
      }

      for (const edge of edges) {
        if (edge.isTypeOnly && !opts.includeTypes) continue
        const resolved = resolveSpecifier(rel, edge.specifier)
        if (resolved.kind === 'external') continue
        if (resolved.kind === 'unresolved') {
          if (!unresolved.has(rel)) unresolved.set(rel, new Set())
          unresolved.get(rel).add(edge.specifier)
          continue
        }
        const targetRel = resolved.rel
        if (EXCLUDED_PATH_RE.test(targetRel)) continue

        if (WEBVIEW_BOUNDARIES.has(targetRel)) {
          recordBoundary(targetRel, surface, rel)
          node.imports.add(targetRel)
          continue
        }

        const gateOwner = SURFACE_ROOT_GATES.get(targetRel)
        if (gateOwner && gateOwner !== surface) {
          crossSurfaceRefs.push({ from: rel, from_surface: surface, to: targetRel, to_surface: gateOwner })
          node.imports.add(targetRel)
          continue
        }

        // Symbol-pruned barrel handling
        if (opts.barrelPrune && barrelMaps.has(targetRel)) {
          ensureNode(targetRel, surface, false)
          node.imports.add(targetRel)
          let seenSyms = barrelSymbolsSeen.get(targetRel)
          if (!seenSyms) {
            seenSyms = new Set()
            barrelSymbolsSeen.set(targetRel, seenSyms)
          }
          const exportMap = barrelMaps.get(targetRel)
          if (edge.isStar || !edge.symbols) {
            if (!seenSyms.has('*')) {
              seenSyms.add('*')
              visited.add(targetRel)
              queue.push(targetRel)
            }
          } else {
            for (const sym of edge.symbols) {
              if (seenSyms.has(sym)) continue
              seenSyms.add(sym)
              const ownerRel = exportMap.get(sym)
              if (ownerRel) {
                nodes.get(targetRel).imports.add(ownerRel)
                enqueue(ownerRel, false)
              }
            }
          }
          continue
        }

        node.imports.add(targetRel)
        enqueue(targetRel, false)
      }
    }
  }

  // Finalize sorted arrays
  const fileList = [...nodes.values()]
    .map(n => ({
      path: n.path,
      loc: n.loc,
      surfaces: SURFACE_NAMES.filter(s => n.surfaces.has(s)),
      entrypoint_for: SURFACE_NAMES.filter(s => n.entrypoint_for.has(s)),
      mapping_status: n.mapping_status,
      boundary: false,
      imports: [...n.imports].sort(),
      icons: n.icons,
      codicon_names: n.codicon_names,
      pixel_icon_names: n.pixel_icon_names,
      rpc_methods: n.rpc_methods,
      http_endpoints: n.http_endpoints
    }))
    .sort((a, b) => a.path.localeCompare(b.path))

  const boundaryList = [...boundaries.values()]
    .map(b => ({
      path: b.path,
      loc: b.loc,
      category: b.category,
      mapping_status: b.mapping_status,
      boundary: true,
      surfaces: SURFACE_NAMES.filter(s => b.surfaces.has(s)),
      reached_from: [...b.reached_from].sort()
    }))
    .sort((a, b) => a.path.localeCompare(b.path))

  // Compute per-surface & union stats
  const surfaceStats = {}
  for (const s of SURFACE_NAMES) {
    const matched = fileList.filter(f => f.surfaces.includes(s))
    const exclusive = matched.filter(f => f.surfaces.length === 1)
    surfaceStats[s] = {
      files: matched.length,
      loc: matched.reduce((acc, f) => acc + f.loc, 0),
      exclusive_files: exclusive.length,
      exclusive_loc: exclusive.reduce((acc, f) => acc + f.loc, 0),
      entrypoints: SURFACE_ENTRYPOINTS[s].length
    }
  }
  const unionStats = {
    files: fileList.length,
    loc: fileList.reduce((acc, f) => acc + f.loc, 0),
    desktop_files: fileList.filter(f => f.path.startsWith('apps/desktop/')).length,
    desktop_loc: fileList.filter(f => f.path.startsWith('apps/desktop/')).reduce((acc, f) => acc + f.loc, 0),
    shared_files: fileList.filter(f => f.path.startsWith('apps/shared/')).length,
    shared_loc: fileList.filter(f => f.path.startsWith('apps/shared/')).reduce((acc, f) => acc + f.loc, 0),
    webview_boundaries: boundaryList.length
  }

  // Aggregate icons (separate direct package/svg imports vs centralized registries vs aliases)
  const iconIndex = new Map() // `${pkg}\0${name}\0${kind}` -> { package, name, kind, files: Set, surfaces: Set }
  const codiconIndex = new Map() // name -> { files: Set, surfaces: Set }
  const pixelIconIndex = new Map() // name -> { files: Set, surfaces: Set }
  const rpcIndex = new Map() // method -> { method, in_openrpc, files: Set, surfaces: Set }
  const httpIndex = new Map() // endpoint -> { endpoint, files: Set, surfaces: Set }

  for (const f of fileList) {
    for (const ic of f.icons) {
      const k = `${ic.package}\0${ic.name}\0${ic.kind}`
      let entry = iconIndex.get(k)
      if (!entry) {
        entry = { package: ic.package, name: ic.name, kind: ic.kind, files: new Set(), surfaces: new Set() }
        iconIndex.set(k, entry)
      }
      entry.files.add(f.path)
      f.surfaces.forEach(s => entry.surfaces.add(s))
    }
    for (const name of f.codicon_names) {
      let entry = codiconIndex.get(name)
      if (!entry) {
        entry = { name, files: new Set(), surfaces: new Set() }
        codiconIndex.set(name, entry)
      }
      entry.files.add(f.path)
      f.surfaces.forEach(s => entry.surfaces.add(s))
    }
    for (const name of f.pixel_icon_names) {
      let entry = pixelIconIndex.get(name)
      if (!entry) {
        entry = { name, files: new Set(), surfaces: new Set() }
        pixelIconIndex.set(name, entry)
      }
      entry.files.add(f.path)
      f.surfaces.forEach(s => entry.surfaces.add(s))
    }
    for (const method of f.rpc_methods) {
      let entry = rpcIndex.get(method)
      if (!entry) {
        entry = { method, in_openrpc: openRpcMethods.has(method), files: new Set(), surfaces: new Set() }
        rpcIndex.set(method, entry)
      }
      entry.files.add(f.path)
      f.surfaces.forEach(s => entry.surfaces.add(s))
    }
    for (const endpoint of f.http_endpoints) {
      let entry = httpIndex.get(endpoint)
      if (!entry) {
        entry = { endpoint, files: new Set(), surfaces: new Set() }
        httpIndex.set(endpoint, entry)
      }
      entry.files.add(f.path)
      f.surfaces.forEach(s => entry.surfaces.add(s))
    }
  }

  const iconsAll = [...iconIndex.values()]
    .map(e => ({
      package: e.package,
      name: e.name,
      kind: e.kind,
      surfaces: SURFACE_NAMES.filter(s => e.surfaces.has(s)),
      files: [...e.files].sort()
    }))
    .sort((a, b) => a.package.localeCompare(b.package) || a.name.localeCompare(b.name) || a.kind.localeCompare(b.kind))

  const codiconsAll = [...codiconIndex.values()]
    .map(e => ({ name: e.name, surfaces: SURFACE_NAMES.filter(s => e.surfaces.has(s)), files: [...e.files].sort() }))
    .sort((a, b) => a.name.localeCompare(b.name))

  const pixelIconsAll = [...pixelIconIndex.values()]
    .map(e => ({ name: e.name, surfaces: SURFACE_NAMES.filter(s => e.surfaces.has(s)), files: [...e.files].sort() }))
    .sort((a, b) => a.name.localeCompare(b.name))

  const rpcAll = [...rpcIndex.values()]
    .map(e => ({
      method: e.method,
      in_openrpc: e.in_openrpc,
      surfaces: SURFACE_NAMES.filter(s => e.surfaces.has(s)),
      files: [...e.files].sort()
    }))
    .sort((a, b) => a.method.localeCompare(b.method))

  const httpAll = [...httpIndex.values()]
    .map(e => ({
      endpoint: e.endpoint,
      surfaces: SURFACE_NAMES.filter(s => e.surfaces.has(s)),
      files: [...e.files].sort()
    }))
    .sort((a, b) => a.endpoint.localeCompare(b.endpoint))

  // Optional --diff-base report
  let diffReport = null
  if (opts.diffBase) {
    const changed = gitDiffFiles(gitRepo, opts.diffBase, opts.ref)
    const fileSet = new Map(fileList.map(f => [f.path, f]))
    const boundarySet = new Map(boundaryList.map(b => [b.path, b]))
    const touchedHotpath = changed
      .filter(p => fileSet.has(p))
      .map(p => ({ path: p, surfaces: fileSet.get(p).surfaces, loc: fileSet.get(p).loc }))
    const touchedBoundaries = changed
      .filter(p => boundarySet.has(p))
      .map(p => ({ path: p, category: boundarySet.get(p).category, surfaces: boundarySet.get(p).surfaces }))
    const touchedOutside = changed.filter(p => !fileSet.has(p) && !boundarySet.has(p))
    diffReport = {
      base: opts.diffBase,
      target: opts.ref || 'HEAD',
      total_changed_files: changed.length,
      touched_hotpath: touchedHotpath,
      touched_boundaries: touchedBoundaries,
      touched_outside_hotpath_count: touchedOutside.length
    }
    console.log(JSON.stringify(diffReport, null, 2))
    return
  }

  const git = gitInfo(gitRepo, opts.ref)
  const graph = {
    schema_version: 1,
    metadata: {
      upstream_repo: 'NousResearch/hermes-agent',
      audited_ref: git.audited_ref,
      audited_sha: git.audited_sha,
      audited_short: git.audited_short,
      upstream_head_sha: git.upstream_head_sha,
      upstream_head_short: git.upstream_head_short,
      desktop_last_commit: git.desktop_last_commit,
      desktop_last_sha: git.desktop_last_sha,
      dirty_desktop: git.dirty_desktop,
      type_only_imports_skipped: !opts.includeTypes,
      barrel_symbol_pruning: opts.barrelPrune ? [...SYMBOL_PRUNED_BARRELS].sort() : [],
      excluded_pattern: EXCLUDED_PATH_RE.source,
      openrpc_total_methods: openRpcMethods.size
    },
    stats: {
      union: unionStats,
      surfaces: surfaceStats,
      icons: {
        package_imports_total: iconsAll.filter(i => i.kind === 'package-import').length,
        package_imports_by_package: Object.fromEntries(
          [...ICON_PACKAGES].sort().map(pkg => [pkg, iconsAll.filter(i => i.kind === 'package-import' && i.package === pkg).length])
        ),
        svg_imports: iconsAll.filter(i => i.kind === 'svg-import').length,
        alias_imports_from_lib_icons: iconsAll.filter(i => i.kind === 'alias-import').length,
        codicon_names_referenced: codiconsAll.length,
        pixel_icon_names_referenced: pixelIconsAll.length
      },
      protocols: {
        rpc_methods: rpcAll.length,
        rpc_methods_in_openrpc: rpcAll.filter(r => r.in_openrpc).length,
        rpc_methods_non_openrpc: rpcAll.filter(r => !r.in_openrpc).length,
        http_endpoints: httpAll.length
      },
      unresolved_local_imports: [...unresolved.values()].reduce((acc, s) => acc + s.size, 0)
    },
    entrypoints: SURFACE_ENTRYPOINTS,
    surface_root_gates: Object.fromEntries([...SURFACE_ROOT_GATES.entries()].sort((a, b) => a[0].localeCompare(b[0]))),
    webview_boundaries: boundaryList,
    files: fileList,
    icons: {
      imports: iconsAll,
      codicons: codiconsAll,
      pixel_icons: pixelIconsAll
    },
    protocols: {
      rpc_methods: rpcAll,
      http_endpoints: httpAll
    },
    unresolved_imports: Object.fromEntries(
      [...unresolved.entries()]
        .sort((a, b) => a[0].localeCompare(b[0]))
        .map(([k, v]) => [k, [...v].sort()])
    )
  }

  fs.mkdirSync(opts.outDir, { recursive: true })
  const jsonPath = path.join(opts.outDir, 'hotpath-graph.json')
  fs.writeFileSync(jsonPath, JSON.stringify(graph, null, 2) + '\n', 'utf8')

  const md = renderSummaryMarkdown(graph, crossSurfaceRefs)
  const mdPath = path.join(opts.outDir, 'hotpath-summary.md')
  fs.writeFileSync(mdPath, md, 'utf8')

  console.log(
    JSON.stringify(
      {
        wrote: [toRel(REPO_ROOT, jsonPath), toRel(REPO_ROOT, mdPath)],
        metadata: graph.metadata,
        stats: graph.stats
      },
      null,
      2
    )
  )
}

function fmtNum(n) {
  return Number(n).toLocaleString('en-US')
}

function fmtFilesCell(files, max = 4) {
  const short = files.map(f => f.replace(/^apps\/desktop\/src\//, 'desktop/').replace(/^apps\/shared\/src\//, 'shared/'))
  if (short.length <= max) return short.map(f => `\`${f}\``).join(', ')
  return `${short.slice(0, max).map(f => `\`${f}\``).join(', ')} (+${short.length - max} more)`
}

function renderSummaryMarkdown(graph, crossSurfaceRefs) {
  const { metadata, stats, entrypoints, webview_boundaries, files, icons, protocols } = graph
  const lines = []
  lines.push('# Hermes Desktop Hot-Path Import Graph Audit (Gate 2)')
  lines.push('')
  lines.push('Deterministic static audit generated by `tools/audit_desktop_graph.mjs`.')
  lines.push('')
  lines.push('## Baseline & Walk Rules')
  lines.push('')
  lines.push(`- **Audited ref:** \`${metadata.audited_ref}\` (\`${metadata.audited_sha ?? 'unknown'}\`)`)
  lines.push(`- **Desktop/shared baseline commit at ref:** \`${metadata.desktop_last_commit ?? metadata.audited_short}\` (full SHA: \`${metadata.desktop_last_sha ?? metadata.audited_sha}\`, dirty: \`${metadata.dirty_desktop}\`)`)
  lines.push(`- **Local checkout HEAD at audit time:** \`${metadata.upstream_head_short ?? 'unknown'}\` (\`${metadata.upstream_head_sha ?? 'unknown'}\`)`)
  lines.push(`- **Type-only imports skipped:** \`${metadata.type_only_imports_skipped}\` (pass \`--include-types\` to include)`)
  lines.push(`- **Symbol-pruned compatibility barrels:** ${metadata.barrel_symbol_pruning.map(b => `\`${b}\``).join(', ') || 'none'} (pass \`--no-barrel-prune\` to disable)`)
  lines.push(`- **Excluded:** tests, specs, stories, fixtures, \`__tests__\`, \`__fixtures__\`, \`e2e\`, build outputs`)
  lines.push(`- **Cross-surface root gates:** each surface walk stops at the root mount of the other 4 surfaces (${crossSurfaceRefs.length} gated edges recorded; shared leaf hooks, stores, libs, and UI primitives are untagged and receive every reaching surface)`)
  lines.push(`- **Secondary-route & fallback boundaries:** stopped at explicit allowlist entries and tagged \`mapping_status: "webview-owned"\``)
  lines.push(`- **Unresolved local imports:** ${stats.unresolved_local_imports}`)
  lines.push('')
  lines.push('### Upstream Sync Diff Mode')
  lines.push('')
  lines.push('```bash')
  lines.push(`node tools/audit_desktop_graph.mjs --ref origin/main --diff-base ${metadata.desktop_last_sha ? metadata.desktop_last_sha.slice(0, 7) : '519585b'}`)
  lines.push('```')
  lines.push('')
  lines.push('Emits JSON listing only `touched_hotpath` files (with affected surfaces and LOC), `touched_boundaries`, and `touched_outside_hotpath_count`.')
  lines.push('')

  lines.push('## Surface Size Summary')
  lines.push('')
  lines.push('| Surface | Entrypoints | Reachable Files | Reachable LOC | Exclusive Files | Exclusive LOC |')
  lines.push('| --- | ---: | ---: | ---: | ---: | ---: |')
  for (const s of SURFACE_NAMES) {
    const st = stats.surfaces[s]
    lines.push(`| \`${s}\` | ${st.entrypoints} | ${fmtNum(st.files)} | ${fmtNum(st.loc)} | ${fmtNum(st.exclusive_files)} | ${fmtNum(st.exclusive_loc)} |`)
  }
  lines.push(`| **Deduplicated union** | — | **${fmtNum(stats.union.files)}** | **${fmtNum(stats.union.loc)}** | — | — |`)
  lines.push('')
  lines.push(`Union breakdown: **${fmtNum(stats.union.desktop_files)}** files (${fmtNum(stats.union.desktop_loc)} LOC) in \`apps/desktop/\` + **${fmtNum(stats.union.shared_files)}** files (${fmtNum(stats.union.shared_loc)} LOC) in \`apps/shared/\`. Webview-owned boundaries hit: **${stats.union.webview_boundaries}**.`)
  lines.push('')

  lines.push('### Surface Entrypoints')
  lines.push('')
  for (const s of SURFACE_NAMES) {
    lines.push(`- **\`${s}\`** (${entrypoints[s].length}): ${entrypoints[s].map(e => `\`${e.replace(/^apps\/desktop\/src\//, 'desktop/')}\``).join(', ')}`)
  }
  lines.push('')

  lines.push('## Top Directories in Deduplicated Union')
  lines.push('')
  const dirCounts = new Map()
  for (const f of files) {
    const parts = f.path.split('/')
    const key = parts.slice(0, Math.min(5, parts.length - 1)).join('/')
    const cur = dirCounts.get(key) ?? { files: 0, loc: 0 }
    cur.files += 1
    cur.loc += f.loc
    dirCounts.set(key, cur)
  }
  const topDirs = [...dirCounts.entries()].sort((a, b) => b[1].loc - a[1].loc).slice(0, 25)
  lines.push('| Directory | Files | LOC |')
  lines.push('| --- | ---: | ---: |')
  for (const [dir, info] of topDirs) {
    lines.push(`| \`${dir}\` | ${fmtNum(info.files)} | ${fmtNum(info.loc)} |`)
  }
  lines.push('')

  lines.push(`## Webview-Boundary Entrypoints (${webview_boundaries.length})`)
  lines.push('')
  lines.push('| Boundary Path | Category | LOC | Reached By Surfaces | Imported From |')
  lines.push('| --- | --- | ---: | --- | --- |')
  for (const b of webview_boundaries) {
    lines.push(`| \`${b.path}\` | \`${b.category}\` | ${fmtNum(b.loc)} | ${b.surfaces.join(', ')} | ${fmtFilesCell(b.reached_from, 3)} |`)
  }
  lines.push('')

  // Icons section
  lines.push('## Icon Inventory')
  lines.push('')
  lines.push(`- **Direct package imports:** ${fmtNum(stats.icons.package_imports_total)} unique \`(package, symbol)\` pairs`)
  for (const [pkg, count] of Object.entries(stats.icons.package_imports_by_package)) {
    lines.push(`  - \`${pkg}\`: ${count}`)
  }
  lines.push(`- **Local \`.svg\` imports:** ${stats.icons.svg_imports}`)
  lines.push(`- **\`@/lib/icons\` alias imports (actually used by call sites):** ${stats.icons.alias_imports_from_lib_icons}`)
  lines.push(`- **\`<Codicon name="...">\` / \`codiconIcon(...)\` literals referenced:** ${stats.icons.codicon_names_referenced}`)
  lines.push(`- **\`<PixelIcon name="...">\` literals referenced:** ${stats.icons.pixel_icon_names_referenced}`)
  lines.push('')
  lines.push('> Note: `apps/desktop/src/lib/icons.ts` centrally imports all curated `@tabler/icons-react` glyphs (plus `lucide-react` `Puzzle`) and wraps them with `shellIcon()`, while `apps/desktop/src/lib/pixel-icon-registry.ts` centrally imports every `pixelarticons/react/*.js` glyph used by the Portal shell. Both are listed in full in `hotpath-graph.json`.')
  lines.push('')

  const directNonRegistry = icons.imports.filter(
    i =>
      i.kind === 'svg-import' ||
      (i.kind === 'package-import' &&
        !i.files.every(
          f => f === 'apps/desktop/src/lib/icons.ts' || f === 'apps/desktop/src/lib/pixel-icon-registry.ts'
        ))
  )
  lines.push(`### Direct Call-Site Package & SVG Icon Imports (excluding centralized registries) (${directNonRegistry.length})`)
  lines.push('')
  lines.push('| Package | Icon / Asset | Surfaces | Where Used |')
  lines.push('| --- | --- | --- | --- |')
  for (const i of directNonRegistry) {
    lines.push(`| \`${i.package}\` | \`${i.name}\` | ${i.surfaces.join(', ')} | ${fmtFilesCell(i.files, 3)} |`)
  }
  lines.push('')

  const aliases = icons.imports.filter(i => i.kind === 'alias-import')
  lines.push(`### \`@/lib/icons\` Aliases Referenced (${aliases.length})`)
  lines.push('')
  lines.push('| Alias | Surfaces | Where Used |')
  lines.push('| --- | --- | --- |')
  for (const i of aliases) {
    lines.push(`| \`${i.name}\` | ${i.surfaces.join(', ')} | ${fmtFilesCell(i.files, 3)} |`)
  }
  lines.push('')

  lines.push(`### \`<Codicon>\` Names Referenced (${icons.codicons.length})`)
  lines.push('')
  lines.push('| Codicon Name | Surfaces | Where Used |')
  lines.push('| --- | --- | --- |')
  for (const c of icons.codicons) {
    lines.push(`| \`${c.name}\` | ${c.surfaces.join(', ')} | ${fmtFilesCell(c.files, 3)} |`)
  }
  lines.push('')

  lines.push(`### \`<PixelIcon>\` Names Referenced Directly (${icons.pixel_icons.length})`)
  lines.push('')
  lines.push('| PixelIcon Name | Surfaces | Where Used |')
  lines.push('| --- | --- | --- |')
  for (const p of icons.pixel_icons) {
    lines.push(`| \`${p.name}\` | ${p.surfaces.join(', ')} | ${fmtFilesCell(p.files, 3)} |`)
  }
  lines.push('')

  const registryImports = icons.imports.filter(
    i =>
      i.kind === 'package-import' &&
      i.files.every(f => f === 'apps/desktop/src/lib/icons.ts' || f === 'apps/desktop/src/lib/pixel-icon-registry.ts')
  )
  lines.push(`<details><summary>Centralized Registry Imports (${registryImports.length} entries in <code>lib/icons.ts</code> &amp; <code>lib/pixel-icon-registry.ts</code>)</summary>`)
  lines.push('')
  lines.push('| Package | Icon | Registry File |')
  lines.push('| --- | --- | --- |')
  for (const i of registryImports) {
    lines.push(`| \`${i.package}\` | \`${i.name}\` | ${fmtFilesCell(i.files, 2)} |`)
  }
  lines.push('')
  lines.push('</details>')
  lines.push('')

  // Protocols section
  lines.push(`## RPC Methods (${protocols.rpc_methods.length})`)
  lines.push('')
  lines.push(`${stats.protocols.rpc_methods_in_openrpc} matched \`apps/shared/src/gateway-contract.openrpc.json\` (${metadata.openrpc_total_methods} total contract methods); ${stats.protocols.rpc_methods_non_openrpc} additional call-site/event methods.`)
  lines.push('')
  lines.push('| RPC Method | In OpenRPC | Surfaces | Where Referenced |')
  lines.push('| --- | :---: | --- | --- |')
  for (const r of protocols.rpc_methods) {
    lines.push(`| \`${r.method}\` | ${r.in_openrpc ? 'yes' : 'no'} | ${r.surfaces.join(', ')} | ${fmtFilesCell(r.files, 3)} |`)
  }
  lines.push('')

  lines.push(`## HTTP Endpoints (${protocols.http_endpoints.length})`)
  lines.push('')
  lines.push('| Endpoint | Surfaces | Where Referenced |')
  lines.push('| --- | --- | --- |')
  for (const h of protocols.http_endpoints) {
    lines.push(`| \`${h.endpoint}\` | ${h.surfaces.join(', ')} | ${fmtFilesCell(h.files, 3)} |`)
  }
  lines.push('')

  // Porting checklist table
  lines.push(`## Porting Checklist (${files.length} files, ${fmtNum(stats.union.loc)} LOC)`)
  lines.push('')
  lines.push('| Done | Path | LOC | Surfaces | Status |')
  lines.push('| :---: | --- | ---: | --- | --- |')
  for (const f of files) {
    lines.push(`| [ ] | \`${f.path}\` | ${f.loc} | ${f.surfaces.join(', ')} | \`${f.mapping_status}\` |`)
  }
  lines.push('')

  return lines.join('\n')
}

main()
