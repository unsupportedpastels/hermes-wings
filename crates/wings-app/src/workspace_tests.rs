//! Integration tests for golden-fixture hydration, 32-state presets,
//! five-crate [`WingsWorkspace`] rendering, interactive actions, keyboard
//! shortcuts, CLI parsing, font scanning, and lazy secondary webview lifecycle.
use crate::fixture_loader::{
    LoadedWorkspace, STATE_PRESET_IDS, apply_state_preset, preset_viewport,
};
use crate::fonts::{attach_fonts_to_assets, scan_font_assets};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals, webview_count};
use crate::prefs::UiPrefs;
use crate::secondary::SECONDARY_IDLE_TTL;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace, resolve_startup_prefs};
use crate::{RuntimeOptions, install_test_guards, parse_args};
use gpui::{
    BorrowAppContext, Focusable, KeyDownEvent, Keystroke, Modifiers, VisualTestContext,
    WindowHandle,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction, ComposerMenu, EffortLevel};
use wings_overview::model::{ItemFilter, NeedsYouItem, OverviewAction};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Session, Tab};
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::model::{SidebarAction, encode_fleet_agent_target};
use wings_transcript::model::{LinkHoverState, TranscriptAction};
use wings_ui::{Theme, ThemeMode, WingsAssets};
use wings_webview::embed::{PortalUpstream, UpstreamError, WsSocketKind, WsTicketTarget};
fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}
fn load_golden_workspace() -> LoadedWorkspace {
    let path = fixtures_dir().join("golden-state.json");
    LoadedWorkspace::load_from_path(&path).expect("load fixtures/golden-state.json")
}
fn open_fixture(
    base: LoadedWorkspace,
    cx: &mut gpui::TestAppContext,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}
