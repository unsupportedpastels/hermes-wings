//! Dedicated and shared loopback embed server attachment for embedded surfaces.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::globals::LoopbackBinding;
use crate::upstream::GatewayPortalUpstream;
use wings_webview::WebViewHost;
use wings_webview::embed::{
    PortalEmbedConfig, PortalLoopbackServer, PortalUpstream, SharedLoopbackServer,
};

/// Starts or replaces a dedicated single-upstream loopback server (used by `bot_screen`
/// and isolated tests that rely on unscoped `/api/display/ws`).
pub(crate) fn ensure_loopback(
    host: &mut WebViewHost,
    cfg: &PortalEmbedConfig,
    upstream: Arc<GatewayPortalUpstream>,
    binding: &mut Option<LoopbackBinding>,
) -> Result<String, String> {
    let root = canonical_or_raw(&cfg.webapp_root);
    if matches_running(host, binding, &root, cfg.require_build_markers, &upstream)
        && let Some(origin) = host.embed_server().and_then(PortalLoopbackServer::origin)
    {
        return Ok(origin);
    }
    let next = LoopbackBinding::new(root, cfg.require_build_markers, &upstream);
    let started = PortalLoopbackServer::start_with_upstream(cfg, Some(Arc::clone(&upstream) as _));
    finish_attach(host, &upstream, binding, next, started)
}

/// Starts or joins a shared loopback embed server (with a per-window upstream scope)
/// when `has_webapp` is true, or clears the host's server and scope when false.
pub(crate) fn sync_loopback(
    has_webapp: bool,
    host: &mut WebViewHost,
    cfg: &PortalEmbedConfig,
    upstream: Arc<GatewayPortalUpstream>,
    peer_shared: Option<&SharedLoopbackServer>,
    binding: &mut Option<LoopbackBinding>,
) -> Result<Option<String>, String> {
    if !has_webapp {
        upstream.set_window_scope(None);
        host.clear_embed_server();
        *binding = None;
        return Ok(None);
    }
    let root = canonical_or_raw(&cfg.webapp_root);
    if matches_running(host, binding, &root, cfg.require_build_markers, &upstream)
        && let Some(origin) = host.embed_server().and_then(PortalLoopbackServer::origin)
    {
        return Ok(Some(origin));
    }
    let next = LoopbackBinding::new(root, cfg.require_build_markers, &upstream);
    let up_dyn: Arc<dyn PortalUpstream> = upstream.clone();
    let started = peer_shared
        .filter(|s| s.is_running())
        .map(|s| s.attach_scope(Arc::clone(&up_dyn)))
        .unwrap_or_else(|| PortalLoopbackServer::start_shared(cfg)?.attach_scope(up_dyn));
    finish_attach(host, &upstream, binding, next, started).map(Some)
}

fn matches_running(
    host: &WebViewHost,
    binding: &Option<LoopbackBinding>,
    root: &Path,
    require_build_markers: bool,
    upstream: &Arc<GatewayPortalUpstream>,
) -> bool {
    binding
        .as_ref()
        .is_some_and(|b| b.matches(root, require_build_markers, upstream))
        && host.embed_server().is_some_and(|s| s.origin().is_some())
}

fn finish_attach(
    host: &mut WebViewHost,
    upstream: &GatewayPortalUpstream,
    binding: &mut Option<LoopbackBinding>,
    next: LoopbackBinding,
    started: Result<PortalLoopbackServer, wings_webview::embed::EmbedError>,
) -> Result<String, String> {
    let resolved = started.map_err(|err| err.to_string()).and_then(|srv| {
        srv.origin()
            .ok_or_else(|| "loopback server reported no origin".to_owned())
            .map(|origin| (srv, origin))
    });
    match resolved {
        Ok((server, origin)) => {
            upstream.set_window_scope(server.scope_token());
            host.replace_embed_server(server);
            *binding = Some(next);
            Ok(origin)
        }
        Err(err) => {
            upstream.set_window_scope(None);
            host.clear_embed_server();
            *binding = None;
            Err(err)
        }
    }
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
