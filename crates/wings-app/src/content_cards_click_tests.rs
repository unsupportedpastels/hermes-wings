//! The content cards, clicked in a real window.

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

pub(crate) fn row(role: MessageRole, id: &str, content: String) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content,
        ..TranscriptMessage::default()
    }
}

pub(crate) fn open_chat(
    mut messages: Vec<TranscriptMessage>,
    cx: &mut TestAppContext,
) -> (Entity<Ws>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.open_window(size(px(1200.0), px(900.0)), |_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        add_cards(&mut messages, false);
        loaded.transcript.artifacts = wings_transcript::artifact::index(&messages);
        loaded.transcript.messages = messages.into();
        Ws::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let ws = win.root(cx).unwrap();
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    draw(&mut vcx);
    (ws, vcx)
}

pub(crate) fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

pub(crate) fn click(selector: &'static str, vcx: &mut VisualTestContext) {
    let bounds = vcx.debug_bounds(selector);
    let at = bounds
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
        .center();
    vcx.simulate_click(at, Modifiers::default());
    draw(vcx);
}

#[gpui::test]
fn a_run_of_reviews_opens_and_closes(cx: &mut TestAppContext) {
    let note = |id: &str, text: &str| {
        let content = format!("review:Self-improvement review: {text}");
        row(MessageRole::System, id, content)
    };
    let done = row(MessageRole::Assistant, "a1", "Done.".into());
    let notes = vec![
        done,
        note("s1", "Saved a skill"),
        note("s2", "Saved a memory"),
    ];
    let (ws, mut vcx) = open_chat(notes, cx);
    let vcx = &mut vcx;
    let height = |vcx: &mut VisualTestContext| {
        let bounds = vcx.debug_bounds("transcript-review-note");
        f32::from(bounds.expect("review note").size.height)
    };
    let closed = height(vcx);
    click("transcript-review-toggle", vcx);
    let open = height(vcx);
    assert!(
        open >= closed * 2.5,
        "{closed} -> {open}: two notes below the title"
    );
    click("transcript-review-toggle", vcx);
    assert_eq!(height(vcx), closed);
    let _ = ws;
}

#[gpui::test]
fn changed_files_sit_below_the_actions_of_the_reply(cx: &mut TestAppContext) {
    let edit = ToolCallItem {
        name: "patch".into(),
        status: ToolCallStatus::Done,
        args_json: Some(r#"{"path":"/w/a.rs"}"#.into()),
        inline_diff: Some("@@ -1 +1 @@\n-old\n+new\n".into()),
        ..ToolCallItem::default()
    };
    let mut worked = row(MessageRole::Assistant, "a1", String::new());
    worked.tool_calls = vec![edit];
    let done = row(MessageRole::Assistant, "a2", "Done.".into());
    let (_ws, mut vcx) = open_chat(vec![worked, done], cx);
    let vcx = &mut vcx;
    let mut bounds = |name| vcx.debug_bounds(name).unwrap_or_else(|| panic!("{name}"));
    let (actions, files) = (
        bounds("aui_msg-actions"),
        bounds("transcript-changed-files"),
    );
    let gap = f32::from(files.top() - actions.bottom());
    assert!((gap - 6.0).abs() < 1.0, "{gap}");
}
