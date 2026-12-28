//! Pure rich-embed URL matching for nine third-party providers.
//!
//! Detection is synchronous, performs no I/O, and only accepts credential-free `http:` /
//! `https:` URLs, so callers may run it while rendering.

use url::Url;
use url::form_urlencoded;

/// Third-party service recognized by [`detect_embed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EmbedProvider {
    GoogleMaps,
    Instagram,
    OpenStreetMap,
    Pinterest,
    Spotify,
    TikTok,
    Twitter,
    Vimeo,
    YouTube,
}

impl EmbedProvider {
    /// Every supported provider in slug order.
    pub const ALL: [Self; 9] = [
        Self::GoogleMaps,
        Self::Instagram,
        Self::OpenStreetMap,
        Self::Pinterest,
        Self::Spotify,
        Self::TikTok,
        Self::Twitter,
        Self::Vimeo,
        Self::YouTube,
    ];

    /// Canonical persisted slug.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::GoogleMaps => "googlemaps",
            Self::Instagram => "instagram",
            Self::OpenStreetMap => "openstreetmap",
            Self::Pinterest => "pinterest",
            Self::Spotify => "spotify",
            Self::TikTok => "tiktok",
            Self::Twitter => "twitter",
            Self::Vimeo => "vimeo",
            Self::YouTube => "youtube",
        }
    }

    /// Parses a slug, ignoring surrounding whitespace and ASCII case.
    pub fn from_slug(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        Self::ALL
            .into_iter()
            .find(|p| p.slug().eq_ignore_ascii_case(raw))
    }

    /// Provider brand name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::GoogleMaps => "Google Maps",
            Self::Instagram => "Instagram",
            Self::OpenStreetMap => "OpenStreetMap",
            Self::Pinterest => "Pinterest",
            Self::Spotify => "Spotify",
            Self::TikTok => "TikTok",
            Self::Twitter => "X",
            Self::Vimeo => "Vimeo",
            Self::YouTube => "YouTube",
        }
    }

    /// Whether the frame needs `allow-same-origin` next to `allow-scripts` in its sandbox.
    pub const fn needs_same_origin(self) -> bool {
        matches!(self, Self::Twitter | Self::Instagram)
    }

    /// Whether wheel input must be gated so the frame does not capture transcript scrolling.
    pub const fn needs_scroll_gate(self) -> bool {
        matches!(self, Self::GoogleMaps | Self::OpenStreetMap)
    }

    /// Whether the frame must keep a light color scheme regardless of the active theme.
    pub const fn forces_light_scheme(self) -> bool {
        matches!(self, Self::Spotify | Self::Twitter | Self::Instagram)
    }
}

/// How a descriptor materializes once the user consents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EmbedRenderer {
    Frame,
    Tweet,
}

/// Footprint of a loaded embed in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EmbedSize {
    /// Fixed `width : height` ratio.
    Aspect(u16, u16),
    /// Fixed height until the frame reports its own.
    Height(u16),
}

/// A recognized third-party URL together with its frame address and layout.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmbedDescriptor {
    pub provider: EmbedProvider,
    pub renderer: EmbedRenderer,
    /// Stable identity (`<provider>:<resource>`), used for per-embed consent.
    pub id: String,
    /// Normalized URL opened when leaving the transcript.
    pub source_url: String,
    /// Theme-neutral frame address; prefer [`EmbedDescriptor::frame_url`] when loading.
    pub embed_url: String,
    pub size: EmbedSize,
    pub max_width: u16,
}

impl EmbedDescriptor {
    /// Frame address including the provider's theme parameter for the active color mode.
    pub fn frame_url(&self, dark: bool) -> String {
        match self.provider {
            EmbedProvider::Twitter => format!(
                "{}&theme={}&dnt=true",
                self.embed_url,
                if dark { "dark" } else { "light" }
            ),
            EmbedProvider::Spotify => format!(
                "{}?utm_source=generator{}",
                self.embed_url,
                if dark { "&theme=0" } else { "" }
            ),
            _ => self.embed_url.clone(),
        }
    }
}

/// Strips one leading `www.` / `m.` / `mobile.` label (`Url` already lowercases hosts).
fn bare_host(host: &str) -> &str {
    ["www.", "m.", "mobile."]
        .iter()
        .find_map(|p| host.strip_prefix(p))
        .unwrap_or(host)
}

