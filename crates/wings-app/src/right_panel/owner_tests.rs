//! A file opened from any card is read, saved and hidden for the chat that delivered it.
use gpui::{BorrowAppContext, Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::remote_owner;
use wings_transcript::model::{
    MessageAttachment, MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage,
};

use super::test_gateway::{Dir, Gateway, open_window, settle, wait};
use super::*;
use crate::globals::ProtocolClientGlobal;

type Win = WindowHandle<Ws>;
type Vcx = VisualTestContext;

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn click(vcx: &mut Vcx, what: &'static str) {
    let at = vcx.debug_bounds(what).expect(what).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

fn has(vcx: &mut Vcx, what: &'static str) -> bool {
    vcx.run_until_parked();
    vcx.debug_bounds(what).is_some()
}

fn preview(win: &Win, vcx: &mut Vcx) -> String {
    act(win, vcx, |ws, _, _| {
        state(ws).files.preview_summary_for_test()
    })
}

/// One reply that wrote `changed` and delivered `files`.
fn reply(win: &Win, vcx: &mut Vcx, changed: &[&str], files: &[&str]) {
    act(win, vcx, |ws, _, cx| {
        let tools = changed.iter().enumerate().map(|(i, path)| ToolCallItem {
            id: format!("edit-{i}"),
            name: "write_file".into(),
            status: ToolCallStatus::Done,
            args_json: Some(json!({ "path": path }).to_string()),
            result_json: Some(json!({ "bytes_written": 9, "resolved_path": path }).to_string()),
            // A diff without lines: the card names the file, and there is nothing to compare.
            inline_diff: Some("New file".into()),
            ..ToolCallItem::default()
        });
        let mut messages = vec![TranscriptMessage {
            id: "reply".into(),
            role: MessageRole::Assistant,
            content: "Done.".into(),
            tool_calls: tools.collect(),
            attachments: files
                .iter()
                .map(|path| MessageAttachment {
                    id: (*path).into(),
                    label: (*path).into(),
                    badge: Some("file".into()),
                    is_image: false,
                })
                .collect(),
            ..TranscriptMessage::default()
        }];
        crate::content_cards_glue::add_cards(&mut messages, false);
        ws.workspace.transcript.messages = messages.into();
        ws.workspace.transcript.can_review = true;
        cx.notify();
    });
}

/// Two machines, each with a chat named `s1`. The window shows the one of `away`; with `parked`
/// another chat was selected since, so its account is not the active one.
fn two_machines(
    cx: &mut TestAppContext,
    (home, away): (&Gateway, &Gateway),
    cwd: &str,
    parked: bool,
) -> (Win, Vcx) {
    let (win, mut vcx) = open_window(cx, home, cwd);
    let key = remote_owner::encode("owner-tests", "work");
    let (tx, mut commands) = unbounded_channel();
    act(&win, &mut vcx, |ws, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            let mut client = Client::new(tx);
            client.connect(home.connection());
            client.phase = Phase::Online;
            client.chat.id = "s1".into();
            client.chat.stored = "s1".into();
            assert!(client.open_remote_session(&key, away.connection(), "s1"));
            global.0 = client;
        });
        let (slot, mut sent) = std::iter::from_fn(|| commands.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Fork { slot, commands } => Some((slot, commands)),
                _ => None,
            })
            .expect("second machine");
        let agent = |event| Event::Agent {
            slot,
            event: Box::new(event),
        };
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            let client = &mut global.0;
            client.event(agent(Event::Connecting(String::new())));
            client.event(agent(Event::Connected));
            let resume = std::iter::from_fn(|| sent.try_recv().ok())
                .find_map(|cmd| match cmd {
                    Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
                    _ => None,
                })
                .expect("resume");
            client.event(agent(Event::Result {
                id: resume,
                result: Ok(json!({ "session_id": "s1", "stored_session_id": "s1", "cwd": cwd })),
            }));
            client.chat.cwd = Some(cwd.to_owned());
        });
        ws.live.multi_window_pinned = true;
        ws.project_client_now(cx);
        if parked {
            cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
                global.0.select(0);
                assert_eq!(global.0.agent_slot(), 0);
            });
        }
        cx.notify();
    });
    settle(&win, &mut vcx);
    home.forget();
    away.forget();
    (win, vcx)
}

fn save(win: &Win, vcx: &mut Vcx) {
    let main = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    vcx.simulate_keystrokes(main);
    settle(win, vcx);
}

