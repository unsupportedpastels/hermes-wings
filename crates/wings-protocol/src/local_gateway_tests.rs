use super::*;

fn sample_ep(origin: &str, home: &str) -> LocalGatewayEndpoint {
    LocalGatewayEndpoint {
        profile_id: home.to_owned(),
        instance_id: "inst-abc-123".to_owned(),
        authority_epoch: 1,
        runtime_protocol: 1,
        api_origin: origin.to_owned(),
        supervisor: "none".to_owned(),
        capabilities: vec!["session-authority-v1".to_owned()],
        control_home: None,
        expected_uid: Some(1000),
    }
}

#[test]
fn endpoint_validation_enforces_loopback_bare_origin_and_capabilities() {
    assert_eq!(
        assert_local_gateway_endpoint(&sample_ep("http://127.0.0.1:9119", "/srv/h")).unwrap(),
        "http://127.0.0.1:9119"
    );
    assert_eq!(
        assert_local_gateway_endpoint(&sample_ep("http://[::1]:9119/", "/srv/h")).unwrap(),
        "http://[::1]:9119"
    );
    for bad in [
        "http://localhost:9119",
        "http://gateway.example.test:9119",
        "https://gateway.example.test:443",
        "http://127.0.0.1",
        "http://user:pw@127.0.0.1:9119",
        "http://127.0.0.1:9119/api",
        "http://127.0.0.1:9119/?a=1",
        "http://127.0.0.1:9119/#frag",
        "ws://127.0.0.1:9119",
    ] {
        assert!(
            assert_local_gateway_endpoint(&sample_ep(bad, "/srv/h")).is_err(),
            "expected reject for {bad}"
        );
    }
    let mut bad_proto = sample_ep("http://127.0.0.1:9119", "/srv/h");
    bad_proto.runtime_protocol = 2;
    assert!(assert_local_gateway_endpoint(&bad_proto).is_err());

    let mut bad_cap = sample_ep("http://127.0.0.1:9119", "/srv/h");
    bad_cap.capabilities = vec!["other".to_owned()];
    assert!(assert_local_gateway_endpoint(&bad_cap).is_err());
}

#[test]
fn parse_ensure_output_handles_ready_draining_and_failures() {
    let ok_json = r#"{"state":"ready","endpoint":{"profile_id":"/srv/h","instance_id":"i1","authority_epoch":2,"runtime_protocol":1,"api_origin":"http://127.0.0.1:9222","supervisor":"none","capabilities":["session-authority-v1"]}}"#;
    let out = parse_gateway_ensure_output(0, ok_json, "").unwrap();
    assert!(!out.draining_restart_wait);
    assert_eq!(out.endpoint.api_origin, "http://127.0.0.1:9222");

    let drain_json = r#"{"state":"draining","reason_code":"restart_wait","endpoint":{"profile_id":"/srv/h","instance_id":"i1","authority_epoch":2,"runtime_protocol":1,"api_origin":"http://127.0.0.1:9222","supervisor":"none","capabilities":["session-authority-v1"]}}"#;
    let out = parse_gateway_ensure_output(6, drain_json, "").unwrap();
    assert!(out.draining_restart_wait);

    let err = parse_gateway_ensure_output(2, "", "line one\nModuleNotFoundError: hermes_cli\n")
        .unwrap_err();
    assert!(err.contains("exit 2") && err.contains("ModuleNotFoundError"));

    let fail_json = r#"{"state":"inaccessible","reason_code":"deadline","detail":"timed out booting\nsecond line"}"#;
    let err = parse_gateway_ensure_output(5, fail_json, "").unwrap_err();
    assert!(
        err.contains("inaccessible")
            && err.contains("deadline")
            && err.contains("timed out booting")
    );
    assert!(err.contains("hermes gateway status"));

    let paused = r#"{"state":"inaccessible","reason_code":"update_paused"}"#;
    let err = parse_gateway_ensure_output(7, paused, "").unwrap_err();
    assert!(err.contains("hermes gateway restart"));
}

#[test]
fn native_grant_purpose_matches_desktop_rules() {
    assert_eq!(
        native_grant_purpose("/api/profiles", "POST"),
        TicketPurpose::NativeProfileCreate
    );
    assert_eq!(
        native_grant_purpose("/api/profiles/work", "PATCH"),
        TicketPurpose::NativeProfileRegistry
    );
    assert_eq!(
        native_grant_purpose("/api/profiles/work", "DELETE"),
        TicketPurpose::NativeProfileRegistry
    );
    assert_eq!(
        native_grant_purpose("/api/profiles/active", "PATCH"),
        TicketPurpose::NativeHttp
    );
    assert_eq!(
        native_grant_purpose("/api/sessions", "GET"),
        TicketPurpose::NativeHttp
    );
}

#[cfg(unix)]
mod unix_tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn fresh_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // Keep path short so Unix sun_path fits on Linux (108 bytes) and macOS (104 bytes).
        let dir = std::env::temp_dir().join(format!("wgw-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn mint_ticket_succeeds_and_rejects_bad_perms_symlink_and_mismatch() {
        let dir = fresh_dir("ok");
        let uid = fs::metadata(&dir).unwrap().uid();
        let sock = dir.join("gateway.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
        let home_str = dir.to_string_lossy().into_owned();
        let home_srv = home_str.clone();
        let srv = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(req["verb"], "session-ticket");
                let inst = if idx == 0 {
                    "inst-abc-123"
                } else {
                    "wrong-inst"
                };
                let reply = serde_json::json!({
                    "ok": true,
                    "protocol": 1,
                    "id": 1,
                    "result": {
                        "instance_id": inst,
                        "profile_id": home_srv,
                        "ticket": "tkt_valid_1"
                    }
                });
                writeln!(stream, "{reply}").unwrap();
            }
        });
        let mut ep = sample_ep("http://127.0.0.1:9333", &home_str);
        ep.expected_uid = Some(uid);
        assert_eq!(
            mint_ticket(&ep, TicketPurpose::Interactive, None).unwrap(),
            "tkt_valid_1"
        );
        assert!(mint_ticket(&ep, TicketPurpose::NativeHttp, None).is_err());
        srv.join().unwrap();

        // Missing expected_uid fails closed.
        let mut no_uid = ep.clone();
        no_uid.expected_uid = None;
        assert!(mint_ticket(&no_uid, TicketPurpose::Interactive, None).is_err());

        // Group-writable home fails closed.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o720)).unwrap();
        let err = mint_ticket(&ep, TicketPurpose::Interactive, None).unwrap_err();
        assert!(err.contains("chmod g-w"), "{err}");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

        // Symlink socket is rejected.
        let real = dir.join("other.sock");
        fs::write(&real, b"").unwrap();
        fs::remove_file(&sock).unwrap();
        symlink(&real, &sock).unwrap();
        assert!(mint_ticket(&ep, TicketPurpose::Interactive, None).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mint_ticket_rejects_tampered_control_pointer() {
        let dir = fresh_dir("ptr");
        let uid = fs::metadata(&dir).unwrap().uid();
        let ptr = dir.join("gateway.sock.path");
        let decoy = dir.join("wrong-dir").join("control.sock");
        fs::write(&ptr, decoy.to_string_lossy().as_bytes()).unwrap();
        fs::set_permissions(&ptr, fs::Permissions::from_mode(0o600)).unwrap();
        let mut ep = sample_ep("http://127.0.0.1:9334", &dir.to_string_lossy());
        ep.expected_uid = Some(uid);
        let err = mint_ticket(&ep, TicketPurpose::NativeHttp, None).unwrap_err();
        assert!(err.contains("Invalid gateway control pointer"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }
}
