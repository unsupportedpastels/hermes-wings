use super::*;
use gpui::{EntityId, FocusHandle};
use std::cell::RefCell;

// A workspace-like ancestor handles Tab. All panes deliberately use the same
// local element IDs, just as two instances of the same editor would.
pub(super) struct Controls {
    root: FocusHandle,
    epoch: u64,
    stops: HashMap<String, FocusHandle>,
    locals: Rc<RefCell<HashMap<String, EntityId>>>,
    clicks: Rc<RefCell<Vec<String>>>,
    enters: Rc<Cell<usize>>,
    pub(super) callbacks: usize,
}

impl Controls {
    pub(super) fn retain_stops(&mut self, layout: &SplitLayout) {
        if self.epoch != layout.epoch() {
            self.epoch = layout.epoch();
            self.stops.clear();
        }
        let shown = layout.on_screen();
        self.stops.retain(|name, _| shown.contains(&name.as_str()));
    }

    pub(super) fn fallback(&self) -> SplitFocus {
        let root = self.root.clone();
        SplitFocus::new(&self.root, move |w, cx| w.focus(&root, cx))
    }

    pub(super) fn root(&self) -> Div {
        div().track_focus(&self.root).on_key_down(|e, w, cx| {
            if e.keystroke.key == "tab" {
                if e.keystroke.modifiers.shift {
                    w.focus_prev(cx);
                } else {
                    w.focus_next(cx);
                }
            }
        })
    }

    pub(super) fn body(&mut self, name: &str, body: Div, cx: &Context<Page>) -> AnyElement {
        let focus = self
            .stops
            .entry(name.to_owned())
            .or_insert_with(|| cx.focus_handle().tab_stop(true));
        let (clicks, enters, locals) = (
            self.clicks.clone(),
            self.enters.clone(),
            self.locals.clone(),
        );
        let epoch = self.epoch;
        let page = cx.weak_entity();
        let owner = name.to_owned();
        let label = owner.clone();
        div()
            .size_full()
            .on_children_prepainted(move |_, w, cx| {
                let local = w.use_keyed_state("editor", cx, |_, _| ());
                locals.borrow_mut().insert(label.clone(), local.entity_id());
            })
            .id("field")
            .track_focus(focus)
            .role(Role::Button)
            .aria_label(name.to_owned())
            .on_click(move |_, _, cx| {
                // A retained frame can still deliver the old listener before
                // the epoch-keyed tree is drawn. Check the live owner too.
                if page.upgrade().unwrap().read(cx).layout.epoch() == epoch {
                    clicks.borrow_mut().push(owner.clone());
                }
            })
            .on_key_down(move |e, _, _| {
                if e.keystroke.key == "enter" {
                    enters.set(enters.get() + 1);
                }
            })
            .child(body)
            .into_any_element()
    }
}

fn nested() -> SplitLayout {
    let mut layout = pair();
    layout.open("c", None, Place::Edge(Edge::Bottom));
    layout
}

impl Rig {
    fn interactive(cx: &mut TestAppContext, layout: SplitLayout) -> Self {
        let mut rig = Self::new(cx, Theme::dark(), 1., 1480., layout);
        rig.vcx.simulate_accessibility_activation();
        rig.window
            .update(&mut rig.vcx, |page, w, cx| {
                w.activate_window();
                let root = cx.focus_handle();
                w.focus(&root, cx);
                page.controls = Some(Controls {
                    root,
                    epoch: page.layout.epoch(),
                    stops: HashMap::new(),
                    locals: Rc::default(),
                    clicks: Rc::default(),
                    enters: Rc::default(),
                    callbacks: 0,
                });
                cx.notify();
            })
            .unwrap();
        rig.settle();
        rig
    }

    fn controls<T>(&self, read: impl FnOnce(&Controls) -> T) -> T {
        self.read(|p| read(p.controls.as_ref().unwrap()))
    }

    fn focus(&mut self) -> String {
        self.window
            .update(&mut self.vcx, |p, w, cx| {
                let c = p.controls.as_ref().unwrap();
                if c.root.is_focused(w) {
                    return "root".into();
                }
                if let Some((name, _)) = c.stops.iter().find(|(_, f)| f.is_focused(w)) {
                    return name.clone();
                }
                if w.focused(cx).is_some() {
                    "divider".into()
                } else {
                    "none".into()
                }
            })
            .unwrap()
    }

    fn down(&mut self, pos: Point<Pixels>) {
        self.move_to(pos, false);
        self.vcx
            .simulate_mouse_down(pos, MouseButton::Left, Modifiers::none());
        self.settle();
    }

    fn up(&mut self, pos: Point<Pixels>) {
        self.vcx
            .simulate_mouse_up(pos, MouseButton::Left, Modifiers::none());
        self.settle();
    }
}

