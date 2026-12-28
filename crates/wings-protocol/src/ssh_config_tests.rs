use super::*;

#[test]
fn rejects_malformed_quotes_control_chars_and_bare_host_blocks() {
    let cfg = "\u{feff}\
Host good
  HostName 2001:db8::1
  User \"alice\"
Host
  User leaked-from-bare-host
Host =
  HostName 192.0.2.99
Match
  Port 9999
Host \"unclosed other
  User leaked-unclosed
Host bad\x00alias
  User leaked-ctl
Host \"has space\"
  User leaked-space
Host stray
  HostName \"unclosed
  HostName foo\"bar
  HostName \"a\" \"b\"
  HostName \"two words\"
  HostName 192.0.2.44
  User \"alice bob\"
  User okuser
  IdentityFile \"unclosed-key
  IdentityFile ~/.ssh/valid_key
Host *
  User fallback
";
    let entries = parse_ssh_config(cfg);
    let names: Vec<&str> = entries.iter().map(|e| e.alias.as_str()).collect();
    assert_eq!(names, ["good", "stray"]);
    assert_eq!(entries[0].hostname.as_deref(), Some("2001:db8::1"));
    assert_eq!(entries[0].user.as_deref(), Some("alice"));
    assert_eq!(entries[0].port, None);
    assert_eq!(entries[1].hostname.as_deref(), Some("192.0.2.44"));
    assert_eq!(entries[1].user.as_deref(), Some("okuser"));
    assert_eq!(
        entries[1].identity_file.as_deref(),
        Some("~/.ssh/valid_key")
    );
    assert_eq!(resolve_ssh_host_in(cfg, "bad alias").user, None);
    assert_eq!(resolve_ssh_host_in(cfg, "bad\x00alias").user, None);
}

#[test]
fn rejects_leading_dash_and_wildcard_injection_and_validates_home() {
    let cfg = "\
Host -oProxyCommand=id -Jevil --flag
  User evil
Host safe
  HostName -oProxyCommand=id
  HostName \"  -quoted  \"
  HostName *.example.test
  HostName host?.example.test
  HostName 192.0.2.15
  User -oPermitLocalCommand=yes
  User bad*user
  User bad?user
  User ops-1
  IdentityFile -oProxyCommand=id
  IdentityFile \"  -quoted-key  \"
  IdentityFile ~/.ssh/id-safe
Host *
  User fallback
";
    let entries = parse_ssh_config(cfg);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].alias, "safe");
    assert_eq!(entries[0].hostname.as_deref(), Some("192.0.2.15"));
    assert_eq!(entries[0].user.as_deref(), Some("ops-1"));
    assert_eq!(entries[0].identity_file.as_deref(), Some("~/.ssh/id-safe"));

    for bad in [
        "-oProxyCommand=id",
        "-",
        "bad*",
        "bad?",
        "!neg",
        "a b",
        "a\x01b",
    ] {
        assert_eq!(resolve_ssh_host_in(cfg, bad).user, None, "accepted {bad:?}");
    }
    assert!(validate_home_dir(None).is_none());
    assert!(validate_home_dir(Some(OsStr::new(""))).is_none());
    assert!(validate_home_dir(Some(OsStr::new("relative/home"))).is_none());
    assert!(validate_home_dir(Some(OsStr::new("/tmp/a/../b"))).is_none());
    #[cfg(windows)]
    assert!(validate_home_dir(Some(OsStr::new(r"\\?\C:\tmp\a\..\b"))).is_none());
    #[cfg(windows)]
    let fake_home = r"C:\tmp\fake-home";
    #[cfg(not(windows))]
    let fake_home = "/tmp/fake-home";
    assert_eq!(
        validate_home_dir(Some(OsStr::new(fake_home))).as_deref(),
        Some(Path::new(fake_home))
    );
}

