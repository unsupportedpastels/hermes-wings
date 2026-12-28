//! The rows of an open group chat for members of other computers who are not there.

use gpui::{
    Context, Deferred, Div, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, relative,
};
use wings_i18n::generated::strings as S;
use wings_protocol::groups_room::resolve_member_name;
use wings_tokens::generated::{font_size, line_height_px, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant};
use wings_ui::scale::px;

use super::super::peers::{self, AwayRow};
use super::super::room::is_room_online;
use super::{STAGE_MAX_W, ViewCtx, col, fill_tpl, gated_btn, primary_stage_btn, row};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_dialog::{banner, modal_card, modal_layers};

type WsCx<'a> = Context<'a, Ws>;

/// The rows under the header of the group, or `None` when everyone is there.
pub(super) fn render(ws: &Ws, vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Option<Div> {
    let away = peers::away(ws, vc.active);
    let rows = away.into_iter().enumerate();
    let rows: Vec<_> = rows.map(|(n, one)| away_row(n, one, vc, cx)).collect();
    (!rows.is_empty()).then(|| {
        div().flex_none().w_full().px(px(16.0)).py(px(8.0)).child(
            col()
                .w_full()
                .max_w(px(STAGE_MAX_W))
                .mx_auto()
                .gap(px(8.0))
                .children(rows),
        )
    })
}

fn away_row(n: usize, away: AwayRow, vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Stateful<Div> {
    let (theme, ready) = (vc.theme, vc.online && !away.busy);
    let key = (vc.active.room_id.clone(), away.member.member_id.clone());
    let id = away.member.member_id.clone();
    let retry = away.can_retry.then(|| {
        let member = away.member.clone();
        primary_stage_btn(
            ("group-peer-retry", n),
            S::COMMON_RETRY,
            false,
            ready,
            theme,
            move |ws, _, cx| peers::retry(ws, member.clone(), cx),
            cx,
        )
        .debug_selector(move || format!("group-peer-retry-{n}"))
    });
    let name = resolve_member_name(&away.member);
    let without = fill_tpl(S::BOTS_CANONICAL_PEER_START_WITHOUT, &[("name", name)]);
    let leave = away.can_leave.then(|| {
        primary_stage_btn(
            ("group-peer-without", n),
            without.clone(),
            false,
            ready,
            theme,
            move |ws, window, cx| {
                window.focus(&ws.group_chats.focus_handle, cx);
                let peers = &mut ws.group_chats.peers;
                (peers.leaving, peers.trouble) = (Some(key.clone()), None);
                cx.notify();
            },
            cx,
        )
        .debug_selector(move || format!("group-peer-without-{n}"))
    });
    let text = |said: String, ink| {
        div()
            .min_w_0()
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
            .text_color(ink)
            .child(SharedString::from(said))
    };
    col()
        .id(("group-peer-away", n))
        .debug_selector(move || format!("group-peer-away-{id}"))
        .role(Role::Status)
        .aria_label(SharedString::from(away.says.clone()))
        .min_w_0()
        .gap(px(4.0))
        .child(text(away.says, theme.text_primary()))
        .children(away.why.map(|why| text(why, theme.text_secondary())))
        .child(
            row()
                .flex_wrap()
                .gap(px(8.0))
                .children(retry)
                .children(leave),
        )
}

pub(in super::super) fn asking(ws: &Ws) -> bool {
    ws.group_chats.peers.leaving.is_some()
}

pub(in super::super) fn stop_asking(ws: &mut Ws, window: Option<&mut Window>, cx: &mut WsCx<'_>) {
    if ws.group_chats.peers.close_question() {
        ws.restore_root_focus(window, cx);
        cx.notify();
    }
}

/// Asks before a new group starts without a member.
pub(in super::super) fn question(ws: &Ws, theme: &Theme, cx: &WsCx<'_>) -> Option<Vec<Deferred>> {
    let peers = &ws.group_chats.peers;
    let (_, id) = peers.leaving.as_ref()?;
    let room = ws.group_chats.active_room.as_ref()?.room.as_ref()?;
    let member = room.members.iter().find(|m| m.member_id == *id)?;
    let name = resolve_member_name(member);
    let title = fill_tpl(S::BOTS_CANONICAL_PEER_START_WITHOUT, &[("name", name)]);
    let idle = !peers.is_replacing();
    let cancel = gated_btn(
        "group-peer-without-cancel",
        S::COMMON_CANCEL,
        (ButtonVariant::Secondary, ButtonSize::Lg, idle),
        theme,
        |ws, window, cx| stop_asking(ws, Some(window), cx),
        cx,
    )
    .min_h(px(spacing::PORTAL_DIALOG_ACTION_HEIGHT))
    .px(px(15.0))
    .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
    .line_height(relative(1.4))
    .debug_selector(|| "group-peer-without-cancel".to_owned());
    let start = gated_btn(
        "group-peer-without-start",
        S::BOTS_CANONICAL_START_GATEWAY_GROUP,
        (
            ButtonVariant::DangerSolid,
            ButtonSize::Lg,
            idle && is_room_online(ws),
        ),
        theme,
        |ws, _, cx| peers::start_without(ws, cx),
        cx,
    )
    .min_h(px(spacing::PORTAL_DIALOG_ACTION_HEIGHT))
    .px(px(16.0))
    .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
    .line_height(relative(1.4))
    .debug_selector(|| "group-peer-without-start".to_owned());
    let focus = &ws.group_chats.focus_handle;
    let card = modal_card("group-peer-without-question", 448.0, 12.0, focus, theme, cx)
        .role(Role::AlertDialog)
        .aria_label(SharedString::from(title.clone()))
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(SharedString::from(title)),
        )
        .child(
            div()
                .min_w_0()
                .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                .line_height(relative(1.4))
                .text_color(theme.text_secondary())
                .child(S::BOTS_CANONICAL_PEER_START_WITHOUT_CONFIRM),
        )
        .children(
            peers
                .trouble
                .clone()
                .map(|why| banner("group-peer-without-trouble", why, true, theme)),
        )
        .child(
            row()
                .pt(px(8.0))
                .justify_end()
                .gap(px(8.0))
                .child(cancel)
                .child(start),
        );
    let shut = |ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>| {
        stop_asking(ws, Some(window), cx);
    };
    Some(modal_layers(
        "group-peer-without-backdrop",
        0.0,
        card,
        theme,
        shut,
        cx,
    ))
}
