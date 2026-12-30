//! In-memory staging for clipboard raster images pasted into the composer.
//!
//! Uses `wings_protocol::core::Attachment::Bytes` directly via `Client::stage_files`
//! so clipboard image payloads are never written to temporary files on disk.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use gpui::{BorrowAppContext, Context};
use wings_composer::model::{AttachmentChip, ComposerAction};
use wings_protocol::core::Attachment;
use wings_protocol::core::attachments::MAX_IMAGE;
use wings_shell::model::ToastTone;

use crate::globals::{ProtocolClientGlobal, RuntimeGlobal};
use crate::workspace::WingsWorkspace;

static PASTE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Maps a supported clipboard raster MIME type to its canonical file extension.
pub(crate) fn ext_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// Builds a unique, collision-resistant filename for a pasted raster image.
pub(crate) fn make_pasted_name(ext: &str) -> String {
    let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tag = RandomState::new().hash_one((std::process::id(), seq, SystemTime::now()));
    format!("pasted-image-{seq:x}-{:012x}.{ext}", tag & 0xffff_ffff_ffff)
}

fn finish_stage_live_items(ws: &mut WingsWorkspace, epoch: u64, cx: &mut Context<WingsWorkspace>) {
    if ws.is_stale_conn(epoch) {
        return;
    }
    if cx.has_global::<ProtocolClientGlobal>() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let _ = g.0.poll_files();
        });
    }
    ws.sync_live_attachments(cx);
    cx.notify();
}

/// Stages `files` (paths or in-memory bytes) on `view_id` and syncs chips once ready.
pub(crate) fn stage_live_items(
    ws: &mut WingsWorkspace,
    view_id: u64,
    files: Vec<Attachment>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() || files.is_empty() {
        return;
    }
    let epoch = ws.live.connection_generation;
    let wake = cx
        .try_global::<RuntimeGlobal>()
        .and_then(|g| g.handle())
        .map(|h| h.inbox().wake.clone());
    let (tx, rx) = async_channel::bounded::<()>(1);
    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        g.0.stage_files(view_id, files, move || {
            if let Some(w) = wake {
                w.signal();
            }
            let _ = tx.try_send(());
        });
    });
    let parent = ws.chat_owner.as_ref().map(|o| o.window.clone());
    ws.sync_live_attachments(cx);
    cx.spawn(async move |weak, cx| {
        if rx.recv().await.is_ok()
            && weak
                .update(cx, |this, cx| finish_stage_live_items(this, epoch, cx))
                .is_err()
            && let Some(root) = parent
        {
            let _ = root.update(cx, |this, cx| finish_stage_live_items(this, epoch, cx));
        }
    })
    .detach();
    cx.notify();
}

/// Validates and stages a pasted raster image into live or fixture composer state.
pub(crate) fn stage_pasted_image(
    ws: &mut WingsWorkspace,
    mime: &'static str,
    bytes: Vec<u8>,
    cx: &mut Context<WingsWorkspace>,
) {
    let (mime, bytes) = if mime == "image/bmp" {
        match wings_platform::bitmap::bmp_to_png(&bytes) {
            Some(png) => ("image/png", png),
            None => return,
        }
    } else {
        (mime, bytes)
    };
    let Some(ext) = ext_for_mime(mime) else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    let cap = wings_protocol::core::attachment_limit::image_bytes(MAX_IMAGE);
    if bytes.len() > cap {
        let limit_mb = cap / (1024 * 1024);
        ws.push_toast(
            "Image too large",
            Some(format!(
                "Pasted image exceeds the {limit_mb} MiB size limit."
            )),
            ToastTone::Warning,
        );
        cx.notify();
        return;
    }
    let _ = ws
        .workspace
        .composer
        .apply_action(ComposerAction::DismissMenu);
    let Some(target) = ws.require_attach_view(cx) else {
        return;
    };
    let name = make_pasted_name(ext);
    if let Some(view_id) = target {
        let item = Attachment::Bytes { name, data: bytes };
        stage_live_items(ws, view_id, vec![item], cx);
        return;
    }
    let id = format!("att-{}-{}", cx.entity_id().as_u64(), ws.next_attachment_id);
    ws.next_attachment_id += 1;
    ws.workspace.composer.attachments.push(AttachmentChip {
        id: id.clone(),
        label: name,
        is_image: true,
        size_bytes: bytes.len() as u64,
        mime: mime.to_owned(),
    });
    thumbs::schedule_fixture_bytes(id, mime, bytes, cx.weak_entity(), cx);
    cx.notify();
}

