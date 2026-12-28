//! Group chat settings: its purpose, its shared notes, and who answers a message that
//! names nobody (Desktop plugins/hermes-bots/canonical-group-room-settings.tsx).

use gpui::{
    AppContext, Context, Deferred, Div, ElementId, Entity, Focusable, InteractiveElement,
    ParentElement, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription,
    Window, div, prelude::FluentBuilder,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as S;
use wings_icons::generated::Icon;
use wings_protocol::groups::CanonicalRoomMember;
use wings_protocol::groups_room::{CanonicalRoomContext, resolve_member_name};
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant};
use wings_ui::icon::icon;
use wings_ui::scale::px;

use super::super::room::{ActiveGroupRoom, is_room_online};
use super::{col, fill_tpl, gated_btn, row};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_dialog::{banner, input_box, modal_card, modal_layers};

type WsCx<'a> = Context<'a, Ws>;

const MAX_W: f32 = 448.0;
const MAX_PURPOSE_CHARS: usize = 500;
/// The gateway's own limit for the notes.
const MAX_NOTES_BYTES: usize = 4096;

/// The open settings of the open group.
pub(crate) struct RoomSettings {
    purpose: Entity<ComposerInput>,
    notes: Entity<ComposerInput>,
    /// Absent where the gateway does not say who answers.
    routing: Option<String>,
    lead: String,
    choosing: bool,
    saving: bool,
    pub(in super::super) error: Option<String>,
    _subs: [Subscription; 2],
}

fn open_room(ws: &mut Ws) -> Option<&mut ActiveGroupRoom> {
    ws.group_chats.active_room.as_mut()
}

pub(in super::super) fn is_open(ws: &Ws) -> bool {
    let room = ws.group_chats.active_room.as_ref();
    room.is_some_and(|r| r.settings.is_some())
}

/// Whether the settings can be opened: the gateway has told what they are.
pub(super) fn offered(room: &ActiveGroupRoom) -> bool {
    room.is_canonical && room.state_meta.context.is_some()
}

pub(super) fn open(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    let Some(now) = ws.group_chats.active_room.as_ref().filter(|r| offered(r)) else {
        return;
    };
    let now = now.state_meta.context.clone().unwrap_or_default();
    let field = |hint, text: String, one_line, cx: &mut WsCx<'_>| {
        cx.new(|cx| {
            let mut field = ComposerInput::new(hint, one_line, cx);
            if one_line {
                field = field.with_primary_selection();
            }
            field.set_text(text, cx);
            field
        })
    };
    let purpose = field(S::BOTS_CANONICAL_PURPOSE_PLACEHOLDER, now.purpose, true, cx);
    let notes = field(S::BOTS_CANONICAL_NOTES_PLACEHOLDER, now.notes, false, cx);
    let one = cx.subscribe(&purpose, |ws, input, event, cx| match event {
        ComposerInputEvent::Changed(text) => {
            if let Some((end, _)) = text.char_indices().nth(MAX_PURPOSE_CHARS) {
                let short = text[..end].to_owned();
                input.update(cx, |i, cx| {
                    i.set_text(short, cx);
                    i.set_cursor_offset(end, cx);
                });
            }
            cx.notify();
        }
        ComposerInputEvent::Submit(_) => save(ws, None, cx),
        ComposerInputEvent::Escape => close(ws, None, cx),
        _ => {}
    });
    let two = cx.subscribe(&notes, |ws, input, event, cx| match event {
        ComposerInputEvent::Changed(_) => cx.notify(),
        // Enter starts a line here; Save saves.
        ComposerInputEvent::Submit(_) => {
            input.update(cx, |i, cx| _ = i.insert_undoable("\n", None, cx))
        }
        ComposerInputEvent::Escape => close(ws, None, cx),
        _ => {}
    });
    window.focus(&purpose.read(cx).focus_handle(cx), cx);
    ws.workspace.composer.focused = false;
    ws.workspace.sidebar.search_focused = false;
    if let Some(room) = open_room(ws) {
        room.settings = Some(RoomSettings {
            purpose,
            notes,
            routing: now.routing,
            lead: now.lead_member_id.unwrap_or_default(),
            choosing: false,
            saving: false,
            error: None,
            _subs: [one, two],
        });
    }
    cx.notify();
}

pub(in super::super) fn close(ws: &mut Ws, window: Option<&mut Window>, cx: &mut WsCx<'_>) {
    let Some(room) = open_room(ws) else {
        return;
    };
    if room.settings.as_ref().is_some_and(|s| !s.saving) {
        room.settings = None;
        ws.restore_root_focus(window, cx);
        cx.notify();
    }
}

