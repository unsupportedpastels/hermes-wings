//! The live view of an artifact, in the workspace's one preview slot.

use std::sync::Arc;

use gpui::Window;
use wings_transcript::artifact::ArtifactKind;
use wings_ui::Theme;
use wings_webview::guards::backend_available;
use wings_webview::{ArtifactDoc, build_artifact_shell_html};

use super::spec::{capture_target, resolve_inline_theme};
use super::{ActiveInline, ActiveKind, Ws, WsCx};
use super::{configure_native_view_if_needed, ensure_event_poll, ensure_test_webview_guard};
use crate::secondary_fallback::resolve_theme_with_skin;

const KEY: &str = "artifact";

/// A document that can run: HTML or a drawing.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LiveArtifact {
    pub(crate) kind: ArtifactKind,
    pub(crate) title: String,
    pub(crate) content: Arc<str>,
}

pub(crate) fn can_show(kind: ArtifactKind) -> bool {
    kind != ArtifactKind::Code && backend_available()
}

pub(crate) fn is_shown(ws: &Ws) -> bool {
    let active = ws.inline_preview.active.as_ref();
    active.is_some_and(|a| matches!(a.kind, ActiveKind::Artifact(_)))
}

/// `live` is the page in the slot already.
pub(crate) fn is_showing(ws: &Ws, live: &LiveArtifact) -> bool {
    let active = ws.inline_preview.active.as_ref();
    active.is_some_and(|a| matches!(&a.kind, ActiveKind::Artifact(now) if now == live))
}

/// The page in the slot, as its web view was given it.
#[cfg(test)]
pub(crate) fn mounted_html(ws: &Ws) -> Option<String> {
    let st = &ws.inline_preview;
    let ActiveKind::Artifact(live) = &st.active.as_ref()?.kind else {
        return None;
    };
    let theme = resolve_theme_with_skin(ws.theme, &ws.skin);
    st.host.is_mounted().then(|| shell(live, theme))
}

/// Shows `live`, in place of what the slot held. Without a web view the caller shows the source.
pub(crate) fn mount(ws: &mut Ws, live: LiveArtifact, window: &mut Window, cx: &mut WsCx<'_>) {
    if !can_show(live.kind) {
        return;
    }
    ensure_test_webview_guard();
    if !is_shown(ws) {
        ws.inline_preview.evict();
    }
    let fence = capture_target(ws, cx).fence;
    ws.inline_preview.last_fence = Some(fence.clone());
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let shell = shell(&live, resolved);
    let host = &mut ws.inline_preview.host;
    if host
        .mount_artifact(KEY, &shell, fence.scope.clone(), window, cx)
        .is_err()
    {
        ws.inline_preview.evict();
        cx.notify();
        return;
    }
    let st = &mut ws.inline_preview;
    st.active = Some(ActiveInline {
        key: KEY.to_owned(),
        title: live.title.clone(),
        source_url: None,
        width_px: 0.0,
        height_px: 0.0,
        scope: fence.scope,
        view_id: fence.view_id,
        kind: ActiveKind::Artifact(live),
    });
    st.last_embed_dark = Some(resolved.is_dark());
    configure_native_view_if_needed(ws, resolved, cx);
    ensure_event_poll(ws, cx);
    cx.notify();
}

fn shell(live: &LiveArtifact, theme: Theme) -> String {
    let background = resolve_inline_theme(theme).card;
    let doc = match live.kind {
        ArtifactKind::Svg => ArtifactDoc::Svg {
            source: &live.content,
            background: &background,
            dark: theme.is_dark(),
        },
        _ => ArtifactDoc::Html(&live.content),
    };
    build_artifact_shell_html(doc, &live.title)
}

/// A drawing sits on the theme's canvas, so it is drawn again when the theme changes. A page keeps
/// running.
pub(super) fn follow_theme(
    ws: &mut Ws,
    resolved: Theme,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    let Some(ActiveKind::Artifact(live)) = ws.inline_preview.active.as_ref().map(|a| &a.kind)
    else {
        return false;
    };
    let dark = Some(resolved.is_dark());
    if live.kind == ArtifactKind::Svg && ws.inline_preview.last_embed_dark != dark {
        let live = live.clone();
        mount(ws, live, window, cx);
    }
    true
}
