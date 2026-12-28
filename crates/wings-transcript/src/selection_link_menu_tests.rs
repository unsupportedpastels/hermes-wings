use std::rc::Rc;

use gpui::{
    Bounds, Context, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    Modifiers, ParentElement, Pixels, Render, Styled, TestAppContext, VisualTestContext, Window,
    div, point, px, size,
};
use wings_ui::{Theme, menu_nav};

use super::context_menu::build_context_menu;
use super::link_menu::LinkMenuCaps;
use super::resolve_context_menu_at;
use crate::model::{ActionHandler, ReplyToAuthor, TranscriptAction};
use crate::selection::{
    BlockKind, LinkHit, SelectableBlock, SelectionBlockId, SelectionInner, TranscriptContextMenu,
    TranscriptSelection,
};

struct MenuHost {
    sel: TranscriptSelection,
    handler: ActionHandler,
    focus: FocusHandle,
}

impl Focusable for MenuHost {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MenuHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        menu_nav::begin_frame(window, cx);
        let menu = self.sel.0.borrow().context_menu.clone();
        let el = menu
            .as_ref()
            .map(|m| build_context_menu(m, &self.sel, &Theme::dark(), &self.handler));
        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(|ev: &KeyDownEvent, window, cx| {
                if menu_nav::handle_key(ev, window, cx) {
                    cx.stop_propagation();
                    window.refresh();
                }
            })
            .children(el)
    }
}

fn mount_menu_with(
    cx: &mut TestAppContext,
    url: &str,
    caps: LinkMenuCaps,
) -> (
    VisualTestContext,
    TranscriptSelection,
    Rc<std::cell::RefCell<Vec<TranscriptAction>>>,
) {
    let sel = TranscriptSelection::default();
    sel.set_link_menu_caps(caps);
    sel.0.borrow_mut().context_menu = Some(TranscriptContextMenu {
        position: point(px(40.0), px(40.0)),
        reply: None,
        selection_text: String::new(),
        link_url: Some(url.to_owned()),
    });
    let log: Rc<std::cell::RefCell<Vec<TranscriptAction>>> = Rc::default();
    let log_cb = Rc::clone(&log);
    let handler: ActionHandler = Rc::new(move |act, _, _| log_cb.borrow_mut().push(act));
    let sel_view = sel.clone();
    let win = cx.add_window(|window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        MenuHost {
            sel: sel_view,
            handler,
            focus,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (vcx, sel, log)
}

#[gpui::test]
fn link_context_menu_matches_desktop_order_and_mailto(cx: &mut TestAppContext) {
    // 1. HTTPS link renders Open in in-app browser -> Open in external browser -> Copy URL.
    let (mut vcx, _, _) = mount_menu_with(cx, "https://example.test/doc", LinkMenuCaps::default());
    let app = vcx
        .debug_bounds("transcript-ctx-open-in-app")
        .expect("missing transcript-ctx-open-in-app");
    let ext = vcx
        .debug_bounds("transcript-ctx-open-link")
        .expect("missing transcript-ctx-open-link");
    let copy = vcx
        .debug_bounds("transcript-ctx-copy-link")
        .expect("missing transcript-ctx-copy-link");
    assert!(
        app.origin.y < ext.origin.y,
        "open-in-app must be above open-link"
    );
    assert!(
        ext.origin.y < copy.origin.y,
        "open-link must be above copy-link"
    );
    assert!(
        vcx.debug_bounds("transcript-ctx-copy-resolved-link")
            .is_none(),
        "non-remote non-loopback must not show Copy resolved URL"
    );

    // 2. mailto: link renders Open in external browser -> Copy URL (no Open in in-app browser).
    let (mut vcx_m, _, _) = mount_menu_with(
        cx,
        "mailto:user@example.test?subject=hi",
        LinkMenuCaps::default(),
    );
    assert!(vcx_m.debug_bounds("transcript-ctx-open-in-app").is_none());
    let ext_m = vcx_m
        .debug_bounds("transcript-ctx-open-link")
        .expect("missing mailto open-link");
    let copy_m = vcx_m
        .debug_bounds("transcript-ctx-copy-link")
        .expect("missing mailto copy-link");
    assert!(ext_m.origin.y < copy_m.origin.y);
    assert!(
        vcx_m
            .debug_bounds("transcript-ctx-copy-resolved-link")
            .is_none()
    );

    // 3. Remote gateway + loopback HTTP(S) adds Copy resolved URL last; clicking dispatches actions.
    let (mut vcx_r, _, log_r) = mount_menu_with(
        cx,
        "http://localhost:5173/app",
        LinkMenuCaps {
            open_in_app: true,
            remote_gateway: true,
        },
    );
    let app_r = vcx_r
        .debug_bounds("transcript-ctx-open-in-app")
        .expect("app");
    let ext_r = vcx_r.debug_bounds("transcript-ctx-open-link").expect("ext");
    let copy_r = vcx_r
        .debug_bounds("transcript-ctx-copy-link")
        .expect("copy");
    let res_r = vcx_r
        .debug_bounds("transcript-ctx-copy-resolved-link")
        .expect("copy resolved");
    assert!(app_r.origin.y < ext_r.origin.y);
    assert!(ext_r.origin.y < copy_r.origin.y);
    assert!(copy_r.origin.y < res_r.origin.y);
    assert!(
        log_r.borrow().is_empty(),
        "must never open or resolve without a click"
    );
    vcx_r.simulate_click(res_r.center(), Modifiers::none());
    vcx_r.run_until_parked();
    assert_eq!(
        *log_r.borrow(),
        vec![TranscriptAction::CopyResolvedUrl(
            "http://localhost:5173/app".to_owned()
        )]
    );

    // 4. Remote gateway + non-loopback does NOT show Copy resolved URL; open_in_app=false hides it.
    let (mut vcx_h, _, log_h) = mount_menu_with(
        cx,
        "https://localhost.evil.test/x",
        LinkMenuCaps {
            open_in_app: false,
            remote_gateway: true,
        },
    );
    assert!(vcx_h.debug_bounds("transcript-ctx-open-in-app").is_none());
    assert!(
        vcx_h
            .debug_bounds("transcript-ctx-copy-resolved-link")
            .is_none()
    );
    let ext_h = vcx_h.debug_bounds("transcript-ctx-open-link").expect("ext");
    vcx_h.simulate_click(ext_h.center(), Modifiers::none());
    vcx_h.run_until_parked();
    assert_eq!(
        *log_h.borrow(),
        vec![TranscriptAction::OpenUrlExternal(
            "https://localhost.evil.test/x".to_owned()
        )]
    );
}

#[test]
fn link_context_menu_rejects_unsafe_and_malformed_schemes() {
    let mut inner = SelectionInner::default();
    let bounds: Bounds<Pixels> = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(20.0)));
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
        "vbscript:x",
        "mailto:",
        "mailto://evil.example/x",
        "mailto:?subject=only",
        "mailto:user@example.test\n",
        "mailto:user<x>@example.test",
        "https://example.test/\n",
    ] {
        inner.blocks = vec![SelectableBlock {
            id: SelectionBlockId {
                msg_idx: 0,
                block_seq: 0,
            },
            msg_idx: 0,
            msg_id: "m0".into(),
            author: ReplyToAuthor::Assistant,
            can_reply: false,
            is_reply_content: false,
            kind: BlockKind::Flow,
            text: "x".into(),
            bounds,
            clip_mask: bounds,
            hitbox: None,
            spans: vec![],
            links: vec![LinkHit {
                bounds,
                url: bad.into(),
            }],
        }];
        let menu = resolve_context_menu_at(&inner, point(px(10.0), px(10.0)), Some(0));
        assert!(menu.is_none(), "unsafe link unexpectedly admitted: {bad:?}");
    }
    for good in [
        "mailto:user@example.test",
        "MAILTO:User@Example.TEST?subject=Hello",
        "http://localhost:5173",
        "https://example.test/a",
    ] {
        inner.blocks[0].links = vec![LinkHit {
            bounds,
            url: good.into(),
        }];
        let menu = resolve_context_menu_at(&inner, point(px(10.0), px(10.0)), Some(0))
            .unwrap_or_else(|| panic!("expected valid link: {good:?}"));
        assert_eq!(menu.link_url.as_deref(), Some(good));
    }
    assert!(super::link_menu::is_loopback_http_url(
        "http://[::1]:5173/a"
    ));
    assert!(super::link_menu::is_loopback_http_url(
        "http://0.0.0.0:3000"
    ));
    assert!(super::link_menu::is_loopback_http_url(
        "https://127.0.0.1:8443/x"
    ));
    assert!(!super::link_menu::is_loopback_http_url(
        "http://192.0.2.1:8080"
    ));
    assert!(!super::link_menu::is_loopback_http_url(
        "https://localhost.evil.test"
    ));
}

