//! A new window and a new preferences store on the same isolated disk.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::refetch_tests::harness::drain_rpcs;
use crate::{install_test_guards, prefs};
use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle, size};
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_sidebar::model::{AGENT_CHAT_CAP, AgentCardModel, BranchClusterModel};
use wings_ui::scale::px;

#[path = "early_depth_tests.rs"]
mod early_depth;

const PROFILE: &str = "research";
const MORE: &str = "sidebar-show-more";
const LESS: &str = "sidebar-show-less";

struct File(std::path::PathBuf);
impl File {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = format!("wings-expansion-{}-{n}", std::process::id());
        Self(std::env::temp_dir().join(dir).join("expansion.json"))
    }
    fn reopen(&self, cx: &mut TestAppContext) {
        prefs::flush_pending_saves();
        cx.update(|cx| {
            let store = expansion::Store::open(Some(self.0.clone()));
            cx.set_global(store);
        });
    }
}
impl Drop for File {
    fn drop(&mut self) {
        prefs::flush_pending_saves();
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn rows(profile: &str, n: usize) -> Vec<BranchClusterModel> {
    (0..n)
        .map(|i| {
            BranchClusterModel::leaf(ChatRowModel {
                id: format!("row-{i}"),
                title: format!("Quantum {i}"),
                profile: Some(profile.into()),
                ..Default::default()
            })
        })
        .collect()
}

fn workspace(machine: &str, profile: &str, n: usize) -> LoadedWorkspace {
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.connection_id = machine.into();
    loaded.active_profile = profile.into();
    loaded.is_online = true;
    loaded.agents[0].card.profile = profile.into();
    loaded.agents[0].card.display_name = profile.into();
    let sb = &mut loaded.sidebar;
    sb.agents = vec![AgentCardModel {
        profile: profile.into(),
        display_name: profile.into(),
        selected: true,
        active_chat_count: n,
        ..Default::default()
    }];
    sb.selected_agent = Some(profile.into());
    sb.clusters = rows(profile, n);
    loaded
}

struct Mounted {
    win: WindowHandle<WingsWorkspace>,
    vcx: VisualTestContext,
}
impl Mounted {
    fn new(cx: &mut TestAppContext, machine: &str, profile: &str, n: usize) -> Self {
        let win = cx.open_window(size(px(1250.), px(3350.)), |_, cx| {
            WingsWorkspace::from_loaded(
                workspace(machine, profile, n),
                ConnectionMode::Connected,
                Default::default(),
                cx,
            )
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        Self { win, vcx }
    }
    fn change(&mut self, f: impl FnOnce(&mut WingsWorkspace)) {
        self.win
            .update(&mut self.vcx, |ws, _, cx| {
                f(ws);
                cx.notify();
            })
            .unwrap();
        self.vcx.run_until_parked();
    }
    fn click(&mut self, selector: &'static str) {
        let at = self.vcx.debug_bounds(selector).expect(selector).center();
        self.vcx.simulate_click(at, Modifiers::none());
        self.vcx.run_until_parked();
    }
    fn shown(&self, extra: usize) {
        let ids: Vec<_> = self
            .win
            .read_with(&self.vcx, |ws, _| {
                ws.workspace
                    .sidebar
                    .visible_clusters()
                    .0
                    .into_iter()
                    .map(|c| c.parent.id)
                    .collect()
            })
            .unwrap();
        println!(
            "shown={} last={:?} expected_extra={extra}",
            ids.len(),
            ids.last()
        );
        let want: Vec<_> = (0..AGENT_CHAT_CAP + extra)
            .map(|n| format!("row-{n}"))
            .collect();
        assert_eq!(ids, want);
    }
}

fn setup(
    cx: &mut TestAppContext,
) -> (
    File,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18656".into(),
        profile: PROFILE.into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    receive_roster(
        &mut client,
        &mut rx,
        json!([profile("default", &[]), profile(PROFILE, &[])]),
    );
    cx.update(|cx| {
        register_globals(cx, Default::default(), None);
        cx.set_global(Pcg(client));
    });
    let file = File::new();
    file.reopen(cx);
    (file, rx)
}

#[gpui::test]
fn cold_reopen_keeps_the_exact_unfiltered_rows(cx: &mut TestAppContext) {
    let (file, mut rx) = setup(cx);
    let mut a = Mounted::new(cx, "A", PROFILE, 150);
    a.shown(0);
    for _ in 0..7 {
        a.click(MORE);
    }
    a.shown(70);
    a.win
        .update(&mut a.vcx, |_, w, _| w.remove_window())
        .unwrap();
    file.reopen(cx);
    let b = Mounted::new(cx, "B", PROFILE, 150);
    b.shown(0);
    let mut a = Mounted::new(cx, "A", PROFILE, 150);
    assert!(drain_rpcs(&mut rx).is_empty());
    a.shown(70);
    a.click(LESS);
    a.shown(0);
    file.reopen(cx);
    Mounted::new(cx, "A", PROFILE, 150).shown(0);
}

#[gpui::test]
fn parked_expansion_reads_peer_edits_not_the_front_agents_dial(cx: &mut TestAppContext) {
    let (file, mut rx) = setup(cx);
    let mut parked = Mounted::new(cx, "A", PROFILE, 41);
    parked.click(MORE);
    let view = cx.update(|cx| cx.global::<Pcg>().0.tabs[0].view_id);
    parked.change(|ws| {
        ws.live.multi_window_pinned = true;
        ws.live.last_timeline_rev = Some((view, 0, 0));
    });
    let mut peer = Mounted::new(cx, "A", PROFILE, 41);
    peer.shown(10);
    peer.click(MORE);
    peer.shown(20);
    // Repaint the first window after the other has already switched to a new socket.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.new_agent_tab("default"));
            assert_eq!(g.0.phase, wings_protocol::core::Phase::Connecting);
        });
    });
    parked.change(|_| {});
    parked.shown(20);
    assert_eq!(depths(&file), [(PROFILE.into(), 20, 41)]);
    assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 1);
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn changing_machine_does_not_transfer_the_depth(cx: &mut TestAppContext) {
    let (_file, _rx) = setup(cx);
    let mut a = Mounted::new(cx, "A", PROFILE, 150);
    a.click(MORE);
    a.shown(10);
    a.change(|ws| ws.workspace.connection_id = "B".into());
    a.shown(0);
    a.change(|ws| ws.workspace.connection_id = "A".into());
    a.shown(10);
}

