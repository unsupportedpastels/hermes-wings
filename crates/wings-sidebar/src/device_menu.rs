//! The menu of a machine: its state, and what can be done about it.
//!
//! One panel for the connected machine and for the others, as `portal-gateway-menu-panel.tsx`.

use std::rc::Rc;
use wings_ui::menu_nav;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    App, Div, FocusHandle, Hsla, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;

use crate::context_menu::gateway_menu::{
    ProfileMenuAction, ProfileMenuKind, RENAME_SERVER_LABEL, menu_surface_shell,
};
use crate::fleet_state::FleetAction;
use crate::model::{
    FleetMachineGroup, HostConnectionState, SidebarAction, SidebarActionHandler, SidebarState,
    item_id, on_click_action,
};
use crate::tip::tip;

/// `.portal-device-menu { gap: 0.75rem; padding: 0.9375rem }`.
const GAP_PX: f32 = 12.0;
const PAD_PX: f32 = 15.0;
/// Actions reach this far past the text on both sides.
const ACTION_BLEED_PX: f32 = 8.0;
const CLOSE_PX: f32 = 24.0;
const CONNECTION_DOT_PX: f32 = 6.0;
const LINE: f32 = 1.4;
const DISABLED_OPACITY: f32 = 0.6;

/// One action of the panel.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) id: &'static str,
    label: &'static str,
    glyph: Option<Icon>,
    danger: bool,
    pub(crate) disabled: bool,
    pub(crate) action: SidebarAction,
}

/// One value at the top of the panel.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Detail {
    label: &'static str,
    pub(crate) value: String,
    tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Address,
    Online,
    Pending,
    Offline,
    Plain,
}

/// What the panel shows for one machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DeviceMenu {
    pub(crate) name: String,
    pub(crate) details: Vec<Detail>,
    pub(crate) note: Option<String>,
    pub(crate) groups: Vec<(Option<&'static str>, Vec<Entry>)>,
}

fn entry(
    id: &'static str,
    label: &'static str,
    glyph: Option<Icon>,
    action: SidebarAction,
) -> Entry {
    Entry {
        id,
        label,
        glyph,
        danger: false,
        disabled: false,
        action,
    }
}

fn fleet(id: &'static str, label: &'static str, glyph: Icon, action: FleetAction) -> Entry {
    entry(id, label, Some(glyph), SidebarAction::Fleet(action))
}

fn address(value: &str, state: &SidebarState) -> Option<Detail> {
    (!state.fleet.simple && !value.is_empty()).then(|| Detail {
        label: s::SHELL_GATEWAY_MENU_ADDRESS,
        value: value.to_owned(),
        tone: Tone::Address,
    })
}

fn connection(status: HostConnectionState) -> Detail {
    let (tone, value) = match status {
        HostConnectionState::Connected => (Tone::Online, s::SHELL_GATEWAY_MENU_CONNECTED),
        HostConnectionState::Connecting => (Tone::Pending, s::SHELL_GATEWAY_MENU_CONNECTING),
        _ => (Tone::Offline, s::SHELL_GATEWAY_MENU_OFFLINE),
    };
    Detail {
        label: s::SHELL_GATEWAY_MENU_CONNECTION_LABEL,
        value: value.to_owned(),
        tone,
    }
}

/// Move up / Move down among all listed machines, or nothing when there is only one.
fn ordering(id: &str, state: &SidebarState) -> Option<(Option<&'static str>, Vec<Entry>)> {
    let shown = crate::fleet_state::machine_order(state);
    let at = shown.iter().position(|m| m == id)?;
    let last = shown.len() - 1;
    if last == 0 {
        return None;
    }
    let step = |name: &'static str, label: &'static str, up: bool, disabled: bool| {
        let connection_id = id.to_owned();
        let action = SidebarAction::Fleet(FleetAction::Move { connection_id, up });
        Entry {
            disabled,
            ..entry(name, label, None, action)
        }
    };
    let rows = vec![
        step(
            "sidebar-fleet-ctx-up",
            s::SIDEBAR_GATEWAY_GROUPS_MOVE_UP,
            true,
            at == 0,
        ),
        step(
            "sidebar-fleet-ctx-down",
            s::SIDEBAR_GATEWAY_GROUPS_MOVE_DOWN,
            false,
            at == last,
        ),
    ];
    Some((Some(s::SHELL_GATEWAY_MENU_ORDERING), rows))
}

