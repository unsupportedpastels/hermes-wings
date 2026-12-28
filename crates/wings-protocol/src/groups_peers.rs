//! Agents of other computers in a group chat (Desktop
//! plugins/hermes-bots/canonical-group-peers.ts). The group lives on one gateway, the
//! home. A member of another computer is pinned to that computer's gateway: that gateway
//! invites it and hands out a grant for this one group and member, and the home registers
//! the grant. This client only carries the grant from one to the other.

use serde_json::{Value, json};

use crate::groups::{CanonicalRoom, CanonicalRoomMember};

pub const METHOD_PEER_INVITE: &str = "groups.peer.invite";
pub const METHOD_PEER_REGISTER: &str = "groups.peer.register";
pub const METHOD_PEER_REVOKE: &str = "groups.peer.revoke";

/// The longest a grant may start turns, and the longest the home may renew it.
const TTL_SECONDS: u64 = 86_400;
const RENEWAL_SECONDS: u64 = 30 * 86_400;

/// What another computer's `groups.capabilities` says about lending one of its agents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerTarget {
    Ready {
        /// Its gateway's id, which a member of it is pinned to.
        gateway: String,
        digest: String,
        /// It lets the home renew a grant.
        renewal: bool,
    },
    Refused {
        gateway: Option<String>,
        /// A code; never shown.
        reason: String,
    },
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().filter(|t| !t.trim().is_empty())
}

fn lists(value: &Value, key: &str, want: &Value) -> bool {
    value[key].as_array().is_some_and(|all| all.contains(want))
}

/// What the home will ask of that gateway when it registers the grant.
fn catalog_problem(catalog: &Value, gateway: Option<&str>, profile: &str) -> Option<&'static str> {
    if !lists(catalog, "protocol_versions", &json!(2))
        || !lists(catalog, "link_modes", &json!("direct"))
    {
        return Some("peer_target_unsupported");
    }
    if catalog["persistent_process"] != true {
        return Some("persistent_process_required");
    }
    if catalog["text"] != true || catalog["attachments"] != false {
        return Some("text_only_required");
    }
    if catalog["execution_policy"]["target_profile"] != profile {
        return Some("peer_target_unsupported");
    }
    if catalog["endpoint"]["available"] != true || text(&catalog["endpoint"], "url").is_none() {
        return Some("endpoint_required");
    }
    let same = gateway.is_some() && text(catalog, "installation_id") == gateway;
    (!same || text(catalog, "catalog_digest").is_none()).then_some("room_link_unavailable")
}

/// Whether the gateway that answered `groups.capabilities` can lend `profile`.
pub fn peer_target(answer: &Value, profile: &str) -> PeerTarget {
    let gateway = text(answer, "authority_gateway_id");
    let refused = |reason: &str| PeerTarget::Refused {
        gateway: gateway.map(str::to_owned),
        reason: reason.to_owned(),
    };
    if !lists(answer, "methods", &json!(METHOD_PEER_INVITE)) {
        return refused("peer_invite_unsupported");
    }
    let link = &answer["room_link"];
    if link["enabled"] != true {
        return refused(text(link, "reason").unwrap_or("room_link_unavailable"));
    }
    let catalog = &link["catalog"];
    if let Some(problem) = catalog_problem(catalog, gateway, profile) {
        return refused(problem);
    }
    match (gateway, text(catalog, "catalog_digest")) {
        (Some(gateway), Some(digest)) => PeerTarget::Ready {
            gateway: gateway.to_owned(),
            digest: digest.to_owned(),
            renewal: lists(answer, "features", &json!("peer_renewal_horizon")),
        },
        _ => refused("room_link_unavailable"),
    }
}

/// The gateway, agent and settings a member of another computer was added with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerPin {
    pub gateway: String,
    pub digest: String,
    pub profile: String,
}

impl PeerPin {
    pub fn of(member: &CanonicalRoomMember) -> Option<Self> {
        let target = member.target.as_ref().filter(|t| t["kind"] == "peer")?;
        let part = |key| text(target, key).map(str::to_owned);
        Some(Self {
            gateway: part("installation_id")?,
            digest: part("capability_digest")?,
            profile: part("profile")?,
        })
    }

    /// The `target` of a member that will be pinned like this.
    pub fn to_target(&self) -> Value {
        json!({ "kind": "peer", "peer_id": self.gateway, "installation_id": self.gateway,
            "capability_digest": self.digest, "profile": self.profile })
    }

    /// How well a gateway's answer serves this member: 0 another computer; 1 that one,
    /// which cannot lend now; 2 ready with other settings; 3 ready as pinned; 4 that, and
    /// it can be renewed.
    pub fn rank(&self, target: &PeerTarget) -> u8 {
        match target {
            PeerTarget::Refused { gateway, .. } => {
                u8::from(gateway.as_deref() == Some(self.gateway.as_str()))
            }
            PeerTarget::Ready { gateway, .. } if *gateway != self.gateway => 0,
            PeerTarget::Ready { digest, .. } if *digest != self.digest => 2,
            PeerTarget::Ready { renewal, .. } => 3 + u8::from(*renewal),
        }
    }
}

/// Which group on which gateway a grant is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomAuthority {
    pub room_id: String,
    pub gateway: String,
    pub epoch: u64,
}

impl RoomAuthority {
    pub fn of(room: &CanonicalRoom) -> Option<Self> {
        let gateway = room.authority_gateway_id.clone();
        Some(Self {
            room_id: room.room_id.clone(),
            gateway: gateway.filter(|g| !g.is_empty())?,
            epoch: room.authority_epoch?,
        })
    }

    /// The same group on the same gateway, and whether it ended.
    pub fn ended(&self, room: &CanonicalRoom) -> Option<bool> {
        (Self::of(room).as_ref() == Some(self)).then_some(room.disbanded_at.is_some())
    }
}

/// `groups.peer.invite` for the member's own gateway.
pub fn invite_params(room: &RoomAuthority, member: &str, pin: &PeerPin, renewal: bool) -> Value {
    let mut params = json!({ "profile": pin.profile, "room_id": room.room_id,
        "member_id": member, "home_install_id": room.gateway,
        "authority_gateway_id": room.gateway, "authority_epoch": room.epoch,
        "ttl_seconds": TTL_SECONDS });
    if renewal {
        params["status_ttl_seconds"] = json!(RENEWAL_SECONDS);
    }
    params
}

/// `groups.peer.register` for the home, out of the invitation. `None` unless the pinned
/// gateway answered: its grant goes only to the address in its own pinned catalog.
pub fn register_params(
    home_profile: &str,
    room: &RoomAuthority,
    member: &str,
    pin: &PeerPin,
    invitation: &Value,
) -> Option<Value> {
    let catalog = &invitation["catalog"];
    let grant = text(invitation, "grant")?;
    let endpoint = text(&catalog["endpoint"], "url")?;
    let same = text(catalog, "installation_id") == Some(pin.gateway.as_str())
        && text(catalog, "catalog_digest") == Some(pin.digest.as_str())
        && text(&invitation["endpoint"], "url") == Some(endpoint);
    same.then(|| {
        json!({ "profile": home_profile, "room_id": room.room_id, "member_id": member,
            "target_url": endpoint, "target_profile": invitation["target_profile"],
            "grant": grant, "catalog": catalog })
    })
}

/// The home says the grant is registered for the pinned gateway.
pub fn registered(receipt: &Value, pin: &PeerPin) -> bool {
    receipt["registered"] == true && receipt["target_install_id"] == pin.gateway.as_str()
}

#[cfg(test)]
#[path = "groups_peers_tests.rs"]
mod tests;
