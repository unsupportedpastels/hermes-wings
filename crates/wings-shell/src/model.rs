//! Pure-data view models and action messages for the Portal shell chrome.
//!
//! All state transitions live in `wings-app` (or via the deterministic local
//! helpers on [`ShellState`]); views in this crate emit [`ShellAction`] values
//! through a caller-supplied [`ShellActionHandler`] without taking lateral
//! dependencies on other UI leaf crates.

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Window};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
pub use wings_protocol::core::status::{CacheMiss, allowance::RouteAllowance};
pub use wings_protocol::sidebar_model::SessionDotState as TabActivity;
use wings_tokens::generated::spacing;

pub use wings_ui::focus::ToastTone;

use crate::plugin_contrib::{PluginNavItem, PluginStatusItem, PluginTitlebarTool};
use crate::rail_order::NavPrefs;
pub use crate::rail_size::{RailAction, RailSize, clamp_rail_width};
pub use crate::status_version::ClientUpdateState;
pub use crate::tab_list::{TabList, TabListKey};
pub use crate::tab_types::{TabChat, TabDrop, TabSubmenu};

#[path = "state.rs"]
mod state;

pub use crate::toast_deck::ToastDeck;
pub use state::{ClosedTabEntry, MAX_CLOSED_TABS};

/// Maximum unread count rendered verbatim before clamping to `"99+"`.
pub const MAX_UNREAD_BADGE: usize = 99;
/// Maximum number of notification toasts retained in [`ShellState::toasts`].
pub const MAX_TOASTS: usize = 50;
/// Default number of workspace tabs kept directly visible before overflow.
pub const DEFAULT_MAX_VISIBLE_TABS: usize = 5;
/// Minimum resizable width of the docked sidebar pane in logical pixels.
pub const MIN_SIDEBAR_WIDTH: f32 = 240.0;
/// Maximum resizable width of the docked sidebar pane in logical pixels.
pub const MAX_SIDEBAR_WIDTH: f32 = 480.0;
/// Default width of the docked sidebar pane in logical pixels (`340.0`).
pub const DEFAULT_SIDEBAR_WIDTH_PX: f32 = spacing::SESSIONS_PANE_WIDTH;
/// Minimum resizable width of the docked overview pane in logical pixels.
pub const MIN_OVERVIEW_WIDTH: f32 = 300.0;
/// Maximum resizable width of the docked overview pane in logical pixels.
pub const MAX_OVERVIEW_WIDTH: f32 = 560.0;
/// Default width of the docked overview pane in logical pixels (`380.0`).
pub const DEFAULT_OVERVIEW_WIDTH_PX: f32 = spacing::PORTAL_TOOL_PANEL_WIDTH;

/// Shared callback handle dispatched by interactive shell controls.
pub type ShellActionHandler = Rc<dyn Fn(ShellAction, &mut Window, &mut App)>;

/// Wraps an action closure into a cloneable [`ShellActionHandler`].
pub fn action_handler(
    handler: impl Fn(ShellAction, &mut Window, &mut App) + 'static,
) -> ShellActionHandler {
    Rc::new(handler)
}

/// Top-level Portal navigation destinations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavDestination {
    #[default]
    Chats,
    Agents,
    Connections,
    Market,
    Library,
    Routines,
    Inbox,
    Notifications,
    Updates,
    Settings,
    Account,
    Onboarding,
    Plugins,
    LocalModels,
}

