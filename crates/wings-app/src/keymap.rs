//! The table of rebindable shortcuts and the lookup built from it.
//!
//! Ids, order and defaults follow Desktop `lib/keybinds/actions.ts`; combo rules follow
//! `lib/keybinds/combo.ts`; stored overrides follow `store/keybinds.ts`. This module is
//! pure: [`crate::keymap_glue`] owns loading and [`crate::keymap_run`] owns the handlers.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use gpui::Keystroke;
use serde_json::Value;

/// Shared preference written by the keyboard settings page.
pub(crate) const KEYBINDS_PREF: &str = "hermes.desktop.keybinds";
const MAX_COMBOS_PER_ACTION: usize = 8;

/// When a shortcut may fire while a text field has focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Typing {
    /// Only with the primary modifier.
    Primary,
    /// Always, except on text-navigation keys.
    Safe,
    /// With any modifier besides Shift.
    Modified,
    /// Never.
    Never,
}

/// Default combos: `(macOS, other platforms)`, space separated.
type Row = (&'static str, &'static str, &'static str, Typing);

/// `*` expands to the slots of that family. Order decides which action wins a shared chord.
const ROWS: &[Row] = {
    use Typing::{Modified as M, Never as N, Primary as P, Safe as S};
    &[
        ("composer.focus", "/ enter", "/ enter", P),
        ("composer.modelPicker", "mod+shift+m", "mod+shift+m", S),
        ("composer.voice", "ctrl+b", "mod+alt+v", S),
        ("composer.dictate", "ctrl+shift+d", "ctrl+shift+d", S),
        ("composer.reasoningUp", "", "", M),
        ("composer.reasoningDown", "", "", M),
        ("view.tabSlot.*", "", "", P),
        ("profile.default", "mod+d", "mod+d", P),
        ("profile.switch.*", "", "", P),
        ("profile.next", "mod+shift+]", "mod+shift+]", P),
        ("profile.prev", "mod+shift+[", "mod+shift+[", P),
        ("profile.toggleAll", "mod+shift+0", "mod+shift+0", P),
        ("profile.create", "", "", P),
        ("agents.new", "mod+n", "mod+n", P),
        ("session.new", "mod+n", "mod+n", P),
        ("session.newTab", "mod+t", "mod+t", P),
        ("session.newWindow", "mod+shift+n", "mod+shift+n", P),
        (
            "session.next",
            "ctrl+tab ctrl+pagedown",
            "ctrl+tab ctrl+pagedown",
            S,
        ),
        (
            "session.prev",
            "ctrl+shift+tab ctrl+pageup",
            "ctrl+shift+tab ctrl+pageup",
            S,
        ),
        ("session.slot.*", "", "", P),
        ("session.focusSearch", "mod+shift+f", "mod+shift+f", P),
        ("session.togglePin", "", "", P),
        ("conversation.scrollPageUp", "pageup", "pageup", P),
        ("conversation.scrollPageDown", "pagedown", "pagedown", P),
        ("session.archive", "", "", P),
        ("session.undoArchive", "mod+z", "mod+z", N),
        ("workspace.newWorktree", "mod+shift+b", "mod+shift+b", P),
        ("workspace.openFolder", "mod+o", "mod+o", P),
        ("nav.commandPalette", "mod+k mod+p", "mod+k mod+p", S),
        ("nav.commandCenter", "mod+.", "mod+.", P),
        ("nav.settings", "mod+,", "mod+,", P),
        ("nav.profiles", "", "", P),
        ("nav.capabilities", "", "", P),
        ("nav.messaging", "", "", P),
        ("nav.artifacts", "", "", P),
        ("nav.cron", "", "", P),
        ("nav.agents", "", "", P),
        ("nav.back", "mod+[", "alt+left", N),
        ("nav.forward", "mod+]", "alt+right", N),
        ("view.toggleSidebar", "mod+b", "mod+b", P),
        ("view.cycleSidebarGrouping", "", "", P),
        ("view.toggleRightSidebar", "mod+j", "mod+j", P),
        ("view.toggleStatusbar", "mod+shift+s", "mod+shift+s", P),
        ("view.toggleTabStrip", "mod+alt+t", "mod+alt+t", P),
        ("view.toggleProfileRail", "", "", P),
        ("view.toggleSimpleMode", "", "", P),
        ("view.toggleReview", "mod+g", "mod+g", P),
        ("view.showFiles", "", "", P),
        ("view.showBrowser", "mod+shift+l", "mod+shift+l", P),
        ("view.toggleHud", "mod+shift+h", "mod+shift+h", P),
        ("view.showTerminal", "ctrl+`", "ctrl+`", P),
        ("view.newTerminal", "ctrl+shift+`", "ctrl+shift+`", P),
        ("view.nextTerminal", "ctrl+shift+down", "ctrl+shift+down", P),
        ("view.prevTerminal", "ctrl+shift+up", "ctrl+shift+up", P),
        ("view.closeTerminal", "ctrl+shift+w", "ctrl+shift+w", P),
        ("view.flipPanes", "mod+\\", "mod+\\", P),
        ("layout.editMode", "mod+shift+\\", "mod+shift+\\", P),
        ("view.closeTab", "mod+w", "mod+w", P),
        ("view.reopenTab", "mod+shift+t", "mod+shift+t", P),
        ("view.findInPage", "mod+f", "mod+f", S),
        ("view.findNext", "", "", P),
        ("view.findPrevious", "", "", P),
        ("appearance.toggleMode", "shift+x", "shift+x", P),
        ("keybinds.openPanel", "mod+/", "mod+/", S),
    ]
};

const PROFILE_SLOTS: usize = 18;
const NUMBER_SLOTS: usize = 9;

/// One rebindable action with its platform default.
#[derive(Clone, Debug)]
struct Action {
    id: Cow<'static, str>,
    defaults: Vec<String>,
    typing: Typing,
}

fn catalog(is_macos: bool) -> Vec<Action> {
    let mut out = Vec::with_capacity(ROWS.len() + PROFILE_SLOTS + 2 * NUMBER_SLOTS);
    for &(id, mac, other, typing) in ROWS {
        let Some(family) = id.strip_suffix('*') else {
            let combos = if is_macos { mac } else { other };
            out.push(Action {
                id: Cow::Borrowed(id),
                defaults: combos
                    .split(' ')
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned)
                    .collect(),
                typing,
            });
            continue;
        };
        let (count, literal) = match family {
            "profile.switch." => (PROFILE_SLOTS, "mod"),
            "session.slot." => (NUMBER_SLOTS, "ctrl"),
            _ => (NUMBER_SLOTS, "mod"),
        };
        for slot in 1..=count {
            let combo = if slot <= NUMBER_SLOTS {
                format!("{literal}+{slot}")
            } else {
                format!("{literal}+alt+{}", slot - NUMBER_SLOTS)
            };
            out.push(Action {
                id: Cow::Owned(format!("{family}{slot}")),
                defaults: vec![combo],
                typing,
            });
        }
    }
    out
}

