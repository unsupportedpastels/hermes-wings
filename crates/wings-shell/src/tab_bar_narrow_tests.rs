use super::*;
use crate::model::{ShellActionHandler, ShellState, TabItem};
use crate::tab_bar::{
    COMPACT_GROUP_TOOLS_BELOW_PX, GroupChrome, TAB_BAR_HEIGHT, render_chat_group,
};
use crate::window_controls::WINDOW_CONTROLS_HEIGHT;
use gpui::{Context, Render, TestAppContext, VisualTestContext, size};
use std::rc::Rc;

struct SplitMounted {
    state: ShellState,
    theme: Theme,
    trailing_width: f32,
    split: bool,
}

impl Render for SplitMounted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let send: ShellActionHandler = Rc::new(move |action, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.state.apply_action(&action);
                cx.notify();
            });
        });
        let beside = self.state.overview_open && self.state.docks(Side::Right);
        if !self.split {
            return ShellFrame::new().sidebar(div().size_full()).build(
                &self.state,
                div().size_full(),
                &self.theme,
                &send,
            );
        }
        let mut lead_state = self.state.clone();
        let mut lead_tab = TabItem::new("lead", "Primary chat");
        lead_tab.active = true;
        lead_tab.has_session = true;
        lead_state.tabs = vec![lead_tab];

        let mut trail_state = self.state.clone();
        let mut trail_tab = TabItem::new("trail", "ResearchWorkspace");
        trail_tab.active = true;
        trail_tab.has_session = true;
        trail_state.tabs = vec![trail_tab];

        let close: Rc<dyn Fn(&mut Window, &mut gpui::App)> = Rc::new(|_, _| {});
        let lead = render_chat_group(
            &lead_state,
            beside,
            &self.theme,
            &send,
            Some(GroupChrome {
                leading: true,
                trailing: false,
                compact_tools: false,
                close: close.clone(),
            }),
        );
        let trail = render_chat_group(
            &trail_state,
            beside,
            &self.theme,
            &send,
            Some(GroupChrome {
                leading: false,
                trailing: true,
                compact_tools: self.trailing_width < COMPACT_GROUP_TOOLS_BELOW_PX,
                close,
            }),
        );
        let row = div()
            .size_full()
            .flex()
            .flex_row()
            .child(div().flex_1().min_w_0().h_full().child(lead))
            .child(
                div()
                    .flex_none()
                    .w(px(self.trailing_width))
                    .h_full()
                    .child(trail),
            );
        let mut frame = ShellFrame::new()
            .with_group_headers()
            .sidebar(div().size_full());
        if self.state.overview_open {
            frame = frame.overview(div().size_full());
        }
        frame.build(&self.state, row, &self.theme, &send)
    }
}

fn open(
    cx: &mut TestAppContext,
    vw: f32,
    vh: f32,
    window_controls: bool,
    is_macos: bool,
    trailing_width: f32,
) -> (gpui::WindowHandle<SplitMounted>, VisualTestContext) {
    wings_protocol::credentials::deny_os_keychain();
    let win = cx.open_window(size(px(vw), px(vh)), |w, _| {
        w.activate_window();
        let mut state = ShellState {
            sidebar_open: true,
            sidebar_width: 340.0,
            overview_open: false,
            window_controls,
            is_macos,
            ..Default::default()
        };
        state.narrow.resize(vw, vh);
        SplitMounted {
            state,
            theme: Theme::dark(),
            trailing_width,
            split: true,
        }
    });
    let v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    (win, v)
}

