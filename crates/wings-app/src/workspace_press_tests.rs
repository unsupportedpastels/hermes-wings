//! A held pointer can reach the new frame's listener, not just a retained callback.
use super::super::super::workspace_panes::composer_callback;
use super::*;
use gpui::{MouseButton::Left, Pixels, Point};
use serde_json::json;
use wings_composer::model::ComposerAction;

#[path = "workspace_commit_press_tests.rs"]
mod commit;

const SEND: &str = "composer-send";
const ROW: &str = "composer-completion-item-0";
const HINT: &str = "composer-prompt-suggestion-hint";

impl Chat {
    fn focused(&mut self) {
        self.update(|ws, w, cx| assert!(ws.composer_input.focus_handle(cx).is_focused(w)));
    }

    fn down(&mut self, selector: &'static str) -> Point<Pixels> {
        let at = self.vcx.debug_bounds(selector).unwrap().center();
        self.vcx.simulate_mouse_down(at, Left, Default::default());
        self.focused();
        at
    }

    fn release(&mut self, selector: &'static str, at: Point<Pixels>) {
        self.vcx.run_until_parked();
        assert!(self.vcx.debug_bounds(selector).unwrap().contains(&at));
        self.vcx.simulate_mouse_up(at, Left, Default::default());
        self.vcx.run_until_parked();
        self.focused();
    }

    fn repaint(&mut self) {
        self.update(|ws, _, cx| {
            ws.project_client_now(cx);
            cx.notify();
        });
        self.vcx.run_until_parked();
    }

    fn hints(&mut self, texts: &[&str]) {
        self.update(|ws, _, cx| {
            for (tab, text) in cx.global_mut::<Pcg>().0.tabs.iter_mut().zip(texts) {
                let track = &mut tab.chat.prompt_suggestion;
                let id = &tab.chat.id;
                track.note_start(&json!({"turn_id":id}));
                track.note_complete();
                track.note_suggestion(&json!({"turn_id":id,"text":text}));
            }
            ws.project_client_now(cx);
            crate::prompt_suggestion_glue::sync_composer_input_suggestion(ws, cx);
            cx.notify();
        });
        self.vcx.run_until_parked();
    }

    fn quiet(&mut self) {
        match self.rx.try_recv() {
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
            Ok(Command::Rpc { method, params, .. }) => panic!("unexpected {method}: {params}"),
            _ => panic!("expected a quiet, connected command channel"),
        }
    }

    fn sent_once(&mut self, session: &str, text: &str) {
        let sent = self.requests();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let id = sent[0].1["submission_id"].as_str().unwrap();
        assert!(!id.is_empty());
        assert_eq!(
            sent,
            [(
                "prompt.submit".into(),
                json!({
                    "profile":"default", "session_id":session, "submission_id":id, "text":text
                })
            )]
        );
    }
}

#[gpui::test]
fn delete_result_while_pressing_send_leaves_remaining_draft_alone(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.other("only B");
    chat.commit("only A");
    let at = chat.down(SEND);
    chat.update(|ws, _, cx| {
        crate::delete_modal::finish_live_delete(
            ws,
            ws.live.connection_generation,
            "default",
            "sess-1",
            Some(Ok(())),
            cx,
        );
    });
    chat.vcx.run_until_parked();
    chat.check("only B", "only B", false);
    assert_eq!(chat.requests(), []);
    chat.release(SEND, at);
    chat.quiet();
    chat.check("only B", "only B", false);
    chat.read(|_, cx| {
        assert_eq!(
            cx.global::<DraftStoreGlobal>().store.get("default:sess-1"),
            None
        )
    });
    chat.vcx.simulate_click(at, Default::default());
    chat.sent_once("sess-2", "only B");
    chat.check("", "", false);
}

#[gpui::test]
fn same_text_round_trip_retires_press_and_callback(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("same");
    chat.commit("same");
    let old = chat.update(|ws, _, cx| composer_callback(ws, cx));
    let at = chat.down(SEND);
    // No intermediate frame: a view id alone would match again on release.
    chat.update(|ws, w, cx| {
        ws.handle_shell_action(ShellAction::SelectTab(b), w, cx);
        ws.handle_shell_action(ShellAction::SelectTab(a), w, cx);
    });
    chat.vcx.update(|w, cx| old(ComposerAction::Submit, w, cx));
    assert_eq!(chat.requests(), []);
    chat.release(SEND, at);
    chat.quiet();
    chat.check("same", "same", false);
    let at = chat.down(SEND);
    chat.repaint();
    chat.release(SEND, at);
    chat.sent_once("sess-1", "same");
    chat.check("", "", false);
}

