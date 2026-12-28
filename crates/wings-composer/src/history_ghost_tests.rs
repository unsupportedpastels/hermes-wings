//! Unit tests for [`crate::history_ghost`] and [`crate::history_redact`] parity against
//! Hermes Desktop `28e866ada7` (`history-ghost.test.tsx`, `prompt-history.test.ts`,
//! `shared-history.tsx`, `browser-client-log-redaction.ts`).

use gpui::{Keystroke, Modifiers, Styled, px};
use wings_tokens::generated::colors;
use wings_ui::{Theme, ThemeSkin};

use super::*;
use crate::draft::Draft;
use crate::input::paste_text;
use crate::model::{ComposerMenu, ComposerState};

fn ks(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        key: key.to_owned(),
        modifiers,
        key_char: None,
    }
}

fn synthetic_sk() -> String {
    format!("{}{}-0000", "sk", "-made-up-key")
}

#[test]
fn suggest_from_history_matches_last_line_newest_first_case_sensitive() {
    let entries = [
        "fix the lint errors",
        "deploy staging\nfix the tests in gateway/",
        "fix the tests",
    ];
    assert_eq!(
        suggest_from_history("fix the", &entries),
        Some(" lint errors")
    );
    assert_eq!(
        suggest_from_history("notes:\nfix the t", &entries),
        Some("ests in gateway/")
    );
    assert_eq!(suggest_from_history("fix the lint errors", &entries), None);
    assert_eq!(suggest_from_history("", &entries), None);
    assert_eq!(suggest_from_history("   ", &entries), None);
    assert_eq!(suggest_from_history("fix the\n   ", &entries), None);
    assert_eq!(suggest_from_history("Fix", &entries), None);

    // Within one multiline entry, the newest (bottom) line wins.
    let multi = ["first alpha\nfirst beta"];
    assert_eq!(suggest_from_history("first ", &multi), Some("beta"));

    // Multi-byte UTF-8 boundaries never split or panic.
    let utf8 = ["café crème", "🚀 launch pad"];
    assert_eq!(suggest_from_history("café", &utf8), Some(" crème"));
    assert_eq!(suggest_from_history("🚀 l", &utf8), Some("aunch pad"));
}

#[test]
fn derive_and_merge_history_orders_session_first_and_filters_credentials() {
    let secret = format!("use {} for staging", synthetic_sk());
    let msgs = [
        (true, "use the staging box"),
        (false, "use assistant reply"),
        (true, "   "),
        (true, secret.as_str()),
        (true, "  deploy canary  "),
    ];
    let session = derive_user_history(msgs.into_iter());
    assert_eq!(
        session,
        vec!["deploy canary", secret.as_str(), "use the staging box"]
    );

    let shared = ["use shared target", "deploy prod"];
    let merged = merge_history_candidates(&session, &shared);
    assert_eq!(
        merged,
        vec![
            "deploy canary",
            "use the staging box",
            "use shared target",
            "deploy prod",
        ]
    );
    assert_eq!(
        suggest_from_history("use ", &merged),
        Some("the staging box")
    );
    assert_eq!(suggest_from_history("use sk", &merged), None);
}

