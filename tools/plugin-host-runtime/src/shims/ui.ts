/** Leaf stores the UI primitives read. */
import { atom } from 'nanostores'

import { providePortalPresentation } from '@/store/shell-presentation'

// store/shell-variant
export const $portalShell = atom(true)
export const usePortalShell = (): boolean => true
providePortalPresentation($portalShell)

// lib/keybinds/use-keybind-hint: native owns the shortcuts.
export const useKeybindHint = (_action: string): null | string => null

// lib/haptics
export type HapticIntent = string
export const triggerHaptic = (_intent?: string): void => undefined
export { openExternalLink } from './links'
