//! Held Reload, Retry, and inactive Screen tab clicks stay bound to their painted viewer.
use super::super::super::super::super as bs_mod;
use super::super::*;
use crate::right_panel::{self, Tool};
use gpui::{
    FocusHandle, Focusable, Keystroke, Modifiers, MouseButton, MouseUpEvent, PlatformInput, Point,
};
use wings_ui::Theme;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Info {
    mode: pane::RightPaneMode,
    profile: Option<String>,
    route: Option<String>,
    viewer_gen: u64,
    slot_gen: Option<u64>,
    mounted: bool,
    has_error: bool,
    viewer_id: Option<String>,
    front_tool: Option<Tool>,
    has_server: bool,
}

fn missing_webapp() -> PathBuf {
    let path = std::env::temp_dir().join("no-screen-webapp-gesture");
    assert!(!path.exists(), "expected nonexistent webapp path: {path:?}");
    path
}

fn read_bs(ws: &WingsWorkspace) -> Info {
    let bs = &ws.browser_pane.bot_screen;
    let profile = bs.target.as_ref().map(|t| t.profile.clone());
    let viewer_id = profile
        .as_deref()
        .and_then(|p| bs.active_viewer_id_for(p).map(str::to_owned));
    Info {
        mode: ws.browser_pane.mode,
        profile,
        route: bs.target.as_ref().map(|t| t.route.clone()),
        viewer_gen: bs.viewer_gen,
        slot_gen: bs.host.current_handle().map(|h| h.generation()),
        mounted: bs.host.is_mounted(),
        has_error: bs.has_error(),
        viewer_id,
        front_tool: ws.browser_pane.tools.front(),
        has_server: bs.host.embed_server().is_some(),
    }
}

fn info(win: Win, cx: &TestAppContext) -> Info {
    win.read_with(cx, |ws, _| read_bs(ws)).unwrap()
}

fn open_screen(win: Win, cx: &mut TestAppContext, profile: &str, hosted: bool) {
    win.update(cx, |ws, w, cx| {
        if ws.browser_pane.bot_screen.host.is_mounted() || ws.browser_pane.is_active() {
            pane::close_pane(ws, cx);
        }
        ws.options.webapp_dir = Some(missing_webapp());
        let _ = open_rec(ws, viewer_target(profile, "local", false), w, cx);
        let bs = &mut ws.browser_pane.bot_screen;
        assert!(bs.host.embed_server().is_none());
        if hosted {
            bs.clear_note_for_test();
            bs.mark_ready();
        }
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
}

fn replace_screen(
    ws: &mut WingsWorkspace,
    w: &mut gpui::Window,
    cx: &mut gpui::Context<WingsWorkspace>,
    profile: &str,
    close_first: bool,
    hosted: bool,
    start: bool,
) {
    let target = viewer_target(profile, "local", start);
    if close_first {
        pane::close_pane(ws, cx);
        let _ = open_rec(ws, target, w, cx);
    } else {
        let reused = open_target_with(ws, target, |_, _, _| panic!("reuse host"), w, cx)
            .expect("replace in mounted host");
        assert!(!reused, "replacement must not be a same-slot reveal");
    }
    let bs = &mut ws.browser_pane.bot_screen;
    assert!(bs.host.embed_server().is_none());
    if hosted {
        bs.clear_note_for_test();
        bs.mark_ready();
    }
    cx.notify();
}

fn apply_swap(
    ws: &mut WingsWorkspace,
    w: &mut gpui::Window,
    cx: &mut gpui::Context<WingsWorkspace>,
    kind: &str,
    hosted: bool,
) {
    match kind {
        "reopen" => replace_screen(ws, w, cx, PROFILE, true, hosted, false),
        "switch" => replace_screen(ws, w, cx, "alpha", false, hosted, false),
        "aba" => {
            replace_screen(ws, w, cx, "alpha", false, hosted, false);
            replace_screen(ws, w, cx, PROFILE, false, hosted, false);
        }
        "start_toggle" => replace_screen(ws, w, cx, PROFILE, false, hosted, true),
        "bridge_open" => {
            let payload = json!({
                "type": "guest.bridge",
                "payload": {
                    "id": "gesture-swap",
                    "method": "host.openWorkspace",
                    "args": ["hermes-bots:screen:alpha", {"surface": "tool-panel", "title": "Alpha"}]
                }
            })
            .to_string();
            process_own_bridge(ws, PORTAL_BRIDGE_HANDLER, &payload, w, cx);
            assert!(ws.browser_pane.bot_screen.host.embed_server().is_none());
            cx.notify();
        }
        "external_reload" => bs_mod::reload(ws, w, cx),
        "close_only" => pane::close_pane(ws, cx),
        "to_browser" => crate::workspace_keys_extra::toggle_browser_pane(ws, w, cx),
        _ => unreachable!("unknown swap kind: {kind}"),
    }
}

fn pt_of(v: &mut VisualTestContext, sel: &'static str) -> Point<gpui::Pixels> {
    v.debug_bounds(sel).expect(sel).center()
}
fn down(v: &mut VisualTestContext, pt: Point<gpui::Pixels>) {
    v.simulate_mouse_down(pt, MouseButton::Left, Modifiers::none());
}
fn release(v: &mut VisualTestContext, pt: Point<gpui::Pixels>, cx: &mut TestAppContext) {
    v.simulate_mouse_up(pt, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}
fn click(v: &mut VisualTestContext, pt: Point<gpui::Pixels>, cx: &mut TestAppContext) {
    v.simulate_click(pt, Modifiers::none());
    cx.run_until_parked();
}

fn dispatch_up(w: &mut gpui::Window, app: &mut gpui::App, position: Point<gpui::Pixels>) {
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
            click_count: 1,
        }),
        app,
    );
}

