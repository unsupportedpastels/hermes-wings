/**
 * Tells native when nobody needs this page while its plugins are not looked at: they added settings pages and nothing
 * else, and nothing of theirs is still going on that could add more. Native then closes it until such a page is opened.
 */
import { $pluginRecords } from '@/contrib/plugins-store'
import { registry } from '@/contrib/registry'
import { SETTINGS_PLUGINS_AREA } from '@/contrib/settings-pages'

import { boot, post, unanswered } from './native'
import { $page } from './pages'
import { pending } from './pending'
import { queryClient } from './query'
import { listening } from './shims/events'

const AFTER_LOAD_MS = boot.quietAfterMs ?? 30_000
const AFTER_PAGE_MS = 1_000

/** Raw entries, including those a `when` hides for now. */
const areas = () => [...((registry as any).byArea as Map<string, unknown[]>).keys()]
let timer = 0
let opened = false
let told = ''

function reasons(): string[] {
  const others = areas().filter(area => area !== SETTINGS_PLUGINS_AREA)
  const cache = queryClient.getQueryCache()
  const busy = unanswered() || queryClient.isFetching() || queryClient.isMutating() || cache.hasListeners()
  const broken = Object.values($pluginRecords.get()).some(record => record.status === 'error')
  return [...others, ...pending(), ...(broken ? ['a plugin that did not load'] : []), ...(listening() ? ['gateway events'] : []), ...(busy ? ['a request'] : [])]
}

function check(): void {
  timer = 0
  if ($page.get()) {
    return
  }
  const why = reasons()
  const key = why.join()
  if (!why.length || key !== told) {
    told = key
    post('quiet', { fresh: !opened, why })
  }
  if (why.length && !areas().some(area => area !== SETTINGS_PLUGINS_AREA)) {
    wait(AFTER_LOAD_MS)
  }
}

function wait(ms: number): void {
  window.clearTimeout(timer)
  timer = window.setTimeout(check, ms)
}

export function startQuiet(): void {
  registry.subscribe(() => wait(AFTER_LOAD_MS))
  $page.listen(page => {
    opened ||= Boolean(page)
    if (!page) {
      wait(AFTER_PAGE_MS)
    }
  })
  wait(AFTER_LOAD_MS)
}
