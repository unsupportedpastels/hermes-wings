//! Deferred GPUI view builders for `CreateGroupChatDialog` and disband confirmation.
//!
//! Extracted from `group_chat_dialog.rs` via `#[path]` to keep both files under `800` LOC.

use gpui::{
    AnyView, App, AppContext, Context, Deferred, Div, ElementId, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_composer::ComposerInput;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::groups::GROUP_CHAT_MAX_MEMBERS;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use super::{
    CreateGroupChatState, DisbandGroupChatState, GroupCapabilityStatus, GroupDialogCandidate,
    filter_candidates, format_disband_description, format_disband_hint, format_no_bots_match,
    format_pick_bots_desc, machines,
};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_glue as gc;

const CREATE_MAX_W: f32 = 448.0;
const DISBAND_MAX_W: f32 = 420.0;
pub(super) const PICKER_MAX_H: f32 = 256.0;

pub(crate) fn modal_card(
    id: &'static str,
    max_w: f32,
    gap: f32,
    focus: &FocusHandle,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let d = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .track_focus(focus);
    let d = d
        .w_full()
        .max_w(px(max_w))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(gap));
    let d = d
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular());
    let d = d
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.elevated());
    let d = d
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating());
    d.overflow_hidden()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_key_down(cx.listener(gc::handle_key_down))
}

pub(crate) fn modal_layers(
    bg_id: &'static str,
    top: f32,
    card: Stateful<Div>,
    theme: &Theme,
    on_dismiss: impl Fn(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) + 'static,
    cx: &Context<WingsWorkspace>,
) -> Vec<Deferred> {
    let weak = cx.entity().downgrade();
    let bg = div()
        .id(bg_id)
        .debug_selector(move || bg_id.to_owned())
        .absolute()
        .inset_0()
        .bg(theme.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| on_dismiss(ws, w, cx));
        });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .when(top > 0.0, |el| el.items_start().pt(px(top)))
        .when(top <= 0.0, |el| el.items_center())
        .px(px(16.0))
        .child(card);
    vec![
        deferred_layer(bg, MODAL_BACKDROP),
        deferred_layer(sheet, MODAL_CONTENT),
    ]
}

pub(crate) fn banner(sel: &'static str, text: String, danger: bool, theme: &Theme) -> Div {
    let (bg, border, ink) = if danger {
        (
            theme.badge_error_fill(),
            theme.border_danger(),
            theme.badge_error_ink(),
        )
    } else {
        (
            theme.badge_neutral_fill(),
            theme.border_divider(),
            theme.badge_neutral_ink(),
        )
    };
    let d = div()
        .debug_selector(move || sel.to_owned())
        .w_full()
        .min_w_0();
    let d = d
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL));
    d.bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(ink)
        .child(SharedString::from(text))
}

pub(crate) fn input_box(
    sel: &'static str,
    input: &Entity<ComposerInput>,
    glyph: Option<Icon>,
    bad: bool,
    theme: &Theme,
) -> Div {
    let target = input.clone();
    let border = if bad {
        theme.border_danger()
    } else {
        theme.border_field()
    };
    let d = div()
        .debug_selector(move || sel.to_owned())
        .w_full()
        .min_w_0()
        .min_h(px(34.0));
    let d = d
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .cursor_text();
    let d = d
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(border);
    d.on_mouse_down(MouseButton::Left, move |_, w, cx| {
        w.focus(&target.read(cx).focus_handle(cx), cx);
        cx.stop_propagation();
    })
    .when_some(glyph, |el, g| {
        el.child(icon(g, 14.0, theme.text_tertiary()))
    })
    .child(
        div()
            .w_full()
            .min_w_0()
            .child(input.clone().into_any_element()),
    )
}

fn unseated_list(lead: &'static str, bots: &[&GroupDialogCandidate], theme: &Theme) -> Div {
    let d = div().debug_selector(|| "portal-group-chat-unseated".to_owned());
    let mut list = d.flex().flex_col().gap(px(4.0)).px(px(6.0)).py(px(8.0));
    list = list
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .text_color(theme.text_tertiary());
    list = list.child(SharedString::new_static(lead));
    for bot in bots {
        let why = bot.why();
        list = list.child(div().min_w_0().child(SharedString::from(format!(
            "{} \u{2014} {why}",
            bot.display_name
        ))));
    }
    list
}