#[test]
fn has_credential_shape_matches_desktop_rules_and_keeps_benign_text() {
    let github_tok = format!("{}{}", "ghp", "_0123456789abcdef0123456789abcdef0123");
    let aws_tok = format!("{}{}", "AK", "IAIOSFODNN7EXAMPLE");
    let google_tok = format!("{}{}", "AI", "za012345678901234567890123456789012");
    let slack_tok = format!("{}{}", "xox", "b-1234567890-abcdef");
    let hf_tok = format!("{}{}", "hf", "_abcdefghijklmnopqrstuvwxyz0123");
    let jwt_tok = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sigval";
    let positives = [
        format!("use {} for staging", synthetic_sk()),
        "clone https://alice:pass123@example.com/repo.git".to_owned(),
        "scp user@host.example:mysecret /tmp".to_owned(),
        "open https://example.com/cb?token=abc123&x=1".to_owned(),
        "open https://example.com/cb%3Fapi_key%3Dxyz987".to_owned(),
        "open https://example.com/cb%253Frefresh_token%253Dxyz987".to_owned(),
        "Authorization: Bearer abcdef1234567890".to_owned(),
        "Bearer abcdef1234567890".to_owned(),
        "Basic dXNlcjpwYXNz".to_owned(),
        "x-api-key: raw-header-val".to_owned(),
        "Cookie: sid=xyz123".to_owned(),
        "set-cookie: session=abc".to_owned(),
        "password=notrealval".to_owned(),
        "api_key=\"quoted-val\"".to_owned(),
        "client_secret: 'single-quoted'".to_owned(),
        "token=\"\"".to_owned(),
        "hermes_dashboard_session_token=abc12345".to_owned(),
        github_tok,
        aws_tok,
        google_tok,
        slack_tok,
        hf_tok,
        jwt_tok.to_owned(),
        "sk_live_0123456789ab".to_owned(),
        "xapp-1-0123456789".to_owned(),
        "ya29.a.01234567890123456789".to_owned(),
        format!("AQ.{}", "a".repeat(40)),
        "1//012345678901234567890".to_owned(),
        format!("xai-{}", "a".repeat(30)),
    ];
    for sample in &positives {
        assert!(
            has_credential_shape(sample),
            "expected credential: {sample}"
        );
    }

    let negatives = [
        "",
        "fix the lint errors",
        "use the vault phrase plum-otter-42",
        "use the key for staging",
        "email alice@example.com about deploy",
        "fetch https://example.com/api/v1/items?page=2&limit=10",
        "ssh alice@example.com:2222",
        "https://alice:[REDACTED]@example.com",
        "https://example.com/cb?token=[REDACTED]",
        "https://example.com/cb%3Ftoken%3D%2A%2A%2A",
        "https://example.com/cb%253Ftoken%253D%252A%252A%252A",
        "Authorization: Bearer [REDACTED]",
        "WWW-Authenticate: Bearer realm=example-realm",
        "Bearer short",
        "token=null",
        "password=false",
        "secret=undefined",
        "api_key=true next=1",
        "token=[REDACTED]",
        "my_token=visible",
        "not_sk-made-up-key-0000",
        "日本語の通常プロンプト",
    ];
    for sample in &negatives {
        assert!(!has_credential_shape(sample), "false positive: {sample}");
    }

    // All 28 sensitive URL parameter canonical names trigger when unmasked.
    for param in [
        "access_token",
        "api_key",
        "auth",
        "auth_token",
        "client_secret",
        "code",
        "hermes_session",
        "id_token",
        "jwt",
        "key",
        "passwd",
        "password",
        "private_key",
        "refresh_token",
        "secret",
        "secret_key",
        "security_token",
        "session",
        "session_token",
        "sig",
        "signature",
        "ticket",
        "token",
        "user_token",
        "ws_ticket",
        "x-amz-security-token",
        "x-amz-signature",
        "x-goog-signature",
    ] {
        let url = format!("https://example.com/x?{param}=val");
        assert!(has_credential_shape(&url), "missed url param: {param}");
    }
}

#[test]
fn has_credential_shape_catches_quoted_auth_scheme_header_values() {
    let positives = [
        "Authorization: Bearer \"abc\"",
        "Authorization: Bearer \"opaque-value-1234567890\"",
        "Authorization: Bearer 'opaque-value-1234567890'",
        "Authorization: Bearer \"\"",
        "Authorization: Bearer \"unterminated",
        "Authorization: Basic \"secret\"",
        "Authorization: Basic \"dXNlcjpwYXNz\"",
        "Authorization: Digest \"secret\"",
        "Authorization: Digest \"response-val-12345\"",
        "Proxy-Authorization: Bearer \"opaque-value-12345\"",
        "Proxy-Authorization=Digest 'response-val-12345'",
        "Authorization: BEARER\t\"tab-delimited\"",
        "Authorization: Bearer \"[REDACTED]\"",
        "Authorization: Bearer \"[REDACTED]\"trailing",
        "x-api-key: Bearer \"opaque-value-12345\"",
    ];
    for sample in positives {
        assert!(
            has_credential_shape(sample),
            "expected credential: {sample}"
        );
    }

    // Quoted keys with bare scheme values, standalone quoted schemes, and bare `[REDACTED]` match.
    for sample in [
        "Authorization: \"[REDACTED]\"",
        "Authorization: '[REDACTED]'",
        "\"Authorization\": Bearer \"abc\"",
        "Bearer \"abc\"",
        "Basic \"secret\"",
        "Digest \"secret\"",
    ] {
        assert!(!has_credential_shape(sample), "false positive: {sample}");
    }
}

