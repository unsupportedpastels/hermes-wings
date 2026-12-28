use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-rs-{tag}-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn is_safe_state_id_accepts_presets_and_rejects_traversal_or_unknown() {
    for id in STATE_PRESET_IDS {
        assert!(is_safe_state_id(id), "expected preset '{id}' to pass");
    }
    for bad in [
        "",
        ".",
        "..",
        "../evil",
        "..\\evil",
        "a/b",
        "a\\b",
        "shell-idle-dark-1440\0",
        "shell-idle-dark-1440\n",
        "shell-idle-dark-1440\t",
        "shell idle",
        " shell-idle-dark-1440",
        "shell-idle-dark-1440 ",
        "shell\x1b-idle",
        "unknown-preset-id",
        "foo..bar",
    ] {
        assert!(!is_safe_state_id(bad), "expected '{bad:?}' to fail");
    }
}

#[test]
fn resolve_state_list_all_rejects_unsafe_and_unknown_ids() {
    let valid = vec![STATE_PRESET_IDS[0].to_owned()];
    assert_eq!(resolve_state_list("all", &valid).unwrap(), valid);
    assert_eq!(resolve_state_list("ALL", &valid).unwrap(), valid);
    for bad in ["../escape", "a/b", "not-a-preset", "toast-visible\0"] {
        let ids = vec![STATE_PRESET_IDS[0].to_owned(), bad.to_owned()];
        assert!(resolve_state_list("all", &ids).is_err(), "bad={bad:?}");
    }
}

