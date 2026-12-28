//! "Chat database is damaged" above the chats (`SidebarStorageCorruptNotice`,
//! `section-states.tsx:116`). A damaged file thins out the list below it, which reads as deleted
//! chats. It stays while the gateway reports it; there is nothing to dismiss.
use gpui::{
    Div, InteractiveElement, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled,
    div,
};
use wings_i18n::generated::{function_signature, strings as s};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;

use crate::model::{SidebarAction, SidebarActionHandler, on_click_action};

const COMMAND: &str = "hermes sessions recover --source <state.db> --inspect-only";

pub(crate) fn render_damaged_notice(
    agents: &[String],
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    if agents.is_empty() {
        return None;
    }
    let body = function_signature("sidebar.storageCorrupt.body").unwrap_or_default();
    let body = body.split_once("=> ").map_or(body, |(_, text)| text);
    let body = body.replace("{profiles}", &agents.join(", "));
    let hover = theme.control_hover();
    let guide = div()
        .id("sidebar-recovery-guide")
        .debug_selector(|| "sidebar-recovery-guide".to_owned())
        .role(Role::Link)
        .aria_label(s::SIDEBAR_STORAGE_CORRUPT_GUIDE)
        .focusable()
        .tab_stop(true)
        .flex()
        .items_center()
        .gap(px(6.0))
        .ml(px(-4.0))
        .px(px(6.0))
        .h(px(26.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .focus_visible({
            let ring = theme.focus_ring();
            move |st| st.border_color(ring)
        })
        .on_click(on_click_action(handler, SidebarAction::OpenRecoveryGuide))
        .child(icon(Icon::ExternalLink, 12.0, theme.text_secondary()))
        .child(s::SIDEBAR_STORAGE_CORRUPT_GUIDE);
    let text = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(4.0))
        .text_color(theme.text_secondary())
        .child(
            div()
                .text_color(theme.text_danger())
                .font_weight(Theme::weight_semibold())
                .child(s::SIDEBAR_STORAGE_CORRUPT_TITLE),
        )
        .child(div().w_full().child(SharedString::from(body)))
        .child(div().w_full().child(s::SIDEBAR_STORAGE_CORRUPT_ACTION))
        .child(div().w_full().font_family(FONT_MONO).child(COMMAND))
        .child(guide);
    let card = div()
        .flex()
        .items_start()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.text_danger().opacity(0.4))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(16.0))
        .debug_selector(|| "storage-corrupt-notice".to_owned())
        .child(icon(Icon::Warning, 14.0, theme.text_danger()))
        .child(text);
    let gutter = px(spacing::PORTAL_SIDEBAR_GUTTER);
    Some(
        div()
            .flex_none()
            .w_full()
            .px(gutter)
            .pb(px(8.0))
            .child(card),
    )
}
