//! Pure-Rust header and container guards against raster decompression bombs
//! (including multi-frame animated GIF and WebP `VP8X`/`ANIM`/`ANMF` streams).
//!
//! Runs before untrusted bytes reach GPUI's downstream image decoders, which
//! otherwise decode every animated frame into a full-canvas RGBA buffer without
//! a cumulative frame-count or decoded-byte limit.

/// Default decoded RGBA budget for avatars and animated previews (16 MiB).
pub const MAX_AVATAR_DECODED_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum decoded RGBA budget for a single static `4096x4096` avatar (64 MiB).
pub const MAX_STATIC_AVATAR_DECODED_BYTES: u64 = 64 * 1024 * 1024;

const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const GIF_HEADER_LEN: usize = 13;
const WEBP_VP8X_ANIM_FLAG: u8 = 0x02;
const WEBP_VP8X_HEADER_END: usize = 30;
const WEBP_ANMF_HEADER_LEN: usize = 16;

/// Supported raster container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RasterFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
}

impl RasterFormat {
    /// Maps a canonical lowercase extension (`png`, `jpg`/`jpeg`, `gif`, `webp`, `bmp`).
    pub fn from_ext(ext: &str) -> Option<Self> {
        match ext {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "webp" => Some(Self::Webp),
            "bmp" => Some(Self::Bmp),
            _ => None,
        }
    }
}

fn u16_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u32::from(u16::from_le_bytes([slice[0], slice[1]])))
}

fn u16_be(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u32::from(u16::from_be_bytes([slice[0], slice[1]])))
}

fn u24_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(3)?)?;
    Some(u32::from(slice[0]) | (u32::from(slice[1]) << 8) | (u32::from(slice[2]) << 16))
}

fn u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn u32_be(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn i32_le(bytes: &[u8], off: usize) -> Option<i32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Sniffs the raster container format from leading magic bytes.
pub fn detect_format(bytes: &[u8]) -> Option<RasterFormat> {
    if bytes.starts_with(PNG_SIG) {
        Some(RasterFormat::Png)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(RasterFormat::Gif)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(RasterFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(RasterFormat::Webp)
    } else if bytes.starts_with(b"BM") {
        Some(RasterFormat::Bmp)
    } else {
        None
    }
}

/// Parses raw `(width, height)` pixel dimensions from a raster header without decoding.
///
/// May return `0` for either edge when a header explicitly encodes zero dimensions;
/// callers enforcing safety must reject `0` (or use [`check_raster_decode_budget`]).
pub fn parse_raster_dimensions(format: RasterFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    match format {
        RasterFormat::Png => parse_png_dimensions(bytes),
        RasterFormat::Gif => parse_gif_dimensions(bytes),
        RasterFormat::Jpeg => parse_jpeg_dimensions(bytes),
        RasterFormat::Webp => parse_webp_dimensions(bytes),
        RasterFormat::Bmp => parse_bmp_dimensions(bytes),
    }
}

/// Convenience wrapper around [`parse_raster_dimensions`] accepting a file extension.
pub fn parse_raster_dimensions_ext(ext: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    parse_raster_dimensions(RasterFormat::from_ext(ext)?, bytes)
}

fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || !bytes.starts_with(PNG_SIG) || u32_be(bytes, 8)? != 13 {
        return None;
    }
    (bytes.get(12..16)? == b"IHDR").then_some((u32_be(bytes, 16)?, u32_be(bytes, 20)?))
}

fn parse_gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    Some((u16_le(bytes, 6)?, u16_le(bytes, 8)?))
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        while i < bytes.len() && bytes[i] != 0xff {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xff {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        let seg = usize::try_from(u16_be(bytes, i)?).ok()?;
        let seg_end = i.checked_add(seg)?;
        if seg < 2 || seg_end > bytes.len() {
            return None;
        }
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) && seg >= 7 {
            return Some((u16_be(bytes, i + 5)?, u16_be(bytes, i + 3)?));
        }
        i = seg_end;
    }
    None
}

fn parse_vp8_payload_dims(payload: &[u8]) -> Option<(u32, u32)> {
    if payload.len() < 10 || payload[3..6] != [0x9d, 0x01, 0x2a] {
        return None;
    }
    Some((u16_le(payload, 6)? & 0x3fff, u16_le(payload, 8)? & 0x3fff))
}

