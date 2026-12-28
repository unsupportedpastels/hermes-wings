use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use gpui::{Keystroke, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::url_embeds::{EmbedProvider, detect_embed};
use wings_shell::model::NavDestination;
use wings_transcript::embed_state::{
    self, EmbedAction, EmbedMode, EmbedTranscriptState, dispatch_embed_action,
    live_frames_available, update_embed_state, with_embed_state,
};
use wings_transcript::model::{MessageRole, TranscriptMessage, TranscriptState};
use wings_ui::Theme;
use wings_webview::guards::{backend_available, opt_in_recording_backend, real_web_view_denied};
use wings_webview::{EmbedResizeOrigin, RecordingWebView};

use super::mount::{
    finish_preview_fetch, load_embed_with, mount_widget_with, spawn_preview_fetch_with,
};
use super::spec::{
    EMBED_ALLOWED_STORAGE_KEY, EMBED_MODE_STORAGE_KEY, build_embed_frame_spec, embed_initial_size,
    is_preview_streaming, resolve_inline_theme, seed_embed_snapshot_from, youtube_loopback_url,
};
use super::{
    InlinePreviewState, PendingPhase, activate_preview, allow_provider_with,
    drain_inline_preview_events, handle_embed_action, load_embed, sync_embed_handler_with,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::inline_preview_fetch::PreviewDocKey;
use crate::prefs_embeds::EmbedPrefs;
use crate::secondary::SecondaryRouteRequest;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::browser_pane::{
    BrowserPaneError, RightPaneMode, view::fallback_copy,
};
use crate::{RuntimeOptions, install_test_guards};

fn reset_embed_globals() {
    embed_state::set_embed_action_handler(None);
    update_embed_state(|s| *s = EmbedTranscriptState::default());
}

fn open_workspace(
    cx: &mut TestAppContext,
    mode: ConnectionMode,
    options: RuntimeOptions,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    reset_embed_globals();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(LoadedWorkspace::empty(None), mode, options, cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (win, vcx)
}

fn open_two_tab_live(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
    u64,
    u64,
) {
    install_test_guards();
    reset_embed_globals();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    let conn = Connection {
        url: "http://127.0.0.1:19099".into(),
        token: "tok".into(),
        ..Connection::default()
    };
    client.connect(conn);
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    client.phase = Phase::Online;
    client.tabs[0].profile = "alpha".into();
    client.tabs[0].chat.id = "sess-a".into();
    client.tabs[0].chat.stored = "sess-a".into();
    client.tabs[0].chat.cwd = Some("/work/alpha".into());
    let view_a = client.tabs[0].view_id;

    client.new_tab();
    let idx_b = client.selected;
    client.tabs[idx_b].profile = "beta".into();
    client.tabs[idx_b].chat.id = "sess-b".into();
    client.tabs[idx_b].chat.stored = "sess-b".into();
    client.tabs[idx_b].chat.cwd = Some("/work/beta".into());
    let view_b = client.tabs[idx_b].view_id;
    client.select(0);
    while rx.try_recv().is_ok() {}

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        );
        ws.live.connection_generation = 7;
        ws.project_client_now(cx);
        ws.live_draft = Some((7, view_a, String::new()));
        ws.live.last_timeline_rev = Some((view_a, 1, 1));
        ws
    });
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.select(idx_b);
        assert_eq!(c.tabs[c.selected].view_id, view_b);
    });
    while rx.try_recv().is_ok() {}
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (win, vcx, rx, view_a, view_b)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, params, .. } => Some((method, params)),
            _ => None,
        })
        .collect()
}

fn extract_shell_token(html: &str) -> String {
    let (_, tail) = html.split_once("var T=\"").expect("token declaration");
    let (tok, _) = tail.split_once('"').expect("token end quote");
    tok.to_owned()
}

fn sample_msg(id: &str, streaming: bool) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: "body".into(),
        streaming,
        ..TranscriptMessage::default()
    }
}

