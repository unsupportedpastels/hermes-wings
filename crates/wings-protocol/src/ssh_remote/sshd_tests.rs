//! The same path through the system `ssh` and a throwaway `sshd` on loopback,
//! with new keys in the lab folder.
use super::*;

struct Server(std::process::Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn key(lab: &Lab, name: &str, phrase: &str) {
    let path = lab.dir.join(name);
    let mut cmd = Command::new("ssh-keygen");
    cmd.args(["-q", "-t", "ed25519", "-N", phrase, "-C", "lab", "-f"]);
    assert!(cmd.arg(path).status().unwrap().success());
}
fn start(lab: &Lab, port: u16) -> Server {
    let dir = lab.dir.display();
    // Everything that logs in runs in the lab's own home folder.
    lab.script(
        "enter",
        &format!("#!/bin/sh\nexport HOME='{dir}/home' LAB='{dir}' PATH=/usr/bin:/bin\ncd \"$HOME\"\nexec sh -c \"$SSH_ORIGINAL_COMMAND\"\n"),
    );
    lab.put(
        "sshd_config",
        &format!("ListenAddress 127.0.0.1\nPort {port}\nHostKey {dir}/hostkey\nAuthorizedKeysFile {dir}/allowed\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPidFile none\nForceCommand {dir}/enter\n"),
    );
    let mut cmd = Command::new("/usr/sbin/sshd");
    cmd.args(["-D", "-e", "-f"])
        .arg(lab.dir.join("sshd_config"));
    let log = std::fs::File::create(lab.dir.join("sshd.log")).unwrap();
    let server = Server(cmd.stderr(log).spawn().unwrap());
    let up = || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
    assert!(until(up), "{}", lab.read("sshd.log"));
    server
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "sshd starts its own sandbox, which the macOS test sandbox forbids"
)]
fn the_system_ssh_connects_pins_the_host_key_and_leaves_nothing() {
    let there = Path::new("/usr/sbin/sshd").exists();
    assert!(
        there,
        "NOT TESTED: /usr/sbin/sshd is missing. Install OpenSSH's server, or leave this out \
with `--skip the_system_ssh_connects`."
    );
    let lab = Lab::new();
    let dir = lab.dir.display().to_string();
    for (name, phrase) in [("hostkey", ""), ("id", ""), ("locked", "secret words")] {
        key(&lab, name, phrase);
    }
    lab.put("allowed", &(lab.read("id.pub") + &lab.read("locked.pub")));
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let server = start(&lab, port);
    // The user's own config file is replaced, and with it ~/.ssh.
    lab.put(
        "config",
        &format!("UserKnownHostsFile {dir}/known\nIdentitiesOnly yes\n"),
    );
    lab.script(
        "real",
        &format!("#!/bin/sh\nunset SSH_AUTH_SOCK\nexec /usr/bin/ssh -F '{dir}/config' \"$@\"\n"),
    );
    let user = std::env::var("USER").unwrap_or_default();
    let with = |key: &str| {
        let mut m = lab.machine("m");
        let port = Some(u64::from(port));
        let key = format!("{dir}/{key}");
        m.target = SshTarget::new("127.0.0.1", &user, port, &key, "~/.local/bin/hermes").unwrap();
        m.settings = uses(&lab.dir, lab.dir.join("real"));
        open(m).unwrap()
    };
    let url = with("id");
    let (_tx, rx) = dial(&url).unwrap_or_else(|e| panic!("{e}\n{}", lab.read("sshd.log")));
    assert_eq!(get(&url, "/api/sessions"), Ok(200));
    assert!(
        lab.read("known").contains("ssh-ed25519"),
        "a new key is stored"
    );
    keep_only(None);
    lost(&rx);
    let ours = || lab.left().iter().all(|l| l.contains("sshd"));
    assert!(until(ours), "{:?}", lab.left());
    // A key that needs a passphrase fails at once instead of asking.
    with("locked");
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("auth-failed"), "{e}");
    // An older Hermes: the private server, through the real login shell.
    lab.put("old", "");
    with("id");
    let (_tx, rx) = dial(&url).unwrap();
    keep_only(None);
    lost(&rx);
    assert!(until(|| lab.count("private ended") == 1));
    // The machine answers with another host key: always refused.
    drop(server);
    for name in ["hostkey", "hostkey.pub"] {
        lab.remove(name);
    }
    key(&lab, "hostkey", "");
    let known = lab.read("known");
    let _server = start(&lab, port);
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("host-key-changed"), "{e}");
    assert!(!retryable(&e));
    assert_eq!(lab.read("known"), known);
}
