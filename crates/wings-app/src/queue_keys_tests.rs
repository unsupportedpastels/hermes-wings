use gpui::{Focusable, TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::Command;
use wings_protocol::core::queue::QueuedPrompt;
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
    /// A running chat with `queued` waiting and "sent before" in the prompt history.
    fn new(queued: &[&str], cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-1".into();
        client.tabs[0].chat.busy = true;
        for text in queued {
            client.tabs[0].queue.entries.push(QueuedPrompt {
                id: format!("id-{text}"),
                text: (*text).into(),
                ..Default::default()
            });
        }
        while rx.try_recv().is_ok() {}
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
            ws.composer_input.update(cx, |input, _| {
                input.prompt_history_mut().push("sent before");
            });
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self { win, vcx, rx };
        rig.settle();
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

    fn text(&self) -> String {
        let read =
            |ws: &WingsWorkspace, cx: &gpui::App| ws.composer_input.read(cx).text().to_owned();
        self.win.read_with(&self.vcx, read).unwrap()
    }

    /// The queue's texts, and the one being edited.
    fn queue(&mut self) -> (Vec<String>, Option<String>) {
        self.vcx.update(|_, cx| {
            let queue = &cx.global::<Pcg>().0.tabs[0].queue;
            let texts = queue.entries.iter().map(|e| e.text.clone()).collect();
            (texts, queue.editing_id().map(str::to_owned))
        })
    }

    fn sent(&mut self) -> usize {
        let mut sent = 0;
        while let Ok(command) = self.rx.try_recv() {
            if let Command::Rpc { method, .. } = command {
                sent += usize::from(method == "prompt.submit");
            }
        }
        sent
    }
}

#[gpui::test]
fn up_in_an_empty_box_opens_the_newest_queued_message_not_an_old_prompt(cx: &mut TestAppContext) {
    let mut rig = Rig::new(&["one", "two"], cx);
    rig.keys("up");
    assert_eq!(rig.text(), "two");
    assert_eq!(rig.queue().1.as_deref(), Some("id-two"));
    // Enter puts it back where it was: still queued once, and nothing was sent.
    rig.keys("end ! enter");
    assert_eq!(rig.text(), "");
    assert_eq!(rig.queue(), (vec!["one".into(), "two!".into()], None));
    assert_eq!(rig.sent(), 0);
}

#[gpui::test]
fn up_and_down_walk_the_queue_and_keep_each_edit(cx: &mut TestAppContext) {
    let mut rig = Rig::new(&["one", "two"], cx);
    rig.keys("up end 2 up");
    assert_eq!(rig.text(), "one");
    // At the oldest message Up stays.
    rig.keys("up end 1 down");
    assert_eq!(rig.text(), "two2");
    rig.keys("down");
    assert_eq!(rig.text(), "");
    assert_eq!(rig.queue(), (vec!["one1".into(), "two2".into()], None));
}

#[gpui::test]
fn the_history_still_answers_without_a_queue_and_a_draft_is_never_replaced(
    cx: &mut TestAppContext,
) {
    let mut rig = Rig::new(&[], cx);
    rig.keys("up");
    assert_eq!(rig.text(), "sent before");

    let mut rig = Rig::new(&["one"], cx);
    rig.keys("h i up");
    assert_eq!(rig.queue().1, None);
}