impl NavDestination {
    /// Every defined [`NavDestination`] variant in canonical order.
    pub const ALL: &'static [Self] = &[
        Self::Chats,
        Self::Agents,
        Self::Connections,
        Self::Market,
        Self::Library,
        Self::Routines,
        Self::Inbox,
        Self::Notifications,
        Self::Updates,
        Self::Settings,
        Self::Account,
        Self::Onboarding,
        Self::Plugins,
        Self::LocalModels,
    ];

    /// Stable lowercase identifier for element IDs and debug selectors.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Chats => "chats",
            Self::Agents => "agents",
            Self::Connections => "connections",
            Self::Market => "market",
            Self::Library => "library",
            Self::Routines => "routines",
            Self::Inbox => "inbox",
            Self::Notifications => "notifications",
            Self::Updates => "updates",
            Self::Settings => "settings",
            Self::Account => "account",
            Self::Onboarding => "onboarding",
            Self::Plugins => "plugins",
            Self::LocalModels => "local-models",
        }
    }

    /// Display label sourced from generated Portal copy where available.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Chats => strings::SIMPLIFIED_AGENTS_CHATS,
            Self::Agents => strings::PROFILES_TITLE,
            Self::Connections => strings::REDESIGN_CONNECTIONS_PAGE_TITLE,
            Self::Market => "Hermes Market",
            Self::Library => strings::SIMPLIFIED_AGENTS_LIBRARY,
            Self::Routines => strings::CRON_TITLE,
            Self::Inbox => strings::SIDEBAR_NAV_INBOX,
            Self::Notifications => strings::REDESIGN_DISCOVERY_TRAY_TITLE,
            Self::Updates => strings::REDESIGN_DISCOVERY_UPDATE_ITEM_ACTION,
            Self::Settings => strings::COMMAND_CENTER_SETTINGS,
            Self::Account => strings::REDESIGN_CONNECTIONS_SHEET_ACCOUNT,
            Self::Onboarding => "Onboarding",
            Self::Plugins => strings::SETTINGS_NAV_PLUGINS,
            Self::LocalModels => strings::SETTINGS_LOCAL_MODELS_TITLE,
        }
    }

    /// Returns `true` when this destination is rendered as a native GPUI surface.
    pub const fn is_native(self) -> bool {
        is_native_surface(self)
    }
}

/// Returns `true` for native Portal surfaces (`Chats`) and `false` for
/// secondary routes hosted outside the native conversation workspace.
pub const fn is_native_surface(destination: NavDestination) -> bool {
    matches!(destination, NavDestination::Chats)
}

/// Lifecycle phase of an available application or backend update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpdatePhase {
    Available,
    Installing,
    Ready,
}

impl UpdatePhase {
    /// Short label for the rail footer update row.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Available => strings::REDESIGN_DISCOVERY_UPDATE_ITEM_TITLE,
            Self::Installing => strings::UPDATES_STAGES_UPDATE,
            Self::Ready => strings::UPDATES_RESTART_TO_UPDATE,
        }
    }
}

/// View model for a single workspace tab in the top tab bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabItem {
    pub id: String,
    pub title: String,
    pub agent_label: Option<String>,
    pub active: bool,
    pub pinned: bool,
    pub closeable: bool,
    pub has_session: bool,
    pub working: bool,
    pub unread: bool,
    pub status: TabActivity,
}

impl TabItem {
    /// Creates a standard closeable workspace tab.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            agent_label: None,
            active: false,
            pinned: false,
            closeable: true,
            has_session: false,
            working: false,
            unread: false,
            status: TabActivity::Idle,
        }
    }
}

/// View model for the slim bottom Portal status bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusBarModel {
    pub host: Option<String>,
    pub user: Option<String>,
    pub context_used: Option<u64>,
    pub context_max: Option<u64>,
    pub context_pct: Option<f32>,
    pub context_estimated: bool,
    /// Pre-formatted 10-block context meter detail (e.g. `"[████░░░░░░] 44%"`).
    pub context_bar: Option<String>,
    /// Number of context compressions performed in the active session.
    pub compressions: Option<u64>,
    pub route_allowance: Option<RouteAllowance>,
    pub route_allowance_now_ms: Option<u64>,
    pub cache_live: bool,
    pub prompt_cache_label: Option<String>,
    pub cache_miss: Option<Arc<CacheMiss>>,
    pub cache_hit_pct: Option<f32>,
    pub tokens_per_sec: Option<f32>,
    pub running_timer: Option<String>,
    pub session_timer: Option<String>,
    pub plan_usage: Option<String>,
    pub system_resources: Option<String>,
    pub branch: Option<String>,
    pub cwd: Option<String>,
    /// True when the active session is folderless and should show the Home icon/label.
    pub cwd_is_home: bool,
    /// Optional project display name overriding the raw `cwd` path leaf.
    pub project_name: Option<String>,
    pub mode_label: Option<String>,
    pub approvals_off: bool,
    /// Connected, but the server has not said which mode the agent uses.
    pub approvals_unread: bool,
    /// A group room is open: each of its agents has its own mode.
    pub approvals_per_agent: bool,
    pub client_version: Option<String>,
    pub backend_version: Option<String>,
    /// Legacy shared update flag superseded by split client/backend fields below.
    pub update_available: bool,
    /// True when an update is waiting for the client application.
    pub client_update_available: bool,
    /// True when an update is waiting for the connected backend.
    pub backend_update_available: bool,
    /// Optional suffix appended to the client version chip (e.g. `"(+3)"` or `"(update)"`).
    pub client_update_hint: Option<String>,
    pub client_update_state: ClientUpdateState,
    /// Optional suffix appended to the backend version chip (e.g. `"(+3)"` or `"(update)"`).
    pub backend_update_hint: Option<String>,
    pub plugin_status_items: Vec<PluginStatusItem>,
}

