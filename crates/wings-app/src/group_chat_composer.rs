//! The message box of an open group chat, with the line above it that says where the
//! discussion is.

use gpui::{
    Context, Div, Focusable, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
    relative,
};
use wings_composer::render_flat_composer_edge;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use super::super::room::{RoomFence, is_room_stale};
use super::{STAGE_MAX_W, ViewCtx, activity, attachments, col, mentions, reply, row};
use crate::workspace::WingsWorkspace;

impl super::super::GroupChatController {
    pub(in super::super) fn room_composing(&self, cx: &gpui::App) -> bool {
        self.room_composer
            .as_ref()
            .is_some_and(|input| input.read(cx).marked_range().is_some())
    }
}

// Before repaint an action can still be dispatched by a retired frame.
fn send_from(owner: RoomFence, ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !is_room_stale(ws, owner, cx) {
        _ = attachments::send_room_message_with_attachments(ws, cx);
    }
}

fn room_dictation_strip(
    ws: &WingsWorkspace,
    room_gen: u64,
    owner: RoomFence,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Option<Div> {
    let weak = cx.entity().downgrade();
    crate::voice_ctrl::render_room_strip(ws, room_gen, theme, move |action, _, cx| {
        let _ = weak.update(cx, |ws, cx| {
            if !is_room_stale(ws, owner, cx) {
                crate::voice_ctrl::handle_room_strip_action(ws, action, cx);
            }
        });
    })
}

fn allowed_while_locked(ev: &gpui::KeyDownEvent) -> bool {
    let m = ev.keystroke.modifiers;
    let k = ev.keystroke.key.as_str();
    let copy_or_all = (m.platform || m.control) && !m.alt && matches!(k, "c" | "a");
    let nav = matches!(
        k,
        "escape"
            | "left"
            | "right"
            | "up"
            | "down"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "tab"
    );
    copy_or_all || nav
}

pub(super) fn render_composer(
    ws: &WingsWorkspace,
    vc: &ViewCtx<'_>,
    window: &mut Window,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let (active, theme) = (vc.active, vc.theme);
    let composer_locked =
        !active.journal_restored || (!active.sending && active.pending_send.is_some());
    let can_send = active.is_canonical
        && active.journal_restored
        && vc.online
        && active.state_meta.driver_status.is_some()
        && !active.sending
        && !active.stopping
        && !vc.uploading
        && (active.pending_send.is_some()
            || !active.draft.trim().is_empty()
            || vc.has_staged_attachments);
    let label = if active.pending_send.is_some() {
        strings::COMMON_RETRY
    } else {
        strings::COMMON_SEND
    };
    let focused = active
        .composer
        .as_ref()
        .is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window));
    let (hover_bg, ring) = (theme.chrome_hover(), theme.focus_ring());
    let owner = active.input_owner;
    let w_send = cx.entity().downgrade();
    let w_press = w_send.clone();
    // `.room-composer-send` (`portal-composer.css:724-766`): flat text + return arrow inside
    // the unified composer surface; disabled keeps opacity 1.0 with tertiary ink.
    let send_btn = row()
        .id("group-room-send")
        .debug_selector(|| "group-room-send".to_owned())
        .role(Role::Button)
        .aria_label(label)
        .flex_none()
        .h(px(36.0))
        .px(px(5.0))
        .gap(px(5.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .bg(theme.transparent())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_regular())
        .line_height(relative(1.4))
        .whitespace_nowrap()
        .text_color(if can_send {
            theme.text_primary()
        } else {
            theme.text_tertiary()
        })
        // A press must not blur (and commit) the input or arm a click
        // that can outlive composition.
        .capture_any_mouse_down(move |ev, window, cx| {
            if ev.button == MouseButton::Left
                && w_press
                    .read_with(cx, |ws, cx| {
                        is_room_stale(ws, owner, cx) || ws.group_chats.room_composing(cx)
                    })
                    .unwrap_or(true)
            {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .when(!can_send, |el| el.cursor_default())
        .when(can_send, |el| {
            el.tab_index(0)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .focus_visible(move |s| s.border_color(ring))
                .on_click(move |_, _, cx| {
                    _ = w_send.update(cx, |ws, cx| send_from(owner, ws, cx));
                })
        })
        .child(SharedString::new_static(label))
        .child(icon(Icon::CornerDownLeft, 16.0, theme.text_tertiary()));
    let mut wrap = row()
        .flex_1()
        .min_w_0()
        .min_h(px(36.0))
        .px(px(4.0))
        .py(px(6.0))
        .when(composer_locked, |el| el.cursor_default())
        .when(!composer_locked, |el| el.cursor_text());
    if let Some(input) = active.composer.clone() {
        let target = input.clone();
        let w_key = cx.entity().downgrade();
        let editor = input.clone();
        let mentions_open = active.mentions.completion_open;
        wrap = wrap
            // Run before the mention handler changes its local selection or the
            // attachment and retry shortcuts bypass the editor's own IME guard.
            .capture_key_down(move |ev, window, cx| {
                let key = ev.keystroke.key.as_str();
                let owns_key = key == "enter"
                    || (mentions_open && matches!(key, "tab" | "escape" | "up" | "down"));
                if owns_key
                    && editor.focus_handle(cx).is_focused(window)
                    && editor.read(cx).marked_range().is_some()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .when(composer_locked, |el| {
                let w_lock = cx.entity().downgrade();
                el.capture_key_down(move |ev, _, cx| {
                    let m = ev.keystroke.modifiers;
                    let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
                    if plain && ev.keystroke.key == "enter" {
                        cx.stop_propagation();
                        _ = w_lock.update(cx, |ws, cx| send_from(owner, ws, cx));
                    } else if !allowed_while_locked(ev) {
                        cx.stop_propagation();
                    }
                })
            })
            .capture_key_down(mentions::keys(active, cx))
            .capture_key_down(move |ev, _, cx| {
                let m = ev.keystroke.modifiers;
                let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
                if plain && ev.keystroke.key == "enter" {
                    let _ = w_key.update(cx, |ws, cx| {
                        if attachments::should_intercept_enter(ws, cx) {
                            cx.stop_propagation();
                            send_from(owner, ws, cx);
                        }
                    });
                }
            })
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                w.focus(&target.read(cx).focus_handle(cx), cx);
                cx.stop_propagation();
            })
            .child(div().w_full().min_w_0().child(input.into_any_element()));
    }
    let list = mentions::list(vc, window, cx);
    let bar = row()
        .w_full()
        .items_end()
        .gap(px(4.0))
        .children(attachments::render_attach_button(vc, cx))
        .child(wrap)
        .child(send_btn);
    let inset = if theme.is_dark() { 0.0 } else { 1.0 };
    let grid = col()
        .w_full()
        .min_w_0()
        .px(px(7.0 - inset))
        .pt(px(8.0 - inset))
        .pb(px(8.0))
        .gap(px(4.0))
        .children(reply::reply_chip(vc, cx))
        .children(room_dictation_strip(ws, active.room_gen, owner, theme, cx))
        .children(attachments::render_staged_strip(ws, vc, cx))
        .child(bar);
    let surface = col()
        .debug_selector(|| "group-room-composer-surface".to_owned())
        .w_full()
        .min_w_0()
        .rounded_t(px(radius::PORTAL_RADIUS_PANEL))
        .rounded_b(px(0.0))
        .bg(theme.composer_fill())
        .when(!theme.is_dark(), |el| {
            el.border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(theme.border_hairline())
        })
        .overflow_hidden()
        .child(grid)
        .child(render_flat_composer_edge(focused, theme));
    // A repaint must not pass a pending mouse-down to another room's
    // Send button or deferred mention rows, even when returning to this room.
    let surface_host = div()
        .id(("group-room-input", active.room_gen))
        .relative()
        .w_full()
        .min_w_0()
        .children(list.map(|l| {
            div()
                .id(("room-mentions", active.mention_gen))
                .absolute()
                .top_0()
                .left_0()
                .child(l)
        }))
        .child(surface);
    let restored_line = active.restored_pending.then(|| {
        div()
            .debug_selector(|| "group-room-restored-pending".to_owned())
            .text_size(px(11.0))
            .text_color(theme.text_tertiary())
            .child(SharedString::new_static(
                strings::BOTS_CANONICAL_RESTORED_PENDING_SEND,
            ))
    });
    let hint_line = active.send_hint.as_ref().map(|hint| {
        div()
            .debug_selector(|| "group-room-send-hint".to_owned())
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .text_color(theme.text_secondary())
            .child(SharedString::from(hint.clone()))
    });
    let held_line = active
        .held_draft
        .as_ref()
        .filter(|h| !h.is_empty())
        .map(|held| {
            let mut summary = held.text.trim().to_owned();
            if !held.attachments.is_empty() {
                let names: Vec<&str> = held.attachments.iter().map(|a| a.name.as_str()).collect();
                let list = names.join(", ");
                if summary.is_empty() {
                    summary = list;
                } else {
                    summary = format!("{summary} ({list})");
                }
            }
            row()
                .debug_selector(|| "group-room-held-draft".to_owned())
                .min_w_0()
                .gap(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(theme.control())
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .child(
                    div()
                        .flex_none()
                        .font_weight(Theme::weight_medium())
                        .text_color(theme.text_primary())
                        .child(SharedString::new_static(strings::SIDEBAR_FILTER_DRAFT)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text_secondary())
                        .child(wings_ui::one_line(summary)),
                )
        });
    div()
        .debug_selector(|| "group-chat-room-composer".to_owned())
        .flex_none()
        .w_full()
        .min_w_0()
        .px(px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER))
        .pt(px(spacing::PORTAL_SPACE_TIGHT))
        .pb(px(spacing::PORTAL_COMPOSER_DOCK_FLOOR))
        .child(
            col()
                .w_full()
                .max_w(px(STAGE_MAX_W))
                .mx_auto()
                .gap(px(6.0))
                .children(restored_line)
                .children(hint_line)
                .children(held_line)
                .children(activity::cycle_strip(vc))
                .child(surface_host),
        )
}
