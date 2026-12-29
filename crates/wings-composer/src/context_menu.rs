//! Composer right-click menu: spelling suggestions, clipboard editing, attach items, and
//! prompt snippets, plus the [`ComposerInput`] operations behind them.

use std::ops::Range;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Anchor, App, ClipboardItem, Context, Deferred, Div, EntityInputHandler, Focusable,
    InteractiveElement, MouseDownEvent, ParentElement, Pixels, Point, SharedString,
    StatefulInteractiveElement, Styled, Window, point,
};
use wings_i18n::generated::strings;
use wings_ui::Theme;
use wings_ui::field_menu::{self, FieldEditCommand, FieldMenuState};
use wings_ui::menu::{CONTEXT_MENU_MIN_WIDTH, menu_row, menu_separator, menu_surface};

use crate::attach_menu::{AttachAction, RowSpec, attach_rows, render_row, snippets_row};
use crate::draft::Draft;
use crate::input::ComposerInput;
use crate::menus::{MenuAnchor, dismiss_on_outside, wrap_deferred_popover};
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};

pub use crate::input_keys::{has_raster_image, is_supported_raster, take_raster_image};

/// Maximum spelling suggestions listed above the editing rows.
pub const MAX_SPELLING_SUGGESTIONS: usize = 5;

/// Host callback returning replacements for a misspelled word (empty when it is correct).
pub type SpellcheckHandler = Box<dyn Fn(&str) -> Vec<String>>;

/// Host callback returning `Some(suggestions)` for a misspelled word (possibly empty) or `None`
/// when the word is correct, custom, masked, or unavailable.
pub type OptionalSpellcheckHandler = Box<dyn Fn(&str) -> Option<Vec<String>>>;

/// Internal marker appended by [`ComposerInput::set_spellcheck_optional`] so `Some(vec![])`
/// stays distinct from `None`; [`sanitize_suggestions`] strips control characters and
/// [`ComposerInput::set_spellcheck`] removes it from legacy callbacks.
const SPELLING_MISSPELLED_MARKER: &str = "\0";

/// Clipboard and selection commands offered by the context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// Misspelled word under the right-click with its suggested replacements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpellingTarget {
    pub range: Range<usize>,
    pub word: String,
    pub suggestions: Vec<String>,
}

/// Input state captured when the context menu opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextMenuState {
    /// Window-space position of the right-click.
    pub position: Point<Pixels>,
    pub has_selection: bool,
    pub masked: bool,
    pub has_clipboard_image: bool,
    pub spelling: Option<SpellingTarget>,
}

impl ComposerInput {
    /// Registers the spelling lookup consulted when the context menu opens.
    ///
    /// An empty vector treats the word as correct.
    pub fn set_spellcheck(&mut self, lookup: impl Fn(&str) -> Vec<String> + 'static) {
        self.spellcheck = Some(wrap_legacy_spellcheck(lookup));
    }

    /// Registers a spelling lookup distinguishing `None` (correct, custom, or unavailable) from
    /// `Some(suggestions)` (misspelled, possibly with zero suggestions).
    pub fn set_spellcheck_optional(
        &mut self,
        lookup: impl Fn(&str) -> Option<Vec<String>> + 'static,
    ) {
        self.spellcheck = Some(wrap_optional_spellcheck(lookup));
    }

    /// Returns `true` when a spelling lookup callback has been registered.
    pub fn has_spellcheck(&self) -> bool {
        self.spellcheck.is_some()
    }

