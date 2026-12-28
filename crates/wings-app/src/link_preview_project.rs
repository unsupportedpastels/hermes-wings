//! Owner resolution, typed network fetch mapping, and transcript projection helpers
//! for [`super::link_preview_glue`].

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use gpui::App;
use wings_protocol::api::Connection;
use wings_protocol::link_previews::{LinkPreviewClient, LinkPreviewError};
use wings_transcript::model::{LinkHoverState, TranscriptState};
use wings_transcript::{LinkKey, LinkKind, format_short_relative_time as rel_time};

use crate::globals::ProtocolClientGlobal;
use crate::link_preview_store::{FetchOutcome, PreviewData, PreviewOwner};
use crate::live_bridge::os_denied;
use crate::live_rest::{parse_linear_ref, parse_pr_ref};
use crate::upstream::connection_store::now_epoch_ms;
use crate::workspace::{ConnectionMode, WingsWorkspace};

pub(super) const MAX_TRANSCRIPT_CACHE: usize = 256;

pub(super) fn norm_conn_id(raw: &str) -> &str {
    match raw.trim() {
        "" => "local",
        other => other,
    }
}

pub(super) fn round_px(v: f32) -> i32 {
    if v.is_finite() {
        v.round().clamp(-1_000_000.0, 1_000_000.0) as i32
    } else {
        0
    }
}

pub(super) fn hash_tuple<T: Hash>(value: T) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

pub(super) fn parse_link_ref(kind: LinkKind, raw: &str) -> Option<(String, String)> {
    match kind {
        LinkKind::GitHubPr => parse_pr_ref(raw).map(|r| (r.key(), raw.trim().to_owned())),
        LinkKind::LinearIssue => parse_linear_ref(raw).map(|r| (r.key(), raw.trim().to_owned())),
    }
}

#[cfg(test)]
fn loopback_only(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")
}

pub(super) fn resolve_surface_owner(
    ws: &WingsWorkspace,
    is_group: bool,
    cx: &App,
) -> Option<(PreviewOwner, Connection)> {
    if ws.connection_mode != ConnectionMode::Connected {
        return None;
    }
    let denied = os_denied();
    #[cfg(test)]
    let allow_test = super::has_test_client(cx);
    #[cfg(not(test))]
    let allow_test = false;
    if denied && !allow_test {
        return None;
    }
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    if is_group {
        let active = ws.group_chats.active_room.as_ref()?;
        if norm_conn_id(&active.connection_id) != norm_conn_id(&ws.workspace.connection_id) {
            return None;
        }
        let conn = client.rest_account_for_profile(&active.profile)?;
        #[cfg(test)]
        if denied && !loopback_only(&conn.url) {
            return None;
        }
        let owner = PreviewOwner::from_connection(&active.connection_id, &conn);
        return Some((owner, conn));
    }
    let view_id = ws.live.last_timeline_rev.map(|(v, _, _)| v);
    let conn = client.rest_account_for_view(view_id)?;
    #[cfg(test)]
    if denied && !loopback_only(&conn.url) {
        return None;
    }
    let owner = PreviewOwner::from_connection(&ws.workspace.connection_id, &conn);
    Some((owner, conn))
}

pub(super) fn resolve_connection_for_owner(owner: &PreviewOwner, cx: &App) -> Option<Connection> {
    let denied = os_denied();
    #[cfg(test)]
    let allow_test = super::has_test_client(cx);
    #[cfg(not(test))]
    let allow_test = false;
    if denied && !allow_test {
        return None;
    }
    #[cfg(test)]
    if denied && !loopback_only(&owner.gateway.gateway_url) {
        return None;
    }
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    if let Some(conn) = client.rest_account_for_profile(&owner.profile)
        && PreviewOwner::from_connection(&owner.connection_id, &conn) == *owner
    {
        return Some(conn);
    }
    for tab in &client.tabs {
        if let Some(conn) = client.rest_account_for_view(Some(tab.view_id))
            && PreviewOwner::from_connection(&owner.connection_id, &conn) == *owner
        {
            return Some(conn);
        }
    }
    None
}

pub(super) async fn fetch_one(
    client: &LinkPreviewClient,
    conn: &Connection,
    link: LinkKey,
    url: &str,
    bypass_cache: bool,
) -> FetchOutcome {
    let raw = match link.kind {
        LinkKind::GitHubPr => {
            let Some(pr) = parse_pr_ref(url).or_else(|| parse_pr_ref(&link.canonical)) else {
                return FetchOutcome::DefinitiveError {
                    confirms_route: false,
                };
            };
            let res = if bypass_cache {
                client.fetch_github_pr_fresh(conn, &pr).await
            } else {
                client.fetch_github_pr(conn, &pr).await
            };
            res.map(PreviewData::GitHubPr)
        }
        LinkKind::LinearIssue => {
            let Some(issue) = parse_linear_ref(url).or_else(|| parse_linear_ref(&link.canonical))
            else {
                return FetchOutcome::DefinitiveError {
                    confirms_route: false,
                };
            };
            let res = if bypass_cache {
                client.fetch_linear_issue_fresh(conn, &issue).await
            } else {
                client.fetch_linear_issue(conn, &issue).await
            };
            res.map(PreviewData::LinearIssue)
        }
    };
    match raw {
        Ok(data) => FetchOutcome::Ready(Box::new(data)),
        Err(LinkPreviewError::Unsupported) => FetchOutcome::Unsupported,
        Err(LinkPreviewError::Cancelled) => FetchOutcome::Cancelled,
        Err(e) if e.is_retryable() => FetchOutcome::RetryableError,
        Err(e) => FetchOutcome::DefinitiveError {
            confirms_route: matches!(e, LinkPreviewError::BadRequest | LinkPreviewError::NotFound),
        },
    }
}

