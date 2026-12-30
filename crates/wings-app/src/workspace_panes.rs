//! Native-route pane visibility gating, scroll-host layout, and keystroke
//! notification filtering for [`WingsWorkspace`].

use std::collections::HashMap;

use gpui::{
    AnyElement, App, Context, Div, EntityId, Focusable, Global, Hsla, InteractiveElement,
    IntoElement, ParentElement, ScrollHandle, Stateful, StatefulInteractiveElement, Styled, Window,
    div,
};
use wings_composer::model::{ComposerMenu, ComposerState};
use wings_overview::model::OverviewAction;
use wings_overview::view::render_overview;
use wings_shell::model::ShellActionHandler;
use wings_sidebar::model::SidebarAction;
use wings_sidebar::view::render_sidebar_with_search;
use wings_ui::Theme;

use super::{ConnectionMode, WingsWorkspace, bind_cb};
use crate::clarify_input_glue as clarify;
use crate::workspace_mutations::group_chat_glue::overview as group_overview;

/// Single-row character threshold matching `wings_composer::view::EXPAND_TEXT_LEN`.
pub(crate) const COMPOSER_EXPAND_TEXT_LEN: usize = 72;

#[cfg(test)]
std::thread_local! {
    static PANE_COUNTS: std::cell::Cell<PaneRenderCounts> =
        const { std::cell::Cell::new(PaneRenderCounts::ZERO) };
}

/// Per-frame invocation counts for lazily built native-route panes (tests only).
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PaneRenderCounts {
    pub(crate) sidebar: usize,
    pub(crate) overview: usize,
    pub(crate) transcript: usize,
}

#[cfg(test)]
impl PaneRenderCounts {
    pub(crate) const ZERO: Self = Self {
        sidebar: 0,
        overview: 0,
        transcript: 0,
    };
}

#[cfg(test)]
pub(crate) fn take_pane_render_counts() -> PaneRenderCounts {
    PANE_COUNTS.with(|c| c.replace(PaneRenderCounts::ZERO))
}

#[cfg(test)]
fn bump_pane(f: impl FnOnce(&mut PaneRenderCounts)) {
    PANE_COUNTS.with(|c| {
        let mut next = c.get();
        f(&mut next);
        c.set(next);
    });
}

/// Visibility flags deciding which native-route panes will be mounted this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VisiblePanes {
    /// Whether the left sidebar column will be mounted.
    pub(crate) sidebar: bool,
    /// Whether the right overview column will be mounted.
    pub(crate) overview: bool,
    /// Whether the transcript column will be mounted (false on centered landing or connect).
    pub(crate) transcript: bool,
    /// Whether the centered fresh-draft landing stage replaces the docked transcript stage.
    pub(crate) centered_landing: bool,
}

impl VisiblePanes {
    /// Computes which native-route panes must be constructed for the current shell state.
    pub(crate) const fn for_native(
        sidebar_open: bool,
        overview_open: bool,
        is_landing: bool,
        can_center: bool,
        show_connect: bool,
    ) -> Self {
        let centered_landing = is_landing && can_center;
        Self {
            sidebar: sidebar_open,
            overview: overview_open,
            transcript: !centered_landing && !show_connect,
            centered_landing,
        }
    }
}

