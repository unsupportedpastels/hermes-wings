//! Unit tests for [`crate::wait_status`] staged wait copy, precedence,
//! model display names, elapsed formatting, orbit spinner, and timer styling.

use gpui::{FontFeatures, IntoElement, Position, Styled, px, relative};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, opacity, spacing};
use wings_ui::assets::icon_path;
use wings_ui::theme::FONT_MONO;
use wings_ui::{PortalAccent, Theme, ThemeMode, ThemeSkin};

use super::*;
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::view::render_transcript;
use crate::view::wait_anim::build_wait_row;

fn staged_label<'a>(resolved: &'a ResolvedWaitRow<'a>) -> &'a str {
    match &resolved.content {
        WaitRowContent::Compacting(s)
        | WaitRowContent::ProviderWait(s)
        | WaitRowContent::Drafting(s) => s,
        WaitRowContent::Staged(st) => st.label.as_str(),
    }
}

#[test]
fn wait_model_and_transcript_state_default_cleanly() {
    assert_eq!(WaitPhaseKind::default(), WaitPhaseKind::Ttft);
    let wait = WaitRowModel::default();
    assert_eq!(wait.model_display, None);
    assert_eq!(wait.elapsed_s, 0);
    assert_eq!(wait.thinking_elapsed_s, 0);
    assert_eq!(wait.kind, WaitPhaseKind::Ttft);
    assert!(!wait.compacting);
    assert_eq!(wait.drafting_verb, None);
    assert_eq!(wait.provider_wait, None);
    assert_eq!(TranscriptState::default().wait, wait);
    assert_eq!(
        (TTFT_FIRST_TOKEN_S, SUSTAINED_WAIT_S, LONG_WAIT_S),
        (10, 25, 45)
    );
}

#[test]
fn resolve_wait_status_ttft_thresholds_and_empty_model_fallback() {
    let model = "Gemini 9 Sample M Dev";
    let cases = [
        (0, "Waiting for Gemini 9 Sample M Dev", false),
        (9, "Waiting for Gemini 9 Sample M Dev", false),
        (
            10,
            "Waiting for Gemini 9 Sample M Dev \u{00b7} first token",
            false,
        ),
        (
            17,
            "Waiting for Gemini 9 Sample M Dev \u{00b7} first token",
            false,
        ),
        (
            44,
            "Waiting for Gemini 9 Sample M Dev \u{00b7} first token",
            false,
        ),
        (
            45,
            "Waiting for Gemini 9 Sample M Dev \u{00b7} taking longer than usual",
            true,
        ),
        (
            120,
            "Waiting for Gemini 9 Sample M Dev \u{00b7} taking longer than usual",
            true,
        ),
    ];
    for (elapsed, want_label, want_prolonged) in cases {
        let got = resolve_wait_status(WaitPhaseKind::Ttft, elapsed, model);
        assert_eq!(got.label, want_label, "elapsed={elapsed}");
        assert_eq!(got.prolonged, want_prolonged, "elapsed={elapsed}");
    }

    for blank in ["", "   "] {
        assert_eq!(
            resolve_wait_status(WaitPhaseKind::Ttft, 0, blank),
            WaitStatus {
                label: strings::ASSISTANT_THREAD_WAITING_FOR_RESPONSE.to_owned(),
                prolonged: false,
            }
        );
        assert_eq!(
            resolve_wait_status(WaitPhaseKind::Ttft, 10, blank),
            WaitStatus {
                label: strings::ASSISTANT_THREAD_WAITING_FOR_RESPONSE.to_owned(),
                prolonged: false,
            }
        );
        assert_eq!(
            resolve_wait_status(WaitPhaseKind::Ttft, 45, blank),
            WaitStatus {
                label: strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE.to_owned(),
                prolonged: true,
            }
        );
    }
}

#[test]
fn resolve_wait_status_hidden_thinking_after_tool_and_gap() {
    for (elapsed, want, prolonged) in [
        (0, strings::ASSISTANT_THREAD_THINKING, false),
        (24, strings::ASSISTANT_THREAD_THINKING, false),
        (25, strings::ASSISTANT_THREAD_STILL_THINKING, false),
        (44, strings::ASSISTANT_THREAD_STILL_THINKING, false),
        (45, strings::ASSISTANT_THREAD_STILL_THINKING, true),
    ] {
        let got = resolve_wait_status(WaitPhaseKind::HiddenThinking, elapsed, "Opus 4.6");
        assert_eq!(got.label, want, "hidden-thinking elapsed={elapsed}");
        assert_eq!(
            got.prolonged, prolonged,
            "hidden-thinking elapsed={elapsed}"
        );
    }

    for (elapsed, model, want, prolonged) in [
        (0, "Opus 4.6", "Reviewing tool output", false),
        (24, "", "Reviewing tool output", false),
        (25, "Opus 4.6", "Continuing with Opus 4.6", false),
        (44, "Opus 4.6", "Continuing with Opus 4.6", false),
        (25, "", strings::ASSISTANT_THREAD_RESPONSE_CONTINUING, false),
        (
            45,
            "Opus 4.6",
            "Waiting for Opus 4.6 \u{00b7} taking longer than usual",
            true,
        ),
        (
            45,
            "",
            strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE,
            true,
        ),
    ] {
        let got = resolve_wait_status(WaitPhaseKind::AfterTool, elapsed, model);
        assert_eq!(
            got.label, want,
            "after-tool elapsed={elapsed} model={model:?}"
        );
        assert_eq!(got.prolonged, prolonged);
    }

    for (elapsed, model, want, prolonged) in [
        (0, "Opus 4.6", "Continuing with Opus 4.6", false),
        (24, "Opus 4.6", "Continuing with Opus 4.6", false),
        (0, "", strings::ASSISTANT_THREAD_RESPONSE_CONTINUING, false),
        (
            44,
            "   ",
            strings::ASSISTANT_THREAD_RESPONSE_CONTINUING,
            false,
        ),
        (
            45,
            "Opus 4.6",
            "Waiting for Opus 4.6 \u{00b7} taking longer than usual",
            true,
        ),
        (
            45,
            "",
            strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE,
            true,
        ),
    ] {
        let got = resolve_wait_status(WaitPhaseKind::Gap, elapsed, model);
        assert_eq!(got.label, want, "gap elapsed={elapsed} model={model:?}");
        assert_eq!(got.prolonged, prolonged);
    }
}

