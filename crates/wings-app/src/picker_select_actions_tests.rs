use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext};
use wings_composer::model::{
    ComposerAction as CA, EffortLevel as EL, EffortOption as EO, ModelOption,
};
use wings_overview::model::{OverviewAction as OA, RoutineRowModel};
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Tab};
use wings_sidebar::model::SidebarAction as SA;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

fn routine(id: &str, enabled: bool) -> RoutineRowModel {
    RoutineRowModel {
        id: id.into(),
        name: id.into(),
        schedule_label: "daily".into(),
        enabled,
        last_run_label: None,
        failed: false,
        overdue: false,
        result: None,
    }
}

fn spawn_fail_server(status: &'static str) -> (String, std::thread::JoinHandle<()>) {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let h = std::thread::spawn(move || {
        let (mut s, mut buf) = (ln.accept().unwrap().0, [0u8; 512]);
        let _ = s.read(&mut buf);
        let resp = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        let _ = s.write_all(resp.as_bytes());
    });
    (url, h)
}

fn poll_until(
    vcx: &mut VisualTestContext,
    timeout: Duration,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        vcx.run_until_parked();
        if pred(vcx) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn fixture_model_display_and_live_action_guards(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win =
        cx.add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    // Fixture SelectModelFrom preserves provider-specific display_name.
    win.update(&mut vcx, |ws, w, cx| {
        let mk = |provider: &str, display: &str, sel: bool| ModelOption {
            id: "shared/m".into(),
            display_name: display.into(),
            provider: provider.into(),
            context_label: String::new(),
            is_selected: sel,
            badge: None,
        };
        ws.workspace.available_models = vec![
            mk("Nous", "Shared Nous", true),
            mk("OpenRouter", "Shared OR", false),
        ];
        ws.workspace.composer.available_models = ws.workspace.available_models.clone();
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "OpenRouter".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        assert_eq!(ws.workspace.composer.model_display, "Shared OR");

        // Blank BranchSession is ignored in fixture and live modes.
        let tabs_before = ws.shell.tabs.len();
        let toasts_before = ws.shell.toasts.len();
        ws.handle_sidebar_action(SA::BranchSession("   ".into()), w, cx);
        assert_eq!(
            (ws.shell.tabs.len(), ws.shell.toasts.len()),
            (tabs_before, toasts_before)
        );

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut empty_tab = Tab::default();
        empty_tab.chat.id = "sess-empty".into();
        client.tabs = vec![Tab::default(), empty_tab];
        cx.set_global(Pcg(client));
        ws.connection_mode = CM::Connected;
        ws.handle_sidebar_action(SA::BranchSession(String::new()), w, cx);
        assert!(rx.try_recv().is_err());

        // Live BranchSession with empty open tabs must not underflow `len - 1`.
        ws.handle_sidebar_action(SA::BranchSession("sess-empty".into()), w, cx);
        ws.handle_sidebar_action(SA::BranchSession("sess-other".into()), w, cx);
        assert!(rx.try_recv().is_err());
        assert_eq!(ws.shell.toasts.last().unwrap().title, "Branch chat");

        // Live SelectEffort / ToggleOption without active_effort_binding do not mutate local state.
        ws.live.active_effort_binding = None;
        ws.workspace.composer.effort_levels.clear();
        ws.workspace.composer.selected_effort = None;
        ws.workspace.composer.options = vec![EO::Daybreak(false)];
        ws.handle_composer_action(CA::SelectEffort(EL::High), cx);
        ws.handle_composer_action(CA::ToggleOption(EO::Daybreak(true)), cx);
        assert_eq!(ws.workspace.composer.selected_effort, None);
        assert_eq!(ws.workspace.composer.options, vec![EO::Daybreak(false)]);

        // Live ToggleRoutine rejects when disconnected or missing HTTP client without flipping.
        ws.workspace.active_profile = "default".into();
        ws.workspace.overview.routines = vec![routine("r1", false)];
        ws.live
            .cached_routines
            .insert("default".into(), vec![routine("r1", false)]);
        ws.connection_mode = CM::Disconnected;
        ws.handle_overview_action(OA::ToggleRoutine("r1".into()), w, cx);
        assert!(!ws.workspace.overview.routines[0].enabled);
        assert_eq!(
            ws.shell.toasts.last().unwrap().title,
            "Routine update failed"
        );

        ws.connection_mode = CM::Connected;
        ws.secondary.upstream().set_connection(None);
        ws.handle_overview_action(OA::ToggleRoutine("r1".into()), w, cx);
        assert!(!ws.workspace.overview.routines[0].enabled);
    })
    .unwrap();
}

#[gpui::test]
fn toggle_routine_syncs_cache_and_ignores_stale_generation_and_other_profile(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx
        .add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    // `toggle_overview_routine` sends its HTTP outcome from a detached OS thread, so allow
    // off-thread wakes instead of relying on the worker beating the first `run_until_parked`.
    vcx.background_executor.allow_parking();

    // Stale connection generation suppresses rollback and error toast.
    let (url, h) = spawn_fail_server("500 Internal Server Error");
    let toasts_before = win
        .update(&mut vcx, |ws, w, cx| {
            ws.secondary.upstream().set_connection(Some(Connection {
                url,
                ..Default::default()
            }));
            ws.live.connection_generation = 1;
            ws.workspace.active_profile = "default".into();
            ws.workspace.overview.routines = vec![routine("r1", false)];
            ws.live
                .cached_routines
                .insert("default".into(), vec![routine("r1", false)]);
            ws.handle_overview_action(OA::ToggleRoutine("r1".into()), w, cx);
            assert!(ws.workspace.overview.routines[0].enabled);
            assert!(ws.live.cached_routines["default"][0].enabled);
            ws.live.connection_generation = 2;
            ws.shell.toasts.len()
        })
        .unwrap();
    h.join().unwrap();
    // `toggle_overview_routine` completes on a detached OS thread without a wake handle;
    // keep a bounded settle window so a late regression fails fast after the mock server exits.
    let mutated = poll_until(&mut vcx, Duration::from_millis(200), |vcx| {
        win.read_with(vcx, |ws, _| {
            !ws.workspace.overview.routines[0].enabled
                || !ws.live.cached_routines["default"][0].enabled
                || ws.shell.toasts.len() != toasts_before
        })
        .unwrap()
    });
    assert!(!mutated);

    // Profile switch reverts cached_routines for the originating profile without touching active profile.
    let (url2, h2) = spawn_fail_server("503 Service Unavailable");
    win.update(&mut vcx, |ws, w, cx| {
        ws.secondary.upstream().set_connection(Some(Connection {
            url: url2,
            ..Default::default()
        }));
        ws.workspace.active_profile = "default".into();
        ws.workspace.overview.routines = vec![routine("r1", false)];
        ws.live
            .cached_routines
            .insert("default".into(), vec![routine("r1", false)]);
        ws.handle_overview_action(OA::ToggleRoutine("r1".into()), w, cx);
        ws.workspace.active_profile = "other".into();
        ws.workspace.overview.routines = vec![routine("r1", true)];
    })
    .unwrap();
    h2.join().unwrap();
    let rolled_back = poll_until(&mut vcx, Duration::from_secs(2), |vcx| {
        win.read_with(vcx, |ws, _| {
            !ws.live.cached_routines["default"][0].enabled && ws.shell.toasts.len() > toasts_before
        })
        .unwrap()
    });
    assert!(rolled_back, "timed out waiting for routine rollback");
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.live.cached_routines["default"][0].enabled);
        assert!(ws.workspace.overview.routines[0].enabled);
        assert_eq!(
            ws.shell.toasts.last().unwrap().title,
            "Routine update failed"
        );
    })
    .unwrap();
}

