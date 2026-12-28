//! Cold-load reveal veil and native-webview corner-clip synchronization for embedded pages.
//!
//! On macOS with a blurred window, `WKWebView` runs with `drawsBackground = NO` beneath GPUI's
//! Metal layer. Mounting its `NativeView` at real bounds keeps WebKit unthrottled while a GPUI
//! veil painted *after* the native view covers the opening with the stage (or glass-tinted
//! canvas) until `applyTheme()` reports `guest.themeReported` plus a brief settle window for
//! WebKit's first committed layer (or fallback timeouts if a document never reports theme).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyElement, App, Div, Hsla, IntoElement, Window, fill};
use wings_shell::narrow::Side;
use wings_tokens::generated::radius;
use wings_ui::backdrop::corners::{CornerSet, after, inner_corner_radius_pt};
use wings_ui::scale::interface_scale;
use wings_ui::{GlassScope, Theme};
use wings_webview::BrowserHost;
use wings_webview::embed::server::BLANK_PATH;
use wings_webview::events::{BrowserEvent, CornerMask, NavState};

use crate::globals::WebViewHostGlobal;
use crate::workspace::WingsWorkspace;

/// Two 60 Hz frames after `guest.themeReported` so WebKit commits its themed layer first.
pub(crate) const REVEAL_SETTLE: Duration = Duration::from_millis(32);
/// Fallback after `guest.ready` if a document never invokes `setTitleBarTheme`.
pub(crate) const READY_FALLBACK: Duration = Duration::from_millis(500);
/// Hard ceiling after starting a cold load so a broken page can never stay veiled.
pub(crate) const REVEAL_TIMEOUT: Duration = Duration::from_secs(4);
/// Fixed 1pt stroke width matching GPUI's `.border_1()` on rounded frame and modal cards.
pub(crate) const FRAME_BORDER_PT: f32 = 1.0;
/// Outer corner radius (design px) of the free-tier verification modal card.
pub(crate) const FREE_TIER_CARD_RADIUS_PX: f32 = 12.0;
/// Shrink (pt) applied to `CALayer.cornerRadius` behind a translucent glass spandrel so the
/// web layer reaches slightly further under the 1pt border without leaking past `r_outer`.
const GLASS_CLIP_INSET_PT: f32 = 0.5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RevealState {
    generation: u64,
    veiled: bool,
    ready_seen: bool,
    theme_reported: bool,
}

/// Generation-tagged reveal gate preventing stale timers from unmasking a newer load.
#[derive(Clone, Default)]
pub(crate) struct RevealGate(Rc<Cell<RevealState>>);

impl RevealGate {
    /// Starts a new cold load or reload and returns its generation token.
    pub(crate) fn begin_load(&self) -> u64 {
        let mut st = self.0.get();
        st.generation = st.generation.wrapping_add(1).max(1);
        st.veiled = true;
        st.ready_seen = false;
        st.theme_reported = false;
        self.0.set(st);
        st.generation
    }

    /// Notes `guest.ready` (`DOMContentLoaded`); returns the generation once for fallback reveal.
    pub(crate) fn note_ready(&self) -> Option<u64> {
        let mut st = self.0.get();
        if !st.veiled || st.theme_reported || st.ready_seen {
            return None;
        }
        st.ready_seen = true;
        self.0.set(st);
        Some(st.generation)
    }

    /// Notes `guest.themeReported` (`applyTheme`); returns the generation once for settle reveal.
    pub(crate) fn note_theme_reported(&self) -> Option<u64> {
        let mut st = self.0.get();
        if !st.veiled || st.theme_reported {
            return None;
        }
        st.theme_reported = true;
        self.0.set(st);
        Some(st.generation)
    }

    /// Clears the veil if `generation` still matches the active load.
    pub(crate) fn reveal_if(&self, generation: u64) -> bool {
        let mut st = self.0.get();
        if !st.veiled || st.generation != generation {
            return false;
        }
        st.veiled = false;
        self.0.set(st);
        true
    }

