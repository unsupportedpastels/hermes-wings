//! Connect and Install cards: what the backend said, and what each click sends back.
//!
//! An answer names the one row the user clicked. The only thing sent for several rows at once is a
//! decline. Text from a gateway, a model or a link can show a row, never answer it.

use gpui::{
    App, AppContext, BorrowAppContext, Context, Div, Entity, FocusHandle, Focusable,
    InteractiveElement, KeyDownEvent, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder,
    relative,
};
use serde_json::{Map, Value, json};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_i18n::text;
use wings_protocol::core::tool_cards::{Cards, ConnRequest, ConnTarget};
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_transcript::connection_card::{
    ConnectionCard, ConnectionTargetItem, ConnectionVerb, app_title, row_key, safe_link,
};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, switch};
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest::percent_encode;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_actions::{browser_pane, tool_card_glue};

type C<'a> = Context<'a, Ws>;

const CONNECTORS_ROUTE: &str = "/capabilities?tab=connectors";

fn target(request: &ConnRequest, t: &ConnTarget) -> ConnectionTargetItem {
    let launch = (!t.launch.is_empty()).then(|| {
        let env = t.launch_env.join(", ");
        let kind = t.launch_kind.clone();
        let previous = t.launch_previous.clone();
        [kind, t.launch.clone(), previous, t.launch_cwd.clone(), env]
    });
    ConnectionTargetItem {
        name: t.name.clone(),
        display: t.display.clone(),
        kind: match t.kind.as_str() {
            known @ ("connector" | "mcp" | "plugin" | "skill") => known.to_owned(),
            // A kind from a newer backend shows as the generic server row.
            _ => "mcp".to_owned(),
        },
        action: t.action.clone(),
        state: match t.state.as_str() {
            known @ ("connected" | "expired" | "failed" | "initiated" | "not_connected"
            | "skipped") => known.to_owned(),
            _ => "pending".to_owned(),
        },
        description: t.description.clone(),
        detail: t.detail.clone(),
        tier: t.tier.clone(),
        platforms: t.platforms.clone(),
        requires_hermes: t.requires_hermes.clone(),
        tools: t.tools.clone(),
        skill: t.skill.clone(),
        phase: t.phase.clone(),
        connect_url: t.connect_url.clone(),
        alias: t.alias.clone(),
        connection_id: t.connection_id.clone(),
        update: t.update,
        discovery_error: !t.discovery_error.is_empty(),
        launch,
        enabled: t.enabled,
        already_installed: t.already_installed,
        missing_env: t.missing_env.clone(),
        server_errors: t.server_errors.clone(),
        needs_setup: !t.required_env.is_empty(),
        sending: request.sending_to(&t.name),
    }
}

pub(crate) fn project(request: &ConnRequest) -> ConnectionCard {
    ConnectionCard {
        op_id: request.op_id.clone(),
        tool_call_id: request.tool_call_id.clone(),
        settled: request.settled,
        send_failed: request.send_failed,
        target_profile: request
            .targets
            .first()
            .map(|t| t.target_profile.clone())
            .unwrap_or_default(),
        display: request.display.then(|| request.display_suggested.clone()),
        targets: request.targets.iter().map(|t| target(request, t)).collect(),
    }
}