#[gpui::test]
fn live_select_model_without_client_global_does_not_mutate_local_model(
    cx: &mut gpui::TestAppContext,
) {
    use wings_composer::model::ComposerMenu;
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if cx.has_global::<Pcg>() {
            let _ = cx.remove_global::<Pcg>();
        }
    });
    let win = cx
        .add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.available_models = vec![ModelOption {
            id: "m-new".into(),
            display_name: "New".into(),
            provider: "Nous".into(),
            context_label: String::new(),
            is_selected: false,
            badge: None,
        }];
        ws.workspace.composer.model_id = "m-old".into();
        ws.workspace.composer.model_display = "Old".into();
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_filter = "m-".into();
        ws.handle_composer_action(CA::SelectModel("m-new".into()), cx);
        assert_eq!(ws.workspace.composer.model_id, "m-old");
        assert_eq!(ws.workspace.composer.model_display, "Old");
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(ws.workspace.composer.model_filter.is_empty());

        let cp = &mut ws.workspace.composer;
        (cp.open_menu, cp.model_filter, cp.model_cursor) =
            (ComposerMenu::Model, "m-".into(), Some(0));
        ws.handle_composer_action(CA::SelectActiveModel, cx);
        let cp = &ws.workspace.composer;
        assert_eq!(
            (cp.model_id.as_str(), cp.model_display.as_str()),
            ("m-old", "Old")
        );
        assert!(!cp.available_models[0].is_selected);
        assert_eq!(cp.open_menu, ComposerMenu::None);
        assert!(cp.model_filter.is_empty());
    })
    .unwrap();
}

