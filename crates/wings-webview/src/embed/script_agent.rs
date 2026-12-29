//! Keeps the page on the agent of the window.
//!
//! The page notes which agent its main connection serves and sends what is meant for that agent
//! without a name. So the page, its connection and this bridge must mean the same agent. A page
//! that heard "the agent changed" as a detail of its own agent stayed where it was, while the
//! bridge already answered for the other one. Now the page moves as a whole, to a new main
//! connection, when it is in front. A hidden page moves when it is shown.
//!
//! While a result of the Inbox opens, the page keeps its connection: the read mark still waits to
//! go out over it (`script_inbox.rs`).

/// JavaScript spliced into the document-start script after `script_inbox.rs`.
pub(super) const AGENT_JS: &str = r###"var pageAgent = null, waitingChanges = [];

// The agent the page takes for its own: the one it was told when it asked without a name.
function noteMainConnection(asked, reply) {
  if (!asked && reply && typeof reply.profile === "string" && reply.profile) { pageAgent = reply.profile; }
  return reply;
}

function connectionChanged(change) {
  if (chatIsOpening()) { waitingChanges.push(change); return; }
  emitListeners(connListeners, change);
}

function scopeChanged(scope) {
  var before = [state.connectionId, state.profile].join("\n");
  if (scope.connectionId) { state.connectionId = scope.connectionId; }
  if (scope.profile) { state.profile = scope.profile; }
  state.sessionId = scope.activeSessionId || null;
  if (typeof scope.gatewayDisplayUrl === "string") { state.gatewayDisplayUrl = scope.gatewayDisplayUrl; }
  // Another chat of the same agent changes nothing for the page.
  if (pageAgent && before === [state.connectionId, state.profile].join("\n")) { return; }
  if (typeof onOAuthScopeChanged === "function") { onOAuthScopeChanged(scope); }
  if (pageAgent) { followAgent(); } else { connectionChanged(scope); }
}

function followAgent() {
  if (!state.visible || !pageAgent || pageAgent === state.profile || chatIsOpening()) { return; }
  pageAgent = state.profile;
  // Without a `profile`: naming one would mean "only this agent's server moved".
  emitListeners(connListeners, { connectionId: state.connectionId, reason: "updated" });
}

// Called once no result is opening any more.
function openingEnded() {
  var changes = waitingChanges;
  waitingChanges = [];
  changes.forEach(function (change) { emitListeners(connListeners, change); });
  followAgent();
}"###;

#[cfg(test)]
#[path = "script_agent_tests.rs"]
mod tests;
