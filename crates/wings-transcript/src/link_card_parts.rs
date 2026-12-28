//! Shared shell, state pill, fallback section, and deferred-anchor helpers for
//! [`crate::link_cards`], matching `519585b` `github-pr-link.css` / `linear-issue-link.css`.

use gpui::{
    Anchor, Deferred, Div, Hsla, InteractiveElement, ParentElement, Rgba, SharedString, Stateful,
    StatefulInteractiveElement, Styled, anchored, div, point, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::link_previews::{parse_github_pr_url, parse_linear_issue_url};
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::hover_card::{
    HOVER_CARD_PAD_X, HOVER_CARD_PAD_Y, HOVER_CARD_WIDTH, deferred_attached_hover_card,
    deferred_hover_card,
};
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;

use wings_ui::z_order;

use crate::hover::{HOVER_ANCHOR_GAP_PX, expand_anchor_bounds_for_gap};
use crate::model::{ActionHandler, HoverAnchor, TranscriptAction, on_click_action};

/// Viewport clamp margin for in-place anchored hover cards (`8px`).
const HOVER_VIEWPORT_MARGIN_PX: f32 = 8.0;
/// Header band minimum height (`2.75rem` / `44px`).
pub(crate) const CARD_BAND_MIN_HEIGHT_PX: f32 = 44.0;
/// Unitless line-height ratio (`1.45`) shared across hover-card sections
/// (`519585b` `github-pr-link.css:109`, `linear-issue-link.css:128`).
pub(crate) const HOVER_CARD_LINE_HEIGHT_RATIO: f32 = 1.45;
/// Maximum lines rendered for hover-card titles and excerpts (`-webkit-line-clamp: 2`).
pub(crate) const HOVER_CARD_TEXT_CLAMP_LINES: usize = 2;

pub(crate) fn clamp_text(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

pub(crate) fn state_pill(label: impl Into<SharedString>, ink: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(8.0))
        .py(px(1.0))
        .rounded_full()
        .bg(ink.opacity(0.16))
        .text_color(ink)
        .font_family(wings_ui::faces::signal())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .font_weight(Theme::weight_regular())
        .whitespace_nowrap()
        .child(label.into())
}

pub(crate) fn build_card_title(title: &str, theme: &Theme) -> Div {
    // github-pr-link.css:214-228 & linear-issue-link.css:206-220: 14px medium, 2-line clamp.
    div()
        .min_w_0()
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .line_clamp(HOVER_CARD_TEXT_CLAMP_LINES)
        .text_ellipsis()
        .child(SharedString::from(clamp_text(title, 120)))
}

pub(crate) fn build_card_excerpt(excerpt: String, theme: &Theme) -> Div {
    // github-pr-link.css:214-221, 230-233 & linear-issue-link.css:206-213, 222-225: 2-line clamp.
    div()
        .min_w_0()
        .text_color(theme.text_secondary())
        .line_clamp(HOVER_CARD_TEXT_CLAMP_LINES)
        .text_ellipsis()
        .child(SharedString::from(excerpt))
}

/// Parses a `#rgb` or `#rrggbb` Linear label color into an opaque [`Hsla`]
/// (`519585b` `linear-issue-link.tsx:60, 194-196`).
pub(crate) fn parse_safe_hex_color(raw: &str) -> Option<Hsla> {
    let hex = raw.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (r, g, b) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
            (r * 17, g * 17, b * 17)
        }
        6 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
        ),
        _ => return None,
    };
    let scale = f32::from(u8::MAX);
    Some(
        Rgba {
            r: f32::from(r) / scale,
            g: f32::from(g) / scale,
            b: f32::from(b) / scale,
            a: 1.0,
        }
        .into(),
    )
}