fn parse_vp8l_payload_dims(payload: &[u8]) -> Option<(u32, u32)> {
    if payload.len() < 5 || payload[0] != 0x2f {
        return None;
    }
    let bits = u32_le(payload, 1)?;
    Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
}

fn parse_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 25 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match bytes.get(12..16)? {
        b"VP8 " => parse_vp8_payload_dims(bytes.get(20..)?),
        b"VP8L" => parse_vp8l_payload_dims(bytes.get(20..)?),
        b"VP8X" if bytes.len() >= WEBP_VP8X_HEADER_END => {
            Some((1 + u24_le(bytes, 24)?, 1 + u24_le(bytes, 27)?))
        }
        _ => None,
    }
}

fn parse_bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 22 || &bytes[0..2] != b"BM" {
        return None;
    }
    let dib_size = u32_le(bytes, 14)?;
    if dib_size == 12 {
        Some((u16_le(bytes, 18)?, u16_le(bytes, 20)?))
    } else if dib_size >= 40 && bytes.len() >= 26 {
        let w = i32_le(bytes, 18)?;
        let h = i32_le(bytes, 22)?;
        if w <= 0 || h == 0 {
            return Some((0, 0));
        }
        Some((w.unsigned_abs(), h.unsigned_abs()))
    } else {
        None
    }
}

fn single_frame_bytes(w: u32, h: u32, max_dim: u32, max_total_bytes: u64) -> Option<u64> {
    if w == 0 || h == 0 || w > max_dim || h > max_dim {
        return None;
    }
    let bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    (bytes <= max_total_bytes).then_some(bytes)
}

fn color_table_bytes(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        return 0;
    }
    (1usize << (usize::from(packed & 0x07) + 1)) * 3
}

fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = usize::from(*bytes.get(pos)?);
        pos = pos.checked_add(1)?;
        if len == 0 {
            return Some(pos);
        }
        pos = pos.checked_add(len)?;
        if pos > bytes.len() {
            return None;
        }
    }
}

fn check_gif_budget(
    bytes: &[u8],
    max_dim: u32,
    max_total_bytes: u64,
    allow_animated: bool,
) -> Option<()> {
    if bytes.len() < GIF_HEADER_LEN
        || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
    {
        return None;
    }
    let w = u16_le(bytes, 6)?;
    let h = u16_le(bytes, 8)?;
    let canvas_bytes = single_frame_bytes(w, h, max_dim, max_total_bytes)?;
    let mut pos = GIF_HEADER_LEN.checked_add(color_table_bytes(bytes[10]))?;
    if pos > bytes.len() {
        return None;
    }
    let mut frames = 0u64;
    let mut total_bytes = 0u64;
    loop {
        let intro = *bytes.get(pos)?;
        pos = pos.checked_add(1)?;
        match intro {
            0x3b => break,
            0x21 => {
                let _label = *bytes.get(pos)?;
                pos = skip_gif_sub_blocks(bytes, pos.checked_add(1)?)?;
            }
            0x2c => {
                let desc_end = pos.checked_add(9)?;
                if desc_end > bytes.len() {
                    return None;
                }
                let iw = u16_le(bytes, pos + 4)?;
                let ih = u16_le(bytes, pos + 6)?;
                let sub_bytes = single_frame_bytes(iw, ih, max_dim, max_total_bytes)?;
                let lpacked = bytes[pos + 8];
                frames = frames.checked_add(1)?;
                if !allow_animated && frames > 1 {
                    return None;
                }
                total_bytes = total_bytes.checked_add(canvas_bytes.max(sub_bytes))?;
                if total_bytes > max_total_bytes {
                    return None;
                }
                pos = desc_end.checked_add(color_table_bytes(lpacked))?;
                let _lzw_min = *bytes.get(pos)?;
                pos = skip_gif_sub_blocks(bytes, pos.checked_add(1)?)?;
            }
            _ => return None,
        }
    }
    (frames > 0).then_some(())
}

