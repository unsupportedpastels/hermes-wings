//! Request counts and list integrity while paging and searching against the mock gateway.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_sidebar::chat_list::{ChatListAction, LoadOlder};
use wings_sidebar::model::SidebarAction;

use super::{fetch_page, load_older_with_http, recheck_after_gap};
use crate::chat_search::{SEARCH_DEBOUNCE, run_palette_chat, sync_with_http};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::{
    CountingProxy, MockGateway, drain_rpcs, reply_rpcs, synth_runtime, wait_until,
};
use crate::live_client::sync::rest::apply_sessions_delta_with_http;
use crate::subagent_glue::tick_polls_at;
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

const LIST: &str = "/api/sessions";
const SEARCH: &str = "/api/sessions/search";
const FIRST_PAGE: usize = 64;

struct Rig {
    _gateway: MockGateway,
    /// Keeps the synthetic runtime's other channel ends open.
    _runtime: Box<dyn std::any::Any>,
    proxy: CountingProxy,
    http: HttpProxyClient,
    window: WindowHandle<WingsWorkspace>,
    commands: UnboundedReceiver<Command>,
}

const REMOVED: &str = "a chat removed after the request must stay away";

fn answer(c: &mut Client, rpcs: &[(u64, String, Value)], first_page: &Value) {
    for rpc in rpcs {
        let (id, method, params) = rpc;
        let result = match method.as_str() {
            "session.list" if params["scope"] == "stored" => first_page.clone(),
            "profiles.list" => {
                let names = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
                let rows = names.map(|n| {
                    json!({"name": format!("agent-{n}"), "is_default": n == "alpha",
                        "canonical_session": null, "worker_session": null, "last_session": null})
                });
                json!({"profiles": rows})
            }
            _ => {
                reply_rpcs(c, std::slice::from_ref(rpc), false);
                continue;
            }
        };
        c.event(Event::Result {
            id: *id,
            result: Ok(result),
        });
    }
}

/// A window online on a mock gateway whose first page holds [`FIRST_PAGE`] chats.
fn rig(cx: &mut gpui::TestAppContext, total: usize, agents: usize) -> (Rig, VisualTestContext) {
    install_test_guards();
    // The mock gateway answers from other threads.
    cx.executor().allow_parking();
    let gateway = MockGateway::spawn_with(total, agents);
    let proxy = CountingProxy::start(gateway.port);
    let conn = Connection {
        url: proxy.base_url.clone(),
        token: gateway.token.clone(),
        profile: "agent-alpha".into(),
        ..Default::default()
    };
    let http = HttpProxyClient::new(conn.clone()).unwrap();
    let (handle, mut commands, events, wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let first = fetch_page(&http, "agent-alpha", 0, false).unwrap().unwrap();
    let first = json!({"sessions": first.rows[..FIRST_PAGE.min(first.rows.len())]});
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.connect_connection(conn, w, cx);
            let _ = drain_rpcs(&mut commands);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Connecting("d".into()));
                let ready = json!({"type": "gateway.ready", "payload": {"change_events": true}});
                g.0.event(Event::Notification {
                    method: "event".into(),
                    params: ready,
                });
                g.0.event(Event::Connected);
            });
            for _ in 0..4 {
                ws.sync_from_client(w, cx);
                let rpcs = drain_rpcs(&mut commands);
                cx.update_global::<Pcg, _>(|g, _| answer(&mut g.0, &rpcs, &first));
            }
            ws.sync_from_client(w, cx);
        })
        .unwrap();
    vcx.run_until_parked();
    let rig = Rig {
        _gateway: gateway,
        _runtime: Box::new((events, wake)),
        proxy,
        http,
        window,
        commands,
    };
    (rig, vcx)
}

impl Rig {
    fn count(&self, path: &str) -> usize {
        self.proxy.snapshot().counts.get(path).copied().unwrap_or(0)
    }

    fn older(&self, vcx: &VisualTestContext) -> LoadOlder {
        self.window
            .read_with(vcx, |ws, _| {
                let older = &ws.workspace.sidebar.chat_list.older;
                older.get("agent-alpha").copied().unwrap_or_default()
            })
            .unwrap()
    }

