//! Drive the actual picker, including the composer's key capture and deferred child.
use super::*;
use gpui::{
    Context, Entity, EntityInputHandler, MouseButton, ParentElement, Pixels, Point, Render,
    ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TouchPhase, VisualTestContext, Window,
    div, point,
};
use std::time::Duration;

struct Host {
    state: ComposerState,
    bounds: TriggerBounds,
    sent: Vec<CA>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        div().size_full().flex().flex_col().justify_end().child(
            crate::view::render_composer_with_bounds(
                &self.state,
                None,
                &self.bounds,
                &Theme::dark(),
                move |a, _, cx| {
                    weak.update(cx, |host, cx| {
                        host.sent.push(a.clone());
                        host.state.apply_action(a);
                        cx.notify();
                    })
                    .unwrap();
                },
            ),
        )
    }
}

fn host(cx: &mut TestAppContext, count: usize) -> (Entity<Host>, &mut VisualTestContext) {
    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        model_id: "a".into(),
        available_models: vec![
            mk("a", "Alpha", "Nous"),
            mk("b", "Beta", "Nous"),
            mk("c", "Charlie", "Nous"),
        ],
        ..Default::default()
    };
    state.available_models[0].is_selected = true;
    for i in 3..count {
        state
            .available_models
            .push(mk(&format!("m{i}"), "More", "Nous"));
    }
    state.model_picker.available_slugs = vec!["nous".into(); count];
    state.model_picker.slug_grouped = true;
    let caps = &mut state.model_picker.p2.row_caps;
    caps.insert(
        "nous::b".into(),
        RowEditCaps {
            reasoning: true,
            effort_levels: vec![EL::Low, EL::High],
            ..Default::default()
        },
    );
    caps.insert("nous::c".into(), RowEditCaps::default());
    let (view, cx) = cx.add_window_view(|_, _| Host {
        state,
        bounds: TriggerBounds::new(),
        sent: vec![],
    });
    settle(cx, 0);
    (view, cx)
}

fn settle(cx: &mut VisualTestContext, ms: u64) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
    cx.refresh().unwrap();
    cx.run_until_parked();
}

