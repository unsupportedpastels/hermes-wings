//! Rendered Markdown preview: mode state, parsing, virtualization, links, and local/remote images.
//!
//! Matches `preview-file.tsx` and `preview-markdown-links.ts`:
//! - Markdown opens in `PREVIEW` (`Mode::Rendered`) with `PREVIEW` left of `SOURCE`.
//! - The mode choice lives only on the open [`Shown`] preview (not persisted across files), resets
//!   when another file is opened, and stays intact across background disk refreshes and edit runs.
//! - Normal files (`<= 256 KiB`) parse synchronously once per [`Doc::id`] so thread-local table
//!   alignments and written list numbers are preserved; larger files up to `8 MiB` parse off-thread.
//!   Files forced open with "Preview anyway", larger than `8 MiB`, or carrying a single line over
//!   `100 KB` stay in virtualized `SOURCE` mode so the window never freezes.
//! - Blocks render through `wings-transcript`'s existing renderer inside a virtualized `gpui::list`.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, InteractiveElement, IntoElement, ListAlignment, ListOffset, ListState,
    ParentElement, Styled, Window, div, list, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_transcript::file_markdown::{
    self, heading_slug, heading_slugs, is_file_href, is_http_url,
};
use wings_transcript::markdown::Block;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, TranscriptAction, TranscriptState,
};
use wings_ui::Theme;

use super::super::view::render_notice;
use super::super::{Cx, Ws, is_local, run_job, state};
use super::api::{self, Entry, LARGE_BYTES, Preview};
use super::doc::Doc;
use super::export::is_markdown;
use super::markdown_links::{
    decode_hash_fragment, is_local_safe, resolve_contained_path, rewrite_images,
    unwrap_preview_hash,
};
use super::preview::{Content, Shown};
use crate::workspace_actions::browser_pane;

mod copy;

/// Largest Markdown file parsed on the UI thread (matches `MAX_REPARSE_BYTES` in side tables).
const MAX_SYNC_PARSE_BYTES: usize = 256 * 1024;
/// Largest Markdown file rendered (`TEXT_PREVIEW_MAX_BYTES` in `preview-file.tsx`).
const MAX_RENDER_BYTES: usize = LARGE_BYTES as usize;
/// Longest single line accepted for rendered Markdown; longer lines stay in virtualized source.
const MAX_RENDER_LINE_BYTES: usize = 100_000;
/// Cap on total decoded image bytes held by one Markdown preview.
const MAX_PREVIEW_IMAGE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Rendered,
    Source,
}

enum Parsed {
    Pending,
    Ready {
        blocks: Arc<[Block]>,
        headings: Vec<(String, usize)>,
    },
}

struct Prepared {
    blocks: Arc<[Block]>,
    headings: Vec<(String, usize)>,
    image_targets: Vec<(String, String)>,
}

pub(super) struct Cached {
    doc_id: u64,
    parsed: Parsed,
    list: ListState,
    transcript: Rc<TranscriptState>,
    image_targets: Vec<(String, String)>,
    fetched_images: bool,
    last_theme: Option<Theme>,
}

#[cfg(test)]
impl Cached {
    pub(super) fn is_ready(&self) -> bool {
        matches!(self.parsed, Parsed::Ready { .. })
    }
    pub(super) fn scroll_top(&self) -> usize {
        self.list.logical_scroll_top().item_ix
    }
    pub(super) fn loaded_images(&self) -> usize {
        self.transcript.attachment_images.len()
    }
    pub(super) fn block_debug(&self) -> String {
        match &self.parsed {
            Parsed::Pending => String::new(),
            Parsed::Ready { blocks, .. } => format!("{blocks:?}"),
        }
    }
}

/// Whether `shown` may switch between `PREVIEW` and `SOURCE`.
pub(super) fn can_render(shown: &Shown) -> bool {
    if shown.edit.is_some() || shown.anyway || !is_markdown(&shown.entry.path) {
        return false;
    }
    matches!(
        &shown.content,
        Content::Text { doc, .. }
            if doc.text().len() <= MAX_RENDER_BYTES && doc.longest() <= MAX_RENDER_LINE_BYTES
    )
}