    fn ids(&self, vcx: &VisualTestContext) -> Vec<String> {
        vcx.read(|cx| {
            let sessions = &cx.global::<Pcg>().0.sessions;
            sessions.iter().map(|s| s.id.clone()).collect()
        })
    }

    /// Clicks "Load more" once and waits for the answer.
    fn load(&self, vcx: &mut VisualTestContext) {
        self.window
            .update(vcx, |ws, w, cx| {
                let action = ChatListAction::LoadOlder("agent-alpha".into());
                ws.handle_sidebar_action(SidebarAction::ChatList(action), w, cx);
                load_older_with_http(ws, self.http.clone(), w, cx);
                // A second click while the page is on its way asks for nothing.
                load_older_with_http(ws, self.http.clone(), w, cx);
            })
            .unwrap();
        assert_eq!(self.older(vcx), LoadOlder::Loading);
        wait_until(vcx, |vcx| self.older(vcx) != LoadOlder::Loading);
    }

    fn load_all(&self, vcx: &mut VisualTestContext) -> usize {
        let mut clicks = 0;
        while self.older(vcx) == LoadOlder::Ready {
            self.load(vcx);
            clicks += 1;
            assert!(clicks < 20, "paging never ends");
        }
        clicks
    }

    /// Every chat of the agent, straight from the server.
    fn on_server(&self) -> Vec<String> {
        let (mut out, mut at) = (Vec::new(), 0);
        loop {
            let page = fetch_page(&self.http, "agent-alpha", at, false)
                .unwrap()
                .unwrap();
            out.extend(
                page.rows
                    .iter()
                    .map(|r| r["id"].as_str().unwrap().to_owned()),
            );
            at = page.next;
            if page.end {
                return out;
            }
        }
    }

    fn delete_on_server(&self, id: &str) {
        let request = ProxyRequest {
            method: "DELETE".into(),
            path: format!("/api/sessions/{id}"),
            query: Some("profile=agent-alpha".into()),
            ..Default::default()
        };
        let status = self.http.forward(&request).unwrap().status;
        assert!((200..300).contains(&status), "delete answered {status}");
    }

    fn type_query(&self, vcx: &mut VisualTestContext, query: &str) {
        self.window
            .update(vcx, |ws, _, cx| {
                let sidebar = &mut ws.workspace.sidebar;
                sidebar.apply(SidebarAction::SetSearch(query.into()));
                sync_with_http(ws, Some(self.http.clone()), cx);
                cx.notify();
            })
            .unwrap();
    }

    fn found(&self, vcx: &VisualTestContext) -> (bool, Vec<(String, String)>) {
        self.window
            .read_with(vcx, |ws, _| {
                let search = &ws.workspace.sidebar.chat_list.search;
                let row = |r: &wings_sidebar::model::ChatRowModel| {
                    (r.profile.clone().unwrap(), r.id.clone())
                };
                (search.pending, search.rows.iter().map(row).collect())
            })
            .unwrap()
    }
}

#[gpui::test]
fn paging_through_500_chats_reads_each_page_once(cx: &mut gpui::TestAppContext) {
    let (mut rig, mut vcx) = rig(cx, 1_000, 1);
    let server = rig.on_server();
    assert!(server.len() > 700);
    assert_eq!(rig.ids(&vcx), server[..FIRST_PAGE]);
    assert_eq!(rig.older(&vcx), LoadOlder::Ready);
    rig.proxy.reset();
    let mut clicks = 0;
    while rig.ids(&vcx).len() < 500 {
        rig.load(&mut vcx);
        clicks += 1;
        // Order and content match the server after every page: nothing skipped, twice or moved.
        let ids = rig.ids(&vcx);
        assert_eq!(ids, server[..ids.len()]);
    }
    let sent = rig.proxy.snapshot();
    println!(
        "paging to {} chats: {clicks} clicks, {} requests, {} bytes",
        rig.ids(&vcx).len(),
        sent.total_reqs(),
        sent.total_bytes()
    );
    assert_eq!((clicks, rig.count(LIST), sent.total_reqs()), (5, 5, 5));
    rig.load_all(&mut vcx);
    assert_eq!(rig.ids(&vcx), server);
    assert_eq!(rig.older(&vcx), LoadOlder::None);

    // A minute of doing nothing asks for nothing.
    rig.proxy.reset();
    let start = Instant::now();
    rig.window
        .update(&mut vcx, |ws, _, cx| {
            for sec in 1..=60 {
                let _ = tick_polls_at(ws, true, start + Duration::from_secs(sec), 0, cx);
            }
        })
        .unwrap();
    vcx.run_until_parked();
    assert_eq!(rig.proxy.snapshot().total_reqs(), 0);
    let idle = drain_rpcs(&mut rig.commands);
    assert!(!idle.iter().any(|r| r.1 == "session.list"), "{idle:?}");
}