/// The panel of a machine this window is not connected to.
pub(crate) fn other_machine(group: &FleetMachineGroup, state: &SidebarState) -> DeviceMenu {
    let id = &group.connection_id;
    let view = &state.fleet;
    let known = view.addresses.get(id).map_or("", String::as_str);
    let mut fix = Vec::new();
    if view.needs_sign_in.contains(id) {
        fix.push(sign_in(id, state));
    }
    fix.push(Entry {
        disabled: view.checking.contains(id),
        ..fleet(
            "sidebar-fleet-ctx-check",
            s::SHELL_GATEWAY_MENU_CHECK_AGAIN,
            Icon::UpdatesSync,
            FleetAction::CheckAgain(id.clone()),
        )
    });
    fix.push(fleet(
        "sidebar-fleet-ctx-switch",
        s::SHELL_GATEWAY_MENU_SWITCH_TO_MACHINE,
        Icon::Monitor,
        FleetAction::Switch(id.clone()),
    ));
    fix.push(fleet(
        "sidebar-fleet-ctx-settings",
        s::SHELL_GATEWAY_MENU_MACHINE_SETTINGS,
        Icon::Settings,
        FleetAction::MachineSettings,
    ));
    let rename = SidebarAction::RenameGateway {
        connection_id: Some(id.clone()),
    };
    let rename = entry(
        "sidebar-fleet-ctx-rename",
        RENAME_SERVER_LABEL,
        Some(Icon::Pencil),
        rename,
    );
    let mut groups = vec![
        (Some(s::SHELL_GATEWAY_MENU_TROUBLESHOOT_CONNECTION), fix),
        (None, vec![rename]),
    ];
    groups.extend(ordering(id, state));
    let connected = group.status == HostConnectionState::Connected;
    let note = view.notes.get(id).filter(|_| !connected);
    DeviceMenu {
        name: super::fleet_group::fleet_group_label(group),
        details: address(known, state)
            .into_iter()
            .chain([connection(group.status)])
            .collect(),
        note: note.cloned(),
        groups,
    }
}

/// "Sign in again", or how to stop the sign-in under way.
fn sign_in(id: &str, state: &SidebarState) -> Entry {
    let busy = state.fleet.signing_in.contains(id);
    let (label, glyph) = if busy {
        (s::COMMON_CANCEL, Icon::Close)
    } else {
        (s::REDESIGN_CLOUD_MACHINES_SIGN_IN_AGAIN, Icon::Key)
    };
    fleet(
        "sidebar-fleet-ctx-sign-in",
        label,
        glyph,
        FleetAction::SignIn(id.to_owned()),
    )
}

fn inference(state: &SidebarState) -> Detail {
    let open = state.host_status == HostConnectionState::Connected;
    let (tone, value) = match &state.fleet.own.inference {
        _ if !open => (Tone::Offline, s::SHELL_GATEWAY_MENU_INFERENCE_NOT_READY),
        None => (Tone::Pending, s::SHELL_GATEWAY_MENU_CHECKING_INFERENCE),
        Some(i) if i.ready => (Tone::Online, s::SHELL_GATEWAY_MENU_INFERENCE_READY),
        Some(_) => (Tone::Offline, s::SHELL_GATEWAY_MENU_INFERENCE_NOT_READY),
    };
    Detail {
        label: s::SHELL_GATEWAY_MENU_INFERENCE_LABEL,
        value: value.to_owned(),
        tone: match tone {
            Tone::Offline => Tone::Plain,
            tone => tone,
        },
    }
}

