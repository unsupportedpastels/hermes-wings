use std::rc::Rc;

use gpui::{IntoElement, SharedString, Styled, TextAlign, WhiteSpace, px, relative};
use wings_i18n::generated::strings;
use wings_tokens::generated::spacing;
use wings_ui::Theme;

use super::*;
use crate::model::{ChatRowModel, SessionDotState, SidebarActionHandler};
use crate::rows::{chat_row_inline_padding, render_chat_row_with_handler};

#[test]
fn timestamp_tooltip_keeps_the_pinned_label_width_relative_to_the_row() {
    set_time_tooltip_formatter(|t| t.to_string());
    let row = ChatRowModel {
        id: "pinned-chat".into(),
        agent_label: Some("primary-agent".into()),
        relative_time: "30m".into(),
        updated_at_bits: 1_797_550_200_f64.to_bits(),
        pinned: true,
        ..Default::default()
    };
    let theme = Theme::dark();
    let label = render_row_meta(
        row.agent_label.as_deref(),
        &row.relative_time,
        "sidebar-row".into(),
        &theme,
    );
    let mut tipped = tip_meta(label, &row, &theme);
    assert_eq!(tipped.style().max_size.width, Some(relative(0.5).into()));
}

#[test]
fn pinned_row_truncation_width_and_meta_pair_gap() {
    use wings_ui::tracked_text::{layout_inline_tail as tail, truncate_tracked_text as trunc};
    assert_eq!(ROW_META_GAP_PX, 6.0);
    assert!((ROW_META_PAIR_GAP_PX - 6.12).abs() < 1e-6);
    assert_eq!(chat_row_inline_padding("pinned", false, 0), (11.0, 11.0));
    assert_eq!(chat_row_inline_padding("pinned", true, 0), (9.0, 9.0));
    let old = tail(84.048, 2.544, 26.22, ROW_META_GAP_PX, 24.0).0;
    let new = tail(84.048, 2.544, 26.22, ROW_META_PAIR_GAP_PX, 24.0).0;
    let m1h = tail(84.36, 2.544, 14.64, ROW_META_PAIR_GAP_PX, 24.0).0;
    assert_eq!((old.ceil(), new.ceil(), m1h.ceil()), (125.0, 126.0, 124.0));
    let w = |s: &str| match s {
        "Design token audit" | "Design token aud…" => 124.348,
        "Design token au…" => 115.682,
        "Snapshot pag…" => 102.452,
        "Snapshot pa…" => 94.038,
        "Fixture seed notes" => 121.478,
        _ => (s.chars().count() as f32) * 8.0,
    };
    let r5 = "Snapshot pagination edge cases";
    for (s, lim, want, cut) in [
        ("Design token audit", 124.0, "Design token au…", true),
        (r5, 102.0, "Snapshot pa…", true),
        ("Fixture seed notes", 123.0, "Fixture seed notes", false),
    ] {
        assert_eq!(trunc(s, lim, "…", &w), (want.into(), cut));
    }
    assert_eq!(ROW_META_PAIR_TIME_MIN_W_PX, 0.0);
    let (_, [lead_x, sep_x, tail_x]) = tail(
        42.0,
        2.5,
        14.0,
        ROW_META_PAIR_GAP_PX,
        ROW_META_PAIR_TIME_MIN_W_PX,
    );
    assert_eq!(lead_x, 0.0);
    assert!(((sep_x - 42.0) - (tail_x - (sep_x + 2.5))).abs() < 1e-5);
    assert_eq!(
        resolve_trailing_meta(Some("Hermes"), " 2d ", None),
        TrailingMeta::Pair("Hermes", "2d")
    );
    let meta_src = include_str!("row_meta.rs");
    let rows_src = include_str!("rows.rs");
    assert!(meta_src.contains("ROW_META_PAIR_GAP_PX"));
    assert!(meta_src.contains("ROW_META_PAIR_TIME_MIN_W_PX,\n"));
    assert!(rows_src.contains("TrackedDisplayText::new(row.display_title().to_owned(), 0.0)"));
}

#[test]
fn live_status_resolves_label_and_tone_for_every_dot_state() {
    let cases = [
        (
            SessionDotState::Working,
            false,
            None,
            Some((strings::SIDEBAR_ROW_STATUS_WORKING, RowMetaTone::Brand)),
        ),
        (
            SessionDotState::Stalled,
            false,
            None,
            Some((strings::SIDEBAR_ROW_STATUS_WORKING, RowMetaTone::Brand)),
        ),
        (
            SessionDotState::Delegating,
            false,
            Some("1 subagent"),
            Some(("1 subagent", RowMetaTone::Brand)),
        ),
        (
            SessionDotState::Delegating,
            false,
            Some("3 subagents"),
            Some(("3 subagents", RowMetaTone::Brand)),
        ),
        (
            SessionDotState::Delegating,
            false,
            None,
            Some((strings::SIDEBAR_ROW_STATUS_WORKING, RowMetaTone::Brand)),
        ),
        (
            SessionDotState::Background,
            false,
            None,
            Some((strings::SIDEBAR_ROW_STATUS_WORKING, RowMetaTone::Brand)),
        ),
        (
            SessionDotState::Idle,
            true,
            None,
            Some((strings::SIDEBAR_ROW_STATUS_WORKING, RowMetaTone::Brand)),
        ),
        (
            SessionDotState::NeedsInput,
            false,
            None,
            Some((
                strings::SIDEBAR_ROW_STATUS_NEEDS_INPUT,
                RowMetaTone::Attention,
            )),
        ),
        (SessionDotState::Idle, false, None, None),
        (SessionDotState::Unread, false, None, None),
        (SessionDotState::Draft, false, None, None),
        // Custom status_label on an idle row must not turn it into a live meta badge.
        (SessionDotState::Idle, false, Some("stale"), None),
    ];
    for (dot_state, is_background_job, status_label, want) in cases {
        let row = ChatRowModel {
            id: "s-1".into(),
            title: "Thread".into(),
            dot_state,
            is_background_job,
            status_label: status_label.map(str::to_owned),
            ..ChatRowModel::default()
        };
        let got = resolve_row_meta_status(&row).map(|s| (s.label, s.tone));
        assert_eq!(got, want, "dot={dot_state:?} bg={is_background_job}");
    }
}

