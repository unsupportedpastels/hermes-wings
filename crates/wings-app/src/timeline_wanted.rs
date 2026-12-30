//! A message the reader asked for with a click. It stays wanted through a new connection, a
//! window without focus, a running read of the whole chat and a rewritten chat, until the
//! reader is there or was told why not.
use super::{MARK, Ws, current, drop_page, page, start};
use crate::workspace::workspace_scroll::{hold::can_auto_scroll, timeline_glue::jump_to_message};
use crate::{globals::ProtocolClientGlobal as Pcg, workspace_actions::reply_glue};
use gpui::{Context, Task};
use std::{collections::HashSet, time::Duration};
use wings_protocol::core::history::timeline::{Mark, Read};
use wings_shell::model::{ToastItem, ToastTone};
use wings_transcript::{find::has_mounted_message_blocks, timeline_data::TIMELINE_ACTIVE_SLACK_PX};
use wings_ui::scale::design;

/// As long as Desktop waits for a jump (`timeline.tsx`).
const PATIENCE: Duration = Duration::from_secs(15);
/// Layouts a jump may take: rows that were never drawn have estimated heights.
const LAYOUTS: u8 = 8;

pub(crate) const TOAST_ID: &str = "timeline-jump";
const TITLE: &str = "Couldn't go to that message";
const SLOW: &str = "It took too long to load. Try again.";
const GONE: &str = "It is no longer in this chat, or it could not be loaded.";
const ELSEWHERE: &str = "Another chat is open now.";

/// Chat identity when the `timeline-jump` notice was shown (excludes `connection_generation` so
/// a reconnect to the same chat keeps it, while switching chats/agents/machines clears it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct NoticeChat {
    connection_id: String,
    profile: String,
    view: Option<u64>,
    session: Option<String>,
}

impl NoticeChat {
    fn capture(ws: &Ws) -> Self {
        Self {
            connection_id: ws.workspace.connection_id.clone(),
            profile: ws.workspace.active_profile.clone(),
            view: ws.live.last_timeline_rev.map(|r| r.0),
            session: ws.workspace.active_session_id.clone(),
        }
    }
}

#[derive(Debug)]
pub(in super::super) struct Wanted {
    view: u64,
    session: String,
    row: u64,
    /// The prompt as the index named it, to find it again after a rewrite renumbered the rows.
    mark: Option<Mark>,
    /// The new index, read page by page once the row is gone.
    fresh: Option<Vec<Mark>>,
    _patience: Task<()>,
}

/// The last steps of a jump, checked against real layouts.
#[derive(Debug)]
pub(in super::super) struct Landing {
    id: String,
    left: u8,
    steady: bool,
    reveal: u64,
}

fn displayed(ws: &Ws) -> Option<(u64, &str)> {
    Some((
        ws.live.last_timeline_rev?.0,
        ws.workspace.active_session_id.as_deref()?,
    ))
}

pub(super) fn say(ws: &mut Ws, why: &str, cx: &mut Context<Ws>) {
    // Warning toasts stay until dismissed, matching the pin (`defaultDuration('warning') = 0`).
    let mut toast = ToastItem::new(TOAST_ID, TITLE, ToastTone::Warning);
    toast.message = Some(why.to_owned());
    ws.shell.push_toast(toast);
    ws.timeline.notice_chat = Some(NoticeChat::capture(ws));
    cx.notify();
}

/// Removes only the `timeline-jump` notice, leaving every other toast untouched.
pub(crate) fn clear_notice(ws: &mut Ws, cx: &mut Context<Ws>) {
    let had = ws.timeline.notice_chat.take().is_some();
    if let Some(owner) = ws.chat_owner.as_ref().filter(|_| had) {
        let (win, view, chat) = (owner.window.clone(), owner.view, cx.weak_entity());
        ws.shell.dismiss_toast(TOAST_ID);
        cx.defer(move |cx| {
            if chat
                .upgrade()
                .is_none_or(|c| !c.read(cx).timeline.has_notice())
            {
                let _ = win.update(cx, |root, cx| {
                    crate::workspace::chat_host::dismiss_jump_toast(root, view, cx);
                });
            }
        });
        return;
    }
    if ws.shell.dismiss_toast(TOAST_ID) {
        cx.notify();
    }
}

/// Drops `timeline-jump` once the window displays a different chat.
pub(super) fn sync_notice(ws: &mut Ws, cx: &mut Context<Ws>) {
    let Some(shown_in) = ws.timeline.notice_chat.as_ref() else {
        return;
    };
    if ws.chat_owner.is_none() && !ws.shell.toasts.iter().any(|t| t.id == TOAST_ID) {
        ws.timeline.notice_chat = None;
        return;
    }
    if *shown_in != NoticeChat::capture(ws) {
        clear_notice(ws, cx);
    }
}

