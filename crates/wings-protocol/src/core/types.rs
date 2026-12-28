//! Pure protocol and UI-facing domain types shared by `core` and downstream crates.
use serde_json::Value;
use std::collections::HashMap;

/// Portal's name for a not-yet-named chat: tab strip, unsent provisional sidebar rows,
/// and rename placeholder.
pub const UNTITLED: &str = "Untitled chat";
/// Hermes Desktop's `sessionTitle` fallback: persisted sidebar rows, switcher, palette,
/// search hits, and row menus.
pub const UNTITLED_SESSION: &str = "Untitled session";

/// Summary of one subagent attached to a sidebar session row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentSummary {
    pub id: String,
    pub label: String,
    pub running: bool,
    pub failed: bool,
}

/// Live status indicator tone for an agent's virtual screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenTone {
    Live,
    Human,
    Other,
}

/// Matches Hermes Desktop's `isCustomAccent` (`/^#[\da-f]{6}$/i`,
/// `6ecdb1f5:apps/desktop/src/store/portal-accent.ts:27`).
pub fn is_custom_accent_hex(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Pure Portal accent identifier (mapped to theme colors in `wings-tokens` / UI crates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PortalAccent {
    #[default]
    Blue,
    Violet,
    Pink,
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
    Custom([u8; 3]),
}

impl PortalAccent {
    pub const ALL: [PortalAccent; 8] = [
        PortalAccent::Blue,
        PortalAccent::Violet,
        PortalAccent::Pink,
        PortalAccent::Red,
        PortalAccent::Orange,
        PortalAccent::Yellow,
        PortalAccent::Green,
        PortalAccent::Cyan,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Violet => "violet",
            Self::Pink => "pink",
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Cyan => "cyan",
            Self::Custom(_) => "custom",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Violet => "Violet",
            Self::Pink => "Pink",
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Cyan => "Cyan",
            Self::Custom(_) => "Custom",
        }
    }

    pub const fn is_custom(self) -> bool {
        matches!(self, Self::Custom(_))
    }

    pub const fn custom_rgb(self) -> Option<[u8; 3]> {
        match self {
            Self::Custom(rgb) => Some(rgb),
            _ => None,
        }
    }

    /// Parses a strict `#rrggbb` hex accent (case-insensitive, no whitespace).
    pub fn from_hex(raw: &str) -> Option<Self> {
        if !is_custom_accent_hex(raw) {
            return None;
        }
        let r = u8::from_str_radix(&raw[1..3], 16).ok()?;
        let g = u8::from_str_radix(&raw[3..5], 16).ok()?;
        let b = u8::from_str_radix(&raw[5..7], 16).ok()?;
        Some(Self::Custom([r, g, b]))
    }

    /// Parses an exact lowercase preset slug or a strict `#rrggbb` hex accent.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "blue" => Some(Self::Blue),
            "violet" => Some(Self::Violet),
            "pink" => Some(Self::Pink),
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "cyan" => Some(Self::Cyan),
            _ => Self::from_hex(raw),
        }
    }
}

impl std::fmt::Display for PortalAccent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Custom([r, g, b]) => write!(f, "#{r:02x}{g:02x}{b:02x}"),
            preset => f.write_str(preset.slug()),
        }
    }
}

impl serde::Serialize for PortalAccent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for PortalAccent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AccentVisitor;
        impl serde::de::Visitor<'_> for AccentVisitor {
            type Value = PortalAccent;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a lowercase Portal accent preset or #rrggbb hex string")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                PortalAccent::parse(v)
                    .ok_or_else(|| E::custom("expected Portal accent preset or #rrggbb"))
            }
        }
        deserializer.deserialize_str(AccentVisitor)
    }
}

/// Author role of a quoted reply target (`6ecdb1f5:store/reply-target.ts:16-21`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplyToAuthor {
    Assistant,
    User,
}

