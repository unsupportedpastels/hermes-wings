/**
 * Native chrome from plugin contributions. Data contributions are read as data. A `render` contribution for the
 * title bar or status bar is mounted in a hidden element; native draws its text, tooltip and icon, and a native
 * click is a click on its first button. Anything richer than one chip of text stays invisible there.
 */
import { createPortal } from 'react-dom'

import { ContribBoundary, ContribRender } from '@/contrib/react/boundary'
import { useContributions } from '@/contrib/react/use-contributions'
import { registry } from '@/contrib/registry'
import { SETTINGS_PLUGINS_AREA } from '@/contrib/settings-pages'
import type { Contribution } from '@/contrib/types'

import { KEYBINDS_AREA, PALETTE_AREA, ROUTES_AREA, SIDEBAR_NAV_AREA, SIDEBAR_NAV_PREFS_AREA } from './areas'
import { on, post } from './native'
import { canDrawOverlays } from './overlay'
import { readSlots, startSlots } from './slots'

const CHIP_AREAS = ['titleBar.left', 'titleBar.center', 'titleBar.right', 'statusBar.left', 'statusBar.right'] as const
const root = document.createElement('div')
root.id = 'wings-plugin-chips'
root.hidden = true

const slotFor = (area: string, id: string) => {
  const key = `${area}\n${id}`
  for (const child of root.children) {
    if ((child as HTMLElement).dataset.key === key) {
      return child as HTMLElement
    }
  }
  const slot = document.createElement('div')
  slot.dataset.key = key
  root.append(slot)
  return slot
}

/** Every plugin-owned entry, addressed natively as (plugin, short id). */
const targets = new Map<string, () => void>()

function identity(c: Contribution): { id: string; pluginId: string } | null {
  if (!c.source?.startsWith('plugin:')) {
    return null
  }
  const pluginId = c.source.slice(7)
  const local = c.id.startsWith(`${pluginId}:`) ? c.id.slice(pluginId.length + 1) : c.id
  return { pluginId, id: localId(local) || 'item' }
}

const plain = (value: unknown): string =>
  typeof value === 'string' || typeof value === 'number' ? String(value).trim() : ''

function chip(c: Contribution) {
  const data = c.data as any
  const slot = slotFor(c.area, c.id)
  const button = slot.querySelector<HTMLElement>('button,a[href],[role="button"]')
  const labelled = slot.querySelector<HTMLElement>('[title],[aria-label]')
  const icon = slot.querySelector('[class*="codicon-"]')?.getAttribute('class')?.match(/codicon-([a-z0-9-]+)/)?.[1]
  const tooltip =
    plain(data?.title) || labelled?.getAttribute('title') || labelled?.getAttribute('aria-label') || undefined
  const text = [plain(data?.label), plain(data?.detail)].filter(Boolean).join(' ') || plain(slot.textContent)
  const run =
    typeof data?.onSelect === 'function'
      ? () => data.onSelect({ shiftKey: false })
      : typeof data?.to === 'string'
        ? () => void post('navigate', { path: data.to })
        : button && !(button as HTMLButtonElement).disabled
          ? () => button.click()
          : undefined
  return { icon, order: c.order ?? 0, run: data?.disabled ? undefined : run, text: text || tooltip || '', tooltip, hidden: Boolean(data?.hidden) }
}

const localId = (id: string) => id.replace(/[^A-Za-z0-9_-]/g, '_').slice(0, 64)

/** Rail rows a preference names, a plugin's own row under the id native knows it by. */
const rowIds = (ids: unknown): string[] =>
  Array.isArray(ids)
    ? ids
        .filter((id): id is string => typeof id === 'string' && id.trim() !== '')
        .map(id => (id.includes(':') ? id.replace(/:(.*)$/s, (_, local) => `:${localId(local)}`) : id))
    : []

/** Run plugin code on behalf of a native action: contained, and reported when it throws. */
function guarded(what: string, run: () => void): void {
  try {
    const result = run() as unknown
    if (result && typeof (result as Promise<unknown>).then === 'function') {
      ;(result as Promise<unknown>).catch(error => console.error(`[plugins] ${what} failed`, error))
    }
  } catch (error) {
    console.error(`[plugins] ${what} failed`, error)
  }
}

