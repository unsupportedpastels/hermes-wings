//! A start with a saved sidebar: what is on screen, what it may do, and what it costs.

use super::*;
use crate::saved_sidebar::restore_with;
use wings_composer::model::ComposerAction;
use wings_sidebar::model::SidebarAction as Sa;

const LIST: &str = "/api/sessions";

struct Folder(std::path::PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("wings-start-{}-{n}", std::process::id());
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn client<R>(
    vcx: &mut VisualTestContext,
    f: impl FnOnce(&mut wings_protocol::core::Client) -> R,
) -> R {
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)))
}

/// Uses Wings once, so that it has something to show at the next start.
fn used(r: &mut Rig, vcx: &mut VisualTestContext, folder: &Folder) {
    let rows = json!({"sessions": [list_row("s1", "One", false), list_row("s2", "Two", false)]});
    r.stub.route(LIST, 200, &rows, Some("\"a\""), false);
    r.load_meta(vcx);
    client(vcx, |c| {
        c.keep_chats_in(folder.0.clone());
        c.list(false);
    });
    for (id, method, params) in drain_rpcs(&mut r.rx) {
        let result = match method.as_str() {
            "session.list" if params["scope"] == "stored" => rows.clone(),
            "session.list" => json!({"sessions": []}),
            _ => continue,
        };
        client(vcx, |c| {
            c.event(Event::Result {
                id,
                result: Ok(result),
            })
        });
    }
    sync(r, vcx);
    vcx.executor().advance_clock(Duration::from_secs(6));
    vcx.run_until_parked();
    let files = || walk(&folder.0);
    wait_until(vcx, |_| files().iter().any(|f| f.ends_with(".list")));
}

fn walk(dir: &std::path::Path) -> Vec<String> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
    all.flat_map(|e| match e.path() {
        p if p.is_dir() => walk(&p),
        p => vec![p.to_string_lossy().into_owned()],
    })
    .collect()
}

