use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use gpui::{App, BorrowAppContext, TestAppContext};
use serde_json::{Value, json};
use wings_composer::attach_menu::ComposerModal;
use wings_protocol::url_embeds::{EmbedProvider, detect_embed};
use wings_shell::model::{NavDestination, ToastTone};
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_transcript::embed_state::{EmbedMode, update_embed_state};
use wings_ui::Theme;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use super::super::mount::{
    begin_live_preview_fetch, finish_preview_fetch, load_embed_with, mount_widget_with,
    spawn_preview_fetch_with,
};
use super::super::spec::{
    EMBED_ALLOWED_STORAGE_KEY, EMBED_MODE_STORAGE_KEY, capture_target, make_cache_key,
};
use super::super::{
    PendingPhase, activate_preview, allow_provider_with, blocks_inline_preview,
    drain_inline_preview_events, sync_mounted_theme,
};
use super::{
    drain_rpcs, extract_shell_token, open_two_tab_live, open_workspace, reset_embed_globals,
    sample_msg,
};
use crate::RuntimeOptions;
use crate::globals::{ProtocolClientGlobal as Pcg, WebViewHostGlobal};
use crate::inline_preview_fetch::PreviewDocKey;
use crate::live_bridge::native_notify::{NATIVE_NOTIFY_PREF_KEY, NativeNotifyState};
use crate::secondary::SecondaryRouteRequest;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::browser_pane::view::workspace_blocks_browser_pane;
use crate::workspace_mutations::group_chat_glue::{close_active_room, handle_group_action};

fn group_row(id: &str) -> GroupChatRow {
    GroupChatRow {
        key: format!("canonical:local:default:{id}"),
        room_id: id.into(),
        name: id.into(),
        member_count: 2,
        is_canonical: true,
        ..Default::default()
    }
}

fn mount_rec_secondary(ws: &mut WingsWorkspace, cx: &mut App) -> RecordingWebView {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let cl = rec.clone();
    ws.secondary.slot_handle = Some(
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
        })
        .expect("mount secondary"),
    );
    rec
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    rec.calls()
        .into_iter()
        .filter_map(|c| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok())
        .collect()
}

fn dummy_cache_key(path: &str) -> PreviewDocKey {
    PreviewDocKey {
        generation: 7,
        profile: "alpha".into(),
        session_id: "sess-a".into(),
        path: path.into(),
    }
}

