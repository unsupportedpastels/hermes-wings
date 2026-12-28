use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Focusable, VisualTestContext};
use std::io::Write;
use std::process::{Command, Stdio};

fn run_page(script: &str, checks: &str) -> String {
    let mut node = Command::new("node")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = node.stdin.take().unwrap();
    writeln!(input, r#"
const assert = require('node:assert/strict');
global.window = new EventTarget();
global.document = new EventTarget();
document.querySelector = () => null;
window.location = {{hash: '#/settings'}};
const posts = [];
window.webkit = {{ messageHandlers: {{ wingsBridge: {{ postMessage: raw => posts.push(JSON.parse(raw)) }} }} }};
{script}
{checks}
"#).unwrap();
    drop(input);
    let out = node.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[gpui::test]
fn settings_shortcut_hands_escape_to_page_not_retired_composer(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
    });
    let win = cx.add_window(|_, cx| {
        let mut chat = LoadedWorkspace::empty(Some("fixture".into()));
        chat.create_new_chat(None);
        WingsWorkspace::from_loaded(chat, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        ws.workspace.composer.busy = true;
    })
    .unwrap();
    vcx.simulate_keystrokes("secondary-,");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.active_nav).unwrap(),
        NavDestination::Settings
    );
    // No native view in the fixture: an ordinary press must still reach the workspace.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.active_nav).unwrap(),
        NavDestination::Chats
    );
    vcx.simulate_keystrokes("secondary-,");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        let script = &ws.secondary.last_init_options().unwrap().user_scripts[0];
        let msg = run_page(script, r#"
function escape(prevented, flags = {}) {
  const ev = Object.assign(new Event('keydown', {cancelable:true}), {key:'Escape'}, flags);
  if (prevented) ev.preventDefault();
  window.dispatchEvent(ev);
}
escape(true);
escape(false, {repeat:true});
escape(false, {isComposing:true});
assert(!posts.some(p => p.type === 'guest.escapeUnhandled'));
escape(false);
const leaves = posts.filter(p => p.type === 'guest.escapeUnhandled');
assert.equal(leaves.length, 1);
console.log(JSON.stringify(leaves[0]));
const field = {tagName:'INPUT', type:'text', isConnected:true, closest:()=>null, value:'draft'};
const edit = new Event('input');
Object.defineProperty(edit, 'target', {value:field});
document.dispatchEvent(edit);
assert.equal(window.__wingsHoldsWork(), 'text');
escape(false);
assert.equal(posts.filter(p => p.type === 'guest.escapeUnhandled').length, 1, 'leave while editing');
"#);
        assert_eq!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &msg, w, cx), Some(PortalBridgeFromWeb::Escape {}));
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert!(ws.workspace.composer.busy);
    }).unwrap();
}
