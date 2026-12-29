//! Review tool layout: actions, scope switch, changed files, the open diff, and the commit bar.

use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, ClickEvent, Div, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, uniform_list,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_transcript::file_colors::CodeColors;
use wings_transcript::{TranscriptSelection, selection_panel};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;

use super::super::files::api::display_text;
use super::super::panel_sel::{self, LazyLineColors};
use super::super::view::{action_button, render_header, render_notice, text_button};
use super::super::{Cx, Ws, confirm, state};
use super::api::{Change, DiffLine, DiffScope, LineKind, Mutation};
use super::tree::{self, Row};
use super::{Selected, menu, ship};

const ROW_HEIGHT_PX: f32 = 24.0;
const INDENT_PX: f32 = 12.0;
const LINE_HEIGHT_PX: f32 = 18.0;

pub(crate) fn render(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> impl IntoElement {
    // GPUI remembers a press by ID. A replacement repository must not inherit
    // it, even when both have the same filename at the same position.
    div()
        .id((
            "review-opening",
            ws.browser_pane.tools.review.serial as usize,
        ))
        .size_full()
        .child(render_body(ws, theme, cx))
}

fn render_body(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let review = &ws.browser_pane.tools.review;
    let weak = cx.weak_entity();
    let mut pane = div()
        .debug_selector(|| "review-pane".to_owned())
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .on_key_down(move |event, _, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if confirm::handle_key(ws, event, cx) || event.keystroke.key != "escape" {
                    return;
                }
                let review = &mut state(ws).review;
                if review.menu.take().is_some()
                    || review.dismiss_selection()
                    || review.selected.take().is_some()
                {
                    cx.stop_propagation();
                    cx.notify();
                }
            });
        });
    if let Some(focus) = ws.browser_pane.tools.focus.as_ref() {
        pane = pane.track_focus(focus);
    }
    if review.turn.is_some() && review.repo.as_ref().is_none_or(Option::is_none) {
        let subtitle = format!(
            "{} · {} · {}",
            s::STATUS_STACK_CODING_SCOPE_LAST_TURN,
            s::ASSISTANT_TOOL_OUTPUT_ALT,
            s::ASSISTANT_APPROVAL_ACCESS_READ_ONLY
        );
        let pane = pane
            .child(render_header(
                s::STATUS_STACK_CODING_REVIEW,
                Some(subtitle.into()),
                vec![],
                theme,
            ))
            .children(render_turn(ws, theme, cx));
        if review.loading {
            return pane.child(render_notice(s::COMMON_LOADING, None, None, theme));
        }
        if let Some(reason) = &review.failed {
            return pane.child(render_notice(
                s::RIGHT_SIDEBAR_UNREADABLE_TITLE,
                Some(reason.clone().into()),
                None,
                theme,
            ));
        }
        return pane.children(
            review
                .selected
                .as_ref()
                .map(|shown| render_diff(ws, shown, theme, cx)),
        );
    }
    let no_repo = review.cwd.is_none() || (review.repo == Some(None) && !review.loading);
    if no_repo {
        let title = if review.cwd.is_none() {
            s::RIGHT_SIDEBAR_NO_PROJECT_OPEN
        } else {
            s::STATUS_STACK_CODING_NOT_REPO
        };
        return pane.child(render_notice(title, None, None, theme));
    }
    let pane = pane
        .child(render_title(ws, theme, cx))
        .children(render_turn(ws, theme, cx))
        .child(render_scopes(ws, theme, cx))
        .child(render_list(ws, theme, cx))
        .children(
            review
                .selected
                .as_ref()
                .map(|shown| render_diff(ws, shown, theme, cx)),
        )
        .children(ship::render(ws, theme, cx));
    menu::attach_menu(ws, pane, theme, cx)
}

