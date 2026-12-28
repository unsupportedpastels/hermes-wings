//! Small items plugins add to native rows: a word, a dot, a menu row. Plain data only.
//!
//! The plugin host replaces the whole set; rows read it while they are drawn.

use crate::scale::px;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{AnyElement, InteractiveElement, IntoElement, ParentElement, Styled, div, rgb};
use wings_tokens::generated::{font_size, spacing};

use crate::Theme;

/// One item, addressed the way the plugin host document knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginMark {
    pub plugin: String,
    pub id: String,
    pub text: String,
    /// Second line, or the words shown on hover.
    pub detail: String,
    /// A plain dot when there is no text.
    pub color: Option<[u8; 3]>,
    pub clickable: bool,
}

/// What plugins say about one model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelNote {
    pub icon: String,
    pub badge: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginMarks {
    /// Rows of the composer's Attach menu.
    pub attach: Vec<PluginMark>,
    /// By the chat row's durable id.
    pub row_leading: HashMap<String, Vec<PluginMark>>,
    pub row_trailing: HashMap<String, Vec<PluginMark>>,
    /// By provider and model id.
    pub models: HashMap<(String, String), ModelNote>,
}

thread_local! {
    static CURRENT: RefCell<Rc<PluginMarks>> = RefCell::default();
}

pub fn current() -> Rc<PluginMarks> {
    CURRENT.with(|marks| Rc::clone(&marks.borrow()))
}

/// Replaces the set. Returns whether anything changed.
pub fn replace(next: PluginMarks) -> bool {
    CURRENT.with(|marks| {
        let changed = **marks.borrow() != next;
        if changed {
            *marks.borrow_mut() = Rc::new(next);
        }
        changed
    })
}

/// Longest text of a row decoration, so it never pushes the title out.
const ROW_TEXT_MAX_PX: f32 = 72.0;

/// The decorations of the chat row `id`, before or after its title.
pub fn row_marks(id: &str, leading: bool, theme: &Theme) -> Vec<AnyElement> {
    let marks = current();
    let side = if leading {
        &marks.row_leading
    } else {
        &marks.row_trailing
    };
    let draw = |mark: &PluginMark| {
        let size = px(spacing::PORTAL_SIDEBAR_DOT);
        let base = div()
            .flex_none()
            .debug_selector(|| "plugin-row-mark".to_owned());
        match mark.color.filter(|_| mark.text.is_empty()) {
            Some([r, g, b]) => {
                let color = rgb(u32::from_be_bytes([0, r, g, b]));
                base.size(size).rounded_full().bg(color)
            }
            None => base
                .max_w(px(ROW_TEXT_MAX_PX))
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .text_color(theme.text_tertiary())
                .child(mark.text.clone()),
        }
        .into_any_element()
    };
    side.get(id).into_iter().flatten().map(draw).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_set_replaces_the_old_one() {
        let mark = PluginMark {
            text: "VIP".into(),
            ..PluginMark::default()
        };
        let mut next = PluginMarks::default();
        next.row_trailing.insert("s".into(), vec![mark]);
        assert!(replace(next.clone()) && !replace(next));
        let theme = Theme::default();
        assert_eq!(row_marks("s", false, &theme).len(), 1);
        assert!(row_marks("s", true, &theme).is_empty());
        assert!(replace(PluginMarks::default()));
        assert!(row_marks("s", false, &theme).is_empty());
    }
}
