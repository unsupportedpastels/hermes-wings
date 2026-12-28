//! The Overview of the open group chat, beside it in the panel one agent's Overview uses.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Context, Div, Window};
use wings_i18n::generated::strings as S;
use wings_overview::group::{GroupMember, GroupOverview, GroupTone, render_group_overview};
use wings_overview::model::{ItemFilter, NeedsYouItem, OverviewAction, OverviewState};
use wings_protocol::chat_items::{ArtifactKind, ChatItem, ChatItemsSummary};
use wings_protocol::groups::CanonicalRoomMember;
use wings_protocol::groups::attachments::{AttachmentKind, parse_event_attachments};
use wings_protocol::groups_room::{
    CanonicalPendingAction, CanonicalRoomEvent, canonical_approval_preview, parse_room_event_text,
    resolve_member_name,
};
use wings_protocol::groups_status::{MemberOutcome, MemberStatus, PeerStatus, peer_status};
use wings_ui::Theme;

use super::super::room::{ActiveGroupRoom, can_dispatch_live};
use super::{activity, attachments, fill_tpl, member_editor, settings};
use crate::live_project::live_project_glue::overview_avatar_for_profile;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_actions::browser_pane;

const FILE: &str = "file:";

/// How long the log was, and what it held.
type Found = ((usize, u64), Rc<ChatItemsSummary>);

/// The files and links of a group, read again only when its log grew.
#[derive(Default)]
pub(crate) struct ItemsCache {
    found: RefCell<Option<Found>>,
    pub(crate) filter: ItemFilter,
}