/// Puts each operation's card on the tool row that opened it, in place of the generic row.
pub(crate) fn add_cards(messages: &mut Vec<TranscriptMessage>, cards: &Cards) {
    let requests = cards.connection.iter().chain(cards.kept.iter().rev());
    let mut used: Vec<&str> = Vec::new();
    for request in requests {
        let call = request.tool_call_id.as_str();
        // A finished directory has nothing left to show: its tool row says how it ended.
        let over = request.settled && request.display;
        // Call ids repeat across turns, so an id can carry only the newest card that names it.
        if call.is_empty() || over || used.contains(&call) {
            continue;
        }
        let Some(at) = messages
            .iter()
            .rposition(|m| m.tool_calls.iter().any(|t| t.tool_call_id == call))
        else {
            continue;
        };
        used.push(call);
        messages[at].tool_calls.retain(|t| t.tool_call_id != call);
        let card = project(request);
        // A card that was all of its row belongs to the words that introduce it.
        let bare = &messages[at];
        let alone = bare.tool_calls.is_empty()
            && bare.connections.is_empty()
            && bare.content.trim().is_empty()
            && bare.reasoning_summary.is_none()
            && bare.approval.is_none()
            && bare.clarify.is_none();
        let introduced = at.checked_sub(1).filter(|i| {
            let before = &messages[*i];
            before.role == MessageRole::Assistant
                && !before.streaming
                && !before.content.trim().is_empty()
                && before.error_card.is_none()
        });
        match introduced.filter(|_| alone) {
            Some(before) => {
                messages[before].connections.push(card);
                messages.remove(at);
            }
            None => messages[at].connections.push(card),
        }
    }
    add_loose_card(messages, cards);
}

/// Puts the open operation whose tool row is not on screen on the reply it belongs to, where
/// Desktop draws it. Without a reply it is drawn below the chat.
fn add_loose_card(messages: &mut [TranscriptMessage], cards: &Cards) {
    let Some(open) = cards.connection.as_ref().filter(|c| !c.settled) else {
        return;
    };
    let shown = |m: &TranscriptMessage| m.connections.iter().any(|c| c.op_id == open.op_id);
    if open.op_id.is_empty() || messages.iter().any(shown) {
        return;
    }
    let last = messages.iter_mut().rfind(|m| m.role != MessageRole::System);
    let reply = last.filter(|m| m.role == MessageRole::Assistant && m.error_card.is_none());
    if let Some(reply) = reply {
        reply.connections.push(project(open));
    }
}

/// The open operation `op_id` of the open chat, and that chat's view.
fn open_request<'a>(op_id: &str, cx: &'a C<'_>) -> Option<(u64, &'a ConnRequest)> {
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = client.tabs.get(client.selected)?;
    let request = tab.chat.cards.connection.as_ref()?;
    (request.op_id == op_id && !request.settled).then_some((tab.view_id, request))
}

fn respond(ws: &mut Ws, op_id: &str, result: Value, cx: &mut C<'_>) {
    let Some((view, _)) = open_request(op_id, cx) else {
        return;
    };
    let sent = cx.update_global::<Pcg, _>(|g, _| g.0.respond_connection(view, result));
    let Some(reply) = sent else { return };
    tool_card_glue::invalidate_and_sync(ws, None, cx);
    let (op_id, connection) = (op_id.to_owned(), ws.live.connection_generation);
    cx.spawn(async move |weak, cx| {
        let reply = reply.recv().await;
        let _ = weak.update(cx, |ws, cx| {
            if ws.is_stale_conn(connection) || !cx.has_global::<Pcg>() {
                return;
            }
            if !matches!(reply, Ok(Ok(_))) {
                cx.update_global::<Pcg, _>(|g, _| g.0.connection_send_failed(view, &op_id));
            }
            tool_card_glue::invalidate_and_sync(ws, None, cx);
        });
    })
    .detach();
}

fn answer(status: &str, names: &[&str]) -> Value {
    let row = |name: &&str| json!({ "name": name, "status": status });
    json!({ "targets": names.iter().map(row).collect::<Vec<_>>() })
}

