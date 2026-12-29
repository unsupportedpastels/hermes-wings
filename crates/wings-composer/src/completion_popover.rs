//! `/` and `@` trigger detection, filtering, keyboard navigation, and deferred popover rendering.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::accesskit::Role;
use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, IntoElement, KeyDownEvent, Keystroke,
    MouseButton, ParentElement, Stateful, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{menu_row_base, menu_surface};
use wings_ui::theme::FONT_MONO;

use crate::emoji::{self, EmojiIndex};
use crate::menus::model_picker::stop_mouse_down;
use crate::menus::{MenuAnchor, wrap_deferred_popover};
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::view::COMPOSER_MAX_WIDTH_PX;

/// Maximum number of completion candidates surfaced at once.
pub const MAX_COMPLETION_ITEMS: usize = 100;
/// Width of the floating completion popover (`20rem` / `320px`).
pub const COMPLETION_POPOVER_WIDTH_PX: f32 = 320.0;
/// Maximum scrollable list height inside the completion popover (`280px`).
pub const COMPLETION_LIST_MAX_HEIGHT_PX: f32 = 280.0;
/// Vertical gap between the popover bottom edge and the composer anchor (`6px`).
const COMPLETION_POPOVER_GAP_PX: f32 = 6.0;
/// Minimum height of each completion row (`30px`).
/// Desktop sets none: a 20px line and 4px above and below (`trigger-popover.tsx:50`).
const COMPLETION_ROW_MIN_HEIGHT_PX: f32 = 28.0;

/// Semantic category for a `/` or `@` completion candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    Command,
    Skill,
    Ref,
    File,
    Folder,
    Agent,
    Session,
    Emoji,
}

/// Single `/` or `@` completion entry displayed inside the composer trigger popover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub trigger: char,
    pub insert: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: CompletionKind,
}

/// The gateway's part of the completion list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionAnswers {
    /// The chat they belong to.
    pub view: u64,
    /// The current text is still being looked up.
    pub waiting: bool,
    /// Its request was sent; before that, the pause in typing is waited for.
    pub sent: bool,
    /// The message `slash_catalog` answers.
    pub slash: Option<String>,
    /// The text after `@` that was looked up, and what was found.
    pub at: Option<(String, Vec<CompletionItem>)>,
    pub emoji: EmojiNames,
}

/// Emoji by name follows the gateway's reactions setting, which is off by default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum EmojiNames {
    #[default]
    Off,
    Loading,
    Ready(Arc<EmojiIndex>),
}

/// Active `/` or `@` token immediately preceding the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveTrigger<'a> {
    pub trigger: char,
    pub range: Range<usize>,
    pub query: &'a str,
}

/// Detects an active `/` or `@` trigger token ending at `caret` (byte offset).
///
/// Only triggers at the start of input, after a newline, or after whitespace — never
/// mid-word (such as `foo@bar`) or inside URLs/paths (such as `https://a/b` or `/usr/local`).
pub fn detect_trigger(text: &str, caret: usize) -> Option<ActiveTrigger<'_>> {
    let caret = text.floor_char_boundary(caret.min(text.len()));
    let before = &text[..caret];
    if let Some(query) = command_with_arguments(before) {
        return Some(ActiveTrigger {
            trigger: '/',
            range: 0..caret,
            query,
        });
    }
    let token_start = before
        .char_indices()
        .rev()
        .find(|&(_, ch)| ch.is_whitespace())
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let token = &before[token_start..];
    let trigger = token.chars().next()?;
    if let Some(query) = emoji::name(token) {
        return Some(ActiveTrigger {
            trigger,
            range: token_start..caret,
            query,
        });
    }
    if trigger != '/' && trigger != '@' {
        return None;
    }
    let query = &token[trigger.len_utf8()..];
    if trigger == '/' && query.contains('/') {
        return None;
    }
    Some(ActiveTrigger {
        trigger,
        range: token_start..caret,
        query,
    })
}

/// `model gpt` of "/model gpt": the message is one command and the caret is past its name.
fn command_with_arguments(before: &str) -> Option<&str> {
    let query = before.strip_prefix('/')?;
    let (name, rest) = query.split_once(' ')?;
    let named = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
    let mention = rest
        .rsplit(' ')
        .next()
        .is_some_and(|word| word.starts_with('@'));
    (named && !mention && !query.contains(['\n', '\r', '\t'])).then_some(query)
}

