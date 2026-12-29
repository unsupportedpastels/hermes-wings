use gpui::{BorrowAppContext, Modifiers, MouseButton, TestAppContext, point, px};
use serde_json::{Value, json};
use wings_protocol::core::status_stack::{BackgroundProcess, BackgroundState};

use super::super::test_gateway::{Dir, Gateway, open_window};
use super::super::{Tool, open};
use super::pane::Status;
use super::*;
use crate::globals::ProtocolClientGlobal;

mod dropped;
mod workspace_keys;

type Win = gpui::WindowHandle<Ws>;
type Vcx = gpui::VisualTestContext;

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

/// Runs the app, including its timers, until `done` holds.
fn until(win: &Win, vcx: &mut Vcx, what: &str, mut done: impl FnMut(&mut Ws, &mut Cx<'_>) -> bool) {
    vcx.background_executor.allow_parking();
    for _ in 0..1_500 {
        vcx.background_executor
            .advance_clock(Duration::from_millis(10));
        vcx.run_until_parked();
        if win.update(vcx, |ws, _, cx| done(ws, cx)).expect("window") {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let shown = win.update(vcx, |ws, _, cx| shown_text(ws, cx));
    panic!("timed out waiting for {what}; the terminal shows {shown:?}");
}

/// Everything in the terminal in front, scrollback included.
fn shown_text(ws: &mut Ws, cx: &Cx<'_>) -> String {
    let Some(pane) = state(ws).terminal.front() else {
        return String::new();
    };
    let screen = &pane.read(cx).vt.screen;
    let (cols, rows) = screen.size();
    let last = screen.screen_line() + rows - 1;
    screen
        .text((screen.first_line(), 0), (last, cols))
        .trim_end()
        .to_owned()
}

fn status(ws: &mut Ws, cx: &Cx<'_>) -> Option<Status> {
    state(ws).terminal.front().map(|p| p.read(cx).status)
}

fn is_open(ws: &mut Ws, cx: &mut Cx<'_>) -> bool {
    status(ws, cx) == Some(Status::Open) && shown_text(ws, cx).contains('$')
}

fn terminal_window(cx: &mut TestAppContext, gateway: &Gateway, dir: &Dir) -> (Win, Vcx) {
    let (win, mut vcx) = open_window(cx, gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Terminal, w, cx));
    until(&win, &mut vcx, "the prompt", is_open);
    (win, vcx)
}

fn count(ws: &mut Ws) -> usize {
    state(ws).terminal.tabs.len()
}

#[gpui::test]
fn typing_reaches_a_shell_opened_in_the_chat_folder(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    vcx.simulate_input("echo héllo");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the echo", |ws, cx| {
        shown_text(ws, cx).contains("echo héllo\n$")
    });
    assert_eq!(gateway.host().typed(), "echo héllo\r".as_bytes());

    let dials = gateway.seen("/api/host-terminal");
    assert_eq!(dials.len(), 1);
    assert_eq!(dials[0].query["cwd"], dir.str());
    assert_eq!(dials[0].query["profile"], "default");
    // The grid fits the panel, and the shell was started at that size.
    let size = act(&win, &mut vcx, |ws, _, cx| {
        state(ws)
            .terminal
            .front()
            .expect("pane")
            .read(cx)
            .vt
            .screen
            .size()
    });
    assert!(size.0 > 30 && size.1 > 10, "{size:?}");
    assert_eq!(dials[0].query["cols"], size.0.to_string());
    // Neither the sign-in nor the one-use ticket is part of the address.
    let line = dials[0]
        .head
        .lines()
        .next()
        .expect("request line")
        .to_owned();
    assert!(!line.contains("ticket") && !line.contains("test-secret-token"));

    // A new width reaches the shell.
    act(&win, &mut vcx, |ws, _, cx| {
        super::super::resize(ws, Some(600.0), cx)
    });
    until(&win, &mut vcx, "the new size", |_, _| {
        gateway.host().sizes().last().is_some_and(|s| s.0 > size.0)
    });
}

