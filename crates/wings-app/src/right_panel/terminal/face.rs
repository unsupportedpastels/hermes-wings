//! The terminal's font: the one chosen in Settings while it is installed, else the bundled one.

use gpui::{App, Context, Font, FontFallbacks, SharedString, Subscription, Window, font};
use wings_ui::theme::FONT_MONO;

use super::pane::Pane;
use crate::globals::ProtocolClientGlobal as Pcg;

/// What Hermes Desktop falls back to after the bundled font (`terminal-font.ts`).
const FALLBACKS: [&str; 4] = ["Cascadia Code", "SF Mono", "Menlo", "Consolas"];
/// Longest setting that is looked at.
const MAX_SETTING_CHARS: usize = 512;

/// The value of `terminal.font_family`, empty for the default.
pub(super) fn configured(cx: &App) -> &str {
    cx.try_global::<Pcg>().map_or("", |g| &g.0.terminal_font)
}

/// Draws a terminal again when the setting changes. Forgetting the old font makes that once per
/// change: a terminal that is not in front looks its font up only when it is drawn again, and
/// asking on until then would redraw the window without end.
pub(super) fn watch(cx: &mut Context<Pane>) -> Subscription {
    cx.observe_global::<Pcg>(|pane, cx| {
        let old = pane.font_setting.as_deref();
        if old.is_some_and(|old| old != configured(cx)) {
            pane.font_setting = None;
            cx.notify();
        }
    })
}

impl Pane {
    /// Finds the font again when the setting changed. The installed fonts are listed only then.
    pub(super) fn follow_font(&mut self, window: &Window, cx: &Context<Self>) {
        let setting = configured(cx);
        if self.font_setting.as_deref() != Some(setting) {
            self.font = resolve(setting, || window.text_system().all_font_names());
            self.font_setting = Some(setting.to_owned());
        }
    }
}

/// The families in a setting: one plain name, or a CSS list with optional quotes.
fn families(setting: &str) -> Vec<String> {
    let (mut out, mut name, mut quote) = (Vec::new(), String::new(), None);
    let mut chars = setting.chars().take(MAX_SETTING_CHARS);
    let mut push = |name: &mut String| {
        let family = std::mem::take(name).trim().to_owned();
        if !family.is_empty() {
            out.push(family);
        }
    };
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', Some(_)) => name.extend(chars.next()),
            (c, Some(q)) if c == q => quote = None,
            // An apostrophe inside a name, as in `Foo's Mono`, opens nothing.
            ('"' | '\'', None) if name.trim().is_empty() => quote = Some(c),
            (',', None) => push(&mut name),
            _ => name.push(c),
        }
    }
    push(&mut name);
    out
}

/// The font for `setting`, given the names of the installed ones.
///
/// GPUI replaces a missing family with one whose letters differ in width, which would tear the
/// grid apart, so only installed names are asked for. The rest fill in missing symbols.
pub(super) fn resolve(setting: &str, installed: impl FnOnce() -> Vec<String>) -> Font {
    let wanted = families(setting);
    if wanted.is_empty() {
        return font(FONT_MONO);
    }
    let installed = installed();
    let find = |name: &str| {
        let bundled = FONT_MONO.eq_ignore_ascii_case(name);
        let same = |f: &&String| f.to_lowercase() == name.to_lowercase();
        let found = installed.iter().find(same).cloned();
        found.or_else(|| bundled.then(|| FONT_MONO.to_owned()))
    };
    let mut chain: Vec<String> = Vec::new();
    let names = wanted.iter().map(String::as_str);
    for family in names.chain([FONT_MONO]).chain(FALLBACKS).filter_map(find) {
        if !chain.contains(&family) {
            chain.push(family);
        }
    }
    let rest = chain.split_off(1);
    Font {
        fallbacks: Some(FontFallbacks::from_fonts(rest)),
        ..font(SharedString::from(chain.remove(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(setting: &str, installed: &[&str]) -> (String, Vec<String>) {
        let names = || installed.iter().map(|s| (*s).to_owned()).collect();
        let font = resolve(setting, names);
        let rest = font.fallbacks.map(|f| f.fallback_list().to_vec());
        (font.family.to_string(), rest.unwrap_or_default())
    }

    #[test]
    fn an_installed_font_is_used_and_a_missing_one_is_not() {
        let here = ["Menlo", "MesloLGS NF", "Foo's, Mono"];
        let meslo = ("MesloLGS NF", [FONT_MONO, "Menlo"]);
        for (setting, (family, rest)) in [
            ("MesloLGS NF", meslo),
            ("meslolgs nf", meslo),
            ("Hack Nerd Font, 'MesloLGS NF', monospace", meslo),
            ("Hack Nerd Font", (FONT_MONO, ["Menlo", ""])),
            ("\"Foo's, Mono\"", ("Foo's, Mono", [FONT_MONO, "Menlo"])),
            ("'Foo\\'s, Mono'", ("Foo's, Mono", [FONT_MONO, "Menlo"])),
        ] {
            let rest: Vec<_> = rest.iter().filter(|f| !f.is_empty()).collect();
            let (got, list) = chosen(setting, &here);
            assert_eq!(got, family, "{setting}");
            assert_eq!(list.iter().collect::<Vec<_>>(), rest, "{setting}");
        }
    }

    #[test]
    fn no_setting_is_the_bundled_font_without_listing_the_installed_ones() {
        for setting in ["", "  ", ",", "''"] {
            let font = resolve(setting, || panic!("not needed"));
            assert_eq!(font.family.as_ref(), FONT_MONO);
        }
    }
}