/// Switches a Markdown preview between `PREVIEW` and `SOURCE`.
pub(super) fn set_mode(ws: &mut Ws, mode: Mode, cx: &mut Cx<'_>) {
    let files = &mut state(ws).files;
    let Some(shown) = files.preview.as_mut() else {
        return;
    };
    if !can_render(shown) {
        return;
    }
    if shown.shows_rendered() {
        shown.pick = None;
    }
    shown.mode = Some(mode);
    match mode {
        Mode::Rendered => (shown.pick, shown.find) = (None, None),
        Mode::Source => {
            files.export = None;
            super::find::reveal(shown);
        }
    }
    sync(ws, None, cx);
    cx.notify();
}

/// Keeps the cached parsed Markdown and its relative images synchronized with the shown file.
pub(super) fn sync(ws: &mut Ws, theme: Option<Theme>, cx: &mut Cx<'_>) {
    let (file_path, doc, rendered) = {
        let Some(shown) = state(ws).files.preview.as_mut() else {
            return;
        };
        if !can_render(shown) {
            shown.markdown = None;
            return;
        }
        let Content::Text { doc, .. } = &shown.content else {
            shown.markdown = None;
            return;
        };
        (
            shown.entry.path.clone(),
            doc.clone(),
            shown.shows_rendered(),
        )
    };
    let root = state(ws).files.root.clone();
    let doc_id = doc.id();
    let needs_parse = state(ws)
        .files
        .preview
        .as_ref()
        .and_then(|s| s.markdown.as_ref())
        .is_none_or(|m| m.doc_id != doc_id);
    if needs_parse {
        if doc.text().len() <= MAX_SYNC_PARSE_BYTES {
            install_ready(ws, doc_id, prepare(doc.text(), &file_path, &root), theme);
        } else {
            if let Some(shown) = state(ws).files.preview.as_mut() {
                shown.markdown = Some(Cached {
                    doc_id,
                    parsed: Parsed::Pending,
                    list: ListState::new(0, ListAlignment::Top, px(240.0)),
                    transcript: Rc::new(TranscriptState::default()),
                    image_targets: Vec::new(),
                    fetched_images: false,
                    last_theme: theme,
                });
            }
            spawn_parse(file_path, root, doc, cx);
            return;
        }
    } else if let Some(shown) = state(ws).files.preview.as_mut()
        && let Some(md) = shown.markdown.as_mut()
    {
        if theme.is_some() && md.last_theme != theme {
            md.last_theme = theme;
            md.list.remeasure();
        }
        if let Parsed::Ready { headings, .. } = &md.parsed
            && let Some(frag) = shown.pending_fragment.take()
        {
            scroll_list_to_fragment(&md.list, headings, &frag);
        }
    }
    let should_fetch = rendered
        && state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|s| s.markdown.as_ref())
            .is_some_and(|m| matches!(m.parsed, Parsed::Ready { .. }) && !m.fetched_images);
    if should_fetch {
        fetch_images(ws, cx);
    }
}

fn install_ready(ws: &mut Ws, doc_id: u64, prep: Prepared, theme: Option<Theme>) {
    let Some(shown) = state(ws).files.preview.as_mut() else {
        return;
    };
    let list_state = ListState::new(prep.blocks.len(), ListAlignment::Top, px(240.0));
    if let Some(frag) = shown.pending_fragment.take() {
        scroll_list_to_fragment(&list_state, &prep.headings, &frag);
    }
    shown.markdown = Some(Cached {
        doc_id,
        parsed: Parsed::Ready {
            blocks: prep.blocks,
            headings: prep.headings,
        },
        list: list_state,
        transcript: Rc::new(TranscriptState::default()),
        fetched_images: prep.image_targets.is_empty(),
        image_targets: prep.image_targets,
        last_theme: theme,
    });
}

fn spawn_parse(file_path: String, root: String, doc: Doc, cx: &mut Cx<'_>) {
    let doc_id = doc.id();
    let parse_path = file_path.clone();
    let task = cx
        .background_executor()
        .spawn(async move { prepare(doc.text(), &parse_path, &root) });
    cx.spawn(async move |weak, cx| {
        let prep = task.await;
        let _ = weak.update(cx, |ws, cx| {
            let Some(shown) = state(ws)
                .files
                .preview
                .as_mut()
                .filter(|s| s.entry.path == file_path)
            else {
                return;
            };
            let Some(md) = shown.markdown.as_mut().filter(|m| m.doc_id == doc_id) else {
                return;
            };
            md.list.reset(prep.blocks.len());
            md.image_targets = prep.image_targets;
            md.fetched_images = md.image_targets.is_empty();
            if let Some(frag) = shown.pending_fragment.take() {
                scroll_list_to_fragment(&md.list, &prep.headings, &frag);
            }
            md.parsed = Parsed::Ready {
                blocks: prep.blocks,
                headings: prep.headings,
            };
            let unfetched = !md.fetched_images;
            if shown.shows_rendered() && unfetched {
                fetch_images(ws, cx);
            }
            cx.notify();
        });
    })
    .detach();
}

