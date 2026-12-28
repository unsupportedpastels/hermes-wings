//! Deterministic unit tests for `groups.attachment.{upload,download}` protocol helpers.

use std::fs::{self, File};
#[cfg(unix)]
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use super::{
    AttachmentKind, AttachmentUpload, MAX_ATTACHMENT_BASE64_BYTES, MAX_ATTACHMENT_BYTES,
    MAX_ATTACHMENTS_PER_MESSAGE, MAX_MESSAGE_ATTACHMENT_BYTES, METHOD_GROUPS_ATTACHMENT_DOWNLOAD,
    METHOD_GROUPS_ATTACHMENT_UPLOAD, RoomAttachmentManifest, build_attachment_download_params,
    build_attachment_download_request, build_attachment_upload_params,
    build_attachment_upload_request, build_room_send_params_with_attachments,
    decode_attachment_base64, offers_group_method, parse_attachment_download_response,
    parse_attachment_download_result, parse_attachment_download_result_for,
    parse_attachment_upload_response, parse_attachment_upload_result, parse_event_attachments,
    read_attachment_file_nofollow, sha256_hex, sniff_known_mime, validate_attachment_id,
    validate_attachment_manifest, validate_attachment_mime, validate_attachment_name,
    validate_identifier, validate_mime_and_kind,
};
use crate::groups::GroupRpcError;
use crate::groups_room::CanonicalRoomEvent;

const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
const JPEG_HEADER: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF";
const GIF_HEADER: &[u8] = b"GIF89a\x01\x00\x01\x00";
const BMP_HEADER: &[u8] = b"BM\x00\x00\x00\x00";
const WEBP_HEADER: &[u8] = b"RIFF\x10\x00\x00\x00WEBPVP8 ";
const PDF_HEADER: &[u8] = b"%PDF-1.7\n";
const ZIP_HEADER: &[u8] = b"PK\x03\x04\x14\x00";
const GZIP_HEADER: &[u8] = b"\x1f\x8b\x08\x00";
const ATT_ID_A: &str = "att_0123456789abcdef0123456789abcdef";
const ATT_ID_B: &str = "att_fedcba9876543210fedcba9876543210";

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn receipt_json(data: &[u8], kind: &str, name: &str, mime: &str, event_id: Option<&str>) -> Value {
    json!({
        "attachment_id": ATT_ID_A,
        "kind": kind,
        "name": name,
        "size": data.len(),
        "mime": mime,
        "sha256": sha256_hex(data),
        "state": if event_id.is_some() { "committed" } else { "uploaded" },
        "created_at": 1_700_000_000.5,
        "idempotent": false,
        "event_id": event_id,
    })
}

#[test]
fn offers_group_method_matches_capability_contract() {
    assert!(offers_group_method(None, METHOD_GROUPS_ATTACHMENT_UPLOAD));
    assert!(offers_group_method(None, METHOD_GROUPS_ATTACHMENT_DOWNLOAD));
    let listed = vec![METHOD_GROUPS_ATTACHMENT_UPLOAD.to_owned()];
    assert!(offers_group_method(
        Some(&listed),
        METHOD_GROUPS_ATTACHMENT_UPLOAD
    ));
    assert!(!offers_group_method(
        Some(&listed),
        METHOD_GROUPS_ATTACHMENT_DOWNLOAD
    ));
    let empty: Vec<String> = Vec::new();
    assert!(!offers_group_method(
        Some(&empty),
        METHOD_GROUPS_ATTACHMENT_UPLOAD
    ));
}

#[test]
fn sniff_known_mime_covers_all_magic_signatures() {
    assert_eq!(sniff_known_mime(PNG_HEADER), "image/png");
    assert_eq!(sniff_known_mime(JPEG_HEADER), "image/jpeg");
    assert_eq!(sniff_known_mime(GIF_HEADER), "image/gif");
    assert_eq!(sniff_known_mime(BMP_HEADER), "image/bmp");
    assert_eq!(sniff_known_mime(WEBP_HEADER), "image/webp");
    assert_eq!(sniff_known_mime(PDF_HEADER), "application/pdf");
    assert_eq!(sniff_known_mime(ZIP_HEADER), "application/zip");
    assert_eq!(sniff_known_mime(GZIP_HEADER), "application/gzip");
    assert_eq!(sniff_known_mime(b"hello utf-8\n"), "text/plain");
    assert_eq!(sniff_known_mime(b"nul\x00byte"), "application/octet-stream");
    assert_eq!(
        sniff_known_mime(b"\xff\xfe\xfd"),
        "application/octet-stream"
    );
}

