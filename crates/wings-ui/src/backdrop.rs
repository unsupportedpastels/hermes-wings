//! What lies behind the panels of a window: background artwork, window glass, or neither.
//!
//! Main paints the artwork fixed to the window and lays each panel over it as a veil, so the
//! picture lines up everywhere (`portal-artwork.css`). Here the shell root paints it once and the
//! panels go see-through; a surface that hides scrolling content repaints its own piece.

use crate::scale::{design, px};
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Corners, Element, ElementId, Global, GlobalElementId,
    Hsla, InspectorElementId, IntoElement, LayoutId, Pixels, RenderImage, Rgba, Task, Window,
    WindowId, fill, point, size,
};

use crate::artwork::{Artwork, Recipe, WIDE_MIN_WIDTH, bake_plate};
use crate::theme::{PortalAccent, Theme, ThemeMode};

/// Which part of the window shows the desktop through it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GlassScope {
    Window,
    /// The rail and the chat sidebar; everything beside them stays solid.
    #[default]
    Sidebar,
}

/// How heavy the system material behind glass is, sheer to heavy (`GLASS_MATERIALS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Frost {
    #[default]
    UnderWindow,
    Popover,
    Titlebar,
    Header,
}

/// Window glass that is switched on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Glass {
    /// Percent of the window color taken away, `1..=100`.
    pub tint: u8,
    pub scope: GlassScope,
    pub frost: Frost,
}

/// How one of the two modes lets the desktop through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct WindowLook {
    pub glass: Option<Glass>,
    /// How far the whole window fades, text included, `0..=100`.
    pub fade: u8,
}

impl WindowLook {
    pub const SOLID: Self = Self {
        glass: None,
        fade: 0,
    };

    /// The window's own opacity (`opacityRamp`): never below 30%, and gentle at first.
    pub fn opacity(self) -> f32 {
        let ratio = f32::from(self.fade.min(100)) / 100.0;
        1.0 - 0.7 * ratio * ratio
    }
}

/// The backdrop settings a [`Theme`] carries. Light and dark have their own window look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Backdrop {
    pub artwork: Option<Artwork>,
    pub dark: WindowLook,
    pub light: WindowLook,
}

impl Backdrop {
    pub const NONE: Self = Self {
        artwork: None,
        dark: WindowLook::SOLID,
        light: WindowLook::SOLID,
    };
}

/// Lays `top` over a `base` that may itself be see-through.
pub fn over(base: Hsla, top: Hsla) -> Hsla {
    let (b, t) = (Rgba::from(base), Rgba::from(top));
    let a = t.a + b.a * (1.0 - t.a);
    if a <= 0.0 {
        return base;
    }
    let mix = |b_c: f32, t_c: f32| (t_c * t.a + b_c * b.a * (1.0 - t.a)) / a;
    Rgba {
        r: mix(b.r, t.r),
        g: mix(b.g, t.g),
        b: mix(b.b, t.b),
        a,
    }
    .into()
}

impl Theme {
    pub const fn with_backdrop(mut self, backdrop: Backdrop) -> Self {
        self.backdrop = backdrop;
        self
    }

    pub const fn backdrop(&self) -> Backdrop {
        self.backdrop
    }

    /// Themes other than Portal own their surfaces: no artwork and no grain.
    fn owns_surfaces(self) -> bool {
        self.skin.is_custom_skin() || self.has_custom_skin()
    }

    /// The artwork this theme paints.
    pub fn painted_artwork(self) -> Option<Artwork> {
        let art = self.backdrop.artwork.filter(|_| !self.owns_surfaces())?;
        Some(art.for_mode(self.mode))
    }

    pub const fn window_look(self) -> WindowLook {
        match self.mode {
            ThemeMode::Dark => self.backdrop.dark,
            ThemeMode::Light => self.backdrop.light,
        }
    }

    pub const fn glass(self) -> Option<Glass> {
        self.window_look().glass
    }

    /// Whether the stage is glass too, not just the sidebar.
    pub fn window_is_glass(self) -> bool {
        self.glass().is_some_and(|g| g.scope == GlassScope::Window)
    }

    /// The color clipped content fades into: `solid`, or nothing where the stage is glass and a
    /// fade would show as a pale band.
    pub fn fade_over(self, solid: Hsla) -> Hsla {
        if self.window_is_glass() {
            self.transparent()
        } else {
            solid
        }
    }

