use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::remote_owner;
use wings_sidebar::model::{
    ProfileMenuAction, ProfileMenuKind, SidebarAction, encode_fleet_agent_target,
};

use super::super::Pcg;
use crate::globals::register_globals;
use crate::plugin_decisions::set_bot_mode_override_for_test;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

struct BotModeGuard;

impl Drop for BotModeGuard {
    fn drop(&mut self) {
        set_bot_mode_override_for_test(None);
    }
}

fn force_bot_mode(on: bool) -> BotModeGuard {
    set_bot_mode_override_for_test(Some(on));
    BotModeGuard
}

fn take_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> (u64, Value) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == want
        {
            return (id, params);
        }
    }
    panic!("expected rpc {want}");
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>, want: &str) -> Vec<(u64, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == want
        {
            out.push((id, params));
        }
    }
    out
}

fn take_fork(rx: &mut UnboundedReceiver<Command>) -> (u64, UnboundedReceiver<Command>) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { slot, commands } = cmd {
            return (slot, commands);
        }
    }
    panic!("expected Command::Fork");
}

fn setup_with_profiles(
    cx: &mut TestAppContext,
    profiles: Value,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18649".into(),
        token: "tok".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    let (roster_id, _) = take_rpc(&mut rx, "profiles.list");
    client.event(Event::Result {
        id: roster_id,
        result: Ok(json!({ "profiles": profiles })),
    });
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.stored = "sess-1".into();
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.sync_from_client(w, cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

#[gpui::test]
fn roster_descriptions_sync_with_ui_meta_precedence_and_survive_prefs_load(
    cx: &mut TestAppContext,
) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, _rx) = setup_with_profiles(
        cx,
        json!([
            {
                "name": "default",
                "display_name": "Hermes",
                "is_default": true,
                "last_session": null,
                "canonical_session": null,
                "worker_session": null,
                "description": "row fallback",
                "ui_meta": {"hermes-bots": {"description": "  Primary coordinator  "}}
            },
            {
                "name": "birch",
                "display_name": "Birch",
                "last_session": null,
                "canonical_session": null,
                "worker_session": null,
                "description": "Builds releases"
            },
            {
                "name": "empty",
                "display_name": "Empty",
                "last_session": null,
                "canonical_session": null,
                "worker_session": null,
                "description": "   "
            }
        ]),
    );
    let tmp =
        std::env::temp_dir().join(format!("wings-agentopen-prefs-{}.json", std::process::id()));
    let _ = std::fs::write(
        &tmp,
        r#"{"agent_sections":{"sections":[],"folded":[],"activity":true}}"#,
    );
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(
            ws.workspace
                .sidebar
                .bots
                .descriptions
                .get("default")
                .map(String::as_str),
            Some("Primary coordinator")
        );
        assert_eq!(
            ws.workspace
                .sidebar
                .bots
                .descriptions
                .get("birch")
                .map(String::as_str),
            Some("Builds releases")
        );
        assert!(!ws.workspace.sidebar.bots.descriptions.contains_key("empty"));

        // Loading saved agent-sections prefs must preserve synced descriptions.
        ws.live.agent_meta.prefs_path = Some(tmp.clone());
        crate::agent_meta_glue::tick(ws, w, cx);
        assert!(
            ws.workspace.sidebar.bots.activity_notes,
            "prefs file loaded"
        );
        assert_eq!(
            ws.workspace
                .sidebar
                .bots
                .descriptions
                .get("default")
                .map(String::as_str),
            Some("Primary coordinator")
        );
        assert_eq!(
            ws.workspace
                .sidebar
                .bots
                .descriptions
                .get("birch")
                .map(String::as_str),
            Some("Builds releases")
        );
    })
    .unwrap();
    let _ = std::fs::remove_file(&tmp);
}

