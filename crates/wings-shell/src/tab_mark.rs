//! Leading Portal chat-tab live/unread mark (`PortalChatTabMark`), the header
//! `+` new-tab button, and the inline toast action button shared with [`crate::overlays`].
//!
//! Kept in a submodule because `tab_bar.rs` and `overlays.rs` sit near the
//! workspace 800-LOC cap.

use gpui::{
    AppContext, Context, Div, Hsla, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::icon::{dot, icon, orbit_spinner, spinner};
use wings_ui::{
    Theme,
    scale::px,
    tooltip::{TipKind, TooltipTimingExt as _},
};

use crate::model::{ShellAction, ShellActionHandler, TabActivity, TabItem, ToastItem};
use crate::nav_rail::nav_tooltip_surface;
use crate::overlays::stop_mouse_down;

/// Square lead-lane slot size for `PortalChatTabMark` (`0.8125rem` / `13px`,
/// `28e866ada7` `portal-shell.css:1143-1146`).
pub const TAB_MARK_SIZE: f32 = 13.0;
/// Square glyph size for the tab spinner and orbit ring (`10px`, matching the
/// `10x10` `PortalStatusGlyph` viewBox).
pub const TAB_MARK_GLYPH_SIZE: f32 = 10.0;
/// Diameter of the tab unread/attention dot (`--portal-sidebar-dot` / `5px`).
pub const TAB_MARK_DOT_SIZE: f32 = spacing::PORTAL_SIDEBAR_DOT;
/// Element ID, group name, and debug selector for the header `+` new-tab button.
pub(crate) const NEW_TAB_BUTTON_ID: &str = "shell-new-tab-btn";
/// Corner radius (`4px`) for `size="icon-xs"` (`button.tsx:62`), not `PORTAL_RADIUS_CONTROL`.
pub(crate) const NEW_TAB_BUTTON_RADIUS: f32 = 4.0;
/// Pixel `+` glyph size (`0.8125rem` / `13px`, `tree-group.tsx:1190`, `pixel-icon.css:5-8`).
pub(crate) const NEW_TAB_ICON_SIZE: f32 = 13.0;
/// Resting opacity applied to `text_secondary()` (`pane-tab.tsx:600`).
pub(crate) const NEW_TAB_REST_OPACITY: f32 = 0.60;

/// Visual glyph rendered inside [`TAB_MARK_SIZE`] for a live or unread tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabMarkKind {
    Spinner,
    Orbit,
    NeedsInput,
    Unread,
}

impl TabMarkKind {
    /// Stable lowercase suffix for debug selectors.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Spinner => "spinner",
            Self::Orbit => "orbit",
            Self::NeedsInput => "needs-input",
            Self::Unread => "unread",
        }
    }
}

/// Resolves the effective [`TabActivity`] for `tab`, honoring an explicit
/// non-[`TabActivity::Idle`] `status` and falling back to legacy `working` and
/// `unread` booleans when `status` is `Idle`.
pub const fn effective_tab_activity(tab: &TabItem) -> TabActivity {
    match tab.status {
        TabActivity::Idle if tab.working => TabActivity::Working,
        TabActivity::Idle if tab.unread => TabActivity::Unread,
        status => status,
    }
}

/// Maps `tab` to its `PortalChatTabMark` kind (`28e866ada7` `portal-live-mark.tsx:111-115`).
///
/// Returns `None` for idle and draft tabs so resting tabs stay unmarked.
pub const fn resolve_tab_mark(tab: &TabItem) -> Option<TabMarkKind> {
    match effective_tab_activity(tab) {
        TabActivity::Working | TabActivity::Stalled => Some(TabMarkKind::Spinner),
        TabActivity::Delegating | TabActivity::Background => Some(TabMarkKind::Orbit),
        TabActivity::NeedsInput => Some(TabMarkKind::NeedsInput),
        TabActivity::Unread => Some(TabMarkKind::Unread),
        TabActivity::Idle | TabActivity::Draft => None,
    }
}

/// Resolves the semantic color token for a [`TabMarkKind`].
pub fn tab_mark_color(kind: TabMarkKind, theme: &Theme) -> Hsla {
    match kind {
        TabMarkKind::Spinner | TabMarkKind::Orbit => theme.text_brand(),
        TabMarkKind::NeedsInput => theme.status_warning(),
        TabMarkKind::Unread => theme.brand(),
    }
}