/// View model for an actionable row inside the command palette overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandItem {
    pub id: String,
    pub label: String,
    pub category: Option<String>,
    pub description: Option<String>,
    pub icon: Option<Icon>,
    pub shortcut: Vec<String>,
    /// Extra words that find this row and are never shown.
    pub keywords: Vec<String>,
    pub enabled: bool,
    /// The shortcut action whose current keys the row shows.
    pub action: Option<&'static str>,
    /// The page listing this row; `None` is the first list.
    pub page: Option<PalettePage>,
    /// The page this row opens instead of running.
    pub to: Option<PalettePage>,
    /// Listed only once something is typed.
    pub typed_only: bool,
    /// The palette stays open after the row runs.
    pub keep_open: bool,
    /// The current choice of its list.
    pub active: bool,
    /// A short note after the label.
    pub detail: Option<String>,
    /// The note is a state this row changes, not a plain fact.
    pub detail_is_state: bool,
    /// What the row does while Cmd or Ctrl is held.
    pub mod_label: Option<String>,
}

/// Where a right-click hit nothing in particular.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyPlace {
    /// The rail, the status bar and pages.
    Chrome,
    Chat,
    ChatList,
}

/// A list inside the command palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PalettePage {
    Theme,
    ColorMode,
    Settings,
}

impl CommandItem {
    /// Creates an enabled command palette entry.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            category: None,
            description: None,
            icon: None,
            shortcut: Vec::new(),
            keywords: Vec::new(),
            enabled: true,
            action: None,
            page: None,
            to: None,
            typed_only: false,
            keep_open: false,
            active: false,
            detail: None,
            detail_is_state: false,
            mod_label: None,
        }
    }
}

/// View model for a single notification toast in the toast stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastItem {
    pub id: String,
    pub title: String,
    pub message: Option<String>,
    pub tone: ToastTone,
    pub dismissible: bool,
    pub action_label: Option<String>,
    pub action_command: Option<String>,
    /// A second `(label, command)` button after the first.
    pub second_action: Option<(String, String)>,
    /// The full text behind a short message, folded away until asked for.
    pub detail: Option<ToastDetail>,
    /// Stays until the user closes it, whatever its tone.
    pub stays: bool,
    /// Says why an answer to a question on screen did not go out, so it shows beside the question.
    pub about_question: bool,
}

/// What sits behind a toast's "Details".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToastDetail {
    pub text: String,
    pub open: bool,
    pub copied: bool,
}

impl ToastItem {
    /// Creates a dismissible toast notification with the given semantic tone.
    pub fn new(id: impl Into<String>, title: impl Into<String>, tone: ToastTone) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            message: None,
            tone,
            dismissible: true,
            action_label: None,
            action_command: None,
            second_action: None,
            detail: None,
            stays: false,
            about_question: false,
        }
    }

    /// Adds the full text behind "Details".
    pub fn with_detail(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.detail = Some(ToastDetail {
            text,
            ..ToastDetail::default()
        });
        self
    }

    /// Keeps the toast until the user closes it.
    pub fn staying(mut self) -> Self {
        self.stays = true;
        self
    }

    /// Shows the toast even beside an open question.
    pub fn about_question(mut self) -> Self {
        self.about_question = true;
        self
    }

    /// Attaches an inline action button emitting [`ShellAction::RunCommand`].
    pub fn with_action(mut self, label: impl Into<String>, command: impl Into<String>) -> Self {
        self.action_label = Some(label.into());
        self.action_command = Some(command.into());
        self
    }

    /// Attaches a second button after [`Self::with_action`]'s.
    pub fn with_second_action(
        mut self,
        label: impl Into<String>,
        command: impl Into<String>,
    ) -> Self {
        self.second_action = Some((label.into(), command.into()));
        self
    }
}

/// View model for a single notification row rendered inside the bell popover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationTrayRow {
    pub id: String,
    pub title: String,
    pub description: String,
    pub action_label: Option<String>,
    /// Relative time shown at the card's bottom edge.
    pub when: Option<String>,
    pub unseen: bool,
}

