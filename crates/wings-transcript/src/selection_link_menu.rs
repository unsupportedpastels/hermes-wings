//! Transcript link context-menu validation, capabilities, and row builder.
//!
//! Matches Hermes Desktop `584faaea` `app-context-menu.tsx:52,147-149,296-299,374-407`
//! while keeping scheme checks aligned with `wings_platform::open_url_safely`
//! (`http://`, `https://`, and strictly validated `mailto:` only; `javascript:`,
//! `file:`, `data:`, and malformed `mailto://` stay rejected).

use wings_i18n::generated::strings;
use wings_icons::generated::Icon;

use crate::link_card_parts::is_http_url;
use crate::model::TranscriptAction;
use crate::selection::TranscriptSelection;

/// Host-supplied capabilities governing optional transcript link context-menu rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkMenuCaps {
    /// Whether the in-app browser pane is available (false on HUD or gated-off backends).
    pub open_in_app: bool,
    /// Whether the active gateway is remote (unlocks `Copy resolved URL` for loopback links).
    pub remote_gateway: bool,
}

impl Default for LinkMenuCaps {
    fn default() -> Self {
        Self {
            open_in_app: true,
            remote_gateway: false,
        }
    }
}

impl TranscriptSelection {
    /// Updates host capabilities used when building the link context menu.
    pub fn set_link_menu_caps(&self, caps: LinkMenuCaps) {
        self.0.borrow_mut().link_caps = caps;
    }

    pub(crate) fn link_menu_caps(&self) -> LinkMenuCaps {
        self.0.borrow().link_caps
    }
}

/// Returns `true` for a strictly validated `mailto:` URL without authority, whitespace,
/// control characters, quotes, angle brackets, backslashes, or backticks.
pub(crate) fn is_mailto_url(value: &str) -> bool {
    let Some(rest) = value
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("mailto:"))
        .map(|_| &value[7..])
    else {
        return false;
    };
    if rest.starts_with("//") || rest.starts_with('\\') {
        return false;
    }
    let path = rest.split(['?', '#']).next().unwrap_or("");
    if path.is_empty() {
        return false;
    }
    !value.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`')
    })
}

/// Returns `true` when `value` may appear in the transcript link context menu.
pub(crate) fn is_context_menu_link_url(value: &str) -> bool {
    is_http_url(value) || is_mailto_url(value)
}

/// Returns `true` for HTTP(S) URLs whose host is a loopback address (`localhost`,
/// `127.0.0.1`, `0.0.0.0`, or `::1`), matching `app-context-menu.tsx:52,147-149`.
pub(crate) fn is_loopback_http_url(url: &str) -> bool {
    if !is_http_url(url) {
        return false;
    }
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(after) = host_port.strip_prefix('[') {
        after.split_once(']').map_or("", |(h, _)| h)
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "0.0.0.0" | "::1"
    )
}

/// Descriptor for one link row in [`super::context_menu::build_context_menu`].
pub(super) struct LinkMenuRow {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) glyph: Icon,
    pub(super) action: TranscriptAction,
}

/// Returns link context-menu rows in Desktop's exact order (`app-context-menu.tsx:374-407`).
pub(super) fn link_menu_rows(url: &str, caps: LinkMenuCaps) -> Vec<LinkMenuRow> {
    let is_web = is_http_url(url);
    let show_resolved = is_web && caps.remote_gateway && is_loopback_http_url(url);
    let target = url.to_owned();
    let mut rows = Vec::with_capacity(4);
    if is_web && caps.open_in_app {
        rows.push(LinkMenuRow {
            id: "transcript-ctx-open-in-app",
            label: strings::CONTEXT_MENU_LINK_OPEN_IN_APP,
            glyph: Icon::Globe,
            action: TranscriptAction::OpenUrlInApp(target.clone()),
        });
    }
    rows.push(LinkMenuRow {
        id: "transcript-ctx-open-link",
        label: strings::CONTEXT_MENU_LINK_OPEN_EXTERNAL,
        glyph: Icon::ExternalLink,
        action: TranscriptAction::OpenUrlExternal(target.clone()),
    });
    rows.push(LinkMenuRow {
        id: "transcript-ctx-copy-link",
        label: strings::CONTEXT_MENU_LINK_COPY_URL,
        glyph: Icon::Copy,
        action: TranscriptAction::CopySelection(target.clone()),
    });
    if show_resolved {
        rows.push(LinkMenuRow {
            id: "transcript-ctx-copy-resolved-link",
            label: strings::CONTEXT_MENU_LINK_COPY_RESOLVED_URL,
            glyph: Icon::Copy,
            action: TranscriptAction::CopyResolvedUrl(target),
        });
    }
    rows
}
