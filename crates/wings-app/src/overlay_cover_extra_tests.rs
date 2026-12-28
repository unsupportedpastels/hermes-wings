use super::*;

fn mount_secondary_spy(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> VisLog {
    let log = VisLog::default();
    let log_c = log.clone();
    win.update(vcx, |ws, w, cx| {
        let mut wvh = WebViewHost::new();
        let bhost = BrowserHost::recording(Default::default(), Default::default(), None);
        let spy = Spy(
            RecordingWebView::new(&WebViewConfig::default(), bhost),
            log_c,
        );
        wvh.ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(spy), None)))
            .unwrap();
        let wid = w.window_handle().window_id();
        ws.secondary.window_id = Some(wid);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            let slot = g.slot_for_window_mut(wid);
            slot.host = wvh;
            slot.meta.owner_host = Some(ws.secondary.host_id);
            slot.meta.owner_window = Some(wid);
        });
        ws.shell.select_nav(NavDestination::Settings);
        cx.notify();
    })
    .unwrap();
    draw(win, vcx);
    log
}

fn mount_browser_spy(ws: &mut Ws, cx: &mut Context<Ws>) -> VisLog {
    let log = VisLog::default();
    let log_c = log.clone();
    let out = open_link_with(
        ws,
        "https://example.invalid",
        false,
        move |cfg, opts, bhost| {
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            Ok((Box::new(Spy(rec, log_c.clone())), None))
        },
        |_| Ok(()),
        cx,
    );
    assert!(matches!(out, OpenLinkOutcome::OpenedInApp(_)));
    cx.notify();
    log
}