    /// Drops any active veil and invalidates all pending timer generations.
    pub(crate) fn reset(&self) {
        let mut st = self.0.get();
        st.generation = st.generation.wrapping_add(1);
        st.veiled = false;
        st.ready_seen = false;
        st.theme_reported = false;
        self.0.set(st);
    }

    /// Returns `true` while the veil should cover the embedded `NativeView`.
    pub(crate) fn is_veiled(&self) -> bool {
        self.0.get().veiled
    }

    /// Returns the monotonic generation of the latest load or reset.
    pub(crate) fn generation(&self) -> u64 {
        self.0.get().generation
    }

    /// Schedules a reveal check after `delay` and refreshes `window` when it unmasks.
    pub(crate) fn schedule(
        &self,
        generation: u64,
        delay: Duration,
        window: &mut Window,
        cx: &mut App,
    ) {
        let gate = self.clone();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(delay).await;
                if gate.reveal_if(generation) {
                    let _ = cx.update(|window, _| window.refresh());
                }
            })
            .detach();
    }
}

/// Per-open reveal timers and backend event channels handed to [`schedule_open`].
#[derive(Default)]
pub(super) struct OpenWatch {
    pub(super) init_err: Option<async_channel::Receiver<()>>,
    pub(super) nav: Option<async_channel::Receiver<bool>>,
    pub(super) browser_events: Option<async_channel::Receiver<BrowserEvent>>,
    pub(super) generation: Option<u64>,
}

/// Returns `true` for blank/prewarm URLs that must not unmask a real page load early.
#[must_use]
pub(crate) fn is_blank_url(url: &str) -> bool {
    url == "about:blank" || url.ends_with(BLANK_PATH)
}

/// Returns `true` when navigation state indicates a page finished, failed, or was blocked
/// (so a scriptless or WebKit error page reveals via `READY_FALLBACK` within 1 s).
#[must_use]
pub(crate) fn should_settle_on_nav(nav: &NavState, saw_loading: bool, blocked: bool) -> bool {
    blocked || (!nav.loading && !is_blank_url(&nav.url) && (saw_loading || !nav.url.is_empty()))
}

/// Wraps `host.on_event` to forward `NavigationBlocked` (`true`) and `NavStateChanged` (`false`).
pub(super) fn watch_nav(
    mut host: BrowserHost,
    slot: &mut Option<async_channel::Receiver<bool>>,
) -> BrowserHost {
    let (tx, rx) = async_channel::bounded(4);
    *slot = Some(rx);
    let prev = host.on_event;
    host.on_event = Rc::new(move |event| {
        prev(event);
        match event {
            BrowserEvent::NavigationBlocked { kind, .. }
                if *kind != wings_webview::policy::NavBlockKind::Subframe =>
            {
                let _ = tx.try_send(true);
            }
            BrowserEvent::NavStateChanged => {
                let _ = tx.try_send(false);
            }
            _ => {}
        }
    });
    host
}

