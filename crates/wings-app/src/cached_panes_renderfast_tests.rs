//! Reaction work in real window renders, separate from pane-cache hits.
use super::*;
use wings_protocol::api::Command;

fn reactions(before: work::Work, n: usize, action: &str) -> [u64; 3] {
    let after = work::so_far();
    let windows = after.window_builds - before.window_builds;
    let projected = after.rows_projected - before.rows_projected;
    let counts = [
        after.reaction_rows_hashed - before.reaction_rows_hashed,
        after.reaction_candidates - before.reaction_candidates,
        after.reaction_setters - before.reaction_setters,
    ];
    eprintln!(
        "{action} n={n} windows={windows} projected={projected} hash/candidates/set={counts:?}"
    );
    assert!(windows > 0);
    counts
}

/// The picker still tracks the switch and never takes over an active text selection.
#[gpui::test]
fn prompt_picker_after_a_clean_render(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let (win, mut vcx, mut rx) = open_with_rx(cx, true);
    let picker = "aui_msg-reaction-picker";
    let right_click = |vcx: &mut VisualTestContext, selected: bool| {
        let pos = vcx
            .debug_bounds("transcript-user-message")
            .unwrap()
            .center();
        vcx.simulate_mouse_move(pos, None, Modifiers::none());
        vcx.run_until_parked();
        vcx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
        vcx.run_until_parked();
        win.update(vcx, |ws, w, cx| {
            let t = &ws.workspace.transcript;
            assert_eq!(t.selection.has_selection(), selected);
            assert_eq!(
                wings_transcript::has_open_reaction_picker(w, cx),
                !selected,
                "pointer={pos:?} scroll={:?} menu={:?}",
                ws.transcript_scroll.bounds(),
                t.selection.debug_context_menu()
            );
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
    };
    win.update(&mut vcx, |ws, w, cx| {
        // Target the normal flow bubble, not the sticky copy above it.
        ws.workspace.transcript.prompt_ui.unpinned = true;
        ws.workspace.transcript.refresh_facts();
        ws.shell.sidebar_open = false;
        ws.shell.overview_open = false;
        w.focus(&ws.focus.clone(), cx);
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.rows[0].durable_id = Some(42);
        c.reactions.enabled = true;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.transcript.messages[0].reactions.enabled);
    })
    .unwrap();
    right_click(&mut vcx, false);
    assert!(vcx.debug_bounds(picker).is_some());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(picker).is_none());
    win.update(&mut vcx, |ws, _, cx| {
        let t = &ws.workspace.transcript;
        assert!(t.selection.select_all(&t.messages));
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    right_click(&mut vcx, true);
    assert!(vcx.debug_bounds(picker).is_none());
    while let Ok(cmd) = rx.try_recv() {
        assert!(!matches!(cmd, Command::Rpc { method, .. } if method == "message.react"));
    }
}

#[gpui::test]
fn untouched_reactions_stay_out_of_typing_and_streaming(cx: &mut TestAppContext) {
    let _clock = crate::live_project::reuse::pin_epoch_s(1_700_000_000);
    let (win, mut vcx, mut rx) = open_with_rx(cx, false);
    let mut work_done = Vec::new();
    for n in [30, 500, 5_000] {
        win.update(&mut vcx, |ws, _, cx| {
            let chat = &mut cx.global_mut::<Pcg>().0.tabs[0].chat;
            while chat.rows.len() < n {
                let i = chat.rows.len();
                let role = if i % 2 == 0 { "assistant" } else { "user" };
                chat.push(role, format!("Saved {i}"));
            }
            for (i, row) in chat.rows.iter_mut().enumerate() {
                row.durable_id = Some(i as u64 + 1_000_000);
            }
            ws.project_client_now(cx);
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
        let before = work::so_far();
        type_text(win, &mut vcx, "x");
        work_done.push(reactions(before, n, "type"));
        win.read_with(&vcx, |ws, cx| {
            assert!(ws.composer_input.read(cx).text().ends_with('x'));
            assert_eq!(ws.workspace.transcript.messages.len(), n);
        })
        .unwrap();
        receive(win, &mut vcx, "message.start", json!({}));
        stream(win, &mut vcx, "Writing");
        let before = work::so_far();
        stream(win, &mut vcx, " more");
        work_done.push(reactions(before, n, "delta"));
        assert_eq!(work::so_far().rows_projected - before.rows_projected, 1);
        win.read_with(&vcx, |ws, _| {
            let messages = &ws.workspace.transcript.messages;
            assert_eq!(messages.last().unwrap().content, "Writing more");
            assert!(messages.iter().all(|m| m.reactions == Default::default()));
        })
        .unwrap();
        receive(
            win,
            &mut vcx,
            "message.complete",
            json!({"status":"completed"}),
        );
    }
    let before = work::so_far();
    receive(
        win,
        &mut vcx,
        "message.reaction",
        json!({
            "row_id": 1_000_000, "role": "user", "reactions": [{"emoji":"👍", "author":"agent"}],
        }),
    );
    assert!(reactions(before, 5_000, "push").iter().all(|&n| n > 0));
    win.read_with(&vcx, |ws, _| {
        let r = &ws.workspace.transcript.messages[0].reactions;
        assert!(!r.enabled);
        assert_eq!(r.chips[0].emoji, "👍");
    })
    .unwrap();
    while let Ok(cmd) = rx.try_recv() {
        assert!(!matches!(cmd, Command::Rpc { method, .. } if method == "message.react"));
    }
    assert_eq!(work_done, [[0; 3]; 6]);
}

/// Both windows keep the same chat and row numbers, but not the same database.
#[gpui::test]
fn pinned_reactions_follow_the_displayed_machine(cx: &mut TestAppContext) {
    use crate::workspace::draft_store::displayed_view_id;
    use wings_protocol::{api::Connection, remote_owner};
    let _clock = crate::live_project::reuse::pin_epoch_s(1_700_000_000);
    let (home, mut vcx, mut wire) = open_with_rx(cx, true);
    let stored = |emoji: &str| {
        json!({"messages":[{"row_id":43,"display_metadata":{
            "reactions":[{"author":"agent","emoji":emoji}]
        }}]})
    };
    let home_view = home
        .update(&mut vcx, |ws, _, cx| {
            ws.live.multi_window_pinned = true;
            let c = &mut cx.global_mut::<Pcg>().0;
            c.tabs[0].chat.rows[0].durable_id = Some(42);
            c.tabs[0].chat.rows[1].durable_id = Some(43);
            let view = c.tabs[0].view_id;
            c.reactions.extend(c.history_reactions(view, &stored("👍")));
            cx.notify();
            view
        })
        .unwrap();
    let check = |vcx: &mut VisualTestContext, win: Win, view, text: &str, emoji: &str, enabled| {
        vcx.run_until_parked();
        win.read_with(vcx, |ws, _| {
            assert_eq!(displayed_view_id(ws), Some(view));
            let m = &ws.workspace.transcript.messages[1];
            assert_eq!(m.content, text);
            assert_eq!(m.reactions.enabled, enabled);
            assert_eq!(m.reactions.chips.len(), 1, "expected {emoji} on {text}");
            assert_eq!(m.reactions.chips[0].emoji, emoji);
        })
        .unwrap();
        assert!(vcx.debug_bounds("aui_msg-reactions").is_some());
    };
    check(&mut vcx, home, home_view, "Hi there", "👍", false);
    let far = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut other = VisualTestContext::from_window(far.into(), cx);
    far.update(&mut other, |ws, w, cx| {
        let key = remote_owner::encode("reactions-peer", "default");
        remote_owner::register(
            &key,
            &Connection {
                url: "https://peer.example.test".into(),
                ..Default::default()
            },
        );
        crate::remote_tabs::open(
            ws,
            &key,
            "s-1".into(),
            crate::remote_tabs::Place::Tab,
            w,
            cx,
        );
        ws.live.multi_window_pinned = true;
    })
    .unwrap();
    let (slot, mut remote) = std::iter::from_fn(|| wire.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            Command::Rpc { method, .. } if method == "message.react" => {
                panic!("unexpected reaction")
            }
            _ => None,
        })
        .unwrap();
    let agent = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    let far_view = far
        .update(&mut other, |ws, _, cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            assert_eq!(c.agent_slot(), slot);
            c.event(agent(Event::Connecting(String::new())));
            c.event(agent(Event::Connected));
            while let Ok(cmd) = remote.try_recv() {
                if let Command::Rpc { id, method, params } = cmd {
                    assert_ne!(method, "message.react");
                    if method == "session.resume" {
                        assert_eq!(params["session_id"], "s-1");
                        let result = Ok(
                            json!({"session_id":"s-1", "stored_session_id":"s-1", "messages":[
                                {"role":"user","row_id":42,"text":"Far prompt"},
                                {"role":"assistant","row_id":43,"text":"Far reply"}
                            ]}),
                        );
                        c.event(agent(Event::Result { id, result }));
                    }
                }
            }
            assert_eq!(c.phase, Phase::Online);
            let view = c.tabs[1].view_id;
            let params = json!({"type":"message.reaction","session_id":"s-1","payload":{
                "row_id":43, "role":"assistant", "reactions":[{"author":"agent","emoji":"😂"}]
            }});
            c.event(agent(Event::Notification {
                method: "event".into(),
                params,
            }));
            ws.project_client_now(cx);
            cx.notify();
            view
        })
        .unwrap();
    check(&mut other, far, far_view, "Far reply", "😂", false);
    let mut redraw = |selected, enabled, cold| {
        let before = work::so_far();
        home.update(&mut vcx, |ws, _, cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            assert!(c.select_silent(selected));
            c.reactions.enabled = enabled;
            if cold {
                ws.live.reactions_written = None;
            }
            cx.notify();
        })
        .unwrap();
        far.update(&mut other, |ws, _, cx| {
            if cold {
                ws.live.reactions_written = None;
            }
            cx.notify();
        })
        .unwrap();
        check(&mut vcx, home, home_view, "Hi there", "👍", enabled);
        check(&mut other, far, far_view, "Far reply", "😂", enabled);
        let [_, candidates, setters] = reactions(before, 2, "pinned redraw");
        [candidates, setters]
    };
    // The peer has consumed its push. Neither that push nor a slot change
    // should cause a second overlay pass in the unchanged home window.
    assert_eq!(redraw(1, false, false), [0, 0]);
    assert_eq!(redraw(0, false, false), [0, 0]);
    assert_eq!(redraw(1, false, false), [0, 0]);
    assert_eq!(redraw(1, false, true), [4, 4]);
    assert_eq!(redraw(0, false, true), [4, 4]);
    redraw(0, true, false);
    redraw(1, false, false);

    // The parked endpoint alone changes. Both scopes have one event, the
    // same session, row keys, profile and view, but different reactions.
    for (url, emoji) in [
        ("https://moved.example.test", "❓"),
        ("https://gateway.invalid", "👍"),
    ] {
        home.update(&mut vcx, |_, _, cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            assert!(c.redial_moved_profile("default", url.into(), String::new(), false));
            assert_eq!(c.agent_slot(), slot);
            if emoji == "❓" {
                c.reactions
                    .extend(c.history_reactions(home_view, &stored(emoji)));
            }
            cx.notify();
        })
        .unwrap();
        check(&mut vcx, home, home_view, "Hi there", emoji, false);
    }
    far.update(&mut other, |ws, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.close(1);
        assert!(c.reaction_rows(far_view).is_none());
        let id = ws.workspace.transcript.messages[1].id.clone();
        ws.react_to_message(&id, "❤️", cx);
        cx.notify();
    })
    .unwrap();
    other.run_until_parked();
    assert!(other.debug_bounds("aui_msg-reactions").is_none());
    home.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    check(&mut vcx, home, home_view, "Hi there", "👍", false);
    for rx in [&mut wire, &mut remote] {
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, Command::Rpc { method, .. } if method == "message.react"));
        }
    }
}
