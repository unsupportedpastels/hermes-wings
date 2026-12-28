use super::*;

#[test]
fn code_links_and_identifiers_are_not_read_out() {
    for (text, want) in [
        (
            "Run this:\n\n```sh\nrm -rf x\n```\n\nThen **rest**.",
            "Run this. Then rest.",
        ),
        ("Code:\n```\nstill open", "Code."),
        (
            "See [the guide](https://x.dev/a_b) or https://x.dev/q?a=1.",
            "See the guide or .",
        ),
        ("Use `cargo test` now 🎉", "Use cargo test now"),
        ("Saved to MEDIA:/tmp/a-b.png. Done", "Saved to . Done"),
        (
            "I changed src/main.rs and commit 73688014f78.",
            "I changed and commit .",
        ),
        ("# Title\n\n- one\n- two", "Title. one two"),
        (
            "On 2026-09-28 call 941-555-8319 or a@b.io",
            "On 2026-09-28 call 941-555-8319 or a@b.io",
        ),
        (
            "It is well-known that 3.5 beats 1,000.",
            "It is well-known that 3.5 beats 1,000.",
        ),
        ("(o_o) Thinking... Yes.", "Yes."),
        ("Operation interrupted: waiting (3s).\nOk.", "Ok."),
        (
            "| Model | Price |\n|---|---:|\n| a | 1 |\n\nPick one.",
            "Model, Price. Pick one.",
        ),
        ("Ein Silben-\ntrenner", "Ein Silbentrenner"),
        ("```\nonly code\n```", ""),
        ("👍", ""),
        ("你好。再见！", "你好。再见！"),
    ] {
        assert_eq!(speakable(text), want, "{text:?}");
    }
    // Nothing here may panic on odd input.
    for text in [
        "[",
        "[a](",
        "`",
        "Ünï_ö",
        "é~",
        "(…)",
        "operation interrupteé",
        "|",
        "~/",
        "-\n-",
    ] {
        let _ = speakable(text);
    }
}

#[test]
fn sentences_come_out_whole_and_in_order() {
    let text = "It works e.g. on Linux and macOS. She said \"yes, it does!\" Then more";
    let mut cut = Sentences::default();
    let mut out = Vec::new();
    for c in text.chars() {
        out.extend(cut.push(&c.to_string()));
    }
    let want = [
        "It works e.g. on Linux and macOS.",
        "She said \"yes, it does!\"",
    ];
    assert_eq!(out, want);
    assert!(!cut.rests_on_a_sentence());
    assert_eq!(cut.flush().as_deref(), Some("Then more"));
    assert_eq!(cut.flush(), None);
    cut.push("Let me check.");
    assert!(cut.rests_on_a_sentence());
}

#[test]
fn code_and_tables_are_never_cut_into_sentences() {
    let reply = "Here is the script you asked for.\n\n```sh\n# First stop the old server. Then wait. \
                 \necho \"All done now, really. Yes.\" \n```\n\n| Step | Result |\n|---|---|\n\
                 | Build. | It passed. Twice. |\n\nTell me when you have run it. `ls` is enough to check. ";
    // However the reply is split while it streams, only the prose is said.
    for size in [1, 7, 50, reply.len()] {
        let (mut cut, mut said) = (Sentences::default(), Vec::new());
        let mut at = 0;
        while at < reply.len() {
            let end = (at + size).min(reply.len());
            said.extend(cut.push(&reply[at..end]));
            if reply[..end].matches("```").count() == 1 {
                assert!(!cut.rests_on_a_sentence(), "{:?}", &reply[..end]);
            }
            at = end;
        }
        said.extend(cut.flush());
        let said: Vec<String> = said.iter().map(|s| speakable(s)).collect();
        assert_eq!(
            said.join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            "Here is the script you asked for. Step, Result. Tell me when you have run it. ls is \
             enough to check.",
            "pieces of {size}"
        );
    }
}
