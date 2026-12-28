use super::*;

#[test]
fn local_gateway_history_and_roster_authenticate_with_one_use_tickets() {
    use crate::gateway_auth::has_auth;
    use crate::local_gateway::{
        LocalGatewayEndpoint, clear_local_gateway, register_local_gateway, test_slot,
    };
    let _slot = test_slot();
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("wgh-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(dir).unwrap();
    let mode = std::fs::Permissions::from_mode;
    std::fs::set_permissions(&dir, mode(0o700)).unwrap();
    let sock = dir.join("gateway.sock");
    let control = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::fs::set_permissions(&sock, mode(0o600)).unwrap();
    let home = dir.to_string_lossy().into_owned();
    let reply_home = home.clone();
    let mint = std::thread::spawn(move || {
        let (mut stream, _) = control.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let reply = serde_json::json!({"ok": true, "protocol": 1, "id": 1, "result": {
            "instance_id": "i1", "profile_id": reply_home, "ticket": "tkt-1"}});
        writeln!(stream, "{reply}").unwrap();
        line
    });

    let body = serde_json::json!({
        "session_id": "s-loc", "profile": "default",
        "messages": [{"id": 1, "role": "user", "content": "hello"}],
        "pagination": {"limit": 120, "order": "latest", "returned": 1, "has_more": false, "next_cursor": null}
    });
    let (base, seen, server) = spawn_seq(vec![("200 OK", body.to_string())]);
    let conn = Connection {
        url: base.clone(),
        profile: "default".into(),
        ..Default::default()
    };
    assert!(!has_auth(&conn));
    assert!(endpoint(&conn, "s-loc").is_err());
    register_local_gateway(Some(LocalGatewayEndpoint {
        profile_id: home,
        instance_id: "i1".into(),
        authority_epoch: 1,
        runtime_protocol: 1,
        api_origin: base,
        supervisor: "none".into(),
        capabilities: vec!["session-authority-v1".into()],
        control_home: None,
        expected_uid: Some(std::fs::metadata(&dir).unwrap().uid()),
    }));
    assert!(has_auth(&conn));
    let page = fetch(&conn, "s-loc", &[], &Kind::Tail, Vec::new());
    clear_local_gateway();
    assert_eq!(page.unwrap().rows.len(), 1);
    assert!(mint.join().unwrap().contains("\"purpose\":\"native-http\""));
    server.join().unwrap();
    let head = seen.lock().unwrap()[0].to_lowercase();
    assert!(
        head.contains("x-hermes-gateway-ticket: tkt-1\r\n"),
        "{head}"
    );
    assert!(!head.contains("x-hermes-session-token:"));
    let _ = std::fs::remove_dir_all(&dir);
}
