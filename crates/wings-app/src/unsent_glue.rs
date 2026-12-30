//! Keeps the unsent messages of [`wings_protocol::core::unsent`] on disk.
//!
//! As on Hermes Desktop (`dbf782bb98`, `bae2bd8a3f`), sending does not wait for the disk: the
//! message goes to the connection and its copy to the disk at the same moment, and only then is
//! the text taken out of the file of drafts. Every write runs in the order it was asked for.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::{App, BorrowAppContext, Global};
use wings_protocol::core::unsent::SavedMessage;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::unsent_disk::{InOrder, Journal};
use crate::workspace::draft_store;

const DIR_NAME: &str = "wings-unsent";
const DELAY: Duration = Duration::from_millis(300);
/// Rounds of [`DELAY`] to wait for the last chat or the saved tabs, at most.
const MAX_ROUNDS: usize = 20;

#[derive(Default)]
struct SaveOrder(InOrder);

impl Global for SaveOrder {}

struct Unsent {
    journal: Arc<Journal>,
    written: HashMap<String, SavedMessage>,
    /// A write failed, so everything is written again.
    failed: Arc<AtomicBool>,
    rev: u64,
    timer: bool,
    /// New chats that were put aside open soon.
    opening: bool,
    /// Box texts of stored chats as last seen, by view: `(draft key, text)`.
    boxes: HashMap<u64, (String, String)>,
}

impl Global for Unsent {}

/// Gateways the user signed out of.
static SIGNED_OUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Forgets what was written for `url`, at the next save.
pub(crate) fn signed_out(url: &str) {
    let list = SIGNED_OUT.lock();
    let mut list = list.unwrap_or_else(PoisonError::into_inner);
    list.push(url.to_owned());
}

/// Whether the on-disk unsent journal has been started for this app.
pub(crate) fn is_active(cx: &App) -> bool {
    cx.has_global::<Unsent>()
}

/// Whether the most recent journal write failed and has not yet been retried cleanly.
pub(crate) fn write_failed(cx: &App) -> bool {
    cx.try_global::<Unsent>()
        .is_some_and(|s| s.failed.load(Ordering::Acquire))
}

#[cfg(test)]
pub(crate) fn reset_for_test(cx: &mut App) {
    if cx.has_global::<Unsent>() {
        drop(cx.remove_global::<Unsent>());
    }
    if cx.has_global::<SaveOrder>() {
        drop(cx.remove_global::<SaveOrder>());
    }
}

/// Runs `job` after all earlier writes, off the main thread.
/// At most one background drain task is scheduled at a time so bursts never pile up waiters.
pub(crate) fn write_in_order(job: impl FnOnce() + Send + 'static, cx: &mut App) {
    let order = cx.default_global::<SaveOrder>().0.clone();
    if order.push(job) {
        cx.background_executor()
            .spawn(async move { order.run() })
            .detach();
    }
}

/// Finishes all writes before the app ends.
pub(crate) fn finish_writes(cx: &mut App) {
    let order = cx.default_global::<SaveOrder>().0.clone();
    order.run();
}

/// Brings back what an earlier run left. Call it before the first connection.
pub(crate) fn start(state_preset: Option<&str>, cx: &mut App) {
    if !draft_store::io_allowed(state_preset) {
        return;
    }
    let Some(dir) = wings_platform::app_log::config_dir() else {
        return;
    };
    start_at(dir.join(DIR_NAME), cx);
}

pub(crate) fn start_at(dir: PathBuf, cx: &mut App) {
    if cx.has_global::<Unsent>() || !cx.has_global::<Pcg>() {
        return;
    }
    let Ok((journal, left)) = Journal::open(&dir) else {
        return;
    };
    let written = left.iter().map(|m| (m.id.clone(), m.clone())).collect();
    draft_store::ensure_global(None, cx);
    let texts = draft_store::snapshot(cx);
    if !left.is_empty() {
        let loaded = left.into_iter().map(SavedMessage::load).collect();
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.load_unsent(loaded, |agent, chat| {
                let key = format!("{}:{chat}", crate::workspace_mutations::norm_profile(agent));
                texts.get(&key).map(str::to_owned)
            });
        });
    }
    cx.set_global(Unsent {
        journal: Arc::new(journal),
        written,
        failed: Arc::default(),
        rev: 0,
        timer: false,
        opening: false,
        boxes: HashMap::new(),
    });
    cx.on_app_quit(|cx| {
        save(cx);
        finish_writes(cx);
        async {}
    })
    .detach();
}

