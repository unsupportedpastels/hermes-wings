//! Timeline event rows and pending action cards for an open canonical group chat room.

use gpui::{
    Context, Div, ElementId, InteractiveElement, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_protocol::groups::{CanonicalRoomMember, members::EVENT_ROOM_MEMBERS_CHANGED};
use wings_protocol::groups_room::{
    ApprovalChoice, CanonicalPendingAction, CanonicalRoomEvent, EVENT_AUTHORITY_LOST,
    EVENT_MEMBER_UNAVAILABLE, EVENT_ROOM_ASSIGNMENT, EVENT_ROOM_CONTINUED, EVENT_ROOM_DISBANDED,
    EVENT_ROOM_ROUTED, EVENT_ROOM_STOP_REQUESTED, EVENT_TURN_CANCELLED, EVENT_TURN_DEFERRED,
    EVENT_TURN_FAILED, canonical_approval_preview, is_bounded_activity, parse_room_event_text,
    resolve_event_author, resolve_member_name,
};
use wings_tokens::generated::{font_size, radius};
use wings_transcript::mention::{MentionMember, decorate_blocks};
use wings_transcript::view::{
    USER_BUBBLE_BODY_MIN_HEIGHT, USER_BUBBLE_MIN_MAX_WIDTH, USER_BUBBLE_PADDING_X,
    USER_BUBBLE_PADDING_Y,
};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, ButtonSize, ButtonVariant, badge};
use wings_ui::scale::{chat_px, px};
use wings_ui::theme::FONT_MONO;

use super::super::room::{act_room_approval, continue_room, refresh_active_room, stop_room};
use super::{
    ViewCtx, activity, attachments, col, fill_tpl, gated_btn, member_editor, primary_stage_btn,
    reply, row,
};
use crate::fixture_parse::{epoch_ms_of, format_msg_hover_time};
use crate::workspace::WingsWorkspace;

#[path = "group_chat_discard.rs"]
mod discard;
#[path = "group_chat_room_md.rs"]
mod md;

pub(in super::super) use discard::refused;
pub(super) use discard::render_question as render_discard_question;
#[cfg(test)]
pub(crate) use md::initials_for;
pub(super) use md::{AVATAR_GAP_PX, conversation_fill, make_action_callback};
pub(crate) use md::{AvatarSources, parse_message_blocks};
use md::{NOTICE_AVATAR_SIZE, ROOM_AVATAR_SIZE, render_markdown_body, render_member_avatar};

const MEMBER_NAME_LINE_PX: f32 = 19.6;
const NOTICE_LINE_PX: f32 = 16.0;
const USER_SPACER_BASIS: f32 = 0.4;
const USER_SPACER_SHRINK: f32 = 10_000.0;

/// Returns `true` strictly for runtime failure notices (`turn.failed`, `member.unavailable`).
///
/// Lifecycle notices such as `authority.lost` ("Group ownership changed") remain neutral,
/// matching Desktop's `canonical-group-history.tsx` and `group-room-ui.tsx`.
pub(crate) fn is_danger_notice(kind: &str) -> bool {
    matches!(kind, EVENT_TURN_FAILED | EVENT_MEMBER_UNAVAILABLE)
}

fn str_ids(event: &CanonicalRoomEvent) -> Vec<&str> {
    event
        .payload
        .get("member_ids")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default()
}

fn names_for_ids(ids: &[&str], members: &[CanonicalRoomMember]) -> String {
    ids.iter()
        .filter_map(|id| members.iter().find(|m| m.member_id == *id))
        .map(resolve_member_name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn find_member<'a>(
    event: &CanonicalRoomEvent,
    members: &'a [CanonicalRoomMember],
) -> Option<&'a CanonicalRoomMember> {
    let id = event.effective_member_id()?;
    members.iter().find(|m| m.member_id == id)
}

/// A member's face in the column the messages keep theirs in.
pub(super) fn avatar_of(member: &CanonicalRoomMember, key: &str, vc: &ViewCtx<'_>) -> Div {
    face_of(member, key, ROOM_AVATAR_SIZE, vc)
}