fn focused(win: Win, cx: &mut TestAppContext) -> Option<FocusHandle> {
    win.update(cx, |_, w, cx| w.focused(cx)).unwrap()
}

fn focus_pair(pair: &Pair, cx: &mut TestAppContext) -> [Option<FocusHandle>; 2] {
    [focused(pair.a, cx), focused(pair.b, cx)]
}

fn focus_composers(pair: &Pair, cx: &mut TestAppContext) -> Option<FocusHandle> {
    for win in [pair.a, pair.b] {
        win.update(cx, |ws, w, cx| {
            let h = ws.composer_input.focus_handle(cx);
            w.focus(&h, cx);
        })
        .unwrap();
    }
    cx.run_until_parked();
    focused(pair.a, cx)
}

fn proj_pair(pair: &Pair, cx: &TestAppContext) -> [usize; 2] {
    [projections(pair.a, cx), projections(pair.b, cx)]
}

fn mint(pair: &mut Pair, cx: &mut TestAppContext, req_id: &str, vid: &str) {
    let rpc_id = pair.observe(cx, req_id, None);
    pair.result(cx, rpc_id, observed(vid));
    assert_eq!(pair.vid(cx).as_deref(), Some(vid));
    pair.quiet();
}

fn open_tool(win: Win, cx: &mut TestAppContext, tool: Tool) {
    win.update(cx, |ws, w, cx| right_panel::open(ws, tool, w, cx))
        .unwrap();
    cx.run_until_parked();
}

fn retry_center(v: &mut VisualTestContext) -> Point<gpui::Pixels> {
    let card = v.debug_bounds("bot-screen-fallback").unwrap();
    let pt = gpui::point(card.center().x, card.bottom() - px(12.0));
    v.debug_bounds("bot-screen-retry").map_or(pt, |b| {
        assert!(b.contains(&pt), "retry {b:?} missed {pt:?}");
        b.center()
    })
}

fn tab_body(v: &mut VisualTestContext, t: &'static str, c: &'static str) -> Point<gpui::Pixels> {
    let tab = v.debug_bounds(t).expect(t);
    let close = v.debug_bounds(c).expect(c);
    let pt = gpui::point((tab.origin.x + close.origin.x) * 0.5, tab.center().y);
    assert!(tab.contains(&pt) && !close.contains(&pt));
    pt
}
fn tab_body_center(v: &mut VisualTestContext) -> Point<gpui::Pixels> {
    tab_body(v, "tool-tab-screen", "tool-tab-screen-close")
}

