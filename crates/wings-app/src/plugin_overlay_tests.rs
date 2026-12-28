use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Focusable, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle, point, px,
    size,
};
use serde_json::Value;
use wings_composer::model::ComposerMenu;
use wings_shell::model::NavDestination;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_webview::plugin_overlay::{OverlayVisibility, RecordingOverlayLayer};

use super::{attach, detach, handle_message, note_user_gesture};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

/// A workspace window with a recording layer in place of the plugin page.
struct Rig {
    window: WindowHandle<WingsWorkspace>,
    cx: VisualTestContext,
    layer: RecordingOverlayLayer,
    scripts: Rc<RefCell<Vec<String>>>,
}

fn message(index: usize, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: format!("m-{index}"),
        role: [MessageRole::User, MessageRole::Assistant][index % 2],
        content: content.into(),
        ..Default::default()
    }
}

impl Rig {
    fn new(messages: Vec<TranscriptMessage>, cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let options = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.active_session_id = (!messages.is_empty()).then(|| "s-1".into());
        loaded.transcript.messages = messages.into();
        let window = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, options, cx)
        });
        let mut rig = Self {
            window,
            cx: VisualTestContext::from_window(window.into(), cx),
            layer: RecordingOverlayLayer::default(),
            scripts: Rc::default(),
        };
        rig.edit(|_| {});
        rig
    }

    fn attached(messages: Vec<TranscriptMessage>, cx: &mut TestAppContext) -> Self {
        let mut rig = Self::new(messages, cx);
        let (layer, scripts) = (rig.layer.clone(), Rc::clone(&rig.scripts));
        rig.window
            .update(&mut rig.cx, |ws, _, cx| {
                let run = Rc::new(move |script| scripts.borrow_mut().push(script));
                attach(ws, Box::new(layer), run, cx);
            })
            .expect("window");
        rig.draw();
        rig
    }

    fn in_use(messages: Vec<TranscriptMessage>, cx: &mut TestAppContext) -> Self {
        let mut rig = Self::attached(messages, cx);
        rig.post(r#"{"type":"demand","used":true,"activity":true}"#);
        rig
    }

    fn draw(&mut self) {
        self.cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
        });
        self.cx.run_until_parked();
    }

    fn edit(&mut self, change: impl FnOnce(&mut WingsWorkspace)) {
        self.window
            .update(&mut self.cx, |ws, _, cx| {
                change(ws);
                cx.notify();
            })
            .expect("window");
        self.draw();
    }

    fn read<R>(&self, read: impl FnOnce(&WingsWorkspace) -> R) -> R {
        self.window
            .read_with(&self.cx, |ws, _| read(ws))
            .expect("window")
    }

    fn post(&mut self, raw: &str) {
        self.window
            .update(&mut self.cx, |ws, window, cx| {
                handle_message(ws, raw, window, cx);
            })
            .expect("window");
        self.draw();
    }

    fn pane(&self) -> String {
        self.read(|ws| ws.plugin_overlay.pane_id.clone())
            .expect("a chat is on screen")
    }

    fn post_to_pane(&mut self, fields: &str) {
        let raw = format!(r#"{{"pane":"{}",{fields}}}"#, self.pane());
        self.post(&raw);
    }

    /// Arguments of every `update` call since the last look.
    fn updates(&self) -> Vec<Value> {
        self.calls("update")
            .iter()
            .map(|args| serde_json::from_str(args).expect("JSON"))
            .collect()
    }

    fn calls(&self, name: &str) -> Vec<String> {
        let prefix = format!("window.__wingsChatOverlay?.{name}(");
        let mut found = Vec::new();
        self.scripts.borrow_mut().retain(|script| {
            let args = script
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(");"));
            found.extend(args.map(str::to_owned));
            args.is_none()
        });
        found
    }

    fn scroll(&self) -> (f32, f32) {
        self.read(|ws| {
            let scroll = &ws.transcript_scroll;
            (
                f32::from(scroll.offset().y),
                f32::from(scroll.max_offset().y),
            )
        })
    }

    fn hidden(&mut self) -> String {
        let now = self.cx.update(|_, app| app.background_executor().now());
        self.read(|ws| ws.workspace.transcript.selection.debug_hidden_text(now))
            .concat()
    }

    fn wait(&mut self, ms: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(ms));
        self.draw();
    }

    fn composer_focused(&mut self) -> bool {
        self.window
            .update(&mut self.cx, |ws, window, cx| {
                ws.composer_input.focus_handle(cx).is_focused(window)
            })
            .expect("window")
    }
}

