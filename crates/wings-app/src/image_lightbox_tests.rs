use std::sync::Arc;
use std::time::Instant;

use gpui::{Focusable, KeyDownEvent, Keystroke, Modifiers, Point, Styled, VisualTestContext, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, MessageAttachment, MessageRole, TranscriptAction,
    TranscriptMessage,
};
use wings_ui::{Theme, theme::FONT_BODY};

use super::image_lightbox::{self, attach_lightbox, build_guarded_image, fit_lightbox_image_size};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::prompt_suggestion_glue::has_blocking_overlay;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::browser_pane::RightPaneMode;
use crate::{RuntimeOptions, STATE_PRESET_IDS, install_test_guards};

const PNG_1X1: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

fn png_img(bytes: &[u8]) -> AttachmentImage {
    AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: Arc::from(bytes),
    }
}

fn png_header_only(w: u32, h: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out
}

fn key_event(k: &'static str) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse(k).expect("parse keystroke"),
        is_held: false,
        prefer_character_input: false,
    }
}

fn open_ws(
    cx: &mut gpui::TestAppContext,
    base: LoadedWorkspace,
    mode: ConnectionMode,
    cli: Option<Client>,
) -> gpui::WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(ProtocolClientGlobal(c));
        }
    });
    cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, mode, opts, cx))
}

#[gpui::test]
fn open_attachment_routes_images_tool_images_files_and_urls(cx: &mut gpui::TestAppContext) {
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let sid = base.create_new_chat(None);
    let win = open_ws(cx, base, ConnectionMode::Fixture, None);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .attachment_images
            .insert("img-1".into(), png_img(PNG_1X1));
        ws.workspace
            .transcript
            .attachment_images
            .insert("vision-tool-7".into(), png_img(PNG_1X1));
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::User,
            attachments: vec![
                MessageAttachment {
                    id: "img-1".into(),
                    label: "shot.png".into(),
                    badge: Some("PNG".into()),
                    is_image: true,
                },
                MessageAttachment {
                    id: "f-1".into(),
                    label: "notes.pdf".into(),
                    badge: Some("PDF".into()),
                    is_image: false,
                },
            ],
            ..Default::default()
        });

        // 1. Cached message image opens lightbox and stays on Chats.
        ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("img-1".into()), w, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        let item = ws.image_lightbox.open.as_ref().expect("lightbox opened");
        assert_eq!(item.attachment_id, "img-1");
        assert_eq!(item.label, "shot.png");
        assert!(item.image.is_some());
        assert_eq!(item.dims, Some((1, 1)));
        assert!(has_blocking_overlay(ws));
        assert!(ws.workspace.sidebar.suppress_new_group_chat_tooltip);
        assert!(ws.group_chats.sidebar.tooltip_suppressed);
        assert!(ws.focus.is_focused(w));

        // 2. Escape closes lightbox cleanly without cancelling a busy turn behind it.
        ws.workspace.composer.busy = true;
        ws.handle_key_down(&key_event("escape"), w, cx);
        assert!(ws.image_lightbox.open.is_none());
        assert!(ws.workspace.composer.busy);
        assert!(!has_blocking_overlay(ws));
        assert!(!ws.workspace.sidebar.suppress_new_group_chat_tooltip);
        assert!(!ws.group_chats.sidebar.tooltip_suppressed);

        // 3. Tool-image ID in attachment_images (no MessageAttachment row) opens lightbox.
        ws.handle_transcript_action_in(
            TranscriptAction::OpenAttachment("vision-tool-7".into()),
            w,
            cx,
        );
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        let tool_item = ws
            .image_lightbox
            .open
            .as_ref()
            .expect("tool lightbox opened");
        assert_eq!(tool_item.attachment_id, "vision-tool-7");
        assert_eq!(tool_item.label, "vision-tool-7");
        assert!(tool_item.image.is_some());

        // While open, shortcuts like Cmd/Ctrl+N do not create a new chat behind the lightbox.
        let tabs_before = ws.shell.tabs.len();
        let mut new_tab = key_event("n");
        if cfg!(target_os = "macos") {
            new_tab.keystroke.modifiers.platform = true;
        } else {
            new_tab.keystroke.modifiers.control = true;
        }
        ws.handle_key_down(&new_tab, w, cx);
        assert_eq!(ws.shell.tabs.len(), tabs_before);
        assert!(ws.image_lightbox.open.is_some());

        // Close helper dismisses cleanly.
        image_lightbox::close(ws, Some(w), cx);
        assert!(ws.image_lightbox.open.is_none());

        // 4. Web href still routes to browser_pane::open_link (not Library or lightbox).
        ws.handle_transcript_action_in(
            TranscriptAction::OpenAttachment("https://example.com/docs".into()),
            w,
            cx,
        );
        assert!(ws.image_lightbox.open.is_none());
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);

        // 5. Non-image attachment still navigates to Library.
        ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("f-1".into()), w, cx);
        assert!(ws.image_lightbox.open.is_none());
        assert_eq!(ws.shell.active_nav, NavDestination::Library);
        assert_eq!(
            ws.workspace.active_session_id.as_deref(),
            Some(sid.as_str())
        );
    })
    .expect("verify attachment routing");
}

