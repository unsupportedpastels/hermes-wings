use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use super::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wings-spell-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self) -> PathBuf {
        self.0.join(CUSTOM_DICTIONARY_FILE)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn set(words: &[&str]) -> HashSet<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

#[test]
fn word_gate_accepts_single_words_only() {
    for (raw, want) in [
        ("hermes", "hermes"),
        ("  Wings\n", "Wings"),
        ("don't", "don't"),
        ("l\u{2019}eau", "l\u{2019}eau"),
        ("well-known", "well-known"),
        ("h2o", "h2o"),
        ("Stra\u{df}e", "Stra\u{df}e"),
        ("cafe\u{301}", "cafe\u{301}"),
        (
            "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}",
            "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}",
        ),
    ] {
        assert_eq!(normalize_dictionary_word(raw).as_deref(), Some(want));
    }
    for bad in [
        "",
        "   ",
        "two words",
        "123",
        "'tis",
        "dogs'",
        "-x",
        "x-",
        "a/b",
        "../etc",
        "<b>",
        "a\0b",
        "a\nb",
        "a_b",
        "a.b",
    ] {
        assert_eq!(normalize_dictionary_word(bad), None, "{bad:?}");
    }
    let max = "a".repeat(MAX_DICTIONARY_WORD_LEN);
    assert!(normalize_dictionary_word(&max).is_some());
    assert!(normalize_dictionary_word(&format!("{max}a")).is_none());
    // Length counts UTF-16 units, so 33 astral letters (66 units) are too long.
    assert!(normalize_dictionary_word(&"\u{10400}".repeat(32)).is_some());
    assert!(normalize_dictionary_word(&"\u{10400}".repeat(33)).is_none());
}

#[test]
fn word_lookup_by_offset_respects_boundaries() {
    let text = "say 'h\u{e9}llo' well-known";
    let hello = 5..11;
    for at in [5, 6, 8, 11] {
        assert_eq!(
            word_at_byte_offset(text, at),
            Some((hello.clone(), "h\u{e9}llo")),
            "offset {at}"
        );
    }
    assert_eq!(word_at_byte_offset(text, 0), Some((0..3, "say")));
    assert_eq!(word_at_byte_offset(text, 3), Some((0..3, "say")));
    // Before the opening quote, inside a character, and past the end.
    assert_eq!(word_at_byte_offset(text, 4), None);
    assert_eq!(word_at_byte_offset(text, 7), None);
    assert_eq!(word_at_byte_offset(text, text.len() + 1), None);
    assert_eq!(
        word_at_byte_offset(text, text.len()),
        Some((13..23, "well-known"))
    );
    assert_eq!(word_at_byte_offset("a  b", 2), None);
    assert_eq!(word_at_byte_offset("--", 1), None);
    assert_eq!(word_at_byte_offset("", 0), None);
}

#[test]
fn check_filters_and_caps_suggestions() {
    let none = HashSet::new();
    let raw = [
        "the", "teh", "", "the", "tea", "a\u{7}b", "ten", "tech", "eh", "tee",
    ];
    let lookup = |_: &str| Some(raw.iter().map(|s| (*s).to_owned()).collect());
    assert_eq!(
        check_word_with("teh", &none, lookup).unwrap(),
        ["the", "tea", "ten", "tech", "eh"]
    );
    assert_eq!(check_word_with("ok", &none, |_| None), None);
    assert_eq!(
        check_word_with("zzz", &none, |_| Some(Vec::new())),
        Some(Vec::new())
    );
}

#[test]
fn check_skips_custom_and_uncheckable_words() {
    let custom = set(&["wings", "GPUI"]);
    let hit = |_: &str| Some(vec!["x".to_owned()]);
    for skipped in ["wings", "Wings", "GPUI", "two words", "42"] {
        assert_eq!(check_word_with(skipped, &custom, hit), None, "{skipped}");
    }
    assert!(check_word_with("gpui", &custom, hit).is_some());
}

#[test]
fn public_entry_points_are_inert_under_the_guard() {
    let dir = TempDir::new();
    assert!(real_spellcheck_denied());
    assert!(!spellcheck_available());
    assert_eq!(check_word("teh", &HashSet::new()), None);
    assert_eq!(misspelling_at("teh", 1, &HashSet::new()), None);
    assert_eq!(add_custom_word(&dir.0, "wings").unwrap_err(), DENIED);
    assert_eq!(remove_custom_word(&dir.0, "wings").unwrap_err(), DENIED);
    assert!(!dir.file().exists());
    fs::write(dir.file(), "wings\n").unwrap();
    assert!(load_custom_dictionary(&dir.0).is_empty());
}

#[test]
fn dictionary_round_trips_and_leaves_no_partial_files() {
    let dir = TempDir::new();
    let nested = dir.0.join("cfg");
    let words = || read_words_in(&nested).unwrap();
    assert!(words().is_empty());
    assert_eq!(update_word_in(&nested, "wings", false), Ok(false));
    assert!(!nested.exists());
    assert_eq!(update_word_in(&nested, " wings ", true), Ok(true));
    assert_eq!(update_word_in(&nested, "na\u{ef}ve", true), Ok(true));
    assert_eq!(update_word_in(&nested, "wings", true), Ok(true));
    assert_eq!(words(), ["wings", "na\u{ef}ve"]);
    assert_eq!(update_word_in(&nested, "wings", false), Ok(true));
    assert_eq!(words(), ["na\u{ef}ve"]);
    assert!(update_word_in(&nested, "two words", true).is_err());
    assert_eq!(update_word_in(&nested, "na\u{ef}ve", false), Ok(true));
    assert_eq!(fs::read(nested.join(CUSTOM_DICTIONARY_FILE)).unwrap(), b"");
    assert_eq!(fs::read_dir(&nested).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(nested.join(CUSTOM_DICTIONARY_FILE)), 0o600);
        assert_eq!(mode(nested.clone()), 0o700);
    }
}

