//! Fact lines of an approval card: where a command runs, what the sandbox reaches, which policy
//! asked and what a connector call does (`approval-runs-on.tsx`, `approval.tsx`).
use gpui::{
    Div, ElementId, Font, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Styled,
    StyledText, TextRun, div, font,
};
use wings_i18n::generated::{format_plural, function_signature, strings as s};
use wings_icons::generated::Icon;
use wings_protocol::core::approval_facts::{
    ApprovalBoundary, ApprovalEffect, Availability, EffectAction, FactSource, FileScope,
    NetworkPolicy,
};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;

use crate::approval_card::reachable;
use crate::approval_state::{ApprovalCardModel, ApprovalUiAction};
use crate::model::{ActionHandler, TranscriptAction};

/// `leading-relaxed` at the shell's 13px root body (`12px / 19.5px`).
pub(crate) const FACT_LINE_PX: f32 = 19.5;
/// `leading-relaxed` of the `0.6875rem` boundary list.
const BOUNDARY_LINE_PX: f32 = 17.875;
/// Horizontal text inset of a card row (`px-2.5`).
pub(crate) const ROW_INSET_PX: f32 = 10.0;
/// Widest boundary label ("Available"), which sizes main's `auto` column.
const BOUNDARY_LABEL_PX: f32 = 48.0;
/// Boundary text size (`text-[0.6875rem]`).
const BOUNDARY_TEXT_PX: f32 = 11.0;

/// One differently inked stretch of a wrapping line.
pub(crate) struct Piece {
    pub text: String,
    pub color: Hsla,
    pub weight: FontWeight,
    pub mono: bool,
}

pub(crate) fn piece(text: impl Into<String>, color: Hsla) -> Piece {
    Piece {
        text: text.into(),
        color,
        weight: Theme::weight_regular(),
        mono: false,
    }
}