fn check_webp_budget(
    bytes: &[u8],
    max_dim: u32,
    max_total_bytes: u64,
    allow_animated: bool,
) -> Option<()> {
    if bytes.len() < 20 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let riff_size = usize::try_from(u32_le(bytes, 4)?).ok()?;
    let riff_end = 8usize.checked_add(riff_size)?;
    let riff_padded_end = riff_end.checked_add(riff_size & 1)?;
    if riff_end < 20
        || (bytes.len() != riff_end && bytes.len() != riff_padded_end)
        || (riff_size & 1 == 1 && bytes.len() == riff_padded_end && bytes[riff_end] != 0)
    {
        return None;
    }
    let first_tag = bytes.get(12..16)?;
    let first_size = usize::try_from(u32_le(bytes, 16)?).ok()?;
    let first_end = 20usize.checked_add(first_size)?;
    if first_end > riff_end {
        return None;
    }
    let first_payload = &bytes[20..first_end];
    match first_tag {
        b"VP8 " => {
            let (w, h) = parse_vp8_payload_dims(first_payload)?;
            single_frame_bytes(w, h, max_dim, max_total_bytes)?;
            Some(())
        }
        b"VP8L" => {
            let (w, h) = parse_vp8l_payload_dims(first_payload)?;
            single_frame_bytes(w, h, max_dim, max_total_bytes)?;
            Some(())
        }
        b"VP8X" if first_size == 10 => {
            let has_anim_flag = first_payload[0] & WEBP_VP8X_ANIM_FLAG != 0;
            if has_anim_flag && !allow_animated {
                return None;
            }
            let w = 1 + u24_le(first_payload, 4)?;
            let h = 1 + u24_le(first_payload, 7)?;
            let canvas_bytes = single_frame_bytes(w, h, max_dim, max_total_bytes)?;
            check_webp_vp8x_chunks(
                &bytes[WEBP_VP8X_HEADER_END..],
                max_dim,
                max_total_bytes,
                canvas_bytes,
                has_anim_flag,
                allow_animated,
            )
        }
        _ => None,
    }
}

fn riff_chunk_padded_end(buf: &[u8], cend: usize, csize: usize) -> Option<usize> {
    let padded = cend.checked_add(csize & 1)?;
    if padded > buf.len() || (csize & 1 == 1 && buf[cend] != 0) {
        return None;
    }
    Some(padded)
}

fn check_webp_anmf_subchunks(
    inner: &[u8],
    fw: u32,
    fh: u32,
    max_dim: u32,
    max_total_bytes: u64,
) -> Option<()> {
    let (mut pos, mut saw_alph, mut saw_bitstream) = (0usize, false, false);
    while pos < inner.len() {
        let tag = inner.get(pos..pos.checked_add(4)?)?;
        let csize = usize::try_from(u32_le(inner, pos + 4)?).ok()?;
        let cstart = pos.checked_add(8)?;
        let cend = cstart.checked_add(csize)?;
        let padded = riff_chunk_padded_end(inner, cend, csize)?;
        let payload = &inner[cstart..cend];
        match tag {
            b"ALPH" if !saw_alph && !saw_bitstream && csize >= 1 => saw_alph = true,
            b"VP8 " | b"VP8L" if !saw_bitstream => {
                let (sw, sh) = if tag == b"VP8 " {
                    parse_vp8_payload_dims(payload)?
                } else {
                    parse_vp8l_payload_dims(payload)?
                };
                if sw != fw || sh != fh {
                    return None;
                }
                single_frame_bytes(sw, sh, max_dim, max_total_bytes)?;
                saw_bitstream = true;
            }
            _ => return None,
        }
        pos = padded;
    }
    saw_bitstream.then_some(())
}

