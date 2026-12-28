//! Deferred full-viewport zoom/copy overlay for rendered Mermaid and SVG diagrams.

use std::cell::RefCell;
use std::sync::Arc;
use wings_ui::scale::{design, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Corners, Div, Element, ElementId, GlobalElementId,
    Image, ImageFormat, InspectorElementId, InteractiveElement, IntoElement, LayoutId, MouseButton,
    ParentElement, Pixels, SharedString, Stateful, StatefulInteractiveElement, Style, Styled,
    Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::z_order::{LIGHTBOX, LIGHTBOX_BACKDROP, deferred_layer};

use crate::message_actions::action_tooltip_view;
use crate::model::{ActionHandler, TranscriptAction, on_click_action};

use super::cache::RenderedDiagram;

const ZOOM_MIN: f32 = 0.25;
const ZOOM_MAX: f32 = 4.0;
const ZOOM_STEP: f32 = 1.25;
const CARD_W_RATIO: f32 = 0.90;
const CARD_H_RATIO: f32 = 0.85;
const CARD_MAX_W: f32 = 1440.0;
const CARD_MAX_H: f32 = 960.0;
const STAGE_PAD: f32 = 20.0;
/// Height of the button row below the diagram.
const TOOLS_H: f32 = 58.0;

/// The open diagram. It holds its own copy of what it shows, so it stays up when the message it
/// came from scrolls out of the rendered part of the transcript.
#[derive(Clone)]
struct ModalState {
    key: String,
    source: String,
    diag: Arc<RenderedDiagram>,
    zoom: f32,
}

thread_local! {
    static MODAL: RefCell<Option<ModalState>> = const { RefCell::new(None) };
}

pub(crate) fn is_modal_open() -> bool {
    MODAL.with(|m| m.borrow().is_some())
}

pub(crate) fn close_modal() -> bool {
    MODAL.with(|m| m.borrow_mut().take().is_some())
}

pub(crate) fn open_modal(
    key: &str,
    source: &str,
    diag: &Arc<RenderedDiagram>,
    window: &mut Window,
) {
    MODAL.with(|m| {
        *m.borrow_mut() = Some(ModalState {
            key: key.to_owned(),
            source: source.to_owned(),
            diag: Arc::clone(diag),
            zoom: 1.0,
        });
    });
    window.refresh();
}

/// Swaps in a fresh rendering of the open diagram, for example after a theme change.
pub(crate) fn refresh_modal(key: &str, source: &str, diag: &Arc<RenderedDiagram>) {
    MODAL.with(|m| {
        if let Some(state) = m.borrow_mut().as_mut()
            && state.key == key
            && state.source == source
        {
            state.diag = Arc::clone(diag);
        }
    });
}

fn set_modal_zoom(delta: f32, reset: bool, window: &mut Window) {
    MODAL.with(|m| {
        if let Some(state) = m.borrow_mut().as_mut() {
            state.zoom = if reset {
                1.0
            } else {
                (state.zoom * delta).clamp(ZOOM_MIN, ZOOM_MAX)
            };
        }
    });
    window.refresh();
}

fn modal_tool_btn(
    id: ElementId,
    glyph: Icon,
    tooltip: &'static str,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.control_hover();
    let hover_ink = theme.text_primary();
    let rest_ink = theme.text_secondary();
    let tip_theme = *theme;
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(30.0))
        .rounded(px(999.0))
        .text_color(rest_ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            action_tooltip_view(tooltip, tip_theme, cx)
        })
        .child(icon(glyph, 14.0, rest_ink))
}