#[test]
fn validate_mime_and_kind_rejects_spoofed_magic_bytes() {
    assert!(validate_mime_and_kind(PNG_HEADER, AttachmentKind::Image, "image/png").is_ok());
    assert!(validate_mime_and_kind(PDF_HEADER, AttachmentKind::Pdf, "application/pdf").is_ok());
    assert!(validate_mime_and_kind(b"hi", AttachmentKind::File, "text/plain").is_ok());
    assert!(validate_mime_and_kind(ZIP_HEADER, AttachmentKind::File, "application/zip").is_ok());
    // Spoofed PNG containing JPEG bytes
    assert!(validate_mime_and_kind(JPEG_HEADER, AttachmentKind::Image, "image/png").is_err());
    // SVG is not accepted as image magic
    assert!(validate_mime_and_kind(b"<svg/>", AttachmentKind::Image, "image/svg+xml").is_err());
    // Fake PDF
    assert!(validate_mime_and_kind(b"not a pdf", AttachmentKind::Pdf, "application/pdf").is_err());
    // Image/PDF MIME disguised as generic file
    assert!(validate_mime_and_kind(PNG_HEADER, AttachmentKind::File, "image/png").is_err());
    assert!(validate_mime_and_kind(PDF_HEADER, AttachmentKind::File, "application/pdf").is_err());
    // Binary/NUL bytes disguised as text/plain
    assert!(validate_mime_and_kind(b"a\x00b", AttachmentKind::File, "text/plain").is_err());
    assert!(validate_mime_and_kind(b"\xff\xfe", AttachmentKind::File, "text/markdown").is_err());
}

#[test]
fn validators_reject_traversal_controls_and_bad_tokens() {
    assert_eq!(
        validate_attachment_name("  note.txt  ").unwrap(),
        "note.txt"
    );
    for bad in [
        "",
        "   ",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a\nb",
        "a\0b",
        "a\u{202e}txt",
    ] {
        assert!(
            validate_attachment_name(bad).is_err(),
            "expected err for {bad:?}"
        );
    }
    let long_name = "a".repeat(256);
    assert!(validate_attachment_name(&long_name).is_err());

    assert_eq!(
        validate_attachment_mime(" Image/PNG ").unwrap(),
        "image/png"
    );
    for bad in [
        "",
        "text",
        "text/",
        "/plain",
        "a/b/c",
        "text/plain; charset=utf-8",
    ] {
        assert!(
            validate_attachment_mime(bad).is_err(),
            "expected err for {bad:?}"
        );
    }
    assert!(validate_attachment_id(ATT_ID_A).is_ok());
    for bad in [
        "att_123",
        "att_0123456789ABCDEF0123456789ABCDEF",
        "bad_0123456789abcdef0123456789abcdef",
    ] {
        assert!(
            validate_attachment_id(bad).is_err(),
            "expected err for {bad:?}"
        );
    }
    assert!(validate_identifier("room_id", "room-1:a.b_c").is_ok());
    for bad in ["", "-lead", "bad space", "bad/slash", "bad\nid"] {
        assert!(
            validate_identifier("room_id", bad).is_err(),
            "expected err for {bad:?}"
        );
    }
}

#[test]
fn upload_and_download_request_builders_match_openrpc() {
    let upload = AttachmentUpload {
        room_id: "room-1",
        upload_id: "up-1",
        kind: AttachmentKind::Image,
        name: "shot.png",
        mime: "IMAGE/PNG",
        data: PNG_HEADER,
    };
    let params = build_attachment_upload_params(None, &upload).unwrap();
    assert!(params.get("profile").is_none());
    assert_eq!(params["room_id"], "room-1");
    assert_eq!(params["upload_id"], "up-1");
    assert_eq!(params["kind"], "image");
    assert_eq!(params["name"], "shot.png");
    assert_eq!(params["mime"], "image/png");
    assert_eq!(params["data_base64"], BASE64.encode(PNG_HEADER));
    assert_eq!(params.as_object().unwrap().len(), 6);

    let frame = build_attachment_upload_request(7, Some("default"), &upload).unwrap();
    assert_eq!(frame["jsonrpc"], "2.0");
    assert_eq!(frame["id"], 7);
    assert_eq!(frame["method"], METHOD_GROUPS_ATTACHMENT_UPLOAD);
    assert_eq!(frame["params"]["profile"], "default");
    assert_eq!(frame["params"].as_object().unwrap().len(), 7);

    let empty = AttachmentUpload {
        data: &[],
        ..upload
    };
    assert!(build_attachment_upload_params(None, &empty).is_err());

    let dl =
        build_attachment_download_request(8, Some("team"), "room-1", "ev-1", ATT_ID_A).unwrap();
    assert_eq!(dl["method"], METHOD_GROUPS_ATTACHMENT_DOWNLOAD);
    assert_eq!(
        dl["params"],
        json!({ "profile": "team", "room_id": "room-1", "event_id": "ev-1", "attachment_id": ATT_ID_A })
    );
    let dl_no_prof = build_attachment_download_params(None, "room-1", "ev-1", ATT_ID_A).unwrap();
    assert!(dl_no_prof.get("profile").is_none());
}

