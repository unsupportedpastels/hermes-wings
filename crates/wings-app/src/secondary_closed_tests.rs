//! Ways to leave a page, and that each one ends with the page gone.

use std::cell::Cell;
use std::rc::Rc;

use crate::globals::WebViewHostGlobal;
use gpui::{BorrowAppContext, TestAppContext, WindowHandle};
use serde_json::json;
use wings_shell::model::NavDestination as Nd;
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::policy::FilePin;
use wings_webview::{LoadRefused, NavState, SecondarySurface, WebViewBackend};

use super::*;
use crate::globals::{register_globals, webview_count};
use crate::{RuntimeOptions, install_test_guards};

thread_local! {
    /// What the log would say.
    pub(super) static NOTES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What the page answers when asked; `None` never answers.
type Answer = Rc<Cell<Option<bool>>>;
type Done = Box<dyn FnOnce(Result<String, String>)>;

struct Page {
    answer: Answer,
    asked: Rc<Cell<u32>>,
    parked: Rc<Cell<bool>>,
    pending: Vec<Done>,
}

impl WebViewBackend for Page {
    fn load_url(&mut self, _: &str) -> Result<(), LoadRefused> {
        Ok(())
    }
    fn load_file(&mut self, _: &str) -> Result<(), LoadRefused> {
        Ok(())
    }
    fn load_html(&mut self, _: &str) {}
    fn set_inspectable(&mut self, _: bool) {}
    fn set_parked(&mut self, parked: bool) {
        self.parked.set(parked);
    }
    fn go_back(&mut self) {}
    fn go_forward(&mut self) {}
    fn reload(&mut self) {}
    fn stop(&mut self) {}
    fn nav_state(&self) -> NavState {
        NavState::default()
    }
    fn file_pin(&self) -> Option<FilePin> {
        None
    }
    fn partition(&self) -> String {
        String::new()
    }
    fn evaluate_script(&mut self, script: &str, done: Done) {
        if !script.contains("__wingsHoldsWork") {
            return done(Ok(String::new()));
        }
        self.asked.set(self.asked.get() + 1);
        match self.answer.get() {
            Some(true) => done(Ok("text".into())),
            Some(false) => done(Ok(String::new())),
            None => self.pending.push(done),
        }
    }
}

struct Rig {
    win: WindowHandle<Ws>,
    answer: Answer,
    asked: Rc<Cell<u32>>,
    parked: Rc<Cell<bool>>,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        let win = cx.add_window(|w, cx| Ws::new_for_options(options, w, cx));
        cx.run_until_parked();
        Self {
            win,
            answer: Rc::new(Cell::new(Some(false))),
            asked: Rc::default(),
            parked: Rc::default(),
        }
    }

    /// Opens Settings on a page that reports itself busy, as every real one does.
    fn open(&self, cx: &mut TestAppContext) {
        self.act(cx, |ws, w, cx| {
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                if !g.test_host_mut().is_mounted() {
                    let page = Page {
                        answer: Rc::clone(&self.answer),
                        asked: Rc::clone(&self.asked),
                        parked: Rc::clone(&self.parked),
                        pending: Vec::new(),
                    };
                    let make = || Ok((Box::new(page) as Box<_>, None));
                    g.test_host_mut()
                        .ensure_surface_with(SecondarySurface::Settings, make)
                        .expect("page");
                }
            });
            ws.navigate_to(Nd::Settings, Instant::now(), w, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_dirty(true));
        });
        assert!(self.shown(cx));
    }

    fn act(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Ws, &mut gpui::Window, &mut Context<Ws>),
    ) {
        self.win.update(cx, f).expect("window");
        cx.run_until_parked();
    }

    fn leave(&self, cx: &mut TestAppContext) {
        self.act(cx, |ws, w, cx| {
            ws.navigate_to(Nd::Chats, Instant::now(), w, cx);
        });
    }

    fn shown(&self, cx: &mut TestAppContext) -> bool {
        self.win
            .update(cx, |ws, _, cx| ws.secondary.is_shown(cx))
            .expect("window")
    }

    fn pages(&self, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| webview_count(cx))
    }
}

fn pass(cx: &mut TestAppContext, time: Duration) {
    cx.background_executor.advance_clock(time);
    cx.run_until_parked();
}

const SECOND: Duration = Duration::from_secs(1);

/// A hidden page leaves the window at once, which frees its drawing surfaces.
#[gpui::test]
fn a_hidden_page_leaves_the_window_until_it_is_shown_again(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.open(cx);
    assert!(!rig.parked.get());
    rig.leave(cx);
    assert!(rig.parked.get());
    rig.open(cx);
    assert!(!rig.parked.get());
}