fn prepare(text: &str, file_path: &str, root: &str) -> Prepared {
    let mut blocks = file_markdown::parse(text);
    let image_targets = rewrite_images(&mut blocks, file_path, root);
    let headings = heading_slugs(&blocks);
    Prepared {
        blocks: blocks.into(),
        headings,
        image_targets,
    }
}

/// Renders the virtualized Markdown preview body.
pub(super) fn render(shown: &Shown, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let Some(md) = shown.markdown.as_ref() else {
        return render_notice(s::PREVIEW_LOADING, None, None, theme).into_any_element();
    };
    let Parsed::Ready { blocks, .. } = &md.parsed else {
        return render_notice(s::PREVIEW_LOADING, None, None, theme).into_any_element();
    };
    let blocks = Arc::clone(blocks);
    let count = blocks.len();
    let transcript = Rc::clone(&md.transcript);
    let theme = *theme;
    let weak = cx.weak_entity();
    let selected = shown.pick.is_some();
    let items = list(md.list.clone(), move |ix, _, _| {
        let weak = weak.clone();
        let body = file_markdown::render_block(
            &blocks,
            ix,
            "file-md",
            &transcript,
            &theme,
            move |action, window, cx| {
                let _ = weak.update(cx, |ws, cx| handle_action(ws, action, ix, window, cx));
            },
        );
        div()
            .debug_selector(move || format!("file-md-block-{ix}"))
            .w_full()
            .px(px(16.0))
            .when(ix == 0, |el| el.pt(px(12.0)))
            .when(ix + 1 == count, |el| el.pb(px(12.0)))
            .when(selected, |el| {
                let selection = theme.token_color(
                    "ui-selection-background",
                    wings_tokens::generated::colors::UI_SELECTION_BACKGROUND,
                );
                // Keep links and dim syntax colors legible against the selected text.
                el.text_bg(if theme.is_dark() {
                    selection.opacity(0.6)
                } else {
                    selection
                })
            })
            .child(div().w_full().max_w(px(768.0)).mx_auto().child(body))
            .into_any_element()
    })
    .size_full();
    div()
        .id("file-preview-markdown")
        .debug_selector(|| "file-preview-markdown".to_owned())
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(theme.stage())
        .when(selected, |el| {
            el.on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|ws, _, _, cx| {
                    if let Some(shown) = state(ws).files.preview.as_mut() {
                        shown.pick = None;
                        cx.notify();
                    }
                }),
            )
        })
        .child(items)
        .into_any_element()
}

fn handle_action(
    ws: &mut Ws,
    action: TranscriptAction,
    block_ix: usize,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    match action {
        TranscriptAction::OpenUrl(url) => handle_link(ws, &url, window, cx),
        TranscriptAction::OpenUrlExternal(url) if is_http_url(&url) => {
            browser_pane::open_external(ws, &url, cx);
        }
        TranscriptAction::CopyCode(code) => {
            ws.handle_transcript_action_in(TranscriptAction::CopyCode(code), window, cx);
        }
        TranscriptAction::ToggleCodeBlock(key) => {
            if let Some(md) = state(ws)
                .files
                .preview
                .as_mut()
                .and_then(|s| s.markdown.as_mut())
            {
                Rc::make_mut(&mut md.transcript).toggle_code_block(&key);
                md.list.remeasure_items(block_ix..block_ix + 1);
                cx.notify();
            }
        }
        _ => {}
    }
}

/// Routes a clicked link inside a Markdown preview without running programs or leaving `root`.
pub(super) fn handle_link(ws: &mut Ws, url: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let raw = url.trim();
    if raw.is_empty() {
        return;
    }
    if let Some(target) = unwrap_preview_hash(raw) {
        open_file_link(ws, &target, cx);
    } else if raw.starts_with('#') {
        jump_to_fragment(ws, raw, cx);
    } else if is_file_href(raw) {
        open_file_link(ws, raw, cx);
    } else if is_http_url(raw) {
        browser_pane::open_link(ws, raw, Some(window), cx);
    }
}

