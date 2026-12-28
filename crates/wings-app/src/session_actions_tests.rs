use super::{archive_undo, export_filename, export_transcript_markdown};
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};
use gpui::VisualTestContext as Vcx;
use gpui::{BorrowAppContext, Focusable, KeyDownEvent, Keystroke, ReadGlobal};
use serde_json::{Value, json};
use std::time::Instant;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{AttachmentChip, ComposerAction as CA, ComposerMenu as Menu};
use wings_i18n::generated::strings as s;
use wings_overview::model::OverviewAction as OA;
use wings_protocol::api::Command;
use wings_protocol::core::{Client, Phase, chat::Question};
use wings_shell::model::{NavDestination as ND, ShellAction as ShA, ToastTone as TT};
use wings_sidebar::model::SidebarAction as SA;
use wings_transcript::model::{
    ApprovalCardModel as Acm, MessageRole as MR, TranscriptAction as TA, TranscriptMessage as TM,
};
use wings_ui::{Theme, ThemeSkin};
type Tac = gpui::TestAppContext;
type Win = gpui::WindowHandle<Ws>;
fn key(k: &'static str) -> KeyDownEvent {
    let mut keystroke = Keystroke::parse(k).expect("key");
    keystroke.key_char = Some(k.into());
    KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    }
}
fn last_toast(ws: &Ws) -> (&str, Option<&str>, TT) {
    let t = ws.shell.toasts.last().expect("toast");
    (&t.title, t.message.as_deref(), t.tone)
}
fn take_rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> Option<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, params } if method == want => Some((id, params)),
        _ => None,
    })
}
fn open_ws(cx: &mut Tac, base: Lw, mode: CM, cli: Option<Client>) -> Win {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(Pcg(c));
        }
    });
    cx.add_window(|_, cx| Ws::from_loaded(base, mode, opts, cx))
}
#[test]
fn export_markdown_formats_roles_and_untitled() {
    let want = "# Plan\n\n**You:** Hi\n\n**Assistant:** Yo\n\n**System:** Ok\n";
    let (wr, mk) = (super::write_export_markdown, |(role, c): (MR, &str)| {
        let mut m = TM::default();
        (m.role, m.content) = (role, c.into());
        m
    });
    install_test_guards();
    let ms: Vec<_> = [(MR::User, "Hi"), (MR::Assistant, "Yo "), (MR::System, "Ok")]
        .map(mk)
        .into();
    assert_eq!(export_transcript_markdown(" Plan ", &ms), want);
    assert_eq!(export_transcript_markdown(" ", &[]), "# Untitled chat\n");
    assert_eq!(export_filename("My Chat!", "s1"), "my-chat.md");
    let dir = std::env::temp_dir().join(format!("wings-sa-exp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("chat.md");
    wr(&out, want).unwrap();
    let slash = std::path::PathBuf::from(format!("{}/sub/", dir.display()));
    assert!(std::fs::read_to_string(&out).unwrap() == want && wr(&slash, "x").is_err());
    assert!(wr(&dir, "x").is_err() && wr(std::path::Path::new("r.md"), "x").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let md = std::fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(md, 0o600);
        let p = |n| dir.join(n);
        let (tgt, lk, dlk, ld) = (p("t"), p("lk"), p("dlk"), p("ld"));
        std::fs::write(&tgt, "keep").unwrap();
        for (a, b) in [(&tgt, &lk), (&p("miss"), &dlk), (&dir, &ld)] {
            symlink(a, b).unwrap();
        }
        assert!(wr(&lk, "p").is_err() && std::fs::read_to_string(&tgt).unwrap() == "keep");
        assert!(wr(&dlk, "p").is_err() && wr(&ld.join("x.md"), "p").is_err());
        assert!(wr(&ld.join(".").join("x.md"), "p").is_err());
    }
    let _ = std::fs::remove_dir_all(&dir);
}
#[gpui::test]
fn focus_context_menu_overview_and_attachments(cx: &mut gpui::TestAppContext) {
    let mut base = Lw::empty(None);
    let (a, b) = (base.create_new_chat(None), base.create_new_chat(None));
    let win = open_ws(cx, base, CM::Fixture, None);
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_composer_action_in(CA::Focus, w, cx);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.handle_sidebar_action(SA::ToggleSearch, w, cx);
        assert!(
            ws.workspace.sidebar.search_open && crate::chat_search::input::is_focused(ws, w, cx)
        );
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.simulate_input("q");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.sidebar.search_query, "q");
        ws.handle_composer_action_in(CA::ToggleMenu(Menu::Model), w, cx);
        ws.handle_key_down(&key("m"), w, cx);
        let cp = &ws.workspace.composer;
        assert!(cp.open_menu == Menu::Model && ws.focus.is_focused(w));
        assert_eq!(cp.model_filter, "m");
        ws.handle_sidebar_action(SA::CopySessionId(a.clone()), w, cx);
        let clip = cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(clip.as_deref(), Some(a.as_str()));
        assert_eq!(last_toast(ws), ("Copied", Some(a.as_str()), TT::Success));
        ws.handle_sidebar_action(SA::OpenSessionInNewTab(a.clone()), w, cx);
        assert_eq!(ws.shell.active_tab().map(|t| &t.id), Some(&a));
        ws.handle_sidebar_action(SA::OpenSessionInNewWindow(b), w, cx);
        assert_eq!(last_toast(ws), ("Opened in new window", None, TT::Neutral));
        ws.handle_sidebar_action(SA::ToggleUnread(a.clone()), w, cx);
        assert!(ws.workspace.sidebar.is_session_unread(&a));
        ws.handle_sidebar_action(SA::ExportSession(a.clone()), w, cx);
        assert_eq!(last_toast(ws), ("Export unavailable", None, TT::Neutral));
        ws.handle_sidebar_action(SA::ArchiveSession(a.clone()), w, cx);
        let gone = !ws.workspace.sessions.contains_key(&a);
        let has_c = ws
            .workspace
            .sidebar
            .clusters
            .iter()
            .any(|c| c.parent.id == a);
        assert!(gone && !has_c);
        assert_eq!(last_toast(ws), ("Archived", None, TT::Success));
        let n = ws.shell.toasts.len();
        ws.handle_sidebar_action(SA::UnarchiveSession("s-fix".into()), w, cx);
        assert_eq!(ws.shell.toasts.len(), n);
        let cp = &mut ws.workspace.composer;
        cp.text = "See".into();
        let (id, label, mime) = ("a1".into(), "a.md".into(), "text/plain".into());
        let (is_image, size_bytes) = (false, 512);
        let chip = AttachmentChip {
            id,
            label,
            is_image,
            size_bytes,
            mime,
        };
        cp.attachments.push(chip);
        ws.submit_composer_draft(cx);
        assert_eq!(ws.workspace.transcript.messages[0].attachments.len(), 1);
        use crate::workspace_actions::browser_pane::RightPaneMode as RM;
        for (act, nav, mode) in [
            (OA::SelectRoutine("r1".into()), ND::Routines, RM::Closed),
            // OpenItem routes through right_panel::open_overview_item (never jumping to Library).
            (OA::OpenItem("doc-1".into()), ND::Routines, RM::Closed),
            (OA::StartScreen, ND::Chats, RM::BotScreen),
        ] {
            ws.handle_overview_action(act, w, cx);
            assert_eq!((ws.shell.active_nav, ws.browser_pane.mode), (nav, mode));
        }
        ws.handle_transcript_action_in(TA::OpenAttachment("f-1".into()), w, cx);
        assert_eq!(ws.shell.active_nav, ND::Library);
    })
    .expect("verify actions");
}
#[gpui::test]
fn live_offline_guards_and_online_archive_rest(cx: &mut gpui::TestAppContext) {
    use archive_undo::tests::{self as ht, MockServer};
    let (srv, rel) = MockServer::start_action_script();
    let (tx, mut rx) = unbounded_channel();
    let win = open_ws(cx, Lw::empty(None), CM::Disconnected, Some(Client::new(tx)));
    let mut vcx = Vcx::from_window(win.into(), cx);
    let nt = |c: &mut Vcx| win.read_with(c, |ws, _| ws.shell.toasts.len()).unwrap();
    let res = win.update(&mut vcx, |ws, w, cx| {
        let (eid, sid) = (cx.entity_id(), ws.workspace.create_new_chat(None));
        archive_undo::clear_window(eid);
        ws.workspace.composer.text = "Keep me".into();
        let ci = ws.composer_input.clone();
        ci.update(cx, |i, c| i.set_text("Keep me", c));
        ws.submit_composer_draft(cx);
        assert!(ws.workspace.composer.text == "Keep me" && ci.read(cx).text() == "Keep me");
        let m1 = "Connect to a Hermes server to send messages";
        assert_eq!(last_toast(ws), (m1, None, TT::Neutral));
        ws.start_new_chat(w, cx);
        assert_eq!(last_toast(ws).0, "Connect to a Hermes server first");
        ws.handle_sidebar_action(SA::ArchiveSession(sid.clone()), w, cx);
        assert!(ws.workspace.sessions.contains_key(&sid));
        ws.handle_sidebar_action(SA::UnarchiveSession("s-old".into()), w, cx);
        let mu = Some("Connect to a gateway to restore this chat.");
        assert!(last_toast(ws) == ("Unarchive failed", mu, TT::Warning));
        assert!(!ht::drain_no_archive_rpc(&mut rx, "session.list"));
        (ws.connection_mode, ws.live.connection_generation) = (CM::Connected, 3);
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        ws.handle_sidebar_action(SA::ArchiveSession(sid.clone()), w, cx);
        assert_eq!(last_toast(ws).1, Some("Gateway HTTP client is not ready."));
        ht::bind_http(ws, &srv.url, "tok-conn-77");
        let cp = &mut ws.workspace.composer;
        (cp.open_menu, cp.model_filter_open) = (Menu::Model, true);
        (cp.model_filter_selected, cp.model_cursor) = (true, Some(1));
        ws.submit_live_draft(cx);
        let cp = &ws.workspace.composer;
        assert!(cp.open_menu == Menu::None && !cp.model_filter_open);
        assert!(!cp.model_filter_selected && cp.model_cursor.is_none());
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(SA::ArchiveSession(sid.clone()), w, cx);
        (eid, sid)
    });
    let (eid, sid) = res.unwrap();
    srv.expect_default_patch(&sid, true);
    ht::wait_until(&mut vcx, |c| nt(c) == 1);
    let mk = |s: &str, p: &str| archive_undo::ArchiveUndoEntry::live(s.into(), p.into(), 3);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        let fps = &mut ws.live.fetched_project_sessions;
        fps.insert(("default".into(), "p1".into()));
        let ti = &ws.token_input;
        ti.update(cx, |i, c| i.set_text("tok-unarch-77", c));
        archive_undo::clear_window(eid);
        archive_undo::push_entry(eid, mk("s-old", "default"));
        archive_undo::push_entry(eid, mk("s-old", "other"));
        ws.handle_sidebar_action(SA::UnarchiveSession("s-old".into()), w, cx);
    });
    srv.expect_default_patch("s-old", false);
    ht::wait_until(&mut vcx, |c| nt(c) == 2);
    let left = archive_undo::pop_matching(eid, 3, true).map(|e| (e.profile, e.session_id));
    let no_undo = |g| !archive_undo::has_matching(eid, g, true);
    let listed = ht::drain_no_archive_rpc(&mut rx, "session.list");
    assert!(listed && left == Some(("other".into(), "s-old".into())));
    let _ = win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.live.fetched_project_sessions.is_empty() && no_undo(3));
        assert_eq!(last_toast(ws), ("Restored", None, TT::Success));
        archive_undo::push_entry(eid, mk("s-err", "default"));
        ws.handle_sidebar_action(SA::UnarchiveSession("s-err".into()), w, cx);
    });
    srv.skip_pair();
    ht::wait_until(&mut vcx, |c| nt(c) == 3);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        let kept = archive_undo::pop_matching(eid, 3, true);
        assert!(kept.is_some_and(|e| e.session_id == "s-err") && no_undo(3));
        assert!(last_toast(ws).0 == "Unarchive failed" && last_toast(ws).2 == TT::Warning);
        let red = archive_undo::sanitize_live_error(ws, "boom tok-unarch-77 tok-conn-77", cx);
        assert_eq!(red.as_deref(), Some("boom [redacted] [redacted]"));
        ws.handle_sidebar_action(SA::UnarchiveSession("s-cfl".into()), w, cx);
    });
    srv.skip_pair();
    ht::wait_until(&mut vcx, |c| nt(c) == 4);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        let cm = "This chat changed on the server. Try again.";
        assert_eq!(last_toast(ws).1, Some(cm));
        ws.handle_sidebar_action(SA::UnarchiveSession("s-stale".into()), w, cx);
    });
    srv.skip_pair();
    let _ = win.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 4);
    rel.send(()).unwrap();
    srv.finish();
    ht::settle(&mut vcx);
    assert!(nt(&mut vcx) == 4 && no_undo(4) && !ht::drain_no_archive_rpc(&mut rx, "x"));
    archive_undo::clear_window(eid);
}
#[gpui::test]
fn composer_settings_and_palette_commands(cx: &mut gpui::TestAppContext) {
    let win = open_ws(cx, Lw::empty(None), CM::Fixture, None);
    win.update(cx, |ws, w, cx| {
        let root = ws.focus.clone();
        let (vr, mr) = ("/settings?tab=config:voice", "/settings?tab=config:model");
        let cases = [
            (Menu::More, CA::OpenVoiceSettings, vr, true),
            (Menu::Model, CA::OpenModelSettings, mr, false),
        ];
        for (menu, act, route, back) in cases {
            ws.workspace.composer.open_menu = menu;
            ws.handle_composer_action_in(act, w, cx);
            assert!(ws.workspace.composer.open_menu == Menu::None);
            assert!(ws.shell.active_nav == ND::Settings);
            assert_eq!(ws.secondary.status(cx).route.as_deref(), Some(route));
            if back {
                w.focus(&root, cx);
                ws.navigate_to(ND::Chats, Instant::now(), w, cx);
                assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
            }
        }
        ws.workspace.composer.open_menu = Menu::Model;
        ws.handle_composer_action(CA::OpenModelSettings, cx);
        assert_eq!(ws.workspace.composer.open_menu, Menu::None);
        let (m0, cmd) = (ws.theme.mode, |s: &str| ShA::RunCommand(s.into()));
        ws.handle_shell_action(cmd("cmd:skin-noir"), w, cx);
        let noir = ThemeSkin::Noir;
        assert!(ws.skin == "noir" && ws.secondary.skin == "noir" && ws.theme.mode == m0);
        assert!(ws.theme.skin() == noir && Theme::global(cx).skin() == noir);
        ws.handle_shell_action(cmd("cmd:toggle-theme"), w, cx);
        assert!(ws.theme.mode != m0 && Theme::global(cx).mode == ws.theme.mode);
        assert!(ws.skin == "noir" && ws.theme.skin() == noir);
        let m1 = ws.theme.mode;
        for (c, slug, sk) in [
            ("cmd:skin-mono", "mono", ThemeSkin::Mono),
            ("cmd:skin-portal", "portal", ThemeSkin::Portal),
        ] {
            ws.handle_shell_action(cmd(c), w, cx);
            assert!(ws.skin == slug && Theme::global(cx).skin() == sk && ws.theme.mode == m1);
        }
        for c in ["cmd:connections", "cmd:open-settings"] {
            ws.handle_shell_action(cmd(c), w, cx);
            assert_eq!(ws.shell.active_nav, ND::Settings);
        }
    })
    .expect("verify shell, composer, and palette commands");
}
#[gpui::test]
fn approve_session_live_palette_and_chats_focus(cx: &mut gpui::TestAppContext) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    (client.tabs[0].chat.id, client.tabs[0].chat.generation) = ("sess-1".into(), 1);
    let data = json!({"kind":"command","command":"ls","choices":["once","session","deny"]});
    let (id, generation, approval) = (json!("q1"), Some(1), true);
    let (answer, answers, waiting) = (String::new(), Value::Null, false);
    let q = Question {
        id,
        generation,
        approval,
        data,
        answer,
        answers,
        waiting,
    };
    client.tabs[0].chat.questions.push_back(q);
    let win = open_ws(cx, Lw::empty(None), CM::Fixture, Some(client));
    win.update(cx, |ws, w, cx| {
        let mk = |id: &str| {
            let mut m = TM::default();
            let mut a = Acm::default();
            (m.id, m.role, a.id) = (format!("m-{id}"), MR::Assistant, id.into());
            a.facts.allow_session = true;
            m.approval = Some(a);
            m
        };
        let tr = &mut ws.workspace.transcript;
        tr.messages.extend([mk("ap-1"), mk("ap-2")]);
        ws.handle_transcript_action(TA::ApproveSession("ap-1".into()), cx);
        let ms = &ws.workspace.transcript.messages;
        assert!(ms[0].approval.is_none() && ms[1].approval.is_some());
        ws.connection_mode = CM::Connected;
        let dec = cx.global::<Pcg>().0.decision().expect("decision");
        ws.live.approval_decisions.insert("ap-2".into(), dec);
        ws.handle_transcript_action(TA::ApproveSession("ap-2".into()), cx);
        let r = take_rpc(&mut rx, "approval.respond").unwrap().1;
        assert_eq!(r["choice"], "session");
        let has_ap2 = |m: &TM| m.approval.as_ref().is_some_and(|a| a.id == "ap-2");
        assert!(!ws.workspace.transcript.messages.iter().any(has_ap2));
        let (root, now) = (ws.focus.clone(), Instant::now());
        ws.navigate_to(ND::Settings, now, w, cx);
        w.focus(&root, cx);
        ws.navigate_to(ND::Chats, now, w, cx);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.workspace.sidebar.search_focused = true;
        ws.navigate_to(ND::Chats, now, w, cx);
        assert!(ws.workspace.sidebar.search_focused && ws.focus.is_focused(w));
        ws.workspace.sidebar.search_focused = false;
        ws.handle_shell_action(ShA::RunCommand("cmd:connect".into()), w, cx);
        assert_eq!(ws.shell.active_nav, ND::Settings);
        ws.handle_shell_action(ShA::RunCommand("cmd:disconnect".into()), w, cx);
        assert_eq!(ws.connection_mode, CM::Disconnected);
        let mut m = TM::default();
        (m.id, m.role, m.content) = ("m-keep".into(), MR::User, "hi".into());
        ws.workspace.transcript.messages.push(m);
        ws.navigate_to(ND::Chats, now, w, cx);
        assert!(ws.focus.is_focused(w));
        ws.workspace.transcript.messages.clear();
        for act in [false, true] {
            ws.navigate_to(ND::Settings, now, w, cx);
            w.focus(&root, cx);
            if act {
                ws.handle_shell_action(ShA::RunCommand("cmd:connect".into()), w, cx);
                assert_eq!(ws.shell.active_nav, ND::Chats);
            } else {
                ws.navigate_to(ND::Chats, now, w, cx);
            }
            assert!(ws.gateway_input.read(cx).focus_handle(cx).is_focused(w));
        }
        ws.handle_shell_action(ShA::RunCommand("cmd:disconnect".into()), w, cx);
        assert_eq!(ws.shell.active_nav, ND::Settings);
    })
    .expect("verify approve_session, live palette, and focus return");
}

