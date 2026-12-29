//! Inline GitHub PR & Linear issue links and 3-section deferred hover cards.
//!
//! Geometry, section order, and Portal tokens match `519585b`
//! `github-pr-link.{css,tsx}` and `linear-issue-link.{css,tsx}`.
//! Every hover card uses `wings_ui::hover_card` deferred helpers or
//! `z_order::deferred_layer` at `z_order::POPOVER` with `.occlude()` and zero
//! `.absolute()` calls in this module.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, ClickEvent, Deferred, Div, ElementId, Hsla, InteractiveElement, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::link_previews::{
    GitHubPrPreview, GitHubPrState, LinearIssueLabel, LinearIssuePreview, LinearIssueStateType,
    parse_github_pr_url, parse_linear_issue_url,
};
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::hover_card::{HOVER_CARD_PAD_X, HOVER_CARD_PAD_Y};
use wings_ui::icon::{dot, icon};

use crate::hover::{ChipBoundsMap, HoverSource, bind_hover, bind_hover_dismiss, chip_source_key};
use crate::link_card_parts::{
    CARD_BAND_MIN_HEIGHT_PX, build_card_excerpt, build_card_title, clamp_text,
    format_linear_fallback_ref, format_pr_fallback_ref, link_card_shell, parse_safe_hex_color,
    render_fallback_sections, state_pill, wrap_deferred_hover_card,
};
use crate::link_visibility::{LinkKind, chip_probe};
use crate::markdown_render::shared_link_click;
use crate::model::{ActionHandler, HoverAnchor, TranscriptAction};

/// Chooses `OpenUrlExternal` on `Cmd`/`Ctrl`+click (`is_macos` -> `platform`, else `control`).
pub(crate) fn link_action_for(url: String, ev: &ClickEvent, is_macos: bool) -> TranscriptAction {
    let m = ev.modifiers();
    if (is_macos && m.platform) || (!is_macos && m.control) {
        TranscriptAction::OpenUrlExternal(url)
    } else {
        TranscriptAction::OpenUrl(url)
    }
}

pub(crate) fn link_click_action(url: String, ev: &ClickEvent, cx: &App) -> TranscriptAction {
    link_action_for(url, ev, cx.platform_info().is_mac())
}

/// Maximum characters kept in a hover card excerpt before clamping with an ellipsis.
const EXCERPT_MAX_CHARS: usize = 180;
/// Maximum number of Linear label tags rendered in the card footer (`linear-issue-link.tsx:58`).
const MAX_LINEAR_LABELS: usize = 2;
/// Inline `<span>` content-box height for shortened single-line PR/Linear chips (`19px` in
/// `519585b` `transcript-{pr,linear}-hover-open.meta.json`), keeping the 6px hover gap
/// anchored to the chip glyph box instead of the `22.4px` paragraph line box.
pub(crate) const LINK_CHIP_LINE_HEIGHT_PX: f32 = 19.0;
/// Header workflow glyph box inside `.linear-issue-card-band` (`1rem`,
/// `28e866ada7` `linear-issue-link.css:150-155`).
pub(crate) const LINEAR_STATE_ICON_SIZE_PX: f32 = 16.0;
/// Footer row glyph box inside `.linear-issue-card-foot` (`0.875rem`,
/// `28e866ada7` `linear-issue-link.css:238-242`).
pub(crate) const LINEAR_PRIORITY_ICON_SIZE_PX: f32 = 14.0;
/// Gap between the priority glyph and label in `.linear-issue-card-priority` (`0.25rem`,
/// `28e866ada7` `linear-issue-link.css:244-250`).
pub(crate) const LINEAR_PRIORITY_GAP_PX: f32 = 4.0;

/// Maps `GitHubPrState` to its `@tabler/icons-react` glyph (`github-pr-link.tsx:54-59`).
pub(crate) const fn pr_state_icon(state: GitHubPrState) -> Icon {
    match state {
        GitHubPrState::Open => Icon::GitPullRequest,
        GitHubPrState::Draft => Icon::GitPullRequestDraft,
        GitHubPrState::Merged => Icon::GitMerge,
        GitHubPrState::Closed => Icon::GitPullRequestClosed,
    }
}