#[test]
fn secondary_fallback_route_and_error_sanitization() {
    use crate::secondary::SecondarySurfaceHost;
    use crate::secondary_fallback::{
        guest_route_from_message as grm, normalize_route_override as norm, retry_action,
        sanitize_fallback_text as san,
    };
    use wings_shell::model::{NavDestination as ND, ShellAction as SA};
    use wings_webview::bridge::PortalBridgeFromWeb as Msg;
    install_test_guards();
    for bad in [
        "",
        "  ",
        "###",
        "//evil.test/x",
        "#//evil.test",
        "\\evil",
        "/\\evil",
        "/a\r\nb",
        "/a\0b",
    ] {
        assert_eq!(norm(Some(bad), "/settings"), "/settings", "{bad:?}");
        assert_eq!(retry_action(ND::Settings, bad), SA::SelectNav(ND::Settings));
    }
    assert_eq!(
        norm(Some("settings?tab=config:model"), "/"),
        "/settings?tab=config:model"
    );
    assert!(
        grm(&Msg::Ready {
            boot_ms: 1,
            route: "//evil.test".into(),
            output_hash: None,
        })
        .is_none()
    );
    let rc = |path: &str, search: &str| Msg::RouteChanged {
        path: path.into(),
        search: search.into(),
        view: String::new(),
        title: String::new(),
    };
    assert!(grm(&rc("/settings", "?a=1\x00")).is_none());
    assert_eq!(
        grm(&rc("settings", "tab=gateway")).as_deref(),
        Some("/settings?tab=gateway")
    );
    let host = SecondarySurfaceHost::default();
    host.upstream().set_connection(Some(Connection {
        url: "http://127.0.0.1:9".into(),
        token: "tok-live-9876".into(),
        ..Default::default()
    }));
    let sec = host.active_secret();
    let r = san(
        "/settings?tab=gateway&token=qsec&x=tok-live-9876\x1b[31m",
        &[&sec],
    );
    assert!(r.starts_with("/settings?tab=gateway&token=[redacted]&x=[redacted]"));
    assert!(!r.contains("qsec") && !r.contains(&sec) && !r.contains('\x1b'));
    let n = san(
        "err tok-live-9876 https://u:pw@gw.example.test?t=1\0",
        &[&sec],
    );
    assert!(n.contains("[redacted]") && n.contains("https://gw.example.test"));
    assert!(!n.contains(&sec) && !n.contains("pw") && !n.contains('\0'));
}