/// The panel of the machine this window is connected to.
pub(crate) fn own_machine(state: &SidebarState) -> DeviceMenu {
    let own = &state.fleet.own;
    let mut open = vec![fleet(
        "sidebar-gw-ctx-activity",
        s::SHELL_GATEWAY_MENU_VIEW_ACTIVITY,
        Icon::Activity,
        FleetAction::OpenSystem { logs: true },
    )];
    let mut fix = vec![fleet(
        "sidebar-gw-ctx-reconnect",
        s::SHELL_GATEWAY_MENU_RECONNECT_DEVICE,
        Icon::UpdatesSync,
        FleetAction::Reconnect,
    )];
    if !state.fleet.simple {
        open.push(fleet(
            "sidebar-gw-ctx-system",
            s::SHELL_GATEWAY_MENU_OPEN_SYSTEM,
            Icon::Settings,
            FleetAction::OpenSystem { logs: false },
        ));
        fix.push(Entry {
            danger: true,
            disabled: own.restarting,
            ..fleet(
                "sidebar-gw-ctx-restart",
                s::COMMAND_CENTER_RESTART_GATEWAY,
                Icon::Power,
                FleetAction::Restart,
            )
        });
    }
    let profile = |kind| {
        SidebarAction::ProfileMenu(ProfileMenuAction {
            connection_id: None,
            profile: None,
            kind,
        })
    };
    let more = vec![
        entry(
            "sidebar-gw-ctx-rename",
            RENAME_SERVER_LABEL,
            Some(Icon::Pencil),
            SidebarAction::RenameGateway {
                connection_id: None,
            },
        ),
        entry(
            "sidebar-gw-ctx-edit-soul",
            s::PROFILES_EDIT_SOUL,
            Some(Icon::FileText),
            profile(ProfileMenuKind::EditSoul),
        ),
        entry(
            "sidebar-gw-ctx-remote-override",
            s::PROFILES_REMOTE_OVERRIDE_MENU_ITEM,
            Some(Icon::Server),
            profile(ProfileMenuKind::RemoteOverride),
        ),
    ];
    let mut groups = vec![
        (Some(s::SHELL_GATEWAY_MENU_OPEN_IN_SETTINGS), open),
        (Some(s::SHELL_GATEWAY_MENU_TROUBLESHOOT_CONNECTION), fix),
        (None, more),
    ];
    groups.extend(ordering(&own.id, state));
    let connected = state.host_status == HostConnectionState::Connected;
    let reason = own.inference.as_ref().and_then(|i| i.reason.clone());
    DeviceMenu {
        name: state.host_label.clone().unwrap_or_default(),
        details: address(&own.address, state)
            .into_iter()
            .chain([connection(state.host_status), inference(state)])
            .collect(),
        note: reason.filter(|_| connected),
        groups,
    }
}

struct PanelUi {
    focus: FocusHandle,
    /// Where focus was when the panel opened; it goes back there on close.
    previous: Option<FocusHandle>,
}

/// The open panel, driven by mouse or arrow keys.
#[derive(IntoElement)]
pub(crate) struct DevicePanel {
    pub(crate) selector: &'static str,
    pub(crate) menu: DeviceMenu,
    pub(crate) theme: Theme,
    pub(crate) handler: SidebarActionHandler,
}

