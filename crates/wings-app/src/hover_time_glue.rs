//! Shared wall-clock hover-timestamp and sidebar tooltip glue matching Desktop's
//! `components/assistant-ui/thread/timestamp.ts` and `message-hover-time.tsx`.

use std::sync::atomic::{AtomicI64, Ordering};

static FIXTURE_REF_MS: AtomicI64 = AtomicI64::new(0);

/// Sets the fixed reference clock (in Unix seconds) for fixture-mode tooltips (`0` = live wall clock).
pub(crate) fn set_fixture_reference_epoch_s(epoch_s: i64) {
    FIXTURE_REF_MS.store(epoch_s.max(0).saturating_mul(1_000), Ordering::Relaxed);
}

fn tooltip_now_ms() -> i64 {
    let fixed = FIXTURE_REF_MS.load(Ordering::Relaxed);
    if fixed > 0 {
        fixed
    } else {
        wings_platform::local_time::now()
            .timestamp()
            .as_millisecond()
    }
}

/// Formats a message's hover-revealed wall-clock label (`"3:27 PM"`, `"Yesterday, 11:59 PM"`, `"Dec 16, 11:59 PM"`).
pub(crate) fn format_msg_hover_time(target_ms: Option<i64>, ref_epoch_s: i64) -> Option<String> {
    let ms = target_ms.filter(|&m| m > 0)?;
    let now_ms = if ref_epoch_s > 0 {
        ref_epoch_s.saturating_mul(1_000)
    } else {
        wings_platform::local_time::now()
            .timestamp()
            .as_millisecond()
    };
    let text = wings_platform::local_time::format_message_timestamp(ms, now_ms, false);
    (!text.is_empty()).then_some(text)
}

/// Registers lazy tooltip formatters for transcript hover times and sidebar session ages.
pub(crate) fn register_time_formatters() {
    wings_transcript::set_hover_time_detail_formatter(|ms| {
        wings_platform::local_time::format_hover_time_detail(ms, tooltip_now_ms())
    });
    wings_sidebar::set_time_tooltip_formatter(|ms| {
        wings_platform::local_time::format_message_timestamp(ms, tooltip_now_ms(), true)
    });
}

/// Reads `completed_at` or `metadata.custom.timelineCompletedAt` from a fixture message JSON object.
pub(crate) fn fixture_completed_ms(msg: &serde_json::Value) -> Option<i64> {
    msg["completed_at"]
        .as_f64()
        .or_else(|| msg["metadata"]["custom"]["timelineCompletedAt"].as_f64())
        .and_then(crate::fixture_parse::epoch_ms_of)
}

/// Syncs fixture reference clock and per-message `ReadAloud` facts after selecting a fixture chat.
pub(crate) fn activate_transcript(
    ws: &mut crate::fixture_loader::LoadedWorkspace,
    title: String,
    messages: Vec<wings_transcript::model::TranscriptMessage>,
) {
    (ws.transcript.session_title, ws.transcript.messages) = (title, messages.into());
    set_fixture_reference_epoch_s(ws.reference_epoch_s);
    ws.transcript.prompt_ui.can_read = true;
    ws.transcript.refresh_facts();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use std::path::Path;
    use wings_protocol::core::Chat;
    use wings_transcript::model::MessageRole;
    use wings_transcript::turn_facts::ReadAloud;

    #[test]
    fn select_session_enables_read_aloud_on_settled_assistant_messages() {
        let fixture = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/golden-state.json"
        ));
        let mut ws = LoadedWorkspace::load_from_path(fixture).expect("load golden fixture");
        ws.select_session(Some("chat-unread-top"), None);
        let asst = ws
            .transcript
            .messages
            .iter()
            .find(|m| m.role == MessageRole::Assistant && !m.content.trim().is_empty())
            .expect("assistant message");
        assert_eq!(asst.facts.read_aloud, ReadAloud::Ready);
        assert!(asst.timestamp.as_deref().is_some_and(|t| !t.ends_with('m')));
    }

    #[test]
    fn projection_prefers_completed_at_over_created_at_and_clears_when_display_timestamps_on() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = wings_protocol::core::Client::new(tx);
        let mut chat = Chat::default();
        let i = chat.push("assistant", "Done".into());
        chat.rows[i].created_at_ms = Some(1_797_550_000_000);
        chat.rows[i].completed_at_ms = Some(1_797_551_940_000);
        let mut durable = std::collections::HashMap::new();
        let mut msgs = Vec::new();
        crate::live_project_rows::project_rows_onto(
            &chat.rows,
            0,
            1_797_552_000,
            &mut msgs,
            &mut durable,
        );
        assert_eq!(msgs[0].completed_at_ms, Some(1_797_551_940_000));
        assert_eq!(
            msgs[0].timestamp,
            format_msg_hover_time(Some(1_797_551_940_000), 1_797_552_000)
        );
        assert_ne!(
            msgs[0].timestamp,
            format_msg_hover_time(Some(1_797_550_000_000), 1_797_552_000)
        );
        client.display_timestamps = true;
        crate::approval_glue::display::apply(&client, &chat.rows, &mut msgs);
        assert_eq!(msgs[0].timestamp, None);
    }
}
