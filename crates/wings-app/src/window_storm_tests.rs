//! Multi-window `session.context_breakdown` storm and status-RPC rate tests.
#[path = "window_storm_rates_tests.rs"]
mod rates;
use super::{ROOT, Rig, Win, activate, close_win, handles, noop_pump, snapshot};
use crate::bootstrap::open_session_from_workspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::{
    attention,
    helpers::{focus_view_guard, open_or_focus, restore_view_guard},
    sync::repair,
};
use crate::live_project_rows::subagent_delegate_sync as delegate_sync;
use crate::provider_setup;
use crate::status_stack_glue::bg_sync;
use crate::subagent_glue;
use crate::workspace::draft_store::displayed_view_id;
use gpui::{App, BorrowAppContext, TestAppContext, VisualTestContext as V};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Chat, Phase, Session, ToolData};
use wings_shell::model::ShellAction;
use wings_sidebar::model::SidebarAction;

const STATUS_METHODS: &[&str] = &[
    "session.context_breakdown",
    "session.control.read",
    "subagent.list",
    "session.active_list",
    "setup.status",
    "process.list",
];

fn add_chat(cx: &mut TestAppContext, id: &str, title: &str) {
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.new_tab();
        c.chat = Chat::snapshot(&snapshot(id, &format!("sub-{id}")));
        c.chat.title = title.into();
        c.sessions.push(Session {
            id: id.into(),
            title: title.into(),
            detail: String::new(),
            active_at: 12345.,
            busy: false,
        });
    });
}

fn spawn_window(cx: &mut TestAppContext, from: Win, sid: &str, share: bool) -> Win {
    spawn_inner(cx, from, sid, |ws, w, cx| {
        if share {
            let _ = open_or_focus(ws, sid.to_owned(), "default".to_owned(), w, cx);
        } else {
            let _ = open_session_from_workspace(ws, sid.to_owned(), "default".to_owned(), cx);
        }
    })
}

fn spawn_shared_view_window(cx: &mut TestAppContext, from: Win, sid: &str, view_id: u64) -> Win {
    spawn_inner(cx, from, sid, |ws, _, cx| {
        crate::window_tabs::set_pending_share(cx.entity_id(), Some(view_id), true, cx);
        let _ = open_session_from_workspace(ws, sid.to_owned(), "default".to_owned(), cx);
    })
}

fn spawn_inner(
    cx: &mut TestAppContext,
    from: Win,
    sid: &str,
    launch: impl FnOnce(
        &mut crate::workspace::WingsWorkspace,
        &mut gpui::Window,
        &mut gpui::Context<crate::workspace::WingsWorkspace>,
    ),
) -> Win {
    let before: HashSet<Win> = cx.update(|cx| handles(cx).into_iter().collect());
    let _ = activate(cx, from);
    from.update(cx, launch).unwrap();
    cx.run_until_parked();
    let w = cx
        .update(|cx| handles(cx))
        .into_iter()
        .find(|w| !before.contains(w))
        .expect("new win");
    let mut nv = V::from_window(w.into(), cx);
    nv.simulate_accessibility_activation();
    nv.run_until_parked();
    if sid.is_empty() {
        let _ = w.update(cx, |ws, win, cx| {
            ws.handle_sidebar_action(SidebarAction::NewChat, win, cx)
        });
        cx.run_until_parked();
    }
    w
}

