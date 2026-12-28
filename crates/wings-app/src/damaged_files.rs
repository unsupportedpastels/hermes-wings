//! A settings or draft file that cannot be read is renamed, not overwritten, and the user is told
//! where the old one is. Hermes Desktop does the same with its list of machines.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::Context;
use serde_json::{Map, Value};
use wings_i18n::damaged_file as text;
use wings_shell::model::{ToastItem, ToastTone};

use crate::upstream::bridge_ops::themes::open_regular_readonly;
use crate::workspace::WingsWorkspace;

const ID: &str = "damaged-file:";

/// Files kept aside and not told yet.
static UNTOLD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn is_whole(path: &Path, max: u64) -> bool {
    let Ok((file, len)) = open_regular_readonly(path) else {
        return false;
    };
    let mut text = Vec::new();
    len <= max
        && file.take(max + 1).read_to_end(&mut text).is_ok()
        && text.len() as u64 <= max
        && serde_json::from_slice::<Map<String, Value>>(&text).is_ok()
}

/// Call before `path` is read for the first time or replaced. Renames the file when it holds
/// something that is not a JSON object of at most `max` bytes.
pub(crate) fn keep_aside(path: &Path, max: u64) -> Option<PathBuf> {
    let there = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && m.len() > 0);
    if !there || is_whole(path, max) {
        return None;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |t| t.as_millis());
    let name = path.file_name()?.to_str()?;
    let kept = (0..100)
        .map(|n| path.with_file_name(format!("{name}.corrupt-{}", now + n)))
        .find(|kept| fs::symlink_metadata(kept).is_err())?;
    fs::rename(path, &kept).ok()?;
    let mut untold = UNTOLD.lock().unwrap_or_else(PoisonError::into_inner);
    untold.push(kept.clone());
    Some(kept)
}

/// Tells about files of this app's own folder, once.
pub(crate) fn sync(ws: &mut WingsWorkspace, _cx: &mut Context<WingsWorkspace>) {
    let mut untold = UNTOLD.lock().unwrap_or_else(PoisonError::into_inner);
    if untold.is_empty() || wings_protocol::credentials::os_keychain_denied() {
        return;
    }
    let files = std::mem::take(&mut *untold);
    drop(untold);
    for file in files {
        tell(ws, &file);
    }
}

fn tell(ws: &mut WingsWorkspace, file: &Path) {
    let id = format!("{ID}{}", file.display());
    let mut toast = ToastItem::new(&id, text::TITLE, ToastTone::Warning).staying();
    toast.message = Some(text::message(&file.display().to_string()));
    ws.shell.push_toast(toast);
}
