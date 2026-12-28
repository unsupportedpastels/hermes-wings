//! Files dropped on a terminal: their paths are typed at the prompt, quoted for the shell there.
//!
//! A shell on another machine cannot open this computer's files, so they are uploaded first and
//! the path the gateway stored them under is typed instead.

use std::io::Read;
use std::path::PathBuf;

use gpui::{Entity, Window};
use wings_i18n::generated::strings as s;
use wings_i18n::text;
use wings_platform::external_terminal::is_local_gateway_url;
use wings_protocol::http_proxy::{HttpProxyClient, MAX_UPLOAD_FILE_BYTES};
use wings_protocol::ssh_remote::is_ssh;
use wings_shell::model::ToastTone;

use super::super::{Cx, Ws, state};
use super::pane::Pane;
use super::session::Launch;
use crate::live_rest_ext::{RestTarget, upload_chat_file};

/// The largest upload as it is shown to the user.
const LIMIT: &str = "16 MiB";

/// The shell's program: `C:\\...\\pwsh.exe` is `pwsh`, a login shell's `-zsh` is `zsh`.
fn program(shell: &str) -> String {
    let shell = shell.to_lowercase();
    let name = shell.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.strip_prefix('-').unwrap_or(name);
    name.strip_suffix(".exe").unwrap_or(name).to_owned()
}

/// Whether every shell reads `path` as one plain word.
fn is_plain(path: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':');
    path.starts_with(word) && path.chars().all(|c| word(c) || c == '-')
}

/// Quotes `path` so that `shell` reads it as one literal argument. `None` when there is no quoting
/// for that shell which holds for every name.
pub(super) fn quote(path: &str, shell: &str) -> Option<String> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return None;
    }
    let name = program(shell);
    if name.starts_with("pwsh") || name.starts_with("powershell") {
        // PowerShell takes the typographic quotes for single quotes too.
        let mut out = String::from("'");
        for c in path.chars() {
            out.extend(std::iter::repeat_n(
                c,
                1 + usize::from(matches!(c, '\'' | '\u{2018}'..='\u{201b}')),
            ));
        }
        return Some(out + "'");
    }
    match name.as_str() {
        // `!` is replaced inside quotes when delayed expansion is on, and nothing tells.
        "cmd" => (!path.contains('!')).then(|| {
            let parts = path
                .split('%')
                .map(|p| format!("\"{}\"", p.replace('"', "\"\"")));
            parts.collect::<Vec<_>>().join("^%")
        }),
        "fish" => {
            let inner = path.replace('\\', "\\\\").replace('\'', "\\'");
            Some(format!("'{inner}'"))
        }
        "csh" | "tcsh" => {
            let mut out = String::from("'");
            for c in path.chars() {
                match c {
                    '!' => out.push_str("\\!"),
                    '\\' | '\'' => out.extend(["'\\", c.encode_utf8(&mut [0; 4]), "'"]),
                    c => out.push(c),
                }
            }
            Some(out + "'")
        }
        "ash" | "bash" | "dash" | "ksh" | "mksh" | "sh" | "zsh" => {
            Some(format!("'{}'", path.replace('\'', "'\\''")))
        }
        _ => is_plain(path).then(|| path.to_owned()),
    }
}