/// Renders the leading `13x13px` `PortalChatTabMark`, returning `None` when idle or draft.
pub fn render_tab_mark(tab: &TabItem, theme: &Theme) -> Option<Div> {
    let kind = resolve_tab_mark(tab)?;
    let color = tab_mark_color(kind, theme);
    let key = kind.key();
    let glyph = match kind {
        TabMarkKind::Spinner => spinner(TAB_MARK_GLYPH_SIZE, color).into_any_element(),
        TabMarkKind::Orbit => orbit_spinner(TAB_MARK_GLYPH_SIZE, color).into_any_element(),
        TabMarkKind::NeedsInput | TabMarkKind::Unread => {
            dot(TAB_MARK_DOT_SIZE, color).into_any_element()
        }
    };
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(TAB_MARK_SIZE))
            .debug_selector(move || format!("portal-chat-tab-mark-{key}"))
            .child(glyph),
    )
}

/// Extracts trimmed non-empty `(label, command)` when a toast carries both.
pub(crate) fn toast_action_pair(toast: &ToastItem) -> Option<(&str, &str)> {
    let label = toast
        .action_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let command = toast
        .action_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some((label, command))
}

/// Actions dispatched when a toast inline action button is clicked: invoke the
/// command first, then dismiss the toast (`28e866ada7` `notifications.tsx:321-322`).
pub(crate) fn toast_action_events(toast_id: &str, command: &str) -> [ShellAction; 2] {
    [
        ShellAction::RunCommand(command.to_owned()),
        ShellAction::DismissToast(toast_id.to_owned()),
    ]
}

/// Renders the optional inline action button for a toast row (e.g. `Undo`).
pub(crate) fn build_toast_action_button(
    index: usize,
    toast: &ToastItem,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Stateful<Div>> {
    let (label, cmd) = toast_action_pair(toast)?;
    let command = cmd.to_owned();
    let toast_id = toast.id.clone();
    let selector_id = toast.id.clone();
    let handler = on_action.clone();
    let hover_bg = theme.control_hover();

    Some(
        div()
            .id(SharedString::from(format!("portal-toast-action-{index}")))
            .debug_selector(move || format!("portal-toast-action-{selector_id}"))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .h(px(24.0))
            .px(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .font_family(wings_ui::faces::body())
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
            .font_weight(Theme::weight_medium())
            .text_color(theme.text_brand())
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                for action in toast_action_events(&toast_id, &command) {
                    handler(action, window, cx);
                }
            })
            .child(SharedString::from(label.to_owned())),
    )
}

/// Builds the header `+` tooltip surface, pinning `FONT_BODY` and `Theme::weight_regular()` (500).
pub(crate) fn new_tab_tooltip_surface(theme: &Theme) -> Div {
    nav_tooltip_surface(strings::ZONES_NEW_SESSION_TAB, theme)
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
}

struct NewTabTooltip(Theme);

impl Render for NewTabTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        wings_ui::shortcuts::with_hint(new_tab_tooltip_surface(&self.0), "session.newTab")
    }
}

/// Resolves `(rest_fg, hover_bg, hover_fg)` for the header `+` button (`button.tsx:33`).
pub(crate) fn new_tab_button_colors(theme: &Theme) -> (Hsla, Hsla, Hsla) {
    (
        theme.text_secondary().opacity(NEW_TAB_REST_OPACITY),
        theme.token_color("chrome-action-hover", colors::CHROME_ACTION_HOVER),
        theme.text_primary(),
    )
}

