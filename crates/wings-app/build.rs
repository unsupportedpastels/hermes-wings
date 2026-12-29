//! Build script for `wings-app`.
//!
//! On Windows, compiles and links the application icon and `VERSIONINFO`
//! resource into the `hermes-wings` binary.

// Cargo runs in crates/wings-app for direct builds and every installer.
fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn source() {
    for name in [
        Some("HEAD".to_owned()),
        git(&["symbolic-ref", "-q", "HEAD"]),
        Some("packed-refs".to_owned()),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(path) = git(&["rev-parse", "--git-path", &name])
            && std::path::Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let stamp = git(&[
        "show",
        "--no-show-signature",
        "-s",
        "--format=%H %T %cI",
        "HEAD",
    ])
    .unwrap_or_default();
    for (key, value) in ["COMMIT", "TREE", "DATE"]
        .into_iter()
        .zip(stamp.split_ascii_whitespace())
    {
        if value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-:+".contains(&c))
        {
            println!("cargo:rustc-env=WINGS_SOURCE_{key}={value}");
        }
    }
    println!("cargo:rerun-if-env-changed=WINGS_VERIFIED_SOURCE");
    let published = git(&["remote", "get-url", "origin"]).is_some_and(|url| {
        url.trim_end_matches(".git") == "https://github.com/unsupportedpastels/hermes-wings"
    }) && git(&[
        "merge-base",
        "--is-ancestor",
        "HEAD",
        "refs/remotes/origin/main",
    ])
    .is_some();
    if published
        || std::env::var("WINGS_VERIFIED_SOURCE")
            .ok()
            .as_deref()
            .is_some_and(|v| Some(v) == stamp.split_ascii_whitespace().next())
    {
        println!("cargo:rustc-env=WINGS_PUBLIC_BUILD=1");
    }
}

fn main() {
    source();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/windows/wings.rc");
    println!("cargo:rerun-if-changed=resources/windows/wings.ico");

    #[cfg(windows)]
    embed_windows_resource();
}

#[cfg(windows)]
fn embed_windows_resource() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    embed_resource::compile_for(
        "resources/windows/wings.rc",
        ["hermes-wings"],
        embed_resource::ParamsIncludeDirs(["resources/windows"]),
    )
    .manifest_optional()
    .unwrap();
}