fn reissue(ws: &mut Ws, op_id: &str, name: &str, cx: &mut C<'_>) {
    let Some((view, _)) = open_request(op_id, cx) else {
        return;
    };
    let key = row_key(op_id, name);
    if ws
        .workspace
        .transcript
        .connection_ui
        .reissuing
        .contains(&key)
    {
        return;
    }
    let sent = cx.update_global::<Pcg, _>(|g, _| g.0.reissue_connection(view, op_id, name));
    let Some(reply) = sent else { return };
    let ui = &mut ws.workspace.transcript.connection_ui;
    ui.opened.remove(&key);
    ui.reissuing.insert(key.clone());
    cx.notify();
    let app = app_title(name);
    cx.spawn(async move |weak, cx| {
        let reply = reply.recv().await;
        let _ = weak.update(cx, |ws, cx| {
            ws.workspace.transcript.connection_ui.reissuing.remove(&key);
            if let Ok(Err(e)) = reply {
                let title = text("connectors.connectErrorFor", &[("app", &app)]);
                let detail = ws.sanitize_toast_err(&e, cx);
                ws.push_toast(&title, detail, ToastTone::Warning);
            }
            cx.notify();
        });
    })
    .detach();
}

/// Carries out `verb` on the card of operation `op_id`.
pub(crate) fn handle(
    ws: &mut Ws,
    op_id: &str,
    verb: ConnectionVerb,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    use ConnectionVerb as V;
    if let V::ToggleTools(name) = &verb {
        let open = &mut ws.workspace.transcript.connection_ui.tools_open;
        let key = row_key(op_id, name);
        if !open.remove(&key) {
            open.insert(key);
        }
        return cx.notify();
    }
    if !ws.is_live_mode() {
        return;
    }
    match (&verb, window) {
        (V::Rename(name), Some(window)) => {
            let shown = ws.workspace.transcript.messages.iter();
            let cards = shown.flat_map(|m| &m.connections);
            let mut rows = cards.filter(|c| c.op_id == op_id).flat_map(|c| &c.targets);
            let account = rows.find(|t| t.name == *name).map(|t| &t.connection_id);
            if let Some(account) = account.filter(|id| !id.is_empty()) {
                let (name, account) = (percent_encode(name), percent_encode(account));
                let route = format!("{CONNECTORS_ROUTE}&connector={name}&rename={account}");
                ws.open_settings_route(&route, window, cx);
            }
            return;
        }
        (V::Browse, Some(window)) => return ws.open_settings_route(CONNECTORS_ROUTE, window, cx),
        (V::Setup(name), Some(window)) => return open_setup(ws, op_id, name, window, cx),
        _ => {}
    }
    let Some(card) = open_request(op_id, cx).map(|(_, r)| project(r)) else {
        return;
    };
    let row = |name: &str| card.targets.iter().find(|t| t.name == *name);
    // Only what the row offers now: a click can be older than the frame that moved the row.
    let offered = |name: &str| row(name).and_then(|t| card.verb(t)) == Some(verb.clone());
    match &verb {
        V::Approve(name) if offered(name) => {
            respond(ws, op_id, answer("approved", &[name]), cx);
        }
        V::Reissue(name) if offered(name) => reissue(ws, op_id, name, cx),
        V::OpenLink(name) if offered(name) => {
            let link = row(name).and_then(|t| safe_link(&t.connect_url));
            if let Some(link) = link {
                browser_pane::open_external(ws, link, cx);
                let opened = &mut ws.workspace.transcript.connection_ui.opened;
                opened.insert(row_key(op_id, name));
                cx.notify();
            }
        }
        V::Skip(name) if card.skippable().contains(&name.as_str()) => {
            respond(ws, op_id, answer("skipped", &[name]), cx);
        }
        V::SkipRest => {
            let rows = card.skippable();
            let result = if rows.is_empty() {
                json!({ "settled_by": "continue" })
            } else {
                answer("skipped", &rows)
            };
            respond(ws, op_id, result, cx);
        }
        V::Continue => respond(ws, op_id, json!({ "settled_by": "continue" }), cx),
        _ => {}
    }
}

