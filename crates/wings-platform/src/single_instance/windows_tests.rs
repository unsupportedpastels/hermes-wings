use super::*;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn msg(s: &str) -> Handoff {
    Handoff {
        argv: vec![s.into()],
    }
}

fn nm(p: &str) -> io::Result<InstanceNames> {
    instance_names(Path::new(p))
}

#[test]
fn sha256_matches_nist_vectors() {
    let cases: &[(&[u8], &str)] = &[
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
    ];
    for (i, w) in cases {
        assert_eq!(hex(&sha256(i)), *w);
    }
    #[cfg(unix)]
    {
        use sha2::Digest;
        let s = br"c:\users\alice\appdata\roaming\hermes-wings";
        assert_eq!(sha2::Sha256::digest(s).as_slice(), sha256(s).as_slice());
        assert_eq!(UNDELIVERED_LOG_LINE, super::super::UNDELIVERED_LOG_LINE);
    }
}

#[test]
fn instance_names_normalize_and_isolate_dirs() {
    let base = nm(r"C:\Users\Alice\AppData\Roaming\hermes-wings").unwrap();
    let vars = concat!(
        r"c:/users/alice/appdata/roaming/hermes-wings/|",
        r"\\?\C:\Users\Alice\AppData\Roaming\hermes-wings\\|",
        r"C:\Users\Alice\\AppData\.\Roaming\hermes-wings",
    );
    for v in vars.split('|') {
        assert_eq!(nm(v).unwrap(), base, "{v}");
    }
    let bob = nm(r"C:\Users\Bob\AppData\Roaming\hermes-wings").unwrap();
    assert_ne!(base, bob);
    let unc = nm(r"\\Server\Share\wings\").unwrap();
    assert_eq!(unc, nm(r"\\?\UNC\server\share\wings").unwrap());
    assert_ne!(unc, base);
    let root = nm(r"C:\").unwrap();
    assert_eq!(root, nm(r"c:\.").unwrap());
    assert_ne!(root, nm(r"C:\sub").unwrap());
    let mh = base.mutex.strip_prefix(MUTEX_PREFIX).unwrap();
    let ph = base.pipe.strip_prefix(PIPE_PREFIX).unwrap();
    assert_eq!((mh, mh.len()), (ph, HASH_HEX_BYTES * 2));
    let lower_hex = |b: u8| b.is_ascii_hexdigit() && !b.is_ascii_uppercase();
    assert!(mh.bytes().all(lower_hex) && base.mutex.len() < 256 && base.pipe.len() < 256);
    for bad in ["", "C:\\bad\0dir", r"\\"] {
        assert!(nm(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn instance_names_for_scopes_mutex_and_pipe_by_user_and_session() {
    let key = br"c:\programdata\hermes-wings";
    let unscoped = instance_names_for(key, "").unwrap();
    assert_eq!(unscoped, nm(r"C:\ProgramData\hermes-wings").unwrap());

    let alice_s1 = instance_names_for(key, "S-1-5-21-100-1001:1").unwrap();
    let alice_s1_again = instance_names_for(key, "S-1-5-21-100-1001:1").unwrap();
    let alice_s2 = instance_names_for(key, "S-1-5-21-100-1001:2").unwrap();
    let bob_s1 = instance_names_for(key, "S-1-5-21-100-1002:1").unwrap();
    let other_dir = instance_names_for(br"c:\programdata\other", "S-1-5-21-100-1001:1").unwrap();

    assert_eq!(alice_s1, alice_s1_again);
    assert_ne!(alice_s1.mutex, unscoped.mutex);
    assert_ne!(alice_s1.mutex, alice_s2.mutex);
    assert_ne!(alice_s1.mutex, bob_s1.mutex);
    assert_ne!(alice_s2.mutex, bob_s1.mutex);
    assert_ne!(alice_s1.pipe, unscoped.pipe);
    assert_ne!(alice_s1.pipe, alice_s2.pipe);
    assert_ne!(alice_s1.pipe, bob_s1.pipe);
    assert_ne!(alice_s2.pipe, bob_s1.pipe);
    assert_ne!(alice_s1.mutex, other_dir.mutex);
    assert_ne!(alice_s1.pipe, other_dir.pipe);

    let mh = alice_s1.mutex.strip_prefix(MUTEX_PREFIX).unwrap();
    let ph = alice_s1.pipe.strip_prefix(PIPE_PREFIX).unwrap();
    let lower_hex = |b: u8| b.is_ascii_hexdigit() && !b.is_ascii_uppercase();
    assert_eq!((mh, mh.len()), (ph, HASH_HEX_BYTES * 2));
    assert!(ph.bytes().all(lower_hex) && alice_s1.mutex.len() < 256 && alice_s1.pipe.len() < 256);

    assert!(instance_names_for(b"", "S-1-5-18:0").is_err());
    assert!(instance_names_for(b"c:\\a\0b", "S-1-5-18:0").is_err());
    assert!(instance_names_for(key, "S-1-5-18\0:0").is_err());
}

#[test]
fn owner_only_sddl_stamps_explicit_owner_and_dacl() {
    assert_eq!(
        owner_only_sddl("S-1-5-21-1-2-3-1001"),
        "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;S-1-5-21-1-2-3-1001)"
    );
}

#[test]
fn classify_connect_error_routes_drain_pending_and_reset() {
    assert_eq!(classify_connect_error(ERR_NO_DATA), ConnectAction::Drain);
    assert_eq!(
        classify_connect_error(ERR_PIPE_CONNECTED),
        ConnectAction::Drain
    );
    assert_eq!(
        classify_connect_error(ERR_IO_PENDING),
        ConnectAction::Pending
    );
    for other in [0, 2, 5, 109, 231, u32::MAX] {
        assert_eq!(
            classify_connect_error(other),
            ConnectAction::Reset,
            "code={other}"
        );
    }
}

#[test]
fn handoff_framing_and_cap_validation() {
    let h = Handoff {
        argv: vec!["hermes-wings.exe".into(), "hermes://open?id=1".into()],
    };
    let mut buf = Vec::new();
    assert!(
        h.encode()
            .chunks(7)
            .all(|c| append_handoff_chunk(&mut buf, c))
    );
    assert_eq!(Handoff::parse(&buf), Some(h));
    let mut exact = vec![0u8; MAX_HANDOFF_BYTES];
    let mut part = vec![0u8; MAX_HANDOFF_BYTES - 2];
    assert!(!append_handoff_chunk(&mut exact, b"x") && append_handoff_chunk(&mut exact, b""));
    assert!(append_handoff_chunk(&mut part, b"ab") && !append_handoff_chunk(&mut part, b"c"));
    let over = msg(&"a".repeat(MAX_HANDOFF_BYTES));
    assert_eq!(over.encode(), br#"{"argv":[]}"#.to_vec());
    assert_eq!(Handoff::parse(br#"{"argv":[],"extra":1}"#), None);
    assert_eq!(Handoff::parse(br#"{"argv":[]} trailing"#), None);
}

#[test]
fn wide_encoding_sid_and_channel() {
    assert_eq!(encode_wide_nul("ab").unwrap(), vec![97, 98, 0]);
    assert!(encode_wide_nul("a\0b").is_err());
    let good = "S-1-5-21-3623811015-3361044348-30300820-1013";
    assert!(is_valid_sid_string(good));
    for bad in "|S-|S-1-|S-1-5-|S-1--5|D-1-5|S-1-5)(A;;GA;;;WD)|S-1-5 21".split('|') {
        assert!(!is_valid_sid_string(bad), "{bad:?}");
    }
    let (tx, rx) = handoff_channel();
    for i in 0..HANDOFF_QUEUE {
        assert_eq!(tx.try_send(msg(&i.to_string())), Ok(()));
    }
    assert!(matches!(tx.try_send(msg("x")), Err(TrySendError::Full(_))));
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        for i in 0..HANDOFF_QUEUE {
            assert_eq!(rx.recv().await, Ok(msg(&i.to_string())));
        }
        let bg = std::thread::spawn(move || tx.try_send(msg("late")).unwrap());
        assert_eq!(rx.recv().await, Ok(msg("late")));
        bg.join().unwrap();
        assert_eq!(rx.recv().await, Err(RecvError));
    });
    let (tx2, rx2) = handoff_channel();
    drop(rx2);
    assert!(matches!(
        tx2.try_send(msg("z")),
        Err(TrySendError::Closed(_))
    ));
}