#[test]
fn decode_base64_rejects_data_urls_empty_and_oversize_before_decode() {
    assert!(decode_attachment_base64("").is_err());
    assert!(decode_attachment_base64("data:image/png;base64,iVBORw0KGgo=").is_err());
    assert!(decode_attachment_base64("  DATA:text/plain;base64,QQ==").is_err());
    assert!(decode_attachment_base64("not!valid!base64").is_err());
    for bad_utf8_boundary in ["AAAAé", "  AAAAé", "ééé", "daéa"] {
        assert!(
            matches!(
                decode_attachment_base64(bad_utf8_boundary),
                Err(GroupRpcError::InvalidField {
                    field: "data_base64",
                    ..
                })
            ),
            "expected Err for {bad_utf8_boundary:?}"
        );
    }
    let oversize = "A".repeat(MAX_ATTACHMENT_BASE64_BYTES + 4);
    assert!(decode_attachment_base64(&oversize).is_err());
    assert_eq!(decode_attachment_base64("QQ==").unwrap(), b"A");
}

#[test]
fn upload_and_download_parsers_verify_integrity_and_binding() {
    let raw = receipt_json(PNG_HEADER, "image", "shot.png", "image/png", None);
    let parsed = parse_attachment_upload_result(&raw).unwrap();
    assert_eq!(
        parsed.to_manifest(),
        RoomAttachmentManifest {
            attachment_id: ATT_ID_A.into(),
            kind: AttachmentKind::Image,
            name: "shot.png".into(),
            mime: "image/png".into(),
            size: PNG_HEADER.len() as u64,
        }
    );
    let env = json!({ "jsonrpc": "2.0", "id": 1, "result": raw });
    assert_eq!(parse_attachment_upload_response(&env).unwrap(), parsed);

    let mut dl_val = receipt_json(PNG_HEADER, "image", "shot.png", "image/png", Some("ev-9"));
    dl_val["data_base64"] = Value::String(BASE64.encode(PNG_HEADER));
    let dl = parse_attachment_download_result_for(&dl_val, "ev-9", ATT_ID_A).unwrap();
    assert_eq!(dl.bytes, PNG_HEADER);
    assert_eq!(
        parse_attachment_download_response(&json!({ "jsonrpc": "2.0", "id": 2, "result": dl_val }))
            .unwrap()
            .bytes,
        PNG_HEADER
    );

    // Wrong SHA-256 digest
    let mut bad_sha = dl_val.clone();
    bad_sha["sha256"] = json!("0".repeat(64));
    assert!(matches!(
        parse_attachment_download_result(&bad_sha),
        Err(GroupRpcError::InvalidField {
            field: "sha256",
            ..
        })
    ));

    // Size mismatch
    let mut bad_size = dl_val.clone();
    bad_size["size"] = json!(PNG_HEADER.len() + 1);
    assert!(matches!(
        parse_attachment_download_result(&bad_size),
        Err(GroupRpcError::InvalidField { field: "size", .. })
    ));

    // Event ID or attachment ID mismatch on download binding
    assert!(parse_attachment_download_result_for(&dl_val, "ev-other", ATT_ID_A).is_err());
    assert!(parse_attachment_download_result_for(&dl_val, "ev-9", ATT_ID_B).is_err());

    // Spoofed magic bytes in download
    let mut spoof = receipt_json(b"plain", "image", "x.png", "image/png", Some("ev-9"));
    spoof["data_base64"] = Value::String(BASE64.encode(b"plain"));
    assert!(parse_attachment_download_result(&spoof).is_err());
}

