//! Agents of other computers in a group chat: invites them, renews their access, and says
//! what is wrong when one is not there (Desktop
//! plugins/hermes-bots/{canonical-group-peers.ts,canonical-group-peer-join.tsx}).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Value, json};
use wings_i18n::generated::strings as S;
use wings_protocol::groups::{self as g, CanonicalRoom, CanonicalRoomMember, GroupCreateRequest};
use wings_protocol::groups_peers::{self as gp, PeerPin, PeerTarget, RoomAuthority};
use wings_protocol::groups_room::{self as gr, resolve_member_name};
use wings_protocol::groups_status::{PeerStatus, peer_status};
use wings_protocol::transport::split_group_refusal;
use wings_shell::model::ToastTone;

use super::peer_link::{PeerRoute, ask};
use super::rpc::{FlightFence, fence_for, is_scope_stale, send_rpc, upsert_room};
use super::{norm_conn, room};
use crate::workspace::WingsWorkspace as Ws;

type WsCx<'a> = Context<'a, Ws>;
type Key = (String, String);

/// Shorter than the day a grant may start turns, so the home can still renew it.
const FRESH: Duration = Duration::from_secs(20 * 60 * 60);
const AGAIN: Duration = Duration::from_secs(5 * 60);

/// Why a member has not joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum JoinError {
    /// No saved computer here is the one it runs on.
    NoConnection,
    /// Its computer's agent settings are not the ones the group was made with.
    Changed,
    Unconfirmed,
    Ended,
    /// A gateway's reason: a known code or a sentence.
    Refused(String),
}

/// What this window knows about members of other computers, by group and member.
#[derive(Default)]
pub(crate) struct Peers {
    errors: HashMap<Key, JoinError>,
    busy: HashSet<Key>,
    /// When a member's access is renewed next.
    renew_at: HashMap<Key, Instant>,
    /// The member a new group would start without, while that is asked.
    pub(super) leaving: Option<Key>,
    replacing: bool,
    /// Why the last try to start without it failed.
    pub(super) trouble: Option<String>,
    /// The replacement asked for, kept while nobody confirmed it: asking again must open
    /// the group it may already have made.
    replacement: Option<(Key, GroupCreateRequest)>,
}

impl Peers {
    pub(super) fn is_replacing(&self) -> bool {
        self.replacing
    }

    /// `false` while the new group is being made: the question stays.
    pub(super) fn close_question(&mut self) -> bool {
        if self.replacing {
            return false;
        }
        self.trouble = None;
        self.leaving.take().is_some()
    }
}

fn fill(tpl: &str, name: &str, reason: &str) -> String {
    tpl.replace("{name}", name).replace("{reason}", reason)
}

/// What to change on the other computer, for a known code.
fn setup_text(code: &str) -> Option<&'static str> {
    Some(match code {
        "api_server_required" => S::BOTS_CANONICAL_PEER_SETUP_API_SERVER,
        "durable_run_storage_required" => S::BOTS_CANONICAL_PEER_SETUP_RUN_STORAGE,
        "gateway_roomlink_secret_unavailable" => S::BOTS_CANONICAL_PEER_SETUP_ROOM_KEY,
        "execution_policy_unsupported" => S::BOTS_CANONICAL_PEER_SETUP_APPROVALS,
        "endpoint_required" => S::BOTS_CANONICAL_PEER_SETUP_ADDRESS,
        "persistent_process_required" => S::BOTS_CANONICAL_PEER_SETUP_BACKGROUND,
        "peer_invite_unsupported"
        | "peer_target_unsupported"
        | "text_only_required"
        | "room_link_unavailable" => S::BOTS_CANONICAL_PEER_SETUP_UPDATE,
        _ => return None,
    })
}

/// Why `connection` cannot lend an agent, and what to change there.
pub(crate) fn target_text(code: &str, connection: &str) -> String {
    let why = setup_text(code).unwrap_or(S::BOTS_CANONICAL_PEER_SETUP_GENERIC);
    let tpl = S::BOTS_CANONICAL_PEER_TARGET_SETUP;
    tpl.replace("{connection}", connection)
        .replace("{reason}", why)
}