fn depths(file: &File) -> Vec<(String, usize, usize)> {
    prefs::flush_pending_saves();
    let saved = prefs::read_prefs_object_disk(&file.0).unwrap_or_default();
    let mut depths = Vec::new();
    for machine in saved.values() {
        for (profile, d) in machine.as_object().unwrap() {
            depths.push((
                profile.clone(),
                d["extra"].as_u64().unwrap() as usize,
                d["window"].as_u64().unwrap() as usize,
            ));
        }
    }
    depths.sort();
    depths
}

#[gpui::test]
fn filter_and_search_do_not_replace_the_unfiltered_window(cx: &mut TestAppContext) {
    let (file, mut rx) = setup(cx);
    let mut a = Mounted::new(cx, "A", PROFILE, 150);
    for _ in 0..6 {
        a.click(MORE);
    }
    assert_eq!(depths(&file), [(PROFILE.into(), 60, 150)]);
    a.change(|ws| {
        let sb = &mut ws.workspace.sidebar;
        sb.clusters = rows(PROFILE, 500);
        for chat in &mut sb.clusters {
            chat.parent.archived = true;
        }
        sb.filter.show_archived = true;
    });
    // Active filters show every match, without a local fold. Exercise a fold action
    // arriving while the filter is active, then a search-only reveal below.
    assert!(a.vcx.debug_bounds(MORE).is_none());
    a.win
        .update(&mut a.vcx, |ws, w, cx| {
            assert_eq!(ws.workspace.sidebar.visible_clusters().0.len(), 500);
            let act = SidebarAction::ChatList(ChatListAction::ShowMore(PROFILE.into()));
            ws.handle_sidebar_action(act, w, cx);
        })
        .unwrap();
    assert_eq!(depths(&file), [(PROFILE.into(), 70, 150)]);
    let before = prefs::writer::test_write_count();
    a.change(|ws| {
        let sb = &mut ws.workspace.sidebar;
        sb.filter.show_archived = false;
        sb.apply(SidebarAction::SetSearch("quantum".into()));
    });
    a.win
        .update(&mut a.vcx, |ws, w, cx| {
            let act = SidebarAction::ChatList(ChatListAction::ShowMore(PROFILE.into()));
            ws.handle_sidebar_action(act, w, cx);
            assert_eq!(ws.workspace.sidebar.visible_clusters().0.len(), 200);
        })
        .unwrap();
    a.change(|ws| {
        let sb = &mut ws.workspace.sidebar;
        sb.apply(SidebarAction::SetSearch(String::new()));
        sb.clusters = rows(PROFILE, 150);
    });
    a.shown(70);
    for _ in 0..8 {
        a.change(|_| {});
    }
    assert_eq!(depths(&file), [(PROFILE.into(), 70, 150)]);
    assert_eq!(prefs::writer::test_write_count(), before);
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn an_old_press_cannot_expand_the_replacement_machine(cx: &mut TestAppContext) {
    use gpui::{MouseButton, MouseUpEvent, PlatformInput};
    let (file, _rx) = setup(cx);
    let mut r = Mounted::new(cx, "A", PROFILE, 150);
    for redraw in [false, true] {
        r.change(|ws| ws.workspace.connection_id = "A".into());
        let at = r.vcx.debug_bounds(MORE).unwrap().center();
        let mods = Modifiers::none();
        r.vcx.simulate_mouse_down(at, MouseButton::Left, mods);
        if redraw {
            r.change(|ws| ws.workspace.connection_id = "B".into());
            assert_eq!(r.vcx.debug_bounds(MORE).unwrap().center(), at);
            r.vcx.simulate_mouse_up(at, MouseButton::Left, mods);
        } else {
            r.vcx.update(|w, cx| {
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| {
                        ws.workspace.connection_id = "B".into();
                        cx.notify();
                    });
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: at,
                        button: MouseButton::Left,
                        modifiers: mods,
                        click_count: 1,
                    }),
                    cx,
                );
            });
        }
        r.vcx.run_until_parked();
        r.shown(0);
        assert!(depths(&file).is_empty());
    }
    r.click(MORE);
    r.shown(10);
    assert_eq!(depths(&file), [(PROFILE.into(), 10, 150)]);
}

