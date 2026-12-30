//! Simple and Advanced mode on the native surfaces, and the welcome screen of an empty chat.
//!
//! Follows Desktop's `store/interface-mode.ts`: Simple shadows display preferences and never
//! rewrites them. The status bar rests closed (its toggle opens it until the mode changes or Wings
//! restarts), reasoning starts collapsed, and tool rows show summaries without inline code.

use gpui::{App, BorrowAppContext, Context, Global};
use serde_json::{Map, Value};
use wings_i18n::generated::strings as s;
use wings_transcript::cards::{ToolDrawerPrefs, set_tool_drawer_prefs};

use crate::prefs::{self, SharedUiPrefs};
use crate::workspace::prefs_hydrate::parse_bool_value;
use crate::workspace::{ConnectionMode, WingsWorkspace};

#[path = "dock_order.rs"]
pub(crate) mod dock_order;

type Ws = WingsWorkspace;

const MODE_KEY: &str = "hermes.desktop.interfaceMode.v1";
const SIMPLE: &str = "simple";
const REASONING_KEY: &str = "hermes.desktop.reasoning.collapsedByDefault";
const HIDE_DIFFS_KEY: &str = "hermes.desktop.toolView.hideCodeDiffs";
const TECHNICAL_KEY: &str = "hermes.desktop.toolView.technical";
const WELCOME_KEY: &str = "hermes.desktop.intro-splash.v1";

/// The mode of the app and the user's own values under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InterfaceMode {
    simple: bool,
    reasoning_collapsed: bool,
    tools: ToolDrawerPrefs,
    welcome: bool,
}

impl Global for InterfaceMode {}

impl Default for InterfaceMode {
    fn default() -> Self {
        Self::from_shared(&SharedUiPrefs::new())
    }
}

impl InterfaceMode {
    fn from_shared(shared: &SharedUiPrefs) -> Self {
        Self {
            simple: shared.get(MODE_KEY).is_some_and(|raw| raw == SIMPLE),
            reasoning_collapsed: prefs::reasoning_collapsed_by_default(shared),
            tools: ToolDrawerPrefs {
                hide_code_diffs: prefs::tool_hide_code_diffs(shared),
                technical: prefs::tool_technical(shared),
            },
            welcome: shared.get(WELCOME_KEY).is_none_or(|raw| raw == "true"),
        }
    }

    /// Takes in a preference write; a cleared key means the default.
    fn update(&mut self, values: &Map<String, Value>) {
        let read = |key: &str, default| {
            let value = values.get(key)?;
            parse_bool_value(value, default)
        };
        if let Some(raw) = values.get(MODE_KEY) {
            self.simple = raw.as_str() == Some(SIMPLE);
        }
        if let Some(collapsed) = read(REASONING_KEY, true) {
            self.reasoning_collapsed = collapsed;
        }
        if let Some(hidden) = read(HIDE_DIFFS_KEY, false) {
            self.tools.hide_code_diffs = hidden;
        }
        if let Some(technical) = read(TECHNICAL_KEY, false) {
            self.tools.technical = technical;
        }
        if let Some(raw) = values.get(WELCOME_KEY) {
            self.welcome = raw.is_null() || raw.as_str() == Some("true");
        }
    }

    fn tools(&self) -> ToolDrawerPrefs {
        if self.simple {
            ToolDrawerPrefs {
                hide_code_diffs: true,
                technical: false,
            }
        } else {
            self.tools
        }
    }
}

/// Shows the saved mode in a new window, before its first paint.
pub(crate) fn attach(ws: &mut Ws, cx: &mut Context<Ws>) {
    if ws.options.state_preset.is_some() || wings_protocol::credentials::os_keychain_denied() {
        return;
    }
    attach_with(ws, &prefs::load_shared_ui_prefs(), cx);
}

fn attach_with(ws: &mut Ws, shared: &SharedUiPrefs, cx: &mut Context<Ws>) {
    let mode = InterfaceMode::from_shared(shared);
    cx.set_global(mode);
    show(ws, mode, cx);
}

/// Follows a preference write from the page, in every window.
pub(crate) fn apply_live(ws: &mut Ws, values: &Map<String, Value>, cx: &mut Context<Ws>) {
    crate::agent_requests::tips::apply_live(ws, values, cx);
    let keys = [
        MODE_KEY,
        REASONING_KEY,
        HIDE_DIFFS_KEY,
        TECHNICAL_KEY,
        WELCOME_KEY,
    ];
    if !keys.iter().any(|key| values.contains_key(*key)) {
        return;
    }
    let (mode, changed) = cx.update_default_global::<InterfaceMode, _>(|mode, _| {
        let before = *mode;
        mode.update(values);
        (*mode, *mode != before)
    });
    show(ws, mode, cx);
    if !changed {
        return;
    }
    cx.notify();
    cx.defer(move |cx: &mut App| {
        for window in cx.windows() {
            if let Some(window) = window.downcast::<Ws>() {
                // A window that closed in the meantime has nothing to change.
                let _ = window.update(cx, |ws, _, cx| {
                    if ws.options.state_preset.is_none() {
                        show(ws, mode, cx);
                        cx.notify();
                    }
                });
            }
        }
    });
}

