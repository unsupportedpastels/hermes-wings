use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    Image, ImageFormat, Modifiers, MouseButton, PinchEvent, ScrollDelta, ScrollEvent, ScrollSource,
    TestAppContext, TouchPhase, VisualTestContext, WindowHandle, point, px, size,
};
use wings_i18n::generated::strings;
use wings_shell::model::ToastTone;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, MessageAttachment, MessageRole, ToolCallItem,
    TranscriptAction, TranscriptMessage,
};
use wings_ui::image_memory::decoded_bytes;

use super::controls::{
    self, BUTTON_STEP, DownloadState, MAX_LIGHTBOX_DECODED_BYTES, MAX_SCALE, MIN_SCALE,
    ScrollOutcome, WHEEL_STEP, empty_svg_renderer,
};
use super::{apply_download_outcome, close, open_draft, try_open};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::image_context_menu::save_with_receiver_for_test;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

const PNG_1X1: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

static SEQ: AtomicUsize = AtomicUsize::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-lb-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

pub(super) fn png_img(bytes: impl Into<Arc<[u8]>>) -> AttachmentImage {
    AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: bytes.into(),
    }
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

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

/// Builds a valid solid 1-bit grayscale PNG using uncompressed zlib stored blocks.
pub(super) fn make_gray1_png(w: u32, h: u32, byte_fill: u8) -> Vec<u8> {
    let row_bytes = (w as usize).div_ceil(8);
    let mut raw = Vec::with_capacity((1 + row_bytes) * h as usize);
    for _ in 0..h {
        raw.push(0);
        raw.resize(raw.len() + row_bytes, byte_fill);
    }
    let mut zlib = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let last = u8::from(i + 1 == chunks.len());
        let len = chunk.len() as u16;
        zlib.push(last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[1, 0, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

pub(super) fn open_ws(
    cx: &mut TestAppContext,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    base.create_new_chat(None);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1200.0), px(800.0)));
    (win, vcx)
}

fn wait_for(
    win: &WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    label: &str,
    mut pred: impl FnMut(&WingsWorkspace) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        vcx.run_until_parked();
        if win.read_with(vcx, |ws, _| pred(ws)).unwrap() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {label}");
}

fn assert_scale(win: &WindowHandle<WingsWorkspace>, vcx: &VisualTestContext, expected: f32) {
    let got = win
        .read_with(vcx, |ws, _| ws.image_lightbox.view.scale)
        .unwrap();
    assert!(
        (got - expected).abs() < 1e-4,
        "expected scale {expected}, got {got}"
    );
}

fn click_sel(vcx: &mut VisualTestContext, sel: &'static str) {
    let bounds = vcx
        .debug_bounds(sel)
        .unwrap_or_else(|| panic!("missing {sel}"));
    vcx.simulate_click(bounds.center(), Modifiers::none());
    vcx.run_until_parked();
}

fn start_gated_save(
    win: &WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
) -> (
    u64,
    tokio::sync::oneshot::Sender<Result<Option<PathBuf>, String>>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let dl_gen = win
        .update(vcx, |ws, w, cx| {
            ws.image_lightbox.download_gen += 1;
            let g = ws.image_lightbox.download_gen;
            ws.image_lightbox.download = DownloadState::Saving {
                target: "dl-1".into(),
            };
            save_with_receiver_for_test(
                ws,
                Arc::from(PNG_1X1),
                "out",
                rx,
                Box::new(move |ws, outcome, cx| {
                    apply_download_outcome(ws, g, outcome, cx);
                }),
                w,
                cx,
            );
            cx.notify();
            g
        })
        .unwrap();
    (dl_gen, tx)
}

