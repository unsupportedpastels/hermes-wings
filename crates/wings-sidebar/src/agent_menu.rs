//! The agent card's menu, shared by its three-dot button and right-click.
//!
//! Mirrors `PortalAgentMenuItems` (`portal-agent-menu.tsx:87-245`). Entries for an agent on
//! another machine carry that machine's id and are carried out there; an entry Wings cannot carry
//! out is left out, never shown dead.

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    Anchor, AnyView, App, AppContext, Bounds, ClipboardItem, Context, Deferred, Div, Entity,
    FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Point,
    Render, RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::menu::{MENU_ROW_PX, deferred_anchored_menu};
use wings_ui::z_order;

use self::bots::{NewThing, bot_entries, entry_row, open_submenu, render_submenu, submenu_key};
use super::{agent_order, agent_sections};
use crate::context_menu::build_context_menu_separator;
use crate::context_menu::gateway_menu::{SidebarGatewayMenu, menu_surface_shell};
use crate::context_menu::project_menu::{
    RenameDraft, RenameKeyOutcome, apply_rename_key, render_rename_field,
};
use crate::model::{
    ProfileMenuAction, ProfileMenuKind, ProjectAction, ProjectOwner, ProjectTarget, SidebarAction,
    SidebarActionHandler, SidebarState, decode_fleet_agent_target, item_id,
};

#[path = "agent_menu_bots.rs"]
mod bots;

const MENU_OFFSET_Y_PX: f32 = 4.0;
/// `.portal-agent-menu { width: 18rem }`.
const MENU_WIDTH_PX: f32 = 288.0;
/// `.portal-hidden-help { width: 20rem; padding: 1rem }`.
const HELP_WIDTH_PX: f32 = 320.0;
const HELP_PAD_PX: f32 = 16.0;
const HELP_LINE_HEIGHT: f32 = 1.5;
const HELP_GAP_PX: f32 = 12.0;
const HELP_LIST_GAP_PX: f32 = 8.0;
const FIELD_MIN_H_PX: f32 = 28.0;
/// `data-[disabled]:opacity-50` on a menu row.
pub(crate) const DISABLED_OPACITY: f32 = 0.5;

/// What choosing an entry does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AgentMenuChoice {
    Emit(SidebarAction),
    /// Turns the menu into a name field for something new.
    Name(NewThing),
    /// Opens a second menu beside this one.
    Submenu(Vec<AgentMenuEntry>),
}

/// One entry of the agent menu.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentMenuEntry {
    pub(crate) id: SharedString,
    pub(crate) label: SharedString,
    pub(crate) glyph: Option<Icon>,
    /// `Some` for a setting that is on or off.
    pub(crate) checked: Option<bool>,
    pub(crate) disabled: bool,
    /// Starts a new group: a separator is drawn above it.
    pub(crate) starts_group: bool,
    pub(crate) choice: AgentMenuChoice,
}

impl AgentMenuEntry {
    pub(crate) fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        glyph: Option<Icon>,
        choice: AgentMenuChoice,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            glyph,
            checked: None,
            disabled: false,
            starts_group: false,
            choice,
        }
    }

    pub(crate) fn starting_group(self) -> Self {
        Self {
            starts_group: true,
            ..self
        }
    }
}

/// Resolves the `(label, icon, next_hidden)` triple for the Hide/Unhide row.
pub(crate) const fn hide_toggle_spec(is_hidden: bool) -> (&'static str, Icon, bool) {
    if is_hidden {
        (
            strings::REDESIGN_HIDDEN_AGENT_SHOW_IN_CHAT_LIST,
            Icon::Eye,
            false,
        )
    } else {
        (strings::REDESIGN_HIDDEN_AGENT_HIDE, Icon::EyeOff, true)
    }
}