/// Every key a combo may end with, besides letters, digits and `f1`..`f24`.
const NAMED_KEYS: &[&str] = &[
    "`",
    "\\",
    "[",
    "]",
    ",",
    "=",
    "-",
    ".",
    "'",
    ";",
    "/",
    "space",
    "enter",
    "escape",
    "backspace",
    "delete",
    "capslock",
    "tab",
    "pageup",
    "pagedown",
    "up",
    "down",
    "left",
    "right",
];

fn is_base_key(base: &str) -> bool {
    let mut chars = base.chars();
    let single = matches!((chars.next(), chars.next()), (Some(c), None) if c.is_ascii_lowercase() || c.is_ascii_digit());
    let function = base
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    single || function || NAMED_KEYS.contains(&base)
}

/// Validates `raw` and rewrites it to the form a key press resolves to. Off macOS `ctrl`
/// and `mod` are the same key.
pub(crate) fn canonical_combo(raw: &str, is_macos: bool) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('+').collect();
    let base = parts.pop().filter(|base| is_base_key(base))?;
    let (mut primary, mut ctrl, mut alt, mut shift) = (false, false, false, false);
    for part in parts {
        let flag = match part {
            "mod" => &mut primary,
            "ctrl" if !is_macos => &mut primary,
            "ctrl" => &mut ctrl,
            "alt" => &mut alt,
            "shift" => &mut shift,
            _ => return None,
        };
        *flag = true;
    }
    Some(join_combo([primary, ctrl, alt, shift], base))
}

