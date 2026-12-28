//! Embed loading, deferred `::preview` document fetching, and widget mounting
//! split out of `inline_preview_glue.rs` to stay well under the file-size cap.

use std::sync::Arc;

use gpui::Window;
use wings_i18n::generated::strings;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::url_embeds::{EmbedDescriptor, EmbedProvider, embed_host_label};
use wings_shell::model::ToastTone;
use wings_ui::Theme;
use wings_webview::guards::{backend_available, real_web_view_denied};
#[cfg(test)]
use wings_webview::host::{BuiltWebView, WebViewError};
use wings_webview::inline_preview_shell::{
    INLINE_PREVIEW_DEFAULT_HEIGHT, INLINE_PREVIEW_MAX_FRAME_WIDTH, clamp_frame_height,
};
#[cfg(test)]
use wings_webview::{BrowserHost, InlinePreviewError, WebViewConfig, WebViewInitOptions};
use wings_webview::{InlinePreviewTheme, InlineWidgetMount};

use super::spec::{
    ScopeFence, build_embed_frame_spec, capture_target, embed_initial_size, is_group_preview_key,
    is_preview_streaming, make_cache_key, resolve_inline_theme,
};
use super::{
    ActiveInline, ActiveKind, PendingPhase, PendingPreview, Ws, WsCx,
    configure_native_view_if_needed, ensure_event_poll, ensure_test_webview_guard,
};
use crate::inline_preview_fetch::{
    PreviewDocKey, PreviewFetchError, fetch_preview_doc, resolve_preview_path,
};
use crate::secondary_fallback::resolve_theme_with_skin;
use crate::workspace::ConnectionMode;

pub(super) type PreviewFetcher = Box<
    dyn FnOnce(
            Option<&str>,
            &str,
            Option<&str>,
            Option<&str>,
        ) -> Result<Arc<str>, PreviewFetchError>
        + Send,
>;

struct EmbedMountMeta {
    descriptor: EmbedDescriptor,
    fence: ScopeFence,
    width_px: f32,
    height_px: u32,
    dark: bool,
    resolved: Theme,
}

pub(super) fn load_embed(
    ws: &mut Ws,
    descriptor: EmbedDescriptor,
    can_mount: bool,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    if !can_mount {
        return;
    }
    ensure_test_webview_guard();
    ws.sync_inline_preview_scope(cx);
    let target = capture_target(ws, cx);
    ws.inline_preview.last_fence = Some(target.fence.clone());
    ws.inline_preview.pending = None;
    ws.inline_preview.fetch_seq = ws.inline_preview.fetch_seq.wrapping_add(1);
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let dark = resolved.is_dark();
    let yt_origin = if descriptor.provider == EmbedProvider::YouTube {
        ws.inline_preview.ensure_youtube_origin()
    } else {
        ws.inline_preview.stop_youtube_loopback();
        None
    };
    let spec = build_embed_frame_spec(&descriptor, dark, yt_origin.as_deref());
    let (width_px, height_px) = embed_initial_size(&descriptor);
    let ok = ws
        .inline_preview
        .host
        .mount_embed(
            descriptor.id.clone(),
            &spec,
            Some(height_px),
            target.fence.scope.clone(),
            window,
            cx,
        )
        .is_ok();
    let meta = EmbedMountMeta {
        descriptor,
        fence: target.fence,
        width_px,
        height_px,
        dark,
        resolved,
    };
    finish_embed_mount(ws, ok, meta, cx);
}

