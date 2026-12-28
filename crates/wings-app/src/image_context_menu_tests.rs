use std::sync::Arc;

use gpui::{ClipboardEntry, Modifiers, MouseButton, VisualTestContext, WindowHandle, point, px};
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
const WEB: &str = "https://example.com/dir/pic.webp?v=1";

fn window(cx: &mut gpui::TestAppContext) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    base.create_new_chat(None);
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    win.update(cx, |ws, _, _| {
        let image = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from(PNG),
        };
        let images = &mut ws.workspace.transcript.attachment_images;
        images.insert("img-1".into(), image);
    })
    .unwrap();
    win
}

fn open_at(vcx: &mut VisualTestContext, win: WindowHandle<WingsWorkspace>, target: &str) -> bool {
    win.update(vcx, |ws, _, cx| {
        ws.image_lightbox.menu = None;
        open(ws, target, "", point(px(200.0), px(200.0)), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.read_with(vcx, |ws, _| ws.image_lightbox.menu.is_some())
        .unwrap()
}

fn click(vcx: &mut VisualTestContext, id: &'static str) {
    let at = vcx.debug_bounds(id).expect(id).center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

fn toast_titles(vcx: &VisualTestContext, win: WindowHandle<WingsWorkspace>) -> Vec<String> {
    win.read_with(vcx, |ws, _| {
        let toasts = ws.shell.toasts.iter();
        toasts.map(|t| t.title.to_string()).collect()
    })
    .unwrap()
}

#[test]
fn classify_offers_bytes_only_for_servable_images() {
    let web = |u: &str| classify(u, true);
    assert_eq!(
        web(WEB),
        (Some(WEB.into()), Some(ImageBytes::External(WEB.into())))
    );
    // Reachable by a browser, but never fetched by the host.
    for u in [
        "http://example.com/a.png",
        "https://127.0.0.1/a.png",
        "https://localhost/a.png",
    ] {
        assert_eq!(web(u), (Some(u.into()), None), "{u}");
    }
    let gateway = ImageBytes::Gateway {
        path: "/api/files/a.png".into(),
        query: Some("s=1".into()),
    };
    let api = "/api/files/a.png?s=1";
    assert_eq!(classify(api, true), (Some(api.into()), Some(gateway)));
    assert_eq!(classify(api, false), (Some(api.into()), None));
    let data = "data:image/png;base64,iVBORw0KGgo=";
    assert_eq!(web(data), (None, Some(ImageBytes::Data(data.into()))));
    for u in [
        "",
        "img-1",
        "assets/a.png",
        "/api/../etc/passwd",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:image/svg+xml;base64,PHN2Zz4=",
        "data:text/html;base64,PGI+",
        "https://example.com/a\nb",
    ] {
        assert_eq!(web(u), (None, None), "{u:?}");
    }
}

#[test]
fn file_stem_prefers_label_and_strips_paths_and_extensions() {
    for (label, want) in [
        ("shot.png", "shot"),
        ("a/b\\c.JPEG", "c"),
        ("v1.2 notes", "v1.2 notes"),
        ("what?: \"x\"", "what__ _x_"),
        ("..", "pic"),
        ("", "pic"),
        ("bad\u{7}name", "pic"),
    ] {
        assert_eq!(file_stem(label, Some(WEB)), want, "{label:?}");
    }
    assert_eq!(file_stem("", Some("https://example.com")), "image");
    assert_eq!(file_stem("", None), "image");
    assert_eq!(file_stem(&"x".repeat(300), None).len(), 80);
}

#[test]
fn load_checks_image_bytes_and_blocks_network_in_tests() {
    let ok = load(ImageBytes::Cached(Arc::from(PNG)), None).unwrap();
    assert_eq!(ok, (ImageKind::Png, PNG.to_vec()));
    assert!(load(ImageBytes::Cached(Arc::from(&b"<svg/>"[..])), None).is_err());
    assert!(load(ImageBytes::Data("data:image/png;base64,AAAA".into()), None).is_err());
    assert_eq!(
        load(ImageBytes::External(WEB.into()), None).unwrap_err(),
        WORKER_FAILED
    );
    let api = ImageBytes::Gateway {
        path: "/api/a".into(),
        query: None,
    };
    assert_eq!(load(api, None).unwrap_err(), NO_GATEWAY);
}

#[test]
fn write_image_creates_the_chosen_file() {
    let dir = std::env::temp_dir().join(format!("wings-image-menu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dest = dir.join("out.png");
    write_image(&dest, PNG).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), PNG);
    assert!(write_image(&dir, PNG).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn lightbox_right_click_copies_the_cached_image(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(lightbox::try_open(ws, "img-1", Some(w), cx));
    })
    .unwrap();
    vcx.run_until_parked();
    let image = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("image mounted");
    vcx.simulate_mouse_down(image.center(), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("image-menu").is_some());
    assert!(vcx.debug_bounds("image-menu-save").is_some());
    // A cached attachment has no address to open or copy.
    for id in ["image-menu-open-app", "image-menu-copy-address"] {
        assert!(vcx.debug_bounds(id).is_none(), "{id}");
    }
    click(&mut vcx, "image-menu-copy");
    let item = vcx.read_from_clipboard().expect("clipboard set");
    let [ClipboardEntry::Image(copied)] = item.entries() else {
        panic!("expected one image entry");
    };
    assert_eq!(copied.format, ImageFormat::Png);
    assert_eq!(copied.bytes, PNG);
    win.read_with(&vcx, |ws, _| {
        assert!(ws.image_lightbox.menu.is_none());
        assert!(ws.image_lightbox.open.is_some());
    })
    .unwrap();
}

#[gpui::test]
fn escape_and_backdrop_close_the_menu_before_the_lightbox(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(lightbox::try_open(ws, "img-1", Some(w), cx));
    })
    .unwrap();
    let state = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            let lb = &ws.image_lightbox;
            (lb.open.is_some(), lb.menu.is_some())
        })
        .unwrap()
    };
    assert!(open_at(&mut vcx, win, "img-1"));
    assert_eq!(state(&vcx), (true, true));
    vcx.simulate_keystrokes("escape");
    assert_eq!(state(&vcx), (true, false));

    for button in [MouseButton::Left, MouseButton::Right] {
        assert!(open_at(&mut vcx, win, "img-1"));
        vcx.simulate_mouse_down(point(px(4.0), px(4.0)), button, Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(state(&vcx), (true, false));
    }
    vcx.simulate_keystrokes("escape");
    assert_eq!(state(&vcx), (false, false));
}

