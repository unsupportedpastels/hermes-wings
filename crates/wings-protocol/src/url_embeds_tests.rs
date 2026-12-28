use super::*;

fn embed(url: &str) -> EmbedDescriptor {
    detect_embed(url).unwrap_or_else(|| panic!("expected an embed for {url}"))
}

#[test]
fn youtube_url_shapes_resolve_to_the_same_privacy_frame() {
    for url in [
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://youtu.be/dQw4w9WgXcQ",
        "https://www.youtube.com/shorts/dQw4w9WgXcQ",
        "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://www.youtube.com/embed/dQw4w9WgXcQ",
        "https://www.youtube.com/live/dQw4w9WgXcQ",
        "HTTPS://WWW.YOUTUBE.COM/v/dQw4w9WgXcQ",
    ] {
        let e = embed(url);
        assert_eq!(e.provider, EmbedProvider::YouTube);
        assert_eq!(e.id, "youtube:dQw4w9WgXcQ");
        assert_eq!(
            e.embed_url,
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?modestbranding=1&rel=0"
        );
    }
    for bad in [
        "https://www.youtube.com/watch?v=short",
        "https://www.youtube.com/watch",
        "https://youtu.be/",
        "https://youtu.be/dQw4w9WgXc%22",
    ] {
        assert_eq!(detect_embed(bad), None, "{bad}");
    }
}

#[test]
fn youtube_start_times_accept_seconds_and_clock_forms() {
    for (raw, want) in [
        ("90", Some(90)),
        ("1m30s", Some(90)),
        ("1h2m3s", Some(3723)),
        ("2h", Some(7200)),
        ("0", None),
        ("0s", None),
        ("3s1m", None),
        ("m", None),
        ("", None),
        ("99999999999999999999h", None),
    ] {
        assert_eq!(start_seconds(raw), want, "{raw}");
    }
    assert!(
        embed("https://youtu.be/dQw4w9WgXcQ?t=1m30s")
            .embed_url
            .ends_with("&start=90")
    );
    assert!(
        embed("https://youtu.be/dQw4w9WgXcQ?start=7")
            .embed_url
            .ends_with("&start=7")
    );
}

#[test]
fn frame_providers_resolve_ids_and_layout() {
    let cases = [
        (
            "https://vimeo.com/76979871",
            "vimeo:76979871",
            "https://player.vimeo.com/video/76979871",
        ),
        (
            "https://vimeo.com/channels/staffpicks/76979871",
            "vimeo:76979871",
            "https://player.vimeo.com/video/76979871",
        ),
        (
            "https://www.instagram.com/p/CabcDEF123/",
            "instagram:CabcDEF123",
            "https://www.instagram.com/p/CabcDEF123/embed",
        ),
        (
            "https://www.instagram.com/reels/CabcDEF123/",
            "instagram:CabcDEF123",
            "https://www.instagram.com/reel/CabcDEF123/embed",
        ),
        (
            "https://fr.pinterest.com/pin/1234567890/",
            "pinterest:1234567890",
            "https://assets.pinterest.com/ext/embed.html?id=1234567890",
        ),
        (
            "https://www.pinterest.co.uk/pin/1234567890/",
            "pinterest:1234567890",
            "https://assets.pinterest.com/ext/embed.html?id=1234567890",
        ),
        (
            "https://www.tiktok.com/@user/video/7212345678901234567",
            "tiktok:7212345678901234567",
            "https://www.tiktok.com/player/v1/7212345678901234567",
        ),
        (
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
            "https://open.spotify.com/embed/track/4cOdK2wGLETKBW3PvgPWqT",
        ),
        (
            "https://open.spotify.com/intl-de/album/1DFixLWuPkv3KT3TnV35m3",
            "spotify:album:1DFixLWuPkv3KT3TnV35m3",
            "https://open.spotify.com/embed/album/1DFixLWuPkv3KT3TnV35m3",
        ),
    ];
    for (url, id, frame) in cases {
        let e = embed(url);
        assert_eq!((e.id.as_str(), e.embed_url.as_str()), (id, frame), "{url}");
        assert_eq!(e.renderer, EmbedRenderer::Frame);
    }
    assert_eq!(embed("https://vimeo.com/1").size, EmbedSize::Aspect(16, 9));
    assert_eq!(
        embed("https://open.spotify.com/show/a1").size,
        EmbedSize::Height(152)
    );
    assert_eq!(detect_embed("https://open.spotify.com/track/"), None);
}

