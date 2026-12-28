use std::io::{Read, Write};
use std::net::TcpStream; // wings:loopback-only
use std::sync::Arc;

use serde_json::json;

use super::{
    PLUGIN_HOST_PATH, PluginHostBoot, PluginHostView, plugin_host_asset, plugin_host_boot_script,
    plugin_host_message_script, start_plugin_host_server,
};
use crate::embed::RecordingUpstream;
use crate::{BrowserHost, RecordingWebView, WebViewConfig};

fn get(origin: &str, path: &str, extra: &str) -> (String, String) {
    let host = origin.trim_start_matches("http://");
    let mut stream = TcpStream::connect(host).expect("connect"); // wings:loopback-only
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n"
    )
    .expect("write");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read");
    let (head, body) = raw.split_once("\r\n\r\n").expect("response");
    (head.to_owned(), body.to_owned())
}

#[test]
fn the_listener_serves_only_the_document() {
    let (server, origin) =
        start_plugin_host_server(Arc::new(RecordingUpstream::new())).expect("server");
    let (head, body) = get(&origin, PLUGIN_HOST_PATH, "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    for part in [
        "default-src 'none'",
        "object-src 'none'",
        "frame-ancestors 'none'",
    ] {
        assert!(head.contains(part), "{part} in {head}");
    }
    assert!(body.contains("/__wings/plugin-host/runtime.js"));
    let (head, body) = get(&origin, "/__wings/plugin-host/runtime.js", "");
    assert!(head.contains("text/javascript") && body.len() > 100_000);
    for path in [
        "/",
        "/index.html",
        "/__wings/plugin-host/other.js",
        "/api/status",
    ] {
        let (head, _) = get(&origin, path, "");
        assert!(head.starts_with("HTTP/1.1 404"), "{path}: {head}");
    }
    let foreign = "Origin: http://evil.test\r\n";
    assert!(
        get(&origin, PLUGIN_HOST_PATH, foreign)
            .0
            .starts_with("HTTP/1.1 403")
    );
    let port = server.port().expect("port");
    assert!(
        !(41937..=41944).contains(&port),
        "{port} belongs to settings"
    );
}

#[test]
fn scripts_keep_hostile_text_as_data() {
    let mut boot = PluginHostBoot::default();
    let hostile = "</script><!--\u{2028}\"";
    boot.storage.insert("k".into(), hostile.into());
    let script = plugin_host_boot_script(&boot).expect("boot");
    let message = plugin_host_message_script("state", &json!({ "__proto__": hostile })).expect("m");
    for text in [script, message] {
        assert!(
            !text.contains("</script") && !text.contains('\u{2028}'),
            "{text}"
        );
    }
    assert!(plugin_host_asset("/__wings/plugin-hostile").is_none());
}

#[test]
fn a_page_that_stops_answering_is_noticed() {
    let host = BrowserHost::recording(Default::default(), Default::default(), None);
    let page = RecordingWebView::new(&WebViewConfig::default(), host);
    let mut view = PluginHostView::new(Box::new(page), None, None);
    let first = view.ping();
    let second = view.ping();
    assert_eq!(first, 0);
    // The recording page answers at once, so nothing piles up.
    assert_eq!(second, 0);
    view.unanswered.set(2);
    assert_eq!(view.ping(), 2);
}
