//! Leaving a page: when Escape does, and whether a hidden page still holds something the user
//! would lose.
//!
//! A `beforeunload` listener alone says nothing: Desktop registers several that only save caches,
//! one of them on every page. So the listeners are asked, the way a browser asks them, and text the
//! user typed and has not saved is found directly. Chats running on the server lose nothing.
//! Interpolated by [`super::script`] ahead of `script_stubs`, which reports each finished write.

pub(super) const LEAVE_PAGE_JS: &str = r###"var typedFields = typeof Map === "function" ? new Map() : null;
var textBefore = typeof WeakMap === "function" ? new WeakMap() : null;
var TEXT_TYPES = ["text", "password", "email", "url", "number", "tel", ""];
var SEARCH_BOX = "[data-slot=search-field],[role=search],[cmdk-root],[data-slot^=composer]";

function fieldText(el) { return el.isContentEditable ? String(el.innerText || "") : String(el.value || ""); }

// Text fields only; what is typed into a search box or the message box is not lost work.
function holdsWork(el) {
  if (!el || el.readOnly || el.disabled || typeof el.closest !== "function") { return false; }
  var tag = String(el.tagName || "").toUpperCase();
  var type = String(el.type || "").toLowerCase();
  if (!el.isContentEditable && tag !== "TEXTAREA" && !(tag === "INPUT" && TEXT_TYPES.indexOf(type) !== -1)) { return false; }
  var role = String((el.getAttribute && el.getAttribute("role")) || "");
  return role !== "searchbox" && role !== "combobox" && !el.closest(SEARCH_BOX);
}

// The agent page keeps its instructions draft when its editor closes; other forms drop theirs.
function keepsClosedDrafts() { return splitRoute(lastRoute).path === "/agent-settings"; }

function unsavedText() {
  if (!typedFields) { return false; }
  var found = false;
  typedFields.forEach(function (text, el) {
    if (el.isConnected) { text = fieldText(el); typedFields.set(el, text); }
    else if (!keepsClosedDrafts()) { typedFields.delete(el); return; }
    if (text !== textBefore.get(el)) { found = true; }
  });
  return found;
}

// Escape does not leave a field in the middle of an edit.
function editingText() {
  var el = document.activeElement;
  return Boolean(typedFields && el && typedFields.has(el) && fieldText(el) !== textBefore.get(el));
}

// A drop-down that is open under its field closes on Escape without claiming the key. The command
// lists always say they are open.
function listOpen(el) {
  return Boolean(el && typeof el.matches === "function" && el.matches("[role=combobox][aria-expanded=true]:not([cmdk-input])"));
}

// What the page closes or clears later in the same press: a sheet and the connections search listen
// on the window, and a search field empties itself as the key's default action.
function pageTakesEscape(el) {
  if (document.querySelector("[data-slot=sheet-scrim]")) { return true; }
  return Boolean(el && el.value && typeof el.matches === "function" && el.matches("input[type=search], .conn-search input"));
}

// A write that went through saved every typed text it carried.
function textWasSaved(body) {
  if (!typedFields || !typedFields.size || body == null) { return; }
  var sent = typeof body === "string" ? body : JSON.stringify(body);
  typedFields.forEach(function (text, el) {
    if (el.isConnected && !el.isContentEditable) { text = fieldText(el); }
    var inner = JSON.stringify(text.trim()).slice(1, -1);
    if (el.isContentEditable || sent.indexOf(inner) !== -1) { textBefore.set(el, text); typedFields.delete(el); }
  });
}

if (textBefore && typeof document !== "undefined" && typeof document.addEventListener === "function") {
  document.addEventListener("focusin", function (event) {
    var el = event.target;
    if (holdsWork(el) && !typedFields.has(el)) { textBefore.set(el, fieldText(el)); }
  }, true);
  document.addEventListener("input", function (event) {
    var el = event.target;
    if (!holdsWork(el)) { return; }
    if (!textBefore.has(el)) { textBefore.set(el, ""); }
    typedFields.set(el, fieldText(el));
  }, true);
}

// First among the page's listeners on the window: Desktop's page overlay claims Escape there and
// stays, because its pages cover nothing to go back to.
if (typeof origAdd === "function") {
  // Looked at before the page's own handlers, which may close the field or its list.
  var escapeKept = false;
  origAdd("keydown", function (ev) { if (ev && ev.key === "Escape") { escapeKept = editingText() || listOpen(ev.target); } }, true);
  origAdd("keydown", function (ev) {
    if (!ev || ev.key !== "Escape" || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229 || pageTakesEscape(ev.target)) { return; }
    // Claimed, or the web view hands the same press on to the window and so to the chat.
    ev.preventDefault();
    if (!ev.repeat && !escapeKept) { sendEvt("guest.escapeUnhandled", {}); }
  });
}

function unloadRefused() {
  if (!beforeUnloadSet) { return false; }
  var refused = false;
  var ask = { type: "beforeunload", target: window, cancelable: true, preventDefault: function () { refused = true; } };
  Object.defineProperty(ask, "defaultPrevented", { get: function () { return refused; } });
  Object.defineProperty(ask, "returnValue", { get: function () { return ""; }, set: function () { refused = true; } });
  Array.from(beforeUnloadSet).some(function (listener) {
    try { if (typeof listener.call(window, ask) === "string") { refused = true; } } catch (_) {}
    return refused;
  });
  return refused;
}

// Asked once the page has been hidden for a while. "" lets the host close it.
window.__wingsHoldsWork = function () {
  if (inFlightWrites > 0) { return "write"; }
  if (unsavedText()) { return "text"; }
  return unloadRefused() ? "refused" : "";
};"###;

#[cfg(test)]
#[path = "script_leave_tests.rs"]
mod tests;