#[path = "paste_text.rs"]
pub(crate) mod text;

#[path = "attachment_thumbs.rs"]
pub(crate) mod thumbs;
#[path = "attachment_view_glue.rs"]
pub(crate) mod view_glue;

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;

    use gpui::{
        BorrowAppContext, ClipboardItem, Focusable, Image, ImageFormat, Keystroke,
        VisualTestContext, WindowHandle,
    };
    use wings_composer::ComposerInput;
    use wings_protocol::api::Command;
    use wings_protocol::core::{Client, Phase, Session};
    use wings_shell::model::ToastTone;
    use wings_ui::PortalAccent;

    use super::{MAX_IMAGE, ext_for_mime, make_pasted_name, stage_pasted_image};
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::{ProtocolClientGlobal, register_globals};
    use crate::workspace::{ConnectionMode, WingsWorkspace, workspace_scroll::ScrollSample};
    use crate::{RuntimeOptions, install_test_guards};

    fn fixture_window(
        cx: &mut gpui::TestAppContext,
        opts: RuntimeOptions,
    ) -> WindowHandle<WingsWorkspace> {
        cx.add_window(|_, cx| {
            let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
            loaded.create_new_chat(None);
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
        })
    }

    #[test]
    fn ext_for_mime_and_names_cover_supported_formats_only() {
        assert_eq!(ext_for_mime("image/png"), Some("png"));
        assert_eq!(ext_for_mime("image/jpeg"), Some("jpg"));
        assert_eq!(ext_for_mime("image/webp"), Some("webp"));
        assert_eq!(ext_for_mime("image/gif"), Some("gif"));
        for rejected in ["image/svg+xml", "image/bmp", "image/tiff", "text/plain", ""] {
            assert_eq!(ext_for_mime(rejected), None, "rejected={rejected}");
        }
        let mut seen = HashSet::new();
        for _ in 0..8 {
            let name = make_pasted_name("png");
            assert!(name.starts_with("pasted-image-") && name.ends_with(".png"));
            assert!(seen.insert(name));
        }
    }

    #[gpui::test]
    fn fixture_staging_rejects_invalid_and_preset_resets_follow(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = fixture_window(cx, opts);
        win.update(cx, |ws, _, cx| {
            assert_eq!(ws.theme.accent, PortalAccent::default());
            ws.workspace.composer.text = "keep me".into();
            stage_pasted_image(ws, "image/svg+xml", b"<svg/>".to_vec(), cx);
            stage_pasted_image(ws, "image/png", Vec::new(), cx);
            assert!(ws.shell.toasts.is_empty());
            stage_pasted_image(ws, "image/png", vec![1u8; MAX_IMAGE + 1], cx);
            assert!(ws.workspace.composer.attachments.is_empty());
            assert_eq!(ws.shell.toasts.len(), 1);
            let toast = &ws.shell.toasts[0];
            assert_eq!(toast.title, "Image too large");
            assert_eq!(toast.tone, ToastTone::Warning);
            assert!(
                toast
                    .message
                    .as_deref()
                    .is_some_and(|m| m.contains("25 MiB"))
            );

            let cases = [
                ("image/png", ".png", b"\x89PNG".as_slice()),
                ("image/jpeg", ".jpg", b"\xff\xd8\xff".as_slice()),
                ("image/webp", ".webp", b"RIFF".as_slice()),
                ("image/gif", ".gif", b"GIF89a".as_slice()),
            ];
            for (mime, _, data) in cases {
                stage_pasted_image(ws, mime, data.to_vec(), cx);
            }
            let atts = &ws.workspace.composer.attachments;
            assert_eq!(atts.len(), 4);
            assert_eq!(ws.workspace.composer.text, "keep me");
            for (chip, (mime, suffix, data)) in atts.iter().zip(cases) {
                assert!(chip.is_image);
                assert_eq!(chip.mime, mime);
                assert_eq!(chip.size_bytes, data.len() as u64);
                assert!(chip.label.ends_with(suffix), "label={}", chip.label);
            }

            // Switching state preset resets transcript auto-follow back to pinned.
            let sample = |offset_y| ScrollSample {
                session_key: Some("default:s1"),
                content_sig: 1,
                message_count: 2,
                trailing_is_user: false,
                offset_y,
                max_y: 900.0,
            };
            ws.transcript_follow.step(sample(-900.0));
            ws.transcript_follow.reconcile_post_layout(-900.0, 900.0);
            ws.transcript_follow.step(sample(-500.0));
            assert!(!ws.transcript_follow.is_pinned());
            assert!(ws.apply_preset("transcript-rich-dark", cx));
            assert!(ws.transcript_follow.is_pinned());
        })
        .expect("fixture staging");

        let preset_opts = RuntimeOptions {
            state_preset: Some("shell-idle-dark-1440".into()),
            ..RuntimeOptions::default()
        };
        let pwin = fixture_window(cx, preset_opts);
        pwin.read_with(cx, |ws, _| {
            assert_eq!(ws.theme.accent, PortalAccent::default());
        })
        .expect("preset accent");
    }

    #[gpui::test]
    fn live_staging_uses_in_memory_bytes_and_toasts_when_offline(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (tx, mut wire_rx) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(ProtocolClientGlobal(Client::new(tx)));
        });
        let win = cx.add_window(|_, cx| {
            let loaded = LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into()));
            WingsWorkspace::from_loaded(
                loaded,
                ConnectionMode::Disconnected,
                RuntimeOptions::default(),
                cx,
            )
        });
        win.update(cx, |ws, _, cx| {
            stage_pasted_image(ws, "image/png", b"\x89PNG".to_vec(), cx);
            assert!(ws.workspace.composer.attachments.is_empty());
            let toast = ws.shell.toasts.last().expect("offline warning toast");
            assert_eq!(toast.title, "Attach unavailable");
            assert_eq!(toast.tone, ToastTone::Warning);

            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.phase = Phase::Online;
                g.0.tabs[0].chat.id = "sess-1".into();
                g.0.tabs[0].chat.stored = "sess-1".into();
                g.0.sessions.push(Session {
                    id: "sess-1".into(),
                    title: "Live".into(),
                    detail: String::new(),
                    busy: false,
                    active_at: 0.0,
                });
            });
            ws.connection_mode = ConnectionMode::Connected;
            stage_pasted_image(ws, "image/png", b"\x89PNG1234".to_vec(), cx);
        })
        .expect("stage offline and online");

        for _ in 0..3_000 {
            let ready = win
                .update(cx, |ws, _, cx| {
                    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                        let _ = g.0.poll_files();
                    });
                    ws.sync_live_attachments(cx);
                    ws.workspace.composer.attachments.len() == 1
                })
                .expect("poll live");
            if ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        win.read_with(cx, |ws, _| {
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
            let chip = &ws.workspace.composer.attachments[0];
            assert!(chip.is_image);
            assert_eq!(chip.mime, "image/png");
            assert_eq!(chip.size_bytes, 8);
            assert!(chip.label.starts_with("pasted-image-") && chip.label.ends_with(".png"));
        })
        .expect("verify live chip");

        let mut saw_attach = false;
        while let Ok(cmd) = wire_rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && method == "image.attach_bytes"
            {
                let fname = params["filename"].as_str().unwrap_or_default();
                assert!(fname.starts_with("pasted-image-") && fname.ends_with(".png"));
                assert!(
                    !params["content_base64"]
                        .as_str()
                        .unwrap_or_default()
                        .is_empty()
                );
                saw_attach = true;
            }
        }
        assert!(saw_attach, "expected image.attach_bytes pre-upload RPC");
    }

    #[gpui::test]
    fn keyboard_paste_handles_png_text_svg_and_masked_inputs(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let os = cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            crate::bootstrap::install_app_menus(cx);
            cx.platform_info().os
        });
        let win = fixture_window(cx, RuntimeOptions::default());
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let paste_key = Keystroke::parse_with_os("secondary-v", os).expect("paste key");
        let png = b"\x89PNG\r\n\x1a\nclip".to_vec();

        win.update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            ws.composer_input.update(cx, |i, cx| i.set_text("hi", cx));
            ws.workspace.composer.text = "hi".into();
            w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
        })
        .expect("focus composer");
        vcx.run_until_parked();

        vcx.write_to_clipboard(ClipboardItem::from(Image::from_bytes(
            ImageFormat::Png,
            png.clone(),
        )));
        vcx.dispatch_keystroke(win.into(), paste_key.clone());
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.composer.text, "hi");
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
            assert_eq!(ws.workspace.composer.attachments[0].mime, "image/png");
            assert_eq!(
                ws.workspace.composer.attachments[0].size_bytes,
                png.len() as u64
            );
        })
        .expect("png pasted");

        vcx.write_to_clipboard(ClipboardItem::new_string("\n there \n".into()));
        vcx.dispatch_keystroke(win.into(), paste_key.clone());
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.composer.text, "hithere");
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
        })
        .expect("text pasted");

        for bad in [
            Image::from_bytes(ImageFormat::Svg, b"<svg/>".to_vec()),
            Image::from_bytes(ImageFormat::Png, Vec::new()),
            Image::from_bytes(ImageFormat::Png, vec![0u8; MAX_IMAGE + 1]),
        ] {
            vcx.write_to_clipboard(ClipboardItem::from(bad));
            vcx.dispatch_keystroke(win.into(), paste_key.clone());
            vcx.run_until_parked();
        }
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
        })
        .expect("invalid images rejected");

        // Workspace token (masked) and rename (single-line) inputs ignore image paste.
        for use_token in [true, false] {
            win.update(&mut vcx, |ws, w, cx| {
                let target = if use_token {
                    &ws.token_input
                } else {
                    &ws.rename_input
                };
                w.focus(&target.read(cx).focus_handle(cx), cx);
            })
            .expect("focus auxiliary input");
            vcx.write_to_clipboard(ClipboardItem::from(Image::from_bytes(
                ImageFormat::Png,
                png.clone(),
            )));
            vcx.dispatch_keystroke(win.into(), paste_key.clone());
            vcx.run_until_parked();
        }
        win.read_with(&vcx, |ws, cx| {
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
            assert!(ws.token_input.read(cx).is_empty());
            assert!(ws.rename_input.read(cx).is_empty());
        })
        .expect("aux inputs ignored image paste");

        // Standalone ComposerInput verifies callback payload and masked guard.
        type PastedLog = Rc<RefCell<Vec<(&'static str, Vec<u8>)>>>;
        let got: PastedLog = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&got);
        let inp_win = cx.add_window(|w, cx| {
            w.activate_window();
            let mut input = ComposerInput::new("", false, cx);
            input.set_on_paste_image(move |m, b, _| sink.borrow_mut().push((m, b)));
            w.focus(&input.focus_handle(cx), cx);
            input
        });
        let mut ivcx = VisualTestContext::from_window(inp_win.into(), cx);
        ivcx.run_until_parked();
        ivcx.write_to_clipboard(ClipboardItem::from(Image::from_bytes(
            ImageFormat::Png,
            png.clone(),
        )));
        ivcx.dispatch_keystroke(inp_win.into(), paste_key.clone());
        ivcx.run_until_parked();
        assert_eq!(*got.borrow(), vec![("image/png", png.clone())]);

        inp_win
            .update(&mut ivcx, |i, _, _| i.set_masked(true))
            .expect("mask input");
        ivcx.write_to_clipboard(ClipboardItem::from(Image::from_bytes(
            ImageFormat::Png,
            png,
        )));
        ivcx.dispatch_keystroke(inp_win.into(), paste_key);
        ivcx.run_until_parked();
        assert_eq!(
            got.borrow().len(),
            1,
            "masked input must ignore image paste"
        );
    }

    #[gpui::test]
    fn finish_stage_live_items_ignores_stale_epoch_and_non_connected_modes(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::mpsc;
        use std::time::Duration;
        use wings_protocol::core::Attachment;

        install_test_guards();
        let (wire_tx, mut wire_rx) = tokio::sync::mpsc::unbounded_channel();
        let (done_tx, done_rx) = mpsc::channel();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            let mut client = Client::new(wire_tx);
            client.phase = Phase::Online;
            client.tabs[0].chat.id = "sess-1".into();
            let vid = client.tabs[0].view_id;
            client.stage_files(
                vid,
                vec![Attachment::Bytes {
                    name: "clip.png".into(),
                    data: b"\x89PNG".to_vec(),
                }],
                move || {
                    let _ = done_tx.send(());
                },
            );
            cx.set_global(ProtocolClientGlobal(client));
        });
        done_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("reader finished");

        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        win.update(cx, |ws, _, cx| {
            let epoch = ws.live.connection_generation;
            super::finish_stage_live_items(ws, epoch.wrapping_add(1), cx);
            ws.connection_mode = ConnectionMode::Disconnected;
            super::finish_stage_live_items(ws, epoch, cx);
            ws.connection_mode = ConnectionMode::Fixture;
            super::finish_stage_live_items(ws, epoch, cx);
            assert!(ws.workspace.composer.attachments.is_empty());
            assert!(wire_rx.try_recv().is_err());

            ws.connection_mode = ConnectionMode::Connected;
            super::finish_stage_live_items(ws, epoch, cx);
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
            assert!(matches!(
                wire_rx.try_recv(),
                Ok(Command::Rpc { ref method, .. }) if method == "image.attach_bytes"
            ));
        })
        .expect("verify stale finish guard");
    }

    #[gpui::test]
    fn start_new_chat_navigates_to_chats_from_settings(cx: &mut gpui::TestAppContext) {
        use wings_shell::model::NavDestination;
        install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let win = fixture_window(cx, RuntimeOptions::default());
        win.update(cx, |ws, w, cx| {
            ws.shell.active_nav = NavDestination::Settings;
            ws.start_new_chat(w, cx);
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            assert!(ws.shell.show_tab_bar);
        })
        .expect("fixture start_new_chat");

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(Client::new(tx))));
        let lwin = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Disconnected,
                RuntimeOptions::default(),
                cx,
            )
        });
        lwin.update(cx, |ws, w, cx| {
            ws.shell.active_nav = NavDestination::Settings;
            ws.start_new_chat(w, cx);
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
            assert_eq!(
                ws.shell.toasts.last().map(|t| t.title.as_str()),
                Some("Connect to a Hermes server first")
            );
            ws.connection_mode = ConnectionMode::Connected;
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Online);
            ws.start_new_chat(w, cx);
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .expect("live start_new_chat");
    }

    #[gpui::test]
    fn menu_actions_are_gated_while_rename_or_delete_modal_is_open(cx: &mut gpui::TestAppContext) {
        use crate::bootstrap::{
            NewChat, OpenSettings, ToggleCommandPalette, ToggleOverview, ToggleSidebar,
            install_app_menus,
        };
        use crate::delete_modal::DeleteSessionState;
        use crate::rename_modal::RenameSessionState;
        use wings_shell::model::NavDestination;

        install_test_guards();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            install_app_menus(cx);
        });
        let win = fixture_window(cx, RuntimeOptions::default());
        let snap = |cx: &gpui::TestAppContext| {
            win.read_with(cx, |ws, _| {
                (
                    ws.shell.active_nav,
                    ws.shell.tabs.len(),
                    ws.shell.command_palette_open,
                    ws.shell.sidebar_open,
                    ws.shell.overview_open,
                )
            })
            .unwrap()
        };
        let dispatch_all = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| {
                cx.dispatch_action(&OpenSettings);
                cx.dispatch_action(&NewChat);
                cx.dispatch_action(&ToggleCommandPalette);
                cx.dispatch_action(&ToggleSidebar);
                cx.dispatch_action(&ToggleOverview);
            });
            cx.run_until_parked();
        };

        for is_rename in [true, false] {
            win.update(cx, |ws, w, _| {
                w.activate_window();
                ws.rename = is_rename.then(|| RenameSessionState::new("s-1".into(), "A".into()));
                ws.delete = (!is_rename).then(|| DeleteSessionState::new("s-1".into(), "A".into()));
            })
            .unwrap();
            let before = snap(cx);
            dispatch_all(cx);
            assert_eq!(snap(cx), before, "blocked when is_rename={is_rename}");
        }

        win.update(cx, |ws, w, _| {
            w.activate_window();
            (ws.rename, ws.delete) = (None, None);
        })
        .unwrap();
        let before = snap(cx);
        cx.update(|cx| cx.dispatch_action(&OpenSettings));
        cx.run_until_parked();
        assert_eq!(snap(cx).0, NavDestination::Settings);
        assert_ne!(snap(cx).0, before.0);
    }

    #[gpui::test]
    fn connect_connection_clears_composer_draft_and_local_attach_clears_busy_without_rt(
        cx: &mut gpui::TestAppContext,
    ) {
        use wings_protocol::local_attach::State as AttachState;

        install_test_guards();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(ProtocolClientGlobal(Client::new(tx)));
        });
        for mode in [ConnectionMode::Fixture, ConnectionMode::Disconnected] {
            let win = cx.add_window(|_, cx| {
                let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
                loaded.create_new_chat(None);
                WingsWorkspace::from_loaded(loaded, mode, RuntimeOptions::default(), cx)
            });
            win.update(cx, |ws, w, cx| {
                ws.workspace.composer.text = "stale offline draft".into();
                ws.composer_input
                    .update(cx, |i, cx| i.set_text("stale offline draft", cx));
                let conn = wings_protocol::api::Connection {
                    url: "http://127.0.0.1:18643".into(),
                    ..Default::default()
                };
                ws.connect_connection(conn, w, cx);
                assert!(ws.workspace.composer.text.is_empty(), "mode={mode:?}");
                assert!(
                    ws.composer_input.read(cx).text().is_empty(),
                    "mode={mode:?}"
                );
            })
            .expect("connect_connection clears draft");
        }

        let mut live = crate::live_client::LiveState {
            connect_busy: true,
            ..Default::default()
        };
        let err = live
            .take_local_attach::<()>("127.0.0.1:18643", "tok-123".into(), None)
            .err()
            .expect("missing runtime must fail");
        assert_eq!(
            err,
            Some("Background runtime unavailable for local attach.")
        );
        assert!(!live.connect_busy);
        assert_eq!(live.local_setup.state(), AttachState::Cancelled);
        assert!(
            live.take_local_attach("127.0.0.1:18643", "tok-123".into(), Some(()))
                .is_ok()
        );
        assert!(
            live.take_local_attach("127.0.0.1:18643", "bad token".into(), Some(()))
                .err()
                == Some(None)
        );
    }

    #[gpui::test]
    fn try_golden_preview_cancels_pending_connect_and_oauth(cx: &mut gpui::TestAppContext) {
        use crate::upstream::bridge_ops::{
            test_has_mcp_listener, test_lock_mcp, test_open_mcp_listener,
        };
        use crate::upstream::connection_store::PendingConnectionApply;
        use crate::upstream::{next_pending_apply_tag, with_pending_apply_tag};
        use std::path::PathBuf;
        use std::sync::atomic::Ordering::Acquire;

        install_test_guards();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(ProtocolClientGlobal(Client::new(tx)));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        let golden =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden-state.json");
        let missing =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/does-not-exist.json");
        let make_apply = |mode: &str| PendingConnectionApply {
            url: "https://gw.example.test".into(),
            mode: mode.into(),
            profile: "default".into(),
            ..Default::default()
        };
        win.update(cx, |ws, _, cx| {
            let _lk = test_lock_mcp();
            let conn = wings_protocol::api::Connection {
                url: "https://gw.example.test".into(),
                ..Default::default()
            };
            ws.secondary.upstream().set_connection(Some(conn));
            let oauth_stop = ws.secondary.upstream().begin_oauth_attempt();
            let mcp_id = test_open_mcp_listener();
            let stale_tag = next_pending_apply_tag();
            ws.secondary
                .upstream()
                .queue_connection_apply(make_apply("remote"));

            // Missing or unreadable fixture leaves pending connect and OAuth untouched.
            ws.try_golden_preview_at(None, cx);
            ws.try_golden_preview_at(Some(&missing), cx);
            assert_eq!(ws.connection_mode, ConnectionMode::Connected);
            assert!(!oauth_stop.load(Acquire));
            assert!(test_has_mcp_listener(&mcp_id));
            assert!(ws.secondary.upstream().is_connected());

            // Loading the golden fixture cancels pending apply, OAuth, and MCP listener.
            ws.try_golden_preview_at(Some(&golden), cx);
            let up = ws.secondary.upstream();
            assert_eq!(ws.connection_mode, ConnectionMode::Fixture);
            assert!(!up.is_connected());
            assert!(oauth_stop.load(Acquire));
            assert!(!test_has_mcp_listener(&mcp_id));
            assert!(up.take_pending_connection_apply().is_none());
            with_pending_apply_tag(stale_tag, || {
                up.queue_connection_apply(make_apply("remote"));
            });
            assert!(up.take_pending_connection_apply().is_none());
        })
        .expect("try_golden_preview cancels pending connect");
    }
}
