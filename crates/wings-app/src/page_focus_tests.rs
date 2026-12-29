//! A page that covers the chat: who has the keyboard, and where its Escape goes. Linux has no
//! native view, so a focus handle on the page's slot stands for it, and [`Rig::escape`] does what
//! the platform does: the page sees a press first, through the script it really runs.
use super::*;
use crate::workspace_actions::browser_pane;
use gpui::{FocusHandle, KeyDownEvent, KeyUpEvent, PlatformInput};
use std::path::PathBuf;
use wings_shell::model::{NavDestination as Nav, ShellAction};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;

const LEAVE: &str = r#"{"v":1,"kind":"evt","type":"guest.escapeUnhandled","payload":{}}"#;
const READY: &str =
    r##"{"v":1,"kind":"evt","type":"guest.ready","payload":{"bootMs":9,"route":"/settings"}}"##;

struct Rig {
    fr: FrRig,
    mac: bool,
    page: FocusHandle,
    dir: PathBuf,
}

impl Rig {
    /// A running reply, "abcd" in the message box with "bc" selected, and web pages to open.
    fn open(cx: &mut TestAppContext) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-pagefocus-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><title>p</title>").unwrap();
        let mut fr = FrRig::open(cx, false);
        fr.set_origin(Origin::Composer);
        let web = dir.clone();
        let page = fr.with(|ws, _, cx| {
            ws.options.webapp_dir = Some(web);
            let page = cx.focus_handle();
            ws.secondary.page_focus.stand_in = Some(page.clone());
            cx.global_mut::<Pcg>().0.tabs[0].chat.busy = true;
            ws.workspace.composer.busy = true;
            ws.workspace.transcript.busy = true;
            page
        });
        let mut rig = Self {
            fr,
            mac: true,
            page,
            dir,
        };
        rig.restore_draft();
        rig.fr.drain();
        rig
    }
    fn nav(&mut self) -> Nav {
        self.fr.with(|ws, _, _| ws.shell.active_nav)
    }
    fn page_has_keyboard(&mut self) -> bool {
        let page = self.page.clone();
        self.fr
            .with(move |_, w, _| page.is_focused(w) && page.is_rendered(w))
    }
    fn message(&mut self, payload: &str) {
        self.fr.with(|ws, w, cx| {
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, payload, w, cx);
        });
    }
    /// The page has loaded.
    fn ready(&mut self) {
        self.message(READY);
        assert!(self.page_has_keyboard(), "{}", self.fr.focus_name());
    }
    /// Opens Settings and waits for the page.
    fn settings(&mut self) {
        self.fr.key("secondary-,");
        self.ready();
    }
    /// A repeat comes as macOS sends it: GPUI calls it a new press, only the system knows better.
    fn key_event(&mut self, key: &str, held: bool) {
        let mac = held && self.mac;
        self.fr
            .with(|ws, _, _| ws.live.menu_focus.return_stack.system_repeat = mac);
        self.send_key(key, held && !mac);
        self.fr
            .with(|ws, _, _| ws.live.menu_focus.return_stack.system_repeat = false);
    }
    fn send_key(&mut self, key: &str, held: bool) {
        let os = self.fr.vcx.update(|_, cx| cx.platform_info().os);
        let keystroke = Keystroke::parse_with_os(key, os).unwrap();
        let event = KeyDownEvent {
            keystroke,
            is_held: held,
            prefer_character_input: false,
        };
        self.fr
            .vcx
            .update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(event), cx));
        self.fr.vcx.run_until_parked();
    }
    /// One press, repeated `repeats` times while it is held.
    fn escape(&mut self, repeats: usize) {
        for i in 0..=repeats {
            if !self.page_has_keyboard() {
                self.key_event("escape", i > 0);
            } else if i == 0 {
                self.message(LEAVE);
            }
        }
        if !self.page_has_keyboard() {
            self.key_up("escape");
        }
    }
    fn key_up(&mut self, key: &str) {
        let os = self.fr.vcx.update(|_, cx| cx.platform_info().os);
        let keystroke = Keystroke::parse_with_os(key, os).unwrap();
        self.fr
            .vcx
            .update(|w, cx| w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx));
        self.fr.vcx.run_until_parked();
    }
    fn stops(&mut self) -> usize {
        std::iter::from_fn(|| self.fr.rx.try_recv().ok())
            .filter(|c| matches!(c, Command::Rpc { method, .. } if method.contains("interrupt") || method.contains("cancel")))
            .count()
    }
    /// The chat is as it was left, and typing replaces what was selected.
    fn assert_back(&mut self, what: &str) {
        assert_eq!(self.nav(), Nav::Chats, "{what}");
        assert_eq!(self.fr.focus_name(), "composer", "{what}");
        assert_eq!(self.stops(), 0, "{what}: the reply was stopped");
        let busy = self
            .fr
            .with(|_, _, cx| cx.global::<Pcg>().0.tabs[0].chat.busy);
        assert!(busy, "{what}");
        self.fr.key("X");
        let text = self
            .fr
            .with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned());
        assert_eq!(text, "aXd", "{what}");
    }
    fn restore_draft(&mut self) {
        self.fr.with(|ws, _, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.set_text("abcd", cx);
                input.set_cursor_offset(1, cx);
            });
            cx.notify();
        });
        self.fr.key("shift-right");
        self.fr.key("shift-right");
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn click(rig: &mut Rig, selector: &'static str) {
    rig.fr.with(|_, _, cx| cx.notify());
    let at = rig.fr.vcx.debug_bounds(selector).expect(selector).center();
    rig.fr.click_at(at);
}

