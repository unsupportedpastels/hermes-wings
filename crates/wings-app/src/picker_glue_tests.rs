//! Unit and GPUI tests for provider-disambiguated model selection
//! (`SelectModelFrom`), `EffortLevel::Persistent` projection/checkmark gating,
//! `EffortOption::Daybreak` projection/dispatch, voice menu dismissal, and
//! deferred overlay viewport-margin clamping.

use super::*;
use wings_composer::model::{EffortLevel as EL, EffortOption as EO, ModelOption};
use wings_protocol::core::{CatalogProvider, Model, Phase};

use crate::live_client::LiveState;
use crate::live_project_rows::project_models_and_effort as proj;

fn load_catalog(
    c: &mut Client,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    payload: Value,
) {
    c.load_models();
    let req_id = drain_commands(rx)
        .into_iter()
        .find_map(|cmd| match cmd {
            Command::Rpc { id, method, .. } if method == "model.options" => Some(id),
            _ => None,
        })
        .expect("expected model.options RPC");
    c.event(Event::Result {
        id: req_id,
        result: Ok(payload),
    });
}

#[test]
fn persistent_effort_and_daybreak_projection_match_capabilities() {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let http = crate::upstream::GatewayPortalUpstream::offline().shared_client();
    let (mut c, mut live) = (Client::new(tx), LiveState::new(http));
    let mut ws = LoadedWorkspace::empty(None);
    c.phase = Phase::Online;

    let payload = json!({
        "provider": "codex",
        "model": "model-a",
        "providers": [{
            "slug": "codex",
            "name": "Codex",
            "models": ["model-a", "model-a-900k", "model-c", "model-d", "model-db"],
            "capabilities": {
                "model-a": {"reasoning": true, "persistent_reasoning": true},
                "model-c": {"reasoning": true, "persistent_reasoning": true, "reasoning_efforts": ["low", "high"]},
                "model-d": {"reasoning": true, "persistent_reasoning": false, "reasoning_efforts": ["low", "persistent"]},
                "model-db": {"reasoning": true, "daybreak": true}
            }
        }]
    });
    load_catalog(&mut c, &mut rx, payload);

    let set_model = |c: &mut Client, model: &str| {
        c.chat.model = Model {
            provider: "codex".into(),
            model: model.into(),
        };
    };

    for offered in ["model-a", "model-a-900k"] {
        set_model(&mut c, offered);
        assert!(c.persistent_reasoning_offered(&c.tabs[0]));
        proj(&c, &mut live, &mut ws);
        proj(&c, &mut live, &mut ws);
        let count = ws
            .composer
            .effort_levels
            .iter()
            .filter(|&&lvl| lvl == EL::Persistent)
            .count();
        assert_eq!(count, 1, "expected deduped Persistent for {offered}");
        assert_eq!(ws.composer.effort_levels.last(), Some(&EL::Persistent));
        assert!(
            !ws.composer
                .options
                .iter()
                .any(|o| o.kind_key() == "daybreak")
        );
    }

    for omitted in ["model-c", "model-d", "model-db"] {
        set_model(&mut c, omitted);
        assert!(!c.persistent_reasoning_offered(&c.tabs[0]));
        proj(&c, &mut live, &mut ws);
        assert!(
            !ws.composer.effort_levels.contains(&EL::Persistent),
            "unexpected Persistent for {omitted}"
        );
    }

    // `model-db` exposes `daybreak: true` and tracks `client.daybreak`.
    assert!(ws.composer.options.contains(&EO::Daybreak(false)));
    c.daybreak = true;
    proj(&c, &mut live, &mut ws);
    assert!(ws.composer.options.contains(&EO::Daybreak(true)));
}

