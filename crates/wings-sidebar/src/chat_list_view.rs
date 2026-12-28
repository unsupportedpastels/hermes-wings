//! Rows under a chat list: Show more, Load more, Show less, and what a search says about itself.

use gpui::{
    App, ClickEvent, Div, ElementId, InteractiveElement, ParentElement, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::chat_list::{ChatListAction, FoldPress, LoadOlder};
use crate::model::{
    AGENT_CHAT_CAP, SidebarAction, SidebarActionHandler, SidebarStyle, on_click_action,
};
use crate::state::SidebarState;

/// Inset of the actions that share a row (`.portal-session-less`).
const ACTION_INSET: f32 = 8.0;
const DISABLED_OPACITY: f32 = 0.6;

/// One text button of a fold row (`.portal-session-more`).
pub(crate) fn fold_button(
    id: ElementId,
    selector: &'static str,
    label: impl Into<SharedString>,
    style: SidebarStyle,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    let (hover, ink, ring) = (
        theme.sidebar_hover(),
        theme.text_primary(),
        theme.focus_ring(),
    );
    div()
        .id(id)
        .debug_selector(move || selector.to_owned())
        .flex_none()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(crate::density::row_height(
            false,
            style.metrics().chat_row_h,
            theme,
        )))
        .rounded(px(radius::PORTAL_SIDEBAR_ROW_RADIUS))
        .border_1()
        .border_color(theme.transparent())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.sidebar_meta())
        .cursor_pointer()
        .hover(move |s| s.bg(hover).text_color(ink))
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .focus(move |s| s.border_color(ring))
        .child(div().min_w_0().truncate().child(label))
}

fn lead(el: Stateful<Div>) -> Stateful<Div> {
    el.flex_1()
        .pl(px(spacing::PORTAL_SIDEBAR_CHAT_TITLE))
        .pr(px(spacing::PORTAL_SIDEBAR_CHAT_END))
}

fn load_button(
    id: ElementId,
    older: LoadOlder,
    idle: &'static str,
    style: SidebarStyle,
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let busy = older == LoadOlder::Loading;
    let label = if busy { strings::SIDEBAR_LOADING } else { idle };
    fold_button(id, "sidebar-load-older", label, style, theme)
        .when(busy, |el| el.opacity(DISABLED_OPACITY).cursor_default())
        .when(!busy, |el| el.on_click(on_click))
}

fn note(text: impl Into<SharedString>, selector: &'static str, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.to_owned())
        .min_w_0()
        .px(px(spacing::PORTAL_SIDEBAR_CHAT_START))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .text_color(theme.sidebar_meta())
        .child(text.into())
}

