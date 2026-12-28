//! Picker gestures spanning a pending input change, another window, or a replaced tab.
use super::*;
use wings_protocol::{api::Connection, remote_owner};

impl Rig {
    fn action(&mut self, action: CA) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                ws.handle_composer_action_in(action, w, cx)
            })
            .unwrap();
        settle(&mut self.v, 0);
    }

    fn hold_during(&mut self, pos: Point<Pixels>, action: CA) {
        self.v
            .simulate_mouse_down(pos, MouseButton::Left, Modifiers::none());
        self.v.update(|w, cx| {
            w.root::<WingsWorkspace>()
                .flatten()
                .unwrap()
                .update(cx, |ws, cx| {
                    ws.handle_composer_action_in(action, w, cx);
                });
            left_up(w, pos, cx);
        });
        settle(&mut self.v, 0);
    }

    fn assert_menu_focus(&mut self, open: bool) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                let cp = &ws.workspace.composer;
                assert_eq!(cp.open_menu, if open { CM::Model } else { CM::None });
                assert_eq!(cp.model_picker.p2.open_submenu_key, None);
                assert_eq!(ws.trigger_bounds.model_search_focused(w, cx), open);
                assert_eq!(ws.composer_input.focus_handle(cx).is_focused(w), !open);
                assert_eq!(cp.text, "draft A");
                assert!(ws.live.project_cache.picker.prefs.presets.is_empty());
            })
            .unwrap();
        assert!(self.rx.is_empty());
    }
}

#[gpui::test]
fn right_before_paint_cannot_focus_an_absent_submenu(cx: &mut TestAppContext) {
    for action in [
        CA::Picker(PA::ToggleEditMode),
        CA::SetModelFilter("no matching family".into()),
    ] {
        let mut r = Rig::open(cx, "beta");
        r.press("down");
        r.v.update(|w, cx| {
            let root = w.root::<WingsWorkspace>().flatten().unwrap();
            root.update(cx, |ws, cx| ws.handle_composer_action_in(action, w, cx));
            press_raw(w, cx, "right");
            let ws = root.read(cx);
            assert_eq!(ws.workspace.composer.model_picker.p2.open_submenu_key, None);
            assert!(ws.trigger_bounds.model_search_focused(w, cx));
        });
        settle(&mut r.v, 0);
        r.assert_menu_focus(true);
        r.close();
    }
}

#[gpui::test]
fn submenu_escape_and_left_still_work_during_catalog_change(cx: &mut TestAppContext) {
    for key in ["left", "escape"] {
        let mut r = Rig::open(cx, "beta");
        r.press("down");
        r.press("right");
        assert!(r.v.debug_bounds("composer-model-sub-effort-0").is_some());
        r.v.update(|w, cx| {
            cx.update_global::<G, _>(|g, _| {
                load_catalog(&mut g.0, &mut r.rx, cat_payload("delta"))
            });
            press_raw(w, cx, "enter");
            press_raw(w, cx, key);
        });
        settle(&mut r.v, 0);
        r.assert_menu_focus(key == "left");
        if key == "left" {
            r.press("escape");
            r.assert_menu_focus(false);
        }
        r.close();
    }
}

#[gpui::test]
fn collapse_cancels_held_family_and_effort_before_paint(cx: &mut TestAppContext) {
    for effort in [true, false] {
        let mut r = Rig::open(cx, "beta");
        let pos = if effort {
            r.press("down");
            r.press("right");
            r.v.debug_bounds("composer-model-sub-effort-0")
                .unwrap()
                .center()
        } else {
            row_body(&mut r.v, 1)
        };
        r.hold_during(pos, CA::ToggleProviderCollapse("nous".into()));
        assert_eq!(r.tab0_model(), "alpha");
        r.assert_menu_focus(true);
        r.action(CA::ToggleProviderCollapse("nous".into()));
        assert!(r.v.debug_bounds("composer-model-row-submenu").is_none());
        let beta = row_body(&mut r.v, 1);
        r.v.simulate_click(beta, Modifiers::none());
        assert_eq!(r.tab0_model(), "beta");
        r.close();
    }
}

fn star(id: &str) -> CA {
    CA::ToggleModelFavorite {
        provider: "nous".into(),
        id: id.into(),
    }
}

#[gpui::test]
fn unfavoriting_held_row_in_favorites_only_drops_release(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    r.action(star("alpha"));
    r.action(star("beta"));
    r.action(CA::Picker(PA::ToggleFavoritesOnly));
    let pos = row_body(&mut r.v, 1);
    r.hold_during(pos, star("beta"));
    assert_eq!(r.tab0_model(), "alpha");
    r.assert_menu_focus(true);
    r.win
        .read_with(&r.v, |ws, _| {
            assert_eq!(
                ws.live.project_cache.picker.prefs.favorites,
                ["nous::alpha"]
            )
        })
        .unwrap();
    r.close();
}

