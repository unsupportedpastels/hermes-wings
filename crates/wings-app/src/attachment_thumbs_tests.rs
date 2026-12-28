use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{
    BorrowAppContext, ClipboardItem, Focusable, Image, ImageFormat, Keystroke, RenderImage,
    TestAppContext, VisualTestContext,
};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::attachments::{
    THUMB_MAX_SIDE_PX, attachment_preview, clear_attachment_preview, decode_attachment_preview,
};
use wings_composer::model::ComposerAction;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase, Session, Tab};
use wings_transcript::model::TranscriptAction;
use wings_ui::image_memory::{decoded_bytes, solid_1x1_color};

use super::{
    live_chip_id, pending_decode_count, schedule_fixture_bytes, schedule_fixture_path,
    sync_live_previews,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::paste_image::stage_pasted_image;
use crate::{RuntimeOptions, install_test_guards};

static SEQ: AtomicUsize = AtomicUsize::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-thumbs-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for part in parts {
        for &b in *part {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
    }
    !crc
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut pos = 0;
    while pos < raw.len() || (raw.is_empty() && pos == 0) {
        let end = (pos + 65_535).min(raw.len());
        let is_last = u8::from(end == raw.len());
        let len = (end - pos) as u16;
        out.push(is_last);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw.is_empty() {
            break;
        }
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in raw {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

/// Builds a valid RGBA PNG filled with `rgba`, optionally including ancillary metadata chunks.
fn make_png(w: u32, h: u32, rgba: [u8; 4], extra_chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    push_chunk(&mut out, b"IHDR", &ihdr);
    for (kind, data) in extra_chunks {
        push_chunk(&mut out, kind, data);
    }
    let row_bytes = 1 + (w as usize) * 4;
    let mut row = Vec::with_capacity(row_bytes);
    row.push(0); // filter None
    for _ in 0..w {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row_bytes * (h as usize));
    for _ in 0..h {
        raw.extend_from_slice(&row);
    }
    push_chunk(&mut out, b"IDAT", &zlib_stored(&raw));
    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// Builds a PNG header declaring `w x h` with valid CRCs (used for oversized/40 MP bomb tests).
fn make_png_header(w: u32, h: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &zlib_stored(&[0]));
    push_chunk(&mut out, b"IEND", &[]);
    out
}

fn bgra_of(img: &Arc<RenderImage>) -> [u8; 4] {
    let c = solid_1x1_color(img).expect("1x1 solid");
    let u = |v: f32| (v * 255.0).round() as u8;
    [u(c.r), u(c.g), u(c.b), u(c.a)]
}

fn setup_live(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<WingsWorkspace>,
    VisualTestContext,
    tokio::sync::mpsc::UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://gw.example.test".into(),
            token: ["t", "o", "k"].join("-"),
            oauth: false,
            profile: "default".into(),
        });
        client.event(Event::Connecting("d".into()));
        client.event(Event::Connected);
        client.phase = Phase::Online;
        (client.tabs[0].chat.id, client.tabs[0].chat.stored) = ("s1".into(), "s1".into());
        client.sessions.push(Session {
            id: "s1".into(),
            title: "One".into(),
            detail: String::new(),
            busy: false,
            active_at: 0.0,
        });
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("https://gw.example.test".into()));
        loaded.active_session_id = Some("s1".into());
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx.global::<Pcg>().0.tabs[0].view_id;
        ws.live.last_timeline_rev = Some((vid, 1, 1));
    })
    .unwrap();
    (win, vcx, rx)
}

fn wait_staged_and_decode(
    win: gpui::WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    expected: usize,
) {
    wait_for_stage(win, vcx, |_| ());
    let count = win.read_with(vcx, |ws, _| ws.workspace.composer.attachments.len());
    assert_eq!(count.unwrap(), expected);
    vcx.run_until_parked();
}