/// Builds the block-layout vertical scroll host for the native transcript stage.
///
/// Keeps `Display::Block` (omitting `.flex()`) on the scroll container so GPUI preserves
/// vertical overflow clamping for the transcript column.
pub(crate) fn transcript_scroll_container(scroll: &ScrollHandle, bg: Hsla) -> Stateful<Div> {
    div()
        .id("workspace-transcript-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(scroll)
        .bg(bg)
}

/// Renders the sidebar pane, recording the build in test builds.
pub(crate) fn build_sidebar(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    #[cfg(test)]
    bump_pane(|c| c.sidebar += 1);
    let cb: wings_sidebar::model::SidebarActionHandler = std::rc::Rc::new(
        bind_cb::<SidebarAction>(cx, WingsWorkspace::handle_sidebar_or_hover),
    );
    let input = crate::chat_search::input::element(ws);
    render_sidebar_with_search(&ws.workspace.sidebar, None, theme, &cb, None, input)
}

/// Renders the overview pane, recording the build in test builds.
pub(crate) fn build_overview(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    #[cfg(test)]
    bump_pane(|c| c.overview += 1);
    if let Some(group) = group_overview::render(ws, true, theme, cx) {
        return group;
    }
    let cb = bind_cb::<OverviewAction>(cx, WingsWorkspace::handle_overview_action);
    render_overview(&ws.workspace.overview, theme, cb)
}

#[cfg(test)]
#[path = "workspace_panes/copy_tests.rs"]
mod copy_tests;

#[cfg(test)]
#[path = "workspace_panes/reply_tests.rs"]
mod reply_tests;

#[path = "workspace_panes/copy_owner.rs"]
mod copy_owner;

/// Returns host-supplied capabilities for transcript link context menus (1:1 and group rooms).
pub(crate) fn link_menu_caps(ws: &WingsWorkspace) -> wings_transcript::selection::LinkMenuCaps {
    wings_transcript::selection::LinkMenuCaps {
        open_in_app: crate::image_context_menu::can_open_in_app(ws),
        remote_gateway: crate::workspace_actions::browser_pane::is_remote_gateway(ws),
    }
}

/// Renders the transcript pane (with inline clarify slot), recording the build in test builds.
pub(crate) fn build_transcript(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    #[cfg(test)]
    bump_pane(|c| c.transcript += 1);
    let owner = copy_owner::Owner::of(ws);
    let cb = owner.bind(cx);
    ws.workspace
        .transcript
        .selection
        .set_link_menu_caps(link_menu_caps(ws));
    crate::workspace_actions::reply_glue::prepare_message_tops_for_render(ws);
    let transcript = wings_transcript::file_card::with_cards(
        crate::right_panel::files::card::renderer(cx),
        || {
            wings_transcript::reply_header::with_transcript_message_tops(
                &ws.workspace.transcript.message_tops,
                &ws.workspace.transcript.messages,
                || {
                    if ws.is_live_mode() {
                        crate::live_client::media_fetch::viewport::prepare_build(ws);
                        wings_transcript::image_slots::with_image_slot_context(
                            &ws.live.media_viewport.tracker,
                            &ws.transcript_scroll,
                            || clarify::render_transcript(ws, theme, cb),
                        )
                    } else {
                        clarify::render_transcript(ws, theme, cb)
                    }
                },
            )
        },
    );
    owner.track(transcript)
}

/// Returns `true` when `text` triggers the stacked expanded composer layout.
#[inline]
fn text_expands_composer(text: &str) -> bool {
    text.contains('\n')
        || (text.len() > COMPOSER_EXPAND_TEXT_LEN
            && text.chars().nth(COMPOSER_EXPAND_TEXT_LEN).is_some())
}

/// Returns `true` when `text` is an active leading `/` command token.
#[inline]
fn has_slash_trigger(text: &str) -> bool {
    text.starts_with('/') && !text.contains(char::is_whitespace)
}

/// Returns `true` when `text` ends with an `@`-prefixed mention token.
#[inline]
fn has_mention_trigger(text: &str) -> bool {
    text.rsplit(char::is_whitespace)
        .next()
        .is_some_and(|tok| tok.starts_with('@'))
}

/// Root-chrome properties of a composer draft that can alter [`WingsWorkspace`] rendering
/// outside the `ComposerInput` entity itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ComposerChromeSnapshot {
    /// `text.is_empty()` (placeholder, expanded vertical padding, prompt-suggestion gating).
    pub(crate) empty: bool,
    /// `text.trim().is_empty()` (send vs. talk CTA and transcribing empty-field hide).
    pub(crate) blank: bool,
    /// Whether `text` forces the expanded stacked composer layout (`> 72` chars or `'\n'`).
    pub(crate) expanded_by_text: bool,
    /// Whether a leading `/` command token is active.
    pub(crate) slash_trigger: bool,
    /// Whether a trailing `@` mention token is active.
    pub(crate) mention_trigger: bool,
    /// Whether an inline prompt suggestion (and its `Tab` hint pill) is active.
    pub(crate) prompt_suggestion_active: bool,
    /// Whether an inline history-ghost suffix is currently visible.
    pub(crate) history_ghost_visible: bool,
    /// Active composer toolbar popover menu.
    pub(crate) open_menu: ComposerMenu,
}

