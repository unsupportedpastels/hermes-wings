//! Saved notification-tray tokens: what was read (`seen_notifications`) and what was dismissed
//! (`dismissed_notifications`).

use super::*;

/// Preference key holding the tokens of announcements already read.
pub const SEEN_NOTIFICATIONS_KEY: &str = "seen_notifications";

fn parse_seen(obj: &Map<String, Value>) -> Vec<String> {
    obj.get(SEEN_NOTIFICATIONS_KEY)
        .and_then(|v| parse_id_list(v, Some(MAX_DISMISSED_NOTIFICATIONS)))
        .unwrap_or_default()
}
fn put(obj: &mut Map<String, Value>, key: &str, items: &[String]) {
    let cap = Some(MAX_DISMISSED_NOTIFICATIONS);
    let clean = sanitize_id_list(items.iter().map(String::as_str), cap);
    if clean.is_empty() {
        obj.remove(key);
    } else {
        obj.insert(key.to_owned(), json!(clean));
    }
}
/// Keeps `seen_notifications` when the other preferences are rewritten.
pub(super) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    put(obj, SEEN_NOTIFICATIONS_KEY, &parse_seen(prev));
}
/// Loads `(seen, dismissed)` tokens from `path`.
pub fn load_notification_ledger_from(path: &Path) -> (Vec<String>, Vec<String>) {
    read_prefs_object(path).map_or_else(Default::default, |o| {
        (parse_seen(&o), parse_dismissed_notifications(&o))
    })
}
/// Saves the seen and dismissed tokens to `path` in one write.
pub fn save_notification_ledger_to(
    path: &Path,
    seen: &[String],
    dismissed: &[String],
) -> io::Result<()> {
    update_prefs(path, |obj| {
        put(obj, SEEN_NOTIFICATIONS_KEY, seen);
        put(obj, DISMISSED_NOTIFICATIONS_KEY, dismissed);
    })
}
/// Loads `(seen, dismissed)` tokens from [`default_path`] (empty under isolation).
pub fn load_notification_ledger() -> (Vec<String>, Vec<String>) {
    default_path().map_or_else(Default::default, |p| {
        read_cached_prefs(&p).map_or_else(Default::default, |o| {
            (parse_seen(&o), parse_dismissed_notifications(&o))
        })
    })
}
/// Saves the seen and dismissed tokens in [`default_path`] (`false` under isolation).
pub fn save_notification_ledger(seen: &[String], dismissed: &[String]) -> bool {
    let (seen, dismissed) = (seen.to_vec(), dismissed.to_vec());
    default_path().is_some_and(|p| {
        enqueue_update(&p, SEEN_NOTIFICATIONS_KEY, SAVE_DEBOUNCE, move |obj| {
            put(obj, SEEN_NOTIFICATIONS_KEY, &seen);
            put(obj, DISMISSED_NOTIFICATIONS_KEY, &dismissed);
        })
        .is_ok()
    })
}
/// Loads persisted `dismissed_notifications` IDs from `path` (capped to newest 64).
pub fn load_dismissed_notifications_from(path: &Path) -> Vec<String> {
    read_prefs_object(path).map_or_else(Vec::new, |o| parse_dismissed_notifications(&o))
}
/// Atomically persists `dismissed_notifications` IDs to `path` (deduped, capped at 64).
pub fn save_dismissed_notifications_to(path: &Path, items: &[String]) -> io::Result<()> {
    let cap = Some(MAX_DISMISSED_NOTIFICATIONS);
    let clean = sanitize_id_list(items.iter().map(String::as_str), cap);
    update_prefs(path, |obj| {
        if clean.is_empty() {
            obj.remove(DISMISSED_NOTIFICATIONS_KEY);
        } else {
            obj.insert(DISMISSED_NOTIFICATIONS_KEY.to_owned(), json!(clean));
        }
    })
}
/// Loads `dismissed_notifications` from [`default_path`] (empty under isolation).
pub fn load_dismissed_notifications() -> Vec<String> {
    default_path().map_or_else(Vec::new, |p| {
        read_cached_prefs(&p).map_or_else(Vec::new, |o| parse_dismissed_notifications(&o))
    })
}
/// Saves `dismissed_notifications` in [`default_path`] (`false` under isolation).
pub fn save_dismissed_notifications(items: &[String]) -> bool {
    let clean = sanitize_id_list(
        items.iter().map(String::as_str),
        Some(MAX_DISMISSED_NOTIFICATIONS),
    );
    default_path().is_some_and(|p| {
        enqueue_update(&p, DISMISSED_NOTIFICATIONS_KEY, SAVE_DEBOUNCE, move |obj| {
            if clean.is_empty() {
                obj.remove(DISMISSED_NOTIFICATIONS_KEY);
            } else {
                obj.insert(DISMISSED_NOTIFICATIONS_KEY.to_owned(), json!(clean));
            }
        })
        .is_ok()
    })
}
/// Clears `dismissed_notifications` in [`default_path`] (`false` under isolation).
pub fn clear_dismissed_notifications() -> bool {
    save_dismissed_notifications(&[])
}