fn render_title(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let panel = &ws.browser_pane.tools;
    let flat = panel.saved.review.flat;
    let serial = panel.review.serial;
    let files = &panel.review.files;
    let mut actions = Vec::new();
    if !files.is_empty() {
        let (glyph, label) = if flat {
            (Icon::Algorithm, s::STATUS_STACK_CODING_VIEW_AS_TREE)
        } else {
            (Icon::Bulletlist, s::STATUS_STACK_CODING_VIEW_AS_LIST)
        };
        actions.push(action_button(
            "review-layout",
            glyph,
            label,
            false,
            theme,
            cx,
            |ws, _, cx| super::toggle_layout(ws, cx),
        ));
    }
    if !files.is_empty() && panel.editable() {
        actions.push(action_button(
            "review-stage-all",
            Icon::Plus,
            s::STATUS_STACK_CODING_STAGE_ALL,
            false,
            theme,
            cx,
            super::guard(serial, |ws, _, cx| {
                super::mutate(ws, Mutation::Stage, None, cx)
            }),
        ));
        actions.push(action_button(
            "review-revert-all",
            Icon::Undo,
            s::STATUS_STACK_CODING_REVERT_ALL,
            false,
            theme,
            cx,
            super::guard(serial, |ws, window, cx| {
                super::ask_revert(ws, None, window, cx)
            }),
        ));
    }
    actions.push(action_button(
        "review-refresh",
        Icon::UpdatesSync,
        s::RIGHT_SIDEBAR_REFRESH_TREE,
        false,
        theme,
        cx,
        |ws, _, cx| super::refresh(ws, cx),
    ));
    let root = panel.review.turn.as_ref().and(panel.review.cwd.as_deref());
    render_header(
        s::STATUS_STACK_CODING_REVIEW,
        root.map(|r| super::super::view::short_path(r, ws.browser_pane.width_px - 156.0)),
        actions,
        theme,
    )
}

/// The turn remains navigable across repositories and files outside Git. The
/// repository list and its controls, below, only describe the named root.
fn render_turn(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Option<Div> {
    let review = &ws.browser_pane.tools.review;
    let turn = review.turn.as_ref()?;
    let edits = turn.edits.clone();
    let active = turn.active;
    let serial = review.serial;
    let count = edits.len();
    let theme = *theme;
    let list = cx.processor(move |_: &mut Ws, range: std::ops::Range<usize>, _, cx| {
        range
            .map(|i| {
                let weak = cx.weak_entity();
                let edit = &edits[i];
                let path = edit.path.replace('\\', "/");
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
                div()
                    .id(("turn-file", i))
                    .debug_selector(move || format!("turn-file-{i}"))
                    .w_full()
                    .h(px(ROW_HEIGHT_PX))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(6.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .cursor_pointer()
                    .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.text_secondary())
                    .when(active == Some(i), |row| row.bg(theme.selected()))
                    .hover(move |s| s.bg(theme.row_hover()))
                    .child(div().truncate().child(display_text(name, 512)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text_tertiary())
                            .child(display_text(dir, 512)),
                    )
                    .child(render_counts(
                        edit.added as u64,
                        edit.removed as u64,
                        &theme,
                    ))
                    .on_click(move |_, window, cx| {
                        let _ =
                            weak.update(cx, |ws, cx| super::turn::pick(ws, i, serial, window, cx));
                    })
            })
            .collect::<Vec<_>>()
    });
    Some(
        div().flex_none().mx(px(12.0)).mb(px(8.0)).child(
            uniform_list("turn-files", count, list)
                .w_full()
                .h(px(ROW_HEIGHT_PX * count.min(4) as f32)),
        ),
    )
}

fn render_scopes(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let current = ws.browser_pane.tools.review_scope();
    let mut row = div()
        .flex_none()
        .mx(px(16.0))
        .mb(px(8.0))
        .p(px(2.0))
        .flex()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.control());
    for scope in DiffScope::ALL {
        let (id, label) = match scope {
            DiffScope::Uncommitted => (
                "review-scope-uncommitted",
                s::STATUS_STACK_CODING_SCOPE_UNCOMMITTED,
            ),
            DiffScope::Branch => ("review-scope-branch", s::STATUS_STACK_CODING_SCOPE_BRANCH),
            DiffScope::LastTurn => ("review-scope-turn", s::STATUS_STACK_CODING_SCOPE_LAST_TURN),
        };
        let (weak, active) = (cx.weak_entity(), scope == current);
        row = row.child(
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .flex_1()
                .min_w_0()
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .cursor_pointer()
                .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                .text_color(if active {
                    theme.text_primary()
                } else {
                    theme.text_tertiary()
                })
                .when(active, |el| el.bg(theme.selected()))
                .child(div().truncate().child(label))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |ws, cx| super::set_scope(ws, scope, cx));
                }),
        );
    }
    row
}

