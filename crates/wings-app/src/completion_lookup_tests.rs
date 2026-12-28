use std::time::Duration;

use gpui::{Focusable, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};

use super::Pcg;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    vcx: VisualTestContext,
    rx: UnboundedReceiver<Command>,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-1".into();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            let focus = ws.composer_input.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self { win, vcx, rx };
        rig.settle();
        rig.asked();
        rig
    }

    fn settle(&mut self) {
        let _ = self.vcx.refresh();
        self.vcx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.vcx.simulate_keystrokes(keys);
        self.settle();
    }

    fn pause(&mut self) {
        self.vcx.executor().advance_clock(Duration::from_millis(61));
        self.settle();
    }

    /// The lookups sent since the last call.
    fn asked(&mut self) -> Vec<(u64, String, Value)> {
        let mut out = Vec::new();
        while let Ok(command) = self.rx.try_recv() {
            if let Command::Rpc { id, method, params } = command
                && ["commands.catalog", "complete.slash", "complete.path"]
                    .contains(&method.as_str())
            {
                out.push((id, method, params));
            }
        }
        out
    }

    fn answer(&mut self, id: u64, value: Value) {
        let answer = |ws: &mut WingsWorkspace, _: &mut gpui::Window, cx: &mut gpui::Context<_>| {
            let result = Ok(value);
            cx.global_mut::<Pcg>().0.event(Event::Result { id, result });
            ws.project_client_now(cx);
            cx.notify();
        };
        self.win.update(&mut self.vcx, answer).unwrap();
        self.settle();
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.vcx.debug_bounds(selector).is_some()
    }

    fn list(&self) -> Vec<String> {
        let read = |ws: &WingsWorkspace, _: &gpui::App| {
            let items = ws.workspace.composer.completion_items.iter();
            items.map(|item| item.insert.clone()).collect()
        };
        self.win.read_with(&self.vcx, read).unwrap()
    }

    fn text(&self) -> String {
        let read =
            |ws: &WingsWorkspace, cx: &gpui::App| ws.composer_input.read(cx).text().to_owned();
        self.win.read_with(&self.vcx, read).unwrap()
    }
}

fn commands(names: &[&str]) -> Value {
    let items: Vec<_> = names
        .iter()
        .map(|name| json!({ "text": name, "display": name, "meta": "" }))
        .collect();
    json!({ "items": items, "replace_from": 1 })
}

#[gpui::test]
fn commands_are_looked_up_once_typing_pauses_and_the_wait_is_shown(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.keys("/ h e");
    assert!(rig.shows("composer-completion-waiting"));
    assert!(rig.asked().is_empty(), "nothing while typing goes on");
    rig.pause();
    let asked = rig.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        (asked[0].1.as_str(), &asked[0].2["text"]),
        ("complete.slash", &json!("/he"))
    );
    rig.answer(asked[0].0, commands(&["/help", "/heartbeat"]));
    assert_eq!(rig.list(), ["/help", "/heartbeat"]);
    assert!(!rig.shows("composer-completion-waiting"));

    // The next letter narrows that list at once, instead of blinking.
    rig.keys("l");
    assert_eq!(rig.list(), ["/help"]);
    // Neither a repaint nor a cursor key asks again.
    rig.pause();
    assert_eq!(rig.asked().len(), 1);
    rig.keys("left right");
    rig.pause();
    assert!(rig.asked().is_empty());
}

#[gpui::test]
fn a_search_without_results_says_so_and_enter_still_sends(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.keys("/ x");
    rig.pause();
    let asked = rig.asked();
    rig.answer(asked[0].0, commands(&[]));
    assert!(rig.shows("composer-completion-none"));
    rig.keys("backspace backspace h i");
    assert!(!rig.shows("composer-completion-popover"));
    // Words after a command that has no options ask once, not for every word.
    let mut rig = Rig::new(cx);
    rig.keys("/ g o space a");
    rig.pause();
    let asked = rig.asked();
    rig.answer(asked[0].0, commands(&[]));
    assert!(!rig.shows("composer-completion-popover"));
    rig.keys("b c space d");
    rig.pause();
    assert!(rig.asked().is_empty());
}

#[gpui::test]
fn files_are_found_and_tab_looks_inside_a_folder(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.keys("@ s r");
    rig.pause();
    let asked = rig.asked();
    assert_eq!(
        (asked[0].1.as_str(), &asked[0].2["word"]),
        ("complete.path", &json!("@sr"))
    );
    let items = json!({ "items": [
        { "text": "@folder:src/", "display": "src/", "meta": "dir" },
        { "text": "@file:srv.rs", "display": "srv.rs", "meta": "" },
    ] });
    rig.answer(asked[0].0, items);
    assert_eq!(rig.list(), ["@folder:src", "@file:srv.rs"]);
    rig.keys("tab");
    assert_eq!(rig.text(), "@src/");
    rig.pause();
    let asked = rig.asked();
    assert_eq!(asked[0].2["word"], "@src/");
    let items =
        json!({ "items": [{ "text": "@file:src/lib.rs", "display": "lib.rs", "meta": "" }] });
    rig.answer(asked[0].0, items);
    rig.keys("enter");
    assert_eq!(rig.text(), "@file:src/lib.rs ");
}

#[gpui::test]
fn an_answer_for_older_text_changes_nothing(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.keys("/ h");
    rig.pause();
    let first = rig.asked();
    rig.keys("e");
    rig.answer(first[0].0, commands(&["/history"]));
    assert!(rig.shows("composer-completion-waiting"));
    assert!(rig.list().is_empty());
    rig.pause();
    let second = rig.asked();
    rig.answer(second[0].0, commands(&["/help"]));
    assert_eq!(rig.list(), ["/help"]);
}

