use super::*;
use crate::delete_modal::DeleteSessionState;
use crate::globals::{ProtocolClientGlobal, RuntimeGlobal, register_globals};
use crate::live_client::{gateway_bridge_mode, redact_display_url};
use crate::rename_modal::RenameSessionState as Ren;
use crate::runtime::{Inbox, RuntimeHandle};
use crate::upstream::connection_store::{self, ConnectionStore, SavedConnection};
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};
use gpui::BorrowAppContext;
use std::{fs, sync::mpsc};
use tokio::sync::mpsc::unbounded_channel;
#[cfg(unix)]
use wings_protocol::credentials::POLICY_FILE;
use wings_protocol::credentials::{
    CREDENTIALS_FILE, NativeTokenSet, RecordingKeychain, StoredRecord,
};
use wings_protocol::{api::Connection, remote_probe::AuthProvider, sidebar_model::PortalProject};
use {wings_platform::services, wings_ui::theme::FONT_BODY};
type WireRx = tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>;
fn setup_ws(cx: &mut gpui::TestAppContext) -> (gpui::WindowHandle<WingsWorkspace>, WireRx) {
    install_test_guards();
    let ((wtx, wrx), (_etx, erx)) = (unbounded_channel(), mpsc::channel());
    let ((dtx, _drx), (_detx, derx)) = (unbounded_channel(), mpsc::channel());
    let (_, _, broker) = services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready) = Inbox::from_channel(erx);
    let rt = RuntimeHandle::from_parts(wtx, inbox, ready, broker);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(rt)));
    let w = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    (w, wrx)
}
fn mk_conn(u: &str, t: &str, o: bool) -> Connection {
    let mut c = Connection::default();
    (c.url, c.token, c.oauth, c.profile) = (u.into(), t.into(), o, "default".into());
    c
}
fn mk_saved(id: &str, k: &str, l: &str, u: &str, p: bool) -> SavedConnection {
    let mut s = SavedConnection::default();
    (s.id, s.kind, s.label, s.url, s.is_primary) = (id.into(), k.into(), l.into(), u.into(), p);
    s
}
#[test]
fn connecting_status_and_url_redaction_strip_credentials_and_query() {
    install_test_guards();
    let (c, m) = (connecting_status_label, gateway_bridge_mode);
    let def = format!("Connecting to {DEFAULT_GATEWAY_URL}…");
    assert_eq!(c(""), def);
    assert_eq!(c("   "), def);
    let u1 = "https://alice:pw-val@gw.example.test:8443/ws?token=abc#frag";
    assert_eq!(c(u1), "Connecting to https://gw.example.test:8443/ws…");
    let u2 = redact_display_url("alice:pw-val@127.0.0.1:8642/api?k=1");
    assert_eq!(u2, "127.0.0.1:8642/api");
    assert_eq!(m(Some("https://localhost?x=1")), "local");
    assert_eq!(m(Some("https://gw.example.test:8443")), "remote");
}
#[test]
fn normalize_gateway_url_handles_remote_trailing_slash_and_loopback() {
    install_test_guards();
    let (n, s) = (normalize_gateway_url, signin::normalize_gateway_url);
    assert!(n("   ").is_empty() && resolve_card_url("   ") == DEFAULT_GATEWAY_URL);
    for (raw, want) in [
        ("  https://hub.example.test/  ", "https://hub.example.test"),
        ("hub.example.test", "https://hub.example.test"),
        ("hub.example.test/", "https://hub.example.test"),
        ("http://127.0.0.1:8642", "http://127.0.0.1:8642"),
        ("http://127.0.0.1:8642/", "http://127.0.0.1:8642"),
        ("127.0.0.1:8642", "http://127.0.0.1:8642"),
        ("localhost:8642", "http://127.0.0.1:8642"),
        ("[::1]:8642", "http://[::1]:8642"),
        (
            "https://gw.example.test/api/",
            "https://gw.example.test/api/",
        ),
        ("bad host.test", "bad host.test"),
    ] {
        assert_eq!(n(raw), want, "{raw}");
    }
    let h0 = Some("https://hub.example.test");
    let h = Some("https://hub.example.test/hermes");
    assert_eq!(s("https://hub.example.test/").as_deref(), h0);
    assert_eq!(s("https://hub.example.test/hermes/").as_deref(), h);
    assert_eq!(s(&n("hub.example.test/hermes")).as_deref(), h);
    for bad in [
        "http://hub.example.test",
        "https://u@hub.example.test/hermes",
        "https://hub.example.test/%2e%2e",
        "https://hub.example.test/hermes/.",
        "https://hub.example.test/hermes/..",
    ] {
        assert!(s(bad).is_none(), "{bad}");
    }
    assert!(is_remote_https_url("https://hub.example.test"));
    assert!(is_remote_https_url("https://hub.example.test/hermes"));
    assert!(!is_remote_https_url("http://127.0.0.1:8642"));
    assert!(!is_remote_https_url("https://localhost:8443"));
}
#[test]
fn classify_probe_result_dispatches_oauth_token_unknown_and_unreachable() {
    use DetectedAuth as A;
    install_test_guards();
    let (c, rem) = (classify_probe_result, "https://hub.example.test");
    let gw = "https://gw.example.test";
    let f = |r, a, b: &str, e: Option<&str>| {
        let mut p = ProbeResult::default();
        (p.base_url, p.reachable, p.auth_mode, p.error) = (b.into(), r, a, e.map(Into::into));
        p
    };
    let ap = |n: &str, d: &str| AuthProvider {
        name: n.into(),
        display_name: d.into(),
        supports_password: false,
    };
    let mut op = f(true, A::OAuth, rem, None);
    (op.auth_flows, op.auth_providers) = (vec!["native_pkce".into()], vec!["nous".into()]);
    (op.providers, op.version) = (vec![ap("nous", "Nous Research")], Some("1.0.0".into()));
    let om = "Requires sign-in via Nous Research — click Sign in with browser".into();
    let tm = "This server requires an access token.".into();
    assert!(c(&op, rem, &[]) == ProbeDispatch::StartOAuth(om));
    assert!(c(&f(true, A::Token, gw, None), gw, &[]) == ProbeDispatch::NeedsToken(tm));
    assert!(c(&f(true, A::Unknown, "", None), gw, &[]) == ProbeDispatch::ConnectDirect(gw.into()));
    let de = "dial https://u:pw@gw.example.test?token=raw-q failed for tok-secret-9";
    let dw = ProbeDispatch::Error("dial https://gw.example.test failed for [redacted]".into());
    assert!(c(&f(false, A::Unknown, "", Some(de)), gw, &["tok-secret-9"]) == dw);
    let mut bp = f(true, A::OAuth, rem, None);
    bp.providers = vec![ap("x", "IdP tok-sec-9\x1b\n")];
    let bd = format!("{:?}", c(&bp, rem, &["tok-sec-9"]));
    assert!(!bd.contains("tok-sec-9") && !bd.contains('\x1b') && !bd.contains('\n'));
    let mut bp2 = f(true, A::OAuth, rem, None);
    bp2.providers = vec![ap("x", "  \x1b\n  ")];
    let om2 = "Requires sign-in via your provider — click Sign in with browser".into();
    assert!(c(&bp2, rem, &[]) == ProbeDispatch::StartOAuth(om2));
    let u = "https://u:pw@gw.test?t=1".to_owned();
    let mut lv = Lc::default();
    (lv.url, lv.oauth) = (u.clone(), true);
    let (dlc, dpd) = (
        format!("{lv:?}"),
        format!("{:?}", ProbeDispatch::ConnectDirect(u)),
    );
    assert!(!dlc.contains("pw") && !dlc.contains("t=1"));
    assert!(!dpd.contains("pw") && !dpd.contains("t=1"));
}
#[test]
fn last_connection_round_trip_and_credential_store_persist() {
    use wings_protocol::credentials::cache_minted_grant;
    install_test_guards();
    assert!(last_connection_path().is_none());
    let root = std::env::temp_dir().join(format!("wings-last-conn-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (lp, gw) = (root.join(LAST_CONNECTION_FILE), "https://hub.example.test");
    let loc = "http://127.0.0.1:8642";
    let lc = |u: &str| LastConnection {
        url: u.into(),
        oauth: true,
    };
    let entry = lc("https://u:pw@hub.example.test/?token=secret-should-not-write");
    save_last_connection_to(&lp, &entry).expect("save last connection");
    let raw = fs::read_to_string(&lp).expect("read raw json");
    for bad in ["token", "secret-should-not-write", "pw", "refresh"] {
        assert!(!raw.contains(bad), "unexpected {bad} in {raw}");
    }
    assert_eq!(load_last_connection_from(&lp), Some(lc(gw)));
    let open = |name, fail| {
        let d = root.join(name);
        let kc = if fail {
            RecordingKeychain::failing()
        } else {
            RecordingKeychain::default()
        };
        (d.clone(), CredentialStore::with_keychain(d, Arc::new(kc)))
    };
    let read = |d: &Path| fs::read_to_string(d.join(CREDENTIALS_FILE)).unwrap_or_default();
    let lt = connection_store::load_token_with_store;
    let (cd, mut s) = open("creds", false);
    assert!(!s.policy().on);
    let mut g = NativeTokenSet::default();
    (g.access_token, g.refresh_token) = ("acc-demo-1".into(), "ref-demo-1".into());
    (g.expires_at, g.provider, g.user_id) = (1_900_000_000, "nous".into(), "u1".into());
    cache_minted_grant(gw, g.clone());
    let conn = mk_conn("https://hub.example.test/", "acc-demo-1", true);
    persist_connection_to(&mut s, Some(&lp), &conn).expect("persist oauth");
    assert!(s.policy().on);
    // Re-persisting the same access token keeps the stored refresh token intact.
    persist_connection_to(&mut s, Some(&lp), &conn).expect("re-persist oauth");
    assert_eq!(s.load_oauth(gw).unwrap().refresh_token, "ref-demo-1");
    let (_, r) = s.restore_active_connection().expect("restore active");
    assert!(r.url == gw && r.token == "acc-demo-1" && r.oauth);
    assert_eq!(lt(&s, gw, true).as_deref(), Some("acc-demo-1"));
    let tc = mk_conn(loc, "sess-demo-2", false);
    persist_connection_to(&mut s, Some(&lp), &tc).expect("persist session");
    let (_, rt) = s.restore_active_connection().expect("restore token");
    assert!(rt.token == "sess-demo-2" && !rt.oauth);
    assert_eq!(lt(&s, loc, false).as_deref(), Some("sess-demo-2"));
    let raw = read(&cd);
    for sec in ["acc-demo-1", "ref-demo-1", "sess-demo-2"] {
        assert!(!raw.contains(sec), "plaintext {sec}");
    }
    // Empty token keeps policy off; existing plaintext OAuth upgrades in place keeping refresh.
    let (_, mut es) = open("empty", false);
    persist_connection_to(&mut es, None, &mk_conn(loc, "  ", false));
    assert!(!es.policy().on);
    let (md, mut ms) = open("mig", false);
    ms.save_oauth(gw, g).unwrap();
    persist_connection_to(&mut ms, None, &conn).expect("upgrade oauth");
    assert!(ms.policy().on && ms.load_oauth(gw).unwrap().refresh_token == "ref-demo-1");
    assert_eq!(lt(&ms, gw, true).as_deref(), Some("acc-demo-1"));
    let mr = read(&md);
    assert!(!mr.contains("acc-demo-1") && !mr.contains("ref-demo-1"));
    // Failing keychain never writes plaintext (empty or pre-seeded policy-off store).
    let (fd, mut fs1) = open("fail", true);
    let bad = "https://bad.example.test";
    persist_connection_to(&mut fs1, None, &mk_conn(bad, "fail-oa-9", true));
    persist_connection_to(&mut fs1, None, &mk_conn(bad, "fail-tok-9", false));
    assert!(fs1.load_oauth(bad).is_none() && fs1.load_session_token(bad).is_none());
    let fr = read(&fd);
    assert!(!fr.contains("fail-oa-9") && !fr.contains("fail-tok-9"));
    let (f2d, mut fs2) = open("fail2", true);
    fs2.save_session_token("https://old.test", "old-p").unwrap();
    persist_connection_to(&mut fs2, None, &mk_conn(bad, "fail-new-9", false));
    assert!(!fs2.policy().on && fs2.load_session_token(bad).is_none());
    assert!(!read(&f2d).contains("fail-new-9"));
    let cl = app_log::connection_line_for_disk;
    assert_eq!(cl(LOG_CONNECTING).as_deref(), Some(LOG_CONNECTING));
    assert_eq!(cl(LOG_CONNECTED).as_deref(), Some(LOG_CONNECTED));
    let d1 = "[gateway] disconnected: Disconnected";
    assert_eq!(cl(d1).as_deref(), Some(d1));
    let d2 = "[gateway] disconnected: Bearer secret-xyz";
    let dw = Some("[gateway] disconnected: reason not recorded");
    assert_eq!(cl(d2).as_deref(), dw);
    let _ = fs::remove_dir_all(&root);
}
#[test]
fn sanitize_error_message_redacts_tokens_bearer_and_embedded_urls() {
    install_test_guards();
    let raw = "dial https://u:pass@gw.example.test/ws?token=raw-q failed (Bearer hdr-val, api_key=key-val) for tok-demo-9988!";
    let c = sanitize_error_message(raw, &["tok-demo-9988"]);
    for b in ["pass", "raw-q", "hdr-val", "key-val", "tok-demo-9988"] {
        assert!(!c.contains(b), "{b}");
    }
    for g in [
        "https://gw.example.test/ws",
        "Bearer [redacted]",
        "api_key=[redacted]",
    ] {
        assert!(c.contains(g), "{g}");
    }
    assert!(c.ends_with("[redacted]!"));
    assert_eq!(sanitize_error_message("   ", &["tok-demo-9988"]), "");
}
#[test]
fn sanitize_error_message_covers_auth_schemes_prefixed_urls_and_json() {
    install_test_guards();
    const CASES: &str = r#"authorization=Bearer xyz	authorization=$R $R
Proxy-Authorization=basic dXNlcjpwYXNz	Proxy-Authorization=$R $R
authorization:Bearer xyz	authorization:$R $R
url=https://u:pw@host/ws?token=q	url=https://host/ws
error:https://u:pw@host	error:https://host
error:HTTPS://u:p/ss@host/ws?token=q	error:HTTPS://host/ws
e=ws://u:pw@h1,r=(wss://u:pw@h2),a=[http://u:pw@h3],t=<https://u:pw@h4>,s='https://u:pw@h5'	e=ws://h1,r=(wss://h2),a=[http://h3],t=<https://h4>,s='https://h5'
token: abc	token: $R
token:abc	token:$R
{"token":"abc"}	{"token":"$R"}
{"user":"alice","token":"abc"}	{"user":"alice","token":"$R"}
{"access_token": "secret123"}	{"access_token": "$R"}
{"authorization": "Bearer xyz"}	{"authorization": "$R"}
{"authorization":"Bearer xyz"}	{"authorization":"$R"}
{"authorization": "Bearer"} ok	{"authorization": "$R"} ok
{"url":"https://u:pw@host/ws?t=1","token":"abc"}	{"url":"https://host/ws","token":"$R"}
Basic dXNlcjpwYXNz	Basic $R
authorization: Basic dXNlcjpwYXNz	authorization: $R $R
x-hermes-session-token: s3cr3t	x-hermes-session-token: $R
refresh_token=r1 session_token: s2 apikey=k3 cookie: c4 set-cookie: c5 password: p6 secret: s7 ticket: t8	refresh_token=$R session_token: $R apikey=$R cookie: $R set-cookie: $R password: $R secret: $R ticket: $R
{"token": "", "user": "alice"}	{"token": "", "user": "alice"}
foo=1&token=abc&bar=2	foo=1&token=$R&bar=2
token="a\"b" next	token="$R" next
café: ok token=émoji nothttp://u:pw@host	café: ok token=$R nothttp://u:$R@host
https://u:p,w@host/ws?t=1	https://host/ws
https://example.test/ws?code=0	https://example.test/ws
scheme "Bearer" failed	scheme "Bearer" failed"#;
    let rows: Vec<_> = CASES.lines().map(|l| l.split_once('\t').unwrap()).collect();
    assert_eq!(rows.len(), 27);
    for (input, expected) in rows {
        let want = expected.replace("$R", "[redacted]");
        assert_eq!(sanitize_error_message(input, &[]), want, "{input}");
    }
    let s = sanitize_error_message(r#"{"token": "secret123"}"#, &["secret123"]);
    assert_eq!(s, r#"{"token": "[redacted]"}"#);
}
#[test]
fn connect_error_text_maps_transport_failures_and_sanitizes_other_errors() {
    use wings_protocol::transport::GatewayFailureKind as K;
    install_test_guards();
    let (f, tok) = (|m, t| connect_error_text(m, &[t]), "tok-secret-9");
    let un = "Could not connect to Hermes gateway (no WebSocket open within 15000 ms)";
    let rows = [
        (un, K::Unreachable),
        ("WebSocket closed", K::Disconnected),
        ("Gateway closed the connection (code 1012)", K::Restarting),
        ("Gateway request timed out; outcome unknown", K::NoReply),
        ("socket is not open", K::NotConnected),
        ("gateway attach url changed", K::ConnectionChanged),
    ];
    for (raw, want) in rows {
        assert_eq!(f(raw, tok), want.message(), "{raw}");
    }
    let a = "auth rejected for tok-secret-9 at https://u:pw@gw.example.test?t=1";
    let aw = "auth rejected for [redacted] at https://gw.example.test";
    assert_eq!(f(a, tok), aw);
    let c4 = "Gateway closed the connection (code 4401)";
    assert!(f(c4, "") == c4 && f("Gateway TLS error", tok) == "Gateway TLS error");
    assert_eq!(f("   ", tok), "");
}
#[gpui::test]
fn apply_probe_dispatch_updates_workspace_under_isolation_guards(cx: &mut gpui::TestAppContext) {
    use ProbeDispatch as D;
    let (win, _wire_rx) = setup_ws(cx);
    win.update(cx, |ws, w, cx| {
        let em = "Requires sign-in via Nous Research — click Sign in with browser";
        ws.apply_probe_dispatch("https://hub.example.test", D::StartOAuth(em.into()), w, cx);
        assert_eq!(ws.live.connect_error.as_deref(), Some(em));
        assert!(!ws.live.login.busy());
        let u = "https://gw.example.test";
        let tm = "This server requires an access token.";
        ws.apply_probe_dispatch(u, D::NeedsToken(tm.into()), w, cx);
        assert_eq!(ws.live.connect_error.as_deref(), Some(tm));
        ws.apply_probe_dispatch(u, D::ConnectDirect(u.into()), w, cx);
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        assert_eq!(ws.gateway_url.as_deref(), Some(u));
        // Bare loopback connects cleanly with http:// prefix even when token is empty.
        ws.gateway_input
            .update(cx, |i, cx| i.set_text("127.0.0.1:8642", cx));
        ws.token_input.update(cx, |i, cx| i.clear(cx));
        ws.connect_from_card(w, cx);
        assert_eq!(ws.gateway_url.as_deref(), Some("http://127.0.0.1:8642"));
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .expect("verify probe dispatch");
}
#[gpui::test]
fn cancel_connect_disconnect_and_lost_reason_redaction(cx: &mut gpui::TestAppContext) {
    let (win, _wire_rx) = setup_ws(cx);
    win.update(cx, |ws, window, cx| {
        let tok = "tok-secret-4242";
        let u = "https://u:pw@gw.example.test:8443/api?token=q1";
        ws.token_input.update(cx, |i, cx| i.set_text(tok, cx));
        ws.connect_connection(mk_conn(u, tok, false), window, cx);
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        assert!(ws.gateway_url.as_deref() == Some("https://gw.example.test:8443/api"));
        let err = "auth rejected for tok-secret-4242 at https://u:pw@gw.example.test?t=1";
        let _ = render_connect_card(ws, true, false, Some(err), cx);
        let _ = render_connect_card(ws, false, false, Some("WebSocket closed"), cx);
        ws.live.media_thumbs.mark_failed("/srv/retry.png".into());
        let lost = "closed https://u:pw@gw.example.test/ws?token=q2 using Bearer tok-secret-4242";
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.lost(lost.to_owned()));
        ws.sync_from_client(window, cx);
        assert!(ws.live.media_thumbs.failed.is_empty());
        assert_eq!(ws.connection_mode, ConnectionMode::Disconnected);
        let r = ws.live.connect_error.as_deref().expect("lost");
        assert!(!r.contains("pw") && !r.contains(tok) && !r.contains("token=q2"));
        assert!(r.contains("https://gw.example.test/ws"));
        ws.live
            .cached_projects
            .insert("default".into(), vec![PortalProject::default()]);
        ws.live
            .fetched_project_sessions
            .insert(("default".into(), "p1".into()));
        (ws.live.connect_busy, ws.shell.status_bar_open) = (true, !ws.shell.status_bar_open);
        let gen0 = ws.live.connection_generation;
        ws.sync_status_bar(cx);
        ws.cancel_connect(cx);
        assert_eq!(ws.connection_mode, ConnectionMode::Disconnected);
        let l = &ws.live;
        assert!(!l.connect_busy && l.connect_error.is_none() && l.cached_projects.is_empty());
        assert!(l.fetched_project_sessions.is_empty() && l.last_timeline_rev.is_none());
        assert!(l.last_projection_key.is_none() && l.connection_generation != gen0);
        assert!(!ws.secondary.upstream().is_connected());
        ws.gateway_url = Some("http://127.0.0.1:8642".into());
        ws.disconnect(cx);
        assert!(ws.gateway_url.is_none() && ws.workspace.host_label == "No gateway");
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}
#[gpui::test]
fn offline_reset_clears_inflight_delete_modal(cx: &mut gpui::TestAppContext) {
    let (win, _wire_rx) = setup_ws(cx);
    let busy = || {
        let mut st = DeleteSessionState::new("s1".into(), "Chat".into());
        st.busy = true;
        Some(st)
    };
    win.update(cx, |ws, w, cx| {
        let ren = || Some(Ren::new("s1".into(), "Chat".into()));
        ws.delete = busy();
        let u = "https://gw.example.test:8443/api";
        ws.connect_connection(mk_conn(u, "", false), w, cx);
        assert!(ws.delete.is_none());
        (ws.delete, ws.rename) = (busy(), ren());
        ws.cancel_connect(cx);
        assert!(ws.delete.is_none() && ws.rename.is_none());
        (ws.delete, ws.rename) = (busy(), ren());
        ws.disconnect(cx);
        assert!(ws.delete.is_none() && ws.rename.is_none());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .expect("verify delete modal clears on offline reset");
}
#[test]
fn restore_falls_back_to_connection_store_and_sync_keeps_primary_consistent() {
    install_test_guards();
    assert!(connection_store::default_dir().is_none());
    let root = std::env::temp_dir().join(format!("wings-conn-sync-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let lp = root.join(LAST_CONNECTION_FILE);
    let kc = Arc::new(RecordingKeychain::default());
    let mut creds = CredentialStore::with_keychain(root.join("creds"), kc);
    let mut cs = ConnectionStore::with_dir(root.clone());
    let rest = |c: &CredentialStore| restore_connection_from(c, Some(&lp), Some(&root));
    let gw_u = "https://hub.example.test/hermes";
    let local = mk_conn("http://127.0.0.1:8642", "", false);
    let ssh_box = mk_saved("ssh-box", "ssh", "", "dev.example", true);
    sync_connection_store(&mut cs, &local);
    assert!(!root.join(connection_store::CONNECTIONS_FILE_NAME).exists());
    let idle = mk_saved("idle", "remote", "", "https://idle.example.test", false);
    cs.save_all(vec![ssh_box, idle]).unwrap();
    assert!(rest(&creds).0.is_none() && rest(&creds).1.is_none());
    let mut gw = mk_saved("gw", "cloud", "Gateway", &format!("{gw_u}/"), true);
    (gw.auth_mode, gw.profile) = ("oauth".into(), "work".into());
    cs.save_all(vec![gw]).unwrap();
    let (meta, conn) = rest(&creds);
    let m = meta.expect("meta");
    assert!(m.url == gw_u && m.oauth && conn.is_none());
    // Once token is in CredentialStore, fallback restores it and preserves custom profile.
    creds.save_session_token(gw_u, "tok-gw-1").expect("save");
    let c = rest(&creds).1.expect("restored primary");
    assert!(c.url == gw_u && c.token == "tok-gw-1" && c.profile == "work");
    // wings-last-connection.json wins over ConnectionStore (even when OAuth token is absent).
    let mut last_lc = LastConnection::default();
    (last_lc.url, last_lc.oauth) = ("https://last.example.test".into(), true);
    save_last_connection_to(&lp, &last_lc).expect("save last");
    let (meta, conn) = rest(&creds);
    assert!(meta.unwrap().url == "https://last.example.test" && conn.is_none());
    // sync_connection_store adds new remote, preserves existing metadata on update, clears on local.
    let ru = "https://u:pw@hub.example.test/hermes/?token=drop";
    let remote = mk_conn(ru, "acc-1", true);
    let mut cs2 = ConnectionStore::with_dir(root.join("sync"));
    let mut mc = mk_saved("my-cloud", "cloud", "My Cloud", gw_u, false);
    mc.auth_mode = "oauth".into();
    cs2.save_all(vec![mc]).expect("seed cloud");
    sync_connection_store(&mut cs2, &remote);
    let p = cs2.primary().expect("cloud primary");
    assert!(p.id == "my-cloud" && p.label == "My Cloud" && p.kind == "cloud" && p.oauth_connected);
    let oth = mk_conn("https://other.example.test", "tok-2", false);
    sync_connection_store(&mut cs2, &oth);
    assert!(cs2.primary().unwrap().url == "https://other.example.test" && cs2.list().len() == 2);
    sync_connection_store(&mut cs2, &local);
    assert!(cs2.primary().is_none() && cs2.list().len() == 2);
    let sp = root.join("sync");
    let raw = fs::read_to_string(sp.join(connection_store::CONNECTIONS_FILE_NAME)).unwrap();
    for secret in ["u:pw", "token=drop", "acc-1", "tok-2"] {
        assert!(!raw.contains(secret), "unexpected {secret} in {raw}");
    }
    // Active CredentialStore session wins over wings-last-connection.json and ConnectionStore.
    let aurl = "https://active.example.test";
    creds.save_session_token(aurl, "tok-active-9").expect("act");
    creds.set_active("active", aurl, false).expect("set active");
    assert_eq!(rest(&creds).1.expect("active conn").url, aurl);
    let _ = fs::remove_dir_all(&root);
}
#[test]
fn wants_gateway_settings_connect_requires_all_conditions() {
    install_test_guards();
    use ConnectionMode::{
        Connected as On, Connecting as Dial, Disconnected as Off, Fixture as Fix,
    };
    let f = wants_gateway_settings_connect;
    assert!(f(true, Off, true, false, true));
    for c in [
        (false, Off, true, false, true),
        (true, On, true, false, true),
        (true, Dial, true, false, true),
        (true, Fix, true, false, true),
        (true, Off, false, false, true),
        (true, Off, true, true, true),
        (true, Off, true, false, false),
    ] {
        assert!(!f(c.0, c.1, c.2, c.3, c.4), "{c:?}");
    }
    let u = use_slim_connect_card;
    assert!(u(true, false, false) && !u(false, false, false));
    assert!(!u(true, true, false) && !u(true, false, true));
}
#[gpui::test]
fn gateway_settings_connect_guards_and_auto_return(cx: &mut gpui::TestAppContext) {
    let (win, _wire_rx) = setup_ws(cx);
    let root = std::env::temp_dir().join(format!("wings-gw-settings-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create webapp dir");
    win.update(cx, |ws, w, cx| {
        use ConnectionMode::{Connected, Connecting, Disconnected, Fixture};
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert!(!ws.auto_opened_connect_settings && !ws.has_machine_settings_webapp());
        assert!(!ws.should_open_gateway_settings_on_disconnect());
        ws.options.webapp_dir = Some(root.clone());
        for m in [Disconnected, Connecting, Connected, Fixture] {
            ws.connection_mode = m;
            assert!(!ws.should_open_gateway_settings_on_disconnect());
        }
        ws.connection_mode = Disconnected;
        ws.options.state_preset = Some("empty".into());
        assert!(!ws.should_open_gateway_settings_on_disconnect());
        ws.options.state_preset = None;
        assert!(!ws.open_startup_connect(w, cx));
        ws.open_machine_settings_connect(w, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        (ws.auto_opened_connect_settings, ws.connection_mode) = (true, Connecting);
        ws.sync_auto_connect_settings(w, cx);
        assert!(ws.auto_opened_connect_settings);
        ws.connection_mode = Connected;
        ws.sync_auto_connect_settings(w, cx);
        assert!(!ws.auto_opened_connect_settings);
    })
    .unwrap();
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        ws.sync_auto_connect_settings(w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        (ws.connection_mode, ws.auto_opened_connect_settings) =
            (ConnectionMode::Disconnected, true);
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        ws.sync_auto_connect_settings(w, cx);
        assert!(!ws.auto_opened_connect_settings);
        (ws.auto_opened_connect_settings, ws.connect_card_expanded) = (true, true);
        ws.persist_online_connection(None, cx);
        assert!(!ws.auto_opened_connect_settings && !ws.connect_card_expanded);
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
    let _ = fs::remove_dir_all(&root);
}
#[gpui::test]
fn connect_card_typography_busy_guards_and_input_keys(cx: &mut gpui::TestAppContext) {
    use gpui::{ClipboardItem, Modifiers, VisualTestContext};
    let e = connect_actions_enabled;
    assert!(e(false, false) == (true, true) && e(true, false) == (false, false));
    assert!(e(false, true) == (false, true) && e(true, true) == (false, true));
    let (win, _rx) = setup_ws(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let mut c = render_connect_card(ws, false, false, None, cx);
        assert_eq!(c.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(c.style().text.font_weight, Some(Theme::weight_regular()));
        assert!(ws.token_input.read(cx).is_masked());
        w.focus(&ws.token_input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.write_to_clipboard(ClipboardItem::new_string("tok-paste-7".into()));
    vcx.simulate_keystrokes("secondary-v secondary-a");
    vcx.write_to_clipboard(ClipboardItem::new_string("safe".into()));
    vcx.simulate_keystrokes("secondary-c");
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("safe")
    );
    win.update(&mut vcx, |ws, w, cx| {
        let ti = ws.token_input.read(cx);
        assert_eq!((ti.text(), ti.selected_range()), ("tok-paste-7", 0..11));
        let gw = &ws.gateway_input;
        gw.update(cx, |i, cx| i.set_text("127.0.0.1:8642", cx));
        w.focus(&gw.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.simulate_keystrokes("secondary-a");
    let sel = win.read_with(&vcx, |ws, cx| ws.gateway_input.read(cx).selected_range());
    assert_eq!(sel.unwrap(), 0..14);
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let gen0 = win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        assert_eq!(ws.gateway_url.as_deref(), Some("http://127.0.0.1:8642"));
        ws.live.connection_generation
    });
    let gen0 = gen0.unwrap();
    assert!(vcx.debug_bounds("portal-connect-status").is_some());
    for sel in ["workspace-connect-submit", "workspace-browser-signin"] {
        let pt = vcx.debug_bounds(sel).expect(sel).center();
        vcx.simulate_click(pt, Modifiers::none());
    }
    win.update(&mut vcx, |ws, w, cx| {
        ws.toggle_browser_signin(w, cx);
        ws.reconnect_saved(w, cx);
        assert!(ws.live.connection_generation == gen0 && ws.live.connect_error.is_none());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
    #[cfg(unix)]
    {
        let d = std::env::temp_dir().join(format!("wings-lc-sym-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let (t, l, f) = (d.join("t"), d.join(LAST_CONNECTION_FILE), d.join("f"));
        let (mut lc, rd, ld) = (Lc::default(), load_last_connection_from, d.join("ld"));
        lc.url = "https://gw.example.test".into();
        save_last_connection_to(&t, &lc).unwrap();
        std::os::unix::fs::symlink(&t, &l).unwrap();
        std::os::unix::fs::symlink(&d, &ld).unwrap();
        let sv = save_last_connection_to;
        assert!(sv(&l, &lc).is_err() && rd(&l).is_none());
        assert!(sv(&ld.join("x"), &lc).is_err() && rd(&ld.join("t")).is_none());
        let rel = Path::new("rel.json");
        assert!(rd(rel).is_none() && sv(rel, &lc).is_err());
        for tail in [format!("{}/", t.display()), format!("{}/.", t.display())] {
            let p = PathBuf::from(tail);
            assert!(rd(&p).is_none() && save_last_connection_to(&p, &lc).is_err());
        }
        let st = std::process::Command::new("mkfifo").arg(&f).status();
        assert!(st.unwrap().success() && rd(&f).is_none() && rd(&d).is_none());
        assert!(fs::write(&t, [b' '; MAX_LAST_BYTES as usize + 1]).is_ok() && rd(&t).is_none());
        let _ = fs::remove_dir_all(&d);
    }
}
#[test]
fn connection_store_agent_exec_round_trip_merge_and_sanitization() {
    use crate::upstream::GatewayPortalUpstream;
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-ae-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(connection_store::CONNECTIONS_FILE_NAME);
    let seed = json!({ "version": 2, "primary": "local", "connections": [
        { "id": "rtx", "kind": "ssh", "label": "RTX", "host": "rtx.example.test",
          "agentExec": true, "token": "enc-tok", "headers": { "X-A": "enc-hdr" },
          "ownerTokens": { "0123456789abcdef0123456789abcdef": "enc-own" } },
        { "id": "rem", "kind": "remote", "label": "Rem", "url": "https://rem.example.test", "agentExec": true },
        { "id": "off", "kind": "ssh", "label": "Off", "host": "off.example.test", "agentExec": false }
    ] });
    fs::write(&path, seed.to_string()).unwrap();
    let mut cs = ConnectionStore::with_dir(dir.clone());
    let mut list = cs.list().to_vec();
    let ex = |id| cs.extras_for(id);
    assert_eq!(ex("rtx").agent_exec, Some(true));
    assert!(ex("rem").agent_exec.is_none() && ex("off").agent_exec.is_none());
    let dj = |i: usize, id| list[i].to_desktop_json(&ex(id));
    assert_eq!(dj(0, "rtx")["agentExec"], true);
    assert!(dj(1, "rem").get("agentExec").is_none() && dj(2, "off").get("agentExec").is_none());
    list[1].is_primary = true;
    cs.save_all(list).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    for bad in ["enc-tok", "enc-hdr", "enc-own", "ownerTokens", "headers"] {
        assert!(!raw.contains(bad), "unexpected {bad}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(m & 0o777, 0o600);
    }
    let snap = connection_store::load_registry_from(&path).unwrap();
    assert_eq!(snap.extras["rtx"].agent_exec, Some(true));
    assert!(!snap.extras.contains_key("rem") && !snap.extras.contains_key("off"));
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.clone());
    let sv = |p| up.handle_bridge_call("connections.save", &[p]).unwrap()["connection"].clone();
    let ssh = |ae: Option<Value>| {
        let mut v = json!({"id":"rtx","kind":"ssh","label":"RTX2","host":"rtx.example.test"});
        if let Some(x) = ae {
            v["agentExec"] = x;
        }
        sv(v).get("agentExec").cloned()
    };
    assert!(ssh(None) == Some(json!(true)) && ssh(Some(json!(false))).is_none());
    assert!(ssh(Some(json!("yes"))).is_none() && ssh(Some(json!(true))) == Some(json!(true)));
    let p = json!({"id":"rtx","kind":"remote","label":"RTX2","url":"https://rtx.example.test"});
    assert!(sv(p).get("agentExec").is_none());
    let after = connection_store::load_registry_from(&path).unwrap();
    assert!(!after.extras.contains_key("rtx"));
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn persist_online_in_precreates_policy_before_opening_legacy_store() {
    install_test_guards();
    let root = std::env::temp_dir().join(format!("wings-pol-ord-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let rd = |d: &Path| fs::read_to_string(d.join(CREDENTIALS_FILE)).unwrap();
    let seed = |d: &Path, kc: &RecordingKeychain, u: &str, t: &str| {
        fs::create_dir_all(d).unwrap();
        let rec = StoredRecord {
            session_token: Some(t.into()),
            ..Default::default()
        };
        let env = kc.seed(u, &serde_json::to_string(&rec).unwrap());
        let body = serde_json::to_vec(&json!({ u: env })).unwrap();
        fs::write(d.join(CREDENTIALS_FILE), body).unwrap();
    };
    let ok = |s: &str, a: &str, b: &str| !s.contains(a) && !s.contains(b) && !s.contains("plain");
    let (old, nu) = ("https://old.example.test", "https://new.example.test");
    let (d1, lp) = (root.join("ok"), root.join(LAST_CONNECTION_FILE));
    let (kc1, mut saw_on) = (Arc::new(RecordingKeychain::default()), false);
    seed(&d1, &kc1, old, "tok-leg-1");
    let c1 = mk_conn(nu, "tok-new-2", false);
    let r = persist_online_in(d1.clone(), Some(&lp), &c1, |d| {
        let s = CredentialStore::with_keychain(d.clone(), kc1.clone());
        assert!(ok(&rd(&d), "tok-leg-1", "tok-new-2"));
        saw_on = s.policy().on && s.policy().migrated;
        s
    });
    assert!(r.is_some() && saw_on && !kc1.calls().contains(&format!("encrypt {old}")));
    assert!(ok(&rd(&d1), "tok-leg-1", "tok-new-2"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = fs::metadata(d1.join(POLICY_FILE)).unwrap().permissions();
        assert_eq!(m.mode() & 0o777, 0o600);
    }
    let re = CredentialStore::with_keychain(d1, kc1);
    assert_eq!(re.load_session_token(old).as_deref(), Some("tok-leg-1"));
    assert_eq!(re.load_session_token(nu).as_deref(), Some("tok-new-2"));
    let (d2, kc2) = (root.join("fail"), Arc::new(RecordingKeychain::failing()));
    seed(&d2, &kc2, old, "tok-leg-2");
    let c2 = mk_conn(nu, "tok-new-3", false);
    let o2 = |d| CredentialStore::with_keychain(d, kc2.clone());
    persist_online_in(d2.clone(), None, &c2, o2);
    assert!(ok(&rd(&d2), "tok-leg-2", "tok-new-3"));
    let (d3, kc3) = (root.join("empty"), Arc::new(RecordingKeychain::default()));
    let o3 = |d| CredentialStore::with_keychain(d, kc3.clone());
    persist_online_in(d3.clone(), None, &mk_conn(nu, "  ", false), o3);
    assert!(!CredentialStore::with_keychain(d3, kc3).policy().on);
    #[cfg(unix)]
    {
        let (d4, decoy) = (root.join("sym"), root.join("decoy.json"));
        let (c4, ldir) = (mk_conn(nu, "tok-4", false), root.join("ldir"));
        let no = |_: PathBuf| panic!("opened");
        fs::create_dir_all(&d4).unwrap();
        fs::write(&decoy, b"keep").unwrap();
        std::os::unix::fs::symlink(&decoy, d4.join(POLICY_FILE)).unwrap();
        std::os::unix::fs::symlink(&root, &ldir).unwrap();
        assert!(persist_online_in(d4, None, &c4, no).is_none());
        assert!(persist_online_in(ldir, None, &c4, no).is_none());
        assert_eq!(fs::read(&decoy).unwrap(), b"keep");
    }
    let _ = fs::remove_dir_all(&root);
}
#[gpui::test]
fn audit_redaction_and_stale_callbacks(cx: &mut gpui::TestAppContext) {
    let (win, _rx) = setup_ws(cx);
    win.update(cx, |ws, w, cx| {
        assert!(isolated());
        let (gw, sec, card) = ("https://gw.test", "tok-sec-88", "tok-card-77");
        let mc = Some(mk_conn(gw, sec, false));
        ws.secondary.upstream().set_connection(mc);
        ws.token_input.update(cx, |i, cx| i.set_text(card, cx));
        let ce = ws.connect_card_error("err tok-card-77 tok-sec-88", cx);
        assert_eq!(ce, "err [redacted] [redacted]");
        ws.token_input.update(cx, |i, cx| i.clear(cx));
        let ce2 = ws.connect_card_error("err tok-sec-88", cx);
        assert_eq!(ce2, "err [redacted]");
        let pe = ProbeDispatch::Error("bad tok-sec-88".into());
        ws.apply_probe_dispatch(gw, pe, w, cx);
        assert_eq!(ws.live.connect_error.as_deref(), Some("bad [redacted]"));
        let a = ws.live.login.begin("https://a.example.test").unwrap();
        ws.live.login.cancel();
        let b = ws.live.login.begin("https://b.example.test").unwrap();
        finish_login(ws, &a, None, w, cx);
        assert!(ws.live.login.busy());
        finish_login(ws, &b, Some(Err("fail tok-sec-88".into())), w, cx);
        assert_eq!(ws.live.connect_error.as_deref(), Some("fail [redacted]"));
        ws.live.connect_error = None;
        finish_login(ws, &a, Some(Err("old".into())), w, cx);
        assert!(ws.live.connect_error.is_none());
        let c = ws.live.login.begin("https://c.example.test").unwrap();
        finish_login(ws, &c, None, w, cx);
        assert!(!ws.live.login.busy());
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Online);
        (ws.connection_mode, ws.live.connect_busy) = (ConnectionMode::Connected, false);
        let g0 = ws.live.connection_generation;
        ws.cancel_connect(cx);
        assert_eq!(ws.live.connection_generation, g0);
        (ws.live.connect_busy, ws.gateway_url) = (true, Some(gw.into()));
        ws.cancel_connect(cx);
        assert!(ws.live.connection_generation != g0 && !ws.live.connect_busy);
        let mut ok = ProbeResult::default();
        (ok.base_url, ok.reachable) = ("https://evil.test".into(), true);
        finish_probe(ws, g0, "https://evil.test", Some(ok), w, cx);
        assert!(ws.gateway_url.as_deref() == Some(gw) && ws.live.connect_error.is_none());
        let (g1, mut bad) = (ws.live.connection_generation, ProbeResult::default());
        bad.error = Some("down tok-sec-88".into());
        finish_probe(ws, g1, gw, Some(bad), w, cx);
        assert_eq!(ws.live.connect_error.as_deref(), Some("down [redacted]"));
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}
