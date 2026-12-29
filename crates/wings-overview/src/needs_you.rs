//! GPUI section builder for the Portal Overview `Needs you` section
//! (`519585b:apps/desktop/src/app/redesign/overview-pane.tsx:561-576`,
//! `overview-pane.css:229-246, 525-582`).
//!
//! Hidden entirely when `state.needs_you` is empty so agents with no pending
//! approvals, clarify prompts, sudo prompts, or secret prompts remain unchanged.

use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, Div, ElementId, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Svg, Window, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::model::{
    ActionHandler, NeedsYouItem, OverviewAction, OverviewState, SECTION_NEEDS_YOU, on_click_action,
};
use crate::sections::{
    OVERVIEW_INSET_PX, OVERVIEW_ROW_MIN_HEIGHT_PX, SECTION_LABEL_LINE_HEIGHT_RATIO, overview_card,
};

/// Generated Portal icon for `Needs you` rows (`pixelarticons/warning-diamond`,
/// `519585b:apps/desktop/src/app/redesign/overview-pane.tsx:567`).
pub const NEEDS_YOU_ROW_ICON: Icon = Icon::Warning;

/// Heading string matching `overview-pane.tsx:563` (`"Needs you"`).
pub(crate) const NEEDS_YOU_HEADING_LABEL: &str = strings::SIDEBAR_ROW_STATUS_NEEDS_YOU;
/// Action button string matching `overview-pane.tsx:570` (`"Review"`).
pub(crate) const NEEDS_YOU_REVIEW_LABEL: &str = strings::SIDEBAR_REVIEW;
/// Vertical padding inside `.portal-overview-section-label` (`0.25rem` / `4px`).
const NEEDS_YOU_HEADING_PAD_Y_PX: f32 = 4.0;
/// Gap between heading and card in `.portal-overview-section` (`0.375rem` / `6px`).
const NEEDS_YOU_SECTION_GAP_PX: f32 = 6.0;
/// Gap between icon, label, and `Review` button in `.portal-overview-need` (`0.625rem` / `10px`).
const NEEDS_YOU_ROW_GAP_PX: f32 = 10.0;
/// Body label line-height matching `14px * 1.35 = 18.9px` rounded to `19px` (same as `sections.rs`).
const NEEDS_YOU_LABEL_LINE_HEIGHT_PX: f32 = 19.0;
/// Height of `.portal-overview-review` (`2rem` / `32px`).
const NEEDS_YOU_REVIEW_HEIGHT_PX: f32 = 32.0;
/// Horizontal padding of `.portal-overview-review` (`0.75rem` / `12px`).
const NEEDS_YOU_REVIEW_PAD_X_PX: f32 = 12.0;

/// Renders the Overview `Needs you` section when `state.shows_needs_you()` holds,
/// or `None` when no pending items wait on the user.
pub fn render_needs_you_section(
    state: &OverviewState,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Option<Div> {
    let handler: ActionHandler = Rc::new(on_action);
    render_needs_you_section_with_handler(state, theme, &handler).map(|el| {
        el.font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
    })
}

pub(crate) fn render_needs_you_section_with_handler(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    if !state.shows_needs_you() {
        return None;
    }

    Some(
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(NEEDS_YOU_SECTION_GAP_PX))
            .debug_selector(|| "overview-needs-section".to_owned())
            .child(render_needs_you_heading(theme))
            .when(!state.is_section_collapsed(SECTION_NEEDS_YOU), |el| {
                el.child(render_needs_you_card(&state.needs_you, theme, handler))
            }),
    )
}

pub(crate) fn render_needs_you_heading(theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .px(px(OVERVIEW_INSET_PX))
        .py(px(NEEDS_YOU_HEADING_PAD_Y_PX))
        .gap(px(NEEDS_YOU_SECTION_GAP_PX))
        .debug_selector(|| "overview-needs-heading".to_owned())
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .line_height(relative(SECTION_LABEL_LINE_HEIGHT_RATIO))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_quaternary())
                .child(NEEDS_YOU_HEADING_LABEL),
        )
}

