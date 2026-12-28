import { post } from '../native'

interface Input {
  id?: string
  kind?: string
  title?: string
  message?: string
  durationMs?: number
  action?: unknown
  onClick?: () => void
}

let seq = 0

/** In-app toast, drawn by native. */
export function notify(input: Input): string {
  const id = input.id ?? `plugin-toast-${++seq}`
  const text = (value: unknown) => (typeof value === 'string' ? value : undefined)
  post('toast', { kind: text(input.kind) ?? 'info', title: text(input.title), message: text(input.message) ?? '' })
  return id
}

export function notifyError(error: unknown, fallback: string): string {
  return notify({ kind: 'error', title: fallback, message: error instanceof Error ? error.message : String(error) })
}
