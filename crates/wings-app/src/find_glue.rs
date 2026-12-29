//! App-layer lifecycle, focus, keyboard routing, scroll-to-match, and deferred
//! floating overlay wiring for transcript find-in-page (`M-01`).

use gpui::{
    AnyElement, AppContext, Context, Div, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Pixels, Point, Styled, Subscription, WeakFocusHandle,
    Window, div, point,
};
use wings_composer::model::ComposerMenu;
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_shell::model::NavDestination;
use wings_transcript::find::{
    FIND_BAR_RIGHT_MARGIN_PX, FIND_BAR_VIEWPORT_MARGIN_PX, FindAction, FindCache, FindMatch,
    FindOverlaySnapshot, has_mounted_message_blocks, marks, render_find_bar,
};
use wings_transcript::model::{TranscriptAction, TranscriptState};
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use crate::workspace::{ConnectionMode, WingsWorkspace, cached_panes, workspace_scroll};
use crate::workspace_keys::primary_cmd_mod;
use crate::workspace_mutations::group_chat_glue as gc;

type Ws = WingsWorkspace;
type C<'a> = Context<'a, Ws>;

/// Maximum Unicode scalar length eligible for pre-filling the find bar from selection.
const MAX_PREFILL_CHARS: usize = 120;
/// Fallback vertical offset (px) when transcript scroll bounds have not been measured yet.
const FALLBACK_TOP_PX: f32 = 48.0;
/// Fallback viewport width (px) when the window reports a zero or non-finite width.
const FALLBACK_WIDTH_PX: f32 = 800.0;

fn notify_find(ws: &Ws, need_chat: bool, cx: &mut C<'_>) {
    if need_chat {
        cached_panes::redraw_chat(ws, cx);
    }
    cached_panes::redraw_chrome(ws, cx);
}

/// Returns the zero-layout inline find-marks overlay for the active 1:1 transcript,
/// or `None` when find is closed, empty, or a group room is shown.
pub(crate) fn chat_overlay(ws: &Ws, theme: &Theme) -> Option<AnyElement> {
    let tr = &ws.workspace.transcript;
    let in_group = gc::has_active_room(ws);
    if !tr.find.open || in_group {
        marks::clear_closed(&tr.selection);
        if in_group {
            marks::clear_pinned(&tr.selection);
        }
        return None;
    }
    marks::overlay(
        tr.selection.clone(),
        ws.transcript_scroll.clone(),
        FindOverlaySnapshot::from_transcript(tr),
        *theme,
    )
}

/// Maximum deferred-frame retries waiting for a jumped-to match row to mount selectable blocks.
const MAX_PENDING_SCROLL_RETRIES: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FindScope {
    conn_gen: u64,
    mode: ConnectionMode,
    profile: String,
    session_id: Option<String>,
    tab_id: Option<String>,
    nav_native: bool,
    in_group: bool,
    show_connect: bool,
}

impl FindScope {
    fn capture(ws: &Ws) -> Self {
        Self {
            conn_gen: ws.live.connection_generation,
            // A dropped socket does not replace the mounted live transcript.
            // Setup, empty chats and changes of owner still invalidate Find.
            mode: if !ws.workspace.transcript.messages.is_empty()
                && ws.workspace.active_session_id.is_some()
                && matches!(ws.live.last_phase, Some(Phase::Lost | Phase::Connecting))
                && ws.is_live_mode()
            {
                ConnectionMode::Connected
            } else {
                ws.connection_mode
            },
            profile: ws.workspace.active_profile.clone(),
            session_id: ws.workspace.active_session_id.clone(),
            tab_id: ws.shell.active_tab().map(|t| t.id.clone()),
            nav_native: ws.shell.active_nav.is_native(),
            in_group: gc::has_active_room(ws),
            show_connect: ws.show_connect(),
        }
    }
}

type PinnedOwner = (FindScope, ConnectionMode);

struct PendingFindScroll {
    hit: FindMatch,
    attempts: u8,
    awaiting_blocks: bool,
}

