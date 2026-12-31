//! Rich expanded tool-drawer payload rendering: command/exit header, ANSI-stripped
//! `stdout`/`stderr`, tinted `inline_diff`, `search_hits`, `clarify_qa`, deduplicated
//! `summary_lines`, and bounded raw `args_json`/`result_json` fallback
//! (`tool/fallback.tsx:860-1062`).

use gpui::{
    AnyElement, Div, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, StyledText, div, prelude::FluentBuilder,
    relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::{chat_px, px};

use super::ToolDrawerPrefs;
#[path = "tool_drawer_selection.rs"]
mod selection;
use crate::model::{ToolCallItem, ToolSearchHit};
pub(crate) use selection::visit_open_drawer;

/// Maximum height of a scrolling output block (`max-h-20`, `tool/fallback.tsx:131-132`).
pub(crate) const TOOL_OUTPUT_MAX_HEIGHT_PX: f32 = 80.0;
/// Padding of an output surface (`px-2 py-1.5`).
const SURFACE_PAD_X_PX: f32 = 8.0;
const SURFACE_PAD_Y_PX: f32 = 6.0;
/// Corner of the command bar and its exit chip (`rounded-[0.25rem]`).
const COMMAND_RADIUS_PX: f32 = 4.0;
/// Exit chip text (`0.6rem`).
const EXIT_FONT_SIZE_PX: f32 = 9.6;
/// Default inline paint cap per tool payload matching Hermes Desktop (`MAX_TOOL_RENDER_CHARS`).
pub(super) const MAX_RENDER_CHARS: usize = 20_000;
/// Paint cap once the reader asked for the whole output (`EXPANDED_TOOL_RENDER_CHARS`).
const MAX_EXPANDED_CHARS: usize = 512_000;
const MAX_RAW_JSON_BYTES: usize = 4_096;
const MAX_SNIPPET_BYTES: usize = 300;
const MAX_SEARCH_HITS: usize = 50;

pub(super) fn clamp_chars(s: &str, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s.to_owned();
    }
    match s.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &s[..end]),
        None => s.to_owned(),
    }
}

fn exceeds_chars(s: &str, max_chars: usize) -> bool {
    s.len() > max_chars && s.char_indices().nth(max_chars).is_some()
}

/// Strips ANSI CSI (`ESC [ ... final`) escape sequences while preserving all UTF-8 text.
pub(crate) fn strip_ansi_csi(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copy_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\x1b' && bytes.get(i + 1) == Some(&b'[') {
            out.push_str(&input[copy_start..i]);
            i += 2;
            while i < bytes.len() && matches!(bytes[i], 0x30..=0x3f) {
                i += 1;
            }
            while i < bytes.len() && matches!(bytes[i], 0x20..=0x2f) {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], 0x40..=0x7e) {
                i += 1;
            }
            copy_start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&input[copy_start..]);
    out
}

fn has_text(opt: &Option<String>) -> bool {
    opt.as_deref().is_some_and(|s| !s.trim().is_empty())
}

fn has_structured_output(item: &ToolCallItem) -> bool {
    has_text(&item.stdout)
        || has_text(&item.stderr)
        || has_text(&item.inline_diff)
        || item.search_hits.iter().any(|h| !hit_is_empty(h))
        || item
            .clarify_qa
            .iter()
            .any(|(q, a)| !q.trim().is_empty() || !a.trim().is_empty())
}

fn has_summary_text(item: &ToolCallItem) -> bool {
    item.summary_lines.iter().any(|l| !l.trim().is_empty())
}

fn has_command_meta(item: &ToolCallItem) -> bool {
    has_text(&item.command) || item.exit_code.is_some()
}

fn hit_is_empty(hit: &ToolSearchHit) -> bool {
    hit.title.trim().is_empty() && hit.url.trim().is_empty() && hit.snippet.trim().is_empty()
}

/// Returns `true` when `item` carries any renderable payload (excluding images and `local_device`).
pub(crate) fn has_drawer_content(item: &ToolCallItem) -> bool {
    has_command_meta(item)
        || has_structured_output(item)
        || has_summary_text(item)
        || has_text(&item.args_json)
        || has_text(&item.result_json)
}