#[cfg(test)]
pub(super) fn load_embed_with<F>(
    ws: &mut Ws,
    descriptor: EmbedDescriptor,
    youtube_origin: Option<&str>,
    create: F,
    cx: &mut WsCx<'_>,
) -> Result<(), InlinePreviewError>
where
    F: FnOnce(
        &WebViewConfig,
        &WebViewInitOptions,
        BrowserHost,
    ) -> Result<BuiltWebView, WebViewError>,
{
    ws.sync_inline_preview_scope(cx);
    let target = capture_target(ws, cx);
    ws.inline_preview.last_fence = Some(target.fence.clone());
    ws.inline_preview.pending = None;
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let dark = resolved.is_dark();
    let spec = build_embed_frame_spec(&descriptor, dark, youtube_origin);
    let (width_px, height_px) = embed_initial_size(&descriptor);
    let res = ws.inline_preview.host.mount_embed_with(
        descriptor.id.clone(),
        &spec,
        Some(height_px),
        target.fence.scope.clone(),
        create,
    );
    let meta = EmbedMountMeta {
        descriptor,
        fence: target.fence,
        width_px,
        height_px,
        dark,
        resolved,
    };
    finish_embed_mount(ws, res.is_ok(), meta, cx);
    res
}

fn finish_embed_mount(ws: &mut Ws, ok: bool, meta: EmbedMountMeta, cx: &mut WsCx<'_>) {
    if !ok {
        ws.inline_preview.evict();
        ws.push_toast(
            strings::PREVIEW_WEB_FAILED_TO_LOAD,
            None,
            ToastTone::Warning,
        );
        cx.notify();
        return;
    }
    let EmbedMountMeta {
        descriptor,
        fence,
        width_px,
        height_px,
        dark,
        resolved,
    } = meta;
    let title = format!(
        "{} · {}",
        descriptor.provider.label(),
        embed_host_label(&descriptor)
    );
    ws.inline_preview.active = Some(ActiveInline {
        key: descriptor.id.clone(),
        title,
        source_url: Some(descriptor.source_url.clone()),
        width_px,
        height_px: height_px as f32,
        scope: fence.scope,
        view_id: fence.view_id,
        kind: ActiveKind::Embed(descriptor),
    });
    ws.inline_preview.native_view_configured = false;
    ws.inline_preview.last_bg_theme = None;
    ws.inline_preview.last_widget_theme = None;
    ws.inline_preview.last_embed_dark = Some(dark);
    configure_native_view_if_needed(ws, resolved, cx);
    ensure_event_poll(ws, cx);
    cx.notify();
}

pub(super) fn activate_preview(
    ws: &mut Ws,
    key: String,
    file: String,
    initial_height: Option<u32>,
    can_mount: bool,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    if !can_mount {
        return;
    }
    ws.sync_inline_preview_scope(cx);
    if ws.group_chats.active_room.is_some() || is_group_preview_key(&key) {
        return;
    }
    let target = capture_target(ws, cx);
    ws.inline_preview.last_fence = Some(target.fence.clone());
    ws.inline_preview.evict();
    ws.inline_preview.pending = Some(PendingPreview {
        key: key.clone(),
        file,
        initial_height,
        fence: target.fence,
        cwd: target.cwd,
        phase: PendingPhase::WaitingForStream,
    });
    if !is_preview_streaming(&ws.workspace.transcript, &key) {
        begin_live_preview_fetch(ws, Some(window), cx);
    } else {
        cx.notify();
    }
}

pub(super) fn begin_live_preview_fetch(
    ws: &mut Ws,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) {
    let Some(pending) = ws.inline_preview.pending.as_ref() else {
        return;
    };
    if ws.group_chats.active_room.is_some() || is_group_preview_key(&pending.key) {
        ws.inline_preview.evict();
        cx.notify();
        return;
    }
    let Some(resolved_path) = resolve_preview_path(pending.cwd.as_deref(), &pending.file) else {
        fail_preview(ws, PreviewFetchError::NotAllowed, cx);
        return;
    };
    let cache_key = make_cache_key(&pending.fence, &pending.key, &resolved_path);
    if let Some(doc_html) = ws.inline_preview.cache.get(&cache_key) {
        if let Some(taken) = ws.inline_preview.pending.take() {
            mount_fetched_widget(ws, taken, doc_html, window, cx);
        }
        return;
    }
    if real_web_view_denied() || os_keychain_denied() {
        fail_preview(ws, PreviewFetchError::Denied, cx);
        return;
    }
    let proxy = (ws.connection_mode == ConnectionMode::Connected)
        .then(|| ws.secondary.upstream().http_client())
        .flatten();
    let Some(proxy) = proxy else {
        fail_preview(ws, PreviewFetchError::Unavailable, cx);
        return;
    };
    let fetcher: PreviewFetcher = Box::new(move |cwd, file, profile, session_id| {
        fetch_preview_doc(&proxy, cwd, file, profile, session_id)
    });
    spawn_preview_fetch_with(ws, cache_key, fetcher, window, cx);
}

