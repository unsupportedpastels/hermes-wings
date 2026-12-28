use gpui::TestAppContext;
use serde_json::{Value, json};
use wings_shell::model::{NavDestination, ShellAction};
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use super::super::store::tests::Disk;
use super::super::tests::{DIRS, Live, live};
use super::super::{get, with};
use super::encode;
use crate::globals::{ProtocolClientGlobal as Pcg, WebViewHostGlobal};

/// Puts a settings page into the window, as if it was opened.
pub(in crate::plugin_host) fn mount(live: &mut Live) {
    live.edit(|ws, _, cx| {
        let host = BrowserHost::recording(Default::default(), Default::default(), None);
        let view = RecordingWebView::new(&WebViewConfig::default(), host);
        let handle = gpui::BorrowAppContext::update_global::<WebViewHostGlobal, _>(cx, |g, _| {
            let make = || Ok((Box::new(view) as _, None));
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, make)
        });
        ws.secondary.slot_handle = Some(handle.expect("surface"));
        ws.shell.select_nav(NavDestination::Settings);
    });
}

pub(in crate::plugin_host) fn went_to(live: &mut Live, path: &str, search: &str) {
    let payload = json!({ "path": path, "search": search, "view": "settings", "title": "" });
    let raw = json!({ "v": 1, "kind": "evt", "type": "guest.routeChanged", "payload": payload });
    let raw = raw.to_string();
    live.edit(|ws, window, cx| ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, window, cx));
}

fn pages(live: &mut Live) {
    let page = |plugin: &str| {
        json!({ "pluginId": plugin, "id": "page", "label": plugin, "icon": "cloud", "order": 1,
            "children": [{ "id": "a b", "title": "Below" }] })
    };
    let settings = [page("workers"), page("other")];
    live.report(json!({ "op": "contributions", "settings": settings }));
}

fn opened(live: &mut Live) -> Vec<Value> {
    let posted = live.posted("page").into_iter();
    posted.filter(|page| !page.is_null()).collect()
}

#[test]
fn addresses_are_written_as_browsers_write_them() {
    assert_eq!(encode("a-b:c d/é*_."), "a-b%3Ac+d%2F%C3%A9*_.");
}

#[gpui::test]
fn the_settings_lead_to_the_full_page_and_back(cx: &mut TestAppContext) {
    let mut live = live(cx);
    pages(&mut live);
    mount(&mut live);
    went_to(&mut live, "/settings", "?tab=plugins");
    went_to(&mut live, "/settings", "?tab=plugins&plugin=unknown");
    went_to(&mut live, "/capabilities", "?tab=plugins&plugin=workers");
    assert!(opened(&mut live).is_empty());

    went_to(&mut live, "/settings", "?tab=plugins&plugin=workers%3Apage");
    let told = json!({ "settings": "workers:page", "child": null, "back": true });
    assert_eq!(opened(&mut live), [told]);
    live.edit(|ws, _, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
        assert!(get(cx).expect("host").page.is_some());
    });

    live.report(json!({ "op": "closePage" }));
    live.edit(|ws, _, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        let route = ws.secondary.status(cx).route.expect("route");
        assert_eq!(route, "/settings?tab=plugins&plugin=workers%3Apage");
        assert!(get(cx).expect("host").page.is_none());
    });
    mount(&mut live);
    went_to(&mut live, "/settings", "?tab=plugins&plugin=workers%3Apage");
    assert_eq!(
        opened(&mut live).len(),
        1,
        "coming back does not open it again"
    );
    went_to(
        &mut live,
        "/settings",
        "?tab=plugins&plugin=workers%3Apage&ppage=a+b&again=5",
    );
    let below = json!({ "settings": "workers:page", "child": "a b", "back": true });
    assert_eq!(opened(&mut live)[1..], [below], "its button does");
}

#[gpui::test]
fn leaving_a_page_from_the_palette_leads_to_the_chats(cx: &mut TestAppContext) {
    let mut live = live(cx);
    pages(&mut live);
    let id = "plugin:settings:other:page".to_owned();
    live.edit(|ws, w, cx| ws.handle_shell_action(ShellAction::RunCommand(id), w, cx));
    assert_eq!(opened(&mut live)[0]["settings"], "other:page");
    live.report(json!({ "op": "closePage" }));
    live.edit(|ws, _, _| assert_eq!(ws.shell.active_nav, NavDestination::Chats));
}

fn record(disk: &Disk, id: &str, packaged: bool) -> Value {
    let file = disk.root.join(id).join("plugin.js");
    let package = packaged.then_some(id);
    json!({ "id": id, "name": id, "status": "loaded", "file": file, "packageName": package })
}