    /// Focuses the input and moves the caret to the click unless text is selected, then either
    /// lets the press bubble to a claiming enclosing composer or opens the shared field menu.
    pub(crate) fn on_context_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle(cx), cx);
        if self.selected_range().is_empty() {
            let (offset, upstream) = self.hit_test_position(ev.position);
            self.move_cursor(offset, false, upstream, true, window, cx);
        }
        if field_menu::take_claimed_right_click(ev.position, window, cx) {
            return;
        }
        cx.stop_propagation();
        let state = FieldMenuState {
            position: ev.position,
            has_selection: !self.selected_range().is_empty(),
            has_text: !self.text().is_empty(),
            masked: self.masked,
        };
        let weak = cx.weak_entity();
        let alive = weak.clone();
        field_menu::open(
            state,
            self.focus_handle(cx),
            move |_| alive.upgrade().is_some(),
            move |cmd, window, cx| {
                let mapped = match cmd {
                    FieldEditCommand::Cut => EditCommand::Cut,
                    FieldEditCommand::Copy => EditCommand::Copy,
                    FieldEditCommand::Paste => EditCommand::Paste,
                    FieldEditCommand::SelectAll => EditCommand::SelectAll,
                };
                let _ = weak.update(cx, |input, cx| input.run_edit_command(mapped, window, cx));
            },
            window,
            cx,
        );
    }

    /// Captures the menu state for a right-click at `position`.
    pub fn context_menu_state(
        &self,
        position: Point<Pixels>,
        has_clipboard_image: bool,
    ) -> ContextMenuState {
        ContextMenuState {
            position,
            has_selection: !self.selected_range().is_empty(),
            masked: self.masked,
            has_clipboard_image: has_clipboard_image && !self.masked && !self.single_line,
            spelling: self.spelling_target(),
        }
    }

    fn spelling_target(&self) -> Option<SpellingTarget> {
        let lookup = self.spellcheck.as_ref().filter(|_| !self.masked)?;
        let range = spelling_word_range(&self.draft, self.selected_range().start)?;
        let word = self.text()[range.clone()].to_owned();
        let suggestions = resolve_spelling(&word, lookup(&word))?;
        Some(SpellingTarget {
            range,
            word,
            suggestions,
        })
    }

    /// Runs `cmd` against the current selection; masked inputs never export their text.
    pub fn run_edit_command(
        &mut self,
        cmd: EditCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            EditCommand::Cut | EditCommand::Copy if self.masked => {}
            EditCommand::Cut => {
                if let Some(removed) = self.draft.cut() {
                    cx.write_to_clipboard(ClipboardItem::new_string(removed));
                    self.finish_edit(true, window, cx);
                }
            }
            EditCommand::Copy => self.copy_selection(cx),
            EditCommand::Paste => {
                if let Some(item) = cx.read_from_clipboard() {
                    self.paste(item, window, cx);
                }
            }
            EditCommand::SelectAll => {
                let len = self.text().len();
                self.apply_selection(0, len, false, true, window, cx);
            }
        }
    }

    /// Replaces `range` as one undoable edit, refusing when it no longer holds `word`.
    pub fn replace_word(
        &mut self,
        range: Range<usize>,
        word: &str,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.masked || self.text().get(range.clone()) != Some(word) {
            return false;
        }
        self.draft.finish_mark();
        let changed = self.draft.replace(range, replacement, false, None, false);
        self.finish_edit(changed, window, cx);
        changed
    }
}

/// Builds the right-press listener opening the context menu at the pointer.
pub(crate) fn open_context_menu(
    handler: &ActionHandler,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |ev, window, cx| {
        let _ = field_menu::take_claimed_right_click(ev.position, window, cx);
        let _ = field_menu::dismiss(window, cx);
        cx.stop_propagation();
        let act = AttachAction::OpenContext(ev.position);
        handler(ComposerAction::Attach(act), window, cx);
    }
}

/// Returns the Cut, Copy, Paste, and Select all rows for `ctx`.
pub(crate) fn edit_rows(ctx: &ContextMenuState) -> [RowSpec; 4] {
    let can_export = ctx.has_selection && !ctx.masked;
    [
        (
            "cut",
            strings::CONTEXT_MENU_EDIT_CUT,
            EditCommand::Cut,
            can_export,
        ),
        ("copy", strings::COMMON_COPY, EditCommand::Copy, can_export),
        (
            "paste",
            strings::CONTEXT_MENU_EDIT_PASTE,
            EditCommand::Paste,
            true,
        ),
        (
            "select-all",
            strings::CONTEXT_MENU_EDIT_SELECT_ALL,
            EditCommand::SelectAll,
            true,
        ),
    ]
    .map(|(key, label, cmd, enabled)| RowSpec {
        key,
        label,
        icon: None,
        action: ComposerAction::Attach(AttachAction::Edit(cmd)),
        enabled,
    })
}

