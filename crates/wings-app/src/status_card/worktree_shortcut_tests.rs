//! Drive mounted workspace keys against the recording gateway, never a checkout.
use gpui::{EntityInputHandler, TestAppContext, size};
use wings_composer::model::StatusAction;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;
use wings_protocol::sidebar_model::PortalProject;
use wings_ui::scale::px;

use super::*;
use crate::keymap_glue::set_stored;
use crate::project_rpcs_ext::{begin_tree, on_tree};
use git::tests::Rig;

const KEY: &str = "secondary-shift-b";
const REMAP: &str = "secondary-shift-y";
const BASES: &str = "GET /api/git/base-branches?path=%2Fsrv%2Fwings&profile=default";

fn update<R>(rig: &mut Rig, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    rig.win.update(&mut rig.vcx, f).unwrap()
}

fn mounted(cx: &mut TestAppContext) -> Rig {
    let mut rig = Rig::new(cx);
    update(&mut rig, |ws, w, cx| {
        let http = ws.secondary.upstream().http_client().unwrap();
        // Bind the displayed tab to the same synthetic address as the strip. The
        // client's command sink is an in-memory channel, not a transport.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Setup;
            g.0.connect(http.connection().clone());
            g.0.phase = Phase::Online;
        });
        ws.project_client_now(cx);
        w.activate_window();
        w.focus(&ws.focus, cx);
        set_stored(None, cx);
    });
    rig.seen();
    rig
}

fn press(rig: &mut Rig, keys: &str, expected: &[&str]) {
    rig.vcx.simulate_keystrokes(keys);
    assert_eq!(rig.seen(), expected, "requests after {keys}");
}

fn dialog(rig: &mut Rig, path: &str) -> u64 {
    assert!(rig.vcx.debug_bounds("status-dialog").is_some());
    update(rig, |ws, w, cx| {
        let view = displayed_view_id(ws).unwrap();
        assert_eq!(ws.status_card.dialogs.len(), 1);
        let d = &ws.status_card.dialogs[&view];
        assert_eq!(d.kind, Kind::NewWorktree);
        assert_eq!(d.place.as_ref().unwrap().folder.path, path);
        assert!(d.input.as_ref().unwrap().focus_handle(cx).is_focused(w));
        d.draft
    })
}

fn closed(rig: &mut Rig) {
    assert!(rig.vcx.debug_bounds("status-dialog").is_none());
    assert!(update(rig, |ws, _, _| ws.status_card.dialogs.is_empty()));
}

/// Give another agent global selection, keeping this window pinned to the same chat.
fn select_elsewhere(rig: &mut Rig) -> tokio::sync::mpsc::UnboundedReceiver<Command> {
    update(rig, |ws, _, cx| {
        let mut connection = ws
            .secondary
            .upstream()
            .http_client()
            .unwrap()
            .connection()
            .clone();
        connection.token = "fixture".into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(connection);
        client.phase = Phase::Online;
        client.refresh_agents();
        let id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                _ => None,
            })
            .unwrap();
        let agent = |name| json!({"name":name,"canonical_session":null,"worker_session":null,"last_session":null});
        let profiles = json!({"profiles": [agent("default"), agent("birch")]});
        client.event(Event::Result {
            id,
            result: Ok(profiles),
        });
        ws.live.multi_window_pinned = true;
        let tab = std::mem::take(&mut cx.global_mut::<Pcg>().0.tabs[0]);
        client.tabs[0] = tab;
        assert!(client.new_agent_tab("birch"));
        client.phase = Phase::Online;
        client.tabs[client.selected].chat.cwd = Some("/srv/other".into());
        cx.set_global(Pcg(client));
        rx
    })
}

fn project_cwd(rig: &mut Rig, path: Option<&str>) {
    update(rig, |ws, _, cx| {
        cx.global_mut::<Pcg>().0.tabs[0].chat.cwd = path.map(str::to_owned);
        ws.project_client_now(cx);
    });
    rig.seen();
}

fn select_project(ws: &mut Ws, path: &str) {
    let row = |id: &str, path: &str| PortalProject {
        id: id.into(),
        name: id.into(),
        primary_path: Some(path.into()),
        ..Default::default()
    };
    let (_, rev) = begin_tree(ws, "default");
    on_tree(ws, "default", rev, &json!({"active_id":"chosen"}));
    ws.live.set_cached_projects(
        "default".into(),
        vec![row("other", "/srv/wings"), row("chosen", path)],
    );
}

