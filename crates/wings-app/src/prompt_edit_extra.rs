//! Shared-composer completions (`/` `@` `:`) and file drag-and-drop for the inline prompt edit
//! bubble (`apps/desktop/src/components/assistant-ui/thread/user-edit-composer.tsx`).
//!
//! Large plain-text pastes intentionally remain inline here: pinned Desktop `584faae` only wires
//! `shouldConvertPasteToAttachment` / `onAttachPastedText` on the main composer
//! (`apps/desktop/src/app/chat/composer/index.tsx:1036`), not `user-edit-composer.tsx:666-688`.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, BorrowAppContext, Div, EntityId, ExternalPaths, Focusable, InteractiveElement,
    ParentElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_composer::EmojiNames;
use wings_composer::model::{ComposerAction, ComposerState};
use wings_composer::view::completion_popover::{completion_key_handler, render_completion_popover};
use wings_protocol::core::{Attachment, Phase};
use wings_ui::Theme;

use super::{Cx, Edit, MAX_ADDED_IMAGES, Ws, close_edit, redraw_chat};
use crate::completion_lookup::{PAUSE, emoji_names, question};
use crate::composer_menu_glue::{PickFuture, insert_reference_at_caret};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{displayed_tab, focus_displayed_view_guard, restore_view_guard};
use crate::prompt_suggestion_glue::slash_at_glue::{
    project_completion_catalogs, sync_completion_catalogs,
};
use crate::right_panel::files::drag::{accept_with, outlined};
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_mutations::paste_image::thumbs;

pub(super) struct EditImage {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) data: Attachment,
}

impl Drop for EditImage {
    fn drop(&mut self) {
        thumbs::release_edit_image(self.id);
    }
}

pub(super) fn new_completions() -> ComposerState {
    ComposerState {
        help_hidden: true,
        ..ComposerState::default()
    }
}

pub(super) fn add_image(
    ws: &mut Ws,
    source: EntityId,
    mime: &str,
    bytes: Vec<u8>,
    cx: &mut Cx<'_>,
) {
    let ext = mime.strip_prefix("image/").unwrap_or("png");
    let ext = if ext == "jpeg" { "jpg" } else { ext };
    let p = &mut ws.prompts;
    let Some(edit) = p.shown.and_then(|v| p.edits.get_mut(&v)) else {
        return;
    };
    if p.input.entity_id() != source || bytes.is_empty() || edit.images.len() >= MAX_ADDED_IMAGES {
        return;
    }
    p.images_named += 1;
    let name = format!("pasted-image-{}.{ext}", p.images_named);
    edit.attach(name.clone(), Attachment::Bytes { name, data: bytes }, cx);
    cx.notify();
}

fn append_paths(edit: &mut Edit, paths: &[PathBuf], cx: &mut Cx<'_>) -> bool {
    let room = MAX_ADDED_IMAGES.saturating_sub(edit.images.len());
    let mut added = false;
    for path in paths.iter().take(room) {
        let Some(name) = path.file_name().filter(|n| !n.is_empty()) else {
            continue;
        };
        edit.attach(
            name.to_string_lossy().into_owned(),
            Attachment::Path(path.clone()),
            cx,
        );
        added = true;
    }
    added
}

