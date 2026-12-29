//! How many subagents each chat row says are running (`portal-row-indicator.ts:28-45`), with the
//! counts coming in as the gateway sends them.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::core::subagents::parse_live_work_roster;
use wings_shell::model::ShellState;
use wings_sidebar::fleet_state::RemoteChats;
use wings_sidebar::model::{ChatRowModel, SessionDotState as Dot, encode_fleet_agent_target};

use super::RowWork;
use crate::fixture_loader::LoadedWorkspace;
use crate::install_test_guards;
use crate::live_client::LiveState;
use crate::live_project::{project_client_at, subagent_sidebar_sync::parse_sessions_snapshot};
use crate::upstream::GatewayPortalUpstream;

type Rx = UnboundedReceiver<Command>;

struct Rig {
    client: Client,
    home: Rx,
    lab: Option<(u64, Rx)>,
    now: Instant,
    live: LiveState,
    ws: LoadedWorkspace,
    shell: ShellState,
}

fn agent(name: &str) -> Value {
    json!({"name": name, "last_session": null, "canonical_session": null, "worker_session": null})
}

fn rpcs(rx: &mut Rx) -> Vec<(u64, String)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { id, method, .. } => Some((id, method)),
            _ => None,
        })
        .collect()
}

impl Rig {
    fn new(sessions: Value) -> Self {
        install_test_guards();
        let (tx, home) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18655".into(),
            token: ["test", "tok"].join("-"),
            oauth: false,
            profile: "default".into(),
        });
        let mut rig = Self {
            client,
            home,
            lab: None,
            // Reads are sent before the events a test tells next.
            now: Instant::now() - Duration::from_secs(3600),
            live: LiveState::new(GatewayPortalUpstream::offline().shared_client()),
            ws: LoadedWorkspace::empty(None),
            shell: ShellState::default(),
        };
        rig.connect(&sessions);
        rig
    }

    /// Connects, and answers the reads of a connection with `sessions` and two agents.
    fn connect(&mut self, sessions: &Value) {
        self.client.event(Event::Connecting(String::new()));
        self.client.event(Event::Connected);
        // One answer can lead to the next read.
        loop {
            let asked = rpcs(&mut self.home);
            if asked.is_empty() {
                return;
            }
            for (id, method) in asked {
                let result = match method.as_str() {
                    "session.list" => json!({"sessions": sessions}),
                    "profiles.list" => json!({"profiles": [agent("default"), agent("lab")]}),
                    _ => continue,
                };
                let result = Ok(result);
                self.client.event(Event::Result { id, result });
            }
        }
    }

    /// Opens a chat of agent `lab`, which has a socket of its own.
    fn open_lab(&mut self) {
        assert!(self.client.new_agent_tab("lab"));
        let fork = std::iter::from_fn(|| self.home.try_recv().ok()).find_map(|c| match c {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        });
        let (slot, commands) = fork.expect("a socket for lab");
        for event in [Event::Connecting(String::new()), Event::Connected] {
            let event = Box::new(event);
            self.client.event(Event::Agent { slot, event });
        }
        self.lab = Some((slot, commands));
        self.client.select(0);
    }

    /// One round of `subagent.roster`, answered with `(agent, chat, count)`. Returns how many
    /// requests it took.
    fn roster(&mut self, counts: &[(&str, &str, usize)]) -> usize {
        self.now += Duration::from_secs(10);
        let mut agents = vec!["default".to_owned()];
        agents.extend(self.lab.as_ref().map(|_| "lab".to_owned()));
        rpcs(&mut self.home);
        self.client.refresh_live_work_rosters(&agents, self.now);
        let of = |agent: &str| {
            let rows = counts.iter().filter(|(a, ..)| *a == agent);
            let rows: Vec<Value> = rows
                .map(|(_, id, n)| {
                    let task = |i| json!({"subagent_id": format!("{id}-{i}"), "goal": "Scan", "status": "running", "started_at": 1.0});
                    let tasks: Vec<Value> = (0..*n).map(task).collect();
                    json!({"session_id": id, "subagents": n, "background": 0, "tasks": tasks})
                })
                .collect();
            Ok(json!({"sessions": rows}))
        };
        let mut sent = 0;
        for (id, method) in rpcs(&mut self.home) {
            assert_eq!(method, "subagent.roster");
            let result = of("default");
            self.client.event(Event::Result { id, result });
            sent += 1;
        }
        if let Some((slot, rx)) = &mut self.lab {
            for (id, _) in rpcs(rx).into_iter().filter(|r| r.1 == "subagent.roster") {
                let event = Box::new(Event::Result {
                    id,
                    result: of("lab"),
                });
                self.client.event(Event::Agent { slot: *slot, event });
                sent += 1;
            }
        }
        sent
    }

    /// Pins chats of agent `lab`, as its own list names them.
    fn pin_lab(&mut self, sessions: Value) {
        let (pins, rows) = parse_sessions_snapshot(&json!({"sessions": sessions}));
        self.live.dirty_refresh.session_meta.replace("lab", rows);
        self.live.cached_pinned.insert("lab".into(), pins);
    }

    fn project(&mut self) {
        // One fixed minute, so that no age label changes meanwhile.
        let at = 1_797_550_200;
        project_client_at(
            &self.client,
            &mut self.live,
            &mut self.ws,
            &mut self.shell,
            at,
        );
    }

    /// The first row of `id` that belongs to `agent`.
    fn row(&mut self, agent: &str, id: &str) -> ChatRowModel {
        self.project();
        let mut found = None;
        self.ws.sidebar.visit_all_rows_mut(|r| {
            let owner = r.profile.as_deref().unwrap_or("default");
            if found.is_none() && owner == agent && r.id == id {
                found = Some(r.clone());
            }
        });
        found.unwrap_or_else(|| panic!("no row {agent}/{id}"))
    }

    fn says(&mut self, agent: &str, id: &str) -> (Dot, Option<String>) {
        let row = self.row(agent, id);
        let label = row.effective_status_label().map(str::to_owned);
        (row.effective_dot_state(), label)
    }

    /// A `subagent.*` event for the front chat.
    fn child(&mut self, runtime: &str, kind: &str, id: &str, status: &str) {
        let payload =
            json!({"subagent_id": id, "goal": "Scan", "status": status, "delegation_id": "d1"});
        let params = json!({"type": kind, "session_id": runtime, "payload": payload});
        let method = "event".into();
        self.client.event(Event::Notification { method, params });
    }
}

