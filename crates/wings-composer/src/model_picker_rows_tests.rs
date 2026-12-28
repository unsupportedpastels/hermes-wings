//! Focused regression tests for picker P4, P5, P6, P7, and P9 across both themes.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Context, Entity, Modifiers, MouseButton, MouseUpEvent, ParentElement, Pixels, PlatformInput,
    Point, Render, TestAppContext, VisualTestContext, Window, div, point,
};

use super::*;
use crate::model::EffortOption;
use crate::model::model_picker_usage::PickerSession;

struct RowHost {
    state: ComposerState,
    bounds: TriggerBounds,
    theme: Theme,
    sent: Rc<RefCell<Vec<CA>>>,
    action_checks: Rc<Cell<usize>>,
    renders: Rc<Cell<usize>>,
    session: Option<PickerSession>,
}

impl RowHost {
    fn new(state: ComposerState, theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut host = Self {
            state,
            bounds: TriggerBounds::new(),
            theme,
            sent: Rc::new(RefCell::new(Vec::new())),
            action_checks: Rc::new(Cell::new(0)),
            renders: Rc::new(Cell::new(0)),
            session: None,
        };
        host.reopen_session(cx);
        host
    }

    fn reopen_session(&mut self, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let checks = Rc::clone(&self.action_checks);
        self.session = Some(self.bounds.begin_picker_session(move |cx, action| {
            let Some(view) = weak.upgrade() else {
                return false;
            };
            let st = &view.read(cx).state;
            if st.open_menu != ComposerMenu::Model {
                return false;
            }
            match action {
                Some(act) => {
                    checks.set(checks.get() + 1);
                    st.picker_target_present(act)
                }
                None => true,
            }
        }));
    }

    fn pin_and_reconcile(&mut self, mutate: impl FnOnce(&mut ComposerState)) {
        let session = self.session.clone();
        if let Some(ref s) = session {
            s.pin_search_target(&mut self.state);
        }
        mutate(&mut self.state);
        if let Some(s) = session {
            let keys: Vec<String> = visible_picker_rows(&self.state)
                .into_iter()
                .map(|r| r.key)
                .collect();
            s.reconcile(&mut self.state, |key| keys.iter().any(|k| k == key));
        }
    }
}

impl Render for RowHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let weak = cx.weak_entity();
        let sent = Rc::clone(&self.sent);
        div().size_full().flex().flex_col().justify_end().child(
            crate::view::render_composer_with_bounds(
                &self.state,
                None,
                &self.bounds,
                &self.theme,
                move |act, _, cx| {
                    sent.borrow_mut().push(act.clone());
                    let _ = weak.update(cx, |host, cx| {
                        host.state.apply_action(act);
                        cx.notify();
                    });
                },
            ),
        )
    }
}

fn settle(cx: &mut VisualTestContext, ms: u64) {
    cx.run_until_parked();
    if ms > 0 {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
    }
    cx.refresh().unwrap();
    cx.run_until_parked();
}

fn base_state() -> ComposerState {
    let mut st = ComposerState {
        open_menu: ComposerMenu::Model,
        model_id: "alpha".into(),
        available_models: vec![
            mk("alpha", "Alpha", "Nous"),
            mk("beta", "Beta", "Nous"),
            mk("charlie", "Charlie", "Nous"),
        ],
        ..ComposerState::default()
    };
    st.available_models[0].is_selected = true;
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["nous".into(); 3];
    let caps = &mut st.model_picker.p2.row_caps;
    caps.insert(
        "nous::alpha".into(),
        RowEditCaps {
            reasoning: true,
            effort_levels: vec![EL::Low, EL::High],
            ..RowEditCaps::default()
        },
    );
    caps.insert(
        "nous::beta".into(),
        RowEditCaps {
            reasoning: true,
            effort_levels: vec![EL::Low, EL::Medium],
            fast_param: true,
            ..RowEditCaps::default()
        },
    );
    caps.insert("nous::charlie".into(), RowEditCaps::default());
    st
}

fn with_host(
    cx: &mut TestAppContext,
    state: ComposerState,
    theme: Theme,
    run: impl FnOnce(&Entity<RowHost>, &mut VisualTestContext),
) {
    let (view, vcx) = cx.add_window_view(|_, cx| RowHost::new(state, theme, cx));
    settle(vcx, 0);
    run(&view, vcx);
    vcx.update(|w, _| w.remove_window());
}