pub(super) fn face_of(member: &CanonicalRoomMember, key: &str, size: f32, vc: &ViewCtx<'_>) -> Div {
    let (id, name) = (member.member_id.as_str(), resolve_member_name(member));
    let key = format!("{key}-{id}");
    let sources = vc.avatars;
    let face = render_member_avatar(&key, Some(member), Some(id), name, size, sources, vc.theme);
    div().flex_none().w(px(size)).child(face)
}

/// Why a turn ended the way it did, in words.
fn event_reason(event: &CanonicalRoomEvent) -> Option<String> {
    let of = |key: &str| {
        event
            .payload
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
    };
    let keys = ["error", "reason", "reason_code"].map(of);
    if keys.iter().find(|r| !r.is_empty()) == Some(&"member_unavailable") {
        return Some(strings::BOTS_CANONICAL_TURN_NO_ANSWER.to_owned());
    }
    let mut texts = keys.into_iter().map(activity::reason_text);
    texts.find(|t| !t.is_empty()).map(str::to_owned)
}

fn render_notice_shell(avatar: Option<Div>, danger: bool, content: Div) -> Div {
    let selector = if danger {
        "group-room-notice-danger"
    } else {
        "group-room-notice-neutral"
    };
    row()
        .debug_selector(move || selector.to_owned())
        .w_full()
        .min_w_0()
        .gap(px(AVATAR_GAP_PX))
        .py(px(4.0))
        .child(
            div()
                .flex_none()
                .w(px(ROOM_AVATAR_SIZE))
                .flex()
                .justify_end()
                .when_some(avatar, ParentElement::child),
        )
        .child(content)
}

struct NoticeSpec<'a> {
    id_key: &'a str,
    member: Option<&'a CanonicalRoomMember>,
    member_id: Option<&'a str>,
    author: Option<String>,
    label: &'a str,
    detail: Option<String>,
    emphasized: bool,
    danger: bool,
}

fn render_notice_line(spec: NoticeSpec<'_>, vc: &ViewCtx<'_>) -> Div {
    let theme = vc.theme;
    let danger = spec.danger;
    let avatar = spec.member.map(|m| {
        let name = spec
            .author
            .as_deref()
            .unwrap_or_else(|| resolve_member_name(m));
        render_member_avatar(
            spec.id_key,
            Some(m),
            spec.member_id,
            name,
            NOTICE_AVATAR_SIZE,
            vc.avatars,
            theme,
        )
    });
    let label_ink = if danger {
        theme.text_danger()
    } else if spec.emphasized {
        theme.text_secondary()
    } else {
        theme.text_tertiary()
    };
    let label_text = if spec.detail.is_some() {
        format!("{}:", spec.label)
    } else {
        spec.label.to_owned()
    };
    let mut body = div()
        .flex()
        .flex_wrap()
        .items_center()
        .min_w_0()
        .flex_1()
        .gap_x(px(4.0))
        .gap_y(px(2.0))
        .text_size(chat_px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(chat_px(NOTICE_LINE_PX))
        .text_color(if danger {
            theme.text_secondary()
        } else {
            theme.text_tertiary()
        })
        .when_some(spec.author, |el, a| {
            el.child(
                div()
                    .flex_none()
                    .pr(px(2.0))
                    .font_weight(Theme::weight_medium())
                    .text_color(if danger {
                        theme.text_danger()
                    } else {
                        theme.text_secondary()
                    })
                    .child(SharedString::from(a)),
            )
        });
    let mut label_el = div()
        .min_w_0()
        .text_color(label_ink)
        .child(SharedString::from(label_text));
    if spec.emphasized || danger {
        label_el = label_el.font_weight(Theme::weight_medium());
    }
    body = body.child(label_el).when_some(spec.detail, |el, d| {
        el.child(
            div()
                .min_w_0()
                .text_color(if danger {
                    theme.text_secondary()
                } else {
                    theme.text_tertiary()
                })
                .child(SharedString::from(d)),
        )
    });
    let content = if danger {
        div()
            .flex_1()
            .min_w_0()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.danger_surface())
            .child(body)
    } else {
        body
    };
    render_notice_shell(avatar, danger, content)
}

