use crate::workspace_actions::session_actions::MOVE_PROJECT_FAILED;
use std::cell::RefCell;
use std::rc::Rc;

use gpui::{VisualTestContext as Vcx, WindowHandle, point, px};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_i18n::generated::strings as s;
use wings_protocol::api::Command;
use wings_protocol::core::{Client, Phase};
use wings_protocol::sidebar_model::PortalProject;
use wings_shell::model::ToastTone as TT;
use wings_sidebar::model::{
    ProfileMenuAction, ProfileMenuKind, ProjectRowModel, SidebarAction as SA,
};

use super::super::archive_undo::tests::{self as ht, MockServer, Reply, SNAP_JSON};
use super::*;
use crate::export_unopened_glue::{active_claim_count, export_unopened_session_with};
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<Ws>;

fn open_ws_with(
    cx: &mut gpui::TestAppContext,
    base: Lw,
    mode: CM,
    cli: Option<Client>,
    opts: RuntimeOptions,
) -> Win {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(Pcg(c));
        }
    });
    cx.add_window(|_, cx| Ws::from_loaded(base, mode, opts, cx))
}

pub(super) fn open_ws(
    cx: &mut gpui::TestAppContext,
    base: Lw,
    mode: CM,
    cli: Option<Client>,
) -> Win {
    open_ws_with(cx, base, mode, cli, RuntimeOptions::default())
}

fn drain_rpc_methods(rx: &mut UnboundedReceiver<Command>) -> Vec<String> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, .. } => Some(method),
            _ => None,
        })
        .collect()
}

fn has_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> bool {
    drain_rpc_methods(rx).iter().any(|m| m == want)
}

pub(super) fn take_all_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, params, .. } => Some((method, params)),
            _ => None,
        })
        .collect()
}

pub(super) fn wait_toast(vcx: &mut Vcx, win: Win) {
    ht::wait_until(vcx, |c| {
        !win.read_with(c, |w, _| w.shell.toasts.is_empty()).unwrap()
    });
}

pub(super) fn seed_project_with_path(ws: &mut Ws, id: &str, name: &str, path: Option<&str>) {
    let row = ProjectRowModel {
        id: id.into(),
        name: name.into(),
        ..Default::default()
    };
    ws.workspace.sidebar.projects.push(row);
    ws.live.cached_projects.insert(
        "default".into(),
        vec![PortalProject {
            id: id.into(),
            name: name.into(),
            primary_path: path.map(str::to_owned),
            ..Default::default()
        }],
    );
}

