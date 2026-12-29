use super::super::older_tests::{Gateway, loaded_from, open_listed, settle};
use super::super::slow_load_tests::{modern_client, take_rpc};
use super::*;
use std::sync::atomic::Ordering;

/// A folder of its own for one test, gone when it ends.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wings-chats-{}", uuid::Uuid::new_v4()));
        Self(dir)
    }

    fn chats(&self) -> Arc<SavedChats> {
        Arc::new(SavedChats::new(self.0.clone()))
    }

    fn files(&self) -> Vec<PathBuf> {
        let gateways = subdirs(&self.0);
        let dirs = gateways.iter().flat_map(|gw| subdirs(gw));
        dirs.flat_map(|d| fs::read_dir(d).unwrap().map(|f| f.unwrap().path()))
            // A file being written has another name until it is complete.
            .filter(|f| f.extension().is_some_and(|e| e == "chat"))
            .collect()
    }

    /// The one file there is, once writes are through.
    fn file(&self) -> PathBuf {
        wait(|| {
            self.files()
                .iter()
                .any(|f| f.extension().is_some_and(|e| e == "chat"))
        });
        let files = self.files();
        assert_eq!(files.len(), 1);
        files[0].clone()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait(done: impl Fn() -> bool) {
    for _ in 0..2_000 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("never happened");
}

fn tagged(total: usize) -> Gateway {
    let gw = Gateway::start(total);
    gw.tags.store(true, Ordering::SeqCst);
    gw
}

/// Wings after a start: nothing in memory but what is on disk.
fn started(
    gw: &Gateway,
    folder: &Folder,
) -> (
    Client,
    tokio::sync::mpsc::UnboundedReceiver<crate::api::Command>,
) {
    crate::http_proxy::clear_conditional_cache_for_origin(&gw.base);
    let (mut c, rx) = modern_client(&gw.base, "default");
    c.reader.saved = Some(folder.chats());
    (c, rx)
}

/// Opens the chat and waits for what is on disk, while the gateway says nothing yet.
fn first_sight(c: &mut Client) -> Vec<String> {
    c.open_session_in_place("a");
    for _ in 0..200 {
        c.poll_history(|| {});
        if !c.chat.rows.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    c.chat.rows.iter().map(|r| r.text.clone()).collect()
}

fn keys(c: &Client) -> Vec<u64> {
    c.chat.rows.iter().map(|r| r.key).collect()
}

#[test]
fn chat_seen_before_shows_before_the_gateway_answers_and_costs_no_body() {
    let (gw, folder) = (tagged(300), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 300);
    let body = gw.sent.lock().unwrap()[0].1;
    let file = folder.file();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&file), mode(file.parent().unwrap())), (0o600, 0o700));
    }
    assert!(!file.to_string_lossy().contains("default"));

    let (mut c, _rx) = started(&gw, &folder);
    let quiet = gw.hold.lock().unwrap();
    let shown = first_sight(&mut c);
    assert_eq!((shown.len(), loaded_from(&c)), (30, 270));
    assert!(c.history.is_loading() && c.history.has_older());
    let before = (keys(&c), c.chat.timeline_revision);
    drop(quiet);
    let asked = gw.sent.lock().unwrap().len();
    settle(&mut c);
    assert_eq!(gw.sent.lock().unwrap()[asked - 1..].last(), Some(&(304, 0)));
    assert_eq!(
        (keys(&c), c.chat.timeline_revision),
        before,
        "nothing is built or drawn again"
    );
    assert!(body > 1_000 && c.history.error.is_none());
    assert_eq!(
        gw.asked().iter().filter(|(n, _)| *n == 30).count(),
        2,
        "one read per start"
    );
    // The rest of the chat is read as always.
    let view = c.view_id;
    c.phase = crate::core::Phase::Online;
    c.pending.clear();
    assert!(c.read_older(view));
    settle(&mut c);
    assert_eq!(loaded_from(&c), 150);
}