#[gpui::test]
fn overlay_cover_child_windows_kind_a(cx: &mut TestAppContext) {
    // 1. Secondary embedded page (Settings, child-window backend: above GPUI on Win/Linux)
    let (win, mut vcx, tab_id) = open_win(cx, 1200.0, true);
    let sec_log = mount_secondary_spy(win, &mut vcx);
    let mut sec_failed = Vec::new();
    let mut sec_not_opened = Vec::new();
    // Note: `image_lightbox` / `image_lightbox.menu` are cleared by `clear_if_stale` when
    // `!active_nav.is_native()` (`image_lightbox.rs:678`), so they cannot coexist with `Settings`.
    for &name in &[
        "switcher",
        "shell.command_palette",
        "shell.chip_menu_paired",
        "shell.tab_context_menu",
        "shell.tab_chat",
        "group_chats.create",
        "live.error_report",
        "live.folder_picker",
        "right_panel.files_menu",
        "browser_pane.more_menu",
        "live.chip_menu",
        "transcript.embed_menu",
        "ui.field_menu",
        "device_consent",
        "toasts_need_room",
    ] {
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, true)
        })
        .unwrap();
        draw(win, &mut vcx);
        let opened = win
            .update(&mut vcx, |ws, w, cx| is_overlay_open(ws, w, cx, name))
            .unwrap();
        if !opened {
            sec_not_opened.push(name);
            continue;
        }
        let hidden = sec_log.last() == Some(false);
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, false)
        })
        .unwrap();
        draw(win, &mut vcx);
        let shown = sec_log.last() == Some(true);
        if !(hidden && shown) {
            eprintln!("FAIL_A secondary {name} h={hidden} s={shown}");
            sec_failed.push(format!("{name}(h={hidden},s={shown})"));
        }
    }
    // Note: shell.guidance intentionally navigates back to Chats (`guidance_glue.rs:293`).
    win.update(&mut vcx, |ws, w, cx| {
        toggle_overlay(ws, w, cx, &tab_id, "shell.guidance", true)
    })
    .unwrap();
    draw(win, &mut vcx);
    if sec_log.last() != Some(false) {
        sec_failed.push("shell.guidance(h=false)".into());
    }
    win.update(&mut vcx, |ws, w, cx| {
        toggle_overlay(ws, w, cx, &tab_id, "shell.guidance", false);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    close_win(win, vcx);

    // 2. Browser panel (right rail, child-window backend) + left-sidebar no-flicker
    let (win, mut vcx, tab_id) = open_win(cx, 1200.0, true);
    let bp_log = win
        .update(&mut vcx, |ws, _, cx| mount_browser_spy(ws, cx))
        .unwrap();
    draw(win, &mut vcx);
    assert_eq!(bp_log.last(), Some(true), "browser pane starts visible");
    let mut bp_failed = Vec::new();
    let mut bp_not_opened = Vec::new();
    // Note: `toasts_need_room` suppresses non-question toasts while an approval card is waiting
    // (`toast_deck.rs:115`); it is verified separately below after clearing pending approvals.
    for &name in &[
        "switcher",
        "shell.command_palette",
        "shell.chip_menu_paired",
        "shell.tab_context_menu",
        "shell.tab_chat",
        "shell.empty_menu",
        "shell.guidance",
        "group_chats.create",
        "right_panel.files_menu",
        "browser_pane.more_menu",
        "image_lightbox",
        "image_lightbox.menu",
        "transcript.embed_menu",
        "transcript.reaction_picker",
        "ui.field_menu",
        "device_consent",
    ] {
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, true)
        })
        .unwrap();
        draw(win, &mut vcx);
        if !win
            .update(&mut vcx, |ws, w, cx| is_overlay_open(ws, w, cx, name))
            .unwrap()
        {
            bp_not_opened.push(name);
            continue;
        }
        let hidden = bp_log.last() == Some(false);
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, false)
        })
        .unwrap();
        draw(win, &mut vcx);
        let shown = bp_log.last() == Some(true);
        if !(hidden && shown) {
            eprintln!("FAIL_A browser_pane {name} h={hidden} s={shown}");
            bp_failed.push(format!("{name}(h={hidden},s={shown})"));
        }
    }
    // `toasts_need_room` on browser pane (with no pending approval suppressing the toast deck).
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(tab) = g.0.tabs.first_mut() {
                tab.chat.questions.clear();
            }
        });
        ws.project_client_now(cx);
        toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", true);
    })
    .unwrap();
    draw(win, &mut vcx);
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts_need_room())
            .unwrap(),
        "toast should need room once no approval covers the deck"
    );
    if bp_log.last() != Some(false) {
        bp_failed.push("toasts_need_room(h=false)".into());
    }
    win.update(&mut vcx, |ws, w, cx| {
        toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", false);
    })
    .unwrap();
    draw(win, &mut vcx);
    assert_eq!(bp_log.last(), Some(true));

    // Left-sidebar menu must NOT blank the Browser panel on a 1200px window.
    bp_log.clear();
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(
            SidebarAction::OpenContextMenu {
                session_id: "s1".into(),
                pinned: false,
                anchor: point(px(16.0), px(120.0)),
            },
            w,
            cx,
        );
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    let bp_left_blank = bp_log.saw_false();
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.context_menu = None;
        cx.notify();
    })
    .unwrap();
    close_win(win, vcx);

    // 3. Free-tier challenge modal (child-window backend: above GPUI on Win/Linux)
    let (win, mut vcx, tab_id) = open_win(cx, 1200.0, true);
    wings_webview::guards::opt_in_recording_backend();
    let payload = json!({
        "type": "free_tier.challenge",
        "profile": "default",
        "payload": {
            "type": "browser",
            "url": "https://portal.nousresearch.com/challenge/abc#interactive",
            "required": true
        }
    });
    win.update(&mut vcx, |ws, w, cx| {
        crate::free_tier_check::from_event(ws, &payload, w, cx);
    })
    .unwrap();
    vcx.executor().advance_clock(Duration::from_millis(600));
    draw(win, &mut vcx);
    let ft_vis = |win: WindowHandle<Ws>, vcx: &mut VisualTestContext| {
        win.read_with(vcx, |ws, _| ws.live.free_tier_check.placed_visible())
            .unwrap()
    };
    assert_eq!(
        ft_vis(win, &mut vcx),
        Some(true),
        "free_tier_check must not hide itself"
    );
    let mut ft_failed = Vec::new();
    for &name in &[
        "shell.command_palette",
        "switcher",
        "image_lightbox",
        "ui.field_menu",
        "device_consent",
        "toasts_need_room",
    ] {
        win.update(&mut vcx, |ws, w, cx| {
            if name == "toasts_need_room" {
                cx.update_global::<Pcg, _>(|g, _| {
                    if let Some(tab) = g.0.tabs.first_mut() {
                        tab.chat.questions.clear();
                    }
                });
                ws.project_client_now(cx);
            }
            toggle_overlay(ws, w, cx, &tab_id, name, true)
        })
        .unwrap();
        draw(win, &mut vcx);
        assert!(
            win.update(&mut vcx, |ws, w, cx| is_overlay_open(ws, w, cx, name))
                .unwrap(),
            "free_tier_check overlay {name} failed to open"
        );
        let hidden = ft_vis(win, &mut vcx) == Some(false);
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, false)
        })
        .unwrap();
        draw(win, &mut vcx);
        let shown = ft_vis(win, &mut vcx) == Some(true);
        if !(hidden && shown) {
            eprintln!("FAIL_A free_tier_check {name} h={hidden} s={shown}");
            ft_failed.push(format!("{name}(h={hidden},s={shown})"));
        }
    }
    close_win(win, vcx);

    eprintln!(
        "SUMMARY_A_CHILD sec_no={sec_not_opened:?} bp_no={bp_not_opened:?} sec={sec_failed:?} bp={bp_failed:?} bp_left_blank={bp_left_blank} ft={ft_failed:?}"
    );
    assert!(
        sec_not_opened.is_empty(),
        "secondary not opened: {sec_not_opened:?}"
    );
    assert!(
        bp_not_opened.is_empty(),
        "browser_pane not opened: {bp_not_opened:?}"
    );
    assert!(sec_failed.is_empty(), "secondary gaps: {sec_failed:?}");
    assert!(bp_failed.is_empty(), "browser_pane gaps: {bp_failed:?}");
    assert!(!bp_left_blank, "left sidebar menu blanked browser pane");
    assert!(ft_failed.is_empty(), "free_tier_check gaps: {ft_failed:?}");
}