/// Returns `true` when the expanded tool drawer should display `"Result unavailable"`.
pub(crate) fn should_show_result_unavailable(item: &ToolCallItem, has_cached_image: bool) -> bool {
    !has_drawer_content(item) && !has_cached_image && !item.image_loading
}

fn summary_duplicates_text(joined: &str, candidate: &str) -> bool {
    let j = joined.trim();
    let c = candidate.trim();
    if j.is_empty() || c.is_empty() {
        return false;
    }
    if j == c {
        return true;
    }
    let clean = strip_ansi_csi(c);
    let ct = clean.trim();
    if j == ct {
        return true;
    }
    j.strip_suffix('…')
        .map(str::trim_end)
        .is_some_and(|prefix| !prefix.is_empty() && ct.starts_with(prefix))
}

fn line_in_candidate(line: &str, candidate: &str) -> bool {
    let lt = line.trim();
    if lt.is_empty() || candidate.trim().is_empty() {
        return false;
    }
    if summary_duplicates_text(lt, candidate) {
        return true;
    }
    strip_ansi_csi(candidate)
        .trim()
        .lines()
        .any(|cl| cl.trim() == lt)
}

/// Returns the slice of `item.summary_lines` to render without duplicating `stdout`,
/// `stderr`, or `inline_diff`.
pub(crate) fn visible_summary_lines(item: &ToolCallItem) -> &[String] {
    if !has_summary_text(item) {
        return &[];
    }
    if !has_structured_output(item) {
        return &item.summary_lines;
    }
    let candidates = [&item.stdout, &item.stderr, &item.inline_diff];
    let matches_any = |text: &str| {
        candidates
            .into_iter()
            .flatten()
            .any(|cand| summary_duplicates_text(text, cand))
    };
    if matches_any(&item.summary_lines.join("\n")) {
        return &[];
    }
    if let Some((head, tail)) = item.summary_lines.split_first()
        && !tail.is_empty()
        && matches_any(&tail.join("\n"))
    {
        let head_dup = head.trim().is_empty()
            || candidates
                .into_iter()
                .flatten()
                .any(|cand| line_in_candidate(head, cand));
        return if head_dup {
            &[]
        } else {
            &item.summary_lines[..1]
        };
    }
    &item.summary_lines
}

/// The summary lines drawn under `prefs`.
fn shown_summary(item: &ToolCallItem, prefs: ToolDrawerPrefs) -> &[String] {
    if prefs.diff_alone(item) {
        &[]
    } else {
        visible_summary_lines(item)
    }
}

/// Returns `true` when `item.summary_lines` should be shown without duplicating `stdout`,
/// `stderr`, or `inline_diff`.
#[cfg(test)]
pub(crate) fn should_render_summary_lines(item: &ToolCallItem) -> bool {
    !visible_summary_lines(item).is_empty()
}

fn section_label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(chat_px(font_size::PORTAL_TYPE_KEYCAP_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_tertiary())
        .mb(px(2.0))
        .child(text.into())
}

/// Selects the badge tone for a tool-call `exit {code}` pill.
fn exit_code_ink(code: i64, theme: &Theme) -> Hsla {
    if code == 0 {
        theme.token_color("color-ds-success", colors::COLOR_DS_SUCCESS)
    } else {
        theme.token_color("color-ds-warning", colors::COLOR_DS_WARNING)
    }
}

/// Renders plain tool-drawer text as selectable when inside a transcript selection scope,
/// falling back to Find-only tracking otherwise (never duplicating Find blocks).
pub(super) fn tool_text(raw: impl Into<SharedString>) -> AnyElement {
    let raw = raw.into();
    crate::selection_text::selectable_or_find_styled(StyledText::new(raw.clone()), raw)
}

/// Renders styled tool-drawer text as selectable when inside a transcript selection scope,
/// falling back to Find-only tracking otherwise.
pub(super) fn tool_styled_text(text: StyledText, raw: SharedString) -> AnyElement {
    crate::selection_text::selectable_or_find_styled(text, raw)
}

