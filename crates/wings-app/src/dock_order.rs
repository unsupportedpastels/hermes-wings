//! The fixed dock has two arrangements per window. Only an explicit flip
//! changes the default for future windows in the same interface mode.
use super::{App, Context, Global, Ws, prefs};
use serde_json::{Map, Value};
use std::path::PathBuf;

const ORDERS: [&str; 2] = ["dock_sidebar_at_end", "dock_sidebar_at_end_simple"];

// Separate patches: a peer's full UI snapshot is not a layout gesture.
pub(crate) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    for key in ORDERS {
        if let Some(Value::Bool(value)) = prev.get(key) {
            obj.insert(key.into(), Value::Bool(*value));
        }
    }
}

struct Defaults {
    path: Option<PathBuf>,
    at_end: [bool; 2],
}
impl Global for Defaults {}

impl Defaults {
    fn load(path: Option<PathBuf>) -> Self {
        let obj = path
            .as_deref()
            .and_then(prefs::read_cached_prefs)
            .unwrap_or_default();
        let at_end = ORDERS.map(|key| obj.get(key).and_then(Value::as_bool).unwrap_or(false));
        Self { path, at_end }
    }
}

impl Default for Defaults {
    fn default() -> Self {
        Self::load(prefs::default_path())
    }
}

pub(crate) fn restore(
    shell: &mut wings_shell::model::ShellState,
    saved: bool,
    cx: &mut App,
) -> bool {
    let simple = super::is_simple(cx);
    if saved {
        shell.panes_flipped = initial(simple, cx);
    }
    simple
}

fn initial(simple: bool, cx: &mut App) -> bool {
    cx.default_global::<Defaults>().at_end[usize::from(simple)]
}

pub(super) fn follow(ws: &mut Ws, simple: bool, cx: &mut Context<Ws>) {
    if ws.dock_simple != simple && ws.options.state_preset.is_none() {
        ws.dock_simple = simple;
        ws.shell.panes_flipped = initial(simple, cx);
        cx.notify();
    }
}

pub(crate) fn flip(ws: &mut Ws, cx: &mut Context<Ws>) {
    let next = !ws.shell.panes_flipped;
    ws.shell.panes_flipped = next;
    if ws.options.state_preset.is_none() {
        let defaults = cx.default_global::<Defaults>();
        let slot = usize::from(ws.dock_simple);
        defaults.at_end[slot] = next;
        if let Some(path) = &defaults.path
            && let Err(err) = prefs::enqueue_key(path, ORDERS[slot], Some(Value::Bool(next)))
        {
            eprintln!("hermes-wings: failed to save dock order: {err}");
        }
    }
    cx.notify();
}
#[cfg(test)]
#[path = "dock_order_tests.rs"]
mod flip_tests;
