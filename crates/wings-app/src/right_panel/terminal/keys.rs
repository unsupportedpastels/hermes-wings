//! Turns key presses and mouse events into the bytes terminal programs expect.

use gpui::{Keystroke, Modifiers};

use super::screen::{Modes, MouseMode};

impl crate::right_panel::RightPanelState {
    /// Marked text belongs to the focused pane, never to another window or input.
    pub(crate) fn terminal_composing(&self, window: &gpui::Window, cx: &gpui::App) -> bool {
        self.terminal.front().is_some_and(|pane| {
            let pane = pane.read(cx);
            !pane.composing.is_empty() && pane.focus.is_focused(window)
        })
    }
}

/// Whether the modifiers mean copy or paste: `Some(true)` for both, `Some(false)` for a plain
/// Ctrl that copies only when something is selected and otherwise interrupts the program.
pub(super) fn has_copy_modifiers(m: Modifiers, is_macos: bool) -> Option<bool> {
    if m.alt {
        None
    } else if is_macos {
        (m.platform && !m.control && !m.shift).then_some(true)
    } else {
        (m.control && !m.platform).then_some(m.shift)
    }
}

fn modifier_code(m: Modifiers) -> u8 {
    1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control)
}

/// Dispatches a `KeyDownEvent` for `pane` using `is_macos` modifier rules.
pub(super) fn handle_pane_key(
    pane: &mut super::pane::Pane,
    e: &gpui::KeyDownEvent,
    is_macos: bool,
    cx: &mut gpui::Context<super::pane::Pane>,
) {
    if !pane.composing.is_empty() {
        return;
    }
    let (key, m) = (&e.keystroke, e.keystroke.modifiers);
    let name = key.key.as_str();
    let copies = has_copy_modifiers(m, is_macos);
    if name.eq_ignore_ascii_case("c") && copies.is_some() && pane.has_selection() {
        cx.stop_propagation();
        return pane.copy_selection(cx);
    }
    if name.eq_ignore_ascii_case("v") && copies == Some(true) {
        cx.stop_propagation();
        return pane.paste_clipboard(cx);
    }
    let primary = crate::workspace_keys::primary_cmd_mod(m, is_macos) && !m.shift && !m.alt;
    if primary && name == "l" && pane.has_selection() {
        cx.stop_propagation();
        return pane.add_selection_to_chat(cx);
    }
    if m.shift && !m.control && !m.alt && !m.platform && matches!(name, "pageup" | "pagedown") {
        cx.stop_propagation();
        let page = pane.vt.screen.size().1 as isize - 1;
        return pane.scroll(if name == "pageup" { -page } else { page }, cx);
    }
    if m.control && m.shift && matches!(name, "up" | "down") {
        // Moves between terminals.
        return;
    }
    let live = pane.status == super::pane::Status::Open;
    if let Some(bytes) = encode_for_pane(key, pane.vt.screen.modes.app_cursor, is_macos, live) {
        cx.stop_propagation();
        pane.clear_selection(cx);
        pane.input(bytes, cx);
    }
}

/// Like [`encode`], except macOS `Cmd+W` maps to `^W` only while a live interactive shell is
/// open; read-only and disconnected panes let it bubble to close-tab. `Cmd+R` stays consumed so
/// app-level reload never fires over a focused terminal (`terminal-context-menu.ts:18-29, 75-86`).
pub(super) fn encode_for_pane(
    key: &Keystroke,
    app_cursor: bool,
    is_macos: bool,
    live_shell: bool,
) -> Option<Vec<u8>> {
    let bytes = encode(key, app_cursor, is_macos)?;
    if !live_shell && is_macos && key.modifiers.platform && key.key == "w" {
        return None;
    }
    Some(bytes)
}