/// Renders the trailing `24x24px` `+` new-chat button inside the Portal tab strip
/// (`28e866ada7` `c52117779e859`, `tree-group.tsx:1179-1195`, `pane-tab.tsx:592-613`).
pub(crate) fn build_new_tab_button(theme: &Theme, on_action: &ShellActionHandler) -> Stateful<Div> {
    let (rest_fg, hover_bg, hover_fg) = new_tab_button_colors(theme);
    let tip_theme = *theme;
    let handler = on_action.clone();
    div()
        .id(NEW_TAB_BUTTON_ID)
        .debug_selector(|| NEW_TAB_BUTTON_ID.to_string())
        .group(NEW_TAB_BUTTON_ID)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(spacing::PORTAL_TARGET_MIN))
        .rounded(px(NEW_TAB_BUTTON_RADIUS))
        .bg(theme.transparent())
        .text_color(rest_fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            cx.new(|_| NewTabTooltip(tip_theme)).into()
        })
        .on_any_mouse_down(stop_mouse_down)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(ShellAction::NewTab, window, cx);
        })
        .child(
            icon(Icon::Plus, NEW_TAB_ICON_SIZE, rest_fg)
                .group_hover(NEW_TAB_BUTTON_ID, move |s| s.text_color(hover_fg)),
        )
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{CursorStyle, DefiniteLength, IntoElement, Styled, px};
    use wings_tokens::generated::{font_size, line_height_px, radius};
    use wings_ui::theme::FONT_BODY;
    use wings_ui::{PortalAccent, Theme, ThemeSkin};

    use super::*;
    use crate::model::{
        ShellAction, ShellState, TabActivity, TabItem, ToastTone, noop_action_handler,
    };
    use crate::overlays::render_toast_row;
    use crate::tab_bar::render_tab_bar;

    #[test]
    fn tab_mark_maps_all_activity_states_and_legacy_flags() {
        assert_eq!(
            (TAB_MARK_SIZE, TAB_MARK_GLYPH_SIZE, TAB_MARK_DOT_SIZE),
            (13.0, 10.0, 5.0)
        );

        let idle = TabItem::new("idle", "Idle");
        assert_eq!(idle.status, TabActivity::Idle);
        assert_eq!(resolve_tab_mark(&idle), None);

        let mut draft = TabItem::new("draft", "Draft");
        draft.status = TabActivity::Draft;
        assert_eq!(resolve_tab_mark(&draft), None);

        for (status, want) in [
            (TabActivity::Working, TabMarkKind::Spinner),
            (TabActivity::Stalled, TabMarkKind::Spinner),
            (TabActivity::Delegating, TabMarkKind::Orbit),
            (TabActivity::Background, TabMarkKind::Orbit),
            (TabActivity::NeedsInput, TabMarkKind::NeedsInput),
            (TabActivity::Unread, TabMarkKind::Unread),
        ] {
            let mut tab = TabItem::new("t", "Chat");
            tab.status = status;
            assert_eq!(resolve_tab_mark(&tab), Some(want), "status={status:?}");
        }

        // Legacy booleans apply when `status` stays `Idle`.
        let mut legacy_working = TabItem::new("lw", "Working");
        legacy_working.working = true;
        legacy_working.unread = true;
        assert_eq!(
            resolve_tab_mark(&legacy_working),
            Some(TabMarkKind::Spinner)
        );

        let mut legacy_unread = TabItem::new("lu", "Unread");
        legacy_unread.unread = true;
        assert_eq!(resolve_tab_mark(&legacy_unread), Some(TabMarkKind::Unread));

        // Explicit non-Idle status takes precedence over legacy booleans.
        let mut delegating = TabItem::new("del", "Delegating");
        delegating.working = true;
        delegating.status = TabActivity::Delegating;
        assert_eq!(resolve_tab_mark(&delegating), Some(TabMarkKind::Orbit));

        // Active live tabs still emit a mark matching 28e866ada7 `PortalChatTabMark`.
        let mut active_working = TabItem::new("aw", "Active working");
        active_working.active = true;
        active_working.status = TabActivity::Working;
        assert_eq!(
            resolve_tab_mark(&active_working),
            Some(TabMarkKind::Spinner)
        );

        let mut active_idle = TabItem::new("ai", "Active idle");
        active_idle.active = true;
        assert_eq!(resolve_tab_mark(&active_idle), None);

        // Selecting a tab clears `Unread` back to `Idle` while keeping live states.
        let mut state = ShellState::default();
        let mut u = TabItem::new("u", "Unread");
        u.status = TabActivity::Unread;
        u.unread = true;
        let mut w = TabItem::new("w", "Working");
        w.status = TabActivity::Delegating;
        state.open_tab(u);
        state.open_tab(w);
        assert!(state.select_tab("u"));
        assert_eq!(state.tabs[0].status, TabActivity::Idle);
        assert!(!state.tabs[0].unread);
        assert!(state.select_tab("w"));
        assert_eq!(state.tabs[1].status, TabActivity::Delegating);
    }

    #[test]
    fn tab_mark_renders_13px_slot_and_theme_tokens_in_dark_and_light() {
        let handler = noop_action_handler();
        let themes = [
            Theme::dark(),
            Theme::light(),
            Theme::dark().with_accent(PortalAccent::Red),
            Theme::dark().with_skin(ThemeSkin::Noir),
            Theme::light().with_skin(ThemeSkin::Mono),
        ];

        for theme in themes {
            assert!(render_tab_mark(&TabItem::new("idle", "Idle"), &theme).is_none());

            let cases = [
                (
                    TabActivity::Working,
                    TabMarkKind::Spinner,
                    theme.text_brand(),
                ),
                (
                    TabActivity::Stalled,
                    TabMarkKind::Spinner,
                    theme.text_brand(),
                ),
                (
                    TabActivity::Delegating,
                    TabMarkKind::Orbit,
                    theme.text_brand(),
                ),
                (
                    TabActivity::Background,
                    TabMarkKind::Orbit,
                    theme.text_brand(),
                ),
                (
                    TabActivity::NeedsInput,
                    TabMarkKind::NeedsInput,
                    theme.status_warning(),
                ),
                (TabActivity::Unread, TabMarkKind::Unread, theme.brand()),
            ];
            for (idx, (status, kind, want_color)) in cases.into_iter().enumerate() {
                assert_eq!(tab_mark_color(kind, &theme), want_color);
                let mut tab = TabItem::new(format!("t{idx}"), "Chat");
                tab.status = status;
                let mut mark = render_tab_mark(&tab, &theme).expect("live/unread mark");
                let s = mark.style();
                assert_eq!(s.size.width, Some(px(TAB_MARK_SIZE).into()));
                assert_eq!(s.size.height, Some(px(TAB_MARK_SIZE).into()));
                assert_eq!(s.flex_shrink, Some(0.0));
                let _ = mark.into_any_element();
            }

            let mut state = ShellState::default();
            let mut bg = TabItem::new("bg", "Background");
            bg.status = TabActivity::Background;
            state.open_tab(bg);
            state.open_tab(TabItem::new("idle", "Idle"));
            let _ = render_tab_bar(&state, &theme, &handler).into_any_element();
        }
    }

    #[test]
    fn toast_item_with_action_renders_styled_button_and_attaches_handler() {
        let plain = ToastItem::new("t0", "Copied", ToastTone::Success);
        assert_eq!((&plain.action_label, &plain.action_command), (&None, &None));
        assert_eq!(toast_action_pair(&plain), None);

        let undo = ToastItem::new("t1", "Chat archived", ToastTone::Neutral)
            .with_action("Undo", "session.undoArchive");
        assert_eq!(undo.action_label.as_deref(), Some("Undo"));
        assert_eq!(undo.action_command.as_deref(), Some("session.undoArchive"));
        assert_eq!(
            toast_action_pair(&undo),
            Some(("Undo", "session.undoArchive"))
        );

        let padded = ToastItem::new("t2", "Archived", ToastTone::Neutral)
            .with_action("  Undo  ", "  session.undoArchive  ");
        assert_eq!(
            toast_action_pair(&padded),
            Some(("Undo", "session.undoArchive"))
        );

        let events = toast_action_events(&undo.id, "session.undoArchive");
        assert_eq!(
            events,
            [
                ShellAction::RunCommand("session.undoArchive".to_owned()),
                ShellAction::DismissToast("t1".to_owned()),
            ]
        );
        let mut state = ShellState::default();
        state.push_toast(undo.clone());
        for action in &events {
            state.apply_action(action);
        }
        assert!(state.toasts.is_empty());

        let invalid = [
            ToastItem::new("b1", "A", ToastTone::Neutral).with_action("", "session.undoArchive"),
            ToastItem::new("b2", "A", ToastTone::Neutral).with_action("   ", "session.undoArchive"),
            ToastItem::new("b3", "A", ToastTone::Neutral).with_action("Undo", ""),
            ToastItem::new("b4", "A", ToastTone::Neutral).with_action("Undo", "   "),
            {
                let mut only_label = ToastItem::new("b5", "A", ToastTone::Neutral);
                only_label.action_label = Some("Undo".to_owned());
                only_label
            },
            {
                let mut only_cmd = ToastItem::new("b6", "A", ToastTone::Neutral);
                only_cmd.action_command = Some("session.undoArchive".to_owned());
                only_cmd
            },
        ];

        let handler = noop_action_handler();
        let dp = |v: f32| Some(DefiniteLength::from(px(v)));
        for theme in [Theme::dark(), Theme::light()] {
            assert!(build_toast_action_button(0, &plain, &theme, &handler).is_none());
            for bad in &invalid {
                assert!(build_toast_action_button(0, bad, &theme, &handler).is_none());
                let before = Rc::strong_count(&handler);
                let row = render_toast_row(0, bad, &theme, &handler);
                assert_eq!(Rc::strong_count(&handler) - before, 1);
                let _ = row.into_any_element();
            }

            let before_btn = Rc::strong_count(&handler);
            let mut btn =
                build_toast_action_button(0, &undo, &theme, &handler).expect("action button");
            assert_eq!(Rc::strong_count(&handler) - before_btn, 1);
            let s = btn.style();
            assert_eq!(s.text.font_family.as_deref(), Some(FONT_BODY));
            assert_eq!(s.text.font_weight, Some(Theme::weight_medium()));
            assert_eq!(
                s.text.font_size,
                Some(px(font_size::PORTAL_TYPE_CAPTION_SIZE).into())
            );
            assert_eq!(
                s.text.line_height,
                Some(px(line_height_px::PORTAL_BREADCRUMB_LINE).into())
            );
            assert_eq!(s.text.color, Some(theme.text_brand()));
            assert_eq!(s.mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!((s.padding.left, s.padding.right), (dp(8.0), dp(8.0)));
            assert_eq!(s.size.height, Some(px(24.0).into()));
            assert_eq!(
                s.corner_radii.top_left,
                Some(px(radius::PORTAL_RADIUS_CONTROL).into())
            );
            assert_eq!(s.flex_shrink, Some(0.0));
            let _ = btn.into_any_element();

            // Row with dismiss + action attaches two handler clones (vs one without action).
            let before_plain = Rc::strong_count(&handler);
            let plain_row = render_toast_row(0, &plain, &theme, &handler);
            assert_eq!(Rc::strong_count(&handler) - before_plain, 1);
            let _ = plain_row.into_any_element();

            let before_undo = Rc::strong_count(&handler);
            let undo_row = render_toast_row(0, &undo, &theme, &handler);
            assert_eq!(Rc::strong_count(&handler) - before_undo, 2);
            let _ = undo_row.into_any_element();

            let mut pinned_undo = undo.clone();
            pinned_undo.dismissible = false;
            let before_pinned = Rc::strong_count(&handler);
            let pinned_row = render_toast_row(0, &pinned_undo, &theme, &handler);
            assert_eq!(Rc::strong_count(&handler) - before_pinned, 1);
            let _ = pinned_row.into_any_element();
        }
    }

    #[test]
    fn tab_pill_middle_click_closes_only_closeable_unpinned_tabs() {
        use crate::tab_bar::{CHROME_TOGGLE_SIZE, build_overflow_chip, tab_aux_click_action};
        use gpui::{
            ClickEvent, KeyboardClickEvent, MouseButton as Mb, MouseClickEvent, MouseDownEvent,
            MouseUpEvent,
        };

        let click = |down, up| {
            let down = MouseDownEvent {
                button: down,
                ..MouseDownEvent::default()
            };
            let up = MouseUpEvent {
                button: up,
                ..MouseUpEvent::default()
            };
            ClickEvent::Mouse(MouseClickEvent { down, up })
        };
        let middle = click(Mb::Middle, Mb::Middle);
        let close_action = tab_aux_click_action("t1", true, false, &middle);
        assert_eq!(close_action, Some(ShellAction::CloseTab("t1".to_string())));
        let mut state = ShellState::default();
        let mut pinned_tab = TabItem::new("p1", "Pinned");
        pinned_tab.pinned = true;
        state.open_tab(pinned_tab);
        state.open_tab(TabItem::new("t1", "Chat"));
        state.apply_action(&close_action.expect("middle-click closes tab"));
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.tabs[0].id, "p1");
        assert_eq!(tab_aux_click_action("t1", true, true, &middle), None);
        assert_eq!(tab_aux_click_action("t1", false, false, &middle), None);
        for (d, u) in [
            (Mb::Left, Mb::Left),
            (Mb::Right, Mb::Right),
            (Mb::Middle, Mb::Left),
            (Mb::Right, Mb::Middle),
        ] {
            assert_eq!(tab_aux_click_action("t1", true, false, &click(d, u)), None);
        }
        let kb = ClickEvent::Keyboard(KeyboardClickEvent::default());
        assert_eq!(tab_aux_click_action("t1", true, false, &kb), None);

        let (theme, h) = (Theme::dark(), noop_action_handler());
        let mut chip = build_overflow_chip(3, false, &theme, &h);
        assert_eq!(
            chip.style().size.height,
            Some(px(CHROME_TOGGLE_SIZE).into())
        );
        assert_eq!(chip.style().text.font_size, Some(px(14.0).into()));
    }

    #[test]
    fn tab_overflow_menu_sets_font_body_backdrop_and_popovers() {
        use crate::model::NavDestination;
        use crate::overlays::render_shell_popovers;
        use crate::tab_bar::{build_view_menu_surface, overflow_menu_anchor, render_tab_menu};

        let h = noop_action_handler();
        let mut state = ShellState {
            max_visible_tabs: 1,
            ..ShellState::default()
        };
        state.open_tab(TabItem::new("1", "One"));
        state.open_tab(TabItem::new("2", "Two"));

        let default_anchor = overflow_menu_anchor(None);
        assert_eq!(overflow_menu_anchor(Some((1200.0, 50.0))), (1200.0, 50.0));
        for bad in [
            (f32::NAN, 50.0),
            (1200.0, f32::INFINITY),
            (f32::NEG_INFINITY, 0.0),
        ] {
            assert_eq!(overflow_menu_anchor(Some(bad)), default_anchor);
        }

        for theme in [Theme::dark(), Theme::light()] {
            assert!(render_tab_menu(&state, &theme, &h).is_none());
            assert!(render_shell_popovers(&state, &theme, &h).is_empty());

            state.tab_menu_open = true;
            let before = Rc::strong_count(&h);
            let mut surf = build_view_menu_surface(&state, &theme, &h);
            // 3 view toggles + Open settings = 5 handlers (Settings: click and hover).
            assert_eq!(Rc::strong_count(&h) - before, 5);
            assert_eq!(surf.style().text.font_family.as_deref(), Some(FONT_BODY));
            assert_eq!(surf.style().text.font_weight, Some(Theme::weight_regular()));
            drop(surf);

            let bar_clones = |open| {
                let snap = ShellState {
                    tab_menu_open: open,
                    ..state.clone()
                };
                let before = Rc::strong_count(&h);
                let _ = render_tab_bar(&snap, &theme, &h).into_any_element();
                Rc::strong_count(&h) - before
            };
            assert_eq!(bar_clones(false), bar_clones(true));

            let before_menu = Rc::strong_count(&h);
            let layers = render_tab_menu(&state, &theme, &h).expect("backdrop + menu");
            assert_eq!(layers.len(), 2);
            // 5 menu row handlers + 1 single-shot dismiss wrapper holding a handler clone.
            assert_eq!(Rc::strong_count(&h) - before_menu, 6);
            layers.into_iter().for_each(|l| _ = l.into_any_element());

            assert_eq!(render_shell_popovers(&state, &theme, &h).len(), 2);

            // Hidden tab bar or secondary route omits menu and backdrop even if flag is stale.
            let mut hidden = state.clone();
            hidden.show_tab_bar = false;
            assert!(render_tab_menu(&hidden, &theme, &h).is_none());
            let mut secondary = state.clone();
            secondary.active_nav = NavDestination::Settings;
            assert!(render_tab_menu(&secondary, &theme, &h).is_none());

            state.tab_menu_open = false;
        }

        let src = include_str!("tab_bar.rs");
        let surf_fn = src
            .split("pub(crate) fn build_view_menu_surface(")
            .nth(1)
            .and_then(|rest| rest.split("\npub(crate) fn render_tab_menu(").next())
            .expect("build_view_menu_surface body");
        assert!(surf_fn.contains(".on_any_mouse_down(stop_mouse_down)"));
        assert!(surf_fn.contains("cx.stop_propagation();"));
        let menu_fn = src
            .split("pub(crate) fn render_tab_menu(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn render_tab_bar_divider(").next())
            .expect("render_tab_menu body");
        assert!(menu_fn.contains("transparent_dismiss_backdrop("));
        assert!(menu_fn.contains("ShellAction::ToggleTabMenu"));
        assert!(menu_fn.contains("z_order::POPOVER + 1"));
        assert!(menu_fn.contains("!fired.replace(true)"));
    }

    #[test]
    fn new_tab_button_and_tooltip_match_portal_u1a_spec() {
        use gpui::{AlignItems, Display, FontWeight, JustifyContent};
        assert_eq!(strings::ZONES_NEW_SESSION_TAB, "New chat tab");
        let dims = (spacing::PORTAL_TARGET_MIN, NEW_TAB_BUTTON_RADIUS);
        assert_eq!(dims, (24.0, 4.0));
        assert_eq!((NEW_TAB_ICON_SIZE, NEW_TAB_REST_OPACITY), (13.0, 0.60));
        assert_eq!(Theme::weight_regular(), FontWeight::MEDIUM);
        let h = noop_action_handler();
        let (sz, rad) = (Some(px(24.0).into()), Some(px(4.0).into()));
        let themes = [
            Theme::dark(),
            Theme::light(),
            Theme::dark().with_skin(ThemeSkin::Noir),
            Theme::light().with_skin(ThemeSkin::Mono),
        ];
        for theme in themes {
            let (rest, h_bg, h_fg) = new_tab_button_colors(&theme);
            let tok = theme.token_color("chrome-action-hover", colors::CHROME_ACTION_HOVER);
            assert_eq!(
                (rest, h_bg, h_fg),
                (
                    theme.text_secondary().opacity(0.60),
                    tok,
                    theme.text_primary()
                )
            );
            assert!((rest.a - theme.text_secondary().a * 0.60).abs() < 1e-4 && rest != h_fg);

            let before = Rc::strong_count(&h);
            let mut btn = build_new_tab_button(&theme, &h);
            assert_eq!(Rc::strong_count(&h) - before, 1);
            let s = btn.style();
            let c = &s.corner_radii;
            assert_eq!((s.size.width, s.size.height), (sz, sz));
            assert_eq!(
                [c.top_left, c.top_right, c.bottom_right, c.bottom_left],
                [rad; 4]
            );
            assert_eq!(s.background, Some(theme.transparent().into()));
            assert_eq!((s.text.color, s.flex_shrink), (Some(rest), Some(0.0)));
            assert_eq!(s.mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(s.display, Some(Display::Flex));
            assert_eq!(s.align_items, Some(AlignItems::Center));
            assert_eq!(s.justify_content, Some(JustifyContent::Center));
            drop(btn);

            let mut tip = new_tab_tooltip_surface(&theme);
            let ts = tip.style();
            assert_eq!(ts.text.font_family.as_deref(), Some(FONT_BODY));
            assert_eq!(ts.text.font_weight, Some(Theme::weight_regular()));
            assert_eq!(ts.background, Some(theme.floating().into()));
            assert_eq!(ts.border_color, Some(theme.border_floating()));
            drop(tip);

            let b0 = Rc::strong_count(&h);
            let _ = render_tab_bar(&ShellState::default(), &theme, &h).into_any_element();
            assert_eq!(Rc::strong_count(&h) - b0, 4);
        }
        let body = include_str!("tab_mark.rs")
            .split("pub(crate) fn build_new_tab_button(")
            .nth(1)
            .and_then(|r| r.split("\n#[cfg(test)]").next())
            .expect("build_new_tab_button");
        for needle in [
            ".hover(move |s| s.bg(hover_bg).text_color(hover_fg))",
            ".timed_tooltip(",
            "NewTabTooltip",
            ".on_any_mouse_down(stop_mouse_down)",
            "cx.stop_propagation();",
            "ShellAction::NewTab",
            "Icon::Plus",
            ".group_hover(NEW_TAB_BUTTON_ID",
        ] {
            assert!(body.contains(needle), "missing `{needle}`");
        }
    }

    #[test]
    fn tab_bar_drag_spacer_and_live_mark_spacing_match_u1c_u1d() {
        use crate::tab_bar::tab_bar_drag_spacer;
        let mut spacer = tab_bar_drag_spacer();
        let ss = spacer.style();
        assert_eq!(ss.min_size.width, Some(px(0.0).into()));
        assert_eq!((ss.flex_grow, ss.flex_shrink), (Some(1.0), Some(1.0)));
        assert_eq!(ss.size.height, Some(gpui::relative(1.0).into()));
        drop(spacer);

        assert_eq!(24.0 + (TAB_MARK_SIZE - TAB_MARK_DOT_SIZE) / 2.0, 28.0);
        assert_eq!(24.0 + TAB_MARK_SIZE + 4.0, 41.0);
    }
}
