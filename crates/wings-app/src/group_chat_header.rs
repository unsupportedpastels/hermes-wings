//! The header of an open group chat: its name, who works, and its controls
//! (Desktop plugins/hermes-bots/canonical-group-header.tsx).

use gpui::{
    Anchor, Context, Div, Focusable, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Role, SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_shell::model::ShellAction;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, icon_button};
use wings_ui::icon::icon;
use wings_ui::menu::{deferred_anchored_menu, menu_row, menu_separator, menu_surface};
use wings_ui::menu_nav;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::z_order::POPOVER;

use super::super::open_disband_dialog;
use super::super::room::{continue_room, stop_room};
use super::rows::face_of;
use super::{
    ViewCtx, activity, begin_room_rename, cancel_room_rename, gated_btn, header_tooltip,
    member_editor, row, submit_room_rename,
};
use crate::workspace::WingsWorkspace;

const MAX_FACES: usize = 4;
const FACE_PX: f32 = 15.0;
const FACE_OVERLAP_PX: f32 = 5.0;
const ROOM_MENU_ID: &str = "group-room-menu";

pub(super) fn render_header(
    vc: &ViewCtx<'_>,
    pause_id: Option<String>,
    details_open: bool,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let (active, theme) = (vc.active, vc.theme);
    let tip_theme = *theme;
    let working = active.is_working() || active.sending || active.stopping;
    let mut actions = row().flex_none().gap(px(4.0));
    if active.is_canonical && vc.online && active.state_meta.driver_status.is_some() && working {
        actions = actions.child(stop_button(active.stopping, theme, cx));
    }
    if let Some(disc_id) = pause_id {
        let ok = active.is_canonical && vc.online && !active.action_busy;
        let b = gated_btn(
            "group-room-continue",
            strings::BOTS_CANONICAL_CONTINUE_DISCUSSION,
            (ButtonVariant::Secondary, ButtonSize::Sm, ok),
            theme,
            move |ws, _, cx| _ = continue_room(ws, disc_id.clone(), cx),
            cx,
        );
        actions = actions.child(
            b.debug_selector(|| "group-room-continue".to_owned())
                .child(icon(Icon::Play, 12.0, theme.text_primary())),
        );
    }
    if active.is_canonical {
        actions = actions
            .child(people_button(vc, cx))
            .child(more_button(vc, cx));
    }

    let can_edit = active.is_canonical && vc.online && !active.action_busy && !active.stopping;
    let title_row = if let Some(input) = vc.rename {
        let can_save = can_edit && !input.read(cx).text().trim().is_empty();
        let (target, w_save, w_cancel) = (
            input.clone(),
            cx.entity().downgrade(),
            cx.entity().downgrade(),
        );
        let field = row()
            .debug_selector(|| "group-room-rename-field".to_owned())
            .min_w(px(120.0))
            .max_w(px(320.0))
            .flex_1()
            .min_h(px(26.0))
            .px(px(8.0))
            .py(px(2.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.field())
            .border_1()
            .border_color(theme.focus_ring())
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                w.focus(&target.read(cx).focus_handle(cx), cx);
                cx.stop_propagation();
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .child(input.clone().into_any_element()),
            );
        let save_btn = icon_button("group-room-rename-save", Icon::Check, 13.0, 24.0, theme)
            .debug_selector(|| "group-room-rename-save".to_owned())
            .timed_tooltip(TipKind::Default, move |_, cx| {
                header_tooltip(strings::COMMON_SAVE, tip_theme, cx)
            })
            .when(!can_save, |el| {
                el.opacity(theme.opacity_disabled()).cursor_default()
            })
            .when(can_save, |el| {
                el.on_click(move |_, w, cx| {
                    _ = w_save.update(cx, |ws, cx| submit_room_rename(ws, None, Some(w), cx));
                })
            });
        let cancel_btn = icon_button("group-room-rename-cancel", Icon::Close, 13.0, 24.0, theme)
            .debug_selector(|| "group-room-rename-cancel".to_owned())
            .timed_tooltip(TipKind::Default, move |_, cx| {
                header_tooltip(strings::COMMON_CANCEL, tip_theme, cx)
            })
            .on_click(move |_, w, cx| {
                _ = w_cancel.update(cx, |ws, cx| cancel_room_rename(ws, Some(w), cx));
            });
        row()
            .min_w_0()
            .gap(px(4.0))
            .child(field)
            .child(save_btn)
            .child(cancel_btn)
    } else {
        row().min_w_0().flex_1().child(title(vc, details_open, cx))
    };
    let bar = row()
        .w_full()
        .min_w_0()
        .min_h(px(40.0))
        .gap(px(4.0))
        .px(px(12.0))
        .py(px(8.0))
        .child(title_row)
        .children(activity::status_pill(vc))
        .child(actions);
    let waits = activity::attention_line(vc, cx);
    div()
        .debug_selector(|| "group-chat-room-header".to_owned())
        .flex_none()
        .w_full()
        .min_w_0()
        .border_b_1()
        .border_color(theme.border_hairline())
        .child(bar)
        .children(waits.map(|line| div().px(px(12.0)).pb(px(8.0)).child(line)))
}