/// What was read and dismissed in the bell popover, as `{item}@{announcement}` tokens
/// (`store/notification-tray.ts`). A new announcement has a new token, so it is news again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayLedger {
    /// `true` once the saved tokens were read from disk.
    pub loaded: bool,
    pub seen: Vec<String>,
    pub dismissed: Vec<String>,
}

/// Semantic tone for a free-tier notification tray card pill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FreeTierNoticeTone {
    #[default]
    Neutral,
    Warning,
    Danger,
    Success,
}

/// Optional view model for the `free-tier-notice` tray card (`dismissible: None` means `true`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FreeTierNoticeCard {
    pub title: String,
    pub body: Option<String>,
    pub badge: Option<String>,
    pub tone: FreeTierNoticeTone,
    pub cta_label: Option<String>,
    pub cta_url: Option<String>,
    pub dismissible: Option<bool>,
    pub unseen: bool,
}

/// Optional view model for the `mobile-app` tray card (CTA mounts only for valid portal URLs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MobileAppNoticeCard {
    pub cta_url: Option<String>,
    pub offer_cloud: bool,
    pub unseen: bool,
}

/// Which introduction or question the bell opened over the chat (`first-time-splash.tsx`,
/// `check-in.tsx`, `usage-stats-dialog.tsx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuidanceDialog {
    Introduction,
    CheckIn,
    UsageStats,
}

/// Which guidance the bell may offer now, and the dialog on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuidanceState {
    pub open: Option<GuidanceDialog>,
    /// Two chats have had a task finish and the question was not answered yet.
    pub check_in_due: bool,
    /// The focused agent has not answered the usage-stats question.
    pub usage_stats_due: bool,
    /// The card in the sidebar asks it, so the bell does not.
    pub usage_card_shown: bool,
    /// The card was closed, so only the bell asks.
    pub usage_card_closed: bool,
    /// An earlier version could save "No thanks" unseen: say why it asks again.
    pub usage_stats_reask: bool,
    /// An answer is being saved.
    pub saving: bool,
}

