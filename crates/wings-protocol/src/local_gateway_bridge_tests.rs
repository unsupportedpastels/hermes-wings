use super::*;
use std::fs;
use std::path::PathBuf;

/// A stand-in for the installed Hermes: its ticket spells out what it was asked, and which
/// process answered.
const CLIENT: &str = r#"
import os
from hermes_cli.gateway_runtime_discovery import DiscoveryError
print("noise on the output")
def _session_ticket(home, endpoint, *, purpose, scope):
    if endpoint.instance_id == "gone":
        os._exit(1)
    if endpoint.instance_id == "foreign":
        raise DiscoveryError("ticket_binding_rejected")
    if endpoint.instance_id == "broken":
        return "two words"
    control = os.path.basename(endpoint.control_home)
    return "-".join([home.name, control, purpose, str(scope), str(os.getpid())])
"#;
const DISCOVERY: &str =
    "class DiscoveryError(Exception):\n    reason = property(lambda e: e.args[0])\n";

struct Install(PathBuf);

impl Install {
    fn new() -> Self {
        let name = format!("wings-ticket-helper-{}", std::process::id());
        // Hermes names its home by the real path. The temporary folder can be a link to it, and on
        // Windows it can have a short name (`RUNNER~1`).
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let dir = dir.to_str().unwrap().trim_start_matches(r"\\?\");
        let dir = PathBuf::from(dir).join(name);
        fs::create_dir_all(dir.join("hermes_cli")).unwrap();
        fs::create_dir_all(dir.join("home/profiles/work")).unwrap();
        fs::write(dir.join("hermes_cli/__init__.py"), "").unwrap();
        fs::write(dir.join("hermes_cli/gateway_client.py"), CLIENT).unwrap();
        fs::write(
            dir.join("hermes_cli/gateway_runtime_discovery.py"),
            DISCOVERY,
        )
        .unwrap();
        Self(dir)
    }

    fn endpoint(&self, instance: &str) -> LocalGatewayEndpoint {
        LocalGatewayEndpoint {
            profile_id: self.0.join("home").to_string_lossy().into_owned(),
            instance_id: instance.to_owned(),
            authority_epoch: 1,
            runtime_protocol: 1,
            api_origin: "http://127.0.0.1:9119".to_owned(),
            supervisor: String::new(),
            capabilities: vec![SESSION_AUTHORITY_CAP.to_owned()],
            control_home: None,
            expected_uid: None,
        }
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        close();
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_installed_hermes_mints_every_ticket_in_one_process() {
    // Only Windows uses the helper, with the Python that Hermes brings. `-P` needs 3.11, and macOS
    // has 3.9.
    let python = Command::new("python3").args(["-P", "-c", ""]).output();
    if cfg!(not(windows)) && !python.is_ok_and(|out| out.status.success()) {
        eprintln!("skipped: needs Python 3.11");
        return;
    }
    let _slot = test_slot();
    let install = Install::new();
    let good = install.endpoint("i1");
    use TicketPurpose::{Interactive, NativeHttp};
    use_ticket_runtime(TicketRuntime {
        python: "python3".into(),
        root: install.0.clone(),
    });

    let first = mint(&good, Interactive, None).unwrap();
    let (asked, pid) = first.rsplit_once('-').unwrap();
    assert_eq!(asked, "home-home-interactive-host");
    // Another profile is served by the same gateway, so that one mints for it.
    let work = mint(&good, NativeHttp, Some("work")).unwrap();
    assert_eq!(work, format!("work-home-native-http-None-{pid}"));

    assert!(mint(&good, NativeHttp, Some("nobody")).is_err());
    assert!(mint(&good, NativeHttp, Some("../work")).is_err());
    let refused = mint(&install.endpoint("foreign"), Interactive, None).unwrap_err();
    assert_eq!(refused, "The gateway does not serve this profile");
    assert!(mint(&install.endpoint("broken"), Interactive, None).is_err());
    assert!(mint(&good, Interactive, None).unwrap().ends_with(pid));

    // A helper that ends fails its request at once, and the next request gets a new one.
    assert!(mint(&install.endpoint("gone"), Interactive, None).is_err());
    let again = mint(&good, Interactive, None).unwrap();
    assert!(!again.ends_with(pid));
    let asked: Vec<_> = (0..8)
        .map(|_| {
            let good = good.clone();
            std::thread::spawn(move || mint(&good, Interactive, None).unwrap())
        })
        .collect();
    for ticket in asked {
        assert_eq!(ticket.join().unwrap(), again);
    }
}