/// Lists the entries for the card keyed by `key` (profile or encoded fleet key), in main's order.
pub(crate) fn agent_menu_entries(state: &SidebarState, key: &str) -> Vec<AgentMenuEntry> {
    let remote = decode_fleet_agent_target(key);
    let (connection_id, profile) = match remote {
        Some((connection, profile)) => (Some(connection.to_owned()), profile),
        None => (None, key),
    };
    let entry = |id: &'static str, label: &'static str, glyph, choice| {
        AgentMenuEntry::new(id, label, glyph, choice)
    };
    let act = |kind| {
        AgentMenuChoice::Emit(SidebarAction::ProfileMenu(ProfileMenuAction {
            connection_id: connection_id.clone(),
            profile: Some(profile.to_owned()),
            kind,
        }))
    };
    let mut entries = vec![entry(
        "sidebar-agent-ctx-manage",
        strings::REDESIGN_HIDDEN_AGENT_MANAGE_AGENT,
        Some(Icon::AgentRobot),
        act(ProfileMenuKind::ManageAgent),
    )];
    if state.menu_agent_elsewhere {
        entries.push(entry(
            "sidebar-agent-ctx-computer",
            strings::SETTINGS_GATEWAY_USER_DEVICE_SECTION,
            Some(Icon::Monitor),
            AgentMenuChoice::Emit(SidebarAction::AgentComputer(key.to_owned())),
        ));
    }
    // A project and a window open on the connected machine only.
    if remote.is_none() {
        entries.extend([
            entry(
                "sidebar-agent-ctx-new-project",
                strings::SIDEBAR_PROJECTS_NEW_BUTTON,
                Some(Icon::Folder),
                AgentMenuChoice::Emit(SidebarAction::Project(ProjectAction::OpenCreate {
                    owner: ProjectOwner {
                        connection_id: None,
                        profile: profile.to_owned(),
                    },
                    move_session: None,
                })),
            ),
            entry(
                "sidebar-agent-ctx-new-window",
                strings::SIDEBAR_ROW_NEW_WINDOW,
                Some(Icon::WindowFrame),
                act(ProfileMenuKind::NewWindow),
            ),
        ]);
    }
    entries.push(entry(
        "sidebar-agent-ctx-export",
        strings::PROFILES_EXPORT_PROFILE,
        Some(Icon::Upload),
        act(ProfileMenuKind::ExportAgent),
    ));
    entries.extend(bot_entries(state, key, act));
    if remote.is_none() {
        entries.extend(move_entries(state, key));
    }
    let (label, glyph, next_hidden) = hide_toggle_spec(!state.is_agent_visible(key));
    let hide = entry(
        "sidebar-agent-ctx-toggle-hidden",
        label,
        Some(glyph),
        AgentMenuChoice::Emit(SidebarAction::SetAgentHidden(key.to_owned(), next_hidden)),
    );
    entries.push(hide.starting_group());
    entries
}

/// Move up / Move down among its machine's (and section's) agents; absent for an agent that is
/// alone there or not listed.
fn move_entries(state: &SidebarState, key: &str) -> Vec<AgentMenuEntry> {
    let machine_key = agent_order::machine_order_key(state.connection_id.as_deref());
    let mut listed = agent_sections::listed(state);
    listed.retain(|a| state.bots.same_run(&a.profile, key));
    let at = listed.iter().position(|a| a.profile == key);
    let Some(at) = at.filter(|_| listed.len() > 1) else {
        return Vec::new();
    };
    let step = |id: &'static str, label: &'static str, neighbor: Option<usize>| {
        let to = neighbor.and_then(|i| listed.get(i));
        let reorder = SidebarAction::ReorderAgent {
            machine_key: machine_key.clone(),
            from_profile: key.to_owned(),
            to_profile: to.map_or_else(|| key.to_owned(), |a| a.profile.clone()),
        };
        AgentMenuEntry {
            disabled: to.is_none(),
            ..AgentMenuEntry::new(id, label, None, AgentMenuChoice::Emit(reorder))
        }
    };
    let up = step(
        "sidebar-agent-ctx-move-up",
        strings::SIDEBAR_GATEWAY_GROUPS_MOVE_UP,
        at.checked_sub(1),
    );
    let down = step(
        "sidebar-agent-ctx-move-down",
        strings::SIDEBAR_GATEWAY_GROUPS_MOVE_DOWN,
        Some(at + 1),
    );
    vec![up.starting_group(), down]
}

