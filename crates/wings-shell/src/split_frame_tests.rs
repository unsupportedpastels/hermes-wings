use super::*;
use crate::split_layout::{Area, Edge, Place, Tab};
use gpui::{
    Context, Modifiers, MouseDownEvent, Render, TestAppContext, VisualTestContext, WindowHandle,
    canvas, point, size,
};
use wings_ui::scale::{interface_scale, set_interface_scale};

// This leaf has no platform or webview dependency. Deny the protocol crate's OS adapter.
fn install_test_guards() {
    wings_protocol::credentials::deny_os_keychain();
}

struct Page {
    layout: Rc<SplitLayout>,
    theme: Theme,
    area: SplitArea,
    bounds: HashMap<PaneId, SplitArea>,
    commits: usize,
    controls: Option<gestures::Controls>,
    presses: Rc<Cell<Option<PaneId>>>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bodies = HashMap::new();
        if let Some(controls) = &mut self.controls {
            controls.retain_stops(&self.layout);
        }
        for pane in self.layout.panes() {
            let id = pane.id();
            let record = self.bounds.entry(id).or_default().clone();
            let presses = self.presses.clone();
            let body = div()
                .size_full()
                .on_mouse_down(MouseButton::Left, move |_, _, _| presses.set(Some(id)))
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let local = window.use_keyed_state("body-local", cx, |_, _| id);
                            assert_eq!(*local.read(cx), id);
                            record.set(Some(bounds));
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                );
            let body = match &mut self.controls {
                Some(controls) => {
                    controls.body(self.layout.chat_of(pane.active()).unwrap(), body, cx)
                }
                None => body.into_any_element(),
            };
            bodies.insert(id, body);
        }
        let weak = cx.weak_entity();
        let handler: SeamHandler = Rc::new(move |change, _, cx| {
            weak.update(cx, |page, cx| {
                if let Some(controls) = &mut page.controls {
                    controls.callbacks += 1;
                }
                if change.apply(Rc::make_mut(&mut page.layout)) {
                    page.commits += 1;
                    cx.notify();
                }
            })
            .unwrap();
        });
        let root = match &self.controls {
            Some(controls) => controls.root(),
            None => div(),
        };
        root.size_full()
            .px(px(20.))
            .py(px(10.))
            .child(render_splits_with_focus(
                self.layout.clone(),
                bodies,
                &self.area,
                &self.theme,
                &handler,
                self.controls.as_ref().map(gestures::Controls::fallback),
            ))
    }
}

struct Rig {
    window: WindowHandle<Page>,
    vcx: VisualTestContext,
    original_scale: f32,
}

impl Drop for Rig {
    fn drop(&mut self) {
        set_interface_scale(self.original_scale);
    }
}

impl Rig {
    fn new(
        cx: &mut TestAppContext,
        theme: Theme,
        scale: f32,
        width: f32,
        layout: SplitLayout,
    ) -> Self {
        install_test_guards();
        let original_scale = interface_scale();
        set_interface_scale(scale);
        let window = cx.add_window(|_, _| Page {
            layout: Rc::new(layout),
            theme,
            area: SplitArea::default(),
            bounds: HashMap::new(),
            commits: 0,
            controls: None,
            presses: Rc::default(),
        });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        let mut rig = Self {
            window,
            vcx,
            original_scale,
        };
        rig.resize(width);
        rig
    }

    fn resize(&mut self, width: f32) {
        self.vcx.simulate_resize(size(px(width), px(620.)));
        self.settle();
    }

    fn settle(&mut self) {
        self.vcx.run_until_parked();
    }

    fn read<T>(&self, f: impl FnOnce(&Page) -> T) -> T {
        self.window.read_with(&self.vcx, |page, _| f(page)).unwrap()
    }

    fn body(&self, chat: &str) -> Bounds<Pixels> {
        self.read(|page| {
            page.bounds[&page.layout.pane_of(chat).unwrap()]
                .get()
                .unwrap()
        })
    }

