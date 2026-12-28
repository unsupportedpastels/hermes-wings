//! Connects message reactions in the transcript to `message.react` and `message.reaction`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{App, BorrowAppContext, Context, Global, WindowHandle};
use wings_protocol::core::Client;
use wings_protocol::core::chat::Row;
use wings_protocol::core::reactions::{
    MessageReactions, ReactionEvent, ReactionRow, ReactionScope, ReactionStore, parse_react_result,
};
use wings_shell::model::ToastTone;
use wings_transcript::model::TranscriptMessage;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

/// Reactions shared by every window on the client, with the last known feature switch.
#[derive(Default)]
struct Reactions {
    store: ReactionStore,
    enabled: bool,
}

/// What the reactions of a transcript were last written from.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Written {
    source: Source,
    messages: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct Source {
    view: u64,
    scope: Option<ReactionScope>,
    generation: u64,
    /// None only when every possible row would receive default reactions.
    rows: Option<u64>,
    busy: bool,
    enabled: bool,
    changes: u64,
}

impl Global for Reactions {}

/// Everything about `rows` that decides which of them can be reacted to.
fn identity(rows: &[Row]) -> u64 {
    wings_ui::work::count(|w| w.reaction_rows_hashed += rows.len() as u64);
    let mut hasher = DefaultHasher::new();
    for row in rows {
        (row.key, row.role, row.durable_id, row.streaming).hash(&mut hasher);
    }
    hasher.finish()
}

fn row_key(message_id: &str) -> Option<u64> {
    message_id.strip_prefix("row-")?.parse().ok()
}

fn displayed_rows<'a>(
    page: Option<&'a crate::workspace::workspace_scroll::timeline_glue::display::Display>,
    client: &Client,
    view: u64,
) -> Option<(ReactionScope, Cow<'a, [ReactionRow]>)> {
    if let Some(page) = page {
        let (scope, rows) = page.reactions(view)?;
        return Some((scope.clone(), Cow::Borrowed(rows)));
    }
    let (scope, rows) = client.reaction_rows(view)?;
    Some((scope, Cow::Owned(rows)))
}

fn notify_live_workspaces(cx: &mut App) {
    let handles: Vec<WindowHandle<WingsWorkspace>> = cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<WingsWorkspace>())
        .collect();
    for handle in handles {
        let _ = handle.update(cx, |ws, _, cx| {
            if ws.is_live_mode() {
                cx.notify();
            }
        });
    }
}

