use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_sidebar::model::{AgentCardModel, ProfileMenuAction, SidebarAction};

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    vcx: Vcx,
    rx: UnboundedReceiver<Command>,
    dir: PathBuf,
}

fn listing(bot: &Value, revision: u64) -> Value {
    let row = |name: &str| {
        json!({"name": name, "last_session": null, "canonical_session": null,
               "worker_session": null, "ui_meta": {}})
    };
    let mut alpha = row("alpha");
    alpha["last_session"] = json!({"id": "recent-1"});
    alpha["ui_meta"] = json!({"hermes-bots": bot});
    alpha["ui_meta_revisions"] = json!({"hermes-bots": revision});
    json!({"profiles": [row("default"), alpha]})
}

fn rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<Rpc> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let opts = RuntimeOptions::default();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:9".into(),
            token: "tok".into(),
            ..Connection::default()
        });
        client.event(Event::Connecting("dial".into()));
        client.event(Event::Connected);
        let roster = rpcs(&mut rx).into_iter().find(|r| r.1 == LIST).unwrap().0;
        client.event(Event::Result {
            id: roster,
            result: Ok(listing(&json!({"color": "teal"}), 4)),
        });
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let (pid, n) = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(format!("wings-agent-meta-{pid}-{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prefs.json");
        let win = cx.add_window(|_, cx| {
            let loaded = LoadedWorkspace::empty(None);
            let mut ws = WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx);
            ws.live.agent_meta.prefs_path = Some(path);
            ws
        });
        let vcx = Vcx::from_window(win.into(), cx);
        let mut rig = Self { win, vcx, rx, dir };
        rig.act(|ws, w, cx| {
            ws.workspace.sidebar.agents = ["default", "alpha"]
                .map(|p| AgentCardModel {
                    profile: p.into(),
                    display_name: p.to_uppercase(),
                    ..AgentCardModel::default()
                })
                .into();
            tick(ws, w, cx);
        });
        rpcs(&mut rig.rx);
        rig
    }

    fn act<R>(&mut self, f: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut C<'_>) -> R) -> R {
        let out = self.win.update(&mut self.vcx, f).expect("window update");
        self.vcx.run_until_parked();
        out
    }

    fn choose(&mut self, kind: ProfileMenuKind) {
        let action = ProfileMenuAction {
            connection_id: None,
            profile: Some("alpha".into()),
            kind,
        };
        self.act(|ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::ProfileMenu(action), w, cx);
        });
    }

    /// The agent-settings calls sent since the last look.
    fn sent(&mut self) -> Vec<Rpc> {
        let mut sent = rpcs(&mut self.rx);
        sent.retain(|r| r.1.starts_with("profiles."));
        sent
    }

    fn one(&mut self, method: &str) -> Rpc {
        let mut sent = self.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1, method);
        sent.remove(0)
    }

    fn reply(&mut self, id: u64, result: Result<Value, String>) {
        self.act(|_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
        });
        self.act(tick);
    }

    fn event(&mut self, params: Value) {
        self.act(|_, _, cx| {
            let method = "event".to_owned();
            let event = Event::Notification { method, params };
            cx.update_global::<Pcg, _>(|g, _| g.0.event(event));
        });
    }

    fn facts(&mut self) -> AgentFacts {
        self.act(|ws, _, _| ws.workspace.sidebar.bots.facts["alpha"].clone())
    }

    fn toasts(&mut self) -> Vec<String> {
        self.act(|ws, _, _| ws.shell.toasts.drain(..).map(|t| t.title).collect())
    }
}

fn saved() -> Result<Value, String> {
    Ok(json!({"applied": {"ui_meta": true}}))
}

#[gpui::test]
fn a_pin_shows_at_once_and_costs_one_read_and_one_write(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::SetPinned(true));
    assert!(rig.facts().pinned, "before any reply");
    assert_eq!(rig.toasts(), ["ALPHA pinned to top"]);
    let (id, _, params) = rig.one(LIST);
    assert_eq!(params, json!({"include_sessions": false}));
    rig.reply(id, Ok(listing(&json!({"color": "teal"}), 5)));
    let (id, _, params) = rig.one(CONFIGURE);
    assert_eq!(
        params,
        json!({"name": "alpha",
               "ui_meta": {"hermes-bots": {"color": "teal", "pinned": true}},
               "ui_meta_expected_revisions": {"hermes-bots": 5}})
    );
    rig.reply(id, saved());
    assert!(rig.facts().pinned);
    assert_eq!(rig.sent(), [], "no list reload");
    assert_eq!(rig.toasts(), Vec::<String>::new());
}