#[gpui::test]
fn chats_created_and_deleted_while_paging_are_neither_skipped_nor_doubled(
    cx: &mut gpui::TestAppContext,
) {
    let (rig, mut vcx) = rig(cx, 500, 1);
    rig.load(&mut vcx);
    let loaded = rig.ids(&vcx);
    // Twenty loaded chats go away on another device, and this window hears of only one.
    for id in &loaded[10..30] {
        rig.delete_on_server(id);
    }
    let heard = loaded[10].clone();
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            let delta = wings_protocol::core::mail::SessionsDelta {
                deleted_ids: vec![heard.clone()],
                ..Default::default()
            };
            apply_sessions_delta_with_http(ws, "agent-alpha", delta, Some(rig.http.clone()), w, cx);
            // A new chat arrives by push meanwhile.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.apply_session_row_patch(
                    "agent-alpha",
                    &json!({"id": "brand-new", "title": "Brand new", "source": "desktop",
                        "message_count": 1, "last_active": 1_900_000_000.0}),
                )
            });
        })
        .unwrap();
    assert!(!rig.ids(&vcx).contains(&heard));
    rig.proxy.reset();
    rig.load(&mut vcx);
    assert!(
        rig.count(LIST) > 1,
        "the gap must be closed by reading back"
    );
    rig.load_all(&mut vcx);
    let (ids, server) = (rig.ids(&vcx), rig.on_server());
    let unique: HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "a chat is listed twice");
    let missing: Vec<_> = server.iter().filter(|id| !unique.contains(id)).collect();
    assert!(missing.is_empty(), "skipped {missing:?}");
    assert_eq!(ids[0], "brand-new");
}

#[gpui::test]
fn a_gap_in_the_events_rechecks_loaded_pages_once(cx: &mut gpui::TestAppContext) {
    let (rig, mut vcx) = rig(cx, 400, 1);
    let recheck = |vcx: &mut VisualTestContext| {
        rig.proxy.reset();
        rig.window
            .update(vcx, |ws, w, cx| {
                recheck_after_gap(ws, Some(rig.http.clone()), w, cx);
                recheck_after_gap(ws, Some(rig.http.clone()), w, cx);
            })
            .unwrap();
        vcx.run_until_parked();
        vcx.executor().advance_clock(super::RECHECK_DELAY);
    };
    recheck(&mut vcx);
    vcx.run_until_parked();
    assert_eq!(
        rig.proxy.snapshot().total_reqs(),
        0,
        "nothing older was loaded"
    );

    rig.load(&mut vcx);
    let ghost = rig.ids(&vcx)[100].clone();
    rig.delete_on_server(&ghost);
    recheck(&mut vcx);
    wait_until(&mut vcx, |vcx| !rig.ids(vcx).contains(&ghost));
    wait_until(&mut vcx, |_| rig.count(LIST) == 2);

    // Nothing changed since: the same two pages answer 304 and the sidebar is not rebuilt.
    let built = |vcx: &VisualTestContext| {
        rig.window
            .read_with(vcx, |ws, _| ws.live.project_cache.stats.sidebar_misses)
            .unwrap()
    };
    let before = built(&vcx);
    recheck(&mut vcx);
    wait_until(&mut vcx, |_| rig.count(LIST) == 2);
    vcx.run_until_parked();
    assert_eq!(rig.proxy.snapshot().statuses.get(&304), Some(&2));
    assert_eq!(built(&vcx), before);
}

