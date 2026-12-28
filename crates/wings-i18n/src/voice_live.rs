//! Texts of a live voice call. The generated catalog keeps only the names of those that Desktop
//! builds in code, and none for what Wings alone has to say.

use crate::generated::strings as s;

/// The name of a live engine, by its `voice_chat_mode` value.
pub fn engine(mode: &str) -> &'static str {
    match mode {
        "gpt-live" => s::COMPOSER_VOICE_ENGINE_LIVE_SHORT,
        "grok-live" => s::COMPOSER_VOICE_ENGINE_GROK_LIVE_SHORT,
        "gemini-live" => s::COMPOSER_VOICE_ENGINE_GEMINI_LIVE_SHORT,
        _ => s::COMPOSER_VOICE_ENGINE_ELEVEN_LABS_LIVE_SHORT,
    }
}

pub const USE_NORMAL: &str = "Use normal voice";
pub const NEEDS_SCREEN: &str = "Hermes needs an answer from you on the screen.";
pub const LONG_COMMAND_NEEDS_SCREEN: &str =
    "Hermes wants to run a long command. Look at it on the screen to answer.";
pub const COMMAND_NEEDS_SCREEN: &str = "Hermes wants to run a command with multiple lines or special formatting. Look at it on the screen to answer.";
pub const ENDED_IDLE: &str = "The live voice chat ended after 5 minutes of silence.";

pub fn could_not_start(engine: &str) -> String {
    format!("{engine} could not start")
}
pub fn not_supported(engine: &str) -> String {
    format!(
        "Hermes Wings cannot run {engine} yet. Pick another live voice in Settings, or use normal voice for this conversation."
    )
}
pub fn auto_not_supported(engine: &str, next: &str) -> String {
    format!("Hermes Wings cannot run {engine} yet, so Auto is using {next} for this call.")
}
pub fn auto_fallback(engine: &str, vendor: &str, next: &str) -> String {
    format!(
        "{engine} didn't start with your {vendor} account, so Auto is using {next} for this call."
    )
}
pub fn auth_quota(engine: &str, account: &str, vendor: &str) -> String {
    format!(
        "Your {account} voice allowance is used up, so this {engine} call runs on your {vendor} API key (billed per minute)."
    )
}
pub fn auth_refused(engine: &str, account: &str, vendor: &str) -> String {
    format!(
        "Your {account} plan refused {engine}, so this call runs on your {vendor} API key (billed per minute)."
    )
}
pub fn auth_to_nous(engine: &str, from: &str) -> String {
    format!(
        "Your {from} couldn't take this {engine} call, so it runs on your Nous credits (billed per second)."
    )
}
pub fn ask_approval(what: &str) -> String {
    format!("Hermes wants to {what}. Should it go ahead? Say yes or no.")
}
pub fn ask_choices(question: &str, list: &str) -> String {
    format!("{question} Your options: {list}.")
}
pub fn use_folder(path: &str) -> String {
    format!("use the folder {path}")
}
pub fn reach_site(name: &str) -> String {
    format!("reach {name}")
}
pub fn run_command(command: &str) -> String {
    format!("run {command}")
}
