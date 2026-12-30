//! Type-to-focus and paste-to-focus routing for the active chat message box.
//!
//! Mirrors Hermes Desktop's `lib/keybinds/composer-focus-keys.ts`,
//! `app/hooks/use-keybinds.ts` (type-to-focus),
//! `app/chat/composer/paste-to-focus.ts` (paste-to-focus), and
//! `app/chat/composer/focus.ts` (`focusEditorWithCaret` / append-at-end):
//! - Unbound single-character printable key presses on non-editable chat chrome
//!   focus the active composer (main 1:1 composer, or the active unlocked
//!   canonical group-chat room composer) and append the character at the end of
//!   any existing draft, stopping propagation so the same press is never
//!   inserted a second time by the platform input handler.
//! - Surfaces that own the keyboard (dialogs, menus, overlays, terminal,
//!   secondary pages, inline message edit, locked/legacy group rooms, active IME
//!   composition, and any focused element that can take text — registered inputs
//!   via `wings_ui::text_focus`, `TextInput` key context, unmarked mounted
//!   widgets exposing `Cut`/`Delete`/`PasteAndMatchStyle`, or detached focus
//!   handles outside `ws.focus`) are left untouched.
//! - Other focused controls inside the workspace (buttons, tabs, links, rows,
//!   chips, sashes) keep `Space` and `Enter` (plus any key their own handler
//!   stops propagation for); unbound printable keys and paste route to the
//!   active composer, matching Desktop `composer-focus-keys.ts:183-201`.

use std::any::TypeId;
use std::path::PathBuf;

use gpui::{
    App, ClipboardEntry, Context, Entity, EntityInputHandler, Focusable, ImageFormat, KeyDownEvent,
    Window,
};
use wings_composer::ComposerInput;
use wings_protocol::core::attachments::MAX_IMAGE;
use wings_shell::model::NavDestination;

use crate::keymap::combo_from_keystroke;
use crate::keymap_glue::{is_available, is_recording, with_keymap};
use crate::keymap_run::is_composing;
use crate::workspace::WingsWorkspace as Ws;

type Cx<'a> = Context<'a, Ws>;

pub(crate) enum Target {
    Main,
    Room(Entity<ComposerInput>),
}

/// Returns the printable single scalar from `event` eligible for type-to-focus,
/// or `None` for modified chords (including macOS Option/Alt), control keys,
/// dead keys, and active/simulated IME input.
pub(crate) fn type_to_focus_char(event: &KeyDownEvent) -> Option<&str> {
    if event.prefer_character_input {
        return None;
    }
    let ks = &event.keystroke;
    let m = ks.modifiers;
    if m.platform || m.control || m.alt || m.function || ks.is_ime_in_progress() {
        return None;
    }
    let key = ks.key.as_str();
    if key.eq_ignore_ascii_case("dead")
        || key.eq_ignore_ascii_case("process")
        || key.eq_ignore_ascii_case("unidentified")
    {
        return None;
    }
    let text = ks.key_char.as_deref()?;
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    Some(text)
}

pub(super) fn focused_exposes_edit_action(window: &Window, cx: &App) -> bool {
    let cut = TypeId::of::<wings_composer::edit_menu::Cut>();
    let delete = TypeId::of::<wings_composer::edit_menu::Delete>();
    let paste_plain = TypeId::of::<wings_composer::edit_menu::PasteAndMatchStyle>();
    window.available_actions(cx).iter().any(|action| {
        let tid = action.as_any().type_id();
        tid == cut || tid == delete || tid == paste_plain
    })
}