#[gpui::test]
fn select_model_from_daybreak_dispatch_and_voice_dismiss(cx: &mut gpui::TestAppContext) {
    use {ComposerAction as CA, ComposerMenu as CM, ProtocolClientGlobal as Pcg};
    install_test_guards();
    let (h, mut rx, tx, wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    let dirty = |ws: &mut WingsWorkspace| {
        let cp = &mut ws.workspace.composer;
        (cp.open_menu, cp.model_filter_open, cp.model_filter_selected) = (CM::Model, true, true);
        (cp.model_cursor, cp.model_filter) = (Some(1), "shared".into());
    };
    let clean_transient = |ws: &WingsWorkspace| {
        let cp = &ws.workspace.composer;
        cp.open_menu == CM::None
            && !cp.model_filter_open
            && !cp.model_filter_selected
            && cp.model_cursor.is_none()
    };

    let cat_req_id = win
        .update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.start_live_pump(w, cx);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.phase = Phase::Online;
                g.0.load_models();
            });
            drain_commands(&mut rx)
                .into_iter()
                .find_map(|c| match c {
                    Command::Rpc { id, method, .. } if method == "model.options" => Some(id),
                    _ => None,
                })
                .expect("expected model.options RPC")
        })
        .unwrap();

    let reply = json!({
        "provider": "nous",
        "model": "shared/m",
        "providers": [
            {"slug": "nous", "name": "Nous", "models": ["shared/m"]},
            {
                "slug": "openrouter",
                "name": "OpenRouter",
                "models": ["shared/m"],
                "capabilities": {"shared/m": {"reasoning": true, "daybreak": true}}
            },
            {"slug": "google-ai-ultra", "name": "", "models": ["g-ultra"]}
        ]
    });
    send_event(
        &tx,
        &wake,
        Event::Result {
            id: cat_req_id,
            result: Ok(reply),
        },
    );
    vcx.run_until_parked();

    win.update(&mut vcx, |ws, _, cx| {
        // Legacy lookup maps shared/m to the first provider (`nous`).
        assert_eq!(
            ws.live
                .model_lookup
                .get("shared/m")
                .map(|m| m.provider.as_str()),
            Some("nous")
        );

        let chat_model = |cx: &gpui::Context<WingsWorkspace>| {
            let m = &cx.global::<Pcg>().0.chat.model;
            (m.provider.clone(), m.model.clone())
        };

        // SelectModelFrom with display name picks the second provider (`openrouter`).
        dirty(ws);
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "OpenRouter".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        assert!(clean_transient(ws) && ws.workspace.composer.model_filter.is_empty());
        assert_eq!(chat_model(cx), ("openrouter".into(), "shared/m".into()));
        let selected: Vec<_> = ws
            .workspace
            .composer
            .available_models
            .iter()
            .filter(|m| m.is_selected)
            .map(|m| (m.provider.as_str(), m.id.as_str()))
            .collect();
        assert_eq!(selected, vec![("OpenRouter", "shared/m")]);
        assert!(ws.workspace.composer.options.contains(&EO::Daybreak(false)));

        // Daybreak toggle forwards to `OptionToggle::Daybreak` (`config.set` key `daybreak`).
        for expected in [true, false] {
            let _ = drain_commands(&mut rx);
            ws.handle_composer_action(CA::ToggleOption(EO::Daybreak(expected)), cx);
            assert_eq!(cx.global::<Pcg>().0.daybreak, expected);
            assert!(
                ws.workspace
                    .composer
                    .options
                    .contains(&EO::Daybreak(expected))
            );
            let saw_rpc = drain_commands(&mut rx).into_iter().any(|cmd| match cmd {
                Command::Rpc { method, params, .. } => {
                    method == "config.set"
                        && params["key"] == json!("daybreak")
                        && params["value"] == json!(expected)
                }
                _ => false,
            });
            assert!(saw_rpc, "expected config.set daybreak={expected}");
        }

        // Picker display label resolves back to canonical slug.
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "Google AI Ultra plan".into(),
                id: "g-ultra".into(),
            },
            cx,
        );
        assert_eq!(chat_model(cx), ("google-ai-ultra".into(), "g-ultra".into()));

        // Attached session emits `session.mutate` with the exact provider and model.
        cx.update_global::<Pcg, _>(|g, _| g.0.chat.id = "sess-1".into());
        let _ = drain_commands(&mut rx);
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "nous".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        let saw_mutate = drain_commands(&mut rx).into_iter().any(|cmd| match cmd {
            Command::Rpc { method, params, .. } => {
                method == "session.mutate"
                    && params["operation"] == json!("model")
                    && params["payload"] == json!({"model": "shared/m", "provider": "nous"})
            }
            _ => false,
        });
        assert!(saw_mutate, "expected session.mutate for nous/shared/m");

        // `client.models` fallback + trimmed unknown-provider fallback + blank provider.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.chat.id.clear();
            g.0.model_catalog.clear();
            g.0.models = vec![
                Model {
                    provider: "nous".into(),
                    model: "shared/m".into(),
                },
                Model {
                    provider: "openrouter".into(),
                    model: "shared/m".into(),
                },
            ];
        });
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: " openrouter ".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        assert_eq!(cx.global::<Pcg>().0.chat.model.provider, "openrouter");
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "  anthropic  ".into(),
                id: "claude-x".into(),
            },
            cx,
        );
        assert_eq!(chat_model(cx), ("anthropic".into(), "claude-x".into()));

        // Backward-compatible `SelectModel` uses `model_lookup` (`nous`).
        ws.handle_composer_action(CA::SelectModel("shared/m".into()), cx);
        assert_eq!(cx.global::<Pcg>().0.chat.model.provider, "nous");

        // Blank provider does not falsely match a catalog entry with an empty display name.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.model_catalog = vec![CatalogProvider {
                slug: "should-not-match".into(),
                models: vec!["shared/m".into()],
                ..CatalogProvider::default()
            }];
        });
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "   ".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        assert_eq!(cx.global::<Pcg>().0.chat.model.provider, "");

        // Connected `toggle_voice` dismisses menu via `DismissMenu` (clears transient state).
        dirty(ws);
        crate::voice_ctrl::toggle_voice(ws, cx);
        assert!(clean_transient(ws));

        // Fixture mode keeps provider-scoped `is_selected` and toggles Daybreak locally.
        ws.connection_mode = ConnectionMode::Fixture;
        let mk_opt = |provider: &str, is_selected: bool| ModelOption {
            id: "shared/m".into(),
            display_name: "Shared".into(),
            provider: provider.into(),
            context_label: String::new(),
            is_selected,
            badge: None,
        };
        ws.workspace.available_models = vec![mk_opt("Nous", true), mk_opt("OpenRouter", false)];
        ws.workspace.composer.available_models = ws.workspace.available_models.clone();
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "OpenRouter".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        let flags: Vec<_> = ws
            .workspace
            .composer
            .available_models
            .iter()
            .map(|m| (m.provider.as_str(), m.is_selected))
            .collect();
        assert_eq!(flags, vec![("Nous", false), ("OpenRouter", true)]);

        ws.workspace.composer.options = vec![EO::Daybreak(false)];
        ws.handle_composer_action(CA::ToggleOption(EO::Daybreak(true)), cx);
        assert_eq!(ws.workspace.composer.options, vec![EO::Daybreak(true)]);

        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}

