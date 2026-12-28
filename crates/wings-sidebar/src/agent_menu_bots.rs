//! The agent menu's Bot Mode entries, its section submenu and the names it asks for
//! (`portal-bot-agent-items.tsx`).

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Anchor, App, Bounds, Deferred, Div, Entity, InteractiveElement, KeyDownEvent, ParentElement,
    Pixels, Role, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::agent_menu as copy;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{MENU_CHECK_SIZE_PX, deferred_attached_menu, menu_row, menu_surface};
use wings_ui::z_order;

use super::{AgentMenuChoice, AgentMenuEntry, AgentMenuUi, DISABLED_OPACITY, choose, step_active};
use crate::context_menu::build_context_menu_separator;
use crate::model::{
    ProfileMenuAction, ProfileMenuKind, SidebarAction, SidebarActionHandler, SidebarState,
    decode_fleet_agent_target,
};

/// The box at the end of a setting's row (`portal-floating.css:215-258`).
const CHECKBOX_PX: f32 = 16.0;
/// The section name field's `maxLength`.
const SECTION_NAME_MAX: usize = 40;
const SUBMENU_WIDTH_PX: f32 = 224.0;
const SUBMENU_MAX_HEIGHT_PX: f32 = 384.0;

/// Something the menu asks a name for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewThing {
    Section,
}

pub(super) struct NameCopy {
    pub(super) title: &'static str,
    pub(super) label: &'static str,
    pub(super) placeholder: &'static str,
    pub(super) create: &'static str,
}

impl NewThing {
    pub(super) const fn copy(self) -> NameCopy {
        match self {
            Self::Section => NameCopy {
                title: strings::BOTS_SECTIONS_NEW_TITLE,
                label: strings::BOTS_SECTIONS_NAME_LABEL,
                placeholder: strings::BOTS_SECTIONS_NAME_PLACEHOLDER,
                create: strings::BOTS_SECTIONS_CREATE,
            },
        }
    }

    /// What a typed name creates for `profile`, or `None` while the name is not usable.
    pub(crate) fn create(self, profile: &str, draft: &str) -> Option<SidebarAction> {
        match self {
            Self::Section => {
                let name: String = draft.trim().chars().take(SECTION_NAME_MAX).collect();
                let name = name.trim_end().to_owned();
                let (machine, profile) = match decode_fleet_agent_target(profile) {
                    Some((machine, profile)) => (Some(machine.to_owned()), profile),
                    None => (None, profile),
                };
                (!name.is_empty()).then(|| {
                    SidebarAction::ProfileMenu(ProfileMenuAction {
                        connection_id: machine,
                        profile: Some(profile.to_owned()),
                        kind: ProfileMenuKind::NewSection(name),
                    })
                })
            }
        }
    }
}

/// The entries between Export and Move up. Empty until the gateway has described the agent.
pub(super) fn bot_entries(
    state: &SidebarState,
    key: &str,
    act: impl Fn(ProfileMenuKind) -> AgentMenuChoice,
) -> Vec<AgentMenuEntry> {
    use ProfileMenuKind as K;
    let Some(facts) = state.bots.facts.get(key) else {
        return Vec::new();
    };
    let entry = |id: &'static str, label: &'static str, glyph, kind| {
        AgentMenuEntry::new(id, label, Some(glyph), act(kind))
    };
    let setting = |id: &'static str, label: &'static str, on, kind| AgentMenuEntry {
        checked: Some(on),
        ..AgentMenuEntry::new(id, label, None, act(kind))
    };
    let pin = if facts.pinned {
        strings::BOTS_BOT_UNPIN
    } else {
        strings::BOTS_BOT_PIN_TO_TOP
    };
    let groups = if facts.groups.is_empty() {
        strings::BOTS_BOT_MANAGE_GROUPS.to_owned()
    } else {
        copy::groups_menu(&facts.groups)
    };
    let mut entries = Vec::with_capacity(9);
    entries.extend([
        entry(
            "sidebar-agent-ctx-open-tab",
            copy::OPEN_IN_NEW_TAB,
            Icon::ExternalLink,
            K::OpenChatTab,
        ),
        AgentMenuEntry {
            disabled: !facts.has_recent_chat,
            ..entry(
                "sidebar-agent-ctx-open-recent",
                copy::OPEN_RECENT_SESSION,
                Icon::Clock,
                K::OpenRecentChat,
            )
        },
        entry(
            "sidebar-agent-ctx-pin",
            pin,
            Icon::Pin,
            K::SetPinned(!facts.pinned),
        ),
        entry(
            "sidebar-agent-ctx-edit",
            strings::BOTS_BOT_EDIT_MENU,
            Icon::Pencil,
            K::EditAgent,
        ),
        AgentMenuEntry::new(
            "sidebar-agent-ctx-groups",
            groups,
            Some(Icon::Users),
            act(K::ManageGroups),
        ),
        AgentMenuEntry::new(
            "sidebar-agent-ctx-section",
            strings::BOTS_SECTIONS_MOVE_TO,
            Some(Icon::Folder),
            AgentMenuChoice::Submenu(section_entries(state, key, &act)),
        ),
    ]);
    entries[0].starts_group = true;
    let mut screen = Vec::with_capacity(3);
    if state.agents.iter().any(|a| a.profile == key && a.is_bot) {
        screen.push(entry(
            "sidebar-agent-ctx-screen",
            strings::BOTS_SCREEN_MENU,
            Icon::Monitor,
            K::OpenScreen,
        ));
    }
    if !screen.is_empty() || decode_fleet_agent_target(key).is_some() {
        screen.push(setting(
            "sidebar-agent-ctx-screen-auto",
            strings::BOTS_SCREEN_AUTO_OPEN_MENU,
            facts.screen_auto_open,
            K::SetScreenAutoOpen(!facts.screen_auto_open),
        ));
    }
    screen.push(setting(
        "sidebar-agent-ctx-activity",
        copy::ACTIVITY_NOTIFICATIONS,
        state.bots.activity_notes,
        K::SetActivityNotes(!state.bots.activity_notes),
    ));
    let first = screen.remove(0).starting_group();
    entries.push(first);
    entries.extend(screen);
    entries
}