/// Filters `catalog` case-insensitively by prefix (ranked first) then substring,
/// capping results at [`MAX_COMPLETION_ITEMS`].
pub fn filter_catalog(
    catalog: &[CompletionItem],
    trigger: char,
    query: &str,
) -> Vec<CompletionItem> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return catalog.iter().take(MAX_COMPLETION_ITEMS).cloned().collect();
    }
    let (mut prefix, mut substring) = (Vec::new(), Vec::new());
    for item in catalog {
        let insert = item.insert.to_lowercase();
        let insert_bare = insert.strip_prefix(trigger).unwrap_or(&insert);
        let label = item.label.to_lowercase();
        let label_bare = label.strip_prefix(trigger).unwrap_or(&label);
        let keys = [insert_bare, label_bare, insert.as_str(), label.as_str()];
        if keys.iter().any(|k| k.starts_with(&q)) {
            prefix.push(item.clone());
        } else if keys.iter().any(|k| k.contains(&q)) {
            substring.push(item.clone());
        }
    }
    prefix.extend(substring);
    prefix.truncate(MAX_COMPLETION_ITEMS);
    prefix
}

/// Replaces `range` in `text` with `item.insert` (adding a trailing space when appropriate
/// and not already followed by `' '`), returning the updated text and caret byte offset.
pub fn apply_completion(text: &str, range: Range<usize>, item: &CompletionItem) -> (String, usize) {
    let start = text.floor_char_boundary(range.start.min(text.len()));
    let end = text
        .floor_char_boundary(range.end.min(text.len()))
        .max(start);
    let after = &text[end..];
    let expects_space = !item.insert.ends_with([':', '/', ' ']);
    let add_space = expects_space && !after.starts_with(' ');
    let mut out = String::with_capacity(text.len() - (end - start) + item.insert.len() + 1);
    out.push_str(&text[..start]);
    out.push_str(&item.insert);
    if add_space {
        out.push(' ');
    }
    out.push_str(after);
    let caret = start
        + item.insert.len()
        + usize::from(add_space || (expects_space && after.starts_with(' ')));
    (out, caret)
}

/// Clears active completion items and closes the popover, returning `true` if mutated.
pub fn clear_state(state: &mut ComposerState) -> bool {
    let changed = state.completion_open
        || !state.completion_items.is_empty()
        || state.completion_selected != 0;
    state.completion_open = false;
    state.completion_selected = 0;
    state.completion_range = None;
    state.pending_completion_caret = None;
    state.completion_items.clear();
    changed
}

/// Recomputes `completion_items`, `completion_selected` (clamped), and `completion_open`
/// for `state.text` at `caret`, returning `true` if visibility, items, or selection changed.
pub fn refresh_state(state: &mut ComposerState, caret: usize) -> bool {
    let clamped = state.text.floor_char_boundary(caret.min(state.text.len()));
    state.completion_cursor = clamped;
    state.pending_completion_caret = None;
    let Some(active) = detect_trigger(&state.text, clamped) else {
        return clear_state(state);
    };
    let range = active.range;
    let slash = active.trigger == '/';
    let arguments = slash && active.query.contains(' ');
    // In the middle of a sentence only a skill reads as a reference.
    let inline = slash && range.start > 0;
    let answers = &state.completion_answers;
    let mut items = if active.trigger == ':' {
        match &answers.emoji {
            EmojiNames::Off => return clear_state(state),
            EmojiNames::Loading => Vec::new(),
            EmojiNames::Ready(index) => index.search(active.query),
        }
    } else if slash {
        let answered = !inline && answers.slash.as_deref() == Some(&state.text[..clamped]);
        if answered {
            state.slash_catalog.clone()
        } else {
            let mut items = filter_catalog(&state.slash_catalog, '/', active.query);
            // After "/help " come its options, not the command once more.
            items.retain(|item| !arguments || item.insert.contains(' '));
            items
        }
    } else {
        match &answers.at {
            Some((query, found)) if query == active.query => found.clone(),
            // What was found before stays, narrowed, until the new answer is here.
            earlier => {
                let mut items = filter_catalog(&state.at_catalog, '@', active.query);
                let earlier = earlier.as_ref().map_or(&[][..], |(_, found)| found);
                let earlier = filter_catalog(earlier, '@', active.query).into_iter();
                let new: Vec<_> = earlier
                    .filter(|item| items.iter().all(|known| known.insert != item.insert))
                    .collect();
                items.extend(new);
                items
            }
        }
    };
    if inline {
        items.retain(|item| item.kind == CompletionKind::Skill);
    }
    items.truncate(MAX_COMPLETION_ITEMS);
    // Prose after a command, or a stray slash in a sentence, needs no "No matches".
    if items.is_empty() && (inline || arguments && !answers.waiting) {
        return clear_state(state);
    }
    let same = state.completion_range.as_ref() == Some(&range);
    let selected = if same {
        state.completion_selected.min(items.len().saturating_sub(1))
    } else {
        // Enter must take the command that was typed, not a longer one listed above it.
        let typed = &state.text[range.clone()];
        let typed = items
            .iter()
            .position(|item| item.insert.eq_ignore_ascii_case(typed));
        typed.unwrap_or(0)
    };
    let changed = !state.completion_open
        || state.completion_selected != selected
        || state.completion_items != items;
    state.completion_items = items;
    state.completion_selected = selected;
    state.completion_range = Some(range);
    state.completion_open = true;
    changed
}