fn picked_row(state: &CreateGroupChatState, theme: &Theme, cx: &Context<WingsWorkspace>) -> Div {
    let base = div()
        .debug_selector(|| "portal-group-chat-picked".to_owned())
        .w_full()
        .min_w_0();
    let mut row = base
        .min_h(px(22.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0));
    if state.selected.is_empty() {
        return row.child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_quaternary())
                .child(SharedString::new_static(strings::BOTS_GROUP_NONE_PICKED)),
        );
    }
    let (bg, hover) = (theme.control(), theme.control_hover());
    for (idx, profile) in state.selected.iter().enumerate() {
        let lbl = state
            .candidates
            .iter()
            .find(|c| c.profile == *profile)
            .map_or(profile.as_str(), |c| c.display_name.as_str())
            .to_owned();
        let (weak, target) = (cx.entity().downgrade(), profile.clone());
        let id = ElementId::named_usize(
            SharedString::from(format!("portal-group-chip:{profile}")),
            idx,
        );
        let chip = div()
            .id(id)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(2.0));
        let chip = chip
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(bg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover));
        let chip = chip
            .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
            .text_color(theme.text_secondary());
        row = row.child(
            chip.on_click(move |_, _, cx| {
                _ = weak.update(cx, |ws, cx| gc::remove_candidate(ws, &target, cx))
            })
            .child(SharedString::from(lbl))
            .child(icon(Icon::Close, 10.0, theme.text_tertiary())),
        );
    }
    row
}

pub(super) fn candidate_picker(
    state: &CreateGroupChatState,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let (mut visible, mut unseated) = filter_candidates(&state.candidates, &state.search_query);
    let in_scope = machines::in_scope(state);
    visible.retain(|bot| in_scope(bot));
    unseated.retain(|bot| in_scope(bot));
    let named = machines::spans_machines(state);
    let at_cap = state.selected.len() >= GROUP_CHAT_MAX_MEMBERS;
    let mut inner = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(2.0))
        .pr(px(4.0));
    if visible.is_empty() {
        let q = state.search_query.trim();
        let child = if !unseated.is_empty() {
            unseated_list(strings::BOTS_GROUP_NO_SEATABLE_BOTS, &unseated, theme)
        } else {
            let msg = if q.is_empty() {
                strings::BOTS_GROUP_CREATE_BOT_FIRST.to_owned()
            } else {
                format_no_bots_match(q)
            };
            div()
                .w_full()
                .py(px(12.0))
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_tertiary())
                .child(SharedString::from(msg))
        };
        inner = inner.child(child);
    } else {
        let hover = theme.row_hover();
        for (idx, cand) in visible.iter().enumerate() {
            let checked = state.is_selected(&cand.profile);
            let disabled = !checked && at_cap;
            let (cb_bg, cb_bd) = if checked {
                (theme.primary(), theme.primary())
            } else {
                (theme.field(), theme.border_field())
            };
            let cb = div()
                .flex_none()
                .size(px(16.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .flex()
                .items_center()
                .justify_center()
                .bg(cb_bg)
                .border_1()
                .border_color(cb_bd)
                .when(checked, |el| {
                    el.child(icon(Icon::Check, 11.0, theme.text_on_primary()))
                });
            let title = div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_primary())
                .child(SharedString::from(cand.display_name.clone()));
            let handle = div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_quaternary())
                .child(SharedString::from(if named || cand.remote.is_some() {
                    format!("@{} \u{b7} {}", cand.handle, machines::machine_label(cand))
                } else {
                    format!("@{}", cand.handle)
                }));
            let id = ElementId::named_usize(
                SharedString::from(format!("portal-group-pick:{}", cand.profile)),
                idx,
            );
            let mut row = div()
                .id(id)
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(6.0))
                .py(px(5.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .child(cb)
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(title)
                        .child(handle),
                );
            if disabled {
                row = row.opacity(theme.opacity_disabled()).cursor_default();
            } else {
                let (weak, target) = (cx.entity().downgrade(), cand.profile.clone());
                row = row
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, _, cx| {
                        _ = weak.update(cx, |ws, cx| gc::toggle_candidate(ws, &target, cx))
                    });
            }
            inner = inner.child(row);
        }
        if !unseated.is_empty() {
            inner = inner.child(unseated_list(
                strings::BOTS_GROUP_CANNOT_JOIN_HERE,
                &unseated,
                theme,
            ));
        }
    }
    // Block-layout scroll container (no `.flex().flex_col()` on `overflow_y_scroll()`).
    div()
        .id("portal-group-chat-picker-scroll")
        .w_full()
        .min_w_0()
        .min_h_0()
        .max_h(px(PICKER_MAX_H))
        .overflow_y_scroll()
        .child(inner)
}