impl ComposerChromeSnapshot {
    /// Captures root-visible composer chrome state from `state` and `history_ghost_visible`.
    pub(crate) fn from_state(state: &ComposerState, history_ghost_visible: bool) -> Self {
        let text = state.text.as_str();
        Self {
            empty: text.is_empty(),
            blank: text.trim().is_empty(),
            expanded_by_text: text_expands_composer(text),
            slash_trigger: has_slash_trigger(text),
            mention_trigger: has_mention_trigger(text),
            prompt_suggestion_active: state.active_prompt_suggestion().is_some(),
            history_ghost_visible,
            open_menu: state.open_menu,
        }
    }
}

/// Captures [`ComposerChromeSnapshot`] for `ws`'s live composer.
pub(crate) fn chrome_snapshot(ws: &WingsWorkspace, cx: &App) -> ComposerChromeSnapshot {
    let ghost_visible = ws.composer_input.read(cx).history_ghost_suffix().is_some();
    ComposerChromeSnapshot::from_state(&ws.workspace.composer, ghost_visible)
}

/// Returns `true` when transitioning composer chrome from `before` to `after` can affect
/// any element rendered outside the `ComposerInput` entity itself.
pub(crate) fn keystroke_needs_root_notify(
    before: ComposerChromeSnapshot,
    after: ComposerChromeSnapshot,
) -> bool {
    before.empty != after.empty
        || before.blank != after.blank
        || before.expanded_by_text != after.expanded_by_text
        || before.slash_trigger
        || after.slash_trigger
        || before.mention_trigger
        || after.mention_trigger
        || before.prompt_suggestion_active != after.prompt_suggestion_active
        || before.history_ghost_visible != after.history_ghost_visible
        || before.open_menu != after.open_menu
}

/// The popover captures these keys and changes its local selection before the
/// field sees them. Leave both the list and the candidate untouched during IME.
pub(crate) fn capture_key(
    ws: &mut WingsWorkspace,
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if wings_ui::field_menu::handle_key(event, window, cx) {
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        return;
    }
    let key = &event.keystroke;
    if !matches!(
        key.key.as_str(),
        "shift" | "control" | "alt" | "platform" | "function" | "capslock" | "super" | "meta"
    ) {
        crate::resume_last::note_user_action(cx);
    }
    if key.key == "escape"
        && !key.modifiers.modified()
        && event.is_held
        && ws.front_pane(cx).is_some()
    {
        cx.stop_propagation();
        return;
    }
    let main_ime = ws.workspace.composer.completion_open
        && ws.composer_input.focus_handle(cx).is_focused(window)
        && ws.composer_input.read(cx).marked_range().is_some();
    let edit_ime = crate::prompt_glue::completion_open(ws)
        && ws.prompts.input.focus_handle(cx).is_focused(window)
        && ws.prompts.input.read(cx).marked_range().is_some();
    if (main_ime || edit_ime)
        && !key.modifiers.modified()
        && matches!(key.key.as_str(), "up" | "down" | "tab" | "enter" | "escape")
    {
        cx.stop_propagation();
        return;
    }
    if !key.modifiers.modified()
        && key.key.as_str() == "escape"
        && ws.composer_input.focus_handle(cx).is_focused(window)
        && crate::menu_gate::dismiss_window_menus(window, cx)
    {
        crate::menu_gate::restore_focus_if_clear(ws, window, cx);
        cx.notify();
        cx.stop_propagation();
        return;
    }
    if crate::layout_editor::handle_capture_key(ws, event, window, cx) {
        return;
    }
    crate::keymap_run::capture_key(ws, event, window, cx);
}