pub(super) fn elsewhere(ws: &mut Ws, cx: &mut Context<Ws>) {
    say(ws, ELSEWHERE, cx);
}

pub(crate) fn gone(ws: &mut Ws, cx: &mut Context<Ws>) {
    give_up(ws, GONE, cx);
}

/// Forgets a jump that has not arrived, with its read.
pub(super) fn cancel(ws: &mut Ws) {
    ws.timeline.landing_on = None;
    let relisting = ws.timeline.wanted.take().is_some_and(|w| w.fresh.is_some());
    let nav = &mut ws.timeline.navigation;
    if nav
        .reading
        .is_some_and(|read| relisting || !matches!(read, Read::Index(_)))
    {
        nav.task = None;
        nav.reading = None;
    }
}

fn give_up(ws: &mut Ws, why: &str, cx: &mut Context<Ws>) {
    cancel(ws);
    say(ws, why, cx);
}

pub(super) fn want(ws: &mut Ws, row: u64, cx: &mut Context<Ws>) {
    let marks = &ws.timeline.navigation.marks;
    let mark = marks.iter().find(|m| m.row == row).cloned();
    want_mark(ws, row, mark, cx);
}

pub(super) fn want_mark(ws: &mut Ws, row: u64, mark: Option<Mark>, cx: &mut Context<Ws>) {
    let Some((view, session)) = displayed(ws).map(|(v, s)| (v, s.to_owned())) else {
        return elsewhere(ws, cx);
    };
    let patience = cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(PATIENCE).await;
        let _ = weak.update(cx, |ws, cx| give_up(ws, SLOW, cx));
    });
    ws.timeline.wanted = Some(Wanted {
        view,
        session,
        row,
        mark,
        fresh: None,
        _patience: patience,
    });
    resolve(ws, cx);
    cx.notify();
}

/// Takes the next step towards the wanted message. Cheap while nothing is wanted.
pub(super) fn resolve(ws: &mut Ws, cx: &mut Context<Ws>) {
    let Some(wanted) = &ws.timeline.wanted else {
        return;
    };
    if displayed(ws) != Some((wanted.view, &wanted.session)) {
        // The reader opened another chat: that is the newer wish.
        cancel(ws);
        return;
    }
    let (view, row) = (wanted.view, wanted.row);
    let prompt = |r: &wings_protocol::core::Row| r.role == "user" && r.durable_id == Some(row);
    if let Some(found) = page(ws).and_then(|p| p.page.rows.iter().find(|r| prompt(r))) {
        let id = format!("row-{}", found.key);
        cancel(ws);
        return land(ws, id, cx);
    }
    let client = &cx.global::<Pcg>().0;
    let Some(tab) = client.tabs.iter().find(|t| t.view_id == view) else {
        return;
    };
    if let Some(found) = tab.rows().iter().find(|r| prompt(r)) {
        let id = format!("row-{}", found.key);
        if super::live(ws).iter().any(|m| m.id == id) {
            cancel(ws);
            drop_page(ws);
            return land(ws, id, cx);
        }
    }
    // The rows of a running read of the whole chat bring it along.
    if ws.timeline.navigation.reading.is_some_and(asked) || tab.history.is_reading_whole() {
        return;
    }
    let owner = ws.timeline.navigation.owner.clone();
    if let Some(owner) = owner.filter(|owner| current(ws, owner, cx)) {
        start(ws, owner, Read::Around(row), vec![], None, cx);
    }
}

fn asked(read: Read) -> bool {
    matches!(read, Read::Around(_) | Read::Index(_))
}

/// A new connection dropped the read: start again with the row.
pub(super) fn restart(ws: &mut Ws) {
    if let Some(wanted) = &mut ws.timeline.wanted {
        wanted.fresh = None;
    }
}

/// The tick that shows that something is being read for the reader.
pub(in super::super) fn loading(ws: &Ws) -> Option<String> {
    if let Some(wanted) = &ws.timeline.wanted {
        return Some(format!("{MARK}{}", wanted.row));
    }
    match ws.timeline.navigation.reading? {
        Read::Newer { .. } => Some(super::NEWER.into()),
        Read::Index(Some(_)) => Some(String::new()),
        _ => None,
    }
}

/// The row of the message is gone. A compaction stores prompts again under new rows, so the
/// index is read again before giving up.
pub(super) fn missed(ws: &mut Ws, cx: &mut Context<Ws>) {
    let owner = ws.timeline.navigation.owner.clone();
    match (&mut ws.timeline.wanted, owner) {
        (Some(wanted), Some(owner)) if wanted.fresh.is_none() && wanted.mark.is_some() => {
            wanted.fresh = Some(Vec::new());
            start(ws, owner, Read::Index(None), vec![], None, cx);
        }
        _ => gone(ws, cx),
    }
}