fn format_event_ts(event: &CanonicalRoomEvent, ref_epoch_s: i64) -> String {
    event
        .ts
        .and_then(epoch_ms_of)
        .and_then(|ms| format_msg_hover_time(Some(ms), ref_epoch_s))
        .unwrap_or_default()
}

fn show_member_handle(author: &str, handle: &str) -> bool {
    let (a, h) = (author.trim(), handle.trim());
    !h.is_empty() && !a.eq_ignore_ascii_case(h) && !a.contains(&format!("@{h}"))
}

fn decorated_blocks(
    text: &str,
    members: &[CanonicalRoomMember],
) -> Vec<wings_transcript::markdown::Block> {
    let mut blocks = parse_message_blocks(text);
    let refs: Vec<MentionMember<'_>> = members
        .iter()
        .map(|m| {
            let is_local = !m
                .target
                .as_ref()
                .and_then(|t| t.get("kind"))
                .and_then(|v| v.as_str())
                .is_some_and(|k| k == "peer");
            MentionMember {
                handle: &m.handle,
                profile: &m.profile,
                display_name: m.display_name.as_deref().unwrap_or(""),
                is_local,
            }
        })
        .collect();
    decorate_blocks(&mut blocks, &refs);
    blocks
}

fn render_user_message(
    event: &CanonicalRoomEvent,
    author: String,
    ts_label: String,
    id_prefix: &str,
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let theme = vc.theme;
    let blocks = decorated_blocks(&parse_room_event_text(event), vc.members);
    let mut rendered = render_markdown_body(
        &blocks,
        id_prefix,
        vc.transcript,
        theme,
        Some(&vc.active.chip_bounds),
        cx,
    );
    rendered.style().size.width = None;
    let reply = reply::reply_button(event, &author, None, vc, cx);
    let hover_border = theme.border_strong();
    let meta = row()
        .max_w_full()
        .min_w_0()
        .justify_end()
        .gap(px(6.0))
        .mb(px(8.0))
        .children(reply)
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                .line_height(px(16.0))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_tertiary())
                .child(SharedString::from(author)),
        )
        .when(event.is_scheduled_post(), |el| {
            el.child(badge(
                strings::BOTS_CANONICAL_SCHEDULED_POST,
                BadgeTone::Neutral,
                BadgeStyle::Pill,
                theme,
            ))
        })
        .when(!ts_label.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .text_color(theme.text_tertiary())
                    .child(SharedString::from(ts_label)),
            )
        });
    let bubble = div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-bubble"
        ))))
        .debug_selector(|| "group-room-user-bubble".to_owned())
        .flex()
        .flex_col()
        .max_w_full()
        .min_w_0()
        .min_h(px(USER_BUBBLE_BODY_MIN_HEIGHT + 2.0 * USER_BUBBLE_PADDING_Y))
        .px(px(USER_BUBBLE_PADDING_X))
        .py(px(USER_BUBBLE_PADDING_Y))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.bubble_fill(conversation_fill(theme)))
        .border_1()
        // The Portal bubble outline grows as the user turns down the fill.
        .border_color(
            theme
                .border_control()
                .opacity(f32::from(theme.bubble_transparency()) / 100.0),
        )
        .hover(move |s| s.border_color(hover_border))
        .child(rendered)
        .children(attachments::render_event_attachments(event, vc, cx));
    let slot = col()
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .flex_basis(px(USER_BUBBLE_MIN_MAX_WIDTH))
        .min_w_0()
        .items_end()
        .child(meta)
        .child(bubble);
    div()
        .debug_selector(|| "group-room-message-user".to_owned())
        .group(reply::hover_group(event.seq))
        .flex()
        .w_full()
        .min_w_0()
        .child(
            div()
                .flex_basis(relative(USER_SPACER_BASIS))
                .flex_shrink(USER_SPACER_SHRINK)
                .min_w_0(),
        )
        .child(slot)
}

