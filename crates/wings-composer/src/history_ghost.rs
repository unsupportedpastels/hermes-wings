//! Inline composer history auto-suggest (`HistoryGhost`) mirroring Hermes Desktop `28e866ada7`
//! `apps/desktop/src/app/chat/composer/history-ghost.tsx` and `prompt-history.ts`.
//!
//! Typing the start of a previously sent prompt shows the remaining suffix of the newest
//! matching line as dimmed ghost text (`text-muted-foreground/70`, clipped at the editor edge).
//! Unmodified `ArrowRight` or `End` outside IME composition accepts the painted suffix as a
//! standalone undoable edit and emits [`crate::input::ComposerInputEvent::Changed`].

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use gpui::{
    App, BorderStyle, Bounds, Context, Div, Entity, Focusable, Hsla, InteractiveElement, Keystroke,
    ParentElement, Pixels, SharedString, Stateful, Styled, TextAlign, TextRun, Window, div, point,
    quad, size,
};

pub use crate::history_redact::has_credential_shape;
use crate::input::{ComposerInput, paste_text};
use crate::input_element::PrepaintState;
use crate::input_keys::is_history_ghost_accept_key;
use crate::model::{ComposerMenu, ComposerState};
use crate::refs::chip_spans;
use crate::suggestion_hint::{
    SUGGESTION_HINT_GAP_PX, SUGGESTION_KEYCAP_LABEL, SUGGESTION_KEYCAP_TEXT_PX,
};

/// Element slot identifier matching `data-slot="composer-history-ghost"` (`history-ghost.tsx:289`).
pub const HISTORY_GHOST_SLOT: &str = "composer-history-ghost";
/// Alpha multiplier applied to `theme.text_muted()` (`text-muted-foreground/70`, `history-ghost.tsx:294`).
pub const HISTORY_GHOST_OPACITY: f32 = 0.70;
/// Minimum horizontal pixels remaining on the caret line for the ghost suffix to paint and accept.
pub const HISTORY_GHOST_MIN_REMAINING_PX: f32 = 1.0;
/// Minimum interval (ms) between `prompt.history.list` refreshes per scope (`prompt-history.ts:21`).
pub const PROMPT_HISTORY_REFRESH_MS: u64 = 60_000;
/// Maximum deduplicated prompt-history entries retained per scope (`prompt-history.ts:22`).
pub const PROMPT_HISTORY_MAX_ENTRIES: usize = 1_000;

/// Returns `theme.text_muted().opacity(0.70)` matching Tailwind `text-muted-foreground/70`
/// (`COLOR_MUTED_FOREGROUND` = `DT_MUTED_FOREGROUND` = `PORTAL_TEXT_TERTIARY`).
pub fn history_ghost_color(theme: &Theme) -> Hsla {
    theme.text_muted().opacity(HISTORY_GHOST_OPACITY)
}

/// Returns `true` when `HistoryGhost` must be disabled (`composer/index.tsx:165-167`).
pub const fn history_ghost_disabled(input_disabled: bool, autopredict: bool) -> bool {
    input_disabled || !autopredict
}

/// Returns `true` for unmodified `ArrowRight` or `End` (`history-ghost.tsx:130-139`).
#[cfg(test)]
fn is_accept_key(ks: &Keystroke) -> bool {
    is_history_ghost_accept_key(ks)
}

/// Minimum height/width (px) for the inline history-ghost `Tab` badge (matches `controls::keycap`).
const GHOST_TAB_MIN_W_PX: f32 = 18.0;
const GHOST_TAB_HEIGHT_PX: f32 = 18.0;
const GHOST_TAB_PAD_X_PX: f32 = 4.0;

/// Returns `true` when the ghost suffix and a trailing `Tab` hint badge fit on the caret's line
/// without overflowing `viewport_width` (`ghost_x` is relative to the editor's left edge).
pub fn ghost_tab_hint_fits(
    ghost_x: Pixels,
    suffix_width: Pixels,
    badge_width: Pixels,
    viewport_width: Pixels,
) -> bool {
    let (gx, sw, bw, vw) = (
        design(ghost_x),
        design(suffix_width),
        design(badge_width),
        design(viewport_width),
    );
    gx.is_finite()
        && sw.is_finite()
        && bw.is_finite()
        && vw.is_finite()
        && gx >= 0.0
        && sw >= 0.0
        && bw > 0.0
        && gx + sw + SUGGESTION_HINT_GAP_PX + bw <= vw
}