#[gpui::test]
fn deny_cross_account_and_preserve_inactive_preferences(cx: &mut TestAppContext) {
    let (file, _rx) = setup(cx);
    let mut a = Mounted::new(cx, "A", PROFILE, 150);
    a.click(MORE);
    assert_eq!(depths(&file), [(PROFILE.into(), 10, 150)]);
    let before = prefs::writer::test_write_count();
    for (token, extra) in [("second", 0), ("synthetic", 10)] {
        a.win
            .update(&mut a.vcx, |_, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.reauthenticate(token.into()).unwrap();
                    g.0.event(Event::Connecting(String::new()));
                    g.0.event(Event::Connected);
                });
                cx.notify();
            })
            .unwrap();
        a.vcx.run_until_parked();
        a.shown(extra);
    }
    a.change(|ws| ws.workspace.sidebar.agents.clear());
    assert_eq!(depths(&file), [(PROFILE.into(), 10, 150)]);
    assert_eq!(prefs::writer::test_write_count(), before);
    let mut b = Mounted::new(cx, "B", PROFILE, 41);
    b.click(MORE);
    b.click(MORE);
    assert_eq!(
        depths(&file),
        [(PROFILE.into(), 10, 150), (PROFILE.into(), 20, 41)]
    );
    b.click(LESS);
    file.reopen(cx);
    Mounted::new(cx, "A", PROFILE, 150).shown(10);
    Mounted::new(cx, "B", PROFILE, 41).shown(0);
}

use crate::live_client::refetch_tests::harness::{
    CountingProxy, MockGateway, reply_rpcs, wait_until,
};
use serde_json::json;
use wings_sidebar::chat_list::LoadOlder;

const ALPHA: &str = "agent-alpha";

fn populate(
    cx: &mut TestAppContext,
    conn: &Connection,
    first: &[Value],
) -> tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn.clone());
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let mut stored = 0;
    for _ in 0..4 {
        for call in drain_rpcs(&mut rx) {
            let (id, method, params) = &call;
            let value = match method.as_str() {
                "session.list" if params["scope"] == "stored" => {
                    assert_eq!(params["limit"], 64);
                    stored += 1;
                    json!({"sessions":first})
                }
                "profiles.list" => json!({"profiles":[{"name":ALPHA, "is_default":true,
                    "canonical_session":null,"worker_session":null,"last_session":null}]}),
                _ => {
                    reply_rpcs(&mut client, &[call], false);
                    continue;
                }
            };
            client.event(Event::Result {
                id: *id,
                result: Ok(value),
            });
        }
    }
    assert_eq!(stored, 1);
    cx.update(|cx| cx.set_global(Pcg(client)));
    rx
}

