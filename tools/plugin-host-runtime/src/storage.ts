/** The loopback origin changes between launches, so localStorage is seeded from and mirrored to native. */
import { boot, post } from './native'

/** Plugin choices are owned by native; the loader reads them from its usual key. */
const DECISIONS_KEY = 'hermes.desktop.pluginDecisions.v2'

const area = window.localStorage
const proto = Storage.prototype
const real = { set: proto.setItem, remove: proto.removeItem, clear: proto.clear }
let changes: Record<string, null | string> = {}
let timer = 0

export function flush(): void {
  window.clearTimeout(timer)
  timer = 0
  if (Object.keys(changes).length) {
    post('storage', { changes })
    changes = {}
  }
}

function note(key: string, value: null | string): void {
  if (key === DECISIONS_KEY) {
    return
  }
  changes[key] = value
  timer ||= window.setTimeout(flush, 150)
}

real.clear.call(area)
for (const [key, value] of Object.entries(boot.storage)) {
  try {
    real.set.call(area, key, value)
  } catch {
    // Quota: the native copy still holds the value.
  }
}

proto.setItem = function (key: string, value: string) {
  real.set.call(this, key, value)
  if (this === area) {
    note(String(key), String(value))
  }
}
proto.removeItem = function (key: string) {
  real.remove.call(this, key)
  if (this === area) {
    note(String(key), null)
  }
}
proto.clear = function () {
  if (this === area) {
    Object.keys(area).forEach(key => note(key, null))
  }
  real.clear.call(this)
}
window.addEventListener('pagehide', flush)
real.set.call(area, DECISIONS_KEY, JSON.stringify(boot.decisions))
