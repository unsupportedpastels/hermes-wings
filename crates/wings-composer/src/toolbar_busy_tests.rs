//! Regression tests for Portal busy-turn primary `Stop` CTA and ghost `Steer`/`Queue` controls
//! matching Hermes Desktop `584faaea58acf` (`portal-actions.tsx:92-199`).

use std::rc::Rc;

use gpui::{CursorStyle, Styled};
use wings_ui::Theme;

use super::{render_busy_queue_actions, shows_primary_stop};
use crate::model::{
    ActionHandler, AttachmentChip, ComposerAction as CA, ComposerState, QueueUiState,
    record_click_actions,
};
use crate::toolbar::render_send_button;
use crate::view::render_composer;

#[test]
fn portal_busy_primary_cta_stays_stop_with_ghost_steer_and_queue_only() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        // Idle shows neither Stop primary CTA nor ghost buttons.
        let idle = ComposerState {
            text: "hello".into(),
            ..ComposerState::default()
        };
        assert!(!shows_primary_stop(&idle));
        assert!(render_busy_queue_actions(&idle, &theme, &handler).is_empty());
        let (mut idle_btn, idle_acts) =
            record_click_actions(|| render_send_button(&idle, &theme, &handler));
        assert_eq!(idle_btn.style().background, Some(theme.brand().into()));
        assert_eq!(idle_acts, vec![CA::Submit]);

        // Busy + empty (and whitespace-only) shows Stop primary CTA and zero ghost buttons.
        for blank in ["", "  \t\n"] {
            let empty_busy = ComposerState {
                busy: true,
                text: blank.into(),
                queue_ui: QueueUiState {
                    can_steer_draft: true,
                    ..QueueUiState::default()
                },
                ..ComposerState::default()
            };
            assert!(shows_primary_stop(&empty_busy));
            assert!(render_busy_queue_actions(&empty_busy, &theme, &handler).is_empty());
            let (mut btn, acts) =
                record_click_actions(|| render_send_button(&empty_busy, &theme, &handler));
            assert_eq!(
                btn.style().background,
                Some(theme.composer_cta_fill().into())
            );
            assert_eq!(btn.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(acts, vec![CA::Stop]);
        }

        // Busy + steerable text keeps primary Stop (NOT Send) and shows only Steer + Queue.
        let mut with_text = ComposerState {
            busy: true,
            text: "follow up".into(),
            queue_ui: QueueUiState {
                can_steer_draft: true,
                ..QueueUiState::default()
            },
            ..ComposerState::default()
        };
        assert!(shows_primary_stop(&with_text));
        let (mut stop_btn, stop_acts) =
            record_click_actions(|| render_send_button(&with_text, &theme, &handler));
        assert_eq!(
            stop_btn.style().background,
            Some(theme.composer_cta_fill().into())
        );
        assert_eq!(stop_btn.style().opacity, None);
        assert_eq!(stop_acts, vec![CA::Stop]);

        let (ghosts, ghost_acts) =
            record_click_actions(|| render_busy_queue_actions(&with_text, &theme, &handler));
        assert_eq!(ghosts.len(), 2);
        assert_eq!(ghost_acts, vec![CA::SteerDraft, CA::QueueDraft]);

        // Full composer keeps exactly one Stop action (primary) and zero Submit actions while busy.
        let (_, all_acts) =
            record_click_actions(|| render_composer(&with_text, &theme, |_, _, _| {}));
        assert_eq!(all_acts.iter().filter(|a| **a == CA::Stop).count(), 1);
        assert_eq!(all_acts.iter().filter(|a| **a == CA::Submit).count(), 0);

        // Non-steerable text shows only Queue + primary Stop.
        with_text.queue_ui.can_steer_draft = false;
        let (ghosts, ghost_acts) =
            record_click_actions(|| render_busy_queue_actions(&with_text, &theme, &handler));
        assert_eq!(ghosts.len(), 1);
        assert_eq!(ghost_acts, vec![CA::QueueDraft]);

        // Queue full keeps Queue mounted (clicking reports QUEUE_FULL_ERROR).
        with_text.queue_ui.full = true;
        let (ghosts, ghost_acts) =
            record_click_actions(|| render_busy_queue_actions(&with_text, &theme, &handler));
        assert_eq!(ghosts.len(), 1);
        assert_eq!(ghost_acts, vec![CA::QueueDraft]);
        with_text.queue_ui.full = false;

        // Waiting card suppresses Queue (and Steer is false when blocked).
        with_text.queue_ui.card_waiting = true;
        assert!(render_busy_queue_actions(&with_text, &theme, &handler).is_empty());
        assert!(shows_primary_stop(&with_text));
        with_text.queue_ui.card_waiting = false;

        // Busy + attachment-only keeps primary Stop and shows Queue only.
        with_text.text.clear();
        with_text.attachments.push(AttachmentChip {
            id: "a1".into(),
            label: "pic.png".into(),
            is_image: true,
            size_bytes: 16,
            mime: "image/png".into(),
        });
        assert!(shows_primary_stop(&with_text));
        let (mut att_btn, att_acts) =
            record_click_actions(|| render_send_button(&with_text, &theme, &handler));
        assert_eq!(
            att_btn.style().background,
            Some(theme.composer_cta_fill().into())
        );
        assert_eq!(att_acts, vec![CA::Stop]);
        let (_, att_ghost_acts) =
            record_click_actions(|| render_busy_queue_actions(&with_text, &theme, &handler));
        assert_eq!(att_ghost_acts, vec![CA::QueueDraft]);

        // Editing a queued turn keeps primary Stop without dead ghost buttons.
        with_text.attachments.clear();
        with_text.text = "edited".into();
        with_text.queue_ui.can_steer_draft = true;
        with_text.queue_ui.editing_id = Some("q-1".into());
        assert!(shows_primary_stop(&with_text));
        assert!(render_busy_queue_actions(&with_text, &theme, &handler).is_empty());
        with_text.queue_ui.editing_id = None;

        // Offline / re-attaching keeps Steer and Queue mounted but non-clickable (disabled look),
        // while primary Stop stays clickable (Row 24: queued stop-on-reconnect).
        with_text.send_disabled = true;
        assert!(shows_primary_stop(&with_text));
        let (_, dis_stop_acts) =
            record_click_actions(|| render_send_button(&with_text, &theme, &handler));
        assert_eq!(dis_stop_acts, vec![CA::Stop]);
        let (dis_ghosts, dis_ghost_acts) =
            record_click_actions(|| render_busy_queue_actions(&with_text, &theme, &handler));
        assert_eq!(dis_ghosts.len(), 2);
        assert!(dis_ghost_acts.is_empty());
    }
}

