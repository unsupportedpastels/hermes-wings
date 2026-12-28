use std::cell::Cell;

use super::*;
use crate::inline_preview_host::InlinePreviewEvent;
use crate::recording::RecordingWebView;

const SRC: &str = "http://127.0.0.1:4000/abc";

fn page<'a>() -> MediaPage<'a> {
    MediaPage {
        src: SRC,
        video: true,
        start_ms: 2500,
        speed: 1.5,
        title: "clip.mp4",
        dark: true,
    }
}

fn mount(host: &mut InlinePreviewHost, media: MediaPlayback) -> (RecordingWebView, String) {
    let token = "t0k".to_owned();
    let html = build_media_shell_html(&page(), &token);
    let params = MountParams {
        key: "k".to_owned(),
        scope: InlinePreviewScope::default(),
        token: token.clone(),
        initial_height: None,
        is_embed: true,
        media,
        nav_policy: InlineNavPolicy::Closed,
        shell_html: &html,
        check_availability: false,
    };
    let mut kept = None;
    host.mount_common(params, |config, options, browser| {
        let view = RecordingWebView::with_options(config, options, browser);
        kept = Some(view.clone());
        Ok((Box::new(view), None))
    })
    .expect("mounted");
    (kept.expect("view"), token)
}

fn report(token: &str, event: &str, a: f64, b: f64) -> String {
    serde_json::json!({"type": "media", "token": token, "report": {"event": event, "a": a, "b": b}})
        .to_string()
}

/// Only a file this app serves itself needs Chromium's local-address check out of the way.
#[test]
fn a_file_from_the_web_keeps_every_protection() {
    let web = MediaPlayback::Web.browser_switches().expect("switches");
    assert!(!web.contains("disable-features"), "{web}");
    let own = MediaPlayback::Loopback
        .browser_switches()
        .expect("switches");
    assert!(
        own.ends_with(" --disable-features=LocalNetworkAccessChecks"),
        "{own}"
    );
    assert_eq!(MediaPlayback::Off.browser_switches(), None);
    assert!(is_loopback(SRC) && !is_loopback("https://127.0.0.1.e.test/a.mp4"));
}

#[test]
fn the_page_may_load_its_file_and_nothing_else() {
    let html = build_media_shell_html(&page(), "t");
    assert!(
        html.contains(
            "default-src 'none'; media-src http://127.0.0.1:4000/abc; script-src 'nonce-"
        )
    );
    assert!(html.contains("color-scheme:dark"));
    assert!(html.contains("<video id=\"m\" controls") && html.contains("want=1.500"));
    assert!(html.contains("if(2500>0&&2500<m.duration*1000)m.currentTime=2500/1000"));
    for word in ["hermes", "unsafe", "connect-src", "<iframe"] {
        assert!(!html.contains(word), "{word}");
    }
    let hostile = MediaPage {
        src: "https://e.test/a.mp4\"><script>x()</script>",
        title: "\"><script>y()</script>",
        video: false,
        ..page()
    };
    let html = build_media_shell_html(&hostile, "t");
    assert_eq!(html.matches("<script").count(), 1, "{html}");
    assert!(html.contains("media-src https:;") && html.contains("<audio id=\"m\""));
}

#[test]
fn a_report_wakes_the_app_and_only_the_player_may_send_one() {
    let mut host = InlinePreviewHost::new();
    let woken = Rc::new(Cell::new(0));
    let count = Rc::clone(&woken);
    host.set_wake(Some(Rc::new(move || count.set(count.get() + 1))));
    let (view, token) = mount(&mut host, MediaPlayback::Loopback);
    assert_eq!(view.init_options().media_playback, MediaPlayback::Loopback);
    assert!(view.is_ephemeral());
    assert!(view.user_scripts().is_empty());
    let send = |payload: &str| view.simulate_inline_preview_message("about:blank", true, payload);
    send(&report(&token, "ready", 640.0, 360.0));
    send(&report(&token, "position", 1200.0, 1.0));
    send(&report("other", "failed", 0.0, 0.0));
    send(&report(&token, "nonsense", 0.0, 0.0));
    send(&report(&token, "position", -1.0, 0.0));
    // The player is not a widget: it can neither resize itself nor write to the chat.
    let ask = serde_json::json!({"type": "intent", "token": token, "id": 1, "prompt": "run"});
    send(&ask.to_string());
    send(&serde_json::json!({"type": "size", "token": token, "height": 900}).to_string());
    assert_eq!(woken.get(), 7);
    let media = |event| InlinePreviewEvent::Media {
        key: "k".to_owned(),
        event,
    };
    let (width, height) = (640, 360);
    assert_eq!(
        host.drain_events(),
        [
            media(MediaEvent::Ready { width, height }),
            media(MediaEvent::Position {
                ms: 1200,
                paused: true
            })
        ]
    );
    // A page that is not a player cannot report as one.
    host.evict();
    let (view, token) = mount(&mut host, MediaPlayback::Off);
    assert_eq!(view.init_options().media_playback, MediaPlayback::Off);
    view.simulate_inline_preview_message("about:blank", true, &report(&token, "failed", 0.0, 0.0));
    assert!(host.drain_events().is_empty());
}
