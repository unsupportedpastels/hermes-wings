//! Partitions, permissions, popups, URL targets, and `_blank` handoff.

use wings_webview::policy::*;

// ---------------------------------------------------------------------------
// desktop main-process preview-guest-throttle.test.ts (partitions)
// ---------------------------------------------------------------------------

/// previewPartitionForProfile (P1-3) › keeps the launch jar for the default/empty profile (no sign-out on upgrade)
#[test]
fn partition_keeps_the_launch_jar_for_the_default_or_empty_profile() {
    for profile in [None, Some(""), Some("   "), Some("default")] {
        assert_eq!(
            partition_for_profile(profile),
            PREVIEW_GUEST_PARTITION,
            "{profile:?}"
        );
    }
}

/// previewPartitionForProfile (P1-3) › gives every other profile its own colon-free sibling jar
#[test]
fn partition_gives_every_other_profile_its_own_colon_free_sibling_jar() {
    assert_eq!(
        partition_for_profile(Some("work")),
        format!("{PREVIEW_GUEST_PARTITION}-work")
    );
    let full = partition_for_profile(Some("a:b/c d"));
    let component = &full[format!("{PREVIEW_GUEST_PARTITION}-").len()..];
    assert!(!component.contains(':'));
    assert!(!component.contains('%'));
    assert_eq!(component, "a_3Ab_2Fc_20d");
}

/// previewPartitionForProfile (P1-3) › derives the same key as normalizeProfileKey (trim / empty→default)
#[test]
fn partition_derives_the_same_key_as_normalize_profile_key() {
    for name in ["", "  ", "default", " work ", "Research-1"] {
        let key = normalize_profile_key(Some(name));
        let expected = if key == "default" {
            PREVIEW_GUEST_PARTITION.to_string()
        } else {
            partition_for_profile(Some(&key))
        };
        assert_eq!(partition_for_profile(Some(name)), expected, "{name:?}");
    }
}

/// isPreviewPartition (FAMILY predicate) › matches the launch jar and every per-profile sibling, nothing else
#[test]
fn preview_partition_family_matches_the_launch_jar_and_siblings_only() {
    assert!(is_preview_partition(Some(PREVIEW_GUEST_PARTITION)));
    assert!(is_preview_partition(Some(&partition_for_profile(Some(
        "work"
    )))));
    assert!(is_preview_partition(Some(&format!(
        "{PREVIEW_GUEST_PARTITION}-anything"
    ))));
    assert!(!is_preview_partition(Some("persist:other")));
    assert!(!is_preview_partition(Some("persist:hermes-remote-oauth")));
    assert!(!is_preview_partition(Some("persist:hermes-previewX")));
    assert!(!is_preview_partition(None));
}

/// Wings: each partition maps to its own stable persistent WebKit store
/// (Desktop's `persist:` jars survive relaunch; parent decision Q2).
#[test]
fn each_partition_gets_its_own_stable_data_store() {
    let default = data_store_identifier(&partition_for_profile(None));
    let work = data_store_identifier(&partition_for_profile(Some("work")));
    assert_eq!(default, data_store_identifier("persist:hermes-preview"));
    assert_ne!(default, work);
    assert_ne!(
        work,
        data_store_identifier(&partition_for_profile(Some("play")))
    );
    assert_eq!(default.len(), 36);
    assert_eq!(&default[14..15], "8");
    assert!(matches!(&default[19..20], "8" | "9" | "A" | "B"));
}

// ---------------------------------------------------------------------------
// desktop main-process preview-guest-permissions.test.ts
// ---------------------------------------------------------------------------

/// isPreviewGuestPermissionAllowed › allows fullscreen and clipboard writes so media and Copy buttons keep working
#[test]
fn permissions_allow_fullscreen_and_clipboard_writes() {
    assert!(is_permission_allowed("fullscreen"));
    assert!(is_permission_allowed("automatic-fullscreen"));
    assert!(is_permission_allowed("clipboard-sanitized-write"));
}

/// isPreviewGuestPermissionAllowed › denies capture, location, notifications and clipboard reads
#[test]
fn permissions_deny_capture_location_notifications_and_clipboard_reads() {
    for p in [
        "media",
        "audioCapture",
        "videoCapture",
        "geolocation",
        "notifications",
        "clipboard-read",
        "openExternal",
    ] {
        assert!(!is_permission_allowed(p), "{p}");
    }
}