/// Returns `true` when `window`'s current focus can accept text input or lies
/// outside the rendered workspace tree (fail-closed for unknown/detached hosts).
///
/// Mirrors Desktop's `isEditableTarget` (`lib/keybinds/combo.ts:272-279`) plus
/// a conservative safety net because stock GPUI 0.3.0 keeps `focused_text_input`
/// private:
/// 1. Explicit weak-handle registry (`ComposerInput`, `CodeEditor`,
///    `SecretField`, terminal `Pane`, embedded `NativeView`) and `"TextInput"`
///    key context (`RenameDraft`, pending `SteerInput`).
/// 2. Detached/unmounted/foreign handles not contained by `ws.focus`.
/// 3. Any unmarked mounted widget exposing `Cut`, `Delete`, or
///    `PasteAndMatchStyle` (none of which are bound on `ws.focus`).
pub(super) fn focused_takes_text(ws: &Ws, window: &Window, cx: &Cx<'_>) -> bool {
    if wings_ui::text_focus::is_focused(window, cx) {
        return true;
    }
    let Some(focused) = window.focused(cx) else {
        return false;
    };
    if focused == ws.focus {
        return false;
    }
    // For a pane, the rows and buttons of its window are controls too.
    let chrome = ws.chat_owner.as_ref().map(|o| &o.chrome);
    if !ws.focus.contains_focused(window, cx)
        && !chrome.is_some_and(|c| c.contains_focused(window, cx))
    {
        return true;
    }
    focused_exposes_edit_action(window, cx)
}

/// Returns `true` when the active chat chrome can hand typing or pasting to the
/// composer without stealing input from an overlay, embedded page, terminal,
/// inline message edit, or a focused control that takes text.
pub(super) fn surface_allows(ws: &Ws, window: &Window, cx: &Cx<'_>, is_space: bool) -> bool {
    if ws.shell.active_nav != NavDestination::Chats
        || ws.show_connect()
        || ws.workspace.sidebar.search_focused
        || ws.prompts.shown.is_some()
        || ws.group_chats.is_renaming_room()
        || ws.switcher.is_active()
        || crate::narrow_glue::overview_sheet(ws)
        || crate::right_panel::terminal::has_focus(ws, window, cx)
        || crate::menu_gate::any_blocking_surface(ws, window, cx)
    {
        return false;
    }
    if let Some(focused) = window.focused(cx)
        && focused != ws.focus
        && ws.chat_owner.as_ref().is_none_or(|o| o.chrome != focused)
    {
        if focused_takes_text(ws, window, cx) {
            return false;
        }
        // Focused non-editable controls (buttons, tabs, links, rows, chips)
        // keep `Space` (and `Enter`, rejected by `type_to_focus_char`) so it
        // activates them rather than inserting into the composer.
        return !is_space;
    }
    true
}

pub(crate) fn resolve_target(ws: &Ws) -> Option<Target> {
    if let Some(room) = ws.group_chats.active_room.as_ref() {
        // Never leak typing or pasting into the hidden 1:1 composer behind an open room.
        let locked = !room.is_canonical
            || !room.journal_restored
            || room.sending
            || room.pending_send.is_some();
        if locked {
            return None;
        }
        return ws.group_chats.room_input().map(Target::Room);
    }
    Some(Target::Main)
}

