//! The composer's model of a file waiting to be sent.

/// Pending file or image attachment rendered in the composer chip strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentChip {
    pub id: String,
    pub label: String,
    pub is_image: bool,
    pub size_bytes: u64,
    pub mime: String,
}

impl AttachmentChip {
    /// Formats `size_bytes` as a compact human-readable byte size (`B`, `KB`, `MB`, `GB`).
    pub fn formatted_size(&self) -> String {
        const KB: f64 = 1024.0;
        let (bytes, mb, gb) = (self.size_bytes as f64, KB * KB, KB * KB * KB);
        if bytes >= gb {
            format!("{:.1} GB", bytes / gb)
        } else if bytes >= mb {
            format!("{:.1} MB", bytes / mb)
        } else if bytes >= KB {
            format!("{:.0} KB", bytes / KB)
        } else {
            format!("{} B", self.size_bytes)
        }
    }
}