/// Quiet header Stop button (`.portal-group-header-stop`, `redesign.css:353-368,403-429`).
fn stop_button(stopping: bool, theme: &Theme, cx: &Context<WingsWorkspace>) -> Stateful<Div> {
    let (hover_bg, hover_ink, rest_ink, ring, tip_theme) = (
        theme.row_hover(),
        theme.text_primary(),
        theme.text_brand(),
        theme.focus_ring(),
        *theme,
    );
    let group = SharedString::new_static("group-room-stop");
    let weak = cx.entity().downgrade();
    row()
        .id("group-room-stop")
        .debug_selector(|| "group-room-stop".to_owned())
        .group(group.clone())
        .role(Role::Button)
        .aria_label(strings::BOTS_CANONICAL_STOP_GROUP)
        .flex_none()
        .h(px(24.0))
        .gap(px(4.0))
        .px(px(7.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.transparent())
        .bg(theme.transparent())
        .text_color(rest_ink)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_medium())
        .line_height(relative(1.0))
        .whitespace_nowrap()
        .timed_tooltip(TipKind::Default, move |_, cx| {
            header_tooltip(strings::BOTS_CANONICAL_STOP_GROUP, tip_theme, cx)
        })
        .when(stopping, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(!stopping, |el| {
            el.tab_index(0)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
                .focus_visible(move |s| s.border_color(ring))
                .on_click(move |_, _, cx| _ = weak.update(cx, |ws, cx| _ = stop_room(ws, cx)))
        })
        .child(icon(Icon::Square, 12.0, rest_ink).when(!stopping, |el| {
            el.group_hover(group, move |s| s.text_color(hover_ink))
        }))
        .child(SharedString::new_static(strings::BOTS_CANONICAL_STOP_SHORT))
}

/// Member-count trigger beside Stop (`.portal-group-header-people`, `canonical-group-header.tsx:471-485`).
fn people_button(vc: &ViewCtx<'_>, cx: &Context<WingsWorkspace>) -> Stateful<Div> {
    let (active, theme) = (vc.active, vc.theme);
    let enabled = vc.can_manage_members && vc.online && !active.action_busy && !active.stopping;
    let count = vc.members.len();
    let (hover_bg, hover_ink, rest_ink, ring, tip_theme) = (
        theme.row_hover(),
        theme.text_primary(),
        theme.text_tertiary(),
        theme.focus_ring(),
        *theme,
    );
    let group = SharedString::new_static("group-room-people");
    let weak = cx.entity().downgrade();
    row()
        .id("group-room-members")
        .debug_selector(|| "group-room-members".to_owned())
        .group(group.clone())
        .role(Role::Button)
        .aria_label(SharedString::from(format!(
            "{} ({count})",
            strings::BOTS_GROUP_MANAGE_MEMBERS
        )))
        .flex_none()
        .h(px(24.0))
        .gap(px(2.0))
        .py(px(1.0))
        .pl(px(1.0))
        .pr(px(5.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.transparent())
        .bg(theme.transparent())
        .text_color(rest_ink)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_medium())
        .line_height(relative(1.0))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            header_tooltip(strings::BOTS_GROUP_MANAGE_MEMBERS, tip_theme, cx)
        })
        .when(!enabled, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(enabled, |el| {
            el.tab_index(0)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
                .focus_visible(move |s| s.border_color(ring))
                .on_click(move |_, win, cx| {
                    _ = weak.update(cx, |w, cx| member_editor::toggle_editor(w, Some(win), cx));
                })
        })
        .child(icon(Icon::Users, 16.0, rest_ink).when(enabled, |el| {
            el.group_hover(group, move |s| s.text_color(hover_ink))
        }))
        .child(SharedString::from(count.to_string()))
}