/// The next usable entry from `active` in direction `step`, wrapping at both ends.
pub(crate) fn step_active(
    entries: &[AgentMenuEntry],
    active: Option<usize>,
    step: isize,
) -> Option<usize> {
    let len = isize::try_from(entries.len()).ok().filter(|len| *len > 0)?;
    let start = match active {
        Some(at) => isize::try_from(at).ok()?,
        None if step > 0 => -1,
        None => len,
    };
    (1..=len)
        .filter_map(|n| usize::try_from((start + step * n).rem_euclid(len)).ok())
        .find(|at| !entries[*at].disabled)
}

pub(crate) struct AgentMenuUi {
    focus: FocusHandle,
    /// Where focus was when the menu opened; it goes back there on close.
    previous: Option<FocusHandle>,
    active: Option<usize>,
    /// The entry whose second menu is open, and the highlighted entry in that menu.
    pub(crate) submenu: Option<(usize, Option<usize>)>,
    pub(crate) submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
    submenu_row: Rc<Cell<Bounds<Pixels>>>,
    /// The name typed so far while the menu is a name field.
    draft: Option<(NewThing, RenameDraft)>,
}

/// Hands focus back unless something else has already taken it.
fn restore_focus(ui: &Entity<AgentMenuUi>, window: &mut Window, cx: &mut App) {
    let (focus, previous) = ui.update(cx, |ui, _| (ui.focus.clone(), ui.previous.take()));
    if let Some(previous) = previous {
        window.defer(cx, move |window, cx| {
            if focus.is_focused(window) || window.focused(cx).is_none() {
                window.focus(&previous, cx);
            }
        });
    }
}

pub(crate) fn choose(
    entry: &AgentMenuEntry,
    ui: &Entity<AgentMenuUi>,
    handler: &SidebarActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    if entry.disabled {
        return;
    }
    match &entry.choice {
        AgentMenuChoice::Name(thing) => ui.update(cx, |ui, cx| {
            ui.draft = Some((*thing, RenameDraft::default()));
            ui.submenu = None;
            cx.notify();
        }),
        // The rows open it themselves: they know their place in the list.
        AgentMenuChoice::Submenu(_) => {}
        AgentMenuChoice::Emit(action) => {
            restore_focus(ui, window, cx);
            handler(SidebarAction::DismissContextMenu, window, cx);
            handler(action.clone(), window, cx);
        }
    }
}

struct HiddenAgentHelp {
    theme: Theme,
}

impl Render for HiddenAgentHelp {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.theme;
        let tick = theme.color(colors::PORTAL_STATUS_ONLINE);
        let point = |text: &'static str| {
            div()
                .flex()
                .items_start()
                .gap(px(HELP_GAP_PX))
                .child(icon(Icon::Check, spacing::PORTAL_ICON_SIZE, tick))
                .child(div().flex_1().min_w_0().child(text))
        };
        div()
            .debug_selector(|| "sidebar-agent-hidden-help".to_owned())
            .w(px(HELP_WIDTH_PX))
            .p(px(HELP_PAD_PX))
            .flex()
            .flex_col()
            .gap(px(HELP_GAP_PX))
            .rounded(px(radius::PORTAL_RADIUS_CARD))
            .bg(theme.floating())
            .border_1()
            .border_color(theme.border_floating())
            .shadow(theme.shadow_floating())
            .font_family(wings_ui::faces::body())
            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
            .line_height(gpui::relative(HELP_LINE_HEIGHT))
            .font_weight(Theme::weight_regular())
            .text_color(theme.text_secondary())
            .child(
                div()
                    .font_weight(Theme::weight_semibold())
                    .text_color(theme.text_primary())
                    .child(strings::REDESIGN_HIDDEN_AGENT_HIDDEN_NOT_MUTED),
            )
            .child(strings::REDESIGN_HIDDEN_AGENT_HIDE_DESCRIPTION)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(HELP_LIST_GAP_PX))
                    .child(point(strings::REDESIGN_HIDDEN_AGENT_NOTIFICATIONS_CONTINUE))
                    .child(point(strings::REDESIGN_HIDDEN_AGENT_ATTENTION_EXPLANATION)),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(theme.border_hairline())
                    .pt(px(HELP_GAP_PX))
                    .text_color(theme.text_tertiary())
                    .child(strings::REDESIGN_HIDDEN_AGENT_RESTORE_EXPLANATION),
            )
    }
}