#[gpui::test]
fn shortcut_uses_the_displayed_chat_once_and_escape_leaves_the_drawer_alone(
    cx: &mut TestAppContext,
) {
    let mut rig = mounted(cx);
    // Warm both candidates; the selected project must not outrank this chat.
    project_cwd(&mut rig, Some("/srv/project"));
    project_cwd(&mut rig, Some("/srv/wings"));
    update(&mut rig, |ws, w, cx| {
        select_project(ws, "/srv/project");
        ws.project_client_now(cx);
        ws.focus_composer(w, cx);
    });
    let mut commands = select_elsewhere(&mut rig);
    rig.seen();
    let mut other = std::iter::from_fn(|| commands.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { commands, .. } => Some(commands),
            _ => None,
        })
        .unwrap();
    while other.try_recv().is_ok() {}
    press(&mut rig, KEY, &[BASES]);
    let draft = dialog(&mut rig, "/srv/wings");
    assert!(commands.try_recv().is_err() && other.try_recv().is_err());
    assert!(
        rig.vcx.debug_bounds("worktree-project").is_some(),
        "displayed agent's projects"
    );
    press(&mut rig, "x secondary-shift-b", &[]);
    assert_eq!(dialog(&mut rig, "/srv/wings"), draft);
    press(&mut rig, "escape", &[]);
    closed(&mut rig);
    update(&mut rig, |ws, w, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.profile(), "birch");
        assert_eq!(ws.workspace.active_profile, "default");
        assert_ne!(Some(c.tabs[c.selected].view_id), displayed_view_id(ws));
        assert!(ws.workspace.composer.status_drawer_open);
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        assert!(ws.composer_input.read(cx).text().is_empty());
    });
}

#[gpui::test]
fn remap_and_clear_work_with_the_status_drawer_closed(cx: &mut TestAppContext) {
    let mut rig = mounted(cx);
    update(&mut rig, |ws, _, cx| {
        ws.workspace.composer.status_drawer_open = false;
        set_stored(Some(r#"{"workspace.newWorktree":["mod+shift+y"]}"#), cx);
    });
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
    press(&mut rig, REMAP, &[BASES]);
    dialog(&mut rig, "/srv/wings");
    press(&mut rig, "escape", &[]);
    closed(&mut rig);
    update(&mut rig, |ws, _, cx| {
        assert!(!ws.workspace.composer.status_drawer_open);
        set_stored(Some(r#"{"workspace.newWorktree":[]}"#), cx);
    });
    press(&mut rig, "secondary-shift-b secondary-shift-y", &[]);
    closed(&mut rig);
}

#[gpui::test]
fn only_the_selected_project_with_a_current_cached_repo_can_replace_a_missing_cwd(
    cx: &mut TestAppContext,
) {
    let mut rig = mounted(cx);
    project_cwd(&mut rig, Some("/srv/nested"));
    project_cwd(&mut rig, None);
    // The previous strip is still cached. It is not a fallback by itself.
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
    update(&mut rig, |ws, _, cx| {
        select_project(ws, "/srv/unverified");
        ws.project_client_now(cx);
    });
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
    update(&mut rig, |ws, _, cx| {
        select_project(ws, "/srv/nested");
        ws.project_client_now(cx);
    });
    press(
        &mut rig,
        KEY,
        &["GET /api/git/base-branches?path=%2Fsrv%2Fnested&profile=default"],
    );
    let draft = dialog(&mut rig, "/srv/nested");
    update(&mut rig, |ws, _, cx| ws.project_client_now(cx));
    assert_eq!(dialog(&mut rig, "/srv/nested"), draft);
    press(&mut rig, "escape", &[]);
    // The new root is a known repo, but not the one the retained row named.
    update(&mut rig, |ws, _, _| select_project(ws, "/srv/wings"));
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
}

#[gpui::test]
fn modal_and_marked_input_keep_their_keys_and_only_enter_confirms(cx: &mut TestAppContext) {
    let mut rig = mounted(cx);
    rig.act(StatusAction::ConvertBranch);
    assert_eq!(
        rig.seen(),
        ["GET /api/git/branches?path=%2Fsrv%2Fwings&profile=default"]
    );
    press(&mut rig, KEY, &[]);
    assert!(update(&mut rig, |ws, _, _| ws
        .status_card
        .dialogs
        .values()
        .any(|d| d.kind == Kind::ConvertBranch)));
    press(&mut rig, "escape", &[]);
    closed(&mut rig);
    update(&mut rig, |ws, w, cx| {
        ws.focus_composer(w, cx);
        ws.composer_input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "ni", None, w, cx)
        });
    });
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
    update(&mut rig, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            assert!(i.marked_range().is_some());
            i.replace_text_in_range(None, "", w, cx);
        });
    });
    press(&mut rig, KEY, &[BASES]);
    dialog(&mut rig, "/srv/wings");
    // "full" makes the recorder return a disk-space question, never a new checkout.
    press(&mut rig, "f u l l", &[]);
    rig.vcx.simulate_keystrokes("enter");
    let calls = rig.seen();
    let posts: Vec<_> = calls.iter().filter(|c| c.starts_with("POST ")).collect();
    let body = json!({"base":"main", "branch":"full", "name":"full", "path":"/srv/wings"});
    assert_eq!(posts.len(), 1);
    let sent = posts[0]
        .strip_prefix("POST /api/git/worktree/add?profile=default ")
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(sent).unwrap(), body);
    assert!(rig.vcx.debug_bounds("worktree-low-disk").is_some());
}