pub(crate) fn link_card_shell(header: Div, body: Div, footer: Option<Div>, theme: &Theme) -> Div {
    let divider = theme.border_divider();
    // github-pr-link.css:93-114 & :302-310 (`--portal-surface-elevated`, 10px radius, 20rem width).
    // Built directly (not wrapping `wings_ui::hover_card_shell`) so optional empty Linear footers
    // omit the trailing divider without double-padding or double-borders.
    div()
        .flex()
        .flex_col()
        .w(px(HOVER_CARD_WIDTH))
        .rounded(px(radius::PORTAL_SIDEBAR_POPOVER_RADIUS))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .overflow_hidden()
        .font_family(wings_ui::faces::body())
        // `28e866ada7` `portal-typography.css:2-18`: `createPortal(..., document.body)` omits
        // `.hermes-floating-surface`, so unweighted root/excerpt/footer inherit browser 400.
        .font_weight(Theme::weight_display())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(relative(HOVER_CARD_LINE_HEIGHT_RATIO))
        .text_color(theme.text_primary())
        .occlude()
        .child(header)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .border_t_1()
                .border_color(divider)
                .child(body),
        )
        .when_some(footer, |el, foot| {
            el.child(
                div()
                    .flex_none()
                    .min_w_0()
                    .border_t_1()
                    .border_color(divider)
                    .child(foot),
            )
        })
}

pub(crate) fn wrap_deferred_hover_card(anchor: HoverAnchor, surface: Stateful<Div>) -> Deferred {
    match anchor {
        HoverAnchor::Bounds(bounds) => deferred_attached_hover_card(
            expand_anchor_bounds_for_gap(bounds),
            Anchor::BottomLeft,
            Anchor::TopLeft,
            surface,
        ),
        HoverAnchor::Point(pos) => deferred_hover_card(Anchor::TopLeft, pos, surface),
        HoverAnchor::InPlace => z_order::deferred_layer(
            anchored()
                .anchor(Anchor::TopLeft)
                .offset(point(px(0.0), px(HOVER_ANCHOR_GAP_PX)))
                .snap_to_window_with_margin(px(HOVER_VIEWPORT_MARGIN_PX))
                .child(div().occlude().child(surface)),
            z_order::POPOVER,
        ),
    }
}

pub(crate) fn format_pr_fallback_ref(reference: &str) -> String {
    if let Some(parsed) = parse_github_pr_url(reference) {
        format!("{}/{} #{}", parsed.owner, parsed.repo, parsed.number)
    } else {
        reference.to_owned()
    }
}

pub(crate) fn format_linear_fallback_ref(reference: &str) -> String {
    if let Some(parsed) = parse_linear_issue_url(reference) {
        parsed.identifier
    } else {
        reference.to_owned()
    }
}

/// Returns `true` only for `http://` or `https://` URLs with a non-empty host,
/// no backslash in the authority, and no whitespace or control characters
/// (rejecting `javascript:`, `file:`, `data:`, etc.).
pub(crate) fn is_http_url(value: &str) -> bool {
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let rest = if value
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &value[8..]
    } else if value
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &value[7..]
    } else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || rest[authority_end..].starts_with('\\') {
        return false;
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(after) = host_port.strip_prefix('[') {
        after
            .strip_suffix(']')
            .or_else(|| after.split_once("]:").map(|(h, _)| h))
            .unwrap_or("")
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    !host.is_empty()
}

pub(crate) fn render_fallback_sections(
    header_label: String,
    kind_label: &'static str,
    reference: &str,
    loading: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> (Div, Div, Option<Div>) {
    let pill = if loading {
        strings::COMMON_LOADING
    } else {
        strings::CONNECTORS_DISABLED
    };
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .min_h(px(CARD_BAND_MIN_HEIGHT_PX))
        .px(px(HOVER_CARD_PAD_X))
        .py(px(HOVER_CARD_PAD_Y))
        .gap(px(8.0))
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .truncate()
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_secondary())
                .child(SharedString::from(header_label)),
        )
        .child(badge(pill, BadgeTone::Neutral, BadgeStyle::Pill, theme));

    let body = if loading {
        div()
            .flex()
            .items_center()
            .px(px(HOVER_CARD_PAD_X))
            .py(px(HOVER_CARD_PAD_Y))
            .gap(px(8.0))
            .text_color(theme.text_secondary())
            .child(spinner(14.0, theme.text_secondary()))
            .child(strings::COMMON_LOADING)
    } else {
        div()
            .flex()
            .items_center()
            .px(px(HOVER_CARD_PAD_X))
            .py(px(HOVER_CARD_PAD_Y))
            .gap(px(8.0))
            .text_color(theme.text_secondary())
            .child(icon(Icon::Info, 14.0, theme.text_tertiary()))
            .child(strings::COMPOSER_PREVIEW_UNAVAILABLE)
    };

    let footer = div()
        .flex()
        .items_center()
        .justify_between()
        .pt(px(8.0))
        .px(px(HOVER_CARD_PAD_X))
        .pb(px(HOVER_CARD_PAD_Y))
        .gap(px(8.0))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_tertiary())
        .child(kind_label)
        .when(!loading && is_http_url(reference), |el| {
            let open_url = reference.to_owned();
            let hover_bg = theme.control_hover();
            el.child(
                div()
                    .id(SharedString::from(format!("hover-open-{kind_label}")))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_color(theme.text_brand())
                    .cursor_pointer()
                    .hover(move |s| s.underline().bg(hover_bg))
                    .on_click(on_click_action(
                        handler,
                        TranscriptAction::OpenUrlExternal(open_url),
                    ))
                    .child(strings::ARTIFACT_PREVIEW_OPEN_IN_BROWSER)
                    .child(icon(Icon::ExternalLink, 11.0, theme.text_brand())),
            )
        });

    (header, body, Some(footer))
}

