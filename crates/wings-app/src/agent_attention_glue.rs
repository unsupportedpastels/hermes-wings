//! Which agents need the user, also when their chats are not open here or they are hidden.
//!
//! Each agent is asked once per connection with one small `session.active_list`, then again when
//! `sessions.changed` names it, and every 20 seconds while a turn of its runs or waits in a chat
//! that nothing else follows. That goes on while the window is hidden, so that it can notify.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Window};
use serde_json::json;
use wings_protocol::core::active_sessions::SESSION_ACTIVE_LIST_METHOD;
use wings_protocol::core::elsewhere::{Attention, Pace, Signal, first_by_agent, unix_now};
use wings_protocol::core::{Client, Phase};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_sidebar::model::{SessionDotState, encode_fleet_agent_target};

use super::live_pump;
use super::sync::repair::REMOTE_BUSY_RECHECK;
use super::sync::{begin_shared_flight, fan_out_siblings, finish_shared_flight, rest_client};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest::proxy_get;
use crate::workspace::WingsWorkspace;
use crate::workspace::cached_panes::redraw_sidebar;

#[path = "machine_attention_glue.rs"]
pub(crate) mod machines;
#[path = "group_waiting_glue.rs"]
pub(crate) mod rooms;

type C<'a> = Context<'a, WingsWorkspace>;

const OWNERS: &str = "elsewhere-owners";
/// Least time between reads that changes ask for.
const GAP: Duration = Duration::from_secs(5);
/// How often every agent is asked on a gateway that pushes no changes.
const NO_PUSH_ROUND: Duration = Duration::from_secs(60);
const OWNERS_PATH: &str = "/api/profiles/sessions";
const OWNERS_QUERY: &str = "limit=100&order=recent";

pub(crate) fn tick_at(
    ws: &mut WingsWorkspace,
    visible: bool,
    now: Instant,
    http: Option<&HttpProxyClient>,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    if !ws.is_live_mode() || ws.live.last_phase != Some(Phase::Online) || !cx.has_global::<Pcg>() {
        return;
    }
    let pace = Pace {
        now,
        gap: GAP,
        recheck: REMOTE_BUSY_RECHECK,
        round: NO_PUSH_ROUND,
    };
    let (asked, unowned, open) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        // Also while a chat of another machine is in front.
        let front = c.focus_home();
        let open = c.note_open_waits(unix_now());
        let (agents, round) = c.take_elsewhere_due(pace, visible);
        // A local sibling may be in front too. Only the main socket may
        // read another agent's list, and only for this machine's roster.
        if !agents.is_empty() {
            c.focus_slot(0);
        }
        let ask = |agent: String| {
            let reply = c.agent_rpc(Some(&agent), SESSION_ACTIVE_LIST_METHOD, json!({}));
            (agent, round, reply)
        };
        let asked: Vec<_> = agents.into_iter().map(ask).collect();
        let unowned = c.unowned_live();
        c.focus_slot(front);
        (asked, unowned, open)
    });
    // Not a window's task: one that closes would leave its agent unasked for the others.
    for (agent, round, reply) in asked {
        App::spawn(cx, async move |cx| {
            let reply = reply.recv().await.ok().and_then(Result::ok);
            cx.update(|cx| {
                let news = cx.update_global::<Pcg, _>(|g, _| {
                    g.0.answer_elsewhere(&agent, round, reply.as_ref(), unix_now())
                });
                if news {
                    refresh_windows(cx);
                }
            });
        })
        .detach();
    }
    if !unowned.is_empty() {
        ask_owners(ws, unowned, http.cloned(), w, cx);
    }
    machines::tick(ws, now, cx);
    rooms::tick(ws, now, cx);
    if open {
        cx.defer(refresh_windows);
    }
    if visible && ws.workspace.sidebar.advance_waiting(unix_now()) {
        // A minute passed for someone who waits: only what shows the time is drawn again.
        if ws.shell.notifications_open {
            cx.notify();
        } else {
            redraw_sidebar(ws, cx);
        }
    }
}

pub(crate) fn refresh_windows(cx: &mut App) {
    for handle in cx.windows() {
        if let Some(handle) = handle.downcast::<WingsWorkspace>() {
            let _ = handle.update(cx, |ws, w, cx| {
                if ws.is_live_mode() {
                    live_pump::sync_for_window(ws, w, cx, false);
                }
            });
        }
    }
}

