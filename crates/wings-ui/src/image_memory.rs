//! Memory held by decoded images.
//!
//! A decoded picture costs four bytes per pixel twice: once in our caches and once on the graphics
//! card, where GPUI keeps it after its last paint until it is told to let go or 64 MB of unused
//! pictures have piled up. Caches here are limited by bytes, not only by count, and hand what they
//! drop to [`free_released`].

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    App, DevicePixels, Image, ImageFormat, ImageSource, RenderImage, Rgba, Window, rgba, size,
};

use crate::agent_sheet::plain_renderer;

/// A picture used this recently may still be on screen and is never dropped to save memory.
pub const KEEP_RECENT: Duration = Duration::from_secs(10);

enum Released {
    Decoded(Arc<RenderImage>),
    Encoded(Arc<Image>),
}

static RELEASED: Mutex<Vec<Released>> = Mutex::new(Vec::new());

fn push(released: Released) {
    RELEASED
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .push(released);
}

/// Takes a decoded picture that nothing will paint again off the graphics card.
pub fn release(image: Arc<RenderImage>) {
    push(Released::Decoded(image));
}

/// Drops the copy GPUI decoded for itself from an [`ImageSource::Image`].
pub fn release_encoded(image: Arc<Image>) {
    push(Released::Encoded(image));
}

/// Frees everything released since the last frame. GPUI waits for pictures still on screen.
pub fn free_released(window: &mut Window, cx: &mut App) {
    let released = std::mem::take(&mut *RELEASED.lock().unwrap_or_else(|err| err.into_inner()));
    for image in released {
        match image {
            Released::Decoded(image) => cx.drop_image(image, Some(&mut *window)),
            Released::Encoded(image) => ImageSource::Image(image).remove_asset(cx),
        }
    }
}

/// Decoded size of every frame.
pub fn decoded_bytes(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .filter_map(|frame| image.as_bytes(frame))
        .map(<[u8]>::len)
        .sum()
}

/// Longest side kept of an agent's photo: twice the largest size any surface shows, at 2x.
pub const PHOTO_PX: usize = 256;

/// Averages a still picture down to `max_side`, so a 1024 px photo shown at 40 px takes 256 KB
/// instead of 4 MB. Smaller and moving pictures come back unchanged.
pub fn shrink(image: Arc<RenderImage>, max_side: usize) -> Arc<RenderImage> {
    shrunk(&image, max_side).unwrap_or(image)
}

/// Center-crops and averages frame 0 of `image` to a square with edge at most `max_side`,
/// keeping chip thumbnails crisp under `ObjectFit::Cover` and bounded in memory. Small square
/// images (and tiny animations whose total decoded bytes fit inside one `max_side` square)
/// come back unchanged.
pub fn shrink_cover(image: Arc<RenderImage>, max_side: usize) -> Arc<RenderImage> {
    shrunk_cover(&image, max_side).unwrap_or(image)
}

/// Returns the straight-alpha RGBA color of a single-frame `1x1` BGRA preview.
///
/// GPUI `0.3.0`'s polychrome atlas shader samples without a half-texel inset under
/// bilinear filtering, so upscaling a `1x1` sprite bleeds neighboring atlas texels.
pub fn solid_1x1_color(image: &RenderImage) -> Option<Rgba> {
    if image.frame_count() != 1 || image.size(0) != size(DevicePixels(1), DevicePixels(1)) {
        return None;
    }
    let [b, g, r, a] = image.as_bytes(0)?.try_into().ok()?;
    Some(rgba(u32::from_be_bytes([r, g, b, a])))
}

fn frame0_bgra(image: &RenderImage) -> Option<(usize, usize, &[u8])> {
    if image.frame_count() == 0 {
        return None;
    }
    let sz = image.size(0);
    let side = |v| usize::try_from(i32::from(v)).ok().filter(|v| *v > 0);
    let (w, h) = (side(sz.width)?, side(sz.height)?);
    let expected = w.checked_mul(h)?.checked_mul(4)?;
    let bgra = image.as_bytes(0).filter(|b| b.len() == expected)?;
    Some((w, h, bgra))
}