/// Quote-reply metadata persisted in `display_metadata.reply_to` and accepted by
/// `prompt.submit`, `session.submit`, and `prompt.replace_queued` (`6ecdb1f5:HADESK-838`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ReplyTo {
    pub author: ReplyToAuthor,
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_id: Option<u64>,
}

impl ReplyTo {
    /// Parses a raw `display_metadata.reply_to` object (`6ecdb1f5:parseReplyTo`).
    /// Returns `None` on malformed shapes or when both `message_id` and `row_id` are absent.
    pub fn parse(raw: &Value) -> Option<Self> {
        let obj = raw.as_object()?;
        let author = match obj.get("author").and_then(Value::as_str)? {
            "assistant" => ReplyToAuthor::Assistant,
            "user" => ReplyToAuthor::User,
            _ => return None,
        };
        let excerpt = obj.get("excerpt").and_then(Value::as_str)?.trim();
        if excerpt.is_empty() {
            return None;
        }
        let message_id = obj
            .get("message_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let row_id = obj.get("row_id").and_then(Value::as_u64);
        if message_id.is_none() && row_id.is_none() {
            return None;
        }
        Some(Self {
            author,
            excerpt: excerpt.to_owned(),
            message_id,
            row_id,
        })
    }
}

/// JSON-RPC method name for connection-local presence reporting
/// (`6ecdb1f5:tui_gateway/contracts/liveness.py:181`).
pub const CLIENT_ACTIVITY_METHOD: &str = "client.activity";
/// Maximum number of session IDs accepted per `client.activity` report.
pub const CLIENT_ACTIVITY_MAX_SESSIONS: usize = 16;
/// Maximum character length of one session ID in a `client.activity` report.
pub const CLIENT_ACTIVITY_MAX_SESSION_ID_LEN: usize = 256;

/// Idle-clock source for `client.activity` (`6ecdb1f5:ClientActivityParams.basis`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientActivityBasis {
    System,
    Page,
}

/// Parameters for `client.activity` (`6ecdb1f5:tui_gateway/contracts/liveness.py:162-179`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClientActivityParams {
    pub sessions: Vec<String>,
    pub idle_seconds: f64,
    pub basis: ClientActivityBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_alert: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub away: bool,
}

impl ClientActivityParams {
    /// Validates the upstream wire bounds (`sessions` len/item length, finite `idle_seconds >= 0`).
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.sessions.len() > CLIENT_ACTIVITY_MAX_SESSIONS {
            return Err("Too many session IDs in client.activity.");
        }
        if self
            .sessions
            .iter()
            .any(|s| s.is_empty() || s.chars().count() > CLIENT_ACTIVITY_MAX_SESSION_ID_LEN)
        {
            return Err("Invalid session ID length in client.activity.");
        }
        if !self.idle_seconds.is_finite() || self.idle_seconds < 0.0 {
            return Err("idle_seconds must be a finite non-negative number.");
        }
        Ok(())
    }
}

/// Only native paths and bytes explicitly selected by the user are accepted.
#[derive(Clone)]
pub enum Attachment {
    Path(std::path::PathBuf),
    Bytes { name: String, data: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Setup,
    Connecting,
    Online,
    Lost,
}
#[derive(Clone, Debug, Default)]
pub struct SessionExtras {
    pub durable_id: String,
    pub unread: bool,
    pub archived: bool,
    pub source: String,
    pub created_at: f64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub project_id: Option<String>,
    pub parent_session_id: Option<String>,
    /// Pre-reset parent session id from `_reset_from` (keeps reset chats top-level).
    pub reset_from: Option<String>,
    /// Last row a branch took over from its parent (`fork_after_row_id`).
    pub fork_after: Option<u64>,
    pub is_internal_child: bool,
    pub lineage_ids: Vec<String>,
    pub delegating: usize,
    pub background: bool,
    pub subagents: Vec<SubagentSummary>,
    /// Loaded by "Load more" (`sessions_page.rs`), below the first page of the list.
    pub paged: bool,
    /// The chat has a title of its own; otherwise it is called by its first message.
    pub titled: bool,
    pub preview: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
}
#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub active_at: f64,
    pub busy: bool,
}

