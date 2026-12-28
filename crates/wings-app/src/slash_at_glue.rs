//! Catalog sync bridging live slash suggestions and roster agents into
//! [`wings_composer::model::ComposerState`] for the `/` and `@` completion popover.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{Context, EntityId, Task};
use wings_composer::ComposerInput;
use wings_composer::model::{CompletionItem, CompletionKind, ComposerState};
use wings_protocol::core::{Client, Phase, Tab, mentions, slash};
use wings_transcript::model::{MessageRole, TranscriptMessage};

use crate::workspace::{ConnectionMode, WingsWorkspace};

/// Cached values last applied to [`WingsWorkspace::composer_input`] by
/// [`super::sync_composer_input_suggestion`], plus the last `sync_completion_catalogs` fingerprint.
/// The last field waits for a pause in typing before it asks for completions.
#[derive(Default)]
pub(crate) struct SuggestionSyncCache(
    pub(super) RefCell<Option<SyncedComposerInput>>,
    pub(super) Cell<Option<u64>>,
    pub(crate) Option<Task<()>>,
);

#[derive(Debug)]
pub(super) struct SyncedComposerInput {
    pub(super) input_id: EntityId,
    pub(super) placeholder: String,
    pub(super) active: bool,
    pub(super) ghost_enabled: bool,
    pub(super) ghost: super::ghost_cache::GhostCacheEntry,
    pub(super) completion_open: bool,
}

pub(crate) fn trimmed_user_messages(messages: &[TranscriptMessage]) -> impl Iterator<Item = &str> {
    messages
        .iter()
        .rev()
        .filter(|m| m.role == MessageRole::User)
        .map(|m| m.content.trim())
        .filter(|s| !s.is_empty())
}

const BUILTIN_AT_REFS: &[(&str, &str)] = &[
    ("@file:", "Attach a file reference"),
    ("@folder:", "Attach a folder reference"),
    ("@diff", "Working tree git diff"),
    ("@staged", "Staged git diff"),
];

fn builtin_at_items() -> (Vec<CompletionItem>, HashSet<String>) {
    let mut items = Vec::with_capacity(BUILTIN_AT_REFS.len());
    let mut seen = HashSet::with_capacity(BUILTIN_AT_REFS.len());
    for &(token, desc) in BUILTIN_AT_REFS {
        seen.insert(token.to_ascii_lowercase());
        items.push(CompletionItem {
            trigger: '@',
            insert: token.to_owned(),
            label: token.to_owned(),
            description: Some(desc.to_owned()),
            kind: CompletionKind::Ref,
        });
    }
    (items, seen)
}

fn push_agent(
    items: &mut Vec<CompletionItem>,
    seen: &mut HashSet<String>,
    raw_handle: &str,
    description: Option<&str>,
) {
    let handle = raw_handle.trim().trim_start_matches('@');
    if handle.is_empty() {
        return;
    }
    let insert = format!("@{handle}");
    if !seen.insert(insert.to_ascii_lowercase()) {
        return;
    }
    let desc = description
        .map(str::trim)
        .filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case(handle))
        .map(str::to_owned);
    items.push(CompletionItem {
        trigger: '@',
        insert: insert.clone(),
        label: insert,
        description: desc,
        kind: CompletionKind::Agent,
    });
}

fn slash_item(row: &slash::Suggestion) -> Option<CompletionItem> {
    let raw = row.insert.trim();
    if raw.is_empty() {
        return None;
    }
    let insert = if raw.starts_with('/') {
        raw.to_owned()
    } else {
        format!("/{raw}")
    };
    let label_raw = row.label.trim();
    let label = if label_raw.is_empty() {
        insert.clone()
    } else {
        label_raw.to_owned()
    };
    let detail = row.detail.trim();
    let description = (!detail.is_empty()).then(|| detail.to_owned());
    let kind = match row.kind {
        "skill" => CompletionKind::Skill,
        "session" => CompletionKind::Session,
        _ => CompletionKind::Command,
    };
    Some(CompletionItem {
        trigger: '/',
        insert,
        label,
        description,
        kind,
    })
}

