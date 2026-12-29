//! Host side of the composer Attach menu, attach dialogs, and right-click menu: OS pickers,
//! clipboard access, and undoable draft insertion.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::{Rc, Weak};

use gpui::{
    App, BorrowAppContext, Context, Div, EntityId, Focusable, Global, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, PathPromptOptions, Styled, Window, div,
};
use wings_composer::ComposerInputEvent;
use wings_composer::attach_menu::dialogs::{render_snippets_dialog, render_url_dialog};
use wings_composer::attach_menu::{AttachAction, ComposerModal, folder_reference, url_reference};
use wings_composer::context_menu::{
    EditCommand, OptionalSpellcheckHandler, has_raster_image, take_raster_image,
};
use wings_composer::model::ComposerAction;
use wings_i18n::generated::strings;
use wings_platform::{app_log::config_dir, spellcheck};
use wings_protocol::credentials::os_keychain_denied;
use wings_shell::model::ToastTone;
use wings_ui::Theme;
use wings_webview::guards::real_web_view_denied;

use crate::rename_modal::clear_rename_input;
use crate::workspace::selection_glue::composer_focus::{Target, focus_target, resolve_target};
use crate::workspace::{WingsWorkspace, draft_store, workspace_panes};
use crate::workspace_mutations::guess_mime_for_path;
use crate::workspace_mutations::paste_image::{ext_for_mime, stage_pasted_image};

type C<'a> = Context<'a, WingsWorkspace>;
type Picked = Option<Vec<PathBuf>>;
pub(crate) type PickFuture = Pin<Box<dyn Future<Output = Picked>>>;

/// Where inserted text lands in the draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InsertAt {
    /// At the caret, separated from neighboring words by spaces.
    Caret,
    /// On a new line after the existing draft.
    End,
}

/// Tracks the gate controlling each workspace-installed platform spellcheck callback.
///
/// Weak references expire automatically when an input drops or when a caller replaces the
/// callback via `ComposerInput::set_spellcheck` or `set_spellcheck_optional`.
#[derive(Default)]
struct SpellcheckGates(HashMap<EntityId, Weak<Cell<bool>>>);

impl Global for SpellcheckGates {}

fn spellcheck_guards_clear() -> bool {
    !spellcheck::real_spellcheck_denied() && !os_keychain_denied() && !real_web_view_denied()
}

fn load_default_dictionary() -> HashSet<String> {
    config_dir()
        .map(|dir| spellcheck::load_custom_dictionary(&dir))
        .unwrap_or_default()
}

fn lookup_spellcheck_word(
    word: &str,
    allowed: bool,
    is_available: impl FnOnce() -> bool,
    load_custom: impl FnOnce() -> HashSet<String>,
    check: impl FnOnce(&str, &HashSet<String>) -> Option<Vec<String>>,
) -> Option<Vec<String>> {
    if !allowed {
        return None;
    }
    let word = spellcheck::normalize_dictionary_word(word)?;
    if !is_available() {
        return None;
    }
    let custom = load_custom();
    check(&word, &custom)
}

fn add_dictionary_word_with(
    word: &str,
    allowed: bool,
    masked: bool,
    add: impl FnOnce(&str) -> bool,
) -> bool {
    if !allowed || masked {
        return false;
    }
    let Some(word) = spellcheck::normalize_dictionary_word(word) else {
        return false;
    };
    add(&word)
}

fn is_attachable_image(path: &Path) -> bool {
    ext_for_mime(guess_mime_for_path(path)).is_some()
}

/// Shows the OS picker for one folder or any number of files.
pub(crate) fn open_prompt(cx: &mut C<'_>) -> PickFuture {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: None,
    });
    Box::pin(async move { rx.await.ok()?.ok()? })
}

