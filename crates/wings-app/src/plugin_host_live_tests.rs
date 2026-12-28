//! Runs a real plugin in a real browser page behind the app's own plugin host code.
//!
//! The web view is the recording one: scripts it receives go to the page of
//! `tools/plugin_host_live.mjs`, and what that page posts comes back as web view events.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wings_webview::BrowserEvent;

use super::*;
use crate::plugin_host::send::tests::{enter, sent};

struct Page {
    child: Child,
    to: ChildStdin,
    from: Receiver<Value>,
    host: BrowserHost,
    relayed: usize,
    answers: Vec<Value>,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Page {
    fn open(plugin: &str, url: String, options: &WebViewInitOptions, host: BrowserHost) -> Self {
        let root = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/plugin_host_live.mjs"
        );
        let playwright = std::env::var("WINGS_PLAYWRIGHT").expect("WINGS_PLAYWRIGHT");
        let engine = std::env::var("WINGS_TEST_ENGINE").unwrap_or_else(|_| "chromium".into());
        let mut child = Process::new("node")
            .args([root, &playwright, plugin, &engine])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("node");
        let out = BufReader::new(child.stdout.take().expect("stdout"));
        let (tx, from) = channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                if serde_json::from_str(&line).is_ok_and(|v: Value| tx.send(v).is_err()) {
                    break;
                }
            }
        });
        let mut page = Self {
            to: child.stdin.take().expect("stdin"),
            child,
            from,
            host,
            relayed: 0,
            answers: Vec::new(),
        };
        let (scripts, handlers) = (&options.user_scripts, &options.bridge_handlers);
        page.tell(json!({ "open": { "url": url, "scripts": scripts, "handlers": handlers } }));
        page
    }

    fn tell(&mut self, line: Value) {
        writeln!(self.to, "{line}").expect("page");
    }
}

/// One turn of the relay in both directions.
fn turn(live: &mut Live, page: &mut Page) {
    let calls = live.page.calls();
    for call in &calls[page.relayed..] {
        if let Some(script) = call.strip_prefix("evaluate_script ")
            && !script.starts_with("typeof ")
        {
            page.tell(json!({ "script": script }));
        }
    }
    page.relayed = calls.len();
    if let Ok(line) = page.from.recv_timeout(Duration::from_millis(20)) {
        assert!(line.get("error").is_none(), "{line}");
        if line.get("ask").is_some() {
            page.answers.push(line["value"].clone());
        } else {
            let part = |key: &str| line[key].as_str().unwrap_or_default().to_owned();
            (page.host.on_event)(&BrowserEvent::BridgeMessage {
                handler: part("handler"),
                payload: part("raw"),
            });
        }
        live.cx.run_until_parked();
    }
}

fn until(live: &mut Live, page: &mut Page, what: &str, mut done: impl FnMut(&mut Live) -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !done(live) {
        assert!(Instant::now() < end, "timed out: {what}");
        turn(live, page);
        live.draw();
    }
}

fn ask(live: &mut Live, page: &mut Page, js: &str) -> Value {
    let before = page.answers.len();
    page.tell(json!({ "ask": 1, "js": js }));
    let end = Instant::now() + Duration::from_secs(30);
    while page.answers.len() == before {
        assert!(Instant::now() < end, "no answer: {js}");
        turn(live, page);
    }
    page.answers.pop().unwrap_or_default()
}

fn run(live: &mut Live, label: &str) {
    live.edit(|ws, window, cx| {
        let row = ws.shell.commands.iter().find(|c| c.label == label);
        let id = row.expect("palette row").id.clone();
        ws.handle_shell_action(ShellAction::RunCommand(id), window, cx);
    });
}

const GAME: &str = "document.querySelector('[data-icarus-flight]')?.dataset.mode ?? null";

/// Starts `plugins` the way the app does, with a real page behind the layer.
fn start(cx: &mut TestAppContext, plugins: &str) -> (Live, Page, RecordingOverlayLayer) {
    let mut live = live(cx);
    live.edit(|_, _, cx| super::super::stop(cx));
    let (page, layer) = start_again(&mut live, plugins);
    (live, page, layer)
}