pub(crate) fn focus_target(
    ws: &mut Ws,
    target: Target,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Entity<ComposerInput> {
    match target {
        Target::Main => {
            ws.focus_composer(window, cx);
            ws.composer_input.clone()
        }
        Target::Room(input) => {
            ws.pending_focus_root = false;
            ws.workspace.sidebar.search_focused = false;
            ws.workspace.composer.focused = false;
            let handle = input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            input
        }
    }
}

/// Focuses the active composer (main or unlocked canonical group room). When a
/// group room is open and locked, leaves focus untouched rather than focusing the
/// hidden 1:1 composer behind it.
pub(crate) fn focus_active(ws: &mut Ws, window: Option<&mut Window>, cx: &mut Cx<'_>) -> bool {
    let Some(target) = resolve_target(ws) else {
        return false;
    };
    if let Some(win) = window {
        focus_target(ws, target, win, cx);
    } else if matches!(target, Target::Main) {
        ws.workspace.sidebar.search_focused = false;
        ws.workspace.composer.focused = true;
    } else {
        return false;
    }
    cx.notify();
    true
}

/// Focuses the active composer (main or unlocked canonical group room) and
/// appends `text` at the end of its draft, emitting `ComposerInputEvent::Changed`.
pub(crate) fn focus_and_type(
    ws: &mut Ws,
    text: &str,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    let Some(target) = resolve_target(ws) else {
        return false;
    };
    let input = focus_target(ws, target, window, cx);
    input.update(cx, |input, cx| {
        let end = input.text().len();
        input.set_cursor_offset(end, cx);
        input.replace_text_in_range(None, text, window, cx);
    });
    cx.notify();
    true
}

/// Handles an unfocused, unbound printable key press by focusing the active
/// composer and appending its character at the end of the draft.
pub(crate) fn try_type_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    is_macos: bool,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    if is_composing(ws, window, cx) || is_recording(cx.entity_id(), ws.shell.active_nav, cx) {
        return false;
    }
    let Some(ch) = type_to_focus_char(event) else {
        return false;
    };
    let bound = combo_from_keystroke(&event.keystroke, is_macos).is_some_and(|combo| {
        with_keymap(cx, |map| {
            map.actions_for(&combo)
                .iter()
                // `keymap_run::try_key` skips `composer.focus` on `/` while any
                // non-root control is focused; let `/` reach the composer here
                // when `surface_allows` permits (matching Desktop's soft `/`).
                .any(|id| is_available(id, cx) && !(combo == "/" && id == "composer.focus"))
        })
    });
    if bound || !surface_allows(ws, window, cx, ch == " ") {
        return false;
    }
    if focus_and_type(ws, ch, window, cx) {
        window.prevent_default();
        cx.stop_propagation();
        return true;
    }
    false
}