fn step_selected(selected: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let cur = selected.min(len - 1);
    let shift = delta.rem_euclid(len as isize) as usize;
    (cur + shift) % len
}

/// Applies `MoveCompletion`, `AcceptCompletion`, or `DismissCompletion` to `state`.
pub fn apply_completion_action(state: &mut ComposerState, action: ComposerAction) -> bool {
    match action {
        ComposerAction::MoveCompletion(delta) => {
            let len = state.completion_items.len();
            if !state.completion_open || len == 0 || delta == 0 {
                return false;
            }
            let next = step_selected(state.completion_selected, len, delta);
            let changed = state.completion_selected != next;
            state.completion_selected = next;
            changed
        }
        ComposerAction::AcceptCompletion(index) => {
            let caret = state
                .completion_range
                .as_ref()
                .map_or(state.completion_cursor, |r| r.end);
            state.accept_completion_at(index, caret).is_some()
        }
        ComposerAction::DescendCompletion(index) => state.descend_completion_at(index).is_some(),
        ComposerAction::DismissCompletion => clear_state(state),
        _ => false,
    }
}

impl ComposerState {
    /// Refreshes active `/` or `@` completion candidates for the token before `caret`.
    pub fn refresh_completions(&mut self, caret: usize) -> bool {
        refresh_state(self, caret)
    }

    /// Accepts completion item `index`, replacing the active trigger token ending at `caret`
    /// and closing the popover. Returns the new caret byte offset on success.
    pub fn accept_completion_at(&mut self, index: usize, caret: usize) -> Option<usize> {
        if !self.completion_open {
            return None;
        }
        let item = self.completion_items.get(index).cloned()?;
        let range = detect_trigger(&self.text, caret)?.range;
        let (next_text, next_caret) = apply_completion(&self.text, range, &item);
        self.text = next_text;
        let _ = clear_state(self);
        self.completion_cursor = next_caret;
        self.pending_completion_caret = Some(next_caret);
        Some(next_caret)
    }

    /// Replaces the active token with folder `index` and a slash, so its contents come next.
    pub fn descend_completion_at(&mut self, index: usize) -> Option<usize> {
        let item = self.completion_items.get(index)?;
        let range = self.completion_range.clone()?;
        let folder = item.insert.strip_prefix("@folder:")?.trim_end_matches('/');
        let scoped = self.text.get(range.clone())?.starts_with("@folder:");
        let scope = if scoped { "folder:" } else { "" };
        let inside = format!("@{scope}{folder}/");
        let caret = range.start + inside.len();
        self.text.replace_range(range, &inside);
        let _ = clear_state(self);
        self.completion_cursor = caret;
        self.pending_completion_caret = Some(caret);
        Some(caret)
    }

    /// Closes the completion popover and clears its visible items.
    pub fn dismiss_completions(&mut self) -> bool {
        clear_state(self)
    }
}

/// Resolves an unmodified popover navigation/accept/dismiss keystroke into a [`ComposerAction`].
pub fn completion_key_action(
    ks: &Keystroke,
    open: bool,
    selected: usize,
    count: usize,
) -> Option<ComposerAction> {
    if !open {
        return None;
    }
    let m = ks.modifiers;
    if m.platform || m.control || m.alt || m.shift || m.function {
        return None;
    }
    match ks.key.as_str() {
        "escape" => Some(ComposerAction::DismissCompletion),
        "up" if count > 0 => Some(ComposerAction::MoveCompletion(-1)),
        "down" if count > 0 => Some(ComposerAction::MoveCompletion(1)),
        "tab" | "enter" if count > 0 => {
            Some(ComposerAction::AcceptCompletion(selected.min(count - 1)))
        }
        _ => None,
    }
}