/// installPreviewGuestPermissionPolicy › registers both session hooks
/// (Wings: the request path is the media-capture delegate, the check path is
/// the `navigator.permissions.query` answer in the injected script.)
#[test]
fn permission_policy_registers_both_hooks() {
    let script = permission_deny_script();
    let denied = denied_web_permissions();
    for name in [
        "camera",
        "microphone",
        "geolocation",
        "notifications",
        "clipboard-read",
        "display-capture",
    ] {
        assert!(denied.contains(&name), "{name} must be denied");
        assert!(
            script.contains(&format!("'{name}':1")),
            "query() answers {name} as denied"
        );
    }
    assert!(
        !denied.contains(&"clipboard-write"),
        "page Copy buttons keep working"
    );
    assert!(!script.contains("'clipboard-write':1"));
    assert!(script.contains("Permissions.prototype.query"));
    assert!(script.contains("getCurrentPosition"));
    assert!(script.contains("readText"));
    assert!(script.contains("getDisplayMedia"));
    assert!(script.contains("requestPermission"));
}

/// installPreviewGuestPermissionPolicy › grants fullscreen and refuses capture through the request handler
#[test]
fn permission_request_hook_grants_fullscreen_and_refuses_capture() {
    let policy = preview_permission_policy();
    assert!(!policy.request("media"));
    assert!(policy.request("fullscreen"));
}

/// installPreviewGuestPermissionPolicy › answers the check handler with the same policy
#[test]
fn permission_check_hook_answers_with_the_same_policy() {
    let policy = preview_permission_policy();
    assert!(!policy.check("geolocation"));
    assert!(policy.check("automatic-fullscreen"));
}

// ---------------------------------------------------------------------------
// desktop main-process session-permission-policy.test.ts
// ---------------------------------------------------------------------------

const PAGE_PERMISSIONS: [&str; 12] = [
    "media",
    "audioCapture",
    "videoCapture",
    "geolocation",
    "notifications",
    "clipboard-read",
    "clipboard-sanitized-write",
    "openExternal",
    "midiSysex",
    "pointerLock",
    "fullscreen",
    "automatic-fullscreen",
];

/// session permission policy › a deny-all session refuses every permission on both hooks
#[test]
fn deny_all_session_refuses_every_permission_on_both_hooks() {
    let policy = PermissionPolicy::new(deny_all_permissions);
    for p in PAGE_PERMISSIONS {
        assert!(!policy.request(p), "{p}");
        assert!(!policy.check(p), "{p}");
    }
}

/// session permission policy › an allow-only session grants exactly its list on both hooks
#[test]
fn allow_only_session_grants_exactly_its_list_on_both_hooks() {
    let policy = PermissionPolicy::new(allow_only_permissions(&[
        "fullscreen",
        "automatic-fullscreen",
    ]));
    for p in PAGE_PERMISSIONS {
        let expected = p == "fullscreen" || p == "automatic-fullscreen";
        assert_eq!(policy.request(p), expected, "{p}");
        assert_eq!(policy.check(p), expected, "{p}");
    }
}

/// session permission policy › the preview policy keeps fullscreen and page Copy buttons and refuses the rest
#[test]
fn preview_policy_keeps_fullscreen_and_copy_and_refuses_the_rest() {
    let policy = preview_permission_policy();
    let allowed = [
        "fullscreen",
        "automatic-fullscreen",
        "clipboard-sanitized-write",
    ];
    for p in PAGE_PERMISSIONS {
        assert_eq!(policy.request(p), allowed.contains(&p), "{p}");
        assert_eq!(policy.check(p), allowed.contains(&p), "{p}");
    }
}

// ---------------------------------------------------------------------------
// desktop main-process window-open-policy.test.ts
// ---------------------------------------------------------------------------

/// createWindowOpenHandler › denies every request (CVE-2026-70608 posture)
#[test]
fn window_open_denies_every_request() {
    assert_eq!(
        window_open_decision("https://anything.example", None),
        WindowOpenDecision::Deny
    );
}

/// createWindowOpenHandler › a throwing logging observer cannot change the decision
#[test]
fn window_open_throwing_observer_cannot_change_the_decision() {
    let observer = |_: &str| panic!("log failed");
    assert_eq!(
        window_open_decision(
            "https://github.com/NousResearch/hermes-agent",
            Some(&observer)
        ),
        WindowOpenDecision::Deny
    );
}

/// describeDeniedUrl › logs origin only, never the full URL
#[test]
fn denied_url_logs_origin_only() {
    assert_eq!(
        describe_denied_url("https://example.com/path?token=secret"),
        "https://example.com"
    );
    assert_eq!(describe_denied_url("data:text/html,foo"), "data:");
    assert_eq!(describe_denied_url("not a url"), "<unparseable>");
}

// ---------------------------------------------------------------------------
// desktop main-process preview-url-target.test.ts
// ---------------------------------------------------------------------------

