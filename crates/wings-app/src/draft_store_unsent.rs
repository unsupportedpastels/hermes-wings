//! What `unsent_glue` needs from the file of drafts.
use super::*;

pub(super) fn persist_snapshot_clear(cx: &App, text: &str) -> bool {
    !text.trim().is_empty() || !crate::unsent_glue::write_failed(cx)
}

/// A failed final write must not silently close the editor.
pub(crate) fn restart_saved(cx: &mut App) -> bool {
    flush_sync_on_quit(cx);
    cx.try_global::<DraftStoreGlobal>().is_none_or(|g| {
        !g.dirty && g.flushed_seq.load(Ordering::Acquire) == g.latest_seq.load(Ordering::Acquire)
    })
}

/// All saved drafts.
pub(crate) fn snapshot(cx: &App) -> DraftStore {
    cx.try_global::<DraftStoreGlobal>()
        .map(|g| g.store.clone())
        .unwrap_or_default()
}

/// The saved draft `key`.
pub(crate) fn saved(key: &str, cx: &App) -> Option<String> {
    let drafts = cx.try_global::<DraftStoreGlobal>()?;
    drafts.store.get(key).map(str::to_owned)
}

/// Saves box texts that did not come from typing. An empty text removes the draft.
pub(crate) fn put_all(texts: Vec<(String, String)>, cx: &mut App) {
    if texts.is_empty() || !cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    let job = cx.update_global::<DraftStoreGlobal, _>(|g, _| {
        let mut changed = false;
        for (key, text) in &texts {
            changed |= g.store.get(key) != Some(text) && g.store.set(key, text);
        }
        changed.then(|| prepare_write_job(g)).flatten()
    });
    if let Some(job) = job {
        crate::unsent_glue::write_in_order(move || job.run(), cx);
    }
}

pub(super) fn split_draft_path(path: &Path) -> io::Result<(&Path, PathBuf)> {
    let raw = path.to_string_lossy();
    let (Some(name), Some(raw_parent)) = (path.file_name(), path.parent()) else {
        return Err(invalid_input("invalid drafts path"));
    };
    let parent = raw_parent.components().as_path();
    let bad_tail = raw.ends_with(['/', '\\']) || raw.ends_with("/.") || raw.ends_with("\\.");
    if raw.is_empty() || raw.contains('\0') || bad_tail || !parent.is_absolute() {
        return Err(invalid_input("invalid drafts path"));
    }
    Ok((parent, parent.join(name)))
}
