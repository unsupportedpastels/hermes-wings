//! Ensures symbol-only KaTeX `.ttf` fonts (`KaTeX_AMS`, `KaTeX_Size1..4`) load as primary fonts
//! in GPUI's `CosmicTextSystem` without modifying the upstream `.ttf` files on disk.
//!
//! `gpui_renderer_wgpu::CosmicTextSystem::load_family` skips any primary face whose `cmap` does
//! not map `'m'` (`U+006D`). The upstream KaTeX math-symbol and delimiter fonts intentionally omit
//! lowercase Latin letters (and `wings-transcript::math_layout` never renders `'m'` in those
//! families). We synthesize a single `(U+006D -> space_or_first_gid)` mapping in memory when
//! scanning those fonts so Linux/headless rendering matches Desktop's KaTeX glyphs while keeping
//! the bundled `.ttf` bytes verbatim on disk.

use std::borrow::Cow;

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
const CODEPOINT_M: u16 = b'm' as u16;
#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
const CODEPOINT_SPACE: u16 = b' ' as u16;
#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
const HEAD_CHECKSUM_MAGIC: u32 = 0xB1B0_AFBA;

/// Returns `true` on targets where `gpui_platform` uses `CosmicTextSystem` (Linux and FreeBSD).
/// macOS uses `font-kit`/CoreText and Windows uses DirectWrite, so both receive untouched bytes.
#[cfg(test)]
pub(crate) const fn uses_cosmic_text_system() -> bool {
    cfg!(any(target_os = "linux", target_os = "freebsd"))
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub(crate) fn is_katex_symbol_ttf(name: &str) -> bool {
    name.starts_with("KaTeX_AMS") || name.starts_with("KaTeX_Size")
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub(crate) fn ensure_primary_loadable(name: &str, bytes: Vec<u8>) -> Cow<'static, [u8]> {
    if is_katex_symbol_ttf(name)
        && let Some(patched) = patch_cmap_add_m(&bytes)
    {
        return Cow::Owned(patched);
    }
    Cow::Owned(bytes)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub(crate) fn ensure_primary_loadable(_name: &str, bytes: Vec<u8>) -> Cow<'static, [u8]> {
    Cow::Owned(bytes)
}

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
fn be_u16(data: &[u8], off: usize) -> Option<u16> {
    let s: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(s))
}

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
fn be_u32(data: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(s))
}

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for chunk in data.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(buf));
    }
    sum
}

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
fn decode_format4(sub: &[u8]) -> Option<Vec<(u16, u16)>> {
    if be_u16(sub, 0)? != 4 {
        return None;
    }
    let seg_count_x2 = usize::from(be_u16(sub, 6)?);
    if seg_count_x2 == 0 || seg_count_x2 % 2 != 0 {
        return None;
    }
    let seg_count = seg_count_x2 / 2;
    let end_off = 14;
    let start_off = end_off + seg_count_x2 + 2;
    let delta_off = start_off + seg_count_x2;
    let range_off = delta_off + seg_count_x2;
    if sub.len() < range_off + seg_count_x2 {
        return None;
    }
    let mut pairs = Vec::new();
    for i in 0..seg_count {
        let end = be_u16(sub, end_off + i * 2)?;
        let start = be_u16(sub, start_off + i * 2)?;
        let delta = be_u16(sub, delta_off + i * 2)? as i16;
        let ro = be_u16(sub, range_off + i * 2)?;
        if end == 0xFFFF && start == 0xFFFF {
            break;
        }
        if start > end {
            return None;
        }
        for cp in start..=end {
            let gid = if ro == 0 {
                (cp as i32 + i32::from(delta)) as u16
            } else {
                let ptr = range_off + i * 2 + usize::from(ro) + usize::from(cp - start) * 2;
                let raw = be_u16(sub, ptr)?;
                if raw == 0 {
                    0
                } else {
                    (i32::from(raw) + i32::from(delta)) as u16
                }
            };
            if gid != 0 {
                pairs.push((cp, gid));
            }
        }
    }
    Some(pairs)
}

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
fn encode_format4_cmap(pairs: &[(u16, u16)]) -> Vec<u8> {
    let mut segs: Vec<(u16, u16, u16)> = Vec::new();
    for &(cp, gid) in pairs {
        if let Some(last) = segs.last_mut()
            && cp == last.1.wrapping_add(1)
            && gid == last.2.wrapping_add(cp - last.0)
        {
            last.1 = cp;
        } else {
            segs.push((cp, cp, gid));
        }
    }
    // Sentinel segment required by OpenType format 4.
    segs.push((0xFFFF, 0xFFFF, 0));

    let seg_count = segs.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let mut entry_selector = 0u16;
    while (1u16 << (entry_selector + 1)) <= seg_count {
        entry_selector += 1;
    }
    let search_range = (1u16 << entry_selector) * 2;
    let range_shift = seg_count_x2 - search_range;
    let sub_len = (16 + usize::from(seg_count) * 8) as u16;

    // Header (4B) + 2 encoding records: (0, 3) Unicode BMP and (3, 1) Windows BMP (16B).
    let mut out = Vec::with_capacity(20 + usize::from(sub_len));
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    for (pid, eid) in [(0u16, 3u16), (3u16, 1u16)] {
        out.extend_from_slice(&pid.to_be_bytes());
        out.extend_from_slice(&eid.to_be_bytes());
        out.extend_from_slice(&20u32.to_be_bytes());
    }
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&sub_len.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&seg_count_x2.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    for &(_, end, _) in &segs {
        out.extend_from_slice(&end.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(start, _, _) in &segs {
        out.extend_from_slice(&start.to_be_bytes());
    }
    for &(start, _, gid) in &segs {
        let delta = if start == 0xFFFF {
            1i16
        } else {
            gid.wrapping_sub(start) as i16
        };
        out.extend_from_slice(&delta.to_be_bytes());
    }
    for _ in &segs {
        out.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset
    }
    out
}

#[cfg(any(test, target_os = "linux", target_os = "freebsd"))]
pub(crate) fn patch_cmap_add_m(data: &[u8]) -> Option<Vec<u8>> {
    let num_tables = usize::from(be_u16(data, 4)?);
    let mut cmap_rec = None;
    let mut head_rec = None;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = data.get(rec..rec + 4)?;
        if tag == b"cmap" {
            cmap_rec = Some(rec);
        } else if tag == b"head" {
            head_rec = Some(rec);
        }
    }
    let (cmap_rec, head_rec) = (cmap_rec?, head_rec?);
    let cmap_off = usize::try_from(be_u32(data, cmap_rec + 8)?).ok()?;
    let cmap_len = usize::try_from(be_u32(data, cmap_rec + 12)?).ok()?;
    let cmap = data.get(cmap_off..cmap_off.checked_add(cmap_len)?)?;
    let head_off = usize::try_from(be_u32(data, head_rec + 8)?).ok()?;
    let head_len = usize::try_from(be_u32(data, head_rec + 12)?).ok()?;
    if head_len < 12 || data.len() < head_off.checked_add(head_len)? {
        return None;
    }

    let sub_count = usize::from(be_u16(cmap, 2)?);
    let mut pairs = None;
    for j in 0..sub_count {
        let sub_off = usize::try_from(be_u32(cmap, 4 + j * 8 + 4)?).ok()?;
        if let Some(sub) = cmap.get(sub_off..)
            && let Some(decoded) = decode_format4(sub)
        {
            pairs = Some(decoded);
            break;
        }
    }
    let mut pairs = pairs?;
    if pairs.iter().any(|&(cp, gid)| cp == CODEPOINT_M && gid != 0) {
        return None;
    }
    let m_gid = pairs
        .iter()
        .find_map(|&(cp, gid)| (cp == CODEPOINT_SPACE && gid != 0).then_some(gid))
        .unwrap_or(1);
    pairs.push((CODEPOINT_M, m_gid));
    pairs.sort_unstable();
    pairs.dedup_by_key(|p| p.0);

    let new_cmap = encode_format4_cmap(&pairs);
    let new_cmap_csum = sfnt_checksum(&new_cmap);
    let new_cmap_len = u32::try_from(new_cmap.len()).ok()?;

    let mut out = data.to_vec();
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    let new_cmap_off = u32::try_from(out.len()).ok()?;
    out.extend_from_slice(&new_cmap);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }

    out[cmap_rec + 4..cmap_rec + 8].copy_from_slice(&new_cmap_csum.to_be_bytes());
    out[cmap_rec + 8..cmap_rec + 12].copy_from_slice(&new_cmap_off.to_be_bytes());
    out[cmap_rec + 12..cmap_rec + 16].copy_from_slice(&new_cmap_len.to_be_bytes());
    out[head_off + 8..head_off + 12].copy_from_slice(&0u32.to_be_bytes());
    let adj = HEAD_CHECKSUM_MAGIC.wrapping_sub(sfnt_checksum(&out));
    out[head_off + 8..head_off + 12].copy_from_slice(&adj.to_be_bytes());
    Some(out)
}

