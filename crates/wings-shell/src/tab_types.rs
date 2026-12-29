//! What the tab menu offers and where dragged tabs can go.

use gpui::{Hsla, WindowId};

/// Submenus of the tab menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabSubmenu {
    Color,
    Project,
}

/// What the tab menu offers for its chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabChat {
    pub unread: bool,
    pub pinned: bool,
    /// The colors to pick from, and the one that is set.
    pub colors: Vec<Hsla>,
    pub color: Option<usize>,
    /// Project names, with a mark on the one the chat is in.
    pub projects: Vec<(String, bool)>,
    pub open: Option<TabSubmenu>,
    /// True when the tab is an agent's canonical Bot Chat (Desktop omits Rename).
    pub canonical_bot: bool,
    /// Present for canonical Bot Chat tabs in Advanced mode: `true` means name is hidden.
    pub agent_name_compact: Option<bool>,
}

/// Where dragged tabs were let go. `before` names the tab that follows them.
#[derive(Clone, Debug, PartialEq)]
pub enum TabDrop {
    Group(crate::tab_drag::GroupDrop),
    Here {
        before: Option<String>,
    },
    Window {
        window: WindowId,
        before: Option<String>,
    },
    /// Outside every window, at this place on the screen when that is known.
    Outside(Option<(f32, f32)>),
    /// On the chat: the dragged chat becomes a link in the message.
    Chat,
}