fn flip_theme(ws: &mut WingsWorkspace, cx: &mut gpui::Context<WingsWorkspace>) {
    ws.theme = if ws.theme == Theme::dark() {
        Theme::light()
    } else {
        Theme::dark()
    };
    cx.notify();
}

fn swap_and_maybe_release(
    vb: &mut VisualTestContext,
    pt: Point<gpui::Pixels>,
    g0: u64,
    kind: &str,
    hosted: bool,
    repaint: bool,
) -> Info {
    let mut mid = None;
    vb.update(|w, app| {
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        root.update(app, |ws, cx| {
            apply_swap(ws, w, cx, kind, hosted);
            let cur = read_bs(ws);
            assert_ne!(cur.viewer_gen, g0, "repaint={repaint} kind={kind}");
            mid = Some(cur);
        });
        if !repaint {
            dispatch_up(w, app, pt);
        }
    });
    mid.unwrap()
}

fn assert_unchanged(
    pair: &mut Pair,
    cx: &mut TestAppContext,
    a0: &Info,
    snap: &[WindowState; 2],
    foc: &[Option<FocusHandle>; 2],
    proj: [usize; 2],
    ctx: &str,
) {
    assert_eq!(&info(pair.a, cx), a0, "{ctx}");
    assert_eq!(&pair.snapshot(cx), snap, "{ctx}");
    assert_eq!(&focus_pair(pair, cx), foc, "{ctx}");
    assert_eq!(proj_pair(pair, cx), proj, "{ctx}");
    pair.quiet();
}

fn setup_pair(cx: &mut TestAppContext, front: Front, tag: &str) -> (Pair, Info, VisualTestContext) {
    let pair = Pair::new(cx, front);
    pair.edit(pair.a, cx, &format!("A {tag}"));
    pair.edit(pair.b, cx, &format!("B {tag}"));
    open_screen(pair.a, cx, PROFILE, true);
    let a0 = info(pair.a, cx);
    let vb = VisualTestContext::from_window(pair.b.into(), cx);
    (pair, a0, vb)
}