#[test]
fn indexed_parse_handles_negation_utf8_and_large_configs_linearly() {
    let cfg = "\
Host !*.skip.test exact.skip.test
  User blocked
Host !exact.skip.test exact.skip.test *.skip.test
  User only-other-skip
Host !* any
  User never
Host caf?
  User latte
Host exact.skip.test other.skip.test any café
  Port 2222
Host *
  User fallback
";
    let entries = parse_ssh_config(cfg);
    assert_eq!(entries[0].alias, "exact.skip.test");
    assert_eq!(entries[0].user.as_deref(), Some("fallback"));
    assert_eq!(entries[0].port, Some(2222));
    assert_eq!(entries[1].alias, "any");
    assert_eq!(entries[1].user.as_deref(), Some("fallback"));
    assert_eq!(entries[2].alias, "other.skip.test");
    assert_eq!(entries[2].user.as_deref(), Some("only-other-skip"));
    assert_eq!(entries[3].alias, "café");
    assert_eq!(entries[3].user.as_deref(), Some("latte"));

    let mut many = String::from("Host *\n  User default\n");
    for i in 0..10_000 {
        many.push_str(&format!("Host h{i}\n  Port {}\n", (i % 60_000) + 1));
    }
    let parsed = parse_ssh_config(&many);
    assert_eq!(parsed.len(), 10_000);
    assert_eq!(parsed[9_999].alias, "h9999");
    assert_eq!(parsed[9_999].port, Some(10_000));
    assert_eq!(parsed[9_999].user.as_deref(), Some("default"));

    let mut adv = String::new();
    for i in 0..5_000 {
        adv.push_str(&format!("Host *w{i}*\n  User w\n"));
    }
    adv.push_str("Host");
    for i in 0..5_000 {
        adv.push_str(&format!(" a{i}"));
    }
    adv.push_str("\nHost *\n  User ok\n");
    let t0 = std::time::Instant::now();
    let adv_out = parse_ssh_config(&adv);
    assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(adv_out.len(), 5_000);
    assert_eq!(adv_out[4_999].user.as_deref(), Some("ok"));

    let collapsed = WildPat::new(&format!("{}x", "*".repeat(10_000)));
    assert_eq!((collapsed.pat.as_str(), collapsed.min_chars), ("*x", 1));
    let long_alias = "a".repeat(MAX_ALIAS_BYTES + 1);
    assert!(parse_ssh_config(&format!("Host {long_alias}\n  User u\n")).is_empty());
    assert_eq!(
        resolve_ssh_host_in("Host *\n  User u\n", &long_alias).user,
        None
    );
}