/// The command a terminal call ran and how it ended (`TerminalTranscript`,
/// `tool/fallback.tsx:1053-1080`).
fn build_command_bar(item: &ToolCallItem, theme: &Theme) -> Div {
    let command = item.command.as_deref().map(str::trim);
    let dollar = theme.token_color("ui-accent-secondary", colors::UI_ACCENT_SECONDARY);
    let chip_bg = theme.token_color("ui-bg-tertiary", colors::UI_BG_TERTIARY);
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .w_full()
        .min_w_0()
        .px(px(SURFACE_PAD_X_PX))
        .py(px(SURFACE_PAD_Y_PX))
        .rounded(px(COMMAND_RADIUS_PX))
        .bg(theme.token_color("ui-bg-quinary", colors::UI_BG_QUINARY))
        .border_1()
        .border_color(theme.border_hairline())
        .debug_selector(|| "transcript-tool-command".to_owned())
        .when_some(command.filter(|s| !s.is_empty()), |row, cmd| {
            // Keep `$ ` non-selectable (`fallback.tsx:1062` `select-none`) so copying yields `cmd`.
            let raw = SharedString::from(cmd.to_owned());
            row.child(
                div()
                    .flex()
                    .items_start()
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_none().text_color(dollar).child("$ "))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(theme.text_secondary())
                            .child(tool_text(raw)),
                    ),
            )
        })
        .when(
            item.is_warning && item.exit_code.is_none_or(|code| code == 0),
            |row| {
                row.child(
                    div()
                        .flex_none()
                        .debug_selector(|| "transcript-tool-warning".to_owned())
                        .child(icon(Icon::Warning, 12.0, theme.status_warning())),
                )
            },
        )
        .when_some(item.exit_code, |row, code| {
            row.child(
                div()
                    .flex_none()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(COMMAND_RADIUS_PX))
                    .bg(chip_bg)
                    .text_size(px(EXIT_FONT_SIZE_PX))
                    .line_height(relative(1.625))
                    .text_color(exit_code_ink(code, theme))
                    .child(SharedString::from(format!("exit {code}"))),
            )
        })
}

/// Builds a bounded block-layout scrollable box for `stdout` and `stderr` (ANSI CSI stripped).
///
/// Intentionally omits `.flex()` / `.flex_col()` so `overflow_y_scroll()` does not collapse.
pub(crate) fn build_output_scroll_box(
    id: ElementId,
    stdout: Option<&str>,
    stderr: Option<&str>,
    max_bytes: usize,
    theme: &Theme,
) -> Stateful<Div> {
    let out_txt = stdout.filter(|s| !s.trim().is_empty());
    let err_txt = stderr.filter(|s| !s.trim().is_empty());
    let both = out_txt.is_some() && err_txt.is_some();
    let out_key = format!("out-{id:?}");
    let el = div()
        .id(id)
        .w_full()
        .min_w_0()
        .max_h(px(TOOL_OUTPUT_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .px(px(SURFACE_PAD_X_PX))
        .py(px(SURFACE_PAD_Y_PX))
        .debug_selector(|| "transcript-tool-output".to_owned())
        .when_some(out_txt, |box_el, raw| {
            let clean = clamp_chars(&strip_ansi_csi(raw), max_bytes);
            box_el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(both, |el| el.child(section_label("stdout", theme)))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_color(theme.text_secondary())
                            .child(tool_text(clean)),
                    ),
            )
        })
        .when_some(err_txt, |box_el, raw| {
            let clean = clamp_chars(&strip_ansi_csi(raw), max_bytes);
            box_el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(both, |el| el.mt(px(6.0)))
                    .child(section_label("stderr", theme))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_color(theme.text_tertiary())
                            .child(tool_text(clean)),
                    ),
            )
        });
    crate::find::marks::track_sub_scroll(&out_key, el)
}

fn hit_parts(hit: &ToolSearchHit) -> (&str, Option<&str>, &str) {
    let title = hit.title.trim();
    let url = hit.url.trim();
    let heading = if title.is_empty() { url } else { title };
    (
        heading,
        (!url.is_empty() && url != heading).then_some(url),
        hit.snippet.trim(),
    )
}