type Ws = WingsWorkspace;
type LivePair = (
    WindowHandle<Ws>,
    VisualTestContext,
    UnboundedReceiver<Command>,
);
fn open_live_pair(cx: &mut gpui::TestAppContext) -> LivePair {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let (mut client, mut conn) = (Client::new(tx), Connection::default());
        (conn.url, conn.token) = ("http://127.0.0.1:18644".into(), "tok".into());
        client.connect(conn);
        client.event(Event::Connecting("dial".into()));
        client.event(Event::Connected);
        let id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|c| match c {
                Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                _ => None,
            })
            .expect("profiles.list");
        let p = |n: &str| {
            json!({"name":n,"last_session":null,"canonical_session":null,"worker_session":null})
        };
        let result = Ok(json!({"profiles": [p("default"), p("alpha")]}));
        client.event(Event::Result { id, result });
        cx.set_global(Pcg(client));
    });
    let (b, o) = (LoadedWorkspace::empty(None), RuntimeOptions::default());
    let win = cx.add_window(|_, cx| Ws::from_loaded(b, ConnectionMode::Connected, o, cx));
    (win, VisualTestContext::from_window(win.into(), cx), rx)
}
#[gpui::test]
fn rejected_live_send_preserves_composer_draft(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx, _rx) = open_live_pair(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_live_after(w, cx);
        let run = |ws: &mut Ws, txt: &str, want: &str, cx: &mut gpui::Context<Ws>| {
            ws.workspace.composer.text = txt.into();
            ws.sync_composer_input(cx);
            ws.flush_live_draft(cx);
            ws.submit_live_draft(cx);
            let inp = ws.composer_input.read(cx).text().to_owned();
            let tab = cx.global::<Pcg>().0.tabs[0].draft.as_str();
            assert!((ws.workspace.composer.text.as_str(), inp.as_str(), tab) == (want, want, want));
        };
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].creating = Some("x".into()));
        run(ws, "  keep busy  ", "  keep busy  ", cx);
        cx.update_global::<Pcg, _>(|g, _| (g.0.tabs[0].creating, g.0.tabs[0].retry) = (None, true));
        run(ws, "keep retry", "keep retry", cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].retry = false);
        run(ws, "send ok", "", cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].creating = None);
        run(ws, "   ", "", cx);
    })
    .unwrap();
}
#[gpui::test]
fn live_tab_drafts_sync_across_tab_and_agent_switches(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx, _rx) = open_live_pair(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_live_after(w, cx);
        ws.composer_input.update(cx, |i, cx| {
            gpui::EntityInputHandler::replace_text_in_range(i, None, "draft-A", w, cx);
        });
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        let a_id = ws.shell.tabs[0].id.clone();
        let td = |cx: &gpui::Context<Ws>, i: usize| cx.global::<Pcg>().0.tabs[i].draft.clone();
        assert_eq!(td(cx, 0), "draft-A");
        ws.handle_shell_action(ShellAction::NewTab, w, cx);
        assert!(ws.workspace.composer.text.is_empty() && ws.composer_input.read(cx).text() == "");
        assert_eq!(td(cx, 0), "draft-A");
        ws.workspace.composer.text = "draft-B".into();
        ws.sync_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "draft-B");
        ws.handle_shell_action(ShellAction::SelectTab(a_id), w, cx);
        assert!(ws.workspace.composer.text == "draft-A" && td(cx, 1) == "draft-B");
        assert_eq!(ws.composer_input.read(cx).text(), "draft-A");
        ws.handle_sidebar_action(SidebarAction::NewChatForAgent("alpha".into()), w, cx);
        let ok = td(cx, 0) == "draft-A" && td(cx, 1) == "draft-B";
        assert!(ws.workspace.composer.text.is_empty() && ok);
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = wings_protocol::core::Phase::Online);
        ws.workspace.composer.text = "draft-C".into();
        let c_id = ws.shell.tabs[2].id.clone();
        ws.handle_shell_action(ShellAction::CloseTab(c_id), w, cx);
        let inp = ws.composer_input.read(cx).text().to_owned();
        assert!(ws.workspace.composer.text == "draft-B" && inp == "draft-B");
        let c = &cx.global::<Pcg>().0;
        let has_c = c
            .closed_drafts()
            .any(|(p, _, _, d)| p == "alpha" && d == "draft-C");
        assert!(has_c);
        ws.handle_sidebar_action(SidebarAction::SelectSession("s-other".into()), w, cx);
        let ok = td(cx, 0) == "draft-A" && td(cx, 1) == "draft-B";
        assert!(ws.workspace.composer.text.is_empty() && ok);
    })
    .unwrap();
}
#[gpui::test]
fn live_session_title_and_delete_filter_by_profile(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx, _rx) = open_live_pair(cx);
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.sessions.push(Session {
                id: "shared".into(),
                title: "D0".into(),
                detail: String::new(),
                busy: false,
                active_at: 0.0,
            });
            let set = |t: &mut Tab, p: &str, ti: &str| {
                (t.profile, t.chat.id, t.chat.stored, t.chat.title) =
                    (p.into(), "shared".into(), "shared".into(), ti.into());
            };
            set(&mut g.0.tabs[0], "default", "D0");
            let mut t1 = Tab::new(99);
            set(&mut t1, "alpha", "A0");
            g.0.tabs.push(t1);
            g.0.selected = 0;
        });
        ws.sync_live_after(w, cx);
        ws.workspace.active_profile = "default".into();
        ws.workspace.active_session_id = Some("shared".into());
        for p in ["default", "alpha"] {
            let pins = ws.live.cached_pinned.entry(p.into()).or_default();
            pins.insert("shared".into());
        }
        let titles = |cx: &gpui::Context<Ws>| {
            let c = &cx.global::<Pcg>().0;
            [
                &c.sessions[0].title,
                &c.tabs[0].chat.title,
                &c.tabs[1].chat.title,
            ]
            .map(String::clone)
        };
        ws.apply_live_session_title("alpha", "shared", "A1", cx);
        assert_eq!(titles(cx), ["D0", "D0", "A1"]);
        ws.apply_live_session_title("default", "shared", "D1", cx);
        assert_eq!(titles(cx), ["D1", "D1", "A1"]);
        ws.apply_live_session_delete("alpha", "shared", cx);
        let c = &cx.global::<Pcg>().0;
        assert!(c.sessions.len() == 1 && c.tabs.len() == 1 && c.tabs[0].profile == "default");
        let pins = &ws.live.cached_pinned;
        assert!(pins["default"].contains("shared") && !pins["alpha"].contains("shared"));
        assert!(ws.workspace.active_session_id.as_deref() == Some("shared"));
        assert!(ws.workspace.sidebar.pinned.iter().any(|r| r.id == "shared"));
    })
    .unwrap();
}
#[gpui::test]
fn open_attachment_picker_ignores_stale_generation(cx: &mut gpui::TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wings-pick-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));
    let file = dir.join("note.txt");
    std::fs::write(&file, b"hi").unwrap();
    let (win, mut vcx, _rx) = open_live_pair(cx);
    for (bump, want) in [(true, 0), (false, 1)] {
        let (tx, rx) = async_channel::bounded(1);
        win.update(&mut vcx, |ws, _, cx| {
            ws.live.connection_generation = 10;
            ws.open_attachment_picker_with(|_| async move { rx.recv().await.ok().flatten() }, cx);
            ws.live.connection_generation += u64::from(bump);
        })
        .unwrap();
        let _ = tx.try_send(Some(vec![file.clone()]));
        vcx.run_until_parked();
        assert_eq!(
            cx.read(|cx| cx.global::<Pcg>().0.tabs[0].files.items().len()),
            want
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}
fn key_event(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> KeyDownEvent {
    let keystroke = Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: key_char.map(str::to_owned),
    };
    KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    }
}
#[test]
fn golden_fixture_matches_canonical_counts_and_previews() {
    install_test_guards();
    let ws = load_golden_workspace();
    let hermes = ws.agent("primary-agent").expect("Hermes agent");
    assert!(hermes.card.display_name == "Hermes" && !hermes.card.is_bot);
    assert!(hermes.card.subtitle() == "5 projects · 138 chats" && hermes.pinned.len() == 8);
    let counts: Vec<_> = hermes.projects.iter().map(|p| p.count).collect();
    assert!(counts == [8, 10, 8, 1, 2] && hermes.routines.len() == 1);
    assert_eq!(
        hermes.pinned.iter().filter(|r| r.is_branch_child).count(),
        3
    );
    assert_eq!(hermes.pinned.iter().filter(|r| r.unread).count(), 1);
    assert_eq!(hermes.routines[0].name, "daily-health-check");
    let atlas = ws.agent("bot-agent").expect("Atlas agent");
    assert!(atlas.card.display_name == "Atlas" && atlas.card.is_bot);
    assert_eq!(atlas.card.subtitle(), "2 chats");
    assert_eq!(
        atlas.overview.effective_screen_status_label(),
        "Screen is off"
    );
    let (many, one) = (
        &ws.sessions["chat-many-items"],
        &ws.sessions["chat-one-item"],
    );
    assert!(many.items.total() == 36 && many.items.show_filter_pills());
    assert!(one.items.total() == 1 && !one.items.show_filter_pills());
    let tr = &ws.transcript;
    assert!(tr.lookup_pr_preview("acme/widget-app#252").is_some());
    assert!(tr.lookup_pr_preview("acme/widget-app#261").is_some());
    assert!(tr.lookup_linear_preview("acme/ENG-418").is_some());
    let rich = &ws.sessions["chat-rich"];
    assert!(!rich.messages.is_empty() && rich.messages.iter().any(|m| !m.tool_calls.is_empty()));
    assert!(rich.messages.iter().any(|m| m.approval.is_some()));
    assert!(!ws.available_models.is_empty() && ws.composer.model_id == "mock-reasoning-pro");
    assert!(ws.composer.model_display.contains("Mock Reasoning Pro"));
    assert!(ws.composer.effort_levels.contains(&EffortLevel::High));
}
#[test]
fn all_32_state_presets_from_states_json_apply_cleanly() {
    install_test_guards();
    let raw = std::fs::read_to_string(fixtures_dir().join("states.json"))
        .expect("read fixtures/states.json");
    let json: Value = serde_json::from_str(&raw).expect("parse states.json");
    let states = json["states"].as_array().expect("states array");
    assert_eq!(states.len(), 32);
    assert_eq!(STATE_PRESET_IDS.len(), 32);
    let mut ws = load_golden_workspace();
    let mut theme = Theme::dark();
    let mut shell = ws.initial_shell_state(ThemeMode::Dark);
    for entry in states {
        let id = entry["id"].as_str().expect("state id");
        let expected_theme = entry["theme"].as_str().expect("state theme");
        assert!(STATE_PRESET_IDS.contains(&id), "missing '{id}'");
        assert!(preset_viewport(id).is_some(), "missing viewport for '{id}'");
        let ok = apply_state_preset(&mut ws, &mut theme, &mut shell, id);
        assert!(ok && theme.is_dark() == (expected_theme == "dark"), "{id}");
    }
    let bad = apply_state_preset(&mut ws, &mut theme, &mut shell, "no-such-state");
    assert!(!bad && preset_viewport("no-such-state").is_none());
}
#[gpui::test]
fn workspace_renders_key_presets_with_zero_webviews(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_fixture(load_golden_workspace(), cx);
    let raw = [
        "shell-idle-dark-1440 shell-idle-light-1440 composer-effort-picker-open-dark",
        "overview-plain-agent-1-item overview-plain-agent-36-items overview-bot-agent-screen-off",
        "transcript-pr-hover-open transcript-linear-hover-open nav-rail-zoom-dark",
    ]
    .join(" ");
    for state_id in raw.split_whitespace() {
        win.update(&mut vcx, |ws, _, cx| {
            assert!(ws.apply_preset(state_id, cx), "failed preset {state_id}");
            assert_eq!(webview_count(cx), 0, "expected 0 webviews on {state_id}");
            let (ov, sh) = (&ws.workspace.overview, &ws.shell);
            let (hov, menu) = (
                &ws.workspace.transcript.active_hover,
                &ws.workspace.composer.open_menu,
            );
            let (so, sc, fl) = (sh.overview_open, ov.shows_screen(), ov.shows_item_filters());
            let ok = match state_id {
                "shell-idle-light-1440" => !ws.theme.is_dark(),
                "composer-effort-picker-open-dark" => *menu == ComposerMenu::Effort,
                "overview-plain-agent-1-item" => so && !sc && !fl,
                "overview-plain-agent-36-items" => so && !sc && fl,
                "overview-bot-agent-screen-off" => so && sc,
                "transcript-pr-hover-open" => matches!(hov, LinkHoverState::GitHubPr(_, Some(_))),
                "transcript-linear-hover-open" => {
                    matches!(hov, LinkHoverState::LinearIssue(_, Some(_)))
                }
                "nav-rail-zoom-dark" => sh.rail_collapsed,
                _ => true,
            };
            assert!(ok, "{state_id}");
        })
        .expect("update preset");
        vcx.run_until_parked();
        vcx.update(|_, cx| assert_eq!(webview_count(cx), 0, "webview on {state_id}"));
    }
}
#[gpui::test]
fn secondary_surface_is_lazy_reused_and_evicted_after_idle_ttl(cx: &mut gpui::TestAppContext) {
    use NavDestination as Nd;
    let (window, mut vcx) = open_fixture(load_golden_workspace(), cx);
    let t0 = Instant::now();
    window
        .update(&mut vcx, |ws, window, cx| {
            assert_eq!(webview_count(cx), 0);
            for (nav, n) in [(Nd::Chats, 0), (Nd::Market, 1), (Nd::Settings, 1)] {
                ws.handle_shell_action(ShellAction::SelectNav(nav), window, cx);
                assert!(ws.shell.active_nav == nav && webview_count(cx) == n);
            }
        })
        .expect("open secondary routes");
    vcx.run_until_parked();
    window
        .update(&mut vcx, |ws, window, cx| {
            ws.navigate_to(Nd::Chats, t0, window, cx);
            assert!(ws.shell.active_nav == Nd::Chats && webview_count(cx) == 1);
            let ttl = SECONDARY_IDLE_TTL;
            assert!(!ws.evict_secondary_if_idle(t0 + Duration::from_secs(120), ttl, cx));
            assert_eq!(webview_count(cx), 1);
            assert!(ws.evict_secondary_if_idle(t0 + Duration::from_secs(200), ttl, cx));
            assert_eq!(webview_count(cx), 0);
        })
        .expect("hide and evict secondary surface");
}
#[gpui::test]
fn interactive_actions_and_keyboard_shortcuts_update_workspace(cx: &mut gpui::TestAppContext) {
    let (window, mut vcx) = open_fixture(load_golden_workspace(), cx);
    window
        .update(&mut vcx, |ws, window, cx| {
            let act = |s: &str| SidebarAction::SelectAgent(s.into());
            let go = |ws: &mut Ws, k, ch, m, w: &mut _, cx: &mut _| {
                ws.handle_key_down(&key_event(k, ch, m), w, cx);
            };
            ws.handle_sidebar_action(act("bot-agent"), window, cx);
            let lbl = ws.workspace.overview.agent.effective_screen_status_label();
            assert!(ws.workspace.overview.shows_screen() && lbl == "Screen is off");
            ws.handle_sidebar_action(act("primary-agent"), window, cx);
            assert!(!ws.workspace.overview.shows_screen());
            ws.handle_sidebar_action(
                SidebarAction::SelectSession("chat-many-items".into()),
                window,
                cx,
            );
            assert_eq!(ws.workspace.overview.items.total(), 36);
            ws.handle_overview_action(OverviewAction::SetItemFilter(ItemFilter::Files), window, cx);
            assert!(ws.workspace.overview.filtered_items().len() == 6 && ws.theme.is_dark());
            ws.toggle_theme(cx);
            assert!(!ws.theme.is_dark() && Theme::current(cx).mode == ThemeMode::Light);
            let none = Modifiers::none();
            ws.handle_composer_action(ComposerAction::ToggleMenu(ComposerMenu::Effort), cx);
            assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Effort);
            go(ws, "escape", None, none, window, cx);
            assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
            ws.handle_transcript_action(
                TranscriptAction::HoverPr("acme/widget-app#252".into()),
                cx,
            );
            assert!(matches!(
                ws.workspace.transcript.active_hover,
                LinkHoverState::GitHubPr(_, Some(_))
            ));
            go(ws, "escape", None, none, window, cx);
            assert_eq!(ws.workspace.transcript.active_hover, LinkHoverState::None);
            let cmd = Modifiers::secondary_key(cx);
            go(ws, "k", None, cmd, window, cx);
            assert!(ws.shell.command_palette_open);
            go(ws, "escape", None, none, window, cx);
            assert!(!ws.shell.command_palette_open);
            let (sb, ov) = (ws.shell.sidebar_open, ws.shell.overview_open);
            go(ws, "b", None, cmd, window, cx);
            go(ws, "j", None, cmd, window, cx);
            assert!(ws.shell.sidebar_open == !sb && ws.shell.overview_open == !ov);
            go(ws, "n", None, cmd, window, cx);
            go(ws, "z", Some("nope"), none, window, cx);
            assert!(
                ws.workspace.transcript.messages.is_empty()
                    && ws.workspace.composer.text.is_empty()
            );
            ws.composer_input.update(cx, |i, cx| {
                gpui::EntityInputHandler::replace_text_in_range(i, None, "Hi\nthere", window, cx);
            });
        })
        .expect("interactive actions");
    vcx.run_until_parked();
    window
        .update(&mut vcx, |ws, _, cx| {
            assert_eq!(ws.workspace.composer.text, "Hi\nthere");
            ws.submit_composer_draft(cx);
            assert!(ws.workspace.composer.text.is_empty());
            assert_eq!(ws.composer_input.read(cx).text(), "");
            assert_eq!(ws.workspace.transcript.messages.len(), 1);
            assert_eq!(ws.workspace.transcript.messages[0].content, "Hi\nthere");
            assert_eq!(webview_count(cx), 0);
        })
        .expect("submit composer draft");
}
#[test]
fn parse_args_supports_extended_workspace_flags() {
    install_test_guards();
    let args: Vec<_> = "--fixture fixtures/golden-state.json --state overview-plain-agent-36-items --size 1440x900 --fonts-dir assets/fonts --exit-after-ms 250 --list-states".split_whitespace().collect();
    let p = parse_args(&sv(&args));
    assert!(p.parse_error.is_none() && p.fixture_mode && p.list_states);
    assert!(p.fixture_path == Some(PathBuf::from("fixtures/golden-state.json")));
    assert!(p.state_preset.as_deref() == Some("overview-plain-agent-36-items"));
    assert!(p.window_size == Some((1440, 900)) && p.exit_after_ms == Some(250));
    assert!(p.fonts_dir == Some(PathBuf::from("assets/fonts")));
    let inline = parse_args(&sv(&["--fixture=custom.json", "--size=900X760"]));
    assert!(inline.parse_error.is_none() && inline.window_size == Some((900, 760)));
    assert!(inline.fixture_path == Some(PathBuf::from("custom.json")));
    let bads = "--fixture=|--size 1440|--size 10x10|--exit-after-ms nope|--list-states=1";
    for bad in bads.split('|') {
        let a: Vec<_> = bad.split_whitespace().collect();
        assert!(parse_args(&sv(&a)).parse_error.is_some());
    }
}
#[test]
fn upstream_offline_and_url_validation_behave_safely() {
    install_test_guards();
    let u = GatewayPortalUpstream::offline();
    assert!(!u.is_connected());
    let r1 = u.api_request("GET", "/api/health", None, &[], &[]);
    let r2 = u.api_request("GET", "no-slash", None, &[], &[]);
    assert!(matches!(r1, Err(UpstreamError::Transport(_))));
    assert!(matches!(r2, Err(UpstreamError::InvalidRequest(_))));
    let t = WsTicketTarget {
        socket: WsSocketKind::Gateway,
        connection_id: "local".into(),
        profile: "default".into(),
        plugin_id: None,
        path: None,
    };
    let r3 = u.mint_ws_ticket(&t);
    assert!(matches!(r3, Err(UpstreamError::Transport(_))));
    assert!(u.open_external("https://example.test/docs").is_ok());
    let bad = u.open_external("javascript:alert(1)");
    assert!(matches!(bad, Err(UpstreamError::Forbidden(_))));
}
#[test]
fn font_scanner_reads_ttf_otf_and_skips_woff2_and_empty() {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-fonts-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp font dir");
    std::fs::write(dir.join("a.ttf"), b"fake-ttf").expect("write ttf");
    std::fs::write(dir.join("b.OTF"), b"fake-otf").expect("write otf");
    std::fs::write(dir.join("c.woff2"), b"skip-woff2").expect("write woff2");
    std::fs::write(dir.join("empty.ttf"), b"").expect("write empty ttf");
    let fonts = scan_font_assets(&dir);
    let paths: Vec<&str> = fonts.iter().map(|f| f.asset_path.as_str()).collect();
    assert_eq!(paths, vec!["fonts/a.ttf", "fonts/b.OTF"]);
    let assets = attach_fonts_to_assets(WingsAssets::new(), &fonts);
    assert_eq!(assets.font_data().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
#[gpui::test]
fn new_for_options_respects_preset_composer_focus(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let check = |cx: &mut gpui::TestAppContext, preset: Option<&str>, want_focused: bool| {
        let mut opts = RuntimeOptions::default();
        (opts.fixture_mode, opts.state_preset) = (true, preset.map(str::to_owned));
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|window, cx| WingsWorkspace::new_for_options(opts, window, cx));
        let got = win
            .read_with(cx, |ws, _| ws.workspace.composer.focused)
            .unwrap();
        assert_eq!(got, want_focused, "{preset:?}");
    };
    check(cx, Some("sidebar-default-dark"), false);
    check(cx, Some("shell-idle-dark-1440"), true);
    check(cx, None, true);
}
#[test]
fn startup_prefs_resolution_respects_cli_overrides_and_presets() {
    install_test_guards();
    let mut saved = UiPrefs::default();
    (saved.skin, saved.theme_dark, saved.rail_collapsed) = ("noir".into(), Some(false), Some(true));
    let res = |p| resolve_startup_prefs(p, &saved);
    let defaults = parse_args(&[]);
    assert!(!defaults.skin_explicit && !defaults.theme_explicit);
    assert!(res(&defaults) == ("noir".into(), ThemeMode::Light, Some(true)));
    let cli = parse_args(&sv(&["--skin", "mono", "--theme", "dark"]));
    assert!(cli.skin_explicit && cli.theme_explicit);
    assert_eq!(res(&cli), ("mono".into(), ThemeMode::Dark, Some(true)));
    let preset = parse_args(&sv(&["--state", "shell-idle-dark-1440"]));
    assert_eq!(res(&preset), ("portal".into(), ThemeMode::Dark, None));
}
#[gpui::test]
fn desktop_shortcuts_switch_tabs_search_skin_settings_and_close(cx: &mut gpui::TestAppContext) {
    let mut base = LoadedWorkspace::empty(Some("fixture".to_owned()));
    let ids: Vec<_> = (0..3).map(|_| base.create_new_chat(None)).collect();
    let (window, mut vcx) = open_fixture(base, cx);
    let cmd = vcx.update(|_, cx| Modifiers::secondary_key(cx));
    let cmd_shift = Modifiers { shift: true, ..cmd };
    window
        .update(&mut vcx, |ws, window, cx| {
            let go = |ws: &mut Ws, k: &str, m, w: &mut _, cx: &mut _| {
                ws.handle_key_down(&key_event(k, None, m), w, cx);
            };
            let cmds = ws.workspace.default_commands();
            let skin_cmd = cmds.iter().find(|c| c.id == "switch-skin").unwrap();
            let set_cmd = cmds.iter().find(|c| c.id == "open-settings").unwrap();
            let m = if cfg!(target_os = "macos") {
                "Cmd"
            } else {
                "Ctrl"
            };
            assert!(skin_cmd.shortcut.is_empty() && set_cmd.shortcut == sv(&[m, ","]));
            for id in &ids {
                ws.workspace.select_session(Some(id), Some(&mut ws.shell));
            }
            assert_eq!(ws.shell.tabs.len(), 3);
            let act = |ws: &Ws| ws.shell.active_tab().unwrap().id.clone();
            go(ws, "2", cmd, window, cx);
            assert_eq!(act(ws), ids[1]);
            // mod+shift+] switches agents, not tabs, as on Desktop.
            go(ws, "]", cmd_shift, window, cx);
            assert_eq!(act(ws), ids[1]);
            ws.shell.sidebar_open = false;
            go(ws, "f", cmd_shift, window, cx);
            let sb = &ws.workspace.sidebar;
            assert!(ws.shell.sidebar_open && sb.search_open && sb.search_focused);
            go(ws, "f", cmd, window, cx);
            assert!(ws.workspace.transcript.find.open && !ws.workspace.sidebar.search_focused);
            go(ws, "escape", Modifiers::default(), window, cx);
            assert!(!ws.workspace.transcript.find.open);
            assert_eq!(ws.skin, "portal");
            go(ws, "s", cmd_shift, window, cx);
            assert_eq!(ws.skin, "portal");
            for want in ["noir", "mono", "portal"] {
                ws.handle_shell_action(ShellAction::RunCommand("switch-skin".into()), window, cx);
                assert_eq!(ws.skin, want);
            }
            go(ws, ",", cmd, window, cx);
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
            go(ws, ",", cmd, window, cx);
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            for _ in 0..7 {
                ws.workspace.create_new_chat(Some(&mut ws.shell));
            }
            assert_eq!(ws.shell.tabs.len(), 10);
            let ninth = ws.shell.visual_tabs()[8].id.clone();
            go(ws, "1", cmd, window, cx);
            assert_eq!(act(ws), ids[0]);
            go(ws, "9", cmd, window, cx);
            assert_eq!(act(ws), ninth);
            while ws.shell.tabs.len() > 1 {
                let before = ws.shell.tabs.len();
                go(ws, "w", cmd, window, cx);
                assert_eq!(ws.shell.tabs.len(), before - 1);
            }
            go(ws, "w", cmd, window, cx);
            assert_eq!(ws.shell.tabs.len(), 1);
        })
        .expect("verify desktop shortcuts");
}
#[gpui::test]
fn rename_session_modal_opens_confirms_rejects_blank_and_cancels(cx: &mut gpui::TestAppContext) {
    let mut base = LoadedWorkspace::empty(Some("fixture".to_owned()));
    let id = base.create_new_chat(None);
    let (window, mut vcx) = open_fixture(base, cx);
    let id_open = id.clone();
    window
        .update(&mut vcx, |ws, window, cx| {
            ws.workspace
                .select_session(Some(&id_open), Some(&mut ws.shell));
            ws.handle_sidebar_action(SidebarAction::RenameSession(id_open.clone()), window, cx);
            assert!(ws.rename.as_ref().map(|r| r.session_id.as_str()) == Some(id_open.as_str()));
            assert_eq!(ws.rename_input.read(cx).text(), "New chat");
        })
        .expect("open rename modal");
    vcx.run_until_parked();
    window
        .update(&mut vcx, |ws, window, cx| {
            let set = |ws: &mut Ws, t: String, cx: &mut gpui::Context<Ws>| {
                ws.rename_input.update(cx, |i, cx| i.set_text(t, cx));
            };
            set(ws, "   ".into(), cx);
            ws.handle_key_down(&key_event("enter", None, Modifiers::none()), window, cx);
            assert!(ws.rename.as_ref().is_some_and(|r| r.error.is_some()));
            assert_eq!(ws.workspace.sessions[&id].title, "New chat");
            set(ws, "x".repeat(201), cx);
            ws.confirm_rename_session(cx);
            assert!(ws.rename.as_ref().is_some_and(|r| r.error.is_some()));
            assert_eq!(ws.workspace.sessions[&id].title, "New chat");
            set(ws, "  Release Plan  ".into(), cx);
            ws.handle_key_down(&key_event("enter", None, Modifiers::none()), window, cx);
            assert!(ws.rename.is_none() && ws.workspace.sessions[&id].title == "Release Plan");
            assert!(ws.workspace.sidebar.clusters[0].parent.title == "Release Plan");
            assert!(ws.shell.tabs[0].title == "Release Plan");
            assert!(ws.workspace.transcript.session_title == "Release Plan");
            assert!(ws.shell.toasts.iter().any(|t| t.title == "Renamed chat"));
            ws.handle_sidebar_action(SidebarAction::RenameSession(id.clone()), window, cx);
            assert_eq!(ws.rename_input.read(cx).text(), "Release Plan");
            set(ws, "Discarded".into(), cx);
            ws.handle_key_down(&key_event("escape", None, Modifiers::none()), window, cx);
            assert!(ws.rename.is_none() && ws.workspace.sessions[&id].title == "Release Plan");
            assert_eq!(webview_count(cx), 0);
        })
        .expect("verify rename modal lifecycle");
}
#[gpui::test]
fn delete_modal_focus_scroll_routine_and_offline_rename_guard(cx: &mut gpui::TestAppContext) {
    let mut base = LoadedWorkspace::empty(Some("fixture".to_owned()));
    let (a, b) = (base.create_new_chat(None), base.create_new_chat(None));
    let (win, mut vcx) = open_fixture(base, cx);
    let (a1, b1) = (a.clone(), b.clone());
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.select_session(Some(&a1), Some(&mut ws.shell));
        ws.workspace.select_session(Some(&b1), Some(&mut ws.shell));
        ws.handle_sidebar_action(SidebarAction::DeleteSession(b1.clone()), w, cx);
        assert!(ws.delete.as_ref().map(|d| d.session_id.as_str()) == Some(b1.as_str()));
        assert!(ws.workspace.sessions.contains_key(&b1));
        ws.handle_key_down(&key_event("escape", None, Modifiers::none()), w, cx);
        assert!(ws.delete.is_none() && ws.workspace.sessions.contains_key(&b1));
        ws.handle_sidebar_action(SidebarAction::DeleteSession(b1.clone()), w, cx);
        ws.handle_key_down(&key_event("enter", None, Modifiers::none()), w, cx);
        assert!(ws.delete.is_none() && !ws.workspace.sessions.contains_key(&b1));
        assert!(!ws.shell.tabs.iter().any(|t| t.id == b1));
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some(a1.as_str()));
        assert!(ws.shell.toasts.iter().any(|t| t.title == "Deleted chat"));
        ws.workspace.sidebar.search_focused = true;
        ws.handle_composer_action_in(ComposerAction::Focus, w, cx);
        assert!(!ws.workspace.sidebar.search_focused && ws.workspace.composer.focused);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, cx);
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.handle_sidebar_action(SidebarAction::RenameSession(a1.clone()), w, cx);
        ws.rename_input
            .update(cx, |i, cx| i.set_text("Keep Draft", cx));
        ws.confirm_rename_session(cx);
        assert!(ws.rename.as_ref().is_some_and(|r| r.error.is_some()));
        assert_eq!(ws.rename_input.read(cx).text(), "Keep Draft");
        ws.cancel_rename_session(None, cx);
        assert!(ws.rename.is_none() && ws.pending_focus_root);
        ws.handle_overview_action(OverviewAction::SelectRoutine("job-1".into()), w, cx);
        assert!(ws.shell.active_nav == NavDestination::Routines);
        assert!(!ws.shell.toasts.iter().any(|t| t.title == "Routine"));
    })
    .expect("verify actions");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.pending_focus_root && ws.focus.is_focused(w));
        let _ = cx;
    })
    .expect("verify root focus restored");
}
#[gpui::test]
fn overview_needs_you_review_click_selects_session(cx: &mut gpui::TestAppContext) {
    let mut base = LoadedWorkspace::empty(None);
    let (a, b) = (base.create_new_chat(None), base.create_new_chat(None));
    let (win, mut vcx) = open_fixture(base, cx);
    let mut click = |item: NeedsYouItem, want: &str| {
        win.update(&mut vcx, |ws, w, cx| {
            let prev = ws.workspace.active_session_id.clone();
            for blank in ["", "   "] {
                ws.handle_overview_action(OverviewAction::OpenNeedsYou(blank.into()), w, cx);
                assert_eq!(ws.workspace.active_session_id, prev);
            }
            ws.shell.overview_open = true;
            ws.workspace.overview.needs_you = vec![item];
            cx.notify();
        })
        .expect("set needs_you");
        vcx.run_until_parked();
        let rect = vcx.debug_bounds("overview-need-review").expect("review");
        vcx.simulate_click(rect.center(), Modifiers::none());
        let got = win.read_with(&vcx, |ws, _| ws.workspace.active_session_id.clone());
        assert_eq!(got.expect("read active").as_deref(), Some(want));
    };
    let (mut first, mut second) = (NeedsYouItem::default(), NeedsYouItem::default());
    (first.id, first.title, first.session_id) = ("apr-1".into(), "Run".into(), a.clone());
    (second.id, second.title, second.session_id) = (b.clone(), "Unscoped".into(), "  ".into());
    click(first, &a);
    click(second, &a);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenNeedsYou(format!(" {b} ")), w, cx);
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some(b.as_str()));
    })
    .expect("trimmed action");
}
#[gpui::test]
fn new_chat_for_agent_creates_blank_chat_and_focuses_composer(cx: &mut gpui::TestAppContext) {
    let loaded = load_golden_workspace();
    let atlas = loaded.agent("bot-agent").expect("Atlas");
    let existing: Vec<String> = atlas.pinned.iter().map(|r| r.id.clone()).collect();
    let existing_c: Vec<String> = atlas.clusters.iter().map(|c| c.parent.id.clone()).collect();
    assert!(!existing.is_empty() || !existing_c.is_empty());
    let (win, mut vcx) = open_fixture(loaded, cx);
    let act = |s: &str| SidebarAction::NewChatForAgent(s.into());
    let prime = |ws: &mut WingsWorkspace,
                 txt: &str,
                 w: &mut gpui::Window,
                 cx: &mut gpui::Context<WingsWorkspace>| {
        ws.workspace.composer.text = txt.into();
        ws.sync_composer_input(cx);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
    };
    win.update(&mut vcx, |ws, w, cx| {
        let count = ws.workspace.sessions.len();
        prime(ws, "keep-old", w, cx);
        ws.handle_sidebar_action(act("missing"), w, cx);
        assert!(ws.workspace.active_profile == "primary-agent");
        assert!(ws.workspace.sessions.len() == count && ws.workspace.composer.text == "keep-old");
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        ws.handle_sidebar_action(act("bot-agent"), w, cx);
        let sid = ws.workspace.active_session_id.as_deref().expect("new id");
        assert!(ws.workspace.active_profile == "bot-agent");
        assert!(!existing.iter().chain(&existing_c).any(|id| id == sid));
        let empty =
            ws.workspace.transcript.messages.is_empty() && ws.workspace.composer.text.is_empty();
        assert!(empty && ws.composer_input.read(cx).text() == "");
        let focused = ws.composer_input.read(cx).focus_handle(cx).is_focused(w);
        assert!(
            ws.workspace.composer.focused
                && focused
                && ws.shell.active_nav == NavDestination::Chats
        );
        prime(ws, "fleet-draft", w, cx);
        let toasts = ws.shell.toasts.len();
        ws.handle_sidebar_action(act(&encode_fleet_agent_target("studio", "alpha")), w, cx);
        assert!(ws.shell.toasts.len() == toasts + 1 && ws.workspace.composer.text == "fleet-draft");
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
    })
    .expect("fixture new chat for agent");
    let (live_win, _lvcx, _lrx) = open_live_pair(cx);
    live_win
        .update(cx, |ws, w, cx| {
            ws.sync_from_client(w, cx);
            let tabs = cx.global::<Pcg>().0.tabs.len();
            prime(ws, "stale-live", w, cx);
            ws.handle_sidebar_action(act("nope"), w, cx);
            let c0 = &cx.global::<Pcg>().0;
            assert!(c0.profile() == "default" && c0.tabs.len() == tabs);
            assert!(
                ws.workspace.composer.text == "stale-live"
                    && ws.shell.active_nav == NavDestination::Settings
            );
            ws.handle_sidebar_action(act("alpha"), w, cx);
            let c = &cx.global::<Pcg>().0;
            assert!(c.profile() == "alpha" && c.tabs.len() == tabs + 1);
            assert!(c.tabs[0].draft == "stale-live" && ws.workspace.composer.text.is_empty());
            assert_eq!(ws.composer_input.read(cx).text(), "");
            let focused = ws.composer_input.read(cx).focus_handle(cx).is_focused(w);
            assert!(ws.workspace.composer.focused && focused);
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .expect("live new chat for agent");
}
