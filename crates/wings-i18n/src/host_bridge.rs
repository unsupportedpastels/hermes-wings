//! English copy the native host hands to the embedded Settings pages. Cloud,
//! SSH and removal texts follow Hermes Desktop's main process, which keeps them
//! outside the generated catalog.

use crate::generated::strings as s;

pub const CLOUD_NOT_SIGNED_IN: &str = "You are not signed in to Hermes Cloud. Open Settings → Machines, choose Hermes Cloud, and sign in.";
pub const CLOUD_SESSION_EXPIRED: &str =
    "Your Hermes Cloud session has expired. Open Settings → Machines and sign in again.";
pub const CLOUD_SIGNED_OUT_WHILE_CONNECTING: &str =
    "You signed out of Hermes Cloud while connecting. Sign in again to connect.";
pub const CLOUD_ACCESS_LOST: &str = "You no longer have access to this Hermes Cloud agent. Ask an organization admin for access, or sign in to Hermes Cloud again and choose another agent.";
pub const CLOUD_AGENT_NOT_FOUND: &str = "Could not find this agent in your Hermes Cloud account. Refresh the agent list in Settings → Machines and pick it again.";
pub const CLOUD_INSECURE_URL: &str = "Hermes Cloud agents are only reachable over https.";
/// Title of the browser check before a free session (`electron/challenge-window.ts`).
pub const FREE_TIER_CHECK_TITLE: &str = "Hermes — quick check";
pub const CLOUD_UNAVAILABLE: &str = "Could not reach Hermes Cloud. Try again in a moment.";
pub const CLOUD_SIGN_IN_FAILED: &str = "Hermes Cloud sign-in did not finish. Try again.";
pub const CLOUD_STORAGE_FAILED: &str =
    "Could not save the sign-in to your system keychain. Unlock the keychain and try again.";

pub fn cloud_rate_limited(seconds: u64) -> String {
    format!("Hermes Cloud is rate-limiting agent sign-ins. Try again in {seconds} seconds.")
}

pub const UPDATES_UNSUPPORTED: &str = "Hermes Wings cannot check for updates yet. To update, install a newer build the same way you installed this one.";
pub const APP_OUT_OF_DATE: &str = "Hermes Wings is older than the Hermes it is connected to and may not work correctly. Wings cannot update itself: install a newer build the same way you installed this one.";

pub fn on_this_computer(text: &str) -> String {
    format!("On this computer: {text}")
}

pub fn on_machine(name: &str, text: &str) -> String {
    format!("On {name}: {text}")
}

pub const UNINSTALL_EXTERNAL: &str =
    "Hermes Wings cannot remove itself. Follow the steps shown in Settings.";
pub const REMOVE_WITH_PACKAGE_MANAGER: &str = "Another package manager installed Hermes Wings. Uninstall it with that package manager, the same way you installed it.";
pub const REMOVE_UNKNOWN: &str = "Quit Hermes Wings, then delete it from wherever you saved it.";

pub fn remove_mac_bundle(bundle: &str, folder: &str) -> String {
    format!("Quit the app and drag {bundle} from {folder} to the Trash.")
}
pub fn remove_app_file(path: &str) -> String {
    format!("Quit Hermes Wings, then delete the app at {path}.")
}

pub const RESTART_REMOTE: &str =
    "This machine is not on this device. Restart Hermes on that machine, then try again.";
pub const RESTART_NO_HERMES: &str =
    "Could not find the hermes command on this device. Restart Hermes yourself, then try again.";
pub const RESTART_TIMED_OUT: &str = "Hermes took too long to restart. Try again in a moment.";
pub const RESTART_FAILED: &str =
    "Hermes could not restart. Restart it from a terminal to see the reason.";
pub const BAD_PROFILE: &str = "That profile name is not valid.";
pub const BAD_READ_MAX: &str = "Enter a size in MB.";
pub const SAVE_FAILED: &str = "Could not save this setting.";
pub const BAD_LAUNCH_MODE: &str = "That startup choice is not valid.";
pub const EDIT_UNAVAILABLE: &str = "Editing is not available in this window right now.";
pub const WINDOW_OTHER_MACHINE: &str =
    "This agent is on another machine. Switch to that machine first, then open the window.";
pub const WINDOW_OFFLINE: &str = "Connect to a Hermes server first";
pub const WINDOW_FAILED: &str = "Hermes Wings could not open this chat.";
pub const ISOLATED: &str = "This action is turned off in isolated mode.";

pub const SSH_HOST_REQUIRED: &str = s::SETTINGS_GATEWAY_SSH_INCOMPLETE_HOST;
pub const SSH_BAD_HOST: &str =
    "The SSH host or user name contains characters that are not allowed.";
