//! What an editor adds to the preview: the row of actions, the notices, and the text.

use gpui::{
    AnyElement, BoxShadow, ClickEvent, Div, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use super::super::{Cx, Ws};
use super::edit::{self, Edit, Leave};
use super::export;
use super::markdown::{self, Mode};
use super::preview::Shown;
use crate::workspace_actions::browser_pane::view as browser_view;

/// Height of the row in both modes, so that the text below it never moves.
const ROW_PX: f32 = 28.0;
/// `0.625rem`, `0.7rem`
const ACTION_TEXT_PX: f32 = 10.0;
const NOTICE_TEXT_PX: f32 = 11.2;

type Run = fn(&mut Ws, &mut Window, &mut Cx<'_>);

pub(super) fn on_click(
    cx: &Cx<'_>,
    run: Run,
) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
    let weak = cx.weak_entity();
    move |_, window, cx| {
        cx.stop_propagation();
        let _ = weak.update(cx, |ws, cx| run(ws, window, cx));
    }
}

/// A small bold button of the row.
pub(super) fn action(
    id: &'static str,
    glyph: Icon,
    label: impl Into<SharedString>,
    ink: Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(ACTION_TEXT_PX))
        .font_weight(Theme::weight_semibold())
        .text_color(ink)
        .cursor_pointer()
        .child(icon(glyph, 12.0, ink))
        .child(label.into())
}

/// Two-layer outset focus ring matching `portal-controls.css` (`2px` ring, `1px` offset).
pub(super) fn focus_ring_shadows(theme: &Theme) -> Vec<BoxShadow> {
    let gap = spacing::PORTAL_FOCUS_RING_OFFSET;
    let outer = gap + spacing::PORTAL_FOCUS_RING_WIDTH;
    vec![
        BoxShadow {
            color: theme.focus_ring(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(outer),
            inset: false,
        },
        BoxShadow {
            color: theme.stage(),
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(gap),
            inset: false,
        },
    ]
}

fn mode_button(
    id: &'static str,
    label: &'static str,
    mode: Mode,
    active: bool,
    theme: &Theme,
    cx: &Cx<'_>,
) -> Stateful<Div> {
    let (strong, ink, ring) = (
        theme.text_primary(),
        if active {
            theme.text_primary()
        } else {
            theme.text_tertiary()
        },
        focus_ring_shadows(theme),
    );
    let weak_click = cx.weak_entity();
    let weak_key = cx.weak_entity();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .flex_none()
        .rounded(px(2.0))
        .text_size(px(ACTION_TEXT_PX))
        .font_weight(FontWeight::BOLD)
        .text_color(ink)
        .cursor_pointer()
        .when(active, |el| {
            el.underline().text_decoration_color(ink.opacity(0.3))
        })
        .when(!active, |el| el.hover(move |st| st.text_color(strong)))
        .focus_visible(move |st| st.shadow(ring.clone()))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak_click.update(cx, |ws, cx| markdown::set_mode(ws, mode, cx));
        })
        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
            let m = ev.keystroke.modifiers;
            if !m.modified() && matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                let _ = weak_key.update(cx, |ws, cx| markdown::set_mode(ws, mode, cx));
            }
        })
        .child(label)
}

/// The row under the file's name. `None` when there is nothing to do with the file.
pub(super) fn render_actions(ws: &Ws, shown: &Shown, theme: &Theme, cx: &Cx<'_>) -> Option<Div> {
    let row = div()
        .debug_selector(|| "file-preview-actions".to_owned())
        .flex_none()
        .w_full()
        .h(px(ROW_PX))
        .px(px(12.0))
        .flex()
        .items_center()
        .justify_end()
        .border_b_1()
        .border_color(theme.border_hairline());
    if let Some(edit) = &shown.edit {
        return Some(row.gap(px(6.0)).children(render_controls(edit, theme, cx)));
    }
    let show_modes = shown.can_render_markdown();
    let export = export::render_button(ws, shown, theme, cx);
    let begin = edit::is_offered(shown).then(|| {
        let (strong, tip) = (theme.text_primary(), *theme);
        let tip_text = SharedString::from(format!("{} (e)", s::PREVIEW_EDIT));
        action(
            "file-preview-edit",
            Icon::Pencil,
            s::PREVIEW_EDIT,
            theme.text_tertiary(),
        )
        .hover(move |st| st.text_color(strong))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            browser_view::tooltip(tip_text.clone(), tip, cx)
        })
        .on_click(on_click(cx, edit::begin))
    });
    if !show_modes && export.is_none() && begin.is_none() {
        return None;
    }
    let active = shown.active_mode();
    let trailing = (export.is_some() || begin.is_some()).then(|| {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.0))
            .children(export)
            .children(begin)
    });
    Some(
        row.gap(px(12.0))
            .when(show_modes, |el| {
                el.child(mode_button(
                    "file-preview-mode-rendered",
                    s::PREVIEW_RENDERED_PREVIEW,
                    Mode::Rendered,
                    active == Mode::Rendered,
                    theme,
                    cx,
                ))
                .child(mode_button(
                    "file-preview-mode-source",
                    s::PREVIEW_SOURCE,
                    Mode::Source,
                    active == Mode::Source,
                    theme,
                    cx,
                ))
            })
            .children(trailing),
    )
}

