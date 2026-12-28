//! A window without a screen: input comes from the bench, frames go to a file.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, Bounds, Capslock, DevicePixels, DispatchEventResult, DisplayId, GpuSpecs,
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, Pixels, PlatformAtlas, PlatformDisplay,
    PlatformHeadlessRenderer, PlatformInput, PlatformInputHandler, PlatformWindow, Point,
    PromptButton, PromptLevel, RequestFrameOptions, Scene, Size, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowVisibility, point, px, size,
};
use gpui_renderer_wgpu::WgpuHeadlessRenderer;
use raw_window_handle as raw;

#[derive(Debug)]
pub struct Screen;

impl PlatformDisplay for Screen {
    fn id(&self) -> DisplayId {
        DisplayId::new(1)
    }
    fn uuid(&self) -> anyhow::Result<uuid::Uuid> {
        Ok(uuid::Uuid::nil())
    }
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(Point::default(), size(px(1536.0), px(930.0)))
    }
    fn refresh_interval(&self) -> Option<Duration> {
        Some(crate::platform::FRAME)
    }
}

type Slot<T> = RefCell<Option<Box<T>>>;

/// Runs a callback outside the borrow, because it may set or use another one.
fn call<T: ?Sized, R>(slot: &Slot<T>, run: impl FnOnce(&mut T) -> R) -> Option<R> {
    let mut callback = slot.borrow_mut().take()?;
    let result = run(&mut callback);
    slot.borrow_mut().get_or_insert(callback);
    Some(result)
}

pub struct State {
    pub handle: AnyWindowHandle,
    bounds: Cell<Bounds<Pixels>>,
    renderer: RefCell<WgpuHeadlessRenderer>,
    output: Option<File>,
    pub frames: Rc<Cell<u64>>,
    pub scheduled: Cell<bool>,
    active: Cell<bool>,
    visible: Cell<bool>,
    mouse: Cell<Point<Pixels>>,
    input_handler: RefCell<Option<PlatformInputHandler>>,
    on_frame: Slot<dyn FnMut(RequestFrameOptions)>,
    on_input: Slot<dyn FnMut(PlatformInput) -> DispatchEventResult>,
    on_active: Slot<dyn FnMut(bool)>,
    on_visible: Slot<dyn FnMut(WindowVisibility)>,
    on_hover: Slot<dyn FnMut(bool)>,
}

impl State {
    pub fn new(
        handle: AnyWindowHandle,
        bounds: Bounds<Pixels>,
        output: Option<File>,
        frames: Rc<Cell<u64>>,
    ) -> anyhow::Result<Rc<Self>> {
        Ok(Rc::new(Self {
            handle,
            bounds: Cell::new(Bounds::new(Point::default(), bounds.size)),
            renderer: RefCell::new(WgpuHeadlessRenderer::new()?),
            output,
            frames,
            scheduled: Cell::new(true),
            active: Cell::new(false),
            visible: Cell::new(true),
            mouse: Cell::default(),
            input_handler: RefCell::default(),
            on_frame: RefCell::default(),
            on_input: RefCell::default(),
            on_active: RefCell::default(),
            on_visible: RefCell::default(),
            on_hover: RefCell::default(),
        }))
    }

    pub fn wants_frame(&self) -> bool {
        self.visible.get() && self.scheduled.get()
    }

    pub fn deliver_frame(&self) {
        self.scheduled.set(false);
        call(&self.on_frame, |f| f(RequestFrameOptions::default()));
    }

    pub fn set_active(&self, active: bool) {
        if self.active.replace(active) != active {
            call(&self.on_active, |f| f(active));
            call(&self.on_hover, |f| f(active));
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.set_active(visible);
        if self.visible.replace(visible) != visible {
            let seen = if visible {
                WindowVisibility::Visible
            } else {
                WindowVisibility::Hidden
            };
            call(&self.on_visible, |f| f(seen));
        }
    }

    pub fn send(&self, input: PlatformInput) -> bool {
        if let PlatformInput::MouseMove(event) = &input {
            self.mouse.set(event.position);
        }
        call(&self.on_input, |f| f(input)).is_some_and(|result| result.propagate)
    }

    /// A key press, and the text it types when no binding took it.
    pub fn press(&self, keystroke: Keystroke) {
        let text = keystroke.key_char.clone();
        let down = KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        };
        let untaken = self.send(PlatformInput::KeyDown(down));
        // The field may ask for its handler again while it takes the text.
        let handler = self.input_handler.borrow_mut().take();
        if let Some(mut handler) = handler {
            if let Some(text) = text.filter(|_| untaken) {
                handler.replace_text_in_range(None, &text);
            }
            self.input_handler.borrow_mut().get_or_insert(handler);
        }
        self.send(PlatformInput::KeyUp(KeyUpEvent { keystroke }));
    }

