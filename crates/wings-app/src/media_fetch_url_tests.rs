use std::io::{Read, Write};
use std::net::TcpListener;

use wings_protocol::api::Connection;
use wings_protocol::core::RowMedia;

use super::*;
use crate::install_test_guards;

const PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgo=";
const PNG_BYTES: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

#[test]
fn build_read_data_url_path_unwraps_gateway_media_urls_and_enforces_guards() {
    install_test_guards();
    let ok = |src: &str, want_q: &str| {
        let want = format!("{READ_DATA_URL_PATH}?path={want_q}");
        assert_eq!(
            build_read_data_url_path(src).as_deref(),
            Some(want.as_str()),
            "{src}"
        );
    };
    ok(
        "/api/media?path=%2Fsrv%2Fworkspaces%2Foutputs%2Fbefore-fix.png",
        "%2Fsrv%2Fworkspaces%2Foutputs%2Fbefore-fix.png",
    );
    ok("/api/media?path=before-fix.png", "before-fix.png");
    ok(
        "/api/media?path=%2Fsrv%2Fa%20b.png&v=2",
        "%2Fsrv%2Fa%20b.png",
    );
    ok(
        "/api/media?v=1&path=%2Fsrv%2Fa+b.png#frag",
        "%2Fsrv%2Fa%20b.png",
    );
    ok("/api/media?path=%2Fsrv%2Fa%2Bb.png", "%2Fsrv%2Fa%2Bb.png");
    ok(
        "/api/media?path=%2Fsrv%2Fa%23b.png#frag",
        "%2Fsrv%2Fa%23b.png",
    );
    ok(
        "/api/media?path=C%3A%5CUsers%5Cme%5Cshot%20(1).png",
        "C%3A%5CUsers%5Cme%5Cshot%20%281%29.png",
    );
    // Double dots inside a filename remain valid.
    ok("/api/media?path=%2Fsrv%2Fa..b.png", "%2Fsrv%2Fa..b.png");

    // Untrusted profile/session_id inside /api/media query must not override caller scope.
    assert_eq!(
        build_read_data_url_query(
            "/api/media?path=%2Fsrv%2Fa.png&profile=evil&session_id=evil",
            Some("ops"),
            Some("sess-1"),
        )
        .as_deref(),
        Some("path=%2Fsrv%2Fa.png&profile=ops&session_id=sess-1")
    );

    for bad in [
        "/api/media?",
        "/api/media?path=",
        "/api/media?path=%20%20",
        "/api/media?path",
        "/api/media?url=https%3A%2F%2Fevil.test%2Fa.png",
        "/api/media?path=%2Fsrv%2Fa.png&path=%2Fsrv%2Fb.png",
        "/api/media?path=%ZZ",
        "/api/media?path=%2",
        "/api/media?path=%FF%FE",
        "/api/media?path=%2Ftmp%2Fa%00b.png",
        "/api/media?path=%2Ftmp%2Fa%0Ab.png",
        "/api/media?path=%2Ftmp%2Fa%0Db.png",
        "/api/media?path=http%3A%2F%2Fevil.test%2Fa.png",
        "/api/media?path=https%3A%2F%2Fevil.test%2Fa.png",
        "/api/media?path=file%3A%2F%2F%2Fetc%2Fpasswd",
        "/api/media?path=javascript%3Aalert(1)",
        "/api/media?path=data%3Aimage%2Fpng%3Bbase64%2CAA%3D%3D",
        "/api/media?path=%2F%2Fevil.test%2Fa.png",
        "/api/media?path=%5C%5Cserver%5Cshare%5Ca.png",
        "/api/media?path=..",
        "/api/media?path=..%2Fsecret.png",
        "/api/media?path=%2Fsrv%2F..%2Fetc%2Fpasswd",
        "/api/media?path=%2F%2e%2e%2Fetc%2Fpasswd",
        "/api/media?path=C%3A%5CUsers%5C..%5C..%5CWindows%5Cwin.ini",
        "/api/media?path=%20..%2Fsecret.png",
        "/api/media?path=%2Fapi%2Fmedia%3Fpath%3D%2Fsrv%2Fa.png",
        "/api/media?path=%2Fapi%2Fmedia",
        "/api/media?path=%2Fapi%2Ffs%2Fread-data-url%3Fpath%3D%2Fsrv%2Fa.png",
    ] {
        assert_eq!(
            build_read_data_url_path(bad),
            None,
            "expected reject: {bad:?}"
        );
    }
}

