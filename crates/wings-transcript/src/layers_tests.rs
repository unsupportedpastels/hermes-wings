//! What floats over the chat stays below menus and dialogs.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{Context, Modifiers, TestAppContext, VisualTestContext, Window, div, point, px, size};
use wings_ui::Theme;
use wings_ui::z_order::{self, deferred_layer};

use crate::widgets::optional_scroll_pill;

type Hits = Rc<RefCell<Vec<&'static str>>>;

struct Page {
    menu: Option<usize>,
    hits: Hits,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (pill, menu) = (Rc::clone(&self.hits), Rc::clone(&self.hits));
        let handler: crate::model::ActionHandler =
            Rc::new(move |_, _, _| pill.borrow_mut().push("pill"));
        let pill = optional_scroll_pill(Some(1), None, true, None, &Theme::dark(), &handler);
        let chat = div().id("chat").size_full().overflow_y_scroll();
        let menu = self.menu.map(|layer| {
            let open = div().id("menu").absolute().inset_0().occlude();
            let open = open.on_click(move |_, _, _| menu.borrow_mut().push("menu"));
            deferred_layer(open, layer)
        });
        // The menu comes first, so a tie would put the pill on top of it.
        let page = div().size_full().relative().children(menu);
        page.child(chat.child(div().h(px(2000.0)).flex_none()).children(pill))
    }
}

#[gpui::test]
fn menus_and_dialogs_cover_the_new_messages_pill(cx: &mut TestAppContext) {
    for (menu, want) in [
        (None, "pill"),
        (Some(z_order::POPOVER_BACKDROP), "menu"),
        (Some(z_order::POPOVER), "menu"),
        (Some(z_order::MODAL_CONTENT), "menu"),
    ] {
        let hits = Hits::default();
        let seen = Rc::clone(&hits);
        let area = size(px(420.0), px(300.0));
        let win = cx.open_window(area, |_, _| Page { menu, hits: seen });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        let y = 300.0 - crate::widgets::SCROLL_TO_BOTTOM_BOTTOM_INSET_PX - 8.0;
        vcx.simulate_click(point(px(210.0), px(y)), Modifiers::default());
        assert_eq!(*hits.borrow(), [want], "{menu:?}");
    }
}

#[test]
fn everything_that_floats_over_the_chat_is_below_menus() {
    for layer in [
        crate::timeline::TIMELINE_LAYER_PRIORITY,
        crate::timeline::TIMELINE_TOOLTIP_PRIORITY,
        crate::scrollbar::SCROLLBAR_LAYER_PRIORITY,
        crate::find::FIND_BAR_LAYER_PRIORITY,
        z_order::STAGE_OVERLAY,
    ] {
        assert!(layer < z_order::POPOVER.min(z_order::MODAL));
    }
}