/// The default project folder setting, shared by every connection and changed from Settings.
pub type DefaultDirectory = std::sync::Arc<std::sync::RwLock<Option<String>>>;

// Captured when a draft is created, never looked up again at send time.
#[derive(Clone, PartialEq, Eq)]
pub struct ProjectDirectory {
    pub gateway: String,
    pub profile: String,
    pub path: String,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelPricing {
    pub input: String,
    pub output: String,
    pub cache: String,
    pub free: bool,
    pub discount_percent: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCaps {
    pub fast: bool,
    pub ultrafast: bool,
    pub daybreak: bool,
    pub reasoning: bool,
    pub can_disable_reasoning: bool,
    pub persistent_reasoning: bool,
    pub reasoning_efforts: Vec<String>,
    pub context_window: Option<u64>,
}

/// Optional per-model benchmark ranks (`coding` / `everyday`) from `model.options`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModelTaskRank {
    pub coding: Option<f64>,
    pub everyday: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsageWindow {
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<String>,
    pub scope: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CatalogProvider {
    pub slug: String,
    pub name: String,
    pub models: Vec<String>,
    /// Curated default-visible model IDs from `model.options` (`model-visibility.ts:241`).
    pub featured_models: Vec<String>,
    /// True when the wire `featured_models` array carried at least one valid ID, even if
    /// the global featured-entry/byte cap prevented storing it (prevents top-50 fallback).
    pub has_featured_models: bool,
    pub pricing: HashMap<String, ModelPricing>,
    pub capabilities: HashMap<String, ModelCaps>,
    pub usage_multipliers: HashMap<String, f64>,
    pub limit_scope: Option<String>,
    pub limit_resets_at: Option<String>,
    pub model_limits: HashMap<String, String>,
    pub usage_windows: Vec<ProviderUsageWindow>,
    pub authenticated: Option<bool>,
    pub is_user_defined: bool,
    pub pricing_pending: bool,
    /// The gateway is still reading this login's usage.
    pub usage_pending: bool,
    pub usage_basis: Option<String>,
    pub usage_basis_name: Option<String>,
    pub usage_free_models: Vec<String>,
    pub reauth_required: bool,
    pub reauth_email: Option<String>,
    pub task_ranks: HashMap<String, ModelTaskRank>,
    pub usage: Option<super::picker_usage::ProviderUsage>,
    pub plan_usage: Option<super::picker_usage::PlanUsage>,
}

impl CatalogProvider {
    /// Returns `true` for a signed-in, single-account row (never user-defined or a pool).
    pub fn is_single_account(&self) -> bool {
        !self.is_user_defined
            && self.authenticated != Some(false)
            && !self.usage.as_ref().is_some_and(|u| !u.accounts.is_empty())
    }

    /// Returns `true` when this row declares `usage.on_demand == true` on a single account.
    pub fn is_on_demand_usage(&self) -> bool {
        self.is_single_account() && self.usage.as_ref().is_some_and(|u| u.on_demand)
    }

    /// Returns `true` when this row declares `display_mode: persistent` on a single account.
    pub fn has_persistent_usage(&self) -> bool {
        self.is_single_account()
            && self.usage.as_ref().is_some_and(|u| {
                u.display_mode == super::picker_usage::UsageDisplayMode::Persistent
            })
    }
    /// Returns `true` when this provider has a declared `featured_models` shortlist
    /// (including one truncated to empty by parser caps).
    pub fn has_featured(&self) -> bool {
        self.has_featured_models || !self.featured_models.is_empty()
    }

    /// Reads raw wire IDs from `featured_models` within `(max_count, max_len, max_bytes)`
    /// (tracked separately from `catalog_bytes`), skipping empty, oversized, non-string, and
    /// duplicate entries while keeping IDs absent from `models` (including unavailable ones).
    /// Sets `has_featured_models` once any valid ID is seen so cap exhaustion never falls back
    /// to the top-50 default list.
    pub(super) fn read_featured(
        &mut self,
        raw: &[Value],
        caps: (usize, usize, usize),
        total: &mut usize,
        bytes: &mut usize,
    ) {
        let (max_count, max_len, max_bytes) = caps;
        let mut seen = std::collections::HashSet::new();
        for s in raw.iter().filter_map(Value::as_str) {
            if s.is_empty() || s.len() > max_len {
                continue;
            }
            self.has_featured_models = true;
            if !seen.insert(s) {
                continue;
            }
            if *total >= max_count || bytes.saturating_add(s.len()) > max_bytes {
                break;
            }
            *bytes += s.len();
            *total += 1;
            self.featured_models.push(s.to_owned());
        }
    }
}

pub(super) fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
/// Desktop's `NON_SIDEBAR_LOCAL_SOURCES` (`store/session-delta-patch.ts:46`,
/// `store/portal-projects-sync.ts:254`): internal/one-shot/worker sources never
/// appear in the Portal sidebar.
pub fn is_excluded_sidebar_source(source: &str) -> bool {
    matches!(
        source.trim().to_ascii_lowercase().as_str(),
        "acp" | "kanban" | "oneshot" | "subagent" | "tool"
    )
}

/// Desktop's `sessionTitle` (lib/chat-runtime.ts:73-75): title, then
/// preview, then 'Untitled session' -- never the session id. Persisted
/// Portal sidebar rows use it (simplified-session-list.tsx:685-706
/// StoredSessionRow; pinned and agent groups render the same list,
/// simplified-pinned-sessions.tsx:362, portal-sidebar.tsx:869-880).
/// `root_title` is the gateway's lineage-root title for a compressed tip.
pub fn session_title(row: &Value) -> String {
    ["title", "root_title", "preview"]
        .iter()
        .filter_map(|k| row[*k].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .and_then(|s| s.lines().next())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| UNTITLED_SESSION.to_owned())
}
/// Whether the chat has a title of its own, and is not only called by its first message.
pub(super) fn is_titled(row: &Value) -> bool {
    let has = |k: &str| row[k].as_str().is_some_and(|s| !s.trim().is_empty());
    has("title") || has("root_title")
}
/// True for a placeholder name, which is a label and never a chat's title.
pub fn is_placeholder_title(title: &str) -> bool {
    title == UNTITLED || title == UNTITLED_SESSION
}

/// A cold session can take longer than a metadata request. The transport
/// starts this budget once the request leaves the send queue.
pub const CREATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
pub const CREATE_TIMEOUT_MESSAGE: &str = crate::transport::RPC_TIMED_OUT;
/// The Portal title of Desktop's failed-create toast: `copy.sessionUnavailable`
/// (i18n/redesign/en.ts:963; the base en.ts:5172 "Session unavailable" is classic).
pub const CREATE_FAILED_TITLE: &str = "Chat unavailable";
/// The Portal body of Desktop's failed-create/rebind toast: `copy.createSessionFailed`
/// (i18n/redesign/en.ts:964; slash.ts:334-338).
pub const CREATE_FAILED_MESSAGE: &str = "Could not create a new chat";

/// Desktop's settle grace window (store/session-states.ts:614).
pub(super) const SESSION_SETTLE_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// Severity tone for a gateway `notification.show` event (`info | warn | error | success`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationTone {
    #[default]
    Info,
    Success,
    Warn,
    Error,
}

/// Queued gateway `notification.show` / `notification.clear` event drained by the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationEvent {
    Show {
        id: Option<String>,
        title: String,
        message: Option<String>,
        tone: NotificationTone,
        duration_ms: Option<u64>,
        session_id: Option<String>,
    },
    Clear {
        id: String,
        session_id: Option<String>,
    },
}

#[cfg(test)]
mod featured_models_tests {
    use super::*;
    use crate::core::Client;
    use serde_json::json;

