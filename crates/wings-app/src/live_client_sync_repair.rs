//! Repairs for what a push event cannot carry or a lost read leaves behind: the working
//! state of chats on other devices, other profiles' pins and counts, changes to a chat that
//! is streaming here, failed reads, and reads whose window closed. Every read here is
//! event-driven or slow, and none runs while the window is hidden or nothing is pending.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, AsyncWindowContext, BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_protocol::core::Phase;
use wings_protocol::core::active_sessions::SESSION_ACTIVE_LIST_METHOD;
use wings_protocol::http_proxy::HttpProxyClient;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::live_pump;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

use super::rest::{
    refresh_appearances_with_http, refresh_routines_with_http, refresh_session_meta_and_sync_list,
    refresh_session_meta_with_http, refresh_sidebar_usage_with_http,
};
use super::rows::fetch_and_patch_session_rows;
use super::{
    ConnKey, SESSIONS_BACKSTOP_POLL, SESSIONS_BACKSTOP_PUSH, SyncKey, conn_key,
    refresh_projects_tree, rest_client, with_shared,
};

/// How often to ask again while a chat on another device is shown as working. No event
/// reports the end of a turn, only the messages before it.
pub(crate) const REMOTE_BUSY_RECHECK: Duration = Duration::from_secs(20);
/// How long a change to a chat that is streaming here may wait before its row is read.
pub(crate) const BUSY_ROW_RECHECK: Duration = Duration::from_secs(60);
/// Minimum gap between sidebar reads caused by changes in other profiles.
pub(crate) const OTHER_PROFILES_GAP: Duration = Duration::from_secs(30);
/// The gateway's cap for one live `session.list` page.
const LIVE_LIST_LIMIT: usize = 200;

/// Repair bookkeeping shared by every window on one connection.
#[derive(Default)]
pub(crate) struct RepairState {
    /// Profiles whose cached rows were patched since their last full snapshot.
    pub(super) patched_meta: HashSet<String>,
    /// Profiles that lost a row read to a profile switch or a closed window.
    pub(super) missed_profiles: HashSet<String>,
    live_read_at: HashMap<String, Instant>,
    busy_held_since: HashMap<String, Instant>,
    other_profiles_read_at: Option<Instant>,
    turn_states: TurnStates,
}

/// Whether `session.active_list`, which also tells a turn that waits for an answer, can be
/// trusted here. Older gateways answer it with their own chats only, leaving out the rest.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TurnStates {
    #[default]
    Unknown,
    Trusted,
    Partial,
}

/// Frees a shared read when the window that sent it is gone before the answer.
pub(super) struct Lost {
    key: ConnKey,
    sk: SyncKey,
    tok: u64,
}

impl Lost {
    pub(super) fn new(key: &ConnKey, sk: &SyncKey, tok: u64) -> Self {
        Self {
            key: key.clone(),
            sk: sk.clone(),
            tok,
        }
    }

    pub(super) fn settle<T, E>(self, applied: Result<T, E>, cx: &AsyncWindowContext) {
        if applied.is_err() {
            AsyncApp::update(cx, |cx| self.abandon(cx));
        }
    }

    fn abandon(self, cx: &mut App) {
        let Self { key, sk, tok } = self;
        let ours = with_shared(cx, |g| {
            g.matches(&key)
                && g.flights
                    .get_mut(&sk)
                    .is_some_and(|slot| slot.abandon(tok, Instant::now()))
        });
        if !ours {
            return;
        }
        match sk {
            SyncKey::SessionDelta(prof, _) => with_shared(cx, |g| {
                g.flights
                    .retain(|k, s| !matches!(k, SyncKey::SessionDelta(..)) || s.is_in_flight());
                g.repair.missed_profiles.insert(prof);
            }),
            SyncKey::ProjectSessions(prof, id) => {
                for handle in cx.windows() {
                    let Some(typed) = handle.downcast::<WingsWorkspace>() else {
                        continue;
                    };
                    let gate = (prof.clone(), id.clone());
                    let _ = typed.update(cx, |ws, _, _| {
                        ws.live.fetched_project_sessions.remove(&gate);
                    });
                }
            }
            _ => {}
        }
    }
}

