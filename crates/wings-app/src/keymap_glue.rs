//! Loads the user's shortcuts, keeps GPUI bindings, menus and labels in step with them,
//! and tracks whether the keyboard settings page is recording a new shortcut.

use gpui::{Action, App, BorrowAppContext, EntityId, Global, KeyBinding};
use wings_shell::model::NavDestination;

use crate::bootstrap as boot;
use crate::keymap::{KEYBINDS_PREF, Keymap, binding_source};
use crate::keymap_hooks::{AWAITING, HOOKS, Hook};
use crate::prefs::prefs_aux::prefs_shared;

/// Desktop's redesigned shell has no command center, so this chord does nothing there either.
const NOT_OFFERED: &[&str] = &["nav.commandCenter"];

/// Key context applied around mounted embedded secondary-page `NativeView`s.
pub(crate) const NATIVE_PAGE_CONTEXT: &str = "NativePage";
/// Key context applied around the mounted Browser panel `NativeView`.
pub(crate) const BROWSER_PANE_CONTEXT: &str = "BrowserPane";

gpui::actions!(wings_native_keys, [ForwardNativeKey, OpenInBrowser]);

/// Chat-panel shortcuts that run while `chat_clear(ws)` holds (e.g. inside the docked Browser
/// panel, where `active_nav.is_native()` is true) and stay unreserved on embedded secondary pages.
const CHAT_PANEL_SHORTCUTS: &[&str] = &[
    "view.reopenTab",
    "view.toggleStatusbar",
    "view.toggleTabStrip",
    "view.toggleHud",
    "view.toggleReview",
    "view.showFiles",
    "view.showBrowser",
    "view.showTerminal",
    "view.flipPanes",
    "layout.editMode",
    "appearance.toggleMode",
];

/// Mounts the docked Browser panel's `NativeView` with global reservations plus `OpenInBrowser`.
pub(crate) fn mount_browser_pane_native_view(
    nv: &gpui::NativeView,
    theme: wings_ui::Theme,
    cx: &mut App,
) {
    // This is the only hosted page that reserves chat-panel shortcuts.
    prepare_hud(cx);
    crate::secondary::mount_native_view(nv, theme, cx);
    nv.reserve_action::<OpenInBrowser>();
}

#[derive(Default)]
struct KeymapGlobal {
    map: Keymap,
    #[cfg(test)]
    test_hooks: std::collections::HashMap<&'static str, Hook>,
    /// Workspace whose settings page is recording a shortcut.
    recorder: Option<EntityId>,
    installed: bool,
    x11_hud: Option<bool>,
}

impl Global for KeymapGlobal {}

fn state(cx: &App) -> Option<&KeymapGlobal> {
    cx.try_global::<KeymapGlobal>()
}

/// Reads the shortcuts in effect.
pub(crate) fn with_keymap<R>(cx: &App, f: impl FnOnce(&Keymap) -> R) -> R {
    match state(cx) {
        Some(global) => f(&global.map),
        None => f(&Keymap::default()),
    }
}

/// Startup publishes labels and bindings for every action. Keep that pass
/// probe-free: only a matching key, the View menu or a browser reservation
/// needs an answer. Publish new bindings once, and only on success.
pub(crate) fn prepare_hud(cx: &mut App) {
    #[cfg(target_os = "linux")]
    if !cfg!(test) && state(cx).is_none_or(|s| s.x11_hud.is_none()) {
        let ready = cx.compositor_name() == "X11" && wings_platform::hud::Panel::x11_available();
        cx.default_global::<KeymapGlobal>().x11_hud = Some(ready);
        if ready {
            refresh(cx);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cx;
}

pub(crate) fn hook(id: &str, cx: &App) -> Option<Hook> {
    #[cfg(test)]
    if let Some(hook) = state(cx).and_then(|s| s.test_hooks.get(id)) {
        return Some(*hook);
    }
    if id == "view.toggleHud"
        && !cfg!(test)
        && (cfg!(any(windows, target_os = "macos"))
            || state(cx).is_some_and(|s| s.x11_hud == Some(true)))
    {
        return Some(crate::hud::toggle);
    }
    HOOKS
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, hook)| *hook)
}

#[cfg(test)]
pub(crate) fn register_test_hook(id: &'static str, hook: Hook, cx: &mut App) {
    cx.default_global::<KeymapGlobal>()
        .test_hooks
        .insert(id, hook);
    refresh(cx);
}