/// An agent's fold row: Show more, Load more and Show less, whichever apply.
///
/// Load more appears next to Show more once the list is expanded, so older chats do not wait
/// for every loaded one to be revealed first (`simplified-session-list.tsx` `SessionFoldBar`).
pub(crate) fn render_fold_row(
    state: &SidebarState,
    (profile, selected, occ): (&str, bool, usize),
    hidden: usize,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    let style = state.sidebar_style;
    let searching = state.is_searching();
    let older = if searching {
        LoadOlder::None
    } else {
        state.older(profile)
    };
    let extra = state.chat_limit(profile) - AGENT_CHAT_CAP;
    let expanded = !searching && extra > 0;
    let total = state.clusters_slice_for(profile, selected).len();
    let collapsible = expanded && total > AGENT_CHAT_CAP;
    let more = hidden > 0;
    let load = older != LoadOlder::None && (!more || expanded);
    if !more && !load && !collapsible {
        return None;
    }
    let epoch = state.chat_list.fold_epoch;
    let scope = format!("{epoch}:{searching}:{profile}");
    let id = |prefix| crate::model::item_id(prefix, &scope, occ);
    let act = |action| {
        let click = on_click_action(handler, SidebarAction::ChatList(action));
        move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
            let previous = cx
                .has_global::<FoldPress>()
                .then(|| cx.remove_global::<FoldPress>());
            cx.set_global(FoldPress {
                epoch,
                searching,
                window: window.window_handle().window_id(),
            });
            click(event, window, cx);
            cx.remove_global::<FoldPress>();
            if let Some(prior) = previous {
                cx.set_global(prior);
            }
        }
    };
    let mut row = div()
        .debug_selector(|| "sidebar-fold-row".to_owned())
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .min_w_0()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .when(expanded, |el| {
            el.border_t_1().border_color(theme.border_divider())
        });
    if more {
        // The plus keeps the count honest: the server still has chats the list does not.
        let plus = if older == LoadOlder::None { "" } else { "+" };
        let label = format!(
            "{} ({hidden}{plus})",
            strings::SIMPLIFIED_AGENTS_SHOW_MORE_CHATS
        );
        row = row.child(
            lead(fold_button(
                id("sidebar-show-more"),
                "sidebar-show-more",
                label,
                style,
                theme,
            ))
            .on_click(act(ChatListAction::ShowMore(profile.to_owned()))),
        );
    }
    if load {
        let button = load_button(
            id("sidebar-load-older"),
            older,
            strings::SIDEBAR_LOAD_MORE,
            style,
            theme,
            act(ChatListAction::LoadOlder(profile.to_owned())),
        );
        row = row.child(if more {
            button.px(px(ACTION_INSET))
        } else {
            lead(button)
        });
    }
    if collapsible {
        let button = fold_button(
            id("sidebar-show-less"),
            "sidebar-show-less",
            strings::SIMPLIFIED_AGENTS_SHOW_FEWER_CHATS,
            style,
            theme,
        )
        .on_click(act(ChatListAction::ShowLess(profile.to_owned())));
        row = row.child(if more || load {
            button.px(px(ACTION_INSET))
        } else {
            lead(button)
        });
    }
    let failed = older == LoadOlder::Failed;
    Some(
        div()
            .flex_none()
            .flex()
            .flex_col()
            .min_w_0()
            .when(failed, |el| {
                el.child(note(
                    strings::SIDEBAR_PROJECT_LOAD_FAILED,
                    "sidebar-older-failed",
                    theme,
                ))
            })
            .child(row),
    )
}

/// "Load older" at the end of an open project (`portal-project-load-older`).
pub(crate) fn render_project_older(
    older: LoadOlder,
    (profile, project_id): (&str, &str),
    occ: usize,
    style: SidebarStyle,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    if older == LoadOlder::None {
        return None;
    }
    let action = ChatListAction::LoadOlderInProject {
        profile: profile.to_owned(),
        project_id: project_id.to_owned(),
    };
    let button = load_button(
        crate::model::item_id("sidebar-project-older", project_id, occ),
        older,
        strings::SIDEBAR_LOAD_OLDER,
        style,
        theme,
        on_click_action(handler, SidebarAction::ChatList(action)),
    );
    Some(
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .when(older == LoadOlder::Failed, |el| {
                el.child(note(
                    strings::SIDEBAR_PROJECT_LOAD_FAILED,
                    "sidebar-older-failed",
                    theme,
                ))
            })
            .child(lead(button)),
    )
}

/// "Something went wrong" when no agent could be searched, or "No chats match" once settled.
pub(crate) fn render_search_note(state: &SidebarState, found: bool, theme: &Theme) -> Option<Div> {
    if !state.is_searching() {
        return None;
    }
    let search = &state.chat_list.search;
    if search.failed {
        return Some(
            note(
                strings::ERRORS_GENERIC_FAILURE,
                "sidebar-search-failed",
                theme,
            )
            .text_color(theme.status_error_ink()),
        );
    }
    if found || search.pending {
        return None;
    }
    Some(crate::sidebar_states::render_no_match(
        &state.search_query,
        theme,
    ))
}
