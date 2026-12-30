//! Composition root library for `hermes-wings`.
//!
//! Exposes runtime wiring, GPUI global wrappers, font loading, golden-fixture
//! hydration, 32-state presets, lazy 3A secondary-surface hosting, the grand
//! five-crate [`WingsWorkspace`] view, CLI argument parsing, and process-wide
//! test-safety guards.

mod agent_meta_glue;
mod agent_pointer;
mod agent_requests;
mod announcements;
mod app_logos;
mod approval_glue;
mod approval_sync_glue;
pub(crate) mod backdrop;
mod backend_warnings;
pub mod bootstrap;
mod bridge_ops_ext;
pub mod bridge_ops_plugin_files;
pub mod bridge_ops_plugin_install;
mod bridge_ops_spellcheck;
mod bridge_ops_worker_sidecar;
mod busy_mode_glue;
mod chat_drop;
mod chat_notices;
mod chat_search;
mod clarify_input_glue;
mod clarify_keys;
mod completion_lookup;
mod composer_menu_glue;
pub(crate) mod config_save;
pub mod connect_card;
mod connection_glue;
mod content_cards_glue;
pub mod crash_notice;
mod create_project_dialog;
mod damaged_chats;
mod damaged_files;
#[cfg(test)]
mod damaged_files_tests;
pub(crate) mod default_agent;
mod default_folder;
pub mod delete_modal;
mod device_consent;
mod device_guard;
mod device_page;
mod error_card_glue;
mod error_report;
mod export_unopened_glue;
pub mod first_run;
pub mod fixture_loader;
mod fixture_parse;
mod focus_return;
mod folder_picker;
pub mod fonts;
mod free_tier_check;
pub mod globals;
mod guidance_glue;
mod handoff_glue;
mod hidden_agents_glue;
mod hud;
mod image_context_menu;
mod inline_preview_fetch;
mod inline_preview_glue;
mod interface_mode;
mod job_undo;
mod keymap;
mod keymap_glue;
mod keymap_hooks;
mod keymap_run;
mod layout_editor;
mod link_preview_glue;
mod link_preview_store;
mod linked_chats;
mod live_bridge;
mod live_bridge_ext;
mod live_bridge_helpers;
pub mod live_client;
mod live_project;
mod live_project_rows;
mod live_rest;
mod live_rest_ext;
mod lost_steer_glue;
mod machine_menu;
mod menu_bar;
mod menu_gate;
mod narrow_glue;
mod native_glue;
mod nav_history;
mod network_glue;
mod new_chat_models;
mod notice_actions;
mod notif_items;
mod open_failed;
mod page_calls;
mod page_focus;
mod page_log;
mod palette;
mod pictures;
mod pin_sync_glue;
pub mod plugin_decisions;
mod plugin_host;
pub mod plugin_overlay;
pub mod plugin_watcher;
pub mod prefs;
mod prefs_embeds;
mod prefs_hydrate_ext;
mod project_rpcs_ext;
mod prompt_glue;
mod prompt_suggestion_glue;
mod provider_setup;
pub(crate) mod queue_glue;
mod quick_entry;
mod rail_glue;
mod reactions_glue;
pub(crate) mod read_ahead;
pub(crate) mod reading_anchor;
#[cfg(test)]
mod redraw_guard;
mod remote_chats;
mod remote_tabs;
pub mod rename_modal;
mod resume_last;
pub(crate) mod right_panel;
#[cfg(test)]
mod routine_row_tests;
pub mod runtime;
mod saved_sidebar;
pub mod secondary;
mod secondary_fallback;
mod secret_field;
mod secret_prompt_modal;
pub mod self_update;
pub(crate) mod server_label;
mod session_switcher;
pub(crate) mod settings_fast_glue;
#[cfg(test)]
mod settings_truth_tests;
mod settings_windows;
mod share_project;
mod shell_links;
mod sidebar_order_glue;
mod slash_flags;
mod sound_prefs;
mod speech_glue;
pub(crate) mod ssh_machine;
mod stage_texture;
mod starter_lines;
mod startup_log;
pub mod state_presets;
pub(crate) mod status_card;
pub(crate) mod status_hold;
mod status_menu;
mod status_order_glue;
mod status_stack_controls_glue;
pub(crate) mod status_stack_glue;
pub(crate) mod subagent_glue;
mod system_power;
mod tab_actions;
mod tab_menu_glue;
mod tabs_file;
mod teammate_waits_glue;
pub(crate) mod text_prefs;
pub(crate) mod theme_glue;
mod toast_errors;
mod toast_life;
mod toast_ttl;
mod tool_output_glue;
mod tray_glue;
mod unsent_disk;
mod unsent_glue;
mod update_notices;
pub mod upstream;
mod usage_offer;
mod voice_barge;
mod voice_call;
mod voice_conv;
pub mod voice_ctrl;
mod voice_io;
mod voice_lines;
mod voice_loop;
mod voice_mic;
mod voice_start;
mod wake_feed;
mod wake_glue;
mod wake_phrase;
mod wheel_zoom;
pub mod window_bounds;
mod window_controls_glue;
mod window_place;
pub mod window_tabs;
pub mod workspace;
mod workspace_actions;
mod workspace_keys;
mod workspace_keys_extra;
mod workspace_move_glue;
mod workspace_mutations;