#[test]
fn hidden_thinking_uses_thinking_elapsed_for_status_and_turn_elapsed_for_timer() {
    let mut wait = WaitRowModel {
        kind: WaitPhaseKind::HiddenThinking,
        model_display: Some("Opus 4.6".into()),
        elapsed_s: 50,
        thinking_elapsed_s: 0,
        ..Default::default()
    };
    let fresh = resolve_wait_row(&wait, None);
    assert_eq!(staged_label(&fresh), "Thinking");
    assert!(!fresh.prolonged);
    assert!(!fresh.use_orbit());
    assert_eq!(fresh.timer_text, "50s");

    wait.elapsed_s = 75;
    wait.thinking_elapsed_s = 25;
    let sustained = resolve_wait_row(&wait, None);
    assert_eq!(staged_label(&sustained), "Still thinking");
    assert!(!sustained.prolonged);
    assert!(!sustained.use_orbit());
    assert_eq!(sustained.timer_text, "1:15");

    wait.elapsed_s = 95;
    wait.thinking_elapsed_s = 45;
    let long = resolve_wait_row(&wait, None);
    assert_eq!(staged_label(&long), "Still thinking");
    assert!(long.prolonged);
    assert!(long.use_orbit());
    assert_eq!(long.timer_text, "1:35");
}

#[test]
fn named_wait_precedence_and_orbit_suppression() {
    let base = WaitRowModel {
        model_display: Some("Opus 4.6".into()),
        elapsed_s: 65,
        kind: WaitPhaseKind::Ttft,
        compacting: true,
        provider_wait: Some("  ⚠ model wait  ".into()),
        drafting_verb: Some("  Editing  ".into()),
        ..Default::default()
    };
    let r = resolve_wait_row(&base, Some("⚠ fallback"));
    assert_eq!(r.content, WaitRowContent::Compacting(COMPACTION_LABEL));
    assert_eq!(staged_label(&r), "Summarizing thread");
    assert!(r.has_named_wait && r.prolonged && !r.use_orbit());
    assert_eq!(r.timer_text, "1:05");

    let mut pw_own = base.clone();
    pw_own.compacting = false;
    let r = resolve_wait_row(&pw_own, Some("⚠ fallback"));
    assert_eq!(r.content, WaitRowContent::ProviderWait("⚠ model wait"));
    assert!(r.has_named_wait && r.prolonged && !r.use_orbit());

    let mut pw_fallback = pw_own.clone();
    pw_fallback.provider_wait = Some("   ".into());
    let r = resolve_wait_row(&pw_fallback, Some("  ⚠ fallback  "));
    assert_eq!(r.content, WaitRowContent::ProviderWait("⚠ fallback"));
    assert!(r.has_named_wait && r.prolonged && !r.use_orbit());

    let mut draft = pw_fallback.clone();
    let r = resolve_wait_row(&draft, Some("  "));
    assert_eq!(r.content, WaitRowContent::Drafting("Editing"));
    assert!(r.has_named_wait && r.prolonged && !r.use_orbit());

    draft.drafting_verb = Some("  ".into());
    let r = resolve_wait_row(&draft, None);
    assert!(!r.has_named_wait && r.prolonged && r.use_orbit());
    assert_eq!(
        staged_label(&r),
        "Waiting for Opus 4.6 \u{00b7} taking longer than usual"
    );
}