fn hidden_agent_help(theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| HiddenAgentHelp { theme }).into()
}

/// The open menu: its entries (or the name field) with keyboard focus.
#[derive(IntoElement)]
pub(crate) struct AgentMenu {
    pub(crate) key: String,
    pub(crate) entries: Vec<AgentMenuEntry>,
    pub(crate) theme: Theme,
    pub(crate) handler: SidebarActionHandler,
}

impl AgentMenu {
    pub(crate) fn new(
        state: &SidebarState,
        key: &str,
        theme: &Theme,
        handler: &SidebarActionHandler,
    ) -> Self {
        Self {
            key: key.to_owned(),
            entries: agent_menu_entries(state, key),
            theme: *theme,
            handler: Rc::clone(handler),
        }
    }

    fn row(&self, at: usize, active: bool, ui: &Entity<AgentMenuUi>) -> Stateful<Div> {
        let entry = self.entries[at].clone();
        let disabled = entry.disabled;
        let explains = matches!(
            entry.choice,
            AgentMenuChoice::Emit(SidebarAction::SetAgentHidden(_, true))
        );
        let opens = matches!(entry.choice, AgentMenuChoice::Submenu(_));
        let theme = self.theme;
        let (hover_ui, click_ui) = (ui.clone(), ui.clone());
        let handler = Rc::clone(&self.handler);
        entry_row(&entry, active, &theme)
            .on_hover(move |over, _, cx| {
                let next = (*over && !disabled).then_some(at);
                hover_ui.update(cx, |ui, cx| {
                    // Leaving a row for its open second menu keeps both lit.
                    let submenu = match (next, ui.submenu) {
                        (Some(at), Some((open, _))) if at == open => ui.submenu,
                        (Some(at), _) => opens.then_some((at, None)),
                        (None, open) => open,
                    };
                    let active = next.or(submenu.map(|(open, _)| open));
                    if (ui.active, ui.submenu) != (active, submenu) {
                        (ui.active, ui.submenu) = (active, submenu);
                        cx.notify();
                    }
                });
            })
            .when(explains, |el| {
                el.timed_tooltip(TipKind::Instant, move |_, cx| hidden_agent_help(theme, cx))
                    .child(
                        div()
                            .ml_auto()
                            .flex_none()
                            .debug_selector(|| "sidebar-agent-hide-info".to_owned())
                            .when(!active, Styled::invisible)
                            .child(icon(
                                Icon::Info,
                                spacing::PORTAL_ICON_SIZE,
                                theme.text_tertiary(),
                            )),
                    )
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if opens {
                    open_submenu(&click_ui, at, None, cx);
                } else {
                    choose(&entry, &click_ui, &handler, window, cx);
                }
            })
    }