fn working(label: &str) -> (Dot, Option<String>) {
    (Dot::Working, Some(label.to_owned()))
}

fn busy() -> Value {
    json!([
        {"id": "s-busy", "title": "Security scan", "running": true, "last_active": 30.0},
        {"id": "s-done", "title": "Optimize", "running": false, "last_active": 20.0},
        {"id": "s-idle", "title": "Notes", "running": false, "last_active": 10.0}
    ])
}

#[test]
fn a_working_chat_that_was_never_opened_counts_its_subagents_down_to_working() {
    let mut rig = Rig::new(busy());
    assert_eq!(rig.says("default", "s-busy"), working("Working"));
    rig.roster(&[("default", "s-busy", 8), ("default", "s-done", 2)]);
    assert_eq!(rig.says("default", "s-busy"), working("8 subagents"));
    let done = (Dot::Delegating, Some("2 subagents".to_owned()));
    assert_eq!(rig.says("default", "s-done"), done);
    assert_eq!(rig.says("default", "s-idle"), (Dot::Idle, None));
    rig.roster(&[("default", "s-busy", 1)]);
    assert_eq!(rig.says("default", "s-busy"), working("1 subagent"));
    assert_eq!(rig.says("default", "s-done"), (Dot::Idle, None));
    rig.roster(&[]);
    assert_eq!(rig.says("default", "s-busy"), working("Working"));
}

