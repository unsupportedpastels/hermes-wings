//! Plugin WebSocket path normalization and loopback query formatting.

use wings_webview::embed::{UpstreamError, WsSocketKind, WsTicketTarget};

fn is_valid_plugin_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
        && !id.contains("..")
}

fn decode_once_utf8(raw: &str) -> Option<String> {
    if !raw.contains('%') {
        return Some(raw.to_owned());
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let nib = |c: u8| match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            };
            out.push((nib(*bytes.get(i + 1)?)? << 4) | nib(*bytes.get(i + 2)?)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Builds `/api/plugins/<plugin_id><suffix>` matching `apps/shared/src/plugin-ws-path.ts`.
///
/// Also accepts an already-prefixed `/api/plugins/<plugin_id>/...` path. Rejects
/// invalid plugin IDs, `..`/`.` segments, percent-encoded slashes/dots, double
/// encoding, backslashes, `#`, `@`, `://`, and control characters.
pub fn plugin_ws_path(plugin_id: &str, suffix: &str) -> Result<String, &'static str> {
    let pid = plugin_id.trim();
    if !is_valid_plugin_id(pid) {
        return Err("Invalid plugin id");
    }
    let ns_prefix = format!("/api/plugins/{pid}");
    let rel = suffix
        .strip_prefix(&ns_prefix)
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(suffix);
    if !rel.starts_with('/')
        || rel.len() > 2048
        || rel.contains(['#', '\\', '\0'])
        || rel.chars().any(char::is_control)
    {
        return Err("Invalid plugin socket path");
    }
    let (path_part, query_part) = rel
        .split_once('?')
        .map_or((rel, None), |(p, q)| (p, Some(q)));
    if path_part.contains('@') || path_part.contains("://") {
        return Err("Invalid plugin socket path");
    }
    for segment in path_part.split('/') {
        let decoded = decode_once_utf8(segment).ok_or("Invalid plugin socket path")?;
        if matches!(decoded.as_str(), "." | "..")
            || decoded.contains(['/', '\\', '%', '\0'])
            || decoded.chars().any(char::is_control)
        {
            return Err("Invalid plugin socket path");
        }
    }
    match query_part {
        Some(q) => Ok(format!("{ns_prefix}{path_part}?{q}")),
        None => Ok(format!("{ns_prefix}{path_part}")),
    }
}

fn percent_encode_query(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn is_reserved_plugin_query_key(key: &str) -> bool {
    let decoded = decode_once_utf8(key).unwrap_or_default();
    matches!(
        decoded.to_ascii_lowercase().as_str(),
        "path"
            | "plugin_id"
            | "profile"
            | "ticket"
            | "relay_ticket"
            | "native_dial"
            | "token"
            | "connection_id"
    )
}

fn is_valid_relay_connection_id(cid: &str) -> bool {
    !cid.eq_ignore_ascii_case("local") && is_valid_plugin_id(cid)
}

fn normalize_relay_suffix<'a>(
    cid: &str,
    pid: &str,
    raw_path: &'a str,
) -> Result<&'a str, UpstreamError> {
    let invalid = || UpstreamError::InvalidRequest("Invalid relay socket path".to_owned());
    let expected_pl = format!("/api/plugins/{pid}/");
    if let Some(rest) = raw_path.strip_prefix("/api/relay/") {
        let Some((path_cid, _)) = rest.split_once('/') else {
            return Err(invalid());
        };
        if path_cid != cid {
            return Err(UpstreamError::InvalidRequest(
                "Relay socket path connection_id mismatch".to_owned(),
            ));
        }
        let suffix = &raw_path["/api/relay/".len() + path_cid.len()..];
        if !suffix.starts_with(&expected_pl) {
            return Err(invalid());
        }
        return Ok(suffix);
    }
    if raw_path.starts_with("/api/plugins/") && !raw_path.starts_with(&expected_pl) {
        return Err(invalid());
    }
    Ok(raw_path)
}

