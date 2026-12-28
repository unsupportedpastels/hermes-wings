//! Exercise the focused editor, the live draft subscriber and the protocol command channel.
use super::{
    ConnectionMode, WingsWorkspace as Ws,
    draft_store::{DraftStoreGlobal, tab_draft_key},
    find_glue,
};
use crate::{
    RuntimeOptions,
    globals::{ProtocolClientGlobal as Pcg, register_globals},
    install_test_guards,
};
use gpui::{
    Context, EntityInputHandler, Focusable, TestAppContext, VisualTestContext, Window, WindowHandle,
};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::ComposerInput;
use wings_protocol::{
    api::Command,
    core::{Client, Phase},
};
use wings_shell::model::ShellAction;

#[path = "workspace_handoff_tests.rs"]
mod handoff;

struct Chat {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    rx: UnboundedReceiver<Command>,
}

impl Chat {
    fn new(cx: &mut TestAppContext, busy: bool) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-1".into();
        client.tabs[0].chat.busy = busy;
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
            // Use the real stash and debounce, with no backing path.
            cx.set_global(DraftStoreGlobal::default());
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            w.activate_window();
            w.focus(&ws.composer_input.focus_handle(cx), cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        let mut chat = Self { win, vcx, rx };
        chat.requests();
        chat
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Window, &mut Context<Ws>) -> R) -> R {
        self.win.update(&mut self.vcx, f).unwrap()
    }

    fn read(&self, f: impl FnOnce(&Ws, &gpui::App)) {
        self.win.read_with(&self.vcx, f).unwrap();
    }

    fn pause(&self) {
        self.vcx
            .executor()
            .advance_clock(Duration::from_millis(500));
    }

    fn edit(
        &mut self,
        op: impl FnOnce(&mut ComposerInput, &mut Window, &mut Context<ComposerInput>),
    ) {
        self.update(|ws, w, cx| ws.composer_input.update(cx, |i, cx| op(i, w, cx)));
        self.vcx.run_until_parked();
    }

    fn mark(&mut self, text: &str) {
        self.edit(|i, w, cx| i.replace_and_mark_text_in_range(None, text, None, w, cx));
    }

    fn commit(&mut self, text: &str) {
        self.edit(|i, w, cx| i.replace_text_in_range(None, text, w, cx));
    }

    fn requests(&mut self) -> Vec<(String, Value)> {
        let mut sent = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && (method.starts_with("prompt.")
                    || method == "session.create"
                    || method == "session.mutate"
                    || method == "complete.path")
            {
                sent.push((method, params));
            }
        }
        sent
    }

    fn check(&self, visible: &str, committed: &str, marked: bool) {
        self.read(|ws, cx| {
            let i = ws.composer_input.read(cx);
            assert_eq!(i.text(), visible);
            assert_eq!(i.marked_range().is_some(), marked);
            let c = &cx.global::<Pcg>().0;
            let tab = &c.tabs[c.selected];
            let key = tab_draft_key(tab).unwrap();
            let saved = cx.global::<DraftStoreGlobal>().store.get(&key);
            assert_eq!(saved, (!committed.is_empty()).then_some(committed));
            assert_eq!(ws.workspace.composer.text, committed);
            let (_, view, mirror) = ws.live_draft.as_ref().unwrap();
            assert_eq!(*view, tab.view_id);
            assert_eq!(mirror, committed);
            assert_eq!(tab.draft, committed);
            assert!(tab.queue.entries.is_empty());
        });
    }
}

#[gpui::test]
fn enter_only_sends_once_after_same_text_commit(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.vcx.simulate_input("A😀 ");
    chat.mark("ni");
    chat.mark("你好");
    chat.vcx.simulate_keystrokes("enter");
    assert_eq!(chat.requests(), []);
    chat.check("A😀 你好", "A😀 ", true);
    chat.commit("你好");
    chat.check("A😀 你好", "A😀 你好", false);
    assert_eq!(chat.requests(), []);
    chat.vcx.simulate_keystrokes("enter");
    let sent = chat.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "prompt.submit");
    assert_eq!(sent[0].1["text"], "A😀 你好");
    assert_eq!(sent[0].1["session_id"], "sess-1");
    chat.check("", "", false);
}

#[gpui::test]
fn send_click_does_not_submit_an_unfinished_message(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.vcx.simulate_input("draft ");
    chat.mark("に");
    let at = chat.vcx.debug_bounds("composer-send").unwrap().center();
    chat.vcx.simulate_click(at, Default::default());
    chat.vcx.run_until_parked();
    assert_eq!(chat.requests(), []);
    chat.check("draft に", "draft ", true);
    chat.edit(|i, w, cx| i.unmark_text(w, cx));
    chat.vcx.simulate_click(at, Default::default());
    let sent = chat.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["text"], "draft に");
}

#[gpui::test]
fn composing_enter_cannot_accept_an_older_completion(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.vcx.simulate_keystrokes("@ d i");
    chat.read(|ws, _| {
        assert!(ws.workspace.composer.completion_open);
        assert_eq!(ws.workspace.composer.completion_items[0].insert, "@diff");
    });
    chat.mark("に");
    chat.vcx.simulate_keystrokes("enter");
    chat.check("@diに", "@di", true);
    chat.mark("");
    chat.vcx.simulate_keystrokes("enter");
    chat.check("@diff ", "@diff ", false);
}

#[gpui::test]
fn path_commit_triggers_one_lookup_without_stashing_preedit(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.mark("@とうきょう");
    chat.pause();
    chat.check("@とうきょう", "", true);
    assert_eq!(chat.requests(), []);
    chat.commit("@東京");
    chat.pause();
    chat.check("@東京", "@東京", false);
    let asked = chat.requests();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, "complete.path");
    assert_eq!(asked[0].1["word"], "@東京");
}