/// Inserts `text` at the end of the selection in `input` as one undoable edit with separating spaces.
pub(crate) fn insert_reference_at_caret(
    input: &gpui::Entity<wings_composer::ComposerInput>,
    text: &str,
    window: Option<&mut Window>,
    cx: &mut gpui::App,
) {
    input.update(cx, |input, cx| {
        let caret = input.selected_range().end;
        let before = input.text()[..caret].chars().next_back();
        let after = input.text()[caret..].chars().next();
        let lead = before.is_some_and(|c| !c.is_whitespace()).then_some(" ");
        let trail = after.is_none_or(|c| !c.is_whitespace()).then_some(" ");
        let insert = [lead.unwrap_or_default(), text, trail.unwrap_or_default()].concat();
        input.set_cursor_offset(caret, cx);
        input.insert_undoable(&insert, window.as_deref(), cx);
    });
}

impl WingsWorkspace {
    /// Performs an attach, context-menu, or attach-dialog action.
    pub fn handle_attach_action(
        &mut self,
        action: AttachAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if action == AttachAction::SubmitUrl {
            return self.submit_url_dialog(window, cx);
        }
        if action == AttachAction::CloseDialog {
            let _ = self.dismiss_composer_modal(window, cx);
            return;
        }
        if matches!(action, AttachAction::InsertSnippet(_)) {
            let _ = self.close_composer_modal(cx);
        } else {
            self.apply_attach(action.clone());
        }
        match action {
            AttachAction::OpenContext(position) => {
                let clip = cx.read_from_clipboard();
                let image = clip.as_ref().is_some_and(has_raster_image);
                self.ensure_composer_spellcheck(cx);
                let input = self.composer_input.read(cx);
                self.workspace.composer.menu_ui.context = input.context_menu_state(position, image);
                self.focus_composer_opt(window, cx);
            }
            AttachAction::Folder => {
                let profile = self.workspace.active_profile.clone();
                let title = strings::RIGHT_SIDEBAR_REMOTE_PICKER_TITLE;
                let picked = crate::folder_picker::pick(self, title, &profile, None, window, cx);
                self.pick_folder_with(|_| picked, cx);
            }
            AttachAction::Images if !real_web_view_denied() => {
                self.pick_images_with(|cx| open_prompt(cx), cx);
            }
            AttachAction::PasteImage => self.paste_clipboard_image(cx),
            AttachAction::OpenUrl => self.open_url_dialog(window, cx),
            AttachAction::OpenSnippets => {
                self.workspace.composer.menu_ui.modal_scope = self.composer_modal_scope(cx);
                // Typing must not reach the draft behind the dialog.
                self.restore_root_focus(window, cx);
            }
            AttachAction::InsertSnippet(snippet) => {
                self.insert_into_draft(snippet.text(), InsertAt::End, window, cx);
            }
            AttachAction::Edit(cmd) => {
                if let Some(window) = window {
                    self.run_composer_edit(cmd, window, cx);
                    self.focus_composer(window, cx);
                }
            }
            AttachAction::ReplaceWord {
                range,
                word,
                replacement,
            } => {
                if let Some(window) = window {
                    self.composer_input.update(cx, |input, cx| {
                        input.replace_word(range, &word, &replacement, window, cx)
                    });
                    self.focus_composer(window, cx);
                }
            }
            AttachAction::Plugin { area, plugin, id } => {
                crate::plugin_host::slots::run(area, &plugin, &id, cx);
            }
            AttachAction::AddToDictionary(word) => self.add_to_dictionary(&word, window, cx),
            AttachAction::Images | AttachAction::SubmitUrl | AttachAction::CloseDialog => {}
        }
        cx.notify();
    }

    fn apply_attach(&mut self, action: AttachAction) {
        let composer = &mut self.workspace.composer;
        composer.apply_action(ComposerAction::Attach(action));
    }

    fn spellcheck_io_allowed(&self) -> bool {
        self.options.state_preset.is_none() && spellcheck_guards_clear()
    }

    /// Wires `wings_platform::spellcheck::check_word` into `composer_input` on the GPUI main
    /// thread at menu-open (macOS `NSSpellChecker` returns `None` off the main thread) without
    /// replacing a caller-supplied callback.
    fn ensure_composer_spellcheck(&self, cx: &mut C<'_>) {
        self.ensure_composer_spellcheck_with(self.spellcheck_io_allowed(), cx, |gate| {
            Box::new(move |word| {
                lookup_spellcheck_word(
                    word,
                    gate.get() && spellcheck_guards_clear(),
                    spellcheck::spellcheck_available,
                    load_default_dictionary,
                    spellcheck::check_word,
                )
            })
        });
    }