#[test]
fn persistent_effort_checked_survives_wire_clamp_when_offered() {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let http = crate::upstream::GatewayPortalUpstream::offline().shared_client();
    let (mut c, mut live) = (Client::new(tx), LiveState::new(http));
    let mut ws = LoadedWorkspace::empty(None);
    c.phase = Phase::Online;
    c.chat.id = "sess-persistent".into();

    let payload = json!({
        "provider": "codex",
        "model": "model-a",
        "providers": [{
            "slug": "codex",
            "name": "Codex",
            "models": ["model-a", "model-a-900k", "model-b", "model-c", "model-d"],
            "capabilities": {
                "model-a": {"reasoning": true, "persistent_reasoning": true},
                "model-b": {"reasoning": true},
                "model-c": {"reasoning": true, "persistent_reasoning": true, "reasoning_efforts": ["low", "high"]},
                "model-d": {"reasoning": true, "persistent_reasoning": false, "reasoning_efforts": ["low", "persistent"]}
            }
        }]
    });
    load_catalog(&mut c, &mut rx, payload);

    let set_state = |c: &mut Client, model: &str, wire: Option<&str>| {
        c.chat.model = Model {
            provider: "codex".into(),
            model: model.into(),
        };
        c.chat.info(&json!({"reasoning_effort": "low"}));
        let mut info = json!({"reasoning_effort": "persistent"});
        if let Some(w) = wire {
            info["reasoning_effort_wire"] = json!(w);
        }
        c.chat.info(&info);
    };

    for offered in ["model-a", "model-a-900k"] {
        set_state(&mut c, offered, Some("max"));
        assert!(c.persistent_reasoning_offered(&c.tabs[0]));
        assert_eq!(c.effort_options(&c.tabs[0]).unwrap().wire, Some("max"));
        proj(&c, &mut live, &mut ws);
        assert_eq!(
            ws.composer.selected_effort,
            Some(EL::Persistent),
            "{offered}"
        );
        assert_eq!(
            ws.composer.active_effort(),
            Some(EL::Persistent),
            "{offered}"
        );
        assert!(ws.composer.options.contains(&EO::Thinking(true)));
        assert_eq!(ws.composer.effort_label, "Persistent→Max");

        set_state(&mut c, offered, None);
        proj(&c, &mut live, &mut ws);
        assert_eq!(
            ws.composer.selected_effort,
            Some(EL::Persistent),
            "{offered}"
        );
        assert_eq!(ws.composer.effort_label, "Persistent");
    }

    // When `persistent` is not offered, fall back to an allowed non-`none` wire value.
    set_state(&mut c, "model-b", Some("max"));
    assert!(!c.persistent_reasoning_offered(&c.tabs[0]));
    proj(&c, &mut live, &mut ws);
    assert_eq!(ws.composer.selected_effort, Some(EL::Max));

    set_state(&mut c, "model-d", Some("low"));
    assert!(!c.persistent_reasoning_offered(&c.tabs[0]));
    proj(&c, &mut live, &mut ws);
    assert_eq!(ws.composer.selected_effort, Some(EL::Low));

    // When neither `persistent` nor `wire` is offered (or `wire == "none"`), keep `current`.
    for wire in [Some("max"), Some("none"), None] {
        set_state(&mut c, "model-c", wire);
        assert!(!c.persistent_reasoning_offered(&c.tabs[0]));
        proj(&c, &mut live, &mut ws);
        assert_eq!(
            ws.composer.selected_effort,
            Some(EL::Persistent),
            "{wire:?}"
        );
    }
}