#[gpui::test]
fn transcript_menu_copies_the_address_and_ignores_unusable_images(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    assert!(!open_at(&mut vcx, win, "assets/a.png"));
    assert!(vcx.debug_bounds("image-menu").is_none());

    assert!(open_at(&mut vcx, win, WEB));
    for id in [
        "image-menu-open-app",
        "image-menu-open-external",
        "image-menu-copy",
        "image-menu-save",
    ] {
        assert!(vcx.debug_bounds(id).is_some(), "{id}");
    }
    click(&mut vcx, "image-menu-copy-address");
    let text = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(text.as_deref(), Some(WEB));
    assert!(vcx.debug_bounds("image-menu").is_none());

    // Without a lightbox behind it, Escape still closes the menu.
    assert!(open_at(&mut vcx, win, WEB));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("image-menu").is_none());
}

#[gpui::test]
fn label_finds_cached_bytes_for_attachments_but_not_urls(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    win.update(cx, |ws, _, cx| {
        for (target, cached) in [("att-9", true), (WEB, false)] {
            open(ws, target, "img-1", point(px(9.0), px(9.0)), cx);
            let bytes = ws.image_lightbox.menu.take().and_then(|m| m.bytes);
            let hit = matches!(bytes, Some(ImageBytes::Cached(_)));
            assert_eq!(hit, cached, "{target}");
        }
    })
    .unwrap();
}