#[gpui::test]
fn workspace_keys_model_picker_modifier_guards_and_hidden_search(cx: &mut gpui::TestAppContext) {
    use gpui::{Focusable, KeyDownEvent, Keystroke};
    use wings_composer::model::ComposerMenu;
    use wings_shell::model::{CommandItem, NavDestination};

    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let sid = base.create_new_chat(None);
    let win =
        cx.add_window(|_, cx| Ws::from_loaded(base, CM::Fixture, RuntimeOptions::default(), cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let ev = |spec: &'static str, ch: Option<&str>| {
        let mut e = KeyDownEvent {
            keystroke: Keystroke::parse(spec).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        e.keystroke.key_char = ch.map(str::to_owned);
        e
    };
    let mk_m = |provider: &str, display: &str, sel: bool| ModelOption {
        id: "shared/m".into(),
        display_name: display.into(),
        provider: provider.into(),
        context_label: String::new(),
        is_selected: sel,
        badge: None,
    };
    win.update(&mut vcx, |ws, w, cx| {
        // Root-focused model picker Enter disambiguates shared IDs via `SelectModelFrom`,
        // prefers `is_selected` over `model_id`, and respects `model_provider_filter`.
        ws.workspace.available_models = vec![
            mk_m("Nous", "Shared Nous", false),
            mk_m("OpenRouter", "Shared OR", true),
        ];
        let reset_picker = |ws: &mut Ws| {
            ws.workspace.composer.available_models = ws.workspace.available_models.clone();
            ws.workspace.composer.model_id = "shared/m".into();
            ws.workspace.composer.model_display = "Initial".into();
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            ws.workspace.composer.model_cursor = None;
            ws.workspace.composer.model_filter.clear();
            ws.workspace.composer.model_provider_filter = None;
        };
        reset_picker(ws);
        // Idle Enter closes on the checked provider, without reapplying its label.
        ws.handle_key_down(&ev("enter", None), w, cx);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert_eq!(ws.workspace.composer.model_display, "Initial");
        assert!(!ws.workspace.composer.available_models[0].is_selected);
        assert!(ws.workspace.composer.available_models[1].is_selected);

        reset_picker(ws);
        ws.workspace.composer.available_models[1].is_selected = false;
        ws.workspace.composer.model_provider_filter = Some("OpenRouter".into());
        ws.handle_key_down(&ev("enter", None), w, cx);
        assert_eq!(ws.workspace.composer.model_display, "Shared OR");

        reset_picker(ws);
        ws.workspace.composer.available_models[0].is_selected = true;
        ws.workspace.composer.available_models[1].is_selected = false;
        ws.handle_key_down(&ev("down", None), w, cx);
        ws.handle_key_down(&ev("enter", None), w, cx);
        assert_eq!(ws.workspace.composer.model_display, "Shared OR");

        reset_picker(ws);
        ws.workspace.composer.model_filter = "no-match".into();
        ws.handle_key_down(&ev("enter", None), w, cx);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
        assert_eq!(ws.workspace.composer.model_display, "Initial");
        ws.workspace.available_models = vec![mk_m("  ", "Bare", true)];
        reset_picker(ws);
        ws.handle_key_down(&ev("enter", None), w, cx);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert_eq!(ws.workspace.composer.model_display, "Initial");
        assert!(ws.workspace.composer.available_models[0].is_selected);
        reset_picker(ws);
        ws.workspace.composer.available_models[0].is_selected = false;
        ws.workspace.composer.model_id = "other".into();
        ws.workspace.composer.model_filter = "Bare".into();
        ws.handle_key_down(&ev("enter", None), w, cx);
        assert_eq!(ws.workspace.composer.model_display, "Bare");
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.workspace.composer.model_filter.clear();

        // Modified Enter/Escape must not confirm or cancel delete/rename modals, and
        // `toggle_command_palette` must not open behind an active modal or steal focus.
        ws.delete = Some(crate::delete_modal::DeleteSessionState::new(
            sid.clone(),
            "Keep".into(),
        ));
        for s in [
            "cmd-enter",
            "ctrl-enter",
            "alt-enter",
            "shift-enter",
            "cmd-escape",
            "alt-escape",
            "shift-escape",
        ] {
            ws.handle_key_down(&ev(s, None), w, cx);
        }
        ws.toggle_command_palette(w, cx);
        assert!(
            ws.delete.is_some()
                && ws.workspace.sessions.contains_key(&sid)
                && !ws.shell.command_palette_open
        );
        ws.delete = None;

        ws.begin_rename_session(&sid, w, cx);
        ws.rename_input
            .update(cx, |i, cx| i.set_text("Changed", cx));
        for s in ["cmd-enter", "alt-enter", "shift-enter", "cmd-escape"] {
            ws.handle_key_down(&ev(s, None), w, cx);
        }
        ws.toggle_command_palette(w, cx);
        assert!(ws.rename.is_some() && !ws.shell.command_palette_open);
        assert!(ws.rename_input.read(cx).focus_handle(cx).is_focused(w));
        assert_ne!(ws.workspace.sessions[&sid].title, "Changed");
        ws.cancel_rename_session(Some(w), cx);

        // Command palette ignores modified controls, accepts space without key_char, and wraps.
        ws.shell.commands = vec![
            CommandItem::new("open-settings", "Open Settings"),
            CommandItem::new("toggle-overview", "Toggle Overview"),
        ];
        ws.shell.command_palette_open = true;
        ws.shell.command_query = "ab".into();
        ws.shell.command_selected_index = usize::MAX;
        for s in [
            "cmd-shift-k",
            "cmd-enter",
            "alt-enter",
            "shift-enter",
            "cmd-backspace",
            "alt-backspace",
            "cmd-escape",
        ] {
            ws.handle_key_down(&ev(s, None), w, cx);
        }
        assert!(
            ws.shell.command_palette_open
                && ws.shell.command_query == "ab"
                && ws.shell.active_nav == NavDestination::Chats
        );
        ws.handle_key_down(&ev("space", None), w, cx);
        assert_eq!(ws.shell.command_query, "ab ");
        ws.shell.command_query.clear();
        ws.shell.command_selected_index = usize::MAX;
        ws.handle_key_down(&ev("up", None), w, cx);
        assert_eq!(ws.shell.command_selected_index, (usize::MAX % 2 + 1) % 2);
        ws.handle_key_down(&ev("down", None), w, cx);
        assert_eq!(ws.shell.command_selected_index, usize::MAX % 2);
        ws.shell.command_palette_open = false;

        // Modified Escape does not dismiss overlays; Alt+Backspace does not pop filter;
        // collapsing sidebar blurs search and hidden search ignores typing/Escape.
        ws.shell.tab_menu_open = true;
        ws.handle_key_down(&ev("cmd-escape", None), w, cx);
        assert!(ws.shell.tab_menu_open);
        ws.shell.tab_menu_open = false;

        ws.shell.sidebar_open = true;
        ws.workspace.sidebar.search_focused = true;
        ws.workspace.sidebar.search_query = "hi".into();
        ws.handle_key_down(&ev("alt-backspace", None), w, cx);
        assert_eq!(ws.workspace.sidebar.search_query, "hi");
        ws.toggle_sidebar(cx);
        assert!(!ws.shell.sidebar_open && !ws.workspace.sidebar.search_focused);
        ws.workspace.sidebar.search_focused = true;
        ws.handle_key_down(&ev("x", Some("x")), w, cx);
        assert_eq!(ws.workspace.sidebar.search_query, "hi");
        assert!(!ws.dismiss_transient_overlays(cx));
    })
    .unwrap();
}

#[gpui::test]
fn select_active_model_forwards_to_live_client_and_skips_empty_matches(
    cx: &mut gpui::TestAppContext,
) {
    use wings_composer::model::ComposerMenu;
    use wings_protocol::api::Command;
    use wings_protocol::core::{CatalogProvider, Model};

    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx
        .add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let mk = |provider: &str, id: &str, sel: bool| ModelOption {
        id: id.into(),
        display_name: format!("{provider}/{id}"),
        provider: provider.into(),
        context_label: String::new(),
        is_selected: sel,
        badge: None,
    };
    let cat = |slug: &str, name: &str, models: &[&str]| CatalogProvider {
        slug: slug.into(),
        name: name.into(),
        models: models.iter().map(|s| (*s).into()).collect(),
        ..Default::default()
    };
    let next_model_rpc = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && method == "session.mutate"
                && params["operation"] == "model"
            {
                return Some((
                    params["payload"]["provider"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    params["payload"]["model"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                ));
            }
        }
        None
    };
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.chat.id = "sess-1".into();
        client.model_catalog = vec![
            cat("nous", "Nous", &["shared/m", "bare/m"]),
            cat("openrouter", "OpenRouter", &["shared/m", "bare/m"]),
            cat("alt", "Alt", &["alt/deep"]),
        ];
        cx.set_global(Pcg(client));
        let short = vec![
            mk("Nous", "shared/m", true),
            mk("OpenRouter", "shared/m", false),
        ];
        let full = vec![
            short[0].clone(),
            short[1].clone(),
            mk("Alt", "alt/deep", false),
        ];
        let cp = &mut ws.workspace.composer;
        (cp.available_models, cp.searchable_models) = (short, full);
        cp.open_menu = ComposerMenu::Model;

        // Down + SelectActiveModel disambiguates shared ID and sends session.mutate.
        ws.handle_composer_action(CA::MoveModelCursor(1), cx);
        ws.handle_composer_action(CA::SelectActiveModel, cx);
        assert_eq!(
            next_model_rpc(&mut rx),
            Some(("openrouter".into(), "shared/m".into()))
        );
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);

        // Non-featured search match in searchable_models also forwards to live client.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_filter = "deep".into();
        ws.handle_composer_action(CA::SelectActiveModel, cx);
        assert_eq!(
            next_model_rpc(&mut rx),
            Some(("alt".into(), "alt/deep".into()))
        );

        // Idle SelectActiveModel on an already-selected blank-provider row dismisses
        // without sending an RPC or flipping selection (pinned Desktop model-catalog-menu.tsx:614).
        ws.live.model_lookup.insert(
            "bare/m".into(),
            Model {
                provider: "nous".into(),
                model: "bare/m".into(),
            },
        );
        let bare_pair = [mk("OpenRouter", "bare/m", false), mk("  ", "bare/m", true)];
        {
            let cp = &mut ws.workspace.composer;
            cp.available_models = bare_pair.to_vec();
            cp.searchable_models.clear();
            (cp.open_menu, cp.model_filter, cp.model_cursor) =
                (ComposerMenu::Model, String::new(), None);
            cp.model_picker.p2.active_row_key = None;
            cp.model_picker.p2.active_row_cursor = None;
        }
        ws.handle_composer_action(CA::SelectActiveModel, cx);
        assert_eq!(next_model_rpc(&mut rx), None);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(!ws.workspace.composer.available_models[0].is_selected);
        assert!(ws.workspace.composer.available_models[1].is_selected);

        // Explicit navigation onto a non-selected blank-provider row after a named
        // provider on a shared ID forwards provider = None (falling back to
        // live.model_lookup, then omitting provider when unmapped).
        let bare_unselected = [mk("OpenRouter", "bare/m", true), mk("  ", "bare/m", false)];
        for expect_provider in ["nous", ""] {
            let cp = &mut ws.workspace.composer;
            cp.available_models = bare_unselected.to_vec();
            cp.searchable_models.clear();
            (cp.open_menu, cp.model_filter, cp.model_cursor) =
                (ComposerMenu::Model, String::new(), None);
            cp.model_picker.p2.active_row_key = None;
            cp.model_picker.p2.active_row_cursor = None;
            ws.handle_composer_action(CA::MoveModelCursor(1), cx);
            ws.handle_composer_action(CA::SelectActiveModel, cx);
            assert_eq!(
                next_model_rpc(&mut rx),
                Some((expect_provider.into(), "bare/m".into()))
            );
            assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
            ws.live.model_lookup.remove("bare/m");
        }

        // Unmatched filter emits no RPC and leaves the model picker open.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_filter = "no-such-model".into();
        ws.handle_composer_action(CA::SelectActiveModel, cx);
        assert_eq!(next_model_rpc(&mut rx), None);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
    })
    .unwrap();
}