#[gpui::test]
fn group_room_rejects_preview_activation_and_evicts_on_transitions(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, _view_a, view_b) = open_two_tab_live(cx);
    let recorded: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&recorded);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace
            .transcript
            .messages
            .push(sample_msg("m1", false));
        ws.group_chats.sidebar.rooms.push(group_row("r1"));
        ws.group_chats.sidebar.rooms.push(group_row("r2"));
        ws.inline_preview
            .cache
            .insert(dummy_cache_key("/work/alpha/a.html"), Arc::from("<p>a</p>"));
        mount_widget_with(
            ws,
            "m1:preview:p0",
            "a.html",
            "<p>a</p>",
            None,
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

    // Open room r1, then send a stale intent before scope sync: never hits 1-to-1 chat.
    let rec = recorded.borrow().clone().expect("recording");
    let token = extract_shell_token(&rec.last_html().expect("html"));
    let intent = json!({ "type": "intent", "token": token, "id": 1, "prompt": "hi" }).to_string();
    assert!(rec.simulate_inline_preview_message("about:blank", true, &intent));
    win.update(&mut vcx, |ws, w, cx| {
        let open_r1 = GroupChatAction::OpenRoom("canonical:local:default:r1".into());
        handle_group_action(ws, open_r1, w, cx);
        let _ = drain_rpcs(&mut rx);
        drain_inline_preview_events(ws, cx);
        assert!(
            drain_rpcs(&mut rx)
                .iter()
                .all(|(m, _)| m != "prompt.submit")
        );
        let sel = cx.global::<Pcg>().0.selected;
        assert_eq!(cx.global::<Pcg>().0.tabs[sel].view_id, view_b);

        // Entering group room evicts mounted widget and clears cache.
        ws.sync_inline_preview_scope(cx);
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(
            ws.inline_preview
                .cache
                .get(&dummy_cache_key("/work/alpha/a.html"))
                .is_none()
        );

        // Activating a preview while in a group room fails closed without borrowing cwd.
        let before_toasts = ws.shell.toasts.len();
        activate_preview(
            ws,
            "m1:preview:p0".into(),
            "chart.html".into(),
            None,
            true,
            w,
            cx,
        );
        assert!(!ws.is_inline_preview_open());
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert_eq!(ws.shell.toasts.len(), before_toasts);

        // Switching rooms and leaving the room both evict and clear cache.
        let yt = detect_embed("https://vimeo.com/123").expect("vimeo");
        load_embed_with(
            ws,
            yt,
            None,
            |cfg, opts, host| {
                Ok((
                    Box::new(RecordingWebView::with_options(cfg, opts, host)),
                    None,
                ))
            },
            cx,
        )
        .expect("mount embed in room");
        ws.inline_preview
            .cache
            .insert(dummy_cache_key("/work/alpha/b.html"), Arc::from("<p>b</p>"));
        let open_r2 = GroupChatAction::OpenRoom("canonical:local:default:r2".into());
        handle_group_action(ws, open_r2, w, cx);
        ws.sync_inline_preview_scope(cx);
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(
            ws.inline_preview
                .cache
                .get(&dummy_cache_key("/work/alpha/b.html"))
                .is_none()
        );

        let yt2 = detect_embed("https://vimeo.com/456").expect("vimeo");
        load_embed_with(
            ws,
            yt2,
            None,
            |cfg, opts, host| {
                Ok((
                    Box::new(RecordingWebView::with_options(cfg, opts, host)),
                    None,
                ))
            },
            cx,
        )
        .expect("mount embed in r2");
        ws.inline_preview
            .cache
            .insert(dummy_cache_key("/work/alpha/c.html"), Arc::from("<p>c</p>"));
        close_active_room(ws, cx);
        ws.sync_inline_preview_scope(cx);
        assert_eq!(ws.inline_preview.host.view_count(), 0);
        assert!(
            ws.inline_preview
                .cache
                .get(&dummy_cache_key("/work/alpha/c.html"))
                .is_none()
        );

        // Even outside a room, a stale `group-msg-` directive key fails closed.
        let gkey = "group-msg-r1-1:preview:group-msg-r1-1".to_owned();
        activate_preview(ws, gkey, "chart.html".into(), None, true, w, cx);
        assert!(!ws.is_inline_preview_open());
        assert_eq!(ws.inline_preview.host.view_count(), 0);
    })
    .unwrap();
    reset_embed_globals();
}

#[gpui::test]
fn distinct_directive_key_reusing_filename_misses_cache(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx, _view_a, _view_b) = open_two_tab_live(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .messages
            .push(sample_msg("m1", true));
        ws.workspace
            .transcript
            .messages
            .push(sample_msg("m2", true));
        let fence = capture_target(ws, cx).fence;
        let k1 = make_cache_key(&fence, "m1:preview:p0", "/work/alpha/chart.html");
        let k2 = make_cache_key(&fence, "m2:preview:p0", "/work/alpha/chart.html");
        assert_ne!(k1, k2);
        assert_eq!(
            k1,
            make_cache_key(&fence, "m1:preview:p0", "/work/alpha/chart.html")
        );
        assert_ne!(
            make_cache_key(&fence, "a\0b", "c"),
            make_cache_key(&fence, "a", "b\0c")
        );

        // Cache v1 for m1; reopening m1 hits cache (stays waiting when window is None).
        ws.inline_preview
            .cache
            .insert(k1.clone(), Arc::from("<p>v1</p>"));
        activate_preview(
            ws,
            "m1:preview:p0".into(),
            "chart.html".into(),
            None,
            true,
            w,
            cx,
        );
        ws.shell.toasts.clear();
        begin_live_preview_fetch(ws, None, cx);
        assert!(ws.is_inline_preview_open());
        assert!(ws.shell.toasts.is_empty());
        assert!(ws.dismiss_inline_preview(cx));

        // m2 reusing chart.html misses cache and reaches the fetch/denied guard instead of v1.
        ws.workspace.transcript.messages[1].streaming = false;
        ws.shell.toasts.clear();
        activate_preview(
            ws,
            "m2:preview:p0".into(),
            "chart.html".into(),
            None,
            true,
            w,
            cx,
        );
        assert!(!ws.is_inline_preview_open());
        assert_eq!(ws.shell.toasts.len(), 1);

        // Completing a fresh fetch for m2 caches v2 without overwriting m1's entry.
        ws.workspace.transcript.messages[1].streaming = true;
        activate_preview(
            ws,
            "m2:preview:p0".into(),
            "chart.html".into(),
            None,
            true,
            w,
            cx,
        );
        let (done_tx, done_rx) = mpsc::channel();
        spawn_preview_fetch_with(
            ws,
            k2.clone(),
            Box::new(move |_, _, _, _| {
                let _ = done_tx.send(());
                Ok(Arc::from("<p>v2</p>"))
            }),
            None,
            cx,
        );
        done_rx.recv().expect("worker ran");
        let seq = match ws.inline_preview.pending.as_ref().expect("fetching").phase {
            PendingPhase::Fetching { seq, .. } => seq,
            PendingPhase::WaitingForStream => panic!("expected Fetching"),
        };
        finish_preview_fetch(ws, seq, k2.clone(), Ok(Arc::from("<p>v2</p>")), None, cx);
        assert_eq!(
            ws.inline_preview.cache.get(&k1).as_deref(),
            Some("<p>v1</p>")
        );
        assert_eq!(
            ws.inline_preview.cache.get(&k2).as_deref(),
            Some("<p>v2</p>")
        );
    })
    .unwrap();
    vcx.run_until_parked();
    reset_embed_globals();
}

