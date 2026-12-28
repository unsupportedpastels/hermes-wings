//! Who works in an open group chat, on what, and where the discussion is
//! (Desktop plugins/hermes-bots/{canonical-group-activity,group-room-ui}.tsx).

use std::time::{Duration, SystemTime};
use wings_ui::scale::px;

use gpui::{
    Context, Div, Hsla, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Svg, TimedTransformation, Transformation, div,
    prelude::FluentBuilder, relative, svg,
};
use wings_i18n::generated::strings as S;
use wings_icons::generated::Icon;
use wings_overview::group::GroupTone;
use wings_protocol::groups::CanonicalRoomMember;
use wings_protocol::groups_room::{CanonicalDriverStatus, resolve_member_name};
use wings_protocol::groups_status::{
    BusyMember, MemberOutcome, MemberStatus, PeerStatus, RoomCycle, RoomLive, format_elapsed,
    peer_status,
};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};

use super::rows::avatar_of;
use super::{ViewCtx, fill_tpl, row};
use crate::workspace::WingsWorkspace;

/// Three dots in one mark, faded by the compositor: a waiting row costs no redraw.
const DOTS_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 26 6"><circle cx="3" cy="3" r="3"/><circle cx="13" cy="3" r="3"/><circle cx="23" cy="3" r="3"/></svg>"#;
const DOTS_FADE: Duration = Duration::from_millis(1_000);

pub(in super::super) fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// A failure in words. Codes never reach the screen: an unknown one adds nothing, a
/// sentence stays as it is.
pub(in super::super) fn reason_text(reason: &str) -> &str {
    let reason = reason.trim();
    match reason {
        "member_unavailable" => S::BOTS_CANONICAL_REASON_MEMBER_UNAVAILABLE,
        "runtime_offline" => S::BOTS_CANONICAL_REASON_RUNTIME_OFFLINE,
        "queued_expired" => S::BOTS_CANONICAL_REASON_QUEUED_EXPIRED,
        "delivery_timeout" => S::BOTS_CANONICAL_REASON_DELIVERY_TIMEOUT,
        "agent_blocked" => S::BOTS_CANONICAL_REASON_AGENT_BLOCKED,
        "cancelled" => S::BOTS_CANONICAL_REASON_CANCELLED,
        "provider_auth_or_access" => S::BOTS_CANONICAL_REASON_PROVIDER_AUTH,
        "provider_quota_limit" => S::BOTS_CANONICAL_REASON_PROVIDER_QUOTA,
        "provider_rate_limit" | "rate_limited" => S::BOTS_CANONICAL_REASON_PROVIDER_RATE,
        "provider_server_error" => S::BOTS_CANONICAL_REASON_PROVIDER_SERVER,
        "context_overflow" => S::BOTS_CANONICAL_REASON_CONTEXT_OVERFLOW,
        "missing_config" => S::BOTS_CANONICAL_REASON_MISSING_CONFIG,
        "model_unavailable" => S::BOTS_CANONICAL_REASON_MODEL_UNAVAILABLE,
        "target_scope_unresolved" => S::BOTS_CANONICAL_REASON_TARGET_SCOPE,
        "superseded_by_newer_user_event" => S::BOTS_CANONICAL_REASON_SUPERSEDED,
        "turn_deadline_exceeded" => S::BOTS_CANONICAL_REASON_DEADLINE,
        "prepare_failed" => S::BOTS_CANONICAL_REASON_PREPARE_FAILED,
        "slot_wait_timeout" => S::BOTS_CANONICAL_REASON_SLOT_WAIT,
        "target_busy" => S::BOTS_CANONICAL_REASON_TARGET_BUSY,
        "member gateway restarted" => S::BOTS_CANONICAL_REASON_GATEWAY_RESTARTED,
        "member turn cancelled" => "",
        _ if is_code(reason) => "",
        _ => reason,
    }
}

fn is_code(text: &str) -> bool {
    let more = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-');
    text.starts_with(|c: char| c.is_ascii_alphabetic()) && text.chars().all(more)
}

/// `terminal · 1m20s`, `working · 12s`, `no progress for 2m05s`.
pub(in super::super) fn busy_text(busy: &BusyMember, now: f64) -> String {
    let shown = busy.at(now);
    let mut parts = Vec::with_capacity(3);
    if let Some(quiet) = shown.stalled_s {
        let time = format_elapsed(quiet);
        parts.push(fill_tpl(
            S::BOTS_CANONICAL_STATUS_STALLED,
            &[("time", &time)],
        ));
    }
    match (&busy.tool, shown.stalled_s) {
        (Some(tool), _) => parts.push(tool.clone()),
        (None, None) => parts.push(S::BOTS_CANONICAL_STATUS_WORKING.to_owned()),
        (None, Some(_)) => {}
    }
    // A stalled member shows one timer: how long it has been quiet.
    if shown.stalled_s.is_none() {
        parts.extend(shown.elapsed_s.map(format_elapsed));
    }
    parts.join(" \u{00b7} ")
}

