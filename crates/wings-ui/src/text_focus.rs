//! Tracks focus handles owned by text-taking controls (`ComposerInput`,
//! `CodeEditor`, `SecretField`, terminal panes, embedded `NativeView`s) plus
//! the shared `KeyContext` token (`"TextInput"`) for custom editable surfaces.
//!
//! Weak handles are stored in an app global and pruned automatically once the
//! list grows, so destroyed controls never leak and no idle work runs. Checking
//! by handle works even before a newly created or hidden input has painted a
//! frame; checking `KeyContext` catches inline editable surfaces (such as
//! bare-div rename fields or pending steer placeholders) that rely on a div
//! rather than a dedicated entity constructor.

use gpui::{App, FocusHandle, Global, WeakFocusHandle, Window};

/// `KeyContext` entry marking any focused subtree as accepting text input.
pub const CONTEXT: &str = "TextInput";

const PRUNE_STRIDE: usize = 64;

#[derive(Default)]
struct TextFocusRegistry {
    handles: Vec<WeakFocusHandle>,
    inserts_since_prune: usize,
}

impl Global for TextFocusRegistry {}

/// Marks `handle` as belonging to a text-taking control and returns it.
pub fn mark(handle: FocusHandle, cx: &mut App) -> FocusHandle {
    let weak = handle.downgrade();
    let reg = cx.default_global::<TextFocusRegistry>();
    reg.inserts_since_prune += 1;
    if reg.inserts_since_prune >= PRUNE_STRIDE {
        reg.handles.retain(|h| h.upgrade().is_some());
        reg.inserts_since_prune = 0;
    }
    if !reg.handles.contains(&weak) {
        reg.handles.push(weak);
    }
    handle
}

/// Returns `true` when `window`'s current focus sits on a registered
/// text-taking control or inside a [`CONTEXT`] key-context subtree.
pub fn is_focused(window: &Window, cx: &App) -> bool {
    if let Some(focused) = window.focused(cx)
        && let Some(reg) = cx.try_global::<TextFocusRegistry>()
        && reg.handles.iter().any(|h| *h == focused)
    {
        return true;
    }
    window
        .context_stack()
        .iter()
        .any(|ctx| ctx.contains(CONTEXT))
}