fn chat(count: usize) -> Vec<TranscriptMessage> {
    (0..count)
        .map(|i| {
            message(
                i,
                "Synthetic words that fill several lines of the thread.\n\nMore words here.",
            )
        })
        .collect()
}

#[gpui::test]
fn nothing_runs_without_a_layer(cx: &mut TestAppContext) {
    let mut rig = Rig::new(chat(4), cx);
    assert!(rig.read(|ws| ws.plugin_overlay.geometry.pane.get().is_none()));
    rig.post(r#"{"type":"demand","used":true,"activity":true}"#);
    assert!(rig.read(|ws| super::geometry(ws).is_none() && ws.plugin_overlay.pane_id.is_none()));
    assert_eq!(rig.layer.0.borrow().calls, 0);
}

#[gpui::test]
fn snapshots_describe_the_native_chat_and_go_out_only_on_change(cx: &mut TestAppContext) {
    let mut rig = Rig::attached(chat(4), cx);
    let first = rig.updates();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["panes"][0]["sessionId"], "s-1");
    // Nobody draws yet, so a busy flip is not worth a call.
    rig.edit(|ws| ws.workspace.composer.busy = true);
    assert!(rig.updates().is_empty());
    assert_eq!(rig.layer.0.borrow().visibility, OverlayVisibility::Parked);

    rig.post(r#"{"type":"demand","used":true,"activity":false}"#);
    let update = rig.updates().pop().expect("the full state");
    let pane = &update["panes"][0];
    assert_eq!(update["paused"], false);
    assert_eq!(
        (&pane["busy"], &pane["landing"]),
        (&true.into(), &false.into())
    );
    let surface = rig
        .cx
        .debug_bounds("portal-chat-stage")
        .expect("the chat stage");
    let number = |v: &Value| v.as_f64().expect("number") as f32;
    assert_eq!(number(&pane["width"]), f32::from(surface.size.width));
    assert_eq!(number(&pane["height"]), f32::from(surface.size.height));
    assert_eq!(rig.layer.0.borrow().frame, Some(surface));
    let composer = &pane["composer"];
    let (left, top, width) = (
        number(&composer["left"]),
        number(&composer["top"]),
        number(&composer["width"]),
    );
    assert!(top > 400.0 && top < number(&pane["height"]), "{composer}");
    assert!((left * 2.0 + width - number(&pane["width"])).abs() < 1.0);

    let calls = rig.layer.0.borrow().calls;
    for _ in 0..5 {
        rig.draw();
    }
    assert!(rig.updates().is_empty());
    assert_eq!(rig.layer.0.borrow().calls, calls);
}

#[gpui::test]
fn native_menus_cover_the_layer_and_other_pages_park_it(cx: &mut TestAppContext) {
    let mut rig = Rig::in_use(chat(4), cx);
    rig.post(r#"{"type":"regions","regions":[[10,10,30,30]]}"#);
    let seen = |rig: &Rig| rig.layer.0.borrow().visibility;
    let now = std::time::Instant::now();
    assert_eq!(seen(&rig), OverlayVisibility::Shown);
    assert!(rig.layer.press(20.0, 20.0, now) && !rig.layer.press(200.0, 200.0, now));
    rig.edit(|ws| ws.workspace.composer.open_menu = ComposerMenu::Model);
    assert_eq!(seen(&rig), OverlayVisibility::Covered);
    assert!(!rig.layer.press(20.0, 20.0, now));
    assert_eq!(rig.updates().pop().expect("update")["paused"], true);
    rig.edit(|ws| ws.workspace.composer.open_menu = ComposerMenu::None);
    assert_eq!(seen(&rig), OverlayVisibility::Shown);
    rig.edit(|ws| ws.shell.select_nav(NavDestination::Settings));
    assert_eq!(seen(&rig), OverlayVisibility::Parked, "another page");
    assert_eq!(
        rig.updates().pop().expect("update")["panes"],
        serde_json::json!([])
    );
    rig.edit(|ws| ws.shell.select_nav(NavDestination::Chats));
    assert_eq!(seen(&rig), OverlayVisibility::Shown);
    rig.post(r#"{"type":"unmounted"}"#);
    assert_eq!(seen(&rig), OverlayVisibility::Parked);
    assert!(rig.layer.0.borrow().regions.is_empty());
}

#[gpui::test]
fn clearance_lifts_a_pinned_thread_and_leaves_a_reader_in_place(cx: &mut TestAppContext) {
    let mut rig = Rig::in_use(chat(30), cx);
    let (offset, max) = rig.scroll();
    assert!(
        max > 100.0 && (offset + max).abs() < 1.0,
        "pinned at the end"
    );
    rig.post_to_pane(r#""type":"clearance","pixels":40"#);
    assert_eq!(rig.scroll(), (-(max + 40.0), max + 40.0));
    rig.post_to_pane(r#""type":"clearance","pixels":5000"#);
    assert_eq!(rig.scroll().1, max + 120.0);
    rig.post(r#"{"type":"clearance","pane":"another chat","pixels":8}"#);
    assert_eq!(rig.scroll().1, max + 120.0);
    rig.post_to_pane(r#""type":"clearance","pixels":0"#);
    assert_eq!(rig.scroll(), (-max, max));

    rig.edit(|ws| ws.transcript_scroll.set_offset(point(px(0.0), px(-60.0))));
    rig.draw();
    let reading = rig.scroll().0;
    rig.post_to_pane(r#""type":"clearance","pixels":40"#);
    assert_eq!(rig.scroll().0, reading, "a reader must not be moved");
}

#[gpui::test]
fn letters_fall_and_always_come_back(cx: &mut TestAppContext) {
    let mut rig = Rig::in_use(chat(6), cx);
    let spot = r#""type":"textEffect","id":1,"mode":"scatter","x":400,"y":300,"radius":300"#;
    let all = rig.read(|ws| ws.workspace.transcript.messages.clone());
    rig.post_to_pane(spot);
    rig.wait(2000);
    assert!(rig.hidden().len() > 10, "letters are in flight");
    let copied = rig.read(|ws| {
        let selection = &ws.workspace.transcript.selection;
        selection.select_all(&all);
        selection.selected_text(&all)
    });
    assert!(
        all.iter()
            .all(|m| copied.contains(m.content.lines().next().unwrap_or("")))
    );
    rig.wait(3600);
    let running = |rig: &Rig| rig.read(|ws| ws.workspace.transcript.selection.has_text_effects());
    assert!(rig.hidden().is_empty() && !running(&rig));

    // Each of these must restore the text at once.
    type Change = fn(&mut Rig);
    let changes: [(&str, Change); 6] = [
        ("cancel", |r| {
            r.post(r#"{"type":"cancelTextEffect","id":1}"#)
        }),
        ("dispose", |r| r.post(r#"{"type":"unmounted"}"#)),
        ("scroll", |r| {
            r.edit(|ws| {
                let y = ws.transcript_scroll.offset().y + px(30.0);
                ws.transcript_scroll.set_offset(point(px(0.0), y));
            });
            r.draw();
        }),
        ("new text", |r| {
            r.edit(|ws| {
                for m in &mut ws.workspace.transcript.messages {
                    m.content.insert_str(0, "New. ");
                }
            });
            r.draw();
        }),
        ("another chat", |r| {
            r.edit(|ws| ws.workspace.active_session_id = Some("s-2".into()));
        }),
        ("crash", |r| {
            r.window
                .update(&mut r.cx, |ws, _, cx| detach(ws, cx))
                .expect("window");
            r.draw();
        }),
    ];
    for (name, change) in changes {
        rig.post(r#"{"type":"mounted"}"#);
        rig.post(r#"{"type":"demand","used":true,"activity":true}"#);
        rig.edit(|ws| ws.transcript_scroll.scroll_to_bottom());
        rig.draw();
        rig.post_to_pane(spot);
        rig.wait(1500);
        assert!(!rig.hidden().is_empty(), "{name}: letters are in flight");
        change(&mut rig);
        assert!(rig.hidden().is_empty() && !running(&rig), "{name}");
    }
}

#[gpui::test]
fn effects_reach_the_landing_title(cx: &mut TestAppContext) {
    let mut rig = Rig::in_use(Vec::new(), cx);
    let update = rig.updates().pop().expect("update");
    assert_eq!(update["panes"][0]["landing"], true);
    let title = rig.cx.debug_bounds("transcript-welcome").expect("greeting");
    let pane = rig.layer.0.borrow().frame.expect("frame");
    let (x, y) = (
        f32::from(title.center().x - pane.origin.x),
        f32::from(title.center().y - pane.origin.y),
    );
    rig.post_to_pane(&format!(
        r#""type":"textEffect","id":1,"mode":"scatter","x":{x},"y":{y},"radius":480"#
    ));
    rig.wait(2000);
    assert!(
        !rig.hidden().is_empty(),
        "the title's letters are in flight"
    );
    rig.wait(4000);
    assert!(rig.hidden().is_empty());
}

#[gpui::test]
fn activity_reaches_the_page_without_typed_text(cx: &mut TestAppContext) {
    let mut rig = Rig::in_use(chat(4), cx);
    let pane = rig.layer.0.borrow().frame.expect("frame");
    let at = pane.origin + point(px(50.0), px(60.0));
    let _ = rig.calls("activity");
    rig.cx.simulate_mouse_move(at, None, Modifiers::default());
    rig.cx
        .simulate_mouse_move(at + point(px(5.0), px(0.0)), None, Modifiers::default());
    rig.draw();
    rig.window
        .update(&mut rig.cx, |ws, _, _| super::flush_pointer(ws))
        .expect("window");
    let moves = rig.calls("activity");
    assert_eq!(moves.len(), 1, "one per frame: {moves:?}");
    assert!(moves[0].contains(r#""x":55.0,"y":60.0"#), "{moves:?}");
    rig.cx
        .simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
    assert!(rig.calls("activity")[0].contains(r#"{"type":"leave"}"#));

    rig.window
        .update(&mut rig.cx, |ws, window, cx| ws.focus_composer(window, cx))
        .expect("window");
    rig.cx.simulate_input("q");
    rig.cx.run_until_parked();
    let typed = rig.calls("activity");
    assert_eq!(typed, [r#""chat:s-1",{"type":"input"}"#]);

    rig.post(r#"{"type":"demand","used":true,"activity":false}"#);
    rig.cx.simulate_mouse_move(at, None, Modifiers::default());
    rig.cx.simulate_input("r");
    assert!(rig.calls("activity").is_empty(), "nobody listens any more");
}

#[gpui::test]
fn plugins_get_the_keyboard_only_after_a_user_action(cx: &mut TestAppContext) {
    let mut rig = Rig::in_use(chat(4), cx);
    let held = |rig: &Rig| rig.layer.0.borrow().holds_keyboard;
    rig.post(r#"{"type":"wantKeyboard"}"#);
    assert!(!held(&rig), "nobody asked for it");
    rig.window
        .update(&mut rig.cx, |ws, _, cx| note_user_gesture(ws, cx))
        .expect("window");
    rig.post(r#"{"type":"wantKeyboard"}"#);
    assert!(held(&rig));
    rig.post(r#"{"type":"keyboard","held":true}"#);
    assert!(!rig.composer_focused());

    // Escape in the page gives it back to the composer.
    rig.post(r#"{"type":"releaseKeyboard"}"#);
    assert!(!held(&rig) && rig.composer_focused());

    // So does a press on the chat, which the page hears about too.
    rig.post(r#"{"type":"wantKeyboard"}"#);
    rig.post(r#"{"type":"keyboard","held":true}"#);
    assert!(held(&rig));
    let _ = rig.calls("activity");
    let pane = rig.layer.0.borrow().frame.expect("frame");
    let blank = pane.origin + point(px(4.0), px(200.0));
    rig.cx
        .simulate_mouse_down(blank, MouseButton::Left, Modifiers::default());
    rig.cx
        .simulate_mouse_up(blank, MouseButton::Left, Modifiers::default());
    rig.cx.run_until_parked();
    assert!(!held(&rig) && rig.composer_focused());
    assert!(rig.calls("activity")[0].contains(r#""type":"press""#));

    rig.cx.executor().advance_clock(Duration::from_secs(3));
    rig.post(r#"{"type":"wantKeyboard"}"#);
    assert!(!held(&rig), "the user acted too long ago");
}

#[gpui::test]
fn plugin_overlay_hides_for_browser_more_menu_and_right_panel_submenus(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, _, _| {
        assert!(!super::is_menu_open(ws));
        ws.browser_pane.extras.more_menu = Some(point(px(10.0), px(10.0)));
        assert!(super::is_menu_open(ws));
        ws.browser_pane.extras.more_menu = None;
        ws.browser_pane
            .tools
            .open_terminal_menu_for_test(point(px(20.0), px(20.0)));
        assert!(super::is_menu_open(ws));
        ws.browser_pane.tools.dismiss_menus();
        ws.shell.tab_chat.open = Some(wings_shell::model::TabSubmenu::Color);
        assert!(super::is_menu_open(ws));
        ws.shell.tab_chat.open = None;
        assert!(!super::is_menu_open(ws));
    })
    .unwrap();
}