#[gpui::test]
fn delete_dismisses_toast_and_scoped_undo_targets_matching_entry(cx: &mut gpui::TestAppContext) {
    use crate::delete_modal::DeleteSessionState;
    let mut base = Lw::empty(Some("fixture".into()));
    let (s0, s1) = (base.create_new_chat(None), base.create_new_chat(None));
    let win = open_ws(cx, base, CM::Fixture, None);
    let mut vcx = Vcx::from_window(win.into(), cx);
    let eid = win
        .update(&mut vcx, |ws, w, cx| {
            let eid = cx.entity_id();
            archive_undo::clear_window(eid);
            ws.handle_sidebar_action(SA::ArchiveSession(s0.clone()), w, cx);
            let t0 = ws.shell.toasts.last().unwrap().clone();
            ws.handle_sidebar_action(SA::ArchiveSession(s1.clone()), w, cx);
            let t1 = ws.shell.toasts.last().unwrap().clone();
            let c0 = archive_undo::undo_archive_command(&t0.id);
            let c1 = archive_undo::undo_archive_command(&t1.id);
            assert!(t0.action_command.as_deref() == Some(c0.as_str()));
            assert!(t1.action_command.as_deref() == Some(c1.as_str()));

            // Deleting s1 dismisses s1's toast while preserving s0's toast.
            ws.delete = Some(DeleteSessionState::new(s1.clone(), "S1".into()));
            ws.confirm_delete_session(Some(w), cx);
            assert!(!ws.shell.toasts.iter().any(|t| t.id == t1.id));
            assert!(ws.shell.toasts.iter().any(|t| t.id == t0.id));

            // Stale scoped undo for deleted s1 must NOT restore s0.
            let n = ws.shell.toasts.len();
            ws.handle_shell_action(ShA::RunCommand(c1), w, cx);
            assert!(!ws.workspace.sessions.contains_key(&s0));
            assert_eq!(ws.shell.toasts.len(), n);

            // Empty suffix and unknown toast ID are safe no-ops (no Unknown command toast).
            for bad in [
                archive_undo::CMD_UNDO_ARCHIVE_PREFIX,
                "cmd:undo-archive:none",
            ] {
                ws.handle_shell_action(ShA::RunCommand(bad.into()), w, cx);
            }
            assert!(!ws.workspace.sessions.contains_key(&s0) && ws.shell.toasts.len() == n);

            // Archive a new s2 on top of s0, then click s0's scoped Undo -> restores s0 only.
            let s2 = ws.workspace.create_new_chat(None);
            ws.handle_sidebar_action(SA::ArchiveSession(s2.clone()), w, cx);
            let t2 = ws.shell.toasts.last().unwrap().clone();
            ws.handle_shell_action(ShA::RunCommand(c0), w, cx);
            assert!(ws.workspace.sessions.contains_key(&s0));
            assert!(!ws.workspace.sessions.contains_key(&s2));
            assert!(!ws.shell.toasts.iter().any(|t| t.id == t0.id));
            assert!(ws.shell.toasts.iter().any(|t| t.id == t2.id));

            // Backward-compatible bare `cmd:undo-archive` restores the remaining top entry s2.
            ws.handle_shell_action(
                ShA::RunCommand(archive_undo::CMD_UNDO_ARCHIVE.into()),
                w,
                cx,
            );
            assert!(ws.workspace.sessions.contains_key(&s2));
            assert!(!ws.shell.toasts.iter().any(|t| t.id == t2.id));
            eid
        })
        .unwrap();
    archive_undo::clear_window(eid);
}