    fn assert_layout(&self, width: f32) {
        let area = Area::new(20., 10., f64::from(width) - 40., 600.);
        self.read(|page| {
            assert_eq!(
                page.area.get(),
                Some(Bounds::new(
                    point(px(20.), px(10.)),
                    size(px(width - 40.), px(600.))
                ))
            );
            for (id, expected) in page.layout.arrange(area, width.into()).panes {
                let got = page.bounds[&id].get().unwrap();
                let actual = [got.origin.x, got.origin.y, got.size.width, got.size.height];
                let want = [expected.x, expected.y, expected.width, expected.height];
                for (a, b) in actual.into_iter().zip(want) {
                    assert!(
                        (a - px(b as f32)).abs() <= px(0.85),
                        "{id:?}: actual {actual:?} vs design {want:?}"
                    );
                }
            }
        });
    }

    fn key(&mut self, key: &'static str) {
        self.vcx.simulate_keystrokes(key);
        self.settle();
    }

    fn next(&mut self) {
        // Tab traversal is owned by the workspace, not the split frame.
        self.vcx.update(|window, cx| window.focus_next(cx));
        self.settle();
    }
}

#[path = "split_gesture_tests.rs"]
mod gestures;

fn pair() -> SplitLayout {
    let mut layout = SplitLayout::new(Some("a".into()));
    layout.open("b", None, Place::Edge(Edge::Right));
    layout
}

#[gpui::test]
fn nested_and_narrow_panes_fill_the_measured_slot(cx: &mut TestAppContext) {
    for (theme, scale) in [(Theme::dark(), 1.), (Theme::light(), 1.5)] {
        let mut layout = pair();
        layout.open("c", None, Place::Edge(Edge::Bottom));
        layout.open("d", None, Place::Edge(Edge::Right));
        let mut rig = Rig::new(cx, theme, scale, 1600., layout);
        for width in [1600., 470., 1000., 1013.] {
            rig.resize(width);
            rig.assert_layout(width);
            assert_eq!(
                rig.body("a").right(),
                rig.body("b").origin.x,
                "{width} at {scale}"
            );
            assert_eq!(rig.body("c").right(), rig.body("d").origin.x);
            assert_eq!(rig.body("d").right(), px(width - 20.));
        }
    }
}

#[gpui::test]
fn drag_previews_from_press_and_commits_once_on_release(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, Theme::light(), 1.5, 1000., pair());
    let start = point(px(504.), px(300.));
    let left = MouseButton::Left;
    let m = Modifiers::none();
    rig.vcx.simulate_mouse_move(start, None, m);
    rig.vcx.simulate_mouse_down(start, left, m);
    for (dx, w) in [(42., 522.), (300., 640.), (0., 480.), (-50., 430.)] {
        rig.vcx
            .simulate_mouse_move(start + point(px(dx), px(0.)), left, m);
        rig.settle();
        assert_eq!(rig.body("a").size.width, px(w));
        assert_eq!(rig.read(|p| p.commits), 0);
    }
    let end = start - point(px(50.), px(0.));
    rig.vcx.simulate_mouse_up(end, left, m);
    rig.settle();
    assert_eq!(rig.read(|p| p.commits), 1);
    assert_eq!(rig.body("a").size.width, px(430.));
    assert_eq!(rig.read(|p| p.layout.focused_tab().clone()), Tab::chat("b"));
    assert_eq!(rig.read(|p| p.presses.get()), None);
    rig.assert_layout(1000.);
    let pos = point(px(453.), px(300.));
    rig.vcx.simulate_mouse_move(pos, None, m);
    rig.vcx.simulate_event(MouseDownEvent {
        position: pos,
        button: left,
        click_count: 2,
        modifiers: m,
        first_mouse: false,
    });
    assert_eq!(
        rig.read(|p| p.commits),
        1,
        "double click is not complete yet"
    );
    rig.vcx.simulate_mouse_up(pos, left, m);
    rig.settle();
    assert_eq!(rig.body("a").size.width, px(480.));
    assert_eq!(rig.read(|p| p.commits), 2);
}

