//! Pure-Rust gateway WebSocket/REST transport, wire types, auth, and credential storage.
//!
//! This crate has zero dependency on GPUI and is the sole crate permitted to open network sockets
//! or HTTP connections.

pub mod ansi;
pub mod api;
pub mod chat_items;
pub mod core;
pub mod credentials;
pub mod error_size;
pub mod fleet_roster;
mod gateway_auth;
pub mod groups;
pub mod groups_peers;
pub mod groups_room;
pub mod groups_status;
pub mod http_proxy;
pub mod link_previews;
pub mod local_attach;
pub mod local_gateway;
pub mod login;
pub mod marketplace;
pub mod net_proxy;
pub mod pin_sync;
pub mod prompt_history;
pub mod quit_guard;
pub mod remote_owner;
pub mod remote_probe;
pub mod remote_registry;
pub mod remote_rpc;
pub mod remote_watch;
pub mod remote_ws_probe;
pub mod route;
pub mod secret;
pub mod sidebar_model;
pub mod signin;
pub mod source_update;
pub mod speech_clip;
pub mod speech_text;
pub mod ssh_remote;
pub mod stt_stream;
pub mod transport;
pub mod tts;
pub mod url_embeds;
pub mod voice;
pub mod voice_live;
pub mod voice_prefs;
pub mod voice_text;
pub mod ws_tunnel;

pub use core::tool_title;

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-protocol";

/// Pinned Hermes Desktop baseline commit hash for protocol compatibility tracking.
pub const BASELINE_REV: &str = "584faae";

#[cfg(test)]
mod tests {
    use super::{BASELINE_REV, CRATE_NAME};

    /// A canceled or refused request may never reach the listener. Bound both the
    /// handshake and I/O so a missing request fails the test rather than its job.
    pub(crate) fn accept_request(listener: &std::net::TcpListener) -> std::net::TcpStream {
        use std::time::{Duration, Instant};
        let wait = Duration::from_secs(10);
        let deadline = Instant::now() + wait;
        listener.set_nonblocking(true).unwrap();
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    // macOS inherits the listener's nonblocking mode.
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(wait)).unwrap();
                    stream.set_write_timeout(Some(wait)).unwrap();
                    return stream;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no request within {wait:?}");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        }
    }

    #[test]
    fn crate_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "wings-protocol");
        assert_eq!(BASELINE_REV, "584faae");
    }
}