    /// Whether the shell root paints something the panels must let through.
    pub fn has_backdrop(self) -> bool {
        self.glass().is_some() || self.painted_artwork().is_some()
    }

    /// The fill of a surface on the stage: nothing while the stage under it shows the backdrop.
    pub fn stage_fill(self) -> Hsla {
        if self.has_backdrop() {
            self.transparent()
        } else {
            self.stage()
        }
    }

    /// The fill of a surface on the window's own color.
    pub fn canvas_fill(self) -> Hsla {
        if self.has_backdrop() {
            self.transparent()
        } else {
            self.canvas()
        }
    }
}

/// The panels that lie on the backdrop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    /// A chat, the overview, or any other docked column.
    Stage,
    /// A new chat, beside a docked sidebar or not.
    Landing { sidebar: bool },
    /// Files, review and preview, which wear the sidebar's veil.
    Tool,
}

impl Panel {
    fn veil(self, theme: Theme, window_width: f32) -> Hsla {
        let veil = match self {
            Self::Stage => theme.stage_veil_conversation(),
            Self::Tool => return theme.sidebar_panel_background(),
            Self::Landing { sidebar } => {
                let ascend = theme.painted_artwork() == Some(Artwork::Ascend);
                if ascend && theme.mode.is_light() && sidebar && window_width >= WIDE_MIN_WIDTH {
                    // Keeps the figure quiet behind the composer.
                    theme.stage_veil().alpha(0.9)
                } else {
                    theme.stage_veil()
                }
            }
        };
        if theme.mode.is_light() && !theme.owns_surfaces() {
            over(veil, theme.light_stage_grain())
        } else {
            veil
        }
    }
}

/// What decides how a plate is blended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlateKey(Artwork, ThemeMode, PortalAccent);

impl PlateKey {
    fn of(theme: &Theme) -> Option<Self> {
        let art = theme
            .painted_artwork()
            .filter(|_| !theme.window_is_glass())?;
        Some(Self(art, theme.mode, theme.accent))
    }
}

struct Plate {
    /// Dropping an unfinished task stops it.
    _task: Task<()>,
    image: Option<Arc<RenderImage>>,
}

/// The blended plates that open windows paint. A plate no window paints is let go.
#[derive(Default)]
struct Plates {
    windows: HashMap<WindowId, PlateKey>,
    plates: HashMap<PlateKey, Plate>,
}

impl Global for Plates {}

/// Loads the plate `theme` needs in `window`, off the UI thread, and frees the ones nobody paints
/// any more.
pub fn sync_plates(theme: &Theme, window: &mut Window, cx: &mut App) {
    let (id, key) = (window.window_handle().window_id(), PlateKey::of(theme));
    let current = cx.try_global::<Plates>().and_then(|p| p.windows.get(&id));
    if current == key.as_ref() {
        return;
    }
    if !cx.has_global::<Plates>() {
        cx.on_window_closed(|cx, id| {
            cx.default_global::<Plates>().windows.remove(&id);
            free_unused(None, cx);
        })
        .detach();
    }
    let store = cx.default_global::<Plates>();
    match key {
        Some(key) => store.windows.insert(id, key),
        None => store.windows.remove(&id),
    };
    free_unused(Some(window), cx);
    let Some(key) = key else { return };
    if cx.global::<Plates>().plates.contains_key(&key) {
        return;
    }
    let recipe = Recipe::new(key.0, theme);
    let executor = cx.background_executor();
    let baked = executor.spawn(async move { bake_plate(key.0, &recipe) });
    let task = cx.spawn(async move |cx| {
        let image = baked.await;
        cx.update(|cx| {
            if let Some(plate) = cx.default_global::<Plates>().plates.get_mut(&key) {
                plate.image = image;
                cx.refresh_windows();
            }
        });
    });
    let plate = Plate {
        _task: task,
        image: None,
    };
    cx.default_global::<Plates>().plates.insert(key, plate);
}

/// The blended plates in memory: one per artwork and theme that an open window paints.
pub fn loaded_plates(cx: &App) -> Vec<Arc<RenderImage>> {
    let plates = cx.try_global::<Plates>().into_iter();
    plates
        .flat_map(|store| store.plates.values())
        .filter_map(|plate| plate.image.clone())
        .collect()
}

