use super::{MAX_IMAGE, inspect_attachment_path};
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace as Lw, globals::register_globals};
use std::fs::{self, File};
use std::sync::atomic::{AtomicUsize, Ordering};
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_protocol::core::attachments::MAX_FILE;
static SEQ: AtomicUsize = AtomicUsize::new(0);
struct TempDir(super::PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn inspect_attachment_path_handles_files_dirs_and_rejects_symlinks() {
    install_test_guards();
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("wings-att-{}-{id}", std::process::id()));
    let _guard = TempDir(root.clone());
    let sub = root.join("dir");
    fs::create_dir_all(&sub).unwrap();
    let (file, note) = (root.join("shot.png"), root.join("note.txt"));
    assert!(fs::write(&file, b"12345").is_ok() && fs::write(&note, b"hi").is_ok());
    let f = inspect_attachment_path;
    let (img, txt) = (f(&file).unwrap(), f(&note).unwrap());
    assert!(img.label == "shot.png" && img.is_image && img.size_bytes == 5);
    assert!(img.mime == "image/png" && !txt.is_image && txt.size_bytes == 2);
    assert!(f(&sub).is_none() && f(&root.join("missing.png")).is_none());
    for (name, len, ok) in [
        ("cap.png", MAX_IMAGE as u64, true),
        ("big.png", MAX_IMAGE as u64 + 1, false),
        ("big.svg", MAX_FILE as u64 + 1, false),
        ("big.txt", MAX_FILE as u64 + 1, false),
    ] {
        let p = root.join(name);
        File::create(&p).unwrap().set_len(len).unwrap();
        assert_eq!(inspect_attachment_path(&p).is_some(), ok, "{name} {len}");
    }
    #[cfg(unix)]
    {
        let (bad, miss) = (root.join("bad\nname.png"), root.join("missing.txt"));
        assert!(fs::write(&bad, b"x").is_ok() && f(&bad).is_none());
        for (d, s) in [
            ("link.png", file),
            ("link-dir", sub),
            ("dangling.txt", miss),
        ] {
            std::os::unix::fs::symlink(&s, root.join(d)).unwrap();
            assert!(inspect_attachment_path(&root.join(d)).is_none(), "{d}");
        }
    }
}
#[gpui::test]
fn attach_paths_and_cross_agent_mutations_stay_consistent(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("wings-mut-{}-{id}", std::process::id()));
    let _guard = TempDir(root.clone());
    fs::create_dir_all(&root).unwrap();
    let pic = root.join("ok.png");
    fs::write(&pic, b"png").unwrap();
    let d = env!("CARGO_MANIFEST_DIR");
    let p = format!("{d}/../../fixtures/golden-state.json");
    let mut base = Lw::load_from_path(p.as_ref()).unwrap();
    let has = |w: &Lw, s: &str| w.sidebar.clusters.iter().any(|c| c.parent.id == s);
    let created = base.create_new_chat(None);
    assert!(base.select_agent("bot-agent", None) && base.select_agent("primary-agent", None));
    assert!(has(&base, &created));
    let branched = base.branch_session(Some("bot-chat-001"), None, None);
    assert!(base.active_profile == "bot-agent" && has(&base, &branched));
    for target in [Some("missing"), None] {
        base.select_session(Some("chat-rich"), None);
        assert_eq!(base.sidebar.selected_session_id(), Some("chat-rich"));
        base.select_session(target, None);
        let none = base.sidebar.selected_session_id().is_none();
        assert!(base.active_session_id.is_none() && none);
    }
    assert!(base.transcript.messages.is_empty() && base.select_agent("primary-agent", None));
    let (opts, mode) = (RuntimeOptions::default(), ConnectionMode::Fixture);
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, mode, opts, cx));
    let draft = "  keep\nexact  ".to_owned();
    let (pic2, d2) = (pic.clone(), draft.clone());
    let has_title = |l: &[super::Bc]| {
        l.iter()
            .any(|c| c.parent.id == "bot-chat-001" && c.parent.title == "Bot Renamed")
    };
    win.update(cx, |ws, _, cx| {
        ws.workspace.composer.dragging = true;
        ws.handle_composer_action(ComposerAction::DropFiles(vec![]), cx);
        assert!(!ws.workspace.composer.dragging);
        let cp = &mut ws.workspace.composer;
        (cp.text, cp.dragging, cp.open_menu) = (d2, true, ComposerMenu::Model);
        ws.handle_composer_action(ComposerAction::DropFiles(vec![pic2]), cx);
        let cp = &ws.workspace.composer;
        assert!(!cp.dragging && cp.open_menu == ComposerMenu::None);
        ws.rename_sidebar_session_for("bot-chat-001", "Bot Renamed", None);
        let bc = &ws.workspace.agent("bot-agent").unwrap().clusters;
        assert!(has_title(&ws.workspace.sidebar.agent_clusters["bot-agent"]) && has_title(bc));
    })
    .unwrap();
    cx.run_until_parked();
    win.update(cx, |ws, _, cx| {
        let cp = &ws.workspace.composer;
        assert!(cp.text == draft && cp.attachments.len() == 1);
        ws.remove_composer_attachment(cp.attachments[0].id.clone(), cx);
        let cp = &ws.workspace.composer;
        assert!(cp.attachments.is_empty() && cp.text == draft);
        ws.attach_paths(vec![pic], cx);
        ws.connection_mode = ConnectionMode::Connected;
    })
    .unwrap();
    cx.run_until_parked();
    let n = win.read_with(cx, |w, _| w.workspace.composer.attachments.len());
    assert_eq!(n.unwrap(), 0);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = wings_protocol::core::Client::new(tx);
    let mut c = wings_protocol::api::Connection::default();
    (c.url, c.profile) = ("https://gw.example.test".into(), "bot-agent".into());
    client.connect(c);
    client.phase = super::Phase::Online;
    let (id, title, detail) = ("shared".into(), "Bot Orig".into(), String::new());
    let sess = wings_protocol::core::Session {
        id,
        title,
        detail,
        busy: false,
        active_at: 0.0,
    };
    client.sessions.push(sess);
    cx.update(|cx| cx.set_global(super::Pcg(client)));
    win.update(cx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        ws.workspace.active_profile = "bot-agent".into();
        let row = |p: &str, t: &str| {
            let mut s = wings_protocol::sidebar_model::SidebarSession::default();
            (s.id, s.profile, s.title) = ("shared".into(), Some(p.into()), Some(t.into()));
            s
        };
        let kp: (String, String) = ("primary-agent".into(), "p1".into());
        let kb: (String, String) = ("bot-agent".into(), "p1".into());
        let m = &mut ws.live.cached_project_sessions;
        m.insert(kp.clone(), vec![row("primary-agent", "Pri Orig")]);
        m.insert(kb.clone(), vec![row("bot-agent", "Bot Orig")]);
        ws.apply_live_session_title("primary-agent", "shared", "Pri New", cx);
        let m = &ws.live.cached_project_sessions;
        let (p, b) = (m[&kp][0].title.as_deref(), m[&kb][0].title.as_deref());
        assert!(p == Some("Pri New") && b == Some("Bot Orig"));
        assert!(cx.global::<super::Pcg>().0.sessions[0].title == "Bot Orig");
    })
    .unwrap();
}
#[gpui::test]
fn finish_live_rename_redacts_token_and_guards_stale_state(cx: &mut gpui::TestAppContext) {
    use {super::Sme::Failed, ConnectionMode as CM};
    install_test_guards();
    let (base, opts) = (Lw::empty(None), RuntimeOptions::default());
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, CM::Connected, opts, cx));
    win.update(cx, |ws, _, cx| {
        let mut c = wings_protocol::api::Connection::default();
        let mut r = wings_overview::model::RoutineRowModel::default();
        (c.url, c.token) = ("https://gw.example.test".into(), "tok-conn-55".into());
        (ws.live.connection_generation, r.id, r.enabled) = (4, "r1".into(), true);
        ws.secondary.upstream().set_connection(Some(c));
        let ti = &ws.token_input;
        ti.update(cx, |i, cx| i.set_text("tok-bare-77", cx));
        let pins = ws.live.cached_pinned.entry("default".into()).or_default();
        pins.insert("s".into());
        ws.workspace.overview.routines.push(r);
        let raw = "http: Bearer tok-hdr-88 tok-bare-77 tok-conn-55";
        let run = |ws: &mut WingsWorkspace, g, e: &str, cx: &mut _| {
            ws.finish_live_rename(g, ("default", "s", "N".into()), Err(Failed(e.into())), cx);
            crate::pin_sync_glue::finish_pin_err(ws, g, ("default", "s", true), e, cx);
            ws.finish_routine_err(g, ("default", "r1", false), e, cx);
        };
        for (mode, g) in [(CM::Connected, 3), (CM::Fixture, 4)] {
            ws.connection_mode = mode;
            run(ws, g, raw, cx);
        }
        assert!(ws.shell.toasts.is_empty() && ws.workspace.overview.routines[0].enabled);
        assert!(ws.live.cached_pinned["default"].contains("s"));
        ws.connection_mode = CM::Connected;
        run(ws, 4, raw, cx);
        let want = "Rename failed|Pin update failed|Routine update failed".split('|');
        assert_eq!(ws.shell.toasts.len(), 3);
        for (t, title) in ws.shell.toasts.iter().zip(want) {
            let m = t.message.as_deref().unwrap_or("");
            let bad = ["tok-bare-77", "tok-hdr-88", "tok-conn-55"];
            let ok = bad.iter().all(|s| !m.contains(s));
            assert!(t.title == title && m.contains("[redacted]") && ok, "{m}");
        }
        let r0 = ws.workspace.overview.routines[0].enabled;
        assert!(!ws.live.cached_pinned["default"].contains("s") && !r0);
        ws.shell.toasts.clear();
        run(ws, 4, "  ", cx);
        let none = ws.shell.toasts.iter().all(|t| t.message.is_none());
        assert!(ws.shell.toasts.len() == 3 && none);
    })
    .unwrap();
}