impl Mounted {
    fn project(&mut self) -> Vec<String> {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                ws.sync_from_client(w, cx);
                cx.notify();
            })
            .unwrap();
        self.vcx.run_until_parked();
        self.ids()
    }
    fn ids(&self) -> Vec<String> {
        self.win
            .read_with(&self.vcx, |ws, _| {
                ws.workspace
                    .sidebar
                    .visible_clusters_for(ALPHA, true)
                    .0
                    .into_iter()
                    .map(|c| c.parent.id)
                    .collect()
            })
            .unwrap()
    }
    fn load(&mut self, http: &HttpProxyClient) {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                assert_eq!(
                    ws.workspace.sidebar.chat_list.older[ALPHA],
                    LoadOlder::Ready
                );
                let act = SidebarAction::ChatList(ChatListAction::LoadOlder(ALPHA.into()));
                ws.handle_sidebar_action(act, w, cx);
                // The OS guards deny the default HTTP client. Supply the isolated one to the same pager.
                for _ in 0..2 {
                    older::load_older_with_http(ws, http.clone(), w, cx);
                }
            })
            .unwrap();
        wait_until(&mut self.vcx, |cx| {
            self.win
                .read_with(cx, |ws, _| {
                    ws.workspace.sidebar.chat_list.older[ALPHA] != LoadOlder::Loading
                })
                .unwrap()
        });
    }
}

#[gpui::test]
fn startup_cache_and_missing_page_have_no_automatic_downloads(cx: &mut TestAppContext) {
    install_test_guards();
    cx.executor().allow_parking();
    cx.update(|cx| register_globals(cx, Default::default(), None));
    let gateway = MockGateway::spawn_with(387, 1);
    let proxy = CountingProxy::start(gateway.port);
    let conn = Connection {
        url: proxy.base_url.clone(),
        token: gateway.token.clone(),
        profile: ALPHA.into(),
        ..Default::default()
    };
    let http = HttpProxyClient::new(conn.clone()).unwrap();
    let page = proxy_get(&http, "/api/sessions", Some(format!("limit=100&offset=0&order=recent&min_messages=1&exclude_sources=cron%2Cacp%2Ckanban%2Coneshot%2Csubagent%2Ctool&profile={ALPHA}")), "seed").unwrap();
    let rows = page["sessions"].as_array().unwrap();
    let server_ids: Vec<_> = rows
        .iter()
        .take(100)
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(server_ids.len(), 100);
    let file = File::new();
    let dir = file.0.parent().unwrap().join("list");
    file.reopen(cx);
    proxy.reset();
    let mut rx = populate(cx, &conn, &rows[..64]);
    let mut a = Mounted::new(cx, "local", ALPHA, 0);
    assert_eq!(a.project(), server_ids[..3]);
    a.click(MORE);
    assert_eq!(a.ids(), server_ids[..13]);
    assert_eq!(proxy.snapshot().total_reqs(), 0);
    a.load(&http);
    let expected = a.ids();
    assert_eq!(expected, server_ids[..74]);
    assert_eq!(proxy.snapshot().total_reqs(), 1);
    assert_eq!(depths(&file), [(ALPHA.into(), 71, 159)]);
    assert!(
        !drain_rpcs(&mut rx)
            .iter()
            .any(|call| call.1 == "session.list")
    );
    let image = cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.keep_chats_in(dir.clone());
            g.0.list_image(json!({})).unwrap()
        })
    });
    image.write(None);
    a.win
        .update(&mut a.vcx, |_, w, _| w.remove_window())
        .unwrap();
    proxy.reset();
    file.reopen(cx);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.keep_chats_in(dir);
    client.connect(conn.clone());
    client.show_saved_list().unwrap();
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    assert!(
        !drain_rpcs(&mut rx)
            .iter()
            .any(|call| call.1 == "session.list" && call.2["scope"] == "stored")
    );
    cx.update(|cx| cx.set_global(Pcg(client)));
    let mut cached = Mounted::new(cx, "local", ALPHA, 0);
    assert_eq!(cached.project(), expected);
    assert_eq!(proxy.snapshot().total_reqs(), 0);
    cached
        .win
        .update(&mut cached.vcx, |_, w, _| w.remove_window())
        .unwrap();
    file.reopen(cx);
    let mut rx = populate(cx, &conn, &rows[..41]);
    let mut missing = Mounted::new(cx, "local", ALPHA, 0);
    assert_eq!(missing.project(), server_ids[..41]);
    for _ in 0..5 {
        missing.change(|_| {});
    }
    assert_eq!(proxy.snapshot().total_reqs(), 0);
    assert!(
        !drain_rpcs(&mut rx)
            .iter()
            .any(|call| call.1 == "session.list")
    );
    missing.load(&http);
    assert_eq!(proxy.snapshot().total_reqs(), 1);
    assert_eq!(missing.ids(), server_ids[..84]);
    println!(
        "stored limit=64 cached={} missing=41 paints=5 GETs before click=0 after click={} bytes={}",
        expected.len(),
        proxy.snapshot().total_reqs(),
        proxy.snapshot().total_bytes()
    );
}

