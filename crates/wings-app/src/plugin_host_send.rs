//! `composer.middleware`: plugins may rewrite or cancel a message before it is sent.
//!
//! The protocol client holds each message (`wings_protocol::core::send_gate`); this module tells
//! it whether handlers exist, passes its questions to the document and brings the answers back.
//! There is no time limit, as on Desktop. A message whose document goes away is never sent: it
//! returns to the user.

use gpui::{App, BorrowAppContext};
use serde_json::{Value, json};
use wings_protocol::core::send_gate::{Answer, Ask, Passed, SendGate};

use super::{PluginHost, get, with};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::live_pump::sync_for_window;
use crate::workspace::WingsWorkspace;

/// The grace period is for discovery only, never a deadline for a handler.
#[derive(Default)]
pub(super) struct Delay {
    pub(super) possible: Option<String>,
    timer: Option<gpui::Task<()>>,
    slow: bool,
    cleared_page: Option<u64>,
}

fn track(waiting: bool, cx: &mut App) {
    if get(cx).is_none_or(|h| h.delay.timer.is_some() == waiting) {
        return;
    }
    let timer = waiting.then(|| {
        let after = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(3));
        cx.spawn(async move |cx| {
            after.await;
            cx.update(|cx| {
                with(cx, |host| {
                    host.delay.slow = true;
                    host.delay.cleared_page = host.running.as_ref().map(|run| run.id);
                });
                pump(cx);
            });
        })
    });
    with(cx, |h| {
        h.delay.timer = timer;
        h.delay.slow = false;
    });
}

fn waiting_for(host: &PluginHost) -> Option<String> {
    if !host.delay.slow {
        return None;
    }
    let name = super::known::missing_guard(host)
        .or_else(|| host.contributions.middleware_by.first().map(String::as_str))
        .or(host.delay.possible.as_deref())
        .unwrap_or_default();
    Some(name.chars().filter(|c| !c.is_control()).take(32).collect())
}

/// What is known about handlers right now.
pub(super) fn gate(host: &PluginHost) -> SendGate {
    let missing = super::known::missing_guard(host).is_some();
    if host.gave_up {
        // Better no message than one a plugin was meant to see first.
        return match host.had_middleware {
            Some(false) if !missing => SendGate::Open,
            _ => SendGate::Shut,
        };
    }
    match &host.running {
        _ if host.checking || host.waiting => SendGate::Wait,
        Some(running) if !running.ready => {
            if (host.delay.slow || host.delay.cleared_page == Some(running.id))
                && host.guards.is_empty()
                && host.had_middleware != Some(true)
                && host.contributions.middleware == 0
                && host.delay.possible.is_none()
            {
                SendGate::Open
            } else {
                SendGate::Wait
            }
        }
        // It should run but does not, for instance after a failed load.
        Some(_) if missing => SendGate::Wait,
        None if missing && host.unavailable => SendGate::Shut,
        Some(_) if host.contributions.middleware > 0 => SendGate::Ask,
        _ => SendGate::Open,
    }
}

/// Follows every change of the client, whichever window or chat caused it.
pub(super) fn observe(cx: &mut App) {
    if !with(cx, |host| std::mem::replace(&mut host.observing, true)) {
        cx.observe_global::<Pcg>(pump).detach();
    }
}

/// Brings the client's gate in line with the host, and asks the document what is new.
pub(super) fn pump(cx: &mut App) {
    track(
        cx.try_global::<Pcg>().is_some_and(|g| g.0.has_waiting()),
        cx,
    );
    let (Some(host), Some(client)) = (get(cx), cx.try_global::<Pcg>()) else {
        return;
    };
    let gate = gate(host);
    let reason = waiting_for(host);
    if client.0.send_gate() == gate && client.0.waiting_for_plugin == reason && !client.0.has_asks()
    {
        return;
    }
    // With nothing waiting, a change of the gate changes nothing on screen.
    let waiting = client.0.has_waiting();
    let asks = cx.update_global::<Pcg, _>(|g, _| {
        g.0.waiting_for_plugin = reason;
        g.0.set_send_gate(gate);
        g.0.take_asks()
    });
    with(cx, |host| {
        for ask in &asks {
            host.post("middleware", &question(ask));
        }
    });
    if waiting {
        show(cx);
    }
}

fn question(ask: &Ask) -> Value {
    let mut draft = json!({ "text": ask.text });
    if !ask.files.is_empty() {
        let file = |f: &wings_protocol::core::send_gate::AskFile| json!({ "id": f.id.to_string(), "kind": f.kind, "label": f.name });
        draft["attachments"] = ask.files.iter().map(file).collect();
    }
    json!({ "seq": ask.seq, "draft": draft })
}

/// Desktop's `agentOnlyNote`: what follows the user's own words in the agent's copy.
fn split_note(text: String, user_text: Option<String>) -> (String, String) {
    match user_text {
        Some(typed) if text.len() > typed.len() && text.starts_with(&typed) => {
            let note = text[typed.len()..].to_owned();
            (typed, note)
        }
        _ => (text, String::new()),
    }
}

fn parse(p: &Value) -> Answer {
    let draft = &p["draft"];
    // Anything that is not a draft cancels, as on Desktop.
    let Some(text) = draft["text"].as_str().filter(|_| p["cancelled"] != true) else {
        return Answer::Cancel;
    };
    let user_text = draft["userText"].as_str().map(str::to_owned);
    let (text, note) = split_note(text.to_owned(), user_text);
    let id = |v: &Value| v.as_str()?.parse().ok();
    let files = draft["attachments"].as_array();
    let files = files.map(|list| list.iter().filter_map(id).collect());
    Answer::Send(Passed { text, note, files })
}

/// The document finished the chain for one message.
pub(super) fn answered(p: &Value, cx: &mut App) {
    let Some(seq) = p["seq"].as_u64() else { return };
    let answer = parse(p);
    if cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| g.0.answer_ask(seq, answer));
        show(cx);
        super::rest::try_renew(cx);
    }
}

/// The document is gone, and with it every handler that was still working.
pub(super) fn lost(cx: &mut App) {
    if cx.try_global::<Pcg>().is_some_and(|g| g.0.has_waiting()) {
        cx.update_global::<Pcg, _>(|g, _| g.0.lose_plugins());
        show(cx);
    }
}

/// Shows the client's current state in every window.
fn show(cx: &mut App) {
    // The caller may be inside an update of one of them.
    cx.defer(|cx| {
        let windows = cx.windows().into_iter();
        for window in windows.filter_map(|w| w.downcast::<WingsWorkspace>()) {
            let _ = window.update(cx, |ws, window, cx| {
                sync_for_window(ws, window, cx, false);
                cx.notify();
            });
        }
    });
}

#[cfg(test)]
#[path = "plugin_host_send_tests.rs"]
pub(super) mod tests;
