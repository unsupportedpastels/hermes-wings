/**
 * Contributions that belong to one chat, one chat row or one model. Each is mounted out of sight for the chats and rows
 * native has on screen, and read as plain data: a line of text, a color, one click. What needs more than that (fields,
 * pictures, several buttons) cannot be drawn natively; native logs it once.
 */
import { useSyncExternalStore } from 'react'
import { createPortal } from 'react-dom'

import { COMPOSER_AREAS } from '@/app/chat/composer/contrib'
import { ContribBoundary, ContribRender } from '@/contrib/react/boundary'
import { useContributions } from '@/contrib/react/use-contributions'
import { registry } from '@/contrib/registry'
import type { Contribution } from '@/contrib/types'
import { CHAT_EMPTY_AREA } from '@/lib/chat-empty'
import { SESSION_ROW_AREAS } from '@/lib/session-row-slots'
import { isValidTheme } from '@/themes/types'

import { MODEL_MENU_ROW_AREA, THEMES_AREA } from './areas'
import { ComposerSession } from './composer-session'
import { call, on } from './native'

interface Chat {
  /** Whether nothing was said in it yet. */
  empty: boolean
  sessionId: null | string
  storedSessionId: null | string
}
interface Views {
  chats: Chat[]
  models: { label: string; model: string; provider: string }[]
  /** Durable ids of the chat rows in the sidebar. */
  rows: string[]
}

const MAX_TEXT = 160
const RICH = 'input,textarea,select,canvas,video,audio,iframe,object,embed,img,[contenteditable="true"]'
const root = document.createElement('div')
root.id = 'wings-plugin-slots'
root.hidden = true

let views: Views = { chats: [], models: [], rows: [] }
const listeners = new Set<() => void>()
const subscribe = (changed: () => void) => {
  listeners.add(changed)
  return () => void listeners.delete(changed)
}

/** Areas mounted once per chat or row, with what each instance is for. */
const PLACES: Record<string, () => { key: string; chat?: Chat }[]> = {
  [COMPOSER_AREAS.top]: () => views.chats.map(chat => ({ key: chat.sessionId ?? '', chat })),
  [CHAT_EMPTY_AREA]: () => views.chats.filter(c => c.empty && c.sessionId).map(chat => ({ key: chat.sessionId!, chat })),
  [SESSION_ROW_AREAS.leading]: () => views.rows.map(key => ({ key })),
  [SESSION_ROW_AREAS.trailing]: () => views.rows.map(key => ({ key }))
}

const elements = new Map<string, HTMLElement>()
const nameOf = (c: Contribution, key: string) => `${c.area}\n${c.source}\n${c.id}\n${key}`
function elementFor(c: Contribution, key: string): HTMLElement {
  const name = nameOf(c, key)
  const element = elements.get(name) ?? document.createElement('div')
  if (!element.isConnected) {
    elements.set(name, element)
    root.append(element)
  }
  return element
}

const clean = (text: null | string | undefined) => (text ?? '').replace(/\s+/g, ' ').trim()
const BLOCKS = 'h1,h2,h3,h4,p,li,div,section'
/** Text by line: the innermost blocks, or everything as one line. */
function lines(element: HTMLElement): string[] {
  const blocks = [...element.querySelectorAll<HTMLElement>(BLOCKS)].filter(b => !b.querySelector(BLOCKS))
  const found = blocks.map(b => clean(b.textContent)).filter(Boolean)
  return found.length ? found : [clean(element.textContent)].filter(Boolean)
}

/** The first painted color inside, for a decoration that is only a dot. */
function color(element: HTMLElement): number[] | undefined {
  for (const part of element.querySelectorAll('*')) {
    const [r, g, b, a = '1'] = getComputedStyle(part).backgroundColor.match(/[\d.]+/g) ?? []
    if (b !== undefined && Number(a) > 0) {
      return [r, g, b].map(n => Math.round(Number(n)))
    }
  }
}

interface Mark {
  color?: number[]
  detail?: string
  run?: () => void
  text: string
  tooltip?: string
}

/** What an instance shows; `null` for nothing, `'rich'` when it cannot be reduced to a mark. */
function read(element: HTMLElement, split = false): 'rich' | Mark | null {
  if (!element.childNodes.length) {
    return null
  }
  const buttons = element.querySelectorAll<HTMLElement>('button,a[href],[role="button"]')
  const labelled = element.querySelector('[title],[aria-label]')
  const tooltip = clean(labelled?.getAttribute('title') ?? labelled?.getAttribute('aria-label')) || undefined
  const [first = '', ...rest] = split ? lines(element) : [clean(element.textContent)]
  const text = first || tooltip || ''
  const paint = text ? undefined : color(element)
  if (element.querySelector(RICH) || buttons.length > 1 || text.length > MAX_TEXT || !(text || paint)) {
    return 'rich'
  }
  const button = buttons[0] as HTMLButtonElement | undefined
  return {
    color: first ? undefined : color(element),
    detail: rest.join(' ').slice(0, MAX_TEXT) || undefined,
    run: button && !button.disabled ? () => button.click() : undefined,
    text,
    tooltip
  }
}

type Who = { id: string; pluginId: string }
type Identify = (c: Contribution) => null | Who

