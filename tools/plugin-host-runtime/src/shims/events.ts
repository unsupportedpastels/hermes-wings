/** Desktop's event tap, plus a count so native forwards gateway events only while somebody listens. */
import * as real from 'reference:contrib/events'
import type { GatewayEventListener } from 'reference:contrib/events'

import { post } from '../native'
import { until } from '../pending'

export type { GatewayEventListener } from 'reference:contrib/events'
export const { emitGatewayEvent } = real

let tracker: ((dispose: () => void) => void) | null = null
const counts = new Map<string, number>()
export const listening = (): boolean => counts.size > 0
const report = () => post('events', { types: [...counts.keys()] })

export function onGatewayEvent(type: string, listener: GatewayEventListener): () => void {
  const dispose = real.onGatewayEvent(type, listener)
  let live = true
  counts.set(type, (counts.get(type) ?? 0) + 1)
  if (counts.get(type) === 1) {
    report()
  }
  const release = () => {
    if (!live) {
      return
    }
    live = false
    dispose()
    const left = (counts.get(type) ?? 1) - 1
    if (left > 0) {
      counts.set(type, left)
    } else {
      counts.delete(type)
      report()
    }
  }
  tracker?.(release)
  return release
}

export function trackGatewayEventDisposers<T>(track: (dispose: () => void) => void, register: () => T): T {
  const previous = tracker
  tracker = track
  try {
    const result = register()
    until('an unfinished start', result)
    return result
  } finally {
    tracker = previous
  }
}
