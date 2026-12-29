//! GPUI can already link libxcb. The HUD must not pull in Xlib or Xext as well.
#![cfg(target_os = "linux")]

#[test]
fn hud_x11_libraries_are_not_startup_dependencies() {
    let output = std::process::Command::new("readelf")
        .args(["-d", env!("CARGO_BIN_EXE_hermes-wings")])
        .env("LC_ALL", "C")
        .output()
        .expect("readelf -d");
    assert!(output.status.success());
    let table = String::from_utf8(output.stdout).unwrap();
    let needed: Vec<_> = table
        .lines()
        .filter(|line| line.contains("(NEEDED)"))
        .collect();
    assert!(!needed.is_empty());
    let x11: Vec<_> = needed
        .into_iter()
        .filter(|line| {
            ["libX11.so", "libXext.so"]
                .iter()
                .any(|name| line.contains(name))
        })
        .collect();
    assert!(x11.is_empty(), "unexpected startup dependencies: {x11:?}");
}
