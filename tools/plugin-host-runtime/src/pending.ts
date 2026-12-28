/**
 * What plugin code still has going on: timers, requests, listeners. A plugin with any of it could register something
 * later, so its page must stay. Everything here is seen when it happens; nothing is guessed from a plugin's source.
 *
 * Host code uses the same functions, so each call is told apart by its stack: only the runtime's own file is on it.
 */
const g = globalThis as any
const own = new URL(import.meta.url).href.split('?')[0]
const live = new Map<number, string>()
/** Things that never end as far as this file can tell. */
const lasting = new Set<string>()
let last = 0
/** Located frames below a wrapped function that nothing visible called. */
let bare = 0

function frames(): string[] {
  const limit = (Error as any).stackTraceLimit
  ;(Error as any).stackTraceLimit = 200
  const stack = new Error().stack ?? ''
  ;(Error as any).stackTraceLimit = limit
  return stack.split('\n').filter(line => /:\d+:\d+\)?$/.test(line))
}

/** Files of the app itself: this one, and the overlay script native puts into the page. */
const trusted = new Set([own])
let learning = false
const fileOf = (line: string) => line.replace(/:\d+:\d+\)?$/, '').replace(/^.*[(@ ]/, '')

/** Runs app code that lives outside this file, before any plugin is loaded, and remembers where it lives. */
export function trust<T>(run: () => T): T {
  learning = true
  try {
    return run()
  } finally {
    learning = false
  }
}

/** Native's own calls into the page have a place of their own, too. */
export function trustCaller(): void {
  frames().forEach(line => line.includes('blob:') || trusted.add(fileOf(line)))
}

function byPlugin(): boolean {
  const all = frames()
  if (learning) {
    all.forEach(line => trusted.add(fileOf(line)))
    return false
  }
  return all.length <= bare || !all.every(line => !line.includes('blob:') && trusted.has(fileOf(line)))
}

/** Marks something as going on; the result ends it. */
export function begin(what: string): () => void {
  const id = ++last
  live.set(id, what)
  return () => void live.delete(id)
}

export function until(what: string, result: unknown): void {
  if (typeof (result as PromiseLike<unknown> | undefined)?.then === 'function') {
    const end = begin(what)
    ;(result as Promise<unknown>).then(end, end)
  }
}

/** Names of what is still going on, or `[]`. */
export const pending = (): string[] => [...new Set([...live.values(), ...lasting])]

/** `listen`-like function whose result ends it. */
export function tracked<F extends (...args: any[]) => () => void>(what: string, real: F): F {
  return function (this: unknown, ...args: any[]) {
    const off = real.apply(this, args)
    if (!byPlugin()) {
      return off
    }
    const end = begin(what)
    return () => {
      end()
      off()
    }
  } as F
}

export function timers(set: string, clear: string, repeats: boolean): void {
  const start = g[set]
  const stop = g[clear]
  if (!start) {
    return
  }
  const ends = new Map<number, () => void>()
  g[set] = (run: any, ...rest: any[]) => {
    if (!byPlugin()) {
      return start.call(g, run, ...rest)
    }
    const end = begin('a timer')
    const id = start.call(
      g,
      (...args: unknown[]) => {
        if (!repeats) {
          ends.delete(id)
          end()
        }
        return typeof run === 'function' ? run(...args) : g.eval(run)
      },
      ...rest
    )
    ends.set(id, end)
    return id
  }
  g[clear] = (id: number) => {
    ends.get(id)?.()
    ends.delete(id)
    stop.call(g, id)
  }
}

function wrap(owner: any, name: string, note: (result: unknown) => void): void {
  const at = owner && Object.getOwnPropertyDescriptor(owner, name)
  if (typeof at?.value !== 'function' || !at.configurable) {
    return
  }
  const real = at.value
  const value = function (this: unknown, ...args: unknown[]) {
    const result = real.apply(this, args)
    if (byPlugin()) {
      note(result)
    }
    return result
  }
  Object.defineProperty(owner, name, { ...at, value })
}

/** Constructors whose objects call back for as long as they like. */
function constructors(names: string[]): void {
  for (const name of names) {
    const Real = g[name]
    if (typeof Real !== 'function') {
      continue
    }
    g[name] = new Proxy(Real, {
      construct(target, args, self) {
        if (byPlugin()) {
          lasting.add(name)
        }
        return Reflect.construct(target, args, self)
      }
    })
  }
}

function listeners(): void {
  const proto = EventTarget.prototype
  const { addEventListener: add, removeEventListener: remove } = proto
  const ends = new WeakMap<object, Map<string, () => void>>()
  const functions = new WeakMap<object, number>()
  const keyOf = (type: string, fn: object, options: any) => {
    if (!functions.has(fn)) {
      functions.set(fn, ++last)
    }
    return `${type}\n${functions.get(fn)}\n${Boolean(typeof options === 'object' ? options?.capture : options)}`
  }
  proto.addEventListener = function (type: string, fn: any, options?: any) {
    add.call(this, type, fn, options)
    if (fn && byPlugin()) {
      const target = (this ?? window) as object
      const mine = ends.get(target) ?? new Map<string, () => void>()
      ends.set(target, mine)
      const key = keyOf(type, fn, options)
      if (!mine.has(key)) {
        mine.set(key, begin('an event listener'))
      }
    }
  }
  proto.removeEventListener = function (type: string, fn: any, options?: any) {
    remove.call(this, type, fn, options)
    if (fn) {
      const mine = ends.get((this ?? window) as object)
      const key = keyOf(type, fn, options)
      mine?.get(key)?.()
      mine?.delete(key)
    }
  }
}

/** Every platform object a plugin can get at: `on…` handlers, and methods that answer later. */
function platform(): void {
  const owners = new Set<any>([g])
  for (const name of Object.getOwnPropertyNames(g)) {
    if (/^[A-Z]/.test(name) && !/^(Promise|React)/.test(name)) {
      const proto = Object.getOwnPropertyDescriptor(g, name)?.value?.prototype
      if (proto && Object.prototype.toString.call(proto) !== '[object Object]') {
        owners.add(proto)
      }
    }
  }
  for (const owner of owners) {
    for (const [name, at] of Object.entries(Object.getOwnPropertyDescriptors(owner)) as [string, PropertyDescriptor][]) {
      if (at.set && at.configurable && /^on[a-z]+$/.test(name)) {
        const set = at.set
        Object.defineProperty(owner, name, {
          ...at,
          set(value) {
            set.call(this, value)
            if (value && byPlugin()) {
              lasting.add('an event handler')
            }
          }
        })
      }
    }
  }
  const later = (result: unknown) => until('a request', result)
  wrap(g, 'fetch', later)
  wrap(g, 'createImageBitmap', later)
  const answers = ['SubtleCrypto', 'CacheStorage', 'Cache', 'Blob', 'Response', 'Request', 'FontFace', 'FontFaceSet', 'LockManager']
  answers.push('Clipboard', 'Permissions', 'StorageManager', 'ServiceWorkerContainer', 'HTMLImageElement', 'HTMLMediaElement')
  answers.push('Navigator', 'MediaDevices', 'AudioContext', 'OfflineAudioContext', 'ReadableStreamDefaultReader', 'Element', 'Animation')
  for (const name of answers) {
    const proto = g[name]?.prototype
    Object.getOwnPropertyNames(proto ?? {}).forEach(method => method !== 'constructor' && wrap(proto, method, later))
  }
  const forever = (what: string) => () => void lasting.add(what)
  wrap(g.IDBFactory?.prototype, 'open', forever('a database'))
  wrap(g.XMLHttpRequest?.prototype, 'send', forever('a request'))
  wrap(g.MessagePort?.prototype, 'postMessage', forever('a message port'))
  for (const method of ['getCurrentPosition', 'watchPosition']) {
    wrap(g.Geolocation?.prototype, method, forever('a request'))
  }
  // A script, frame or image put into the page works on its own.
  const inserts = { Element: ['append', 'prepend', 'before', 'after', 'replaceWith', 'replaceChildren', 'insertAdjacentElement', 'insertAdjacentHTML'], Node: ['appendChild', 'insertBefore', 'replaceChild'] }
  for (const [name, methods] of Object.entries(inserts)) {
    methods.forEach(method => wrap(g[name].prototype, method, forever('a page element')))
  }
}

timers('setTimeout', 'clearTimeout', false)
timers('setInterval', 'clearInterval', true)
timers('requestIdleCallback', 'cancelIdleCallback', false)
listeners()
platform()
constructors(['WebSocket', 'EventSource', 'Worker', 'SharedWorker', 'BroadcastChannel', 'MutationObserver', 'ResizeObserver'])
constructors(['IntersectionObserver', 'PerformanceObserver', 'Notification', 'FinalizationRegistry'])

// How a timer started by nobody in sight looks: `promise.then(setTimeout.bind(null, run))`.
const count = { get: () => void (bare = Math.max(bare, frames().length)) }
void Promise.resolve().then(count.get.bind(null)).then(() => (bare += 1))
