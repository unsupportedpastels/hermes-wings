use super::*;
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

type Win = WindowHandle<WingsWorkspace>;

fn ready(win: Win, cx: &mut VisualTestContext) {
    win.update(cx, |ws, w, cx| {
        let sig = r#"{"type":"guest.bridge","payload":{"id":"dl","method":"signalDeepLinkReady","args":[]}}"#;
        assert!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, sig, w, cx).is_some());
    })
    .unwrap();
}

fn confirm(win: Win, cx: &mut VisualTestContext) {
    win.update(cx, |ws, _, cx| {
        let link = parse_deep_link("hermes://plugin/install?catalog=Sample");
        ws.deep_link_confirm = Some(DeepLinkConfirmState::new(link));
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
    let button = cx.debug_bounds("portal-deep-link-modal-confirm").unwrap();
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    win.read_with(&*cx, |ws, _| {
        assert!(ws.deep_link_confirm.is_none());
        assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
    })
    .unwrap();
}

#[gpui::test]
fn confirmed_plugin_link_belongs_only_to_its_window(cx: &mut TestAppContext) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("link-pages-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<title>link</title>").unwrap();
    let opts = RuntimeOptions {
        fixture_mode: true,
        webapp_dir: Some(dir.clone()),
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut open = |dest| {
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts.clone(), w, cx));
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        win.update(cx, |ws, w, cx| {
            let g = cx.global_mut::<WebViewHostGlobal>();
            g.slot_for_window_mut(win.window_id())
                .host
                .ensure_surface_with(SecondarySurface::Settings, || {
                    Ok((Box::new(rec.clone()), None))
                })
                .unwrap();
            ws.navigate_to(dest, Instant::now(), w, cx);
            ws.secondary.with_host_mut(cx, |h| h.mark_ready()).unwrap();
        })
        .unwrap();
        (win, rec)
    };
    let (peer, library) = open(NavDestination::Library);
    let (owner, settings) = open(NavDestination::Settings);
    let mut cx = VisualTestContext::from_window(owner.into(), cx);
    let links = |page: &RecordingWebView| {
        page.calls()
            .iter()
            .filter(|c| c.contains("host.deepLink"))
            .count()
    };
    confirm(owner, &mut cx);
    ready(peer, &mut cx);
    assert_eq!((links(&library), links(&settings)), (0, 0));
    ready(owner, &mut cx);
    assert_eq!((links(&library), links(&settings)), (0, 1));
    owner
        .update(&mut cx, |ws, w, cx| {
            ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx)
        })
        .unwrap();
    confirm(owner, &mut cx);
    assert_eq!(links(&settings), 2, "warm guest already subscribed");
    ready(owner, &mut cx);
    assert_eq!((links(&library), links(&settings)), (0, 2));
    owner
        .update(&mut cx, |ws, w, cx| {
            ws.secondary.retry_active_route(ws.theme, w, cx).unwrap();
            ws.secondary.with_host_mut(cx, |h| h.mark_ready()).unwrap();
        })
        .unwrap();
    confirm(owner, &mut cx);
    owner.update(&mut cx, |_, w, _| w.remove_window()).unwrap();
    ready(peer, &mut cx);
    assert_eq!((links(&library), links(&settings)), (0, 2));
    assert!(
        cx.cx
            .update(|cx| cx.global::<ConfirmedDeepLinks>().is_empty())
    );
    std::fs::remove_dir_all(dir).unwrap();
}
