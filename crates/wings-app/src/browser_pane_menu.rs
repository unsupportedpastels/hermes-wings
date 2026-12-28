//! Portal `···` More actions dropdown for the in-app Browser toolbar (`preview-browser-bar.tsx`).

use gpui::{
    Anchor, AppContext, Context, Div, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, point,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_shell::model::ToastTone;
use wings_tokens::generated::font_size as fs;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{deferred_anchored_menu, menu_row_base, menu_separator, menu_surface};
use wings_ui::menu_nav;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt};
use wings_ui::z_order::POPOVER;
use wings_webview::preview_host::PreviewWebViewHost;

use super::view::bar_button;
use super::{BrowserPaneError, open_current_external};
use crate::workspace::WingsWorkspace;

pub(super) struct BrowserPaneTooltip {
    pub(super) text: SharedString,
    pub(super) theme: Theme,
}

impl gpui::Render for BrowserPaneTooltip {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        use wings_tokens::generated::{line_height_px as lh, radius, spacing};
        div()
            .px(px(spacing::PORTAL_SPACE_TIGHT))
            .py(px(4.0))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .bg(self.theme.floating())
            .border_1()
            .border_color(self.theme.border_floating())
            .shadow(self.theme.shadow_floating())
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .text_size(px(fs::PORTAL_TYPE_META_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(self.theme.text_primary())
            .whitespace_nowrap()
            .child(self.text.clone())
    }
}

pub(super) fn open_external_tooltip(is_macos: bool) -> String {
    let key = if is_macos { "⌘⇧O" } else { "Ctrl+Shift+O" };
    format!("{} ({key})", s::PREVIEW_OPEN_IN_BROWSER)
}

const MENU_ID: &str = "browser-pane-more-menu";
const MENU_OFFSET_Y_PX: f32 = 4.0;

/// Renders the `···` toolbar button, toggling the anchored More actions menu.
pub(super) fn render_more_button(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let weak = cx.weak_entity();
    let weak_bounds = cx.weak_entity();
    let open = ws.browser_pane.extras.more_menu.is_some();
    let btn = bar_button(
        "browser-pane-more",
        Icon::MoreHorizontal,
        s::ASSISTANT_THREAD_MORE_ACTIONS,
        true,
        theme,
    )
    .on_click(move |ev, _, cx| {
        cx.stop_propagation();
        let click_pos = ev.position();
        let _ = weak.update(cx, |ws, cx| {
            let ex = &mut ws.browser_pane.extras;
            if ex.more_menu.take().is_none() {
                let anchor = ex.more_bounds.map_or(click_pos, |b| {
                    point(b.right(), b.bottom() + px(MENU_OFFSET_Y_PX))
                });
                ex.more_menu = Some(anchor);
            }
            cx.notify();
        });
    });
    let btn = if open {
        btn.bg(theme.control_hover())
            .text_color(theme.text_primary())
    } else {
        btn
    };
    div()
        .flex_none()
        .on_children_prepainted(move |bounds, _, cx| {
            if let Some(&rect) = bounds.first() {
                let _ = weak_bounds.update(cx, |ws, _| {
                    ws.browser_pane.extras.more_bounds = Some(rect);
                });
            }
        })
        .child(btn)
}

fn toggle_console(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    ws.browser_pane.extras.more_menu = None;
    ws.browser_pane.extras.console.open = !ws.browser_pane.extras.console.open;
    cx.notify();
}

/// Menu label matching what the click can actually do on the current platform backend.
pub(crate) fn devtools_menu_label(can_open: bool, on: bool) -> &'static str {
    match (can_open, on) {
        (true, true) => s::PREVIEW_WEB_HIDE_DEV_TOOLS,
        (true, false) => s::PREVIEW_WEB_OPEN_DEV_TOOLS,
        (false, true) => "Disable Inspect Element",
        (false, false) => "Allow Inspect Element",
    }
}

/// Follow-up notice shown only when enabling inspectability cannot open the inspector itself.
pub(crate) fn devtools_enabled_notice(
    can_open: bool,
    is_macos: bool,
) -> Option<(&'static str, &'static str)> {
    if can_open {
        return None;
    }
    let detail = if is_macos {
        "Right-click the page and choose Inspect Element, or open Safari's Develop menu."
    } else {
        "Right-click the page and choose Inspect Element."
    };
    Some(("Inspect Element enabled", detail))
}

/// Toggles native Web Inspector / DevTools inspectability via public backend API.
pub(crate) fn toggle_inspectable(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    ws.browser_pane.extras.more_menu = None;
    if !ws.browser_pane.host.is_open() {
        cx.notify();
        return;
    }
    let next = !ws.browser_pane.host.is_inspectable();
    ws.browser_pane.host.set_inspectable(next);
    if next
        && let Some((title, detail)) = devtools_enabled_notice(
            PreviewWebViewHost::can_open_devtools_window(),
            cfg!(target_os = "macos"),
        )
    {
        ws.push_toast(title, Some(detail.to_owned()), ToastTone::Neutral);
    }
    cx.notify();
}