    fn ensure_composer_spellcheck_with(
        &self,
        allowed: bool,
        cx: &mut C<'_>,
        build: impl FnOnce(Rc<Cell<bool>>) -> OptionalSpellcheckHandler,
    ) {
        let id = self.composer_input.entity_id();
        let existing = cx
            .try_global::<SpellcheckGates>()
            .and_then(|g| g.0.get(&id))
            .and_then(Weak::upgrade);
        if let Some(gate) = existing {
            gate.set(allowed);
            return;
        }
        if !allowed || self.composer_input.read(cx).has_spellcheck() {
            return;
        }
        let gate = Rc::new(Cell::new(true));
        let handler = build(Rc::clone(&gate));
        self.composer_input.update(cx, |input, _| {
            input.set_spellcheck_optional(move |word| handler(word));
        });
        if !cx.has_global::<SpellcheckGates>() {
            cx.set_global(SpellcheckGates::default());
        }
        cx.update_global::<SpellcheckGates, _>(|gates, _| {
            gates.0.retain(|_, w| w.strong_count() > 0);
            gates.0.insert(id, Rc::downgrade(&gate));
        });
    }

    fn add_to_dictionary(&mut self, word: &str, window: Option<&mut Window>, cx: &mut C<'_>) {
        let allowed = self.spellcheck_io_allowed();
        let masked = self.composer_input.read(cx).is_masked();
        let _ = add_dictionary_word_with(word, allowed, masked, |clean| {
            config_dir()
                .and_then(|dir| spellcheck::add_custom_word(&dir, clean).ok())
                .unwrap_or(false)
        });
        self.focus_composer_opt(window, cx);
    }

    fn open_url_dialog(&mut self, window: Option<&mut Window>, cx: &mut C<'_>) {
        self.workspace.composer.menu_ui.modal_scope = self.composer_modal_scope(cx);
        self.rename_input.update(cx, |input, cx| {
            input.clear(cx);
            input.set_placeholder(strings::COMPOSER_URL_PLACEHOLDER, cx);
        });
        if let Some(window) = window {
            window.focus(&self.rename_input.read(cx).focus_handle(cx), cx);
        }
    }

    /// Inserts the typed URL as a reference, leaving the dialog open while it is incomplete.
    fn submit_url_dialog(&mut self, window: Option<&mut Window>, cx: &mut C<'_>) {
        if self.workspace.composer.menu_ui.modal != ComposerModal::Url {
            return;
        }
        if let Some(text) = url_reference(self.rename_input.read(cx).text()) {
            let _ = self.close_composer_modal(cx);
            self.insert_into_draft(&text, InsertAt::Caret, window, cx);
            cx.notify();
        }
    }