fn is_builtin_only_at_catalog(items: &[CompletionItem]) -> bool {
    items.len() == BUILTIN_AT_REFS.len()
        && items
            .iter()
            .zip(BUILTIN_AT_REFS)
            .all(|(item, &(tok, desc))| {
                item.trigger == '@'
                    && item.kind == CompletionKind::Ref
                    && item.insert == tok
                    && item.label == tok
                    && item.description.as_deref() == Some(desc)
            })
}

fn project_catalog_fingerprint(client: &Client, tab: &Tab) -> u64 {
    let mut h = DefaultHasher::new();
    0u8.hash(&mut h);
    (client.phase_for(tab) == Phase::Online).hash(&mut h);
    tab.slash.rows.len().hash(&mut h);
    for row in &tab.slash.rows {
        row.insert.hash(&mut h);
        row.label.hash(&mut h);
        row.detail.hash(&mut h);
        row.kind.hash(&mut h);
    }
    client.roster_rows.len().hash(&mut h);
    for agent in &client.roster_rows {
        agent.handle.hash(&mut h);
        agent.name.hash(&mut h);
        agent.hermes_handle_taken.hash(&mut h);
        agent.title_text().hash(&mut h);
        agent.display_name.hash(&mut h);
        agent.description.hash(&mut h);
    }
    h.finish()
}

fn at_sync_fingerprint(ws: &WingsWorkspace, is_connected: bool) -> u64 {
    let mut h = DefaultHasher::new();
    1u8.hash(&mut h);
    is_connected.hash(&mut h);
    ws.is_live_mode().hash(&mut h);
    ws.workspace.composer.catalog_sync_fp.hash(&mut h);
    ws.workspace.composer.slash_catalog.len().hash(&mut h);
    if let Some(roster) = ws.live.cached_fleet_roster.as_ref()
        && !roster.agents.is_empty()
    {
        1u8.hash(&mut h);
        roster.agents.len().hash(&mut h);
        for entry in &roster.agents {
            entry.handle.hash(&mut h);
            entry.profile.hash(&mut h);
            entry.explicit_display_name().hash(&mut h);
            entry.title.as_deref().hash(&mut h);
        }
    } else if !ws.workspace.agents.is_empty() {
        2u8.hash(&mut h);
        ws.workspace.agents.len().hash(&mut h);
        for agent in &ws.workspace.agents {
            agent.card.profile.hash(&mut h);
            agent.card.display_name.hash(&mut h);
        }
    } else {
        3u8.hash(&mut h);
        let at = &ws.workspace.composer.at_catalog;
        at.len().hash(&mut h);
        for item in at {
            item.kind.hash(&mut h);
            item.insert.hash(&mut h);
            item.description.as_deref().hash(&mut h);
        }
    }
    h.finish()
}

fn refresh_after_catalog_change(cp: &mut ComposerState) {
    let pending = cp.pending_completion_caret;
    let caret = cp.completion_cursor;
    let _ = cp.refresh_completions(caret);
    if !cp.completion_open {
        cp.pending_completion_caret = pending;
    }
}

