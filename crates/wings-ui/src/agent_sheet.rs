//! The bundled sheet of agent pictures, decoded once for every surface that draws them.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use gpui::{AssetSource, Image, ImageFormat, Result, SharedString, SvgRenderer};

/// Edge length of the square sheet, `16` by `16` pictures of `64` pixels.
pub const SHEET_PX: usize = 1024;

const SHEET_BYTES: &[u8] = include_bytes!("../../wings-sidebar/assets/agent-avatars-sheet.webp");

struct NoAssets;

impl AssetSource for NoAssets {
    fn load(&self, _: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }
    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// For decoding pictures that refer to no other files.
pub(crate) fn plain_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(NoAssets))
}

/// One gray byte per pixel, row by row.
pub fn gray() -> Option<&'static [u8]> {
    static SHEET: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    SHEET
        .get_or_init(|| {
            let sheet = Image::from_bytes(ImageFormat::Webp, SHEET_BYTES.to_vec())
                .to_image_data(plain_renderer())
                .ok()?;
            let size = sheet.size(0);
            let square = [size.width, size.height]
                .into_iter()
                .all(|side| i32::from(side) as usize == SHEET_PX);
            // Stored as BGRA; green tracks the brightness of the gray original.
            let bgra = sheet
                .as_bytes(0)
                .filter(|b| square && b.len() == SHEET_PX * SHEET_PX * 4)?;
            Some(bgra.as_chunks::<4>().0.iter().map(|px| px[1]).collect())
        })
        .as_deref()
}
