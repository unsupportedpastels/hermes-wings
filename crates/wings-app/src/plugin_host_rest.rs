//! Closing the document while no plugin needs it, and replacing it to give memory back.
//!
//! A plugin that only adds a settings page has nothing to do until that page is opened. The
//! document tells when all its plugins are like that and none of them has anything going on that
//! could change it. The finding is kept with each plugin's file, and holds only while the file,
//! the saved plugin data, the settings, the gateway and the profile stay the same.
//!
//! A plugin that is switched off leaves its code and pictures in the document, so the document is
//! replaced as soon as no message, open page or half-typed text would suffer.

use std::time::Duration;

use gpui::{App, Window};
use serde_json::{Value, json};

use super::known::Report;
use super::page::Settings;
use super::store::{Quiet, Record};
use super::{Cx, get, log, review, send, state, stop, store, with};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge::{os_denied, run_off_thread};
use crate::workspace::WingsWorkspace;

/// How far the replacement of the document is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Renewal {
    #[default]
    None,
    /// Waiting until nothing would be lost.
    Due,
    /// The document was told to save.
    Asked,
}

/// Plugins that are on while no document runs.
pub(super) struct Asleep {
    context: String,
}

/// Whatever a plugin could read at its start besides its own saved data.
pub(super) fn context(ws: &WingsWorkspace, cx: &App) -> String {
    let now = state::snapshot(ws, cx);
    let parts = ["connectionId", "profile", "mode", "settings"].map(|key| &now[key]);
    json!(parts).to_string()
}

/// The document says why it has to stay, or that it need not.
pub(super) fn told(ws: &WingsWorkspace, p: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    let why = p["why"].as_array().into_iter().flatten();
    let why: Vec<_> = why.filter_map(Value::as_str).collect();
    if !why.is_empty() {
        let line = format!("the plugin page stays open for: {}", why.join(", "));
        return super::calls::log(&line, cx);
    }
    let Some(host) = get(cx).filter(|h| h.page.is_none() && !p["fresh"].is_null()) else {
        return;
    };
    let context = context(ws, cx);
    let quiet = Quiet {
        key: store::quiet_key(&context, &host.storage),
        pages: host.contributions.settings.clone(),
    };
    // Its page may have changed something this document read only at its start.
    if p["fresh"] != true && host.quiet_key.as_ref() != Some(&quiet.key) {
        return renew(window, cx);
    }
    let (records, id) = (host.inventory.clone(), host.running.as_ref().map(|r| r.id));
    cx.spawn_in(window, async move |weak, cx| {
        let files = records.clone();
        let watched = os_denied()
            || run_off_thread("wings-plugin-watch", move || store::watch_files(&files))
                .await
                .unwrap_or(false);
        let _ = weak.update(cx, |_, cx| {
            let same = get(cx).is_some_and(|h| {
                h.page.is_none() && h.inventory == records && h.running.as_ref().map(|r| r.id) == id
            });
            if watched && same {
                let report = with(cx, |h| Report {
                    records: records.clone(),
                    decisions: h.sent_decisions.clone(),
                    handlers: h.guards.values().cloned().collect(),
                    quiet: Some(quiet.clone()),
                    noticed: h.noticed.clone(),
                });
                store::save_known(report, cx);
                stop(cx);
                fall_asleep(quiet, records, context, cx);
            }
        });
    })
    .detach();
}

/// Shows the settings pages of plugins that are on, without a document.
pub(super) fn fall_asleep(quiet: Quiet, records: Vec<Record>, context: String, cx: &mut App) {
    if get(cx).is_some_and(|h| h.asleep.is_none()) {
        log::write("no plugin page: only settings pages are on", cx);
    }
    with(cx, |host| {
        host.contributions.settings = quiet.pages;
        host.quiet_key = Some(quiet.key);
        host.inventory = records;
        host.asleep = Some(Asleep { context });
        host.renewal = Renewal::None;
    });
    super::refresh_windows(cx);
}

/// Forgets what was shown for sleeping plugins. Returns whether there were any.
pub(super) fn end_sleep(cx: &mut App) -> bool {
    let slept = get(cx).is_some_and(|h| h.asleep.is_some());
    if slept {
        with(cx, |host| {
            host.asleep = None;
            host.contributions = super::contrib::Contributions::default();
            host.inventory.clear();
        });
        super::refresh_windows(cx);
    }
    slept
}

/// Holds messages and looks again.
fn look_again(window: &mut Window, cx: &mut Cx<'_>) {
    with(cx, |host| host.checking = true);
    send::pump(cx);
    review(Duration::ZERO, window, cx);
}

/// A gateway, profile or setting changed: the plugins may do more there.
pub(super) fn check_context(ws: &WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(asleep) = get(cx)
        .filter(|h| h.owned_by(cx))
        .and_then(|h| h.asleep.as_ref())
    else {
        return;
    };
    if asleep.context != context(ws, cx) {
        end_sleep(cx);
        look_again(window, cx);
    }
}

/// Starts the document again to show `page`. Returns the page when one is running already.
pub(super) fn wake_for(page: Settings, window: &mut Window, cx: &mut Cx<'_>) -> Option<Settings> {
    if get(cx).is_none_or(|h| h.asleep.is_none()) {
        return Some(page);
    }
    with(cx, |host| host.open_next = Some(page));
    look_again(window, cx);
    None
}

/// Replaces the document soon, because a plugin in it was switched off.
pub(super) fn renew_when_free(cx: &mut App) {
    with(cx, |host| host.renewal = Renewal::Due);
    try_renew(cx);
}

fn is_free(cx: &App) -> bool {
    let sending = cx.try_global::<Pcg>().is_some_and(|g| g.0.has_waiting());
    let ready = |h: &super::PluginHost| h.running.as_ref().is_some_and(|r| r.ready);
    !sending && get(cx).is_some_and(|h| h.page.is_none() && ready(h))
}

pub(super) fn try_renew(cx: &mut App) {
    if get(cx).is_some_and(|h| h.renewal == Renewal::Due) && is_free(cx) {
        with(cx, |host| {
            host.renewal = Renewal::Asked;
            host.post("leave", &Value::Null);
        });
    }
}

/// The document saved everything and may go.
pub(super) fn left(window: &mut Window, cx: &mut Cx<'_>) {
    if get(cx).is_none_or(|h| h.renewal != Renewal::Asked) {
        return;
    }
    if is_free(cx) {
        renew(window, cx);
    } else {
        with(cx, |host| host.renewal = Renewal::Due);
    }
}

fn renew(window: &mut Window, cx: &mut Cx<'_>) {
    log::write("the plugin page is replaced to free memory", cx);
    stop(cx);
    look_again(window, cx);
}

#[cfg(test)]
#[path = "plugin_host_rest_tests.rs"]
mod tests;