/// A retained popover row must not act on the next chat's list at the same index.
pub(crate) fn composer_callback(
    ws: &WingsWorkspace,
    cx: &Context<WingsWorkspace>,
) -> impl Fn(wings_composer::model::ComposerAction, &mut Window, &mut App) + 'static + use<> {
    ws.trigger_bounds.bind_draft_input(&ws.composer_input);
    let input = ws.composer_input.entity_id();
    let weak = cx.weak_entity();
    move |action, window, cx| {
        let _ = weak.update(cx, |ws, cx| {
            if ws.composer_input.entity_id() == input && ws.chat_current(cx) {
                on_composer_action(ws, action, window, cx);
            }
        });
    }
}

/// The busy toolbar and queued edit banner reuse button IDs across redraws.
/// Keep a left press with the editor that was painted at mouse-down. Retiring
/// the editor also retires an abandoned press (e.g. release outside the window).
#[derive(Default)]
struct DraftPresses(HashMap<EntityId, gpui::Subscription>);

impl Global for DraftPresses {}

fn end_press(id: EntityId, cx: &mut App) -> bool {
    cx.has_global::<DraftPresses>() && cx.global_mut::<DraftPresses>().0.remove(&id).is_some()
}

pub(crate) fn track_draft_press(stage: Div, ws: &WingsWorkspace) -> Div {
    let editor = ws.composer_input.downgrade();
    let id = editor.entity_id();
    stage
        .capture_any_mouse_down(move |ev, _, cx| {
            if ev.button != gpui::MouseButton::Left {
                return;
            }
            end_press(id, cx);
            if let Some(input) = editor.upgrade()
                && input.read(cx).marked_range().is_none()
            {
                let release = cx.observe_release(&input, move |_, cx| {
                    end_press(id, cx);
                });
                cx.default_global::<DraftPresses>().0.insert(id, release);
            }
        })
        .capture_any_mouse_up(move |ev, _, cx| {
            if ev.button == gpui::MouseButton::Left && !end_press(id, cx) {
                // Only draft-consuming actions consult this guard. Leave Cancel,
                // Stop, and unrelated clicks on the stage alone.
                note_pending_composer_change(id, cx);
            }
        })
}

pub(super) fn replace_draft(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let input = &ws.composer_input;
    let text = &ws.workspace.composer.text;
    if input.read(cx).text() == text && input.read(cx).marked_range().is_none() {
        return;
    }
    // set_text clears the editor flag, not GPUI's queued events. Retire the
    // old subscription now; GPUI activates its replacement in FIFO order,
    // after any Changed, Submit or Queue emitted for the old draft.
    end_press(input.entity_id(), cx);
    if input.read(cx).take_pending_change().is_some() {
        note_pending_composer_change(input.entity_id(), cx);
    }
    ws.composer_subscription = WingsWorkspace::subscribe_composer(input, cx);
    input.update(cx, |i, cx| i.set_text(text.clone(), cx));
}

/// Tracks `ComposerInput` entities whose `change_pending` flag was drained while
/// at least one `Changed` event is still queued in GPUI's FIFO effect queue. An
/// `App::defer` queued afterward clears the entry once earlier events drain,
/// even if the owning workspace closes first.
#[derive(Default)]
struct PendingComposerChanges(HashMap<EntityId, usize>);

impl Global for PendingComposerChanges {}

