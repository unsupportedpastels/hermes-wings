/** Plugin backend doors over the native REST and socket bridges (the app's own API client is not bundled). */
import { $state } from '../state'

const suffixOf = (caller: string, path: string) => {
  const suffix = path.startsWith('/') ? path : `/${path}`
  if (suffix.split(/[?#]/, 1)[0].split('/').includes('..')) {
    throw new Error(`${caller}: illegal path traversal in "${path}"`)
  }
  return suffix
}

export interface PluginRestOptions {
  method?: string
  body?: unknown
  upload?: { filename: string; contentType?: string; bytes: ArrayBuffer }
  timeoutMs?: number
}

const scope = () => {
  const { connectionId, profile } = $state.get()
  return { ...(profile ? { profile } : {}), ...(connectionId ? { connectionId } : {}) }
}

export const hermesApi = <T>(request: Record<string, unknown>): Promise<T> =>
  (window as any).hermesDesktop.api({ ...scope(), ...request })

export async function pluginRest<T>(pluginId: string, path: string, opts: PluginRestOptions = {}): Promise<T> {
  if (opts.upload) {
    throw new Error('ctx.rest uploads are not supported in Hermes Wings')
  }
  return hermesApi<T>({
    path: `/api/plugins/${pluginId}${suffixOf('pluginRest', path)}`,
    method: opts.method,
    body: opts.body,
    timeoutMs: opts.timeoutMs
  })
}

const MAX_REFUSED = 5
const STABLE_MS = 5_000

/** JSON frames with capped backoff; permission refusals stop it, a changed owner redials. */
export function pluginSocket(pluginId: string, path: string, onMessage: (data: unknown) => void): () => void {
  const suffix = suffixOf('pluginSocket', path)
  let socket: null | WebSocket = null
  let disposed = false
  let refused = 0
  let attempt = 0
  let timer = 0
  let generation = 0
  const key = () => JSON.stringify(scope())
  let owner = key()

  const retry = () => {
    window.clearTimeout(timer)
    if (!disposed && refused < MAX_REFUSED) {
      timer = window.setTimeout(dial, Math.min(30_000, 1_000 * 2 ** attempt++))
    }
  }

  async function dial() {
    const mine = ++generation
    try {
      const target = await (window as any).hermesDesktop.getPluginWsUrl({ ...scope(), pluginId, path: suffix })
      if (disposed || mine !== generation) {
        return
      }
      if (target?.refused) {
        refused += 1
        return retry()
      }
      if (!target?.wsUrl) {
        return retry()
      }
      const url = new URL(target.wsUrl, location.href)
      url.protocol = 'ws:'
      const ws = new WebSocket(url, target.protocols ?? [])
      let opened = 0
      socket = ws
      ws.onopen = () => (opened = Date.now())
      ws.onmessage = event => {
        try {
          onMessage(JSON.parse(String(event.data)))
        } catch (error) {
          console.error(`[plugins] ${pluginId}: socket message failed`, error)
        }
      }
      ws.onclose = () => {
        if (disposed || mine !== generation) {
          return
        }
        if (opened && Date.now() - opened >= STABLE_MS) {
          refused = attempt = 0
        } else if (opened) {
          refused += 1
        }
        retry()
      }
    } catch {
      if (mine === generation) {
        retry()
      }
    }
  }

  const unlisten = $state.listen(() => {
    if (owner !== key()) {
      owner = key()
      refused = attempt = 0
      generation += 1
      socket?.close()
      window.clearTimeout(timer)
      void dial()
    }
  })
  void dial()
  return () => {
    disposed = true
    generation += 1
    unlisten()
    window.clearTimeout(timer)
    socket?.close()
  }
}