#[cfg(test)]
mod composer_menus_parity_tests;
#[cfg(test)]
mod field_menu_tests;
#[cfg(test)]
mod hover_focus_tests;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod overview_layout_tests;
#[cfg(test)]
mod prompt_suggestion_tests;
#[cfg(test)]
mod scheduled_report_tests;
#[cfg(test)]
mod status_bar_redraw_tests;
#[cfg(test)]
mod subagent_glue_tests;
#[cfg(test)]
mod workspace_tests;

use std::iter::Peekable;
use std::path::PathBuf;

use wings_ui::ThemeMode;

pub use bootstrap::{
    BootstrapRoot, ConnectionStub, init_app_log, open_main_window, register_production_keychain,
    resolve_default_fixture_path,
};
pub use fixture_loader::{LoadedWorkspace, STATE_PRESET_IDS, apply_state_preset};
#[cfg(any(unix, windows))]
pub use globals::{InstanceGuard, handle_second_instance, listen_for_second_instances};
pub use globals::{
    KeepAwakeGlobal, ProtocolClientGlobal, RuntimeGlobal, SoundsGlobal, WebViewHostGlobal,
    WingsAppGlobals, register_globals, webview_count,
};
pub use network_glue::install as install_network_watch;
pub use runtime::{Inbox, RuntimeHandle, Wake, open_credential_store};
pub use secondary::{SECONDARY_IDLE_TTL, SecondaryRouteRequest, SecondarySurfaceHost};
pub use upstream::GatewayPortalUpstream;
pub use workspace::{ConnectionMode, WingsWorkspace};

/// Registers GPUI's global system-notification response handler once per app instance.
pub fn install_notification_response_handler(cx: &mut gpui::App) {
    live_bridge::native_notify::install_notification_response_handler(cx);
}

/// Executable and config directory identifier.
pub const APP_NAME: &str = "hermes-wings";

/// User-facing application display name.
pub const APP_DISPLAY_NAME: &str = "Hermes Wings";

/// Package version from `Cargo.toml`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default Portal visual skin identifier.
pub const DEFAULT_SKIN: &str = "portal";

const MIN_CLI_WINDOW_WIDTH: u32 = 320;
const MIN_CLI_WINDOW_HEIGHT: u32 = 240;
const MAX_CLI_WINDOW_DIM: u32 = 16_384;
const HERMES_DEEP_LINK_SCHEME: &str = "hermes://";
const HERMES_DEV_DEEP_LINK_SCHEME: &str = "hermes-dev://";

fn matched_hermes_scheme(arg: &str, allow_dev: bool) -> Option<&'static str> {
    let matches = |scheme: &str| {
        arg.get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    };
    if matches(HERMES_DEEP_LINK_SCHEME) {
        Some(HERMES_DEEP_LINK_SCHEME)
    } else if allow_dev && matches(HERMES_DEV_DEEP_LINK_SCHEME) {
        Some(HERMES_DEV_DEEP_LINK_SCHEME)
    } else {
        None
    }
}

fn has_hermes_scheme(arg: &str) -> bool {
    matched_hermes_scheme(arg, cfg!(debug_assertions)).is_some()
}

pub(crate) fn is_valid_deep_link_with_dev(arg: &str, allow_dev: bool) -> bool {
    matched_hermes_scheme(arg, allow_dev).is_some_and(|scheme| {
        arg.len() > scheme.len() && !arg.chars().any(|c| c.is_control() || c.is_whitespace())
    })
}

fn is_valid_deep_link(arg: &str) -> bool {
    is_valid_deep_link_with_dev(arg, cfg!(debug_assertions))
}