/// Maps `LinearIssueStateType` to its `@tabler/icons-react` glyph (`linear-issue-link.tsx:66-73`).
pub(crate) const fn linear_state_icon(state_type: LinearIssueStateType) -> Icon {
    match state_type {
        LinearIssueStateType::Backlog => Icon::CircleDashed,
        LinearIssueStateType::Started => Icon::Progress,
        LinearIssueStateType::Completed => Icon::CircleCheck,
        LinearIssueStateType::Unstarted => Icon::Circle,
        LinearIssueStateType::Canceled => Icon::CircleX,
        LinearIssueStateType::Triage => Icon::CircleDot,
    }
}

/// Maps Linear priority `1..=4` to its `@tabler/icons-react` glyph (`linear-issue-link.tsx:75-80`).
pub(crate) const fn linear_priority_icon(priority: u8) -> Option<Icon> {
    match priority {
        1 => Some(Icon::AlertSquareRounded),
        2 => Some(Icon::AntennaBars5),
        3 => Some(Icon::AntennaBars4),
        4 => Some(Icon::AntennaBars3),
        _ => None,
    }
}

pub(crate) fn build_linear_state_glyph(state_type: LinearIssueStateType, color: Hsla) -> Div {
    let glyph = linear_state_icon(state_type);
    div()
        .flex_none()
        .size(px(LINEAR_STATE_ICON_SIZE_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, LINEAR_STATE_ICON_SIZE_PX, color))
}

pub(crate) fn build_linear_priority_badge(priority: u8, label: SharedString, color: Hsla) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(LINEAR_PRIORITY_GAP_PX))
        .text_color(color)
        .when_some(linear_priority_icon(priority), |el, kind| {
            el.child(icon(kind, LINEAR_PRIORITY_ICON_SIZE_PX, color))
        })
        .child(label)
}

fn effective_pr_state(data: &GitHubPrPreview) -> GitHubPrState {
    if data.merged || data.state == GitHubPrState::Merged {
        GitHubPrState::Merged
    } else if data.draft || data.state == GitHubPrState::Draft {
        GitHubPrState::Draft
    } else {
        data.state
    }
}

fn pr_state_meta(state: GitHubPrState, theme: &Theme) -> (&'static str, Hsla) {
    match state {
        GitHubPrState::Open => (strings::GITHUB_PR_LINK_STATE_OPEN, theme.pr_open()),
        GitHubPrState::Merged => (strings::GITHUB_PR_LINK_STATE_MERGED, theme.pr_merged()),
        GitHubPrState::Closed => (strings::GITHUB_PR_LINK_STATE_CLOSED, theme.pr_closed()),
        GitHubPrState::Draft => (strings::GITHUB_PR_LINK_STATE_DRAFT, theme.pr_draft()),
    }
}

fn linear_state_meta(state_type: LinearIssueStateType, theme: &Theme) -> (&'static str, Hsla) {
    // linear-issue-link.css:335-343
    match state_type {
        LinearIssueStateType::Completed => (
            strings::LINEAR_ISSUE_LINK_STATE_COMPLETED,
            theme.pr_merged(),
        ),
        LinearIssueStateType::Started => (
            strings::LINEAR_ISSUE_LINK_STATE_STARTED,
            theme.status_warning(),
        ),
        LinearIssueStateType::Triage => (
            strings::LINEAR_ISSUE_LINK_STATE_TRIAGE,
            theme.status_working(),
        ),
        LinearIssueStateType::Canceled => {
            (strings::LINEAR_ISSUE_LINK_STATE_CANCELED, theme.pr_closed())
        }
        LinearIssueStateType::Unstarted => (
            strings::LINEAR_ISSUE_LINK_STATE_UNSTARTED,
            theme.text_secondary(),
        ),
        LinearIssueStateType::Backlog => (
            strings::LINEAR_ISSUE_LINK_STATE_BACKLOG,
            theme.text_tertiary(),
        ),
    }
}

fn linear_priority_text(data: &LinearIssuePreview) -> Option<SharedString> {
    if !data.priority_label.trim().is_empty() {
        return Some(SharedString::from(data.priority_label.trim().to_owned()));
    }
    let label = match data.priority {
        1 => strings::LINEAR_ISSUE_LINK_PRIORITY_URGENT,
        2 => strings::LINEAR_ISSUE_LINK_PRIORITY_HIGH,
        3 => strings::LINEAR_ISSUE_LINK_PRIORITY_MEDIUM,
        4 => strings::LINEAR_ISSUE_LINK_PRIORITY_LOW,
        _ => return None,
    };
    Some(SharedString::new_static(label))
}

