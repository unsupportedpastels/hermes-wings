//! "Let `<agent>` use this computer?": the card an agent's first reach for this computer leaves in
//! its chat (Desktop `components/assistant-ui/tool/device-consent.tsx`), and what keeps this
//! window in step with `wings_platform::services`.
//!
//! Only a mouse click on the card's own buttons answers. There is no command, shortcut, link or
//! bridge call for it, and none may be added.

use std::borrow::Cow;
use wings_ui::scale::{design, px};

use gpui::{
    App, BorrowAppContext, ClickEvent, Context, Div, Global, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, canvas, div,
    prelude::FluentBuilder,
};
use serde_json::Value;
use wings_composer::model::{ComposerMenu, ComposerState};
use wings_i18n::generated::strings as s;
use wings_i18n::prompts as copy;
use wings_icons::generated::Icon;
use wings_platform::services::{self, Allowed, DeviceAsk, DeviceView};
use wings_protocol::core::Client;
use wings_protocol::core::secret_prompts::DeviceWait;
use wings_protocol::http_proxy::{ProxyError, ProxyResponse};
use wings_shell::frame::ShellFrame;
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;

use crate::globals::{ProtocolClientGlobal as Pcg, RuntimeGlobal};
use crate::live_bridge::native_notify::{self, NativeNotifyKind, NativeNotifyRequest};
use crate::live_client::helpers::displayed_tab;
use crate::upstream::connection_store::{SavedConnection, host_label};
use crate::upstream::percent_decode_utf8;
use crate::workspace::WingsWorkspace as Ws;

const CARD_WIDTH: f32 = 576.0;
/// Several cards scroll among themselves rather than cover the chat.
const MAX_HEIGHT: f32 = 320.0;
/// Window height that holds the cards, the open status strip and a long draft.
const ROOM_FOR_STRIP: f32 = 880.0;
const LINE: f32 = 1.625;

/// What `wings_platform::services` last said about this computer.
#[derive(Default)]
pub(crate) struct DeviceGlobal(pub(crate) DeviceView);

const PROFILES: &str = "/api/profiles";

impl Global for DeviceGlobal {}

pub(crate) fn services(cx: &App) -> Option<&services::Services> {
    let handle = cx.try_global::<RuntimeGlobal>()?.handle()?;
    Some(handle.services())
}

/// Takes over what changed. `true` when something did.
pub(crate) fn refresh(cx: &mut App) -> bool {
    let Some(view) = services(cx).map(services::Services::device) else {
        return false;
    };
    show(view, cx)
}

pub(crate) fn show(view: DeviceView, cx: &mut App) -> bool {
    let old = cx.try_global::<DeviceGlobal>();
    if old.map_or_else(|| view == DeviceView::default(), |old| old.0 == view) {
        return false;
    }
    let wait = |ask: &DeviceAsk| {
        let agent = ask.profile.as_deref().map(plain);
        let host = host_label(&ask.machine, "remote");
        DeviceWait {
            key: ask.key,
            slot: ask.slot,
            session: ask.session.clone(),
            title: copy::device_ask_title(agent.as_deref(), &host),
        }
    };
    let waits = view.asks.iter().map(wait).collect();
    let seen = old.and_then(|old| old.0.allowed.last());
    let seen = seen.map_or(0, |allowed| allowed.seq);
    let new = view.allowed.iter().filter(|allowed| allowed.seq > seen);
    let new: Vec<_> = new.cloned().collect();
    if !new.is_empty() {
        cx.defer(move |cx| announce(&new, cx));
    }
    if cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| g.0.set_device_waits(waits));
    }
    cx.set_global(DeviceGlobal(view));
    cx.refresh_windows();
    true
}

fn allowed_notice(allowed: &Allowed, title: &str) -> NativeNotifyRequest {
    let mut notice = NativeNotifyRequest::new(NativeNotifyKind::Approval, title, "");
    notice.tag = Some(format!("device-allowed-{}", allowed.seq));
    // Whoever clicked could have switched notifications off first, and may have the window in
    // front: this one always comes.
    (notice.from_webview, notice.bypass_gate) = (true, true);
    notice
}

