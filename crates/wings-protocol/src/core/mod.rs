//! One connection and one sequenced gateway projection per open conversation.
//! UI input is synchronous and addresses the selected tab via `Deref`; delayed
//! callbacks should capture `view_id` and resolve it again, never a vector index.
pub mod active_sessions;
pub mod agents;
#[cfg(test)]
mod agents_look_tests;
#[cfg(test)]
mod agents_tests;
pub mod approval;
pub mod approval_facts;
#[cfg(test)]
mod approval_facts_tests;
pub mod approval_mode;
pub mod approval_sync;
pub mod attachment_limit;
pub mod attachments;
pub mod billing;
pub mod bot;
pub mod bot_meta;
pub mod busy_mode;
#[cfg(test)]
mod busy_mode_tests;
pub mod chat;
pub mod clarify;
mod commands;
pub mod compact;
pub mod config_patch;
pub mod control_continuation;
pub mod display_state;
pub mod effort;
pub mod elsewhere;
mod error_rows;
pub mod error_surface;
mod events;
pub mod fork;
pub mod gone_chat;
pub mod group_push;
pub mod handoff;
pub mod history;
pub(crate) use history::forget_gateway as forget_saved_chats;
pub use history::{
    ListImage, Written, forget_saved_gateway_in, forget_saved_library, load_saved_chat_body,
    load_saved_library, reconcile_saved_gateways, save_saved_library, set_saved_chats_dir,
};
pub mod history_row_id;
pub mod host_build;
pub mod idle_agents;
pub mod input_history;
mod kept_answers;
mod kept_listings;
mod list_check;
pub mod local_models;
pub mod mail;
pub mod mentions;
mod mod_reexports;
pub mod model_label;
mod model_list;
#[cfg(test)]
mod model_list_tests;
mod model_slash;
pub mod model_switch;
pub mod new_chat_model;
#[cfg(test)]
pub mod paging_tests;
mod pane_revision;
pub use pane_revision::PaneRevision;
mod pending_stop;
pub mod picker_usage;
pub mod plain_reason;
mod plugin_calls;
pub mod presence;
pub mod profile_switch;
pub mod provider_auth;
pub mod queue;
pub mod reactions;
pub mod recovery;
mod remote_slots;
mod removed_sessions;
pub mod resend;
pub mod rewind;
mod rewind_keep;
pub mod rollback;
pub mod room_waits;
#[cfg(test)]
mod safe_send_tests;
pub mod saved_tabs;
pub mod schedule_pick;
pub mod secret_prompts;
pub mod send_gate;
pub mod sessions;
pub mod shelf;
pub mod slash;
pub mod slash_catalog;
pub mod slash_exec;
pub mod slash_exec_app;
mod slash_fallback;
mod slash_prose;
pub mod status;
pub mod status_stack;
pub mod subagents;
mod submit_refusal;
pub mod teammate_waits;
pub mod tool_cards;
pub mod tool_title;
pub mod types;
pub mod unread_owner;
pub mod unsent;
#[cfg(test)]
mod untitled_tests;
mod upstream_rpc;
mod usage_catch_up;
pub mod wake;
pub mod window_requests;
pub mod workspace;
pub mod workspace_move;
pub const PREVIEW_SUFFIX: &str = "\n… (preview — expand to load full output)";
use crate::api::{Command, Connection, Event, Tx};
use chat::{array, field};
pub use mod_reexports::*;
use plain_reason::Asked;
use serde_json::{Value, json};
use std::collections::HashMap;
use types::{SESSION_SETTLE_GRACE, uuid};
use workspace::{ClosedTab, Pending};
pub(in crate::core) enum Action {
    Roster,
    BotAttach(async_channel::Sender<Value>),
    BotDeliveryList(u64),
    InboxList,
    InboxRead {
        session: String,
        view: u64,
    },
    Directory(async_channel::Sender<Value>),
    AgentRpc(Option<String>, async_channel::Sender<Result<Value, String>>),
    AgentRpcChecked(
        Option<String>,
        async_channel::Sender<Result<Value, (String, bool)>>,
    ),
    RpcResult(async_channel::Sender<Result<Value, String>>),
    Group(String, async_channel::Sender<Value>),
    ApprovalMode {
        profile: String,
        revision: u64,
        write: bool,
    },
    List {
        live: bool,
    },
    Models,
    PickerUsage(u64),
    Replay,
    Resume,
    Create,
    Detach,
    Attach(attachments::Upload),
    PreAttach {
        binding: u64,
        session: String,
        local_id: u64,
    },
    Submit(String, Option<Box<attachments::Original>>),
    RewindInterrupt(Box<rewind::PendingRewind>),
    Resend(Box<resend::Resend>),
    Branch(u64),
    DisplayPrefs,
    Stop,
    Steer(queue::SteerPending),
    BusyInputMode(u64, String),
    Slash,
    SlashCatalog(u64, String),
    SlashExec(slash_exec::SlashExec),
    PathComplete,
    Answer(Decision),
    Model(u64, Model),
    Effort(u64),
    Compact(Box<compact::CompactTarget>),
    CompactResume(Box<compact::CompactTarget>),
    Breakdown(u64),
    Capabilities(u64, Model),
    DefaultEffort,
    ProcessList(u64),
    SessionWorktrees(u64),
    ProcessKill(u64, String),
    SubagentList(u64, u64),
    SubagentControl(subagents::controls::SubagentRpc),
    /// `subagent.roster` for one agent profile's sidebar rows.
    SubagentRoster(String),
    SessionControlRead(u64),
    SessionControlRun(u64),
    ProviderAuth(provider_auth::AuthCall),
    WorkRecheck,
    ApprovalPending(Box<approval_sync::PendingProbe>),
}