#[gpui::test]
fn exiting_the_last_shell_closes_the_tool(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| run(ws, Command::New, w, cx));
    until(&win, &mut vcx, "a second shell", |ws, cx| {
        count(ws) == 2 && is_open(ws, cx)
    });
    vcx.simulate_input("exit");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "one shell left", |ws, _| count(ws) == 1);
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| state(ws).front()),
        Some(Tool::Terminal)
    );
    until(&win, &mut vcx, "the first shell", is_open);
    vcx.simulate_input("exit");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the tool to close", |ws, _| {
        state(ws).front().is_none()
    });
    assert_eq!(gateway.host().ended(), 0, "finished shells need no ending");
}

#[gpui::test]
fn closing_ends_the_shell_and_hiding_does_not(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        run(ws, Command::Toggle, w, cx);
        assert_eq!(state(ws).front(), None);
    });
    assert_eq!((gateway.host().running(), gateway.host().ended()), (1, 0));
    act(&win, &mut vcx, |ws, w, cx| run(ws, Command::Toggle, w, cx));
    assert_eq!(
        gateway.seen("/api/host-terminal").len(),
        1,
        "the same shell came back"
    );

    act(&win, &mut vcx, |ws, w, cx| run(ws, Command::New, w, cx));
    until(&win, &mut vcx, "a second shell", |ws, cx| {
        count(ws) == 2 && is_open(ws, cx)
    });
    act(&win, &mut vcx, |ws, w, cx| {
        let was = state(ws).terminal.active;
        run(ws, Command::Next, w, cx);
        assert_ne!(state(ws).terminal.active, was);
        run(ws, Command::Close, w, cx);
        assert_eq!(state(ws).terminal.active, was);
    });
    until(&win, &mut vcx, "one shell ended", |_, _| {
        gateway.host().ended() == 1
    });
    assert_eq!(gateway.host().running(), 1);

    // Closing the window ends the rest.
    let _ = win.update(&mut vcx, |_, w, _| w.remove_window());
    vcx.run_until_parked();
    session::wait_for_ended(Duration::from_secs(10));
    assert_eq!((gateway.host().running(), gateway.host().ended()), (0, 2));
}

#[gpui::test]
fn a_new_font_setting_reaches_an_open_terminal(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    let mut chosen = |setting: &str| {
        act(&win, &mut vcx, |_, _, cx| {
            cx.global_mut::<ProtocolClientGlobal>().0.terminal_font = setting.to_owned();
        });
        act(&win, &mut vcx, |ws, _, cx| {
            let pane = state(ws).terminal.front().expect("pane").read(cx);
            pane.font_setting.clone()
        })
    };
    assert_eq!(chosen("Hack Nerd Font").as_deref(), Some("Hack Nerd Font"));
    assert_eq!(chosen("").as_deref(), Some(""));
}

/// This once redrew the window forever, which a test only survives when it stops.
#[gpui::test]
fn a_font_setting_changed_behind_another_terminal_waits_until_it_is_shown(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    let first = act(&win, &mut vcx, |ws, _, _| state(ws).terminal.active);
    act(&win, &mut vcx, |ws, w, cx| assert!(create(ws, w, cx)));
    let font_of_first = |ws: &mut Ws, cx: &Cx<'_>| {
        let tabs = &state(ws).terminal.tabs;
        let tab = tabs.iter().find(|t| t.id == first).expect("tab");
        tab.pane.read(cx).font_setting.clone()
    };
    act(&win, &mut vcx, |_, _, cx| {
        cx.global_mut::<ProtocolClientGlobal>().0.terminal_font = "Menlo".into();
    });
    let hidden = act(&win, &mut vcx, |ws, _, cx| font_of_first(ws, cx));
    assert_eq!(hidden, None);
    act(&win, &mut vcx, |ws, _, cx| {
        state(ws).terminal.active = first;
        cx.notify();
    });
    let shown = act(&win, &mut vcx, |ws, _, cx| font_of_first(ws, cx));
    assert_eq!(shown.as_deref(), Some("Menlo"));
}

