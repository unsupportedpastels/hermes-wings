//! State model, visibility gates, filtering helpers, and UI actions for the
//! Portal right-hand Overview panel.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, ClickEvent, Window};
use wings_protocol::chat_items::{
    ArtifactKind, ChatItem, ChatItemsSummary, ScreenTone, overview_screen_visible,
    overview_show_add_routine,
};

use crate::screen_thumb::ScreenThumbnail;

/// Shared callback wrapper used internally by Overview view builders.
pub type ActionHandler = Rc<dyn Fn(OverviewAction, &mut Window, &mut App)>;

/// Builds a GPUI click handler that dispatches `action` to `handler`.
pub(crate) fn on_click_action(
    handler: &ActionHandler,
    action: OverviewAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |_, window, cx| handler(action.clone(), window, cx)
}

/// Active filter selection for the chat-scoped Items section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ItemFilter {
    #[default]
    All,
    Files,
    Links,
}

impl ItemFilter {
    /// Returns whether `item` matches this filter.
    pub const fn matches(self, item: &ChatItem) -> bool {
        match self {
            Self::All => true,
            Self::Files => !matches!(item.kind, ArtifactKind::Link),
            Self::Links => matches!(item.kind, ArtifactKind::Link),
        }
    }
}

/// Compact display model for a single agent-scoped routine row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoutineRowModel {
    pub id: String,
    pub name: String,
    pub schedule_label: String,
    pub enabled: bool,
    pub last_run_label: Option<String>,
    pub failed: bool,
    pub overdue: bool,
    /// The latest run, when it finished with a result to show.
    pub result: Option<RoutineResult>,
}

/// A finished routine run that delivered something (`latestRoutineResult`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoutineResult {
    pub execution_id: String,
    /// ISO 8601, as the gateway sent it (`last_run_at`).
    pub finished_at: String,
}

impl RoutineRowModel {
    /// Combines the schedule and optional last-run label into one subtitle line.
    pub fn subtitle(&self) -> String {
        let schedule = self.schedule_label.trim();
        let last_run = self
            .last_run_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (schedule.is_empty(), last_run) {
            (false, Some(last)) => format!("{schedule} · {last}"),
            (false, None) => schedule.to_owned(),
            (true, Some(last)) => last.to_owned(),
            (true, None) => String::new(),
        }
    }

    /// Returns `true` when the row should display a warning or failure indicator dot.
    pub const fn has_warning(&self) -> bool {
        self.failed || self.overdue
    }
}

/// Identity, live status, and screen capability snapshot for the active agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentOverviewModel {
    pub profile: String,
    pub display_name: String,
    pub status_label: String,
    pub is_busy: bool,
    pub bot_mode_loaded: bool,
    pub screen_tone: Option<ScreenTone>,
    pub screen_status_label: String,
    pub screen_running: bool,
    pub owner_connection_id: Option<String>,
}

impl AgentOverviewModel {
    /// Returns the explicit `screen_status_label` when non-empty, falling back
    /// to the protocol caption for `screen_tone`.
    pub fn effective_screen_status_label(&self) -> &str {
        let trimmed = self.screen_status_label.trim();
        if !trimmed.is_empty() {
            trimmed
        } else if let Some(tone) = self.screen_tone {
            tone.caption()
        } else {
            ScreenTone::Off.caption()
        }
    }
}

/// Compact display model for a pending item waiting on the user inside the
/// Overview `Needs you` section (`519585b:overview-pane.tsx:80-83, 102-153`).
///
/// Canonical `kind` values match Desktop's `useNeedsItems` sources:
/// `"approval"`, `"clarify"`, `"sudo"`, and `"secret"`. The compact Portal row
/// displays [`Self::display_title`] on a single truncated line; `subtitle`,
/// `kind`, and `session_id` remain available for `fixture_loader` /
/// `live_project` wiring and follow-up review navigation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NeedsYouItem {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub session_id: String,
}

impl NeedsYouItem {
    /// Returns the single-line label rendered in the `Needs you` row
    /// (`overview-pane.tsx:568`), falling back to `subtitle` when `title` is blank.
    pub fn display_title(&self) -> &str {
        let title = self.title.trim();
        if !title.is_empty() {
            title
        } else {
            self.subtitle.as_deref().map(str::trim).unwrap_or_default()
        }
    }