/// Tracks duplicate raw keys within a single rendered slice so unique items
/// keep `ElementId::Name` and repeated keys receive a disjoint `NamedInteger`
/// occurrence suffix (never colliding with literal `#N`, `-N`, or `:N` keys).
#[derive(Default)]
pub(crate) struct StableIdScope {
    seen: HashMap<String, usize>,
}

impl StableIdScope {
    pub(crate) fn next(&mut self, key: &str) -> usize {
        if let Some(count) = self.seen.get_mut(key) {
            let occ = *count;
            *count = count.saturating_add(1);
            occ
        } else {
            self.seen.insert(key.to_owned(), 1);
            0
        }
    }
}

pub(crate) fn scoped_element_id(prefix: &str, key: &str, occurrence: usize) -> ElementId {
    let qualified = SharedString::from(format!("{prefix}:{key}"));
    if occurrence == 0 {
        ElementId::Name(qualified)
    } else {
        ElementId::named_usize(qualified, occurrence)
    }
}

pub(crate) fn needs_you_key(item: &NeedsYouItem) -> String {
    let (kind, id, target) = (item.kind.trim(), item.id.trim(), item.review_target());
    format!("{}:{kind}:{}:{id}:{target}", kind.len(), id.len())
}

pub(crate) fn render_needs_you_card(
    items: &[NeedsYouItem],
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let mut ids = StableIdScope::default();
    let mut card = overview_card(theme).debug_selector(|| "overview-needs-card".to_owned());
    for item in items {
        let occ = ids.next(&needs_you_key(item));
        card = card.child(render_needs_you_row(occ, item, theme, handler));
    }
    card
}

pub(crate) fn render_needs_you_row(
    occurrence: usize,
    item: &NeedsYouItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let key = needs_you_key(item);
    div()
        .id(scoped_element_id("overview-need-row", &key, occurrence))
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .min_h(px(OVERVIEW_ROW_MIN_HEIGHT_PX))
        .gap(px(NEEDS_YOU_ROW_GAP_PX))
        .debug_selector(|| "overview-need-row".to_owned())
        .child(render_needs_you_icon(theme))
        .child(render_needs_you_label(item, theme))
        .child(render_needs_you_review_button(
            occurrence, item, theme, handler,
        ))
}

pub(crate) fn render_needs_you_icon(theme: &Theme) -> Svg {
    icon(
        NEEDS_YOU_ROW_ICON,
        spacing::PORTAL_ICON_SIZE,
        theme.badge_warn_ink(),
    )
}

pub(crate) fn render_needs_you_label(item: &NeedsYouItem, theme: &Theme) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex_shrink(1.0)
        .truncate()
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(NEEDS_YOU_LABEL_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .child(wings_ui::one_line(item.display_title().to_owned()))
}

pub(crate) fn needs_you_review_action(item: &NeedsYouItem) -> Option<OverviewAction> {
    let target = item.review_target();
    (!target.is_empty()).then(|| OverviewAction::OpenNeedsYou(target.to_owned()))
}

pub(crate) fn render_needs_you_review_button(
    occurrence: usize,
    item: &NeedsYouItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.brand_hover();
    let key = needs_you_key(item);
    let mut button = div()
        .id(scoped_element_id("overview-need-review", &key, occurrence))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(NEEDS_YOU_REVIEW_HEIGHT_PX))
        .px(px(NEEDS_YOU_REVIEW_PAD_X_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.brand())
        .text_color(theme.text_on_brand())
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .debug_selector(|| "overview-need-review".to_owned())
        .child(NEEDS_YOU_REVIEW_LABEL);
    if let Some(action) = needs_you_review_action(item) {
        button = button
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(on_click_action(handler, action));
    } else {
        button = button.opacity(theme.opacity_disabled());
    }
    button
}

