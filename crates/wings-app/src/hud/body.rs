//! Render the existing composer and transcript, without workspace chrome.
use super::*;
use crate::workspace::{
    cached_panes, chat_host, selection_glue, workspace_panes as panes, workspace_scroll,
};
use gpui::{AnyElement, KeyDownEvent};

pub(super) fn render(
    ws: &mut Ws,
    show: bool,
    clip: Rc<std::cell::Cell<Option<u16>>>,
    w: &mut Window,
    cx: &mut Context<Ws>,
) -> AnyElement {
    let theme = ws.theme;
    crate::secret_prompt_modal::sync(ws, w, cx);
    crate::menu_gate::sync_focus(ws, w, cx);
    crate::prompt_suggestion_glue::slash_at_glue::sync_completion_catalogs(ws);
    crate::live_client::stream_gate::catch_up(ws, w, cx);
    // Beside other chats the window's own editor is dormant. Present the
    // front pane, whose handlers know their chat, agent and machine.
    let pane = chat_host::for_panel(ws, cx);
    let split = ws.showing_split();
    let chat = match &pane {
        Some(pane) => pane.update(cx, |chat, cx| {
            let inner = div()
                .w_full()
                .flex()
                .flex_col()
                .when(show, |el| el.flex_1().min_h_0())
                .child(composer(chat, w, cx))
                .when(show, |el| {
                    el.child(cached_panes::chat(chat, theme.stage(), 0., cx))
                });
            cached_panes::frame(chat, inner, cx)
        }),
        None if split => chat_host::missing_front(ws, cx),
        None => composer(ws, w, cx).into_any_element(),
    };
    let root = panes::workspace_root(theme.transparent(), true)
        .flex()
        .flex_col()
        .min_h_0()
        .flex_1()
        .text_color(theme.text_primary())
        .track_focus(&ws.focus)
        .on_children_prepainted(move |children, w, cx| {
            let height = children
                .first()
                .filter(|_| !show)
                .map(|b| (f32::from(b.bottom() + px(4.)) * w.scale_factor()).ceil() as u16);
            if clip.replace(height) != height {
                w.defer(cx, move |w, cx| {
                    if let Some(hud) = w.root::<Hud>().flatten()
                        && let Some(host) = &hud.read(cx).host
                    {
                        host.clip(w, height);
                    }
                });
            }
        })
        .capture_key_down(cx.listener(capture))
        .on_key_down(cx.listener(crate::keymap_hooks::bubble_key))
        .child(chat);
    let root = if show && !split {
        root.child(cached_panes::chat(ws, theme.stage(), 0., cx))
    } else {
        root
    };
    let root = match &pane {
        Some(pane) => panes::track_draft_press(root, pane.read(cx)),
        None => panes::track_draft_press(root, ws),
    };
    let root = crate::live_client::helpers::presence_glue::listen(root, cx);
    let root = selection_glue::attach_actions(root, cx);
    let root = groups::attach_all_modals(ws, root, &theme, cx);
    let root = crate::menu_gate::attach(root, cx);
    let root = crate::folder_picker::attach(ws, root, &theme, cx);
    let root = crate::first_run::finish_render(ws, root, &theme, w, cx);
    cached_panes::frame(ws, root, cx)
}

fn composer(ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>) -> gpui::Div {
    let theme = ws.theme;
    ws.sync_live_attachment_chips(cx);
    ws.sync_live_draft(cx);
    crate::clarify_input_glue::sync(ws, w, cx);
    crate::prompt_glue::sync(ws, w, cx);
    crate::prompt_suggestion_glue::sync_composer_input_suggestion(ws, cx);
    workspace_scroll::sync(ws, w, cx);
    let view = crate::prompt_suggestion_glue::tab_glue::composer_for_render_checked(ws, cx);
    let composer = wings_composer::view::render_composer_with_bounds(
        &view,
        Some(ws.composer_input.clone().into_any_element()),
        &ws.trigger_bounds,
        &theme,
        panes::composer_callback(ws, cx),
    );
    let composer = crate::right_panel::files::drag::accept(composer, &theme, cx);
    div().flex_none().w_full().bg(theme.stage()).child(composer)
}

fn capture(ws: &mut Ws, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Ws>) {
    if !event.prefer_character_input
        && !crate::keymap_run::is_composing(ws, w, cx)
        && let Some(combo) =
            crate::keymap::combo_from_keystroke(&event.keystroke, crate::keymap_run::IS_MACOS)
    {
        let keys = crate::keymap_glue::with_keymap(cx, |map| map.actions_for(&combo));
        if matches!(
            keys.first().map(String::as_str),
            Some("view.closeTab" | "view.toggleHud")
        ) {
            cx.stop_propagation();
            if !event.is_held {
                w.remove_window();
            }
            return;
        }
    }
    panes::capture_key(ws, event, w, cx);
}