    /// Returns the trimmed `session_id` navigation target for
    /// [`OverviewAction::OpenNeedsYou`], or `""` for unscoped prompts with no
    /// session (never falling back to the prompt `id`).
    pub fn review_target(&self) -> &str {
        self.session_id.trim()
    }
}

/// Canonical section key for `Needs you` in [`OverviewState::collapsed_sections`].
pub const SECTION_NEEDS_YOU: &str = "needs_you";
/// Canonical section key for `Screen` in [`OverviewState::collapsed_sections`].
pub const SECTION_SCREEN: &str = "screen";
/// Canonical section key for `Routines` in [`OverviewState::collapsed_sections`].
pub const SECTION_ROUTINES: &str = "routines";
/// Canonical section key for `Items` in [`OverviewState::collapsed_sections`].
pub const SECTION_ITEMS: &str = "items";
/// Canonical section key for `Context` in [`OverviewState::collapsed_sections`].
pub const SECTION_CONTEXT: &str = "context";

/// Supported raster image formats for [`OverviewAvatar`].
///
/// Strictly excludes SVG and other non-raster formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverviewAvatarFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl OverviewAvatarFormat {
    /// Parses a raster image MIME type (ignoring surrounding whitespace, ASCII
    /// case, and optional parameters such as `;base64`). Never accepts SVG.
    pub fn from_mime(mime: &str) -> Option<Self> {
        let essence = mime.split(';').next()?.trim();
        if essence.eq_ignore_ascii_case("image/png") {
            Some(Self::Png)
        } else if essence.eq_ignore_ascii_case("image/jpeg")
            || essence.eq_ignore_ascii_case("image/jpg")
        {
            Some(Self::Jpeg)
        } else if essence.eq_ignore_ascii_case("image/webp") {
            Some(Self::Webp)
        } else if essence.eq_ignore_ascii_case("image/gif") {
            Some(Self::Gif)
        } else {
            None
        }
    }
}

/// Optional custom appearance override for the Overview `88x88` `AgentOrb`
/// (sourced from `profiles.get_asset` and `ui_meta["hermes-bots"]`).
///
/// All fields are optional. Strictly accepts raster `image/png`, `image/jpeg`,
/// `image/jpg`, `image/webp`, and `image/gif` via [`OverviewAvatarFormat::from_mime`].
/// When `None` on [`OverviewState::avatar_override`], resting fixtures use the
/// exact default profile-hashed orb.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverviewAvatar {
    pub color: Option<String>,
    pub shape: Option<u16>,
    pub image_mime: Option<String>,
    pub image_bytes: Option<Arc<[u8]>>,
}

/// Provenance of a cached remote list. The revision alone identifies a rendered switch;
/// never include an address or an account fingerprint in an element ID.
#[derive(PartialEq, Eq)]
pub struct RoutineSource {
    pub revision: u64,
    pub address: String,
    pub identity: [u8; 32],
    pub profiles: HashMap<String, String>,
}

impl std::fmt::Debug for RoutineSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutineSource")
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// A live list belongs to a machine and profile, not just to a job id. Other machines
/// carry their machine key in `profile`; `connection` identifies this window's gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutineScope {
    pub connection: String,
    pub profile: String,
    pub generation: u64,
    pub tab: Option<(u64, u64)>,
    pub revision: u64,
}

/// Per-window switch state, independent of shared authoritative rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRoutine {
    pub generation: u64,
    pub target: String,
    pub id: String,
    pub source: Option<Arc<RoutineSource>>,
    pub visible: bool,
}

/// Complete view state rendered by the Portal right-hand Overview panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverviewState {
    pub agent: AgentOverviewModel,
    pub active_connection_id: Option<String>,
    pub avatar_override: Option<OverviewAvatar>,
    pub screen_thumbnail: Option<ScreenThumbnail>,
    pub needs_you: Vec<NeedsYouItem>,
    pub routines_failure: bool,
    pub routine_scope: Option<Arc<RoutineScope>>,
    pub routine_sources: HashMap<String, Arc<RoutineSource>>,
    pub pending_routines: Vec<PendingRoutine>,
    pub routines: Vec<RoutineRowModel>,
    pub items: ChatItemsSummary,
    pub item_filter: ItemFilter,
    pub collapsed_sections: HashSet<String>,
    /// `true` while the header's three-dot menu is open.
    pub more_open: bool,
}

