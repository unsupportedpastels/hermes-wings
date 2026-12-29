//! Opens a result of the Inbox page for the agent it belongs to.
//!
//! Main's chat routes name the owner of the chat (`/<id>?profile=`, or `?connection=&profile=` for
//! another machine), so the app never has to guess it from the chat it has in front.
//!
//! Unread Inbox clicks hand both actions to the app together. Only the optimistic UI needs the
//! reply. Older bundles still issue their own RPC, gated below until the chat opens.

/// JavaScript spliced into the document-start script after `script_native.rs`.
pub(super) const INBOX_JS: &str = r###"var CHAT_OPEN_WAIT_MS = 60000, CHAT_FAILED_KEEP_MS = 5000;
var READ_ANSWER_WAIT_MS = 5000;
var askedChats = Object.create(null), askedCount = 0, readsOut = 0;

// From the click until the chat is there or failed, and its read mark is answered.
function chatIsOpening() {
  return readsOut > 0 || Object.keys(askedChats).some(function (key) { return !askedChats[key].failed; });
}

function chatKey(profile, id) { return String(profile || "") + "\u0000" + String(id || ""); }

function chatOfRoute(parts) {
  var id = parts.path.replace(/^\/+/, ""), owner = {};
  parts.search.replace(/^\?/, "").split("&").forEach(function (pair) {
    var cut = pair.indexOf("=");
    try { if (cut > 0) { owner[pair.slice(0, cut)] = decodeURIComponent(pair.slice(cut + 1).replace(/\+/g, " ")).trim(); } } catch (_) {}
  });
  try { id = decodeURIComponent(id); } catch (_) {}
  return {
    sessionId: parts.path.lastIndexOf("/") === 0 && id ? id : null,
    connectionId: owner.connection || state.connectionId,
    profile: owner.profile || (owner.connection ? "default" : state.profile)
  };
}

function askForChat(parts) {
  var chat = chatOfRoute(parts);
  if (chat.sessionId && splitRoute(lastRoute || "").path === "/inbox") {
    var key = chatKey(chat.profile, chat.sessionId), old = askedChats[key];
    if (old && old.connection === chat.connectionId && !old.failed) {
      sendEvt("guest.navigateToChatSession", chat);
      return;
    }
    if (old) {
      clearTimeout(old.timer);
      if (old.release) { old.release(false); }
      old.held.forEach(refuseRead);
    }
    askedChats[key] = { id: chat.sessionId, connection: chat.connectionId, order: ++askedCount, failed: false, held: [], timer: setTimeout(function () {
      chatOpened({ profile: chat.profile, sessionId: chat.sessionId, ok: false });
    }, CHAT_OPEN_WAIT_MS) };
  }
  sendEvt("guest.navigateToChatSession", chat);
}

// A click has one owner and one native request, even when the page loses every socket or is
// discarded before the answer. The document tag prevents replies settling a newer page's click.
var inboxOpens = new Map();
Object.defineProperty(window, "__wingsOpenInboxResult", { value: function (connection, profile, sessionId) {
  return new Promise(function (resolve, reject) {
    var connectionId = connection || state.connectionId;
    if (!profile || !sessionId || !connectionId || state.connectionId !== connectionId) {
      reject(new Error("The result is no longer on this machine"));
      return;
    }
    var inboxRead = reqTag + "-" + (++reqSeq);
    inboxOpens.set(inboxRead, function (reply) {
      if (reply.connectionId !== connectionId || reply.profile !== profile || reply.sessionId !== sessionId) { return; }
      inboxOpens.delete(inboxRead);
      if (reply.ok && reply.read) { resolve(); }
      else { reject(new Error(reply.ok ? "Open the result again to retry." : "The chat did not open")); }
    });
    sendEvt("guest.navigateToChatSession", { connectionId: connectionId, profile: profile, sessionId: sessionId, inboxRead: inboxRead });
  });
} });

