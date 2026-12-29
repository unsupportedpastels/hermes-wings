//! Unit tests for [`super`] (`fleet_sidebar_glue`).
use super::super::tests::{LOC, conn, mock, pri, read_head, stall_peer};
use super::super::{self as ff, CONNECT_ON_DEMAND, ProbeCfg, enumerate_fleet_roster};
use super::*;
use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool, atomic::Ordering};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::credentials::{CREDENTIALS_FILE, POLICY_FILE};
use wings_protocol::fleet_roster::{
    FleetRosterSource, RosterProfileInput, RosterSourceInput, build_fleet_roster,
};
use wings_shell::model::ShellState;
use wings_sidebar::model::{SidebarAction, encode_fleet_agent_target};
use {crate::RuntimeOptions as ROpts, crate::live_project::project_client};
use {crate::upstream::GatewayPortalUpstream, serde_json::json, std::io::Write};
use {std::net::TcpListener, std::time::Duration};
fn src(id: &str, lbl: &str, ok: bool, names: &[&str]) -> RosterSourceInput {
    RosterSourceInput {
        connection_id: id.into(),
        connection_kind: if id == "local" { "local" } else { "remote" }.into(),
        connection_label: lbl.into(),
        reachable: ok,
        profiles: names
            .iter()
            .map(|n| RosterProfileInput::from_profile(*n))
            .collect(),
        ..Default::default()
    }
}
fn fsrc(id: &str, kind: &str, lbl: &str, deferred: bool, ok: bool) -> FleetRosterSource {
    FleetRosterSource {
        connection_id: id.into(),
        kind: kind.into(),
        label: lbl.into(),
        deferred,
        reachable: ok,
        ..Default::default()
    }
}
fn fag(cid: &str, prof: &str, handle: &str) -> FleetAgentEntry {
    FleetAgentEntry {
        connection_id: cid.into(),
        profile: prof.into(),
        handle: handle.into(),
        ..Default::default()
    }
}
fn en(p: RosterSourceInput, id: &str, u: &str, s: &[SavedConnection]) -> FleetRoster {
    enumerate_fleet_roster(p, id, u, s, false)
}
#[test]
fn fleet_groups_labels_avatars_and_prepare() {
    crate::install_test_guards();
    let l = LOCAL_CONNECTION_LABEL;
    let loc1 = [src("local", l, true, &["default", "ops"])];
    assert!(build_sidebar_fleet_groups(&build_fleet_roster(&loc1, "local"), "local").is_empty());
    let loc_names = ["default", "a1", "a2", "a3", "a4", "a5"];
    let local = src("local", l, true, &loc_names);
    let mut studio = src("studio", "Studio", true, &["default", "alpha", "beta"]);
    let j1 = &mut studio.profiles[1];
    (j1.display_name, j1.color, j1.shape) = (
        Some("Alpha Lead".into()),
        Some("amber".into()),
        Some("orb:12".into()),
    );
    let r = build_fleet_roster(&[local, studio], "local");
    let gs = build_sidebar_fleet_groups(&r, "local");
    let g = &gs[0];
    assert_eq!((r.agents.len(), gs.len(), g.agents.len()), (9, 1, 3));
    assert!(g.connection_id == "studio" && g.label == "Studio" && !g.deferred);
    assert_eq!(g.status, HostConnectionState::Connected);
    let (a0, a1, a2) = (&g.agents[0], &g.agents[1], &g.agents[2]);
    assert!(a0.profile == "default" && a0.display_name == "Hermes");
    assert!(a0.handle == "default-studio" && a0.subtitle == "@default-studio");
    assert!(a1.display_name == "Alpha Lead" && a1.handle == "alpha");
    assert!(a1.subtitle == "@alpha" && a2.display_name == "beta");
    let av = a1.avatar.as_ref().expect("av");
    assert_eq!(
        (av.color_key.as_deref(), av.icon_name.as_deref()),
        (Some("amber"), Some("orb:12"))
    );
    let mut off_ag = fag("offline", "default", "default-offline");
    (off_ag.target_profile, off_ag.display_name) = ("default".into(), Some("default".into()));
    let dr = FleetRoster {
        partial: true,
        sources: vec![
            fsrc("empty-def", "ssh", "Sleep", true, false),
            fsrc("ssh-box", "ssh", "SSH Box", true, false),
            fsrc("offline", "remote", "Offline", false, false),
            fsrc("local", "local", "  ", true, false),
        ],
        agents: vec![
            off_ag,
            fag("ssh-box", "worker", "@worker"),
            fag("local", "default", "default-local"),
        ],
    };
    let dg = build_sidebar_fleet_groups(&dr, "spark");
    let disc = HostConnectionState::Disconnected;
    assert!(dg.len() == 3 && dg[0].connection_id == "ssh-box" && dg[0].deferred);
    assert!(dg[0].status == disc && dg[0].agents[0].target_profile == "worker");
    assert!(dg[0].agents[0].subtitle == "@worker" && dg[1].connection_id == "offline");
    assert!(!dg[1].deferred && dg[1].status == disc && dg[2].label == l);
    assert_eq!(dg[1].agents[0].display_name, "Hermes");
    let mut sb = SidebarState::default();
    let mut r_av = dr;
    r_av.agents[0].has_avatar = true;
    let mut oth = fag("other", "default", "default-other");
    oth.has_avatar = true;
    r_av.agents.push(oth);
    r_av.sources
        .push(fsrc("other", "remote", "Other", false, true));
    assert!(sync_fleet_groups(&mut sb, Some(&r_av), "spark"));
    let u_off = "file:///offline.png";
    let g1_av = sb.fleet_groups[1].agents[0].avatar.as_mut().unwrap();
    g1_av.image_url = Some(u_off.into());
    assert!(!sync_fleet_groups(&mut sb, Some(&r_av), "spark"));
    fn url_of(s: &SidebarState, i: usize) -> Option<&str> {
        let av = s.fleet_groups[i].agents[0].avatar.as_ref()?;
        av.image_url.as_deref()
    }
    assert!(url_of(&sb, 1) == Some(u_off) && url_of(&sb, 3).is_none());
    r_av.agents[0].image_kind = Some("shape".into());
    assert!(sync_fleet_groups(&mut sb, Some(&r_av), "spark") && url_of(&sb, 1).is_none());
    fn perr(c: Option<&SavedConnection>, id: &str) -> String {
        let no_tok = |_: &str, _: bool| panic!("token loader must not run");
        prepare_fleet_connection(c, id, "default", no_tok)
            .err()
            .unwrap()
    }
    assert_eq!(perr(None, "gone"), "gone");
    let ssh = conn("s1", "ssh", "Studio SSH", "studio.example.test");
    let blk = conn("b1", "remote", "Blank", "   ");
    assert!(perr(Some(&ssh), "s1") == "Studio SSH" && perr(Some(&blk), "b1") == "Blank");
    let rem = conn("j1", "remote", "Studio", "https://studio.test/");
    let (rc, rp) = prepare_fleet_connection(Some(&rem), "j1", "alpha", |u, o| {
        assert!(u == "https://studio.test/" && !o);
        "sec".into()
    })
    .expect("remote");
    assert!(rc.url == "https://studio.test/" && rc.token == "sec" && rc.profile == "alpha");
    assert_eq!(rp.as_deref(), Some("alpha"));
    let cld = conn("c1", "cloud", "Cloud", "https://cloud.test");
    let (cc, cp) = prepare_fleet_connection(Some(&cld), "c1", "default", |_, o| {
        assert!(o);
        String::new()
    })
    .expect("cloud");
    assert!(cc.oauth && cc.profile == "default" && cp.is_none());
}
#[test]
fn fleet_fetch_deferral_parse_and_401() {
    crate::install_test_guards();
    let l = LOCAL_CONNECTION_LABEL;
    let mut c = Client::new(unbounded_channel().0);
    c.phase = wings_protocol::core::Phase::Online;
    let mut r0 = RosterAgent::from_name("default".into());
    (r0.display_name, r0.ui_title, r0.has_avatar) = ("Hermes".into(), "Primary".into(), true);
    c.roster_rows = vec![r0, RosterAgent::from_name("atlas".into())];
    let p_fn = ff::primary_source_from_client;
    let ps0 = p_fn(&c, "local", l, "local", true, Some(" i1 "), &[]);
    (c.phase, c.recovery.reason) = (wings_protocol::core::Phase::Lost, "no tok-pri-sec-1".into());
    let lost = p_fn(&c, "local", l, "local", false, None, &["tok-pri-sec-1"]);
    let lerr = lost.error.as_deref().unwrap_or("");
    assert!(!lerr.contains("tok-pri-sec-1") && lerr.contains("[redacted]"));
    let p0 = &ps0.profiles[0];
    assert!(ps0.install_id.as_deref() == Some("i1") && ps0.profiles.len() == 2);
    assert!(p0.has_avatar && p0.display_name.as_deref() == Some("Hermes"));
    assert_eq!(p0.title.as_deref(), Some("Primary"));
    let u1 = "http://127.0.0.1:1";
    let r = en(ps0, "local", u1, &[conn("local", "local", l, u1)]);
    assert!(!r.partial && r.sources.len() == 1 && r.agents.len() == 2);
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    (live.cached_fleet_roster, live.fleet_roster_in_flight) = (Some(r), true);
    live.fleet_roster_fetched_at = Some(Instant::now());
    live.reset_for_offline();
    assert!(live.cached_fleet_roster.is_none() && !live.fleet_roster_in_flight);
    assert!(live.fleet_roster_fetched_at.is_none());
    let (ssh, loc) = (
        conn("s1", "ssh", "Ssh", "ssh.example.test"),
        conn("l1", "local", "", LOC),
    );
    let (lbk, blk) = (conn("local", "", "", LOC), conn("b", "remote", "B", " "));
    let rem = conn("r1", "remote", "S", "https://s.example.test");
    let def = ff::is_deferred_connection;
    assert!(def(&ssh, false) && def(&ssh, true) && !def(&rem, false) && !def(&rem, true));
    assert!(!def(&loc, false) && def(&loc, true));
    assert!(!def(&lbk, false) && def(&lbk, true));
    assert_eq!(ff::base_source(&loc).connection_label, l);
    assert_eq!(ff::base_source(&lbk).connection_label, l);
    let mut rp = pri(&["default"], Some("s"));
    rp.connection_kind = "remote".into();
    let dr = en(rp, "spark", "", &[ssh, loc, lbk, blk]);
    let is_cod = |s: &FleetRosterSource| {
        s.deferred && !s.reachable && s.error.as_deref() == Some(CONNECT_ON_DEMAND)
    };
    assert!(!dr.partial && dr.sources.len() == 5 && dr.sources[1..].iter().all(is_cod));
    // An SSH machine shows its default agent, so there is a row to open it by.
    let row = |id: &str| dr.agents.iter().any(|a| a.connection_id == id);
    assert!(row("s1") && !row("l1"));
    let b = en(pri(&["default"], Some("l")), "local", LOC, &[rem]);
    assert!(b.partial && !b.sources[1].reachable && !b.sources[1].deferred);
    let iid = |v| ff::parse_status_install_id(&v);
    assert_eq!(iid(json!({"install_id": " b-1 "})).as_deref(), Some("b-1"));
    assert_eq!(iid(json!({"installId": "b-2"})).as_deref(), Some("b-2"));
    assert!(iid(json!({"install_id": " \n "})).is_none());
    assert!(iid(json!({"install_id": "a\rb"})).is_none());
    let ps = ff::parse_fleet_profiles(&json!({"profiles": [
        {"name": "res", "target_profile": "rt", "display_name": "Res", "has_avatar": true,
         "ui_meta": {"hermes-bots": {"title": "An", "color": "amber", "shape": "orb:1", "imageKind": "shape"}}},
        "ops", {"name": "res"}, {"name": "../bad"}, {"name": "."}, {"name": ".."}, {"name": "  "},
        {"name": "c1", "target_profile": "../admin"}, {"name": "c2", "target_profile": "a\x1fb"},
        {"name": "c3", "target_profile": ".."}
    ]}));
    let q = &ps[0];
    assert!(ps.len() == 5 && q.profile == "res" && q.has_avatar && ps[1].profile == "ops");
    assert!(ps[2..].iter().all(|p| p.target_profile.is_none()));
    assert!(q.target_profile.as_deref() == Some("rt") && q.title.as_deref() == Some("An"));
    assert!(q.color.as_deref() == Some("amber") && q.shape.as_deref() == Some("orb:1"));
    assert_eq!(q.image_kind.as_deref(), Some("shape"));
    let top = ff::parse_fleet_profiles(&json!([{"profile": "solo", "bot_title": "Help"}]));
    assert!(top.len() == 1 && top[0].title.as_deref() == Some("Help"));
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!("wings-hf-{}", std::process::id()));
    let _guard = TempDir(dir.clone());
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(POLICY_FILE), br#"{"on":true,"migrated":true}"#);
    let _ = std::fs::write(dir.join(CREDENTIALS_FILE), br#"{"entries":{}}"#);
    for st in ["401 Unauthorized", "403 Forbidden"] {
        let (u, saw, h) = mock(vec![("GET /api/status ", st, r#"{"err":"no"}"#)]);
        let cs = [conn("v", "remote", "V", &u)];
        let p = pri(&["default"], Some("m"));
        let r = ff::enumerate_in(p, "local", LOC, &cs, false, Some(&dir));
        h.join().expect("join");
        let s1 = &r.sources[1];
        assert!(!saw.load(Ordering::SeqCst) && r.partial && !s1.reachable && s1.needs_sign_in);
        let dump = serde_json::to_string(&r.to_desktop_json()).expect("json");
        assert!(!dump.contains("authorization") && !dump.contains("token"));
    }
}
#[test]
fn fleet_loopback_merge_concurrency_timeout_and_cancel() {
    crate::install_test_guards();
    let ok2 = |id, body| {
        let st = ("GET /api/status ", "200 OK", id);
        mock(vec![st, ("GET /api/profiles ", "200 OK", body)])
    };
    let pb = r#"{"profiles":[{"name":"alpha"},{"name":"beta"},{"name":"gamma"}]}"#;
    let (u1, saw, h1) = ok2(r#"{"install_id":"inst-j"}"#, pb);
    let p6 = pri(&["default", "a1", "a2", "a3", "a4", "a5"], Some("inst-m"));
    let r = en(p6, "local", LOC, &[conn("studio", "remote", "Studio", &u1)]);
    h1.join().expect("join");
    assert!(!saw.load(Ordering::SeqCst) && !r.partial && r.sources.len() == 2);
    assert!(r.sources[1].install_id.as_deref() == Some("inst-j") && r.agents.len() == 9);
    let db = r#"{"profiles":[{"name":"default"},{"name":"extra"}]}"#;
    let (u2, _, h2) = ok2(r#"{"install_id":"inst-m"}"#, db);
    let p1 = pri(&["default"], Some("inst-m"));
    let d = en(p1.clone(), "local", LOC, &[conn("al", "remote", "Al", &u2)]);
    h2.join().expect("join dup");
    assert!(d.agents.len() == 2 && d.agents[0].connection_id == "local");
    let (su, sarx, sdtx, sh) = stall_peer();
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let cfg = ProbeCfg(None, Duration::from_millis(80), &rx);
    let sc = [conn("st", "remote", "Stall", &su)];
    let tr = ff::enumerate_with_cfg(p1.clone(), ("local", LOC), &sc, (false, None), cfg);
    let tr = tr.expect("roster");
    let _ = sarx.recv_timeout(Duration::from_secs(2));
    let _ = sdtx.send(());
    sh.join().unwrap();
    assert!(tr.partial && !tr.sources[1].reachable);
    assert_eq!(tr.sources[1].error.as_deref(), Some("request timed out"));
    let (cu, carx, cdtx, ch) = stall_peer();
    let (ctx2, crx2) = tokio::sync::watch::channel(false);
    let p_c = p1.clone();
    let wh = std::thread::spawn(move || {
        let cc = [conn("cn", "remote", "Can", &cu)];
        let cfg2 = ProbeCfg(None, Duration::from_secs(10), &crx2);
        ff::enumerate_with_cfg(p_c, ("local", LOC), &cc, (false, None), cfg2)
    });
    assert!(carx.recv_timeout(Duration::from_secs(2)).is_ok());
    let _ = ctx2.send_replace(true);
    assert!(wh.join().expect("worker").is_none());
    let _ = cdtx.send(());
    ch.join().unwrap();
    let state = Arc::new((Mutex::new((0usize, 0usize, false)), Condvar::new()));
    let (mut cs, mut hs) = (Vec::new(), Vec::new());
    for i in 0..6 {
        let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
        let u = format!("http://{}", ln.local_addr().unwrap());
        cs.push(conn(&format!("p{i}"), "remote", &format!("P{i}"), &u));
        let (st, once) = (Arc::clone(&state), AtomicBool::new(false));
        hs.push(std::thread::spawn(move || {
            for body in [
                format!(r#"{{"install_id":"i{i}"}}"#),
                r#"{"profiles":[]}"#.into(),
            ] {
                let mut s = crate::tests::accept_request(&ln);
                let _ = read_head(&mut s);
                if !once.swap(true, Ordering::SeqCst) {
                    let (m, cv) = &*st;
                    let mut g = m.lock().unwrap();
                    g.0 += 1;
                    g.1 = g.1.max(g.0);
                    if g.0 == 4 {
                        g.2 = true;
                        cv.notify_all();
                    }
                    while !g.2 {
                        g = cv.wait_timeout(g, Duration::from_secs(2)).unwrap().0;
                        if !g.2 {
                            break;
                        }
                    }
                    g.0 -= 1;
                }
                let n = body.len();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = s.write_all(resp.as_bytes());
            }
        }));
    }
    let cr = en(p1, "local", LOC, &cs);
    for h in hs {
        h.join().expect("peer");
    }
    let peak = state.0.lock().unwrap().1;
    assert!(!cr.partial && cr.sources.len() == 7 && (1..=4).contains(&peak));
}
#[gpui::test]
fn keychain_guard_and_projection_and_pending_profile(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        crate::globals::register_globals(cx, crate::RuntimeOptions::default(), None);
        let mut client = Client::new(tx);
        let mut conn0 = Connection::default();
        (conn0.url, conn0.token) = ("http://127.0.0.1:18644".into(), "tok".into());
        client.connect(conn0);
        client.event(Event::Connecting("dialing".into()));
        client.event(Event::Connected);
        let mut roster_id = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == "profiles.list"
            {
                roster_id = Some(id);
            }
        }
        let p_json = json!({"profiles": [
            {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
            {"name": "alpha", "last_session": null, "canonical_session": null, "worker_session": null}
        ]});
        client.event(Event::Result { id: roster_id.expect("profiles.list"), result: Ok(p_json) });
        cx.set_global(ProtocolClientGlobal(client));
    });
    while rx.try_recv().is_ok() {}
    let (b, o) = (LoadedWorkspace::empty(None), ROpts::default());
    let m = ConnectionMode::Connected;
    let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(b, m, o, cx));
    win.update(cx, |ws, window, cx| {
        let (mut shell, mut loaded) = (ShellState::default(), LoadedWorkspace::empty(None));
        let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
        let p = |c: &str, l: &str| src(c, l, true, &["default", "alpha"]);
        let roster =
            build_fleet_roster(&[p("local", "This device"), p("studio", "Studio")], "local");
        live.cached_fleet_roster = Some(roster.clone());
        live.pending_fleet_profile = Some("alpha".into());
        let cl = &cx.global::<ProtocolClientGlobal>().0;
        project_client(cl, &mut live, &mut loaded, &mut shell);
        assert!(loaded.sidebar.fleet_groups.len() == 1);
        assert_eq!(loaded.sidebar.fleet_groups[0].agents.len(), 2);
        live.reset_for_offline();
        project_client(cl, &mut live, &mut loaded, &mut shell);
        assert!(live.pending_fleet_profile.is_none() && loaded.sidebar.fleet_groups.is_empty());
        ff::apply_fleet_roster(ws, roster.clone(), cx);
        let before = ws.shell.toasts.len();
        let key = encode_fleet_agent_target("studio", "alpha");
        let up = ws.secondary.upstream();
        let stop = up.begin_oauth_attempt();
        up.queue_connection_apply(Default::default());
        ws.handle_sidebar_action(SidebarAction::SelectAgent(key), window, cx);
        let none = ws.secondary.upstream().take_pending_connection_apply();
        assert!(stop.load(Ordering::Acquire) && none.is_none());
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 1);
        assert!(ws.workspace.connection_id == "local" && ws.shell.toasts.len() == before + 1);
        assert!(ws.connection_mode == ConnectionMode::Connected && rx.try_recv().is_err());
        ws.sync_roster_snapshot(window, cx);
        let snap = ws.secondary.upstream().get_roster_snapshot().expect("snap");
        assert_eq!(snap["agents"].as_array().expect("agents").len(), 4);
        ff::refresh_fleet_roster_if_stale(ws, window, cx, true);
        macro_rules! b { ($($t:tt)*) => { $($t)* }; }
        b! { ff::refresh_fleet_roster_if_stale_with(ws, window, cx, false, |_| panic!("fresh")); let calls = std::cell::Cell::new(0usize); let cnt = |_: &GatewayPortalUpstream| { calls.set(calls.get() + 1); (Vec::new(), None) }; ff::refresh_fleet_roster_if_stale_with(ws, window, cx, true, cnt); ws.live.cached_fleet_roster.as_mut().unwrap().sources[0].connection_id = "other".into(); ff::refresh_fleet_roster_if_stale_with(ws, window, cx, false, cnt); assert_eq!(calls.get(), 2); ff::apply_fleet_roster(ws, roster, cx); }
        let (id, g0) = (cx.entity_id(), ws.live.connection_generation);
        let n =
            |w: &WingsWorkspace| w.live.cached_fleet_roster.as_ref().map(|r| r.agents.len());
        let (tx1, rx1) = ff::begin_in_flight(id, g0);
        ws.live.fleet_roster_in_flight = true;
        assert!(ff::cancel_in_flight_if(id, |c| c == g0) && *rx1.borrow());
        let (tx2, _rx2) = ff::begin_in_flight(id, g0);
        let alt =
            build_fleet_roster(&[src("local", "This device", true, &["default"])], "local");
        let k = ff::flight_key(id);
        ff::finish_fetch(ws, g0, ff::InFlightGuard(k, tx1), Some(alt.clone()), cx);
        assert!(ws.live.fleet_roster_in_flight && n(ws) == Some(4));
        ff::finish_fetch(ws, g0, ff::InFlightGuard(k, tx2), Some(alt), cx);
        assert!(!ws.live.fleet_roster_in_flight && n(ws) == Some(1));
        let (_tx, rx_in) = ff::begin_in_flight(id, g0);
        std::thread::spawn(move || {
            let (t, _) = ff::begin_in_flight(id, g0);
            drop(ff::InFlightGuard(ff::flight_key(id), t));
        })
        .join()
        .unwrap();
        assert!(!*rx_in.borrow());
        ws.live.fleet_roster_in_flight = true;
        ws.live.connection_generation += 1;
        ws.sync_roster_snapshot(window, cx);
        assert!(!ws.live.fleet_roster_in_flight && *rx_in.borrow());
        ws.token_input
            .update(cx, |i, cx| i.set_text("tok-card-sec-2", cx));
        open_machines_prompt(ws, "box tok-card-sec-2", window, cx);
        let tm = ws.shell.toasts.last().and_then(|t| t.message.as_deref());
        assert!(tm.is_some_and(|m| !m.contains("tok-card-sec-2") && m.contains("[redacted]")));
        ws.workspace.composer.text = "keep-default-draft".into();
        ws.live.pending_fleet_profile = Some("alpha".into());
        assert!(maybe_switch_pending_profile(ws, window, cx));
        let cl = &cx.global::<ProtocolClientGlobal>().0;
        assert!(ws.live.pending_fleet_profile.is_none() && cl.profile() == "alpha");
        assert_eq!(cl.tabs[0].draft, "keep-default-draft");
    })
    .expect("gpui test");
}
#[test]
fn fleet_display_name_respects_display_name_from_machine() {
    crate::install_test_guards();
    let mut remote_auto = fag("studio", "default", "default-studio");
    (remote_auto.connection_kind, remote_auto.display_name) =
        ("remote".into(), Some("Studio Box".into()));
    remote_auto.display_name_from_machine = true;
    assert_eq!(fleet_display_name(&remote_auto), "Hermes");

    let mut remote_ops = fag("studio", "ops", "ops");
    (remote_ops.connection_kind, remote_ops.display_name) =
        ("remote".into(), Some("Studio Ops".into()));
    remote_ops.display_name_from_machine = true;
    assert_eq!(fleet_display_name(&remote_ops), "ops");

    let mut remote_explicit = fag("studio", "ops", "ops");
    (
        remote_explicit.connection_kind,
        remote_explicit.display_name,
    ) = ("remote".into(), Some("Ops Lead".into()));
    assert_eq!(fleet_display_name(&remote_explicit), "Ops Lead");

    let mut local_auto = fag("local", "default", "default");
    (local_auto.connection_kind, local_auto.display_name) = ("local".into(), Some("Mac".into()));
    local_auto.display_name_from_machine = true;
    assert_eq!(fleet_display_name(&local_auto), "Mac");
}

#[gpui::test]
fn released_workspaces_are_removed_from_fleet_target_map(cx: &mut gpui::TestAppContext) {
    use crate::fixture_loader::LoadedWorkspace;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    crate::install_test_guards();
    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    let mut targets = TargetKeyMap::new();
    targets.insert("remote-1".into(), (1, 1));
    let before = target_map_len();
    let main = cx.add_window(|_, cx| {
        let ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts.clone(),
            cx,
        );
        crate::nav_history::attach(&ws, cx);
        ws
    });
    let main_id = main.entity(cx).unwrap().entity_id();
    let tid = std::thread::current().id();
    let _ = merge_transient_roster((tid, main_id), None, FleetRoster::default(), &targets);
    for _ in 0..15 {
        let win = cx.add_window(|_, cx| {
            let ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            );
            crate::nav_history::attach(&ws, cx);
            ws
        });
        let wid = win.entity(cx).unwrap().entity_id();
        let _ = merge_transient_roster((tid, wid), None, FleetRoster::default(), &targets);
        let _ = win.update(cx, |_, w, _| w.remove_window());
        cx.run_until_parked();
    }
    let after = target_map_len();
    let _ = main.update(cx, |_, w, _| w.remove_window());
    cx.run_until_parked();
    assert_eq!(
        after - before,
        1,
        "only the live main workspace should remain in fleet TARGET_MAP"
    );
}