// The reader is an OS thread. Polling its files can see the bytes before it wakes
// GPUI. Wait for the real foreground completion instead, sampling any pre-decode
// state inside the notification, before the executor can run the queued decode.
fn wait_for_stage<R: 'static>(
    win: gpui::WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    inspect: impl FnOnce(&mut gpui::App) -> R + 'static,
) -> R {
    let workspace = win.entity(&*vcx).unwrap();
    let (tx, staged) = async_channel::bounded(1);
    let mut inspect = Some(inspect);
    let reading = |cx: &gpui::App| cx.global::<Pcg>().0.tabs.iter().any(|t| t.files.reading());
    let watch = vcx.cx.update(|cx| {
        assert!(reading(cx), "expected an attachment read");
        cx.observe(&workspace, move |_, cx| {
            if !reading(cx)
                && let Some(inspect) = inspect.take()
            {
                tx.try_send(inspect(cx)).unwrap();
            }
        })
    });
    vcx.background_executor.allow_parking();
    let result = vcx.foreground_executor.block_test(staged.recv()).unwrap();
    vcx.background_executor.forbid_parking();
    drop(watch);
    result
}

#[gpui::test]
fn remove_first_of_three_preserves_remaining_thumbnails_and_frees_removed(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = setup_live(cx);
    let red = make_png(1, 1, [220, 20, 20, 255], &[]);
    let green = make_png(1, 1, [20, 200, 20, 255], &[]);
    let blue = make_png(1, 1, [20, 40, 230, 255], &[]);

    for (n, bytes) in [(1, red), (2, green), (3, blue)] {
        win.update(&mut vcx, |ws, _, cx| {
            stage_pasted_image(ws, "image/png", bytes, cx);
        })
        .unwrap();
        wait_staged_and_decode(win, &mut vcx, n);
    }

    let ids: Vec<String> = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .composer
                .attachments
                .iter()
                .map(|c| c.id.clone())
                .collect()
        })
        .unwrap();
    assert_eq!(ids.len(), 3);
    assert_eq!(
        bgra_of(&attachment_preview(&ids[0]).unwrap()),
        [220, 20, 20, 255]
    );
    assert_eq!(
        bgra_of(&attachment_preview(&ids[1]).unwrap()),
        [20, 200, 20, 255]
    );
    assert_eq!(
        bgra_of(&attachment_preview(&ids[2]).unwrap()),
        [20, 40, 230, 255]
    );

    // Remove the first chip: remaining chips keep their own IDs and exact colors.
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::RemoveAttachment(ids[0].clone()), cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&ids[0]).is_none());
    assert_eq!(
        bgra_of(&attachment_preview(&ids[1]).unwrap()),
        [20, 200, 20, 255]
    );
    assert_eq!(
        bgra_of(&attachment_preview(&ids[2]).unwrap()),
        [20, 40, 230, 255]
    );

    // Clean up remaining chips and verify previews are freed.
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::RemoveAttachment(ids[1].clone()), cx);
        ws.handle_composer_action(ComposerAction::RemoveAttachment(ids[2].clone()), cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&ids[1]).is_none());
    assert!(attachment_preview(&ids[2]).is_none());
}

#[gpui::test]
fn duplicate_paste_shares_one_arc_until_both_removed(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = setup_live(cx);
    let pic = make_png(4, 4, [10, 120, 240, 255], &[]);
    win.update(&mut vcx, |ws, _, cx| {
        stage_pasted_image(ws, "image/png", pic.clone(), cx);
    })
    .unwrap();
    wait_staged_and_decode(win, &mut vcx, 1);
    win.update(&mut vcx, |ws, _, cx| {
        stage_pasted_image(ws, "image/png", pic, cx);
    })
    .unwrap();
    wait_staged_and_decode(win, &mut vcx, 2);

    let (id1, id2) = win
        .read_with(&vcx, |ws, _| {
            let a = &ws.workspace.composer.attachments;
            (a[0].id.clone(), a[1].id.clone())
        })
        .unwrap();
    assert_ne!(id1, id2);
    let p1 = attachment_preview(&id1).expect("first preview");
    let p2 = attachment_preview(&id2).expect("second preview");
    assert!(Arc::ptr_eq(&p1, &p2));
    drop((p1, p2));

    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::RemoveAttachment(id1.clone()), cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&id1).is_none());
    assert!(attachment_preview(&id2).is_some());

    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::RemoveAttachment(id2.clone()), cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&id2).is_none());
}