/// Takes a page of the index read by [`missed`], and reads on until the message is found or the
/// index ends. Hands the page back when it was asked for something else.
pub(super) fn relisted(
    ws: &mut Ws,
    page: Vec<Mark>,
    next: Option<u64>,
    cx: &mut Context<Ws>,
) -> Option<(Vec<Mark>, Option<u64>)> {
    let Some(wanted) = &mut ws.timeline.wanted else {
        return Some((page, next));
    };
    let Some(mut fresh) = wanted.fresh.take() else {
        return Some((page, next));
    };
    let known: HashSet<_> = fresh.iter().map(|m| m.row).collect();
    let old = fresh.len();
    fresh.extend(page.into_iter().filter(|m| !known.contains(&m.row)));
    let grew = fresh.len() > old && fresh.len() <= super::MAX_MARKS;
    let more = next.filter(|_| grew);
    let found = wanted
        .mark
        .as_ref()
        .and_then(|mark| find(mark, &fresh, more.is_none(), &ws.timeline.navigation.marks));
    let owner = ws.timeline.navigation.owner.clone();
    if found.is_none()
        && let (Some(after), Some(owner)) = (more, owner)
    {
        wanted.fresh = Some(fresh);
        start(ws, owner, Read::Index(Some(after)), vec![], None, cx);
        return None;
    }
    // A second miss of the found row ends in the notice, not in another round.
    wanted.fresh = Some(Vec::new());
    if let Some(row) = found {
        wanted.row = row;
    }
    ws.timeline.navigation.replace(fresh, next);
    if found.is_none() {
        gone(ws, cx);
    }
    None
}

/// The row `mark` has in the index read so far, once that is certain. Two prompts that nothing
/// tells apart are no answer: a jump to the wrong one looks like the right one.
fn find(mark: &Mark, fresh: &[Mark], whole: bool, old: &[Mark]) -> Option<u64> {
    let same: Vec<_> = if mark.sent.is_some() {
        // Prompts sent at the same time are neighbors, and the next page may bring another one.
        if !whole && fresh.last().is_some_and(|m| m.sent == mark.sent) {
            return None;
        }
        fresh.iter().filter(|m| m.same_prompt(mark)).collect()
    } else if whole && old.iter().filter(|m| m.preview == mark.preview).count() == 1 {
        fresh.iter().filter(|m| m.preview == mark.preview).collect()
    } else {
        return None;
    };
    match same[..] {
        [only] if only.row != mark.row => Some(only.row),
        _ => None,
    }
}

/// Goes to a message of the shown rows and stays with it until its real place is known.
pub(super) fn land(ws: &mut Ws, id: String, cx: &mut Context<Ws>) {
    clear_notice(ws, cx);
    let left = LAYOUTS;
    step(ws, &id, cx);
    ws.timeline.landing_on = Some(Landing {
        id,
        left,
        steady: false,
        reveal: ws.timeline.reveal.epoch(),
    });
    cx.notify();
}

fn step(ws: &mut Ws, id: &str, cx: &mut Context<Ws>) -> bool {
    let known = reply_glue::has_matching_tops_scope(ws) && jump_to_message(ws, id, cx);
    if known {
        ws.timeline.landing = Some(ws.transcript_scroll.offset().y);
    }
    known
}

/// After a layout: is the reader really there? Returns `true` while a jump is under way.
pub(crate) fn settle(ws: &mut Ws, cx: &mut Context<Ws>) -> bool {
    let Some(mut landing) = ws.timeline.landing_on.take() else {
        return false;
    };
    let tr = &ws.workspace.transcript;
    // The reader took over with the wheel or the scrollbar.
    if landing.reveal != ws.timeline.reveal.epoch() || !can_auto_scroll(ws) {
        return false;
    }
    let Some(index) = tr.messages.iter().position(|m| m.id == landing.id) else {
        gone(ws, cx);
        return false;
    };
    let top = tr.message_tops.borrow().get(&landing.id);
    let at = -design(ws.transcript_scroll.offset().y);
    let max = design(ws.transcript_scroll.max_offset().y);
    let there = top.is_some_and(|top| {
        let off = top - TIMELINE_ACTIVE_SLACK_PX;
        off.abs() <= 1.0 || (off > 0.0 && at >= max - 1.0) || (off < 0.0 && at <= 0.0)
    }) && !ws.transcript_follow.is_following_bottom();
    if there && landing.steady && has_mounted_message_blocks(tr, index) {
        ws.timeline.landing = Some(ws.transcript_scroll.offset().y);
        clear_notice(ws, cx);
        return true;
    }
    if landing.left == 0 {
        if top.is_none() {
            gone(ws, cx);
        } else {
            clear_notice(ws, cx);
        }
        return false;
    }
    landing.left -= 1;
    landing.steady = there;
    if !there {
        step(ws, &landing.id, cx);
    }
    ws.timeline.landing_on = Some(landing);
    cx.notify();
    true
}
