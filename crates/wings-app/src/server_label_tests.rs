use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{Focusable, Modifiers, MouseButton, Point, VisualTestContext, px};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::fleet_roster::{FleetAgentEntry, FleetRoster, FleetRosterSource};
use wings_shell::model::ShellAction;
use wings_sidebar::model::{FleetMachineGroup, HostConnectionState, SidebarAction};

use super::*;
use crate::connect_card::LastConnection;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::live_client::{CONNECTING_TOAST_ID, LiveState};
use crate::live_project::project_client;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{
    CONNECTIONS_FILE_NAME, ConnectionExtras, SavedConnection, load_registry_from,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wings-server-label-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn saved(id: &str, url: &str, profile: &str, label: &str, is_primary: bool) -> SavedConnection {
    SavedConnection {
        id: id.into(),
        label: label.into(),
        kind: "remote".into(),
        url: url.into(),
        auth_mode: "token".into(),
        oauth_connected: false,
        profile: profile.into(),
        is_primary,
    }
}

fn bridge(up: &GatewayPortalUpstream, method: &str, arg: Value) -> Value {
    up.handle_bridge_call(method, &[arg])
        .expect("bridge call handled")
}

#[test]
fn validate_server_label_handles_empty_whitespace_controls_bidi_and_limit() {
    install_test_guards();
    assert_eq!(validate_server_label(""), Ok(None));
    assert_eq!(validate_server_label("   \t\r\n  "), Ok(None));
    assert_eq!(
        validate_server_label("\u{061C}\u{200B}\u{202E}\u{FEFF}\x00\x07"),
        Ok(None)
    );
    assert_eq!(
        validate_server_label("  Home\t\n  Lab \x07 #1 "),
        Ok(Some("Home Lab #1".into()))
    );
    assert_eq!(
        validate_server_label("Prod\u{202E} (US)\u{FEFF}"),
        Ok(Some("Prod (US)".into()))
    );
    let exact = "é".repeat(MAX_SERVER_LABEL_CHARS);
    assert_eq!(
        validate_server_label(&format!("  {exact} \n")),
        Ok(Some(exact))
    );
    let too_long = "x".repeat(MAX_SERVER_LABEL_CHARS + 1);
    assert_eq!(
        validate_server_label(&too_long),
        Err(TOO_LONG_SERVER_LABEL_ERR)
    );
}

#[test]
fn host_label_map_precedence_and_custom_detection() {
    install_test_guards();
    let url = "https://GW.EXAMPLE.TEST:443/";
    let map = HostLabelMap::from_connections(&[
        saved("any", "https://gw.example.test", "ops", "Ops Box", false),
        saved("plain", "https://gw.example.test", "", "Plain Box", false),
        saved("pri", "https://gw.example.test", "", "Primary Lab", true),
        saved("work", "https://gw.example.test", "work", "Work Box", false),
        saved(
            "def-host",
            "https://default.example.test",
            "",
            "default.example.test",
            false,
        ),
        saved(
            "def-url",
            "https://rawurl.example.test",
            "",
            "https://rawurl.example.test",
            false,
        ),
        saved(
            "subpath",
            "https://sub.example.test/api",
            "",
            "sub.example.test",
            false,
        ),
    ]);

    assert_eq!(map.resolve_for_url(url, "work"), "Work Box");
    assert_eq!(map.resolve_for_url(url, "default"), "Primary Lab");
    assert_eq!(map.resolve_for_url(url, ""), "Primary Lab");
    assert_eq!(map.resolve_for_url(url, "other"), "Primary Lab");
    assert_eq!(
        map.custom_for_url(url, "default").as_deref(),
        Some("Primary Lab")
    );

    // Without a primary default-profile entry, falls back to non-primary empty-profile, then any.
    let no_pri = HostLabelMap::from_connections(&[
        saved("any", "https://gw.example.test", "ops", "Ops Box", false),
        saved("plain", "https://gw.example.test", "", "Plain Box", false),
    ]);
    assert_eq!(no_pri.resolve_for_url(url, ""), "Plain Box");

    let only_named = HostLabelMap::from_connections(&[saved(
        "any",
        "https://gw.example.test",
        "ops",
        "Ops Box",
        false,
    )]);
    assert_eq!(only_named.resolve_for_url(url, "default"), "Ops Box");

    // Default host/URL labels are not treated as custom.
    assert_eq!(map.custom_for_url("https://default.example.test", ""), None);
    assert_eq!(
        map.resolve_for_url("https://default.example.test", ""),
        "default.example.test"
    );
    assert_eq!(map.custom_for_url("https://rawurl.example.test", ""), None);
    assert_eq!(
        map.resolve_for_url("https://rawurl.example.test", ""),
        "rawurl.example.test"
    );
    assert_eq!(map.custom_for_url("https://sub.example.test/api", ""), None);
    assert_eq!(
        map.resolve_for_url("https://sub.example.test/api", ""),
        "sub.example.test/api"
    );
    assert_eq!(
        map.resolve_for_url("https://unknown.example.test/api/", ""),
        "unknown.example.test/api"
    );
}

#[test]
fn save_and_reset_persist_and_preserve_extras_and_last_used() {
    install_test_guards();
    let dir = ScratchDir::new("persist");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());

    let mut extras = BTreeMap::new();
    extras.insert(
        "box-1".to_owned(),
        ConnectionExtras {
            cloud_org: Some("nous".into()),
            last_used_at: Some(1_700_000_000),
            ..ConnectionExtras::default()
        },
    );
    up.with_store(|s| {
        s.save_all_with_extras(
            vec![saved(
                "box-1",
                "https://lab.example.test",
                "",
                "lab.example.test",
                true,
            )],
            extras.clone(),
            Some("box-1".into()),
        )
    })
    .expect("seed store");

    let got = save_server_display_name(
        &up,
        "https://lab.example.test/",
        None,
        "default",
        Some("Homelab #1"),
    )
    .expect("save label");
    assert_eq!(got, "Homelab #1");

    let path = dir.0.join(CONNECTIONS_FILE_NAME);
    let snap = load_registry_from(&path).expect("reload");
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].label, "Homelab #1");
    assert_eq!(snap.extras, extras);
    assert_eq!(snap.last_used.as_deref(), Some("box-1"));

    // Reset clears back to default host_label while preserving extras & last_used.
    let reset = save_server_display_name(&up, "https://lab.example.test", Some("box-1"), "", None)
        .expect("reset label");
    assert_eq!(reset, "lab.example.test");
    let snap2 = load_registry_from(&path).expect("reload after reset");
    assert_eq!(snap2.entries[0].label, "lab.example.test");
    assert_eq!(snap2.extras, extras);
    assert_eq!(snap2.last_used.as_deref(), Some("box-1"));

    // Inserting a brand-new URL keeps existing primary intact.
    let added = save_server_display_name(
        &up,
        "https://second.example.test/",
        None,
        "default",
        Some("Studio"),
    )
    .expect("insert second");
    assert_eq!(added, "Studio");
    let snap3 = load_registry_from(&path).expect("reload after insert");
    assert_eq!(snap3.entries.len(), 2);
    assert!(snap3.entries[0].is_primary);
    assert_eq!(snap3.entries[1].label, "Studio");
    assert!(!snap3.entries[1].is_primary);
    assert_eq!(snap3.last_used.as_deref(), Some("box-1"));

    // Empty store inserts with is_primary: true.
    let dir2 = ScratchDir::new("insert-primary");
    let up2 = GatewayPortalUpstream::offline();
    up2.set_connection_store_dir(dir2.0.clone());
    assert_eq!(
        save_server_display_name(&up2, "https://fresh.example.test", None, "", None).unwrap(),
        "fresh.example.test"
    );
    assert!(!dir2.0.join(CONNECTIONS_FILE_NAME).exists());
    assert_eq!(
        save_server_display_name(&up2, "https://fresh.example.test", None, "", Some("Fresh"))
            .unwrap(),
        "Fresh"
    );
    let fresh = load_registry_from(&dir2.0.join(CONNECTIONS_FILE_NAME)).unwrap();
    assert_eq!(fresh.entries.len(), 1);
    assert!(fresh.entries[0].is_primary);
    assert_eq!(fresh.entries[0].id, "fresh-example-test");

    // Corrupt store fails without overwriting.
    let dir3 = ScratchDir::new("corrupt");
    let corrupt_path = dir3.0.join(CONNECTIONS_FILE_NAME);
    fs::write(&corrupt_path, b"{broken").unwrap();
    let up3 = GatewayPortalUpstream::offline();
    up3.set_connection_store_dir(dir3.0.clone());
    assert!(save_server_display_name(&up3, "https://x.example.test", None, "", Some("X")).is_err());
    assert_eq!(fs::read(&corrupt_path).unwrap(), b"{broken");
}