fn row_body(vcx: &mut VisualTestContext, idx: usize) -> Point<Pixels> {
    let sel = [
        "composer-model-star-0",
        "composer-model-star-1",
        "composer-model-star-2",
    ][idx];
    let star = vcx.debug_bounds(sel).unwrap().center();
    point(star.x + px(45.0), star.y)
}

fn dispatch_left_up(w: &mut Window, at: Point<Pixels>, cx: &mut gpui::App) {
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position: at,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
            click_count: 1,
        }),
        cx,
    );
}

fn drain_sent(view: &Entity<RowHost>, vcx: &mut VisualTestContext) -> Vec<CA> {
    vcx.update(|_, cx| std::mem::take(&mut *view.read(cx).sent.borrow_mut()))
}

fn hold_and_release(
    view: &Entity<RowHost>,
    vcx: &mut VisualTestContext,
    at: Point<Pixels>,
    repaint: bool,
    mutate: impl FnOnce(&mut RowHost, &mut Context<RowHost>),
) -> Vec<CA> {
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    drain_sent(view, vcx);
    vcx.update(|w, cx| {
        view.update(cx, |h, cx| {
            mutate(h, cx);
            cx.notify();
        });
        if !repaint {
            dispatch_left_up(w, at, cx);
        }
    });
    if repaint {
        settle(vcx, 0);
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    }
    settle(vcx, 0);
    drain_sent(view, vcx)
}

fn set_models(st: &mut ComposerState, items: &[(&str, &str, &str)]) {
    st.available_models = items.iter().map(|&(i, n, p)| mk(i, n, p)).collect();
    st.model_picker.available_slugs = items
        .iter()
        .map(|&(_, _, p)| p.to_ascii_lowercase())
        .collect();
}

#[test]
fn p4_stale_active_row_cursor_cleared_across_actions_and_empty_move() {
    let mut st = base_state();
    st.model_picker.favorites.push("nous::beta".into());
    st.apply_action(CA::SetModelFilter("a".into()));
    let arm = |s: &mut ComposerState| {
        assert!(s.apply_action(CA::MoveModelCursor(1)));
        assert_eq!(
            (s.model_cursor, s.model_picker.p2.active_row_cursor),
            (Some(1), Some(1))
        );
    };
    let assert_clean = |s: &ComposerState| {
        assert_eq!(s.model_cursor, None);
        assert_eq!(s.model_picker.p2.active_row_key, None);
        assert_eq!(s.model_picker.p2.active_row_cursor, None);
    };
    // SetSort + Right: removing opened row leaves active_picker_actions() as None.
    arm(&mut st);
    assert!(st.apply_action(CA::Picker(PickerAction::SetSort(ModelPickerSort::Recent))));
    assert_clean(&st);
    assert!(st.apply_action(CA::Picker(PickerAction::OpenActiveSubmenu)));
    assert_eq!(
        (st.model_cursor, st.model_picker.p2.active_row_cursor),
        (None, None)
    );
    assert_eq!(
        st.model_picker.p2.active_row_key.as_deref(),
        Some("nous::alpha")
    );
    set_models(
        &mut st,
        &[("delta", "Delta", "Nous"), ("charlie", "Charlie", "Nous")],
    );
    st.model_picker.p2.open_submenu_key = None;
    assert_eq!(st.active_picker_actions(), None);
    assert!(st.apply_action(CA::MoveModelCursor(1)));
    assert_eq!(
        st.model_picker.p2.active_row_key.as_deref(),
        Some("nous::delta")
    );

    // Positive control: reordered opened row stays targeted, and OpenActiveSubmenu syncs cursor.
    let mut reord = base_state();
    reord.apply_action(CA::SetModelFilter("a".into()));
    reord.apply_action(CA::Picker(PickerAction::SetSort(ModelPickerSort::Recent)));
    reord.model_picker.p2.active_row_cursor = Some(2);
    reord.apply_action(CA::Picker(PickerAction::OpenActiveSubmenu));
    assert_eq!(reord.model_picker.p2.active_row_cursor, None);
    reord.model_picker.p2.recent_models = vec![RecentModelEntry {
        key: "nous::charlie".into(),
        at_ms: 100,
    }];
    assert_eq!(reord.active_picker_actions(), Some((CA::DismissMenu, None)));

    for action in [
        CA::Picker(PickerAction::ToggleFavoritesOnly),
        CA::Picker(PickerAction::ToggleEditMode),
        CA::Picker(PickerAction::ToggleCustomEntry),
    ] {
        let mut s = base_state();
        s.apply_action(CA::SetModelFilter("a".into()));
        arm(&mut s);
        assert!(s.apply_action(action));
        assert_clean(&s);
    }
    for close in [
        CA::Picker(PickerAction::CancelCustomEntry),
        CA::Picker(PickerAction::ToggleCustomEntry),
        CA::Picker(PickerAction::SubmitCustomModel {
            provider: "nous".into(),
            id: "org/new".into(),
        }),
    ] {
        let mut s = base_state();
        s.apply_action(CA::Picker(PickerAction::ToggleCustomEntry));
        (s.model_cursor, s.model_picker.p2.active_row_cursor) = (Some(0), Some(0));
        s.model_picker.p2.active_row_key = Some("custom:nous".into());
        assert!(s.apply_action(close));
        assert_clean(&s);
    }

    // MoveModelCursor on empty rows clears active_row_cursor and stops notifying once clean.
    let mut empty = base_state();
    empty.apply_action(CA::SetModelFilter("a".into()));
    arm(&mut empty);
    set_models(&mut empty, &[("zzz", "Zzz", "Nous")]);
    assert!(empty.apply_action(CA::MoveModelCursor(1)));
    assert_clean(&empty);
    assert!(!empty.apply_action(CA::MoveModelCursor(1)));
}