/// Formats a strict RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS(.frac)?(Z|±HH:MM)`)
/// as a short English relative time matching `28e866ada7`
/// `apps/desktop/src/lib/time.ts`
/// (`Intl.RelativeTimeFormat('en', { numeric: 'auto', style: 'short' })`).
///
/// Returns `None` for unparseable inputs or already-formatted labels (such as
/// `"3 hr. ago"`), making repeated normalization idempotent.
pub fn format_short_relative_time(iso: &str, now_epoch_s: i64) -> Option<String> {
    const SECOND_MS: u128 = 1_000;
    const MINUTE_MS: u128 = 60_000;
    const HOUR_MS: u128 = 3_600_000;
    const DAY_MS: u128 = 86_400_000;

    let target_ms = parse_rfc3339_ms(iso)?;
    let diff_ms = target_ms - i128::from(now_epoch_s) * 1_000;
    let past = diff_ms < 0;
    let abs_ms = diff_ms.unsigned_abs();

    let (count, unit) = if abs_ms < MINUTE_MS {
        ((abs_ms + SECOND_MS / 2) / SECOND_MS, "sec.")
    } else if abs_ms < HOUR_MS {
        ((abs_ms + MINUTE_MS / 2) / MINUTE_MS, "min.")
    } else if abs_ms < DAY_MS {
        ((abs_ms + HOUR_MS / 2) / HOUR_MS, "hr.")
    } else {
        let days = (abs_ms + DAY_MS / 2) / DAY_MS;
        if days == 1 {
            return Some(if past { "yesterday" } else { "tomorrow" }.to_owned());
        }
        let n = format_grouped_u128(days);
        return Some(if past {
            format!("{n} days ago")
        } else {
            format!("in {n} days")
        });
    };

    if count == 0 {
        return Some(strings::SIDEBAR_ROW_AGE_NOW.to_owned());
    }
    Some(if past {
        format!("{count} {unit} ago")
    } else {
        format!("in {count} {unit}")
    })
}

fn parse_rfc3339_ms(iso: &str) -> Option<i128> {
    let b = iso.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year = i64::from(parse_ascii_digits(&b[0..4])?);
    let month = parse_ascii_digits(&b[5..7])?;
    let day = parse_ascii_digits(&b[8..10])?;
    let hour = parse_ascii_digits(&b[11..13])?;
    let minute = parse_ascii_digits(&b[14..16])?;
    let second = parse_ascii_digits(&b[17..19])?;
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut rest = &b[19..];
    let mut millis = 0i128;
    if let Some(after_dot) = rest.strip_prefix(b".") {
        let frac_len = after_dot.iter().take_while(|c| c.is_ascii_digit()).count();
        if frac_len == 0 {
            return None;
        }
        for (idx, scale) in [100i128, 10, 1].into_iter().enumerate() {
            if let Some(&digit) = after_dot[..frac_len].get(idx) {
                millis += i128::from(digit - b'0') * scale;
            }
        }
        rest = &after_dot[frac_len..];
    }
    let offset_s = match rest {
        [b'Z' | b'z'] => 0i64,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let oh = parse_ascii_digits(&[*h1, *h2])?;
            let om = parse_ascii_digits(&[*m1, *m2])?;
            if oh > 23 || om > 59 {
                return None;
            }
            let mag = i64::from(oh) * 3_600 + i64::from(om) * 60;
            if *sign == b'-' { -mag } else { mag }
        }
        _ => return None,
    };
    let epoch_s = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3_600
        + i64::from(minute) * 60
        + i64::from(second)
        - offset_s;
    Some(i128::from(epoch_s) * 1_000 + millis)
}