/// Normalizes a `Plugin` or `Relay` ticket target's `path` to `/api/plugins/<id><path>`
/// or `/api/relay/<connection_id>/api/plugins/<id><path>`.
pub(crate) fn normalize_plugin_ticket_target(
    target: &WsTicketTarget,
) -> Result<(WsTicketTarget, Option<String>), UpstreamError> {
    let mut out = target.clone();
    if !matches!(target.socket, WsSocketKind::Plugin | WsSocketKind::Relay) {
        return Ok((out, None));
    }
    let Some(raw_path) = target
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        if target.socket == WsSocketKind::Relay
            && let Some(raw_pid) = target.plugin_id.as_deref()
        {
            let pid = raw_pid.trim();
            if !is_valid_plugin_id(pid) {
                return Err(UpstreamError::InvalidRequest(
                    "Invalid plugin id".to_owned(),
                ));
            }
            let cid = target.connection_id.trim();
            if !is_valid_relay_connection_id(cid) {
                return Err(UpstreamError::InvalidRequest(
                    "Invalid relay connection_id".to_owned(),
                ));
            }
            out.plugin_id = Some(pid.to_owned());
            out.connection_id = cid.to_owned();
            out.path = None;
        }
        return Ok((out, None));
    };
    let pid = target
        .plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| UpstreamError::InvalidRequest("Invalid plugin id".to_owned()))?;
    if !is_valid_plugin_id(pid) {
        return Err(UpstreamError::InvalidRequest(
            "Invalid plugin id".to_owned(),
        ));
    }
    let is_relay = target.socket == WsSocketKind::Relay;
    let cid = target.connection_id.trim();
    let suffix = if is_relay {
        if !is_valid_relay_connection_id(cid) {
            return Err(UpstreamError::InvalidRequest(
                "Invalid relay connection_id".to_owned(),
            ));
        }
        normalize_relay_suffix(cid, pid, raw_path)?
    } else {
        raw_path
    };
    let full =
        plugin_ws_path(pid, suffix).map_err(|msg| UpstreamError::InvalidRequest(msg.to_owned()))?;
    let (path_only, extra_query) = full.split_once('?').map_or((full.clone(), None), |(p, q)| {
        (p.to_owned(), Some(q.to_owned()))
    });
    if is_relay && (path_only.contains("//") || path_only.ends_with('/')) {
        return Err(UpstreamError::InvalidRequest(
            "Invalid relay socket path".to_owned(),
        ));
    }
    out.plugin_id = Some(pid.to_owned());
    out.path = Some(if is_relay {
        out.connection_id = cid.to_owned();
        format!("/api/relay/{cid}{path_only}")
    } else {
        path_only
    });
    Ok((out, extra_query))
}

/// Formats `/__wings_ws/{plugin,relay}?path=...&plugin_id=...&profile=...`
/// (plus `connection_id=...` for `Relay`) without embedding `ticket`.
pub(crate) fn plugin_ticket_ws_url(
    target: &WsTicketTarget,
    extra_query: Option<&str>,
) -> Option<String> {
    let base = match target.socket {
        WsSocketKind::Plugin => "/__wings_ws/plugin",
        WsSocketKind::Relay => "/__wings_ws/relay",
        _ => return None,
    };
    let mut params = Vec::new();
    if let Some(path) = target
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.push(format!("path={}", percent_encode_query(path)));
    }
    if let Some(pid) = target
        .plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.push(format!("plugin_id={}", percent_encode_query(pid)));
    }
    let profile = target.profile.trim();
    if !profile.is_empty() {
        params.push(format!("profile={}", percent_encode_query(profile)));
    }
    if target.socket == WsSocketKind::Relay {
        let cid = target.connection_id.trim();
        if !cid.is_empty() {
            params.push(format!("connection_id={}", percent_encode_query(cid)));
        }
    }
    if let Some(extra) = extra_query {
        for pair in extra.split('&').filter(|s| !s.is_empty()) {
            let key = pair.split_once('=').map_or(pair, |(k, _)| k);
            if !is_reserved_plugin_query_key(key) {
                params.push(pair.to_owned());
            }
        }
    }
    if params.is_empty() {
        Some(base.to_owned())
    } else {
        Some(format!("{base}?{}", params.join("&")))
    }
}

/// Strips internal loopback routing params (`path`, `plugin_id`) when `is_plugin` is `true`.
pub(crate) fn upstream_plugin_query(is_plugin: bool, query: Option<String>) -> Option<String> {
    if is_plugin {
        strip_plugin_routing_query(query.as_deref())
    } else {
        query
    }
}

/// Strips internal loopback routing params (`path`, `plugin_id`) before upstream dial.
pub(crate) fn strip_plugin_routing_query(query: Option<&str>) -> Option<String> {
    let query = query?;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|s| !s.is_empty())
        .filter(|pair| {
            let key = pair.split_once('=').map_or(*pair, |(k, _)| k);
            let decoded = decode_once_utf8(key).unwrap_or_else(|| key.to_owned());
            !decoded.eq_ignore_ascii_case("path") && !decoded.eq_ignore_ascii_case("plugin_id")
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("&"))
}

