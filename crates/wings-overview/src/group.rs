//! The Overview of a group chat: its agents, what they do, what waits for the user, its
//! purpose and its items (Desktop plugins/hermes-bots/canonical-group-overview.tsx).

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, Div, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;

use crate::model::{ActionHandler, OverviewAction, OverviewAvatar, OverviewState, on_click_action};
use crate::needs_you::render_needs_you_section_with_handler;
use crate::sections::display_text::center_half_away;
use crate::sections::orb::{default_avatar_index_for, render_agent_orb_with_override};
use crate::sections::{
    OVERVIEW_INSET_PX, OVERVIEW_ROW_MIN_HEIGHT_PX, SECTION_LABEL_LINE_HEIGHT_RATIO, empty_note,
    heading_link, overview_card, render_agent_name, render_agent_status_row,
    render_items_section_with_handler,
};
use crate::view::{
    AgentStatusKind, overview_column, overview_frame, overview_header, overview_scroll_container,
    render_agent_status_dot,
};

/// Faces shown before the rest becomes `+N`.
const MAX_FACES: usize = 4;
const FACE_OVERLAP_PX: f32 = 28.0;
const MEMBER_FACE_PX: f32 = 20.0;

/// How a member's or the group's state is coloured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupTone {
    #[default]
    Ready,
    Working,
    Attention,
    Failed,
    Offline,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GroupMember {
    pub id: String,
    /// Whose face it is.
    pub profile: String,
    pub name: String,
    pub avatar: Option<OverviewAvatar>,
    pub state: String,
    /// The same in full, for a screen reader: with the tool, or why it failed.
    pub says: String,
    pub tone: GroupTone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GroupOverview {
    pub name: String,
    pub status: String,
    pub tone: GroupTone,
    pub members: Vec<GroupMember>,
    pub can_manage: bool,
    pub can_edit: bool,
    pub purpose: String,
    /// What needs the user and the items, shown as for one agent.
    pub panel: OverviewState,
}

/// Renders it; `header` adds the strip with the panel's own tab.
pub fn render_group_overview(
    group: &GroupOverview,
    header: bool,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    let body = overview_scroll_container().child(
        overview_column()
            .child(hero(group, theme))
            .children(render_needs_you_section_with_handler(
                &group.panel,
                theme,
                &handler,
            ))
            .child(members(group, theme, &handler))
            .child(purpose(group, theme, &handler))
            .child(render_items_section_with_handler(
                &group.panel,
                theme,
                &handler,
            )),
    );
    overview_frame(theme)
        .debug_selector(|| "group-overview".to_owned())
        .when(header, |el| {
            el.child(overview_header(group.panel.more_open, theme, &handler))
        })
        .child(body)
}

fn hero(group: &GroupOverview, theme: &Theme) -> Div {
    let kind = match group.tone {
        GroupTone::Ready => AgentStatusKind::Ready,
        GroupTone::Working => AgentStatusKind::Working,
        GroupTone::Attention | GroupTone::Failed => AgentStatusKind::NeedsYou,
        GroupTone::Offline => AgentStatusKind::Offline,
    };
    let dot = render_agent_status_dot(kind, theme);
    let name = render_agent_name(group.name.clone(), theme);
    let status = render_agent_status_row(dot, group.status.clone(), theme);
    div()
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(16.0))
        .px(px(OVERVIEW_INSET_PX))
        .debug_selector(|| "group-overview-hero".to_owned())
        .child(faces(&group.members, theme))
        .child(center_half_away(name))
        .child(center_half_away(status))
}

fn faces(members: &[GroupMember], theme: &Theme) -> Div {
    let (ground, more) = (theme.stage(), members.len().saturating_sub(MAX_FACES));
    // Later faces lie under earlier ones, so they are drawn first.
    let shown = members.iter().take(MAX_FACES).enumerate();
    let stack = shown.rev().map(|(n, m)| {
        let id = m.id.clone();
        div()
            .debug_selector(move || format!("group-overview-face-{id}"))
            .flex_none()
            .rounded_full()
            .border(px(3.0))
            .border_color(ground)
            .when(n > 0, |el| el.ml(px(-FACE_OVERLAP_PX)))
            .child(render_agent_orb_with_override(
                &m.profile,
                m.avatar.as_ref(),
                theme,
            ))
    });
    div()
        .flex()
        .items_center()
        .justify_center()
        .max_w_full()
        .child(
            div()
                .flex()
                .flex_row_reverse()
                .items_center()
                .children(stack),
        )
        .when(more > 0, |el| {
            el.child(
                div()
                    .debug_selector(|| "group-overview-more".to_owned())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(px(36.0))
                    .h(px(36.0))
                    .ml(px(-12.0))
                    .px(px(8.0))
                    .rounded_full()
                    .border(px(3.0))
                    .border_color(ground)
                    .bg(theme.floating())
                    .shadow(theme.shadow_floating())
                    .font_family(wings_ui::faces::signal())
                    .font_weight(Theme::weight_medium())
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.text_primary())
                    .child(SharedString::from(format!("+{more}"))),
            )
        })
}