#[gpui::test]
fn tab_interleaves_body_stops_with_live_dividers_in_both_directions(cx: &mut TestAppContext) {
    let mut r = Rig::interactive(cx, nested());
    assert_eq!(r.tree().matches(strings::ZONES_RESIZE_PANES).count(), 2);
    for (tab, order) in [
        ("tab", ["a", "V", "b", "H", "c"]),
        ("shift-tab", ["H", "b", "V", "a", "c"]),
    ] {
        for stop in order {
            r.key(tab);
            match stop {
                "V" => {
                    let old = r.body("a").size.width;
                    r.key("right");
                    assert_eq!(r.body("a").size.width, old + px(16.));
                }
                "H" => {
                    let old = r.body("b").size.height;
                    r.key("down");
                    assert_eq!(r.body("b").size.height, old + px(16.));
                }
                _ => assert_eq!(r.focus(), stop),
            }
        }
    }
    assert_eq!(r.read(|p| p.commits), 4);
}

#[gpui::test]
fn restore_cannot_retarget_a_pending_click_but_reorder_keeps_local_state(cx: &mut TestAppContext) {
    for restore in [false, true] {
        let mut r = Rig::interactive(cx, nested());
        let pos = r.body("b").center();
        r.down(pos);
        r.edit(|_| {});
        r.up(pos);
        let clicks = r.controls(|c| c.clicks.clone());
        assert_eq!(*clicks.borrow(), ["b"]);
        let original = r.controls(|c| c.locals.borrow()["b"]);
        r.down(pos);
        r.edit(|l| {
            let b = l.pane_of("b");
            l.open("c", b, Place::Edge(Edge::Top));
            if restore {
                *l = SplitLayout::restore(&l.save(), |_| true).unwrap();
                assert_eq!(l.pane_of("c"), b);
            }
            assert_eq!(l.on_screen(), ["a", "c", "b"]);
        });
        assert_eq!(r.body("c").center(), pos);
        r.up(pos);
        assert_eq!(*clicks.borrow(), ["b"], "restore={restore}");
        assert_ne!(r.controls(|c| c.locals.borrow()["c"]), original);
        if restore {
            assert_eq!(r.focus(), "root");
        } else {
            assert_eq!(r.focus(), "b");
            assert_eq!(r.controls(|c| c.locals.borrow()["b"]), original);
        }
        r.down(pos);
        r.up(pos);
        assert_eq!(*clicks.borrow(), ["b", "c"]);
    }
}

#[gpui::test]
fn owner_rechecks_the_epoch_before_the_replacement_is_painted(cx: &mut TestAppContext) {
    let mut r = Rig::interactive(cx, nested());
    let pos = r.body("b").center();
    r.down(pos);
    r.window
        .update(&mut r.vcx, |p, _, _| Rc::make_mut(&mut p.layout).rebind())
        .unwrap();
    r.up(pos);
    assert!(r.controls(|c| c.clicks.borrow().is_empty()));
    r.edit(|_| {});
    r.down(pos);
    r.up(pos);
    assert_eq!(*r.controls(|c| c.clicks.clone()).borrow(), ["b"]);
}

fn restore(l: &mut SplitLayout) {
    *l = SplitLayout::restore(&l.save(), |_| true).unwrap();
}

#[gpui::test]
fn retained_release_rechecks_layout_even_before_repaint(cx: &mut TestAppContext) {
    let edits: [fn(&mut SplitLayout); 4] = [
        restore,
        |l| {
            l.open("c", l.pane_of("b"), Place::Edge(Edge::Bottom));
            assert!(l.forget("c"));
        },
        |l| {
            assert!(l.rename("b", "other"));
            assert!(l.rename("other", "b"));
        },
        |l| {
            let seam = l.arrange(Area::new(0., 0., 1440., 600.), 1480.).seams[0];
            l.reset_seam(&seam);
        },
    ];
    for edit in edits {
        let mut r = Rig::interactive(cx, pair());
        r.down(point(px(742.), px(120.)));
        let end = point(px(813.), px(120.));
        r.move_to(end, true);
        r.window
            .update(&mut r.vcx, |p, _, _| edit(Rc::make_mut(&mut p.layout)))
            .unwrap();
        assert_eq!(r.body("a").size.width, px(791.));
        r.up(end);
        assert_eq!(r.controls(|c| c.callbacks), 1);
        assert_eq!(r.read(|p| p.commits), 0);
    }
}

#[gpui::test]
fn a_cancelled_preview_never_revives(cx: &mut TestAppContext) {
    for reload in [false, true] {
        let mut r = Rig::interactive(cx, pair());
        let start = point(px(742.), px(120.));
        let end = point(px(813.), px(120.));
        r.down(start);
        r.move_to(end, true);
        assert_eq!(r.body("a").size.width, px(791.));
        if reload {
            r.edit(restore);
        } else {
            let initial = r.read(|p| p.layout.clone());
            r.edit(|l| {
                l.open("c", l.pane_of("b"), Place::Edge(Edge::Bottom));
            });
            assert_eq!(r.body("a").size.width, px(720.));
            r.edit(|l| *l = (*initial).clone());
        }
        assert_eq!(r.body("a").size.width, px(720.));
        r.up(end);
        assert_eq!(r.controls(|c| c.callbacks), 0);
        r.down(start);
        r.move_to(end, true);
        // Selecting a pane's already-visible tab changes focus, not geometry.
        r.edit(|l| assert!(l.show("a")));
        r.up(end);
        assert_eq!(r.read(|p| p.commits), 1);
        assert_eq!(r.read(|p| p.layout.focused_tab().clone()), Tab::Main);
        assert_eq!(r.body("a").size.width, px(791.));
    }
}