#[test]
fn has_credential_shape_jwt_scan_stays_linear_on_repeated_dash_eyj() {
    let mut prev_scanned = 0usize;
    for n in [1_000usize, 10_000, 20_000] {
        let bare = "-eyJ".repeat(n);
        let (matched, scanned) = crate::history_redact::jwt_scan_bytes(&bare);
        assert!(!matched, "n={n}");
        assert!(
            scanned <= bare.len(),
            "non-linear bare scan at n={n}: scanned={scanned}, len={}",
            bare.len()
        );
        assert!(scanned >= prev_scanned);
        prev_scanned = scanned;

        let short_tail = format!("{bare}.a");
        let (matched_tail, scanned_tail) = crate::history_redact::jwt_scan_bytes(&short_tail);
        assert!(!matched_tail, "short_tail n={n}");
        assert!(
            scanned_tail <= short_tail.len(),
            "non-linear short_tail scan at n={n}: scanned={scanned_tail}, len={}",
            short_tail.len()
        );
    }

    // Rejected runs never mask a subsequent valid JWT across a delimiter or short dot tail.
    let after_short = format!("{}.a!eyJ0123456789.abcd", "-eyJ".repeat(500));
    assert!(has_credential_shape(&after_short));
    let after_dot = format!("{}.eyJ0123456789.abcd", "-eyJ".repeat(2));
    assert!(has_credential_shape(&after_dot));
    let after_double_dot = "eyJ0123456789..eyJ0123456789.abcd";
    assert!(has_credential_shape(after_double_dot));
    let dot_at_end = format!("{}.abcd", "-eyJ".repeat(500));
    assert!(has_credential_shape(&dot_at_end));
}

#[test]
fn ghost_for_gates_on_focus_composition_caret_end_and_chips() {
    crate::ref_catalog::reset_for_tests();
    let entries = [
        "private suffix",
        "@file:src/main.rs check this",
        "@url:https://x.t inspect changes",
        "@diff inspect changes",
        "/help full diff",
    ];
    assert_eq!(
        ghost_for("priv", 4..4, true, false, &entries),
        Some("ate suffix")
    );
    assert_eq!(ghost_for("priv", 4..4, false, false, &entries), None);
    assert_eq!(ghost_for("priv", 4..4, true, true, &entries), None);
    assert_eq!(ghost_for("priv", 3..3, true, false, &entries), None);
    assert_eq!(ghost_for("priv", 2..4, true, false, &entries), None);
    assert_eq!(
        ghost_for("@file:src/main.rs ch", 20..20, true, false, &entries),
        None
    );
    assert_eq!(
        ghost_for("@url:https://x.t ins", 20..20, true, false, &entries),
        None
    );
    // Colon-less `@diff` stays plain text in Desktop's composer (not a `[data-ref-text]` chip).
    assert_eq!(
        ghost_for("@diff ins", 9..9, true, false, &entries),
        Some("pect changes")
    );
    assert_eq!(ghost_for("/help fu", 8..8, true, false, &entries), None);
}

#[test]
fn accept_key_allows_only_unmodified_right_end_or_tab() {
    assert!(is_accept_key(&ks("right", Modifiers::none())));
    assert!(is_accept_key(&ks("end", Modifiers::none())));
    assert!(is_accept_key(&ks("tab", Modifiers::none())));
    for bad_key in ["escape", "left", "up", "down", "home", "enter", "e"] {
        assert!(
            !is_accept_key(&ks(bad_key, Modifiers::none())),
            "key={bad_key}"
        );
    }
    let mods = [
        Modifiers::shift(),
        Modifiers::control(),
        Modifiers::alt(),
        Modifiers {
            platform: true,
            ..Modifiers::none()
        },
        Modifiers {
            function: true,
            ..Modifiers::none()
        },
    ];
    for m in mods {
        assert!(!is_accept_key(&ks("right", m)), "right mods={m:?}");
        assert!(!is_accept_key(&ks("end", m)), "end mods={m:?}");
        assert!(!is_accept_key(&ks("tab", m)), "tab mods={m:?}");
    }
    // macOS Ctrl+E resolves to MoveEnd in input_keys, but must NOT accept the ghost.
    assert!(!is_accept_key(&ks("e", Modifiers::control())));
}

