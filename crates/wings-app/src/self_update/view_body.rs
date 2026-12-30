//! Rendering helpers for plain release notes and the technical change list.
use super::super::step::BuildStep;
use gpui::{
    App, Div, InteractiveElement, IntoElement, ParentElement, ScrollHandle,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use serde_json::Value;
use wings_transcript::scrollbar::{ScrollbarState, render_overlay_scrollbar};
use wings_ui::{
    Theme, anim,
    controls::{ButtonSize, ButtonVariant, button},
    faces,
    icon::spinner,
    scale::px,
};

const DISK_SPACE: &str = if cfg!(windows) {
    "6 GB"
} else if cfg!(target_os = "macos") {
    "8 GB"
} else {
    "8 GiB"
};

pub(super) struct OfferProps<'a> {
    pub(super) status: &'a Value,
    pub(super) step: &'a BuildStep,
    pub(super) elapsed_min: u64,
    pub(super) error: Option<&'a str>,
    pub(super) check_error: Option<&'a str>,
    pub(super) checking: bool,
    pub(super) confirming: bool,
    pub(super) restarting: bool,
    pub(super) building: bool,
    pub(super) canceling: bool,
    pub(super) ready: bool,
    pub(super) show_commits: bool,
    pub(super) show_log: bool,
    pub(super) public_build: bool,
    pub(super) installed: &'a str,
    pub(super) date: &'a str,
}

pub(super) struct OfferActions {
    pub(super) on_check: fn(&mut App),
    pub(super) on_build: fn(&mut App),
    pub(super) on_cancel: fn(&mut App),
    pub(super) on_restart: fn(&mut App),
    pub(super) on_log: fn(&mut App),
    pub(super) on_toggle: fn(&mut App),
}

pub(super) fn render_window(
    props: OfferProps<'_>,
    cb: OfferActions,
    scroll_handle: &ScrollHandle,
    scrollbar: &ScrollbarState,
    theme: &Theme,
) -> Div {
    let status = props.status;
    let mut actions = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.));
    if props.show_log {
        actions = actions.child(
            div()
                .mr_auto()
                .child(action_button("Open log", false, theme, cb.on_log)),
        );
    }
    let mut content = div().flex().flex_col().pt(px(10.)).pb(px(14.));
    let mut meta: Option<String> = None;
    let mut spinning = false;
    let title = if props.confirming || props.restarting {
        spinning = props.restarting;
        if props.confirming {
            "Waiting for confirmation or the update helper…".to_owned()
        } else {
            "Restarting to update…".to_owned()
        }
    } else if props.ready {
        content = content.child(div().pb(px(12.)).child(
            "Close other copies of Hermes Wings first. The updater waits up to 60 seconds for Wings to quit. It never forces a quit.",
        ));
        actions = actions.child(action_button(
            "Restart to update",
            true,
            theme,
            cb.on_restart,
        ));
        "Ready to restart".to_owned()
    } else if props.building {
        if props.canceling {
            "Canceling the update".to_owned()
        } else {
            actions = actions.child(action_button("Cancel", false, theme, cb.on_cancel));
            spinning = true;
            meta = props.step.meta(props.elapsed_min);
            props.step.display_label().to_owned()
        }
    } else if props.checking {
        spinning = true;
        "Checking for updates…".to_owned()
    } else {
        actions = actions.child(action_button("Check again", false, theme, cb.on_check));
        if status["updateAvailable"] == true {
            let unknown = status["behind"].is_null();
            let label = if unknown && !props.public_build {
                "Install public version"
            } else {
                "Update Hermes Wings"
            };
            actions = actions.child(action_button(label, true, theme, cb.on_build));
            offer_title(status)
        } else if status["updateAvailable"] == false {
            "Hermes Wings is up to date".to_owned()
        } else {
            "Check for updates".to_owned()
        }
    };
    if let Some(error) = props.error.or(props.check_error) {
        content = content.child(
            div()
                .text_color(theme.text_danger())
                .pb(px(12.))
                .child(error.to_owned()),
        );
    }
    if status["updateAvailable"] == true
        && !props.ready
        && !props.building
        && !props.checking
        && !props.confirming
        && !props.restarting
    {
        content = content.child(
            div()
                .text_color(theme.text_secondary())
                .pb(px(12.))
                .child(format!(
                    "Wings downloads the source and builds it on this computer (needs at least {DISK_SPACE} of free disk space; a previous update's cached build folder counts toward it). It can take 20 minutes or longer. You can keep working, and Wings asks before it restarts."
                )),
        );
    }
    if cfg!(target_os = "macos") && (props.ready || status["updateAvailable"] == true) {
        content = content.child(div().pb(px(12.)).child(
            "As with a manual install, macOS may ask again for microphone, notification or Keychain access after each update.",
        ));
    }
    content = content.child(append_changes(
        div().flex().flex_col(),
        status,
        props.show_commits,
        theme,
        cb.on_toggle,
    ));
    // Keep the scrollbar visible whenever the list overflows so more text is obvious.
    scrollbar.set_revealed(true);
    let scroll = div()
        .id("wings-changes")
        .track_scroll(scroll_handle)
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .flex_1()
        .min_h_0()
        .pr(px(14.))
        .child(content);
    let body = div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .border_t_1()
        .border_b_1()
        .border_color(theme.border_floating())
        .child(scroll)
        .child(render_overlay_scrollbar(scroll_handle, scrollbar, theme));
    let still = anim::is_paused();
    let status_line = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_w_0()
        .when(spinning, |el| {
            el.child(
                div()
                    .debug_selector(|| "wings-update-spinner".to_owned())
                    .flex_none()
                    .child(
                        div()
                            .when(still, |inner| {
                                inner.debug_selector(|| "wings-update-spinner-still".to_owned())
                            })
                            .child(spinner(14.0, theme.text_brand())),
                    ),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x(px(8.))
                .gap_y(px(2.))
                .child(div().text_size(px(16.)).child(title))
                .when_some(meta, |el, detail| {
                    el.child(
                        div()
                            .debug_selector(|| "wings-update-meta".to_owned())
                            .text_size(px(13.))
                            .text_color(theme.text_secondary())
                            .child(detail),
                    )
                }),
        );
    let latest = short(&status["targetSha"]);
    div()
        .size_full()
        .flex()
        .flex_col()
        .p(px(24.))
        .gap(px(14.))
        .bg(theme.elevated())
        .text_color(theme.text_primary())
        .font_family(faces::body())
        .text_size(px(14.))
        .line_height(px(20.))
        .child(div().flex_none().text_size(px(21.)).child("Hermes Wings"))
        .child(
            div()
                .flex_none()
                .text_color(theme.text_tertiary())
                .child(format!(
                    "Installed: {}  {}     Latest: {latest}",
                    props.installed, props.date
                )),
        )
        .child(status_line)
        .child(body)
        .child(actions)
}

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

pub(super) fn offer_title(status: &Value) -> String {
    if status["behind"].is_null() {
        return status["message"]
            .as_str()
            .unwrap_or("Installed version unknown. Showing the latest changes.")
            .to_owned();
    }
    match status["behind"].as_u64() {
        Some(1) => "A new version is available (1 change)".to_owned(),
        Some(n) if n > 1 => format!("A new version is available ({n} changes)"),
        _ => "A new version is available".to_owned(),
    }
}

pub(super) fn action_button(
    label: &'static str,
    primary: bool,
    theme: &Theme,
    action: fn(&mut App),
) -> impl IntoElement {
    let variant = if primary {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    };
    button(label, label, variant, ButtonSize::Lg, theme).on_click(move |_, _, cx| action(cx))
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
