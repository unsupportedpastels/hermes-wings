//! `config.yaml` counts for the next connection, without opening it anew.
use super::*;

fn set(lab: &Lab, line: &str) {
    lab.put("config.yaml", &format!("desktop:\n  {line}\n"));
}

#[test]
fn a_changed_timeout_counts_for_the_next_connection() {
    let lab = Lab::new();
    let url = lab.open();
    for (line, secs) in [
        ("ssh_connect_timeout: 7", 7),
        ("ssh_connect_timeout: 9", 9),
        ("ssh_connect_timeout: 9s", 5),
    ] {
        set(&lab, line);
        lab.put("log", "");
        block(ready(&url)).unwrap();
        let (login, wanted) = (lab.read("log"), format!("'ConnectTimeout={secs}'"));
        assert!(login.contains(&wanted), "{line}: {login}");
        keep_only(None);
        assert!(lab.settled(), "{:?}", lab.left());
    }
    lab.put("slowport", "");
    set(&lab, "ssh_forward_timeout: 1");
    assert!(block(ready(&url)).unwrap_err().starts_with("timeout"));
    set(&lab, "ssh_forward_timeout: 20");
    block(ready(&url)).unwrap();
}

#[test]
fn a_bad_program_is_refused_and_a_fixed_one_works() {
    let lab = Lab::new();
    let (dir, good) = (lab.dir.clone(), lab.dir.join("ssh"));
    let mut m = lab.machine("m");
    m.settings = Arc::new(move || SshSettings {
        ssh: (!dir.join("bad").exists())
            .then(|| good.clone())
            .ok_or("bad-ssh-path"),
        ..SshSettings::load(None)
    });
    lab.put("bad", "");
    let url = open_with(m, quick(), true).unwrap();
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("bad-ssh-path") && !retryable(&e), "{e}");
    assert_eq!(lab.read("log"), "", "nothing ran");
    lab.remove("bad");
    block(ready(&url)).unwrap();
}

#[test]
fn a_windows_host_is_refused_and_left_alone() {
    let lab = Lab::new();
    lab.put("windows", "");
    let url = lab.open();
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("unsupported-platform"), "{e}");
    assert!(!retryable(&e));
    assert!(
        !lab.read("log").contains("\nhermes "),
        "nothing started there"
    );
    assert!(lab.settled(), "{:?}", lab.left());
}