#[gpui::test]
fn norm_profile_matches_archive_undo_dedup_remove_and_delete(cx: &mut gpui::TestAppContext) {
    use crate::delete_modal::finish_live_delete;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, None);
    let mut vcx = Vcx::from_window(win.into(), cx);
    let eid = win
        .update(&mut vcx, |ws, _, cx| {
            let eid = cx.entity_id();
            archive_undo::clear_window(eid);
            ws.live.connection_generation = 5;
            let mk = |s: &str, p: &str| archive_undo::ArchiveUndoEntry::live(s.into(), p.into(), 5);
            archive_undo::push_entry(eid, mk("s1", ""));
            archive_undo::push_entry(eid, mk("s1", "   "));
            archive_undo::push_entry(eid, mk("s1", " default "));
            archive_undo::push_entry(eid, mk("s1", "other"));
            let removed = archive_undo::remove_session(eid, "default", "s1");
            assert!(removed.is_empty());
            let left = archive_undo::pop_matching(eid, 5, true);
            assert_eq!(left.map(|e| e.profile), Some("other".into()));
            assert!(!archive_undo::has_matching(eid, 5, true));

            // Live delete with blank profile removes "default" entry and dismisses its toast.
            archive_undo::record_and_attach(ws, mk("s-del", " default "), cx);
            let tid = ws.shell.toasts.last().unwrap().id.clone();
            archive_undo::record_and_attach(ws, mk("s-del", "other"), cx);
            finish_live_delete(ws, 5, "  ", "s-del", Some(Ok(())), cx);
            assert!(!ws.shell.toasts.iter().any(|t| t.id == tid));
            let rem = archive_undo::pop_matching(eid, 5, true);
            assert_eq!(rem.map(|e| e.profile), Some("other".into()));

            // refresh_restored_live_session matches normalized profiles.
            ws.live
                .fetched_project_sessions
                .insert(("".into(), "p1".into()));
            ws.live
                .fetched_project_sessions
                .insert(("ops".into(), "p2".into()));
            archive_undo::refresh_restored_live_session(ws, " default ", cx);
            let fps: Vec<_> = ws.live.fetched_project_sessions.iter().cloned().collect();
            assert_eq!(fps, [("ops".into(), "p2".into())]);
            eid
        })
        .unwrap();
    archive_undo::clear_window(eid);
}

