//! Caches derived composer history-ghost entries across `ComposerInput` swaps and blank-draft
//! clears while leaving freshly opened blank drafts unscanned.
//!
//! Credential-shape filtering (`has_credential_shape`) runs lazily inside
//! `wings_composer::history_ghost::suggest_from_history` only on candidates whose line matches
//! the typed prefix, covering both session and shared history without blocking the first key.

use std::sync::Arc;

use super::slash_at_glue::trimmed_user_messages;
use crate::workspace::WingsWorkspace;

#[cfg(test)]
std::thread_local! {
    static GHOST_DERIVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_derive_count() -> usize {
    GHOST_DERIVES.with(|c| c.replace(0))
}

#[derive(Clone, Debug, Default)]
pub(super) struct GhostCacheEntry {
    pub(super) populated: bool,
    pub(super) messages_rev: u64,
    pub(super) session_len: usize,
    pub(super) entries: Arc<[String]>,
    pub(super) shared_stamp: Option<(u64, u64)>,
    pub(super) is_live: bool,
    pub(super) connection_id: String,
    pub(super) profile: String,
}

fn populated_matches(
    g: &GhostCacheEntry,
    ws: &WingsWorkspace,
    shared_stamp: Option<(u64, u64)>,
) -> bool {
    if !g.populated
        || g.is_live != ws.is_live_mode()
        || g.shared_stamp != shared_stamp
        || g.connection_id != ws.workspace.connection_id
        || g.profile != ws.workspace.active_profile
    {
        return false;
    }
    let messages = &ws.workspace.transcript.messages;
    let msg_rev = messages.revision();
    (msg_rev != 0 && g.messages_rev == msg_rev)
        || g.entries[..g.session_len]
            .iter()
            .map(String::as_str)
            .eq(trimmed_user_messages(messages))
}

pub(super) fn data_matches(
    prev: Option<&GhostCacheEntry>,
    ws: &WingsWorkspace,
    allow_ghost: bool,
    has_draft: bool,
    shared_stamp: Option<(u64, u64)>,
) -> bool {
    if !allow_ghost {
        return prev.is_some_and(|g| !g.populated);
    }
    if prev.is_some_and(|g| populated_matches(g, ws, shared_stamp)) {
        return true;
    }
    !has_draft && prev.is_some_and(|g| !g.populated)
}

pub(super) fn resolve(
    ws: &WingsWorkspace,
    allow_ghost: bool,
    has_draft: bool,
    ghost_data_same: bool,
    shared_stamp: Option<(u64, u64)>,
) -> GhostCacheEntry {
    if !allow_ghost {
        return GhostCacheEntry::default();
    }
    if ghost_data_same {
        return ws
            .suggestion_sync
            .0
            .borrow()
            .as_ref()
            .map(|p| p.ghost.clone())
            .unwrap_or_default();
    }
    if !has_draft {
        return GhostCacheEntry::default();
    }
    #[cfg(test)]
    GHOST_DERIVES.with(|c| c.set(c.get() + 1));
    let messages = &ws.workspace.transcript.messages;
    let shared = shared_stamp.map_or(&[][..], |_| {
        ws.live
            .prompt_history
            .entries(&ws.workspace.connection_id, &ws.workspace.active_profile)
    });
    let mut entries: Vec<String> = trimmed_user_messages(messages).map(str::to_owned).collect();
    let session_len = entries.len();
    entries.extend(shared.iter().cloned());
    GhostCacheEntry {
        populated: true,
        messages_rev: messages.revision(),
        session_len,
        entries: Arc::from(entries),
        shared_stamp,
        is_live: ws.is_live_mode(),
        connection_id: ws.workspace.connection_id.clone(),
        profile: ws.workspace.active_profile.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::sync_composer_input_suggestion;
    use super::take_derive_count;
    use crate::globals::ProtocolClientGlobal as Pcg;
    use crate::workspace_actions::session_actions::prompt_history_glue::on_phase_change_at;
    use crate::{
        ConnectionMode, LoadedWorkspace, RuntimeOptions, WingsWorkspace, install_test_guards,
    };
    use gpui::{
        BorrowAppContext, Keystroke, TestAppContext, VisualTestContext, WindowHandle, size,
    };
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::{Client, Phase};
    use wings_protocol::prompt_history::PROMPT_HISTORY_LIST_METHOD;
    use wings_transcript::model::{MessageRole, TranscriptMessage};

    fn user_msg(id: &str, text: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: id.into(),
            role: MessageRole::User,
            content: text.into(),
            ..TranscriptMessage::default()
        }
    }

    fn draw_ghost(
        win: WindowHandle<WingsWorkspace>,
        vcx: &mut VisualTestContext,
    ) -> Option<String> {
        vcx.run_until_parked();
        vcx.update(|w, app| {
            w.refresh();
            w.draw(app).clear(app);
        });
        win.read_with(vcx, |ws, cx| {
            ws.composer_input
                .read(cx)
                .history_ghost_suffix()
                .map(str::to_owned)
        })
        .unwrap()
    }

    fn press_tab(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) {
        let os = vcx.update(|_, cx| cx.platform_info().os);
        let ks = Keystroke::parse_with_os("tab", os).unwrap();
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn skips_blank_draft_and_reuses_across_composer_input_swap(cx: &mut TestAppContext) {
        install_test_guards();
        let win = cx.open_window(size(gpui::px(800.0), gpui::px(600.0)), |_, a| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                a,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.transcript.messages = (0..20)
                .map(|i| user_msg(&format!("u-{i}"), &format!("deploy release step {i}")))
                .collect();
            let _ = take_derive_count();
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 0, "blank draft must not scan prompts");

            // Typing a prefix derives once.
            ws.workspace.composer.text = "deploy release".into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("deploy release", cx));
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 1);
            let arc_before = Arc::clone(
                &ws.suggestion_sync
                    .0
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .ghost
                    .entries,
            );

            // Replacing ComposerInput with unchanged messages reuses the Arc (0 derives).
            ws.composer_input = ws
                .composer_input
                .update(cx, |i, cx| i.next_chat_input("deploy release".into(), cx));
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 0);
            assert!(Arc::ptr_eq(
                &arc_before,
                &ws.suggestion_sync
                    .0
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .ghost
                    .entries
            ));

            // Clearing the draft disables ghost while retaining derived entries while unchanged.
            ws.workspace.composer.text.clear();
            ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
            sync_composer_input_suggestion(ws, cx);
            {
                let cache = ws.suggestion_sync.0.borrow();
                let prev = cache.as_ref().unwrap();
                assert!(!prev.ghost_enabled && prev.ghost.populated);
                assert!(Arc::ptr_eq(&arc_before, &prev.ghost.entries));
            }

            // Re-typing with unchanged messages reuses retained entries (0 derives).
            ws.workspace.composer.text = "deploy".into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("deploy", cx));
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 0);

            // Disabling autopredict drops retained entries immediately.
            ws.live.composer_autopredict_disabled = true;
            sync_composer_input_suggestion(ws, cx);
            {
                let cache = ws.suggestion_sync.0.borrow();
                let prev = cache.as_ref().unwrap();
                assert!(
                    !prev.ghost_enabled && !prev.ghost.populated && prev.ghost.entries.is_empty()
                );
            }
            ws.workspace.composer.text.clear();
            ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
            ws.live.composer_autopredict_disabled = false;
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 0);
        })
        .unwrap();

        // Switching to a new chat with a blank draft drops old entries without eagerly scanning;
        // typing then derives cleanly from the new chat only.
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.composer.text.clear();
            ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
            ws.workspace.transcript.messages = vec![user_msg("o-1", "inspect gateway logs")].into();
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 0);
            assert!(
                !ws.suggestion_sync
                    .0
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .ghost
                    .populated
            );

            ws.workspace.composer.text = "inspect".into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("inspect", cx));
            sync_composer_input_suggestion(ws, cx);
            assert_eq!(take_derive_count(), 1);
            let entries = ws
                .suggestion_sync
                .0
                .borrow()
                .as_ref()
                .unwrap()
                .ghost
                .entries
                .to_vec();
            assert_eq!(entries, vec!["inspect gateway logs"]);
        })
        .unwrap();
    }

    #[gpui::test]
    fn perffix_p1_never_suggests_or_accepts_credentials_from_session_shared_or_other_agent(
        cx: &mut TestAppContext,
    ) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18649".into(),
            profile: "agent-a".into(),
            token: "synthetic".into(),
            oauth: false,
        });
        client.phase = Phase::Online;
        while rx.try_recv().is_ok() {}
        cx.update(|app| app.set_global(Pcg(client)));

        let win = cx.open_window(size(gpui::px(900.0), gpui::px(600.0)), |_, a| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                a,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let tok_a = ["sk", "proj", "0123456789abcdef0123"].join("-");
        let tok_shared = ["ghp", "0123456789abcdef0123456789abcdef0123"].join("_");
        let tok_b = ["xox", "b-0123456789-abcdef0123"].join("");
        let t0 = Instant::now();

        win.update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            ws.live.last_phase = Some(Phase::Online);
            ws.workspace.connection_id = "local".into();
            ws.workspace.active_profile = "agent-a".into();
            ws.workspace.composer.prompt_suggestion = None;
            ws.workspace.transcript.messages = vec![
                user_msg("a-safe", "deploy staging cluster"),
                user_msg("a-sec", &format!("deploy {tok_a}")),
                user_msg(
                    "a-multi",
                    &format!("deploy canary\nAuthorization: Bearer {tok_a}"),
                ),
                user_msg("a-only", "agent-a private phrase"),
            ]
            .into();
            ws.focus_composer(w, cx);
            assert_eq!(on_phase_change_at(ws, Phase::Online, t0, cx), 1);
            ws.workspace.composer.text = "deploy ".into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("deploy ", cx));
            sync_composer_input_suggestion(ws, cx);
        })
        .unwrap();

        // Populate shared history for agent-a with a credential-shaped entry + a safe fallback.
        let list_id = loop {
            if let Command::Rpc { id, method, .. } = rx.try_recv().expect("list rpc")
                && method == PROMPT_HISTORY_LIST_METHOD
            {
                break id;
            }
        };
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: list_id,
                    result: Ok(json!({
                        "entries": [format!("shared {tok_shared}"), "shared safe target"]
                    })),
                });
            });
        });
        vcx.run_until_parked();

        // 1. Session credential entries (single-line & multiline) are skipped; safe entry paints.
        assert_eq!(
            draw_ghost(win, &mut vcx).as_deref(),
            Some("staging cluster")
        );

        // 2. Shared-history credential is never suggested, painted, or accepted on Tab.
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.composer.text = "shared ".into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("shared ", cx));
            sync_composer_input_suggestion(ws, cx);
        })
        .unwrap();
        assert_eq!(draw_ghost(win, &mut vcx).as_deref(), Some("safe target"));
        win.update(&mut vcx, |ws, _, cx| {
            let pfx = "shared ghp_";
            ws.workspace.composer.text = pfx.into();
            ws.composer_input.update(cx, |i, cx| i.set_text(pfx, cx));
            sync_composer_input_suggestion(ws, cx);
        })
        .unwrap();
        assert_eq!(draw_ghost(win, &mut vcx), None);
        press_tab(win, &mut vcx);
        let text_after = win
            .read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap();
        assert!(!text_after.contains(&tok_shared));
        assert_eq!(text_after.trim_end_matches('\t'), "shared ghp_");

        // 3. Empty box, switch to agent-b (with a credential prompt), verify agent-a is dropped
        //    and agent-b's credential is never suggested or accepted on Tab.
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.composer.text.clear();
            ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
            sync_composer_input_suggestion(ws, cx);
            ws.workspace.active_profile = "agent-b".into();
            ws.workspace.transcript.messages =
                vec![user_msg("b-sec", &format!("agent-a {tok_b}"))].into();
            sync_composer_input_suggestion(ws, cx);
            assert!(
                !ws.suggestion_sync
                    .0
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .ghost
                    .populated,
                "agent switch while blank must drop prior agent's cache"
            );
            ws.workspace.composer.text = "agent-a ".into();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("agent-a ", cx));
            sync_composer_input_suggestion(ws, cx);
        })
        .unwrap();
        assert_eq!(draw_ghost(win, &mut vcx), None);
        press_tab(win, &mut vcx);
        let text_b = win
            .read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap();
        assert!(!text_b.contains(&tok_b));
        assert_eq!(text_b.trim_end_matches('\t'), "agent-a ");
    }
}