fn box_average_rect(
    bgra: &[u8],
    src_w: usize,
    crop: (usize, usize, usize, usize),
    out: (usize, usize),
) -> Option<Arc<RenderImage>> {
    let (crop_x, crop_y, crop_w, crop_h) = crop;
    let (out_w, out_h) = out;
    if crop_w == 0 || crop_h == 0 || out_w == 0 || out_h == 0 {
        return None;
    }
    let head = format!(
        "P7\nWIDTH {out_w}\nHEIGHT {out_h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    );
    let mut pam = head.into_bytes();
    pam.reserve(out_w * out_h * 4);
    for y in 0..out_h {
        let rows = crop_y + y * crop_h / out_h..crop_y + (y + 1) * crop_h / out_h;
        for x in 0..out_w {
            let cols = crop_x + x * crop_w / out_w..crop_x + (x + 1) * crop_w / out_w;
            let (mut sum, mut alpha) = ([0u64; 3], 0u64);
            for row in rows.clone() {
                let line = &bgra[(row * src_w + cols.start) * 4..(row * src_w + cols.end) * 4];
                for px in line.as_chunks::<4>().0 {
                    let a = u64::from(px[3]);
                    alpha += a;
                    for (total, channel) in sum.iter_mut().zip([px[2], px[1], px[0]]) {
                        *total += u64::from(channel) * a;
                    }
                }
            }
            // Weighted by alpha, so clear pixels do not darken the edges.
            let count = (rows.len() * cols.len()) as u64;
            pam.extend(sum.map(|total| ((total + alpha / 2) / alpha.max(1)) as u8));
            pam.push(((alpha + count / 2) / count) as u8);
        }
    }
    Image::from_bytes(ImageFormat::Pnm, pam)
        .to_image_data(plain_renderer())
        .ok()
}

fn shrunk(image: &RenderImage, max_side: usize) -> Option<Arc<RenderImage>> {
    let (w, h, bgra) = frame0_bgra(image)?;
    let long = w.max(h);
    if image.frame_count() != 1 || max_side == 0 || long <= max_side {
        return None;
    }
    let out = ((w * max_side / long).max(1), (h * max_side / long).max(1));
    box_average_rect(bgra, w, (0, 0, w, h), out)
}

fn shrunk_cover(image: &RenderImage, max_side: usize) -> Option<Arc<RenderImage>> {
    if max_side == 0 {
        return None;
    }
    let (w, h, bgra) = frame0_bgra(image)?;
    let max_bytes = max_side.checked_mul(max_side)?.checked_mul(4)?;
    if w == h && w <= max_side && (image.frame_count() == 1 || decoded_bytes(image) <= max_bytes) {
        return None;
    }
    let crop_side = w.min(h);
    let (crop_x, crop_y) = ((w - crop_side) / 2, (h - crop_side) / 2);
    let out_side = crop_side.min(max_side);
    box_average_rect(
        bgra,
        w,
        (crop_x, crop_y, crop_side, crop_side),
        (out_side, out_side),
    )
}

/// Something an [`ImageCache`] can hold.
pub trait Held {
    fn bytes(&self) -> usize;
    /// `false` once nothing can ask for it any more.
    fn wanted(&self) -> bool {
        true
    }
    fn release(self);
}

impl Held for Arc<RenderImage> {
    fn bytes(&self) -> usize {
        decoded_bytes(self)
    }
    fn release(self) {
        release(self);
    }
}

struct Entry<V> {
    value: V,
    bytes: usize,
    used: Instant,
}

/// Least-recently-used pictures, limited by count and by decoded bytes.
pub struct ImageCache<K, V> {
    entries: HashMap<K, Entry<V>>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Clone + Eq + Hash, V: Held> ImageCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    pub fn get(&mut self, key: &K, now: Instant) -> Option<&V> {
        let entry = self.entries.get_mut(key)?;
        entry.used = now;
        Some(&entry.value)
    }

    pub fn insert(&mut self, key: K, value: V, now: Instant) {
        self.remove(&key);
        let bytes = value.bytes();
        self.bytes += bytes;
        let used = now;
        self.entries.insert(key, Entry { value, bytes, used });
        self.trim(now);
    }

    fn remove(&mut self, key: &K) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes;
            entry.value.release();
        }
    }

    /// Drops what nothing can ask for, then the longest unused above the limits.
    pub fn trim(&mut self, now: Instant) {
        let dead = self.entries.iter().filter(|(_, e)| !e.value.wanted());
        for key in dead.map(|(k, _)| k.clone()).collect::<Vec<_>>() {
            self.remove(&key);
        }
        while self.bytes > self.max_bytes || self.entries.len() > self.max_entries {
            let oldest = self.entries.iter().min_by_key(|(_, e)| e.used);
            let Some((key, _)) =
                oldest.filter(|(_, e)| now.saturating_duration_since(e.used) >= KEEP_RECENT)
            else {
                return;
            };
            let key = key.clone();
            self.remove(&key);
        }
    }

    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Picture(usize, Rc<Cell<bool>>, Rc<Cell<usize>>);

    impl Held for Picture {
        fn bytes(&self) -> usize {
            self.0
        }
        fn wanted(&self) -> bool {
            self.1.get()
        }
        fn release(self) {
            self.2.set(self.2.get() + 1);
        }
    }

    #[test]
    fn limited_by_bytes_but_never_drops_what_is_on_screen() {
        let (released, start) = (Rc::new(Cell::new(0)), Instant::now());
        let at = |s| start + Duration::from_secs(s);
        let picture = |bytes| Picture(bytes, Rc::new(Cell::new(true)), Rc::clone(&released));
        let mut cache = ImageCache::new(3, 100);
        for key in 0..3 {
            cache.insert(key, picture(60), at(0));
        }
        // Over the limit, but all three were just painted.
        assert_eq!((cache.len(), cache.bytes(), released.get()), (3, 180, 0));
        assert!(cache.get(&0, at(9)).is_some());
        cache.trim(at(11));
        assert_eq!((cache.len(), cache.bytes(), released.get()), (1, 60, 2));
        assert!(cache.get(&0, at(12)).is_some(), "the last one used stays");
        // The same key again releases the picture it replaces.
        cache.insert(0, picture(10), at(12));
        assert_eq!((cache.len(), cache.bytes(), released.get()), (1, 10, 3));
        for key in 1..5 {
            cache.insert(key, picture(1), at(12));
        }
        cache.trim(at(30));
        assert_eq!(cache.len(), 3, "the count limit holds too");
    }

    #[test]
    fn a_photo_is_averaged_down_and_keeps_its_colors_and_shape() {
        // Left half red, right half clear.
        let mut pam =
            b"P7\nWIDTH 8\nHEIGHT 4\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".to_vec();
        for _ in 0..4 {
            pam.extend([255, 0, 0, 255].repeat(4));
            pam.extend([0, 0, 0, 0].repeat(4));
        }
        let photo = Image::from_bytes(ImageFormat::Pnm, pam)
            .to_image_data(plain_renderer())
            .expect("decoded");
        let small = shrink(Arc::clone(&photo), 4);
        let (red, clear) = ([0, 0, 255, 255], [0, 0, 0, 0]);
        assert_eq!(
            small.as_bytes(0),
            Some([red, red, clear, clear].concat().repeat(2).as_slice())
        );
        // One output pixel covering both halves keeps its red and is half clear.
        assert_eq!(
            shrink(Arc::clone(&photo), 1).as_bytes(0),
            Some([0, 0, 255, 128].as_slice())
        );
        assert!(Arc::ptr_eq(&shrink(Arc::clone(&photo), 8), &photo));
    }

    #[test]
    fn a_picture_whose_source_is_gone_goes_at_once() {
        let (released, now) = (Rc::new(Cell::new(0)), Instant::now());
        let wanted = Rc::new(Cell::new(true));
        let mut cache = ImageCache::new(3, 100);
        cache.insert(1, Picture(5, Rc::clone(&wanted), Rc::clone(&released)), now);
        wanted.set(false);
        cache.trim(now);
        assert_eq!((cache.len(), cache.bytes(), released.get()), (0, 0, 1));
        assert!(cache.is_empty());
    }

    #[test]
    fn shrink_cover_crops_center_square_and_caps_edge() {
        // 8x4: left 2 cols red, middle 4 cols green, right 2 cols blue.
        let mut pam =
            b"P7\nWIDTH 8\nHEIGHT 4\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".to_vec();
        for _ in 0..4 {
            pam.extend([255, 0, 0, 255].repeat(2));
            pam.extend([0, 255, 0, 255].repeat(4));
            pam.extend([0, 0, 255, 255].repeat(2));
        }
        let wide = Image::from_bytes(ImageFormat::Pnm, pam)
            .to_image_data(plain_renderer())
            .expect("decoded");
        let cropped = shrink_cover(Arc::clone(&wide), 8);
        assert_eq!(
            (
                i32::from(cropped.size(0).width),
                i32::from(cropped.size(0).height)
            ),
            (4, 4)
        );
        // Center 4x4 is pure green (BGRA: [0, 255, 0, 255]).
        assert_eq!(
            cropped.as_bytes(0),
            Some([0u8, 255, 0, 255].repeat(16).as_slice())
        );
        // Downscaled to 2x2 stays green and 16 bytes.
        let small = shrink_cover(Arc::clone(&wide), 2);
        assert_eq!(decoded_bytes(&small), 2 * 2 * 4);
        // Already square within max_side returns the same Arc.
        assert!(Arc::ptr_eq(
            &shrink_cover(Arc::clone(&cropped), 4),
            &cropped
        ));
        // Tall 4x8 center-crops vertically to 4x4.
        let mut tall_pam =
            b"P7\nWIDTH 4\nHEIGHT 8\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".to_vec();
        tall_pam.extend([255, 0, 0, 255].repeat(8));
        tall_pam.extend([0, 0, 255, 255].repeat(16));
        tall_pam.extend([0, 255, 0, 255].repeat(8));
        let tall = Image::from_bytes(ImageFormat::Pnm, tall_pam)
            .to_image_data(plain_renderer())
            .expect("decoded tall");
        let tcrop = shrink_cover(tall, 128);
        assert_eq!(decoded_bytes(&tcrop), 4 * 4 * 4);
        assert_eq!(
            tcrop.as_bytes(0),
            Some([255u8, 0, 0, 255].repeat(16).as_slice())
        );
    }
}