/// Shared rendering context for inline GitHub PR and Linear issue link chips.
#[derive(Clone, Copy)]
pub(crate) struct ChipRenderCtx<'a> {
    pub(crate) theme: &'a Theme,
    pub(crate) handler: &'a ActionHandler,
    pub(crate) bounds_sink: Option<&'a ChipBoundsMap>,
}

impl<'a> ChipRenderCtx<'a> {
    pub(crate) const fn new(
        theme: &'a Theme,
        handler: &'a ActionHandler,
        bounds_sink: Option<&'a ChipBoundsMap>,
    ) -> Self {
        Self {
            theme,
            handler,
            bounds_sink,
        }
    }
}

fn finish_hover_card(
    id: &'static str,
    sections: (Div, Div, Option<Div>),
    anchor: HoverAnchor,
    enter: TranscriptAction,
    ctx: ChipRenderCtx<'_>,
) -> Deferred {
    let shell = link_card_shell(sections.0, sections.1, sections.2, ctx.theme)
        .id(id)
        .debug_selector(move || id.to_owned())
        .on_mouse_down_out(bind_hover_dismiss(ctx.bounds_sink, ctx.handler))
        .on_hover(bind_hover(
            HoverSource::Card(id),
            ctx.bounds_sink,
            ctx.handler,
            enter,
        ));
    wrap_deferred_hover_card(anchor, shell)
}

/// Renders an inline GitHub PR link (`PR #<n>` or custom label) with hover and click actions.
pub fn render_pr_chip(
    id: impl Into<ElementId>,
    number: u32,
    url: &str,
    custom_label: Option<&str>,
    preview: Option<&GitHubPrPreview>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let handler: ActionHandler = Rc::new(on_action);
    let ctx = ChipRenderCtx::new(theme, &handler, None);
    render_pr_chip_with_handler(id, number, url, custom_label, preview, ctx)
}

pub(crate) fn render_pr_chip_with_handler(
    id: impl Into<ElementId>,
    number: u32,
    url: &str,
    custom_label: Option<&str>,
    preview: Option<&GitHubPrPreview>,
    ctx: ChipRenderCtx<'_>,
) -> Stateful<Div> {
    let ChipRenderCtx {
        theme,
        handler,
        bounds_sink,
    } = ctx;
    let state_color = preview
        .map(|p| pr_state_meta(effective_pr_state(p), theme).1)
        .unwrap_or_else(|| theme.pr_draft());
    let state_icon = pr_state_icon(preview.map_or(GitHubPrState::Open, effective_pr_state));
    let trimmed_custom = custom_label.map(str::trim).filter(|s| !s.is_empty());
    let shortened = trimmed_custom.is_none();
    let label = trimmed_custom
        .map(str::to_owned)
        .unwrap_or_else(|| format!("PR #{number}"));
    let id = id.into();
    let cid = chip_source_key(&id);
    let canonical = parse_github_pr_url(url).map(|p| p.key());
    let click = shared_link_click(url, handler);
    let allow_hover = click.is_some() || canonical.is_some();
    let hover_bg = theme.control_hover();
    let track_sink = bounds_sink.filter(|s| s.tracks_bounds());

    // github-pr-link.css:50-85 & styles.css:922-986: unboxed inline prose `.ref` link
    // (`--dt-primary` / `primary()`, underline on hover, nowrap only for short `PR #N`).
    div()
        .id(id)
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_color(theme.primary())
        .when(shortened, |el| {
            el.whitespace_nowrap()
                .line_height(px(LINK_CHIP_LINE_HEIGHT_PX))
        })
        .debug_selector(|| "github-pr-chip".to_owned())
        .when(allow_hover, |el| {
            let src = HoverSource::chip(cid.clone(), url, canonical.as_deref());
            let act = TranscriptAction::HoverPr(url.to_owned());
            el.on_hover(bind_hover(src, bounds_sink, handler, act))
        })
        .when_some(click, |el, ck| {
            el.cursor_pointer()
                .hover(move |s| s.underline().bg(hover_bg))
                .on_click(move |ev, w, cx| ck(ev, w, cx))
        })
        .child(icon(state_icon, 13.0, state_color))
        .child(SharedString::from(label))
        .when_some(track_sink, |el, s| {
            let k = LinkKind::GitHubPr;
            el.child(chip_probe(cid, url.to_owned(), canonical, k, s))
        })
}

