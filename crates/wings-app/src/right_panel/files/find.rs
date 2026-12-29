//! Finding text in the previewed file, and selecting all of it (`lib/find-in-page-scope.ts`,
//! `right-rail/preview-select-all.ts`). The bar and its counter are the chat's.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AppContext, ClipboardItem, Div, Entity, Focusable, HighlightStyle, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Styled, Subscription, Window, div,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::colors;
use wings_transcript::find::{FindAction, FindActionHandler, FindState, build_find_bar_surface};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::super::{Cx, Tool, Ws, focus_handle, state};
use super::lines::Pick;
use super::preview::{Content, Shown};

/// Strength of the matches that are not the current one.
const OTHER_MATCH_OPACITY: f32 = 0.45;

/// A search of the previewed file.
pub(in super::super) struct Finding {
    pub(super) input: Entity<ComposerInput>,
    pub(super) found: Rc<FindState>,
    _events: Subscription,
}

impl Finding {
    pub(super) fn is_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.input.focus_handle(cx).is_focused(window)
    }
}

fn shown(ws: &Ws) -> Option<&Shown> {
    if !ws.shell.shows(wings_shell::narrow::Side::Right) {
        return None;
    }
    let tools = &ws.browser_pane.tools;
    let front = tools.front() == Some(Tool::Files);
    tools.files.preview.as_ref().filter(|_| front)
}

/// The field of an open search.
pub(crate) fn input(ws: &Ws) -> Option<Entity<ComposerInput>> {
    Some(shown(ws)?.find.as_ref()?.input.clone())
}

/// Whether the file's text is what the keyboard works on: it or its search has the focus, or
/// nothing has and it was clicked last.
fn is_target(ws: &Ws, window: &Window, cx: &gpui::App) -> bool {
    let Some(shown) = shown(ws).filter(|p| p.shows_source() || p.shows_rendered()) else {
        return false;
    };
    let tools = &ws.browser_pane.tools;
    let idle = window.focused(cx).is_none_or(|f| f == ws.focus);
    // The Source button is a tab stop inside the pane and keeps focus after a click.
    let pane = tools
        .focus
        .as_ref()
        .is_some_and(|f| f.contains_focused(window, cx));
    let finding = shown
        .find
        .as_ref()
        .is_some_and(|f| f.is_focused(window, cx));
    pane || finding || (idle && tools.zones.is_right_last())
}

/// Opens the search of the file in use, or selects its words when it is open. `false` leaves the
/// shortcut to the chat.
pub(crate) fn open(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    if !is_target(ws, window, cx) {
        return false;
    }
    // File Markdown is a virtual list without the transcript's text/mark registry.
    // Switch explicitly so even a match in a folded fence or link target can be revealed.
    if shown(ws).is_some_and(Shown::shows_rendered) {
        super::markdown::set_mode(ws, super::markdown::Mode::Source, cx);
    }
    if input(ws).is_none() {
        // Only one search is open at a time.
        crate::workspace::find_glue::clear(ws, None, cx);
        let input =
            cx.new(|cx| ComposerInput::new(s::KEYBINDS_ACTIONS_VIEW_FIND_IN_PAGE, true, cx));
        let events = cx.subscribe(&input, |ws, _, event, cx| {
            if let ComposerInputEvent::Changed(text) = event {
                search(ws, text, cx);
            }
        });
        let mut found = FindState::default();
        found.open();
        if let Some(shown) = state(ws).files.preview.as_mut() {
            shown.find = Some(Finding {
                input,
                found: Rc::new(found),
                _events: events,
            });
        }
    }
    if let Some(p) = shown(ws) {
        reveal(p);
    }
    if let Some(input) = input(ws) {
        input.update(cx, |input, cx| {
            input.select_all();
            cx.notify();
        });
        window.focus(&input.focus_handle(cx), cx);
    }
    cx.notify();
    true
}

/// Closes the search, returning the keyboard to the file when the search had it.
pub(crate) fn close(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let shown = state(ws).files.preview.as_mut();
    let Some(find) = shown.and_then(|p| p.find.take()) else {
        return;
    };
    if find.is_focused(window, cx) {
        let focus = focus_handle(ws, cx);
        window.focus(&focus, cx);
    }
    cx.notify();
}

fn search(ws: &mut Ws, query: &str, cx: &mut Cx<'_>) {
    let Some(shown) = state(ws).files.preview.as_mut() else {
        return;
    };
    if let Some(find) = &mut shown.find {
        Rc::make_mut(&mut find.found).set_query(query);
    }
    refresh(shown);
    reveal(shown);
    cx.notify();
}

/// Searches the text again after it was read anew.
pub(super) fn refresh(shown: &mut Shown) {
    let Some(find) = &mut shown.find else {
        return;
    };
    let found = Rc::make_mut(&mut find.found);
    match &shown.content {
        Content::Text { doc, .. } => found.recompute_lines(doc.count(), |at| {
            if doc.wraps() {
                doc.text()[doc.range(at)].to_owned()
            } else {
                doc.line(at)
            }
        }),
        _ => found.recompute_lines(0, |_| String::new()),
    }
}

pub(super) fn reveal(shown: &Shown) {
    if let (Some(find), Content::Text { doc, .. }) = (&shown.find, &shown.content)
        && let Some(hit) = find.found.matches.get(find.found.active_index)
    {
        shown
            .scroll
            .reveal(doc, hit.message_index, Some(hit.byte_start));
    }
}