pub const SSH_BAD_PORT: &str = "The SSH port must be between 1 and 65535.";
pub const SSH_BAD_KEY_PATH: &str = "The SSH key path is not valid.";
pub const SSH_BAD_HERMES_PATH: &str = "The Hermes path you set is not an executable on the remote host. Check the path, or clear it to auto-detect.";
pub const SSH_NO_CLIENT: &str = "The ssh command is not available on this device.";
pub const SSH_BAD_CLIENT: &str = "desktop.ssh_path in config.yaml does not point to a program that can run. Set the full path of a working ssh.exe, or clear it.";
pub const SSH_NO_HERMES: &str = s::SETTINGS_GATEWAY_SSH_ERR_NOT_INSTALLED;
pub const SSH_UPDATE_REQUIRED: &str = s::SETTINGS_GATEWAY_SSH_ERR_UPDATE_REQUIRED;
/// Not Hermes Desktop's text, which promises Windows hosts.
pub const SSH_UNSUPPORTED: &str = "Unsupported remote platform. Hermes Wings connects to Linux and macOS hosts over SSH; it cannot connect to Windows hosts yet.";
pub const SSH_FILE_IS_REMOTE: &str =
    "This file is on the machine you are connected to over SSH, not on this device.";

pub fn ssh_timeout_ignored(key: &str) -> String {
    format!(
        "config.yaml: desktop.{key} was ignored. It takes a whole number of seconds (up to 120); keeping 15."
    )
}

/// Copy for a failed SSH test or connection, by Hermes Desktop's error kind:
/// its own text where the catalog has one, then what helps. `known` is the
/// host's name in `known_hosts`, and `detail` is `ssh`'s own output or the remote gateway's own words.
pub fn ssh_failure(kind: &str, target: &str, known: &str, detail: &str) -> String {
    // The reason in the other side's words, after ours.
    let with = |text: String| {
        if detail.is_empty() {
            text
        } else {
            format!("{text} Original error: {detail}")
        }
    };
    match kind {
        "host-required" => SSH_HOST_REQUIRED.into(),
        "bad-host" => SSH_BAD_HOST.into(),
        "bad-port" => SSH_BAD_PORT.into(),
        "bad-key-path" => SSH_BAD_KEY_PATH.into(),
        "bad-hermes-path" => SSH_BAD_HERMES_PATH.into(),
        "bad-profile" => BAD_PROFILE.into(),
        "no-client" => SSH_NO_CLIENT.into(),
        "bad-ssh-path" => SSH_BAD_CLIENT.into(),
        "hermes-not-found" => SSH_NO_HERMES.into(),
        "update-required" => SSH_UPDATE_REQUIRED.into(),
        "unsupported-platform" => SSH_UNSUPPORTED.into(),
        "host-key-changed" => format!(
            "{} This could be an attack, or the server was reinstalled. SSH refused to connect to {target}.",
            s::SETTINGS_GATEWAY_SSH_ERR_HOST_KEY.replace("<host>", known)
        ),
        "auth-failed" => with(format!(
            "{} For {target}, a key that needs a passphrase must be in the agent first (for example `ssh-add ~/.ssh/id_ed25519`). A password login needs a key instead.",
            s::SETTINGS_GATEWAY_SSH_ERR_AUTH
        )),
        "interactive-auth" => {
            s::SETTINGS_GATEWAY_SSH_ERR_INTERACTIVE_AUTH.replace("<host>", target)
        }
        "unreachable" => with(format!(
            "{} Tried {target}.",
            s::SETTINGS_GATEWAY_SSH_ERR_UNREACHABLE
        )),
        "timeout" => format!(
            "{} Tried {target}. On a slow network, raise desktop.ssh_connect_timeout in config.yaml.",
            s::SETTINGS_GATEWAY_SSH_ERR_TIMEOUT
        ),
        "port-in-use" => format!(
            "Could not open a local port for the connection to {target}. Other programs took each port that was tried. Try again."
        ),
        "gateway-silent" => format!(
            "SSH to {target} works, but Hermes did not answer through it. The SSH server may not allow port forwarding (AllowTcpForwarding)."
        ),
        "gateway-probe-indeterminate" => with(format!(
            "Could not tell whether Hermes on {target} can share its gateway. Nothing was started there. Check the SSH connection and try again."
        )),
        "gateway-attach-retry" if detail.is_empty() => {
            format!("Hermes on {target} took too long to answer. Try again.")
        }
        // The gateway's own message says what to do.
        "gateway-attach-retry" | "gateway-attach-refused" if !detail.is_empty() => {
            format!("Hermes on {target}: {detail}")
        }
        "gateway-attach-refused" => format!("Hermes on {target} refused the connection."),
        "gateway-attach-protocol" => {
            format!("Hermes on {target} listens on an address that cannot be reached over SSH.")
        }
        "gateway-changed" => with(format!("Hermes on {target} restarted while connecting.")),
        "update-in-progress" => {
            format!("Hermes on {target} is being updated. Try again when the update is done.")
        }
        "remote-lockfile-skew" => format!(
            "Another app keeps its own Hermes record on {target}, and it cannot be read. If nothing else uses that machine, delete the folder ~/.hermes/desktop-ssh there and try again."
        ),
        "remote-profile-missing" => with(format!(
            "The profile chosen for {target} does not exist there. Choose another profile."
        )),
        "ready-timeout" => format!("Hermes on {target} took too long to start."),
        "spawn-failed" => with(format!("Hermes could not start on {target}.")),
        _ => with(format!(
            "{} Tried {target}.",
            s::SETTINGS_GATEWAY_SSH_ERR_UNKNOWN
        )),
    }
}
