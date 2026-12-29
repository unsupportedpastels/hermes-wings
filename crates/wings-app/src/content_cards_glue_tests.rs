use super::*;
use wings_i18n::generated::format_plural;

fn edit(name: &str, path: &str, diff: &str) -> ToolCallItem {
    ToolCallItem {
        name: name.into(),
        status: ToolCallStatus::Done,
        args_json: Some(serde_json::json!({ "path": path }).to_string()),
        inline_diff: Some(diff.into()),
        ..ToolCallItem::default()
    }
}

fn turn(tools: Vec<ToolCallItem>) -> Vec<TranscriptMessage> {
    let row = |role, content: &str| TranscriptMessage {
        role,
        content: content.into(),
        ..TranscriptMessage::default()
    };
    let mut worked = row(MessageRole::Assistant, "");
    worked.tool_calls = tools;
    let mut old = row(MessageRole::Assistant, "old");
    old.tool_calls = vec![edit("patch", "old.rs", "@@ -1 +1 @@\n+x")];
    vec![
        old,
        row(MessageRole::User, "go"),
        worked,
        row(MessageRole::Assistant, "done"),
    ]
}

const DIFF: &str = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-old\n+new\n same\n";

#[test]
fn the_newest_settled_turn_lists_each_file_once() {
    let mut running = edit("patch", "/w/c.rs", DIFF);
    running.status = ToolCallStatus::Running;
    let mut failed = edit("patch", "/w/d.rs", DIFF);
    failed.inline_diff = None;
    let mut from_result = edit("write_file", "", DIFF);
    from_result.result_json = Some(r#"{"resolved_path":"/w/e.rs"}"#.into());
    let mut messages = turn(vec![
        edit("patch", "/w/a.rs", DIFF),
        edit("write_file", "/w/b.rs", "@@ -0,0 +1,2 @@\n+1\n+2\n"),
        edit("patch", "/w/a.rs", DIFF),
        edit("terminal", "/w/z.rs", DIFF),
        running,
        failed,
        from_result,
    ]);
    let before = messages.clone();
    add_cards(&mut messages, true);
    assert_eq!(messages, before, "nothing while the turn runs");
    add_cards(&mut messages, false);
    let found: Vec<_> = messages[3]
        .changed_files
        .iter()
        .map(|f| (f.path.as_str(), f.added, f.removed))
        .collect();
    assert_eq!(
        found,
        [("/w/a.rs", 2, 2), ("/w/b.rs", 2, 0), ("/w/e.rs", 1, 1)]
    );
    assert!(messages[..3].iter().all(|m| m.changed_files.is_empty()));

    let mut later = before;
    later.push(TranscriptMessage {
        role: MessageRole::User,
        ..TranscriptMessage::default()
    });
    add_cards(&mut later, false);
    assert!(later.iter().all(|m| m.changed_files.is_empty()));
}

#[test]
fn garbled_tool_arguments_add_no_row() {
    let mut bad = edit("patch", "", DIFF);
    bad.args_json = Some("{not json".into());
    let mut messages = turn(vec![bad]);
    add_cards(&mut messages, false);
    assert!(messages.iter().all(|m| m.changed_files.is_empty()));
    assert_eq!(
        format_plural("assistant.thread.filesChanged", 1).as_deref(),
        Some("1 file changed")
    );
}

fn live_client() -> (
    wings_protocol::core::Client,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    use crate::live_client::refetch_tests::harness::drain_rpcs;
    use serde_json::json;
    use wings_protocol::api::{Connection, Event};
    use wings_protocol::core::Client;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:18644".into(),
        profile: "alpha".into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let roster = drain_rpcs(&mut rx)
        .into_iter()
        .find(|r| r.1 == "profiles.list")
        .expect("profiles.list rpc");
    let profiles = ["alpha", "beta"].map(|name| {
        json!({ "name": name, "last_session": null, "worker_session": null, "canonical_session": null })
    });
    c.event(Event::Result {
        id: roster.0,
        result: Ok(json!({ "profiles": profiles })),
    });
    (c, rx)
}

fn mount_live(
    cx: &mut gpui::TestAppContext,
    c: wings_protocol::core::Client,
    mode: crate::workspace::ConnectionMode,
    draft: &str,
) -> gpui::WindowHandle<Ws> {
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace::workspace_panes::on_composer_changed;

    crate::install_test_guards();
    let opts = crate::RuntimeOptions {
        state_preset: Some("refgaps-test".into()),
        single_instance_enabled: false,
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, Default::default(), None);
        cx.set_global(Pcg(c));
    });
    cx.add_window(|w, cx| {
        let mut ws = Ws::from_loaded(LoadedWorkspace::empty(None), mode, opts, cx);
        ws.live.connection_generation += 1;
        ws.sync_live_after(w, cx);
        on_composer_changed(&mut ws, draft, cx);
        ws.sync_composer_input(cx);
        ws
    })
}