#[test]
fn apply_connection_config_and_conn_save_preserve_custom_label() {
    install_test_guards();
    let dir = ScratchDir::new("bridge-preserve");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());

    let sv = bridge(
        &up,
        "connections.save",
        json!({
            "kind": "remote",
            "label": "Homelab",
            "url": "https://lab.example.test/",
            "authMode": "token",
        }),
    );
    assert_eq!(sv["ok"], true);
    let id = sv["connection"]["id"].as_str().unwrap().to_owned();
    assert_eq!(id, "homelab");

    let _ = bridge(
        &up,
        "applyConnectionConfig",
        json!({
            "mode": "remote",
            "remoteUrl": "https://lab.example.test",
            "remoteAuthMode": "token",
        }),
    );
    let snap = load_registry_from(&dir.0.join(CONNECTIONS_FILE_NAME)).unwrap();
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].label, "Homelab");

    // connections.save updating the same id without `label` preserves "Homelab".
    let sv2 = bridge(
        &up,
        "connections.save",
        json!({
            "id": id,
            "kind": "remote",
            "url": "https://lab.example.test",
            "authMode": "oauth",
        }),
    );
    assert_eq!(sv2["ok"], true);
    assert_eq!(sv2["connection"]["label"], "Homelab");

    // Explicit `label` overrides it.
    let _ = bridge(
        &up,
        "applyConnectionConfig",
        json!({
            "mode": "remote",
            "remoteUrl": "https://lab.example.test",
            "label": "Renamed Lab",
        }),
    );
    let snap2 = load_registry_from(&dir.0.join(CONNECTIONS_FILE_NAME)).unwrap();
    assert_eq!(snap2.entries[0].label, "Renamed Lab");

    // Explicit `label: null` and blank `cloudName` preserve the custom label; explicit `""` resets.
    let _ = bridge(
        &up,
        "applyConnectionConfig",
        json!({
            "mode": "remote",
            "remoteUrl": "https://lab.example.test",
            "label": null,
            "cloudName": "",
        }),
    );
    assert_eq!(
        load_registry_from(&dir.0.join(CONNECTIONS_FILE_NAME))
            .unwrap()
            .entries[0]
            .label,
        "Renamed Lab"
    );
    let sv_null = bridge(
        &up,
        "connections.save",
        json!({ "id": id, "kind": "remote", "url": "https://lab.example.test", "label": null }),
    );
    assert_eq!(sv_null["connection"]["label"], "Renamed Lab");
    let sv_blank = bridge(
        &up,
        "connections.save",
        json!({ "id": id, "kind": "remote", "url": "https://lab.example.test", "label": "   " }),
    );
    assert_eq!(sv_blank["connection"]["label"], "lab.example.test");
    let _ = bridge(
        &up,
        "connections.save",
        json!({ "id": id, "kind": "remote", "url": "https://lab.example.test", "label": "Again" }),
    );
    let _ = bridge(
        &up,
        "applyConnectionConfig",
        json!({
            "mode": "remote",
            "remoteUrl": "https://lab.example.test",
            "label": "",
            "cloudName": "Ignored",
        }),
    );
    assert_eq!(
        load_registry_from(&dir.0.join(CONNECTIONS_FILE_NAME))
            .unwrap()
            .entries[0]
            .label,
        "lab.example.test"
    );

    // New row inserted without `label` still derives id and default host_label.
    let sv3 = bridge(
        &up,
        "connections.save",
        json!({
            "kind": "remote",
            "url": "https://brandnew.example.test/",
        }),
    );
    assert_eq!(sv3["ok"], true);
    assert_eq!(sv3["connection"]["id"], "brandnew-example-test");
    assert_eq!(sv3["connection"]["label"], "brandnew.example.test");
}