    fn name_field(&self, thing: NewThing, draft: &RenameDraft, ui: &Entity<AgentMenuUi>) -> Div {
        let copy = thing.copy();
        let theme = &self.theme;
        let field = render_rename_field(draft, copy.placeholder, FIELD_MIN_H_PX, theme)
            .id("sidebar-agent-project-field")
            .debug_selector(|| "sidebar-agent-project-field".to_owned())
            .role(Role::TextInput)
            .aria_label(copy.label);
        let create = thing.create(&self.key, draft.as_str());
        let (back_ui, create_ui) = (ui.clone(), ui.clone());
        let handler = Rc::clone(&self.handler);
        let cancel = button(
            "sidebar-agent-project-cancel",
            strings::COMMON_CANCEL,
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            theme,
        )
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            back_ui.update(cx, |ui, cx| {
                ui.draft = None;
                cx.notify();
            });
        });
        let submit = button(
            "sidebar-agent-project-create",
            copy.create,
            ButtonVariant::Primary,
            ButtonSize::Sm,
            theme,
        )
        .debug_selector(|| "sidebar-agent-project-create".to_owned())
        .when(create.is_none(), |el| el.opacity(DISABLED_OPACITY))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(action) = create.clone() {
                restore_focus(&create_ui, window, cx);
                handler(action, window, cx);
            }
        });
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .px(px(MENU_ROW_PX))
            .py(px(spacing::PORTAL_SPACE_TIGHT))
            .gap(px(spacing::PORTAL_SPACE_COMPACT))
            .child(
                div()
                    .font_weight(Theme::weight_semibold())
                    .text_color(theme.text_secondary())
                    .child(copy.title),
            )
            .child(field)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(spacing::PORTAL_SPACE_TIGHT))
                    .child(cancel)
                    .child(submit),
            )
    }
}