fn replace_list(cx: &mut TestAppContext, marked: bool, prefix: &str, typed: &str, picked: &str) {
    let mut chat = Chat::new(cx, false);
    let (_, b) = chat.other(prefix);
    chat.commit("@di");
    if marked {
        chat.mark("に");
    }
    let at = chat.down(ROW);
    chat.update(|ws, w, cx| {
        ws.handle_shell_action(ShellAction::SelectTab(b), w, cx);
        ws.composer_input
            .update(cx, |i, cx| i.replace_text_in_range(None, typed, w, cx));
    });
    chat.vcx.run_until_parked();
    let before = format!("{prefix}{typed}");
    chat.check(&before, &before, false);
    assert_eq!(chat.requests(), []);
    chat.release(ROW, at);
    chat.check(&before, &before, false);
    chat.vcx.simulate_click(at, Default::default());
    chat.check(picked, picked, false);
    chat.quiet();
    chat.read(|_, cx| {
        assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "@di");
        assert_eq!(
            cx.global::<DraftStoreGlobal>().store.get("default:sess-1"),
            Some("@di")
        );
    });
}

#[gpui::test]
fn replacement_row_during_preedit(cx: &mut TestAppContext) {
    replace_list(cx, true, "@f", "il", "@file:");
}

#[gpui::test]
fn identical_row_in_replacement_chat(cx: &mut TestAppContext) {
    replace_list(cx, false, "@d", "i", "@diff ");
}

#[gpui::test]
fn replacement_hint_needs_a_fresh_click(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (_, b) = chat.other("");
    chat.hints(&["A suggestion", "B suggestion"]);
    let old = chat.update(|ws, _, cx| composer_callback(ws, cx));
    let at = chat.down(HINT);
    chat.action(ShellAction::SelectTab(b));
    chat.vcx
        .update(|w, cx| old(ComposerAction::AcceptPromptSuggestion, w, cx));
    chat.check("", "", false);
    assert_eq!(chat.requests(), []);
    chat.release(HINT, at);
    chat.check("", "", false);
    chat.vcx.simulate_click(at, Default::default());
    chat.check("B suggestion", "B suggestion", false);
    chat.vcx.simulate_keystrokes("secondary-z");
    chat.check("", "", false);
    chat.vcx.simulate_keystrokes("tab");
    chat.check("B suggestion", "B suggestion", false);
    chat.quiet();
}

fn marked_press(
    cx: &mut TestAppContext,
    selector: &'static str,
    initial: &str,
    commit: &str,
    picked: &str,
) {
    let mut chat = Chat::new(cx, false);
    chat.commit(initial);
    let at = chat.down(selector);
    chat.mark("に");
    chat.release(selector, at);
    chat.check(&format!("{initial}に"), initial, true);
    chat.quiet();
    let at = chat.down(selector);
    chat.check(&format!("{initial}に"), initial, true);
    chat.commit(commit);
    chat.release(selector, at);
    chat.quiet();
    let after = format!("{initial}{commit}");
    chat.check(&after, &after, false);
    let at = chat.down(selector);
    chat.repaint();
    chat.release(selector, at);
    if selector == SEND {
        chat.sent_once("sess-1", &after);
    }
    chat.check(picked, picked, false);
    chat.quiet();
}

#[gpui::test]
fn send_requires_unmarked_press_and_release(cx: &mut TestAppContext) {
    marked_press(cx, SEND, "first", "日本", "");
}

#[gpui::test]
fn completion_requires_unmarked_press_and_release(cx: &mut TestAppContext) {
    marked_press(cx, ROW, "@di", "f", "@diff ");
}

#[gpui::test]
fn hint_requires_unmarked_press_and_release(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.hints(&["suggestion"]);
    let at = chat.down(HINT);
    chat.mark("に");
    // A full repaint hides the hint during composition. Its old hitbox can
    // still receive events before the workspace has drawn again.
    chat.vcx.simulate_mouse_up(at, Left, Default::default());
    chat.check("に", "", true);
    chat.focused();
    chat.mark("");
    chat.repaint();
    let at = chat.vcx.debug_bounds(HINT).unwrap().center();
    let input = chat.update(|ws, _, _| ws.composer_input.clone());
    chat.vcx.update(|w, cx| {
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "に", None, w, cx)
        });
        assert!(input.read(cx).marked_range().is_some());
        w.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: at,
                button: Left,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        input.update(cx, |i, cx| i.replace_text_in_range(None, "", w, cx));
    });
    chat.repaint();
    chat.release(HINT, at);
    chat.check("", "", false);
    let at = chat.down(HINT);
    chat.repaint();
    chat.release(HINT, at);
    chat.check("suggestion", "suggestion", false);
    chat.quiet();
}