#[gpui::test]
fn ten_letters_search_each_agent_once_and_a_repeat_asks_nothing(cx: &mut gpui::TestAppContext) {
    let (rig, mut vcx) = rig(cx, 1_760, 6);
    rig.proxy.reset();
    // Chat 0005 belongs to the last agent and is far older than any first page.
    let query = "hetic chat 0005";
    for end in query.len() - 9..=query.len() {
        rig.type_query(&mut vcx, &query[..end]);
        vcx.executor().advance_clock(Duration::from_millis(60));
        vcx.run_until_parked();
    }
    assert_eq!(rig.count(SEARCH), 0, "typing must not search yet");
    assert!(rig.found(&vcx).0);
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    wait_until(&mut vcx, |vcx| !rig.found(vcx).0);
    let sent = rig.proxy.snapshot();
    println!(
        "10 letters, 6 agents: {} requests, {} bytes",
        sent.total_reqs(),
        sent.total_bytes()
    );
    assert_eq!((rig.count(SEARCH), sent.total_reqs()), (6, 6));
    let hit = ("agent-zeta".to_owned(), "synth-chat-0005".to_owned());
    assert_eq!(rig.found(&vcx).1, [hit]);

    rig.type_query(&mut vcx, "");
    rig.type_query(&mut vcx, query);
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    vcx.run_until_parked();
    assert_eq!(rig.found(&vcx).1.len(), 1);
    assert_eq!(
        rig.count(SEARCH),
        6,
        "a repeated search is answered from memory"
    );

    // Enter opens it with the agent it belongs to, though no list has it.
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            let id = ws.workspace.sidebar.search_target().unwrap();
            ws.handle_sidebar_action(SidebarAction::SelectSession(id), w, cx);
            let c = &cx.global::<Pcg>().0;
            let tab = &c.tabs[c.selected];
            assert_eq!(
                (tab.profile.as_str(), tab.chat.stored.as_str()),
                ("agent-zeta", "synth-chat-0005")
            );
            // One press, one thing: Escape clears the text, the next puts the field away.
            ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
            for (query, focused) in [(query, true), ("", true), ("", false)] {
                let sidebar = &ws.workspace.sidebar;
                assert_eq!(
                    (sidebar.search_query.as_str(), sidebar.search_focused),
                    (query, focused)
                );
                let escape = gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("escape").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                ws.handle_key_down(&escape, w, cx);
            }
        })
        .unwrap();
}

#[gpui::test]
fn a_late_answer_to_an_older_query_is_dropped(cx: &mut gpui::TestAppContext) {
    let (rig, mut vcx) = rig(cx, 1_760, 6);
    rig.proxy.reset();
    rig.type_query(&mut vcx, "Synthetic chat 0005");
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    vcx.run_until_parked();
    // The first search is on the wire when the query changes.
    rig.type_query(&mut vcx, "Synthetic chat 0011");
    std::thread::sleep(Duration::from_millis(400));
    vcx.run_until_parked();
    assert_eq!(rig.found(&vcx), (true, Vec::new()));
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    wait_until(&mut vcx, |vcx| !rig.found(vcx).0);
    let hit = ("agent-zeta".to_owned(), "synth-chat-0011".to_owned());
    assert_eq!(rig.found(&vcx).1, [hit]);
}

#[gpui::test]
fn the_palette_finds_and_opens_a_chat_no_list_has(cx: &mut gpui::TestAppContext) {
    let (rig, mut vcx) = rig(cx, 1_760, 6);
    rig.proxy.reset();
    let chats = |ws: &WingsWorkspace| -> Vec<String> {
        wings_shell::command_rank::rank_commands(&ws.shell.commands, &ws.shell.command_query, None)
            .into_iter()
            .filter(|c| c.id.starts_with("chat:"))
            .map(|c| c.id.clone())
            .collect()
    };
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            ws.toggle_command_palette(w, cx);
            ws.shell.command_query = "chat 0005".into();
            sync_with_http(ws, Some(rig.http.clone()), cx);
        })
        .unwrap();
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    wait_until(&mut vcx, |vcx| {
        rig.window
            .read_with(vcx, |ws, _| !chats(ws).is_empty())
            .unwrap()
    });
    assert_eq!(rig.count(SEARCH), 6);
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            let found = chats(ws);
            assert_eq!(found, ["chat:agent-zeta\x1fsynth-chat-0005"]);
            assert!(run_palette_chat(ws, &found[0], w, cx));
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs[c.selected].chat.stored, "synth-chat-0005");
            // Closing the palette takes its chats away again.
            ws.close_command_palette(false, Some(w), cx);
            sync_with_http(ws, None, cx);
            assert!(!ws.shell.commands.iter().any(|c| c.id.starts_with("chat:")));
        })
        .unwrap();
}