fn pos(cx: &mut VisualTestContext, i: usize, right: bool) -> Point<Pixels> {
    let star = cx
        .debug_bounds(
            [
                "composer-model-star-0",
                "composer-model-star-1",
                "composer-model-star-2",
            ][i],
        )
        .unwrap()
        .center();
    let menu = cx.debug_bounds("composer-model-menu").unwrap();
    point(
        if right {
            menu.right() - px(22.)
        } else {
            star.x + px(45.)
        },
        star.y,
    )
}
fn hover(cx: &mut VisualTestContext, p: Point<Pixels>, ms: u64) {
    cx.simulate_mouse_move(p, None, Modifiers::none());
    settle(cx, ms);
}
fn sub(view: &Entity<Host>, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| view.read(cx).state.model_picker.p2.open_submenu_key.clone())
}
fn wheel(cx: &mut VisualTestContext, p: Point<Pixels>) {
    cx.simulate_event(ScrollEvent {
        position: p,
        delta: ScrollDelta::Pixels(point(px(0.), px(-36.))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    settle(cx, 110);
}

#[gpui::test]
fn options_hover_switches_after_delay_and_cancels_on_scroll(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 20);
    let name = pos(cx, 1, false);
    let chevron = pos(cx, 1, true);
    hover(cx, name, 60);
    hover(cx, chevron, 39);
    assert_eq!(sub(&view, cx), None);
    settle(cx, 1);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    let child = cx
        .debug_bounds("composer-model-sub-effort-1")
        .unwrap()
        .center();
    let next = pos(cx, 2, false);
    hover(cx, next, 99);
    hover(cx, child, 101);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    wheel(cx, child);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    cx.simulate_click(child, Modifiers::none());
    settle(cx, 0);
    cx.update(|_, cx| {
        let host = view.read(cx);
        assert_eq!(
            host.state.model_picker.p2.pending_effects.presets[0]
                .patch
                .effort,
            Some(Some("high".into()))
        );
        assert_eq!(host.state.open_menu, ComposerMenu::Model);
    });
    hover(cx, next, 100);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::c"));
    assert!(cx.debug_bounds("composer-model-no-options").is_some());
    assert!(cx.debug_bounds("composer-model-sub-effort-0").is_none());
    wheel(cx, next);
    assert_eq!(sub(&view, cx), None);
    hover(cx, name, 99);
    wheel(cx, name);
    assert_eq!(sub(&view, cx), None);
}

#[gpui::test]
fn options_chevron_and_star_clicks(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    let chev = pos(cx, 1, true);
    cx.simulate_click(
        chev,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    settle(cx, 0);
    let fav = CA::ToggleModelFavorite {
        provider: "nous".into(),
        id: "b".into(),
    };
    cx.update(|_, cx| assert_eq!(view.read(cx).sent, std::slice::from_ref(&fav)));
    let star = cx.debug_bounds("composer-model-star-0").unwrap().center();
    cx.simulate_click(star, Modifiers::none());
    settle(cx, 0);
    cx.update(|_, cx| assert_eq!(view.read(cx).sent, [fav.clone(), fav]));
    let chev = pos(cx, 1, true);
    hover(cx, chev, 101);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    cx.simulate_mouse_down(chev, MouseButton::Left, Modifiers::none());
    settle(cx, 0);
    cx.simulate_mouse_up(chev, MouseButton::Left, Modifiers::none());
    settle(cx, 0);
    cx.update(|_, cx| {
        let host = view.read(cx);
        assert_eq!(host.state.model_id, "b");
        assert_eq!(host.state.open_menu, ComposerMenu::None);
        assert_eq!(
            &host.sent[3..],
            [
                CA::SelectModelFrom {
                    provider: "nous".into(),
                    id: "b".into()
                },
                CA::Focus
            ]
        );
    });
}

#[gpui::test]
fn picker_search_keeps_the_full_editable_width_and_focus_while_filtering(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    let menu = cx.debug_bounds("composer-model-menu").unwrap();
    let footer = cx.debug_bounds("composer-model-footer").unwrap();
    let editor = |cx: &mut VisualTestContext| {
        cx.update(|w, cx| {
            let bounds = &view.read(cx).bounds;
            assert!(bounds.model_search_focused(w, cx));
            bounds
                .model_search_input()
                .unwrap()
                .read(cx)
                .last_bounds
                .unwrap()
        })
    };
    let input = editor(cx);
    cx.simulate_keystrokes("down b e t");
    settle(cx, 0);
    let filtered = cx.debug_bounds("composer-model-menu").unwrap();
    assert_eq!(filtered.bottom(), menu.bottom());
    assert_eq!(menu.size.height - filtered.size.height, px(72.));
    assert_eq!(cx.debug_bounds("composer-model-footer"), Some(footer));
    let typed = editor(cx);
    let offset = |b: gpui::Bounds<Pixels>, m: gpui::Bounds<Pixels>| b.origin - m.origin;
    assert_eq!(offset(typed, filtered), offset(input, menu));
    assert_eq!(typed.size, input.size);
    assert_eq!(typed.size, gpui::size(px(240.), px(20.)));
    cx.update(|w, cx| {
        let host = view.read(cx);
        assert_eq!(host.state.model_filter, "bet");
        assert_eq!(
            host.state.active_model_selection(),
            Some((Some("nous".into()), "b".into()))
        );
        assert_eq!(host.bounds.model_scroll().offset().y, px(0.));
        let tint = Theme::dark().text_brand().opacity(0.14);
        assert!(
            !w.painted_quads()
                .iter()
                .any(|q| q.background == tint.into())
        );
    });
    let search = cx.debug_bounds("composer-model-search").unwrap();
    hover(cx, search.center(), 0);
    let clear = cx.debug_bounds("composer-model-filter-clear").unwrap();
    assert!(clear.right() < typed.left());
    cx.simulate_click(clear.center(), Modifiers::none());
    settle(cx, 0);
    assert_eq!(editor(cx), input);
    cx.update(|_, cx| assert!(view.read(cx).state.model_filter.is_empty()));
}

#[gpui::test]
fn options_search_right_routes_keys_until_left_and_escape(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    let search = cx.update(|window, cx| {
        let bounds = &view.read(cx).bounds;
        assert!(bounds.model_search_focused(window, cx));
        bounds.model_search_input().unwrap()
    });
    cx.simulate_input("bet");
    settle(cx, 0);
    for (anchor, head) in [(3, 1), (1, 3)] {
        cx.update(|window, cx| {
            search.update(cx, |i, cx| {
                i.apply_selection(anchor, head, false, true, window, cx)
            });
            assert_eq!(search.read(cx).selected_range(), 1..3);
        });
        cx.simulate_keystrokes("right");
        assert_eq!(sub(&view, cx), None);
    }
    cx.update(|_, cx| search.update(cx, |i, cx| i.set_cursor_offset(1, cx)));
    cx.simulate_keystrokes("right");
    cx.update(|_, cx| assert_eq!(search.read(cx).selected_range(), 2..2));
    assert_eq!(sub(&view, cx), None);
    cx.simulate_keystrokes("right right");
    settle(cx, 0);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    cx.update(|window, cx| assert!(!view.read(cx).bounds.model_search_focused(window, cx)));
    cx.simulate_keystrokes("down enter");
    settle(cx, 0);
    cx.update(|_, cx| {
        let st = &view.read(cx).state;
        assert_eq!(st.open_menu, ComposerMenu::Model);
        assert_eq!(st.model_id, "a");
        assert_eq!(
            st.model_picker.p2.row_caps["nous::b"]
                .saved_effort
                .as_deref(),
            Some("high")
        );
    });
    cx.simulate_keystrokes("left");
    settle(cx, 0);
    assert_eq!(sub(&view, cx), None);
    cx.update(|window, cx| {
        assert!(view.read(cx).bounds.model_search_focused(window, cx));
        assert_eq!(search.read(cx).selected_range(), 3..3);
        search.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(0..3), "bet", Some(3..3), window, cx)
        });
        assert_eq!(search.read(cx).marked_range(), Some(0..3));
    });
    cx.simulate_keystrokes("right");
    assert_eq!(sub(&view, cx), None);
    cx.update(|window, cx| search.update(cx, |i, cx| i.unmark_text(window, cx)));
    cx.simulate_keystrokes("right");
    settle(cx, 0);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    cx.simulate_keystrokes("escape");
    cx.update(|_, cx| assert_eq!(view.read(cx).state.open_menu, ComposerMenu::None));
}

