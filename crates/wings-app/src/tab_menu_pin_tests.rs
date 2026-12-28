//! Mounted GPUI tests for parity13 finding #12: tab context-menu Pin pins/unpins the
//! chat session (not `pinned_tab_ids`), while preserving any legacy `wings-tabs.json`
//! pinned tab indices.
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext};
use serde_json::Value;
use wings_protocol::api::Connection;
use wings_protocol::core::saved_tabs::SavedTab;
use wings_protocol::remote_owner;
use wings_sidebar::model::{BranchClusterModel, ChatRowModel};

use super::actions_tests::{
    MockHttp, active_tab_id, click_sel, right_click_tab, two_agent_rig, wait_for,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_project::pinned as lp;
use crate::tabs_file::{self, SavedWindow};
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

#[gpui::test]
fn tab_menu_pin_pins_colliding_chat_session_not_tab_strip(cx: &mut TestAppContext) {
    let (win, mut vcx, http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    // Simulate a legacy user-pinned tab on default/shared; pinning alpha's chat must not drop it.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.pinned_tab_ids.insert(def_tab.clone());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    right_click_tab(&mut vcx, &alpha_tab);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.shell.tab_chat.pinned)
            .unwrap(),
        "alpha/shared starts unpinned"
    );
    click_sel(&mut vcx, "portal-tab-ctx-pin");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "pin must not switch active tab"
    );

    win.read_with(&vcx, |ws, _| {
        assert!(
            !ws.shell.pinned_tab_ids.contains(&alpha_tab),
            "tab menu Pin must not pin the tab-strip item"
        );
        assert!(
            ws.shell.pinned_tab_ids.contains(&def_tab),
            "legacy saved pinned tab must be preserved"
        );
        assert!(
            !ws.shell
                .tabs
                .iter()
                .find(|t| t.id == alpha_tab)
                .unwrap()
                .pinned,
            "TabItem.pinned must stay false"
        );
        assert!(
            lp::is_live_session_pinned(ws, "alpha", "shared"),
            "alpha/shared chat session must be pinned"
        );
        assert!(
            !lp::is_live_session_pinned(ws, "default", "shared"),
            "default/shared chat session must stay unpinned"
        );
    })
    .unwrap();

    wait_for(&mut vcx, |_| {
        http.snapshot()
            .iter()
            .any(|r| r.line.starts_with("PATCH /api/sessions/shared "))
    });
    let patch = http
        .snapshot()
        .into_iter()
        .find(|r| r.line.starts_with("PATCH /api/sessions/shared "))
        .unwrap();
    let body: Value = serde_json::from_str(&patch.body).expect("json");
    assert_eq!(body["profile"], "alpha");
    assert_eq!(body["pinned"], true);

    // Re-opening shows Unpin (`tab_chat.pinned == true`) and unpins the session.
    right_click_tab(&mut vcx, &alpha_tab);
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.tab_chat.pinned)
            .unwrap()
    );
    click_sel(&mut vcx, "portal-tab-ctx-pin");
    win.read_with(&vcx, |ws, _| {
        assert!(!lp::is_live_session_pinned(ws, "alpha", "shared"));
        assert!(ws.shell.pinned_tab_ids.contains(&def_tab));
    })
    .unwrap();
}

