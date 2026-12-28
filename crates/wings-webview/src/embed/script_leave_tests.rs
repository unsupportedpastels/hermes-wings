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

#[test]
fn page_holds_only_real_unsaved_work() {
    let source = format!("{HARNESS}\n{LEAVE_PAGE_JS}\n{CHECKS}");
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
