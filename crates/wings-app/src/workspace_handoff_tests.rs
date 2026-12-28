//! Drive the actual GPUI adapter, delayed RPC replies and the draft stash across chat changes.
use super::super::workspace_panes::{PaneRenderCounts, take_pane_render_counts as counts};
use super::*;
use gpui::{ElementInputHandler, PlatformInputHandler};
use wings_protocol::api::Event;
use wings_sidebar::model::SidebarAction;

#[path = "workspace_press_tests.rs"]
mod press;

impl Chat {
    fn other(&mut self, text: &str) -> (String, String) {
        self.update(|ws, _, cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            let first = c.tabs[0].view_id;
            c.new_tab();
            c.tabs[1].chat.id = "sess-2".into();
            c.tabs[1].draft = text.into();
            let other = c.tabs[1].view_id;
            let key = tab_draft_key(&c.tabs[1]).unwrap();
            c.select(0);
            cx.global_mut::<DraftStoreGlobal>().store.set(&key, text);
            ws.project_client_now(cx);
            let name = |view| {
                ws.live
                    .tab_view_ids
                    .iter()
                    .find_map(|(k, &v)| (v == view).then(|| k.clone()))
                    .unwrap()
            };
            (name(first), name(other))
        })
    }
    fn action(&mut self, action: ShellAction) {
        self.update(|ws, w, cx| ws.handle_shell_action(action, w, cx));
        self.vcx.run_until_parked();
    }
    fn ask(&mut self, kind: &str) -> u64 {
        self.pause();
        while let Ok(cmd) = self.rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == kind
            {
                return id;
            }
        }
        panic!("no request: {kind}");
    }
    fn answer(&mut self, id: u64, data: Value) {
        self.update(|ws, _, cx| {
            cx.global_mut::<Pcg>().0.event(Event::Result {
                id,
                result: Ok(data),
            });
            ws.project_client_now(cx);
            cx.notify();
        });
        self.vcx.run_until_parked();
    }
    fn adapter(&mut self) -> PlatformInputHandler {
        self.update(|ws, w, cx| {
            PlatformInputHandler::new(
                w.to_async(cx),
                Box::new(ElementInputHandler::new(
                    Default::default(),
                    ws.composer_input.clone(),
                )),
            )
        })
    }

    fn submitted(&mut self, session: &str, text: &str) {
        let sent = self.requests();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "prompt.submit");
        assert_eq!(sent[0].1["session_id"], session);
        assert_eq!(sent[0].1["text"], text);
    }
}

#[gpui::test]
fn passive_reply_never_replaces_preedit_or_sends_a_prefix(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.commit("@sr");
    let first = chat.ask("complete.path");
    chat.answer(
        first,
        serde_json::json!({"items":[{"text":"@file:srv.rs","display":"srv.rs","meta":""}]}),
    );
    chat.commit("v");
    let next = chat.ask("complete.path");
    chat.read(|ws, cx| assert!(ws.composer_input.read(cx).completion_open()));
    chat.mark("に");
    chat.answer(next, serde_json::json!({"items":[]}));
    chat.check("@srvに", "@srv", true);
    chat.vcx.simulate_keystrokes("enter");
    assert!(chat.requests().is_empty());
    chat.commit("に");
    chat.vcx.simulate_keystrokes("enter");
    chat.submitted("sess-1", "@srvに");
}

#[gpui::test]
fn overlay_blur_commits_mark_even_with_completion(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.commit("@di");
    chat.mark("に");
    chat.update(|ws, w, cx| ws.handle_sidebar_action(SidebarAction::FocusSearch, w, cx));
    chat.vcx.run_until_parked();
    chat.check("@diに", "@diに", false);
    chat.update(|ws, w, cx| ws.focus_composer(w, cx));
    chat.vcx.run_until_parked();
    chat.vcx.simulate_keystrokes("secondary-a");
    chat.commit("@di");
    chat.mark("な");
    chat.read(|ws, cx| assert!(ws.composer_input.read(cx).completion_open()));
    chat.action(ShellAction::OpenCommandPalette);
    chat.check("@diな", "@diな", false);
}

#[gpui::test]
fn marked_keys_leave_completion_selection_and_panes_alone(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    // Start in keyboard modality: GPUI refreshes the window on mouse → keyboard.
    chat.vcx.simulate_keystrokes("@ d i");
    chat.read(|ws, _| assert_eq!(ws.workspace.composer.completion_items[0].insert, "@diff"));
    counts();
    for s in ["に", "日本", "日本語", "日本語", "日本人", "日本語"] {
        chat.mark(s);
    }
    assert_eq!(counts(), PaneRenderCounts::ZERO);
    // Up after Enter must not escape a listener that closed its private
    // copy of the list: moving above this line would commit the candidate.
    for key in ["down", "up", "enter", "up", "tab", "escape"] {
        chat.vcx.simulate_keystrokes(key);
        chat.check("@di日本語", "@di", true);
        assert_eq!(counts(), PaneRenderCounts::ZERO, "{key}");
    }
    chat.mark("");
    chat.vcx.simulate_keystrokes("tab");
    chat.check("@diff ", "@diff ", false);
    assert!(counts().transcript > 0);
}

