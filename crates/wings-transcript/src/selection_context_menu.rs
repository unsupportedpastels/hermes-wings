//! Deferred right-click context menu for transcript text and links.

use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Window,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::menu::{deferred_anchored_menu, menu_row, menu_separator, menu_surface};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};
use wings_ui::{Theme, menu_nav, z_order};

use super::{OverlayHitboxTracker, link_menu};
use crate::model::{ActionHandler, TranscriptAction};
use crate::selection::{TranscriptContextMenu, TranscriptSelection};

const MENU_ID: &str = "transcript-context-menu";

fn dispatch_action(
    sel: &TranscriptSelection,
    clear: bool,
    act: TranscriptAction,
    handler: &ActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    if clear {
        sel.clear();
    } else {
        sel.dismiss_context_menu();
    }
    handler(act, window, cx);
    window.refresh();
}

fn copy_selection(
    sel: &TranscriptSelection,
    handler: &ActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    let menu = {
        let mut inner = sel.0.borrow_mut();
        inner.overlay_hitbox = None;
        inner.context_menu.take()
    };
    if let Some(menu) = menu
        && !menu.selection_text.is_empty()
    {
        handler(
            TranscriptAction::CopySelection(menu.selection_text),
            window,
            cx,
        );
    }
    window.refresh();
}

pub(super) fn build_context_menu(
    menu: &TranscriptContextMenu,
    state: &TranscriptSelection,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    let hover = theme.floating_hover();
    let mut surface = menu_surface(theme)
        .debug_selector(|| MENU_ID.to_owned())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
    let link_url = menu
        .link_url
        .clone()
        .filter(|u| link_menu::is_context_menu_link_url(u));
    let (has_reply, has_link, has_copy) = (
        menu.reply.is_some(),
        link_url.is_some(),
        !menu.selection_text.trim().is_empty(),
    );
    let ctx_row = |id: &'static str,
                   label: &'static str,
                   glyph: Icon,
                   clear: bool,
                   tip: Option<String>,
                   act: TranscriptAction| {
        let (sel, h) = (state.clone(), Rc::clone(handler));
        let (sel_n, h_n, act_n) = (state.clone(), Rc::downgrade(handler), act.clone());
        let mut row = menu_row(id, label, Some(glyph), false, theme)
            .debug_selector(move || id.to_owned())
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                dispatch_action(&sel, clear, act.clone(), &h, w, cx);
            });
        if let Some(tip) = tip {
            let tip_theme = *theme;
            row = row.timed_tooltip(TipKind::Default, move |_, cx| {
                tooltip_view(tip.clone(), tip_theme, cx)
            });
        }
        menu_nav::item(
            MENU_ID,
            label,
            hover,
            move |w, cx| {
                if let Some(h) = h_n.upgrade() {
                    dispatch_action(&sel_n, clear, act_n.clone(), &h, w, cx);
                }
            },
            row,
        )
    };
    if let Some(reply) = menu.reply.clone() {
        surface = surface.child(ctx_row(
            "transcript-ctx-reply",
            strings::ASSISTANT_THREAD_REPLY,
            Icon::CornerUpLeft,
            true,
            None,
            TranscriptAction::ReplyTo(reply),
        ));
    }
    if let Some(url) = link_url {
        if has_reply {
            surface = surface.child(menu_separator(theme));
        }
        for item in link_menu::link_menu_rows(&url, state.link_menu_caps()) {
            surface = surface.child(ctx_row(
                item.id,
                item.label,
                item.glyph,
                false,
                Some(url.clone()),
                item.action,
            ));
        }
    }
    if (has_reply || has_link) && has_copy {
        surface = surface.child(menu_separator(theme));
    }
    if has_copy {
        // Don't clone the entire selection into every frame's click handler.
        let (sel, h) = (state.clone(), Rc::clone(handler));
        let (sel_n, h_n) = (state.clone(), Rc::downgrade(handler));
        let row = menu_row(
            "transcript-ctx-copy",
            strings::COMMON_COPY,
            Some(Icon::Copy),
            false,
            theme,
        )
        .debug_selector(|| "transcript-ctx-copy".to_owned())
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            copy_selection(&sel, &h, w, cx);
        });
        surface = surface.child(menu_nav::item(
            MENU_ID,
            strings::COMMON_COPY,
            hover,
            move |w, cx| {
                if let Some(h) = h_n.upgrade() {
                    copy_selection(&sel_n, &h, w, cx);
                }
            },
            row,
        ));
    }
    let tracked = OverlayHitboxTracker {
        child: menu_nav::shell(MENU_ID, surface).into_any_element(),
        state: state.clone(),
    };
    deferred_anchored_menu(
        Anchor::TopLeft,
        menu.position,
        None,
        tracked,
        z_order::POPOVER,
    )
    .into_any_element()
}