/// Renders an inline Linear issue link (state glyph + identifier) with hover and click actions.
pub fn render_linear_chip(
    id: impl Into<ElementId>,
    identifier: &str,
    url: &str,
    custom_label: Option<&str>,
    preview: Option<&LinearIssuePreview>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let handler: ActionHandler = Rc::new(on_action);
    let ctx = ChipRenderCtx::new(theme, &handler, None);
    render_linear_chip_with_handler(id, identifier, url, custom_label, preview, ctx)
}

pub(crate) fn render_linear_chip_with_handler(
    id: impl Into<ElementId>,
    identifier: &str,
    url: &str,
    custom_label: Option<&str>,
    preview: Option<&LinearIssuePreview>,
    ctx: ChipRenderCtx<'_>,
) -> Stateful<Div> {
    let ChipRenderCtx {
        theme,
        handler,
        bounds_sink,
    } = ctx;
    let state_color = preview
        .map(|p| linear_state_meta(p.state_type, theme).1)
        .unwrap_or_else(|| theme.text_tertiary());
    let state_icon =
        linear_state_icon(preview.map_or(LinearIssueStateType::Backlog, |p| p.state_type));
    let trimmed_custom = custom_label.map(str::trim).filter(|s| !s.is_empty());
    let shortened = trimmed_custom.is_none();
    let label = trimmed_custom.unwrap_or(identifier).to_owned();
    let id = id.into();
    let cid = chip_source_key(&id);
    let canonical = parse_linear_issue_url(url).map(|i| i.key());
    let click = shared_link_click(url, handler);
    let allow_hover = click.is_some() || canonical.is_some();
    let hover_bg = theme.control_hover();
    let track_sink = bounds_sink.filter(|s| s.tracks_bounds());

    // linear-issue-link.css:75-100 & styles.css:922-986: unboxed inline prose `.ref` link
    // (`--dt-primary` / `primary()`, underline on hover, nowrap only for short identifier).
    div()
        .id(id)
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_color(theme.primary())
        .when(shortened, |el| {
            el.whitespace_nowrap()
                .line_height(px(LINK_CHIP_LINE_HEIGHT_PX))
        })
        .debug_selector(|| "linear-issue-chip".to_owned())
        .when(allow_hover, |el| {
            let src = HoverSource::chip(cid.clone(), url, canonical.as_deref());
            let act = TranscriptAction::HoverLinear(url.to_owned());
            el.on_hover(bind_hover(src, bounds_sink, handler, act))
        })
        .when_some(click, |el, ck| {
            el.cursor_pointer()
                .hover(move |s| s.underline().bg(hover_bg))
                .on_click(move |ev, w, cx| ck(ev, w, cx))
        })
        .child(icon(state_icon, 13.0, state_color))
        .child(SharedString::from(label))
        .when_some(track_sink, |el, s| {
            let k = LinkKind::LinearIssue;
            el.child(chip_probe(cid, url.to_owned(), canonical, k, s))
        })
}

/// Renders the 3-section hairline-divided GitHub PR deferred hover card.
pub fn render_pr_hover_card(
    reference: &str,
    preview: Option<&GitHubPrPreview>,
    loading: bool,
    anchor: HoverAnchor,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: ActionHandler = Rc::new(on_action);
    let ctx = ChipRenderCtx::new(theme, &handler, None);
    render_pr_card_ctx(reference, preview, loading, anchor, ctx)
}

pub(crate) fn render_pr_card_ctx(
    reference: &str,
    preview: Option<&GitHubPrPreview>,
    loading: bool,
    anchor: HoverAnchor,
    ctx: ChipRenderCtx<'_>,
) -> Deferred {
    let sections = match preview {
        Some(data) => build_pr_sections(data, ctx.theme),
        None => render_fallback_sections(
            format_pr_fallback_ref(reference),
            "GitHub pull request",
            reference,
            loading,
            ctx.theme,
            ctx.handler,
        ),
    };
    let act = TranscriptAction::HoverPr(reference.to_owned());
    finish_hover_card("github-pr-hover-card", sections, anchor, act, ctx)
}

