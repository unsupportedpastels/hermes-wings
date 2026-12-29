//! Geometry lives outside the ordinary window and tab stores.
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::window_bounds::{self, SavedWindowBounds, WindowMode};
use gpui::{App, Window, WindowBounds};
use std::{io::Read, path::Path};
use wings_platform::hud::{Panel, Rect};

fn load(path: &Path) -> Option<SavedWindowBounds> {
    if !is_real_dir(path.parent()?) {
        return None;
    }
    let (file, len) = open_regular_readonly(path).ok()?;
    if len > 4096 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let obj: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let b = saved([
        obj["x"].as_f64()? as f32,
        obj["y"].as_f64()? as f32,
        obj["width"].as_f64()? as f32,
        obj["height"].as_f64()? as f32,
    ]);
    b.is_valid_for_storage().then_some(b)
}
pub(super) fn save(path: &Path, r: Rect) {
    if let Some(parent) = path.parent()
        && saved(r).is_valid_for_storage()
        && ensure_private_dir(parent).is_ok()
    {
        let [x, y, width, height] = r;
        let body = serde_json::json!({"x":x,"y":y,"width":width,"height":height});
        let _ = atomic_write_0600(path, body.to_string().as_bytes());
    }
}

pub(super) const MIN: [f32; 2] = [380., 160.];

pub(super) fn areas(host: Option<&Panel>, cx: &App) -> Vec<Rect> {
    cx.displays()
        .iter()
        .map(|display| {
            let b = display.visible_bounds();
            let rect = [
                b.origin.x.into(),
                b.origin.y.into(),
                b.size.width.into(),
                b.size.height.into(),
            ];
            host.map_or(rect, |p| p.global_area(display.id().into(), rect))
        })
        .collect()
}
fn distance([x, y, w, h]: Rect, [px, py]: [f32; 2]) -> f32 {
    (px - px.clamp(x, x + w)).hypot(py - py.clamp(y, y + h))
}
pub(super) fn nearest(areas: &[Rect], point: [f32; 2]) -> Rect {
    areas
        .iter()
        .copied()
        .min_by(|a, b| distance(*a, point).total_cmp(&distance(*b, point)))
        .unwrap_or([0., 0., 1280., 720.])
}
pub(super) fn default([x, y, w, h]: Rect) -> Rect {
    let (width, height) = (620f32.min(w), 320f32.min(h));
    [
        (x + (w - width) * 0.5).round(),
        (y + h - height - 72.).max(y).round(),
        width,
        height,
    ]
}
pub(super) fn snap(
    [x, y, w, h]: Rect,
    [px, py]: [f32; 2],
    [_, _, width, height]: Rect,
    zoom: f32,
) -> Rect {
    [
        (px - (width * 0.5).round() * zoom)
            .round()
            .clamp(x, (x + w - width).max(x)),
        (py - 48. * zoom).round().clamp(y, (y + h - height).max(y)),
        width,
        height,
    ]
}
pub(super) fn initial(host: Option<&Panel>, scale: f32, path: Option<&Path>, cx: &App) -> Rect {
    let areas = areas(host, cx);
    let pointer = host.and_then(|p| p.pointer(scale)).unwrap_or_default();
    path.and_then(load)
        .and_then(|b| restore(b, &areas))
        .unwrap_or_else(|| default(nearest(&areas, pointer)))
}
fn restore(b: SavedWindowBounds, areas: &[Rect]) -> Option<Rect> {
    let SavedWindowBounds {
        x,
        y,
        width,
        height,
        ..
    } = b;
    (width >= MIN[0]
        && height >= MIN[1]
        && areas.iter().any(|&[l, t, w, h]| {
            x < l + w - 40. && x + width > l + 40. && y < t + h - 40. && y + height > t + 40.
        }))
    .then_some([x, y, width, height])
}
pub(super) fn saved([x, y, width, height]: Rect) -> SavedWindowBounds {
    SavedWindowBounds {
        mode: WindowMode::Windowed,
        x,
        y,
        width,
        height,
    }
}
pub(super) fn bounds(rect: Rect) -> WindowBounds {
    saved(rect).to_window_bounds(false)
}

#[derive(Clone, Copy)]
pub(super) struct Drag {
    start: [f32; 2],
    rect: Rect,
    edge: [i8; 2],
}
impl Drag {
    pub(super) fn begin(w: &Window, panel: &Panel, rect: Rect, edge: [i8; 2]) -> Option<Self> {
        Some(Self {
            start: panel.pointer(w.scale_factor())?,
            rect,
            edge,
        })
    }
    pub(super) fn apply(self, point: [f32; 2]) -> Rect {
        let mut rect = self.rect;
        for i in 0..2 {
            let delta = (point[i] - self.start[i]).round();
            let length = self.rect[i + 2];
            if self.edge == [0, 0] {
                rect[i] += delta;
            } else if self.edge[i] != 0 {
                let new = (length + f32::from(self.edge[i]) * delta)
                    .clamp(MIN[i], window_bounds::MAX_WINDOW_DIM);
                rect[i + 2] = new;
                if self.edge[i] < 0 {
                    rect[i] += length - new;
                }
            }
        }
        rect
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hud_snap_and_reset_use_the_pointer_screen_not_the_app_screen() {
        let areas = [[-1200., 24., 1200., 850.], [0., 0., 900., 600.]];
        let area = nearest(&areas, [-900., 150.]);
        let frame = default(area);
        assert_eq!(frame, [-910., 482., 620., 320.]);
        assert_eq!(
            snap(area, [-700., 220.], frame, 1.),
            [-1010., 172., 620., 320.]
        );
        assert_eq!(
            snap(area, [-50., 870.], frame, 1.),
            [-620., 554., 620., 320.]
        );
        assert_eq!(snap(areas[1], [5., 12.], frame, 1.5), [0., 0., 620., 320.]);
        assert_eq!(restore(saved(frame), &areas), Some(frame));
        assert_eq!(restore(saved(frame), &areas[1..]), None);
    }
    #[test]
    fn hud_corner_holds_the_far_edge_and_minimum_survives_restart() {
        let drag = Drag {
            start: [0., 0.],
            rect: [10., 50., 620., 320.],
            edge: [-1, -1],
        };
        let small = drag.apply([600., 300.]);
        assert_eq!(small, [250., 210., 380., 160.]);
        let dir = std::env::temp_dir().join(format!("hud-geometry-{}", std::process::id()));
        let path = dir.join("hud-state.json");
        save(&path, small);
        assert_eq!(load(&path), Some(saved(small)));
        assert!(!dir.join("wings-tabs.json").exists());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
