//! A projected off-window top may be provisional until the next prepaint.
use super::*;
use crate::workspace::{find_glue, workspace_panes::take_pane_render_counts, workspace_scroll};

const TARGET: usize = 31;

fn loaded(cx: &mut TestAppContext) -> (TcpListener, Win, VisualTestContext, Commands) {
    let mut tail = uq_rows(170, 30);
    tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":131,"excerpt":uq(131)}});
    let (listener, w, mut v, mut rx) = open_live_with_tail(cx, tail, 100, (1140., 590.));
    click_quote_header_and_load_whole(&listener, w, &mut v, &uq_rows(100, 70));
    return_via_latest(&listener, w, &mut v, &mut rx, &uq(199));
    assert_eq!(
        w.read_with(&v, |ws, _| ws.workspace.transcript.messages[TARGET]
            .content
            .clone())
            .unwrap(),
        uq(131)
    );
    (listener, w, v, rx)
}

// Keep the transcript and all its measured sizes real. Move the estimated origin only;
// prepaint replaces it with the measured one, as when prepended heights settle.
fn provisional(
    ws: &mut WingsWorkspace,
    win: &mut gpui::Window,
    cx: &mut gpui::Context<WingsWorkspace>,
) -> Pixels {
    let tr = &ws.workspace.transcript;
    assert!(!wings_transcript::find::has_mounted_message_blocks(
        tr, TARGET
    ));
    let id = tr.messages[TARGET].id.clone();
    let before = ws.transcript_scroll.offset().y;
    tr.message_tops.borrow_mut().shift(176.);
    ws.handle_transcript_action_in(Action::JumpToReply(id.clone()), win, cx);
    assert_eq!(
        ws.workspace
            .transcript
            .selection
            .reply_highlight_target()
            .as_deref(),
        Some(id.as_str())
    );
    let offset = ws.transcript_scroll.offset().y;
    assert_ne!(before, offset);
    offset
}

#[gpui::test]
fn late_layout_belongs_to_the_clicked_window(cx: &mut TestAppContext) {
    let (listener, a, mut av, mut rx) = loaded(cx);
    let proxy = a
        .read_with(&av, |ws, _| ws.live.http_client.clone())
        .unwrap();
    let b = cx.open_window(size(px(970.), px(480.)), |_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        );
        ws.live.http_client = proxy;
        ws.project_client_now(cx);
        ws
    });
    let mut bv = VisualTestContext::from_window(b.into(), cx);
    frames(&mut bv, 3);
    let id = a
        .read_with(&av, |ws, _| {
            ws.workspace.transcript.messages[TARGET].id.clone()
        })
        .unwrap();
    let bottom = b
        .read_with(&bv, |ws, _| {
            assert_eq!(ws.workspace.transcript.messages[TARGET].id, id);
            assert_eq!(
                ws.transcript_scroll.offset().y,
                -ws.transcript_scroll.max_offset().y
            );
            ws.transcript_scroll.offset().y
        })
        .unwrap();
    drain_rpcs(&mut rx);
    let stats = a
        .read_with(&av, |ws, _| ws.live.project_cache.stats)
        .unwrap();
    take_pane_render_counts();
    let provisional_y = a
        .update(&mut av, |ws, win, cx| {
            let y = provisional(ws, win, cx);
            // Neither another transcript's Latest nor its close can retire A's jump.
            b.update(cx, |other, _, _| workspace_scroll::scroll_to_bottom(other))
                .unwrap();
            y
        })
        .unwrap();
    frames(&mut av, 4);
    let renders = take_pane_render_counts();
    let (settled, mid, after) = a
        .read_with(&av, |ws, _| {
            let block = ws
                .workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|b| b.1 == uq(131))
                .expect("original mounted")
                .2;
            (
                ws.transcript_scroll.offset().y,
                block.center().y - ws.transcript_scroll.bounds().center().y,
                ws.live.project_cache.stats,
            )
        })
        .unwrap();
    eprintln!(
        "two windows provisional={provisional_y:?} settled={settled:?} center_error={mid:?} builds={renders:?} syncs={} extra_rpc={} ",
        after.sync_runs - stats.sync_runs,
        rx.len()
    );
    assert_eq!(after, stats);
    assert!(renders.transcript > 0 && renders.transcript <= 12);
    assert_eq!(
        b.read_with(&bv, |ws, _| ws.transcript_scroll.offset().y)
            .unwrap(),
        bottom
    );
    assert!(drain_rpcs(&mut rx).is_empty() && listener.accept().is_err());
    assert!(design(mid).abs() <= 1., "the original must center in A");
    assert!((design(settled - provisional_y) - 176.).abs() <= 1.);
    assert_visible_and_selectable(a, &mut av, &uq(131), None, true, "window A");
    // Close B with an adjustment outstanding. A must keep its own selection
    // and offset even when the shared connection outlives that window.
    b.update(&mut bv, |ws, win, cx| {
        provisional(ws, win, cx);
        win.remove_window();
    })
    .unwrap();
    frames(&mut av, 3);
    assert!(b.read_with(&bv, |_, _| ()).is_err());
    a.read_with(&av, |ws, _| {
        let tr = &ws.workspace.transcript;
        assert_eq!(tr.selection.selected_text(&tr.messages), uq(131));
        assert_eq!(ws.transcript_scroll.offset().y, settled);
    })
    .unwrap();
}