#[gpui::test]
fn two_chats_and_two_windows_keep_distinct_thumbnails_and_no_extra_rpc(cx: &mut TestAppContext) {
    let (w1, mut vcx1, mut rx) = setup_live(cx);
    while rx.try_recv().is_ok() {}

    // Create a second tab on a remote agent profile and open a second window bound to it.
    let (v1, v2) = cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let v1 = g.0.tabs[0].view_id;
            let mut tab2 = Tab::new(v1 + 100);
            tab2.profile = "remote-agent".into();
            (tab2.chat.id, tab2.chat.stored) = ("s2".into(), "s2".into());
            g.0.tabs.push(tab2);
            (v1, v1 + 100)
        })
    });
    let w2 = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("https://gw.example.test".into()));
        loaded.active_profile = "remote-agent".into();
        loaded.active_session_id = Some("s2".into());
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx2 = VisualTestContext::from_window(w2.into(), cx);
    w2.update(&mut vcx2, |ws, _, _| {
        ws.live.last_timeline_rev = Some((v2, 1, 1));
    })
    .unwrap();
    vcx2.run_until_parked();
    while rx.try_recv().is_ok() {}

    let red = make_png(1, 1, [200, 10, 10, 255], &[]);
    let cyan = make_png(1, 1, [10, 210, 210, 255], &[]);
    w1.update(&mut vcx1, |ws, _, cx| {
        stage_pasted_image(ws, "image/png", red, cx);
    })
    .unwrap();
    wait_staged_and_decode(w1, &mut vcx1, 1);

    w2.update(&mut vcx2, |ws, _, cx| {
        stage_pasted_image(ws, "image/png", cyan, cx);
    })
    .unwrap();
    wait_staged_and_decode(w2, &mut vcx2, 1);

    let id1 = w1
        .read_with(&vcx1, |ws, _| {
            ws.workspace.composer.attachments[0].id.clone()
        })
        .unwrap();
    let id2 = w2
        .read_with(&vcx2, |ws, _| {
            ws.workspace.composer.attachments[0].id.clone()
        })
        .unwrap();
    assert_ne!(id1, id2);
    assert_eq!(
        bgra_of(&attachment_preview(&id1).unwrap()),
        [200, 10, 10, 255]
    );
    assert_eq!(
        bgra_of(&attachment_preview(&id2).unwrap()),
        [10, 210, 210, 255]
    );

    // Switching w1 to v2 and back to v1 keeps each chat's own thumbnail.
    w1.update(&mut vcx1, |ws, _, cx| {
        ws.live_draft = None;
        ws.live.last_timeline_rev = Some((v2, 1, 1));
        ws.sync_live_attachments(cx);
        assert_eq!(ws.workspace.composer.attachments[0].id, id2);
        ws.live_draft = None;
        ws.live.last_timeline_rev = Some((v1, 1, 1));
        ws.sync_live_attachments(cx);
        assert_eq!(ws.workspace.composer.attachments[0].id, id1);
    })
    .unwrap();

    // Removing w1's chip does not drop w2's thumbnail.
    w1.update(&mut vcx1, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::RemoveAttachment(id1.clone()), cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&id1).is_none());
    assert_eq!(
        bgra_of(&attachment_preview(&id2).unwrap()),
        [10, 210, 210, 255]
    );

    // No extra RPCs were sent to read/fetch thumbnails (only pre-uploads and initial session control).
    let mut preuploads = 0usize;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            if method == "image.attach_bytes" {
                preuploads += 1;
            } else {
                assert!(
                    !method.starts_with("image.")
                        && !method.starts_with("file.")
                        && !method.starts_with("media.")
                        && !method.starts_with("fs."),
                    "unexpected attachment/media rpc {method}"
                );
            }
        }
    }
    assert!(
        preuploads <= 2,
        "expected at most 2 pre-uploads, got {preuploads}"
    );

    w2.update(&mut vcx2, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::RemoveAttachment(id2.clone()), cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&id2).is_none());
}