#[gpui::test]
fn lightbox_renders_blocks_card_clicks_and_dismisses_on_backdrop_close_and_escape(
    cx: &mut gpui::TestAppContext,
) {
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    base.create_new_chat(None);
    let win = open_ws(cx, base, ConnectionMode::Fixture, None);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .attachment_images
            .insert("img-2".into(), png_img(PNG_1X1));
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            attachments: vec![MessageAttachment {
                id: "img-2".into(),
                label: "diagram.png".into(),
                badge: None,
                is_image: true,
            }],
            ..Default::default()
        });
        ws.handle_composer_action_in(wings_composer::model::ComposerAction::Focus, w, cx);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("img-2".into()), w, cx);
    })
    .expect("open lightbox");
    vcx.run_until_parked();

    let backdrop = vcx
        .debug_bounds("portal-image-lightbox-backdrop")
        .expect("backdrop mounted");
    let win_size = win.update(&mut vcx, |_, w, _| w.viewport_size()).unwrap();
    assert!(
        backdrop.origin.x <= px(0.5)
            && backdrop.origin.y <= px(0.5)
            && backdrop.size.width + px(1.0) >= win_size.width
            && backdrop.size.height + px(1.0) >= win_size.height,
        "backdrop {backdrop:?} must cover entire viewport {win_size:?} including sidebar"
    );
    let image = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("image stage mounted");
    let toolbar = vcx
        .debug_bounds("portal-image-lightbox-toolbar")
        .expect("toolbar mounted");
    assert!(vcx.debug_bounds("portal-image-lightbox").is_some());
    assert!(
        vcx.debug_bounds("portal-image-lightbox-label").is_none(),
        "pin has no visible filename bar"
    );
    assert!(
        vcx.debug_bounds("portal-image-lightbox-close").is_none(),
        "pin has showCloseButton=false"
    );
    assert!(toolbar.origin.y >= image.origin.y + image.size.height);
    assert!(backdrop.contains(&image.center()));

    // Clicking on the image stops propagation and keeps the lightbox open.
    vcx.simulate_click(image.center(), Modifiers::none());
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.is_open())
            .unwrap()
    );

    // A closed picture is handed over and leaves the graphics card with the next frame.
    let watch = win
        .update(&mut vcx, |ws, _, cx| {
            let item = ws.image_lightbox.open.clone().expect("open");
            let watch = Arc::downgrade(item.rendered.as_ref().expect("decoded"));
            ws.image_lightbox.clear();
            drop(item);
            assert!(watch.upgrade().is_some(), "waits for the next frame");
            cx.notify();
            watch
        })
        .expect("window");
    vcx.run_until_parked();
    assert!(watch.upgrade().is_none());
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("img-2".into()), w, cx);
    })
    .expect("reopen");
    vcx.run_until_parked();

    // Clicking the backdrop dismisses.
    vcx.simulate_click(Point::new(px(4.0), px(4.0)), Modifiers::none());
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| !ws.image_lightbox.is_open())
            .unwrap()
    );

    // Reopen and verify VoiceOver / accessibility labels and top-right download placement.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("img-2".into()), w, cx);
    })
    .expect("reopen for a11y");
    vcx.run_until_parked();
    let dl = vcx
        .debug_bounds("portal-image-lightbox-download")
        .expect("download button mounted");
    let tb = vcx
        .debug_bounds("portal-image-lightbox-toolbar")
        .expect("toolbar mounted");
    assert!(
        dl.origin.y >= image.origin.y && dl.origin.y < tb.origin.y,
        "download button {dl:?} must sit on the image ({image:?}) above the toolbar {tb:?}"
    );
    vcx.simulate_accessibility_activation();
    vcx.run_until_parked();
    let tree_json = vcx
        .update(|w, _| w.debug_a11y_tree_json())
        .expect("accessibility tree");
    let tree: serde_json::Value = serde_json::from_str(&tree_json).expect("valid a11y json");
    let labels: Vec<String> = tree["nodes"]
        .as_object()
        .expect("nodes map")
        .values()
        .filter_map(|n| n["aria"]["label"].as_str().map(str::to_owned))
        .collect();
    for expected in [
        "diagram.png",
        wings_i18n::generated::strings::COMMON_CLOSE,
        wings_i18n::generated::strings::DESKTOP_DOWNLOAD_IMAGE,
        wings_i18n::generated::strings::DESKTOP_ZOOM_IN,
        wings_i18n::generated::strings::DESKTOP_ZOOM_OUT,
        wings_i18n::generated::strings::DESKTOP_RESET_ZOOM,
    ] {
        assert!(
            labels.iter().any(|l| l == expected),
            "missing a11y label {expected:?} in {labels:?}"
        );
    }

    // Dismiss via Escape keystroke.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.image_lightbox.is_open());
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .expect("escape dismissed");

    // Once closed, refocusing composer works without any lingering focus block.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_composer_action_in(wings_composer::model::ComposerAction::Focus, w, cx);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .expect("composer focus works");
}