#[gpui::test]
fn options_name_leaving_outside_and_disabled_rows(cx: &mut TestAppContext) {
    use crate::local_models::LocalDownload;
    let (view, cx) = host(cx, 3);
    cx.update(|_, cx| {
        view.update(cx, |h, cx| {
            let picker = &mut h.state.model_picker;
            picker.refreshing = true;
            picker.p2.local.downloads.push(LocalDownload {
                id: "dl".into(),
                name: "Download".into(),
                percent: Some(10),
                paused: false,
            });
            picker.p2.expired_providers.push(ExpiredProviderRow {
                slug: "expired".into(),
                name: "Expired".into(),
                email: None,
            });
            picker.row_meta.entry("nous::b".into()).or_default().dimmed = true;
            picker.p2.local.loading.insert("b".into(), 47);
            cx.notify();
        })
    });
    settle(cx, 0);
    let name = pos(cx, 2, false);
    let expired = cx.debug_bounds("composer-model-reauth-0").unwrap().center();
    let dl = cx.debug_bounds("composer-local-download").unwrap().center();
    hover(cx, name, 99);
    hover(cx, expired, 110);
    assert_eq!(sub(&view, cx), None);
    hover(cx, dl, 110);
    assert_eq!(sub(&view, cx), None);
    cx.simulate_click(dl, Modifiers::none());
    let refresh = cx
        .debug_bounds("composer-model-refresh composer-model-refresh-spinning")
        .unwrap();
    hover(cx, refresh.center(), 101);
    cx.simulate_click(refresh.center(), Modifiers::none());
    assert!(cx.debug_bounds("composer-model-chevron-0").is_none());
    assert!(cx.debug_bounds("composer-model-chevron-2").is_some());
    hover(cx, name, 100);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    cx.update(|window, cx| {
        let h = view.read(cx);
        assert!(h.bounds.model_search_focused(window, cx));
        assert_eq!(
            h.sent,
            [CA::Picker(PickerAction::OpenSubmenu("nous::b".into()))]
        );
    });
    hover(cx, expired, 99);
    assert!(sub(&view, cx).is_some());
    settle(cx, 1);
    assert_eq!(sub(&view, cx), None);
    hover(cx, name, 100);
    assert!(cx.debug_bounds("composer-model-row-submenu").is_some());
    cx.simulate_click(point(px(2.), px(2.)), Modifiers::none());
    settle(cx, 120);
    cx.update(|_, cx| assert_eq!(view.read(cx).state.open_menu, ComposerMenu::None));
}

#[gpui::test]
fn options_search_reclaims_navigation_after_pointer_return(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    cx.simulate_keystrokes("right");
    settle(cx, 0);
    let search = cx.debug_bounds("composer-model-search").unwrap().center();
    cx.simulate_click(search, Modifiers::none());
    settle(cx, 0);
    cx.update(|window, cx| assert!(view.read(cx).bounds.model_search_focused(window, cx)));
    cx.simulate_keystrokes("down right");
    settle(cx, 0);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    cx.simulate_keystrokes("down up enter");
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).state.model_picker.p2.row_caps["nous::b"]
                .saved_effort
                .as_deref(),
            Some("low")
        )
    });
}

#[gpui::test]
fn options_click_current_and_dismiss_pending(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    let name = pos(cx, 0, false);
    hover(cx, name, 90);
    cx.simulate_click(name, Modifiers::none());
    settle(cx, 150);
    cx.update(|_, cx| {
        let h = view.read(cx);
        assert_eq!(h.state.open_menu, ComposerMenu::None);
        assert_eq!(h.sent, [CA::DismissMenu, CA::Focus]);
    });
}

