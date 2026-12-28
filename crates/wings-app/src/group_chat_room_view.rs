//! Native GPUI view for an open canonical group chat room (`QA-8` Part 3).
//!
//! Uses only Wings theme tokens, generated `wings-icons` glyphs, and `wings-i18n` copy.
//! Never applies `.flex().flex_col()` directly to `overflow_y_scroll()`.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, AnyView, App, Context, Div, Entity, ExternalPaths, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_composer::ComposerInput;
use wings_i18n::generated::strings;
use wings_protocol::groups::CanonicalRoomMember;
use wings_protocol::groups_status::{RoomLive, RoomLog};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_transcript::model::TranscriptState;
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};

use super::room::{ActiveGroupRoom, Pauses, is_room_online, refresh_active_room, reload_journal};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_dialog::disband_tooltip;

#[path = "group_chat_activity.rs"]
mod activity;
#[path = "group_chat_attachments.rs"]
pub(super) mod attachments;
#[path = "group_chat_composer.rs"]
mod composer;
#[path = "group_chat_header.rs"]
mod header;
#[path = "group_chat_history.rs"]
pub(super) mod history;
#[path = "group_chat_member_editor.rs"]
mod member_editor;
#[path = "group_chat_mentions.rs"]
mod mentions;
#[path = "group_chat_overview.rs"]
pub(crate) mod overview;
#[path = "group_chat_peer_rows.rs"]
pub(super) mod peer_rows;
#[path = "group_chat_rename.rs"]
mod rename;
#[path = "group_chat_reply.rs"]
mod reply;
#[path = "group_chat_room_edit.rs"]
pub(super) mod room_edit;
#[path = "group_chat_room_rows.rs"]
mod rows;
#[path = "group_chat_scroll.rs"]
mod scroll;
#[path = "group_chat_settings.rs"]
pub(super) mod settings;

pub(super) use attachments::send_room_message_with_attachments;
pub(crate) use attachments::stage_pasted_paths;
use composer::render_composer;
use header::render_header;
pub(crate) use history::{RoomProjection, with_selection_messages};
pub(super) use mentions::{refresh as refresh_mentions, refresh_open as refresh_open_mentions};
pub(super) use rename::{
    RoomRenameState, begin_room_rename, cancel_room_rename, submit_room_rename,
};
pub(crate) use reply::RoomReply;
pub(super) use reply::{keep_draft, remainder_after_sent, restore_draft};
pub(super) use rows::refused;
use rows::{AvatarSources, render_discard_question, render_pending_card};
#[cfg(test)]
pub(super) use rows::{initials_for, is_danger_notice, parse_message_blocks};
pub(crate) use scroll::StickyScroll;

