//! Both-direction unit tests for `scrub_command_secrets` (`parity13b #16` lock-screen safety).

use super::scrub_command_secrets;

#[test]
fn scrub_command_secrets_handles_space_separated_values_urls_and_keeps_prose() {
    let cases = [
        ("login --password hunter2 --user alice", "hunter2"),
        ("cli --token abc123", "abc123"),
        ("cli --api-key mykey99", "mykey99"),
        ("password: hunter2", "hunter2"),
        ("API_KEY: abc123", "abc123"),
        (
            "curl -H \"X-Api-Key: abc123\" https://api.example",
            "abc123",
        ),
        (
            "curl -H 'Authorization: Bearer mybearertok' https://api.example",
            "mybearertok",
        ),
        (
            "curl -H 'Authorization: Basic dXNlcjpwYXNz' https://api.example",
            "dXNlcjpwYXNz",
        ),
        (
            "curl -H 'Authorization: rawsecretval' https://api.example",
            "rawsecretval",
        ),
        ("curl -u alice:s3cr3tpw https://api.example", "s3cr3tpw"),
        (
            "psql postgres://admin:dbpass99@db.internal:5432/app",
            "dbpass99",
        ),
        ("redis-cli redis://:redispw@127.0.0.1:6379", "redispw"),
        ("http://alice:webpass@127.0.0.1:8080/status", "webpass"),
        ("Token AbCd1234EfGh", "AbCd1234EfGh"),
        ("Basic dXNlcjpwYXNz", "dXNlcjpwYXNz"),
    ];
    for (input, secret) in cases {
        let out = scrub_command_secrets(input, &[]);
        assert!(
            !out.contains(secret),
            "leaked {secret:?} from {input:?} -> {out:?}"
        );
    }
    let user_kept = scrub_command_secrets("login --password hunter2 --user alice", &[]);
    assert!(user_kept.contains("alice"), "got {user_kept:?}");
    let auth = scrub_command_secrets("Authorization: Bearer mybearertok", &[]);
    assert!(
        !auth.contains("mybearertok") && auth.contains("[redacted]"),
        "got {auth:?}"
    );

    // Ordinary prose with 'token', 'Basic', or port flags must stay readable.
    for prose in [
        "token count 512",
        "Basic tests passed",
        "basic usage summary",
        "token budget exceeded",
        "server listening -p 8080",
    ] {
        let out = scrub_command_secrets(prose, &[]);
        assert_eq!(out, prose, "prose {prose:?} was over-redacted to {out:?}");
    }
}
