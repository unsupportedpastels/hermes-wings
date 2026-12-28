/** Area ids whose Desktop modules pull in the whole app; the strings are the public contract. */
export const PANES_AREA = 'panes'
export const STATUSBAR_AREAS = { left: 'statusBar.left', right: 'statusBar.right' } as const
export const TITLEBAR_AREAS = { center: 'titleBar.center', left: 'titleBar.left', right: 'titleBar.right' } as const
export const ROUTES_AREA = 'routes'
export const SIDEBAR_NAV_AREA = 'sidebar.nav'
export const KEYBINDS_AREA = 'keybinds'
export const THEMES_AREA = 'themes'
export const PALETTE_AREA = 'palette'
export const SIDEBAR_PROFILE_GROUP_HEADER_AREA = 'sidebar.profileGroup.header'
export const WORKSPACE_PAGE_HEADER_AREA = 'workspace.pageHeader'
export const MODEL_MENU_ROW_AREA = 'modelMenu.row'
export const SIDEBAR_NAV_PREFS_AREA = 'sidebarNav.prefs'
export const KANBAN_CARD_AREAS = { badges: 'kanban.card.badges' } as const
export { CHAT_EMPTY_AREA } from '@/lib/chat-empty'
export { CHAT_HEADER_IDENTITY_AREA } from '@/lib/chat-header-identity'
export { SESSION_ROW_AREAS } from '@/lib/session-row-slots'
export { TOOL_MEDIA_RENDERER_AREA } from '@/lib/tool-media-renderers'
export { TRANSCRIPT_DIRECTIVE_AREA } from '@/lib/transcript-directives'
