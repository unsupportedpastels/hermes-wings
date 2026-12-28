use super::*;
use crate::model::{MessageRole, ReadingWidth, TranscriptMessage};
use crate::view::sticky_prompt::ColumnChildMeta;
use crate::windowing::{Viewport, WindowMetrics, begin_window_frame, take_window_plan};
use gpui::{ListOffset, point, size};
use wings_ui::{direction, scale};

#[test]
fn scaled_column_needs_room_for_both_gutters_and_both_insets() {
    scale::set_interface_scale(1.25);
    let mut state = TranscriptState::default();
    for (policy, outer, inner) in [
        (ReadingWidth::Comfortable, 992., 920.),
        (ReadingWidth::Wide, 1232., 1160.),
    ] {
        state.reading_width = policy;
        let column = ReadingColumn::new(&state, Theme::dark());
        assert!(column.capped(px(outer - 0.25), 2.5).is_none());
        let cap = column.capped(px(outer), 2.5).unwrap();
        assert_eq!(cap.row_width, gpui::px(inner * 1.25));
    }
    state.reading_width = ReadingWidth::Full;
    assert!(
        ReadingColumn::new(&state, Theme::dark())
            .capped(px(1900.), 2.5)
            .is_none()
    );
    scale::set_interface_scale(1.0);
}

/// Feed the real plan a top-anchored column of equal-height slots. Only the second
/// frame has a trailing spacer before the always-measured last row.
fn paint(
    metrics: &WindowMetrics,
    state: &TranscriptState,
    width: f32,
    theme: Theme,
    scale: f32,
    child_width: f32,
    row_height: f32,
) -> bool {
    let viewport = Viewport {
        size: size(px(1120.), px(300.)),
        anchor: Some(ListOffset::default()),
    };
    let (_, _guard, _) = begin_window_frame(metrics, state, viewport);
    let plan = take_window_plan(false).0.unwrap();
    let slice = metrics.last_slice().unwrap();
    assert_eq!(slice.leading, 0.0);
    let mut children = Vec::new();
    let mut metas = Vec::new();
    let mut y = px(0.0);
    let mut add = |h, weight| {
        children.push(Bounds::new(point(px(0.), y), size(px(child_width), px(h))));
        metas.push(ColumnChildMeta::plain(weight));
        y += px(h);
    };
    for _ in slice.visible_start..slice.visible_end {
        add(row_height, 1);
    }
    if slice.trailing > 0. {
        add(slice.trailing, 0);
    }
    for _ in slice.unmeasured_start..slice.unmeasured_end {
        add(50., 1);
    }
    let vp = Bounds::new(point(px(0.), px(0.)), size(px(width), px(300.)));
    let cap = ReadingColumn::new(state, theme).capped(vp.size.width, scale);
    plan.record_prepaint(&children, &metas, None, None, vp, cap)
}

#[test]
fn partial_resize_retires_the_measurement_if_any_input_changed() {
    for change in [
        "none",
        "child",
        "height",
        "content",
        "theme",
        "device",
        "direction",
        "font size",
        "find",
    ] {
        let mut state = TranscriptState::default();
        for i in 0..40 {
            state.messages.push(TranscriptMessage {
                id: format!("row-{i}"),
                role: MessageRole::Assistant,
                content: format!("Step {i}"),
                ..Default::default()
            });
        }
        let metrics = WindowMetrics::new();
        assert!(!paint(
            &metrics,
            &state,
            1120.,
            Theme::dark(),
            1.,
            920.,
            50.
        ));
        assert_eq!(metrics.measured_len(), 40);
        let (mut theme, mut device, mut child, mut height) = (Theme::dark(), 1., 920., 50.);
        match change {
            "child" => child -= 1.,
            "height" => height += 12.,
            "content" => state.messages[0].content.push('!'),
            "theme" => theme = Theme::light(),
            "device" => device = 2.,
            "direction" => {
                direction::set_chosen(direction::TextDirection::Rtl);
            }
            "font size" => {
                scale::set_chat_text_percent(150);
            }
            "find" => state.find.open = true,
            "none" => (),
            _ => unreachable!(),
        }
        assert!(
            paint(&metrics, &state, 1000., theme, device, child, height),
            "{change}"
        );
        assert_eq!(metrics.is_empty(), change != "none", "{change}");
        assert!(metrics.take_needs_remeasure());
        assert!(!metrics.take_needs_remeasure());
        direction::set_chosen(direction::TextDirection::Auto);
        scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
    }
}