fn check_draft(rig: &Rig, want: &str) {
    rig.win
        .read_with(&rig.vcx, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            let shown = &c.tabs[c.selected];
            let (generation, view, mirrored) = ws.live_draft.as_ref().unwrap();
            assert_eq!(*generation, ws.live.connection_generation);
            assert_eq!(*view, shown.view_id);
            assert_eq!(mirrored, want);
            assert_eq!(shown.draft, want);
            assert_eq!(ws.workspace.composer.text, want);
            let input = ws.composer_input.read(cx);
            assert_eq!(input.text(), want);
            assert_eq!(input.selected_range(), want.len()..want.len());
        })
        .unwrap();
}

#[gpui::test]
fn completion_folder_history_survives_same_chat_projection(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.keys("@ s r");
    for (query, path) in [("@sr", "src/"), ("@src/", "src/ui/")] {
        rig.pause();
        let asked = rig.asked();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].1, "complete.path");
        assert_eq!(asked[0].2["word"], query);
        let folder = format!("@folder:{path}");
        rig.answer(
            asked[0].0,
            json!({"items":[{"text":folder,"display":path,"meta":"dir"}]}),
        );
        rig.keys("tab");
        check_draft(&rig, &format!("@{path}"));
    }
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    rig.settle();
    rig.keys("secondary-z");
    check_draft(&rig, "@src/");
    rig.vcx.dispatch_action(crate::bootstrap::Undo);
    rig.settle();
    check_draft(&rig, "@sr");
    rig.vcx.dispatch_action(crate::bootstrap::Redo);
    rig.settle();
    check_draft(&rig, "@src/");
    rig.keys("secondary-shift-z");
    check_draft(&rig, "@src/ui/");
}

fn switch_after_pick(cx: &mut TestAppContext, destination: &str, queued: bool) -> Rig {
    use wings_protocol::core::queue::QueuedPrompt;
    use wings_shell::model::ShellAction;

    let mut rig = Rig::new(cx);
    let other = rig
        .win
        .update(&mut rig.vcx, |ws, _, cx| {
            let other_view = {
                let c = &mut cx.global_mut::<Pcg>().0;
                c.new_tab();
                assert_eq!(c.tabs.len(), 2);
                let tab = &mut c.tabs[1];
                tab.chat.id = "sess-2".into();
                if queued {
                    tab.chat.busy = true;
                    tab.draft = "prior draft".into();
                    tab.queue.entries.push(QueuedPrompt {
                        id: "q1".into(),
                        text: destination.into(),
                        ..QueuedPrompt::default()
                    });
                    assert_eq!(c.selected, 1);
                    assert!(c.begin_queued_edit("q1"));
                } else {
                    tab.draft = destination.into();
                }
                let view = c.tabs[1].view_id;
                assert_ne!(view, c.tabs[0].view_id);
                c.select(0);
                view
            };
            ws.project_client_now(cx);
            ws.live
                .tab_view_ids
                .iter()
                .find_map(|(id, &v)| (v == other_view).then(|| id.clone()))
                .expect("second tab projected")
        })
        .unwrap();
    rig.settle();
    rig.keys("@ d i");
    assert_eq!(rig.list(), ["@diff"]);
    rig.keys("enter");
    check_draft(&rig, "@diff ");
    // Leave the completion on the redo stack for the queued-edit case.
    if queued {
        rig.keys("secondary-z");
        check_draft(&rig, "@di");
    }
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::SelectTab(other), w, cx);
            assert_eq!(cx.global::<Pcg>().0.selected, 1);
            w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
        })
        .unwrap();
    rig.settle();
    check_draft(&rig, destination);
    rig
}

#[gpui::test]
fn completion_undo_cannot_cross_equal_chat_drafts(cx: &mut TestAppContext) {
    let mut rig = switch_after_pick(cx, "@diff ", false);
    rig.vcx.dispatch_action(crate::bootstrap::Undo);
    rig.settle();
    check_draft(&rig, "@diff ");
    rig.keys("secondary-shift-z");
    check_draft(&rig, "@diff ");
    rig.win
        .read_with(&rig.vcx, |_, cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.selected, 1);
            assert_eq!(c.tabs[0].draft, "@diff ");
        })
        .unwrap();
}

#[gpui::test]
fn completion_redo_cannot_cross_into_equal_queued_edit(cx: &mut TestAppContext) {
    let mut rig = switch_after_pick(cx, "@di", true);
    rig.vcx.dispatch_action(crate::bootstrap::Redo);
    rig.settle();
    check_draft(&rig, "@di");
    rig.keys("secondary-z");
    check_draft(&rig, "@di");
    rig.win
        .read_with(&rig.vcx, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.selected, 1);
            assert_eq!(c.tabs[0].draft, "@di");
            let queue = &c.tabs[1].queue;
            assert_eq!(queue.editing.as_ref().unwrap().prior_draft, "prior draft");
            assert_eq!(queue.entries[0].text, "@di");
            assert_eq!(
                ws.workspace.composer.queue_ui.editing_id.as_deref(),
                Some("q1")
            );
        })
        .unwrap();
}

#[gpui::test]
fn completion_undo_does_not_replace_a_different_chat_draft(cx: &mut TestAppContext) {
    let mut rig = switch_after_pick(cx, "different", false);
    rig.keys("secondary-z");
    check_draft(&rig, "different");
    rig.keys("secondary-shift-z");
    check_draft(&rig, "different");
}