fn fmt_rel(s: String) -> String {
    rel_time(&s, (now_epoch_ms() / 1_000) as i64).unwrap_or(s)
}

fn put_preview<V: Clone + PartialEq>(
    map: &mut HashMap<String, V>,
    canonical: &str,
    url: Option<&str>,
    val: &V,
) -> bool {
    let mut changed = false;
    if map.len() >= MAX_TRANSCRIPT_CACHE && !map.contains_key(canonical) {
        map.clear();
    }
    if map.get(canonical) != Some(val) {
        map.insert(canonical.to_owned(), val.clone());
        changed = true;
    }
    if let Some(u) = url
        && u != canonical
        && map.get(u) != Some(val)
    {
        map.insert(u.to_owned(), val.clone());
    }
    changed
}

fn drop_preview<V>(
    map: &mut HashMap<String, V>,
    canonical: &str,
    url: Option<&str>,
    key_of: fn(&str) -> Option<String>,
) -> bool {
    let keys: HashSet<String> = map
        .keys()
        .filter(|k| {
            k.as_str() == canonical
                || url == Some(k.as_str())
                || key_of(k).as_deref() == Some(canonical)
        })
        .cloned()
        .collect();
    let mut removed = false;
    for k in keys {
        removed |= map.remove(&k).is_some();
    }
    removed
}

fn pr_key(raw: &str) -> Option<String> {
    parse_pr_ref(raw).map(|r| r.key())
}

fn linear_key(raw: &str) -> Option<String> {
    parse_linear_ref(raw).map(|r| r.key())
}

pub(super) fn insert_projected_preview(
    tr: &mut TranscriptState,
    link: &LinkKey,
    url: Option<&str>,
    data: &PreviewData,
) -> bool {
    match data {
        PreviewData::GitHubPr(raw) => {
            let mut p = raw.clone();
            p.updated_at = fmt_rel(p.updated_at);
            let mut changed = put_preview(&mut tr.pr_previews, &link.canonical, url, &p);
            if let LinkHoverState::GitHubPr(a, slot) = &mut tr.active_hover
                && pr_key(a).as_deref() == Some(link.canonical.as_str())
                && slot.as_ref() != Some(&p)
            {
                *slot = Some(p);
                changed = true;
            }
            changed
        }
        PreviewData::LinearIssue(raw) => {
            let mut i = raw.clone();
            i.updated_at = fmt_rel(i.updated_at);
            let mut changed = put_preview(&mut tr.linear_previews, &link.canonical, url, &i);
            if let LinkHoverState::LinearIssue(a, slot) = &mut tr.active_hover
                && linear_key(a).as_deref() == Some(link.canonical.as_str())
                && slot.as_ref() != Some(&i)
            {
                *slot = Some(i);
                changed = true;
            }
            changed
        }
    }
}

pub(super) fn remove_projected_preview(
    tr: &mut TranscriptState,
    link: &LinkKey,
    url: Option<&str>,
) -> bool {
    match link.kind {
        LinkKind::GitHubPr => {
            let mut removed = drop_preview(&mut tr.pr_previews, &link.canonical, url, pr_key);
            if let LinkHoverState::GitHubPr(a, slot) = &mut tr.active_hover
                && pr_key(a).as_deref() == Some(link.canonical.as_str())
            {
                removed |= slot.take().is_some();
            }
            removed
        }
        LinkKind::LinearIssue => {
            let mut removed =
                drop_preview(&mut tr.linear_previews, &link.canonical, url, linear_key);
            if let LinkHoverState::LinearIssue(a, slot) = &mut tr.active_hover
                && linear_key(a).as_deref() == Some(link.canonical.as_str())
            {
                removed |= slot.take().is_some();
            }
            removed
        }
    }
}

pub(super) fn matches_hover(hover: &LinkHoverState, link: &LinkKey) -> bool {
    match (hover, link.kind) {
        (LinkHoverState::GitHubPr(a, _), LinkKind::GitHubPr) => {
            pr_key(a).as_deref() == Some(link.canonical.as_str())
        }
        (LinkHoverState::LinearIssue(a, _), LinkKind::LinearIssue) => {
            linear_key(a).as_deref() == Some(link.canonical.as_str())
        }
        _ => false,
    }
}