    #[test]
    fn apply_models_catalog_preserves_and_bounds_featured_models() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        let too_long = "x".repeat(513);
        let exact_max = "y".repeat(512);
        c.apply_models_catalog(&json!({"providers": [
            {
                "slug": "agg",
                "name": "Agg",
                "models": ["lab/a", "lab/b", "lab/unavail", exact_max],
                "unavailable_models": ["lab/unavail"],
                "featured_models": ["", too_long, 42, null, "lab/b", "lab/b", "lab/unavail", "lab/missing", exact_max],
            },
            {
                "slug": "plain",
                "models": ["p/1", "p/2"],
            },
            {
                "slug": "nullish",
                "models": ["n/1"],
                "featured_models": null,
            },
        ]}));
        assert_eq!(c.model_catalog.len(), 3);
        let agg = &c.model_catalog[0];
        assert_eq!(agg.models, ["lab/a", "lab/b", &exact_max]);
        assert_eq!(
            agg.featured_models,
            ["lab/b", "lab/unavail", "lab/missing", &exact_max]
        );
        assert_eq!(c.models.len(), 6);
        assert!(c.model_catalog[1].featured_models.is_empty());
        assert!(c.model_catalog[2].featured_models.is_empty());

        // Count cap (10_000) and byte cap are enforced without panic or dropping full catalog.
        let many: Vec<String> = (0..10_050).map(|i| format!("f-{i}")).collect();
        c.apply_models_catalog(&json!({"providers": [
            {"slug": "big", "models": ["m-0", "m-1"], "featured_models": many}
        ]}));
        let big = &c.model_catalog[0];
        assert_eq!(big.models, ["m-0", "m-1"]);
        assert_eq!(big.featured_models.len(), 10_000);