impl DevicePanel {
    fn detail(&self, detail: &Detail) -> Div {
        let theme = &self.theme;
        let value = detail.value.clone();
        let ink = |tone| -> Hsla {
            match tone {
                Tone::Online => theme.color(colors::PORTAL_STATUS_ONLINE),
                Tone::Pending => theme.color(colors::PORTAL_STATUS_PENDING),
                _ => theme.text_primary(),
            }
        };
        let shown = if detail.tone == Tone::Address {
            let copy = SidebarAction::Fleet(FleetAction::CopyAddress(value.clone()));
            let hover = theme.floating_hover();
            div()
                .id("sidebar-device-address")
                .debug_selector(|| "sidebar-device-address".to_owned())
                .role(Role::Button)
                .aria_label(s::COMMON_COPY)
                .cursor_pointer()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(spacing::PORTAL_SPACE_TIGHT))
                .px(px(spacing::PORTAL_SPACE_TIGHT))
                .py(px(2.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .border_1()
                .border_color(theme.border_hairline())
                .hover(move |s| s.bg(hover))
                .font_family(FONT_MONO)
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_primary())
                .timed_tooltip(TipKind::Instant, tip(value.clone(), theme))
                .on_click(on_click_action(&self.handler, copy))
                .child(div().min_w_0().truncate().child(value))
                .child(icon(
                    Icon::Copy,
                    spacing::PORTAL_ICON_SIZE,
                    theme.text_secondary(),
                ))
                .into_any_element()
        } else {
            let dot = detail.label == s::SHELL_GATEWAY_MENU_CONNECTION_LABEL;
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .font_weight(Theme::weight_semibold())
                .text_color(ink(detail.tone))
                .when(dot, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .size(px(CONNECTION_DOT_PX))
                            .rounded_full()
                            .bg(ink(detail.tone)),
                    )
                })
                .child(value)
                .into_any_element()
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(GAP_PX))
            .min_h(px(spacing::PORTAL_DEVICE_ROW))
            .child(
                div()
                    .flex_none()
                    .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                    .text_color(theme.text_secondary())
                    .child(detail.label),
            )
            .child(shown)
    }

    fn action(&self, entry: &Entry) -> Div {
        let theme = &self.theme;
        let id = entry.id;
        let hover = theme.floating_hover();
        let (ink, glyph_ink) = if entry.danger {
            (theme.text_danger(), theme.text_danger())
        } else {
            (theme.text_primary(), theme.text_secondary())
        };
        let row = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::MenuItem)
            .aria_label(entry.label)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(GAP_PX))
            .h(px(spacing::PORTAL_DEVICE_ROW))
            .px(px(ACTION_BLEED_PX))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .font_weight(Theme::weight_semibold())
            .text_color(ink)
            .map(|el| {
                if entry.disabled {
                    return el.opacity(DISABLED_OPACITY);
                }
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(on_click_action(&self.handler, entry.action.clone()))
            })
            .when_some(entry.glyph, |el, glyph| {
                el.child(icon(glyph, spacing::PORTAL_ICON_SIZE, glyph_ink))
            })
            .child(div().min_w_0().truncate().child(entry.label));
        let nav = if entry.disabled {
            menu_nav::disabled_item(self.selector, entry.label, row)
        } else {
            menu_nav::item(
                self.selector,
                entry.label,
                hover,
                menu_nav::weak_action(&self.handler, entry.action.clone()),
                row,
            )
        };
        div().mx(px(-ACTION_BLEED_PX)).child(nav)
    }

    fn body(&self) -> Div {
        let theme = &self.theme;
        let divider = || div().flex_none().h(px(1.0)).bg(theme.border_hairline());
        let hover = theme.floating_hover();
        let head = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(Theme::weight_semibold())
                    .child(self.menu.name.clone()),
            )
            .child(
                div()
                    .id("sidebar-device-close")
                    .debug_selector(|| "sidebar-device-close".to_owned())
                    .role(Role::Button)
                    .aria_label(s::COMMON_CLOSE)
                    .flex_none()
                    .size(px(CLOSE_PX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(on_click_action(
                        &self.handler,
                        SidebarAction::DismissContextMenu,
                    ))
                    .child(icon(
                        Icon::Close,
                        spacing::PORTAL_ICON_SIZE,
                        theme.text_secondary(),
                    )),
            );
        let details = self.menu.details.iter().map(|d| self.detail(d));
        let mut out = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(GAP_PX))
            .p(px(PAD_PX))
            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
            .line_height(relative(LINE))
            .text_color(theme.text_primary())
            .child(head)
            .child(div().flex().flex_col().children(details))
            .when_some(self.menu.note.clone(), |el, note| {
                el.child(
                    div()
                        .debug_selector(|| "sidebar-device-note".to_owned())
                        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                        .text_color(theme.text_secondary())
                        .child(SharedString::from(note)),
                )
            });
        for (label, entries) in &self.menu.groups {
            let mut group = div().flex().flex_col().when_some(*label, |el, label| {
                el.child(
                    div()
                        .py(px(spacing::PORTAL_SPACE_TIGHT))
                        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                        .text_color(theme.text_tertiary())
                        .child(label),
                )
            });
            for entry in entries {
                group = group.child(self.action(entry));
            }
            out = out.child(divider()).child(group);
        }
        out
    }
}

impl RenderOnce for DevicePanel {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ui = window.use_keyed_state(
            item_id("sidebar-device-menu-ui", &self.menu.name, 0),
            cx,
            move |window, cx| {
                let focus = cx.focus_handle();
                let target = focus.clone();
                window.defer(cx, move |window, cx| window.focus(&target, cx));
                PanelUi {
                    focus,
                    previous: window.focused(cx),
                }
            },
        );
        let focus = ui.read(cx).focus.clone();
        // Whatever closes the panel hands focus back, unless something else has taken it.
        let (outer, close_ui) = (Rc::clone(&self.handler), ui.clone());
        self.handler = Rc::new(move |action, window, cx| {
            let (focus, previous) =
                close_ui.update(cx, |ui, _| (ui.focus.clone(), ui.previous.take()));
            if let Some(previous) = previous {
                window.defer(cx, move |window, cx| {
                    if focus.is_focused(window) || window.focused(cx).is_none() {
                        window.focus(&previous, cx);
                    }
                });
            }
            outer(action, window, cx);
        });
        let shell = menu_nav::shell(
            self.selector,
            menu_surface_shell(self.selector, &self.theme, &self.handler, self.body())
                .p(px(0.0))
                .rounded(px(radius::PORTAL_DEVICE_MENU_RADIUS))
                .w(px(spacing::PORTAL_DEVICE_MENU_WIDTH)),
        );
        let handler = self.handler;
        div()
            .id("sidebar-device-menu-host")
            .role(Role::Menu)
            .aria_label(self.menu.name)
            .track_focus(&focus)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    return handler(SidebarAction::DismissContextMenu, window, cx);
                }
                if menu_nav::handle_key(event, window, cx) || !event.keystroke.modifiers.modified()
                {
                    cx.stop_propagation();
                }
            })
            .child(shell)
    }
}

#[cfg(test)]
#[path = "device_menu_tests.rs"]
mod tests;