fn run_reload_suite(cx: &mut TestAppContext, repaint: bool) {
    let (mut pair, a0, mut vb) = setup_pair(cx, Front::Sibling, "reload draft");

    // Positive control: fresh click reloads once.
    open_screen(pair.b, cx, PROFILE, true);
    let b0 = info(pair.b, cx);
    let snap0 = pair.snapshot(cx);
    let rpt = vb
        .debug_bounds("bot-screen-reload")
        .expect("reload")
        .center();
    click(&mut vb, rpt, cx);
    let after = info(pair.b, cx);
    assert_eq!(after.viewer_gen, b0.viewer_gen + 2);
    assert_ne!(after.slot_gen, b0.slot_gen);
    assert!(after.has_error && !after.has_server);
    assert_eq!(info(pair.a, cx), a0);
    assert_eq!(pair.snapshot(cx), snap0);
    pair.quiet();

    // Same-viewer redraw, reveal, same-slot reopen, and observe renewal keep Reload working.
    open_screen(pair.b, cx, PROFILE, true);
    mint(&mut pair, cx, "rel-m1", "v1");
    let g0 = info(pair.b, cx).viewer_gen;
    let rpt = pt_of(&mut vb, "bot-screen-reload");
    down(&mut vb, rpt);
    pair.b
        .update(cx, |ws, w, cx| {
            flip_theme(ws, cx);
            let target = ws.browser_pane.bot_screen.target.clone().unwrap();
            ws.browser_pane.bot_screen.reveal_active(&target.pane_id);
            let reused = open_target_with(ws, target, |_, _, _| panic!("reuse"), w, cx).unwrap();
            assert!(reused);
        })
        .unwrap();
    pair.edit(pair.a, cx, "A reload draft 2");
    let renew = pair.observe(cx, "rel-m2", Some("v1"));
    pair.result(cx, renew, observed("v2"));
    assert_eq!(info(pair.b, cx).viewer_gen, g0);
    assert_eq!(pt_of(&mut vb, "bot-screen-reload"), rpt);
    release(&mut vb, rpt, cx);
    assert_eq!(info(pair.b, cx).viewer_gen, g0 + 2);
    assert_eq!(info(pair.a, cx), a0);
    pair.quiet();

    let cases: &[(&str, bool)] = if repaint {
        &[
            ("reopen", true),
            ("switch", true),
            ("aba", true),
            ("start_toggle", true),
            ("bridge_open", false),
            ("external_reload", false),
        ]
    } else {
        &[
            ("reopen", true),
            ("switch", true),
            ("aba", true),
            ("start_toggle", true),
            ("bridge_open", false),
            ("external_reload", false),
            ("close_only", false),
        ]
    };
    for &(kind, hosted) in cases {
        open_screen(pair.b, cx, PROFILE, true);
        let foc_a = focus_composers(&pair, cx);
        let (g0, rpt) = (
            info(pair.b, cx).viewer_gen,
            pt_of(&mut vb, "bot-screen-reload"),
        );
        let (snap, proj) = (pair.snapshot(cx), proj_pair(&pair, cx));

        down(&mut vb, rpt);
        let foc = focus_pair(&pair, cx);
        assert_eq!(foc[0], foc_a);
        let mid = swap_and_maybe_release(&mut vb, rpt, g0, kind, hosted, repaint);
        if repaint {
            cx.run_until_parked();
            if hosted {
                assert!(vb.debug_bounds("bot-screen-hosted-surface").is_some());
                assert!(vb.debug_bounds("bot-screen-fallback").is_none());
            }
            assert_eq!(pt_of(&mut vb, "bot-screen-reload"), rpt);
            vb.simulate_mouse_up(rpt, MouseButton::Left, Modifiers::none());
        }
        cx.run_until_parked();
        let ctx = format!("reload repaint={repaint} kind={kind}");
        assert_eq!(info(pair.b, cx), mid, "{ctx}");
        assert_unchanged(&mut pair, cx, &a0, &snap, &foc, proj, &ctx);

        if kind != "close_only" {
            click(&mut vb, rpt, cx);
            let reloaded = info(pair.b, cx);
            assert_eq!(reloaded.viewer_gen, mid.viewer_gen + 2, "{repaint} {kind}");
            assert_ne!(reloaded.slot_gen, mid.slot_gen, "{repaint} {kind}");
            assert_eq!(info(pair.a, cx), a0);
            assert_eq!(pair.snapshot(cx), snap);
            pair.quiet();
        }
    }
}