/// Pure-data snapshot driving the Portal shell frame and overlays.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellState {
    pub active_nav: NavDestination,
    pub rail_collapsed: bool,
    pub rail: RailSize,
    pub sidebar_open: bool,
    /// The wide dock places the chat list after the stage. Sheet sides stay fixed.
    pub panes_flipped: bool,
    pub narrow: crate::narrow::Narrow,
    pub sidebar_width: f32,
    pub overview_open: bool,
    pub overview_width: f32,
    pub status_bar_open: bool,
    pub show_tab_bar: bool,
    /// User preference hiding the chat tab strip (`None` until chosen or restored).
    pub tab_bar_hidden: Option<bool>,
    pub is_macos: bool,
    /// This window draws its own minimize, maximize and close buttons.
    pub window_controls: bool,
    pub show_inbox: bool,
    pub inbox_unread: usize,
    /// How many agents wait for an answer in a chat that is not on screen.
    pub agents_waiting: usize,
    /// How many routines need the user.
    pub routines_attention: usize,
    pub unread_notifications: usize,
    pub notifications_open: bool,
    pub notification_items: Vec<NotificationTrayRow>,
    pub tray_ledger: TrayLedger,
    pub guidance: GuidanceState,
    pub free_tier_notice: Option<FreeTierNoticeCard>,
    pub mobile_app_notice: Option<MobileAppNoticeCard>,
    pub update_phase: Option<UpdatePhase>,
    /// Other machines the waiting update is for; empty when it is this gateway's own.
    pub update_machines: Vec<String>,
    pub tabs: Vec<TabItem>,
    pub pinned_tab_ids: HashSet<String>,
    pub closed_tabs: Vec<ClosedTabEntry>,
    pub active_context_label: Option<String>,
    pub tab_menu_open: bool,
    /// Set while the open tab menu is the `+N` list.
    pub tab_list: Option<TabList>,
    /// The switch-to-tab keys are held down.
    pub tab_numbers: bool,
    pub tab_menu_anchor: Option<(f32, f32)>,
    pub tab_context_menu: Option<String>,
    /// Where a right-click on empty space opened its menu.
    pub empty_menu: Option<(EmptyPlace, f32, f32)>,
    pub tab_context_anchor: Option<(f32, f32)>,
    /// The chat behind the open tab menu.
    pub tab_chat: TabChat,
    pub max_visible_tabs: usize,
    pub status_bar: StatusBarModel,
    pub hidden_items: BTreeSet<String>,
    /// The order the user gave the status bar's chips; empty is the shipped one.
    pub status_order: Vec<String>,
    pub status_lift: Option<crate::status_order::StatusLift>,
    /// Bumped when the active chat/agent/machine changes or a turn ends so chip width floors reset.
    pub status_bar_scope: u64,
    pub status_bar_menu: Option<(f32, f32)>,
    /// What [`Self::status_bar_menu`] shows when a chip opened it.
    pub chip_menu: Option<crate::chip_menu::ChipMenu>,
    pub context_usage_panel: Option<(f32, f32)>,
    pub command_palette_open: bool,
    pub command_query: String,
    pub command_selected_index: usize,
    pub command_page: Option<PalettePage>,
    /// Cmd or Ctrl is held while the palette is open.
    pub command_mod_held: bool,
    pub commands: Vec<CommandItem>,
    pub toasts: Vec<ToastItem>,
    pub toast_deck: ToastDeck,
    pub plugin_nav_items: Vec<PluginNavItem>,
    /// What plugins ask of the rail's order, first one first.
    pub nav_prefs: Vec<NavPrefs>,
    pub plugin_titlebar_tools: Vec<PluginTitlebarTool>,
    pub active_plugin_route: Option<String>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            active_nav: NavDestination::Chats,
            rail_collapsed: false,
            rail: RailSize::default(),
            sidebar_open: true,
            panes_flipped: false,
            narrow: crate::narrow::Narrow::default(),
            sidebar_width: DEFAULT_SIDEBAR_WIDTH_PX,
            overview_open: false,
            overview_width: DEFAULT_OVERVIEW_WIDTH_PX,
            status_bar_open: true,
            show_tab_bar: true,
            tab_bar_hidden: None,
            is_macos: cfg!(target_os = "macos"),
            window_controls: false,
            show_inbox: true,
            inbox_unread: 0,
            agents_waiting: 0,
            routines_attention: 0,
            unread_notifications: 0,
            notifications_open: false,
            notification_items: Vec::new(),
            tray_ledger: TrayLedger::default(),
            guidance: GuidanceState::default(),
            free_tier_notice: None,
            mobile_app_notice: None,
            update_phase: None,
            update_machines: Vec::new(),
            tabs: Vec::new(),
            pinned_tab_ids: HashSet::new(),
            closed_tabs: Vec::new(),
            active_context_label: None,
            tab_menu_open: false,
            tab_list: None,
            tab_numbers: false,
            tab_menu_anchor: None,
            tab_context_menu: None,
            empty_menu: None,
            tab_context_anchor: None,
            tab_chat: TabChat::default(),
            max_visible_tabs: DEFAULT_MAX_VISIBLE_TABS,
            status_bar: StatusBarModel::default(),
            hidden_items: crate::status_bar::default_hidden_status_items(),
            status_order: Vec::new(),
            status_lift: None,
            status_bar_scope: 0,
            status_bar_menu: None,
            chip_menu: None,
            context_usage_panel: None,
            command_palette_open: false,
            command_query: String::new(),
            command_selected_index: 0,
            command_page: None,
            command_mod_held: false,
            commands: Vec::new(),
            toasts: Vec::new(),
            toast_deck: ToastDeck::default(),
            plugin_nav_items: Vec::new(),
            nav_prefs: Vec::new(),
            plugin_titlebar_tools: Vec::new(),
            active_plugin_route: None,
        }
    }
}