/// Tells the user of every agent that became allowed here, whoever clicked.
fn announce(new: &[Allowed], cx: &mut App) {
    let mut windows = cx.windows().into_iter().filter_map(|w| w.downcast::<Ws>());
    let Some(window) = windows.next() else {
        return;
    };
    let _ = window.update(cx, |ws, window, cx| {
        for allowed in new {
            let agent = allowed.profile.as_deref().map(|p| agent_name(ws, p));
            let machine = machine_name(ws, &allowed.machine);
            let title = copy::device_allowed(agent.as_deref(), &machine);
            native_notify::dispatch_request(ws, allowed_notice(allowed, &title), window, cx);
            ws.push_toast(&title, None, ToastTone::Warning);
        }
        cx.notify();
    });
}

/// Says so when an answer could not be saved. Runs before each render.
pub(crate) fn sync(ws: &mut Ws, cx: &mut App) {
    ws.live.secret_prompts.device.guard.next_frame();
    if is_shown(ws, cx) {
        crate::quick_entry::make_way(cx);
        if ws.workspace.composer.open_menu == ComposerMenu::Voice {
            ws.workspace.composer.open_menu = ComposerMenu::None;
        }
    }
    let failures = cx.try_global::<DeviceGlobal>();
    let failures = failures.map_or(0, |g| g.0.save_failures);
    let seen = ws.live.secret_prompts.device.failures.replace(failures);
    if seen.is_some_and(|seen| seen < failures) {
        ws.push_toast(
            s::ASSISTANT_APPROVAL_DEVICE_ASK_FAILED,
            None,
            ToastTone::Danger,
        );
    }
}

/// Ends what agents do here for connections that were removed or point elsewhere now.
pub(crate) fn connections_changed(old: &[SavedConnection], new: &[SavedConnection]) {
    let gateway = |c: &SavedConnection| services::gateway(&c.url);
    let kept: Vec<_> = new.iter().filter_map(gateway).collect();
    for gone in old.iter().filter_map(gateway).filter(|g| !kept.contains(g)) {
        services::connection_removed(&gone);
    }
}

/// `…/api/profiles/<name>` on the gateway, when `method` can delete or rename that agent.
fn changed_profile(method: &str, path: &str) -> Option<String> {
    let changes = matches!(method, "DELETE" | "PATCH");
    let name = path.trim_end_matches('/').strip_prefix(PROFILES)?;
    let name = name
        .strip_prefix('/')
        .filter(|name| changes && !name.contains('/'))?;
    percent_decode_utf8(name).filter(|name| !name.is_empty())
}

/// An agent was perhaps deleted or renamed by a request of this app: a page's or a plugin's. Its
/// answer goes, or moves to the name the gateway gives. `answer` is `None` when none came, so that
/// it is unknown what happened. `url` is `None` when it is unknown on which gateway.
pub(crate) fn after_request(
    method: &str,
    path: &str,
    url: Option<&str>,
    answer: Option<(u16, &[u8])>,
) {
    let refused = answer.is_some_and(|(status, _)| (400..500).contains(&status));
    let Some(profile) = changed_profile(method, path).filter(|_| !refused) else {
        return;
    };
    let body = answer.filter(|(status, _)| (200..300).contains(status));
    let body = body.and_then(|(_, body)| serde_json::from_slice::<Value>(body).ok());
    let renamed = body.as_ref().filter(|_| method == "PATCH");
    let renamed = renamed.and_then(|body| body["name"].as_str());
    // The main agent keeps its name and only shows another.
    if renamed != Some(profile.as_str()) {
        services::agent_gone(url, &profile, renamed);
    }
}

/// [`after_request`] with the gateway's reply as the page's request got it.
pub(crate) fn after_answer(
    method: &str,
    path: &str,
    url: Option<&str>,
    reply: &Result<ProxyResponse, ProxyError>,
) {
    let answer = match reply {
        Ok(reply) => Some((reply.status, reply.body.as_slice())),
        Err(ProxyError::HttpStatus(status)) => Some((*status, &[][..])),
        Err(_) => None,
    };
    after_request(method, path, url, answer);
}

/// The gateway at `url` listed its agents.
pub(crate) fn after_listing(url: &str, listing: &Value) {
    let Some(rows) = listing["profiles"].as_array() else {
        return;
    };
    let names = rows
        .iter()
        .map(|row| row["name"].as_str().map(str::to_owned));
    // One unreadable row could be anybody.
    if let Some(names) = names.collect::<Option<Vec<_>>>() {
        services::agents_listed(url, &names);
    }
}

