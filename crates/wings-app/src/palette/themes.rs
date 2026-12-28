//! Theme and color mode rows, and the look of the highlighted one.

use gpui::App;
use wings_icons::generated::Icon;
use wings_ui::Theme;

use super::rows::row;
use super::*;
use crate::theme_glue::{self, Choice};

/// What the window wore before a theme was looked at.
pub(super) type Preview = Option<(Theme, String)>;

const fn mode_icon(mode: ThemeModePick) -> Icon {
    match mode {
        ThemeModePick::Light => Icon::Sun,
        ThemeModePick::Dark => Icon::Moon,
        ThemeModePick::System => Icon::Monitor,
    }
}

const fn mode_word(mode: ThemeModePick) -> &'static str {
    match mode {
        ThemeModePick::Light => "light",
        ThemeModePick::Dark => "dark",
        ThemeModePick::System => "system",
    }
}

/// The mode the user chose.
fn chosen_mode(theme: &Theme) -> ThemeModePick {
    match theme_glue::mode_pref(theme) {
        "light" => ThemeModePick::Light,
        "dark" => ThemeModePick::Dark,
        _ => ThemeModePick::System,
    }
}

/// Lists themes and modes for one page, or for a typed search of the first list.
pub(super) fn rows(ws: &Ws, cx: &App, page: Option<PalettePage>, out: &mut Vec<CommandItem>) {
    let (theme, skin) = match &ws.palette.preview {
        Some((theme, skin)) => (theme, skin.as_str()),
        None => (&ws.theme, ws.skin.as_str()),
    };
    let mode = chosen_mode(theme);
    let modes = ThemeModePick::ALL.map(|pick| {
        let words = ["appearance", "color mode", "brightness", mode_word(pick)];
        let group = s::SETTINGS_APPEARANCE_COLOR_MODE;
        let mut item = row(
            group,
            &Row::Mode(pick),
            mode_label(pick),
            mode_icon(pick),
            &words,
        );
        item.active = pick == mode;
        item
    });
    let themes = theme_glue::choices(ws, cx).into_iter().map(|choice| {
        let Choice { name, label, .. } = choice;
        let words = ["theme", "appearance", "color", "skin", "palette", &name];
        let what = Row::Theme(name.clone());
        let group = s::SETTINGS_APPEARANCE_THEME_TITLE;
        let mut item = row(group, &what, label, Icon::ColorsSwatch, &words);
        item.active = name == skin;
        item
    });
    if page == Some(PalettePage::Theme) {
        // The importer that reads Marketplace themes lives on this page.
        let what = Row::Route(
            "/settings?tab=config%3Aappearance&page=theme&setting=appearance.theme".to_owned(),
        );
        let words = [
            "install",
            "marketplace",
            s::COMMAND_CENTER_INSTALL_THEME_PLACEHOLDER,
            "download",
            "new",
            "color",
        ];
        let label = s::COMMAND_CENTER_INSTALL_THEME_TITLE;
        let mut item = row("", &what, label, Icon::Updates, &words);
        item.category = None;
        out.push(super::rows::on_page(item, page));
    }
    let listed: Vec<CommandItem> = match page {
        Some(PalettePage::ColorMode) => modes.into(),
        Some(_) => modes.into_iter().chain(themes).collect(),
        None => themes.chain(modes).collect(),
    };
    out.extend(listed.into_iter().map(|mut item| {
        item.keep_open = true;
        item.typed_only = page.is_none();
        super::rows::on_page(item, page)
    }));
}

/// Paints a theme or a mode without choosing it.
pub(super) fn preview(
    ws: &mut Ws,
    name: Option<&str>,
    mode: Option<ThemeModePick>,
    cx: &mut Cx<'_>,
) {
    let worn = ws.palette.preview.take();
    let (theme, skin) = worn.unwrap_or_else(|| (ws.theme, ws.skin.clone()));
    let mode = mode.map(ThemeModePick::fixed);
    let wanted = theme_glue::dressed(ws, (theme, &skin), name, mode, cx);
    ws.palette.preview = Some((theme, skin));
    if let Some((theme, skin)) = wanted {
        paint_if_new(ws, theme, &skin, cx);
    }
}

/// Gives the window back the look it had before any preview.
pub(super) fn end_preview(ws: &mut Ws, cx: &mut Cx<'_>) {
    if let Some((theme, skin)) = ws.palette.preview.take() {
        paint_if_new(ws, theme, &skin, cx);
    }
}

fn paint_if_new(ws: &mut Ws, theme: Theme, skin: &str, cx: &mut Cx<'_>) {
    if theme != ws.theme || skin != ws.skin {
        theme_glue::show(ws, theme, skin, cx);
    }
}

/// Chooses a theme or a mode, as the settings page would.
pub(super) fn pick(ws: &mut Ws, name: Option<&str>, mode: Option<ThemeModePick>, cx: &mut Cx<'_>) {
    end_preview(ws, cx);
    let skin = ws.skin.clone();
    let mode = mode.map(ThemeModePick::fixed);
    let Some((theme, skin)) = theme_glue::dressed(ws, (ws.theme, &skin), name, mode, cx) else {
        return;
    };
    theme_glue::show(ws, theme, &skin, cx);
    ws.secondary.sync_theme(ws.theme, cx);
    theme_glue::commit(ws, cx);
}