#[gpui::test]
fn live_archive_undo_and_unarchive_guard_against_in_flight_delete(cx: &mut gpui::TestAppContext) {
    use crate::delete_modal::finish_live_delete;
    use archive_undo::tests::{self as ht, MockServer, Reply, SNAP_JSON};
    let ok = || Reply::new("200 OK", r#"{"ok":true}"#);
    let snap = || Reply::new("200 OK", SNAP_JSON);
    let (g_arch_ok, r_arch_ok) = Reply::gated("200 OK", r#"{"ok":true}"#);
    let (g_arch_err, r_arch_err) = Reply::gated("500 Internal Server Error", "");
    let (g_u500, r_u500) = Reply::gated("500 Internal Server Error", "");
    let (g_u409, r_u409) = Reply::gated("409 Conflict", "");
    let (g_u200, r_u200) = Reply::gated("200 OK", r#"{"ok":true}"#);
    let (g_unarch_del, r_unarch_del) = Reply::gated("200 OK", r#"{"ok":true}"#);
    let srv = MockServer::start(vec![
        snap(),
        g_arch_ok,
        snap(),
        g_arch_err,
        snap(),
        ok(),
        snap(),
        g_u500,
        snap(),
        g_u409,
        snap(),
        g_u200,
        snap(),
        ok(),
        snap(),
        g_unarch_del,
        Reply::new("404 Not Found", ""),
    ]);
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    let mk = |s: &str, p: &str| archive_undo::ArchiveUndoEntry::live(s.into(), p.into(), 3);
    let eid = win
        .update(&mut vcx, |ws, w, cx| {
            let eid = cx.entity_id();
            archive_undo::clear_window(eid);
            ws.live.connection_generation = 3;
            ht::bind_http(ws, &srv.url, "tok-race");
            ws.shell.toasts.clear();
            // 1. Archive Ok after delete (via "" matching "default") must not push entry/toast.
            ws.handle_sidebar_action(SA::ArchiveSession("s-a1".into()), w, cx);
            eid
        })
        .unwrap();
    srv.skip_pair();
    let _ = win.update(&mut vcx, |ws, _, cx| {
        finish_live_delete(ws, 3, "", "s-a1", Some(Ok(())), cx);
        ws.shell.toasts.clear();
    });
    r_arch_ok.send(()).unwrap();
    ht::settle(&mut vcx);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        assert!(!archive_undo::has_matching(eid, 3, true) && ws.shell.toasts.is_empty());
        // 2. Archive Err after delete emits no warning toast.
        ws.handle_sidebar_action(SA::ArchiveSession("s-a2".into()), w, cx);
    });
    srv.skip_pair();
    let _ = win.update(&mut vcx, |ws, _, cx| {
        finish_live_delete(ws, 3, "default", "s-a2", Some(Ok(())), cx);
        ws.shell.toasts.clear();
    });
    r_arch_err.send(()).unwrap();
    ht::settle(&mut vcx);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        assert!(!archive_undo::has_matching(eid, 3, true) && ws.shell.toasts.is_empty());
        // 3. Archive started AFTER an earlier delete still succeeds and pushes undo entry.
        finish_live_delete(ws, 3, "default", "s-after", Some(Ok(())), cx);
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(SA::ArchiveSession("s-after".into()), w, cx);
    });
    srv.skip_pair();
    ht::wait_until(&mut vcx, |c| {
        win.read_with(c, |ws, _| ws.shell.toasts.len()).unwrap() == 1
    });
    let _ = win.update(&mut vcx, |ws, _, _| {
        assert!(
            archive_undo::pop_matching(eid, 3, true).is_some_and(|e| e.session_id == "s-after")
        );
        assert_eq!(last_toast(ws).0, "Archived");
        ws.shell.toasts.clear();
    });
    // 4. Undo (500, 409, 200) completing after delete neither re-pushes nor shows result toast,
    //    and dismisses the lingering archived toast.
    for (sid, rel) in [("s-u500", r_u500), ("s-u409", r_u409), ("s-u200", r_u200)] {
        let tid = win
            .update(&mut vcx, |ws, _, cx| {
                archive_undo::record_and_attach(ws, mk(sid, "default"), cx);
                let tid = ws.shell.toasts.last().unwrap().id.clone();
                archive_undo::undo_latest_archive(ws, cx);
                tid
            })
            .unwrap();
        srv.skip_pair();
        let _ = win.update(&mut vcx, |ws, _, cx| {
            finish_live_delete(ws, 3, " default ", sid, Some(Ok(())), cx);
        });
        rel.send(()).unwrap();
        ht::wait_until(&mut vcx, |c| {
            win.read_with(c, |ws, _| !ws.shell.toasts.iter().any(|t| t.id == tid))
                .unwrap()
        });
        let _ = win.update(&mut vcx, |ws, _, _| {
            assert!(!archive_undo::has_matching(eid, 3, true), "{sid}");
            assert!(!ws.shell.toasts.iter().any(|t| t.id == tid), "{sid}");
            assert_eq!(ws.shell.toasts.len(), 1, "{sid}");
            assert_eq!(ws.shell.toasts[0].title, "Deleted chat", "{sid}");
            ws.shell.toasts.clear();
        });
    }
    // 5. Manual unarchive dismisses matching toast; deleted-in-flight suppresses Restored toast.
    let tid_u = win
        .update(&mut vcx, |ws, w, cx| {
            archive_undo::record_and_attach(ws, mk("s-man", "default"), cx);
            let tid = ws.shell.toasts.last().unwrap().id.clone();
            ws.handle_sidebar_action(SA::UnarchiveSession("s-man".into()), w, cx);
            tid
        })
        .unwrap();
    srv.skip_pair();
    ht::wait_until(&mut vcx, |c| {
        win.read_with(c, |ws, _| {
            ws.shell.toasts.iter().any(|t| t.title == "Restored")
        })
        .unwrap()
    });
    let _ = win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.shell.toasts.iter().any(|t| t.id == tid_u));
        assert!(!archive_undo::has_matching(eid, 3, true));
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(SA::UnarchiveSession("s-mdel".into()), w, cx);
    });
    srv.skip_pair();
    let _ = win.update(&mut vcx, |ws, _, cx| {
        finish_live_delete(ws, 3, "default", "s-mdel", Some(Ok(())), cx);
        ws.shell.toasts.clear();
    });
    r_unarch_del.send(()).unwrap();
    ht::settle(&mut vcx);
    // 6. Offline/stale targeted undo does not show offline warning for unrelated toast ID.
    let tid_404 = win
        .update(&mut vcx, |ws, w, cx| {
            assert!(ws.shell.toasts.is_empty());
            archive_undo::record_and_attach(ws, mk("s-404", "default"), cx);
            let tid = ws.shell.toasts.last().unwrap().id.clone();
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
            ws.handle_shell_action(ShA::RunCommand("cmd:undo-archive:other".into()), w, cx);
            assert_eq!(ws.shell.toasts.len(), 1);
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
            archive_undo::undo_latest_archive(ws, cx);
            tid
        })
        .unwrap();
    let _ = srv.next_req();
    ht::wait_until(&mut vcx, |c| {
        win.read_with(c, |ws, _| {
            ws.shell
                .toasts
                .iter()
                .any(|t| t.title == "Unarchive failed")
        })
        .unwrap()
    });
    let _ = win.update(&mut vcx, |ws, _, _| {
        assert!(!archive_undo::has_matching(eid, 3, true));
        assert!(!ws.shell.toasts.iter().any(|t| t.id == tid_404));
    });
    srv.finish();
    archive_undo::clear_window(eid);
}