#[test]
fn display_model_name_and_format_elapsed_match_contracts() {
    for (raw, want) in [
        ("anthropic/claude-opus-4-6", "Opus 4.6"),
        ("anthropic/claude-haiku-4-5", "Haiku 4.5"),
        ("claude-opus-5-5[1m]", "Opus 5.5 1M"),
        ("claude-sonnet-4-5-20250929", "Sonnet 4.5"),
        ("openai/gpt-5.5-pro", "GPT-5.5-pro"),
        ("gemini-2.5-pro", "Gemini 2.5 Pro"),
        ("google/gemini-9-sample-m-dev", "Gemini 9 Sample M Dev"),
        ("glm-5.2", "GLM 5.2"),
        ("deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
        (
            "qwen3-235b-a22b-instruct-2507-Q4_K_XL",
            "Qwen3 235B A22B Q4",
        ),
        ("", "No model"),
        ("   ", "No model"),
    ] {
        assert_eq!(display_model_name(raw), want, "model={raw:?}");
    }

    for (seconds, want) in [
        (0, "0s"),
        (1, "1s"),
        (17, "17s"),
        (59, "59s"),
        (60, "1:00"),
        (65, "1:05"),
        (600, "10:00"),
        (3661, "61:01"),
    ] {
        assert_eq!(format_elapsed(seconds), want, "seconds={seconds}");
    }
}

#[test]
fn wait_glyph_timer_and_row_render_in_dark_and_light() {
    assert!(icon_path(Icon::StatusSpinner).ends_with("status-spinner.svg"));
    assert!(icon_path(Icon::StatusOrbit).ends_with("status-orbit.svg"));
    let src = include_str!("wait_status.rs");
    assert!(src.contains("orbit_spinner(STATUS_SPINNER_PX, theme.text_brand())"));

    let quiet_pair = opacity("portal-text-quiet-opacity").expect("quiet opacity token");
    let dark_timer_color = build_activity_timer_text(17, &Theme::dark())
        .style()
        .text
        .color;
    let light_timer_color = build_activity_timer_text(17, &Theme::light())
        .style()
        .text
        .color;
    assert_ne!(dark_timer_color, light_timer_color);

    let themes = [
        Theme::dark(),
        Theme::light(),
        Theme::new(ThemeMode::Dark, PortalAccent::Violet),
        Theme::light().with_skin(ThemeSkin::Noir),
        Theme::dark().with_skin(ThemeSkin::Mono),
    ];
    let waits = [
        WaitRowModel::default(),
        WaitRowModel {
            model_display: Some("Gemini 9 Sample M Dev".into()),
            elapsed_s: 17,
            ..Default::default()
        },
        WaitRowModel {
            model_display: Some("Opus 4.6".into()),
            elapsed_s: 65,
            ..Default::default()
        },
        WaitRowModel {
            kind: WaitPhaseKind::HiddenThinking,
            elapsed_s: 70,
            thinking_elapsed_s: 45,
            ..Default::default()
        },
        WaitRowModel {
            elapsed_s: 12,
            compacting: true,
            ..Default::default()
        },
        WaitRowModel {
            elapsed_s: 8,
            drafting_verb: Some("Editing".into()),
            ..Default::default()
        },
        WaitRowModel {
            elapsed_s: 4,
            provider_wait: Some("⏳ loading qwen into memory — 40%".into()),
            ..Default::default()
        },
    ];
    let mut user = TranscriptMessage::default();
    (user.id, user.role, user.content) = ("u1".into(), MessageRole::User, "Hello".into());

    for theme in themes {
        for prolonged in [false, true] {
            let mut glyph = build_wait_glyph(&theme, prolonged);
            let gs = glyph.style();
            assert_eq!(gs.size.width, Some(px(STATUS_SPINNER_PX).into()));
            assert_eq!(gs.size.height, Some(px(STATUS_SPINNER_PX).into()));
            assert_eq!(gs.text.color, Some(theme.text_brand()));
            assert_eq!(gs.flex_shrink, Some(0.0));
            let _ = glyph.into_any_element();
        }
        let mut timer = build_activity_timer_text(65, &theme);
        let ts = timer.style();
        assert_eq!(ts.flex_shrink, Some(0.0));
        assert_eq!(ts.text.font_family.as_deref(), Some(FONT_MONO));
        assert_eq!(
            ts.text.font_size,
            Some(px(font_size::PORTAL_TYPE_META_SIZE).into())
        );
        assert_eq!(ts.text.line_height, Some(relative(1.0)));
        assert_eq!(ts.text.color, Some(theme.text_brand()));
        assert_eq!(
            ts.text
                .font_features
                .as_ref()
                .map(FontFeatures::tag_value_list),
            Some(&[("tnum".to_owned(), 1)][..])
        );
        assert_ne!(ts.position, Some(Position::Absolute));
        let _ = timer.into_any_element();

        for wait in &waits {
            let mut row = build_wait_row(&theme, wait, None);
            let rs = row.style();
            assert_eq!(rs.min_size.height, Some(px(WAIT_ROW_MIN_HEIGHT_PX).into()));
            assert_eq!(rs.gap.width, Some(px(spacing::PORTAL_SPACE_TIGHT).into()));
            assert_eq!(rs.opacity, Some(theme.scalar(quiet_pair)));
            assert_ne!(rs.position, Some(Position::Absolute));
            let _ = row.into_any_element();

            let state = TranscriptState {
                busy: true,
                messages: vec![user.clone()].into(),
                wait: wait.clone(),
                ..Default::default()
            };
            let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
        }
    }
}
