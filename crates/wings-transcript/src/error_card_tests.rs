//! Unit tests for structured inline error cards and protocol-backed interactive tool cards.

use gpui::{IntoElement, Overflow, Styled};
use wings_ui::{Theme, ThemeSkin};

use wings_protocol::core::ErrorCardData;
use wings_protocol::core::error_surface::{ErrorAction as A, ErrorSurface};

use super::error_card::{action_label, now_ms, safe_billing_url};
use super::tool_cards_view::render_interactive_tool_card;
use crate::connection_card::{ConnectionCard, ConnectionTargetItem};
use crate::error_card_model::{ErrorCardItem, PlanPhase};
use crate::model::{
    InteractiveToolCard, MAX_EXPANDED_ERRORS, MessageRole, SetupBeatOption, TranscriptAction,
    TranscriptMessage, TranscriptState,
};
use crate::view::{assistant_shows_hover_actions, render_transcript};
use crate::windowing::compute_fingerprints;

fn item(layer: &str, code: &str) -> ErrorCardItem {
    let surface = ErrorSurface {
        layer: layer.into(),
        code: code.into(),
        retryable: true,
        provider: "nous".into(),
        ..ErrorSurface::default()
    };
    let data = ErrorCardData {
        surface: Some(surface),
        error: "HTTP 500 {\"raw\": true}".into(),
        ..ErrorCardData::default()
    };
    ErrorCardItem {
        tail: true,
        ..ErrorCardItem::new(&data, now_ms())
    }
}

fn message(id: &str, card: ErrorCardItem) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: card.body.clone(),
        error_card: Some(card),
        ..TranscriptMessage::default()
    }
}

#[test]
fn the_raw_error_never_becomes_the_words_of_the_card() {
    for card in [
        item("provider", "server_error"),
        item("provider", "brand_new"),
        ErrorCardItem::new(
            &ErrorCardData {
                error: "HTTP 500".into(),
                ..ErrorCardData::default()
            },
            now_ms(),
        ),
    ] {
        assert!(!card.title.contains("HTTP") && !card.body.contains("HTTP"));
        assert!(card.error.contains("HTTP 500"));
    }
}

#[test]
fn links_must_be_plain_https() {
    assert_eq!(
        safe_billing_url("  HTTPS://Portal.Example.Test/billing  ").as_deref(),
        Some("https://Portal.Example.Test/billing")
    );
    for bad in [
        "",
        "http://billing.example.test/topup",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
        "https://",
        "https:///etc/passwd",
        "https://?a=1",
        "https://billing.example.test/a b",
        "https://billing.example.test/a\nb",
        "https://billing.example.test\\evil",
    ] {
        assert_eq!(safe_billing_url(bad), None, "must reject {bad:?}");
    }
}

#[test]
fn another_machines_disk_offers_retry_and_an_unknown_biller_no_button() {
    let now = now_ms();
    let mut disk = item("disk", "disk_full");
    assert_eq!(disk.actions(now).primary, Some(A::OpenHermesFolder));
    disk.remote = true;
    assert_eq!(disk.actions(now).primary, Some(A::Retry));
    disk.surface.as_mut().unwrap().tools_may_have_run = true;
    assert_eq!(disk.actions(now).primary, None);

    let mut bill = item("billing", "billing");
    assert_eq!(bill.actions(now).primary, Some(A::OpenBilling));
    bill.billing_known = false;
    assert_eq!(bill.actions(now).primary, None);
    assert_eq!(bill.actions(now).secondary, Some(A::SwitchProvider));
}

#[test]
fn every_action_has_a_label() {
    let mut card = item("billing", "usage_window");
    let surface = card.surface.as_mut().unwrap();
    surface.usage_limit = Some(wings_protocol::core::error_surface::UsageLimit {
        suggestions: vec![wings_protocol::core::error_surface::ModelSuggestion {
            label: "Model A".into(),
            note: "free".into(),
            ..Default::default()
        }],
        credits: None,
    });
    let label = |a| action_label(a, card.surface.as_ref(), false);
    assert_eq!(label(A::SwitchToModel), "Switch to Model A (free)");
    assert_eq!(label(A::SignInAgain), "Sign in to nous again");
    for action in [
        A::Retry,
        A::UpdateApiKey,
        A::SignInFreeTier,
        A::ConnectProvider,
        A::SwitchProvider,
        A::ChooseModel,
        A::Compress,
        A::StartNewSession,
        A::EditMessage,
        A::OpenHermesFolder,
        A::Continue,
        A::OpenProviderSettings,
        A::OpenSetupGuideTls,
        A::OpenSetupGuideLocal,
        A::OpenModelSettings,
        A::UseCredits,
        A::OpenBilling,
        A::UpgradePlan,
    ] {
        assert!(!label(action).is_empty(), "{action:?}");
    }
}

