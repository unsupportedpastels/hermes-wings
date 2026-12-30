//! One foreground owner and one cancellable read per window. Only the first
//! prompt index page is passive. Hover never enters this state machine.
use super::{Owner, TimelineEntries, TimelineEntry, WingsWorkspace as Ws, display};
use crate::globals::ProtocolClientGlobal as Pcg;
use gpui::{App, Context, Task, Window};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};
use wings_i18n::generated::strings;
use wings_protocol::core::{
    Row,
    history::timeline::{Mark, NOT_FOUND, Read, Reply},
};
use wings_transcript::{Messages, model::TranscriptAction as Action};

#[path = "timeline_wanted.rs"]
pub(crate) mod wanted;

const NEWER: &str = "timeline:newer";
const MARK: &str = "timeline:prompt:";
const MAX_MARKS: usize = 12_000;
const BUSY: &str = "Other messages of this chat are still loading.";

#[derive(Default, Debug)]
pub(super) struct Navigation {
    pub(super) owner: Option<Owner>,
    // A retained mouse-down must not turn into an action in the next chat.
    pub(super) generation: u64,
    /// The prompt whose page is shown.
    at: Option<(u64, Option<Mark>)>,
    /// The chat the ticks were last built for.
    last: Option<(u64, String)>,
    task: Option<Task<()>>,
    pub(super) reading: Option<Read>,
    started: bool,
    failed: bool,
    marks: Vec<Mark>,
    seen: HashSet<u64>,
    cursors: HashSet<u64>,
    after: Option<u64>,
    complete: bool,
    // Rebuild only when the prompt range changes, never for hover or token deltas.
    range: Option<(usize, u64, u64, Option<usize>)>,
    pub(super) prefix: Rc<Vec<TimelineEntry>>,
    pub(super) positions: Rc<HashMap<String, usize>>,
}

fn page(ws: &Ws) -> Option<&display::Display> {
    ws.live.project_cache.finished.display.as_deref()
}

pub(crate) fn historical(ws: &Ws) -> bool {
    page(ws).is_some()
}

pub(super) fn live(ws: &Ws) -> &Messages {
    page(ws).map_or(&ws.workspace.transcript.messages, |p| p.live())
}

pub(super) fn key(id: &str) -> Option<u64> {
    id.strip_prefix("row-")?.parse().ok()
}

impl Navigation {
    fn extend(&mut self, marks: Vec<Mark>, next: Option<u64>) {
        if self.marks.len() + marks.len() > MAX_MARKS
            || next.is_some_and(|n| !self.cursors.insert(n))
        {
            self.failed = true;
            return;
        }
        let old = self.marks.len();
        for mark in marks {
            if self.seen.insert(mark.row) {
                self.marks.push(mark);
            }
        }
        self.failed = self.marks.len() == old && next.is_some();
        self.after = next;
        self.complete = next.is_none();
        self.range = None;
    }

    /// Puts a newer reading of the index in place of the old one. A reading that stopped early
    /// keeps the ticks behind it: they are found again when they are clicked.
    fn replace(&mut self, mut fresh: Vec<Mark>, mut next: Option<u64>) {
        let mut old = std::mem::take(&mut self.marks);
        if next.is_some()
            && let Some(end) = fresh.last().and_then(|m| m.sent)
            && let Some(at) = old.iter().position(|m| m.sent.is_some_and(|t| t > end))
        {
            fresh.extend(old.drain(at..));
            next = self.after;
        }
        self.seen.clear();
        self.cursors.clear();
        self.extend(fresh, next);
    }
}

