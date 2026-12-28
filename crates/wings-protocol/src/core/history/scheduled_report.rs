//! Reads the two texts a scheduled job's report arrives as. It decides how the row looks only: the
//! stored text, its role and what the model sees stay as they are.

/// A scheduled job's report, split into what is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduledReport<'a> {
    pub title: &'a str,
    /// Markdown written by the job.
    pub body: &'a str,
    /// Run details of a manual run, folded below the report.
    pub diagnostics: Option<&'a str>,
}

impl<'a> ScheduledReport<'a> {
    /// The line saying the report reached no target. A run can succeed and still fail to deliver.
    pub fn delivery_failure(&self) -> Option<&'a str> {
        self.diagnostics?
            .lines()
            .find(|l| l.starts_with("Delivery target: ") && l.contains("delivery FAILED:"))
    }
}

/// A report delivered into the chat: `[Cron delivery: <title>]`, then the body.
pub fn delivery(text: &str, has_attachments: bool) -> Option<ScheduledReport<'_>> {
    let rest = text.strip_prefix("[Cron delivery: ")?;
    let (head, body) = rest.split_once('\n').unwrap_or((rest, ""));
    let title = head.strip_suffix('\r').unwrap_or(head).strip_suffix(']')?;
    (!title.is_empty() && (!body.is_empty() || has_attachments)).then_some(ScheduledReport {
        title,
        body,
        diagnostics: None,
    })
}

/// The result part of a successful manual run. Failed runs and batches stay plain notices.
pub(in crate::core) fn manual_run_text(raw: &str) -> Option<&str> {
    let result = if raw.starts_with("[ASYNC DELEGATION COMPLETE") {
        after_line(raw, "--- RESULT ---")?.1
    } else {
        raw
    };
    manual_run(result).map(|_| result)
}

/// Splits the text kept by [`manual_run_text`].
pub fn manual_run(result: &str) -> Option<ScheduledReport<'_>> {
    let mut lines = result.lines();
    let head = lines.next()?.strip_prefix("Cron job '")?;
    let (title, id) = head
        .strip_suffix(") finished its manual run.")?
        .rsplit_once("' (")?;
    if title.is_empty() || id.is_empty() || lines.next()? != "Result: ok" {
        return None;
    }
    let (diagnostics, output) = after_line(result, "--- JOB OUTPUT ---")?;
    let body = super::machine_notice::strip_transcript_footer(output).trim();
    (!body.is_empty()).then_some(ScheduledReport {
        title,
        body,
        diagnostics: Some(diagnostics.trim()),
    })
}

/// The text before and after the first line that is exactly `marker`.
fn after_line<'a>(text: &'a str, marker: &str) -> Option<(&'a str, &'a str)> {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == marker {
            return Some((&text[..at], &text[at + line.len()..]));
        }
        at += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "Cron job 'Daily brief' (job-1) finished its manual run.\nResult: ok\nDelivery target: slack delivery FAILED: no channel\n--- JOB OUTPUT ---\n# Brief\n\n- one\n\nFull live transcript (complete tool/assistant trace): /srv/t.jsonl\n";

    #[test]
    fn a_successful_manual_run_splits_into_title_body_and_details() {
        let wrapped = format!("[ASYNC DELEGATION COMPLETE — d1]\nPreamble\n--- RESULT ---\n{RUN}");
        for raw in [RUN, wrapped.as_str()] {
            let text = manual_run_text(raw).unwrap();
            let report = manual_run(text).unwrap();
            assert_eq!(
                (report.title, report.body),
                ("Daily brief", "# Brief\n\n- one")
            );
            assert_eq!(
                report.delivery_failure(),
                Some("Delivery target: slack delivery FAILED: no channel")
            );
        }
        let failed = RUN.replace("Result: ok", "Result: error");
        assert_eq!(manual_run_text(&failed), None);
    }

    #[test]
    fn a_delivery_needs_its_exact_prefix_and_something_to_show() {
        let report = delivery("[Cron delivery: Weather]\r\n**Sunny**", false).unwrap();
        assert_eq!((report.title, report.body), ("Weather", "**Sunny**"));
        assert!(delivery("[Cron delivery: Weather]", true).is_some());
        for text in [
            "[Cron delivery: Weather]",
            "see [Cron delivery: Weather]\nx",
            "[Cron delivery: Weather] x\ny",
        ] {
            assert_eq!(delivery(text, false), None, "{text}");
        }
    }
}