#[gpui::test]
fn failed_copy_and_denied_save_are_reported(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    assert!(open_at(&mut vcx, win, WEB));
    click(&mut vcx, "image-menu-copy");
    assert_eq!(toast_titles(&vcx, win), [strings::COMMON_COPY_FAILED]);

    assert!(open_at(&mut vcx, win, "img-1"));
    click(&mut vcx, "image-menu-save");
    assert_eq!(
        toast_titles(&vcx, win).last().map(String::as_str),
        Some(strings::DESKTOP_IMAGE_DOWNLOAD_FAILED)
    );
}

#[gpui::test]
fn open_in_app_stays_in_app_when_always_external_links_is_enabled(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = browser_pane::hotkey_tests::take_external_opens();
    win.update(&mut vcx, |ws, _, _| {
        ws.browser_pane.always_external_links = true;
        ws.browser_pane
            .set_embed_origin_override(Some("http://127.0.0.1:41937".into()));
    })
    .unwrap();

    assert!(open_at(&mut vcx, win, WEB));
    assert!(vcx.debug_bounds("image-menu-open-app").is_some());
    assert!(vcx.debug_bounds("image-menu-open-external").is_some());
    click(&mut vcx, "image-menu-open-app");
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.browser_pane.mode, browser_pane::RightPaneMode::Browser);
        assert!(ws.browser_pane.is_host_open());
        assert_eq!(ws.browser_pane.active_url(), WEB);
        assert_eq!(ws.browser_pane.error, None);
        assert!(browser_pane::hotkey_tests::take_external_opens().is_empty());
        browser_pane::close_pane(ws, cx);
    })
    .unwrap();

    // Explicit external row still opens externally, and a blocked URL leaves pane state clean.
    assert!(open_at(&mut vcx, win, WEB));
    click(&mut vcx, "image-menu-open-external");
    assert_eq!(
        browser_pane::hotkey_tests::take_external_opens(),
        vec![WEB.to_owned()]
    );
    assert!(open_at(&mut vcx, win, "http://127.0.0.1:41937/pic.png"));
    click(&mut vcx, "image-menu-open-app");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.browser_pane.mode, browser_pane::RightPaneMode::Closed);
        assert!(!ws.browser_pane.url_invalid);
        assert_eq!(ws.browser_pane.error, None);
        assert!(browser_pane::hotkey_tests::take_external_opens().is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn open_in_app_row_is_omitted_only_when_unavailable(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    win.read_with(cx, |ws, _| {
        let menu = |address: Option<&str>, in_app: bool| ImageMenu {
            address: address.map(str::to_owned),
            bytes: None,
            in_app,
            name: "image".into(),
            position: point(px(0.0), px(0.0)),
            scope: LightboxScope::capture(ws),
        };
        assert_eq!(
            menu(Some(WEB), false).items(),
            [Item::OpenExternal, Item::CopyAddress]
        );
        assert_eq!(
            menu(Some(WEB), true).items(),
            [Item::OpenInApp, Item::OpenExternal, Item::CopyAddress]
        );
        assert_eq!(menu(Some("/api/image"), true).items(), [Item::CopyAddress]);
    })
    .unwrap();
}

#[gpui::test]
fn menu_closes_when_the_chat_changes(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    assert!(open_at(&mut vcx, win, WEB));
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.connection_generation += 1;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("image-menu").is_none());
    win.read_with(&vcx, |ws, _| assert!(!ws.image_lightbox.is_open()))
        .unwrap();
}

#[test]
fn image_context_menu_save_icon_matches_desktop() {
    assert_eq!(Item::SaveAs.view().2, Icon::Save);
}