#[test]
fn classify_patch_response_distinguishes_supported_unsupported_and_errors() {
    use SessionMutationError::{Conflict, Failed};

    assert_eq!(
        classify_patch_response(200, br#"{"ok":true,"project_id":"p-1"}"#),
        Ok(MovePatchOutcome::Updated)
    );
    assert_eq!(
        classify_patch_response(
            200,
            br#"{"ok":true,"project_membership":{"state":"detached"}}"#
        ),
        Ok(MovePatchOutcome::Updated)
    );
    assert_eq!(
        classify_patch_response(200, br#"{"ok":true}"#),
        Ok(MovePatchOutcome::UpdatedWithoutMembership)
    );
    for (status, body) in [
        (405, br#"{}"#.as_slice()),
        (501, br#"{}"#.as_slice()),
        (404, br#"{"detail":"No such API endpoint"}"#.as_slice()),
        (400, br#"{"error":"invalid_params"}"#.as_slice()),
        (
            422,
            br#"{"detail":"extra_forbidden: project_membership"}"#.as_slice(),
        ),
        (422, br#"{"detail":"unknown field"}"#.as_slice()),
    ] {
        assert!(
            matches!(
                classify_patch_response(status, body),
                Ok(MovePatchOutcome::Unsupported(_))
            ),
            "expected Unsupported for status={status} body={}",
            String::from_utf8_lossy(body)
        );
    }
    assert_eq!(
        classify_patch_response(400, br#"{"error":"invalid_project"}"#),
        Err(Failed("project move returned HTTP 400".into()))
    );
    assert_eq!(
        classify_patch_response(404, br#"{"detail":"Session not found"}"#),
        Err(Failed("Session no longer exists".into()))
    );
    assert_eq!(classify_patch_response(409, b""), Err(Conflict));
    assert_eq!(
        classify_patch_response(500, b""),
        Err(Failed("project move returned HTTP 500".into()))
    );
    assert_eq!(
        classify_patch_response(403, b""),
        Err(Failed("project move returned HTTP 403".into()))
    );
}

#[gpui::test]
fn move_live_falls_back_only_when_project_membership_is_unsupported(cx: &mut gpui::TestAppContext) {
    let sn = || Reply::new("200 OK", SNAP_JSON);
    let srv = MockServer::start(vec![
        // 1. Supporting backend (returns project_id): must NOT invoke workspace move.
        sn(),
        Reply::new("200 OK", r#"{"ok":true,"project_id":"p-1"}"#),
        // 2. Supporting backend rejecting invalid_project: must NOT invoke workspace move.
        sn(),
        Reply::new("400 Bad Request", r#"{"error":"invalid_project"}"#),
        // 3. Conflict 409: must NOT invoke workspace move.
        sn(),
        Reply::new("409 Conflict", r#"{"detail":"revision_conflict"}"#),
        // 4. Older backend rejecting project_membership (422): MUST invoke move_session_workspace.
        sn(),
        Reply::new(
            "422 Unprocessable Entity",
            r#"{"detail":"extra_forbidden: project_membership"}"#,
        ),
        // 5. Older backend returning 200 without project_id/project_membership: MUST fall back when cwd exists.
        sn(),
        Reply::new("200 OK", r#"{"ok":true}"#),
        // 6. Older backend returning 501 for No project (None): cannot move cwd, toasts failure.
        sn(),
        Reply::new("501 Not Implemented", r#"{"detail":"not implemented"}"#),
    ]);

    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();

    win.update(&mut vcx, |ws, _, cx| {
        seed_project_with_path(ws, "p-1", "Alpha", Some("/tmp/alpha-repo"));
        ws.live.connection_generation = 1;
        ht::bind_http(ws, &srv.url, "tok-secret-move");
        ws.move_session_to_project_live("s-sup".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    wait_toast(&mut vcx, win);
    let rpcs = take_all_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .all(|(m, _)| m != "session.resume" && m != "session.mutate")
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.shell.toasts.last().unwrap().tone, TT::Success);
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-inv".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    wait_toast(&mut vcx, win);
    assert!(!has_rpc(&mut rx, "session.resume"));

    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.shell.toasts.last().unwrap().title, MOVE_PROJECT_FAILED);
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-409".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    wait_toast(&mut vcx, win);
    assert!(!has_rpc(&mut rx, "session.resume"));

    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-422".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    let mut rpcs_422 = Vec::new();
    ht::wait_until(&mut vcx, |_| {
        rpcs_422.extend(take_all_rpcs(&mut rx));
        rpcs_422
            .iter()
            .any(|(m, p)| m == "session.resume" && p["session_id"] == "s-422")
    });

    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-bare200".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    let mut rpcs_200 = Vec::new();
    ht::wait_until(&mut vcx, |_| {
        rpcs_200.extend(take_all_rpcs(&mut rx));
        rpcs_200
            .iter()
            .any(|(m, p)| m == "session.resume" && p["session_id"] == "s-bare200")
    });

    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-none".into(), None, cx);
    })
    .unwrap();
    srv.skip_pair();
    wait_toast(&mut vcx, win);
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.toasts.last().unwrap().title, MOVE_PROJECT_FAILED);
    })
    .unwrap();
    srv.finish();
}

#[gpui::test]
fn export_unopened_paginates_caps_bytes_dedups_and_releases_claim_on_close(
    cx: &mut gpui::TestAppContext,
) {
    let (gated, rel) = Reply::gated(
        "200 OK",
        r#"{"messages":[{"role":"user","content":"After close"}]}"#,
    );
    let (gated_stale, rel_stale) = Reply::gated(
        "200 OK",
        r#"{"messages":[{"role":"user","content":"Stale"}]}"#,
    );
    let srv = MockServer::start(vec![
        // 1. Two-page transcript.
        Reply::new(
            "200 OK",
            r#"{"title":"Remote Plan","messages":[{"role":"user","content":"One"},{"role":"assistant","content":"Two"}],"pagination":{"limit":2,"has_more":true}}"#,
        ),
        Reply::new(
            "200 OK",
            r#"{"messages":[{"role":"user","content":"Three"}],"pagination":{"limit":2,"has_more":false}}"#,
        ),
        // 2. Legacy single-page transcript without `pagination`.
        Reply::new(
            "200 OK",
            r#"{"messages":[{"role":"user","content":"Legacy"}]}"#,
        ),
        // 3. Oversized payload (tested with max_bytes = 32).
        Reply::new(
            "200 OK",
            r#"{"messages":[{"role":"user","content":"This payload exceeds thirty-two bytes easily"}]}"#,
        ),
        // 4. Stale connection generation.
        gated_stale,
        // 5. Window closed mid-fetch (deduped second request never hits server).
        gated,
    ]);

    // Fixture mode still reports Export unavailable / Open this chat.
    let fx = open_ws(cx, Lw::empty(None), CM::Fixture, None);
    let mut fcx = Vcx::from_window(fx.into(), cx);
    fx.update(&mut fcx, |ws, w, cx| {
        ws.handle_sidebar_action(SA::ExportSession("missing".into()), w, cx);
        let t = ws.shell.toasts.last().expect("toast");
        assert_eq!(t.title, "Export unavailable");
        assert_eq!(
            t.message.as_deref(),
            Some("Open this chat before exporting it.")
        );
    })
    .unwrap();

    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();

    let delivered: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let d1 = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.connection_generation = 3;
        ht::bind_http(ws, &srv.url, "tok-export-secret");
        export_unopened_session_with(
            ws,
            "s-paged".into(),
            String::new(),
            1024 * 1024,
            move |_, title, _, md, _| d1.borrow_mut().push((title, md)),
            cx,
        );
    })
    .unwrap();
    let r1 = srv.next_req();
    let r2 = srv.next_req();
    assert_eq!(
        r1.target,
        "/api/sessions/s-paged/messages?limit=500&offset=0&order=oldest&include_compacted=true&profile=default"
    );
    assert_eq!(
        r2.target,
        "/api/sessions/s-paged/messages?limit=500&offset=2&order=oldest&include_compacted=true&profile=default"
    );
    ht::wait_until(&mut vcx, |_| delivered.borrow().len() == 1);
    assert_eq!(delivered.borrow()[0].0, "Remote Plan");
    assert_eq!(
        delivered.borrow()[0].1,
        "# Remote Plan\n\n**You:** One\n\n**Assistant:** Two\n\n**You:** Three\n"
    );
    assert_eq!(vcx.read(active_claim_count), 0);

    // Legacy single-page stops without requesting offset=1.
    let d2 = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, _, cx| {
        export_unopened_session_with(
            ws,
            "s-legacy".into(),
            "Local Title".into(),
            1024 * 1024,
            move |_, title, _, md, _| d2.borrow_mut().push((title, md)),
            cx,
        );
    })
    .unwrap();
    let _ = srv.next_req();
    ht::wait_until(&mut vcx, |_| delivered.borrow().len() == 2);
    assert_eq!(
        delivered.borrow()[1].1,
        "# Local Title\n\n**You:** Legacy\n"
    );

    // Byte cap rejects without delivering.
    let d3 = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.toasts.clear();
        export_unopened_session_with(
            ws,
            "s-big".into(),
            "Big".into(),
            32,
            move |_, title, _, md, _| d3.borrow_mut().push((title, md)),
            cx,
        );
    })
    .unwrap();
    let _ = srv.next_req();
    wait_toast(&mut vcx, win);
    assert_eq!(delivered.borrow().len(), 2);
    win.read_with(&vcx, |ws, _| {
        assert_eq!(
            ws.shell.toasts.last().unwrap().title,
            s::DESKTOP_SESSION_EXPORT_FAILED
        );
    })
    .unwrap();

    // Stale generation suppresses delivery & toast, and clears claim.
    let d4 = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.toasts.clear();
        export_unopened_session_with(
            ws,
            "s-stale".into(),
            "Stale".into(),
            1024,
            move |_, title, _, md, _| d4.borrow_mut().push((title, md)),
            cx,
        );
        ws.live.connection_generation = 4;
    })
    .unwrap();
    let _ = srv.next_req();
    rel_stale.send(()).unwrap();
    ht::wait_until(&mut vcx, |c| c.read(active_claim_count) == 0);
    assert_eq!(delivered.borrow().len(), 2);
    win.read_with(&vcx, |ws, _| assert!(ws.shell.toasts.is_empty()))
        .unwrap();

    // In-flight dedup + window close still clears app-scoped claim.
    let d5 = Rc::clone(&delivered);
    let d6 = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, _, cx| {
        export_unopened_session_with(
            ws,
            "s-close".into(),
            "Close".into(),
            1024,
            move |_, title, _, md, _| d5.borrow_mut().push((title, md)),
            cx,
        );
        export_unopened_session_with(
            ws,
            "s-close".into(),
            "Close".into(),
            1024,
            move |_, title, _, md, _| d6.borrow_mut().push((title, md)),
            cx,
        );
    })
    .unwrap();
    let _ = srv.next_req();
    assert_eq!(vcx.read(active_claim_count), 1);
    win.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
    rel.send(()).unwrap();
    ht::wait_until(&mut vcx, |c| c.read(active_claim_count) == 0);
    assert_eq!(delivered.borrow().len(), 2);
    srv.finish();
}

#[gpui::test]
fn menu_actions_profile_routes_hide_agent_toggle_tab_bar_and_view_cmds(
    cx: &mut gpui::TestAppContext,
) {
    assert_eq!(
        profile_menu_route(
            &ProfileMenuAction {
                connection_id: Some("lab 1".into()),
                profile: Some("ops/a".into()),
                kind: ProfileMenuKind::EditSoul,
            },
            "dev"
        ),
        "/settings?agentProfile=ops%2Fa&connection=lab%201&panel=settings&tab=agent%3Ainstructions"
    );
    assert_eq!(
        profile_menu_route(
            &ProfileMenuAction {
                connection_id: Some("lab".into()),
                profile: None,
                kind: ProfileMenuKind::RemoteOverride,
            },
            "dev"
        ),
        "/settings?tab=gateway&connection=lab"
    );

    let opts = RuntimeOptions {
        state_preset: Some("test-preset".into()),
        ..Default::default()
    };
    let win = open_ws_with(cx, Lw::empty(None), CM::Fixture, None, opts);
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        // #8a OpenAgentMenu + SetAgentHidden
        ws.handle_sidebar_action(
            SA::OpenAgentMenu("scout".into(), point(px(5.0), px(9.0))),
            w,
            cx,
        );
        assert!(ws.workspace.sidebar.gateway_menu.is_some());
        ws.handle_sidebar_action(SA::SetAgentHidden("scout".into(), true), w, cx);
        assert!(ws.workspace.sidebar.gateway_menu.is_none());
        assert_eq!(ws.workspace.sidebar.hidden_agents, vec!["scout"]);
        ws.handle_sidebar_action(SA::SetAgentHidden("scout".into(), false), w, cx);
        assert!(ws.workspace.sidebar.hidden_agents.is_empty());

        // M-18 ToggleTabBar flips tab_bar_hidden and dismisses menus.
        ws.handle_sidebar_action(
            SA::OpenAgentMenu("scout".into(), point(px(5.0), px(9.0))),
            w,
            cx,
        );
        let was_hidden = ws.shell.tab_bar_hidden.unwrap_or(false);
        ws.handle_sidebar_action(SA::ToggleTabBar, w, cx);
        assert!(ws.workspace.sidebar.gateway_menu.is_none());
        assert_eq!(ws.shell.tab_bar_hidden, Some(!was_hidden));

        // M-20 view menu commands close tab_menu_open and dispatch cleanly.
        ws.shell.tab_menu_open = true;
        ws.dispatch_shell_command(CMD_VIEW_TERMINAL, w, cx);
        assert!(!ws.shell.tab_menu_open);
        assert_eq!(
            ws.browser_pane.tools.front(),
            Some(crate::right_panel::Tool::Terminal)
        );
        ws.shell.tab_menu_open = true;
        ws.shell.toasts.clear();
        ws.dispatch_shell_command(CMD_VIEW_LAYOUT_EDITOR, w, cx);
        assert!(!ws.shell.tab_menu_open);
        assert!(crate::layout_editor::is_open(ws));
        assert!(ws.shell.toasts.is_empty());
        crate::layout_editor::close(ws, w, cx);
        ws.shell.tab_menu_open = true;
        ws.shell.toasts.clear();
        ws.dispatch_shell_command(CMD_VIEW_HUD, w, cx);
        assert!(!ws.shell.tab_menu_open);
        assert!(ws.shell.toasts.is_empty());
        // M-19 ProfileMenu navigates to Settings and dismisses menus.
        ws.handle_sidebar_action(
            SA::OpenAgentMenu("scout".into(), point(px(5.0), px(9.0))),
            w,
            cx,
        );
        ws.handle_sidebar_action(
            SA::ProfileMenu(ProfileMenuAction {
                connection_id: None,
                profile: Some("scout".into()),
                kind: ProfileMenuKind::EditSoul,
            }),
            w,
            cx,
        );
        assert!(ws.workspace.sidebar.gateway_menu.is_none());
        assert_eq!(
            ws.shell.active_nav,
            wings_shell::model::NavDestination::Settings
        );
    })
    .unwrap();

    // M-18 ReloadSession warns when disconnected and refreshes sidecars when online.
    let (tx_off, _rx_off) = unbounded_channel();
    let cli_off = Client::new(tx_off);
    let win_off = open_ws(cx, Lw::empty(None), CM::Disconnected, Some(cli_off));
    let mut ocx = Vcx::from_window(win_off.into(), cx);
    win_off
        .update(&mut ocx, |ws, w, cx| {
            ws.shell.toasts.clear();
            ws.handle_sidebar_action(SA::ReloadSession("s-1".into()), w, cx);
            assert_eq!(ws.shell.toasts.last().unwrap().title, s::ZONES_RELOAD);
        })
        .unwrap();

    let (tx_on, mut rx_on) = unbounded_channel();
    let mut cli_on = Client::new(tx_on);
    cli_on.phase = Phase::Online;
    let win_on = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli_on));
    let mut ncx = Vcx::from_window(win_on.into(), cx);
    win_on
        .update(&mut ncx, |ws, w, cx| {
            ws.handle_sidebar_action(SA::ReloadSession("s-unopened".into()), w, cx);
        })
        .unwrap();
    let rpcs = drain_rpc_methods(&mut rx_on);
    assert!(rpcs.iter().any(|m| m == "projects.tree"), "got {rpcs:?}");
}