fn render_list(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let panel = &ws.browser_pane.tools;
    let review = &panel.review;
    if let Some(e) = &review.failed {
        let retry = text_button(
            "review-retry",
            s::RIGHT_SIDEBAR_TRY_AGAIN,
            theme,
            cx,
            |ws, _, cx| super::refresh(ws, cx),
        );
        let body: SharedString = display_text(e, 300).into();
        let title = s::RIGHT_SIDEBAR_UNREADABLE_TITLE;
        return render_notice(title, Some(body), Some(retry), theme).into_any_element();
    }
    if review.files.is_empty() {
        let title = if review.loading {
            s::COMMON_LOADING
        } else {
            s::RIGHT_SIDEBAR_NO_DIFFS
        };
        return render_notice(title, None, None, theme).into_any_element();
    }
    let rows = if panel.saved.review.flat {
        tree::flat(&review.files)
    } else {
        tree::folders(&review.files, &review.closed)
    };
    let (count, theme) = (rows.len(), *theme);
    let list = cx.processor(move |ws: &mut Ws, range: std::ops::Range<usize>, _, cx| {
        range
            .filter_map(|i| rows.get(i))
            .map(|row| render_row(ws, row, &theme, cx))
            .collect::<Vec<_>>()
    });
    uniform_list("review-files", count, list)
        .track_scroll(&review.scroll)
        .debug_selector(|| "review-files".to_owned())
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
}

fn render_counts(added: u64, removed: u64, theme: &Theme) -> Div {
    let part = |sign: char, n: u64, ink: Hsla| {
        (n > 0).then(|| div().text_color(ink).child(format!("{sign}{n}")))
    };
    div()
        .flex_none()
        .flex()
        .gap(px(4.0))
        .font_family(FONT_MONO)
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .children(part('+', added, theme.diff_add_fg()))
        .children(part('-', removed, theme.diff_remove_fg()))
}

fn status_glyph(status: char, theme: &Theme) -> (Icon, Hsla) {
    match status {
        'A' | 'C' => (Icon::PlusBox, theme.status_success()),
        '?' => (Icon::PlusBox, theme.text_tertiary()),
        'D' => (Icon::MinusBox, theme.status_danger()),
        'R' => (Icon::ArrowRightBox, theme.status_info()),
        'U' => (Icon::Warning, theme.status_danger()),
        _ => (Icon::Stop, theme.status_warning()),
    }
}

fn render_row(ws: &Ws, row: &Row, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let review = &ws.browser_pane.tools.review;
    let change = row.file.and_then(|i| review.files.get(i)).cloned();
    let selected = review.selected.as_ref();
    let active = change
        .as_ref()
        .is_some_and(|c| selected.is_some_and(|q| q.change.path == c.path));
    let (glyph, tint) = match &change {
        Some(change) => status_glyph(change.status, theme),
        None => (Icon::Folder, theme.text_tertiary()),
    };
    let editable = ws.browser_pane.tools.editable();
    let (hover, selector) = (theme.row_hover(), format!("review-row-{}", row.name));
    let row_id = SharedString::from(format!("review-row:{}", row.id));
    let group = SharedString::new_static("review-row");
    let name = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .child(display_text(&row.name, 512)),
        )
        .when(!row.dir.is_empty(), |el| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
                    .text_color(theme.text_tertiary())
                    .child(display_text(&row.dir, 512)),
            )
        });
    let base = div()
        .id(row_id)
        .group(group.clone())
        .debug_selector(move || selector.clone())
        .h(px(ROW_HEIGHT_PX))
        .w_full()
        .pl(px(10.0 + INDENT_PX * row.depth as f32))
        .pr(px(6.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(if active {
            theme.text_primary()
        } else {
            theme.text_secondary()
        })
        .cursor_pointer()
        .when(active, |el| el.bg(theme.selected()))
        .when(!active, |el| el.hover(move |st| st.bg(hover)))
        .child(icon(glyph, 12.0, tint))
        .child(name);
    let Some(change) = change else {
        let (weak, id) = (cx.weak_entity(), row.id.clone());
        let base = base
            .when(!row.open, |el| {
                el.child(render_counts(row.added, row.removed, theme))
            })
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |ws, cx| super::toggle_folder(ws, &id, cx));
            });
        return gutter(base);
    };
    let staged_dot = change.staged.then(|| {
        div()
            .debug_selector(|| "review-staged".to_owned())
            .flex_none()
            .size(px(6.0))
            .rounded_full()
            .bg(theme.status_success())
    });
    let serial = review.serial;
    let actions = editable.then(|| render_row_actions(serial, &change, &group, theme, cx));
    let (weak, weak_menu, right) = (cx.weak_entity(), cx.weak_entity(), change.clone());
    let base = base
        .children(actions)
        .child(render_counts(row.added, row.removed, theme))
        .children(staged_dot)
        .on_click(move |event: &ClickEvent, window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if !super::current(ws, serial, cx) {
                    return;
                }
                if let Some(focus) = state(ws).focus.clone() {
                    window.focus(&focus, cx);
                }
                if event.click_count() == 2 {
                    super::open_file(ws, &change, window, cx);
                } else {
                    super::select(ws, change.clone(), cx);
                }
            });
        })
        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
            cx.stop_propagation();
            let _ = weak_menu.update(cx, |ws, cx| {
                if super::current(ws, serial, cx) {
                    menu::open(ws, right.clone(), event.position, cx)
                }
            });
        });
    gutter(base)
}