#[gpui::test]
fn row_attachment_id_resolves_remote_gateway_data_and_local_entries(cx: &mut gpui::TestAppContext) {
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::api::Connection;
    use wings_protocol::core::chat::{RowMedia, ToolData};
    use wings_protocol::core::{Client, Phase, Tab};

    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    client.phase = Phase::Online;
    let mut tab = Tab::new(77);
    (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
    tab.chat.push("assistant", "images".into());
    let row_key = tab.rows()[0].key;
    tab.chat.rows[0].tool = Some(ToolData {
        name: "image_generate".into(),
        image_url: Some("https://example.com/gen.png".into()),
        ..Default::default()
    });
    tab.chat.rows[0].media = vec![
        RowMedia {
            kind: "image",
            src: "https://example.com/photo.png".into(),
            alt: "Holiday".into(),
        },
        RowMedia {
            kind: "image",
            src: "/api/files/pic.png?s=1".into(),
            alt: "pic.png".into(),
        },
        RowMedia {
            kind: "image",
            src: "data:image/png;base64,iVBORw0KGgo=".into(),
            alt: "inline.png".into(),
        },
        RowMedia {
            kind: "image",
            src: "/srv/workspaces/outputs/local.png".into(),
            alt: "local.png".into(),
        },
        RowMedia {
            kind: "image",
            src: "file:///etc/passwd".into(),
            alt: "passwd".into(),
        },
    ];
    (client.tabs, client.selected) = (vec![tab], 0);
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    win.update(cx, |ws, _, cx| {
        ws.project_client_now(cx);
        let img = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from(PNG),
        };
        for idx in 0..4 {
            ws.workspace
                .transcript
                .attachment_images
                .insert(format!("row-{row_key}-media-{idx}"), img.clone());
        }
        let remote = describe(ws, &format!("row-{row_key}-media-0"), "Holiday", cx);
        assert_eq!(
            remote.address.as_deref(),
            Some("https://example.com/photo.png")
        );
        assert_eq!(
            remote.items(),
            [
                Item::OpenExternal,
                Item::CopyImage,
                Item::CopyAddress,
                Item::SaveAs
            ]
        );
        let gw = describe(ws, &format!("row-{row_key}-media-1"), "pic.png", cx);
        assert_eq!(gw.address.as_deref(), Some("/api/files/pic.png?s=1"));
        assert_eq!(
            gw.items(),
            [Item::CopyImage, Item::CopyAddress, Item::SaveAs]
        );
        let data = describe(ws, &format!("row-{row_key}-media-2"), "inline.png", cx);
        assert_eq!(data.address, None);
        assert_eq!(data.items(), [Item::CopyImage, Item::SaveAs]);
        let local = describe(ws, &format!("row-{row_key}-media-3"), "local.png", cx);
        assert_eq!(local.address, None);
        assert_eq!(local.items(), [Item::CopyImage, Item::SaveAs]);
        let uncached_file = describe(ws, &format!("row-{row_key}-media-4"), "passwd", cx);
        assert!(
            uncached_file.items().is_empty(),
            "uncached file:// must have no dead rows"
        );
        let tool_id = format!("row-{row_key}-tool-image");
        ws.workspace
            .transcript
            .attachment_images
            .insert(tool_id.clone(), img);
        let tool = describe(ws, &tool_id, "", cx);
        assert_eq!(tool.address.as_deref(), Some("https://example.com/gen.png"));
        assert_eq!(tool.name, "gen");
        assert_eq!(
            tool.items(),
            [
                Item::OpenExternal,
                Item::CopyImage,
                Item::CopyAddress,
                Item::SaveAs
            ]
        );
    })
    .unwrap();
}

#[gpui::test]
fn lightbox_right_click_uses_the_draft_not_the_transcript(cx: &mut gpui::TestAppContext) {
    let win = window(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let photo = ws
            .workspace
            .transcript
            .attachment_images
            .remove("img-1")
            .unwrap();
        lightbox::open_draft(ws, "draft-0", "旅 & photo.png", photo, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let at = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("draft")
        .center();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("image-menu-save").is_some(),
        "no Save on draft"
    );
    assert!(vcx.debug_bounds("image-menu-copy-address").is_none());
    click(&mut vcx, "image-menu-copy");
    let clip = vcx.read_from_clipboard().unwrap();
    let [ClipboardEntry::Image(copied)] = clip.entries() else {
        panic!("expected draft")
    };
    assert_eq!(copied.bytes, PNG);
}