fn receive_roster(
    client: &mut Client,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
    profiles: Value,
) {
    client.refresh_agents();
    let id = drain_rpcs(rx)
        .into_iter()
        .find(|call| call.1 == "profiles.list")
        .unwrap()
        .0;
    client.event(Event::Result {
        id,
        result: Ok(json!({"profiles":profiles})),
    });
}

fn profile(name: &str, old: &[&str]) -> Value {
    json!({"name":name,"last_session":null,"canonical_session":null,"worker_session":null,"previous_names":old})
}

#[gpui::test]
fn a_live_roster_moves_renamed_agents_but_keeps_parked_and_other_machines(cx: &mut TestAppContext) {
    let (file, mut rx) = setup(cx);
    let mut b = Mounted::new(cx, "B", PROFILE, 41);
    b.click(MORE);
    let mut a = Mounted::new(cx, "A", PROFILE, 150);
    for _ in 0..7 {
        a.click(MORE);
    }
    let mut update = |a: &mut Mounted, agent: Option<Value>| {
        let mut profiles = vec![profile("default", &[])];
        profiles.extend(agent);
        a.win
            .update(&mut a.vcx, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    receive_roster(&mut g.0, &mut rx, json!(profiles))
                });
                older::sync_sidebar(ws, cx);
                cx.notify();
            })
            .unwrap();
        a.vcx.run_until_parked();
    };
    update(&mut a, Some(profile(PROFILE, &[])));
    update(&mut a, Some(json!({"name":PROFILE})));
    a.shown(70);
    update(&mut a, Some(profile("analysis", &[PROFILE])));
    a.shown(0);
    assert_eq!(
        depths(&file),
        [("analysis".into(), 70, 150), (PROFILE.into(), 10, 41)]
    );
    file.reopen(cx);
    let mut renamed = Mounted::new(cx, "A", "analysis", 150);
    renamed.shown(70);
    update(&mut renamed, Some(profile("analysis", &[PROFILE])));
    update(&mut renamed, None);
    renamed.shown(0);
    file.reopen(cx);
    Mounted::new(cx, "A", "analysis", 150).shown(0);
    Mounted::new(cx, "B", PROFILE, 41).shown(10);
    assert_eq!(depths(&file), [(PROFILE.into(), 10, 41)]);
}

#[gpui::test]
fn a_large_list_caps_the_restore_window_but_not_loaded_rows(cx: &mut TestAppContext) {
    let (file, _rx) = setup(cx);
    let mut a = Mounted::new(cx, "A", PROFILE, 701);
    a.click(MORE);
    assert_eq!(depths(&file), [(PROFILE.into(), 10, 500)]);
    let mut disk = prefs::read_prefs_object_disk(&file.0).unwrap();
    let machine = disk.values_mut().next().unwrap();
    machine["bad"] = json!({"window":-1, "extra":42});
    machine[PROFILE] = json!({"window":900, "extra":650});
    prefs::write_prefs_object(&file.0, &disk).unwrap();
    file.reopen(cx);
    Mounted::new(cx, "A", PROFILE, 701).shown(650);
    Mounted::new(cx, "A", "bad", 32).shown(0);
}
