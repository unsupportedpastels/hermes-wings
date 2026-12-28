//! Regression tests for standalone inline image selection-ordinal stability (B-M1)
//! and per-render attachment indexing / single-lookup fallback (B-M2).

use std::rc::Rc;
use std::sync::Arc;

use gpui::IntoElement;
use wings_ui::Theme;

use super::*;
use crate::markdown::parse_markdown;
use crate::markdown_render::{BlockRenderCtx, render_block, render_inlines};
use crate::model::{
    ActionHandler, AttachmentImage, AttachmentImageFormat, MessageAttachment, MessageRole,
    ReplyToAuthor, TranscriptMessage, TranscriptState,
};
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBlockId, SelectionPoint, TranscriptSelection,
    take_binding, with_message_scope, with_transcript_selection,
};
use crate::view::attachment_thumb::TEST_PNG_1X1;

fn sample_png() -> AttachmentImage {
    AttachmentImage {
        format: AttachmentImageFormat::Png,
        bytes: Arc::from(TEST_PNG_1X1),
    }
}

#[test]
fn standalone_image_reserves_selection_ordinal_when_thumbnail_loads() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let mut state = TranscriptState {
        messages: vec![TranscriptMessage {
            id: "a".into(),
            role: MessageRole::Assistant,
            content: "![photo](shot.png)\n\nfirst\n\nother".into(),
            attachments: vec![MessageAttachment {
                id: "row-1-media-0".into(),
                label: "shot.png".into(),
                is_image: true,
                ..MessageAttachment::default()
            }],
            ..TranscriptMessage::default()
        }]
        .into(),
        ..TranscriptState::default()
    };
    let blocks_ast = parse_markdown(&state.messages[0].content);
    let sel = TranscriptSelection::default();
    let capture_ids = |st: &TranscriptState| -> Vec<(SelectionBlockId, &'static str)> {
        with_transcript_selection(&sel, theme.text_primary(), || {
            with_message_scope(0, "a", ReplyToAuthor::Assistant, true, true, || {
                let mut ctx = BlockRenderCtx {
                    message_id: "a",
                    code_index: 0,
                    state: st,
                    theme: &theme,
                    handler: &handler,
                    bounds_sink: None,
                };
                let _ = render_block(&blocks_ast[0], "m-b0", &mut ctx);
                let b_first = take_binding().expect("first binding");
                let b_other = take_binding().expect("other binding");
                vec![(b_first.id, "first"), (b_other.id, "other")]
            })
        })
    };
    let before = capture_ids(&state);
    assert_eq!((before[0].0.block_seq, before[1].0.block_seq), (1, 2));

    let mount = |pairs: &[(SelectionBlockId, &'static str)]| {
        pairs
            .iter()
            .map(|&(id, text)| SelectableBlock {
                id,
                msg_idx: 0,
                msg_id: Arc::from("a"),
                author: ReplyToAuthor::Assistant,
                can_reply: true,
                is_reply_content: true,
                kind: BlockKind::Flow,
                text: Arc::from(text),
                bounds: gpui::Bounds::default(),
                clip_mask: gpui::Bounds::default(),
                hitbox: None,
                spans: Vec::new(),
                links: Vec::new(),
            })
            .collect::<Vec<_>>()
    };
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = mount(&before);
        inner.anchor = Some(SelectionPoint {
            id: before[0].0,
            msg_id: Arc::from("a"),
            byte: 0,
        });
        inner.head = Some(SelectionPoint {
            id: before[0].0,
            msg_id: Arc::from("a"),
            byte: 5,
        });
        inner.update_cached_text();
    }
    assert_eq!(sel.selected_text(&state.messages), "first");

    state
        .attachment_images
        .insert("row-1-media-0".into(), sample_png());
    let after = capture_ids(&state);
    assert_eq!((after[0].0.block_seq, after[1].0.block_seq), (1, 2));
    sel.0.borrow_mut().blocks = mount(&after);
    assert_eq!(sel.selected_text(&state.messages), "first");
}

#[test]
fn unresolved_standalone_images_index_once_and_skip_duplicate_fallback_lookup() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let mut big = TranscriptState {
        messages: (0..2_048)
            .map(|i| TranscriptMessage {
                id: format!("m{i}"),
                role: MessageRole::Assistant,
                ..TranscriptMessage::default()
            })
            .collect(),
        ..TranscriptState::default()
    };
    big.attachment_images
        .insert("unrelated.png".into(), sample_png());
    big.messages[0].attachments.push(MessageAttachment {
        id: "first-id".into(),
        label: "shared-key".into(),
        is_image: true,
        ..MessageAttachment::default()
    });
    big.messages[1].attachments.push(MessageAttachment {
        id: "shared-key".into(),
        label: "second-label".into(),
        is_image: true,
        ..MessageAttachment::default()
    });
    big.attachment_images
        .insert("first-id".into(), sample_png());
    big.attachment_images
        .insert("shared-key".into(), sample_png());

    let _ = take_resolve_counters();
    {
        let _guard = enter_attachment_index(&big);
        let first_match = resolve_inline_image("shared-key", &big).expect("shared");
        assert_eq!(first_match.lightbox_key.as_deref(), Some("first-id"));
        let missing = [Inline::Image {
            alt: "miss".into(),
            url: "absent.png".into(),
        }];
        for i in 0..2_048 {
            let pfx = format!("row-{i}");
            let _ = render_standalone_image_or(&missing, &pfx, &big, &theme, &handler, || {
                render_inlines(&missing, &pfx, &big, &theme, &handler, None)
            })
            .into_any_element();
        }
    }
    let (visits, calls) = take_resolve_counters();
    assert_eq!(visits, 2_048, "expected single attachment-index pass");
    assert_eq!(calls, 2_049, "expected single resolve call per image");

    // Empty attachment_images skips message scanning entirely.
    big.attachment_images.clear();
    let _ = take_resolve_counters();
    assert!(resolve_inline_image("absent.png", &big).is_none());
    let (empty_visits, empty_calls) = take_resolve_counters();
    assert_eq!((empty_visits, empty_calls), (0, 1));
}