#[test]
fn toggle_error_details_flips_fingerprint_and_stays_bounded() {
    let mut state = TranscriptState {
        messages: vec![
            message("err-1", item("provider", "rate_limit")),
            TranscriptMessage {
                id: "msg-2".into(),
                role: MessageRole::Assistant,
                content: "Healthy reply".into(),
                ..TranscriptMessage::default()
            },
        ]
        .into(),
        ..TranscriptState::default()
    };
    assert!(!assistant_shows_hover_actions(&state.messages[0]));
    assert!(assistant_shows_hover_actions(&state.messages[1]));

    let before = compute_fingerprints(&state, &[], &[0.0, 0.0], 0);
    assert!(state.apply_action(&TranscriptAction::ToggleErrorDetails("err-1".into())));
    assert!(state.is_error_expanded("err-1"));
    let after = compute_fingerprints(&state, &[], &[0.0, 0.0], 0);
    assert_ne!(before[0], after[0]);
    assert_eq!(before[1], after[1]);
    assert!(state.apply_action(&TranscriptAction::ToggleErrorDetails("err-1".into())));
    assert_eq!(compute_fingerprints(&state, &[], &[0.0, 0.0], 0), before);

    // Arming a retry changes the card's row, never the others.
    state.error_ui.retry = Some(("err-1".into(), 5));
    let armed = compute_fingerprints(&state, &[], &[0.0, 0.0], 0);
    assert_ne!(armed[0], before[0]);
    assert_eq!(armed[1], before[1]);

    let mut bounded = TranscriptState::default();
    for i in 0..(MAX_EXPANDED_ERRORS + 8) {
        assert!(bounded.toggle_error_details(&format!("e-{i:04}")));
    }
    assert_eq!(bounded.expanded_errors.len(), MAX_EXPANDED_ERRORS);
    assert!(!bounded.is_error_expanded("e-0000"));
}

#[test]
fn every_kind_of_card_renders_in_every_theme() {
    let mut resolved = item("provider", "rate_limit");
    resolved.resolved = true;
    let cards = [
        item("provider", "server_error"),
        item("provider", "context_overflow"),
        item("billing", "usage_window"),
        item("billing", "free_plan_limit"),
        resolved,
    ];
    for skin in [ThemeSkin::Portal, ThemeSkin::Noir, ThemeSkin::Mono] {
        for base in [Theme::dark(), Theme::light()] {
            let theme = base.with_skin(skin);
            for card in &cards {
                for phase in [PlanPhase::Inactive, PlanPhase::Queued, PlanPhase::Offer] {
                    let mut state = TranscriptState {
                        messages: vec![message("row-9", card.clone())].into(),
                        ..TranscriptState::default()
                    };
                    state.toggle_error_details("row-9");
                    state.error_ui.plan = Some(("row-9".into(), phase));
                    let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
                }
            }
        }
    }
}

#[test]
fn interactive_tool_cards_render_without_panic_across_variants_and_themes() {
    let cards = [
        InteractiveToolCard::ThemePick {
            picker: "accent".into(),
        },
        InteractiveToolCard::ThemePick {
            picker: "layout".into(),
        },
        InteractiveToolCard::SetupBeat {
            beat: "tour".into(),
            question: "Pick a starting track".into(),
            options: vec![
                SetupBeatOption {
                    id: "quick".into(),
                    label: "Quick tour".into(),
                },
                SetupBeatOption {
                    id: "bare".into(),
                    label: String::new(),
                },
            ],
        },
        InteractiveToolCard::SetupBeat {
            beat: "theme".into(),
            question: String::new(),
            options: Vec::new(),
        },
        InteractiveToolCard::SetupBeat {
            beat: "layout".into(),
            question: String::new(),
            options: Vec::new(),
        },
        InteractiveToolCard::SetupBeat {
            beat: "name".into(),
            question: "What should I call you?".into(),
            options: Vec::new(),
        },
        InteractiveToolCard::Connection(Box::new(ConnectionCard {
            op_id: "op-1".into(),
            send_failed: true,
            targets: vec![ConnectionTargetItem {
                name: "demo-plugin".into(),
                kind: "plugin".into(),
                state: "pending".into(),
                ..ConnectionTargetItem::default()
            }],
            ..ConnectionCard::default()
        })),
    ];
    for card in cards {
        for theme in [Theme::dark(), Theme::light()] {
            let mut el = render_interactive_tool_card(&card, &theme, |_, _, _| {});
            if !matches!(card, InteractiveToolCard::Connection(_)) {
                assert_eq!(el.style().overflow.x, Some(Overflow::Hidden));
            }
            let _ = el.into_any_element();
            let state = TranscriptState {
                active_tool_card: Some(card.clone()),
                ..TranscriptState::default()
            };
            let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
        }
    }
}

#[test]
fn new_card_modules_contain_no_suppressions_unsafe_or_hex_colors() {
    let allow_tok = format!("#[{}{}", "allow", "(");
    let inner_allow = format!("#![{}{}", "allow", "(");
    let expect_tok = format!("#[{}{}", "expect", "(");
    let inner_expect = format!("#![{}{}", "expect", "(");
    let unsafe_tok = format!("{}{}", "un", "safe");
    let forbidden = [
        allow_tok.as_str(),
        inner_allow.as_str(),
        expect_tok.as_str(),
        inner_expect.as_str(),
        "rgb(0x",
        "rgba(0x",
        "rgb(0X",
        "rgba(0X",
        ".absolute(",
        "Icon::Loader",
        "status_working()",
    ];
    for (name, src) in [
        ("error_card.rs", include_str!("error_card.rs")),
        ("tool_cards_view.rs", include_str!("tool_cards_view.rs")),
    ] {
        for tok in forbidden {
            assert!(!src.contains(tok), "{name} must not contain {tok:?}");
        }
        assert!(
            !src.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|w| w == unsafe_tok),
            "{name} must not contain the unsafe keyword"
        );
        let bytes = src.as_bytes();
        for i in 0..bytes.len() {
            if bytes[i] == b'#' {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                    j += 1;
                }
                let run = j - (i + 1);
                let boundary_ok =
                    i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                assert!(
                    !(boundary_ok && (3..=8).contains(&run)),
                    "{name} contains hex color literal at byte {i}"
                );
            }
        }
    }
}