#[test]
fn manifest_and_send_params_enforce_count_total_size_and_uniqueness() {
    let m1 = RoomAttachmentManifest {
        attachment_id: ATT_ID_A.into(),
        kind: AttachmentKind::Pdf,
        name: "spec.pdf".into(),
        mime: "application/pdf".into(),
        size: 12_000_000,
    };
    let m2 = RoomAttachmentManifest {
        attachment_id: ATT_ID_B.into(),
        kind: AttachmentKind::Pdf,
        name: "spec2.pdf".into(),
        mime: "application/pdf".into(),
        size: 14_000_000,
    };
    assert!(validate_attachment_manifest(std::slice::from_ref(&m1)).is_ok());
    // Duplicate ID
    assert!(validate_attachment_manifest(&[m1.clone(), m1.clone()]).is_err());
    // Total exceeds 25,000,000
    const {
        assert!(12_000_000 + 14_000_000 > MAX_MESSAGE_ATTACHMENT_BYTES);
    }
    assert!(validate_attachment_manifest(&[m1.clone(), m2]).is_err());
    // More than 8 entries
    let nine: Vec<_> = (0..=MAX_ATTACHMENTS_PER_MESSAGE)
        .map(|i| RoomAttachmentManifest {
            attachment_id: format!("att_{i:032x}"),
            kind: AttachmentKind::File,
            name: format!("f{i}.txt"),
            mime: "text/plain".into(),
            size: 10,
        })
        .collect();
    assert!(validate_attachment_manifest(&nine).is_err());

    // Empty text is allowed with attachments, rejected without
    assert!(
        build_room_send_params_with_attachments("default", "r1", "ev-1", "", None, &[]).is_err()
    );
    let sent = build_room_send_params_with_attachments("default", "r1", "ev-1", "  ", None, &[m1])
        .unwrap();
    assert_eq!(sent["payload"]["text"], "");
    assert_eq!(sent["payload"]["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(sent["payload"]["attachments"][0]["attachment_id"], ATT_ID_A);

    // Event attachment extractor drops malformed entries cleanly
    let ev: CanonicalRoomEvent = serde_json::from_value(json!({
        "seq": 3,
        "event_id": "ev-3",
        "kind": "message.user",
        "payload": {
            "text": "hi",
            "attachments": [
                { "attachment_id": ATT_ID_A, "kind": "file", "name": "ok.txt", "mime": "text/plain", "size": 5 },
                { "attachment_id": "bad", "kind": "file", "name": "nope.txt", "mime": "text/plain", "size": 5 },
                { "attachment_id": ATT_ID_B, "kind": "file", "name": "../evil", "mime": "text/plain", "size": 5 }
            ]
        }
    }))
    .unwrap();
    let extracted = parse_event_attachments(&ev);
    assert_eq!(extracted.len(), 1);
    assert_eq!(extracted[0].attachment_id, ATT_ID_A);
}

#[test]
fn read_attachment_file_nofollow_rejects_empty_oversize_dir_and_symlink() {
    let dir = TempDir::new("att-io");
    let ok_path = dir.0.join("hello.txt");
    fs::write(&ok_path, b"hello").unwrap();
    let (name, bytes) = read_attachment_file_nofollow(&ok_path).unwrap();
    assert_eq!(name, "hello.txt");
    assert_eq!(bytes, b"hello");

    let empty_path = dir.0.join("empty.txt");
    File::create(&empty_path).unwrap();
    assert!(read_attachment_file_nofollow(&empty_path).is_err());

    let big_path = dir.0.join("big.bin");
    let f = File::create(&big_path).unwrap();
    f.set_len((MAX_ATTACHMENT_BYTES + 1) as u64).unwrap();
    assert!(read_attachment_file_nofollow(&big_path).is_err());

    assert!(read_attachment_file_nofollow(&dir.0).is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let link = dir.0.join("link.txt");
        symlink(&ok_path, &link).unwrap();
        assert!(read_attachment_file_nofollow(&link).is_err());

        let mut locked = File::create(dir.0.join("locked.txt")).unwrap();
        locked.write_all(b"secret").unwrap();
        drop(locked);
        let locked_path = dir.0.join("locked.txt");
        fs::set_permissions(&locked_path, fs::Permissions::from_mode(0o000)).unwrap();
        // Skip assertion if running as root where mode 0000 remains readable.
        let is_root = fs::metadata("/proc/self")
            .ok()
            .is_some_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0);
        if !is_root {
            assert!(read_attachment_file_nofollow(&locked_path).is_err());
        }
        let _ = fs::set_permissions(&locked_path, fs::Permissions::from_mode(0o600));
    }
}