/// What Simple mode changes around the message box: running work is one line, and as the status bar
/// rests closed, the box says that approvals are off. It also does while the gateway is away, when
/// the agent's mode cannot be read.
pub(crate) fn follow_simple_mode(ws: &mut Ws, cx: &App) {
    let simple = is_simple(cx);
    let work = &mut ws.workspace.composer;
    work.status_ui.simple = simple;
    // The next piece of work starts folded again.
    if work.status_ui.tasks_open && wings_composer::running_tasks(work) == 0 {
        work.status_ui.tasks_open = false;
    }
    let away = ws.connection_mode != ConnectionMode::Connected;
    let state = if away {
        s::SHELL_APPROVAL_MODE_UNREAD
    } else {
        s::SHELL_APPROVAL_MODE_OFF
    };
    let warn = simple && ws.is_live_mode() && (away || ws.shell.status_bar.approvals_off);
    ws.workspace.composer.approvals_warning = warn.then(|| {
        let title = s::SHELL_STATUSBAR_TOGGLE_APPROVAL_MODE;
        format!("{title} {}", state.to_lowercase())
    });
}

/// Whether the app is in Simple mode.
pub(crate) fn is_simple(cx: &App) -> bool {
    cx.try_global::<InterfaceMode>().is_some_and(|m| m.simple)
}

/// Switches between Simple and Advanced, in every window and on the pages.
pub(crate) fn toggle(ws: &mut Ws, cx: &mut Context<Ws>) {
    let next = if is_simple(cx) { "advanced" } else { SIMPLE };
    write_own(ws, MODE_KEY, next, cx);
}

/// Switches to `simple` when the current mode differs.
pub(crate) fn set_simple(ws: &mut Ws, simple: bool, cx: &mut Context<Ws>) {
    if is_simple(cx) != simple {
        toggle(ws, cx);
    }
}

/// Writes one preference the pages share, as if a page had: here, on disk and on the open page.
fn write_own(ws: &mut Ws, key: &str, value: &str, cx: &mut Context<Ws>) {
    let mut values = serde_json::Map::new();
    values.insert(key.to_owned(), value.into());
    prefs::apply_guest_shared_and_status_prefs_at(ws, &values, None, cx);
    crate::workspace::prefs_hydrate::apply_live_shared_pref_to_workspace(ws, &values, cx);
    crate::inline_preview_glue::push_snapshot(&ws.secondary, ws.theme, cx);
}