#[cfg(test)]
mod tests {
    use gpui::{
        AssetSource, CursorStyle, DefiniteLength, Element, IntoElement, Length, Overflow,
        TextOverflow,
    };
    use wings_ui::assets::{WingsAssets, icon_path};

    use super::*;

    fn sample_approval() -> NeedsYouItem {
        NeedsYouItem {
            id: "apr_rich_001".into(),
            kind: "approval".into(),
            title: "Run synthetic workspace unit tests to verify filter changes.".into(),
            subtitle: Some("cargo test --workspace".into()),
            session_id: "chat-rich".into(),
        }
    }

    #[test]
    fn empty_needs_you_omits_section_in_dark_and_light_themes() {
        let state = OverviewState::default();
        assert!(!state.shows_needs_you());
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        for theme in [Theme::dark(), Theme::light()] {
            assert!(render_needs_you_section(&state, &theme, |_, _, _| {}).is_none());
            assert!(render_needs_you_section_with_handler(&state, &theme, &handler).is_none());
            assert_eq!(Rc::strong_count(&handler), 1);
        }
    }

    #[test]
    fn non_empty_needs_you_matches_portal_geometry_copy_and_tokens() {
        assert_eq!(NEEDS_YOU_HEADING_LABEL, "Needs you");
        assert_eq!(NEEDS_YOU_REVIEW_LABEL, "Review");
        assert_eq!(NEEDS_YOU_ROW_ICON, Icon::Warning);
        assert_eq!(NEEDS_YOU_ROW_ICON.name(), "warning");

        // `.portal-overview-section-label` geometry: heading 24.25px (4 + 13*1.25 + 4)
        // + gap 6px + card 52px (8+36+8) = 82.25px.
        assert_eq!(SECTION_LABEL_LINE_HEIGHT_RATIO, 1.25);
        let label_line_h = font_size::PORTAL_TYPE_COMPACT_SIZE * SECTION_LABEL_LINE_HEIGHT_RATIO;
        let heading_h = 2.0 * NEEDS_YOU_HEADING_PAD_Y_PX + label_line_h;
        let card_h = 2.0 * spacing::PORTAL_CARD_PAD_BLOCK + OVERVIEW_ROW_MIN_HEIGHT_PX;
        assert_eq!(heading_h, 24.25);
        assert_eq!(card_h, 52.0);
        assert_eq!(heading_h + NEEDS_YOU_SECTION_GAP_PX + card_h, 82.25);

        let asset_path = icon_path(NEEDS_YOU_ROW_ICON);
        assert_eq!(asset_path.as_ref(), "icons/warning.svg");
        let loaded = WingsAssets::new()
            .load(asset_path.as_ref())
            .expect("asset load succeeds")
            .expect("warning icon asset resolves");
        assert_eq!(loaded.as_ref(), Icon::Warning.svg_bytes());

        let item = sample_approval();
        let state = OverviewState {
            needs_you: vec![
                item.clone(),
                NeedsYouItem {
                    id: "clr_001".into(),
                    kind: "clarify".into(),
                    title: "Choose rollout scope".into(),
                    subtitle: None,
                    session_id: "chat-rich".into(),
                },
            ],
            ..OverviewState::default()
        };
        assert!(state.shows_needs_you());

        for theme in [Theme::dark(), Theme::light()] {
            let handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut section = render_needs_you_section_with_handler(&state, &theme, &handler)
                .expect("non-empty needs_you renders section");
            assert_eq!(Rc::strong_count(&handler), 3);
            assert_eq!(
                section.style().gap.height,
                Some(DefiniteLength::Absolute(px(6.0).into()))
            );
            let _ = section.into_any_element();

            let mut heading = render_needs_you_heading(&theme);
            assert_eq!(heading.style().padding.left, Some(px(12.0).into()));
            assert_eq!(heading.style().padding.right, Some(px(12.0).into()));
            assert_eq!(heading.style().padding.top, Some(px(4.0).into()));
            assert_eq!(heading.style().padding.bottom, Some(px(4.0).into()));
            let _ = heading.into_any_element();

            let mut card = render_needs_you_card(&state.needs_you, &theme, &handler);
            assert_eq!(card.style().background, Some(theme.overview_card().into()));
            assert_eq!(card.style().padding.top, Some(px(8.0).into()));
            assert_eq!(card.style().padding.bottom, Some(px(8.0).into()));
            assert_eq!(card.style().padding.left, Some(px(12.0).into()));
            assert_eq!(card.style().padding.right, Some(px(12.0).into()));
            assert_eq!(card.style().corner_radii.top_left, Some(px(15.0).into()));
            assert_eq!(card.style().overflow.x, Some(Overflow::Hidden));
            let _ = card.into_any_element();

            let mut row = render_needs_you_row(0, &item, &theme, &handler);
            assert_eq!(row.style().min_size.height, Some(Length::from(px(36.0))));
            assert_eq!(
                row.style().gap.width,
                Some(DefiniteLength::Absolute(px(10.0).into()))
            );
            let _ = row.into_any_element();

            let mut glyph = render_needs_you_icon(&theme);
            assert_eq!(glyph.style().size.width, Some(px(16.0).into()));
            assert_eq!(glyph.style().size.height, Some(px(16.0).into()));
            assert_eq!(glyph.style().text.color, Some(theme.badge_warn_ink()));
            let _ = glyph.into_any_element();

            let mut label = render_needs_you_label(&item, &theme);
            assert_eq!(label.style().text.color, Some(theme.text_primary()));
            assert_eq!(label.style().text.font_size, Some(px(14.0).into()));
            assert_eq!(label.style().text.line_height, Some(px(19.0).into()));
            assert_eq!(label.style().text.font_weight, Some(Theme::weight_medium()));
            assert_eq!(
                label.style().text.text_overflow,
                Some(TextOverflow::Truncate("…".into()))
            );
            let _ = label.into_any_element();

            let btn_handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut button = render_needs_you_review_button(0, &item, &theme, &btn_handler);
            assert_eq!(Rc::strong_count(&btn_handler), 2);
            assert_eq!(button.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(button.style().opacity, None);
            assert_eq!(button.style().size.height, Some(px(32.0).into()));
            assert_eq!(button.style().padding.left, Some(px(12.0).into()));
            assert_eq!(button.style().padding.right, Some(px(12.0).into()));
            assert_eq!(button.style().corner_radii.top_left, Some(px(3.0).into()));
            assert_eq!(button.style().background, Some(theme.brand().into()));
            assert_eq!(button.style().text.color, Some(theme.text_on_brand()));
            assert_eq!(button.style().text.font_size, Some(px(14.0).into()));
            assert_eq!(button.style().text.line_height, Some(px(14.0).into()));
            assert_eq!(
                button.style().text.font_weight,
                Some(Theme::weight_medium())
            );
            drop(button);
            assert_eq!(Rc::strong_count(&btn_handler), 1);
        }
    }

    #[test]
    fn review_action_uses_session_id_and_ignores_blank_session_id() {
        let with_session = sample_approval();
        assert_eq!(
            needs_you_review_action(&with_session),
            Some(OverviewAction::OpenNeedsYou("chat-rich".into()))
        );

        let unscoped = NeedsYouItem {
            id: "apr_fallback".into(),
            session_id: "   ".into(),
            ..NeedsYouItem::default()
        };
        assert_eq!(needs_you_review_action(&unscoped), None);
        assert_eq!(needs_you_review_action(&NeedsYouItem::default()), None);

        for theme in [Theme::dark(), Theme::light()] {
            let handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut button = render_needs_you_review_button(0, &unscoped, &theme, &handler);
            assert_eq!(Rc::strong_count(&handler), 1);
            assert_eq!(button.style().mouse_cursor, None);
            assert_eq!(button.style().opacity, Some(theme.opacity_disabled()));
            assert_eq!(button.style().background, Some(theme.brand().into()));
            assert_eq!(button.style().text.color, Some(theme.text_on_brand()));
            // No hover handler attached on disabled Review button (debug_assert guard in GPUI).
            let _ = button.hover(|s| s).into_any_element();
        }
    }

    #[test]
    fn stable_element_ids_follow_items_and_disambiguate_duplicates() {
        use std::collections::HashSet;
        use wings_protocol::chat_items::{ArtifactKind, ChatItem, ChatItemsSummary};

        use crate::model::RoutineRowModel;
        use crate::sections::{
            render_item_row, render_items_section_with_handler, render_routine_row,
            render_routine_select, render_routine_toggle, render_routines_section_with_handler,
        };

        // Unique keys use ElementId::Name; duplicates use disjoint NamedInteger occurrences
        // that cannot collide with literal `#1`, `-1`, or `:1` keys.
        let mut scope = StableIdScope::default();
        let keys = ["r", "r", "r", "r#1", "r-1", "r:1", ""];
        let ids: Vec<ElementId> = keys
            .iter()
            .map(|k| scoped_element_id("overview-routine-row", k, scope.next(k)))
            .collect();
        assert_eq!(ids[0], ElementId::Name("overview-routine-row:r".into()));
        assert_eq!(ids[1], ElementId::named_usize("overview-routine-row:r", 1));
        assert_eq!(ids[2], ElementId::named_usize("overview-routine-row:r", 2));
        assert_eq!(ids[3], ElementId::Name("overview-routine-row:r#1".into()));
        assert_eq!(ids[4], ElementId::Name("overview-routine-row:r-1".into()));
        assert_eq!(ids[5], ElementId::Name("overview-routine-row:r:1".into()));
        assert_eq!(ids[6], ElementId::Name("overview-routine-row:".into()));
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());

        // `needs_you_key` isolates kind, id, and target (including colons and blank id).
        let mk_need = |kind: &str, id: &str, sid: &str| NeedsYouItem {
            id: id.into(),
            kind: kind.into(),
            title: "Prompt".into(),
            subtitle: None,
            session_id: sid.into(),
        };
        let need_cases = [
            mk_need("approval", "chat-1", "chat-1"),
            mk_need("clarify", "chat-1", "chat-1"),
            mk_need("approval", "chat-1", "chat-2"),
            mk_need("a:b", "c", "d"),
            mk_need("a", "b:c", "d"),
            mk_need("approval", "", "chat-1"),
            mk_need("approval", "", "chat-2"),
            mk_need("", "", ""),
        ];
        let need_keys: HashSet<String> = need_cases.iter().map(needs_you_key).collect();
        assert_eq!(need_keys.len(), need_cases.len());

        // Moving an item across list positions keeps its exact ElementId while distinct
        // items and duplicate occurrences remain distinct across all 6 interactive elements.
        let theme = Theme::dark();
        let handler: ActionHandler = Rc::new(|_, _, _| {});

        let n_a = &need_cases[0];
        let n_b = &need_cases[1];
        let before_need_b = {
            let mut s = StableIdScope::default();
            let _ = s.next(&needs_you_key(n_a));
            let occ = s.next(&needs_you_key(n_b));
            (
                Element::id(&render_needs_you_row(occ, n_b, &theme, &handler)),
                Element::id(&render_needs_you_review_button(occ, n_b, &theme, &handler)),
            )
        };
        let after_need_b = {
            let mut s = StableIdScope::default();
            let occ = s.next(&needs_you_key(n_b));
            (
                Element::id(&render_needs_you_row(occ, n_b, &theme, &handler)),
                Element::id(&render_needs_you_review_button(occ, n_b, &theme, &handler)),
            )
        };
        assert_eq!(before_need_b, after_need_b);
        assert_ne!(
            Element::id(&render_needs_you_row(0, n_a, &theme, &handler)),
            after_need_b.0
        );
        assert_ne!(
            Element::id(&render_needs_you_review_button(0, n_a, &theme, &handler)),
            after_need_b.1
        );
        assert_ne!(
            Element::id(&render_needs_you_row(0, n_a, &theme, &handler)),
            Element::id(&render_needs_you_row(1, n_a, &theme, &handler))
        );
        assert_ne!(
            Element::id(&render_needs_you_review_button(0, n_a, &theme, &handler)),
            Element::id(&render_needs_you_review_button(1, n_a, &theme, &handler))
        );

        let r_a = RoutineRowModel {
            id: "r-a".into(),
            name: "Alpha".into(),
            enabled: true,
            ..Default::default()
        };
        let r_b = RoutineRowModel {
            id: "r-b".into(),
            name: "Beta".into(),
            ..Default::default()
        };
        assert_eq!(
            Element::id(&render_routine_row(0, &r_a, &theme, &handler)),
            Some(ElementId::Name("overview-routine-row:r-a".into()))
        );
        assert_eq!(
            Element::id(&render_routine_select(0, &r_a, &theme, &handler)),
            Some(ElementId::Name("overview-routine-select:r-a".into()))
        );
        assert_eq!(
            Element::id(&render_routine_toggle(0, &r_a, &theme, &handler)),
            Some(ElementId::Name("overview-routine-toggle:r-a".into()))
        );
        assert_ne!(
            Element::id(&render_routine_row(0, &r_a, &theme, &handler)),
            Element::id(&render_routine_row(0, &r_b, &theme, &handler))
        );
        assert_ne!(
            Element::id(&render_routine_select(0, &r_a, &theme, &handler)),
            Element::id(&render_routine_select(0, &r_b, &theme, &handler))
        );
        assert_ne!(
            Element::id(&render_routine_toggle(0, &r_a, &theme, &handler)),
            Element::id(&render_routine_toggle(0, &r_b, &theme, &handler))
        );
        assert_eq!(
            Element::id(&render_routine_toggle(1, &r_a, &theme, &handler)),
            Some(ElementId::named_usize("overview-routine-toggle:r-a", 1))
        );

        let mk_item = |id: &str| ChatItem {
            id: id.into(),
            kind: ArtifactKind::File,
            value: "/tmp/a".into(),
            href: "/tmp/a".into(),
            label: "a".into(),
            badge: "TXT".into(),
            session_id: "s-1".into(),
            timestamp_ms: 1,
        };
        let (i_a, i_b) = (mk_item("i-a"), mk_item("i-b"));
        assert_eq!(
            Element::id(&render_item_row(0, &i_a, &theme, &handler)),
            Some(ElementId::Name("overview-item-row:i-a".into()))
        );
        assert_ne!(
            Element::id(&render_item_row(0, &i_a, &theme, &handler)),
            Element::id(&render_item_row(0, &i_b, &theme, &handler))
        );
        assert_eq!(
            Element::id(&render_item_row(1, &i_a, &theme, &handler)),
            Some(ElementId::named_usize("overview-item-row:i-a", 1))
        );

        // Slice builders accept duplicate IDs cleanly and attach every row's handlers.
        let dup_h: ActionHandler = Rc::new(|_, _, _| {});
        let _card = render_needs_you_card(&[n_a.clone(), n_a.clone()], &theme, &dup_h);
        assert_eq!(Rc::strong_count(&dup_h), 3);
        let dup_state = OverviewState {
            routines: vec![r_a.clone(), r_a],
            items: ChatItemsSummary {
                items: vec![i_a.clone(), i_a],
                file_count: 2,
                web_count: 0,
            },
            ..OverviewState::default()
        };
        let r_h: ActionHandler = Rc::new(|_, _, _| {});
        let _rs = render_routines_section_with_handler(&dup_state, &theme, &r_h);
        assert_eq!(Rc::strong_count(&r_h), 5); // caller + heading + add + 2 rows
        let i_h: ActionHandler = Rc::new(|_, _, _| {});
        let _is = render_items_section_with_handler(&dup_state, &theme, &i_h);
        assert_eq!(Rc::strong_count(&i_h), 3); // caller + 2 item rows

        // No positional `.id(("overview-*", idx))` tuple IDs remain in production builders.
        let needs_src = include_str!("needs_you.rs");
        let needs_prod = &needs_src[..needs_src.find("#[cfg(test)]").expect("cfg(test)")];
        let sections_src = include_str!("sections.rs");
        let forbidden = concat!(".id((", "\"overview-");
        assert!(!needs_prod.contains(forbidden));
        assert!(!sections_src.contains(forbidden));
    }

