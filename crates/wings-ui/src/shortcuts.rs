//! Current keyboard-shortcut labels, published by the app and read by any UI crate.
//!
//! Leaf crates cannot see the app's keymap, so it publishes display tokens here per
//! shortcut action id whenever a binding changes. State is per thread because GPUI
//! renders on one thread.

use crate::scale::px;
use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{Div, ParentElement, SharedString, Styled, div};

/// Display tokens (one per keycap) keyed by shortcut action id.
pub type ShortcutLabels = HashMap<String, Vec<String>>;

thread_local! {
    static LABELS: RefCell<Option<ShortcutLabels>> = const { RefCell::new(None) };
}

/// Replaces the published labels. An action without a shortcut is absent or empty.
pub fn publish(labels: ShortcutLabels) {
    LABELS.with(|cell| *cell.borrow_mut() = Some(labels));
}

/// Returns the keycap tokens for `action`: `None` before anything was published,
/// and an empty list when the action has no shortcut.
pub fn tokens(action: &str) -> Option<Vec<String>> {
    LABELS.with(|cell| {
        let labels = cell.borrow();
        labels
            .as_ref()
            .map(|map| map.get(action).cloned().unwrap_or_default())
    })
}

/// The shortcut for `action` as one string, or `None` when it has none.
pub fn hint(action: &str) -> Option<String> {
    let tokens = tokens(action).filter(|t| !t.is_empty())?;
    let joiner = if cfg!(target_os = "macos") { "" } else { "+" };
    Some(tokens.join(joiner))
}

/// Space and ink of the hint beside a tooltip's label (Desktop `ui/tooltip.tsx`).
const HINT_GAP: f32 = 8.0;
const HINT_OPACITY: f32 = 0.55;

/// Adds the current shortcut of `action` after a tooltip's label.
pub fn with_hint(tooltip: Div, action: &str) -> Div {
    match hint(action) {
        Some(hint) => tooltip
            .flex()
            .items_center()
            .gap(px(HINT_GAP))
            .child(div().opacity(HINT_OPACITY).child(SharedString::from(hint))),
        None => tooltip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_distinguish_unpublished_from_unbound() {
        assert_eq!(tokens("session.new"), None);
        let keys = vec!["Ctrl".to_owned(), "N".to_owned()];
        publish(HashMap::from([("session.new".to_owned(), keys.clone())]));
        assert_eq!(tokens("session.new"), Some(keys));
        assert_eq!(tokens("view.toggleReview"), Some(Vec::new()));
        let joined = if cfg!(target_os = "macos") {
            "CtrlN"
        } else {
            "Ctrl+N"
        };
        assert_eq!(hint("session.new").as_deref(), Some(joined));
        assert_eq!(hint("view.toggleReview"), None);
    }
}