/// Call it whenever the client may have changed. A message that leaves is written at once,
/// everything else a moment later.
pub(crate) fn touch(cx: &mut App) {
    if !cx.has_global::<Unsent>() || !cx.has_global::<Pcg>() {
        return;
    }
    if cx.global::<Pcg>().0.has_stowed_chats() {
        open_chats_soon(cx);
    }
    let client = &cx.global::<Pcg>().0;
    let (rev, landed) = (client.unsent_rev(), client.has_landed());
    if cx.global::<Unsent>().rev != rev || landed {
        return save(cx);
    }
    if cx.global::<Unsent>().timer {
        return;
    }
    cx.global_mut::<Unsent>().timer = true;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(DELAY).await;
        cx.update(|cx| {
            cx.global_mut::<Unsent>().timer = false;
            save(cx);
        });
    })
    .detach();
}

/// Opens the new chats put aside for this gateway once the last chat and the saved tabs are back:
/// those come back only while nothing else is open. A gateway that never says whether they should
/// does not keep the user's words hidden.
fn open_chats_soon(cx: &mut App) {
    if std::mem::replace(&mut cx.global_mut::<Unsent>().opening, true) {
        return;
    }
    cx.spawn(async move |cx| {
        for round in 1..=MAX_ROUNDS {
            cx.background_executor().timer(DELAY).await;
            let done = cx.update(|cx| {
                let client = &cx.global::<Pcg>().0;
                let known = client.resume_last_session.is_some();
                let known = known && !client.agent_profiles().is_empty();
                let ready = known && crate::resume_last::is_settled(cx);
                if client.has_stowed_chats() && !ready && round < MAX_ROUNDS {
                    return false;
                }
                cx.global_mut::<Unsent>().opening = false;
                cx.update_global::<Pcg, _>(|g, _| g.0.open_stowed_chats());
                save(cx);
                true
            });
            if done {
                break;
            }
        }
    })
    .detach();
}

/// Call it before a text leaves the file of drafts: the message it became is saved first.
pub(crate) fn before_clearing(cx: &mut App) {
    if cx.has_global::<Unsent>() && cx.has_global::<Pcg>() {
        let attaching = cx
            .global::<Pcg>()
            .0
            .tabs
            .iter()
            .any(|t| t.waiting_for_attach());
        write_new(cx);
        // A queued opening message has no gateway copy, not even an RPC in
        // flight. Finish its journal entry before the composer drops the text.
        if attaching {
            finish_writes(cx);
            if cx.global::<Unsent>().failed.load(Ordering::Acquire) {
                return;
            }
            // A crash after Enter must not bring back both the old text in
            // drafts and the journal row. Don't clear a different/newer box.
            let moved = cx
                .global::<Pcg>()
                .0
                .tabs
                .iter()
                .filter_map(|t| {
                    if !t.waiting_for_attach() || !t.box_text().is_empty() {
                        return None;
                    }
                    let key = draft_store::tab_draft_key(t)?;
                    let old = draft_store::saved(&key, cx)?;
                    t.queue
                        .entries
                        .iter()
                        .any(|q| q.text == old)
                        .then_some((key, String::new()))
                })
                .collect::<Vec<_>>();
            if !moved.is_empty() {
                draft_store::put_all(moved, cx);
                finish_writes(cx);
            }
        }
    }
}

fn forget_signed_out(cx: &mut App) {
    let list = SIGNED_OUT.lock();
    let urls = std::mem::take(&mut *list.unwrap_or_else(PoisonError::into_inner));
    if !urls.is_empty() {
        cx.update_global::<Pcg, _>(|g, _| urls.iter().for_each(|u| g.0.forget_unsent(u)));
    }
}

/// Removes drafts whose words the chat turned out to hold, so that a window that shows the chat
/// only now does not put them back into the box.
fn drop_landed(cx: &mut App) {
    if !cx.global::<Pcg>().0.has_landed() {
        return;
    }
    let landed = cx.update_global::<Pcg, _>(|g, _| g.0.take_landed());
    let mut gone = Vec::new();
    for (view, texts) in landed {
        let client = &cx.global::<Pcg>().0;
        let tab = client.index_of(view).and_then(|i| client.tabs.get(i));
        let Some(key) = tab.and_then(draft_store::tab_draft_key) else {
            continue;
        };
        let old = draft_store::saved(&key, cx);
        if old.is_some_and(|d| texts.iter().any(|t| t.trim() == d.trim())) {
            gone.push((key, String::new()));
        }
    }
    draft_store::put_all(gone, cx);
}

