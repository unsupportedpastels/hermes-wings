use gpui::Modifiers;

use super::*;

fn press(spec: &str) -> Keystroke {
    let mut parts: Vec<&str> = spec.split(' ').collect();
    let key = parts.pop().unwrap_or_default().to_owned();
    Keystroke {
        modifiers: Modifiers {
            control: parts.contains(&"ctrl"),
            alt: parts.contains(&"alt"),
            shift: parts.contains(&"shift"),
            platform: parts.contains(&"cmd"),
            function: parts.contains(&"fn"),
        },
        key,
        key_char: None,
    }
}

/// Desktop's defaults, copied from `lib/keybinds/actions.ts`: `(id, macOS, elsewhere)`.
const DESKTOP: &[(&str, &str, &str)] = &[
    ("composer.focus", "/ enter", "/ enter"),
    ("composer.modelPicker", "mod+shift+m", "mod+shift+m"),
    ("composer.voice", "ctrl+b", "mod+alt+v"),
    ("composer.dictate", "ctrl+shift+d", "mod+shift+d"),
    ("profile.default", "mod+d", "mod+d"),
    ("profile.switch.1", "mod+1", "mod+1"),
    ("profile.switch.9", "mod+9", "mod+9"),
    ("profile.switch.10", "mod+alt+1", "mod+alt+1"),
    ("profile.switch.18", "mod+alt+9", "mod+alt+9"),
    ("profile.next", "mod+shift+]", "mod+shift+]"),
    ("profile.prev", "mod+shift+[", "mod+shift+["),
    ("profile.toggleAll", "mod+shift+0", "mod+shift+0"),
    ("agents.new", "mod+n", "mod+n"),
    ("session.new", "mod+n", "mod+n"),
    ("session.newTab", "mod+t", "mod+t"),
    ("session.newWindow", "mod+shift+n", "mod+shift+n"),
    (
        "session.next",
        "ctrl+tab ctrl+pagedown",
        "mod+tab mod+pagedown",
    ),
    (
        "session.prev",
        "ctrl+shift+tab ctrl+pageup",
        "mod+shift+tab mod+pageup",
    ),
    ("session.slot.3", "ctrl+3", "mod+3"),
    ("session.focusSearch", "mod+shift+f", "mod+shift+f"),
    ("conversation.scrollPageUp", "pageup", "pageup"),
    ("conversation.scrollPageDown", "pagedown", "pagedown"),
    ("session.undoArchive", "mod+z", "mod+z"),
    ("workspace.newWorktree", "mod+shift+b", "mod+shift+b"),
    ("workspace.openFolder", "mod+o", "mod+o"),
    ("nav.commandPalette", "mod+k mod+p", "mod+k mod+p"),
    ("nav.commandCenter", "mod+.", "mod+."),
    ("nav.settings", "mod+,", "mod+,"),
    ("nav.back", "mod+[", "alt+left"),
    ("nav.forward", "mod+]", "alt+right"),
    ("view.tabSlot.1", "mod+1", "mod+1"),
    ("view.toggleSidebar", "mod+b", "mod+b"),
    ("view.toggleRightSidebar", "mod+j", "mod+j"),
    ("view.toggleStatusbar", "mod+shift+s", "mod+shift+s"),
    ("view.toggleTabStrip", "mod+alt+t", "mod+alt+t"),
    ("view.toggleReview", "mod+g", "mod+g"),
    ("view.showBrowser", "mod+shift+l", "mod+shift+l"),
    ("view.toggleHud", "mod+shift+h", "mod+shift+h"),
    ("view.showTerminal", "ctrl+`", "mod+`"),
    ("view.newTerminal", "ctrl+shift+`", "mod+shift+`"),
    ("view.nextTerminal", "ctrl+shift+down", "mod+shift+down"),
    ("view.prevTerminal", "ctrl+shift+up", "mod+shift+up"),
    ("view.closeTerminal", "ctrl+shift+w", "mod+shift+w"),
    ("view.flipPanes", "mod+\\", "mod+\\"),
    ("layout.editMode", "mod+shift+\\", "mod+shift+\\"),
    ("view.closeTab", "mod+w", "mod+w"),
    ("view.reopenTab", "mod+shift+t", "mod+shift+t"),
    ("view.findInPage", "mod+f", "mod+f"),
    ("appearance.toggleMode", "shift+x", "shift+x"),
    ("keybinds.openPanel", "mod+/", "mod+/"),
];

/// Desktop ships these without keys.
const UNBOUND: &[&str] = &[
    "composer.reasoningUp",
    "composer.reasoningDown",
    "profile.create",
    "session.togglePin",
    "session.archive",
    "nav.profiles",
    "nav.capabilities",
    "nav.messaging",
    "nav.artifacts",
    "nav.cron",
    "nav.agents",
    "view.cycleSidebarGrouping",
    "view.toggleProfileRail",
    "view.toggleSimpleMode",
    "view.showFiles",
    "view.findNext",
    "view.findPrevious",
];

#[test]
fn defaults_match_desktop_on_each_platform() {
    for is_macos in [true, false] {
        let map = Keymap::new(None, is_macos);
        assert_eq!(map.ids().len(), 97);
        for &(id, mac, other) in DESKTOP {
            let want = if is_macos { mac } else { other };
            assert_eq!(map.combos(id).join(" "), want, "{id} mac={is_macos}");
        }
        assert_eq!(UNBOUND.len(), 17);
        for id in UNBOUND {
            assert!(map.ids().iter().any(|known| known == id), "{id}");
            assert!(map.combos(id).is_empty(), "{id}");
        }
    }
}