fn render_controls(edit: &Edit, theme: &Theme, cx: &Cx<'_>) -> [AnyElement; 3] {
    let state = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(ACTION_TEXT_PX))
        .text_color(theme.text_tertiary())
        .when(edit.dirty, |el| {
            let dot = div()
                .debug_selector(|| "file-edit-dirty".to_owned())
                .size(px(6.0))
                .rounded_full()
                .bg(theme.text_primary());
            el.child(dot).child(s::PREVIEW_UNSAVED_CHANGES)
        });
    let hover = theme.control_hover();
    let cancel = action(
        "file-edit-cancel",
        Icon::Close,
        s::COMMON_CANCEL,
        theme.text_tertiary(),
    )
    .px(px(6.0))
    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
    .hover(move |st| st.bg(hover))
    .on_click(on_click(cx, |ws, _, cx| edit::leave(ws, Leave::Editor, cx)));
    let label = if edit.saving {
        s::COMMON_SAVING
    } else {
        s::COMMON_SAVE
    };
    let ready = edit.dirty && !edit.saving && edit.conflict.is_none();
    let save = action("file-edit-save", Icon::Check, label, theme.stage())
        .px(px(8.0))
        .py(px(2.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        // The light brand color in dark mode, with dark text on it.
        .bg(theme.text_brand())
        .when(!ready, |el| el.opacity(0.5).cursor_default())
        .when(ready, |el| {
            el.on_click(on_click(cx, |ws, _, cx| edit::save(ws, false, cx)))
        });
    [
        state.into_any_element(),
        cancel.into_any_element(),
        save.into_any_element(),
    ]
}

fn notice(selector: &'static str, ink: Hsla) -> Div {
    div()
        .debug_selector(move || selector.to_owned())
        .flex_none()
        .w_full()
        .px(px(12.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .bg(ink.opacity(0.1))
        .border_b_1()
        .border_color(ink.opacity(0.4))
        .text_size(px(NOTICE_TEXT_PX))
        .line_height(px(NOTICE_TEXT_PX * 1.625))
        .text_color(ink)
}

fn choice(id: &'static str, label: &'static str, cx: &Cx<'_>, run: Run) -> impl IntoElement {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .font_weight(Theme::weight_semibold())
        .underline()
        .cursor_pointer()
        .hover(|st| st.opacity(0.8))
        .child(label)
        .on_click(on_click(cx, run))
}

/// The editor under what the user has to know or decide.
pub(super) fn render_editor(edit: &Edit, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let conflict = edit.conflict.as_ref().map(|_| {
        let choices = div()
            .mt(px(4.0))
            .flex()
            .gap(px(12.0))
            .when(!edit.saving, |el| {
                el.child(choice(
                    "file-edit-overwrite",
                    s::PREVIEW_OVERWRITE,
                    cx,
                    |ws, _, cx| {
                        edit::save(ws, true, cx);
                    },
                ))
                .child(choice(
                    "file-edit-discard",
                    s::PREVIEW_DISCARD_RELOAD,
                    cx,
                    edit::discard,
                ))
            });
        let title = div().font_weight(Theme::weight_semibold());
        notice("file-edit-conflict", theme.status_warning())
            .child(title.child(s::PREVIEW_DISK_CHANGED_TITLE))
            .child(s::PREVIEW_DISK_CHANGED_BODY)
            .child(choices)
    });
    let error = edit.error.clone().map(|e| {
        let shown = super::api::display_text(&e, 400);
        notice("file-edit-error", theme.text_danger()).child(shown)
    });
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .children(conflict)
        .children(error)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .when_else(
                    edit.wraps(),
                    |el| el.whitespace_normal(),
                    |el| el.whitespace_nowrap(),
                )
                .child(edit.editor.clone()),
        )
        .into_any_element()
}