#[gpui::test]
fn switching_drops_outgoing_menu_and_debounce_not_the_first_enter(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("@b");
    chat.commit("@di");
    chat.mark("に");
    chat.action(ShellAction::SelectTab(b.clone()));
    chat.pause();
    assert!(chat.requests().is_empty());
    chat.read(|ws, cx| {
        assert!(!ws.workspace.composer.completion_open);
        assert!(!ws.composer_input.read(cx).completion_open());
    });
    chat.vcx.simulate_keystrokes("enter");
    chat.submitted("sess-2", "@b");
    chat.action(ShellAction::SelectTab(a.clone()));
    chat.check("@di", "@di", false);
    chat.vcx.simulate_keystrokes("secondary-a");
    chat.commit("prose");
    chat.action(ShellAction::SelectTab(b));
    chat.commit("@di");
    chat.read(|ws, _| assert!(ws.workspace.composer.completion_open));
    chat.mark("に");
    chat.action(ShellAction::SelectTab(a));
    chat.vcx.simulate_keystrokes("enter");
    chat.submitted("sess-1", "prose");
}

#[gpui::test]
fn equal_text_does_not_carry_a_selection_or_mark_across_chats(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let text = "A😀 old!";
    let (a, b) = chat.other(text);
    chat.commit(text);
    chat.vcx
        .simulate_keystrokes("left shift-left shift-left shift-left");
    chat.update(|ws, _, cx| ws.project_client_now(cx));
    chat.mark("ni");
    chat.check("A😀 ni!", text, true);
    chat.action(ShellAction::SelectTab(b));
    chat.vcx.simulate_keystrokes("z");
    chat.check("A😀 old!z", "A😀 old!z", false);
    chat.vcx.simulate_keystrokes("secondary-z secondary-a");
    chat.check(text, text, false);
    chat.action(ShellAction::SelectTab(a));
    chat.vcx.simulate_keystrokes("secondary-shift-z x");
    chat.check("A😀 old!x", "A😀 old!x", false);
}

#[gpui::test]
fn adapter_expires_on_switch_and_close_not_on_projection(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("A");
    chat.commit("A");
    let mut old = chat.adapter();
    old.replace_and_mark_text_in_range(None, "に", None);
    chat.update(|ws, _, cx| ws.project_client_now(cx));
    chat.check("Aに", "A", true);
    chat.action(ShellAction::SelectTab(b.clone()));
    old.replace_text_in_range(None, "日本");
    chat.check("A", "A", false);
    let mut second = chat.adapter();
    second.replace_and_mark_text_in_range(None, "に", None);
    old.unmark_text();
    chat.check("Aに", "A", true);
    chat.update(|ws, _, cx| ws.project_client_now(cx));
    second.replace_text_in_range(None, "日本");
    chat.check("A日本", "A日本", false);
    chat.action(ShellAction::SelectTab(a.clone()));
    chat.mark("に");
    let mut closing = chat.adapter();
    chat.action(ShellAction::CloseTab(a));
    closing.replace_text_in_range(Some(1..2), "old");
    chat.vcx.simulate_keystrokes("enter");
    chat.submitted("sess-2", "A日本");
}

#[gpui::test]
fn committed_change_and_tab_switch_in_one_update_save_only_to_departing_chat(
    cx: &mut TestAppContext,
) {
    let mut chat = Chat::new(cx, false);
    chat.commit("A");
    let (a, b) = chat.other("B");
    chat.mark("に");
    chat.update(|ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.replace_text_in_range(None, "日本", w, cx));
        ws.handle_shell_action(ShellAction::SelectTab(b), w, cx);
    });
    chat.vcx.run_until_parked();
    chat.check("B", "B", false);
    chat.action(ShellAction::SelectTab(a.clone()));
    chat.check("A日本", "A日本", false);
    chat.update(|ws, w, cx| {
        let key = tab_draft_key(&cx.global::<Pcg>().0.tabs[0]).unwrap();
        ws.composer_input
            .update(cx, |i, cx| i.replace_text_in_range(None, "!", w, cx));
        ws.handle_shell_action(ShellAction::CloseTab(a), w, cx);
        assert_eq!(
            cx.global::<DraftStoreGlobal>().store.get(&key),
            Some("A日本!")
        );
    });
    chat.check("B", "B", false);
}

