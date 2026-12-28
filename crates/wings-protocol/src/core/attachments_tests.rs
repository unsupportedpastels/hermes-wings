use super::*;
use tokio::sync::mpsc;

fn online_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection::default());
    c.chat = Chat::snapshot(
        &json!({"session_id":"s1","subscription_id":"sub","revision":1,"execution_generation":1,"messages":[]}),
    );
    (c, rx)
}

fn make_local(name: &str, data: &[u8]) -> Local {
    let (name, data) = (name.into(), data.to_vec());
    Local::read(Attachment::Bytes { name, data }, 25).unwrap()
}

#[test]
fn rpc_shapes_match_canonical_handlers_and_classify_extensions() {
    let (m, p) = make_local("pic.png", b"\x89PNG\r\n\x1a\n").params("s1");
    assert!(m == "image.attach_bytes" && p["filename"] == "pic.png");
    assert!(p["content_base64"].is_string());
    let clip = make_local("clip.mp4", b"ftypisom");
    let (m, p) = clip.params("s1");
    let ok = m == "media.attach_bytes" && clip.kind_str() == "video";
    assert!(ok && p["filename"] == "clip.mp4");
    for name in ["doc.txt", "icon.svg", "raw.bmp", "scan.tiff", "fav.ico"] {
        let (m, p) = make_local(name, b"abc").params("s1");
        let url = p["data_url"].as_str().unwrap();
        assert!(m == "file.attach" && p["name"] == name, "{name}");
        assert!(url.starts_with("data:application/octet-stream;base64,"));
    }
}

#[test]
fn video_row_media_and_restore_clears_prepared_refs() {
    let (mut c, mut rx) = online_client();
    c.files.set_local(vec![make_local("clip.mp4", b"ftypisom")]);
    c.preupload_pending();
    let recv_rpc = |rx: &mut mpsc::UnboundedReceiver<Command>| match rx.try_recv().unwrap() {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected rpc"),
    };
    let (id, m, _) = recv_rpc(&mut rx);
    let ok = json!({"attached": true, "path": "/cache/clip.mp4", "mime": "video/mp4"});
    let result = Ok(ok.clone());
    assert!(c.files.items()[0].pre_uploading && m == "media.attach_bytes");
    c.event(Event::Result { id, result });
    assert!(c.files.items()[0].prepared.is_some());
    c.lost("socket dropped".into());
    assert!(!c.files.items()[0].pre_uploading && c.files.items()[0].prepared.is_none());
    c.phase = Phase::Online;
    c.submit("watch".into());
    let id = recv_rpc(&mut rx).0;
    c.event(Event::Result { id, result: Ok(ok) });
    let (_, m, p) = recv_rpc(&mut rx);
    let want = json!([{"path": "/cache/clip.mp4", "mime": "video/mp4"}]);
    assert!(m == "prompt.submit" && c.chat.rows[0].media[0].kind == "video");
    assert_eq!(p["attachments"], want);
}

#[test]
fn preuploaded_checks_session_id_and_redacts_message() {
    let (mut c, _) = online_client();
    c.connection.as_mut().unwrap().token = "tok-9".into();
    c.files.set_local(vec![make_local("a.txt", b"hi")]);
    let (b, id) = (c.binding, c.files.local[0].id);
    c.files.local[0].pre_uploading = true;
    let (s1, s2, a, ms) = (Some("s1"), Some("s2"), "@file:a", "message");
    let mut run = |ok, s: Option<&str>, k: &str, v: &str, e| {
        let body = json!({"attached":ok,"session_id":s,k:v});
        c.preuploaded(b, "s1".into(), id, body);
        let f = &c.files.local[0];
        assert!(f.prepared.is_some() == (ok && s == s1) && f.pre_uploading == (s != s1));
        assert_eq!(f.upload_error.as_deref(), e);
    };
    run(true, s2, "ref_text", a, None);
    run(true, None, "ref_text", a, None);
    run(false, s2, ms, "tok-9", None);
    run(false, s1, ms, "bad tok-9", Some("bad [redacted]"));
    run(false, s1, ms, "", Some("invalid gateway receipt"));
    run(true, s1, "ref_text", a, None);
}