#[gpui::test]
fn unflushed_search_commit_cannot_pick_previous_match(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    r.v.simulate_input("co");
    let pos = row_body(&mut r.v, 0);
    r.v.simulate_mouse_down(pos, MouseButton::Left, Modifiers::none());
    r.v.update(|w, cx| {
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        let search = root.read(cx).trigger_bounds.model_search_input().unwrap();
        search.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..2), "beta", w, cx)
        });
        assert_eq!(root.read(cx).workspace.composer.model_filter, "co");
        left_up(w, pos, cx);
    });
    settle(&mut r.v, 0);
    assert_eq!(r.tab0_model(), "alpha");
    r.assert_menu_focus(true);
    r.press("enter");
    assert_eq!(r.tab0_model(), "beta");
    r.close();
}

#[gpui::test]
fn keyboard_add_commits_after_staging_clears_the_query(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    r.action(CA::SetModelFilter("org/route-new".into()));
    assert!(r.v.debug_bounds("composer-model-custom-0").is_some());
    r.press("enter");
    assert_eq!(r.tab0_model(), "org/route-new");
    r.assert_menu_focus(false);
    r.close();
}

#[gpui::test]
fn inline_add_uses_the_displayed_query_only(cx: &mut TestAppContext) {
    for repaint in [true, false] {
        let mut r = Rig::open(cx, "beta");
        r.action(CA::Picker(PA::ToggleCustomEntry));
        r.action(CA::SetModelFilter("org/previous".into()));
        let add =
            r.v.debug_bounds("composer-model-add-submit")
                .unwrap()
                .center();
        let replace = CA::SetModelFilter("org/next".into());
        if repaint {
            r.v.simulate_mouse_down(add, MouseButton::Left, Modifiers::none());
            r.action(replace);
            assert_eq!(
                r.v.debug_bounds("composer-model-add-submit")
                    .unwrap()
                    .center(),
                add
            );
            r.v.simulate_mouse_up(add, MouseButton::Left, Modifiers::none());
        } else {
            r.hold_during(add, replace);
        }
        assert_eq!(r.tab0_model(), "alpha");
        r.v.simulate_click(add, Modifiers::none());
        assert_eq!(r.tab0_model(), "org/next");
        r.close();
    }
}

#[gpui::test]
fn another_windows_search_does_not_drop_a_variant_stand_in(cx: &mut TestAppContext) {
    let (a, mut va, b, mut vb, mut rx, _keep) = open_two_windows(cx, None);
    let mut cat = cat_payload("beta");
    cat["providers"][0]["models"] = json!(["alpha", "beta", "beta-fast"]);
    a.update(&mut va, |ws, w, cx| {
        cx.update_global::<G, _>(|g, _| load_catalog(&mut g.0, &mut rx, cat));
        crate::project_rpcs_ext::reproject(ws, cx);
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
    })
    .unwrap();
    b.update(&mut vb, |ws, w, cx| {
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
        let active = Model {
            provider: "nous".into(),
            model: "beta-fast".into(),
        };
        project_models_catalog(
            &cx.global::<G>().0,
            &active,
            &mut ws.live,
            &mut ws.workspace,
            0,
        );
        assert!(ws.workspace.composer.model_picker.p2.current_is_stand_in);
        cx.notify();
    })
    .unwrap();
    settle(&mut vb, 0);
    let beta = row_body(&mut vb, 1);
    vb.simulate_mouse_down(beta, MouseButton::Left, Modifiers::none());
    va.simulate_input("char");
    a.read_with(&va, |ws, _| {
        assert_eq!(ws.workspace.composer.model_filter, "char")
    })
    .unwrap();
    vb.simulate_mouse_up(beta, MouseButton::Left, Modifiers::none());
    b.read_with(&vb, |ws, cx| {
        let c = &cx.global::<G>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].chat.model.model, "alpha");
        assert_eq!(c.tabs[1].chat.model.model, "beta-fast");
        assert_eq!(ws.workspace.composer.open_menu, CM::None);
    })
    .unwrap();
}