/// Stored prompt metadata precedes the loaded tail. On overlap prefer the
/// local entry, which already has a measured target and complete preview.
fn rebuild(ws: &mut Ws, owner: &Owner, cx: &App) {
    let Some(tab) = cx
        .global::<Pcg>()
        .0
        .tabs
        .iter()
        .find(|t| t.view_id == owner.scope.view)
    else {
        return;
    };
    let local = TimelineEntries::of(live(ws));
    let range = local.with(|all| {
        (
            all.len(),
            all.first().and_then(|e| key(&e.id)).unwrap_or(0),
            all.last().and_then(|e| key(&e.id)).unwrap_or(0),
            page(ws).map(|p| p.page.offset),
        )
    });
    let nav = &ws.timeline.navigation;
    if nav.range == Some(range) {
        return;
    }
    let mut prefix = Vec::new();
    let selected = page(ws);
    let earlier = match selected {
        None => !nav.complete || nav.failed,
        Some(shown) => shown.page.older && previous(shown, nav).is_some(),
    };
    if earlier {
        prefix.push(TimelineEntry {
            id: String::new(),
            preview: strings::ASSISTANT_THREAD_SHOW_EARLIER.into(),
            message_index: 0,
        });
    }
    let mut positions = HashMap::new();
    if !nav.marks.is_empty() {
        let local_ids: HashSet<_> =
            local.with(|all| all.iter().filter_map(|e| key(&e.id)).collect());
        let loaded: HashSet<_> = tab
            .rows()
            .iter()
            .filter(|r| local_ids.contains(&r.key))
            .filter_map(|r| r.durable_id)
            .collect();
        // After a rewrite the loaded rows still have their old numbers. They are the end of the
        // chat without a gap, so a prompt sent since the first of them is one of them.
        let since = tab
            .rows()
            .iter()
            .find(|r| local_ids.contains(&r.key))
            .filter(|r| r.durable_id.is_some())
            .and_then(|r| r.created_at_ms);
        let ms = |mark: &Mark| mark.sent.map(|t| (t * 1000.0) as i64);
        let alone = nav.marks.iter().filter(|m| ms(m) == since).count() == 1;
        let shown: HashMap<_, _> = selected
            .into_iter()
            .flat_map(|p| &p.page.rows)
            .filter(|r| r.role == "user")
            .filter_map(|r| Some((r.durable_id?, format!("row-{}", r.key))))
            .collect();
        for mark in &nav.marks {
            let sent = ms(mark).zip(since);
            if loaded.contains(&mark.row)
                || sent.is_some_and(|(t, first)| t > first || (t == first && alone))
            {
                continue;
            }
            if let Some(id) = shown.get(&mark.row) {
                positions.insert(id.clone(), prefix.len());
            }
            prefix.push(TimelineEntry {
                id: format!("{MARK}{}", mark.row),
                preview: mark.preview.clone(),
                message_index: 0,
            });
        }
    }
    if selected.is_some_and(|p| p.page.newer) {
        prefix.push(TimelineEntry {
            id: NEWER.into(),
            preview: strings::ASSISTANT_THREAD_SHOW_NEWER.into(),
            message_index: 0,
        });
    }
    let nav = &mut ws.timeline.navigation;
    nav.range = Some(range);
    nav.prefix = Rc::new(prefix);
    nav.positions = Rc::new(positions);
}

pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    wanted::sync_notice(ws, cx);
    let eligible = super::super::can_auto_scroll(ws)
        && !ws.workspace.transcript.hide_timeline
        && ws.workspace.transcript.has_older
        && !ws.workspace.transcript.messages.is_empty();
    let owner = eligible.then(|| Owner::displayed(ws, cx)).flatten();
    if owner != ws.timeline.navigation.owner {
        drop_page(ws);
        // A new connection to the same chat keeps the ticks, so a held press still counts.
        // While switching to another chat whose resume is still open, `owner` is `None` while
        // `active_session_id` already names the new chat; never carry the old detached page over.
        let chat = |o: &Option<Owner>| o.as_ref().map(|o| (o.scope.view, o.scope.session.clone()));
        let shown = chat(&owner).or_else(|| {
            ws.live
                .last_timeline_rev
                .map(|r| r.0)
                .zip(ws.workspace.active_session_id.clone())
        });
        let nav = &ws.timeline.navigation;
        let same = nav.last.is_none() || (shown.is_some() && nav.last == shown);
        let at = nav.at.clone().filter(|_| same);
        ws.timeline.navigation = Navigation {
            last: chat(&owner).or_else(|| same.then(|| nav.last.clone()).flatten()),
            owner: owner.clone(),
            generation: nav.generation.wrapping_add(u64::from(!same)),
            ..Default::default()
        };
        if same {
            // The page belonged to the old connection. The reader stays at its message.
            wanted::restart(ws);
        } else {
            wanted::cancel(ws);
        }
        if let Some((row, mark)) = at {
            wanted::want_mark(ws, row, mark, cx);
        }
    }
    wanted::resolve(ws, cx);
    let Some(owner) = owner else {
        return;
    };
    rebuild(ws, &owner, cx);
    if ws.timeline.wanted.is_some() {
        return;
    }
    let nav = &mut ws.timeline.navigation;
    if !window.is_window_active() || !window.visibility().is_visible() {
        nav.reading = None;
        if nav.task.take().is_some() && nav.marks.is_empty() {
            nav.started = false;
        }
        return;
    }
    if !nav.started {
        nav.started = true;
        nav.task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let _ = weak.update_in(cx, |ws, window, cx| {
                if !window.is_window_active() || !window.visibility().is_visible() {
                    ws.timeline.navigation.started = false;
                    return;
                }
                if current(ws, &owner, cx) {
                    start(ws, owner, Read::Index(None), vec![], None, cx);
                }
            });
        }));
    }
}

