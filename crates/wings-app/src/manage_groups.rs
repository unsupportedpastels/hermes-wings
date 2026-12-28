//! Manage groups (`GroupDialog`, `create-dialog.tsx`): which group chats an agent belongs to.
//!
//! Every group any agent names is offered. A tick is saved on the agent itself, on its own
//! machine, and at once; an agent whose machine is offline cannot be changed. A new name opens
//! New group chat with the agent and the name filled in.

use gpui::{
    AppContext, Context, Deferred, Div, Entity, FocusHandle, Focusable, InteractiveElement,
    KeyDownEvent, MouseButton, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder,
    relative,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::agent_menu as copy;
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::bot_meta::BotMetaPatch;
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::model::{HostConnectionState, decode_fleet_agent_target};
use wings_tokens::generated::{font_size, line_height_ratio, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};

use super::{label_of, save};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_dialog::{input_box, modal_card};
use crate::workspace_mutations::group_chat_glue as gc;

type C<'a> = Context<'a, WingsWorkspace>;

const DIALOG_ID: &str = "manage-groups";
/// `max-w-sm`.
const MAX_W: f32 = 384.0;
/// The close button sits this far out in the padding.
const CLOSE_OUT: f32 = 14.0;
const DESC_GAP: f32 = 4.0;
const FIELD_H: f32 = 36.0;
const LIST_MAX_H: f32 = 256.0;
const ROW_H: f32 = 32.0;
const ROW_GAP: f32 = 8.0;
const CHECK_PX: f32 = 16.0;
const FOCUS_RING_PX: f32 = 1.0;

/// The open dialog.
pub(crate) struct ManageGroups {
    /// The agent's card key.
    pub(crate) key: String,
    pub(crate) name: Entity<ComposerInput>,
    focus: FocusHandle,
    _typed: Subscription,
}

pub(crate) fn open(ws: &mut WingsWorkspace, key: &str, window: &mut Window, cx: &mut C<'_>) {
    let hint = if known_groups(ws).is_empty() {
        s::BOTS_GROUP_NAME_PLACEHOLDER
    } else {
        s::BOTS_GROUP_NEW_GROUP
    };
    let name = cx.new(|cx| ComposerInput::new(hint, true, cx).with_primary_selection());
    let typed = cx.subscribe_in(&name, window, |ws, _, event, window, cx| match event {
        ComposerInputEvent::Changed(_) => cx.notify(),
        ComposerInputEvent::Submit(_) => create(ws, window, cx),
        ComposerInputEvent::Escape => close(ws, window, cx),
        _ => {}
    });
    window.focus(&name.read(cx).focus_handle(cx), cx);
    ws.live.agent_meta.groups = Some(ManageGroups {
        key: key.to_owned(),
        name,
        focus: cx.focus_handle(),
        _typed: typed,
    });
    cx.notify();
}

fn close(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut C<'_>) {
    if ws.live.agent_meta.groups.take().is_some() {
        ws.restore_root_focus(Some(window), cx);
        cx.notify();
    }
}

/// Every group an agent on any machine names, by name (`knownGroups`).
fn known_groups(ws: &WingsWorkspace) -> Vec<String> {
    let facts = ws.workspace.sidebar.bots.facts.values();
    let mut groups: Vec<String> = facts.flat_map(|f| f.groups.iter().cloned()).collect();
    groups.sort_by_cached_key(|g| (g.to_lowercase(), g.clone()));
    groups.dedup();
    groups
}

fn groups_of(ws: &WingsWorkspace, key: &str) -> Vec<String> {
    let facts = ws.workspace.sidebar.bots.facts.get(key);
    facts.map(|f| f.groups.clone()).unwrap_or_default()
}

/// The machine to reconnect before `key` can be changed: a change saved while it is away would
/// be undone when it returns.
fn offline_machine(ws: &WingsWorkspace, key: &str) -> Option<String> {
    let (machine, _) = decode_fleet_agent_target(key)?;
    let mut groups = ws.workspace.sidebar.fleet_groups.iter();
    match groups.find(|g| g.connection_id == machine) {
        Some(g) if g.status == HostConnectionState::Connected => None,
        Some(g) => Some(g.label.clone()),
        None => Some(machine.to_owned()),
    }
}

/// Joins or leaves `groups`, unless the agent's machine is away.
fn set(ws: &mut WingsWorkspace, groups: Vec<(String, bool)>, cx: &mut C<'_>) {
    let Some(key) = ws.live.agent_meta.groups.as_ref().map(|g| g.key.clone()) else {
        return;
    };
    if groups.is_empty() || offline_machine(ws, &key).is_some() {
        return;
    }
    let label = label_of(ws, &key);
    for (group, joined) in &groups {
        let said = copy::group_changed(&label, group, *joined);
        ws.toast(&said, None, Tone::Neutral, cx);
    }
    let patch = BotMetaPatch {
        groups,
        ..BotMetaPatch::default()
    };
    save(ws, &key, patch, cx);
}

/// Hands the typed name and the agent to New group chat, which has the gateway run it.
fn create(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut C<'_>) {
    let Some(dialog) = &ws.live.agent_meta.groups else {
        return;
    };
    let name = dialog.name.read(cx).text().trim().to_owned();
    let key = dialog.key.clone();
    if name.is_empty() || offline_machine(ws, &key).is_some() {
        return;
    }
    ws.live.agent_meta.groups = None;
    gc::open_create_dialog(ws, Some(window), cx);
    if ws.group_chats.create.is_some() {
        gc::toggle_candidate(ws, &key, cx);
        let input = ws.group_chats.name_input.clone();
        input.update(cx, |input, cx| input.set_text(name, cx));
    }
}

pub(crate) fn attach(ws: &WingsWorkspace, root: Div, theme: &Theme, cx: &C<'_>) -> Div {
    match &ws.live.agent_meta.groups {
        Some(dialog) => root.children(render(ws, dialog, theme, cx)),
        None => root,
    }
}

fn row(
    at: usize,
    group: &str,
    joined: bool,
    locked: bool,
    theme: &Theme,
    cx: &C<'_>,
) -> Stateful<Div> {
    let (hover, ring) = (theme.floating_hover(), theme.focus_ring());
    let group = group.to_owned();
    let name = SharedString::from(group.clone());
    let selector = format!("manage-groups-row-{group}");
    let tile = div()
        .flex_none()
        .size(px(CHECK_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1();
    let tile = if joined {
        tile.flex()
            .items_center()
            .justify_center()
            .border_color(theme.brand())
            .bg(theme.brand())
            .child(icon(Icon::Check, CHECK_PX - 2.0, theme.text_on_brand()))
    } else {
        tile.border_color(theme.border_strong())
    };
    div()
        .id(("manage-groups-row", at))
        .debug_selector(move || selector)
        .role(Role::CheckBox)
        .aria_label(name.clone())
        .aria_toggled(if joined {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .flex()
        .items_center()
        .gap(px(ROW_GAP))
        .px(px(ROW_GAP - FOCUS_RING_PX))
        .h(px(ROW_H))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border(px(FOCUS_RING_PX))
        .border_color(theme.transparent())
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .text_color(theme.text_primary())
        .child(tile.when(locked, |el| el.opacity(theme.opacity_disabled())))
        .child(div().min_w_0().truncate().child(name))
        .when(!locked, |el| {
            el.tab_index(0)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .focus_visible(move |s| s.border_color(ring))
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    set(ws, vec![(group.clone(), !joined)], cx);
                }))
        })
}

fn render(ws: &WingsWorkspace, dialog: &ManageGroups, theme: &Theme, cx: &C<'_>) -> Vec<Deferred> {
    let key = &dialog.key;
    let (known, joined) = (known_groups(ws), groups_of(ws, key));
    let away = offline_machine(ws, key);
    let locked = away.is_some();
    let text = |size: f32, ink| div().text_size(px(size)).text_color(ink);
    let title = text(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE, theme.text_primary())
        .font_family(wings_ui::faces::display())
        .line_height(relative(line_height_ratio::TEXT_DS_DISPLAY_LG_LINE_HEIGHT))
        .child(s::BOTS_GROUP_MANAGE_TITLE);
    let dismiss = icon_button("manage-groups-close", Icon::Close, 16.0, 24.0, theme)
        .mt(px(-CLOSE_OUT))
        .mr(px(-CLOSE_OUT))
        .aria_label(s::COMMON_CLOSE)
        .on_click(cx.listener(|ws, _, window, cx| close(ws, window, cx)));
    let rows = known.iter().enumerate();
    let rows = rows.map(|(at, g)| row(at, g, joined.contains(g), locked, theme, cx));
    let list = div()
        .id("manage-groups-list")
        .max_h(px(LIST_MAX_H))
        .overflow_y_scroll()
        .child(div().flex().flex_col().gap(px(6.0)).children(rows));
    let ready = !locked && !dialog.name.read(cx).text().trim().is_empty();
    let join = button(
        "manage-groups-create",
        s::BOTS_GROUP_CREATE_AND_JOIN,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "manage-groups-create".to_owned())
    .flex_none();
    let join = if ready {
        join.on_click(cx.listener(|ws, _, window, cx| create(ws, window, cx)))
    } else {
        join.opacity(theme.opacity_disabled()).cursor_default()
    };
    let leaving = joined.clone();
    let leave = button(
        "manage-groups-leave",
        s::BOTS_BOT_REMOVE_FROM_ALL_GROUPS,
        ButtonVariant::Ghost,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "manage-groups-leave".to_owned());
    let leave = if locked {
        leave.opacity(theme.opacity_disabled()).cursor_default()
    } else {
        leave.on_click(cx.listener(move |ws, _, _, cx| {
            let all = leaving.iter().map(|g| (g.clone(), false)).collect();
            set(ws, all, cx);
        }))
    };
    let field = input_box("manage-groups-name", &dialog.name, None, false, theme);
    let body = div()
        .flex()
        .flex_col()
        .gap(px(spacing::DIALOG_BODY_GAP))
        .on_key_down(cx.listener(|ws, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                close(ws, window, cx);
            }
        }))
        .child(
            div()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .child(title)
                        .child(dismiss),
                )
                .child(
                    text(font_size::PORTAL_TYPE_UI_SIZE, theme.text_secondary())
                        .mt(px(DESC_GAP))
                        .line_height(relative(line_height_ratio::TEXT_DS_BODY_LINE_HEIGHT))
                        .child(s::BOTS_GROUP_MANAGE_DESC),
                ),
        )
        .when(!known.is_empty(), |el| el.child(list))
        .children(away.map(|machine| {
            text(font_size::PORTAL_TYPE_META_SIZE, theme.text_tertiary())
                .debug_selector(|| "manage-groups-locked".to_owned())
                .child(copy::groups_offline(&machine, &label_of(ws, key)))
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    field
                        .h(px(FIELD_H))
                        .when(locked, |el| el.opacity(theme.opacity_disabled())),
                )
                .child(join),
        )
        .when(!joined.is_empty(), |el| el.child(div().flex().child(leave)));
    let card = modal_card(DIALOG_ID, MAX_W, 0.0, &dialog.focus, theme, cx)
        .role(Role::Dialog)
        .aria_label(s::BOTS_GROUP_MANAGE_TITLE)
        .p(px(spacing::DIALOG_BODY_PADDING))
        .child(body);
    let sheet = div()
        .id("manage-groups-backdrop")
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .bg(theme.scrim())
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|ws, _, window, cx| {
                cx.stop_propagation();
                close(ws, window, cx);
            }),
        )
        .child(card);
    vec![deferred_layer(
        div().absolute().inset_0().child(sheet),
        MODAL_CONTENT,
    )]
}

#[cfg(test)]
#[path = "manage_groups_tests.rs"]
mod tests;
