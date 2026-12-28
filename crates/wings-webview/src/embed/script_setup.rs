//! Main's guided provider setup inside the embedded page.
//!
//! The page mounts it only as a full window, so it is loaded as main's second window (`peer=1`).
//! What main remembers about setup lives in the page's storage, which starts empty here with every
//! launch; [`SetupPage`] fills it in, so the setup view never flashes over another page.

use serde::Serialize;

/// What the page is told about provider setup when it loads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SetupPage {
    /// No setup view at all: a page without main's window layers.
    #[default]
    Off,
    /// Nothing to set up as far as the host knows. The page still checks by itself.
    Settled,
    /// The person chose to do it later.
    Later,
    /// The page was opened for the setup; the host is told when the view is gone.
    Open,
}

impl SetupPage {
    /// The query that makes the page mount main's window layers, or not.
    pub(super) const fn window_kind(self) -> &'static str {
        match self {
            Self::Off => "win=secondary",
            Self::Settled | Self::Later | Self::Open => "peer=1",
        }
    }

    /// The name the script knows it by.
    const fn name(self) -> &'static str {
        match self {
            Self::Off => "",
            Self::Settled => "settled",
            Self::Later => "later",
            Self::Open => "open",
        }
    }
}

/// The part of the document-start script for `setup`.
pub(super) fn setup_js(setup: SetupPage) -> String {
    format!("var SETUP_PAGE = \"{}\";\n{SETUP_JS}", setup.name())
}

const SETUP_JS: &str = r###"var SETUP_DONE_KEY = "hermes-desktop-onboarded-v1", SETUP_LATER_KEY = "hermes-onboarding-skipped-v1";
function setupMark(key, on) {
  try { if (on) { window.localStorage.setItem(key, "1"); } else { window.localStorage.removeItem(key); } } catch (_) {}
}
function setupPutOff() {
  try { return window.localStorage.getItem(SETUP_LATER_KEY) === "1"; } catch (_) { return false; }
}
if (SETUP_PAGE) {
  setupMark(SETUP_DONE_KEY, SETUP_PAGE !== "open");
  setupMark(SETUP_LATER_KEY, SETUP_PAGE === "later");
}

// The view is gone for good when nothing took its place: its buttons can lead to another dialog.
function watchSetup() {
  var seen = false, timer = null, watcher = null;
  function shown() { return Boolean(document.querySelector(".onboarding-v2, [role='dialog'], [role='alertdialog']")); }
  function started() { var root = document.getElementById("root"); return Boolean(root && root.childElementCount); }
  function settle() {
    timer = null;
    if (shown()) { seen = true; return; }
    watcher.disconnect();
    bridgeCall("setup.closed", [{ later: setupPutOff() }]).catch(function () {});
  }
  function look() {
    if (shown()) { seen = true; if (timer) { clearTimeout(timer); timer = null; } return; }
    // Before it was ever seen the page may still be deciding.
    if (!timer && (seen || started())) { timer = setTimeout(settle, seen ? 400 : 5000); }
  }
  watcher = new MutationObserver(look);
  watcher.observe(document, { childList: true, subtree: true });
  look();
}
if (SETUP_PAGE === "open" && typeof document !== "undefined" && typeof MutationObserver === "function") { watchSetup(); }

// Main's pages show a refusal as `status: reason` and read the reason from the reply.
function refusalReason(err) {
  if (!err || !err.status || typeof err.body !== "string" || !err.body) { return err; }
  var reason = err.body;
  try { var detail = JSON.parse(err.body).detail; if (typeof detail === "string" && detail) { reason = detail; } } catch (_) {}
  err.message = err.status + ": " + reason.slice(0, 2000);
  return err;
}