#[test]
fn fetch_media_thumb_unwraps_api_media_query_over_loopback() {
    install_test_guards();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = HttpProxyClient::new(Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        ..Default::default()
    })
    .expect("build proxy client");
    let body = format!(r#"{{"dataUrl":"{PNG_DATA_URL}"}}"#);
    let reply = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let handle = std::thread::spawn(move || {
        let (mut stream, mut buf) = (listener.accept().unwrap().0, [0u8; 1024]);
        let n = stream.read(&mut buf).unwrap_or(0);
        stream.write_all(reply.as_bytes()).unwrap();
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .next()
            .unwrap_or("")
            .to_owned()
    });
    let got = fetch_media_thumb_via_proxy(
        &proxy,
        "/api/media?path=%2Fsrv%2Fworkspaces%2Foutputs%2Fbefore-fix.png",
        Some("primary-agent"),
        Some("chat-rich"),
    )
    .expect("200 unwrapped thumb");
    assert_eq!(
        (got.mime.as_str(), got.bytes.as_ref()),
        ("image/png", PNG_BYTES)
    );
    assert_eq!(
        handle.join().unwrap(),
        "GET /api/fs/read-data-url?path=%2Fsrv%2Fworkspaces%2Foutputs%2Fbefore-fix.png&profile=primary-agent&session_id=chat-rich HTTP/1.1"
    );
}

const VALID_PNG_1X1_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQMgn7DwAClAGcHVtGXwAAAABJRU5ErkJggg==";

#[test]
fn tool_image_url_collects_syncs_and_fetches_via_read_data_url() {
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::{Client, Phase, RowMedia, ToolData};
    use wings_transcript::model::{AttachmentImageFormat, tool_image_attachment_id};

    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let tab = &mut client.tabs[0];
    let u = tab.chat.push("user", "look".into());
    let u_key = tab.chat.rows[u].key;
    tab.chat.rows[u].media.push(RowMedia {
        kind: "image",
        src: "/srv/cache/user-1.png".into(),
        alt: String::new(),
    });
    let t = tab.chat.push("tool", String::new());
    let t_key = tab.chat.rows[t].key;
    tab.chat.rows[t].tool = Some(ToolData {
        name: "vision_analyze".into(),
        image_url: Some("  /srv/cache/vision/shot.png  ".into()),
        ..ToolData::default()
    });
    let t_dup = tab.chat.push("tool", String::new());
    tab.chat.rows[t_dup].tool = Some(ToolData {
        name: "vision_analyze".into(),
        image_url: Some("/srv/cache/vision/shot.png".into()),
        ..ToolData::default()
    });

    assert_eq!(
        collect_active_image_sources(&client),
        vec![
            "/srv/cache/user-1.png".to_owned(),
            "/srv/cache/vision/shot.png".to_owned()
        ]
    );

    let mut thumbs = MediaThumbCache::default();
    let thumb = CachedThumb {
        mime: "image/png".into(),
        bytes: Arc::from(PNG_BYTES),
    };
    thumbs.insert("/srv/cache/vision/shot.png".into(), thumb.clone());
    thumbs.insert("/srv/cache/user-1.png".into(), thumb);

    let mut images = HashMap::new();
    assert!(sync_loaded_attachment_images(
        &mut images,
        &thumbs,
        client.tabs.first(),
        true
    ));
    let tool_id = tool_image_attachment_id(t_key);
    assert_eq!(images.len(), 3);
    assert_eq!(images[&tool_id].format, AttachmentImageFormat::Png);
    assert!(images.contains_key(&format!("row-{u_key}-media-0")));
    assert!(!sync_loaded_attachment_images(
        &mut images,
        &thumbs,
        client.tabs.first(),
        true
    ));
    // Profile isolation and offline clearing apply to tool images too.
    client.tabs[0].profile = "other-agent".into();
    assert!(sync_loaded_attachment_images(
        &mut images,
        &thumbs,
        client.tabs.first(),
        true
    ));
    assert!(images.is_empty());
    client.tabs[0].profile.clear();
    assert!(sync_loaded_attachment_images(
        &mut images,
        &thumbs,
        client.tabs.first(),
        true
    ));
    assert!(sync_loaded_attachment_images(
        &mut images,
        &thumbs,
        client.tabs.first(),
        false
    ));
    assert!(images.is_empty());

    // Local tool path fetches through /api/fs/read-data-url on the proxy client.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = HttpProxyClient::new(Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        ..Default::default()
    })
    .expect("build proxy");
    let body = format!(r#"{{"dataUrl":"{VALID_PNG_1X1_DATA_URL}"}}"#);
    let reply = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let handle = std::thread::spawn(move || {
        let (mut stream, mut buf) = (listener.accept().unwrap().0, [0u8; 1024]);
        let n = stream.read(&mut buf).unwrap_or(0);
        stream.write_all(reply.as_bytes()).unwrap();
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .next()
            .unwrap_or("")
            .to_owned()
    });
    let fetched = fetch_media_thumb_via_proxy(&proxy, "/srv/cache/vision/shot.png", None, None)
        .expect("fetched tool thumb");
    assert_eq!(fetched.mime, "image/png");
    assert_eq!(&fetched.bytes[..8], PNG_BYTES);
    assert_eq!(
        handle.join().unwrap(),
        "GET /api/fs/read-data-url?path=%2Fsrv%2Fcache%2Fvision%2Fshot.png HTTP/1.1"
    );
}