#[gpui::test]
fn p5_hover_sibling_from_keyboard_submenu_restores_focus_both_themes(cx: &mut TestAppContext) {
    let sub_of = |v: &Entity<RowHost>, cx: &mut gpui::App| {
        v.read(cx).state.model_picker.p2.open_submenu_key.clone()
    };
    for theme in [Theme::dark(), Theme::light()] {
        let hover_fill = theme.floating_hover();
        with_host(cx, base_state(), theme, |view, vcx| {
            vcx.simulate_keystrokes("down right");
            settle(vcx, 0);
            vcx.update(|w, cx| {
                assert_eq!(sub_of(view, cx).as_deref(), Some("nous::beta"));
                assert!(!view.read(cx).bounds.model_search_focused(w, cx));
                assert!(
                    w.painted_quads()
                        .iter()
                        .any(|q| q.background == hover_fill.into())
                );
            });
            let charlie = row_body(vcx, 2);
            vcx.simulate_mouse_move(charlie, None, Modifiers::none());
            settle(vcx, 99);
            vcx.update(|_, cx| assert_eq!(sub_of(view, cx).as_deref(), Some("nous::beta")));
            settle(vcx, 2);
            vcx.update(|w, cx| {
                assert_eq!(sub_of(view, cx).as_deref(), Some("nous::charlie"));
                assert!(view.read(cx).bounds.model_search_focused(w, cx));
            });
            // No queued redraw spin after focus returns (only caret blink on focused search).
            let r0 = vcx.update(|_, cx| view.read(cx).renders.get());
            vcx.run_until_parked();
            let r1 = vcx.update(|_, cx| view.read(cx).renders.get());
            vcx.executor().advance_clock(Duration::from_millis(200));
            vcx.run_until_parked();
            let r2 = vcx.update(|_, cx| view.read(cx).renders.get());
            vcx.executor().advance_clock(Duration::from_millis(200));
            vcx.run_until_parked();
            let r3 = vcx.update(|_, cx| view.read(cx).renders.get());
            assert_eq!(r1, r0);
            assert!(r3 - r1 <= 2 && r3 - r2 <= 1, "{r0}->{r1}->{r2}->{r3}");

            // Search owns navigation again: Down moves cursor, Right re-enters submenu, Escape closes.
            vcx.simulate_keystrokes("down right");
            settle(vcx, 0);
            vcx.update(|_, cx| assert_eq!(sub_of(view, cx).as_deref(), Some("nous::charlie")));
            vcx.simulate_keystrokes("escape");
            settle(vcx, 0);
            vcx.update(|_, cx| assert_eq!(view.read(cx).state.open_menu, ComposerMenu::None));
        });
    }

    // Direct Escape immediately after hover-sibling switch (without Down/Right) also closes.
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        vcx.simulate_keystrokes("down right");
        settle(vcx, 0);
        let charlie = row_body(vcx, 2);
        vcx.simulate_mouse_move(charlie, None, Modifiers::none());
        settle(vcx, 101);
        vcx.simulate_keystrokes("escape");
        settle(vcx, 0);
        vcx.update(|_, cx| assert_eq!(view.read(cx).state.open_menu, ComposerMenu::None));
    });

    // Returning to keyboard-owned row before 100ms cancels switch.
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        vcx.simulate_keystrokes("down right");
        settle(vcx, 0);
        let (beta, charlie) = (row_body(vcx, 1), row_body(vcx, 2));
        vcx.simulate_mouse_move(charlie, None, Modifiers::none());
        settle(vcx, 50);
        vcx.simulate_mouse_move(beta, None, Modifiers::none());
        settle(vcx, 120);
        vcx.update(|_, cx| assert_eq!(sub_of(view, cx).as_deref(), Some("nous::beta")));
        vcx.simulate_keystrokes("escape");
        settle(vcx, 0);
        vcx.update(|_, cx| assert_eq!(view.read(cx).state.open_menu, ComposerMenu::None));
    });
}