#[gpui::test]
fn rebind_before_first_layout_drops_the_old_adjustment(cx: &mut TestAppContext) {
    let (l, w, mut v, mut rx) = loaded(cx);
    let old = w
        .update(&mut v, |ws, win, cx| {
            let y = provisional(ws, win, cx);
            cx.global_mut::<Pcg>().0.tabs[0].binding += 1;
            y
        })
        .unwrap();
    frames(&mut v, 4);
    let now = w
        .read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    assert_eq!(
        now, old,
        "a replacement binding cannot inherit a correction"
    );
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn find_supersedes_unsettled_quote(cx: &mut TestAppContext) {
    let (l, w, mut v, mut rx) = loaded(cx);
    w.update(&mut v, |ws, win, cx| {
        provisional(ws, win, cx);
        find_glue::open_or_refocus(ws, win, cx);
        ws.find
            .input
            .update(cx, |input, cx| input.set_text(uq(167), cx));
        find_glue::apply_query(ws, uq(167), true, cx);
    })
    .unwrap();
    frames(&mut v, 6);
    w.read_with(&v, |ws, _| {
        let tr = &ws.workspace.transcript;
        assert_eq!(tr.find.active_message_index(), Some(67));
        let y = tr.message_tops.borrow().get(&tr.messages[67].id).unwrap();
        assert!(y.abs() <= 1., "Find keeps its own alignment: {y}");
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn same_window_layout_corrects_once_and_clamps_at_both_edges(cx: &mut TestAppContext) {
    let (l, w, mut v, mut rx) = loaded(cx);
    let old = w.update(&mut v, provisional).unwrap();
    frames(&mut v, 4);
    let settled = w
        .read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    eprintln!("one window provisional={old:?} settled={settled:?}");
    assert!((design(settled - old) - 176.).abs() <= 1.);
    for idx in [TARGET, 0, 99] {
        w.update(&mut v, |ws, win, cx| {
            let id = ws.workspace.transcript.messages[idx].id.clone();
            ws.handle_transcript_action_in(Action::JumpToReply(id.clone()), win, cx);
            let first = ws.transcript_scroll.offset().y;
            ws.handle_transcript_action_in(Action::JumpToReply(id), win, cx);
            assert_eq!(first, ws.transcript_scroll.offset().y);
        })
        .unwrap();
        frames(&mut v, 4);
        w.read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            assert_eq!(
                tr.selection.reply_highlight_target().as_deref(),
                Some(tr.messages[idx].id.as_str())
            );
            let expected = match idx {
                TARGET => settled,
                0 => px(0.),
                _ => -ws.transcript_scroll.max_offset().y,
            };
            let actual = ws.transcript_scroll.offset().y;
            assert!(
                (actual - expected).abs() <= px(1.),
                "index {idx}: {actual:?} vs {expected:?}"
            );
        })
        .unwrap();
    }
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn hidden_transcript_cannot_replay_a_quote_when_reopened(cx: &mut TestAppContext) {
    use wings_shell::model::NavDestination;
    let (l, w, mut v, mut rx) = loaded(cx);
    let offset = w
        .update(&mut v, |ws, win, cx| {
            let y = provisional(ws, win, cx);
            // Take the off-chat scroll path without mounting a secondary page.
            ws.shell.select_nav(NavDestination::Settings);
            workspace_scroll::sync(ws, win, cx);
            ws.shell.select_nav(NavDestination::Chats);
            y
        })
        .unwrap();
    frames(&mut v, 4);
    assert_eq!(
        w.read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
            .unwrap(),
        offset
    );
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn two_agents_quote_jump_to_last_message_reaches_bottom(cx: &mut TestAppContext) {
    let agent = |name: &str, first: bool| {
        json!({"name": name, "is_default": first, "last_session": null,
            "canonical_session": null, "worker_session": null})
    };
    let agents = json!({"profiles": [agent(PROFILE, true), agent("second-agent", false)]});
    let mut tail = uq_rows(170, 30);
    tail[28]["display_metadata"] =
        json!({"reply_to": {"author": "assistant", "row_id": 131, "excerpt": uq(131)}});
    let (l, w, mut v, mut rx) = open_live_with_agents(cx, tail, 100, (1140., 590.), Some(agents));
    click_quote_header_and_load_whole(&l, w, &mut v, &uq_rows(100, 70));
    return_via_latest(&l, w, &mut v, &mut rx, &uq(199));
    for idx in [TARGET, 0, 99] {
        w.update(&mut v, |ws, win, cx| {
            let id = ws.workspace.transcript.messages[idx].id.clone();
            ws.handle_transcript_action_in(Action::JumpToReply(id.clone()), win, cx);
            let first = ws.transcript_scroll.offset().y;
            ws.handle_transcript_action_in(Action::JumpToReply(id), win, cx);
            assert_eq!(first, ws.transcript_scroll.offset().y);
        })
        .unwrap();
        frames(&mut v, 4);
    }
    w.read_with(&v, |ws, _| {
        let actual = ws.transcript_scroll.offset().y;
        let expected = -ws.transcript_scroll.max_offset().y;
        assert!(
            (actual - expected).abs() <= px(1.),
            "index 99 (two agents): {actual:?} vs {expected:?}"
        );
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}