#[gpui::test]
fn windows_trailing_split_tab_keeps_room_for_name_at_all_scales(cx: &mut TestAppContext) {
    // 1920x1080 at 100%, 125%, and 150% DPI yields 1920, 1536, and 1280 logical px.
    for (vw, vh) in [(1920.0, 1080.0), (1536.0, 864.0), (1280.0, 720.0)] {
        let (win, mut v) = open(cx, vw, vh, true, false, 320.0);

        let band = v
            .debug_bounds("window-controls-band")
            .expect("split frame on Windows needs window-controls-band");
        assert_eq!(band.size.height, px(WINDOW_CONTROLS_HEIGHT));

        let main = v.debug_bounds("portal-main-content").expect("main");
        assert!(main.top() >= band.bottom(), "vw={vw}");

        // At 320px (smallest pane width), sidebar/overview fold into the View menu and the
        // tab pill keeps its full 176px track (140px text, well over 8 wide letters).
        let tab = v.debug_bounds("portal-tab-trail").expect("trail tab");
        assert!(
            tab.size.width >= px(160.0),
            "vw={vw}: trailing tab too narrow: {:?}",
            tab.size.width
        );
        assert!(v.debug_bounds("portal-sidebar-toggle").is_none());
        assert!(v.debug_bounds("portal-overview-toggle").is_none());
        let more = v.debug_bounds("portal-tab-more-toggle").expect("more");
        assert!(more.top() >= band.bottom(), "vw={vw}");

        // View menu anchors beneath the trailing pane's chevron button, below the top band.
        win.update(&mut v, |m, _, cx| {
            m.state.tab_menu_open = true;
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        let menu = v.debug_bounds("portal-tab-menu").expect("menu");
        assert!(
            menu.top() >= more.bottom(),
            "vw={vw}: menu {:?} overlaps button {:?}",
            menu.top(),
            more.bottom()
        );

        // Even at 240px (e.g. 3+ panes), the trailing tab stays >= 116px (>= 80px text).
        win.update(&mut v, |m, _, cx| {
            m.state.tab_menu_open = false;
            m.trailing_width = 240.0;
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        let tight = v.debug_bounds("portal-tab-trail").expect("tight tab");
        assert!(
            tight.size.width >= px(116.0),
            "vw={vw}: 240px trailing tab too narrow: {:?}",
            tight.size.width
        );

        // Above the threshold, both sidebar and overview toggles return to the bar.
        win.update(&mut v, |m, _, cx| {
            m.trailing_width = 440.0;
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        assert!(v.debug_bounds("portal-sidebar-toggle").is_some());
        assert!(v.debug_bounds("portal-overview-toggle").is_some());

        // Single-pane layout keeps no extra window-controls band.
        win.update(&mut v, |m, _, cx| {
            m.split = false;
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        assert!(v.debug_bounds("window-controls-band").is_none());
        let _ = win.update(&mut v, |_, w, _| w.remove_window());
    }
    assert!(TAB_BAR_HEIGHT > 0.0);
}

#[gpui::test]
fn macos_split_tabs_clear_left_controls_and_keep_room(cx: &mut TestAppContext) {
    let (win, mut v) = open(cx, 1280.0, 720.0, false, true, 320.0);
    assert!(v.debug_bounds("window-controls-band").is_none());
    let lead = v.debug_bounds("portal-tab-lead").expect("lead tab");
    let trail = v.debug_bounds("portal-tab-trail").expect("trail tab");
    assert!(lead.size.width >= px(160.0), "{:?}", lead.size.width);
    assert!(trail.size.width >= px(160.0), "{:?}", trail.size.width);
    assert!(v.debug_bounds("portal-sidebar-toggle").is_none());
    assert!(v.debug_bounds("portal-overview-toggle").is_none());
    assert!(v.debug_bounds("portal-tab-more-toggle").is_some());
    let _ = win.update(&mut v, |_, w, _| w.remove_window());

    // Compact macOS window keeps the workspace below the traffic lights and keeps the tab legible.
    let (win, mut v) = open(cx, 600.0, 720.0, false, true, 300.0);
    let main = v.debug_bounds("portal-main-content").expect("main");
    assert!(main.top() >= px(wings_ui::window::MAC_SAFE_TOP));
    let trail = v.debug_bounds("portal-tab-trail").expect("trail tab");
    assert!(trail.size.width >= px(160.0), "{:?}", trail.size.width);
    let _ = win.update(&mut v, |_, w, _| w.remove_window());
}