fn join_text(error: &JoinError, name: &str) -> String {
    let changed = S::BOTS_CANONICAL_PEER_JOIN_CHANGED;
    let refused = |message: &str| {
        let (text, code) = split_group_refusal(message);
        match code.unwrap_or(text) {
            "peer_unreachable" => fill(S::BOTS_CANONICAL_PEER_JOIN_UNREACHABLE, name, ""),
            "peer_target_mismatch" => fill(changed, name, ""),
            code => {
                let plain;
                let why = match setup_text(code) {
                    Some(known) => known,
                    None => {
                        plain = wings_protocol::core::plain_reason::apply(
                            wings_protocol::core::plain_reason::Asked::Change,
                            text,
                        );
                        &plain
                    }
                };
                fill(S::BOTS_CANONICAL_PEER_JOIN_FAILED, name, why)
            }
        }
    };
    match error {
        JoinError::NoConnection => fill(S::BOTS_CANONICAL_PEER_JOIN_CONNECT, name, ""),
        JoinError::Changed => fill(changed, name, ""),
        JoinError::Unconfirmed => fill(S::BOTS_CANONICAL_PEER_JOIN_UNCONFIRMED, name, ""),
        JoinError::Ended => S::BOTS_CANONICAL_CREATE_ENDED.to_owned(),
        JoinError::Refused(code) => refused(code),
    }
}

/// The home's gateway did not answer: what it did is not known.
fn uncertain(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    let unconfirmed = S::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_ascii_lowercase();
    message.contains(&unconfirmed)
        || [
            "outcome unknown",
            "not known whether",
            "timed out",
            "disconnected",
            "not connected",
            "offline",
        ]
        .iter()
        .any(|part| message.contains(part))
}

pub(super) fn offers(ws: &Ws, method: &str) -> bool {
    let known = ws.group_chats.last_capabilities.as_ref();
    let methods = known.and_then(|c| c.methods.as_ref());
    methods.is_some_and(|all| all.iter().any(|m| m == method))
}

/// The other computers here whose agent `profile` could be the pinned one.
fn routes(ws: &Ws, profile: &str) -> Vec<PeerRoute> {
    let home = norm_conn(&ws.workspace.connection_id);
    let Some(fleet) = ws.live.cached_fleet_roster.as_ref() else {
        return Vec::new();
    };
    let mut found: Vec<PeerRoute> = Vec::new();
    for agent in &fleet.agents {
        let id = agent.connection_id.trim();
        let new = found.iter().all(|r| r.connection_id != id);
        if id != home && agent.target_profile == profile && new {
            found.push(PeerRoute {
                connection_id: id.to_owned(),
                profile: profile.to_owned(),
            });
        }
    }
    found
}

/// Retry can help a member whose computer this client reaches.
fn reaches(ws: &Ws, pin: &PeerPin) -> bool {
    let home = norm_conn(&ws.workspace.connection_id);
    let fleet = ws.live.cached_fleet_roster.as_ref();
    fleet.is_some_and(|fleet| {
        fleet.sources.iter().any(|s| {
            let install = s.install_id.as_deref().unwrap_or_default();
            let same = pin.gateway == install || pin.gateway == format!("install:{install}");
            s.reachable && !install.is_empty() && same && s.connection_id.trim() != home
        })
    })
}

/// The open group on its own gateway.
#[derive(Clone)]
struct Home {
    profile: String,
    room: RoomAuthority,
    fence: FlightFence,
}

impl Home {
    fn of(ws: &Ws, room: &CanonicalRoom, profile: &str, cx: &WsCx<'_>) -> Option<Self> {
        Some(Self {
            profile: profile.to_owned(),
            room: RoomAuthority::of(room)?,
            fence: fence_for(ws, 0, cx),
        })
    }