fn check_webp_vp8x_chunks(
    tail: &[u8],
    max_dim: u32,
    max_total_bytes: u64,
    canvas_bytes: u64,
    has_anim_flag: bool,
    allow_animated: bool,
) -> Option<()> {
    let mut pos = 0usize;
    let mut saw_anim = has_anim_flag;
    let mut saw_static = false;
    let mut anmf_frames = 0u64;
    let mut total_bytes = 0u64;
    while pos < tail.len() {
        let tag = tail.get(pos..pos.checked_add(4)?)?;
        let csize = usize::try_from(u32_le(tail, pos + 4)?).ok()?;
        let cstart = pos.checked_add(8)?;
        let cend = cstart.checked_add(csize)?;
        let padded_end = riff_chunk_padded_end(tail, cend, csize)?;
        let payload = &tail[cstart..cend];
        match tag {
            b"ANIM" => {
                saw_anim = true;
                if !allow_animated || csize < 6 {
                    return None;
                }
            }
            b"ANMF" => {
                saw_anim = true;
                if !allow_animated || csize < WEBP_ANMF_HEADER_LEN || csize & 1 == 1 {
                    return None;
                }
                let fw = 1 + u24_le(payload, 6)?;
                let fh = 1 + u24_le(payload, 9)?;
                let frame_bytes = single_frame_bytes(fw, fh, max_dim, max_total_bytes)?;
                check_webp_anmf_subchunks(
                    &payload[WEBP_ANMF_HEADER_LEN..],
                    fw,
                    fh,
                    max_dim,
                    max_total_bytes,
                )?;
                anmf_frames = anmf_frames.checked_add(1)?;
                total_bytes = total_bytes.checked_add(canvas_bytes.max(frame_bytes))?;
                if total_bytes > max_total_bytes {
                    return None;
                }
            }
            b"VP8 " => {
                let (sw, sh) = parse_vp8_payload_dims(payload)?;
                single_frame_bytes(sw, sh, max_dim, max_total_bytes)?;
                saw_static = true;
            }
            b"VP8L" => {
                let (sw, sh) = parse_vp8l_payload_dims(payload)?;
                single_frame_bytes(sw, sh, max_dim, max_total_bytes)?;
                saw_static = true;
            }
            _ => {}
        }
        pos = padded_end;
    }
    if saw_anim {
        (allow_animated && anmf_frames > 0).then_some(())
    } else {
        (saw_static || tail.is_empty()).then_some(())
    }
}

/// Returns `true` when `bytes` is a recognized raster image whose dimensions fit
/// within `1..=max_dim` and whose cumulative decoded RGBA size (`w * h * 4 * frames`)
/// fits within `max_total_bytes` (with overflow-safe arithmetic).
pub fn check_raster_decode_budget(bytes: &[u8], max_dim: u32, max_total_bytes: u64) -> bool {
    check_static_or_bounded_raster(bytes, max_dim, max_total_bytes, true)
}