#[test]
fn projection_and_connection_notice_use_custom_display_name() {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://lab.example.test".into(),
        token: String::new(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Disconnected("ECONNREFUSED".into()));

    let up = GatewayPortalUpstream::offline();
    save_server_display_name(
        &up,
        "https://lab.example.test",
        None,
        "default",
        Some("Home Lab #1"),
    )
    .unwrap();

    let mut live = LiveState::new(up.shared_client());
    live.host_labels.sync_from_upstream(&up);
    let mut ws = LoadedWorkspace::empty(None);
    let mut shell = Default::default();
    project_client(&client, &mut live, &mut ws, &mut shell);

    assert_eq!(ws.host_label, "Home Lab #1");
    assert_eq!(ws.sidebar.host_label.as_deref(), Some("Home Lab #1"));
    assert_eq!(shell.status_bar.host.as_deref(), Some("Home Lab #1"));
    assert_eq!(
        ws.composer
            .connection_notice
            .as_ref()
            .map(|n| n.message.as_str()),
        Some("Home Lab #1 is unreachable")
    );
}

#[gpui::test]
fn rename_server_modal_end_to_end_updates_and_resets_and_guards_fixture(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://lab.example.test".into(),
        token: String::new(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });

    // Fixture mode blocks both OpenGatewayMenu and RenameGateway and cmd:rename-server.
    let fix_win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(Some("fixture".into())),
            ConnectionMode::Fixture,
            opts.clone(),
            cx,
        )
    });
    let mut fvcx = VisualTestContext::from_window(fix_win.into(), cx);
    fix_win
        .update(&mut fvcx, |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenGatewayMenu {
                    connection_id: None,
                    anchor: Point::new(px(12.0), px(24.0)),
                },
                w,
                cx,
            );
            assert!(ws.workspace.sidebar.gateway_menu.is_none());
            ws.handle_sidebar_action(
                SidebarAction::RenameGateway {
                    connection_id: None,
                },
                w,
                cx,
            );
            assert!(ws.rename.is_none());
            ws.handle_shell_action(ShellAction::RunCommand(CMD_RENAME_SERVER.into()), w, cx);
            assert!(ws.rename.is_none());
        })
        .expect("fixture guard");

    let dir = ScratchDir::new("e2e");
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Disconnected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.secondary
            .upstream()
            .set_connection_store_dir(dir.0.clone());
        ws.live.saved_connection = Some(LastConnection {
            url: "https://lab.example.test".into(),
            oauth: false,
        });
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.host_label, "lab.example.test");
        assert_eq!(
            connect_card_saved(ws, "https://lab.example.test"),
            "https://lab.example.test"
        );
        assert_eq!(
            connect_card_dialing(ws, "https://lab.example.test"),
            "Connecting to https://lab.example.test…"
        );

        // Open via cmd:rename-server while disconnected/connecting (not restricted to Connected).
        ws.handle_shell_action(ShellAction::RunCommand(CMD_RENAME_SERVER.into()), w, cx);
        let st = ws.rename.as_ref().expect("modal open");
        assert!(st.is_server());
        let input = ws.rename_input.read(cx);
        assert!(input.focus_handle(cx).is_focused(w));
        assert_eq!(input.text(), "");
    })
    .expect("open rename server modal");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-rename-modal-helper").is_some());

    // Over-long label shows inline error and keeps modal open.
    win.update(&mut vcx, |ws, _, cx| {
        ws.rename_input.update(cx, |i, cx| {
            i.set_text("a".repeat(MAX_SERVER_LABEL_CHARS + 1), cx)
        });
        ws.confirm_rename_session(cx);
        assert_eq!(
            ws.rename.as_ref().and_then(|r| r.error.as_deref()),
            Some(TOO_LONG_SERVER_LABEL_ERR)
        );
    })
    .expect("reject long label");

    // Seed matching fleet group and roster to verify immediate label propagation.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.fleet_groups.push(FleetMachineGroup {
            connection_id: "lab-example-test".into(),
            label: "lab.example.test".into(),
            status: HostConnectionState::Connected,
            deferred: false,
            agents: Vec::new(),
        });
        ws.live.cached_fleet_roster = Some(FleetRoster {
            partial: false,
            sources: vec![FleetRosterSource {
                connection_id: "lab-example-test".into(),
                label: "lab.example.test".into(),
                kind: "remote".into(),
                reachable: true,
                deferred: false,
                error: None,
                needs_sign_in: false,
                install_id: None,
            }],
            agents: vec![FleetAgentEntry {
                connection_id: "lab-example-test".into(),
                connection_kind: "remote".into(),
                connection_label: "lab.example.test".into(),
                profile: "default".into(),
                target_profile: "default".into(),
                handle: "default".into(),
                reachable: true,
                display_name: None,
                display_name_from_machine: false,
                title: None,
                has_avatar: false,
                color: None,
                shape: None,
                image_kind: None,
            }],
        });
        ws.rename_input
            .update(cx, |i, cx| i.set_text("  Homelab  ", cx));
        ws.confirm_rename_session(cx);
    })
    .expect("save custom label");
    vcx.run_until_parked();

    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.rename.is_none());
        assert_eq!(ws.workspace.host_label, "Homelab");
        assert_eq!(ws.workspace.sidebar.host_label.as_deref(), Some("Homelab"));
        assert_eq!(ws.shell.status_bar.host.as_deref(), Some("Homelab"));
        assert_eq!(ws.workspace.sidebar.fleet_groups[0].label, "Homelab");
        assert_eq!(
            ws.live.cached_fleet_roster.as_ref().unwrap().sources[0].label,
            "Homelab"
        );
        let snap = ws
            .secondary
            .upstream()
            .get_roster_snapshot()
            .expect("roster snap");
        assert_eq!(snap["sources"][0]["label"], "Homelab");
        assert_eq!(
            connect_card_saved(ws, "https://lab.example.test"),
            "Homelab"
        );
        assert_eq!(
            connect_card_dialing(ws, "https://lab.example.test"),
            "Connecting to Homelab…"
        );
        assert_eq!(
            connect_card_dialing(ws, "https://other.example.test"),
            "Connecting to https://other.example.test…"
        );

        // Connecting toast hides the raw URL when a custom label exists.
        ws.connect_connection(
            Connection {
                url: "https://lab.example.test".into(),
                token: String::new(),
                profile: "default".into(),
                oauth: false,
            },
            w,
            cx,
        );
        let toast = ws
            .shell
            .toasts
            .iter()
            .find(|t| t.id == CONNECTING_TOAST_ID)
            .expect("connecting toast");
        assert_eq!(toast.message.as_deref(), Some("Homelab"));

        // Re-open via SidebarAction::RenameGateway; pre-filled with "Homelab", blank resets.
        ws.handle_sidebar_action(
            SidebarAction::OpenGatewayMenu {
                connection_id: None,
                anchor: Point::new(px(16.0), px(32.0)),
            },
            w,
            cx,
        );
        assert!(ws.workspace.sidebar.gateway_menu.is_some());
        ws.handle_sidebar_action(
            SidebarAction::RenameGateway {
                connection_id: None,
            },
            w,
            cx,
        );
        assert!(ws.workspace.sidebar.gateway_menu.is_none());
        assert_eq!(ws.rename_input.read(cx).text(), "Homelab");
        ws.rename_input.update(cx, |i, cx| i.set_text("   ", cx));
        ws.confirm_rename_session(cx);
        assert!(ws.rename.is_none());
        assert_eq!(ws.workspace.host_label, "lab.example.test");
        assert_eq!(
            ws.workspace.sidebar.host_label.as_deref(),
            Some("lab.example.test")
        );
        assert_eq!(
            ws.shell.status_bar.host.as_deref(),
            Some("lab.example.test")
        );
        let rsnap = ws.secondary.upstream().get_roster_snapshot().unwrap();
        assert_eq!(rsnap["sources"][0]["label"], "https://lab.example.test");
        begin_rename_server(ws, Some("local".into()), w, cx);
        assert!(ws.rename.is_none());
    })
    .expect("verify update and reset");

    // Escape dismisses gateway_menu when open.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(
            SidebarAction::OpenGatewayMenu {
                connection_id: None,
                anchor: Point::new(px(16.0), px(32.0)),
            },
            w,
            cx,
        );
        w.focus(&ws.focus, cx);
        assert!(ws.workspace.sidebar.gateway_menu.is_some());
    })
    .expect("open menu for escape");
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.sidebar.gateway_menu.is_none())
            .unwrap()
    );

    // Real pointer right-click on the rendered sidebar host row opens the menu and clicking
    // "Rename server…" opens the modal; left-click still toggles gateway collapse.
    vcx.run_until_parked();
    if let Some(host_bounds) = vcx.debug_bounds("sidebar-host-label") {
        let was_collapsed = win
            .read_with(&vcx, |ws, _| ws.workspace.sidebar.gateway_collapsed)
            .unwrap();
        vcx.simulate_click(host_bounds.center(), Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.sidebar.gateway_collapsed)
                .unwrap(),
            !was_collapsed
        );
        vcx.simulate_mouse_down(host_bounds.center(), MouseButton::Right, Modifiers::none());
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.workspace.sidebar.gateway_menu.is_some())
                .unwrap()
        );
        let rename_row = vcx
            .debug_bounds("sidebar-gw-ctx-rename")
            .expect("rename server menu item bounds");
        vcx.simulate_click(rename_row.center(), Modifiers::none());
        vcx.run_until_parked();
        assert!(
            win.read_with(&vcx, |ws, _| ws.workspace.sidebar.gateway_menu.is_none()
                && ws.rename.as_ref().is_some_and(|r| r.is_server()))
                .unwrap()
        );
    } else {
        panic!("expected sidebar-host-label debug bounds in rendered live workspace");
    }
}