/// Reads which chats are working: one small live reply, never the stored list. A chat already
/// shown as working is what `session.active_list`, once, is tested with.
pub(super) fn request_live_states(
    ws: &mut WingsWorkspace,
    prof: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let sk = SyncKey::LiveStates(prof.to_owned());
    let Some(tok) = with_shared(cx, |g| g.begin(&key, sk.clone(), true)) else {
        return;
    };
    let now = Instant::now();
    let states = with_shared(cx, |g| {
        g.repair.live_read_at.insert(prof.to_owned(), now);
        g.repair.turn_states
    });
    let busy = cx.global::<Pcg>().0.remote_busy_sessions();
    let testing = states == TurnStates::Unknown && !busy.is_empty();
    let by_turn = testing || states == TurnStates::Trusted;
    let lost = Lost::new(&key, &sk, tok);
    let (generation, prof) = (ws.live.connection_generation, prof.to_owned());
    let (method, params) = if by_turn {
        (SESSION_ACTIVE_LIST_METHOD, json!({}))
    } else {
        (
            "session.list",
            json!({"scope": "live", "limit": LIVE_LIST_LIMIT}),
        )
    };
    let rx = cx.update_global::<Pcg, _>(|g, _| g.0.agent_rpc(Some(&prof), method, params));
    let origin = window.window_handle();
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.ok().and_then(Result::ok);
        let applied = weak.update_in(cx, |this, win, cx| {
            let names = |id: &String| {
                let rows = res.as_ref().and_then(|v| v["sessions"].as_array());
                rows.is_some_and(|rows| rows.iter().any(|r| r["id"] == **id))
            };
            let learned = if testing {
                let known = busy.iter().any(names);
                Some(if known {
                    TurnStates::Trusted
                } else {
                    TurnStates::Partial
                })
            } else {
                // Nothing runs, so the chat it left out may just have ended: test again later.
                let ended = states == TurnStates::Partial && !res.as_ref().is_some_and(any_running);
                ended.then_some(TurnStates::Unknown)
            };
            let distrusted = learned == Some(TurnStates::Partial);
            let (current, rerun) = with_shared(cx, |g| {
                let end = g.finish(&key, &sk, tok, res.is_some() || distrusted);
                if let Some(learned) = learned.filter(|_| end.0) {
                    g.repair.turn_states = learned;
                }
                end
            });
            let changed = current
                && !distrusted
                && res.is_some_and(|v| {
                    cx.update_global::<Pcg, _>(|g, _| {
                        g.0.apply_live_states(&prof, &v, LIVE_LIST_LIMIT)
                    })
                });
            if changed {
                live_pump::sync_for_window(this, win, cx, false);
                super::fan_out_siblings(origin, &key, cx, |_| true);
            }
            if (rerun || (current && distrusted)) && !this.is_stale_conn(generation) {
                request_live_states(this, &prof, win, cx);
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}

/// Whether a live `session.list` reply names a running chat.
fn any_running(reply: &Value) -> bool {
    let rows = reply["sessions"].as_array();
    rows.is_some_and(|rows| rows.iter().any(|r| r["running"] == true))
}

/// Runs the repairs that are due. Sends nothing while nothing is pending.
pub(crate) fn tick_at(
    ws: &mut WingsWorkspace,
    window_visible: bool,
    now: Instant,
    http_override: Option<&HttpProxyClient>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !window_visible || !ws.is_live_mode() || ws.live.last_phase != Some(Phase::Online) {
        return;
    }
    let Some((prof, held, remote_busy, others)) = cx.try_global::<Pcg>().and_then(|g| {
        let c = &g.0;
        (c.phase == Phase::Online).then(|| {
            (
                norm_profile(c.profile()).to_owned(),
                c.has_held_changes(),
                c.mail.pushes && c.has_remote_busy_session(),
                c.has_other_profiles_changed(),
            )
        })
    }) else {
        return;
    };
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    // A surviving window can show a remote chat over the Home sidebar.
    // Retry its abandoned Home tree even when no Home chat is in front.
    if wings_protocol::remote_owner::is_remote(&prof) {
        let home = norm_profile(cx.global::<Pcg>().0.home_profile()).to_owned();
        let tree = SyncKey::ProjectsTree(home.clone());
        if cx.global::<Pcg>().0.home_phase() == Phase::Online
            && with_shared(cx, |g| {
                g.matches(&key) && g.flights.get(&tree).is_some_and(|s| s.retry_due(now))
            })
        {
            refresh_projects_tree(ws, &home, true, window, cx);
        }
    }
    let (missed, held_due, busy_due, others_due, retry) = with_shared(cx, |g| {
        g.reset_for(key);
        let retry: Vec<SyncKey> = g
            .flights
            .iter()
            .filter(|(k, slot)| k.serves(&prof) && slot.retry_due(now))
            .map(|(k, _)| k.clone())
            .collect();
        let r = &mut g.repair;
        let past = |at: Option<&Instant>, gap: Duration| {
            at.is_none_or(|t| now.saturating_duration_since(*t) >= gap)
        };
        let held_due = if held {
            let since = *r.busy_held_since.entry(prof.clone()).or_insert(now);
            now.saturating_duration_since(since) >= BUSY_ROW_RECHECK
        } else {
            r.busy_held_since.remove(&prof);
            false
        };
        if held_due {
            r.busy_held_since.remove(&prof);
        }
        let others_due = others && past(r.other_profiles_read_at.as_ref(), OTHER_PROFILES_GAP);
        if others_due {
            r.other_profiles_read_at = Some(now);
        }
        (
            r.missed_profiles.remove(&prof),
            held_due,
            remote_busy && past(r.live_read_at.get(&prof), REMOTE_BUSY_RECHECK),
            others_due,
            retry,
        )
    });
    if missed {
        cx.update_global::<Pcg, _>(|g, _| g.0.request_sessions_refresh());
    }
    if busy_due {
        request_live_states(ws, &prof, window, cx);
        with_shared(cx, |g| g.repair.live_read_at.insert(prof.clone(), now));
    }
    if retry.contains(&SyncKey::ProjectsTree(prof.clone())) {
        refresh_projects_tree(ws, &prof, true, window, cx);
    }
    let Some(http) = http_override.cloned().or_else(|| rest_client(ws)) else {
        return;
    };
    if held_due {
        let held = cx.update_global::<Pcg, _>(|g, _| g.0.take_busy_changes());
        if held.full_refresh {
            cx.update_global::<Pcg, _>(|g, _| g.0.request_sessions_refresh());
        }
        fetch_and_patch_session_rows(ws, &http, &prof, held.session_ids, window, cx);
    }
    if others_due {
        cx.update_global::<Pcg, _>(|g, _| g.0.take_other_profiles_changed());
    }
    for sk in retry {
        match sk {
            SyncKey::SessionMeta(_) => {
                refresh_session_meta_with_http(ws, &http, &prof, true, window, cx);
            }
            SyncKey::Routines(_) => refresh_routines_with_http(ws, &http, &prof, true, window, cx),
            SyncKey::Appearances => refresh_appearances_with_http(ws, &http, true, window, cx),
            SyncKey::SidebarUsage if !others_due => {
                refresh_sidebar_usage_with_http(ws, &http, &prof, true, window, cx);
            }
            _ => {}
        }
    }
    if others_due {
        refresh_sidebar_usage_with_http(ws, &http, &prof, true, window, cx);
    }
}

/// Periodic visible-only conditional-GET revalidation backstop to repair any missed
/// push event without pulling unchanged payloads over the wire.
pub(crate) fn revalidate_if_due_at(
    ws: &mut WingsWorkspace,
    window_visible: bool,
    now: Instant,
    http_override: Option<&HttpProxyClient>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !window_visible || !ws.is_live_mode() || ws.live.last_phase != Some(Phase::Online) {
        return false;
    }
    let Some((profile, pushes, active_busy)) = cx.try_global::<Pcg>().and_then(|g| {
        let c = &g.0;
        let busy = c.chat.busy || c.opening();
        (c.phase == Phase::Online)
            .then(|| (norm_profile(c.profile()).to_owned(), c.mail.pushes, busy))
    }) else {
        return false;
    };
    let Some(key) = conn_key(ws, cx) else {
        return false;
    };
    let interval = if pushes {
        SESSIONS_BACKSTOP_PUSH
    } else {
        SESSIONS_BACKSTOP_POLL
    };
    let interval = crate::system_power::repair_gap(interval, pushes, cx);
    // The visible chat comes first (RELOAD-RULES.md Rule 7), but a turn can run for hours:
    // it delays the backstop by one interval at most.
    let interval = if active_busy { interval * 2 } else { interval };
    let due = with_shared(cx, |g| {
        g.reset_for(key);
        match g.last_revalidation.get(&profile).copied() {
            None => {
                g.last_revalidation.insert(profile.clone(), now);
                false
            }
            Some(prev) if now.saturating_duration_since(prev) >= interval => {
                g.last_revalidation.insert(profile.clone(), now);
                true
            }
            Some(_) => false,
        }
    });
    if !due {
        return false;
    }
    match http_override.cloned().or_else(|| rest_client(ws)) {
        Some(http) => {
            refresh_session_meta_and_sync_list(ws, &http, &profile, window, cx);
            // Only reads this connection has already made, so an old gateway is not probed.
            let had = |cx: &mut App, sk| with_shared(cx, |g| g.has_fetched(&sk));
            if had(cx, SyncKey::Routines(profile.clone())) {
                refresh_routines_with_http(ws, &http, &profile, true, window, cx);
            }
            if had(cx, SyncKey::SidebarUsage) {
                refresh_sidebar_usage_with_http(ws, &http, &profile, true, window, cx);
            }
        }
        None => {
            cx.update_global::<Pcg, _>(|g, _| {
                if g.0.phase == Phase::Online {
                    g.0.list(false);
                }
            });
        }
    }
    true
}

/// Hard cap on per-connection poll cooldown maps (`last_list_poll`, `last_tail_poll`, `delegate_poll`).
pub(super) const MAX_POLL_TIMESTAMPS: usize = 128;

/// Inserts `at` for `key` when newer, evicting the oldest entry if `map` is already at `cap`.
pub(super) fn put_poll<K: Eq + std::hash::Hash + Clone>(
    map: &mut std::collections::HashMap<K, std::time::Instant>,
    key: K,
    at: std::time::Instant,
) {
    if let Some(prev) = map.get_mut(&key) {
        if at > *prev {
            *prev = at;
        }
        return;
    }
    while map.len() >= MAX_POLL_TIMESTAMPS {
        let Some(oldest) = map.iter().min_by_key(|(_, t)| **t).map(|(k, _)| k.clone()) else {
            break;
        };
        map.remove(&oldest);
    }
    map.insert(key, at);
}

/// Returns active protocol tab `view_id`s when `ProtocolClientGlobal` is installed.
pub(super) fn live_view_ids(cx: &gpui::App) -> Option<std::collections::HashSet<u64>> {
    cx.try_global::<Pcg>()
        .map(|g| g.0.tabs.iter().map(|t| t.view_id).collect())
}

/// Installs one `on_window_closed` listener that drops released workspaces from `hidden_since`.
pub(super) fn install_hidden_cleanup(cx: &mut gpui::App) {
    cx.set_global(super::SharedSidecarGlobal::default());
    cx.on_window_closed(|cx, _| {
        if !cx.has_global::<super::SharedSidecarGlobal>() {
            return;
        }
        let live: std::collections::HashSet<gpui::EntityId> = cx
            .windows()
            .into_iter()
            .filter_map(|w| {
                w.downcast::<crate::workspace::WingsWorkspace>()?
                    .entity(cx)
                    .ok()
            })
            .map(|e| e.entity_id())
            .collect();
        cx.update_global::<super::SharedSidecarGlobal, _>(|g, _| {
            g.hidden_since.retain(|id, _| live.contains(id));
        });
    })
    .detach();
}