#[gpui::test]
fn overlay_cover_two_windows_and_inline_preview(cx: &mut TestAppContext) {
    let (w1, mut v1, t1) = open_win(cx, 1200.0, true);
    let (w2, mut v2, _t2) = open_win(cx, 1200.0, false);
    let (l1, l2) = (
        RecordingOverlayLayer::default(),
        RecordingOverlayLayer::default(),
    );
    let (l1r, l2r) = (l1.clone(), l2.clone());
    let mut blogs = Vec::new();
    for (win, vcx, layer) in [(w1, &mut v1, l1), (w2, &mut v2, l2)] {
        let log = win
            .update(vcx, |ws, w, cx| {
                crate::plugin_overlay::attach(ws, Box::new(layer), Rc::new(|_| {}), cx);
                crate::plugin_overlay::handle_message(
                    ws,
                    r#"{"type":"demand","used":true,"activity":true}"#,
                    w,
                    cx,
                );
                mount_browser_spy(ws, cx)
            })
            .unwrap();
        draw(win, vcx);
        blogs.push(log);
    }
    let (b1, b2) = (&blogs[0], &blogs[1]);
    let mut tw_failed = Vec::new();
    for &name in &[
        "shell.chip_menu_paired",
        "browser_pane.more_menu",
        "ui.field_menu",
        "transcript.reaction_picker",
        "device_consent",
    ] {
        w1.update(&mut v1, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &t1, name, true)
        })
        .unwrap();
        draw(w1, &mut v1);
        draw(w2, &mut v2);
        let c1 = l1r.0.borrow().visibility == OverlayVisibility::Covered;
        let s2 = l2r.0.borrow().visibility == OverlayVisibility::Shown;
        let bh1 = b1.last() == Some(false);
        let bs2 = b2.last() == Some(true);
        w1.update(&mut v1, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &t1, name, false)
        })
        .unwrap();
        draw(w1, &mut v1);
        draw(w2, &mut v2);
        let r1 = l1r.0.borrow().visibility == OverlayVisibility::Shown;
        let br1 = b1.last() == Some(true);
        if !(c1 && s2 && bh1 && bs2 && r1 && br1) {
            eprintln!("FAIL_A tw {name} c1={c1} s2={s2} bh1={bh1} bs2={bs2} r1={r1} br1={br1}");
            tw_failed.push(format!(
                "{name}(c1={c1},s2={s2},bh1={bh1},bs2={bs2},r1={r1},br1={br1})"
            ));
        }
    }

    // Inline preview self-exclusion + coverage.
    update_embed_state(|s| s.mode = EmbedMode::Always);
    let yt = detect_embed("https://youtu.be/dQw4w9WgXcQ").expect("yt");
    wings_webview::guards::opt_in_recording_backend();
    w1.update(&mut v1, |ws, w, cx| {
        crate::inline_preview_glue::handle_embed_action(ws, EmbedAction::Load(yt), w, cx);
        ws.sync_inline_preview(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(w1, &mut v1);
    assert!(
        w1.read_with(&v1, |ws, _| ws.is_inline_preview_open())
            .unwrap()
    );
    assert!(
        !w1.read_with(&v1, |ws, _| {
            crate::inline_preview_glue::blocks_inline_preview(ws)
        })
        .unwrap(),
        "inline_preview must not hide itself"
    );
    let mut ip_failed = Vec::new();
    for &name in &[
        "switcher",
        "shell.guidance",
        "right_panel.files_menu",
        "browser_pane.more_menu",
        "shell.chip_menu_paired",
        "shell.tab_chat",
    ] {
        w1.update(&mut v1, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &t1, name, true)
        })
        .unwrap();
        let blocked = w1
            .read_with(&v1, |ws, _| {
                crate::inline_preview_glue::blocks_inline_preview(ws)
            })
            .unwrap();
        if !blocked {
            eprintln!("FAIL_A inline_preview {name} blocked=false");
            ip_failed.push(name);
        }
        w1.update(&mut v1, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &t1, name, false)
        })
        .unwrap();
    }
    close_win(w1, v1);
    close_win(w2, v2);
    eprintln!("SUMMARY_A_TW tw={tw_failed:?} ip={ip_failed:?}");
    assert!(tw_failed.is_empty(), "two-window gaps: {tw_failed:?}");
    assert!(ip_failed.is_empty(), "inline_preview gaps: {ip_failed:?}");
}