/// Like [`check_raster_decode_budget`], and also rejects animated GIFs (`frames > 1`)
/// and animated WebP containers (`VP8X` animation bit `0x02`, `ANIM`, or `ANMF`) when
/// `allow_animated` is `false`.
pub fn check_static_or_bounded_raster(
    bytes: &[u8],
    max_dim: u32,
    max_total_bytes: u64,
    allow_animated: bool,
) -> bool {
    let Some(format) = detect_format(bytes) else {
        return false;
    };
    match format {
        RasterFormat::Gif => {
            check_gif_budget(bytes, max_dim, max_total_bytes, allow_animated).is_some()
        }
        RasterFormat::Webp => {
            check_webp_budget(bytes, max_dim, max_total_bytes, allow_animated).is_some()
        }
        RasterFormat::Png | RasterFormat::Jpeg | RasterFormat::Bmp => {
            parse_raster_dimensions(format, bytes)
                .and_then(|(w, h)| single_frame_bytes(w, h, max_dim, max_total_bytes))
                .is_some()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn build_gif(w: u16, h: u16, frames: usize, include_trailer: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(20 + frames * 15);
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&[0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff]);
        for _ in 0..frames {
            out.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0x02, 0x02, 0x44, 0x01, 0]);
        }
        if include_trailer {
            out.push(0x3b);
        }
        out
    }

    fn build_anim_webp(w: u32, h: u32, frames: usize, anim_flag: bool) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        body.extend_from_slice(b"VP8X");
        body.extend_from_slice(&10u32.to_le_bytes());
        let mut vp8x = [0u8; 10];
        if anim_flag {
            vp8x[0] = WEBP_VP8X_ANIM_FLAG;
        }
        vp8x[4..7].copy_from_slice(&(w - 1).to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&(h - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&vp8x);
        if frames > 0 {
            body.extend_from_slice(b"ANIM");
            body.extend_from_slice(&6u32.to_le_bytes());
            body.extend_from_slice(&[0u8; 6]);
        }
        for _ in 0..frames {
            body.extend_from_slice(b"ANMF");
            body.extend_from_slice(&30u32.to_le_bytes());
            body.extend_from_slice(&[0u8; 16]);
            body.extend_from_slice(b"VP8L\x05\0\0\0\x2f\0\0\0\0\0");
        }
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn accepts_valid_1x1_png_gif_webp_jpeg_and_bmp() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";
        let gif = build_gif(1, 1, 1, true);
        let jpeg = [0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0];
        let webp_vp8l = [
            b'R', b'I', b'F', b'F', 17, 0, 0, 0, b'W', b'E', b'B', b'P', b'V', b'P', b'8', b'L', 5,
            0, 0, 0, 0x2f, 0, 0, 0, 0,
        ];
        let mut bmp = [0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-1i32).to_le_bytes());

        let ok = |b| check_raster_decode_budget(b, 4096, MAX_AVATAR_DECODED_BYTES);
        let st = |b| check_static_or_bounded_raster(b, 4096, MAX_AVATAR_DECODED_BYTES, false);
        for sample in [png.as_slice(), &gif, &jpeg, &webp_vp8l, &bmp] {
            assert!(ok(sample) && st(sample));
        }
        // Static 1-frame 4096x4096 fits in 64 MiB and exceeds 16 MiB.
        let gif_4k = build_gif(4096, 4096, 1, true);
        let st_big =
            check_static_or_bounded_raster(&gif_4k, 4096, MAX_STATIC_AVATAR_DECODED_BYTES, false);
        assert!(st_big && !ok(&gif_4k));
        assert_eq!(detect_format(png), Some(RasterFormat::Png));
        assert_eq!(detect_format(b"GIF87a"), Some(RasterFormat::Gif));
        assert_eq!(detect_format(b"GIF89a"), Some(RasterFormat::Gif));
        assert_eq!(detect_format(b"\xff\xd8\xff\xe0"), Some(RasterFormat::Jpeg));
        assert_eq!(detect_format(b"RIFF\0\0\0\0WEBP"), Some(RasterFormat::Webp));
        assert_eq!(detect_format(b"BM"), Some(RasterFormat::Bmp));
        for bad in [
            b"".as_slice(),
            b"\x89PNG",
            b"\xff\xd8",
            b"\xff\xd8\x00",
            b"RIFF\0\0\0\0WAVE",
            b"\x7fELF",
            b"MZ\x90\0",
            b"#!/bin/sh",
            b"\xcf\xfa\xed\xfe",
            b"\xef\xbb\xbfhi",
            b"<svg/>",
            b"<html>",
        ] {
            assert_eq!(detect_format(bad), None, "bad={bad:?}");
        }
    }

    #[test]
    fn rejects_gif_100_frame_4096_bomb_quickly_and_rejects_malformed() {
        let bomb = build_gif(4096, 4096, 100, true);
        let start = Instant::now();
        assert!(!check_raster_decode_budget(
            &bomb,
            4096,
            MAX_STATIC_AVATAR_DECODED_BYTES
        ));
        assert!(!check_static_or_bounded_raster(
            &bomb,
            4096,
            MAX_STATIC_AVATAR_DECODED_BYTES,
            false
        ));
        assert!(
            start.elapsed().as_micros() < 1_000,
            "took {:?}",
            start.elapsed()
        );

        let small_anim = build_gif(16, 16, 4, true);
        let ok = |b: &[u8], cap| check_raster_decode_budget(b, 4096, cap);
        assert!(ok(&small_anim, MAX_AVATAR_DECODED_BYTES));
        assert!(!check_static_or_bounded_raster(
            &small_anim,
            4096,
            MAX_AVATAR_DECODED_BYTES,
            false
        ));
        assert!(!ok(&small_anim, 16 * 16 * 4 * 3));
        // 0-frame, truncated trailer, and truncated 10-byte header are rejected.
        for bad in [
            build_gif(1, 1, 0, true),
            build_gif(1, 1, 1, false),
            b"GIF89a\x01\x00\x01\x00".to_vec(),
        ] {
            assert!(!ok(&bad, 1024));
        }
        let mut with_ext = build_gif(1, 1, 1, true);
        with_ext.splice(19..19, [0x21, 0xf9, 0x04, 0, 0, 0, 0, 0]);
        assert!(check_static_or_bounded_raster(&with_ext, 4096, 1024, false));
        // Unknown block introducer is rejected.
        with_ext.insert(19, 0x7f);
        assert!(!check_raster_decode_budget(&with_ext, 4096, 1024));
    }

    #[test]
    fn rejects_animated_webp_vp8x_anmf_bombs_and_overflows() {
        let ok = |b| check_raster_decode_budget(b, 4096, MAX_AVATAR_DECODED_BYTES);
        let st = |b| check_static_or_bounded_raster(b, 4096, MAX_AVATAR_DECODED_BYTES, false);
        let bomb = build_anim_webp(4096, 4096, 100, true);
        assert!(!check_raster_decode_budget(
            &bomb,
            4096,
            MAX_STATIC_AVATAR_DECODED_BYTES
        ));
        assert!(!check_static_or_bounded_raster(
            &bomb,
            4096,
            MAX_STATIC_AVATAR_DECODED_BYTES,
            false
        ));
        // Animation chunks without the VP8X flag bit are still treated as animated.
        let sneaky = build_anim_webp(16, 16, 2, false);
        assert!(!st(&sneaky) && ok(&sneaky));

        let small = build_anim_webp(16, 16, 3, true);
        assert!(check_raster_decode_budget(&small, 4096, 16 * 16 * 4 * 3));
        assert!(!check_raster_decode_budget(&small, 4096, 16 * 16 * 4 * 2));
        assert!(!st(&small));

        // Truncated RIFF/ANMF and 0-frame animated VP8X are rejected.
        assert!(!ok(&small[..small.len() - 1]));
        let empty_anim = build_anim_webp(16, 16, 0, true);
        assert!(!ok(&empty_anim));
        // Static header-only 30-byte VP8X without animation bit stays accepted.
        let static_vp8x = build_anim_webp(4096, 4096, 0, false);
        assert!(check_static_or_bounded_raster(
            &static_vp8x,
            4096,
            MAX_STATIC_AVATAR_DECODED_BYTES,
            false
        ));
        // Overflow-safe check on u32::MAX dimensions and i32::MIN BMP height.
        let huge_png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\xff\xff\xff\xff\xff\xff\xff\xff";
        assert!(!check_raster_decode_budget(huge_png, u32::MAX, u64::MAX));
        let mut min_bmp = [0u8; 26];
        min_bmp[0..2].copy_from_slice(b"BM");
        min_bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        min_bmp[18..22].copy_from_slice(&1i32.to_le_bytes());
        min_bmp[22..26].copy_from_slice(&i32::MIN.to_le_bytes());
        assert!(!ok(&min_bmp) && !ok(b"not-an-image"));
    }

    #[test]
    fn rejects_webp_trailing_bytes_anmf_inner_bombs_and_oversized_gif_frame() {
        const VP8_1: &[u8] = b"VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x01\0\x01\0";
        const VP8_2: &[u8] = b"VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x02\0\x02\0";
        const VP8_MAX: &[u8] = b"VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\xff\x3f\xff\x3f";
        const VP8L_MAX: &[u8] = b"VP8L\x05\0\0\0\x2f\xff\xff\xff\x0f\0";
        const ALPH: &[u8] = b"ALPH\x01\0\0\0\0\0";
        const ANIM: &[u8] = b"ANIM\x06\0\0\0\0\0\0\0\0\0";
        let ok = |b: &[u8]| check_raster_decode_budget(b, 4096, MAX_AVATAR_DECODED_BYTES);
        let vp8x = |w, h, anim, tail: &[u8]| {
            let mut out = build_anim_webp(w, h, 0, anim);
            out.extend_from_slice(tail);
            let riff = (out.len() - 8) as u32;
            out[4..8].copy_from_slice(&riff.to_le_bytes());
            out
        };
        let anmf = |inner: &[u8]| {
            let mut out = [b"ANMF\0\0\0\0".as_slice(), &[0u8; 16], inner].concat();
            let sz = (out.len() - 8) as u32;
            out[4..8].copy_from_slice(&sz.to_le_bytes());
            out.resize(out.len() + (sz as usize & 1), 0);
            out
        };

        // 48-byte 1x1 VP8X (riff_size=22) + trailing 16383x16383 VP8 past riff_end.
        let vp8x_oob = [build_anim_webp(1, 1, 0, false).as_slice(), VP8_MAX].concat();
        assert_eq!(vp8x_oob.len(), 48);
        assert!(!ok(&vp8x_oob));
        assert!(!check_static_or_bounded_raster(
            &vp8x_oob,
            4096,
            MAX_STATIC_AVATAR_DECODED_BYTES,
            false
        ));

        // 124-byte 2048x2048 animated VP8X (riff_size=76) with hidden 2nd ANMF past riff_end.
        let anmf40 = anmf(b"VP8L\x08\0\0\0\x2f\0\0\0\0\0\0\0");
        let mut anim_oob = vp8x(2048, 2048, true, &[ANIM, &anmf40].concat());
        assert!(anim_oob.len() == 84 && ok(&anim_oob));
        anim_oob.extend_from_slice(&anmf40);
        assert!(anim_oob.len() == 124 && !ok(&anim_oob));

        // ANMF inner subchunks: reject bombs, mismatches, empty, and truncated chunks.
        let mk = |inner: &[u8]| vp8x(1, 1, true, &[ANIM, &anmf(inner)].concat());
        let alph_bomb = [ALPH, VP8_MAX].concat();
        for bad in [
            VP8_MAX,
            VP8L_MAX,
            &alph_bomb,
            VP8_2,
            ALPH,
            b"",
            &VP8_1[..12],
            b"XXXX\x04\0\0\0\0\0\0\0",
        ] {
            assert!(!ok(&mk(bad)), "expected rejection for len={}", bad.len());
        }
        assert!(ok(&mk(&[ALPH, VP8_1].concat())));
        assert!(ok(&mk(&[ALPH, b"VP8L\x05\0\0\0\x2f\0\0\0\0\0"].concat())));
        for bad_pad in [
            [ALPH, b"VP8L\x05\0\0\0\x2f\0\0\0\0".as_slice()].concat(),
            [ALPH, b"VP8L\x05\0\0\0\x2f\0\0\0\0\x01".as_slice()].concat(),
            [b"ALPH\x01\0\0\0\0\x01".as_slice(), VP8_1].concat(),
        ] {
            assert!(!ok(&mk(&bad_pad)));
        }
        let (x0, x1) = (
            b"XXXX\x01\0\0\0\0\0".as_slice(),
            b"XXXX\x01\0\0\0\0A".as_slice(),
        );
        assert!(ok(&vp8x(1, 1, false, &[x0, VP8_1].concat())));
        assert!(!ok(&vp8x(1, 1, false, &[x1, VP8_1].concat())));

        // 278-byte odd-ANMF (csize=83) + non-zero 'A' pad hiding a 16383x16383 ANMF#2.
        let mut vp8_49 = [0u8; 57];
        vp8_49[..18].copy_from_slice(VP8_1);
        vp8_49[4] = 49;
        let mut anmf1 = anmf(&[b"ALPH\x02\0\0\0\0\0".as_slice(), &vp8_49].concat());
        anmf1[91] = b'A';
        let mut hidden = [0u8; 104];
        hidden[..8].copy_from_slice(b"NMF\x60\x60\0\0\0");
        hidden[23..33].copy_from_slice(b"ALPH\x02\0\0\0\0\0");
        hidden[33..51].copy_from_slice(VP8_MAX);
        let decoy = anmf(b"VP8L\x05\0\0\0\x2f\0\0\0\0\0");
        let mut desync = vp8x(1, 1, true, &[ANIM, &anmf1, &hidden, &decoy].concat());
        desync[20] |= 0x10;
        assert_eq!(desync.len(), 278);
        assert!(!check_raster_decode_budget(&desync, 16, 1024));
        desync[135] = 0;
        assert!(!check_raster_decode_budget(&desync, 16, 1024));

        // Odd RIFF pad byte: zero accepted; non-zero or extra byte and 65535^2 GIF rejected.
        let pad = b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f\0\0\0\0\0";
        assert!(ok(pad) && !ok(&[pad.as_slice(), &[0]].concat()));
        assert!(!ok(b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f\0\0\0\0A"));
        assert!(!ok(
            b"GIF89a\x01\0\x01\0\0\0\0,\0\0\0\0\xff\xff\xff\xff\0\x02\0;"
        ));
    }
}