/// The faces and the name; a press shows or hides the Overview beside the chat.
fn title(vc: &ViewCtx<'_>, open: bool, cx: &Context<WingsWorkspace>) -> Stateful<Div> {
    let (active, theme) = (vc.active, vc.theme);
    let (hover, tip_theme, ring) = (theme.row_hover(), *theme, theme.focus_ring());
    let details = strings::BOTS_CANONICAL_GROUP_DETAILS;
    let weak = cx.entity().downgrade();
    // Later faces lie under earlier ones, so they are drawn first.
    let shown = vc.members.iter().take(MAX_FACES).enumerate();
    let faces = shown.rev().map(|(n, member)| {
        div()
            .flex_none()
            .rounded_full()
            .border(px(1.5))
            .border_color(theme.stage())
            .when(n > 0, |el| el.ml(px(-FACE_OVERLAP_PX)))
            .child(face_of(member, "group-header", FACE_PX, vc))
    });
    let chevron = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    row()
        .id("group-room-title")
        .debug_selector(|| "group-room-title".to_owned())
        .role(Role::Button)
        .aria_label(SharedString::from(format!(
            "{} \u{2014} {details}",
            active.title()
        )))
        .aria_expanded(open)
        .tab_index(0)
        .flex_1()
        .min_w_0()
        .h(px(24.0))
        .gap(px(6.0))
        .py(px(1.0))
        .pl(px(1.0))
        .pr(px(3.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.transparent())
        .cursor_pointer()
        .when(open, |el| el.bg(theme.selected()))
        .hover(move |s| s.bg(hover))
        .focus_visible(move |s| s.border_color(ring))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            header_tooltip(details, tip_theme, cx)
        })
        .on_click(move |_, window, cx| {
            _ = weak.update(cx, |ws, cx| {
                ws.handle_shell_action(ShellAction::ToggleOverview, window, cx);
            });
        })
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row_reverse()
                .items_center()
                .children(faces),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(relative(1.25))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(SharedString::from(active.title().to_owned())),
        )
        .child(icon(chevron, 16.0, theme.text_tertiary()))
}

fn close_menu(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if let Some(active) = ws.group_chats.active_room.as_mut() {
        active.menu_at = None;
        cx.notify();
    }
}

