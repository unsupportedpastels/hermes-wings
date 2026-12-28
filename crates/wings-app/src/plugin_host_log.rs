//! What the app log says about desktop plugins.
//!
//! Only facts the app itself knows go in: which plugins there are, whether they are on and why,
//! and what became of their page. What plugins print is left out, as it can hold anything.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::App;
use serde_json::Value;
use wings_platform::app_log;

use super::store::Record;
use super::{get, with};
use crate::live_bridge::os_denied;
use crate::runtime::sanitize_error_message;

/// A plugin is reported once its state has settled; loading passes through "off".
const SETTLE: Duration = Duration::from_secs(1);
const MAX_LINE_CHARS: usize = 400;

#[cfg(test)]
thread_local! {
    pub(super) static LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Adds a line to the app log, off the UI thread.
pub(super) fn write(line: &str, cx: &App) {
    let line = sanitize_error_message(line, &[]);
    let line: String = line.chars().take(MAX_LINE_CHARS).collect();
    let line = format!("[plugins] {line}");
    #[cfg(test)]
    LINES.with_borrow_mut(|lines| lines.push(line.clone()));
    let Some(dir) = app_log::config_dir().filter(|_| !os_denied()) else {
        return;
    };
    let save = async move { drop(app_log::append_line_in(&dir, &line)) };
    cx.background_executor().spawn(save).detach();
}

fn describe(record: &Record, choice: Option<bool>) -> String {
    let id = &record.id;
    match (record.status.as_str(), choice) {
        ("error", _) => {
            let error = record.error.as_deref().unwrap_or("unknown error");
            format!("{id} did not load: {error}")
        }
        ("disabled", Some(false)) => format!("{id} is off: switched off by the user"),
        ("disabled", _) if record.packaged => {
            format!("{id} is off: installed, not switched on yet")
        }
        ("disabled", _) => format!("{id} is off by its own default"),
        (_, Some(true)) => format!("{id} is on: switched on by the user"),
        _ => format!("{id} is on: no choice was made and it is on by default"),
    }
}

/// Reports what changed about the plugins since the last report, a moment from now.
pub(super) fn inventory_soon(cx: &mut App) {
    if with(cx, |host| std::mem::replace(&mut host.report_due, true)) {
        return;
    }
    let timer = cx.background_executor().timer(SETTLE);
    cx.spawn(async move |cx| {
        timer.await;
        cx.update(report);
    })
    .detach();
}

fn report(cx: &mut App) {
    with(cx, |host| host.report_due = false);
    let Some(host) = get(cx).filter(|h| h.is_running()) else {
        return;
    };
    let choice = |id: &str| host.sent_decisions.get(id).and_then(Value::as_bool);
    let now: BTreeMap<_, _> = host
        .inventory
        .iter()
        .map(|r| (r.id.clone(), describe(r, choice(&r.id))))
        .collect();
    let changed = now
        .iter()
        .filter(|(id, line)| host.reported.get(*id) != Some(*line));
    let mut lines: Vec<_> = changed.map(|(_, line)| line.clone()).collect();
    let gone = host.reported.keys().filter(|id| !now.contains_key(*id));
    lines.extend(gone.map(|id| format!("{id} was removed")));
    with(cx, |host| host.reported = now);
    for line in lines {
        write(&line, cx);
    }
}
