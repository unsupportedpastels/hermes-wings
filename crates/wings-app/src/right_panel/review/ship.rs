//! Commit, push, and pull request bar under the changed files.

use gpui::{
    AnyElement, App, AppContext, Div, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder,
};
use serde_json::json;
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::spinner;
use wings_ui::scale::px;

use super::super::freshness::Stale;
use super::super::view::action_button;
use super::super::{Cx, Ws, state, warn};
use super::api::{self, ShipInfo};
use super::refresh as refresh_list;
use super::run_project_job;
use crate::globals::ProtocolClientGlobal;
use crate::workspace_actions::browser_pane;

/// The message being written and what the bar is doing.
#[derive(Default)]
pub(super) struct ShipState {
    input: Option<(Entity<ComposerInput>, Subscription)>,
    info: ShipInfo,
    busy: bool,
    /// Identifies the message being drafted; stopping forgets it.
    drafting: Option<(u64, String)>,
    draft_seq: u64,
}

impl ShipState {
    pub(super) fn retire_pending(&mut self) {
        self.busy = false;
        self.drafting = None;
    }

    pub(super) fn text<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        self.input.as_ref().map(|(i, _)| i.read(cx).text())
    }

    pub(super) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        use gpui::Focusable;
        self.input
            .as_ref()
            .is_some_and(|(i, _)| i.focus_handle(cx).is_focused(window))
    }

    #[cfg(test)]
    pub(super) fn is_drafting(&self) -> bool {
        self.drafting.is_some()
    }
}

#[cfg(test)]
pub(super) fn set_message(ws: &mut Ws, text: &str, cx: &mut Cx<'_>) {
    let input = state(ws).review.ship.input.as_ref().map(|(i, _)| i.clone());
    let text = text.to_owned();
    input
        .expect("field")
        .update(cx, |i, cx| i.set_text(text, cx));
}

#[cfg(test)]
pub(super) fn focus_input(ws: &Ws, window: &mut Window, cx: &mut App) {
    use gpui::Focusable;
    if let Some((input, _)) = &ws.browser_pane.tools.review.ship.input {
        window.focus(&input.focus_handle(cx), cx);
    }
}

/// Creates the message field on first use.
pub(super) fn prepare(ws: &mut Ws, draft: Option<String>, window: &mut Window, cx: &mut Cx<'_>) {
    let key = if cfg!(target_os = "macos") {
        "⌘↵"
    } else {
        "Ctrl+Enter"
    };
    let hint = format!("{} ({key})", s::STATUS_STACK_CODING_COMMIT);
    let input = cx.new(|cx| {
        let mut input = ComposerInput::new(hint, false, cx);
        if let Some(text) = draft {
            input.set_text(text, cx);
        }
        input
    });
    let events = cx.subscribe_in(&input, window, |ws, input, event, window, cx| match event {
        // Enter starts a new line; only the shortcut commits.
        ComposerInputEvent::Submit(_) => input.update(cx, |input, cx| {
            input.insert_undoable("\n", Some(window), cx);
        }),
        ComposerInputEvent::Queue(_) => {
            let push = state(ws).saved.review.push;
            commit(ws, push, cx);
        }
        ComposerInputEvent::Changed(_) => cx.notify(),
        _ => {}
    });
    state(ws).review.ship.input = Some((input, events));
}

