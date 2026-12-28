//! Serves the embedded Library page (`/artifacts`) from Wings' native item indexer.
//!
//! Left alone, the Portal bundle walks all 30 recent chats sequentially at 100 messages per
//! request from offset 0 (`order=oldest&include_compacted=true`), publishes nothing for a chat
//! until all of its pages finish, pushes every raw transcript page across `evaluateJavaScript`,
//! and forces a full re-read on the next quiet visit after a single incremental tail read.
//!
//! This layer intercepts only Library's own recent-sessions list read (and rejects already-failed
//! single-chat fallbacks from the same sync), driving `library.start` / `library.poll` on the
//! host while leaving `window.hermesDesktop`'s exported key set untouched. Extracted `v: 2`
//! snapshots are applied to `localStorage` and announced via a synthetic `storage` event so the
//! page paints known and newly indexed items immediately without receiving raw transcripts.

/// JavaScript spliced into the document-start script right before `script_quiet.rs`.
pub(super) const LIBRARY_JS: &str = r###"var LIB_KEY_PREFIX = "hermes:item-index:v1:";
var LIB_STALL_MS = 45000;
var LIB_FAIL_TTL_MS = 10000;
var libCompletedOwners = Object.create(null);
var libFailedChats = Object.create(null);
var libVisibleWaiters = [];
var libWatchId = "w-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 8);
var libSyncActive = 0;

function notifyLibraryLeave() {
  if (libSyncActive <= 0 || typeof bridgeCall !== "function") { return; }
  try { bridgeCall("library.leave", [{ watchId: libWatchId }], 2000).catch(function () {}); } catch (_) {}
}

function isLibraryRoute() {
  var path = splitRoute(lastRoute || "").path;
  return path === "/artifacts" || path.indexOf("/artifacts/") === 0;
}

function parseQueryMap(query) {
  var out = Object.create(null);
  if (!query) { return out; }
  var parts = query.split("&");
  for (var i = 0; i < parts.length; i += 1) {
    var seg = parts[i];
    if (!seg) { continue; }
    var eq = seg.indexOf("=");
    var k = eq === -1 ? seg : seg.slice(0, eq);
    var v = eq === -1 ? "" : seg.slice(eq + 1);
    try { k = decodeURIComponent(k.replace(/\+/g, " ")); } catch (_) {}
    try { v = decodeURIComponent(v.replace(/\+/g, " ")); } catch (_) {}
    if (!isUnsafeKey(k)) { out[k] = v; }
  }
  return out;
}

function matchLibraryList(rawPath) {
  if (!isLibraryRoute()) { return null; }
  var path = String(rawPath || ""), cut = path.indexOf("?");
  if (cut === -1) { return null; }
  var base = path.slice(0, cut);
  if (base !== "/api/profiles/sessions") { return null; }
  var q = parseQueryMap(path.slice(cut + 1));
  if (q.archived !== "exclude" || q.order !== "recent" || q.profile !== "all") { return null; }
  if (q.source || q.exclude_sources) { return null; }
  var limit = Number(q.limit || "0"), offset = Number(q.offset || "0"), minMessages = Number(q.min_messages || "0");
  if (!isFinite(limit) || limit < 1 || limit > 60 || offset !== 0 || !isFinite(minMessages) || minMessages < 1) {
    return null;
  }
  return { limit: Math.floor(limit), minMessages: Math.floor(minMessages) };
}

function matchFailedLibraryChat(rawPath) {
  if (!isLibraryRoute()) { return null; }
  var path = String(rawPath || ""), cut = path.indexOf("?");
  if (cut === -1) { return null; }
  var m = /^\/api\/sessions\/([^/]+)\/messages$/.exec(path.slice(0, cut));
  if (!m) { return null; }
  var q = parseQueryMap(path.slice(cut + 1));
  if (q.order !== "oldest" || q.include_compacted !== "true") { return null; }
  var sid;
  try { sid = decodeURIComponent(m[1]); } catch (_) { sid = m[1]; }
  var entry = Object.prototype.hasOwnProperty.call(libFailedChats, sid) ? libFailedChats[sid] : null;
  if (!entry) { return null; }
  if (Date.now() - entry.at > LIB_FAIL_TTL_MS) { delete libFailedChats[sid]; return null; }
  return entry;
}

function canUseLibraryV2(owner) {
  try {
    var ls = typeof window.localStorage !== "undefined" && window.localStorage;
    var raw = ls && typeof ls.getItem === "function" ? ls.getItem(LIB_KEY_PREFIX + owner) : null;
    if (!raw) { return true; }
    var parsed = JSON.parse(raw);
    return !parsed || parsed.v === undefined || parsed.v === 2;
  } catch (_) { return true; }
}

