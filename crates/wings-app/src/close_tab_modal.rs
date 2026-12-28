//! "Close running tab?" (Desktop `session-tile.tsx`, `SessionTileCloseConfirm`).
//!
//! A tab whose chat works or waits for an answer closes only after a yes. When several tabs close
//! together the quiet ones go at once, and each working one asks in turn.

use gpui::{Context, Div, FocusHandle, KeyDownEvent, Window};
use wings_i18n::generated::strings as s;
use wings_ui::Theme;

use super::model_switch::{Choice, over, question};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::tab_glue;

type Ws = WingsWorkspace;

/// The working tabs a close asked about, first one on screen: tab id and title.
#[derive(Default)]
pub(crate) struct CloseTabUi {
    open: Option<OpenAsk>,
}

struct OpenAsk {
    tabs: Vec<(String, String)>,
    cancel: FocusHandle,
    close: FocusHandle,
}

impl CloseTabUi {
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

/// Asks about `tabs`, one after the other.
pub(crate) fn ask(
    ws: &mut Ws,
    tabs: Vec<(String, String)>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    if tabs.is_empty() {
        return;
    }
    let open = OpenAsk {
        tabs,
        cancel: cx.focus_handle(),
        close: cx.focus_handle(),
    };
    // A stray Enter keeps the tab.
    window.focus(&open.cancel, cx);
    ws.live.secret_prompts.close.open = Some(open);
    cx.notify();
}

fn finish(ws: &mut Ws, yes: bool, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(mut open) = ws.live.secret_prompts.close.open.take() else {
        return;
    };
    cx.stop_propagation();
    let first = open.tabs.remove(0);
    if yes {
        tab_glue::close_working_tab(ws, first, window, cx);
    }
    let shown = |tab: &(String, String)| ws.shell.tabs.iter().any(|t| t.id == tab.0);
    open.tabs.retain(shown);
    if open.tabs.is_empty() {
        ws.restore_root_focus(Some(window), cx);
    }
    ask(ws, open.tabs, window, cx);
    cx.notify();
}

pub(super) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(open) = &ws.live.secret_prompts.close.open else {
        return false;
    };
    let on_close = open.close.is_focused(window);
    match event.keystroke.key.as_str() {
        "escape" if !event.is_held => finish(ws, false, window, cx),
        "enter" | "space" if !event.is_held => finish(ws, on_close, window, cx),
        "tab" | "left" | "right" => {
            let next = if on_close { &open.cancel } else { &open.close };
            window.focus(next, cx);
            cx.stop_propagation();
        }
        _ => {}
    }
    true
}

pub(super) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(open) = &ws.live.secret_prompts.close.open else {
        return root;
    };
    let choices = [
        Choice {
            id: "close-tab-cancel",
            label: s::COMMON_CANCEL,
            focus: &open.cancel,
        },
        Choice {
            id: "close-tab-confirm",
            label: s::ZONES_CLOSE_RUNNING_CONFIRM,
            focus: &open.close,
        },
    ];
    let (title, body) = (s::ZONES_CLOSE_RUNNING_TITLE, s::ZONES_CLOSE_RUNNING_BODY);
    let dialog = question(
        "close-tab",
        title.into(),
        body.into(),
        choices,
        finish,
        theme,
        cx,
    );
    over(root, dialog, finish, theme, cx)
}

/// The tabs asked about, the one on screen first.
#[cfg(test)]
pub(crate) fn asked(ws: &Ws) -> Vec<&str> {
    let open = ws.live.secret_prompts.close.open.as_ref();
    open.map_or_else(Vec::new, |o| o.tabs.iter().map(|t| t.0.as_str()).collect())
}