#[gpui::test]
fn a_refused_change_goes_back_and_says_so(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::SetScreenAutoOpen(true));
    rig.toasts();
    let id = rig.one(LIST).0;
    rig.reply(id, Err("boom".into()));
    assert!(!rig.facts().screen_auto_open);
    assert_eq!(rig.toasts(), [s::BOTS_BOT_METADATA_LOAD_FAILED]);
    assert_eq!(rig.sent(), []);
}

#[gpui::test]
fn a_conflict_reads_again_and_an_old_gateway_keeps_the_change_here(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::SetPinned(true));
    let id = rig.one(LIST).0;
    rig.reply(id, Ok(listing(&json!({}), 5)));
    let id = rig.one(CONFIGURE).0;
    let lost = json!({"applied": {"ui_meta_conflicts": {"hermes-bots": 6}}});
    rig.reply(id, Ok(lost));
    let id = rig.one(LIST).0;
    rig.reply(id, Ok(listing(&json!({"color": "red"}), 6)));
    let (id, _, params) = rig.one(CONFIGURE);
    assert_eq!(params["ui_meta"]["hermes-bots"]["color"], "red");
    assert_eq!(params["ui_meta_expected_revisions"]["hermes-bots"], 6);
    rig.toasts();
    rig.reply(id, Err("-32601 Method not found".into()));
    assert!(rig.facts().pinned);
    assert_eq!(rig.toasts(), Vec::<String>::new());
}

#[gpui::test]
fn quick_changes_join_and_the_last_one_wins(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::SetPinned(true));
    let read = rig.one(LIST).0;
    rig.choose(ProfileMenuKind::SetPinned(false));
    rig.choose(ProfileMenuKind::SetScreenAutoOpen(true));
    assert_eq!(rig.sent(), [], "one write at a time");
    rig.reply(read, Ok(listing(&json!({}), 5)));
    let write = rig.one(CONFIGURE).0;
    rig.reply(write, saved());
    let shown = rig.facts();
    assert!(!shown.pinned && shown.screen_auto_open, "{shown:?}");
    let read = rig.one(LIST).0;
    rig.reply(read, Ok(listing(&json!({"pinned": true}), 6)));
    let (id, _, params) = rig.one(CONFIGURE);
    let want = json!({"pinned": false, "screenAutoOpen": true});
    assert_eq!(params["ui_meta"]["hermes-bots"], want);
    rig.reply(id, saved());
    assert_eq!(rig.sent(), []);
}

#[gpui::test]
fn a_reply_from_an_earlier_connection_changes_nothing(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::SetPinned(true));
    let id = rig.one(LIST).0;
    rig.act(|ws, _, _| ws.live.connection_generation += 1);
    rig.reply(id, Ok(listing(&json!({}), 5)));
    assert_eq!(rig.sent(), [], "nothing is written to the new gateway");
    rig.act(|_, _, cx| cx.update_global::<Pcg, _>(|g, _| g.0.refresh_agents()));
    let id = rig.one(LIST).0;
    rig.reply(id, Ok(listing(&json!({}), 5)));
    assert!(!rig.facts().pinned, "the new connection's list counts");
}

#[gpui::test]
fn a_new_section_is_kept_and_travels_with_the_agent(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::NewSection("Work".into()));
    let section = rig.act(|ws, _, _| ws.workspace.sidebar.bots.sections[0].clone());
    assert_eq!(rig.facts().section.as_ref(), Some(&section.id));
    let id = rig.one(LIST).0;
    rig.reply(id, Ok(listing(&json!({}), 5)));
    let (id, _, params) = rig.one(CONFIGURE);
    let want = json!({"sectionId": section.id, "sectionName": "Work"});
    assert_eq!(params["ui_meta"]["hermes-bots"], want);
    rig.reply(id, saved());

    let fold = ProfileMenuKind::FoldSection("k".into());
    rig.choose(fold);
    rig.choose(ProfileMenuKind::SetActivityNotes(true));
    let path = rig.act(|ws, _, _| ws.live.agent_meta.path().unwrap());
    let loaded = prefs::agent_sections::load_from(&path);
    assert_eq!(loaded.sections, [section]);
    assert!(loaded.folded.contains("k") && loaded.activity_notes);
    assert_eq!(rig.sent(), [], "these stay on this computer");
}

#[test]
fn sections_made_elsewhere_are_added_and_renamed_once_everyone_agrees() {
    let named = |id: &str, name: &str| SectionRef {
        id: id.into(),
        name: name.into(),
    };
    let mut sections = Vec::new();
    let both = [named("b", "Bee"), named("a", "Ay")];
    assert!(adopt_sections(&mut sections, both.iter()));
    let ids: Vec<_> = sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    let split = [named("a", "New"), named("a", "Ay")];
    assert!(!adopt_sections(&mut sections, split.iter()));
    let agreed = [named("a", "New"), named("a", "New")];
    assert!(adopt_sections(&mut sections, agreed.iter()));
    assert_eq!(sections[0].name, "New");
}