#[test]
fn maps_resolve_coordinates_queries_places_and_fragments() {
    let e = embed("https://www.google.com/maps/@40.7128,-74.0060,12z");
    assert_eq!(e.id, "googlemaps:40.7128,-74.0060@12");
    assert_eq!(
        e.embed_url,
        "https://maps.google.com/maps?output=embed&q=40.7128%2C-74.0060&z=12"
    );
    let place = embed("https://www.google.com/maps/place/Eiffel+Tower/");
    assert!(place.embed_url.ends_with("q=Eiffel+Tower"));
    let query = embed("https://maps.google.de/?q=A%26B");
    assert!(query.embed_url.ends_with("q=A%26B"));
    assert_eq!(detect_embed("https://www.google.com/search?q=maps"), None);

    let osm = embed("https://www.openstreetmap.org/#map=12/40.7128/-74.0060");
    assert_eq!(osm.id, "openstreetmap:40.7128,-74.006@12");
    assert!(osm.embed_url.contains("marker=40.7128%2C-74.006"));
    assert!(
        osm.embed_url
            .contains("bbox=-74.04995%2C40.69083%2C-73.96205%2C40.73477")
    );
    assert_eq!(
        detect_embed("https://www.openstreetmap.org/#map=12/400/0"),
        None
    );
    assert_eq!(detect_embed("https://www.openstreetmap.org/"), None);
}

#[test]
fn posts_use_the_tweet_renderer_and_current_brand_host() {
    for url in [
        "https://twitter.com/jack/status/20",
        "https://x.com/jack/status/20?s=1",
        "https://mobile.twitter.com/jack/status/20",
    ] {
        let e = embed(url);
        assert_eq!(e.renderer, EmbedRenderer::Tweet);
        assert_eq!(e.id, "twitter:20");
        assert_eq!(embed_host_label(&e), "x.com");
        assert_eq!(
            e.frame_url(true),
            "https://platform.twitter.com/embed/Tweet.html?id=20&theme=dark&dnt=true"
        );
    }
    let y = embed("https://www.youtube.com/watch?v=dQw4w9WgXcQ");
    assert_eq!(embed_host_label(&y), "youtube.com");
    assert_eq!(y.frame_url(true), y.embed_url);
    let s = embed("https://open.spotify.com/show/a1");
    assert!(s.frame_url(true).ends_with("?utm_source=generator&theme=0"));
    assert!(s.frame_url(false).ends_with("?utm_source=generator"));
}

#[test]
fn unrelated_unsafe_and_lookalike_urls_are_rejected() {
    for url in [
        "",
        "not-a-url",
        "https://example.com/watch?v=dQw4w9WgXcQ",
        "ftp://youtube.com/watch?v=dQw4w9WgXcQ",
        "mailto:someone@youtube.com",
        "javascript:alert(1)",
        "https://user@youtu.be/dQw4w9WgXcQ",
        "https://user:pw@youtu.be/dQw4w9WgXcQ",
        "https://youtu.be/dQw4w9\tWgXcQ",
        "https://youtu.be/dQw4w9WgXcQ ",
        "https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ",
        "https://google.evil.example/maps?q=x",
        "https://notpinterest.com/pin/123",
        "https://pinterest.evil.example/pin/123",
        "https://x.com/jack/status/20abc",
    ] {
        assert_eq!(detect_embed(url), None, "{url}");
    }
}

#[test]
fn provider_slugs_round_trip() {
    for p in EmbedProvider::ALL {
        assert_eq!(EmbedProvider::from_slug(p.slug()), Some(p));
        assert!(!p.label().is_empty());
    }
    assert_eq!(
        EmbedProvider::from_slug(" YouTube "),
        Some(EmbedProvider::YouTube)
    );
    assert_eq!(EmbedProvider::from_slug("unknown"), None);
}

#[test]
fn vimeo_matches_only_video_bearing_routes() {
    for url in [
        "https://vimeo.com/76979871",
        "https://player.vimeo.com/video/76979871",
        "https://vimeo.com/manage/videos/76979871",
        "https://vimeo.com/channels/staffpicks/76979871",
        "https://vimeo.com/groups/shortfilms/videos/76979871",
        "https://vimeo.com/album/123/video/76979871",
        "https://vimeo.com/showcase/123/video/76979871",
        "https://vimeo.com/ondemand/filmname/76979871",
    ] {
        let e = embed(url);
        assert_eq!(e.id, "vimeo:76979871", "{url}");
        assert_eq!(
            e.embed_url, "https://player.vimeo.com/video/76979871",
            "{url}"
        );
    }
    for bad in [
        "https://vimeo.com/showcase/76979871",
        "https://vimeo.com/album/76979871",
        "https://vimeo.com/channels/76979871",
        "https://vimeo.com/groups/76979871",
        "https://vimeo.com/user123/76979871",
        "https://vimeo.com/76979871/extra",
        "https://vimeo.com/showcase/123/video/abc",
        "https://vimeo.com/notanumber",
    ] {
        assert_eq!(detect_embed(bad), None, "{bad}");
    }
}