#[test]
fn saved_messages_give_way_to_the_current_ones() {
    let (gw, folder) = (tagged(300), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 300);
    let old = fs::read(folder.file()).unwrap();

    // Five came, and one that was shown was rewritten: nothing of the old page may stay.
    *gw.stored.lock().unwrap() = (305, 1, "edited");
    let (mut c, _rx) = started(&gw, &folder);
    let quiet = gw.hold.lock().unwrap();
    assert_eq!(first_sight(&mut c)[0], "message 270");
    let before = keys(&c);
    drop(quiet);
    settle(&mut c);
    let shown: Vec<_> = c.chat.rows.iter().map(|r| r.text.clone()).collect();
    let now: Vec<_> = (275..305).map(|n| format!("edited {n}")).collect();
    assert_eq!(shown, now);
    assert_eq!(
        keys(&c)[..25],
        before[5..],
        "messages that stay keep their place"
    );
    wait(|| fs::read(folder.file()).is_ok_and(|now| now != old));
}

#[test]
fn damaged_file_is_ignored_and_replaced() {
    let (gw, folder) = (tagged(300), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 300);
    let file = folder.file();
    let good = fs::read(&file).unwrap();
    let mut flipped = good.clone();
    let at = flipped.windows(7).position(|w| w == b"message").unwrap();
    flipped[at] = b'M';
    for bad in [&good[..good.len() / 2], &flipped, b"", b"\n", b"{}\n{}"] {
        fs::write(&file, bad).unwrap();
        let (mut c, _rx) = started(&gw, &folder);
        c.open_session_in_place("a");
        settle(&mut c);
        assert_eq!(loaded_from(&c), 270);
        assert_eq!(gw.sent.lock().unwrap().last().unwrap().0, 200);
        wait(|| fs::read(&file).is_ok_and(|now| now == good));
    }
}

#[test]
fn credentials_are_not_written_and_the_page_is_then_read_whole() {
    let (gw, folder) = (tagged(40), Folder::new());
    let says = concat!(
        "my password: hunter2secret and ghp",
        "_abcdefghijklmnopqrstuvwxyz0123456789 or tok-sample"
    );
    gw.stored.lock().unwrap().2 = says;
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 40);
    assert!(
        c.chat.rows[0].text.starts_with(says),
        "the screen shows what was written"
    );
    let data = String::from_utf8(fs::read(folder.file()).unwrap()).unwrap();
    for secret in ["hunter2secret", "_abcdefghij", "tok-sample"] {
        assert!(!data.contains(secret), "{secret} is on disk");
    }
    assert!(data.contains("[redacted]"));
    let (mut c, _rx) = started(&gw, &folder);
    c.open_session_in_place("a");
    settle(&mut c);
    assert_eq!(gw.sent.lock().unwrap().last().unwrap().0, 200);
    assert!(c.chat.rows[0].text.starts_with(says), "never left redacted");
}

fn account(url: &str, token: &str) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        oauth: false,
        profile: "default".into(),
    }
}

