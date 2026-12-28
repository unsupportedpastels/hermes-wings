//! Build script for `wings-app`.
//!
//! On Windows, compiles and links the application icon and `VERSIONINFO`
//! resource into the `hermes-wings` binary.

fn main() {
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