impl OverviewState {
    pub(crate) fn routine_card_id(&self) -> gpui::SharedString {
        let Some(s) = &self.routine_scope else {
            return "overview-routines".into();
        };
        format!(
            "overview-routines-{}-{}-{:?}-{:?}-{}",
            s.generation, s.revision, s.tab, s.connection, s.profile
        )
        .into()
    }

    /// Bind the action before a tab switch or a refresh can replace this row.
    pub fn routine_toggle(&self, row: &RoutineRowModel) -> OverviewAction {
        match &self.routine_scope {
            Some(scope) => OverviewAction::ToggleOwnedRoutine {
                scope: Arc::clone(scope),
                id: row.id.clone(),
                enabled: row.enabled,
            },
            None => OverviewAction::ToggleRoutine(row.id.clone()),
        }
    }

    pub(crate) fn routine_handler(
        &self,
        row: &RoutineRowModel,
        handler: &ActionHandler,
    ) -> Option<ActionHandler> {
        let pending = &self.pending_routines;
        if pending.iter().any(|p| p.visible && p.id == row.id) {
            return None;
        }
        let handler = Rc::clone(handler);
        let toggle = self.routine_toggle(row);
        Some(Rc::new(move |action, window, cx| match action {
            OverviewAction::ToggleRoutine(_) => handler(toggle.clone(), window, cx),
            other => handler(other, window, cx),
        }))
    }

    /// Returns `true` when `section` is collapsed (default `false` when empty).
    pub fn is_section_collapsed(&self, section: &str) -> bool {
        let key = section.trim();
        !key.is_empty() && self.collapsed_sections.contains(key)
    }

    /// Toggles whether `section` is collapsed and returns the new collapsed state.
    /// Blank section names are ignored and return `false`.
    pub fn toggle_section(&mut self, section: &str) -> bool {
        let key = section.trim();
        if key.is_empty() {
            return false;
        }
        if self.collapsed_sections.remove(key) {
            false
        } else {
            self.collapsed_sections.insert(key.to_owned());
            true
        }
    }

    /// Applies pure local state transitions for an [`OverviewAction`], returning
    /// `true` when state changed. Unknown IDs and host-owned actions (navigation,
    /// opening items/sessions, closing the panel, creating routines) are safe
    /// no-ops returning `false`.
    pub fn apply_action(&mut self, action: &OverviewAction) -> bool {
        match action {
            OverviewAction::SetItemFilter(filter) => {
                if self.item_filter == *filter {
                    false
                } else {
                    self.item_filter = *filter;
                    true
                }
            }
            OverviewAction::ToggleRoutine(id) => {
                let Some(row) = self.routines.iter_mut().find(|r| r.id == *id) else {
                    return false;
                };
                row.enabled = !row.enabled;
                true
            }
            OverviewAction::ToggleMore => {
                self.more_open = !self.more_open;
                true
            }
            OverviewAction::Close => std::mem::take(&mut self.more_open),
            OverviewAction::AddTool
            | OverviewAction::OpenAgent
            | OverviewAction::OpenNeedsYou(_)
            | OverviewAction::StartScreen
            | OverviewAction::OpenScreen
            | OverviewAction::OpenRoutines
            | OverviewAction::AddRoutine
            | OverviewAction::RetryRoutines
            | OverviewAction::ToggleOwnedRoutine { .. }
            | OverviewAction::SelectRoutine(_)
            | OverviewAction::OpenItem(_)
            | OverviewAction::ManageMembers
            | OverviewAction::OpenPurpose => false,
        }
    }

    /// Returns `true` when the `Needs you` section must render (`overview-pane.tsx:561`).
    pub fn shows_needs_you(&self) -> bool {
        !self.needs_you.is_empty()
    }

    /// Returns `true` when the capability-gated Screen subsection must render.
    pub fn shows_screen(&self) -> bool {
        overview_screen_visible(self.agent.bot_mode_loaded, self.agent.screen_tone)
    }

    /// Returns `true` when the Routines header `+` button must render.
    pub fn shows_add_routine(&self) -> bool {
        overview_show_add_routine(
            self.agent.owner_connection_id.as_deref(),
            self.active_connection_id.as_deref(),
            self.routines_failure,
        )
    }

    /// Returns `true` when the Items filter pills must render (`item_kinds_len > 1`).
    pub fn shows_item_filters(&self) -> bool {
        self.items.show_filter_pills()
    }