#[gpui::test]
fn equal_drafts_do_not_share_a_menu_its_callback_or_late_answer(cx: &mut TestAppContext) {
    use super::super::workspace_panes::composer_callback;
    use wings_composer::model::ComposerAction;
    let mut chat = Chat::new(cx, false);
    let (_, b) = chat.other("@di");
    chat.commit("@di");
    let first = chat.ask("complete.path");
    let old_row = chat.update(|ws, _, cx| composer_callback(ws, cx));
    chat.mark("に");
    chat.action(ShellAction::SelectTab(b));
    chat.read(|ws, _| assert!(!ws.workspace.composer.completion_open));
    chat.vcx.simulate_keystrokes("f");
    let second = chat.ask("complete.path");
    let result = |name: &str| serde_json::json!({"items":[{"text": format!("@file:{name}"), "display": name,"meta":""}]});
    chat.answer(first, result("different.rs"));
    chat.read(|ws, _| assert_eq!(ws.workspace.composer.completion_items[0].insert, "@diff"));
    chat.answer(second, result("diff.rs"));
    chat.vcx
        .update(|w, cx| old_row(ComposerAction::AcceptCompletion(0), w, cx));
    chat.check("@dif", "@dif", false);
    chat.vcx.simulate_keystrokes("tab");
    chat.check("@file:diff.rs ", "@file:diff.rs ", false);
}

#[gpui::test]
fn projection_saves_a_queued_commit_but_not_a_new_mark(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, _) = chat.other("B");
    chat.mark("に");
    chat.update(|ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.replace_text_in_range(None, "日本", w, cx);
            i.replace_and_mark_text_in_range(None, "ご", None, w, cx);
        });
        cx.global_mut::<Pcg>().0.select(1);
        ws.project_client_now(cx);
        ws.composer_input
            .update(cx, |i, cx| i.replace_text_in_range(None, "!", w, cx));
    });
    chat.vcx.run_until_parked();
    chat.check("B!", "B!", false);
    chat.action(ShellAction::SelectTab(a));
    chat.check("日本", "日本", false);
}

#[gpui::test]
fn generation_change_retires_answers_and_adapter_even_when_view_is_reused(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.commit("@sr");
    let first = chat.ask("complete.path");
    chat.answer(
        first,
        serde_json::json!({"items":[{"text":"@file:srv.rs","display":"srv.rs","meta":""}]}),
    );
    let mut old = chat.adapter();
    chat.mark("に");
    chat.update(|ws, _, cx| {
        let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
        tab.mentions = Default::default();
        ws.live.connection_generation += 1;
        ws.project_client_now(cx);
        cx.notify();
    });
    chat.vcx.run_until_parked();
    old.replace_text_in_range(None, "old");
    chat.check("@sr", "@sr", false);
    chat.read(|ws, _| assert!(!ws.workspace.composer.completion_open));
    chat.vcx.simulate_keystrokes("v");
    chat.read(|ws, _| assert!(ws.workspace.composer.completion_items.is_empty()));
    chat.ask("complete.path");
}
#[gpui::test]
fn moving_an_empty_chat_here_cannot_inherit_prior_text(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.other("");
    chat.commit("from A");
    let mut old = chat.adapter();
    chat.mark("に");
    chat.update(|ws, w, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let prev = c.tabs[0].view_id;
        c.select(1);
        crate::window_tabs::show_apart(ws, Some(prev), w, cx);
    });
    chat.vcx.run_until_parked();
    old.replace_text_in_range(None, "old");
    chat.vcx.simulate_keystrokes("z");
    chat.read(|ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(ws.composer_input.read(cx).text(), "z");
        assert_eq!(ws.workspace.composer.text, "z");
        assert_eq!(c.tabs[0].draft, "from A");
        assert_eq!(c.tabs[1].draft, "z");
    });
}

#[gpui::test]
fn pending_command_cannot_borrow_another_chats_answers(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("");
    chat.commit("/h");
    let pending = chat.ask("complete.slash");
    chat.action(ShellAction::SelectTab(b));
    chat.commit("/h");
    let answered = chat.ask("complete.slash");
    let commands = |name: &str| serde_json::json!({"items":[{"text":name, "display":name,"meta":""}],"replace_from":1});
    chat.answer(answered, commands("/help"));
    chat.read(|ws, _| assert_eq!(ws.workspace.composer.completion_items[0].insert, "/help"));
    chat.action(ShellAction::SelectTab(a));
    chat.commit("e");
    chat.read(|ws, _| assert!(ws.workspace.composer.completion_items.is_empty()));
    chat.answer(pending, commands("/hello"));
    chat.check("/he", "/he", false);
}

#[gpui::test]
fn submitted_prompt_recall_stays_with_the_sending_chat(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("");
    chat.commit("sent in A");
    chat.vcx.simulate_keystrokes("enter");
    chat.submitted("sess-1", "sent in A");
    chat.action(ShellAction::SelectTab(b));
    chat.vcx.simulate_keystrokes("up");
    chat.check("", "", false);
    chat.action(ShellAction::SelectTab(a));
    chat.vcx.simulate_keystrokes("up");
    chat.check("sent in A", "sent in A", false);
}
