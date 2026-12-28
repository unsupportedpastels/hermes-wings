//! One read of the agent list for everything on the page.
//!
//! The Bots features ask `profiles.list` every 5 seconds. The app already holds that list, so it
//! answers from there and re-reads it once a minute at most. The page's own edits, and the fresh
//! read a save starts with, always go to the gateway. While hidden, the 30-second
//! `GET /api/profiles` repeats its last answer; showing the page again asks for real.

/// JavaScript spliced into the document-start script before `script_quiet.rs`.
pub(super) const ROSTER_JS: &str = r###"var ROSTER_FRESH_MS = 60000;
var rosterReads = Object.create(null), rosterWriteAt = 0, lastProfilesPage = null;

// The change lands a moment after it is sent, so what is read just after it is not kept either.
function noteRosterWrite() { rosterWriteAt = Date.now() + 2000; }

function rosterRequest(data) {
  if (typeof data !== "string" || data.indexOf("\"profiles.") === -1) { return null; }
  var msg = null;
  try { msg = JSON.parse(data); } catch (_) {}
  if (!msg || typeof msg.method !== "string" || msg.method.indexOf("profiles.") !== 0) { return null; }
  if (/^profiles\.(?:create|configure|rename|delete|clone|import|set|update|remove)/.test(msg.method)) {
    noteRosterWrite();
    return null;
  }
  var params = msg.params || {};
  var plain = Object.keys(params).every(function (key) { return key === "profile"; });
  return msg.method === "profiles.list" && plain && msg.id !== undefined ? msg : null;
}

function rosterKey(msg) {
  return [state.connectionId, state.gatewayDisplayUrl, (msg.params && msg.params.profile) || ""].join("\n");
}

function withoutSessions(list) {
  if (!Array.isArray(list.profiles)) { return list; }
  return Object.assign({}, list, { profiles: list.profiles.map(function (row) {
    var plain = Object.assign({}, row);
    delete plain.canonical_session; delete plain.worker_session; delete plain.last_session;
    return plain;
  }) });
}

// True when the request was taken over; the answer then arrives as if the gateway had sent it.
function answerRoster(socket, data, sendNow) {
  var msg = rosterRequest(data);
  if (!msg) { return false; }
  var key = rosterKey(msg);
  var entry = rosterReads[key] || (rosterReads[key] = { at: 0, result: null, waiting: null });
  var reply = function (to, result) {
    deliverLocally(to.socket, JSON.stringify({ jsonrpc: "2.0", id: to.id, result: result }));
  };
  var me = { socket: socket, id: msg.id };
  if (entry.result && entry.at > rosterWriteAt && Date.now() - entry.at < ROSTER_FRESH_MS) {
    Promise.resolve().then(function () { reply(me, entry.result); });
    return true;
  }
  if (entry.waiting) { entry.waiting.push(me); return true; }
  entry.waiting = [];
  bridgeCall("profiles.snapshot", [], 2000).then(function (held) {
    var readAt = Date.now() - Number(held && held.ageMs);
    return held && held.result && readAt > rosterWriteAt ? withoutSessions(held.result) : null;
  }, function () { return null; }).then(function (result) {
    if (result) {
      [me].concat(entry.waiting).forEach(function (to) { reply(to, result); });
      entry.waiting = null;
      return;
    }
    var finish = function (value) {
      var waiting = entry.waiting || [];
      entry.waiting = null;
      socket.removeEventListener("message", onReply);
      socket.removeEventListener("close", onClose);
      if (value) { entry.at = askedAt; entry.result = value; }
      // Without an answer to share, each of the others asks for itself.
      waiting.forEach(function (to) {
        if (value) { reply(to, value); } else { to.socket.send(JSON.stringify(Object.assign({}, msg, { id: to.id }))); }
      });
    };
    var onReply = function (ev) {
      if (ev.wingsLocal || typeof ev.data !== "string" || ev.data.indexOf("\"id\"") === -1) { return; }
      var answer = null;
      try { answer = JSON.parse(ev.data); } catch (_) {}
      if (answer && answer.id === msg.id) { finish(answer.result || null); }
    };
    var onClose = function () { finish(null); };
    var askedAt = Date.now();
    socket.addEventListener("message", onReply);
    socket.addEventListener("close", onClose);
    sendNow(data);
  });
  return true;
}

function quietProfiles(api) {
  return function (request) {
    var path = String((request && request.path) || ""), method = String((request && request.method) || "GET").toUpperCase();
    if (method !== "GET" && /^\/api\/profiles(?!\/sessions)(?:[\/?]|$)/.test(path)) { noteRosterWrite(); }
    if (method !== "GET" || path !== "/api/profiles") { return api(request); }
    var key = JSON.stringify([state.connectionId, request.connectionId || "", request.profile || ""]);
    if (!state.visible && lastProfilesPage && lastProfilesPage.key === key) {
      return Promise.resolve(JSON.parse(lastProfilesPage.text));
    }
    return api(request).then(function (result) {
      lastProfilesPage = { key: key, text: JSON.stringify(result) };
      return result;
    });
  };
}"###;

#[cfg(test)]
#[path = "script_roster_tests.rs"]
mod tests;