/// The list gives each item its width, so the space beside a row goes around it.
fn gutter(row: impl IntoElement) -> AnyElement {
    div().w_full().px(px(8.0)).child(row).into_any_element()
}

fn render_row_actions(
    serial: u64,
    change: &Change,
    group: &SharedString,
    theme: &Theme,
    cx: &Cx<'_>,
) -> Div {
    let (glyph, label) = if change.staged {
        (Icon::Close, s::STATUS_STACK_CODING_UNSTAGE)
    } else {
        (Icon::Plus, s::STATUS_STACK_CODING_STAGE)
    };
    let (stage, path) = (change.clone(), change.path.clone());
    div()
        .flex_none()
        .flex()
        .opacity(0.0)
        .group_hover(group.clone(), |st| st.opacity(1.0))
        .child(action_button(
            "review-row-stage",
            glyph,
            label,
            false,
            theme,
            cx,
            super::guard(serial, move |ws, _, cx| {
                super::toggle_staged(ws, &stage, cx)
            }),
        ))
        .child(action_button(
            "review-row-revert",
            Icon::Undo,
            s::STATUS_STACK_CODING_REVERT,
            false,
            theme,
            cx,
            super::guard(serial, move |ws, window, cx| {
                super::ask_revert(ws, Some(path.clone()), window, cx)
            }),
        ))
}

fn render_diff(ws: &Ws, shown: &Selected, theme: &Theme, cx: &Cx<'_>) -> Div {
    let change = &shown.change;
    let editable = ws.browser_pane.tools.editable();
    let stage = editable.then(|| {
        let (glyph, label) = if change.staged {
            (Icon::Close, s::STATUS_STACK_CODING_UNSTAGE)
        } else {
            (Icon::Plus, s::STATUS_STACK_CODING_STAGE)
        };
        let change = change.clone();
        action_button(
            "review-diff-stage",
            glyph,
            label,
            false,
            theme,
            cx,
            super::guard(ws.browser_pane.tools.review.serial, move |ws, _, cx| {
                super::toggle_staged(ws, &change, cx)
            }),
        )
    });
    let bar = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(4.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(FONT_MONO)
                .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
                .text_color(theme.text_secondary())
                .child(display_text(&change.path, 1_024)),
        )
        .child(render_counts(change.added, change.removed, theme))
        .children(stage)
        .child(action_button(
            "review-diff-close",
            Icon::Close,
            s::STATUS_STACK_CODING_CLOSE,
            false,
            theme,
            cx,
            |ws, _, cx| super::clear_selection(ws, cx),
        ));
    let body = match &shown.lines {
        None => render_notice(s::COMMON_LOADING, None, None, theme).into_any_element(),
        Some(lines) if lines.is_empty() => {
            render_notice(s::STATUS_STACK_CODING_NO_DIFF, None, None, theme).into_any_element()
        }
        Some(lines) => render_lines(shown, Arc::clone(lines), theme, cx).into_any_element(),
    };
    div()
        .debug_selector(|| "review-diff".to_owned())
        .flex_grow(2.0)
        .flex_shrink(1.0)
        .flex_basis(px(0.0))
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(theme.border_divider())
        .child(bar)
        .child(body)
}