#[gpui::test]
fn open_state_dismiss_reopen_and_overlay_precedence(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx, _view_a, _view_b) = open_two_tab_live(cx);
    let vm = detect_embed("https://vimeo.com/777").expect("vimeo");
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .messages
            .push(sample_msg("m1", true));
        assert!(!ws.is_inline_preview_open());
        assert!(!ws.dismiss_inline_preview(cx));
        assert!(!workspace_blocks_browser_pane(ws));
        assert!(!blocks_inline_preview(ws));

        // Waiting-for-stream: open, blocks browser pane, does NOT block itself, dismisses cleanly.
        activate_preview(
            ws,
            "m1:preview:p0".into(),
            "chart.html".into(),
            None,
            true,
            w,
            cx,
        );
        assert!(ws.is_inline_preview_open());
        assert!(workspace_blocks_browser_pane(ws));
        assert!(!blocks_inline_preview(ws));

        // Composer modal beats preview (even after toast expires) and blocks browser pane.
        ws.push_toast("hi", None, ToastTone::Warning);
        ws.workspace.composer.menu_ui.modal = ComposerModal::Url;
        assert!(blocks_inline_preview(ws));
        assert!(workspace_blocks_browser_pane(ws));
        ws.shell.toasts.clear();
        assert!(blocks_inline_preview(ws));
        assert!(workspace_blocks_browser_pane(ws));
        ws.workspace.composer.menu_ui.modal = ComposerModal::None;
        assert!(!blocks_inline_preview(ws));

        // Dismiss waiting, then verify fetching state and mounted embed state + reopen.
        assert!(ws.dismiss_inline_preview(cx));
        assert!(!ws.is_inline_preview_open());
        assert!(!workspace_blocks_browser_pane(ws));

        // Composer modal alone still blocks browser pane and inline preview.
        ws.workspace.composer.menu_ui.modal = ComposerModal::Url;
        assert!(workspace_blocks_browser_pane(ws));
        assert!(blocks_inline_preview(ws));
        ws.workspace.composer.menu_ui.modal = ComposerModal::None;

        activate_preview(
            ws,
            "m1:preview:p0".into(),
            "chart.html".into(),
            None,
            true,
            w,
            cx,
        );
        let (rel_tx, rel_rx) = mpsc::channel::<()>();
        spawn_preview_fetch_with(
            ws,
            dummy_cache_key("/work/alpha/chart.html"),
            Box::new(move |_, _, _, _| {
                let _ = rel_rx.recv();
                Ok(Arc::from("<p>ok</p>"))
            }),
            None,
            cx,
        );
        assert!(ws.is_inline_preview_open());
        assert!(ws.dismiss_inline_preview(cx));
        assert!(!ws.is_inline_preview_open());
        let _ = rel_tx.send(());

        // Mount, dismiss, and reopen the same embed descriptor (P2-1 retry/reopen).
        for _ in 0..2 {
            load_embed_with(
                ws,
                vm.clone(),
                None,
                |cfg, opts, host| {
                    Ok((
                        Box::new(RecordingWebView::with_options(cfg, opts, host)),
                        None,
                    ))
                },
                cx,
            )
            .expect("mount");
            assert!(ws.is_inline_preview_open());
            assert!(workspace_blocks_browser_pane(ws));
            assert!(!blocks_inline_preview(ws));
            assert!(ws.dismiss_inline_preview(cx));
            assert_eq!(ws.inline_preview.host.view_count(), 0);
        }
    })
    .unwrap();
    vcx.run_until_parked();
    reset_embed_globals();
}

