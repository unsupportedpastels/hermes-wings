use gpui::{TestAppContext, VisualTestContext as Vcx, Window, WindowHandle};
use wings_overview::model::OverviewAction;
use wings_protocol::chat_items::{ArtifactKind, ChatItem};
use wings_shell::model::NavDestination;
use wings_transcript::artifact::{ArtifactIndex, detect};
use wings_transcript::model::{MessageRole, TranscriptMessage};

use super::test_gateway::{Dir, Gateway, open_window, wait};
use super::*;

type Win = WindowHandle<Ws>;

const PNG_1X1: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn chat_item(id: &str, kind: ArtifactKind, value: &str, label: &str) -> ChatItem {
    ChatItem {
        id: id.into(),
        kind,
        value: value.into(),
        href: value.into(),
        label: label.into(),
        badge: String::new(),
        session_id: "s1".into(),
        timestamp_ms: 0,
    }
}

#[gpui::test]
fn overview_items_open_preview_instead_of_library(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.md", "# Hello\nBody");
    dir.write("shot.png", PNG_1X1);
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());

    let note_path = dir.path("notes.md");
    let img_path = dir.path("shot.png");
    let missing_path = dir.path("gone.txt");

    act(&win, &mut vcx, |ws, _, _| {
        ws.workspace.overview.items.items = vec![
            chat_item("f-1", ArtifactKind::File, &note_path, "notes.md"),
            chat_item("i-1", ArtifactKind::Image, &img_path, "shot.png"),
            chat_item("m-1", ArtifactKind::File, &missing_path, "gone.txt"),
            chat_item(
                "r-1",
                ArtifactKind::File,
                "file://evil.example/secret.txt",
                "secret.txt",
            ),
            chat_item("rel-1", ArtifactKind::File, "notes.md", "notes.md"),
        ];
        let html = format!(
            "<!doctype html><html><head><title>Demo Card</title></head><body>{}</body></html>",
            "hello ".repeat(30)
        );
        assert!(detect("html", &html).is_some());
        let msg = TranscriptMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            content: format!("```html\n{html}\n```"),
            ..Default::default()
        };
        ws.workspace.transcript.artifacts = ArtifactIndex::build(&[msg]);
    });

    // 1. Clicking a file opens its preview in Tool::Files, NOT Library.
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("f-1".into()), w, cx);
    });
    let (nav, front) = act(&win, &mut vcx, |ws, _, _| {
        (ws.shell.active_nav, state(ws).layout.front)
    });
    assert_eq!(nav, NavDestination::Chats, "file click jumped to Library");
    assert_eq!(
        front,
        Some(Tool::Files),
        "file click did not open Files preview"
    );
    wait(&win, &mut vcx, "text preview loaded", |ws| {
        state(ws)
            .files
            .preview_summary_for_test()
            .starts_with("text:")
    });

    // 1b. Relative path resolves against active cwd.
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("rel-1".into()), w, cx);
    });
    wait(&win, &mut vcx, "relative file loaded", |ws| {
        state(ws).files.preview_summary_for_test() == format!("text:{note_path}")
    });

    // 2. Clicking an image opens its preview in Tool::Files (with rendered image), NOT Library.
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("i-1".into()), w, cx);
    });
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| ws.shell.active_nav),
        NavDestination::Chats
    );
    wait(&win, &mut vcx, "image preview loaded", |ws| {
        state(ws).layout.front == Some(Tool::Files)
            && state(ws)
                .files
                .preview_summary_for_test()
                .starts_with("image:")
    });

    // 3. Clicking an artifact opens Tool::Artifact, NOT Library.
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(
            OverviewAction::OpenItem("artifact:Html:html:demo-card".into()),
            w,
            cx,
        );
    });
    let (nav_a, front_a) = act(&win, &mut vcx, |ws, _, _| {
        (ws.shell.active_nav, state(ws).layout.front)
    });
    assert_eq!(nav_a, NavDestination::Chats);
    assert_eq!(front_a, Some(Tool::Artifact));

    // 4. Clicking a missing file stays on Chats and shows a held/missing notice, NOT Library.
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("m-1".into()), w, cx);
    });
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| ws.shell.active_nav),
        NavDestination::Chats
    );
    wait(&win, &mut vcx, "missing file notice", |ws| {
        state(ws)
            .files
            .preview_summary_for_test()
            .starts_with(&format!(
                "held:{}:",
                wings_i18n::generated::strings::PREVIEW_MISSING_TITLE
            ))
    });

    // 5. Clicking a remote-host file:// URL stays on Chats and sends zero gateway requests.
    gateway.forget();
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("r-1".into()), w, cx);
    });
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| ws.shell.active_nav),
        NavDestination::Chats
    );
    assert!(act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview_summary_for_test()
            .starts_with("held:")
    }));
    assert_eq!(gateway.seen("/api/fs/read-text").len(), 0);

    // 6. Foreign remote chat item shows a clear unavailable notice with zero gateway requests.
    act(&win, &mut vcx, |ws, _, _| {
        ws.workspace
            .sidebar
            .pinned
            .push(wings_sidebar::model::ChatRowModel {
                id: "s1".into(),
                connection_id: Some("other-machine".into()),
                ..Default::default()
            });
    });
    gateway.forget();
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("f-1".into()), w, cx);
    });
    let foreign_summary = act(&win, &mut vcx, |ws, _, _| {
        (
            ws.shell.active_nav,
            state(ws).files.preview_summary_for_test(),
        )
    });
    assert_eq!(foreign_summary.0, NavDestination::Chats);
    assert!(
        foreign_summary.1.starts_with(&format!(
            "held:{}:",
            wings_i18n::generated::strings::PREVIEW_UNAVAILABLE
        )),
        "got {}",
        foreign_summary.1
    );
    assert_eq!(gateway.seen("/api/fs/read-text").len(), 0);

    // 7. Clicking a missing explicit artifact or unknown ID does not navigate to Library.
    act(&win, &mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("artifact:nope".into()), w, cx);
        ws.handle_overview_action(OverviewAction::OpenItem("does-not-exist".into()), w, cx);
    });
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| ws.shell.active_nav),
        NavDestination::Chats
    );
}