fn join_combo(flags: [bool; 4], base: &str) -> String {
    let mut out = String::new();
    for (on, name) in flags.into_iter().zip(["mod+", "ctrl+", "alt+", "shift+"]) {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(base);
    out
}

/// Maps a shifted US glyph back to the key that produced it.
fn unshifted(key: &str) -> Option<&'static str> {
    Some(match key {
        "~" => "`",
        "|" => "\\",
        "{" => "[",
        "}" => "]",
        "<" => ",",
        "+" => "=",
        "_" => "-",
        ">" => ".",
        "\"" => "'",
        ":" => ";",
        "?" => "/",
        ")" => "0",
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        _ => return None,
    })
}

/// Returns the combo for a key press, or `None` for keys no shortcut can use.
pub(crate) fn combo_from_keystroke(ks: &Keystroke, is_macos: bool) -> Option<String> {
    let m = ks.modifiers;
    // The Windows/Super key belongs to the desktop, never to a shortcut.
    if m.function || (m.platform && !is_macos) {
        return None;
    }
    let lower = ks.key.to_ascii_lowercase();
    let (base, glyph_shift) = match unshifted(&lower) {
        Some(base) => (base, true),
        None => (lower.as_str(), false),
    };
    if !is_base_key(base) {
        return None;
    }
    let (primary, ctrl) = if is_macos {
        (m.platform, m.control)
    } else {
        (m.control, false)
    };
    Some(join_combo(
        [primary, ctrl, m.alt, m.shift || glyph_shift],
        base,
    ))
}

/// GPUI binding source for `combo`, e.g. `secondary-shift-n`.
pub(crate) fn binding_source(combo: &str) -> String {
    combo
        .split('+')
        .map(|part| if part == "mod" { "secondary" } else { part })
        .collect::<Vec<_>>()
        .join("-")
}

/// One keycap label per part of `combo`, as Desktop prints them.
pub(crate) fn combo_tokens(combo: &str, is_macos: bool) -> Vec<String> {
    let mut parts: Vec<&str> = combo.split('+').collect();
    let base = parts.pop().unwrap_or_default();
    if is_macos && parts.starts_with(&["mod", "ctrl"]) {
        parts.swap(0, 1);
    }
    let modifier = |part: &str| match (part, is_macos) {
        ("mod", true) => "⌘",
        ("ctrl", true) => "⌃",
        ("alt", true) => "⌥",
        ("shift", true) => "⇧",
        ("mod" | "ctrl", false) => "Ctrl",
        ("alt", false) => "Alt",
        _ => "Shift",
    };
    let mut out: Vec<String> = parts.into_iter().map(|p| modifier(p).to_owned()).collect();
    out.push(match base {
        "enter" => "↵".to_owned(),
        "escape" => "Esc".to_owned(),
        "backspace" => "⌫".to_owned(),
        "delete" => "Del".to_owned(),
        "capslock" => "Caps Lock".to_owned(),
        "tab" => "⇥".to_owned(),
        "pageup" => "PgUp".to_owned(),
        "pagedown" => "PgDn".to_owned(),
        "space" => "Space".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        other => other.to_ascii_uppercase(),
    });
    out
}