    /// Asks the home. `None`: this client is connected elsewhere now, and nothing was sent.
    async fn ask(
        &self,
        ws: &WeakEntity<Ws>,
        method: &'static str,
        params: Value,
        cx: &mut AsyncApp,
    ) -> Option<Result<Value, String>> {
        let sent = ws.update(cx, |ws, cx| {
            // A grant for this group must never reach another gateway.
            let here = !is_scope_stale(ws, self.fence, cx);
            here.then(|| send_rpc(ws, &self.profile, method, params, false, cx))
                .flatten()
        });
        let answer = sent.ok()??.recv().await;
        Some(
            answer.unwrap_or_else(|_| Err(S::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned())),
        )
    }

    async fn state(
        &self,
        ws: &WeakEntity<Ws>,
        cx: &mut AsyncApp,
    ) -> Option<gr::CanonicalRoomState> {
        let params = json!({ "profile": self.profile, "room_id": self.room.room_id,
            "include_disbanded": true });
        let answer = self.ask(ws, gr::METHOD_GROUPS_STATE, params, cx).await?;
        let gone = ws.update(cx, |ws, cx| is_scope_stale(ws, self.fence, cx));
        if gone.unwrap_or(true) {
            return None;
        }
        gr::parse_room_state_result(&answer.ok()?).ok()
    }
}

/// Finds the member's computer, has it invite the member, and registers that at the home.
async fn seat(
    ws: &WeakEntity<Ws>,
    home: &Home,
    member: &CanonicalRoomMember,
    cx: &mut AsyncApp,
) -> Result<(), JoinError> {
    let pin = PeerPin::of(member).ok_or(JoinError::Changed)?;
    let call = |route: &PeerRoute, method, params| (route.clone(), method, params);
    let found = ws.update(cx, |ws, cx| {
        let found = routes(ws, &pin.profile);
        let about = json!({ "profile": pin.profile });
        let each = found.iter();
        let calls = each.map(|r| call(r, g::METHOD_GROUPS_CAPABILITIES, about.clone()));
        let answers = ask(ws, calls.collect(), cx);
        (found, answers)
    });
    let (found, answers) = found.map_err(|_| JoinError::NoConnection)?;
    let mut best: Option<(u8, usize, PeerTarget)> = None;
    while let Ok((n, answer)) = answers.recv().await {
        let Ok(answer) = answer else { continue };
        let target = gp::peer_target(&answer, &pin.profile);
        let rank = pin.rank(&target);
        if rank > best.as_ref().map_or(0, |(rank, ..)| *rank) {
            best = Some((rank, n, target));
        }
        if rank == 4 {
            break;
        }
    }
    drop(answers);
    let (route, renewal) = match best {
        None => return Err(JoinError::NoConnection),
        Some((_, _, PeerTarget::Refused { reason, .. })) => return Err(JoinError::Refused(reason)),
        Some((2, ..)) => return Err(JoinError::Changed),
        Some((_, n, PeerTarget::Ready { renewal, .. })) => (&found[n], renewal),
    };

    // Finding it can take a while: no grant is asked for a group that ended meanwhile.
    let now = home.state(ws, cx).await.ok_or(JoinError::Unconfirmed)?;
    if home.room.ended(&now.room) != Some(false) {
        return Err(JoinError::Ended);
    }
    let joined = peer_status(member, now.driver_status.as_ref()) != Some(PeerStatus::Missing);
    let id = member.member_id.as_str();
    let peer = async |method, params: Value, cx: &mut AsyncApp| {
        let answers = ws.update(cx, |ws, cx| ask(ws, vec![call(route, method, params)], cx));
        let answer = answers.ok()?.recv().await.ok();
        answer.map(|(_, out)| out)
    };
    let params = gp::invite_params(&home.room, id, &pin, renewal);
    let invitation = peer(gp::METHOD_PEER_INVITE, params, cx).await;
    let invitation = invitation
        .unwrap_or_else(|| Err("peer_unreachable".to_owned()))
        .map_err(|why| {
            if uncertain(&why) {
                JoinError::Unconfirmed
            } else {
                JoinError::Refused(why)
            }
        })?;
    let pass = gp::register_params(&home.profile, &home.room, id, &pin, &invitation);
    let pass = pass.ok_or(JoinError::Changed)?;
    let answer = home.ask(ws, gp::METHOD_PEER_REGISTER, pass, cx).await;
    let why = match answer {
        Some(Ok(receipt)) if gp::registered(&receipt, &pin) => return Ok(()),
        Some(Err(why)) if !uncertain(&why) => Some(why),
        _ => None,
    };
    let now = home.state(ws, cx).await;
    let ended = now.as_ref().and_then(|now| home.room.ended(&now.room));
    if ended == Some(true) {
        // No right to act for a group outlives the group.
        let grant = json!({ "profile": pin.profile, "grant": invitation["grant"] });
        let _ = peer(gp::METHOD_PEER_REVOKE, grant, cx).await;
        return Err(JoinError::Ended);
    }
    let there = now.and_then(|now| peer_status(member, now.driver_status.as_ref()));
    match why {
        Some(why) => Err(JoinError::Refused(why)),
        // The home shows a first join; for a renewal the old access proves nothing.
        None if !joined && ended.is_some() && there == Some(PeerStatus::Ready) => Ok(()),
        None => Err(JoinError::Unconfirmed),
    }
}