/// Whether `id` does anything in this build. An unavailable action never takes its keys.
pub(crate) fn is_available(id: &str, cx: &App) -> bool {
    hook(id, cx).is_some() || !(AWAITING.contains(&id) || NOT_OFFERED.contains(&id))
}

/// Loads saved shortcuts and installs bindings and menus.
pub(crate) fn install(cx: &mut App) {
    install_with(&prefs_shared::load_shared_ui_prefs(), cx);
}

fn install_with(prefs: &prefs_shared::SharedUiPrefs, cx: &mut App) {
    cx.default_global::<KeymapGlobal>().installed = true;
    set_stored(prefs.get(KEYBINDS_PREF).map(String::as_str), cx);
}

/// Applies a new stored value in every window; `None` restores the defaults.
pub(crate) fn set_stored(raw: Option<&str>, cx: &mut App) {
    cx.default_global::<KeymapGlobal>().map = Keymap::new(raw, cfg!(target_os = "macos"));
    refresh(cx);
}

/// Marks `owner`'s settings page as recording (or done). While it records, no native
/// shortcut is bound, so every key reaches the page.
pub(crate) fn set_recording(owner: EntityId, recording: bool, cx: &mut App) {
    let current = state(cx).and_then(|s| s.recorder);
    let next = match (recording, current) {
        (true, _) => Some(owner),
        (false, Some(id)) if id == owner => None,
        (false, other) => other,
    };
    if next != current {
        cx.update_global::<KeymapGlobal, _>(|global, _| global.recorder = next);
        refresh(cx);
    }
}

/// Whether `owner`'s page is recording. Leaving the page ends the recording.
pub(crate) fn is_recording(owner: EntityId, nav: NavDestination, cx: &mut App) -> bool {
    if state(cx).and_then(|s| s.recorder) != Some(owner) {
        return false;
    }
    if nav.is_native() {
        set_recording(owner, false, cx);
        return false;
    }
    true
}

/// Actions with a menu item, so their keys must be GPUI bindings.
fn menu_actions() -> Vec<(&'static str, Box<dyn Action>)> {
    vec![
        ("nav.settings", Box::new(boot::OpenSettings)),
        ("session.new", Box::new(boot::NewChat)),
        ("session.newTab", Box::new(boot::NewTab)),
        ("session.newWindow", Box::new(boot::NewWindow)),
        (
            "workspace.openFolder",
            Box::new(crate::menu_bar::OpenFolder),
        ),
        ("nav.commandPalette", Box::new(boot::ToggleCommandPalette)),
        ("view.toggleSidebar", Box::new(boot::ToggleSidebar)),
        ("view.toggleRightSidebar", Box::new(boot::ToggleOverview)),
    ]
}

/// The action a chord runs, looking past `agents.new`, which only answers on its page.
fn winner(map: &Keymap, combo: &str, cx: &App) -> Option<String> {
    let ids = map.actions_for(combo);
    ids.into_iter()
        .find(|id| id != "agents.new" && is_available(id, cx))
}

fn bindable(combo: &str) -> bool {
    let mut parts: Vec<&str> = combo.split('+').collect();
    let base = parts.pop().unwrap_or_default();
    let navigation = matches!(
        base,
        "up" | "down" | "left" | "right" | "pageup" | "pagedown"
    );
    parts.contains(&"mod") && !navigation
}

fn has_shortcut_modifier(combo: &str) -> bool {
    let mut parts = combo.split('+');
    parts.next_back();
    parts.any(|p| matches!(p, "mod" | "ctrl" | "alt"))
}

fn push_native_binding(
    out: &mut Vec<KeyBinding>,
    bound: &mut std::collections::HashSet<String>,
    combo: &str,
    context: &str,
    action: &dyn Action,
    cx: &App,
) {
    if !has_shortcut_modifier(combo) || !bound.insert(combo.to_owned()) {
        return;
    }
    let source = binding_source(combo);
    let Ok(predicate) = gpui::KeyBindingContextPredicate::parse(context) else {
        return;
    };
    out.extend(KeyBinding::load(
        &source,
        action.boxed_clone(),
        Some(std::rc::Rc::new(predicate)),
        false,
        None,
        cx,
    ));
}

