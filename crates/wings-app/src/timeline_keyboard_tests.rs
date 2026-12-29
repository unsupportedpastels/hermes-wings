//! The rail with the keyboard, and a rail with more ticks than fit.
use super::*;

impl Rig {
    fn active(&mut self) -> usize {
        self.win
            .read_with(&self.v, |ws, _| {
                ws.workspace.transcript.timeline.active_index()
            })
            .unwrap()
    }

    fn shown(&mut self) -> Option<usize> {
        self.win
            .read_with(&self.v, |ws, _| {
                ws.workspace.transcript.timeline.hovered_index()
            })
            .unwrap()
    }

    fn key(&mut self, key: &'static str) {
        self.v.simulate_keystrokes(key);
        self.v.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
        });
        frames(&mut self.v, 2);
    }

    /// Whether tick `tick` lies on the part of the rail that is drawn.
    fn on_rail(&mut self, tick: usize) -> bool {
        frames(&mut self.v, 2);
        let rail = self.v.debug_bounds("thread-timeline").expect("rail");
        let offset = self
            .win
            .read_with(&self.v, |ws, _| {
                -design(ws.workspace.transcript.timeline.rail_scroll().offset().y)
            })
            .unwrap();
        let top = tick as f32 * 7. - offset;
        top >= -0.5 && top + 7. <= f32::from(rail.size.height) + 0.5
    }
}

#[gpui::test]
fn arrows_home_end_and_enter_work_on_the_ticks(cx: &mut TestAppContext) {
    for (count, long) in [(16, false), (120, true)] {
        let mut rig = Rig::new(cx, turns(count, 1));
        let (prefix, loaded) = rig.ticks();
        assert_eq!(prefix + loaded, count as usize);
        // Tab goes through the window; the rail is one of its places.
        let mut reached = false;
        for _ in 0..200 {
            rig.v.update(|w, cx| w.focus_next(cx));
            frames(&mut rig.v, 1);
            rig.key("down");
            if rig.shown().is_some() {
                reached = true;
                break;
            }
        }
        assert!(reached, "the rail takes the focus");
        rig.key("end");
        let last = count as usize - 1;
        assert_eq!(rig.shown(), Some(last));
        assert!(rig.on_rail(last));
        rig.key("home");
        assert_eq!(rig.shown(), Some(0));
        assert!(rig.on_rail(0));
        rig.key("up");
        assert_eq!(rig.shown(), Some(0));
        for _ in 0..3 {
            rig.key("down");
        }
        assert_eq!(rig.shown(), Some(3), "long rail {long}");
        rig.key("enter");
        rig.at("Enter", 3);
        rig.close();
    }
}

#[gpui::test]
fn the_active_tick_stays_on_a_rail_with_more_ticks_than_fit(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(120, 1));
    assert_eq!(rig.active(), 119);
    assert!(rig.on_rail(119), "at the end of the chat");
    let at = rig.bring(30);
    rig.press(at, |_| {});
    rig.idle(40);
    let away = rig.v.debug_bounds("thread-timeline").unwrap().center() - point(px(500.), px(0.));
    rig.v.simulate_mouse_move(away, None, Modifiers::none());
    rig.at("jump", 30);
    let active = rig.active();
    assert!(rig.on_rail(active), "active {active}");
    // The reader's own look around the rail is left alone while the pointer is on it.
    let at = rig.bring(119);
    rig.v.simulate_mouse_move(at, None, Modifiers::none());
    assert!(rig.on_rail(119) && !rig.on_rail(active));
    rig.close();
}
