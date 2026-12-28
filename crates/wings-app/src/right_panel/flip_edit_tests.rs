//! Queue editing and character input across dock and focus changes.
use super::*;
use crate::globals::ProtocolClientGlobal as Client;
use gpui::BorrowAppContext;
use wings_protocol::core::queue::{BusyInputMode, QueuedPrompt};

// Only setup and explicit chat switches hydrate state. Never discard an intent
// (or a duplicate read) when clearing that traffic from the recording channel.
fn hydration(rx: &mut Rx, allowed: &[&str]) {
    let mut reads = std::collections::HashSet::new();
    while let Ok(cmd) = rx.try_recv() {
        let wings_protocol::api::Command::Rpc { method, params, .. } = cmd else {
            panic!("unexpected command");
        };
        assert!(allowed.contains(&method.as_str()), "{method}");
        assert!(reads.insert((method, params)));
    }
}

fn title(v: &mut View, width: f32) {
    let tab = rect(v, "portal-tab-s1");
    let strip = rect(v, "portal-tab-strip");
    let mark = rect(v, "portal-chat-tab-mark-spinner");
    let add = rect(v, "shell-new-tab-btn");
    assert_eq!(tab.left(), strip.left());
    assert_eq!(tab.size.width, px(width));
    assert_eq!(mark.left(), tab.left() + px(24.));
    assert_eq!(add.left(), tab.right() + px(4.));
    assert!(add.right() <= strip.right());
}

fn draft(win: WindowHandle<Ws>, v: &mut View, text: &str, row: &str, editing: bool) {
    win.update(v, |ws, w, cx| {
        let c = &cx.global::<Client>().0;
        let tab = &c.tabs[c.selected];
        assert_eq!(tab.chat.id, "s1");
        assert_eq!(tab.draft, text);
        assert_eq!(ws.workspace.composer.text, text);
        assert_eq!(ws.composer_input.read(cx).text(), text);
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        let q = &tab.queue;
        assert_eq!(q.entries.len(), 1);
        assert_eq!(q.entries[0].id, "q1");
        assert_eq!(q.entries[0].text, row);
        assert_eq!(q.editing_id(), editing.then_some("q1"));
        assert_eq!(
            q.editing.as_ref().map(|e| e.prior_draft.as_str()),
            editing.then_some("normal")
        );
        assert_eq!(
            ws.workspace.composer.queue_ui.editing_id.as_deref(),
            q.editing_id()
        );
    })
    .unwrap();
}

