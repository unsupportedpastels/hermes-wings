//! Headless GPUI layout tests for fenced code-block scrolling and clamping.
//!
//! Hosted in `wings-app` because `wings-transcript` omits `gpui/test-support`.

use gpui::{
    Bounds, Context, InteractiveElement, IntoElement, ParentElement, Pixels, Point, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, TestAppContext, VisualTestContext, Window,
    div, point, px, size,
};
use wings_transcript::code_body_for_layout_test;
use wings_transcript::markdown::{parse_markdown, render_blocks};
use wings_transcript::model::{MessageRole, TranscriptMessage, TranscriptState};
use wings_transcript::view::render_transcript;
use wings_ui::Theme;

const CONTAINER_WIDTH_PX: f32 = 400.0;
const MAX_CLAMPED_WIDTH_PX: f32 = 400.5;
const MAX_COLLAPSED_HEIGHT_PX: f32 = 120.5;
const MIN_OVERFLOW_PX: f32 = 100.0;
const WINDOW_WIDTH_PX: f32 = 1200.0;
const WINDOW_HEIGHT_PX: f32 = 400.0;

struct BodyView {
    lang: Option<String>,
    code: String,
    collapsed: bool,
    theme: Theme,
    handle: ScrollHandle,
}

impl Render for BodyView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let body = code_body_for_layout_test(
            "cb",
            self.lang.as_deref(),
            &self.code,
            self.collapsed,
            &self.theme,
        )
        .track_scroll(&self.handle);
        let row = div()
            .flex()
            .items_start()
            .w_full()
            .min_w_0()
            .debug_selector(|| "test-code-row".to_owned())
            .child(body)
            .child(div().flex_none().w(px(26.0)).h(px(26.0)));
        let outer = div()
            .flex()
            .flex_col()
            .w(px(CONTAINER_WIDTH_PX))
            .min_w_0()
            .debug_selector(|| "test-code-outer".to_owned())
            .child(row);
        div().w_full().h_full().child(outer)
    }
}

struct BodyMetrics {
    max_offset: Point<Pixels>,
    handle_bounds: Bounds<Pixels>,
    outer: Bounds<Pixels>,
    row: Bounds<Pixels>,
    body: Bounds<Pixels>,
    content: Bounds<Pixels>,
    handle: ScrollHandle,
    vcx: VisualTestContext,
}

fn draw_frame(vcx: &mut VisualTestContext) {
    vcx.update(|w, app| {
        w.activate_window();
        w.refresh();
        w.draw(app).clear(app);
    });
}

