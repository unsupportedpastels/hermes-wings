//! Shared text-selection routing and lazy per-visible-line syntax color caching for
//! virtualized right-panel code views (Review diff and Artifact source).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, ClipboardItem, WeakEntity, Window};
use wings_shell::model::NavDestination;
use wings_shell::narrow::Side;
use wings_transcript::file_colors::{CodeColors, HighlightSpan};
use wings_transcript::model::TranscriptAction;
use wings_ui::Theme;

use super::{Cx, Tool, Ws, focus_handle};

/// Upper bound on cached per-line token spans per document so huge diffs never grow unboundedly.
const MAX_CACHED_LINES: usize = 512;

/// Lazy, bounded, theme-independent per-line syntax token cache.
///
/// Only lines requested during rendering (the visible viewport plus the single widest line
/// measured by `uniform_list`) are tokenized. Re-renders, selection changes, and theme flips
/// reuse cached token spans without re-scanning.
#[derive(Default)]
pub(super) struct LazyLineColors {
    tag: Option<Box<str>>,
    cache: RefCell<HashMap<usize, CodeColors>>,
    colored: Cell<usize>,
}

impl LazyLineColors {
    /// Creates a cache for a language tag or file extension. Unknown tags stay uncolored.
    pub(super) fn new(tag: Option<&str>) -> Self {
        let tag = tag
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_ascii_lowercase)
            .filter(|t| CodeColors::supports(t))
            .map(String::into_boxed_str);
        Self {
            tag,
            cache: RefCell::new(HashMap::new()),
            colored: Cell::new(0),
        }
    }

    /// Creates a cache keyed by the file extension of `path`.
    pub(super) fn for_path(path: &str) -> Self {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = name.rsplit_once('.').map(|(_, ext)| ext);
        Self::new(ext)
    }

    /// Whether the configured language has syntax highlighting.
    pub(super) const fn is_colored(&self) -> bool {
        self.tag.is_some()
    }

    /// Returns syntax highlight spans for `line` at `idx`, tokenizing on first visit only.
    pub(super) fn spans_for(&self, idx: usize, line: &str, theme: &Theme) -> Vec<HighlightSpan> {
        let Some(tag) = self.tag.as_deref() else {
            return Vec::new();
        };
        if line.is_empty() {
            return Vec::new();
        }
        if let Some(cached) = self.cache.borrow().get(&idx) {
            return cached.within(0..line.len(), theme);
        }
        let Some(scanned) = CodeColors::scan(line, tag) else {
            return Vec::new();
        };
        self.colored.set(self.colored.get() + 1);
        let spans = scanned.within(0..line.len(), theme);
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= MAX_CACHED_LINES {
            cache.clear();
        }
        cache.insert(idx, scanned);
        spans
    }

    /// Drops cached token spans when the backing document lines change.
    pub(super) fn clear(&self) {
        self.cache.borrow_mut().clear();
    }

    #[cfg(test)]
    pub(super) fn colored_count(&self) -> usize {
        self.colored.get()
    }
}

/// Whether `tool`'s virtualized text surface currently owns copy/select-all shortcuts:
/// visible, in front, no blocking overlay or editable commit field focused, and either
/// panel-focused or the last-clicked zone while window focus sits on the root.
pub(super) fn is_target(ws: &Ws, tool: Tool, window: &Window, cx: &App) -> bool {
    if ws.shell.active_nav != NavDestination::Chats
        || ws.show_connect()
        || !ws.shell.shows(Side::Right)
        || crate::menu_gate::any_blocking_surface(ws, window, cx)
    {
        return false;
    }
    let tools = &ws.browser_pane.tools;
    if tools.front() != Some(tool) {
        return false;
    }
    if tool == Tool::Review && tools.review.is_ship_focused(window, cx) {
        return false;
    }
    let idle = window.focused(cx).is_none_or(|f| f == ws.focus);
    let pane = tools
        .focus
        .as_ref()
        .is_some_and(|f| f.contains_focused(window, cx));
    pane || (idle && tools.zones.is_right_last())
}

/// Action callback type accepted by `wings_transcript::selection_panel::host`.
pub(super) type PanelActionHandler = Rc<dyn Fn(TranscriptAction, &mut Window, &mut App)>;

/// Builds a transcript-selection action handler for a right-panel text surface.
pub(super) fn action_handler(
    weak: WeakEntity<Ws>,
    read_selected: fn(&Ws) -> String,
) -> PanelActionHandler {
    Rc::new(move |action, window, cx| match action {
        TranscriptAction::FocusTranscript => {
            let _ = weak.update(cx, |ws, cx| {
                let handle = focus_handle(ws, cx);
                window.focus(&handle, cx);
            });
        }
        TranscriptAction::CopySelection(fallback) => {
            let text = weak
                .read_with(cx, |ws, _| read_selected(ws))
                .ok()
                .filter(|t| !t.is_empty())
                .unwrap_or(fallback);
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        _ => {}
    })
}

/// Copies the active right-panel text selection when eligible; returns `true` if handled.
pub(crate) fn copy(ws: &Ws, window: &Window, cx: &mut Cx<'_>) -> bool {
    let text = if is_target(ws, Tool::Review, window, cx) {
        ws.browser_pane.tools.review.selected_text()
    } else if is_target(ws, Tool::Artifact, window, cx) {
        super::artifacts::selected_text(ws)
    } else {
        return false;
    };
    if text.is_empty() {
        return false;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    true
}

/// Selects all lines in the active right-panel text surface when eligible.
pub(crate) fn select_all(ws: &mut Ws, window: &Window, cx: &mut Cx<'_>) -> bool {
    let (changed, has) = if is_target(ws, Tool::Review, window, cx) {
        super::state(ws).review.select_all_text()
    } else if is_target(ws, Tool::Artifact, window, cx) {
        super::artifacts::select_all_text(ws)
    } else {
        return false;
    };
    if changed {
        cx.notify();
    }
    changed || has
}

/// Dismisses the active right-panel text selection context menu or selection when visible.
pub(crate) fn dismiss(ws: &Ws) -> bool {
    if ws.shell.active_nav != NavDestination::Chats
        || ws.show_connect()
        || !ws.shell.shows(Side::Right)
    {
        return false;
    }
    match ws.browser_pane.tools.front() {
        Some(Tool::Review) => ws.browser_pane.tools.review.dismiss_selection(),
        Some(Tool::Artifact) => ws.browser_pane.tools.artifacts.dismiss_selection(),
        _ => false,
    }
}