/// Keeps `id` marked as having queued `Changed` events until GPUI drains all
/// effects pushed before this call.
pub(super) fn note_pending_composer_change(id: EntityId, cx: &mut App) {
    *cx.default_global::<PendingComposerChanges>()
        .0
        .entry(id)
        .or_default() += 1;
    cx.defer(move |cx| {
        if cx.has_global::<PendingComposerChanges>() {
            let pending = &mut cx.global_mut::<PendingComposerChanges>().0;
            if let Some(count) = pending.get_mut(&id) {
                *count -= 1;
                if *count == 0 {
                    pending.remove(&id);
                }
            }
        }
    });
}

#[cfg(test)]
pub(crate) fn pending_composer_change_count(cx: &App) -> usize {
    cx.try_global::<PendingComposerChanges>()
        .map_or(0, |pending| pending.0.len())
}

fn has_pending_composer_change(ws: &WingsWorkspace, cx: &mut Context<WingsWorkspace>) -> bool {
    let input = ws.composer_input.read(cx);
    if input.text() != ws.workspace.composer.text {
        // Leave `change_pending` set so a same-update chat switch or flush
        // still saves the latest committed text.
        return true;
    }
    let id = ws.composer_input.entity_id();
    let drained = input.take_pending_change().is_some();
    if drained {
        note_pending_composer_change(id, cx);
        return true;
    }
    cx.try_global::<PendingComposerChanges>()
        .is_some_and(|pending| pending.0.contains_key(&id))
}

/// Buttons and the completion popover's capture listener can act before the editor's
/// key handler. Neither may submit or overwrite a draft that is still being composed.
pub(super) fn on_composer_action(
    ws: &mut WingsWorkspace,
    action: wings_composer::model::ComposerAction,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    use wings_composer::model::ComposerAction as A;
    if ws.composer_input.read(cx).marked_range().is_some() {
        match action {
            A::Submit
            | A::QueueDraft
            | A::SteerDraft
            | A::SaveQueuedEdit
            | A::EditQueuedMessage(_)
            | A::AcceptCompletion(_)
            | A::DescendCompletion(_)
            | A::MoveCompletion(_)
            | A::DismissCompletion => return,
            _ => {}
        }
    }
    // MouseUp can precede Changed even after the mark is gone. Reject while the
    // model is stale or any queued Changed event could replay cleared text.
    if matches!(
        action,
        A::Submit | A::QueueDraft | A::SteerDraft | A::SaveQueuedEdit
    ) && has_pending_composer_change(ws, cx)
    {
        return;
    }
    ws.handle_composer_action_in(action, window, cx);
}

/// Handles `ComposerInputEvent::Changed`, updating draft state and notifying `WingsWorkspace`
/// only when root-rendered chrome transitions.
pub(crate) fn on_composer_changed(
    ws: &mut WingsWorkspace,
    text: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.workspace.composer.text == text {
        return;
    }
    crate::plugin_overlay::on_composer_input(ws, cx);
    let before = chrome_snapshot(ws, cx);
    let before_steer = ws.workspace.composer.queue_ui.can_steer_draft;
    ws.workspace.composer.text.clear();
    ws.workspace.composer.text.push_str(text);
    ws.flush_live_draft(cx);
    crate::queue_glue::refresh_busy_steer_flag(ws, cx);
    let steer_changed = before_steer != ws.workspace.composer.queue_ui.can_steer_draft;
    crate::completion_lookup::edited(ws, cx);
    let completions_changed = ws
        .workspace
        .composer
        .refresh_completions(ws.composer_input.read(cx).cursor_offset());
    crate::prompt_suggestion_glue::sync_composer_input_suggestion(ws, cx);
    let after = chrome_snapshot(ws, cx);
    if completions_changed || steer_changed || keystroke_needs_root_notify(before, after) {
        cx.notify();
    }
}