pub(super) fn spawn_preview_fetch_with(
    ws: &mut Ws,
    cache_key: PreviewDocKey,
    fetcher: PreviewFetcher,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) {
    let seq = ws.inline_preview.fetch_seq.wrapping_add(1);
    ws.inline_preview.fetch_seq = seq;
    let Some(pending) = ws.inline_preview.pending.as_ref() else {
        return;
    };
    let (cwd, file) = (pending.cwd.clone(), pending.file.clone());
    let profile = pending.fence.scope.profile.clone();
    let session_id = pending.fence.scope.session_id.clone();
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("wings-inline-preview-fetch".to_owned())
        .spawn(move || {
            let res = fetcher(cwd.as_deref(), &file, Some(&profile), session_id.as_deref());
            let _ = tx.send_blocking(res);
        });
    if spawned.is_err() {
        fail_preview(ws, PreviewFetchError::Unavailable, cx);
        return;
    }
    let task = if let Some(win) = window {
        cx.spawn_in(win, async move |weak, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or(Err(PreviewFetchError::Unavailable));
            let _ = weak.update_in(cx, |ws, win, cx| {
                finish_preview_fetch(ws, seq, cache_key, res, Some(win), cx);
            });
        })
    } else {
        cx.spawn(async move |weak, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or(Err(PreviewFetchError::Unavailable));
            let _ = weak.update(cx, |ws, cx| {
                finish_preview_fetch(ws, seq, cache_key, res, None, cx);
            });
        })
    };
    if let Some(pending) = ws.inline_preview.pending.as_mut() {
        pending.phase = PendingPhase::Fetching { seq, _task: task };
    }
    cx.notify();
}

pub(super) fn finish_preview_fetch(
    ws: &mut Ws,
    seq: u64,
    cache_key: PreviewDocKey,
    res: Result<Arc<str>, PreviewFetchError>,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) {
    let matches_seq = ws
        .inline_preview
        .pending
        .as_ref()
        .is_some_and(|p| matches!(p.phase, PendingPhase::Fetching { seq: s, .. } if s == seq));
    if !matches_seq {
        return;
    }
    let current = capture_target(ws, cx);
    let Some(pending) = ws.inline_preview.pending.take() else {
        return;
    };
    if pending.fence != current.fence {
        cx.notify();
        return;
    }
    match res {
        Ok(doc_html) => {
            ws.inline_preview.last_fence = Some(pending.fence.clone());
            ws.inline_preview
                .cache
                .insert(cache_key, Arc::clone(&doc_html));
            mount_fetched_widget(ws, pending, doc_html, window, cx);
        }
        Err(err) => fail_preview(ws, err, cx),
    }
}