#[gpui::test]
fn deferred_overlays_clamp_to_viewport_margin_without_double_offset(cx: &mut gpui::TestAppContext) {
    use gpui::{
        Anchor, Context, InteractiveElement, IntoElement, ParentElement, Pixels, Point, Render,
        Styled, Window, canvas, div,
    };

    struct ClampHost {
        requested: Point<Pixels>,
        hover: bool,
        painted: Rc<RefCell<Option<Bounds<Pixels>>>>,
    }

    impl Render for ClampHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let painted = Rc::clone(&self.painted);
            let probe = canvas(
                |bounds, _, _| bounds,
                move |bounds, prepainted, _, _| {
                    assert_eq!(bounds, prepainted);
                    *painted.borrow_mut() = Some(bounds);
                },
            )
            .size_full();
            let child = div()
                .id("clamp-probe-child")
                .debug_selector(|| "clamp-probe-child".to_owned())
                .w(px(224.0))
                .h(px(200.0))
                .child(probe);
            let overlay = if self.hover {
                wings_ui::hover_card::deferred_hover_card(Anchor::TopLeft, self.requested, child)
            } else {
                wings_ui::menu::deferred_anchored_menu(
                    Anchor::TopLeft,
                    self.requested,
                    None,
                    child,
                    wings_ui::z_order::POPOVER,
                )
            };
            div().size_full().child(overlay)
        }
    }

    install_test_guards();
    let painted = Rc::new(RefCell::new(None));
    let win = cx.open_window(size(px(800.0), px(600.0)), |_, _| ClampHost {
        requested: point(px(500.0), px(300.0)),
        hover: false,
        painted: Rc::clone(&painted),
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.update(|window, _| {
        assert_eq!(window.viewport_size(), size(px(800.0), px(600.0)));
        assert_eq!(window.client_inset(), None);
    });

    let cases = [
        ((500.0, 300.0), (500.0, 300.0)),
        ((2.0, 3.0), (8.0, 8.0)),
        ((700.0, 500.0), (568.0, 392.0)),
    ];
    for hover in [false, true] {
        let kind = if hover { "hover_card" } else { "anchored_menu" };
        for ((rx, ry), (ex, ey)) in cases {
            *painted.borrow_mut() = None;
            win.update(&mut vcx, |host, _, cx| {
                host.requested = point(px(rx), px(ry));
                host.hover = hover;
                cx.notify();
            })
            .expect("update clamp host");
            vcx.update(|window, app| {
                window.refresh();
                window.draw(app).clear(app);
            });
            vcx.run_until_parked();

            let expected = Bounds::new(point(px(ex), px(ey)), size(px(224.0), px(200.0)));
            let debug = vcx.debug_bounds("clamp-probe-child").expect("debug bounds");
            let canvas_bounds = painted.borrow().expect("canvas paint bounds");
            assert_eq!(debug, expected, "{kind} debug_bounds for ({rx}, {ry})");
            assert_eq!(
                canvas_bounds, expected,
                "{kind} canvas bounds for ({rx}, {ry})"
            );
        }
    }
}

#[gpui::test]
fn model_focus_guard_focuses_on_open_stays_quiet_when_closed_and_refocuses_on_reopen(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{
        Context, FocusHandle, InteractiveElement, IntoElement, ParentElement, Render, Styled,
        Window, div,
    };
    use wings_composer::menus::TriggerBounds;
    use wings_composer::model::ComposerState;
    use wings_composer::view::render_composer_with_bounds;

    struct GuardHost {
        state: ComposerState,
        bounds: TriggerBounds,
        other_focus: FocusHandle,
        theme: Theme,
        actions: Rc<RefCell<Vec<ComposerAction>>>,
    }

    impl Render for GuardHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let actions = Rc::clone(&self.actions);
            let composer = render_composer_with_bounds(
                &self.state,
                None,
                &self.bounds,
                &self.theme,
                move |act, _, _| actions.borrow_mut().push(act),
            );
            div()
                .size_full()
                .track_focus(&self.other_focus)
                .child(composer)
        }
    }

    install_test_guards();
    let bounds = TriggerBounds::new();
    let actions = Rc::new(RefCell::new(Vec::new()));
    let win = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        let state = ComposerState {
            model_display: "Mock Reasoning Pro".into(),
            available_models: vec![ModelOption {
                id: "nous/hermes".into(),
                display_name: "Hermes".into(),
                provider: "nous".into(),
                context_label: "128k".into(),
                is_selected: true,
                badge: None,
            }],
            ..ComposerState::default()
        };
        GuardHost {
            state,
            bounds: bounds.clone(),
            other_focus: cx.focus_handle(),
            theme: Theme::dark(),
            actions: Rc::clone(&actions),
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let other = win.read_with(&vcx, |h, _| h.other_focus.clone()).unwrap();

    let draw_and_drain = |vcx: &mut VisualTestContext| {
        vcx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
        });
        vcx.run_until_parked();
    };
    let set_menu = |vcx: &mut VisualTestContext, menu: ComposerMenu, theme: Option<Theme>| {
        win.update(vcx, |h, _, cx| {
            h.state.open_menu = menu;
            if let Some(t) = theme {
                h.theme = t;
            }
            cx.notify();
        })
        .expect("update guard host");
    };
    let focus_other = |vcx: &mut VisualTestContext| {
        vcx.update(|w, app| w.focus(&other, app));
        vcx.run_until_parked();
    };

    // 1. Closed at rest: neither allocates `model_focus` nor steals focus from `other`.
    focus_other(&mut vcx);
    draw_and_drain(&mut vcx);
    vcx.update(|w, _| {
        assert!(bounds.model_focus().is_none());
        assert!(other.is_focused(w));
    });
    assert!(vcx.debug_bounds("composer-model-menu").is_none());

    // 2. First open (`false -> true` without clicking the model pill): allocates `model_focus`
    //    and defers focusing + refreshing so the subsequent frame binds `track_focus` cleanly.
    set_menu(&mut vcx, ComposerMenu::Model, None);
    draw_and_drain(&mut vcx);
    let fh1 = bounds
        .model_focus()
        .expect("ModelFocusGuard should allocate model_focus on first open");
    vcx.update(|w, _| {
        assert!(fh1.is_focused(w), "model_focus must be focused after open");
        assert!(!other.is_focused(w));
    });
    draw_and_drain(&mut vcx);
    assert!(vcx.debug_bounds("composer-model-menu").is_some());
    assert!(vcx.debug_bounds("composer-model-search").is_some());

    // Verify `track_focus` and the picker's key handler receive typing on the opened picker.
    actions.borrow_mut().clear();
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke {
            modifiers: Modifiers::none(),
            key: "h".into(),
            key_char: Some("h".into()),
        },
    );
    vcx.run_until_parked();
    assert_eq!(
        actions.borrow().as_slice(),
        &[ComposerAction::SetModelFilter("h".into())]
    );

    // 3. Staying open (`mounted == Some(true)`) does not re-steal focus if moved elsewhere.
    focus_other(&mut vcx);
    draw_and_drain(&mut vcx);
    vcx.update(|w, _| {
        assert!(other.is_focused(w));
        assert!(!fh1.is_focused(w));
    });

    // 4. Closing (`true -> false`) and opening `More` neither crashes nor steals focus.
    set_menu(&mut vcx, ComposerMenu::None, None);
    focus_other(&mut vcx);
    draw_and_drain(&mut vcx);
    draw_and_drain(&mut vcx);
    assert!(vcx.debug_bounds("composer-model-menu").is_none());
    vcx.update(|w, _| {
        assert!(other.is_focused(w));
        assert!(!fh1.is_focused(w));
    });
    assert_eq!(bounds.model_focus(), Some(fh1.clone()));

    set_menu(&mut vcx, ComposerMenu::More, None);
    draw_and_drain(&mut vcx);
    vcx.update(|w, _| {
        assert!(other.is_focused(w));
        assert!(!fh1.is_focused(w));
    });

    // 5. Reopening (`More -> Model`, `false -> true` with `model_focus` already allocated)
    //    reuses `fh1` and re-focuses it, also rendering cleanly in light mode.
    set_menu(&mut vcx, ComposerMenu::Model, Some(Theme::light()));
    draw_and_drain(&mut vcx);
    assert_eq!(bounds.model_focus(), Some(fh1.clone()));
    vcx.update(|w, _| {
        assert!(fh1.is_focused(w), "model_focus must re-focus on reopen");
        assert!(!other.is_focused(w));
    });
    draw_and_drain(&mut vcx);
    actions.borrow_mut().clear();
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke {
            modifiers: Modifiers::none(),
            key: "escape".into(),
            key_char: None,
        },
    );
    vcx.run_until_parked();
    assert_eq!(
        actions.borrow().as_slice(),
        &[ComposerAction::DismissMenu, ComposerAction::Focus]
    );

    // 6. Clearing `TriggerBounds` while closed allocates and focuses a fresh handle on reopen.
    set_menu(&mut vcx, ComposerMenu::None, None);
    bounds.clear();
    focus_other(&mut vcx);
    draw_and_drain(&mut vcx);
    assert!(bounds.model_focus().is_none());
    set_menu(&mut vcx, ComposerMenu::Model, None);
    draw_and_drain(&mut vcx);
    let fh2 = bounds
        .model_focus()
        .expect("reopen after clear allocates fresh model_focus");
    assert_ne!(fh2, fh1);
    vcx.update(|w, _| {
        assert!(fh2.is_focused(w));
        assert!(!fh1.is_focused(w));
        assert!(!other.is_focused(w));
    });
}