#[gpui::test]
fn p6_reauth_and_custom_rows_reject_stale_press_before_and_after_redraw(cx: &mut TestAppContext) {
    let reauth = |pair: [(&str, &str); 2]| {
        pair.map(|(s, n)| ExpiredProviderRow {
            slug: s.into(),
            name: n.into(),
            email: None,
        })
        .to_vec()
    };
    let with_reauth = |pair| {
        let mut st = base_state();
        st.model_picker.p2.expired_providers = reauth(pair);
        st
    };

    for theme in [Theme::dark(), Theme::light()] {
        for repaint in [false, true] {
            let st = with_reauth([("alpha-p", "AlphaP"), ("beta-p", "BetaP")]);
            with_host(cx, st, theme, |view, vcx| {
                let b0 = vcx.debug_bounds("composer-model-reauth-0").unwrap();
                let sent = hold_and_release(view, vcx, b0.center(), repaint, |h, _| {
                    h.pin_and_reconcile(|s| {
                        s.model_picker.p2.expired_providers =
                            reauth([("beta-p", "BetaP"), ("zeta-p", "ZetaP")]);
                    });
                });
                assert!(sent.is_empty(), "stale reauth fired (repaint={repaint})");
                if repaint {
                    assert_eq!(b0, vcx.debug_bounds("composer-model-reauth-0").unwrap());
                }
                vcx.simulate_click(b0.center(), Modifiers::none());
                settle(vcx, 0);
                assert_eq!(
                    drain_sent(view, vcx),
                    [
                        CA::Picker(PickerAction::ReconnectProvider("beta-p".into())),
                        CA::Focus
                    ]
                );
            });
        }
    }

    // Reauth: same-target retained across unrelated refresh, dropped on reopen and A->B->A.
    let st = with_reauth([("alpha-p", "AlphaP"), ("beta-p", "BetaP")]);
    with_host(cx, st, Theme::dark(), |view, vcx| {
        let at = vcx
            .debug_bounds("composer-model-reauth-0")
            .unwrap()
            .center();
        let sent = hold_and_release(view, vcx, at, false, |h, _| h.pin_and_reconcile(|_| {}));
        assert_eq!(
            sent,
            [
                CA::Picker(PickerAction::ReconnectProvider("alpha-p".into())),
                CA::Focus
            ]
        );
    });
    let st = with_reauth([("alpha-p", "AlphaP"), ("beta-p", "BetaP")]);
    with_host(cx, st, Theme::dark(), |view, vcx| {
        let at = vcx
            .debug_bounds("composer-model-reauth-0")
            .unwrap()
            .center();
        assert!(hold_and_release(view, vcx, at, false, |h, cx| h.reopen_session(cx)).is_empty());
    });
    let st = with_reauth([("alpha-p", "AlphaP"), ("beta-p", "BetaP")]);
    with_host(cx, st, Theme::dark(), |view, vcx| {
        let at = vcx
            .debug_bounds("composer-model-reauth-0")
            .unwrap()
            .center();
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        drain_sent(view, vcx);
        for pair in [
            [("beta-p", "BetaP"), ("zeta-p", "ZetaP")],
            [("alpha-p", "AlphaP"), ("beta-p", "BetaP")],
        ] {
            vcx.update(|_, cx| {
                view.update(cx, |h, cx| {
                    h.pin_and_reconcile(|s| s.model_picker.p2.expired_providers = reauth(pair));
                    cx.notify();
                });
            });
            settle(vcx, 0);
        }
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        settle(vcx, 0);
        assert!(drain_sent(view, vcx).is_empty());
    });

    // Custom target: includes matching existing model_id when checking same-update rejection
    // (proving SelectModelFrom also stays skipped) and identical bounds across repaint.
    let custom_state = |provs: &[(&str, &str)], match_id: bool| {
        let mut st = base_state();
        st.available_models = provs
            .iter()
            .enumerate()
            .map(|(i, &(slug, name))| {
                let id = if match_id && i == 0 && slug == "nous" {
                    "org/custom-1"
                } else {
                    "m"
                };
                mk(id, "M", name)
            })
            .collect();
        st.model_picker.available_slugs = provs.iter().map(|&(s, _)| s.into()).collect();
        st.model_filter = "org/custom-1".into();
        st
    };
    for repaint in [false, true] {
        let st = custom_state(&[("nous", "Nous"), ("openrouter", "OpenRouter")], false);
        with_host(cx, st, Theme::dark(), |view, vcx| {
            let b0 = vcx.debug_bounds("composer-model-custom-0").unwrap();
            let sent = hold_and_release(view, vcx, b0.center(), repaint, |h, _| {
                h.pin_and_reconcile(|s| {
                    let next =
                        custom_state(&[("openrouter", "OpenRouter"), ("zprov", "ZProv")], false);
                    (s.available_models, s.model_picker.available_slugs) =
                        (next.available_models, next.model_picker.available_slugs);
                });
            });
            assert!(
                sent.is_empty(),
                "stale custom target fired (repaint={repaint})"
            );
            if repaint {
                assert_eq!(b0, vcx.debug_bounds("composer-model-custom-0").unwrap());
            }
            vcx.simulate_click(b0.center(), Modifiers::none());
            settle(vcx, 0);
            assert_eq!(
                drain_sent(view, vcx),
                [
                    CA::Picker(PickerAction::SubmitCustomModel {
                        provider: "openrouter".into(),
                        id: "org/custom-1".into(),
                    }),
                    CA::SelectModelFrom {
                        provider: "openrouter".into(),
                        id: "org/custom-1".into(),
                    },
                    CA::Focus,
                ]
            );
        });
    }

    // Even when `org/custom-1` matches an existing `nous` family row (custom row at flat_idx 1),
    // rejecting SubmitCustomModel after a filter change suppresses SelectModelFrom too.
    let st = custom_state(&[("nous", "Nous"), ("openrouter", "OpenRouter")], true);
    with_host(cx, st, Theme::dark(), |view, vcx| {
        let at = vcx
            .debug_bounds("composer-model-custom-1")
            .unwrap()
            .center();
        let sent = hold_and_release(view, vcx, at, false, |h, _| {
            h.state
                .apply_action(CA::SetModelFilter("org/custom".into()));
        });
        assert!(sent.is_empty());
    });

    // Slug change across redraw drops press; same-target release after unrelated reconcile succeeds.
    let st = custom_state(&[("nous", "Nous"), ("openrouter", "OpenRouter")], false);
    with_host(cx, st, Theme::light(), |view, vcx| {
        let b0 = vcx.debug_bounds("composer-model-custom-0").unwrap();
        let dropped = hold_and_release(view, vcx, b0.center(), true, |h, _| {
            h.state
                .apply_action(CA::SetModelFilter("org/custom-2".into()));
        });
        assert!(dropped.is_empty());
        assert_eq!(b0, vcx.debug_bounds("composer-model-custom-0").unwrap());
        let kept = hold_and_release(view, vcx, b0.center(), false, |h, _| {
            h.pin_and_reconcile(|_| {})
        });
        assert_eq!(
            kept,
            [
                CA::Picker(PickerAction::SubmitCustomModel {
                    provider: "nous".into(),
                    id: "org/custom-2".into(),
                }),
                CA::SelectModelFrom {
                    provider: "nous".into(),
                    id: "org/custom-2".into()
                },
                CA::Focus,
            ]
        );
    });
}

