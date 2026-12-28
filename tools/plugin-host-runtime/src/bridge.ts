/** The subset of the Desktop shell bridge that plugin code and the plugin loader use. */
import { boot, call, on } from './native'

const fileListeners = new Set<(p: any) => void>()
const pluginFilesListeners = new Set<(p: any) => void>()
on('previewFileChanged', p => fileListeners.forEach(fn => fn(p)))
on('pluginFilesChanged', p => pluginFilesListeners.forEach(fn => fn(p)))

const bridge = <T = any>(method: string, args: unknown[], timeoutMs?: number) =>
  call<T>('bridge', { method, args }, timeoutMs)

const subscribe = (set: Set<(p: any) => void>) => (fn: (p: any) => void) => {
  set.add(fn)
  return () => void set.delete(fn)
}

async function readPluginSource(path: string) {
  const res = await bridge('readPluginSourceTicket', [path])
  if (typeof res?.ticket !== 'string') {
    throw new Error(res?.message || res?.error || 'Plugin source is unavailable')
  }
  const reply = await fetch('/__wings_plugin_source', {
    cache: 'no-store',
    headers: { 'x-wings-plugin-ticket': res.ticket }
  })
  if (!reply.ok) {
    throw new Error(`Failed to read plugin source (${reply.status})`)
  }
  return { byteSize: res.byteSize, path: res.path ?? path, text: await reply.text(), truncated: false }
}

export const hermesDesktop: any = {
  api: (request: any) => call('api', { request }, (request?.timeoutMs ?? 30_000) + 5_000),
  desktopPluginsRoot: () => bridge('desktopPluginsRoot', []),
  readDir: (path: string) => bridge('readDir', [path]),
  readFileText: (path: string) => bridge('readFileText', [path]),
  readPluginSource,
  watchDirectory: (path: string) => bridge('watchDirectory', [path]),
  watchPreviewFile: (path: string) => bridge('watchPreviewFile', [path]),
  stopPreviewFileWatch: (id: string) => bridge('stopPreviewFileWatch', [id]),
  onPreviewFileChanged: subscribe(fileListeners),
  reconcileDesktopPlugins: () => bridge('reconcileDesktopPlugins', []),
  pluginFiles: {
    request: (id: string, labels?: unknown) => bridge('pluginFiles.request', [id, labels ?? {}], 0),
    grants: (id: string) => bridge('pluginFiles.grants', [id]),
    revoke: (id: string, folder?: string) => bridge('pluginFiles.revoke', folder === undefined ? [id] : [id, folder]),
    op: (id: string, request: unknown) => bridge('pluginFiles.op', [id, request], 120_000),
    onChanged: subscribe(pluginFilesListeners)
  },
  openExternal: async (url: string) => {
    const res = await call('openExternal', { url })
    if (res?.ok === false) {
      throw new Error(String(res.error ?? 'Could not open link'))
    }
  },
  revealPath: (path: string) => bridge('revealPath', [path]),
  selectPaths: (options?: unknown) => call('selectPaths', { options: options ?? {} }, 0),
  selectSavePath: (options?: unknown) => call('selectSavePath', { options: options ?? {} }, 0),
  writeClipboard: (text: string) => call('writeClipboard', { text: String(text) }),
  spellcheckDictionary: (op: string, word: string) => bridge('spellcheckDictionary', [op, word]),
  getPluginWsUrl: (target: any) => call('pluginSocket', { target }),
  getConnection: async () => ({ authMode: 'native', baseUrl: location.origin, mode: boot.state.mode ?? 'remote' })
}

Object.defineProperty(window, 'hermesDesktop', { value: hermesDesktop, configurable: true })