/// Accepts `com`, `de`, `co.uk`, `com.au` style public suffixes, so `google.evil.example`
/// is never presented as a Google host.
fn is_public_suffix(suffix: &str) -> bool {
    let tld = |s: &str| (2..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase());
    match suffix.split_once('.') {
        None => tld(suffix),
        Some((second, country)) => {
            matches!(second, "co" | "com") && country.len() == 2 && tld(country)
        }
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn segments(url: &Url) -> Vec<&str> {
    url.path().split('/').filter(|s| !s.is_empty()).collect()
}

fn segment_after<'a>(segs: &[&'a str], marker: &str) -> Option<&'a str> {
    let at = segs.iter().position(|s| *s == marker)?;
    segs.get(at + 1).copied().filter(|s| is_digits(s))
}

fn query_value(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v.into_owned())
}

fn encode_query(pairs: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

struct Shape {
    size: EmbedSize,
    max_width: u16,
}

const VIDEO: Shape = Shape {
    size: EmbedSize::Aspect(16, 9),
    max_width: 640,
};
const MAP: Shape = Shape {
    size: EmbedSize::Aspect(16, 10),
    max_width: 640,
};

fn descriptor(
    provider: EmbedProvider,
    resource: &str,
    url: &Url,
    embed_url: String,
    shape: Shape,
) -> EmbedDescriptor {
    EmbedDescriptor {
        provider,
        renderer: if provider == EmbedProvider::Twitter {
            EmbedRenderer::Tweet
        } else {
            EmbedRenderer::Frame
        },
        id: format!("{}:{resource}", provider.slug()),
        source_url: url.as_str().to_owned(),
        embed_url,
        size: shape.size,
        max_width: shape.max_width,
    }
}

/// Parses `90` or an ordered `1h2m3s` clock into positive seconds.
fn start_seconds(raw: &str) -> Option<u64> {
    if is_digits(raw) {
        return raw.parse().ok().filter(|&s| s > 0);
    }
    let (mut rest, mut total) = (raw, 0u64);
    for (unit, scale) in [('h', 3600), ('m', 60), ('s', 1)] {
        if let Some((digits, tail)) = rest.split_once(unit) {
            if !is_digits(digits) {
                return None;
            }
            let part = digits.parse::<u64>().ok()?.checked_mul(scale)?;
            total = total.checked_add(part)?;
            rest = tail;
        }
    }
    (rest.is_empty() && total > 0).then_some(total)
}

fn youtube(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    let segs = segments(url);
    let id = match host {
        "youtu.be" => (*segs.first()?).to_owned(),
        "youtube.com" | "youtube-nocookie.com" => match *segs.first()? {
            "watch" => query_value(url, "v")?,
            "embed" | "shorts" | "live" | "v" => (*segs.get(1)?).to_owned(),
            _ => return None,
        },
        _ => return None,
    };
    if id.len() != 11 || !is_token(&id) {
        return None;
    }
    let mut embed = format!("https://www.youtube-nocookie.com/embed/{id}?modestbranding=1&rel=0");
    let start = query_value(url, "t").or_else(|| query_value(url, "start"));
    if let Some(secs) = start.as_deref().and_then(start_seconds) {
        embed.push_str(&format!("&start={secs}"));
    }
    Some(descriptor(EmbedProvider::YouTube, &id, url, embed, VIDEO))
}

fn vimeo(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    if !matches!(host, "vimeo.com" | "player.vimeo.com") {
        return None;
    }
    let segs = segments(url);
    let id = match segs.as_slice() {
        [id]
        | ["video", id]
        | ["manage", "videos", id]
        | ["channels", _, id]
        | ["groups", _, "videos", id]
        | ["album", _, "video", id]
        | ["showcase", _, "video", id]
        | ["ondemand", _, id]
            if is_digits(id) =>
        {
            *id
        }
        _ => return None,
    };
    let embed = format!("https://player.vimeo.com/video/{id}");
    Some(descriptor(EmbedProvider::Vimeo, id, url, embed, VIDEO))
}

fn instagram(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    if host != "instagram.com" {
        return None;
    }
    let segs = segments(url);
    let kind = match *segs.first()? {
        "reel" | "reels" => "reel",
        "p" => "p",
        "tv" => "tv",
        _ => return None,
    };
    let code = segs.get(1).filter(|c| is_token(c))?;
    let shape = Shape {
        size: EmbedSize::Height(450),
        max_width: 400,
    };
    let embed = format!("https://www.instagram.com/{kind}/{code}/embed");
    Some(descriptor(
        EmbedProvider::Instagram,
        code,
        url,
        embed,
        shape,
    ))
}

fn pinterest(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    let suffix = host.strip_prefix("pinterest.").or_else(|| {
        let (locale, rest) = host.split_once('.')?;
        (locale.len() == 2).then(|| rest.strip_prefix("pinterest."))?
    })?;
    let segs = segments(url);
    if !is_public_suffix(suffix) || segs.first() != Some(&"pin") {
        return None;
    }
    let id = segs.get(1).filter(|s| is_digits(s))?;
    let shape = Shape {
        size: EmbedSize::Height(380),
        max_width: 236,
    };
    let embed = format!("https://assets.pinterest.com/ext/embed.html?id={id}");
    Some(descriptor(EmbedProvider::Pinterest, id, url, embed, shape))
}

fn tiktok(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    if host != "tiktok.com" {
        return None;
    }
    let id = segment_after(&segments(url), "video")?;
    let shape = Shape {
        size: EmbedSize::Aspect(9, 16),
        max_width: 365,
    };
    let embed = format!("https://www.tiktok.com/player/v1/{id}");
    Some(descriptor(EmbedProvider::TikTok, id, url, embed, shape))
}

fn twitter(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    if !matches!(host, "twitter.com" | "x.com") {
        return None;
    }
    let id = segment_after(&segments(url), "status")?;
    let shape = Shape {
        size: EmbedSize::Height(320),
        max_width: 480,
    };
    let embed = format!("https://platform.twitter.com/embed/Tweet.html?id={id}");
    Some(descriptor(EmbedProvider::Twitter, id, url, embed, shape))
}

fn spotify(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    if host != "open.spotify.com" {
        return None;
    }
    let segs = segments(url);
    let start = usize::from(segs.first()?.starts_with("intl-"));
    let (kind, id) = (*segs.get(start)?, *segs.get(start + 1)?);
    let known = matches!(
        kind,
        "album" | "artist" | "episode" | "playlist" | "show" | "track"
    );
    if !known || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let shape = Shape {
        size: EmbedSize::Height(152),
        max_width: 480,
    };
    let embed = format!("https://open.spotify.com/embed/{kind}/{id}");
    let resource = format!("{kind}:{id}");
    Some(descriptor(
        EmbedProvider::Spotify,
        &resource,
        url,
        embed,
        shape,
    ))
}

/// Splits a leading finite decimal (`-12.5`) off `s`.
fn take_number(s: &str, signed: bool) -> Option<(&str, &str)> {
    let sign = usize::from(signed && s.starts_with('-'));
    let digits = |from: usize| s[from..].bytes().take_while(u8::is_ascii_digit).count();
    let whole = digits(sign);
    if whole == 0 {
        return None;
    }
    let mut end = sign + whole;
    if s[end..].starts_with('.') {
        let frac = digits(end + 1);
        if frac > 0 {
            end += 1 + frac;
        }
    }
    (end <= 32).then(|| s.split_at(end))
}

fn map_coordinates(path: &str) -> Option<(String, Option<String>)> {
    path.match_indices('@').find_map(|(at, _)| {
        let (lat, rest) = take_number(&path[at + 1..], true)?;
        let (lng, rest) = take_number(rest.strip_prefix(',')?, true)?;
        let zoom = rest
            .strip_prefix(',')
            .and_then(|r| take_number(r, false))
            .filter(|(_, tail)| tail.starts_with('z'))
            .and_then(|(z, _)| z.parse::<f64>().ok())
            .map(|z| format!("{:.0}", z.round()));
        Some((format!("{lat},{lng}"), zoom))
    })
}

fn decode_component(raw: &str) -> Option<String> {
    let guarded = raw.replace('&', "%26");
    form_urlencoded::parse(guarded.as_bytes())
        .next()
        .map(|(k, v)| {
            if v.is_empty() {
                k.into_owned()
            } else {
                format!("{k}={v}")
            }
        })
}

fn google_maps(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    let maps_host = host.strip_prefix("maps.google.");
    let suffix = maps_host.or_else(|| host.strip_prefix("google."))?;
    let on_maps_path = url.path() == "/maps" || url.path().starts_with("/maps/");
    if !is_public_suffix(suffix) || !(maps_host.is_some() || on_maps_path) {
        return None;
    }
    let (query, zoom) = map_coordinates(url.path())
        .or_else(|| {
            query_value(url, "q")
                .or_else(|| query_value(url, "query"))
                .map(|q| (q, None))
        })
        .or_else(|| {
            let (_, name) = url.path().split_once("/place/")?;
            let name = name.split(['/', '@']).next().filter(|n| !n.is_empty())?;
            Some((decode_component(name)?, None))
        })?;
    let mut params = vec![("output", "embed"), ("q", query.as_str())];
    let mut resource = query.clone();
    if let Some(z) = zoom.as_deref() {
        params.push(("z", z));
        resource.push('@');
        resource.push_str(z);
    }
    let embed = format!("https://maps.google.com/maps?{}", encode_query(&params));
    Some(descriptor(
        EmbedProvider::GoogleMaps,
        &resource,
        url,
        embed,
        MAP,
    ))
}

fn open_street_map(url: &Url, host: &str) -> Option<EmbedDescriptor> {
    if host != "openstreetmap.org" {
        return None;
    }
    let (_, state) = url.fragment()?.split_once("map=")?;
    let (zoom, rest) = take_number(state, false)?;
    let (lat, rest) = take_number(rest.strip_prefix('/')?, true)?;
    let (lng, _) = take_number(rest.strip_prefix('/')?, true)?;
    let num = |s: &str| s.parse::<f64>().ok();
    let (zoom, lat, lng) = (num(zoom)?, num(lat)?, num(lng)?);
    if zoom > 30.0 || lat.abs() > 90.0 || lng.abs() > 180.0 {
        return None;
    }
    let lng_delta = 360.0 / zoom.exp2();
    let lat_delta = lng_delta / 2.0;
    let bbox = format!(
        "{:.5},{:.5},{:.5},{:.5}",
        lng - lng_delta / 2.0,
        lat - lat_delta / 2.0,
        lng + lng_delta / 2.0,
        lat + lat_delta / 2.0
    );
    let marker = format!("{lat},{lng}");
    let query = encode_query(&[("bbox", &bbox), ("layer", "mapnik"), ("marker", &marker)]);
    let embed = format!("https://www.openstreetmap.org/export/embed.html?{query}");
    let resource = format!("{marker}@{zoom}");
    Some(descriptor(
        EmbedProvider::OpenStreetMap,
        &resource,
        url,
        embed,
        MAP,
    ))
}

/// Resolves `raw_url` to a rich-embed descriptor, or `None` when no provider matches.
///
/// Rejects non-HTTP(S) schemes, embedded credentials, whitespace, and control characters.
pub fn detect_embed(raw_url: &str) -> Option<EmbedDescriptor> {
    let http = |p: &str| {
        raw_url
            .get(..p.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(p))
    };
    if !(http("https://") || http("http://"))
        || raw_url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let url = Url::parse(raw_url).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = bare_host(url.host_str()?);
    [
        youtube,
        vimeo,
        instagram,
        pinterest,
        tiktok,
        twitter,
        spotify,
        google_maps,
        open_street_map,
    ]
    .iter()
    .find_map(|matcher| matcher(&url, host))
}

/// Host caption for a descriptor (`x.com` for posts, otherwise the host without `www.`).
pub fn embed_host_label(descriptor: &EmbedDescriptor) -> String {
    if descriptor.provider == EmbedProvider::Twitter {
        return "x.com".to_owned();
    }
    Url::parse(&descriptor.source_url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.strip_prefix("www.").unwrap_or(h).to_owned())
        })
        .unwrap_or_else(|| descriptor.provider.label().to_owned())
}

#[cfg(test)]
#[path = "url_embeds_tests.rs"]
mod tests;
