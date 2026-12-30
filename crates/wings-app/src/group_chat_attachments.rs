//! Owner-scoped group chat attachment upload/download state, fenced RPCs, and GPUI controls.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};
use wings_ui::scale::px;

use async_channel::Receiver;
use gpui::{
    App, BorrowAppContext, Context, Div, ElementId, InteractiveElement, ParentElement,
    PathPromptOptions, SharedString as Ss, Stateful, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder,
};
use serde_json::Value;
use wings_i18n::generated::strings as S;
use wings_icons::generated::Icon;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::groups::attachments::{self as ga, AttachmentKind};
use wings_protocol::groups_room as gr;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size as fs, radius as rad};
use wings_ui::tooltip::{TipKind as TK, TooltipTimingExt as _};
use wings_ui::{Theme, controls::icon_button, icon::icon, icon::spinner};
use wings_webview::guards::real_web_view_denied;

use super::super::room::{self as rm, ActiveGroupRoom, RoomFence};
use super::super::rpc::send_rpc;
use super::{ViewCtx, col, header_tooltip, row};
use crate::runtime::sanitize_error_message as clean_err;
use crate::upstream::bridge_ops::themes::atomic_write_0600;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_dialog::SingleFlightSlot;
type WsCx<'a> = Context<'a, Ws>;
type Dl = (String, String, Option<PathBuf>);
type RpcRx = Receiver<Result<Value, String>>;
type BtnSpec = (Icon, f32, f32, &'static str);
type Ev = gr::CanonicalRoomEvent;
pub(super) type RpcOut = Option<Result<Value, String>>;
const M_UP: &str = ga::METHOD_GROUPS_ATTACHMENT_UPLOAD;
const M_DL: &str = ga::METHOD_GROUPS_ATTACHMENT_DOWNLOAD;
#[path = "group_chat_attachment_validate.rs"]
mod validate;

#[derive(Default)]
struct AttState {
    owner: Weak<RwLock<Option<HttpProxyClient>>>,
    rg: u64,
    uploading: bool,
    // Includes the currently uploading file until its receipt arrives.
    queued: VecDeque<(PathBuf, u64)>,
    staged: Vec<ga::RoomAttachmentManifest>,
    dl_flight: SingleFlightSlot,
    error: Option<String>,
}
impl AttState {
    fn fits(&self, add: u64) -> bool {
        let sum: u64 = self.staged.iter().map(|m| m.size).sum();
        let cap = ga::MAX_MESSAGE_ATTACHMENT_BYTES as u64;
        let ok = sum.checked_add(add).is_some_and(|n| n <= cap);
        self.staged.len() < ga::MAX_ATTACHMENTS_PER_MESSAGE && ok
    }
}

#[derive(Default)]
struct AttStore(RefCell<HashMap<usize, AttState>>);
impl gpui::Global for AttStore {}
pub(super) fn owner_key(ws: &Ws) -> usize {
    Arc::as_ptr(&ws.live.http_client) as usize
}
fn denied() -> bool {
    real_web_view_denied() || os_keychain_denied()
}
fn ar(ws: &Ws) -> Option<&ActiveGroupRoom> {
    ws.group_chats.active_room.as_ref()
}
fn with_st<R>(ws: &Ws, rg: u64, cx: &mut App, f: impl FnOnce(&mut AttState) -> R) -> R {
    let (k, owner) = (owner_key(ws), Arc::downgrade(&ws.live.http_client));
    cx.update_default_global::<AttStore, _>(|s, _| {
        let mut m = s.0.borrow_mut();
        m.retain(|_, e| e.owner.strong_count() > 0);
        let e = m.entry(k).or_insert_with(AttState::default);
        if e.rg != rg || e.owner.strong_count() == 0 {
            *e = AttState::default();
            (e.owner, e.rg) = (owner, rg);
        }
        f(e)
    })
}
fn read_st<R>(ws: &Ws, rg: u64, cx: &App, def: R, f: impl FnOnce(&AttState) -> R) -> R {
    let Some(g) = cx.try_global::<AttStore>() else {
        return def;
    };
    g.0.borrow()
        .get(&owner_key(ws))
        .filter(|e| e.rg == rg)
        .map_or(def, f)
}
pub(super) fn await_rpc(
    rx: RpcRx,
    f: RoomFence,
    cx: &mut WsCx<'_>,
    done: impl FnOnce(&mut Ws, RpcOut, &mut WsCx<'_>) + 'static,
) {
    cx.spawn(async move |w, cx| {
        let out = rx.recv().await.ok();
        _ = w.update(cx, |ws, cx| {
            if !rm::is_room_stale(ws, f, cx) {
                done(ws, out, cx);
            }
        });
    })
    .detach();
}
pub(super) fn tip_icon_btn(
    id: ElementId,
    s: BtnSpec,
    ok: bool,
    t: &Theme,
    cx: &WsCx<'_>,
    click: impl Fn(&mut Ws, &mut Window, &mut WsCx<'_>) + 'static,
) -> Stateful<Div> {
    let (tip, weak) = (*t, cx.entity().downgrade());
    let b = icon_button(id, s.0, s.1, s.2, t)
        .timed_tooltip(TK::Default, move |_, cx| header_tooltip(s.3, tip, cx));
    let b = b.when(!ok, |e| e.opacity(t.opacity_disabled()).cursor_default());
    b.when(ok, |e| {
        e.on_click(move |_, w, cx| _ = weak.update(cx, |ws, cx| click(ws, w, cx)))
    })
}
pub(super) fn offers_method(ws: &Ws, method: &str) -> bool {
    let caps = ws.group_chats.last_capabilities.as_ref();
    ga::offers_group_method(caps.and_then(|c| c.methods.as_deref()), method)
}
pub(super) fn offers_upload(ws: &Ws) -> bool {
    offers_method(ws, M_UP)
}
pub(super) fn offers_download(ws: &Ws) -> bool {
    offers_method(ws, M_DL)
}
pub(super) fn status_flags(ws: &Ws, rg: u64, cx: &App) -> (bool, bool, bool) {
    read_st(ws, rg, cx, (false, false, false), |s| {
        (
            s.uploading || !s.queued.is_empty(),
            s.dl_flight.is_in_flight(),
            !s.staged.is_empty(),
        )
    })
}
pub(in super::super) fn staged_attachments(
    ws: &Ws,
    rg: u64,
    cx: &App,
) -> (bool, Vec<ga::RoomAttachmentManifest>) {
    read_st(ws, rg, cx, (false, Vec::new()), |s| {
        (s.uploading || !s.queued.is_empty(), s.staged.clone())
    })
}
pub(in super::super) fn set_staged_attachments(
    ws: &Ws,
    rg: u64,
    items: Vec<ga::RoomAttachmentManifest>,
    cx: &mut App,
) {
    if items.is_empty()
        && read_st(ws, rg, cx, true, |s| {
            s.staged.is_empty() && s.error.is_none()
        })
    {
        return;
    }
    with_st(ws, rg, cx, |st| {
        st.staged = items;
        st.error = None;
    });
}
fn can_edit_attachments(r: &ActiveGroupRoom) -> bool {
    r.is_canonical && r.journal_restored && !r.sending && r.pending_send.is_none() && !r.stopping
}
pub(super) fn should_intercept_enter(ws: &Ws, cx: &App) -> bool {
    ar(ws).is_some_and(|r| {
        let (u, _, s) = status_flags(ws, r.room_gen, cx);
        u || s || r.pending_send.is_some()
    })
}
fn fmt_err(d: &str) -> String {
    let c = clean_err(d, &[]);
    if c.trim().is_empty() {
        S::BOTS_CANONICAL_UPLOAD_FAILED.into()
    } else {
        format!("{}: {c}", S::BOTS_CANONICAL_UPLOAD_FAILED)
    }
}
fn fail_up(ws: &Ws, rg: u64, mut msg: String, cx: &mut WsCx<'_>) {
    read_st(ws, rg, cx, (), |st| {
        if let Some(name) = st.queued.front().and_then(|(p, _)| p.file_name()) {
            msg = format!("{}: {msg}", name.to_string_lossy());
        }
    });
    fail_batch(ws, rg, msg, cx);
}
fn fail_batch(ws: &Ws, rg: u64, msg: String, cx: &mut WsCx<'_>) {
    with_st(ws, rg, cx, |st| {
        (st.error, st.uploading) = (Some(msg), false);
        st.queued.clear();
    });
    cx.notify();
}
fn open_picker(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if !rm::can_dispatch_live(ws) || !offers_upload(ws) || denied() {
        return;
    }
    let Some(r) = ar(ws) else { return };
    if !can_edit_attachments(r) || r.state_meta.driver_status.is_none() {
        return;
    }
    let fence = rm::room_fence(ws, r.room_gen, 0, cx);
    let opts = PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: None,
    };
    let rx = cx.prompt_for_paths(opts);
    cx.spawn(async move |w, cx| {
        if let Ok(Ok(Some(paths))) = rx.await {
            let _ = w.update(cx, |ws, cx| {
                if !rm::is_room_stale(ws, fence, cx) && rm::can_dispatch_live(ws) {
                    _ = enqueue_unguarded(ws, paths, cx);
                }
            });
        }
    })
    .detach();
}
pub(crate) fn stage_pasted_paths(ws: &mut Ws, paths: Vec<PathBuf>, cx: &mut WsCx<'_>) -> bool {
    if !rm::can_dispatch_live(ws) || !offers_upload(ws) {
        return false;
    }
    let Some(r) = ar(ws) else { return false };
    if !can_edit_attachments(r) || r.state_meta.driver_status.is_none() {
        return false;
    }
    enqueue_unguarded(ws, paths, cx)
}
pub(super) fn can_drop_files(ws: &Ws, r: &ActiveGroupRoom) -> bool {
    rm::can_dispatch_live(ws)
        && offers_upload(ws)
        && can_edit_attachments(r)
        && r.state_meta.driver_status.is_some()
}
pub(in super::super) fn drop_paths(
    ws: &mut Ws,
    expected_gen: u64,
    paths: Vec<PathBuf>,
    cx: &mut WsCx<'_>,
) -> bool {
    let Some(r) = ar(ws) else { return false };
    if r.room_gen != expected_gen || paths.is_empty() {
        return false;
    }
    let rg = r.room_gen;
    let refusal = if !r.is_canonical {
        Some(S::BOTS_CANONICAL_LEGACY_ROOM_BLOCKED.into())
    } else if !r.journal_restored {
        Some(fmt_err("group chat is still restoring"))
    } else if r.pending_send.is_some() {
        Some(S::BOTS_CANONICAL_UNCONFIRMED_SEND.into())
    } else if r.sending || r.stopping {
        Some(fmt_err("wait for the current message to finish"))
    } else if !rm::can_dispatch_live(ws) || r.state_meta.driver_status.is_none() {
        Some(S::BOTS_CANONICAL_DRIVER_UNAVAILABLE.into())
    } else if !offers_upload(ws) {
        Some(fmt_err("attachments are not supported in this group chat"))
    } else {
        None
    };
    if let Some(msg) = refusal {
        with_st(ws, rg, cx, |st| st.error = Some(msg));
        cx.notify();
        return false;
    }
    enqueue_unguarded(ws, paths, cx)
}

fn enqueue_unguarded(ws: &mut Ws, paths: Vec<PathBuf>, cx: &mut WsCx<'_>) -> bool {
    let r = ar(ws).filter(|r| can_edit_attachments(r));
    let Some(r) = r.filter(|_| !paths.is_empty() && offers_upload(ws)) else {
        return false;
    };
    let rg = r.room_gen;
    let start = with_st(ws, rg, cx, |st| {
        let staged_bytes: u64 = st.staged.iter().map(|m| m.size).sum();
        let accepted =
            match validate::validate_batch(paths, st.staged.len(), staged_bytes, &st.queued) {
                Ok(v) => v,
                Err(msg) => {
                    st.error = Some(fmt_err(&msg));
                    return false;
                }
            };
        st.error = None;
        st.queued.extend(accepted);
        let go = !st.uploading && !st.queued.is_empty();
        st.uploading |= go;
        go
    });
    if start {
        pump(ws, rg, cx);
    }
    cx.notify();
    start
}
fn pump(ws: &mut Ws, rg: u64, cx: &mut WsCx<'_>) {
    let paths = with_st(ws, rg, cx, |st| {
        st.uploading = !st.queued.is_empty();
        st.queued.clone()
    });
    if paths.is_empty() {
        return cx.notify();
    }
    let Some(r) = ar(ws) else { return };
    if !r.is_canonical || r.room_gen != rg {
        return;
    }
    let (prof, rid) = (r.profile.clone(), r.room_id.clone());
    let fence = rm::room_fence(ws, rg, 0, cx);
    let bg = cx
        .background_executor()
        .spawn(async move { validate::prepare(paths, &prof, &rid) });
    cx.spawn(async move |w, cx| {
        let prep = bg.await;
        let _ = w.update(cx, |ws, cx| {
            if !rm::is_room_stale(ws, fence, cx) {
                match prep {
                    Ok(ready) => dispatch_up(ws, fence, ready, cx),
                    Err(e) => fail_batch(ws, rg, fmt_err(&e), cx),
                }
            }
        });
    })
    .detach();
}
fn dispatch_up(ws: &mut Ws, fence: RoomFence, mut ready: VecDeque<Value>, cx: &mut WsCx<'_>) {
    let rg = fence.room_gen;
    let Some(params) = ready.pop_front() else {
        return pump(ws, rg, cx);
    };
    let Some(room) = ar(ws).filter(|r| can_edit_attachments(r)) else {
        return fail_up(ws, rg, fmt_err(S::BOTS_CANONICAL_DRIVER_UNAVAILABLE), cx);
    };
    if !read_st(ws, rg, cx, false, |st| {
        st.queued.front().is_some_and(|(_, len)| st.fits(*len))
    }) {
        return fail_up(ws, rg, fmt_err("exceeds per-message total size limit"), cx);
    }
    let Some(rx) = send_rpc(ws, &room.profile, M_UP, params, false, cx) else {
        return fail_up(ws, rg, fmt_err(S::BOTS_CANONICAL_DRIVER_UNAVAILABLE), cx);
    };
    await_rpc(rx, fence, cx, move |ws, out, cx| {
        finish_up(ws, fence, ready, out, cx)
    });
}
fn finish_up(
    ws: &mut Ws,
    fence: RoomFence,
    ready: VecDeque<Value>,
    out: RpcOut,
    cx: &mut WsCx<'_>,
) {
    let rg = fence.room_gen;
    let parsed = match out {
        Some(Ok(v)) => ga::parse_attachment_upload_result(&v).map_err(|e| fmt_err(&e.to_string())),
        Some(Err(m)) => Err(fmt_err(&wings_protocol::core::plain_reason::apply(
            wings_protocol::core::plain_reason::Asked::Change,
            &m,
        ))),
        None => Err(S::BOTS_CANONICAL_UPLOAD_FAILED.into()),
    };
    let m = match parsed {
        Ok(r) => r.to_manifest(),
        Err(msg) => return fail_up(ws, rg, msg, cx),
    };
    if !ar(ws).is_some_and(|r| r.room_gen == rg && can_edit_attachments(r)) {
        with_st(ws, rg, cx, |st| {
            st.uploading = false;
            st.queued.clear();
        });
        cx.notify();
        return;
    }
    let ok = with_st(ws, rg, cx, |st| {
        if !st.staged.iter().any(|x| x.attachment_id == m.attachment_id) {
            if !st.fits(m.size) {
                return false;
            }
            st.staged.push(m);
        }
        st.queued.pop_front();
        true
    });
    if ok {
        dispatch_up(ws, fence, ready, cx)
    } else {
        fail_up(ws, rg, fmt_err("exceeds per-message attachment limit"), cx)
    }
}
fn remove_staged(ws: &mut Ws, att_id: &str, cx: &mut WsCx<'_>) {
    if let Some(r) = ar(ws).filter(|r| can_edit_attachments(r)) {
        let changed = with_st(ws, r.room_gen, cx, |st| {
            let n = st.staged.len();
            if !st.uploading && st.queued.is_empty() {
                st.staged.retain(|m| m.attachment_id != att_id);
            }
            let diff = st.staged.len() != n;
            if diff {
                st.error = None;
            }
            diff
        });
        if changed {
            cx.notify();
        }
    }
}
pub(in super::super) fn send_room_message_with_attachments(ws: &mut Ws, cx: &mut WsCx<'_>) -> bool {
    rm::send_room_message(ws, cx)
}
impl crate::workspace_mutations::group_chat_glue::GroupChatController {
    pub(crate) fn room_input(&self) -> Option<gpui::Entity<wings_composer::ComposerInput>> {
        self.room_composer.clone()
    }
}
pub(super) fn dl_run(ws: &mut Ws, ev_room: Option<&str>, req: Dl, cx: &mut WsCx<'_>) -> bool {
    let same = |r: &ActiveGroupRoom| r.is_canonical && ev_room == Some(r.room_id.as_str());
    let Some(r) = ar(ws).filter(|r| offers_download(ws) && same(r)) else {
        return false;
    };
    let (prof, rid, rg) = (r.profile.clone(), r.room_id.clone(), r.room_gen);
    let p = ga::build_attachment_download_params(Some(&prof), &rid, &req.0, &req.1);
    let Ok(params) = p else { return false };
    let Some(tok) = with_st(ws, rg, cx, |st| st.dl_flight.try_begin()) else {
        return false;
    };
    let Some(rx) = send_rpc(ws, &prof, M_DL, params, false, cx) else {
        with_st(ws, rg, cx, |s| _ = s.dl_flight.finish(tok));
        return false;
    };
    let fence = rm::room_fence(ws, rg, tok, cx);
    await_rpc(rx, fence, cx, move |ws, out, cx| {
        finish_dl(ws, fence, req, out, cx)
    });
    cx.notify();
    true
}
fn finish_dl(ws: &mut Ws, fence: RoomFence, req: Dl, out: RpcOut, cx: &mut WsCx<'_>) {
    let (rg, tok) = (fence.room_gen, fence.token);
    let parsed = match out {
        Some(Ok(v)) => {
            ga::parse_attachment_download_result_for(&v, &req.0, &req.1).map_err(|e| e.to_string())
        }
        Some(Err(m)) => Err(wings_protocol::core::plain_reason::apply(
            wings_protocol::core::plain_reason::Asked::Read,
            &m,
        )),
        None => Err(S::BOTS_CANONICAL_READ_TIMED_OUT.into()),
    };
    let dl = match parsed {
        Ok(ok) => ok,
        Err(raw) => {
            let msg = clean_err(&raw, &[]);
            with_st(ws, rg, cx, |st| {
                _ = st.dl_flight.finish(tok);
                st.error = Some(msg.clone());
            });
            ws.push_toast(S::FILE_MENU_DOWNLOAD_FAILED, Some(msg), ToastTone::Warning);
            return cx.notify();
        }
    };
    let (name, bytes) = (dl.attachment.name, dl.bytes);
    let target = match req.2 {
        Some(p) => Ok(p),
        None if denied() => return with_st(ws, rg, cx, |s| _ = s.dl_flight.finish(tok)),
        None => {
            let h = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
            Err(cx.prompt_for_new_path(&h.map_or_else(|| ".".into(), PathBuf::from), Some(&name)))
        }
    };
    cx.spawn(async move |w, cx| {
        let dest = match target {
            Ok(p) => Some(p),
            Err(rx) => rx.await.ok().and_then(Result::ok).flatten(),
        };
        let mut wrote = None;
        if let Some(p) = dest {
            let lbl = p.file_name().map(|n| n.to_string_lossy().into_owned());
            let bg = cx.background_executor();
            let r = bg.spawn(async move { atomic_write_0600(&p, &bytes) }).await;
            let lbl = lbl.unwrap_or(name);
            wrote = Some(r.map(|()| lbl).map_err(|e| clean_err(&e.to_string(), &[])));
        }
        let _ = w.update(cx, |ws, cx| {
            if rm::is_room_stale(ws, fence, cx) {
                return;
            }
            with_st(ws, rg, cx, |s| _ = s.dl_flight.finish(tok));
            if let Some(res) = wrote {
                let (t, m, tone) = match res {
                    Ok(l) => (S::FILE_MENU_DOWNLOAD, l, ToastTone::Success),
                    Err(m) => (S::FILE_MENU_DOWNLOAD_FAILED, m, ToastTone::Warning),
                };
                ws.push_toast(t, Some(m), tone);
            }
            cx.notify();
        });
    })
    .detach();
}
fn chip(kind: AttachmentKind, name: String, fill: bool, btn: Stateful<Div>, t: &Theme) -> Div {
    let g = match kind {
        AttachmentKind::Image => Icon::Image,
        _ => Icon::FileText,
    };
    let mut d = row().gap(px(4.0)).pl(px(6.0)).pr(px(2.0)).py(px(2.0));
    d = d.rounded(px(rad::PORTAL_RADIUS_CONTROL)).border_1();
    d = d
        .border_color(t.border_control())
        .when(fill, |e| e.bg(t.control()));
    d = d
        .text_size(px(fs::PORTAL_TYPE_META_SIZE))
        .text_color(t.text_secondary());
    let lbl = div().max_w(px(192.0)).min_w_0().truncate();
    d = d.child(icon(g, 12.0, t.text_tertiary()));
    d.child(lbl.child(Ss::from(name))).child(btn)
}
pub(super) fn render_attach_button(vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Option<Stateful<Div>> {
    let a = (vc.active.is_canonical && vc.can_upload).then_some(vc.active)?;
    let ds = a.state_meta.driver_status.is_some();
    let ok = vc.online && !vc.uploading && can_edit_attachments(a) && ds;
    let spec = (Icon::Plus, 20.0, 36.0, S::BOTS_CANONICAL_ATTACH_FILES);
    let id: ElementId = "group-room-attach".into();
    let f = |w: &mut Ws, _: &mut Window, cx: &mut WsCx<'_>| open_picker(w, cx);
    Some(tip_icon_btn(id, spec, ok, vc.theme, cx, f).debug_selector(|| "group-room-attach".into()))
}
pub(super) fn render_staged_strip(ws: &Ws, vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Option<Div> {
    let (rg, t) = (vc.active.room_gen, vc.theme);
    let (staged, err) = read_st(ws, rg, cx, (vec![], None), |s| {
        (s.staged.clone(), s.error.clone())
    });
    (!staged.is_empty() || vc.uploading || err.is_some()).then_some(())?;
    let can_rm = !vc.uploading && can_edit_attachments(vc.active);
    let mut s = row().w_full().min_w_0().flex_wrap().gap(px(6.0));
    s = s.debug_selector(|| "group-room-staged-attachments".into());
    let spec = (Icon::Close, 11.0, 20.0, S::BOTS_CANONICAL_REMOVE_ATTACHMENT);
    for (i, item) in staged.into_iter().enumerate() {
        let aid = item.attachment_id;
        let id = ElementId::named_usize(Ss::new_static("group-att-remove"), i);
        let f = move |w: &mut Ws, _: &mut Window, cx: &mut WsCx<'_>| remove_staged(w, &aid, cx);
        let b = tip_icon_btn(id, spec, can_rm, t, cx, f);
        s = s.child(chip(item.kind, item.name, true, b, t));
    }
    s = s.when(vc.uploading, |e| e.child(spinner(12.0, t.text_brand())));
    let mut wrap = col().w_full().min_w_0().gap(px(4.0)).child(s);
    if let Some(e) = err {
        let mut d = div().text_size(px(fs::PORTAL_TYPE_META_SIZE));
        d = d.text_color(t.text_danger());
        d = d.debug_selector(|| "group-room-attachment-error".into());
        wrap = wrap.child(d.child(Ss::from(e)));
    }
    Some(wrap)
}
pub(super) fn render_event_attachments(ev: &Ev, vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Option<Div> {
    let items = ga::parse_event_attachments(ev);
    (!items.is_empty()).then_some(())?;
    let t = vc.theme;
    let same = ev.room_id.as_deref() == Some(vc.active.room_id.as_str());
    let mut s = row().mt(px(6.0)).min_w_0().flex_wrap().gap(px(6.0));
    s = s.debug_selector(|| "group-room-event-attachments".into());
    let spec = (Icon::Updates, 12.0, 20.0, S::FILE_MENU_DOWNLOAD);
    for (i, item) in items.into_iter().enumerate() {
        let (eid, aid, er) = (ev.event_id.clone(), item.attachment_id, ev.room_id.clone());
        let ok = vc.online && vc.can_download && !vc.downloading && same && eid.is_some();
        let id = ElementId::Name(Ss::from(format!("group-att-dl-{}-{i}", ev.seq)));
        let f = move |w: &mut Ws, _: &mut Window, cx: &mut WsCx<'_>| {
            let live = rm::can_dispatch_live(w) && offers_download(w) && !denied();
            if let Some(e) = eid.clone().filter(|_| live) {
                _ = dl_run(w, er.as_deref(), (e, aid.clone(), None), cx);
            }
        };
        let b = tip_icon_btn(id, spec, ok, t, cx, f);
        s = s.child(chip(item.kind, item.name, false, b, t));
    }
    Some(s)
}

#[cfg(test)]
pub(in super::super) mod tests {
    use std::fs as sfs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::*;
    use wings_protocol::core::Client;
    use wings_protocol::groups::{CanonicalRoom, GroupCapabilities};
    use wings_protocol::groups_room::CanonicalDriverStatus;
    use wings_sidebar::{group_chat_section::*, model::AgentCardModel};

    use super::*;
    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace_mutations::group_chat_glue as gc;
    use crate::{RuntimeOptions, install_test_guards};
    type Rx = UnboundedReceiver<Command>;
    type Res = Result<Value, String>;
    type Wh = WindowHandle<Ws>;
    type Vc = VisualTestContext;
    pub(crate) type Env = (Wh, Vc, Rx);
    pub(crate) const ATT_ID: &str = "att_0123456789abcdef0123456789abcdef";
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    pub(crate) fn caps(ms: &[&str], seat: Option<&[&str]>) -> GroupCapabilities {
        let j = json!({ "driver": true, "methods": ms, "seatable_profiles": seat });
        serde_json::from_value(j).unwrap()
    }
    pub(crate) fn setup(
        cx: &mut TestAppContext,
        prof: &str,
        agents: &[&str],
        gc_caps: Option<GroupCapabilities>,
        room: Option<CanonicalRoom>,
    ) -> Env {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let (mut c, opts) = (Client::new(tx), RuntimeOptions::default());
        c.connect(Connection {
            url: "https://gw.example.invalid".into(),
            token: ["t", "o", "k"].join("-"),
            oauth: false,
            profile: prof.into(),
        });
        c.event(Event::Connecting("d".into()));
        c.event(Event::Connected);
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(c));
        });
        let mut base = crate::fixture_loader::LoadedWorkspace::empty(Some("local".into()));
        base.connection_id = "local".into();
        (base.active_profile, base.is_online) = (prof.into(), true);
        let mk_a = |p: &&str| {
            let mut a = AgentCardModel::default();
            (a.profile, a.display_name) = ((*p).into(), p.to_uppercase());
            a
        };
        base.sidebar.agents = agents.iter().map(mk_a).collect();
        let mode = crate::workspace::ConnectionMode::Connected;
        let win = cx.add_window(|_, cx| Ws::from_loaded(base, mode, opts, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let k = format!("canonical:local:{prof}:r1");
        win.update(&mut vcx, |ws, w, cx| {
            gc::sync_for_render(ws, cx);
            ws.group_chats.last_capabilities = gc_caps;
            if let Some(rm) = room {
                ws.group_chats.cached_rooms.insert("r1".into(), rm);
            }
            let mut row = GroupChatRow::default();
            (row.key, row.room_id, row.name) = (k.clone(), "r1".into(), "Ops".into());
            (row.member_count, row.is_canonical) = (2, true);
            ws.group_chats.sidebar.rooms.push(row);
            gc::handle_group_action(ws, GroupChatAction::OpenRoom(k), w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        while rx.try_recv().is_ok() {}
        (win, vcx, rx)
    }
    pub(crate) fn drain(rx: &mut Rx) -> Vec<(u64, String, Value)> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd
                && method.starts_with("groups.")
            {
                out.push((id, method, params));
            }
        }
        out
    }
    pub(crate) fn upd(w: Wh, v: &mut Vc, f: impl FnOnce(&mut Ws, &mut WsCx<'_>)) {
        w.update(v, |ws, _, cx| f(ws, cx)).unwrap();
    }
    pub(crate) fn reply(vcx: &mut VisualTestContext, id: u64, result: Res) {
        let ev = Event::Result { id, result };
        vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(ev)));
        vcx.run_until_parked();
    }
    pub(super) fn tdir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("wings-gatt-{tag}-{}-{n}", std::process::id()));
        sfs::create_dir_all(&d).unwrap();
        d
    }
    pub(super) fn rcpt(data: &[u8], ev: Option<&str>, b64: Option<&str>) -> Value {
        let (sha, st) = (ga::sha256_hex(data), ev.map_or("uploaded", |_| "committed"));
        let mut v = json!({ "attachment_id": ATT_ID, "kind": "file", "name": "note.txt", "size": data.len(), "mime": "text/plain", "sha256": sha, "state": st, "created_at": 1_700_000_000.0, "idempotent": false, "event_id": ev });
        if let Some(b) = b64 {
            v["data_base64"] = json!(b);
        }
        v
    }
    fn flags(ws: &Ws, cx: &App) -> (bool, bool, bool) {
        status_flags(ws, ar(ws).unwrap().room_gen, cx)
    }
    #[gpui::test]
    fn gating_upload_hold_send_and_download_roundtrip(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx) = setup(cx, "default", &[], None, None);
        let dir = tdir("rt");
        let (file, dest) = (dir.join("note.txt"), dir.join("saved.txt"));
        let data = b"hello group".as_slice();
        sfs::write(&file, data).unwrap();
        upd(win, &mut vcx, |ws, cx| {
            let a = ws.group_chats.active_room.as_mut().unwrap();
            a.state_meta.driver_status = Some(CanonicalDriverStatus::default());
            assert!(offers_upload(ws) && offers_download(ws));
            ws.group_chats.last_capabilities = Some(caps(&[], None));
            assert!(!offers_upload(ws) && !offers_download(ws));
            assert!(!enqueue_unguarded(ws, vec![file.clone()], cx));
            ws.group_chats.last_capabilities = Some(caps(&[M_UP, M_DL], None));
            assert!(enqueue_unguarded(ws, vec![file.clone()], cx));
        });
        vcx.run_until_parked();
        let up = drain(&mut rx);
        assert_eq!((up.len(), up[0].1.as_str()), (1, M_UP));
        upd(win, &mut vcx, |ws, cx| {
            assert!(!rm::send_room_message_unguarded(ws, cx))
        });
        reply(&mut vcx, up[0].0, Ok(rcpt(data, None, None)));
        upd(win, &mut vcx, |ws, cx| {
            assert_eq!(flags(ws, cx), (false, false, true));
            assert!(rm::send_room_message_unguarded(ws, cx));
        });
        vcx.run_until_parked();
        let sent = drain(&mut rx);
        let aid = sent[0].2["payload"]["attachments"][0]["attachment_id"].as_str();
        assert_eq!(sent[0].1, gr::METHOD_GROUPS_SEND);
        assert_eq!(aid, Some(ATT_ID));
        let eid = sent[0].2["event_id"].as_str().unwrap().to_owned();
        let ack = json!({ "accepted": true, "client_event_id": eid });
        reply(&mut vcx, sent[0].0, Ok(ack));
        _ = drain(&mut rx);
        upd(win, &mut vcx, |ws, cx| {
            let mk = || (eid.clone(), ATT_ID.into(), Some(dest.clone()));
            assert_eq!(flags(ws, cx), (false, false, false));
            assert!(!dl_run(ws, Some("x"), mk(), cx) && dl_run(ws, Some("r1"), mk(), cx));
        });
        vcx.run_until_parked();
        let dl = drain(&mut rx);
        assert_eq!(dl[0].1, M_DL);
        let body = rcpt(data, Some(&eid), Some("aGVsbG8gZ3JvdXA="));
        reply(&mut vcx, dl[0].0, Ok(body));
        assert_eq!(sfs::read(&dest).unwrap(), data);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = sfs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = sfs::remove_dir_all(&dir);
    }
    #[gpui::test]
    fn spoofed_magic_bytes_rejected_and_close_fences_upload(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx) = setup(cx, "default", &[], None, None);
        let dir = tdir("bad");
        let (fake, ok) = (dir.join("fake.png"), dir.join("ok.txt"));
        sfs::write(&fake, b"not png").unwrap();
        sfs::write(&ok, b"ok").unwrap();
        upd(win, &mut vcx, |ws, cx| {
            assert!(enqueue_unguarded(ws, vec![fake], cx))
        });
        vcx.run_until_parked();
        assert!(drain(&mut rx).is_empty());
        upd(win, &mut vcx, |ws, cx| {
            let rg = ar(ws).unwrap().room_gen;
            assert!(read_st(ws, rg, cx, None, |s| s.error.clone()).is_some());
            assert!(enqueue_unguarded(ws, vec![ok], cx));
        });
        vcx.run_until_parked();
        let up = drain(&mut rx);
        assert_eq!(up.len(), 1);
        upd(win, &mut vcx, gc::close_active_room);
        reply(&mut vcx, up[0].0, Ok(rcpt(b"ok", None, None)));
        let _ = sfs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "group_chat_fixes_tests.rs"]
pub(super) mod fixes_tests;