/// A pick follows the edit through chat changes, but not Cancel → reopen.
pub(super) fn add_picked(
    ws: &mut Ws,
    open: impl FnOnce(&mut Cx<'_>) -> PickFuture,
    cx: &mut Cx<'_>,
) {
    let p = &mut ws.prompts;
    let Some(view) = p.shown else { return };
    let Some(edit) = p.edits.get_mut(&view) else {
        return;
    };
    let instance = edit.instance;
    edit.picking = true;
    let picked = open(cx);
    cx.spawn(async move |weak, cx| {
        let paths = picked.await.unwrap_or_default();
        let _ = weak.update(cx, |ws, cx| {
            let p = &mut ws.prompts;
            let Some(edit) = p.edits.get_mut(&view).filter(|e| e.instance == instance) else {
                return;
            };
            edit.picking = false;
            let added = append_paths(edit, &paths, cx);
            p.pending_focus |= p.shown == Some(view);
            if added {
                redraw_chat(ws, cx);
            }
            cx.notify();
        });
    })
    .detach();
}

/// Attaches OS-dropped files to the shown inline edit bubble (never the main composer draft).
fn drop_paths(ws: &mut Ws, instance: EntityId, paths: &[PathBuf], cx: &mut Cx<'_>) {
    let Some(view) = ws.prompts.shown else {
        return;
    };
    let Some(edit) = ws
        .prompts
        .edits
        .get_mut(&view)
        .filter(|e| e.instance == instance)
    else {
        return;
    };
    if !append_paths(edit, paths, cx) {
        return;
    }
    ws.prompts.pending_focus = true;
    redraw_chat(ws, cx);
    cx.notify();
}

/// Inserts a dragged workspace file or line-range reference at the inline edit caret.
fn insert_reference(
    ws: &mut Ws,
    instance: EntityId,
    text: &str,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let Some(view) = ws.prompts.shown else {
        return;
    };
    if !ws
        .prompts
        .edits
        .get(&view)
        .is_some_and(|e| e.instance == instance)
    {
        return;
    }
    let input = ws.prompts.input.clone();
    insert_reference_at_caret(&input, text, Some(window), cx);
    let next = input.read(cx).text().to_owned();
    if let Some(edit) = ws.prompts.edits.get_mut(&view) {
        edit.text = next;
    }
    let _ = on_changed(ws, cx);
    let focus = input.read(cx).focus_handle(cx);
    window.focus(&focus, cx);
    redraw_chat(ws, cx);
    cx.notify();
}

/// Dismisses any open inline-edit completion popover and cancels pending gateway lookups.
pub(super) fn dismiss_completions(ws: &mut Ws, cx: &mut Cx<'_>) -> bool {
    ws.prompts.lookup = None;
    let Some(view) = ws.prompts.shown else {
        return false;
    };
    let Some(edit) = ws.prompts.edits.get_mut(&view) else {
        return false;
    };
    edit.completions.completion_answers.waiting = false;
    edit.completions.completion_answers.sent = false;
    let closed = edit.completions.dismiss_completions();
    ws.prompts
        .input
        .update(cx, |i, _| i.set_completion_open(false));
    if closed {
        ws.prompts.completion_gen = ws.prompts.completion_gen.wrapping_add(1);
    }
    closed
}

fn sync_emoji(
    edit: &mut Edit,
    caret: usize,
    fallback: &EmojiNames,
    on: bool,
    webapp_dir: Option<&std::path::Path>,
    cx: &mut Cx<'_>,
) {
    if let EmojiNames::Ready(idx) = fallback {
        if !matches!(
            edit.completions.completion_answers.emoji,
            EmojiNames::Ready(_)
        ) {
            edit.completions.completion_answers.emoji = EmojiNames::Ready(Arc::clone(idx));
        }
        return;
    }
    emoji_names::follow_state(&mut edit.completions, caret, on, webapp_dir, cx);
}

fn refresh_completions(
    ws: &mut Ws,
    view: u64,
    caret: usize,
    schedule_lookup: bool,
    cx: &mut Cx<'_>,
) -> bool {
    let live = ws.is_live_mode() && cx.has_global::<Pcg>();
    let displayed = displayed_view_id(ws);
    let online = live
        && cx.try_global::<Pcg>().is_some_and(|g| {
            displayed_tab(&g.0, displayed).is_some_and(|tab| g.0.phase_for(tab) == Phase::Online)
        });
    let emoji_on = !live
        || cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.reactions.enabled());
    if !live {
        sync_completion_catalogs(ws);
    }
    let fallback_slash = ws.workspace.composer.slash_catalog.clone();
    let fallback_at = ws.workspace.composer.at_catalog.clone();
    let fallback_emoji = ws.workspace.composer.completion_answers.emoji.clone();
    let webapp_dir = ws.options.webapp_dir.clone();

    let Some(edit) = ws.prompts.edits.get_mut(&view) else {
        return false;
    };
    let instance = edit.instance;
    let before_open = edit.completions.completion_open;
    let before_selected = edit.completions.completion_selected;
    let before_waiting = edit.completions.completion_answers.waiting;
    let before_items = edit.completions.completion_items.clone();

    edit.completions.text.clone_from(&edit.text);
    if live {
        let g = cx.global::<Pcg>();
        let mut answered_slash = false;
        if let Some(tab) = displayed_tab(&g.0, displayed) {
            answered_slash = tab.slash.answered().is_some();
            project_completion_catalogs(&g.0, tab, &mut edit.completions);
        }
        if !answered_slash
            && edit.completions.slash_catalog.is_empty()
            && !fallback_slash.is_empty()
        {
            edit.completions.slash_catalog = fallback_slash;
        }
    } else {
        edit.completions.slash_catalog = fallback_slash;
        edit.completions.at_catalog = fallback_at;
    }

    sync_emoji(
        edit,
        caret,
        &fallback_emoji,
        emoji_on,
        webapp_dir.as_deref(),
        cx,
    );

    let asked = if schedule_lookup {
        let asked = question(&edit.completions, caret).filter(|_| online);
        let answers = &mut edit.completions.completion_answers;
        (answers.waiting, answers.sent) = (asked.is_some(), false);
        asked
    } else {
        None
    };

    let _ = edit.completions.refresh_completions(caret);
    let after_open = edit.completions.completion_open;
    let list_changed =
        before_open != after_open || before_items != edit.completions.completion_items;
    let visual_changed = list_changed
        || before_selected != edit.completions.completion_selected
        || before_waiting != edit.completions.completion_answers.waiting;

    if list_changed {
        ws.prompts.completion_gen = ws.prompts.completion_gen.wrapping_add(1);
    }
    if schedule_lookup {
        ws.prompts.lookup = asked.map(|trigger| {
            cx.spawn(async move |ws, cx| {
                cx.background_executor().timer(PAUSE).await;
                let _ = ws.update(cx, |ws, cx| ask(ws, instance, trigger, cx));
            })
        });
    }
    ws.prompts
        .input
        .update(cx, |i, _| i.set_completion_open(after_open));
    visual_changed
}