/// A message typed while a card waits ends the operation. Otherwise the message would wait behind
/// the tool until the card's deadline (`skipConnectionRequest`).
pub(crate) fn finish_before_send(ws: &mut Ws, cx: &mut C<'_>) {
    let open = cx.try_global::<Pcg>().and_then(|g| {
        let tab = g.0.tabs.get(g.0.selected)?;
        let request = tab.chat.cards.connection.as_ref()?;
        (!request.settled).then(|| request.op_id.clone())
    });
    if let Some(op_id) = open.filter(|_| ws.workspace.composer.can_submit()) {
        respond(ws, &op_id, json!({ "settled_by": "continue" }), cx);
    }
}

/// The browser came back from a sign-in through `hermes://connections/done`. Shows the chat that
/// asked and has its backend read the account now. The link names a card; it moves no row.
/// Returns `false` when no open chat has that operation waiting.
pub(crate) fn done(ws: &mut Ws, op_id: &str, window: &mut Window, cx: &mut C<'_>) -> bool {
    let found = cx.try_global::<Pcg>().and_then(|g| {
        let client = &g.0;
        let waits = |r: &ConnRequest| r.op_id == op_id && !r.settled;
        let at = client
            .tabs
            .iter()
            .position(|t| t.chat.cards.connection.as_ref().is_some_and(waits))?;
        let tab = &client.tabs[at];
        Some((tab.view_id, tab.chat.id.clone(), at == client.selected))
    });
    let Some((view, session, shown)) = found else {
        return false;
    };
    if !shown {
        let ids = &ws.live.tab_view_ids;
        let id = ids.iter().find(|(_, v)| **v == view).map(|(id, _)| id);
        if let Some(id) = id.cloned() {
            let select = wings_shell::model::ShellAction::SelectTab(id);
            ws.handle_shell_action(select, window, cx);
        }
    }
    let params = json!({
        "op_id": op_id,
        "owner": { "session_id": session, "type": "session" },
    });
    // The backend checks the account by itself soon anyway, so a refusal needs no notice.
    let _ = cx.update_global::<Pcg, _>(|g, _| g.0.rpc_result("connectors.operation.wake", params));
    cx.notify();
    true
}

/// [`done`] for a validated `hermes://connections/done?op=…` link.
pub(crate) fn finish_link(uri: &str, cx: &mut App) -> bool {
    let query = uri.split_once('?').map_or("", |(_, q)| q);
    let op = query.split('&').find_map(|p| p.strip_prefix("op="));
    let (Some(op), Some(window)) = (op, crate::globals::focus_or_open_workspace(cx)) else {
        return false;
    };
    window
        .update(cx, |ws, window, cx| done(ws, op, window, cx))
        .unwrap_or(false)
}

struct Field {
    name: String,
    required: bool,
    input: Entity<ComposerInput>,
}

/// The form of a row that needs credentials, and an install's Advanced choices.
pub(crate) struct Setup {
    editor: Option<gpui::EntityId>,
    op_id: String,
    target: Box<ConnTarget>,
    fields: Vec<Field>,
    enable: bool,
    force: bool,
    missing: bool,
    focus: FocusHandle,
    _inputs: Vec<Subscription>,
}

fn is_catalog(t: &ConnTarget) -> bool {
    matches!(t.kind.as_str(), "plugin" | "skill")
}

