//! What the user is told at the first start after a crash (`store/crash-recovery-notice.ts`).

use gpui::{App, Context, Global};
use wings_i18n::generated::strings as s;
use wings_platform::{app_log, crash_record};
use wings_shell::model::{ToastItem, ToastTone};

use crate::workspace::WingsWorkspace;

/// "Clear all" leaves this notice.
pub(crate) const ID: &str = "crash-recovery";
pub(crate) const COMMAND_PREFIX: &str = "crash:";
const OPEN_LOGS: &str = "logs";
const GET_HELP: &str = "help";
const HELP_URL: &str = "https://github.com/NousResearch/hermes-agent/issues";

struct Untold;
impl Global for Untold {}

/// Starts watching this run. `true` when the last one crashed.
pub fn begin() -> bool {
    let version = crate::live_project::live_project_glue::version_status::client_app_version();
    crash_record::begin(version).is_some()
}

/// Has the first window say that the last run crashed.
pub fn tell(cx: &mut App) {
    cx.set_global(Untold);
}

/// Shows the notice once, in the first window that asks.
pub(crate) fn sync(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !cx.has_global::<Untold>() {
        return;
    }
    cx.remove_global::<Untold>();
    let title = s::BOOT_CRASH_NOTICE_UNCLEAN_TITLE;
    let command = |verb| format!("{COMMAND_PREFIX}{verb}");
    let mut toast = ToastItem::new(ID, title, ToastTone::Warning)
        .staying()
        .with_detail(s::BOOT_CRASH_NOTICE_NEXT_STEPS)
        .with_action(s::BOOT_CRASH_NOTICE_OPEN_LOGS, command(OPEN_LOGS))
        .with_second_action(s::BOOT_CRASH_NOTICE_GET_HELP, command(GET_HELP));
    toast.message = Some(s::BOOT_CRASH_NOTICE_UNCLEAN_MESSAGE.to_owned());
    ws.shell.push_toast(toast);
}

pub(crate) fn run(ws: &mut WingsWorkspace, verb: &str, cx: &mut Context<WingsWorkspace>) {
    if verb == GET_HELP {
        crate::workspace_actions::browser_pane::open_external(ws, HELP_URL, cx);
    } else if verb == OPEN_LOGS
        && !wings_platform::real_web_view_denied()
        && let Some(dir) = app_log::log_dir()
    {
        cx.reveal_path(&app_log::log_path_in(&dir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::globals::register_globals;
    use crate::{RuntimeOptions, install_test_guards};

    #[gpui::test]
    fn the_first_window_tells_it_once_and_clear_all_leaves_it(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, options.clone(), None);
            tell(cx);
        });
        let open = |cx: &mut gpui::TestAppContext| {
            let options = options.clone();
            let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(options, w, cx));
            cx.run_until_parked();
            win
        };
        let first = open(cx);
        let second = open(cx);
        let told = |win: &gpui::WindowHandle<WingsWorkspace>, cx: &gpui::TestAppContext| {
            let has = |ws: &WingsWorkspace| ws.shell.toasts.iter().any(|t| t.id == ID);
            win.read_with(cx, |ws, _| has(ws)).unwrap()
        };
        assert_eq!((told(&first, cx), told(&second, cx)), (true, false));
        first
            .update(cx, |ws, _, cx| {
                ws.toast("Saved", None, ToastTone::Success, cx);
                crate::toast_life::clear(ws, cx);
            })
            .unwrap();
        assert!(told(&first, cx));
        first
            .update(cx, |ws, _, cx| crate::toast_life::close(ws, ID, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(!told(&first, cx));
    }
}