/// Schedules the timeout reveal (when a load started), async init-error refresh, and nav settle.
pub(super) fn schedule_open(
    gate: &RevealGate,
    watch: OpenWatch,
    ok: bool,
    has_note: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if !ok || has_note {
        gate.reset();
    }
    if !ok {
        return;
    }
    if let Some(g) = watch.generation.filter(|_| !has_note) {
        gate.schedule(g, REVEAL_TIMEOUT, window, cx);
    }
    if let Some(rx) = watch.init_err {
        let gate = gate.clone();
        window
            .spawn(cx, async move |cx| {
                if rx.recv().await.is_ok() {
                    gate.reset();
                    let _ = cx.update(|w, _| w.refresh());
                }
            })
            .detach();
    }
    if let Some(rx) = watch.browser_events {
        window
            .spawn(cx, async move |cx| {
                while let Ok(ev) = rx.recv().await {
                    let Some((title, detail, tone)) =
                        crate::secondary::events::toast_for_browser_event(&ev)
                    else {
                        continue;
                    };
                    let updated = cx.update(|w, cx| {
                        if let Some(ws) = w.root::<WingsWorkspace>().flatten() {
                            ws.update(cx, |ws, cx| {
                                ws.push_toast(title, detail, tone);
                                cx.notify();
                            });
                        }
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })
            .detach();
    }
    if let Some(rx) = watch.nav {
        let gate = gate.clone();
        window
            .spawn(cx, async move |cx| {
                let mut last_gen = 0u64;
                let mut saw_loading = false;
                while let Ok(blocked) = rx.recv().await {
                    let cur = gate.generation();
                    if cur != last_gen {
                        last_gen = cur;
                        saw_loading = false;
                    }
                    if !gate.is_veiled() {
                        continue;
                    }
                    let _ = cx.update(|w, cx| {
                        let win_id = w.window_handle().window_id();
                        let nav = cx
                            .try_global::<WebViewHostGlobal>()
                            .and_then(|g| g.host(Some(win_id)))
                            .and_then(wings_webview::WebViewHost::backend)
                            .map(|b| b.nav_state())
                            .unwrap_or_default();
                        saw_loading |= nav.loading;
                        if should_settle_on_nav(&nav, saw_loading, blocked)
                            && let Some(g) = gate.note_ready()
                        {
                            gate.schedule(g, READY_FALLBACK, w, cx);
                        }
                    });
                }
            })
            .detach();
    }
}

/// Veil fill color covering the warming `NativeView` without a white or see-through flash.
///
/// Under full-window glass, returns the same glass-tinted canvas the shell paints; otherwise
/// returns the opaque `stage()` color matching `portal-secondary-surface` and `--hermes-boot-background`.
#[must_use]
pub(crate) fn veil_color(theme: Theme) -> Hsla {
    if let Some(glass) = theme.glass().filter(|g| g.scope == GlassScope::Window) {
        let kept = f32::from(100 - glass.tint.min(100)) / 100.0;
        theme.canvas().opacity(kept)
    } else {
        theme.stage()
    }
}

/// Paints the warming veil over `el` (after its child `NativeView`) while `veiled` is `true`.
pub(crate) fn wrap_with_veil(el: Div, veiled: bool, theme: Theme) -> AnyElement {
    if !veiled {
        return el.into_any_element();
    }
    let color = veil_color(theme);
    after(el, move |bounds, window, _| {
        window.paint_quad(fill(bounds, color));
    })
    .into_any_element()
}

/// Marks all four corners of a secondary-page `ShellFrame` for spandrel repainting.
pub(crate) fn frame(shell: wings_shell::frame::ShellFrame) -> wings_shell::frame::ShellFrame {
    shell.mask_frame_corners(CornerSet::ALL)
}

/// Computes the scaled inner corner radius (logical points) of `portal-workspace-frame`.
#[must_use]
pub(crate) fn frame_inner_radius_pt(framed: bool) -> f32 {
    inner_corner_radius_pt(
        radius::PORTAL_RADIUS_FRAME,
        FRAME_BORDER_PT,
        interface_scale(),
        framed,
    )
}

/// Which bottom corner of `portal-workspace-frame` a docked tool pane (browser, bot screen,
/// or live artifact preview) touches. Unframed or sheet-mounted panes need no rounding.
#[must_use]
pub(crate) const fn docked_tool_corner_mask(
    framed: bool,
    shows_right: bool,
    docks_right: bool,
    mirrored: bool,
) -> (CornerMask, CornerSet) {
    if !framed || !shows_right || !docks_right {
        return (CornerMask::NONE, CornerSet::NONE);
    }
    if mirrored {
        (CornerMask::BOTTOM_LEFT, CornerSet::BOTTOM_LEFT)
    } else {
        (CornerMask::BOTTOM_RIGHT, CornerSet::BOTTOM_RIGHT)
    }
}

/// Returns `(frame_opaque, tool_opaque)` matching `window_spandrel_color` and `Dock::glass_edge`.
#[must_use]
pub(crate) fn frame_spandrels_opaque(
    theme: Theme,
    mirrored: bool,
    docked_sidebar: bool,
) -> (bool, bool) {
    if theme.canvas().a < 1.0 - 1e-4 {
        return (false, false);
    }
    match theme.glass().filter(|g| g.tint > 0).map(|g| g.scope) {
        Some(GlassScope::Window) => (false, false),
        Some(GlassScope::Sidebar) => (true, !(mirrored && docked_sidebar)),
        None => (true, true),
    }
}

/// Chooses the native `CALayer` clip `(radius_pt, mask)` for a webview behind GPUI's spandrel
/// ring and 1pt border. When the GPUI spandrel is opaque, leaving the webview unclipped avoids
/// double antialiasing at `r_inner` (0% wallpaper seam) while the opaque ring + border still hide
/// 100% of the webview outside `r_outer`.
#[must_use]
pub(crate) fn webview_corner_clip(
    inner_r: f32,
    mask: CornerMask,
    spandrel_opaque: bool,
) -> (f32, CornerMask) {
    if mask.is_empty() || !inner_r.is_finite() || inner_r <= 0.0 || spandrel_opaque {
        return (0.0, CornerMask::NONE);
    }
    let r = (inner_r - GLASS_CLIP_INSET_PT).max(0.0);
    if r > 0.0 {
        (r, mask)
    } else {
        (0.0, CornerMask::NONE)
    }
}

/// Synchronizes native layer corner clipping across every live embedded webview in `ws`.
///
/// The macOS backend caches `(radius, mask)` so unchanged frames issue zero AppKit calls.
pub(crate) fn sync_webview_corners(ws: &mut WingsWorkspace, cx: &mut App) {
    let framed = ws.shell.rail_docks();
    let scale = interface_scale();
    let mirrored = ws.shell.mirrored_dock();
    let docked_sidebar = ws.shell.shows(Side::Left) && ws.shell.docks(Side::Left);
    let (frame_opaque, tool_opaque) = frame_spandrels_opaque(ws.theme, mirrored, docked_sidebar);
    let modal_opaque = wings_ui::backdrop::over(ws.theme.stage(), ws.theme.scrim()).a >= 1.0 - 1e-4;
    let raw_frame_r =
        inner_corner_radius_pt(radius::PORTAL_RADIUS_FRAME, FRAME_BORDER_PT, scale, framed);
    let raw_frame_mask = if framed {
        CornerMask::ALL
    } else {
        CornerMask::NONE
    };
    let (frame_r, frame_mask) = webview_corner_clip(raw_frame_r, raw_frame_mask, frame_opaque);
    let (raw_tool_mask, _) = docked_tool_corner_mask(
        framed,
        ws.shell.shows(Side::Right),
        ws.shell.docks(Side::Right),
        mirrored,
    );
    let (tool_r, tool_mask) = webview_corner_clip(raw_frame_r, raw_tool_mask, tool_opaque);
    let raw_modal_r =
        inner_corner_radius_pt(radius::PORTAL_RADIUS_SURFACE, FRAME_BORDER_PT, scale, true);
    let raw_check_r =
        inner_corner_radius_pt(FREE_TIER_CARD_RADIUS_PX, FRAME_BORDER_PT, scale, true);
    let (modal_r, _) = webview_corner_clip(raw_modal_r, CornerMask::BOTTOM, modal_opaque);
    let (check_r, _) = webview_corner_clip(raw_check_r, CornerMask::BOTTOM, modal_opaque);

    if ws.secondary.owns_slot(cx) {
        let _ = ws.secondary.with_host_mut(cx, |host| {
            if let Some(backend) = host.backend_mut() {
                backend.set_corner_clip(frame_r, frame_mask);
            }
        });
    }
    if let Some(backend) = ws.browser_pane.host.backend_mut() {
        backend.set_corner_clip(tool_r, tool_mask);
    }
    if let Some(backend) = ws.browser_pane.bot_screen.host.backend_mut() {
        backend.set_corner_clip(tool_r, tool_mask);
    }
    ws.inline_preview
        .sync_corner_clip(tool_r, tool_mask, modal_r);
    ws.live.free_tier_check.sync_corner_clip(check_r);
    crate::plugin_host::sync_corner_clip(frame_r, frame_mask, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_ui::{Backdrop, Frost, Glass, WindowLook};

    #[test]
    fn reveal_gate_tracks_generations_and_rejects_stale_timers() {
        let gate = RevealGate::default();
        assert!(!gate.is_veiled());
        assert_eq!(gate.note_ready(), None);
        assert_eq!(gate.note_theme_reported(), None);

        let g1 = gate.begin_load();
        assert!(gate.is_veiled());
        assert_eq!(gate.note_ready(), Some(g1));
        assert_eq!(gate.note_ready(), None);
        assert_eq!(gate.note_theme_reported(), Some(g1));
        assert_eq!(gate.note_theme_reported(), None);
        assert!(!gate.reveal_if(g1.wrapping_add(99)));
        assert!(gate.is_veiled());

        // Starting a newer load invalidates the earlier generation.
        let g2 = gate.begin_load();
        assert_ne!(g1, g2);
        assert!(!gate.reveal_if(g1));
        assert!(gate.is_veiled());
        assert!(gate.reveal_if(g2));
        assert!(!gate.is_veiled());
        assert!(!gate.reveal_if(g2));

        let g3 = gate.begin_load();
        gate.reset();
        assert!(!gate.is_veiled());
        assert!(!gate.reveal_if(g3));
    }

    #[test]
    fn reveal_gate_ignores_late_ready_after_theme_reported() {
        let gate = RevealGate::default();
        let g = gate.begin_load();
        assert_eq!(gate.note_theme_reported(), Some(g));
        assert_eq!(gate.note_ready(), None);
    }

    #[test]
    fn veil_color_uses_stage_for_solid_and_sidebar_glass_and_tint_for_window_glass() {
        let dark = Theme::dark();
        assert_eq!(veil_color(dark), dark.stage());
        let sidebar = dark.with_backdrop(Backdrop {
            artwork: None,
            dark: WindowLook {
                glass: Some(Glass {
                    tint: 29,
                    scope: GlassScope::Sidebar,
                    frost: Frost::Titlebar,
                }),
                fade: 0,
            },
            light: WindowLook::SOLID,
        });
        assert_eq!(veil_color(sidebar), dark.stage());
        let window = dark.with_backdrop(Backdrop {
            artwork: None,
            dark: WindowLook {
                glass: Some(Glass {
                    tint: 35,
                    scope: GlassScope::Window,
                    frost: Frost::UnderWindow,
                }),
                fade: 0,
            },
            light: WindowLook::SOLID,
        });
        assert_eq!(veil_color(window), dark.canvas().opacity(0.65));
    }

    #[test]
    fn docked_tool_corner_mask_follows_orientation_and_framing() {
        assert_eq!(
            docked_tool_corner_mask(true, true, true, false),
            (CornerMask::BOTTOM_RIGHT, CornerSet::BOTTOM_RIGHT)
        );
        assert_eq!(
            docked_tool_corner_mask(true, true, true, true),
            (CornerMask::BOTTOM_LEFT, CornerSet::BOTTOM_LEFT)
        );
        assert_eq!(
            docked_tool_corner_mask(false, true, true, false),
            (CornerMask::NONE, CornerSet::NONE)
        );
        assert_eq!(
            docked_tool_corner_mask(true, true, false, false),
            (CornerMask::NONE, CornerSet::NONE)
        );
        assert_eq!(
            docked_tool_corner_mask(true, false, true, true),
            (CornerMask::NONE, CornerSet::NONE)
        );
    }

    #[test]
    fn nav_settle_covers_errors_and_blocks_without_unmasking_blank_or_inflight() {
        let mut nav = NavState::default();
        // Stray empty-URL event before loading starts stays ignored unless blocked.
        assert!(!should_settle_on_nav(&nav, false, false));
        assert!(should_settle_on_nav(&nav, false, true));
        // Failed provisional navigation (saw_loading=true, now loading=false, empty URL) settles.
        assert!(should_settle_on_nav(&nav, true, false));
        // Blank and hover-ahead prewarm URLs never trigger early settle.
        for blank in ["about:blank", &format!("http://127.0.0.1:4321{BLANK_PATH}")] {
            nav.url = blank.to_owned();
            assert!(!should_settle_on_nav(&nav, true, false));
        }
        // In-flight load stays veiled until finish/fail or bridge ready.
        nav.url = "http://127.0.0.1:4321/#/library".to_owned();
        nav.loading = true;
        assert!(!should_settle_on_nav(&nav, true, false));
        // Scriptless finished document (e.g. bare 404/500) settles via READY_FALLBACK (500 ms).
        nav.loading = false;
        assert!(should_settle_on_nav(&nav, true, false));
        assert!(READY_FALLBACK < Duration::from_secs(1));
    }

    #[test]
    fn watch_nav_forwards_block_and_state_and_preserves_prior_handler() {
        let seen = Rc::new(Cell::new(0usize));
        let seen_prev = Rc::clone(&seen);
        let mut base = BrowserHost::recording(Default::default(), Default::default(), None);
        base.on_event = Rc::new(move |_| seen_prev.set(seen_prev.get() + 1));
        let mut rx = None;
        let wrapped = watch_nav(base, &mut rx);
        let rx = rx.expect("receiver created");
        (wrapped.on_event)(&BrowserEvent::NavStateChanged);
        (wrapped.on_event)(&BrowserEvent::PopupDenied {
            origin: "https://example.com".into(),
        });
        (wrapped.on_event)(&BrowserEvent::NavigationBlocked {
            url: "https://example.com".into(),
            reason: wings_webview::policy::NavBlock::ExternalProtocol,
            kind: wings_webview::policy::NavBlockKind::Subframe,
        });
        (wrapped.on_event)(&BrowserEvent::NavigationBlocked {
            url: "https://example.com".into(),
            reason: wings_webview::policy::NavBlock::ExternalProtocol,
            kind: wings_webview::policy::NavBlockKind::NavigationDenied,
        });
        assert_eq!(seen.get(), 4);
        assert_eq!(rx.try_recv(), Ok(false));
        assert_eq!(rx.try_recv(), Ok(true));
        assert!(rx.try_recv().is_err());
        drop(wrapped);
        assert!(rx.is_closed());
    }

    #[gpui::test]
    fn reveal_gate_covers_cold_error_reconnect_and_leaves_second_open_uncovered(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::RuntimeOptions;
        use crate::globals::register_globals;
        use crate::secondary::{SecondaryRouteRequest, SecondarySurfaceHost};
        use std::time::Instant;
        use wings_shell::model::NavDestination;

        crate::install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let dir = std::env::temp_dir().join(format!("wings-reveal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tempdir");
        std::fs::write(dir.join("index.html"), b"<!doctype html><html></html>").expect("index");
        let win =
            cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
        let t0 = Instant::now();
        let req = |dest, webapp| SecondaryRouteRequest {
            destination: dest,
            theme: Theme::dark(),
            profile: "default",
            session_id: None,
            webapp_dir: webapp,
            gateway_display_url: None,
        };
        let mut host = SecondarySurfaceHost::default();

        // 1. Cold open veils immediately.
        win.update(cx, |_, w, cx| {
            assert_eq!(
                host.open_route_with_now(
                    req(NavDestination::Settings, Some(dir.as_path())),
                    t0,
                    w,
                    cx,
                ),
                Ok(true)
            );
            assert!(host.reveal.is_veiled());
            // Reconnect / retry mid-load bumps generation; stale timer cannot clear it.
            let g1 = host.reveal.generation();
            assert_eq!(host.retry_active_route(Theme::dark(), w, cx), Ok(true));
            let g2 = host.reveal.generation();
            assert_ne!(g1, g2);
            assert!(!host.reveal.reveal_if(g1));
            assert!(host.reveal.is_veiled());
            // Page emits guest.ready (e.g. error/signed-out page without setTitleBarTheme):
            // mark host active and schedule READY_FALLBACK (500 ms < 1 s).
            gpui::BorrowAppContext::update_global::<WebViewHostGlobal, _>(cx, |g, _| {
                g.test_host_mut().mark_ready();
            });
            assert_eq!(host.reveal.note_ready(), Some(g2));
            host.reveal.schedule(g2, READY_FALLBACK, w, cx);
        })
        .unwrap();
        cx.background_executor.advance_clock(READY_FALLBACK);
        cx.run_until_parked();
        assert!(!host.reveal.is_veiled());

        // 2. Second opening (Settings -> Chats -> Settings) and warm switch to Library have no cover.
        win.update(cx, |_, w, cx| {
            let _ = host.hide_for_chats(t0, cx);
            assert_eq!(
                host.open_route_with_now(
                    req(NavDestination::Settings, Some(dir.as_path())),
                    t0,
                    w,
                    cx,
                ),
                Ok(true)
            );
            assert!(!host.reveal.is_veiled(), "second open must not be veiled");
            assert_eq!(
                host.open_route_with_now(
                    req(NavDestination::Library, Some(dir.as_path())),
                    t0,
                    w,
                    cx,
                ),
                Ok(true)
            );
            assert!(
                !host.reveal.is_veiled(),
                "warm SPA switch must not be veiled"
            );
            // 3. Missing webapp error resets any active veil immediately.
            let _ = host.reveal.begin_load();
            assert_eq!(
                host.open_route_with_now(req(NavDestination::Settings, None), t0, w, cx),
                Ok(true)
            );
            assert!(!host.reveal.is_veiled(), "error note must clear veil");
            // 4. Async InitFailed clears an active veil immediately.
            let (tx, rx) = async_channel::bounded(1);
            let g = host.reveal.begin_load();
            schedule_open(
                &host.reveal,
                OpenWatch {
                    init_err: Some(rx),
                    nav: None,
                    browser_events: None,
                    generation: Some(g),
                },
                true,
                false,
                w,
                cx,
            );
            let _ = tx.try_send(());
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!host.reveal.is_veiled(), "InitFailed must clear veil");

        // 5. Blocked/failed navigation without guest.ready reveals within READY_FALLBACK (500 ms).
        win.update(cx, |_, w, cx| {
            let (tx, rx) = async_channel::bounded(2);
            let g = host.reveal.begin_load();
            schedule_open(
                &host.reveal,
                OpenWatch {
                    init_err: None,
                    nav: Some(rx),
                    browser_events: None,
                    generation: Some(g),
                },
                true,
                false,
                w,
                cx,
            );
            let _ = tx.try_send(true);
            drop(tx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(host.reveal.is_veiled(), "still waiting for READY_FALLBACK");
        cx.background_executor.advance_clock(READY_FALLBACK);
        cx.run_until_parked();
        assert!(!host.reveal.is_veiled(), "blocked nav must reveal <= 1 s");

        // 6. Eviction clears veil and second cold load is not stuck.
        win.update(cx, |_, _, cx| host.evict(cx)).unwrap();
        assert!(!host.reveal.is_veiled());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "secondary_reveal_seam_tests.rs"]
mod seam_tests;