#[gpui::test]
fn a_shell_closed_while_it_starts_is_still_ended(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Terminal, w, cx));
    act(&win, &mut vcx, close_all);
    // Either the shell never started, or it was ended as soon as it had a name.
    until(&win, &mut vcx, "no shell left", |_, _| {
        !gateway.seen("/api/webapp/socket-ticket").is_empty() && gateway.host().running() == 0
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(gateway.host().running(), 0);
}

#[gpui::test]
fn a_dropped_connection_returns_to_the_same_shell(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    vcx.simulate_input("ask");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the answer", |_, _| {
        gateway.host().typed().ends_with(b"R")
    });
    let answered = gateway.host().typed().len();
    vcx.simulate_input("drop");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the second connection", |ws, cx| {
        gateway.seen("/api/host-terminal").len() == 2 && is_open(ws, cx)
    });
    let text = act(&win, &mut vcx, |ws, _, cx| shown_text(ws, cx));
    assert_eq!(
        text.matches("ask").count(),
        1,
        "history is shown once: {text}"
    );
    // The question in the history was already answered and is not answered again.
    let typed = gateway.host().typed();
    assert_eq!(typed.len(), answered + b"drop\r".len());
    assert_eq!(gateway.host().running(), 1);
}

#[gpui::test]
fn terminals_stay_on_the_machine_they_were_opened_on(cx: &mut TestAppContext) {
    let (first, second) = (Gateway::start(), Gateway::start());
    let dir = Dir::new();
    let (win, mut vcx) = terminal_window(cx, &first, &dir);
    act(&win, &mut vcx, |ws, _, cx| {
        ws.secondary
            .upstream()
            .set_connection(Some(second.connection()));
        ws.workspace.connection_id = "other".into();
        ws.live.connection_generation += 1;
        cx.notify();
    });
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Terminal, w, cx));
    vcx.simulate_input("here");
    until(&win, &mut vcx, "input on the first machine", |_, _| {
        first.host().typed() == b"here"
    });
    act(&win, &mut vcx, |ws, w, cx| run(ws, Command::New, w, cx));
    until(&win, &mut vcx, "a shell on the second", |ws, cx| {
        second.host().running() == 1 && is_open(ws, cx)
    });
    vcx.simulate_input("there");
    until(&win, &mut vcx, "input on the second", |_, _| {
        second.host().typed() == b"there"
    });
    act(&win, &mut vcx, close_all);
    until(&win, &mut vcx, "both ended", |_, _| {
        first.host().ended() == 1 && second.host().ended() == 1
    });
}

#[gpui::test]
fn copy_paste_and_interrupt(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    let mac = cfg!(target_os = "macos");
    let (copy, paste) = if mac {
        ("cmd-c", "cmd-v")
    } else {
        ("ctrl-c", "ctrl-shift-v")
    };
    vcx.simulate_input("alpha beta");
    until(&win, &mut vcx, "the text", |ws, cx| {
        shown_text(ws, cx).contains("alpha beta")
    });
    // Double-click selects a word.
    let screen = vcx.debug_bounds("terminal-screen").expect("screen");
    let cell = act(&win, &mut vcx, |ws, _, cx| {
        state(ws).terminal.front().expect("pane").read(cx).cell
    });
    let word = point(
        screen.left() + px(8.0) + cell.width * 4.5,
        screen.top() + cell.height * 0.5,
    );
    for clicks in 1..=2 {
        vcx.simulate_event(gpui::MouseDownEvent {
            position: word,
            button: gpui::MouseButton::Left,
            click_count: clicks,
            ..Default::default()
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: word,
            button: gpui::MouseButton::Left,
            click_count: clicks,
            ..Default::default()
        });
    }
    assert!(vcx.debug_bounds("terminal-add-to-chat").is_some());
    let typed = gateway.host().typed();
    vcx.simulate_keystrokes(copy);
    let copied = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("alpha"));
    assert_eq!(gateway.host().typed(), typed, "copying sends nothing");

    vcx.write_to_clipboard(gpui::ClipboardItem::new_string("one\ntwo".into()));
    vcx.simulate_keystrokes(paste);
    until(&win, &mut vcx, "the paste", |_, _| {
        gateway.host().typed().ends_with(b"one\rtwo")
    });
    // With nothing selected the same key interrupts the program.
    vcx.simulate_keystrokes("ctrl-c");
    until(&win, &mut vcx, "the interrupt", |_, _| {
        gateway.host().typed().ends_with(b"\x03")
    });

    // A selection sent to the chat lands in the message, unsent.
    act(&win, &mut vcx, |ws, _, cx| {
        let pane = state(ws).terminal.front().cloned().expect("pane");
        pane.update(cx, |pane, cx| pane.select_all(cx));
    });
    let add = vcx.debug_bounds("terminal-add-to-chat").expect("button");
    vcx.simulate_mouse_down(add.center(), gpui::MouseButton::Left, Modifiers::default());
    act(&win, &mut vcx, |ws, _, cx| {
        let draft = ws.composer_input.read(cx).text().to_owned();
        assert!(
            draft.contains("alpha beta") && draft.trim().starts_with("```"),
            "{draft}"
        );
    });
}