/// Refreshes inline-edit completions and debounced gateway queries after text changes.
pub(super) fn on_changed(ws: &mut Ws, cx: &mut Cx<'_>) -> bool {
    let Some(view) = ws.prompts.shown else {
        return false;
    };
    let caret = ws.prompts.input.read(cx).cursor_offset();
    refresh_completions(ws, view, caret, true, cx)
}

/// Projects arriving gateway slash/mention answers onto the open inline edit popover.
pub(super) fn sync_from_client(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(view) = ws.prompts.shown else {
        return;
    };
    let active =
        ws.prompts.edits.get(&view).is_some_and(|e| {
            e.completions.completion_open || e.completions.completion_answers.waiting
        });
    if !active {
        return;
    }
    let caret = ws.prompts.input.read(cx).cursor_offset();
    if refresh_completions(ws, view, caret, false, cx) {
        redraw_chat(ws, cx);
    }
}

/// Updates an open inline-edit emoji popover once the shared emoji index finishes loading.
pub(super) fn on_emoji_loaded(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(view) = ws.prompts.shown else {
        return;
    };
    let Some(edit) = ws.prompts.edits.get_mut(&view) else {
        return;
    };
    edit.completions.completion_answers.emoji = emoji_names::known();
    if edit.completions.completion_open {
        let caret = ws.prompts.input.read(cx).cursor_offset();
        if refresh_completions(ws, view, caret, false, cx) {
            redraw_chat(ws, cx);
            cx.notify();
        }
    }
}

fn ask(ws: &mut Ws, instance: EntityId, trigger: char, cx: &mut Cx<'_>) {
    let Some(view) = ws.prompts.shown else {
        return;
    };
    let Some(text) = ws
        .prompts
        .edits
        .get(&view)
        .filter(|e| e.instance == instance)
        .map(|e| e.text.clone())
    else {
        return;
    };
    let displayed = displayed_view_id(ws);
    let caret = ws.prompts.input.read(cx).cursor_offset();
    // Save and restore the tab's normal draft so editing/canceling never disturbs it.
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let Some((at, before)) = focus_displayed_view_guard(c, displayed) else {
            return;
        };
        let saved = std::mem::take(&mut c.tabs[at].draft);
        c.tabs[at].draft = text;
        if trigger == '@' {
            c.complete_at(caret);
        } else {
            c.complete_slash();
        }
        c.tabs[at].draft = saved;
        restore_view_guard(c, before);
    });
    if let Some(edit) = ws.prompts.edits.get_mut(&view) {
        edit.completions.completion_answers.sent = true;
    }
    ws.project_client_now(cx);
    sync_from_client(ws, cx);
    cx.notify();
}