/// Runs [`seat`] and keeps what came of it.
async fn join(
    ws: &WeakEntity<Ws>,
    home: &Home,
    member: &CanonicalRoomMember,
    cx: &mut AsyncApp,
) -> Result<(), JoinError> {
    let out = seat(ws, home, member, cx).await;
    let key = (home.room.room_id.clone(), member.member_id.clone());
    let _ = ws.update(cx, |ws, cx| {
        let peers = &mut ws.group_chats.peers;
        peers.busy.remove(&key);
        let next = if out.is_ok() { FRESH } else { AGAIN };
        peers.renew_at.insert(key.clone(), Instant::now() + next);
        match &out {
            Ok(()) => _ = peers.errors.remove(&key),
            Err(why) => _ = peers.errors.insert(key, why.clone()),
        }
        cx.notify();
    });
    out
}

/// Joins `members` at once; one slow computer holds up no other.
async fn join_all(
    ws: &WeakEntity<Ws>,
    home: &Home,
    members: Vec<CanonicalRoomMember>,
    cx: &mut AsyncApp,
) -> Vec<(CanonicalRoomMember, JoinError)> {
    let mut runs = Vec::with_capacity(members.len());
    for member in members {
        let (ws, home, who) = (ws.clone(), home.clone(), member.clone());
        let run = cx.spawn(async move |cx| join(&ws, &home, &who, cx).await);
        runs.push((member, run));
    }
    let mut left = Vec::new();
    for (member, run) in runs {
        if let Err(why) = run.await {
            left.push((member, why));
        }
    }
    left
}

fn read_back(ws: &mut Ws, home: &Home, cx: &mut WsCx<'_>) {
    if is_scope_stale(ws, home.fence, cx) {
        return;
    }
    let room_id = &home.room.room_id;
    let open = ws.group_chats.active_room.as_ref();
    if open.is_some_and(|r| r.room_id == *room_id) && room::can_dispatch_live(ws) {
        room::read_after_change(ws, cx);
    }
    cx.notify();
}

fn begin(
    ws: &mut Ws,
    room: &CanonicalRoom,
    profile: &str,
    who: Vec<CanonicalRoomMember>,
    cx: &mut WsCx<'_>,
) {
    let Some(home) = Home::of(ws, room, profile, cx) else {
        return;
    };
    let peers = &mut ws.group_chats.peers;
    let who: Vec<_> = who
        .into_iter()
        .filter(|m| PeerPin::of(m).is_some())
        .filter(|m| {
            peers
                .busy
                .insert((room.room_id.clone(), m.member_id.clone()))
        })
        .collect();
    if who.is_empty() {
        return;
    }
    cx.spawn(async move |ws, cx| {
        _ = join_all(&ws, &home, who, cx).await;
        let _ = ws.update(cx, |ws, cx| read_back(ws, &home, cx));
    })
    .detach();
}

