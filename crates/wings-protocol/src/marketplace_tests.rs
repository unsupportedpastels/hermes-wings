use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use reqwest::{Client, Method};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use super::*;

#[derive(Clone, Copy)]
struct ZipSpec<'a> {
    name: &'a str,
    method: u16,
    flags: u16,
    ver_made: u16,
    ext_attr: u32,
    crc: u32,
    comp: &'a [u8],
    uncomp_len: u32,
}

impl<'a> ZipSpec<'a> {
    fn stored(name: &'a str, data: &'a [u8]) -> Self {
        Self {
            name,
            method: ZIP_METHOD_STORE,
            flags: 0,
            ver_made: 0x0314,
            ext_attr: 0o100_644 << 16,
            crc: crc32(data),
            comp: data,
            uncomp_len: data.len() as u32,
        }
    }
    fn deflated(name: &'a str, comp: &'a [u8], orig: &[u8]) -> Self {
        Self {
            name,
            method: ZIP_METHOD_DEFLATE,
            flags: 0,
            ver_made: 0x0314,
            ext_attr: 0o100_644 << 16,
            crc: crc32(orig),
            comp,
            uncomp_len: orig.len() as u32,
        }
    }
}

fn build_zip(specs: &[ZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for s in specs {
        let lo = out.len() as u32;
        let nb = s.name.as_bytes();
        out.extend_from_slice(&ZIP_LOCAL_SIG.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(&s.method.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&s.crc.to_le_bytes());
        out.extend_from_slice(&(s.comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&s.uncomp_len.to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(s.comp);

        cd.extend_from_slice(&ZIP_CD_SIG.to_le_bytes());
        cd.extend_from_slice(&s.ver_made.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&s.flags.to_le_bytes());
        cd.extend_from_slice(&s.method.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&s.crc.to_le_bytes());
        cd.extend_from_slice(&(s.comp.len() as u32).to_le_bytes());
        cd.extend_from_slice(&s.uncomp_len.to_le_bytes());
        cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&s.ext_attr.to_le_bytes());
        cd.extend_from_slice(&lo.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    let cd_off = out.len() as u32;
    let cd_len = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn bomb_deflate() -> Vec<u8> {
    let mut b = vec![0u8; 114];
    b[..15].copy_from_slice(&[
        237, 193, 49, 1, 0, 0, 0, 194, 160, 245, 79, 109, 13, 15, 160,
    ]);
    b[111..].copy_from_slice(&[128, 87, 3]);
    b
}

fn loopback_validator(raw: &str) -> Result<Url, MarketplaceError> {
    let url = Url::parse(raw).map_err(|_| MarketplaceError::InvalidUrl("bad test url"))?;
    match url.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() && url.scheme() == "http" => Ok(url),
        _ => validate_public_https_url(raw),
    }
}

async fn fetch_image_with_policy(
    c: &Client,
    url: Url,
    v: ValidateFn,
    max: usize,
    d: Duration,
) -> Res<FetchedImage> {
    let acc = Some("image/png,image/jpeg,image/webp,image/gif,image/bmp");
    let spec = FetchSpec(Method::GET, url, acc, None, max, true);
    let (ct, bytes) = fetch_with_policy(c, spec, v, d).await?;
    let kind = validate_image_payload(ct.as_deref(), &bytes)?;
    Ok(FetchedImage { kind, bytes })
}

fn loopback_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap()
}

#[test]
fn ip_classification_rejects_non_public_and_accepts_global() {
    let blocked_v4 = [
        Ipv4Addr::new(0, 0, 0, 0),
        Ipv4Addr::new(0, 1, 2, 3),
        Ipv4Addr::new(10, 0, 0, 1),
        Ipv4Addr::new(100, 64, 0, 1),
        Ipv4Addr::new(100, 100, 100, 200),
        Ipv4Addr::new(100, 127, 255, 254),
        Ipv4Addr::new(127, 0, 0, 1),
        Ipv4Addr::new(127, 255, 255, 254),
        Ipv4Addr::new(169, 254, 169, 254),
        Ipv4Addr::new(172, 16, 0, 1),
        Ipv4Addr::new(172, 31, 255, 254),
        Ipv4Addr::new(192, 0, 0, 1),
        Ipv4Addr::new(192, 0, 2, 1),
        Ipv4Addr::new(192, 88, 99, 1),
        Ipv4Addr::new(192, 168, 1, 1),
        Ipv4Addr::new(198, 18, 0, 1),
        Ipv4Addr::new(198, 19, 255, 254),
        Ipv4Addr::new(198, 51, 100, 1),
        Ipv4Addr::new(203, 0, 113, 1),
        Ipv4Addr::new(224, 0, 0, 1),
        Ipv4Addr::new(239, 255, 255, 255),
        Ipv4Addr::new(240, 0, 0, 1),
        Ipv4Addr::new(255, 255, 255, 255),
    ];
    for ip in blocked_v4 {
        assert!(!is_public_ipv4(ip), "expected blocked IPv4 {ip:?}");
        assert!(!is_public_ip(IpAddr::V4(ip)));
    }
    let allowed_v4 = [
        Ipv4Addr::new(1, 1, 1, 1),
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(93, 184, 216, 34),
        Ipv4Addr::new(100, 63, 255, 255),
        Ipv4Addr::new(100, 128, 0, 1),
        Ipv4Addr::new(172, 15, 255, 255),
        Ipv4Addr::new(172, 32, 0, 1),
    ];
    for ip in allowed_v4 {
        assert!(is_public_ipv4(ip), "expected allowed IPv4 {ip:?}");
    }

    let blocked_v6 = [
        Ipv6Addr::UNSPECIFIED,
        Ipv6Addr::LOCALHOST,
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254),
        Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1),
        Ipv4Addr::LOCALHOST.to_ipv6_mapped(),
        Ipv4Addr::new(169, 254, 169, 254).to_ipv6_mapped(),
        Ipv4Addr::new(1, 1, 1, 1).to_ipv6_mapped(),
        Ipv6Addr::new(0x0064, 0xff9b, 0, 0, 0, 0, 0x7f00, 1),
        Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0x2002, 0x7f00, 1, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 1),
    ];
    for ip in blocked_v6 {
        assert!(!is_public_ipv6(ip), "expected blocked IPv6 {ip:?}");
        assert!(!is_public_ip(IpAddr::V6(ip)));
    }
    assert!(is_public_ipv6(Ipv6Addr::new(
        0x2606, 0x2800, 0x0220, 1, 0, 0, 0, 1
    )));
    assert!(is_public_ipv6(Ipv6Addr::new(
        0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888
    )));
}

#[test]
fn url_and_dns_filter_enforce_ssrf_policy() {
    let ok_urls = [
        MARKETPLACE_GALLERY_URL,
        "https://cdn.example/a.png",
        "https://cdn.example:443/path/to/img@2x.png?v=1",
        "https://cdn.example/img.png#frag",
        "https://[2606:2800:220:1::1]/a.png",
    ];
    for u in ok_urls {
        let parsed = validate_public_https_url(u).unwrap_or_else(|e| panic!("{u}: {e}"));
        assert_eq!(parsed.scheme(), "https");
        assert!(parsed.fragment().is_none());
    }
    let pub_ip_url = format!("https://{}/a.png", Ipv4Addr::new(93, 184, 216, 34));
    assert!(validate_public_https_url(&pub_ip_url).is_ok());

    let imds = format!("https://{}/latest", Ipv4Addr::new(169, 254, 169, 254));
    let priv10 = format!("https://{}/a.png", Ipv4Addr::new(10, 0, 0, 1));
    let cgnat = format!("https://{}/a.png", Ipv4Addr::new(100, 64, 0, 1));
    let too_long = format!("https://cdn.example/{}", "a".repeat(5000));
    let bad_urls = [
        "",
        "http://cdn.example/a.png",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html;base64,PGI+",
        "ftp://cdn.example/a.png",
        "https://127.0.0.1/a.png",
        "https://0x7f000001/a.png",
        "https://2130706433/a.png",
        "https://0.0.0.0/a.png",
        "https://[::1]/a.png",
        "https://[::ffff:7f00:1]/a.png",
        "https://[fd00:ec2::254]/latest",
        "https://[fe80::1]/a.png",
        "https://localhost/a.png",
        "https://localhost./a.png",
        "https://sub.localhost/a.png",
        "https://host.local/a.png",
        "https://svc.internal/a.png",
        "https://metadata.google.internal/computeMetadata/v1/",
        "https://metadata.goog/computeMetadata/v1/",
        "https://intranet/a.png",
        "https://a..example/a.png",
        "https://user:pass@cdn.example/a.png",
        "https://@cdn.example/a.png",
        "https://cdn.example:8443/a.png",
        "https://cdn.example/a\\b.png",
        "https://cdn.example/a b.png",
        "https://cdn.example/a\nb.png",
        "https://cdn.example/a\0b.png",
        &imds,
        &priv10,
        &cgnat,
        &too_long,
    ];
    for u in bad_urls {
        assert!(validate_public_https_url(u).is_err(), "accepted {u:?}");
    }

    let pub_sa = SocketAddr::from((Ipv4Addr::new(1, 1, 1, 1), 0));
    let priv_sa = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 1), 0));
    assert!(filter_resolved_addrs(vec![]).is_err());
    assert_eq!(filter_resolved_addrs(vec![pub_sa]).unwrap(), vec![pub_sa]);
    assert_eq!(
        filter_resolved_addrs(vec![pub_sa, priv_sa]),
        Err(MarketplaceError::DisallowedHost)
    );
    assert!(is_blocked_hostname("host.invalid"));
    assert!(is_blocked_hostname("ip6-localhost"));
    assert!(is_blocked_hostname(""));
}

