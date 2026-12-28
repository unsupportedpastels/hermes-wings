/** Small app stores that plugin.ts reaches for and that Wings answers natively or not at all. */
import { atom } from 'nanostores'

import { post } from '../native'

import { unsupported } from './unsupported'

// store/native-notifications
export interface PluginNativeNotificationInput {
  title: string
  body?: string
}
export type PluginNotificationAction = unknown
export function dispatchPluginNativeNotification(pluginId: string, input: PluginNativeNotificationInput): void {
  post('nativeNotify', { pluginId, title: String(input?.title ?? ''), body: String(input?.body ?? '') })
}

// store/pet, store/pet-plugin-messages: no pet in Wings, which is what `visible: false` tells a plugin.
export const $petActive = atom(false)
export type PetMessageTone = string
export interface PetSayOptions {
  id?: string
  ttlMs?: number
}
export const clearPetMessages = (_plugin: string, _id?: string): void => undefined
export const sayPetMessage = (_plugin: string, _name: string, _text: string, _options?: PetSayOptions) => () =>
  undefined

// store/plugin-preview-grants
export const forgetPluginPreviewAccess = (_id: string): void => undefined

// contrib/plugin-preview
export interface PluginPreview {
  executeJavaScript: (code: string) => Promise<unknown>
}
export const createPluginPreview = (_id: string, _capabilities: readonly string[]): PluginPreview => ({
  executeJavaScript: async () => ({ ok: false, reason: 'unavailable', error: unsupported('ctx.preview').message })
})

// lib/keybinds/plugin-actions
export type PluginAppActionId = string
export interface PluginAppActionInfo {
  id: string
  label: string
  category: string
}
export type PluginRunActionResult = { ok: true } | { ok: false; reason: string; error: string }
export const listPluginAppActions = (): PluginAppActionInfo[] => []
export const runPluginAppAction = (_plugin: string, id: string): PluginRunActionResult => ({
  ok: false,
  reason: 'unavailable',
  error: unsupported(`ctx.runAction("${id}")`).message
})
