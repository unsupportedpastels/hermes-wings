/** The one document per window that runs enabled desktop plugins. */
import './native'
import './frames'
import { flush } from './storage'
import './bridge'
import './middleware'
import './shims/ui'
import './styles.css'

import { QueryClientProvider } from '@tanstack/react-query'
import { createRoot } from 'react-dom/client'

import { TooltipProvider } from '@/components/ui/tooltip'
import { emitGatewayEvent } from '@/contrib/events'
import { $pluginDecisions, $pluginRecords, setPluginEnabled } from '@/contrib/plugins-store'
import { $diskPluginsScanPending, discoverRuntimePlugins, watchRuntimePlugins } from '@/contrib/runtime-loader'

import { ChromeSlots, reportContributions, reportNow, startChrome } from './chrome'
import { boot, on, post } from './native'
import { OverlayHost, startOverlay } from './overlay'
import { PageHost } from './pages'
import { queryClient } from './query'
import { startQuiet } from './quiet'
import { SlotsHost } from './slots'
import { applyTheme } from './theme'

for (const level of ['error', 'warn'] as const) {
  const real = console[level].bind(console)
  console[level] = (...args: unknown[]) => {
    real(...args)
    const text = args.map(a => (a instanceof Error ? `${a.message}\n${a.stack ?? ''}` : String(a))).join(' ')
    post('log', { level, text: text.slice(0, 2_000) })
  }
}
window.addEventListener('error', e => post('log', { level: 'error', text: String(e.message).slice(0, 2_000) }))
window.addEventListener('unhandledrejection', e => post('log', { level: 'error', text: String(e.reason).slice(0, 2_000) }))

applyTheme(boot.theme)
on('theme', applyTheme)
on('event', emitGatewayEvent)
on('reload', () => void discoverRuntimePlugins())

let decisions = boot.decisions
on('decisions', async (next: Record<string, boolean>) => {
  const previous = decisions
  decisions = next
  // Also for plugins the loader has not got to yet.
  $pluginDecisions.set(next)
  for (const [id, record] of Object.entries($pluginRecords.get())) {
    const wanted = next[id]
    if (typeof wanted === 'boolean' && wanted !== previous[id] && (record.status === 'loaded') !== wanted) {
      await setPluginEnabled(id, wanted)
    }
  }
})

/** Native wants a fresh page without a plugin that was switched off; half-typed text comes first. */
function leave(): void {
  const field = document.activeElement as (HTMLElement & { value?: string }) | null
  const typing = field?.matches('input,textarea,[contenteditable]') && (field.value ?? field.textContent)
  if (typing) {
    window.setTimeout(leave, 1_000)
    return
  }
  flush()
  post('left')
}
on('leave', leave)

/**
 * The loader publishes every plugin as "disabled" for a moment before it starts it. That is never told: a plugin
 * reported as off is off by the user's choice or its own default. What they registered goes first, so native never
 * knows of a running plugin without its message handler.
 */
let told: null | object = null
let telling = false
function tellInventory(): void {
  const records = $pluginRecords.get()
  if (records !== told) {
    told = records
    reportNow()
    post('inventory', { records: Object.values(records) })
  }
}
$pluginRecords.subscribe(() => {
  if (!telling) {
    telling = true
    queueMicrotask(() => {
      telling = false
      tellInventory()
    })
  }
  reportContributions()
})

startChrome()
startOverlay()
startQuiet()
const root = document.createElement('div')
document.body.append(root)
createRoot(root).render(
  <QueryClientProvider client={queryClient}>
    <TooltipProvider>
      <ChromeSlots />
      <OverlayHost />
      <PageHost />
      <SlotsHost />
    </TooltipProvider>
  </QueryClientProvider>
)
watchRuntimePlugins()
// Native holds messages until every enabled plugin had its turn to register a handler.
const off = $diskPluginsScanPending.subscribe(pending => {
  if (!pending) {
    tellInventory()
    reportNow()
    post('ready')
    queueMicrotask(() => off())
  }
})
