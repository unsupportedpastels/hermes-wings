//! The pinned band stays unclipped and blocks clicks to what it covers.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{Overflow, Styled, px};
use wings_tokens::generated::spacing;
use wings_ui::Theme;

use super::{build_sticky_band, render_user_row, render_user_tracked};
use crate::message_actions::{ASSISTANT_ACTION_BAR_HEIGHT_PX, user_message_group_name};
use crate::model::{ActionHandler, MessageRole, TranscriptMessage};

#[test]
fn sticky_band_omits_overflow_clip_for_hover_copy_and_uses_distinct_prefix() {
    assert_eq!(
        ASSISTANT_ACTION_BAR_HEIGHT_PX - spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE,
        18.0
    );
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let msg = TranscriptMessage {
        id: "u1".into(),
        role: MessageRole::User,
        content: "Pinned prompt".into(),
        ..TranscriptMessage::default()
    };
    let mut entries = Vec::new();
    for theme in [Theme::dark(), Theme::light()] {
        entries.clear();
        let _ = render_user_tracked(
            "msg-u1",
            &msg,
            &HashMap::new(),
            &theme,
            &handler,
            &mut entries,
        );
        assert_eq!(entries.len(), 1);
        let sticky_prefix = &entries[0].sticky_prefix;
        assert_eq!(sticky_prefix, "sticky-msg-u1-0");
        assert_ne!(
            user_message_group_name(sticky_prefix),
            user_message_group_name("msg-u1")
        );
        let row = render_user_row(sticky_prefix, &msg, &theme, &handler);
        let stage = theme.stage();
        let mut band = build_sticky_band(row, px(800.0), 58.0, 1.0, 0.0, stage);
        let s = band.style();
        assert_ne!(s.overflow.x, Some(Overflow::Hidden));
        assert_ne!(s.overflow.y, Some(Overflow::Hidden));
        assert_eq!(s.size.height, Some(px(58.0).into()));
        assert_eq!(s.background, Some(stage.into()));
    }
    let src = include_str!("sticky_prompt.rs");
    let band_fn = src
        .split("fn build_sticky_band(")
        .nth(1)
        .and_then(|r| r.split("\nimpl Element for StickyPromptOverlay").next())
        .expect("build_sticky_band");
    assert!(band_fn.contains(".block_mouse_except_scroll()"));
    assert!(!band_fn.contains("overflow_hidden"));
    let prepaint = src
        .split("impl Element for StickyPromptOverlay")
        .nth(1)
        .and_then(|r| r.split("\n#[cfg(test)]").next())
        .expect("StickyPromptOverlay");
    assert!(prepaint.contains("build_sticky_band("));
    assert!(prepaint.contains("Some(ContentMask { bounds: viewport })"));
}