/// Invites every member of another computer into a group that was just made.
pub(super) fn invite_all(ws: &mut Ws, room: &CanonicalRoom, profile: &str, cx: &mut WsCx<'_>) {
    begin(ws, room, profile, room.members.clone(), cx);
}

/// Retry: invites one member of the open group again.
pub(super) fn retry(ws: &mut Ws, member: CanonicalRoomMember, cx: &mut WsCx<'_>) {
    let Some(open) = ws.group_chats.active_room.as_ref() else {
        return;
    };
    let (Some(room), profile) = (open.room.clone(), open.profile.clone()) else {
        return;
    };
    begin(ws, &room, &profile, vec![member], cx);
    cx.notify();
}

/// After a read of the open group: renews the access of joined members before it ends.
/// Once a day for each, not with every read.
pub(super) fn renew(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if !offers(ws, gp::METHOD_PEER_REGISTER) {
        return;
    }
    let Some(open) = ws.group_chats.active_room.as_ref().filter(|r| r.seen) else {
        return;
    };
    let (Some(room), driver) = (open.room.as_ref(), open.state_meta.driver_status.as_ref()) else {
        return;
    };
    let now = Instant::now();
    let due: Vec<_> = room
        .members
        .iter()
        .filter(|m| {
            let status = peer_status(m, driver);
            let key = (room.room_id.clone(), m.member_id.clone());
            let next = ws.group_chats.peers.renew_at.get(&key);
            matches!(status, Some(PeerStatus::Ready | PeerStatus::Expired))
                && next.is_none_or(|at| *at <= now)
                && PeerPin::of(m).is_some_and(|pin| !routes(ws, &pin.profile).is_empty())
        })
        .cloned()
        .collect();
    if !due.is_empty() {
        let (room, profile) = (room.clone(), open.profile.clone());
        begin(ws, &room, &profile, due, cx);
    }
}

/// `name`, or the first free `name 2`, `name 3`.
fn free_name(name: &str, taken: &[String]) -> String {
    let free = |n: &String| !taken.contains(n);
    let numbered = (2..100).map(|n| {
        let end = format!(" {n}");
        let keep = g::GROUP_CHAT_NAME_MAX_CHARS - end.len();
        name.chars().take(keep).collect::<String>() + &end
    });
    let mut names = std::iter::once(name.to_owned()).chain(numbered);
    names.find(free).unwrap_or_else(|| name.to_owned())
}

/// Starts a new group with everyone but `leaving`. The old one ends only when all joined.
pub(super) fn start_without(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let Some(key) = ws.group_chats.peers.leaving.clone() else {
        return;
    };
    let Some(open) = ws.group_chats.active_room.as_ref() else {
        return;
    };
    let (Some(old), profile) = (open.room.clone(), open.profile.clone()) else {
        return;
    };
    let peers = &ws.group_chats.peers;
    if peers.replacing || old.room_id != key.0 {
        return;
    }
    let same = peers.replacement.as_ref().filter(|(k, _)| *k == key);
    let request = same.map(|(_, r)| r.clone()).unwrap_or_else(|| {
        let mut taken: Vec<_> = ws
            .group_chats
            .sidebar
            .rooms
            .iter()
            .map(|r| r.name.clone())
            .collect();
        taken.push(old.name.clone());
        let stay = old.members.iter().filter(|m| m.member_id != key.1);
        GroupCreateRequest {
            room_id: g::new_group_uuid(),
            name: free_name(&old.name, &taken),
            members: stay.cloned().collect(),
        }
    });
    let Ok(params) = g::build_create_params(&profile, &request) else {
        return;
    };
    let Some(home) = Home::of(ws, &old, &profile, cx) else {
        return;
    };
    let peers = &mut ws.group_chats.peers;
    peers.replacement = Some((key, request));
    peers.replacing = true;
    peers.trouble = None;
    cx.spawn(async move |ws, cx| {
        let made = home.ask(&ws, g::METHOD_GROUPS_CREATE, params, cx).await;
        let done = replace(&ws, &home, &old, made, cx).await;
        let _ = ws.update(cx, |ws, cx| {
            ws.group_chats.peers.replacing = false;
            let asked = ws.group_chats.peers.leaving.is_some();
            if let Err(why) = done {
                if asked {
                    // Beside its button, to read and try again.
                    ws.group_chats.peers.trouble = Some(why);
                    cx.notify();
                    return;
                }
                ws.push_toast(S::BOTS_GROUP_NEW_TITLE, Some(why), ToastTone::Warning);
            }
            cx.notify();
        });
    })
    .detach();
    cx.notify();
}