#[gpui::test]
fn hidden_slot_cancels_capture_even_when_only_moved_while_hidden(cx: &mut TestAppContext) {
    let mut r = Rig::interactive(cx, pair());
    r.down(point(px(742.), px(120.)));
    r.resize(40.);
    assert_eq!(r.read(|p| p.area.get().unwrap().size.width), px(0.));
    r.move_to(point(px(910.), px(120.)), true);
    r.up(point(px(910.), px(120.)));
    r.resize(1480.);
    assert_eq!(r.controls(|c| c.callbacks), 0);
    assert_eq!(r.body("a").size.width, px(720.));
}

#[gpui::test]
fn collapsed_bodies_have_no_tab_or_enter_target_until_visible(cx: &mut TestAppContext) {
    for layout in [pair(), SplitLayout::new(Some("a".into()))] {
        let mut r = Rig::interactive(cx, layout);
        let pos = r.body("a").center();
        r.down(pos);
        r.resize(40.);
        r.resize(1480.);
        r.up(pos);
        assert!(
            r.controls(|c| c.clicks.borrow().is_empty()),
            "split={}",
            r.read(|p| p.layout.is_split())
        );
        r.resize(40.);
        r.key("tab enter");
        assert_eq!(r.controls(|c| c.enters.get()), 0);
        assert!(!r.tree().contains("Splitter"));
        r.resize(330.);
        r.key("tab enter");
        assert_eq!(r.focus(), "a");
        assert_eq!(r.controls(|c| c.enters.get()), 1);
    }
}

#[gpui::test]
fn zoom_keeps_press_scale_on_both_axes(cx: &mut TestAppContext) {
    for row in [true, false] {
        let mut r = Rig::new(cx, Theme::light(), 1.25, 1480., nested());
        let start = if row {
            point(px(744.), px(200.))
        } else {
            point(px(950.), px(313.))
        };
        let axis = if row {
            point(px(72.), px(0.))
        } else {
            point(px(0.), px(72.))
        };
        let other = if row {
            point(px(0.), px(24.))
        } else {
            point(px(24.), px(0.))
        };
        r.down(start);
        r.move_to(start + axis, true);
        r.vcx.simulate_scale_factor_change(2.);
        set_interface_scale(1.5);
        r.edit(|_| {});
        let before = r.body("b");
        r.move_to(start + axis + other, true);
        assert_eq!(r.body("b"), before);
        r.up(start + axis + other);
        assert_eq!(r.read(|p| p.commits), 1);
        assert_eq!(r.body("b"), before);
    }
}

#[gpui::test]
fn focus_falls_back_only_when_the_focused_descendant_retires(cx: &mut TestAppContext) {
    let mut r = Rig::interactive(cx, nested());
    r.key("tab tab tab tab down");
    assert_eq!(r.body("b").size.height, px(316.));
    r.edit(|l| assert!(l.forget("c")));
    assert_eq!(r.focus(), "root");
    r.key("tab tab right tab");
    assert_eq!(r.body("a").size.width, px(736.));
    assert_eq!(r.focus(), "b");
    r.edit(|l| {
        l.open("c", l.pane_of("b"), Place::Edge(Edge::Bottom));
    });
    r.edit(|l| assert!(l.close_pane(l.pane_of("c").unwrap())));
    assert_eq!(r.focus(), "b");
    r.edit(|l| assert!(l.close_pane(l.pane_of("b").unwrap())));
    assert_eq!(r.focus(), "root");
    r.key("tab");
    assert_eq!(r.focus(), "a");
    r.vcx.deactivate_window();
    r.settle();
    assert_eq!(r.focus(), "a");
    r.resize(40.);
    r.vcx.update(|w, _| w.activate_window());
    r.settle();
    assert_eq!(r.focus(), "root");
    r.resize(1480.);
    r.key("tab");
    r.vcx.update(|w, cx| w.blur(cx));
    r.settle();
    assert_eq!(r.focus(), "none");
}

#[gpui::test]
fn a_snapped_away_neighbor_retires_only_its_own_boundary(cx: &mut TestAppContext) {
    let mut r = Rig::interactive(cx, nested());
    r.vcx.simulate_scale_factor_change(1.);
    r.down(point(px(742.), px(120.)));
    r.move_to(point(px(813.), px(120.)), true);
    r.resize(41.);
    assert_eq!(r.read(|p| p.area.get().unwrap().size.width), px(1.));
    let tree = r.tree();
    assert!(!tree.contains("Vertical"));
    assert!(tree.contains("Horizontal"));
    r.key("tab");
    assert_eq!(r.focus(), "b");
    r.resize(1480.);
    r.up(point(px(813.), px(120.)));
    assert_eq!(r.body("a").size.width, px(720.));
    assert_eq!(r.controls(|c| c.callbacks), 0);
}