impl Action {
    pub(super) fn is_ownerless(&self) -> bool {
        matches!(
            self,
            Self::Roster
                | Self::List { .. }
                | Self::Models
                | Self::PickerUsage(_)
                | Self::Detach
                | Self::BotAttach(_)
                | Self::BotDeliveryList(_)
                | Self::Group(..)
                | Self::AgentRpc(..)
                | Self::AgentRpcChecked(..)
                | Self::Directory(_)
                | Self::DefaultEffort
                | Self::DisplayPrefs
                | Self::ApprovalMode { .. }
                | Self::InboxList
                | Self::InboxRead { .. }
                | Self::ProviderAuth(_)
                | Self::SlashCatalog(..)
                | Self::WorkRecheck
                | Self::SubagentRoster(_)
        )
    }
}

fn next_notification_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub struct Client {
    /// Shared by every window and agent. Unlike a socket epoch this survives a redial.
    pub notification_generation: u64,
    slot: u64,
    agents: Vec<String>,
    pub roster_rows: Vec<mentions::RosterAgent>,
    pub(super) profile_appearances: HashMap<String, agents::AgentAppearance>,
    pub bots: bot_meta::BotMetas,
    roster_revision: u64,
    roster_seen: bool,
    bot: Option<bot::Visit>,
    bot_hints: Vec<String>,
    roster_reply: Option<(std::time::Instant, Value)>,
    group_changes: Vec<(u64, group_push::GroupChange)>,
    agent_notes: plugin_calls::AgentNotes,
    send_gate: send_gate::SendGate,
    /// A slow plugin, or an empty name while discovery is still under way.
    pub waiting_for_plugin: Option<String>,
    outside_texts: send_gate::OutsideTexts,
    next_ask: u64,
    pub dismissed_deliveries: std::collections::HashSet<String>,
    parked: HashMap<u64, agents::Parked>,
    pub mail: mail::Mail,
    tx: Tx,
    connection: Option<Connection>,
    reader: history::Reader,
    kept_answers: kept_answers::KeptAnswers,
    kept_listings: kept_listings::KeptListings,
    pub next_directory: Option<ProjectDirectory>,
    default_directory: DefaultDirectory,
    pub phase: Phase,
    pub approval_revision: u64,
    pub approval_mode: Option<&'static str>,
    pub display_timestamps: bool,
    /// `desktop.font_family` of the profile; `None` until its config has been read.
    pub chat_font_family: Option<String>,
    pub show_tool_activity: bool,
    /// `display.show_reasoning`: whether chats draw the model's thinking.
    pub show_reasoning: bool,
    /// `terminal.font_family`, empty for the bundled font.
    pub terminal_font: String,
    /// Words spoken in a voice conversation and on their way to the gateway.
    pub spoken: Option<queue::reply_wire::Spoken>,
    /// `display.resume_last_session`; `None` until the gateway answered.
    pub resume_last_session: Option<bool>,
    status_focus: Option<(u64, std::time::Instant, bool)>,
    pending_starts: usize,
    pub recovery: recovery::Recovery,
    secrets: secret_prompts::SecretPrompts,
    window_requests: window_requests::WindowRequests,
    /// The chat-switch indicator's rail switch (core/profile_switch.rs).
    pub profile_switch: profile_switch::ProfileSwitch,
    pub wake: wake::WakeCoordinator,
    pub(super) upload_wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    pub reactions: reactions::ReactionInbox,
    pub handoffs: handoff::Handoffs,
    pub one_use: bool,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    /// `(slot, id)` of pending `session.create` deadlines and failed create reasons.
    create_deadlines: Vec<(u64, u64)>,
    create_failures: Vec<String>,
    busy_mode: busy_mode::ClientState,
    steer_notices: Vec<queue::LostSteerNotice>,
    provider_auth: provider_auth::ProviderAuth,
    slash_catalogs: slash_catalog::SlashCatalogStore,
    removed_sessions: removed_sessions::RemovedSessions,
    pub sessions: Vec<Session>,
    pub session_extras: HashMap<String, SessionExtras>,
    /// App-wide live work roster from `subagent.roster`, keyed by stored session id.
    pub live_work_roster: HashMap<String, subagents::LiveWorkEntry>,
    pub live_work_roster_at: Option<std::time::Instant>,
    pub roster_unsupported: bool,
    /// Per-profile live work roster sources (`subagent.roster`), window-scoped.
    pub profile_rosters: HashMap<String, status_stack::ProfileRoster>,
    pub(in crate::core) background_holds: status_stack::BackgroundHolds,
    /// Replies since the last look that changed nothing a window shows.
    pub(in crate::core) idle_replies: usize,
    /// Stored ids whose turn ended within Desktop's settle grace window
    /// (store/session-states.ts:614-638, SESSION_SETTLE_GRACE_MS = 30s).
    pub recently_settled: HashMap<String, std::time::Instant>,
    pub agent_screens: HashMap<String, ScreenTone>,
    /// Full pushed `display.status` / `display.lease` tones and event epochs per profile.
    pub display_state: display_state::DisplayState,
    pub list_failed: bool,
    pub list_settled: bool,
    list_requested: bool,
    list_check: list_check::ListCheck,
    idle: idle_agents::IdleAgents,
    pub storage_corrupt: Option<String>,
    pub sidebar_epoch: uuid::Uuid,
    pub sidebar_revision: u64,
    refresh_pending: bool,
    replace_list: bool,
    remote_calls: Vec<remote_slots::RemoteCall>,
    pub cursor: String,
    pub search: String,
    query: String,
    pub models: Vec<Model>,
    pub model_catalog: Vec<CatalogProvider>,
    picker_usage: picker_usage::PickerUsageState,
    pub default_model: Model,
    effort_catalog: effort::Catalog,
    default_effort: &'static str,
    pub daybreak: bool,
    pub tabs: Vec<Tab>,
    pub selected: usize,
    // During a synchronous receipt only, follow the RPC's immutable owner
    // instead of the displayed tab. Navigation never changes this cursor.
    routing: Option<usize>,
    last_view: u64,
    closed: Vec<ClosedTab>,
    owner: Option<unsent::Owner>,
    /// Unsent work whose chat is not open now.
    stowed: Vec<unsent::Stowed>,
    unsent_rev: u64,
    /// Restored tabs whose chat turned out to be gone.
    missing_restored: Vec<u64>,
    // A runtime may emit before its create/resume resolves its identity.
    early: Vec<(u64, Event)>,
    empty_tab_fallback: std::cell::OnceCell<Box<Tab>>,
    elsewhere: elsewhere::Elsewhere,
    machines: elsewhere::Machines,
    room_waits: room_waits::RoomWaits,
}

#[cfg(test)]
#[path = "commands_events_tests.rs"]
mod commands_events_tests;
