//! Diagrams made to waste time or memory must be refused quickly, and slow ones retried.

use std::time::{Duration, Instant};

use wings_ui::Theme;

use super::cache::{
    CacheEntry, DiagramCache, DiagramCacheKey, MAX_TIMEOUTS, RETRY_DELAY, RenderTicket, SlotLookup,
};
use super::model::{Deadline, DiagramError, FenceKind, RenderLimits};
use super::raster::{RenderedPng, rasterize_svg};
use super::view::{execute_render, execute_render_within};
use super::xml::DiagramPalette;

/// Generous for a debug build on a loaded machine; without the limits these take minutes or
/// several gigabytes.
const QUICK: Duration = Duration::from_secs(10);

#[cfg(test)]
fn svg(size: &str, body: &str) -> String {
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" {size}>{body}</svg>")
}

const SMALL: &str = "width=\"400\" height=\"300\"";
const HUGE: &str = "width=\"4096\" height=\"4096\"";

/// Renders without a time limit, so only the size limits can stop it.
fn render(src: &str) -> Result<RenderedPng, DiagramError> {
    let limits = RenderLimits {
        max_time: Duration::from_secs(600),
        ..Default::default()
    };
    let pal = DiagramPalette::from_theme(&Theme::dark());
    let mut deadline = Deadline::start(limits.max_time)?;
    let src = src.to_owned();
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || rasterize_svg(&src, true, 2.0, &pal, &limits, &mut deadline))
        .expect("spawn")
        .join()
        .expect("no panic")
}

fn assert_refused(name: &str, src: &str) {
    let start = Instant::now();
    let result = render(src).map(|_| ());
    assert!(
        matches!(
            result,
            Err(DiagramError::SvgTooLarge | DiagramError::NestingTooDeep | DiagramError::UnsafeSvg)
        ),
        "{name}: {result:?}"
    );
    assert!(start.elapsed() < QUICK, "{name}: {:?}", start.elapsed());
}

#[test]
fn deep_nesting_is_refused() {
    let deep = |n: usize| {
        "<g opacity=\"0.9\">".repeat(n) + "<rect width=\"9\" height=\"9\"/>" + &"</g>".repeat(n)
    };
    assert_refused("nested groups", &svg(SMALL, &deep(500)));
    // Every step refers to the next, so the text itself is not nested.
    let chain: String = (0..400)
        .map(|i| format!("<g id=\"n{i}\"><use href=\"#n{}\"/></g>", i + 1))
        .collect();
    assert_refused("chained references", &svg(SMALL, &chain));
    let doubled: String = (0..40)
        .map(|i| {
            format!(
                "<g id=\"n{i}\"><use href=\"#n{0}\"/><use href=\"#n{0}\"/></g>",
                i + 1
            )
        })
        .collect();
    assert_refused("doubling references", &svg(SMALL, &doubled));
}

#[test]
fn many_isolated_groups_with_filters_or_masks_are_refused() {
    let filter = "<filter id=\"f\" x=\"-2\" y=\"-2\" width=\"5\" height=\"5\"><feGaussianBlur stdDeviation=\"30\"/>\
                  <feMorphology operator=\"dilate\" radius=\"40\"/></filter>";
    let filtered = "<g filter=\"url(#f)\"><rect width=\"4096\" height=\"4096\"/></g>".repeat(600);
    assert_refused("filters", &svg(HUGE, &(filter.to_owned() + &filtered)));
    let small = "<filter id=\"f\"><feGaussianBlur stdDeviation=\"1\"/></filter>".to_owned()
        + &"<g filter=\"url(#f)\"><rect width=\"4096\" height=\"4096\"/></g>".repeat(8);
    assert_refused("small blurs", &svg(HUGE, &small));
    let mask = "<mask id=\"m\"><rect width=\"4096\" height=\"4096\" fill=\"white\"/></mask>";
    let masked = "<g mask=\"url(#m)\"><rect width=\"4096\" height=\"4096\"/></g>".repeat(600);
    assert_refused("masks", &svg(HUGE, &(mask.to_owned() + &masked)));
    // Layers inside layers are all held at once.
    let nested =
        "<g opacity=\"0.9\"><rect width=\"4096\" height=\"4096\"/>".repeat(60) + &"</g>".repeat(60);
    assert_refused("nested layers", &svg(HUGE, &nested));
}