#[gpui::test]
fn same_chat_id_on_separate_connections_uses_displayed_socket_and_family(cx: &mut TestAppContext) {
    install_test_guards();
    let (handle, mut home, _tx, _wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(handle));
        cx.set_global(DraftStoreGlobal::default());
    });
    let a = cx.open_window(size(px(1440.), px(900.)), |w, cx| {
        WingsWorkspace::new_for_options(opts.clone(), w, cx)
    });
    let mut va = VisualTestContext::from_window(a.into(), cx);
    let first = a
        .update(&mut va, |ws, _, cx| {
            let first = cx.update_global::<G, _>(|g, _| {
                let c = &mut g.0;
                c.connect(Connection {
                    url: "http://127.0.0.1:18101".into(),
                    ..Default::default()
                });
                c.phase = Phase::Online;
                c.chat.id = "same".into();
                c.chat.stored = "same".into();
                c.draft = "draft A".into();
                c.chat.model = Model {
                    provider: "nous".into(),
                    model: "beta".into(),
                };
                load_catalog(c, &mut home, cat_payload("beta"));
                c.view_id
            });
            crate::window_tabs::claim(first, cx);
            ws.project_client_now(cx);
            first
        })
        .unwrap();
    let b = cx.open_window(size(px(1440.), px(900.)), |w, cx| {
        WingsWorkspace::new_for_options(opts, w, cx)
    });
    let mut vb = VisualTestContext::from_window(b.into(), cx);
    let (mut away, slot) = b
        .update(&mut vb, |ws, w, cx| {
            let (second, away) = cx.update_global::<G, _>(|g, _| {
                let c = &mut g.0;
                let key = remote_owner::encode("picker-away", "default");
                let conn = Connection {
                    url: "http://127.0.0.1:18102".into(),
                    ..Default::default()
                };
                assert!(c.open_remote_session(&key, conn, "same"));
                let mut wire = std::iter::from_fn(|| home.try_recv().ok())
                    .find_map(|cmd| match cmd {
                        Command::Fork { commands, .. } => Some(commands),
                        _ => None,
                    })
                    .unwrap();
                c.phase = Phase::Online;
                c.chat.id = "same".into();
                c.chat.model = Model {
                    provider: "away".into(),
                    model: "beta".into(),
                };
                c.draft = "draft B".into();
                let mut cat = cat_payload("beta");
                cat["provider"] = json!("away");
                cat["providers"][0]["slug"] = json!("away");
                cat["providers"][0]["capabilities"]["beta"]["fast"] = json!(true);
                c.load_models();
                let (id, method, _) = drain_rpcs(&mut wire).pop().unwrap();
                assert_eq!(method, "model.options");
                c.event(Event::Agent {
                    slot: c.agent_slot(),
                    event: Box::new(Event::Result {
                        id,
                        result: Ok(cat),
                    }),
                });
                assert_eq!(c.model_catalog[0].slug, "away");
                (c.view_id, (wire, c.agent_slot()))
            });
            crate::window_tabs::claim(second, cx);
            crate::window_tabs::show_apart(ws, Some(first), w, cx);
            ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
            away
        })
        .unwrap();
    settle(&mut vb, 0);
    let _ = drain_rpcs(&mut home);
    let _ = drain_rpcs(&mut away);
    vb.simulate_input("bet");
    let star = vb.debug_bounds("composer-model-star-0").unwrap().center();
    vb.simulate_mouse_down(star, MouseButton::Left, Modifiers::none());
    // The other window replaces B's binding without changing either wire ID.
    a.update(&mut va, |_, _, cx| {
        cx.update_global::<G, _>(|g, _| g.0.tabs[1].binding += 1)
    })
    .unwrap();
    b.update(&mut vb, |ws, _, cx| {
        crate::project_rpcs_ext::reproject(ws, cx);
        cx.notify();
    })
    .unwrap();
    settle(&mut vb, 0);
    assert_eq!(
        star,
        vb.debug_bounds("composer-model-star-0").unwrap().center()
    );
    vb.simulate_mouse_up(star, MouseButton::Left, Modifiers::none());
    b.update(&mut vb, |ws, w, cx| {
        assert!(ws.live.project_cache.picker.prefs.favorites.is_empty());
        assert!(ws.trigger_bounds.model_search_focused(w, cx));
        assert_eq!(ws.workspace.composer.model_filter, "bet");
    })
    .unwrap();
    assert!(home.is_empty() && away.is_empty());
    // A fresh star is reachable after the canceled release, and the keyboard
    // shortcut operates on the very same family without picking it.
    vb.simulate_click(star, Modifiers::none());
    b.read_with(&vb, |ws, _| {
        assert_eq!(ws.live.project_cache.picker.prefs.favorites, ["away::beta"])
    })
    .unwrap();
    vb.simulate_keystrokes("shift-enter");
    b.read_with(&vb, |ws, _| {
        assert!(ws.live.project_cache.picker.prefs.favorites.is_empty())
    })
    .unwrap();
    vb.simulate_keystrokes("shift-enter right end");
    let high = vb
        .debug_bounds("composer-model-sub-effort-1")
        .unwrap()
        .center();
    vb.simulate_mouse_down(high, MouseButton::Left, Modifiers::none());
    // Another window receives a binding change before B gets a new projection.
    a.update(&mut va, |_, _, cx| {
        cx.update_global::<G, _>(|g, _| g.0.tabs[1].binding += 1)
    })
    .unwrap();
    vb.simulate_mouse_up(high, MouseButton::Left, Modifiers::none());
    vb.simulate_keystrokes("enter");
    b.update(&mut vb, |ws, _, cx| {
        assert!(ws.live.project_cache.picker.prefs.presets.is_empty());
        crate::project_rpcs_ext::reproject(ws, cx);
        cx.notify();
    })
    .unwrap();
    settle(&mut vb, 0);
    assert!(home.is_empty() && away.is_empty());
    vb.simulate_keystrokes("right end enter");
    settle(&mut vb, 0);
    b.read_with(&vb, |ws, cx| {
        let c = &cx.global::<G>().0;
        assert_eq!((c.selected, c.agent_slot()), (0, 0));
        assert_eq!(c.tabs[0].draft, "draft A");
        assert_eq!(c.tabs[1].draft, "draft B");
        assert_eq!(ws.workspace.composer.text, "draft B");
        let prefs = &ws.live.project_cache.picker.prefs;
        assert_eq!(prefs.favorites, ["away::beta"]);
        assert_eq!(prefs.presets["away::beta"].effort.as_deref(), Some("high"));
        assert_eq!(prefs.presets.len(), 1);
    })
    .unwrap();
    assert!(home.is_empty());
    let sent = drain_rpcs(&mut away);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1, "session.mutate");
    assert_eq!(sent[0].2["session_id"], "same");
    assert_eq!(sent[0].2["operation"], "reasoning");
    assert_eq!(sent[0].2["payload"], json!({"effort":"high"}));
    // Confirm from the remote slot while the global selection still belongs to A.
    a.update(&mut va, |_, _, cx| {
        cx.update_global::<G, _>(|g, _| {
            let home_effort = g.0.effort_options(&g.0.tabs[0]).unwrap().current;
            g.0.event(Event::Agent {
                slot,
                event: Box::new(Event::Result {
                    id: sent[0].0,
                    result: Ok(
                        json!({"session_id":"same","operation":"reasoning","effort":"high"}),
                    ),
                }),
            });
            assert_eq!(
                g.0.effort_options(&g.0.tabs[0]).unwrap().current,
                home_effort
            );
            assert_eq!(g.0.effort_options(&g.0.tabs[1]).unwrap().current, "high");
        })
    })
    .unwrap();
    b.update(&mut vb, |ws, _, cx| {
        crate::project_rpcs_ext::reproject(ws, cx);
        cx.notify();
    })
    .unwrap();
    settle(&mut vb, 0);
    let fast = vb.debug_bounds("composer-model-sub-fast").unwrap().center();
    vb.simulate_click(fast, Modifiers::none());
    let speed = drain_rpcs(&mut away);
    assert_eq!(speed.len(), 1, "{speed:?}");
    assert_eq!(speed[0].1, "config.set");
    assert_eq!(
        speed[0].2,
        json!({"profile":"default","session_id":"same","key":"fast","value":"fast"})
    );
    assert!(home.is_empty());
    vb.simulate_keystrokes("left escape");
    b.update(&mut vb, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w))
    })
    .unwrap();
    b.update(&mut vb, |ws, w, cx| {
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
        ws.handle_composer_action_in(CA::SetModelFilter("coder".into()), w, cx);
    })
    .unwrap();
    settle(&mut vb, 0);
    let coder = row_body(&mut vb, 0);
    vb.simulate_click(coder, Modifiers::none());
    let pick = drain_rpcs(&mut away);
    assert_eq!(pick.len(), 1, "{pick:?}");
    assert_eq!(pick[0].1, "session.mutate");
    assert_eq!(pick[0].2["session_id"], "same");
    assert_eq!(pick[0].2["operation"], "model");
    assert_eq!(
        pick[0].2["payload"],
        json!({"provider":"away","model":"coder"})
    );
    assert!(home.is_empty());
    a.read_with(&va, |ws, cx| {
        let c = &cx.global::<G>().0;
        assert_eq!((c.selected, c.agent_slot()), (0, 0));
        assert_eq!(c.model_toggles(&c.tabs[0]).fast, None);
        assert_eq!(c.model_toggles(&c.tabs[1]).fast, Some(true));
        assert_eq!(ws.workspace.composer.text, "draft A")
    })
    .unwrap();
}