#[gpui::test]
fn second_window_press_belongs_to_displayed_chat(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.other("second");
    chat.commit("first");
    let second = cx.add_window(|w, cx| {
        let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        let client = &mut cx.global_mut::<Pcg>().0;
        let first = client.tabs[0].view_id;
        client.select(1);
        crate::window_tabs::show_apart(&mut ws, Some(first), w, cx);
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        ws
    });
    let mut other = VisualTestContext::from_window(second.into(), cx);
    other.run_until_parked();
    chat.check("first", "first", false);
    assert_eq!(chat.requests(), []);
    chat.mark("に");
    let at = other.debug_bounds(SEND).unwrap().center();
    other.simulate_mouse_down(at, Left, Default::default());
    second
        .update(&mut other, |ws, _, cx| {
            assert_eq!(cx.global::<Pcg>().0.selected, 0);
            assert_eq!(ws.composer_input.read(cx).text(), "second");
            cx.notify();
        })
        .unwrap();
    other.run_until_parked();
    other.simulate_mouse_up(at, Left, Default::default());
    chat.sent_once("sess-2", "second");
    chat.check("firstに", "first", true);
    second
        .read_with(&other, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.selected, 0);
            assert_eq!(ws.composer_input.read(cx).text(), "");
            assert_eq!(ws.workspace.composer.text, "");
            let (_, view, text) = ws.live_draft.as_ref().unwrap();
            assert_eq!(*view, c.tabs[1].view_id);
            assert_eq!(text, "");
            assert_eq!(c.tabs[1].draft, "");
            assert_eq!(
                cx.global::<DraftStoreGlobal>().store.get("default:sess-2"),
                None
            );
        })
        .unwrap();
}

#[gpui::test]
fn marked_send_preserves_focus_paste_and_hot_path(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    cx.update(crate::bootstrap::install_app_menus);
    chat.vcx.simulate_keystrokes("a b c");
    counts();
    for s in ["東", "東京", "東京"] {
        chat.mark(s);
    }
    assert_eq!(counts(), PaneRenderCounts::ZERO);
    let at = chat.down(SEND);
    chat.release(SEND, at);
    // Switching from keyboard to pointer can refresh the transcript, but
    // blocking the click must not rebuild adjacent panes or trigger a second pass.
    let panes = counts();
    assert_eq!((panes.sidebar, panes.overview), (0, 0));
    assert!(panes.transcript <= 1, "{panes:?}");
    chat.check("abc東京", "abc", true);
    chat.commit("東京");
    chat.vcx
        .write_to_clipboard(gpui::ClipboardItem::new_string(" pasted".into()));
    chat.vcx.simulate_keystrokes("secondary-v");
    chat.check("abc東京pasted", "abc東京pasted", false);
    chat.vcx.simulate_keystrokes("enter");
    chat.sent_once("sess-1", "abc東京pasted");
    chat.check("", "", false);
}

#[gpui::test]
fn primary_pressed_with_only_preedit_cannot_turn_into_send(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.mark("に");
    chat.update(|_, _, cx| cx.global_mut::<Pcg>().0.phase = Phase::Connecting);
    chat.repaint();
    chat.read(|ws, _| assert!(ws.workspace.composer.send_disabled));
    let at = chat.down(SEND);
    chat.release(SEND, at);
    chat.check("に", "", true);
    chat.update(|_, _, cx| cx.global_mut::<Pcg>().0.phase = Phase::Online);
    chat.repaint();
    chat.read(|ws, _| assert!(!ws.workspace.composer.send_disabled));
    let at = chat.down(SEND);
    chat.commit("日本");
    chat.check("日本", "日本", false);
    assert_eq!(chat.requests(), []);
    chat.release(SEND, at);
    chat.quiet();
    chat.check("日本", "日本", false);
    chat.vcx.simulate_click(at, Default::default());
    chat.sent_once("sess-1", "日本");
    chat.check("", "", false);
}
