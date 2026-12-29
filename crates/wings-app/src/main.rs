//! Thin `hermes-wings` binary composing the Wings workspace crates.

#![cfg_attr(all(not(debug_assertions), not(test)), windows_subsystem = "windows")]

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

#[cfg(any(unix, windows))]
use wings_app::WingsWorkspace;
use wings_app::bootstrap::{
    init_app_log, install_app_menus, open_main_window, quit_app, register_production_keychain,
    resolve_fonts_dir, start_marks,
};
use wings_app::fixture_loader::{LoadedWorkspace, STATE_PRESET_IDS, apply_state_preset};
use wings_app::fonts::{attach_fonts_into_assets, load_fonts_from_assets, scan_font_assets};
use wings_app::globals::deep_link::{MAX_DEEP_LINK_BATCH, dispatch_deep_link, extract_deep_links};
use wings_app::globals::{evict_webview_host, evict_webview_host_for_window, register_globals};
use wings_app::runtime::RuntimeHandle;
use wings_app::{
    APP_DISPLAY_NAME, RuntimeOptions, composed_crates, help_text, install_test_guards, parse_args,
    platform_entrypoint, startup_summary, version_line,
};
use wings_ui::{PortalAccent, Theme, WingsAssets};
use wings_webview::WebViewHost;

/// Process-wide application identifier (matches Windows `AppUserModelId` and
/// macOS bundle identifier).
const APP_USER_MODEL_ID: &str = "ai.nousresearch.hermes.wings";

fn run_headless_smoke(options: &RuntimeOptions) -> ExitCode {
    install_test_guards();
    let _crates = composed_crates();
    let _entrypoint = platform_entrypoint();
    let host = WebViewHost::new();
    let mut line = startup_summary(options, host.view_count());

    if let Some(path) = options.fixture_path.as_deref() {
        let mut ws = match LoadedWorkspace::load_from_path(path) {
            Ok(ws) => ws,
            Err(err) => {
                eprintln!("hermes-wings: {err}");
                return ExitCode::from(2);
            }
        };
        if let Some(state_id) = options.state_preset.as_deref() {
            let plain = Theme::new(options.theme_mode, PortalAccent::default());
            let mut theme = plain.with_builtin(&options.skin).unwrap_or(plain);
            let mut shell = ws.initial_shell_state(options.theme_mode);
            if !apply_state_preset(&mut ws, &mut theme, &mut shell, state_id) {
                eprintln!("hermes-wings: unknown --state preset '{state_id}'");
                return ExitCode::from(2);
            }
            line.push_str(&format!(" state={state_id}"));
        }
        line.push(' ');
        line.push_str(&ws.summary_tokens());
        if let Some(session_id) = ws.active_session_id.as_deref() {
            line.push_str(&format!(
                " active_session={session_id} overview_items={}",
                ws.overview.items.total()
            ));
        }
    } else if let Some(state_id) = options.state_preset.as_deref() {
        if !STATE_PRESET_IDS.contains(&state_id) {
            eprintln!("hermes-wings: unknown --state preset '{state_id}'");
            return ExitCode::from(2);
        }
        line.push_str(&format!(" state={state_id}"));
    }

    println!("{line}");
    ExitCode::SUCCESS
}

#[cfg(any(unix, windows))]
fn build_handoff(
    raw: impl IntoIterator<Item = std::ffi::OsString>,
) -> wings_platform::single_instance::Handoff {
    let mut handoff = wings_platform::single_instance::Handoff::from_args(raw);
    for arg in handoff.argv.iter_mut().skip(1) {
        wings_app::globals::deep_link::normalize_hermes_scheme(arg);
    }
    handoff
}

#[cfg(any(unix, windows))]
fn acquire_single_instance(
    options: &RuntimeOptions,
) -> Option<wings_platform::single_instance::Primary> {
    if !options.single_instance_enabled {
        return None;
    }
    let dir = wings_platform::app_log::config_dir()?;
    let handoff = build_handoff(std::env::args_os());
    wings_platform::single_instance::startup(&dir, &handoff)
}

