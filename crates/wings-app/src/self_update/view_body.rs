//! Rendering helpers for plain release notes and the technical change list.
use gpui::{App, Div, ParentElement, StatefulInteractiveElement, Styled, div};
use serde_json::Value;
use wings_ui::{
    Theme,
    controls::{ButtonSize, ButtonVariant, button},
    faces,
    scale::px,
};

pub(super) fn short(value: &Value) -> &str {
    value.as_str().and_then(|s| s.get(..9)).unwrap_or("—")
}

pub(super) fn has_news(status: &Value) -> bool {
    status["news"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|s| s["items"].as_array().is_some_and(|i| !i.is_empty()))
    })
}

pub(super) fn change_count(status: &Value) -> usize {
    status["behind"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or_else(|| status["commits"].as_array().map_or(0, Vec::len))
}

pub(super) fn toggle_label(count: usize, expanded: bool) -> String {
    if expanded {
        format!("Hide all changes ({count})")
    } else {
        format!("Show all changes ({count})")
    }
}

pub(super) fn append_changes(
    mut container: Div,
    status: &Value,
    show_commits: bool,
    theme: &Theme,
    on_toggle: fn(&mut App),
) -> Div {
    let news_present = has_news(status);
    if news_present && let Some(sections) = status["news"].as_array() {
        for section in sections {
            let Some(items) = section["items"].as_array().filter(|i| !i.is_empty()) else {
                continue;
            };
            let date = section["date"].as_str().unwrap_or_default();
            let mut block = div().flex().flex_col().gap(px(4.)).pb(px(12.));
            if !date.is_empty() {
                let heading = match section["number"].as_u64() {
                    Some(n) => format!("Update {n} · {date}"),
                    None => date.to_owned(),
                };
                block = block.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.text_tertiary())
                        .child(heading),
                );
            }
            for item in items {
                let Some(text) = item.as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                block = block.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_none()
                                .text_color(theme.text_tertiary())
                                .child("•"),
                        )
                        .child(div().flex_1().min_w_0().child(text.to_owned())),
                );
            }
            container = container.child(block);
        }
        let rows = status["commits"].as_array().map_or(&[][..], Vec::as_slice);
        if !rows.is_empty() {
            let count = change_count(status).max(rows.len());
            let label = toggle_label(count, show_commits);
            container = container.child(
                div()
                    .flex()
                    .pb(px(if show_commits { 8. } else { 4. }))
                    .child(
                        button(
                            "wings-toggle-changes",
                            label,
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            theme,
                        )
                        .on_click(move |_, _, cx| on_toggle(cx)),
                    ),
            );
        }
    }

    if (!news_present || show_commits)
        && let Some(rows) = status["commits"].as_array()
    {
        for (idx, row) in rows.iter().enumerate() {
            let change = row["summary"].as_str().unwrap_or_default();
            let sha = short(&row["sha"]);
            let mut item = div()
                .flex()
                .items_start()
                .gap(px(10.))
                .py(px(7.))
                .child(
                    div()
                        .flex_none()
                        .font_family(faces::signal())
                        .text_size(px(12.))
                        .text_color(theme.text_tertiary())
                        .child(sha.to_owned()),
                )
                .child(div().flex_1().min_w_0().child(change.to_owned()));
            if idx + 1 < rows.len() {
                item = item.border_b_1().border_color(theme.border_floating());
            }
            container = container.child(item);
        }
    }
    container
}
