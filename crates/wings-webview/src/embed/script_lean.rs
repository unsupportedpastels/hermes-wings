//! Work the bundle does that a page in Wings has no use for.
//!
//! - Pages of a sidebar Wings does not show, loaded ahead with their data (a quarter of a page's
//!   requests).
//! - The same `GET` asked several times at once while the page starts.
//!
//! The preloads are known by their source text. A bundle that changes it loads them again, which
//! costs time but breaks nothing; `tools/test_embed_bridge.mjs`
//! fails on it (`spareScripts`).

/// JavaScript spliced into the document-start script before `script_quiet.rs`.
pub(super) const LEAN_JS: &str = r###"// After its own page has opened, the bundle loads every other page of its sidebar, their data and
// the terminal, to have them ready. None of them can be opened from here.
var RAIL_PRELOAD = /^\(\)=>void [\w$]+\(\)\.then\(([\w$]+),\1\)$/;
var PANEL_PRELOAD = /^\(\)=>void [\w$]+\.preload\(\)\.catch\(\(\)=>\{\}\)$/;
var HELD_DELETES = "hermes.desktop.routines.heldDeletes.v1";

function isSparePreload(task) {
  if (typeof task !== "function") { return false; }
  var source = Function.prototype.toString.call(task);
  if (PANEL_PRELOAD.test(source)) { return true; }
  if (!RAIL_PRELOAD.test(source)) { return false; }
  // The last of these also finishes the deletes a closed Routines page was still holding.
  try { return !window.localStorage.getItem(HELD_DELETES); } catch (_) { return true; }
}

(function skipSparePreloads() {
  var timeout = window.setTimeout, idle = window.requestIdleCallback;
  if (typeof timeout === "function") {
    window.setTimeout = function (task, delay) {
      return (delay === 200 || delay === 2000) && isSparePreload(task) ? 0 : timeout.apply(window, arguments);
    };
  }
  if (typeof idle === "function") {
    window.requestIdleCallback = function (task, options) {
      return isSparePreload(task) ? 0 : idle.call(window, task, options);
    };
  }
})();

// The same question asked again before its answer came shares that answer. Anything the page
// sends in between may change it, so a question asked after that goes out for itself.
var openReads = Object.create(null);
var READ_CALL = /"method":"(?:client\.\w+|gateway\.ping|[\w.]+\.(?:get|list|list_all|active_list|status|state|tree|info|catalog|accounts|languages|roster|describe|options))"/;
var READ_ONLY_POST = /^\/api\/(?:webapp\/(?:experiments\/evaluate|socket-ticket)|auth\/ws-ticket|sessions\/owner-backfill|metrics(?:\/|$))(?:[?#]|$)/;

function forgetOpenReads() { openReads = Object.create(null); }

function readKey(request) {
  var raw = String(request.path || request.url || "");
  var conn = request.connectionId != null && request.connectionId !== "" ? String(request.connectionId) : String(state.connectionId || "");
  var prof = request.profile != null && request.profile !== "" ? String(request.profile) : String(state.profile || "");
  var query = request.query != null ? String(request.query) : "";
  var headers = request.headers && typeof request.headers === "object" ? request.headers : null;
  return JSON.stringify([conn, prof, raw, query, headers]);
}

function sharedReads(api) {
  return function (request) {
    var method = String((request && request.method) || "GET").toUpperCase();
    if (!request || method !== "GET" || request.body != null) {
      var target = String((request && (request.path || request.url)) || "");
      if (!(method === "POST" && READ_ONLY_POST.test(target))) { forgetOpenReads(); }
      return api(request);
    }
    var key = readKey(request), reads = openReads, read = reads[key];
    if (read) {
      read.shared = true;
    } else {
      read = reads[key] = { shared: false, reply: api(request) };
      var done = function () { delete reads[key]; };
      read.reply.then(done, done);
    }
    return read.reply.then(function (value) { return read.shared ? structuredClone(value) : value; });
  };
}
"###;

#[cfg(test)]
#[path = "script_lean_tests.rs"]
mod tests;
