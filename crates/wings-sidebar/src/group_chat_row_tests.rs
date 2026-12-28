use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use gpui::{
    AssetSource, Bounds, Context, Modifiers, NoopTextSystem, Pixels, Render, TestApp,
    TestAppContext, VisualTestContext, Window,
};
use wings_ui::{WingsAssets, assets::icon_path};

use super::*;

// GPUI loads an uncached SVG from the asset source only when `Svg::paint` runs,
// including when its alpha is 0. Each window starts with a fresh atlas so a load
// proves the glyph entered paint; `Visibility::Hidden` skips `Svg::paint` while
// keeping layout intact.
#[derive(Default)]
struct BadgeAssets {
    spinner_loads: AtomicUsize,
}

impl BadgeAssets {
    fn loads(&self) -> usize {
        self.spinner_loads.load(Ordering::Relaxed)
    }
}

impl AssetSource for BadgeAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == icon_path(Icon::StatusSpinner).as_ref() {
            self.spinner_loads.fetch_add(1, Ordering::Relaxed);
        }
        WingsAssets::new().load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        WingsAssets::new().list(path)
    }
}

struct RowHarness {
    rows: Vec<(GroupChatRow, bool)>,
    clip_height: Option<f32>,
    actions: Rc<RefCell<Vec<String>>>,
}

impl RowHarness {
    fn single(is_canonical: bool, relative_time: &str, live_state: GroupChatLiveState) -> Self {
        Self {
            rows: vec![(
                sample_row("r1", is_canonical, relative_time, live_state),
                false,
            )],
            clip_height: None,
            actions: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

impl Render for RowHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let log = Rc::clone(&self.actions);
        let handler: GroupChatActionHandler = Rc::new(move |action, _, _| {
            if let GroupChatAction::OpenRowMenu { room_id, .. } = action {
                log.borrow_mut().push(format!("menu:{room_id}"));
            } else if let GroupChatAction::OpenRoom(key) = action {
                log.borrow_mut().push(format!("open:{key}"));
            }
        });
        let theme = Theme::dark();
        let list = div()
            .flex()
            .flex_col()
            .w(px(260.0))
            .children(self.rows.iter().enumerate().map(|(occ, (row, menu_open))| {
                render_group_chat_row(row, &[], occ, false, *menu_open, &theme, &handler)
            }));
        let wrapper = match self.clip_height {
            Some(height) => div()
                .flex_none()
                .overflow_hidden()
                .h(px(height))
                .child(list),
            None => div().flex_none().child(list),
        };
        // Offset below `(0, 0)`, which `TestWindow::mouse_position` reports on mount.
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(px(24.0))
            .child(wrapper)
    }
}

fn sample_row(
    id: &str,
    is_canonical: bool,
    relative_time: &str,
    live_state: GroupChatLiveState,
) -> GroupChatRow {
    GroupChatRow {
        key: format!("canonical:local:default:{id}"),
        room_id: id.to_owned(),
        name: "Field group with a long title for truncation".to_owned(),
        member_count: 5,
        relative_time: relative_time.to_owned(),
        live_state,
        is_canonical,
        ..Default::default()
    }
}

#[test]
fn working_badge_waits_for_hover_and_menu_to_clear_before_painting() {
    for (label, is_canonical, age) in [
        ("canonical-age", true, "2m"),
        ("canonical-noage", true, ""),
        ("compact", false, ""),
    ] {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let mut window =
            app.open_window(|_, _| RowHarness::single(is_canonical, age, GroupChatLiveState::Idle));

        window.simulate_mouse_move(point(px(50.0), px(36.0)));
        window.update(|host, _, cx| {
            host.rows[0].0.live_state = GroupChatLiveState::Working;
            cx.notify();
        });
        assert_eq!(
            assets.loads(),
            0,
            "{label}: hover must suppress spinner paint"
        );

        window.update(|host, _, cx| {
            host.rows[0].1 = true;
            cx.notify();
        });
        window.simulate_mouse_move(point(px(50.0), px(180.0)));
        assert_eq!(
            assets.loads(),
            0,
            "{label}: open menu with pointer outside must suppress spinner paint"
        );

        // Closing the menu without moving the pointer restores paint immediately.
        window.update(|host, _, cx| {
            host.rows[0].1 = false;
            cx.notify();
        });
        assert_eq!(
            assets.loads(),
            1,
            "{label}: closing menu must paint spinner on the first visible frame"
        );
    }
}

#[test]
fn working_badge_starts_hidden_while_menu_open_and_resumes_on_close() {
    for is_canonical in [true, false] {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let mut window = app.open_window(|_, _| {
            let mut harness = RowHarness::single(is_canonical, "2m", GroupChatLiveState::Working);
            harness.rows[0].1 = true;
            harness
        });
        assert_eq!(
            assets.loads(),
            0,
            "canonical={is_canonical}: menu open on mount"
        );

        window.update(|host, _, cx| {
            host.rows[0].1 = false;
            cx.notify();
        });
        assert_eq!(assets.loads(), 1, "canonical={is_canonical}: menu closed");
    }
}

#[test]
fn working_badge_restores_on_hover_exit_without_menu() {
    for is_canonical in [true, false] {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let mut window = app
            .open_window(|_, _| RowHarness::single(is_canonical, "2m", GroupChatLiveState::Idle));

        window.simulate_mouse_move(point(px(50.0), px(36.0)));
        window.update(|host, _, cx| {
            host.rows[0].0.live_state = GroupChatLiveState::Working;
            cx.notify();
        });
        assert_eq!(assets.loads(), 0, "canonical={is_canonical}: hovered");

        window.simulate_mouse_move(point(px(50.0), px(180.0)));
        assert_eq!(assets.loads(), 1, "canonical={is_canonical}: pointer left");
    }
}

#[test]
fn visible_partially_clipped_reduced_motion_and_sibling_controls_paint_as_expected() {
    // Negative control: partially clipped working row still paints.
    {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let _window = app.open_window(|_, _| {
            let mut harness = RowHarness::single(true, "2m", GroupChatLiveState::Working);
            harness.clip_height = Some(14.0);
            harness
        });
        assert_eq!(
            assets.loads(),
            1,
            "partially clipped badge must still paint"
        );
    }

    // Negative control: reduce-motion still paints the static glyph when visible,
    // and skips painting the zero-opacity glyph when the menu hides metadata.
    {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let mut window = app.open_window(|_, cx| {
            cx.set_reduce_motion(true);
            let mut harness = RowHarness::single(true, "2m", GroupChatLiveState::Working);
            harness.rows[0].1 = true;
            harness
        });
        assert_eq!(assets.loads(), 0, "reduced motion with menu open");
        window.update(|host, _, cx| {
            host.rows[0].1 = false;
            cx.notify();
        });
        assert_eq!(assets.loads(), 1, "reduced motion visible at rest");
    }

    // Negative control: hovering one row does not hide a sibling working row.
    {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let mut window = app.open_window(|_, _| RowHarness {
            rows: vec![
                (
                    sample_row("r1", true, "2m", GroupChatLiveState::Idle),
                    false,
                ),
                (
                    sample_row("r2", true, "3m", GroupChatLiveState::Idle),
                    false,
                ),
            ],
            clip_height: None,
            actions: Rc::new(RefCell::new(Vec::new())),
        });
        window.simulate_mouse_move(point(px(50.0), px(36.0)));
        window.update(|host, _, cx| {
            host.rows[0].0.live_state = GroupChatLiveState::Working;
            cx.notify();
        });
        assert_eq!(assets.loads(), 0, "only hovered first row is working");
        window.update(|host, _, cx| {
            host.rows[1].0.live_state = GroupChatLiveState::Working;
            cx.notify();
        });
        assert_eq!(
            assets.loads(),
            1,
            "unhovered sibling working row must paint"
        );
    }

    // Non-working states never load the spinner SVG.
    for state in [
        GroupChatLiveState::Idle,
        GroupChatLiveState::NeedsYou,
        GroupChatLiveState::Failed,
    ] {
        let assets = Arc::new(BadgeAssets::default());
        let mut app =
            TestApp::with_text_system_and_assets(Arc::new(NoopTextSystem), assets.clone());
        let _window = app.open_window(|_, _| RowHarness::single(true, "2m", state));
        assert_eq!(assets.loads(), 0, "state {state:?} must not load spinner");
    }
}

fn center(bounds: Bounds<Pixels>) -> gpui::Point<Pixels> {
    bounds.center()
}

#[gpui::test]
fn hidden_working_badge_preserves_slot_geometry_and_row_actions(cx: &mut TestAppContext) {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&actions);
    let window = cx.add_window(|_, _| RowHarness {
        rows: vec![(
            sample_row("r1", true, "2m", GroupChatLiveState::Working),
            false,
        )],
        clip_height: None,
        actions: log,
    });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();