#[gpui::test]
fn a_gateway_without_terminals_says_so(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    gateway.answer(|r| {
        (r.path == "/api/webapp/socket-ticket")
            .then(|| (404, serde_json::json!({ "detail": "unavailable" })))
    });
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Terminal, w, cx));
    until(&win, &mut vcx, "the message", |ws, cx| {
        status(ws, cx) == Some(Status::Closed { retry: false })
    });
    vcx.simulate_keystrokes("enter");
    assert_eq!(gateway.seen("/api/webapp/socket-ticket").len(), 1);
    // A refused sign-in can be tried again with Enter.
    gateway.answer(|r| {
        (r.path == "/api/webapp/socket-ticket")
            .then(|| (403, serde_json::json!({ "detail": "no" })))
    });
    act(&win, &mut vcx, |ws, w, cx| run(ws, Command::New, w, cx));
    until(&win, &mut vcx, "the refusal", |ws, cx| {
        status(ws, cx) == Some(Status::Closed { retry: true })
    });
    gateway.answer(|_| None);
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the shell", is_open);
}

#[gpui::test]
fn menus_scrolling_and_links(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    vcx.simulate_input("print:see https://example.com/a?b=1.");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the link", |ws, cx| {
        shown_text(ws, cx).contains("\nsee https")
    });
    let screen = vcx.debug_bounds("terminal-screen").expect("screen");
    act(&win, &mut vcx, |ws, _, cx| {
        let pane = state(ws).terminal.front().expect("pane").read(cx);
        let screen = &pane.vt.screen;
        let rows = 0..screen.size().1;
        let at = |y: &usize| screen.text((*y, 0), (*y, 40)).starts_with("see https");
        let y = rows.clone().find(at).expect("row");
        let (_, _, url) = pane.link_under((9, y)).expect("link");
        assert_eq!(url, "https://example.com/a?b=1");
        assert!(pane.link_under((1, y)).is_none());
    });
    vcx.simulate_mouse_down(
        screen.center(),
        gpui::MouseButton::Right,
        Modifiers::default(),
    );
    assert!(vcx.debug_bounds("terminal-paste").is_some());
    assert!(
        vcx.debug_bounds("terminal-copy").is_none(),
        "nothing is selected"
    );
    let all = vcx.debug_bounds("terminal-select-all").expect("row");
    vcx.simulate_click(all.center(), Modifiers::default());
    act(&win, &mut vcx, |ws, _, cx| {
        let pane = state(ws).terminal.front().expect("pane").read(cx);
        assert!(pane.selected_text().contains("see https"));
    });
    let tab = vcx.debug_bounds("terminal-tab-0").expect("tab");
    vcx.simulate_mouse_down(tab.center(), gpui::MouseButton::Right, Modifiers::default());
    assert!(
        vcx.debug_bounds("terminal-close-others").is_none(),
        "there is only one"
    );
    let hide = vcx.debug_bounds("terminal-hide").expect("row");
    vcx.simulate_click(hide.center(), Modifiers::default());
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| (state(ws).front(), count(ws))),
        (None, 1)
    );
}

#[test]
fn text_for_the_chat_is_fenced() {
    assert_eq!(fenced("a\nb\n"), "```\na\nb\n```");
    assert!(fenced("x ```` y").starts_with("`````\n"));
}

#[gpui::test]
fn quitting_waits_for_shells_to_end(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (_win, vcx) = terminal_window(cx, &gateway, &dir);
    assert_eq!(gateway.host().running(), 1);
    drop(vcx);
    cx.update(|cx| cx.shutdown());
    assert_eq!((gateway.host().running(), gateway.host().ended()), (0, 1));
}

/// Quits the way the app does, with the window still open.
fn quit(vcx: Vcx, cx: &mut TestAppContext) {
    drop(vcx);
    cx.update(|cx| cx.shutdown());
}