fn current(ws: &Ws, owner: &Owner, cx: &App) -> bool {
    ws.timeline.navigation.owner.as_ref() == Some(owner)
        && Owner::displayed(ws, cx).as_ref() == Some(owner)
        && super::super::can_auto_scroll(ws)
        && !ws.workspace.transcript.hide_timeline
        && ws.workspace.transcript.has_older
        && cx
            .global::<Pcg>()
            .0
            .tabs
            .iter()
            .find(|t| t.view_id == owner.scope.view)
            .is_some_and(|tab| tab.history.has_older() && !tab.history.is_reading_whole())
}

pub(super) fn start(
    ws: &mut Ws,
    owner: Owner,
    request: Read,
    back: Vec<Read>,
    detail: Option<(Row, Action)>,
    cx: &mut Context<Ws>,
) {
    let Some(reader) = cx.global::<Pcg>().0.timeline_reader(&owner.scope) else {
        return;
    };
    if ws.timeline.navigation.reading == Some(request) && detail.is_none() {
        return;
    }
    let nav = &mut ws.timeline.navigation;
    nav.reading = Some(request);
    if matches!(request, Read::Around(_)) && nav.marks.is_empty() {
        // This read takes the place of the first index read, which is still owed.
        nav.started = false;
    }
    let (row, action) = detail.unzip();
    ws.timeline.navigation.task = Some(cx.spawn(async move |weak, cx| {
        let result = reader.read(request, row).await;
        let _ = weak.update(cx, |ws, cx| {
            if ws.timeline.navigation.reading != Some(request)
                || ws.timeline.navigation.owner.as_ref() != Some(&owner)
            {
                return;
            }
            ws.timeline.navigation.task = None;
            ws.timeline.navigation.reading = None;
            if !current(ws, &owner, cx) {
                cx.notify();
                return;
            }
            let nav = &mut ws.timeline.navigation;
            match result {
                Ok(Reply::Index(marks, next)) => {
                    if let Some((marks, next)) = wanted::relisted(ws, marks, next, cx) {
                        ws.timeline.navigation.extend(marks, next);
                    }
                }
                Ok(Reply::Window(page)) => {
                    nav.range = None;
                    let Some(display) = display::Display::new(
                        owner,
                        page,
                        request,
                        back,
                        &mut cx.global_mut::<Pcg>().0,
                    ) else {
                        cx.notify();
                        return;
                    };
                    wanted::cancel(ws);
                    let nav = &mut ws.timeline.navigation;
                    nav.at = match request {
                        Read::Around(row) => {
                            Some((row, nav.marks.iter().find(|m| m.row == row).cloned()))
                        }
                        _ => None,
                    };
                    display.show(ws, &cx.global::<Pcg>().0);
                    ws.transcript_follow.set_historical(true);
                    ws.transcript_follow
                        .jump_to_offset(&ws.transcript_scroll, 0.0);
                    ws.timeline.landing = Some(ws.transcript_scroll.offset().y);
                    wanted::clear_notice(ws, cx);
                }
                Ok(Reply::Detail(row)) => {
                    if let Some(mut shown) =
                        display::take(&mut ws.live, &mut ws.workspace.transcript)
                    {
                        if let Some(old) = shown.page.rows.iter_mut().find(|r| r.key == row.key) {
                            *old = *row;
                        }
                        shown.show(ws, &cx.global::<Pcg>().0);
                        if let Some(action) = action {
                            ws.handle_transcript_action(action, cx);
                        }
                    }
                }
                Err(NOT_FOUND) if let Read::Around(row) = request => {
                    if ws.timeline.wanted.is_none() {
                        // Turning to the previous page asked for it.
                        wanted::want(ws, row, cx);
                    } else {
                        wanted::missed(ws, cx);
                    }
                }
                Err(_) => {
                    // A page that cannot be read says nothing about the index.
                    let index = matches!(request, Read::Index(_));
                    nav.failed |= index && ws.timeline.wanted.is_none();
                    nav.range = None;
                    if ws.timeline.wanted.is_some() || !index {
                        wanted::gone(ws, cx);
                    }
                }
            }
            cx.notify();
        });
    }));
}

