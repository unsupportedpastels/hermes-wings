//! Undo for a scheduled job that Hermes saved without asking (`tool/cron-undo.tsx`).
//!
//! Main reads the whole job list for each chat and again after a minute. Here only the one job is
//! read, once, when its line is first on screen; a click on Undo finds out the rest.
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, BorrowAppContext, Context, Global};
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::remote_owner;
use wings_transcript::saved_job::JobState;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace as Ws;

type Cx<'a> = Context<'a, Ws>;

/// A job of one chat on one machine. Chat and job ids survive copying an agent to another machine,
/// so the address is part of the name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    gateway: String,
    profile: String,
    chat: String,
    job: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    Read,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Done,
    /// The gateway's own "Job not found", never another 404.
    Gone,
    Failed,
}

type Send = Rc<dyn Fn(Ask, &Key, Option<HttpProxyClient>) -> async_channel::Receiver<Answer>>;

/// What every window knows about these jobs. A click outlives the chat it was made in.
#[derive(Default)]
struct JobUndo {
    states: HashMap<Key, JobState>,
    /// Stands in for the network in tests.
    send: Option<Send>,
}

impl Global for JobUndo {}

fn ask(ask: Ask, key: &Key, http: Option<HttpProxyClient>) -> async_channel::Receiver<Answer> {
    let (tx, rx) = async_channel::bounded(1);
    let key = key.clone();
    let _ = std::thread::Builder::new()
        .name("wings-job-undo".into())
        .spawn(move || {
            let chat = (ask == Ask::Remove).then_some(key.chat.as_str());
            let agent = remote_owner::wire_profile(&key.profile);
            let answer =
                http.map(|http| crate::live_rest::jobs::saved_job(&http, agent, &key.job, chat));
            let _ = tx.send_blocking(match answer {
                Some(Ok(true)) => Answer::Done,
                Some(Ok(false)) => Answer::Gone,
                Some(Err(_)) | None => Answer::Failed,
            });
        });
    rx
}

/// The same machine and port, whatever the scheme.
pub(crate) fn same_machine(a: &str, b: &str) -> bool {
    let place = |raw: &str| {
        let (scheme, rest) = raw.split_once("://")?;
        let host = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
        let port = host
            .rsplit_once(':')
            .is_some_and(|(_, port)| !port.ends_with(']'));
        let port = match scheme.to_ascii_lowercase().as_str() {
            _ if port => "",
            "https" | "wss" => ":443",
            _ => ":80",
        };
        Some(host + port)
    };
    a == b || place(a).is_some_and(|a| Some(a) == place(b))
}

/// The address of the machine that has the chats of `profile`.
pub(crate) fn machine_of(client: &Client, profile: &str) -> Option<String> {
    if remote_owner::is_remote(profile) {
        return remote_owner::account(profile).map(|a| a.url);
    }
    client.gateway_url().map(str::to_owned)
}

fn key(client: &Client, tab: &Tab, job: &str) -> Option<Key> {
    let chat = tab.chat.stored.clone();
    (!chat.is_empty()).then_some(Key {
        gateway: machine_of(client, &tab.profile)?,
        profile: tab.profile.clone(),
        chat,
        job: job.to_owned(),
    })
}

/// The states of the jobs in `tab`, for its messages.
pub(crate) fn states(client: &Client, tab: &Tab, cx: &App) -> HashMap<String, JobState> {
    let Some(known) = cx.try_global::<JobUndo>().filter(|k| !k.states.is_empty()) else {
        return HashMap::new();
    };
    let Some(chat) = key(client, tab, "") else {
        return HashMap::new();
    };
    let here =
        |k: &&Key| (&k.gateway, &k.profile, &k.chat) == (&chat.gateway, &chat.profile, &chat.chat);
    let keys = known.states.keys().filter(here);
    keys.map(|k| (k.job.clone(), known.states[k])).collect()
}

/// Reads each job of reply `id` that nobody asked about yet.
pub(crate) fn shown(ws: &mut Ws, id: &str, cx: &mut Cx<'_>) {
    let messages = &ws.workspace.transcript.messages;
    let jobs = messages.iter().find(|m| m.id == id).map(|m| &m.saved_jobs);
    let jobs = jobs.into_iter().flatten();
    let new = jobs.filter(|job| job.state == JobState::Unknown);
    let new: Vec<String> = new.map(|job| job.id.clone()).collect();
    for job in new {
        send(ws, Ask::Read, &job, cx);
    }
}

pub(crate) fn undo(ws: &mut Ws, job: &str, cx: &mut Cx<'_>) {
    send(ws, Ask::Remove, job, cx);
}

fn send(ws: &mut Ws, what: Ask, job: &str, cx: &mut Cx<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let client = &cx.global::<Pcg>().0;
    let Some(tab) = crate::prompt_glue::shown_tab(ws, client) else {
        return;
    };
    let Some(key) = key(client, tab, job).filter(|_| client.phase_for(tab) == Phase::Online) else {
        return;
    };
    let http = crate::remote_chats::client_of(ws, &key.profile);
    // A window that moved to another machine must not remove a job there.
    let astray = |http: &HttpProxyClient| !same_machine(&http.connection().url, &key.gateway);
    if http.as_ref().is_some_and(astray) {
        return;
    }
    let started = cx.update_default_global::<JobUndo, _>(|undo, _| {
        let now = undo.states.get(&key).copied().unwrap_or_default();
        let next = match (what, now) {
            (Ask::Read, JobState::Unknown) => JobState::Saved,
            (Ask::Remove, JobState::Unknown | JobState::Saved | JobState::Failed) => {
                JobState::Removing
            }
            _ => return None,
        };
        undo.states.insert(key.clone(), next);
        Some(undo.send.clone())
    });
    let Some(io) = started else {
        return;
    };
    let reply = match io {
        Some(io) => io(what, &key, http),
        None => ask(what, &key, http),
    };
    crate::prompt_glue::refresh(ws, cx);
    cx.spawn(async move |weak, cx| {
        let answer = reply.recv().await.unwrap_or(Answer::Failed);
        cx.update(|cx| settle(what, &key, answer, cx));
        // The other windows may show the same chat.
        let _ = weak.update(cx, |ws, cx| {
            if what == Ask::Remove && answer != Answer::Failed {
                ws.forget_routine(&key.profile, &key.job);
                cx.notify();
            }
        });
    })
    .detach();
}

fn settle(what: Ask, key: &Key, answer: Answer, cx: &mut App) {
    cx.update_default_global::<JobUndo, _>(|undo, _| {
        let now = undo.states.get(key).copied().unwrap_or_default();
        let next = match (what, answer) {
            (Ask::Remove, Answer::Failed) => JobState::Failed,
            // Already removed, or by a click whose answer was lost.
            (Ask::Remove, _) => JobState::Removed,
            // A read that comes after a click says nothing new.
            (Ask::Read, Answer::Gone) if now == JobState::Saved => JobState::Gone,
            (Ask::Read, _) => return,
        };
        undo.states.insert(key.clone(), next);
    });
    for window in cx.windows() {
        if let Some(window) = window.downcast::<Ws>() {
            let _ = window.update(cx, |ws, _, cx| crate::prompt_glue::refresh(ws, cx));
        }
    }
}

#[cfg(test)]
#[path = "job_undo_tests.rs"]
mod tests;