#[gpui::test]
fn sidebar_appearance_and_move_to_project_actions(cx: &mut gpui::TestAppContext) {
    use archive_undo::tests::{self as ht, MockServer, Reply, SNAP_JSON};
    let (sn, ok) = (
        || Reply::new("200 OK", SNAP_JSON),
        |b| Reply::new("200 OK", b),
    );
    let (gated, rel) = Reply::gated("200 OK", r#"{"ok":true}"#);
    let err = Reply::new("500 Internal Server Error", "");
    let srv = MockServer::start(vec![
        sn(),
        ok(r#"{"ok":true}"#),
        sn(),
        ok(r#"{"ok":true}"#),
        sn(),
        err,
        sn(),
        gated,
    ]);
    let mv = |s: &str, p: Option<&str>| SA::MoveSessionToProject {
        session_id: s.into(),
        project_id: p.map(str::to_owned),
    };
    let wt = |c: &mut Vcx, win: Win| {
        ht::wait_until(c, |c| {
            !win.read_with(c, |w, _| w.shell.toasts.is_empty()).unwrap()
        })
    };
    let fx = open_ws(cx, Lw::empty(None), CM::Fixture, None);
    let mut fcx = Vcx::from_window(fx.into(), cx);
    fx.update(&mut fcx, |ws, w, cx| {
        let anchor = gpui::point(gpui::px(8.0), gpui::px(8.0));
        ws.handle_sidebar_action(
            SA::OpenContextMenu {
                session_id: "s-1".into(),
                pinned: false,
                anchor,
            },
            w,
            cx,
        );
        super::session_color_tests::check_workspace_submenus_and_colors(ws, w, cx);
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(mv("s-1", Some("p-1")), w, cx);
        assert!(ws.shell.toasts.is_empty());
    })
    .unwrap();
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        let k = ("default".into(), "p-1".into());
        let mut p = wings_protocol::sidebar_model::PortalProject::default();
        (p.id, p.name, ws.live.connection_generation) = ("p-1".into(), "Alpha".into(), 7);
        ws.live.cached_projects.insert("default".into(), vec![p]);
        ws.live.fetched_project_sessions.insert(k.clone());
        ws.live.cached_project_sessions.insert(k, vec![]);
        ht::bind_http(ws, &srv.url, "tok-move");
        ws.handle_sidebar_action(mv("s-skip", Some("p-1")), w, cx);
        assert!(ws.shell.toasts.is_empty());
        ws.move_session_to_project_live("s-1".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    assert_eq!(
        srv.next_req().target,
        "/api/sessions/s-1/mutation-snapshot?profile=default"
    );
    let p1 = srv.next_req();
    let m1 = p1.body.unwrap()["project_membership"].clone();
    assert!(p1.method == "PATCH" && p1.target == "/api/sessions/s-1");
    assert_eq!(m1, json!({"state":"assigned","project_id":"p-1"}));
    wt(&mut vcx, win);
    win.update(&mut vcx, |ws, _, cx| {
        let l = &ws.live;
        assert_eq!(last_toast(ws), ("Moved to Alpha", None, TT::Success));
        assert_eq!(l.cached_projects["default"][0].session_ids, ["s-1"]);
        assert_eq!(
            l.cached_project_sessions.len(),
            1,
            "a move keeps loaded chats"
        );
        assert!(
            take_rpc(&mut rx, "projects.tree").is_none(),
            "and reads no list"
        );
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-2".into(), None, cx);
    })
    .unwrap();
    let (_, p2) = (srv.next_req(), srv.next_req());
    assert_eq!(
        p2.body.unwrap()["project_membership"],
        json!({"state":"detached"})
    );
    wt(&mut vcx, win);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(last_toast(ws) == (s::RIGHT_SIDEBAR_NO_PROJECT_TITLE, None, TT::Neutral));
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-3".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    wt(&mut vcx, win);
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(last_toast(ws).0, s::SIDEBAR_PROJECTS_MOVE_FAILED);
        ws.shell.toasts.clear();
        ws.move_session_to_project_live("s-4".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    let _ = win.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 8);
    rel.send(()).unwrap();
    ht::settle(&mut vcx);
    let _ = win.update(&mut vcx, |ws, _, _| assert!(ws.shell.toasts.is_empty()));
    srv.finish();
}
