//! Inbox result lifecycle. A page tunnel belongs to the old foreground agent and is canceled
//! during a switch. Keep the read in the window, independent of the mounted document.
use super::*;
use async_channel::{Receiver, TryRecvError};
use wings_protocol::core::{Client, Phase};

pub(super) struct Opening {
    connection: String,
    generation: u64,
    slot: u64,
    view: u64,
    profile: String,
    session: String,
    request: Option<String>,
    reply: Option<Receiver<Result<Value, String>>>,
    retried: bool,
}

pub(crate) fn open_page_chat(
    ws: &mut WingsWorkspace,
    profile: &str,
    sid: &str,
    message: &PortalBridgeFromWeb,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let PortalBridgeFromWeb::NavigateToChat {
        connection_id,
        inbox_read,
        ..
    } = message
    else {
        return false;
    };
    let connection = normalize_connection_id(&ws.workspace.connection_id);
    let mut ask = Opening {
        connection,
        generation: cx
            .global::<ProtocolClientGlobal>()
            .0
            .notification_generation,
        slot: 0,
        view: 0,
        profile: profile.into(),
        session: sid.into(),
        request: inbox_read.clone(),
        reply: None,
        retried: false,
    };
    // The embedded Inbox enumerates only the agents of this window's home machine. Never map
    // a foreign machine's row onto a same-named local agent, or accept a synthetic remote key.
    let valid = ask.request.is_none()
        || (connection_id.as_ref() == Some(&ask.connection)
            && !wings_protocol::remote_owner::is_remote(profile));
    if valid
        && cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let c = &mut g.0;
            if !c.open_agent_session_in_place(profile, sid) {
                return false;
            }
            ask.slot = c.agent_slot();
            ask.view = c.tabs[c.selected].view_id;
            true
        })
    {
        ws.secondary.push_state.openings.borrow_mut().push(ask);
        return true;
    }
    ask.tell(&ws.secondary, false, false, cx);
    ws.push_toast(WINDOW_FAILED, None, ToastTone::Danger);
    cx.notify();
    false
}

impl Opening {
    fn tell(&self, sec: &SecondarySurfaceHost, ok: bool, read: bool, cx: &mut App) {
        sec.post_if_mounted(cx, || {
            let mut detail = json!({"profile": self.profile, "sessionId": self.session, "ok":ok});
            if let Some(request) = &self.request {
                detail["connectionId"] = json!(self.connection);
                detail["inboxRead"] = json!(request);
                detail["read"] = json!(read);
            }
            crate::native_glue::event("wings.chatOpened", detail)
        });
    }

    // A disconnected transport drops its pending senders. Only that ambiguous outcome is
    // replayed, at most once on this same slot. A negative reply is final.
    fn advance(&mut self, c: &mut Client) -> Option<(bool, bool)> {
        if self.request.is_none() {
            return c.view_opened(self.view).map(|ok| (ok, false));
        }
        if c.notification_generation != self.generation
            || c.workspace_slot(&self.profile) != Some(self.slot)
        {
            return Some((false, false));
        }
        if let Some(reply) = &self.reply {
            match reply.try_recv() {
                Ok(Ok(value)) => {
                    return Some((
                        true,
                        value["session_id"] == self.session
                            && value["unread"] == false
                            && value.get("profile").is_none_or(|p| p == &self.profile),
                    ));
                }
                Ok(Err(_)) => return Some((true, false)),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Closed) if self.retried => return Some((true, false)),
                Err(TryRecvError::Closed) => {
                    self.reply = None;
                    self.retried = true;
                }
            }
        }
        if !self.retried {
            let Some(tab) = c.tabs.iter().find(|t| {
                t.view_id == self.view && t.profile == self.profile && t.owns_session(&self.session)
            }) else {
                return Some((false, false));
            };
            if c.phase_for(tab) == Phase::Lost && !c.tab_recovery_retryable(tab) {
                return Some((false, false));
            }
            if !c.view_opened(self.view)? {
                return Some((false, false));
            }
        }
        if !c.workspace_slot_online(self.slot, &self.profile) {
            return c
                .tabs
                .iter()
                .find(|t| t.view_id == self.view)
                .and_then(|t| {
                    (c.phase_for(t) == Phase::Lost && !c.tab_recovery_retryable(t))
                        .then_some((true, false))
                });
        }
        self.reply = c.workspace_slot_rpc(
            self.slot,
            &self.profile,
            "inbox.read",
            json!({"session_id":self.session,"read":true}),
        );
        self.reply.is_none().then_some((true, false))
    }
}

pub(super) fn settle_openings(ws: &mut WingsWorkspace, cx: &mut App) {
    let asked = ws.secondary.push_state.openings.take();
    for mut ask in asked {
        let result = if !cx.has_global::<ProtocolClientGlobal>()
            || ask.connection != normalize_connection_id(&ws.workspace.connection_id)
        {
            Some((false, false))
        } else {
            ask.advance(&mut cx.global_mut::<ProtocolClientGlobal>().0)
        };
        if let Some((opened, read)) = result {
            ask.tell(&ws.secondary, opened, read, cx);
            if ask.request.is_some() && opened && !read {
                ws.push_toast(
                    "Could not mark the result as read",
                    Some("Open it again to retry.".into()),
                    ToastTone::Danger,
                );
            }
        } else {
            ws.secondary.push_state.openings.borrow_mut().push(ask);
        }
    }
}