/// Moves to the next or previous match in the open file search (`Cmd+G` / `Shift+Cmd+G`),
/// keeping the open scope active even after focus moves to the chat, matching Desktop's
/// capture-phase listener in `apps/desktop/src/components/find-bar.tsx`.
pub(crate) fn step(ws: &mut Ws, forward: bool, _window: &Window, cx: &mut Cx<'_>) -> bool {
    if !shown(ws).is_some_and(Shown::shows_source) || input(ws).is_none() {
        return false;
    }
    go(ws, forward, cx);
    true
}

fn go(ws: &mut Ws, forward: bool, cx: &mut Cx<'_>) {
    let Some(shown) = state(ws).files.preview.as_mut() else {
        return;
    };
    if let Some(find) = &mut shown.find {
        let found = Rc::make_mut(&mut find.found);
        let _ = if forward {
            found.next_match()
        } else {
            found.prev_match()
        };
    }
    reveal(shown);
    cx.notify();
}

/// Picks every line of the file in use.
pub(crate) fn select_all(ws: &mut Ws, window: &Window, cx: &mut Cx<'_>) -> bool {
    let typing = input(ws).is_some_and(|i| i.focus_handle(cx).is_focused(window));
    if typing || !is_target(ws, window, cx) {
        return false;
    }
    let shown = state(ws).files.preview.as_mut();
    let Some(shown) = shown else { return false };
    if let Content::Text { doc, .. } = &shown.content {
        shown.pick = Some(Pick::all(doc));
    }
    cx.notify();
    true
}

/// Copies the picked lines of the file in use.
pub(crate) fn copy(ws: &Ws, window: &Window, cx: &mut Cx<'_>) -> bool {
    let typing = input(ws).is_some_and(|i| i.focus_handle(cx).is_focused(window));
    let shown = shown(ws).filter(|_| !typing && is_target(ws, window, cx));
    let Some((shown, pick)) = shown.and_then(|p| Some((p, p.pick?))) else {
        return false;
    };
    let Content::Text { doc, .. } = &shown.content else {
        return false;
    };
    let text = if shown.shows_rendered() {
        let Some(text) = shown
            .markdown
            .as_ref()
            .and_then(super::markdown::Cached::copy_text)
        else {
            return true;
        };
        text
    } else {
        pick.text(doc).to_owned()
    };
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    true
}

/// Matches overlapping a window of (logical line, byte) positions.
pub(super) fn marks(
    found: &FindState,
    span: Range<(usize, usize)>,
    theme: &Theme,
) -> Vec<(usize, Range<usize>, HighlightStyle)> {
    let back = theme.token_color("ui-selection-background", colors::UI_SELECTION_BACKGROUND);
    let from = found
        .matches
        .partition_point(|m| (m.message_index, m.byte_end) <= span.start);
    let here = found.matches.iter().enumerate().skip(from);
    here.take_while(|(_, m)| (m.message_index, m.byte_start) < span.end)
        .map(|(n, m)| {
            let now = n == found.active_index;
            let back = if now {
                back
            } else {
                back.opacity(OTHER_MATCH_OPACITY)
            };
            let look = HighlightStyle {
                background_color: Some(back),
                ..HighlightStyle::default()
            };
            (m.message_index, m.byte_start..m.byte_end, look)
        })
        .collect()
}

/// Next and Previous Match (Cmd+G or Ctrl+G, with Shift for the previous one).
pub(crate) fn try_key(ws: &mut Ws, event: &KeyDownEvent, window: &Window, cx: &mut Cx<'_>) -> bool {
    let m = event.keystroke.modifiers;
    let main = if cfg!(target_os = "macos") {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    };
    let next = main && !m.alt && !m.function && event.keystroke.key.eq_ignore_ascii_case("g");
    let ran = next && step(ws, !m.shift, window, cx);
    if ran {
        cx.stop_propagation();
    }
    ran
}

fn on_key(ws: &mut Ws, event: &KeyDownEvent, window: &mut Window, cx: &mut Cx<'_>) {
    let (key, m) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
    let composing = input(ws).is_some_and(|i| i.read(cx).marked_range().is_some());
    if !composing && try_key(ws, event, window, cx) {
        return;
    }
    if composing || m.platform || m.control || m.alt || m.function {
        return;
    }
    match key {
        "enter" => go(ws, !m.shift, cx),
        "escape" if !m.shift => close(ws, window, cx),
        _ => return,
    }
    cx.stop_propagation();
}

/// The search bar above the text.
pub(super) fn render(shown: &Shown, theme: &Theme, cx: &Cx<'_>) -> Option<Div> {
    let find = shown.find.as_ref().filter(|_| shown.shows_source())?;
    let weak = cx.weak_entity();
    let act: FindActionHandler = Rc::new(move |action, window, cx| {
        let _ = weak.update(cx, |ws, cx| match action {
            FindAction::Prev => go(ws, false, cx),
            FindAction::Next => go(ws, true, cx),
            FindAction::Clear => {
                if let Some(inp) = input(ws) {
                    inp.update(cx, |i, cx| i.clear(cx));
                    window.focus(&inp.focus_handle(cx), cx);
                }
                search(ws, "", cx);
            }
            FindAction::Close => close(ws, window, cx),
        });
    });
    let input = find.input.clone().into_any_element();
    let bar = build_find_bar_surface(&find.found, input, theme, &act);
    let row = div()
        .debug_selector(|| "file-find".to_owned())
        .flex_none()
        .w_full()
        .flex()
        .justify_end()
        .px(px(8.0))
        .py(px(6.0))
        .capture_key_down(cx.listener(on_key));
    Some(row.child(bar))
}