#[test]
fn idle_state_has_zero_webviews_and_spec_helpers_match_contract() {
    install_test_guards();
    let st = InlinePreviewState::new();
    assert!(!st.is_open());
    assert_eq!(st.host.view_count(), 0);

    let yt = detect_embed("https://youtu.be/dQw4w9WgXcQ?t=42").expect("yt");
    let direct = build_embed_frame_spec(&yt, true, None);
    assert_eq!(
        direct.embed_url,
        "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?modestbranding=1&rel=0&start=42"
    );
    assert_eq!(direct.sandbox, None);
    assert!(direct.scrolling_no && direct.allow_fullscreen);
    let wrapped = build_embed_frame_spec(&yt, true, Some("http://127.0.0.1:41937"));
    assert_eq!(
        wrapped.embed_url,
        "http://127.0.0.1:41937/__wings/youtube/dQw4w9WgXcQ?modestbranding=1&rel=0&start=42"
    );
    assert_eq!(
        youtube_loopback_url("http://127.0.0.1:0", &direct.embed_url),
        None
    );
    assert_eq!(
        youtube_loopback_url("https://example.com", &direct.embed_url),
        None
    );
    assert_eq!(
        youtube_loopback_url(
            "http://127.0.0.1:41937",
            "https://example.com/embed/dQw4w9WgXcQ"
        ),
        None
    );

    let tw = detect_embed("https://x.com/user/status/12345").expect("tw");
    let tw_dark = build_embed_frame_spec(&tw, true, None);
    assert!(tw_dark.embed_url.contains("theme=dark"));
    assert_eq!(tw_dark.color_scheme, "light");
    assert_eq!(
        tw_dark.sandbox.as_deref(),
        Some("allow-scripts allow-same-origin")
    );
    assert_eq!(tw_dark.resize_origin, Some(EmbedResizeOrigin::Twitter));
    let tw_light = build_embed_frame_spec(&tw, false, None);
    assert!(tw_light.embed_url.contains("theme=light"));

    let sp = detect_embed("https://open.spotify.com/track/abc123").expect("sp");
    let sp_dark = build_embed_frame_spec(&sp, true, None);
    assert!(sp_dark.embed_url.contains("theme=0"));
    assert_eq!(sp_dark.color_scheme, "light");
    assert!(!sp_dark.scrolling_no);
    assert_eq!(embed_initial_size(&sp), (480.0, 152));

    let map = detect_embed("https://www.google.com/maps/@37.77,-122.41,12z").expect("map");
    let map_spec = build_embed_frame_spec(&map, true, None);
    assert!(!map_spec.scrolling_no && !map_spec.allow_fullscreen);

    let dark_theme = resolve_inline_theme(Theme::dark());
    let light_theme = resolve_inline_theme(Theme::light());
    assert_eq!(dark_theme.color_scheme, "dark");
    assert_eq!(light_theme.color_scheme, "light");
    assert_ne!(dark_theme.foreground, light_theme.foreground);
}

#[test]
fn streaming_check_scopes_to_owning_message() {
    let mut tr = TranscriptState::default();
    tr.messages.push(sample_msg("m1", false));
    tr.messages.push(sample_msg("m2", true));
    assert!(!is_preview_streaming(&tr, "m1:preview:p0"));
    assert!(is_preview_streaming(&tr, "m2:preview:p0"));
    assert!(is_preview_streaming(&tr, "unknown"));
    tr.messages[1].streaming = false;
    assert!(!is_preview_streaming(&tr, "m2:preview:p0"));
    assert!(!is_preview_streaming(&tr, "unknown"));
}

#[test]
fn blank_browser_pane_copy_omits_failed_to_load() {
    let (icon, title, body) = fallback_copy(BrowserPaneError::Blank);
    assert_eq!(icon, Icon::Globe);
    assert_eq!(title, strings::PREVIEW_WEB_FALLBACK_TITLE);
    assert_eq!(body, strings::PREVIEW_WEB_BLANK_PAGE_BODY);
    assert!(!title.to_ascii_lowercase().contains("failed"));
    assert!(!body.to_ascii_lowercase().contains("failed"));
    assert_eq!(fallback_copy(BrowserPaneError::Blocked).0, Icon::Error);
}