#[gpui::test]
fn select_composer_model_in_restores_focus_unless_blocked(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable;
    use wings_composer::model::ComposerMenu;
    use wings_shell::model::NavDestination;

    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win =
        cx.add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let mk = |id: &str, sel: bool| ModelOption {
        id: id.into(),
        display_name: id.into(),
        provider: "Nous".into(),
        context_label: String::new(),
        is_selected: sel,
        badge: None,
    };
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.available_models = vec![mk("m-1", true), mk("m-2", false)];
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        w.focus(&ws.focus, cx);
        let restored = super::select_composer_model_in(ws, None, "m-2".into(), Some(w), cx);
        assert!(restored);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));

        // Open menu prevents focus restore.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        w.focus(&ws.focus, cx);
        assert!(!ws.restore_composer_focus_after_picker(Some(w), cx));
        assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));

        // Active modal or non-native nav prevents focus restore.
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.delete = Some(crate::delete_modal::DeleteSessionState::new(
            "s1".into(),
            "Keep".into(),
        ));
        assert!(!ws.restore_composer_focus_after_picker(Some(w), cx));
        ws.delete = None;
        ws.shell.active_nav = NavDestination::Settings;
        assert!(!ws.restore_composer_focus_after_picker(Some(w), cx));
        ws.shell.active_nav = NavDestination::Chats;

        // Live selection also restores focus to composer_input.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        cx.set_global(Pcg(client));
        ws.connection_mode = CM::Connected;
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        w.focus(&ws.focus, cx);
        assert!(super::select_composer_model_in(
            ws,
            Some("nous".into()),
            "m-2".into(),
            Some(w),
            cx,
        ));
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .unwrap();
}
