//! Bounded, read-only ZIP central-directory parser and RFC 1951 raw deflate
//! inflater for marketplace `.vsix` theme archives.
use super::{E, Res, has_ctrl, ok};
use std::collections::HashMap;

pub(super) const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
pub(super) const ZIP_CD_SIG: u32 = 0x0201_4b50;
pub(super) const ZIP_LOCAL_SIG: u32 = 0x0403_4b50;
pub(super) const ZIP_METHOD_STORE: u16 = 0;
pub(super) const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_BIG: &str = "Zip entry exceeds the extraction size limit.";

fn rd16(b: &[u8], o: usize) -> Option<u16> {
    let s = b.get(o..o.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}
fn rd32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn is_safe_zip_name(n: &str) -> bool {
    let b = n.as_bytes();
    let drv = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let bad = n.is_empty() || drv || n.starts_with('/') || n.contains('\\') || n.contains("//");
    let t = n.strip_suffix('/').unwrap_or(n);
    !bad && !has_ctrl(n) && !t.is_empty() && !t.split('/').any(|s| matches!(s, "." | ".."))
}
#[derive(Clone, Copy)]
struct ZipEntry(u16, u32, usize, usize, usize);
/// Bounded, read-only central-directory index over an in-memory ZIP archive.
pub struct ZipArchive<'a>(&'a [u8], usize, HashMap<String, ZipEntry>);
impl<'a> ZipArchive<'a> {
    pub fn parse(d: &'a [u8]) -> Res<Self> {
        let (u2, u4) = (|o| rd16(d, o).unwrap_or(0), |o| rd32(d, o).unwrap_or(0));
        let z = |c, m| ok(c, E::InvalidArchive(m));
        z(d.len() >= 22, "Not a valid zip archive.")?;
        let lo = d.len().saturating_sub(22 + 65_535);
        let eo = (lo..=d.len() - 22).rev().find(|&i| u4(i) == ZIP_EOCD_SIG);
        let eo = eo.ok_or(E::InvalidArchive("Not a valid zip archive."))?;
        let (cnt, cl) = (u2(eo + 10), usize::from(u2(eo + 20)));
        let (csz, coff) = (u4(eo + 12), u4(eo + 16));
        z(eo + 22 + cl == d.len(), "Corrupt zip trailer.")?;
        let single = u2(eo + 4) == 0 && u2(eo + 6) == 0 && u2(eo + 8) == cnt;
        let z32 = cnt < u16::MAX && csz < u32::MAX && coff < u32::MAX;
        z(single && z32, "Unsupported multi-disk or ZIP64 archive.")?;
        z(usize::from(cnt) <= 16_384, "Too many zip entries.")?;
        let cd_off = coff as usize;
        let cd_end = cd_off.checked_add(csz as usize).filter(|&e| e <= eo);
        let cd_end = cd_end.ok_or(E::InvalidArchive("Bad CD bounds."))?;
        let (mut map, mut p) = (HashMap::with_capacity(usize::from(cnt).min(256)), cd_off);
        for _ in 0..cnt {
            z(p + 46 <= cd_end && u4(p) == ZIP_CD_SIG, "Bad CD header.")?;
            let (vm, fl, meth) = (u2(p + 4), u2(p + 8), u2(p + 10));
            let (crc, cp, uc, ea, lo) =
                (u4(p + 16), u4(p + 20), u4(p + 24), u4(p + 38), u4(p + 42));
            let (nl, el) = (usize::from(u2(p + 28)), usize::from(u2(p + 30)));
            let cml = usize::from(u2(p + 32));
            z(fl & 1 == 0, "Encrypted zip entries are unsupported.")?;
            let sym = (vm >> 8) == 3 && ((ea >> 16) & 0o170_000) == 0o120_000;
            z(!sym, "Symlink zip entries are disallowed.")?;
            let z32e = cp < u32::MAX && uc < u32::MAX && lo < u32::MAX;
            z(z32e, "ZIP64 entry.")?;
            let (ne, next) = (p + 46 + nl, p + 46 + nl + el + cml);
            z(next <= cd_end, "Truncated CD entry.")?;
            let nm = std::str::from_utf8(&d[p + 46..ne]);
            let nm = nm.map_err(|_| E::InvalidArchive("Bad UTF-8 name."))?;
            z(is_safe_zip_name(nm), "Zip entry path is unsafe.")?;
            let e = ZipEntry(meth, crc, cp as usize, uc as usize, lo as usize);
            z(map.insert(nm.to_owned(), e).is_none(), "Duplicate entry.")?;
            p = next;
        }
        Ok(Self(d, cd_off, map))
    }
    pub fn contains(&self, name: &str) -> bool {
        self.2.contains_key(name)
    }
    pub fn read_entry(&self, name: &str, max: usize) -> Res<Option<Vec<u8>>> {
        let z = |c, m| ok(c, E::InvalidArchive(m));
        z(is_safe_zip_name(name), "Zip entry path is unsafe.")?;
        let Some(&ZipEntry(meth, crc, comp, uncomp, lo)) = self.2.get(name) else {
            return Ok(None);
        };
        ok(uncomp <= max, E::TooLarge(ZIP_BIG))?;
        let h_ok = lo.checked_add(30).is_some_and(|v| v <= self.1);
        let sig = h_ok && rd32(self.0, lo) == Some(ZIP_LOCAL_SIG);
        z(sig, "Bad local header.")?;
        let bh = E::InvalidArchive("Bad local header.");
        let nl = usize::from(rd16(self.0, lo + 26).ok_or(bh.clone())?);
        let el = usize::from(rd16(self.0, lo + 28).ok_or(bh.clone())?);
        let start = lo.checked_add(30 + nl + el).ok_or(bh.clone())?;
        let end = start.checked_add(comp).filter(|&v| v <= self.1).ok_or(bh)?;
        let raw = &self.0[start..end];
        let out = match meth {
            ZIP_METHOD_STORE => {
                z(raw.len() == uncomp, "Bad stored length.")?;
                raw.to_vec()
            }
            ZIP_METHOD_DEFLATE => {
                let d = inflate_raw(raw, max)?;
                z(d.len() == uncomp, "Inflated length mismatch.")?;
                d
            }
            _ => return Err(E::InvalidArchive("Unsupported zip compression method.")),
        };
        z(crc32(&out) == crc, "Zip entry checksum mismatch.")?;
        Ok(Some(out))
    }
}
pub(super) fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}
struct BitReader<'a>(&'a [u8], usize, u64, u32);
impl<'a> BitReader<'a> {
    fn take(&mut self, n: u32) -> Res<u32> {
        while self.3 < n && self.1 < self.0.len() {
            self.2 |= u64::from(self.0[self.1]) << self.3;
            (self.1, self.3) = (self.1 + 1, self.3 + 8);
        }
        ok(self.3 >= n, E::InvalidArchive("Truncated deflate stream."))?;
        let v = (self.2 & ((1u64 << n) - 1)) as u32;
        (self.2, self.3) = (self.2 >> n, self.3 - n);
        Ok(v)
    }
    fn aligned(&mut self, n: usize) -> Res<&'a [u8]> {
        self.1 -= ((self.3 - (self.3 & 7)) / 8) as usize;
        (self.2, self.3) = (0, 0);
        let end = self.1.checked_add(n).filter(|&e| e <= self.0.len());
        let end = end.ok_or(E::InvalidArchive("Truncated deflate stream."))?;
        let s = &self.0[self.1..end];
        self.1 = end;
        Ok(s)
    }
}
struct Huff([u16; 16], Vec<u16>);
impl Huff {
    fn build(lens: &[u8]) -> Res<Self> {
        let z = |c| ok(c, E::InvalidArchive("Bad Huffman tree."));
        let (mut cnt, mut off, mut left, mut tot) = ([0u16; 16], [0usize; 16], 1i32, 0usize);
        for &l in lens {
            z(l <= 15)?;
            if l > 0 {
                cnt[usize::from(l)] += 1;
            }
        }
        for i in 1..16 {
            left = (left << 1) - i32::from(cnt[i]);
            z(left >= 0)?;
            (off[i], tot) = (tot, tot + usize::from(cnt[i]));
        }
        let mut syms = vec![0u16; tot];
        for (sym, &l) in lens.iter().enumerate() {
            if l > 0 {
                let k = usize::from(l);
                (syms[off[k]], off[k]) = (sym as u16, off[k] + 1);
            }
        }
        Ok(Self(cnt, syms))
    }
    fn decode(&self, br: &mut BitReader<'_>) -> Res<u16> {
        let (mut code, mut first, mut idx) = (0i32, 0i32, 0i32);
        let bad = E::InvalidArchive("Bad code.");
        for &cnt in &self.0[1..] {
            code |= br.take(1)? as i32;
            let c = i32::from(cnt);
            if code - c < first {
                let s = self.1.get((idx + code - first) as usize).copied();
                return s.ok_or(bad);
            }
            (idx, first, code) = (idx + c, (first + c) << 1, code << 1);
        }
        Err(bad)
    }
}
fn read_dyn_tables(br: &mut BitReader<'_>) -> Res<(Huff, Huff)> {
    let clo = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let z = E::InvalidArchive;
    let (hl, hd) = (br.take(5)? as usize + 257, br.take(5)? as usize + 1);
    let hc = br.take(4)? as usize + 4;
    ok(hl <= 286 && hd <= 32, z("Bad deflate dynamic header."))?;
    let mut cl = [0u8; 19];
    for slot in clo.into_iter().take(hc) {
        cl[slot] = br.take(3)? as u8;
    }
    let (ct, tot, mut lens) = (Huff::build(&cl)?, hl + hd, Vec::with_capacity(hl + hd));
    while lens.len() < tot {
        let (val, rep) = match ct.decode(br)? {
            s @ 0..=15 => (s as u8, 1),
            16 => (
                *lens.last().ok_or(z("Bad repeat."))?,
                br.take(2)? as usize + 3,
            ),
            17 => (0, br.take(3)? as usize + 3),
            18 => (0, br.take(7)? as usize + 11),
            _ => return Err(z("Bad code-length symbol.")),
        };
        ok(rep <= tot - lens.len(), z("Deflate code-length overflow."))?;
        lens.resize(lens.len() + rep, val);
    }
    Ok((Huff::build(&lens[..hl])?, Huff::build(&lens[hl..])?))
}
pub(super) fn rfc1951_extra(code: usize, sh: usize, b0: usize) -> (u32, usize) {
    if code < (2 << sh) {
        return (0, b0 + code);
    }
    let e = (code - (1 << sh)) >> sh;
    (e as u32, (((1 << sh) + (code & ((1 << sh) - 1))) << e) + b0)
}
pub(super) fn inflate_raw(input: &[u8], max: usize) -> Res<Vec<u8>> {
    let z = |c, m| ok(c, E::InvalidArchive(m));
    let (big, mut br, mut out) = (E::TooLarge(ZIP_BIG), BitReader(input, 0, 0, 0), Vec::new());
    loop {
        let (bfinal, btype) = (br.take(1)?, br.take(2)?);
        match btype {
            0 => {
                let h = br.aligned(4)?;
                let len = u16::from_le_bytes([h[0], h[1]]);
                let nlen = u16::from_le_bytes([h[2], h[3]]);
                z(len == !nlen, "Bad stored block.")?;
                ok(usize::from(len) <= max - out.len(), big.clone())?;
                out.extend_from_slice(br.aligned(usize::from(len))?);
            }
            1 | 2 => {
                let (lit, dist) = if btype == 1 {
                    let mut ll = [8u8; 288];
                    ll[144..256].fill(9);
                    ll[256..280].fill(7);
                    (Huff::build(&ll)?, Huff::build(&[5u8; 32])?)
                } else {
                    read_dyn_tables(&mut br)?
                };
                loop {
                    match lit.decode(&mut br)? {
                        s @ 0..=255 => {
                            ok(out.len() < max, big.clone())?;
                            out.push(s as u8);
                        }
                        256 => break,
                        s @ 257..=285 => {
                            let i = usize::from(s - 257);
                            let (le, lb) = if i == 28 {
                                (0, 258)
                            } else {
                                rfc1951_extra(i, 2, 3)
                            };
                            let ml = lb + br.take(le)? as usize;
                            let j = usize::from(dist.decode(&mut br)?);
                            z(j < 30, "Bad deflate distance code.")?;
                            let (de, db) = rfc1951_extra(j, 1, 1);
                            let md = db + br.take(de)? as usize;
                            z(md > 0 && md <= out.len(), "Bad deflate distance.")?;
                            ok(ml <= max - out.len(), big.clone())?;
                            for _ in 0..ml {
                                let b = out[out.len() - md];
                                out.push(b);
                            }
                        }
                        _ => return Err(E::InvalidArchive("Bad deflate length code.")),
                    }
                }
            }
            _ => return Err(E::InvalidArchive("Invalid deflate block type.")),
        }
        if bfinal != 0 {
            return Ok(out);
        }
    }
}