fn handle_key(
    event: &KeyDownEvent,
    key: &str,
    entries: &[AgentMenuEntry],
    ui: &Entity<AgentMenuUi>,
    handler: &SidebarActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    cx.stop_propagation();
    let close = |action: SidebarAction, window: &mut Window, cx: &mut App| {
        restore_focus(ui, window, cx);
        handler(action, window, cx);
    };
    if let Some((thing, mut draft)) = ui.read(cx).draft.clone() {
        let mut clip_in = cx.read_from_clipboard().and_then(|c| c.text());
        let mut written: Option<String> = None;
        let outcome = apply_rename_key(
            &mut draft,
            "",
            &ProjectTarget::default(),
            event,
            || clip_in.take(),
            |s| written = Some(s),
        );
        if let Some(text) = written {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        match outcome {
            RenameKeyOutcome::Dismiss => close(SidebarAction::DismissContextMenu, window, cx),
            RenameKeyOutcome::Submit(_) => {
                if let Some(action) = thing.create(key, draft.as_str()) {
                    close(action, window, cx);
                }
            }
            RenameKeyOutcome::Changed => ui.update(cx, |ui, cx| {
                ui.draft = Some((thing, draft));
                cx.notify();
            }),
            RenameKeyOutcome::Ignored => {}
        }
        return;
    }
    if event.keystroke.modifiers.modified() {
        return;
    }
    if submenu_key(event, entries, ui, handler, window, cx) {
        return;
    }
    let active = ui.read(cx).active;
    let next = match event.keystroke.key.as_str() {
        "escape" => return close(SidebarAction::DismissContextMenu, window, cx),
        "enter" | "space" => {
            if let Some(entry) = active.and_then(|at| entries.get(at))
                && !event.is_held
            {
                choose(entry, ui, handler, window, cx);
            }
            return;
        }
        "down" => step_active(entries, active, 1),
        "up" => step_active(entries, active, -1),
        "home" => step_active(entries, None, 1),
        "end" => step_active(entries, None, -1),
        _ => return,
    };
    ui.update(cx, |ui, cx| {
        ui.active = next;
        cx.notify();
    });
}

impl RenderOnce for AgentMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let first = step_active(&self.entries, None, 1);
        let ui = window.use_keyed_state(
            item_id("sidebar-agent-menu-ui", &self.key, 0),
            cx,
            move |window, cx| {
                let focus = cx.focus_handle();
                let target = focus.clone();
                window.defer(cx, move |window, cx| window.focus(&target, cx));
                AgentMenuUi {
                    focus,
                    previous: window.focused(cx),
                    // Opened from the keyboard, the first entry is already under it.
                    active: first.filter(|_| window.last_input_was_keyboard()),
                    submenu: None,
                    submenu_bounds: Rc::default(),
                    submenu_row: Rc::default(),
                    draft: None,
                }
            },
        );
        let (focus, active, draft, submenu, submenu_bounds, submenu_row) = {
            let ui = ui.read(cx);
            (
                ui.focus.clone(),
                ui.active,
                ui.draft.clone(),
                ui.submenu,
                Rc::clone(&ui.submenu_bounds),
                Rc::clone(&ui.submenu_row),
            )
        };
        let body = match draft {
            Some((thing, draft)) => self.name_field(thing, &draft, &ui),
            None => (0..self.entries.len()).fold(
                div().w_full().min_w_0().flex().flex_col(),
                |list, at| {
                    let open = submenu.filter(|(open, _)| *open == at);
                    let mut slot = div().child(self.row(at, active == Some(at), &ui));
                    if let AgentMenuChoice::Submenu(entries) = &self.entries[at].choice {
                        let seen = Rc::clone(&submenu_row);
                        slot = slot.on_children_prepainted(move |drawn, _, _| {
                            if let Some(bounds) = drawn.first() {
                                seen.set(*bounds);
                            }
                        });
                        if let Some((_, lit)) = open {
                            slot = slot.child(render_submenu(
                                entries,
                                lit,
                                &ui,
                                submenu_row.get(),
                                &submenu_bounds,
                                &self.theme,
                                &self.handler,
                            ));
                        }
                    }
                    list.when(self.entries[at].starts_group, |el| {
                        el.child(build_context_menu_separator(&self.theme))
                    })
                    .child(slot)
                },
            ),
        };
        // The shell's outside press dismisses; hand focus back on the way out.
        let (away_ui, outer) = (ui.clone(), Rc::clone(&self.handler));
        let shell_handler: SidebarActionHandler = Rc::new(move |action, window, cx| {
            // The second menu hangs outside this one's bounds; a press on it is not outside.
            let away = away_ui.read(cx);
            if away.submenu.is_some()
                && away.submenu_bounds.get().contains(&window.mouse_position())
            {
                return;
            }
            restore_focus(&away_ui, window, cx);
            outer(action, window, cx);
        });
        let surface = menu_surface_shell("sidebar-agent-menu", &self.theme, &shell_handler, body)
            .w(px(MENU_WIDTH_PX));
        let Self {
            key,
            entries,
            handler,
            ..
        } = self;
        div()
            .id("sidebar-agent-menu-host")
            .role(Role::Menu)
            .aria_label(strings::REDESIGN_HIDDEN_AGENT_ACTIONS)
            .track_focus(&focus)
            .on_key_down(move |event, window, cx| {
                handle_key(event, &key, &entries, &ui, &handler, window, cx);
            })
            .child(surface)
    }
}

/// Renders the agent menu at the pointer, or end-aligned under the three-dot button.
pub(crate) fn render_agent_menu(
    state: &SidebarState,
    key: &str,
    menu: &SidebarGatewayMenu,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Deferred {
    let corner = if menu.from_button {
        Anchor::TopRight
    } else {
        Anchor::TopLeft
    };
    let anchor: Point<Pixels> = menu.anchor;
    deferred_anchored_menu(
        corner,
        anchor,
        Some(point(px(0.0), px(MENU_OFFSET_Y_PX))),
        AgentMenu::new(state, key, theme, handler),
        z_order::POPOVER,
    )
}

#[cfg(test)]
#[path = "agent_menu_tests.rs"]
mod tests;