#[test]
fn image_mime_and_magic_validation() {
    let png = b"\x89PNG\r\n\x1a\nrest";
    let jpg = [0xff, 0xd8, 0xff, 0xe0];
    let gif = b"GIF89a...";
    let webp = b"RIFF\x00\x00\x00\x00WEBP";
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&[0u8; 12]);

    assert_eq!(
        validate_image_payload(Some("image/png; charset=binary"), png),
        Ok(ImageKind::Png)
    );
    assert_eq!(validate_image_payload(None, png), Ok(ImageKind::Png));
    assert_eq!(
        validate_image_payload(Some("IMAGE/JPG"), &jpg),
        Ok(ImageKind::Jpeg)
    );
    assert_eq!(
        validate_image_payload(Some("image/gif"), gif),
        Ok(ImageKind::Gif)
    );
    assert_eq!(
        validate_image_payload(Some("image/webp"), webp),
        Ok(ImageKind::Webp)
    );
    assert_eq!(
        validate_image_payload(Some("image/bmp"), &bmp),
        Ok(ImageKind::Bmp)
    );
    assert_eq!(ImageKind::Jpeg.ext(), "jpg");

    assert!(validate_image_payload(Some("image/png"), b"").is_err());
    assert!(validate_image_payload(Some("text/html"), png).is_err());
    assert!(validate_image_payload(Some("image/svg+xml"), b"<svg/>").is_err());
    assert!(validate_image_payload(Some("application/javascript"), png).is_err());
    assert!(validate_image_payload(Some("image/png"), &jpg).is_err());
    assert!(validate_image_payload(Some("image/png"), b"<html>").is_err());
    assert!(validate_image_payload(None, b"<svg/>").is_err());
    assert!(validate_image_payload(None, b"BMshort").is_err());
    assert!(validate_image_payload(None, b"RIFF\x00\x00\x00\x00WAVE").is_err());
}