fn measure_body(
    cx: &mut TestAppContext,
    lang: Option<&str>,
    code: &str,
    collapsed: bool,
    theme: Theme,
) -> BodyMetrics {
    let handle = ScrollHandle::new();
    let view_handle = handle.clone();
    let lang = lang.map(str::to_owned);
    let code = code.to_owned();
    let win = cx.open_window(size(px(WINDOW_WIDTH_PX), px(WINDOW_HEIGHT_PX)), |_, _| {
        BodyView {
            lang,
            code,
            collapsed,
            theme,
            handle: view_handle,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    draw_frame(&mut vcx);
    draw_frame(&mut vcx);
    let outer = vcx.debug_bounds("test-code-outer").expect("outer bounds");
    let row = vcx.debug_bounds("test-code-row").expect("row bounds");
    let body = vcx
        .debug_bounds("transcript-code-body")
        .expect("body bounds");
    let content = vcx
        .debug_bounds("transcript-code-content")
        .expect("content bounds");
    BodyMetrics {
        max_offset: handle.max_offset(),
        handle_bounds: handle.bounds(),
        outer,
        row,
        body,
        content,
        handle,
        vcx,
    }
}

fn assert_width_clamped(label: &str, width: Pixels) {
    assert!(
        width <= px(MAX_CLAMPED_WIDTH_PX),
        "{label} width {width:?} exceeded {MAX_CLAMPED_WIDTH_PX}px"
    );
}

#[gpui::test]
fn code_body_scroll_bounds_follow_content_width_and_collapse(cx: &mut TestAppContext) {
    wings_app::install_test_guards();
    let wide_unbroken = "x".repeat(200);
    let wide_spaced = "word ".repeat(40);
    let short_line = "x".repeat(20);
    let tall_narrow = (0..20)
        .map(|i| format!("let value_{i} = {i};"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut tall_wide_lines: Vec<String> =
        (0..19).map(|i| format!("let line_{i} = {i};")).collect();
    tall_wide_lines.push(wide_unbroken.clone());
    let tall_wide = tall_wide_lines.join("\n");

    for theme in [Theme::dark(), Theme::light()] {
        let mut wide = measure_body(cx, Some("rust"), &wide_unbroken, false, theme);
        assert!(
            wide.max_offset.x > px(MIN_OVERFLOW_PX),
            "expected wide line max_offset.x > {MIN_OVERFLOW_PX}px, got {:?}",
            wide.max_offset.x
        );
        assert_eq!(wide.max_offset.y, px(0.0));
        assert_width_clamped("wide outer", wide.outer.size.width);
        assert_width_clamped("wide row", wide.row.size.width);
        assert_width_clamped("wide body", wide.body.size.width);
        assert_width_clamped("wide handle", wide.handle_bounds.size.width);
        assert!(
            wide.content.size.width > wide.body.size.width + px(MIN_OVERFLOW_PX),
            "expected wide content {:?} > body {:?}",
            wide.content.size.width,
            wide.body.size.width
        );
        wide.handle.set_offset(point(px(-50.0), px(0.0)));
        draw_frame(&mut wide.vcx);
        assert_eq!(wide.handle.offset().x, px(-50.0));
        wide.handle.set_offset(point(px(-99_999.0), px(0.0)));
        draw_frame(&mut wide.vcx);
        assert_eq!(wide.handle.offset().x, -wide.max_offset.x);

        let spaced = measure_body(cx, Some("rust"), &wide_spaced, false, theme);
        assert!(
            spaced.max_offset.x > px(MIN_OVERFLOW_PX),
            "expected spaced wide line to stay unwrapped, got {:?}",
            spaced.max_offset.x
        );
        assert_eq!(spaced.max_offset.y, px(0.0));
        assert_width_clamped("spaced outer", spaced.outer.size.width);

        let short = measure_body(cx, Some("rust"), &short_line, false, theme);
        assert_eq!(short.max_offset.x, px(0.0));
        assert_eq!(short.max_offset.y, px(0.0));
        assert_width_clamped("short outer", short.outer.size.width);
        assert_width_clamped("short body", short.body.size.width);

        let collapsed_narrow = measure_body(cx, Some("rust"), &tall_narrow, true, theme);
        assert!(
            collapsed_narrow.max_offset.y > px(MIN_OVERFLOW_PX),
            "expected collapsed tall max_offset.y > {MIN_OVERFLOW_PX}px, got {:?}",
            collapsed_narrow.max_offset.y
        );
        assert_eq!(collapsed_narrow.max_offset.x, px(0.0));
        assert_width_clamped("collapsed narrow outer", collapsed_narrow.outer.size.width);
        assert!(collapsed_narrow.body.size.height <= px(MAX_COLLAPSED_HEIGHT_PX));

        let mut collapsed_wide = measure_body(cx, Some("rust"), &tall_wide, true, theme);
        assert!(
            collapsed_wide.max_offset.y > px(MIN_OVERFLOW_PX),
            "expected collapsed wide max_offset.y > {MIN_OVERFLOW_PX}px, got {:?}",
            collapsed_wide.max_offset.y
        );
        assert!(
            collapsed_wide.max_offset.x > px(MIN_OVERFLOW_PX),
            "expected collapsed wide max_offset.x > {MIN_OVERFLOW_PX}px, got {:?}",
            collapsed_wide.max_offset.x
        );
        assert_width_clamped("collapsed wide outer", collapsed_wide.outer.size.width);
        assert!(collapsed_wide.body.size.height <= px(MAX_COLLAPSED_HEIGHT_PX));
        collapsed_wide
            .handle
            .set_offset(point(px(-50.0), px(-40.0)));
        draw_frame(&mut collapsed_wide.vcx);
        assert_eq!(collapsed_wide.handle.offset(), point(px(-50.0), px(-40.0)));
    }
}

struct FullRenderView {
    markdown: String,
    via_transcript: bool,
}

impl Render for FullRenderView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::dark();
        let child = if self.via_transcript {
            let msg = TranscriptMessage {
                role: MessageRole::Assistant,
                id: "a1".into(),
                content: self.markdown.clone(),
                ..Default::default()
            };
            let state = TranscriptState {
                messages: vec![msg].into(),
                ..Default::default()
            };
            render_transcript(&state, &theme, |_, _, _| {})
        } else {
            let blocks = parse_markdown(&self.markdown);
            render_blocks(
                &blocks,
                "m1",
                &TranscriptState::default(),
                &theme,
                |_, _, _| {},
            )
        };
        let bounded = div()
            .flex()
            .w(px(CONTAINER_WIDTH_PX))
            .h(px(WINDOW_HEIGHT_PX))
            .debug_selector(|| "test-full-outer".to_owned())
            .child(child);
        div().w_full().h_full().child(bounded)
    }
}

fn measure_full(
    cx: &mut TestAppContext,
    code: &str,
    via_transcript: bool,
) -> (Bounds<Pixels>, Bounds<Pixels>, Bounds<Pixels>) {
    let markdown = format!("```rust\n{code}\n```");
    let win = cx.open_window(size(px(WINDOW_WIDTH_PX), px(WINDOW_HEIGHT_PX)), |_, _| {
        FullRenderView {
            markdown,
            via_transcript,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    draw_frame(&mut vcx);
    let card = vcx
        .debug_bounds("transcript-code-block")
        .expect("card bounds");
    let body = vcx
        .debug_bounds("transcript-code-body")
        .expect("body bounds");
    let content = vcx
        .debug_bounds("transcript-code-content")
        .expect("content bounds");
    (card, body, content)
}

#[gpui::test]
fn code_block_clamps_card_and_overflows_content_in_full_render(cx: &mut TestAppContext) {
    wings_app::install_test_guards();
    let wide = "x".repeat(200);
    let short = "x".repeat(20);
    let mut tall_wide_lines: Vec<String> = (0..19).map(|i| format!("let v{i} = {i};")).collect();
    tall_wide_lines.push(wide.clone());
    let tall_wide = tall_wide_lines.join("\n");

    for via_transcript in [false, true] {
        let (card, body, content) = measure_full(cx, &wide, via_transcript);
        assert_width_clamped("full wide card", card.size.width);
        assert_width_clamped("full wide body", body.size.width);
        assert!(
            content.size.width > body.size.width + px(MIN_OVERFLOW_PX),
            "via_transcript={via_transcript}: content {:?} did not overflow body {:?}",
            content.size.width,
            body.size.width
        );

        let (card, body, content) = measure_full(cx, &short, via_transcript);
        assert_width_clamped("full short card", card.size.width);
        assert!(
            content.size.width <= body.size.width,
            "via_transcript={via_transcript}: short content {:?} exceeded body {:?}",
            content.size.width,
            body.size.width
        );

        let (card, body, content) = measure_full(cx, &tall_wide, via_transcript);
        assert_width_clamped("full tall card", card.size.width);
        assert_width_clamped("full tall body", body.size.width);
        assert!(card.size.height <= px(MAX_COLLAPSED_HEIGHT_PX));
        assert!(body.size.height <= px(MAX_COLLAPSED_HEIGHT_PX));
        assert!(
            content.size.width > body.size.width + px(MIN_OVERFLOW_PX),
            "via_transcript={via_transcript}: tall wide content {:?} <= body {:?}",
            content.size.width,
            body.size.width
        );
        assert!(
            content.size.height > body.size.height + px(MIN_OVERFLOW_PX),
            "via_transcript={via_transcript}: tall content height {:?} <= body {:?}",
            content.size.height,
            body.size.height
        );
    }
}
