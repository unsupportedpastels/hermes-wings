//! Chat row heights under the Spacing setting (`tokens/sidebar.css`).

use wings_tokens::generated::spacing;
use wings_ui::Theme;

const COMPACT_PIN_ROW_PX: f32 = 30.0;
const COMPACT_CHAT_ROW_PX: f32 = 32.0;
const COMPACT_PANEL_ROW_PX: f32 = 32.0;

/// Height of `--portal-row-panel` controls (New chat, search) under the Spacing setting
/// (`tokens/space.css:309`).
pub(crate) fn panel_height(theme: &Theme) -> f32 {
    if theme.is_compact() {
        COMPACT_PANEL_ROW_PX
    } else {
        spacing::PORTAL_ROW_PANEL
    }
}

/// Height of a pinned-style row (`--portal-sidebar-pin-row`, 36px or 30px compact).
pub(crate) fn pin_height(theme: &Theme) -> f32 {
    row_height(true, spacing::PORTAL_SIDEBAR_PIN_ROW, theme)
}

/// Height of a pinned row, or of an agent's chat row whose style asks for `chat_row`.
pub(crate) fn row_height(pinned: bool, chat_row: f32, theme: &Theme) -> f32 {
    height(pinned, chat_row, theme.is_compact())
}

fn height(pinned: bool, chat_row: f32, compact: bool) -> f32 {
    match (pinned, compact) {
        (true, true) => COMPACT_PIN_ROW_PX,
        (true, false) => spacing::PORTAL_SIDEBAR_PIN_ROW,
        (false, true) => chat_row.min(COMPACT_CHAT_ROW_PX),
        (false, false) => chat_row,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_rows_match_main() {
        assert_eq!(height(true, 40.0, true), 30.0);
        assert_eq!(height(false, 40.0, true), 32.0);
        assert_eq!(height(false, 28.0, true), 28.0);
        assert_eq!(height(false, 40.0, false), 40.0);
    }
}
