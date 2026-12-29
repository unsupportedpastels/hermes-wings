//! Read-only prompt-cache report. The shell never keeps a second copy of the chat's counts.
use gpui::{InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div, relative};
use wings_i18n::{generated::strings as s, text};
use wings_tokens::generated::font_size;
use wings_ui::{
    Theme,
    menu::{menu_heading, menu_separator},
    scale::px,
};

use crate::model::{CacheMiss, StatusBarModel};
use crate::status_bar::status_bar_items::prompt_cache_glyph;
use crate::status_chip::{miss_reason, miss_unreported};

fn tokens(n: u64) -> String {
    let mut digits = n.to_string();
    for at in (1..digits.len()).rev().skip(2).step_by(3) {
        digits.insert(at, ',');
    }
    digits
}

fn counts(key: &str, expected: u64, surprises: u64) -> String {
    text(
        key,
        &[
            ("expected", &expected.to_string()),
            ("surprises", &surprises.to_string()),
        ],
    )
}

fn details(miss: &CacheMiss, at: &str) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    if miss.observed == "unreported" {
        rows.push(("prompt-cache-unreported", miss_unreported(miss).to_owned()));
    }
    if let Some(last) = &miss.last {
        let mut why = miss_reason(last);
        if let Some(first) = why.chars().next() {
            why.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
        }
        if !at.is_empty() {
            if !why.is_empty() {
                why.push_str(" · ");
            }
            why.push_str(at);
        }
        rows.push(("prompt-cache-miss-last", why));
        let written = last.write_tokens.map(tokens);
        let written = written
            .as_deref()
            .unwrap_or(s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_WRITE_UNKNOWN);
        rows.push((
            "prompt-cache-miss-tokens",
            text(
                "shell.statusbar.promptCache.missLastTokens",
                &[("read", &tokens(last.read_tokens)), ("written", written)],
            ),
        ));
    } else if miss.observed != "unreported" {
        rows.push((
            "prompt-cache-miss-none",
            s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_NONE.into(),
        ));
    }
    if miss.expected > 0 || miss.surprises > 0 || miss.observed != "unreported" {
        rows.push((
            "prompt-cache-miss-counts",
            counts(
                "shell.statusbar.promptCache.missCounts",
                miss.expected,
                miss.surprises,
            ),
        ));
    }
    for (id, key, n) in [
        (
            "prompt-cache-miss-written",
            "shell.statusbar.promptCache.missWritten",
            miss.written_tokens,
        ),
        (
            "prompt-cache-miss-estimate",
            "shell.statusbar.promptCache.missRecached",
            miss.recached_tokens,
        ),
    ] {
        if n > 0 {
            rows.push((id, text(key, &[("tokens", &tokens(n))])));
        }
    }
    if let Some(child) = &miss.children {
        rows.push((
            "prompt-cache-miss-children",
            counts(
                "shell.statusbar.promptCache.missChildren",
                child.expected,
                child.surprises,
            ),
        ));
    }
    rows
}

pub(super) fn render(
    bar: &StatusBarModel,
    miss: &CacheMiss,
    menu: &super::ChipMenu,
    height: f32,
    theme: &Theme,
) -> impl gpui::IntoElement {
    let line = |id: &'static str, words: String| {
        let color = if id == "prompt-cache-miss-last" {
            theme.text_primary()
        } else {
            theme.text_tertiary()
        };
        div()
            .debug_selector(move || id.to_owned())
            .px(px(8.))
            .py(px(4.))
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(relative(super::DETAIL_LINE))
            .text_color(color)
            .child(words)
    };
    let state = if bar.cache_live {
        menu.cache_until.as_deref().map_or_else(
            || {
                bar.prompt_cache_label
                    .clone()
                    .unwrap_or_else(|| s::SHELL_STATUSBAR_PROMPT_CACHE_LIVE.into())
            },
            |until| text("shell.statusbar.promptCache.liveTitle", &[("until", until)]),
        )
    } else if prompt_cache_glyph(bar).is_none() {
        s::SHELL_STATUSBAR_PROMPT_CACHE_UNKNOWN_TITLE.into()
    } else {
        s::SHELL_STATUSBAR_PROMPT_CACHE_COLD_TITLE.into()
    };
    let scope = if miss.scope == "child" {
        s::SHELL_STATUSBAR_PROMPT_CACHE_SCOPE_CHILD
    } else {
        s::SHELL_STATUSBAR_PROMPT_CACHE_SCOPE_MAIN
    };
    div()
        .id("prompt-cache-details")
        .max_h(px(height))
        .overflow_y_scroll()
        .child(menu_heading(
            s::SHELL_STATUSBAR_PROMPT_CACHE_TOGGLE.to_uppercase(),
            theme,
        ))
        .child(line("prompt-cache-state", state))
        .child(menu_separator(theme))
        .child(menu_heading(
            s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_HEADING.to_uppercase(),
            theme,
        ))
        .children(
            details(miss, menu.cache_at.as_deref().unwrap_or_default())
                .into_iter()
                .map(|(id, words)| line(id, words)),
        )
        .child(menu_separator(theme))
        .child(line("prompt-cache-miss-scope", scope.into()))
}
#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::core::status::{CacheMissChildren, CacheMissReport};

    #[test]
    fn details_keep_unknown_writes_separate_from_the_estimate() {
        let mut miss = CacheMiss {
            observed: "unreported".into(),
            expected: 1,
            surprises: 2,
            written_tokens: 12345,
            recached_tokens: 2000000,
            children: Some(CacheMissChildren {
                surprises: 4,
                ..Default::default()
            }),
            last: Some(CacheMissReport {
                cause: "tools_changed".into(),
                confidence: "likely".into(),
                read_tokens: 1000,
                ..Default::default()
            }),
            ..Default::default()
        };
        let words = |m: &CacheMiss| {
            details(m, "14:55")
                .into_iter()
                .map(|(_, s)| s)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            words(&miss),
            [
                "The latest reply didn't report cache reads.",
                "Tool list changed · likely · 14:55",
                "Read 1,000 · wrote not reported tokens (provider-reported)",
                "Expected rebuilds: 1 · unexpected misses: 2",
                "12,345 tokens written by unexpected misses (provider-reported)",
                "~2,000,000 tokens not read from cache (Hermes estimate)",
                "Subagents: 0 expected · 4 unexpected",
            ]
        );
        miss.last.as_mut().unwrap().write_tokens = Some(0);
        assert!(words(&miss)[2].contains("wrote 0 tokens"));
        let blind = CacheMiss {
            observed: "unreported".into(),
            ..Default::default()
        };
        assert_eq!(
            words(&blind),
            [s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_UNREPORTED]
        );
    }
}