fn open_setup(ws: &mut Ws, op_id: &str, name: &str, window: &mut Window, cx: &mut C<'_>) {
    let found = open_request(op_id, cx).and_then(|(_, r)| {
        let t = r.targets.iter().find(|t| t.name == name)?;
        let waits = target(r, t).state == "pending" && !r.sending_to(name);
        waits.then(|| Box::new(t.clone()))
    });
    let Some(target) = found else { return };
    let mut inputs = Vec::new();
    let fields: Vec<Field> = target
        .required_env
        .iter()
        .map(|f| {
            let hint = if f.prompt.is_empty() {
                &f.name
            } else {
                &f.prompt
            };
            let input = cx.new(|cx| {
                let mut input = ComposerInput::new(hint.clone(), true, cx).with_primary_selection();
                input.set_masked(f.secret);
                if !f.secret {
                    input.set_text(f.default.clone(), cx);
                }
                input
            });
            inputs.push(cx.subscribe(&input, |ws, _, event, cx| match event {
                ComposerInputEvent::Submit(_) => confirm_setup(ws, cx),
                ComposerInputEvent::Escape => close_setup(ws, cx),
                _ => {}
            }));
            Field {
                name: f.name.clone(),
                required: f.required,
                input,
            }
        })
        .collect();
    let focus = cx.focus_handle();
    let first = fields.first().map(|f| f.input.focus_handle(cx));
    window.focus(first.as_ref().unwrap_or(&focus), cx);
    ws.live.connection_setup = Some(Setup {
        editor: ws.front_editor_id(),
        op_id: op_id.to_owned(),
        target,
        fields,
        enable: true,
        force: false,
        missing: false,
        focus,
        _inputs: inputs,
    });
    cx.notify();
}

fn close_setup(ws: &mut Ws, cx: &mut C<'_>) {
    ws.live.connection_setup = None;
    ws.pending_focus_root = true;
    cx.notify();
}

fn confirm_setup(ws: &mut Ws, cx: &mut C<'_>) {
    let Some(setup) = &mut ws.live.connection_setup else {
        return;
    };
    let mut env = Map::new();
    let mut missing = false;
    for field in &setup.fields {
        let value = field.input.read(cx).text().trim().to_owned();
        missing |= field.required && value.is_empty();
        if !value.is_empty() {
            env.insert(field.name.clone(), Value::String(value));
        }
    }
    setup.missing = missing;
    if missing {
        return cx.notify();
    }
    let t = &setup.target;
    if is_catalog(t) {
        let flag = |on: bool| if on { "1" } else { "0" };
        let mut set = |key: &str, value: &str| env.insert(key.to_owned(), value.into());
        set("force", flag(setup.force));
        set("target_profile", &t.target_profile);
        if t.kind == "plugin" {
            set("agent_half", "1");
            set("enable", flag(setup.enable));
            if t.has_desktop_half {
                set("desktop_half", "1");
            }
            if !t.sha.is_empty() {
                set("ref", &t.sha);
            }
        }
    }
    let row = json!({ "name": t.name, "status": "approved", "env": env });
    let (op_id, editor) = (setup.op_id.clone(), setup.editor);
    close_setup(ws, cx);
    ws.with_sheet_chat(editor, cx, |chat, cx| {
        respond(chat, &op_id, json!({ "targets": [row] }), cx)
    });
}