#[cfg(test)]
pub(super) fn render_event_for_test(
    ws: &WingsWorkspace,
    event: &wings_protocol::groups_room::CanonicalRoomEvent,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Option<Div> {
    let active = ws.group_chats.active_room.as_ref()?;
    let members = active
        .room
        .as_ref()
        .map_or(&[][..], |r| r.members.as_slice());
    let vc = ViewCtx {
        active,
        live: active.live(),
        members,
        log: active.log(),
        pauses: active.pauses(),
        avatars: AvatarSources {
            appearances: &ws.live.cached_appearances,
            avatar_assets: &ws.live.cached_avatar_assets,
            agent_avatars: &ws.workspace.sidebar.agent_avatars,
        },
        transcript: &ws.workspace.transcript,
        online: is_room_online(ws),
        ref_epoch_s: ws.workspace.reference_epoch_s,
        rename: None,
        can_upload: attachments::offers_upload(ws),
        can_download: attachments::offers_download(ws),
        chrome_key: (
            ws.shell.sidebar_open,
            ws.browser_pane.tools.covers_browser(),
            ws.browser_pane.tools.width().round() as i32,
        ),
        can_manage_members: member_editor::can_manage_members(ws, active),
        uploading: false,
        downloading: false,
        has_staged_attachments: false,
        link_caps: crate::workspace::workspace_panes::link_menu_caps(ws),
        theme,
    };
    rows::render_event(0, event, &vc, cx)
}

#[cfg(test)]
pub(super) fn seed_render_room_for_test(
    ws: &mut WingsWorkspace,
) -> Vec<wings_protocol::groups_room::CanonicalRoomEvent> {
    use crate::live_rest::ProfileAppearance;
    use serde_json::json;
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aRX0AAAAASUVORK5CYII=";
    let (a, b) = (
        ProfileAppearance {
            color: Some("violet".into()),
            shape: Some("orb:12".into()),
            ..Default::default()
        },
        ProfileAppearance {
            image: Some(png.into()),
            has_avatar: true,
            ..Default::default()
        },
    );
    ws.live.cached_appearances.insert("alpha".into(), a);
    ws.live.cached_appearances.insert("beta".into(), b);
    let room_json = json!({
        "room_id": "r1",
        "name": "Ops",
        "members": [
            { "member_id": "alpha", "profile": "alpha", "handle": "alpha", "display_name": "Alpha" },
            { "member_id": "beta", "profile": "beta", "handle": "beta", "display_name": "Beta" },
            { "member_id": "delta", "profile": "delta", "handle": "delta", "display_name": "Delta", "target": { "kind": "peer", "profile": "alpha" } }
        ]
    });
    let events_json = json!([
        { "seq": 1, "kind": "message.member", "actor": { "kind": "member", "id": "alpha", "display_name": "Alpha" }, "payload": { "text": "| A | B |\n|---|---|\n| **1** | `x` |\n\n```rs\nfn f() {}\n```\n[doc](https://example.com)" }, "created_at": 1_700_000_000.0 },
        { "seq": 2, "kind": "message.member", "actor": { "kind": "member", "id": "beta" }, "payload": { "text": "photo reply" }, "created_at": 1_700_000_001.0 },
        { "seq": 3, "kind": "message.member", "actor": { "kind": "member", "id": "gamma" }, "payload": { "text": "" }, "created_at": 1_700_000_002.0 },
        { "seq": 4, "kind": "message.member", "actor": { "kind": "member", "id": "delta" }, "payload": { "text": "|1|2|3|4|5|6|\n|-|-|-|-|-|-|\n|a|b|c|d|e|f|" }, "created_at": 1_700_000_003.0 },
        { "seq": 5, "kind": "message.user", "actor": { "kind": "user", "id": "desktop" }, "payload": { "text": "**check** https://example.com" }, "created_at": 1_700_000_004.0 },
        { "seq": 6, "kind": "message.user", "actor": { "kind": "user", "id": "desktop" }, "payload": { "text": "" }, "created_at": 1_700_000_005.0 },
        { "seq": 7, "kind": "authority.lost", "payload": {} },
        { "seq": 8, "kind": "turn.failed", "payload": { "member_id": "alpha", "error": "timeout" } },
        { "seq": 9, "kind": "member.unavailable", "payload": { "member_id": "gamma" } },
        { "seq": 10, "kind": "room.routed", "payload": { "member_ids": ["alpha"] } },
        { "seq": 11, "kind": "room.assignment", "payload": { "lead_member_id": "alpha", "member_ids": ["beta"] } },
        { "seq": 12, "kind": "room.continued", "payload": {} },
        { "seq": 13, "kind": "turn.cancelled", "payload": { "member_id": "alpha" } },
        { "seq": 14, "kind": "turn.deferred", "payload": { "member_id": "beta" } },
        { "seq": 15, "kind": "room.stop_requested", "payload": {} },
        { "seq": 16, "kind": "room.disbanded", "payload": {} }
    ]);
    let events: Vec<_> = serde_json::from_value(events_json).unwrap();
    if let Some(active) = ws.group_chats.active_room.as_mut() {
        active.room = Some(serde_json::from_value(room_json).unwrap());
        active.events = events.clone();
    }
    events
}

const STAGE_MAX_W: f32 = 768.0;
const MEMBER_TURN_GAP_PX: f32 = 20.0;
const NOTICE_TO_MSG_GAP_PX: f32 = 16.0;
const PENDING_CARD_GAP_PX: f32 = 12.0;

pub(super) fn header_tooltip(text: impl Into<SharedString>, theme: Theme, cx: &mut App) -> AnyView {
    disband_tooltip(text.into().to_string(), theme, cx)
}

pub(super) struct ViewCtx<'a> {
    pub(super) active: &'a ActiveGroupRoom,
    pub(super) live: Rc<RoomLive>,
    pub(super) members: &'a [CanonicalRoomMember],
    pub(super) log: Rc<RoomLog>,
    pub(super) pauses: Rc<Pauses>,
    pub(super) avatars: AvatarSources<'a>,
    pub(super) transcript: &'a TranscriptState,
    pub(super) online: bool,
    pub(super) ref_epoch_s: i64,
    pub(super) rename: Option<&'a Entity<ComposerInput>>,
    pub(super) can_upload: bool,
    pub(super) can_download: bool,
    pub(super) chrome_key: (bool, bool, i32),
    pub(super) can_manage_members: bool,
    pub(super) uploading: bool,
    pub(super) downloading: bool,
    pub(super) has_staged_attachments: bool,
    pub(super) link_caps: wings_transcript::selection::LinkMenuCaps,
    pub(super) theme: &'a Theme,
}