fn save(ws: &mut Ws, window: Option<&mut Window>, cx: &mut WsCx<'_>) {
    let focus = ws.group_chats.focus_handle.clone();
    let Some(room) = open_room(ws) else {
        return;
    };
    let id = room.room_id.clone();
    let Some(open) = room.settings.as_mut().filter(|s| !s.saving) else {
        return;
    };
    let notes = open.notes.read(cx).text().to_owned();
    if notes.len() > MAX_NOTES_BYTES {
        return;
    }
    let next = CanonicalRoomContext {
        purpose: open.purpose.read(cx).text().to_owned(),
        notes,
        routing: open.routing.clone(),
        lead_member_id: Some(open.lead.clone()),
    };
    open.error = None;
    open.saving = true;
    // Typing after Save would be lost when it closes.
    if let Some(window) = window {
        window.focus(&focus, cx);
    }
    if !ws.update_room_context(&id, next, cx) {
        let why = open_room(ws).and_then(|r| r.error.take());
        let why = why.unwrap_or_else(|| S::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned());
        finish(ws, Err(why), cx);
    }
    cx.notify();
}

/// The gateway's answer to a save. A refusal keeps the words, to change and send again.
pub(in super::super) fn finish(ws: &mut Ws, out: Result<(), String>, cx: &mut WsCx<'_>) {
    let Some(room) = open_room(ws) else {
        return;
    };
    if out.is_ok() {
        room.error = None;
    }
    let Some(open) = room.settings.as_mut().filter(|s| s.saving) else {
        return;
    };
    open.saving = false;
    match out {
        Ok(()) => {
            room.settings = None;
            ws.restore_root_focus(None, cx);
        }
        Err(why) => (open.error, room.error) = (Some(why), None),
    }
}

fn label(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_secondary())
        .child(text)
}

fn quiet(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .min_w_0()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_tertiary())
        .child(text.into())
}

/// `everyone`, `auto` where the gateway can, then each member as the lead.
fn choices(
    open: &RoomSettings,
    modes: &[String],
    members: &[CanonicalRoomMember],
) -> Vec<(String, String, String)> {
    let choice = |mode: &str, lead: &str, text: String| (mode.to_owned(), lead.to_owned(), text);
    let everyone = S::BOTS_CANONICAL_ROUTING_EVERYONE.to_owned();
    let mut all = vec![choice("everyone", "", everyone)];
    if modes.iter().any(|m| m == "auto") || open.routing.as_deref() == Some("auto") {
        let auto = S::BOTS_CANONICAL_ROUTING_AUTO.to_owned();
        all.push(choice("auto", "", auto));
    }
    all.extend(members.iter().map(|m| {
        let name = resolve_member_name(m);
        let text = fill_tpl(S::BOTS_CANONICAL_ROUTING_LEAD, &[("name", name)]);
        choice("lead", &m.member_id, text)
    }));
    all
}

fn picked(open: &RoomSettings) -> (&str, &str) {
    match open.routing.as_deref() {
        Some("lead") if !open.lead.is_empty() => ("lead", &open.lead),
        Some("auto") => ("auto", ""),
        _ => ("everyone", ""),
    }
}

fn change(ws: &mut Ws, cx: &mut WsCx<'_>, with: impl FnOnce(&mut RoomSettings)) {
    if let Some(open) = open_room(ws).and_then(|r| r.settings.as_mut())
        && !open.saving
    {
        with(open);
        cx.notify();
    }
}

fn choice_row(id: impl Into<ElementId>, text: String, theme: &Theme) -> Stateful<Div> {
    let (hover, ring) = (theme.control_hover(), theme.focus_ring());
    row()
        .id(id)
        .tab_index(0)
        .w_full()
        .min_w_0()
        .min_h(px(30.0))
        .gap(px(8.0))
        .px(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .focus_visible(move |s| s.border_color(ring))
        .aria_label(SharedString::from(text.clone()))
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .text_color(theme.text_primary())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(SharedString::from(text)),
        )
}