#[gpui::test]
fn open_session_ref_routes_profile_preserves_draft_and_reports_missing(
    cx: &mut gpui::TestAppContext,
) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use crate::workspace::ConnectionMode;
    use gpui::BorrowAppContext;
    use wings_i18n::generated::strings;
    use wings_protocol::api::{Command, Event};
    use wings_shell::model::ToastTone;

    let draft = "keep @session:alpha/s-2 draft";
    let (c, mut rx) = live_client();
    let win = mount_live(cx, c, ConnectionMode::Connected, draft);

    // 1. Invalid / empty / traversal values show a clear error and preserve draft & tab.
    for bad in ["", "   ", "alpha/", "a/b/c", "../etc", "alpha/.."] {
        win.update(cx, |ws, _, cx| {
            ws.shell.toasts.clear();
            assert!(!open_session_ref(ws, bad, cx), "bad={bad:?}");
            assert_eq!(ws.workspace.composer.text, draft);
            let t = ws.shell.toasts.last().expect("error toast");
            assert_eq!(t.title, strings::DESKTOP_SESSION_OPEN_FAILED);
            assert_eq!(t.tone, ToastTone::Danger);
        })
        .unwrap();
        assert_eq!(cx.read(|app| app.global::<Pcg>().0.tabs.len()), 1);
    }

    // 2. Unknown agent shows Unknown agent toast and does not open a tab or lose draft.
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        assert!(!open_session_ref(ws, "ghost/s-9", cx));
        assert_eq!(ws.workspace.composer.text, draft);
        let t = ws.shell.toasts.last().expect("unknown agent toast");
        assert_eq!(t.title, strings::DESKTOP_UNKNOWN_PROFILE);
        assert_eq!(t.message.as_deref(), Some("ghost"));
    })
    .unwrap();
    assert_eq!(cx.read(|app| app.global::<Pcg>().0.tabs.len()), 1);

    // 3. Same-profile open creates a new tab, preserves originating tab's draft, and issues session.resume.
    while rx.try_recv().is_ok() {}
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        assert!(open_session_ref(ws, "alpha/s-2", cx));
    })
    .unwrap();
    let (tabs_len, selected, tab0_draft, tab1_profile) = cx.read(|app| {
        let g = &app.global::<Pcg>().0;
        (
            g.tabs.len(),
            g.selected,
            g.tabs[0].draft.clone(),
            g.tabs[1].profile.clone(),
        )
    });
    assert_eq!((tabs_len, selected, tab1_profile.as_str()), (2, 1, "alpha"));
    assert_eq!(tab0_draft, draft, "originating tab draft must be preserved");
    let mut resume_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.resume"
        {
            assert_eq!(params["session_id"].as_str(), Some("s-2"));
            resume_id = Some(id);
        }
    }
    let resume_id = resume_id.expect("session.resume RPC sent");

    // 4. Server replying "session not found" surfaces a clear error banner on the new tab.
    cx.update(|app| {
        app.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("session not found".into()),
            });
        });
    });
    win.update(cx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    win.read_with(cx, |ws, _| {
        let banner = ws
            .workspace
            .transcript
            .error_banner
            .as_deref()
            .expect("error banner for missing chat");
        assert!(
            banner.to_lowercase().contains("could not open")
                || banner.to_lowercase().contains("not found"),
            "banner={banner:?}"
        );
    })
    .unwrap();

    // 5. Dual-witness gone_from on a ref-opened tab (no saved draft) emits a clear toast.
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        cx.update_global::<Pcg, _>(|g, _| {
            let sel = g.0.selected;
            g.0.tabs[sel].gone_from = Some("s-2".into());
        });
        ws.sync_live_draft(cx);
        let t = ws.shell.toasts.last().expect("gone toast");
        assert_eq!(t.title, strings::DESKTOP_SESSION_OPEN_FAILED);
        assert_eq!(t.message.as_deref(), Some("s-2"));
    })
    .unwrap();

    // 6. Cross-profile open routes to `beta` (same connection, forks/opens on beta) while keeping tab 0's draft.
    win.update(cx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.select(0));
        ws.project_client_now(cx);
        ws.sync_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, draft);
        assert!(open_session_ref(ws, "beta/s-9", cx));
    })
    .unwrap();
    let (tabs_len, selected, sel_profile, tab0_draft) = cx.read(|app| {
        let g = &app.global::<Pcg>().0;
        (
            g.tabs.len(),
            g.selected,
            g.tabs[g.selected].profile.clone(),
            g.tabs[0].draft.clone(),
        )
    });
    assert_eq!((tabs_len, selected, sel_profile.as_str()), (3, 2, "beta"));
    assert_eq!(tab0_draft, draft);
    let saw_beta_cmd = std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| match cmd {
        Command::Fork { mut commands, .. } => {
            std::iter::from_fn(|| commands.try_recv().ok()).any(|sub| {
                matches!(
                    sub,
                    Command::Connect(ref conn)
                        if conn.profile == "beta" && conn.url == "http://127.0.0.1:18644"
                )
            })
        }
        Command::Rpc { method, params, .. } => {
            method == "session.resume" && params["session_id"].as_str() == Some("s-9")
        }
        _ => false,
    });
    assert!(
        saw_beta_cmd,
        "expected fork/resume targeting beta on same connection"
    );
}