    fn run_composer_edit(&mut self, cmd: EditCommand, window: &mut Window, cx: &mut C<'_>) {
        if cmd == EditCommand::Paste
            && !self.composer_input.read(cx).is_masked()
            && let Some(item) = cx.read_from_clipboard()
            && item.text().is_none_or(|t| t.is_empty())
        {
            // The input's image callback re-enters this entity, so stage images directly.
            if let Some((mime, bytes)) = take_raster_image(item) {
                stage_pasted_image(self, mime, bytes, cx);
            }
            return;
        }
        // A paste can attach the text, which needs this entity, so it runs once this is done.
        let input = self.composer_input.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.run_edit_command(cmd, window, cx));
        });
    }

    fn paste_clipboard_image(&mut self, cx: &mut C<'_>) {
        if let Some((mime, bytes)) = cx.read_from_clipboard().and_then(take_raster_image) {
            stage_pasted_image(self, mime, bytes, cx);
        } else {
            let msg = strings::DESKTOP_NO_CLIPBOARD_IMAGE.to_owned();
            self.push_toast(strings::DESKTOP_CLIPBOARD, Some(msg), ToastTone::Warning);
        }
    }

    /// Picks images, staging supported formats and reporting the first refused file.
    fn pick_images_with(&mut self, open: impl FnOnce(&mut C<'_>) -> PickFuture, cx: &mut C<'_>) {
        self.open_attachment_picker_with(
            |cx| {
                let (picked, weak, mut cx) = (open(cx), cx.weak_entity(), cx.to_async());
                async move {
                    let (images, refused): (Vec<_>, Vec<_>) = picked
                        .await?
                        .into_iter()
                        .partition(|p| is_attachable_image(p));
                    if let Some(first) = refused.first() {
                        let name = first.file_name().map(|n| n.to_string_lossy().into_owned());
                        let _ = weak.update(&mut cx, |ws, cx| {
                            let title = strings::DESKTOP_IMAGE_ATTACH_FAILED;
                            ws.push_toast(title, name, ToastTone::Warning);
                            cx.notify();
                        });
                    }
                    Some(images)
                }
            },
            cx,
        );
    }

    /// Picks one folder and inserts its `@folder:` reference if the same chat is still shown.
    fn pick_folder_with(&mut self, open: impl FnOnce(&mut C<'_>) -> PickFuture, cx: &mut C<'_>) {
        let origin = (
            self.live.connection_generation,
            self.composer_modal_scope(cx),
        );
        self.open_attachment_picker_with(
            |cx| {
                let (picked, weak, mut cx) = (open(cx), cx.weak_entity(), cx.to_async());
                async move {
                    let path = picked.await?.into_iter().next()?;
                    let _ = weak.update(&mut cx, |ws, cx| {
                        if (ws.live.connection_generation, ws.composer_modal_scope(cx)) != origin {
                            return;
                        }
                        if let Some(text) = path.to_str().and_then(folder_reference) {
                            ws.insert_into_draft(&text, InsertAt::Caret, None, cx);
                        } else {
                            let title = strings::DESKTOP_ATTACH_FAILED;
                            ws.push_toast(title, None, ToastTone::Warning);
                        }
                        cx.notify();
                    });
                    // The folder travels as a reference, so nothing is left to upload.
                    None
                }
            },
            cx,
        );
    }

    /// Inserts a reference at the caret of the visible composer, as the Link and Folder rows do.
    pub(crate) fn insert_reference(&mut self, text: &str, window: &mut Window, cx: &mut C<'_>) {
        self.insert_into_draft(text, InsertAt::Caret, Some(window), cx);
        cx.notify();
    }

    /// Appends a block (such as copied console logs) at the end of the visible draft without
    /// sending. Returns `false` when the visible group chat message box is locked.
    pub(crate) fn insert_block(&mut self, text: &str, window: &mut Window, cx: &mut C<'_>) -> bool {
        let ok = self.insert_into_draft(text, InsertAt::End, Some(window), cx);
        cx.notify();
        ok
    }

    /// Inserts `text` as one undoable edit into the visible composer (1:1 or unlocked group room),
    /// keeping any selected text, then syncs the draft. Refuses with a toast when a group room
    /// message box is locked so text never leaks into the hidden 1:1 draft behind it.
    fn insert_into_draft(
        &mut self,
        text: &str,
        at: InsertAt,
        mut window: Option<&mut Window>,
        cx: &mut C<'_>,
    ) -> bool {
        if self.front_pane(cx).is_some() {
            return self
                .on_front(cx, |chat, cx| chat.insert_into_draft(text, at, window, cx))
                .unwrap_or(false);
        }
        if !self.chat_current(cx) {
            return false;
        }
        let Some(target) = resolve_target(self) else {
            self.push_toast(
                "Cannot insert into chat",
                Some("The open group chat message box is locked.".to_owned()),
                ToastTone::Warning,
            );
            return false;
        };
        let (input, is_room) = match target {
            Target::Main => (self.composer_input.clone(), false),
            Target::Room(input) => (input, true),
        };
        match at {
            InsertAt::Caret => {
                insert_reference_at_caret(&input, text, window.as_deref_mut(), cx);
            }
            InsertAt::End => {
                input.update(cx, |inp, cx| {
                    let caret = inp.text().len();
                    let before = inp.text()[..caret].chars().next_back();
                    let lead = before.is_some_and(|c| c != '\n').then_some("\n");
                    let insert = [lead.unwrap_or_default(), text].concat();
                    inp.set_cursor_offset(caret, cx);
                    inp.insert_undoable(&insert, window.as_deref(), cx);
                });
            }
        }
        let next = input.read(cx).text().to_owned();
        if is_room {
            input.update(cx, |_, cx| cx.emit(ComposerInputEvent::Changed(next)));
            if let Some(window) = window {
                focus_target(self, Target::Room(input), window, cx);
            }
        } else {
            workspace_panes::on_composer_changed(self, &next, cx);
            self.focus_composer_opt(window, cx);
        }
        true
    }

    /// Identifies the displayed chat so dialogs and pickers never act on another one.
    fn composer_modal_scope(&self, cx: &App) -> Option<String> {
        if let Some(pane) = self.front_pane(cx) {
            return Some(format!("pane:{}", pane.entity_id()));
        }
        draft_store::displayed_view_id(self)
            .map(|v| v.to_string())
            .or_else(|| self.shell.active_tab().map(|t| t.id.clone()))
            .or_else(|| self.workspace.active_session_id.clone())
    }

    fn close_composer_modal(&mut self, cx: &mut C<'_>) -> bool {
        let was = self.workspace.composer.menu_ui.modal;
        if was == ComposerModal::Url && self.rename.is_none() {
            self.rename_input.update(cx, clear_rename_input);
        }
        self.apply_attach(AttachAction::CloseDialog);
        was != ComposerModal::None
    }

    /// Closes the open attach dialog, leaving the draft alone; returns `true` if one was open.
    pub fn dismiss_composer_modal(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.composer.menu_ui.modal == ComposerModal::None {
            return false;
        }
        let _ = self.close_composer_modal(cx);
        crate::menu_gate::restore_dialog_opener(self, window, cx);
        cx.notify();
        true
    }

    /// Claims `event` while an attach dialog is open: Escape closes it, Enter submits a URL.
    ///
    /// Other keys keep propagating because stopping them would block text entry in the dialog.
    pub fn handle_composer_modal_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.composer.menu_ui.modal == ComposerModal::None {
            return false;
        }
        let m = event.keystroke.modifiers;
        let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
        if plain && !event.is_held {
            match event.keystroke.key.as_str() {
                "escape" => _ = self.dismiss_composer_modal(Some(window), cx),
                "enter" => self.submit_url_dialog(Some(window), cx),
                _ => return true,
            }
            cx.stop_propagation();
        }
        true
    }

    /// Mounts the open attach dialog over `root`, closing it first if the chat changed.
    pub fn attach_composer_modal(
        &mut self,
        root: Div,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let modal = self.workspace.composer.menu_ui.modal;
        if modal == ComposerModal::None {
            return root;
        }
        if self.workspace.composer.menu_ui.modal_scope != self.composer_modal_scope(cx) {
            let _ = self.dismiss_composer_modal(None, cx);
            return root;
        }
        let weak = cx.weak_entity();
        let scope = self.composer_modal_scope(cx);
        let on_action = move |action, window: &mut Window, cx: &mut App| {
            if let ComposerAction::Attach(action) = action {
                let _ = weak.update(cx, |ws, cx| {
                    if ws.composer_modal_scope(cx) == scope
                        && ws.workspace.composer.menu_ui.modal == modal
                    {
                        ws.handle_attach_action(action, Some(window), cx);
                    }
                });
            }
        };
        if modal == ComposerModal::Snippets {
            return root.children(render_snippets_dialog(theme, on_action));
        }
        // Capture ahead of the shared input, which would consume Enter and Escape itself.
        let field = div()
            .w_full()
            .capture_key_down(cx.listener(|ws, event: &KeyDownEvent, window, cx| {
                let composing = ws.rename_input.read(cx).marked_range().is_some();
                if !composing && matches!(event.keystroke.key.as_str(), "enter" | "escape") {
                    let _ = ws.handle_composer_modal_key(event, window, cx);
                }
            }))
            .child(self.rename_input.clone())
            .into_any_element();
        let value = self.rename_input.read(cx).text().to_owned();
        root.children(render_url_dialog(field, &value, theme, on_action))
    }
}

#[cfg(test)]
#[path = "composer_menu_glue_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "composer_menu_glue_spellcheck_tests.rs"]
mod spellcheck_tests;
