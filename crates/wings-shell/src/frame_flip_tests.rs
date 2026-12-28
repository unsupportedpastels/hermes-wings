use super::*;
use crate::model::{ShellAction, ToastItem, ToastTone};
use gpui::{Context, Render, TestAppContext, VisualTestContext as View};
use std::rc::Rc;

struct Mounted {
    state: ShellState,
    theme: Theme,
    changes: Vec<ShellAction>,
    list: gpui::FocusHandle,
}

impl Render for Mounted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let send: ShellActionHandler = Rc::new(move |action, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.state.apply_action(&action);
                this.changes.push(action);
                cx.notify();
            });
        });
        let child = |id: &'static str| div().size_full().debug_selector(move || id.to_owned());
        ShellFrame::new()
            .sidebar(child("list").id("list-entry").track_focus(&self.list))
            .overview(child("overview"))
            .build(&self.state, child("chat"), &self.theme, &send)
    }
}
fn bounds(v: &mut View, id: &'static str) -> gpui::Bounds<gpui::Pixels> {
    v.debug_bounds(id).expect(id)
}
fn setup(cx: &mut TestAppContext) -> (gpui::WindowHandle<Mounted>, View) {
    wings_protocol::credentials::deny_os_keychain();
    let win = cx.open_window(size(px(1600.), px(900.)), |w, cx| {
        w.activate_window();
        Mounted {
            state: ShellState {
                overview_open: true,
                window_controls: true,
                rail_collapsed: true,
                sidebar_width: 364.,
                overview_width: 428.,
                ..Default::default()
            },
            theme: Theme::dark(),
            changes: Vec::new(),
            list: cx.focus_handle().tab_stop(true),
        }
    });
    let v = View::from_window(win.into(), cx);
    v.run_until_parked();
    (win, v)
}

#[gpui::test]
fn end_controls_toasts_menu_and_dividers_follow_the_physical_columns(cx: &mut TestAppContext) {
    let (win, mut v) = setup(cx);
    for (theme, scale) in [(Theme::light(), 1.), (Theme::dark(), 2.)] {
        v.simulate_scale_factor_change(scale);
        v.run_until_parked();
        for flipped in [false, true] {
            win.update(&mut v, |m, _, cx| {
                m.theme = theme;
                m.state.panes_flipped = flipped;
                m.state.sidebar_open = true;
                m.state.overview_open = true;
                m.state.tab_menu_open = true;
                m.state
                    .push_toast(ToastItem::new("test", "test", ToastTone::Success));
                cx.notify();
            })
            .unwrap();
            v.run_until_parked();
            let chat = bounds(&mut v, "portal-center-slot");
            let band = bounds(&mut v, "window-controls-band");
            let (lead, end) = if flipped {
                ("overview", "list")
            } else {
                ("list", "overview")
            };
            assert_eq!(bounds(&mut v, lead).top(), chat.top());
            assert_eq!(bounds(&mut v, end).top(), band.bottom());
            assert_eq!((band.left(), band.right()), (chat.right(), px(1593.)));
            assert_eq!(
                bounds(&mut v, "portal-top-drag-strip").size.width,
                px(1600.)
            );
            assert_eq!(
                bounds(&mut v, "portal-tab-menu").right(),
                chat.right() - px(8.)
            );
            let toast = bounds(&mut v, "portal-toast-stack");
            assert_eq!(
                toast.right(),
                chat.right()
                    - px(crate::overlays::TOAST_EDGE_INSET + crate::overlays::TOAST_REGION_PADDING)
            );
            v.update(|w, _| {
                for x in [chat.left(), chat.right()] {
                    let (shift, width, ink) = pane_sash_geometry(theme.border_divider(), scale);
                    let line = Bounds::new(
                        point(x + px(shift), chat.top()),
                        size(px(width), chat.size.height),
                    )
                    .scale(w.scale_factor());
                    assert!(
                        w.painted_quads()
                            .iter()
                            .any(|q| q.bounds == line && q.background == ink.into()),
                        "{line:?}"
                    );
                }
            });
            win.update(&mut v, |m, _, cx| {
                m.state.sidebar_open = !flipped;
                m.state.overview_open = flipped;
                m.state.tab_menu_open = false;
                cx.notify();
            })
            .unwrap();
            v.run_until_parked();
            assert!(v.debug_bounds("window-controls-band").is_none());
            let more = bounds(&mut v, "portal-tab-more-toggle");
            assert_eq!(
                more.right(),
                px(1593. - 8. - crate::window_controls::WINDOW_CONTROLS_WIDTH)
            );
        }
    }
}

#[gpui::test]
fn focused_separator_moves_with_the_logical_owner(cx: &mut TestAppContext) {
    let (win, mut v) = setup(cx);
    win.update(&mut v, |m, _, cx| {
        m.state.show_tab_bar = false;
        m.state.status_bar_open = false;
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    win.update(&mut v, |m, w, cx| {
        w.focus(&m.list, cx);
        w.focus_next(cx);
    })
    .unwrap();
    v.run_until_parked();
    let first = v.update(|w, cx| w.focused(cx).unwrap());
    v.simulate_keystrokes("right");
    assert_eq!(bounds(&mut v, "list").size.width, px(380.));
    win.update(&mut v, |m, _, cx| {
        m.state.panes_flipped = true;
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    v.update(|w, _| assert!(first.is_focused(w) && first.is_rendered(w)));
    v.simulate_keystrokes("right");
    assert_eq!(bounds(&mut v, "list").size.width, px(364.));
    win.update(&mut v, |m, w, cx| {
        w.focus(&m.list, cx);
        w.focus_prev(cx);
    })
    .unwrap();
    v.run_until_parked();
    v.simulate_keystrokes("shift-right");
    assert_eq!(bounds(&mut v, "overview").size.width, px(492.));
    v.simulate_keystrokes("enter");
    assert_eq!(bounds(&mut v, "overview").size.width, px(380.));
    assert_eq!(
        win.read_with(&v, |m, _| m.changes.clone()).unwrap(),
        [
            ShellAction::ResizeSidebar(380.),
            ShellAction::ResizeSidebar(364.),
            ShellAction::ResizeOverview(492.),
            ShellAction::ResizeOverview(380.)
        ]
    );
}
#[gpui::test]
fn sidebar_glass_reaches_the_moved_list_but_not_through_the_stage(cx: &mut TestAppContext) {
    let (win, mut v) = setup(cx);
    let look = wings_ui::WindowLook {
        glass: Some(wings_ui::Glass {
            tint: 50,
            ..Default::default()
        }),
        ..Default::default()
    };
    for (theme, flipped) in [(Theme::light(), false), (Theme::dark(), true)] {
        let theme = theme.with_backdrop(wings_ui::Backdrop {
            light: look,
            dark: look,
            ..Default::default()
        });
        win.update(&mut v, |m, _, cx| {
            m.theme = theme;
            m.state.panes_flipped = flipped;
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        let edge = bounds(&mut v, "portal-sidebar-slot").right();
        let tint = Bounds::new(point(px(0.), px(0.)), size(edge, px(900.)));
        let chat = bounds(&mut v, "portal-center-slot");
        let tools = bounds(&mut v, "portal-overview-slot");
        v.update(|w, _| {
            for (rect, ink) in [
                (tint, theme.canvas().opacity(0.5)),
                (chat, theme.canvas()),
                (tools, theme.canvas()),
            ] {
                assert!(
                    w.painted_quads()
                        .iter()
                        .any(|q| q.bounds == rect.scale(w.scale_factor())
                            && q.background == ink.into()),
                    "{rect:?}"
                );
            }
        });
    }
}
