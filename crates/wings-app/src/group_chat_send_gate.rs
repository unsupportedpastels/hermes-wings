//! `groups.send` dispatch and plugin middleware hook for group chat messages.

use gpui::{App, BorrowAppContext, Context};
use serde_json::Value;
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_protocol::groups_room::METHOD_GROUPS_SEND;

use super::super::is_offline_workspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};

type Reply = async_channel::Receiver<Result<Value, (String, bool)>>;

/// Asks registered `composer.middleware` handlers about `text`.
/// `None` means no plugin gate is active and the message may leave immediately.
pub(in super::super) fn ask_text(
    cx: &mut App,
    text: &str,
) -> Option<async_channel::Receiver<Option<String>>> {
    cx.has_global::<Pcg>()
        .then(|| cx.update_global::<Pcg, _>(|g, _| g.0.ask_text(text)))
        .flatten()
}

/// Dispatches an already-validated `groups.send` JSON-RPC request, returning
/// `(redacted_message, admitted_nothing)` on error so callers only hand back
/// attempts the gateway provably did not admit.
pub(in super::super) fn dispatch_send<E>(
    ws: &Ws,
    profile: &str,
    params: Result<Value, E>,
    cx: &mut Context<Ws>,
) -> Result<Reply, &'static str> {
    let params = params.map_err(|_| strings::BOTS_CANONICAL_SEND_REFUSED)?;
    if is_offline_workspace(ws)
        || ws.connection_mode != ConnectionMode::Connected
        || !cx.has_global::<Pcg>()
    {
        return Err(strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE);
    }
    cx.update_global::<Pcg, _>(|g, _| {
        (g.0.phase == Phase::Online).then(|| {
            g.0.agent_rpc_checked(Some(profile), METHOD_GROUPS_SEND, params)
        })
    })
    .ok_or(strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE)
}
