//! Desktop's English templates that the generator lists by signature only, because their source
//! mixes a condition or punctuation the extractor does not follow (`i18n/en.ts`).

/// `statusStack.control.actionFailed`.
pub fn control_action_failed(message: &str) -> String {
    format!("Action failed: {message}")
}

/// `statusStack.control.controlUnavailable`.
pub fn control_unavailable(message: &str) -> String {
    format!("Session controls unavailable: {message}")
}

/// `statusStack.control.removeCriterionConfirmTitle`.
pub fn remove_criterion_title(index: usize) -> String {
    format!("Remove criterion {index}?")
}

/// `statusStack.control.removeCriterionConfirmBody`.
pub fn remove_criterion_body(index: usize) -> String {
    format!("Are you sure you want to remove criterion {index}?")
}

/// `statusStack.control.gateLastExit`.
pub fn gate_last_exit(code: Option<i64>) -> String {
    code.map_or_else(|| "Pending".to_owned(), |code| format!("Exit code: {code}"))
}

/// `sidebar.projects.branchOff`, the words before the branch.
pub const BRANCH_OFF: &str = "branch off";

/// `sidebar.projects.lowDiskBody`.
pub fn low_disk_body(free: &str, need: &str) -> String {
    format!(
        "A new worktree needs {need} free on this disk and only {free} is left. Free space with \
         `hermes worktree prune --emergency`, or set `worktree_min_free_gb: 0` in config.yaml to \
         turn this check off."
    )
}

/// `composer.wakeWordHint`.
pub fn wake_word_hint(phrase: &str) -> String {
    format!("Say \"{phrase}\" to start")
}

/// `statusStack.tasksRunning`.
pub fn tasks_running(count: usize) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} task{s} running")
}

/// `composer.portalPlaceholders`.
pub fn starter_lines(agent: &str) -> Vec<String> {
    vec![
        format!("Ask {agent} anything"),
        format!("Give {agent} a task"),
        format!("Automate something with {agent}"),
    ]
}

/// `composer.announceListening`.
pub fn agent_listening(agent: &str) -> String {
    format!("{agent} is listening")
}

/// `composer.announceTalking`.
pub fn agent_talking(agent: &str) -> String {
    format!("{agent} is talking")
}

/// `composer.hermesMuted`.
pub fn agent_muted(agent: &str) -> String {
    format!("{agent} is muted")
}

/// `composer.fileAdded`.
pub fn file_added(name: &str) -> String {
    format!("{name} added")
}

/// `composer.previewLabel`.
pub fn preview_label(label: &str) -> String {
    format!("Preview {label}")
}

/// `composer.removeAttachment`.
pub fn remove_attachment(label: &str) -> String {
    format!("Remove {label}")
}

/// `composer.willSendTo`.
pub fn will_send_to(profile: &str) -> String {
    format!("Will send to {profile}")
}

/// `composer.attachTipSimple` (`i18n/en.ts:3909`).
pub fn attach_tip_simple(paste: &str) -> String {
    format!("Drag files or paste ({paste})")
}

/// `notifications.voice.speechFailed` (`i18n/en.ts:518`).
pub fn speech_failed(provider: &str) -> String {
    format!(
        "Can't speak replies: {provider} failed. Replies stay in the chat; check Settings > Voice."
    )
}

/// `notifications.voice.speechKeyRejected` (`i18n/en.ts:519`).
pub fn speech_key_rejected(provider: &str) -> String {
    format!("Can't speak replies: {provider} rejected the key. Fix it in Settings > Voice.")
}

/// `inbox.newResultsTitle` (`i18n/redesign/en.ts:8`).
pub fn inbox_new_results_title(count: usize) -> String {
    format!("{count} new routine results")
}