/// Builds a capture-phase key handler that consumes `Up`, `Down`, `Tab`, `Enter`, and `Escape`
/// while the completion popover is open so `Enter` cannot prematurely submit the draft.
pub fn completion_key_handler(
    state: &ComposerState,
    handler: &ActionHandler,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static + use<> {
    let handler = Rc::clone(handler);
    let len = state.completion_items.len().min(MAX_COMPLETION_ITEMS);
    let sel = if len == 0 {
        0
    } else {
        state.completion_selected.min(len - 1)
    };
    let live = Rc::new(Cell::new((state.completion_open && len > 0, sel, len)));
    // "Looking up…" or "No matches" is on screen.
    let said = state.completion_open && len == 0;
    let searching = said && state.completion_answers.waiting;
    let is_folder = |item: &CompletionItem| item.kind == CompletionKind::Folder;
    let folders: Vec<bool> = state.completion_items.iter().map(is_folder).collect();
    move |event, window, cx| {
        let (open, cur, count) = live.get();
        let plain_tab = event.keystroke.key == "tab" && !event.keystroke.modifiers.modified();
        if searching && plain_tab {
            // The list is on its way: Tab must not leave the message box meanwhile.
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if said && event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            cx.stop_propagation();
            handler(ComposerAction::DismissCompletion, window, cx);
            return;
        }
        let Some(action) = completion_key_action(&event.keystroke, open, cur, count) else {
            return;
        };
        let action = match action {
            ComposerAction::AcceptCompletion(at) if plain_tab && folders.get(at) == Some(&true) => {
                ComposerAction::DescendCompletion(at)
            }
            action => action,
        };
        match action {
            ComposerAction::MoveCompletion(delta) => {
                live.set((true, step_selected(cur, count, delta), count));
            }
            ComposerAction::AcceptCompletion(_)
            | ComposerAction::DescendCompletion(_)
            | ComposerAction::DismissCompletion => {
                live.set((false, 0, count));
            }
            _ => {}
        }
        cx.stop_propagation();
        handler(action, window, cx);
    }
}

/// An emoji is its own icon (`trigger-popover.tsx:399` -> `reference-kinds.ts:60-119`).
pub(crate) fn kind_icon(item: &CompletionItem) -> Option<Icon> {
    Some(match item.kind {
        CompletionKind::Command => Icon::Terminal,
        CompletionKind::Skill => Icon::Skills,
        CompletionKind::Agent => Icon::Bot,
        CompletionKind::Session => Icon::Chats,
        CompletionKind::Emoji => return None,
        CompletionKind::File => Icon::Files,
        CompletionKind::Folder => Icon::Folder,
        CompletionKind::Ref => {
            if item.insert.starts_with("@folder:") {
                Icon::Folder
            } else if item.insert == "@diff" {
                Icon::GitCommit
            } else if item.insert == "@staged" {
                Icon::PlusBox
            } else {
                Icon::Files
            }
        }
    })
}

/// Builds the block-layout scrollable list of visible completion items.
pub(crate) fn build_completion_list(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let visible = &state.completion_items[..state.completion_items.len().min(MAX_COMPLETION_ITEMS)];
    let selected = state
        .completion_selected
        .min(visible.len().saturating_sub(1));
    let active_bg = theme.token_color(
        "ui-control-active-background",
        colors::UI_CONTROL_ACTIVE_BACKGROUND,
    );
    let hover_bg = theme.floating_hover();
    let icon_color = theme.text_tertiary();
    let mut inner = div().flex().flex_col().w_full().gap(px(1.0));
    for (idx, item) in visible.iter().enumerate() {
        let is_selected = idx == selected;
        let desc = item
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned);
        let row = menu_row_base(theme)
            .id(("composer-completion-item", idx))
            .debug_selector(move || format!("composer-completion-item-{idx}"))
            .role(Role::ListBoxOption)
            .aria_label(item.label.clone())
            .aria_selected(is_selected)
            .min_h(px(COMPLETION_ROW_MIN_HEIGHT_PX))
            .px(px(8.0))
            .py(px(4.0))
            .gap(px(8.0))
            .cursor_pointer()
            .when(is_selected, |el| el.bg(active_bg))
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(
                handler,
                ComposerAction::AcceptCompletion(idx),
            ))
            .children(kind_icon(item).map(|glyph| {
                let glyph = icon(glyph, spacing::PORTAL_ICON_SIZE, icon_color);
                div().flex_none().flex().items_center().child(glyph)
            }))
            .child(
                div()
                    .flex_none()
                    .max_w(px(160.0))
                    .truncate()
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.text_primary())
                    .child(wings_ui::one_line(item.label.clone())),
            )
            .when_some(desc, |el, text| {
                el.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                        .text_color(theme.text_tertiary())
                        .child(wings_ui::one_line(text)),
                )
            });
        inner = inner.child(row);
    }
    // Keep `overflow_y_scroll()` in block layout (wrapping an inner flex column)
    // so GPUI 0.3.0 never collapses vertical scroll overflow.
    div()
        .id("composer-completion-list")
        .role(Role::ListBox)
        .w_full()
        .max_h(px(COMPLETION_LIST_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .child(inner)
}

/// "Looking up…", or that nothing matched and what to try instead.
fn render_no_items(state: &ComposerState, theme: &Theme) -> Div {
    let note = div()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(theme.text_tertiary());
    let typed = state.completion_range.clone();
    let typed = typed.and_then(|range| state.text.get(range));
    let named = typed.is_some_and(|typed| typed.starts_with(':'));
    let answers = &state.completion_answers;
    if answers.waiting || named && answers.emoji == EmojiNames::Loading {
        return note
            .debug_selector(|| "composer-completion-waiting".to_owned())
            .px(px(8.0))
            .py(px(6.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(icon(Icon::Loader, 14.0, theme.text_secondary()))
            .child(s::COMPOSER_LOOKUP_LOADING);
    }
    let code = |text: &'static str| {
        let code = div().font_family(FONT_MONO);
        code.text_color(theme.text_secondary()).child(text)
    };
    let hint = div().mt(px(4.0)).flex().flex_wrap().gap_x(px(4.0));
    let hint = hint.child(s::COMPOSER_LOOKUP_TRY);
    let hint = if typed.is_some_and(|typed| typed.starts_with('@')) {
        hint.child(code("@file:"))
            .child(s::COMPOSER_LOOKUP_OR)
            .child(code("@folder:"))
    } else if named {
        hint.child(code(":joy:"))
    } else {
        hint.child(div().flex().child(code("/help")).child("."))
    };
    note.debug_selector(|| "composer-completion-none".to_owned())
        .p(px(12.0))
        .child(s::COMPOSER_LOOKUP_NO_MATCHES)
        .child(hint)
}

/// Renders the deferred floating completion popover when open.
pub fn render_completion_popover(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Deferred> {
    render_popover(state, theme, handler, None)
}

fn render_popover(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds: Option<&crate::menus::TriggerBounds>,
) -> Option<Deferred> {
    let help = !state.help_hidden && state.text == "?";
    if !state.completion_open && !help {
        return None;
    }
    let typed = state.completion_range.clone();
    let typed = typed.and_then(|range| state.text.get(range));
    if state.completion_items.is_empty() && typed.is_some_and(|typed| typed.contains(' ')) {
        // Most commands take no options, so nothing flashes up while that is asked.
        return None;
    }
    let content = if help {
        crate::help_hint::render(theme).into_any_element()
    } else if state.completion_items.is_empty() {
        render_no_items(state, theme).into_any_element()
    } else {
        // Scope all indexed rows together, including their scroll position.
        let list = build_completion_list(state, theme, handler);
        crate::menus::draft_control(list, "composer-completion-list", bounds).into_any_element()
    };
    let surface = menu_surface(theme)
        .w(px(COMPLETION_POPOVER_WIDTH_PX))
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .border_1()
        .border_color(theme.border_floating_menu())
        .overflow_hidden()
        .debug_selector(|| "composer-completion-popover".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .child(content);
    Some(wrap_deferred_popover(
        MenuAnchor::InPlace,
        Anchor::BottomLeft,
        Anchor::TopLeft,
        point(px(0.0), px(-COMPLETION_POPOVER_GAP_PX)),
        surface,
    ))
}

/// Mounts the deferred completion popover anchored above `root` when open, leaving `root`
/// untouched otherwise.
pub(crate) fn wrap_with_completion_popover(
    root: Div,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds: Option<&crate::menus::TriggerBounds>,
) -> Div {
    let Some(popover) = render_popover(state, theme, handler, bounds) else {
        return root;
    };
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .child(div().flex_none().w_0().h_0().child(popover))
        .child(root)
}

#[cfg(test)]
#[path = "completion_popover_tests.rs"]
mod tests;