/// Projects `tab.slash.rows` (commands, skills, sessions) and `client.roster_rows` into `cp`,
/// skipping catalog rebuilds when the input fingerprint is unchanged.
pub(crate) fn project_completion_catalogs(client: &Client, tab: &Tab, cp: &mut ComposerState) {
    let profile = client.profile();
    if let Some(cat) = client.known_slash(profile) {
        wings_composer::ref_catalog::sync_profile(profile, cat.version, &cat.entries);
    }
    wings_composer::ref_catalog::set_active_profile(profile);
    if crate::completion_lookup::project(client, tab, cp) {
        cp.catalog_sync_fp = None;
    }
    let fp = project_catalog_fingerprint(client, tab);
    if cp.catalog_sync_fp == Some(fp) && cp.at_catalog.len() >= BUILTIN_AT_REFS.len() {
        return;
    }
    // A closed list opens on typing only, never because an answer came in late.
    let had_list = cp.completion_open;
    if tab.slash.rows.is_empty()
        && client.roster_rows.is_empty()
        && cp.slash_catalog.is_empty()
        && is_builtin_only_at_catalog(&cp.at_catalog)
    {
        cp.catalog_sync_fp = Some(fp);
        if had_list {
            refresh_after_catalog_change(cp);
        }
        return;
    }
    let mut next_slash = Vec::with_capacity(tab.slash.rows.len());
    let mut seen_slash = HashSet::with_capacity(tab.slash.rows.len());
    for row in &tab.slash.rows {
        if let Some(entry) = slash_item(row)
            && seen_slash.insert(entry.insert.to_ascii_lowercase())
        {
            next_slash.push(entry);
        }
    }
    let (mut next_at, mut seen_at) = builtin_at_items();
    for agent in &client.roster_rows {
        let handle = mentions::bot_handle(agent);
        let desc = [
            agent.title_text(),
            agent.display_name.as_str(),
            agent.description.as_str(),
        ]
        .into_iter()
        .find(|s| !s.trim().is_empty());
        push_agent(&mut next_at, &mut seen_at, &handle, desc);
    }
    // The earlier commands stay on screen until the new ones are here.
    if cp.slash_catalog != next_slash && !tab.slash.waiting() {
        cp.slash_catalog = next_slash;
    }
    if cp.at_catalog != next_at {
        cp.at_catalog = next_at;
    }
    cp.catalog_sync_fp = Some(fp);
    if had_list {
        refresh_after_catalog_change(cp);
    }
}

/// Populates `ws.workspace.composer`'s `at_catalog` (`@file:`, `@folder:`, `@diff`, `@staged`
/// plus roster agents from `cached_fleet_roster` or `workspace.agents`, preserving any already
/// projected client roster agents when neither is loaded) and refreshes completion items at
/// `completion_cursor`. Returns `false` without allocating when unchanged or already normalized
/// for a disconnected session.
///
/// Live `slash_catalog` entries from `wings_protocol::core::slash` (`tab.slash.rows`) are synced
/// automatically on every client projection inside [`super::project_tab_suggestion`].
pub(crate) fn sync_completion_catalogs(ws: &mut WingsWorkspace) -> bool {
    let is_connected = ws.connection_mode == ConnectionMode::Connected;
    let disconnected = ws.is_live_mode() && !is_connected;
    let fp = at_sync_fingerprint(ws, is_connected);
    if ws.suggestion_sync.1.get() == Some(fp)
        && ws.workspace.composer.at_catalog.len() >= BUILTIN_AT_REFS.len()
    {
        return false;
    }
    if disconnected {
        let cp = &mut ws.workspace.composer;
        let had_slash = !cp.slash_catalog.is_empty();
        let builtin_only = is_builtin_only_at_catalog(&cp.at_catalog);
        if builtin_only && !had_slash {
            ws.suggestion_sync.1.set(Some(fp));
            return false;
        }
        if had_slash {
            cp.slash_catalog.clear();
            cp.catalog_sync_fp = None;
        }
        if !builtin_only {
            cp.at_catalog = builtin_at_items().0;
        }
        refresh_after_catalog_change(cp);
        ws.suggestion_sync
            .1
            .set(Some(at_sync_fingerprint(ws, false)));
        return true;
    }
    let no_roster = ws
        .live
        .cached_fleet_roster
        .as_ref()
        .is_none_or(|r| r.agents.is_empty())
        && ws.workspace.agents.is_empty();
    if no_roster && is_builtin_only_at_catalog(&ws.workspace.composer.at_catalog) {
        ws.suggestion_sync.1.set(Some(fp));
        return false;
    }
    let (mut next_at, mut seen_at) = builtin_at_items();
    if let Some(roster) = ws.live.cached_fleet_roster.as_ref()
        && !roster.agents.is_empty()
    {
        for entry in &roster.agents {
            let handle = if entry.handle.trim().is_empty() {
                entry.profile.as_str()
            } else {
                entry.handle.as_str()
            };
            let desc = entry.explicit_display_name().or(entry.title.as_deref());
            push_agent(&mut next_at, &mut seen_at, handle, desc);
        }
    } else if !ws.workspace.agents.is_empty() {
        let has_hermes = ws
            .workspace
            .agents
            .iter()
            .any(|a| a.card.profile.trim().eq_ignore_ascii_case("hermes"));
        for agent in &ws.workspace.agents {
            let profile = agent.card.profile.trim();
            let handle = if profile.eq_ignore_ascii_case("default") && !has_hermes {
                "hermes"
            } else {
                profile
            };
            push_agent(
                &mut next_at,
                &mut seen_at,
                handle,
                Some(agent.card.display_name.as_str()),
            );
        }
    } else {
        for existing in &ws.workspace.composer.at_catalog {
            if existing.kind == CompletionKind::Agent
                && seen_at.insert(existing.insert.to_ascii_lowercase())
            {
                next_at.push(existing.clone());
            }
        }
    }
    let cp = &mut ws.workspace.composer;
    let changed = if cp.at_catalog != next_at {
        cp.at_catalog = next_at;
        refresh_after_catalog_change(cp);
        true
    } else {
        false
    };
    let next_fp = if changed {
        at_sync_fingerprint(ws, is_connected)
    } else {
        fp
    };
    ws.suggestion_sync.1.set(Some(next_fp));
    changed
}