#[gpui::test]
fn overlay_cover_native_view_hole_kind_b(cx: &mut TestAppContext) {
    let (win, ws, mut vcx, tab_id) = open_probe_win(cx, 1200.0);
    // Point probe at the center of the main stage (where secondary/plugin_page NativeView sits).
    let stage_rect = Bounds::new(point(px(320.0), px(40.0)), size(px(860.0), px(720.0)));
    let stage_pt = point(px(600.0), px(400.0));
    win.update(&mut vcx, |r, _, cx| {
        r.target.set(Some(stage_rect));
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    let hole_hit = |win: WindowHandle<ProbeRoot>, vcx: &mut VisualTestContext, pt| {
        win.update(vcx, |r, w, _| {
            r.hitbox
                .borrow()
                .as_ref()
                .expect("probe hitbox")
                .is_hovered_at(pt, w)
        })
        .unwrap()
    };
    // Positive control: uncovered hole receives hits.
    assert!(
        hole_hit(win, &mut vcx, stage_pt),
        "positive control: uncovered hole must hit"
    );

    // 1. Overlays with full-viewport backdrop/scrim must occlude arbitrary points over the hole.
    let mut hole_leaks = Vec::new();
    for &name in &[
        "shell.command_palette",
        "switcher",
        "shell.notifications",
        "shell.status_bar_menu",
        "shell.chip_menu_paired",
        "shell.context_usage_panel",
        "shell.tab_menu",
        "shell.tab_context_menu",
        "shell.empty_menu",
        "shell.guidance",
        "rename_modal",
        "delete_modal",
        "group_chats.create",
        "live.error_report",
        "live.folder_picker",
        "image_lightbox",
        "device_consent",
        "composer.modal",
    ] {
        win.update(&mut vcx, |_, w, cx| {
            ws.update(cx, |ws, cx| toggle_overlay(ws, w, cx, &tab_id, name, true))
        })
        .unwrap();
        draw(win, &mut vcx);
        let opened = win
            .update(&mut vcx, |_, w, cx| {
                is_overlay_open(ws.read(cx), w, cx, name)
            })
            .unwrap();
        if !opened {
            eprintln!("WARN_B not_opened {name}");
        } else {
            if name == "shell.context_usage_panel" {
                assert!(
                    vcx.debug_bounds("portal-context-usage-backdrop").is_some(),
                    "expected portal-context-usage-backdrop to mount"
                );
            }
            if hole_hit(win, &mut vcx, stage_pt) {
                eprintln!("FAIL_B hole_won {name} at {stage_pt:?}");
                hole_leaks.push(name);
            }
        }
        win.update(&mut vcx, |_, w, cx| {
            ws.update(cx, |ws, cx| toggle_overlay(ws, w, cx, &tab_id, name, false))
        })
        .unwrap();
        draw(win, &mut vcx);
    }

    // 2. Backdrop-less anchored menus must occlude clicks over their own rendered menu box
    // (while clicks strictly outside the menu box still reach the `NativeView` hitbox).
    for (name, selector, outside_pt) in [
        (
            "right_panel.add_menu",
            "tool-panel-add-menu",
            point(px(400.0), px(400.0)),
        ),
        (
            "browser_pane.more_menu",
            "browser-pane-more-menu",
            point(px(400.0), px(400.0)),
        ),
        (
            "ui.field_menu",
            "field-context-menu",
            point(px(100.0), px(400.0)),
        ),
    ] {
        win.update(&mut vcx, |r, w, cx| {
            r.target.set(Some(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(1200.0), px(800.0)),
            )));
            ws.update(cx, |ws, cx| match name {
                "right_panel.add_menu" => {
                    ws.shell.overview_open = true;
                    RightPanelState::open_menu_for_test(ws, "add", point(px(900.0), px(60.0)), cx);
                    cx.notify();
                }
                "browser_pane.more_menu" => {
                    let _ = mount_browser_spy(ws, cx);
                    toggle_overlay(ws, w, cx, &tab_id, name, true);
                }
                _ => toggle_overlay(ws, w, cx, &tab_id, name, true),
            })
        })
        .unwrap();
        draw(win, &mut vcx);
        let b = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("expected mounted menu {selector} for {name}"));
        let pt = b.center();
        if hole_hit(win, &mut vcx, pt) {
            eprintln!("FAIL_B menu_box_hole_won {name} at {pt:?}");
            hole_leaks.push(name);
        }
        assert!(
            hole_hit(win, &mut vcx, outside_pt),
            "expected backdrop-less menu {name} to leave outside point {outside_pt:?} open to hole"
        );
        win.update(&mut vcx, |_, w, cx| {
            ws.update(cx, |ws, cx| {
                if name == "right_panel.add_menu" {
                    ws.browser_pane.tools.dismiss_menus();
                } else {
                    toggle_overlay(ws, w, cx, &tab_id, name, false);
                }
            })
        })
        .unwrap();
        draw(win, &mut vcx);
    }

    // 3. Toast card must occlude clicks over itself at z_order::TOAST (211).
    // `overlays.rs` attaches `.occlude()` without a `debug_selector`, so compare the bottom-right
    // band before and after pushing a toast to prove newly occluded pixels over the hole.
    win.update(&mut vcx, |r, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(tab) = g.0.tabs.first_mut() {
                tab.chat.questions.clear();
            }
        });
        r.target.set(Some(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(1200.0), px(800.0)),
        )));
        ws.update(cx, |ws, cx| {
            ws.project_client_now(cx);
            cx.notify();
        });
    })
    .unwrap();
    draw(win, &mut vcx);
    let sample_pts = || {
        (450..=1180).step_by(25).flat_map(|x| {
            (620..=780)
                .step_by(15)
                .map(move |y| point(px(x as f32), px(y as f32)))
        })
    };
    let open_before: Vec<_> = sample_pts()
        .filter(|&p| hole_hit(win, &mut vcx, p))
        .collect();
    win.update(&mut vcx, |_, w, cx| {
        ws.update(cx, |ws, cx| {
            toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", true);
        });
    })
    .unwrap();
    draw(win, &mut vcx);
    assert!(
        win.read_with(&vcx, |_, cx| ws.read(cx).shell.toasts_need_room())
            .unwrap(),
        "toast must be active for Kind B occlusion check"
    );
    let newly_occluded = open_before
        .iter()
        .filter(|&&p| !hole_hit(win, &mut vcx, p))
        .count();
    if newly_occluded == 0 {
        eprintln!("FAIL_B toast_card newly_occluded=0");
        hole_leaks.push("toast_card");
    }

    close_win(win, vcx);
    eprintln!("SUMMARY_B hole_leaks={hole_leaks:?}");
    assert!(
        hole_leaks.is_empty(),
        "NativeView hole leaks: {hole_leaks:?}"
    );
}

