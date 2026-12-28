/** Full-page contributions: a `routes` page or a Settings page, drawn by this document when native shows it. */
import { useStore } from '@nanostores/react'
import { atom } from 'nanostores'

import { ContribBoundary, ContribRender } from '@/contrib/react/boundary'
import { useContributions } from '@/contrib/react/use-contributions'
import { registry } from '@/contrib/registry'
import { SETTINGS_PLUGINS_AREA } from '@/contrib/settings-pages'

import { ROUTES_AREA } from './areas'
import { on, post } from './native'

interface Page {
  route?: string
  settings?: string
  child?: string
  /** Opened from the settings, which are where leaving it leads. */
  back?: boolean
}

export const $page = atom<null | Page>(null)
on('page', page => $page.set(page))

function SettingsPage({ back, id, child }: { back?: boolean; id: string; child?: string }) {
  const entry = useContributions(SETTINGS_PLUGINS_AREA).find(c => c.id === id || c.source === `plugin:${id}`)
  const page = (entry?.data ?? {}) as { children?: { id: string; title: string; render: () => any }[] }
  if (!entry) {
    return null
  }
  const children = page.children ?? []
  const active = children.find(c => c.id === child)
  const render = active?.render ?? entry.render ?? (entry.data as any)?.render
  return (
    <div className="mx-auto flex w-full max-w-3xl flex-col gap-4 p-6">
      {back && (
        <button className="self-start text-sm text-(--ui-text-secondary)" onClick={() => post('closePage')} type="button">
          ← Settings
        </button>
      )}
      <h1 className="text-lg font-semibold">{active?.title ?? entry.title ?? (entry.data as any)?.title}</h1>
      {children.length > 0 && (
        <nav className="flex flex-wrap gap-2">
          {[{ id: '', title: entry.title ?? id }, ...children].map(c => (
            <button
              aria-current={(child ?? '') === c.id ? 'page' : undefined}
              className="rounded px-2 py-1 text-sm aria-[current=page]:bg-(--ui-row-active-background)"
              key={c.id}
              onClick={() => $page.set({ back, settings: id, child: c.id || undefined })}
              type="button"
            >
              {c.title}
            </button>
          ))}
        </nav>
      )}
      {render && (
        <ContribBoundary id={entry.id} key={`${registry.registrationKey(entry)}:${child ?? ''}`}>
          <ContribRender render={render} />
        </ContribBoundary>
      )}
    </div>
  )
}

function RoutePage({ path }: { path: string }) {
  const entry = useContributions(ROUTES_AREA).find(c => (c.data as any)?.path === path)
  return entry?.render ? (
    <ContribBoundary id={entry.id} key={registry.registrationKey(entry)}>
      <ContribRender render={entry.render} />
    </ContribBoundary>
  ) : null
}

export function PageHost() {
  const page = useStore($page)
  if (!page) {
    return null
  }
  const path = page.route?.split(/[?#]/, 1)[0]
  return (
    <main className="fixed inset-0 overflow-auto bg-background text-foreground" id="wings-plugin-page">
      {path ? <RoutePage path={path} /> : page.settings ? <SettingsPage back={page.back} child={page.child} id={page.settings} /> : null}
    </main>
  )
}

/** Unhandled Escape leaves the page, as it does for every other native page. */
window.addEventListener('keydown', event => {
  if (event.key === 'Escape' && !event.defaultPrevented && !event.isComposing && $page.get()) {
    post('closePage')
  }
})
