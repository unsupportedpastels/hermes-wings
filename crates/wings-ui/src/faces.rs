//! Interface font families, led by the font chosen in Settings when it is installed.
//!
//! Mirrors `--portal-font-body`, `--portal-font-display` and `--portal-font-signal`
//! (`apps/desktop/src/app/redesign/tokens/type.css`): a chosen font leads all three. Code, paths
//! and ids keep [`FONT_MONO`], which no choice changes.
//!
//! Views call [`body`], [`display`] and [`signal`] instead of naming a family constant. The app
//! resolves the setting once per change with [`resolve`], so drawing never searches fonts.

use std::cell::{Cell, RefCell};

use gpui::SharedString;

use crate::theme::{FONT_BODY, FONT_DISPLAY, FONT_MONO};

thread_local! {
    static CHOSEN: RefCell<Option<SharedString>> = const { RefCell::new(None) };
    static GENERATION: Cell<u32> = const { Cell::new(0) };
}

/// Sets the chosen, already resolved family. Returns `true` when it changed.
pub fn set_chosen(family: Option<SharedString>) -> bool {
    CHOSEN.with(|c| {
        let changed = *c.borrow() != family;
        if changed {
            c.replace(family);
            GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
        }
        changed
    })
}

/// Counts font changes, so measurements taken in an earlier font are not reused.
pub(crate) fn generation() -> u32 {
    GENERATION.with(Cell::get)
}

/// The chosen family, or `None` while the theme's own faces are used.
pub fn chosen() -> Option<SharedString> {
    CHOSEN.with(|c| c.borrow().clone())
}

fn lead(own: &'static str) -> SharedString {
    chosen().unwrap_or_else(|| SharedString::new_static(own))
}

/// Family for ordinary interface and chat text.
pub fn body() -> SharedString {
    lead(FONT_BODY)
}

/// Family for page, panel and dialog titles.
pub fn display() -> SharedString {
    lead(FONT_DISPLAY)
}

/// Family for labels drawn in the mono face but read as words: tags, keycaps, statuses, timers.
pub fn signal() -> SharedString {
    lead(FONT_MONO)
}

/// Picks the first installed family of a setting that holds one name or a CSS font list.
///
/// Returns the installed spelling, or `None` when the setting is empty or nothing in it is
/// installed; the theme's own faces are used then.
pub fn resolve(setting: &str, installed: &[String]) -> Option<SharedString> {
    split_families(setting).into_iter().find_map(|name| {
        installed
            .iter()
            .find(|have| have.to_lowercase() == name.to_lowercase())
            .map(|have| SharedString::from(have.clone()))
    })
}

/// Splits a CSS font list on commas outside quotes and removes quoting.
fn split_families(setting: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let (mut quote, mut chars) = (None, setting.chars());
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let (Some(next), Some(cur)) = (chars.next(), out.last_mut()) {
                    cur.push(next);
                }
            }
            _ if quote == Some(ch) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            ',' if quote.is_none() => out.push(String::new()),
            _ => {
                if let Some(cur) = out.last_mut() {
                    cur.push(ch);
                }
            }
        }
    }
    out.iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fonts() -> Vec<String> {
        ["Inter", "Noto Sans", "Odd, Name"]
            .map(str::to_owned)
            .to_vec()
    }

    #[test]
    fn chosen_font_leads_every_face_but_code() {
        assert!(set_chosen(Some("Inter".into())));
        assert_eq!(
            (body(), display(), signal()),
            ("Inter".into(), "Inter".into(), "Inter".into())
        );
        assert!(!set_chosen(Some("Inter".into())));
        assert!(set_chosen(None));
        assert_eq!((body(), display()), (FONT_BODY.into(), FONT_DISPLAY.into()));
        assert_eq!(signal(), FONT_MONO);
    }

    #[test]
    fn a_missing_or_empty_choice_uses_the_theme() {
        for setting in ["", "   ", "Not Installed", "'Nope', \"Gone\"", ",,"] {
            assert_eq!(resolve(setting, &fonts()), None, "{setting:?}");
        }
    }

    #[test]
    fn single_names_and_font_lists_resolve_to_the_installed_spelling() {
        for (setting, want) in [
            ("  inter ", "Inter"),
            ("Missing, 'noto sans', Inter", "Noto Sans"),
            ("\"Odd, Name\", Inter", "Odd, Name"),
        ] {
            assert_eq!(
                resolve(setting, &fonts()).as_deref(),
                Some(want),
                "{setting:?}"
            );
        }
    }
}
