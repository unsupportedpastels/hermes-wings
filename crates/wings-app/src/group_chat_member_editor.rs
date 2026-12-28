//! Owner-scoped group chat member editor state, fenced `groups.members.update`, and inline panel.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock, Weak};
use wings_ui::scale::px;

use gpui::{
    App, AppContext, BorrowAppContext, Context, Div, ElementId, Entity, FocusHandle, Focusable,
    Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString as Ss,
    Stateful, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::{self as i18n, strings as S};
use wings_icons::generated::Icon;
use wings_protocol::groups::members::{self as gm, LiveAgentInfo, MemberEditorCandidate as Cand};
use wings_protocol::groups::{self as g, CanonicalRoom, CanonicalRoomMember as Member};
use wings_protocol::groups_room::{CanonicalRoomEvent, resolve_member_name};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_sidebar::group_chat_section::format_member_count;
use wings_tokens::generated::{font_size as fs, radius as rad};
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::{Theme, icon::icon};

use super::super::room::{self as rm, ActiveGroupRoom};
use super::super::rpc::send_rpc;
use super::super::{is_test_isolated, refresh_rooms_unguarded};
use super::attachments::{RpcOut, await_rpc, offers_method, owner_key};
use super::{ViewCtx, col, fill_tpl, gated_btn, row};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_dialog::{
    SingleFlightSlot, format_i18n_1, format_no_bots_match,
};

type WsCx<'a> = Context<'a, Ws>;
const M_MEM: &str = gm::METHOD_GROUPS_MEMBERS_UPDATE;
const MIN_M: usize = g::GROUP_CHAT_MIN_MEMBERS;
const MAX_M: usize = g::GROUP_CHAT_MAX_MEMBERS;

#[derive(Clone)]
struct View {
    room_name: String,
    rev: u64,
    candidates: Vec<Cand>,
    selected_ids: Vec<String>,
    query: String,
    input: Option<Entity<ComposerInput>>,
    focus: FocusHandle,
    caps_loading: bool,
    caps_failed: bool,
    saving: bool,
    error: Option<String>,
}
impl View {
    fn selected(&self) -> Vec<Member> {
        let sel: HashSet<&str> = self.selected_ids.iter().map(String::as_str).collect();
        self.candidates
            .iter()
            .filter(|c| !c.conflict && sel.contains(c.member.member_id.as_str()))
            .map(|c| c.member.clone())
            .collect()
    }
    fn has_unavail(&self) -> bool {
        let sel: HashSet<&str> = self.selected_ids.iter().map(String::as_str).collect();
        self.candidates
            .iter()
            .any(|c| c.unavailable && sel.contains(c.member.member_id.as_str()))
    }
}

struct EditorState {
    owner: Weak<RwLock<Option<HttpProxyClient>>>,
    rg: u64,
    room_id: String,
    profile: String,
    orig: Vec<Member>,
    picked: HashMap<String, Cand>,
    _sub: Option<Subscription>,
    seatable: Option<Vec<String>>,
    flight: SingleFlightSlot,
    intent: Option<(String, String)>,
    v: View,
}
impl EditorState {
    fn can_save(&self, busy: bool) -> bool {
        let next = self.v.selected();
        let ok = (MIN_M..=MAX_M).contains(&next.len());
        !busy
            && !self.v.saving
            && !self.v.has_unavail()
            && ok
            && !gm::roster_equals(&next, &self.orig)
    }
}

#[derive(Default)]
struct EditorStore(RefCell<HashMap<usize, EditorState>>);
impl gpui::Global for EditorStore {}

fn is_busy(a: &ActiveGroupRoom) -> bool {
    let pend = a
        .state_meta
        .driver_status
        .as_ref()
        .is_some_and(|d| !d.pending_actions.is_empty());
    a.is_working() || a.sending || a.stopping || a.action_busy || pend
}
fn with_ed<R>(ws: &Ws, rg: u64, cx: &mut App, def: R, f: impl FnOnce(&mut EditorState) -> R) -> R {
    let k = owner_key(ws);
    cx.update_default_global::<EditorStore, _>(|s, _| {
        s.0.borrow_mut()
            .get_mut(&k)
            .filter(|e| e.rg == rg)
            .map_or(def, f)
    })
}
fn cands(
    ws: &Ws,
    room: &CanonicalRoom,
    seat: Option<&[String]>,
    picked: &HashMap<String, Cand>,
    sel: &[String],
) -> Vec<Cand> {
    let agents = ws.workspace.sidebar.visible_agents();
    let infos: Vec<_> = agents
        .iter()
        .map(|a| LiveAgentInfo {
            profile: &a.profile,
            display_name: &a.display_name,
        })
        .collect();
    gm::build_member_candidates(room, &infos, seat, picked, sel)
}
pub(super) fn can_manage_members(ws: &Ws, a: &ActiveGroupRoom) -> bool {
    a.is_canonical
        && a.room.as_ref().is_some_and(|r| r.revision.is_some())
        && offers_method(ws, M_MEM)
}
pub(super) fn toggle_editor(ws: &mut Ws, win: Option<&mut Window>, cx: &mut WsCx<'_>) {
    let Some(a) = ws.group_chats.active_room.as_ref() else {
        return;
    };
    let rg = a.room_gen;
    let g = cx.try_global::<EditorStore>();
    let open = g.is_some_and(|s| s.0.borrow().get(&owner_key(ws)).is_some_and(|e| e.rg == rg));
    if open {
        close_editor(ws, win, cx)
    } else {
        open_editor(ws, win, cx)
    }
}
pub(super) fn open_editor(ws: &mut Ws, win: Option<&mut Window>, cx: &mut WsCx<'_>) {
    let a = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|a| can_manage_members(ws, a) && !a.action_busy && !a.stopping);
    let Some(a) = a else { return };
    let Some(room) = a.room.clone() else { return };
    let Some(rev) = room.revision else { return };
    let (rg, room_id, profile) = (a.room_gen, a.room_id.clone(), a.profile.clone());
    let caps = ws.group_chats.last_capabilities.as_ref();
    let seatable = caps.and_then(|c| c.seatable_profiles.clone());
    let selected_ids: Vec<_> = room.members.iter().map(|m| m.member_id.clone()).collect();
    let picked = HashMap::new();
    let candidates = cands(ws, &room, seatable.as_deref(), &picked, &selected_ids);
    let input = cx.new(|cx| ComposerInput::new(S::BOTS_GROUP_SEARCH_TO_ADD_PLACEHOLDER, true, cx));
    let sub = cx.subscribe(&input, move |ws, _, ev, cx| match ev {
        ComposerInputEvent::Changed(t) => {
            if with_ed(ws, rg, cx, false, |st| {
                let c = st.v.query != *t;
                st.v.query = t.clone();
                c
            }) {
                cx.notify();
            }
        }
        ComposerInputEvent::Escape => close_editor(ws, None, cx),
        _ => {}
    });
    let (fetch, focus, owner) = (
        rm::can_dispatch_live(ws),
        cx.focus_handle(),
        Arc::downgrade(&ws.live.http_client),
    );
    let v = View {
        room_name: room.name,
        rev,
        candidates,
        selected_ids,
        query: String::new(),
        input: Some(input.clone()),
        focus,
        caps_loading: seatable.is_none() && fetch,
        caps_failed: false,
        saving: false,
        error: None,
    };
    let st = EditorState {
        owner,
        rg,
        room_id,
        profile: profile.clone(),
        orig: room.members,
        picked,
        _sub: Some(sub),
        seatable,
        flight: Default::default(),
        intent: None,
        v,
    };
    let k = owner_key(ws);
    cx.update_default_global::<EditorStore, _>(|s, _| {
        let mut m = s.0.borrow_mut();
        m.retain(|_, e| e.owner.strong_count() > 0);
        m.insert(k, st);
    });
    ws.workspace.composer.focused = false;
    ws.workspace.sidebar.search_focused = false;
    if let Some(w) = win {
        w.focus(&input.read(cx).focus_handle(cx), cx);
    }
    if fetch {
        refresh_seatable(ws, rg, &profile, cx);
    }
    cx.notify();
}
fn close_editor(ws: &mut Ws, win: Option<&mut Window>, cx: &mut WsCx<'_>) {
    let k = owner_key(ws);
    let closed = cx.update_default_global::<EditorStore, _>(|s, _| {
        let mut m = s.0.borrow_mut();
        !m.get(&k).is_some_and(|e| e.v.saving) && m.remove(&k).is_some()
    });
    if closed {
        ws.restore_root_focus(win, cx);
        cx.notify();
    }
}
fn toggle_member(ws: &Ws, mid: &str, cx: &mut WsCx<'_>) {
    let Some(a) = ws.group_chats.active_room.as_ref().filter(|a| !is_busy(a)) else {
        return;
    };
    let changed = with_ed(ws, a.room_gen, cx, false, |st| {
        if st.v.saving {
            return false;
        }
        let hit =
            st.v.candidates
                .iter()
                .find(|c| c.member.member_id == mid)
                .cloned();
        let Some(c) = hit.filter(|c| !c.remote && !c.conflict) else {
            return false;
        };
        if let Some(pos) = st.v.selected_ids.iter().position(|id| id == mid) {
            st.v.selected_ids.remove(pos);
        } else if st.v.selected().len() < MAX_M && !c.unavailable {
            st.picked.insert(mid.into(), c);
            st.v.selected_ids.push(mid.into());
        } else {
            return false;
        }
        st.v.error = None;
        true
    });
    if changed {
        cx.notify();
    }
}
fn refresh_seatable(ws: &mut Ws, rg: u64, prof: &str, cx: &mut WsCx<'_>) {
    let Ok(params) = g::build_capabilities_params(prof) else {
        return;
    };
    let Some(rx) = send_rpc(ws, prof, g::METHOD_GROUPS_CAPABILITIES, params, false, cx) else {
        return;
    };
    await_rpc(rx, rm::room_fence(ws, rg, 0, cx), cx, move |ws, out, cx| {
        let parsed = out
            .and_then(Result::ok)
            .and_then(|v| g::parse_capabilities_result(&v).ok());
        if let Some(caps) = parsed.clone() {
            ws.group_chats.last_capabilities = Some(caps);
        }
        let seat = parsed.and_then(|c| c.seatable_profiles);
        let room = ws
            .group_chats
            .active_room
            .as_ref()
            .and_then(|r| r.room.clone());
        with_ed(ws, rg, cx, (), |st| {
            st.v.caps_loading = false;
            if let Some(list) = seat {
                (st.seatable, st.v.caps_failed) = (Some(list), false);
            } else {
                st.v.caps_failed = st.seatable.is_none();
            }
            if let Some(r) = room.as_ref() {
                st.v.candidates = cands(
                    ws,
                    r,
                    st.seatable.as_deref(),
                    &st.picked,
                    &st.v.selected_ids,
                );
            }
        });
        cx.notify();
    });
}
fn submit_unguarded(ws: &mut Ws, cx: &mut WsCx<'_>) -> bool {
    let a = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|a| can_manage_members(ws, a) && !is_busy(a));
    let Some(a) = a else { return false };
    let rg = a.room_gen;
    let prep = with_ed(ws, rg, cx, None, |st| {
        if !st.can_save(false) {
            return None;
        }
        let members = st.v.selected();
        let ik = gm::member_update_intent_key(&st.room_id, st.v.rev, &members);
        let prev = st
            .intent
            .as_ref()
            .filter(|(k, _)| k == &ik)
            .map(|(_, i)| i.clone());
        let (eid, tok) = (
            prev.unwrap_or_else(g::new_group_uuid),
            st.flight.try_begin()?,
        );
        st.intent = Some((ik, eid.clone()));
        (st.v.saving, st.v.error) = (true, None);
        Some((
            st.profile.clone(),
            st.room_id.clone(),
            st.v.rev,
            eid,
            members,
            tok,
        ))
    });
    let Some((prof, rid, rev, eid, members, tok)) = prep else {
        return false;
    };
    let req = gm::GroupMembersUpdateRequest::new(&rid, &eid, rev, &members).ok();
    let Some(params) = req.and_then(|r| gm::build_members_update_params(Some(&prof), &r).ok())
    else {
        return fail_save(ws, rg, tok, S::BOTS_GROUP_MEMBER_EDIT_FAILED, cx);
    };
    let Some(rx) = send_rpc(ws, &prof, M_MEM, params, false, cx) else {
        return fail_save(ws, rg, tok, S::BOTS_CANONICAL_DRIVER_UNAVAILABLE, cx);
    };
    let fence = rm::room_fence(ws, rg, tok, cx);
    await_rpc(rx, fence, cx, move |ws, out, cx| {
        finish_save(ws, fence, &rid, out, cx)
    });
    cx.notify();
    true
}
fn fail_save(ws: &Ws, rg: u64, tok: u64, msg: &'static str, cx: &mut WsCx<'_>) -> bool {
    with_ed(ws, rg, cx, (), |st| {
        if st.flight.finish(tok) {
            (st.v.saving, st.v.error) = (false, Some(msg.into()));
        }
    });
    cx.notify();
    false
}
fn finish_save(ws: &mut Ws, fence: rm::RoomFence, expected: &str, out: RpcOut, cx: &mut WsCx<'_>) {
    let (rg, tok) = (fence.room_gen, fence.token);
    let res = match out {
        Some(Ok(v)) => match gm::parse_members_update_result(&v) {
            Ok(r) if r.room_id == expected => Ok(r),
            _ => Err(S::BOTS_GROUP_MEMBER_EDIT_FAILED),
        },
        Some(Err(m)) => Err(match gm::classify_member_update_error(&m) {
            gm::MemberUpdateErrorKind::RuntimeCoordinationRequired => {
                S::BOTS_CANONICAL_DRIVER_UNAVAILABLE
            }
            gm::MemberUpdateErrorKind::RoomMembershipBusy => S::BOTS_GROUP_MEMBER_EDIT_BUSY,
            _ => S::BOTS_GROUP_MEMBER_EDIT_FAILED,
        }),
        None => Err(S::BOTS_GROUP_MEMBER_EDIT_FAILED),
    };
    let room = match res {
        Ok(r) => r,
        Err(msg) => {
            _ = fail_save(ws, rg, tok, msg, cx);
            return;
        }
    };
    let (count, rid) = (room.members.len(), room.room_id.clone());
    if let Some(a) = ws.group_chats.active_room.as_mut() {
        (a.room, a.error) = (Some(room.clone()), None);
    }
    ws.group_chats.cached_rooms.insert(rid.clone(), room);
    let rooms = &mut ws.group_chats.sidebar.rooms;
    if let Some(r) = rooms.iter_mut().find(|r| r.room_id == rid) {
        r.member_count = count;
    }
    let k = owner_key(ws);
    cx.update_default_global::<EditorStore, _>(|s, _| _ = s.0.borrow_mut().remove(&k));
    rm::read_after_change(ws, cx);
    if !is_test_isolated() {
        _ = refresh_rooms_unguarded(ws, cx);
    }
    cx.notify();
}
fn meta(text: impl Into<Ss>, color: Hsla) -> Div {
    let d = div().text_size(px(fs::PORTAL_TYPE_META_SIZE));
    d.text_color(color).child(text.into())
}
fn sm_btn(
    spec: (&'static str, &'static str, bool, bool),
    t: &Theme,
    cx: &WsCx<'_>,
    f: fn(&mut Ws, &mut Window, &mut WsCx<'_>),
) -> Stateful<Div> {
    let var = if spec.2 {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    };
    gated_btn(spec.0, spec.1, (var, ButtonSize::Sm, spec.3), t, f, cx)
}
fn box_1(bg: Hsla, bd: Hsla, r: f32) -> Div {
    div().bg(bg).border_1().border_color(bd).rounded(px(r))
}
fn cand_row(idx: usize, c: &Cand, chk: bool, dis: bool, t: &Theme, cx: &WsCx<'_>) -> Stateful<Div> {
    let (bg, bd) = if chk {
        (t.primary(), t.primary())
    } else {
        (t.field(), t.border_field())
    };
    let cb = box_1(bg, bd, rad::PORTAL_RADIUS_CONTROL).flex_none();
    let cb = cb.size(px(16.0)).flex().items_center().justify_center();
    let cb = cb.when(chk, |e| {
        e.child(icon(Icon::Check, 11.0, t.text_on_primary()))
    });
    let note = if c.remote {
        Some(S::BOTS_GROUP_REMOTE_MEMBER_LOCKED)
    } else if c.conflict {
        Some(S::BOTS_GROUP_MEMBER_NAME_CONFLICT)
    } else {
        c.unavailable.then_some(S::BOTS_GROUP_MEMBER_UNAVAILABLE)
    };
    let nm = div().truncate().text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE));
    let nm = nm.text_color(t.text_primary());
    let hd = meta(format!("@{}", c.member.handle), t.text_tertiary()).truncate();
    let lbl = Ss::from(c.label.clone());
    let mut info = col().flex_1().min_w_0().child(nm.child(lbl)).child(hd);
    if let Some(m) = note {
        info = info.child(meta(m, t.text_secondary()));
    }
    let key = Ss::from(format!("group-member-pick:{}", c.member.member_id));
    let id = ElementId::named_usize(key, idx);
    let r = div().id(id).w_full().min_w_0().flex().items_center();
    let r = r.gap(px(8.0)).px(px(8.0)).py(px(5.0));
    let r = r.rounded(px(rad::PORTAL_RADIUS_CONTROL));
    let r = r.child(cb).child(info);
    if dis {
        return r.opacity(t.opacity_disabled()).cursor_default();
    }
    let (hover, weak, mid) = (
        t.row_hover(),
        cx.entity().downgrade(),
        c.member.member_id.clone(),
    );
    let r = r.cursor_pointer().hover(move |s| s.bg(hover));
    r.on_click(move |_, _, cx| _ = weak.update(cx, |w, cx| toggle_member(w, &mid, cx)))
}
pub(super) fn render_panel(ws: &Ws, vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Option<Div> {
    let rg = vc.can_manage_members.then_some(vc.active.room_gen)?;
    let (busy, t) = (is_busy(vc.active), vc.theme);
    let g = cx.try_global::<EditorStore>()?;
    let (v, can_save) =
        g.0.borrow()
            .get(&owner_key(ws))
            .filter(|e| e.rg == rg)
            .map(|e| (e.v.clone(), e.can_save(busy)))?;
    let (needle, count) = (v.query.trim().to_lowercase(), v.selected().len());
    let sel: HashSet<&str> = v.selected_ids.iter().map(String::as_str).collect();
    let mut list = col().w_full().min_w_0().gap(px(2.0));
    let mut shown = 0usize;
    for c in &v.candidates {
        let hit = needle.is_empty()
            || c.label.to_lowercase().contains(&needle)
            || format!("@{}", c.member.handle.to_lowercase()).contains(&needle);
        if !hit {
            continue;
        }
        let chk = !c.conflict && sel.contains(c.member.member_id.as_str());
        let dis = busy
            || v.saving
            || c.remote
            || c.conflict
            || (!chk && (count >= MAX_M || c.unavailable));
        list = list.child(cand_row(shown, c, chk, dis, t, cx));
        shown += 1;
    }
    if shown == 0 && !v.caps_loading {
        let d = div()
            .py(px(10.0))
            .text_center()
            .text_color(t.text_tertiary());
        list = list.child(
            d.text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
                .child(Ss::from(format_no_bots_match(&needle))),
        );
    }
    let (w_cl, uisz) = (cx.entity().downgrade(), fs::PORTAL_TYPE_UI_SIZE);
    let mut title = div().text_size(px(uisz)).text_color(t.text_primary());
    title = title.font_weight(Theme::weight_semibold());
    let mut cl = icon_button("group-member-editor-close", Icon::Close, 13.0, 24.0, t);
    cl = cl.when(v.saving, |e| e.opacity(0.45).cursor_default());
    cl = cl.when(!v.saving, |e| {
        e.on_click(move |_, w, cx| _ = w_cl.update(cx, |ws, cx| close_editor(ws, Some(w), cx)))
    });
    let header = row().w_full().justify_between().gap(px(8.0));
    let header = header
        .child(title.child(S::BOTS_GROUP_MANAGE_MEMBERS))
        .child(cl);
    let desc = i18n::function_signature("bots.group.manageMembersDesc")
        .and_then(|s| s.split_once("=>"))
        .map_or_else(
            || S::BOTS_GROUP_MANAGE_MEMBERS.into(),
            |(_, b)| {
                fill_tpl(
                    b.strip_prefix(' ').unwrap_or(b),
                    &[("max", &MAX_M.to_string()), ("group", &v.room_name)],
                )
            },
        );
    let sc = div()
        .id(("group-member-editor-list", v.rev))
        .w_full()
        .min_w_0();
    let sc = sc
        .max_h(px(220.0))
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .child(list);
    let w_esc = cx.entity().downgrade();
    let mut card = box_1(
        t.floating(),
        t.border_floating(),
        rad::PORTAL_RADIUS_FLOATING,
    );
    card = card
        .debug_selector(|| "group-member-editor-panel".into())
        .track_focus(&v.focus);
    card = card.on_key_down(move |ev, w, cx| {
        let m = ev.keystroke.modifiers;
        if ev.keystroke.key == "escape" && !m.platform && !m.control && !m.alt && !m.shift {
            _ = w_esc.update(cx, |ws, cx| close_editor(ws, Some(w), cx));
            cx.stop_propagation();
        }
    });
    card = card.w_full().max_w(px(520.0)).mx_auto().p(px(12.0));
    card = card
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(header)
        .child(meta(desc, t.text_secondary()));
    if busy {
        card = card.child(meta(S::BOTS_GROUP_MEMBER_EDIT_BUSY, t.badge_neutral_ink()));
    }
    if let Some(inp) = v.input.clone() {
        let tgt = inp.clone();
        let mut d = box_1(t.field(), t.border_field(), rad::PORTAL_RADIUS_CONTROL);
        d = d.flex().items_center().w_full().min_w_0();
        d = d.min_h(px(32.0)).px(px(8.0)).py(px(4.0)).gap(px(6.0));
        d = d
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                w.focus(&tgt.read(cx).focus_handle(cx), cx);
                cx.stop_propagation();
            });
        let ic = icon(Icon::Search, 13.0, t.text_tertiary());
        let inp_w = div().w_full().min_w_0().child(inp.into_any_element());
        card = card.child(d.child(ic).child(inp_w));
    }
    card = card.child(sc);
    if v.caps_loading {
        card = card.child(meta(S::COMMON_LOADING, t.text_tertiary()));
    }
    if v.caps_failed {
        let (prof, weak) = (vc.active.profile.clone(), cx.entity().downgrade());
        let (bv, bs) = (ButtonVariant::Secondary, ButtonSize::Sm);
        let rb = button("group-member-editor-retry", S::COMMON_RETRY, bv, bs, t);
        let rb = rb.on_click(move |_, _, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if rm::can_dispatch_live(ws) {
                    refresh_seatable(ws, rg, &prof, cx);
                }
            });
        });
        let msg = meta(S::BOTS_CANONICAL_DRIVER_UNAVAILABLE, t.text_secondary());
        card = card.child(row().gap(px(8.0)).child(msg.flex_1()).child(rb));
    }
    if let Some(err) = v.error.clone() {
        let e = meta(err, t.text_danger());
        card = card.child(e.debug_selector(|| "group-member-editor-error".into()));
    }
    let cnt = if v.has_unavail() {
        S::BOTS_GROUP_MEMBER_UNAVAILABLE.into()
    } else if !(MIN_M..=MAX_M).contains(&count) {
        let max_s = MAX_M.to_string();
        let fb = S::BOTS_CANONICAL_CREATE_GROUP_SIZE;
        format_i18n_1("bots.group.memberSizeError", "max", &max_s, fb)
    } else {
        format_member_count(count)
    };
    let slbl = if v.saving {
        S::COMMON_SAVING
    } else {
        S::BOTS_GROUP_SAVE_MEMBERS
    };
    let can_s = (
        "group-member-editor-cancel",
        S::COMMON_CANCEL,
        false,
        !v.saving,
    );
    let b_can = sm_btn(can_s, t, cx, |ws, w, cx| close_editor(ws, Some(w), cx));
    let on_save = |ws: &mut Ws, _: &mut Window, cx: &mut WsCx<'_>| {
        _ = rm::can_dispatch_live(ws) && submit_unguarded(ws, cx);
    };
    let sav_s = (
        "group-member-editor-save",
        slbl,
        true,
        can_save && vc.online,
    );
    let b_sav = sm_btn(sav_s, t, cx, on_save);
    let btns = row().gap(px(6.0)).child(b_can).child(b_sav);
    let footer = row().w_full().justify_between().gap(px(8.0));
    let footer = footer.child(meta(cnt, t.text_secondary())).child(btns);
    let mut outer = div().flex_none().w_full().px(px(16.0)).py(px(8.0));
    outer = outer.border_b_1().border_color(t.border_hairline());
    Some(outer.child(card.child(footer)))
}
pub(super) fn render_members_changed_notice(event: &CanonicalRoomEvent, t: &Theme) -> Option<Div> {
    let diff = gm::parse_members_changed_event(event)?;
    if diff.removed.is_empty() && diff.added.is_empty() {
        return None;
    }
    let mut d = col().w_full().min_w_0().gap(px(2.0)).py(px(4.0));
    d = d
        .debug_selector(|| "group-room-members-changed".into())
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(t.text_tertiary());
    for (tpl, list) in [
        (S::BOTS_CANONICAL_MEMBER_REMOVED, &diff.removed),
        (S::BOTS_CANONICAL_MEMBER_ADDED, &diff.added),
    ] {
        for m in list {
            d = d.child(Ss::from(fill_tpl(tpl, &[("name", resolve_member_name(m))])));
        }
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::super::attachments::tests::{Env, caps, drain, reply, setup, upd};
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;
    use wings_protocol::groups::CanonicalRoom;

    fn mk(id: &str, kind: &str) -> Member {
        serde_json::from_value(json!({ "member_id": id, "profile": id, "handle": id, "display_name": id.to_uppercase(), "target": { "kind": kind, "profile": id } })).unwrap()
    }
    fn init(cx: &mut TestAppContext, members: Vec<Member>) -> Env {
        let seat = ["alpha", "beta", "gamma"];
        let mut room = CanonicalRoom::default();
        (room.room_id, room.name, room.revision, room.members) =
            ("r1".into(), "Ops".into(), Some(2), members);
        setup(
            cx,
            "alpha",
            &seat,
            Some(caps(&[M_MEM], Some(&seat))),
            Some(room),
        )
    }
    fn ed_err(ws: &Ws, cx: &App) -> Option<String> {
        cx.try_global::<EditorStore>().and_then(|s| {
            s.0.borrow()
                .get(&owner_key(ws))
                .and_then(|e| e.v.error.clone())
        })
    }
    fn rm_mut(ws: &mut Ws) -> &mut CanonicalRoom {
        ws.group_chats
            .active_room
            .as_mut()
            .unwrap()
            .room
            .as_mut()
            .unwrap()
    }

    #[gpui::test]
    fn member_search_chords(cx: &mut TestAppContext) {
        let (win, mut v, _rx) = init(cx, vec![mk("alpha", "local"), mk("beta", "local")]);
        win.update(&mut v, |ws, w, cx| open_editor(ws, Some(w), cx))
            .unwrap();
        v.run_until_parked();
        crate::chat_search::input::tests::search_chords(&mut v, |v| {
            win.read_with(v, |ws, cx| {
                cx.global::<EditorStore>().0.borrow()[&owner_key(ws)]
                    .v
                    .query
                    .clone()
            })
            .unwrap()
        });
    }

    #[gpui::test]
    fn gating_and_idempotent_retry_on_busy_then_save(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx) = init(cx, vec![mk("alpha", "local"), mk("beta", "local")]);
        upd(win, &mut vcx, |ws, cx| {
            let can =
                |ws: &Ws| can_manage_members(ws, ws.group_chats.active_room.as_ref().unwrap());
            assert!(can(ws));
            rm_mut(ws).revision = None;
            assert!(!can(ws));
            rm_mut(ws).revision = Some(2);
            ws.group_chats.last_capabilities.as_mut().unwrap().methods = Some(vec![]);
            assert!(!can(ws));
            ws.group_chats.last_capabilities.as_mut().unwrap().methods = Some(vec![M_MEM.into()]);
            open_editor(ws, None, cx);
            assert!(!submit_unguarded(ws, cx));
            toggle_member(ws, "beta", cx);
            assert!(!submit_unguarded(ws, cx));
            toggle_member(ws, "gamma", cx);
            assert!(submit_unguarded(ws, cx));
        });
        vcx.run_until_parked();
        let r1 = drain(&mut rx);
        assert_eq!(
            (r1[0].1.as_str(), r1[0].2["expected_revision"].as_u64()),
            (M_MEM, Some(2))
        );
        let ev1 = r1[0].2["event_id"].as_str().unwrap().to_owned();
        reply(&mut vcx, r1[0].0, Err("room_membership_busy".into()));
        upd(win, &mut vcx, |ws, cx| {
            assert_eq!(
                ed_err(ws, cx).as_deref(),
                Some(S::BOTS_GROUP_MEMBER_EDIT_BUSY)
            );
            assert!(submit_unguarded(ws, cx));
        });
        vcx.run_until_parked();
        let r2 = drain(&mut rx);
        assert_eq!(r2[0].2["event_id"].as_str().unwrap(), ev1);
        let ok = json!({ "room": { "room_id": "r1", "name": "Ops", "revision": 3, "members": [mk("alpha", "local"), mk("gamma", "local")] } });
        reply(&mut vcx, r2[0].0, Ok(ok));
        upd(win, &mut vcx, |ws, cx| {
            let g = cx.try_global::<EditorStore>();
            assert!(!g.is_some_and(|s| s.0.borrow().contains_key(&owner_key(ws))));
            let r = rm_mut(ws);
            assert_eq!(
                (r.revision, r.members[1].member_id.as_str()),
                (Some(3), "gamma")
            );
        });
    }
    #[gpui::test]
    fn runtime_coordination_required_and_locked_peer_seat(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx) = init(cx, vec![mk("alpha", "local"), mk("peer-1", "peer")]);
        upd(win, &mut vcx, |ws, cx| {
            open_editor(ws, None, cx);
            toggle_member(ws, "peer-1", cx);
            assert!(!submit_unguarded(ws, cx));
            toggle_member(ws, "gamma", cx);
            assert!(submit_unguarded(ws, cx));
        });
        vcx.run_until_parked();
        let rpcs = drain(&mut rx);
        assert_eq!(rpcs[0].2["members"].as_array().unwrap().len(), 3);
        let err = Err("runtime_coordination_required".into());
        reply(&mut vcx, rpcs[0].0, err);
        upd(win, &mut vcx, |ws, cx| {
            let want = Some(S::BOTS_CANONICAL_DRIVER_UNAVAILABLE);
            assert_eq!(ed_err(ws, cx).as_deref(), want);
        });
    }
}
