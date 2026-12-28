//! Row rendering for the sidebar `Group chats` section.
//!
//! Mirrors `plugins/hermes-bots/canonical-group-row.tsx:53-112` (two-line canonical
//! row with a 32x32 icon tile, live state + relative age on line 1, and a 14px
//! overlapping member-avatar stack + member count on line 2) and
//! `app/chat/sidebar/portal/portal-group-chats.tsx:207-237` (compact single-line
//! legacy row), plus the shared zero-width hover `...` action slot.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    BoxShadow, Div, Hsla, ImageSource, InteractiveElement, IntoElement, MouseButton, ObjectFit,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledImage, div,
    img, point, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::icon::{dot, icon, spinner};
use wings_ui::theme::css_shadow_blur;
use wings_ui::{Theme, TrackedDisplayText};

use super::{
    GROUP_ACTION_ICON_PX, GROUP_ROW_ACTION_PX, GroupChatAction, GroupChatActionHandler,
    GroupChatLiveState, GroupChatMemberFace, GroupChatRow,
};
use crate::avatar::{
    AvatarContentKind, contrast_ink_for, hsla_to_rgb_u8, orb, resolve_avatar_parts,
    resolve_orb_mask,
};
use crate::model::{AgentAvatarSpec, item_id};
use crate::rows::{ROW_BORDER_PX, STATUS_SPINNER_PX, tabular_nums};
use crate::view::sidebar_background;

const MAX_STACK_FACES: usize = 4;
const FACE_PX: f32 = 14.0;
const FACE_RING_PX: f32 = 2.0;
const FACE_OVERLAP_PX: f32 = 6.0;
const FACE_OUTER_PX: f32 = FACE_PX + FACE_RING_PX * 2.0;
const TILE_SLOT_W_PX: f32 = 34.0;
const TILE_SIZE_PX: f32 = 32.0;
const CANONICAL_GAP_PX: f32 = 10.0;
const CANONICAL_PAD_Y_PX: f32 = 8.0 - ROW_BORDER_PX;
const META_FONT_PX: f32 = 11.0;
const OVERFLOW_FONT_PX: f32 = 10.0;

pub(super) fn render_live_badge(state: GroupChatLiveState, theme: &Theme) -> Option<Div> {
    let inner = match state {
        GroupChatLiveState::Idle => return None,
        GroupChatLiveState::Working => {
            spinner(STATUS_SPINNER_PX, theme.text_brand()).into_any_element()
        }
        GroupChatLiveState::Failed => {
            dot(spacing::PORTAL_SIDEBAR_DOT, theme.text_danger()).into_any_element()
        }
        GroupChatLiveState::NeedsYou => {
            dot(spacing::PORTAL_SIDEBAR_DOT, theme.text_brand()).into_any_element()
        }
    };
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(STATUS_SPINNER_PX))
            .child(inner),
    )
}

fn render_small_face(
    room_key: &str,
    occ: usize,
    face: &GroupChatMemberFace,
    ring_bg: Hsla,
    theme: &Theme,
) -> Div {
    let spec = AgentAvatarSpec {
        icon_name: face.shape.clone(),
        color_key: face.color.clone(),
        image_url: face.photo_url.clone(),
        ..AgentAvatarSpec::default()
    };
    let (kind, image, _, _) = resolve_avatar_parts(&face.seed, Some(&spec));
    let mask = resolve_orb_mask(&face.seed, Some(&spec));
    let mask_color = theme.token_color(mask.token_name(), mask.color_pair());
    let orb_ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
    let img_id = SharedString::from(format!("sidebar-group-face-{room_key}-{occ}-{}", face.id));

    let inner = if let Some(source) = image {
        div()
            .size(px(FACE_PX))
            .rounded_full()
            .overflow_hidden()
            .bg(mask_color)
            .child(
                img(source)
                    .size_full()
                    .rounded_full()
                    .object_fit(ObjectFit::Cover)
                    .id(img_id),
            )
    } else {
        let (index, inverted) = match kind {
            AvatarContentKind::Orb { index, inverted } => (index, inverted),
            _ => (orb::default_avatar_index_for(&face.seed), false),
        };
        if let Some(rendered) = orb::render_orb_image(index, inverted, hsla_to_rgb_u8(mask_color)) {
            div()
                .size(px(FACE_PX))
                .rounded_full()
                .overflow_hidden()
                .bg(mask_color)
                .child(
                    img(ImageSource::Render(rendered))
                        .size_full()
                        .rounded_full()
                        .object_fit(ObjectFit::Cover)
                        .id(img_id),
                )
        } else {
            div()
                .size(px(FACE_PX))
                .rounded_full()
                .bg(mask_color)
                .border_1()
                .border_color(orb_ring)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    Icon::AgentRobot,
                    8.0,
                    contrast_ink_for(mask_color, theme),
                ))
        }
    };

    div()
        .flex_none()
        .size(px(FACE_OUTER_PX))
        .rounded_full()
        .overflow_hidden()
        .border(px(FACE_RING_PX))
        .border_color(ring_bg)
        .bg(ring_bg)
        .flex()
        .items_center()
        .justify_center()
        .debug_selector(|| "sidebar-group-member-face".to_owned())
        .child(inner)
}