#[test]
fn snapshot_seed_writes_exact_embed_keys_as_strings() {
    let mut snap = json!({ "exists": true, "values": {} });
    seed_embed_snapshot_from(&mut snap, &EmbedPrefs::default());
    assert!(snap["values"].get(EMBED_MODE_STORAGE_KEY).is_none());
    assert!(snap["values"].get(EMBED_ALLOWED_STORAGE_KEY).is_none());

    let prefs = EmbedPrefs {
        mode: EmbedMode::Always,
        allowed: BTreeSet::from([EmbedProvider::YouTube, EmbedProvider::Vimeo]),
    };
    seed_embed_snapshot_from(&mut snap, &prefs);
    assert_eq!(snap["values"][EMBED_MODE_STORAGE_KEY], "always");
    assert_eq!(
        snap["values"][EMBED_ALLOWED_STORAGE_KEY],
        "[\"vimeo\",\"youtube\"]"
    );

    // Resetting back to defaults removes both keys so authoritative guest resets clear them.
    seed_embed_snapshot_from(&mut snap, &EmbedPrefs::default());
    assert!(snap["values"].get(EMBED_MODE_STORAGE_KEY).is_none());
    assert!(snap["values"].get(EMBED_ALLOWED_STORAGE_KEY).is_none());
}

#[test]
fn backend_available_respects_real_web_view_denied_until_opt_in() {
    install_test_guards();
    let (before, after, denied) = std::thread::spawn(|| {
        let before = backend_available();
        opt_in_recording_backend();
        (before, backend_available(), real_web_view_denied())
    })
    .join()
    .expect("probe thread");
    assert!(!before && after && denied);
}

#[gpui::test]
fn handler_only_installs_when_live_frames_can_mount_and_clears_on_drop(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(!live_frames_available());
    })
    .unwrap();

    // Load is a no-op when live frames cannot mount (0 webviews).
    let yt = detect_embed("https://youtu.be/dQw4w9WgXcQ").expect("yt");
    win.update(&mut vcx, |ws, w, cx| {
        load_embed(ws, yt.clone(), false, w, cx);
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        sync_embed_handler_with(ws, true, w, cx);
        assert!(live_frames_available());
    })
    .unwrap();
    // Dispatched outside `win.update` (matching real `on_click`), routes to this window.
    vcx.update(|w, cx| {
        dispatch_embed_action(EmbedAction::AllowProvider(EmbedProvider::Spotify), w, cx);
    });
    vcx.run_until_parked();
    assert!(with_embed_state(|s| s
        .allowed
        .contains(&EmbedProvider::Spotify)));

    // Dropping the window unregisters the handler.
    win.update(&mut vcx, |ws, w, cx| {
        sync_embed_handler_with(ws, false, w, cx);
        assert!(!live_frames_available());
        sync_embed_handler_with(ws, true, w, cx);
        w.remove_window();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(!live_frames_available());
    reset_embed_globals();
}

#[gpui::test]
fn allow_provider_skips_disk_save_when_state_preset_is_set(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    let saves = Rc::new(RefCell::new(Vec::<EmbedPrefs>::new()));
    let saves_a = Rc::clone(&saves);
    win.update(&mut vcx, |ws, _, cx| {
        allow_provider_with(
            ws,
            EmbedProvider::Vimeo,
            |p| saves_a.borrow_mut().push(p.clone()),
            cx,
        );
    })
    .unwrap();
    assert_eq!(saves.borrow().len(), 1);
    assert!(saves.borrow()[0].allowed.contains(&EmbedProvider::Vimeo));

    let saves_b = Rc::clone(&saves);
    win.update(&mut vcx, |ws, _, cx| {
        ws.options.state_preset = Some("idle".into());
        allow_provider_with(
            ws,
            EmbedProvider::YouTube,
            |p| saves_b.borrow_mut().push(p.clone()),
            cx,
        );
    })
    .unwrap();
    assert_eq!(saves.borrow().len(), 1);
    assert!(with_embed_state(|s| s
        .allowed
        .contains(&EmbedProvider::YouTube)));
    reset_embed_globals();
}

#[gpui::test]
fn secondary_route_seeds_embed_keys_into_init_script(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    update_embed_state(|s| {
        s.mode = EmbedMode::Off;
        s.allowed.insert(EmbedProvider::YouTube);
    });
    win.update(&mut vcx, |ws, w, cx| {
        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme: Theme::dark(),
            profile: "default",
            session_id: None,
            webapp_dir: None,
            gateway_display_url: None,
        };
        let _ = ws.secondary.open_route_with_now(req, Instant::now(), w, cx);
        let opts = ws.secondary.last_init_options().expect("init options");
        let joined = opts.user_scripts.join("\n");
        assert!(joined.contains(EMBED_MODE_STORAGE_KEY));
        assert!(joined.contains(EMBED_ALLOWED_STORAGE_KEY));
        assert!(joined.contains("\"off\""));
        assert!(joined.contains("[\\\"youtube\\\"]"));
    })
    .unwrap();
    reset_embed_globals();
}