#[test]
fn live_status_suppresses_pinned_agent_and_time_without_time_min_width() {
    let live = RowMetaStatus {
        label: "3 subagents",
        tone: RowMetaTone::Brand,
    };
    assert_eq!(
        resolve_trailing_meta(Some("Hermes"), "30m", Some(live)),
        TrailingMeta::Status(live)
    );
    assert_eq!(
        resolve_trailing_meta(Some("Hermes"), "", Some(live)),
        TrailingMeta::Status(live)
    );
    assert_eq!(
        resolve_trailing_meta(None, "", Some(live)),
        TrailingMeta::Status(live)
    );
    assert_eq!(
        resolve_trailing_meta(Some("Hermes"), "30m", None),
        TrailingMeta::Pair("Hermes", "30m")
    );
    assert_eq!(
        resolve_trailing_meta(Some("Hermes"), "  ", None),
        TrailingMeta::Agent("Hermes")
    );
    assert_eq!(
        resolve_trailing_meta(None, "30m", None),
        TrailingMeta::Time("30m")
    );
    assert_eq!(resolve_trailing_meta(None, "", None), TrailingMeta::Empty);

    let group = SharedString::new_static("sidebar-row");
    for theme in [Theme::dark(), Theme::light()] {
        for (tone, want_color) in [
            (RowMetaTone::Brand, theme.text_brand()),
            (RowMetaTone::Attention, theme.status_warning()),
            (RowMetaTone::Muted, theme.sidebar_meta()),
        ] {
            let status = RowMetaStatus {
                label: "Working",
                tone,
            };
            let mut seg = render_row_meta_status(status, &theme);
            let s = seg.style();
            assert_eq!(s.text.color, Some(want_color));
            // The title gives way, never the label: "10 subagents" cut short is another number.
            assert_eq!(s.flex_shrink, Some(0.0));
            assert_ne!(s.min_size.width, Some(px(ROW_META_TIME_MIN_W_PX).into()));
            assert_eq!(s.text.white_space, Some(WhiteSpace::Nowrap));
            assert_eq!(s.text.text_overflow, None);
            assert_eq!(s.text.text_align, Some(TextAlign::Right));
            drop(seg.into_any_element());

            let mut container = render_row_meta_with_status(
                Some("Hermes"),
                "1h",
                Some(status),
                group.clone(),
                &theme,
            );
            assert_eq!(container.style().text.color, Some(want_color));
            assert_eq!(container.style().max_size.width, None);
            drop(container.into_any_element());
        }

        let mut idle =
            render_row_meta_with_status(Some("Hermes"), "1h", None, group.clone(), &theme);
        assert_eq!(idle.style().text.color, Some(theme.sidebar_meta()));
        assert_eq!(idle.style().max_size.width, Some(relative(0.5).into()));
        drop(idle.into_any_element());
    }
}

#[test]
fn live_pinned_and_chat_rows_stay_single_line_and_keep_pin_height() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let rows_src = include_str!("rows.rs");
    let fn_start = rows_src
        .find("pub(crate) fn render_chat_row_with_handler")
        .expect("render_chat_row_with_handler");
    let fn_end = rows_src[fn_start..]
        .find("/// Renders a parent chat row")
        .expect("render_branch_cluster");
    let body = &rows_src[fn_start..fn_start + fn_end];
    assert!(
        !body.contains("flex_col()"),
        "chat row title must remain single-line without a stacked flex_col caption"
    );
    assert!(
        !body.contains("secondary_caption"),
        "chat row must not stack secondary_caption under the title"
    );

    for theme in [Theme::dark(), Theme::light()] {
        for (dot_state, status_label) in [
            (SessionDotState::Working, None),
            (SessionDotState::Delegating, Some("3 subagents")),
            (SessionDotState::NeedsInput, None),
            (SessionDotState::Background, None),
        ] {
            let row = ChatRowModel {
                id: "live-1".into(),
                title: "Active thread".into(),
                relative_time: "2m".into(),
                dot_state,
                pinned: true,
                agent_label: Some("Hermes".into()),
                status_label: status_label.map(str::to_owned),
                ..ChatRowModel::default()
            };
            let mut pin_el =
                render_chat_row_with_handler(&row, "pinned", 0, 0, false, &theme, &handler);
            assert_eq!(
                pin_el.style().min_size.height,
                Some(px(spacing::PORTAL_SIDEBAR_PIN_ROW).into())
            );
            drop(pin_el.into_any_element());

            let mut chat_el =
                render_chat_row_with_handler(&row, "cluster-parent", 0, 0, false, &theme, &handler);
            assert_eq!(
                chat_el.style().min_size.height,
                Some(px(spacing::PORTAL_SIDEBAR_CHAT_ROW).into())
            );
            drop(chat_el.into_any_element());

            let mut branch_row = row.clone();
            branch_row.is_branch_child = true;
            let mut branch_el =
                render_chat_row_with_handler(&branch_row, "pinned", 1, 0, true, &theme, &handler);
            assert_eq!(
                branch_el.style().min_size.height,
                Some(px(spacing::PORTAL_SIDEBAR_BRANCH_ROW).into())
            );
            drop(branch_el.into_any_element());
        }
    }
}