/// Text from the gateway on one line, without characters that hide or reorder it.
fn plain(text: &str) -> String {
    let space = |c: char| c.is_whitespace() || c.is_control();
    let seen = |c: &char| space(*c) || !Client::is_blank_in_names(*c);
    let text: String = text.chars().filter(seen).collect();
    let words = text.split(space);
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// The agent as the sidebar names it.
pub(crate) fn agent_name(ws: &Ws, profile: &str) -> String {
    let mut cards = ws.workspace.sidebar.agents.iter();
    let card = cards.find(|card| card.profile == profile);
    let name = card.map(|card| plain(&card.display_name));
    name.filter(|name| !name.is_empty())
        .unwrap_or_else(|| plain(profile))
}

/// The gateway as its saved connection names it.
pub(crate) fn machine_name(ws: &Ws, machine: &str) -> String {
    let up = ws.secondary.upstream();
    let saved = up.with_store(|store| {
        let mut all = store.list().iter();
        let own = all.find(|c| services::gateway(&c.url).as_deref() == Some(machine));
        own.map(|c| plain(&c.label))
    });
    saved
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| plain(&host_label(machine, "remote")))
}

fn title(ws: &Ws, ask: &DeviceAsk) -> String {
    let agent = ask.profile.as_deref().map(|p| agent_name(ws, p));
    copy::device_ask_title(agent.as_deref(), &machine_name(ws, &ask.machine))
}

/// A click or tap on something this app drew. A key press is not one.
pub(crate) fn by_mouse(event: &ClickEvent) -> bool {
    !matches!(event, ClickEvent::Keyboard(_))
}

/// One question. Alone, it shrinks to the room there is: its words scroll, its title and buttons
/// stay.
fn card(ws: &Ws, ask: &DeviceAsk, alone: bool, theme: &Theme, cx: &Context<Ws>) -> Div {
    let key = ask.key;
    let guard = &ws.live.secret_prompts.device.guard;
    let clicks = guard.clone();
    let action = |name: &'static str, label, variant, allow: bool| {
        let clicks = clicks.clone();
        button((name, key), label, variant, ButtonSize::Sm, theme)
            .debug_selector(move || name.to_owned())
            .on_click(cx.listener(move |_, event, window, cx| {
                cx.stop_propagation();
                if by_mouse(event)
                    && (!allow || clicks.admits(key, event, window, cx))
                    && let Some(services) = services(cx)
                {
                    services.answer(key, allow);
                }
            }))
    };
    let small = font_size::PORTAL_TYPE_META_SIZE;
    let text = font_size::PORTAL_TYPE_CAPTION_SIZE;
    let summary = plain(&ask.summary);
    let title = title(ws, ask);
    let clear = !ws.live.secret_prompts.is_open() && !crate::plugin_overlay::is_menu_open(ws);
    div()
        .debug_selector(|| "device-consent-card".to_owned())
        .flex()
        .flex_col()
        .map(|el| if alone { el.min_h_0() } else { el.flex_none() })
        .w_full()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.border_hairline())
        .bg(theme.card_inline())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .pt(px(8.0))
                .text_size(px(text))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(icon(Icon::Monitor, 14.0, theme.text_primary()))
                .child(div().min_w_0().child(title.clone())),
        )
        .child(
            div()
                .id(("device-consent-words", key))
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(text))
                .line_height(px(text * LINE))
                .when(!summary.is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .font_family(FONT_MONO)
                            .text_size(px(small))
                            .text_color(theme.text_primary())
                            .child(SharedString::from(summary)),
                    )
                })
                .child(
                    div()
                        .text_color(theme.text_secondary())
                        .child(s::ASSISTANT_APPROVAL_DEVICE_ASK_BODY),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .gap(px(6.0))
                .px(px(8.0))
                .pb(px(8.0))
                .pt(px(4.0))
                .child(action(
                    "device-consent-deny",
                    s::ASSISTANT_APPROVAL_DEVICE_DENY,
                    ButtonVariant::Ghost,
                    false,
                ))
                .child(
                    guard.wrap(
                        key,
                        format!("{title}\n{}", ask.summary).into(),
                        clear,
                        action(
                            "device-consent-allow",
                            s::ASSISTANT_APPROVAL_DEVICE_ALLOW,
                            ButtonVariant::Primary,
                            true,
                        )
                        .into_any_element(),
                    ),
                ),
        )
}