#[gpui::test]
fn load_embed_mounts_ephemeral_frame_url_and_evicts_on_scope_change(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    let recorded: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&recorded);
    let tw = detect_embed("https://x.com/user/status/99").expect("tw");
    win.update(&mut vcx, |ws, _, cx| {
        ws.theme = Theme::dark();
        ws.workspace.active_profile = "default".into();
        ws.workspace.active_session_id = Some("s1".into());
        ws.inline_preview.cache.insert(
            PreviewDocKey {
                generation: 0,
                profile: "default".into(),
                session_id: "s1".into(),
                path: "/work/a.html".into(),
            },
            Arc::from("<p>cached</p>"),
        );
        load_embed_with(
            ws,
            tw.clone(),
            None,
            move |cfg, opts, host| {
                let rec = RecordingWebView::with_options(cfg, opts, host);
                *slot.borrow_mut() = Some(rec.clone());
                Ok((Box::new(rec), None))
            },
            cx,
        )
        .expect("mount");
        assert_eq!(ws.inline_preview.host.view_count(), 1);
    })
    .unwrap();

    let rec = recorded.borrow().clone().expect("recording");
    assert!(rec.is_ephemeral());
    assert!(!rec.allow_local_file_scheme());
    let html = rec.last_html().expect("html");
    assert!(html.contains("https://platform.twitter.com/embed/Tweet.html?id=99&amp;theme=dark"));

    // Session, profile, and connection changes evict and clear PreviewDocCache.
    let key_for = |gen_id: u64, prof: &str, sid: &str| PreviewDocKey {
        generation: gen_id,
        profile: prof.into(),
        session_id: sid.into(),
        path: "/work/a.html".into(),
    };
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.active_session_id = Some("s2".into());
        ws.sync_inline_preview_scope(cx);
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(
            ws.inline_preview
                .cache
                .get(&key_for(0, "default", "s1"))
                .is_none()
        );

        ws.inline_preview
            .cache
            .insert(key_for(0, "default", "s2"), Arc::from("<p>2</p>"));
        ws.workspace.active_profile = "other".into();
        ws.sync_inline_preview_scope(cx);
        assert!(
            ws.inline_preview
                .cache
                .get(&key_for(0, "default", "s2"))
                .is_none()
        );

        ws.inline_preview
            .cache
            .insert(key_for(0, "other", "s2"), Arc::from("<p>3</p>"));
        ws.live.connection_generation = 2;
        ws.sync_inline_preview_scope(cx);
        assert!(
            ws.inline_preview
                .cache
                .get(&key_for(0, "other", "s2"))
                .is_none()
        );
    })
    .unwrap();
    reset_embed_globals();
}