#[gpui::test]
fn warm_secondary_view_syncs_embed_prefs_without_notify_key(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    let dir = std::env::temp_dir().join(format!("wings-inline-sec-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));
    std::fs::write(dir.join("index.html"), b"<!doctype html>").expect("write");
    let t0 = Instant::now();
    let settings_req = || SecondaryRouteRequest {
        destination: NavDestination::Settings,
        theme: Theme::dark(),
        profile: "default",
        session_id: None,
        webapp_dir: Some(&dir),
        gateway_display_url: None,
    };
    let pref_msgs = |rec: &RecordingWebView, from: usize| -> Vec<Value> {
        host_msgs(rec)[from..]
            .iter()
            .filter(|m| m["type"] == "host.uiPreferencesChanged")
            .cloned()
            .collect()
    };

    win.update(&mut vcx, |ws, w, cx| {
        let rec = mount_rec_secondary(ws, cx);
        assert_eq!(
            ws.secondary.open_route_with_now(settings_req(), t0, w, cx),
            Ok(true)
        );
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        let _ = ws.secondary.hide_for_chats(t0, cx);

        // Ensure `NATIVE_NOTIFY_PREF_KEY` is absent (reset hydrated global from initial render).
        cx.set_global(NativeNotifyState::default());

        // Allowing a provider immediately pushes authoritative snapshot without notify key.
        let m0 = host_msgs(&rec).len();
        allow_provider_with(ws, EmbedProvider::YouTube, |_| {}, cx);
        let sent = pref_msgs(&rec, m0);
        assert_eq!(sent.len(), 1);
        let snap = &sent[0]["payload"]["snapshot"];
        assert_eq!(snap["exists"], true);
        assert_eq!(snap["values"][EMBED_ALLOWED_STORAGE_KEY], "[\"youtube\"]");
        assert!(snap["values"].get(EMBED_MODE_STORAGE_KEY).is_none());
        assert!(snap["values"].get(NATIVE_NOTIFY_PREF_KEY).is_none());

        // Reopening warm Settings with unchanged prefs does not duplicate the push.
        let m1 = host_msgs(&rec).len();
        assert_eq!(
            ws.secondary.open_route_with_now(settings_req(), t0, w, cx),
            Ok(true)
        );
        assert!(pref_msgs(&rec, m1).is_empty());

        // External embed_state mutation while hidden is pushed on warm reactivation.
        let _ = ws.secondary.hide_for_chats(t0, cx);
        update_embed_state(|s| {
            s.mode = EmbedMode::Always;
            s.allowed.clear();
        });
        let m2 = host_msgs(&rec).len();
        assert_eq!(
            ws.secondary.open_route_with_now(settings_req(), t0, w, cx),
            Ok(true)
        );
        let sent2 = pref_msgs(&rec, m2);
        assert_eq!(sent2.len(), 1);
        let vals2 = &sent2[0]["payload"]["snapshot"]["values"];
        assert_eq!(vals2[EMBED_MODE_STORAGE_KEY], "always");
        assert!(vals2.get(EMBED_ALLOWED_STORAGE_KEY).is_none());
        assert!(vals2.get(NATIVE_NOTIFY_PREF_KEY).is_none());

        // Resetting back to defaults pushes snapshot omitting both keys.
        let _ = ws.secondary.hide_for_chats(t0, cx);
        update_embed_state(|s| s.mode = EmbedMode::Ask);
        let m3 = host_msgs(&rec).len();
        assert_eq!(
            ws.secondary.open_route_with_now(settings_req(), t0, w, cx),
            Ok(true)
        );
        let sent3 = pref_msgs(&rec, m3);
        assert_eq!(sent3.len(), 1);
        let vals3 = &sent3[0]["payload"]["snapshot"]["values"];
        assert!(vals3.get(EMBED_MODE_STORAGE_KEY).is_none());
        assert!(vals3.get(EMBED_ALLOWED_STORAGE_KEY).is_none());
        assert!(vals3.get(NATIVE_NOTIFY_PREF_KEY).is_none());
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    reset_embed_globals();
}

#[gpui::test]
fn non_forced_light_embed_updates_color_scheme_in_place(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_workspace(cx, ConnectionMode::Fixture, RuntimeOptions::default());
    let cases = [
        ("https://vimeo.com/123456", None, true),
        (
            "https://youtu.be/dQw4w9WgXcQ",
            Some("http://127.0.0.1:41937"),
            true,
        ),
        ("https://www.instagram.com/p/abc123/", None, false),
    ];
    for (url, yt_origin, expect_update) in cases {
        let desc = detect_embed(url).expect("embed");
        let recorded: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&recorded);
        win.update(&mut vcx, |ws, w, cx| {
            ws.theme = Theme::dark();
            load_embed_with(
                ws,
                desc,
                yt_origin,
                move |cfg, opts, host| {
                    let rec = RecordingWebView::with_options(cfg, opts, host);
                    *slot.borrow_mut() = Some(rec.clone());
                    Ok((Box::new(rec), None))
                },
                cx,
            )
            .expect("mount");
            let rec = recorded.borrow().clone().expect("rec");
            let html_before = rec.last_html();
            let loads_before = rec
                .calls()
                .iter()
                .filter(|c| c.starts_with("load_html"))
                .count();
            ws.theme = Theme::light();
            sync_mounted_theme(ws, w, cx);
            let loads_after = rec
                .calls()
                .iter()
                .filter(|c| c.starts_with("load_html"))
                .count();
            assert_eq!(loads_after, loads_before);
            assert_eq!(rec.last_html(), html_before);
            let scheme_calls = || {
                rec.calls()
                    .iter()
                    .filter(|c| c.contains("colorScheme='light'"))
                    .count()
            };
            assert_eq!(scheme_calls(), usize::from(expect_update), "url={url}");
            // Repeat in same theme does not re-evaluate.
            sync_mounted_theme(ws, w, cx);
            assert_eq!(scheme_calls(), usize::from(expect_update), "url={url}");
            ws.close_inline_preview(cx);
        })
        .unwrap();
    }
    reset_embed_globals();
}

#[gpui::test]
fn escape_on_secondary_nav_ignores_hidden_preview_but_dismisses_visible_before_stop(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx, _view_a, _view_b) = open_two_tab_live(cx);
    let os = cx.update(|cx| cx.platform_info().os);
    let desc = detect_embed("https://vimeo.com/123456").expect("embed");
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.select(0);
            g.0.tabs[0].chat.busy = true;
        });
        ws.workspace.composer.busy = true;
        ws.workspace.composer.focused = false;
        load_embed_with(
            ws,
            desc,
            None,
            |cfg, opts, host| {
                Ok((
                    Box::new(RecordingWebView::with_options(cfg, opts, host)),
                    None,
                ))
            },
            cx,
        )
        .expect("mount");
        assert!(ws.is_inline_preview_open());
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    let _ = drain_rpcs(&mut rx);

    // 1. Escape on Settings returns to Chats in one press instead of consuming the hidden preview.
    vcx.dispatch_keystroke(
        win.into(),
        gpui::Keystroke::parse_with_os("escape", os).unwrap(),
    );
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert!(ws.is_inline_preview_open());
    })
    .unwrap();
    // Leaving Settings reads the display settings again and may trigger at most one
    // background-process hydration on returning to the active chat; nothing else.
    let sent = drain_rpcs(&mut rx);
    assert!(sent.iter().filter(|(m, _)| m == "process.list").count() <= 1);
    assert!(
        sent.iter()
            .filter(|(m, _)| m != "process.list")
            .all(|(m, p)| m == "config.get" && p["key"] == "full")
    );

    // 2. Escape on Chats dismisses the visible preview before stopping the busy turn.
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.dispatch_keystroke(
        win.into(),
        gpui::Keystroke::parse_with_os("escape", os).unwrap(),
    );
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| assert!(!ws.is_inline_preview_open()))
        .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    // 3. With the preview dismissed, the next Escape stops the busy turn.
    vcx.dispatch_keystroke(
        win.into(),
        gpui::Keystroke::parse_with_os("escape", os).unwrap(),
    );
    vcx.run_until_parked();
    assert!(!drain_rpcs(&mut rx).is_empty());
    reset_embed_globals();
}