type Slot = Rc<RefCell<Option<(RecordingWebView, WebViewInitOptions, BrowserHost)>>>;

/// Keeps hold of the view of the next document.
fn catch_next() -> (Slot, RecordingOverlayLayer) {
    let slot = Slot::default();
    let kept = Rc::clone(&slot);
    let layer = RecordingOverlayLayer::default();
    let own = layer.clone();
    VIEW.set(Some(Box::new(move |options, host| {
        let config = WebViewConfig::default();
        let backend = RecordingWebView::with_options(&config, options, host.clone());
        *kept.borrow_mut() = Some((backend.clone(), options.clone(), host));
        PluginOverlayWebView {
            layer: Box::new(own),
            backend: Box::new(backend),
        }
    })));
    (slot, layer)
}

/// Gives the document that was started a real page.
fn open_page(live: &mut Live, slot: &Slot, plugins: &str) -> Page {
    let (view, options, host) = slot.borrow_mut().take().expect("view");
    live.page = view;
    live.follow();
    let origin = live.edit(|_, _, cx| {
        let running = get(cx).and_then(|h| h.running.as_ref()).expect("running");
        running.origin.clone()
    });
    let url = format!("{origin}{}", wings_webview::embed::PLUGIN_HOST_PATH);
    Page::open(plugins, url, &options, host)
}

fn start_again(live: &mut Live, plugins: &str) -> (Page, RecordingOverlayLayer) {
    let (slot, layer) = catch_next();
    live.edit(|ws, window, cx| apply(ws, found(true), window, cx));
    (open_page(live, &slot, plugins), layer)
}

const SMALL: &str = r#"
import { CHAT_OVERLAY_AREA, COMPOSER_AREAS, KEYBINDS_AREA, PALETTE_AREA, useChatOverlay } from '@hermes/plugin-sdk'
import { createElement } from 'react'
const Draw = () => {
  useChatOverlay()
  return createElement('button', { className: 'NAME', style: { pointerEvents: 'auto' } }, 'NAME')
}
export default { id: 'NAME', name: 'NAME', register(ctx) {
  ctx.register({ id: 'draw', area: CHAT_OVERLAY_AREA, render: () => createElement(Draw) })
  ctx.register({ id: 'go', area: PALETTE_AREA, data: { label: 'NAME go', run() {} } })
  ctx.register({ id: 'key', area: KEYBINDS_AREA, data: { id: 'NAME.key', label: 'NAME', defaults: ['alt+f5'], run() {} } })
  ctx.register({ id: 'mw', area: COMPOSER_AREAS.middleware, data: { handler: d => ({ ...d, text: d.text + ' NAME' }) } })
} }
"#;