#[gpui::test]
fn activate_preview_waits_for_stream_fetches_off_thread_and_drops_stale(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx, _view_a, _view_b) = open_two_tab_live(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .messages
            .push(sample_msg("m1", true));
        activate_preview(
            ws,
            "m1:preview:p0".into(),
            "chart.html".into(),
            Some(320),
            true,
            w,
            cx,
        );
        let pending = ws.inline_preview.pending.as_ref().expect("waiting");
        assert!(matches!(pending.phase, PendingPhase::WaitingForStream));
        assert_eq!(pending.cwd.as_deref(), Some("/work/alpha"));
        assert_eq!(ws.inline_preview.host.view_count(), 0);

        // Once streaming ends, start gated background fetch (must not block UI thread).
        ws.workspace.transcript.messages[0].streaming = false;
        let cache_key = PreviewDocKey {
            generation: 7,
            profile: "alpha".into(),
            session_id: "sess-a".into(),
            path: "/work/alpha/chart.html".into(),
        };
        let ui_thread = std::thread::current().id();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        spawn_preview_fetch_with(
            ws,
            cache_key.clone(),
            Box::new(move |cwd, file, profile, sid| {
                let worker_thread = std::thread::current().id();
                let _ = started_tx.send((
                    worker_thread != ui_thread,
                    cwd.map(str::to_owned),
                    file.to_owned(),
                    profile.map(str::to_owned),
                    sid.map(str::to_owned),
                ));
                let _ = release_rx.recv();
                Ok(Arc::from("<p>widget</p>"))
            }),
            None,
            cx,
        );
        let (off_thread, cwd, file, profile, sid) = started_rx.recv().expect("worker started");
        assert!(off_thread);
        assert_eq!(cwd.as_deref(), Some("/work/alpha"));
        assert_eq!(file, "chart.html");
        assert_eq!(profile.as_deref(), Some("alpha"));
        assert_eq!(sid.as_deref(), Some("sess-a"));

        // Switching scope before completion drops the stale fetch without caching or mounting.
        ws.workspace.active_session_id = Some("sess-other".into());
        ws.live.connection_generation = 8;
        ws.sync_inline_preview_scope(cx);
        let _ = release_tx.send(());
        finish_preview_fetch(
            ws,
            1,
            cache_key.clone(),
            Ok(Arc::from("<p>stale</p>")),
            None,
            cx,
        );
        assert!(ws.inline_preview.cache.get(&cache_key).is_none());
        assert_eq!(ws.inline_preview.host.view_count(), 0);
    })
    .unwrap();
    vcx.run_until_parked();
    reset_embed_globals();
}

#[gpui::test]
fn activate_preview_respects_denied_guard_and_containment(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx, _view_a, _view_b) = open_two_tab_live(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .messages
            .push(sample_msg("m1", false));
        let act = EmbedAction::ActivatePreview {
            key: "m1:preview:p0".into(),
            file: "../secret.html".into(),
            initial_height: None,
        };
        // No handler / !backend_available: complete no-op.
        handle_embed_action(ws, act, w, cx);
        assert!(!ws.inline_preview.is_open());
        assert!(ws.shell.toasts.is_empty());

        // Traversal rejected with zero webviews.
        activate_preview(
            ws,
            "m1:preview:p0".into(),
            "../secret.html".into(),
            None,
            true,
            w,
            cx,
        );
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(!ws.inline_preview.is_open());
        assert_eq!(ws.shell.toasts.len(), 1);

        // Valid path under real_web_view_denied fails closed without spawning a fetch.
        ws.shell.toasts.clear();
        activate_preview(
            ws,
            "m1:preview:p1".into(),
            "ok.html".into(),
            None,
            true,
            w,
            cx,
        );
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(!ws.inline_preview.is_open());
        assert_eq!(ws.shell.toasts.len(), 1);
    })
    .unwrap();
    reset_embed_globals();
}

