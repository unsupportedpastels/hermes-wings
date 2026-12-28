/**
 * chat.overlay contributions, drawn into the panes the native overlay module owns.
 *
 * Used from `window.__wingsChatOverlay`: mount(root), subscribe(listener), and panes(), whose entries are
 * `{ id, element, state, createOwner(), reserve(pixels) }`. One owner is made per contribution and chat.
 */
import { useLayoutEffect, useMemo, useSyncExternalStore } from 'react'
import { createPortal } from 'react-dom'

import { ContribBoundary, ContribRender } from '@/contrib/react/boundary'
import { useContributions } from '@/contrib/react/use-contributions'
import { registry } from '@/contrib/registry'
import { trust } from './pending'
import { CHAT_OVERLAY_AREA, type ChatOverlay, ChatOverlayContext } from '@/lib/chat-overlay'

type Actions = Pick<ChatOverlay, 'focusComposer' | 'onActivity' | 'playTextEffect'>
type State = Omit<ChatOverlay, keyof Actions>

interface Pane {
  id: string
  element: HTMLElement
  state: State | null
  createOwner: () => { actions: Actions; cancelScatter: () => void; mount: () => () => void }
  reserve: (pixels: number) => () => void
}

interface OverlayModule {
  mount: (root: HTMLElement) => void
  panes: () => Pane[]
  subscribe: (listener: () => void) => () => void
}

const overlay = () => (window as any).__wingsChatOverlay as OverlayModule | undefined
/** Only where native has a transparent layer above the chat. */
export const canDrawOverlays = () => Boolean(overlay())
/** Panes mutate in place, so every change makes a fresh list of what each one shows now. */
let panes: readonly { pane: Pane; state: State | null }[] = []

export function startOverlay(): void {
  const module = overlay()
  if (!module) {
    return
  }
  const root = document.createElement('div')
  root.id = 'wings-chat-overlay'
  document.body.append(root)
  trust(() => module.mount(root))
}

function subscribe(changed: () => void): () => void {
  const read = () => {
    panes = (overlay()?.panes() ?? []).map(pane => ({ pane, state: pane.state }))
    changed()
  }
  const off = overlay()?.subscribe(read)
  read()
  return () => off?.()
}

function Entry({ pane, render, state }: { pane: Pane; render: () => any; state: State }) {
  const owner = useMemo(() => pane.createOwner(), [pane])
  useLayoutEffect(() => owner.mount(), [owner])
  // A pane split or drawer transition moves the floor under falling letters.
  useLayoutEffect(() => owner.cancelScatter, [owner, state.width, state.height, state.composer.top])
  const value = useMemo(
    () => ({ chat: { ...state, ...owner.actions }, reserve: pane.reserve }),
    [owner, pane, state]
  )
  return (
    <ChatOverlayContext value={value}>
      <ContribRender render={render} />
    </ChatOverlayContext>
  )
}

function Layer({ pane, state }: { pane: Pane; state: State }) {
  return createPortal(
    useContributions(CHAT_OVERLAY_AREA).map(
      item =>
        item.render && (
          <ContribBoundary id={item.id} key={registry.registrationKey(item)} variant="chip">
            <Entry pane={pane} render={item.render} state={state} />
          </ContribBoundary>
        )
    ),
    pane.element
  )
}

export const OverlayHost = () =>
  useSyncExternalStore(subscribe, () => panes).map(
    ({ pane, state }) => state && <Layer key={pane.id} pane={pane} state={state} />
  )