#[gpui::test]
fn a_project_pages_by_cursor_one_request_per_click(cx: &mut gpui::TestAppContext) {
    let (mut rig, mut vcx) = rig(cx, 60, 1);
    let page = |from: usize, next: Option<&str>| {
        let rows: Vec<Value> = (from..from + 25)
            .map(|i| json!({"id": format!("p{i}"), "title": format!("P {i}"), "message_count": 1}))
            .collect();
        json!({"project": {"previewSessions": rows, "hasMore": next.is_some(), "nextCursor": next}})
    };
    let key = ("agent-alpha".to_owned(), "proj-x".to_owned());
    let click = |rig: &mut Rig, vcx: &mut VisualTestContext| -> Vec<(u64, String, Value)> {
        rig.window
            .update(vcx, |ws, w, cx| {
                for _ in 0..2 {
                    super::load_older_in_project(ws, "agent-alpha", "proj-x", w, cx);
                }
            })
            .unwrap();
        let mut rpcs = drain_rpcs(&mut rig.commands);
        rpcs.retain(|r| r.1 == "projects.project_sessions");
        rpcs
    };
    rig.window
        .update(&mut vcx, |ws, _, cx| {
            let conn = super::conn_key(ws, cx).unwrap();
            super::note_project_page(&conn, &key, &page(0, Some("cur-1")), cx);
        })
        .unwrap();
    let state = |rig: &Rig, vcx: &VisualTestContext| {
        rig.window
            .read_with(vcx, |ws, _| {
                let list = &ws.workspace.sidebar.chat_list;
                let rows = ws
                    .live
                    .cached_project_sessions
                    .get(&key)
                    .map_or(0, Vec::len);
                (list.project_older.get(&key).copied(), rows)
            })
            .unwrap()
    };
    for (cursor, from, next) in [("cur-1", 25, Some("cur-2")), ("cur-2", 40, None)] {
        let rpcs = click(&mut rig, &mut vcx);
        assert_eq!(rpcs.len(), 1);
        assert_eq!(
            (&rpcs[0].2["cursor"], &rpcs[0].2["limit"]),
            (&json!(cursor), &json!(25))
        );
        assert_eq!(state(&rig, &vcx).0, Some(LoadOlder::Loading));
        rig.window
            .update(&mut vcx, |_, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(Event::Result {
                        id: rpcs[0].0,
                        result: Ok(page(from, next)),
                    });
                });
            })
            .unwrap();
        vcx.run_until_parked();
    }
    // The second page overlapped the first by ten chats.
    assert_eq!(state(&rig, &vcx), (Some(LoadOlder::None), 40));
    assert!(click(&mut rig, &mut vcx).is_empty());
}

#[gpui::test]
fn a_late_older_page_cannot_bring_a_removed_chat_back(cx: &mut gpui::TestAppContext) {
    let (rig, mut vcx) = rig(cx, 500, 1);
    let server = rig.on_server();
    let (gone, kept) = (&server[FIRST_PAGE + 3], &server[FIRST_PAGE + 4]);
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            load_older_with_http(ws, rig.http.clone(), w, cx);
        })
        .unwrap();
    // The page is read before the removal and applied after it.
    vcx.executor().run_until_parked();
    std::thread::sleep(Duration::from_millis(400));
    rig.window
        .update(&mut vcx, |ws, _, cx| {
            ws.apply_live_session_delete("agent-alpha", gone, cx);
        })
        .unwrap();
    wait_until(&mut vcx, |vcx| rig.older(vcx) != LoadOlder::Loading);
    let ids = rig.ids(&vcx);
    assert!(ids.contains(kept) && !ids.contains(gone), "{REMOVED}");
}