fn render_message(
    event: &CanonicalRoomEvent,
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let theme = vc.theme;
    let author = resolve_event_author(event, vc.members, strings::BOTS_CANONICAL_YOU)
        .unwrap_or_else(|| strings::BOTS_CANONICAL_YOU.to_owned());
    let ts_label = format_event_ts(event, vc.ref_epoch_s);
    let id_prefix = format!("group-msg-{}-{}", vc.active.room_id, event.seq);
    if event.is_user_message() {
        return render_user_message(event, author, ts_label, &id_prefix, vc, cx);
    }
    let member_id = event.effective_member_id();
    let member = find_member(event, vc.members);
    let handle = member
        .map(|m| m.handle.as_str())
        .filter(|h| show_member_handle(&author, h));
    let avatar = render_member_avatar(
        &id_prefix,
        member,
        member_id,
        &author,
        ROOM_AVATAR_SIZE,
        vc.avatars,
        theme,
    );
    let reply = reply::reply_button(event, &author, member, vc, cx);
    let meta = row()
        .min_h(px(20.0))
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(MEMBER_NAME_LINE_PX))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(SharedString::from(author)),
        )
        .when_some(handle, |el, h| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.text_tertiary())
                    .child(SharedString::from(format!("@{h}"))),
            )
        })
        .when(event.is_scheduled_post(), |el| {
            el.child(badge(
                strings::BOTS_CANONICAL_SCHEDULED_POST,
                BadgeTone::Neutral,
                BadgeStyle::Pill,
                theme,
            ))
        })
        .when(!ts_label.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .text_color(theme.text_tertiary())
                    .child(SharedString::from(ts_label)),
            )
        });
    let meta = meta.children(reply.map(|b| b.ml_auto()));
    let blocks = decorated_blocks(&parse_room_event_text(event), vc.members);
    let body = render_markdown_body(
        &blocks,
        &id_prefix,
        vc.transcript,
        theme,
        Some(&vc.active.chip_bounds),
        cx,
    );
    let att = attachments::render_event_attachments(event, vc, cx);
    let right = col().flex_1().min_w_0().child(meta).child(body.mt(px(4.0)));
    div()
        .debug_selector(|| "group-room-message-member".to_owned())
        .group(reply::hover_group(event.seq))
        .flex()
        .items_start()
        .w_full()
        .min_w_0()
        .gap(px(AVATAR_GAP_PX))
        .child(
            div()
                .flex_none()
                .w(px(ROOM_AVATAR_SIZE))
                .mt(px(2.0))
                .child(avatar),
        )
        .child(right.children(att))
}