async fn replace(
    ws: &WeakEntity<Ws>,
    home: &Home,
    old: &CanonicalRoom,
    made: Option<Result<Value, String>>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let refused = || S::BOTS_CANONICAL_CREATE_REFUSED.to_owned();
    let made = match made {
        Some(Ok(made)) => made,
        Some(Err(why)) if !uncertain(&why) => {
            // It said no: the next try is a new request.
            let _ = ws.update(cx, |ws, _| ws.group_chats.peers.replacement = None);
            return Err(refused());
        }
        _ => return Err(S::BOTS_CANONICAL_CREATE_UNCERTAIN.to_owned()),
    };
    let next = g::parse_create_result(&made).map_err(|_| refused())?;
    let opened = ws.update(cx, |ws, cx| {
        if is_scope_stale(ws, home.fence, cx) {
            return None;
        }
        let peers = &mut ws.group_chats.peers;
        (peers.leaving, peers.replacement) = (None, None);
        ws.restore_root_focus(None, cx);
        let key = upsert_room(ws, next.clone(), &home.profile);
        // Only a reader who is still in the old group moves to the new one.
        let here = ws.group_chats.active_room.as_ref();
        if here.is_some_and(|r| r.room_id == old.room_id) {
            ws.group_chats.sidebar.selected_key = Some(key.clone());
            room::open_created_room(ws, next.clone(), &key, &home.profile, cx);
        }
        for m in next.members.iter().filter(|m| PeerPin::of(m).is_some()) {
            let key = (next.room_id.clone(), m.member_id.clone());
            ws.group_chats.peers.busy.insert(key);
        }
        cx.notify();
        Home::of(ws, &next, &home.profile, cx)
    });
    let Some(there) = opened.ok().flatten() else {
        return Err(S::BOTS_CANONICAL_CREATE_UNCERTAIN.to_owned());
    };
    let peers = next
        .members
        .into_iter()
        .filter(|m| PeerPin::of(m).is_some());
    let left = join_all(ws, &there, peers.collect(), cx).await;
    let _ = ws.update(cx, |ws, cx| read_back(ws, &there, cx));
    let kept = |why: &str| S::BOTS_CANONICAL_PEER_START_WITHOUT_KEPT.replace("{reason}", why);
    if !left.is_empty() {
        let mut why: Vec<_> = left
            .iter()
            .map(|(m, e)| join_text(e, resolve_member_name(m)))
            .collect();
        if left.iter().all(|(_, e)| *e != JoinError::Unconfirmed) {
            why.push(S::BOTS_CANONICAL_PEER_START_WITHOUT_RETRY.to_owned());
        }
        return Err(kept(&why.join(" ")));
    }
    let end = g::build_disband_params(&home.profile, &old.room_id, &g::new_group_uuid());
    let end = end.map_err(|_| kept(S::BOTS_CANONICAL_DISBAND_UNCONFIRMED))?;
    let ended = home.ask(ws, g::METHOD_GROUPS_DISBAND, end, cx).await;
    match ended {
        Some(Ok(v)) if g::parse_disband_result(&v).is_ok_and(|r| r.confirms_room(&old.room_id)) => {
            let _ = ws.update(cx, |ws, cx| {
                let groups = &mut ws.group_chats;
                groups.sidebar.rooms.retain(|r| r.room_id != old.room_id);
                groups.room_profiles.remove(&old.room_id);
                groups.cached_rooms.remove(&old.room_id);
                let open = groups.active_room.as_ref();
                if open.is_some_and(|r| r.room_id == old.room_id) {
                    room::close_active_room(ws, cx);
                }
                cx.notify();
            });
            Ok(())
        }
        _ => Err(kept(S::BOTS_CANONICAL_DISBAND_UNCONFIRMED)),
    }
}