#[gpui::test]
fn busy_enter_does_not_queue_or_steer_preedit(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, true);
    chat.vcx.simulate_input("next ");
    chat.mark("に");
    for key in ["secondary-enter", "enter", "shift-enter", "escape"] {
        chat.vcx.simulate_keystrokes(key);
        assert_eq!(chat.requests(), [], "{key}");
        chat.check("next に", "next ", true);
    }
    chat.edit(|i, w, cx| i.unmark_text(w, cx));
    chat.check("next に", "next に", false);
    chat.vcx.simulate_keystrokes("secondary-enter");
    chat.read(|ws, cx| {
        assert!(ws.workspace.composer.busy);
        let q = &cx.global::<Pcg>().0.tabs[0].queue.entries;
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].text, "next に");
    });
}

#[gpui::test]
fn cancel_removes_only_the_preedit_and_commit_can_change_it(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.mark("に");
    chat.pause();
    chat.check("に", "", true);
    chat.mark("");
    chat.check("", "", false);
    chat.vcx.simulate_input("A😀 old!");
    chat.edit(|i, w, cx| i.replace_and_mark_text_in_range(Some(4..7), "ni", None, w, cx));
    chat.mark("你好");
    chat.pause();
    chat.check("A😀 你好!", "A😀 old!", true);
    chat.mark("");
    chat.check("A😀 !", "A😀 !", false);
    chat.mark("とうきょう");
    chat.commit("東京");
    chat.check("A😀 東京!", "A😀 東京!", false);
    assert_eq!(chat.requests(), []);
}

#[gpui::test]
fn blur_commits_but_single_line_find_searches_during_composition(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.mark("かな");
    chat.check("かな", "", true);
    chat.update(find_glue::open_or_refocus);
    chat.vcx.run_until_parked();
    chat.check("かな", "かな", false);
    for (text, marked) in [("nihao", true), ("你好", true), ("你好", false)] {
        chat.update(|ws, w, cx| {
            assert!(ws.find.input.focus_handle(cx).is_focused(w));
            ws.find.input.update(cx, |i, cx| {
                if marked {
                    i.replace_and_mark_text_in_range(None, text, None, w, cx);
                } else {
                    i.replace_text_in_range(None, text, w, cx);
                }
            });
        });
        chat.read(|ws, cx| {
            assert_eq!(ws.workspace.transcript.find.query, text);
            assert_eq!(ws.find.input.read(cx).marked_range().is_some(), marked);
        });
        chat.check("かな", "かな", false);
    }
}

#[gpui::test]
fn editing_a_sent_prompt_stays_clean_until_composition_ends(cx: &mut TestAppContext) {
    use crate::prompt_glue;
    use wings_transcript::model::TranscriptAction;
    let mut chat = Chat::new(cx, false);
    chat.update(|ws, w, cx| {
        cx.global_mut::<Pcg>().0.tabs[0].chat =
            wings_protocol::core::chat::Chat::snapshot(&serde_json::json!({
                "session_id":"sess-1", "stored_session_id":"sess-1", "messages":[
                    {"role":"user", "text":"One", "row_id":1},
                    {"role":"assistant", "text":"Answer", "row_id":2}
                ]
            }));
        ws.project_client_now(cx);
        let id = ws
            .workspace
            .transcript
            .messages
            .iter()
            .find(|m| m.content == "One")
            .unwrap()
            .id
            .clone();
        ws.handle_transcript_action_in(TranscriptAction::EditMessage(id), w, cx);
        prompt_glue::sync(ws, w, cx);
        assert!(ws.prompts.input.focus_handle(cx).is_focused(w));
        ws.prompts.input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(0..3), "二", None, w, cx)
        });
    });
    chat.vcx.run_until_parked();
    chat.read(|ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), "二");
        assert!(!prompt_glue::slot(ws).unwrap().can_send);
    });
    chat.vcx.simulate_keystrokes("enter");
    chat.update(|ws, w, cx| {
        assert!(ws.prompts.input.read(cx).marked_range().is_some());
        ws.prompts
            .input
            .update(cx, |i, cx| i.replace_text_in_range(None, "二", w, cx));
    });
    chat.read(|ws, _| assert!(prompt_glue::slot(ws).unwrap().can_send));
    assert_eq!(chat.requests(), []);
}

#[gpui::test]
fn equal_draft_tab_switch_discards_the_old_mark_not_the_new_draft(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.vcx.simulate_input("base");
    chat.mark("に");
    let other = chat.update(|ws, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.new_tab();
        c.tabs[1].chat.id = "sess-2".into();
        c.tabs[1].draft = "base".into();
        let other = c.tabs[1].view_id;
        let key = tab_draft_key(&c.tabs[1]).unwrap();
        c.select(0);
        cx.global_mut::<DraftStoreGlobal>().store.set(&key, "base");
        ws.project_client_now(cx);
        ws.live
            .tab_view_ids
            .iter()
            .find_map(|(k, &v)| (v == other).then(|| k.clone()))
            .unwrap()
    });
    chat.check("baseに", "base", true);
    chat.update(|ws, w, cx| {
        ws.handle_shell_action(ShellAction::SelectTab(other), w, cx);
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    });
    chat.check("base", "base", false);
    chat.edit(|i, w, cx| i.unmark_text(w, cx));
    chat.vcx.simulate_keystrokes("secondary-z");
    chat.check("base", "base", false);
    chat.read(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 1);
        assert_eq!(c.tabs[0].draft, "base");
    });
}