#[gpui::test]
fn a_changed_file_is_read_and_saved_on_its_chats_own_machine(cx: &mut TestAppContext) {
    for parked in [false, true] {
        let (home, away) = (Gateway::start(), Gateway::start());
        let (chat, outside) = (Dir::new(), Dir::new());
        chat.commit_all();
        outside.write("notes.txt", "old\n");
        let path = outside.path("notes.txt");
        let (win, mut vcx) = two_machines(cx, (&home, &away), &chat.str(), parked);
        reply(&win, &mut vcx, &[&path], &[]);
        click(&mut vcx, "changed-file-0");
        settle(&win, &mut vcx);
        assert_eq!(preview(&win, &mut vcx), format!("text:{path}"));
        let read = &away.seen("/api/fs/read-text")[0].query;
        assert_eq!((&*read["path"], &*read["profile"]), (&*path, "work"));
        assert_eq!(read["session_id"], "s1");

        click(&mut vcx, "file-preview-edit");
        vcx.simulate_input("new ");
        assert!(has(&mut vcx, "file-edit-dirty"));
        save(&win, &mut vcx);
        wait(&win, &mut vcx, "save", |_| {
            std::fs::read_to_string(outside.0.join("notes.txt")).is_ok_and(|t| t == "new old\n")
        });
        let written = away.seen("/api/fs/write-text");
        assert_eq!(written.len(), 1, "saved on the chat's machine");
        let asked: Vec<_> = home.all().into_iter().map(|r| r.path).collect();
        assert!(
            asked.iter().all(|p| !p.starts_with("/api/fs/")),
            "parked={parked}: {asked:?}"
        );
    }
}

#[gpui::test]
fn a_turn_starts_from_the_commit_on_its_chats_own_machine(cx: &mut TestAppContext) {
    let (home, away, dir) = (Gateway::start(), Gateway::start(), Dir::new());
    dir.commit_all();
    let (win, mut vcx) = two_machines(cx, (&home, &away), &dir.str(), true);
    act(&win, &mut vcx, |_, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            global.0.tabs[1].chat.busy = true;
        });
        cx.notify();
    });
    wait(&win, &mut vcx, "the commit", |_| {
        !away.seen("/api/git/review/rev-parse").is_empty()
            || !home.seen("/api/git/review/rev-parse").is_empty()
    });
    assert!(home.seen("/api/git/review/rev-parse").is_empty());
}

#[gpui::test]
fn a_view_of_another_chat_names_no_account(cx: &mut TestAppContext) {
    let (home, away, dir) = (Gateway::start(), Gateway::start(), Dir::new());
    let (win, mut vcx) = two_machines(cx, (&home, &away), &dir.str(), true);
    act(&win, &mut vcx, |ws, _, cx| {
        assert!(Scope::capture(ws, cx).target(ws, cx).is_some());
        // The saved chat changed; the view on screen has not been replaced yet.
        ws.workspace.active_session_id = Some("s2".into());
        let view = ws.live.last_timeline_rev.expect("view").0;
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            let tab = global.0.tabs.iter_mut().find(|t| t.view_id == view);
            tab.expect("tab").binding = 0;
        });
        let mut scope = Scope::capture(ws, cx);
        assert_eq!((scope.cwd.as_ref(), scope.remote), (None, true));
        // Whatever agent the sidebar names for the chat.
        for profile in [
            "default".to_owned(),
            remote_owner::encode("owner-tests", "work"),
        ] {
            scope.profile = profile;
            assert!(scope.target(ws, cx).is_none());
        }
        ws.workspace.active_session_id = Some("s1".into());
    });
}

fn front(win: &Win, vcx: &mut Vcx) -> (Vec<Tool>, Option<Tool>) {
    act(win, vcx, |ws, _, _| {
        let panel = state(ws);
        (panel.tabs().to_vec(), panel.front())
    })
}

/// A window whose reply delivered `a.md` and, further down, `b.md`.
fn delivered(cx: &mut TestAppContext, gateway: &Gateway, dir: &Dir) -> (Win, Vcx) {
    for name in ["a.md", "b.md", "mine.txt"] {
        dir.write(name, format!("{name}\n"));
    }
    let (win, mut vcx) = open_window(cx, gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, _| {
        let id = ws.workspace.connection_id.clone();
        ws.workspace.sidebar.cloud_connections.insert(id);
    });
    (win, vcx)
}

fn show(win: &Win, vcx: &mut Vcx, dir: &Dir, name: &str) {
    reply(win, vcx, &[], &[&dir.path(name)]);
}

#[gpui::test]
fn hide_closes_the_tool_only_when_the_card_opened_it(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = delivered(cx, &gateway, &dir);
    show(&win, &mut vcx, &dir, "a.md");
    click(&mut vcx, "filecard-open");
    settle(&win, &mut vcx);
    click(&mut vcx, "filecard-hide");
    assert_eq!(front(&win, &mut vcx), (vec![], None));

    // Another tool was in front, with Files not open.
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Review, w, cx));
    click(&mut vcx, "filecard-open");
    settle(&win, &mut vcx);
    click(&mut vcx, "filecard-hide");
    let review = (vec![Tool::Review], Some(Tool::Review));
    assert_eq!(front(&win, &mut vcx), review);
}