#[test]
fn ghost_tab_hint_fits_requires_space_for_suffix_gap_and_badge() {
    assert!(ghost_tab_hint_fits(px(40.0), px(80.0), px(28.0), px(154.0)));
    assert!(!ghost_tab_hint_fits(
        px(40.0),
        px(80.0),
        px(28.0),
        px(153.5)
    ));
    assert!(!ghost_tab_hint_fits(
        px(-1.0),
        px(10.0),
        px(20.0),
        px(200.0)
    ));
    assert!(!ghost_tab_hint_fits(px(0.0), px(10.0), px(0.0), px(200.0)));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!ghost_tab_hint_fits(px(bad), px(10.0), px(20.0), px(200.0)));
        assert!(!ghost_tab_hint_fits(px(10.0), px(bad), px(20.0), px(200.0)));
        assert!(!ghost_tab_hint_fits(px(10.0), px(10.0), px(bad), px(200.0)));
        assert!(!ghost_tab_hint_fits(px(10.0), px(10.0), px(20.0), px(bad)));
    }
}

#[test]
fn ghost_fits_on_caret_line_rejects_full_or_non_finite_geometry() {
    assert!(ghost_fits_on_caret_line(px(0.0), px(200.0)));
    assert!(ghost_fits_on_caret_line(px(199.0), px(200.0)));
    assert!(!ghost_fits_on_caret_line(px(199.5), px(200.0)));
    assert!(!ghost_fits_on_caret_line(px(200.0), px(200.0)));
    assert!(!ghost_fits_on_caret_line(px(-1.0), px(200.0)));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!ghost_fits_on_caret_line(px(bad), px(200.0)));
        assert!(!ghost_fits_on_caret_line(px(10.0), px(bad)));
    }
}

#[test]
fn history_ghost_state_accepts_only_painted_and_clears_on_disable_clear_forget() {
    let mut st = HistoryGhostState::new(true);
    assert!(st.set_entries(vec!["private suffix".into(), "private second".into()]));
    assert!(!st.set_entries(vec!["private suffix".into(), "private second".into()]));

    // Never accepts before the matching suffix has actually been painted.
    assert_eq!(
        st.active_suffix("priv", 4..4, true, false),
        Some("ate suffix")
    );
    assert_eq!(st.take_acceptable("priv", 4..4, true, false), None);

    // Mismatched painted suffix is rejected.
    st.set_painted(Some("ate second".into()));
    assert_eq!(st.take_acceptable("priv", 4..4, true, false), None);

    // Exact painted suffix is accepted once and clears painted.
    st.set_painted(Some("ate suffix".into()));
    assert_eq!(
        st.take_acceptable("priv", 4..4, true, false),
        Some("ate suffix".into())
    );
    assert_eq!(st.painted(), None);
    assert_eq!(st.take_acceptable("priv", 4..4, true, false), None);

    // Turning autopredict off clears painted immediately and releases accept.
    st.set_painted(Some("ate suffix".into()));
    assert!(st.set_enabled(false));
    assert_eq!(st.painted(), None);
    assert_eq!(st.active_suffix("priv", 4..4, true, false), None);
    assert!(st.set_enabled(true));

    // Forget removes the refused prompt and clears painted without losing older entries.
    st.set_painted(Some("ate suffix".into()));
    assert!(st.forget("  private suffix  "));
    assert!(!st.forget("missing"));
    assert!(!st.forget("   "));
    assert_eq!(st.painted(), None);
    assert_eq!(
        st.active_suffix("priv", 4..4, true, false),
        Some("ate second")
    );

    // Disconnect / backend switch clears entries and painted.
    st.set_painted(Some("ate second".into()));
    assert!(st.clear());
    assert!(!st.clear());
    assert!(st.entries().is_empty() && st.painted().is_none());
}

#[test]
fn accepting_suffix_including_single_char_is_standalone_undo_step() {
    let mut draft = Draft::default();
    for ch in ["d", "e", "p", "l", "o"] {
        let t = draft.target(None);
        assert!(draft.replace(t, ch, false, None, true));
    }
    assert_eq!(draft.state.text, "deplo");
    // Even a 1-char suffix inserted via `paste_text` (`typing = false`) never merges into the burst.
    assert!(paste_text(&mut draft, "y", false));
    assert_eq!(draft.state.text, "deploy");
    assert!(draft.history(false));
    assert_eq!(draft.state.text, "deplo");
    assert!(draft.history(true));
    assert_eq!(draft.state.text, "deploy");
}

