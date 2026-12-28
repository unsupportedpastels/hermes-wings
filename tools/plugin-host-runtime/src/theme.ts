/**
 * Puts the native theme on the document the way Desktop's `applyTheme` (themes/context.tsx) does: same
 * attributes and same `--theme-*` / `--dt-*` seeds, from Desktop's own palettes. The stylesheet derives every
 * `--ui-*` and `--portal-*` variable from them. The app stores that module also writes are not bundled.
 */
import { ensureContrast } from '@hermes/shared/color'

import { registry } from '@/contrib/registry'
import { harmonize, readableInk } from '@/themes/color'
import { BUILTIN_THEMES, DEFAULT_TYPOGRAPHY, PORTAL_SKIN_NAME } from '@/themes/presets'
import { retintTheme } from '@/themes/retint'
import { type DesktopTheme, isValidTheme } from '@/themes/types'

import { THEMES_AREA } from './areas'

export interface NativeTheme {
  accentColor?: null | string
  resolvedMode?: string
  skin?: string
}

const SOLID_INK = '#fcfcfc'

/** A theme a plugin contributes, unless a built-in one has its name. */
const contributed = (name: string) =>
  registry
    .getArea(THEMES_AREA)
    .map(c => c.data)
    .find((theme): theme is DesktopTheme => isValidTheme(theme) && theme.name === name)

let last: NativeTheme = {}
registry.subscribe(() => {
  // The plugin that owns the theme in use loads after the first paint.
  if (last.skin && !BUILTIN_THEMES[last.skin] && document.documentElement.dataset.hermesTheme !== last.skin && contributed(last.skin)) {
    applyTheme(last)
  }
})

export function applyTheme(next: NativeTheme): void {
  last = next
  const { accentColor, resolvedMode, skin } = next
  const root = document.documentElement
  const dark = resolvedMode !== 'light'
  const base = BUILTIN_THEMES[skin ?? ''] ?? contributed(skin ?? '') ?? BUILTIN_THEMES[PORTAL_SKIN_NAME]
  const palette = { ...base, colors: (dark && base.darkColors) || base.colors }
  const c = (accentColor ? retintTheme(palette, accentColor) : palette).colors
  const midground = c.midground ?? c.ring
  const type = { ...DEFAULT_TYPOGRAPHY, ...base.typography }

  root.style.setProperty('color-scheme', dark ? 'dark' : 'light')
  root.dataset.shell = 'portal'
  root.dataset.hermesTheme = base.name
  root.dataset.hermesMode = dark ? 'dark' : 'light'
  root.toggleAttribute('data-custom-skin', base.name !== PORTAL_SKIN_NAME)
  root.classList.toggle('dark', dark)

  const vars: Record<string, string> = {
    '--theme-foreground': c.foreground,
    '--theme-primary': c.primary,
    '--theme-secondary': c.secondary,
    '--theme-accent-soft': c.accent,
    '--theme-midground': midground,
    '--theme-warm': c.primary,
    '--theme-background-seed': c.background,
    '--theme-sidebar-seed': c.sidebarBackground ?? c.background,
    '--theme-card-seed': c.card,
    '--theme-elevated-seed': c.popover,
    '--theme-bubble-seed': c.userBubble ?? c.popover,
    '--theme-mix-chrome': dark ? '74%' : '92%',
    '--theme-mix-sidebar': '100%',
    '--theme-mix-card': dark ? '38%' : '22%',
    '--theme-mix-elevated': dark ? '46%' : '28%',
    '--theme-mix-bubble': dark ? '46%' : '0%',
    '--dt-primary-foreground': c.primaryForeground,
    '--dt-secondary-foreground': c.secondaryForeground,
    '--dt-accent-foreground': c.accentForeground,
    '--dt-border': c.border,
    '--dt-input': c.input,
    '--dt-ring': c.ring,
    '--dt-muted': c.muted,
    '--dt-midground-foreground': c.midgroundForeground ?? readableInk(midground),
    '--dt-primary-solid': ensureContrast(c.primary, SOLID_INK, 4.5),
    '--dt-primary-solid-foreground': SOLID_INK,
    '--dt-composer-ring': c.composerRing ?? midground,
    '--dt-destructive': c.destructive,
    '--dt-destructive-foreground': c.destructiveForeground,
    '--dt-sidebar-border': c.sidebarBorder ?? c.border,
    '--dt-user-bubble-border': c.userBubbleBorder ?? c.border,
    '--ui-success': harmonize('#10b981', midground, 0.25),
    '--dt-font-sans': type.fontSans,
    '--dt-font-mono': type.fontMono,
    '--noise-opacity-mul': dark ? 'calc(0.04 / 0.21)' : 'calc(0.34 / 0.21)'
  }
  for (const [name, value] of Object.entries(vars)) {
    root.style.setProperty(name, value)
  }
}