/// One way to say what a member does, wherever it is said.
pub(in super::super) fn status_text(status: &MemberStatus, now: f64) -> String {
    let word = match status {
        MemberStatus::Idle => S::BOTS_CANONICAL_STATUS_IDLE,
        MemberStatus::Queued => S::BOTS_CANONICAL_MEMBER_QUEUED,
        MemberStatus::Working(busy) => return busy_text(busy, now),
        MemberStatus::Ended(MemberOutcome::Replied) => S::BOTS_CANONICAL_STATUS_REPLIED,
        MemberStatus::Ended(MemberOutcome::Passed) => S::BOTS_CANONICAL_STATUS_PASSED,
        MemberStatus::Ended(MemberOutcome::Cancelled) => S::BOTS_CANONICAL_STATUS_CANCELLED,
        MemberStatus::Ended(MemberOutcome::Unavailable) => S::BOTS_CANONICAL_STATUS_UNAVAILABLE,
        MemberStatus::Ended(MemberOutcome::Failed { reason, detail }) => {
            let first = detail.as_deref().and_then(|d| d.lines().next());
            let texts = [reason.as_deref(), first].into_iter().flatten();
            let why = texts.map(reason_text).find(|t| !t.is_empty());
            let word = S::BOTS_CANONICAL_STATUS_FAILED;
            return why.map_or_else(|| word.to_owned(), |why| format!("{word} \u{00b7} {why}"));
        }
    };
    word.to_owned()
}

fn dots(color: Hsla) -> Svg {
    svg()
        .data(DOTS_SVG)
        .flex_none()
        .w(px(26.0))
        .h(px(6.0))
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::new(DOTS_FADE)
                .from(Transformation::default())
                .to(Transformation::alpha(0.35))
                .alternate()
                .with_max_fps(12.0),
        )
}

/// A row per working member at the end of the chat.
pub(super) fn typing_rows(vc: &ViewCtx<'_>) -> Vec<Stateful<Div>> {
    let now = now_s();
    let busy = |m: &'_ CanonicalRoomMember| vc.live.status(&m.member_id).busy().cloned();
    let working = vc.members.iter().filter_map(|m| Some((m, busy(m)?)));
    working.map(|(m, b)| typing_row(m, &b, now, vc)).collect()
}

fn typing_row(
    member: &CanonicalRoomMember,
    busy: &BusyMember,
    now: f64,
    vc: &ViewCtx<'_>,
) -> Stateful<Div> {
    let theme = vc.theme;
    let name = resolve_member_name(member);
    let said = busy.tool.as_deref().map_or_else(
        || fill_tpl(S::BOTS_CANONICAL_TYPING, &[("name", name)]),
        |tool| {
            fill_tpl(
                S::BOTS_CANONICAL_TYPING_TOOL,
                &[("name", name), ("tool", tool)],
            )
        },
    );
    let ink = if busy.at(now).stalled_s.is_some() {
        theme.badge_warn_ink()
    } else {
        theme.text_secondary()
    };
    let selector = format!("group-room-typing-{}", member.member_id);
    row()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .role(Role::Status)
        .aria_label(SharedString::from(said))
        .w_full()
        .min_w_0()
        .items_start()
        .gap(px(super::rows::AVATAR_GAP_PX))
        .mt(px(spacing::PORTAL_SPACE_COMPACT))
        .child(avatar_of(member, "group-typing", vc))
        .child(
            row()
                .min_w_0()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(radius::PORTAL_RADIUS_SURFACE))
                .border_1()
                .border_color(theme.border_hairline())
                .bg(super::rows::conversation_fill(theme))
                .child(dots(theme.text_brand()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                        .text_color(ink)
                        .child(SharedString::from(format!(
                            "{name} \u{00b7} {}",
                            busy_text(busy, now)
                        ))),
                ),
        )
}

