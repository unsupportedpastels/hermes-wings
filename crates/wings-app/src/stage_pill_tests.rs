use super::{
    AvatarPhotoCache, CHIP_HEIGHT_PX, CHIP_MAX_WIDTH_PX, CHIP_ORB_SIZE_PX, MAX_PHOTO_CACHE_ENTRIES,
    MAX_PHOTO_IMAGE_BYTES, PortalOrbMask, STAGE_PILL_CLEARANCE_PX, STAGE_PILL_GUTTER_GAP_PX,
    agent_page_route, decode_photo_data_url, menu, parse_photo_data_url_header,
    photo_cache_contains, photo_cache_key, render_chip_orb, resolve_cached_photo,
    resolve_chip_photo, resolve_orb_appearance, resolve_stage_pill, stage_pill_needs_clearance,
    stage_pill_needs_clearance_for_bounds, stage_user_bubble_left_gutter, stage_width_for_viewport,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::ProfileAppearance;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Modifiers, Styled, VisualTestContext, point, px, size};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use wings_shell::model::{NavDestination, ShellState};
use wings_sidebar::model::{AgentAvatarSpec, FleetAgentRow, FleetMachineGroup};
use wings_tokens::generated::spacing;
use wings_transcript::model::{MessageAttachment, MessageRole, TranscriptMessage};
use wings_ui::{Theme, z_order};
// Base64-encoded valid 70-byte 1x1 8-bit RGBA PNG (pixel RGB(18, 52, 86), alpha 255).
const TEST_PNG_1X1_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQMgn7DwAClAGcHVtGXwAAAABJRU5ErkJggg==";
const TEST_PNG_1X1_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQMgn7DwAClAGcHVtGXwAAAABJRU5ErkJggg==";
const TEST_SVG_URL: &str = "data:image/svg+xml;base64,PHN2Zy8+";
const TEST_CORRUPT_PNG_URL: &str = "data:image/png;base64,bm90LWEtcG5n";
fn load_golden() -> LoadedWorkspace {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden-state.json");
    LoadedWorkspace::load_from_path(&path).expect("load golden fixture")
}
fn draw_frame(vcx: &mut VisualTestContext) {
    vcx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
    });
    vcx.run_until_parked();
}
fn avatar_spec(icon: Option<&str>, mask: Option<&str>, color: Option<&str>) -> AgentAvatarSpec {
    AgentAvatarSpec {
        icon_name: icon.map(str::to_owned),
        mask_id: mask.map(str::to_owned),
        color_key: color.map(str::to_owned),
        ..AgentAvatarSpec::default()
    }
}
fn user_msg(id: &str, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.to_owned(),
        role: MessageRole::User,
        content: content.to_owned(),
        ..TranscriptMessage::default()
    }
}
#[test]
fn agent_page_route_and_orb_appearance_match_desktop() {
    assert_eq!(
        agent_page_route("primary-agent", None),
        "/settings?agentProfile=primary-agent"
    );
    assert_eq!(
        agent_page_route("ops/team a", Some("remote conn")),
        "/settings?agentProfile=ops%2Fteam%20a&connection=remote%20conn"
    );
    assert_eq!(
        agent_page_route("default", Some("   ")),
        "/settings?agentProfile=default"
    );
    assert_eq!(
        resolve_orb_appearance("default", None),
        (30, false, PortalOrbMask::Blue)
    );
    assert_eq!(
        resolve_orb_appearance("primary-agent", None),
        (245, false, PortalOrbMask::Green)
    );
    assert_eq!(
        resolve_orb_appearance("bot-agent", None),
        (66, false, PortalOrbMask::Green)
    );
    assert_eq!(
        resolve_orb_appearance("secondary-agent", None),
        (77, false, PortalOrbMask::Violet)
    );
    assert_eq!(
        resolve_orb_appearance(
            "primary-agent",
            Some(&avatar_spec(Some("orb:12:inv"), Some("pink"), None))
        ),
        (12, true, PortalOrbMask::Pink)
    );
    const { assert!(z_order::STAGE_OVERLAY == 20 && z_order::STAGE_OVERLAY < z_order::POPOVER) };
}
#[test]
fn orb_appearance_reads_mask_id_shape_and_snaps_hex_hsl_color_key() {
    for (spec, want) in [
        (
            avatar_spec(None, Some("orb:007"), None),
            (7, false, PortalOrbMask::Green),
        ),
        (
            avatar_spec(Some("terminal"), Some(" orb:255:inv "), Some(" #ff1493 ")),
            (255, true, PortalOrbMask::Pink),
        ),
        (
            avatar_spec(Some("orb:12:inv"), Some("orb:99"), None),
            (12, true, PortalOrbMask::Green),
        ),
        (
            avatar_spec(None, Some(" Violet "), Some("#ff0000")),
            (245, false, PortalOrbMask::Violet),
        ),
        (
            avatar_spec(None, Some("#ff0000"), Some("#0ff")),
            (245, false, PortalOrbMask::Cyan),
        ),
    ] {
        assert_eq!(resolve_orb_appearance("primary-agent", Some(&spec)), want);
    }
    for (raw, expected) in [
        ("red", PortalOrbMask::Red),
        ("#ff1493", PortalOrbMask::Pink),
        ("#0f0", PortalOrbMask::Green),
        ("#0ff", PortalOrbMask::Cyan),
        ("#808080", PortalOrbMask::Blue),
        ("hsl(23, 90%, 50%)", PortalOrbMask::Orange),
        ("hsla(358 80% 50% / 0.8)", PortalOrbMask::Red),
        ("HSL(-120, 100%, 50%)", PortalOrbMask::Blue),
        ("not-a-color", PortalOrbMask::Blue),
        ("🎨", PortalOrbMask::Blue),
        ("   ", PortalOrbMask::Green),
    ] {
        assert_eq!(
            resolve_orb_appearance("primary-agent", Some(&avatar_spec(None, None, Some(raw)))),
            (245, false, expected),
            "color_key={raw:?}"
        );
    }
    for bad in ["orb:", "orb:256", "ORB:12", "orb:-1", "orb:12:invert"] {
        assert_eq!(
            resolve_orb_appearance("bot-agent", Some(&avatar_spec(None, Some(bad), None))),
            (66, false, PortalOrbMask::Green),
            "mask_id={bad:?}"
        );
    }
}
#[test]
fn stage_pill_photo_decode_validation_and_bounded_negative_cache() {
    let (_, raw_bytes) =
        crate::upstream::bridge_ops::themes::parse_data_image_url(TEST_PNG_1X1_URL)
            .expect("70-byte PNG parses");
    assert_eq!(raw_bytes.len(), 70);
    let url_spec = |u: &str| AgentAvatarSpec {
        image_url: Some(u.into()),
        ..Default::default()
    };
    let valid_spec = url_spec(TEST_PNG_1X1_URL);
    let first = resolve_chip_photo(Some(&valid_spec)).expect("valid 1x1 PNG decodes");
    let cached = resolve_chip_photo(Some(&valid_spec)).expect("repeat lookup hits cache");
    assert!(Arc::ptr_eq(&first, &cached));
    assert_eq!(
        (
            i32::from(first.size(0).width),
            i32::from(first.size(0).height)
        ),
        (1, 1)
    );
    assert_eq!(first.as_bytes(0), Some([86, 52, 18, 255].as_slice()));
    let upper_url = format!("  DATA:IMAGE/PNG;BASE64,{TEST_PNG_1X1_B64}  ");
    assert!(resolve_chip_photo(Some(&url_spec(&upper_url))).is_some());
    assert!(resolve_chip_photo(None).is_none());
    let oversized_url = format!(
        "data:image/png;base64,{}",
        "A".repeat((MAX_PHOTO_IMAGE_BYTES + 1).div_ceil(3) * 4)
    );
    let exact_cap_url = format!(
        "data:image/png;base64,{}=",
        "A".repeat(MAX_PHOTO_IMAGE_BYTES.div_ceil(3) * 4 - 1)
    );
    assert!(parse_photo_data_url_header(&exact_cap_url).is_some());
    assert!(parse_photo_data_url_header(&oversized_url).is_none());
    for bad in [
        "",
        "   ",
        "orb:12",
        "orb:12:inv",
        "shape",
        "https://example.invalid/avatar.png",
        "file:///etc/passwd",
        "javascript:alert(1)",
        TEST_SVG_URL,
        "data:image/bmp;base64,Qk0=",
        "data:image/png;base64,",
        oversized_url.as_str(),
    ] {
        assert!(resolve_chip_photo(Some(&url_spec(bad))).is_none(), "{bad}");
        assert!(!photo_cache_contains(bad), "{bad}");
    }
    let cache = Mutex::new(AvatarPhotoCache::default());
    let mut calls = 0usize;
    let load = |u: &str, n: &mut usize| {
        resolve_cached_photo(&cache, photo_cache_key(u), || {
            *n += 1;
            decode_photo_data_url(u)
        })
    };
    let a = load(TEST_PNG_1X1_URL, &mut calls).unwrap();
    let b = load(TEST_PNG_1X1_URL, &mut calls).unwrap();
    assert_eq!(calls, 1);
    assert!(Arc::ptr_eq(&a, &b));
    for corrupt in [
        TEST_CORRUPT_PNG_URL,
        "data:image/png;base64,iVBORw0KGgo=",
        "data:image/png;base64,not!base64!!",
    ] {
        let before = calls;
        assert!(load(corrupt, &mut calls).is_none() && load(corrupt, &mut calls).is_none());
        assert_eq!(calls, before + 1);
    }
    let oldest = (1, 100, 200);
    let fifo = Mutex::new(AvatarPhotoCache::default());
    assert!(resolve_cached_photo(&fifo, oldest, || None).is_none());
    for i in 1..=MAX_PHOTO_CACHE_ENTRIES {
        let k = (i + 1, i as u64, (i as u64).wrapping_mul(31));
        assert!(resolve_cached_photo(&fifo, k, || None).is_none());
    }
    let guard = fifo.lock().expect("lock fifo cache");
    assert_eq!(guard.entries.len(), MAX_PHOTO_CACHE_ENTRIES);
    assert_eq!(guard.order.len(), MAX_PHOTO_CACHE_ENTRIES);
    assert!(!guard.entries.contains_key(&oldest));
    drop(guard);
    for theme in [Theme::dark(), Theme::light()] {
        let mut frame = render_chip_orb("primary-agent", Some(&valid_spec), true, &theme);
        assert_eq!(frame.style().size.width, Some(px(CHIP_ORB_SIZE_PX).into()));
        assert_eq!(frame.style().size.height, Some(px(CHIP_ORB_SIZE_PX).into()));
        assert_eq!(frame.style().border_widths.top, None);
    }
}
#[gpui::test]
fn stage_pill_gating_geometry_scroll_invariance_and_click(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    // 1. Single-agent populated workspace hides the pill; adding a fleet agent shows it.
    let mut single = LoadedWorkspace::empty(Some("fixture".to_owned()));
    assert_eq!(single.agents.len(), 1);
    assert_eq!(single.sidebar.agents.len(), 1);
    single.transcript.messages.push(user_msg("m1", "Hello"));
    let single_win = cx.open_window(size(px(1200.0), px(700.0)), |_, cx| {
        WingsWorkspace::from_loaded(single, ConnectionMode::Fixture, opts.clone(), cx)
    });
    let mut single_vcx = VisualTestContext::from_window(single_win.into(), cx);
    draw_frame(&mut single_vcx);
    assert!(single_vcx.debug_bounds("chat-agent-chip").is_none());
    single_win
        .update(&mut single_vcx, |ws, _, cx| {
            ws.workspace.sidebar.fleet_groups.push(FleetMachineGroup {
                connection_id: "remote-1".to_owned(),
                label: "Remote".to_owned(),
                agents: vec![FleetAgentRow {
                    connection_id: "remote-1".to_owned(),
                    profile: "scout".to_owned(),
                    target_profile: "scout".to_owned(),
                    display_name: "Scout".to_owned(),
                    ..FleetAgentRow::default()
                }],
                ..FleetMachineGroup::default()
            });
            cx.notify();
        })
        .expect("add fleet agent");
    draw_frame(&mut single_vcx);
    assert!(single_vcx.debug_bounds("chat-agent-chip").is_some());
    // 2. Golden workspace: hidden on idle, shown on transcript-rich-dark and
    //    overview-bot-agent-screen-off (non-canonical bot-agent chat -> "Atlas").
    let golden = load_golden();
    let win = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(golden, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.apply_preset("shell-idle-dark-1440", cx));
        assert!(resolve_stage_pill(ws).is_none());
    })
    .expect("idle preset");
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("chat-agent-chip").is_none());
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.apply_preset("overview-bot-agent-screen-off", cx));
        let id = resolve_stage_pill(ws).expect("bot-agent regular chat pill");
        assert_eq!(id.profile, "bot-agent");
        assert_eq!(id.title, "Atlas");
    })
    .expect("bot preset");
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("chat-agent-chip").is_some());
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.apply_preset("transcript-rich-dark", cx));
        let id = resolve_stage_pill(ws).expect("rich chat pill");
        assert_eq!(id.profile, "primary-agent");
        assert_eq!(id.title, "Hermes");
    })
    .expect("rich preset");
    draw_frame(&mut vcx);
    let stage = vcx.debug_bounds("portal-chat-stage").expect("stage bounds");
    let chip = vcx.debug_bounds("chat-agent-chip").expect("chip bounds");
    let orb = vcx
        .debug_bounds("chat-agent-chip-avatar")
        .expect("orb bounds");
    assert_eq!(chip.origin, point(px(549.0), px(67.0)));
    assert_eq!(
        chip.origin.x,
        stage.origin.x + px(spacing::PORTAL_SPACE_TIGHT)
    );
    assert_eq!(
        chip.origin.y,
        stage.origin.y + px(spacing::PORTAL_SPACE_COMPACT)
    );
    assert_eq!(chip.size.height, px(CHIP_HEIGHT_PX));
    assert!(chip.size.width > px(0.0) && chip.size.width <= px(CHIP_MAX_WIDTH_PX));
    assert_eq!(orb.size, size(px(CHIP_ORB_SIZE_PX), px(CHIP_ORB_SIZE_PX)));
    assert!(vcx.debug_bounds("chat-agent-chip-avatar-photo").is_none());
    let scroll_top = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.bounds().origin.y)
        .expect("scroll bounds");
    assert_eq!(scroll_top, stage.origin.y);
    // Pill stays anchored when transcript_scroll moves and hides when tab bar is off.
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-180.0)));
        cx.notify();
    })
    .expect("scroll transcript");
    draw_frame(&mut vcx);
    let chip_after_scroll = vcx
        .debug_bounds("chat-agent-chip")
        .expect("chip after scroll");
    assert_eq!(chip_after_scroll.origin, chip.origin);
    menu::tests::hides_and_shows_the_name(&win, &mut vcx, draw_frame);
    // Clicking opens agent settings route matching Desktop's agentPageHref.
    vcx.simulate_click(chip.center(), Modifiers::none());
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        assert!(!ws.shell.show_tab_bar);
        assert_eq!(
            ws.secondary.status(cx).route.as_deref(),
            Some("/settings?agentProfile=primary-agent")
        );
    })
    .expect("verify click navigation");
    // Returning with show_tab_bar = false suppresses the floating advanced pill.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.select_nav(NavDestination::Chats);
        ws.shell.show_tab_bar = false;
        assert!(resolve_stage_pill(ws).is_none());
        cx.notify();
    })
    .expect("hide tab bar");
    draw_frame(&mut vcx);
    assert!(vcx.debug_bounds("chat-agent-chip").is_none());
}
#[gpui::test]
fn stage_pill_photo_override_respects_shape_kind_and_fallbacks(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut loaded = LoadedWorkspace::empty(Some("fixture".to_owned()));
    loaded.transcript.messages.push(user_msg("m1", "Hello"));
    loaded.sidebar.fleet_groups.push(FleetMachineGroup {
        connection_id: "remote-1".to_owned(),
        label: "Remote".to_owned(),
        agents: vec![FleetAgentRow {
            connection_id: "remote-1".to_owned(),
            profile: "scout".to_owned(),
            target_profile: "scout".to_owned(),
            display_name: "Scout".to_owned(),
            ..FleetAgentRow::default()
        }],
        ..FleetMachineGroup::default()
    });
    let win = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let profile = win
        .read_with(&vcx, |ws, _| {
            resolve_stage_pill(ws).expect("stage pill visible").profile
        })
        .expect("read active profile");
    draw_frame(&mut vcx);
    let orb = vcx
        .debug_bounds("chat-agent-chip-avatar")
        .expect("orb bounds");
    assert_eq!(orb.size, size(px(CHIP_ORB_SIZE_PX), px(CHIP_ORB_SIZE_PX)));
    assert!(vcx.debug_bounds("chat-agent-chip-avatar-photo").is_none());
    let set_url = |vcx: &mut VisualTestContext, url: &str| {
        let (target, url) = (profile.clone(), url.to_owned());
        win.update(vcx, |ws, _, cx| {
            ws.workspace.sidebar.agent_avatars.insert(
                target,
                AgentAvatarSpec {
                    image_url: Some(url),
                    ..AgentAvatarSpec::default()
                },
            );
            cx.notify();
        })
        .expect("set avatar url");
        draw_frame(vcx);
    };
    let set_kind = |vcx: &mut VisualTestContext, kind: &str| {
        let (target, kind) = (profile.clone(), kind.to_owned());
        win.update(vcx, |ws, _, cx| {
            ws.live.cached_appearances.insert(
                target,
                ProfileAppearance {
                    image_kind: Some(kind),
                    ..ProfileAppearance::default()
                },
            );
            cx.notify();
        })
        .expect("set image_kind");
        draw_frame(vcx);
    };
    set_url(&mut vcx, TEST_PNG_1X1_URL);
    assert_eq!(vcx.debug_bounds("chat-agent-chip-avatar-photo"), Some(orb));
    for kind in ["shape", " SHAPE "] {
        set_kind(&mut vcx, kind);
        assert_eq!(vcx.debug_bounds("chat-agent-chip-avatar"), Some(orb));
        assert!(
            vcx.debug_bounds("chat-agent-chip-avatar-photo").is_none(),
            "image_kind={kind:?}"
        );
    }
    set_kind(&mut vcx, "image");
    assert_eq!(vcx.debug_bounds("chat-agent-chip-avatar-photo"), Some(orb));
    for url in [TEST_SVG_URL, TEST_CORRUPT_PNG_URL, "orb:12", ""] {
        set_url(&mut vcx, url);
        assert_eq!(vcx.debug_bounds("chat-agent-chip-avatar"), Some(orb));
        assert!(
            vcx.debug_bounds("chat-agent-chip-avatar-photo").is_none(),
            "url={url:?}"
        );
    }
    assert!(photo_cache_contains(TEST_CORRUPT_PNG_URL));
}
#[test]
fn stage_pill_photo_dimension_caps_match_overview_avatar() {
    use crate::live_project::live_project_glue::overview_avatar_glue::{
        MAX_AVATAR_DIM, avatar_dimensions_allowed, parse_raster_dimensions,
    };
    use crate::upstream::bridge_ops::themes::parse_data_image_url;
    assert_eq!(MAX_AVATAR_DIM, 4096);
    for (url, want) in [
        (
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAEAAAABAA",
            (4096, 4096),
        ),
        (
            "data:image/gif;base64,R0lGODlhABAAEIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
            (4096, 4096),
        ),
        ("data:image/jpeg;base64,/9j/wAALCBAAEAABAREA", (4096, 4096)),
        (
            "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAA/w8A/w8A",
            (4096, 4096),
        ),
    ] {
        let (ext, bytes) = parse_data_image_url(url).expect(url);
        assert_eq!(parse_raster_dimensions(ext, &bytes), Some(want), "{url}");
        assert!(avatar_dimensions_allowed(ext, &bytes), "{url}");
    }
    // Valid 35-byte 4096x4096 GIF89a (1x1 sub-frame) decodes at the exact cap and is kept small.
    let gif_4096 = "data:image/gif;base64,R0lGODlhABAAEIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=";
    let decoded = decode_photo_data_url(gif_4096).expect("4096x4096 GIF accepted");
    let kept = wings_ui::image_memory::PHOTO_PX;
    assert_eq!(i32::from(decoded.size(0).width) as usize, kept);
    assert_eq!(i32::from(decoded.size(0).height) as usize, kept);
    // Zero, over-cap, decompression-bomb, and headerless/truncated payloads are rejected.
    let cache = Mutex::new(AvatarPhotoCache::default());
    for bad in [
        "data:image/png;base64,iVBORw0KGgo=",
        "data:image/jpeg;base64,SGVsbG8=",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAAAAAAB",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAA",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAEAEAAAAB",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAABAB",
        "data:image/gif;base64,R0lGODlhAAABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
        "data:image/gif;base64,R0lGODlhARABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
        "data:image/gif;base64,R0lGODlh/////w==",
        "data:image/gif;base64,R0lGODlh/////4AAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
        "data:image/jpeg;base64,/9j/wAALCAABEAEBAREA",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAAABAAAAAA",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAA/x8A/x8A",
    ] {
        let (ext, bytes) = parse_data_image_url(bad).expect(bad);
        assert!(!avatar_dimensions_allowed(ext, &bytes), "{bad}");
        let key = photo_cache_key(bad);
        assert!(
            resolve_cached_photo(&cache, key, || decode_photo_data_url(bad)).is_none(),
            "must reject {bad}"
        );
    }
}
#[test]
fn stage_pill_clearance_threshold_and_viewport_budget() {
    assert_eq!(
        STAGE_PILL_CLEARANCE_PX,
        spacing::PORTAL_SPACE_COMPACT + CHIP_HEIGHT_PX
    );
    for (w, want) in [
        (512.0, 96.0),
        (639.0, 223.0),
        (640.0, 224.0),
        (892.0, 364.0),
        (1200.0, 508.0),
    ] {
        assert!(
            (stage_user_bubble_left_gutter(w) - want).abs() < 1e-3,
            "w={w}"
        );
    }
    for (w, want) in [
        (0.0, true),
        (240.0, true),
        (272.0, true),
        (512.0, true),
        (639.0, true),
        (640.0, false),
        (652.0, false),
        (732.0, false),
        (892.0, false),
        (1200.0, false),
        (-1.0, false),
        (f32::NAN, false),
        (f32::INFINITY, false),
    ] {
        assert_eq!(stage_pill_needs_clearance(w), want, "w={w}");
    }
    let chk = |vw, f: fn(&mut ShellState), want_w: f32, want_pad: bool| {
        let mut sh = ShellState::default();
        f(&mut sh);
        let w = stage_width_for_viewport(vw, &sh);
        assert_eq!((w, stage_pill_needs_clearance(w)), (want_w, want_pad));
    };
    chk(1440.0, |_| {}, 892.0, false);
    chk(1200.0, |_| {}, 652.0, false);
    chk(720.0, |_| {}, 240.0, true);
    chk(1440.0, |s| s.overview_open = true, 512.0, true);
    chk(1200.0, |s| s.overview_open = true, 272.0, true);
    chk(720.0, |s| s.rail_collapsed = true, 292.0, true);
    chk(
        1440.0,
        |s| {
            s.sidebar_open = false;
            s.overview_open = true;
        },
        852.0,
        false,
    );
    let base = ShellState::default();
    assert!(!stage_pill_needs_clearance(stage_width_for_viewport(
        0.0, &base
    )));
    assert!(!stage_pill_needs_clearance(stage_width_for_viewport(
        f32::NAN,
        &base
    )));
}
#[gpui::test]
fn stage_pill_reserves_clearance_row_in_compressed_layouts(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let inset = point(
        px(spacing::PORTAL_SPACE_TIGHT),
        px(spacing::PORTAL_SPACE_COMPACT),
    );
    let check = |win: gpui::WindowHandle<WingsWorkspace>,
                 vcx: &mut VisualTestContext,
                 want_w: f32,
                 want_pad: f32| {
        draw_frame(vcx);
        let stage = vcx.debug_bounds("portal-chat-stage").expect("stage");
        let chip = vcx.debug_bounds("chat-agent-chip").expect("chip");
        let scroll_top = win
            .read_with(vcx, |ws, _| ws.transcript_scroll.bounds().origin.y)
            .expect("scroll top");
        assert_eq!(stage.size.width, px(want_w));
        assert_eq!(chip.origin, stage.origin + inset);
        assert_eq!(scroll_top, stage.origin.y + px(want_pad));
        if want_pad > 0.0 {
            assert!(scroll_top >= chip.bottom());
        }
        (stage, chip)
    };
    // Wide 1440x900 without overview keeps overlay (0 clearance); opening 36-item overview reserves 44px.
    let win = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Fixture, opts.clone(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.apply_preset("transcript-rich-dark", cx));
    })
    .expect("wide preset");
    check(win, &mut vcx, 892.0, 0.0);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.apply_preset("overview-plain-agent-36-items", cx));
    })
    .expect("overview preset");
    let (_, chip_ov) = check(win, &mut vcx, 512.0, STAGE_PILL_CLEARANCE_PX);
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-120.0)));
        cx.notify();
    })
    .expect("scroll compressed");
    draw_frame(&mut vcx);
    assert_eq!(vcx.debug_bounds("chat-agent-chip").expect("chip"), chip_ov);
    // 1200x800 narrow-width-chat (overview open) reserves clearance; closing overview restores overlay.
    let nwin = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Fixture, opts.clone(), cx)
    });
    let mut nvcx = VisualTestContext::from_window(nwin.into(), cx);
    nwin.update(&mut nvcx, |ws, _, cx| {
        assert!(ws.apply_preset("narrow-width-chat", cx));
    })
    .expect("narrow preset");
    check(nwin, &mut nvcx, 272.0, STAGE_PILL_CLEARANCE_PX);
    nwin.update(&mut nvcx, |ws, _, cx| {
        ws.shell.overview_open = false;
        cx.notify();
    })
    .expect("close overview");
    check(nwin, &mut nvcx, 652.0, 0.0);
    // 720x520 transcript-rich-dark reserves clearance and keeps the first user bubble below the pill.
    let mwin = cx.open_window(size(px(720.0), px(520.0)), |_, cx| {
        WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Fixture, opts.clone(), cx)
    });
    let mut mvcx = VisualTestContext::from_window(mwin.into(), cx);
    mwin.update(&mut mvcx, |ws, _, cx| {
        assert!(ws.apply_preset("transcript-rich-dark", cx));
    })
    .expect("min preset");
    let (_, chip_min) = check(mwin, &mut mvcx, 512.0, STAGE_PILL_CLEARANCE_PX);
    let user = mvcx
        .debug_bounds("transcript-user-message")
        .expect("first user message");
    assert!(user.origin.y >= chip_min.bottom());
    // Single-agent narrow window (no pill) adds zero clearance.
    let mut single = LoadedWorkspace::empty(Some("fixture".to_owned()));
    single.transcript.messages.push(user_msg("m1", "Hello"));
    let swin = cx.open_window(size(px(720.0), px(520.0)), |_, cx| {
        WingsWorkspace::from_loaded(single, ConnectionMode::Fixture, opts, cx)
    });
    let mut svcx = VisualTestContext::from_window(swin.into(), cx);
    draw_frame(&mut svcx);
    assert!(svcx.debug_bounds("chat-agent-chip").is_none());
    let sstage = svcx
        .debug_bounds("portal-chat-stage")
        .expect("single stage");
    let sscroll = swin
        .read_with(&svcx, |ws, _| ws.transcript_scroll.bounds().origin.y)
        .expect("single scroll");
    assert_eq!(sscroll, sstage.origin.y);
}
#[test]
fn stage_pill_clearance_uses_actual_bounds_and_fallbacks() {
    let chk = stage_pill_needs_clearance_for_bounds;
    assert_eq!(STAGE_PILL_GUTTER_GAP_PX, 16.0);
    // (a) Narrow 512px stage with clear-air short bubbles (30px & 61px gaps) -> no clearance.
    assert!(!chk(512.0, Some(106.0), Some(332.0)));
    assert!(!chk(512.0, Some(87.0), Some(320.0)));
    // Exact 16px margin boundary: content_right=476, pill_right=114 -> 476-346=130 (16px gap).
    assert!(!chk(512.0, Some(106.0), Some(346.0)));
    assert!(chk(512.0, Some(106.0), Some(347.0)));
    // (b) Overlapping bubble (18px overlap at 512px) -> clearance enabled.
    assert!(chk(512.0, Some(106.0), Some(380.0)));
    // (c) Narrow 272px stage -> clearance enabled (78px overlap and worst-case); <=72px always true.
    assert!(chk(272.0, Some(106.0), Some(200.0)));
    assert!(chk(272.0, None, None));
    assert!(chk(72.0, Some(0.0), Some(0.0)));
    // (d) Wide >= 640px stage -> no clearance even at worst-case bounds.
    for w in [640.0, 652.0, 892.0, 1200.0] {
        assert!(!chk(w, Some(CHIP_MAX_WIDTH_PX), Some(380.0)), "w={w}");
        assert!(!chk(w, None, None), "w={w}");
    }
    // (e) Long chip name (clamped to 200px) colliding with short bubble -> clearance enabled.
    assert!(chk(512.0, Some(CHIP_MAX_WIDTH_PX), Some(332.0)));
    assert!(chk(512.0, Some(320.0), Some(253.0)));
    assert!(!chk(512.0, Some(320.0), Some(252.0)));
    // Missing, negative, and non-finite bounds fall back to worst-case maxima.
    for bad in [None, Some(-1.0), Some(f32::NAN), Some(f32::INFINITY)] {
        assert!(chk(512.0, Some(106.0), bad), "bubble={bad:?}");
        assert!(chk(512.0, bad, Some(332.0)), "pill={bad:?}");
    }
    assert!(!chk(-1.0, None, None));
    assert!(!chk(f32::NAN, None, None));
}
#[gpui::test]
fn stage_pill_bounds_clearance_live_layout_and_fallbacks(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let pad = px(STAGE_PILL_CLEARANCE_PX);
    let pad_of = |v: &mut VisualTestContext| {
        draw_frame(v);
        let sy = v.debug_bounds("portal-chat-stage").expect("stage").origin.y;
        win.read_with(v, |ws, _| ws.transcript_scroll.bounds().origin.y - sy)
            .unwrap()
    };
    let set_name = |ws: &mut WingsWorkspace, name: &str| {
        for a in &mut ws.workspace.agents {
            if a.card.profile == "primary-agent" {
                a.card.display_name = name.into();
            }
        }
    };
    for p in [
        "composer-more-menu-open",
        "light-mode-full-chat",
        "overview-plain-agent-36-items",
    ] {
        win.update(&mut vcx, |ws, _, cx| assert!(ws.apply_preset(p, cx)))
            .unwrap();
        assert_eq!(pad_of(&mut vcx), pad, "{p}");
    }
    // Under GPUI's monospace test text system (0.6em/char), 31 chars clear "Hermes" at 512px.
    let reset = |v: &mut VisualTestContext, f: &dyn Fn(&mut WingsWorkspace)| {
        win.update(v, |ws, _, cx| {
            assert!(ws.apply_preset("overview-plain-agent-1-item", cx));
            ws.workspace.transcript.error_banner = None;
            ws.workspace.transcript.messages =
                vec![user_msg("u1", "Check the current build status.")].into();
            set_name(ws, "Hermes");
            ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
            f(ws);
            cx.notify();
        })
        .unwrap();
    };
    reset(&mut vcx, &|_| {});
    assert_eq!(pad_of(&mut vcx), px(0.0));
    let chip = vcx.debug_bounds("chat-agent-chip").expect("chip");
    let user = vcx.debug_bounds("transcript-user-message").expect("user");
    assert!(user.origin.x >= chip.right() + px(STAGE_PILL_GUTTER_GAP_PX));
    reset(&mut vcx, &|ws| {
        ws.workspace.transcript.messages[0].content = "Line one\nLine two".into()
    });
    assert_eq!(pad_of(&mut vcx), px(0.0));
    let long_name = "Very Long Fleet Agent Name Exceeding Cap";
    let cases: [&dyn Fn(&mut WingsWorkspace); 10] = [
        &|ws| set_name(ws, long_name),
        &|ws| ws.workspace.transcript.messages[0].streaming = true,
        &|ws| ws.workspace.transcript.messages[0].role = MessageRole::Assistant,
        &|ws| {
            ws.workspace.transcript.messages[0]
                .attachments
                .push(MessageAttachment::default())
        },
        &|ws| ws.workspace.transcript.messages[0].branch_label = Some("Branch".into()),
        &|ws| ws.workspace.transcript.messages[0].content = "Run `cargo test`.".into(),
        &|ws| ws.workspace.transcript.messages[0].content = "a".repeat(300),
        &|ws| ws.workspace.transcript.error_banner = Some("Offline".into()),
        &|ws| ws.workspace.scroll_to_bottom = true,
        &|ws| ws.workspace.scroll_top = Some(24.0),
    ];
    for (i, mutate) in cases.iter().enumerate() {
        reset(&mut vcx, *mutate);
        assert_eq!(pad_of(&mut vcx), pad, "case {i}");
    }
    reset(&mut vcx, &|ws| {
        for i in 0..20 {
            let mut m = user_msg(&format!("a{i}"), &"Paragraph line ".repeat(20));
            m.role = MessageRole::Assistant;
            ws.workspace.transcript.messages.push(m);
        }
    });
    assert_eq!(pad_of(&mut vcx), px(0.0));
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-40.0)));
        cx.notify();
    })
    .unwrap();
    assert_eq!(pad_of(&mut vcx), pad);
}
#[path = "stage_pill_tests_extra.rs"]
mod extra;
