//! One system-wide shortcut, for Quick Entry (`electron/quick-entry.ts`).
//!
//! Windows and macOS only: X11 and Wayland each need a client library this build does not have.

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod imp;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[path = "none.rs"]
mod imp;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod imp;

pub use imp::Hotkey;

/// Whether this platform can register a shortcut at all.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// Accepted modifier names, in the order they are written back.
const MODIFIERS: [(&str, &[&str]); 6] = [
    ("CommandOrControl", &["commandorcontrol", "cmdorctrl"]),
    ("Command", &["command", "cmd"]),
    ("Control", &["control", "ctrl"]),
    ("Alt", &["alt", "option"]),
    ("Shift", &["shift"]),
    ("Super", &["super", "meta"]),
];

/// Key name, Windows virtual key, macOS key code.
const NAMED: [(&str, u32, u32); 25] = [
    ("Space", 0x20, 49),
    ("Tab", 0x09, 48),
    ("Return", 0x0D, 36),
    ("Backspace", 0x08, 51),
    ("Delete", 0x2E, 117),
    ("Insert", 0x2D, 114),
    ("Home", 0x24, 115),
    ("End", 0x23, 119),
    ("PageUp", 0x21, 116),
    ("PageDown", 0x22, 121),
    ("Left", 0x25, 123),
    ("Up", 0x26, 126),
    ("Right", 0x27, 124),
    ("Down", 0x28, 125),
    (";", 0xBA, 41),
    ("=", 0xBB, 24),
    (",", 0xBC, 43),
    ("-", 0xBD, 27),
    (".", 0xBE, 47),
    ("/", 0xBF, 44),
    ("`", 0xC0, 50),
    ("[", 0xDB, 33),
    ("\\", 0xDC, 42),
    ("]", 0xDD, 30),
    ("'", 0xDE, 39),
];

/// macOS key codes follow the position on an ANSI keyboard.
const MAC_ALNUM: [(char, u32); 36] = [
    ('A', 0),
    ('S', 1),
    ('D', 2),
    ('F', 3),
    ('H', 4),
    ('G', 5),
    ('Z', 6),
    ('X', 7),
    ('C', 8),
    ('V', 9),
    ('B', 11),
    ('Q', 12),
    ('W', 13),
    ('E', 14),
    ('R', 15),
    ('Y', 16),
    ('T', 17),
    ('1', 18),
    ('2', 19),
    ('3', 20),
    ('4', 21),
    ('6', 22),
    ('5', 23),
    ('9', 25),
    ('7', 26),
    ('8', 28),
    ('0', 29),
    ('O', 31),
    ('U', 32),
    ('I', 34),
    ('P', 35),
    ('L', 37),
    ('J', 38),
    ('K', 40),
    ('N', 45),
    ('M', 46),
];
const MAC_FUNCTION: [u32; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];

/// A valid shortcut in both its written form and the platforms' own numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    /// As saved and shown, for example `CommandOrControl+Shift+Space`.
    pub accelerator: String,
    modifiers: Vec<&'static str>,
    virtual_key: u32,
    mac_code: u32,
}

fn key(token: &str) -> Option<(String, u32, u32)> {
    let upper = token.to_ascii_uppercase();
    let alias = match upper.as_str() {
        "ENTER" => "RETURN",
        other => other,
    };
    let named = NAMED.iter().find(|(n, ..)| n.eq_ignore_ascii_case(alias));
    if let Some((name, vk, mac)) = named {
        return Some(((*name).to_owned(), *vk, *mac));
    }
    if let Some((c, mac)) = MAC_ALNUM.iter().find(|(c, _)| upper == c.to_string()) {
        return Some((upper.clone(), *c as u32, *mac));
    }
    let n: usize = upper.strip_prefix('F')?.parse().ok()?;
    let mac = *MAC_FUNCTION.get(n.checked_sub(1)?)?;
    Some((upper, 0x6F + n as u32, mac))
}

impl Shortcut {
    /// One key with at least one modifier before it. A bare key would take that key from every
    /// app, and Escape closes the window, so neither is valid.
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts: Vec<&str> = raw.split('+').map(str::trim).collect();
        parts.retain(|p| !p.is_empty());
        let (last, before) = parts.split_last()?;
        let (key, virtual_key, mac_code) = key(last)?;
        let named = |part: &&str| {
            let lower = part.to_ascii_lowercase();
            let known = MODIFIERS
                .iter()
                .find(|(_, names)| names.contains(&lower.as_str()));
            known.map(|(name, _)| *name)
        };
        let given: Vec<&str> = before.iter().map(named).collect::<Option<_>>()?;
        let order = MODIFIERS.iter().map(|(name, _)| *name);
        let modifiers: Vec<&'static str> = order.filter(|m| given.contains(m)).collect();
        (!modifiers.is_empty()).then(|| Self {
            accelerator: format!("{}+{key}", modifiers.join("+")),
            modifiers,
            virtual_key,
            mac_code,
        })
    }

    #[cfg(any(test, target_os = "macos", target_os = "windows"))]
    fn has(&self, name: &str) -> bool {
        self.modifiers.contains(&name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_needs_a_modifier_and_is_written_one_way() {
        let parsed = Shortcut::parse("shift + cmdorctrl+space").unwrap();
        assert_eq!(parsed.accelerator, "CommandOrControl+Shift+Space");
        assert!(parsed.has("Shift") && !parsed.has("Alt"));
        assert_eq!((parsed.virtual_key, parsed.mac_code), (0x20, 49));
        assert_eq!(Shortcut::parse("Alt+f5").unwrap().virtual_key, 0x74);
        assert_eq!(Shortcut::parse("Alt+k").unwrap().mac_code, 40);
        for bad in [
            "",
            "Space",
            "Alt+",
            "Alt+Escape",
            "Space+Alt",
            "Alt+A+B",
            "Hyper+A",
            "Alt+F13",
        ] {
            assert_eq!(Shortcut::parse(bad), None, "{bad}");
        }
    }
}
