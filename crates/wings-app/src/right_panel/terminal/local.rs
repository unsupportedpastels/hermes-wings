//! Shells this app starts itself, for a gateway on the same Windows PC. They speak like the
//! gateway's, so the rest of the terminal does not tell them apart.

use std::io::Read;
use std::sync::mpsc::sync_channel;

use wings_platform::local_terminal::LocalTerminal;
use wings_protocol::local_gateway::is_registered_local;
use wings_protocol::ws_tunnel::{UpstreamWsStream, WsMessage};

use super::session::{EXITED_REASON, Launch, META_PREFIX};

pub(super) fn is_for(launch: &Launch) -> bool {
    let connection = &launch.connection;
    !connection.oauth && connection.token.is_empty() && is_registered_local(&connection.url)
}

fn size(text: &str) -> Option<(usize, usize)> {
    let size = text.strip_prefix("\x1b[RESIZE:")?.strip_suffix(']')?;
    let (cols, rows) = size.split_once(';')?;
    Some((cols.parse().ok()?, rows.parse().ok()?))
}

pub(super) fn open(cwd: &str, at: (usize, usize)) -> std::io::Result<UpstreamWsStream> {
    let (mut terminal, mut output) = LocalTerminal::open(cwd, at)?;
    let (outbound, typed) = sync_channel(64);
    let (tell, inbound) = sync_channel(64);
    let meta = serde_json::json!({ "shell": terminal.shell, "cwd": terminal.cwd });
    let _ = tell.send(Ok(WsMessage::Text(format!("{META_PREFIX}{meta}"))));
    let thread = |name: &str| std::thread::Builder::new().name(name.into());
    thread("wings-terminal-out").spawn(move || {
        let mut buf = vec![0; 32 * 1024];
        // Read to the end even when nobody listens: closing the console waits for that.
        while let Ok(n @ 1..) = output.read(&mut buf) {
            let _ = tell.send(Ok(WsMessage::Binary(buf[..n].to_vec())));
        }
        let _ = tell.send(Ok(WsMessage::Close(Some((4410, EXITED_REASON.into())))));
    })?;
    thread("wings-terminal-in").spawn(move || {
        while let Ok(message) = typed.recv() {
            match message {
                WsMessage::Binary(bytes) if terminal.write(&bytes).is_err() => break,
                WsMessage::Text(text) => size(&text).into_iter().for_each(|s| terminal.resize(s)),
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        // Dropping the terminal ends the shell.
    })?;
    Ok(UpstreamWsStream {
        selected_protocol: None,
        outbound,
        inbound,
    })
}