/// `Ada asked Linus`, after the message that did.
pub(super) fn handoffs_after(seq: u64, vc: &ViewCtx<'_>) -> Vec<Div> {
    let name = |id: &str| {
        let member = vc.members.iter().find(|m| m.member_id == id);
        member.map_or(id, resolve_member_name).to_owned()
    };
    let after = vc.log.handoffs_after(seq).iter();
    after
        .map(|h| {
            let (from, to) = (name(&h.from), name(&h.to));
            let line = fill_tpl(S::BOTS_CANONICAL_HANDOFF, &[("from", &from), ("to", &to)]);
            row()
                .debug_selector(move || format!("group-room-handoff-{seq}"))
                .w_full()
                .min_w_0()
                .justify_center()
                .gap(px(6.0))
                .mt(px(spacing::PORTAL_SPACE_TIGHT))
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .text_color(vc.theme.text_tertiary())
                .child(icon(Icon::ArrowRight, 13.0, vc.theme.text_tertiary()))
                .child(div().min_w_0().child(SharedString::from(line)))
        })
        .collect()
}

/// `Round 2 of 5 · Working: Ada`, or how the discussion ended.
pub(super) fn cycle_text(live: &RoomLive, members: &[CanonicalRoomMember]) -> Option<String> {
    let names = |only: Option<&[String]>| {
        let busy = members.iter().filter(|m| {
            live.status(&m.member_id).busy().is_some()
                && only.is_none_or(|ids| ids.contains(&m.member_id))
        });
        busy.map(resolve_member_name).collect::<Vec<_>>().join(", ")
    };
    let said = match &live.cycle {
        Some(RoomCycle::Settled) => S::BOTS_CANONICAL_CYCLE_SETTLED,
        Some(RoomCycle::Bounded) => S::BOTS_CANONICAL_CYCLE_BOUNDED,
        Some(RoomCycle::MessageCap) => S::BOTS_CANONICAL_CYCLE_MESSAGE_CAP,
        Some(RoomCycle::Stopped) => S::BOTS_CANONICAL_CYCLE_STOPPED,
        Some(RoomCycle::StopRequested) => S::BOTS_CANONICAL_ROOM_STOPPED,
        Some(RoomCycle::Working {
            round,
            max_rounds,
            members,
        }) => {
            let n = round.to_string();
            let round = match max_rounds.map(|m| m.to_string()) {
                Some(max) => fill_tpl(S::BOTS_CANONICAL_ROUND_OF, &[("n", &n), ("max", &max)]),
                None => fill_tpl(S::BOTS_CANONICAL_ROUND, &[("n", &n)]),
            };
            let names = names(Some(members));
            if names.is_empty() {
                return Some(round);
            }
            let working = fill_tpl(S::BOTS_CANONICAL_CYCLE_WORKING, &[("names", &names)]);
            return Some(format!("{round} \u{00b7} {working}"));
        }
        None if !live.working => return None,
        None => {
            let names = names(None);
            return Some(if names.is_empty() {
                S::BOTS_CANONICAL_GROUP_WORKING.to_owned()
            } else {
                format!("{}: {names}", S::BOTS_CANONICAL_MEMBER_WORKING)
            });
        }
    };
    Some(said.to_owned())
}

/// The line above the message box.
pub(super) fn cycle_strip(vc: &ViewCtx<'_>) -> Option<Stateful<Div>> {
    let text = cycle_text(&vc.live, vc.members)?;
    let theme = vc.theme;
    let ink = theme.text_tertiary();
    let mark = match &vc.live.cycle {
        None | Some(RoomCycle::Working { .. }) => spinner(12.0, theme.text_brand()),
        Some(RoomCycle::Settled) => icon(Icon::Check, 12.0, ink),
        Some(_) => icon(Icon::Square, 12.0, ink),
    };
    Some(
        row()
            .id("group-room-cycle")
            .debug_selector(|| "group-room-cycle".to_owned())
            .role(Role::Status)
            .aria_label(SharedString::from(text.clone()))
            .min_w_0()
            .gap(px(6.0))
            .px(px(8.0))
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
            .text_color(ink)
            .child(mark)
            .child(div().min_w_0().truncate().child(SharedString::from(text))),
    )
}