fn section(label: Div, card: Div) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .child(label.px(px(OVERVIEW_INSET_PX)).py(px(4.0)))
        .child(card)
}

fn section_title(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(relative(SECTION_LABEL_LINE_HEIGHT_RATIO))
        .text_color(theme.text_quaternary())
        .child(text)
}

fn members(group: &GroupOverview, theme: &Theme, handler: &ActionHandler) -> Div {
    let count = div()
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded_full()
        .bg(theme.brand_card())
        .text_color(theme.text_brand())
        .font_family(wings_ui::faces::signal())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(15.0))
        .font_weight(Theme::weight_display())
        .child(SharedString::from(group.members.len().to_string()));
    let label = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(section_title(strings::BOTS_CANONICAL_MEMBERS, theme))
        .child(count)
        .when(group.can_manage, |el| {
            el.child(
                icon_button(
                    "group-overview-manage",
                    Icon::Plus,
                    13.0,
                    spacing::PORTAL_ICON_SIZE + 4.0,
                    theme,
                )
                .debug_selector(|| "group-overview-manage".to_owned())
                .ml_auto()
                .role(Role::Button)
                .aria_label(strings::BOTS_GROUP_MANAGE_MEMBERS)
                .tab_index(0)
                .on_click(on_click_action(handler, OverviewAction::ManageMembers)),
            )
        });
    let rows = group.members.iter().map(|m| member(m, theme));
    section(label, overview_card(theme).children(rows))
        .debug_selector(|| "group-overview-members".to_owned())
}

fn member(m: &GroupMember, theme: &Theme) -> Stateful<Div> {
    let ink = match m.tone {
        GroupTone::Working => theme.text_brand(),
        GroupTone::Attention => theme.badge_warn_ink(),
        GroupTone::Failed => theme.badge_error_ink(),
        GroupTone::Ready | GroupTone::Offline => theme.text_tertiary(),
    };
    let id = m.id.clone();
    div()
        .id(SharedString::from(format!("group-overview-member-{id}")))
        .role(Role::ListItem)
        .aria_label(SharedString::from(format!("{}: {}", m.name, m.says)))
        .debug_selector(move || format!("group-overview-member-{id}"))
        .flex()
        .items_center()
        .gap(px(10.0))
        .w_full()
        .min_w_0()
        .min_h(px(OVERVIEW_ROW_MIN_HEIGHT_PX))
        .child(
            render_agent_orb_with_override(&m.profile, m.avatar.as_ref(), theme)
                .size(px(MEMBER_FACE_PX))
                .shadow(Vec::new()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(19.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(SharedString::from(m.name.clone())),
        )
        .child(
            div()
                .flex_none()
                .font_family(wings_ui::faces::signal())
                .font_weight(Theme::weight_display())
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(ink)
                .child(SharedString::from(m.state.clone())),
        )
}

fn purpose(group: &GroupOverview, theme: &Theme, handler: &ActionHandler) -> Div {
    let title = strings::BOTS_CANONICAL_PURPOSE_LABEL;
    let label = if group.can_edit {
        let open = OverviewAction::OpenPurpose;
        div().flex().child(
            heading_link("group-overview-purpose", title, open, theme, handler)
                .debug_selector(|| "group-overview-purpose".to_owned())
                .role(Role::Button)
                .aria_label(title)
                .tab_index(0),
        )
    } else {
        section_title(title, theme)
    };
    let card = if group.purpose.is_empty() {
        overview_card(theme).child(empty_note(strings::BOTS_CANONICAL_NO_PURPOSE, theme))
    } else {
        overview_card(theme).py(px(16.0)).child(
            div()
                .min_w_0()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(relative(1.45))
                .text_color(theme.text_secondary())
                .child(SharedString::from(group.purpose.clone())),
        )
    };
    section(label, card)
}

/// The orb of an agent that chose none, as the Overview draws it.
pub fn default_orb(profile: &str) -> u8 {
    default_avatar_index_for(profile)
}
