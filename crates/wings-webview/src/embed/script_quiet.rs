//! Keeps an embedded page from downloading what it never shows.
//!
//! The Portal bundle always mounts its chat sidebar, even while Wings hides it and shows only
//! Settings or another secondary page. Left alone, every `sessions.changed` push makes that hidden
//! sidebar read the whole chat list and project tree again, also while the page is hidden. The
//! native sidebar already holds both, so this layer:
//!
//! - answers the hidden sidebar's own list and tree reads with an empty result, in the page;
//! - forwards `sessions.changed` only to the pages that show something from it;
//! - tells the page it is hidden when the host says so, which stops the page's own polls, and holds
//!   change notices until it shows again: then the latest of each kind is delivered once.
//!
//! It also honors main's `'automatic'` flag on file reads: such a read never opens a network share.
//!
//! Reads a page shows go through untouched: the Library's recent chats, the archived list, search,
//! and every write.

/// JavaScript spliced into the document-start script; `state` and `lastRoute` belong to `script.rs`.
pub(super) const QUIET_PAGE_JS: &str = r###"var SESSION_NEWS_PATHS = ["/inbox", "/cron", "/artifacts"];
var HELD_NEWS = ["sessions.changed", "projects.changed", "cron.changed", "platforms.changed", "pairing.changed", "pet.changed"];
var heldNews = Object.create(null);
var billingAsked = false, billingTimer = null;

function quietListReply(rawPath) {
  var path = String(rawPath || ""), cut = path.indexOf("?");
  var base = cut === -1 ? path : path.slice(0, cut), query = cut === -1 ? "" : path.slice(cut + 1);
  if (base === "/api/profiles/sessions/sidebar") {
    return { recents: { sessions: [], total: 0, profile_totals: {} }, cron: { sessions: [] }, messaging: { sessions: [], total: 0 }, errors: [] };
  }
  if (base !== "/api/profiles/sessions" || !/(?:^|&)archived=exclude(?:&|$)/.test(query)) { return null; }
  // The sidebar's creation-order window and its messaging section; other lists name neither.
  if (/(?:^|&)(?:order=created|exclude_sources=[^&]+)(?:&|$)/.test(query)) {
    return { sessions: [], total: 0, profile_totals: {}, limit: 0, offset: 0, errors: [] };
  }
  return null;
}

// An image that loads by itself must not open a network share: Windows would offer the share's
// owner the signed-in user's credentials. The two WSL host names are this computer.
function isNetworkShare(path) {
  var plain = String(path || "").trim().replace(/^file:(?=[\\/]{2}[^\\/])/i, "");
  return /^[\\/]{2}(?!(?:wsl\$|wsl\.localhost)[\\/])/i.test(plain);
}

function quietDesktop(desktop) {
  var api = desktop.api, direct = quietProfiles(sharedReads(function (request) { return api.call(desktop, request); }));
  desktop.api = function (request) {
    var method = String((request && request.method) || "GET").toUpperCase();
    var reply = method === "GET" && request ? quietListReply(request.path) : null;
    return reply ? Promise.resolve(reply) : direct(request);
  };
  var readFile = desktop.readFileDataUrl;
  desktop.readFileDataUrl = function (path, mode) {
    if (mode === "automatic" && isNetworkShare(path)) {
      return Promise.resolve({ ok: false, error: "EACCES", message: "File preview requires opening the network share.", path: String(path) });
    }
    return readFile.call(desktop, path, mode);
  };
  return desktop;
}

function newsType(data) {
  if (typeof data !== "string" || data.indexOf(".changed") === -1) { return ""; }
  try {
    var msg = JSON.parse(data), type = msg && msg.method === "event" && msg.params ? msg.params.type : "";
    return HELD_NEWS.indexOf(type) === -1 ? "" : type;
  } catch (_) { return ""; }
}

function wantsSessionNews() {
  var path = splitRoute(lastRoute || "").path;
  return SESSION_NEWS_PATHS.some(function (p) { return path === p || path.indexOf(p + "/") === 0; });
}