#[gpui::test]
#[ignore = "needs WINGS_PLAYWRIGHT"]
fn switching_plugins_off_takes_effect_everywhere_and_lasts(cx: &mut TestAppContext) {
    let disk = store::tests::Disk::new();
    let add = |name: &str| {
        let file = disk.plugin(name);
        std::fs::write(&file, SMALL.replace("NAME", name)).expect("plugin");
        file.to_string_lossy().into_owned()
    };
    let files = [add("one"), add("two")].join(",");
    let (mut live, mut first, _layer) = start(cx, &files);
    let page = &mut first;
    let other = live.second_window();
    let rows = |live: &mut Live| -> [Vec<String>; 2] {
        let own = |ws: &WingsWorkspace| {
            let all = ws.shell.commands.iter().map(|c| c.label.clone());
            all.filter(|label| label.ends_with(" go"))
                .collect::<Vec<_>>()
        };
        let there = other.update(&mut live.cx, |ws, _, _| own(ws));
        [live.edit(|ws, _, _| own(ws)), there.expect("window")]
    };
    let shortcuts = |live: &mut Live, id: &str| {
        live.edit(|_, _, cx| super::super::contrib::shortcuts_of(get(cx).expect("host"), id).len())
    };
    until(&mut live, page, "both running", |live| {
        live.edit(|_, _, cx| get(cx).is_some_and(|h| h.contributions.middleware == 2))
    });
    let both = vec!["one go".to_owned(), "two go".to_owned()];
    assert_eq!(rows(&mut live), [both.clone(), both]);
    assert_eq!(shortcuts(&mut live, "one"), 1);

    // The Plugins page saved a choice; this is what follows.
    let choose = |live: &mut Live, choice: Value| {
        disk.decide(choice);
        DIRS.set(Some((disk.root.clone(), disk.config.clone())));
        live.edit(|_, _, cx| crate::plugin_host::review_soon(cx));
        live.wait(crate::plugin_host::SETTLE);
    };
    let (slot, layer) = catch_next();
    choose(&mut live, json!({ "one": false }));
    until(&mut live, page, "a document without its leftovers", |_| {
        slot.borrow().is_some()
    });
    let mut second = open_page(&mut live, &slot, &files);
    let page = &mut second;
    until(&mut live, page, "one is off", |live| {
        live.edit(|_, _, cx| get(cx).is_some_and(|h| h.contributions.middleware == 1))
    });
    let left = vec!["two go".to_owned()];
    assert_eq!(rows(&mut live), [left.clone(), left]);
    assert_eq!(
        (shortcuts(&mut live, "one"), shortcuts(&mut live, "two")),
        (0, 1)
    );
    let drawn = ask(
        &mut live,
        page,
        "document.querySelectorAll('button.one').length",
    );
    assert_eq!(drawn, 0);
    enter(&mut live, "hi");
    let mut out = Vec::new();
    until(&mut live, page, "message sent", |live| {
        out.extend(sent(live));
        !out.is_empty()
    });
    assert_eq!(out[0].0, "hi two");
    let records = live.edit(|_, _, cx| get(cx).expect("host").inventory.clone());

    // The last one goes: no page, no layer, no rows, and sending asks nobody.
    choose(&mut live, json!({ "one": false, "two": false }));
    live.edit(|ws, _, cx| {
        assert!(!get(cx).is_some_and(PluginHost::is_running));
        assert!(!crate::plugin_overlay::is_attached(ws));
    });
    assert_eq!(rows(&mut live), [Vec::<String>::new(), Vec::new()]);
    assert!(
        layer.0.borrow().regions.is_empty() || Rc::strong_count(&layer.0) == 1,
        "layer dropped"
    );

    DIRS.set(None);

    // A restart reads the same choices, and what the last run learned about the files.
    let on_disk = |id: &str| {
        disk.root
            .join(id)
            .join("plugin.js")
            .to_string_lossy()
            .into_owned()
    };
    let real = |r: &store::Record| store::Record {
        file: Some(on_disk(&r.id)),
        ..r.clone()
    };
    let report = known::Report {
        records: records.iter().map(real).collect(),
        decisions: json!({ "one": false }),
        ..known::Report::default()
    };
    known::save_now(&disk.config, &report);
    let again = store::scan_in(&disk.root, &disk.config, "");
    assert!(!again.wanted(), "nothing starts after a restart");
    disk.decide(json!({ "one": false, "two": true }));
    let again = store::scan_in(&disk.root, &disk.config, "");
    assert!(
        again.wanted() && !again.decisions["one"],
        "one stays off when the page runs again"
    );
}

const PAGES: &str = r#"
import * as sdk from '@hermes/plugin-sdk'
import { createElement } from 'react'
const Page = () => {
  sdk.useQuery({ queryKey: ['NAME'], queryFn: async () => (globalThis.asked = (globalThis.asked ?? 0) + 1), refetchInterval: 100 })
  return createElement('p', null, 'All of NAME')
}
const page = { id: 'page', title: 'NAME settings', render: () => createElement(Page),
  children: [{ id: 'more', title: 'More', render: () => createElement('p', null, 'More of NAME') }] }
export default { id: 'NAME', name: 'NAME', register(ctx) {
  if ('NAME' === 'modern') ctx.registerSettingsPage(page)
  else ctx.register({ area: sdk.SETTINGS_PLUGINS_AREA ?? 'settings.plugins', id: page.id, title: page.title, render: page.render, data: { children: page.children } })
} }
"#;