#[gpui::test]
fn lightbox_live_lookup_resolves_after_click_and_rejects_oversized_rasters(
    cx: &mut gpui::TestAppContext,
) {
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    base.create_new_chat(None);
    let win = open_ws(cx, base, ConnectionMode::Fixture, None);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::User,
            attachments: vec![MessageAttachment {
                id: "pending-img".into(),
                label: "late.png".into(),
                badge: None,
                is_image: true,
            }],
            ..Default::default()
        });
        ws.handle_transcript_action_in(
            TranscriptAction::OpenAttachment("pending-img".into()),
            w,
            cx,
        );
        let item = ws.image_lightbox.open.as_ref().expect("opened loading");
        assert!(item.image.is_none());
        assert_eq!(item.label, "late.png");
    })
    .expect("open pending");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-image-lightbox-loading").is_some());
    assert!(vcx.debug_bounds("portal-image-lightbox-image").is_none());

    // Insert cached bytes after opening: next render resolves immediately.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace
            .transcript
            .attachment_images
            .insert("pending-img".into(), png_img(PNG_1X1));
        cx.notify();
    })
    .expect("insert late image");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-image-lightbox-image").is_some());
    let first_arc = win
        .read_with(&vcx, |ws, _| {
            ws.image_lightbox
                .open
                .as_ref()
                .and_then(|i| i.image.clone())
        })
        .unwrap()
        .expect("resolved Arc<Image>");

    // Subsequent render with the same Arc<[u8]> reuses the same Arc<Image>.
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    let second_arc = win
        .read_with(&vcx, |ws, _| {
            ws.image_lightbox
                .open
                .as_ref()
                .and_then(|i| i.image.clone())
        })
        .unwrap()
        .expect("still resolved");
    assert!(Arc::ptr_eq(&first_arc, &second_arc));

    // Replacing bytes with an oversized header trips raster_guard cleanly.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace
            .transcript
            .attachment_images
            .insert("pending-img".into(), png_img(&png_header_only(20_000, 10)));
        cx.notify();
    })
    .expect("insert oversized");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-image-lightbox-error").is_some());
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.image_lightbox
                .open
                .as_ref()
                .is_some_and(|i| i.image.is_none())
        })
        .unwrap()
    );

    // Pure raster_guard & fit checks.
    assert!(build_guarded_image(&png_img(PNG_1X1)).is_some());
    assert!(build_guarded_image(&png_img(&png_header_only(16_385, 1))).is_none());
    assert!(build_guarded_image(&png_img(&png_header_only(10_000, 10_000))).is_none());
    assert!(build_guarded_image(&png_img(&png_header_only(0, 10))).is_none());
    assert!(build_guarded_image(&png_img(b"not-a-png")).is_none());
    assert!(
        build_guarded_image(&AttachmentImage {
            format: AttachmentImageFormat::Jpeg,
            bytes: Arc::from(PNG_1X1),
        })
        .is_none()
    );

    let (fw, fh) = fit_lightbox_image_size((3000, 2000), (1280.0, 800.0)).expect("fit");
    assert!(
        (fw - 864.0).abs() < 0.5 && (fh - 576.0).abs() < 0.5,
        "got ({fw}, {fh})"
    );
    let (tw, th) = fit_lightbox_image_size((200, 2400), (1280.0, 800.0)).expect("tall");
    assert!(
        (tw - 48.0).abs() < 0.5 && (th - 576.0).abs() < 0.5,
        "tall ({tw}, {th})"
    );
    let (nw, nh) = fit_lightbox_image_size((1000, 2000), (500.0, 700.0)).expect("narrow");
    assert!(
        (nw - 278.0).abs() < 0.5 && (nh - 556.0).abs() < 0.5,
        "narrow ({nw}, {nh})"
    );
    assert_eq!(
        fit_lightbox_image_size((48, 48), (1280.0, 800.0)),
        Some((48.0, 48.0))
    );
    assert_eq!(fit_lightbox_image_size((0, 80), (1200.0, 800.0)), None);
    assert_eq!(fit_lightbox_image_size((80, 80), (f32::NAN, 800.0)), None);
}

