//! The sheet, dock, and shared tool strip host the same Overview content.
use crate::workspace_actions::browser_pane::view::agent_preview::tests::open_chats;
use crate::workspace_mutations::group_chat_glue;
use gpui::{Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::json;
use std::time::Duration;
use wings_sidebar::group_chat_section::GroupChatAction;
use wings_ui::{Theme, work};

const TOGGLE: &str = "portal-overview-toggle";
const ORB: &str = "portal-overview-orb";

fn click(v: &mut VisualTestContext, selector: &'static str) {
    let point = v.debug_bounds(selector).expect(selector).center();
    v.simulate_click(point, Modifiers::none());
    v.run_until_parked();
    if selector == TOGGLE {
        // Measure fully opaque sheet quads, not the first frame of the fade.
        v.executor().advance_clock(Duration::from_millis(400));
        let _ = v.refresh();
        v.run_until_parked();
    }
}

fn resize(v: &mut VisualTestContext, width: f32) {
    v.simulate_resize(size(px(width), px(820.)));
    v.run_until_parked();
}

fn paints_stage(v: &mut VisualTestContext, panel: &'static str, theme: Theme) -> bool {
    let body = v.debug_bounds(panel).expect(panel);
    v.update(|w, _| {
        let rect = body.scale(w.scale_factor());
        w.painted_quads()
            .iter()
            .any(|q| q.bounds == rect && q.background == theme.stage_fill().into())
    })
}

#[gpui::test]
fn the_sheet_owns_the_background_but_the_dock_keeps_its_stage(cx: &mut TestAppContext) {
    let (win, mut v, _rx) = open_chats(cx);
    for theme in [Theme::dark(), Theme::light()] {
        win.update(&mut v, |ws, _, cx| {
            ws.theme = theme;
            cx.notify();
        })
        .unwrap();
        resize(&mut v, 560.);
        assert!(v.debug_bounds(ORB).is_none());
        click(&mut v, TOGGLE);
        assert!(v.debug_bounds("side-sheet").is_some());
        assert!(!paints_stage(&mut v, "portal-overview", theme));
        resize(&mut v, 1280.);
        assert!(v.debug_bounds("side-sheet").is_none());
        assert!(paints_stage(&mut v, "portal-overview", theme));
        assert!(v.debug_bounds("overview-add-tool").is_some());
        assert!(v.debug_bounds("overview-more").is_some());
    }
}

#[gpui::test]
fn only_the_lone_sheet_skips_the_strip(cx: &mut TestAppContext) {
    let (_, mut v, mut rx) = open_chats(cx);
    cx.update(crate::bootstrap::install_app_menus);
    resize(&mut v, 560.);
    while rx.try_recv().is_ok() {}
    let before = work::so_far();
    click(&mut v, TOGGLE);
    let body = v.debug_bounds("portal-overview").unwrap();
    assert_eq!(v.debug_bounds(ORB).unwrap().top() - body.top(), px(28.));
    assert!(v.debug_bounds("overview-pinned-tab").is_none());
    assert!(v.debug_bounds("overview-routines-section").is_some());
    assert!(v.debug_bounds("overview-items-section").is_some());
    let settled = work::so_far();
    assert!(settled.window_builds > before.window_builds);
    for _ in 0..10 {
        v.executor().advance_clock(Duration::from_millis(100));
        v.run_until_parked();
    }
    assert_eq!(work::so_far().window_builds, settled.window_builds);
    assert!(rx.is_empty(), "opening Overview is local");

    // Review opens its tab from the sheet, making the tool menu available.
    v.simulate_keystrokes("secondary-g");
    v.run_until_parked();
    click(&mut v, "tool-tab-overview");
    assert!(v.debug_bounds("tool-panel-add").is_some());
    assert!(v.debug_bounds("overview-more").is_some());
    assert!(v.debug_bounds(ORB).unwrap().top() > body.top() + px(28.));
    click(&mut v, "tool-panel-add");
    click(&mut v, "tool-add-files");
    assert!(v.debug_bounds("files-pane").is_some());
    click(&mut v, "tool-tab-files-close");
    click(&mut v, "tool-tab-review-close");
    assert!(v.debug_bounds("tool-tab-strip").is_none());
    assert_eq!(v.debug_bounds(ORB).unwrap().top() - body.top(), px(28.));
}

#[gpui::test]
fn a_group_keeps_its_members_in_the_stripless_sheet(cx: &mut TestAppContext) {
    let (win, mut v, mut rx) = open_chats(cx);
    v.simulate_accessibility_activation();
    resize(&mut v, 516.);
    let theme = win
        .update(&mut v, |ws, w, cx| {
            let open = GroupChatAction::OpenRoom("canonical:local:default:r1".into());
            group_chat_glue::handle_group_action(ws, open, w, cx);
            let room = ws.group_chats.active_room.as_mut().unwrap();
            let data = json!({
                "room_id": "r1", "name": "Ops", "members": [
                    { "member_id": "ada", "profile": "ada", "handle": "ada", "display_name": "Ada" }
                ]
            });
            room.room = Some(serde_json::from_value(data).unwrap());
            let status = json!({
                "running": true, "working": true, "member_activity": [
                    {"member_id": "ada", "status": "running", "tool": "terminal", "thread_id": "t1"}
                ]
            });
            room.state_meta.driver_status = Some(serde_json::from_value(status).unwrap());
            ws.theme
        })
        .unwrap();
    v.run_until_parked();
    while rx.try_recv().is_ok() {}
    click(&mut v, TOGGLE);
    let top = v.debug_bounds("group-overview").unwrap().top();
    let hero = v.debug_bounds("group-overview-hero").unwrap();
    assert_eq!(hero.top() - top, px(28.));
    assert!(!paints_stage(&mut v, "group-overview", theme));
    assert!(v.debug_bounds("group-overview-member-ada").is_some());
    assert!(v.debug_bounds("overview-agent-card").is_none());
    let tree = v.update(|w, _| w.debug_a11y_tree_json()).unwrap();
    assert!(tree.contains("Ada: terminal"), "member activity is missing");
    assert!(rx.is_empty(), "the sheet must not reload the room");
}