#[gpui::test]
fn remote_open_in_new_tab_menu_action_opens_beside_current_tab(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_with_profiles(
        cx,
        json!([{"name": "default", "display_name": "Hermes", "is_default": true, "last_session": null, "canonical_session": null, "worker_session": null}]),
    );
    let key = encode_fleet_agent_target("lab-menu-tab", "ops");
    remote_owner::register(
        &key,
        &Connection {
            profile: "ops".into(),
            url: "http://127.0.0.1:18652".into(),
            oauth: false,
            token: "rtok".into(),
        },
    );
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(
            SidebarAction::ProfileMenu(ProfileMenuAction {
                connection_id: Some("lab-menu-tab".into()),
                profile: Some("ops".into()),
                kind: ProfileMenuKind::OpenChatTab,
            }),
            w,
            cx,
        );
    })
    .unwrap();
    let (slot, mut rrx) = take_fork(&mut rx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Agent {
            slot,
            event: Box::new(Event::Connecting(String::new())),
        });
        c.event(Event::Agent {
            slot,
            event: Box::new(Event::Connected),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        let _ = ws.poll_pending_bot_open(w, cx);
    })
    .unwrap();
    let (list_id, params) = take_rpc(&mut rrx, "session.list");
    assert_eq!(params["profile"], "ops");
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Agent {
            slot,
            event: Box::new(Event::Result {
                id: list_id,
                result: Ok(json!({
                    "scope": "stored",
                    "sessions": [{"id": "r-root", "session_id": "r-tip", "resolved_id": "r-tip", "root_title": "Bot Chat", "title": ""}]
                })),
            }),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        let _ = ws.poll_pending_bot_open(w, cx);
    })
    .unwrap();
    let (res_id, _) = take_rpc(&mut rrx, "session.resume");
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Agent {
            slot,
            event: Box::new(Event::Result {
                id: res_id,
                result: Ok(json!({
                    "session_id": "r-tip",
                    "stored_session_id": "r-tip",
                    "subscription_id": "r-sub",
                    "messages": []
                })),
            }),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.poll_pending_bot_open(w, cx));
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 2, "remote Open in new tab keeps current tab");
        assert_eq!(c.tabs[0].chat.id, "sess-1");
        assert_eq!(c.tabs[1].profile, key);
        assert_eq!(c.tabs[1].bot_root.as_deref(), Some("r-root"));
    });
}

#[gpui::test]
fn fronting_busy_bot_chat_from_sidebar_refreshes_once_idle_without_dropping_draft(
    cx: &mut TestAppContext,
) {
    let _bot = force_bot_mode(true);
    let (win, mut vcx, mut rx) = setup_with_profiles(
        cx,
        json!([{"name": "default", "display_name": "Hermes", "is_default": true, "last_session": null, "canonical_session": null, "worker_session": null}]),
    );
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.id = "bot-t".into();
        c.tabs[0].chat.stored = "bot-t".into();
        c.tabs[0].chat.subscription = "bot-s".into();
        c.tabs[0].bot_root = Some("bot-r".into());
        c.tabs[0].chat.busy = true;
        c.tabs[0].draft = "unsent reply".into();
        assert!(c.new_agent_tab("default"));
        c.tabs[1].chat.id = "side-1".into();
        c.tabs[1].chat.stored = "side-1".into();
    });
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    while rx.try_recv().is_ok() {}

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0, "busy Bot Chat fronted immediately");
        assert_eq!(c.tabs[0].draft, "unsent reply");
    });
    assert!(
        drain_rpcs(&mut rx, "session.resume").is_empty(),
        "must not interrupt active turn with session.resume"
    );

    // Once busy clears, poll_pending_bot_open flushes the deferred refresh once.
    cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[0].chat.busy = false);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.poll_pending_bot_open(w, cx));
    })
    .unwrap();
    let resumes = drain_rpcs(&mut rx, "session.resume");
    assert_eq!(resumes.len(), 1);
    assert_eq!(resumes[0].1["session_id"], "bot-t");
    cx.update(|cx| assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "unsent reply"));
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.poll_pending_bot_open(w, cx));
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx, "session.resume").is_empty());
}
