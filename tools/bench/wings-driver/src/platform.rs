//! The smallest GPUI platform that can run the whole app: no display server,
//! no clipboard, no credentials, and commands instead of a mouse and keyboard.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use gpui::{
    Action, ActivityGuard, AnyWindowHandle, BackgroundExecutor, ClipboardItem, CursorStyle,
    DummyKeyboardMapper, ForegroundExecutor, Keymap, Keystroke, Menu, MenuItem, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, OperatingSystem, PathPromptOptions,
    Platform, PlatformDisplay, PlatformInfo, PlatformInput, PlatformKeyboardLayout,
    PlatformKeyboardMapper, PlatformTarget, PlatformTextSystem, PlatformWindow,
    PriorityQueueReceiver, RunnableVariant, ScrollDelta, ScrollEvent, Task, ThermalState,
    WindowAppearance, WindowParams, point, px,
};
use gpui_renderer_wgpu::CosmicTextSystem;

use crate::dispatcher::{Bell, Dispatcher};
use crate::window::{Screen, State, Window};

/// Frames are held to 60 per second.
pub const FRAME: Duration = Duration::from_micros(16_667);

pub struct BenchPlatform {
    background: BackgroundExecutor,
    foreground: ForegroundExecutor,
    text: Arc<CosmicTextSystem>,
    inbox: RefCell<PriorityQueueReceiver<RunnableVariant>>,
    bell: Arc<Bell>,
    windows: RefCell<Vec<Rc<State>>>,
    frames: Rc<Cell<u64>>,
}

struct Layout;

impl PlatformKeyboardLayout for Layout {
    fn id(&self) -> &str {
        "us"
    }
    fn name(&self) -> &str {
        "us"
    }
}

fn unsupported<T: 'static>() -> Task<Result<T>> {
    Task::ready(Err(anyhow!("not available in the benchmark")))
}

impl BenchPlatform {
    pub fn new() -> Rc<Self> {
        let bell = Arc::new(Bell::default());
        let (dispatcher, inbox) = Dispatcher::new(bell.clone());
        Rc::new(Self {
            background: BackgroundExecutor::new(dispatcher.clone()),
            foreground: ForegroundExecutor::new(dispatcher),
            text: Arc::new(CosmicTextSystem::new("Wings Sans")),
            inbox: RefCell::new(inbox),
            bell,
            windows: RefCell::default(),
            frames: Rc::default(),
        })
    }

    fn command(&self, line: &str) {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        let number = |i: usize| {
            rest.split(' ')
                .nth(i)
                .and_then(|w| w.parse().ok())
                .unwrap_or(0.0)
        };
        if verb == "quit" {
            std::process::exit(0);
        }
        if verb == "frames" {
            println!("{}", self.frames.get());
            std::io::stdout().flush().expect("stdout");
            return;
        }
        let Some(window) = self.windows.borrow().first().cloned() else {
            return;
        };
        let position = point(px(number(0)), px(number(1)));
        let (modifiers, button, click_count) = (Modifiers::default(), MouseButton::Left, 1);
        match verb {
            "move" | "click" => {
                let moved = MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers,
                };
                window.send(PlatformInput::MouseMove(moved));
                if verb == "click" {
                    let down = MouseDownEvent {
                        button,
                        position,
                        modifiers,
                        click_count,
                        first_mouse: false,
                    };
                    window.send(PlatformInput::MouseDown(down));
                    let up = MouseUpEvent {
                        button,
                        position,
                        modifiers,
                        click_count,
                    };
                    window.send(PlatformInput::MouseUp(up));
                }
            }
            "wheel" => {
                let delta = ScrollDelta::Pixels(point(px(0.0), px(number(2))));
                let event = ScrollEvent {
                    position,
                    delta,
                    modifiers,
                    ..Default::default()
                };
                window.send(PlatformInput::Scroll(event));
            }
            "type" => {
                for ch in rest.chars() {
                    let key = if ch == ' ' {
                        "space".to_owned()
                    } else {
                        ch.to_string()
                    };
                    window.press(Keystroke {
                        modifiers,
                        key,
                        key_char: Some(ch.to_string()),
                    });
                }
            }
            // The parser wants text that lives forever; a run sends a handful of these.
            "key" => match Keystroke::parse(rest.to_owned().leak()) {
                Ok(keystroke) => window.press(keystroke),
                Err(_) => eprintln!("unknown key: {rest}"),
            },
            "hide" => window.set_visible(false),
            "show" => window.set_visible(true),
            _ => eprintln!("unknown command: {line}"),
        }
    }
}