#[test]
fn another_account_neither_sees_nor_keeps_the_chats() {
    let folder = Folder::new();
    let saved = folder.chats();
    let url = "https://saved-accounts.example.test";
    let (ann, bob) = (account(url, "ann-token"), account(url, "bob-token"));
    let of_ann = saved.place(&ann, "a").unwrap();
    saved.save(&of_ann, Some("\"1\""), br#"{"n":1}"#, &ann);
    let of_bob = saved.place(&bob, "a").unwrap();
    assert!(saved.load(&of_ann).is_some() && saved.load(&of_bob).is_none());
    // Another gateway or another agent is another chat as well.
    let other = account("https://saved-other.example.test", "ann-token");
    assert!(saved.load(&saved.place(&other, "a").unwrap()).is_none());
    let mut agent = ann.clone();
    agent.profile = "birch".into();
    assert!(saved.load(&saved.place(&agent, "a").unwrap()).is_none());
    saved.save(&of_bob, None, br#"{"n":2}"#, &bob);
    assert!(saved.load(&of_bob).is_some() && saved.load(&of_ann).is_none());
    assert!(
        saved.place(&account(url, ""), "a").is_none(),
        "nobody signed in"
    );
}

#[test]
fn removed_chats_and_gateways_leave_nothing_even_when_a_read_is_under_way() {
    let folder = Folder::new();
    let saved = folder.chats();
    let one = account("https://saved-one.example.test", "tok");
    let two = account("https://saved-two.example.test", "tok");
    let put = |a: &Connection, sid: &str| {
        let place = saved.place(a, sid).unwrap();
        saved.save(&place, None, b"{}", a);
        assert!(saved.load(&place).is_some());
        place
    };
    let (a, b, c) = (put(&one, "a"), put(&one, "b"), put(&two, "c"));
    let late = saved.place(&one, "a").unwrap();
    saved.forget_chat("Default", "a");
    wait(|| saved.load(&a).is_none());
    saved.save(&late, None, b"{}", &one);
    assert!(
        saved.load(&a).is_none(),
        "a late reply does not bring it back"
    );
    assert!(saved.load(&b).is_some());

    // Signing out, or removing the connection, ends in the credential store.
    OWN.set(Some(Arc::clone(&saved)));
    let mut store = crate::credentials::CredentialStore::ephemeral();
    let _ = store.clear_url(&one.url);
    assert!(saved.load(&b).is_none() && saved.load(&c).is_some());
    let _ = store.clear_oauth(&two.url);
    assert!(folder.files().is_empty());
    OWN.set(None);
}

#[test]
fn deleting_a_chat_removes_its_file() {
    let (gw, folder) = (tagged(40), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 40);
    folder.file();
    // A chat of an agent that is not open goes too, and no other one.
    let mut birch = c.connection.clone().unwrap();
    birch.profile = "birch".into();
    let saved = c.reader.saved.clone().unwrap();
    saved.save(&saved.place(&birch, "b").unwrap(), None, b"{}", &birch);
    assert_eq!(folder.files().len(), 2);
    c.remove_stored_session("birch", "b");
    wait(|| folder.files().len() == 1);
    c.remove_stored_session("default", "a");
    wait(|| folder.files().is_empty());
}

#[test]
fn old_and_surplus_chats_go_first_in_first_out() {
    let folder = Folder::new();
    let saved = folder.chats();
    let me = account("https://saved-limits.example.test", "tok");
    let day = Duration::from_secs(24 * 60 * 60);
    let places: Vec<_> = (0..6u32)
        .map(|age| {
            let place = saved.place(&me, &age.to_string()).unwrap();
            saved.save(&place, None, br#"{"text":"some words"}"#, &me);
            let file = fs::File::options()
                .append(true)
                .open(place.identity.join(&place.file))
                .unwrap();
            file.set_modified(SystemTime::now() - day * age).unwrap();
            place
        })
        .collect();
    let there = || {
        places
            .iter()
            .map(|p| p.identity.join(&p.file).exists())
            .collect::<Vec<_>>()
    };
    let size = places[0]
        .identity
        .join(&places[0].file)
        .metadata()
        .unwrap()
        .len();
    let limits = |files, bytes, days: u32| Limits {
        files,
        bytes,
        age: day * days,
    };
    saved.prune(limits(100, 1 << 20, 4));
    assert_eq!(there(), [true, true, true, true, false, false]);
    saved.prune(limits(100, size * 3, 30));
    assert_eq!(there(), [true, true, true, false, false, false]);
    // A chat the gateway confirmed counts as just used.
    saved.touch(&places[2]);
    saved.prune(limits(2, 1 << 20, 30));
    assert_eq!(there(), [true, false, true, false, false, false]);
}

#[test]
fn chat_deleted_elsewhere_is_removed_when_the_gateway_says_so() {
    let (gw, folder) = (tagged(40), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 40);
    folder.file();
    gw.stored.lock().unwrap().0 = 0;
    let (mut c, mut rx) = started(&gw, &folder);
    c.open_session_in_place("a");
    take_rpc(&mut rx, "session.resume");
    wait_gone(&mut c, &folder);
}

fn wait_gone(c: &mut Client, folder: &Folder) {
    for _ in 0..1_000 {
        c.poll_history(|| {});
        if folder.files().is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the file is still there");
}

#[cfg(unix)]
#[test]
fn unix_rights_cover_files_and_every_folder_and_tighten_loose_dirs() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let folder = Folder::new();
    let saved = folder.chats();
    let me = account("https://rights.example.test", "tok-rights");
    let place = saved.place(&me, "chat-1").unwrap();
    fs::create_dir_all(&place.gateway).unwrap();
    fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&place.gateway, fs::Permissions::from_mode(0o755)).unwrap();

    saved.save(&place, None, br#"{"text":"hello"}"#, &me);
    let file = place.identity.join(&place.file);
    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder.0), 0o700, "saved-chats root");
    assert_eq!(mode(&place.gateway), 0o700, "gateway folder");
    assert_eq!(mode(&place.identity), 0o700, "identity folder");
    assert_eq!(mode(&file), 0o600, "chat file");

    // `touch` must not follow a symlink planted at the file's path.
    let outside = folder.0.join("outside.txt");
    fs::write(&outside, b"untouched").unwrap();
    let old = SystemTime::now() - Duration::from_secs(3_600);
    fs::File::options()
        .write(true)
        .open(&outside)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let before = fs::metadata(&outside).unwrap().modified().unwrap();
    fs::remove_file(&file).unwrap();
    symlink(&outside, &file).unwrap();
    saved.touch(&place);
    assert_eq!(fs::metadata(&outside).unwrap().modified().unwrap(), before);
}

#[test]
fn sign_out_removed_connection_account_change_and_offline_reconcile() {
    let folder = Folder::new();
    let saved = folder.chats();
    let url_a = "https://gw-a.example.test";
    let url_b = "https://gw-b.example.test";
    let ann = account(url_a, "tok-ann");
    let bob = account(url_a, "tok-bob");
    let on_b = account(url_b, "tok-other-gw");

    saved.save(&saved.place(&ann, "1").unwrap(), None, b"{}", &ann);
    saved.save(&saved.place(&on_b, "2").unwrap(), None, b"{}", &on_b);
    assert_eq!(folder.files().len(), 2);

    // Account switch while closed: connecting as bob drops ann's folder before bob saves anything.
    let old_identity = saved.place(&ann, "1").unwrap().identity;
    saved.sweep_other_identities(&bob);
    // The worker removes the file before removing its parent directory.
    wait(|| !old_identity.exists());
    assert_eq!(folder.files().len(), 1);

    // Re-add on gw-a, then remove gw-b while closed: next-start reconcile keeps only gw-a.
    saved.save(&saved.place(&bob, "3").unwrap(), None, b"{}", &bob);
    assert_eq!(folder.files().len(), 2);
    saved.keep_only_gateways(&[url_a.to_owned()]);
    assert_eq!(folder.files().len(), 1);
    assert!(saved.place(&on_b, "2").is_some_and(|p| !p.gateway.exists()));

    // Sign-out via CredentialStore::clear_url and clear_oauth both wipe that gateway.
    OWN.with_borrow_mut(|slot| *slot = Some(Arc::clone(&saved)));
    let mut store = crate::credentials::CredentialStore::ephemeral();
    let _ = store.clear_url(url_a);
    assert!(folder.files().is_empty());
    saved.save(&saved.place(&bob, "4").unwrap(), None, b"{}", &bob);
    assert_eq!(folder.files().len(), 1);
    let _ = store.clear_oauth(url_a);
    OWN.with_borrow_mut(|slot| *slot = None);
    assert!(folder.files().is_empty());

    // Deleted-id notification removes the saved copy even before opening the chat.
    saved.save(&saved.place(&bob, "del-1").unwrap(), None, b"{}", &bob);
    saved.forget_chat("default", "del-1");
    wait(|| folder.files().is_empty());
}

#[test]
fn real_limits_200_chats_32_mb_and_30_days_delete_files() {
    let folder = Folder::new();
    let saved = folder.chats();
    let me = account("https://real-limits.example.test", "tok-real");
    let now = SystemTime::now();
    let day = Duration::from_secs(24 * 60 * 60);

    // 1) 200-chat cap: 205 files -> oldest 5 removed (and empty dirs cleaned later).
    for i in 0..205u32 {
        let p = saved.place(&me, &format!("c-{i}")).unwrap();
        let path = p.identity.join(&p.file);
        atomic_write_0600(&path, br#"{"v":1,"sum":"x"}\n{}"#).unwrap();
        fs::File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(u64::from(i) * 10))
            .unwrap();
    }
    saved.prune(LIMITS);
    assert_eq!(folder.files().len(), 200);
    for i in 200..205u32 {
        let p = saved.place(&me, &format!("c-{i}")).unwrap();
        assert!(!p.identity.join(&p.file).exists());
    }

    // 2) 32 MB cap: 70 files of 512 KiB (~35 MiB) -> total drops to <= 32 MiB.
    fs::remove_dir_all(&folder.0).unwrap();
    let chunk = vec![b'a'; 512 * 1024];
    for i in 0..70u32 {
        let p = saved.place(&me, &format!("b-{i}")).unwrap();
        let path = p.identity.join(&p.file);
        atomic_write_0600(&path, &chunk).unwrap();
        fs::File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(u64::from(i) * 10))
            .unwrap();
    }
    saved.prune(LIMITS);
    let total: u64 = folder
        .files()
        .iter()
        .map(|f| fs::metadata(f).unwrap().len())
        .sum();
    assert!(total <= 32 * 1024 * 1024, "total bytes {total}");
    assert_eq!(folder.files().len(), 64);

    // 3) 30-day cap: 31-day-old file is deleted and empty parent dirs are cleaned up.
    fs::remove_dir_all(&folder.0).unwrap();
    let old_p = saved.place(&me, "ancient").unwrap();
    saved.save(&old_p, None, br#"{"text":"old"}"#, &me);
    let old_file = old_p.identity.join(&old_p.file);
    fs::File::options()
        .append(true)
        .open(&old_file)
        .unwrap()
        .set_modified(now - day * 31)
        .unwrap();
    assert!(
        saved.load(&old_p).is_none(),
        "load rejects & removes expired"
    );
    assert!(!old_file.exists());
    saved.save(&old_p, None, br#"{"text":"old"}"#, &me);
    fs::File::options()
        .append(true)
        .open(&old_file)
        .unwrap()
        .set_modified(now - day * 31)
        .unwrap();
    saved.prune(LIMITS);
    assert!(folder.files().is_empty());
    assert!(!old_p.gateway.exists(), "empty gateway dir cleaned");
}

#[test]
fn one_use_and_unauthenticated_and_oauth_without_user_are_never_saved() {
    let (gw, folder) = (tagged(20), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    c.one_use = true;
    open_listed(&mut c, &mut rx, 20);
    settle(&mut c);
    std::thread::sleep(Duration::from_millis(50));
    assert!(folder.files().is_empty(), "one-use chat must not be saved");

    let saved = folder.chats();
    let anon = account("https://anon.example.test", "");
    assert!(saved.place(&anon, "1").is_none());
    let mut no_user = account("https://no-user.example.test", "");
    no_user.oauth = true;
    assert!(saved.place(&no_user, "1").is_none());
}

fn all_bytes_under(root: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = entry.path();
            if let Some(n) = p.file_name().and_then(|n| n.to_str()) {
                out.extend_from_slice(n.as_bytes());
                out.push(b'\n');
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            } else if let Ok(data) = fs::read(&p) {
                out.extend_from_slice(&data);
                out.push(b'\n');
            }
        }
    }
    out
}

#[test]
fn secrets_in_prompts_tool_output_and_connection_urls_do_not_land_on_disk() {
    let folder = Folder::new();
    let saved = folder.chats();
    let gw_pw = "GwUrlPass9988";
    let gw_tok = "BearerGwTok7766";
    let url = format!("https://alice:{gw_pw}@secret-scan.example.test:8443");
    let me = account(&url, gw_tok);
    let place = saved.place(&me, "scan").unwrap();

    let openai = concat!("sk", "-proj-SynthOpenAiKey0123456789abcdef");
    let github = concat!("ghp", "_SynthGitHubPat0123456789abcdefghij");
    let payload = json!({
        "messages": [
            {
                "role": "user",
                "content": format!(
                    "password=PromptEqPass11 password: \"PromptQPass22\" {openai} {github}"
                )
            },
            {
                "role": "tool",
                "content": concat!(
                    "Authorization: Bearer ToolHdrTok33\n",
                    "Set-Cookie: sid=CookieSecret44; HttpOnly\n",
                    "postgres://admin:PgConnPass55@db.example.test/app\n",
                    "redis://:RedisConnPass66@cache.example.test:6379/0\n",
                    "https://user:HttpConnPass77@api.example.test/v1?api_key=QueryKey88&token=QueryTok99\n"
                )
            },
            {
                "role": "tool",
                "tool_args": { "password": "JsonObjPass00", "note": gw_pw, "tok": gw_tok }
            }
        ]
    });
    let raw = serde_json::to_vec(&payload).unwrap();
    saved.save(&place, Some("\"etag-1\""), &raw, &me);
    let hay = String::from_utf8_lossy(&all_bytes_under(&folder.0)).into_owned();
    let needles = [
        gw_pw,
        gw_tok,
        openai,
        github,
        "PromptEqPass11",
        "PromptQPass22",
        "ToolHdrTok33",
        "CookieSecret44",
        "PgConnPass55",
        "RedisConnPass66",
        "HttpConnPass77",
        "QueryKey88",
        "QueryTok99",
        "JsonObjPass00",
        "secret-scan.example.test",
    ];
    for needle in needles {
        assert!(!hay.contains(needle), "secret leaked into folder: {needle}");
    }
    // Redacted entry drops its ETag so the next load refreshes cleanly from the gateway.
    if let Some(loaded) = saved.load(&place) {
        assert!(loaded.etag.is_none());
    }
}

#[test]
fn revoked_401_on_next_start_removes_saved_copy() {
    use std::io::Write;
    use std::net::TcpListener;

    let folder = Folder::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut s, &mut buf);
            let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
        }
    });
    let (mut c, _rx) = modern_client(&base, "default");
    c.reader.saved = Some(folder.chats());
    let a = c.connection.clone().unwrap();
    let saved = folder.chats();
    saved.save(&saved.place(&a, "a").unwrap(), None, b"{}", &a);
    assert_eq!(folder.files().len(), 1);
    c.open_session_in_place("a");
    wait_gone(&mut c, &folder);
    let _ = server.join();
}