fn sync(r: &Rig, vcx: &mut VisualTestContext) {
    r.win
        .update(vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    vcx.run_until_parked();
}

/// Closes and starts Wings again; the connection is still being made.
fn start(r: &mut Rig, vcx: &mut VisualTestContext, folder: &Folder, early: bool) {
    client(vcx, wings_protocol::core::Client::disconnect);
    sync(r, vcx);
    let (conn, http) = (r.conn.clone(), r.http.clone());
    drain_rpcs(&mut r.rx);
    client(vcx, |c| {
        c.keep_chats_in(folder.0.clone());
        c.connect(conn);
    });
    r.win
        .update(vcx, |ws, w, cx| {
            restore_with(ws, early.then_some(http), w, cx);
            ws.sync_from_client(w, cx);
        })
        .unwrap();
    vcx.run_until_parked();
}

fn connect(r: &mut Rig, vcx: &mut VisualTestContext) -> Vec<(u64, String, Value)> {
    client(vcx, |c| {
        c.event(Event::Connecting("d".into()));
        c.event(Event::Connected);
    });
    r.win
        .update(vcx, |ws, w, cx| {
            // A sync has no HTTP client in tests, so the comparison is held back until after it.
            cx.update_global::<Pcg, _>(|g, _| g.0.early_check_started());
            ws.sync_from_client(w, cx);
            if cx.update_global::<Pcg, _>(|g, _| g.0.early_check_done(false)) {
                crate::live_client::sync::rest::check_list(ws, Some(&r.http), w, cx);
            }
        })
        .unwrap();
    vcx.run_until_parked();
    drain_rpcs(&mut r.rx)
}

fn act(r: &Rig, vcx: &mut VisualTestContext, action: Sa) {
    r.win
        .update(vcx, |ws, w, cx| ws.handle_sidebar_action(action, w, cx))
        .unwrap();
    vcx.run_until_parked();
}

fn titles(vcx: &mut VisualTestContext) -> Vec<String> {
    client(vcx, |c| {
        c.sessions.iter().map(|s| s.title.clone()).collect()
    })
}

#[gpui::test]
fn a_start_shows_the_chats_but_nothing_can_happen_to_them_yet(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (mut r, mut vcx) = rig(cx);
    used(&mut r, &mut vcx, &folder);
    start(&mut r, &mut vcx, &folder, false);
    assert_eq!(titles(&mut vcx), ["One", "Two"]);

    for action in [
        Sa::DeleteSession("s1".into()),
        Sa::RenameSession("s1".into()),
        Sa::TogglePin("s1".into()),
        Sa::ArchiveSession("s1".into()),
    ] {
        act(&r, &mut vcx, action);
    }
    r.win
        .read_with(&vcx, |ws, _| {
            assert!(ws.delete.is_none() && ws.rename.is_none())
        })
        .unwrap();
    // The last click counts, and opens the chat once the gateway has it.
    act(&r, &mut vcx, Sa::SelectSession("s1".into()));
    act(&r, &mut vcx, Sa::SelectSession("s2".into()));
    assert!(drain_rpcs(&mut r.rx).is_empty());

    let sent = connect(&mut r, &mut vcx);
    let lists = sent.iter().filter(|(_, m, _)| m == "session.list");
    let scopes: Vec<_> = lists.map(|(_, _, p)| p["scope"].clone()).collect();
    assert_eq!(scopes, ["live"], "only who is working");
    wait_until(&mut vcx, |vcx| !client(vcx, |c| c.list_unconfirmed()));
    sync(&r, &mut vcx);
    // The comparison may have been through before `connect` returned.
    let opened: Vec<_> = (sent.into_iter())
        .chain(drain_rpcs(&mut r.rx))
        .filter(|(_, m, _)| m == "session.resume")
        .map(|(_, _, p)| p["session_id"].clone())
        .collect();
    assert_eq!(opened, ["s2"]);
    act(&r, &mut vcx, Sa::DeleteSession("s1".into()));
    r.win
        .read_with(&vcx, |ws, _| assert!(ws.delete.is_some()))
        .unwrap();
}

#[gpui::test]
fn a_chat_opens_before_the_agents_are_known_to_be_there(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (mut r, mut vcx) = rig(cx);
    used(&mut r, &mut vcx, &folder);
    client(&mut vcx, |c| c.refresh_agents());
    let row = |name: &str| json!({"name": name, "canonical_session": null, "last_session": null});
    let agents = json!({"profiles": [row("default"), row("lab")]});
    for (id, method, _) in drain_rpcs(&mut r.rx) {
        if method == "profiles.list" {
            let result = Ok(agents.clone());
            client(&mut vcx, |c| c.event(Event::Result { id, result }));
        }
    }
    let counts = |r: &Rig, vcx: &mut VisualTestContext, new| {
        r.win
            .update(vcx, |ws, _, _| {
                std::mem::replace(&mut ws.live.cached_profile_usage, new)
            })
            .unwrap()
    };
    let known = std::collections::HashMap::from([("lab".to_owned(), 380)]);
    counts(&r, &mut vcx, known.clone());
    sync(&r, &mut vcx);
    vcx.executor().advance_clock(Duration::from_secs(6));
    let kept = |f: &String| std::fs::read_to_string(f).is_ok_and(|t| t.contains("\"lab\""));
    wait_until(&mut vcx, |_| walk(&folder.0).iter().any(kept));

    counts(&r, &mut vcx, Default::default());
    start(&mut r, &mut vcx, &folder, false);
    // Without them "No chats yet" would stand under an agent that has many.
    assert_eq!(counts(&r, &mut vcx, known.clone()), known);
    connect(&mut r, &mut vcx);
    wait_until(&mut vcx, |vcx| !client(vcx, |c| c.chats_unconfirmed()));
    assert!(client(&mut vcx, |c| c.list_unconfirmed()), "the agents");
    drain_rpcs(&mut r.rx);
    act(&r, &mut vcx, Sa::SelectAgent("lab".into()));
    assert_eq!(client(&mut vcx, |c| c.profile().to_owned()), "default");
    act(&r, &mut vcx, Sa::SelectSession("s1".into()));
    let sent = drain_rpcs(&mut r.rx);
    assert!(sent.iter().any(|(_, m, _)| m == "session.resume"));
}

#[gpui::test]
fn the_comparison_runs_while_connecting_and_costs_no_second_list(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (mut r, mut vcx) = rig(cx);
    used(&mut r, &mut vcx, &folder);
    let before = r.stub.hits(LIST).len();
    start(&mut r, &mut vcx, &folder, true);
    wait_until(&mut vcx, |_| r.stub.hits(LIST).len() > before);
    std::thread::sleep(Duration::from_millis(50));
    vcx.run_until_parked();
    assert!(client(&mut vcx, |c| c.list_unconfirmed()));
    let sent = connect(&mut r, &mut vcx);
    let whole = |(_, m, p): &&(u64, String, Value)| m == "session.list" && p["scope"] == "stored";
    assert_eq!(sent.iter().filter(whole).count(), 0);
    wait_until(&mut vcx, |vcx| !client(vcx, |c| c.list_unconfirmed()));
    assert_eq!(r.stub.hits(LIST).last(), Some(&304));

    // Something changed meanwhile: the list is asked for with the connection, not after it.
    let rows = json!({"sessions": [list_row("s3", "Three", false)]});
    r.stub.route(LIST, 200, &rows, Some("\"b\""), false);
    let before = r.stub.hits(LIST).len();
    start(&mut r, &mut vcx, &folder, true);
    wait_until(&mut vcx, |_| r.stub.hits(LIST).len() > before);
    std::thread::sleep(Duration::from_millis(50));
    vcx.run_until_parked();
    let sent = connect(&mut r, &mut vcx);
    assert_eq!(sent.iter().filter(whole).count(), 1);
}

#[gpui::test]
fn enter_while_connecting_sends_once_when_connected(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (mut r, mut vcx) = rig(cx);
    used(&mut r, &mut vcx, &folder);
    let send = |r: &Rig, vcx: &mut VisualTestContext, text: &str| {
        r.win
            .update(vcx, |ws, w, cx| {
                ws.composer_input
                    .update(cx, |i, cx| i.set_text(text.to_owned(), cx));
                ws.workspace.composer.text = text.to_owned();
                ws.handle_composer_action_in(ComposerAction::Submit, w, cx);
            })
            .unwrap();
        vcx.run_until_parked();
    };
    let text = |r: &Rig, vcx: &VisualTestContext| {
        let read = |ws: &WingsWorkspace, _: &gpui::App| ws.workspace.composer.text.clone();
        r.win.read_with(vcx, read).unwrap()
    };
    start(&mut r, &mut vcx, &folder, false);
    send(&r, &mut vcx, "hello");
    send(&r, &mut vcx, "hello");
    assert_eq!(text(&r, &vcx), "hello", "it stays in sight");
    assert!(drain_rpcs(&mut r.rx).is_empty());
    let mut sent = connect(&mut r, &mut vcx);
    for _ in 0..3 {
        sync(&r, &mut vcx);
        sent.extend(drain_rpcs(&mut r.rx));
    }
    let creates =
        |all: &[(u64, String, Value)]| all.iter().filter(|(_, m, _)| m == "session.create").count();
    assert_eq!(creates(&sent), 1, "{sent:?}");
    assert_eq!(text(&r, &vcx), "");

    // Still held when the socket comes online before the saved chat page is confirmed.
    start(&mut r, &mut vcx, &folder, false);
    client(&mut vcx, |c| {
        c.tabs[0].history.set_unconfirmed_for_test(true);
    });
    send(&r, &mut vcx, "wait for confirm");
    let mut sent = connect(&mut r, &mut vcx);
    sync(&r, &mut vcx);
    sent.extend(drain_rpcs(&mut r.rx));
    assert_eq!(creates(&sent), 0, "held until page is confirmed: {sent:?}");
    assert_eq!(text(&r, &vcx), "wait for confirm");
    client(&mut vcx, |c| {
        c.tabs[0].history.set_unconfirmed_for_test(false);
    });
    sync(&r, &mut vcx);
    sent.extend(drain_rpcs(&mut r.rx));
    assert_eq!(creates(&sent), 1, "{sent:?}");
    assert_eq!(text(&r, &vcx), "");

    // Changed after Enter: the user has not finished, so it stays.
    start(&mut r, &mut vcx, &folder, false);
    send(&r, &mut vcx, "hello");
    r.win
        .update(&mut vcx, |ws, _, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("hello and".to_owned(), cx));
            ws.workspace.composer.text = "hello and".into();
        })
        .unwrap();
    let mut sent = connect(&mut r, &mut vcx);
    sync(&r, &mut vcx);
    sent.extend(drain_rpcs(&mut r.rx));
    assert_eq!(creates(&sent), 0);
    assert_eq!(text(&r, &vcx), "hello and");
}

