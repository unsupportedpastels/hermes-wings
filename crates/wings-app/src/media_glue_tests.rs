use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use wings_protocol::api::Connection;
use wings_webview::guards::opt_in_recording_backend;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

/// A gateway that serves one file in ranges and keeps every request it got.
struct Gateway {
    url: String,
    asked: Arc<Mutex<Vec<String>>>,
}

fn clip(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

impl Gateway {
    fn start(file: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (seen, file) = (Arc::clone(&asked), Arc::new(file));
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let (seen, file) = (Arc::clone(&seen), Arc::clone(&file));
                std::thread::spawn(move || answer(stream, &seen, &file));
            }
        });
        Self { url, asked }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("asked").clone()
    }
}

fn answer(mut stream: impl Read + Write, seen: &Mutex<Vec<String>>, file: &[u8]) {
    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    seen.lock().expect("seen").push(head.clone());
    let lower = head.to_ascii_lowercase();
    let range = lower.split("range: bytes=").nth(1).and_then(|r| {
        let (first, last) = r.lines().next()?.split_once('-')?;
        Some((first.parse::<usize>().ok()?, last.parse::<usize>().ok()?))
    });
    let reply = match range {
        Some((first, last)) if first < file.len() => {
            let end = (last + 1).min(file.len());
            let head = format!(
                "HTTP/1.1 206 OK\r\nContent-Length: {}\r\nContent-Range: bytes {first}-{}/{}\r\n\
                 Connection: close\r\n\r\n",
                end - first,
                end - 1,
                file.len()
            );
            [head.as_bytes(), &file[first..end]].concat()
        }
        _ => b"HTTP/1.1 416 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    };
    let _ = stream.write_all(&reply);
}

fn connection(url: &str) -> Connection {
    Connection {
        url: url.to_owned(),
        token: "s3cret".into(),
        oauth: false,
        profile: String::new(),
    }
}

fn scope(session: &str) -> InlinePreviewScope {
    InlinePreviewScope {
        connection_generation: 1,
        profile: "work".into(),
        session_id: Some(session.into()),
    }
}

fn source(gateway: &Gateway, path: &str) -> GatewayMedia {
    let proxy = HttpProxyClient::new(connection(&gateway.url)).expect("proxy");
    GatewayMedia::new(proxy, path, &scope("s1"))
}

#[test]
fn a_file_is_read_in_parts_with_the_chats_sign_in() {
    let gateway = Gateway::start(clip(3000));
    let file = source(&gateway, "/w/a b.mp4");
    let part = file.read(1000, 500).expect("part");
    assert_eq!(
        (part.total, part.bytes.len(), part.bytes[0]),
        (3000, 500, 247)
    );
    assert_eq!(file.read(9000, 5), Err(416));
    let asked = gateway.asked();
    assert!(asked[0].starts_with(
        "GET /api/files/stream?path=%2Fw%2Fa%20b.mp4&profile=work&session_id=s1 HTTP/1.1"
    ));
    assert!(
        asked[0]
            .to_ascii_lowercase()
            .contains("range: bytes=1000-1499")
    );
    // The sign-in travels as a header, never in the address.
    assert!(asked[0].contains("s3cret"));
    assert!(!asked[0].lines().next().unwrap_or("").contains("s3cret"));
}

#[test]
fn a_file_is_saved_whole_or_not_at_all() {
    let len = (FIRST_PART + NEXT_PART + 7) as usize;
    let gateway = Gateway::start(clip(len));
    let dir = std::env::temp_dir().join(format!("wings-media-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let dest = dir.join("a.mp4");
    copy_to(&source(&gateway, "/w/a.mp4"), &dest).expect("saved");
    assert_eq!(std::fs::read(&dest).expect("read"), clip(len));
    assert_eq!(gateway.asked().len(), 3);
    let empty = Gateway::start(Vec::new());
    assert!(copy_to(&source(&empty, "/w/b.mp4"), &dir.join("b.mp4")).is_err());
    assert_eq!(
        std::fs::read_dir(&dir).expect("list").count(),
        1,
        "no leftovers"
    );
    std::fs::remove_file(&dest).expect("clean");
    std::fs::remove_dir(&dir).expect("clean");
}

#[test]
fn a_file_address_becomes_its_path() {
    for (source, path) in [
        ("file:///w/a%20b%23.mp4", "/w/a b#.mp4"),
        ("file:/w/100%.mp4", "/w/100%.mp4"),
        ("file://localhost/w/a.mp4", "/w/a.mp4"),
        // An escaped separator would name another file, and a drive is the gateway's to read.
        ("file:///w/..%2fa.mp4", "file:///w/..%2fa.mp4"),
        ("file:///C:/a.mp4", "file:///C:/a.mp4"),
        ("/w/a%20b.mp4", "/w/a%20b.mp4"),
    ] {
        assert_eq!(native_path(source), path);
    }
    assert_eq!(
        (mime("/w/a.MP3"), mime("https://e.test/a.webm?x=1.mp3")),
        ("audio/mpeg", "video/webm")
    );
}

fn open(cx: &mut TestAppContext, url: &str) -> (WindowHandle<Ws>, VisualTestContext) {
    install_test_guards();
    opt_in_recording_backend();
    let options = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, options, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.active_session_id = Some("s1".into());
        ws.secondary
            .upstream()
            .set_connection(Some(connection(url)));
    })
    .expect("workspace");
    vcx.run_until_parked();
    (win, vcx)
}

fn item(name: &str) -> MediaItem {
    MediaItem {
        key: format!("m1|/w/{name}"),
        source: format!("/w/{name}"),
        name: name.into(),
        kind: MediaKind::Video,
    }
}

fn with<R>(
    win: &WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    f: impl FnOnce(&mut Ws, &mut Window, &mut WsCx<'_>) -> R,
) -> R {
    win.update(vcx, f).expect("workspace")
}

fn address(ws: &Ws) -> Option<String> {
    let playing = ws.inline_preview.media.playing.as_ref()?;
    playing._server.as_ref().map(MediaServer::url)
}

#[cfg(test)]
fn dial(host: &str) -> std::io::Result<impl Read + Write> {
    // wings:loopback-only
    ::std::net::TcpStream::connect(host)
}

fn get(url: &str) -> Vec<u8> {
    let rest = url.strip_prefix("http://").expect("http");
    let (host, path) = rest.split_once('/').expect("path");
    let mut stream = dial(host).expect("connect");
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=0-9\r\n\r\n"
    )
    .expect("ask");
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    out
}

#[gpui::test]
fn play_reaches_the_file_and_leaving_the_chat_frees_it(cx: &mut TestAppContext) {
    let gateway = Gateway::start(clip(5000));
    let (win, mut vcx) = open(cx, &gateway.url);
    let first = with(&win, &mut vcx, |ws, window, cx| {
        assert!(address(ws).is_none() && !ws.inline_preview.media.host.is_mounted());
        play(ws, &item("a.mp4"), window, cx);
        assert!(ws.inline_preview.media.host.is_mounted());
        address(ws).expect("served")
    });
    // Neither the file nor the sign-in is in what the page is given.
    assert!(
        !first.contains("a.mp4") && !first.contains("s3cret"),
        "{first}"
    );
    assert!(get(&first).ends_with(&clip(10)));
    assert_eq!(gateway.asked().len(), 1);
    with(&win, &mut vcx, |ws, window, cx| {
        play(ws, &item("b.mp4"), window, cx);
        let key = ws
            .inline_preview
            .media
            .playing
            .as_ref()
            .map(|p| p.key.clone());
        assert_eq!(key.as_deref(), Some("m1|/w/b.mp4"), "one plays at a time");
        ws.workspace.active_session_id = Some("s2".into());
        ws.sync_inline_preview_scope(cx);
        assert!(address(ws).is_none() && !ws.inline_preview.media.host.is_mounted());
    });
    let host = first
        .trim_start_matches("http://")
        .split('/')
        .next()
        .expect("host");
    assert!(dial(host).is_err(), "the first server is gone");
}

#[gpui::test]
fn a_position_costs_no_frame_and_playing_again_resumes(cx: &mut TestAppContext) {
    let gateway = Gateway::start(clip(10));
    let (win, mut vcx) = open(cx, &gateway.url);
    with(&win, &mut vcx, |ws, window, cx| {
        play(ws, &item("a.mp4"), window, cx)
    });
    vcx.run_until_parked();
    let draws = Rc::new(Cell::new(0));
    let count = Rc::clone(&draws);
    let root = win.root(&mut vcx).expect("root");
    let _watch = vcx.update(|_, cx| cx.observe(&root, move |_, _| count.set(count.get() + 1)));
    with(&win, &mut vcx, |ws, window, cx| {
        for ms in [1000, 2000, 3000] {
            report(ws, MediaEvent::Position { ms, paused: false }, window, cx);
        }
    });
    vcx.run_until_parked();
    assert_eq!(draws.get(), 0);
    with(&win, &mut vcx, |ws, window, cx| {
        let state = &ws.inline_preview.media;
        assert_eq!(
            state.positions.iter().map(|p| p.1).collect::<Vec<_>>(),
            [3000]
        );
        report(
            ws,
            MediaEvent::Ready {
                width: 640,
                height: 320,
            },
            window,
            cx,
        );
        let ratio = ws
            .inline_preview
            .media
            .playing
            .as_ref()
            .and_then(|p| p.ratio);
        assert_eq!(ratio, Some(2.0));
        report(ws, MediaEvent::Ended, window, cx);
        assert!(ws.inline_preview.media.positions.is_empty());
    });
    vcx.run_until_parked();
    assert!(draws.get() > 0);
}

#[gpui::test]
fn a_file_that_fails_is_freed_and_can_be_tried_again(cx: &mut TestAppContext) {
    let gateway = Gateway::start(clip(10));
    let (win, mut vcx) = open(cx, &gateway.url);
    with(&win, &mut vcx, |ws, window, cx| {
        play(ws, &item("a.mp4"), window, cx);
        report(ws, MediaEvent::Failed, window, cx);
        let state = &ws.inline_preview.media;
        assert!(state.playing.is_none() && !state.host.is_mounted());
        assert_eq!(state.failed, ["m1|/w/a.mp4"]);
        play(ws, &item("a.mp4"), window, cx);
        assert!(ws.inline_preview.media.failed.is_empty());
        // A voice conversation has the microphone open.
        sync_with(ws, window, true, cx);
        assert!(ws.inline_preview.media.playing.is_none());
    });
}

#[gpui::test]
fn the_chosen_speed_is_kept_for_every_later_video(cx: &mut TestAppContext) {
    let gateway = Gateway::start(clip(10));
    let (win, mut vcx) = open(cx, &gateway.url);
    let kept = with(&win, &mut vcx, |ws, window, cx| {
        assert_eq!(saved_speed(ws), 1.0);
        play(ws, &item("a.mp4"), window, cx);
        report(ws, MediaEvent::Speed(1500), window, cx);
        assert_eq!(saved_speed(ws), 1.5);
        report(ws, MediaEvent::Speed(9000), window, cx);
        assert_eq!(saved_speed(ws), 1.5, "out of range is dropped");
        let song = MediaItem {
            kind: MediaKind::Audio,
            ..item("b.mp3")
        };
        play(ws, &song, window, cx);
        report(ws, MediaEvent::Speed(2000), window, cx);
        assert_eq!(saved_speed(ws), 1.5, "only a video's speed is kept");
        // Another window that still has the old value takes the new one with its next frame.
        note_speed(ws, 1.0);
        ws.inline_preview.media.speed_turn = 0;
        sync(ws, window, cx);
        saved_speed(ws)
    });
    assert_eq!(kept, 1.5);
    assert_eq!(
        (speed_entry(1.5).as_deref(), speed_entry(1.0)),
        (Some("1.5"), None)
    );
    assert_eq!(parse_speed(Some(&"nonsense".into())), 1.0);
}

/// However often a chat full of videos is drawn, it opens no web view and asks for nothing.
#[gpui::test]
fn unplayed_videos_cost_nothing(cx: &mut TestAppContext) {
    use wings_transcript::model::{MessageAttachment, MessageRole, TranscriptMessage};
    let gateway = Gateway::start(clip(10));
    let (win, mut vcx) = open(cx, &gateway.url);
    let message = |i: usize| TranscriptMessage {
        id: format!("m{i}"),
        role: MessageRole::Assistant,
        attachments: vec![MessageAttachment {
            id: format!("row-{i}-media-0"),
            label: format!("clip{i}.mp4"),
            badge: Some("video".into()),
            ..MessageAttachment::default()
        }],
        ..TranscriptMessage::default()
    };
    with(&win, &mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages = (0..30).map(message).collect();
        cx.notify();
    });
    for _ in 0..5 {
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    assert!(vcx.debug_bounds("transcript-media-play").is_some());
    with(&win, &mut vcx, |ws, _, _| {
        assert!(address(ws).is_none() && !ws.inline_preview.media.host.is_mounted());
    });
    assert!(gateway.asked().is_empty());
}

/// A question for the user is never left behind a video that fills the window.
#[gpui::test]
fn a_waiting_card_ends_full_screen(cx: &mut TestAppContext) {
    use wings_transcript::model::{MessageRole, TranscriptMessage};
    let gateway = Gateway::start(clip(10));
    let (win, mut vcx) = open(cx, &gateway.url);
    let draw = |vcx: &mut VisualTestContext| {
        for _ in 0..2 {
            vcx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            vcx.run_until_parked();
        }
    };
    with(&win, &mut vcx, |ws, window, cx| {
        play(ws, &item("a.mp4"), window, cx);
        report(ws, MediaEvent::Fullscreen(true), window, cx);
    });
    draw(&mut vcx);
    let whole = |vcx: &mut VisualTestContext| vcx.debug_bounds("media-whole-screen").is_some();
    assert_eq!(whole(&mut vcx), !cfg!(target_os = "macos"));
    with(&win, &mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "q".into(),
            role: MessageRole::Assistant,
            clarify: Some(Default::default()),
            ..TranscriptMessage::default()
        });
        assert!(crate::narrow_glue::card_waits(ws, cx));
        cx.notify();
    });
    draw(&mut vcx);
    assert!(!whole(&mut vcx));
    with(&win, &mut vcx, |ws, _, _| {
        let playing = ws.inline_preview.media.playing.as_ref().expect("plays on");
        assert!(!playing.whole_screen, "the page was told to leave");
    });
}