fn strip_cli_ctrl(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.chars().all(|c| !c.is_control()) {
        return raw.into();
    }
    let (b, mut i, mut out) = (raw.as_bytes(), 0, String::with_capacity(raw.len()));
    let run = |j, lo, hi| {
        b[j..]
            .iter()
            .take_while(|&&x| (lo..=hi).contains(&x) && !matches!(x, b'?' | b'#'))
            .count()
    };
    while i < b.len() {
        let (b0, b1) = (b[i], b.get(i + 1).copied());
        let (esc, c1) = (
            b0 == 0x1b && b1 == Some(b'['),
            b0 == 0xc2 && b1 == Some(0x9b),
        );
        if esc || c1 {
            let mut j = i + 2;
            j += run(j, 0x30, 0x3f);
            j += run(j, 0x20, 0x2f);
            // Exclude `@` (0x40) so a CSI sequence cannot swallow the userinfo delimiter.
            let fin = |&f| (j > i + 2 || b"mHJK".contains(&f)) && (0x41..=0x7e).contains(&f);
            i = if b.get(j).is_some_and(fin) {
                j + 1
            } else {
                i + 1 + usize::from(c1)
            };
        } else if let Some(c) = raw[i..].chars().next() {
            if !c.is_control() {
                out.push(c);
            }
            i += c.len_utf8();
        }
    }
    out.into()
}

fn redact_cli_arg(raw: &str) -> String {
    let owned = strip_cli_ctrl(raw);
    let t = owned.trim();
    if let Some((base, sfx)) = t.split_once(['?', '#']) {
        let (pfx, rest) = base
            .split_once("://")
            .map_or((None, base), |(s, r)| (Some(s), r));
        let (auth, path) = rest.split_once(['/', '\\']).unwrap_or((rest, ""));
        let port = |p: &str| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok();
        let colon = auth
            .split_once(':')
            .is_some_and(|(_, p)| path.is_empty() || !port(p));
        let ambiguous = pfx.is_some_and(|s| s.contains(':')) || colon || auth.starts_with('[');
        if !auth.contains('@') && ambiguous && !path.contains('@') && sfx.contains('@') {
            return "[redacted]".to_owned();
        }
    }
    crate::runtime::redact_display_url(t)
}

/// Enables process-wide test isolation guards blocking real OS webviews and
/// real OS keychain operations.
///
/// Downstream binary and integration tests must call this before constructing
/// stores, hosts, or platform wrappers because dependency crates are compiled
/// without their own `cfg(test)` flag active.
pub fn install_test_guards() {
    wings_webview::guards::deny_real_web_view();
    wings_platform::deny_real_web_view();
    wings_protocol::credentials::deny_os_keychain();
    wings_platform::audio_in::deny_real_audio_in();
}

/// Returns all composed workspace library crate identifiers.
pub fn composed_crates() -> [&'static str; 12] {
    [
        wings_protocol::CRATE_NAME,
        wings_tokens::CRATE_NAME,
        wings_icons::CRATE_NAME,
        wings_i18n::CRATE_NAME,
        wings_ui::CRATE_NAME,
        wings_shell::CRATE_NAME,
        wings_sidebar::CRATE_NAME,
        wings_transcript::CRATE_NAME,
        wings_composer::CRATE_NAME,
        wings_overview::CRATE_NAME,
        wings_webview::CRATE_NAME,
        wings_platform::CRATE_NAME,
    ]
}

/// Returns the type symbol for the GPUI platform entry point without launching a window.
pub fn platform_entrypoint() -> &'static str {
    std::any::type_name_of_val(&gpui_platform::application)
}

/// Parsed command-line options controlling `hermes-wings` startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeOptions {
    pub gateway_url: Option<String>,
    pub token_env: Option<String>,
    pub fixture_mode: bool,
    pub fixture_path: Option<PathBuf>,
    pub state_preset: Option<String>,
    pub window_size: Option<(u32, u32)>,
    pub fonts_dir: Option<PathBuf>,
    pub exit_after_ms: Option<u64>,
    pub list_states: bool,
    pub webapp_dir: Option<PathBuf>,
    pub single_instance_enabled: bool,
    pub theme_mode: ThemeMode,
    pub theme_explicit: bool,
    pub skin: String,
    pub skin_explicit: bool,
    pub headless_smoke: bool,
    pub show_version: bool,
    pub show_help: bool,
    pub parse_error: Option<String>,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            gateway_url: None,
            token_env: None,
            fixture_mode: false,
            fixture_path: None,
            state_preset: None,
            window_size: None,
            fonts_dir: None,
            exit_after_ms: None,
            list_states: false,
            webapp_dir: None,
            single_instance_enabled: true,
            theme_mode: ThemeMode::Dark,
            theme_explicit: false,
            skin: DEFAULT_SKIN.to_owned(),
            skin_explicit: false,
            headless_smoke: false,
            show_version: false,
            show_help: false,
            parse_error: None,
        }
    }
}