#[test]
fn dictionary_reads_skip_junk_and_refuse_bad_files() {
    let dir = TempDir::new();
    fs::write(dir.file(), b"ok\r\n\nnot ok\nok\n\xff\xfe\nfine\n").unwrap();
    assert_eq!(read_words_in(&dir.0).unwrap(), ["ok", "fine"]);

    // An oversized file is left alone instead of being replaced by a one-word dictionary.
    let big = vec![b'a'; usize::try_from(MAX_DICTIONARY_BYTES).unwrap() + 1];
    fs::write(dir.file(), &big).unwrap();
    assert!(update_word_in(&dir.0, "wings", true).is_err());
    assert_eq!(fs::read(dir.file()).unwrap().len(), big.len());

    let full: Vec<String> = (0..MAX_CUSTOM_WORDS).map(|i| format!("w{i}")).collect();
    fs::write(dir.file(), full.join("\n")).unwrap();
    assert!(update_word_in(&dir.0, "extra", true).is_err());
    assert_eq!(update_word_in(&dir.0, "w7", true), Ok(true));

    fs::remove_file(dir.file()).unwrap();
    fs::create_dir(dir.file()).unwrap();
    assert!(update_word_in(&dir.0, "wings", true).is_err());
}

#[test]
fn dictionary_rejects_add_exceeding_byte_limit_without_corrupting_file() {
    let dir = TempDir::new();
    let word = |i: usize| format!("{}{i:04}", "界".repeat(60));
    let words: Vec<String> = (0..5_667).map(word).collect();
    write_words_in(&dir.0, &words).unwrap();
    let before_bytes = fs::read(dir.file()).unwrap();
    assert_eq!(before_bytes.len(), 1_048_395);

    let err = update_word_in(&dir.0, &word(5_667), true).unwrap_err();
    assert_eq!(err, TOO_LARGE);
    assert_eq!(fs::read(dir.file()).unwrap(), before_bytes);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    assert_eq!(read_words_in(&dir.0).unwrap().len(), 5_667);

    // Existing entries remain removable after the rejected add.
    assert_eq!(update_word_in(&dir.0, &word(0), false), Ok(true));
    assert_eq!(read_words_in(&dir.0).unwrap().len(), 5_666);

    // Exact 1 MiB (including trailing LF) fits; one extra byte from the trailing LF is rejected.
    let fit = TempDir::new();
    let mut packed = words;
    // 1_048_395 + 180 + 1 == 1_048_576 bytes, using a valid 60-char CJK word.
    packed.push("界".repeat(60));
    write_words_in(&fit.0, &packed).unwrap();
    assert_eq!(fs::read(fit.file()).unwrap().len(), 1_048_576);
    assert_eq!(update_word_in(&fit.0, "a", true).unwrap_err(), TOO_LARGE);

    // Without the trailing LF 1_048_576 bytes would fit; the LF pushes it to 1_048_577.
    let no_lf = TempDir::new();
    let mut edge: Vec<String> = (0..5_667).map(word).collect();
    edge.push(format!("{}a", "界".repeat(60)));
    assert_eq!(
        write_words_in(&no_lf.0, &edge).unwrap_err().to_string(),
        TOO_LARGE
    );
    assert!(!no_lf.file().exists());
}