#[test]
fn zip_and_deflate_extraction_and_security() {
    let stored = B64.decode("AQsA9P9oZWxsbyB3b3JsZA==").unwrap();
    assert_eq!(inflate_raw(&stored, 64).unwrap(), b"hello world");

    let small_want = br##"{"name":"Dracula","colors":{"bg":"#282a36"}}"##;
    let fixed = B64
        .decode("q1bKS8xNVbJScilKTC7NSVTSUUrOz8kvKlayqlZKSgdKKBtZGCUamynV1gIA")
        .unwrap();
    assert_eq!(inflate_raw(&fixed, 1024).unwrap(), small_want);

    let dyn_b64 = concat!(
        "JZA5TgUxEAXvMqQEdnd76R9zBC7gVSCWL0GEEHdn5j1Hdllyl+v3+Gwf67gdTz/n5nU8v6zz+HiM+/v96/u4",
        "/R5vIYTz/iFgnVcniBeQZB6VQC5gzUUygV4g79nVCewCbmI2CNIFuueZNkG+wFw9FyEoGKt710RQMbZa9Urg",
        "GDs9tg4QYVpktr4IYOpFdEYCmPaRxzICmK7Y0y4EMA15r9AIYCrdSpwEME3Bg7JHhGlJ0409Iky9iST2iDDt",
        "O/fMHgLTZeer7CEwDb5nZQ+BqSzLjT0Epknr7uwhMC111sEeAlOfEid7CEyH5LbYQ2C6StfAHgLTMPaI7CEw",
        "1WhJ2ENhmnJdyh4K09JnMfZQmLbzT5k9FKYjZS/soTBdrUtlD4Vp2Ls7eyhM1cwaeyhMk9fZ2UNhWtbMkz0U",
        "pk3jXun4+/sH"
    );
    let dyn_comp = B64.decode(dyn_b64).unwrap();
    let dyn_out = inflate_raw(&dyn_comp, 4096).unwrap();
    assert_eq!(crc32(&dyn_out), 0x96d0_ac7d);
    assert!(
        std::str::from_utf8(&dyn_out)
            .unwrap()
            .starts_with(r#"{"name":"DynamicTheme""#)
    );

    let multi = B64.decode("SswpyEhUAAAAAP//S0otIZEAAA==").unwrap();
    assert_eq!(
        inflate_raw(&multi, 256).unwrap(),
        format!("alpha {}", "beta ".repeat(10)).into_bytes()
    );

    let bomb = bomb_deflate();
    assert_eq!(inflate_raw(&bomb, 100_000).unwrap().len(), 100_000);
    assert!(matches!(
        inflate_raw(&bomb, 1024),
        Err(MarketplaceError::TooLarge(_))
    ));
    assert!(inflate_raw(&[], 64).is_err());
    assert!(inflate_raw(&[0b0000_0111], 64).is_err()); // invalid block type 3
    assert!(inflate_raw(&[0x01, 0x05, 0x00, 0x00, 0x00], 64).is_err()); // bad stored nlen

    let pkg = br#"{"contributes":{"themes":[{"label":"Drac","uiTheme":"vs-dark","path":"./themes/drac.json"},{"label":"Plain","path":"themes/plain.json"},{"label":"Missing","path":"themes/none.json"}]}}"#;
    let plain = br#"{"name":"Plain"}"#;
    let vsix = build_zip(&[
        ZipSpec::stored("[Content_Types].xml", b"<Types/>"),
        ZipSpec::stored("extension/package.json", pkg),
        ZipSpec::deflated("extension/themes/drac.json", &fixed, small_want),
        ZipSpec::stored("extension/themes/plain.json", plain),
    ]);
    let themes = extract_themes_from_vsix(&vsix, "Fallback").unwrap();
    assert_eq!(themes.len(), 2);
    assert_eq!(themes[0]["label"], "Drac");
    assert_eq!(themes[0]["uiTheme"], "vs-dark");
    assert_eq!(
        themes[0]["contents"],
        std::str::from_utf8(small_want).unwrap()
    );
    assert_eq!(themes[1]["label"], "Plain");
    assert!(themes[1].get("uiTheme").is_none());

    // Zip-slip, traversal, drive prefix, symlink, encrypted, duplicate, CRC mismatch, lying bomb.
    for bad in [
        "../evil",
        "extension/../../evil",
        "/abs/path",
        "a\\b",
        "a//b",
        "a/./b",
        "C:evil",
        "a\0b",
    ] {
        let z = build_zip(&[ZipSpec::stored(bad, b"x")]);
        assert!(ZipArchive::parse(&z).is_err(), "accepted zip entry {bad:?}");
    }
    let mut sym = ZipSpec::stored("extension/link", b"target");
    sym.ext_attr = 0o120_777 << 16;
    assert!(ZipArchive::parse(&build_zip(&[sym])).is_err());

    let mut enc = ZipSpec::stored("extension/package.json", b"{}");
    enc.flags = 1;
    assert!(ZipArchive::parse(&build_zip(&[enc])).is_err());

    let dup = build_zip(&[
        ZipSpec::stored("extension/a", b"1"),
        ZipSpec::stored("extension/a", b"2"),
    ]);
    assert!(ZipArchive::parse(&dup).is_err());

    let mut bad_crc = ZipSpec::stored("extension/a", b"ok");
    bad_crc.crc ^= 1;
    let bad_crc_z = build_zip(&[bad_crc]);
    let arc = ZipArchive::parse(&bad_crc_z).unwrap();
    assert!(arc.read_entry("extension/a", 64).is_err());

    let mut lying_bomb = ZipSpec {
        name: "extension/bomb",
        method: ZIP_METHOD_DEFLATE,
        flags: 0,
        ver_made: 0x0314,
        ext_attr: 0o100_644 << 16,
        crc: 0xd411_957d,
        comp: &bomb,
        uncomp_len: 16,
    };
    let bomb_z = build_zip(&[lying_bomb]);
    let barc = ZipArchive::parse(&bomb_z).unwrap();
    assert!(barc.read_entry("extension/bomb", 1024).is_err());
    lying_bomb.method = 9;
    let unsup_z = build_zip(&[lying_bomb]);
    let uarc = ZipArchive::parse(&unsup_z).unwrap();
    assert!(uarc.read_entry("extension/bomb", 1024).is_err());

    assert!(ZipArchive::parse(b"not a zip").is_err());
    assert!(extract_themes_from_vsix(&build_zip(&[]), "F").is_err());
}

#[tokio::test]
async fn public_entrypoints_respect_isolation_guard() {
    assert_eq!(
        search_marketplace_async("dracula".into(), 20).await,
        Err(MarketplaceError::Disabled)
    );
    assert_eq!(
        fetch_marketplace_themes_async("a.b".into()).await,
        Err(MarketplaceError::Disabled)
    );
    assert_eq!(
        fetch_image_async("https://cdn.example/a.png".into()).await,
        Err(MarketplaceError::Disabled)
    );
}

async fn spawn_scripted(
    responses: Vec<(String, Vec<u8>)>,
) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let ln = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = ln.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let mut reqs = Vec::new();
        for (hdr, body) in responses {
            let (mut s, _) = ln.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            reqs.push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let _ = s.write_all(hdr.as_bytes()).await;
            let _ = s.write_all(&body).await;
            let _ = s.shutdown().await;
        }
        reqs
    });
    (port, handle)
}