fn render_avatar_stack(
    room_key: &str,
    occ: usize,
    faces: &[GroupChatMemberFace],
    member_count: usize,
    ring_bg: Hsla,
    theme: &Theme,
) -> Option<Div> {
    if faces.is_empty() {
        return None;
    }
    let shown: Vec<_> = faces.iter().take(MAX_STACK_FACES).enumerate().collect();
    let extra = member_count.saturating_sub(MAX_STACK_FACES);
    let nodes = shown.into_iter().rev().map(|(idx, face)| {
        render_small_face(room_key, occ, face, ring_bg, theme)
            .when(idx > 0, |el| el.ml(px(-FACE_OVERLAP_PX)))
    });
    let mut stack = div()
        .flex_none()
        .flex()
        .items_center()
        .debug_selector(|| "sidebar-group-avatar-stack".to_owned())
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row_reverse()
                .items_center()
                .children(nodes),
        );
    if extra > 0 {
        stack = stack.child(
            div()
                .flex_none()
                .pl(px(4.0))
                .text_size(px(OVERFLOW_FONT_PX))
                .text_color(theme.text_tertiary())
                .child(SharedString::from(format!("+{extra}"))),
        );
    }
    Some(stack)
}

fn render_more_slot(
    row: &GroupChatRow,
    occ: usize,
    menu_open: bool,
    row_group: SharedString,
    theme: &Theme,
    handler: &GroupChatActionHandler,
) -> Div {
    let more_hover_bg = theme.sidebar_press();
    let more_hover_ink = theme.text_primary();
    let more_rest_ink = theme.text_tertiary();
    let more_room_id = row.room_id.clone();
    let more_handler = Rc::clone(handler);

    let more_button = div()
        .id(item_id("sidebar-group-more", &row.key, occ))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(GROUP_ROW_ACTION_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(if menu_open {
            more_hover_ink
        } else {
            more_rest_ink
        })
        .when(menu_open, |el| el.bg(more_hover_bg))
        .cursor_pointer()
        .hover(move |s| s.bg(more_hover_bg).text_color(more_hover_ink))
        .debug_selector(|| "sidebar-group-row-action".to_owned())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            more_handler(
                GroupChatAction::OpenRowMenu {
                    room_id: more_room_id.clone(),
                    anchor: event.position(),
                },
                window,
                cx,
            );
        })
        .child(icon(
            Icon::MoreHorizontal,
            GROUP_ACTION_ICON_PX,
            more_rest_ink,
        ));

    div()
        .flex_none()
        .w_0()
        .flex()
        .items_center()
        .justify_end()
        .when(!menu_open, |el| {
            el.invisible()
                .opacity(0.0)
                .group_hover(row_group, |s| s.visible().opacity(1.0))
        })
        .child(more_button)
}