fn run_retry_suite(cx: &mut TestAppContext, repaint: bool) {
    let (mut pair, a0, mut vb) = setup_pair(cx, Front::Same, "retry draft");

    // Positive control: fresh click reloads once.
    open_screen(pair.b, cx, PROFILE, false);
    let b0 = info(pair.b, cx);
    let pt = retry_center(&mut vb);
    let snap0 = pair.snapshot(cx);
    click(&mut vb, pt, cx);
    assert_eq!(info(pair.b, cx).viewer_gen, b0.viewer_gen + 2);
    assert_ne!(info(pair.b, cx).slot_gen, b0.slot_gen);
    assert_eq!(info(pair.a, cx), a0);
    assert_eq!(pair.snapshot(cx), snap0);
    pair.quiet();

    // Same-viewer redraw in fallback keeps Retry working.
    open_screen(pair.b, cx, PROFILE, false);
    let g0 = info(pair.b, cx).viewer_gen;
    let pt = retry_center(&mut vb);
    down(&mut vb, pt);
    pair.b.update(cx, |ws, _, cx| flip_theme(ws, cx)).unwrap();
    pair.edit(pair.a, cx, "A retry draft 2");
    cx.run_until_parked();
    assert_eq!(info(pair.b, cx).viewer_gen, g0);
    assert_eq!(retry_center(&mut vb), pt);
    release(&mut vb, pt, cx);
    assert_eq!(info(pair.b, cx).viewer_gen, g0 + 2);
    pair.quiet();

    let cases: &[(&str, bool)] = if repaint {
        &[
            ("switch", false),
            ("reopen", false),
            ("aba", false),
            ("external_reload", false),
        ]
    } else {
        &[
            ("switch", true),
            ("switch", false),
            ("reopen", true),
            ("reopen", false),
            ("aba", false),
            ("close_only", false),
        ]
    };
    for &(kind, hosted) in cases {
        open_screen(pair.b, cx, PROFILE, false);
        let foc_a = focus_composers(&pair, cx);
        let (g0, pt) = (info(pair.b, cx).viewer_gen, retry_center(&mut vb));
        let (snap, proj) = (pair.snapshot(cx), proj_pair(&pair, cx));

        down(&mut vb, pt);
        let foc = focus_pair(&pair, cx);
        assert_eq!(foc[0], foc_a);
        let mid = swap_and_maybe_release(&mut vb, pt, g0, kind, hosted, repaint);
        if repaint {
            cx.run_until_parked();
            assert_eq!(retry_center(&mut vb), pt);
            vb.simulate_mouse_up(pt, MouseButton::Left, Modifiers::none());
        }
        cx.run_until_parked();
        let ctx = format!("retry repaint={repaint} kind={kind} hosted={hosted}");
        assert_eq!(info(pair.b, cx), mid, "{ctx}");
        assert_unchanged(&mut pair, cx, &a0, &snap, &foc, proj, &ctx);

        if kind != "close_only" {
            let fresh_pt = if hosted {
                pt_of(&mut vb, "bot-screen-reload")
            } else {
                retry_center(&mut vb)
            };
            click(&mut vb, fresh_pt, cx);
            assert_eq!(info(pair.b, cx).viewer_gen, mid.viewer_gen + 2);
            assert_eq!(info(pair.a, cx), a0);
            assert_eq!(pair.snapshot(cx), snap);
            pair.quiet();
        }
    }
}

