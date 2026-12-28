//! Docked plain-text Preview Console drawer and extra per-pane state for the in-app Browser.
//!
//! Mirrors Desktop's `preview-console-state.ts` and `preview-console.tsx` (`584faaea`):
//! - Bounded history (200 entries, 64 KiB/msg, 4 KiB/source, 512 KiB total).
//! - Untrusted page output is rendered strictly as length-limited plain text (never parsed
//!   as HTML, Markdown, or ANSI).
//! - Nothing from a page ever reaches the clipboard or chat composer without an explicit
//!   user click; "Send to chat" inserts a safely fenced block into the draft without sending.

use std::collections::{HashSet, VecDeque};

use gpui::{
    Bounds, ClipboardItem, Context, Div, FontWeight, InteractiveElement, ParentElement, Pixels,
    Point, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;
use wings_webview::PreviewConsoleMessage;
use wings_webview::preview_console::{
    PREVIEW_CONSOLE_MAX_ENTRIES, PREVIEW_CONSOLE_MAX_MESSAGE_CHARS,
    PREVIEW_CONSOLE_MAX_SOURCE_CHARS, PREVIEW_CONSOLE_MAX_TOTAL_CHARS, sanitize_and_truncate,
};

use crate::workspace::WingsWorkspace;

const CONSOLE_HEIGHT_PX: f32 = 240.0;
const CONSOLE_HEADER_HEIGHT_PX: f32 = 32.0;
const DISPLAY_MSG_MAX_CHARS: usize = 4_096;

/// One retained console entry owned by the browser pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleEntry {
    pub(crate) id: u64,
    pub(crate) level: u8,
    pub(crate) message: String,
    pub(crate) source: Option<String>,
    pub(crate) line: Option<u32>,
}

impl ConsoleEntry {
    fn char_len(&self) -> usize {
        self.message.chars().count() + self.source.as_deref().map_or(0, |src| src.chars().count())
    }
}

/// Bounded per-pane console state matching Desktop's `createPreviewConsoleState`.
#[derive(Default)]
pub(crate) struct BrowserConsoleState {
    pub(crate) open: bool,
    next_id: u64,
    pub(crate) logs: VecDeque<ConsoleEntry>,
    pub(crate) selected: HashSet<u64>,
    total_chars: usize,
}

