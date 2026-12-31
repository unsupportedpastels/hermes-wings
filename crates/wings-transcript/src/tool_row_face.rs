//! Glyph and title of a tool row (`tool/fallback.tsx:227-330`).

use std::ops::Range;
use wings_ui::scale::px;

use gpui::{
    Div, FontWeight, HighlightStyle, Hsla, InteractiveElement, ParentElement, Rgba, Styled, Svg,
    div,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{ColorPair, colors};
use wings_ui::Theme;
use wings_ui::icon::icon;

use super::{STATUS_SPINNER_PX, build_status_glyph_cell, build_tool_running_spinner};
use crate::fade_text::fade_text;
use crate::model::{ToolCallItem, ToolCallStatus};
use crate::turn_layout::{is_file_edit, stands_alone};
use crate::view::wait_anim::{resolve_tool_icon, scaffold_meta_line, tool_header_subtitle};

/// Title ink of a tool row: danger, amber, the memory accent, or the quiet scaffold ink.
pub(crate) fn tool_title_color(item: &ToolCallItem, theme: &Theme) -> Hsla {
    match item.status {
        ToolCallStatus::Error => theme.token_color("color-destructive", colors::COLOR_DESTRUCTIVE),
        ToolCallStatus::Warning => theme.token_color("color-ds-warning", colors::COLOR_DS_WARNING),
        ToolCallStatus::Done if is_landed_memory(item) => theme.token_color(
            "tool-memory-legendary-mid",
            colors::TOOL_MEMORY_LEGENDARY_MID,
        ),
        ToolCallStatus::Running => theme.token_color(
            "conversation-scaffold-meta",
            colors::CONVERSATION_SCAFFOLD_META,
        ),
        ToolCallStatus::Done => theme.token_color(
            "conversation-scaffold-text",
            colors::CONVERSATION_SCAFFOLD_TEXT,
        ),
    }
}

/// A memory write that landed wears its own accent (`fallback.tsx:703-706`).
pub(super) fn is_landed_memory(item: &ToolCallItem) -> bool {
    item.name == "memory" && item.status == ToolCallStatus::Done
}

/// Ink of the small text beside a landed memory write.
pub(super) fn memory_meta_ink(theme: &Theme) -> Hsla {
    theme.token_color(
        "tool-memory-legendary-meta",
        colors::TOOL_MEMORY_LEGENDARY_META,
    )
}

/// The row's one-phrase title: action and target with a plain space between them.
fn tool_row_title(item: &ToolCallItem) -> String {
    use wings_i18n::generated::strings::{
        ASSISTANT_TOOL_ACTIONS_READ, ASSISTANT_TOOL_ACTIONS_READING,
    };

    let title = item.title.trim();
    let subtitle = item.subtitle.as_deref();
    // On a split Read row even an exact suffix of the action can be the filename.
    let target = if item.name == "read_file"
        && matches!(
            title,
            ASSISTANT_TOOL_ACTIONS_READ | ASSISTANT_TOOL_ACTIONS_READING
        ) {
        subtitle.filter(|s| !s.trim().is_empty())
    } else {
        tool_header_subtitle(title, subtitle)
    };
    match target {
        Some(sub) => format!("{title} {sub}"),
        None => item.title.clone(),
    }
}

/// The glyph of an edited file, by its extension (`lib/markdown-code.ts:56-150`). Markdown takes
/// the page glyph the changed-files card uses; JSON, whose Desktop glyph is not in the Wings icon
/// set, takes the plain code one.
fn file_edit_icon(path: &str) -> Icon {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let ext = name.rsplit('.').next().unwrap_or(name);
    match ext.to_ascii_lowercase().as_str() {
        "md" | "markdown" | "mdx" => Icon::FileText,
        "bash" | "cmd" | "console" | "fish" | "powershell" | "sh" | "shell" | "zsh" | "ps1" => {
            Icon::Terminal
        }
        "cfg" | "conf" | "dotenv" | "ini" | "env" | "toml" | "yaml" | "yml" => Icon::Settings,
        "gql" | "graphql" | "mysql" | "postgres" | "postgresql" | "psql" | "sql" | "sqlite" => {
            Icon::Database
        }
        "css" | "less" | "sass" | "scss" | "svg" => Icon::ColorsSwatch,
        "diff" | "patch" => Icon::GitCommit,
        "curl" | "http" => Icon::Globe,
        "mmd" | "mermaid" => Icon::Activity,
        "docker" | "dockerfile" => Icon::Package,
        _ => Icon::Code,
    }
}

/// The row's glyph, or `None` for a tool Desktop has no icon for.
fn tool_row_glyph(item: &ToolCallItem, theme: &Theme) -> Option<Svg> {
    let (glyph, ink) = match item.status {
        ToolCallStatus::Running => return Some(build_tool_running_spinner(theme)),
        ToolCallStatus::Error | ToolCallStatus::Warning => {
            (Icon::Error, tool_title_color(item, theme))
        }
        ToolCallStatus::Done if is_landed_memory(item) => {
            let ink = theme.token_color(
                "tool-memory-legendary-icon",
                colors::TOOL_MEMORY_LEGENDARY_ICON,
            );
            (Icon::Lightbulb, ink)
        }
        ToolCallStatus::Done if is_file_edit(&item.name) => {
            let path = super::tool_drawer::edited_path(item);
            let path = path.or_else(|| item.subtitle.clone());
            let path = path.as_deref().unwrap_or(&item.title);
            (file_edit_icon(path), theme.text_tertiary())
        }
        ToolCallStatus::Done => {
            let key = item.icon_key.as_deref().unwrap_or(item.name.as_str());
            (resolve_tool_icon(key)?, theme.text_tertiary())
        }
    };
    Some(icon(glyph, STATUS_SPINNER_PX, ink))
}

/// The row's leading glyph. In a run of steps it sits in a 16px cell; a card on its own has none
/// (`thread/redesign.css:1449-1456`). A tool without an icon keeps no empty cell.
pub(super) fn build_glyph(item: &ToolCallItem, theme: &Theme) -> Option<Div> {
    let glyph = tool_row_glyph(item, theme)?;
    Some(if stands_alone(&item.name) {
        div().flex_none().size(px(STATUS_SPINNER_PX)).child(glyph)
    } else {
        build_status_glyph_cell(glyph)
    })
}

/// Colors `text` from gold through rose to lavender, one run per letter
/// (`styles.css:1324-1335`: stops at 0, 48 and 100%).
fn memory_gradient(text: &str, theme: &Theme) -> Vec<(Range<usize>, HighlightStyle)> {
    let ink = |name: &str, pair: ColorPair| theme.token_rgba(name, pair);
    let from = ink(
        "tool-memory-legendary-from",
        colors::TOOL_MEMORY_LEGENDARY_FROM,
    );
    let mid = ink(
        "tool-memory-legendary-mid",
        colors::TOOL_MEMORY_LEGENDARY_MID,
    );
    let to = ink("tool-memory-legendary-to", colors::TOOL_MEMORY_LEGENDARY_TO);
    let last = text.chars().count().saturating_sub(1).max(1) as f32;
    let run = |(at, (start, c)): (usize, (usize, char))| {
        let t = at as f32 / last;
        let (a, b, t) = if t < 0.48 {
            (from, mid, t / 0.48)
        } else {
            (mid, to, (t - 0.48) / 0.52)
        };
        let mix = |x: f32, y: f32| x + (y - x) * t;
        let color = Rgba {
            r: mix(a.r, b.r),
            g: mix(a.g, b.g),
            b: mix(a.b, b.b),
            a: mix(a.a, b.a),
        };
        let style = HighlightStyle {
            color: Some(color.into()),
            ..HighlightStyle::default()
        };
        (start..start + c.len_utf8(), style)
    };
    text.char_indices().enumerate().map(run).collect()
}

/// The row's title.
pub(super) fn build_title(item: &ToolCallItem, theme: &Theme) -> Div {
    let text = tool_row_title(item);
    let title = if is_landed_memory(item) {
        let runs = memory_gradient(&text, theme);
        let line = scaffold_meta_line(theme).font_weight(FontWeight::SEMIBOLD);
        line.child(fade_text(text, runs))
    } else {
        scaffold_meta_line(theme).child(fade_text(text, Vec::new()))
    };
    title
        .text_color(tool_title_color(item, theme))
        .debug_selector(|| "transcript-tool-title".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(name: &str, title: &str, sub: &str) -> ToolCallItem {
        ToolCallItem {
            name: name.into(),
            title: title.into(),
            subtitle: (!sub.is_empty()).then(|| sub.into()),
            ..ToolCallItem::default()
        }
    }

    #[test]
    fn action_and_target_read_as_one_phrase() {
        let row = done("read_file", "Read", "filter.rs L1-80");
        assert_eq!(tool_row_title(&row), "Read filter.rs L1-80");
        assert_eq!(
            tool_row_title(&done("x", "Listed files", "")),
            "Listed files"
        );
    }

    #[test]
    fn read_targets_can_match_the_action_or_its_suffix() {
        for (action, target, expected) in [
            ("Read", "d", "Read d"),
            ("Read", "Read", "Read Read"),
            ("Reading", "ing", "Reading ing"),
            ("Reading", "reading", "Reading reading"),
            ("Read", "Read me.txt L2-4", "Read Read me.txt L2-4"),
            ("Read", "文.rs", "Read 文.rs"),
            ("Read", "  ", "Read"),
            ("Read file", "", "Read file"),
            ("Read d", "d", "Read d"),
        ] {
            let mut row = done("read_file", action, target);
            if action == "Reading" {
                row.status = ToolCallStatus::Running;
            }
            assert_eq!(tool_row_title(&row), expected);
        }
        assert_eq!(tool_row_title(&done("web_extract", "Read", "d")), "Read");
    }

    #[test]
    fn split_read_preserves_leading_spaces_in_the_filename() {
        let row = done("read_file", "Read", "  literal.rs L4");
        assert_eq!(tool_row_title(&row), "Read   literal.rs L4");
    }

    #[test]
    fn an_edited_file_wears_its_languages_icon() {
        for (path, icon) in [
            ("src/a.rs", Icon::Code),
            ("run.SH", Icon::Terminal),
            ("/etc/app.toml", Icon::Settings),
            ("q.sql", Icon::Database),
            ("deploy/Dockerfile", Icon::Package),
            ("notes", Icon::Code),
            ("/srv/notes/body_after.md", Icon::FileText),
            ("a.mdx", Icon::FileText),
            ("site.css", Icon::ColorsSwatch),
            ("fix.patch", Icon::GitCommit),
            ("api.http", Icon::Globe),
            ("flow.mmd", Icon::Activity),
        ] {
            assert_eq!(file_edit_icon(path), icon, "{path}");
        }
    }

    #[test]
    fn a_landed_memory_runs_gold_to_lavender_over_whole_letters() {
        for theme in [Theme::dark(), Theme::light()] {
            let text = "Saved \u{e9}t";
            let runs = memory_gradient(text, &theme);
            assert_eq!(runs.len(), text.chars().count());
            assert_eq!(runs.last().map(|(r, _)| r.end), Some(text.len()));
            assert!(runs.iter().all(|(r, _)| text.get(r.clone()).is_some()));
            assert_ne!(runs[0].1.color, runs[7].1.color);
            assert!(memory_gradient("", &theme).is_empty());
        }
    }

    #[test]
    fn a_tool_without_an_icon_keeps_no_empty_cell() {
        let theme = Theme::dark();
        assert!(build_glyph(&done("skill_view", "Loaded skill", "plan"), &theme).is_none());
        let mut step = build_glyph(&done("read_file", "Read", "x"), &theme).unwrap();
        assert_eq!(step.style().size.width, Some(px(16.0).into()));
        let mut card = build_glyph(&done("image_generate", "Generated image", ""), &theme).unwrap();
        assert_eq!(card.style().size.width, Some(px(14.0).into()));
    }
}
