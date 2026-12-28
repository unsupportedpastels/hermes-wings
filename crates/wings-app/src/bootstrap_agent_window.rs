//! Opens a new main window on one agent (`openNewWindow({ connectionId, profile })`).

use gpui::{App, Context, Pixels, Point, Window, WindowBounds, WindowOptions};
use wings_shell::model::ToastTone;
use wings_ui::scale::px;

use super::{NewWindowTarget, attach_or_create_live_workspace, open_main_window_with};
use crate::RuntimeOptions;
use crate::tabs_file::SavedWindow;
use crate::workspace::WingsWorkspace;
use crate::{window_bounds, window_tabs};

/// How far left of and above the pointer a window for a dropped tab opens, so the tab is under it.
const DROP_OFFSET: (f32, f32) = (120.0, 24.0);

/// The tabs a new window starts with.
pub(super) enum Tabs {
    /// From before the restart.
    Saved(Box<SavedWindow>),
    /// Taken out of another window, with the ids that were pinned there.
    Moved {
        views: Vec<u64>,
        pins: Vec<String>,
        at: Option<Point<Pixels>>,
    },
}

impl Tabs {
    pub(super) fn place(&self, options: &mut WindowOptions, cx: &App) {
        match self {
            Self::Saved(saved) => {
                if let Some(bounds) = saved.bounds {
                    window_bounds::place(options, bounds, 0, cx);
                }
            }
            Self::Moved { at: Some(at), .. } => {
                let bounds = options.window_bounds.map(|b| b.get_bounds());
                if let Some(mut bounds) = bounds {
                    bounds.origin.x = at.x - px(DROP_OFFSET.0);
                    bounds.origin.y = at.y - px(DROP_OFFSET.1);
                    options.window_bounds = Some(WindowBounds::Windowed(bounds));
                }
            }
            Self::Moved { at: None, .. } => {}
        }
    }
}

pub(super) fn with_tabs(
    tabs: Tabs,
    options: RuntimeOptions,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> WingsWorkspace {
    let url = options.gateway_url.clone();
    let mut ws = attach_or_create_live_workspace(options, url, None, window, cx);
    match tabs {
        Tabs::Saved(saved) => window_tabs::fill(&mut ws, &saved, window, cx),
        Tabs::Moved { views, pins, .. } => {
            window_tabs::settle_in(&mut ws, &views, pins, window, cx);
        }
    }
    ws
}

pub(crate) fn open_saved(saved: SavedWindow, cx: &mut App) {
    open_main_window_with(NewWindowTarget::Tabs(Tabs::Saved(Box::new(saved))), cx);
}

pub(crate) fn open_moved(
    views: Vec<u64>,
    pins: Vec<String>,
    at: Option<Point<Pixels>>,
    cx: &mut App,
) {
    open_main_window_with(NewWindowTarget::Tabs(Tabs::Moved { views, pins, at }), cx);
}

/// Opens a window showing a new chat with `profile` on the connected machine.
pub(crate) fn open(ws: &mut WingsWorkspace, profile: String, cx: &mut Context<WingsWorkspace>) {
    ws.dismiss_sidebar_menus();
    if !ws.is_live_mode() {
        return open_main_window_with(NewWindowTarget::Default, cx);
    }
    if !ws.is_live_online(cx) {
        ws.push_toast("Connect to a Hermes server first", None, ToastTone::Neutral);
        return cx.notify();
    }
    ws.flush_live_draft(cx);
    ws.live.multi_window_pinned = true;
    let target = NewWindowTarget::LiveSession {
        // No stored chat yet: the window starts on a draft.
        session_id: String::new(),
        profile,
        gateway_url: ws.gateway_url.clone(),
    };
    open_main_window_with(target, cx);
}
