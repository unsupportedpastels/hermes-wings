use std::process::{Command, Stdio};

use super::LEAVE_PAGE_JS;

const HARNESS: &str = r###"
const assert = require("node:assert/strict");
globalThis.window = globalThis;
globalThis.document = new EventTarget();
var beforeUnloadSet = new Set(), inFlightWrites = 0, lastRoute = "/settings";
function splitRoute(r) { return { path: r.split("?")[0] }; }
function field(over) {
  return Object.assign({
    tagName: "INPUT", type: "text", value: "", isConnected: true, isContentEditable: false,
    getAttribute: () => null, closest: () => null
  }, over);
}
function send(type, target) {
  const event = new Event(type);
  Object.defineProperty(event, "target", { value: target });
  document.dispatchEvent(event);
}
function type(el, text) { send("focusin", el); el.value = text; el.innerText = text; send("input", el); }
"###;

const CHECKS: &str = r###"
const holds = () => window.__wingsHoldsWork();
assert.equal(holds(), "");

// Desktop's own listeners save caches and refuse nothing. They run, so the caches are saved.
let saved = 0;
beforeUnloadSet.add(() => { saved += 1; });
assert.equal(holds(), ""); assert.equal(saved, 1);
for (const refuse of [e => e.preventDefault(), e => { e.returnValue = ""; }, () => "stay?"]) {
  beforeUnloadSet.add(refuse); assert.equal(holds(), "refused");
  beforeUnloadSet.delete(refuse); assert.equal(holds(), "");
}
beforeUnloadSet.add(() => { throw new Error("broken"); });
assert.equal(holds(), "");

inFlightWrites = 1; assert.equal(holds(), "write"); inFlightWrites = 0;

// Typed text is kept until it is put back, sent, or its form is closed.
const name = field({ value: "old" });
type(name, "new"); assert.equal(holds(), "text");
type(name, "old"); assert.equal(holds(), "");
type(name, 'a "b"'); textWasSaved({ other: 1 }); assert.equal(holds(), "text");
textWasSaved({ deep: { name: 'a "b"' } }); assert.equal(holds(), "");
type(name, "again"); textWasSaved(undefined); assert.equal(holds(), "text");
name.isConnected = false; assert.equal(holds(), "");

const editor = field({ tagName: "DIV", type: undefined, isContentEditable: true, innerText: "x" });
type(editor, "typed"); assert.equal(holds(), "text");
textWasSaved({ content: "typed" }); assert.equal(holds(), "");

// The agent page keeps a draft whose editor was closed.
lastRoute = "/agent-settings?page=chats";
const soul = field({ tagName: "TEXTAREA", type: "textarea" });
type(soul, "draft"); soul.isConnected = false; assert.equal(holds(), "text");
textWasSaved({ content: "draft" }); assert.equal(holds(), "");

// Searching is not work.
for (const search of [{ type: "search" }, { closest: () => ({}) }, { getAttribute: () => "combobox" },
  { type: "checkbox" }, { readOnly: true }]) {
  type(field(search), "query"); assert.equal(holds(), "", JSON.stringify(search));
}
console.log("leave ok");
"###;

fn run_node(source: &str) {
    let Ok(out) = Command::new("node")
        .arg("-e")
        .arg(source)
        .stdin(Stdio::null())
        .output()
    else {
        eprintln!("node is not installed; skipped");
        return;
    };
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("leave ok"));
}

#[test]
fn page_holds_only_real_unsaved_work() {
    run_node(&format!("{HARNESS}\n{LEAVE_PAGE_JS}\n{CHECKS}"));
}

const ESCAPE_CHECKS: &str = r###"
let field1 = null;
Object.defineProperty(document, "activeElement", { get: () => field1 });
const el = (is, over) => field(Object.assign({ matches: s => s.split(", ").includes(is) }, over));
// The page's own listener on the window comes later, as in Desktop, and claims what reaches it.
let reached = 0;
page.addEventListener("keydown", ev => { if (!ev.defaultPrevented) { reached += 1; ev.preventDefault(); } });
function press(over, target) {
  const ev = new Event("keydown", { cancelable: true });
  Object.assign(ev, { key: "Escape" }, over);
  Object.defineProperty(ev, "target", { value: target || field({ matches: () => false }) });
  sent = 0; reached = 0;
  page.dispatchEvent(ev);
  return [sent, reached];
}
assert.deepEqual(press(), [1, 0]);
assert.deepEqual(press({ repeat: true }), [0, 0], "held: leaves once, and is still claimed");
assert.deepEqual(press({ key: "a" }), [0, 1]);
assert.deepEqual(press({ isComposing: true }), [0, 1]);
assert.deepEqual(press({ keyCode: 229 }), [0, 1]);

const name = el("input", { value: "old" });
field1 = name;
assert.deepEqual(press({}, name), [1, 0], "focused, not edited");
type(name, "new"); assert.deepEqual(press({}, name), [0, 0], "in the middle of an edit");
field1 = null; assert.deepEqual(press(), [1, 0], "the edit is kept and no longer in hand");
field1 = name; type(name, "old"); assert.deepEqual(press({}, name), [1, 0], "put back");

const list = el("[role=combobox][aria-expanded=true]:not([cmdk-input])");
assert.deepEqual(press({}, list), [0, 0], "its list is open");
const search = el("input[type=search]", { value: "q" });
assert.deepEqual(press({}, search), [0, 1], "the search empties first");
search.value = ""; assert.deepEqual(press({}, search), [1, 0]);
sheet = {}; assert.deepEqual(press(), [0, 1], "the sheet closes first");
console.log("leave ok");
"###;

#[test]
fn escape_leaves_the_page_once_and_only_when_nothing_in_it_needs_the_key() {
    let window = r###"
const page = new EventTarget();
var origAdd = page.addEventListener.bind(page), sent = 0, sheet = null;
document.querySelector = () => sheet;
function sendEvt(type) { if (type === "guest.escapeUnhandled") { sent += 1; } }
"###;
    run_node(&format!(
        "{HARNESS}\n{window}\n{LEAVE_PAGE_JS}\n{ESCAPE_CHECKS}"
    ));
}