impl BrowserConsoleState {
    /// Appends one sanitized, truncated console entry, evicting oldest entries past limits.
    pub(crate) fn append(&mut self, msg: PreviewConsoleMessage) {
        self.next_id = self.next_id.saturating_add(1);
        let entry = ConsoleEntry {
            id: self.next_id,
            level: msg.level.min(3),
            message: sanitize_and_truncate(&msg.message, PREVIEW_CONSOLE_MAX_MESSAGE_CHARS),
            source: msg
                .source
                .as_deref()
                .map(|src| sanitize_and_truncate(src, PREVIEW_CONSOLE_MAX_SOURCE_CHARS))
                .filter(|src| !src.is_empty()),
            line: msg.line,
        };
        self.total_chars = self.total_chars.saturating_add(entry.char_len());
        self.logs.push_back(entry);
        while self.logs.len() > 1
            && (self.logs.len() > PREVIEW_CONSOLE_MAX_ENTRIES
                || self.total_chars > PREVIEW_CONSOLE_MAX_TOTAL_CHARS)
        {
            if let Some(old) = self.logs.pop_front() {
                self.total_chars = self.total_chars.saturating_sub(old.char_len());
                self.selected.remove(&old.id);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.logs.clear();
        self.selected.clear();
        self.total_chars = 0;
    }

    pub(crate) fn reset(&mut self) {
        self.open = false;
        self.next_id = 0;
        self.clear();
    }

    pub(crate) fn toggle_select(&mut self, id: u64) {
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
    }

    /// Returns selected entries when any are selected, otherwise all retained entries.
    pub(crate) fn sendable(&self) -> Vec<ConsoleEntry> {
        if self.selected.is_empty() {
            self.logs.iter().cloned().collect()
        } else {
            self.logs
                .iter()
                .filter(|e| self.selected.contains(&e.id))
                .cloned()
                .collect()
        }
    }
}

/// Extra toolbar/drawer state grouped under one field on `BrowserPaneState`.
#[derive(Default)]
pub(crate) struct BrowserExtras {
    pub(crate) more_menu: Option<Point<Pixels>>,
    pub(crate) more_bounds: Option<Bounds<Pixels>>,
    pub(crate) console: BrowserConsoleState,
}

impl BrowserExtras {
    pub(crate) fn reset(&mut self) {
        self.more_menu = None;
        self.console.reset();
    }
}

fn level_label(level: u8) -> &'static str {
    match level {
        1 => "info",
        2 => "warn",
        3 => "error",
        _ => "log",
    }
}

fn compact_url(value: &str) -> String {
    let trimmed = value.trim();
    if let Some(rest) = trimmed
        .strip_prefix("file://")
        .or_else(|| trimmed.strip_prefix("FILE://"))
    {
        return rest.split(['?', '#']).next().unwrap_or(rest).to_owned();
    }
    if let Some((_, rest)) = trimmed.split_once("://") {
        let no_frag = rest.split('#').next().unwrap_or(rest);
        if !no_frag.is_empty() {
            return no_frag.to_owned();
        }
    }
    trimmed.to_owned()
}

/// Formats one console entry identically to Desktop's `formatLogLine`.
pub(crate) fn format_log_line(entry: &ConsoleEntry) -> String {
    let head = format!("[{}]", level_label(entry.level));
    let tail = match entry.source.as_deref() {
        Some(src) if !src.is_empty() => match entry.line {
            Some(line) if line > 0 => format!(" ({}:{line})", compact_url(src)),
            _ => format!(" ({})", compact_url(src)),
        },
        _ => String::new(),
    };
    format!("{head} {}{tail}", entry.message).trim().to_owned()
}

/// Formats multiple entries separated by newlines (`formatConsoleEntries`).
pub(crate) fn format_entries(entries: &[ConsoleEntry]) -> String {
    entries
        .iter()
        .map(format_log_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Wraps formatted entries in a fence longer than any backtick run inside the untrusted body
/// so page output cannot break out of the fenced code block in the chat composer.
pub(crate) fn format_prompt_block(entries: &[ConsoleEntry]) -> String {
    let body = format_entries(entries);
    let mut max_run = 0usize;
    let mut run = 0usize;
    for b in body.bytes() {
        if b == b'`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(if max_run >= 3 { max_run + 1 } else { 3 });
    format!(
        "{}\n{fence}\n{body}\n{fence}",
        s::PREVIEW_CONSOLE_PROMPT_HEADER
    )
}

pub(crate) fn copy_entries(
    ws: &mut WingsWorkspace,
    only: Option<u64>,
    cx: &mut Context<WingsWorkspace>,
) {
    let entries = pick_entries(ws, only);
    if entries.is_empty() {
        return;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(format_entries(&entries)));
    cx.notify();
}

pub(crate) fn send_entries(
    ws: &mut WingsWorkspace,
    only: Option<u64>,
    window: &mut gpui::Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let entries = pick_entries(ws, only);
    if entries.is_empty() {
        return;
    }
    let count = entries.len();
    let block = format_prompt_block(&entries);
    if !ws.insert_block(&block, window, cx) {
        cx.notify();
        return;
    }
    ws.browser_pane.extras.console.selected.clear();
    let detail = if count == 1 {
        "1 log entry inserted into the draft.".to_owned()
    } else {
        format!("{count} log entries inserted into the draft.")
    };
    ws.push_toast(
        s::PREVIEW_CONSOLE_SENT_TITLE,
        Some(detail),
        ToastTone::Success,
    );
    cx.notify();
}

fn pick_entries(ws: &WingsWorkspace, only: Option<u64>) -> Vec<ConsoleEntry> {
    let console = &ws.browser_pane.extras.console;
    match only {
        Some(id) => console
            .logs
            .iter()
            .find(|e| e.id == id)
            .cloned()
            .into_iter()
            .collect(),
        None => console.sendable(),
    }
}

fn header_action(
    id: &'static str,
    kind: Icon,
    label: &'static str,
    enabled: bool,
    theme: &Theme,
) -> gpui::Stateful<Div> {
    let ink = if enabled {
        theme.text_secondary()
    } else {
        theme.text_quaternary()
    };
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .items_center()
        .gap(wings_ui::scale::px(4.0))
        .px(wings_ui::scale::px(6.0))
        .py(wings_ui::scale::px(3.0))
        .rounded(wings_ui::scale::px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(wings_ui::scale::px(10.0))
        .text_color(ink)
        .when(enabled, |el| {
            el.cursor_pointer().hover(|st| {
                st.bg(theme.control_hover())
                    .text_color(theme.text_primary())
            })
        })
        .child(icon(kind, 11.0, ink))
        .child(label)
}

/// Renders the docked bottom Preview Console drawer in normal flex flow below the webview.
pub(super) fn render_console(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let console = &ws.browser_pane.extras.console;
    let has_logs = !console.logs.is_empty();
    let sel_count = console.selected.len();
    let (w_send, w_copy, w_clear) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
    let px = wings_ui::scale::px;

    let mut left = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_secondary())
        .child(icon(Icon::Terminal, 13.0, theme.text_secondary()))
        .child(s::PREVIEW_CONSOLE_TITLE);
    if sel_count > 0 {
        left = left.child(
            div()
                .px(px(6.0))
                .py(px(1.0))
                .rounded_full()
                .bg(theme.control())
                .text_size(px(9.5))
                .text_color(theme.text_secondary())
                .child(format!("{sel_count} selected")),
        );
    }

    let send_btn = header_action(
        "browser-console-send",
        Icon::Send,
        s::PREVIEW_CONSOLE_SEND_TO_CHAT,
        has_logs,
        theme,
    )
    .when(has_logs, |el| {
        el.on_click(move |_, window, cx| {
            let _ = w_send.update(cx, |ws, cx| send_entries(ws, None, window, cx));
        })
    });
    let copy_btn = header_action(
        "browser-console-copy",
        Icon::Copy,
        s::PREVIEW_CONSOLE_COPY,
        has_logs,
        theme,
    )
    .when(has_logs, |el| {
        el.on_click(move |_, _, cx| {
            let _ = w_copy.update(cx, |ws, cx| copy_entries(ws, None, cx));
        })
    });
    let clear_btn = header_action(
        "browser-console-clear",
        Icon::Trash,
        s::PREVIEW_CONSOLE_CLEAR,
        has_logs,
        theme,
    )
    .when(has_logs, |el| {
        el.on_click(move |_, _, cx| {
            let _ = w_clear.update(cx, |ws, cx| {
                ws.browser_pane.extras.console.clear();
                cx.notify();
            });
        })
    });

    let header = div()
        .debug_selector(|| "browser-console-header".to_owned())
        .flex_none()
        .h(px(CONSOLE_HEADER_HEIGHT_PX))
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .bg(theme.chrome())
        .border_b_1()
        .border_color(theme.border_hairline())
        .child(left)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(send_btn)
                .child(copy_btn)
                .child(clear_btn),
        );

    let mut body = div()
        .id("browser-console-body")
        .debug_selector(|| "browser-console-body".to_owned())
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(8.0))
        .py(px(6.0))
        .font_family(FONT_MONO)
        .font_weight(FontWeight::NORMAL)
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .line_height(relative(1.4));

    if console.logs.is_empty() {
        body = body.child(
            div()
                .debug_selector(|| "browser-console-empty".to_owned())
                .py(px(6.0))
                .text_color(theme.text_tertiary())
                .child(s::PREVIEW_CONSOLE_EMPTY),
        );
    } else {
        for entry in &console.logs {
            let id = entry.id;
            let selected = console.selected.contains(&id);
            let ink = match entry.level {
                1 => theme.status_info(),
                2 => theme.status_warning(),
                3 => theme.text_danger(),
                _ => theme.text_primary(),
            };
            let shown_msg = if entry.message.chars().count() > DISPLAY_MSG_MAX_CHARS {
                sanitize_and_truncate(&entry.message, DISPLAY_MSG_MAX_CHARS)
            } else {
                entry.message.clone()
            };
            let (ws_sel, ws_cp, ws_sd) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
            let mut text_col = div()
                .flex_1()
                .min_w_0()
                .child(div().text_color(ink).child(SharedString::from(shown_msg)));
            if let Some(src) = entry.source.as_deref() {
                let loc = match entry.line {
                    Some(l) if l > 0 => format!("{}:{l}", compact_url(src)),
                    _ => compact_url(src),
                };
                text_col = text_col.child(
                    div()
                        .truncate()
                        .text_size(px(10.0))
                        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
                        .text_color(theme.text_tertiary())
                        .child(SharedString::from(loc)),
                );
            }
            let badge = div()
                .id(("browser-console-badge", id))
                .debug_selector(move || format!("browser-console-badge-{id}"))
                .flex_none()
                .w(px(46.0))
                .cursor_pointer()
                .text_color(ink.opacity(0.8))
                .hover(|st| st.text_color(ink))
                .on_click(move |_, _, cx| {
                    let _ = ws_sel.update(cx, |ws, cx| {
                        ws.browser_pane.extras.console.toggle_select(id);
                        cx.notify();
                    });
                })
                .child(level_label(entry.level).to_ascii_uppercase());
            let row_copy = div()
                .id(("browser-console-row-copy", id))
                .debug_selector(move || format!("browser-console-row-copy-{id}"))
                .flex_none()
                .p(px(3.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|st| st.bg(theme.control_hover()))
                .on_click(move |_, _, cx| {
                    let _ = ws_cp.update(cx, |ws, cx| copy_entries(ws, Some(id), cx));
                })
                .child(icon(Icon::Copy, 11.0, theme.text_tertiary()));
            let row_send = div()
                .id(("browser-console-row-send", id))
                .debug_selector(move || format!("browser-console-row-send-{id}"))
                .flex_none()
                .p(px(3.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|st| st.bg(theme.control_hover()))
                .on_click(move |_, window, cx| {
                    let _ = ws_sd.update(cx, |ws, cx| send_entries(ws, Some(id), window, cx));
                })
                .child(icon(Icon::Send, 11.0, theme.text_tertiary()));
            let row = div()
                .debug_selector(move || format!("browser-console-row-{id}"))
                .flex()
                .items_start()
                .gap(px(6.0))
                .px(px(4.0))
                .py(px(3.0))
                .mb(px(2.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .border_1()
                .border_color(if selected {
                    theme.border_control()
                } else {
                    theme.transparent()
                })
                .when(selected, |el| el.bg(theme.control_hover()))
                .hover(|st| st.bg(theme.control_hover()))
                .child(badge)
                .child(text_col)
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(row_copy)
                        .child(row_send),
                );
            body = body.child(row);
        }
    }

    div()
        .debug_selector(|| "browser-console-drawer".to_owned())
        .flex_none()
        .w_full()
        .h(px(CONSOLE_HEIGHT_PX))
        .min_h(px(CONSOLE_HEADER_HEIGHT_PX))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.stage_fill())
        .border_t_1()
        .border_color(theme.border_hairline())
        .child(header)
        .child(body)
}

#[cfg(test)]
#[path = "browser_pane_controls_tests.rs"]
mod controls_tests;
