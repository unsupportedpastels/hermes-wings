use super::super::gateway_base;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashSet, time::Duration};

pub const POLL_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const MAX_ACCOUNTS: usize = 128;
pub(super) const MAX_MACHINES: usize = 1024;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handoff {
    /// Separate desktop browser consent, never a gateway login.
    PortalBrowser,
    /// Settings → Providers → Nous on the owning install's default profile.
    InstallNous,
    /// Reauthenticate the gateway itself, not the model provider.
    Gateway,
}
/// Pass this to the provider-onboarding owner, never the active chat owner.
#[derive(Debug, PartialEq, Eq)]
pub struct ProviderTarget {
    pub provider: &'static str,
    pub connection_id: &'static str,
    pub profile: &'static str,
    pub auth_host: bool,
}
impl Handoff {
    pub fn provider_target(self) -> Option<ProviderTarget> {
        (self == Self::InstallNous).then_some(ProviderTarget {
            provider: "nous",
            connection_id: "local",
            profile: "default",
            auth_host: true,
        })
    }
    pub fn prompt(self) -> &'static str {
        match self {
            Self::PortalBrowser => {
                "Choose a team in your browser to see its hosted instances. This is separate from your server sign-in."
            }
            Self::InstallNous => {
                "On this computer, open Settings → Providers → Nous and sign in again for Hermes Cloud. Then refresh Machines."
            }
            Self::Gateway => "Sign in to your server again.",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Unavailable,
    RouteMissing,
    Denied,
    Cancelled,
    SignIn(Handoff),
}
#[derive(Debug, PartialEq, Eq)]
pub enum View {
    SignedOut,
    Loading,
    SignIn(Handoff),
    Failed(Failure),
    Listed(Snapshot),
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct Viewer {
    pub user_id: String,
    pub provider: String,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub slug: Option<String>,
    #[serde(default)]
    pub is_personal: bool,
    #[serde(default)]
    pub role: String,
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    pub dashboard_gateway_state: Option<String>,
    pub is_sleeping: Option<bool>,
    pub health: Option<String>,
    #[serde(default)]
    pub missing: bool,
    #[serde(default)]
    pub disconnected: bool,
    #[serde(default, rename = "self")]
    pub is_self: bool,
    /// A unique HTTPS dashboard match to this window, not the answering install's `self`.
    #[serde(skip)]
    pub is_current_gateway: bool,
    // A server-side connection id is not an id in this window's registry.
    pub(super) account_id: Option<String>,
    pub(super) dashboard_url: Option<String>,
}
impl Machine {
    pub fn dashboard(&self) -> Option<&str> {
        self.dashboard_url.as_deref()
    }
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    Loading,
    Ready,
    Error,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Source {
    Install,
    Portal,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Account {
    pub source: Source,
    pub id: Option<String>,
    pub user_id: Option<String>,
    pub label: Option<String>,
    pub org: Option<Team>,
    pub can_connect: bool,
    pub can_create: bool,
    pub listed_at: Option<u64>,
    pub state: State,
    pub machines: Vec<Machine>,
    pub error_code: Option<String>,
}
impl Account {
    pub fn handoff(&self) -> Option<Handoff> {
        matches!(
            self.error_code.as_deref(),
            Some(
                "cloud_scope_required"
                    | "insufficient_scope"
                    | "portal_signin_required"
                    | "org_selection_required"
            )
        )
        .then_some(match self.source {
            Source::Install => Handoff::InstallNous,
            Source::Portal => Handoff::PortalBrowser,
        })
    }
}
#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub self_machine_id: Option<String>,
    pub can_disconnect: bool,
}

pub(super) type Result<T> = std::result::Result<T, Failure>;
pub(super) fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|_| Failure::Invalid)
}
pub(super) fn text(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}
pub(super) fn rows(
    v: Value,
    owner: Option<&str>,
    own: Option<&str>,
    current: Option<&str>,
    portal: bool,
) -> Result<Vec<Machine>> {
    if v.as_array().is_some_and(|list| list.len() > MAX_MACHINES) {
        return Err(Failure::Invalid);
    }
    let mut rows: Vec<Machine> = parse(v)?;
    let mut seen = HashSet::new();
    for row in &mut rows {
        if row.id.trim().is_empty()
            || !seen.insert(row.id.clone())
            || row
                .account_id
                .as_deref()
                .is_some_and(|id| Some(id) != owner)
        {
            return Err(Failure::Invalid);
        }
        if row.name.is_empty() {
            row.name = row.id.clone()
        }
        if row.status.is_empty() {
            row.status = "UNKNOWN".into()
        }
        row.dashboard_url = row
            .dashboard_url
            .as_deref()
            .and_then(|s| gateway_base(s, false));
        if portal {
            row.is_self = false;
            row.missing = false;
            row.disconnected = false;
        }
        row.is_self |= Some(row.id.as_str()) == own;
    }
    if let Some(url) = current
        && rows.iter().filter(|r| r.dashboard() == Some(url)).count() == 1
    {
        for row in &mut rows {
            row.is_current_gateway = row.dashboard() == Some(url);
        }
    }
    Ok(rows)
}
pub(super) fn install_snapshot(mut v: Value, current: Option<&str>) -> Result<Snapshot> {
    let own = text(&v["self"]["machineId"]);
    let mut accounts = vec![];
    let mut ids = HashSet::new();
    let entries = v
        .get_mut("accounts")
        .and_then(Value::as_array_mut)
        .ok_or(Failure::Invalid)?;
    if entries.len() > MAX_ACCOUNTS {
        return Err(Failure::Invalid);
    }
    for entry in entries {
        if !entry.is_object() {
            return Err(Failure::Invalid);
        }
        let a = entry["account"].take();
        let id = text(&a["id"]).ok_or(Failure::Invalid)?;
        let user = text(&a["userId"]).ok_or(Failure::Invalid)?;
        if !ids.insert(id.clone())
            || id
                .strip_prefix(&format!("{user}:"))
                .is_none_or(str::is_empty)
            || (a["source"] != Value::Null && a["source"] != "install")
        {
            return Err(Failure::Invalid);
        }
        let machines = rows(
            entry["machines"].take(),
            Some(&id),
            own.as_deref(),
            current,
            false,
        )?;
        let org: Option<Team> = parse(a["org"].clone())?;
        if let Some(team) = &org
            && (team.id.is_empty() || id != format!("{user}:{}", team.id))
        {
            return Err(Failure::Invalid);
        }
        accounts.push(Account {
            source: Source::Install,
            id: Some(id),
            user_id: Some(user),
            label: text(&a["label"]),
            org,
            can_connect: a["canConnect"] != false,
            can_create: a["canCreate"] == true,
            listed_at: entry["listedAt"].as_u64(),
            state: parse(entry["state"].take())?,
            machines,
            error_code: text(&entry["errorCode"]),
        });
    }
    Ok(Snapshot {
        accounts,
        self_machine_id: own,
        can_disconnect: v["canDisconnect"] == true,
    })
}
