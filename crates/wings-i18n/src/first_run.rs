//! Copy of the first-run screens where Wings differs from the generated catalog: this app's own
//! name, and one button that checks, saves and opens a connection.

pub const SETUP_TITLE: &str = "Set up Hermes Wings";
pub const REMOTE_DESC: &str = "Enter the address of your machine. Hermes Wings finds out how to sign in, checks the connection and opens it.";
pub const ADDRESS_DESC: &str =
    "Include https:// for a remote machine. To connect over SSH, enter ssh://user@host.";
pub const LOCAL_START_UNAVAILABLE: &str =
    "Local installation could not start. Restart Hermes Wings and try again.";

pub const CONNECT: &str = "Connect";
pub const CHECKING: &str = "Checking connection…";
pub const WAITING_FOR_SIGN_IN: &str = "Waiting for sign-in…";

pub const TOKEN_NEEDED: &str = "Enter the session token of this machine.";
pub const SIGN_IN_NEEDS_HTTPS: &str =
    "Browser sign-in needs an address that starts with https:// and holds no user name or query.";

/// Under the address of a machine that needs a browser sign-in.
pub fn sign_in_note(provider: &str) -> String {
    format!("Sign in with {provider} in your browser. Hermes Wings then connects by itself.")
}

/// Why the machine could not be asked how to sign in. A bare status code says too little.
pub fn probe_failure(reason: &str) -> String {
    if reason.starts_with("HTTP ") {
        format!("That address answered with {reason}. Check that Hermes runs there.")
    } else {
        reason.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_names_this_app() {
        for text in [SETUP_TITLE, REMOTE_DESC, LOCAL_START_UNAVAILABLE] {
            assert!(text.contains("Hermes Wings"), "{text}");
        }
        assert!(sign_in_note("Nous").starts_with("Sign in with Nous in your browser."));
    }

    #[test]
    fn a_bare_status_code_is_explained() {
        assert!(probe_failure("HTTP 502").contains("answered with HTTP 502"));
        assert_eq!(probe_failure("Request timed out."), "Request timed out.");
    }
}