fn run_tab_select_suite(cx: &mut TestAppContext, repaint: bool) {
    let (mut pair, a0, mut vb) = setup_pair(cx, Front::Same, "tab draft");

    // Positive control: clicking inactive Screen tab body selects Screen.
    open_screen(pair.b, cx, PROFILE, true);
    open_tool(pair.b, cx, Tool::Artifact);
    let pt = tab_body_center(&mut vb);
    let snap0 = pair.snapshot(cx);
    click(&mut vb, pt, cx);
    assert_eq!(info(pair.b, cx).front_tool, None);
    assert!(vb.debug_bounds("bot-screen-toolbar").is_some());
    assert_eq!(pair.snapshot(cx), snap0);
    pair.quiet();

    // Same-viewer redraw while inactive keeps tab body select working.
    open_screen(pair.b, cx, PROFILE, true);
    open_tool(pair.b, cx, Tool::Artifact);
    let g0 = info(pair.b, cx).viewer_gen;
    let pt = tab_body_center(&mut vb);
    down(&mut vb, pt);
    pair.b
        .update(cx, |ws, _, cx| {
            flip_theme(ws, cx);
            let pane_id = ws
                .browser_pane
                .bot_screen
                .target
                .as_ref()
                .unwrap()
                .pane_id
                .clone();
            ws.browser_pane.bot_screen.reveal_active(&pane_id);
        })
        .unwrap();
    pair.edit(pair.a, cx, "A tab draft 2");
    cx.run_until_parked();
    assert_eq!(info(pair.b, cx).viewer_gen, g0);
    assert_eq!(tab_body_center(&mut vb), pt);
    release(&mut vb, pt, cx);
    assert_eq!(info(pair.b, cx).front_tool, None);
    assert!(vb.debug_bounds("bot-screen-toolbar").is_some());
    pair.quiet();

    let cases: &[&str] = if repaint {
        &["reopen", "switch", "aba", "bridge_open"]
    } else {
        &[
            "reopen",
            "switch",
            "aba",
            "bridge_open",
            "close_only",
            "to_browser",
        ]
    };
    for &kind in cases {
        open_screen(pair.b, cx, PROFILE, true);
        open_tool(pair.b, cx, Tool::Artifact);
        let foc_a = focus_composers(&pair, cx);
        assert!(vb.debug_bounds("bot-screen-toolbar").is_none());
        let (g0, pt) = (info(pair.b, cx).viewer_gen, tab_body_center(&mut vb));
        let (snap, proj) = (pair.snapshot(cx), proj_pair(&pair, cx));

        down(&mut vb, pt);
        let foc = focus_pair(&pair, cx);
        assert_eq!(foc[0], foc_a);
        let hosted = kind != "bridge_open";
        let mut mid = swap_and_maybe_release(&mut vb, pt, g0, kind, hosted, repaint);
        let mut proj_want = proj;
        if repaint {
            cx.run_until_parked();
            if matches!(kind, "reopen" | "aba") {
                mint(&mut pair, cx, "tab-v2", "v2");
                mid = info(pair.b, cx);
                proj_want = proj_pair(&pair, cx);
                assert_eq!(mid.viewer_id.as_deref(), Some("v2"));
            }
            assert_eq!(tab_body_center(&mut vb), pt);
            vb.simulate_mouse_up(pt, MouseButton::Left, Modifiers::none());
        }
        cx.run_until_parked();
        let after = info(pair.b, cx);
        assert_eq!(after, mid, "tab repaint={repaint} kind={kind}");
        if kind != "to_browser" {
            assert_eq!(after.front_tool, Some(Tool::Artifact), "{repaint} {kind}");
            assert!(
                vb.debug_bounds("bot-screen-toolbar").is_none(),
                "{repaint} {kind}"
            );
        }
        if kind != "to_browser" {
            let ctx = format!("tab repaint={repaint} kind={kind}");
            assert_unchanged(&mut pair, cx, &a0, &snap, &foc, proj_want, &ctx);
        } else {
            assert_eq!(info(pair.a, cx), a0);
            pair.quiet();
        }

        if !matches!(kind, "close_only" | "to_browser") {
            click(&mut vb, pt, cx);
            assert_eq!(info(pair.b, cx).front_tool, None, "{repaint} {kind}");
            assert!(
                vb.debug_bounds("bot-screen-toolbar").is_some(),
                "{repaint} {kind}"
            );
            assert_eq!(info(pair.b, cx).viewer_id, mid.viewer_id);
            pair.quiet();
        }
    }
}

#[gpui::test]
fn reload_before_repaint(cx: &mut TestAppContext) {
    run_reload_suite(cx, false);
}
#[gpui::test]
fn reload_after_repaint(cx: &mut TestAppContext) {
    run_reload_suite(cx, true);
}
#[gpui::test]
fn retry_before_repaint(cx: &mut TestAppContext) {
    run_retry_suite(cx, false);
}
#[gpui::test]
fn retry_after_repaint(cx: &mut TestAppContext) {
    run_retry_suite(cx, true);
}
#[gpui::test]
fn tab_select_before_repaint(cx: &mut TestAppContext) {
    run_tab_select_suite(cx, false);
}
#[gpui::test]
fn tab_select_after_repaint(cx: &mut TestAppContext) {
    run_tab_select_suite(cx, true);
}

