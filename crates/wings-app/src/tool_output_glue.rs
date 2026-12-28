//! Copy and "Show all" for tool rows (`tool/tool-output-preview.tsx:60-140`).

use gpui::{BorrowAppContext, ClipboardItem, Context};
use wings_i18n::generated::strings;
use wings_protocol::core::history::OutputState;
use wings_shell::model::ToastTone;
use wings_transcript::cards::tool_copy_payload;
use wings_transcript::model::{ToolCallItem, TranscriptAction};

use crate::globals::ProtocolClientGlobal;
use crate::live_project_rows::tool_row_rules::call_of;
use crate::workspace::WingsWorkspace;

fn find<'a>(ws: &'a WingsWorkspace, id: &str) -> Option<&'a ToolCallItem> {
    let messages = &ws.workspace.transcript.messages;
    messages
        .iter()
        .flat_map(|m| &m.tool_calls)
        .find(|t| t.id == id)
}

/// Runs a copy or "Show all" action on the tool row it names.
pub(crate) fn handle(
    ws: &mut WingsWorkspace,
    action: TranscriptAction,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        TranscriptAction::ShowFullOutput(id) => {
            if find(ws, &id).is_some_and(|t| t.output == OutputState::Whole) {
                expand_local(ws, &id, cx);
            } else {
                load(ws, &id, cx);
            }
        }
        TranscriptAction::CopyToolOutput(id) => {
            if find(ws, &id).is_some_and(|t| t.output == OutputState::Whole) {
                copy(ws, &id, cx);
            } else {
                // Copying the preview would report success for a cut output.
                ws.live.subagent_polls.copy_when_loaded = Some(id.clone());
                load(ws, &id, cx);
            }
        }
        _ => {}
    }
}

fn copy(ws: &mut WingsWorkspace, id: &str, cx: &mut Context<WingsWorkspace>) {
    if let Some((_, text)) = find(ws, id).and_then(tool_copy_payload) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        ws.push_toast(strings::COMMON_COPIED, None, ToastTone::Success);
        cx.notify();
    }
}

fn expand_local(ws: &mut WingsWorkspace, id: &str, cx: &mut Context<WingsWorkspace>) {
    let changed = ws.workspace.transcript.messages.update(|msgs| {
        let mut first = None;
        for (idx, msg) in msgs.iter_mut().enumerate() {
            for tool in &mut msg.tool_calls {
                if tool.id == id && !tool.full_output {
                    tool.full_output = true;
                    first.get_or_insert(idx);
                }
            }
        }
        first
    });
    if cx.has_global::<ProtocolClientGlobal>() {
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            let client = &mut global.0;
            let Some(tab) = client.tabs.get_mut(client.selected) else {
                return;
            };
            let matches = |r: &wings_protocol::core::Row, target: &str| {
                r.tool
                    .as_ref()
                    .is_some_and(|t| t.tool_call_id.trim() == target)
                    || target.strip_prefix("row-") == Some(r.key.to_string().as_str())
            };
            let fallback = call_of(id);
            let mut touched = false;
            for row in &mut tab.chat.rows {
                if (matches(row, id) || matches(row, fallback))
                    && let Some(tool) = row.tool.as_mut()
                    && !tool.full_output
                {
                    tool.full_output = true;
                    touched = true;
                }
            }
            if touched {
                tab.chat.timeline_revision = tab.chat.timeline_revision.wrapping_add(1);
            }
        });
    }
    if changed {
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    }
}

fn load(ws: &mut WingsWorkspace, id: &str, cx: &mut Context<WingsWorkspace>) {
    if !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
        let client = &mut global.0;
        let Some(tab) = client.tabs.get(client.selected) else {
            return;
        };
        let find = |id: &str| {
            tab.rows().iter().find(|r| {
                r.tool.as_ref().is_some_and(|t| t.tool_call_id.trim() == id)
                    || id.strip_prefix("row-") == Some(r.key.to_string().as_str())
            })
        };
        let row = find(id).or_else(|| find(call_of(id)));
        if let Some(row) = row {
            let (view, content) = (tab.view_id, row.snapshot().clone());
            client.expand_history(view, &content);
        }
    });
    ws.project_client_now(cx);
    cx.notify();
}

/// Finishes a copy that was waiting for its whole output.
pub(crate) fn finish_pending_copy(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let Some(id) = ws.live.subagent_polls.copy_when_loaded.clone() else {
        return;
    };
    match find(ws, &id).map(|t| t.output) {
        Some(OutputState::Whole) => {
            ws.live.subagent_polls.copy_when_loaded = None;
            copy(ws, &id, cx);
        }
        Some(OutputState::Loading) => {}
        Some(OutputState::Clipped | OutputState::Failed) | None => {
            ws.live.subagent_polls.copy_when_loaded = None;
            let text = strings::ASSISTANT_TOOL_LOAD_FULL_OUTPUT_FAILED;
            ws.push_toast(text, None, ToastTone::Warning);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::Client;
    use wings_transcript::model::{MessageRole, TranscriptMessage};

    use super::*;
    use crate::RuntimeOptions;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::ConnectionMode;

    #[gpui::test]
    fn show_full_output_on_whole_row_expands_locally_with_zero_rpcs(cx: &mut TestAppContext) {
        let (tx, mut rx) = unbounded_channel();
        let client = Client::new(tx);
        let opts = RuntimeOptions::default();
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.transcript.messages.push(TranscriptMessage {
            id: "m1".into(),
            role: MessageRole::Assistant,
            tool_calls: vec![ToolCallItem {
                id: "call-1".into(),
                name: "terminal".into(),
                title: "Ran".into(),
                stdout: Some("x".repeat(25_000)),
                output: OutputState::Whole,
                full_output: false,
                ..ToolCallItem::default()
            }],
            ..TranscriptMessage::default()
        });
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(ProtocolClientGlobal(client));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, _, cx| {
            handle(ws, TranscriptAction::ShowFullOutput("call-1".into()), cx);
        })
        .unwrap();
        vcx.run_until_parked();
        assert!(rx.try_recv().is_err(), "whole row must not send any RPC");
        let expanded = win
            .read_with(&vcx, |ws, _| {
                ws.workspace.transcript.messages[0].tool_calls[0].full_output
            })
            .unwrap();
        assert!(expanded);
    }
}
