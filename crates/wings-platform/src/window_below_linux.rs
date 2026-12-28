//! Hyprland over its own socket, everything else through `xprop` and `xwininfo`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{Bounds, Listing, OpenWindow};

/// Hyprland freezes while a request stays open, so it is never left hanging.
const TIMEOUT: Duration = Duration::from_secs(1);
const MAX_WINDOWS: usize = 64;

pub(super) fn list(pid: u32) -> Result<Listing, String> {
    hyprland(pid).or_else(x11).ok_or_else(|| why().to_owned())
}

fn set(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

fn why() -> &'static str {
    let wayland = set("XDG_SESSION_TYPE").is_some_and(|t| t == "wayland")
        || (set("WAYLAND_DISPLAY").is_some() && set("DISPLAY").is_none());
    if set("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        "Could not enumerate windows: Hyprland did not answer on its IPC socket. Check that \
         `hyprctl clients` works from the same session Hermes is running in."
    } else if wayland {
        "Could not enumerate windows: this is a Wayland session, and Wayland does not let an \
         application see other applications\u{2019} windows. Log in to an X11/Xorg session, or \
         run Hermes under XWayland with DISPLAY set."
    } else {
        "Could not enumerate windows: this needs the xprop and xwininfo commands (the x11-utils \
         package on Debian/Ubuntu, xorg-x11-utils on Fedora)."
    }
}

fn hyprland(pid: u32) -> Option<Listing> {
    let signature = set("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = PathBuf::from(set("XDG_RUNTIME_DIR")?);
    let socket = runtime.join("hypr").join(signature).join(".socket.sock");
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    stream.write_all(b"j/clients").ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).ok()?;
    clients(&text, pid).filter(|l| !l.windows.is_empty())
}

/// Focus order stands in for stacking order here, so our own window is left out of the list: the
/// app in use is the focused one even while Wings floats above it. Only our workspace counts.
fn clients(text: &str, pid: u32) -> Option<Listing> {
    let raw: Vec<Value> = serde_json::from_str(text).ok()?;
    let bounds = |c: &Value| Bounds {
        x: c["at"][0].as_f64().unwrap_or_default(),
        y: c["at"][1].as_f64().unwrap_or_default(),
        width: c["size"][0].as_f64().unwrap_or_default(),
        height: c["size"][1].as_f64().unwrap_or_default(),
    };
    let ours = |c: &&Value| c["pid"].as_u64() == Some(u64::from(pid));
    let own = raw.iter().find(ours);
    let workspace = own.map(|c| &c["workspace"]["id"]);
    let mut shown: Vec<&Value> = raw
        .iter()
        .filter(|c| !ours(c) && workspace.is_none_or(|w| c["workspace"]["id"] == *w))
        .filter(|c| bounds(c).width > 0.0 && bounds(c).height > 0.0)
        .collect();
    shown.sort_by_key(|c| c["focusHistoryID"].as_u64().unwrap_or(u64::MAX));
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let windows = shown.into_iter().map(|c| OpenWindow {
        app: text(&c["class"]),
        title: text(&c["title"]),
        id: hex(c["address"].as_str().unwrap_or_default()),
        pid: c["pid"]
            .as_u64()
            .and_then(|p| p.try_into().ok())
            .unwrap_or_default(),
        bounds: bounds(c),
    });
    Some(Listing {
        windows: windows.collect(),
        own: own.map(bounds),
        titles_hidden: false,
    })
}

fn hex(text: &str) -> u64 {
    u64::from_str_radix(text.trim().trim_start_matches("0x"), 16).unwrap_or_default()
}

/// Runs a query tool, giving up on one that hangs.
fn output(program: &str, args: &[&str], until: Instant) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C.utf8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = pipe.read_to_end(&mut out);
        out
    });
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = reader.join().ok()?;
    ok.then(|| String::from_utf8_lossy(&out).into_owned())
}