fn strip_boundary_prefix(text: &str, token: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let at_start = i == 0;
        let boundary = at_start
            || text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '>' | ':' | ']' | ')'));
        if boundary && text[i..].starts_with(token) {
            i += token.len();
            continue;
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_boundary_suffix(text: &str, token: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with(token) {
            let after = &text[i + token.len()..];
            let boundary = after.is_empty()
                || after.chars().next().is_some_and(|c| {
                    c.is_whitespace()
                        || matches!(c, '<' | '[' | '(' | ')' | ':' | ';' | '.' | ',' | '!' | '?')
                });
            if boundary {
                i += token.len();
                continue;
            }
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Strips leaked terminal bracketed-paste wrappers and trailing repeated `~[[e`
/// artifacts (matching Hermes Desktop `lib/composer-input-sanitize.ts`).
fn sanitize_composer_input(text: &str) -> String {
    if text.is_empty() || !text.contains('~') {
        return text.to_owned();
    }
    let mut cleaned = text
        .replace("\x1b[200~", "")
        .replace("\x1b[201~", "")
        .replace("^[[200~", "")
        .replace("^[[201~", "");
    cleaned = strip_boundary_prefix(&cleaned, "[200~");
    cleaned = strip_boundary_suffix(&cleaned, "[201~");
    cleaned = strip_boundary_prefix(&cleaned, "00~");
    cleaned = strip_boundary_suffix(&cleaned, "01~");

    const MARKER: &str = "~[[e";
    let mut end = cleaned.len();
    let mut repeats = 0usize;
    while cleaned[..end].ends_with(MARKER) {
        end -= MARKER.len();
        repeats += 1;
    }
    if repeats >= 4 {
        if cleaned[..end].ends_with("[e") {
            end -= 2;
        } else if cleaned[..end].ends_with('[') {
            end -= 1;
        }
        cleaned.truncate(end);
    }
    cleaned
}

/// Matches Hermes Desktop's `DATA_IMAGE_URL_RE` (`^data:image/[\w.+-]+;base64,` CI).
fn is_data_image_url(text: &str) -> bool {
    let Some(rest) = text
        .get(..11)
        .filter(|p| p.eq_ignore_ascii_case("data:image/"))
        .map(|_| &text[11..])
    else {
        return false;
    };
    let Some(semi) = rest.find(';') else {
        return false;
    };
    let subtype = &rest[..semi];
    !subtype.is_empty()
        && subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
        && rest[semi + 1..]
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("base64,"))
}

fn extract_raster_images(entries: &[ClipboardEntry]) -> Vec<(&'static str, Vec<u8>)> {
    entries
        .iter()
        .filter_map(|entry| {
            let ClipboardEntry::Image(img) = entry else {
                return None;
            };
            if !wings_composer::context_menu::is_supported_raster(img) {
                return None;
            }
            let keep = match img.format {
                ImageFormat::Bmp => img.bytes.len(),
                _ => img.bytes.len().min(MAX_IMAGE + 1),
            };
            Some((img.format.mime_type(), img.bytes[..keep].to_vec()))
        })
        .collect()
}

/// Routes clipboard contents (files, raster images, and/or text with inline
/// `@url:`/`@file:`/`@folder:` promotion) to the active composer and focuses it.
/// Returns `true` when something was accepted.
pub(crate) fn try_paste(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    if is_composing(ws, window, cx) || !surface_allows(ws, window, cx, false) {
        return false;
    }
    let Some(target) = resolve_target(ws) else {
        return false;
    };
    let Some(item) = cx.read_from_clipboard() else {
        return false;
    };
    let paths: Vec<PathBuf> = item
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(ep) => Some(ep.paths().iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    if !paths.is_empty() {
        return match target {
            Target::Main => {
                ws.attach_paths(paths, cx);
                focus_target(ws, Target::Main, window, cx);
                cx.notify();
                true
            }
            Target::Room(input) => {
                if crate::workspace_mutations::group_chat_glue::stage_pasted_paths(ws, paths, cx) {
                    focus_target(ws, Target::Room(input), window, cx);
                    cx.notify();
                    true
                } else {
                    false
                }
            }
        };
    }

    let images = extract_raster_images(item.entries());
    let text = item
        .text()
        .map(|raw| sanitize_composer_input(raw.trim()))
        .filter(|cleaned| !cleaned.is_empty() && !is_data_image_url(cleaned));
    if images.is_empty() && text.is_none() {
        return false;
    }
    match target {
        Target::Main => {
            for (mime, bytes) in &images {
                crate::workspace_mutations::paste_image::stage_pasted_image(
                    ws,
                    mime,
                    bytes.clone(),
                    cx,
                );
            }
            let input = focus_target(ws, Target::Main, window, cx);
            if let Some(text) = text {
                let promoted = wings_composer::refs::promote_pasted_refs(&text);
                // Intentionally bypasses `paste_text::take` (3,000-char large-paste
                // attachment): Desktop `paste-to-focus.ts:46` dispatches
                // `requestComposerInsert(..., { mode: 'inline' })`, which calls
                // `paintDraft` directly (`use-composer-draft.ts:273-301, 389-395`)
                // and only runs `shouldConvertPasteToAttachment` on focused paste.
                input.update(cx, |input, cx| {
                    input.paste_inline_at_end(&promoted, true, window, cx);
                });
            }
            cx.notify();
            true
        }
        Target::Room(input) => {
            // Group rooms currently stage only path-based uploads; avoid leaking
            // clipboard raster images into the hidden 1:1 composer.
            let Some(text) = text else {
                return false;
            };
            let promoted = wings_composer::refs::promote_pasted_refs(&text);
            // Same inline contract as `plugins/hermes-bots/room-composer-claim.ts:62-65`.
            let input = focus_target(ws, Target::Room(input), window, cx);
            input.update(cx, |input, cx| {
                input.paste_inline_at_end(&promoted, false, window, cx);
            });
            cx.notify();
            true
        }
    }
}

/// `KeyDownEvent` fallback for `Cmd/Ctrl+V` when app menus are not installed.
pub(crate) fn try_paste_key(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    if try_paste(ws, window, cx) {
        window.prevent_default();
        cx.stop_propagation();
        return true;
    }
    false
}