pub(super) fn col() -> Div {
    div().flex().flex_col()
}

pub(super) fn row() -> Div {
    div().flex().items_center()
}

pub(super) fn fill_tpl(template: &str, pairs: &[(&str, &str)]) -> String {
    pairs.iter().fold(template.to_owned(), |acc, (k, v)| {
        acc.replace(&format!("{{{k}}}"), v)
    })
}

pub(super) fn gated_btn(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    style: (ButtonVariant, ButtonSize, bool),
    theme: &Theme,
    on_click: impl Fn(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) + 'static,
    cx: &Context<WingsWorkspace>,
) -> gpui::Stateful<Div> {
    let (variant, size, enabled) = style;
    let (weak, label, ring) = (cx.entity().downgrade(), label.into(), theme.focus_ring());
    button(id, label.clone(), variant, size, theme)
        .role(Role::Button)
        .aria_label(label)
        .when(!enabled, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(enabled, |el| {
            el.tab_index(0)
                .focus_visible(move |s| s.border_1().border_color(ring))
                .on_click(move |_, w, cx| {
                    let _ = weak.update(cx, |ws, cx| on_click(ws, w, cx));
                })
        })
}

/// Primary `<Button variant="default">` rendered inside the room stage (`button.tsx` +
/// `portal-controls.css:79-85`): uses `--color-primary` / `--color-primary-foreground`
/// (`#8585ff`/`#0e0e10` dark, `#0000f2`/`#f2f2f2` light) at rest rather than page brand blue.
pub(super) fn primary_stage_btn(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    small: bool,
    enabled: bool,
    theme: &Theme,
    on_click: impl Fn(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) + 'static,
    cx: &Context<WingsWorkspace>,
) -> gpui::Stateful<Div> {
    let (weak, label) = (cx.entity().downgrade(), label.into());
    let (min_h, pad_x) = if small {
        (spacing::PORTAL_TARGET_MIN, 9.0)
    } else {
        (28.0, 11.0)
    };
    let (hover_bg, active_bg, hover_fg, ring) = (
        theme.brand_hover(),
        theme.brand_pressed(),
        theme.text_on_brand(),
        theme.focus_ring(),
    );
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .min_h(px(min_h))
        .px(px(pad_x))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .bg(theme.primary())
        .text_color(theme.text_on_primary())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .when(!enabled, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(enabled, |el| {
            el.cursor_pointer()
                .tab_index(0)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(move |s| s.bg(active_bg).text_color(hover_fg))
                .focus_visible(move |s| s.border_color(ring))
                .on_click(move |_, w, cx| {
                    let _ = weak.update(cx, |ws, cx| on_click(ws, w, cx));
                })
        })
        .child(label)
}

fn render_banner(
    sel: &'static str,
    text: String,
    danger: bool,
    action: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let (bg, border, ink) = if danger {
        (
            theme.badge_error_fill(),
            theme.border_danger(),
            theme.badge_error_ink(),
        )
    } else {
        (
            theme.badge_neutral_fill(),
            theme.border_divider(),
            theme.badge_neutral_ink(),
        )
    };
    let d = row()
        .debug_selector(move || sel.to_owned())
        .w_full()
        .min_w_0();
    let d = d.justify_between().gap(px(8.0)).px(px(12.0)).py(px(6.0));
    let d = d.bg(bg).border_b_1().border_color(border);
    d.text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(ink)
        .child(div().min_w_0().flex_1().child(SharedString::from(text)))
        .when_some(action, |el, btn| el.child(btn))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrevRow {
    None,
    User,
    Member,
    Notice,
}

fn row_top_gap(prev: PrevRow, next: PrevRow) -> f32 {
    match (prev, next) {
        (PrevRow::None, _) => 0.0,
        (PrevRow::User | PrevRow::Member, PrevRow::User) => spacing::PORTAL_CONVERSATION_TURN_GAP,
        (PrevRow::User | PrevRow::Member, PrevRow::Member) => MEMBER_TURN_GAP_PX,
        (PrevRow::Notice, PrevRow::User | PrevRow::Member) => NOTICE_TO_MSG_GAP_PX,
        (_, PrevRow::Notice) => spacing::PORTAL_SPACE_TIGHT,
        (_, PrevRow::None) => 0.0,
    }
}

/// Keep the history and tail on the same centered, stage-capped reading column.
fn room_column(content: Div, window: &Window) -> Div {
    use wings_shell::narrow::WidthClass;
    let width = wings_ui::scale::design(window.viewport_size().width);
    let inset = if WidthClass::of(width) == WidthClass::Compact {
        spacing::PORTAL_SPACE_COMPACT
    } else {
        spacing::PORTAL_COMPOSER_INSET
    };
    let column = div()
        .w_full()
        .min_w_0()
        .mx_auto()
        .max_w(px(STAGE_MAX_W))
        .child(content);
    div()
        .w_full()
        .min_w_0()
        .px(px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER
            + spacing::PORTAL_SCROLLBAR_SIZE
            + inset))
        .child(column)
}

/// Everything the parts of the open room are drawn from.
pub(super) fn view_ctx<'a>(
    ws: &'a WingsWorkspace,
    theme: &'a Theme,
    cx: &App,
) -> Option<ViewCtx<'a>> {
    let active = ws.group_chats.active_room.as_ref()?;
    let members = active
        .room
        .as_ref()
        .map(|r| r.members.as_slice())
        .unwrap_or(&[]);
    let checking =
        ws.group_chats.last_capabilities.is_none() && ws.group_chats.caps_flight.is_in_flight();
    let (uploading, downloading, has_staged_attachments) =
        attachments::status_flags(ws, active.room_gen, cx);
    Some(ViewCtx {
        active,
        live: active.live(),
        members,
        log: active.log(),
        pauses: active.pauses(),
        avatars: AvatarSources {
            appearances: &ws.live.cached_appearances,
            avatar_assets: &ws.live.cached_avatar_assets,
            agent_avatars: &ws.workspace.sidebar.agent_avatars,
        },
        transcript: &ws.workspace.transcript,
        online: is_room_online(ws),
        ref_epoch_s: ws.workspace.reference_epoch_s,
        rename: ws
            .group_chats
            .room_rename
            .as_ref()
            .filter(|r| r.room_id == active.room_id)
            .map(|r| &r.input),
        can_upload: !checking && attachments::offers_upload(ws),
        can_download: attachments::offers_download(ws),
        chrome_key: (
            ws.shell.sidebar_open,
            ws.browser_pane.tools.covers_browser(),
            ws.browser_pane.tools.width().round() as i32,
        ),
        can_manage_members: !checking && member_editor::can_manage_members(ws, active),
        uploading,
        downloading,
        has_staged_attachments,
        link_caps: crate::workspace::workspace_panes::link_menu_caps(ws),
        theme,
    })
}