#[gpui::test]
fn reload_preserves_viewer_id_and_projections(cx: &mut TestAppContext) {
    let (mut pair, a0, mut vb) = setup_pair(cx, Front::Same, "obs");
    // Before repaint: reopen, clear fallback, seed v2 synchronously, release in same update.
    open_screen(pair.b, cx, PROFILE, true);
    mint(&mut pair, cx, "obs-pre", "v1");
    let rpt = pt_of(&mut vb, "bot-screen-reload");
    let snap = pair.snapshot(cx);
    down(&mut vb, rpt);
    let foc = focus_pair(&pair, cx);
    let proj_a0 = projections(pair.a, cx);
    let mut mid_pre = None;
    let mut proj_b_pre = 0;
    vb.update(|w, app| {
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        root.update(app, |ws, cx| {
            apply_swap(ws, w, cx, "reopen", true);
            let h = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
            let args = vec![
                json!("display.observe"),
                json!({"profile": PROFILE, "viewer_id": "v2"}),
            ];
            let msg = PortalBridgeFromWeb::BridgeCall {
                id: "obs-pre-2".into(),
                method: BOT_SCREEN_RPC_METHOD.into(),
                args,
            };
            assert!(try_dispatch_unguarded(
                ws,
                &msg,
                h.surface(),
                h.generation(),
                w,
                cx
            ));
            let cur = read_bs(ws);
            assert_eq!(cur.viewer_id.as_deref(), Some("v2"));
            mid_pre = Some(cur);
            let st = ws.live.project_cache.stats;
            proj_b_pre = st.sidebar_hits + st.sidebar_misses;
        });
        dispatch_up(w, app, rpt);
    });
    assert!(
        matches!(pair.home.try_recv(), Ok(Command::Rpc { method, .. }) if method == "display.observe")
    );
    cx.run_until_parked();
    assert_eq!(info(pair.b, cx), mid_pre.unwrap(), "vid-pre");
    assert_unchanged(
        &mut pair,
        cx,
        &a0,
        &snap,
        &foc,
        [proj_a0, proj_b_pre],
        "vid-pre",
    );
    for kind in ["reopen", "aba"] {
        open_screen(pair.b, cx, PROFILE, true);
        mint(&mut pair, cx, "obs-1", "v1");
        let _ = focus_composers(&pair, cx);
        let rpt = pt_of(&mut vb, "bot-screen-reload");
        let snap = pair.snapshot(cx);
        down(&mut vb, rpt);
        let foc = focus_pair(&pair, cx);
        pair.b
            .update(cx, |ws, w, cx| apply_swap(ws, w, cx, kind, true))
            .unwrap();
        cx.run_until_parked();
        mint(&mut pair, cx, "obs-2", "v2");
        let mid = info(pair.b, cx);
        let proj = proj_pair(&pair, cx);
        assert_eq!(mid.viewer_id.as_deref(), Some("v2"));
        assert_eq!(pt_of(&mut vb, "bot-screen-reload"), rpt);
        release(&mut vb, rpt, cx);
        assert_eq!(info(pair.b, cx), mid, "{kind}");
        assert_unchanged(&mut pair, cx, &a0, &snap, &foc, proj, kind);
        // One fresh click reloads and drops v2 once.
        click(&mut vb, rpt, cx);
        assert_eq!(info(pair.b, cx).viewer_gen, mid.viewer_gen + 2, "{kind}");
        assert_eq!(info(pair.b, cx).viewer_id, None, "{kind}");
        assert_eq!(proj_pair(&pair, cx), [proj[0], proj[1] + 1], "{kind}");
        assert_eq!(info(pair.a, cx), a0, "{kind}");
        pair.quiet();
    }
}