/// The questions of the chat this window shows.
fn own_asks<'a>(ws: &Ws, cx: &'a App) -> Vec<&'a DeviceAsk> {
    let find = || {
        let asks = &cx.try_global::<DeviceGlobal>()?.0.asks;
        let client = &cx.try_global::<Pcg>()?.0;
        let view = crate::secret_prompt_modal::chat_view(ws, client)?;
        let tab = displayed_tab(client, Some(view))?;
        let waits: Vec<_> = client.device_waits_of(tab).map(|wait| wait.key).collect();
        let own = asks.iter().filter(|ask| waits.contains(&ask.key));
        Some(own.collect())
    };
    find().unwrap_or_default()
}

/// Whether a question waits in the chat on screen, which then shows it even when it is empty.
pub(crate) fn asked(ws: &Ws, cx: &App) -> bool {
    !own_asks(ws, cx).is_empty()
}

/// Whether this window asks or offers to let an agent onto this computer. Nothing from a plugin
/// may be drawn over that.
pub(crate) fn is_shown(ws: &Ws, cx: &App) -> bool {
    let native = ws.shell.active_nav.is_native() && !ws.show_connect();
    ws.live.secret_prompts.device.is_open() || (native && asked(ws, cx))
}

/// Toasts can hold a plugin's words: they stay above the cards, and out of sight while the window
/// with the switch is open.
pub(crate) fn place_toasts(ws: &Ws, frame: ShellFrame, window: &Window, cx: &App) -> ShellFrame {
    let device = &ws.live.secret_prompts.device;
    let top = device.cards_top.get().filter(|_| asked(ws, cx));
    if device.is_open() {
        return frame.without_toasts();
    }
    match top {
        Some(top) => frame.toast_floor_height(design(window.viewport_size().height - top)),
        None => frame,
    }
}

/// Folds the strip above the message box away while a question needs its room.
pub(crate) fn make_room<'a>(
    ws: &'a Ws,
    mut composer: Cow<'a, ComposerState>,
    window_height: f32,
    cx: &App,
) -> Cow<'a, ComposerState> {
    let asking =
        ws.live.secret_prompts.is_open() || crate::approval_glue::is_asking(ws) || is_shown(ws, cx);
    let hide_overlays = asking
        && (composer.completion_open
            || (!composer.help_hidden && composer.text == "?")
            || composer.prompt_suggestion.is_some()
            || !composer.history_ghost_disabled
            || composer.open_menu == ComposerMenu::Voice);
    if hide_overlays {
        let masked = composer.to_mut();
        masked.completion_open = false;
        masked.help_hidden = true;
        masked.prompt_suggestion = None;
        masked.history_ghost_disabled = true;
        if masked.open_menu == ComposerMenu::Voice {
            masked.open_menu = ComposerMenu::None;
        }
    }
    if window_height < ROOM_FOR_STRIP && composer.status_drawer_open && asked(ws, cx) {
        composer.to_mut().status_drawer_open = false;
    }
    composer
}

/// Puts its cards under the transcript `view`, where scrolling cannot hide them (Desktop's
/// `sticky bottom-4`).
pub(crate) fn dock(ws: &Ws, view: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let asks = own_asks(ws, cx);
    if asks.is_empty() {
        return view;
    }
    let column = div()
        .id("device-consent-stack")
        .debug_selector(|| "device-consent-stack".to_owned())
        .w_full()
        .max_w(px(CARD_WIDTH))
        .min_h_0()
        .max_h(px(MAX_HEIGHT))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .children(
            asks.iter()
                .map(|ask| card(ws, ask, asks.len() == 1, theme, cx)),
        );
    let column = div()
        .flex()
        .flex_col()
        .min_h_0()
        .w_full()
        .max_w(px(spacing::PORTAL_COLUMN_CONVERSATION))
        .child(column);
    let gutter = px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER);
    let top = ws.live.secret_prompts.device.cards_top.clone();
    let measure = canvas(
        move |at, window, _| {
            if top.replace(Some(at.top())) != Some(at.top()) {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, (), _, _| {},
    );
    // Where room is short the cards scroll instead of reaching under the message box.
    let cards = div()
        .relative()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .items_center();
    let cards = cards.child(measure.absolute().size_full());
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(view)
        .child(cards.px(gutter).pt(px(8.0)).child(column))
}

#[cfg(test)]
#[path = "device_consent_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "device_e2e_tests.rs"]
pub(crate) mod e2e;