#[cfg(test)]
thread_local! {
    pub(super) static DIFF_ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static DIFF_WIDEST_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn render_lines(shown: &Selected, lines: Arc<Vec<DiffLine>>, theme: &Theme, cx: &Cx<'_>) -> Div {
    let theme = *theme;
    let widest = shown.widest;
    let colors = Rc::clone(&shown.colors);
    let selection = shown.selection.clone();
    selection.set_scroll_handle(Some(shown.scroll.0.borrow().base_handle.clone()));
    let row_sel = selection.clone();
    let list = uniform_list("review-diff-lines", lines.len(), move |range, _, _| {
        #[cfg(test)]
        DIFF_ROWS_BUILT.with(|c| c.set(c.get() + range.len()));
        range
            .map(|i| render_line(i, &lines[i], &colors, &row_sel, &theme))
            .collect()
    })
    .track_scroll(&shown.scroll)
    .with_width_from_item(widest)
    .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
    .debug_selector(|| "review-diff-lines".to_owned())
    .size_full()
    .font_family(FONT_MONO)
    .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
    .line_height(px(LINE_HEIGHT_PX));
    let handler = panel_sel::action_handler(cx.weak_entity(), |ws| {
        ws.browser_pane.tools.review.selected_text()
    });
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(selection_panel::host(list, selection, theme, handler))
}

fn render_line(
    index: usize,
    line: &DiffLine,
    colors: &LazyLineColors,
    selection: &TranscriptSelection,
    theme: &Theme,
) -> Div {
    let (sign, ink, fill) = match line.kind {
        LineKind::Added => ("+", theme.diff_add_fg(), Some(theme.diff_add_bg())),
        LineKind::Removed => ("-", theme.diff_remove_fg(), Some(theme.diff_remove_bg())),
        LineKind::Context => (" ", theme.text_secondary(), None),
        LineKind::Hunk => ("", theme.text_tertiary(), None),
    };
    let (code_ink, spans) = if line.kind != LineKind::Hunk && colors.is_colored() {
        (
            CodeColors::ink(theme),
            colors.spans_for(index, &line.text, theme),
        )
    } else {
        (ink, Vec::new())
    };
    let raw = SharedString::from(line.text.clone());
    let content = selection_panel::line(selection, index, raw, spans, theme);
    let number = line.number.map(|n| n.to_string()).unwrap_or_default();
    div()
        .h(px(LINE_HEIGHT_PX))
        .min_w_full()
        .flex()
        .whitespace_nowrap()
        .when_some(fill, |el, fill| el.bg(fill))
        .child(
            div()
                .flex_none()
                .w(px(40.0))
                .pr(px(6.0))
                .text_right()
                .text_color(theme.text_quaternary())
                .child(number),
        )
        .child(div().flex_none().w(px(12.0)).text_color(ink).child(sign))
        .child(
            div()
                .debug_selector(move || format!("review-diff-line-{index}"))
                .pr(px(12.0))
                .text_color(code_ink)
                .child(content),
        )
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn diff_status_glyphs_match_review_file_tree() {
        let theme = Theme::dark();
        assert_eq!(status_glyph('A', &theme).0, Icon::PlusBox);
        assert_eq!(status_glyph('C', &theme).0, Icon::PlusBox);
        assert_eq!(status_glyph('?', &theme).0, Icon::PlusBox);
        assert_eq!(status_glyph('D', &theme).0, Icon::MinusBox);
        assert_eq!(status_glyph('R', &theme).0, Icon::ArrowRightBox);
        assert_eq!(status_glyph('U', &theme).0, Icon::Warning);
        assert_eq!(status_glyph('M', &theme).0, Icon::Stop);
    }
}