fn set_bar(cx: &mut TestAppContext, win: Win, open: bool, show_ctx: bool) {
    let _ = activate(cx, win);
    win.update(cx, |ws, _, cx| {
        ws.shell.status_bar_open = open;
        if show_ctx {
            ws.shell.hidden_items.remove("context-usage");
        }
        ws.sync_status_bar(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn select_tab(cx: &mut TestAppContext, win: Win, sid: &str) {
    let _ = activate(cx, win);
    win.update(cx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession(sid.to_owned()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn reply_rpc(id: u64, method: &str, params: &Value, live_sub: bool, live_bg: bool) -> Event {
    let sid = params["session_id"].as_str().unwrap_or("");
    let body = match method {
        "session.context_breakdown" => json!({
            "profile": "default",
            "session_id": sid,
            "model": "same",
            "context_used": 250,
            "context_max": 1000,
            "categories": [{"id": "sys", "label": "System", "color": "#111", "tokens": 250}]
        }),
        "session.control.read" => json!({"profile": "default", "session_id": sid, "controls": {}}),
        "subagent.list" if live_sub => json!({
            "profile": "default",
            "session_id": sid,
            "subagents": [{
                "id": "sub-1",
                "goal": "inspect",
                "status": "running",
                "session_id": "child-1",
                "started_at_ms": 1000,
                "updated_at_ms": 2000
            }]
        }),
        "subagent.list" => json!({"profile": "default", "session_id": sid, "subagents": []}),
        "process.list" if live_bg => json!({
            "profile": "default",
            "session_id": sid,
            "processes": [{
                "id": "proc-1",
                "session_id": sid,
                "command": "echo work",
                "status": "running",
                "started_at": 1000
            }]
        }),
        "process.list" => json!({"profile": "default", "session_id": sid, "processes": []}),
        "subagent.roster" if live_sub || live_bg => json!({
            "profile": "default",
            "sessions": [{
                "session_id": "rt-long",
                "subagents": usize::from(live_sub),
                "background": usize::from(live_bg)
            }]
        }),
        "subagent.roster" => json!({"profile": "default", "sessions": []}),
        "session.active_list" => json!({"profile": "default", "sessions": []}),
        "setup.status" => json!({"ready": true}),
        "session.list" => json!({"profile": "default", "sessions": []}),
        "session.events.since" => json!({"events": []}),
        "session.resume" => {
            let base = sid.strip_prefix("rt-").unwrap_or(sid);
            let mut s = snapshot(
                if base.is_empty() { "long" } else { base },
                &format!("sub-{base}-r"),
            );
            s["last_sequence"] = json!(50);
            s["execution_generation"] = json!(9);
            s
        }
        _ => json!({"ok": true}),
    };
    Event::Result {
        id,
        result: Ok(body),
    }
}

/// Mounts `Rig` and immediately answers every startup RPC so no pending entry stays orphaned.
fn rig_settled(cx: &mut TestAppContext, live_sub: bool, live_bg: bool) -> (Rig, usize) {
    let (mut rig, mount) = Rig::new_raw(cx);
    let mount_bd = mount
        .iter()
        .filter(|(_, m, _)| m == "session.context_breakdown")
        .count();
    let replies: Vec<Event> = mount
        .into_iter()
        .map(|(id, m, p)| reply_rpc(id, &m, &p, live_sub, live_bg))
        .collect();
    if !replies.is_empty() {
        rig.send(cx, replies);
    }
    let mut ignored = BTreeMap::new();
    let mut ignored_sid = BTreeMap::new();
    for _ in 0..3 {
        if drain_and_reply(
            &mut rig,
            cx,
            &mut ignored,
            &mut ignored_sid,
            live_sub,
            live_bg,
        ) == 0
        {
            break;
        }
    }
    (rig, mount_bd)
}

fn drain_and_reply(
    rig: &mut Rig,
    cx: &mut TestAppContext,
    counts: &mut BTreeMap<String, usize>,
    by_sid: &mut BTreeMap<String, usize>,
    live_sub: bool,
    live_bg: bool,
) -> usize {
    let mut replies = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
        {
            *counts.entry(method.clone()).or_default() += 1;
            if method == "session.context_breakdown" {
                let sid = params["session_id"].as_str().unwrap_or("").to_owned();
                *by_sid.entry(sid).or_default() += 1;
            }
            replies.push(reply_rpc(id, &method, &params, live_sub, live_bg));
        }
    }
    let n = replies.len();
    if n > 0 {
        rig.send(cx, replies);
    }
    n
}

fn run_reply_rounds(
    rig: &mut Rig,
    cx: &mut TestAppContext,
    max_rounds: usize,
) -> (usize, BTreeMap<String, usize>, BTreeMap<String, usize>) {
    let mut counts = BTreeMap::new();
    let mut by_sid = BTreeMap::new();
    let mut rounds = 0;
    for _ in 0..max_rounds {
        if drain_and_reply(rig, cx, &mut counts, &mut by_sid, false, false) == 0 {
            break;
        }
        rounds += 1;
    }
    (rounds, counts, by_sid)
}

fn view_of(cx: &TestAppContext, sid: &str) -> u64 {
    cx.read(|cx| {
        cx.global::<Pcg>()
            .0
            .tabs
            .iter()
            .find(|t| t.chat.stored == sid)
            .expect("missing tab")
            .view_id
    })
}

fn format_rate_line(mode: &str, nwin: usize, counts: &BTreeMap<String, usize>) -> String {
    let total: usize = counts.values().sum();
    let other: usize = counts
        .iter()
        .filter(|(m, _)| !STATUS_METHODS.contains(&m.as_str()))
        .map(|(_, v)| *v)
        .sum();
    let g = |m: &str| counts.get(m).copied().unwrap_or(0);
    format!(
        "RATE mode={mode} nwin={nwin} total={total} breakdown={} control={} subagent={} active={} setup={} process={} other={other} detail={counts:?}",
        g("session.context_breakdown"),
        g("session.control.read"),
        g("subagent.list"),
        g("session.active_list"),
        g("setup.status"),
        g("process.list"),
    )
}

fn tick_all_status_hooks(cx: &mut App, win: Win, now: Instant, now_ms: i64) {
    let _ = win.update(cx, |ws, w, cx| {
        let saved = displayed_view_id(ws).and_then(|vid| {
            cx.update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, vid).and_then(|(_, p)| p))
        });
        let _ = ws.poll_live_housekeeping(w, cx);
        repair::tick_at(ws, true, now, None, w, cx);
        attention::tick_at(ws, true, now, None, w, cx);
        let _ = subagent_glue::tick_polls_at(ws, true, now, now_ms, cx);
        bg_sync::tick_at(ws, true, now, cx);
        let _ = delegate_sync::tick_at(ws, true, now, now_ms, cx);
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
    });
}

#[gpui::test]
fn three_window_card_click_does_not_storm_context_breakdown(cx: &mut TestAppContext) {
    let (mut rig, mount_bd) = rig_settled(cx, false, false);
    assert_eq!(mount_bd, 0, "default hidden context-usage must not fetch");
    select_tab(cx, rig.a, "tiny");
    let b = spawn_window(cx, rig.a, "long", true);
    let c = spawn_window(cx, rig.a, "", false);
    assert_eq!(cx.update(|cx| handles(cx).len()), 3);
    for win in [rig.a, b, c] {
        set_bar(cx, win, true, true);
    }

    // Warm up without discarding live in-flight wire entries (matches real gateway logging).
    let (pre_rounds, pre_counts, _) = run_reply_rounds(&mut rig, cx, 3);
    println!("7g_pre rounds={pre_rounds} counts={pre_counts:?}");

    // Click the agent card in window A while B (long) and C (empty) are open.
    let _ = activate(cx, rig.a);
    rig.a
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::SelectAgent("default".into()), w, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let (rounds, counts, by_sid) = run_reply_rounds(&mut rig, cx, 25);
    let bd = counts
        .get("session.context_breakdown")
        .copied()
        .unwrap_or(0);
    println!("7g_after rounds={rounds} breakdown={bd} by_sid={by_sid:?} all={counts:?}");
    close_win(cx, c);
    close_win(cx, b);
    assert!(
        rounds < 25,
        "storm did not stop within 25 reply rounds: counts={counts:?} by_sid={by_sid:?}"
    );
    assert!(
        bd <= 1,
        "expected <=1 session.context_breakdown after card click once settled, got {bd} ({by_sid:?})"
    );
}

#[gpui::test]
fn breakdown_matrix_two_three_four_windows_tabs_empty_reconnect_display(cx: &mut TestAppContext) {
    let (mut rig, mount_bd) = rig_settled(cx, false, false);
    let (def_open, def_hidden, def_timer) = rig
        .a
        .read_with(cx, |ws, _| {
            (
                ws.shell.status_bar_open,
                ws.shell.hidden_items.contains("context-usage"),
                ws.shell.status_bar.session_timer.clone(),
            )
        })
        .unwrap();
    assert!(def_open && def_hidden);
    assert_eq!(
        mount_bd, 0,
        "hidden context-usage must not fetch on mount (got {mount_bd})"
    );
    assert!(
        def_timer.is_some(),
        "session_timer must still tick while context-usage is hidden"
    );
    println!(
        "matrix_1w_default_hidden mount_bd={mount_bd} bar_open={def_open} hidden={def_hidden}"
    );
    // Enable context-usage in window A (and every spawned window below) so the storm matrix stays live.
    set_bar(cx, rig.a, true, true);
    let _ = run_reply_rounds(&mut rig, cx, 3);

    add_chat(cx, "third", "Third");
    add_chat(cx, "fourth", "Fourth");
    select_tab(cx, rig.a, "tiny");
    let _ = run_reply_rounds(&mut rig, cx, 3);

    // 1. Two windows (A=tiny, B=empty new tab): empty tab clears status_focus on unpatched code.
    let e = spawn_window(cx, rig.a, "", false);
    set_bar(cx, e, true, true);
    let e_view = e.read_with(cx, |ws, _| displayed_view_id(ws)).unwrap();
    let a_view = rig.a.read_with(cx, |ws, _| displayed_view_id(ws)).unwrap();
    assert_ne!(a_view, e_view, "empty window must display a distinct view");
    let e_empty = cx.read(|cx| {
        cx.global::<Pcg>()
            .0
            .tabs
            .iter()
            .find(|t| Some(t.view_id) == e_view)
            .is_some_and(|t| t.chat.id.is_empty())
    });
    assert!(e_empty, "empty window must display an unbound empty tab");
    noop_pump(&rig, cx);
    noop_pump(&rig, cx);
    let (r2e, c2e, s2e) = run_reply_rounds(&mut rig, cx, 20);
    let b2e = c2e.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_2w_empty views=({a_view:?},{e_view:?}) rounds={r2e} bd={b2e} by_sid={s2e:?}");
    close_win(cx, e);
    let _ = run_reply_rounds(&mut rig, cx, 3);

    // 2. Two windows (A=tiny, B=long).
    let b = spawn_window(cx, rig.a, "long", true);
    set_bar(cx, b, true, true);
    let (r2, c2, s2) = run_reply_rounds(&mut rig, cx, 20);
    let b2 = c2.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_2w rounds={r2} bd={b2} by_sid={s2:?}");

    // 3. Three windows (A=tiny, B=long, C=empty).
    let c = spawn_window(cx, rig.a, "", false);
    set_bar(cx, c, true, true);
    let (r3, c3, s3) = run_reply_rounds(&mut rig, cx, 20);
    let b3 = c3.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_3w_empty rounds={r3} bd={b3} by_sid={s3:?}");

    // 4. Four windows (A=tiny, B=long, C=third, D=fourth).
    select_tab(cx, c, "third");
    let d = spawn_window(cx, rig.a, "fourth", true);
    set_bar(cx, d, true, true);
    let (r4, c4, s4) = run_reply_rounds(&mut rig, cx, 20);
    let b4 = c4.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_4w rounds={r4} bd={b4} by_sid={s4:?}");

    // 5. Tab switches in A (long -> tiny) once settled.
    select_tab(cx, rig.a, "long");
    select_tab(cx, rig.a, "tiny");
    noop_pump(&rig, cx);
    let (rsw, csw, ssw) = run_reply_rounds(&mut rig, cx, 10);
    let bsw = csw.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_tab_switch rounds={rsw} bd={bsw} by_sid={ssw:?}");

    // 6. New empty tab in A (and pump).
    let _ = activate(cx, rig.a);
    rig.a
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::NewChat, w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    noop_pump(&rig, cx);
    let (rem, cem, sem) = run_reply_rounds(&mut rig, cx, 10);
    let bem = cem.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_new_empty_tab rounds={rem} bd={bem} by_sid={sem:?}");

    // 7. Status bar off vs on & mixed across two windows sharing long.
    close_win(cx, d);
    close_win(cx, c);
    select_tab(cx, rig.a, "long");
    set_bar(cx, rig.a, false, false);
    set_bar(cx, b, false, false);
    let _ = run_reply_rounds(&mut rig, cx, 5);
    rig.send(
        cx,
        [ev_notif(
            "session.updated",
            "rt-long",
            "sub-long",
            21,
            json!({"operation": "compress"}),
        )],
    );
    noop_pump(&rig, cx);
    let (_, coff, soff) = run_reply_rounds(&mut rig, cx, 10);
    let boff = coff.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_bar_off bd={boff} by_sid={soff:?}");

    // Turn A's status bar ON (context-usage visible) while B stays OFF; pump both windows.
    set_bar(cx, rig.a, true, true);
    noop_pump(&rig, cx);
    let (rmix, cmix, smix) = run_reply_rounds(&mut rig, cx, 15);
    let bmix = cmix.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_mixed_on_off rounds={rmix} bd={bmix} by_sid={smix:?}");

    // Turn B's status bar ON -> 0 extra requests, both windows display 250.
    set_bar(cx, b, true, true);
    noop_pump(&rig, cx);
    let (_, cboth, sboth) = run_reply_rounds(&mut rig, cx, 10);
    let bboth = cboth.get("session.context_breakdown").copied().unwrap_or(0);
    let a_used = rig
        .a
        .read_with(cx, |ws, _| ws.shell.status_bar.context_used)
        .unwrap();
    let b_used = b
        .read_with(cx, |ws, _| ws.shell.status_bar.context_used)
        .unwrap();
    println!("matrix_both_on_after_share bd={bboth} by_sid={sboth:?} used=({a_used:?},{b_used:?})");

    // 8. Reconnect: Lost -> Connecting -> Connected -> resume snapshot -> exactly 1 breakdown.
    rig.send(cx, [Event::Disconnected("drop".into())]);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(c.phase, Phase::Lost);
        c.force_reconnect();
        assert_eq!(c.phase, Phase::Connecting);
    });
    while rig.wire.try_recv().is_ok() {}
    rig.send(cx, [Event::Connecting(ROOT.into()), Event::Connected]);
    let (rrec, crec, srec) = run_reply_rounds(&mut rig, cx, 20);
    let brec = crec.get("session.context_breakdown").copied().unwrap_or(0);
    println!("matrix_reconnect rounds={rrec} bd={brec} by_sid={srec:?}");
    close_win(cx, b);

    assert!(
        b2e == 0 && r2e < 20,
        "2w empty storm: rounds={r2e} bd={b2e} {s2e:?}"
    );
    assert!(b2 <= 1 && r2 < 20, "2w storm: rounds={r2} bd={b2} {s2:?}");
    assert!(
        b3 == 0 && r3 < 20,
        "3w empty storm: rounds={r3} bd={b3} {s3:?}"
    );
    assert!(b4 <= 2 && r4 < 20, "4w storm: rounds={r4} bd={b4} {s4:?}");
    assert_eq!(bsw, 0, "tab switch re-requested breakdown: {ssw:?}");
    assert_eq!(bem, 0, "new empty tab triggered breakdown: {sem:?}");
    assert_eq!(boff, 0, "status bar off sent breakdown: {soff:?}");
    assert_eq!(bmix, 1, "mixed on/off should send 1, got {bmix} ({smix:?})");
    assert_eq!(
        bboth, 0,
        "second window re-requested shared breakdown: {sboth:?}"
    );
    assert_eq!((a_used, b_used), (Some(250), Some(250)));
    assert_eq!(
        brec, 1,
        "reconnect should fetch 1 for shared long: {srec:?}"
    );
    assert!(rrec < 20, "reconnect stormed: rounds={rrec} {srec:?}");
}

fn take_breakdowns(rig: &mut Rig, cx: &mut TestAppContext) -> Vec<String> {
    let mut sids = Vec::new();
    let mut replies = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
        {
            if method == "session.context_breakdown" {
                sids.push(params["session_id"].as_str().unwrap_or("").to_owned());
            }
            replies.push(reply_rpc(id, &method, &params, false, false));
        }
    }
    if !replies.is_empty() {
        rig.send(cx, replies);
    }
    sids
}

#[gpui::test]
fn context_usage_hidden_skips_fetch_and_showing_fetches_immediately(cx: &mut TestAppContext) {
    let (mut rig, mount_bd) = rig_settled(cx, false, false);
    assert_eq!(mount_bd, 0);
    add_chat(cx, "third", "Third");
    add_chat(cx, "fourth", "Fourth");
    add_chat(cx, "fifth", "Fifth");
    let _ = run_reply_rounds(&mut rig, cx, 3);

    // Switching tabs while context-usage is hidden sends 0 breakdowns.
    select_tab(cx, rig.a, "tiny");
    assert!(take_breakdowns(&mut rig, cx).is_empty());

    // Toggling context-usage on fetches immediately without waiting for a periodic tick.
    let run_cmd = |cx: &mut TestAppContext, win: Win, cmd: &str| {
        let _ = activate(cx, win);
        win.update(cx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::RunCommand(cmd.to_owned()), w, cx);
        })
        .unwrap();
    };
    run_cmd(cx, rig.a, "statusbar:toggle:context-usage");
    assert_eq!(take_breakdowns(&mut rig, cx), ["rt-tiny"]);
    cx.run_until_parked();
    assert!(take_breakdowns(&mut rig, cx).is_empty());

    // Toggling off and back on keeps the settled breakdown (0 extra).
    run_cmd(cx, rig.a, "statusbar:toggle:context-usage");
    run_cmd(cx, rig.a, "statusbar:toggle:context-usage");
    assert!(take_breakdowns(&mut rig, cx).is_empty());

    // Hide again, switch to third (0), then show-all -> immediate fetch for rt-third.
    run_cmd(cx, rig.a, "statusbar:toggle:context-usage");
    select_tab(cx, rig.a, "third");
    assert!(take_breakdowns(&mut rig, cx).is_empty());
    run_cmd(cx, rig.a, "statusbar:show-all");
    assert_eq!(take_breakdowns(&mut rig, cx), ["rt-third"]);

    // Reset hides context-usage again; guest shared pref removing it fetches immediately for rt-fourth.
    run_cmd(cx, rig.a, "statusbar:reset");
    select_tab(cx, rig.a, "fourth");
    assert!(take_breakdowns(&mut rig, cx).is_empty());
    let tmp_prefs = std::env::temp_dir().join("ws-ctx-prefs.json");
    let mut vals = serde_json::Map::new();
    vals.insert(
        crate::prefs::prefs_aux::prefs_shared::STATUSBAR_HIDDEN_PREF_KEY.into(),
        json!("[\"agents\"]"),
    );
    rig.a
        .update(cx, |ws, _, cx| {
            crate::prefs::prefs_aux::prefs_shared::apply_guest_shared_and_status_prefs_at(
                ws,
                &vals,
                Some(&tmp_prefs),
                cx,
            );
        })
        .unwrap();
    assert_eq!(take_breakdowns(&mut rig, cx), ["rt-fourth"]);

    // Narrow suppression hides the bar -> switching to fifth sends 0; widening fetches once.
    {
        let v = V::from_window(rig.a.into(), cx);
        v.simulate_resize(gpui::size(gpui::px(360.), gpui::px(700.)));
        v.run_until_parked();
    }
    assert!(
        rig.a
            .read_with(cx, |ws, _| ws.shell.narrow.no_status_bar)
            .unwrap()
    );
    let _ = take_breakdowns(&mut rig, cx);
    select_tab(cx, rig.a, "fifth");
    assert!(take_breakdowns(&mut rig, cx).is_empty());
    {
        let v = V::from_window(rig.a.into(), cx);
        v.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
        v.run_until_parked();
    }
    assert!(
        !rig.a
            .read_with(cx, |ws, _| ws.shell.narrow.no_status_bar)
            .unwrap()
    );
    assert_eq!(take_breakdowns(&mut rig, cx), ["rt-fifth"]);
    assert!(
        !run_reply_rounds(&mut rig, cx, 5)
            .1
            .contains_key("session.context_breakdown")
    );

    // Simple -> Advanced mode transition restores status_bar_open and fetches once for rt-long.
    let mut simple = serde_json::Map::new();
    simple.insert("hermes.desktop.interfaceMode.v1".into(), json!("simple"));
    rig.a
        .update(cx, |ws, _, cx| {
            crate::workspace::prefs_hydrate::apply_live_shared_pref_to_workspace(ws, &simple, cx);
        })
        .unwrap();
    select_tab(cx, rig.a, "long");
    assert!(take_breakdowns(&mut rig, cx).is_empty());
    let mut adv = serde_json::Map::new();
    adv.insert("hermes.desktop.interfaceMode.v1".into(), json!("advanced"));
    rig.a
        .update(cx, |ws, _, cx| {
            crate::workspace::prefs_hydrate::apply_live_shared_pref_to_workspace(ws, &adv, cx);
        })
        .unwrap();
    assert_eq!(take_breakdowns(&mut rig, cx), ["rt-long"]);

    // Two windows on long: B hides context-usage, A keeps it visible -> 0 extra, no storm.
    let b = spawn_window(cx, rig.a, "long", true);
    b.update(cx, |ws, _, cx| {
        ws.shell.hidden_items.insert("context-usage".into());
        ws.sync_status_bar(cx);
    })
    .unwrap();
    noop_pump(&rig, cx);
    assert!(take_breakdowns(&mut rig, cx).is_empty());
    run_cmd(cx, b, "statusbar:toggle:context-usage");
    assert!(take_breakdowns(&mut rig, cx).is_empty());
    close_win(cx, b);
    run_cmd(cx, rig.a, "statusbar:reset");
    let _ = std::fs::remove_file(&tmp_prefs);
}

fn ev_notif(kind: &str, sid: &str, sub: &str, seq: u64, payload: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": kind, "session_id": sid, "subscription_id": sub, "profile": "default", "payload": payload, "seq": seq}),
    }
}