function snapshot() {
  targets.clear()
  const list = <T extends object>(area: string, build: (c: Contribution, bind: (run?: () => void) => boolean) => null | T) =>
    registry.getArea(area).flatMap(c => {
      const who = identity(c)
      if (!who) {
        return []
      }
      const bind = (run?: () => void) => {
        if (run) {
          targets.set(`${area}\n${who.pluginId}\n${who.id}`, run)
        }
        return Boolean(run)
      }
      let item: null | T = null
      try {
        item = build(c, bind)
      } catch (error) {
        // One malformed entry must not take the others with it.
        console.error(`[plugins] ${c.id} in ${area} cannot be shown`, error)
      }
      return item ? [{ ...who, area, order: c.order ?? 0, ...item }] : []
    })

  const chips = (area: string) =>
    list(area, (c, bind) => {
      const { run, hidden, text, ...rest } = chip(c)
      return hidden || !text ? null : { ...rest, text, clickable: bind(run) }
    })

  const { drawn, rich, undrawn, ...slots } = readSlots(identity, (area, who, run) => {
    targets.set(`${area}\n${who.pluginId}\n${who.id}`, run)
  })

  const missing = canDrawOverlays() ? UNSUPPORTED : [...UNSUPPORTED, 'chat.overlay']
  const owners = (areas: readonly string[]) =>
    areas.flatMap(area => registry.getArea(area).flatMap(c => identity(c)?.pluginId ?? []))
  const visible = new Set([...drawn, ...owners(DRAWN.filter(area => !missing.includes(area)))])

  return {
    ...slots,
    /** Plugins that draw, but only where Wings shows nothing. */
    undrawn: [...new Set([...undrawn, ...owners(missing)])].filter(id => !visible.has(id)),
    nav: list(SIDEBAR_NAV_AREA, c => {
      const d = c.data as any
      return d?.label && d?.path ? { label: plain(d.label), route: d.path, icon: plain(d.codicon) } : null
    }),
    navPrefs: list(SIDEBAR_NAV_PREFS_AREA, c => {
      const d = c.data as any
      return { hide: rowIds(d?.hide), first: rowIds(d?.order) }
    }),
    titlebar: ['titleBar.left', 'titleBar.center', 'titleBar.right'].flatMap(chips),
    status: [
      ...chips('statusBar.left').map(i => ({ ...i, side: 'left' })),
      ...chips('statusBar.right').map(i => ({ ...i, side: 'right' }))
    ],
    palette: list(PALETTE_AREA, (c, bind) => {
      const d = c.data as any
      if (!d?.label || !bind(d.run && (() => d.run()))) {
        return null
      }
      let detail = ''
      try {
        detail = plain(d.detail?.())
      } catch {
        // The row still runs without its note.
      }
      return { label: plain(d.label), detail, keywords: (d.keywords ?? []).map(plain) }
    }),
    keybinds: list(KEYBINDS_AREA, (c, bind) => {
      const d = c.data as any
      return d?.id && d.label && bind(d.run && (() => d.run()))
        ? { action: plain(d.id), label: plain(d.label), defaults: (d.defaults ?? []).map(plain) }
        : null
    }),
    routes: list(ROUTES_AREA, c => {
      const path = (c.data as any)?.path
      return typeof path === 'string' && path.startsWith('/') && c.render ? { path, label: c.title ?? '' } : null
    }),
    settings: list(SETTINGS_PLUGINS_AREA, c => {
      const { children, icon, title } = (c.data ?? {}) as any
      const listed = (Array.isArray(children) ? children : []).filter(p => typeof p?.render === 'function' && p.id && p.title)
      return {
        children: listed.map(p => ({ id: String(p.id), title: String(p.title) })),
        icon: typeof icon === 'string' ? icon : null,
        label: c.title ?? plain(title)
      }
    }),
    middleware: registry.getArea('composer.middleware').length,
    middlewareBy: [...new Set(registry.getArea('composer.middleware').flatMap(c => identity(c)?.pluginId ?? []))],
    overlay: registry.getArea('chat.overlay').length,
    unsupported: [...missing.filter(area => registry.getArea(area).some(identity)), ...rich]
  }
}

/** Areas that always show something, whatever is registered there. */
const DRAWN = [
  ...CHIP_AREAS,
  SIDEBAR_NAV_AREA,
  SIDEBAR_NAV_PREFS_AREA,
  ROUTES_AREA,
  SETTINGS_PLUGINS_AREA,
  'chat.overlay',
  'composer.attachments',
  'themes'
]

/** Areas a plugin can register that Wings cannot show; native logs them once. */
const UNSUPPORTED = [
  'panes',
  'composer.leading',
  'composer.actions',
  'composer.bottom',
  'composer.underside',
  'composer.microActions',
  'composer.atCompletions',
  'composer.modelPill',
  'composer.contextMenu',
  'workspace.pageHeader',
  'sidebar.profileGroup.header',
  'kanban.card.badges',
  'chat.header.identity',
  'layouts',
  'transcript.directives',
  'transcript.toolMedia',
  'appearance.extra'
]

let sent = ''
let queued = 0

export function reportContributions(): void {
  queued ||= window.setTimeout(reportNow, 30)
}

export function reportNow(): void {
  clearTimeout(queued)
  queued = 0
  const next = snapshot()
  const wire = JSON.stringify(next)
  if (wire !== sent) {
    sent = wire
    post('contributions', next)
  }
}

export function startChrome(): void {
  document.body.append(root)
  registry.subscribe(reportContributions)
  startSlots(reportContributions)
  new MutationObserver(reportContributions).observe(root, {
    attributeFilter: ['title', 'aria-label', 'disabled', 'class'],
    characterData: true,
    childList: true,
    subtree: true
  })
  on('invoke', ({ area, pluginId, id }) => {
    const run = targets.get(`${area}\n${pluginId}\n${id}`)
    if (run) {
      guarded(`${pluginId}:${id}`, run)
    }
  })
  on('paletteOpened', reportContributions)
}

function Chips({ area }: { area: string }) {
  return useContributions(area)
    .filter(c => c.render || (c.data as any)?.render)
    .map(c =>
      createPortal(
        <ContribBoundary id={c.id} variant="chip">
          <ContribRender render={c.render ?? (c.data as any).render} />
        </ContribBoundary>,
        slotFor(c.area, c.id),
        String(registry.registrationKey(c))
      )
    )
}

export const ChromeSlots = () => CHIP_AREAS.map(area => <Chips area={area} key={area} />)