pub(crate) fn build_pr_sections(data: &GitHubPrPreview, theme: &Theme) -> (Div, Div, Option<Div>) {
    let state = effective_pr_state(data);
    let (state_label, state_color) = pr_state_meta(state, theme);
    let repo_label = format!("{}/{}", data.owner, data.repo);

    // github-pr-link.tsx:196-209 & .css:146-155: glyph, state pill, #number, right-aligned repo.
    let header = div()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(CARD_BAND_MIN_HEIGHT_PX))
        .px(px(HOVER_CARD_PAD_X))
        .py(px(HOVER_CARD_PAD_Y))
        .gap(px(8.0))
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .font_weight(Theme::weight_medium())
        .child(icon(pr_state_icon(state), 16.0, state_color))
        .child(state_pill(state_label, state_color))
        .child(
            div()
                .flex_none()
                .font_family(wings_ui::faces::signal())
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .text_color(theme.text_primary())
                .child(SharedString::from(format!("#{}", data.number))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(4.0))
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_tertiary())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(repo_label)),
                )
                .when(data.is_private, |el| {
                    el.child(icon(Icon::Lock, 12.0, theme.text_tertiary()))
                }),
        );

    let excerpt = (!data.body_excerpt.trim().is_empty())
        .then(|| clamp_text(&data.body_excerpt, EXCERPT_MAX_CHARS));
    let body = div()
        .flex()
        .flex_col()
        .min_w_0()
        .px(px(HOVER_CARD_PAD_X))
        .py(px(HOVER_CARD_PAD_Y))
        .gap(px(4.0))
        .child(build_card_title(&data.title, theme))
        .when_some(excerpt, |el, text| {
            el.child(build_card_excerpt(text, theme))
        });

    let has_branch = !data.head_ref.trim().is_empty() && !data.base_ref.trim().is_empty();
    let has_author = !data.author.trim().is_empty();
    let has_updated = !data.updated_at.trim().is_empty();
    let diff_stats = data.additions.zip(data.deletions);

    let footer = div()
        .flex()
        .flex_col()
        .min_w_0()
        .pt(px(8.0))
        .px(px(HOVER_CARD_PAD_X))
        .pb(px(HOVER_CARD_PAD_Y))
        .gap(px(4.0))
        .text_color(theme.text_tertiary())
        .when(has_branch, |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(px(6.0))
                    .font_family(wings_ui::faces::signal())
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .child(icon(Icon::GitBranch, 14.0, theme.text_tertiary()))
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink(1.0)
                            .truncate()
                            .text_color(theme.text_secondary())
                            .child(SharedString::from(data.head_ref.trim().to_owned())),
                    )
                    .child(div().flex_none().child("→"))
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.text_secondary())
                            .child(SharedString::from(data.base_ref.trim().to_owned())),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .min_w_0()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(has_author, |row| {
                            row.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.text_secondary())
                                    .child(SharedString::from(format!("@{}", data.author.trim()))),
                            )
                        })
                        .when(has_author && has_updated, |row| {
                            row.child(div().flex_none().child("·"))
                        })
                        .when(has_updated, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .child(SharedString::from(data.updated_at.trim().to_owned())),
                            )
                        }),
                )
                .when_some(diff_stats, |row, (add, del)| {
                    row.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .font_family(wings_ui::faces::signal())
                            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                            .child(
                                div()
                                    .text_color(theme.pr_open())
                                    .child(SharedString::from(format!("+{add}"))),
                            )
                            .child(
                                div()
                                    .text_color(theme.pr_closed())
                                    .child(SharedString::from(format!("−{del}"))),
                            ),
                    )
                }),
        );

    (header, body, Some(footer))
}

/// Renders the 3-section hairline-divided Linear issue deferred hover card.
pub fn render_linear_hover_card(
    reference: &str,
    preview: Option<&LinearIssuePreview>,
    loading: bool,
    anchor: HoverAnchor,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: ActionHandler = Rc::new(on_action);
    let ctx = ChipRenderCtx::new(theme, &handler, None);
    render_linear_card_ctx(reference, preview, loading, anchor, ctx)
}

pub(crate) fn render_linear_card_ctx(
    reference: &str,
    preview: Option<&LinearIssuePreview>,
    loading: bool,
    anchor: HoverAnchor,
    ctx: ChipRenderCtx<'_>,
) -> Deferred {
    let sections = match preview {
        Some(data) => build_linear_sections(data, ctx.theme),
        None => render_fallback_sections(
            format_linear_fallback_ref(reference),
            "Linear issue",
            reference,
            loading,
            ctx.theme,
            ctx.handler,
        ),
    };
    let act = TranscriptAction::HoverLinear(reference.to_owned());
    finish_hover_card("linear-issue-hover-card", sections, anchor, act, ctx)
}