#[gpui::test]
fn tab_focus_keyboard_steps_and_resets_each_axis(cx: &mut TestAppContext) {
    let mut layout = pair();
    layout.open("c", None, Place::Edge(Edge::Bottom));
    let mut rig = Rig::new(cx, Theme::dark(), 1.5, 1000., layout);
    rig.next();
    for (key, width) in [
        ("right", 496.),
        ("shift-left", 432.),
        ("down", 432.),
        ("home", 220.),
        ("end", 640.),
        ("enter", 480.),
    ] {
        rig.key(key);
        assert_eq!(rig.body("a").size.width, px(width), "{key}");
    }
    rig.next();
    for (key, height) in [
        ("up", 284.),
        ("shift-down", 348.),
        ("left", 348.),
        ("end", 520.),
        ("home", 80.),
        ("enter", 300.),
    ] {
        rig.key(key);
        assert_eq!(rig.body("b").size.height, px(height), "{key}");
    }
    assert_eq!(rig.read(|p| p.commits), 10);
    assert_eq!(rig.read(|p| p.layout.focused_tab().clone()), Tab::chat("c"));
}

impl Rig {
    fn edit(&mut self, change: impl FnOnce(&mut SplitLayout)) {
        self.window
            .update(&mut self.vcx, |page, _, cx| {
                change(Rc::make_mut(&mut page.layout));
                cx.notify();
            })
            .unwrap();
        self.settle();
    }

    fn move_to(&mut self, pos: Point<Pixels>, pressed: bool) {
        self.vcx
            .simulate_mouse_move(pos, pressed.then_some(MouseButton::Left), Modifiers::none());
        self.settle();
    }

    fn has_fill(&mut self, rect: Bounds<Pixels>, color: gpui::Hsla) -> bool {
        self.vcx.update(|w, _| {
            w.painted_quads()
                .iter()
                .any(|q| q.bounds == rect.scale(w.scale_factor()) && q.background == color.into())
        })
    }

    fn tree(&mut self) -> String {
        self.vcx.update(|w, _| w.debug_a11y_tree_json()).unwrap()
    }
}

#[gpui::test]
fn seam_paint_and_trailing_hit_band_do_not_steal_focus(cx: &mut TestAppContext) {
    for (theme, scale) in [(Theme::light(), 1.), (Theme::dark(), 2.)] {
        let mut rig = Rig::new(cx, theme, scale, 1000., pair());
        rig.vcx.simulate_scale_factor_change(1.);
        rig.vcx.simulate_accessibility_activation();
        let pos = |x| point(px(x), px(250.));
        let bar = |x, w| Bounds::new(point(px(x), px(10.)), size(px(w), px(600.)));
        let hover = theme.token_color("ui-sash-hover-border", colors::UI_SASH_HOVER_BORDER);
        let divider = theme.border_divider();
        rig.move_to(pos(499.), false);
        let (line, ink) = if scale == 1. {
            (bar(500., 2.), divider.opacity(0.5))
        } else {
            (bar(500.5, 1.), divider)
        };
        assert!(rig.has_fill(line, ink), "missing hairline {line:?}");
        assert!(!rig.has_fill(bar(499., 4.), hover));
        let tree = rig.tree();
        assert!(tree.contains("\"numeric_value\": 50"));
        assert!(tree.contains(strings::ZONES_RESIZE_PANES));
        assert!(tree.contains("Vertical"));
        for (x, chat) in [
            (499., Some("a")),
            (500., None),
            (507., None),
            (509., Some("b")),
        ] {
            rig.read(|p| p.presses.set(None));
            rig.move_to(pos(x), false);
            assert_eq!(
                rig.has_fill(bar(499., 4.), hover),
                chat.is_none(),
                "hover {x}"
            );
            rig.vcx.simulate_click(pos(x), Modifiers::none());
            rig.settle();
            rig.read(|p| {
                assert_eq!(
                    p.presses.get(),
                    chat.and_then(|id| p.layout.pane_of(id)),
                    "hit {x}"
                )
            });
        }
        assert_eq!(rig.read(|p| p.commits), 0);
        assert!(rig.vcx.update(|w, cx| w.focused(cx).is_none()));
        rig.next();
        rig.key("up");
        assert!(rig.has_fill(bar(499., 4.), hover));
    }
}

