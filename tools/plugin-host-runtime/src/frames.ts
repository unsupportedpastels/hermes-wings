/**
 * Animation frames for plugins. While nothing of this document is on screen native turns them down to one a second:
 * drawing costs next to nothing then, and code that waits for a frame (a message handler, say) still gets there.
 */
import { boot, on } from './native'
import { timers } from './pending'

const SLOW_MS = 1_000
const realRequest = window.requestAnimationFrame.bind(window)
const realCancel = window.cancelAnimationFrame.bind(window)

let shown = boot.state.shown !== false
let last = 0
let real = 0
let timer = 0
const waiting = new Map<number, FrameRequestCallback>()

function run(now: number): void {
  realCancel(real)
  clearTimeout(timer)
  real = timer = 0
  const due = [...waiting]
  waiting.clear()
  for (const [id, callback] of due) {
    // An earlier callback of this frame may have cancelled a later one.
    if (!cancelled.delete(id)) {
      try {
        callback(now)
      } catch (error) {
        reportError(error)
      }
    }
  }
  cancelled.clear()
}
const cancelled = new Set<number>()

function schedule(): void {
  if (!waiting.size || real || timer) {
    return
  }
  if (shown) {
    real = realRequest(run)
  }
  // Also behind real frames: the system stops those for a window nobody can see.
  timer = window.setTimeout(() => run(performance.now()), SLOW_MS)
}

window.requestAnimationFrame = callback => {
  waiting.set(++last, callback)
  schedule()
  return last
}
window.cancelAnimationFrame = id => {
  if (!waiting.delete(id)) {
    cancelled.add(id)
  }
}

timers('requestAnimationFrame', 'cancelAnimationFrame', false)

function show(next: boolean): void {
  shown = next
  document.documentElement.toggleAttribute('data-wings-unseen', !next)
  realCancel(real)
  clearTimeout(timer)
  real = timer = 0
  schedule()
}
show(shown)
on('shown', (next: boolean) => show(next === true))