/// Compares a requested plugin WS path against the ticket's pinned path,
/// accepting a relative suffix pinned on the ticket once normalized with `plugin_id`.
pub(crate) fn plugin_path_matches(
    plugin_id: Option<&str>,
    expected_path: &str,
    actual_path: Option<&str>,
) -> bool {
    let actual = actual_path.map(str::trim);
    let expected = expected_path.trim();
    if actual == Some(expected) {
        return true;
    }
    if !expected.starts_with("/api/plugins/")
        && let Some(pid) = plugin_id
        && let Ok(full) = plugin_ws_path(pid, expected)
    {
        let path_only = full.split_once('?').map_or(full.as_str(), |(p, _)| p);
        return actual == Some(path_only);
    }
    false
}

/// Returns `true` when `actual_path` is a canonical, traversal-free
/// `/api/relay/<connection_id>/api/plugins/<plugin_id>/<suffix>` path for `target`.
pub(crate) fn relay_plugin_path_matches_scope(
    target: &WsTicketTarget,
    actual_path: Option<&str>,
) -> bool {
    let Some(actual) = actual_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(pid) = target
        .plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let cid = target.connection_id.trim();
    if !actual.starts_with(&format!("/api/relay/{cid}/api/plugins/{pid}/")) {
        return false;
    }
    let probe = WsTicketTarget {
        path: Some(actual.to_owned()),
        ..target.clone()
    };
    matches!(
        normalize_plugin_ticket_target(&probe),
        Ok((norm, None)) if norm.path.as_deref() == Some(actual)
    )
}