/// Asks each other computer shown in the open New group dialog whether it can lend its
/// agents. Once for each time the dialog opens.
pub(super) fn check_targets(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if !offers(ws, gp::METHOD_PEER_REGISTER) {
        return;
    }
    let Some(open) = ws.group_chats.create.as_ref() else {
        return;
    };
    let ways: Vec<_> = open
        .candidates
        .iter()
        .filter_map(|c| {
            Some(PeerRoute {
                connection_id: c.connection_id.clone()?,
                profile: c.remote.as_ref()?.profile.clone(),
            })
        })
        .collect();
    if ways.is_empty() {
        return;
    }
    let calls = ways.iter().map(|way| {
        let about = json!({ "profile": way.profile });
        (way.clone(), g::METHOD_GROUPS_CAPABILITIES, about)
    });
    let answers = ask(ws, calls.collect(), cx);
    let dialog = ws.group_chats.dialog_generation;
    cx.spawn(async move |ws, cx| {
        while let Ok((n, answer)) = answers.recv().await {
            let way = &ways[n];
            // An unreachable computer keeps the line that says so.
            let Ok(answer) = answer else { continue };
            let target = gp::peer_target(&answer, &way.profile);
            let open = ws.update(cx, |ws, cx| {
                let same = ws.group_chats.dialog_generation == dialog;
                let open = ws.group_chats.create.as_mut().filter(|_| same)?;
                open.apply_peer_target(&way.connection_id, &way.profile, target);
                cx.notify();
                Some(())
            });
            if !matches!(open, Ok(Some(()))) {
                break;
            }
        }
    })
    .detach();
}

/// One member who is not there, as the open group shows it.
pub(super) struct AwayRow {
    pub(super) member: CanonicalRoomMember,
    pub(super) says: String,
    pub(super) why: Option<String>,
    pub(super) can_retry: bool,
    pub(super) can_leave: bool,
    pub(super) busy: bool,
}

pub(super) fn away(ws: &Ws, open: &room::ActiveGroupRoom) -> Vec<AwayRow> {
    let (Some(room), Some(driver)) = (&open.room, &open.state_meta.driver_status) else {
        return Vec::new();
    };
    if !offers(ws, gp::METHOD_PEER_REGISTER) {
        return Vec::new();
    }
    let peers = &ws.group_chats.peers;
    let can_leave = room.members.len() > g::GROUP_CHAT_MIN_MEMBERS
        && offers(ws, g::METHOD_GROUPS_CREATE)
        && offers(ws, g::METHOD_GROUPS_DISBAND);
    let row = |member: &CanonicalRoomMember| {
        let status = peer_status(member, Some(driver))?;
        let says = match status {
            PeerStatus::Ready => return None,
            PeerStatus::Missing => S::BOTS_CANONICAL_PEER_NOT_JOINED,
            PeerStatus::Expired => S::BOTS_CANONICAL_PEER_REJOIN,
            PeerStatus::Away => S::BOTS_CANONICAL_PEER_AWAY,
        };
        let missing = status == PeerStatus::Missing;
        let name = resolve_member_name(member);
        let key = (room.room_id.clone(), member.member_id.clone());
        let why = peers.errors.get(&key).map(|error| match missing {
            true => join_text(error, name),
            false => fill(S::BOTS_CANONICAL_PEER_RETRY_FAILED, name, ""),
        });
        Some(AwayRow {
            member: member.clone(),
            says: fill(says, name, ""),
            why,
            can_retry: missing || PeerPin::of(member).is_some_and(|pin| reaches(ws, &pin)),
            can_leave,
            busy: peers.replacing || peers.busy.contains(&key),
        })
    };
    room.members.iter().filter_map(row).collect()
}

#[cfg(test)]
#[path = "group_chat_peers_tests.rs"]
mod tests;