/** Marks, attach rows, model notes and themes for the native snapshot. */
export function readSlots(identify: Identify, bind: (area: string, who: Who, run: () => void) => void) {
  const rich = new Set<string>()
  /** Plugins with something that cannot be drawn, and plugins with something that is. */
  const undrawn = new Set<string>()
  const drawn = new Set<string>()
  const marks = (area: string) =>
    registry.getArea(area).flatMap(c => {
      const who = identify(c)
      if (!who) {
        return []
      }
      return PLACES[area]().flatMap(({ key }, index) => {
        const element = elements.get(nameOf(c, key))
        const mark = element ? read(element, area === CHAT_EMPTY_AREA) : null
        if (mark === 'rich') {
          rich.add(area)
          undrawn.add(who.pluginId)
        }
        if (!mark || mark === 'rich') {
          return []
        }
        drawn.add(who.pluginId)
        const { run, ...shown } = mark
        // One id per place, so a click reaches the instance that was clicked.
        const own = { ...who, id: `${who.id.slice(0, 56)}--${index}` }
        if (run) {
          bind(area, own, run)
        }
        return [{ ...own, ...shown, area, key, clickable: Boolean(run) }]
      })
    })

  const attach = registry.getArea(COMPOSER_AREAS.attachments).flatMap(c => {
    const who = identify(c)
    const row = c.data as any
    if (!who || !clean(row?.label) || typeof row.run !== 'function') {
      return []
    }
    bind(COMPOSER_AREAS.attachments, who, () =>
      row.run({ insertText: (text: string) => void call('composer', { composerOp: 'insertText', sessionId: '', text: String(text) }).catch(() => undefined) })
    )
    return [{ ...who, text: clean(row.label).slice(0, MAX_TEXT) }]
  })

  const decorators = registry.getArea(MODEL_MENU_ROW_AREA).filter(c => identify(c))
  const models = decorators.length
    ? views.models.flatMap(row => {
        let icon = ''
        let badge = ''
        for (const c of decorators) {
          try {
            const note = (c.data as any)?.decorate?.(row)
            icon ||= typeof note?.icon === 'string' ? clean(note.icon) : ''
            badge ||= typeof note?.badge === 'string' ? clean(note.badge) : ''
            if (note?.icon && typeof note.icon !== 'string') {
              rich.add(MODEL_MENU_ROW_AREA)
              undrawn.add(identify(c)!.pluginId)
            }
          } catch {
            // Declined, as on Desktop.
          }
        }
        return icon || badge ? [{ badge, icon, model: row.model, provider: row.provider }] : []
      })
    : []

  const themes = registry
    .getArea(THEMES_AREA)
    .filter(c => identify(c) && isValidTheme(c.data))
    .map(c => {
      const { accentOf, colors, darkColors, label, name } = c.data as any
      return { accentOf, colors, darkColors, label, name }
    })

  return {
    attach,
    drawn,
    marks: Object.keys(PLACES).flatMap(marks),
    models,
    rich: [...rich].map(area => `${area} (more than plain text)`),
    themes,
    undrawn,
    wants: {
      chats: [COMPOSER_AREAS.top, CHAT_EMPTY_AREA].some(area => registry.getArea(area).some(identify)),
      models: decorators.length > 0,
      rows: Object.values(SESSION_ROW_AREAS).some(area => registry.getArea(area).some(identify))
    }
  }
}

export function startSlots(changed: () => void): void {
  document.body.append(root)
  new MutationObserver(changed).observe(root, { attributes: true, characterData: true, childList: true, subtree: true })
  on('views', (next: Views) => {
    views = next
    listeners.forEach(listener => listener())
    changed()
  })
}

function Place({ area, contribution, place }: { area: string; contribution: Contribution; place: { key: string; chat?: Chat } }) {
  const { chat, key } = place
  const own = (contribution.data as any)?.render
  // The same component for as long as the place exists, so its state survives.
  const render =
    area === COMPOSER_AREAS.top ? contribution.render : own && (() => own({ sessionId: key }))
  const stable = useStable(render, `${contribution.id}\n${key}`, own ?? contribution.render)
  if (!stable) {
    return null
  }
  const { sessionId = null, storedSessionId = null } = chat ?? {}
  return createPortal(
    <ComposerSession value={{ sessionId, storedSessionId }}>
      <ContribBoundary id={contribution.id} variant="chip">
        <ContribRender render={stable} />
      </ContribBoundary>
    </ComposerSession>,
    elementFor(contribution, key)
  )
}

const kept = new WeakMap<object, Map<string, any>>()
function useStable(render: any, name: string, owner: any) {
  if (!render) {
    return undefined
  }
  const own = kept.get(owner) ?? new Map<string, any>()
  kept.set(owner, own)
  if (!own.has(name)) {
    own.set(name, render)
  }
  return own.get(name)
}

function Area({ area }: { area: string }) {
  const contributions = useContributions(area)
  useSyncExternalStore(subscribe, () => views)
  return contributions.flatMap(c =>
    PLACES[area]().map(place => (
      <Place area={area} contribution={c} key={`${registry.registrationKey(c)} ${place.key}`} place={place} />
    ))
  )
}

export const SlotsHost = () => Object.keys(PLACES).map(area => <Area area={area} key={area} />)