#[test]
fn read_bounded_rejects_symlinks_trailing_slashes_traversal_and_non_regular_files() {
    struct CleanDir(std::path::PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let root = base.join(format!("wings-ssh-io-{}", uuid::Uuid::new_v4()));
    let real = root.join("real");
    let sub = real.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let _guard = CleanDir(root.clone());

    let cfg = real.join("config");
    fs::write(&cfg, "Host box\n").unwrap();
    assert_eq!(read_bounded(&cfg).as_deref(), Some("Host box\n"));
    assert_eq!(
        read_bounded_in(&real, "config").as_deref(),
        Some("Host box\n")
    );
    assert!(read_bounded_in(&real, "").is_none());
    assert!(read_bounded_in(&real, ".").is_none());
    assert!(read_bounded_in(&real, "..").is_none());
    assert!(read_bounded_in(&real, "sub/config").is_none());
    assert!(read_bounded_in(Path::new("relative"), "config").is_none());

    let bad_utf8 = real.join("bad_utf8");
    fs::write(&bad_utf8, [0xff, 0xfe]).unwrap();
    assert!(read_bounded(&bad_utf8).is_none());

    assert!(read_bounded(&real).is_none());
    assert!(read_bounded(Path::new(&format!("{}/", cfg.display()))).is_none());
    assert!(read_bounded(Path::new(&format!("{}/.", cfg.display()))).is_none());
    assert!(read_bounded(Path::new(&format!("{}\\", cfg.display()))).is_none());
    assert!(read_bounded(Path::new(&format!("{}\\.", cfg.display()))).is_none());
    let append_raw = |dir: &Path, suffix: &str| {
        let mut raw = dir.as_os_str().to_os_string();
        raw.push(suffix);
        PathBuf::from(raw)
    };
    let slash_trav = append_raw(&sub, "/../config");
    assert!(
        slash_trav
            .as_os_str()
            .as_encoded_bytes()
            .ends_with(b"/../config")
    );
    assert!(has_parent_dir_component(&slash_trav));
    assert!(read_bounded(&slash_trav).is_none());

    let backslash_trav = append_raw(&sub, r"\..\config");
    assert!(
        backslash_trav
            .as_os_str()
            .as_encoded_bytes()
            .ends_with(br"\..\config")
    );
    #[cfg(windows)]
    assert!(has_parent_dir_component(&backslash_trav));
    assert!(read_bounded(&backslash_trav).is_none());

    #[cfg(not(windows))]
    {
        let joined_trav = sub.join("..").join("config");
        assert!(has_parent_dir_component(&joined_trav));
        assert!(read_bounded(&joined_trav).is_none());
        let trailing_parent = append_raw(&sub, "/..");
        assert!(has_parent_dir_component(&trailing_parent));
        assert!(read_bounded(&trailing_parent).is_none());
    }
    #[cfg(windows)]
    {
        // `Path::join("..")` lexically pops segments on Windows verbatim (`\\?\`) paths,
        // so append raw traversal suffixes and strip verbatim prefixes before joining.
        for suffix in [r"\../config", r"/..\config", r"\..", "/.."] {
            let literal = append_raw(&sub, suffix);
            assert!(has_parent_dir_component(&literal));
            assert!(read_bounded(&literal).is_none());
        }
        for verbatim in [
            r"\\?\C:\tmp\real\sub\..\config",
            r"\\?\C:\tmp\real\sub/../config",
            r"\\?\C:\tmp\real\sub\..",
            r"\\?\C:\tmp\real\sub\..\",
        ] {
            let candidate = Path::new(verbatim);
            assert!(has_parent_dir_component(candidate));
            assert!(read_bounded(candidate).is_none());
        }
        if let Some(sub_str) = sub.to_str() {
            let non_verbatim = if let Some(unc) = sub_str.strip_prefix(r"\\?\UNC\") {
                Some(PathBuf::from(format!(r"\\{unc}")))
            } else if let Some(disk) = sub_str
                .strip_prefix(r"\\?\")
                .filter(|r| r.as_bytes().get(1) == Some(&b':'))
            {
                Some(PathBuf::from(disk))
            } else if !sub_str.starts_with(r"\\?\") && !sub_str.starts_with(r"\\.\") {
                Some(sub.clone())
            } else {
                None
            };
            if let Some(plain_sub) = non_verbatim {
                let joined_trav = plain_sub.join("..").join("config");
                assert!(has_parent_dir_component(&joined_trav));
                assert!(read_bounded(&joined_trav).is_none());
            }
        }
    }
    assert!(read_bounded(Path::new("relative/config")).is_none());
    assert!(read_bounded(Path::new("config")).is_none());

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, symlink};
        if matches!(std::env::consts::OS, "linux" | "macos") {
            assert_ne!(open_nofollow_nonblock(), 0);
        }
        let file_link = real.join("config.link");
        symlink(&cfg, &file_link).unwrap();
        assert!(read_bounded(&file_link).is_none());
        assert!(
            OpenOptions::new()
                .read(true)
                .custom_flags(open_nofollow_nonblock())
                .open(&file_link)
                .is_err()
        );

        let dir_link = root.join("ssh.link");
        symlink(&real, &dir_link).unwrap();
        assert!(!is_real_dir(&dir_link));
        assert!(!is_real_dir(Path::new(&format!("{}/", dir_link.display()))));
        assert!(!is_real_dir(Path::new(&format!(
            "{}/.",
            dir_link.display()
        ))));
        assert!(read_bounded_in(&dir_link, "config").is_none());
        assert!(
            read_bounded_in(Path::new(&format!("{}/", dir_link.display())), "config").is_none()
        );
        assert!(
            read_bounded_in(Path::new(&format!("{}/.", dir_link.display())), "config").is_none()
        );
        assert!(read_bounded_in(&real, "config.link").is_none());

        let fifo = real.join("config.fifo");
        if let Ok(status) = std::process::Command::new("mkfifo").arg(&fifo).status()
            && status.success()
        {
            assert!(read_bounded(&fifo).is_none());
            if let Ok(f) = OpenOptions::new()
                .read(true)
                .custom_flags(open_nofollow_nonblock())
                .open(&fifo)
            {
                assert!(!f.metadata().unwrap().file_type().is_file());
            }
        }
    }
}