fn x11() -> Option<Listing> {
    let until = Instant::now() + TIMEOUT * 5;
    let list = output("xprop", &["-root", "_NET_CLIENT_LIST_STACKING"], until)?;
    let (_, ids) = list.split_once('#')?;
    // The window manager lists them bottom to top.
    let ids: Vec<&str> = ids.split(',').map(str::trim).collect();
    let windows = ids.into_iter().rev().filter(|id| !id.is_empty());
    let windows = windows.take(MAX_WINDOWS).filter_map(|id| {
        let props = output("xprop", &["-id", id], until)?;
        let info = output("xwininfo", &["-id", id], until)?;
        x11_window(id, &props, &info)
    });
    Some(Listing {
        windows: windows.collect(),
        ..Default::default()
    })
}

fn x11_window(id: &str, props: &str, info: &str) -> Option<OpenWindow> {
    let prop = |key: &str| {
        let mut lines = props.lines().filter_map(|l| l.split_once(" = "));
        lines.find(|(k, _)| *k == key).map(|(_, v)| v)
    };
    let number = |key: &str| {
        let mut lines = info.lines().filter_map(|l| l.trim().split_once(':'));
        let found = lines.find(|(k, _)| *k == key)?;
        found.1.trim().parse::<f64>().ok()
    };
    let title = prop("_NET_WM_NAME(UTF8_STRING)").or_else(|| prop("WM_NAME(STRING)"));
    Some(OpenWindow {
        app: quoted(prop("WM_CLASS(STRING)")?).pop().unwrap_or_default(),
        title: title.map(quoted).unwrap_or_default().into_iter().next()?,
        id: hex(id),
        pid: prop("_NET_WM_PID(CARDINAL)")?.trim().parse().ok()?,
        bounds: Bounds {
            x: number("Absolute upper-left X")?,
            y: number("Absolute upper-left Y")?,
            width: number("Width")?,
            height: number("Height")?,
        },
    })
}

/// The quoted strings of an `xprop` value. It writes other bytes as octal escapes.
fn quoted(value: &str) -> Vec<String> {
    let (mut found, mut open) = (Vec::new(), None::<Vec<u8>>);
    let bytes = value.as_bytes();
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        i += 1;
        match (&mut open, b) {
            (None, b'"') => open = Some(Vec::new()),
            (None, _) => {}
            (Some(text), b'"') => {
                found.push(String::from_utf8_lossy(text).into_owned());
                open = None;
            }
            (Some(text), b'\\') => {
                let octal = bytes
                    .get(i..i + 3)
                    .and_then(|o| std::str::from_utf8(o).ok());
                if let Some(byte) = octal.and_then(|o| u8::from_str_radix(o, 8).ok()) {
                    text.push(byte);
                    i += 3;
                } else if let Some(&next) = bytes.get(i) {
                    text.push(if next == b'n' { b' ' } else { next });
                    i += 1;
                }
            }
            (Some(text), _) => text.push(b),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_tools_output_becomes_a_window() {
        let props = r#"_NET_WM_PID(CARDINAL) = 42
WM_CLASS(STRING) = "nav", "Navigator"
_NET_WM_NAME(UTF8_STRING) = "A \"b\" \342\200\224 c""#;
        let info = "  Absolute upper-left X:  -5\n  Absolute upper-left Y:  7\n  \
                    Width: 640\n  Height: 480\n";
        let got = x11_window("0x1f", props, info).unwrap();
        assert_eq!(
            (got.app.as_str(), got.title.as_str(), got.id, got.pid),
            ("Navigator", "A \"b\" — c", 31, 42)
        );
        assert_eq!((got.bounds.x, got.bounds.width), (-5.0, 640.0));
    }

    #[test]
    fn hyprland_lists_our_workspace_by_focus_without_us() {
        let client = |pid: u32, workspace: u32, focus: u32| {
            serde_json::json!({"pid": pid, "class": format!("app{pid}"), "address": "0x10",
                "at": [0, 0], "size": [10, 10], "workspace": {"id": workspace},
                "focusHistoryID": focus})
        };
        let all = serde_json::json!([
            client(1, 1, 2),
            client(7, 1, 1),
            client(2, 1, 0),
            client(3, 9, 0)
        ]);
        let got = clients(&all.to_string(), 7).unwrap();
        let apps: Vec<_> = got.windows.iter().map(|w| w.app.as_str()).collect();
        assert_eq!(apps, ["app2", "app1"]);
        assert_eq!(got.own.unwrap().width, 10.0);
    }
}