#[test]
fn dictionary_remove_preserves_entries_past_add_limit() {
    let dir = TempDir::new();
    let words: Vec<String> = (0..=MAX_CUSTOM_WORDS).map(|i| format!("w{i}")).collect();
    fs::write(dir.file(), format!("{}\n", words.join("\n"))).unwrap();

    assert!(update_word_in(&dir.0, "extra", true).is_err());
    assert_eq!(update_word_in(&dir.0, "w10000", true), Ok(true));
    assert_eq!(update_word_in(&dir.0, "w7", false), Ok(true));

    let remaining = read_words_in(&dir.0).unwrap();
    assert_eq!(remaining.len(), MAX_CUSTOM_WORDS);
    assert!(!remaining.iter().any(|w| w == "w7"));
    assert!(remaining.iter().any(|w| w == "w10000"));
    assert!(update_word_in(&dir.0, "extra", true).is_err());
}

#[cfg(unix)]
#[test]
fn dictionary_refuses_symlinks() {
    let dir = TempDir::new();
    let target = dir.0.join("target.txt");
    fs::write(&target, "secret\n").unwrap();
    std::os::unix::fs::symlink(&target, dir.file()).unwrap();
    assert!(read_words_in(&dir.0).is_err());
    assert!(update_word_in(&dir.0, "wings", true).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "secret\n");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::backend::{find_tool_in, lang_from_locale, parse_tool_reply, run_tool};
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    #[test]
    fn locale_tags_are_reduced_and_validated() {
        let tag = |s| lang_from_locale(s);
        assert_eq!(tag("de_DE.UTF-8@euro").as_deref(), Some("de_DE"));
        assert_eq!(tag("en").as_deref(), Some("en"));
        for bad in ["", "C", "C.UTF-8", "POSIX", "../x", "-d_x", "en US"] {
            assert_eq!(tag(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn pipe_replies_parse() {
        let head = "@(#) International Ispell Version 3.2.06\n";
        let p = |s: &str| parse_tool_reply(&format!("{head}{s}\n\n"));
        assert_eq!(p("& teh 2 1: the, tea").unwrap(), ["the", "tea"]);
        assert_eq!(p("# zzzz 1"), Some(Vec::new()));
        for ok in ["*", "+ run", "-", ""] {
            assert_eq!(p(ok), None, "{ok:?}");
        }
        assert_eq!(parse_tool_reply(""), None);
    }

    // Serialize script creation against concurrent `Command::spawn` forks to avoid Linux `ETXTBSY`.
    static SPAWN_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn tool_is_found_on_absolute_path_and_receives_plain_arguments() {
        let _guard = SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = TempDir::new();
        let bin = dir.0.join("hunspell");
        fs::write(&bin, "#!/bin/sh\nread -r w\necho \"$* $w\"\n").unwrap();
        assert_eq!(find_tool_in(dir.0.as_os_str()), None);
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_tool_in(dir.0.as_os_str()), Some(bin.clone()));
        assert_eq!(find_tool_in("relative".as_ref()), None);
        let out = run_tool(&bin, "en_US", "don't", Duration::from_secs(30));
        assert_eq!(out.as_deref(), Some("-a -d en_US ^don't\n"));
    }

    #[test]
    fn stalled_tool_is_abandoned() {
        let _guard = SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = TempDir::new();
        let bin = dir.0.join("hunspell");
        fs::write(&bin, "#!/bin/sh\nexec sleep 600\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            run_tool(&bin, "en_US", "a", Duration::from_millis(20)),
            None
        );
    }
}