/// Parses the stored override map. Unreadable data yields no overrides; an entry whose
/// combos are all invalid is ignored; an empty list keeps the action unbound.
fn parse_overrides(raw: Option<&str>, is_macos: bool) -> BTreeMap<String, Vec<String>> {
    let Some(Value::Object(map)) = raw.and_then(|raw| serde_json::from_str(raw).ok()) else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter_map(|(id, value)| {
            let list = value.as_array()?;
            let mut combos: Vec<String> = Vec::new();
            for combo in list
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|c| canonical_combo(c, is_macos))
                .take(MAX_COMBOS_PER_ACTION)
            {
                if !combos.contains(&combo) {
                    combos.push(combo);
                }
            }
            (list.is_empty() || !combos.is_empty()).then_some((id, combos))
        })
        .collect()
}

/// The shortcuts in effect: platform defaults overlaid with the user's changes.
#[derive(Clone, Debug)]
pub(crate) struct Keymap {
    is_macos: bool,
    actions: Vec<Action>,
    overrides: BTreeMap<String, Vec<String>>,
    /// Combo to action indexes, in table order.
    index: HashMap<String, Vec<usize>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(None, cfg!(target_os = "macos"))
    }
}

impl Keymap {
    /// Builds the keymap from the raw stored preference value.
    pub(crate) fn new(stored: Option<&str>, is_macos: bool) -> Self {
        let mut map = Self {
            is_macos,
            actions: catalog(is_macos),
            overrides: parse_overrides(stored, is_macos),
            index: HashMap::new(),
        };
        for at in 0..map.actions.len() {
            for combo in map.combos_at(at) {
                map.index.entry(combo).or_default().push(at);
            }
        }
        map
    }

    fn combos_at(&self, at: usize) -> Vec<String> {
        let action = &self.actions[at];
        if let Some(own) = self.overrides.get(action.id.as_ref()) {
            return own.clone();
        }
        let canonical = |c: &String| canonical_combo(c, self.is_macos);
        action.defaults.iter().filter_map(canonical).collect()
    }

    /// Current combos of a built-in action, canonical form.
    pub(crate) fn combos(&self, id: &str) -> Vec<String> {
        let at = self.actions.iter().position(|a| a.id == id);
        at.map(|at| self.combos_at(at)).unwrap_or_default()
    }

    /// Actions bound to `combo`, first match first.
    pub(crate) fn actions_for(&self, combo: &str) -> Vec<String> {
        let hits = self.index.get(combo).into_iter().flatten();
        hits.map(|&at| self.actions[at].id.clone().into_owned())
            .collect()
    }

    /// Whether `id` may fire through `combo` while a text field has focus.
    pub(crate) fn allowed_while_typing(&self, id: &str, combo: &str) -> bool {
        let Some(action) = self.actions.iter().find(|a| a.id == id) else {
            return false;
        };
        let mut parts: Vec<&str> = combo.split('+').collect();
        let base = parts.pop().unwrap_or_default();
        let primary = parts.contains(&"mod") || parts.contains(&"ctrl");
        let alt = parts.contains(&"alt");
        let navigation = matches!(
            base,
            "up" | "down" | "left" | "right" | "pageup" | "pagedown"
        );
        if action.typing == Typing::Never || (navigation && !(primary && alt)) {
            return false;
        }
        match action.typing {
            Typing::Safe => true,
            Typing::Modified => primary || alt,
            _ => primary,
        }
    }

    /// Every built-in action id with its display tokens (first combo).
    pub(crate) fn labels(&self) -> HashMap<String, Vec<String>> {
        let entry = |at: usize| {
            let tokens = self
                .combos_at(at)
                .first()
                .map(|c| combo_tokens(c, self.is_macos));
            (
                self.actions[at].id.clone().into_owned(),
                tokens.unwrap_or_default(),
            )
        };
        (0..self.actions.len()).map(entry).collect()
    }

    /// All built-in action ids in table order.
    #[cfg(test)]
    pub(crate) fn ids(&self) -> Vec<String> {
        self.actions
            .iter()
            .map(|a| a.id.clone().into_owned())
            .collect()
    }
}

#[cfg(test)]
#[path = "keymap_tests.rs"]
mod tests;