#[gpui::test]
fn p7_fast_ultrafast_swap_rejects_unsupported_service_tier(cx: &mut TestAppContext) {
    let omega = |fast, ultrafast, saved: Option<&str>| {
        let mut st = base_state();
        st.model_picker.p2.row_caps.insert(
            "nous::beta".into(),
            RowEditCaps {
                fast_param: fast,
                ultrafast,
                saved_service_tier: saved.map(str::to_owned),
                ..RowEditCaps::default()
            },
        );
        st
    };
    for (f, u, saved, sel) in [
        (true, false, None, "composer-model-sub-fast"),
        (false, true, None, "composer-model-sub-ultrafast"),
        (true, false, Some("priority"), "composer-model-sub-fast"),
        (
            false,
            true,
            Some("ultrafast"),
            "composer-model-sub-ultrafast",
        ),
    ] {
        with_host(cx, omega(f, u, saved), Theme::dark(), |view, vcx| {
            vcx.simulate_keystrokes("down right");
            settle(vcx, 0);
            let at = vcx.debug_bounds(sel).unwrap().center();
            let sent = hold_and_release(view, vcx, at, false, |h, _| {
                h.pin_and_reconcile(|s| {
                    let c = s.model_picker.p2.row_caps.get_mut("nous::beta").unwrap();
                    (c.fast_param, c.ultrafast) = (!f, !u);
                });
            });
            assert!(
                sent.is_empty(),
                "stale tier click fired for {sel} saved={saved:?}"
            );
        });
    }
    // Positive control: turning off fast when fast remains supported succeeds.
    with_host(
        cx,
        omega(true, false, Some("priority")),
        Theme::dark(),
        |view, vcx| {
            vcx.simulate_keystrokes("down right");
            settle(vcx, 0);
            let at = vcx
                .debug_bounds("composer-model-sub-fast")
                .unwrap()
                .center();
            let sent = hold_and_release(view, vcx, at, false, |h, _| h.pin_and_reconcile(|_| {}));
            assert!(matches!(
                sent.as_slice(),
                [CA::Picker(PickerAction::SetRowPreset { patch, .. })]
                    if patch.service_tier == Some(Some("normal".into()))
            ));
        },
    );
    // Active EffortOption fallback, fast_variant without fast_param, unknown/empty tiers.
    let mut st = base_state();
    st.model_picker.p2.open_submenu_key = Some("nous::alpha".into());
    st.options = vec![EffortOption::Fast(true)];
    st.model_picker.p2.row_caps.insert(
        "nous::alpha".into(),
        RowEditCaps {
            fast_param: true,
            ..RowEditCaps::default()
        },
    );
    let preset = |active, tier: Option<Option<&str>>, fv| {
        CA::Picker(PickerAction::SetRowPreset {
            provider: "nous".into(),
            id: if active { "alpha" } else { "beta" }.into(),
            active,
            patch: RowPresetPatch {
                service_tier: tier.map(|t| t.map(str::to_owned)),
                fast_variant: fv,
                ..RowPresetPatch::default()
            },
        })
    };
    assert!(st.picker_target_present(&preset(true, Some(Some("normal")), None)));
    st.model_picker
        .p2
        .row_caps
        .get_mut("nous::alpha")
        .unwrap()
        .fast_param = false;
    assert!(!st.picker_target_present(&preset(true, Some(Some("normal")), None)));
    st.model_picker.p2.open_submenu_key = Some("nous::beta".into());
    st.model_picker.p2.row_caps.insert(
        "nous::beta".into(),
        RowEditCaps {
            fast_variant_id: Some("beta-fast".into()),
            ..RowEditCaps::default()
        },
    );
    assert!(st.picker_target_present(&preset(false, Some(Some("priority")), Some(true))));
    assert!(!st.picker_target_present(&preset(false, Some(Some("priority")), None)));
    assert!(!st.picker_target_present(&preset(false, Some(Some("turbo")), None)));
    assert!(!st.picker_target_present(&preset(false, Some(None), None)));
    assert!(!st.picker_target_present(&preset(false, None, None)));
}

