//! A setting changed on the page of one window reaches the other windows too, as Hermes Desktop's
//! windows follow each other through their shared storage.

use std::path::{Path, PathBuf};

use gpui::{Context, Window};
use serde_json::{Map, Value};

use crate::prefs::prefs_aux as pa;
use crate::workspace::WingsWorkspace as Ws;

/// Applies `values` to every other window, once the running update is done.
pub(crate) fn spread(
    values: &Map<String, Value>,
    path: Option<&Path>,
    from: &Window,
    cx: &mut Context<Ws>,
) {
    let from = from.window_handle().window_id();
    let others = cx.windows().into_iter().filter(|w| w.window_id() != from);
    let others: Vec<_> = others.filter_map(|w| w.downcast::<Ws>()).collect();
    if others.is_empty() {
        return;
    }
    let (values, path) = (values.clone(), path.map(PathBuf::from));
    cx.defer(move |cx| {
        for window in others {
            // A window that closed in the meantime has nothing to change.
            let _ = window.update(cx, |ws, _, cx| follow(ws, &values, path.as_deref(), cx));
        }
    });
}

fn follow(ws: &mut Ws, values: &Map<String, Value>, path: Option<&Path>, cx: &mut Context<Ws>) {
    let auto = values
        .get(pa::COMPOSER_AUTOPREDICT_PREF_KEY)
        .and_then(pa::parse_composer_autopredict_write);
    crate::prompt_suggestion_glue::apply_autopredict_pref(ws, auto, cx);
    if let Some(hide) = values
        .get(pa::HIDE_THREAD_TIMELINE_PREF_KEY)
        .and_then(pa::parse_hide_thread_timeline_write)
    {
        crate::workspace::workspace_scroll::timeline_glue::apply_hide_pref(ws, hide, cx);
    }
    if let Some(external) = values
        .get(pa::ALWAYS_EXTERNAL_LINKS_PREF_KEY)
        .and_then(pa::parse_always_external_links_write)
    {
        crate::workspace_actions::browser_pane::apply_always_external_links_pref(ws, external, cx);
    }
    if let Some(style) = values
        .get(pa::PORTAL_SIDEBAR_STYLE_PREF_KEY)
        .and_then(pa::parse_sidebar_style_write)
    {
        crate::live_bridge::sidebar_style_glue::apply_pref(ws, style, cx);
    }
    pa::prefs_shared::apply_guest_shared_and_status_prefs_at(ws, values, path, cx);
    crate::workspace::prefs_hydrate::apply_live_shared_pref_to_workspace(ws, values, cx);
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, WindowHandle};
    use serde_json::json;
    use wings_transcript::model::ReadingWidth;

    use super::*;
    use crate::globals::register_globals;
    use crate::{RuntimeOptions, install_test_guards};

    #[gpui::test]
    fn every_window_follows_a_changed_setting(cx: &mut TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let mut open = || {
            let opts = opts.clone();
            cx.add_window(|w, cx| Ws::new_for_options(opts, w, cx))
        };
        let (one, two): (WindowHandle<Ws>, WindowHandle<Ws>) = (open(), open());
        let dir = std::env::temp_dir().join(format!("wings-windows-{}", std::process::id()));
        let path = dir.join("wings-prefs.json");
        let change = json!({ "values": {
            "hermes.desktop.portalReadingWidth.v1": "wide",
            "hermes.desktop.hideThreadTimeline": "true",
            "hermes.desktop.composerAutopredict.v1": "false",
            "hermes.desktop.alwaysExternalLinks.v1": "true",
            "hermes.desktop.portalSidebarStyle.v1": "rows",
            "hermes.desktop.statusbarVisible.v2": "false",
        }});
        one.update(cx, |ws, w, cx| {
            ws.apply_guest_ui_preferences_at(&[change], w, cx, Some(&path));
        })
        .unwrap();
        cx.run_until_parked();
        let seen = |ws: &Ws| {
            let chat = &ws.workspace.transcript;
            (
                chat.reading_width == ReadingWidth::Wide,
                chat.hide_timeline,
                ws.live.composer_autopredict_disabled,
                ws.browser_pane.always_external_links,
                format!("{:?}", ws.workspace.sidebar.sidebar_style),
                ws.shell.status_bar_open,
            )
        };
        let want = (true, true, true, true, "Rows".to_owned(), false);
        for window in [one, two] {
            assert_eq!(window.update(cx, |ws, _, _| seen(ws)).unwrap(), want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