#[gpui::test]
fn the_recent_chat_opens_for_its_agent_without_a_list_read(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let tabs = |rig: &mut Rig| rig.act(|_, _, cx| cx.global::<Pcg>().0.tabs.len());
    let before = tabs(&mut rig);
    rig.choose(ProfileMenuKind::OpenRecentChat);
    assert_eq!(tabs(&mut rig), before + 1);
    let profile = rig.act(|_, _, cx| cx.global::<Pcg>().0.profile().to_owned());
    assert_eq!(profile, "alpha");
    assert_eq!(rig.sent(), [], "the chat was already known");
    assert_eq!(rig.toasts(), Vec::<String>::new());
    // The agent's connection is still opening: say so rather than do nothing.
    rig.choose(ProfileMenuKind::OpenChatTab);
    assert_eq!(rig.toasts(), ["Could not open alpha’s chat"]);
}

#[gpui::test]
fn the_own_chat_is_asked_for_in_its_agent(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.choose(ProfileMenuKind::OpenChatTab);
    let asked = rig.act(|_, _, cx| cx.global::<Pcg>().0.bot_pending().map(str::to_owned));
    assert_eq!(asked.as_deref(), Some("alpha"));
    assert_eq!(rig.toasts(), Vec::<String>::new());
}

#[gpui::test]
fn new_activity_is_announced_once_and_only_when_asked_for(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let finish = |rig: &mut Rig, id: &str| {
        rig.act(|_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.with_unread_owner_mut(|store| {
                    let ids = store.markers.entry("alpha".into()).or_default();
                    ids.push(id.to_owned());
                    store.revision += 1;
                });
            });
        });
        rig.act(tick);
    };
    finish(&mut rig, "s1");
    assert_eq!(rig.toasts(), Vec::<String>::new(), "off by default");
    rig.choose(ProfileMenuKind::SetActivityNotes(true));
    rig.act(tick);
    assert_eq!(rig.toasts(), Vec::<String>::new(), "old news stays quiet");
    finish(&mut rig, "s2");
    assert_eq!(rig.toasts(), ["ALPHA has new activity"]);
    rig.act(tick);
    assert_eq!(rig.toasts(), Vec::<String>::new());
}

#[gpui::test]
fn the_screen_opens_by_itself_only_when_asked_and_not_right_after_closing(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let start = json!({"type": "tool.start", "profile": "alpha",
                       "payload": {"name": "computer_use"}});
    let t0 = Instant::now();
    let tries = |rig: &mut Rig, secs: u64| {
        rig.event(start.clone());
        rig.act(|ws, w, cx| {
            tick_at(ws, t0 + Duration::from_secs(secs), w, cx);
            ws.live.agent_meta.screens.get("alpha").copied()
        })
    };
    assert_eq!(tries(&mut rig, 0), None, "the setting is off");
    rig.choose(ProfileMenuKind::SetScreenAutoOpen(true));
    assert_eq!(tries(&mut rig, 1), Some(t0 + Duration::from_secs(1)));
    let shown = |rig: &mut Rig| rig.act(|ws, _, _| ws.browser_pane.mode);
    assert_eq!(shown(&mut rig), RightPaneMode::BotScreen);
    assert_eq!(
        tries(&mut rig, 60),
        Some(t0 + Duration::from_secs(1)),
        "already open"
    );
    rig.act(|ws, _, cx| crate::workspace_actions::browser_pane::close_pane(ws, cx));
    assert_eq!(
        tries(&mut rig, 70),
        Some(t0 + Duration::from_secs(70)),
        "closed: not now"
    );
    assert_eq!(shown(&mut rig), RightPaneMode::Closed);
    tries(&mut rig, 101);
    assert_eq!(shown(&mut rig), RightPaneMode::BotScreen);
}

#[gpui::test]
fn a_waiting_chat_opens_from_the_hidden_list(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(|ws, _, _| ws.live.last_phase = Some(wings_protocol::core::Phase::Online));
    rig.choose(ProfileMenuKind::OpenChat("w1".into()));
    let shown = rig.act(|_, _, cx| {
        let client = &cx.global::<Pcg>().0;
        (client.profile().to_owned(), client.chat.stored.clone())
    });
    assert_eq!(shown, ("alpha".into(), "w1".into()), "{:?}", rig.toasts());
}