#[gpui::test]
fn quitting_ends_a_shell_that_is_still_starting(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    gateway.host().start_slowly(Duration::from_millis(400));
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Terminal, w, cx));
    until(&win, &mut vcx, "the gateway's shell", |_, _| {
        gateway.host().running() == 1
    });
    assert_eq!(
        act(&win, &mut vcx, |ws, _, cx| status(ws, cx)),
        Some(Status::Starting)
    );
    quit(vcx, cx);
    assert_eq!((gateway.host().running(), gateway.host().ended()), (0, 1));
}

/// One window's whole life with `path` as the remembered terminals.
fn run_app(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    dir: &Dir,
    path: &std::path::Path,
) -> (Win, Vcx) {
    let store = store::Store::at(Some(path.to_owned()));
    cx.update(|cx| cx.set_global(store));
    terminal_window(cx, gateway, dir)
}

/// Ends one run, so that the next one finds only what was saved.
fn close_window(win: &Win, mut vcx: Vcx) {
    let closed = win.update(&mut vcx, |_, w, _| w.remove_window());
    closed.expect("window");
    vcx.run_until_parked();
}

fn enter(win: &Win, vcx: &mut Vcx, line: &str) {
    vcx.simulate_input(line);
    vcx.simulate_keystrokes("enter");
    let done = format!("{line}\n$");
    until(win, vcx, line, |ws, cx| shown_text(ws, cx).contains(&done));
}

#[gpui::test]
fn terminals_are_remembered_with_names_and_text(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let path = dir.0.join("state/terminals.json");
    std::fs::create_dir_all(dir.0.join("state")).expect("folder");
    let (win, mut vcx) = run_app(cx, &gateway, &dir, &path);
    enter(&win, &mut vcx, "echo first");
    act(&win, &mut vcx, |ws, w, cx| assert!(create(ws, w, cx)));
    until(&win, &mut vcx, "the second prompt", is_open);
    let id = act(&win, &mut vcx, |ws, _, _| state(ws).terminal.active);
    act(&win, &mut vcx, |ws, w, cx| {
        begin_rename(ws, id, w, cx);
        finish_rename(ws, Some("  dev \n server ".into()), w, cx);
    });
    until(&win, &mut vcx, "the saved file", |_, _| {
        std::fs::read_to_string(&path).is_ok_and(|t| t.contains("dev server"))
    });
    let raw = std::fs::read_to_string(&path).expect("file");
    assert!(
        !raw.contains("shell0") && !raw.contains("test-secret-token"),
        "{raw}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // The next run, on the same gateway.
    close_window(&win, vcx);
    let (win, mut vcx) = run_app(cx, &gateway, &dir, &path);
    act(&win, &mut vcx, |ws, w, cx| {
        let tabs = &state(ws).terminal.tabs;
        let names: Vec<String> = tabs.iter().map(|t| t.title(cx)).collect();
        assert_eq!(names, ["zsh", "dev server"]);
        assert_eq!(state(ws).terminal.index(), Some(1));
        let first = state(ws).terminal.tabs[0].id;
        select(ws, first, w, cx);
    });
    until(&win, &mut vcx, "the restored text", is_open);
    act(&win, &mut vcx, |ws, _, cx| {
        let text = shown_text(ws, cx);
        assert_eq!(text.matches("echo first").count(), 1, "{text:?}");
    });
    // Opened again without being used, it keeps its text and gains no prompts.
    let kept = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
        let pane = state(ws).terminal.front().cloned().expect("terminal");
        pane.update(cx, |pane, _| pane.history().to_owned())
    };
    let before = act(&win, &mut vcx, kept);
    assert_eq!(before, "$ echo first");
    enter(&win, &mut vcx, "echo more");
    assert!(act(&win, &mut vcx, kept).ends_with("echo more"));
}