#[gpui::test]
fn options_special_target_and_scroll_boundary(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    let name = pos(cx, 1, false);
    hover(cx, name, 101);
    wheel(cx, name);
    assert_eq!(
        sub(&view, cx).as_deref(),
        Some("nous::b"),
        "a short list did not scroll"
    );
    cx.simulate_input("example/custom");
    settle(cx, 0);
    let target = cx.debug_bounds("composer-model-custom-0").unwrap();
    hover(cx, target.center(), 101);
    assert!(cx.debug_bounds("composer-model-chevron-0").is_none());
    cx.simulate_keystrokes("right");
    assert_eq!(sub(&view, cx), None);
    cx.update(|w, cx| assert!(view.read(cx).bounds.model_search_focused(w, cx)));
}

#[gpui::test]
fn options_fast_variant_and_context_use_the_same_live_row(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    cx.update(|_, cx| {
        view.update(cx, |h, cx| {
            h.state.model_id = "a-fast".into();
            let picker = &mut h.state.model_picker;
            picker
                .row_meta
                .entry("nous::a".into())
                .or_default()
                .active_variant_id = Some("a-fast".into());
            picker.p2.row_caps.insert(
                "nous::a".into(),
                RowEditCaps {
                    fast_variant_id: Some("a-fast".into()),
                    context_variant_id: Some("a-900k".into()),
                    ..Default::default()
                },
            );
            cx.notify();
        })
    });
    settle(cx, 0);
    cx.simulate_keystrokes("right");
    settle(cx, 0);
    let fast = cx.debug_bounds("composer-model-sub-fast").unwrap();
    cx.simulate_click(fast.center(), Modifiers::none());
    settle(cx, 0);
    cx.simulate_keystrokes("down enter");
    cx.update(|_, cx| {
        let state = &view.read(cx).state;
        let writes = &state.model_picker.p2.pending_effects.presets;
        assert_eq!(writes.len(), 2);
        assert!(
            writes
                .iter()
                .all(|w| w.active && w.provider == "nous" && w.id == "a")
        );
        assert_eq!(writes[0].patch.fast_variant, Some(false));
        assert_eq!(writes[1].patch.extended_context, Some(true));
        assert_eq!(state.open_menu, ComposerMenu::Model);
    });
}

#[gpui::test]
fn options_absent_vs_empty_and_edit(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    cx.simulate_keystrokes("right");
    settle(cx, 0);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::a"));
    assert!(cx.debug_bounds("composer-model-sub-effort-6").is_some());
    assert!(cx.debug_bounds("composer-model-sub-effort-7").is_none());
    cx.simulate_keystrokes("left down down right");
    settle(cx, 0);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::c"));
    assert!(cx.debug_bounds("composer-model-no-options").is_some());
    cx.simulate_keystrokes("enter");
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::c"));
    cx.simulate_keystrokes("left");
    cx.update(|_, cx| {
        view.update(cx, |h, cx| {
            assert!(
                h.state
                    .apply_action(CA::Picker(PickerAction::ToggleEditMode))
            );
            cx.notify();
        })
    });
    settle(cx, 0);
    assert!(cx.debug_bounds("composer-model-chevron-0").is_none());
    cx.simulate_keystrokes("right");
    assert_eq!(sub(&view, cx), None);
}

#[gpui::test]
fn keyboard_effort_tracks_the_value_not_the_slot(cx: &mut TestAppContext) {
    let (view, cx) = host(cx, 3);
    cx.simulate_keystrokes("down right");
    settle(cx, 0);
    assert_eq!(sub(&view, cx).as_deref(), Some("nous::b"));
    let levels = |cx: &mut VisualTestContext, levels| {
        cx.update(|_, cx| {
            view.update(cx, |h, cx| {
                h.state
                    .model_picker
                    .p2
                    .row_caps
                    .get_mut("nous::b")
                    .unwrap()
                    .effort_levels = levels;
                cx.notify();
            })
        });
        settle(cx, 0);
    };
    levels(cx, vec![EL::Medium, EL::High]);
    cx.simulate_keystrokes("enter");
    cx.update(|_, cx| {
        assert!(
            view.read(cx)
                .state
                .model_picker
                .p2
                .pending_effects
                .presets
                .is_empty()
        )
    });
    cx.simulate_keystrokes("down");
    levels(cx, vec![EL::Low, EL::Medium, EL::High]);
    cx.simulate_keystrokes("enter left");
    cx.update(|w, cx| {
        let host = view.read(cx);
        let writes = &host.state.model_picker.p2.pending_effects.presets;
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].patch.effort, Some(Some("medium".into())));
        assert!(host.bounds.model_search_focused(w, cx));
    });
}