#[gpui::test]
fn a_busy_page_goes_when_it_holds_nothing(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.open(cx);
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL - SECOND);
    assert_eq!((rig.pages(cx), rig.asked.get()), (1, 0));
    pass(cx, SECOND * 2);
    assert_eq!((rig.pages(cx), rig.asked.get()), (0, 1));
}

#[gpui::test]
fn unsaved_work_is_kept_and_the_page_goes_once_it_is_saved(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.answer.set(Some(true));
    rig.open(cx);
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL + SECOND);
    for _ in 0..30 {
        pass(cx, ASK_AGAIN);
    }
    assert_eq!((rig.pages(cx), rig.asked.get()), (1, 31));
    rig.answer.set(Some(false));
    pass(cx, ASK_AGAIN);
    assert_eq!(rig.pages(cx), 0);
}

#[gpui::test]
fn a_page_that_hangs_goes_too(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.answer.set(None);
    rig.open(cx);
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL);
    pass(cx, ANSWER_WAIT);
    assert_eq!(rig.pages(cx), 1, "one missed answer may be a slow page");
    for _ in 1..MAX_UNANSWERED {
        pass(cx, ASK_AGAIN);
        pass(cx, ANSWER_WAIT);
    }
    assert_eq!(rig.pages(cx), 0);
}

/// Clicking Chats again, or another chat, must not give the closed page three more minutes.
#[gpui::test]
fn moving_between_chats_does_not_restart_the_wait(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.open(cx);
    rig.leave(cx);
    for _ in 0..4 {
        pass(cx, SECONDARY_IDLE_TTL / 5);
        rig.leave(cx);
    }
    pass(cx, SECONDARY_IDLE_TTL / 5 + SECOND);
    assert_eq!(rig.pages(cx), 0);
}

/// Opening a group chat, for one, selects the chat view directly.
#[gpui::test]
fn a_page_left_without_navigating_goes_too(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.open(cx);
    rig.act(cx, |ws, _, cx| {
        ws.shell.select_nav(Nd::Chats);
        cx.notify();
    });
    assert!(!rig.shown(cx));
    pass(cx, SECONDARY_IDLE_TTL + SECOND);
    assert_eq!(rig.pages(cx), 0);
}

#[gpui::test]
fn a_page_opened_again_stays_and_waits_anew(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.open(cx);
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL - SECOND);
    rig.open(cx);
    pass(cx, SECONDARY_IDLE_TTL * 2);
    assert_eq!((rig.pages(cx), rig.asked.get()), (1, 0));
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL - SECOND);
    assert_eq!(rig.pages(cx), 1);
    pass(cx, SECOND * 2);
    assert_eq!(rig.pages(cx), 0);
}

/// The user's case: Plugins, switch one off and on, back to the chat, wait. The switch neither
/// makes a new page nor gives the old one more time, and the log tells the whole story.
#[gpui::test]
fn the_plugins_page_goes_after_a_plugin_was_switched(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.open(cx);
    rig.act(cx, |ws, w, cx| {
        ws.open_dest_route(Nd::Plugins, "/capabilities?tab=plugins", w, cx)
            .expect("plugins page");
    });
    let before = cx
        .read_global::<WebViewHostGlobal, _>(|g, _| g.test_host().and_then(|h| h.current_handle()));
    let send = |cx: &mut TestAppContext, message: serde_json::Value| {
        rig.act(cx, |ws, w, cx| {
            let message = message.to_string();
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &message, w, cx);
        });
    };
    for (id, on) in [("a", false), ("b", true)] {
        let dirty = |dirty: bool| json!({"type": "guest.dirtyStateChanged", "payload": {"dirty": dirty, "reasons": ["in-flight-write"]}});
        send(cx, dirty(true));
        send(
            cx,
            json!({"type": "guest.bridge", "payload": {
                "id": id, "method": "pluginDecisions.write", "args": [{"icarus-flight": on}],
            }}),
        );
    }
    let after = cx
        .read_global::<WebViewHostGlobal, _>(|g, _| g.test_host().and_then(|h| h.current_handle()));
    assert_eq!(before, after, "the switch must not make a new page");
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL + SECOND);
    assert_eq!(rig.pages(cx), 0);
    let notes = NOTES.with_borrow(Clone::clone);
    let want = [
        "shown: /settings",
        "shown: /capabilities",
        "hidden",
        "dropped: holds nothing",
    ];
    assert_eq!(notes[notes.len() - want.len()..], want);
}

#[gpui::test]
fn the_log_says_why_a_page_was_kept(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.answer.set(Some(true));
    rig.open(cx);
    rig.leave(cx);
    pass(cx, SECONDARY_IDLE_TTL);
    pass(cx, ASK_AGAIN);
    let notes = NOTES.with_borrow(Clone::clone);
    let want = ["hidden", "kept: unsaved text"];
    assert_eq!(notes[notes.len() - 2..], want, "once per reason");
}
