use super::*;
use std::sync::{Arc, RwLock};
use wings_protocol::marketplace::{ImageKind, validate_image_payload};

fn empty_proxy() -> SharedHttpProxy {
    Arc::new(RwLock::new(None))
}

#[test]
fn bridge_ops_themes_suggests_detected_extension_for_extensionless_url() {
    let gif =
        b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;"
            .to_vec();
    let kind = validate_image_payload(Some("image/gif"), &gif).unwrap();
    assert_eq!(kind, ImageKind::Gif);

    let emp = empty_proxy();
    let (src, base_name) = prepare_image_source("https://cdn.example/photo", &emp, |p, e, f| {
        pick_name(None, &json!({}), p, e, f)
    })
    .unwrap();
    assert_eq!(base_name, "photo");
    let job = SaveJob(false, PathBuf::from("/tmp"), base_name, src);
    let resolved = resolve_external_image_job(job, |u| {
        assert_eq!(u, "https://cdn.example/photo");
        Ok(FetchedImage {
            kind,
            bytes: gif.clone(),
        })
    })
    .unwrap();
    assert_eq!(resolved.2, "photo.gif");
    assert!(matches!(resolved.3, SaveSource::Inline(ref b) if b == &gif));

    // User-chosen custom destination path is preserved verbatim when writing.
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-m3-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let chosen = dir.join("chosen.custom");
    let out = resolved.execute(&chosen, None);
    assert_eq!(out["ok"], true);
    assert_eq!(fs::read(&chosen).unwrap(), gif);
    let _ = fs::remove_dir_all(&dir);

    // Root path (no segment) falls back to `image.<ext>`.
    let (root_src, root_name) = prepare_image_source("https://cdn.example/", &emp, |p, e, f| {
        pick_name(None, &json!({}), p, e, f)
    })
    .unwrap();
    assert_eq!(root_name, "image");
    let root_job = SaveJob(false, PathBuf::from("/tmp"), root_name, root_src);
    let root_res = resolve_external_image_job(root_job, |_| {
        Ok(FetchedImage {
            kind: ImageKind::Webp,
            bytes: b"RIFF\x00\x00\x00\x00WEBP".to_vec(),
        })
    })
    .unwrap();
    assert_eq!(root_res.2, "image.webp");

    // Extensionless suggestedName receives detected extension.
    let (h_src, h_name) = prepare_image_source("https://cdn.example/photo", &emp, |p, e, f| {
        pick_name(Some("avatar"), &json!({}), p, e, f)
    })
    .unwrap();
    assert_eq!(h_name, "avatar");
    let h_res =
        resolve_external_image_job(SaveJob(false, PathBuf::from("/tmp"), h_name, h_src), |_| {
            Ok(FetchedImage {
                kind: ImageKind::Jpeg,
                bytes: vec![0xff, 0xd8, 0xff, 0xe0],
            })
        })
        .unwrap();
    assert_eq!(h_res.2, "avatar.jpg");

    // Explicit extension in suggestedName or URL path is preserved without prefetching.
    for (url, hint, want) in [
        (
            "https://cdn.example/photo",
            Some("avatar.png"),
            "avatar.png",
        ),
        ("https://cdn.example/dir/pic.webp#v=1", None, "pic.webp"),
    ] {
        let (s, n) =
            prepare_image_source(url, &emp, |p, e, f| pick_name(hint, &json!({}), p, e, f))
                .unwrap();
        assert_eq!(n, want);
        let kept = resolve_external_image_job(SaveJob(false, PathBuf::from("/tmp"), n, s), |_| {
            panic!("should not prefetch when extension is already explicit: {url}")
        })
        .unwrap();
        assert_eq!(kept.2, want);
        assert!(matches!(kept.3, SaveSource::External(_)));
    }

    // Prefetch error is returned cleanly (sanitized) instead of opening a save prompt.
    let (e_src, e_name) = prepare_image_source("https://cdn.example/photo", &emp, |p, e, f| {
        pick_name(None, &json!({}), p, e, f)
    })
    .unwrap();
    let err =
        resolve_external_image_job(SaveJob(false, PathBuf::from("/tmp"), e_name, e_src), |_| {
            Err("Request timed out.".into())
        })
        .err()
        .unwrap();
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"], "Request timed out.");
}

#[test]
fn save_remote_guards_generation_online_and_proxy() {
    use wings_protocol::api::Connection;
    let mut conn = Connection::default();
    (conn.url, conn.token) = ("http://127.0.0.1:1".into(), "t".into());
    let p: SharedHttpProxy = Arc::new(RwLock::new(Some(HttpProxyClient::new(conn).unwrap())));
    let emp = empty_proxy();
    let mk = |g, s| SaveJob(g, PathBuf::from("/"), "a".into(), s);
    let req = || SaveSource::Gateway(mk_get("/api/x".into(), None, None, None));
    let gw = mk(true, req());
    let img = mk(false, req());
    let inl = mk(false, SaveSource::Inline(vec![1]));
    let ext = mk(
        false,
        SaveSource::External("https://cdn.example/a.png".into()),
    );
    let rs = resolve_save_client;
    assert!(rs(&gw, 5, 5, true, &p).unwrap().is_some());
    let e1 = rs(&gw, 5, 6, true, &p).unwrap_err();
    assert!(e1["ok"] == false && e1["saved"] == false && e1["error"] == STALE_GW_CONN);
    assert!(rs(&img, 5, 6, true, &p).unwrap_err()["error"] == STALE_GW_CONN);
    assert!(rs(&gw, 5, 5, false, &p).unwrap_err()["error"] == NO_GW_CONN);
    assert!(rs(&gw, 5, 5, true, &emp).unwrap_err()["error"] == NO_GW_CONN);
    assert!(rs(&inl, 5, 9, false, &emp).unwrap().is_none());
    assert!(rs(&ext, 5, 9, false, &emp).unwrap().is_none());
    let nc = gw.execute(Path::new("rel-unused.bin"), None);
    assert!(nc["ok"] == false && nc["saved"] == false && nc["error"] == NO_GW_CONN);
}
