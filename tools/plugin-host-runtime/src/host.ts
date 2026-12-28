/** `host`: the app doors, answered by the native client. */
import { atom } from 'nanostores'

import { onGatewayEvent } from '@/contrib/events'

import { call, post } from './native'
import { hermesApi } from './shims/hermes'
import { notify, notifyError } from './shims/notifications'
import { unsupported } from './shims/unsupported'
import { desktopSettings } from './settings'
import { $state, hostState } from './state'

const refuse = (name: string) => async () => {
  throw unsupported(`host.${name}`)
}
const refuseSync = (name: string) => () => {
  throw unsupported(`host.${name}`)
}

const request = <T>(method: string, params: Record<string, unknown> = {}, timeoutMs?: number): Promise<T> =>
  $state.get().gateway === 'open'
    ? call<T>('rpc', { method, params }, timeoutMs ?? 120_000)
    : Promise.reject(new Error('Hermes gateway unavailable'))

/** One read at a time per question; whoever asks meanwhile gets the same answer. */
const reading = new Map<string, Promise<any>>()
function shared<T>(key: string, read: () => Promise<T>): Promise<T> {
  const running = reading.get(key)
  if (running) {
    return running
  }
  const next = read().finally(() => reading.delete(key))
  reading.set(key, next)
  return next
}

const profileOf = (route: any): string => String((typeof route === 'string' ? route : route?.profile) ?? '').trim()

const composerCall = (op: string, sessionId: unknown, text?: string) =>
  call('composer', { composerOp: op, sessionId: typeof sessionId === 'string' ? sessionId.trim() : '', text }, 5_000)

export const host = {
  state: hostState,
  notify,
  notifyError,
  logs: async (params: Record<string, unknown> = {}) => {
    const query = new URLSearchParams(
      Object.entries(params).flatMap(([k, v]) => (v === undefined || v === null ? [] : [[k, String(v)]]))
    )
    return hermesApi({ path: `/api/logs?${query}` })
  },
  status: async () => hermesApi({ path: '/api/status' }),
  navigate: (path: string) => void post('navigate', { path: path.startsWith('#') ? path.slice(1) : path }),
  onEvent: onGatewayEvent,
  request,
  requestProfile: async <T>(route: unknown, method: string, params: Record<string, unknown> = {}, timeoutMs?: number) => {
    const target = route as any
    if (typeof route !== 'string' && target?.connectionId && target.connectionId !== $state.get().connectionId) {
      throw unsupported('host.requestProfile for another connection')
    }
    return call<T>('rpc', { method, params, profile: profileOf(route) }, timeoutMs ?? 120_000)
  },
  activeConnectionId: () => $state.get().connectionId,
  servedByHermesCloud: () => false,
  /** The saved connections, with the same fields as on Desktop: never a token, at most its shortened preview. */
  connections: async () => {
    const saved = await call('connections')
    const rows: any[] = Array.isArray(saved?.connections) ? saved.connections : []
    return rows.map(row => ({ ...row, primary: row.id === saved.primary }))
  },
  openSession: async (sessionId: string, options: { profile?: string } = {}) => {
    const res = await call('openSession', { sessionId, profile: options.profile ?? '' })
    if (res?.ok === false) {
      throw new Error(String(res.error ?? 'Session could not be opened'))
    }
  },
  newChat: async (target?: unknown) => void (await call('newChat', { profile: profileOf(target) })),
  composer: {
    getDraft: async (sessionId: null | string = null): Promise<null | string> =>
      (await composerCall('getDraft', sessionId))?.text ?? null,
    setDraft: async (sessionId: null | string, text: string): Promise<boolean> =>
      typeof text === 'string' && Boolean((await composerCall('setDraft', sessionId, text))?.ok),
    insertText: async (sessionId: null | string, text: string): Promise<boolean> =>
      Boolean((await composerCall('insertText', sessionId, text))?.ok),
    submit: (sessionId: null | string, text: string): boolean => {
      void composerCall('submit', sessionId, text)
      return true
    },
    focus: (sessionId: null | string = null): void => void composerCall('focus', sessionId)
  },
  spellcheck: {
    addWord: async (word: string) =>
      (await (window as any).hermesDesktop.spellcheckDictionary('add', word).catch(() => false)) === true,
    removeWord: async (word: string) =>
      (await (window as any).hermesDesktop.spellcheckDictionary('remove', word).catch(() => false)) === true
  },
  traceIdentityChange: () => undefined,
  paneVisibility: () => atom(false),
  getGateway: () => null,
  /** The agents native already knows on the active gateway; other gateways are not listed. */
  agents: async () => call('agents'),
  completeMcpOAuth: refuse('completeMcpOAuth'),
  deleteProfile: refuse('deleteProfile'),
  dropLeftoverProfilePrefs: refuseSync('dropLeftoverProfilePrefs'),
  ensureAgent: refuse('ensureAgent'),
  focusOpenWorkspaceSession: refuseSync('focusOpenWorkspaceSession'),
  i18n: { registerAppLocale: refuseSync('i18n.registerAppLocale'), languageOptions: () => [] },
  listPersistedSessions: async (route: any, options: { limit?: number; profile: string }) => {
    if (route && (!route.connectionId?.trim() || !route.profile?.trim() || !route.targetProfile?.trim())) {
      throw new Error('Profile route must include connectionId, profile, and targetProfile')
    }
    const profile = options.profile.trim()
    if (!profile) {
      throw new Error('Persisted session reads require a profile')
    }
    const query = new URLSearchParams({
      limit: String(Math.min(500, Math.max(0, options.limit ?? 200))),
      offset: '0',
      min_messages: '0',
      archived: 'exclude',
      order: 'created',
      profile
    })
    // Native refuses any gateway but the active one.
    return shared(`${route?.connectionId ?? ''} ${query}`, () =>
      hermesApi({
        ...(route ? { connectionId: route.connectionId } : {}),
        path: `/api/profiles/sessions?${query}`,
        timeoutMs: 60_000
      })
    )
  },
  openWorkspace: refuseSync('openWorkspace'),
  prepareUserOpen: refuse('prepareUserOpen'),
  profileRoutes: refuse('profileRoutes'),
  relayOwnerId: async () => '',
  restartGateway: refuse('restartGateway'),
  retainProfile: refuse('retainProfile'),
  retainProfileSocket: () => () => undefined,
  revealPane: refuseSync('revealPane'),
  sessions: {
    pin: (sessionId: string, pinned = true, index?: number) => void post('session', { do: 'pin', sessionId, pinned, index }),
    reorder: (ids: string[]) => void post('session', { do: 'reorder', ids }),
    reorderPinned: (ids: string[]) => void post('session', { do: 'reorderPinned', ids }),
    setColor: (sessionId: string, color: null | string) => void post('session', { do: 'color', sessionId, color })
  },
  settings: desktopSettings,
  setPersistedSessionHidden: refuse('setPersistedSessionHidden'),
  setWorkspaceScope: refuseSync('setWorkspaceScope'),
  toggleOverviewPane: refuseSync('toggleOverviewPane'),
  undismissPane: refuseSync('undismissPane'),
  warmAgent: () => undefined,
  warmProfile: () => undefined
}