#[gpui::test]
fn lightbox_clears_on_tab_session_nav_preset_and_disconnect_and_uses_theme_tokens(
    cx: &mut gpui::TestAppContext,
) {
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let s1 = base.create_new_chat(None);
    let s2 = base.create_new_chat(None);
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, base, ConnectionMode::Fixture, Some(cli));
    win.update(cx, |ws, w, cx| {
        let reopen = |ws: &mut WingsWorkspace,
                      w: &mut gpui::Window,
                      cx: &mut gpui::Context<WingsWorkspace>| {
            ws.workspace
                .transcript
                .attachment_images
                .insert("pic".into(), png_img(PNG_1X1));
            ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("pic".into()), w, cx);
            assert!(ws.image_lightbox.is_open());
        };

        // Session switch via sidebar clears.
        ws.handle_sidebar_action(SidebarAction::SelectSession(s1.clone()), w, cx);
        reopen(ws, w, cx);
        ws.handle_sidebar_action(SidebarAction::SelectSession(s2.clone()), w, cx);
        assert!(!ws.image_lightbox.is_open());

        // Open in new tab clears.
        reopen(ws, w, cx);
        ws.handle_sidebar_action(SidebarAction::OpenSessionInNewTab(s1.clone()), w, cx);
        assert!(!ws.image_lightbox.is_open());

        // SelectTab clears.
        reopen(ws, w, cx);
        ws.handle_shell_action(ShellAction::SelectTab(s2.clone()), w, cx);
        assert!(!ws.image_lightbox.is_open());

        // CloseTab on active tab clears.
        reopen(ws, w, cx);
        ws.handle_shell_action(ShellAction::CloseTab(s2.clone()), w, cx);
        assert!(!ws.image_lightbox.is_open());

        // Navigating to a secondary surface clears.
        reopen(ws, w, cx);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        assert!(!ws.image_lightbox.is_open());
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);

        // apply_preset clears.
        reopen(ws, w, cx);
        assert!(ws.apply_preset(STATE_PRESET_IDS[0], cx));
        assert!(!ws.image_lightbox.is_open());

        // Profile change clears via clear_if_stale (and toggle_command_palette stays blocked).
        reopen(ws, w, cx);
        ws.toggle_command_palette(w, cx);
        assert!(!ws.shell.command_palette_open);
        ws.workspace.active_profile = "agent-2".into();
        assert!(image_lightbox::clear_if_stale(ws));
        assert!(!ws.image_lightbox.is_open());

        // dismiss_transient_overlays closes lightbox cleanly.
        reopen(ws, w, cx);
        assert!(ws.dismiss_transient_overlays(cx));
        assert!(!ws.image_lightbox.is_open());

        // disconnect clears.
        ws.connection_mode = ConnectionMode::Connected;
        reopen(ws, w, cx);
        ws.disconnect(cx);
        assert!(!ws.image_lightbox.is_open());

        // Theme token smoke check across dark and light modes.
        ws.connection_mode = ConnectionMode::Fixture;
        for theme in [Theme::dark(), Theme::light()] {
            reopen(ws, w, cx);
            let mut root = attach_lightbox(ws, gpui::div().font_family(FONT_BODY), &theme, cx);
            assert_eq!(root.style().text.font_family.as_deref(), Some(FONT_BODY));
            image_lightbox::close(ws, Some(w), cx);
        }
    })
    .expect("verify lifecycle clearing");
}