#[test]
fn simple_mode_says_how_many_are_running() {
    let mut rig = Rig::new(busy());
    rig.ws.sidebar.fleet.simple = true;
    rig.roster(&[("default", "s-busy", 8), ("default", "s-done", 1)]);
    assert_eq!(rig.says("default", "s-busy"), working("8 running"));
    let done = (Dot::Delegating, Some("1 running".to_owned()));
    assert_eq!(rig.says("default", "s-done"), done);
}

#[test]
fn a_question_and_unread_say_what_they_said_before() {
    let mut rig = Rig::new(json!([
        {"id": "s-ask", "title": "Deploy", "running": true, "last_active": 30.0},
        {"id": "s-new", "title": "Report", "unread": true, "last_active": 20.0}
    ]));
    rig.client.tabs[0].chat.stored = "s-ask".into();
    let question = json!({"command": "ls"});
    rig.client.tabs[0]
        .chat
        .ask(json!("q-1"), None, true, question);
    rig.roster(&[("default", "s-ask", 3)]);
    let row = rig.row("default", "s-ask");
    assert_eq!(row.effective_dot_state(), Dot::NeedsInput);
    assert_eq!(row.effective_status_label(), Some("Needs input"));
    assert_eq!(rig.says("default", "s-new"), (Dot::Unread, None));
}

#[test]
fn equal_chat_ids_of_two_agents_never_share_a_count() {
    let mut rig = Rig::new(json!([{"id": "same", "title": "Here", "running": true}]));
    rig.open_lab();
    rig.pin_lab(json!([{"id": "same", "title": "There", "pinned": true, "profile": "lab"}]));
    rig.roster(&[("lab", "same", 5)]);
    assert_eq!(rig.says("default", "same"), working("Working"));
    let there = (Dot::Delegating, Some("5 subagents".to_owned()));
    assert_eq!(rig.says("lab", "same"), there);
    rig.roster(&[("default", "same", 2)]);
    assert_eq!(rig.says("default", "same"), working("2 subagents"));
    assert_eq!(rig.says("lab", "same"), (Dot::Idle, None));
}

#[test]
fn a_chat_on_another_machine_has_its_own_count() {
    let mut rig = Rig::new(json!([{"id": "same", "title": "Here", "running": true}]));
    let row = |id: &str| ChatRowModel {
        id: id.into(),
        profile: Some("default".into()),
        ..ChatRowModel::default()
    };
    let key = encode_fleet_agent_target("studio", "default");
    let mut chats = Some(vec![row("same"), row("quiet")]);
    let mut say = |n: usize| {
        let rows = json!({"sessions": [{"session_id": "same", "subagents": n}]});
        let entries = parse_live_work_roster(&rows);
        rig.client
            .set_owner_roster_entries("studio", "default", entries);
        assert_eq!(rig.says("default", "same"), working("Working"));
        let sidebar = &mut rig.ws.sidebar;
        if let Some(chats) = chats.take() {
            let chats = RemoteChats::Loaded(chats);
            sidebar.fleet.chats.insert(key.clone(), chats);
        }
        RowWork::new(&rig.client, "local", "default", false).hydrate_kept(&mut rig.ws.sidebar);
        let Some(RemoteChats::Loaded(rows)) = rig.ws.sidebar.fleet.chats.get(&key) else {
            panic!("chats of studio");
        };
        assert_eq!(rows[1].effective_dot_state(), Dot::Idle);
        let label = rows[0].effective_status_label().map(str::to_owned);
        chats = Some(rows.clone());
        (rows[0].effective_dot_state(), label)
    };
    assert_eq!(say(6), (Dot::Delegating, Some("6 subagents".to_owned())));
    assert_eq!(say(0), (Dot::Idle, None));
}