fn open_file_link(ws: &mut Ws, raw_target: &str, cx: &mut Cx<'_>) {
    let (file_path, root, local) = {
        let files = &state(ws).files;
        let Some(shown) = files.preview.as_ref() else {
            return;
        };
        (shown.entry.path.clone(), files.root.clone(), is_local(ws))
    };
    let Some((resolved, fragment)) = resolve_contained_path(&file_path, &root, raw_target) else {
        return;
    };
    if local && (!is_local_safe(&root, &resolved) || Path::new(&resolved).is_dir()) {
        return;
    }
    if resolved == file_path {
        if let Some(frag) = fragment.as_deref() {
            jump_to_fragment(ws, frag, cx);
        }
        return;
    }
    let name = resolved
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(&resolved)
        .to_owned();
    let entry = Entry {
        name,
        path: resolved,
        is_dir: false,
    };
    super::open_preview(ws, entry, cx);
    if let Some(frag) = fragment
        && let Some(shown) = state(ws).files.preview.as_mut()
    {
        shown.pending_fragment = Some(frag);
    }
}

fn jump_to_fragment(ws: &mut Ws, raw_fragment: &str, cx: &mut Cx<'_>) {
    let Some(md) = state(ws)
        .files
        .preview
        .as_mut()
        .and_then(|s| s.markdown.as_mut())
    else {
        return;
    };
    let Parsed::Ready { headings, .. } = &md.parsed else {
        return;
    };
    if scroll_list_to_fragment(&md.list, headings, raw_fragment) {
        cx.notify();
    }
}

fn scroll_list_to_fragment(
    list_state: &ListState,
    headings: &[(String, usize)],
    raw_fragment: &str,
) -> bool {
    let decoded = decode_hash_fragment(raw_fragment.trim_start_matches('#'));
    let slug = heading_slug(&decoded);
    if slug.is_empty() {
        return false;
    }
    let Some(&(_, item_ix)) = headings.iter().find(|(s, _)| s == &slug) else {
        return false;
    };
    list_state.scroll_to(ListOffset {
        item_ix,
        offset_in_item: px(0.0),
    });
    true
}

fn fetch_images(ws: &mut Ws, cx: &mut Cx<'_>) {
    let (path, doc_id, targets, root, local) = {
        let files = &state(ws).files;
        let Some(shown) = files.preview.as_ref() else {
            return;
        };
        let Some(md) = shown
            .markdown
            .as_ref()
            .filter(|m| !m.image_targets.is_empty())
        else {
            return;
        };
        (
            shown.entry.path.clone(),
            md.doc_id,
            md.image_targets.clone(),
            files.root.clone(),
            is_local(ws),
        )
    };
    let wanted = path.clone();
    let sent = run_job(
        ws,
        cx,
        move |target| {
            let mut out = Vec::new();
            let mut total = 0usize;
            for (key, resolved) in targets {
                if local && !is_local_safe(&root, &resolved) {
                    continue;
                }
                let Ok(Preview::Image { mime, bytes }) = api::read_image(target, &resolved, None)
                else {
                    continue;
                };
                let Some(format) = AttachmentImageFormat::from_mime(&mime) else {
                    continue;
                };
                if total.saturating_add(bytes.len()) > MAX_PREVIEW_IMAGE_BYTES {
                    continue;
                }
                total += bytes.len();
                out.push((
                    key,
                    AttachmentImage {
                        format,
                        bytes: bytes.into(),
                    },
                ));
            }
            out
        },
        move |ws, loaded, _| {
            if loaded.is_empty() {
                return;
            }
            let Some(md) = state(ws)
                .files
                .preview
                .as_mut()
                .filter(|s| s.entry.path == wanted)
                .and_then(|s| s.markdown.as_mut())
                .filter(|m| m.doc_id == doc_id)
            else {
                return;
            };
            let map = &mut Rc::make_mut(&mut md.transcript).attachment_images;
            for (key, image) in loaded {
                map.insert(key, image);
            }
            md.list.remeasure();
        },
    );
    if sent
        && let Some(md) = state(ws)
            .files
            .preview
            .as_mut()
            .filter(|s| s.entry.path == path)
            .and_then(|s| s.markdown.as_mut())
            .filter(|m| m.doc_id == doc_id)
    {
        md.fetched_images = true;
    }
}