#[gpui::test]
fn lightbox_blocks_composer_and_defers_keys_to_context_menu(cx: &mut gpui::TestAppContext) {
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let _ = base.create_new_chat(None);
    let win = open_ws(cx, base, ConnectionMode::Fixture, None);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("draft-keep", cx));
        ws.focus_composer(w, cx);
        ws.workspace
            .transcript
            .attachment_images
            .insert("img-1".into(), png_img(PNG_1X1));
        ws.workspace
            .transcript
            .attachment_images
            .insert("img-2".into(), png_img(PNG_1X1));
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::User,
            attachments: vec![
                MessageAttachment {
                    id: "img-1".into(),
                    label: "a.png".into(),
                    badge: Some("PNG".into()),
                    is_image: true,
                },
                MessageAttachment {
                    id: "img-2".into(),
                    label: "b.png".into(),
                    badge: Some("PNG".into()),
                    is_image: true,
                },
            ],
            ..Default::default()
        });
        assert!(!crate::menu_gate::any_blocking_surface(ws, w, cx));
        assert!(image_lightbox::try_open(ws, "img-1", Some(w), cx));
        // Blocking-surface contract holds immediately (including without keysfocus lane).
        assert!(crate::menu_gate::any_blocking_surface(ws, w, cx));
        assert!(crate::keymap_run::layer_blocks(ws));
        assert!(has_blocking_overlay(ws));
        // Even if composer briefly regains focus on the same frame, capture_key blocks typing.
        ws.focus_composer(w, cx);
    })
    .unwrap();
    vcx.simulate_keystrokes("a b c");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
    })
    .unwrap();
    // After sync_focus parks focus off the composer, printable keys still never reach it.
    vcx.simulate_keystrokes("x y z");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
    })
    .unwrap();

    // While the image right-click menu is open, arrows, +, -, =, and 0 must not zoom or step,
    // while menu_nav handles ArrowDown and Escape closes only the menu.
    win.update(&mut vcx, |ws, _, cx| {
        crate::image_context_menu::open(
            ws,
            "https://example.invalid/a.png",
            "a.png",
            Point::new(px(120.0), px(120.0)),
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    for k in ["right", "left", "=", "+", "-", "0"] {
        vcx.simulate_keystrokes(k);
        vcx.run_until_parked();
        let (scale, idx) = win
            .read_with(&vcx, |ws, _| ws.image_lightbox.debug_zoom_and_index())
            .unwrap();
        assert!(
            (scale - 1.0).abs() < 1e-4 && idx == 0,
            "key {k:?} mutated lightbox while context menu was open: scale={scale} idx={idx}"
        );
    }
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|w, cx| wings_ui::menu_nav::active_cursor("image-menu", w, cx)),
        Some(0)
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert!(ws.image_lightbox.menu.is_none());
        assert!(ws.image_lightbox.is_open());
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
    })
    .unwrap();

    // Once menu closes, zoom and gallery stepping resume cleanly.
    vcx.simulate_keystrokes("=");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.debug_zoom_and_index().0)
            .unwrap()
            > 1.0
    );
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.debug_zoom_and_index().1)
            .unwrap(),
        1
    );

    // Second Escape closes the viewer and clears blocking surface; composer draft untouched.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.image_lightbox.is_open());
        assert!(!crate::menu_gate::any_blocking_surface(ws, w, cx));
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
    })
    .unwrap();
}