/// Returns `true` when the ghost suffix can start visibly on the caret's current line without
/// non-finite layout inputs or zero remaining width (`history-ghost.tsx:266-277`).
pub fn ghost_fits_on_caret_line(caret_x: Pixels, viewport_width: Pixels) -> bool {
    let cx = design(caret_x);
    let vw = design(viewport_width);
    cx.is_finite() && vw.is_finite() && cx >= 0.0 && vw - cx >= HISTORY_GHOST_MIN_REMAINING_PX
}

/// Derives trimmed, non-empty user prompts newest-first from chronological `(is_user, text)`
/// messages, mirroring `deriveUserHistory` (`store/composer-input-history.ts:52-70`).
pub fn derive_user_history<'a>(
    messages: impl DoubleEndedIterator<Item = (bool, &'a str)>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (is_user, text) in messages.rev() {
        if !is_user {
            continue;
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Combines this session's user history (credential-filtered, newest first) ahead of shared
/// prompt-history entries, mirroring `useHistorySuggestion::candidates` (`history-ghost.tsx:101-115`).
pub fn merge_history_candidates<S1: AsRef<str>, S2: AsRef<str>>(
    session_user_history: &[S1],
    shared_entries: &[S2],
) -> Vec<String> {
    let mut out = Vec::with_capacity(session_user_history.len() + shared_entries.len());
    for entry in session_user_history {
        let text = entry.as_ref();
        if !has_credential_shape(text) {
            out.push(text.to_owned());
        }
    }
    for entry in shared_entries {
        let text = entry.as_ref();
        if !has_credential_shape(text) {
            out.push(text.to_owned());
        }
    }
    out
}

/// Matches the draft's last line (when non-blank) against every line of every entry (newest
/// entry first, newest line first), checking [`has_credential_shape`] lazily on each matching
/// entry as a whole so non-matching entries are skipped and credentials are never returned
/// (`prompt-history.ts:248-267`).
pub fn suggest_from_history<'a, S: AsRef<str>>(draft: &str, entries: &'a [S]) -> Option<&'a str> {
    let line = draft.rsplit('\n').next().unwrap_or("");
    if line.trim().is_empty() {
        return None;
    }
    for entry in entries {
        let text = entry.as_ref();
        for candidate in text.split('\n').rev() {
            if let Some(suffix) = candidate.strip_prefix(line)
                && !suffix.is_empty()
            {
                if has_credential_shape(text) {
                    break;
                }
                return Some(suffix);
            }
        }
    }
    None
}

/// Computes the ghost suffix for a plain-text draft when focused, without inline chips
/// (`[data-ref-text]`), outside IME composition, and with a collapsed caret at the very end
/// (`history-ghost.tsx:65-73`).
pub fn ghost_for<'a, S: AsRef<str>>(
    draft: &str,
    selection: Range<usize>,
    focused: bool,
    composing: bool,
    entries: &'a [S],
) -> Option<&'a str> {
    if !focused || composing || !selection.is_empty() || selection.end != draft.len() {
        return None;
    }
    if !chip_spans(draft).is_empty() {
        return None;
    }
    suggest_from_history(draft, entries)
}

/// Stateless renderer handle for static `HistoryGhost` spans (`data-slot="composer-history-ghost"`).
pub struct HistoryGhost;

impl HistoryGhost {
    /// Builds the dimmed, non-wrapping suffix span for a static (non-interactive) draft line.
    pub fn render_suffix(suffix: &str, theme: &Theme) -> Stateful<Div> {
        div()
            .id(HISTORY_GHOST_SLOT)
            .debug_selector(|| HISTORY_GHOST_SLOT.to_owned())
            .whitespace_nowrap()
            .overflow_hidden()
            .text_color(history_ghost_color(theme))
            .child(suffix.to_owned())
    }
}

/// Per-input history-ghost state stored inside [`ComposerInput`].
///
/// Tracks `painted` separately from `entries` so `ArrowRight` / `End` only accepts a suffix the
/// user could actually see on the caret's line (`history-ghost.tsx:154-155`, `207-211`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryGhostState {
    enabled: bool,
    entries: Arc<[String]>,
    painted: Option<String>,
    tab_hint_painted: bool,
}

impl HistoryGhostState {
    /// Creates a new state with `enabled` (defaults to `false` so auxiliary single-line/masked
    /// inputs never suggest until opted in by the composer host).
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Returns `true` when ghost suggestions are enabled for this input.
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Returns the candidate entries (newest first).
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Returns the suffix painted on the most recent frame, if any.
    pub fn painted(&self) -> Option<&str> {
        self.painted.as_deref()
    }