/// The path with its control characters spelled out, so a notice can name it.
fn printable(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if c.is_control() {
            out.push_str(&format!("\\x{:02x}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `launch`'s shell runs on this computer and so sees its files.
fn runs_here(ws: &Ws, connection: &str, launch: &Launch) -> bool {
    let url = &launch.connection.url;
    is_local_gateway_url(url)
        && !is_ssh(url)
        && !ws.workspace.sidebar.is_cloud_connection(connection)
}

fn notice(ws: &mut Ws, title: &str, body: String, tone: ToastTone) {
    ws.push_toast(title, Some(body), tone);
}

/// What became of one dropped file.
enum Sent {
    Stored(String),
    TooLarge(String),
    Failed(String, String),
}

fn upload(launch: &Launch, path: &PathBuf) -> Sent {
    let name = path.file_name().unwrap_or(path.as_os_str());
    let name = printable(&name.to_string_lossy());
    let read = || -> Result<Option<Vec<u8>>, String> {
        let kind = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if !kind.is_file() {
            // Reading a folder or a device could fail late or never end.
            return Err(std::io::Error::from(std::io::ErrorKind::Unsupported).to_string());
        }
        if kind.len() > MAX_UPLOAD_FILE_BYTES as u64 {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        // The file may have grown since its size was read.
        file.take(MAX_UPLOAD_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        Ok((bytes.len() <= MAX_UPLOAD_FILE_BYTES).then_some(bytes))
    };
    let bytes = match read() {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Sent::TooLarge(name),
        Err(e) => return Sent::Failed(name, e),
    };
    let send = || -> Result<String, String> {
        let client = HttpProxyClient::new(launch.connection.clone()).map_err(|e| e.to_string())?;
        let target = RestTarget::new(client, Some(&launch.profile), None, 0);
        let target = target.map_err(|e| e.to_string())?;
        let stored = upload_chat_file(&target, &name, None, &bytes).map_err(|e| e.to_string())?;
        Ok(stored["path"].as_str().unwrap_or_default().to_owned())
    };
    match send() {
        Ok(path) => Sent::Stored(path),
        Err(e) => Sent::Failed(name, e),
    }
}

/// Types the paths of files dropped on the terminal in front.
pub(super) fn drop_paths(ws: &mut Ws, paths: &[PathBuf], window: &mut Window, cx: &mut Cx<'_>) {
    let terminal = &state(ws).terminal;
    let Some(at) = terminal.index() else { return };
    let (pane, connection) = (
        terminal.tabs[at].pane.clone(),
        terminal.tabs[at]
            .connection()
            .unwrap_or_default()
            .to_owned(),
    );
    let Some(launch) = pane.read(cx).launch.clone().filter(|_| !paths.is_empty()) else {
        return;
    };
    if runs_here(ws, &connection, &launch) {
        let paths = paths.iter().map(|p| p.to_string_lossy().into_owned());
        return type_paths(ws, &pane, paths.collect(), window, cx);
    }
    let paths = paths.to_vec();
    let sent = crate::live_bridge::run_off_thread("wings-terminal-drop", move || {
        let sent = paths.iter().map(|p| upload(&launch, p));
        (sent.collect::<Vec<_>>(), launch.connection.token.clone())
    });
    // The tab may be closed meanwhile; the paths never go to another one.
    let pane = pane.downgrade();
    cx.spawn_in(window, async move |weak, cx| {
        let Some((sent, token)) = sent.await else {
            return;
        };
        let _ = weak.update_in(cx, |ws, window, cx| {
            let (mut stored, mut large) = (Vec::new(), Vec::new());
            for file in sent {
                match file {
                    Sent::Stored(path) => stored.push(path),
                    Sent::TooLarge(name) => large.push(name),
                    Sent::Failed(name, e) => {
                        let title = text(
                            "rightSidebar.terminalDropUploadFailed",
                            &[("name", name.as_str())],
                        );
                        let e = crate::runtime::sanitize_error_message(&e, &[&token]);
                        notice(ws, &title, e, ToastTone::Danger);
                    }
                }
            }
            if !large.is_empty() {
                let body = text(
                    "rightSidebar.terminalDropTooLarge",
                    &[("names", &large.join(", ")), ("limit", LIMIT)],
                );
                let title = s::RIGHT_SIDEBAR_TERMINAL_DROP_TOO_LARGE_TITLE;
                notice(ws, title, body, ToastTone::Warning);
            }
            if let Some(pane) = pane.upgrade() {
                type_paths(ws, &pane, stored, window, cx);
            }
            cx.notify();
        });
    })
    .detach();
}

fn type_paths(
    ws: &mut Ws,
    pane: &Entity<Pane>,
    paths: Vec<String>,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let shell = pane.read(cx).title.clone();
    let (mut typed, mut refused, mut unquotable) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        if path.chars().any(char::is_control) {
            refused.push(printable(&path));
        } else if let Some(quoted) = quote(&path, &shell) {
            typed.push(quoted);
        } else {
            unquotable.push(path);
        }
    }
    let title = s::RIGHT_SIDEBAR_TERMINAL_DROP_CONTROL_TITLE;
    if !refused.is_empty() {
        let names = refused.join(", ");
        let body = text("rightSidebar.terminalDropControl", &[("paths", &names)]);
        notice(ws, title, body, ToastTone::Warning);
    }
    if !unquotable.is_empty() {
        let names = unquotable.join(", ");
        let shell = program(&shell);
        let args = [("shell", shell.as_str()), ("paths", names.as_str())];
        let body = text("rightSidebar.terminalDropUnquotable", &args);
        notice(ws, title, body, ToastTone::Warning);
    }
    if !typed.is_empty() {
        let line = format!("{} ", typed.join(" "));
        pane.update(cx, |pane, cx| pane.paste_text(&line, cx));
        let focus = pane.read(cx).focus.clone();
        window.focus(&focus, cx);
    }
    cx.notify();
}
