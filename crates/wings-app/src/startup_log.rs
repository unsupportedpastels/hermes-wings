//! Says once per start, in `desktop.log`, what became of the things the system can refuse.

use gpui::{App, Global};
use wings_platform::{app_log, gateway_service};

use crate::globals::WingsAppGlobals;

struct Logged;
impl Global for Logged {}

fn lines(cx: &App) -> [String; 4] {
    let login = match gateway_service::is_installed() {
        Some(true) => "registered: the gateway's login service is installed",
        Some(false) => "off: the gateway has no login service",
        None => "not checked at start on this system",
    };
    [
        format!("tray icon: {}", crate::tray_glue::startup_state(cx)),
        format!(
            "Quick Entry shortcut: {}",
            crate::quick_entry::startup_state(cx)
        ),
        format!("start at login: {login}"),
        format!("window transparency: {}", crate::backdrop::startup_state()),
    ]
}

/// Runs after the tray icon and the shortcut had their turn. Later windows add nothing.
pub(crate) fn record(cx: &mut App) {
    let isolated = cx
        .try_global::<WingsAppGlobals>()
        .is_none_or(|g| g.isolated);
    if isolated || cx.has_global::<Logged>() || wings_protocol::credentials::os_keychain_denied() {
        return;
    }
    cx.set_global(Logged);
    let lines = lines(cx);
    let Some(dir) = app_log::log_dir() else {
        return;
    };
    cx.background_executor()
        .spawn(async move {
            for line in lines {
                let _ = app_log::append_line_in(&dir, &format!("[start] {line}"));
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn each_line_says_what_happened_and_why(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let lines = cx.update(|cx| lines(cx));
        let names = [
            "tray icon: ",
            "Quick Entry shortcut: ",
            "start at login: ",
            "window transparency: ",
        ];
        for (line, name) in lines.iter().zip(names) {
            assert!(line.starts_with(name) && line.len() > name.len(), "{line}");
        }
    }
}
