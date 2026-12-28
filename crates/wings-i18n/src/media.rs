//! Desktop's words around a video or sound that would not play. It writes them in the component
//! instead of its catalog (`components/chat/media-attachment.tsx:33-64`).

pub const OPEN_VIDEO_FILE: &str = "Open video file";
pub const OPEN_AUDIO_FILE: &str = "Open audio file";

/// The file could not be fetched.
pub fn fetch_failed(name: &str) -> String {
    format!("Couldn't fetch {name} from the gateway (missing, unreadable, or too large).")
}
