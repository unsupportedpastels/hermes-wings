use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

/// Runs a script the way a backend does and prints what it answers.
const HARNESS: &str = r#"
const vm = require("node:vm");
const document = { title: "Shop", location: { href: "https://a.example/" }, body: { innerText: "Hi" },
  querySelector: () => null, querySelectorAll: () => [], getElementById: () => null };
const ctx = { document, location: document.location, console };
ctx.Element = class { closest() { return null; } };
ctx.window = ctx; ctx.globalThis = ctx; ctx.matchMedia = () => ({ matches: false });
document.defaultView = ctx;
vm.createContext(ctx);
for (const script of JSON.parse(require("node:fs").readFileSync(0, "utf8"))) {
  console.log(String(vm.runInContext(script, ctx)));
}
"#;

fn answers(scripts: &[String]) -> Vec<Value> {
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let spawned = Command::new(node)
        .args(["-e", HARNESS])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        spawned => spawned.unwrap(),
    };
    // Too long for an argument or an environment variable on Linux.
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(json!(scripts).to_string().as_bytes())
        .unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    text.lines()
        .map(|line| serde_json::from_str(line).expect(line))
        .collect()
}

#[test]
fn every_script_answers_json_at_once() {
    // A quote and a line break in the agent's own words stay data.
    let click = json!({"kind": "click", "selector": "#buy', \n\"x"});
    let got = answers(&[
        READ.to_owned(),
        act(&click),
        act(&json!({"kind": "unpin"})),
        look_again(),
    ]);
    if got.is_empty() {
        return; // No node on this machine.
    }
    assert_eq!(got[0]["text"], "Hi");
    assert_eq!(got[1]["success"], false);
    let error = got[1]["error"].as_str().unwrap();
    assert!(error.starts_with("No element matches #buy'"), "{error}");
    assert_eq!(got[2]["acted"], "cleared every pin");
    assert_eq!(got[3]["success"], true);
    assert_eq!(got[3]["url"], "https://a.example/");
}