/// Owner-scoped controller held by [`WingsWorkspace`] for transcript find-in-page.
pub(crate) struct FindController {
    /// Single-line `ComposerInput` entity mounted inside the floating find bar.
    pub(crate) input: Entity<ComposerInput>,
    scope: Option<FindScope>,
    pinned_owner: Option<PinnedOwner>,
    cache: FindCache,
    // A Find session must not keep an unmounted row alive. Dismissal can
    // arrive without a window, so take the scope along until focus is applied.
    return_focus: Option<WeakFocusHandle>,
    pending_focus: Option<(FindScope, WeakFocusHandle)>,
    focus_lost: Option<Subscription>,
    mounted_button: Option<(FocusHandle, FindScope)>,
    pending_scroll: Option<PendingFindScroll>,
    pending_scroll_scheduled: bool,
    focused_offline: bool,
}

/// Creates the find-bar [`ComposerInput`] and wires its change/submit/escape subscription.
pub(crate) fn init(cx: &mut C<'_>) -> (FindController, Subscription) {
    let input =
        cx.new(|cx| ComposerInput::new(strings::KEYBINDS_ACTIONS_VIEW_FIND_IN_PAGE, true, cx));
    let sub = cx.subscribe(&input, |this, _, event, cx| match event {
        ComposerInputEvent::Changed(text) => {
            if this.workspace.transcript.find.open {
                apply_query(this, text.clone(), true, cx);
            }
        }
        ComposerInputEvent::Submit(_) => step(this, true, cx),
        ComposerInputEvent::Escape => {
            let _ = this.dismiss_transient_overlays(cx);
        }
        _ => {}
    });
    let ctrl = FindController {
        input,
        scope: None,
        pinned_owner: None,
        cache: FindCache::default(),
        return_focus: None,
        pending_focus: None,
        focus_lost: None,
        mounted_button: None,
        pending_scroll: None,
        pending_scroll_scheduled: false,
        focused_offline: false,
    };
    (ctrl, sub)
}

/// Returns `true` when the active 1:1 native chat transcript can open or step find-in-page.
pub(crate) fn can_open(ws: &Ws) -> bool {
    let sh = &ws.shell;
    let sb = &ws.workspace.sidebar;
    sh.active_nav == NavDestination::Chats
        && !ws.show_connect()
        && !gc::has_active_room(ws)
        && ws.rename.is_none()
        && ws.delete.is_none()
        && ws.deep_link_confirm.is_none()
        && !ws.image_lightbox.is_open()
        && ws.group_chats.create.is_none()
        && ws.group_chats.disband.is_none()
        && !sh.command_palette_open
        && !sh.notifications_open
        && sh.status_bar_menu.is_none()
        && sh.context_usage_panel.is_none()
        && !sh.tab_menu_open
        && sh.tab_context_menu.is_none()
        && sh.empty_menu.is_none()
        && ws.workspace.composer.open_menu == ComposerMenu::None
        && sb.context_menu.is_none()
        && sb.project_menu.is_none()
        && sb.gateway_menu.is_none()
        && !sb.filter.menu_open
}