pub(super) fn render_group_chat_row(
    row: &GroupChatRow,
    faces: &[GroupChatMemberFace],
    occ: usize,
    selected: bool,
    menu_open: bool,
    theme: &Theme,
    handler: &GroupChatActionHandler,
) -> Stateful<Div> {
    let (row_bg, row_border, title_color, title_weight) = if selected {
        (
            theme.sidebar_row_selected(),
            theme.sidebar_row_selected_rule(),
            theme.sidebar_row_selected_ink(),
            Theme::weight_semibold(),
        )
    } else if menu_open {
        (
            theme.sidebar_hover(),
            theme.transparent(),
            theme.sidebar_row_ink(),
            Theme::weight_regular(),
        )
    } else {
        (
            theme.transparent(),
            theme.transparent(),
            theme.sidebar_row_ink(),
            Theme::weight_regular(),
        )
    };
    let hover_bg = if selected {
        theme.sidebar_row_selected()
    } else {
        theme.sidebar_hover()
    };
    let press_bg = theme.sidebar_press();
    let row_group = SharedString::new_static("sidebar-group-row");
    let pad_inline = (spacing::PORTAL_SIDEBAR_BLEED - ROW_BORDER_PX).max(0.0);

    let open_key = row.key.clone();
    let open_handler = Rc::clone(handler);
    let right_room_id = row.room_id.clone();
    let right_handler = Rc::clone(handler);
    let selector_id = row.room_id.clone();
    let trailing_action = render_more_slot(row, occ, menu_open, row_group.clone(), theme, handler);

    let base = div()
        .id(item_id("sidebar-group-row", &row.key, occ))
        .group(row_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .px(px(pad_inline))
        .bg(row_bg)
        .border_1()
        .border_color(row_border)
        .when(
            selected && theme.is_dark() && !theme.skin().is_custom_skin(),
            |el| {
                el.shadow(vec![
                    BoxShadow {
                        color: theme.color(colors::PORTAL_RAW_SLATE_SELECTED_HIGHLIGHT),
                        offset: point(px(0.0), px(1.0)),
                        blur_radius: px(0.0),
                        spread_radius: px(0.0),
                        inset: true,
                    },
                    BoxShadow {
                        color: theme.color(colors::PORTAL_RAW_SLATE_SELECTED_SHADOW),
                        offset: point(px(0.0), px(2.0)),
                        blur_radius: css_shadow_blur(6.0),
                        spread_radius: px(0.0),
                        inset: false,
                    },
                ])
            },
        )
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .debug_selector(move || format!("sidebar-group-row-{selector_id}"))
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            right_handler(
                GroupChatAction::OpenRowMenu {
                    room_id: right_room_id.clone(),
                    anchor: event.position,
                },
                window,
                cx,
            );
        })
        .on_click(move |_, window, cx| {
            open_handler(GroupChatAction::OpenRoom(open_key.clone()), window, cx);
        });

    let title_el = div()
        .min_w_0()
        .flex_1()
        .truncate()
        .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(title_weight)
        .text_color(title_color)
        .child(TrackedDisplayText::new(row.display_name().to_owned(), 0.0));

    // Keep the slot, text, actions, and menu intact while metadata opacity is 0.
    // An animated glyph painted at alpha 0 still enrolls the scene in timed presents.
    let badge = render_live_badge(row.live_state, theme).map(|b| {
        if row.live_state != GroupChatLiveState::Working {
            b
        } else if menu_open {
            b.invisible()
        } else {
            b.group_hover(row_group.clone(), |s| s.invisible())
        }
    });

    if !row.is_canonical {
        let meta = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .font_family(wings_ui::faces::body())
            .font_features(tabular_nums())
            .font_weight(Theme::weight_regular())
            .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
            .text_color(theme.sidebar_meta())
            .whitespace_nowrap()
            .when(menu_open, |el| el.opacity(0.0))
            .group_hover(row_group, |s| s.opacity(0.0))
            .children(badge)
            .child(SharedString::from(row.member_count_label()));
        return base
            .gap(px(spacing::PORTAL_SIDEBAR_DOT_GAP))
            .min_h(px(crate::density::pin_height(theme)))
            .py(px(2.0))
            .rounded(px(radius::PORTAL_SIDEBAR_CHAT_RADIUS))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(
                        Icon::Users,
                        spacing::PORTAL_ICON_SIZE,
                        theme.text_tertiary(),
                    )),
            )
            .child(title_el)
            .child(meta)
            .child(trailing_action);
    }

    let has_age = !row.relative_time.trim().is_empty();
    let line1_meta = (badge.is_some() || has_age).then(|| {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.0))
            .font_family(wings_ui::faces::body())
            .font_features(tabular_nums())
            .whitespace_nowrap()
            .when(menu_open, |el| el.opacity(0.0))
            .group_hover(row_group, |s| s.opacity(0.0))
            .debug_selector(|| "sidebar-group-row-meta".to_owned())
            .children(badge)
            .when(has_age, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_size(px(META_FONT_PX))
                        .text_color(theme.text_quaternary())
                        .child(SharedString::from(row.relative_time.clone())),
                )
            })
    });

    let ring_bg = if selected {
        theme.sidebar_row_selected()
    } else if menu_open {
        theme.sidebar_hover()
    } else {
        sidebar_background(theme)
    };
    let line2 = div()
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(6.0))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(theme.text_tertiary())
        .debug_selector(|| "sidebar-group-row-sub".to_owned())
        .children(render_avatar_stack(
            &row.key,
            occ,
            faces,
            row.member_count,
            ring_bg,
            theme,
        ))
        .child(
            div()
                .min_w_0()
                .truncate()
                .child(SharedString::from(row.member_count_label())),
        );

    let tile = div()
        .flex_none()
        .w(px(TILE_SLOT_W_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(TILE_SIZE_PX))
                .rounded(px(radius::PORTAL_RADIUS_SURFACE))
                .bg(theme.chrome_hover())
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    Icon::Users,
                    spacing::PORTAL_ICON_SIZE,
                    theme.text_tertiary(),
                )),
        );

    let body = div()
        .min_w_0()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .child(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(title_el)
                .children(line1_meta),
        )
        .child(line2);

    base.gap(px(CANONICAL_GAP_PX))
        .py(px(CANONICAL_PAD_Y_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .overflow_hidden()
        .child(tile)
        .child(body)
        .child(trailing_action)
}

#[cfg(test)]
#[path = "group_chat_row_tests.rs"]
mod tests;