/// Mounts the active profile-switch indicator above the native chat stage wrapper
/// without modifying `stage`'s `[1, 0, 2, 3]` `with_dynamic_prepaint_order` indices.
pub(crate) fn wrap_stage(
    ws: &WingsWorkspace,
    center: AnyElement,
    bg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
    window: &Window,
    cx: &Context<WingsWorkspace>,
) -> AnyElement {
    let center = crate::chat_drop::attach(ws, center, theme, window, cx);
    let center = crate::plugin_overlay::wrap_pane(ws, center, cx);
    let stage = track_draft_press(div().size_full().child(center), ws);
    let center = crate::right_panel::keys::watch_chat(ws, stage);
    let center = center.into_any_element();
    let Some(indicator) = ws.render_profile_switch_indicator(theme, on_action, cx) else {
        return center;
    };
    let body = div().flex_1().min_h_0().w_full().overflow_hidden();
    div()
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .bg(bg)
        .child(indicator.flex_none())
        .child(body.child(center))
        .into_any_element()
}

/// Renders the centered connection card inside the transcript scroll container.
pub(crate) fn connect_stage(
    ws: &WingsWorkspace,
    stage_bg: Hsla,
    cx: &Context<WingsWorkspace>,
) -> AnyElement {
    let scroll = transcript_scroll_container(&ws.transcript_scroll, stage_bg);
    let _ = ws.transcript_pill.sync_bottom_pad(false);
    let l = &ws.live;
    let (b, g, e) = (l.connect_busy, l.login.busy(), l.connect_error.as_deref());
    let card = crate::connect_card::render_connect_card(ws, b, g, e, cx);
    let wrap = div().flex().flex_col().items_center().justify_center();
    let wrap = wrap.min_h_full().w_full().flex_shrink_0().py_8();
    scroll
        .flex()
        .flex_col()
        .child(wrap.child(card))
        .into_any_element()
}

impl WingsWorkspace {
    pub(crate) fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .on_front(cx, |pane, cx| pane.focus_composer(window, cx))
            .is_some()
        {
            return;
        }
        self.pending_focus_root = false;
        self.workspace.sidebar.search_focused = false;
        self.workspace.composer.focused = true;
        self.workspace.transcript.selection.clear();
        let handle = self.composer_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    pub(crate) fn show_connect(&self) -> bool {
        self.is_live_mode()
            && self.connection_mode != ConnectionMode::Connected
            // The card belongs to the window; a pane keeps its own composer.
            && self.chat_owner.is_none()
            && !self.split_has_text()
            && self.workspace.transcript.messages.is_empty()
            && !self.workspace.transcript.session_loading
    }
}

/// Returns `true` when `ShellFrame` already paints the same opaque canvas and center stage
/// behind the active native chat, so the workspace root and stage wrapper can skip duplicate
/// background quads without altering any pixel.
pub(crate) fn shell_covers_chat(ws: &WingsWorkspace, theme: &Theme) -> bool {
    ws.shell.active_nav.is_native()
        && !ws.workspace.transcript.messages.is_empty()
        && !ws.workspace.transcript.session_loading
        && !theme.has_backdrop()
        && theme.window_look().fade == 0
}

/// Applies `bg` unless `covered` is `true` and `bg` is strictly opaque (`a == 1.0`).
pub(crate) fn bg_unless_covered(el: Div, bg: Hsla, covered: bool) -> Div {
    if covered && bg.is_opaque() {
        el
    } else {
        el.bg(bg)
    }
}

/// Builds the full-size flex-column chat stage host, omitting `bg` when covered by `ShellFrame`.
pub(crate) fn chat_stage(bg: Hsla, covered: bool) -> Div {
    bg_unless_covered(div().size_full().flex().flex_col().min_h_0(), bg, covered)
}

/// Builds the full-size `wings-workspace-root` container, omitting canvas fill when covered.
pub(crate) fn workspace_root(bg: Hsla, covered: bool) -> Div {
    bg_unless_covered(
        div()
            .debug_selector(|| "wings-workspace-root".to_owned())
            .size_full()
            .font_family(wings_ui::faces::body()),
        bg,
        covered,
    )
}

#[cfg(test)]
#[path = "workspace_panes_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "workspace_panes/underpaint_tests.rs"]
mod underpaint_tests;
