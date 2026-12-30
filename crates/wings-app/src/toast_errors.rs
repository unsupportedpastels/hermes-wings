//! What an error message says at first sight and what waits behind "Details"
//! (`store/notifications.ts`, `readableError`).

use wings_i18n::generated::strings as s;
use wings_protocol::transport::{GatewayFailureKind as Kind, gateway_failure_kind};
use wings_shell::model::{ToastItem, ToastTone};

/// Longer text is not read in a pop-up.
const SHORT: usize = 180;

/// Phrases in lower case, and what they mean to a person. The first match counts.
const KNOWN: [(&[&str], &str); 8] = [
    (
        &[
            "no space left on device",
            "not enough space",
            "database or disk is full",
            "enospc",
            "sqlite_full",
            "edquot",
            "disk quota exceeded",
            "disk full",
            "full disk",
        ],
        s::NOTIFICATIONS_ERRORS_DISK_FULL,
    ),
    (
        &["gateway_auth_failed"],
        s::NOTIFICATIONS_ERRORS_GATEWAY_AUTH_FAILED,
    ),
    (
        &["incorrect api key provided", "invalid_api_key"],
        s::NOTIFICATIONS_ERRORS_OPENAI_REJECTED_API_KEY,
    ),
    (
        &["neither voice_tools_openai_key nor openai_api_key is set"],
        s::NOTIFICATIONS_ERRORS_OPENAI_TTS_NEEDS_KEY,
    ),
    (
        &["elevenlabs_api_key not set"],
        s::NOTIFICATIONS_ERRORS_ELEVEN_LABS_NEEDS_KEY,
    ),
    (
        &["no stt provider available"],
        s::NOTIFICATIONS_ERRORS_NO_STT_PROVIDER,
    ),
    (
        &["method not allowed"],
        s::NOTIFICATIONS_ERRORS_METHOD_NOT_ALLOWED,
    ),
    (
        &["restart required:"],
        s::NOTIFICATIONS_ERRORS_CODE_SKEW_RESTART_REQUIRED,
    ),
];

fn meaning(raw: &str) -> Option<&'static str> {
    let kind = gateway_failure_kind(raw).map(|kind| match kind {
        Kind::NoReply => s::NOTIFICATIONS_ERRORS_GATEWAY_NO_REPLY,
        Kind::Disconnected => s::NOTIFICATIONS_ERRORS_GATEWAY_DISCONNECTED,
        Kind::ConnectionChanged => s::NOTIFICATIONS_ERRORS_GATEWAY_CONNECTION_CHANGED,
        Kind::NotConnected => s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED,
        Kind::Unreachable => s::NOTIFICATIONS_ERRORS_GATEWAY_UNREACHABLE,
        Kind::Restarting => s::NOTIFICATIONS_ERRORS_GATEWAY_RESTARTING,
    });
    let lower = raw.to_lowercase();
    let known = || {
        let has = |phrases: &[&str]| phrases.iter().any(|p| lower.contains(p));
        KNOWN.iter().find(|(p, _)| has(p)).map(|(_, copy)| *copy)
    };
    kind.or_else(known)
}

/// Puts `raw` on an error toast: its meaning, or itself when short, with the rest behind "Details".
pub(crate) fn explain(mut toast: ToastItem, raw: Option<String>) -> ToastItem {
    let Some(raw) = raw.filter(|r| !r.trim().is_empty()) else {
        return toast;
    };
    if !matches!(toast.tone, ToastTone::Danger | ToastTone::Warning) {
        toast.message = Some(raw);
        return toast;
    }
    let short = raw.chars().count() <= SHORT;
    let keep_named_attachment =
        toast.tone == ToastTone::Warning && short && raw.starts_with("Could not attach ");
    let translated = if keep_named_attachment {
        None
    } else {
        meaning(&raw)
    };
    toast.message = match translated {
        Some(copy) => Some(copy.to_owned()),
        None if short => {
            return ToastItem {
                message: Some(raw),
                ..toast
            };
        }
        None => None,
    };
    if toast.message.as_deref() == Some(raw.trim()) {
        return toast;
    }
    toast.with_detail(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(tone: ToastTone, raw: &str) -> (Option<String>, Option<String>) {
        let toast = explain(
            ToastItem::new("t", "Could not save", tone),
            Some(raw.into()),
        );
        (toast.message, toast.detail.map(|d| d.text))
    }

    #[test]
    fn an_error_says_what_it_means_and_keeps_its_own_words() {
        let short = "The name is taken.";
        assert_eq!(shown(ToastTone::Danger, short), (Some(short.into()), None));
        let raw = "OSError: [Errno 28] No space left on device: '/data/state.db'";
        let disk = s::NOTIFICATIONS_ERRORS_DISK_FULL.to_owned();
        assert_eq!(
            shown(ToastTone::Danger, raw),
            (Some(disk), Some(raw.into()))
        );
        let long = "x".repeat(SHORT + 1);
        assert_eq!(shown(ToastTone::Danger, &long), (None, Some(long.clone())));
        // What is no error is said as it is.
        assert_eq!(shown(ToastTone::Success, &long), (Some(long), None));
        let quiet = "Gateway request timed out; outcome unknown";
        let slow = s::NOTIFICATIONS_ERRORS_GATEWAY_NO_REPLY.to_owned();
        assert_eq!(
            shown(ToastTone::Danger, quiet),
            (Some(slow), Some(quiet.into()))
        );
    }

    #[test]
    fn warning_toasts_are_translated_like_danger_toasts() {
        let quiet = "Gateway request timed out; outcome unknown";
        let slow = s::NOTIFICATIONS_ERRORS_GATEWAY_NO_REPLY.to_owned();
        assert_eq!(
            shown(ToastTone::Warning, quiet),
            (Some(slow), Some(quiet.into()))
        );
        let disc = "Disconnected before reply; outcome unknown";
        let lost = s::NOTIFICATIONS_ERRORS_GATEWAY_DISCONNECTED.to_owned();
        assert_eq!(
            shown(ToastTone::Warning, disc),
            (Some(lost), Some(disc.into()))
        );
        // Pre-translated change wording keeps "not known whether" intact.
        let change = wings_protocol::core::plain_reason::CHANGE_TIMED_OUT;
        assert_eq!(
            shown(ToastTone::Warning, change),
            (Some(change.into()), None)
        );
        // Raw disk-full errors on warning toasts are translated, while short
        // per-file attachment notices keep the filename visible.
        let raw_disk = "OSError: [Errno 28] No space left on device: '/x'";
        assert_eq!(
            shown(ToastTone::Warning, raw_disk),
            (
                Some(s::NOTIFICATIONS_ERRORS_DISK_FULL.to_owned()),
                Some(raw_disk.into())
            )
        );
        let named = "Could not attach same.gif: disk full";
        assert_eq!(shown(ToastTone::Warning, named), (Some(named.into()), None));
    }
}