pub(crate) fn render_active_room(
    ws: &WingsWorkspace,
    theme: &Theme,
    window: &mut Window,
    cx: &Context<WingsWorkspace>,
) -> Option<AnyElement> {
    let vc = view_ctx(ws, theme, cx)?;
    let active = vc.active;
    let pause_id = active.events.iter().rev().find_map(|ev| {
        let paused = vc.pauses.get(&ev.seq).filter(|p| p.actionable);
        paused.map(|p| p.discussion_event_id.clone())
    });
    let expected_gen = active.room_gen;
    let can_drop = attachments::can_drop_files(ws, active);
    let mut stage = col()
        .relative()
        .group("room-drop-stage")
        .debug_selector(|| "group-chat-room-stage".to_owned())
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(theme.stage_fill())
        .font_family(wings_ui::faces::body())
        .text_color(theme.text_primary())
        .on_drop(cx.listener(move |ws, paths: &ExternalPaths, _, cx| {
            cx.stop_propagation();
            let files = paths.paths().to_vec();
            if !files.is_empty() {
                _ = attachments::drop_paths(ws, expected_gen, files, cx);
            }
        }))
        .child(render_header(&vc, pause_id, ws.shell.overview_open, cx));
    if let Some(msg) = active.unsupported_notice.as_ref() {
        stage = stage.child(render_banner(
            "group-room-legacy-banner",
            msg.clone(),
            false,
            None,
            theme,
        ));
    }
    if active.journal_error.is_some() {
        let reload = gated_btn(
            "group-room-journal-reload",
            strings::BOTS_CANONICAL_JOURNAL_RELOAD,
            (ButtonVariant::Secondary, ButtonSize::Sm, true),
            theme,
            |ws, _, cx| reload_journal(ws, cx),
            cx,
        )
        .debug_selector(|| "group-room-journal-reload".to_owned())
        .into_any_element();
        stage = stage.child(render_banner(
            "group-room-journal-error-banner",
            strings::BOTS_CANONICAL_JOURNAL_LOAD_FAILED.to_owned(),
            true,
            Some(reload),
            theme,
        ));
    }
    if let Some(err) = active.error.as_ref() {
        let retry = active.is_canonical.then(|| {
            gated_btn(
                "group-room-error-refresh",
                strings::COMMON_REFRESH,
                (ButtonVariant::Secondary, ButtonSize::Sm, vc.online),
                theme,
                |ws, _, cx| refresh_active_room(ws, cx),
                cx,
            )
            .into_any_element()
        });
        stage = stage.child(render_banner(
            "group-room-error-banner",
            err.clone(),
            true,
            retry,
            theme,
        ));
    }
    if let Some(notice) = active.notice.as_ref() {
        stage = stage.child(render_banner(
            "group-room-notice-banner",
            notice.clone(),
            false,
            None,
            theme,
        ));
    }
    if active.is_canonical && active.state_meta.loaded && active.state_meta.driver_status.is_none()
    {
        stage = stage.child(render_banner(
            "group-room-driver-banner",
            strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE.to_owned(),
            false,
            None,
            theme,
        ));
    }

    stage = stage.children(member_editor::render_panel(ws, &vc, cx));
    stage = stage.children(peer_rows::render(ws, &vc, cx));

    let mut tail = col()
        .w_full()
        .min_w_0()
        .pb(px(MEMBER_TURN_GAP_PX))
        .child(active.typing.clone());
    if let Some(driver) = active.state_meta.driver_status.as_ref() {
        for (idx, action) in driver.pending_actions.iter().enumerate() {
            let card = render_pending_card(idx, action, &vc, cx);
            let first = idx == 0 && active.events.is_empty();
            tail = tail.child(card.when(!first, |el| el.mt(px(PENDING_CARD_GAP_PX))));
        }
    }
    let tail = room_column(tail.children(render_discard_question(&vc, cx)), window);

    let driver = active.state_meta.driver_status.as_ref();
    let waiting = driver.map_or(0, |d| d.pending_actions.len());
    let after_log = (
        active.events.len(),
        active.last_seq,
        waiting
            + vc.live
                .statuses
                .iter()
                .filter(|(_, s)| s.busy().is_some())
                .count(),
    );
    // Block-layout scroll container (never `.flex().flex_col()` on `overflow_y_scroll()`).
    let scroll = div()
        .id("group-chat-room-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .min_w_0()
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(active.scroll.follow(after_log))
        .on_scroll(cx.listener(|ws, _, window, cx| {
            let Some(active) = ws.group_chats.active_room.as_ref() else {
                return;
            };
            if active.pending_scroll.get().is_none() {
                active.scroll.note_user_scroll();
            }
            let (history, weak) = (active.history.clone(), cx.entity().downgrade());
            window.defer(cx, move |w, cx| {
                let dirty = weak.upgrade().is_some_and(|ws| {
                    ws.read(cx)
                        .group_chats
                        .active_room
                        .as_ref()
                        .is_some_and(|a| history.read(cx).scroll_window_changed(a, w))
                });
                if dirty {
                    history.update(cx, |part, cx| part.invalidate(cx));
                }
            });
        }))
        .child(
            // A short group sits above its message box, like a chat.
            col()
                .justify_end()
                .w_full()
                .min_w_0()
                .min_h_full()
                .child(history::show(&vc, window, cx))
                .child(tail),
        );
    let scroll_host = col()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .min_w_0()
        .with_dynamic_prepaint_order(|_, _| [1usize, 0].into_iter().collect())
        .child(scroll)
        .child(
            crate::workspace::workspace_scroll::older::ScrollHold::for_handle(
                active.scroll.handle().clone(),
                active.metrics.clone(),
            ),
        );
    Some(
        stage
            .child(scroll_host)
            .child(render_composer(ws, &vc, window, cx))
            .child(crate::link_preview_glue::group_probe(ws, active, cx))
            .when(can_drop, |el| {
                el.child(crate::chat_drop::files_sheet("room-drop-stage", theme))
            })
            .into_any_element(),
    )
}

#[cfg(test)]
#[path = "group_chat_activity_tests.rs"]
mod activity_tests;
#[cfg(test)]
#[path = "group_chat_crowd_tests.rs"]
mod crowd_tests;
#[cfg(test)]
#[path = "group_chat_links_tests.rs"]
mod links_tests;
#[cfg(test)]
#[path = "group_chat_parity_tests.rs"]
pub(super) mod parity_tests;
#[cfg(test)]
#[path = "group_chat_reply_tests.rs"]
mod reply_tests;
#[cfg(test)]
#[path = "resize_hold_room_tests.rs"]
mod resize_hold_room_tests;
#[cfg(test)]
#[path = "group_chat_room_perf_tests.rs"]
mod room_perf_tests;
#[cfg(test)]
#[path = "group_chat_room_return_tests.rs"]
mod room_return_tests;
#[cfg(test)]
#[path = "group_chat_rooms_parity_tests.rs"]
mod rooms_parity_tests;