#[test]
fn prompt_history_cache_lifecycle_refresh_inflight_socket_switch_and_settle() {
    let mut cache = PromptHistoryCache::new();
    // Disconnected: begin_load skipped; remember still returns trimmed text for owner authority.
    assert_eq!(cache.begin_load(None, Some("default"), 0), None);
    assert!(cache.entries(None, Some("default")).is_empty());
    assert_eq!(
        cache.remember(None, Some("default"), "  offline prompt  "),
        Some("offline prompt".into())
    );
    assert!(cache.entries(None, Some("default")).is_empty());

    // Connected socket 1: coalesce concurrent reads and preserve prompts sent during read.
    assert!(cache.set_socket(Some(1)));
    assert!(!cache.set_socket(Some(1)));
    let tok1 = cache.begin_load(None, Some("default"), 1_000).unwrap();
    assert_eq!(cache.begin_load(None, Some("default"), 1_010), None);

    let secret = format!("use {} for staging", synthetic_sk());
    assert_eq!(
        cache.remember(None, Some("default"), &secret),
        Some(secret.clone())
    );
    assert_eq!(
        cache.remember(None, Some("default"), "use the key for staging"),
        Some("use the key for staging".into())
    );
    assert_eq!(
        cache.remember(None, Some("default"), "deploy staging"),
        Some("deploy staging".into())
    );
    assert_eq!(cache.remember(None, Some("default"), "   "), None);
    // Credential never entered local cache even while save is pending.
    assert_eq!(
        cache.entries(None, Some("default")),
        &["deploy staging", "use the key for staging"]
    );

    // Pre-append snapshot arrives: sent_during_read leads and duplicates collapse.
    assert!(cache.finish_load(
        tok1,
        vec!["deploy staging".into(), "older prompt".into()],
        2_000
    ));
    assert_eq!(
        cache.entries(None, Some("default")),
        &["deploy staging", "use the key for staging", "older prompt"]
    );
    // Stale token is ignored; fresh window blocks re-read until REFRESH_MS elapsed.
    assert!(!cache.finish_load(tok1, vec!["stale".into()], 2_001));
    assert_eq!(
        cache.begin_load(None, Some("default"), 2_000 + PROMPT_HISTORY_REFRESH_MS - 1),
        None
    );

    // Settle kept=true keeps entry; kept=false removes it and increments forget_epoch.
    let epoch0 = cache.forget_epoch();
    assert!(!cache.settle(None, Some("default"), "deploy staging", true));
    assert_eq!(cache.forget_epoch(), epoch0);
    assert!(cache.settle(None, Some("default"), "use the key for staging", false));
    assert_eq!(cache.forget_epoch(), epoch0 + 1);
    assert_eq!(
        cache.entries(None, Some("default")),
        &["deploy staging", "older prompt"]
    );

    // After refresh window, a failed read preserves entries and starts a new cooldown.
    let tok2 = cache
        .begin_load(None, Some("default"), 2_000 + PROMPT_HISTORY_REFRESH_MS)
        .unwrap();
    assert!(cache.fail_load(tok2, 2_000 + PROMPT_HISTORY_REFRESH_MS + 50));
    assert_eq!(
        cache.entries(None, Some("default")),
        &["deploy staging", "older prompt"]
    );
    assert_eq!(
        cache.begin_load(
            None,
            Some("default"),
            2_000 + PROMPT_HISTORY_REFRESH_MS + 100
        ),
        None
    );

    // In-flight read from socket 1 cannot pollute socket 2 after switch.
    let tok3 = cache
        .begin_load(
            None,
            Some("default"),
            2_000 + 2 * PROMPT_HISTORY_REFRESH_MS + 100,
        )
        .unwrap();
    assert!(cache.set_socket(Some(2)));
    assert!(cache.entries(None, Some("default")).is_empty());
    assert!(!cache.finish_load(tok3, vec!["from socket 1".into()], 999_999));
    assert!(cache.entries(None, Some("default")).is_empty());

    // Cap at PROMPT_HISTORY_MAX_ENTRIES with deduplication.
    let tok4 = cache
        .begin_load(Some("owner"), Some("work"), 500_000)
        .unwrap();
    let many = (0..PROMPT_HISTORY_MAX_ENTRIES + 50)
        .map(|i| format!("entry-{i}"))
        .chain(std::iter::once("entry-0".to_owned()));
    assert!(cache.finish_load(tok4, many, 500_100));
    let got = cache.entries(Some("owner"), Some("work"));
    assert_eq!(got.len(), PROMPT_HISTORY_MAX_ENTRIES);
    assert_eq!(got[0], "entry-0");
    assert_eq!(got[PROMPT_HISTORY_MAX_ENTRIES - 1], "entry-999");

    // Disconnect hides entries; reset clears entries while keeping socket id.
    cache.reset();
    assert_eq!(cache.socket_id(), Some(2));
    assert!(cache.entries(Some("owner"), Some("work")).is_empty());
    assert!(cache.set_socket(None));
    assert_eq!(cache.socket_id(), None);
}

