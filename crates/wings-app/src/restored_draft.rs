//! "Restored your unsent message" over a new chat that took over from one that is gone.
//!
//! Keeps a single saved copy on disk: once moved to `wings-unsent` via `unsent_glue::save`,
//! `<agent>:<gone chat>` is removed from `wings-drafts.json` via `put_all` (same ordered write
//! queue). Undo writes the text back with `put_all` first, then empties the box and updates
//! `wings-unsent`.

use super::*;

fn gone_key(profile: &str, from: &str) -> String {
    format!("{}:{from}", norm_profile(profile))
}

/// Rescues any gone-chat draft whose transition raced ahead of `restore_live_draft`, hands off
/// restored drafts from `DraftStore` into `wings-unsent` (deleting the old key afterwards so only
/// one copy exists), clears metadata once the message is no longer present/in-flight, and toggles
/// the inline notice for the displayed chat.
pub(super) fn sync(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let view = displayed_view_id(ws);
    let allow_io = ws.options.state_preset.is_none();

    let pending_rescue: Vec<(u64, String, String)> = cx
        .try_global::<Pcg>()
        .map(|g| {
            g.0.tabs
                .iter()
                .filter_map(|t| Some((t.view_id, t.profile.clone(), t.gone_from.clone()?)))
                .collect()
        })
        .unwrap_or_default();
    for (tid, profile, from) in pending_rescue {
        let mut adopted = false;
        if allow_io {
            with_tab(tid, cx, |t| t.gone_from = None);
            ensure_global(None, cx);
            let key = gone_key(&profile, &from);
            if let Some(text) = saved(&key, cx).filter(|s| !s.trim().is_empty()) {
                adopted = cx.has_global::<Pcg>()
                    && cx.update_global::<Pcg, _>(|g, _| {
                        g.0.adopt_saved_gone_draft(tid, from.clone(), text.clone())
                    });
                let is_shown = cx
                    .try_global::<Pcg>()
                    .is_some_and(|g| tab_for_view(&g.0, view).is_some_and(|t| t.view_id == tid));
                if adopted && is_shown {
                    ws.live_draft = Some((ws.live.connection_generation, tid, text.clone()));
                    ws.workspace.composer.text = text;
                    ws.sync_composer_input(cx);
                }
            }
        }
        if !adopted && crate::chat_search::take_ref_open_view(ws, tid) {
            ws.push_toast(
                wings_i18n::generated::strings::DESKTOP_SESSION_OPEN_FAILED,
                Some(from),
                wings_shell::model::ToastTone::Danger,
            );
        }
    }

    let can_journal = allow_io
        && crate::unsent_glue::is_active(cx)
        && cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.owner().is_some());
    if can_journal {
        let to_move: Vec<(u64, String)> = cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter_mut()
                .filter_map(|tab| {
                    let from = tab
                        .restored_draft
                        .as_ref()
                        .filter(|r| !r.moved)?
                        .from
                        .clone();
                    tab.own_draft_key();
                    Some((tab.view_id, gone_key(&tab.profile, &from)))
                })
                .collect()
        });
        if !to_move.is_empty() {
            crate::unsent_glue::save(cx);
            let removals = to_move
                .iter()
                .map(|(_, key)| (key.clone(), String::new()))
                .collect();
            put_all(removals, cx);
            cx.update_global::<Pcg, _>(|g, _| {
                for (tid, _) in to_move {
                    if let Some(tab) = g.0.tabs.iter_mut().find(|t| t.view_id == tid)
                        && let Some(r) = &mut tab.restored_draft
                    {
                        r.moved = true;
                    }
                }
            });
        }
    }

    let spent: Vec<(u64, Option<String>)> = cx
        .try_global::<Pcg>()
        .map(|g| {
            g.0.tabs
                .iter()
                .filter_map(|tab| {
                    let r = tab.restored_draft.as_ref()?;
                    g.0.restored_draft_spent(tab).then(|| {
                        let remove =
                            (!r.moved && allow_io).then(|| gone_key(&tab.profile, &r.from));
                        (tab.view_id, remove)
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if !spent.is_empty() {
        let mut removals = Vec::new();
        for (tid, remove) in spent {
            with_tab(tid, cx, |tab| tab.restored_draft = None);
            if let Some(key) = remove {
                removals.push((key, String::new()));
            }
        }
        if !removals.is_empty() {
            put_all(removals, cx);
        }
    }

    let shown = cx
        .try_global::<Pcg>()
        .and_then(|g| tab_for_view(&g.0, view))
        .is_some_and(|tab| {
            tab.restored_draft
                .as_ref()
                .is_some_and(|r| !r.dismissed && tab.has_visible_restored_work())
        });
    let ui = &mut ws.workspace.composer.status_ui;
    if ui.restored != shown {
        ui.restored = shown;
        cx.notify();
    }
}

fn with_tab<R>(view: u64, cx: &mut C<'_>, change: impl FnOnce(&mut Tab) -> R) -> Option<R> {
    cx.has_global::<Pcg>().then_some(())?;
    cx.update_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter_mut().find(|tab| tab.view_id == view);
        tab.map(change)
    })
}

/// Undo, or only closing the notice.
pub(crate) fn act(ws: &mut WingsWorkspace, undo: bool, cx: &mut C<'_>) {
    // The tab may not have the latest keystrokes yet.
    flush_live_draft(ws, false, cx);
    let Some(view) = displayed_view_id(ws) else {
        return;
    };
    if undo {
        let restore = cx.try_global::<Pcg>().and_then(|g| {
            let tab = g.0.tabs.iter().find(|t| t.view_id == view)?;
            let r = tab.restored_draft.as_ref()?;
            tab.can_undo_restored_draft()
                .then(|| (gone_key(&tab.profile, &r.from), r.text.clone()))
        });
        if let Some((key, text)) = restore {
            // Write back to `<agent>:<from>` first, then empty the box and journal.
            if ws.options.state_preset.is_none() && !text.trim().is_empty() {
                ensure_global(None, cx);
                put_all(vec![(key, text)], cx);
            }
            with_tab(view, cx, Tab::undo_restored_draft);
            set_live_draft_snapshot(ws, Some(view), String::new(), cx);
            ws.sync_live_attachment_chips(cx);
            crate::unsent_glue::save(cx);
        } else {
            with_tab(view, cx, Tab::undo_restored_draft);
        }
    } else {
        with_tab(view, cx, |tab| {
            if let Some(restored) = &mut tab.restored_draft {
                restored.dismissed = true;
            }
        });
    }
    ws.workspace.composer.status_ui.restored = false;
    cx.notify();
}

#[cfg(test)]
#[path = "restored_draft_tests.rs"]
mod tests;