#[gpui::test]
fn widget_intent_submits_hidden_to_owning_displayed_view_not_selected(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, view_a, view_b) = open_two_tab_live(cx);
    let recorded: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&recorded);
    win.update(&mut vcx, |ws, _, cx| {
        mount_widget_with(
            ws,
            "m1:preview:p0",
            "panel.html",
            "<button data-hermes-send=\"run check\">Go</button>",
            Some(280),
            move |cfg, opts, host| {
                let rec = RecordingWebView::with_options(cfg, opts, host);
                *slot.borrow_mut() = Some(rec.clone());
                Ok((Box::new(rec), None))
            },
            cx,
        )
        .expect("mount widget");
    })
    .unwrap();

    let rec = recorded.borrow().clone().expect("recording");
    let token = extract_shell_token(&rec.last_html().expect("html"));
    let payload = json!({
        "type": "intent",
        "token": token,
        "id": 1,
        "prompt": "run check",
    })
    .to_string();
    assert!(rec.simulate_inline_preview_message("about:blank", true, &payload));
    assert!(!rec.simulate_inline_preview_message("https://evil.example", true, &payload));

    // Also verify resize updates tracked card height.
    let size_payload = json!({
        "type": "size",
        "token": token,
        "height": 420.0,
    })
    .to_string();
    assert!(rec.simulate_inline_preview_message("about:blank", true, &size_payload));

    win.update(&mut vcx, |ws, _, cx| {
        drain_inline_preview_events(ws, cx);
        let active = ws.inline_preview.active.as_ref().expect("active");
        assert_eq!(active.height_px, 420.0);
        // `client.selected` MUST remain `view_b`, untouched by `view_a`'s submission!
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[c.selected].view_id, view_b);
        assert_ne!(view_a, view_b);
    })
    .unwrap();

    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].0, "prompt.submit");
    assert_eq!(rpcs[0].1["session_id"], "sess-a");
    assert_eq!(rpcs[0].1["display_kind"], "hidden");
    assert!(
        rec.calls()
            .iter()
            .any(|c| c.contains("__wingsInlinePreviewAck") && c.contains("\"ok\":true"))
    );

    // Unbound view never falls back to `client.selected`, and wrong profile rejects cleanly.
    let called = Cell::new(false);
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-a"));
        let active = ws
            .inline_preview
            .active
            .as_ref()
            .expect("active after submit");
        assert_eq!(active.view_id, Some(view_a));
        assert_eq!(active.scope.profile, "alpha");
        let scope = active.scope.clone();
        let mut wrong_profile = scope.clone();
        wrong_profile.profile = "beta".into();
        assert!(
            super::submit_hidden_for_view(
                true,
                ConnectionMode::Connected,
                Some(view_a),
                &wrong_profile,
                "wrong profile",
                cx,
            )
            .is_none()
        );
        assert_eq!(
            cx.global::<Pcg>().0.tabs[cx.global::<Pcg>().0.selected].view_id,
            view_b
        );
        ws.live.last_timeline_rev = None;
        ws.live_draft = None;
        ws.live.tab_view_ids.clear();
        let ok = super::submit_hidden_for_view(
            true,
            ConnectionMode::Connected,
            None,
            &scope,
            "should not send",
            cx,
        );
        called.set(ok.is_some());
        assert_eq!(
            cx.global::<Pcg>().0.tabs[cx.global::<Pcg>().0.selected].view_id,
            view_b
        );
    })
    .unwrap();
    assert!(!called.get());
    assert!(drain_rpcs(&mut rx).is_empty());
    reset_embed_globals();
}

#[gpui::test]
fn browser_pane_hotkey_opens_blank_variant(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os("secondary-shift-l", os).expect("keystroke");
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.error, Some(BrowserPaneError::Blank));
    })
    .unwrap();
    reset_embed_globals();
}

#[gpui::test]
fn inline_preview_follows_host_zoom_with_clamp_and_dedup(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&rec_slot);
    win.update(&mut vcx, |ws, _, cx| {
        mount_widget_with(
            ws,
            "m1:preview:z0",
            "zoom.html",
            "<p>hi</p>",
            Some(200),
            move |cfg, opts, host| {
                let rec = RecordingWebView::with_options(cfg, opts, host);
                *slot.borrow_mut() = Some(rec.clone());
                Ok((Box::new(rec), None))
            },
            cx,
        )
        .expect("mount widget");
        super::sync_zoom(ws, 100);
    })
    .unwrap();
    let rec = rec_slot.borrow().clone().expect("recording");
    let zooms = || -> Vec<String> {
        rec.calls()
            .into_iter()
            .filter(|c| c.contains("style.zoom="))
            .collect()
    };
    assert!(zooms().is_empty(), "default 100% must emit no zoom script");
    vcx.update(|_, cx| crate::bootstrap::window_zoom::set_percent(125.0, cx));
    vcx.run_until_parked();
    assert_eq!(zooms().len(), 1);
    assert!(zooms()[0].contains("style.zoom='1.25'"));
    win.update(&mut vcx, |ws, _, _| super::sync_zoom(ws, 125))
        .unwrap();
    assert_eq!(zooms().len(), 1, "duplicate zoom must not re-inject");
    vcx.update(|_, cx| crate::bootstrap::window_zoom::set_percent(999.0, cx));
    vcx.run_until_parked();
    assert!(zooms().last().unwrap().contains("style.zoom='5.16'"));
    vcx.update(|_, cx| crate::bootstrap::window_zoom::zoom_reset(cx));
    vcx.run_until_parked();
    assert!(zooms().last().unwrap().contains("style.zoom=''"));
    reset_embed_globals();
}

#[path = "inline_preview_glue_extra_tests.rs"]
mod extra;