fn section_entries(
    state: &SidebarState,
    key: &str,
    act: &impl Fn(ProfileMenuKind) -> AgentMenuChoice,
) -> Vec<AgentMenuEntry> {
    let current = state.bots.section_of(key).map(|s| s.id.as_str());
    let mut entries: Vec<AgentMenuEntry> = state
        .bots
        .sections
        .iter()
        .map(|section| AgentMenuEntry {
            disabled: current == Some(section.id.as_str()),
            ..AgentMenuEntry::new(
                format!("sidebar-agent-section-{}", section.id),
                section.name.clone(),
                Some(Icon::Folder),
                act(ProfileMenuKind::FileInSection(Some(section.id.clone()))),
            )
        })
        .collect();
    let new = AgentMenuEntry::new(
        "sidebar-agent-section-new",
        strings::BOTS_SECTIONS_NEW_SECTION_ELLIPSIS,
        Some(Icon::FolderPlus),
        AgentMenuChoice::Name(NewThing::Section),
    );
    entries.push(if entries.is_empty() {
        new
    } else {
        new.starting_group()
    });
    if current.is_some() {
        entries.push(AgentMenuEntry::new(
            "sidebar-agent-section-remove",
            strings::BOTS_SECTIONS_REMOVE_FROM_SECTION,
            Some(Icon::Inbox),
            act(ProfileMenuKind::FileInSection(None)),
        ));
    }
    entries
}

fn checkbox(on: bool, theme: &Theme) -> Div {
    let tile = div()
        .flex_none()
        .size(px(CHECKBOX_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL));
    if on {
        tile.flex()
            .items_center()
            .justify_center()
            .bg(theme.brand())
            .child(icon(Icon::Check, MENU_CHECK_SIZE_PX, theme.text_on_brand()))
    } else {
        tile.border_1().border_color(theme.border_strong())
    }
}