#[test]
fn the_count_comes_back_after_a_reconnect() {
    let mut rig = Rig::new(busy());
    rig.roster(&[("default", "s-busy", 8)]);
    rig.project();
    rig.client.event(Event::Disconnected("gone".into()));
    rig.project();
    rig.client.force_reconnect();
    rig.connect(&busy());
    assert_eq!(rig.says("default", "s-busy"), working("Working"));
    rig.roster(&[("default", "s-busy", 6)]);
    assert_eq!(rig.says("default", "s-busy"), working("6 subagents"));
}

#[test]
fn an_open_chat_counts_down_with_its_events_not_with_the_next_read() {
    let mut rig = Rig::new(busy());
    rig.client.tabs[0].chat.stored = "s-busy".into();
    rig.client.tabs[0].chat.id = "run-1".into();
    rig.client.tabs[0].chat.busy = true;
    // The read names two children as `s-busy-0` and `s-busy-1`; a third starts after it.
    rig.roster(&[("default", "s-busy", 2)]);
    assert_eq!(rig.says("default", "s-busy"), working("2 subagents"));
    rig.child("run-1", "subagent.start", "s-busy-2", "running");
    assert_eq!(rig.says("default", "s-busy"), working("3 subagents"));
    rig.child("run-1", "subagent.start", "s-busy-0", "running");
    rig.child("run-1", "subagent.complete", "s-busy-0", "completed");
    assert_eq!(rig.says("default", "s-busy"), working("2 subagents"));
    for id in ["s-busy-1", "s-busy-2"] {
        rig.child("run-1", "subagent.start", id, "running");
        rig.child("run-1", "subagent.complete", id, "completed");
    }
    assert_eq!(rig.says("default", "s-busy"), working("Working"));
}

#[test]
fn segments_of_one_chat_add_up_and_search_hits_say_the_same() {
    let mut rig = Rig::new(json!([{
        "id": "tip", "title": "Long chat", "running": true,
        "_lineage_root_id": "root", "_lineage_ids": ["root", "tip"]
    }]));
    let hit = |id: &str, archived_tag: bool| ChatRowModel {
        id: id.into(),
        title: "Found".into(),
        profile: Some("default".into()),
        status_label: archived_tag.then(|| "Archived".to_owned()),
        archived_tag,
        ..ChatRowModel::default()
    };
    rig.ws.sidebar.chat_list.search.rows = vec![hit("s-old", false), hit("s-kept", true)];
    rig.roster(&[
        ("default", "root", 1),
        ("default", "tip", 2),
        ("default", "s-old", 4),
    ]);
    assert_eq!(rig.says("default", "tip"), working("3 subagents"));
    let hit = (Dot::Delegating, Some("4 subagents".to_owned()));
    assert_eq!(rig.says("default", "s-old"), hit);
    rig.roster(&[]);
    assert_eq!(rig.says("default", "s-old"), (Dot::Idle, None));
    let kept = &rig.ws.sidebar.chat_list.search.rows[1];
    assert_eq!(kept.status_label.as_deref(), Some("Archived"));
}

#[test]
fn an_unchanged_count_neither_asks_more_nor_changes_the_sidebar() {
    let mut rig = Rig::new(busy());
    let counts = [("default", "s-busy", 8), ("default", "s-done", 2)];
    // The first passes also settle the list of agents.
    for _ in 0..2 {
        assert_eq!(rig.roster(&counts), 1);
        rig.project();
    }
    let built = rig.live.project_cache.stats.sidebar_misses;
    for _ in 0..5 {
        assert_eq!(rig.roster(&counts), 1);
        rig.project();
    }
    assert_eq!(rig.live.project_cache.stats.sidebar_misses, built);
    assert_eq!(rig.says("default", "s-busy"), working("8 subagents"));
    let ids: HashSet<String> = rpcs(&mut rig.home).into_iter().map(|r| r.1).collect();
    assert!(ids.is_empty(), "{ids:?}");
}