#[gpui::test]
fn a_drag_cascades_only_on_the_side_that_first_needed_two_donors(cx: &mut TestAppContext) {
    let mut layout = pair();
    for chat in ["c", "d"] {
        layout.open(chat, None, Place::Edge(Edge::Right));
    }
    let seam = layout.arrange(Area::new(0., 0., 2000., 600.), 2040.).seams[1];
    layout.reset_seam(&seam);
    let mut rig = Rig::new(cx, Theme::dark(), 1., 2040., layout);
    let pos = |x| point(px(x), px(300.));
    let m = Modifiers::none();
    rig.move_to(pos(1024.), false);
    rig.vcx
        .simulate_mouse_down(pos(1024.), MouseButton::Left, m);
    for (to, expected) in [
        (1023., [500., 499., 501., 500.]),
        (1500., [500., 860., 320., 320.]),
        (524., [500., 320., 680., 500.]),
    ] {
        rig.move_to(pos(to), true);
        assert_eq!(
            ["a", "b", "c", "d"].map(|id| design(rig.body(id).size.width)),
            expected
        );
    }
    rig.vcx.simulate_mouse_up(pos(524.), MouseButton::Left, m);
    rig.settle();
    assert_eq!(rig.read(|p| p.commits), 1);
    rig.assert_layout(2040.);
}

#[gpui::test]
fn close_and_restore_keep_the_survivor_front_and_reject_a_retired_drag(cx: &mut TestAppContext) {
    let mut layout = pair();
    layout.open("c", None, Place::END);
    let main = layout.pane_of("a").unwrap();
    let aside = layout.pane_of("b").unwrap();
    let mut rig = Rig::new(cx, Theme::light(), 1., 1000., layout);
    let start = point(px(502.), px(350.));
    let end = point(px(560.), px(350.));
    rig.move_to(start, false);
    rig.vcx
        .simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    rig.move_to(end, true);
    assert_eq!(rig.body("a").size.width, px(538.));
    rig.edit(|l| {
        // Change the trailing subtree while keeping a divider at this index.
        l.open("other", Some(aside), Place::Edge(Edge::Bottom));
    });
    rig.vcx
        .simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    rig.settle();
    assert_eq!(rig.read(|p| p.commits), 0);
    assert_eq!(rig.body("a").size.width, px(480.));
    rig.edit(|l| {
        l.forget("other");
        assert!(l.close_pane(main));
        assert!(!l.close_pane(aside));
        assert_eq!(l.focused_pane(), aside);
        assert_eq!(l.focused_tab(), &Tab::chat("c"));
        assert_eq!(
            l.pane(aside).unwrap().tabs(),
            [Tab::Main, Tab::chat("b"), Tab::chat("c")]
        );
    });
    rig.vcx.simulate_accessibility_activation();
    rig.settle();
    assert_eq!(rig.read(|p| p.commits), 0);
    assert!(!rig.tree().contains(strings::ZONES_RESIZE_PANES));
    rig.assert_layout(1000.);
    rig.edit(|l| {
        l.open("d", Some(aside), Place::Edge(Edge::Left));
        assert_eq!(l.pane_of("c"), Some(aside));
        assert_ne!(l.pane_of("d"), Some(main));
    });
    rig.next();
    rig.key("shift-right");
    let saved = rig.read(|p| p.layout.save());
    assert_eq!(rig.body("d").size.width, px(544.));
    rig.edit(|l| *l = SplitLayout::restore(&saved, |id| id != "b").unwrap());
    assert_eq!(rig.body("d").size.width, px(544.));
    rig.read(|p| {
        assert_eq!(p.layout.on_screen(), ["d", "c"]);
        assert!(p.layout.pane_of("b").is_none());
    });
    rig.assert_layout(1000.);
}

