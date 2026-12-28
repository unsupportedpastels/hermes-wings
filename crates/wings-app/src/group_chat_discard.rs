//! Asks before a member's turn is thrown away: what it already did stays done.

use gpui::{
    Context, Div, InteractiveElement, ParentElement, Role, Stateful, StatefulInteractiveElement,
    Styled, div,
};
use serde_json::Value;
use wings_i18n::generated::strings as S;
use wings_protocol::groups_room::{
    CanonicalPendingAction, METHOD_GROUPS_DISCARD, METHOD_GROUPS_RETRY, resolve_member_name,
};
use wings_protocol::transport::split_group_refusal;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::controls::{ButtonSize, ButtonVariant};
use wings_ui::scale::px;

use super::super::super::room::{ActiveGroupRoom, act_room_approval};
use super::{ViewCtx, col, fill_tpl, gated_btn, row};
use crate::workspace::WingsWorkspace;

/// The card's `Discard` button: opens the question and sends nothing.
pub(super) fn ask_button(
    idx: usize,
    action: &CanonicalPendingAction,
    enabled: bool,
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let action = action.clone();
    gated_btn(
        ("group-act-discard", idx),
        S::COMPOSER_QUEUE_LOST_DISCARD,
        (ButtonVariant::Secondary, ButtonSize::Sm, enabled),
        vc.theme,
        move |ws, _, cx| {
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.discard = Some(action.clone());
                cx.notify();
            }
        },
        cx,
    )
    .debug_selector(move || format!("group-act-discard-{idx}"))
}

fn waits_for(vc: &ViewCtx<'_>, asked: &CanonicalPendingAction) -> bool {
    let driver = vc.active.state_meta.driver_status.as_ref();
    driver.is_some_and(|d| d.pending_actions.contains(asked))
}

/// The question itself, while the turn it is about still waits.
pub(in super::super) fn render_question(
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Option<Stateful<Div>> {
    let asked = vc.active.discard.as_ref().filter(|a| waits_for(vc, a))?;
    let (theme, action) = (vc.theme, asked.clone());
    let cancel = gated_btn(
        "group-discard-cancel",
        S::COMMON_CANCEL,
        (ButtonVariant::Ghost, ButtonSize::Sm, true),
        theme,
        |ws, _, cx| {
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.discard = None;
                cx.notify();
            }
        },
        cx,
    )
    .debug_selector(|| "group-discard-cancel".to_owned());
    let confirm = gated_btn(
        "group-discard-confirm",
        S::BOTS_CANONICAL_CONFIRM_DISCARD,
        (
            ButtonVariant::Danger,
            ButtonSize::Sm,
            vc.online && !vc.active.action_busy,
        ),
        theme,
        move |ws, _, cx| {
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.discard = None;
            }
            _ = act_room_approval(ws, action.clone(), None, cx);
            cx.notify();
        },
        cx,
    )
    .debug_selector(|| "group-discard-confirm".to_owned());
    Some(
        col()
            .id("group-discard-question")
            .debug_selector(|| "group-discard-question".to_owned())
            .role(Role::AlertDialog)
            .aria_label(S::BOTS_CANONICAL_DISCARD_UNKNOWN)
            .mx(px(12.0))
            .mt(px(6.0))
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .bg(theme.control_hover())
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
            .text_color(theme.text_primary())
            .child(div().min_w_0().child(S::BOTS_CANONICAL_DISCARD_WARNING))
            .child(
                row()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(6.0))
                    .child(cancel)
                    .child(confirm),
            ),
    )
}

/// Why the gateway refused to discard or retry `task`, in words the user can act on.
pub(in super::super::super) fn refused(
    room: &ActiveGroupRoom,
    method: &str,
    task: &Value,
    message: &str,
) -> String {
    let (text, code) = split_group_refusal(message);
    let words = match (method, code) {
        (METHOD_GROUPS_DISCARD, Some("session_busy")) => S::BOTS_CANONICAL_DISCARD_STOP_PENDING,
        (METHOD_GROUPS_DISCARD, Some("peer_too_old")) => {
            S::BOTS_CANONICAL_DISCARD_PEER_UPDATE_REQUIRED
        }
        (METHOD_GROUPS_DISCARD, Some("peer_unreachable")) => {
            S::BOTS_CANONICAL_DISCARD_PEER_UNREACHABLE
        }
        (METHOD_GROUPS_RETRY, Some("session_busy")) => S::BOTS_CANONICAL_RETRY_BUSY,
        _ => return text.to_owned(),
    };
    let driver = room.state_meta.driver_status.as_ref();
    let waits = driver.map_or(&[][..], |d| &d.pending_actions);
    let action = waits.iter().find(|a| *task == a.task_id.as_str());
    let id = action.map_or("", |a| a.member_id.as_str());
    let members = room.room.as_ref().map_or(&[][..], |r| &r.members);
    let member = members.iter().find(|m| m.member_id == id);
    fill_tpl(words, &[("name", member.map_or(id, resolve_member_name))])
}
