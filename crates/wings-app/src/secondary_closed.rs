//! A closed page goes away: hidden at once, dropped with its web process after
//! [`SECONDARY_IDLE_TTL`], and kept only while it holds something the user would lose.

use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use gpui::{App, AsyncApp, Context, WeakEntity};
use wings_platform::app_log;
use wings_webview::guards::real_web_view_denied;
use wings_webview::{HeldWork, ReleaseWitness};

use crate::secondary::SECONDARY_IDLE_TTL;
use crate::workspace::WingsWorkspace as Ws;

/// How often a page that holds unsaved work is asked again.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// A page answers at once, unless its scripts hang.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// A page that hangs this often in a row cannot be saved from any more.
const MAX_UNANSWERED: u32 = 3;
/// When the platform should have let go of a dropped web view.
const RELEASE_CHECK: Duration = Duration::from_secs(5);

/// Hides the page this window shows, and drops it later. Does nothing when none is shown, so
/// moving between chats does not give a closed page more time.
pub(crate) fn close(ws: &mut Ws, now: Instant, cx: &mut Context<Ws>) {
    let Some(generation) = ws.secondary.hide_for_chats(now, cx) else {
        return;
    };
    note("hidden");
    cx.spawn(async move |ws, cx| drop_when_done(ws, generation, cx).await)
        .detach();
}

/// Notes a page that was made or shown again.
pub(crate) fn opened(ws: &Ws, had_page: bool, cx: &App) {
    if !ws.secondary.has_page(cx) {
        return;
    }
    let step = if had_page { "shown" } else { "created" };
    // Without the query, which can name a chat or a connection.
    let route = ws.secondary.status(cx).route.unwrap_or_default();
    let page = route.split(['?', '#']).next().unwrap_or_default();
    note(&format!("{step}: {page}"));
}

/// Catches the ways back to a native view that do not go through `navigate_to`.
pub(crate) fn sync(ws: &mut Ws, cx: &mut Context<Ws>) {
    if ws.shell.active_nav.is_native() && ws.secondary.is_shown(cx) {
        close(ws, Instant::now(), cx);
    }
}

async fn drop_when_done(ws: WeakEntity<Ws>, generation: u64, cx: &mut AsyncApp) {
    let (mut wait, mut unanswered, mut kept) = (SECONDARY_IDLE_TTL, 0, "");
    loop {
        cx.background_executor().timer(wait).await;
        wait = ASK_AGAIN;
        let Ok(Some((late, answer))) = ws.update(cx, |ws, cx| ask(ws, generation, cx)) else {
            return;
        };
        let timer = cx.background_executor().timer(ANSWER_WAIT);
        let _late = cx.background_executor().spawn(async move {
            timer.await;
            let _ = late.try_send(None);
        });
        let why = match answer.recv().await.unwrap_or(Some(None)) {
            Some(None) => "holds nothing",
            Some(Some(held)) => {
                unanswered = 0;
                note_kept(&mut kept, held.label());
                continue;
            }
            None if unanswered + 1 < MAX_UNANSWERED => {
                unanswered += 1;
                note_kept(&mut kept, "no answer yet");
                continue;
            }
            None => "stopped answering",
        };
        let witness = ws.update(cx, |ws, cx| drop_page(ws, generation, cx));
        if !matches!(witness, Ok(Dropped::Yes(_))) {
            return;
        }
        note(&format!("dropped: {why}"));
        if let Ok(Dropped::Yes(Some(released))) = witness {
            cx.background_executor().timer(RELEASE_CHECK).await;
            let state = if released() { "released" } else { "still held" };
            note(&format!("web view {state}"));
        }
        return;
    }
}

/// What the page holds; `None` when it did not say in time.
type Answer = Option<Option<HeldWork>>;

/// `None` once the page was opened again or is gone.
fn ask(ws: &Ws, generation: u64, cx: &mut App) -> Option<(Sender<Answer>, Receiver<Answer>)> {
    if !still_closed(ws, generation, cx) {
        return None;
    }
    let (tx, rx) = async_channel::bounded(1);
    let page = tx.clone();
    let _ = ws.secondary.with_host_mut(cx, |host| {
        host.ask_holds_work(move |holds| _ = page.try_send(Some(holds)));
    });
    Some((tx, rx))
}

fn still_closed(ws: &Ws, generation: u64, cx: &App) -> bool {
    ws.secondary.idle_generation() == generation
        && ws.secondary.owns_slot(cx)
        && ws
            .secondary
            .with_host(cx, |host| host.is_hidden())
            .unwrap_or(false)
}

enum Dropped {
    No,
    Yes(Option<ReleaseWitness>),
}

fn drop_page(ws: &mut Ws, generation: u64, cx: &mut Context<Ws>) -> Dropped {
    if !still_closed(ws, generation, cx) {
        return Dropped::No;
    }
    let witness = ws
        .secondary
        .with_host(cx, |host| host.release_witness())
        .flatten();
    ws.secondary.evict(cx);
    cx.notify();
    Dropped::Yes(witness)
}

/// Says why a closed page is still there, once per reason.
fn note_kept(last: &mut &'static str, why: &'static str) {
    if *last != why {
        *last = why;
        note(&format!("kept: {why}"));
    }
}

/// One line per step in the life of a page, for telling in `desktop.log` whose web process is whose.
pub(crate) fn note(what: &str) {
    #[cfg(test)]
    tests::NOTES.with_borrow_mut(|notes| notes.push(what.to_owned()));
    if real_web_view_denied() {
        return;
    }
    if let Some(dir) = app_log::log_dir() {
        let _ = app_log::append_line_in(&dir, &format!("[page] {what}"));
    }
}

#[cfg(test)]
#[path = "secondary_closed_tests.rs"]
mod tests;
