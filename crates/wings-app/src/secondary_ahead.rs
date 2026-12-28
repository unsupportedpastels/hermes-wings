//! Starts the web process while the user points at a page's button.
//!
//! Starting it takes about as long as the first half of the page. An empty page in a hidden web view
//! has it done by the time of the click, for about a third of the memory of a loaded one, and goes
//! again when the click does not come. The real page is never loaded ahead: that would cost several
//! hundred MB and its requests for pages nobody opens.

use std::time::{Duration, Instant};

use gpui::{App, Context, Window};
use wings_shell::model::NavDestination;
use wings_webview::WebViewInitOptions;
use wings_webview::embed::{PortalEmbedConfig, server::BLANK_PATH};

use super::{SecondaryRouteRequest, SecondarySurfaceHost, perf_log};
use crate::globals::webview_count;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_actions::closed_page;

/// Shorter than a glance at the button, longer than passing over it.
const POINTED_FOR: Duration = Duration::from_millis(60);
/// How long the empty page waits for the click.
const KEPT_FOR: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(crate) struct Ahead {
    /// The page the user points at.
    pointed: Option<NavDestination>,
    /// The web view is being made for an empty page.
    pub(super) making: bool,
    /// The mounted web view holds the empty page.
    pub(super) ready: bool,
}

impl Ahead {
    pub(super) fn url(&self, config: &PortalEmbedConfig, origin: &str) -> String {
        if self.making {
            format!("{}{BLANK_PATH}", origin.trim_end_matches('/'))
        } else {
            config.launch_url(origin)
        }
    }
}

impl SecondarySurfaceHost {
    /// Uses up the empty page. True when it was made for other settings than `options`, which a web
    /// view only takes when it is made: then it has to go.
    pub(super) fn take_ahead(&mut self, options: &WebViewInitOptions) -> bool {
        std::mem::take(&mut self.ahead.ready) && self.last_init_options.as_ref() != Some(options)
    }

    /// Makes a hidden web view with an empty page, unless there is one already.
    pub(crate) fn make_ahead(
        &mut self,
        request: SecondaryRouteRequest<'_>,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if webview_count(cx) > 0 || !request.webapp_dir.is_some_and(std::path::Path::is_dir) {
            return false;
        }
        self.ahead.making = true;
        let opened = self.open_route_path_with_now(request, None, now, window, cx);
        self.ahead.making = false;
        perf_log::cancel_route_for(self.host_id);
        let failed = opened != Ok(true) || self.last_note.is_some();
        (self.active_destination, self.active_route) = (None, None);
        (self.loopback_url, self.last_note, self.runtime_missing) = (None, None, false);
        if failed {
            // The click will try again, and say what is wrong.
            self.evict(cx);
            return false;
        }
        let _ = self.with_host_mut(cx, |host| host.set_active_at(false, now));
        self.ahead.ready = true;
        true
    }

    /// Drops the empty page of `generation` if it was not used.
    fn drop_ahead(&mut self, generation: u64, cx: &mut App) -> bool {
        self.ahead.ready && self.idle_generation == generation && self.evict(cx)
    }
}

/// The pointer came to rest on the button of a page, or left it.
pub(crate) fn point_at(
    ws: &mut Ws,
    page: Option<NavDestination>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let page = page.filter(|p| super::route_for_destination(*p).is_some());
    ws.secondary.ahead.pointed = page;
    if page.is_none() || webview_count(cx) > 0 {
        return;
    }
    cx.spawn_in(window, async move |ws, cx| {
        cx.background_executor().timer(POINTED_FOR).await;
        let made = ws.update_in(cx, |ws, window, cx| {
            let wanted = page.filter(|_| ws.secondary.ahead.pointed == page)?;
            let made = ws.make_page_ahead(wanted, window, cx);
            made.then_some(ws.secondary.idle_generation)
        });
        let Ok(Some(generation)) = made else {
            return;
        };
        closed_page::note("web process started ahead");
        cx.background_executor().timer(KEPT_FOR).await;
        let _ = ws.update(cx, |ws, cx| {
            if ws.secondary.drop_ahead(generation, cx) {
                closed_page::note("dropped: not opened");
            }
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "secondary_ahead_tests.rs"]
mod tests;