#[gpui::test]
fn tool_image_inline_fetch_and_drawer_render_without_unavailable(cx: &mut gpui::TestAppContext) {
    use gpui::{IntoElement, Render, Window, px, size};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::{Client, Phase, ToolData};
    use wings_transcript::model::{
        MessageRole, ToolCallItem, TranscriptMessage, TranscriptState, tool_image_attachment_id,
    };

    use crate::RuntimeOptions;
    use crate::globals::register_globals;

    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let ok_idx = client.tabs[0].chat.push("tool", String::new());
    let ok_key = client.tabs[0].chat.rows[ok_idx].key;
    client.tabs[0].chat.rows[ok_idx].tool = Some(ToolData {
        name: "vision_analyze".into(),
        image_url: Some(VALID_PNG_1X1_DATA_URL.into()),
        ..ToolData::default()
    });
    for blocked in [
        "data:image/svg+xml;base64,PHN2Zy8+",
        "https://cdn.example.test/x.png",
        "file:///srv/cache/x.png",
    ] {
        let idx = client.tabs[0].chat.push("tool", String::new());
        client.tabs[0].chat.rows[idx].tool = Some(ToolData {
            name: "vision_analyze".into(),
            image_url: Some(blocked.into()),
            ..ToolData::default()
        });
    }
    let expected_id = tool_image_attachment_id(ok_key);
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let decoded_images = win
        .update(cx, |ws, _w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            maybe_fetch_media_thumbs(ws, cx);
            let imgs = &ws.workspace.transcript.attachment_images;
            assert_eq!(imgs.len(), 1);
            assert!(imgs.contains_key(&expected_id));
            imgs.clone()
        })
        .unwrap();

    struct View {
        state: TranscriptState,
        actions: std::rc::Rc<std::cell::RefCell<Vec<wings_transcript::model::TranscriptAction>>>,
        parent_clicks: std::rc::Rc<std::cell::Cell<usize>>,
    }
    impl Render for View {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            use gpui::{
                InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div,
            };
            let actions = std::rc::Rc::clone(&self.actions);
            let parent_clicks = std::rc::Rc::clone(&self.parent_clicks);
            div()
                .id("tool-img-outer")
                .size_full()
                .on_click(move |_, _, _| parent_clicks.set(parent_clicks.get() + 1))
                .child(wings_transcript::view::render_transcript(
                    &self.state,
                    &wings_ui::Theme::dark(),
                    move |act, _, _| actions.borrow_mut().push(act),
                ))
        }
    }
    let mut probe = |img_id: Option<String>,
                     image_loading: bool,
                     images: HashMap<String, AttachmentImage>,
                     click_img: bool| {
        let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let parent_clicks = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let state = TranscriptState {
            messages: vec![TranscriptMessage {
                id: "m-vis".into(),
                role: MessageRole::Assistant,
                reasoning_summary: Some("**Check** layout".into()),
                reasoning_expanded: true,
                work_open: true,
                tool_calls: vec![ToolCallItem {
                    id: "vis-1".into(),
                    name: "vision_analyze".into(),
                    title: "Analyzed image".into(),
                    expanded: true,
                    image_attachment_id: img_id,
                    image_loading,
                    ..ToolCallItem::default()
                }],
                ..TranscriptMessage::default()
            }]
            .into(),
            attachment_images: images,
            ..TranscriptState::default()
        };
        let view = View {
            state,
            actions: std::rc::Rc::clone(&actions),
            parent_clicks: std::rc::Rc::clone(&parent_clicks),
        };
        let w = cx.open_window(size(px(800.0), px(400.0)), |_, _| view);
        let mut vx = gpui::VisualTestContext::from_window(w.into(), cx);
        vx.update(|w, a| {
            w.refresh();
            w.draw(a).clear(a);
        });
        let img_bounds = vx.debug_bounds("transcript-tool-image");
        if click_img {
            let rect = img_bounds.expect("tool image bounds for click");
            vx.simulate_click(rect.center(), gpui::Modifiers::none());
            vx.run_until_parked();
        }
        let flags = (
            img_bounds.is_some(),
            vx.debug_bounds("transcript-tool-empty").is_some(),
            vx.debug_bounds("transcript-reasoning-body").is_some(),
        );
        (flags, actions.borrow().clone(), parent_clicks.get())
    };
    let (flags, actions, parent_clicks) =
        probe(Some(expected_id.clone()), false, decoded_images, true);
    assert_eq!(flags, (true, false, true));
    assert_eq!(
        actions,
        vec![wings_transcript::model::TranscriptAction::OpenAttachment(
            expected_id.clone()
        )]
    );
    assert_eq!(parent_clicks, 0);
    // In-flight fetch suppresses "Result unavailable"; failed/uncached/corrupt/blocked shows it.
    assert_eq!(
        probe(Some(expected_id.clone()), true, HashMap::new(), false).0,
        (false, false, true)
    );
    assert_eq!(
        probe(Some(expected_id.clone()), false, HashMap::new(), false).0,
        (false, true, true)
    );
    let corrupt = HashMap::from([(
        expected_id,
        AttachmentImage {
            format: wings_transcript::model::AttachmentImageFormat::Png,
            bytes: Arc::from(b"not-a-png".as_slice()),
        },
    )]);
    assert_eq!(
        probe(
            Some(tool_image_attachment_id(ok_key)),
            false,
            corrupt,
            false
        )
        .0,
        (false, true, true)
    );
    assert_eq!(
        probe(None, false, HashMap::new(), false).0,
        (false, true, true)
    );

    // Projection + sync_tab_attachment_images keeps blocked URLs non-blank and syncs image_loading.
    let mut c2 = Client::new(unbounded_channel().0);
    c2.phase = Phase::Online;
    let local_idx = c2.tabs[0].chat.push("tool", String::new());
    let local_key = c2.tabs[0].chat.rows[local_idx].key;
    c2.tabs[0].chat.rows[local_idx].tool = Some(ToolData {
        name: "vision_analyze".into(),
        tool_call_id: "vis-local".into(),
        image_url: Some("/srv/cache/vision/pending.png".into()),
        ..ToolData::default()
    });
    for (i, blocked) in [
        "https://cdn.example.test/x.png",
        "http://cdn.example.test/x.png",
        "file:///srv/cache/x.png",
    ]
    .into_iter()
    .enumerate()
    {
        let idx = c2.tabs[0].chat.push("tool", String::new());
        c2.tabs[0].chat.rows[idx].tool = Some(ToolData {
            name: "vision_analyze".into(),
            tool_call_id: format!("vis-blk-{i}"),
            image_url: Some(blocked.into()),
            ..ToolData::default()
        });
    }
    let mut live = LiveState::default();
    let mut lws = LoadedWorkspace::empty(None);
    let mut sh = wings_shell::model::ShellState::default();
    crate::live_project::project_client(&c2, &mut live, &mut lws, &mut sh);
    let tcs = &lws.transcript.messages[0].tool_calls;
    assert_eq!(tcs.len(), 4);
    assert_eq!(
        tcs[0].image_attachment_id.as_deref(),
        Some(tool_image_attachment_id(local_key).as_str())
    );
    assert!(!tcs[0].image_loading);
    assert!(
        tcs[1..]
            .iter()
            .all(|t| t.image_attachment_id.is_none() && !t.image_loading)
    );

    // In-flight marks image_loading=true and survives a transcript rebuild.
    let cache_key = thumb_cache_key("/srv/cache/vision/pending.png", None).into_owned();
    live.media_thumbs.in_flight.insert(cache_key.clone());
    sync_tab_attachment_images(&mut lws, &live, &c2.tabs[0]);
    assert!(lws.transcript.messages[0].tool_calls[0].image_loading);
    c2.tabs[0].chat.timeline_revision += 1;
    crate::live_project::project_client(&c2, &mut live, &mut lws, &mut sh);
    assert!(lws.transcript.messages[0].tool_calls[0].image_loading);

    // Offline clears image_loading; online restores; failure and cache insert both clear it.
    lws.is_online = false;
    sync_tab_attachment_images(&mut lws, &live, &c2.tabs[0]);
    assert!(!lws.transcript.messages[0].tool_calls[0].image_loading);
    lws.is_online = true;
    sync_tab_attachment_images(&mut lws, &live, &c2.tabs[0]);
    assert!(lws.transcript.messages[0].tool_calls[0].image_loading);
    live.media_thumbs.mark_failed(cache_key.clone());
    sync_tab_attachment_images(&mut lws, &live, &c2.tabs[0]);
    assert!(!lws.transcript.messages[0].tool_calls[0].image_loading);
    assert_eq!(
        probe(
            lws.transcript.messages[0].tool_calls[1]
                .image_attachment_id
                .clone(),
            lws.transcript.messages[0].tool_calls[1].image_loading,
            HashMap::new(),
            false,
        )
        .0,
        (false, true, true)
    );
    live.media_thumbs.in_flight.insert(cache_key.clone());
    live.media_thumbs.insert(
        cache_key,
        CachedThumb {
            mime: "image/png".into(),
            bytes: Arc::from(PNG_BYTES),
        },
    );
    sync_tab_attachment_images(&mut lws, &live, &c2.tabs[0]);
    assert!(!lws.transcript.messages[0].tool_calls[0].image_loading);
}

