//! Finds the Python of the installed Hermes, which mints the local gateway's tickets on Windows.
//!
//! Mirrors `ticketRuntimeFor` in `apps/desktop/electron/local-gateway-python.ts` and
//! `launcherInstallRoot` in `updater-process.ts`.

use super::{CLEARED_ENV, LocalBackendCandidate, LocalBackendManager, ProcessSpec};
use std::path::{Path, PathBuf};
use std::time::Duration;
use wings_protocol::local_gateway::TicketRuntime;

const LAUNCHER_TIMEOUT: Duration = Duration::from_secs(30);

fn ask(
    manager: &LocalBackendManager,
    launcher: &str,
    root: Option<&Path>,
    flag: &str,
) -> Result<String, String> {
    let out = manager.run_tracked(&ProcessSpec {
        command: launcher.to_owned(),
        args: vec![flag.to_owned()],
        cwd: root.map(Path::to_path_buf),
        env: Vec::new(),
        env_remove: CLEARED_ENV.map(str::to_owned).to_vec(),
        timeout: LAUNCHER_TIMEOUT,
    })?;
    Ok(if out.code == 0 {
        out.stdout
    } else {
        String::new()
    })
}

/// Asks the launcher, which alone knows which Python its installation uses.
pub(crate) fn ticket_runtime(
    manager: &LocalBackendManager,
    candidate: &LocalBackendCandidate,
) -> Result<TicketRuntime, String> {
    let (launcher, root) = match candidate {
        LocalBackendCandidate::Python { python, root } => {
            return Ok(TicketRuntime {
                python: python.clone(),
                root: root.clone(),
            });
        }
        LocalBackendCandidate::Command { command, root } => (command, root.clone()),
    };
    let root = match root {
        Some(root) => Some(root),
        None => ask(manager, launcher, None, "--version")?
            .lines()
            .find_map(|line| line.trim().strip_prefix("Install directory:"))
            .map(|root| PathBuf::from(root.trim())),
    };
    let command = ask(
        manager,
        launcher,
        root.as_deref(),
        "--print-runtime-command",
    )?;
    let command: Vec<String> = serde_json::from_str(command.trim()).unwrap_or_default();
    let python = command.into_iter().next().map(PathBuf::from);
    python
        .filter(|python| python.is_absolute())
        .zip(root.filter(|root| root.is_absolute()))
        .map(|(python, root)| TicketRuntime { python, root })
        .ok_or_else(|| {
            "Hermes did not say which Python it uses. Update Hermes, then retry.".to_owned()
        })
}