pub(super) fn message(ws: &Ws, cx: &App) -> String {
    ws.browser_pane
        .tools
        .review
        .ship
        .text(cx)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn repo(ws: &Ws) -> Option<String> {
    ws.browser_pane.tools.review.repo.clone().flatten()
}

/// Looks up the branch's pull request.
pub(super) fn refresh(ws: &mut Ws, cx: &mut Cx<'_>) {
    let now = cx.background_executor().now();
    let review = &mut state(ws).review;
    let Some(cwd) = review.cwd.clone() else {
        return;
    };
    review.ship_at = Some(now);
    let known = review.repo.clone().flatten();
    run_project_job(
        ws,
        cx,
        move |t| {
            known
                .or_else(|| api::repo(t, &cwd))
                .map(|r| api::ship_info(t, &r))
                .unwrap_or_default()
        },
        |ws, info, _| state(ws).review.ship.info = info,
    );
}

/// Commits the listed changes, then pushes when `push` is set.
pub(super) fn commit(ws: &mut Ws, push: bool, cx: &mut Cx<'_>) {
    let text = message(ws, cx);
    let panel = &ws.browser_pane.tools;
    let blocked = panel.review.ship.busy || panel.review.files.is_empty() || !panel.editable();
    let Some(repo) = repo(ws).filter(|_| !blocked && !text.is_empty()) else {
        return;
    };
    let submitted = panel.review.ship.text(cx).unwrap_or_default().to_owned();
    let sent = run_project_job(
        ws,
        cx,
        move |t| api::commit(t, &repo, &text, push),
        move |ws, result, cx| {
            state(ws).review.ship.busy = false;
            match result {
                Ok(()) => {
                    if let Some((input, _)) = &state(ws).review.ship.input
                        && input.read(cx).text() == submitted
                    {
                        input.clone().update(cx, |i, cx| i.clear(cx));
                    }
                }
                Err(e) => warn(ws, s::STATUS_STACK_CODING_COMMIT, Some(&e), cx),
            }
            state(ws).fresh.mark_files(&Stale {
                git: true,
                ..Stale::default()
            });
            refresh_list(ws, cx);
            refresh(ws, cx);
        },
    );
    state(ws).review.ship.busy = sent;
    cx.notify();
}

fn open_or_create_pr(ws: &mut Ws, cx: &mut Cx<'_>) {
    let ship = &state(ws).review.ship;
    if ship.busy || !ship.info.ready {
        return;
    }
    if let Some(url) = ship.info.url.clone() {
        return browser_pane::open_external(ws, &url, cx);
    }
    let Some(repo) = repo(ws) else { return };
    let sent = run_project_job(
        ws,
        cx,
        move |t| api::create_pr(t, &repo),
        |ws, result, cx| {
            state(ws).review.ship.busy = false;
            match result {
                Ok(Some(url)) => browser_pane::open_external(ws, &url, cx),
                Ok(None) => {}
                Err(e) => warn(ws, s::STATUS_STACK_CODING_CREATE_PR, Some(&e), cx),
            }
            refresh(ws, cx);
        },
    );
    state(ws).review.ship.busy = sent;
    cx.notify();
}

/// Drafts a message from the pending diff, or stops the draft in progress.
pub(super) fn draft_message(ws: &mut Ws, cx: &mut Cx<'_>) {
    cx.notify();
    if state(ws).review.ship.drafting.take().is_some() {
        return;
    }
    let Some(repo) = repo(ws) else { return };
    let ship = &mut state(ws).review.ship;
    ship.draft_seq += 1;
    let seq = ship.draft_seq;
    let before = ship.text(cx).unwrap_or_default().to_owned();
    let session = ws.workspace.active_session_id.clone();
    let sent = run_project_job(
        ws,
        cx,
        move |t| api::commit_context(t, &repo),
        move |ws, context, cx| match context {
            Ok((diff, recent))
                if !diff.trim().is_empty() && ws.workspace.active_session_id == session =>
            {
                ask_for_message(ws, seq, diff, recent, cx);
            }
            Ok(_) => finish_draft(ws, seq, Ok(String::new()), cx),
            Err(e) => finish_draft(ws, seq, Err(e), cx),
        },
    );
    state(ws).review.ship.drafting = sent.then_some((seq, before));
}

fn ask_for_message(ws: &mut Ws, seq: u64, diff: String, recent: String, cx: &mut Cx<'_>) {
    if !matches!(state(ws).review.ship.drafting, Some((id, _)) if id == seq) {
        return;
    }
    let serial = state(ws).review.serial;
    let scope = ws.browser_pane.tools.scope().cloned();
    let Some(profile) = scope.as_ref().map(|c| c.profile.clone()) else {
        return;
    };
    let params = json!({
        "session_id": ws.workspace.active_session_id,
        "template": "commit_message",
        "temperature": 0.8,
        "variables": { "avoid": message(ws, cx), "diff": diff, "recent_commits": recent },
    });
    use gpui::BorrowAppContext;
    let reply = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        g.0.agent_rpc(Some(&profile), "llm.oneshot", params)
    });
    cx.spawn(async move |weak, cx| {
        let answer = reply.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update(cx, |ws, cx| {
            if serial == state(ws).review.serial
                && scope
                    .as_ref()
                    .zip(ws.browser_pane.tools.scope())
                    .is_some_and(|(start, current)| start.same_project_binding(current))
            {
                let text = answer.map(|v| v["text"].as_str().unwrap_or_default().to_owned());
                finish_draft(ws, seq, text, cx);
            }
        });
    })
    .detach();
}