#[gpui::test]
fn unsupported_corrupt_40mp_and_off_thread_large_png_behave_safely(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = setup_live(cx);
    let dir = temp_dir("formats");
    let heic = dir.join("photo.heic");
    let tiff = dir.join("scan.tiff");
    let bmp = dir.join("icon.bmp");
    let svg = dir.join("vec.svg");
    let broken = dir.join("broken.png");
    let forty_mp = dir.join("huge.png");
    let valid_big = dir.join("large.png");
    std::fs::write(&heic, b"ftypheic").unwrap();
    std::fs::write(&tiff, b"II*\0").unwrap();
    std::fs::write(&bmp, b"BM\0\0\0\0").unwrap();
    std::fs::write(&svg, b"<svg/>").unwrap();
    // Valid 8-byte PNG sig + valid 1x1 IHDR, truncated IDAT -> decodes to None.
    std::fs::write(
        &broken,
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89",
    )
    .unwrap();
    // 8000x5000 = 40 MP (160 MiB RGBA > 64 MiB single-frame decode cap).
    std::fs::write(&forty_mp, make_png_header(8_000, 5_000)).unwrap();
    std::fs::write(&valid_big, make_png(256, 256, [30, 160, 90, 255], &[])).unwrap();

    let paths = vec![heic, tiff, bmp, svg, broken, forty_mp];
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx.global::<Pcg>().0.tabs[0].view_id;
        ws.stage_live_attachments(vid, paths, cx);
    })
    .unwrap();
    wait_staged_and_decode(win, &mut vcx, 6);

    win.update(&mut vcx, |ws, _, cx| {
        assert!(
            ws.shell.toasts.is_empty(),
            "no error toast on icon fallback"
        );
        for chip in &ws.workspace.composer.attachments {
            assert!(attachment_preview(&chip.id).is_none(), "{}", chip.label);
        }
        // Re-syncing does not re-queue rejected/broken items.
        assert_eq!(pending_decode_count(cx), 0);
        ws.sync_live_attachments(cx);
        assert_eq!(pending_decode_count(cx), 0);
    })
    .unwrap();

    // Stage a valid 256x256 PNG and prove decode is deferred off the main thread.
    let before = cx.update(|cx| cx.global::<Pcg>().0.tabs[0].files.items().len());
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx.global::<Pcg>().0.tabs[0].view_id;
        ws.stage_live_attachments(vid, vec![valid_big], cx);
    })
    .unwrap();
    let big_id = wait_for_stage(win, &mut vcx, move |cx| {
        let tab = &cx.global::<Pcg>().0.tabs[0];
        assert_eq!(tab.files.items().len(), before + 1);
        let big_id = live_chip_id(tab.files.items()[before].id());
        sync_live_previews(Some(tab.view_id), cx);
        assert!(
            attachment_preview(&big_id).is_none(),
            "decode must not run synchronously on the main thread"
        );
        assert_eq!(pending_decode_count(cx), 1);
        big_id
    });
    vcx.run_until_parked();
    let thumb = attachment_preview(&big_id).expect("decoded thumbnail");
    assert_eq!(
        (
            i32::from(thumb.size(0).width),
            i32::from(thumb.size(0).height)
        ),
        (THUMB_MAX_SIDE_PX as i32, THUMB_MAX_SIDE_PX as i32)
    );
    assert_eq!(
        decoded_bytes(&thumb),
        THUMB_MAX_SIDE_PX * THUMB_MAX_SIDE_PX * 4
    );

    // Clicking the staged image chip opens the lightbox with its label.
    win.update(&mut vcx, |ws, window, cx| {
        ws.sync_live_attachments(cx);
        ws.handle_composer_action_in(
            ComposerAction::PreviewAttachment(big_id.clone()),
            window,
            cx,
        );
        let open = ws.image_lightbox.open.as_ref().expect("lightbox open");
        assert_eq!(open.label, "large.png");
    })
    .unwrap();

    clear_attachment_preview(&big_id);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn restart_draft_and_edit_prompt_and_fixture_paths_decode_thumbnails(cx: &mut TestAppContext) {
    let dir = temp_dir("draft");
    let pic_path = dir.join("saved.png");
    let iccp_payload = [b"sRGB\0\0".as_slice(), &zlib_stored(&[0; 16])].concat();
    let icc_png = make_png(
        696,
        122,
        [240, 180, 40, 255],
        &[
            (b"iCCP", &iccp_payload),
            (b"eXIf", b"MM\0*\0\0\0\x08"),
            (b"pHYs", &[0, 0, 0x16, 0x25, 0, 0, 0x16, 0x25, 1]),
            (b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x/>"),
            (b"iDOT", &[0; 28]),
        ],
    );
    std::fs::write(&pic_path, &icc_png).unwrap();

    // Direct decode of 696x122 RGBA with ICC/EXIF/XMP/iDOT yields 122x122 cover crop (58 KiB).
    let decoded = decode_attachment_preview(ImageFormat::Png, &icc_png).expect("icc png decodes");
    assert_eq!(
        (
            i32::from(decoded.size(0).width),
            i32::from(decoded.size(0).height)
        ),
        (122, 122)
    );
    assert_eq!(decoded_bytes(&decoded), 122 * 122 * 4);
    drop(decoded);

    // Save a draft with the image file on a new (unstored) chat and restore it into a fresh client.
    let (win, mut vcx, _rx) = setup_live(cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let t = &mut g.0.tabs[0];
            (t.chat.id, t.chat.stored) = (String::new(), String::new());
            t.draft = "restored draft".into();
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx.global::<Pcg>().0.tabs[0].view_id;
        ws.stage_live_attachments(vid, vec![pic_path.clone()], cx);
    })
    .unwrap();
    wait_staged_and_decode(win, &mut vcx, 1);
    let old_id = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.composer.attachments[0].id.clone()
        })
        .unwrap();
    assert!(attachment_preview(&old_id).is_some());
    let saved = cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.give_draft_keys());
        cx.global::<Pcg>().0.unsent()
    });
    assert!(!saved.is_empty());

    // Simulate restart: new Client loads saved messages and unstows onto a tab.
    let (tx2, _rx2) = unbounded_channel();
    cx.update(|cx| {
        let mut client = Client::new(tx2);
        client.connect(Connection {
            url: "https://gw.example.test".into(),
            token: ["t", "o", "k"].join("-"),
            oauth: false,
            profile: "default".into(),
        });
        client.event(Event::Connecting("d".into()));
        client.event(Event::Connected);
        client.phase = Phase::Online;
        let loaded = saved.into_iter().map(|m| m.load()).collect();
        client.load_unsent(loaded, |_, _| None);
        assert!(client.open_stowed_chats());
        cx.set_global(Pcg(client));
    });
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx
            .global::<Pcg>()
            .0
            .tabs
            .iter()
            .find(|t| !t.files.items().is_empty())
            .map(|t| t.view_id)
            .expect("restored tab with attachment");
        ws.live.last_timeline_rev = Some((vid, 1, 1));
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(attachment_preview(&old_id).is_none());
    let rid = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.composer.attachments[0].id.clone()
        })
        .unwrap();
    assert_eq!(
        attachment_preview(&rid).map(|i| i32::from(i.size(0).width)),
        Some(122)
    );
    clear_attachment_preview(&rid);

    // Inline prompt edit thumbnail + cleanup on CancelEdit.
    let tiny = make_png(2, 2, [15, 25, 35, 255], &[]);
    let os = cx.update(|cx| cx.platform_info().os);
    let paste_key = Keystroke::parse_with_os("secondary-v", os).expect("paste key");
    win.update(&mut vcx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.selected = 0;
            g.0.tabs[0].chat = wings_protocol::core::Chat::snapshot(&json!({
                "session_id": "edit-s",
                "stored_session_id": "edit-s",
                "messages": [{"role": "user", "text": "hello", "row_id": 1}]
            }));
        });
        ws.live.last_timeline_rev = None;
        ws.project_client_now(cx);
        let msg_id = ws.workspace.transcript.messages[0].id.clone();
        ws.handle_transcript_action_in(TranscriptAction::EditMessage(msg_id), window, cx);
        crate::prompt_glue::sync(ws, window, cx);
        window.activate_window();
        window.focus(&ws.prompts.input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.write_to_clipboard(ClipboardItem::from(Image::from_bytes(
        ImageFormat::Png,
        tiny.clone(),
    )));
    vcx.dispatch_keystroke(win.into(), paste_key);
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        let slot = crate::prompt_glue::slot(ws).expect("edit slot");
        assert_eq!(slot.added.len(), 1);
        assert!(slot.added_previews[0].is_some());
        ws.handle_transcript_action(TranscriptAction::CancelEdit, cx);
        assert!(crate::prompt_glue::slot(ws).is_none());
    })
    .unwrap();

    // Fixture-mode bytes & path helpers decode off-thread.
    let fwin = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut fvcx = VisualTestContext::from_window(fwin.into(), cx);
    fwin.update(&mut fvcx, |ws, _, cx| {
        stage_pasted_image(ws, "image/png", tiny, cx);
        let id = ws.workspace.composer.attachments[0].id.clone();
        schedule_fixture_bytes(id.clone(), "image/png", vec![], cx.weak_entity(), cx);
        schedule_fixture_path(id, pic_path, cx.weak_entity(), cx);
    })
    .unwrap();
    fvcx.run_until_parked();
    fwin.update(&mut fvcx, |ws, _, cx| {
        let id = ws.workspace.composer.attachments[0].id.clone();
        let thumb = attachment_preview(&id).expect("fixture path preview");
        assert_eq!(i32::from(thumb.size(0).width), 122);
        ws.handle_composer_action(ComposerAction::RemoveAttachment(id.clone()), cx);
        assert!(attachment_preview(&id).is_none());
    })
    .unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn failed_send_restores_thumbnail(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup_live(cx);
    let pic = make_png(1, 1, [90, 45, 200, 255], &[]);
    while rx.try_recv().is_ok() {}
    win.update(&mut vcx, |ws, _, cx| {
        stage_pasted_image(ws, "image/png", pic, cx);
    })
    .unwrap();
    wait_staged_and_decode(win, &mut vcx, 1);
    let chip_id = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.composer.attachments[0].id.clone()
        })
        .unwrap();
    assert_eq!(
        bgra_of(&attachment_preview(&chip_id).unwrap()),
        [90, 45, 200, 255]
    );

    let mut pre_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "image.attach_bytes"
        {
            pre_id = Some(id);
        }
    }
    let pre_id = pre_id.expect("pre-upload rpc");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: pre_id,
                result: Ok(
                    json!({"attached": true, "path": "/srv/staged.png", "mime": "image/png"}),
                ),
            });
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.text = "try send".into();
        ws.submit_composer_draft(cx);
        ws.sync_live_attachments(cx);
    })
    .unwrap();
    assert!(attachment_preview(&chip_id).is_none());

    let mut submit_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "prompt.submit"
        {
            submit_id = Some(id);
        }
    }
    let submit_id = submit_id.expect("prompt.submit rpc");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: submit_id,
                result: Err("session busy".into()),
            });
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.sync_live_attachments(cx);
        assert_eq!(ws.workspace.composer.attachments[0].id, chip_id);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(
        bgra_of(&attachment_preview(&chip_id).unwrap()),
        [90, 45, 200, 255]
    );

    clear_attachment_preview(&chip_id);
}