#[test]
fn load_state_catalog_and_bounded_reader_reject_bad_ids_symlinks_and_oversize() {
    let dir = temp_dir("cat");
    let missing = dir.join("absent.json");
    let (fallback, _) = load_state_catalog(&missing, &RefDir::None).unwrap();
    assert_eq!(fallback.len(), STATE_PRESET_IDS.len());

    let ok_file = dir.join("states.json");
    fs::write(&ok_file, r#"{"states":[{"id":"toast-visible"}]}"#).unwrap();
    assert_eq!(
        load_state_catalog(&ok_file, &RefDir::None).unwrap().0,
        vec!["toast-visible"]
    );

    let bad_file = dir.join("bad.json");
    fs::write(&bad_file, r#"{"states":[{"id":"../outside"}]}"#).unwrap();
    assert!(load_state_catalog(&bad_file, &RefDir::None).is_err());

    let big = dir.join("big.json");
    fs::write(&big, "1234567890").unwrap();
    assert_eq!(read_json_file_bounded(&big, 10).unwrap(), "1234567890");
    assert!(read_json_file_bounded(&big, 9).is_err());

    #[cfg(unix)]
    {
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&ok_file, &link).unwrap();
        assert!(read_json_file_bounded(&link, MAX_JSON_BYTES).is_err());
        assert!(load_state_catalog(&link, &RefDir::None).is_err());
        let args = vec![
            "--fixture".into(),
            link.display().to_string(),
            "--out".into(),
            dir.display().to_string(),
        ];
        assert!(parse_cli(&args).is_err());

        let fifo = dir.join("pipe.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(read_json_file_bounded(&fifo, MAX_JSON_BYTES).is_err());
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn load_state_catalog_rejects_zero_overflow_and_malformed_viewports() {
    let dir = temp_dir("vp");
    let bad_cases = [
        "[]",
        r#"{"viewport_presets":[]}"#,
        r#"{"states":{}}"#,
        r#"{"states":[{}]}"#,
        r#"{"viewport_presets":{"z":{"width":0,"height":900}},"states":[]}"#,
        r#"{"viewport_presets":{"tiny":{"width":32,"height":900}},"states":[]}"#,
        r#"{"viewport_presets":{"huge":{"width":20000,"height":900}},"states":[]}"#,
        r#"{"viewport_presets":{"wrap":{"width":4294967296,"height":900}},"states":[]}"#,
        r#"{"states":[{"id":"toast-visible","viewport":"0x0"}]}"#,
        r#"{"states":[{"id":"toast-visible","viewport":"63x900"}]}"#,
        r#"{"states":[{"id":"toast-visible","viewport":"99999x900"}]}"#,
        r#"{"states":[{"id":"toast-visible","viewport":"not-a-size"}]}"#,
        r#"{"states":[{"id":"toast-visible","viewport":123}]}"#,
    ];
    for (idx, payload) in bad_cases.iter().enumerate() {
        let p = dir.join(format!("bad-{idx}.json"));
        fs::write(&p, payload).unwrap();
        assert!(
            load_state_catalog(&p, &RefDir::None).is_err(),
            "expected catalog error for {payload}"
        );
    }

    let ok = dir.join("ok.json");
    fs::write(
        &ok,
        r#"{"viewport_presets":{"sm":{"width":64,"height":64}},"states":[{"id":"toast-visible","viewport":"sm"}]}"#,
    )
    .unwrap();
    let (_, specs) = load_state_catalog(&ok, &RefDir::None).unwrap();
    assert_eq!(specs["toast-visible"].0, 64);
    assert_eq!(specs["toast-visible"].1, 64);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parse_cli_rejects_nan_and_zero_dims_and_collect_utf8_args_rejects_invalid_bytes() {
    assert_eq!(
        collect_utf8_args([OsString::from("--help")]).unwrap(),
        vec!["--help"]
    );
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![b'-', b'-', 0xff]);
        assert!(collect_utf8_args([bad]).is_err());
    }

    let dir = temp_dir("cli");
    let fixture = dir.join("f.json");
    fs::write(&fixture, "{}").unwrap();
    for extra in [
        ["--width", "0"],
        ["--height", "63"],
        ["--width", "16385"],
        ["--scale", "NaN"],
        ["--scale", "inf"],
        ["--scale", "0"],
        ["--scale", "-1"],
        ["--scale", "9"],
    ] {
        let args = vec![
            "--fixture".into(),
            fixture.display().to_string(),
            "--out".into(),
            dir.display().to_string(),
            extra[0].into(),
            extra[1].into(),
        ];
        assert!(parse_cli(&args).is_err(), "expected err for {extra:?}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn write_file_atomic_nofollow_writes_and_rejects_symlinks_or_dirs() {
    let dir = temp_dir("write");
    let target = dir.join("out.bin");
    write_file_atomic_nofollow(&target, b"first").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"first");
    write_file_atomic_nofollow(&target, b"second").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"second");

    let sub = dir.join("sub");
    fs::create_dir(&sub).unwrap();
    assert!(write_file_atomic_nofollow(&sub, b"x").is_err());

    #[cfg(unix)]
    {
        let victim = dir.join("victim.bin");
        fs::write(&victim, b"KEEP").unwrap();
        let link = dir.join("link.bin");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(write_file_atomic_nofollow(&link, b"CLOBBER").is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"KEEP");

        let dangling = dir.join("dangling.bin");
        let absent = dir.join("absent.bin");
        std::os::unix::fs::symlink(&absent, &dangling).unwrap();
        assert!(write_file_atomic_nofollow(&dangling, b"CLOBBER").is_err());
        assert!(!absent.exists());
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn real_states_catalog_loads_and_run_rejects_symlink_out() {
    let real_catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/states.json");
    if real_catalog.is_file() {
        let (ids, specs) = load_state_catalog(&real_catalog, &RefDir::None).unwrap();
        assert!(!ids.is_empty());
        assert_eq!(ids.len(), specs.len());
    }
    #[cfg(unix)]
    {
        let raw_dir = temp_dir("run-out");
        let dir = fs::canonicalize(&raw_dir).unwrap();
        let fixture = dir.join("f.json");
        fs::write(&fixture, "{}").unwrap();
        let real_out = dir.join("real-out");
        fs::create_dir(&real_out).unwrap();
        let link_out = dir.join("link-out");
        std::os::unix::fs::symlink(&real_out, &link_out).unwrap();
        let dangling_out = dir.join("dangling-out");
        std::os::unix::fs::symlink(dir.join("absent-target"), &dangling_out).unwrap();

        let base = link_out.display().to_string();
        for bad in [
            base.clone(),
            format!("{base}/"),
            format!("{base}///"),
            format!("{base}/."),
            format!("{base}/./"),
            format!("{base}/sub"),
            format!("{base}/sub/deep"),
            format!("{base}/.."),
            dir.join("missing/../link-out").display().to_string(),
            dangling_out.join("sub").display().to_string(),
        ] {
            let args = vec![
                "--fixture".into(),
                fixture.display().to_string(),
                "--out".into(),
                bad.clone(),
            ];
            let cfg = parse_cli(&args).unwrap().unwrap();
            let err = run(cfg).unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("link-out")
                    || msg.contains("dangling-out")
                    || msg.contains("missing directory"),
                "unexpected error for {bad}: {msg}"
            );
        }
        assert!(!real_out.join("sub").exists());
        assert!(!dir.join("missing").exists());
        assert!(!dir.join("absent-target").exists());

        ensure_output_dir(&real_out).unwrap();
        ensure_output_dir(Path::new(&format!("{}/", real_out.display()))).unwrap();
        let nested = real_out.join("fresh/nested");
        ensure_output_dir(&nested).unwrap();
        assert!(nested.is_dir());
        ensure_output_dir(&raw_dir.join("via-temp-dir")).unwrap();
        assert!(dir.join("via-temp-dir").is_dir());
        let _ = fs::remove_dir_all(dir);
    }
}