pub(crate) fn build_linear_sections(
    data: &LinearIssuePreview,
    theme: &Theme,
) -> (Div, Div, Option<Div>) {
    let (fallback_state, state_color) = linear_state_meta(data.state_type, theme);
    let state_label = if data.state_name.trim().is_empty() {
        SharedString::new_static(fallback_state)
    } else {
        SharedString::from(data.state_name.trim().to_owned())
    };
    let context = [
        data.project_name.trim(),
        data.team_name.trim(),
        data.workspace.trim(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .map(str::to_owned);

    // linear-issue-link.tsx:215-227 & .css:156-165: glyph, state pill, identifier, context.
    let header = div()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(CARD_BAND_MIN_HEIGHT_PX))
        .px(px(HOVER_CARD_PAD_X))
        .py(px(HOVER_CARD_PAD_Y))
        .gap(px(8.0))
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .font_weight(Theme::weight_medium())
        .child(build_linear_state_glyph(data.state_type, state_color))
        .child(state_pill(state_label, state_color))
        .child(
            div()
                .flex_none()
                .font_family(wings_ui::faces::signal())
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .text_color(theme.text_primary())
                .child(SharedString::from(data.identifier.clone())),
        )
        .when_some(context, |row, ctx| {
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .font_weight(Theme::weight_regular())
                    .text_color(theme.text_tertiary())
                    .child(div().min_w_0().truncate().child(wings_ui::one_line(ctx))),
            )
        });

    let excerpt = (!data.description_excerpt.trim().is_empty())
        .then(|| clamp_text(&data.description_excerpt, EXCERPT_MAX_CHARS));
    let body = div()
        .flex()
        .flex_col()
        .min_w_0()
        .px(px(HOVER_CARD_PAD_X))
        .py(px(HOVER_CARD_PAD_Y))
        .gap(px(4.0))
        .child(build_card_title(&data.title, theme))
        .when_some(excerpt, |el, text| {
            el.child(build_card_excerpt(text, theme))
        });

    let priority = linear_priority_text(data);
    let labels: Vec<&LinearIssueLabel> = data
        .labels
        .iter()
        .filter(|l| !l.name.trim().is_empty())
        .take(MAX_LINEAR_LABELS)
        .collect();
    let has_priority_row = priority.is_some() || !labels.is_empty();
    let has_assignee = !data.assignee.trim().is_empty();
    let has_updated = !data.updated_at.trim().is_empty();
    let has_who_row = has_assignee || has_updated;

    let footer = (has_priority_row || has_who_row).then(|| {
        let mut foot = div()
            .flex()
            .flex_col()
            .min_w_0()
            .pt(px(8.0))
            .px(px(HOVER_CARD_PAD_X))
            .pb(px(HOVER_CARD_PAD_Y))
            .gap(px(4.0))
            .text_color(theme.text_tertiary());

        if has_priority_row {
            let priority_color = if data.priority == 1 {
                theme.status_working()
            } else {
                theme.text_secondary()
            };
            let mut row = div().flex().items_center().min_w_0().gap(px(6.0));
            if let Some(label) = priority {
                row = row.child(build_linear_priority_badge(
                    data.priority,
                    label,
                    priority_color,
                ));
            }
            if !labels.is_empty() {
                let mut tag_row = div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(px(4.0))
                    .overflow_hidden();
                for label in labels {
                    let dot_color = parse_safe_hex_color(label.color.trim());
                    tag_row = tag_row.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(6.0))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border_divider())
                            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                            .text_color(theme.text_secondary())
                            .when_some(dot_color, |pill, color| pill.child(dot(7.0, color)))
                            .child(SharedString::from(label.name.trim().to_owned())),
                    );
                }
                row = row.child(tag_row);
            }
            foot = foot.child(row);
        }

        if has_who_row {
            foot = foot.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(px(6.0))
                    .when(has_assignee, |row| {
                        row.child(icon(Icon::User, 14.0, theme.text_tertiary()))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.text_secondary())
                                    .child(SharedString::from(data.assignee.trim().to_owned())),
                            )
                    })
                    .when(has_assignee && has_updated, |row| {
                        row.child(div().flex_none().child("·"))
                    })
                    .when(has_updated, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .child(SharedString::from(data.updated_at.trim().to_owned())),
                        )
                    }),
            );
        }

        foot
    });

    (header, body, footer)
}

#[cfg(test)]
#[path = "link_click_tests.rs"]
mod click_tests;
#[cfg(test)]
#[path = "link_whole_tests.rs"]
mod whole_tests;