#[cfg(test)]
pub(crate) fn assert_katex_families_load(dir: &std::path::Path) {
    let checks: &[(&str, u16)] = &[
        ("KaTeX_AMS-Regular.ttf", b'R' as u16),
        ("KaTeX_Size1-Regular.ttf", 0x222B), // ∫
        ("KaTeX_Size2-Regular.ttf", 0x220F), // ∏
        ("KaTeX_Size3-Regular.ttf", 0x221A), // √
        ("KaTeX_Size4-Regular.ttf", b'(' as u16),
    ];
    for &(name, keep_cp) in checks {
        let raw = std::fs::read(dir.join(name)).expect(name);
        let patched = patch_cmap_add_m(&raw).expect("symbol font should gain 'm' mapping");
        assert!(patch_cmap_add_m(&patched).is_none(), "{name} idempotent");
        assert_eq!(sfnt_checksum(&patched), HEAD_CHECKSUM_MAGIC, "{name} csum");
        let n = usize::from(be_u16(&patched, 4).unwrap());
        let co = (0..n)
            .find_map(|i| {
                let r = 12 + i * 16;
                (&patched[r..r + 4] == b"cmap").then(|| be_u32(&patched, r + 8).unwrap() as usize)
            })
            .unwrap();
        let pairs = decode_format4(&patched[co + 20..]).unwrap();
        assert!(
            pairs.iter().any(|&(c, g)| c == CODEPOINT_M && g != 0),
            "{name} missing 'm'"
        );
        assert!(
            pairs.iter().any(|&(c, g)| c == keep_cp && g != 0),
            "{name} lost 0x{keep_cp:04x}"
        );
        let loaded = ensure_primary_loadable(name, raw.clone());
        if uses_cosmic_text_system() {
            assert_eq!(
                loaded.as_ref(),
                patched.as_slice(),
                "{name} patched on Cosmic"
            );
        } else {
            assert_eq!(
                loaded.as_ref(),
                raw.as_slice(),
                "{name} untouched off Cosmic"
            );
        }
    }
}