/// previewHttpUrlTarget › navigates a public https page
#[test]
fn url_target_navigates_a_public_https_page() {
    assert_eq!(
        preview_http_url_target("https://www.uol.com.br"),
        Some(UrlTarget {
            label: "www.uol.com.br".into(),
            source: "https://www.uol.com.br".into(),
            url: "https://www.uol.com.br/".into()
        })
    );
}

/// previewHttpUrlTarget › keeps a loopback dev server and rewrites the 0.0.0.0 bind address
#[test]
fn url_target_keeps_loopback_and_rewrites_the_bind_address() {
    assert_eq!(
        preview_http_url_target("http://127.0.0.1:3000/app")
            .unwrap()
            .url,
        "http://127.0.0.1:3000/app"
    );
    assert_eq!(
        preview_http_url_target("http://0.0.0.0:8080/x")
            .unwrap()
            .url,
        "http://127.0.0.1:8080/x"
    );
}

/// previewHttpUrlTarget › navigates a plain-http public page and a LAN host
#[test]
fn url_target_navigates_plain_http_and_lan_hosts() {
    assert_eq!(
        preview_http_url_target("http://example.com/docs")
            .unwrap()
            .url,
        "http://example.com/docs"
    );
    assert_eq!(
        preview_http_url_target("http://homeassistant.local:8123")
            .unwrap()
            .url,
        "http://homeassistant.local:8123/"
    );
}

/// previewHttpUrlTarget › rejects every non-http scheme the pane must never navigate to
#[test]
fn url_target_rejects_every_non_http_scheme() {
    for raw in [
        "file:///tmp/a.html",
        "data:text/html,<script>alert(1)</script>",
        "javascript:alert(1)",
        "not a url",
        "",
    ] {
        assert_eq!(preview_http_url_target(raw), None, "{raw}");
    }
}

// ---------------------------------------------------------------------------
// desktop main-process preview-guest-preload.test.ts
// ---------------------------------------------------------------------------

fn blank(href: &str) -> GuestTarget<'_> {
    GuestTarget::Element {
        blank_anchor_href: Some(href),
    }
}

/// installGuestExternalHandoff › a trusted click inside a _blank anchor is forwarded once, in the capture phase
#[test]
fn handoff_forwards_a_trusted_blank_anchor_click_in_the_capture_phase() {
    assert_eq!(
        BLANK_LINK_HANDOFF_SCRIPT
            .matches("addEventListener(")
            .count(),
        1
    );
    assert!(BLANK_LINK_HANDOFF_SCRIPT.contains("addEventListener('click'"));
    assert!(
        BLANK_LINK_HANDOFF_SCRIPT
            .trim_end()
            .ends_with("},false);})();"),
        "bubble phase"
    );
    let href = "https://www.google.com/search?q=traceback";
    let click = GuestClick {
        button: Some(0),
        is_trusted: Some(true),
        target: blank(href),
    };
    assert_eq!(guest_external_handoff(&click), Some(href));
    assert_eq!(blank_link_external_target(&click).as_deref(), Some(href));
}

/// installGuestExternalHandoff › synthetic clicks, non-primary buttons and non-_blank targets are dropped
#[test]
fn handoff_drops_synthetic_clicks_other_buttons_and_non_blank_targets() {
    let cases = [
        GuestClick {
            button: Some(0),
            is_trusted: Some(false),
            target: blank("https://evil.example/"),
        },
        GuestClick {
            button: Some(1),
            is_trusted: Some(true),
            target: blank("https://evil.example/"),
        },
        GuestClick {
            button: Some(0),
            is_trusted: Some(true),
            target: GuestTarget::Element {
                blank_anchor_href: None,
            },
        },
        GuestClick {
            button: Some(0),
            is_trusted: Some(true),
            target: blank(""),
        },
        GuestClick {
            button: Some(0),
            is_trusted: Some(true),
            target: GuestTarget::None,
        },
    ];
    for click in cases {
        assert_eq!(guest_external_handoff(&click), None, "{click:?}");
        assert_eq!(blank_link_external_target(&click), None, "{click:?}");
    }
}

/// Host admission after the preload (`src/lib/preview-external.ts:12-26`; Desktop has no test file for it).
#[test]
fn external_admission_is_http_and_https_only() {
    assert!(admit_external_url(" https://example.com/x "));
    assert!(admit_external_url("http://localhost:3000"));
    for bad in [
        "",
        "   ",
        "file:///etc/hosts",
        "mailto:x@y.z",
        "javascript:void(0)",
        "//example.com",
        "example.com",
        "hermes://x",
    ] {
        assert!(!admit_external_url(bad), "{bad}");
    }
    let click = GuestClick {
        button: None,
        is_trusted: Some(true),
        target: blank("file:///etc/passwd"),
    };
    assert_eq!(blank_link_external_target(&click), None);
}
