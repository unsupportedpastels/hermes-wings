/** `host.state`: read-only projections of one native snapshot. */
import { atom, computed, type ReadableAtom } from 'nanostores'

import { boot, on } from './native'

export interface NativeState {
  activeSessionId: null | string
  awaitingResponse: boolean
  busy: boolean
  busyBySession: Record<string, boolean>
  connectionId: null | string
  cwd: string
  focusedSessionId: null | string
  focusedStoredSessionId: null | string
  focusedUsage: null | Record<string, unknown>
  gateway: string
  gatewayProfile: string
  mode: string
  model: string
  overviewOpen: boolean
  profile: string
  settings: Record<string, string>
  window: { width: number; height: number }
}

const EMPTY: NativeState = {
  activeSessionId: null,
  awaitingResponse: false,
  busy: false,
  busyBySession: {},
  connectionId: null,
  cwd: '',
  focusedSessionId: null,
  focusedStoredSessionId: null,
  focusedUsage: null,
  gateway: 'idle',
  gatewayProfile: 'default',
  mode: 'remote',
  model: '',
  overviewOpen: false,
  profile: 'default',
  settings: {},
  window: { width: 0, height: 0 }
}

export const $state = atom<NativeState>({ ...EMPTY, ...boot.state })

/** Keep unchanged object fields by reference so a subscriber hears only real changes. */
export function applyState(next: Partial<NativeState>): void {
  const current = $state.get() as any
  const merged: any = { ...current }
  let changed = false
  for (const [key, value] of Object.entries(next)) {
    if (JSON.stringify(current[key]) !== JSON.stringify(value)) {
      merged[key] = value
      changed = true
    }
  }
  if (changed) {
    $state.set(merged)
  }
}
on('state', applyState)

const pick = <K extends keyof NativeState>(key: K): ReadableAtom<NativeState[K]> => computed($state, s => s[key])
const profile = pick('profile')

export const hostState = {
  activeSessionId: pick('activeSessionId'),
  awaitingResponse: pick('awaitingResponse'),
  busy: pick('busy'),
  busyBySession: pick('busyBySession'),
  connectionId: pick('connectionId'),
  cwd: pick('cwd'),
  focusedSessionId: pick('focusedSessionId'),
  focusedSessionOwner: computed([pick('connectionId'), profile], (connectionId, name) => ({
    connectionId: connectionId ?? 'local',
    profile: name
  })),
  focusedSessionProfile: profile,
  focusedStoredSessionId: pick('focusedStoredSessionId'),
  focusedUsage: pick('focusedUsage'),
  gateway: pick('gateway'),
  model: pick('model'),
  activeOverviewKey: atom<null | string>(null),
  overviewOpen: pick('overviewOpen'),
  profile,
  gatewayProfile: pick('gatewayProfile'),
  viewport: computed(pick('window'), ({ width, height }) => ({ width, height, narrow: width > 0 && width < 640 }))
}