    /// Updates `enabled`; returns `true` when the flag changed (and clears `painted` when off).
    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.enabled == enabled {
            return false;
        }
        self.enabled = enabled;
        if !enabled {
            self.clear_painted();
        }
        true
    }

    /// Replaces the candidate entries; returns `true` when changed (clearing `painted`).
    pub fn set_entries(&mut self, entries: Vec<String>) -> bool {
        self.set_shared_entries(Arc::from(entries))
    }

    /// Replaces the candidate entries using a shared slice (`O(1)` when `Arc::ptr_eq`).
    pub fn set_shared_entries(&mut self, entries: Arc<[String]>) -> bool {
        if Arc::ptr_eq(&self.entries, &entries) || *self.entries == *entries {
            return false;
        }
        self.entries = entries;
        self.clear_painted();
        true
    }

    /// Clears all entries and any painted suffix (e.g. on disconnect or backend switch).
    #[cfg(test)]
    fn clear(&mut self) -> bool {
        let had = !self.entries.is_empty() || self.painted.is_some();
        self.entries = Arc::from([]);
        self.clear_painted();
        had
    }

    /// Removes `text` (trimmed) from `entries` when the owner refuses/fails to keep a prompt.
    #[cfg(test)]
    fn forget(&mut self, text: &str) -> bool {
        let t = text.trim();
        if t.is_empty() || !self.entries.iter().any(|e| e == t) {
            return false;
        }
        let next: Vec<_> = self.entries.iter().filter(|e| *e != t).cloned().collect();
        self.entries = Arc::from(next);
        self.clear_painted();
        true
    }

    /// Records the suffix actually painted during the current frame (or `None` when hidden).
    pub fn set_painted(&mut self, suffix: Option<String>) {
        self.set_painted_with_hint(suffix, false);
    }

    /// Records the painted suffix and whether its trailing `Tab` hint badge fit on the line.
    pub fn set_painted_with_hint(&mut self, suffix: Option<String>, tab_hint_painted: bool) {
        self.tab_hint_painted = suffix.is_some() && tab_hint_painted;
        self.painted = suffix;
    }

    /// Returns `true` when the trailing `Tab` hint badge fit and was painted on the last frame.
    pub const fn tab_hint_painted(&self) -> bool {
        self.tab_hint_painted
    }

    /// Clears the recorded painted suffix immediately.
    pub fn clear_painted(&mut self) {
        self.painted = None;
        self.tab_hint_painted = false;
    }

    /// Returns the active suffix for a live multiline unmasked draft, if eligible.
    pub fn active_suffix(
        &self,
        draft: &str,
        selection: Range<usize>,
        focused: bool,
        composing: bool,
    ) -> Option<&str> {
        if !self.enabled {
            return None;
        }
        ghost_for(draft, selection, focused, composing, &self.entries)
    }

    /// Re-derives the live suffix and returns it only when it matches the painted suffix
    /// (`history-ghost.tsx:207-211`).
    pub fn take_acceptable(
        &mut self,
        draft: &str,
        selection: Range<usize>,
        focused: bool,
        composing: bool,
    ) -> Option<String> {
        let current = self.active_suffix(draft, selection, focused, composing)?;
        if self.painted.as_deref() != Some(current) {
            return None;
        }
        let owned = current.to_owned();
        self.clear_painted();
        Some(owned)
    }
}

/// Computes the canonical scope key `"{owner}|{profile}"` (`prompt-history.ts:62-64`).
pub fn prompt_history_scope_key(owner: Option<&str>, profile: Option<&str>) -> String {
    format!("{}|{}", owner.unwrap_or(""), profile.unwrap_or(""))
}