/// Renders the deferred `CreateGroupChatDialog` backdrop and centered sheet.
pub(crate) fn render_create_group_dialog(
    state: &CreateGroupChatState,
    search_input: &Entity<ComposerInput>,
    name_input: &Entity<ComposerInput>,
    focus_handle: &FocusHandle,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Vec<Deferred> {
    let (w_close, w_cancel, w_retry, w_create) = (
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        cx.entity().downgrade(),
    );
    let title = div()
        .debug_selector(|| "portal-group-chat-dialog-title".to_owned())
        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_primary())
        .child(SharedString::new_static(strings::BOTS_GROUP_NEW_TITLE));
    let close = icon_button(
        "portal-group-chat-dialog-close",
        Icon::Close,
        14.0,
        24.0,
        theme,
    )
    .on_click(move |_, w, cx| {
        _ = w_close.update(cx, |ws, cx| gc::close_create_dialog(ws, Some(w), cx))
    });
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::Users, 15.0, theme.text_secondary()))
                .child(title),
        )
        .child(close);
    let desc = div()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_secondary())
        .child(SharedString::from(format_pick_bots_desc()));
    let active_err = state
        .error
        .clone()
        .or_else(|| state.inline_validation_error());
    let mut card = modal_card(
        "portal-group-chat-dialog",
        CREATE_MAX_W,
        10.0,
        focus_handle,
        theme,
        cx,
    )
    .child(header)
    .child(desc);
    match &state.capability {
        GroupCapabilityStatus::Checking => {
            card = card.child(banner(
                "portal-group-chat-cap-checking",
                strings::BOTS_CANONICAL_CHECKING_DRIVER.to_owned(),
                false,
                theme,
            ));
        }
        status if !status.can_create() => {
            let msg = banner(
                "portal-group-chat-cap-unavailable",
                strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE.to_owned(),
                false,
                theme,
            );
            let retry = button(
                "portal-group-chat-cap-retry",
                strings::COMMON_RETRY,
                ButtonVariant::Ghost,
                ButtonSize::Sm,
                theme,
            )
            .on_click(move |_, _, cx| {
                _ = w_retry.update(cx, |ws, cx| _ = gc::retry_capabilities(ws, cx))
            });
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(div().flex_1().min_w_0().child(msg))
                    .child(retry),
            );
        }
        _ => {}
    }
    let name_lbl = div()
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .text_color(theme.text_secondary())
        .child(SharedString::new_static(strings::BOTS_GROUP_NAME_LABEL));
    let search = input_box(
        "portal-group-chat-search",
        search_input,
        Some(Icon::Search),
        false,
        theme,
    );
    card = card
        .child(machines::filter_bar(state, search, theme, cx))
        .child(picked_row(state, theme, cx))
        .child(candidate_picker(state, theme, cx))
        .child(name_lbl)
        .child(input_box(
            "portal-group-chat-name",
            name_input,
            None,
            active_err.is_some(),
            theme,
        ));
    if let Some(err) = active_err {
        card = card.child(banner("portal-group-chat-error", err, true, theme));
    } else if let Some(notice) = state.notice.clone() {
        card = card.child(banner("portal-group-chat-notice", notice, false, theme));
    }
    let create_lbl = if state.flight.is_in_flight() {
        strings::BOTS_EDITOR_CREATING.to_owned()
    } else if state.selected.is_empty() {
        strings::BOTS_GROUP_CREATE_ACTION.to_owned()
    } else {
        format!(
            "{} ({})",
            strings::BOTS_GROUP_CREATE_ACTION,
            state.selected.len()
        )
    };
    let cancel = button(
        "portal-group-chat-cancel",
        strings::COMMON_CANCEL,
        ButtonVariant::Secondary,
        ButtonSize::Sm,
        theme,
    )
    .on_click(move |_, w, cx| {
        _ = w_cancel.update(cx, |ws, cx| gc::close_create_dialog(ws, Some(w), cx))
    });
    let mut create = button(
        "portal-group-chat-submit",
        create_lbl,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "portal-group-chat-submit".to_owned());
    create = if state.can_submit() {
        create.on_click(move |_, _, cx| {
            _ = w_create.update(cx, |ws, cx| _ = gc::submit_create(ws, cx))
        })
    } else {
        create.opacity(theme.opacity_disabled()).cursor_default()
    };
    card = card.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .pt(px(4.0))
            .child(cancel)
            .child(create),
    );
    modal_layers(
        "portal-group-chat-backdrop",
        96.0,
        card,
        theme,
        |ws, w, cx| gc::close_create_dialog(ws, Some(w), cx),
        cx,
    )
}