fn check_simultaneous_reload(cx: &mut TestAppContext, front: Front) {
    let mut pair = Pair::new(cx, front);
    pair.edit(pair.a, cx, "A sim");
    pair.edit(pair.b, cx, "B sim");
    let mut va = VisualTestContext::from_window(pair.a.into(), cx);
    let mut vb = VisualTestContext::from_window(pair.b.into(), cx);
    for repaint in [false, true] {
        open_screen(pair.a, cx, PROFILE, true);
        open_screen(pair.b, cx, PROFILE, true);
        let top = info(pair.a, cx).viewer_gen.max(info(pair.b, cx).viewer_gen);
        for win in [pair.a, pair.b] {
            win.update(cx, |ws, _, _| ws.browser_pane.bot_screen.viewer_gen = top)
                .unwrap();
        }
        pair.a.update(cx, |_, _, cx| cx.notify()).unwrap();
        pair.b.update(cx, |_, _, cx| cx.notify()).unwrap();
        cx.run_until_parked();
        let a0 = info(pair.a, cx);
        let pt_a = pt_of(&mut va, "bot-screen-reload");
        let pt_b = pt_of(&mut vb, "bot-screen-reload");
        down(&mut va, pt_a);
        down(&mut vb, pt_b);
        pair.front(pair.a, cx);
        let snap = pair.snapshot(cx);
        let proj = proj_pair(&pair, cx);
        let mut mid_b = None;
        vb.update(|w, app| {
            let root = w.root::<WingsWorkspace>().flatten().unwrap();
            root.update(app, |ws, cx| {
                replace_screen(ws, w, cx, "alpha", false, true, false);
                mid_b = Some(read_bs(ws));
            });
            if !repaint {
                dispatch_up(w, app, pt_b);
            }
        });
        let mid_b = mid_b.unwrap();
        if repaint {
            cx.run_until_parked();
            vb.simulate_mouse_up(pt_b, MouseButton::Left, Modifiers::none());
        }
        cx.run_until_parked();
        assert_eq!(info(pair.b, cx), mid_b);
        assert_eq!(info(pair.a, cx), a0);
        assert_eq!(pair.snapshot(cx), snap);
        assert_eq!(proj_pair(&pair, cx), proj);
        pair.quiet();
        // Releasing A's held Reload reloads only A; B stays intact.
        release(&mut va, pt_a, cx);
        assert_eq!(info(pair.a, cx).viewer_gen, a0.viewer_gen + 2);
        assert_eq!(info(pair.b, cx), mid_b);
        assert_eq!(pair.snapshot(cx), snap);
        pair.quiet();
    }
    // Ordinary controls: Files/Overview tab selection, toolbar Close, and secondary-w.
    open_screen(pair.b, cx, PROFILE, true);
    open_tool(pair.b, cx, Tool::Files);
    let scr_pt = tab_body_center(&mut vb);
    click(&mut vb, scr_pt, cx);
    assert_eq!(info(pair.b, cx).front_tool, None);
    let files_pt = tab_body(&mut vb, "tool-tab-files", "tool-tab-files-close");
    click(&mut vb, files_pt, cx);
    assert_eq!(info(pair.b, cx).front_tool, Some(Tool::Files));
    let ov_pt = pt_of(&mut vb, "tool-tab-overview");
    click(&mut vb, ov_pt, cx);
    assert_eq!(info(pair.b, cx).mode, pane::RightPaneMode::Closed);
    open_screen(pair.b, cx, PROFILE, true);
    let close_pt = pt_of(&mut vb, "bot-screen-close");
    click(&mut vb, close_pt, cx);
    assert_eq!(info(pair.b, cx).mode, pane::RightPaneMode::Closed);
    open_screen(pair.b, cx, PROFILE, true);
    let os = pair.b.read_with(cx, |_, cx| cx.platform_info().os).unwrap();
    let tb_pt = pt_of(&mut vb, "bot-screen-toolbar");
    vb.simulate_mouse_move(tb_pt, None, Modifiers::none());
    pair.b
        .update(cx, |ws, w, cx| w.focus(&ws.focus.clone(), cx))
        .unwrap();
    vb.dispatch_keystroke(
        pair.b.into(),
        Keystroke::parse_with_os("secondary-w", os).unwrap(),
    );
    cx.run_until_parked();
    assert_eq!(info(pair.b, cx).mode, pane::RightPaneMode::Closed);
    pair.quiet();
}

#[gpui::test]
fn simultaneous_reload_same_front(cx: &mut TestAppContext) {
    check_simultaneous_reload(cx, Front::Same);
}
#[gpui::test]
fn simultaneous_reload_sibling_front(cx: &mut TestAppContext) {
    check_simultaneous_reload(cx, Front::Sibling);
}
#[gpui::test]
fn simultaneous_reload_remote_front(cx: &mut TestAppContext) {
    check_simultaneous_reload(cx, Front::Remote);
}