fn dedupe_capped(entries: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in entries {
        if out.len() >= PROMPT_HISTORY_MAX_ENTRIES {
            break;
        }
        if seen.insert(entry.clone()) {
            out.push(entry);
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ScopeCache {
    entries: Vec<String>,
    loaded_at_ms: Option<u64>,
    pending_token: Option<u64>,
    sent_during_read: Vec<String>,
}

/// Socket-scoped, pure-Rust cache mirroring `apps/desktop/src/app/chat/composer/prompt-history.ts`.
///
/// Transport-free: the host drives `prompt.history.list` / `prompt.history.add` RPCs and feeds
/// results back via [`Self::begin_load`], [`Self::finish_load`], [`Self::remember`], and
/// [`Self::settle`]. Switching or clearing the socket discards the prior socket's entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptHistoryCache {
    socket_id: Option<u64>,
    scopes: HashMap<String, ScopeCache>,
    next_token: u64,
    forget_epoch: u64,
}

impl PromptHistoryCache {
    /// Creates an empty cache with no active socket.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the active socket identity, if connected.
    pub const fn socket_id(&self) -> Option<u64> {
        self.socket_id
    }

    /// Monotonically incremented each time [`Self::settle`] forgets a refused/failed prompt.
    pub const fn forget_epoch(&self) -> u64 {
        self.forget_epoch
    }

    /// Switches the active socket (pass `None` on disconnect). Discards prior socket entries and
    /// returns `true` when the identity changed.
    pub fn set_socket(&mut self, socket_id: Option<u64>) -> bool {
        if self.socket_id == socket_id {
            return false;
        }
        self.socket_id = socket_id;
        self.scopes.clear();
        true
    }

    /// Clears all cached scopes without changing the socket identity.
    pub fn reset(&mut self) {
        self.scopes.clear();
    }

    /// Returns the cached shared entries (newest first) for `(owner, profile)` on the active socket.
    pub fn entries(&self, owner: Option<&str>, profile: Option<&str>) -> &[String] {
        if self.socket_id.is_none() {
            return &[];
        }
        let key = prompt_history_scope_key(owner, profile);
        self.scopes
            .get(&key)
            .map_or(&[], |scope| scope.entries.as_slice())
    }

    /// Starts a `prompt.history.list` read when connected, not already pending, and stale
    /// (`>= PROMPT_HISTORY_REFRESH_MS` since last completion). Returns the read token to pass to
    /// [`Self::finish_load`] or [`Self::fail_load`].
    pub fn begin_load(
        &mut self,
        owner: Option<&str>,
        profile: Option<&str>,
        now_ms: u64,
    ) -> Option<u64> {
        self.socket_id?;
        let key = prompt_history_scope_key(owner, profile);
        let scope = self.scopes.entry(key).or_default();
        if scope.pending_token.is_some() {
            return None;
        }
        if let Some(loaded) = scope.loaded_at_ms
            && now_ms.saturating_sub(loaded) < PROMPT_HISTORY_REFRESH_MS
        {
            return None;
        }
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        scope.pending_token = Some(token);
        scope.sent_during_read.clear();
        Some(token)
    }

    /// Commits a fetched `prompt.history.list` snapshot if `token` still matches the active read,
    /// prepending prompts sent while the read was in flight and deduplicating up to
    /// [`PROMPT_HISTORY_MAX_ENTRIES`].
    pub fn finish_load(
        &mut self,
        token: u64,
        fetched: impl IntoIterator<Item = String>,
        now_ms: u64,
    ) -> bool {
        let Some(scope) = self
            .scopes
            .values_mut()
            .find(|s| s.pending_token == Some(token))
        else {
            return false;
        };
        let sent = std::mem::take(&mut scope.sent_during_read);
        scope.entries = dedupe_capped(sent.into_iter().chain(fetched));
        scope.loaded_at_ms = Some(now_ms);
        scope.pending_token = None;
        true
    }

    /// Marks an in-flight read failed, preserving existing entries and updating the refresh clock.
    pub fn fail_load(&mut self, token: u64, now_ms: u64) -> bool {
        let Some(scope) = self
            .scopes
            .values_mut()
            .find(|s| s.pending_token == Some(token))
        else {
            return false;
        };
        scope.pending_token = None;
        scope.sent_during_read.clear();
        scope.loaded_at_ms = Some(now_ms);
        true
    }

    /// Optimistically caches a non-empty, non-credential sent prompt on the active socket and
    /// returns the trimmed text to submit to `prompt.history.add` (or `None` when blank).
    pub fn remember(
        &mut self,
        owner: Option<&str>,
        profile: Option<&str>,
        text: &str,
    ) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let owned = trimmed.to_owned();
        if self.socket_id.is_some() && !has_credential_shape(&owned) {
            let key = prompt_history_scope_key(owner, profile);
            let scope = self.scopes.entry(key).or_default();
            let prev = std::mem::take(&mut scope.entries);
            scope.entries = dedupe_capped(std::iter::once(owned.clone()).chain(prev));
            if scope.pending_token.is_some() {
                scope.sent_during_read.insert(0, owned.clone());
            }
        }
        Some(owned)
    }

    /// Settles a `prompt.history.add` result. When `kept` is `false` (refused, timed out, or
    /// failed), removes `text` from the scope's cache and in-flight send buffer and increments
    /// [`Self::forget_epoch`].
    pub fn settle(
        &mut self,
        owner: Option<&str>,
        profile: Option<&str>,
        text: &str,
        kept: bool,
    ) -> bool {
        if kept || self.socket_id.is_none() {
            return false;
        }
        let key = prompt_history_scope_key(owner, profile);
        let Some(scope) = self.scopes.get_mut(&key) else {
            return false;
        };
        let before = scope.entries.len() + scope.sent_during_read.len();
        scope.entries.retain(|e| e != text);
        scope.sent_during_read.retain(|e| e != text);
        let removed = scope.entries.len() + scope.sent_during_read.len() != before;
        if removed {
            self.forget_epoch = self.forget_epoch.wrapping_add(1);
        }
        removed
    }
}

impl ComposerState {
    /// Returns the active history-ghost suffix for the static composer snapshot, if any.
    pub fn active_history_ghost(&self) -> Option<&str> {
        if self.history_ghost_disabled
            || self.dragging
            || self.open_menu != ComposerMenu::None
            || (self.completion_open && !self.completion_items.is_empty())
        {
            return None;
        }
        let len = self.text.len();
        ghost_for(
            &self.text,
            len..len,
            self.focused,
            false,
            &self.history_entries,
        )
    }
}

impl ComposerInput {
    /// Updates both enabled state and candidate entries with at most one notification.
    pub fn set_history_ghost(
        &mut self,
        enabled: bool,
        entries: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.set_history_ghost_shared(enabled, Arc::from(entries), cx);
    }

    /// Updates enabled state and shared candidate entries with at most one notification.
    pub fn set_history_ghost_shared(
        &mut self,
        enabled: bool,
        entries: Arc<[String]>,
        cx: &mut Context<Self>,
    ) {
        let next = enabled && !self.single_line && !self.masked;
        let prev_painted = self.history_ghost.painted().map(str::to_owned);
        let prev_hint = self.history_ghost.tab_hint_painted();
        let changed =
            self.history_ghost.set_enabled(next) | self.history_ghost.set_shared_entries(entries);
        // Keep the painted suffix when a background history refresh leaves the matched text
        // unchanged so a plain Tab pressed before the next frame still accepts it.
        if next
            && !self.completion_open
            && let Some(prev) = prev_painted
            && self.history_ghost.active_suffix(
                &self.draft.state.text,
                self.draft.selection(),
                true,
                self.draft.mark.is_some(),
            ) == Some(prev.as_str())
        {
            self.history_ghost
                .set_painted_with_hint(Some(prev), prev_hint);
        }
        if changed {
            cx.notify();
        }
    }

    /// Returns the history-ghost suffix painted on the most recent frame, if any.
    pub fn history_ghost_suffix(&self) -> Option<&str> {
        self.history_ghost.painted()
    }
}

/// Attempts to accept the painted history-ghost suffix on unmodified `ArrowRight`, `End`, or `Tab`.
pub(crate) fn try_accept_history_ghost(
    input: &mut ComposerInput,
    ks: &Keystroke,
    window: &mut Window,
    cx: &mut Context<ComposerInput>,
) -> bool {
    if input.single_line
        || input.masked
        || input.completion_open
        || !is_history_ghost_accept_key(ks)
    {
        return false;
    }
    if !input.focus_handle(cx).is_focused(window) {
        return false;
    }
    let Some(suffix) = input.history_ghost.take_acceptable(
        &input.draft.state.text,
        input.draft.selection(),
        true,
        input.draft.mark.is_some(),
    ) else {
        return false;
    };
    window.prevent_default();
    let changed = paste_text(&mut input.draft, &suffix, input.single_line);
    input.finish_edit(changed, window, cx);
    cx.stop_propagation();
    true
}

/// Paints the active history-ghost suffix (and a trailing `Tab` hint badge when it fits) right
/// after the caret inside the editor's content mask, returning `(painted_suffix, tab_hint_drawn)`.
///
/// Intentional divergence from Hermes Desktop (which paints no `Tab` badge for the history ghost):
/// the badge mirrors [`crate::suggestion_hint`] to advertise `Tab` acceptance when space allows.
pub(crate) fn paint(
    entity: &Entity<ComposerInput>,
    focused: bool,
    prepaint: &PrepaintState,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> (Option<String>, bool) {
    if !focused {
        return (None, false);
    }
    let Some(suffix) = ({
        let input = entity.read(cx);
        if input.single_line
            || input.masked
            || input.completion_open
            || input.draft.state.text != prepaint.layout.text.as_ref()
        {
            None
        } else {
            input
                .history_ghost
                .active_suffix(
                    &prepaint.layout.text,
                    prepaint.selection.clone(),
                    true,
                    input.draft.mark.is_some(),
                )
                .map(str::to_owned)
        }
    }) else {
        return (None, false);
    };
    let layout = &prepaint.layout;
    let caret_x = layout.x_for_offset(prepaint.caret_row, prepaint.caret_offset);
    if !ghost_fits_on_caret_line(caret_x, bounds.size.width) {
        return (None, false);
    }
    let run = TextRun {
        len: suffix.len(),
        font: window.text_style().font(),
        color: history_ghost_color(&layout.theme),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(
        SharedString::from(suffix.clone()),
        layout.font_size,
        &[run],
        None,
    );
    let ghost_rel_x = caret_x - prepaint.scroll_x;
    let row_top = bounds.top() + layout.line_height * prepaint.caret_row;
    let metrics = crate::caret_blink::caret_font_metrics(layout, window);
    let dy = crate::caret_blink::text_baseline_shift_for_metrics(
        row_top,
        layout.line_height,
        shaped.ascent,
        shaped.descent,
        metrics,
        window.scale_factor(),
    );
    let origin = point(bounds.left() + ghost_rel_x, row_top + dy);
    let _ = shaped.paint(
        origin,
        layout.line_height,
        TextAlign::Left,
        None,
        window,
        cx,
    );
    let hint_drawn = paint_tab_hint(
        &layout.theme,
        ghost_rel_x,
        shaped.width,
        (row_top, layout.line_height),
        bounds,
        (window, cx),
    );
    (Some(suffix), hint_drawn)
}

fn paint_tab_hint(
    theme: &Theme,
    ghost_rel_x: Pixels,
    suffix_width: Pixels,
    (line_y, line_height): (Pixels, Pixels),
    bounds: Bounds<Pixels>,
    (window, cx): (&mut Window, &mut App),
) -> bool {
    let mut font = window.text_style().font();
    font.family = wings_ui::faces::signal();
    font.weight = Theme::weight_regular();
    let font_size = px(SUGGESTION_KEYCAP_TEXT_PX);
    let run = TextRun {
        len: SUGGESTION_KEYCAP_LABEL.len(),
        font,
        color: theme.text_primary().opacity(0.38),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let label = window.text_system().shape_line(
        SharedString::new_static(SUGGESTION_KEYCAP_LABEL),
        font_size,
        &[run],
        None,
    );
    let badge_w = px(design(label.width) + 2.0 * GHOST_TAB_PAD_X_PX).max(px(GHOST_TAB_MIN_W_PX));
    if !ghost_tab_hint_fits(ghost_rel_x, suffix_width, badge_w, bounds.size.width) {
        return false;
    }
    let badge_h = px(GHOST_TAB_HEIGHT_PX).min(line_height);
    let badge_x = bounds.left() + ghost_rel_x + suffix_width + px(SUGGESTION_HINT_GAP_PX);
    let badge_y = line_y + (line_height - badge_h) / 2.0;
    window.paint_quad(quad(
        Bounds::new(point(badge_x, badge_y), size(badge_w, badge_h)),
        px(radius::PORTAL_RADIUS_CONTROL),
        theme.keycap_fill().opacity(0.75),
        px(1.0),
        theme.border_hairline().opacity(0.80),
        BorderStyle::default(),
    ));
    let text_x = badge_x + (badge_w - label.width) / 2.0;
    let text_y = badge_y + (badge_h - font_size) / 2.0;
    let _ = label.paint(
        point(text_x, text_y),
        font_size,
        TextAlign::Left,
        None,
        window,
        cx,
    );
    true
}

/// Appends the static `HistoryGhost` suffix span to `row` when `is_last` and active.
pub(crate) fn append_static_ghost(
    row: Div,
    is_last: bool,
    state: &ComposerState,
    theme: &Theme,
) -> Div {
    match is_last.then(|| state.active_history_ghost()).flatten() {
        Some(suffix) => row.child(HistoryGhost::render_suffix(suffix, theme)),
        None => row,
    }
}

#[cfg(test)]
#[path = "history_ghost_tests.rs"]
mod tests;
