use std::io::{Read as _, Write as _};
use std::net::TcpStream; // wings:loopback-only
use std::process::{Command, Stdio};

use super::super::script::build_at_document_start_script;
use super::super::server::{BLANK_PATH, PortalLoopbackServer};
use super::LEAN_JS;
use crate::embed::PortalEmbedConfig;

const HARNESS: &str = r###"
const assert = require("node:assert/strict");
globalThis.window = globalThis;
var state = { connectionId: "c1" };
const timers = [], idles = [], store = {};
window.localStorage = { getItem: k => store[k] ?? null };
const realTimeout = setTimeout;
window.setTimeout = (task, delay) => { timers.push(delay); return realTimeout(task, 0); };
window.requestIdleCallback = task => { idles.push(task); return 7; };
"###;

const CHECKS: &str = r###"
(async () => {
  // Loading other pages ahead is dropped, in the words the bundle has for it; the rest runs.
  const i = async () => {}, r = () => {}, Page = { preload: async () => {} };
  const spare = [()=>void i().then(r,r), ()=>void Page.preload().catch(()=>{})];
  for (const task of spare) {
    assert.equal(window.setTimeout(task, 200), 0);
    assert.equal(window.requestIdleCallback(task, { timeout: 2000 }), 0);
  }
  assert.deepEqual([timers, idles], [[], []]);
  window.setTimeout(() => {}, 200); window.setTimeout(spare[0], 50);
  window.requestIdleCallback(() => {});
  assert.deepEqual([timers.length, idles.length], [2, 1]);
  // A Routines page that closed while holding a delete still gets it finished.
  store[HELD_DELETES] = "[{}]";
  window.requestIdleCallback(spare[0]); window.requestIdleCallback(spare[1]);
  assert.equal(idles.length, 2);

  // The same read asked twice at once goes out once; after a write it goes out again.
  let asked = 0, answer;
  const api = sharedReads(() => { asked += 1; return new Promise(done => { answer = done; }); });
  const both = [api({ path: "/a" }), api({ path: "/a" })];
  api({ path: "/b" }).then(() => {}); assert.equal(asked, 2);
  const late = api({ path: "/a", method: "POST" }), after = api({ path: "/a" });
  assert.equal(asked, 4);
  answer({ v: 1 }); assert.deepEqual(await after, { v: 1 });
  asked = 0;
  const pair = [api({ path: "/c" }), api({ path: "/c" })];
  answer({ list: [1] });
  const [one, two] = await Promise.all(pair);
  assert.deepEqual([asked, one, two], [1, { list: [1] }, { list: [1] }]);
  assert.notEqual(one, two);
  api({ path: "/c" }); assert.equal(asked, 2);
  for (const [method, reads] of [["profiles.list", true], ["display.status", true], ["config.set", false], ["profiles.configure", false]]) {
    assert.equal(READ_CALL.test(JSON.stringify({ jsonrpc: "2.0", id: 1, method })), reads, method);
  }
  console.log("lean ok"); process.exit(0);
})().catch(e => { console.error(e); process.exit(1); });
"###;

/// The page that only starts the web process must not start the bridge, which would report it ready.
#[test]
fn the_empty_start_page_is_empty_and_the_script_does_nothing_there() {
    let _port_lock = crate::embed::server::lock_preferred_port_range();
    let root = std::env::temp_dir().join(format!("wings-blank-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.html"), "the app").unwrap();
    let server = PortalLoopbackServer::start(root.clone()).unwrap();
    let addr = server.addr().unwrap();
    let mut stream = TcpStream::connect(addr).unwrap(); // wings:loopback-only
    write!(stream, "GET {BLANK_PATH} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("\r\n\r\n<!doctype html>"));
    drop(server);
    let _ = std::fs::remove_dir_all(root);

    let script =
        build_at_document_start_script(&PortalEmbedConfig::new(std::env::temp_dir())).unwrap();
    let source = format!(
        "globalThis.window = globalThis; window.location = {{ pathname: '{BLANK_PATH}' }};
         const before = [setTimeout, fetch]; {script}
         if (window.hermesDesktop || window.__wingsPortalInstalled || setTimeout !== before[0]) throw 1;
         console.log('blank ok');"
    );
    let Ok(out) = Command::new("node").arg("-e").arg(source).output() else {
        eprintln!("node is not installed; skipped");
        return;
    };
    assert!(String::from_utf8_lossy(&out.stdout).contains("blank ok"));
}

#[test]
fn a_page_skips_what_it_does_not_show_and_reads_the_rest_once() {
    let source = format!("{HARNESS}\n{LEAN_JS}\n{CHECKS}");
    let mut node = Command::new("node");
    node.arg("-e").arg(source).stdin(Stdio::null());
    let Ok(out) = node.output() else {
        eprintln!("node is not installed; skipped");
        return;
    };
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("lean ok"));
}