pub(super) fn finish_draft(ws: &mut Ws, seq: u64, text: Result<String, String>, cx: &mut Cx<'_>) {
    let ship = &mut state(ws).review.ship;
    let Some((_, before)) = ship.drafting.take_if(|(id, _)| *id == seq) else {
        return;
    };
    cx.notify();
    if ship.text(cx) != Some(before.as_str()) {
        return;
    }
    match text {
        Ok(text) if !text.trim().is_empty() => {
            if let Some((input, _)) = &ship.input {
                let text = text.trim().to_owned();
                input.clone().update(cx, |i, cx| i.set_text(text, cx));
            }
        }
        Ok(_) => {}
        Err(e) => {
            let title = s::STATUS_STACK_CODING_GENERATE_COMMIT_MESSAGE;
            warn(ws, title, Some(&e), cx);
        }
    }
}

/// Hands the work to the chat's agent. A message already being written is kept, with the request
/// added after it for the user to send. When a group chat is open, routes to its visible composer
/// (or refuses with a toast if locked) rather than submitting the hidden 1:1 draft behind it.
pub(crate) fn hand_to_agent(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let prompt = s::STATUS_STACK_CODING_AGENT_SHIP_PROMPT;
    if ws.group_chats.active_room.is_some() {
        let _ = ws.insert_block(prompt, window, cx);
        return;
    }
    let composer = &ws.workspace.composer;
    let empty = composer.attachments.is_empty()
        && composer.text.trim().is_empty()
        && ws.composer_input.read(cx).text().trim().is_empty();
    if empty {
        ws.workspace.composer.text = prompt.to_owned();
        ws.sync_composer_input(cx);
        ws.submit_composer_draft(cx);
    } else {
        ws.insert_reference(prompt, window, cx);
    }
}