pub(crate) fn build_context_menu_surface(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let scope = crate::menu_nav::CONTEXT_MENU_ID;
    let ctx = &state.menu_ui.context;
    let mut surface = menu_surface(theme)
        .w(px(CONTEXT_MENU_MIN_WIDTH))
        .debug_selector(move || scope.to_owned())
        .on_mouse_down_out(dismiss_on_outside(handler));
    if let Some(target) = ctx.spelling.as_ref().filter(|_| !ctx.masked) {
        let has_add = !target.word.trim().is_empty() && !target.word.contains(char::is_control);
        if !target.suggestions.is_empty() || has_add {
            for (idx, suggestion) in target.suggestions.iter().enumerate() {
                let act = AttachAction::ReplaceWord {
                    range: target.range.clone(),
                    word: target.word.clone(),
                    replacement: suggestion.clone(),
                };
                let label = SharedString::from(suggestion.clone());
                let action = ComposerAction::Attach(act);
                let r = menu_row(("composer-spelling", idx), label, None, false, theme)
                    .debug_selector(move || format!("composer-spelling-{idx}"))
                    .on_click(on_click_action(handler, action.clone()));
                surface = surface.child(crate::menu_nav::row(
                    scope, suggestion, action, theme, handler, r,
                ));
            }
            if has_add {
                let act =
                    ComposerAction::Attach(AttachAction::AddToDictionary(target.word.clone()));
                let r = menu_row(
                    "composer-spelling-add",
                    strings::CONTEXT_MENU_EDIT_ADD_TO_DICTIONARY,
                    None,
                    false,
                    theme,
                )
                .debug_selector(|| "composer-spelling-add".to_owned())
                .on_click(on_click_action(handler, act.clone()));
                surface = surface.child(crate::menu_nav::row(
                    scope,
                    strings::CONTEXT_MENU_EDIT_ADD_TO_DICTIONARY,
                    act,
                    theme,
                    handler,
                    r,
                ));
            }
            surface = surface.child(menu_separator(theme));
        }
    }
    // Labels align across sections, so attach rows drop the icons used by the `+` menu.
    let plain = |spec: RowSpec| {
        let spec = RowSpec { icon: None, ..spec };
        render_row(scope, spec, theme, handler)
    };
    let attach = attach_rows(!state.send_disabled, ctx.has_clipboard_image);
    let surface = surface
        .children(edit_rows(ctx).map(plain))
        .child(menu_separator(theme))
        .children(attach.map(plain))
        .child(menu_separator(theme))
        .child(plain(snippets_row()));
    crate::menu_nav::wrap_surface(scope, surface)
}