struct DisbandHintTooltip {
    text: String,
    theme: Theme,
}

impl Render for DisbandHintTooltip {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(spacing::PORTAL_SPACE_COMPACT))
            .py(px(spacing::PORTAL_SPACE_TIGHT))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .bg(self.theme.floating())
            .border_1()
            .border_color(self.theme.border_floating())
            .shadow(self.theme.shadow_floating())
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
            .text_color(self.theme.text_primary())
            .child(SharedString::from(self.text.clone()))
    }
}

pub(crate) fn disband_tooltip(text: String, theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| DisbandHintTooltip { text, theme }).into()
}

/// Renders the deferred destructive disband confirmation backdrop and centered sheet.
pub(crate) fn render_disband_group_dialog(
    state: &DisbandGroupChatState,
    focus_handle: &FocusHandle,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Vec<Deferred> {
    let (w_cancel, w_confirm) = (cx.entity().downgrade(), cx.entity().downgrade());
    let busy = state.flight.is_in_flight();
    let title = div()
        .debug_selector(|| "portal-group-disband-title".to_owned())
        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_primary())
        .child(SharedString::new_static(strings::BOTS_GROUP_DISBAND_TITLE));
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(icon(Icon::Trash, 15.0, theme.text_danger()))
        .child(title);
    let body = div()
        .debug_selector(|| "portal-group-disband-body".to_owned())
        .w_full()
        .min_w_0()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(theme.text_secondary())
        .child(SharedString::from(format_disband_description(&state.name)));
    let mut card = modal_card(
        "portal-group-disband-dialog",
        DISBAND_MAX_W,
        12.0,
        focus_handle,
        theme,
        cx,
    )
    .child(header)
    .child(body);
    if let Some(err) = state.error.clone() {
        card = card.child(banner("portal-group-disband-error", err, true, theme));
    }
    let lbl = if busy {
        strings::BOTS_GROUP_DISBANDING
    } else {
        strings::BOTS_GROUP_DISBAND_ACTION
    };
    let (hint, tip_theme) = (format_disband_hint(&state.name), *theme);
    let mut cancel = button(
        "portal-group-disband-cancel",
        strings::COMMON_CANCEL,
        ButtonVariant::Secondary,
        ButtonSize::Sm,
        theme,
    );
    let mut confirm = button(
        "portal-group-disband-confirm",
        lbl,
        ButtonVariant::DangerSolid,
        ButtonSize::Sm,
        theme,
    )
    .timed_tooltip(TipKind::Default, move |_, cx| {
        disband_tooltip(hint.clone(), tip_theme, cx)
    });
    if busy {
        cancel = cancel.opacity(theme.opacity_disabled()).cursor_default();
        confirm = confirm.opacity(theme.opacity_disabled()).cursor_default();
    } else {
        cancel = cancel.on_click(move |_, w, cx| {
            _ = w_cancel.update(cx, |ws, cx| {
                gc::close_disband_dialog(ws, false, Some(w), cx)
            })
        });
        confirm = confirm.on_click(move |_, _, cx| {
            _ = w_confirm.update(cx, |ws, cx| _ = gc::submit_disband(ws, cx))
        });
    }
    card = card.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(cancel)
            .child(confirm),
    );
    modal_layers(
        "portal-group-disband-backdrop",
        128.0,
        card,
        theme,
        |ws, w, cx| gc::close_disband_dialog(ws, false, Some(w), cx),
        cx,
    )
}