// Compatibility with bundles that own the RPC and ask the host only to open the chat.
Object.defineProperty(window, "__wingsAfterInboxOpen", { configurable: true, value: function (connection, profile, id, send) {
  var asked = askedChats[chatKey(profile, id)];
  if (!asked || asked.failed || (connection && connection !== asked.connection)) {
    return Promise.reject(new Error("The chat did not open"));
  }
  if (!asked.write) {
    asked.write = new Promise(function (resolve, reject) {
      asked.release = function (ok) {
        if (!ok || state.connectionId !== asked.connection) { reject(new Error("The chat did not open")); return; }
        readsOut += 1;
        Promise.resolve().then(send).then(resolve, reject).finally(function () {
          readsOut -= 1;
          if (!chatIsOpening()) { openingEnded(); }
        });
      };
    });
  }
  return asked.write;
} });

function refuseRead(read) {
  deliverLocally(read.socket, JSON.stringify({ jsonrpc: "2.0", id: read.id, error: { code: -32000, message: "The chat did not open" } }));
}

// The page names no agent on a socket that serves just one. It marks what was clicked last.
function askedFor(profile, id) {
  if (profile) { return askedChats[chatKey(profile, id)]; }
  return Object.keys(askedChats).map(function (key) { return askedChats[key]; })
    .filter(function (asked) { return asked.id === id; })
    .sort(function (a, b) { return b.order - a.order; })[0];
}

// Older bundles already issued the RPC when the chat opens. Keep their wire gate.
function holdsRead(socket, data) {
  if (typeof data !== "string" || data.indexOf("\"inbox.read\"") === -1) { return false; }
  var msg = null;
  try { msg = JSON.parse(data); } catch (_) {}
  if (!msg || msg.method !== "inbox.read" || !msg.params || msg.params.read === false) { return false; }
  var asked = askedFor(msg.params.profile, msg.params.session_id);
  if (!asked || asked.write) { return false; }
  var read = { socket: socket, data: data, id: msg.id };
  if (asked.failed) { Promise.resolve().then(function () { refuseRead(read); }); } else { asked.held.push(read); }
  return true;
}

function chatOpened(chat) {
  if (chat && chat.inboxRead) {
    var reply = inboxOpens.get(chat.inboxRead);
    if (reply) { reply(chat); }
    return;
  }
  var key = chatKey(chat && chat.profile, chat && chat.sessionId), asked = askedChats[key];
  if (!asked) { return; }
  clearTimeout(asked.timer);
  var held = asked.held;
  asked.held = [];
  if (chat.ok) { delete askedChats[key]; } else {
    asked.failed = true;
    asked.timer = setTimeout(function () { delete askedChats[key]; }, CHAT_FAILED_KEEP_MS);
  }
  if (asked.release) { asked.release(chat.ok); asked.release = null; }
  held.forEach(function (read) { if (chat.ok) { sendRead(read); } else { refuseRead(read); } });
  if (!chatIsOpening()) { openingEnded(); }
}

function sendRead(read) {
  var over = false;
  var done = function () {
    if (over) { return; }
    over = true;
    clearTimeout(timer);
    read.socket.removeEventListener("message", answered);
    read.socket.removeEventListener("close", done);
    readsOut -= 1;
    if (!chatIsOpening()) { openingEnded(); }
  };
  var answered = function (ev) {
    var msg = null;
    try { msg = JSON.parse(ev.data); } catch (_) {}
    if (msg && msg.id === read.id) { Promise.resolve().then(done); }
  };
  var timer = setTimeout(done, READ_ANSWER_WAIT_MS);
  readsOut += 1;
  read.socket.addEventListener("message", answered);
  read.socket.addEventListener("close", done);
  try { NativeSocket.prototype.send.call(read.socket, read.data); } catch (_) { done(); }
}
nativeListeners["wings.chatOpened"] = [chatOpened];"###;

#[cfg(test)]
#[path = "script_inbox_tests.rs"]
mod tests;