#[test]
fn a_huge_canvas_or_tile_is_refused() {
    let gradient: String = (0..900)
        .map(|i| format!("<stop offset=\"{}\"/>", i as f32 / 900.0))
        .collect();
    let fills = "<rect width=\"4096\" height=\"4096\" fill=\"url(#g)\"/>".repeat(400);
    let body = format!("<linearGradient id=\"g\">{gradient}</linearGradient>{fills}");
    assert_refused("huge fills", &svg(HUGE, &body));
    let tile = "<pattern id=\"p\" width=\"20000\" height=\"20000\" patternUnits=\"userSpaceOnUse\">\
                <rect width=\"9\" height=\"9\"/></pattern><rect width=\"9\" height=\"9\" fill=\"url(#p)\"/>";
    assert_refused("huge tile", &svg(SMALL, tile));
    let size = "width=\"99999999\" height=\"99999999\"";
    let result = render(&svg(size, "<rect width=\"9\" height=\"9\"/>"));
    assert_eq!(result.map(|_| ()), Err(DiagramError::DimensionsTooLarge));
}

#[test]
fn slow_selectors_and_dashes_are_refused() {
    let nested = "<g>".repeat(60) + "<rect width=\"9\" height=\"9\"/>" + &"</g>".repeat(60);
    let css = format!("<style>x {}rect{{fill:red}}</style>", "* ".repeat(14));
    assert_refused("selector", &svg(SMALL, &(css + &nested)));
    let refs: String = (0..1000).map(|i| format!("mask:url(#n{i});")).collect();
    let shapes = "<rect width=\"9\" height=\"9\"/>".repeat(1000);
    let css = format!("<style>rect{{{refs}}}</style>{shapes}");
    assert_eq!(
        render(&svg(SMALL, &css)).map(|_| ()),
        Err(DiagramError::SvgTooLarge)
    );
    let dashes = "<path d=\"M0 0H400\" stroke=\"red\" stroke-dasharray=\"0.001\"/>";
    assert_refused("dashes", &svg(SMALL, dashes));
}

#[test]
fn ordinary_svg_effects_still_draw() {
    let body = "<defs><marker id=\"a\" markerWidth=\"8\" markerHeight=\"8\" orient=\"auto\">\
        <path class=\"line\" d=\"M0 0L8 4L0 8z\"/></marker>\
        <filter id=\"s\"><feDropShadow dx=\"0\" dy=\"2\" stdDeviation=\"3\"/></filter>\
        <mask id=\"m\"><rect width=\"800\" height=\"600\" fill=\"white\"/></mask>\
        <linearGradient id=\"g\"><stop offset=\"0\" stop-color=\"red\"/><stop offset=\"1\"/></linearGradient>\
        <pattern id=\"p\" width=\"10\" height=\"10\" patternUnits=\"userSpaceOnUse\"><circle r=\"2\"/></pattern>\
        <g id=\"icon\"><circle r=\"9\"/></g></defs>\
        <style>.line { marker-end: url(#a); stroke: gray } g.card > rect { fill: url(#g) }</style>\
        <rect width=\"800\" height=\"600\" fill=\"url(#p)\"/>";
    let cards: String = (0..30)
        .map(|i| {
            format!(
                "<g class=\"card\" filter=\"url(#s)\" transform=\"translate({} {})\">\
                 <rect width=\"120\" height=\"70\" rx=\"8\"/><text x=\"9\" y=\"30\">Card {i}</text>\
                 <use href=\"#icon\" x=\"99\" y=\"20\"/></g>\
                 <path class=\"line\" d=\"M0 {i}L500 {i}\" stroke-dasharray=\"4 3\"/>",
                i % 6 * 130,
                i / 6 * 100
            )
        })
        .collect();
    let masked =
        "<g mask=\"url(#m)\" opacity=\"0.8\"><circle cx=\"400\" cy=\"300\" r=\"200\"/></g>";
    let png = render(&svg(
        "width=\"800\" height=\"600\"",
        &(body.to_owned() + &cards + masked),
    ));
    assert_eq!(png.map(|p| p.pixel_width), Ok(1600), "full sharpness");
}

