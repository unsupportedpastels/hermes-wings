//! Atomic pre-enqueue validation shared by group-chat file drop, paste, and picker paths.
//!
//! Reuses `wings_protocol::groups::attachments::probe_attachment_file_nofollow` (which enforces
//! UTF-8/safe basenames, `lstat` + `O_NOFOLLOW | O_NONBLOCK`, inode stability, readability,
//! non-empty files, and `MAX_ATTACHMENT_BYTES`) so an invalid file, duplicate, count overflow, or
//! total-size overflow never uploads an earlier subset of the same batch. `prepare` reads every
//! file with `read_attachment_file_nofollow` on the worker before handing over the batch.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use wings_protocol::groups::attachments as ga;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FileId {
    #[cfg(unix)]
    Unix(u64, u64),
    Path(PathBuf),
}

fn file_id(path: &Path) -> FileId {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = fs::symlink_metadata(path) {
            return FileId::Unix(meta.dev(), meta.ino());
        }
    }
    FileId::Path(path.to_path_buf())
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

/// Validates `paths` atomically against regular-file, symlink, folder, readability, duplicate,
/// count (`MAX_ATTACHMENTS_PER_MESSAGE`), per-file size (`MAX_ATTACHMENT_BYTES`), and total
/// message size (`MAX_MESSAGE_ATTACHMENT_BYTES`) rules.
pub(super) fn validate_batch(
    paths: Vec<PathBuf>,
    staged_count: usize,
    staged_bytes: u64,
    queued: &VecDeque<(PathBuf, u64)>,
) -> Result<Vec<(PathBuf, u64)>, String> {
    let existing: HashSet<FileId> = queued.iter().map(|(p, _)| file_id(p)).collect();
    let queued_bytes: u64 = queued.iter().map(|(_, n)| *n).sum();

    let mut seen_batch: HashSet<FileId> = HashSet::new();
    let mut accepted: Vec<(PathBuf, u64)> = Vec::with_capacity(paths.len());
    let mut batch_bytes: u64 = 0;

    for path in paths {
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => return Err(format!("could not read {}: {e}", display_name(&path))),
        };
        let ft = meta.file_type();
        if ft.is_dir() {
            return Err(format!(
                "{}: choose a regular file, not a folder",
                display_name(&path)
            ));
        }
        if !ft.is_file() {
            return Err(format!(
                "{}: choose a regular file, not a link",
                display_name(&path)
            ));
        }
        let len = ga::probe_attachment_file_nofollow(&path).map_err(|e| e.to_string())?;
        let id = file_id(&path);
        if existing.contains(&id) || !seen_batch.insert(id) {
            continue;
        }
        batch_bytes = batch_bytes.saturating_add(len);
        accepted.push((path, len));
    }

    if accepted.is_empty() {
        return Err("file is already queued".to_owned());
    }
    let used_count = staged_count + queued.len();
    if used_count + accepted.len() > ga::MAX_ATTACHMENTS_PER_MESSAGE {
        return Err("too many attachments in one message".to_owned());
    }
    let total_bytes = staged_bytes
        .saturating_add(queued_bytes)
        .saturating_add(batch_bytes);
    if total_bytes > ga::MAX_MESSAGE_ATTACHMENT_BYTES as u64 {
        return Err("exceeds per-message total size limit".to_owned());
    }
    Ok(accepted)
}

/// Validate and encode a bounded batch on the worker before any RPC. The
/// sequential uploader sends these exact bytes, not a second read of each path.
pub(super) fn prepare(
    paths: VecDeque<(PathBuf, u64)>,
    profile: &str,
    room_id: &str,
) -> Result<VecDeque<serde_json::Value>, String> {
    use crate::workspace_mutations::guess_mime_for_path;
    paths
        .into_iter()
        .map(|(path, len)| {
            let (name, bytes) = ga::read_attachment_file_nofollow(&path)
                .map_err(|e| format!("{}: {e}", display_name(&path)))?;
            if bytes.len() as u64 != len {
                return Err(format!("{name}: file size changed"));
            }
            let mime = guess_mime_for_path(&path);
            let upload = ga::AttachmentUpload {
                room_id,
                upload_id: &wings_protocol::groups::new_group_uuid(),
                kind: ga::AttachmentKind::from_mime(mime),
                name: &name,
                mime,
                data: &bytes,
            };
            ga::build_attachment_upload_params(Some(profile), &upload)
                .map_err(|e| format!("{name}: {e}"))
        })
        .collect()
}