fn take_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    iter: &mut Peekable<std::slice::Iter<'a, String>>,
) -> Result<&'a str, String> {
    if let Some(val) = inline {
        if val.is_empty() {
            return Err(format!("{flag} requires a non-empty value"));
        }
        return Ok(val);
    }
    iter.next()
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_theme(raw: &str) -> Result<ThemeMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Ok(ThemeMode::Dark),
        "light" => Ok(ThemeMode::Light),
        other => Err(format!(
            "unsupported --theme value '{other}' (expected 'dark' or 'light')"
        )),
    }
}

/// Validates `raw` against the built-in themes, returning the canonical name.
pub fn parse_skin(raw: &str) -> Result<&'static str, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    let shipped = wings_tokens::themes::generated::THEMES;
    let names = || std::iter::once(DEFAULT_SKIN).chain(shipped.iter().map(|theme| theme.name));
    names().find(|name| *name == normalized).ok_or_else(|| {
        let names = names().collect::<Vec<_>>().join(", ");
        format!("unsupported --skin value '{normalized}' (expected one of: {names})")
    })
}

fn parse_size(raw: &str) -> Result<(u32, u32), String> {
    let normalized = raw.trim();
    let (w_str, h_str) = normalized
        .split_once('x')
        .or_else(|| normalized.split_once('X'))
        .ok_or_else(|| format!("invalid --size '{raw}' (expected WxH, e.g. 1440x900)"))?;
    let w: u32 = w_str
        .parse()
        .map_err(|_| format!("invalid --size width '{w_str}'"))?;
    let h: u32 = h_str
        .parse()
        .map_err(|_| format!("invalid --size height '{h_str}'"))?;
    if !(MIN_CLI_WINDOW_WIDTH..=MAX_CLI_WINDOW_DIM).contains(&w)
        || !(MIN_CLI_WINDOW_HEIGHT..=MAX_CLI_WINDOW_DIM).contains(&h)
    {
        return Err(format!(
            "--size {w}x{h} out of range ({MIN_CLI_WINDOW_WIDTH}x{MIN_CLI_WINDOW_HEIGHT}..={MAX_CLI_WINDOW_DIM}x{MAX_CLI_WINDOW_DIM})"
        ));
    }
    Ok((w, h))
}

fn parse_u64(flag: &str, raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid {flag} value '{raw}' (expected non-negative integer)"))
}