/// Renders the context menu opening upward from the captured pointer position.
pub(crate) fn render_context_menu(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Deferred {
    wrap_deferred_popover(
        MenuAnchor::Point(state.menu_ui.context.position),
        Anchor::BottomLeft,
        Anchor::BottomLeft,
        point(px(0.0), px(0.0)),
        build_context_menu_surface(state, theme, handler),
    )
}

/// Returns the UTF-8 byte range of the alphabetic word touching `offset`, including a caret
/// resting immediately after its last character.
fn spelling_word_range(draft: &Draft, offset: usize) -> Option<Range<usize>> {
    let text = &draft.state.text;
    let at = text.floor_char_boundary(offset);
    let is_word = |r: &Range<usize>| {
        text.get(r.clone())
            .is_some_and(|s| s.contains(char::is_alphabetic))
    };
    Some(draft.word(at)).filter(is_word).or_else(|| {
        // A caret at the end of a word belongs to the word before it.
        let before = text[..at].char_indices().next_back()?.0;
        Some(draft.word(before)).filter(is_word)
    })
}

fn wrap_legacy_spellcheck(lookup: impl Fn(&str) -> Vec<String> + 'static) -> SpellcheckHandler {
    Box::new(move |word| {
        let mut out = lookup(word);
        out.retain(|s| s != SPELLING_MISSPELLED_MARKER);
        out
    })
}

fn wrap_optional_spellcheck(
    lookup: impl Fn(&str) -> Option<Vec<String>> + 'static,
) -> SpellcheckHandler {
    Box::new(move |word| {
        let Some(mut out) = lookup(word) else {
            return Vec::new();
        };
        out.push(SPELLING_MISSPELLED_MARKER.to_owned());
        out
    })
}

fn resolve_spelling(word: &str, raw: Vec<String>) -> Option<Vec<String>> {
    let misspelled = raw.iter().any(|s| s == SPELLING_MISSPELLED_MARKER);
    let suggestions = sanitize_suggestions(word, raw);
    (misspelled || !suggestions.is_empty()).then_some(suggestions)
}

/// Drops empty, whitespace-only, control-bearing, identical, and duplicate suggestions, capped
/// at [`MAX_SPELLING_SUGGESTIONS`].
fn sanitize_suggestions(word: &str, raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for suggestion in raw {
        let usable = !suggestion.trim().is_empty()
            && !suggestion.contains(char::is_control)
            && suggestion != word;
        if usable && !out.contains(&suggestion) {
            out.push(suggestion);
            if out.len() == MAX_SPELLING_SUGGESTIONS {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ComposerMenu, record_click_actions};

    fn noop() -> ActionHandler {
        Rc::new(|_, _, _| {})
    }

    fn act(action: AttachAction) -> ComposerAction {
        ComposerAction::Attach(action)
    }

    #[test]
    fn spelling_word_range_handles_utf8_punctuation_and_empty_input() {
        let word_at = |text: &str, offset: usize| {
            let draft = Draft::new(text.into());
            spelling_word_range(&draft, offset).map(|r| (r.clone(), text[r].to_owned()))
        };
        assert_eq!(word_at("", 0), None);
        assert_eq!(word_at("   ", 1), None);
        assert_eq!(word_at("...!!!", 3), None);
        assert_eq!(word_at("12345", 2), None);

        // Mid-codepoint offset (4 inside `é` at 3..5) and past-end clamp safely.
        for at in [0, 1, 2, 3, 4, 5, 99] {
            assert_eq!(word_at("café", at), Some((0..5, "café".into())), "at={at}");
        }
        assert_eq!(word_at("café, мир", 5), Some((0..5, "café".into())));
        assert_eq!(word_at("café, мир", 6), None);
        assert_eq!(word_at("café, мир", 7), Some((7..13, "мир".into())));
        assert_eq!(word_at("café, мир", 13), Some((7..13, "мир".into())));
        assert_eq!(
            word_at("cafe\u{0301} ok", 6),
            Some((0..6, "cafe\u{0301}".into()))
        );
        assert_eq!(word_at("(café)", 0), None);
        assert_eq!(word_at("(café)", 1), Some((1..6, "café".into())));
        assert_eq!(word_at("(café)", 6), Some((1..6, "café".into())));
        assert_eq!(word_at("(café)", 7), None);
        assert_eq!(word_at("don't", 3), Some((0..5, "don't".into())));
        assert_eq!(
            word_at("l\u{2019}eau", 4),
            Some((0..7, "l\u{2019}eau".into()))
        );
        assert_eq!(word_at("a🚀b", 1), Some((0..1, "a".into())));
        assert_eq!(word_at("a🚀b", 5), Some((5..6, "b".into())));
        assert_eq!(word_at("teh cat", 3), Some((0..3, "teh".into())));
        assert_eq!(word_at("teh cat", 4), Some((4..7, "cat".into())));
    }

    #[test]
    fn sanitize_suggestions_filters_dedups_and_caps() {
        let raw = [
            "", "   ", "the", "teh", "t\nh", "the", "tea", "a\x07b", "ten", "tech", "eh", "tee",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            sanitize_suggestions("teh", raw),
            ["the", "tea", "ten", "tech", "eh"]
        );
        assert!(sanitize_suggestions("teh", vec!["teh".into(), " ".into()]).is_empty());
    }

    #[test]
    fn context_menu_renders_add_to_dictionary_and_hides_spelling_when_masked() {
        assert_eq!(
            strings::CONTEXT_MENU_EDIT_ADD_TO_DICTIONARY,
            "Add to dictionary"
        );
        let mut state = ComposerState::default();
        state.menu_ui.context.spelling = Some(SpellingTarget {
            range: 0..5,
            word: "cafè".into(),
            suggestions: vec!["café".into()],
        });
        for theme in [Theme::dark(), Theme::light()] {
            let (_, clicks) =
                record_click_actions(|| build_context_menu_surface(&state, &theme, &noop()));
            assert_eq!(
                clicks[..2],
                [
                    act(AttachAction::ReplaceWord {
                        range: 0..5,
                        word: "cafè".into(),
                        replacement: "café".into(),
                    }),
                    act(AttachAction::AddToDictionary("cafè".into())),
                ]
            );
        }

        // Masked inputs must never emit spelling replacement or add-to-dictionary rows.
        state.menu_ui.context.masked = true;
        let (_, masked_clicks) =
            record_click_actions(|| build_context_menu_surface(&state, &Theme::dark(), &noop()));
        assert!(!masked_clicks.iter().any(|a| matches!(
            a,
            ComposerAction::Attach(
                AttachAction::ReplaceWord { .. } | AttachAction::AddToDictionary(_)
            )
        )));

        // Blank or control-bearing words never produce an add-to-dictionary row.
        state.menu_ui.context.masked = false;
        for bad in ["   ", "bad\nword"] {
            state.menu_ui.context.spelling = Some(SpellingTarget {
                range: 0..bad.len(),
                word: bad.into(),
                suggestions: Vec::new(),
            });
            let (_, clicks) = record_click_actions(|| {
                build_context_menu_surface(&state, &Theme::dark(), &noop())
            });
            assert!(
                !clicks
                    .iter()
                    .any(|a| matches!(a, ComposerAction::Attach(AttachAction::AddToDictionary(_))))
            );
        }

        // AddToDictionary dismisses the open context menu via pure state transition.
        state.open_menu = ComposerMenu::Context;
        assert!(state.apply_action(act(AttachAction::AddToDictionary("cafè".into()))));
        assert_eq!(state.open_menu, ComposerMenu::None);
    }

    #[test]
    fn optional_spellcheck_preserves_empty_misspelling_without_changing_legacy_empty() {
        let opt = wrap_optional_spellcheck(|word| match word {
            "zzzz" => Some(Vec::new()),
            "qqqq" => Some(vec!["qqqq".into(), " ".into(), "\x07".into()]),
            "teh" => Some(vec!["the".into(), "teh".into(), "tea".into()]),
            "many" => Some((0..9).map(|n| format!("m{n}")).collect()),
            _ => None,
        });
        assert_eq!(resolve_spelling("zzzz", opt("zzzz")), Some(Vec::new()));
        assert_eq!(resolve_spelling("qqqq", opt("qqqq")), Some(Vec::new()));
        assert_eq!(
            resolve_spelling("teh", opt("teh")),
            Some(vec!["the".into(), "tea".into()])
        );
        assert_eq!(
            resolve_spelling("many", opt("many")).expect("capped").len(),
            MAX_SPELLING_SUGGESTIONS
        );
        assert_eq!(resolve_spelling("hello", opt("hello")), None);

        let legacy = wrap_legacy_spellcheck(|word| match word {
            "teh" => vec!["the".into()],
            "nul" => vec![SPELLING_MISSPELLED_MARKER.to_owned()],
            "self" => vec!["self".into(), " ".into()],
            _ => Vec::new(),
        });
        assert_eq!(
            resolve_spelling("teh", legacy("teh")),
            Some(vec!["the".into()])
        );
        assert_eq!(resolve_spelling("zzzz", legacy("zzzz")), None);
        assert_eq!(resolve_spelling("nul", legacy("nul")), None);
        assert_eq!(resolve_spelling("self", legacy("self")), None);

        // Zero-suggestion target renders only Add to dictionary (no ReplaceWord row).
        let mut state = ComposerState::default();
        state.menu_ui.context.spelling = Some(SpellingTarget {
            range: 0..4,
            word: "zzzz".into(),
            suggestions: Vec::new(),
        });
        let (_, clicks) =
            record_click_actions(|| build_context_menu_surface(&state, &Theme::dark(), &noop()));
        assert_eq!(clicks[0], act(AttachAction::AddToDictionary("zzzz".into())));
        assert!(
            !clicks
                .iter()
                .any(|a| matches!(a, ComposerAction::Attach(AttachAction::ReplaceWord { .. })))
        );
    }
}