#[test]
fn ssh_config_extended_edge_cases() {
    // Top-level defaults precede Host blocks (first-match-wins), and duplicate Host
    // entries merge without duplicating the returned alias list.
    let cfg = "\
Port 2222
Host alpha beta
  HostName = 203.0.113.10
Host alpha
  HostName 203.0.113.99
  User \"admin\"
  Port 0
  IdentityFile ~/.ssh/id_first
Host beta
  User=bob
Host \"quoted-host\"
  IdentityFile \"~/.ssh/space key\"
  IdentityFile ~/.ssh/second_key
Host *
  User global
";
    let entries = parse_ssh_config(cfg);
    let names: Vec<&str> = entries.iter().map(|e| e.alias.as_str()).collect();
    assert_eq!(names, ["alpha", "beta", "quoted-host"]);
    assert_eq!(entries[0].hostname.as_deref(), Some("203.0.113.10"));
    assert_eq!(entries[0].user.as_deref(), Some("admin"));
    assert_eq!(entries[0].port, Some(2222));
    assert_eq!(entries[0].identity_file.as_deref(), Some("~/.ssh/id_first"));
    assert_eq!(entries[1].user.as_deref(), Some("bob"));
    assert_eq!(
        entries[2].identity_file.as_deref(),
        Some("~/.ssh/space key")
    );
    assert_eq!(entries[2].user.as_deref(), Some("global"));
    assert_eq!(
        serde_json::to_value(&entries[2]).unwrap()["identityFile"],
        "~/.ssh/space key"
    );
}

#[test]
fn ssh_config_parses_comments_wildcards_negation_match_and_size_cap() {
    let cfg = "\
# leading comment
Host devbox
  HostName 192.0.2.10
  user=alice
  PORT = 2222 # inline
  IdentityFile \"~/.ssh/my key\"
Host *.internal prod !staging glob?
  User=ops
Host devbox
  Port 9999
  IdentityFile ~/.ssh/ignored
Match exec \"true\"
  User from-match
Host !skip.example *.example
  User fleet
Host skip.example
  Port not-a-number
Host *
  User fallback
  Port 2200
  IdentityFile ~/.ssh/id_ed25519
";
    let entries = parse_ssh_config(cfg);
    assert_eq!(
        entries.iter().map(|e| e.alias.as_str()).collect::<Vec<_>>(),
        ["devbox", "prod", "skip.example"]
    );
    assert_eq!(entries[0].hostname.as_deref(), Some("192.0.2.10"));
    assert_eq!(entries[0].user.as_deref(), Some("alice"));
    assert_eq!(entries[0].port, Some(2222));
    assert_eq!(entries[0].identity_file.as_deref(), Some("~/.ssh/my key"));
    assert_eq!(entries[1].user.as_deref(), Some("ops"));
    assert_eq!(entries[1].port, Some(2200));
    assert_eq!(
        entries[1].identity_file.as_deref(),
        Some("~/.ssh/id_ed25519")
    );
    assert_eq!(entries[2].user.as_deref(), Some("fallback"));
    assert_eq!(entries[2].port, Some(2200));

    // Wildcard, negation, missing, and wildcard-alias resolution.
    assert_eq!(
        resolve_ssh_host_in(cfg, "web.example").user.as_deref(),
        Some("fleet")
    );
    assert_eq!(
        resolve_ssh_host_in("", "missing"),
        SshHostEntry {
            alias: "missing".into(),
            ..Default::default()
        }
    );
    assert_eq!(resolve_ssh_host_in(cfg, "bad*").user, None);

    // Denied under test: never reads real ~/.ssh/config.
    assert!(list_ssh_config_hosts().is_empty());
    assert_eq!(
        resolve_ssh_host("devbox"),
        SshHostEntry {
            alias: "devbox".into(),
            ..Default::default()
        }
    );

    // Bounded reader rejects files over 512 KiB and accepts exact 512 KiB.
    struct TempFile(PathBuf);
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let path = base.join(format!("wings-ssh-cap-{}", uuid::Uuid::new_v4()));
    let _guard = TempFile(path.clone());
    let exact = " ".repeat(512 * 1024);
    fs::write(&path, &exact).unwrap();
    assert!(read_bounded(&path).is_some());
    let over = " ".repeat(512 * 1024 + 1);
    fs::write(&path, &over).unwrap();
    assert!(read_bounded(&path).is_none());
}