/// Both the Find index and collapsed drawer lookup need the same byte offsets.
/// In particular, a summary suppressed as a duplicate is not another match.
pub(crate) fn visit_drawer_search_text<'a>(
    item: &'a ToolCallItem,
    show_diff: bool,
    mut emit: impl FnMut(&'a str),
) {
    for text in [&item.command, &item.stdout, &item.stderr]
        .into_iter()
        .flatten()
    {
        emit(text);
    }
    if show_diff && let Some(diff) = &item.inline_diff {
        emit(diff);
    }
    for hit in item
        .search_hits
        .iter()
        .filter(|h| !hit_is_empty(h))
        .take(MAX_SEARCH_HITS)
    {
        let (heading, url, snippet) = hit_parts(hit);
        emit(heading);
        if let Some(url) = url {
            emit(url);
        }
        let end = snippet
            .char_indices()
            .nth(MAX_SNIPPET_BYTES)
            .map_or(snippet.len(), |(at, _)| at);
        emit(&snippet[..end]);
    }
    for (q, a) in &item.clarify_qa {
        emit(q);
        emit(a);
    }
    let prefs = ToolDrawerPrefs {
        hide_code_diffs: !show_diff,
        technical: false,
    };
    for line in shown_summary(item, prefs) {
        emit(line);
    }
}

fn build_search_hits(hits: &[ToolSearchHit], theme: &Theme) -> Div {
    let mut list = div()
        .w_full()
        .min_w_0()
        .debug_selector(|| "transcript-tool-search-hits".to_owned());
    for (rendered, hit) in hits.iter().filter(|h| !hit_is_empty(h)).enumerate() {
        if rendered >= MAX_SEARCH_HITS {
            list = list.child(
                div()
                    .mt(px(4.0))
                    .text_color(theme.text_tertiary())
                    .child("…"),
            );
            break;
        }
        let (heading, url, snippet) = hit_parts(hit);
        list = list.child(
            div()
                .w_full()
                .min_w_0()
                .when(rendered > 0, |el| {
                    el.mt(px(6.0))
                        .pt(px(6.0))
                        .border_t_1()
                        .border_color(theme.border_hairline())
                })
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .font_weight(Theme::weight_medium())
                        .text_color(theme.text_primary())
                        .child(tool_text(heading.to_owned())),
                )
                .when_some(url, |el, url| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(chat_px(font_size::PORTAL_TYPE_KEYCAP_SIZE))
                            .text_color(theme.text_tertiary())
                            .child(tool_text(url.to_owned())),
                    )
                })
                .when(!snippet.is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_color(theme.text_secondary())
                            .child(tool_text(clamp_chars(snippet, MAX_SNIPPET_BYTES))),
                    )
                }),
        );
    }
    list
}

fn build_clarify_qa(pairs: &[(String, String)], theme: &Theme) -> Div {
    let mut list = div()
        .w_full()
        .min_w_0()
        .debug_selector(|| "transcript-tool-clarify-qa".to_owned());
    let mut rendered = 0usize;
    for (q, a) in pairs {
        let qt = q.trim();
        let at = a.trim();
        if qt.is_empty() && at.is_empty() {
            continue;
        }
        let answer = if at.is_empty() { "—" } else { at };
        list = list.child(
            div()
                .w_full()
                .min_w_0()
                .when(rendered > 0, |el| el.mt(px(6.0)))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(theme.text_primary())
                        .child(tool_text(format!("Q: {qt}"))),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(theme.text_secondary())
                        .child(tool_text(format!("A: {answer}"))),
                ),
        );
        rendered += 1;
    }
    list
}

