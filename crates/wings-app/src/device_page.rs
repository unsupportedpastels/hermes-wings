//! "This computer": whether one agent on another machine may act here (Desktop
//! `app/agent-settings/user-device-setting.tsx`). Desktop has it on the agent's settings page.
//! Wings shows that page as embedded web content, which must never reach this switch, so it is a
//! small window of the app itself, opened from the agent's menu.

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, Context, Deferred, Div, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_i18n::prompts as copy;
use wings_icons::generated::Icon;
use wings_platform::services::{self, Facts, UserDeviceMode as Mode};
use wings_sidebar::model::decode_fleet_agent_target;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, switch};
use wings_ui::focus::deferred_scrim_with_dismiss;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};

use crate::device_consent::{DeviceGlobal, agent_name, by_mouse, machine_name};
use crate::device_guard::Guard;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace as Ws;

const WIDTH: f32 = 512.0;
/// The switch, among the buttons a [`Guard`] watches. No card has this number.
const SWITCH: u64 = 0;
const LINE: f32 = 1.4;

/// The part of a window about this computer.
#[derive(Default)]
pub(crate) struct DeviceUi {
    page: Option<Page>,
    pub(crate) failures: Option<u64>,
    pub(crate) guard: Guard,
    /// Where the cards of the chat on screen begin.
    pub(crate) cards_top: Rc<Cell<Option<Pixels>>>,
}

impl DeviceUi {
    pub(crate) fn is_open(&self) -> bool {
        self.page.is_some()
    }
}

struct Page {
    machine: String,
    profile: String,
    /// The agent and its machine, as shown.
    owner: SharedString,
    focus: FocusHandle,
    opener: Option<FocusHandle>,
}

/// The gateway and profile behind an agent's sidebar key, when it may be let onto this computer.
pub(crate) fn gateway_of(ws: &Ws, key: &str, cx: &App) -> Option<(String, String)> {
    let (url, profile) = match decode_fleet_agent_target(key) {
        Some((id, profile)) => {
            let up = ws.secondary.upstream();
            (up.with_store(|store| store.get(id))?.url, profile)
        }
        None => {
            let client = cx.try_global::<Pcg>().map(|g| &g.0);
            let live = client.and_then(|client| {
                let own = client.tabs.iter().find(|tab| tab.profile == key);
                let tab = own.or_else(|| client.tabs.get(client.selected))?;
                client.gateway_url_for(tab).map(str::to_owned)
            });
            let saved = || ws.live.saved_connection.as_ref().map(|c| c.url.clone());
            (live.or_else(saved)?, key)
        }
    };
    Some((services::gateway(&url)?, profile.to_owned()))
}

pub(crate) fn open(ws: &mut Ws, key: &str, window: &mut Window, cx: &mut Context<Ws>) {
    let Some((machine, profile)) = gateway_of(ws, key, cx) else {
        return;
    };
    if let Some(services) = crate::device_consent::services(cx) {
        services.look_up();
    }
    let name = agent_name(ws, &profile);
    let page = Page {
        owner: format!("{name} · {}", machine_name(ws, &machine)).into(),
        machine,
        profile,
        focus: cx.focus_handle(),
        opener: window.focused(cx),
    };
    window.focus(&page.focus, cx);
    ws.live.secret_prompts.device.page = Some(page);
    cx.notify();
}

fn close(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(page) = ws.live.secret_prompts.device.page.take() else {
        return;
    };
    match page.opener {
        Some(opener) => window.focus(&opener, cx),
        None => ws.restore_root_focus(Some(window), cx),
    }
    cx.notify();
}

/// Handles a key while the window is open. Only a click turns the switch.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let open = ws.live.secret_prompts.device.is_open();
    if open && event.keystroke.key == "escape" {
        cx.stop_propagation();
        close(ws, window, cx);
    }
    open
}

/// `<system> · <shell> · Computer use available`.
fn status(facts: &Facts) -> String {
    let system = match facts.os.as_str() {
        _ if !facts.os_version.is_empty() => facts.os_version.as_str(),
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    };
    let shell = match facts.os.as_str() {
        _ if !facts.shell_available => "—",
        "windows" => "Git Bash",
        _ => facts.shell.rsplit('/').next().unwrap_or_default(),
    };
    let computer_use = if facts.computer_use {
        s::SETTINGS_GATEWAY_USER_DEVICE_COMPUTER_USE_ON
    } else {
        s::SETTINGS_GATEWAY_USER_DEVICE_COMPUTER_USE_OFF
    };
    format!("{system} · {shell} · {computer_use}")
}

