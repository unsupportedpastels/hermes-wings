//! Connect and Install cards as data, and which verb each row offers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::RenderImage;

use wings_i18n::generated::strings as s;

use crate::link_card_parts::is_http_url;
use wings_icons::brand_for;

/// One row of a card, as the backend described it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ConnectionTargetItem {
    pub name: String,
    pub display: String,
    /// `connector`, `mcp`, `plugin` or `skill`.
    pub kind: String,
    pub action: String,
    pub state: String,
    pub description: String,
    pub detail: String,
    pub tier: String,
    pub platforms: Vec<String>,
    pub requires_hermes: String,
    pub tools: Vec<String>,
    pub skill: String,
    pub phase: String,
    pub connect_url: String,
    pub alias: String,
    pub connection_id: String,
    pub update: bool,
    pub discovery_error: bool,
    /// What an MCP row runs or contacts: kind, target, previous target, folder, variables.
    pub launch: Option<[String; 5]>,
    pub enabled: Option<bool>,
    pub already_installed: bool,
    pub missing_env: Vec<String>,
    pub server_errors: Vec<(String, String)>,
    /// Credentials the row waits for, so its verb opens the form instead of answering.
    pub needs_setup: bool,
    /// The user's answer to this row awaits the backend.
    pub sending: bool,
}

/// One connection operation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ConnectionCard {
    pub op_id: String,
    pub tool_call_id: String,
    pub settled: bool,
    pub send_failed: bool,
    pub target_profile: String,
    /// A card that offers apps instead of asking for some, with the ones the agent suggests.
    pub display: Option<Vec<String>>,
    pub targets: Vec<ConnectionTargetItem>,
}

/// What a control on a card asks for. Rows are named, never "all of them", except to decline.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConnectionVerb {
    /// The user's consent to this row.
    Approve(String),
    /// Opens the form for a row that needs credentials or shows Advanced.
    Setup(String),
    Skip(String),
    /// Opens the sign-in link the backend minted.
    OpenLink(String),
    Reissue(String),
    SkipRest,
    /// Ends the operation with whatever is connected.
    Continue,
    Rename(String),
    /// Opens the Connectors page.
    Browse,
    ToggleTools(String),
}

/// What the user did on the cards that the backend does not know, by `op/row`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionUi {
    /// Sign-in links opened: only then does a row say it waits for the browser.
    pub opened: HashSet<String>,
    pub reissuing: HashSet<String>,
    pub tools_open: HashSet<String>,
    /// Vendor logos by app, for the apps without a mark of ours.
    pub logos: HashMap<String, Arc<RenderImage>>,
}

pub fn row_key(op_id: &str, name: &str) -> String {
    format!("{op_id}/{name}")
}

/// A sign-in link that is safe to open: `https`, and no credentials in it.
pub fn safe_link(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let rest = raw.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    (is_http_url(raw) && !host.contains('@')).then_some(raw)
}

/// Name of an app from its slug.
pub fn app_title(slug: &str) -> String {
    let known = match slug {
        "googlecalendar" => "Google Calendar",
        "googledrive" => "Google Drive",
        "googledocs" => "Google Docs",
        "github" => "GitHub",
        "stripe_mcp" => "Stripe",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    let words = slug.split(['_', '-', ' ']).filter(|w| !w.is_empty());
    let words = words.map(|word| {
        if word.eq_ignore_ascii_case("mcp") {
            return "MCP".to_owned();
        }
        let mut chars = word.chars();
        let first = chars.next().map(|c| c.to_uppercase().to_string());
        first.unwrap_or_default() + chars.as_str()
    });
    words.collect::<Vec<_>>().join(" ")
}

impl ConnectionTargetItem {
    pub(super) fn title(&self) -> String {
        // Desktop names an MCP server by its key, never by the words it brings along.
        if self.kind == "mcp" || self.display.trim().is_empty() {
            app_title(&self.name)
        } else {
            self.display.trim().to_owned()
        }
    }

    pub(super) fn is_catalog(&self) -> bool {
        matches!(self.kind.as_str(), "plugin" | "skill")
    }

    pub(super) fn resolved(&self) -> bool {
        matches!(self.state.as_str(), "connected" | "skipped")
    }

    pub(super) fn failed(&self) -> bool {
        matches!(self.state.as_str(), "failed" | "expired")
    }
}

impl ConnectionCard {
    /// Apps whose logo comes from the vendor: the ones without a mark of ours. A server's name
    /// alone names no logo.
    pub fn vendor_logos(&self) -> impl Iterator<Item = &str> {
        let rows = self.targets.iter().filter(|t| t.kind == "connector");
        let apps = rows.map(|t| t.name.as_str());
        let offered = self.display.iter().flatten().map(String::as_str);
        apps.chain(offered).filter(|name| brand_for(name).is_none())
    }

    pub fn is_catalog(&self) -> bool {
        self.targets.iter().any(ConnectionTargetItem::is_catalog)
    }

    /// Rows that Not now declines: never one the user already approved
    /// (`skipRemainingTargets`).
    pub fn skippable(&self) -> Vec<&str> {
        let open = |t: &&ConnectionTargetItem| {
            if t.is_catalog() {
                return t.state == "pending";
            }
            match t.state.as_str() {
                "initiated" => t.kind == "connector" || !t.connect_url.is_empty(),
                "pending" | "failed" | "expired" => true,
                _ => false,
            }
        };
        let rows = self.targets.iter().filter(open);
        rows.map(|t| t.name.as_str()).collect()
    }

    /// The verb a row offers now, if any. The host checks it again before acting.
    pub fn verb(&self, t: &ConnectionTargetItem) -> Option<ConnectionVerb> {
        use ConnectionVerb as V;
        let name = || t.name.clone();
        if self.settled || t.sending {
            return None;
        }
        let approve = || {
            if t.needs_setup {
                V::Setup(name())
            } else {
                V::Approve(name())
            }
        };
        if t.is_catalog() {
            // A failed install runs again on the same consent; the link and reissue calls are for
            // accounts.
            let again = t.state == "pending" || t.failed();
            return again.then(|| V::Approve(name()));
        }
        let signs_in = t.kind == "connector" || (t.action == "authorize" && !t.needs_setup);
        let link = || safe_link(&t.connect_url).map(|_| V::OpenLink(name()));
        match t.state.as_str() {
            "pending" if signs_in => link(),
            "pending" => Some(approve()),
            "initiated" => link(),
            "failed" | "expired" => Some(V::Reissue(name())),
            _ => None,
        }
    }

    pub(super) fn title(&self) -> &'static str {
        let mcp = self.targets.iter().find(|t| t.kind == "mcp");
        let Some(first) = mcp else {
            return s::CONNECTORS_TITLE;
        };
        match first.action.as_str() {
            "authorize" => s::ASSISTANT_MCP_SETUP_AUTHORIZE_TITLE,
            "disable" => s::ASSISTANT_MCP_SETUP_DISABLE_TITLE,
            "enable" => s::ASSISTANT_MCP_SETUP_ENABLE_TITLE,
            "remove" => s::ASSISTANT_MCP_SETUP_REMOVE_TITLE,
            _ if self.targets.iter().all(|t| t.update) => s::ASSISTANT_MCP_SETUP_UPDATE_TITLE,
            _ => s::ASSISTANT_MCP_SETUP_INSTALL_TITLE,
        }
    }
}

/// The name a platform goes by.
pub(super) fn platform(name: &str) -> &str {
    match name.to_ascii_lowercase().as_str() {
        "darwin" | "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        _ => name,
    }
}