#[gpui::test]
fn hide_brings_back_the_tree_or_the_file_open_before(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = delivered(cx, &gateway, &dir);
    let files = (vec![Tool::Files], Some(Tool::Files));
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    settle(&win, &mut vcx);
    show(&win, &mut vcx, &dir, "a.md");
    click(&mut vcx, "filecard-open");
    settle(&win, &mut vcx);
    click(&mut vcx, "filecard-hide");
    assert_eq!(front(&win, &mut vcx), files);
    assert_eq!(preview(&win, &mut vcx), "none");

    // The person's own file, then two delivered ones over it.
    let mine = files::api::Entry {
        name: "mine.txt".into(),
        path: dir.path("mine.txt"),
        is_dir: false,
    };
    act(&win, &mut vcx, |ws, _, cx| {
        files::open_preview(ws, mine, cx);
    });
    for name in ["a.md", "b.md"] {
        show(&win, &mut vcx, &dir, name);
        click(&mut vcx, "filecard-open");
        settle(&win, &mut vcx);
    }
    for (card, left) in [("b.md", "a.md"), ("a.md", "mine.txt")] {
        show(&win, &mut vcx, &dir, card);
        click(&mut vcx, "filecard-hide");
        settle(&win, &mut vcx);
        assert_eq!(front(&win, &mut vcx), files);
        let shown = format!("text:{}", dir.path(left));
        assert_eq!(preview(&win, &mut vcx), shown);
    }
    // Hide of a card whose file the person opened in the tree closes the file, not the tool.
    show(&win, &mut vcx, &dir, "mine.txt");
    click(&mut vcx, "filecard-hide");
    assert_eq!(front(&win, &mut vcx), files);
    assert_eq!(preview(&win, &mut vcx), "none");
}

#[gpui::test]
fn hide_keeps_files_behind_the_tool_that_was_in_front(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = delivered(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        open(ws, Tool::Review, w, cx);
    });
    settle(&win, &mut vcx);
    let before = front(&win, &mut vcx);
    show(&win, &mut vcx, &dir, "a.md");
    click(&mut vcx, "filecard-open");
    settle(&win, &mut vcx);
    assert_eq!(front(&win, &mut vcx).1, Some(Tool::Files));
    click(&mut vcx, "filecard-hide");
    assert_eq!(front(&win, &mut vcx), before);
}

#[gpui::test]
fn hide_asks_before_edits_are_lost(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = delivered(cx, &gateway, &dir);
    show(&win, &mut vcx, &dir, "a.md");
    click(&mut vcx, "filecard-open");
    settle(&win, &mut vcx);
    click(&mut vcx, "file-preview-edit");
    vcx.simulate_input("x");
    let editing = |vcx: &mut Vcx| has(vcx, "file-edit-dirty");
    click(&mut vcx, "filecard-hide");
    click(&mut vcx, "tool-confirm-cancel");
    assert!(editing(&mut vcx));
    click(&mut vcx, "filecard-hide");
    click(&mut vcx, "tool-confirm-accept");
    settle(&win, &mut vcx);
    assert_eq!(front(&win, &mut vcx), (vec![], None));
    assert_eq!(
        std::fs::read_to_string(dir.0.join("a.md")).unwrap(),
        "a.md\n"
    );
}

#[gpui::test]
fn a_card_keeps_its_name_in_a_narrow_column(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = delivered(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, _, _| {
        ws.workspace.sidebar.cloud_connections.clear();
    });
    show(&win, &mut vcx, &dir, "a.md");
    settle(&win, &mut vcx);
    let mut seen = Vec::new();
    for width in [1400.0, 900.0, 420.0] {
        vcx.simulate_resize(gpui::size(gpui::px(width), gpui::px(800.0)));
        vcx.run_until_parked();
        let card = vcx.debug_bounds("transcript-file-attachment-card");
        let name = vcx.debug_bounds("filecard-name").expect("name");
        let open = vcx.debug_bounds("filecard-open").expect("open");
        let card = card.expect("card");
        assert!(open.right() <= card.right() && open.bottom() <= card.bottom());
        seen.push((f32::from(card.size.width), f32::from(name.size.width)));
    }
    assert!(seen.iter().any(|(card, _)| *card < 400.0), "{seen:?}");
    assert!(seen.iter().all(|(_, name)| *name >= 88.0), "{seen:?}");
}