/// Joins `pieces` into one text element that wraps as a single paragraph.
pub(crate) fn paragraph(pieces: Vec<Piece>) -> StyledText {
    let mut text = String::new();
    let mut runs = Vec::with_capacity(pieces.len());
    for part in pieces.into_iter().filter(|p| !p.text.is_empty()) {
        let family = if part.mono {
            FONT_MONO.into()
        } else {
            wings_ui::faces::body()
        };
        runs.push(TextRun {
            len: part.text.len(),
            font: Font {
                weight: part.weight,
                ..font(family)
            },
            color: part.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
        text.push_str(&part.text);
    }
    StyledText::new(text).with_runs(runs)
}

/// Fills the single `{name}` of a generated function string.
pub fn fill(key: &str, value: &str) -> String {
    let body = function_signature(key).and_then(|sig| sig.split_once("=> "));
    let Some((params, body)) = body else {
        return value.to_owned();
    };
    let name = params.trim().trim_matches(['(', ')']);
    body.replace(&format!("{{{name}}}"), value)
}

fn runs_on_label(runs_on: &str) -> String {
    match runs_on {
        "device" => s::ASSISTANT_APPROVAL_RUNS_ON_DEVICE.to_owned(),
        "ssh" => s::ASSISTANT_APPROVAL_RUNS_ON_SSH.to_owned(),
        "docker" => s::ASSISTANT_APPROVAL_RUNS_ON_DOCKER.to_owned(),
        "modal" | "managed_modal" | "daytona" | "vercel_sandbox" => {
            s::ASSISTANT_APPROVAL_RUNS_ON_SANDBOX.to_owned()
        }
        other => fill("assistant.approval.runsOn.other", other),
    }
}

/// `(label, hint, is_device)` for the machine a command runs on. The agent's own machine and a
/// backend that did not say draw nothing.
pub(crate) fn runs_on_line(runs_on: Option<&str>) -> Option<(String, &'static str, bool)> {
    let runs_on = runs_on.filter(|name| *name != "local")?;
    let device = runs_on == "device";
    let hint = if device {
        s::ASSISTANT_APPROVAL_RUNS_ON_DEVICE_HINT
    } else {
        s::ASSISTANT_APPROVAL_RUNS_ON_AGENT_HINT
    };
    Some((runs_on_label(runs_on), hint, device))
}

const fn source_text(source: FactSource) -> &'static str {
    match source {
        FactSource::Verified => s::ASSISTANT_APPROVAL_BOUNDARY_SOURCE_VERIFIED,
        FactSource::Configured => s::ASSISTANT_APPROVAL_BOUNDARY_SOURCE_CONFIGURED,
        FactSource::Unknown => s::ASSISTANT_APPROVAL_BOUNDARY_SOURCE_UNKNOWN,
    }
}

fn files_text(boundary: &ApprovalBoundary) -> String {
    let files = match &boundary.files {
        FileScope::Host => s::ASSISTANT_APPROVAL_BOUNDARY_FILES_HOST.to_owned(),
        FileScope::Device => s::ASSISTANT_APPROVAL_BOUNDARY_FILES_DEVICE.to_owned(),
        FileScope::Unknown | FileScope::Listed { paths: None, .. } => {
            s::ASSISTANT_APPROVAL_BOUNDARY_FILES_UNKNOWN.to_owned()
        }
        FileScope::Listed {
            paths: Some(paths), ..
        } if paths.is_empty() => s::ASSISTANT_APPROVAL_BOUNDARY_FILES_NONE.to_owned(),
        FileScope::Listed {
            paths: Some(paths),
            more,
        } => {
            let mut listed = paths.join(", ");
            if *more > 0
                && let Some(rest) = format_plural("assistant.approval.boundary.filesMore", *more)
            {
                listed.push_str(", ");
                listed.push_str(&rest);
            }
            listed
        }
    };
    if boundary.host_access {
        let access = s::ASSISTANT_APPROVAL_BOUNDARY_HOST_ACCESS;
        format!("{files} · {access}")
    } else {
        files
    }
}

/// `(label, value, source)` rows in the order the card lists them.
pub(crate) fn boundary_facts(
    b: &ApprovalBoundary,
) -> [(&'static str, String, Option<&'static str>); 4] {
    let host = if b.on_device {
        s::ASSISTANT_APPROVAL_BOUNDARY_DEVICE
    } else {
        s::ASSISTANT_APPROVAL_BOUNDARY_TOOL_HOST
    };
    let availability = match b.availability {
        Availability::Verified => s::ASSISTANT_APPROVAL_BOUNDARY_AVAILABILITY_VERIFIED,
        Availability::Configured => s::ASSISTANT_APPROVAL_BOUNDARY_AVAILABILITY_CONFIGURED,
        Availability::Unavailable => s::ASSISTANT_APPROVAL_BOUNDARY_AVAILABILITY_UNAVAILABLE,
        Availability::Unknown => s::ASSISTANT_APPROVAL_BOUNDARY_AVAILABILITY_UNKNOWN,
    };
    let network = match b.network {
        NetworkPolicy::Unrestricted => s::ASSISTANT_APPROVAL_BOUNDARY_NETWORK_UNRESTRICTED,
        NetworkPolicy::On => s::ASSISTANT_APPROVAL_BOUNDARY_NETWORK_ON,
        NetworkPolicy::Off => s::ASSISTANT_APPROVAL_BOUNDARY_NETWORK_OFF,
        NetworkPolicy::Unknown => s::ASSISTANT_APPROVAL_BOUNDARY_NETWORK_UNKNOWN,
    };
    [
        (
            s::ASSISTANT_APPROVAL_BOUNDARY_HOST_LABEL,
            host.to_owned(),
            None,
        ),
        (
            s::ASSISTANT_APPROVAL_BOUNDARY_AVAILABILITY_LABEL,
            availability.to_owned(),
            None,
        ),
        (
            s::ASSISTANT_APPROVAL_BOUNDARY_FILES_LABEL,
            files_text(b),
            Some(source_text(b.files_source)),
        ),
        (
            s::ASSISTANT_APPROVAL_BOUNDARY_NETWORK_LABEL,
            network.to_owned(),
            Some(source_text(b.network_source)),
        ),
    ]
}

/// `(label, value)` rows of a connector call, then the line that says whether it can be undone.
pub(crate) fn effect_facts(effect: &ApprovalEffect) -> (Vec<(&'static str, String)>, String) {
    let to = match effect.action {
        EffectAction::Send => s::ASSISTANT_APPROVAL_EFFECT_SENDS_TO,
        EffectAction::Draft => s::ASSISTANT_APPROVAL_EFFECT_DRAFT_FOR,
        EffectAction::Delete => s::ASSISTANT_APPROVAL_EFFECT_DELETES_IN,
    };
    let who = if effect.recipients.is_empty() {
        s::ASSISTANT_APPROVAL_EFFECT_RECIPIENTS_UNREAD.to_owned()
    } else {
        effect.recipients.join(", ")
    };
    let unknown = s::ASSISTANT_APPROVAL_EFFECT_ACCOUNT_UNKNOWN;
    let account = effect.account.clone();
    let mut rows = vec![
        (to, who),
        (
            s::ASSISTANT_APPROVAL_EFFECT_ACTS_AS,
            account.unwrap_or_else(|| unknown.to_owned()),
        ),
    ];
    if !effect.unreadable.is_empty() {
        let label = s::ASSISTANT_APPROVAL_EFFECT_UNREAD;
        rows.push((label, effect.unreadable.join(", ")));
    }
    let undo = match effect.reversible {
        Some(true) => s::ASSISTANT_APPROVAL_EFFECT_UNDOABLE,
        Some(false) => s::ASSISTANT_APPROVAL_EFFECT_NOT_UNDOABLE,
        None => s::ASSISTANT_APPROVAL_EFFECT_UNDO_UNKNOWN,
    };
    let undo = if effect.action == EffectAction::Draft {
        let draft = s::ASSISTANT_APPROVAL_EFFECT_DRAFT_NOT_SENT;
        format!("{draft} {undo}")
    } else {
        undo.to_owned()
    };
    (rows, undo)
}

/// Splits a policy line at its backticks: `(text, is_code)`.
pub(crate) fn why_parts(why: &str) -> Vec<(&str, bool)> {
    let parts = why.split('`').enumerate();
    parts.map(|(i, part)| (part, i % 2 == 1)).collect()
}

fn fact_row(label: &'static str, ink: Hsla, label_px: f32, value: StyledText) -> Div {
    let label = div()
        .flex_none()
        .w(px(label_px))
        .text_color(ink)
        .child(label);
    div()
        .flex()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .child(label)
        .child(div().flex_1().min_w_0().child(value))
}

fn column(gap: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(gap))
        .px(px(ROW_INSET_PX))
}

fn render_runs_on(label: String, hint: &str, device: bool, t: &Theme) -> Div {
    let (glyph, ink) = if device {
        (Icon::Monitor, t.text_primary())
    } else {
        (Icon::Server, t.text_secondary())
    };
    let mut name = piece(label, t.text_primary());
    if device {
        name.weight = Theme::weight_medium();
    }
    let line = paragraph(vec![name, piece(format!(" · {hint}"), t.text_secondary())]);
    div()
        .flex()
        .items_start()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .px(px(ROW_INSET_PX))
        .pt(px(6.0))
        .debug_selector(|| "approval-runs-on".to_owned())
        .child(icon(glyph, 14.0, ink).flex_none().mt(px(2.0)))
        .child(div().flex_1().min_w_0().child(line))
}

fn render_unavailable(t: &Theme) -> Div {
    let danger = t.token_color("dt-destructive", colors::DT_DESTRUCTIVE);
    div()
        .mx(px(ROW_INSET_PX))
        .mt(px(6.0))
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(danger.opacity(0.3))
        .bg(danger.opacity(0.1))
        .line_height(px(16.0))
        .font_weight(Theme::weight_medium())
        .text_color(danger)
        .debug_selector(|| "approval-unavailable".to_owned())
        .child(s::ASSISTANT_APPROVAL_BOUNDARY_UNAVAILABLE_NOTICE)
}

fn render_boundary(boundary: &ApprovalBoundary, t: &Theme) -> Div {
    let rows = boundary_facts(boundary).map(|(label, value, source)| {
        let mut parts = vec![piece(value, t.text_primary())];
        if let Some(source) = source {
            parts.push(piece(format!(" · {source}"), t.text_tertiary()));
        }
        let ink = t.text_tertiary();
        fact_row(label, ink, BOUNDARY_LABEL_PX, paragraph(parts))
    });
    column(2.0)
        .pt(px(4.0))
        .text_size(px(BOUNDARY_TEXT_PX))
        .line_height(px(BOUNDARY_LINE_PX))
        .debug_selector(|| "approval-boundary".to_owned())
        .children(rows)
}

/// The machine a command runs on, and what is known about it.
pub(crate) fn render_where(m: &ApprovalCardModel, t: &Theme) -> Vec<Div> {
    let Some((label, hint, device)) = runs_on_line(m.facts.runs_on.as_deref()) else {
        return Vec::new();
    };
    let mut rows = vec![render_runs_on(label, hint, device, t)];
    if let Some(boundary) = &m.facts.boundary {
        if boundary.availability == Availability::Unavailable {
            rows.push(render_unavailable(t));
        }
        rows.push(render_boundary(boundary, t));
    }
    rows
}

/// Which policy asked, with saved rules as code and a way to its settings.
pub(crate) fn render_why(m: &ApprovalCardModel, t: &Theme, h: &ActionHandler) -> Option<Div> {
    let why = m.facts.why.as_deref()?;
    let parts = why_parts(why).into_iter().map(|(text, code)| Piece {
        text: text.to_owned(),
        color: [t.text_secondary(), t.text_primary()][usize::from(code)],
        weight: [Theme::weight_regular(), FontWeight::NORMAL][usize::from(code)],
        mono: code,
    });
    let id = ElementId::Name(format!("approval-safety-{}", m.id).into());
    let link = div()
        .id(id.clone())
        .flex_none()
        .cursor_pointer()
        .font_weight(Theme::weight_medium())
        .text_color(t.text_brand())
        .hover(|st| st.underline())
        .debug_selector(|| "approval-safety".to_owned())
        .child(s::ASSISTANT_APPROVAL_OPEN_SAFETY_SETTINGS);
    let open = TranscriptAction::ApprovalUi(ApprovalUiAction::OpenSafetySettings);
    let label = s::ASSISTANT_APPROVAL_OPEN_SAFETY_SETTINGS;
    let link = reachable(id, label, link, Some(open), t, h);
    Some(
        div()
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap_x(px(3.0))
            .px(px(ROW_INSET_PX))
            .pb(px(4.0))
            .debug_selector(|| "approval-why".to_owned())
            .child(div().min_w_0().child(paragraph(parts.collect())))
            .child(link),
    )
}

/// Who a connector call reaches, as whom, what Hermes did not read and whether it can be undone.
pub(crate) fn render_effect(m: &ApprovalCardModel, t: &Theme) -> Option<Div> {
    let (rows, undo) = effect_facts(m.facts.effect.as_ref()?);
    // Main's `auto` column is as wide as its widest label.
    let label_px = if rows.len() > 2 { 114.0 } else { 58.0 };
    let rows = rows.into_iter().map(|(label, value)| {
        let value = paragraph(vec![piece(value, t.text_primary())]);
        fact_row(label, t.text_secondary(), label_px, value)
    });
    let undo = div().text_color(t.text_secondary()).child(undo);
    Some(
        column(2.0)
            .pb(px(8.0))
            .debug_selector(|| "approval-effect".to_owned())
            .children(rows)
            .child(undo),
    )
}

/// The folder or site a sandbox asks for, how much it may do there, and the risk.
pub(crate) fn render_target(m: &ApprovalCardModel, t: &Theme) -> Div {
    let (name, host) = m.target();
    let mut parts = vec![Piece {
        text: name.to_owned(),
        color: t.text_primary(),
        weight: FontWeight::NORMAL,
        mono: true,
    }];
    if let Some(host) = host {
        parts.push(piece(format!(" · {host}"), t.text_secondary()));
    }
    if let Some(level) = m.facts.access {
        let level = match level {
            wings_protocol::core::approval_facts::AccessLevel::Read => {
                s::ASSISTANT_APPROVAL_ACCESS_READ_ONLY
            }
            wings_protocol::core::approval_facts::AccessLevel::ReadWrite => {
                s::ASSISTANT_APPROVAL_ACCESS_READ_WRITE
            }
        };
        parts.push(piece(format!(" · {level}"), t.text_secondary()));
    }
    let risk = m.facts.risk.clone();
    column(2.0)
        .py(px(8.0))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(FACT_LINE_PX))
        .font_family(wings_ui::faces::body())
        .debug_selector(|| "approval-target".to_owned())
        .child(paragraph(parts).into_any_element())
        .children(risk.map(|risk| div().text_color(t.text_secondary()).child(risk)))
}