#[cfg(any(unix, windows))]
fn log_relaunch_line(line: &str) {
    if !wings_protocol::credentials::os_keychain_denied()
        && let Some(dir) = wings_platform::app_log::config_dir()
    {
        let _ = wings_platform::app_log::append_line_in(&dir, line);
    }
}

#[cfg(any(unix, windows))]
fn dispatch_handoff_deep_links(
    handoff: &wings_platform::single_instance::Handoff,
    cx: &mut gpui::App,
) {
    let links = extract_deep_links(handoff.argv.get(1..).unwrap_or(&[]));
    if !links.is_empty() {
        // Defer behind any async `open_main_window` task queued above.
        cx.spawn(async move |cx| {
            cx.update(|cx| {
                for url in links {
                    dispatch_deep_link(&url, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(any(unix, windows))]
fn attach_single_instance(primary: wings_platform::single_instance::Primary, cx: &mut gpui::App) {
    wings_app::globals::listen_for_second_instances(primary, cx, |handoff, cx| {
        let line =
            wings_app::globals::handle_second_instance::<WingsWorkspace>(handoff, cx, |cx| {
                open_main_window(cx);
                cx.activate(true);
            });
        log_relaunch_line(&line);
        dispatch_handoff_deep_links(handoff, cx);
    });
}

#[cfg(any(unix, windows))]
fn release_instance_guard(cx: &mut gpui::App) {
    if cx.has_global::<wings_app::InstanceGuard>() {
        drop(cx.remove_global::<wings_app::InstanceGuard>());
    }
}

fn collect_utf8_args(
    raw: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Vec<String>, &'static str> {
    raw.into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "command-line argument contains invalid UTF-8")
        })
        .collect()
}

fn flush_stdio() {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtocolCommand {
    Register { force: bool },
    Unregister,
}

const PROTOCOL_VALUE_FLAGS: &[&str] = &[
    "--gateway",
    "--token-env",
    "--webapp-dir",
    "--fonts-dir",
    "--state",
    "--size",
    "--exit-after-ms",
    "--theme",
    "--skin",
];

const PROTOCOL_HELP_TEXT: &str = concat!(
    "  --register-protocol     Register hermes:// handler for this exe (Windows, Linux)\n",
    "  --force                 With --register-protocol, replace another handler\n",
    "  --unregister-protocol   Remove hermes:// handler if owned by this exe (Windows, Linux)\n",
);

fn parse_protocol_command(args: &[String]) -> Result<Option<ProtocolCommand>, &'static str> {
    let mut register = false;
    let mut unregister = false;
    let mut force = false;
    let mut has_other = false;
    let mut skip_next = false;

    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg.starts_with("-psn_") {
            continue;
        }
        if PROTOCOL_VALUE_FLAGS.contains(&arg.as_str()) {
            has_other = true;
            skip_next = true;
            continue;
        }
        match arg.as_str() {
            "--register-protocol" => register = true,
            "--unregister-protocol" => unregister = true,
            "--force" => force = true,
            _ => has_other = true,
        }
    }

    if !register && !unregister && !force {
        return Ok(None);
    }
    if has_other {
        return Err("protocol registration flags cannot be combined with other arguments");
    }
    if register && unregister {
        return Err("cannot combine --register-protocol and --unregister-protocol");
    }
    if unregister && force {
        return Err("--force is only valid with --register-protocol");
    }
    if force && !register {
        return Err("--force requires --register-protocol");
    }
    Ok(Some(if register {
        ProtocolCommand::Register { force }
    } else {
        ProtocolCommand::Unregister
    }))
}

fn format_protocol_result(
    command: ProtocolCommand,
    register_fn: impl FnOnce(
        bool,
    ) -> Result<
        wings_platform::ProtocolRegOutcome,
        wings_platform::ProtocolRegError,
    >,
    unregister_fn: impl FnOnce() -> Result<
        wings_platform::ProtocolUnregOutcome,
        wings_platform::ProtocolRegError,
    >,
) -> Result<String, String> {
    match command {
        ProtocolCommand::Register { force } => match register_fn(force) {
            Ok(outcome) => Ok(outcome.to_string()),
            Err(err @ wings_platform::ProtocolRegError::OwnedByOther(_)) if !force => {
                Err(format!("{err} (pass --force to overwrite)"))
            }
            Err(err) => Err(err.to_string()),
        },
        ProtocolCommand::Unregister => unregister_fn()
            .map(|outcome| outcome.to_string())
            .map_err(|err| err.to_string()),
    }
}

fn dispatch_protocol_cli(args: &[String]) -> Option<ExitCode> {
    let command = match parse_protocol_command(args) {
        Ok(None) => return None,
        Ok(Some(command)) => Ok(command),
        Err(err) => Err(err),
    };
    wings_platform::attach_parent_console_if_needed(true);
    let code = match command {
        Ok(cmd) => match format_protocol_result(
            cmd,
            wings_platform::register_protocol_for_current_exe,
            wings_platform::unregister_protocol_for_current_exe,
        ) {
            Ok(msg) => {
                println!("hermes-wings: {msg}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("hermes-wings: {err}");
                ExitCode::from(1)
            }
        },
        Err(err) => {
            eprintln!("hermes-wings: {err}");
            ExitCode::from(2)
        }
    };
    flush_stdio();
    Some(code)
}

fn options_need_console(options: &RuntimeOptions) -> bool {
    options.parse_error.is_some()
        || options.show_help
        || options.show_version
        || options.list_states
        || options.headless_smoke
}

fn dispatch_cli(options: &RuntimeOptions) -> Option<ExitCode> {
    let needs_console = options_need_console(options);
    wings_platform::attach_parent_console_if_needed(needs_console);
    if !needs_console {
        return None;
    }
    let code = if let Some(err) = &options.parse_error {
        eprintln!("hermes-wings: {err}");
        eprintln!("{}{PROTOCOL_HELP_TEXT}", help_text());
        ExitCode::from(2)
    } else if options.show_help {
        println!("{}{PROTOCOL_HELP_TEXT}", help_text());
        ExitCode::SUCCESS
    } else if options.show_version {
        println!("{}", version_line());
        ExitCode::SUCCESS
    } else if options.list_states {
        for id in STATE_PRESET_IDS {
            println!("{id}");
        }
        ExitCode::SUCCESS
    } else {
        run_headless_smoke(options)
    };
    flush_stdio();
    Some(code)
}

fn main() -> ExitCode {
    let args = match collect_utf8_args(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(err) => {
            wings_platform::attach_parent_console_if_needed(true);
            eprintln!("hermes-wings: {err}");
            flush_stdio();
            return ExitCode::from(2);
        }
    };
    if args == ["--wings-swap"] || args == ["--wings-recover"] {
        return match wings_app::self_update::helper(args[0] == "--wings-recover") {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Hermes Wings: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(code) = dispatch_protocol_cli(&args) {
        return code;
    }
    start_marks::mark("main");
    let options = parse_args(&args);
    if let Some(code) = dispatch_cli(&options) {
        return code;
    }

    let updates = !options.fixture_mode && !wings_protocol::credentials::os_keychain_denied();
    if updates && wings_app::self_update::recover_at_start().unwrap_or(false) {
        return ExitCode::SUCCESS;
    }
    #[cfg(any(unix, windows))]
    let instance = acquire_single_instance(&options);
    let _running = match updates.then(wings_app::self_update::reader).transpose() {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return ExitCode::FAILURE,
        Err(_) => None,
    };
    let updates_enabled = _running.is_some();

    let (url_tx, url_rx) = async_channel::unbounded::<String>();
    // `args` already excludes argv[0] (skipped in `collect_utf8_args` above).
    for url in extract_deep_links(&args) {
        let _ = url_tx.try_send(url);
    }

    start_marks::mark("single instance");
    let _ = init_app_log();
    let watched = !options.fixture_mode && options.single_instance_enabled;
    let crashed = watched
        && !wings_protocol::credentials::os_keychain_denied()
        && wings_app::crash_notice::begin();
    if !options.fixture_mode {
        wings_protocol::net_proxy::set_system_reader(wings_platform::system_proxy::read);
        wings_protocol::ssh_remote::clean_leftovers();
    }
    wings_app::bootstrap::perf_log::init();
    let _ = register_production_keychain();

    start_marks::mark("storage");
    let discovered_fonts = resolve_fonts_dir(options.fonts_dir.as_deref())
        .map(|dir| scan_font_assets(&dir))
        .unwrap_or_default();
    let (assets, font_paths) = attach_fonts_into_assets(WingsAssets::new(), discovered_fonts);

    start_marks::mark("fonts read");
    wings_platform::font_smoothing::disable_default_smoothing();
    #[cfg(target_os = "linux")]
    let app = if wings_webview::linux::prefer_xwayland() {
        gpui_platform::linux(gpui::WindowingModes::X11)
    } else {
        gpui_platform::application()
    };
    #[cfg(not(target_os = "linux"))]
    let app = gpui_platform::application();
    let app = app.with_assets(assets);
    app.on_open_urls(move |urls| {
        for url in urls.into_iter().take(MAX_DEEP_LINK_BATCH) {
            let _ = url_tx.try_send(url);
        }
    });
    app.run(move |cx| {
        start_marks::mark("system ready");
        cx.set_app_identity(APP_USER_MODEL_ID, APP_DISPLAY_NAME);
        wings_app::install_notification_response_handler(cx);
        let _ = load_fonts_from_assets(cx, &font_paths);
        start_marks::mark("fonts added");
        if options.state_preset.is_none() {
            cx.set_reduce_motion(wings_platform::prefers_reduced_motion());
        }

        let runtime = if options.fixture_mode {
            None
        } else {
            Some(RuntimeHandle::start())
        };

        let exit_after_ms = options.exit_after_ms;
        register_globals(cx, options, runtime);
        start_marks::mark("settings");
        wings_app::install_network_watch(cx);
        install_app_menus(cx);
        if updates_enabled {
            wings_app::self_update::start(cx);
        }
        start_marks::mark("menus");

        #[cfg(any(unix, windows))]
        if let Some(primary) = instance {
            attach_single_instance(primary, cx);
        }

        if crashed {
            wings_app::crash_notice::tell(cx);
        }
        cx.on_app_quit(|cx| {
            wings_platform::crash_record::mark_clean();
            wings_app::first_run::shutdown_local_backend(cx);
            evict_webview_host(cx);
            // The system can end the app without asking it to quit first.
            wings_app::globals::shut_down_runtime(cx);
            wings_app::plugin_watcher::shared_watcher().stop_all();
            wings_protocol::ssh_remote::shutdown();
            wings_app::prefs::flush_pending_saves();
            wings_app::window_bounds::capture_and_flush_all(cx);
            wings_app::window_tabs::flush(cx);
            wings_app::connect_card::flush_pending_persists();
            wings_app::upstream::library_index::flush_pending_saves();
            wings_app::bootstrap::perf_log::flush();
            #[cfg(any(unix, windows))]
            release_instance_guard(cx);
            async {}
        })
        .detach();

        cx.on_window_closed(|cx, window_id| {
            wings_ui::tour_marks::forget(window_id);
            if cx.windows().is_empty() {
                wings_app::first_run::shutdown_local_backend(cx);
                evict_webview_host(cx);
                wings_app::prefs::flush_pending_saves();
                wings_app::window_bounds::flush_pending_saves();
                wings_app::window_tabs::flush(cx);
                wings_app::connect_card::flush_pending_persists();
                wings_app::bootstrap::perf_log::flush();
                #[cfg(any(unix, windows))]
                release_instance_guard(cx);
                quit_app(cx);
            } else {
                evict_webview_host_for_window(window_id, cx);
                wings_app::window_bounds::flush_pending_saves();
            }
        })
        .detach();

        open_main_window(cx);
        cx.activate(true);
        cx.spawn(async move |cx| {
            while let Ok(url) = url_rx.recv().await {
                cx.update(|cx| dispatch_deep_link(&url, cx));
            }
        })
        .detach();

        if let Some(ms) = exit_after_ms {
            let timer = cx.background_executor().timer(Duration::from_millis(ms));
            cx.spawn(async move |cx| {
                timer.await;
                cx.update(|cx| {
                    wings_app::first_run::shutdown_local_backend(cx);
                    wings_app::prefs::flush_pending_saves();
                    wings_app::window_bounds::capture_and_flush_all(cx);
                    wings_app::window_tabs::flush(cx);
                    wings_app::connect_card::flush_pending_persists();
                    wings_app::bootstrap::perf_log::flush();
                    #[cfg(any(unix, windows))]
                    release_instance_guard(cx);
                    quit_app(cx);
                });
            })
            .detach();
        }
    });
    wings_platform::crash_record::mark_clean();
    wings_protocol::ssh_remote::shutdown();
    wings_app::prefs::flush_pending_saves();
    wings_app::window_bounds::flush_pending_saves();
    wings_app::connect_card::flush_pending_persists();
    wings_app::bootstrap::perf_log::flush();

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_composes_all_twelve_library_crates() {
        install_test_guards();
        let crates = composed_crates();
        assert_eq!(crates.len(), 12);
        assert_eq!(crates[0], "wings-protocol");
        assert_eq!(crates[11], "wings-platform");
        assert!(platform_entrypoint().contains("application"));
    }

    #[test]
    fn collect_utf8_args_accepts_valid_and_rejects_non_utf8() {
        use std::ffi::OsString;
        assert_eq!(
            collect_utf8_args([
                OsString::from("--version"),
                OsString::from("--skin=obsidian")
            ]),
            Ok(vec!["--version".to_owned(), "--skin=obsidian".to_owned()])
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad = OsString::from_vec(vec![b'a', 0xff]);
            assert!(collect_utf8_args([OsString::from("--help"), bad]).is_err());
        }
        #[cfg(any(unix, windows))]
        {
            let handoff = build_handoff([
                OsString::from("hermes-wings"),
                OsString::from("HERMES://open?token=abc"),
            ]);
            assert!(handoff.has_deep_link());
            assert_eq!(handoff.argv[1], "hermes://open?token=abc");
        }
    }

    #[test]
    fn options_need_console_covers_all_cli_exit_paths() {
        let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

        for console_args in [
            &["-h"][..],
            &["--help"][..],
            &["-V"][..],
            &["--version"][..],
            &["--list-states"][..],
            &["--check-startup"][..],
            &["--fixture", "--check-startup"][..],
            &["--unknown-flag"][..],
            &["--theme", "invalid"][..],
            &["--help=1"][..],
            &["--state"][..],
            &["hermes://"][..],
        ] {
            let opts = parse_args(&to_vec(console_args));
            assert!(
                options_need_console(&opts),
                "expected console for {console_args:?}"
            );
        }

        for gui_args in [
            &[][..],
            &["--fixture"][..],
            &["--skin=noir"][..],
            &["--no-single-instance"][..],
            &["--state", "--help"][..],
            &["hermes://open"][..],
        ] {
            let opts = parse_args(&to_vec(gui_args));
            assert!(
                !options_need_console(&opts),
                "did not expect console for {gui_args:?}"
            );
            assert_eq!(dispatch_cli(&opts), None);
        }

        assert_eq!(APP_USER_MODEL_ID, "ai.nousresearch.hermes.wings");
        assert_eq!(APP_DISPLAY_NAME, "Hermes Wings");
    }

    #[test]
    fn parse_and_format_protocol_cli_handles_opt_in_and_errors() {
        wings_app::install_test_guards();
        let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

        for passthrough in [
            &[][..],
            &["--help"][..],
            &["--version"][..],
            &["--fixture", "golden.json"][..],
            &["--state", "--register-protocol"][..],
            &["--gateway", "--force"][..],
            &["hermes://open"][..],
            &["--register-protocol=1"][..],
            &["--unregister-protocol=1"][..],
        ] {
            assert_eq!(
                parse_protocol_command(&to_vec(passthrough)),
                Ok(None),
                "expected passthrough for {passthrough:?}"
            );
            assert_eq!(dispatch_protocol_cli(&to_vec(passthrough)), None);
        }

        assert_eq!(
            parse_protocol_command(&to_vec(&["--register-protocol"])),
            Ok(Some(ProtocolCommand::Register { force: false }))
        );
        assert_eq!(
            parse_protocol_command(&to_vec(&["--register-protocol", "--force"])),
            Ok(Some(ProtocolCommand::Register { force: true }))
        );
        assert_eq!(
            parse_protocol_command(&to_vec(&["--force", "--register-protocol"])),
            Ok(Some(ProtocolCommand::Register { force: true }))
        );
        assert_eq!(
            parse_protocol_command(&to_vec(&["--unregister-protocol"])),
            Ok(Some(ProtocolCommand::Unregister))
        );

        for invalid in [
            &["--force"][..],
            &["--unregister-protocol", "--force"][..],
            &["--register-protocol", "--unregister-protocol"][..],
            &["--register-protocol", "--fixture"][..],
            &["--register-protocol", "hermes://open?token=secret"][..],
            &["--state", "ready", "--register-protocol"][..],
            &["--unregister-protocol", "--unknown"][..],
        ] {
            let Err(err) = parse_protocol_command(&to_vec(invalid)) else {
                panic!("expected error for {invalid:?}");
            };
            assert!(!err.contains("secret"));
            assert_eq!(
                dispatch_protocol_cli(&to_vec(invalid)),
                Some(ExitCode::from(2))
            );
        }

        let owned_err = wings_platform::ProtocolRegError::OwnedByOther(Some(
            r#""C:\Apps\Hermes.exe" "%1""#.to_owned(),
        ));
        let msg = format_protocol_result(
            ProtocolCommand::Register { force: false },
            |_| Err(owned_err.clone()),
            || unreachable!(),
        )
        .expect_err("owned register must fail");
        assert!(msg.contains("--force"));

        let unreg_msg = format_protocol_result(
            ProtocolCommand::Unregister,
            |_| unreachable!(),
            || Err(owned_err),
        )
        .expect_err("owned unregister must fail");
        assert!(!unreg_msg.contains("--force"));

        let ok_msg = format_protocol_result(
            ProtocolCommand::Register { force: true },
            |f| {
                assert!(f);
                Ok(wings_platform::ProtocolRegOutcome::Updated {
                    command: r#""C:\Apps\hermes-wings.exe" "%1""#.to_owned(),
                    forced: true,
                })
            },
            || unreachable!(),
        )
        .expect("forced register succeeds");
        assert!(ok_msg.contains("replaced"));

        let removed_msg = format_protocol_result(
            ProtocolCommand::Unregister,
            |_| unreachable!(),
            || Ok(wings_platform::ProtocolUnregOutcome::Unregistered),
        )
        .expect("unregister succeeds");
        assert!(removed_msg.contains("removed"));

        #[cfg(not(windows))]
        {
            assert_eq!(
                dispatch_protocol_cli(&to_vec(&["--register-protocol"])),
                Some(ExitCode::from(1))
            );
            assert_eq!(
                dispatch_protocol_cli(&to_vec(&["--unregister-protocol"])),
                Some(ExitCode::from(1))
            );
        }
    }

    #[test]
    fn perf_log_init_after_single_instance_and_flush_after_persists() {
        assert_eq!(wings_app::bootstrap::perf_log::MAX_EVENTS, 10_000);
        let src = include_str!("main.rs");
        let body = src
            .split_once("fn main() -> ExitCode {")
            .and_then(|(_, rest)| rest.split_once("\n#[cfg(test)]"))
            .expect("main body")
            .0;
        let lock = body
            .find("acquire_single_instance(&options)")
            .expect("single-instance lock");
        let app = body
            .find("gpui_platform::application()")
            .expect("app startup");
        let inits: Vec<usize> = body
            .match_indices("wings_app::bootstrap::perf_log::init();")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(inits.len(), 1, "expected exactly one perf_log::init()");
        assert!(inits[0] > lock && inits[0] < app);
        let persists: Vec<usize> = body
            .match_indices("wings_app::connect_card::flush_pending_persists();")
            .map(|(i, _)| i)
            .collect();
        let flushes: Vec<usize> = body
            .match_indices("wings_app::bootstrap::perf_log::flush();")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(persists.len(), 4);
        assert_eq!(flushes.len(), persists.len());
        for (p, f) in persists.into_iter().zip(flushes) {
            assert!(f > p && !body[p..f].contains("release_instance_guard"));
        }
    }
}