#[test]
fn static_ghost_token_color_and_composer_state_gating() {
    assert!(!history_ghost_disabled(false, true));
    assert!(history_ghost_disabled(true, true));
    assert!(history_ghost_disabled(false, false));
    assert!(history_ghost_disabled(true, false));

    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::dark().with_skin(ThemeSkin::Noir),
    ] {
        let color = history_ghost_color(&theme);
        assert_eq!(color, theme.text_muted().opacity(HISTORY_GHOST_OPACITY));
        let mut span = HistoryGhost::render_suffix("ate suffix", &theme);
        assert_eq!(span.style().text.color, Some(color));
    }
    assert_eq!(colors::COLOR_MUTED_FOREGROUND, colors::PORTAL_TEXT_TERTIARY);

    // Note: `busy` does NOT suppress HistoryGhost (only inputDisabled / !autopredict / menu / dragging).
    let mut state = ComposerState {
        text: "priv".into(),
        focused: true,
        busy: true,
        history_entries: vec!["private suffix".into()],
        ..ComposerState::default()
    };
    assert_eq!(state.active_history_ghost(), Some("ate suffix"));
    state.focused = false;
    assert_eq!(state.active_history_ghost(), None);
    state.focused = true;
    state.history_ghost_disabled = true;
    assert_eq!(state.active_history_ghost(), None);
    state.history_ghost_disabled = false;
    state.open_menu = ComposerMenu::Model;
    assert_eq!(state.active_history_ghost(), None);
    state.open_menu = ComposerMenu::None;
    state.dragging = true;
    assert_eq!(state.active_history_ghost(), None);
    state.dragging = false;
    // Exercise static `render_composer` wiring on single-line, multiline, and chip drafts.
    state.text = "notes:\npriv".into();
    let _ = crate::view::render_composer(&state, &Theme::dark(), |_, _, _| {});
    state.text = "@file:a.rs priv".into();
    assert_eq!(state.active_history_ghost(), None);
    let _ = crate::view::render_composer(&state, &Theme::light(), |_, _, _| {});
}

#[test]
fn perffix_p1_suggest_checks_credential_shape_only_on_matching_candidates() {
    use crate::history_redact::take_credential_check_count;
    let secret = format!("deploy {}", synthetic_sk());
    let multi_secret = format!("deploy canary\ntoken={}", synthetic_sk());
    let mut entries = Vec::with_capacity(504);
    for i in 0..250 {
        entries.push(format!("unrelated newer prompt {i}"));
    }
    entries.push(multi_secret);
    entries.push(secret);
    entries.push("deploy staging cleanly".to_owned());
    entries.push("deploy older fallback".to_owned());
    for i in 0..250 {
        entries.push(format!("unrelated older prompt {i}"));
    }

    // Non-matching prefix runs 0 credential checks across all 504 entries.
    let _ = take_credential_check_count();
    assert_eq!(suggest_from_history("zzz", &entries), None);
    assert_eq!(take_credential_check_count(), 0);

    // Matching prefix stops at the first non-credential match newest-first:
    // checks multiline secret (rejected as a whole entry), single-line secret (rejected),
    // and "deploy staging cleanly" (accepted) = exactly 3 checks, never the 500 non-matching
    // or older matching entries.
    let _ = take_credential_check_count();
    assert_eq!(
        suggest_from_history("deploy ", &entries),
        Some("staging cleanly")
    );
    assert_eq!(take_credential_check_count(), 3);

    // A matching prefix on a credential-only shared entry is also rejected (even without
    // pre-filtering via merge_history_candidates).
    let raw_shared = vec![format!("use {}", synthetic_sk())];
    let _ = take_credential_check_count();
    assert_eq!(suggest_from_history("use ", &raw_shared), None);
    assert_eq!(take_credential_check_count(), 1);
}
