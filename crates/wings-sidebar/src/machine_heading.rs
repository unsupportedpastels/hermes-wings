//! Heading of the connected machine.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, Div, InteractiveElement, MouseButton, ParentElement, Stateful, StatefulInteractiveElement,
    Styled, Window, div,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;

use super::{
    DEVICE_ACTION_HEIGHT_PX, DEVICE_CARET_WIDTH_PX, DEVICE_ROW_GAP_PX, fleet_machine,
    gateway_right_click, host_status_presentation,
};
use crate::model::{
    HostConnectionState, SidebarAction, SidebarActionHandler, SidebarStyle, on_click_action,
};
use crate::style::render_machine_status_slot;

/// Builds the `SimplifiedGatewayHeader` row (`portal-sidebar.css:1265-1458,1923-1934`).
pub(crate) fn render_gateway_header_with_style(
    host: String,
    status: HostConnectionState,
    open: bool,
    style: SidebarStyle,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let metrics = style.metrics();
    let hover_bg = theme.sidebar_hover();
    let (tone, host_ink, status_label, tone_key) = host_status_presentation(status, theme);
    let show_status = metrics.show_host_status_label(status);
    let add_button = icon_button(
        "sidebar-device-new-agent",
        Icon::Plus,
        spacing::PORTAL_ICON_SIZE,
        DEVICE_ACTION_HEIGHT_PX,
        theme,
    )
    .debug_selector(|| "sidebar-device-new-agent".to_owned())
    .on_click(on_click_action(handler, SidebarAction::NewAgent));
    let caret = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    let toggle_action = SidebarAction::ToggleGateway;
    let menu_handler = Rc::clone(handler);
    let open_menu = move |anchor, window: &mut Window, cx: &mut App| {
        let connection_id = None;
        let action = SidebarAction::OpenGatewayMenu {
            connection_id,
            anchor,
        };
        menu_handler(action, window, cx);
    };
    fleet_machine::heading_group(div().id("sidebar-gateway-heading"))
        .flex_none()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(metrics.machine_head_h))
        .gap(px(spacing::PORTAL_DEVICE_HEADING_GAP))
        .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
        .rounded(px(radius::PORTAL_SIDEBAR_MACHINE_RADIUS))
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(|| "sidebar-gateway-heading".to_owned())
        .child(
            div()
                .id("sidebar-machine-row")
                .flex_1()
                .min_w_0()
                .min_h(px(metrics.machine_head_h))
                .flex()
                .items_center()
                .gap(px(DEVICE_ROW_GAP_PX))
                .pr(px(4.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Right, gateway_right_click(handler, None))
                .on_click(on_click_action(handler, toggle_action.clone()))
                .child(
                    div()
                        .flex_none()
                        .size(px(spacing::PORTAL_DEVICE_DOT))
                        .rounded(px(radius::PORTAL_SIDEBAR_AGENT_AVATAR_RADIUS))
                        .bg(tone),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                        // portal-sidebar.css:1012: `--portal-sidebar-row-weight` (500).
                        .font_weight(Theme::weight_regular())
                        .text_color(host_ink)
                        .debug_selector(|| "sidebar-host-label".to_owned())
                        .child(host),
                ),
        )
        .child(fleet_machine::status_menu_button(
            "sidebar-host-menu".into(),
            render_machine_status_slot(
                if show_status { status_label } else { "" },
                tone,
                format!("sidebar-host-status-{tone_key}"),
                DEVICE_ACTION_HEIGHT_PX,
                false,
            ),
            false,
            theme,
            open_menu,
        ))
        .child(add_button)
        .child(
            div()
                .id("sidebar-device-caret")
                .flex_none()
                .w(px(DEVICE_CARET_WIDTH_PX))
                .h(px(DEVICE_ACTION_HEIGHT_PX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .text_color(theme.sidebar_meta())
                .cursor_pointer()
                .on_click(on_click_action(handler, toggle_action))
                .child(icon(caret, spacing::PORTAL_ICON_SIZE, theme.sidebar_meta())),
        )
}