    fn paint(&self, scene: &Scene) -> anyhow::Result<()> {
        let Some(file) = &self.output else {
            return Ok(());
        };
        let area = self.bounds.get().size;
        let device = size(
            DevicePixels(f32::from(area.width) as i32),
            DevicePixels(f32::from(area.height) as i32),
        );
        let mut raw = self
            .renderer
            .borrow_mut()
            .render_scene_to_image(scene, device)?
            .into_raw();
        for pixel in raw.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        file.write_all_at(&raw, 0)?;
        Ok(())
    }
}

pub struct Window(pub Rc<State>);

impl raw::HasWindowHandle for Window {
    fn window_handle(&self) -> Result<raw::WindowHandle<'_>, raw::HandleError> {
        Err(raw::HandleError::NotSupported)
    }
}

impl raw::HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<raw::DisplayHandle<'_>, raw::HandleError> {
        Err(raw::HandleError::NotSupported)
    }
}

impl PlatformWindow for Window {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.bounds.get()
    }
    fn is_maximized(&self) -> bool {
        false
    }
    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }
    fn content_size(&self) -> Size<Pixels> {
        self.bounds().size
    }
    fn resize(&mut self, size: Size<Pixels>) {
        self.0
            .bounds
            .set(Bounds::new(point(px(0.0), px(0.0)), size));
    }
    fn scale_factor(&self) -> f32 {
        1.0
    }
    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(Screen))
    }
    fn mouse_position(&self) -> Point<Pixels> {
        self.0.mouse.get()
    }
    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }
    fn capslock(&self) -> Capslock {
        Capslock::default()
    }
    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        *self.0.input_handler.borrow_mut() = Some(input_handler);
    }
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.input_handler.borrow_mut().take()
    }
    fn prompt(
        &self,
        _: PromptLevel,
        _: &str,
        _: Option<&str>,
        _: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        None
    }
    fn activate(&self) {}
    fn is_active(&self) -> bool {
        self.0.active.get()
    }
    fn visibility(&self) -> WindowVisibility {
        if self.0.visible.get() {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }
    fn is_hovered(&self) -> bool {
        self.0.active.get()
    }
    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }
    fn set_title(&mut self, _: &str) {}
    fn set_background_appearance(&self, _: WindowBackgroundAppearance) {}
    fn minimize(&self) {}
    fn zoom(&self) {}
    fn toggle_fullscreen(&self) {}
    fn is_fullscreen(&self) -> bool {
        false
    }
    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let state = Rc::downgrade(&self.0);
        Some(Rc::new(move || {
            if let Some(state) = state.upgrade() {
                state.scheduled.set(true);
            }
        }))
    }
    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        *self.0.on_frame.borrow_mut() = Some(callback);
    }
    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        *self.0.on_input.borrow_mut() = Some(callback);
    }
    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        *self.0.on_active.borrow_mut() = Some(callback);
    }
    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        *self.0.on_visible.borrow_mut() = Some(callback);
    }
    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        *self.0.on_hover.borrow_mut() = Some(callback);
    }
    fn on_resize(&self, _: Box<dyn FnMut(Size<Pixels>, f32)>) {}
    fn on_moved(&self, _: Box<dyn FnMut()>) {}
    fn on_display_changed(&self, _: Box<dyn FnMut()>) {}
    fn on_should_close(&self, _: Box<dyn FnMut() -> bool>) {}
    fn on_hit_test_window_control(&self, _: Box<dyn FnMut() -> Option<WindowControlArea>>) {}
    fn on_close(&self, _: Box<dyn FnOnce()>) {}
    fn on_appearance_changed(&self, _: Box<dyn FnMut()>) {}
    fn draw(&self, scene: &Scene) {
        self.0.frames.set(self.0.frames.get() + 1);
        // One more frame follows every drawn one, as with a display link.
        self.0.scheduled.set(true);
        if let Err(error) = self.0.paint(scene) {
            eprintln!("bench frame: {error:#}");
        }
    }
    fn schedule_frame(&self) {
        self.0.scheduled.set(true);
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer.borrow().sprite_atlas()
    }
    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }
    fn update_ime_position(&self, _: Bounds<Pixels>) {}
}
