use gpui::{Modifiers, MouseButton, TestAppContext, point, px, size};

use super::controls_tests::{make_gray1_png, open_ws, png_img};
use super::{open_draft, zoom_by_button};

fn approx(got: f32, want: f32, label: &str) {
    assert!(
        (got - want).abs() <= 1.0,
        "{label}: got {got:.2}, want {want:.2}"
    );
}

#[gpui::test]
fn lightbox_zoomed_image_grows_unclipped_with_toolbar_on_top(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx);
    vcx.simulate_resize(size(px(1280.0), px(800.0)));

    // 1. Wide 1200x400 image in 1280x800 (Desktop 584faaea: base 1088x362.7, tb.y=568.3).
    let wide = make_gray1_png(1200, 400, 0x88);
    win.update(&mut vcx, |ws, w, cx| {
        open_draft(ws, "wide", "wide.png", png_img(wide), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let tb1 = vcx
        .debug_bounds("portal-image-lightbox-toolbar")
        .expect("toolbar at 1x");
    approx(f32::from(tb1.origin.y), 568.3, "wide 1x tb.y");
    approx(f32::from(tb1.size.height), 42.0, "wide 1x tb.h");

    // 2 clicks -> 156% (1.25^2): Desktop img=(-210, 87.7, 1700, 566.7), save=(1445.5, 100.2, 32, 32).
    win.update(&mut vcx, |ws, _, cx| {
        zoom_by_button(ws, 1, cx);
        zoom_by_button(ws, 1, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let img_156 = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("image at 156%");
    let tb_156 = vcx
        .debug_bounds("portal-image-lightbox-toolbar")
        .expect("toolbar at 156%");
    let dl_156 = vcx
        .debug_bounds("portal-image-lightbox-download")
        .expect("save at 156%");
    approx(f32::from(img_156.origin.x), -210.0, "wide 156 img.x");
    approx(f32::from(img_156.origin.y), 87.7, "wide 156 img.y");
    approx(f32::from(img_156.size.width), 1700.0, "wide 156 img.w");
    approx(f32::from(img_156.size.height), 566.7, "wide 156 img.h");
    approx(
        f32::from(tb_156.origin.y),
        568.3,
        "wide 156 tb.y stays fixed",
    );
    approx(f32::from(dl_156.origin.x), 1445.5, "wide 156 save.x");
    approx(f32::from(dl_156.origin.y), 100.2, "wide 156 save.y");
    approx(f32::from(dl_156.size.width), 32.0, "wide 156 save.w");

    // Clicking the reset button (which sits ON TOP of the zoomed image) resets to 100% without closing.
    let reset = vcx
        .debug_bounds("portal-image-lightbox-zoom-reset")
        .expect("reset");
    vcx.simulate_click(reset.center(), Modifiers::none());
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.image_lightbox.open.is_some() && (ws.image_lightbox.view.scale - 1.0).abs() < 1e-4
        })
        .unwrap(),
        "toolbar on top of zoomed image must stay clickable"
    );

    // 2. Tall 200x2400 image at 800% max: Desktop img=(448, -1933, 384, 4608), tb.y=675.
    let tall = make_gray1_png(200, 2400, 0x66);
    win.update(&mut vcx, |ws, w, cx| {
        open_draft(ws, "tall", "tall.png", png_img(tall), w, cx);
        for _ in 0..10 {
            zoom_by_button(ws, 1, cx);
        }
    })
    .unwrap();
    vcx.run_until_parked();
    let img_800 = vcx
        .debug_bounds("portal-image-lightbox-image")
        .expect("tall 800%");
    approx(f32::from(img_800.origin.x), 448.0, "tall 800 img.x");
    approx(f32::from(img_800.origin.y), -1933.0, "tall 800 img.y");
    approx(f32::from(img_800.size.width), 384.0, "tall 800 img.w");
    approx(f32::from(img_800.size.height), 4608.0, "tall 800 img.h");

    // Dragging has Desktop's unbounded pan (use-zoom-pan.ts:318-326).
    let start = point(px(640.0), px(300.0));
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(px(900.0), px(420.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(900.0), px(420.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let (pan_x, pan_y) = win
        .read_with(&vcx, |ws, _| {
            (ws.image_lightbox.view.pan_x, ws.image_lightbox.view.pan_y)
        })
        .unwrap();
    approx(pan_x, 260.0, "unbounded drag pan_x");
    approx(pan_y, 120.0, "unbounded drag pan_y");

    // Clicking beside the zoomed tall image closes the lightbox.
    vcx.simulate_mouse_down(
        point(px(40.0), px(400.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.image_lightbox.open.is_none())
            .unwrap(),
        "click beside zoomed image must close lightbox"
    );
}

#[gpui::test]
fn int14_s3_zoomed_lightbox_hides_only_owning_browser_pane_and_keeps_approvals_and_drag_strip(
    cx: &mut TestAppContext,
) {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::Focusable;
    use wings_shell::frame::TOP_DRAG_STRIP_HEIGHT;
    use wings_transcript::approval_state::{AlwaysConfirm, AlwaysFocus, ApprovalMenu};
    use wings_transcript::model::ApprovalCardModel;
    use wings_webview::{LoadRefused, NavState, RecordingWebView, WebViewBackend};

    use crate::inline_preview_glue::blocks_inline_preview;
    use crate::plugin_overlay;
    use crate::secondary_fallback::workspace_blocks_secondary;
    use crate::workspace_actions::browser_pane::{
        OpenLinkOutcome, open_link_with, view::workspace_blocks_browser_pane,
    };

    struct VisSpy(RecordingWebView, Rc<Cell<bool>>);
    impl WebViewBackend for VisSpy {
        fn load_url(&mut self, u: &str) -> Result<(), LoadRefused> {
            self.0.load_url(u)
        }
        fn load_file(&mut self, p: &str) -> Result<(), LoadRefused> {
            self.0.load_file(p)
        }
        fn load_html(&mut self, h: &str) {
            self.0.load_html(h);
        }
        fn set_inspectable(&mut self, on: bool) {
            self.0.set_inspectable(on);
        }
        fn go_back(&mut self) {
            self.0.go_back();
        }
        fn go_forward(&mut self) {
            self.0.go_forward();
        }
        fn reload(&mut self) {
            self.0.reload();
        }
        fn stop(&mut self) {
            self.0.stop();
        }
        fn nav_state(&self) -> NavState {
            self.0.nav_state()
        }
        fn file_pin(&self) -> Option<wings_webview::policy::FilePin> {
            self.0.file_pin()
        }
        fn partition(&self) -> String {
            self.0.partition()
        }
        fn evaluate_script(&mut self, s: &str, d: Box<dyn FnOnce(Result<String, String>)>) {
            self.0.evaluate_script(s, d);
        }
        fn set_visible(&mut self, v: bool) {
            self.1.set(v);
        }
    }

    let (w1, mut v1) = open_ws(cx);
    let (w2, mut v2) = open_ws(cx);
    v1.simulate_resize(size(px(1280.0), px(800.0)));
    v2.simulate_resize(size(px(1280.0), px(800.0)));
    let (vis1, vis2) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));

    let open_pane = |win: gpui::WindowHandle<crate::workspace::WingsWorkspace>,
                     vcx: &mut gpui::VisualTestContext,
                     vis: &Rc<Cell<bool>>| {
        let vis = Rc::clone(vis);
        win.update(vcx, |ws, _, cx| {
            let out = open_link_with(
                ws,
                "https://example.com/one",
                false,
                move |cfg, _, bhost| {
                    Ok((
                        Box::new(VisSpy(RecordingWebView::new(cfg, bhost), vis)),
                        None,
                    ))
                },
                |_| unreachable!("expected in-app open"),
                cx,
            );
            assert!(matches!(out, OpenLinkOutcome::OpenedInApp(_)), "{out:?}");
            ws.browser_pane.pinned = true;
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
    };
    open_pane(w1, &mut v1, &vis1);
    open_pane(w2, &mut v2, &vis2);
    assert!(vis1.get() && vis2.get(), "both browser panes start visible");

    // Focus BrowserPane URL bar and open an approval dropdown in w1 before opening the lightbox.
    let wide = make_gray1_png(1200, 400, 0x77);
    w1.update(&mut v1, |ws, w, cx| {
        let url_h = ws.browser_pane.url_input.focus_handle(cx);
        w.focus(&url_h, cx);
        ws.workspace.transcript.approval_ui.menu = Some(ApprovalMenu {
            card: "ap-s3".into(),
            selected: Some(0),
        });
        open_draft(ws, "wide-s3", "wide.png", png_img(wide), w, cx);
        zoom_by_button(ws, 1, cx);
        zoom_by_button(ws, 1, cx);
        assert!(
            ws.workspace.transcript.approval_ui.menu.is_none(),
            "opening lightbox must clear approval dropdown"
        );
        assert!(
            ws.focus.is_focused(w),
            "opening lightbox must pull focus off the Browser panel input"
        );
        assert!(workspace_blocks_browser_pane(ws));
        assert!(workspace_blocks_secondary(ws));
        assert!(blocks_inline_preview(ws));
        assert!(plugin_overlay::is_menu_open(ws));
    })
    .unwrap();
    v1.run_until_parked();
    v2.run_until_parked();

    assert!(
        !vis1.get(),
        "zoomed lightbox in w1 must hide w1 browser pane"
    );
    assert!(
        vis2.get(),
        "zoomed lightbox in w1 must not hide w2 browser pane"
    );
    assert!(
        !w2.read_with(&v2, |ws, _| workspace_blocks_browser_pane(ws))
            .unwrap()
    );

    // Backdrop spans the entire window including the top drag strip and zoomed-over right pane.
    let bd = v1
        .debug_bounds("portal-image-lightbox-backdrop")
        .expect("backdrop bounds");
    approx(f32::from(bd.origin.x), 0.0, "backdrop x");
    approx(f32::from(bd.origin.y), 0.0, "backdrop y");
    approx(f32::from(bd.size.width), 1280.0, "backdrop w");
    approx(f32::from(bd.size.height), 800.0, "backdrop h");
    let img = v1
        .debug_bounds("portal-image-lightbox-image")
        .expect("zoomed image bounds");
    assert!(
        f32::from(img.size.width) > 1280.0,
        "image spans past window width"
    );

    // Clicking inside the top drag strip (above the zoomed image) hits the backdrop and closes.
    assert!(f32::from(img.origin.y) > TOP_DRAG_STRIP_HEIGHT);
    v1.simulate_mouse_down(
        point(px(100.0), px(TOP_DRAG_STRIP_HEIGHT * 0.3)),
        MouseButton::Left,
        Modifiers::none(),
    );
    v1.run_until_parked();
    assert!(
        w1.read_with(&v1, |ws, _| ws.image_lightbox.open.is_none())
            .unwrap()
    );
    assert!(v1.debug_bounds("portal-image-lightbox-backdrop").is_none());
    assert!(
        vis1.get() && vis2.get(),
        "closing w1 lightbox restores w1 browser pane"
    );

    // While Always allow confirm dialog is open, lightbox stays refused/hidden beneath it.
    let tiny = make_gray1_png(32, 32, 0x55);
    w1.update(&mut v1, |ws, w, cx| {
        ws.workspace.transcript.approval_ui.confirm = Some(AlwaysConfirm {
            card: ApprovalCardModel::default(),
            focus: AlwaysFocus::new(cx),
        });
        open_draft(ws, "blocked-s3", "b.png", png_img(tiny), w, cx);
        assert!(
            ws.image_lightbox.open.is_none(),
            "lightbox must not open over Always allow confirm dialog"
        );
        assert!(workspace_blocks_browser_pane(ws));
        assert!(workspace_blocks_secondary(ws));
    })
    .unwrap();
}
