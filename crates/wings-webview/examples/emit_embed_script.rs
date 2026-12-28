use std::env;
use std::path::PathBuf;
use std::process;

use wings_webview::embed::{PortalEmbedConfig, SetupPage, build_at_document_start_script};
use wings_webview::{ResolvedThemeMode, ThemeMode};

fn print_usage() {
    print!(concat!(
        "Usage: emit_embed_script [OPTIONS]\n",
        "\n",
        "Options:\n",
        "  --origin <url>       Gateway display URL\n",
        "  --route <path>       Initial route (default: /settings)\n",
        "  --theme <mode>       Theme mode: dark, light, system (default: dark)\n",
        "  --skin <name>        Theme skin (default: portal)\n",
        "  --profile <name>     Profile name (default: default)\n",
        "  --webapp-dir <path>  Webapp directory (default: .)\n",
        "  --setup <kind>       Provider setup: off, settled, later, open (default: settled)\n",
        "  -h, --help           Show this help message and exit\n",
    ));
}

fn main() {
    let mut origin = String::new();
    let mut route = "/settings".to_string();
    let mut theme = "dark".to_string();
    let mut skin = "portal".to_string();
    let mut profile = "default".to_string();
    let mut webapp_dir = PathBuf::from(".");
    let mut setup = SetupPage::Settled;

    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "-h" || flag == "--help" {
            print_usage();
            return;
        }
        let Some(val) = args.next() else {
            eprintln!("missing value for {flag}");
            process::exit(2);
        };
        match flag.as_str() {
            "--origin" => origin = val,
            "--route" => route = val,
            "--theme" => theme = val,
            "--skin" => skin = val,
            "--profile" => profile = val,
            "--webapp-dir" => webapp_dir = PathBuf::from(val),
            "--setup" => {
                setup = match val.as_str() {
                    "off" => SetupPage::Off,
                    "later" => SetupPage::Later,
                    "open" => SetupPage::Open,
                    _ => SetupPage::Settled,
                }
            }
            other => {
                eprintln!("unknown argument: {other}");
                process::exit(2);
            }
        }
    }

    let mut cfg = PortalEmbedConfig::new(webapp_dir);
    cfg.initial_route = route;
    cfg.profile = profile;
    cfg.setup = setup;
    cfg.gateway_display_url = origin;
    cfg.theme.skin = skin;
    match theme.to_ascii_lowercase().as_str() {
        "light" => {
            cfg.theme.mode = ThemeMode::Light;
            cfg.theme.resolved_mode = ResolvedThemeMode::Light;
            cfg.theme.chrome_bg = "#f7f7f7".to_string();
            cfg.theme.page_bg = "#f7f7f7".to_string();
        }
        "system" => {
            cfg.theme.mode = ThemeMode::System;
            cfg.theme.resolved_mode = ResolvedThemeMode::Dark;
        }
        "dark" => {
            cfg.theme.mode = ThemeMode::Dark;
            cfg.theme.resolved_mode = ResolvedThemeMode::Dark;
        }
        _ => {
            eprintln!("unknown theme: {theme} (expected dark, light, or system)");
            process::exit(2);
        }
    }

    match build_at_document_start_script(&cfg) {
        Ok(script) => print!("{script}"),
        Err(err) => {
            eprintln!("failed to build embed script: {err}");
            process::exit(1);
        }
    }
}