/// Draws one entry of either menu.
pub(super) fn entry_row(entry: &AgentMenuEntry, active: bool, theme: &Theme) -> Stateful<Div> {
    let highlight = theme.floating_hover();
    let selector = entry.id.to_string();
    let submenu = matches!(entry.choice, AgentMenuChoice::Submenu(_));
    menu_row(
        entry.id.clone(),
        entry.label.clone(),
        entry.glyph,
        false,
        theme,
    )
    .debug_selector(move || selector)
    .role(if entry.checked.is_some() {
        Role::MenuItemCheckBox
    } else {
        Role::MenuItem
    })
    .aria_label(entry.label.clone())
    .when_some(entry.checked, |el, on| {
        el.aria_toggled(if on {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .child(checkbox(on, theme).ml_auto())
    })
    .when(active, |el| el.bg(highlight))
    .when(entry.disabled, |el| {
        el.opacity(DISABLED_OPACITY).cursor_default()
    })
    .when(submenu, |el| {
        el.child(div().flex_none().ml_auto().child(icon(
            Icon::ChevronRight,
            spacing::PORTAL_ICON_SIZE,
            theme.text_tertiary(),
        )))
    })
}

/// Opens the submenu of entry `at` with `lit` highlighted in it.
pub(super) fn open_submenu(ui: &Entity<AgentMenuUi>, at: usize, lit: Option<usize>, cx: &mut App) {
    ui.update(cx, |ui, cx| {
        ui.active = Some(at);
        ui.submenu = Some((at, lit));
        cx.notify();
    });
}

/// Draws the submenu beside its entry.
pub(super) fn render_submenu(
    entries: &[AgentMenuEntry],
    lit: Option<usize>,
    ui: &Entity<AgentMenuUi>,
    row: Bounds<Pixels>,
    bounds: &Rc<Cell<Bounds<Pixels>>>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Deferred {
    let seen = Rc::clone(bounds);
    let rows = entries.iter().enumerate().map(|(at, entry)| {
        let (hover_ui, click_ui) = (ui.clone(), ui.clone());
        let (chosen, handler) = (entry.clone(), Rc::clone(handler));
        let disabled = entry.disabled;
        let row = entry_row(entry, lit == Some(at), theme)
            .on_hover(move |over, _, cx| {
                let next = (*over && !disabled).then_some(at);
                hover_ui.update(cx, |ui, cx| {
                    if let Some((_, lit)) = ui.submenu.as_mut()
                        && *lit != next
                    {
                        *lit = next;
                        cx.notify();
                    }
                });
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                choose(&chosen, &click_ui, &handler, window, cx);
            });
        div()
            .when(entry.starts_group, |el| {
                el.child(build_context_menu_separator(theme))
            })
            .child(row)
    });
    let surface = menu_surface(theme)
        .id("sidebar-agent-submenu")
        .debug_selector(|| "sidebar-agent-submenu".to_owned())
        .role(Role::Menu)
        .aria_label(strings::BOTS_SECTIONS_MOVE_TO)
        .w(px(SUBMENU_WIDTH_PX))
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("sidebar-agent-submenu-scroll")
                .max_h(px(SUBMENU_MAX_HEIGHT_PX))
                .overflow_y_scroll()
                .children(rows),
        );
    let measured = div()
        .on_children_prepainted(move |drawn, _, _| {
            if let Some(bounds) = drawn.first() {
                seen.set(*bounds);
            }
        })
        .child(surface);
    // Beside its row, on whichever side has room.
    deferred_attached_menu(
        row,
        Anchor::TopRight,
        Anchor::TopLeft,
        None,
        measured,
        z_order::POPOVER,
    )
}

/// Handles a key that belongs to the submenu, open or about to be.
pub(super) fn submenu_key(
    event: &KeyDownEvent,
    entries: &[AgentMenuEntry],
    ui: &Entity<AgentMenuUi>,
    handler: &SidebarActionHandler,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let key = event.keystroke.key.as_str();
    let (active, submenu) = {
        let ui = ui.read(cx);
        (ui.active, ui.submenu)
    };
    let inside = |at: usize| match &entries.get(at)?.choice {
        AgentMenuChoice::Submenu(inner) => Some(inner),
        _ => None,
    };
    // A submenu the pointer opened stays the pointer's until a key goes into it.
    let Some((at, lit)) = submenu.filter(|(_, lit)| lit.is_some()) else {
        let Some((at, inner)) = active.and_then(|at| Some((at, inside(at)?))) else {
            return false;
        };
        if matches!(key, "right" | "enter" | "space") {
            open_submenu(ui, at, step_active(inner, None, 1), cx);
            return true;
        }
        ui.update(cx, |ui, _| ui.submenu = None);
        return false;
    };
    let Some(inner) = inside(at) else {
        return false;
    };
    let next = match key {
        "left" | "escape" => {
            ui.update(cx, |ui, cx| {
                ui.submenu = None;
                cx.notify();
            });
            return true;
        }
        "enter" | "space" => {
            if let Some(entry) = lit.and_then(|lit| inner.get(lit))
                && !event.is_held
            {
                choose(entry, ui, handler, window, cx);
            }
            return true;
        }
        "down" => step_active(inner, lit, 1),
        "up" => step_active(inner, lit, -1),
        "home" => step_active(inner, None, 1),
        "end" => step_active(inner, None, -1),
        _ => return true,
    };
    open_submenu(ui, at, next, cx);
    true
}
