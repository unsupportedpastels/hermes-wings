//! Extra sidebar session context menu helpers (`Open in new tab` row and owner scope).
//!
//! Kept in a sibling `#[path]` module so `context_menu.rs` stays under the `800`-LOC cap.

use gpui::{
    Div, ElementId, InteractiveElement, IntoElement, ParentElement, Pixels, Point, Role, Stateful,
    StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{menu_row, menu_row_base};
use wings_ui::scale::px;

use crate::model::{ChatRowModel, SidebarAction, SidebarActionHandler, on_click_action};

/// Optional row-ownership context attached to session context-menu actions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMenuOwner {
    /// Owning agent profile slug when known on the row.
    pub profile: Option<String>,
    /// Owning saved connection ID when known on the row.
    pub connection_id: Option<String>,
}

impl SessionMenuOwner {
    /// Captures the owning `(profile, connection_id)` from `row`.
    pub fn from_row(row: &ChatRowModel) -> Self {
        Self {
            profile: row.profile.clone(),
            connection_id: row.connection_id.clone(),
        }
    }

    /// Returns `true` when neither `profile` nor `connection_id` is non-blank.
    pub fn is_empty(&self) -> bool {
        self.profile.as_deref().is_none_or(|s| s.trim().is_empty())
            && self
                .connection_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
    }

    /// Builds [`SidebarAction::OpenOwnedContextMenu`] carrying this owner's scope.
    pub fn open_menu(
        &self,
        session_id: &str,
        pinned: bool,
        anchor: Point<Pixels>,
    ) -> SidebarAction {
        SidebarAction::OpenOwnedContextMenu(session_id.to_owned(), pinned, anchor, self.clone())
    }
}

/// "Open in new tab". It stays in place, disabled with a note, when the chat already has a tab.
pub(crate) fn render_open_tab_row(
    session_id: &str,
    already_open: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    const ID: &str = "sidebar-ctx-open-tab";
    if !already_open {
        let action = SidebarAction::OpenSessionInNewTab(session_id.to_owned());
        return menu_row(
            ID,
            strings::SIDEBAR_ROW_OPEN_IN_NEW_TAB,
            Some(Icon::AppWindows),
            false,
            theme,
        )
        .debug_selector(|| ID.to_owned())
        .on_click(on_click_action(handler, action));
    }
    menu_row_base(theme)
        .id(ID)
        .debug_selector(|| "sidebar-ctx-open-tab-already".to_owned())
        .role(Role::MenuItem)
        .aria_label(strings::SIDEBAR_ROW_OPEN_IN_NEW_TAB_ALREADY_OPEN)
        .opacity(theme.opacity_disabled())
        .child(icon(
            Icon::AppWindows,
            spacing::PORTAL_ICON_SIZE,
            theme.text_tertiary(),
        ))
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .child(strings::SIDEBAR_ROW_OPEN_IN_NEW_TAB),
        )
        .child(
            div()
                .flex_none()
                .ml_auto()
                .pl(px(spacing::PORTAL_SPACE_COMPACT))
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_tertiary())
                .child(strings::SIDEBAR_ROW_ALREADY_OPEN),
        )
}

pub(crate) fn disabled_pin(
    menu_id: &'static str,
    label: &'static str,
    id: ElementId,
    theme: &Theme,
) -> wings_ui::menu_nav::NavRow {
    let row = menu_row_base(theme)
        .id(id)
        .debug_selector(|| "sidebar-ctx-pin-disabled".to_owned())
        .role(Role::MenuItem)
        .aria_label(label)
        .opacity(theme.opacity_disabled())
        .child(icon(
            Icon::Pin,
            spacing::PORTAL_ICON_SIZE,
            theme.text_tertiary(),
        ))
        .child(div().min_w_0().flex_shrink(1.0).child(label));
    wings_ui::menu_nav::disabled_item(menu_id, label, row)
}

/// Renders the sole `Unpin` item shown for an eligible pinned twin (`simplified-session-list.tsx:693`).
pub(crate) fn render_unpin_only_row(
    menu_id: &'static str,
    session_id: &str,
    owner: &SessionMenuOwner,
    (generation, seq, pending): (u64, u64, bool),
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> wings_ui::menu_nav::NavRow {
    let key =
        crate::context_menu::context_menu_collisions::owner_element_key(owner, generation, seq);
    let id = ElementId::NamedChild(ElementId::Name("sidebar-ctx-pin".into()).into(), key.into());
    if pending {
        return disabled_pin(menu_id, strings::SIDEBAR_ROW_UNPIN, id, theme);
    }
    let action = SidebarAction::UnpinOwnedSession {
        session_id: session_id.to_owned(),
        owner: owner.clone(),
        generation,
    };
    let row = menu_row(
        id,
        strings::SIDEBAR_ROW_UNPIN,
        Some(Icon::Pin),
        false,
        theme,
    )
    .debug_selector(|| "sidebar-ctx-pin".to_owned())
    .on_click(on_click_action(handler, action.clone()));
    let h = std::rc::Rc::clone(handler);
    wings_ui::menu_nav::item(
        menu_id,
        strings::SIDEBAR_ROW_UNPIN,
        theme.floating_hover(),
        move |w, cx| h(action.clone(), w, cx),
        row.into_any_element(),
    )
}

#[cfg(test)]
#[path = "context_menu_collision_scan_tests.rs"]
mod collision_scan_tests;
#[cfg(test)]
#[path = "context_menu_collision_tests.rs"]
mod collision_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_menu_owner_round_trips_row_scope_and_empty_check() {
        let empty = SessionMenuOwner {
            profile: Some("   ".into()),
            connection_id: None,
        };
        assert!(empty.is_empty());
        let row = ChatRowModel {
            id: "s-1".into(),
            profile: Some("beta".into()),
            connection_id: Some("lab".into()),
            ..Default::default()
        };
        let owner = SessionMenuOwner::from_row(&row);
        assert!(!owner.is_empty());
        let anchor = gpui::point(gpui::px(4.0), gpui::px(8.0));
        assert_eq!(
            owner.open_menu("s-1", true, anchor),
            SidebarAction::OpenOwnedContextMenu("s-1".into(), true, anchor, owner)
        );
    }
}