pub(super) fn render(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Option<Div> {
    let panel = &ws.browser_pane.tools;
    let note = |text| {
        div()
            .flex_none()
            .px(px(12.0))
            .py(px(8.0))
            .text_center()
            .text_size(px(fs::PORTAL_TYPE_META_SIZE))
            .text_color(theme.text_tertiary())
            .child(text)
    };
    if !panel.editable() {
        return Some(note(s::STATUS_STACK_CODING_READ_ONLY_SCOPE));
    }
    let serial = panel.review.serial;
    let ship = &panel.review.ship;
    let (input, _) = ship.input.as_ref()?;
    if panel.review.files.is_empty() {
        return None;
    }
    let ready = !ship.busy && !message(ws, cx).is_empty();
    let field = div()
        .debug_selector(|| "review-message".to_owned())
        .w_full()
        .flex()
        .items_start()
        .gap(px(4.0))
        .px(px(8.0))
        .py(px(6.0))
        .max_h(px(160.0))
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(theme.border_field())
        .child(div().flex_1().min_w_0().child(input.clone()))
        .child(render_draft_button(ship.drafting.is_some(), theme, cx));
    let commits = div()
        .flex()
        .gap(px(6.0))
        .child(commit_button(
            "review-commit",
            s::STATUS_STACK_CODING_COMMIT,
            false,
            ready,
            ws,
            cx,
        ))
        .child(commit_button(
            "review-commit-push",
            s::STATUS_STACK_CODING_COMMIT_AND_PUSH,
            true,
            ready,
            ws,
            cx,
        ));
    let tip = if !ship.info.ready {
        s::STATUS_STACK_CODING_GH_MISSING
    } else if ship.info.url.is_some() {
        s::STATUS_STACK_CODING_OPEN_PR
    } else {
        s::STATUS_STACK_CODING_CREATE_PR
    };
    let pr = div()
        .when(!ship.info.ready || ship.busy, |el| {
            el.opacity(theme.opacity_disabled())
        })
        .child(action_button(
            "review-pr",
            Icon::GitPullRequestPx,
            tip,
            false,
            theme,
            cx,
            super::guard(serial, |ws, _, cx| open_or_create_pr(ws, cx)),
        ));
    let weak = cx.weak_entity();
    let hover = theme.text_primary();
    let agent = div()
        .id("review-agent-ship")
        .debug_selector(|| "review-agent-ship".to_owned())
        .flex_1()
        .text_center()
        .cursor_pointer()
        .underline()
        .text_size(px(fs::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_tertiary())
        .hover(move |st| st.text_color(hover))
        .child(s::STATUS_STACK_CODING_AGENT_SHIP)
        .on_click(move |_, window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if super::current(ws, serial, cx) {
                    hand_to_agent(ws, window, cx)
                }
            });
        });
    Some(
        div()
            .debug_selector(|| "review-ship".to_owned())
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(12.0))
            .border_t_1()
            .border_color(theme.border_hairline())
            .child(field)
            .child(commits)
            .child(
                div()
                    .flex()
                    .items_center()
                    .when(panel.review.turn.is_none(), |row| row.child(agent))
                    .child(pr),
            ),
    )
}

fn render_draft_button(drafting: bool, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let label = if drafting {
        s::STATUS_STACK_CODING_STOP_GENERATING
    } else {
        s::STATUS_STACK_CODING_GENERATE_COMMIT_MESSAGE
    };
    let glyph = if drafting {
        Icon::StopSolid
    } else {
        Icon::Sparkle
    };
    div()
        .flex()
        .items_center()
        .when(drafting, |el| {
            el.child(spinner(12.0, theme.text_tertiary()))
        })
        .child(action_button(
            "review-draft-message",
            glyph,
            label,
            drafting,
            theme,
            cx,
            |ws, _, cx| draft_message(ws, cx),
        ))
        .into_any_element()
}

fn commit_button(
    id: &'static str,
    label: &'static str,
    push: bool,
    ready: bool,
    ws: &Ws,
    cx: &Cx<'_>,
) -> AnyElement {
    let theme = crate::secondary_fallback::resolve_theme_with_skin(ws.theme, &ws.skin);
    let serial = ws.browser_pane.tools.review.serial;
    let preferred = ws.browser_pane.tools.saved.review.push == push;
    let variant = if preferred {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    };
    let weak = cx.weak_entity();
    button(id, label, variant, ButtonSize::Sm, &theme)
        .debug_selector(move || id.to_owned())
        .flex_1()
        .justify_center()
        .when(!ready, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(ready, |el| {
            el.on_click(move |_, _, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    if !super::current(ws, serial, cx) {
                        return;
                    }
                    // The last choice becomes what the shortcut does.
                    state(ws).saved.review.push = push;
                    super::super::schedule_save(ws, cx);
                    commit(ws, push, cx);
                });
            })
        })
        .into_any_element()
}
