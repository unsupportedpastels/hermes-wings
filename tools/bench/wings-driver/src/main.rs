//! Runs the real Wings app without a display server, for `tools/bench`.
//!
//! The Linux build of Wings has no window system compiled in. This starts the
//! same app code on a small platform of its own: real worker threads, real
//! timers and real network traffic, frames held to 60 per second, and
//! commands on stdin, one per line:
//!
//! ```text
//! move X Y | click X Y | wheel X Y DY | type TEXT | key KEYSTROKE
//! hide | show | frames | quit
//! ```
//!
//! With `BENCH_FRAMEBUFFER` set, every frame is drawn by the software renderer
//! and copied there as raw BGRX. Without it nothing is drawn, which leaves the
//! app's own work: network, parsing, layout and building the scene.

mod dispatcher;
mod platform;
mod window;

use gpui::Application;
use wings_app::bootstrap::{open_main_window, resolve_fonts_dir};
use wings_app::fonts::{attach_fonts_into_assets, load_fonts_from_assets, scan_font_assets};
use wings_app::globals::register_globals;
use wings_app::runtime::RuntimeHandle;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = wings_app::parse_args(&args);
    assert!(options.parse_error.is_none(), "{:?}", options.parse_error);
    let _ = wings_app::init_app_log();
    let fonts = resolve_fonts_dir(options.fonts_dir.as_deref()).map(|dir| scan_font_assets(&dir));
    let (assets, paths) =
        attach_fonts_into_assets(wings_ui::WingsAssets::new(), fonts.unwrap_or_default());
    Application::with_platform(platform::BenchPlatform::new())
        .with_assets(assets)
        .run(move |cx| {
            let _ = load_fonts_from_assets(cx, &paths);
            register_globals(cx, options, Some(RuntimeHandle::start()));
            open_main_window(cx);
            cx.activate(true);
        });
}
