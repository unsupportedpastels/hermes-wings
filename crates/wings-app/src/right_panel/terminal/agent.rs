//! Read-only tabs that show what the agent's background processes print.
//!
//! The output is collected with the chat, so a tab opened later starts with what it missed. A
//! process gets its tab once: closing it is final until the user opens it from the chat, and
//! never touches the process.

use std::collections::HashSet;

use gpui::{BorrowAppContext, Window};
use wings_protocol::core::chat::agent_output::{Position, Unread};
use wings_protocol::core::{Client, Phase, Tab as ChatTab};

use super::super::{Cx, Tool, Ws, open, state};
use super::{Source, close};
use crate::globals::ProtocolClientGlobal;
use crate::workspace::draft_store::displayed_view_id;

/// Processes that already had a tab.
#[derive(Default)]
pub(super) struct Surfaced(HashSet<String>);

/// A background process of an open chat.
struct Process {
    id: String,
    title: String,
    /// Its chat and that chat's agent.
    chat: (String, String),
}

/// The name a chat's terminals are filed under.
pub(super) fn chat_id(tab: &ChatTab) -> &str {
    if tab.chat.stored.is_empty() {
        &tab.chat.id
    } else {
        &tab.chat.stored
    }
}

/// Asks for the shown chat's processes when something said they changed.
fn refresh_list(client: &mut Client, view: Option<u64>) {
    let shown = |t: &&mut ChatTab| Some(t.view_id) == view;
    let Some(tab) = client.tabs.iter_mut().find(shown) else {
        return;
    };
    let view = tab.view_id;
    if !tab.chat.process_refresh_needed || tab.chat.id.is_empty() {
        return;
    }
    let Some(at) = client.tabs.iter().position(|t| t.view_id == view) else {
        return;
    };
    if client.phase_for(&client.tabs[at]) == Phase::Online {
        client.tabs[at].chat.process_refresh_needed = false;
        client.refresh_background_processes(view);
    }
}

/// Takes in listed output and returns every process.
fn collect(client: &mut Client) -> Vec<Process> {
    let mut found = Vec::new();
    for tab in &mut client.tabs {
        let chat = (chat_id(tab).to_owned(), tab.profile.clone());
        let (stack, output) = (&tab.chat.status_stack, &mut tab.chat.agent_output);
        for item in &stack.background {
            if item.id.is_empty() || stack.dismissed_background.contains(&item.id) {
                continue;
            }
            let text = item.output.as_deref().unwrap_or_default();
            if output.needs_sync(&item.id, text) {
                output.sync(&item.id, &item.title, text);
            }
            found.push(Process {
                id: item.id.clone(),
                title: item.title.clone(),
                chat: chat.clone(),
            });
        }
    }
    found
}

/// The processes whose tabs the agent closed.
fn take_closed(client: &mut Client) -> Vec<String> {
    let asked = |t: &&mut ChatTab| t.chat.agent_output.has_closed();
    let tabs = client.tabs.iter_mut().filter(asked);
    tabs.flat_map(|t| t.chat.agent_output.take_closed())
        .collect()
}

fn unread(client: &Client, id: &str, seen: Position) -> Option<Unread> {
    let mut tabs = client.tabs.iter();
    tabs.find_map(|t| t.chat.agent_output.unread(id, seen))
}

/// Brings the tabs up to date with the agent's processes. Runs for every frame Terminal is shown.
pub(super) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let view = displayed_view_id(ws);
    let (found, closed) = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        refresh_list(&mut g.0, view);
        (collect(&mut g.0), take_closed(&mut g.0))
    });
    for process in found {
        if state(ws).terminal.surfaced.0.insert(process.id.clone()) {
            add(ws, process, window, cx);
        }
    }
    for id in closed {
        let Some(tab) = tab_of(ws, &id) else {
            continue;
        };
        close(ws, tab, window, cx);
    }
    let client = &cx.global::<ProtocolClientGlobal>().0;
    let mut news = Vec::new();
    for tab in &mut state(ws).terminal.tabs {
        if let Source::Agent { process, seen } = &mut tab.source
            && let Some(more) = unread(client, process, *seen)
        {
            *seen = more.position;
            news.push((tab.pane.clone(), more));
        }
    }
    for (pane, more) in news {
        pane.update(cx, |pane, cx| pane.show(&more, cx));
    }
}

fn tab_of(ws: &mut Ws, id: &str) -> Option<u64> {
    let shows = |source: &Source| matches!(source, Source::Agent { process, .. } if process == id);
    let mut tabs = state(ws).terminal.tabs.iter();
    tabs.find(|t| shows(&t.source)).map(|t| t.id)
}

fn add(ws: &mut Ws, process: Process, window: &mut Window, cx: &mut Cx<'_>) -> u64 {
    let source = Source::Agent {
        process: process.id,
        seen: Position::default(),
    };
    let name = Some(process.title).filter(|t| !t.trim().is_empty());
    super::add_tab(ws, source, process.chat, name, None, window, cx)
}

/// Shows a process's tab because the user picked it in the chat, making it again when it was
/// closed before.
pub(crate) fn open_process(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) {
    if !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let found = cx.update_global::<ProtocolClientGlobal, _>(|g, _| collect(&mut g.0));
    let Some(process) = found.into_iter().find(|p| p.id == id) else {
        return;
    };
    state(ws).terminal.surfaced.0.insert(process.id.clone());
    let tab = match tab_of(ws, id) {
        Some(tab) => tab,
        None => add(ws, process, window, cx),
    };
    state(ws).terminal.bring_forward(tab);
    open(ws, Tool::Terminal, window, cx);
}