#[gpui::test]
fn open_session_ref_offline_and_fixture_missing(cx: &mut gpui::TestAppContext) {
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::ConnectionMode;
    use crate::workspace::workspace_panes::on_composer_changed;
    use wings_i18n::generated::strings;
    use wings_protocol::core::Client;

    // Offline live mode shows neutral connect toast and preserves draft.
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let win = mount_live(
        cx,
        Client::new(tx),
        ConnectionMode::Disconnected,
        "offline draft",
    );
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        assert!(!open_session_ref(ws, "alpha/s-1", cx));
        assert_eq!(ws.workspace.composer.text, "offline draft");
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some("Connect to a Hermes server first")
        );
    })
    .unwrap();

    // Fixture mode: missing chat shows error toast and leaves tabs/draft untouched.
    let opts = crate::RuntimeOptions {
        fixture_mode: true,
        state_preset: Some("refgaps-fixture".into()),
        single_instance_enabled: false,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, Default::default(), None));
    let fwin = cx.add_window(|_, cx| {
        let mut ws = Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            opts,
            cx,
        );
        on_composer_changed(&mut ws, "fixture draft", cx);
        ws
    });
    fwin.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        let before_tabs = ws.shell.tabs.len();
        assert!(!open_session_ref(ws, "nope-1", cx));
        assert_eq!(ws.shell.tabs.len(), before_tabs);
        assert_eq!(ws.workspace.composer.text, "fixture draft");
        let t = ws.shell.toasts.last().expect("missing fixture toast");
        assert_eq!(t.title, strings::DESKTOP_SESSION_OPEN_FAILED);
        assert_eq!(t.message.as_deref(), Some("nope-1"));
    })
    .unwrap();
}

