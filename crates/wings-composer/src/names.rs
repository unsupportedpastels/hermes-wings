//! Names, roles and Tab stops for the message box's own buttons, menus and lists.

use gpui::accesskit::Role;
use gpui::{Div, InteractiveElement, SharedString, Stateful, StatefulInteractiveElement, Styled};
use wings_ui::Theme;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use crate::toolbar::build_voice_tooltip;

pub(crate) trait Named: Sized {
    /// A button a screen reader calls `name`. While `enabled`, Tab reaches it.
    fn button_name(self, name: impl Into<SharedString>, enabled: bool, theme: &Theme) -> Self;

    /// The same, with `name` as its tooltip (`TipKind::Default`).
    fn named(self, name: impl Into<SharedString>, enabled: bool, theme: &Theme) -> Self;

    /// The same, with `name` as a hoverable tooltip (`TipKind::Hoverable`).
    fn named_hoverable(self, name: impl Into<SharedString>, enabled: bool, theme: &Theme) -> Self;
}

impl Named for Stateful<Div> {
    fn button_name(mut self, name: impl Into<SharedString>, enabled: bool, theme: &Theme) -> Self {
        let button = |el: Self| el.role(Role::Button).aria_label(name);
        if !enabled {
            return button(self);
        }
        let ring = theme.focus_ring();
        let style = self.style();
        let (bordered, sized) = (
            style.border_widths.top.is_some(),
            style.size.width.is_some(),
        );
        let el = button(self)
            .tab_index(0)
            .focus_visible(move |s| s.border_color(ring));
        if bordered {
            return el;
        }
        let el = el.border_1().border_color(theme.transparent());
        // The ring's border must not move what is beside a button that fits its text.
        if sized { el } else { el.mx(px(-1.0)) }
    }

    fn named(self, name: impl Into<SharedString>, enabled: bool, theme: &Theme) -> Self {
        let (name, tip) = (name.into(), *theme);
        let label = name.clone();
        self.button_name(name, enabled, theme)
            .timed_tooltip(TipKind::Default, move |_, cx| {
                build_voice_tooltip(label.clone(), tip, cx)
            })
    }

    fn named_hoverable(self, name: impl Into<SharedString>, enabled: bool, theme: &Theme) -> Self {
        let (name, tip) = (name.into(), *theme);
        let label = name.clone();
        self.button_name(name, enabled, theme)
            .timed_tooltip(TipKind::Hoverable, move |_, cx| {
                build_voice_tooltip(label.clone(), tip, cx)
            })
    }
}