/// Mounts the open form over `root`.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(setup) = &ws.live.connection_setup else {
        return root;
    };
    let t = &setup.target;
    let catalog = is_catalog(t);
    let small = |words: String| {
        div()
            .min_w_0()
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
            .text_color(theme.text_secondary())
            .child(SharedString::from(words))
    };
    let name = if t.display.is_empty() {
        app_title(&t.name)
    } else {
        t.display.clone()
    };
    let title = if catalog {
        name
    } else {
        text("connectors.setup", &[("server", &name)])
    };
    let sha: String = t.sha.chars().take(12).collect();
    let scan =
        wings_i18n::generated::get(&format!("assistant.catalogInstall.scan.{}", t.scan_status));
    let facts = [
        (s::SETTINGS_PLUGINS_INSTALL_MODAL_REPO_LABEL, t.repo.clone()),
        (s::ASSISTANT_CATALOG_INSTALL_COMMIT_LABEL, sha),
        (s::ASSISTANT_CATALOG_INSTALL_SUBDIR_LABEL, t.subdir.clone()),
        (
            s::ASSISTANT_CATALOG_INSTALL_SECURITY_HEADING,
            [scan.unwrap_or_default(), t.scan_summary.trim()]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" \u{b7} "),
        ),
    ];
    let facts = facts
        .into_iter()
        .filter(|(_, value)| catalog && !value.is_empty())
        .map(|(label, value)| small(format!("{label}: {value}")));
    let fields = setup.fields.iter().map(|f| {
        let focus = f.input.focus_handle(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(small(f.name.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_h(px(32.0))
                    .px(px(8.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .bg(theme.field())
                    .border_1()
                    .border_color(theme.border_field())
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        window.focus(&focus, cx);
                    })
                    .child(f.input.clone()),
            )
    });
    let toggle = |id: &'static str, label: &'static str, on: bool, flip: fn(&mut Setup)| {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(small(label.to_owned()))
            .child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        if let Some(setup) = &mut ws.live.connection_setup {
                            flip(setup);
                            cx.notify();
                        }
                    }))
                    .child(switch(on, theme)),
            )
    };
    let go = if catalog || t.action == "install" {
        s::ASSISTANT_CATALOG_INSTALL_INSTALL
    } else {
        s::CONNECTORS_CONNECT
    };
    let sm = ButtonSize::Sm;
    let footer = div()
        .flex()
        .justify_end()
        .gap(px(8.0))
        .child(
            button(
                "setup-cancel",
                s::COMMON_CANCEL,
                ButtonVariant::Ghost,
                sm,
                theme,
            )
            .on_click(cx.listener(|ws, _, _, cx| close_setup(ws, cx))),
        )
        .child(
            button("setup-confirm", go, ButtonVariant::Primary, sm, theme)
                .on_click(cx.listener(|ws, _, _, cx| confirm_setup(ws, cx))),
        );
    let card = div()
        .id("connection-setup")
        .debug_selector(|| "connection-setup".to_owned())
        .track_focus(&setup.focus)
        .on_key_down(cx.listener(|ws, event: &KeyDownEvent, _, cx| {
            let ks = &event.keystroke;
            let m = ks.modifiers;
            if ks.key == "escape" {
                close_setup(ws, cx);
                cx.stop_propagation();
                return;
            }
            let printable = ks.key != "enter"
                && ks.key != "tab"
                && !m.control
                && !m.platform
                && !m.alt
                && ks
                    .key_char
                    .as_deref()
                    .is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control));
            if !printable {
                cx.stop_propagation();
            }
        }))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .w_full()
        .max_w(px(512.0))
        .max_h(relative(0.8))
        .overflow_y_scroll()
        .p(px(16.0))
        .font_family(wings_ui::faces::body())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(SharedString::from(title)),
        )
        .when(!t.instructions.is_empty(), |c| {
            c.child(small(t.instructions.clone()))
        })
        .children(facts)
        .children(fields)
        .when(t.kind == "plugin", |c| {
            let label = s::SETTINGS_PLUGINS_INSTALL_MODAL_ENABLE_AGENT;
            c.child(toggle("setup-enable", label, setup.enable, |s| {
                s.enable = !s.enable
            }))
        })
        .when(catalog, |c| {
            let label = s::SETTINGS_PLUGINS_INSTALL_MODAL_FORCE_REINSTALL;
            c.child(toggle("setup-force", label, setup.force, |s| {
                s.force = !s.force
            }))
        })
        .when(setup.missing, |c| {
            let words = s::ASSISTANT_MCP_SETUP_ENV_REQUIRED.to_owned();
            c.child(small(words).text_color(theme.text_danger()))
        })
        .child(footer);
    let backdrop = div()
        .id("connection-setup-backdrop")
        .absolute()
        .inset_0()
        .occlude();
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_center()
        .px(px(24.0))
        .child(card);
    root.child(deferred_layer(backdrop, MODAL_BACKDROP))
        .child(deferred_layer(sheet, MODAL_CONTENT))
}

#[cfg(test)]
#[path = "connection_glue_tests.rs"]
mod tests;