fn prefill_from_selection(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\n', '\r'])
        || trimmed.chars().count() > MAX_PREFILL_CHARS
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn sync_pinned_owner(ws: &mut Ws) {
    let sel = &ws.workspace.transcript.selection;
    let open = ws.workspace.transcript.find.open;
    if !marks::has_pinned_scrollers(sel) {
        if !open {
            ws.find.pinned_owner = None;
        }
        return;
    }
    let cur = (FindScope::capture(ws), ws.connection_mode);
    if cur.0.in_group
        || cur.0.show_connect
        || ws.find.pinned_owner.as_ref().is_some_and(|p| *p != cur)
    {
        marks::clear_pinned(sel);
        ws.find.pinned_owner = open.then_some(cur);
    } else if ws.find.pinned_owner.is_none() {
        ws.find.pinned_owner = Some(cur);
    }
}

/// Drops all pinned sub-scroller handles immediately (used on workspace preset switches).
pub(crate) fn clear_pinned(ws: &mut Ws) {
    marks::clear_pinned(&ws.workspace.transcript.selection);
    ws.find.pinned_owner = None;
}

/// Opens and focuses the transcript find bar on `Mod+F`, or re-focuses and selects its query
/// when already open. Pre-fills from a short single-line transcript text selection when present.
pub(crate) fn open_or_refocus(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    if !can_open(ws) {
        return;
    }
    sync_pinned_owner(ws);
    let was_open = ws.workspace.transcript.find.open;
    let selected = ws
        .workspace
        .transcript
        .selection
        .selected_text(&ws.workspace.transcript.messages);
    let prefill = prefill_from_selection(&selected);
    let cleared_sel = ws.workspace.transcript.selection.has_selection();
    if cleared_sel {
        let _ = ws.workspace.transcript.selection.clear();
    }
    let need_frame = !marks::has_find_frame(&ws.workspace.transcript.selection);
    if !was_open {
        let original = window
            .focused(cx)
            .filter(|owner| owner.is_rendered(window) && *owner != ws.find.input.focus_handle(cx));
        ws.find.return_focus = Some(original.as_ref().unwrap_or(&ws.focus).downgrade());
        ws.workspace.transcript.find.open();
        ws.find.cache = FindCache::default();
        ws.find.scope = Some(FindScope::capture(ws));
        ws.find.pinned_owner = Some((FindScope::capture(ws), ws.connection_mode));
    }
    ws.find.pending_focus = None;
    ws.workspace.sidebar.search_focused = false;
    ws.workspace.composer.focused = false;
    let mut need_chat = cleared_sel || (!was_open && need_frame);
    if let Some(prefill) = prefill {
        ws.find.input.update(cx, |inp, cx| {
            inp.set_text(prefill.clone(), cx);
            inp.select_all();
            cx.notify();
        });
        need_chat |= apply_query_inner(ws, prefill, true, cx);
    } else if !was_open {
        ws.find.input.update(cx, |inp, cx| inp.clear(cx));
        ws.workspace.transcript.find.set_query(String::new());
    } else {
        ws.find.input.update(cx, |inp, cx| {
            inp.select_all();
            cx.notify();
        });
    }
    ws.pending_focus_root = false;
    let handle = ws.find.input.focus_handle(cx);
    window.focus(&handle, cx);
    notify_find(ws, need_chat, cx);
}

/// Closes the find bar from `Escape` dismissal, scheduling focus return to its prior owner.
pub(crate) fn dismiss(ws: &mut Ws, cx: &mut C<'_>) -> bool {
    close_user(ws, None, cx)
}

fn close_user(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) -> bool {
    if !ws.workspace.transcript.find.open {
        return false;
    }
    ws.find.pending_focus = reset_state(ws, cx);
    if let Some(window) = window {
        flush_pending_focus(ws, window, cx);
    }
    notify_find(ws, false, cx);
    true
}

/// Clears any open find bar without stealing focus (used on scope/tab/session/preset changes).
pub(crate) fn clear(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    ws.find.pending_focus = None;
    if !ws.workspace.transcript.find.open {
        ws.find.scope = None;
        ws.find.return_focus = None;
        sync_pinned_owner(ws);
        return;
    }
    let had_focus = window
        .as_deref()
        .is_some_and(|w| ws.find.input.focus_handle(cx).is_focused(w));
    let _ = reset_state(ws, cx);
    if had_focus {
        ws.restore_root_focus(window, cx);
    }
}

fn reset_state(ws: &mut Ws, cx: &mut C<'_>) -> Option<(FindScope, WeakFocusHandle)> {
    ws.find.focused_offline = false;
    ws.workspace.transcript.find.close();
    marks::clear_closed(&ws.workspace.transcript.selection);
    sync_pinned_owner(ws);
    ws.find.input.update(cx, |inp, cx| inp.clear(cx));
    ws.find.cache = FindCache::default();
    ws.find.pending_scroll = None;
    ws.find.scope.take().zip(ws.find.return_focus.take())
}

/// Closes and resets the find bar whenever the active tab, session, profile, mode, or view changes.
pub(crate) fn sync_scope(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    sync_pinned_owner(ws);
    if !ws.workspace.transcript.find.open {
        ws.find.scope = None;
        return;
    }
    let current = FindScope::capture(ws);
    let invalid = !current.nav_native || current.show_connect || current.in_group;
    let changed = ws.find.scope.as_ref().is_some_and(|prev| prev != &current);
    if invalid || changed {
        clear(ws, window, cx);
        notify_find(ws, false, cx);
        return;
    }
    if ws.find.scope.is_none() {
        ws.find.scope = Some(current);
    }
    if !ws.workspace.transcript.find.query.is_empty() {
        let before = (
            ws.workspace.transcript.find.matches.len(),
            ws.workspace.transcript.find.active_index,
        );
        let none_yet = ws.workspace.transcript.find.active_match().is_none();
        if recompute_if_dirty(ws, none_yet) {
            let after = (
                ws.workspace.transcript.find.matches.len(),
                ws.workspace.transcript.find.active_index,
            );
            if after != before {
                cached_panes::redraw_chrome(ws, cx);
            }
        }
    }
}

/// Applies any deferred focus restore triggered while `dismiss_transient_overlays` lacked a window.
pub(crate) fn flush_pending_focus(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    if let Some((scope, owner)) = ws.find.pending_focus.take() {
        // A click elsewhere or navigation can move focus before dismissal.
        // Only the input takes focus in the bar; its icon buttons do not.
        if window
            .focused(cx)
            .is_some_and(|f| f != ws.find.input.focus_handle(cx))
        {
            return;
        }
        if let Some(target) = owner.upgrade()
            && target.is_rendered(window)
            && scope == FindScope::capture(ws)
        {
            if target == ws.composer_input.focus_handle(cx) {
                ws.focus_composer(window, cx);
            } else {
                window.focus(&target, cx);
            }
        } else {
            ws.restore_root_focus(Some(window), cx);
        }
    } else if ws.pending_focus_root {
        ws.restore_root_focus(Some(window), cx);
    }
}

/// Watch the actual dispatch tree, not a prediction of the next viewport. Sticky
/// prompts and detached pages can change later in the draw, even on short chats.
fn watch_button_focus(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    if ws.find.focus_lost.is_none() {
        ws.find.focus_lost = Some(cx.on_focus_lost(window, retire_removed_focus));
    }
    if ws
        .find
        .mounted_button
        .as_ref()
        .is_some_and(|(button, _)| button.is_focused(window))
    {
        return;
    }
    // Capture before the tree swap, including a button just restored by Escape.
    // Never adopt a deliberately focused handle that hasn't mounted yet.
    ws.find.mounted_button = window
        .focused(cx)
        .filter(|owner| {
            owner.tab_stop
                && *owner != ws.composer_input.focus_handle(cx)
                && *owner != ws.find.input.focus_handle(cx)
                && ws.focus.contains(owner, window)
        })
        .map(|owner| (owner, FindScope::capture(ws)));
}

/// GPUI reports a lost path after the swap. Let other listeners move focus
/// first, then repair only the still-focused button in this same chat.
fn retire_removed_focus(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    if let Some((owner, scope)) = ws.find.mounted_button.take() {
        cx.defer_in(window, move |ws, window, cx| {
            if owner.is_focused(window)
                && !owner.is_rendered(window)
                && ws.focus.is_rendered(window)
                && can_open(ws)
                && scope == FindScope::capture(ws)
            {
                ws.restore_root_focus(Some(window), cx);
            }
        });
    }
}

fn sync_open_find(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    let current = FindScope::capture(ws);
    let invalid = !current.nav_native || current.show_connect || current.in_group;
    let changed = ws.find.scope.as_ref().is_some_and(|prev| prev != &current);
    if invalid || changed {
        clear(ws, Some(window), cx);
        return;
    }
    if ws.find.scope.is_none() {
        ws.find.scope = Some(current);
    }
    // Online activation defaults to the composer. Keep the search field if
    // the reader was still typing in this same Find session during the drop.
    if ws.connection_mode == ConnectionMode::Connected {
        if std::mem::take(&mut ws.find.focused_offline)
            && ws.composer_input.focus_handle(cx).is_focused(window)
        {
            ws.workspace.composer.focused = false;
            window.focus(&ws.find.input.focus_handle(cx), cx);
        }
    } else {
        ws.find.focused_offline = ws.find.input.focus_handle(cx).is_focused(window);
    }
    // The first match may only turn up in an older page.
    let none_yet = ws.workspace.transcript.find.active_match().is_none();
    let _ = recompute_if_dirty(ws, none_yet);
    if flush_pending_scroll(ws) {
        cached_panes::redraw_chat(ws, cx);
    }
    schedule_pending_scroll_frame(ws, window, cx);
}

/// Synchronizes scope invalidation, deferred focus, and live message match recomputation in `render`.
pub(crate) fn sync_for_render(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    flush_pending_focus(ws, window, cx);
    sync_pinned_owner(ws);
    if ws.workspace.transcript.find.open {
        if ws.find.pinned_owner.is_none() {
            ws.find.pinned_owner = Some((FindScope::capture(ws), ws.connection_mode));
        }
        sync_open_find(ws, window, cx);
    } else {
        ws.find.scope = None;
    }
    watch_button_focus(ws, window, cx);
}

fn has_message_top(tr: &TranscriptState, idx: usize) -> bool {
    tr.messages.get(idx).is_some_and(|m| {
        !m.id.is_empty()
            && tr
                .message_tops
                .borrow()
                .get(&m.id)
                .is_some_and(f32::is_finite)
    })
}

fn schedule_pending_scroll_frame(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    if ws.find.pending_scroll.is_none() || ws.find.pending_scroll_scheduled {
        return;
    }
    ws.find.pending_scroll_scheduled = true;
    let weak = cx.weak_entity();
    window.on_next_frame(move |_, cx| {
        let _ = weak.update(cx, |ws, cx| {
            ws.find.pending_scroll_scheduled = false;
            if ws.find.pending_scroll.is_some() {
                cached_panes::redraw_chrome(ws, cx);
            }
        });
    });
}

fn scroll_to_hit_inner(ws: &mut Ws, hit: &FindMatch) -> bool {
    if let Some(tool_id) = marks::match_collapsed_tool_id(&ws.workspace.transcript, hit)
        && ws
            .workspace
            .transcript
            .apply_action(&TranscriptAction::ToggleTool(tool_id))
    {
        ws.find.pending_scroll = Some(PendingFindScroll {
            hit: hit.clone(),
            attempts: 0,
            awaiting_blocks: true,
        });
        return true;
    }
    let had_frame = marks::has_find_frame(&ws.workspace.transcript.selection);
    let before_y = ws.transcript_scroll.offset().y;
    let v_ok = workspace_scroll::scroll_to_message_find_match(ws, hit);
    let v_moved = (design(ws.transcript_scroll.offset().y) - design(before_y)).abs() > 0.5;
    let sub_moved = if had_frame {
        let tr = &ws.workspace.transcript;
        let target = marks::active_target_for(tr, hit);
        marks::reveal_sub_scrollers(&tr.selection, &tr.find.query, &target)
    } else {
        false
    };
    if v_ok && !sub_moved && had_frame {
        ws.find.pending_scroll = None;
    } else if ws
        .workspace
        .transcript
        .messages
        .get(hit.message_index)
        .is_some()
    {
        let tr = &ws.workspace.transcript;
        let has_blocks = has_mounted_message_blocks(tr, hit.message_index)
            || marks::has_mounted_find_blocks(&tr.selection, hit.message_index);
        let awaiting_blocks = has_message_top(tr, hit.message_index) && !has_blocks;
        ws.find.pending_scroll = Some(PendingFindScroll {
            hit: hit.clone(),
            attempts: 0,
            awaiting_blocks,
        });
    } else {
        ws.find.pending_scroll = None;
    }
    v_moved || sub_moved || !had_frame
}

#[cfg(test)]
fn scroll_to_hit(ws: &mut Ws, hit: &FindMatch) {
    let _ = scroll_to_hit_inner(ws, hit);
}

fn flush_pending_scroll(ws: &mut Ws) -> bool {
    let Some(pending) = ws.find.pending_scroll.take() else {
        return false;
    };
    if ws.workspace.transcript.find.active_match() != Some(&pending.hit) {
        return false;
    }
    let idx = pending.hit.message_index;
    let tr = &ws.workspace.transcript;
    let has_top = has_message_top(tr, idx);
    let has_blocks =
        has_mounted_message_blocks(tr, idx) || marks::has_mounted_find_blocks(&tr.selection, idx);
    let mut awaiting_blocks = pending.awaiting_blocks;
    let mut need_chat = false;
    if !has_top {
        awaiting_blocks = false;
    } else if !awaiting_blocks || has_blocks {
        let before_y = ws.transcript_scroll.offset().y;
        let v_ok = workspace_scroll::scroll_to_message_find_match(ws, &pending.hit);
        let v_moved = (design(ws.transcript_scroll.offset().y) - design(before_y)).abs() > 0.5;
        let sub_moved = {
            let tr = &ws.workspace.transcript;
            let target = marks::active_target_for(tr, &pending.hit);
            marks::reveal_sub_scrollers(&tr.selection, &tr.find.query, &target)
        };
        need_chat = v_moved || sub_moved;
        if v_ok && !sub_moved {
            return need_chat;
        }
        awaiting_blocks = !has_blocks;
    }
    if pending.attempts < MAX_PENDING_SCROLL_RETRIES {
        ws.find.pending_scroll = Some(PendingFindScroll {
            hit: pending.hit,
            attempts: pending.attempts + 1,
            awaiting_blocks,
        });
    }
    need_chat
}

fn apply_query_inner(ws: &mut Ws, query: String, scroll_on_change: bool, cx: &mut C<'_>) -> bool {
    let prev = ws.workspace.transcript.find.active_match().cloned();
    ws.workspace.transcript.find.set_query(query);
    ws.find.cache.refresh(&mut ws.workspace.transcript);
    let next = ws.workspace.transcript.find.active_match().cloned();
    let mut need_chat = false;
    if next.is_none() {
        ws.find.pending_scroll = None;
        marks::clear_painted_marks(&ws.workspace.transcript.selection);
    } else if scroll_on_change
        && next != prev
        && let Some(hit) = next
    {
        need_chat = scroll_to_hit_inner(ws, &hit);
    }
    if !ws.workspace.transcript.find.query.is_empty() {
        workspace_scroll::older::want_whole(ws, None, cx);
    }
    need_chat
}

pub(crate) fn apply_query(ws: &mut Ws, query: String, scroll_on_change: bool, cx: &mut C<'_>) {
    let need_chat = apply_query_inner(ws, query, scroll_on_change, cx);
    notify_find(ws, need_chat, cx);
}

/// Steps to the next (`forward == true`) or previous match (wrapping) and scrolls it into view.
pub(crate) fn step(ws: &mut Ws, forward: bool, cx: &mut C<'_>) {
    if !ws.workspace.transcript.find.open {
        return;
    }
    let _ = recompute_if_dirty(ws, false);
    let prev = ws.workspace.transcript.find.active_match().cloned();
    let next = if forward {
        ws.workspace.transcript.find.next_match().cloned()
    } else {
        ws.workspace.transcript.find.prev_match().cloned()
    };
    let mut need_chat = false;
    if let Some(hit) = next {
        if prev.as_ref() != Some(&hit) || ws.workspace.transcript.find.matches.len() == 1 {
            need_chat = scroll_to_hit_inner(ws, &hit);
        }
    } else {
        ws.find.pending_scroll = None;
    }
    notify_find(ws, need_chat, cx);
}

/// Handles `Mod+G` / `Mod+Shift+G` from anywhere while open, and `Enter` / `Shift+Enter` when
/// the find input holds focus (fallback for direct `handle_key_down` dispatch).
pub(crate) fn try_key(ws: &mut Ws, event: &KeyDownEvent, window: &Window, cx: &mut C<'_>) -> bool {
    if !ws.workspace.transcript.find.open || !can_open(ws) {
        return false;
    }
    let ks = &event.keystroke;
    let m = ks.modifiers;
    let key = ks.key.as_str();
    let cmd_mod = primary_cmd_mod(m, cfg!(target_os = "macos"));
    if cmd_mod && !m.alt && !m.function && key.eq_ignore_ascii_case("g") {
        step(ws, !m.shift, cx);
        cx.stop_propagation();
        return true;
    }
    if key == "enter"
        && !m.platform
        && !m.control
        && !m.alt
        && !m.function
        && ws.find.input.focus_handle(cx).is_focused(window)
        && ws.find.input.read(cx).marked_range().is_none()
    {
        step(ws, !m.shift, cx);
        cx.stop_propagation();
        return true;
    }
    false
}

fn on_input_capture_key_down(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    if !ws.workspace.transcript.find.open || ws.find.input.read(cx).marked_range().is_some() {
        return;
    }
    let ks = &event.keystroke;
    let m = ks.modifiers;
    let key = ks.key.as_str();
    let cmd_mod = primary_cmd_mod(m, cfg!(target_os = "macos"));
    if key == "escape" && !m.platform && !m.control && !m.alt && !m.shift && !m.function {
        if ws.dismiss_transient_overlays(cx) {
            flush_pending_focus(ws, window, cx);
        }
        cx.stop_propagation();
    } else if !can_open(ws) {
    } else if (key == "enter" && !m.platform && !m.control && !m.alt && !m.function)
        || (cmd_mod && !m.alt && !m.function && key.eq_ignore_ascii_case("g"))
    {
        step(ws, !m.shift, cx);
        cx.stop_propagation();
    } else if cmd_mod && !m.alt && !m.shift && !m.function && key.eq_ignore_ascii_case("f") {
        if !event.is_held {
            open_or_refocus(ws, window, cx);
        }
        cx.stop_propagation();
    }
}

fn resolve_anchor(ws: &Ws, window: &Window) -> Point<Pixels> {
    let vw = design(window.viewport_size().width);
    if !ws.workspace.transcript.messages.is_empty() {
        let sb = ws.transcript_scroll.bounds();
        let (sx, sy, sw, sh) = (
            design(sb.origin.x),
            design(sb.origin.y),
            design(sb.size.width),
            design(sb.size.height),
        );
        if [sx, sy, sw, sh].into_iter().all(f32::is_finite) && sw > 0.0 && sh > 0.0 {
            let (x, y) = wings_transcript::find::find_bar_anchor_in_viewport(sx + sw, sy, vw);
            if x.is_finite() && y.is_finite() {
                return point(px(x), px(y));
            }
        }
    }
    let safe_w = if vw.is_finite() && vw > 0.0 {
        vw
    } else {
        FALLBACK_WIDTH_PX
    };
    let x = (safe_w - FIND_BAR_RIGHT_MARGIN_PX).max(FIND_BAR_VIEWPORT_MARGIN_PX);
    point(px(x), px(FALLBACK_TOP_PX))
}

/// Mounts the deferred floating find bar onto `root` when active on the native chat transcript.
///
/// Returns `root` completely untouched whenever the find bar is closed.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, window: &Window, cx: &mut C<'_>) -> Div {
    if !ws.workspace.transcript.find.open
        || ws.shell.active_nav != NavDestination::Chats
        || ws.show_connect()
        || gc::has_active_room(ws)
    {
        return root;
    }
    let raw = div()
        .w_full()
        .min_w_0()
        .capture_key_down(cx.listener(on_input_capture_key_down))
        .child(ws.find.input.clone())
        .into_any_element();
    let foc = ws.find.input.focus_handle(cx).is_focused(window);
    let input = wings_transcript::find::wrap_find_input(raw, foc, theme);
    let weak = cx.weak_entity();
    let bar = render_find_bar(
        &ws.workspace.transcript.find,
        input,
        resolve_anchor(ws, window),
        theme,
        move |action, window, cx| {
            let _ = weak.update(cx, |this, cx| match action {
                FindAction::Prev => step(this, false, cx),
                FindAction::Next => step(this, true, cx),
                FindAction::Clear => {
                    this.find.input.update(cx, |inp, cx| inp.clear(cx));
                    let _ = apply_query_inner(this, String::new(), false, cx);
                    window.focus(&this.find.input.focus_handle(cx), cx);
                }
                FindAction::Close => {
                    let _ = close_user(this, Some(window), cx);
                }
            });
        },
    );
    root.child(bar)
}

fn recompute_if_dirty(ws: &mut Ws, reveal_first: bool) -> bool {
    let tr = &mut ws.workspace.transcript;
    if !ws.find.cache.refresh(tr) {
        return false;
    }
    if reveal_first && let Some(hit) = tr.find.active_match().cloned() {
        let _ = scroll_to_hit_inner(ws, &hit);
    }
    true
}

#[cfg(test)]
#[path = "find_glue_tests.rs"]
mod tests;