fn build_raw_json_box(
    id: ElementId,
    args_json: Option<&str>,
    result_json: Option<&str>,
    max_bytes: usize,
    theme: &Theme,
) -> Stateful<Div> {
    let args = args_json.filter(|s| !s.trim().is_empty());
    let res = result_json.filter(|s| !s.trim().is_empty());
    let both = args.is_some() && res.is_some();
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .max_h(px(TOOL_OUTPUT_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .px(px(SURFACE_PAD_X_PX))
        .py(px(SURFACE_PAD_Y_PX))
        .debug_selector(|| "transcript-tool-raw-json".to_owned())
        .when_some(args, |box_el, raw| {
            box_el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .child(section_label(strings::CONNECTORS_PAGE_ADD_ARGS, theme))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_color(theme.text_secondary())
                            .child(tool_text(clamp_chars(raw.trim(), max_bytes))),
                    ),
            )
        })
        .when_some(res, |box_el, raw| {
            box_el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(both, |el| el.mt(px(6.0)))
                    .child(section_label(strings::ASSISTANT_TOOL_RAW_RESPONSE, theme))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_color(theme.text_secondary())
                            .child(tool_text(clamp_chars(raw.trim(), max_bytes))),
                    ),
            )
        })
}

/// Builds the rich drawer sections with default display preferences.
#[cfg(test)]
pub(crate) fn build_rich_sections(
    item: &ToolCallItem,
    has_cached_image: bool,
    theme: &Theme,
) -> Vec<AnyElement> {
    build_rich_sections_with_prefs(item, has_cached_image, ToolDrawerPrefs::default(), theme)
}

/// Identifies one rendered drawer section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawerSection {
    Command,
    Output,
    Diff,
    SearchHits,
    ClarifyQa,
    Summary,
    RawJson,
}

/// Returns the ordered drawer sections shown for `item` (excluding the preview image).
///
/// A technical payload replaces the formatted output it duplicates
/// (`tool/fallback.tsx:974,1005-1016`); without a recorded result the output stays visible.
#[cfg(test)]
pub(crate) fn drawer_sections(
    item: &ToolCallItem,
    has_cached_image: bool,
    prefs: ToolDrawerPrefs,
) -> Vec<DrawerSection> {
    let has_result = prefs.visible_result_json(item).is_some();
    drawer_sections_with_result(item, has_cached_image, prefs, has_result)
}

fn drawer_sections_with_result(
    item: &ToolCallItem,
    has_cached_image: bool,
    prefs: ToolDrawerPrefs,
    has_result: bool,
) -> Vec<DrawerSection> {
    use DrawerSection as S;
    let has_args = has_text(&item.args_json) && !prefs.hides_edit(item);
    let has_raw = has_args || has_result;
    let payload = prefs.shows_payload(item) && has_raw;
    let detail = !(payload && has_result);
    let has_command = has_command_meta(item);
    let show_command =
        has_command || ((item.local_device || item.is_warning) && has_drawer_content(item));
    let candidates = [
        (
            S::Command,
            show_command && (detail || item.name != "terminal"),
        ),
        (
            S::Output,
            detail && (has_text(&item.stdout) || has_text(&item.stderr)),
        ),
        (
            S::Diff,
            !prefs.hide_code_diffs && has_text(&item.inline_diff),
        ),
        (
            S::SearchHits,
            item.search_hits.iter().any(|h| !hit_is_empty(h)),
        ),
        (
            S::ClarifyQa,
            item.clarify_qa
                .iter()
                .any(|(q, a)| !q.trim().is_empty() || !a.trim().is_empty()),
        ),
        (S::Summary, detail && !shown_summary(item, prefs).is_empty()),
    ];
    let mut sections: Vec<S> = candidates
        .into_iter()
        .filter_map(|(section, shown)| shown.then_some(section))
        .collect();
    // A command bar holding only a warning or device badge does not replace the payload.
    let has_above =
        has_cached_image || has_command || sections.iter().any(|section| *section != S::Command);
    if payload || (!has_above && has_raw) {
        sections.push(S::RawJson);
    }
    sections
}

/// Gives a plain section the inset the output surfaces have.
fn surface(section: Div) -> Div {
    section.px(px(SURFACE_PAD_X_PX)).py(px(SURFACE_PAD_Y_PX))
}

