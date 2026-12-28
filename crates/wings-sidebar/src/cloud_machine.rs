//! Tells which machines run on Hermes Cloud.

const HERMES_CLOUD_HOST_SUFFIXES: [&str; 2] = [
    ".agents.nousresearch.com",
    ".agents.staging-nousresearch.com",
];

fn is_hermes_cloud_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let ok = ["http", "https", "ws", "wss"]
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s));
    if !ok {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host_port.starts_with('[') {
        return false;
    }
    let host = host_port
        .split_once(':')
        .map_or(host_port, |(h, _)| h)
        .to_ascii_lowercase();
    HERMES_CLOUD_HOST_SUFFIXES
        .iter()
        .any(|s| host.len() > s.len() && host.ends_with(s))
}

/// Returns `true` when a registered machine row represents a Hermes Cloud machine.
///
/// Mirrors `28e866ada7:apps/desktop/src/store/machine-versions.ts:51-55` (`isCloudMachineRow`),
/// `electron/cloud-machines-types.ts:62-67` (`cloudMachineLink`), and
/// `apps/shared/src/hermes-cloud.ts:8-22` (`isHermesCloudUrl`).
pub fn is_cloud_machine_row(
    kind: &str,
    cloud_account_id: Option<&str>,
    cloud_machine_id: Option<&str>,
    url: Option<&str>,
) -> bool {
    if kind.trim().eq_ignore_ascii_case("cloud") {
        return true;
    }
    let has_link = cloud_account_id.is_some_and(|s| !s.trim().is_empty())
        && cloud_machine_id.is_some_and(|s| !s.trim().is_empty());
    if has_link {
        return true;
    }
    url.is_some_and(is_hermes_cloud_url)
}