#[gpui::test]
fn link_context_menu_supports_arrows_enter_and_typeahead(cx: &mut TestAppContext) {
    let url = "http://localhost:5173/app";
    let caps = LinkMenuCaps {
        open_in_app: true,
        remote_gateway: true,
    };
    let (mut vcx, _, log) = mount_menu_with(cx, url, caps);
    // ArrowDown -> index 0 (Open in in-app browser), ArrowDown -> index 1 (Open in external browser),
    // ArrowUp -> back to 0, Enter dispatches OpenUrlInApp.
    vcx.simulate_keystrokes("down down up enter");
    vcx.run_until_parked();
    assert_eq!(
        *log.borrow(),
        vec![TranscriptAction::OpenUrlInApp(url.to_owned())]
    );

    // First-letter search: 'c' selects "Copy URL"; second 'c' cycles to "Copy resolved URL".
    let (mut vcx2, _, log2) = mount_menu_with(cx, url, caps);
    vcx2.simulate_keystrokes("c enter");
    vcx2.run_until_parked();
    assert_eq!(
        *log2.borrow(),
        vec![TranscriptAction::CopySelection(url.to_owned())]
    );

    let (mut vcx3, _, log3) = mount_menu_with(cx, url, caps);
    vcx3.simulate_keystrokes("c c enter");
    vcx3.run_until_parked();
    assert_eq!(
        *log3.borrow(),
        vec![TranscriptAction::CopyResolvedUrl(url.to_owned())]
    );

    // First-letter 'o' jumps to Open in external browser for mailto: links.
    let (mut vcx4, _, log4) = mount_menu_with(cx, "mailto:team@example.test", caps);
    vcx4.simulate_keystrokes("o enter");
    vcx4.run_until_parked();
    assert_eq!(
        *log4.borrow(),
        vec![TranscriptAction::OpenUrlExternal(
            "mailto:team@example.test".to_owned()
        )]
    );
}