#[gpui::test]
#[ignore = "needs WINGS_PLAYWRIGHT"]
fn settings_pages_open_in_full_and_close_the_document_again(cx: &mut TestAppContext) {
    use crate::plugin_host::settings::tests::{mount, went_to};
    let disk = store::tests::Disk::new();
    let add = |name: &str, code: String| {
        let file = disk.plugin(name);
        std::fs::write(&file, code).expect("plugin");
        file.to_string_lossy().into_owned()
    };
    let paths = ["modern", "older"].map(|name| add(name, PAGES.replace("NAME", name)));
    let files = paths.join(",");
    let (mut live, mut first, _layer) = start(cx, &files);
    DIRS.set(Some((disk.root.clone(), disk.config.clone())));
    let mut done = false;
    for _ in 0..2 {
        // The document waits half a minute before it says that nobody needs it.
        let end = Instant::now() + Duration::from_secs(25);
        while !done && Instant::now() < end {
            turn(&mut live, &mut first);
            done = !live.is_running();
        }
    }
    assert!(done, "nobody needs the document");
    drop(first);

    // What the settings page loads instead lists both, in the same loader.
    let listed: Vec<_> = {
        let answer = |id: &str| {
            let host_path = format!("/plugins/{id}/plugin.js");
            live.edit(|_, _, cx| store::answer(cx, &host_path)["text"].clone())
        };
        let texts = ["modern", "older"].map(answer);
        texts
            .map(|text| text.as_str().expect("code").to_owned())
            .into()
    };
    for (name, key) in [("modern", "modern%3Apage"), ("older", "older%3Apage")] {
        mount(&mut live);
        let (slot, _layer) = catch_next();
        went_to(
            &mut live,
            "/settings",
            &format!("?tab=plugins&plugin={key}"),
        );
        until_started(&slot, &mut live);
        let mut page = open_page(&mut live, &slot, &files);
        let page = &mut page;
        until(&mut live, page, "the page is open", |live| {
            live.edit(|_, _, cx| get(cx).is_some_and(|h| h.page.is_some()))
        });
        let text = "document.getElementById('wings-plugin-page')?.innerText ?? ''";
        let end = Instant::now() + Duration::from_secs(20);
        while !ask(&mut live, page, text)
            .to_string()
            .contains(&format!("All of {name}"))
        {
            assert!(Instant::now() < end, "{name} is not drawn");
        }
        let asks = "globalThis.asked ?? 0";
        while ask(&mut live, page, asks).as_u64() < Some(4) {
            assert!(Instant::now() < end, "{name} does not refresh");
        }
        ask(
            &mut live,
            page,
            "[...document.querySelectorAll('button')].find(b => b.textContent.includes('Settings')).click()",
        );
        until(
            &mut live,
            page,
            "back in the settings, and closed",
            |live| {
                live.edit(|ws, _, cx| {
                    ws.shell.active_nav == NavDestination::Settings
                        && !get(cx).is_some_and(PluginHost::is_running)
                })
            },
        );
    }
    DIRS.set(None);

    let stand_ins = ["modern", "older"].into_iter().zip(listed);
    let files: Vec<_> = stand_ins.map(|(name, code)| add(name, code)).collect();
    live.edit(|_, _, cx| {
        super::super::rest::end_sleep(cx);
        super::super::stop(cx);
    });
    let (mut page, _layer) = start_again(&mut live, &files.join(","));
    let page = &mut page;
    until(&mut live, page, "both are listed", |live| {
        live.edit(|_, _, cx| {
            let pages = &get(cx).expect("host").contributions.settings;
            pages.len() == 2
                && pages
                    .iter()
                    .all(|p| p.to_json()["children"][0]["title"] == "More")
        })
    });
}

fn until_started(slot: &Slot, live: &mut Live) {
    for _ in 0..1_500 {
        if slot.borrow().is_some() {
            return;
        }
        live.wait(Duration::from_millis(20));
    }
    panic!("no document was started");
}