#[gpui::test]
fn a_retired_or_unprojected_owner_cannot_use_the_previous_strip(cx: &mut TestAppContext) {
    let mut rig = mounted(cx);
    // Both paths have a positive cache entry. Only the displayed one is eligible.
    project_cwd(&mut rig, Some("/srv/second"));
    update(&mut rig, |_, _, cx| {
        cx.global_mut::<Pcg>().0.tabs[0].chat.cwd = Some("/srv/wings".into());
    });
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
    update(&mut rig, |ws, _, cx| ws.project_client_now(cx));
    press(&mut rig, KEY, &[BASES]);
    dialog(&mut rig, "/srv/wings");
    press(&mut rig, "escape", &[]);
    update(&mut rig, |ws, _, _| ws.live.connection_generation += 1);
    press(&mut rig, KEY, &[]);
    closed(&mut rig);
}

#[gpui::test]
fn escape_dismisses_the_dialog_before_the_narrow_sidebar(cx: &mut TestAppContext) {
    let mut rig = mounted(cx);
    rig.vcx.simulate_resize(size(px(900.), px(800.)));
    update(&mut rig, |ws, w, cx| ws.focus_composer(w, cx));
    press(&mut rig, "secondary-b", &[]);
    assert!(update(&mut rig, |ws, w, _| ws.shell.narrow.sheet.is_some()
        && ws.focus.is_focused(w)));
    press(&mut rig, KEY, &[BASES]);
    dialog(&mut rig, "/srv/wings");
    press(&mut rig, "escape", &[]);
    closed(&mut rig);
    assert!(update(&mut rig, |ws, w, _| ws.shell.narrow.sheet.is_some()
        && ws.focus.is_focused(w)));
    press(&mut rig, "escape", &[]);
    assert!(update(&mut rig, |ws, w, cx| ws
        .shell
        .narrow
        .sheet
        .is_none()
        && ws.composer_input.focus_handle(cx).is_focused(w)));
}

#[gpui::test]
fn a_worktree_chat_uses_the_confirming_windows_agent(cx: &mut TestAppContext) {
    let mut rig = mounted(cx);
    project_cwd(&mut rig, Some("/srv/wings"));
    let _commands = select_elsewhere(&mut rig);
    rig.seen();
    rig.vcx.simulate_keystrokes(KEY);
    rig.wait();
    dialog(&mut rig, "/srv/wings");
    rig.vcx.simulate_keystrokes("n e w enter");
    let calls = rig.seen();
    let agent = update(&mut rig, |_, _, cx| {
        let c = &cx.global::<Pcg>().0;
        c.tabs.iter().find_map(|t| {
            let d = t.draft_directory.as_ref()?;
            (d.path == "/srv/wings/.worktrees/new").then(|| (t.profile.clone(), d.profile.clone()))
        })
    });
    assert_eq!(
        agent,
        Some(("default".into(), "default".into())),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|s| s.starts_with("POST /api/git/worktree/add?profile=default ")),
        "{calls:?}"
    );
}