    #[test]
    fn routine_row_hovers_as_a_whole_and_its_children_take_the_clicks() {
        use crate::model::RoutineRowModel;
        use crate::sections::{render_routine_row, render_routine_select, render_routine_toggle};

        let routine = RoutineRowModel {
            id: "r-hover".into(),
            name: "Daily digest".into(),
            enabled: true,
            ..Default::default()
        };
        let hand = Some(CursorStyle::PointingHand);
        for theme in [Theme::dark(), Theme::light()] {
            let h_row: ActionHandler = Rc::new(|_, _, _| {});
            let mut row = render_routine_row(0, &routine, &theme, &h_row);
            assert_eq!(Rc::strong_count(&h_row), 3);
            assert_eq!(row.style().mouse_cursor, None);
            assert_eq!(row.style().background, None);
            assert_eq!(row.style().padding.left, Some(px(12.0).into()));
            assert_eq!(row.style().padding.right, Some(px(12.0).into()));
            let _ = row.into_any_element();

            let h_sel: ActionHandler = Rc::new(|_, _, _| {});
            let mut sel = render_routine_select(0, &routine, &theme, &h_sel);
            assert_eq!(Rc::strong_count(&h_sel), 2);
            assert_eq!(sel.style().mouse_cursor, hand);
            assert_eq!(sel.style().background, None);
            let _ = sel.into_any_element();

            let h_tog: ActionHandler = Rc::new(|_, _, _| {});
            let mut tog = render_routine_toggle(0, &routine, &theme, &h_tog);
            assert_eq!(Rc::strong_count(&h_tog), 2);
            assert_eq!(tog.style().mouse_cursor, hand);
            assert_eq!(tog.style().background, None);
            let _ = tog.into_any_element();
        }

        let src = include_str!("sections.rs");
        let sel_i = src.find("fn render_routine_select(").expect("select");
        let row_i = src.find("fn render_routine_row(").expect("row");
        let tog_i = src.find("fn render_routine_toggle(").expect("toggle");
        let end_i = src.find("pub fn render_items_section(").expect("items");
        assert!(src[sel_i..row_i].contains(".cursor_pointer()"));
        // The fill covers the whole card, not just the part left of the switch.
        assert!(!src[sel_i..row_i].contains(".hover("));
        assert!(!src[row_i..tog_i].contains(".cursor_pointer()"));
        assert!(src[row_i..tog_i].contains(".hover("));
        assert!(src[tog_i..end_i].contains(".cursor_pointer()"));
        assert!(src[tog_i..end_i].contains(".hover("));
    }

    #[test]
    fn collapsed_needs_you_keeps_heading_and_omits_card_handlers() {
        let mut state = OverviewState {
            needs_you: vec![sample_approval()],
            ..OverviewState::default()
        };
        let open_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _open = render_needs_you_section_with_handler(&state, &Theme::dark(), &open_handler)
            .expect("expanded section renders");
        assert_eq!(Rc::strong_count(&open_handler), 2);

        assert!(state.toggle_section(SECTION_NEEDS_YOU));
        let closed_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _closed =
            render_needs_you_section_with_handler(&state, &Theme::dark(), &closed_handler)
                .expect("collapsed section still renders heading");
        assert_eq!(Rc::strong_count(&closed_handler), 1);
    }
}
