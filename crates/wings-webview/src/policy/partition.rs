use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// Per-profile website data ("partitions")
// ---------------------------------------------------------------------------

/// The default profile's jar. Desktop: Hermes Desktop (`preview-guest-throttle.ts:13`).
pub const PREVIEW_GUEST_PARTITION: &str = "persist:hermes-preview";

/// Desktop: `normalizePreviewProfileKey`, Hermes Desktop (`preview-guest-throttle.ts:27-29`).
pub fn normalize_profile_key(profile: Option<&str>) -> String {
    let key = profile.unwrap_or("").trim();
    if key.is_empty() {
        "default".into()
    } else {
        key.into()
    }
}

/// `encodeURIComponent(id).replace(/%/g, '_')`.
/// Desktop: `sanitizePartitionComponent`, Hermes Desktop (`preview-guest-throttle.ts:20-22`).
fn sanitize_partition_component(id: &str) -> String {
    let mut out = String::new();
    for b in id.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("_{b:02X}"));
        }
    }
    out
}

/// The jar a tab owned by `profile` uses: the launch jar for the default (or
/// empty) profile and a sibling jar per named profile.
/// Desktop: `previewPartitionForProfile`, Hermes Desktop (`preview-guest-throttle.ts:38-42`),
/// used for the `<webview>` partition at `src/app/chat/right-rail/preview-pane.tsx:364-367,1122`.
pub fn partition_for_profile(profile: Option<&str>) -> String {
    let key = normalize_profile_key(profile);
    if key == "default" {
        PREVIEW_GUEST_PARTITION.into()
    } else {
        format!(
            "{PREVIEW_GUEST_PARTITION}-{}",
            sanitize_partition_component(&key)
        )
    }
}

/// The launch jar and its per-profile siblings, nothing else.
/// Desktop: `isPreviewPartition`, Hermes Desktop (`preview-guest-throttle.ts:51-56`).
pub fn is_preview_partition(partition: Option<&str>) -> bool {
    match partition {
        Some(p) => {
            p == PREVIEW_GUEST_PARTITION || p.starts_with(&format!("{PREVIEW_GUEST_PARTITION}-"))
        }
        None => false,
    }
}

/// The identifier (UUID text) of a partition's persistent WebKit data store
/// (`WKWebsiteDataStore dataStoreForIdentifier:`): SHA-256 of the partition
/// name shaped as an RFC 9562 version-8 UUID, so the same partition reopens
/// the same store across launches and partitions never share one.
pub fn data_store_identifier(partition: &str) -> String {
    let digest = Sha256::digest(format!("hermes-wings web data store\0{partition}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x80;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex[0..4].concat(),
        hex[4..6].concat(),
        hex[6..8].concat(),
        hex[8..10].concat(),
        hex[10..16].concat()
    )
}