fn mount_fetched_widget(
    ws: &mut Ws,
    pending: PendingPreview,
    doc_html: Arc<str>,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) {
    let Some(win) = window else {
        ws.inline_preview.pending = Some(PendingPreview {
            phase: PendingPhase::WaitingForStream,
            ..pending
        });
        cx.notify();
        return;
    };
    if !backend_available() {
        fail_preview(ws, PreviewFetchError::Unavailable, cx);
        return;
    }
    ensure_test_webview_guard();
    ws.inline_preview.stop_youtube_loopback();
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let widget_theme = resolve_inline_theme(resolved);
    let req = InlineWidgetMount {
        key: &pending.key,
        doc_html: &doc_html,
        theme: &widget_theme,
        initial_height: pending.initial_height.map(clamp_frame_height),
        scope: pending.fence.scope.clone(),
    };
    let ok = ws.inline_preview.host.mount_widget(req, win, cx).is_ok();
    finish_widget_mount(ws, ok, pending, (doc_html, resolved, widget_theme), cx);
}

#[cfg(test)]
pub(super) fn mount_widget_with<F>(
    ws: &mut Ws,
    key: &str,
    file: &str,
    doc_html: &str,
    initial_height: Option<u32>,
    create: F,
    cx: &mut WsCx<'_>,
) -> Result<(), InlinePreviewError>
where
    F: FnOnce(
        &WebViewConfig,
        &WebViewInitOptions,
        BrowserHost,
    ) -> Result<BuiltWebView, WebViewError>,
{
    ws.sync_inline_preview_scope(cx);
    let target = capture_target(ws, cx);
    ws.inline_preview.last_fence = Some(target.fence.clone());
    ws.inline_preview.pending = None;
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let widget_theme = resolve_inline_theme(resolved);
    let pending = PendingPreview {
        key: key.to_owned(),
        file: file.to_owned(),
        initial_height,
        fence: target.fence.clone(),
        cwd: target.cwd,
        phase: PendingPhase::WaitingForStream,
    };
    let req = InlineWidgetMount {
        key,
        doc_html,
        theme: &widget_theme,
        initial_height: initial_height.map(clamp_frame_height),
        scope: target.fence.scope,
    };
    let res = ws.inline_preview.host.mount_widget_with(req, create);
    let doc = Arc::<str>::from(doc_html);
    finish_widget_mount(ws, res.is_ok(), pending, (doc, resolved, widget_theme), cx);
    res
}

fn finish_widget_mount(
    ws: &mut Ws,
    ok: bool,
    pending: PendingPreview,
    payload: (Arc<str>, Theme, InlinePreviewTheme),
    cx: &mut WsCx<'_>,
) {
    if !ok {
        fail_preview(ws, PreviewFetchError::Unavailable, cx);
        return;
    }
    let (doc_html, resolved, widget_theme) = payload;
    let height = ws
        .inline_preview
        .host
        .active_height()
        .or(pending.initial_height.map(clamp_frame_height))
        .unwrap_or(INLINE_PREVIEW_DEFAULT_HEIGHT);
    ws.inline_preview.active = Some(ActiveInline {
        key: pending.key,
        title: pending.file,
        source_url: None,
        width_px: INLINE_PREVIEW_MAX_FRAME_WIDTH as f32,
        height_px: height as f32,
        scope: pending.fence.scope,
        view_id: pending.fence.view_id,
        kind: ActiveKind::Widget { doc_html },
    });
    ws.inline_preview.native_view_configured = false;
    ws.inline_preview.last_bg_theme = None;
    ws.inline_preview.last_widget_theme = Some(widget_theme);
    ws.inline_preview.last_embed_dark = None;
    configure_native_view_if_needed(ws, resolved, cx);
    ensure_event_poll(ws, cx);
    cx.notify();
}

fn fail_preview(ws: &mut Ws, err: PreviewFetchError, cx: &mut WsCx<'_>) {
    ws.inline_preview.evict();
    let msg = match err {
        PreviewFetchError::InvalidDocument => strings::PREVIEW_WEB_FAILED_TO_LOAD,
        PreviewFetchError::NotAllowed
        | PreviewFetchError::Denied
        | PreviewFetchError::Unavailable => strings::PREVIEW_UNAVAILABLE,
    };
    ws.push_toast(msg, None, ToastTone::Warning);
    cx.notify();
}