/// `...`: Manage members, Rename, and Delete (`canonical-group-header.tsx:322-391`).
fn more_button(vc: &ViewCtx<'_>, cx: &Context<WingsWorkspace>) -> Div {
    let (active, theme) = (vc.active, vc.theme);
    let (tip_theme, weak) = (*theme, cx.entity().downgrade());
    let more = strings::BOTS_CANONICAL_MORE_ACTIONS;
    let open = active.menu_at.is_some();
    let (hover_bg, hover_ink, rest_ink, ring) = (
        theme.row_hover(),
        theme.text_primary(),
        if open {
            theme.text_primary()
        } else {
            theme.text_tertiary()
        },
        theme.focus_ring(),
    );
    let group = SharedString::new_static("group-room-more");
    let trigger = div()
        .id("group-room-more")
        .debug_selector(|| "group-room-more".to_owned())
        .group(group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .role(Role::Button)
        .aria_label(more)
        .aria_expanded(open)
        .tab_index(0)
        .cursor_pointer()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.transparent())
        .when(open, |el| el.bg(theme.selected()))
        .hover(move |s| s.bg(hover_bg))
        .focus_visible(move |s| s.border_color(ring))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            header_tooltip(more, tip_theme, cx)
        })
        .child(
            icon(Icon::MoreHorizontal, 16.0, rest_ink)
                .group_hover(group, move |s| s.text_color(hover_ink)),
        )
        .on_click(move |event, _, cx| {
            let at = event.position();
            _ = weak.update(cx, |ws, cx| {
                if let Some(active) = ws.group_chats.active_room.as_mut() {
                    active.menu_at = if active.menu_at.is_some() {
                        None
                    } else {
                        Some(at)
                    };
                    cx.notify();
                }
            });
        });
    div()
        .child(menu_nav::track_trigger(ROOM_MENU_ID, trigger))
        .children(active.menu_at.map(|at| {
            let out = cx.entity().downgrade();
            let can_edit = vc.online && !active.action_busy && !active.stopping;
            let can_delete = !active.action_busy && !active.stopping;
            let id = active.room_id.clone();
            let nav_hover = theme.floating_hover();
            let mut surface = menu_surface(theme)
                .id(ROOM_MENU_ID)
                .debug_selector(|| ROOM_MENU_ID.to_owned())
                .occlude()
                .on_mouse_down_out(move |_, _, cx| {
                    // A press on the trigger must close the menu instead of reopening it.
                    cx.stop_propagation();
                    _ = out.update(cx, close_menu);
                });
            if vc.can_manage_members {
                surface = surface.child(room_menu_item(
                    MenuRowSpec {
                        id: "group-room-menu-members",
                        label: strings::BOTS_GROUP_MANAGE_MEMBERS,
                        enabled: can_edit,
                        danger: false,
                    },
                    nav_hover,
                    theme,
                    cx,
                    |ws, w, cx| {
                        close_menu(ws, cx);
                        member_editor::open_editor(ws, Some(w), cx);
                    },
                ));
            }
            surface = surface
                .child(room_menu_item(
                    MenuRowSpec {
                        id: "group-room-rename",
                        label: strings::PROFILES_RENAME,
                        enabled: can_edit,
                        danger: false,
                    },
                    nav_hover,
                    theme,
                    cx,
                    |ws, w, cx| {
                        close_menu(ws, cx);
                        begin_room_rename(ws, Some(w), cx);
                    },
                ))
                .child(menu_separator(theme))
                .child(room_menu_item(
                    MenuRowSpec {
                        id: "group-room-disband",
                        label: strings::BOTS_CANONICAL_DELETE_GROUP_CHAT,
                        enabled: can_delete,
                        danger: true,
                    },
                    nav_hover,
                    theme,
                    cx,
                    move |ws, w, cx| {
                        close_menu(ws, cx);
                        open_disband_dialog(ws, &id, Some(w), cx);
                    },
                ));
            let surface = menu_nav::shell(ROOM_MENU_ID, surface);
            deferred_anchored_menu(Anchor::TopRight, at, None, surface, POPOVER)
        }))
}

struct MenuRowSpec {
    id: &'static str,
    label: &'static str,
    enabled: bool,
    danger: bool,
}

fn room_menu_item(
    spec: MenuRowSpec,
    hover: gpui::Hsla,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
    action: impl Fn(&mut WingsWorkspace, &mut gpui::Window, &mut Context<WingsWorkspace>)
    + Clone
    + 'static,
) -> gpui::AnyElement {
    let base = menu_row(spec.id, spec.label, None, false, theme)
        .debug_selector(move || spec.id.to_owned())
        .role(Role::MenuItem)
        .when(spec.danger, |el| el.text_color(theme.text_danger()));
    if !spec.enabled {
        return menu_nav::disabled_item(
            ROOM_MENU_ID,
            spec.label,
            base.opacity(theme.opacity_disabled()).cursor_default(),
        )
        .into_any_element();
    }
    let (w_click, w_nav, act_nav) = (
        cx.entity().downgrade(),
        cx.entity().downgrade(),
        action.clone(),
    );
    let row = base.on_click(move |_, w, cx| {
        cx.stop_propagation();
        _ = w_click.update(cx, |ws, cx| action(ws, w, cx));
    });
    menu_nav::item(
        ROOM_MENU_ID,
        spec.label,
        hover,
        move |w, cx| {
            _ = w_nav.update(cx, |ws, cx| act_nav(ws, w, cx));
        },
        row,
    )
    .into_any_element()
}