/// True when the diff is all the drawer holds, so its tints run flush to the card's edges.
pub(super) fn is_only_diff(
    item: &ToolCallItem,
    has_cached_image: bool,
    prefs: ToolDrawerPrefs,
) -> bool {
    let has_result = prefs.visible_result_json(item).is_some();
    let sections = drawer_sections_with_result(item, has_cached_image, prefs, has_result);
    sections == [DrawerSection::Diff]
}

/// Returns `true` when any inline-rendered text payload of `item` exceeds
/// [`MAX_RENDER_CHARS`] while `!item.full_output`, so the drawer offers "Show all".
pub(super) fn is_display_clamped(item: &ToolCallItem, prefs: ToolDrawerPrefs) -> bool {
    if item.full_output {
        return false;
    }
    let stream_over = |opt: Option<&str>| {
        opt.is_some_and(|raw| {
            raw.len() > MAX_RENDER_CHARS && exceeds_chars(&strip_ansi_csi(raw), MAX_RENDER_CHARS)
        })
    };
    if stream_over(item.stdout.as_deref()) || stream_over(item.stderr.as_deref()) {
        return true;
    }
    let mut sum_chars = 0usize;
    for line in shown_summary(item, prefs) {
        sum_chars = sum_chars.saturating_add(line.chars().count());
        if sum_chars > MAX_RENDER_CHARS {
            return true;
        }
    }
    if prefs.shows_payload(item) {
        if prefs
            .visible_result_json(item)
            .is_some_and(|raw| exceeds_chars(raw.trim(), MAX_RENDER_CHARS))
        {
            return true;
        }
        if !prefs.hides_edit(item)
            && item
                .args_json
                .as_deref()
                .is_some_and(|raw| exceeds_chars(raw.trim(), MAX_RENDER_CHARS))
        {
            return true;
        }
    }
    false
}

fn build_summary(lines: &[String], max_chars: usize) -> Div {
    let mut col = div().w_full().min_w_0();
    let mut remaining = max_chars;
    for line in lines {
        if remaining == 0 {
            break;
        }
        let clipped = clamp_chars(line, remaining);
        let used = line.chars().count();
        remaining = remaining.saturating_sub(used);
        col = col.child(div().w_full().min_w_0().child(tool_text(clipped)));
    }
    col
}

/// Builds the ordered rich drawer sections (excluding the leading cached preview image).
pub(crate) fn build_rich_sections_with_prefs(
    item: &ToolCallItem,
    has_cached_image: bool,
    prefs: ToolDrawerPrefs,
    theme: &Theme,
) -> Vec<AnyElement> {
    let id = |kind: &str| ElementId::Name(SharedString::from(format!("tool-{kind}-{}", item.id)));
    let result_json = prefs.visible_result_json(item);
    let cap = if item.full_output {
        MAX_EXPANDED_CHARS
    } else {
        MAX_RENDER_CHARS
    };
    drawer_sections_with_result(item, has_cached_image, prefs, result_json.is_some())
        .into_iter()
        .map(|section| match section {
            DrawerSection::Command => build_command_bar(item, theme).into_any_element(),
            DrawerSection::Output => build_output_scroll_box(
                id("out"),
                item.stdout.as_deref(),
                item.stderr.as_deref(),
                cap,
                theme,
            )
            .into_any_element(),
            DrawerSection::Diff => {
                super::diff::build_diff(id("diff"), item, theme).into_any_element()
            }
            DrawerSection::SearchHits => {
                surface(build_search_hits(&item.search_hits, theme)).into_any_element()
            }
            DrawerSection::ClarifyQa => {
                surface(build_clarify_qa(&item.clarify_qa, theme)).into_any_element()
            }
            DrawerSection::Summary => {
                surface(build_summary(shown_summary(item, prefs), cap)).into_any_element()
            }
            DrawerSection::RawJson => {
                let args = item
                    .args_json
                    .as_deref()
                    .filter(|_| !prefs.hides_edit(item));
                let max_chars = if prefs.shows_payload(item) {
                    cap
                } else {
                    MAX_RAW_JSON_BYTES
                };
                build_raw_json_box(id("raw"), args, result_json.as_deref(), max_chars, theme)
                    .into_any_element()
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "tool_drawer_rich_tests.rs"]
mod tests;