/// The system hands that chord to Quick Entry before any window sees it.
#[test]
fn no_shortcut_starts_on_quick_entrys_chord() {
    for is_macos in [true, false] {
        let chord = canonical_combo("mod+shift+space", is_macos).unwrap();
        let taken = Keymap::new(None, is_macos).actions_for(&chord);
        assert_eq!(taken, Vec::<String>::new(), "mac={is_macos}");
    }
}

#[test]
fn key_presses_resolve_per_platform() {
    let combo = |spec: &str, mac| combo_from_keystroke(&press(spec), mac);
    assert_eq!(combo("cmd k", true).as_deref(), Some("mod+k"));
    assert_eq!(combo("ctrl k", false).as_deref(), Some("mod+k"));
    assert_eq!(combo("ctrl b", true).as_deref(), Some("ctrl+b"));
    assert_eq!(combo("cmd ctrl n", true).as_deref(), Some("mod+ctrl+n"));
    // Some layouts report the shifted character, with or without Shift.
    for spec in ["cmd shift ]", "cmd shift }", "cmd }"] {
        assert_eq!(combo(spec, true).as_deref(), Some("mod+shift+]"), "{spec}");
    }
    assert_eq!(combo("ctrl shift )", false).as_deref(), Some("mod+shift+0"));
    assert_eq!(combo("shift X", false).as_deref(), Some("shift+x"));
    // Windows/Super and Fn never make a shortcut.
    assert_eq!(combo("cmd k", false), None);
    assert_eq!(combo("fn k", true), None);
    assert_eq!(combo("ctrl é", false), None);
}

#[test]
fn stored_changes_apply_and_broken_data_falls_back() {
    fn new(raw: &str) -> Keymap {
        Keymap::new(Some(raw), false)
    }
    let map = new(r#"{"view.toggleSidebar":["ctrl+alt+S"],"session.new":[]}"#);
    assert_eq!(map.combos("view.toggleSidebar"), ["mod+alt+s"]);
    assert_eq!(map.actions_for("mod+alt+s"), ["view.toggleSidebar"]);
    assert!(map.actions_for("mod+b").is_empty());
    assert!(
        map.combos("session.new").is_empty(),
        "cleared, not defaulted"
    );
    assert_eq!(map.actions_for("mod+n"), ["agents.new"]);

    for raw in ["", "{", "[]", "null", r#"{"view.toggleSidebar":"mod+y"}"#] {
        assert_eq!(new(raw).combos("view.toggleSidebar"), ["mod+b"], "{raw}");
    }
    // A list with nothing usable is broken data, not a cleared shortcut.
    for bad in [
        r#"[1,null]"#,
        r#"["mod+"]"#,
        r#"["hyper+k"]"#,
        r#"["mod+kk"]"#,
    ] {
        let raw = format!(r#"{{"view.toggleSidebar":{bad}}}"#);
        assert_eq!(new(&raw).combos("view.toggleSidebar"), ["mod+b"], "{bad}");
    }
    let mixed = new(r#"{"view.toggleSidebar":["nope+x","mod+y","ctrl+y"]}"#);
    assert_eq!(mixed.combos("view.toggleSidebar"), ["mod+y"]);
}

#[test]
fn a_shared_chord_runs_in_table_order() {
    let raw = r#"{"session.togglePin":["mod+j"],"view.toggleSimpleMode":["mod+b"]}"#;
    let map = Keymap::new(Some(raw), false);
    assert_eq!(
        map.actions_for("mod+j"),
        ["session.togglePin", "view.toggleRightSidebar"]
    );
    assert_eq!(
        map.actions_for("mod+b"),
        ["view.toggleSidebar", "view.toggleSimpleMode"]
    );
    assert_eq!(
        map.actions_for("mod+1"),
        ["view.tabSlot.1", "profile.switch.1", "session.slot.1"]
    );
    let mac = Keymap::new(None, true);
    assert_eq!(
        mac.actions_for("mod+1"),
        ["view.tabSlot.1", "profile.switch.1"]
    );
    assert_eq!(mac.actions_for("ctrl+1"), ["session.slot.1"]);
}

#[test]
fn typing_rules_follow_desktop() {
    let map = Keymap::new(None, false);
    let ok = |id, combo| map.allowed_while_typing(id, combo);
    assert!(ok("session.new", "mod+n"));
    assert!(ok("nav.commandPalette", "mod+k"));
    assert!(!ok("appearance.toggleMode", "shift+x"));
    assert!(!ok("composer.focus", "/"));
    assert!(!ok("nav.back", "mod+["), "indents code");
    assert!(!ok("session.undoArchive", "mod+z"), "text undo");
    assert!(!ok("session.next", "mod+pagedown"), "moves the caret");
    assert!(ok("session.next", "mod+tab"));
    assert!(ok("view.toggleSidebar", "mod+alt+left"));
    assert!(!ok("view.toggleSidebar", "alt+s"));
    assert!(ok("composer.reasoningUp", "alt+."));
    assert!(!ok("composer.reasoningUp", "shift+r"));
}

#[test]
fn labels_read_like_desktop() {
    assert_eq!(combo_tokens("mod+shift+k", true).concat(), "⌘⇧K");
    assert_eq!(combo_tokens("mod+ctrl+n", true).concat(), "⌃⌘N");
    assert_eq!(combo_tokens("mod+shift+k", false).join("+"), "Ctrl+Shift+K");
    assert_eq!(combo_tokens("alt+left", false).join("+"), "Alt+←");
    assert_eq!(combo_tokens("mod+f12", false).join("+"), "Ctrl+F12");
}