fn who_answers(
    open: &RoomSettings,
    modes: &[String],
    members: &[CanonicalRoomMember],
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Div {
    let (mode, lead) = picked(open);
    let all = choices(open, modes, members);
    let now = all
        .iter()
        .find(|(m, l, _)| (m.as_str(), l.as_str()) == (mode, lead));
    let now = now.map_or_else(|| lead.to_owned(), |(_, _, text)| text.clone());
    let hint = match mode {
        "lead" => S::BOTS_CANONICAL_ROUTING_LEAD_HINT,
        "auto" => S::BOTS_CANONICAL_ROUTING_AUTO_HINT,
        _ => S::BOTS_CANONICAL_ROUTING_EVERYONE_HINT,
    };
    let weak = cx.entity().downgrade();
    let said = SharedString::from(format!("{}: {now}", S::BOTS_CANONICAL_ROUTING_LABEL));
    let field = choice_row("group-settings-routing", now, theme)
        .debug_selector(|| "group-settings-routing".to_owned())
        .role(Role::Button)
        .aria_label(said)
        .aria_expanded(open.choosing)
        .bg(theme.field())
        .border_color(theme.border_field())
        .child(icon(Icon::ChevronDown, 13.0, theme.text_tertiary()))
        .on_click(move |_, _, cx| {
            _ = weak.update(cx, |ws, cx| change(ws, cx, |s| s.choosing = !s.choosing));
        });
    let list = open.choosing.then(|| {
        let rows = all.into_iter().enumerate().map(|(n, (mode, lead, text))| {
            let on = picked(open) == (mode.as_str(), lead.as_str());
            let weak = cx.entity().downgrade();
            choice_row(("group-settings-routing", n + 1), text, theme)
                .debug_selector(move || format!("group-settings-routing-{n}"))
                .role(Role::RadioButton)
                .aria_selected(on)
                .when(on, |el| {
                    el.child(icon(Icon::Check, 13.0, theme.text_brand()))
                })
                .on_click(move |_, _, cx| {
                    let (mode, lead) = (mode.clone(), lead.clone());
                    _ = weak.update(cx, |ws, cx| {
                        change(ws, cx, |s| {
                            (s.routing, s.lead, s.choosing) = (Some(mode), lead, false);
                        });
                    });
                })
        });
        div()
            .id("group-settings-routing-list")
            .max_h(px(200.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(theme.border_divider())
            .children(rows)
    });
    col()
        .min_w_0()
        .gap(px(4.0))
        .child(label(S::BOTS_CANONICAL_ROUTING_LABEL, theme))
        .child(field)
        .children(list)
        .child(quiet(hint, theme))
}

/// The dialog, while it is open.
pub(in super::super) fn render(ws: &Ws, theme: &Theme, cx: &WsCx<'_>) -> Option<Vec<Deferred>> {
    let room = ws.group_chats.active_room.as_ref()?;
    let open = room.settings.as_ref()?;
    let bytes = open.notes.read(cx).text().len();
    let over = bytes > MAX_NOTES_BYTES;
    let count = quiet(format!("{bytes} / {MAX_NOTES_BYTES}"), theme)
        .debug_selector(|| "group-settings-notes-bytes".to_owned())
        .when(over, |el| el.text_color(theme.text_danger()));
    let purpose = input_box("group-settings-purpose", &open.purpose, None, false, theme);
    let notes = input_box("group-settings-notes", &open.notes, None, over, theme)
        .items_start()
        .min_h(px(96.0))
        .max_h(px(220.0))
        .overflow_hidden();
    let driver = room.state_meta.driver_status.as_ref();
    let modes = driver.map_or(&[][..], |d| &d.routing_modes);
    let members = room.room.as_ref().map_or(&[][..], |r| &r.members);
    let target = match room.profile.as_str() {
        "" => format!("room:{}", room.room_id),
        profile => format!("room:{}@{profile}", room.room_id),
    };
    let target = format!("{} {target}", S::BOTS_CANONICAL_DELIVERY_TARGET);
    let cancel = gated_btn(
        "group-settings-cancel",
        S::COMMON_CANCEL,
        (ButtonVariant::Ghost, ButtonSize::Sm, !open.saving),
        theme,
        |ws, window, cx| close(ws, Some(window), cx),
        cx,
    )
    .debug_selector(|| "group-settings-cancel".to_owned());
    let ready = !open.saving && !over && !room.action_busy && is_room_online(ws);
    let submit = gated_btn(
        "group-settings-save",
        S::COMMON_SAVE,
        (ButtonVariant::Primary, ButtonSize::Sm, ready),
        theme,
        |ws, window, cx| save(ws, Some(window), cx),
        cx,
    )
    .debug_selector(|| "group-settings-save".to_owned());
    let focus = &ws.group_chats.focus_handle;
    let card = modal_card("group-settings-dialog", MAX_W, 12.0, focus, theme, cx)
        .role(Role::Dialog)
        .aria_label(S::BOTS_CANONICAL_ROOM_SETTINGS)
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(S::BOTS_CANONICAL_ROOM_SETTINGS),
        )
        .child(
            col()
                .gap(px(4.0))
                .child(label(S::BOTS_CANONICAL_PURPOSE_LABEL, theme))
                .child(purpose),
        )
        .child(
            col()
                .gap(px(4.0))
                .child(label(S::BOTS_CANONICAL_NOTES_LABEL, theme))
                .child(notes)
                .child(count),
        )
        .when(open.routing.is_some(), |el| {
            el.child(who_answers(open, modes, members, theme, cx))
        })
        .child(quiet(target, theme))
        .children(
            open.error
                .clone()
                .map(|why| banner("group-settings-error", why, true, theme)),
        )
        .child(row().justify_end().gap(px(8.0)).child(cancel).child(submit));
    let shut = |ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>| close(ws, Some(window), cx);
    Some(modal_layers(
        "group-settings-backdrop",
        96.0,
        card,
        theme,
        shut,
        cx,
    ))
}

#[cfg(test)]
#[path = "group_chat_settings_tests.rs"]
mod tests;