    /// Returns the active filter, automatically resetting to [`ItemFilter::All`]
    /// when fewer than two item kinds are present.
    pub fn effective_item_filter(&self) -> ItemFilter {
        if self.shows_item_filters() {
            self.item_filter
        } else {
            ItemFilter::All
        }
    }

    /// Returns the chat-scoped items visible under [`Self::effective_item_filter`].
    pub fn filtered_items(&self) -> Vec<&ChatItem> {
        let filter = self.effective_item_filter();
        self.items
            .items
            .iter()
            .filter(|item| filter.matches(item))
            .collect()
    }
}

/// User actions emitted by interactive controls inside the Overview panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverviewAction {
    Close,
    /// Opens the menu of tools the panel can show.
    AddTool,
    /// Opens or closes the header's three-dot menu.
    ToggleMore,
    OpenAgent,
    OpenNeedsYou(String),
    StartScreen,
    OpenScreen,
    OpenRoutines,
    AddRoutine,
    RetryRoutines,
    ToggleRoutine(String),
    ToggleOwnedRoutine {
        scope: Arc<RoutineScope>,
        id: String,
        enabled: bool,
    },
    SelectRoutine(String),
    SetItemFilter(ItemFilter),
    OpenItem(String),
    /// Changes who is in the open group chat.
    ManageMembers,
    /// Opens the purpose and notes of the open group chat.
    OpenPurpose,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(id: &str, kind: ArtifactKind, label: &str, value: &str, badge: &str) -> ChatItem {
        ChatItem {
            id: id.to_owned(),
            kind,
            value: value.to_owned(),
            href: value.to_owned(),
            label: label.to_owned(),
            badge: badge.to_owned(),
            session_id: "chat-1".to_owned(),
            timestamp_ms: 1_797_552_000_000,
        }
    }

    fn summary_from_items(items: Vec<ChatItem>) -> ChatItemsSummary {
        let web_count = items
            .iter()
            .filter(|i| matches!(i.kind, ArtifactKind::Link))
            .count();
        let file_count = items.len() - web_count;
        ChatItemsSummary {
            items,
            file_count,
            web_count,
        }
    }

    #[test]
    fn screen_gate_hides_plain_agents_and_shows_bot_agent() {
        let mut plain = OverviewState {
            agent: AgentOverviewModel {
                profile: "default".into(),
                display_name: "Hermes".into(),
                status_label: "Ready".into(),
                bot_mode_loaded: false,
                screen_tone: Some(ScreenTone::Live),
                ..AgentOverviewModel::default()
            },
            ..OverviewState::default()
        };
        assert!(!plain.shows_screen());

        plain.agent.bot_mode_loaded = true;
        for hidden_tone in [
            None,
            Some(ScreenTone::Unsupported),
            Some(ScreenTone::Unavailable),
            Some(ScreenTone::Unknown),
        ] {
            plain.agent.screen_tone = hidden_tone;
            assert!(
                !plain.shows_screen(),
                "expected Screen hidden for {hidden_tone:?}"
            );
        }

        let atlas = OverviewState {
            agent: AgentOverviewModel {
                profile: "atlas".into(),
                display_name: "Atlas".into(),
                status_label: "Ready".into(),
                bot_mode_loaded: true,
                screen_tone: Some(ScreenTone::Off),
                screen_status_label: ScreenTone::Off.caption().into(),
                screen_running: false,
                ..AgentOverviewModel::default()
            },
            ..OverviewState::default()
        };
        assert!(atlas.shows_screen());
        assert_eq!(atlas.agent.effective_screen_status_label(), "Screen is off");
    }

    #[test]
    fn add_routine_gate_follows_connection_match_and_failure() {
        let base = |owner: Option<&str>, active: Option<&str>, failed: bool| OverviewState {
            agent: AgentOverviewModel {
                owner_connection_id: owner.map(str::to_owned),
                ..AgentOverviewModel::default()
            },
            active_connection_id: active.map(str::to_owned),
            routines_failure: failed,
            ..OverviewState::default()
        };

        assert!(base(Some("local"), Some("local"), false).shows_add_routine());
        assert!(base(None, Some("local"), false).shows_add_routine());
        assert!(!base(Some("remote-1"), Some("local"), false).shows_add_routine());
        assert!(!base(Some("local"), Some("local"), true).shows_add_routine());
        assert!(!base(None, Some("local"), true).shows_add_routine());
    }

    #[test]
    fn item_filter_pills_and_filtering_behave_as_specified() {
        let mut mixed = Vec::new();
        for i in 0..4 {
            mixed.push(make_item(
                &format!("f-{i}"),
                ArtifactKind::File,
                &format!("report-{i}.json"),
                &format!("/srv/workspaces/out/report-{i}.json"),
                "JSON",
            ));
        }
        for i in 0..2 {
            mixed.push(make_item(
                &format!("img-{i}"),
                ArtifactKind::Image,
                &format!("shot-{i}.png"),
                &format!("/srv/workspaces/out/shot-{i}.png"),
                "PNG",
            ));
        }
        for i in 0..30 {
            mixed.push(make_item(
                &format!("l-{i}"),
                ArtifactKind::Link,
                &format!("note-{i}"),
                &format!("https://www.docs.example.test/notes/note-{i}"),
                "LINK",
            ));
        }
        let mut state = OverviewState {
            items: summary_from_items(mixed),
            item_filter: ItemFilter::All,
            ..OverviewState::default()
        };
        assert_eq!(state.items.total(), 36);
        assert_eq!(state.items.file_count, 6);
        assert_eq!(state.items.web_count, 30);
        assert!(state.shows_item_filters());
        assert_eq!(state.filtered_items().len(), 36);

        state.item_filter = ItemFilter::Files;
        assert_eq!(state.filtered_items().len(), 6);
        assert!(
            state
                .filtered_items()
                .iter()
                .all(|i| !matches!(i.kind, ArtifactKind::Link))
        );

        state.item_filter = ItemFilter::Links;
        assert_eq!(state.filtered_items().len(), 30);
        assert!(
            state
                .filtered_items()
                .iter()
                .all(|i| matches!(i.kind, ArtifactKind::Link))
        );

        let single_link = make_item(
            "l-only",
            ArtifactKind::Link,
            "sample-design-note",
            "https://docs.example.test/notes/sample-design-note",
            "LINK",
        );
        let one_state = OverviewState {
            items: summary_from_items(vec![single_link]),
            item_filter: ItemFilter::Files,
            ..OverviewState::default()
        };
        assert!(!one_state.shows_item_filters());
        assert_eq!(one_state.effective_item_filter(), ItemFilter::All);
        assert_eq!(one_state.filtered_items().len(), 1);
        assert_eq!(one_state.filtered_items()[0].label, "sample-design-note");

        let file_only = OverviewState {
            items: summary_from_items(vec![
                make_item(
                    "f-1",
                    ArtifactKind::File,
                    "a.md",
                    "/srv/workspaces/a.md",
                    "MD",
                ),
                make_item(
                    "f-2",
                    ArtifactKind::Image,
                    "b.png",
                    "/srv/workspaces/b.png",
                    "PNG",
                ),
            ]),
            item_filter: ItemFilter::Links,
            ..OverviewState::default()
        };
        assert!(!file_only.shows_item_filters());
        assert_eq!(file_only.effective_item_filter(), ItemFilter::All);
        assert_eq!(file_only.filtered_items().len(), 2);

        let empty = OverviewState::default();
        assert!(!empty.shows_item_filters());
        assert!(empty.filtered_items().is_empty());
    }

    #[test]
    fn routine_helpers_format_cleanly() {
        let routine = RoutineRowModel {
            id: "r1".into(),
            name: "Daily digest".into(),
            schedule_label: "Every day at 9:00".into(),
            enabled: true,
            last_run_label: Some("2h ago".into()),
            failed: false,
            overdue: true,
            result: None,
        };
        assert_eq!(routine.subtitle(), "Every day at 9:00 · 2h ago");
        assert!(routine.has_warning());

        let schedule_only = RoutineRowModel {
            schedule_label: "Hourly".into(),
            ..RoutineRowModel::default()
        };
        assert_eq!(schedule_only.subtitle(), "Hourly");
        assert!(!schedule_only.has_warning());
    }

    #[test]
    fn needs_you_defaults_empty_and_resolves_display_title() {
        let empty = OverviewState::default();
        assert!(empty.needs_you.is_empty());
        assert!(!empty.shows_needs_you());

        let titled = NeedsYouItem {
            id: "apr_rich_001".into(),
            kind: "approval".into(),
            title: "  Run synthetic workspace unit tests.  ".into(),
            subtitle: Some("cargo test --workspace".into()),
            session_id: "chat-rich".into(),
        };
        assert_eq!(
            titled.display_title(),
            "Run synthetic workspace unit tests."
        );

        let unscoped = NeedsYouItem {
            id: "apr_fallback".into(),
            kind: "approval".into(),
            title: "   ".into(),
            subtitle: Some("  cargo test --workspace  ".into()),
            session_id: "   ".into(),
        };
        assert_eq!(unscoped.display_title(), "cargo test --workspace");
        assert_eq!(unscoped.review_target(), "");
        let padded = NeedsYouItem {
            id: "apr_padded".into(),
            session_id: "  chat-rich  ".into(),
            ..NeedsYouItem::default()
        };
        assert_eq!(padded.review_target(), "chat-rich");
        assert_eq!(titled.review_target(), "chat-rich");
        assert_eq!(NeedsYouItem::default().display_title(), "");
        assert_eq!(NeedsYouItem::default().review_target(), "");
        assert_eq!(
            OverviewAction::OpenNeedsYou(titled.review_target().to_owned()),
            OverviewAction::OpenNeedsYou("chat-rich".into())
        );

        let populated = OverviewState {
            needs_you: vec![titled],
            ..OverviewState::default()
        };
        assert!(populated.shows_needs_you());
        assert_eq!(populated.needs_you.len(), 1);
    }

    #[test]
    fn collapsed_sections_defaults_empty_and_toggles_cleanly() {
        let mut state = OverviewState::default();
        assert!(state.collapsed_sections.is_empty());
        for key in [
            SECTION_NEEDS_YOU,
            SECTION_SCREEN,
            SECTION_ROUTINES,
            SECTION_ITEMS,
            SECTION_CONTEXT,
        ] {
            assert!(!state.is_section_collapsed(key));
            assert!(state.toggle_section(key));
            assert!(state.is_section_collapsed(key));
            assert!(state.is_section_collapsed(&format!("  {key}  ")));
            assert!(!state.toggle_section(key));
            assert!(!state.is_section_collapsed(key));
        }
        assert!(!state.toggle_section(""));
        assert!(!state.toggle_section("   "));
        assert!(!state.is_section_collapsed(""));
        assert!(!state.is_section_collapsed("   "));
        assert!(state.collapsed_sections.is_empty());
    }

    #[test]
    fn apply_action_handles_every_variant_and_unknown_ids_without_panic() {
        let mut state = OverviewState {
            routines: vec![RoutineRowModel {
                id: "r-1".into(),
                name: "Morning check".into(),
                enabled: false,
                ..RoutineRowModel::default()
            }],
            ..OverviewState::default()
        };

        assert!(!state.apply_action(&OverviewAction::SetItemFilter(ItemFilter::All)));
        assert!(state.apply_action(&OverviewAction::SetItemFilter(ItemFilter::Files)));
        assert_eq!(state.item_filter, ItemFilter::Files);
        assert!(!state.apply_action(&OverviewAction::SetItemFilter(ItemFilter::Files)));
        assert!(state.apply_action(&OverviewAction::SetItemFilter(ItemFilter::Links)));
        assert_eq!(state.item_filter, ItemFilter::Links);

        assert!(state.apply_action(&OverviewAction::ToggleRoutine("r-1".into())));
        assert!(state.routines[0].enabled);
        assert!(state.apply_action(&OverviewAction::ToggleRoutine("r-1".into())));
        assert!(!state.routines[0].enabled);

        assert!(!state.apply_action(&OverviewAction::ToggleRoutine("missing".into())));
        assert!(!state.apply_action(&OverviewAction::ToggleRoutine(String::new())));
        assert!(!state.routines[0].enabled);

        let before = state.clone();
        for action in [
            OverviewAction::Close,
            OverviewAction::OpenAgent,
            OverviewAction::OpenNeedsYou(String::new()),
            OverviewAction::OpenNeedsYou("missing-session".into()),
            OverviewAction::StartScreen,
            OverviewAction::OpenScreen,
            OverviewAction::OpenRoutines,
            OverviewAction::AddRoutine,
            OverviewAction::RetryRoutines,
            OverviewAction::SelectRoutine("missing-routine".into()),
            OverviewAction::OpenItem("missing-item".into()),
        ] {
            assert!(!state.apply_action(&action));
        }
        assert_eq!(state, before);
    }
}