// One-shot, scope-bound hand-off for clicking an expired provider in the native model picker:
// activates the exact matching ExpiredAccountRow (or unauthenticated ProviderRow) button on
// Providers -> Accounts so Desktop's own `startManualProviderOAuth` / `DesktopOnboardingOverlay`
// runs. Never starts without an explicit `wings.startProviderOAuth` carrying `provider`,
// `connectionId`, and `profile`, and never clicks a button from an earlier scope or stale list.
var pendingOAuth = null, oauthObserver = null, oauthTimer = null, oauthBound = false;
var lastOAuthProviders = null, lastOAuthScope = "", lastGuestScope = "";
var oauthListSeq = 0, oauthListAppliedSeq = 0, oauthListDirty = false;
var oauthStaleButtons = typeof WeakSet === "function" ? new WeakSet() : null;
function oauthShown() { return typeof document !== "undefined" && Boolean(document.querySelector(".onboarding-v2, [role='dialog'], [role='alertdialog']")); }
function oauthTrim(el) { return el && typeof el.textContent === "string" ? el.textContent.trim() : ""; }
function oauthNorm(v, fallback) { return typeof v === "string" && v.trim() ? v.trim() : fallback; }
function oauthGuestConn() { return oauthNorm(typeof state === "object" && state ? state.connectionId : "", "local"); }
function oauthGuestProfile() { return oauthNorm(typeof state === "object" && state ? state.profile : "", "default"); }
function oauthGuestScope() { return oauthGuestConn() + "\u0000" + oauthGuestProfile(); }
function oauthScopeOf(req) {
  var c = oauthNorm(req ? req.connectionId : "", oauthGuestConn());
  var p = oauthNorm(req ? req.profile : "", oauthGuestProfile());
  return c + "\u0000" + p;
}
function markCurrentButtonsStale() {
  if (!oauthStaleButtons || typeof document === "undefined" || typeof document.querySelectorAll !== "function") { return; }
  var add = function (b) { if (b && typeof b === "object") { oauthStaleButtons.add(b); } };
  var all = document.querySelectorAll("button");
  for (var i = 0; i < all.length; i += 1) { add(all[i]); }
  var rows = document.querySelectorAll(".portal-provider-row, .px-3");
  for (var r = 0; r < rows.length; r += 1) {
    var row = rows[r];
    if (!row || typeof row.querySelectorAll !== "function") { continue; }
    var btns = row.querySelectorAll("button");
    for (var j = 0; j < btns.length; j += 1) { add(btns[j]); }
  }
}
function isButtonStale(b) { return Boolean(oauthStaleButtons && b && oauthStaleButtons.has(b)); }
function isOAuthListRequest(req) {
  if (!req || typeof req !== "object") { return false; }
  var m = req.method ? String(req.method).toUpperCase() : "GET";
  if (m !== "GET" || typeof req.path !== "string") { return false; }
  return req.path === "/api/providers/oauth" || req.path.indexOf("/api/providers/oauth?") === 0;
}
function isAccountsRoute() {
  if (typeof location !== "object" || !location || typeof location.hash !== "string") { return false; }
  var h = location.hash.replace(/^#/, "");
  return h.indexOf("/settings") === 0 && /(?:^|[?&])tab=providers(?:&|$)/.test(h) && /(?:^|[?&])pview=accounts(?:&|$)/.test(h);
}
function isProviderConnected(entry) {
  if (!entry || typeof entry !== "object") { return false; }
  if (entry.authenticated === true) { return true; }
  var st = entry.status;
  return Boolean(st && (st.logged_in === true || st.authenticated === true || st.connected === true));
}
function cancelProviderOAuth() {
  pendingOAuth = null;
  if (oauthTimer) { clearTimeout(oauthTimer); oauthTimer = null; }
  if (oauthObserver) { try { oauthObserver.disconnect(); } catch (_) {} oauthObserver = null; }
}
function findSignInButton(entry) {
  if (typeof document === "undefined" || typeof document.querySelectorAll !== "function") { return null; }
  var name = typeof entry.name === "string" ? entry.name.trim() : "";
  var signIn = typeof entry.sign_in_label === "string" ? entry.sign_in_label.trim() : "";
  if (!name && !signIn) { return null; }
  var rows = document.querySelectorAll(".portal-provider-row, .px-3");
  for (var i = 0; i < rows.length; i += 1) {
    var row = rows[i];
    if (!row || !row.querySelector || !row.querySelectorAll || !row.querySelector(".text-ds-warning")) { continue; }
    if (name && oauthTrim(row.querySelector(".font-semibold")) !== name) { continue; }
    var btns = row.querySelectorAll("button");
    if (btns.length !== 1 || !btns[0] || btns[0].disabled) { continue; }
    if (signIn && oauthTrim(btns[0]) !== signIn) { continue; }
    return btns[0];
  }
  if (isProviderConnected(entry)) { return null; }
  var all = document.querySelectorAll("button");
  for (var j = 0; j < all.length; j += 1) {
    var b = all[j];
    if (!b || b.disabled) { continue; }
    if (b.closest && b.closest(".onboarding-v2, [role='dialog'], [role='alertdialog']")) { continue; }
    var label = b.querySelector ? oauthTrim(b.querySelector(".font-semibold")) : "";
    if (label && (label === name || (signIn && label === signIn))) { return b; }
  }
  return null;
}
function tryStartPendingProviderOAuth() {
  if (!pendingOAuth) { return; }
  if (oauthShown()) { cancelProviderOAuth(); return; }
  if (!isAccountsRoute()) { return; }
  var curScope = oauthGuestScope();
  if (curScope !== pendingOAuth.scope) { return; }
  if (pendingOAuth.needFreshList || oauthListDirty || lastOAuthScope !== pendingOAuth.scope || !Array.isArray(lastOAuthProviders)) { return; }
  var entry = null;
  for (var i = 0; i < lastOAuthProviders.length; i += 1) {
    var item = lastOAuthProviders[i];
    if (item && item.id === pendingOAuth.provider) { entry = item; break; }
  }
  if (!entry) {
    if (lastOAuthProviders.length > 0) { cancelProviderOAuth(); }
    return;
  }
  var btn = findSignInButton(entry);
  if (!btn || isButtonStale(btn)) { return; }
  cancelProviderOAuth();
  try { btn.click(); } catch (_) {}
}
function armProviderOAuth(detail) {
  var id = detail && typeof detail.provider === "string" ? detail.provider.trim() : "";
  var conn = detail && typeof detail.connectionId === "string" ? detail.connectionId.trim() : "";
  var prof = detail && typeof detail.profile === "string" ? detail.profile.trim() : "";
  cancelProviderOAuth();
  if (!id || id.length > 128 || !/^[A-Za-z0-9._-]+$/.test(id) || !conn || !prof) { return; }
  if (oauthShown()) { return; }
  var targetScope = conn + "\u0000" + prof;
  var curScope = oauthGuestScope();
  lastGuestScope = curScope;
  var hasMatchingList = !oauthListDirty && Array.isArray(lastOAuthProviders) && lastOAuthScope === targetScope;
  if (!hasMatchingList || curScope !== targetScope) { markCurrentButtonsStale(); }
  pendingOAuth = {
    provider: id,
    scope: targetScope,
    needFreshList: !hasMatchingList,
    seenTargetScope: curScope === targetScope,
    startScope: curScope
  };
  if (typeof MutationObserver === "function" && typeof document !== "undefined") {
    oauthObserver = new MutationObserver(tryStartPendingProviderOAuth);
    oauthObserver.observe(document, { childList: true, subtree: true });
  }
  oauthTimer = setTimeout(cancelProviderOAuth, 10000);
  tryStartPendingProviderOAuth();
}
function onOAuthScopeChanged(evt) {
  var nextScope = oauthGuestScope();
  var changed = nextScope !== lastGuestScope;
  lastGuestScope = nextScope;
  if (!changed && !(evt && (evt.signedOut || evt.reason))) { return; }
  markCurrentButtonsStale();
  lastOAuthProviders = null;
  lastOAuthScope = "";
  oauthListDirty = true;
  oauthListAppliedSeq = oauthListSeq;
  if (!pendingOAuth) { return; }
  if (nextScope === pendingOAuth.scope) {
    pendingOAuth.seenTargetScope = true;
    pendingOAuth.needFreshList = true;
  } else if (pendingOAuth.seenTargetScope || nextScope !== pendingOAuth.startScope) {
    cancelProviderOAuth();
  } else {
    pendingOAuth.needFreshList = true;
  }
}
function bindProviderOAuthListeners() {
  if (oauthBound) { return; }
  lastGuestScope = oauthGuestScope();
  if (typeof nativeListeners === "object" && nativeListeners) {
    oauthBound = true;
    (nativeListeners["wings.startProviderOAuth"] = nativeListeners["wings.startProviderOAuth"] || []).push(armProviderOAuth);
    (nativeListeners["wings.cancelProviderOAuth"] = nativeListeners["wings.cancelProviderOAuth"] || []).push(cancelProviderOAuth);
  }
  if (typeof connListeners !== "undefined" && Array.isArray(connListeners)) {
    connListeners.push(onOAuthScopeChanged);
  }
  if (typeof document !== "undefined" && document.addEventListener) {
    document.addEventListener("keydown", function (e) { if (pendingOAuth && e && e.key === "Escape") { cancelProviderOAuth(); } }, true);
    document.addEventListener("visibilitychange", function () {
      if (document.hidden || document.visibilityState === "hidden") {
        cancelProviderOAuth();
        markCurrentButtonsStale();
        lastOAuthProviders = null;
        lastOAuthScope = "";
      }
    });
  }
  if (typeof window !== "undefined" && window.addEventListener) {
    var onRoute = function () {
      if (!pendingOAuth) { return; }
      if (isAccountsRoute()) { tryStartPendingProviderOAuth(); } else { cancelProviderOAuth(); }
    };
    window.addEventListener("hashchange", onRoute);
    window.addEventListener("popstate", onRoute);
    window.addEventListener("pagehide", cancelProviderOAuth);
  }
}

function setupDesktop(desktop) {
  bindProviderOAuthListeners();
  var api = desktop.api;
  desktop.api = function (request) {
    var isList = isOAuthListRequest(request);
    var reqSeq = isList ? (oauthListSeq += 1) : 0;
    var reqScope = isList ? oauthScopeOf(request) : "";
    return api.call(desktop, request).then(function (res) {
      if (isList && reqSeq > oauthListAppliedSeq && res && Array.isArray(res.providers)) {
        var switched = Boolean(lastOAuthScope && lastOAuthScope !== reqScope);
        var awaitingFresh = Boolean(pendingOAuth && (pendingOAuth.needFreshList || pendingOAuth.scope !== reqScope));
        if (switched || awaitingFresh || oauthListDirty) { markCurrentButtonsStale(); }
        oauthListAppliedSeq = reqSeq;
        lastOAuthProviders = res.providers;
        lastOAuthScope = reqScope;
        oauthListDirty = false;
        if (pendingOAuth) {
          if (pendingOAuth.scope === reqScope) {
            pendingOAuth.needFreshList = false;
            tryStartPendingProviderOAuth();
          } else {
            pendingOAuth.needFreshList = true;
          }
        }
      }
      return res;
    }, function (err) {
      if (isList && (!pendingOAuth || reqScope === pendingOAuth.scope)) { cancelProviderOAuth(); }
      throw refusalReason(err);
    });
  };
  desktop.freeTierChallenge = { run: function (request) { return bridgeCall("freeTierChallenge.run", [request || {}], 0); } };
  return desktop;
}"###;

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    const CHECKS: &str = r#"
const assert = require("node:assert");
const kept = new Map([["hermes-desktop-onboarded-v1", "1"], ["hermes-onboarding-skipped-v1", "1"]]);
globalThis.window = { localStorage: {
  getItem: k => kept.has(k) ? kept.get(k) : null, setItem: (k, v) => kept.set(k, v), removeItem: k => kept.delete(k) } };
let shown = false, look = null, timers = [], calls = [], off = 0;
globalThis.document = { querySelector: () => shown ? {} : null, getElementById: () => ({ childElementCount: 1 }) };
globalThis.MutationObserver = class { constructor(f) { look = f; } observe() {} disconnect() { off += 1; } };
globalThis.setTimeout = (f, ms) => timers.push([f, ms]);
globalThis.clearTimeout = n => { timers[n - 1] = null; };
globalThis.bridgeCall = (method, args, ms) => { calls.push([method, args, ms]); return Promise.resolve("done"); };
const due = () => { const now = timers.filter(Boolean); timers = []; now.forEach(([f]) => f()); };
"#;

    fn run(mode: SetupPage, checks: &str) {
        let source = format!(
            "{CHECKS}\n(function () {{ {}\n{checks}\n}})();",
            setup_js(mode)
        );
        let out = Command::new("node")
            .arg("-e")
            .arg(source)
            .output()
            .expect("node");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn the_page_starts_with_what_the_host_knows() {
        let marks = "const marks = [kept.has(SETUP_DONE_KEY), kept.has(SETUP_LATER_KEY)];";
        for (mode, want) in [
            (SetupPage::Settled, "[true, false]"),
            (SetupPage::Later, "[true, true]"),
            (SetupPage::Open, "[false, false]"),
        ] {
            run(mode, &format!("{marks} assert.deepEqual(marks, {want});"));
        }
        run(
            SetupPage::Settled,
            "assert.equal(look, null, 'only the setup page is watched');",
        );
    }

    #[test]
    fn the_host_hears_once_when_the_view_is_gone() {
        run(
            SetupPage::Open,
            r"
assert.equal(timers[0][1], 5000, 'the page may still be deciding');
shown = true; look();
due(); assert.equal(calls.length, 0);
shown = false; look(); shown = true; look(); due();
assert.equal(calls.length, 0, 'another dialog took its place');
kept.set(SETUP_LATER_KEY, '1');
shown = false; look(); assert.equal(timers.filter(Boolean)[0][1], 400); due();
assert.deepEqual(calls, [['setup.closed', [{ later: true }], undefined]]);
assert.equal(off, 1);
",
        );
    }

    #[test]
    fn a_check_waits_as_long_as_the_person_needs() {
        run(
            SetupPage::Settled,
            r"
setupDesktop({ api: null }).freeTierChallenge.run({ url: 'u' });
assert.deepEqual(calls, [['freeTierChallenge.run', [{ url: 'u' }], 0]]);
",
        );
    }

    #[test]
    fn a_refusal_gives_the_gateways_own_reason() {
        run(
            SetupPage::Settled,
            r#"
const said = body => {
  const api = () => Promise.reject(Object.assign(new Error("upstream returned HTTP 403"), { status: 403, body }));
  return setupDesktop({ api }).api({}).then(() => "sent", err => err.message + "|" + err.status);
};
Promise.all([said('{"detail":"Not yours to change."}'), said("plain"), said(undefined)]).then(all => {
  assert.deepEqual(all, ["403: Not yours to change.|403", "403: plain|403", "upstream returned HTTP 403|403"]);
}).catch(err => { console.error(err); process.exit(1); });
"#,
        );
    }

    #[test]
    fn toolmodel_p09_provider_oauth_handoff_respects_click_cancel_and_unknown() {
        run(
            SetupPage::Settled,
            r###"
globalThis.nativeListeners = Object.create(null);
globalThis.connListeners = [];
globalThis.state = { connectionId: "local", profile: "default" };
globalThis.location = { hash: "#/settings?tab=providers&pview=accounts" };
const winListeners = {};
const docListeners = {};
globalThis.window.addEventListener = (t, f) => { (winListeners[t] ||= []).push(f); };
globalThis.window.removeEventListener = () => {};
globalThis.document.addEventListener = (t, f) => { (docListeners[t] ||= []).push(f); };
globalThis.document.removeEventListener = () => {};
globalThis.document.visibilityState = "visible";
globalThis.document.hidden = false;
let rows = [];
let allButtons = [];
globalThis.document.querySelectorAll = sel => {
  if (sel.includes("portal-provider-row")) return rows;
  if (sel === "button") return allButtons;
  return [];
};
let clicks = [];
const mkBtn = (text, label, disabled = false) => ({
  disabled,
  textContent: text,
  closest: () => null,
  querySelector: sel => sel === ".font-semibold" && label ? { textContent: label } : null,
  click: () => clicks.push(text + ":" + (label || "")),
});
const mkExpiredRow = (name, btnText) => {
  const btn = mkBtn(btnText, null);
  return {
    querySelector: sel => sel === ".text-ds-warning" ? {} : sel === ".font-semibold" ? { textContent: name } : null,
    querySelectorAll: sel => sel === "button" ? [btn] : [],
  };
};
const mkConnectedRow = (name) => {
  const b1 = mkBtn("Disconnect", null);
  const b2 = mkBtn("Refresh", null);
  return {
    querySelector: sel => sel === ".font-semibold" ? { textContent: name } : null,
    querySelectorAll: sel => sel === "button" ? [b1, b2] : [],
  };
};
const d = setupDesktop({
  api: () => Promise.resolve({
    providers: [
      { id: "anthropic", name: "Anthropic", sign_in_label: "Sign in again", status: { logged_in: false } },
      { id: "anthropic-other", name: "Anthropic Legacy", sign_in_label: "Sign in again", status: { logged_in: false } },
      { id: "connected", name: "Connected", status: { logged_in: true } },
    ],
  }),
});
rows = [mkExpiredRow("Anthropic", "Sign in again"), mkExpiredRow("Anthropic Legacy", "Sign in again"), mkConnectedRow("Connected")];
assert.ok(Array.isArray(nativeListeners["wings.startProviderOAuth"]), "expected listener registered");
d.api({ path: "/api/providers/oauth" }).then(() => {
  // 1. Never starts without explicit host event (click).
  assert.deepEqual(clicks, []);
  // 2. Unknown provider clears and clicks nothing.
  const start = provider => nativeListeners["wings.startProviderOAuth"].forEach(f => f({ provider, connectionId: "local", profile: "default" }));
  start("no-such-provider");
  assert.deepEqual(clicks, []);
  // 3. Connected provider row (no warning, 2 buttons) is never clicked.
  start("connected");
  assert.deepEqual(clicks, []);
  // 4. Matching expired provider clicks exact row once, not prefix sibling.
  start("anthropic");
  assert.deepEqual(clicks, ["Sign in again:"]);
  // 5. One-shot: subsequent DOM mutation / re-fetch does not click again.
  return d.api({ path: "/api/providers/oauth" });
}).then(() => {
  const start = provider => nativeListeners["wings.startProviderOAuth"].forEach(f => f({ provider, connectionId: "local", profile: "default" }));
  assert.deepEqual(clicks, ["Sign in again:"]);
  // 6. Cancel before row mounts prevents click when row later appears.
  rows = [];
  start("anthropic");
  nativeListeners["wings.cancelProviderOAuth"].forEach(f => f({}));
  rows = [mkExpiredRow("Anthropic", "Sign in again")];
  if (look) look();
  assert.deepEqual(clicks, ["Sign in again:"]);
  // 7. Escape cancels before row mounts.
  rows = [];
  start("anthropic");
  (docListeners.keydown || []).forEach(f => f({ key: "Escape" }));
  rows = [mkExpiredRow("Anthropic", "Sign in again")];
  if (look) look();
  assert.deepEqual(clicks, ["Sign in again:"]);
  // 8. Timeout (10s) cancels if row never renders.
  rows = [];
  start("anthropic");
  due();
  rows = [mkExpiredRow("Anthropic", "Sign in again")];
  if (look) look();
  assert.deepEqual(clicks, ["Sign in again:"]);
  // 9. Already-open dialog blocks click behind it.
  shown = true;
  start("anthropic");
  assert.deepEqual(clicks, ["Sign in again:"]);
  shown = false;
  // 10. Unauthenticated ProviderRow works when ExpiredAccountRow is absent.
  rows = [];
  allButtons = [mkBtn("Sign in again", "Anthropic")];
  start("anthropic");
  assert.deepEqual(clicks, ["Sign in again:", "Sign in again:Anthropic"]);
  // 11. Hash change leaving accounts cancels; arriving on accounts triggers once.
  allButtons = [];
  rows = [];
  start("anthropic");
  globalThis.location.hash = "#/settings?tab=general";
  (winListeners.hashchange || []).forEach(f => f());
  globalThis.location.hash = "#/settings?tab=providers&pview=accounts";
  rows = [mkExpiredRow("Anthropic", "Sign in again")];
  (winListeners.hashchange || []).forEach(f => f());
  assert.deepEqual(clicks, ["Sign in again:", "Sign in again:Anthropic"]);
  // 12. Armed on another route waits until hashchange lands on accounts, then fires once.
  globalThis.location.hash = "#/settings?tab=general";
  start("anthropic");
  assert.deepEqual(clicks, ["Sign in again:", "Sign in again:Anthropic"]);
  globalThis.location.hash = "#/settings?tab=providers&pview=accounts";
  (winListeners.hashchange || []).forEach(f => f());
  assert.deepEqual(clicks, ["Sign in again:", "Sign in again:Anthropic", "Sign in again:"]);
  // 13. visibilitychange hidden cancels and drops cached provider list.
  rows = [];
  start("anthropic");
  globalThis.document.hidden = true;
  (docListeners.visibilitychange || []).forEach(f => f());
  globalThis.document.hidden = false;
  rows = [mkExpiredRow("Anthropic", "Sign in again")];
  if (look) look();
  assert.deepEqual(clicks, ["Sign in again:", "Sign in again:Anthropic", "Sign in again:"]);
}).catch(err => { console.error(err); process.exit(1); });
"###,
        );
    }

    #[test]
    fn toolmodel_p09_provider_oauth_waits_for_matching_scope_and_fresh_rows() {
        run(
            SetupPage::Settled,
            r###"
globalThis.nativeListeners = Object.create(null);
globalThis.connListeners = [];
globalThis.state = { connectionId: "local", profile: "agent-a" };
globalThis.location = { hash: "#/settings?tab=providers&pview=accounts" };
globalThis.window.addEventListener = () => {};
globalThis.document.addEventListener = () => {};
globalThis.document.visibilityState = "visible";
globalThis.document.hidden = false;
let rows = [];
let allButtons = [];
globalThis.document.querySelectorAll = sel => {
  if (sel.includes("portal-provider-row")) return rows;
  if (sel === "button") return allButtons;
  return [];
};
let clicks = [];
const mkExpiredRow = (tag, name = "Anthropic") => {
  const btn = {
    disabled: false,
    textContent: "Sign in again",
    closest: () => null,
    querySelector: () => null,
    click: () => clicks.push(tag),
  };
  return {
    btn,
    querySelector: sel => sel === ".text-ds-warning" ? {} : sel === ".font-semibold" ? { textContent: name } : null,
    querySelectorAll: sel => sel === "button" ? [btn] : [],
  };
};
const list = (ids) => ({ providers: ids.map(id => ({ id, name: id === "anthropic" ? "Anthropic" : "Nous", sign_in_label: "Sign in again", status: { logged_in: false } })) });
const deferred = () => { let resolve, reject; const promise = new Promise((res, rej) => { resolve = res; reject = rej; }); return { promise, resolve, reject }; };
const emitStart = (detail) => (nativeListeners["wings.startProviderOAuth"] || []).forEach(f => f(detail));
const setScope = (connectionId, profile) => {
  state.connectionId = connectionId;
  state.profile = profile;
  connListeners.forEach(f => f({ connectionId, profile }));
};
let nextPromise = null;
const d = setupDesktop({
  api: () => { const p = nextPromise; nextPromise = null; return p || Promise.resolve(list(["anthropic"])); },
});

(async () => {
  // Seed agent-a with expired anthropic and its mounted row.
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-a" });
  const rowA = mkExpiredRow("agent-a");
  rows = [rowA];

  // Unscoped event must be rejected (never clicks agent-a).
  emitStart({ provider: "anthropic" });
  emitStart({ provider: "anthropic", connectionId: "local" });
  emitStart({ provider: "anthropic", profile: "agent-a" });
  assert.deepEqual(clicks, [], "unscoped startProviderOAuth must not click");

  // Click for agent-b while page is open on agent-a (same provider) must NOT click agent-a.
  emitStart({ provider: "anthropic", connectionId: "local", profile: "agent-b" });
  assert.deepEqual(clicks, [], "must not click agent-a row when waiting for agent-b");

  // A failed in-flight list for agent-a must not cancel the wait for agent-b.
  const failA = deferred();
  nextPromise = failA.promise;
  const failAPromise = d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-a" }).catch(() => {});
  failA.reject(new Error("aborted"));
  await failAPromise;

  // Scope changes to agent-b; in-flight reply for agent-b resolves BEFORE React swaps rowA -> rowB.
  setScope("local", "agent-b");
  const reqB = deferred();
  nextPromise = reqB.promise;
  const pB = d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-b" });
  reqB.resolve(list(["anthropic"]));
  await pB;
  assert.deepEqual(clicks, [], "must not click stale rowA even after agent-b list resolves");

  // Fresh rowB mounts -> clicks agent-b once.
  const rowB = mkExpiredRow("agent-b");
  rows = [rowB];
  if (look) look();
  assert.deepEqual(clicks, ["agent-b"], "expected click on fresh rowB");

  // Switch during the wait (agent-b -> agent-c): cancels; later agent-b or agent-c rows do NOT click.
  clicks = [];
  setScope("local", "agent-a");
  const rowA2 = mkExpiredRow("agent-a2");
  rows = [rowA2];
  emitStart({ provider: "anthropic", connectionId: "local", profile: "agent-b" });
  setScope("local", "agent-b");
  const reqB2 = deferred();
  nextPromise = reqB2.promise;
  const pB2 = d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-b" });
  // User switches to agent-c while agent-b's request is in flight!
  setScope("local", "agent-c");
  reqB2.resolve(list(["anthropic"]));
  await pB2;
  rows = [mkExpiredRow("agent-b2"), mkExpiredRow("agent-c")];
  if (look) look();
  assert.deepEqual(clicks, [], "switching to agent-c during wait must cancel hand-off");

  // Timeout: page stays on agent-a, click for agent-b, 10s passes -> gives up.
  clicks = [];
  setScope("local", "agent-a");
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-a" });
  rows = [mkExpiredRow("agent-a3")];
  emitStart({ provider: "anthropic", connectionId: "local", profile: "agent-b" });
  due();
  setScope("local", "agent-b");
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-b" });
  rows = [mkExpiredRow("agent-b3")];
  if (look) look();
  assert.deepEqual(clicks, [], "must give up after 10s timeout");

  // Same profile name on a different connection (local::default vs remote-1::default): never clicks local button.
  clicks = [];
  setScope("local", "default");
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "default" });
  const rowLocal = mkExpiredRow("local-default");
  rows = [rowLocal];
  emitStart({ provider: "anthropic", connectionId: "remote-1", profile: "default" });
  assert.deepEqual(clicks, []);
  setScope("remote-1", "default");
  await d.api({ path: "/api/providers/oauth", connectionId: "remote-1", profile: "default" });
  assert.deepEqual(clicks, [], "stale local-default button must not be clicked for remote-1");
  rows = [mkExpiredRow("remote-default")];
  if (look) look();
  assert.deepEqual(clicks, ["remote-default"]);

  // Unknown provider on agent-a does NOT prematurely cancel wait for agent-b which has it.
  clicks = [];
  setScope("local", "agent-a");
  nextPromise = Promise.resolve(list(["anthropic"]));
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-a" });
  rows = [mkExpiredRow("a-anth")];
  emitStart({ provider: "nous", connectionId: "local", profile: "agent-b" });
  setScope("local", "agent-b");
  nextPromise = Promise.resolve(list(["nous"]));
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-b" });
  rows = [mkExpiredRow("b-nous", "Nous")];
  if (look) look();
  assert.deepEqual(clicks, ["b-nous"]);

  // Direct jump agent-a -> agent-c while waiting for agent-b cancels.
  clicks = [];
  setScope("local", "agent-a");
  emitStart({ provider: "anthropic", connectionId: "local", profile: "agent-b" });
  setScope("local", "agent-c");
  setScope("local", "agent-b");
  await d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-b" });
  rows = [mkExpiredRow("b-late")];
  if (look) look();
  assert.deepEqual(clicks, [], "A->C jump must cancel wait for B");

  // Out-of-order stale response for agent-a arriving after host.scopeChanged(agent-b) is ignored,
  // and host.scopeChanged(agent-b) arriving right before wings.startProviderOAuth still waits for B.
  clicks = [];
  setScope("local", "agent-a");
  const slowA = deferred();
  nextPromise = slowA.promise;
  const pSlowA = d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-a" });
  rows = [mkExpiredRow("a-old")];
  setScope("local", "agent-b");
  emitStart({ provider: "anthropic", connectionId: "local", profile: "agent-b" });
  slowA.resolve(list(["anthropic"]));
  await pSlowA;
  assert.deepEqual(clicks, [], "slow pre-switch agent-a response must be ignored");
  const reqB3 = deferred();
  nextPromise = reqB3.promise;
  const pB3 = d.api({ path: "/api/providers/oauth", connectionId: "local", profile: "agent-b" });
  reqB3.resolve(list(["anthropic"]));
  await pB3;
  assert.deepEqual(clicks, [], "still waits for fresh B row");
  rows = [mkExpiredRow("b-fresh")];
  if (look) look();
  assert.deepEqual(clicks, ["b-fresh"]);
})().catch(err => { console.error(err); process.exit(1); });
"###,
        );
    }
}