#[gpui::test]
fn open_session_ref_scopes_remote_reuses_tabs_preserves_busy_queue_and_gone_draft(
    cx: &mut gpui::TestAppContext,
) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use crate::workspace::ConnectionMode;
    use gpui::BorrowAppContext;
    use wings_i18n::generated::strings;
    use wings_protocol::api::Connection;
    use wings_protocol::core::queue::QueuedPrompt;
    use wings_protocol::remote_owner;
    use wings_shell::model::ToastTone;

    let draft = "keep @session:alpha/s-busy draft";
    let (mut c, _rx) = live_client();
    // Mark tab 0 as busy with a queued/held prompt and an existing stored id `s-existing` (also bot_root).
    c.tabs[0].chat.stored = "s-existing".into();
    c.tabs[0].chat.id = "s-existing".into();
    c.tabs[0].chat.busy = true;
    c.tabs[0].bot_root = Some("bot-root-alpha".into());
    c.tabs[0].queue.entries.push(QueuedPrompt {
        id: "q1".into(),
        text: "held follow-up".into(),
        ..QueuedPrompt::default()
    });
    let orig_view = c.tabs[0].view_id;
    let win = mount_live(cx, c, ConnectionMode::Connected, draft);

    // 1. Opening a new chat from a busy tab with a queued message & editing_message clears
    //    editing_message scope while keeping tab 0's draft, queue, and busy flag intact.
    win.update(cx, |ws, _, cx| {
        ws.workspace.composer.editing_message = Some(wings_composer::model::EditingMessage {
            id: "m-1".into(),
            original_preview: "old".into(),
        });
        assert!(open_session_ref(ws, "alpha/s-new", cx));
        assert!(
            ws.workspace.composer.editing_message.is_none(),
            "switching tabs via open_session_ref must clear stale editing_message"
        );
    })
    .unwrap();
    let new_view = cx.read(|app| {
        let g = &app.global::<Pcg>().0;
        assert_eq!(g.tabs[0].draft, draft);
        assert!(g.tabs[0].chat.busy);
        assert_eq!(g.tabs[0].queue.entries.len(), 1);
        g.tabs[g.selected].view_id
    });
    assert_ne!(new_view, orig_view);

    // 2. While allow_io is false (state_preset = Some), restored_draft::sync fires the missing
    //    toast AT MOST ONCE across repeated syncs and leaves `gone_from` intact so a later
    //    allow_io == true pass can adopt a saved draft and clear `gone_from`.
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter_mut()
                .find(|t| t.view_id == new_view)
                .unwrap()
                .gone_from = Some("s-new".into());
        });
        ws.sync_live_draft(cx);
        ws.sync_live_draft(cx);
        let toast_count = ws
            .shell
            .toasts
            .iter()
            .filter(|t| t.title == strings::DESKTOP_SESSION_OPEN_FAILED)
            .count();
        assert_eq!(toast_count, 1, "missing toast must fire at most once");
    })
    .unwrap();
    assert_eq!(
        cx.read(|app| {
            app.global::<Pcg>()
                .0
                .tabs
                .iter()
                .find(|t| t.view_id == new_view)
                .unwrap()
                .gone_from
                .clone()
        }),
        Some("s-new".into()),
        "allow_io=false must leave gone_from for later allow_io=true rescue"
    );
    // 2b. Once allow_io becomes true (e.g. a non-preset window), the saved draft IS adopted
    //     and `gone_from` is cleared without firing a second toast.
    let tmp_drafts =
        std::env::temp_dir().join(format!("wings-refgaps-rescue-{}.json", std::process::id()));
    win.update(cx, |ws, _, cx| {
        let mut dg = crate::workspace::draft_store::DraftStoreGlobal::for_path(tmp_drafts.clone());
        dg.store.set("alpha:s-new", "rescued after allow_io");
        cx.set_global(dg);
        ws.options.state_preset = None;
        ws.sync_live_draft(cx);
        ws.options.state_preset = Some("refgaps-test".into());
        let toast_count = ws
            .shell
            .toasts
            .iter()
            .filter(|t| t.title == strings::DESKTOP_SESSION_OPEN_FAILED)
            .count();
        assert_eq!(toast_count, 1, "still only one missing toast after rescue");
    })
    .unwrap();
    let _ = std::fs::remove_file(&tmp_drafts);
    cx.read(|app| {
        let t = app
            .global::<Pcg>()
            .0
            .tabs
            .iter()
            .find(|t| t.view_id == new_view)
            .unwrap();
        assert_eq!(t.gone_from, None, "allow_io=true must clear gone_from");
        assert_eq!(t.draft, "rescued after allow_io");
    });

    // 3. Reusing an already-open tab (including by bot_root) does NOT mark it as a ref-open,
    //    so a later `gone_from` on that existing tab must not fire a spurious toast.
    //    Meanwhile `beta/bot-root-alpha` MUST NOT reuse `alpha`'s bot tab.
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        assert!(open_session_ref(ws, "alpha/bot-root-alpha", cx));
        cx.update_global::<Pcg, _>(|g, _| {
            assert_eq!(g.0.tabs[g.0.selected].view_id, orig_view);
            g.0.tabs[0].gone_from = Some("s-existing".into());
        });
        ws.sync_live_draft(cx);
        assert!(
            ws.shell.toasts.is_empty(),
            "reused existing tab must not emit ref-open failure toast: {:?}",
            ws.shell.toasts
        );
        let before = cx.global::<Pcg>().0.tabs.len();
        assert!(open_session_ref(ws, "beta/bot-root-alpha", cx));
        let g = &cx.global::<Pcg>().0;
        assert_eq!(g.tabs.len(), before + 1);
        assert_eq!(g.tabs[g.selected].profile, "beta");
        assert_ne!(g.tabs[g.selected].view_id, orig_view);
    })
    .unwrap();

    // 4. Remote-machine scoping: while viewing `fleet\x1frefgaps-m-b\x1falpha`, `@session:alpha/s-9`
    //    and `@session:ghost/s-9` must NOT fall back to the home machine's `alpha` agent.
    let remote_alpha = remote_owner::encode("refgaps-m-b", "alpha");
    remote_owner::register(
        &remote_alpha,
        &Connection {
            url: "http://127.0.0.1:18699".into(),
            profile: "alpha".into(),
            token: "synthetic-remote".into(),
            ..Default::default()
        },
    );
    win.update(cx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.select(0));
        ws.project_client_now(cx);
        ws.workspace.active_profile = remote_alpha.clone();
        ws.shell.toasts.clear();
        let before = cx.global::<Pcg>().0.tabs.len();
        // Unregistered agent `beta` on `refgaps-m-b` fails as unknown even though home has `beta`.
        assert!(!open_session_ref(ws, "beta/s-9", cx));
        assert_eq!(cx.global::<Pcg>().0.tabs.len(), before);
        let t = ws.shell.toasts.last().expect("unknown remote agent toast");
        assert_eq!(t.title, strings::DESKTOP_UNKNOWN_PROFILE);
        assert_eq!(t.message.as_deref(), Some("beta"));
        assert_eq!(t.tone, ToastTone::Danger);
        // Registered `alpha` on `refgaps-m-b` opens on the remote key (NOT home `alpha`).
        assert!(open_session_ref(ws, "alpha/s-9", cx));
    })
    .unwrap();
    let opened_profile = cx.read(|app| {
        let g = &app.global::<Pcg>().0;
        g.tabs[g.selected].profile.clone()
    });
    assert_eq!(
        opened_profile, remote_alpha,
        "qualified @session:alpha/s-9 inside remote chat must open on remote machine, not home"
    );
}

#[test]
fn new_file_counts_the_colored_lines_from_the_gateway() {
    let raw = "┊ review diff\n\x1b[34ma/doc → b/doc\x1b[0m\n\x1b[36m@@ -0,0 +1,2 @@\x1b[0m\n\x1b[32m+one\x1b[0m\n\x1b[32m+two\x1b[0m";
    let mut messages = turn(vec![edit("write_file", "doc", raw)]);
    add_cards(&mut messages, false);
    let file = &messages.last().unwrap().changed_files[0];
    assert_eq!((file.added, file.removed), (2, 0));
}