#[gpui::test]
fn a_late_search_cannot_bring_a_removed_chat_back(cx: &mut gpui::TestAppContext) {
    let (rig, mut vcx) = rig(cx, 1_760, 6);
    let query = "Synthetic chat 0005";
    rig.type_query(&mut vcx, query);
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    vcx.executor().run_until_parked();
    std::thread::sleep(Duration::from_millis(400));
    rig.window
        .update(&mut vcx, |ws, _, cx| {
            ws.apply_live_session_delete("agent-zeta", "synth-chat-0005", cx);
        })
        .unwrap();
    wait_until(&mut vcx, |vcx| !rig.found(vcx).0);
    assert!(rig.found(&vcx).1.is_empty(), "{REMOVED}");
    // Asked again, the server has it: it was only archived, or Undo restored it.
    rig.type_query(&mut vcx, "");
    rig.type_query(&mut vcx, query);
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    wait_until(&mut vcx, |vcx| !rig.found(vcx).0);
    assert_eq!(rig.found(&vcx).1.len(), 1);
}

#[gpui::test]
fn a_late_project_page_cannot_bring_a_removed_chat_back(cx: &mut gpui::TestAppContext) {
    let (mut rig, mut vcx) = rig(cx, 60, 1);
    let page = |ids: [&str; 2], next: Option<&str>| {
        let rows = ids.map(|id| json!({"id": id, "title": id, "message_count": 1}));
        json!({"project": {"previewSessions": rows, "hasMore": next.is_some(), "nextCursor": next}})
    };
    let project = "proj-agent-alpha-0";
    let key = ("agent-alpha".to_owned(), project.to_owned());
    // Answers the waiting project read after `gone` was removed.
    let late = |rig: &mut Rig, vcx: &mut VisualTestContext, gone: &str, reply: Value| {
        let mut rpcs = drain_rpcs(&mut rig.commands);
        rpcs.retain(|r| r.1 == "projects.project_sessions");
        assert_eq!(rpcs.len(), 1);
        rig.window
            .update(vcx, |ws, _, cx| {
                ws.apply_live_session_delete("agent-alpha", gone, cx);
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(Event::Result {
                        id: rpcs[0].0,
                        result: Ok(reply),
                    });
                });
            })
            .unwrap();
        vcx.run_until_parked();
    };
    let shown = |rig: &Rig, vcx: &VisualTestContext| -> Vec<String> {
        rig.window
            .read_with(vcx, |ws, _| {
                let rows = ws.live.cached_project_sessions.get(&key);
                rows.into_iter().flatten().map(|r| r.id.clone()).collect()
            })
            .unwrap()
    };
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            let _ = drain_rpcs(&mut rig.commands);
            ws.live.fetched_project_sessions.remove(&key);
            super::with_shared(cx, |g| g.project_sessions.remove(&key));
            let conn = super::conn_key(ws, cx).unwrap();
            let flight = super::SyncKey::ProjectSessions(key.0.clone(), key.1.clone());
            super::with_shared(cx, |g| {
                g.reset_for(conn);
                g.flights.remove(&flight);
            });
            ws.fetch_project_sessions("agent-alpha", project, w, cx);
        })
        .unwrap();
    late(&mut rig, &mut vcx, "p1", page(["p1", "p2"], Some("cur")));
    let shared = vcx.update(|_, cx| super::with_shared(cx, |g| g.project_sessions[&key].len()));
    assert_eq!(shared, 1, "{REMOVED}");
    rig.window
        .update(&mut vcx, |ws, w, cx| {
            super::load_older_in_project(ws, "agent-alpha", project, w, cx);
        })
        .unwrap();
    late(&mut rig, &mut vcx, "p3", page(["p3", "p4"], None));
    assert_eq!(shown(&rig, &vcx), ["p2", "p4"], "{REMOVED}");
}
