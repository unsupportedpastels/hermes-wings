//! Linear-time credential-shape detector delegating to `wings-protocol`.

use wings_protocol::core::Client;

#[cfg(test)]
std::thread_local! {
    static CREDENTIAL_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_credential_check_count() -> usize {
    CREDENTIAL_CHECKS.with(|c| c.replace(0))
}

/// Returns `true` when `text` contains a credential shape (vendor key, bearer/basic token,
/// PEM private key block, sensitive `key=value` or header, SSH password target, sensitive URL
/// query param, or URL userinfo), including tokens split by invisible bidi or control characters.
/// Plain email addresses, already-redacted `[redacted]` / `[REDACTED]` placeholders, and
/// non-sensitive `/api/` query strings return `false`.
pub fn has_credential_shape(text: &str) -> bool {
    #[cfg(test)]
    CREDENTIAL_CHECKS.with(|c| c.set(c.get() + 1));
    Client::has_credential_shape(text)
}

#[cfg(test)]
pub(crate) fn jwt_scan_bytes(text: &str) -> (bool, usize) {
    Client::jwt_scan_bytes(text)
}

#[cfg(test)]
mod tests {
    use super::{has_credential_shape, jwt_scan_bytes};

    #[test]
    fn history_redact_detects_vendor_pem_and_bidi_split_and_accepts_both_placeholder_cases() {
        let sk = ["sk", "proj", "0123456789abcdef"].join("-");
        let ghp = ["ghp", "0123456789abcdef"].join("_");
        let gh_pat = ["github", "pat", "0123456789_abcdef"].join("_");
        let aws = ["AK", "IA0123456789ABCDEF"].join("");
        let slack = ["xox", "b-0123456789-abcd"].join("");
        let pem = format!(
            "{}\nMIIE\n{}",
            ["-----BEGIN ", "RSA PRIVATE KEY-----"].join(""),
            ["-----END ", "RSA PRIVATE KEY-----"].join("")
        );
        let bidi = format!("{}\u{202e}{}", "sk-", "0123456789abcdef");
        for sample in [sk, ghp, gh_pat, aws, slack, pem, bidi] {
            assert!(has_credential_shape(&sample), "missed: {sample:?}");
        }
        for safe in [
            "deploy staging build",
            "email alice@example.com",
            "token=[redacted]",
            "token=[REDACTED]",
            "Authorization: Bearer [redacted]",
            "Authorization: Bearer [REDACTED]",
            "https://example.com/cb?token=[redacted]",
            "https://example.com/cb?token=[REDACTED]",
            r#"{"status":"ok","count":3}"#,
        ] {
            assert!(!has_credential_shape(safe), "false positive: {safe}");
        }
        let bare = "-eyJ".repeat(2_000);
        let (matched, scanned) = jwt_scan_bytes(&bare);
        assert!(!matched && scanned <= bare.len());
    }
}