fn dialog(ws: &Ws, page: &Page, theme: &Theme, cx: &Context<Ws>) -> Div {
    let view = cx.try_global::<DeviceGlobal>().map(|g| &g.0);
    let facts = view.and_then(|view| view.facts.as_ref());
    let pair = (page.machine.clone(), page.profile.clone());
    let mode = view.and_then(|view| view.answers.get(&pair)).copied();
    let on = mode == Some(Mode::On);
    let line = |text: SharedString, color| {
        div()
            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
            .line_height(px(font_size::PORTAL_TYPE_UI_SIZE * LINE))
            .text_color(color)
            .child(text)
    };
    let guard = &ws.live.secret_prompts.device.guard;
    let clicks = guard.clone();
    let toggle = div()
        .id("device-page-switch")
        .debug_selector(|| "device-page-switch".to_owned())
        .flex_none()
        .cursor_pointer()
        .child(switch(on, theme))
        .on_click(cx.listener(move |_, event, window, cx| {
            if by_mouse(event)
                && (on || clicks.admits(SWITCH, event, window, cx))
                && let Some(services) = crate::device_consent::services(cx)
            {
                services.allow_agent(&pair.0, &pair.1, !on);
            }
        }));
    let row = div()
        .flex()
        .items_start()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    line(
                        s::SETTINGS_GATEWAY_USER_DEVICE_TITLE.into(),
                        theme.text_primary(),
                    )
                    .font_weight(Theme::weight_medium()),
                )
                .child(line(
                    s::SETTINGS_GATEWAY_USER_DEVICE_DESCRIPTION.into(),
                    theme.text_secondary(),
                )),
        )
        .child(guard.wrap(SWITCH, page.owner.clone(), true, toggle.into_any_element()));
    let warning = facts.filter(|facts| !facts.shell_available).map(|facts| {
        let text = if facts.os == "windows" {
            s::SETTINGS_GATEWAY_USER_DEVICE_NO_GIT_BASH
        } else {
            copy::DEVICE_NO_BASH
        };
        div()
            .flex()
            .gap(px(6.0))
            .child(icon(Icon::Warning, 14.0, theme.status_warning()))
            .child(line(text.into(), theme.status_warning()).min_w_0())
    });
    let shown = facts.map(|facts| line(status(facts).into(), theme.text_tertiary()));
    let asked = mode.is_none_or(|mode| mode == Mode::Unset);
    div()
        .debug_selector(|| "device-page".to_owned())
        .track_focus(&page.focus)
        .w_full()
        .max_w(px(WIDTH))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font_family(wings_ui::faces::display())
                        .font_weight(Theme::weight_display())
                        .text_size(px(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE))
                        .line_height(px(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE * 1.1))
                        .text_color(theme.text_primary())
                        .child(s::SETTINGS_GATEWAY_USER_DEVICE_SECTION),
                )
                .child(line(page.owner.clone(), theme.text_tertiary())),
        )
        .child(row)
        .children(shown.map(|line| line.font_family(FONT_MONO)))
        .when(asked, |el| {
            el.child(line(
                s::SETTINGS_GATEWAY_USER_DEVICE_NOT_ASKED.into(),
                theme.text_tertiary(),
            ))
        })
        .children(warning)
        .child(
            div().flex().justify_end().child(
                button(
                    "device-page-close",
                    s::COMMON_CLOSE,
                    ButtonVariant::Ghost,
                    ButtonSize::Md,
                    theme,
                )
                .debug_selector(|| "device-page-close".to_owned())
                .on_click(cx.listener(|ws, _, window, cx| close(ws, window, cx))),
            ),
        )
}

/// Draws the open window above `root`.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(page) = &ws.live.secret_prompts.device.page else {
        return root;
    };
    let weak = cx.entity().downgrade();
    let scrim: Deferred = deferred_scrim_with_dismiss(theme, move |_, window, cx| {
        let _ = weak.update(cx, |ws, cx| close(ws, window, cx));
    });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.0))
        .child(dialog(ws, page, theme, cx));
    root.child(scrim)
        .child(deferred_layer(sheet, MODAL_CONTENT))
}