fn show(ws: &mut Ws, mode: InterfaceMode, cx: &mut Context<Ws>) {
    dock_order::follow(ws, mode.simple, cx);
    follow_simple_mode(ws, cx);
    let transcript = &mut ws.workspace.transcript;
    let collapsed = mode.simple || mode.reasoning_collapsed;
    let mut changed = transcript.reasoning_collapsed_by_default != collapsed;
    transcript.reasoning_collapsed_by_default = collapsed;
    changed |= transcript.hide_welcome == mode.welcome;
    transcript.hide_welcome = !mode.welcome;
    changed |= set_tool_drawer_prefs(mode.tools());
    if std::mem::replace(&mut ws.workspace.sidebar.fleet.simple, mode.simple) != mode.simple {
        // Branch tags come and go with the mode.
        ws.live.last_projection_key = None;
        ws.project_client_now(cx);
        changed = true;
    }
    let bar = ws.shell.status_bar_open;
    // The user's own choice waits here while Simple keeps the bar closed.
    match (mode.simple, ws.user_status_bar) {
        (true, None) => {
            ws.user_status_bar = Some(ws.shell.status_bar_open);
            ws.shell.status_bar_open = false;
        }
        (false, Some(open)) => {
            ws.user_status_bar = None;
            ws.shell.status_bar_open = open;
        }
        _ => {}
    }
    if ws.shell.status_bar_open != bar {
        ws.sync_status_bar(cx);
    }
    if changed || ws.shell.status_bar_open != bar {
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, WindowHandle};
    use serde_json::json;
    use wings_transcript::cards::tool_drawer_prefs;

    use super::*;
    use crate::globals::register_globals;
    use crate::live_project::session_switch::is_landing_stage;
    use crate::prefs::{PREFS_FILE_NAME, load_shared_ui_prefs_from};
    use crate::{RuntimeOptions, install_test_guards};

    /// Status bar, collapsed reasoning, hidden diffs, technical view.
    type Shown = (bool, bool, bool, bool);

    fn shown(win: WindowHandle<Ws>, cx: &TestAppContext) -> Shown {
        let tools = tool_drawer_prefs();
        win.read_with(cx, |ws, _| {
            let reasoning = ws.workspace.transcript.reasoning_collapsed_by_default;
            let bar = ws.shell.status_bar_open;
            (bar, reasoning, tools.hide_code_diffs, tools.technical)
        })
        .expect("window")
    }

    #[gpui::test]
    fn only_simple_mode_warns_that_approvals_are_off(cx: &mut TestAppContext) {
        install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let win = cx.add_window(|w, cx| Ws::new_for_options(RuntimeOptions::default(), w, cx));
        let mut warning = |simple, mode, off| {
            win.update(cx, |ws, _, cx| {
                cx.set_global(InterfaceMode {
                    simple,
                    ..Default::default()
                });
                ws.connection_mode = mode;
                ws.shell.status_bar.approvals_off = off;
                follow_simple_mode(ws, cx);
                ws.workspace.composer.approvals_warning.clone()
            })
            .expect("window")
        };
        let online = ConnectionMode::Connected;
        assert_eq!(
            warning(true, online, true).as_deref(),
            Some("Approvals off")
        );
        assert_eq!(warning(true, online, false), None);
        assert_eq!(warning(false, online, true), None);
        // Away, the mode of the agent is not known, which is no reason to look safe.
        let away = warning(true, ConnectionMode::Disconnected, false);
        assert_eq!(away.as_deref(), Some("Approvals unknown"));
        assert_eq!(warning(true, ConnectionMode::Fixture, true), None);
    }

    #[gpui::test]
    fn welcome_screen_setting_empties_an_empty_chat(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-welcome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        let [one, two] = [(); 2].map(|()| {
            let options = options.clone();
            cx.add_window(|w, cx| Ws::new_for_options(options, w, cx))
        });
        let landing = |win: WindowHandle<Ws>, cx: &TestAppContext| {
            win.read_with(cx, |ws, _| {
                is_landing_stage(&ws.workspace.transcript, false)
            })
            .expect("window")
        };
        for (value, want) in [
            (json!("false"), false),
            (json!("true"), true),
            (json!("maybe"), false),
            (json!(null), true),
            (json!("false"), false),
        ] {
            one.update(cx, |ws, w, cx| {
                let write = [json!({ "values": { WELCOME_KEY: value } })];
                ws.apply_guest_ui_preferences_at(&write, w, cx, Some(&path));
            })
            .expect("write");
            cx.run_until_parked();
            assert_eq!([landing(one, cx), landing(two, cx)], [want; 2], "{value}");
        }
        let saved = load_shared_ui_prefs_from(&path);
        let three = cx.add_window(|w, cx| {
            let mut ws = Ws::new_for_options(options.clone(), w, cx);
            attach_with(&mut ws, &saved, cx);
            ws
        });
        assert!(!landing(three, cx), "restart");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn simple_mode_shadows_preferences_in_every_window(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        let [one, two] = [(); 2].map(|()| {
            let options = options.clone();
            cx.add_window(|w, cx| Ws::new_for_options(options, w, cx))
        });
        let write = |win: WindowHandle<Ws>, cx: &mut TestAppContext, values: Value| {
            win.update(cx, |ws, w, cx| {
                let write = [json!({ "values": values })];
                ws.apply_guest_ui_preferences_at(&write, w, cx, Some(&path));
            })
            .expect("write");
            cx.run_until_parked();
        };
        let own = json!({REASONING_KEY: "false", HIDE_DIFFS_KEY: "false", TECHNICAL_KEY: "true"});
        write(one, cx, own);
        let (advanced, simple) = ((true, false, false, true), (false, true, true, false));
        assert_eq!([shown(one, cx), shown(two, cx)], [advanced; 2]);

        write(two, cx, json!({MODE_KEY: "simple"}));
        assert_eq!([shown(one, cx), shown(two, cx)], [simple; 2]);
        // Opening the bar in Simple is for now only: the saved choice stays the user's own.
        one.update(cx, |ws, _, _| {
            assert_eq!(ws.ui_prefs_snapshot().status_bar_open, Some(true));
            ws.shell.status_bar_open = true;
        })
        .expect("toggle");
        write(one, cx, json!({TECHNICAL_KEY: "true"}));
        assert_eq!(shown(one, cx), (true, true, true, false));
        assert_eq!(shown(two, cx), simple);

        // A restart rests in Simple again.
        let saved = load_shared_ui_prefs_from(&path);
        let three = cx.add_window(|w, cx| {
            let mut ws = Ws::new_for_options(options.clone(), w, cx);
            attach_with(&mut ws, &saved, cx);
            ws
        });
        assert_eq!(shown(three, cx), simple);

        // Anything but "simple" is Advanced, with every preference as the user left it.
        write(one, cx, json!({MODE_KEY: null}));
        for win in [one, two, three] {
            assert_eq!(shown(win, cx), advanced);
        }
        write(one, cx, json!({MODE_KEY: "expert"}));
        assert_eq!(shown(two, cx), advanced);
        let _ = std::fs::remove_dir_all(&dir);
        set_tool_drawer_prefs(ToolDrawerPrefs::default());
    }
}