/// Opening a chat asks for its place on the main thread, while a copy may be on its way to disk.
#[test]
fn finding_the_place_of_a_copy_never_waits_for_the_disk() {
    let folder = Folder::new();
    let saved = folder.chats();
    let busy = saved.lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let other = Arc::clone(&saved);
    std::thread::spawn(move || {
        let me = account("https://saved-busy.example.test", "tok");
        let found = other.place(&me, "a").is_some();
        other.forget_chat("default", "a");
        let _ = tx.send(found);
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(true));
    drop(busy);
}

/// Files carry the agent's name on its own machine, whatever this app calls it.
#[test]
fn deleting_a_chat_of_another_machine_removes_its_copy() {
    let folder = Folder::new();
    let saved = folder.chats();
    let far = account("https://saved-far.example.test", "tok");
    let place = saved.place(&far, "a").unwrap();
    saved.save(&place, None, b"{}", &far);
    assert!(saved.load(&place).is_some());
    let mut c = Client::new(tokio::sync::mpsc::unbounded_channel().0);
    c.reader.saved = Some(Arc::clone(&saved));
    c.forget_saved_chat(&crate::remote_owner::encode("far", "default"), "a");
    wait(|| saved.load(&place).is_none());
}

/// Repeated sync polls never rewrite a saved chat copy, a 304 keeps the same file, and `Copy::keep`
/// returns without waiting for the disk lock.
#[test]
fn repeated_syncs_and_keep_never_rewrite_or_block_main_thread() {
    let (gw, folder) = (tagged(30), Folder::new());
    let (mut c, mut rx) = started(&gw, &folder);
    open_listed(&mut c, &mut rx, 30);
    let file = folder.file();
    let before_meta = fs::metadata(&file).unwrap();
    #[cfg(unix)]
    let before_ino = std::os::unix::fs::MetadataExt::ino(&before_meta);
    let before_mtime = before_meta.modified().unwrap();
    let before_len = before_meta.len();
    for _ in 0..50 {
        c.poll_history(|| {});
    }
    let after_meta = fs::metadata(&file).unwrap();
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&after_meta),
        before_ino,
        "repeated syncs must not rewrite the saved copy"
    );
    assert_eq!(
        (after_meta.len(), after_meta.modified().unwrap()),
        (before_len, before_mtime)
    );

    // Reopening against a 304 keeps the existing file without rewriting it.
    let (mut c2, _rx2) = started(&gw, &folder);
    let _ = first_sight(&mut c2);
    settle(&mut c2);
    assert_eq!(gw.sent.lock().unwrap().last(), Some(&(304, 0)));
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(&file).unwrap()),
        before_ino,
        "304 confirmation must not rewrite the saved copy"
    );

    // `Copy::keep` schedules the write off-thread and never waits on the disk mutex.
    let keep_folder = Folder::new();
    let saved = keep_folder.chats();
    let me = account("https://saved-keep.example.test", "tok");
    let copy = Copy::new(Some(Arc::clone(&saved)), &me, "b", false).unwrap();
    let place = copy.place.clone();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = rt.handle().clone();
    let busy = saved.lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let me_bg = me.clone();
    std::thread::spawn(move || {
        let _enter = handle.enter();
        copy.keep(
            http::Body {
                bytes: b"{\"ok\":true}".to_vec(),
                etag: Some("\"e1\"".into()),
                ..Default::default()
            },
            &me_bg,
        );
        let _ = tx.send(());
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(()));
    drop(busy);
    wait(|| saved.load(&place).is_some());
}
