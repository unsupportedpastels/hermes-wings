//! Header and body of the artifact in front.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder, uniform_list,
};
use wings_i18n::generated::strings as s;
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_tokens::generated::radius;
use wings_transcript::artifact::{Artifact, ArtifactKind};
use wings_transcript::file_colors::CodeColors;
use wings_transcript::{TranscriptSelection, selection_panel};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;

use super::super::panel_sel::{self, LazyLineColors};
use super::super::view::render_notice;
use super::super::{Cx, Ws};
use super::{copy, download, live_page, open_in_browser, set_source, shown, step};
use crate::inline_preview_glue::{blocks_inline_preview_cx, hosted_page};
use crate::workspace_actions::browser_pane::view as browser_view;

/// Sizes of `PreviewModeSwitcher` and `SourceView` (`preview-file.tsx`).
const HEADER_PX: f32 = 28.0;
const LABEL_PX: f32 = 10.0;
const ICON_PX: f32 = 12.0;
const SOURCE_PX: f32 = 11.2;
const SOURCE_LINE_PX: f32 = 20.0;
const NUMBER_WIDTH_PX: f32 = 36.0;

/// Cached source lines, widest line index, and lazy per-visible-line syntax tokens.
pub(super) struct SourceDoc {
    content: Arc<str>,
    lang: String,
    pub(super) lines: Vec<SharedString>,
    widest: Option<usize>,
    pub(super) colors: LazyLineColors,
}

/// The lines of the source on show, split once per version and colored lazily per visible line.
pub(super) type LineCache = RefCell<Option<Rc<SourceDoc>>>;

fn lang_for(artifact: &Artifact) -> &str {
    // `SOURCE_LANGUAGE_BY_KIND` in `preview-artifact.tsx`.
    match artifact.kind {
        ArtifactKind::Html => "html",
        ArtifactKind::Svg => "xml",
        ArtifactKind::Code => &artifact.language,
    }
}

pub(super) fn doc_of(cache: &LineCache, artifact: &Artifact, at: usize) -> Rc<SourceDoc> {
    let content = &artifact.versions[at];
    let lang = lang_for(artifact);
    let mut slot = cache.borrow_mut();
    if let Some(doc) = &*slot
        && &doc.content == content
        && doc.lang == lang
    {
        return Rc::clone(doc);
    }
    let lines: Vec<SharedString> = content
        .split('\n')
        .map(|l| SharedString::from(l.to_owned()))
        .collect();
    let widest = lines
        .iter()
        .enumerate()
        .max_by_key(|(_, l)| l.len())
        .map(|(i, _)| i);
    let doc = Rc::new(SourceDoc {
        content: content.clone(),
        lang: lang.to_owned(),
        lines,
        widest,
        colors: LazyLineColors::new(Some(lang)),
    });
    *slot = Some(Rc::clone(&doc));
    doc
}

fn mode_label(
    id: &'static str,
    label: &'static str,
    on: bool,
    theme: &Theme,
    cx: &Cx<'_>,
    run: impl Fn(&mut Ws, &mut Cx<'_>) + 'static,
) -> AnyElement {
    let (ink, weak) = (theme.text_primary(), cx.weak_entity());
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .text_size(px(LABEL_PX))
        .font_weight(FontWeight::BOLD)
        .text_color(if on { ink } else { theme.text_secondary() })
        .when(on, |el| {
            el.underline().text_decoration_color(ink.opacity(0.3))
        })
        .cursor_pointer()
        .hover(move |st| st.text_color(ink))
        .child(label)
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |ws, cx| run(ws, cx));
        })
        .into_any_element()
}

fn header_button(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    on: bool,
    theme: &Theme,
    cx: &Cx<'_>,
    run: impl Fn(&mut Ws, &mut Window, &mut Cx<'_>) + 'static,
) -> AnyElement {
    let (weak, tip) = (cx.weak_entity(), *theme);
    let (hover, ink) = (theme.control_hover(), theme.text_secondary());
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .flex()
        .items_center()
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(radius::RADIUS_MD))
        .child(icon(glyph, ICON_PX, ink))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            browser_view::tooltip(label, tip, cx)
        })
        .when(!on, |el| el.opacity(0.4))
        .when(on, |el| {
            el.cursor_pointer()
                .hover(move |st| st.bg(hover))
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |ws, cx| run(ws, window, cx));
                })
        })
        .into_any_element()
}

/// The version stepper of an artifact with more than one version.
fn stepper(at: usize, total: usize, theme: &Theme, cx: &Cx<'_>) -> Vec<AnyElement> {
    if total < 2 {
        return Vec::new();
    }
    let (current, count) = ((at + 1).to_string(), total.to_string());
    let label = text(
        "artifactPreview.versionOf",
        &[("current", current.as_str()), ("total", count.as_str())],
    );
    let mut out = vec![
        header_button(
            "artifact-older",
            Icon::ChevronLeft,
            s::ARTIFACT_PREVIEW_OLDER_VERSION,
            at > 0,
            theme,
            cx,
            move |ws, _, cx| step(ws, at.saturating_sub(1), cx),
        ),
        div()
            .debug_selector(|| "artifact-version".to_owned())
            .flex_none()
            .text_size(px(LABEL_PX))
            .font_weight(FontWeight::BOLD)
            .text_color(theme.text_secondary())
            .child(SharedString::from(label))
            .into_any_element(),
        header_button(
            "artifact-newer",
            Icon::ChevronRight,
            s::ARTIFACT_PREVIEW_NEWER_VERSION,
            at + 1 < total,
            theme,
            cx,
            move |ws, _, cx| step(ws, at + 1, cx),
        ),
    ];
    if at + 1 < total {
        let latest = s::ARTIFACT_PREVIEW_LATEST;
        out.push(mode_label(
            "artifact-latest",
            latest,
            false,
            theme,
            cx,
            move |ws, cx| step(ws, total - 1, cx),
        ));
    }
    out
}