#[gpui::test]
fn remembered_terminals_wait_for_their_own_gateway(cx: &mut TestAppContext) {
    let (gateway, other, dir) = (Gateway::start(), Gateway::start(), Dir::new());
    let path = dir.0.join("terminals.json");
    let (win, mut vcx) = run_app(cx, &gateway, &dir, &path);
    enter(&win, &mut vcx, "echo private");
    until(&win, &mut vcx, "the saved file", |_, _| {
        std::fs::read_to_string(&path).is_ok_and(|t| t.contains("private"))
    });
    close_window(&win, vcx);
    // Another machine under the same saved name gets a plain new terminal.
    let (win, mut vcx) = run_app(cx, &other, &dir, &path);
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(count(ws), 1);
        assert!(!shown_text(ws, cx).contains("private"));
    });
    assert_eq!(other.host().running(), 1);
    act(&win, &mut vcx, close_all);
    until(&win, &mut vcx, "a save", |_, _| {
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        !raw.contains(&other.url)
    });
    let raw = std::fs::read_to_string(&path).expect("file");
    assert!(raw.contains("private"), "it still waits for its gateway");
}

#[gpui::test]
fn quitting_saves_what_was_just_printed(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let path = dir.0.join("terminals.json");
    let (win, mut vcx) = run_app(cx, &gateway, &dir, &path);
    vcx.simulate_input("echo last words");
    vcx.simulate_keystrokes("enter");
    // The clock stands still, so no periodic save can have run.
    for _ in 0..6_000 {
        vcx.run_until_parked();
        if act(&win, &mut vcx, |ws, _, cx| {
            shown_text(ws, cx).contains("last words\n$")
        }) {
            break;
        }
        vcx.background_executor
            .advance_clock(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(5));
    }
    quit(vcx, cx);
    let raw = std::fs::read_to_string(&path).expect("file");
    assert!(raw.contains("last words"), "{raw}");
}

fn event(win: &Win, vcx: &mut Vcx, kind: &str, payload: Value) {
    act(win, vcx, |_, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let event = json!({ "type": kind, "payload": payload });
            g.0.tabs[0].chat.receive(&event);
        });
        cx.notify();
    });
}

/// Lists a background process of the chat, as the gateway's process list does.
fn list_process(win: &Win, vcx: &mut Vcx, id: &str, output: &str) {
    act(win, vcx, |_, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            (chat.id, chat.stored) = ("rt1".into(), "s1".into());
            chat.status_stack.background = vec![BackgroundProcess {
                id: id.into(),
                title: "make watch".into(),
                state: BackgroundState::Running,
                exit_code: None,
                output: Some(output.into()),
            }];
        });
        cx.notify();
    });
}

#[gpui::test]
fn the_agents_processes_show_as_read_only_tabs(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    let out = |chunk: &str| json!({ "process_id": "p1", "chunk": chunk });
    event(&win, &mut vcx, "agent.terminal.output", out("one\n"));
    list_process(&win, &mut vcx, "p1", "one\n");
    let shell = act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(count(ws), 2);
        assert_eq!(state(ws).terminal.tabs[1].title(cx), "make watch");
        // It appears without taking the user's place.
        assert_eq!(state(ws).terminal.index(), Some(0));
        state(ws).terminal.active
    });
    assert!(vcx.debug_bounds("terminal-read-only").is_none());
    let typed = gateway.host().typed();
    act(&win, &mut vcx, |ws, w, cx| {
        agent::open_process(ws, "p1", w, cx)
    });
    event(&win, &mut vcx, "agent.terminal.output", out("two\x1b[6n\n"));
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(shown_text(ws, cx), "$ make watch\none\ntwo");
    });
    assert!(vcx.debug_bounds("terminal-read-only").is_some());
    vcx.simulate_input("rm -rf");
    vcx.simulate_keystrokes("enter");
    act(&win, &mut vcx, |ws, _, cx| {
        let pane = state(ws).terminal.front().cloned().expect("tab");
        pane.update(cx, |pane, cx| pane.paste_text("pasted", cx));
        assert_eq!(shown_text(ws, cx), "$ make watch\none\ntwo");
    });
    assert_eq!(gateway.host().typed(), typed, "nothing reaches a shell");
    assert_eq!(gateway.host().running(), 1);

    // The agent closes the tab while the user is in the shell: nothing moves.
    act(&win, &mut vcx, |ws, w, cx| select(ws, shell, w, cx));
    event(
        &win,
        &mut vcx,
        "terminal.close",
        json!({ "process_id": "p1" }),
    );
    act(&win, &mut vcx, |ws, w, cx| {
        assert_eq!((count(ws), state(ws).terminal.active), (1, shell));
        let pane = state(ws).terminal.front().expect("shell").read(cx);
        assert!(pane.focus.is_focused(w));
    });
    // It stays closed while the process keeps printing, until the user opens it.
    event(&win, &mut vcx, "agent.terminal.output", out("three\n"));
    assert_eq!(act(&win, &mut vcx, |ws, _, _| count(ws)), 1);
    act(&win, &mut vcx, |ws, w, cx| {
        agent::open_process(ws, "p1", w, cx)
    });
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(count(ws), 2);
        assert!(shown_text(ws, cx).ends_with("three"));
    });
}

