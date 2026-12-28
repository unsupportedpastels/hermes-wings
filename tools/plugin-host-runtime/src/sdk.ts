/**
 * `@hermes/plugin-sdk` for Hermes Wings. Everything here is Desktop's own source unless it comes from `./`.
 * A name Desktop exports and this file does not makes `import { name }` fail to link, so that plugin is refused
 * with the missing name in the message. `sdk-coverage.json` (written by build.mjs) lists them.
 */
export * from './areas'
export { host } from './host'
export { COMPOSER_AREAS } from '@/app/chat/composer/contrib'
export { ListRow, ToggleRow } from '@/app/settings/primitives'
export { StatusDot, type StatusTone } from '@/components/status-dot'
export { Badge } from '@/components/ui/badge'
export { Button } from '@/components/ui/button'
export { Checkbox } from '@/components/ui/checkbox'
export { Codicon } from '@/components/ui/codicon'
export { ColorSwatches } from '@/components/ui/color-swatches'
export { ConfirmDialog } from '@/components/ui/confirm-dialog'
export {
  ContextMenu,
  ContextMenuCheckboxItem,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger
} from '@/components/ui/context-menu'
export { CopyButton } from '@/components/ui/copy-button'
export { DecodeText } from '@/components/ui/decode-text'
export {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger
} from '@/components/ui/dialog'
export { DisclosureCaret } from '@/components/ui/disclosure-caret'
export {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger
} from '@/components/ui/dropdown-menu'
export { EmptyState } from '@/components/ui/empty-state'
export { ErrorState } from '@/components/ui/error-state'
export { FadeScroll } from '@/components/ui/fade-scroll'
export { GlyphSpinner } from '@/components/ui/glyph-spinner'
export { Input } from '@/components/ui/input'
export { Kbd, KbdGroup } from '@/components/ui/kbd'
export { Loader } from '@/components/ui/loader'
export { LogView } from '@/components/ui/log-view'
export { PixelIcon } from '@/components/ui/pixel-icon'
export { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
export { RowButton } from '@/components/ui/row-button'
export { frameSandboxFor, SandboxedFrame } from '@/components/ui/sandboxed-frame'
export { ScrollArea } from '@/components/ui/scroll-area'
export { SearchField } from '@/components/ui/search-field'
export { SegmentedControl } from '@/components/ui/segmented-control'
export {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue
} from '@/components/ui/select'
export { Separator } from '@/components/ui/separator'
export { Skeleton } from '@/components/ui/skeleton'
export { Switch } from '@/components/ui/switch'
export { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
export { Textarea } from '@/components/ui/textarea'
export { Tip, Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
export { Contribute } from '@/contrib/react/contribute'
export { pluginSettingsHref, SETTINGS_PLUGINS_AREA } from '@/contrib/settings-pages'
export { useGrabScroll } from '@/hooks/use-grab-scroll'
export { translateNow, useI18n, usePluginI18n } from '@/i18n'
export { createBudgetedLoop } from '@/lib/budgeted-loop'
export { CHAT_OVERLAY_AREA, useChatOverlay } from '@/lib/chat-overlay'
export { writeClipboardText } from '@/lib/clipboard'
export * as icons from '@/lib/icons'
export { isImeComposing, isSubmitEnter } from '@/lib/ime'
export { formatModifierToken, isEditableTarget, OVERLAY_SURFACE as OVERLAY_SURFACE_SELECTOR } from '@/lib/keybinds/combo'
export { LruCache } from '@/lib/lru-cache'
export { PROFILE_SWATCHES, profileColor, profileColorSoft } from '@/lib/profile-color'
export { coarseElapsed, fmtDateTime, fmtDayTime, formatAgo, relativeTime } from '@/lib/time'
export { DEFAULT_REASONING_EFFORT, REASONING_EFFORT_VALUES, REASONING_EFFORTS, reasoningEffortLabel } from '@/lib/reasoning-effort'
export { cn } from '@/lib/utils'
export { hexToOklch, hueDelta, maxChroma, mixOklab, normalizeHex, oklchToHex, oklchToSrgb255, readableOn } from '@/themes/color'
export { APPROVAL_RESPOND_TIMEOUT_MS, compactNumber, randomUuid } from '@hermes/shared'
export { contrastRatio } from '@hermes/shared/color'
export { PROFILE_ID_ARG_RE } from '@hermes/shared/profile-id'
export { useStore as useValue } from '@nanostores/react'
export { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
export { atom, computed } from 'nanostores'
export { queryClient } from './query'

/** Wings has no haptic engine door; Desktop's call is also silent on hardware without one. */
export const haptic = (_kind?: string): void => undefined
export { openExternalLink } from './shims/links'

export { useComposerSession } from './composer-session'
/** Wings always draws the Portal design. */
export { usePortalShell } from './shims/ui'
