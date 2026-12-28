//! Opens a rendered Mermaid diagram with a real click and closes it with a real Escape.

use gpui::{Focusable, Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use wings_composer::model::ComposerAction;
use wings_shell::model::ShellAction;
use wings_transcript::mermaid::is_diagram_modal_open;
use wings_transcript::model::{MessageRole, TranscriptMessage};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn click_diagram(v: &mut VisualTestContext) {
    let card = v
        .debug_bounds("transcript-diagram-card")
        .expect("diagram drawn");
    v.simulate_click(card.center(), Modifiers::none());
    v.run_until_parked();
    assert!(is_diagram_modal_open());
    assert!(v.debug_bounds("transcript-diagram-modal").is_some());
}

fn open_chat(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, String) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut base = LoadedWorkspace::empty(Some("fixture".into()));
    let other = base.create_new_chat(None);
    base.create_new_chat(None);
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    win.update(cx, |ws, w, cx| {
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            content: "```mermaid\nflowchart TD\n  A[Start] --> B[Stop]\n```".into(),
            ..Default::default()
        });
        ws.handle_composer_action_in(ComposerAction::Focus, w, cx);
        cx.notify();
    })
    .expect("add message");
    (win, other)
}

#[gpui::test]
fn click_opens_a_diagram_and_escape_closes_only_that(cx: &mut TestAppContext) {
    let (win, _) = open_chat(cx);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    win.update(&mut v, |ws, w, cx| {
        ws.workspace.composer.busy = true;
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .expect("busy");

    click_diagram(&mut v);
    // Typing and shortcuts do not reach what is behind the diagram.
    v.simulate_keystrokes("x");
    win.update(&mut v, |ws, w, cx| {
        assert!(ws.image_lightbox.is_open());
        assert!(ws.workspace.composer.text.is_empty());
        ws.toggle_command_palette(w, cx);
        assert!(!ws.shell.command_palette_open);
    })
    .expect("blocked");

    v.simulate_keystrokes("escape");
    v.run_until_parked();
    assert!(!is_diagram_modal_open());
    assert!(v.debug_bounds("transcript-diagram-modal").is_none());
    win.update(&mut v, |ws, _, _| {
        assert!(!ws.image_lightbox.is_open());
        assert!(ws.workspace.composer.busy, "the running turn goes on");
    })
    .expect("closed");

    // The close button and the backdrop close it too, and leave nothing blocked.
    click_diagram(&mut v);
    let close = v
        .debug_bounds("transcript-diagram-close")
        .expect("close button");
    v.simulate_click(close.center(), Modifiers::none());
    v.run_until_parked();
    assert!(!is_diagram_modal_open());
    click_diagram(&mut v);
    v.simulate_click(gpui::point(gpui::px(4.0), gpui::px(4.0)), Modifiers::none());
    v.run_until_parked();
    assert!(!is_diagram_modal_open());
    assert!(
        !win.read_with(&v, |ws, _| ws.image_lightbox.is_open())
            .expect("read")
    );
}

#[gpui::test]
fn an_open_diagram_closes_when_the_chat_changes(cx: &mut TestAppContext) {
    let (win, other) = open_chat(cx);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    click_diagram(&mut v);
    win.update(&mut v, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::SelectTab(other), w, cx);
    })
    .expect("switch");
    v.run_until_parked();
    assert!(!is_diagram_modal_open());
    assert!(
        !win.read_with(&v, |ws, _| ws.image_lightbox.is_open())
            .expect("read")
    );
}
