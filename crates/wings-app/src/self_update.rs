//! The native client updater has no gateway, agent, profile or page-supplied settings.
mod install;
mod stage;
mod step;
#[cfg(test)]
mod tests;
mod view;
pub use install::{helper, reader, recover_at_start};
use serde_json::{Value, json};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU8, Ordering},
};
pub use view::start;
pub(crate) use view::{ROUTE, open, request, sync_zoom};
#[cfg(test)]
pub(crate) use view::{checkpoint_for_test, losses_for_test, open_view_for_test, try_test_restart};
use wings_protocol::source_update::History;
use wings_shell::model::ClientUpdateState;

const COMMIT: Option<&str> = option_env!("WINGS_SOURCE_COMMIT");
const TREE: Option<&str> = option_env!("WINGS_SOURCE_TREE");
const DATE: Option<&str> = option_env!("WINGS_SOURCE_DATE");
const NEWS_NUMBER: Option<&str> = option_env!("WINGS_NEWS_NUMBER");
const PUBLIC: bool = option_env!("WINGS_PUBLIC_BUILD").is_some();

pub(super) fn installed_news_number() -> Option<u64> {
    NEWS_NUMBER.and_then(|s| s.parse().ok()).filter(|n| *n > 0)
}

/// Compile-time identity of the installed build.
#[derive(Clone, Copy, Debug)]
pub(super) struct Build<'a> {
    pub(super) commit: Option<&'a str>,
    pub(super) tree: Option<&'a str>,
    pub(super) public: bool,
}

impl Build<'static> {
    /// The only product source of installed-build identity.
    pub(super) const fn current() -> Self {
        Self {
            commit: COMMIT,
            tree: TREE,
            public: PUBLIC,
        }
    }
}

static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();
static LAST: Mutex<Value> = Mutex::new(Value::Null);
static BAR_STATE: AtomicU8 = AtomicU8::new(0);

fn encode_bar_state(state: ClientUpdateState) -> u8 {
    match state {
        ClientUpdateState::Idle => 0,
        ClientUpdateState::Updating => 1,
        ClientUpdateState::Ready => 2,
    }
}

fn bar_state() -> ClientUpdateState {
    match BAR_STATE.load(Ordering::Acquire) {
        1 => ClientUpdateState::Updating,
        2 => ClientUpdateState::Ready,
        _ => ClientUpdateState::Idle,
    }
}

pub(super) fn set_bar_state(next: ClientUpdateState) -> bool {
    let encoded = encode_bar_state(next);
    BAR_STATE.swap(encoded, Ordering::AcqRel) != encoded
}

pub(crate) fn version() -> String {
    format!(
        "{} tree {} {}",
        COMMIT.unwrap_or("unknown"),
        TREE.unwrap_or("unknown"),
        DATE.unwrap_or("unknown")
    )
}

/// Called by the asynchronous Settings bridge and the scheduled worker.
pub(crate) fn check(denied: bool) -> Value {
    let mechanism = if cfg!(windows) {
        "windows-handoff"
    } else {
        "posix-handoff"
    };
    let mut status = json!({"supported":true,"mechanism":mechanism,"branch":"main",
        "currentVersion":crate::live_project::live_project_glue::version_status::client_app_version(),"currentSha":COMMIT.unwrap_or_default(),
        "prestageSupported":false,"prestageStatus":"idle"});
    let (result, retry_at) = if denied {
        (Err("Checking is disabled in this session."), 0)
    } else {
        let mut history = HISTORY
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let res = history.check(
            COMMIT.unwrap_or_default(),
            TREE.unwrap_or_default(),
            installed_news_number(),
        );
        (res, history.retry_at())
    };
    match result {
        Ok(Value::Object(fields)) => {
            for (key, val) in fields {
                status[key] = val;
            }
            if status["behind"].is_null() && Build::current().public {
                status["message"] = json!(
                    "Could not find the installed commit in recent public history. Wings will verify the full history before building."
                );
            }
            *LAST.lock().unwrap_or_else(|p| p.into_inner()) = status.clone();
        }
        Ok(_) => unreachable!(),
        Err(message) => {
            status["error"] = json!("check-failed");
            status["message"] = json!(message);
            if retry_at > 0 {
                status["retryAt"] = json!(retry_at);
            }
        }
    }
    status
}

pub(crate) fn project(bar: &mut wings_shell::model::StatusBarModel) {
    bar.client_update_state = bar_state();
    let Ok(last) = LAST.try_lock() else { return };
    if let Some(available) = last["updateAvailable"].as_bool() {
        bar.client_update_available = available && !last["behind"].is_null();
        bar.client_update_hint = last["behind"]
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| format!("(+{n})"));
    }
}