impl ItemsCache {
    fn read(&self, room: &ActiveGroupRoom) -> Rc<ChatItemsSummary> {
        let from = (room.events.len(), room.last_seq);
        let mut found = self.found.borrow_mut();
        if let Some((_, items)) = found.as_ref().filter(|(seen, _)| *seen == from) {
            return Rc::clone(items);
        }
        let items = Rc::new(items_of(&room.events));
        *found = Some((from, Rc::clone(&items)));
        items
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

/// The addresses in a message.
fn links(text: &str) -> Vec<&str> {
    let ends = |c: char| c.is_whitespace() || "<>()[]\"'".contains(c);
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("http") {
        rest = &rest[at..];
        let host = rest
            .strip_prefix("https://")
            .or_else(|| rest.strip_prefix("http://"));
        let Some(host) = host else {
            rest = &rest[4..];
            continue;
        };
        let start = rest.len() - host.len();
        let end = start + host.find(ends).unwrap_or(host.len());
        let link = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if link.len() > start {
            found.push(link);
        }
        rest = &rest[end..];
    }
    found
}

/// `docs.example.test/notes`.
fn link_label(link: &str) -> String {
    let rest = link.split_once("://").map_or(link, |(_, rest)| rest);
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    rest.trim_end_matches('/').to_owned()
}

/// Newest first, each once.
fn items_of(events: &[CanonicalRoomEvent]) -> ChatItemsSummary {
    let mut all = ChatItemsSummary::default();
    let mut seen = std::collections::HashSet::new();
    let messages = |e: &&CanonicalRoomEvent| e.kind.starts_with("message.");
    for event in events.iter().rev().filter(messages) {
        for file in parse_event_attachments(event) {
            let from = event.event_id.as_deref().unwrap_or_default();
            if !seen.insert(file.attachment_id.clone()) {
                continue;
            }
            let ending = file.name.rsplit_once('.').map(|(_, end)| end);
            let ending = ending.filter(|e| (1..=5).contains(&e.len()));
            let image = file.kind == AttachmentKind::Image;
            all.file_count += 1;
            all.items.push(ChatItem {
                id: format!("{FILE}{from}:{}", file.attachment_id),
                kind: if image {
                    ArtifactKind::Image
                } else {
                    ArtifactKind::File
                },
                badge: ending.unwrap_or(file.kind.as_str()).to_uppercase(),
                value: file.name.clone(),
                href: String::new(),
                label: file.name,
                session_id: String::new(),
                timestamp_ms: 0,
            });
        }
        for link in links(&parse_room_event_text(event)) {
            if !seen.insert(link.to_owned()) {
                continue;
            }
            all.web_count += 1;
            all.items.push(ChatItem {
                id: link.to_owned(),
                kind: ArtifactKind::Link,
                value: link.to_owned(),
                href: link.to_owned(),
                label: link_label(link),
                badge: "LINK".to_owned(),
                session_id: String::new(),
                timestamp_ms: 0,
            });
        }
    }
    all
}

fn member_state(status: &MemberStatus, peer: Option<PeerStatus>) -> (String, GroupTone) {
    let gone = (S::BOTS_CANONICAL_PEER_OFFLINE_BADGE, GroupTone::Offline);
    let (word, tone) = match (peer, status) {
        (Some(PeerStatus::Expired), _) => {
            (S::BOTS_CANONICAL_PEER_REJOIN_BADGE, GroupTone::Attention)
        }
        (Some(PeerStatus::Missing), _) => (
            S::BOTS_CANONICAL_PEER_NOT_JOINED_BADGE,
            GroupTone::Attention,
        ),
        (Some(PeerStatus::Away), _) => gone,
        (_, MemberStatus::Ended(MemberOutcome::Unavailable)) => gone,
        (_, MemberStatus::Working(_)) => (S::BOTS_CANONICAL_ROW_WORKING, GroupTone::Working),
        (_, MemberStatus::Queued) => (S::BOTS_CANONICAL_MEMBER_QUEUED, GroupTone::Working),
        (_, MemberStatus::Ended(MemberOutcome::Failed { .. })) => {
            (S::BOTS_CANONICAL_STATUS_FAILED, GroupTone::Failed)
        }
        _ => (S::BOTS_CANONICAL_STATUS_IDLE, GroupTone::Ready),
    };
    (capital(word), tone)
}

fn needs(action: &CanonicalPendingAction, members: &[CanonicalRoomMember]) -> NeedsYouItem {
    let member = members.iter().find(|m| m.member_id == action.member_id);
    let name = member.map_or(action.member_id.as_str(), resolve_member_name);
    let say = |tpl| fill_tpl(tpl, &[("name", name)]);
    let title = match action.kind.as_str() {
        "approval" => {
            let asks = canonical_approval_preview(action);
            let said = [asks.description, asks.actual_command];
            let said = said.into_iter().find(|t| !t.trim().is_empty());
            said.unwrap_or_else(|| say(S::BOTS_CANONICAL_PENDING_APPROVAL))
        }
        "retry" => say(S::BOTS_CANONICAL_PENDING_RETRY),
        "discard" => say(S::BOTS_CANONICAL_PENDING_DISCARD),
        _ => name.to_owned(),
    };
    NeedsYouItem {
        id: format!("{}:{}", action.kind, action.task_id),
        kind: action.kind.clone(),
        title,
        subtitle: None,
        session_id: action.task_id.clone(),
    }
}

pub(super) fn build(ws: &Ws, room: &ActiveGroupRoom) -> GroupOverview {
    let (live, driver) = (room.live(), room.state_meta.driver_status.as_ref());
    let members = room.room.as_ref().map_or(&[][..], |r| &r.members);
    let waits = driver.map_or(&[][..], |d| &d.pending_actions);
    let (status, tone) = match driver {
        None => (S::SHELL_GATEWAY_MENU_OFFLINE.to_owned(), GroupTone::Offline),
        Some(_) if !waits.is_empty() => (
            S::SIDEBAR_ROW_STATUS_NEEDS_YOU.to_owned(),
            GroupTone::Attention,
        ),
        Some(_) => activity::headline(&live, driver, members)
            .unwrap_or_else(|| (S::BOTS_ROSTER_READY.to_owned(), GroupTone::Ready)),
    };
    let now = activity::now_s();
    let face = |member: &CanonicalRoomMember| {
        let peer = peer_status(member, driver);
        let there = member
            .target
            .as_ref()
            .and_then(|t| t.get("profile")?.as_str());
        let there = there.filter(|_| peer.is_some());
        let own = [&member.profile, &member.handle, &member.member_id];
        let own = own.into_iter().find(|p| !p.is_empty());
        let profile = there.or(own.map(String::as_str)).unwrap_or_default();
        let status = live.status(&member.member_id);
        let (state, tone) = member_state(status, peer);
        let says = match peer {
            None | Some(PeerStatus::Ready) => activity::status_text(status, now),
            Some(_) => state.clone(),
        };
        GroupMember {
            id: member.member_id.clone(),
            profile: profile.to_owned(),
            name: resolve_member_name(member).to_owned(),
            // A profile of another computer may share its name with one here.
            avatar: peer
                .is_none()
                .then(|| overview_avatar_for_profile(&ws.workspace, &ws.live, profile))
                .flatten(),
            state,
            says,
            tone,
        }
    };
    let context = room.state_meta.context.as_ref();
    GroupOverview {
        name: room.title().to_owned(),
        status,
        tone,
        members: members.iter().map(face).collect(),
        can_manage: member_editor::can_manage_members(ws, room),
        can_edit: settings::offered(room),
        purpose: context.map_or_else(String::new, |c| c.purpose.trim().to_owned()),
        panel: OverviewState {
            needs_you: waits.iter().map(|a| needs(a, members)).collect(),
            items: ChatItemsSummary::clone(&room.items.read(room)),
            item_filter: room.items.filter,
            more_open: ws.workspace.overview.more_open,
            ..OverviewState::default()
        },
    }
}

/// The panel for the open group, or `None` while a chat with one agent is open.
pub(crate) fn render(ws: &Ws, header: bool, theme: &Theme, cx: &Context<Ws>) -> Option<Div> {
    let group = build(ws, ws.group_chats.active_room.as_ref()?);
    let weak = cx.weak_entity();
    Some(render_group_overview(
        &group,
        header,
        theme,
        move |action, window, cx| {
            _ = weak.update(cx, |ws, cx| ws.handle_overview_action(action, window, cx));
        },
    ))
}

/// Takes the actions that mean something else for a group. `false`: not one of them.
pub(crate) fn act(
    ws: &mut Ws,
    action: &OverviewAction,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(room) = ws.group_chats.active_room.as_mut() else {
        return false;
    };
    match action {
        OverviewAction::OpenNeedsYou(_) => room.scroll.to_end(),
        OverviewAction::SetItemFilter(filter) => room.items.filter = *filter,
        OverviewAction::OpenItem(id) => {
            let Some((event, file)) = id.strip_prefix(FILE).and_then(|f| f.split_once(':')) else {
                browser_pane::open_link(ws, id, Some(window), cx);
                return true;
            };
            let (id, event, file) = (room.room_id.clone(), event.to_owned(), file.to_owned());
            if can_dispatch_live(ws) {
                _ = attachments::dl_run(ws, Some(&id), (event, file, None), cx);
            }
        }
        OverviewAction::ManageMembers => member_editor::toggle_editor(ws, Some(window), cx),
        OverviewAction::OpenPurpose => settings::open(ws, window, cx),
        _ => return false,
    }
    cx.notify();
    true
}

#[cfg(test)]
#[path = "group_chat_overview_tests.rs"]
mod tests;