#[test]
fn local_gateway_rename_never_inserts_duplicate_local_row() {
    install_test_guards();
    let dir = ScratchDir::new("local-rename");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());
    let cases = [
        ("http://127.0.0.1:8787", None),
        ("http://localhost:8787", None),
        ("https://lab.example.test", Some("local")),
    ];
    for (url, cid) in cases {
        let res = save_server_display_name(&up, url, cid, "", Some("My Mac"));
        assert_eq!(res, Err(LOCAL_RENAME_ERR.into()));
    }
    let path = dir.0.join(CONNECTIONS_FILE_NAME);
    assert!(!path.exists());
    let list = bridge(&up, "connections.list", json!(null));
    assert_eq!(list["primary"], "local");
    assert_eq!(list["connections"].as_array().unwrap().len(), 1);
    let cfg = bridge(&up, "getConnectionConfig", json!(null));
    assert_eq!(
        (cfg["mode"].as_str(), cfg["remoteUrl"].as_str()),
        (Some("local"), Some(""))
    );
    let _ = bridge(
        &up,
        "applyConnectionConfig",
        json!({ "mode": "remote", "remoteUrl": "https://prod.example.test" }),
    );
    let snap = load_registry_from(&path).unwrap();
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(
        (snap.entries[0].id.as_str(), snap.entries[0].label.as_str()),
        ("prod-example-test", "prod.example.test")
    );
    let list2 = bridge(&up, "connections.list", json!(null));
    assert_eq!(list2["connections"].as_array().unwrap().len(), 2);
    let sv = bridge(
        &up,
        "connections.save",
        json!({ "id": "tunnel", "kind": "remote", "url": "http://127.0.0.1:9000" }),
    );
    assert_eq!(sv["ok"], true);
    let res = save_server_display_name(&up, "http://127.0.0.1:9000", None, "", Some("Tunnel"));
    assert_eq!(res.as_deref(), Ok("Tunnel"));
    let snap2 = load_registry_from(&path).unwrap();
    assert!(snap2.entries.iter().all(|e| e.kind != "local"));
    let tun = snap2.entries.iter().find(|e| e.id == "tunnel").unwrap();
    assert_eq!(tun.label, "Tunnel");
}