        let mut cp = CatalogProvider::default();
        let (mut total, mut bytes) = (0, 0);
        let raw = vec![json!("aaaa"), json!("bbbb"), json!("cc")];
        cp.read_featured(&raw, (10, 512, 9), &mut total, &mut bytes);
        assert_eq!(
            (cp.featured_models.as_slice(), total, bytes),
            (["aaaa".to_owned(), "bbbb".to_owned()].as_slice(), 2, 8)
        );
        assert!(cp.has_featured());

        // Huge featured_models on provider A must NOT starve provider B's models, and
        // exhausting featured_bytes or featured_count must still mark provider B has_featured().
        let wide_feat: Vec<String> = (0..8_300).map(|i| format!("{i:0512}")).collect();
        c.apply_models_catalog(&json!({"providers": [
            {"slug": "prov-a", "models": ["a/1"], "featured_models": wide_feat},
            {"slug": "prov-b", "models": ["b/1", "b/2"], "featured_models": ["b/1"]},
            {"slug": "prov-c", "models": ["c/1"]},
        ]}));
        assert_eq!(c.model_catalog.len(), 3);
        assert_eq!(c.model_catalog[1].models, ["b/1", "b/2"]);
        assert_eq!(c.model_catalog[2].models, ["c/1"]);
        assert_eq!(c.models.len(), 4);
        assert_eq!(c.model_catalog[0].featured_models.len(), 8_192);
        assert!(c.model_catalog[1].featured_models.is_empty());
        assert!(c.model_catalog[1].has_featured());
        assert!(!c.model_catalog[2].has_featured());

        // Count exhaustion on provider A preserves provider B's models and has_featured().
        let many_feat: Vec<String> = (0..10_000).map(|i| format!("f-{i}")).collect();
        c.apply_models_catalog(&json!({"providers": [
            {"slug": "prov-a", "models": ["a/1"], "featured_models": many_feat},
            {"slug": "prov-b", "models": ["b/1"], "featured_models": ["b/1"]},
        ]}));
        assert_eq!(c.model_catalog.len(), 2);
        assert_eq!(c.model_catalog[1].models, ["b/1"]);
        assert!(c.model_catalog[1].featured_models.is_empty());
        assert!(c.model_catalog[1].has_featured());
    }
}