/// Cancel a pending jump even when its response hasn't selected a page yet.
pub(crate) fn latest(ws: &mut Ws) -> bool {
    wanted::cancel(ws);
    ws.timeline.navigation.at = None;
    drop_page(ws)
}

fn drop_page(ws: &mut Ws) -> bool {
    if display::take(&mut ws.live, &mut ws.workspace.transcript).is_none() {
        return false;
    }
    ws.timeline.navigation.range = None;
    ws.workspace.transcript.message_tops.borrow_mut().clear();
    ws.timeline.landing = None;
    ws.transcript_follow.set_historical(false);
    true
}

fn previous(shown: &display::Display, nav: &Navigation) -> Option<Read> {
    if let Some(previous) = shown.back.last() {
        return Some(*previous);
    }
    let Read::Around(row) = shown.request else {
        return None;
    };
    let at = nav.marks.iter().position(|m| m.row == row)?;
    Some(Read::Around(nav.marks.get(at.checked_sub(1)?)?.row))
}

/// Only a deliberate gesture past the boundary turns a detached page.
/// A jump landing at zero (and subsequent hover redraws) must not do this.
pub(super) fn edge(ws: &mut Ws, dy: f32, cx: &mut Context<Ws>) {
    if ws.timeline.navigation.task.is_some() {
        return;
    }
    let Some(shown) = page(ws) else {
        return;
    };
    let y = ws.transcript_scroll.offset().y;
    let up = dy > 0.0 && y >= wings_ui::scale::px(0.0) && shown.page.older;
    let down = dy < 0.0 && y <= -ws.transcript_scroll.max_offset().y && shown.page.newer;
    if up || down {
        let owner = shown.owner.clone();
        click(ws, Some(&owner), if up { "" } else { NEWER }, cx);
    }
}

#[cfg(test)]
pub(crate) fn want_for_test(ws: &mut Ws, row: u64, cx: &mut Context<Ws>) {
    wanted::want(ws, row, cx);
}

#[cfg(test)]
pub(crate) fn wanted_for_test(ws: &Ws) -> bool {
    ws.timeline.wanted.is_some()
}

/// Every click ends at the message, at a loading tick, or at a notice why not.
pub(super) fn click(ws: &mut Ws, owner: Option<&Owner>, id: &str, cx: &mut Context<Ws>) {
    wanted::clear_notice(ws, cx);
    if owner.is_some_and(|o| ws.workspace.active_session_id.as_ref() != Some(&o.scope.session)) {
        return wanted::elsewhere(ws, cx);
    }
    if let Some(row) = id.strip_prefix(MARK).and_then(|n| n.parse::<u64>().ok()) {
        wanted::cancel(ws);
        return wanted::want(ws, row, cx);
    }
    if !id.is_empty() && id != NEWER {
        latest(ws);
        return wanted::land(ws, id.to_owned(), cx);
    }
    let owner = ws.timeline.navigation.owner.clone();
    let Some(owner) = owner.filter(|owner| current(ws, owner, cx)) else {
        return wanted::say(ws, BUSY, cx);
    };
    let nav = &ws.timeline.navigation;
    if id.is_empty() {
        if nav.task.is_some() && !nav.marks.is_empty() {
            return;
        }
        if let Some(shown) = page(ws) {
            if let Some(previous) = previous(shown, nav) {
                let mut back = shown.back.clone();
                back.pop();
                start(ws, owner.clone(), previous, back, None, cx);
            }
        } else if let Some(after) = nav.after.filter(|_| !nav.failed) {
            start(
                ws,
                owner.clone(),
                Read::Index(Some(after)),
                vec![],
                None,
                cx,
            );
        } else {
            super::super::older::show_earlier(owner.scope.view, cx);
        }
    } else if id == NEWER
        && let Some(shown) = page(ws).filter(|p| p.page.newer)
    {
        let mut back = shown.back.clone();
        // Keep navigation addresses, never the body of a previous page.
        if back.len() == MAX_MARKS {
            back.remove(0);
        }
        back.push(shown.request);
        let read = Read::Newer {
            offset: shown.page.end.saturating_sub(1),
            boundary: shown.page.boundary,
        };
        start(ws, owner.clone(), read, back, None, cx);
    }
}

pub(crate) fn after_layout(ws: &Ws) -> bool {
    ws.timeline.landing_on.is_some() || ws.timeline.wanted.is_some() || historical(ws)
}