    let rest_row = vcx.debug_bounds("sidebar-group-row-r1").unwrap();
    let rest_meta = vcx.debug_bounds("sidebar-group-row-meta").unwrap();
    assert!(vcx.debug_bounds("sidebar-group-row-action").is_none());

    // Hover preserves row and metadata slot geometry, reveals `...`, and keeps it clickable.
    vcx.simulate_mouse_move(center(rest_row), None, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(vcx.debug_bounds("sidebar-group-row-r1"), Some(rest_row));
    assert_eq!(vcx.debug_bounds("sidebar-group-row-meta"), Some(rest_meta));
    let action_bounds = vcx.debug_bounds("sidebar-group-row-action").unwrap();

    vcx.simulate_mouse_down(center(action_bounds), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(center(action_bounds), MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(actions.borrow().as_slice(), ["menu:r1"]);

    // Open menu with pointer outside preserves geometry.
    window
        .update(&mut vcx, |host, _, cx| {
            host.rows[0].1 = true;
            cx.notify();
        })
        .unwrap();
    vcx.simulate_mouse_move(point(px(50.0), px(180.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(vcx.debug_bounds("sidebar-group-row-r1"), Some(rest_row));
    assert_eq!(vcx.debug_bounds("sidebar-group-row-meta"), Some(rest_meta));

    // Closing menu preserves geometry.
    window
        .update(&mut vcx, |host, _, cx| {
            host.rows[0].1 = false;
            cx.notify();
        })
        .unwrap();
    vcx.run_until_parked();
    assert_eq!(vcx.debug_bounds("sidebar-group-row-r1"), Some(rest_row));
    assert_eq!(vcx.debug_bounds("sidebar-group-row-meta"), Some(rest_meta));
}
