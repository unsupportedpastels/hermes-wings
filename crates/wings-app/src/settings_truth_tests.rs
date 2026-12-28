//! Every setting Hermes Desktop's pages offer, and what makes it work in Wings.
//!
//! A setting that is shown must be read by native code, be the page's or the gateway's own
//! business, or be hidden. What is still open stands in the table with the reason.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};
use wings_webview::embed::hides_setting as is_hidden;

use crate::prefs::prefs_aux::prefs_shared::{
    ALLOWED_SHARED_UI_PREF_KEYS, seed_snapshot_shared_and_status, update_shared_ui_prefs_to,
};

enum Works {
    /// Native code has this text: the key it reads or the call it answers.
    Reads(&'static str),
    /// The page or the gateway does it alone.
    Elsewhere(&'static str),
    /// The page's row is hidden, as nothing in Wings could follow it.
    Hidden,
    /// Main's page leaves the row out here: the redesign has none, or the bridge offers no call.
    NotOffered,
    /// Shown and without effect in native parts. Each needs its reason.
    Open(&'static str),
}
use Works::{Elsewhere, Hidden, NotOffered, Open, Reads};

/// `settings-manifest.ts`: view, setting, and how it works here.
const ROWS: [(&str, Works); 58] = [
    ("appearance.language", Open("native texts are English")),
    (
        "appearance.introSplash",
        Reads("hermes.desktop.intro-splash.v1"),
    ),
    (
        "appearance.modelPricing",
        Reads("hermes.desktop.model-pricing.v1"),
    ),
    ("appearance.resumeLastSession", Reads("resume_last_session")),
    ("appearance.tips", Reads("hermes.desktop.tips.rotation.v1")),
    ("appearance.tours", Reads("hermes.desktop.tours.v1")),
    ("appearance.theme", Reads("hermes-desktop-theme-v2")),
    ("appearance.uiScale", Reads("zoom.setPercent")),
    (
        "appearance.chatTextScale",
        Reads("hermes.desktop.chat-text-scale.v1"),
    ),
    ("appearance.chatFont", Reads("chat_font_family")),
    ("appearance.terminalFont", Reads("terminal_font")),
    ("appearance.simplifiedAgents", Hidden),
    (
        "appearance.interfaceMode",
        Reads("hermes.desktop.interfaceMode.v1"),
    ),
    (
        "appearance.sessionDensity",
        Reads("hermes.desktop.portalDensity.v1"),
    ),
    ("appearance.tabStrip", NotOffered),
    ("appearance.appActions", NotOffered),
    ("appearance.minimizeToTray", Reads("minimizeToTray.set")),
    (
        "appearance.translucency",
        Reads("hermes.desktop.translucency.v2"),
    ),
    ("appearance.backdrop", Reads("hermes.desktop.backdrop.v1")),
    ("appearance.fileBrowser", Hidden),
    (
        "appearance.edgeHoverReveal",
        Reads("hermes.desktop.edgeHoverReveal.v1"),
    ),
    (
        "appearance.composerAutopredict",
        Reads("hermes.desktop.composerAutopredict.v1"),
    ),
    ("appearance.composerPopout", Hidden),
    (
        "appearance.userBubble",
        Reads("hermes.desktop.user-bubble-transparency.v1"),
    ),
    (
        "appearance.textDirection",
        Reads("hermes.desktop.textDirection"),
    ),
    (
        "appearance.hideThreadTimeline",
        Reads("hermes.desktop.hideThreadTimeline"),
    ),
    ("appearance.reactions", Reads("message_reactions")),
    ("appearance.vibeHearts", NotOffered),
    (
        "appearance.toolView",
        Reads("hermes.desktop.toolView.technical"),
    ),
    (
        "appearance.hideCodeDiffs",
        Reads("hermes.desktop.toolView.hideCodeDiffs"),
    ),
    (
        "appearance.reasoningCollapsed",
        Reads("hermes.desktop.reasoning.collapsedByDefault"),
    ),
    ("appearance.embeds", Reads("hermes.desktop.embed-mode")),
    (
        "appearance.readingWidth",
        Reads("hermes.desktop.portalReadingWidth.v1"),
    ),
    (
        "appearance.sidebarStyle",
        Reads("hermes.desktop.portalSidebarStyle.v1"),
    ),
    (
        "appearance.artwork",
        Reads("hermes.desktop.portalArtwork.v1"),
    ),
    ("appearance.pet", Hidden),
    ("chat.attachmentSize", Reads("defaultMaxMb")),
    ("advanced.keepAwake", Reads("setKeepAwake")),
    ("advanced.disableF12", Reads("setDisableF12")),
    ("advanced.quickEntry", Reads("quickEntry.setSettings")),
    (
        "advanced.quickEntryShortcut",
        Reads("quickEntry.setSettings"),
    ),
    ("keybinds.hudModifier", NotOffered),
    ("keybinds.screenshot", NotOffered),
    (
        "notifications.enableAll",
        Reads("hermes:native-notifications"),
    ),
    ("notifications.kinds", Reads("hermes:native-notifications")),
    ("notifications.browserPermission", NotOffered),
    (
        "notifications.phonePresence",
        Elsewhere("saved and used by the gateway"),
    ),
    (
        "notifications.muteSounds",
        Reads("hermes.desktop.hapticsMuted"),
    ),
    (
        "notifications.completionSound",
        Reads("hermes.desktop.completionSoundVariantId"),
    ),
    (
        "notifications.completionSoundVolume",
        Reads("hermes.desktop.completionSoundVolume"),
    ),
    (
        "sessions.autoArchive",
        Elsewhere("saved and used by the gateway"),
    ),
    ("gateway.connectionMode", Reads("applyConnectionConfig")),
    (
        "gateway.keychainEncryption",
        Reads("setSecretStorageEncryption"),
    ),
    ("gateway.diagnostics", Reads("getRecentLogs")),
    ("gateway.gatewayAutostart", Reads("gatewayService.set")),
    ("system.gatewayAutostart", Reads("gatewayService.set")),
    (
        "about.updates",
        Elsewhere("refused with a reason the page shows"),
    ),
    ("voice.readAloud", Reads("hermes.desktop.autoSpeakReplies")),
];

/// Config fields native code acts on (`SECTIONS` in `constants.ts`).
const FIELDS_READ: [(&str, &str); 10] = [
    ("voice.voice_chat_mode", "voice-live/status"),
    ("display.show_reasoning", "show_reasoning"),
    ("stt.enabled", "stt_enabled"),
    ("voice.max_recording_seconds", "max_recording_seconds"),
    ("voice.auto_tts", "voice.auto_tts"),
    ("voice.concise_responses", "voice_turn"),
    ("voice.instructions", "voice_turn"),
    ("desktop.repo_scan_enabled", "repo_scan_enabled"),
    ("desktop.repo_scan_roots", "repo_scan_roots"),
    ("desktop.repo_scan_exclude_paths", "repo_scan_exclude_paths"),
];

/// Config fields whose row is hidden: Wings cannot call OpenAI's live engine, and makes no direct
/// provider calls.
const FIELDS_HIDDEN: &str = "\
    voice.gpt_live.model voice.gpt_live.voice voice.gpt_live.instructions voice.client_direct";

/// Config fields the page saves to the gateway, which is the one to act on them. Hermes Desktop's
/// own code has no part in them either.
const FIELDS_OF_THE_GATEWAY: &str = "\
    voice.greeting voice.grok_live.model voice.grok_live.voice \
    voice.grok_live.instructions voice.gemini_live.model voice.gemini_live.voice \
    voice.gemini_live.instructions voice.gemini_live.google_search \
    voice.gemini_live.turn_detection voice.elevenlabs_live.model voice.elevenlabs_live.voice \
    voice.elevenlabs_live.instructions \
    model_context_length fallback_providers delegation.model delegation.provider \
    delegation.max_iterations delegation.max_concurrent_children \
    delegation.child_timeout_seconds delegation.reasoning_effort display.personality timezone \
    agent.image_input_mode terminal.cwd code_execution.mode terminal.persistent_shell \
    terminal.env_passthrough file_read_max_chars approvals.mode approvals.timeout \
    approvals.mcp_reload_confirm command_allowlist security.redact_secrets \
    security.allow_private_urls checkpoints.enabled browser.use_real_profile \
    browser.allow_private_urls browser.auto_local_for_private_urls memory.memory_enabled \
    memory.user_profile_enabled memory.memory_char_limit memory.user_char_limit memory.provider \
    context.engine compression.enabled compression.threshold compression.codex_gpt55_autoraise \
    compression.target_ratio compression.protect_last_n auxiliary.compression.timeout \
    tts.provider stt.echo_transcripts stt.provider stt.language stt.streaming tts.edge.voice \
    tts.openai.model tts.openai.voice tts.elevenlabs.voice_id tts.elevenlabs.model_id \
    tts.xai.voice_id tts.xai.language tts.xai.speed tts.xai.auto_speech_tags \
    tts.xai.optimize_streaming_latency tts.xai.sample_rate tts.xai.bit_rate tts.minimax.model \
    tts.minimax.voice_id tts.mistral.model tts.mistral.voice_id tts.gemini.model \
    tts.gemini.voice tts.neutts.model tts.neutts.device tts.kittentts.model tts.kittentts.voice \
    tts.piper.voice tts.deepinfra.model tts.deepinfra.voice stt.local.model stt.local.language \
    stt.openai.model stt.openai.streaming_model stt.groq.model stt.mistral.model stt.xai.model \
    stt.deepinfra.model stt.gemini.model stt.gemini.mode stt.elevenlabs.model_id \
    stt.elevenlabs.language_code stt.elevenlabs.tag_audio_events stt.elevenlabs.diarize toolsets \
    terminal.backend terminal.timeout terminal.docker_image terminal.singularity_image \
    terminal.modal_image terminal.daytona_image tool_output.max_bytes tool_output.max_lines \
    tool_output.max_line_length checkpoints.max_snapshots agent.max_turns agent.api_max_retries \
    agent.service_tier agent.tool_use_enforcement updates.non_interactive_local_changes";

/// Shared choices no native code reads, and why that is right or what is missing.
const KEYS_WITHOUT_A_READER: [(&str, &str); 22] = [
    ("hermes-onboarding-skipped-v1", "first run of the page"),
    (
        "hermes.desktop.agentsGroupedByWorkspace",
        "sidebar grouping: no native reader yet",
    ),
    (
        "hermes.desktop.capabilities.catalogCardView",
        "the page's own list",
    ),
    (
        "hermes.desktop.composerPopout.enabled",
        "hidden: the message box stays docked",
    ),
    (
        "hermes.desktop.composerPopout.gesturesEnabled",
        "hidden: the message box stays docked",
    ),
    (
        "hermes.desktop.files.showIgnored",
        "Files keeps it per project in wings-right-panel.json",
    ),
    (
        "hermes.desktop.layoutPresets.v2",
        "pane layouts of the page's shell",
    ),
    (
        "hermes.desktop.panesFlipped",
        "pane layouts of the page's shell",
    ),
    (
        "hermes.desktop.profileColors",
        "agent rail: no native reader yet",
    ),
    (
        "hermes.desktop.profileOrder",
        "agent rail: no native reader yet",
    ),
    (
        "hermes.desktop.profileRailVisible",
        "agent rail: no native reader yet",
    ),
    (
        "hermes.desktop.sessionListDensity",
        "classic interface only",
    ),
    (
        "hermes.desktop.sessionOrder.manual",
        "sidebar order: no native reader yet",
    ),
    (
        "hermes.desktop.sidebarAgentsGrouped.allProfiles",
        "sidebar grouping: no native reader yet",
    ),
    (
        "hermes.desktop.sidebarCardRows",
        "sidebar rows: no native reader yet",
    ),
    (
        "hermes.desktop.sidebarGrouping",
        "sidebar grouping: no native reader yet",
    ),
    (
        "hermes.desktop.sidebarGrouping.allProfiles",
        "sidebar grouping: no native reader yet",
    ),
    (
        "hermes.desktop.sidebarRowMeta",
        "sidebar rows: no native reader yet",
    ),
    (
        "hermes.desktop.sidebarShowAllSessions",
        "sidebar rows: no native reader yet",
    ),
    (
        "hermes.desktop.statusbarOrder.v1",
        "the bar's items cannot be reordered yet",
    ),
    ("hermes.desktop.tabStripDefault", "classic interface only"),
    (
        "hermes.desktop.titlebarAppActions",
        "classic interface only",
    ),
];

/// Files that only list, store or pass on keys. Finding a key there does not count.
const NOT_READERS: [&str; 3] = [
    "prefs_shared.rs",
    "plugin_host_app.rs",
    "bridge_push_glue.rs",
];

/// The text of all native code without tests.
fn native_code() -> String {
    fn walk(dir: &Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).expect("source folder").flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                walk(&path, out);
            } else if name.ends_with(".rs")
                && !name.contains("test")
                && !NOT_READERS.contains(&name.as_str())
            {
                let text = std::fs::read_to_string(&path).expect("source file");
                let code = text.split("#[cfg(test)]\nmod tests {").next();
                out.push_str(code.unwrap_or_default());
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates");
    let mut out = String::new();
    for name in [
        "wings-app",
        "wings-protocol",
        "wings-sidebar",
        "wings-transcript",
    ] {
        walk(&crates.join(name).join("src"), &mut out);
    }
    out
}

#[test]
fn every_setting_shown_has_something_that_follows_it() {
    let code = native_code();
    let mut wrong = Vec::new();
    for (id, works) in &ROWS {
        let ok = match works {
            Reads(text) => code.contains(text) && !is_hidden(id),
            Hidden => is_hidden(id),
            Elsewhere(why) | Open(why) => !why.is_empty() && !is_hidden(id),
            NotOffered => true,
        };
        if !ok {
            wrong.push(*id);
        }
    }
    for (id, text) in FIELDS_READ {
        if !code.contains(text) || is_hidden(id) {
            wrong.push(id);
        }
    }
    wrong.extend(FIELDS_HIDDEN.split_whitespace().filter(|id| !is_hidden(id)));
    wrong.extend(
        FIELDS_OF_THE_GATEWAY
            .split_whitespace()
            .filter(|id| is_hidden(id)),
    );
    assert!(
        wrong.is_empty(),
        "shown without effect, or hidden for nothing: {wrong:?}"
    );

    let ids = ROWS.iter().map(|(id, _)| *id);
    assert_eq!(ids.collect::<BTreeSet<_>>().len(), ROWS.len());
    let fields = FIELDS_READ.iter().map(|(id, _)| *id);
    let fields = fields.chain(FIELDS_HIDDEN.split_whitespace());
    let fields: Vec<_> = fields
        .chain(FIELDS_OF_THE_GATEWAY.split_whitespace())
        .collect();
    assert_eq!(fields.iter().collect::<BTreeSet<_>>().len(), fields.len());
    assert_eq!(fields.len(), 124, "the fields of main's SECTIONS");
}

#[test]
fn every_saved_choice_is_read_or_has_its_reason() {
    let code = native_code();
    for key in ALLOWED_SHARED_UI_PREF_KEYS {
        let read = code.contains(&format!("\"{key}\""));
        let excused = KEYS_WITHOUT_A_READER.iter().any(|(k, _)| k == key);
        assert!(read || excused, "{key} is saved and nothing reads it");
        assert!(
            !(read && excused),
            "{key} is read now: take it off the list"
        );
    }
    for (key, why) in KEYS_WITHOUT_A_READER {
        assert!(ALLOWED_SHARED_UI_PREF_KEYS.contains(&key), "{key}");
        assert!(!why.is_empty(), "{key}");
    }
}

#[test]
fn every_saved_choice_is_there_again_after_a_restart() {
    let dir = std::env::temp_dir().join(format!("wings-settings-{}", std::process::id()));
    let path = dir.join("wings-prefs.json");
    for key in ALLOWED_SHARED_UI_PREF_KEYS {
        let change = [((*key).to_owned(), Some("kept".to_owned()))].into();
        assert!(
            update_shared_ui_prefs_to(&path, &change).expect("saved"),
            "{key}"
        );
    }
    // What a page gets when it is opened by the next start.
    let mut page = json!({ "values": {} });
    seed_snapshot_shared_and_status(&mut page, Some(&path));
    let _ = std::fs::remove_dir_all(&dir);
    for key in ALLOWED_SHARED_UI_PREF_KEYS {
        // Themes are checked and rewritten on their way in.
        if *key != crate::theme_glue::USER_THEMES_PREF_KEY {
            assert_eq!(page["values"][*key], Value::from("kept"), "{key}");
        }
    }
}

/// The command palette leads to the rows the page shows, and to no other.
#[test]
fn the_palette_lists_no_hidden_setting() {
    let shown = |id: &str| crate::palette::rows::is_shown(id);
    let hidden = ROWS.iter().filter(|(_, works)| matches!(works, Hidden));
    for (id, _) in hidden {
        assert!(!shown(&format!("setting:{id}")), "{id}");
    }
    for id in FIELDS_HIDDEN.split_whitespace() {
        assert!(!shown(id), "{id}");
    }
    assert!(shown("setting:appearance.theme") && shown("model_context_length"));
}
