//! Startup hydration and live-update application for native shared UI preferences.
//!
//! Reads `shared_ui_prefs` once at startup via [`crate::prefs`] (`prefs_shared.rs`)
//! outside `state_preset` and `os_keychain_denied()`. `status_bar_open` and
//! `hidden_status_items` are already hydrated from `prefs.rs` in
//! `WingsWorkspace::from_loaded` and are intentionally not re-read here.

use std::collections::HashMap;
use std::path::Path;

use gpui::Context;
use serde_json::{Map, Value};
use wings_protocol::credentials::os_keychain_denied;
use wings_sidebar::filter::SidebarOrdering;
use wings_sidebar::state::session_colors::SESSION_COLORS_PREF_KEY;
use wings_transcript::model::ReadingWidth;

use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::prefs::{
    self, PortalReadingWidth, SharedUiPrefs, is_valid_shared_ui_pref_value, load_shared_ui_prefs,
    load_shared_ui_prefs_from,
};
use crate::prefs_hydrate_ext::{
    apply_live_table_widths, apply_live_tool_prefs, hydrate_table_widths, hydrate_tool_prefs,
    install_table_widths_saver,
};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::decode_session_colors_json;

const PORTAL_READING_WIDTH_KEY: &str = "hermes.desktop.portalReadingWidth.v1";
const REASONING_COLLAPSED_KEY: &str = "hermes.desktop.reasoning.collapsedByDefault";
const SIDEBAR_HIDE_MESSAGING_KEY: &str = "hermes.desktop.sidebarHideMessaging";
const SIDEBAR_SHOW_ARCHIVED_KEY: &str = "hermes.desktop.sidebarShowArchived";
const SIDEBAR_SORT_KEY: &str = "hermes.desktop.sidebarSortKey";
const SHOW_ALL_PROFILES_KEY: &str = "hermes.desktop.showAllProfiles";
/// Chats in the order a plugin gave them. Choosing a sort order removes it.
pub(crate) const SESSION_ORDER_KEY: &str = "hermes.desktop.sessionOrder";
/// The same for pinned chats; Desktop keeps that order inside its own pin list.
pub(crate) const PINNED_ORDER_KEY: &str = "hermes.desktop.wings.pinnedOrder";

