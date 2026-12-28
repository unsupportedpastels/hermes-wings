//! A question before something that cannot be undone (`components/ui/confirm-dialog.tsx`): a dimmed
//! window, a large title, and Cancel beside the red button. It opens on Cancel.
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, Deferred, Div, ElementId, FocusHandle, FontWeight, InteractiveElement, KeyDownEvent,
    MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::colors::{
    PORTAL_SURFACE_DANGER_SOLID, PORTAL_SURFACE_ELEVATED, PORTAL_TEXT_ON_DANGER,
};
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::tracked_text::TrackedDisplayText;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

const WIDTH_PX: f32 = 448.0;
const PAD_PX: f32 = 24.0;
const BUTTON_HEIGHT_PX: f32 = 44.0;

/// Focus of the two buttons.
#[derive(Clone)]
pub struct ConfirmFocus {
    pub cancel: FocusHandle,
    pub accept: FocusHandle,
}

impl ConfirmFocus {
    pub fn new(cx: &mut App) -> Self {
        Self {
            cancel: cx.focus_handle(),
            accept: cx.focus_handle(),
        }
    }
}

/// The words of the question.
pub struct ConfirmCopy {
    pub title: &'static str,
    pub body: &'static str,
    pub accept: &'static str,
}

type Reply = Rc<dyn Fn(bool, &mut Window, &mut App)>;

fn button(
    agree: bool,
    label: &'static str,
    focus: &FocusHandle,
    t: &Theme,
    reply: &Reply,
) -> RevealBar {
    let id = if agree {
        "confirm-accept"
    } else {
        "confirm-cancel"
    };
    let face = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .items_center()
        .h(px(BUTTON_HEIGHT_PX))
        .px(px(15.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .font_weight(Theme::weight_semibold())
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .cursor_pointer();
    let face = if agree {
        let danger = t.token_color("portal-surface-danger-solid", PORTAL_SURFACE_DANGER_SOLID);
        face.border_color(danger)
            .bg(danger)
            .text_color(t.token_color("portal-text-on-danger", PORTAL_TEXT_ON_DANGER))
            .hover(move |st| st.bg(danger.opacity(0.9)))
    } else {
        let hover = t.control_hover();
        face.border_color(t.border_control())
            .bg(t.control())
            .text_color(t.text_primary())
            .hover(move |st| st.bg(hover))
    };
    let (click, key) = (Rc::clone(reply), Rc::clone(reply));
    let face = face
        .on_click(move |_, window, cx| click(agree, window, cx))
        .child(label);
    let button = RevealButton::host(id, label, face, move |_, window, cx| key(agree, window, cx));
    RevealBar::new(
        (ElementId::from(id), "bar"),
        id,
        div().flex_none().flex(),
        t,
    )
    .always_shown()
    .button(button.focus(focus))
}

/// The question over the whole window. `reply` hears true only from the red button.
pub fn render_confirm(
    copy: &ConfirmCopy,
    focus: &ConfirmFocus,
    t: &Theme,
    reply: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> [Deferred; 2] {
    let reply: Reply = Rc::new(reply);
    let (outside, escape, keys) = (Rc::clone(&reply), Rc::clone(&reply), focus.clone());
    let header = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .font_family(wings_ui::faces::display())
                .font_weight(FontWeight::NORMAL)
                .text_size(px(30.0))
                .line_height(px(33.0))
                .text_color(t.text_primary())
                .child(TrackedDisplayText::new(copy.title, -1.0)),
        )
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(19.6))
                .text_color(t.text_secondary())
                .child(copy.body),
        );
    let card = div()
        .debug_selector(|| "confirm-dialog".to_owned())
        .w_full()
        .max_w(px(WIDTH_PX))
        .flex()
        .flex_col()
        .gap(px(PAD_PX))
        .p(px(PAD_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(t.token_color("portal-surface-elevated", PORTAL_SURFACE_ELEVATED))
        .border_1()
        .border_color(t.border_edge())
        .shadow(t.shadow_floating())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(header)
        .child(footer(copy, focus, t, &reply));
    let backdrop = div()
        .id("confirm-backdrop")
        .debug_selector(|| "confirm-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(t.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            outside(false, window, cx);
        });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.0))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            match event.keystroke.key.as_str() {
                "escape" => escape(false, window, cx),
                // Tab stays inside the question.
                "tab" if keys.cancel.is_focused(window) => window.focus(&keys.accept, cx),
                "tab" => window.focus(&keys.cancel, cx),
                _ => return,
            }
            cx.stop_propagation();
        })
        .child(card);
    [
        deferred_layer(backdrop, MODAL_BACKDROP),
        deferred_layer(sheet, MODAL_CONTENT),
    ]
}

fn footer(copy: &ConfirmCopy, focus: &ConfirmFocus, t: &Theme, reply: &Reply) -> Div {
    div()
        .flex()
        .justify_end()
        .gap(px(8.0))
        .pt(px(8.0))
        .child(button(false, s::COMMON_CANCEL, &focus.cancel, t, reply))
        .child(button(true, copy.accept, &focus.accept, t, reply))
}