type Way = (&'static str, Nav, fn(&mut Rig));
const WAYS: &[Way] = &[
    ("shortcut", Nav::Settings, |r| r.fr.key("secondary-,")),
    ("rail settings", Nav::Settings, |r| {
        click(r, "portal-nav-item-settings")
    }),
    ("rail inbox", Nav::Inbox, |r| {
        r.fr.with(|ws, _, _| ws.shell.show_inbox = true);
        click(r, "portal-nav-item-inbox");
    }),
    ("agents shortcut", Nav::Agents, |r| {
        r.fr.with(|ws, w, cx| {
            ws.navigate_to(Nav::Agents, std::time::Instant::now(), w, cx);
        });
    }),
    ("rail library", Nav::Library, |r| {
        click(r, "portal-nav-item-library")
    }),
    ("rail market", Nav::Market, |r| {
        click(r, "portal-nav-item-market")
    }),
    ("rail routines", Nav::Routines, |r| {
        click(r, "portal-nav-item-routines")
    }),
    ("palette", Nav::Settings, |r| {
        r.fr.key("secondary-k");
        r.fr.with(|ws, w, cx| {
            assert!(ws.shell.command_palette_open);
            ws.handle_shell_action(ShellAction::RunCommand("open-settings".into()), w, cx);
        });
    }),
    ("menu", Nav::Settings, |r| {
        r.fr.vcx.dispatch_action(crate::menu_bar::CheckForUpdates);
        r.fr.vcx.run_until_parked();
    }),
    ("deep link", Nav::Settings, |r| {
        r.fr.with(|ws, w, cx| ws.open_settings_route("/settings?tab=gateway", w, cx));
    }),
    ("machines", Nav::Settings, |r| {
        r.fr.with(|ws, w, cx| {
            crate::live_project::live_project_glue::open_gateway_settings_connect(ws, w, cx);
        });
    }),
];

#[gpui::test]
fn every_way_to_open_a_page_gives_it_the_keyboard_and_escape_returns(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    for (what, nav, open) in WAYS {
        // Cold the first time, then the page that is still there.
        open(&mut rig);
        assert_eq!(rig.nav(), *nav, "{what}");
        rig.ready();
        // Held: it leaves once and does nothing in the chat.
        rig.escape(5);
        rig.assert_back(what);
        rig.restore_draft();
    }
    // The shortcut and the Chats button still lead back.
    rig.settings();
    rig.fr.key("secondary-,");
    rig.assert_back("shortcut again");
    rig.restore_draft();
    rig.settings();
    click(&mut rig, "portal-nav-item-chats");
    rig.assert_back("chats button");
}

#[gpui::test]
fn going_from_page_to_page_keeps_the_keyboard_in_the_page(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.settings();
    for (selector, nav) in [
        ("portal-nav-item-library", Nav::Library),
        ("portal-nav-item-market", Nav::Market),
        ("portal-nav-item-settings", Nav::Settings),
    ] {
        click(&mut rig, selector);
        assert_eq!(rig.nav(), nav);
        assert!(
            rig.page_has_keyboard(),
            "{selector}: {}",
            rig.fr.focus_name()
        );
    }
    rig.escape(4);
    rig.assert_back("after three pages");
}

#[gpui::test]
fn clicking_the_empty_rail_leaves_escape_working(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.settings();
    let rail = rig.fr.vcx.debug_bounds("portal-nav-rail").unwrap();
    rig.fr
        .click_at(gpui::point(rail.center().x, rail.bottom() - px(90.0)));
    assert_eq!(rig.nav(), Nav::Settings);
    rig.escape(3);
    rig.assert_back("rail");
}

#[gpui::test]
fn a_press_the_page_hands_back_leaves_once(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.settings();
    // An empty page, before its script runs, uses no key: the platform gives it to the window.
    for i in 0..5 {
        rig.key_event("escape", i > 0);
        assert_eq!(rig.nav(), Nav::Chats);
    }
    rig.assert_back("handed back");
}

#[gpui::test]
fn a_page_that_cannot_be_shown_leaves_the_keyboard_with_the_window(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    // Nothing to load.
    let dir = rig
        .fr
        .with(|ws, _, _| ws.options.webapp_dir.replace("/nonexistent".into()));
    rig.fr.key("secondary-,");
    assert_eq!(
        (rig.nav(), rig.fr.focus_name()),
        (Nav::Settings, "root".into())
    );
    rig.escape(4);
    rig.assert_back("no web files");
    rig.restore_draft();
    rig.fr.with(|ws, _, _| ws.options.webapp_dir = dir);
    // It fails after it was opened, and after the page had the keyboard.
    rig.settings();
    rig.fr.with(|ws, _, cx| {
        crate::secondary_fallback::record_init_failure(
            &ws.secondary.async_init_error,
            "gone",
            false,
        );
        cx.notify();
    });
    assert_eq!(
        (rig.nav(), rig.fr.focus_name()),
        (Nav::Settings, "root".into())
    );
    rig.escape(4);
    rig.assert_back("failed later");
    rig.restore_draft();
    // Opened again, it works again.
    rig.settings();
}

#[gpui::test]
fn a_page_that_loads_late_takes_the_keyboard_from_nobody(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.fr.key("secondary-,");
    rig.fr.key("secondary-k");
    rig.fr.key("m");
    rig.message(READY);
    rig.fr.vcx.executor().advance_clock(Duration::from_secs(3));
    rig.fr.key("o");
    let (open, query) = rig.fr.with(|ws, _, _| {
        (
            ws.shell.command_palette_open,
            ws.shell.command_query.clone(),
        )
    });
    assert_eq!((open, query.as_str()), (true, "mo"));
    // Escape closes the palette, and the page has the keyboard again.
    rig.escape(3);
    assert_eq!(rig.nav(), Nav::Settings);
    assert!(!rig.fr.with(|ws, _, _| ws.shell.command_palette_open));
    rig.escape(3);
    rig.assert_back("after the palette");
    rig.restore_draft();

    // Back in the chat before it has loaded.
    rig.fr.key("secondary-,");
    rig.escape(0);
    rig.message(READY);
    rig.fr.vcx.executor().advance_clock(Duration::from_secs(3));
    // A second press in the page arrives when the chat is already there.
    rig.message(LEAVE);
    rig.assert_back("left while loading");
}

#[gpui::test]
fn a_page_takes_nothing_from_another_window(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.fr.key("secondary-,");
    let other = cx.open_window(size(px(900.0), px(700.0)), |_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        Ws::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut second = VisualTestContext::from_window(other.into(), cx);
    other
        .update(&mut second, |ws, w, cx| {
            w.activate_window();
            ws.focus_composer(w, cx);
        })
        .unwrap();
    second.run_until_parked();
    rig.message(READY);
    rig.message(LEAVE);
    let there = other
        .update(&mut second, |ws, w, cx| {
            (
                w.is_window_active(),
                ws.composer_input.focus_handle(cx).is_focused(w),
                ws.shell.active_nav,
            )
        })
        .unwrap();
    assert_eq!(there, (true, true, Nav::Chats));
    assert_eq!(rig.nav(), Nav::Chats);
}

#[gpui::test]
fn escape_in_the_page_closes_what_lies_over_it_first(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.settings();
    for what in ["notifications", "status menu"] {
        rig.fr.with(|ws, _, cx| {
            match what {
                "notifications" => ws.shell.notifications_open = true,
                _ => ws.shell.status_bar_menu = Some((400.0, 860.0)),
            }
            cx.notify();
        });
        rig.message(LEAVE);
        let open = rig
            .fr
            .with(|ws, _, _| ws.shell.notifications_open || ws.shell.status_bar_menu.is_some());
        assert_eq!((open, rig.nav()), (false, Nav::Settings), "{what}");
        assert!(rig.page_has_keyboard(), "{what}: {}", rig.fr.focus_name());
    }
    rig.message(LEAVE);
    rig.assert_back("after the menus");
}

#[gpui::test]
fn what_the_chat_holds_behind_the_page_costs_no_press(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.fr.key("secondary-,");
    rig.fr.with(|ws, w, cx| {
        let t = &mut ws.workspace.transcript;
        t.messages = vec![TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            content: "An answer.".into(),
            ..Default::default()
        }]
        .into();
        assert!(t.selection.select_all(&t.messages));
        // The window has the keyboard, as when the page's process is gone.
        ws.restore_root_focus(Some(w), cx);
    });
    rig.escape(2);
    rig.assert_back("selected transcript");
}

#[gpui::test]
fn a_way_back_that_forgets_the_keyboard_still_reaches_the_message_box(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.fr.key("secondary-,");
    rig.fr.with(|ws, _, cx| {
        ws.shell.select_nav(Nav::Chats);
        ws.shell.show_tab_bar = true;
        browser_pane::on_nav_change(ws, true, cx);
        cx.notify();
    });
    rig.assert_back("select_nav");
}

#[path = "page_focus_inbox_tests.rs"]
mod inbox;
#[path = "page_focus_keys_tests.rs"]
mod keys;