pub(super) fn render_event(
    idx: usize,
    event: &CanonicalRoomEvent,
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Option<Div> {
    wings_ui::work::count(|w| w.rows_built += 1);
    if event.is_message() {
        let msg_id = event
            .event_id
            .clone()
            .unwrap_or_else(|| format!("seq-{}", event.seq));
        let role = if event.is_user_message() {
            wings_transcript::model::ReplyToAuthor::User
        } else {
            wings_transcript::model::ReplyToAuthor::Assistant
        };
        return Some(wings_transcript::with_message_scope(
            idx,
            &msg_id,
            role,
            false,
            true,
            || render_message(event, vc, cx),
        ));
    }
    let theme = vc.theme;
    let member_id = event.effective_member_id();
    let member = find_member(event, vc.members);
    let author = resolve_event_author(event, vc.members, strings::BOTS_CANONICAL_YOU);
    let detail = event_reason(event);
    let bflag = |k: &str| {
        event
            .payload
            .get(k)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    };
    let kind = event.kind.as_str();
    let danger = is_danger_notice(kind);
    let id_key = format!("group-ev-{}-{}", vc.active.room_id, event.seq);
    let notice = |label: &str| {
        render_notice_line(
            NoticeSpec {
                id_key: &id_key,
                member,
                member_id,
                author: author.clone(),
                label,
                detail: detail.clone(),
                emphasized: true,
                danger,
            },
            vc,
        )
    };
    let activity = |label: &str| {
        render_notice_line(
            NoticeSpec {
                id_key: &id_key,
                member: None,
                member_id: None,
                author: None,
                label,
                detail: None,
                emphasized: false,
                danger: false,
            },
            vc,
        )
    };
    match kind {
        EVENT_ROOM_ROUTED => {
            let names = names_for_ids(&str_ids(event), vc.members);
            let text = if bflag("fallback") {
                strings::BOTS_CANONICAL_ROUTED_FALLBACK.to_owned()
            } else if bflag("everyone") {
                strings::BOTS_CANONICAL_ROUTED_EVERYONE.to_owned()
            } else if !names.is_empty() {
                fill_tpl(strings::BOTS_CANONICAL_ROUTED_TO, &[("names", &names)])
            } else {
                return None;
            };
            Some(activity(&text))
        }
        EVENT_ROOM_ASSIGNMENT => {
            let lid = event
                .payload
                .get("lead_member_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let lead = vc
                .members
                .iter()
                .find(|m| m.member_id == lid)
                .map(resolve_member_name)
                .unwrap_or(lid);
            let names = names_for_ids(&str_ids(event), vc.members);
            let text = if bflag("fallback") {
                fill_tpl(
                    strings::BOTS_CANONICAL_ASSIGNMENT_FALLBACK,
                    &[("lead", lead)],
                )
            } else {
                fill_tpl(
                    strings::BOTS_CANONICAL_ASSIGNMENT,
                    &[("lead", lead), ("names", &names)],
                )
            };
            Some(activity(&text))
        }
        EVENT_ROOM_CONTINUED => Some(activity(strings::BOTS_CANONICAL_CONTINUED)),
        _ if is_bounded_activity(event) => {
            let paused = vc.pauses.get(&event.seq);
            let label = paused.map_or_else(
                || strings::BOTS_CANONICAL_WORK_LIMIT_REACHED.to_owned(),
                |p| {
                    fill_tpl(
                        strings::BOTS_CANONICAL_PAUSED_AFTER,
                        &[("count", &p.count.to_string())],
                    )
                },
            );
            let mut inner = row().flex_1().min_w_0().flex_wrap().gap(px(8.0)).child(
                div()
                    .text_size(chat_px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .line_height(chat_px(NOTICE_LINE_PX))
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.text_secondary())
                    .child(SharedString::from(label)),
            );
            if let Some(p) = paused.filter(|p| p.actionable && vc.online) {
                let did = p.discussion_event_id.clone();
                let seq = event.seq;
                let cont = gated_btn(
                    ("group-pause-continue", seq),
                    strings::BOTS_CANONICAL_CONTINUE_DISCUSSION,
                    (
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        !vc.active.action_busy && !vc.active.stopping,
                    ),
                    theme,
                    move |ws, _, cx| _ = continue_room(ws, did.clone(), cx),
                    cx,
                );
                let stop = gated_btn(
                    ("group-pause-stop", seq),
                    strings::BOTS_CANONICAL_STOP_SHORT,
                    (ButtonVariant::Ghost, ButtonSize::Sm, !vc.active.stopping),
                    theme,
                    |ws, _, cx| _ = stop_room(ws, cx),
                    cx,
                );
                inner = inner.child(row().gap(px(6.0)).child(cont).child(stop));
            }
            Some(render_notice_shell(None, false, inner))
        }
        EVENT_TURN_FAILED => Some(notice(strings::BOTS_CANONICAL_TURN_FAILED)),
        EVENT_MEMBER_UNAVAILABLE => Some(notice(strings::BOTS_CANONICAL_MEMBER_UNAVAILABLE)),
        EVENT_AUTHORITY_LOST => Some(notice(strings::BOTS_CANONICAL_AUTHORITY_LOST)),
        EVENT_TURN_CANCELLED => Some(notice(strings::BOTS_CANONICAL_TURN_CANCELLED)),
        EVENT_TURN_DEFERRED => Some(notice(strings::BOTS_CANONICAL_TURN_DEFERRED)),
        EVENT_ROOM_STOP_REQUESTED => Some(notice(strings::BOTS_CANONICAL_ROOM_STOPPED)),
        EVENT_ROOM_DISBANDED => Some(notice(strings::BOTS_CANONICAL_ROOM_DISBANDED)),
        EVENT_ROOM_MEMBERS_CHANGED => member_editor::render_members_changed_notice(event, theme),
        _ => None,
    }
}

pub(super) fn render_pending_card(
    idx: usize,
    action: &CanonicalPendingAction,
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let theme = vc.theme;
    let member = vc.members.iter().find(|m| m.member_id == action.member_id);
    let name = member.map_or(action.member_id.as_str(), resolve_member_name);
    let tpl = match action.kind.as_str() {
        "approval" => strings::BOTS_CANONICAL_PENDING_APPROVAL,
        "retry" => strings::BOTS_CANONICAL_PENDING_RETRY,
        "discard" => strings::BOTS_CANONICAL_PENDING_DISCARD,
        _ => "{name}",
    };
    let mut body = col().min_w_0().flex_1().gap(px(6.0)).child(
        div()
            .min_w_0()
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .font_weight(Theme::weight_regular())
            .text_color(theme.text_primary())
            .child(SharedString::from(fill_tpl(tpl, &[("name", name)]))),
    );
    let preview = canonical_approval_preview(action);
    if action.kind == "approval" {
        if !preview.description.is_empty() && preview.description != preview.actual_command {
            body = body.child(
                div()
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .text_color(theme.text_secondary())
                    .child(SharedString::from(preview.description.clone())),
            );
        }
        if !preview.actual_command.is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .bg(theme.card_inline())
                    .font_family(FONT_MONO)
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .text_color(theme.text_primary())
                    .child(SharedString::from(preview.actual_command.clone())),
            );
        }
        if !preview.reviewable {
            body = body.child(
                div()
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .text_color(theme.text_tertiary())
                    .child(SharedString::new_static(
                        strings::BOTS_CANONICAL_APPROVAL_DETAILS_MISSING,
                    )),
            );
        }
    }
    let enabled = vc.online && !vc.active.action_busy;
    let choices = action
        .approval
        .as_ref()
        .map(|a| a.choices.as_slice())
        .unwrap_or(&[]);
    let mut btns = row().flex_wrap().justify_end().gap(px(6.0));
    let push_sec = |r: Div, k: &'static str, lbl: &'static str, ch: Option<ApprovalChoice>| {
        let act = action.clone();
        r.child(
            gated_btn(
                (k, idx),
                lbl,
                (ButtonVariant::Secondary, ButtonSize::Sm, enabled),
                theme,
                move |ws, _, cx| {
                    _ = act_room_approval(ws, act.clone(), ch, cx);
                },
                cx,
            )
            .debug_selector(move || format!("{k}-{idx}")),
        )
    };
    match action.kind.as_str() {
        "approval" => {
            if choices.iter().any(|c| c == "deny") {
                btns = push_sec(
                    btns,
                    "group-act-deny",
                    strings::BOTS_CANONICAL_DENY,
                    Some(ApprovalChoice::Deny),
                );
            }
            if preview.reviewable && choices.iter().any(|c| c == "once") {
                let act = action.clone();
                btns = btns.child(primary_stage_btn(
                    ("group-act-once", idx),
                    strings::BOTS_CANONICAL_ALLOW_ONCE,
                    true,
                    enabled,
                    theme,
                    move |ws, _, cx| {
                        _ = act_room_approval(ws, act.clone(), Some(ApprovalChoice::Once), cx)
                    },
                    cx,
                ));
            }
            if !preview.reviewable {
                btns = btns.child(gated_btn(
                    ("group-act-refresh", idx),
                    strings::COMMON_REFRESH,
                    (ButtonVariant::Secondary, ButtonSize::Sm, enabled),
                    theme,
                    |ws, _, cx| refresh_active_room(ws, cx),
                    cx,
                ));
            }
        }
        "retry" => {
            btns = push_sec(btns, "group-act-retry", strings::COMMON_RETRY, None);
        }
        "discard" => {
            btns = btns.child(discard::ask_button(idx, action, enabled, vc, cx));
        }
        _ => {}
    }
    row()
        .debug_selector(move || format!("group-room-pending-{idx}"))
        .items_start()
        .w_full()
        .min_w_0()
        .gap(px(10.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.card())
        .border_1()
        .border_color(theme.border_hairline())
        .children(member.map(|m| {
            div()
                .mt(px(2.0))
                .flex_none()
                .child(face_of(m, "group-pending", 24.0, vc))
        }))
        .child(body.child(btns))
}
