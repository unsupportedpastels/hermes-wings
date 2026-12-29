//! A running row at every sidebar width, and what a screen reader says for it.
use std::rc::Rc;

use gpui::{Bounds, Context, IntoElement, Pixels, Render, TestAppContext, Window, div, size};
use gpui::{ParentElement as _, Styled as _, VisualTestContext};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::spoken_name;
use crate::model::{ChatRowModel, SessionDotState as Dot, SidebarActionHandler};
use crate::rows::render_chat_row_with_handler;

struct Row(ChatRowModel);

impl Render for Row {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
        let theme = Theme::dark();
        let row = render_chat_row_with_handler(&self.0, "chats", 0, 0, false, &theme, &handler);
        div().size_full().flex().flex_col().child(row)
    }
}

fn running(label: &str) -> ChatRowModel {
    ChatRowModel {
        id: "busy".into(),
        title: "A chat with a very long title that no sidebar has the room to show".into(),
        dot_state: Dot::Working,
        status_label: Some(label.into()),
        ..ChatRowModel::default()
    }
}

/// Where the row and its label are in a window `width` wide.
fn drawn(cx: &mut TestAppContext, label: &str, width: f32) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let row = running(label);
    let window = cx.open_window(size(px(width), px(60.0)), |_, _| Row(row));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    let row = vcx.debug_bounds("sidebar-chat-row-busy").expect("row");
    let label = vcx.debug_bounds("sidebar-row-status").expect("label");
    (row, label)
}

#[gpui::test]
fn the_number_of_subagents_is_never_cut_short(cx: &mut TestAppContext) {
    for label in ["Working", "10 subagents", "128 subagents"] {
        let (_, roomy) = drawn(cx, label, 600.0);
        for width in [320.0, 220.0, 180.0, 150.0] {
            let (row, at) = drawn(cx, label, width);
            assert_eq!(at.size.width, roomy.size.width, "{label} at {width}");
            assert!(at.right() <= row.right(), "{label} at {width}");
            assert!(at.left() > row.left() + px(20.0), "{label} at {width}");
        }
    }
}

#[test]
fn a_running_chat_is_spoken_with_its_number() {
    let mut row = running("8 subagents");
    row.title = "Scan".into();
    assert_eq!(spoken_name(&row), "Scan, 8 subagents");
    row.status_label = None;
    assert_eq!(spoken_name(&row), "Scan, Working");
    row.dot_state = Dot::Idle;
    assert_eq!(spoken_name(&row), "Scan");
}
