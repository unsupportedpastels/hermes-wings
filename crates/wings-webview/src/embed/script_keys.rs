//! Tells the native window when the keyboard settings page is recording a shortcut.
//!
//! The page calls `setF12ShortcutActive(true)` when it starts recording, and also while
//! any shortcut uses F12. In the second case the recorder's keycap decides.

pub(super) const RECORDER_JS: &str = r###"// `null` so a reloaded page also clears a recording its predecessor left behind.
var recorderReported = null;
function reportRecorder(on) {
  if (on === recorderReported) { return; }
  recorderReported = on;
  bridgeCall("wingsShortcutRecorder", [on]).catch(function () {});
}
function recorderVisible() {
  return !!document.querySelector('[data-slot="kbd"][data-variant="capturing"]');
}
function f12Bound() {
  try { return (localStorage.getItem("hermes.desktop.keybinds") || "").indexOf("f12") !== -1; }
  catch (_) { return false; }
}
hermesDesktop.setF12ShortcutActive = function (active) {
  if (!active) { reportRecorder(false); return; }
  if (!f12Bound()) { reportRecorder(true); return; }
  setTimeout(function () { reportRecorder(recorderVisible()); }, 0);
};"###;

/// Bridge method sent by [`RECORDER_JS`] with one boolean argument.
pub const RECORDER_METHOD: &str = "wingsShortcutRecorder";
