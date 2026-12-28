/** `host.settings`: the same seven settings as Desktop (sdk/settings.ts), stored and applied by native. */
import { atom, computed } from 'nanostores'

import { call } from './native'
import { $state } from './state'

interface Setting {
  accepts: (value: unknown) => boolean
  /** From the stored text; anything unreadable is the default, as on Desktop. */
  read: (raw: string | undefined) => unknown
  write?: (value: any) => null | string
}

const oneOf = (values: readonly unknown[]) => (value: unknown) => values.includes(value)
const flag = (initial: boolean): Setting => ({
  accepts: value => typeof value === 'boolean',
  read: raw => (raw === 'true' ? true : raw === 'false' ? false : initial)
})
const choice = (first: string, ...others: string[]): Setting => ({
  accepts: oneOf([first, ...others]),
  read: raw => (raw !== undefined && others.includes(raw) ? raw : first)
})
const SCALES = [90, 100, 110, 125, 150, 175]

const SETTINGS: Record<string, Setting> = {
  'backdrop.v1': flag(false),
  chatTextScale: {
    accepts: oneOf(SCALES),
    read: raw => SCALES.find(scale => scale === Number(raw)) ?? 110,
    write: value => (value === 110 ? null : String(value))
  },
  'composerPopout.gesturesEnabled': flag(true),
  'intro-splash.v1': flag(true),
  'reasoning.collapsedByDefault': flag(true),
  sessionListDensity: choice('compact', 'comfortable', 'detailed'),
  tabStripDefault: { ...choice('auto', 'always', 'never'), write: value => (value === 'auto' ? null : value) }
}

const settingFor = (key: string): Setting => {
  if (!Object.hasOwn(SETTINGS, key)) {
    throw new Error(`Unsupported desktop setting: ${key}`)
  }
  return SETTINGS[key]
}

/** Written here, not yet confirmed by native. */
const $pending = atom<Record<string, null | string>>({})
const $raw = computed([$state, $pending], (state, pending): Record<string, null | string> => ({
  ...state.settings,
  ...pending
}))
const valueOf = (key: string) => settingFor(key).read($raw.get()[key] ?? undefined)

export const desktopSettings = {
  get: valueOf,
  set(key: string, value: unknown): void {
    const setting = settingFor(key)
    if (!setting.accepts(value)) {
      throw new Error(`Invalid value for desktop setting: ${key}`)
    }
    const raw = setting.write ? setting.write(value) : String(value)
    $pending.set({ ...$pending.get(), [key]: raw })
    const settled = () => {
      const { [key]: _, ...rest } = $pending.get()
      $pending.set(rest)
    }
    void call('setSetting', { key, value: raw }).then(settled, settled)
  },
  subscribe(key: string, listener: (value: any) => void): () => void {
    settingFor(key)
    return computed($raw, () => valueOf(key)).subscribe(value => listener(value))
  }
}
