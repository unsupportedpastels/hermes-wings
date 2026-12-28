//! Desktop's `prompts.*` copy that names a site, an address or a password manager.

use crate::generated::function_signature;

/// Two templates the generator records without their text (`i18n/en.ts:5222`,
/// `i18n/redesign/en.ts:950`).
const SAVE_TITLE: &str = "Save your {name} login?";
const CODE_DESC: &str = "{name} is asking for a one-time code (text message, email or authenticator app). Enter it here and the agent types it into the page; the model never sees it.";

/// `desktop.modelSwitchConfirmTitle` (`i18n/en.ts:5313`).
const MODEL_SWITCH_TITLE: &str = "Switch to {name}?";
/// `shell.modelMenu.signInExpired` (`i18n/en_model_menu.ts:46`).
const SIGN_IN_EXPIRED: [&str; 2] = ["{name} sign-in expired", "Sign-in expired"];

/// `assistant.approval.device.askTitle` (`i18n/en_assistant.ts`), also for an agent whose name
/// the gateway left out.
const DEVICE_ASK_TITLE: &str = "Let {agent} on {machine} use this computer?";
const DEVICE_ASK_UNNAMED: &str = "Let an agent on {machine} use this computer?";
/// Desktop says nothing when an agent becomes allowed.
const DEVICE_ALLOWED: &str = "{agent} on {machine} can now use this computer";
const DEVICE_ALLOWED_UNNAMED: &str = "An agent on {machine} can now use this computer";
/// Desktop's advice names Git for Windows on every system.
pub const DEVICE_NO_BASH: &str =
    "Bash is needed to run commands here. Install it, then restart Hermes.";

/// The code field's placeholder (`components/prompt-overlays.tsx:566`).
pub const VAULT_CODE_PLACEHOLDER: &str = "123 456";

/// The buttons of a tour card, as driver.js labels them.
pub const TOUR_NEXT: &str = "Next →";
pub const TOUR_PREVIOUS: &str = "← Previous";
pub const TOUR_DONE: &str = "Done";

pub fn tour_progress(at: usize, count: usize) -> String {
    format!("{at} of {count}")
}

pub fn device_ask_title(agent: Option<&str>, machine: &str) -> String {
    let template = agent.map_or(DEVICE_ASK_UNNAMED, |_| DEVICE_ASK_TITLE);
    fill_device(template, agent, machine)
}

pub fn device_allowed(agent: Option<&str>, machine: &str) -> String {
    let template = agent.map_or(DEVICE_ALLOWED_UNNAMED, |_| DEVICE_ALLOWED);
    fill_device(template, agent, machine)
}

/// A name that looks like a slot stays as it is.
fn fill_device(template: &str, agent: Option<&str>, machine: &str) -> String {
    let parts = template.split("{machine}");
    let parts = parts.map(|part| part.replace("{agent}", agent.unwrap_or_default()));
    parts.collect::<Vec<_>>().join(machine)
}

fn fill(key: &str, slot: &str, value: &str) -> String {
    let template = function_signature(key)
        .and_then(|s| s.split_once("=> "))
        .map_or("", |(_, body)| body);
    // One pass over the template: a value that contains the slot stays as it is.
    template.split(slot).collect::<Vec<_>>().join(value)
}

pub fn vault_unlock_title(name: &str) -> String {
    fill("prompts.vaultUnlockTitle", "{name}", name)
}

pub fn vault_unlock_desc(name: &str) -> String {
    fill("prompts.vaultUnlockDesc", "{name}", name)
}

pub fn vault_save_title(site: &str) -> String {
    SAVE_TITLE.replace("{name}", site)
}

pub fn vault_save_desc(origin: &str) -> String {
    fill("prompts.vaultSaveDesc", "{origin}", origin)
}

pub fn vault_code_title(site: &str) -> String {
    fill("prompts.vaultCodeTitle", "{site}", site)
}

pub fn vault_code_desc(site: &str) -> String {
    CODE_DESC.replace("{name}", site)
}

pub fn model_switch_title(model: &str) -> String {
    if model.trim().is_empty() {
        return crate::generated::strings::DESKTOP_MODEL_SWITCH_CONFIRM_TITLE_FALLBACK.to_owned();
    }
    MODEL_SWITCH_TITLE.replace("{name}", model)
}

pub fn sign_in_expired(provider: &str) -> String {
    let [named, unnamed] = SIGN_IN_EXPIRED;
    if provider.is_empty() {
        unnamed.to_owned()
    } else {
        named.replace("{name}", provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_switch_copy_names_its_subject_or_falls_back() {
        assert_eq!(model_switch_title("m-900k"), "Switch to m-900k?");
        assert_eq!(model_switch_title(" "), "Switch models?");
        assert_eq!(sign_in_expired("Codex"), "Codex sign-in expired");
        assert_eq!(sign_in_expired(""), "Sign-in expired");
    }

    #[test]
    fn the_device_question_names_who_asks_even_with_odd_names() {
        let title = device_ask_title(Some("{machine}"), "{agent}");
        assert_eq!(title, "Let {machine} on {agent} use this computer?");
        let unnamed = device_ask_title(None, "lab");
        assert_eq!(unnamed, "Let an agent on lab use this computer?");
        let allowed = device_allowed(Some("{machine}"), "lab");
        assert_eq!(allowed, "{machine} on lab can now use this computer");
    }

    #[test]
    fn every_prompt_names_its_subject_and_leaves_no_slot() {
        assert_eq!(vault_unlock_title("Bitwarden"), "Unlock Bitwarden");
        assert_eq!(vault_save_title("a.example"), "Save your a.example login?");
        assert_eq!(
            vault_code_title("a.example"),
            "Verification code for a.example"
        );
        for text in [
            vault_unlock_desc("{name}x"),
            vault_save_desc("{name}x"),
            vault_code_desc("{name}x"),
        ] {
            assert!(text.contains("{name}x") && text.len() > 60, "{text}");
            assert!(!text.replace("{name}x", "").contains('{'), "{text}");
        }
    }
}