/// Actions emitted by interactive Portal shell views.
#[derive(Clone, Debug, PartialEq)]
pub enum ShellAction {
    /// Moves the palette's highlight to the row under the pointer.
    HighlightCommand(usize),
    /// Leaves a nested palette page.
    CommandPaletteBack,
    OpenEmptyMenu(EmptyPlace, f32, f32),
    DismissEmptyMenu,
    SelectNav(NavDestination),
    /// The pointer rests on the button of a page, or left it.
    PointAtNav(Option<NavDestination>),
    SelectTab(String),
    NewTab,
    CloseTab(String),
    /// Opens the menu of a tab, at the pointer when there is one.
    OpenTabMenu(String, Option<(f32, f32)>),
    DismissTabMenu,
    TogglePinTab(String),
    CloseOtherTabs(String),
    CloseTabsToRight(String),
    ReopenClosedTab,
    /// Tabs were dragged and let go.
    DropTabs {
        ids: Vec<String>,
        to: TabDrop,
    },
    ToggleSidebar,
    ToggleOverview,
    ToggleRail,
    Rail(RailAction),
    OpenCommandPalette,
    CloseCommandPalette,
    ToggleTabMenu,
    /// Opens or closes the `+N` list of all tabs.
    ToggleTabList,
    /// Lights a row of that list.
    PointAtTab(usize),
    RunCommand(String),
    DismissToast(String),
    /// Closes every toast.
    ClearToasts,
    /// Unfolds or folds the stack of toasts.
    ToggleToasts,
    /// The pointer came over the toasts, or left them.
    HoverToasts(bool),
    ToggleToastDetail(String),
    CopyToastDetail(String),
    ToggleStatusBar,
    /// Flips the user's tab-strip preference ([`ShellState::tab_bar_hidden`]).
    ToggleTabBar,
    ToggleContextUsagePanel(Option<(f32, f32)>),
    CloseContextUsagePanel,
    ResizeSidebar(f32),
    ResizeOverview(f32),
    ResetPaneWidths,
    /// A chip was pressed: open its menu at this window position.
    OpenChipMenu(crate::chip_menu::ChipMenuKind, (f32, f32)),
    /// The pointer is on a row of the open chip menu or of its submenu.
    HoverChipMenu {
        index: usize,
        sub: bool,
    },
    PickChipMenu(String),
    CloseChipMenu,
    /// The pointer touched a window edge that has a panel behind it.
    TouchEdge(crate::narrow::Side),
    /// The pointer left the panel open over the chat.
    LeaveSheet,
    CloseSheet,
    /// Opens a page of Settings.
    OpenSettingsRoute(&'static str),
    OpenPluginRoute(String),
    InvokePluginStatus {
        plugin_id: String,
        item_id: String,
    },
    InvokePluginTitlebarTool {
        plugin_id: String,
        item_id: String,
    },
}

fn clamp_pane_width(width_px: f32, min: f32, max: f32, default: f32) -> f32 {
    if width_px.is_finite() {
        width_px.clamp(min, max)
    } else {
        default
    }
}

/// Clamps a sidebar width to `[MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH]`, returning
/// [`DEFAULT_SIDEBAR_WIDTH_PX`] for `NaN` or infinity.
pub fn clamp_sidebar_width(width_px: f32) -> f32 {
    clamp_pane_width(
        width_px,
        MIN_SIDEBAR_WIDTH,
        MAX_SIDEBAR_WIDTH,
        DEFAULT_SIDEBAR_WIDTH_PX,
    )
}

/// Clamps an overview width to `[MIN_OVERVIEW_WIDTH, MAX_OVERVIEW_WIDTH]`, returning
/// [`DEFAULT_OVERVIEW_WIDTH_PX`] for `NaN` or infinity.
pub fn clamp_overview_width(width_px: f32) -> f32 {
    clamp_pane_width(
        width_px,
        MIN_OVERVIEW_WIDTH,
        MAX_OVERVIEW_WIDTH,
        DEFAULT_OVERVIEW_WIDTH_PX,
    )
}

/// Formats an unread count badge, returning `None` for zero and `"99+"` above 99.
pub fn format_unread_badge(count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if count > MAX_UNREAD_BADGE {
        Some(format!("{MAX_UNREAD_BADGE}+"))
    } else {
        Some(count.to_string())
    }
}

/// Starts the id of a palette entry that opens a chat.
pub const CHAT_COMMAND_PREFIX: &str = "chat:";

/// Starts a command that acts on a tab's chat: `tab:<verb>:<tab id>`.
pub const TAB_COMMAND_PREFIX: &str = "tab:";

/// Quantization bucket for `Live` reset countdowns (`format_resets_in` is minute-granular).
pub const ALLOWANCE_LIVE_BUCKET_MS: u64 = 60_000;
/// Quantization bucket for `Stale` allowance readings (`15s`).
pub const ALLOWANCE_STALE_BUCKET_MS: u64 = 15_000;

/// Returns the refresh/quantization bucket for `allowance`, or `None` when static.
pub fn allowance_clock_bucket_ms(allowance: &RouteAllowance) -> Option<u64> {
    use wings_protocol::core::status::allowance::RouteAllowanceState as S;
    match &allowance.state {
        S::Unavailable => None,
        S::Stale { .. } => Some(ALLOWANCE_STALE_BUCKET_MS),
        S::Live { windows } => windows
            .iter()
            .any(|w| w.resets_at_ms.is_some())
            .then_some(ALLOWANCE_LIVE_BUCKET_MS),
    }
}

#[cfg(test)]
pub(crate) fn noop_action_handler() -> ShellActionHandler {
    action_handler(|_, _, _| {})
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