#[gpui::test]
fn opening_a_process_starts_no_shell(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    list_process(&win, &mut vcx, "p1", "ready\n");
    act(&win, &mut vcx, |ws, w, cx| {
        agent::open_process(ws, "p1", w, cx)
    });
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!((count(ws), state(ws).front()), (1, Some(Tool::Terminal)));
        assert!(shown_text(ws, cx).ends_with("ready"));
    });
    assert_eq!(gateway.host().running(), 0);
    let button = vcx
        .debug_bounds("terminal-open-interactive")
        .expect("button");
    vcx.simulate_click(button.center(), Modifiers::default());
    until(&win, &mut vcx, "a shell", |ws, cx| {
        count(ws) == 2 && is_open(ws, cx)
    });
}

#[gpui::test]
fn a_tab_is_renamed_from_its_menu(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    let rename = |vcx: &mut Vcx, keys: &str| {
        let tab = vcx.debug_bounds("terminal-tab-0").expect("tab");
        vcx.simulate_mouse_down(tab.center(), MouseButton::Right, Modifiers::default());
        vcx.run_until_parked();
        let row = vcx.debug_bounds("terminal-rename-tab").expect("menu row");
        vcx.simulate_click(row.center(), Modifiers::default());
        assert!(vcx.debug_bounds("terminal-rename").is_some());
        vcx.simulate_input("build");
        vcx.simulate_keystrokes(keys);
        act(&win, vcx, |ws, _, cx| state(ws).terminal.tabs[0].title(cx))
    };
    assert_eq!(rename(&mut vcx, "escape"), "zsh");
    assert_eq!(rename(&mut vcx, "enter"), "build");
    assert!(
        gateway.host().typed().is_empty(),
        "the name is not typed into the shell"
    );
    // The keyboard is back in the terminal.
    enter(&win, &mut vcx, "echo x");
}

#[path = "read_tests.rs"]
mod read_tests;

#[gpui::test]
fn panel_last_window_quit_forgets_closed_shell(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let path = dir.0.join("terminals.json");
    let (win, mut vcx) = run_app(cx, &gateway, &dir, &path);
    enter(&win, &mut vcx, "echo forgotten");
    until(&win, &mut vcx, "the saved history", |_, _| {
        std::fs::read_to_string(&path).is_ok_and(|t| t.contains("forgotten"))
    });
    act(&win, &mut vcx, close_active);
    close_window(&win, vcx);
    cx.update(|cx| cx.shutdown());
    let saved = std::fs::read_to_string(&path).expect("saved");
    assert!(!saved.contains("forgotten"), "{saved}");
    assert_eq!(gateway.host().running(), 0);
}

#[gpui::test]
fn panel_exit_leaves_typing_in_chat(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| assert!(create(ws, w, cx)));
    until(&win, &mut vcx, "a second shell", is_open);
    for remaining in [1, 0] {
        let closed = act(&win, &mut vcx, |ws, w, cx| {
            let pane = state(ws).terminal.front().unwrap();
            pane.update(cx, |p, cx| p.input(b"exit\r".to_vec(), cx));
            let weak = pane.downgrade();
            ws.focus_composer(w, cx);
            weak
        });
        until(&win, &mut vcx, "the exit", |ws, _| count(ws) == remaining);
        vcx.simulate_input("x");
        act(&win, &mut vcx, |ws, w, cx| {
            assert!(closed.upgrade().is_none());
            assert!(ws.composer_input.focus_handle(cx).is_focused(w));
            assert_eq!(
                ws.composer_input.read(cx).text(),
                if remaining == 1 { "x" } else { "xx" }
            );
            focus_front(ws, w, cx);
        });
    }
    assert_eq!(gateway.host().typed(), b"exit\rexit\r");
}
