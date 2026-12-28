//! The default project folder setting, kept where new chats read it.
//!
//! One value for the app: every window and gateway connection shares it, and a change in Settings
//! applies to the next chat. Like Desktop, a folder that no longer exists counts as not set.

use std::path::Path;
use std::sync::{Arc, LazyLock, PoisonError};

use wings_protocol::core::DefaultDirectory;

use crate::prefs::{load_default_project_dir, save_default_project_dir};
use crate::upstream::bridge_ops::set_default_project_dir_with;

static SHARED: LazyLock<DefaultDirectory> = LazyLock::new(|| {
    let shared = DefaultDirectory::default();
    set(&shared, load_default_project_dir());
    shared
});

/// The folder new chats read, for a new gateway client.
pub(crate) fn shared() -> DefaultDirectory {
    Arc::clone(&SHARED)
}

/// Answers `settings.setDefaultProjectDir`.
pub(crate) fn set_from_settings(args: &[serde_json::Value]) -> serde_json::Value {
    set_default_project_dir_with(args, load_default_project_dir, save)
}

/// Saves the setting and hands it to new chats.
pub(crate) fn save(dir: Option<String>) -> bool {
    let saved = save_default_project_dir(dir.clone());
    if saved {
        set(&SHARED, dir);
    }
    saved
}

fn set(shared: &DefaultDirectory, dir: Option<String>) {
    let usable = |dir: &String| Path::new(dir).is_absolute() && Path::new(dir).is_dir();
    *shared.write().unwrap_or_else(PoisonError::into_inner) = dir.filter(usable);
}

#[cfg(test)]
mod tests {
    use wings_protocol::core::Client;

    use super::*;

    #[test]
    fn every_client_sees_a_usable_folder_and_nothing_else() {
        let shared = DefaultDirectory::default();
        let mut clients = [(); 2].map(|()| {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            Client::new(tx)
        });
        for client in &mut clients {
            client.share_default_directory(Arc::clone(&shared));
        }
        let dir = std::env::temp_dir().to_string_lossy().into_owned();
        let file = std::env::current_exe().expect("test binary");
        for (value, want) in [
            (Some(dir.clone()), Some(dir.as_str())),
            (Some("relative".to_owned()), None),
            (Some(dir.clone()), Some(dir.as_str())),
            (Some(format!("{dir}/wings-no-such-folder")), None),
            (Some(file.to_string_lossy().into_owned()), None),
            (None, None),
        ] {
            set(&shared, value);
            for client in &clients {
                assert_eq!(client.default_directory().as_deref(), want);
            }
        }
    }
}
