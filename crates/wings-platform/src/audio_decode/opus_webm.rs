//! Moves Opus packets from an Ogg file to a WebM file. Windows can read WebM and decode Opus by
//! itself, but Ogg only with an extension desktop programs cannot count on.

use super::opus_caf::{packets, samples_in};

/// Milliseconds after which a new cluster starts; a block's own time has only 16 bits.
const CLUSTER_MS: u64 = 5_000;
/// What a decoder should run through before a jump, in nanoseconds: 80 ms, as Opus asks.
const PRE_ROLL_NS: u64 = 80_000_000;

/// One element: its name, its length in eight bytes, its content.
fn element(name: u32, body: &[u8]) -> Vec<u8> {
    let name = name.to_be_bytes();
    let from = name.iter().position(|&b| b != 0).unwrap_or(3);
    let mut out = name[from..].to_vec();
    out.extend((body.len() as u64 | 1 << 56).to_be_bytes());
    out.extend(body);
    out
}

fn number(name: u32, value: u64) -> Vec<u8> {
    element(name, &value.to_be_bytes())
}

/// The same audio as a WebM file, or `None` when `ogg` does not hold plain mono or stereo Opus.
pub(super) fn from_ogg(ogg: &[u8]) -> Option<Vec<u8>> {
    let packets = packets(ogg)?;
    let [head, _tags, audio @ ..] = &packets[..] else {
        return None;
    };
    let channels = u64::from(*head.get(9)?);
    let skip = u64::from(u16::from_le_bytes([*head.get(10)?, *head.get(11)?]));
    if !head.starts_with(b"OpusHead") || !(1..=2).contains(&channels) || audio.is_empty() {
        return None;
    }
    let about = [
        number(0x4286, 1),
        number(0x42F7, 1),
        number(0x42F2, 4),
        number(0x42F3, 8),
        element(0x4282, b"webm"),
        number(0x4287, 4),
        number(0x4285, 2),
    ];
    // Times are in milliseconds.
    let info = [
        number(0x2A_D7B1, 1_000_000),
        element(0x4D80, b"Hermes"),
        element(0x5741, b"Hermes"),
    ];
    let sound = [
        element(0xB5, &48_000f64.to_be_bytes()),
        number(0x9F, channels),
    ];
    let track = [
        number(0xD7, 1),
        number(0x73C5, 1),
        number(0x83, 2),
        element(0x86, b"A_OPUS"),
        element(0x63A2, head),
        number(0x56AA, skip * 1_000_000 / 48),
        number(0x56BB, PRE_ROLL_NS),
        element(0xE1, &sound.concat()),
    ];
    let mut segment = element(0x1549_A966, &info.concat());
    segment.extend(element(0x1654_AE6B, &element(0xAE, &track.concat())));
    let (mut samples, mut start, mut cluster) = (0_u64, 0, number(0xE7, 0));
    for packet in audio {
        let now = samples / 48;
        if now - start >= CLUSTER_MS {
            segment.extend(element(0x1F43_B675, &cluster));
            (start, cluster) = (now, number(0xE7, now));
        }
        // Track 1, the time within the cluster, and "can be decoded by itself".
        let mut block = vec![0x81];
        block.extend((u16::try_from(now - start).ok()?).to_be_bytes());
        block.push(0x80);
        block.extend(packet);
        cluster.extend(element(0xA3, &block));
        samples += u64::from(samples_in(packet)?);
    }
    segment.extend(element(0x1F43_B675, &cluster));
    let mut out = element(0x1A45_DFA3, &about.concat());
    out.extend(element(0x1853_8067, &segment));
    Some(out)
}