fn free_unused(mut window: Option<&mut Window>, cx: &mut App) {
    let store = cx.default_global::<Plates>();
    let used: Vec<PlateKey> = store.windows.values().copied().collect();
    let unused = store.plates.extract_if(|key, _| !used.contains(key));
    let images: Vec<_> = unused.filter_map(|(_, plate)| plate.image).collect();
    for image in images {
        cx.drop_image(image, window.as_deref_mut());
    }
}

/// Paints the piece of the artwork, or of the plain ground, that lies under `bounds`.
fn paint_ground(bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window, cx: &mut App) {
    window.paint_quad(fill(bounds, theme.canvas()));
    let Some(key) = PlateKey::of(theme) else {
        return;
    };
    let plate = cx.try_global::<Plates>().and_then(|s| s.plates.get(&key));
    let Some(image) = plate.and_then(|p| p.image.clone()) else {
        return;
    };
    let view = window.viewport_size();
    let art = key.0.placed(design(view.width), design(view.height));
    let copies = if art.repeat_x && art.w > 0.0 {
        let first = -(art.x / art.w).ceil();
        let last = ((design(view.width) - art.x) / art.w).ceil();
        first as i32..last as i32
    } else {
        0..1
    };
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for copy in copies {
            let at = Bounds::new(
                point(px(art.x + copy as f32 * art.w), px(art.y)),
                size(px(art.w), px(art.h)),
            );
            // A failed upload leaves the ground showing.
            let _ = window.paint_image(at, at, Corners::default(), image.clone(), 0, false);
        }
    });
}

/// Paints the window behind everything else. `glass_edge` is where sidebar glass ends.
pub fn paint_window(theme: &Theme, glass_edge: Pixels, window: &mut Window, cx: &mut App) {
    let view = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
    let Some(glass) = theme.glass() else {
        paint_ground(view, theme, window, cx);
        return;
    };
    let kept = f32::from(100 - glass.tint.min(100)) / 100.0;
    let tint = theme.canvas().opacity(kept);
    if glass.scope == GlassScope::Window {
        window.paint_quad(fill(view, tint));
        return;
    }
    let edge = glass_edge.clamp(px(0.0), view.size.width);
    let left = Bounds::new(view.origin, size(edge, view.size.height));
    let right = Bounds::from_corners(point(edge, px(0.0)), view.bottom_right());
    window.paint_quad(fill(left, tint));
    window.paint_quad(fill(right, theme.canvas()));
}

/// Paints a docked panel over what [`paint_window`] painted.
pub fn paint_panel(
    panel: Panel,
    bounds: Bounds<Pixels>,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    match theme.glass().map(|glass| glass.scope) {
        // The whole field is one sheet of glass.
        Some(GlassScope::Window) => return,
        // The panels beside the sidebar stay solid, so each paints its own ground.
        Some(GlassScope::Sidebar) => paint_ground(bounds, theme, window, cx),
        None => {}
    }
    let width = design(window.viewport_size().width);
    window.paint_quad(fill(bounds, panel.veil(*theme, width)));
}

/// Paints a piece of the stage that hides what scrolls under it. A whole window of glass has no
/// such pieces: they would be solid bands across it.
pub fn paint_stage_mask(bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window, cx: &mut App) {
    if theme.window_is_glass() {
        return;
    }
    paint_ground(bounds, theme, window, cx);
    let width = design(window.viewport_size().width);
    window.paint_quad(fill(bounds, Panel::Stage.veil(*theme, width)));
}

type PaintBehind = Box<dyn FnOnce(Bounds<Pixels>, &mut Window, &mut App)>;

/// An element with something painted behind it. It lays out exactly like the element alone.
pub struct Backed {
    child: AnyElement,
    paint: Option<PaintBehind>,
}

/// Paints `paint` in `child`'s bounds, then `child`.
pub fn backed(
    child: impl IntoElement,
    paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> Backed {
    Backed {
        child: child.into_any_element(),
        paint: Some(Box::new(paint)),
    }
}

impl Element for Backed {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(paint) = self.paint.take() {
            paint(bounds, window, cx);
        }
        self.child.paint(window, cx);
    }
}

#[path = "backdrop_corners.rs"]
pub mod corners;

#[cfg(test)]
#[path = "backdrop_tests.rs"]
mod tests;