/// Looks up the agents of live chats that no change event has named.
fn ask_owners(
    ws: &WingsWorkspace,
    ids: Vec<String>,
    http: Option<HttpProxyClient>,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    let Some(http) = http.or_else(|| rest_client(ws)) else {
        return;
    };
    let Some((key, token)) = begin_shared_flight(ws, OWNERS, true, cx) else {
        return;
    };
    let read = cx.background_executor().spawn(async move {
        proxy_get(
            &http,
            OWNERS_PATH,
            Some(OWNERS_QUERY.into()),
            "agents of live chats",
        )
    });
    cx.spawn_in(w, async move |weak, cx| {
        let reply = read.await.ok();
        let _ = weak.update_in(cx, |ws, w, cx| {
            let done = finish_shared_flight(&key, OWNERS, token, reply.is_some(), cx);
            let Some(reply) = reply.filter(|_| done.current) else {
                return;
            };
            if cx.update_global::<Pcg, _>(|g, _| g.0.learn_owners(&ids, &reply)) {
                live_pump::sync_for_window(ws, w, cx, false);
                fan_out_siblings(w.window_handle(), &key, cx, |_| true);
            }
        });
    })
    .detach();
}

/// Puts what the agents want on their cards and in the list of hidden agents.
pub(crate) fn hydrate(client: &Client, ws: &mut LoadedWorkspace) {
    let mut signals = client.agent_attention();
    let mut attention: HashMap<String, Attention> = signals
        .iter()
        .map(|(p, s)| (p.clone(), s.attention))
        .collect();
    let waits = |all: &[(String, Signal)]| {
        let all = all.iter().filter(|(_, s)| s.attention.waits());
        all.cloned().collect::<Vec<_>>()
    };
    ws.sidebar.waiting_chats = waits(&client.signals());
    ws.sidebar.heard_machines = client.machines().keys().cloned().collect();
    for (machine, said) in client.machines() {
        // What a chat open here asks is known from its own tab.
        let keyed = said.iter().map(|(agent, signal)| {
            let key = encode_fleet_agent_target(machine, agent);
            (key, signal.clone())
        });
        let said: Vec<_> = keyed
            .filter(|(key, s)| !client.is_told_by_tab_of(key, &s.chat))
            .collect();
        ws.sidebar.waiting_chats.extend(waits(&said));
        for (key, signal) in first_by_agent(&said) {
            let known = attention.get(&key);
            if known.is_none_or(|known| signal.attention < *known) {
                attention.insert(key.clone(), signal.attention);
                signals.insert(key, signal);
            }
        }
    }
    for agent in &ws.agents {
        if agent.routines.iter().any(|r| r.failed) {
            claim(&mut attention, &agent.card.profile, Attention::Failed);
        }
        if agent.card.dot_state == SessionDotState::Unread {
            claim(&mut attention, &agent.card.profile, Attention::Unread);
        }
    }
    let active = &ws.active_profile;
    let cards = ws.agents.iter_mut().map(|a| &mut a.card);
    for card in cards.chain(&mut ws.sidebar.agents) {
        // The active agent's card already speaks for its chats.
        if card.profile != *active
            && let Some(dot) = attention.get(&card.profile).and_then(|a| dot_of(*a))
        {
            card.dot_state = dot;
        }
    }
    // A failed routine, say, outranks what the chat has to tell.
    ws.sidebar.attention_chats = signals
        .into_iter()
        .filter(|(p, s)| attention.get(p) == Some(&s.attention) && !s.chat.is_empty())
        .collect();
    ws.sidebar.agent_attention = attention;
    ws.sidebar.advance_waiting(unix_now());
}

fn claim(all: &mut HashMap<String, Attention>, profile: &str, attention: Attention) {
    let slot = all.entry(profile.to_owned()).or_insert(attention);
    *slot = attention.min(*slot);
}

const fn dot_of(attention: Attention) -> Option<SessionDotState> {
    match attention {
        Attention::Approval | Attention::Input => Some(SessionDotState::NeedsInput),
        Attention::Running => Some(SessionDotState::Working),
        Attention::Failed | Attention::Unread => None,
    }
}