fn parse_order(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

fn has_other_visible_agent(workspace: &LoadedWorkspace) -> bool {
    let active = crate::workspace_mutations::norm_profile(&workspace.active_profile);
    workspace
        .sidebar
        .visible_agents()
        .into_iter()
        .any(|a| crate::workspace_mutations::norm_profile(&a.profile) != active)
}

/// Applies a deferred startup `showAllProfiles=false` preference once `workspace`
/// receives its first non-empty roster containing another visible agent.
pub(crate) fn apply_pending_show_all_profiles(workspace: &mut LoadedWorkspace) -> bool {
    if !workspace.pending_show_all_profiles_collapse || !has_other_visible_agent(workspace) {
        return false;
    }
    workspace.pending_show_all_profiles_collapse = false;
    apply_show_all_profiles(workspace, false)
}

const fn to_reading_width(width: PortalReadingWidth) -> ReadingWidth {
    match width {
        PortalReadingWidth::Comfortable => ReadingWidth::Comfortable,
        PortalReadingWidth::Wide => ReadingWidth::Wide,
        PortalReadingWidth::Full => ReadingWidth::Full,
    }
}

pub(crate) fn parse_bool_str(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn parse_bool_value(value: &Value, default: bool) -> Option<bool> {
    match value {
        Value::Null => Some(default),
        Value::String(raw) => parse_bool_str(raw),
        _ => None,
    }
}

fn is_valid_sort_key(raw: &str) -> bool {
    let s = raw.trim();
    s.eq_ignore_ascii_case("updated")
        || s.eq_ignore_ascii_case("created")
        || s.eq_ignore_ascii_case("status")
        || s.eq_ignore_ascii_case("tokens")
        || s.eq_ignore_ascii_case("cost")
}

fn parse_sort_value(value: &Value) -> Option<SidebarOrdering> {
    match value {
        Value::Null => Some(SidebarOrdering::Updated),
        Value::String(raw) if is_valid_sort_key(raw) => {
            let map = SharedUiPrefs::from([(SIDEBAR_SORT_KEY.to_owned(), raw.clone())]);
            Some(prefs::sidebar_sort_key(&map))
        }
        _ => None,
    }
}

fn parse_reading_width_value(value: &Value) -> Option<ReadingWidth> {
    match value {
        Value::Null => Some(ReadingWidth::Comfortable),
        Value::String(raw) => Some(ReadingWidth::from_pref_str(raw)),
        _ => None,
    }
}

fn apply_show_all_profiles(workspace: &mut LoadedWorkspace, show_all: bool) -> bool {
    let active = crate::workspace_mutations::norm_profile(&workspace.active_profile);
    let others: Vec<String> = workspace
        .sidebar
        .visible_agents()
        .into_iter()
        .filter(|a| crate::workspace_mutations::norm_profile(&a.profile) != active)
        .map(|a| a.profile.clone())
        .collect();
    let before = workspace.sidebar.collapsed_agents.clone();
    if show_all {
        workspace.sidebar.collapsed_agents.clear();
    } else {
        workspace
            .sidebar
            .collapsed_agents
            .retain(|p| crate::workspace_mutations::norm_profile(p) != active);
        workspace.sidebar.collapsed_agents.extend(others);
    }
    workspace.sidebar.collapsed_agents != before
}

fn apply_shared_prefs(workspace: &mut LoadedWorkspace, shared: &SharedUiPrefs) {
    if shared.is_empty() {
        return;
    }
    let filter = &mut workspace.sidebar.filter;
    if shared
        .get(SIDEBAR_HIDE_MESSAGING_KEY)
        .and_then(|s| parse_bool_str(s))
        .is_some()
    {
        filter.hide_messaging = prefs::sidebar_hide_messaging(shared);
    }
    if shared
        .get(SIDEBAR_SHOW_ARCHIVED_KEY)
        .and_then(|s| parse_bool_str(s))
        .is_some()
    {
        filter.show_archived = prefs::sidebar_show_archived(shared);
    }
    if shared
        .get(SIDEBAR_SORT_KEY)
        .is_some_and(|s| is_valid_sort_key(s))
    {
        filter.ordering = prefs::sidebar_sort_key(shared);
    }
    let order = |key| parse_order(shared.get(key).map(String::as_str));
    filter.session_order = order(SESSION_ORDER_KEY);
    filter.pinned_order = order(PINNED_ORDER_KEY);
    if shared.contains_key(PORTAL_READING_WIDTH_KEY) {
        workspace.transcript.reading_width = to_reading_width(prefs::portal_reading_width(shared));
    }
    if shared
        .get(REASONING_COLLAPSED_KEY)
        .and_then(|s| parse_bool_str(s))
        .is_some()
    {
        workspace.transcript.reasoning_collapsed_by_default =
            prefs::reasoning_collapsed_by_default(shared);
    }
    if let Some(raw) = shared.get(SESSION_COLORS_PREF_KEY) {
        workspace.sidebar.session_colors = decode_session_colors_json(raw);
    }
    if let Some(show_all) = shared
        .get(SHOW_ALL_PROFILES_KEY)
        .and_then(|s| parse_bool_str(s))
    {
        workspace.pending_show_all_profiles_collapse =
            !show_all && !has_other_visible_agent(workspace);
        apply_show_all_profiles(workspace, show_all);
    }
}

fn hydrate_shared_prefs_at(
    workspace: &mut LoadedWorkspace,
    options: &RuntimeOptions,
    path: Option<&Path>,
) {
    if options.state_preset.is_some() {
        return;
    }
    let shared = match path {
        Some(p) => load_shared_ui_prefs_from(p),
        None if os_keychain_denied() => return,
        None => load_shared_ui_prefs(),
    };
    apply_shared_prefs(workspace, &shared);
    hydrate_tool_prefs(&shared);
    hydrate_table_widths(&shared);
    crate::text_prefs::hydrate(&shared);
    if path.is_none() {
        install_table_widths_saver();
        let p = crate::prefs_embeds::load_embed_prefs();
        wings_transcript::embed_state::update_embed_state(|s| {
            s.mode = p.mode;
            s.allowed = p.allowed;
        });
    }
}

/// Hydrates sidebar filter and transcript reading/reasoning prefs once at startup.
/// Skips reading disk when `options.state_preset` is set or `os_keychain_denied()`.
pub(crate) fn hydrate_shared_prefs(workspace: &mut LoadedWorkspace, options: &RuntimeOptions) {
    hydrate_shared_prefs_at(workspace, options, None);
}

fn apply_live_values(workspace: &mut LoadedWorkspace, values: &Map<String, Value>) -> bool {
    let mut changed = false;
    let filter = &mut workspace.sidebar.filter;
    if let Some(next) = values
        .get(SIDEBAR_HIDE_MESSAGING_KEY)
        .and_then(|v| parse_bool_value(v, false))
        && filter.hide_messaging != next
    {
        filter.hide_messaging = next;
        changed = true;
    }
    if let Some(next) = values
        .get(SIDEBAR_SHOW_ARCHIVED_KEY)
        .and_then(|v| parse_bool_value(v, false))
        && filter.show_archived != next
    {
        filter.show_archived = next;
        changed = true;
    }
    if let Some(next) = values.get(SIDEBAR_SORT_KEY).and_then(parse_sort_value)
        && filter.ordering != next
    {
        filter.ordering = next;
        changed = true;
    }
    for (key, order) in [
        (SESSION_ORDER_KEY, &mut filter.session_order),
        (PINNED_ORDER_KEY, &mut filter.pinned_order),
    ] {
        if let Some(value) = values.get(key) {
            let next = parse_order(value.as_str());
            changed |= *order != next;
            *order = next;
        }
    }
    let transcript = &mut workspace.transcript;
    if let Some(next) = values
        .get(PORTAL_READING_WIDTH_KEY)
        .and_then(parse_reading_width_value)
        && transcript.reading_width != next
    {
        transcript.reading_width = next;
        changed = true;
    }
    if let Some(next) = values
        .get(REASONING_COLLAPSED_KEY)
        .and_then(|v| parse_bool_value(v, true))
        && transcript.reasoning_collapsed_by_default != next
    {
        transcript.reasoning_collapsed_by_default = next;
        changed = true;
    }
    if let Some(next) = values.get(SESSION_COLORS_PREF_KEY).and_then(|v| match v {
        Value::Null => Some(HashMap::new()),
        Value::String(raw) if is_valid_shared_ui_pref_value(raw) => {
            Some(decode_session_colors_json(raw))
        }
        _ => None,
    }) && workspace.sidebar.session_colors != next
    {
        workspace.sidebar.session_colors = next;
        changed = true;
    }
    if let Some(next) = values
        .get(SHOW_ALL_PROFILES_KEY)
        .and_then(|v| parse_bool_value(v, true))
    {
        workspace.pending_show_all_profiles_collapse = !next && !has_other_visible_agent(workspace);
        if apply_show_all_profiles(workspace, next) {
            changed = true;
        }
    }
    changed
}

/// Applies inbound `uiPreferences.write` updates for native shared prefs onto `ws`,
/// calling `cx.notify()` and returning `true` when any field changed.
pub(crate) fn apply_live_shared_pref_to_workspace(
    ws: &mut WingsWorkspace,
    values: &Map<String, Value>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    crate::sound_prefs::apply_live(values, cx);
    let changed = apply_live_values(&mut ws.workspace, values);
    if changed {
        cx.notify();
    }
    crate::text_prefs::apply_live(values, cx);
    let tools_changed = apply_live_tool_prefs(values);
    let tables_changed = apply_live_table_widths(values);
    if tools_changed || tables_changed {
        // Tool-row and table-width preferences are app-wide, so every open window redraws.
        cx.notify();
        cx.refresh_windows();
    }
    crate::interface_mode::apply_live(ws, values, cx);
    changed || tools_changed || tables_changed
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use wings_sidebar::filter::SidebarOrdering;
    use wings_transcript::model::{ReadingWidth, TranscriptState};
    use wings_transcript::view::TRANSCRIPT_MAX_WIDTH;

    use super::*;
    use crate::globals::register_globals;
    use crate::install_test_guards;
    use crate::prefs::{ALLOWED_SHARED_UI_PREF_KEYS, PREFS_FILE_NAME, save_shared_ui_prefs_to};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_prefs_path(tag: &str) -> (PathBuf, PathBuf) {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-ph-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        (dir.clone(), dir.join(PREFS_FILE_NAME))
    }

    #[test]
    fn reading_width_from_pref_str_and_defaults() {
        for key in [
            PORTAL_READING_WIDTH_KEY,
            REASONING_COLLAPSED_KEY,
            SIDEBAR_HIDE_MESSAGING_KEY,
            SIDEBAR_SHOW_ARCHIVED_KEY,
            SIDEBAR_SORT_KEY,
        ] {
            assert!(ALLOWED_SHARED_UI_PREF_KEYS.contains(&key), "missing {key}");
        }
        assert_eq!(
            ReadingWidth::from_pref_str("comfortable"),
            ReadingWidth::Comfortable
        );
        assert_eq!(ReadingWidth::from_pref_str("wide"), ReadingWidth::Wide);
        assert_eq!(ReadingWidth::from_pref_str("  WIDE "), ReadingWidth::Wide);
        assert_eq!(ReadingWidth::from_pref_str("full"), ReadingWidth::Full);
        assert_eq!(ReadingWidth::from_pref_str("Full"), ReadingWidth::Full);
        assert_eq!(ReadingWidth::from_pref_str(""), ReadingWidth::Comfortable);
        assert_eq!(
            ReadingWidth::from_pref_str("narrow"),
            ReadingWidth::Comfortable
        );
        assert_eq!(
            ReadingWidth::Comfortable.max_width_px(),
            Some(TRANSCRIPT_MAX_WIDTH)
        );
        assert_eq!(ReadingWidth::Wide.max_width_px(), Some(1200.0));
        assert_eq!(ReadingWidth::Full.max_width_px(), None);
        let state = TranscriptState::default();
        assert_eq!(state.reading_width, ReadingWidth::Comfortable);
        assert!(state.reasoning_collapsed_by_default);
        let theme = wings_ui::Theme::dark();
        for width in [
            ReadingWidth::Comfortable,
            ReadingWidth::Wide,
            ReadingWidth::Full,
        ] {
            for collapsed in [true, false] {
                for streaming in [false, true] {
                    let s = TranscriptState {
                        reading_width: width,
                        reasoning_collapsed_by_default: collapsed,
                        messages: vec![wings_transcript::model::TranscriptMessage {
                            id: "m1".into(),
                            streaming,
                            reasoning_summary: Some("Thinking step".into()),
                            ..Default::default()
                        }]
                        .into(),
                        ..Default::default()
                    };
                    let _ = gpui::IntoElement::into_any_element(
                        wings_transcript::view::render_transcript(&s, &theme, |_, _, _| {}),
                    );
                }
            }
        }
    }

    #[test]
    fn hydrate_shared_prefs_reads_temp_file_and_skips_invalid_or_state_preset() {
        install_test_guards();
        let (dir, path) = temp_prefs_path("hydrate");
        let saved = SharedUiPrefs::from([
            (SIDEBAR_HIDE_MESSAGING_KEY.into(), "true".into()),
            (SIDEBAR_SHOW_ARCHIVED_KEY.into(), "true".into()),
            (SIDEBAR_SORT_KEY.into(), "tokens".into()),
            (PORTAL_READING_WIDTH_KEY.into(), "wide".into()),
            (REASONING_COLLAPSED_KEY.into(), "false".into()),
        ]);
        save_shared_ui_prefs_to(&path, &saved).unwrap();

        let opts = RuntimeOptions::default();
        let mut ws = LoadedWorkspace::empty(None);
        hydrate_shared_prefs_at(&mut ws, &opts, Some(&path));
        assert!(ws.sidebar.filter.hide_messaging);
        assert!(ws.sidebar.filter.show_archived);
        assert_eq!(ws.sidebar.filter.ordering, SidebarOrdering::Tokens);
        assert_eq!(ws.transcript.reading_width, ReadingWidth::Wide);
        assert!(!ws.transcript.reasoning_collapsed_by_default);

        // `state_preset` skips reading disk completely.
        let preset_opts = RuntimeOptions {
            state_preset: Some("portal-default".into()),
            ..Default::default()
        };
        let mut preset_ws = LoadedWorkspace::empty(None);
        hydrate_shared_prefs_at(&mut preset_ws, &preset_opts, Some(&path));
        assert!(!preset_ws.sidebar.filter.hide_messaging);
        assert!(!preset_ws.sidebar.filter.show_archived);
        assert_eq!(preset_ws.sidebar.filter.ordering, SidebarOrdering::Updated);
        assert_eq!(
            preset_ws.transcript.reading_width,
            ReadingWidth::Comfortable
        );
        assert!(preset_ws.transcript.reasoning_collapsed_by_default);

        // Invalid or absent values leave existing state untouched.
        let bogus = SharedUiPrefs::from([
            (SIDEBAR_HIDE_MESSAGING_KEY.into(), "maybe".into()),
            (SIDEBAR_SORT_KEY.into(), "bogus".into()),
            (REASONING_COLLAPSED_KEY.into(), "notabool".into()),
        ]);
        save_shared_ui_prefs_to(&path, &bogus).unwrap();
        hydrate_shared_prefs_at(&mut ws, &opts, Some(&path));
        assert!(ws.sidebar.filter.hide_messaging);
        assert_eq!(ws.sidebar.filter.ordering, SidebarOrdering::Tokens);
        assert!(!ws.transcript.reasoning_collapsed_by_default);

        // Default-path helper is a no-op under `os_keychain_denied()`.
        assert!(os_keychain_denied());
        let mut guarded = LoadedWorkspace::empty(None);
        hydrate_shared_prefs(&mut guarded, &opts);
        assert_eq!(guarded.transcript.reading_width, ReadingWidth::Comfortable);

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn apply_live_shared_pref_updates_resets_and_notifies_on_change(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let notifies = Rc::new(Cell::new(0usize));
        let n_cb = Rc::clone(&notifies);
        let _sub = win
            .update(cx, |_, _, cx| {
                let entity = cx.entity();
                cx.observe(&entity, move |_, _, _| n_cb.set(n_cb.get() + 1))
            })
            .unwrap();

        let send = |cx: &mut gpui::TestAppContext, payload: Value| {
            let map = payload.as_object().unwrap().clone();
            win.update(cx, |ws, _, cx| {
                apply_live_shared_pref_to_workspace(ws, &map, cx)
            })
            .unwrap()
        };

        assert!(send(
            cx,
            json!({
                SIDEBAR_HIDE_MESSAGING_KEY: "true",
                SIDEBAR_SHOW_ARCHIVED_KEY: "true",
                SIDEBAR_SORT_KEY: "cost",
                PORTAL_READING_WIDTH_KEY: "full",
                REASONING_COLLAPSED_KEY: "false",
            })
        ));
        let n1 = notifies.get();
        assert!(n1 >= 1);
        win.read_with(cx, |ws, _| {
            assert!(ws.workspace.sidebar.filter.hide_messaging);
            assert!(ws.workspace.sidebar.filter.show_archived);
            assert_eq!(ws.workspace.sidebar.filter.ordering, SidebarOrdering::Cost);
            assert_eq!(ws.workspace.transcript.reading_width, ReadingWidth::Full);
            assert!(!ws.workspace.transcript.reasoning_collapsed_by_default);
        })
        .unwrap();

        // Duplicate or invalid writes do not notify or mutate state.
        assert!(!send(
            cx,
            json!({
                SIDEBAR_SORT_KEY: "cost",
                PORTAL_READING_WIDTH_KEY: 42,
                REASONING_COLLAPSED_KEY: "nope",
            })
        ));
        assert_eq!(notifies.get(), n1);

        // Null resets back to defaults.
        assert!(send(
            cx,
            json!({
                SIDEBAR_HIDE_MESSAGING_KEY: null,
                SIDEBAR_SHOW_ARCHIVED_KEY: null,
                SIDEBAR_SORT_KEY: null,
                PORTAL_READING_WIDTH_KEY: null,
                REASONING_COLLAPSED_KEY: null,
            })
        ));
        assert!(notifies.get() > n1);
        win.read_with(cx, |ws, _| {
            assert!(!ws.workspace.sidebar.filter.hide_messaging);
            assert!(!ws.workspace.sidebar.filter.show_archived);
            assert_eq!(
                ws.workspace.sidebar.filter.ordering,
                SidebarOrdering::Updated
            );
            assert_eq!(
                ws.workspace.transcript.reading_width,
                ReadingWidth::Comfortable
            );
            assert!(ws.workspace.transcript.reasoning_collapsed_by_default);
        })
        .unwrap();
    }

    #[gpui::test]
    fn session_colors_round_trip_byte_cap_and_live_hydrate(cx: &mut gpui::TestAppContext) {
        use wings_sidebar::model::SessionColor;

        use crate::prefs::{MAX_SHARED_UI_PREF_VALUE_BYTES, update_shared_ui_prefs_to};
        use crate::workspace_actions::session_actions::encode_session_colors_json;

        install_test_guards();
        let big: HashMap<String, SessionColor> = (0..220)
            .map(|i| (format!("s-{i:03}-{}", "k".repeat(110)), SessionColor::Red))
            .collect();
        let encoded = encode_session_colors_json(&big);
        assert!(encoded.len() <= MAX_SHARED_UI_PREF_VALUE_BYTES);
        assert!(is_valid_shared_ui_pref_value(&encoded));
        assert!(encoded == encode_session_colors_json(&big));
        assert!(!decode_session_colors_json(&encoded).is_empty());

        let (dir, path) = temp_prefs_path("session-colors");
        let updates = std::collections::BTreeMap::from([(
            SESSION_COLORS_PREF_KEY.to_owned(),
            Some(encoded.clone()),
        )]);
        assert!(update_shared_ui_prefs_to(&path, &updates).unwrap());
        let mut ws = LoadedWorkspace::empty(None);
        hydrate_shared_prefs_at(&mut ws, &RuntimeOptions::default(), Some(&path));
        assert_eq!(
            ws.sidebar.session_colors,
            decode_session_colors_json(&encoded)
        );

        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let raw = r#"{"s-live":"hsl(240 68% 58%)"}"#;
        win.update(cx, |w_view, w, cx| {
            let payload = json!({ "values": { SESSION_COLORS_PREF_KEY: raw } });
            let _ = w_view.apply_guest_ui_preferences_at(&[payload], w, cx, Some(&path));
            assert_eq!(
                w_view.workspace.sidebar.session_colors.get("s-live"),
                Some(&SessionColor::Blue)
            );
            let clear = json!({ "values": { SESSION_COLORS_PREF_KEY: null } });
            let _ = w_view.apply_guest_ui_preferences_at(&[clear], w, cx, Some(&path));
            assert!(w_view.workspace.sidebar.session_colors.is_empty());
        })
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn show_all_profiles_hydrates_at_startup_and_updates_live() {
        use wings_sidebar::model::AgentCardModel;

        use crate::prefs::update_shared_ui_prefs_to;

        let make_ws = || {
            let mut ws = LoadedWorkspace::empty(None);
            ws.active_profile = "default".into();
            ws.sidebar.agents = vec![
                AgentCardModel {
                    profile: "default".into(),
                    ..Default::default()
                },
                AgentCardModel {
                    profile: "alpha".into(),
                    ..Default::default()
                },
                AgentCardModel {
                    profile: "beta".into(),
                    ..Default::default()
                },
                AgentCardModel {
                    profile: "hidden".into(),
                    ..Default::default()
                },
            ];
            ws.sidebar.hidden_agents = vec!["hidden".into()];
            ws
        };

        let (dir, path) = temp_prefs_path("show-all-profiles");
        let updates = std::collections::BTreeMap::from([(
            SHOW_ALL_PROFILES_KEY.to_owned(),
            Some("false".into()),
        )]);
        assert!(update_shared_ui_prefs_to(&path, &updates).unwrap());

        let mut ws = make_ws();
        ws.sidebar.collapsed_agents.insert("default".into());
        hydrate_shared_prefs_at(&mut ws, &RuntimeOptions::default(), Some(&path));
        assert!(!ws.sidebar.collapsed_agents.contains("default"));
        assert!(ws.sidebar.collapsed_agents.contains("alpha"));
        assert!(ws.sidebar.collapsed_agents.contains("beta"));
        assert!(!ws.sidebar.collapsed_agents.contains("hidden"));

        // `state_preset` skips disk hydration.
        let mut preset_ws = make_ws();
        let preset_opts = RuntimeOptions {
            state_preset: Some("demo".into()),
            ..Default::default()
        };
        hydrate_shared_prefs_at(&mut preset_ws, &preset_opts, Some(&path));
        assert!(preset_ws.sidebar.collapsed_agents.is_empty());

        // Live `true` (and `null` reset) clears collapsed agents; invalid string is ignored.
        let bad = json!({ SHOW_ALL_PROFILES_KEY: "maybe" })
            .as_object()
            .unwrap()
            .clone();
        assert!(!apply_live_values(&mut ws, &bad));
        let show = json!({ SHOW_ALL_PROFILES_KEY: "true" })
            .as_object()
            .unwrap()
            .clone();
        assert!(apply_live_values(&mut ws, &show));
        assert!(ws.sidebar.collapsed_agents.is_empty());
        assert!(!apply_live_values(&mut ws, &show));
        let hide = json!({ SHOW_ALL_PROFILES_KEY: "false" })
            .as_object()
            .unwrap()
            .clone();
        assert!(apply_live_values(&mut ws, &hide));
        assert_eq!(ws.sidebar.collapsed_agents.len(), 2);
        let reset = json!({ SHOW_ALL_PROFILES_KEY: null })
            .as_object()
            .unwrap()
            .clone();
        assert!(apply_live_values(&mut ws, &reset));
        assert!(ws.sidebar.collapsed_agents.is_empty());

        // M6: startup on default-only roster defers `showAllProfiles=false` until first roster.
        let mut live_ws = LoadedWorkspace::empty(None);
        live_ws.active_profile = "default".into();
        live_ws.sidebar.agents = vec![AgentCardModel {
            profile: "default".into(),
            ..Default::default()
        }];
        hydrate_shared_prefs_at(&mut live_ws, &RuntimeOptions::default(), Some(&path));
        assert!(!apply_pending_show_all_profiles(&mut live_ws));
        live_ws.sidebar.agents = make_ws().sidebar.agents;
        live_ws.sidebar.hidden_agents = vec!["hidden".into()];
        assert!(apply_pending_show_all_profiles(&mut live_ws));
        assert!(live_ws.sidebar.collapsed_agents.contains("alpha"));
        assert!(live_ws.sidebar.collapsed_agents.contains("beta"));
        assert!(!live_ws.sidebar.collapsed_agents.contains("default"));
        assert!(!live_ws.sidebar.collapsed_agents.contains("hidden"));
        // Manual expand is preserved on subsequent projections.
        live_ws.sidebar.collapsed_agents.remove("alpha");
        assert!(!apply_pending_show_all_profiles(&mut live_ws));
        assert!(!live_ws.sidebar.collapsed_agents.contains("alpha"));

        // Second workspace B arms `showAllProfiles=false` with only its own agent visible;
        // rebuilding A must neither re-collapse A's expanded agent nor consume B's flag.
        let mut ws_b = LoadedWorkspace::empty(None);
        ws_b.active_profile = "default".into();
        ws_b.sidebar.agents = vec![AgentCardModel {
            profile: "default".into(),
            ..Default::default()
        }];
        hydrate_shared_prefs_at(&mut ws_b, &RuntimeOptions::default(), Some(&path));
        assert!(ws_b.pending_show_all_profiles_collapse);
        assert!(!apply_pending_show_all_profiles(&mut live_ws));
        assert!(!live_ws.sidebar.collapsed_agents.contains("alpha"));
        assert!(ws_b.pending_show_all_profiles_collapse);
        // Live `true` on A also does not clear B's pending flag.
        assert!(apply_live_values(&mut live_ws, &show));
        assert!(ws_b.pending_show_all_profiles_collapse);
        // Once B receives another visible agent, B collapses its other agents once.
        ws_b.sidebar.agents = make_ws().sidebar.agents;
        ws_b.sidebar.hidden_agents = vec!["hidden".into()];
        assert!(apply_pending_show_all_profiles(&mut ws_b));
        assert!(!ws_b.pending_show_all_profiles_collapse);
        assert!(ws_b.sidebar.collapsed_agents.contains("alpha"));
        assert!(ws_b.sidebar.collapsed_agents.contains("beta"));
        assert!(!ws_b.sidebar.collapsed_agents.contains("hidden"));

        // Live `true` before roster arrives clears the deferred collapse.
        let mut cancelled = LoadedWorkspace::empty(None);
        hydrate_shared_prefs_at(&mut cancelled, &RuntimeOptions::default(), Some(&path));
        assert!(!apply_live_values(&mut cancelled, &show));
        cancelled.sidebar.agents = make_ws().sidebar.agents;
        assert!(!apply_pending_show_all_profiles(&mut cancelled));
        assert!(cancelled.sidebar.collapsed_agents.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