#[test]
fn parse_prepared_ref_rejects_malformed_receipts() {
    let ok = |k, v: Value| parse_prepared_ref(&k, &v).is_some();
    let rf = |a, r| json!({"attached": a, "ref_text": r});
    let rm = |mt| json!({"attached": true, "path": "/a", "mime": mt});
    assert!(!ok(Kind::File, rf(false, "@file:a")) && !ok(Kind::File, rf(true, "a")));
    assert!(ok(Kind::File, rf(true, "@file:a.txt")));
    assert!(!ok(Kind::Image, rm("text/plain")) && ok(Kind::Media, rm("video/mp4")));
}

#[test]
fn utf8_preview_survives_multibyte_boundary_and_rejects_invalid_bytes() {
    let local = make_local("notes.txt", format!("a{}", "é".repeat(256)).as_bytes());
    let mut bad = vec![b'a'; 600];
    bad[100] = 0xff;
    assert!(local.preview.ends_with(&format!("\na{}", "é".repeat(199))));
    assert!(!make_local("eof.txt", b"hi\xc3").preview.contains('\n'));
    assert!(!make_local("bad.txt", &bad).preview.contains('\n'));
}

#[test]
fn open_regular_nofollow_enforces_flags_inode_and_rejects_non_regular() {
    let dir = std::env::temp_dir().join(format!("wings-att-{}", uuid()));
    let (a, b, sub) = (dir.join("a.txt"), dir.join("b.txt"), dir.join("sub.txt"));
    assert!(fs::create_dir_all(&sub).is_ok() && fs::write(&a, b"hi").is_ok());
    fs::write(&b, b"yo").unwrap();
    let rd = |p: std::path::PathBuf| Local::read(Attachment::Path(p), 25);
    let ma = fs::metadata(&a).unwrap();
    assert!(rd(a.clone()).unwrap().size == 2 && same_inode(&ma, &ma));
    assert!(rd(sub).err().unwrap().contains("regular file"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, symlink};
        let (fl, mb) = (open_nofollow_nonblock(), fs::metadata(&b).unwrap());
        let (lk, dlk) = (dir.join("lk.txt"), dir.join("d.txt"));
        assert!(!same_inode(&ma, &mb));
        assert!(fl != 0 || !matches!(std::env::consts::OS, "linux" | "macos"));
        assert!(symlink(&a, &lk).is_ok() && symlink(dir.join("m.txt"), &dlk).is_ok());
        let mut opts = fs::OpenOptions::new();
        assert!(opts.read(true).custom_flags(fl).open(&lk).is_err());
        assert!(rd(lk).err().unwrap().contains("regular file") && rd(dlk).is_err());
        let fifo = dir.join("p.txt");
        let mk = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(!mk.is_ok_and(|s| s.success()) || rd(fifo).is_err());
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_send_keeps_files_added_to_the_newer_draft() {
    let (mut c, mut rx) = online_client();
    let mut next = || match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } => (id, method),
        _ => panic!("expected rpc"),
    };
    c.files.set_local(vec![make_local("first.txt", b"one")]);
    c.submit("first".into());
    let (id, method) = next();
    assert_eq!(method, "file.attach");
    let result = Ok(json!({"attached": true, "ref_text": "@file:first.txt"}));
    c.event(Event::Result { id, result });
    let (id, method) = next();
    assert_eq!(method, "prompt.submit");
    c.draft = "second".into();
    c.files.set_local(vec![make_local("second.txt", b"two")]);
    let result = Err("session busy".into());
    c.event(Event::Result { id, result });
    let names: Vec<_> = c.files.items().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["first.txt", "second.txt"]);
    assert_eq!(c.draft, "first\n\nsecond");
}