fn apply_action(
    ws: &mut Ws,
    instance: EntityId,
    list_gen: u64,
    action: ComposerAction,
    cx: &mut Cx<'_>,
) {
    if ws.prompts.input.read(cx).marked_range().is_some() || ws.prompts.completion_gen != list_gen {
        return;
    }
    let Some(view) = ws.prompts.shown else {
        return;
    };
    if !ws
        .prompts
        .edits
        .get(&view)
        .is_some_and(|e| e.instance == instance)
    {
        return;
    }
    match action {
        ComposerAction::MoveCompletion(delta) => {
            if let Some(edit) = ws.prompts.edits.get_mut(&view)
                && edit
                    .completions
                    .apply_action(ComposerAction::MoveCompletion(delta))
            {
                redraw_chat(ws, cx);
                cx.notify();
            }
        }
        ComposerAction::AcceptCompletion(idx) | ComposerAction::DescendCompletion(idx) => {
            let descend = matches!(action, ComposerAction::DescendCompletion(_));
            let Some((next_text, next_caret)) = ws.prompts.edits.get_mut(&view).and_then(|edit| {
                let cp = &mut edit.completions;
                let caret = cp
                    .completion_range
                    .as_ref()
                    .map_or(cp.completion_cursor, |r| r.end);
                let next_caret = if descend {
                    cp.descend_completion_at(idx)
                } else {
                    cp.accept_completion_at(idx, caret)
                }?;
                cp.pending_completion_caret = None;
                edit.text.clone_from(&cp.text);
                Some((cp.text.clone(), next_caret))
            }) else {
                return;
            };
            ws.prompts.input.update(cx, |input, cx| {
                input.set_completion_open(false);
                input.set_text_with_caret(next_text, next_caret, cx);
            });
            // Starters such as `@file:` or folders stay open and query the gateway immediately.
            let _ = refresh_completions(ws, view, next_caret, true, cx);
            redraw_chat(ws, cx);
            cx.notify();
        }
        ComposerAction::DismissCompletion => {
            if dismiss_completions(ws, cx) {
                redraw_chat(ws, cx);
                cx.notify();
            } else {
                close_edit(ws, true, cx);
            }
        }
        _ => {}
    }
}

/// Wraps the rendered inline edit bubble with file/reference drop targets, completion key
/// capture, and the shared deferred completion popover anchored above the bubble.
pub(super) fn wrap_bubble(ws: &Ws, edit: &Edit, theme: &Theme) -> Box<dyn FnOnce(Div) -> Div> {
    let weak = ws.prompts.weak.clone();
    let instance = edit.instance;
    let ring = theme.focus_ring();
    let drop_weak = weak.clone();
    let ref_weak = weak.clone();
    let theme_copy = *theme;

    let (keys, popover) = if edit.completions.completion_open {
        let list_gen = ws.prompts.completion_gen;
        let act_weak = weak;
        type OnAction = Rc<dyn Fn(ComposerAction, &mut Window, &mut App)>;
        let handler: OnAction = Rc::new(move |action, _, cx| {
            let _ = act_weak.update(cx, |ws, cx| {
                apply_action(ws, instance, list_gen, action, cx)
            });
        });
        let keys = completion_key_handler(&edit.completions, &handler);
        let popover = render_completion_popover(&edit.completions, theme, &handler);
        (Some(keys), popover)
    } else {
        (None, None)
    };

    Box::new(move |inner| {
        let inner = inner
            .when_some(keys, |el, keys| el.capture_key_down(keys))
            .drag_over::<ExternalPaths>(move |style, _, _, _| outlined(style, ring))
            .on_drop::<ExternalPaths>(move |paths, _, cx| {
                let files = paths.paths();
                if !files.is_empty() {
                    cx.stop_propagation();
                    let _ = drop_weak.update(cx, |ws, cx| drop_paths(ws, instance, files, cx));
                }
            });
        let inner = accept_with(inner, &theme_copy, ref_weak, move |ws, text, window, cx| {
            insert_reference(ws, instance, text, window, cx);
        });
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .when_some(popover, |el, pop| {
                el.child(div().flex_none().w_0().h_0().child(pop))
            })
            .child(inner)
    })
}