#[gpui::test]
fn lightbox_zoom_pan_gallery_and_draft_isolation(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx);
    let small_png = make_gray1_png(200, 120, 0xaa);
    let second_png = make_gray1_png(160, 160, 0x55);

    // Closed viewer does zero work across repeated redraws.
    let gen_closed = win
        .read_with(&vcx, |ws, _| ws.image_lightbox.decode_gen)
        .unwrap();
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.image_lightbox.decode_gen,
            ws.image_lightbox.pending_decode_side,
            ws.image_lightbox.gallery.len(),
        ))
        .unwrap(),
        (gen_closed, None, 0)
    );
    assert!(vcx.debug_bounds("portal-image-lightbox-toolbar").is_none());

    win.update(&mut vcx, |ws, w, cx| {
        let tx = &mut ws.workspace.transcript;
        tx.attachment_images
            .insert("img-1".into(), png_img(small_png.clone()));
        tx.attachment_images
            .insert("tool-2".into(), png_img(second_png));
        tx.attachment_images
            .insert("img-3".into(), png_img(PNG_1X1));
        tx.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::User,
            attachments: vec![
                MessageAttachment {
                    id: "img-1".into(),
                    label: "first.png".into(),
                    badge: Some("PNG".into()),
                    is_image: true,
                },
                MessageAttachment {
                    id: "img-1".into(),
                    label: "first-dup.png".into(),
                    badge: Some("PNG".into()),
                    is_image: true,
                },
            ],
            ..Default::default()
        });
        tx.messages.push(TranscriptMessage {
            id: "m2".into(),
            role: MessageRole::Assistant,
            tool_calls: vec![ToolCallItem {
                id: "tc1".into(),
                image_attachment_id: Some("tool-2".into()),
                ..Default::default()
            }],
            attachments: vec![MessageAttachment {
                id: "img-3".into(),
                label: "third.png".into(),
                badge: None,
                is_image: true,
            }],
            ..Default::default()
        });
        ws.handle_transcript_action_in(TranscriptAction::OpenAttachment("img-1".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();

    for sel in [
        "portal-image-lightbox-zoom-in",
        "portal-image-lightbox-zoom-out",
        "portal-image-lightbox-zoom-reset",
        "portal-image-lightbox-prev",
        "portal-image-lightbox-next",
        "portal-image-lightbox-download",
    ] {
        assert!(vcx.debug_bounds(sel).is_some(), "missing {sel}");
    }

    // 1. Zoom buttons, centering, reset, and keys.
    let before_w = vcx
        .debug_bounds("portal-image-lightbox-img")
        .expect("img")
        .size
        .width;
    click_sel(&mut vcx, "portal-image-lightbox-zoom-in");
    assert_scale(&win, &vcx, BUTTON_STEP);
    assert!(
        vcx.debug_bounds("portal-image-lightbox-img")
            .expect("img")
            .size
            .width
            > before_w
    );
    click_sel(&mut vcx, "portal-image-lightbox-zoom-out");
    assert_scale(&win, &vcx, 1.0);

    // Keys: `=` zooms in, `-` zooms out, `0` resets.
    vcx.simulate_keystrokes("=");
    vcx.run_until_parked();
    assert_scale(&win, &vcx, BUTTON_STEP);
    vcx.simulate_keystrokes("-");
    vcx.simulate_keystrokes("-");
    vcx.run_until_parked();
    assert_scale(&win, &vcx, 1.0 / BUTTON_STEP);
    vcx.simulate_keystrokes("0");
    vcx.run_until_parked();
    assert_scale(&win, &vcx, 1.0);

    // 2. Scroll wheel up zooms in; smart-zoom (ctrl + zero delta) resets without window zoom.
    let stage = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("stage");
    vcx.simulate_event(ScrollEvent {
        position: stage.center(),
        delta: ScrollDelta::Lines(point(0.0, 1.0)),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    vcx.run_until_parked();
    assert_scale(&win, &vcx, WHEEL_STEP);
    let win_zoom_before = vcx.update(|_, cx| crate::bootstrap::window_zoom::current_level(cx));
    vcx.simulate_event(ScrollEvent {
        position: stage.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(0.0))),
        modifiers: Modifiers::control(),
        touch_phase: TouchPhase::Ended,
        source: ScrollSource::Pointer,
    });
    vcx.run_until_parked();
    assert_scale(&win, &vcx, 1.0);
    assert_eq!(
        vcx.update(|_, cx| crate::bootstrap::window_zoom::current_level(cx)),
        win_zoom_before
    );

    // 3. Pinch event zooms and drag pans; reset button clears both.
    let stage = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("stage");
    vcx.simulate_event(PinchEvent {
        position: stage.center(),
        delta: 0.5,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    vcx.run_until_parked();
    assert!(
        (win.read_with(&vcx, |ws, _| ws.image_lightbox.view.scale)
            .unwrap()
            - 1.5)
            .abs()
            < 1e-4
    );

    let start = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("stage")
        .center();
    let img_origin_before = vcx
        .debug_bounds("portal-image-lightbox-img")
        .expect("img")
        .origin;
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(start.x + px(40.0), start.y - px(25.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(start.x + px(40.0), start.y - px(25.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let (pan_x, pan_y, moved, dragging) = win
        .read_with(&vcx, |ws, _| {
            let v = &ws.image_lightbox.view;
            (v.pan_x, v.pan_y, v.moved, v.is_dragging())
        })
        .unwrap();
    assert!((pan_x - 40.0).abs() < 1e-2 && (pan_y + 25.0).abs() < 1e-2);
    assert!(moved && !dragging);
    let img_origin_after = vcx
        .debug_bounds("portal-image-lightbox-img")
        .expect("img")
        .origin;
    assert!(img_origin_after.x > img_origin_before.x);
    assert!(img_origin_after.y < img_origin_before.y);

    click_sel(&mut vcx, "portal-image-lightbox-zoom-reset");
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.image_lightbox.view.scale,
            ws.image_lightbox.view.pan_x,
            ws.image_lightbox.view.pan_y,
        ))
        .unwrap(),
        (1.0, 0.0, 0.0)
    );

    // 4. Gallery: deduplicated order ["img-1", "tool-2", "img-3"]; arrows clamped at ends;
    // stepping resets zoom/pan and releases the previous RenderImage.
    let first_watch = win
        .read_with(&vcx, |ws, _| {
            Arc::downgrade(
                ws.image_lightbox
                    .open
                    .as_ref()
                    .and_then(|i| i.rendered.as_ref())
                    .expect("first rendered"),
            )
        })
        .unwrap();
    vcx.simulate_keystrokes("left"); // already at index 0 -> stays on img-1
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws
            .image_lightbox
            .open
            .as_ref()
            .unwrap()
            .attachment_id
            .clone())
            .unwrap(),
        "img-1"
    );
    vcx.simulate_keystrokes("=");
    vcx.simulate_keystrokes("right"); // jumps past dup img-1 straight to tool-2
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.image_lightbox
                .open
                .as_ref()
                .unwrap()
                .attachment_id
                .clone(),
            ws.image_lightbox.gallery_index,
            ws.image_lightbox.view.scale,
        ))
        .unwrap(),
        ("tool-2".to_owned(), 1, 1.0)
    );
    assert!(
        first_watch.upgrade().is_none(),
        "previous gallery image must be released on step"
    );

    // Click next button -> img-3; right again stays clamped at img-3.
    let next = vcx
        .debug_bounds("portal-image-lightbox-next")
        .expect("next");
    vcx.simulate_click(next.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws
            .image_lightbox
            .open
            .as_ref()
            .unwrap()
            .attachment_id
            .clone())
            .unwrap(),
        "img-3"
    );
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.gallery_index)
            .unwrap(),
        2
    );

    // Horizontal swipe latch: one flick steps once even when a second wheel packet arrives.
    let mut swipe_view = controls::ZoomPanState::default();
    let t0 = Instant::now();
    let flick = ScrollEvent {
        position: point(px(100.0), px(100.0)),
        delta: ScrollDelta::Pixels(point(px(120.0), px(2.0))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    };
    assert_eq!(
        swipe_view.handle_scroll(&flick, (100.0, 100.0), t0),
        ScrollOutcome::Step(-1)
    );
    let mut after_step = swipe_view.reset_for_step();
    assert_eq!(
        after_step.handle_scroll(&flick, (100.0, 100.0), t0 + Duration::from_millis(20)),
        ScrollOutcome::None
    );
    assert_eq!(
        after_step.handle_scroll(&flick, (100.0, 100.0), t0 + Duration::from_millis(300)),
        ScrollOutcome::Step(-1)
    );

    // 5. While the image right-click menu is open, `=` and arrows do not mutate the lightbox,
    // and Escape closes the menu first before closing the lightbox.
    let stage = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("stage");
    vcx.simulate_mouse_down(stage.center(), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.menu.is_some())
            .unwrap()
    );
    vcx.simulate_keystrokes("=");
    vcx.simulate_keystrokes("left");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.image_lightbox.gallery_index,
            ws.image_lightbox.view.scale,
        ))
        .unwrap(),
        (2, 1.0)
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.menu.is_none()
            && ws.image_lightbox.open.is_some())
            .unwrap()
    );

    // 6. Composer open_draft opens with NO chat gallery (matching composer/attachments.tsx:249).
    win.update(&mut vcx, |ws, w, cx| {
        close(ws, Some(w), cx);
        open_draft(ws, "draft-0", "staged.png", png_img(small_png), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-image-lightbox-prev").is_none());
    assert!(vcx.debug_bounds("portal-image-lightbox-next").is_none());
    assert!(
        win.read_with(&vcx, |ws, _| {
            !ws.workspace
                .transcript
                .attachment_images
                .contains_key("draft-0")
                && ws
                    .image_lightbox
                    .open
                    .as_ref()
                    .and_then(|i| i.draft_bytes.as_ref())
                    .is_some()
        })
        .unwrap()
    );
}

#[gpui::test]
fn lightbox_large_image_memory_is_bounded_and_released(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx);
    vcx.simulate_scale_factor_change(1.0);
    let big_png = make_gray1_png(4000, 3000, 0xff);
    let raw_decoded = Image::from_bytes(ImageFormat::Png, big_png.clone())
        .to_image_data(empty_svg_renderer())
        .expect("raw decode");
    let raw_bytes = decoded_bytes(&raw_decoded);
    assert_eq!(raw_bytes, 4000 * 3000 * 4);
    drop(raw_decoded);

    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .attachment_images
            .insert("big-4k".into(), png_img(big_png));
        assert!(try_open(ws, "big-4k", Some(w), cx));
        // Large image (> 1 Mi px) schedules off-thread decode instead of blocking UI thread.
        assert!(ws.image_lightbox.open.as_ref().unwrap().rendered.is_none());
        assert!(ws.image_lightbox.pending_decode_side.is_some());
    })
    .unwrap();

    wait_for(&win, &mut vcx, "4000x3000 1x decode", |ws| {
        ws.image_lightbox
            .open
            .as_ref()
            .is_some_and(|i| i.rendered.is_some())
    });

    let (fit_bytes, fit_side, fit_watch) = win
        .read_with(&vcx, |ws, _| {
            let item = ws.image_lightbox.open.as_ref().unwrap();
            let r = item.rendered.as_ref().unwrap();
            (decoded_bytes(r), item.decoded_side, Arc::downgrade(r))
        })
        .unwrap();
    assert!(
        fit_bytes <= 1024 * 768 * 4,
        "1x fit decoded bytes {fit_bytes} exceeded 1024x768 bucket"
    );

    // 2x Retina DPR upgrades to 2048x1536 (12 MiB) instead of 48 MB raw.
    vcx.simulate_scale_factor_change(2.0);
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    wait_for(&win, &mut vcx, "4000x3000 1x @ 2x DPR decode", |ws| {
        ws.image_lightbox
            .open
            .as_ref()
            .is_some_and(|i| i.decoded_side > fit_side)
            && ws.image_lightbox.pending_decode_side.is_none()
    });
    vcx.run_until_parked();
    let (retina_bytes, retina_side, retina_watch) = win
        .read_with(&vcx, |ws, _| {
            let item = ws.image_lightbox.open.as_ref().unwrap();
            let r = item.rendered.as_ref().unwrap();
            (decoded_bytes(r), item.decoded_side, Arc::downgrade(r))
        })
        .unwrap();
    assert!(retina_bytes <= 2048 * 1536 * 4);
    assert!(
        fit_watch.upgrade().is_none(),
        "1x DPR tier RenderImage must be released after 2x DPR upgrade"
    );
    vcx.simulate_scale_factor_change(1.0);

    // Zoom to max (8x): decoded size must upgrade yet remain strictly <= 32 MiB.
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.image_lightbox.view.zoom_at(MAX_SCALE, 0.0, 0.0));
        super::schedule_decode_if_needed(ws, cx);
        cx.notify();
    })
    .unwrap();
    wait_for(&win, &mut vcx, "4000x3000 8x decode", |ws| {
        ws.image_lightbox
            .open
            .as_ref()
            .is_some_and(|i| i.decoded_side > retina_side)
            && ws.image_lightbox.pending_decode_side.is_none()
    });
    vcx.run_until_parked();
    let (max_bytes, max_side, max_watch) = win
        .read_with(&vcx, |ws, _| {
            let item = ws.image_lightbox.open.as_ref().unwrap();
            let r = item.rendered.as_ref().unwrap();
            (decoded_bytes(r), item.decoded_side, Arc::downgrade(r))
        })
        .unwrap();
    assert!(
        max_bytes <= MAX_LIGHTBOX_DECODED_BYTES,
        "8x zoom decoded bytes {max_bytes} exceeded {MAX_LIGHTBOX_DECODED_BYTES}"
    );
    assert!(
        retina_watch.upgrade().is_none(),
        "2x DPR tier RenderImage must be released after 8x upgrade"
    );

    // Reset back to 1x: shrinks back down to <= 1024x768 and releases 8x tier.
    win.update(&mut vcx, |ws, _, cx| super::reset_zoom(ws, cx))
        .unwrap();
    wait_for(&win, &mut vcx, "4000x3000 reset downgrade", |ws| {
        ws.image_lightbox
            .open
            .as_ref()
            .is_some_and(|i| i.decoded_side <= 1024)
            && ws.image_lightbox.pending_decode_side.is_none()
    });
    vcx.run_until_parked();
    let (reset_bytes, reset_watch) = win
        .read_with(&vcx, |ws, _| {
            let r = ws
                .image_lightbox
                .open
                .as_ref()
                .and_then(|i| i.rendered.as_ref())
                .unwrap();
            (decoded_bytes(r), Arc::downgrade(r))
        })
        .unwrap();
    assert!(reset_bytes <= 1024 * 768 * 4);
    assert!(
        max_watch.upgrade().is_none(),
        "8x tier RenderImage must be released after reset"
    );

    // Close: releases remaining RenderImage completely.
    win.update(&mut vcx, |ws, w, cx| close(ws, Some(w), cx))
        .unwrap();
    vcx.run_until_parked();
    assert!(
        reset_watch.upgrade().is_none(),
        "RenderImage must be released on close"
    );

    // Formula checks for extreme 8000x6000 (192 MB raw) and clamp invariants.
    for (dpr, zoom) in [(1.0, 1.0), (2.0, 1.0), (1.0, 8.0), (2.0, 8.0)] {
        let side = controls::target_decode_max_side((8000, 6000), Some((1200.0, 800.0)), dpr, zoom);
        let w = 8000 * side / 8000;
        let h = 6000 * side / 8000;
        assert!(w * h * 4 <= MAX_LIGHTBOX_DECODED_BYTES);
    }
    let mut z = controls::ZoomPanState::default();
    z.zoom_at(100.0, 0.0, 0.0);
    assert_eq!(z.scale, MAX_SCALE);
    z.zoom_at(0.0001, 0.0, 0.0);
    assert_eq!(z.scale, MIN_SCALE);

    println!(
        "LIGHTBOX_MEM raw_4000x3000={raw_bytes} fit_1x_dpr1={fit_bytes} (side={fit_side}) fit_1x_dpr2={retina_bytes} (side={retina_side}) zoom_8x={max_bytes} (side={max_side}) reset_1x={reset_bytes} cap={MAX_LIGHTBOX_DECODED_BYTES}"
    );
}