/// Backdrop and dialog of the open diagram, to be mounted on the window root.
pub(crate) fn render_modal(
    theme: &Theme,
    window: &Window,
    handler: &ActionHandler,
) -> Option<(AnyElement, AnyElement)> {
    let ModalState {
        source, diag, zoom, ..
    } = MODAL.with(|m| m.borrow().clone())?;
    let id_prefix = "transcript";
    let view = window.viewport_size();
    let card_w = (design(view.width) * CARD_W_RATIO).min(CARD_MAX_W);
    let card_h = (design(view.height) * CARD_H_RATIO).min(CARD_MAX_H);
    // 100% shows the whole diagram, never enlarged.
    let fit = ((card_w - STAGE_PAD * 2.0) / diag.logical_width.max(1.0))
        .min((card_h - STAGE_PAD * 2.0 - TOOLS_H) / diag.logical_height.max(1.0))
        .clamp(0.05, 1.0);
    let backdrop = div()
        .id("transcript-diagram-backdrop")
        .debug_selector(|| "transcript-diagram-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(theme.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            cx.stop_propagation();
            if close_modal() {
                window.refresh();
            }
        });

    let zoom_out = modal_tool_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-zout"))),
        Icon::ZoomOut,
        strings::DESKTOP_ZOOM_OUT,
        theme,
    )
    .on_click(|_, window, cx| {
        cx.stop_propagation();
        set_modal_zoom(1.0 / ZOOM_STEP, false, window);
    });
    let zoom_reset = modal_tool_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-zrst"))),
        Icon::UpdatesSync,
        strings::DESKTOP_RESET_ZOOM,
        theme,
    )
    .on_click(|_, window, cx| {
        cx.stop_propagation();
        set_modal_zoom(1.0, true, window);
    });
    let zoom_in = modal_tool_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-zin"))),
        Icon::ZoomIn,
        strings::DESKTOP_ZOOM_IN,
        theme,
    )
    .on_click(|_, window, cx| {
        cx.stop_propagation();
        set_modal_zoom(ZOOM_STEP, false, window);
    });
    let png_for_copy = Arc::clone(&diag.png_bytes);
    let copy_img = modal_tool_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-cpimg"))),
        Icon::Copy,
        strings::CONTEXT_MENU_IMAGE_COPY_IMAGE,
        theme,
    )
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        let img = Image::from_bytes(ImageFormat::Png, png_for_copy.to_vec());
        cx.write_to_clipboard(ClipboardItem::new_image(&img));
    });
    let copy_code = modal_tool_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-cpcode"))),
        Icon::Code,
        strings::ASSISTANT_TOOL_COPY_CODE,
        theme,
    )
    .on_click(on_click_action(handler, TranscriptAction::CopyCode(source)));
    let close_btn = modal_tool_btn(
        ElementId::Name(SharedString::from(format!("{id_prefix}-diag-close"))),
        Icon::Close,
        strings::COMMON_CLOSE,
        theme,
    )
    .debug_selector(|| "transcript-diagram-close".to_owned())
    .on_click(|_, window, cx| {
        cx.stop_propagation();
        if close_modal() {
            window.refresh();
        }
    });

    let divider = || {
        div()
            .w(px(1.0))
            .h(px(18.0))
            .mx(px(2.0))
            .bg(theme.border_hairline())
    };
    let pct_label = format!("{}%", (zoom * 100.0).round() as u32);
    let pill = div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .p(px(4.0))
        .rounded(px(999.0))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .child(zoom_out)
        .child(
            div()
                .px(px(6.0))
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_secondary())
                .child(SharedString::from(pct_label)),
        )
        .child(zoom_reset)
        .child(zoom_in)
        .child(divider())
        .child(copy_img)
        .child(copy_code)
        .child(divider())
        .child(close_btn);

    let stage_w = (diag.logical_width * fit * zoom).max(32.0);
    let stage_h = (diag.logical_height * fit * zoom).max(32.0);
    let scroll = div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-diag-mscroll"
        ))))
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_scroll()
        .flex()
        .p(px(STAGE_PAD))
        // Automatic margins center a small diagram and keep all of a large one reachable.
        .child(div().flex_none().m_auto().child(ModalDiagramImage {
            diag,
            width: stage_w,
            height: stage_h,
        }));

    let card = div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-diag-modal"
        ))))
        .flex()
        .flex_col()
        .debug_selector(|| "transcript-diagram-modal".to_owned())
        .w(px(card_w))
        .h(px(card_h))
        .rounded(px(radius::RADIUS_LG))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(scroll)
        .child(
            div()
                .flex_none()
                .flex()
                .justify_center()
                .pb(px(12.0))
                .pt(px(4.0))
                .child(pill),
        );

    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(card);

    Some((
        deferred_layer(backdrop, LIGHTBOX_BACKDROP).into_any_element(),
        deferred_layer(sheet, LIGHTBOX).into_any_element(),
    ))
}

/// Fixed-size raster painter used inside the scrollable zoom overlay.
struct ModalDiagramImage {
    diag: Arc<RenderedDiagram>,
    width: f32,
    height: f32,
}

impl Element for ModalDiagramImage {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = px(self.width).into();
        style.size.height = px(self.height).into();
        style.flex_shrink = 0.0;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        let _ = window.paint_image(
            bounds,
            bounds,
            Corners::default(),
            Arc::clone(&self.diag.image),
            0,
            false,
        );
    }
}