/// Parses CLI arguments (excluding `argv[0]`) into [`RuntimeOptions`].
///
/// Unknown flags or malformed flag values populate [`RuntimeOptions::parse_error`]
/// rather than panicking so callers can exit cleanly with status 2.
pub fn parse_args(args: &[String]) -> RuntimeOptions {
    let mut opts = RuntimeOptions::default();
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        // macOS LaunchServices appends a process serial number flag on bundle launch.
        if arg.starts_with("-psn_") {
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (arg.as_str(), None),
        };
        let res: Result<(), String> = match flag {
            "--gateway" => take_value("--gateway", inline, &mut iter).map(|v| {
                opts.gateway_url = Some(v.to_owned());
            }),
            "--token-env" => take_value("--token-env", inline, &mut iter).map(|v| {
                opts.token_env = Some(v.to_owned());
            }),
            "--webapp-dir" => take_value("--webapp-dir", inline, &mut iter).map(|v| {
                opts.webapp_dir = Some(PathBuf::from(v));
            }),
            "--fonts-dir" => take_value("--fonts-dir", inline, &mut iter).map(|v| {
                opts.fonts_dir = Some(PathBuf::from(v));
            }),
            "--state" => take_value("--state", inline, &mut iter).map(|v| {
                opts.state_preset = Some(v.to_owned());
            }),
            "--size" => take_value("--size", inline, &mut iter)
                .and_then(parse_size)
                .map(|dims| {
                    opts.window_size = Some(dims);
                }),
            "--exit-after-ms" => take_value("--exit-after-ms", inline, &mut iter)
                .and_then(|v| parse_u64("--exit-after-ms", v))
                .map(|ms| {
                    opts.exit_after_ms = Some(ms);
                }),
            "--theme" => take_value("--theme", inline, &mut iter)
                .and_then(parse_theme)
                .map(|mode| {
                    opts.theme_mode = mode;
                    opts.theme_explicit = true;
                }),
            "--skin" => take_value("--skin", inline, &mut iter)
                .and_then(parse_skin)
                .map(|skin| {
                    opts.skin = skin.to_owned();
                    opts.skin_explicit = true;
                }),
            "--fixture" => {
                let candidate = inline.or_else(|| {
                    iter.next_if(|next| !next.starts_with('-') && !has_hermes_scheme(next))
                        .map(String::as_str)
                });
                match candidate {
                    Some("") => Err("--fixture requires a non-empty path".to_owned()),
                    Some(val) => {
                        opts.fixture_mode = true;
                        opts.fixture_path = Some(PathBuf::from(val));
                        Ok(())
                    }
                    None => {
                        opts.fixture_mode = true;
                        Ok(())
                    }
                }
            }
            "--list-states" if inline.is_none() => {
                opts.list_states = true;
                Ok(())
            }
            "--no-single-instance" if inline.is_none() => {
                opts.single_instance_enabled = false;
                Ok(())
            }
            "--check-startup" if inline.is_none() => {
                opts.headless_smoke = true;
                Ok(())
            }
            "--version" | "-V" if inline.is_none() => {
                opts.show_version = true;
                Ok(())
            }
            "--help" | "-h" if inline.is_none() => {
                opts.show_help = true;
                Ok(())
            }
            other if inline.is_none() && has_hermes_scheme(other) => {
                if is_valid_deep_link(other) {
                    Ok(())
                } else {
                    Err(format!("invalid deep link: {}", redact_cli_arg(other)))
                }
            }
            other => Err(format!("unknown argument: {}", redact_cli_arg(other))),
        };
        if let Err(err) = res {
            opts.parse_error = Some(err);
            break;
        }
    }
    opts
}

/// Returns the formatted `--version` output line.
pub fn version_line() -> String {
    format!(
        "{APP_NAME} {APP_VERSION} (source {}; baseline {})",
        self_update::version(),
        wings_protocol::BASELINE_REV
    )
}

/// Returns the `--help` usage text.
pub fn help_text() -> &'static str {
    concat!(
        "Usage: hermes-wings [OPTIONS]\n\n",
        "Options:\n",
        "  --gateway <url>         Gateway HTTP(S)/WS(S) endpoint URL\n",
        "  --token-env <var>       Environment variable holding a gateway bearer token\n",
        "  --webapp-dir <path>     Path to bundled Portal dist-webapp directory\n",
        "  --fonts-dir <path>      Directory containing .ttf/.otf Portal fonts\n",
        "  --theme <dark|light>    Initial Portal color scheme (default: dark)\n",
        "  --skin <name>           Initial Portal skin: portal, noir, mono (default: portal)\n",
        "  --fixture [path]        Enable fixture mode (optionally loading golden-state JSON)\n",
        "  --state <id>            Apply one of the 32 visual state presets\n",
        "  --size <WxH>            Override initial window size (e.g. 1440x900)\n",
        "  --exit-after-ms <N>     Exit cleanly with status 0 after N milliseconds\n",
        "  --list-states           Print all 32 supported state preset IDs and exit 0\n",
        "  --no-single-instance    Disable per-config single-instance locking\n",
        "  --check-startup         Verify startup invariants headlessly and exit 0\n",
        "  -V, --version           Print version information and exit\n",
        "  -h, --help              Print this help message and exit\n",
    )
}

/// Formats the headless `--check-startup` status line.
pub fn startup_summary(options: &RuntimeOptions, webviews: usize) -> String {
    let theme = if options.theme_mode.is_dark() {
        "dark"
    } else {
        "light"
    };
    format!(
        "{APP_NAME} {APP_VERSION} baseline={} crates={} webviews={webviews} theme={theme} skin={} single_instance={} fixture={} os_keychain_denied={} real_web_view_denied={}",
        wings_protocol::BASELINE_REV,
        composed_crates().len(),
        options.skin,
        options.single_instance_enabled,
        options.fixture_mode,
        wings_protocol::credentials::os_keychain_denied(),
        wings_webview::guards::real_web_view_denied(),
    )
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