#[tokio::test]
async fn fetch_enforces_redirects_caps_post_to_get_and_image_checks() {
    let png = b"\x89PNG\r\n\x1a\n1234".to_vec();
    let (port, srv) = spawn_scripted(vec![
        (
            "HTTP/1.1 302 Found\r\nLocation: /final.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            vec![],
        ),
        (
            format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len()),
            png.clone(),
        ),
    ])
    .await;
    let client = loopback_client();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/start")).unwrap();
    let spec = FetchSpec(
        Method::POST,
        url,
        Some(GALLERY_ACCEPT),
        Some(b"{}".to_vec()),
        1024,
        true,
    );
    let (ct, body) = fetch_with_policy(&client, spec, loopback_validator, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(ct.as_deref(), Some("image/png"));
    assert_eq!(body, png);
    let reqs = srv.await.unwrap();
    assert!(reqs[0].starts_with("POST /start "));
    assert!(reqs[1].starts_with("GET /final.png "));
    assert!(!reqs[1].to_ascii_lowercase().contains("content-type:"));

    // Redirect to disallowed HTTPS metadata host is blocked.
    let imds = format!("https://{}/x", Ipv4Addr::new(169, 254, 169, 254));
    let (p2, s2) = spawn_scripted(vec![(
        format!("HTTP/1.1 302 Found\r\nLocation: {imds}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        vec![],
    )])
    .await;
    let u2 = Url::parse(&format!("http://127.0.0.1:{p2}/a")).unwrap();
    let r2 = fetch_image_with_policy(
        &client,
        u2,
        loopback_validator,
        1024,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(r2, Err(MarketplaceError::DisallowedHost));
    let _ = s2.await;

    // Too many redirects (MAX_REDIRECTS + 1 = 6).
    let (p3, s3) = spawn_scripted(
        (0..=MAX_REDIRECTS)
            .map(|i| {
                (
                    format!("HTTP/1.1 302 Found\r\nLocation: /r{i}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                    vec![],
                )
            })
            .collect(),
    )
    .await;
    let u3 = Url::parse(&format!("http://127.0.0.1:{p3}/r")).unwrap();
    assert_eq!(
        fetch_image_with_policy(
            &client,
            u3,
            loopback_validator,
            1024,
            Duration::from_secs(5)
        )
        .await,
        Err(MarketplaceError::TooManyRedirects)
    );
    let _ = s3.await;

    // Content-Length cap, streaming cap, bad MIME, mismatched magic, HTTP 404.
    let (p4, s4) = spawn_scripted(vec![
        (
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 9999\r\nConnection: close\r\n\r\n".into(),
            vec![],
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n14\r\n01234567890123456789\r\n0\r\n\r\n".into(),
            vec![],
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 12\r\nConnection: close\r\n\r\n".into(),
            png.clone(),
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 6\r\nConnection: close\r\n\r\n".into(),
            b"<html>".to_vec(),
        ),
        (
            "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n".into(),
            b"no".to_vec(),
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Type: text/html\r\nContent-Length: 12\r\nConnection: close\r\n\r\n".into(),
            png.clone(),
        ),
    ])
    .await;
    let u4 = || Url::parse(&format!("http://127.0.0.1:{p4}/i")).unwrap();
    let d = Duration::from_secs(5);
    assert!(matches!(
        fetch_image_with_policy(&client, u4(), loopback_validator, 100, d).await,
        Err(MarketplaceError::TooLarge(_))
    ));
    assert!(matches!(
        fetch_image_with_policy(&client, u4(), loopback_validator, 10, d).await,
        Err(MarketplaceError::TooLarge(_))
    ));
    assert!(matches!(
        fetch_image_with_policy(&client, u4(), loopback_validator, 100, d).await,
        Err(MarketplaceError::InvalidImage(_))
    ));
    assert!(matches!(
        fetch_image_with_policy(&client, u4(), loopback_validator, 100, d).await,
        Err(MarketplaceError::InvalidImage(_))
    ));
    assert_eq!(
        fetch_image_with_policy(&client, u4(), loopback_validator, 100, d).await,
        Err(MarketplaceError::HttpStatus(404))
    );
    assert!(matches!(
        fetch_image_with_policy(&client, u4(), loopback_validator, 100, d).await,
        Err(MarketplaceError::InvalidImage(_))
    ));
    let _ = s4.await;

    // Deadline timeout.
    let ln = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let pt = ln.local_addr().unwrap().port();
    let slow = tokio::spawn(async move {
        let (_s, _) = ln.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let ut = Url::parse(&format!("http://127.0.0.1:{pt}/slow")).unwrap();
    assert_eq!(
        fetch_image_with_policy(
            &client,
            ut,
            loopback_validator,
            100,
            Duration::from_millis(80)
        )
        .await,
        Err(MarketplaceError::Timeout)
    );
    slow.abort();
}

#[test]
fn extension_asset_parser_rejects_ssrf_urls() {
    let make = |u: &str| json!({"results":[{"extensions":[{"displayName":"T","versions":[{"files":[{"assetType":MARKETPLACE_VSIX_ASSET_TYPE,"source":u}]}]}]}]});
    assert!(parse_marketplace_extension_asset(&make("https://cdn.example/t.vsix"), "a.b").is_ok());
    assert!(parse_marketplace_extension_asset(&make("http://cdn.example/t.vsix"), "a.b").is_err());
    assert!(parse_marketplace_extension_asset(&make("https://127.0.0.1/t.vsix"), "a.b").is_err());
    assert!(parse_marketplace_extension_asset(&make("https://localhost/t.vsix"), "a.b").is_err());
}

#[test]
fn rfc1951_extra_matches_spec_tables() {
    let lb = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    let le = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    let db = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    let de = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    for i in 0..29 {
        let got = if i == 28 {
            (0, 258)
        } else {
            rfc1951_extra(i, 2, 3)
        };
        assert_eq!(got, (le[i], lb[i]), "len code {i}");
    }
    for j in 0..30 {
        assert_eq!(rfc1951_extra(j, 1, 1), (de[j], db[j]), "dist code {j}");
    }
}

#[tokio::test]
async fn fetch_redirect_edge_cases_and_guarded_resolver() {
    let png = b"\x89PNG\r\n\x1a\n1234".to_vec();
    let mut seq: Vec<(String, Vec<u8>)> = (0..MAX_REDIRECTS)
        .map(|i| {
            let loc = if i + 1 == MAX_REDIRECTS { "/ok".into() } else { format!("/r{i}") };
            (format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"), vec![])
        })
        .collect();
    seq.push((
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            png.len()
        ),
        png.clone(),
    ));
    let (p1, s1) = spawn_scripted(seq).await;
    let client = loopback_client();
    let d = Duration::from_secs(5);
    let got = fetch_image_with_policy(
        &client,
        Url::parse(&format!("http://127.0.0.1:{p1}/go")).unwrap(),
        loopback_validator,
        1024,
        d,
    )
    .await
    .unwrap();
    assert_eq!(got.kind, ImageKind::Png);
    let _ = s1.await;

    let (p2, s2) = spawn_scripted(vec![
        ("HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(), vec![]),
        ("HTTP/1.1 302 Found\r\nLocation: /a\r\nLocation: /b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(), vec![]),
        ("HTTP/1.1 305 Use Proxy\r\nLocation: /a\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(), vec![]),
        ("HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(), vec![]),
        ("HTTP/1.1 302 Found\r\nLocation: http://cdn.example/a.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(), vec![]),
    ]).await;
    let u2 = || Url::parse(&format!("http://127.0.0.1:{p2}/e")).unwrap();
    for _ in 0..5 {
        assert!(
            fetch_image_with_policy(&client, u2(), loopback_validator, 1024, d)
                .await
                .is_err()
        );
    }
    let _ = s2.await;

    let res = GuardedResolver;
    let name: dns::Name = "localhost".parse().unwrap();
    assert!(dns::Resolve::resolve(&res, name).await.is_err());
    let name2: dns::Name = "metadata.google.internal".parse().unwrap();
    assert!(dns::Resolve::resolve(&res, name2).await.is_err());
}

#[path = "marketplace_policy_tests.rs"]
mod policy_tests;