#[test]
fn an_image_keeps_its_place_when_the_stored_reply_replaces_the_stream() {
    install_test_guards();
    let thumb = decode_data_image(PNG_DATA_URL).unwrap();
    let mut cache = MediaThumbCache::default();
    let key = thumb_cache_key("/srv/x.png", Some("a")).into_owned();
    assert!(cache.insert(key, thumb));
    let reply = |streamed_before: usize| {
        let mut tab = Tab::new(1);
        tab.profile = "a".into();
        for _ in 0..streamed_before {
            tab.chat.push("assistant", "earlier".into());
        }
        let row = tab.chat.push("assistant", "done".into());
        tab.chat.rows[row].media.push(RowMedia {
            kind: "image",
            src: "/srv/x.png".into(),
            alt: String::new(),
        });
        tab
    };
    let mut images = HashMap::new();
    let (live, stored) = (reply(0), reply(1));
    assert!(sync_loaded_attachment_images(
        &mut images,
        &cache,
        Some(&live),
        true
    ));
    let before = images.keys().next().unwrap().clone();
    assert!(sync_loaded_attachment_images(
        &mut images,
        &cache,
        Some(&stored),
        true
    ));
    assert_eq!(images.len(), 1, "drawn at once from the cached bytes");
    assert!(
        !images.contains_key(&before),
        "under the stored reply's row"
    );
}