fn bindings(cx: &App) -> Vec<KeyBinding> {
    let is_macos = cfg!(target_os = "macos");
    with_keymap(cx, |map| {
        let mut out = boot::fixed_bindings(cx, |combo| winner(map, combo, cx).is_some());
        for (id, action) in menu_actions() {
            // The last binding is the one a menu item shows, so the first combo goes last.
            for combo in map.combos(id).iter().rev().filter(|c| bindable(c)) {
                if winner(map, combo, cx).as_deref() != Some(id) {
                    continue;
                }
                let source = binding_source(combo);
                let action = action.boxed_clone();
                out.extend(KeyBinding::load(&source, action, None, false, None, cx));
            }
        }
        let mut bound: std::collections::HashSet<String> = out
            .iter()
            .filter(|b| b.keystrokes().len() == 1)
            .filter_map(|b| {
                crate::keymap::combo_from_keystroke(b.keystrokes()[0].inner(), is_macos)
            })
            .collect();
        let labels = map.labels();
        for id in labels.keys().filter(|id| works_over_pages(id)) {
            for combo in map.combos(id) {
                if winner(map, &combo, cx).as_deref() == Some(id.as_str()) {
                    push_native_binding(
                        &mut out,
                        &mut bound,
                        &combo,
                        "NativePage || BrowserPane",
                        &ForwardNativeKey,
                        cx,
                    );
                }
            }
        }
        for &id in CHAT_PANEL_SHORTCUTS {
            for combo in map.combos(id) {
                if winner(map, &combo, cx).as_deref() == Some(id) {
                    push_native_binding(
                        &mut out,
                        &mut bound,
                        &combo,
                        BROWSER_PANE_CONTEXT,
                        &ForwardNativeKey,
                        cx,
                    );
                }
            }
        }
        if winner(map, "mod+shift+o", cx).is_none() {
            push_native_binding(
                &mut out,
                &mut bound,
                "mod+shift+o",
                BROWSER_PANE_CONTEXT,
                &OpenInBrowser,
                cx,
            );
        }
        out
    })
}

/// Shortcuts that work while a settings page has focus, so the page must hand them over.
fn works_over_pages(id: &str) -> bool {
    let family = ["session.new", "session.slot.", "view.tabSlot.", "profile."];
    let exact = [
        "session.next",
        "session.prev",
        "view.toggleSidebar",
        "view.toggleRightSidebar",
        "view.closeTab",
        "keybinds.openPanel",
    ];
    let page_history = matches!(id, "nav.back" | "nav.forward");
    family.iter().any(|f| id.starts_with(f))
        || exact.contains(&id)
        || (id.starts_with("nav.") && !page_history)
}

fn forwarded_combos(cx: &App) -> Vec<String> {
    with_keymap(cx, |map| {
        let labels = map.labels();
        let ids = labels.keys().filter(|id| works_over_pages(id));
        ids.flat_map(|id| map.combos(id))
            .filter(|c| winner(map, c, cx).is_some_and(|id| works_over_pages(&id)))
            .collect()
    })
}

fn refresh(cx: &mut App) {
    let mut labels: wings_ui::shortcuts::ShortcutLabels = with_keymap(cx, |map| {
        let all = map.labels().into_iter();
        all.filter(|(id, _)| is_available(id, cx)).collect()
    });
    // Readonly composer shortcuts shown in Portal action tooltips (`lib/keybinds/actions.ts:516,519`).
    let mac = cfg!(target_os = "macos");
    labels.insert(
        "composer.send".into(),
        crate::keymap::combo_tokens("enter", mac),
    );
    labels.insert(
        "composer.queue".into(),
        crate::keymap::combo_tokens("mod+enter", mac),
    );
    wings_ui::shortcuts::publish(labels);
    let Some((installed, recording)) = state(cx).map(|s| (s.installed, s.recorder.is_some()))
    else {
        return;
    };
    wings_webview::accelerators::set_recording(recording);
    if installed {
        wings_webview::accelerators::set_forwarded(&forwarded_combos(cx));
        cx.clear_key_bindings();
        if !recording {
            let bindings = bindings(cx);
            cx.bind_keys(bindings);
        }
        crate::menu_bar::set_app_menus(cx);
    }
    cx.refresh_windows();
}

#[cfg(test)]
#[path = "keymap_glue_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "keymap_page_tests.rs"]
mod page_tests;

#[cfg(test)]
#[path = "native_key_reserve_tests.rs"]
mod native_key_reserve_tests;