#[gpui::test]
fn lightbox_download_progress_success_cancel_and_error(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace
            .transcript
            .attachment_images
            .insert("dl-1".into(), png_img(make_gray1_png(120, 80, 0xAA)));
        assert!(try_open(ws, "dl-1", Some(w), cx));
    })
    .unwrap();
    vcx.run_until_parked();

    // 1. Clicking Download under os_keychain_denied reports via Danger toast only (no inline bar).
    let check_toast = |vcx: &VisualTestContext, title: &str, msg: Option<&str>, tone: ToastTone| {
        let got = win.read_with(vcx, |ws, _| {
            ws.shell
                .toasts
                .last()
                .map(|t| (t.title.clone(), t.message.clone(), t.tone))
        });
        assert_eq!(
            got.unwrap(),
            Some((title.into(), msg.map(str::to_owned), tone))
        );
    };
    let err_sel = "portal-image-lightbox-download-error";
    click_sel(&mut vcx, "portal-image-lightbox-download");
    assert!(vcx.debug_bounds(err_sel).is_none());
    check_toast(
        &vcx,
        strings::DESKTOP_IMAGE_DOWNLOAD_FAILED,
        None,
        ToastTone::Danger,
    );

    // 2. Gated async save pipeline: Saving -> duplicate click ignored -> Saved writes bytes.
    let dir = temp_dir("save");
    let dest = dir.join("out.png");
    let (gen_before, tx) = start_gated_save(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(matches!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.download.clone())
            .unwrap(),
        DownloadState::Saving { .. }
    ));
    click_sel(&mut vcx, "portal-image-lightbox-download");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.download_gen)
            .unwrap(),
        gen_before,
        "duplicate click while saving must be ignored"
    );
    let _ = tx.send(Ok(Some(dest.clone())));
    wait_for(&win, &mut vcx, "save complete", |ws| {
        ws.image_lightbox.download == DownloadState::Idle
    });
    assert_eq!(std::fs::read(&dest).expect("saved bytes"), PNG_1X1);
    check_toast(&vcx, strings::DESKTOP_IMAGE_SAVED, None, ToastTone::Success);

    // 3. Cancel returns to Idle with no error and no extra toast.
    let n = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    let (_, tx_c) = start_gated_save(&win, &mut vcx);
    let _ = tx_c.send(Ok(None));
    wait_for(&win, &mut vcx, "save canceled", |ws| {
        ws.image_lightbox.download == DownloadState::Idle
    });
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap(),
        n
    );

    // 4. Write failure returns to Idle and pushes a Danger toast (no inline error bar).
    let (_, tx_e) = start_gated_save(&win, &mut vcx);
    let _ = tx_e.send(Err("disk full".into()));
    wait_for(&win, &mut vcx, "save failed", |ws| {
        ws.image_lightbox.download == DownloadState::Idle
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(err_sel).is_none());
    let detail = "Disk full — free some space, then try again.";
    check_toast(
        &vcx,
        strings::DESKTOP_IMAGE_WRITE_FAILED,
        Some(detail),
        ToastTone::Danger,
    );
    let _ = std::fs::remove_dir_all(&dir);
}