fn parse_ascii_digits(bytes: &[u8]) -> Option<u32> {
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10 + u32::from(b - b'0');
    }
    Some(val)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's proleptic Gregorian `days_from_civil` (1970-01-01 -> 0).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn format_grouped_u128(n: u128) -> String {
    let digits = n.to_string();
    if digits.len() <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(digits.len() + (digits.len() - 1) / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui::{Div, FontWeight, IntoElement, Rgba, Styled, TextOverflow, div, px, relative};
    use wings_protocol::link_previews::{
        GitHubPrPreview, GitHubPrState, LinearIssueLabel, LinearIssuePreview, LinearIssueStateType,
    };
    use wings_tokens::generated::{font_size, radius};
    use wings_ui::Theme;
    use wings_ui::hover_card::{HOVER_CARD_PAD_X, HOVER_CARD_PAD_Y, HOVER_CARD_WIDTH};
    use wings_ui::theme::FONT_BODY;

    use super::{
        CARD_BAND_MIN_HEIGHT_PX, HOVER_CARD_LINE_HEIGHT_RATIO, HOVER_CARD_TEXT_CLAMP_LINES,
        build_card_excerpt, build_card_title, link_card_shell, parse_safe_hex_color, state_pill,
    };
    use crate::link_cards::{
        LINK_CHIP_LINE_HEIGHT_PX, build_linear_sections, build_pr_sections, render_linear_chip,
        render_pr_chip,
    };

    #[test]
    fn hover_card_shell_sections_and_chip_anchors_match_portal_spec() {
        assert_eq!(HOVER_CARD_WIDTH, 320.0);
        assert_eq!(HOVER_CARD_PAD_X, 14.0);
        assert_eq!(HOVER_CARD_PAD_Y, 10.0);
        assert_eq!(CARD_BAND_MIN_HEIGHT_PX, 44.0);
        assert_eq!(HOVER_CARD_LINE_HEIGHT_RATIO, 1.45);
        assert_eq!(HOVER_CARD_TEXT_CLAMP_LINES, 2);
        assert_eq!(LINK_CHIP_LINE_HEIGHT_PX, 19.0);

        let pr = GitHubPrPreview {
            owner: "acme".into(),
            repo: "widget".into(),
            number: 42,
            state: GitHubPrState::Merged,
            title: "Ship fix".into(),
            draft: false,
            merged: true,
            body_excerpt: "Body".into(),
            head_ref: "feat".into(),
            base_ref: "main".into(),
            author: "alex".into(),
            updated_at: "1h ago".into(),
            additions: Some(10),
            deletions: Some(2),
            changed_files: Some(1),
            is_private: false,
            url: "https://github.com/acme/widget/pull/42".into(),
        };
        let lin = LinearIssuePreview {
            workspace: "acme".into(),
            identifier: "ENG-1".into(),
            title: "Issue".into(),
            description_excerpt: "Desc".into(),
            state_name: "In Progress".into(),
            state_type: LinearIssueStateType::Started,
            state_color: String::new(),
            priority: 2,
            priority_label: "High".into(),
            assignee: "sam".into(),
            team_key: "ENG".into(),
            team_name: "Eng".into(),
            project_name: "Core".into(),
            labels: vec![LinearIssueLabel {
                name: "ui".into(),
                color: "#5e6ad2".into(),
            }],
            updated_at: "2h ago".into(),
            url: "https://linear.app/acme/issue/ENG-1".into(),
        };

        assert_eq!(Theme::weight_display(), FontWeight::NORMAL);
        let fw = |el: &mut Div| el.style().text.font_weight;
        let ui_sz = Some(px(font_size::PORTAL_TYPE_UI_SIZE).into());
        let meta_sz = Some(px(font_size::PORTAL_TYPE_META_SIZE).into());
        let rad = Some(px(radius::PORTAL_SIDEBAR_POPOVER_RADIUS).into());
        let (w400, w500) = (Some(Theme::weight_display()), Some(Theme::weight_regular()));
        let w600 = Some(Theme::weight_medium());
        for theme in [Theme::dark(), Theme::light()] {
            let (mut pr_h, mut pr_b, mut pr_f) = build_pr_sections(&pr, &theme);
            assert_eq!((fw(&mut pr_h), pr_h.style().text.font_size), (w600, ui_sz));
            assert_eq!((fw(&mut pr_b), pr_f.as_mut().map(fw)), (None, Some(None)));
            let mut shell = link_card_shell(pr_h, pr_b, pr_f, &theme);
            let ss = shell.style();
            assert_eq!(ss.size.width, Some(px(320.0).into()));
            assert_eq!(ss.corner_radii.top_left, rad);
            assert_eq!(ss.background, Some(theme.elevated().into()));
            assert_eq!(ss.border_color, Some(theme.border_floating()));
            assert_eq!(ss.text.font_family, Some(FONT_BODY.into()));
            assert_eq!((ss.text.font_weight, ss.text.font_size), (w400, meta_sz));
            assert_eq!(ss.text.line_height, Some(relative(1.45)));
            let _ = shell.into_any_element();

            let (mut lin_h, mut lin_b, mut lin_f) = build_linear_sections(&lin, &theme);
            assert_eq!(fw(&mut lin_h), w600);
            assert_eq!((fw(&mut lin_b), lin_f.as_mut().map(fw)), (None, Some(None)));
            let _ = link_card_shell(lin_h, div(), None, &theme).into_any_element();

            let mut pill = state_pill("In Progress", theme.status_warning());
            assert_eq!(fw(&mut pill), w500);
            let _ = pill.into_any_element();
        }

        let theme = Theme::dark();
        let mut title = build_card_title("Title", &theme);
        assert_eq!(title.style().text.line_clamp, Some(2));
        assert_eq!(fw(&mut title), w600);
        assert!(matches!(
            title.style().text.text_overflow,
            Some(TextOverflow::Truncate(_))
        ));
        let _ = title.into_any_element();

        let mut excerpt = build_card_excerpt("Excerpt".into(), &theme);
        assert_eq!(excerpt.style().text.line_clamp, Some(2));
        assert_eq!(fw(&mut excerpt), None);
        assert!(matches!(
            excerpt.style().text.text_overflow,
            Some(TextOverflow::Truncate(_))
        ));
        let _ = excerpt.into_any_element();

        let mut short_pr = render_pr_chip(
            "pr-s",
            1,
            "https://github.com/acme/widget/pull/1",
            None,
            None,
            &theme,
            |_, _, _| {},
        );
        assert_eq!(short_pr.style().text.line_height, Some(px(19.0).into()));
        let _ = short_pr.into_any_element();

        let mut custom_lin = render_linear_chip(
            "lin-c",
            "ENG-1",
            "https://linear.app/acme/issue/ENG-1",
            Some("custom label"),
            None,
            &theme,
            |_, _, _| {},
        );
        assert_eq!(custom_lin.style().text.line_height, None);
        let _ = custom_lin.into_any_element();

        let c6 = Rgba::from(parse_safe_hex_color("#5e6ad2").expect("6-digit hex"));
        assert!((c6.r - 94.0 / 255.0).abs() < 0.01);
        let c3 = Rgba::from(parse_safe_hex_color("#f0a").expect("3-digit hex"));
        assert!((c3.r - 1.0).abs() < 0.01 && c3.g.abs() < 0.01);
        assert!(parse_safe_hex_color("5e6ad2").is_none());
        assert!(parse_safe_hex_color("#12345").is_none());
        assert!(parse_safe_hex_color("#gggggg").is_none());
    }

    #[test]
    fn is_http_url_rejects_empty_hosts_and_backslash_authorities() {
        use super::is_http_url;

        for valid in [
            "http://example.com",
            "https://example.com:8443/a\\b?x=1#y",
            "https://[::1]/path",
            "https://[::1]:8080/path",
            "https://user:pass@example.com/ok",
            "http://é/path",
        ] {
            assert!(is_http_url(valid), "expected valid: {valid}");
        }
        for invalid in [
            "https://\\",
            "https://\\example.com",
            "https://evil.com\\@good.com",
            "https://@",
            "https://user@",
            "https://user:pass@",
            "https://:80",
            "https://[]",
            "https://[]:80",
            "https://[::1]extra",
            "https://[unclosed",
        ] {
            assert!(!is_http_url(invalid), "expected rejected: {invalid}");
        }
    }

    #[test]
    fn format_short_relative_time_matches_intl_short_auto() {
        const NOW: i64 = 1_797_552_000; // 2026-12-18T00:00:00Z
        let fmt = |iso, now| crate::format_short_relative_time(iso, now);
        let cases = [
            ("2026-12-18T00:00:00Z", "now"),
            ("2026-12-17T23:59:59.6Z", "now"),
            ("2026-12-17T23:59:59.5Z", "1 sec. ago"),
            ("2026-12-17T23:59:59Z", "1 sec. ago"),
            ("2026-12-18T00:00:01Z", "in 1 sec."),
            ("2026-12-17T23:59:30Z", "30 sec. ago"),
            ("2026-12-18T00:00:30Z", "in 30 sec."),
            ("2026-12-17T23:59:00.5Z", "60 sec. ago"),
            ("2026-12-17T23:59:00Z", "1 min. ago"),
            ("2026-12-18T00:01:00Z", "in 1 min."),
            ("2026-12-17T23:58:31Z", "1 min. ago"),
            ("2026-12-17T23:58:30Z", "2 min. ago"),
            ("2026-12-17T23:55:00Z", "5 min. ago"),
            ("2026-12-18T00:05:00Z", "in 5 min."),
            ("2026-12-17T23:15:00Z", "45 min. ago"), // PR #261
            ("2026-12-17T23:00:31Z", "59 min. ago"),
            ("2026-12-17T23:00:30Z", "60 min. ago"),
            ("2026-12-17T23:00:00Z", "1 hr. ago"),
            ("2026-12-18T01:00:00Z", "in 1 hr."),
            ("2026-12-17T22:30:01Z", "1 hr. ago"),
            ("2026-12-17T22:30:00Z", "2 hr. ago"), // ENG-418 (1.5h rounds to 2)
            ("2026-12-18T01:30:00Z", "in 2 hr."),
            ("2026-12-17T21:00:00Z", "3 hr. ago"), // PR #252
            ("2026-12-17t21:00:00.123999z", "3 hr. ago"),
            ("2026-12-17T23:00:00+02:00", "3 hr. ago"),
            ("2026-12-17T15:30:00-05:30", "3 hr. ago"),
            ("2026-12-18T03:00:00Z", "in 3 hr."),
            ("2026-12-17T00:30:01Z", "23 hr. ago"),
            ("2026-12-17T00:30:00Z", "24 hr. ago"),
            ("2026-12-17T00:00:00Z", "yesterday"),
            ("2026-12-19T00:00:00Z", "tomorrow"),
            ("2026-12-16T12:00:00Z", "2 days ago"),
            ("2026-12-19T12:00:00Z", "in 2 days"),
            ("2026-12-15T00:00:00Z", "3 days ago"),
            ("2026-12-21T00:00:00Z", "in 3 days"),
            ("2026-12-11T00:00:00Z", "7 days ago"),
            ("2026-12-25T00:00:00Z", "in 7 days"),
            ("2026-11-18T00:00:00Z", "30 days ago"),
            ("2027-01-17T00:00:00Z", "in 30 days"),
            ("2025-12-18T00:00:00Z", "365 days ago"),
            ("2027-12-18T00:00:00Z", "in 365 days"),
            ("2024-03-23T00:00:00Z", "1,000 days ago"),
            ("2024-02-29T00:00:00Z", "1,023 days ago"),
            ("2000-02-29T00:00:00Z", "9,789 days ago"),
        ];
        for (iso, expected) in cases {
            assert_eq!(fmt(iso, NOW).as_deref(), Some(expected), "{iso}");
        }
        assert_eq!(fmt("1970-01-01T00:00:00Z", 0).as_deref(), Some("now"));
        assert_eq!(
            fmt("1969-12-31T23:59:59.5Z", 0).as_deref(),
            Some("1 sec. ago")
        );
        let invalid_cases = concat!(
            "|3 hr. ago|now|2026-12-17|2026-12-17T21:00:00|2026-12-17 21:00:00Z",
            "| 2026-12-17T21:00:00Z|2026-12-17T21:00:00Z |2026-12-17T21:00:00Zextra",
            "|2026-12-17T21:00:00.Z|2026-12-17T21:00:00.1aZ|2026-12-17T21:00:00é",
            "|2023-02-29T00:00:00Z|1900-02-29T00:00:00Z|2026-04-31T00:00:00Z",
            "|2026-00-10T00:00:00Z|2026-13-10T00:00:00Z|2026-01-00T00:00:00Z",
            "|2026-01-01T24:00:00Z|2026-01-01T00:60:00Z|2026-01-01T00:00:60Z",
            "|2026-01-01T00:00:00+24:00|2026-01-01T00:00:00+00:60|2026-01-01T00:00:00+0200",
        );
        for invalid in invalid_cases.split('|') {
            assert_eq!(fmt(invalid, NOW), None, "expected None: {invalid}");
        }
        assert!(fmt("2026-12-17T21:00:00Z", i64::MAX).is_some_and(|s| s.ends_with(" days ago")));
        assert!(
            fmt("2026-12-17T21:00:00Z", i64::MIN)
                .is_some_and(|s| s.starts_with("in ") && s.ends_with(" days"))
        );
    }

    #[test]
    fn linear_hover_card_icons_match_available_glyphs() {
        use crate::link_cards as lc;
        use GitHubPrState as P;
        use LinearIssueStateType as S;
        use gpui::{Display, SharedString};
        use wings_icons::generated::Icon as I;

        assert_eq!(lc::LINEAR_STATE_ICON_SIZE_PX, 16.0);
        assert_eq!(lc::LINEAR_PRIORITY_ICON_SIZE_PX, 14.0);
        assert_eq!(lc::LINEAR_PRIORITY_GAP_PX, 4.0);
        let states = [
            (S::Backlog, I::CircleDashed),
            (S::Started, I::Progress),
            (S::Completed, I::CircleCheck),
            (S::Unstarted, I::Circle),
            (S::Canceled, I::CircleX),
            (S::Triage, I::CircleDot),
        ];
        for (p, want) in [
            (0, None),
            (1, Some(I::AlertSquareRounded)),
            (2, Some(I::AntennaBars5)),
            (3, Some(I::AntennaBars4)),
            (4, Some(I::AntennaBars3)),
            (5, None),
        ] {
            assert_eq!(lc::linear_priority_icon(p), want);
        }
        for (st, want) in [
            (P::Open, I::GitPullRequest),
            (P::Draft, I::GitPullRequestDraft),
            (P::Merged, I::GitMerge),
            (P::Closed, I::GitPullRequestClosed),
        ] {
            assert_eq!(lc::pr_state_icon(st), want);
        }
        let (p16, p4, z) = (Some(px(16.0).into()), Some(px(4.0).into()), Some(0.0));
        for theme in [Theme::dark(), Theme::light()] {
            for (st, want) in states {
                assert_eq!(lc::linear_state_icon(st), want);
                let mut g = lc::build_linear_state_glyph(st, theme.status_warning());
                let s = g.style();
                assert_eq!((s.size.width, s.size.height, s.flex_shrink), (p16, p16, z));
                let _ = g.into_any_element();
            }
            for (p, c) in [(1, theme.status_working()), (2, theme.text_secondary())] {
                let mut b = lc::build_linear_priority_badge(p, SharedString::new_static("High"), c);
                let s = b.style();
                assert_eq!((s.display, s.flex_shrink), (Some(Display::Flex), z));
                assert_eq!((s.gap.width, s.text.color), (p4, Some(c)));
                let _ = b.into_any_element();
            }
        }
    }
}