#[gpui::test]
fn tab_menu_pin_remote_machine_and_offline_warning(cx: &mut TestAppContext) {
    let (win, mut vcx, home_http, _hrx, _arx, def_tab, _alpha_tab) = two_agent_rig(cx);
    let peer_http = MockHttp::start();
    let key = remote_owner::encode("peer-pin-1", "beta");
    let peer_conn = Connection {
        url: peer_http.url.clone(),
        profile: "beta".into(),
        token: "tok".into(),
        ..Default::default()
    };
    remote_owner::register(&key, &peer_conn);
    let remote_tab = win
        .update(&mut vcx, |ws, w, cx| {
            let vid = cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_remote_session(&key, peer_conn.clone(), "shared"));
                let v = g.0.tabs.last().unwrap().view_id;
                g.0.select(0);
                v
            });
            ws.sync_live_after(w, cx);
            ws.live
                .tab_view_ids
                .iter()
                .find(|(_, v)| **v == vid)
                .unwrap()
                .0
                .clone()
        })
        .unwrap();
    vcx.run_until_parked();

    right_click_tab(&mut vcx, &remote_tab);
    click_sel(&mut vcx, "portal-tab-ctx-pin");
    wait_for(&mut vcx, |_| {
        peer_http
            .snapshot()
            .iter()
            .any(|r| r.line.starts_with("PATCH /api/sessions/shared "))
    });
    assert!(
        home_http.snapshot().is_empty(),
        "home must not receive remote pin write"
    );
    let body: Value = serde_json::from_str(&peer_http.snapshot().last().unwrap().body).unwrap();
    assert_eq!(body["profile"], "beta");
    assert_eq!(body["pinned"], true);
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.shell.pinned_tab_ids.contains(&remote_tab))
            .unwrap()
    );

    // Offline peer fails clearly without hitting home or pinning the tab strip.
    let dead_key = remote_owner::encode("peer-pin-offline", "ghost");
    let dead_tab = win
        .update(&mut vcx, |ws, w, cx| {
            let vid = cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.new_agent_tab("alpha"));
                let t = g.0.tabs.last_mut().unwrap();
                t.profile = dead_key.clone();
                t.chat.stored = "shared".into();
                let v = t.view_id;
                g.0.select(0);
                v
            });
            ws.sync_live_after(w, cx);
            ws.live
                .tab_view_ids
                .iter()
                .find(|(_, v)| **v == vid)
                .unwrap()
                .0
                .clone()
        })
        .unwrap();
    vcx.run_until_parked();
    let before = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    right_click_tab(&mut vcx, &dead_tab);
    click_sel(&mut vcx, "portal-tab-ctx-pin");
    assert!(home_http.snapshot().is_empty());
    assert!(win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap() > before);
}

#[gpui::test]
fn tab_menu_pin_fixture_mode_and_draft_disabled_and_legacy_file_kept(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut base = LoadedWorkspace::empty(None);
    base.sidebar
        .clusters
        .push(BranchClusterModel::leaf(ChatRowModel {
            id: "s-1".into(),
            title: "One".into(),
            ..Default::default()
        }));
    let mut stored = wings_shell::model::TabItem::new("s-1", "One");
    stored.has_session = true;
    let draft = wings_shell::model::TabItem::new("d-1", "New chat");
    let win = cx.add_window(|w, cx| {
        w.activate_window();
        let mut ws = Ws::from_loaded(base, ConnectionMode::Fixture, opts, cx);
        ws.shell.tabs = vec![stored, draft];
        ws.shell.select_tab("s-1");
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();

    // Draft tab: Pin is disabled and clicking does not pin the tab or sidebar.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(
            wings_shell::model::ShellAction::OpenTabMenu("d-1".into(), None),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    click_sel(&mut vcx, "portal-tab-ctx-pin");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.shell.pinned_tab_ids.is_empty());
        assert!(ws.workspace.sidebar.pinned.is_empty());
    })
    .unwrap();

    // Stored tab in fixture mode: pins the sidebar session, not pinned_tab_ids.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(
            wings_shell::model::ShellAction::OpenTabMenu("s-1".into(), None),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    click_sel(&mut vcx, "portal-tab-ctx-pin");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.shell.pinned_tab_ids.is_empty());
        assert!(ws.workspace.sidebar.pinned.iter().any(|r| r.id == "s-1"));
    })
    .unwrap();

    // Legacy wings-tabs.json SavedWindow.pinned schema still serializes and loads untouched.
    let saved = SavedWindow {
        tabs: vec![SavedTab {
            agent: "default".into(),
            chat: "s-1".into(),
            title: "One".into(),
            draft: String::new(),
        }],
        front: Some(0),
        pinned: vec![0],
        ..Default::default()
    };
    let mut gws = std::collections::BTreeMap::new();
    gws.insert("http://127.0.0.1:1".into(), vec![saved]);
    let raw = tabs_file::serialize(&gws);
    let back = tabs_file::parse(raw.as_bytes());
    assert_eq!(back["http://127.0.0.1:1"][0].pinned, vec![0]);
}