#[gpui::test]
fn lightbox_blocks_paste_and_cmd_f_and_preserves_escape_order_with_find(
    cx: &mut gpui::TestAppContext,
) {
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let _ = base.create_new_chat(None);
    let win = open_ws(cx, base, ConnectionMode::Fixture, None);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string("PASTE-LEAK".into()));
    let mod_v = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    let mod_f = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };

    // 1. Cmd+F and paste stay blocked while the viewer is open with find closed.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("draft-keep", cx));
        ws.workspace
            .transcript
            .attachment_images
            .insert("img-1".into(), png_img(PNG_1X1));
        assert!(image_lightbox::try_open(ws, "img-1", Some(w), cx));
    })
    .unwrap();
    vcx.run_until_parked();
    for spec in ["a", "space", "enter", "/", "1", mod_v, mod_f] {
        vcx.simulate_keystrokes(spec);
        vcx.run_until_parked();
    }
    win.update(&mut vcx, |ws, w, cx| {
        assert!(
            !ws.workspace.transcript.find.open,
            "Cmd+F opened find over viewer"
        );
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
        assert!(crate::keymap_run::keyboard_taken(ws, w, cx));
        // Even same-frame if composer is briefly focused, paste does not land in it.
        ws.focus_composer(w, cx);
    })
    .unwrap();
    vcx.simulate_keystrokes(mod_v);
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
    })
    .unwrap();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        !win.read_with(&vcx, |ws, _| ws.image_lightbox.is_open())
            .unwrap()
    );

    // 2. With find open and focused, open viewer + viewer menu; verify paste/keys blocked and
    //    Escape closes viewer menu -> viewer -> find bar in exact order.
    win.update(&mut vcx, |ws, w, cx| {
        crate::workspace::find_glue::open_or_refocus(ws, w, cx);
        ws.find.input.update(cx, |i, cx| i.set_text("needle", cx));
        assert!(ws.workspace.transcript.find.open);
        assert!(image_lightbox::try_open(ws, "img-1", Some(w), cx));
        crate::image_context_menu::open(
            ws,
            "https://example.invalid/a.png",
            "a.png",
            Point::new(px(120.0), px(120.0)),
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    for spec in ["a", "/", "1", mod_v, mod_f] {
        vcx.simulate_keystrokes(spec);
        vcx.run_until_parked();
    }
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "draft-keep");
        assert_eq!(ws.find.input.read(cx).text(), "needle");
        assert!(ws.image_lightbox.menu.is_some());
        assert!(ws.image_lightbox.open.is_some());
        assert!(ws.workspace.transcript.find.open);
    })
    .unwrap();

    // Escape 1: closes viewer menu only.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.image_lightbox.menu.is_none());
        assert!(ws.image_lightbox.open.is_some());
        assert!(ws.workspace.transcript.find.open);
    })
    .unwrap();

    // Escape 2: closes viewer only, leaving find bar open.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.image_lightbox.is_open());
        assert!(ws.workspace.transcript.find.open);
    })
    .unwrap();

    // Escape 3: closes find bar.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.transcript.find.open);
    })
    .unwrap();
}