/// Compares a requested `Plugin` or `Relay` WS path against the ticket's pinned path.
pub(crate) fn ticket_path_matches(
    target: &WsTicketTarget,
    expected_path: &str,
    actual_path: Option<&str>,
) -> bool {
    if target.socket == WsSocketKind::Relay {
        let expected = expected_path.trim();
        if expected.starts_with("/api/relay/") {
            return actual_path.map(str::trim) == Some(expected);
        }
        let probe = WsTicketTarget {
            path: Some(expected_path.to_owned()),
            ..target.clone()
        };
        return normalize_plugin_ticket_target(&probe)
            .is_ok_and(|(norm, _)| norm.path.as_deref() == actual_path.map(str::trim));
    }
    plugin_path_matches(target.plugin_id.as_deref(), expected_path, actual_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_test_guards;

    fn relay_target(cid: &str, pid: Option<&str>, path: Option<&str>) -> WsTicketTarget {
        WsTicketTarget {
            socket: WsSocketKind::Relay,
            connection_id: cid.into(),
            profile: "atlas".into(),
            plugin_id: pid.map(str::to_owned),
            path: path.map(str::to_owned),
        }
    }

    #[test]
    fn relay_ticket_target_normalizes_and_formats_ws_url() {
        install_test_guards();
        let t = relay_target(
            "remote-1",
            Some("kanban"),
            Some("/api/relay/remote-1/api/plugins/kanban/ws?board=b&ticket=forged&connection_id=x"),
        );
        let (norm, extra) = normalize_plugin_ticket_target(&t).unwrap();
        assert_eq!(
            norm.path.as_deref(),
            Some("/api/relay/remote-1/api/plugins/kanban/ws")
        );
        let url = plugin_ticket_ws_url(&norm, extra.as_deref()).unwrap();
        assert_eq!(
            url,
            "/__wings_ws/relay?path=%2Fapi%2Frelay%2Fremote-1%2Fapi%2Fplugins%2Fkanban%2Fws&plugin_id=kanban&profile=atlas&connection_id=remote-1&board=b"
        );
        assert!(!url.contains("forged") && !url.contains("=x"));

        for raw in ["/ws", "/api/plugins/kanban/ws"] {
            let (n, _) = normalize_plugin_ticket_target(&relay_target(
                "remote-1",
                Some("kanban"),
                Some(raw),
            ))
            .unwrap();
            assert_eq!(
                n.path.as_deref(),
                Some("/api/relay/remote-1/api/plugins/kanban/ws")
            );
        }

        let rel = relay_target("remote-1", Some("kanban"), None);
        assert!(ticket_path_matches(
            &rel,
            "/ws",
            Some("/api/relay/remote-1/api/plugins/kanban/ws")
        ));
        assert!(!ticket_path_matches(
            &rel,
            "/ws",
            Some("/api/relay/remote-2/api/plugins/kanban/ws")
        ));

        for bad in [
            relay_target(
                "local",
                Some("kanban"),
                Some("/api/relay/local/api/plugins/kanban/ws"),
            ),
            relay_target(
                "remote-1",
                Some("kanban"),
                Some("/api/relay/remote-2/api/plugins/kanban/ws"),
            ),
            relay_target(
                "remote-1",
                Some("kanban"),
                Some("/api/relay/remote-1/api/plugins/other/ws"),
            ),
            relay_target("remote-1", Some("kanban"), Some("/api/relay/remote-1/evil")),
            relay_target("remote-1", Some("kanban"), Some("/api/plugins/other/ws")),
            relay_target(
                "remote-1",
                Some("kanban"),
                Some("/api/relay/remote-1/api/plugins/kanban/"),
            ),
            relay_target(
                "remote-1",
                Some("kanban"),
                Some("/api/relay/remote-1/api/plugins/kanban/a//b"),
            ),
            relay_target("remote-1", Some("kanban"), Some("/../../api/ws")),
            relay_target(
                "remote-1",
                None,
                Some("/api/relay/remote-1/api/plugins/kanban/ws"),
            ),
        ] {
            assert!(
                normalize_plugin_ticket_target(&bad).is_err(),
                "expected err for {bad:?}"
            );
        }

        let (no_path, extra) =
            normalize_plugin_ticket_target(&relay_target("remote-1", None, None)).unwrap();
        assert!(no_path.path.is_none() && extra.is_none());
    }

    #[test]
    fn bridge_ops_plugins_ws_wire3_fix_l1_l2_i1() {
        install_test_guards();
        // L1: Relay + plugin_id.is_some() validates cid and pid even when path is None/blank.
        for path in [None, Some("   ")] {
            for bad_cid in [
                "local", "LOCAL", "Local", "", "   ", "../x", "a/b", "a%2fb", "bad id",
            ] {
                assert!(
                    normalize_plugin_ticket_target(&relay_target(bad_cid, Some("kanban"), path))
                        .is_err(),
                    "expected err for cid={bad_cid:?} path={path:?}"
                );
            }
            for bad_pid in ["", "   ", "bad/id", "../x"] {
                assert!(
                    normalize_plugin_ticket_target(&relay_target("remote-1", Some(bad_pid), path))
                        .is_err(),
                    "expected err for pid={bad_pid:?} path={path:?}"
                );
            }
            let (norm, extra) =
                normalize_plugin_ticket_target(&relay_target(" remote-1 ", Some(" kanban "), path))
                    .unwrap();
            assert_eq!(norm.connection_id, "remote-1");
            assert_eq!(norm.plugin_id.as_deref(), Some("kanban"));
            assert!(norm.path.is_none() && extra.is_none());
        }

        // L2: ticket_path_matches exact-matches /api/relay/ without double-prefix fallback.
        let rel = relay_target("remote-1", Some("kanban"), None);
        let exp = "/api/relay/remote-1/api/plugins/kanban/ws";
        assert!(ticket_path_matches(&rel, exp, Some(exp)));
        assert!(ticket_path_matches(
            &rel,
            " /api/relay/remote-1/api/plugins/kanban/ws ",
            Some(exp)
        ));
        for bad in [
            None,
            Some("/api/plugins/kanban/api/relay/remote-1/api/plugins/kanban/ws"),
            Some("/api/relay/remote-1/api/plugins/kanban/ws/sub"),
            Some("/api/relay/remote-1/api/plugins/kanban/ws2"),
            Some("/api/relay/remote-2/api/plugins/kanban/ws"),
        ] {
            assert!(!ticket_path_matches(&rel, exp, bad), "bad={bad:?}");
        }

        // I1: relay_ticket is reserved (case-insensitive & percent-decoded) and stripped.
        for key in [
            "relay_ticket",
            "RELAY_TICKET",
            "relay%5fticket",
            "Relay%5FTicket",
        ] {
            assert!(is_reserved_plugin_query_key(key), "key={key}");
        }
        assert!(!is_reserved_plugin_query_key("board"));
        let url = plugin_ticket_ws_url(
            &rel,
            Some("board=b&relay_ticket=1&RELAY_TICKET=2&relay%5fticket=3"),
        )
        .unwrap();
        assert!(url.ends_with("&board=b"), "url={url}");
        assert!(!url.to_ascii_lowercase().contains("relay_ticket"));
    }
}