fn ticket(cache: &mut DiagramCache, key: &DiagramCacheKey, now: Instant) -> RenderTicket {
    match cache.begin_slot_at("slot", key.clone(), now) {
        SlotLookup::Spawn(t) => *t,
        SlotLookup::Hit => panic!("hit"),
        SlotLookup::Pending => panic!("pending"),
        SlotLookup::Wait(d) => panic!("wait {d:?}"),
    }
}

#[test]
fn a_timeout_is_retried_later_and_only_a_few_times() {
    let mut cache = DiagramCache::new(4, 1024 * 1024);
    let key = DiagramCacheKey::new(FenceKind::Mermaid, "graph TD\nA-->B", Theme::dark(), 4);
    let mut now = Instant::now();
    for attempt in 0..MAX_TIMEOUTS {
        let t = ticket(&mut cache, &key, now);
        assert_eq!(t.timeouts, attempt);
        let limits = RenderLimits {
            max_time: Duration::from_nanos(1),
            ..Default::default()
        };
        let outcome = execute_render_within(&t, 1.0, &limits);
        assert!(matches!(outcome, CacheEntry::TimedOut));
        assert!(cache.complete_at(&t, outcome, now));
        if attempt + 1 < MAX_TIMEOUTS {
            assert!(cache.peek(&key).is_none(), "a timeout is not a failure");
            let delay = RETRY_DELAY * 2u32.pow(attempt);
            // One wake-up is asked for, not one per frame.
            assert!(
                matches!(cache.begin_slot_at("slot", key.clone(), now), SlotLookup::Wait(d) if d == delay)
            );
            assert!(matches!(
                cache.begin_slot_at("slot", key.clone(), now),
                SlotLookup::Pending
            ));
            now += delay;
        }
    }
    assert!(matches!(cache.peek(&key), Some(CacheEntry::Failed)));

    // A retry that has enough time is shown.
    let key = DiagramCacheKey::new(FenceKind::Mermaid, "graph TD\nA-->C", Theme::dark(), 4);
    let t = ticket(&mut cache, &key, now);
    assert!(cache.complete_at(&t, CacheEntry::TimedOut, now));
    drop(t);
    let t = ticket(&mut cache, &key, now + RETRY_DELAY);
    let outcome = execute_render(&t, 1.0);
    assert!(cache.complete_at(&t, outcome, now));
    assert!(matches!(cache.peek(&key), Some(CacheEntry::Ready(_))));
}

#[test]
fn few_diagrams_draw_at_once_and_evicted_ones_rest() {
    let mut cache = DiagramCache::new(1, 64 * 1024 * 1024);
    let key = |s: &str| DiagramCacheKey::new(FenceKind::Mermaid, s, Theme::dark(), 4);
    let (a, b, c) = (
        key("graph TD\nA-->B"),
        key("graph TD\nB-->C"),
        key("graph TD\nC-->D"),
    );
    let now = Instant::now();
    let first = ticket(&mut cache, &a, now);
    let second = ticket(&mut cache, &b, now);
    assert!(matches!(
        cache.begin_slot_at("slot-3", c.clone(), now),
        SlotLookup::Pending
    ));
    let drawn = execute_render_within(
        &first,
        1.0,
        &RenderLimits {
            max_time: Duration::from_secs(60),
            ..Default::default()
        },
    );
    drop((first, second));
    cache.insert(a.clone(), drawn);
    assert!(matches!(
        cache.begin_slot_at("slot-3", c.clone(), now),
        SlotLookup::Spawn(_)
    ));
    cache.insert(c, CacheEntry::Failed);
    assert!(cache.peek(&a).is_none(), "evicted");
    let mut again = DiagramCache::new(1, 1024);
    std::mem::swap(&mut again, &mut cache);
    assert!(matches!(
        again.begin_slot_at("slot-1", a, now),
        SlotLookup::Pending | SlotLookup::Wait(_)
    ));
}

#[test]
fn ordering_many_containers_respects_the_time_limit() {
    let mut src = String::from("flowchart TD\n");
    for i in 0..120 {
        src += &format!("subgraph g{i}\na{i} --> b{i}\nend\n");
    }
    for i in 0..500usize {
        src += &format!("a{} --> b{}\n", i * 7 % 120, i * 53 % 120);
    }
    let limits = RenderLimits::default();
    let start = Instant::now();
    let _ = super::render_diagram_to_png(FenceKind::Mermaid, &src, &Theme::dark(), 1.0, &limits);
    assert!(start.elapsed() < QUICK, "{:?}", start.elapsed());
}
