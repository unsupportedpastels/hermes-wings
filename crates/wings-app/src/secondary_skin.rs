//! Skin normalization and resolution helpers shared by `secondary_fallback` and `secondary`.

use wings_i18n::generated::strings as s;
use wings_ui::{Theme, custom_skin::validate_skin_name};
use wings_webview::embed::FindText;

use crate::DEFAULT_SKIN;

/// Normalizes a skin identifier to a canonical lowercase built-in slug
/// (`portal`, `noir`, `mono`), mapping empty strings and `"default"` to
/// [`DEFAULT_SKIN`] and preserving validated trimmed custom skin names.
pub(crate) fn canonical_skin(skin: &str) -> &str {
    let trimmed = skin.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        DEFAULT_SKIN
    } else if let Some(name) = crate::theme_glue::builtin_name(trimmed) {
        name
    } else {
        validate_skin_name(trimmed).unwrap_or(DEFAULT_SKIN)
    }
}

/// Returns the trimmed custom skin name when `resolved` carries a custom
/// palette and `skin` is a valid non-empty identifier; otherwise returns the
/// resolved built-in skin slug.
pub(crate) fn emitted_skin(resolved: Theme, skin: &str) -> &str {
    if resolved.has_custom_skin()
        && let Some(name) = validate_skin_name(skin)
    {
        name
    } else {
        resolved.skin().slug()
    }
}

/// Applies `skin` onto `theme` using canonical slug matching, mapping
/// `"default"` to [`wings_ui::ThemeSkin::Portal`] and preserving `theme` (including any
/// active custom palette) when `skin` is empty or non-builtin.
pub(crate) fn resolve_theme_with_skin(theme: Theme, skin: &str) -> Theme {
    crate::theme_glue::resolve(theme, skin)
}

/// Words of the find bar inside a web page.
pub(crate) fn find_text() -> FindText {
    FindText {
        find: s::KEYBINDS_ACTIONS_VIEW_FIND_IN_PAGE,
        previous: s::FIND_IN_PAGE_PREVIOUS,
        next: s::FIND_IN_PAGE_NEXT,
        close: s::COMMON_CLOSE,
    }
}