function applyLibrarySnapshot(owner, snap) {
  if (!snap || typeof snap !== "object") { return; }
  var key = LIB_KEY_PREFIX + owner, text;
  try { text = JSON.stringify(snap); } catch (_) { return; }
  var oldVal = null;
  try {
    var ls = typeof window.localStorage !== "undefined" && window.localStorage;
    if (ls) {
      oldVal = typeof ls.getItem === "function" ? ls.getItem(key) : null;
      if (oldVal !== text) {
        if (typeof origStorageSetItem === "function") { origStorageSetItem.call(ls, key, text); }
        else if (typeof ls.setItem === "function") { ls.setItem(key, text); }
      }
    }
  } catch (_) {}
  if (typeof window.dispatchEvent !== "function") { return; }
  try {
    var ev;
    if (typeof StorageEvent === "function") {
      ev = new StorageEvent("storage", { key: key, oldValue: oldVal, newValue: text });
    } else if (typeof Event === "function") {
      ev = new Event("storage");
      ev.key = key;
      ev.oldValue = oldVal;
      ev.newValue = text;
    } else {
      ev = { type: "storage", key: key, oldValue: oldVal, newValue: text };
    }
    window.dispatchEvent(ev);
  } catch (_) {}
}

function recordLibraryFailures(list) {
  var next = Object.create(null), now = Date.now();
  if (Array.isArray(list)) {
    for (var i = 0; i < list.length; i += 1) {
      var item = list[i];
      if (!item || typeof item.id !== "string" || !item.id || isUnsafeKey(item.id)) { continue; }
      next[item.id] = {
        at: now,
        status: typeof item.status === "number" ? item.status : 502,
        message: typeof item.message === "string" && item.message ? item.message : "upstream error"
      };
    }
  }
  libFailedChats = next;
}

function waitForLibraryVisible() {
  if (state.visible && isLibraryRoute()) { return Promise.resolve(); }
  return new Promise(function (resolve) { libVisibleWaiters.push(resolve); });
}

function libraryVisibilityChanged(visible) {
  if (!visible || !isLibraryRoute()) { notifyLibraryLeave(); return; }
  if (!libVisibleWaiters.length) { return; }
  var waiters = libVisibleWaiters;
  libVisibleWaiters = [];
  for (var i = 0; i < waiters.length; i += 1) { try { waiters[i](); } catch (_) {} }
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("pagehide", notifyLibraryLeave);
  window.addEventListener("hashchange", function () {
    libraryVisibilityChanged(state.visible);
  });
}

function librarySyncError(message, status) {
  var err = new Error(message || "Library sync failed");
  err.status = typeof status === "number" ? status : 502;
  err.code = "http_" + err.status;
  return err;
}

function runLibrarySync(owner, params, fallback) {
  var force = Boolean(libCompletedOwners[owner]);
  var args = [{ owner: owner, watchId: libWatchId, limit: params.limit, minMessages: params.minMessages, force: force }];
  var lastRev = -1;
  var lastProgressAt = Date.now();
  var startedAt = lastProgressAt;
  libSyncActive += 1;
  function release() { if (libSyncActive > 0) { libSyncActive -= 1; } }

  function step(res) {
    if (!res || typeof res !== "object") { return fallback(); }
    if (res.ok === false && res.error === "unsupported_in_native_embed") { return fallback(); }
    var rev = typeof res.revision === "number" ? res.revision : lastRev;
    if (rev > lastRev || res.done === true) {
      if (rev > lastRev) {
        lastRev = rev;
        lastProgressAt = Date.now();
      }
      if (res.snapshot) { applyLibrarySnapshot(owner, res.snapshot); }
    }
    if (res.done === true) {
      if (res.paused === true) {
        return waitForLibraryVisible().then(function () {
          lastProgressAt = Date.now();
          return bridgeCall("library.start", [{ owner: owner, watchId: libWatchId, limit: params.limit, minMessages: params.minMessages, force: false }], 15000);
        }).then(step);
      }
      if (res.error) { throw librarySyncError(String(res.error), res.status); }
      libCompletedOwners[owner] = true;
      recordLibraryFailures(res.failedIds);
      if (res.list && typeof res.list === "object") { return res.list; }
      return fallback();
    }
    var now = Date.now();
    if (now - lastProgressAt > LIB_STALL_MS && now - startedAt > LIB_STALL_MS) {
      throw librarySyncError("Library sync timed out", 504);
    }
    var wait = (state.visible && isLibraryRoute())
      ? Promise.resolve()
      : waitForLibraryVisible().then(function () { lastProgressAt = Date.now(); });
    return wait.then(function () {
      return bridgeCall("library.poll", [{ owner: owner, watchId: libWatchId, sinceRevision: Math.max(0, lastRev), waitMs: 4000 }], 15000);
    }).then(step);
  }

  return bridgeCall("library.start", args, 15000).then(step, function (err) {
    if (err && err.code === "unsupported_in_native_embed") { return fallback(); }
    throw err;
  }).then(function (v) { release(); return v; }, function (e) { release(); throw e; });
}

function libraryDesktop(desktop) {
  var api = desktop.api;
  desktop.api = function (request) {
    var method = String((request && request.method) || "GET").toUpperCase();
    if (method === "GET" && request && typeof request.path === "string") {
      var failed = matchFailedLibraryChat(request.path);
      if (failed) { return Promise.reject(librarySyncError(failed.message, failed.status)); }
      var params = matchLibraryList(request.path);
      if (params) {
        var owner = (request.connectionId && String(request.connectionId).trim()) || "local";
        if (canUseLibraryV2(owner)) {
          return runLibrarySync(owner, params, function () { return api.call(desktop, request); });
        }
      }
    }
    return api.call(desktop, request);
  };
  return desktop;
}"###;

#[cfg(test)]
#[path = "script_library_tests.rs"]
mod tests;