/// `Ada working`, `Ada +2 working`, `Ada queued`: the one thing to know about the group.
pub(super) fn headline(
    live: &RoomLive,
    driver: Option<&CanonicalDriverStatus>,
    members: &[CanonicalRoomMember],
) -> Option<(String, GroupTone)> {
    let first = |want: &dyn Fn(&CanonicalRoomMember) -> bool| members.iter().find(|m| want(m));
    let of = |m: &CanonicalRoomMember, more: &str, word: &str, tone| {
        Some((format!("{}{more} {word}", resolve_member_name(m)), tone))
    };
    let working = |m: &CanonicalRoomMember| live.status(&m.member_id).busy().is_some();
    if let Some(m) = first(&working) {
        let more = match members.iter().filter(|m| working(m)).count() {
            1 => String::new(),
            n => format!(" +{}", n - 1),
        };
        return of(
            m,
            &more,
            S::BOTS_CANONICAL_STATUS_WORKING,
            GroupTone::Working,
        );
    }
    if live.working {
        return Some((S::BOTS_CANONICAL_ROW_WORKING.to_owned(), GroupTone::Working));
    }
    if let Some(m) = first(&|m| *live.status(&m.member_id) == MemberStatus::Queued) {
        return of(m, "", S::BOTS_CANONICAL_MEMBER_QUEUED, GroupTone::Working);
    }
    let peers = [
        (
            PeerStatus::Expired,
            S::BOTS_CANONICAL_PEER_REJOIN_BADGE,
            GroupTone::Attention,
        ),
        (
            PeerStatus::Missing,
            S::BOTS_CANONICAL_PEER_NOT_JOINED_BADGE,
            GroupTone::Attention,
        ),
        (
            PeerStatus::Away,
            S::BOTS_CANONICAL_PEER_OFFLINE_BADGE,
            GroupTone::Offline,
        ),
    ];
    for (want, word, tone) in peers {
        if let Some(m) = first(&|m| peer_status(m, driver) == Some(want)) {
            return of(m, "", word, tone);
        }
    }
    let gone = MemberStatus::Ended(MemberOutcome::Unavailable);
    let m = first(&|m| *live.status(&m.member_id) == gone)?;
    of(
        m,
        "",
        S::BOTS_CANONICAL_PEER_OFFLINE_BADGE,
        GroupTone::Offline,
    )
}

/// The same beside the group's name.
pub(super) fn status_pill(vc: &ViewCtx<'_>) -> Option<Div> {
    let theme = vc.theme;
    let driver = vc.active.state_meta.driver_status.as_ref();
    let (text, tone) = headline(&vc.live, driver, vc.members)?;
    let any_busy = vc
        .members
        .iter()
        .any(|m| vc.live.status(&m.member_id).busy().is_some());
    let queued = tone == GroupTone::Working && !vc.live.working && !any_busy;
    let (fill, ink) = match tone {
        GroupTone::Working if queued => (theme.control(), theme.text_secondary()),
        GroupTone::Working => (theme.brand_card(), theme.text_brand()),
        GroupTone::Attention => (theme.badge_warn_fill(), theme.badge_warn_ink()),
        _ => (theme.control(), theme.text_tertiary()),
    };
    Some(
        div()
            .debug_selector(|| "group-room-status-pill".to_owned())
            .flex_none()
            .max_w(px(176.0))
            .truncate()
            .px(px(7.0))
            .py(px(1.0))
            .rounded_full()
            .bg(fill)
            .text_size(px(11.0))
            .line_height(relative(1.35))
            .font_weight(Theme::weight_medium())
            .text_color(ink)
            .child(SharedString::from(text)),
    )
}

/// What the group waits on. A press shows the card that asks.
pub(super) fn attention_line(
    vc: &ViewCtx<'_>,
    cx: &Context<WingsWorkspace>,
) -> Option<Stateful<Div>> {
    let waits = vc.live.attention;
    if !waits.any() {
        return None;
    }
    let count = |tpl: &str, n: usize| fill_tpl(tpl, &[("count", &n.to_string())]);
    let mut parts = Vec::with_capacity(3);
    if waits.blocked {
        parts.push(S::BOTS_CANONICAL_STATUS_BLOCKED.to_owned());
    }
    if waits.approvals > 0 {
        parts.push(count(S::BOTS_CANONICAL_STATUS_APPROVALS, waits.approvals));
    }
    if waits.others > 0 {
        parts.push(count(S::BOTS_CANONICAL_STATUS_ATTENTION, waits.others));
    }
    let text = SharedString::from(parts.join(" \u{00b7} "));
    let theme = vc.theme;
    let weak = cx.entity().downgrade();
    let jumps = waits.approvals + waits.others > 0;
    Some(
        row()
            .id("group-room-attention")
            .debug_selector(|| "group-room-attention".to_owned())
            .aria_label(text.clone())
            .min_w_0()
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .font_weight(Theme::weight_regular())
            .text_color(theme.text_secondary())
            .child(div().min_w_0().truncate().child(text))
            .when(jumps, |el| {
                let hover = theme.text_primary();
                let ring = theme.focus_ring();
                el.role(Role::Button)
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(hover).underline())
                    .focus_visible(move |s| s.border_1().border_color(ring))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |ws, cx| {
                            if let Some(room) = ws.group_chats.active_room.as_ref() {
                                room.scroll.to_end();
                                cx.notify();
                            }
                        });
                    })
            }),
    )
}