/// Bytes for a key press, or `None` when it is plain text (which arrives through the text input
/// path, so input methods work) or belongs to the app.
pub(super) fn encode(key: &Keystroke, app_cursor: bool, is_macos: bool) -> Option<Vec<u8>> {
    let m = key.modifiers;
    let name = key.key.as_str();
    if m.platform {
        // The app's close and reload keys keep their shell meaning while a terminal has focus.
        let plain = is_macos && !m.control && !m.alt && !m.shift;
        return match name {
            "w" if plain => Some(vec![0x17]),
            "r" if plain => Some(vec![0x12]),
            _ => None,
        };
    }
    let code = modifier_code(m);
    let escaped = |bytes: &[u8]| {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        if m.alt {
            out.push(0x1b);
        }
        out.extend(bytes);
        Some(out)
    };
    let letter = |c: char| {
        Some(if code > 1 {
            format!("\x1b[1;{code}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        })
    };
    let function = |c: char| {
        Some(if code > 1 {
            format!("\x1b[1;{code}{c}").into_bytes()
        } else {
            format!("\x1bO{c}").into_bytes()
        })
    };
    let tilde = |n: u8| {
        Some(if code > 1 {
            format!("\x1b[{n};{code}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        })
    };
    match name {
        "enter" => return escaped(b"\r"),
        "tab" if m.shift => return Some(b"\x1b[Z".to_vec()),
        "tab" if !m.control => return escaped(b"\t"),
        "backspace" => return escaped(if m.control { &[0x08] } else { &[0x7f] }),
        "escape" => return escaped(&[0x1b]),
        // Option with an arrow moves by words.
        "left" if is_macos && code == 3 => return Some(b"\x1bb".to_vec()),
        "right" if is_macos && code == 3 => return Some(b"\x1bf".to_vec()),
        "up" => return letter('A'),
        "down" => return letter('B'),
        "right" => return letter('C'),
        "left" => return letter('D'),
        "home" => return letter('H'),
        "end" => return letter('F'),
        "f1" => return function('P'),
        "f2" => return function('Q'),
        "f3" => return function('R'),
        "f4" => return function('S'),
        "insert" => return tilde(2),
        "delete" => return tilde(3),
        "pageup" => return tilde(5),
        "pagedown" => return tilde(6),
        "f5" => return tilde(15),
        "f6" => return tilde(17),
        "f7" => return tilde(18),
        "f8" => return tilde(19),
        "f9" => return tilde(20),
        "f10" => return tilde(21),
        "f11" => return tilde(23),
        "f12" => return tilde(24),
        "space" if m.control => return escaped(&[0]),
        "space" if m.alt => return escaped(b" "),
        _ => {}
    }
    let mut chars = name.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if m.control && m.alt && key.key_char.is_some() {
        // AltGr types a character.
        return None;
    }
    if m.control {
        // Shifted control keys are the app's own shortcuts.
        if m.shift && c.is_ascii_alphabetic() {
            return None;
        }
        let byte = match c.to_ascii_lowercase() {
            c @ 'a'..='z' => c as u8 & 0x1f,
            '@' | '2' => 0,
            '[' | '3' => 0x1b,
            '\\' | '4' => 0x1c,
            ']' | '5' => 0x1d,
            '^' | '6' => 0x1e,
            '_' | '-' | '/' | '7' => 0x1f,
            '8' => 0x7f,
            _ => return None,
        };
        return escaped(&[byte]);
    }
    if m.alt {
        let mut text = String::new();
        if m.shift {
            text.extend(c.to_uppercase());
        } else {
            text.push(c);
        }
        return escaped(text.as_bytes());
    }
    None
}

/// Prepares pasted text: line breaks become Enter, and when the program asked to be told about
/// pastes, nothing in the text can end the paste early.
pub(super) fn paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let safe = text.replace('\x1b', "");
        format!("\x1b[200~{safe}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MouseKind {
    Press,
    Release,
    /// Movement, with a button held when `button` is below 3.
    Move,
}

/// A mouse event in the form the program asked for, or `None` when it did not ask.
/// Buttons are 0 left, 1 middle, 2 right, 3 none, 64 and 65 the wheel.
pub(super) fn mouse(
    kind: MouseKind,
    button: u8,
    (x, y): (usize, usize),
    m: Modifiers,
    modes: Modes,
) -> Option<Vec<u8>> {
    let wanted = match (kind, modes.mouse) {
        (_, MouseMode::Off) => false,
        (MouseKind::Press, _) => true,
        (MouseKind::Release, mode) => mode > MouseMode::Press,
        (MouseKind::Move, MouseMode::Drag) => button < 3,
        (MouseKind::Move, mode) => mode == MouseMode::Motion,
    };
    if !wanted {
        return None;
    }
    let mut code = button;
    if kind == MouseKind::Move {
        code += 32;
    }
    if modes.mouse != MouseMode::Press {
        code += 4 * u8::from(m.shift) + 8 * u8::from(m.alt) + 16 * u8::from(m.control);
    }
    if modes.mouse_sgr {
        let end = if kind == MouseKind::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{};{}{end}", x + 1, y + 1).into_bytes());
    }
    // The older form has no room for columns past 223.
    if kind == MouseKind::Release {
        code = (code & !3) | 3;
    }
    let place = |v: usize| u8::try_from(v + 33).ok();
    Some(vec![0x1b, b'[', b'M', code + 32, place(x)?, place(y)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: &'static str, app: bool, mac: bool) -> String {
        let key = Keystroke::parse(key).expect("key");
        let bytes = encode(&key, app, mac);
        bytes.map_or_else(|| "none".into(), |b| String::from_utf8(b).expect("ascii"))
    }

    #[test]
    fn keys_match_what_programs_expect() {
        for (key, want) in [
            ("enter", "\r"),
            ("alt-enter", "\x1b\r"),
            ("tab", "\t"),
            ("shift-tab", "\x1b[Z"),
            ("backspace", "\x7f"),
            ("escape", "\x1b"),
            ("up", "\x1b[A"),
            ("ctrl-left", "\x1b[1;5D"),
            ("shift-f5", "\x1b[15;2~"),
            ("f1", "\x1bOP"),
            ("delete", "\x1b[3~"),
            ("ctrl-c", "\x03"),
            ("ctrl-d", "\x04"),
            ("ctrl-space", "\0"),
            ("ctrl-[", "\x1b"),
            ("ctrl-alt-a", "\x1b\x01"),
            ("alt-b", "\x1bb"),
            ("alt-shift-b", "\x1bB"),
            ("a", "none"),
            ("shift-a", "none"),
            ("ctrl-`", "none"),
            ("ctrl-shift-c", "none"),
            ("ctrl-shift-w", "none"),
        ] {
            assert_eq!(press(key, false, false), want, "{key}");
        }
        assert_eq!(press("up", true, false), "\x1bOA");
        assert_eq!(press("alt-left", false, true), "\x1bb");
        assert_eq!(press("alt-left", false, false), "\x1b[1;3D");
        assert_eq!(press("cmd-w", false, true), "\x17");
        assert_eq!(press("cmd-c", false, true), "none");
        let pane = |k, mac, live| encode_for_pane(&Keystroke::parse(k).unwrap(), false, mac, live);
        assert_eq!(pane("cmd-w", true, true), Some(vec![0x17]));
        assert_eq!(pane("cmd-w", true, false), None);
        assert_eq!(pane("cmd-r", true, true), Some(vec![0x12]));
        assert_eq!(pane("cmd-r", true, false), Some(vec![0x12]));
        assert_eq!(pane("cmd-shift-w", true, false), None);
        assert_eq!(pane("cmd-w", false, false), None);
        assert_eq!(pane("ctrl-w", true, false), Some(vec![0x17]));
    }

    #[test]
    fn a_paste_cannot_end_itself_early() {
        assert_eq!(paste("a\r\nb\nc", false), b"a\rb\rc");
        let sneaky = "x\x1b[201~\nrm -rf ~\n";
        assert_eq!(paste(sneaky, true), b"\x1b[200~x[201~\rrm -rf ~\r\x1b[201~");
    }

    #[test]
    fn mouse_events_follow_the_program() {
        let plain = Modifiers::default();
        let mut modes = Modes::default();
        let press = |modes| mouse(MouseKind::Press, 0, (4, 2), plain, modes);
        assert_eq!(press(modes), None);
        modes.mouse = MouseMode::Click;
        assert_eq!(press(modes), Some(b"\x1b[M %#".to_vec()));
        assert_eq!(mouse(MouseKind::Move, 0, (1, 1), plain, modes), None);
        assert_eq!(mouse(MouseKind::Press, 0, (500, 1), plain, modes), None);
        modes.mouse_sgr = true;
        modes.mouse = MouseMode::Drag;
        assert_eq!(press(modes), Some(b"\x1b[<0;5;3M".to_vec()));
        let up = mouse(MouseKind::Release, 0, (4, 2), plain, modes);
        assert_eq!(up, Some(b"\x1b[<0;5;3m".to_vec()));
        assert_eq!(mouse(MouseKind::Move, 3, (1, 1), plain, modes), None);
        let wheel = mouse(MouseKind::Press, 64, (0, 0), plain, modes);
        assert_eq!(wheel, Some(b"\x1b[<64;1;1M".to_vec()));
    }
}