#[gpui::test]
fn queued_edit_survives_a_moving_shrinking_workspace(cx: &mut TestAppContext) {
    let (win, mut v, mut rx) = mounted(cx, false);
    let other = win
        .update(&mut v, |ws, w, cx| {
            let other = cx.update_global::<Client, _>(|g, _| {
                let c = &mut g.0;
                c.hydrate_session_control(c.tabs[1].view_id);
                let mut other = c.tabs.pop().unwrap();
                other.draft = "second".into();
                let tab = &mut c.tabs[0];
                tab.chat.title =
                    "A long title that would push the working mark off the left edge".into();
                tab.chat.busy = true;
                tab.chat.generation = 4;
                tab.busy_input_mode = Some(BusyInputMode::Queue);
                tab.queue.entries.push(QueuedPrompt {
                    id: "q1".into(),
                    text: "queued".into(),
                    ..Default::default()
                });
                other
            });
            ws.project_client_now(cx);
            ws.shell.rail_collapsed = false;
            ws.shell.set_sidebar_width(340.);
            ws.shell.set_overview_width(380.);
            ws.focus_composer(w, cx);
            cx.notify();
            other
        })
        .unwrap();
    v.simulate_resize(size(px(1200.), px(900.)));
    v.run_until_parked();
    hydration(&mut rx, &["session.control.read"]);
    v.simulate_input("normal");
    let edit = |v: &mut View| {
        win.update(v, |ws, w, cx| {
            crate::queue_glue::edit_queued_message(ws, "q1", cx);
            ws.focus_composer(w, cx);
        })
        .unwrap();
        v.run_until_parked();
    };
    edit(&mut v);
    hydration(&mut rx, &["shared_metrics.status"]);
    win.update(&mut v, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "仮", None, w, cx);
        });
    })
    .unwrap();
    press(&mut v, FLIP);
    win.update(&mut v, |ws, w, cx| {
        assert!(!ws.shell.panes_flipped);
        ws.composer_input.update(cx, |i, cx| {
            assert!(i.marked_range().is_some());
            i.replace_text_in_range(None, "!", w, cx);
        });
    })
    .unwrap();
    v.run_until_parked();
    title(&mut v, 128.);
    assert_eq!(rect(&mut v, OVERVIEW).left(), px(813.));
    press(&mut v, FLIP);
    assert_eq!(rect(&mut v, OVERVIEW).left(), px(201.));
    title(&mut v, 128.);
    draft(win, &mut v, "queued!", "queued", true);
    v.simulate_resize(size(px(560.), px(820.)));
    v.run_until_parked();
    title(&mut v, 176.);
    press(&mut v, FLIP);
    title(&mut v, 176.);
    draft(win, &mut v, "queued!", "queued", true);
    v.simulate_resize(size(px(1200.), px(900.)));
    v.run_until_parked();
    assert_eq!(rect(&mut v, OVERVIEW).left(), px(813.));
    win.update(&mut v, |ws, w, cx| reveal(ws, Tool::Files, w, cx))
        .unwrap();
    v.run_until_parked();
    press(&mut v, FLIP);
    drag(&mut v, TOOL, 16.);
    assert_eq!(rect(&mut v, TOOLS).size.width, px(396.));
    title(&mut v, 112.);
    draft(win, &mut v, "queued!", "queued", true);
    assert!(rx.is_empty());
    win.update(&mut v, |ws, _, cx| {
        cx.global_mut::<Client>().0.tabs.push(other);
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    // Both tab centers must be visible before clicking the newly opened chat.
    v.simulate_resize(size(px(1600.), px(900.)));
    v.run_until_parked();
    assert!(rx.is_empty());
    click(&mut v, "portal-tab-s2");
    hydration(
        &mut rx,
        &[
            "session.context_breakdown",
            "subagent.roster",
            "subagent.list",
            "process.list",
            "projects.tree",
            "inbox.list",
        ],
    );
    win.read_with(&v, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "second")
    })
    .unwrap();
    click(&mut v, "portal-tab-s1");
    hydration(&mut rx, &["subagent.list", "process.list"]);
    draft(win, &mut v, "queued!", "queued", true);
    click(&mut v, "composer-queue-edit-save");
    draft(win, &mut v, "normal", "queued!", false);
    edit(&mut v);
    v.simulate_input("?");
    press(&mut v, FLIP);
    draft(win, &mut v, "queued!?", "queued!", true);
    click(&mut v, "composer-queue-edit-cancel");
    draft(win, &mut v, "normal", "queued!", false);
    assert!(rx.is_empty());
}

#[gpui::test]
fn a_terminal_flip_remap_does_not_claim_altgr_text(cx: &mut TestAppContext) {
    use super::super::test_gateway::{Dir, Gateway, open_window, settle, wait};
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut v) = open_window(cx, &gateway, &dir.str());
    v.simulate_resize(size(px(1600.), px(900.)));
    win.update(&mut v, |ws, w, cx| open(ws, Tool::Terminal, w, cx))
        .unwrap();
    wait_terminal_open(&win, &mut v);
    settle(&win, &mut v);
    gateway.forget();
    cx.update(|cx| set_stored(Some(r#"{"view.flipPanes":["ctrl+alt+u"]}"#), cx));
    let mut key = gpui::Keystroke::parse("ctrl-alt-u").unwrap();
    key.key_char = Some("ü".into());
    v.dispatch_keystroke(win.into(), key);
    v.run_until_parked();
    assert!(rect(&mut v, TOOLS).left() > rect(&mut v, CHAT).left());
    press(&mut v, "ctrl-alt-u");
    assert!(rect(&mut v, TOOLS).left() < rect(&mut v, CHAT).left());
    v.simulate_input("x");
    wait(&win, &mut v, "terminal input", |_| {
        gateway.host().typed().ends_with(b"x")
    });
    assert_eq!(gateway.host().typed(), "üx".as_bytes());
    settle(&win, &mut v);
    assert!(gateway.all().is_empty());
}