fn build_row(
    id: &'static str,
    kind: Icon,
    label: &'static str,
    enabled: bool,
    theme: &Theme,
) -> gpui::Stateful<Div> {
    let ink = if enabled {
        theme.text_primary()
    } else {
        theme.text_quaternary()
    };
    let glyph_ink = if enabled {
        theme.text_secondary()
    } else {
        theme.text_quaternary()
    };
    let row = menu_row_base(theme)
        .id(id)
        .debug_selector(move || id.to_owned())
        .w_full()
        .text_color(ink)
        .child(icon(kind, 13.0, glyph_ink))
        .child(div().flex_1().min_w_0().truncate().child(label));
    if enabled { row.cursor_pointer() } else { row }
}

/// Attaches the deferred `···` dropdown menu when open.
pub(super) fn attach_more_menu(
    ws: &WingsWorkspace,
    root: Div,
    active_url: &str,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let Some(pos) = ws.browser_pane.extras.more_menu else {
        return root;
    };
    let weak_out = cx.weak_entity();
    let can_ext =
        !active_url.is_empty() && ws.browser_pane.error != Some(BrowserPaneError::Blocked);
    let advanced = !crate::interface_mode::is_simple(cx);
    let console_open = ws.browser_pane.extras.console.open;
    let inspectable = ws.browser_pane.host.is_inspectable();
    let host_open = ws.browser_pane.host.is_open();

    let mut surface = menu_surface(theme)
        .min_w(px(208.0))
        .debug_selector(|| MENU_ID.to_owned())
        .on_mouse_down_out(move |_, _, cx| {
            let _ = weak_out.update(cx, |ws, cx| {
                if ws.browser_pane.extras.more_menu.take().is_some() {
                    cx.notify();
                }
            });
        });

    let (w_ext, w_ext_nav) = (cx.weak_entity(), cx.weak_entity());
    let (tip_theme, tip_text) = (
        *theme,
        SharedString::from(open_external_tooltip(cfg!(target_os = "macos"))),
    );
    let ext_row = build_row(
        "browser-more-open-external",
        Icon::ExternalLink,
        s::PREVIEW_OPEN_IN_BROWSER,
        can_ext,
        theme,
    )
    .timed_tooltip(TipKind::Default, move |_, cx| {
        cx.new(|_| BrowserPaneTooltip {
            text: tip_text.clone(),
            theme: tip_theme,
        })
        .into()
    });
    surface = if can_ext {
        let ext_row = ext_row.on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = w_ext.update(cx, |ws, cx| {
                ws.browser_pane.extras.more_menu = None;
                open_current_external(ws, cx);
                cx.notify();
            });
        });
        surface.child(menu_nav::item(
            MENU_ID,
            s::PREVIEW_OPEN_IN_BROWSER,
            theme.floating_hover(),
            move |_, cx| {
                let _ = w_ext_nav.update(cx, |ws, cx| {
                    ws.browser_pane.extras.more_menu = None;
                    open_current_external(ws, cx);
                    cx.notify();
                });
            },
            ext_row,
        ))
    } else {
        surface.child(ext_row)
    };

    if advanced {
        surface = surface.child(menu_separator(theme)).child(
            div()
                .debug_selector(|| "preview-browser-developer".to_owned())
                .px(px(8.0))
                .py(px(4.0))
                .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_tertiary())
                .child("Developer"),
        );

        let con_label = if console_open {
            s::PREVIEW_WEB_HIDE_CONSOLE
        } else {
            s::PREVIEW_WEB_SHOW_CONSOLE
        };
        let (w_con, w_con_nav) = (cx.weak_entity(), cx.weak_entity());
        let con_row = build_row(
            "browser-more-console",
            Icon::Terminal,
            con_label,
            true,
            theme,
        )
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = w_con.update(cx, toggle_console);
        });
        surface = surface.child(menu_nav::item(
            MENU_ID,
            con_label,
            theme.floating_hover(),
            move |_, cx| {
                let _ = w_con_nav.update(cx, toggle_console);
            },
            con_row,
        ));

        let dev_label =
            devtools_menu_label(PreviewWebViewHost::can_open_devtools_window(), inspectable);
        let (w_dev, w_dev_nav) = (cx.weak_entity(), cx.weak_entity());
        let dev_row = build_row(
            "browser-more-devtools",
            Icon::Bug,
            dev_label,
            host_open,
            theme,
        );
        surface = if host_open {
            let dev_row = dev_row.on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = w_dev.update(cx, toggle_inspectable);
            });
            surface.child(menu_nav::item(
                MENU_ID,
                dev_label,
                theme.floating_hover(),
                move |_, cx| {
                    let _ = w_dev_nav.update(cx, toggle_inspectable);
                },
                dev_row,
            ))
        } else {
            surface.child(dev_row)
        };
    }

    let surface = menu_nav::shell(MENU_ID, surface);
    let menu = deferred_anchored_menu(Anchor::TopRight, pos, None, surface, POPOVER);
    root.child(menu.into_any_element())
}