impl WingsWorkspace {
    /// Applies queued reaction events, then writes each transcript message's reactions
    /// through `set`, which says whether that changed anything. Runs on render, so a pick only needs `cx.notify()` to appear.
    pub fn sync_reactions(
        &mut self,
        drain: impl FnOnce(&Client) -> (bool, Vec<ReactionEvent>),
        set: impl Fn(&mut TranscriptMessage, MessageReactions) -> bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return;
        }
        // Read-only: updating the client global on render would notify its observers.
        let (enabled, events) = drain(&cx.global::<Pcg>().0);
        let state = cx.default_global::<Reactions>();
        state.enabled = enabled;
        for event in events {
            state.store.apply_event(event);
        }
        let displayed = displayed_view_id(self);
        let (client, state) = (&cx.global::<Pcg>().0, cx.global::<Reactions>());
        let tab = displayed_tab(client, displayed);
        // Each detached page has its own messages revision and immutable
        // reaction targets. Live token updates cannot change those targets.
        let page = self.live.project_cache.finished.display.as_deref();
        // A peer can drain our events without displaying this chat. Read the
        // displayed scope's revision after the drain, not the foreground slot's.
        let source = tab.map(|tab| {
            let scope = client.reaction_scope(tab);
            let changes = scope.as_ref().map_or(0, |s| state.store.revision(s));
            Source {
                view: tab.view_id,
                scope,
                generation: self.live.connection_generation,
                rows: (enabled || changes != 0).then(|| {
                    if page.is_some() {
                        0
                    } else {
                        identity(tab.rows())
                    }
                }),
                busy: tab.chat.busy,
                enabled,
                changes,
            }
        });
        let messages = &mut self.workspace.transcript.messages;
        if let (Some(last), Some(now)) = (&mut self.live.reactions_written, &source)
            && last.source == *now
        {
            let Some(from) = messages.changed_since(last.messages) else {
                return;
            };
            // A new tail can carry decorations. Check it; a larger edit or lost edit
            // history takes the full path, as does any scope that might have chips.
            if now.rows.is_none()
                && from > 0
                && let Some([tail]) = messages.get(from..)
                && tail.reactions == MessageReactions::default()
            {
                last.messages = messages.revision();
                return;
            }
        }
        let rows = tab
            .and_then(|tab| displayed_rows(page, client, tab.view_id))
            .inspect(|(_, rows)| {
                wings_ui::work::count(|w| w.reaction_candidates += rows.len() as u64);
            })
            .filter(|(scope, _)| state.enabled || state.store.has_scope(scope));
        let mut by_key: HashMap<u64, MessageReactions> = HashMap::new();
        if let Some((scope, rows)) = rows {
            by_key.extend(rows.iter().map(|row| {
                let reactions = MessageReactions {
                    enabled: state.enabled && state.store.target(&scope, row).is_some(),
                    chips: state.store.chips(&scope, row),
                };
                (row.key, reactions)
            }));
        }
        messages.update(|messages| {
            wings_ui::work::count(|w| w.reaction_setters += messages.len() as u64);
            let mut first = None;
            for (row, msg) in messages.iter_mut().enumerate() {
                let reactions = row_key(&msg.id).and_then(|key| by_key.remove(&key));
                if set(msg, reactions.unwrap_or_default()) {
                    first.get_or_insert(row);
                }
            }
            first
        });
        self.live.reactions_written = source.map(|source| Written {
            source,
            messages: messages.revision(),
        });
    }

    /// Toggles the user's `emoji` on a transcript message: paints it at once, sends
    /// `message.react`, and restores the confirmed reaction with a toast on failure.
    pub fn react_to_message(&mut self, message_id: &str, emoji: &str, cx: &mut Context<Self>) {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return;
        }
        let displayed = displayed_view_id(self);
        let client = &cx.global::<Pcg>().0;
        let found = displayed_tab(client, displayed).and_then(|tab| {
            let key = row_key(message_id)?;
            let page = self.live.project_cache.finished.display.as_deref();
            let (scope, rows) = displayed_rows(page, client, tab.view_id)?;
            let row = rows.iter().find(|r| r.key == key)?;
            Some((tab.view_id, scope, *row))
        });
        let Some((view_id, scope, row)) = found else {
            return;
        };
        let reactions = cx.default_global::<Reactions>();
        let store = &mut reactions.store;
        let Some(write) = store.begin(&scope, row, emoji) else {
            return;
        };
        let reply = cx.update_global::<Pcg, _>(|g, _| g.0.send_reaction(view_id, &write));
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let result = match reply.recv().await {
                Ok(Ok(v)) => parse_react_result(&v).ok_or(None),
                Ok(Err(message)) => Err(Some(message)),
                Err(_) => Err(None),
            };
            let failure = result.as_ref().err().cloned();
            let settled = result.ok();
            cx.update(|cx| {
                let reactions = cx.default_global::<Reactions>();
                reactions.store.settle(&write.ticket, settled);
                if let Some(message) = failure {
                    let _ = weak.update(cx, |this, cx| {
                        let detail = message.and_then(|m| this.sanitize_toast_err(&m, cx));
                        this.push_toast("Could not react", detail, ToastTone::Warning);
                        cx.notify();
                    });
                }
                notify_live_workspaces(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui::{BorrowAppContext, Context, TestAppContext, WindowHandle};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::Client;
    use wings_protocol::core::reactions::{MessageReactions, ReactionInbox};

    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace::draft_store::displayed_view_id;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

    type Win = WindowHandle<WingsWorkspace>;

    fn next_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> Option<(u64, Value)> {
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd
                && method == want
            {
                return Some((id, params));
            }
        }
        None
    }

    fn open(cx: &mut TestAppContext, mode: ConnectionMode) -> (Win, UnboundedReceiver<Command>) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "wss://example.test/api/ws".into(),
            token: "synthetic-tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        client.open_session_in_place("s1");
        let (id, _) = next_rpc(&mut rx, "session.resume").expect("session.resume");
        let result = Ok(json!({
            "session_id": "s1", "stored_session_id": "s1", "messages": [
                {"role": "user", "text": "Hi", "row_id": 42},
                {"role": "assistant", "text": "Hello", "row_id": 43},
            ],
        }));
        client.event(Event::Result { id, result });
        while rx.try_recv().is_ok() {}
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|_, cx| {
            let mut ws = WingsWorkspace::from_loaded(LoadedWorkspace::empty(None), mode, opts, cx);
            ws.project_client_now(cx);
            ws
        });
        (win, rx)
    }

    /// Renders each message's reactions as `<enabled>:<emoji><mine>...`.
    fn sync(
        ws: &mut WingsWorkspace,
        inbox: ReactionInbox,
        cx: &mut Context<WingsWorkspace>,
    ) -> Vec<String> {
        let seen = RefCell::new(Vec::new());
        let set = |_: &mut _, r: MessageReactions| {
            let chips = r.chips.iter().map(|c| format!("{}{}", c.emoji, c.mine));
            let chips = chips.collect::<String>();
            seen.borrow_mut().push(format!("{}:{chips}", r.enabled));
            false
        };
        ws.sync_reactions(|_| inbox.take(), set, cx);
        seen.into_inner()
    }

    fn on() -> ReactionInbox {
        let mut inbox = ReactionInbox::default();
        inbox.set_enabled(&json!({"message_reactions": true}));
        inbox
    }

    #[gpui::test]
    fn pick_sends_message_react_and_settles_or_rolls_back(cx: &mut TestAppContext) {
        let (win, mut rx) = open(cx, ConnectionMode::Connected);
        let id = win
            .update(cx, |ws, _, cx| {
                assert_eq!(sync(ws, on(), cx), ["true:", "true:"]);
                let id = ws.workspace.transcript.messages[1].id.clone();
                ws.react_to_message(&id, "👍", cx);
                assert_eq!(sync(ws, on(), cx), ["true:", "true:👍true"]);
                ws.react_to_message("missing", "👍", cx);
                ws.react_to_message(&id, " ", cx);
                id
            })
            .unwrap();
        let (rpc, params) = next_rpc(&mut rx, "message.react").expect("message.react");
        assert_eq!(
            params,
            json!({"session_id": "s1", "row_id": 43, "emoji": "👍", "author": "user",
                "profile": "default"})
        );
        assert!(next_rpc(&mut rx, "message.react").is_none());
        let answer = |cx: &mut TestAppContext, id, result| {
            cx.update(|cx| {
                cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
            });
            cx.run_until_parked();
        };
        let ok = json!({"row_id": 43, "reactions": [
            {"emoji": "👍", "author": "user"}, {"emoji": "😂", "author": "agent"},
        ]});
        answer(cx, rpc, Ok(ok));
        win.update(cx, |ws, _, cx| {
            assert_eq!(sync(ws, on(), cx), ["true:", "true:👍true😂false"]);
            assert!(ws.shell.toasts.is_empty());
            // Picking the same reaction retracts it with an explicit null.
            ws.react_to_message(&id, "👍", cx);
            assert_eq!(sync(ws, on(), cx), ["true:", "true:😂false"]);
        })
        .unwrap();
        let (rpc, params) = next_rpc(&mut rx, "message.react").expect("retract");
        assert_eq!(params["emoji"], Value::Null);
        answer(cx, rpc, Err("message not found".into()));
        win.update(cx, |ws, _, cx| {
            assert_eq!(sync(ws, on(), cx), ["true:", "true:👍true😂false"]);
            assert_eq!(ws.shell.toasts.len(), 1);
            assert_eq!(ws.shell.toasts[0].title, "Could not react");
        })
        .unwrap();
    }

    #[gpui::test]
    fn pushed_reactions_show_even_while_reacting_is_off(cx: &mut TestAppContext) {
        let (win, _rx) = open(cx, ConnectionMode::Connected);
        win.update(cx, |ws, _, cx| {
            let push = json!({"type": "message.reaction", "session_id": "s1", "payload": {
                "row_id": 42, "role": "user",
                "reactions": [{"emoji": "❤️", "author": "agent"}],
            }});
            let mut inbox = ReactionInbox::default();
            inbox.extend(cx.global::<Pcg>().0.reaction_event("event", &push));
            assert_eq!(sync(ws, inbox, cx), ["false:❤️false", "false:"]);
        })
        .unwrap();
    }

    /// Compare the actual message list to another pass that cannot hit the cache.
    fn check_decorations(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>, step: &str) {
        let render = |ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>| {
            ws.sync_reactions(
                |c| c.reactions.take(),
                |m, next| {
                    let changed = m.reactions != next;
                    m.reactions = next;
                    changed
                },
                cx,
            );
        };
        render(ws, cx);
        let got = ws.workspace.transcript.messages.clone();
        ws.live.reactions_written = None;
        render(ws, cx);
        assert_eq!(got, ws.workspace.transcript.messages, "{step}");
    }

    #[gpui::test]
    fn renderfast_clears_imports_and_keeps_stored_chips_in_their_scope(cx: &mut TestAppContext) {
        let (win, mut rx) = open(cx, ConnectionMode::Connected);
        win.update(cx, |ws, _, cx| {
            check_decorations(ws, cx, "initial");
            // Even a tail-only edit can import a decoration from another projection.
            ws.workspace.transcript.messages.edit_from(1)[1]
                .reactions
                .enabled = true;
            check_decorations(ws, cx, "imported tail");
            assert!(!ws.workspace.transcript.messages[1].reactions.enabled);
            cx.global_mut::<Pcg>().0.reactions.enabled = true;
            check_decorations(ws, cx, "on");
            assert!(
                ws.workspace
                    .transcript
                    .messages
                    .iter()
                    .all(|m| m.reactions.enabled)
            );
            cx.global_mut::<Pcg>().0.reactions.enabled = false;
            check_decorations(ws, cx, "off");
            assert!(
                ws.workspace
                    .transcript
                    .messages
                    .iter()
                    .all(|m| !m.reactions.enabled)
            );

            let c = &mut cx.global_mut::<Pcg>().0;
            let page = json!({"messages":[{"id":43,"display_metadata":{
                "reactions":[{"emoji":"😂","author":"agent"}]
            }}]});
            let events = c.history_reactions(c.tabs[0].view_id, &page);
            assert_eq!(events.len(), 1);
            c.reactions.extend(events);
            check_decorations(ws, cx, "stored while off");
            let chip = |ws: &WingsWorkspace, index: usize| {
                let r = &ws.workspace.transcript.messages[index].reactions;
                assert!(!r.enabled);
                r.chips.first().map(|c| c.emoji.clone())
            };
            assert_eq!(chip(ws, 1).as_deref(), Some("😂"));
            cx.global_mut::<Pcg>().0.tabs[0].profile = "other".into();
            check_decorations(ws, cx, "same IDs, different profile");
            assert_eq!(chip(ws, 1), None);
            cx.global_mut::<Pcg>().0.tabs[0].profile = "default".into();
            check_decorations(ws, cx, "return");
            assert_eq!(chip(ws, 1).as_deref(), Some("😂"));
            // No revision change: these are raw identity edits, not message edits.
            cx.global_mut::<Pcg>().0.tabs[0].chat.rows[1].durable_id = None;
            check_decorations(ws, cx, "replaced");
            assert_eq!(chip(ws, 1), None);
            cx.global_mut::<Pcg>().0.tabs[0].chat.rows[1].durable_id = Some(43);
            check_decorations(ws, cx, "learned");
            assert_eq!(chip(ws, 1).as_deref(), Some("😂"));
            let chat = &mut cx.global_mut::<Pcg>().0.tabs[0].chat;
            let i = chat.push("user", "Earlier".into());
            chat.rows[i].durable_id = Some(41);
            chat.rows.rotate_right(1);
            ws.project_client_now(cx);
            check_decorations(ws, cx, "prepend");
            assert_eq!(chip(ws, 2).as_deref(), Some("😂"));
            cx.global_mut::<Pcg>().0.tabs[0].chat.id = "s2".into();
            check_decorations(ws, cx, "same IDs, different session");
            assert_eq!(chip(ws, 2), None);
        })
        .unwrap();
        assert!(next_rpc(&mut rx, "message.react").is_none());
    }

    #[gpui::test]
    fn fixture_mode_never_sends(cx: &mut TestAppContext) {
        let (win, mut rx) = open(cx, ConnectionMode::Fixture);
        win.update(cx, |ws, _, cx| {
            ws.react_to_message("row-1", "👍", cx);
            assert!(sync(ws, on(), cx).is_empty());
        })
        .unwrap();
        assert!(next_rpc(&mut rx, "message.react").is_none());
    }

    #[gpui::test]
    fn pinned_window_reads_and_reacts_to_displayed_tab(cx: &mut TestAppContext) {
        let (win_a, mut rx) = open(cx, ConnectionMode::Connected);
        let (a_view, b_view) = cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let a_view = g.0.tabs[0].view_id;
                assert!(g.0.open_session_in_new_tab("default", "s2"));
                let (id, _) = next_rpc(&mut rx, "session.resume").unwrap();
                let result = Ok(json!({
                    "session_id": "s2", "stored_session_id": "s2", "messages": [
                        {"role": "user", "text": "B1", "row_id": 201},
                        {"role": "assistant", "text": "B2", "row_id": 202},
                    ],
                }));
                g.0.event(Event::Result { id, result });
                while rx.try_recv().is_ok() {}
                (a_view, g.0.tabs[g.0.selected].view_id)
            })
        });
        let win_b = cx.add_window(|_, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            );
            ws.project_client_now(cx);
            ws.live_draft = Some((ws.live.connection_generation, b_view, String::new()));
            ws.live.multi_window_pinned = true;
            ws
        });
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0));

        let b_id = win_b
            .update(cx, |ws, _, cx| {
                assert_eq!(displayed_view_id(ws), Some(b_view));
                let mut inbox = on();
                for (sid, row_id, role, emoji) in
                    [("s1", 42, "user", "❤️"), ("s2", 202, "assistant", "😂")]
                {
                    let ev = json!({"type": "message.reaction", "session_id": sid, "payload": {
                        "row_id": row_id, "role": role,
                        "reactions": [{"emoji": emoji, "author": "agent"}],
                    }});
                    inbox.extend(cx.global::<Pcg>().0.reaction_event("event", &ev));
                }
                assert_eq!(sync(ws, inbox, cx), ["true:", "true:😂false"]);
                let id = ws.workspace.transcript.messages[1].id.clone();
                ws.react_to_message(&id, "👍", cx);
                assert_eq!(sync(ws, on(), cx), ["true:", "true:👍true😂false"]);
                id
            })
            .unwrap();
        assert!(b_id.starts_with("row-"));
        let (_, params) = next_rpc(&mut rx, "message.react").unwrap();
        assert_eq!(
            params,
            json!({"session_id": "s2", "row_id": 202, "emoji": "👍", "author": "user",
                "profile": "default"})
        );
        cx.update(|cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.selected, 0);
            assert_eq!(c.tabs[c.selected].view_id, a_view);
        });
        win_a
            .update(cx, |ws, _, cx| {
                assert_eq!(sync(ws, on(), cx), ["true:❤️false", "true:"]);
            })
            .unwrap();
    }

    #[gpui::test]
    fn closing_origin_window_settles_pending_and_notifies_survivor(cx: &mut TestAppContext) {
        let (win_1, mut rx) = open(cx, ConnectionMode::Connected);
        let id = win_1
            .update(cx, |ws, _, cx| {
                let mut inbox = on();
                let seed = json!({"type": "message.reaction", "session_id": "s1", "payload": {
                    "row_id": 43, "role": "assistant",
                    "reactions": [
                        {"emoji": "❤️", "author": "user"},
                        {"emoji": "😂", "author": "agent"},
                    ],
                }});
                inbox.extend(cx.global::<Pcg>().0.reaction_event("event", &seed));
                assert_eq!(sync(ws, inbox, cx), ["true:", "true:❤️true😂false"]);
                ws.workspace.transcript.messages[1].id.clone()
            })
            .unwrap();
        let win_2 = cx.add_window(|_, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            );
            ws.project_client_now(cx);
            ws
        });
        let weak_1 = win_1
            .update(cx, |ws, _, cx| {
                ws.react_to_message(&id, "👍", cx);
                cx.weak_entity()
            })
            .unwrap();
        let (rpc, _) = next_rpc(&mut rx, "message.react").unwrap();
        let notifies = Rc::new(Cell::new(0usize));
        let notifies_cb = Rc::clone(&notifies);
        let _sub = win_2
            .update(cx, |ws, _, cx| {
                assert_eq!(sync(ws, on(), cx), ["true:", "true:👍true😂false"]);
                let entity = cx.entity();
                cx.observe(&entity, move |_, _, _| {
                    notifies_cb.set(notifies_cb.get() + 1)
                })
            })
            .unwrap();

        win_1.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        assert!(weak_1.upgrade().is_none());
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        notifies.set(0);

        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: rpc,
                    result: Err("boom".into()),
                });
            });
        });
        cx.run_until_parked();

        assert!(notifies.get() > 0);
        win_2
            .update(cx, |ws, _, cx| {
                assert_eq!(sync(ws, on(), cx), ["true:", "true:❤️true😂false"]);
                assert!(ws.shell.toasts.is_empty());
            })
            .unwrap();
    }

    #[gpui::test]
    fn sync_reactions_uses_real_client_display_prefs_on_connect(cx: &mut TestAppContext) {
        let run_case = |cx: &mut TestAppContext, enabled: bool| -> Vec<String> {
            install_test_guards();
            let (tx, mut rx) = unbounded_channel();
            let mut client = Client::new(tx);
            client.connect(Connection {
                url: "wss://example.test/api/ws".into(),
                token: "synthetic-tok".into(),
                profile: "default".into(),
                oauth: false,
            });
            client.event(Event::Connecting(String::new()));
            client.event(Event::Connected);
            let mut full_cfg = None;
            while let Ok(cmd) = rx.try_recv() {
                if let Command::Rpc { id, method, params } = cmd
                    && method == "config.get"
                    && params["key"] == "full"
                {
                    full_cfg = Some(id);
                }
            }
            let cfg_id = full_cfg.expect("config.get(full) on connect");
            client.open_session_in_place("s1");
            let (res_id, _) = next_rpc(&mut rx, "session.resume").expect("session.resume");
            client.event(Event::Result {
                id: res_id,
                result: Ok(json!({
                    "session_id": "s1", "stored_session_id": "s1", "messages": [
                        {"role": "user", "text": "Hi", "row_id": 42},
                        {"role": "assistant", "text": "Hello", "row_id": 43},
                    ],
                })),
            });
            let opts = RuntimeOptions::default();
            cx.update(|cx| {
                register_globals(cx, opts.clone(), None);
                cx.set_global(Pcg(client));
            });
            let win = cx.add_window(|_, cx| {
                let mut ws = WingsWorkspace::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Connected,
                    opts,
                    cx,
                );
                ws.project_client_now(cx);
                ws
            });
            cx.update(|cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(Event::Result {
                        id: cfg_id,
                        result: Ok(json!({"config": {"display": {"message_reactions": enabled}}})),
                    });
                });
            });
            win.update(cx, |ws, _, cx| {
                // An unchanged switch is not written again.
                ws.live.reactions_written = None;
                let seen = RefCell::new(Vec::new());
                ws.sync_reactions(
                    |c| c.reactions.take(),
                    |_, r| {
                        seen.borrow_mut().push(format!("{}", r.enabled));
                        false
                    },
                    cx,
                );
                seen.into_inner()
            })
            .unwrap()
        };
        assert_eq!(run_case(cx, true), ["true", "true"]);
        assert_eq!(run_case(cx, false), ["false", "false"]);
    }
}
