//! What a lone `?` in the message box shows: common commands and keys (`help-hint.tsx`).

use gpui::{
    Div, InteractiveElement, ParentElement, Stateful, StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size as fs, line_height_px as lh};
use wings_ui::Theme;
use wings_ui::controls::kbd_row;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;

const MAC: bool = cfg!(target_os = "macos");

/// The commands Desktop lists.
const COMMANDS: [(&str, &str); 6] = [
    ("/help", s::COMPOSER_COMMAND_DESCS_HELP),
    ("/clear", s::COMPOSER_COMMAND_DESCS_CLEAR),
    ("/resume", s::COMPOSER_COMMAND_DESCS_RESUME),
    ("/details", s::COMPOSER_COMMAND_DESCS_DETAILS),
    ("/copy", s::COMPOSER_COMMAND_DESCS_COPY),
    ("/quit", s::COMPOSER_COMMAND_DESCS_QUIT),
];

/// Desktop's keys, without "send next queued turn", which Wings has no shortcut for.
const KEYS: [(&[&str], &str); 7] = [
    (&["@"], s::COMPOSER_HOTKEY_DESCS_COMPOSER_MENTION),
    (&["/"], s::COMPOSER_HOTKEY_DESCS_COMPOSER_SLASH),
    (&["?"], s::COMPOSER_HOTKEY_DESCS_COMPOSER_HELP),
    (
        &["↵", if MAC { "⇧" } else { "Shift" }, "↵"],
        s::COMPOSER_HOTKEY_DESCS_COMPOSER_SEND_NEWLINE,
    ),
    (
        if MAC { &["⌘", "/"] } else { &["Ctrl", "/"] },
        s::COMPOSER_HOTKEY_DESCS_KEYBINDS_OPEN_PANEL,
    ),
    (&["Esc"], s::COMPOSER_HOTKEY_DESCS_COMPOSER_CANCEL),
    (&["↑", "↓"], s::COMPOSER_HOTKEY_DESCS_COMPOSER_HISTORY),
];

fn title(text: &'static str, theme: &Theme) -> Div {
    div()
        .px(px(10.0))
        .pt(px(4.0))
        .pb(px(2.0))
        .text_size(px(10.4))
        .line_height(px(15.6))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.text_muted().opacity(0.75))
        .child(text.to_uppercase())
}

fn row(lead: Div, text: &'static str, theme: &Theme) -> Div {
    let text = div().min_w_0().truncate().child(text);
    div()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(4.0))
        .child(lead.flex_none())
        .child(text.text_color(theme.text_muted().opacity(0.8)))
}

pub(crate) fn render(theme: &Theme) -> Stateful<Div> {
    let ink = theme.text_primary().opacity(0.85);
    let command = |name: &'static str| {
        let command = div().font_family(FONT_MONO).text_color(ink);
        command.font_weight(gpui::FontWeight::SEMIBOLD).child(name)
    };
    let commands = COMMANDS.map(|(name, text)| row(command(name), text, theme));
    let keys = KEYS.map(|(keys, text)| row(kbd_row(keys.iter().copied(), theme), text, theme));
    let list = div()
        .flex()
        .flex_col()
        .pt(px(2.0))
        .gap(px(2.0))
        .font_weight(Theme::weight_medium())
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .child(title(s::COMPOSER_COMMON_COMMANDS, theme))
        .children(commands)
        .child(title(s::COMPOSER_HOTKEYS, theme))
        .children(keys)
        .child(row(command("/help"), s::COMPOSER_HELP_FOOTER, theme));
    div()
        .id("composer-help-hint")
        .debug_selector(|| "composer-help-hint".to_owned())
        .max_h(px(342.0))
        .overflow_y_scroll()
        .child(list)
}