#[gpui::test]
fn overlay_cover_native_sheet_no_flicker_and_isolated_chip(cx: &mut TestAppContext) {
    let (win, mut vcx, tab_id) = open_win(cx, 1200.0, true);
    win.update(&mut vcx, |ws, w, cx| {
        // Isolated `shell.chip_menu` predicate before `status_menu::sync` clears it.
        crate::status_menu::open(ws, ChipMenuKind::Workspace, (500.0, 740.0), w, cx);
        ws.shell.status_bar_menu = None;
        assert!(any_web_cover(ws, w, cx, WebCover::default()));
        crate::status_menu::close(ws, w, cx);

        // `NATIVE_SHEET_COVER`: macOS `MODAL_CONTENT` (130) `NativeView` sheets must NOT hide
        // behind overlays strictly above 130 or popovers below 120 (avoids flicker).
        for above_or_below in [
            "shell.command_palette",
            "switcher",
            "image_lightbox",
            "sidebar.context_menu",
            "composer.open_menu",
            "shell.notifications",
            "toasts_need_room",
        ] {
            toggle_overlay(ws, w, cx, &tab_id, above_or_below, true);
            assert!(
                !any_native_sheet_cover(ws, cx, INLINE_PREVIEW_SELF),
                "{above_or_below} must not hide macOS NativeView inline_preview sheet"
            );
            assert!(
                !any_native_sheet_cover(ws, cx, FREE_TIER_SELF),
                "{above_or_below} must not hide macOS NativeView free_tier_check sheet"
            );
            toggle_overlay(ws, w, cx, &tab_id, above_or_below, false);
        }

        // Same-tier (`<= 130`) modals, secret prompts, and `device_consent` MUST hide it.
        for same_tier in [
            "rename_modal",
            "delete_modal",
            "group_chats.create",
            "composer.modal",
            "approval_ui.confirm",
            "shell.guidance",
            "live.error_report",
            "live.folder_picker",
            "device_consent",
        ] {
            toggle_overlay(ws, w, cx, &tab_id, same_tier, true);
            assert!(
                any_native_sheet_cover(ws, cx, INLINE_PREVIEW_SELF),
                "{same_tier} must hide macOS NativeView inline_preview sheet"
            );
            assert!(
                any_native_sheet_cover(ws, cx, FREE_TIER_SELF),
                "{same_tier} must hide macOS NativeView free_tier_check sheet"
            );
            toggle_overlay(ws, w, cx, &tab_id, same_tier, false);
        }

        // Toast cover differs between `chat.overlay` (`include_toasts: false`) and floating
        // plugin page (`include_toasts: true`).
        ws.shell.toast_deck.covered = false;
        toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", true);
        assert!(!any_web_cover(
            ws,
            w,
            cx,
            WebCover {
                include_toasts: false,
                ..Default::default()
            }
        ));
        assert!(any_web_cover(
            ws,
            w,
            cx,
            WebCover {
                include_toasts: true,
                ..Default::default()
            }
        ));
        toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", false);
    })
    .unwrap();
    close_win(win, vcx);
}