#[gpui::test]
fn active_drop_sheet_covers_exactly_the_requested_half(cx: &mut TestAppContext) {
    install_test_guards();
    struct Sheet(Edge, Theme);
    impl Render for Sheet {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::drop_sheet::render_drop_sheet(self.0, &self.1)
        }
    }
    let win = cx.add_window(|_, _| Sheet(Edge::Left, Theme::dark()));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    for (theme, width) in [(Theme::dark(), 800.), (Theme::light(), 280.)] {
        vcx.simulate_resize(size(px(width), px(400.)));
        let half = width * 0.5;
        for (edge, x, y, w, h) in [
            (Edge::Left, 6., 6., half - 6., 388.),
            (Edge::Right, half, 6., half - 6., 388.),
            (Edge::Top, 6., 6., width - 12., 194.),
            (Edge::Bottom, 6., 200., width - 12., 194.),
        ] {
            win.update(&mut vcx, |sheet, _, cx| {
                *sheet = Sheet(edge, theme);
                cx.notify();
            })
            .unwrap();
            vcx.run_until_parked();
            vcx.update(|window, _| {
                let quads = window.painted_quads();
                let sheet = quads
                    .iter()
                    .find(|q| {
                        q.border_style == gpui::BorderStyle::Dashed && q.border_widths.top.0 > 0.
                    })
                    .unwrap();
                let scale = window.scale_factor();
                assert_eq!(
                    sheet.bounds,
                    Bounds::new(point(px(x), px(y)), size(px(w), px(h))).scale(scale)
                );
                assert_eq!(sheet.border_widths.top.0, 2. * scale);
                assert_eq!(
                    sheet.border_color,
                    theme
                        .token_color("ui-accent", colors::UI_ACCENT)
                        .opacity(0.75)
                );
                assert!((sheet.corner_radii.top_left.0 - 14.4 * scale).abs() < 0.001);
                assert!(quads.iter().any(|q| q.bounds == sheet.bounds
                    && (q.background.as_solid().unwrap().a - 0.631).abs() < 0.001));
            });
        }
    }
}
#[gpui::test]
fn adding_a_leading_pane_keeps_keyboard_focus_on_the_same_divider(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, Theme::light(), 1., 1600., pair());
    rig.next();
    rig.key("right");
    assert_eq!(rig.body("b").size.width, px(764.));
    rig.edit(|l| {
        l.open("c", l.pane_of("a"), Place::Edge(Edge::Left));
    });
    let left = rig.body("c");
    rig.key("right");
    assert_eq!(rig.body("b").size.width, px(748.));
    assert_eq!(rig.body("c"), left);
}

#[gpui::test]
fn a_nested_horizontal_divider_tracks_y_and_settles_a_lost_release(cx: &mut TestAppContext) {
    let mut layout = pair();
    layout.open("c", None, Place::Edge(Edge::Bottom));
    let mut rig = Rig::new(cx, Theme::dark(), 1.5, 1000., layout);
    rig.vcx.simulate_accessibility_activation();
    let start = point(px(550.), px(313.));
    rig.move_to(start, false);
    assert!(rig.tree().contains("Horizontal"));
    rig.vcx
        .simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    rig.move_to(point(px(210.), px(15.)), true);
    assert_eq!(rig.body("b").size.height, px(80.));
    assert_eq!(rig.body("a").size.width, px(480.));
    assert_eq!(rig.read(|p| p.commits), 0);
    rig.move_to(point(px(200.), px(605.)), false);
    rig.vcx
        .simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
    rig.settle();
    assert_eq!(rig.read(|p| p.commits), 1);
    assert_eq!(rig.body("b").size.height, px(80.));
    rig.assert_layout(1000.);
}