/// The box texts of stored chats that changed: those with words, and those now empty. When a chat
/// is new here and another text was saved for it, that one is offered next to the box.
fn changed_boxes(cx: &mut App) -> (Vec<(String, String)>, Vec<String>) {
    let now: HashMap<u64, (String, String)> = {
        let tabs = &cx.global::<Pcg>().0.tabs;
        let stored = tabs.iter().filter(|t| !t.chat.stored.is_empty());
        stored
            .filter_map(|t| {
                Some((
                    t.view_id,
                    (draft_store::tab_draft_key(t)?, t.box_text().into()),
                ))
            })
            .collect()
    };
    let old = std::mem::replace(&mut cx.global_mut::<Unsent>().boxes, now.clone());
    let (mut full, mut empty, mut other) = (Vec::new(), Vec::new(), Vec::new());
    for (view, (key, text)) in now {
        let before = old.get(&view).filter(|(k, _)| *k == key);
        if before.is_some_and(|(_, t)| *t == text) {
            continue;
        }
        if !text.trim().is_empty() {
            let old = before.is_none().then(|| draft_store::saved(&key, cx));
            other.extend(
                old.flatten()
                    .filter(|old| !text.contains(old.trim()))
                    .map(|old| (view, old)),
            );
            full.push((key, text));
        } else if before.is_some() {
            empty.push(key);
        }
    }
    if !other.is_empty() {
        cx.update_global::<Pcg, _>(|g, _| {
            let texts = other.into_iter();
            texts.for_each(|(view, text)| g.0.offer_back(view, text));
        });
    }
    (full, empty)
}

/// Flush the same ordered queue as a normal quit, before the helper is authorized.
pub(crate) fn save_for_restart(cx: &mut App) -> bool {
    if !is_active(cx)
        && cx.try_global::<Pcg>().is_some_and(|c| {
            !c.0.unsent().is_empty()
                || c.0
                    .tabs
                    .iter()
                    .any(|t| !t.draft.is_empty() || !t.queue.entries.is_empty())
        })
    {
        return false;
    }
    save(cx);
    finish_writes(cx);
    draft_store::restart_saved(cx)
        && cx
            .try_global::<Unsent>()
            .is_none_or(|s| !s.failed.load(Ordering::Acquire))
}

pub(crate) fn save(cx: &mut App) {
    if !cx.has_global::<Unsent>() || !cx.has_global::<Pcg>() {
        return;
    }
    forget_signed_out(cx);
    drop_landed(cx);
    // Whatever moves is written in its new place first and removed from the old one after.
    let (full, empty) = changed_boxes(cx);
    draft_store::put_all(full, cx);
    let now = write_new(cx);
    draft_store::put_all(empty.into_iter().map(|k| (k, String::new())).collect(), cx);
    let state = cx.global_mut::<Unsent>();
    let gone: Vec<SavedMessage> = {
        let ids = state.written.keys().filter(|id| !now.contains_key(*id));
        let ids: Vec<String> = ids.cloned().collect();
        ids.iter()
            .filter_map(|id| state.written.remove(id))
            .collect()
    };
    if gone.is_empty() {
        return;
    }
    let journal = state.journal.clone();
    write_in_order(
        move || {
            for message in &gone {
                // A copy that stays goes away once its chat is opened after the next start.
                _ = journal.remove(message);
            }
        },
        cx,
    );
}

/// Writes what is new or changed and returns all messages unsent now.
fn write_new(cx: &mut App) -> HashMap<String, SavedMessage> {
    if cx.global::<Pcg>().0.needs_draft_keys() {
        cx.update_global::<Pcg, _>(|g, _| g.0.give_draft_keys());
    }
    let client = &cx.global::<Pcg>().0;
    let (rev, messages) = (client.unsent_rev(), client.unsent());
    let state = cx.global_mut::<Unsent>();
    state.rev = rev;
    if state.failed.swap(false, Ordering::AcqRel) {
        state.written.clear();
    }
    let now: HashMap<String, SavedMessage> =
        messages.into_iter().map(|m| (m.id.clone(), m)).collect();
    let changed = now
        .iter()
        .filter(|(id, m)| state.written.get(*id) != Some(m));
    let new: Vec<SavedMessage> = changed.map(|(_, m)| m.clone()).collect();
    if new.is_empty() {
        return now;
    }
    for message in &new {
        state.written.insert(message.id.clone(), message.clone());
    }
    let (journal, failed) = (state.journal.clone(), state.failed.clone());
    write_in_order(
        move || {
            for message in &new {
                if journal.write(message).is_err() {
                    failed.store(true, Ordering::Release);
                }
            }
        },
        cx,
    );
    now
}

#[cfg(test)]
#[path = "unsent_glue_tests.rs"]
mod tests;
