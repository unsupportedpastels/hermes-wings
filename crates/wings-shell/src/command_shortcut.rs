//! Current shortcuts beside command palette rows.

use crate::model::CommandItem;

/// Keycaps for a palette command: the current shortcut of its action, or its own list.
pub(crate) fn command_shortcut(item: &CommandItem) -> Vec<String> {
    let Some(action) = item.action else {
        return item.shortcut.clone();
    };
    wings_ui::shortcuts::tokens(action).unwrap_or_else(|| item.shortcut.clone())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn rows_show_the_current_shortcut() {
        let item = |id: &str| {
            let mut item = CommandItem::new(id, "");
            item.shortcut = vec!["Ctrl".to_owned(), "B".to_owned()];
            item.action = match id {
                "toggle-sidebar" => Some("view.toggleSidebar"),
                "open-settings" => Some("nav.settings"),
                _ => None,
            };
            item
        };
        let row = item("toggle-sidebar");
        assert_eq!(command_shortcut(&row), ["Ctrl", "B"]);
        let keys = vec!["Alt".to_owned(), "S".to_owned()];
        wings_ui::shortcuts::publish(HashMap::from([("view.toggleSidebar".to_owned(), keys)]));
        assert_eq!(command_shortcut(&row), ["Alt", "S"]);
        assert!(
            command_shortcut(&item("open-settings")).is_empty(),
            "removed"
        );
        assert_eq!(command_shortcut(&item("other")), ["Ctrl", "B"]);
    }
}
