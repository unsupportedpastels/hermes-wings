//! Moves Opus packets from an Ogg file to a CAF file, which is the container AudioToolbox opens.
//! The audio itself is not touched.

/// Bounds on what a header may claim.
const MAX_PACKETS: usize = 60 * 60 * 400;

/// Splits an Ogg file with one stream into its packets.
pub(super) fn packets(ogg: &[u8]) -> Option<Vec<Vec<u8>>> {
    let (mut at, mut out, mut open) = (0, Vec::new(), Vec::new());
    while at < ogg.len() {
        let head = ogg.get(at..at + 27)?;
        if !head.starts_with(b"OggS") {
            return None;
        }
        let laces = ogg.get(at + 27..at + 27 + usize::from(head[26]))?;
        at += 27 + laces.len();
        for &lace in laces {
            open.extend_from_slice(ogg.get(at..at + usize::from(lace))?);
            at += usize::from(lace);
            // A packet ends with the first segment shorter than 255 bytes.
            if lace < 255 {
                out.push(std::mem::take(&mut open));
            }
        }
        if out.len() > MAX_PACKETS {
            return None;
        }
    }
    Some(out)
}

/// Samples at 48 kHz in one Opus packet (RFC 6716, section 3.1).
pub(super) fn samples_in(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = u32::from(toc >> 3);
    let frame = match config {
        0..12 => [480, 960, 1_920, 2_880][config as usize % 4],
        12..16 => [480, 960][config as usize % 2],
        _ => [120, 240, 480, 960][config as usize % 4],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(*packet.get(1)? & 0x3F),
    };
    Some(frame * frames)
}

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
/// A CAF integer: seven bits at a time, highest first.
fn push_var(out: &mut Vec<u8>, value: u32) {
    for shift in [28, 21, 14, 7] {
        if value >> shift != 0 {
            out.push((value >> shift) as u8 & 0x7F | 0x80);
        }
    }
    out.push(value as u8 & 0x7F);
}

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn chunk(out: &mut Vec<u8>, name: &[u8; 4], body: &[u8]) {
    out.extend(name);
    out.extend((body.len() as i64).to_be_bytes());
    out.extend(body);
}

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
/// The same audio as a CAF file, or `None` when `ogg` does not hold plain mono or stereo Opus.
pub(super) fn from_ogg(ogg: &[u8]) -> Option<Vec<u8>> {
    let packets = packets(ogg)?;
    let [head, _tags, audio @ ..] = &packets[..] else {
        return None;
    };
    let channels = u32::from(*head.get(9)?);
    let skip = u16::from_le_bytes([*head.get(10)?, *head.get(11)?]);
    if !head.starts_with(b"OpusHead") || !(1..=2).contains(&channels) || audio.is_empty() {
        return None;
    }
    let lengths = audio.iter().map(|p| samples_in(p));
    let lengths: Vec<u32> = lengths.collect::<Option<_>>()?;
    let even = lengths.iter().all(|&n| n == lengths[0]);
    let total: i64 = lengths.iter().map(|&n| i64::from(n)).sum();

    let mut desc = Vec::new();
    desc.extend(48_000f64.to_be_bytes());
    desc.extend(b"opus");
    // Flags, bytes per packet (varies), frames per packet (0 when it varies), channels, bits.
    let per_packet = if even { lengths[0] } else { 0 };
    for field in [0, 0, per_packet, channels, 0] {
        desc.extend(field.to_be_bytes());
    }
    let mut table = Vec::new();
    table.extend((audio.len() as i64).to_be_bytes());
    table.extend((total - i64::from(skip)).max(0).to_be_bytes());
    table.extend(i32::from(skip).to_be_bytes());
    table.extend(0i32.to_be_bytes());
    let mut data = vec![0; 4];
    for (packet, &length) in audio.iter().zip(&lengths) {
        push_var(&mut table, packet.len() as u32);
        if !even {
            push_var(&mut table, length);
        }
        data.extend(packet);
    }
    let mut out = b"caff\0\x01\0\0".to_vec();
    chunk(&mut out, b"desc", &desc);
    chunk(&mut out, b"pakt", &table);
    chunk(&mut out, b"data", &data);
    Some(out)
}