fn notices(live: &mut Live) -> Vec<(String, Option<String>)> {
    live.edit(|ws, _, _| {
        let own = ws.shell.toasts.iter();
        let own = own.filter(|t| t.id == "plugin-host:copied");
        own.map(|t| (t.title.clone(), t.action_command.clone()))
            .collect()
    })
}

#[gpui::test]
fn copied_plugins_are_named_once_with_a_way_to_switch_them_off(cx: &mut TestAppContext) {
    let disk = Disk::new();
    for id in ["bird", "workers", "pack", "chosen"] {
        disk.plugin(id);
    }
    let mut live = live(cx);
    DIRS.set(Some((disk.root.clone(), disk.config.clone())));
    live.edit(|_, _, cx| {
        with(cx, |h| {
            h.sent_decisions = json!({ "chosen": true, "pack": true })
        })
    });
    let mut records = vec![
        record(&disk, "bird", false),
        record(&disk, "workers", false),
        record(&disk, "pack", true),
        record(&disk, "chosen", false),
    ];
    let mut off = record(&disk, "off", false);
    off["status"] = json!("disabled");
    records.push(off);
    live.report(json!({ "op": "inventory", "records": records }));
    let shown = notices(&mut live);
    assert_eq!(
        shown,
        [(
            "Running plugins: bird, workers".to_owned(),
            Some("plugin:manage".to_owned())
        )]
    );
    live.edit(|ws, w, cx| {
        let open = ShellAction::RunCommand("plugin:manage".into());
        ws.handle_shell_action(open, w, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
        ws.shell.toasts.clear();
    });
    live.report(json!({ "op": "inventory", "records": [] }));
    live.report(json!({ "op": "inventory", "records": records }));
    assert!(notices(&mut live).is_empty(), "once");

    // After a restart only a newly copied one is news.
    let found = super::super::store::scan_in(&disk.root, &disk.config, "");
    assert!(found.noticed.contains("bird") && found.noticed.contains("workers"));
    disk.plugin("late");
    live.edit(|_, _, cx| with(cx, |h| h.noticed = found.noticed.clone()));
    records.push(record(&disk, "late", false));
    live.report(json!({ "op": "inventory", "records": records }));
    DIRS.set(None);
    assert_eq!(notices(&mut live)[0].0, "Running plugins: late");
}

/// The notice waits for a permission, an approval and a password, and steps aside for them.
#[gpui::test]
fn the_notice_about_copied_plugins_never_joins_a_question(cx: &mut TestAppContext) {
    use wings_protocol::api::Event;
    let disk = Disk::new();
    disk.plugin("bird");
    let mut live = live(cx);
    DIRS.set(Some((disk.root.clone(), disk.config.clone())));
    let approval = |live: &mut Live, open: bool| {
        live.edit(|ws, _, cx| {
            gpui::BorrowAppContext::update_global::<Pcg, _>(cx, |g, _| {
                let chat = &mut g.0.tabs[0].chat;
                if open {
                    let data = json!({ "command": "ls", "choices": ["once", "deny"] });
                    chat.ask(json!("p0"), None, true, data);
                } else {
                    chat.questions.clear();
                }
            });
            ws.project_client_now(cx);
            cx.notify();
        });
    };
    let sudo = |live: &mut Live, open: bool| {
        let event = if open {
            Event::Request {
                id: json!("sudo-1"),
                method: "sudo".into(),
                params: json!({ "session_id": "sess-1", "command": "true" }),
            }
        } else {
            Event::Notification {
                method: "event".into(),
                params: json!({ "type": "request.cancel", "session_id": "sess-1",
                    "payload": { "id": "sudo-1", "method": "sudo", "reason": "timeout" } }),
            }
        };
        live.edit(|ws, window, cx| {
            gpui::BorrowAppContext::update_global::<Pcg, _>(cx, |g, _| g.0.event(event));
            ws.project_client_now(cx);
            window.refresh();
            cx.notify();
        });
    };
    approval(&mut live, true);
    live.edit(|ws, _, _| assert!(crate::approval_glue::is_asking(ws), "a card"));
    live.report(json!({ "op": "inventory", "records": [record(&disk, "bird", false)] }));
    assert!(notices(&mut live).is_empty(), "beside an approval");
    approval(&mut live, false);
    assert_eq!(notices(&mut live).len(), 1, "after the answer");
    sudo(&mut live, true);
    live.edit(|ws, _, _| assert!(ws.live.secret_prompts.is_open(), "a password"));
    assert!(notices(&mut live).is_empty(), "beside a password");
    sudo(&mut live, false);
    live.edit(|ws, _, _| assert!(!ws.live.secret_prompts.is_open()));
    assert_eq!(notices(&mut live).len(), 1, "after the password");
    live.edit(|ws, _, cx| {
        ws.shell.toasts.clear();
        cx.notify();
    });
    assert!(notices(&mut live).is_empty(), "dismissed for good");
    DIRS.set(None);
}