#[gpui::test]
fn composer_is_focused_and_editable_as_soon_as_window_opens_while_connecting(
    cx: &mut TestAppContext,
) {
    use crate::workspace::ConnectionMode;
    use gpui::{EntityInputHandler, Focusable};

    install_test_guards();
    let (h, _rx, _etx, _wake) = synth_runtime();
    let opts = RuntimeOptions {
        gateway_url: Some("http://127.0.0.1:1".into()),
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        assert!(ws.workspace.composer.focused);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        assert!(ws.workspace.composer.send_disabled);
        ws.composer_input.update(cx, |input, cx| {
            EntityInputHandler::replace_text_in_range(input, None, "early draft", w, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    win.read_with(cx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "early draft");
        assert_eq!(ws.workspace.composer.text, "early draft");
    })
    .unwrap();
}

#[gpui::test]
fn repeated_syncs_do_not_rewrite_the_saved_list(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (mut r, mut vcx) = rig(cx);
    used(&mut r, &mut vcx, &folder);
    let list_file = walk(&folder.0)
        .into_iter()
        .find(|f| f.ends_with(".list"))
        .expect("saved list file");
    #[cfg(unix)]
    let before_ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&list_file).expect("stat before").ino()
    };
    for _ in 0..5 {
        sync(&r, &mut vcx);
        vcx.executor().advance_clock(Duration::from_secs(6));
        vcx.run_until_parked();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after_ino = std::fs::metadata(&list_file).expect("stat after").ino();
        assert_eq!(after_ino, before_ino, "saved list rewritten on repeat sync");
    }
}
