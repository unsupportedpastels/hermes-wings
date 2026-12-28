/** Message channel between the plugin host document and the native app. */
import { trustCaller } from './pending'

type Json = Record<string, unknown>
type Handler = (payload: any) => void

interface Boot {
  handlers: string[]
  storage: Record<string, string>
  decisions: Record<string, boolean>
  state: Json
  theme: Json
  version: string
  quietAfterMs?: number
}

const g = globalThis as any
export const boot: Boot = Object.assign(
  { handlers: [], storage: {}, decisions: {}, state: {}, theme: {}, version: '' },
  g.__wingsPluginHostBoot
)

let seq = 0
const pending = new Map<string, { resolve: (v: any) => void; reject: (e: Error) => void; timer?: number }>()
const handlers = new Map<string, Handler>()

export function post(op: string, payload: Json = {}): boolean {
  const message = { type: 'guest.pluginHost', payload: { ...payload, op } }
  const wk = g.webkit?.messageHandlers
  for (const name of boot.handlers) {
    if (typeof wk?.[name]?.postMessage === 'function') {
      wk[name].postMessage(JSON.stringify(message))
      return true
    }
  }
  if (typeof g.chrome?.webview?.postMessage === 'function') {
    g.chrome.webview.postMessage(message)
    return true
  }
  return false
}

/** One request, one reply. `timeoutMs` 0 waits for as long as the user takes (pickers). */
export function call<T = any>(op: string, payload: Json = {}, timeoutMs = 30_000): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const id = `ph-${++seq}`
    const entry: { resolve: (v: any) => void; reject: (e: Error) => void; timer?: number } = { resolve, reject }
    if (timeoutMs > 0) {
      entry.timer = window.setTimeout(() => {
        pending.delete(id)
        reject(new Error(`Request timed out: ${op}`))
      }, timeoutMs)
    }
    pending.set(id, entry)
    if (!post(op, { ...payload, id })) {
      window.clearTimeout(entry.timer)
      pending.delete(id)
      reject(new Error('Hermes Wings bridge unavailable'))
    }
  })
}

/** Whether an answer from native is still on its way. */
export const unanswered = (): boolean => pending.size > 0

export function on(type: string, handler: Handler): void {
  handlers.set(type, handler)
}

function settle(p: any): void {
  const entry = pending.get(String(p.id))
  if (!entry) {
    return
  }
  pending.delete(String(p.id))
  window.clearTimeout(entry.timer)
  if (p.ok) {
    entry.resolve(p.value)
  } else {
    entry.reject(Object.assign(new Error(p.error?.message ?? p.error ?? 'Request failed'), p.error))
  }
}

function receive(raw: any): void {
  trustCaller()
  const message = typeof raw === 'string' ? JSON.parse(raw) : raw
  if (message?.type === 'reply') {
    settle(message.payload)
  } else {
    handlers.get(message?.type)?.(message.payload)
  }
}

Object.defineProperty(g, '__wingsPluginHostRecv', { value: receive })
g.chrome?.webview?.addEventListener?.('message', (event: any) => receive(event?.data))