/// Accepts completion `idx` (or the selected item) at `completion_range` / `completion_cursor`,
/// updates `composer_input` text and caret immediately, flushes the live draft, and notifies.
pub(crate) fn accept_completion_and_sync(
    ws: &mut WingsWorkspace,
    idx: Option<usize>,
    descend: bool,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let cp = &mut ws.workspace.composer;
    let index = idx.unwrap_or(cp.completion_selected);
    let caret = cp
        .completion_range
        .as_ref()
        .map_or(cp.completion_cursor, |r| r.end);
    let next = if descend {
        cp.descend_completion_at(index)
    } else {
        cp.accept_completion_at(index, caret)
    };
    let Some(next_caret) = next else {
        return false;
    };
    cp.pending_completion_caret = None;
    let next_text = cp.text.clone();
    ws.composer_input.update(cx, |input, cx| {
        input.set_completion_open(false);
        input.set_text_with_caret(next_text, next_caret, cx);
    });
    ws.flush_live_draft(cx);
    // A command's options, or what is inside a folder, come right after it.
    crate::completion_lookup::edited(ws, cx);
    let _ = ws.workspace.composer.refresh_completions(next_caret);
    super::sync_composer_input_suggestion(ws, cx);
    cx.notify();
    true
}

/// Syncs `completion_open` and any completion-accepted draft text and caret onto `input`.
pub(crate) fn sync_input_completion(
    composer_text: &str,
    pending_caret: Option<usize>,
    was_open: bool,
    is_open: bool,
    input: &mut ComposerInput,
    cx: &mut Context<ComposerInput>,
) {
    input.set_completion_open(is_open);
    // A disappearing list (empty answer, overlay, blur) is not an edit. Only
    // explicit acceptance has a caret, and cannot replace an active preedit.
    if was_open
        && !is_open
        && input.marked_range().is_none()
        && let Some(caret) = pending_caret
    {
        if input.text() != composer_text {
            input.set_text_with_caret(composer_text.to_owned(), caret, cx);
        } else {
            input.set_cursor_offset(caret, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{
        AppContext, Context, Entity, Focusable, IntoElement, KeyDownEvent, Keystroke, Modifiers,
        PlatformInput, Render, TestAppContext, VisualTestContext, Window,
    };
    use tokio::sync::mpsc::unbounded_channel;
    use wings_composer::menus::ComposerAnchors;
    use wings_composer::model::{ComposerAction, ComposerState};
    use wings_composer::view::render_composer_with_input;
    use wings_composer::{ComposerInput, ComposerInputEvent};
    use wings_protocol::core::{Client, Phase, mentions::RosterAgent, slash::Suggestion};
    use wings_protocol::fleet_roster::{FleetAgentEntry, FleetRoster};
    use wings_ui::Theme;

    use super::*;
    use crate::globals::{ProtocolClientGlobal, register_globals};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};

    fn key_down(key: &str) -> PlatformInput {
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::none(),
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        })
    }

    #[test]
    fn project_completion_catalogs_maps_slash_rows_builtins_and_roster_agents() {
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].slash.rows = vec![
            Suggestion {
                insert: "/help".into(),
                label: "/help".into(),
                detail: "Show commands".into(),
                group: "Commands",
                kind: "command",
                opens_palette: false,
                takes_arg: false,
            },
            Suggestion {
                insert: "/deploy".into(),
                label: "/deploy".into(),
                detail: "Run deploy skill".into(),
                group: "Skills",
                kind: "skill",
                opens_palette: false,
                takes_arg: false,
            },
            Suggestion {
                insert: "/HELP".into(),
                label: "/HELP".into(),
                detail: "Duplicate".into(),
                group: "Commands",
                kind: "command",
                opens_palette: false,
                takes_arg: false,
            },
        ];
        client.roster_rows = vec![
            RosterAgent::from_name("default".into()),
            RosterAgent {
                name: "scout".into(),
                title: "Research Scout".into(),
                ..RosterAgent::default()
            },
        ];
        let mut cp = ComposerState::default();
        project_completion_catalogs(&client, &client.tabs[0], &mut cp);
        assert_eq!(cp.slash_catalog.len(), 2);
        assert_eq!(cp.slash_catalog[0].kind, CompletionKind::Command);
        assert_eq!(cp.slash_catalog[1].kind, CompletionKind::Skill);
        let at_inserts: Vec<&str> = cp.at_catalog.iter().map(|i| i.insert.as_str()).collect();
        assert_eq!(
            at_inserts,
            vec![
                "@file:", "@folder:", "@diff", "@staged", "@hermes", "@scout"
            ]
        );
        assert_eq!(
            cp.at_catalog[5].description.as_deref(),
            Some("Research Scout")
        );
    }

    struct CompletionHost {
        input: Entity<ComposerInput>,
        state: Rc<RefCell<ComposerState>>,
    }

    impl Render for CompletionHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let state = self.state.borrow().clone();
            let state_ref = Rc::clone(&self.state);
            let input_ref = self.input.clone();
            let view = cx.entity();
            render_composer_with_input(
                &state,
                Some(self.input.clone().into_any_element()),
                ComposerAnchors::default(),
                &Theme::dark(),
                move |action, _, cx| {
                    let caret = input_ref.read(cx).cursor_offset();
                    let changed = match action {
                        ComposerAction::AcceptCompletion(idx) => {
                            let next_caret =
                                state_ref.borrow_mut().accept_completion_at(idx, caret);
                            if let Some(pos) = next_caret {
                                let next = state_ref.borrow().text.clone();
                                input_ref
                                    .update(cx, |inp, cx| inp.set_text_with_caret(next, pos, cx));
                            }
                            next_caret.is_some()
                        }
                        other => state_ref.borrow_mut().apply_action(other),
                    };
                    if changed {
                        view.update(cx, |_, cx| cx.notify());
                    }
                },
            )
        }
    }

    #[gpui::test]
    fn enter_accepts_without_submit_and_up_down_recalls_prompt_history(cx: &mut TestAppContext) {
        install_test_guards();
        let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
        let state = Rc::new(RefCell::new(ComposerState {
            slash_catalog: vec![
                CompletionItem {
                    trigger: '/',
                    insert: "/model".into(),
                    label: "/model".into(),
                    description: None,
                    kind: CompletionKind::Command,
                },
                CompletionItem {
                    trigger: '/',
                    insert: "/memory".into(),
                    label: "/memory".into(),
                    description: None,
                    kind: CompletionKind::Command,
                },
            ],
            text: "/m".into(),
            ..ComposerState::default()
        }));
        state.borrow_mut().refresh_completions(2);
        let sub_ref = Rc::clone(&submitted);
        let st_ref = Rc::clone(&state);
        let win = cx.add_window(|w, cx| {
            Theme::dark().set_global(cx);
            let input = cx.new(|cx| {
                let mut inp = ComposerInput::new("Ask", false, cx);
                inp.set_text("/m", cx);
                inp.set_completion_open(true);
                inp
            });
            cx.subscribe(&input, move |_: &mut CompletionHost, inp, ev, cx| {
                if let ComposerInputEvent::Submit(text) = ev {
                    sub_ref.borrow_mut().push(text.clone());
                    inp.update(cx, |i, _| i.prompt_history_mut().push(text));
                }
            })
            .detach();
            w.activate_window();
            w.focus(&input.focus_handle(cx), cx);
            CompletionHost {
                input,
                state: st_ref,
            }
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();

        // Down selects `/memory` (index 1); Enter accepts without submitting.
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("down"), c));
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("enter"), c));
        vcx.run_until_parked();
        assert!(submitted.borrow().is_empty());
        assert_eq!(state.borrow().text, "/memory ");
        assert!(!state.borrow().completion_open);

        // Submit two prompts, then verify Up/Down recall, draft stash, and multiline guard.
        for prompt in ["alpha", "beta"] {
            win.update(&mut vcx, |h, w, cx| {
                h.input.update(cx, |i, cx| {
                    i.set_completion_open(false);
                    i.set_text(prompt, cx);
                });
                w.focus(&h.input.focus_handle(cx), cx);
            })
            .expect("set prompt");
            let _ = vcx.update(|w, c| w.dispatch_event(key_down("enter"), c));
        }
        win.update(&mut vcx, |h, _, cx| {
            h.input.update(cx, |i, cx| i.set_text("wip", cx));
        })
        .expect("set wip");
        vcx.run_until_parked();
        let read = |v: &VisualTestContext| {
            win.read_with(v, |h, cx| h.input.read(cx).text().to_owned())
                .expect("read")
        };
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("up"), c));
        assert_eq!(read(&vcx), "beta");
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("up"), c));
        assert_eq!(read(&vcx), "alpha");
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("down"), c));
        assert_eq!(read(&vcx), "beta");
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("down"), c));
        assert_eq!(read(&vcx), "wip");
        assert_eq!(submitted.borrow().as_slice(), &["alpha", "beta"]);

        win.update(&mut vcx, |h, _, cx| {
            h.input.update(cx, |i, cx| i.set_text("line1\nline2", cx));
        })
        .expect("set multiline");
        let _ = vcx.update(|w, c| w.dispatch_event(key_down("up"), c));
        assert_eq!(read(&vcx), "line1\nline2");
    }

    #[gpui::test]
    fn sync_completion_catalogs_populates_fleet_roster_and_builtins(cx: &mut TestAppContext) {
        install_test_guards();
        let (tx, _rx) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(ProtocolClientGlobal(Client::new(tx)));
        });
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, _, _| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.live.cached_fleet_roster = Some(FleetRoster {
                agents: vec![FleetAgentEntry {
                    profile: "ops".into(),
                    handle: "ops".into(),
                    display_name: Some("Ops Bot".into()),
                    ..FleetAgentEntry::default()
                }],
                ..FleetRoster::default()
            });
            assert!(sync_completion_catalogs(ws));
            let inserts: Vec<&str> = ws
                .workspace
                .composer
                .at_catalog
                .iter()
                .map(|i| i.insert.as_str())
                .collect();
            assert_eq!(
                inserts,
                vec!["@file:", "@folder:", "@diff", "@staged", "@ops"]
            );
            // Repeated sync with unchanged inputs is a no-op (no Vec reallocation).
            let ptr = ws.workspace.composer.at_catalog.as_ptr();
            assert!(!sync_completion_catalogs(ws));
            assert_eq!(ws.workspace.composer.at_catalog.as_ptr(), ptr);
        })
        .expect("sync catalogs");
    }

    #[gpui::test]
    fn disconnected_noop_closed_refresh_and_accept_completion_sync_caret(cx: &mut TestAppContext) {
        install_test_guards();
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].slash.rows = vec![Suggestion {
            insert: "/help".into(),
            label: "/help".into(),
            detail: "Get unstuck".into(),
            group: "Skills",
            kind: "skill",
            opens_palette: false,
            takes_arg: false,
        }];
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(ProtocolClientGlobal(client));
        });
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, _, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            let caret = "hello /he".len();
            ws.workspace.composer.text = "hello /he world".into();
            ws.composer_input.update(cx, |i, cx| {
                i.set_text_with_caret("hello /he world", caret, cx)
            });
            assert!(!ws.workspace.composer.refresh_completions(caret));
            assert!(!ws.workspace.composer.completion_open);

            // A closed list stays closed until something is typed; repeat is a no-op.
            {
                let c = &cx.global::<ProtocolClientGlobal>().0;
                project_completion_catalogs(c, &c.tabs[0], &mut ws.workspace.composer);
            }
            assert!(!ws.workspace.composer.completion_open);
            assert!(ws.workspace.composer.refresh_completions(caret));
            let s_ptr = ws.workspace.composer.slash_catalog.as_ptr();
            let a_ptr = ws.workspace.composer.at_catalog.as_ptr();
            {
                let c = &cx.global::<ProtocolClientGlobal>().0;
                project_completion_catalogs(c, &c.tabs[0], &mut ws.workspace.composer);
            }
            assert_eq!(ws.workspace.composer.slash_catalog.as_ptr(), s_ptr);
            assert_eq!(ws.workspace.composer.at_catalog.as_ptr(), a_ptr);

            // Accepting mid-text syncs input text + exact caret and clears pending caret.
            assert!(accept_completion_and_sync(ws, None, false, cx));
            let expected = "hello /help ".len();
            assert_eq!(ws.workspace.composer.text, "hello /help world");
            assert_eq!(ws.workspace.composer.pending_completion_caret, None);
            let inp = ws.composer_input.read(cx);
            assert_eq!(inp.text(), "hello /help world");
            assert_eq!(inp.cursor_offset(), expected);

            // Disconnected normalizes to built-ins + empty slash once, then returns early.
            ws.connection_mode = ConnectionMode::Disconnected;
            ws.workspace.composer.at_catalog.push(CompletionItem {
                trigger: '@',
                insert: "@ops".into(),
                label: "@ops".into(),
                description: None,
                kind: CompletionKind::Agent,
            });
            assert!(sync_completion_catalogs(ws));
            assert!(ws.workspace.composer.slash_catalog.is_empty());
            assert_eq!(
                ws.workspace.composer.at_catalog.len(),
                BUILTIN_AT_REFS.len()
            );
            let b_ptr = ws.workspace.composer.at_catalog.as_ptr();
            assert!(!sync_completion_catalogs(ws));
            assert_eq!(ws.workspace.composer.at_catalog.as_ptr(), b_ptr);
        })
        .expect("verify sync and accept");
    }
}