#[test]
fn busy_ghost_button_radii_and_disabled_style_match_portal() {
    use gpui::Length;
    use wings_tokens::generated::radius;
    use wings_ui::scale::px;

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let mut state = ComposerState {
        busy: true,
        text: "follow up".into(),
        queue_ui: QueueUiState {
            can_steer_draft: true,
            ..QueueUiState::default()
        },
        ..ComposerState::default()
    };
    let mut enabled = super::build_ghost_divs(&state, &theme, &handler).into_iter();
    let mut steer = enabled.next().expect("steer");
    let mut queue = enabled.next().expect("queue");
    assert!(enabled.next().is_none());
    let want_steer: Option<gpui::AbsoluteLength> = Some(px(radius::PORTAL_RADIUS_CONTROL).into());
    let want_queue: Option<gpui::AbsoluteLength> =
        Some(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL).into());
    assert_eq!(steer.style().corner_radii.top_left, want_steer);
    assert_eq!(steer.style().corner_radii.top_right, want_steer);
    assert_eq!(steer.style().corner_radii.bottom_left, want_steer);
    assert_eq!(steer.style().corner_radii.bottom_right, want_steer);
    assert_eq!(queue.style().corner_radii.top_left, want_queue);
    assert_eq!(queue.style().corner_radii.top_right, want_queue);
    assert_eq!(queue.style().corner_radii.bottom_left, want_queue);
    assert_eq!(queue.style().corner_radii.bottom_right, want_queue);
    assert_eq!(steer.style().opacity, None);
    assert_eq!(steer.style().mouse_cursor, Some(CursorStyle::PointingHand));
    assert_eq!(
        steer.style().size.width,
        Some(Length::Definite(px(36.0).into()))
    );

    state.send_disabled = true;
    let mut disabled = super::build_ghost_divs(&state, &theme, &handler).into_iter();
    let mut dis_steer = disabled.next().expect("disabled steer");
    let mut dis_queue = disabled.next().expect("disabled queue");
    assert!(disabled.next().is_none());
    assert_eq!(dis_steer.style().opacity, Some(theme.opacity_disabled()));
    assert_eq!(dis_queue.style().opacity, Some(theme.opacity_disabled()));
    assert_eq!(dis_steer.style().mouse_cursor, Some(CursorStyle::Arrow));
}