function announceVisibility() {
  // Browsers let this event bubble, and the page's data layer listens on the window.
  try { document.dispatchEvent(new Event("visibilitychange", { bubbles: true })); } catch (_) {}
}

// Billing and Usage ask for the account once at start. Asked just before the socket opens, that
// request fails without being sent and the page shows an error for 30 s. Make it ask again.
function rescueBilling() {
  billingTimer = null;
  var tab = /[?&]tab=(?:billing|usage)(?:&|$)/.test(lastRoute || "");
  if (tab && !billingAsked && state.visible) { announceVisibility(); }
}

function deliverLocally(socket, data) {
  if (socket.readyState !== 1) { return; }
  var ev = new MessageEvent("message", { data: data });
  ev.wingsLocal = true;
  socket.dispatchEvent(ev);
}

var NativeSocket = window.WebSocket;
if (typeof NativeSocket === "function" && typeof MessageEvent === "function") {
  window.WebSocket = class extends NativeSocket {
    constructor(url, protocols) {
      if (protocols === undefined) { super(url); } else { super(url, protocols); }
      this.addEventListener("open", function () {
        if (!billingAsked && billingTimer === null) { billingTimer = setTimeout(rescueBilling, 500); }
      });
      // Added first, so a notice stopped here reaches none of the page's own listeners.
      this.addEventListener("message", function (ev) {
        if (ev.wingsLocal) { return; }
        var type = newsType(ev.data);
        if (!type) { return; }
        if (type === "sessions.changed" && !wantsSessionNews()) { ev.stopImmediatePropagation(); return; }
        if (!state.visible) {
          heldNews[type + " " + this.url] = { socket: this, data: ev.data };
          ev.stopImmediatePropagation();
        }
      });
    }
    send(data) {
      if (!READ_CALL.test(typeof data === "string" ? data.slice(0, 200) : "")) { forgetOpenReads(); }
      if (typeof data === "string" && data.indexOf("\"billing.state\"") !== -1) { billingAsked = true; }
      if (typeof data === "string" && data.indexOf("\"projects.tree\"") !== -1) {
        var msg = null, socket = this;
        try { msg = JSON.parse(data); } catch (_) {}
        if (msg && msg.method === "projects.tree" && msg.id !== undefined) {
          var reply = JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { projects: [], active_id: null, scoped_session_ids: [] } });
          Promise.resolve().then(function () { deliverLocally(socket, reply); });
          return;
        }
      }
      if (typeof holdsRead === "function" && holdsRead(this, data)) { return; }
      var self = this;
      if (answerRoster(this, data, function (d) { NativeSocket.prototype.send.call(self, d); })) { return; }
      super.send(data);
    }
  };
}

function setPageVisible(visible) {
  var changed = state.visible !== visible;
  state.visible = visible;
  if (typeof libraryVisibilityChanged === "function") { libraryVisibilityChanged(visible); }
  if (!changed || typeof document === "undefined") { return; }
  if (typeof document.dispatchEvent === "function" && typeof Event === "function") { announceVisibility(); }
  if (!visible) { return; }
  var held = heldNews;
  heldNews = Object.create(null);
  Object.keys(held).forEach(function (key) { deliverLocally(held[key].socket, held[key].data); });
  if (typeof followAgent === "function") { followAgent(); }
}

(function followHostVisibility() {
  if (typeof document === "undefined" || typeof Document !== "function") { return; }
  var own = Object.getOwnPropertyDescriptor(Document.prototype, "visibilityState");
  if (!own || typeof own.get !== "function") { return; }
  var read = function () { return state.visible ? own.get.call(document) : "hidden"; };
  try {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: read });
    Object.defineProperty(document, "hidden", { configurable: true, get: function () { return read() === "hidden"; } });
  } catch (_) {}
})();"###;

#[cfg(test)]
#[path = "script_quiet_tests.rs"]
mod tests;