impl Platform for BenchPlatform {
    fn platform_info(&self) -> PlatformInfo {
        PlatformInfo {
            os: OperatingSystem::Linux,
            target: PlatformTarget::Native,
        }
    }
    fn background_executor(&self) -> BackgroundExecutor {
        self.background.clone()
    }
    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground.clone()
    }
    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text.clone()
    }

    fn run(&self, on_finish_launching: Box<dyn FnOnce()>) {
        let (tx, commands) = mpsc::channel::<String>();
        let bell = self.bell.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if tx.send(line).is_ok() {
                    bell.ring();
                }
            }
            std::process::exit(0);
        });
        on_finish_launching();
        let mut next_frame = Instant::now();
        loop {
            let turn = Instant::now();
            let mut idle = false;
            while !idle && turn.elapsed() < FRAME / 2 {
                let task = self.inbox.borrow_mut().try_pop().ok().flatten();
                idle = task.is_none();
                if let Some(task) = task {
                    task.run();
                }
            }
            while let Ok(line) = commands.try_recv() {
                self.command(&line);
                idle = false;
            }
            let waiting: Vec<_> = self
                .windows
                .borrow()
                .iter()
                .filter(|w| w.wants_frame())
                .cloned()
                .collect();
            if waiting.is_empty() {
                if idle {
                    self.bell.wait(None);
                }
            } else if Instant::now() >= next_frame {
                next_frame = Instant::now() + FRAME;
                waiting.iter().for_each(|window| window.deliver_frame());
            } else if idle {
                self.bell
                    .wait(Some(next_frame.saturating_duration_since(Instant::now())));
            }
        }
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        // Only the first window is the measured one.
        let path =
            std::env::var_os("BENCH_FRAMEBUFFER").filter(|_| self.windows.borrow().is_empty());
        let output = path
            .map(|path| File::options().write(true).open(path))
            .transpose()?;
        let state = State::new(handle, params.bounds, output, self.frames.clone())?;
        self.windows.borrow_mut().push(state.clone());
        let shown = state.clone();
        self.foreground
            .spawn(async move { shown.set_active(true) })
            .detach();
        Ok(Box::new(Window(state)))
    }

    fn quit(&self) {
        std::process::exit(0);
    }
    fn restart(&self, _: Option<PathBuf>, _: Vec<OsString>) {}
    fn activate(&self, _: bool) {}
    fn hide(&self) {}
    fn hide_other_apps(&self) {}
    fn unhide_other_apps(&self) {}
    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        vec![Rc::new(Screen)]
    }
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(Screen))
    }
    fn on_displays_changed(&self, _: Box<dyn FnMut()>) {}
    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.windows.borrow().first().map(|window| window.handle)
    }
    fn window_appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }
    fn open_url(&self, _: &str) {}
    fn on_open_urls(&self, _: Box<dyn FnMut(Vec<String>)>) {}
    fn register_url_scheme(&self, _: &str) -> Task<Result<()>> {
        unsupported()
    }
    fn prompt_for_paths(
        &self,
        _: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        oneshot::channel().1
    }
    fn prompt_for_new_path(
        &self,
        _: &Path,
        _: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        oneshot::channel().1
    }
    fn can_select_mixed_files_and_dirs(&self) -> bool {
        true
    }
    fn reveal_path(&self, _: &Path) {}
    fn open_with_system(&self, _: &Path) {}
    fn on_quit(&self, _: Box<dyn FnMut() -> bool>) {}
    fn on_reopen(&self, _: Box<dyn FnMut()>) {}
    fn on_system_sleep(&self, _: Box<dyn FnMut()>) {}
    fn on_system_wake(&self, _: Box<dyn FnMut()>) {}
    fn set_menus(&self, _: Vec<Menu>, _: &Keymap) {}
    fn set_dock_menu(&self, _: Vec<MenuItem>, _: &Keymap) {}
    fn on_app_menu_action(&self, _: Box<dyn FnMut(&dyn Action)>) {}
    fn on_will_open_app_menu(&self, _: Box<dyn FnMut()>) {}
    fn on_validate_app_menu_command(&self, _: Box<dyn FnMut(&dyn Action) -> bool>) {}
    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }
    fn on_thermal_state_change(&self, _: Box<dyn FnMut()>) {}
    fn prevent_idle_sleep(&self, _: &str) -> Task<Result<ActivityGuard>> {
        unsupported()
    }
    fn app_path(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }
    fn path_for_auxiliary_executable(&self, _: &str) -> Result<PathBuf> {
        Err(anyhow!("not available in the benchmark"))
    }
    fn set_cursor_style(&self, _: CursorStyle) {}
    fn hide_cursor_until_mouse_moves(&self) {}
    fn is_cursor_visible(&self) -> bool {
        true
    }
    fn should_auto_hide_scrollbars(&self) -> bool {
        true
    }
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        None
    }
    fn write_to_clipboard(&self, _: ClipboardItem) {}
    fn read_from_primary(&self) -> Option<ClipboardItem> {
        None
    }
    fn write_to_primary(&self, _: ClipboardItem) {}
    fn write_credentials(&self, _: &str, _: &str, _: &[u8]) -> Task<Result<()>> {
        unsupported()
    }
    fn read_credentials(&self, _: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        Task::ready(Ok(None))
    }
    fn delete_credentials(&self, _: &str) -> Task<Result<()>> {
        unsupported()
    }
    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(Layout)
    }
    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        Rc::new(DummyKeyboardMapper)
    }
    fn on_keyboard_layout_change(&self, _: Box<dyn FnMut()>) {}
}