#[gpui::test]
fn p9_same_update_filter_and_mode_reject_filtered_row_without_penalizing_routine_click(
    cx: &mut TestAppContext,
) {
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        let beta = row_body(vcx, 1);
        vcx.update(|_, cx| view.read(cx).action_checks.set(0));
        vcx.simulate_click(beta, Modifiers::none());
        settle(vcx, 0);
        vcx.update(|_, cx| {
            assert_eq!(view.read(cx).action_checks.get(), 0);
            assert_eq!(view.read(cx).state.model_id, "beta");
        });
    });

    for action in [
        CA::SetModelFilter("zzzz-nomatch".into()),
        CA::SetModelProviderFilter(Some("other".into())),
        CA::Picker(PickerAction::ToggleFavoritesOnly),
        CA::Picker(PickerAction::ToggleEditMode),
        CA::Picker(PickerAction::ToggleCustomEntry),
    ] {
        with_host(cx, base_state(), Theme::dark(), |view, vcx| {
            let beta = row_body(vcx, 1);
            let sent = hold_and_release(view, vcx, beta, false, |h, _| {
                h.action_checks.set(0);
                assert!(h.state.apply_action(action.clone()));
            });
            assert!(sent.is_empty(), "stale click fired after {action:?}");
            vcx.update(|_, cx| {
                assert!(view.read(cx).action_checks.get() >= 1);
                assert_eq!(view.read(cx).state.model_id, "alpha");
            });
        });
    }

    // Same-update CloseSubmenu rejects held submenu effort click; slug change rejects custom click.
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        vcx.simulate_keystrokes("down right");
        settle(vcx, 0);
        let eff = vcx
            .debug_bounds("composer-model-sub-effort-0")
            .unwrap()
            .center();
        let sent = hold_and_release(view, vcx, eff, false, |h, _| {
            assert!(h.state.apply_action(CA::Picker(PickerAction::CloseSubmenu)));
        });
        assert!(sent.is_empty());
    });
    let mut cst = base_state();
    cst.model_filter = "org/custom-1".into();
    with_host(cx, cst, Theme::dark(), |view, vcx| {
        let at = vcx
            .debug_bounds("composer-model-custom-0")
            .unwrap()
            .center();
        let sent = hold_and_release(view, vcx, at, false, |h, _| {
            assert!(
                h.state
                    .apply_action(CA::SetModelFilter("org/custom-2".into()))
            );
        });
        assert!(sent.is_empty());
    });

    // Unrelated ComposerState filter bump still permits a valid click on an unchanged window.
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        let beta = row_body(vcx, 1);
        let sent = hold_and_release(view, vcx, beta, false, |_, _| {
            let mut other = base_state();
            assert!(other.apply_action(CA::SetModelFilter("zzzz".into())));
        });
        assert!(
            sent.iter()
                .any(|a| matches!(a, CA::SelectModelFrom { id, .. } if id == "beta"))
        );
    });

    // Filter keeping beta allows release; post-paint click after ClearModelFilters stays cheap.
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        let beta = row_body(vcx, 1);
        let sent = hold_and_release(view, vcx, beta, false, |h, _| {
            assert!(h.state.apply_action(CA::SetModelFilter("bet".into())));
        });
        assert!(
            sent.iter()
                .any(|a| matches!(a, CA::SelectModelFrom { id, .. } if id == "beta"))
        );
    });
    with_host(cx, base_state(), Theme::dark(), |view, vcx| {
        vcx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.state.apply_action(CA::SetModelFilter("zzzz".into()));
                h.state.apply_action(CA::ClearModelFilters);
                cx.notify();
            });
        });
        settle(vcx, 0);
        vcx.update(|_, cx| view.read(cx).action_checks.set(0));
        let beta = row_body(vcx, 1);
        vcx.simulate_click(beta, Modifiers::none());
        settle(vcx, 0);
        vcx.update(|_, cx| {
            assert_eq!(view.read(cx).action_checks.get(), 0);
            assert_eq!(view.read(cx).state.model_id, "beta");
        });
    });
}