fn render_source(
    doc: Rc<SourceDoc>,
    selection: &TranscriptSelection,
    scroll: &UniformListScrollHandle,
    theme: &Theme,
    cx: &Cx<'_>,
) -> AnyElement {
    let number_ink = theme.text_secondary().opacity(0.55);
    let code_ink = if doc.colors.is_colored() {
        CodeColors::ink(theme)
    } else {
        theme.text_primary()
    };
    let (count, widest, theme) = (doc.lines.len(), doc.widest, *theme);
    selection.set_scroll_handle(Some(scroll.0.borrow().base_handle.clone()));
    let row_sel = selection.clone();
    let list = uniform_list("artifact-source", count, move |range, _, _| {
        range
            .map(|at| {
                let line = &doc.lines[at];
                let spans = doc.colors.spans_for(at, line, &theme);
                let code = selection_panel::line(&row_sel, at, line.clone(), spans, &theme);
                div()
                    .h(px(SOURCE_LINE_PX))
                    .flex()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_none()
                            .w(px(NUMBER_WIDTH_PX))
                            .pr(px(8.0))
                            .text_right()
                            .text_color(number_ink)
                            .child((at + 1).to_string()),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("artifact-source-line-{at}"))
                            .pr(px(12.0))
                            .child(code),
                    )
            })
            .collect()
    })
    .track_scroll(scroll)
    .with_width_from_item(widest)
    .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
    .debug_selector(|| "artifact-source".to_owned())
    .size_full()
    .font_family(FONT_MONO)
    .font_weight(FontWeight::NORMAL)
    .text_size(px(SOURCE_PX))
    .line_height(px(SOURCE_LINE_PX))
    .text_color(code_ink);
    let handler = panel_sel::action_handler(cx.weak_entity(), super::selected_text);
    selection_panel::host(list, selection.clone(), theme, handler)
}

/// Builds the tab in front.
pub(crate) fn render(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let Some((tab, artifact, at)) = shown(ws) else {
        let body = Some(s::ARTIFACT_PREVIEW_MISSING_BODY.into());
        let notice = render_notice(s::ARTIFACT_PREVIEW_MISSING_TITLE, body, None, theme);
        return div().size_full().flex().flex_col().child(notice);
    };
    let artifacts = &ws.browser_pane.tools.artifacts;
    let runs = live_page::can_show(artifact.kind)
        && artifacts.failed.as_ref() != Some(&artifact.versions[at]);
    let live = runs && !tab.source;
    let modes = runs.then(|| {
        let page = mode_label(
            "artifact-rendered",
            s::PREVIEW_RENDERED_PREVIEW,
            live,
            theme,
            cx,
            |ws, cx| set_source(ws, false, cx),
        );
        let text = mode_label(
            "artifact-source-tab",
            s::PREVIEW_SOURCE,
            !live,
            theme,
            cx,
            |ws, cx| set_source(ws, true, cx),
        );
        [page, text]
    });
    let copy_icon = if artifacts.copied.is_some() {
        Icon::Check
    } else {
        Icon::Copy
    };
    let page = artifact.kind == ArtifactKind::Html;
    let trailing = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .children(stepper(at, artifact.versions.len(), theme, cx))
        .child(header_button(
            "artifact-copy",
            copy_icon,
            s::ARTIFACT_PREVIEW_COPY_CONTENT,
            true,
            theme,
            cx,
            |ws, _, cx| copy(ws, cx),
        ))
        .child(header_button(
            "artifact-download",
            Icon::Updates,
            s::ARTIFACT_PREVIEW_DOWNLOAD,
            true,
            theme,
            cx,
            download,
        ))
        .children(page.then(|| {
            header_button(
                "artifact-browser",
                Icon::ExternalLink,
                s::ARTIFACT_PREVIEW_OPEN_IN_BROWSER,
                true,
                theme,
                cx,
                |ws, _, cx| open_in_browser(ws, cx),
            )
        }));
    let head = div()
        .flex_none()
        .w_full()
        .h(px(HEADER_PX))
        .flex()
        .items_center()
        .justify_end()
        .gap(px(12.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(theme.border_hairline())
        .children(modes.into_iter().flatten())
        .child(trailing);
    let body = if live {
        // Child-window hosts sit above GPUI and step aside for overlays; macOS `NativeView` sits
        // beneath Metal at priority 0 so only secret prompts and device consent hide it.
        let blocked = if ws.inline_preview.has_native_view() {
            ws.live.secret_prompts.is_open() || crate::device_consent::is_shown(ws, cx)
        } else {
            blocks_inline_preview_cx(ws, cx)
        };
        let clear = !blocked && live_page::is_shown(ws);
        div()
            .debug_selector(|| "artifact-live".to_owned())
            .size_full()
            .children(clear.then(|| hosted_page(ws, cx)).flatten())
            .into_any_element()
    } else {
        let prev = artifacts.lines.borrow().clone();
        let doc = doc_of(&artifacts.lines, artifact, at);
        if prev.as_ref().is_some_and(|p| !Rc::ptr_eq(p, &doc)) {
            let _ = artifacts.selection.clear();
        }
        render_source(doc, &artifacts.selection, &artifacts.scroll, theme, cx)
    };
    let mut viewer = div()
        .debug_selector(|| "artifact-viewer".to_owned())
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(head)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(body),
        );
    if let Some(focus) = ws.browser_pane.tools.focus.as_ref() {
        viewer = viewer.track_focus(focus);
    }
    viewer
}