#[gpui::test]
#[ignore = "needs WINGS_PLAYWRIGHT and WINGS_ICARUS_PLUGIN"]
fn icarus_flies_over_the_native_chat(cx: &mut TestAppContext) {
    let plugin = std::env::var("WINGS_ICARUS_PLUGIN").expect("WINGS_ICARUS_PLUGIN");
    let (mut live, mut page, layer) = start(cx, &plugin);
    let page = &mut page;
    let log = || layer.0.borrow().clone();

    // A message sent before the plugin registered its handler waits for it.
    enter(&mut live, "early bird");
    assert!(sent(&mut live).is_empty());
    until(&mut live, page, "plugin running", |live| {
        live.edit(|_, _, cx| get(cx).is_some_and(|h| h.contributions.middleware == 1))
    });
    let mut out = Vec::new();
    until(&mut live, page, "early message sent", |live| {
        out.extend(sent(live));
        !out.is_empty()
    });
    assert_eq!(out, [(json!("early bird"), Value::Null)]);

    // The rest happens in a second chat, since nobody answers the first one here.
    live.edit(|ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.new_tab();
            let at = g.0.selected;
            g.0.tabs[at].chat.id = "sess-2".into();
        });
        ws.sync_live_after(window, cx);
    });

    live.draw();
    run(&mut live, "Icarus: Playful mode");
    until(&mut live, page, "layer shown", |_| {
        log().visibility == OverlayVisibility::Shown
    });
    let frame = log().frame.expect("frame").size;
    page.tell(json!({ "size": [f32::from(frame.width), f32::from(frame.height)] }));
    // The page learns about the second chat a little later; click only on that chat's bird.
    let end = Instant::now() + Duration::from_secs(20);
    let (x, y) = loop {
        assert!(Instant::now() < end, "no bird in the second chat");
        turn(&mut live, page);
        live.draw();
        let Some([left, top, width, height]) = log().regions.first().copied() else {
            continue;
        };
        let (x, y) = (left + width / 2.0, top + height / 2.0);
        let hit = format!("document.elementFromPoint({x}, {y})");
        let js = format!("!!{hit}?.closest('[data-session-id=\"sess-2\"]')");
        if ask(&mut live, page, &js) == true {
            break (x, y);
        }
    };

    // The click goes where the platform would send it: into the page only on the bird.
    let now = Instant::now();
    assert!(!layer.press(1.0, 1.0, now), "the chat keeps its clicks");
    assert!(layer.press(x, y, now));
    page.tell(json!({ "click": [x, y] }));
    until(&mut live, page, "game covers the chat", |_| {
        let covers = |r: &[f32; 4]| r[2] >= f32::from(frame.width) - 1.0;
        log().regions.iter().any(covers)
    });
    until(&mut live, page, "game has the keyboard", |_| {
        log().holds_keyboard
    });
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let mode = ask(&mut live, page, GAME);
        if mode == "ready" {
            break;
        }
        assert!(
            Instant::now() < end,
            "game is {mode}, areas {:?}",
            log().regions
        );
    }
    page.tell(json!({ "key": "Space" }));
    let end = Instant::now() + Duration::from_secs(20);
    while ask(&mut live, page, GAME) != "play" {
        assert!(Instant::now() < end, "Space did not fly");
    }

    // Sending passes the plugin's handler unchanged and ends the game.
    enter(&mut live, "while playing");
    let mut out = Vec::new();
    until(&mut live, page, "message sent", |live| {
        out.extend(sent(live));
        !out.is_empty()
    });
    assert_eq!(out, [(json!("while playing"), Value::Null)]);
    let end = Instant::now() + Duration::from_secs(20);
    while !ask(&mut live, page, GAME).is_null() {
        assert!(Instant::now() < end, "the game stayed open");
    }

    // The page dies: nothing of the plugin stays behind.
    live.edit(|_, window, cx| super::super::restart(window, cx));
    live.edit(|ws, _, _| {
        assert!(!crate::plugin_overlay::is_attached(ws));
        assert!(
            ws.shell
                .commands
                .iter()
                .all(|c| !c.label.contains("Icarus"))
        );
    });
}
