//! Runtime cache, stale-result dropping, streaming deferral, theme/scale re-render,
//! copy-text preservation, and synthetic PNG render suite (10 diagrams × light & dark).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{IntoElement, div};
use wings_ui::{PortalAccent, Theme, ThemeSkin};

use crate::markdown::{Block, parse_markdown, with_syntax_cache};
use crate::model::ActionHandler;

use super::cache::{
    CacheEntry, DiagramCache, DiagramCacheKey, RenderedDiagram, SlotLookup, clear_global_cache,
    global_cache, quantize_scale,
};
use super::model::{FenceKind, RenderLimits};
use super::raster::decode_png_to_render_image;
use super::view::{execute_render, fit_diagram_size};
use super::{
    DiagramPalette, is_fence_unclosed, parse_invocations, render_diagram_to_png, render_fence,
    reset_parse_invocations,
};

const SIMPLE_FLOW: &str = "flowchart TD\n  A[Start] --> B[End]";

pub(super) fn sample_diagrams() -> Vec<(&'static str, FenceKind, &'static str)> {
    vec![
        (
            "01-flowchart-td-subgraphs",
            FenceKind::Mermaid,
            "---\ntitle: Request Lifecycle\n---\nflowchart TD\n  client([Browser]) --> gw[API Gateway]\n  subgraph backend [Backend Services]\n    gw --> auth{Authenticated?}\n    auth -->|Yes| app(Order Service)\n    auth -->|No| reject>401 Unauthorized]\n    app --> db[(PostgreSQL)]\n    app -.->|event| bus((Event Bus))\n  end\n  db --> done(((OK)))\n  reject -.-> client\n",
        ),
        (
            "02-flowchart-lr-shapes",
            FenceKind::Mermaid,
            "flowchart LR\n  in[/Source CSV/] --> norm[[Normalize]]\n  norm --> check{{Valid?}}\n  check == fast ==> out[\\Parquet\\]\n  check -.->|warn| dlq[(Dead Letter)]\n  out --o metrics([Metrics])\n  dlq --x drop[Drop]\n",
        ),
        (
            "03-flowchart-bt-rl",
            FenceKind::Mermaid,
            "flowchart RL\n  A[Client] <--> B[Edge Cache] --> C[Origin] --> D[(Storage)]\n",
        ),
        (
            "04-sequence-auth",
            FenceKind::Mermaid,
            "sequenceDiagram\n  title OAuth Token Exchange\n  autonumber\n  actor U as User\n  participant App as Client App\n  participant IdP as Identity Provider\n  U->>+App: Click Sign In\n  App->>+IdP: Authorize + PKCE\n  Note over App,IdP: State nonce verified\n  alt Consent granted\n    IdP-->>App: Authorization code\n    App->>IdP: Exchange for token\n    IdP-->>-App: Access + ID token\n  else Denied\n    IdP--xApp: access_denied\n  end\n  App->>App: Persist session\n  loop Refresh\n    App-)IdP: Keepalive\n  end\n  App-->>-U: Signed in\n",
        ),
        (
            "05-class-domain",
            FenceKind::Mermaid,
            "classDiagram\n  title Order Domain Model\n  direction TB\n  class Store~T~ {\n    <<interface>>\n    +get(id: UUID) T\n    +put(item: T) void\n  }\n  class Order {\n    -UUID id\n    -Money total\n    +submit() bool\n    +cancel() void\n  }\n  class LineItem {\n    +String sku\n    +int qty\n  }\n  class PostgresStore {\n    +get(id: UUID) Order\n    +put(item: Order) void\n  }\n  Order \"1\" *-- \"1..*\" LineItem : contains\n  Store <|.. PostgresStore : implements\n  PostgresStore --> Order : saves\n",
        ),
        (
            "06-state-v2-composite",
            FenceKind::Mermaid,
            "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Active : start\n  state \"Active Run\" as Active {\n    [*] --> Plan\n    Plan --> Execute : ready\n    Execute --> Verify : done\n    Verify --> [*]\n  }\n  state ok <<choice>>\n  Active --> ok\n  ok --> Completed : pass\n  ok --> Idle : retry\n  Completed : All checks green\n  Completed --> [*]\n",
        ),
        (
            "07-er-schema",
            FenceKind::Mermaid,
            "erDiagram\n  WORKSPACE ||--o{ PROJECT : owns\n  PROJECT ||--o{ TASK : tracks\n  USER ||--o{ TASK : assigned\n  WORKSPACE {\n    uuid id PK\n    string slug UK\n  }\n  PROJECT {\n    uuid id PK\n    uuid workspace_id FK\n    string name\n  }\n  TASK {\n    uuid id PK\n    uuid project_id FK\n    string status\n  }\n  USER {\n    uuid id PK\n    string email UK\n  }\n",
        ),
        (
            "08-pie-budget",
            FenceKind::Mermaid,
            "pie showData title Build Time Breakdown (sec)\n  \"Compile Rust\" : 48\n  \"Link\" : 18\n  \"Unit Tests\" : 22\n  \"Clippy\" : 9\n  \"Assets\" : 3\n",
        ),
        (
            "09-gantt-roadmap",
            FenceKind::Mermaid,
            "gantt\n  title Native Embeds Rollout\n  dateFormat YYYY-MM-DD\n  section Parsers\n    Flowchart & state :done, p1, 2026-02-01, 6d\n    Sequence & class  :done, p2, after p1, 5d\n    ER, pie & gantt   :active, p3, after p2, 4d\n  section Renderer\n    Layered layout    :crit, r1, after p1, 9d\n    Raster & cache    :r2, after r1, 5d\n    Ship beta         :milestone, after p3 r2, 0d\n",
        ),
        (
            "10-fenced-svg",
            FenceKind::Svg,
            concat!(
                "<",
                "svg xmlns=\"http://www.w3.org/2000/svg\" width=\"280\" height=\"120\" viewBox=\"0 0 280 120\">",
                "<defs><linearGradient id=\"hero-grad\" x1=\"0\" y1=\"0\" x2=\"1\" y2=\"1\">",
                "<stop offset=\"0%\" stop-color=\"rgb(90,120,255)\"/>",
                "<stop offset=\"100%\" stop-color=\"rgb(30,200,165)\"/>",
                "</linearGradient></defs>",
                "<rect x=\"12\" y=\"12\" width=\"256\" height=\"96\" rx=\"14\" fill=\"url(#hero-grad)\" fill-opacity=\"0.20\" stroke=\"url(#hero-grad)\" stroke-width=\"2\"/>",
                "<circle cx=\"56\" cy=\"60\" r=\"22\" fill=\"url(#hero-grad)\"/>",
                "<text x=\"94\" y=\"52\" font-size=\"16\" font-weight=\"600\" fill=\"currentColor\">Sandboxed SVG</text>",
                "<text x=\"94\" y=\"74\" font-size=\"12\" fill=\"currentColor\" fill-opacity=\"0.75\">Bundled fonts &amp; local refs</text>",
                "</",
                "svg>",
            ),
        ),
    ]
}

#[test]
fn lru_cache_evicts_oldest_and_drops_stale_results() {
    let mut cache = DiagramCache::new(3, 1024 * 1024);
    let k = |name: &str| DiagramCacheKey::new(FenceKind::Mermaid, name, Theme::dark(), 4);

    cache.insert(k("a"), CacheEntry::Failed);
    cache.insert(k("b"), CacheEntry::Failed);
    cache.insert(k("c"), CacheEntry::Failed);
    // Touch `a` so `b` becomes least recently used.
    assert!(cache.get(&k("a")).is_some());
    cache.insert(k("d"), CacheEntry::Failed);
    assert_eq!(cache.len(), 3);
    assert!(cache.peek(&k("b")).is_none());
    assert!(cache.peek(&k("a")).is_some());
    assert!(cache.peek(&k("c")).is_some());
    assert!(cache.peek(&k("d")).is_some());
    assert!(cache.total_bytes() <= 1024 * 1024);

    // Deduplication and stale-result drop.
    let key1 = DiagramCacheKey::new(FenceKind::Mermaid, "x1", Theme::light(), 4);
    let key2 = DiagramCacheKey::new(FenceKind::Mermaid, "x1", Theme::dark(), 4);
    let SlotLookup::Spawn(t1) = cache.begin_slot("slot-1", key1.clone()) else {
        panic!("expected spawn t1");
    };
    assert!(matches!(
        cache.begin_slot("slot-2", key1.clone()),
        SlotLookup::Pending
    ));
    // Slot 1 switches to dark theme while t1 is still in flight; slot 2 still wants key1,
    // so switch slot 2 too to make t1 completely stale.
    let SlotLookup::Spawn(t2) = cache.begin_slot("slot-1", key2.clone()) else {
        panic!("expected spawn t2");
    };
    assert!(matches!(
        cache.begin_slot("slot-2", key2.clone()),
        SlotLookup::Pending
    ));
    // Completing stale t1 must be dropped without caching or requesting refresh.
    assert!(!cache.complete(&t1, CacheEntry::Failed));
    assert!(cache.peek(&key1).is_none());
    // Completing current t2 succeeds and caches key2.
    assert!(cache.complete(&t2, CacheEntry::Failed));
    assert!(cache.peek(&key2).is_some());
    assert_eq!(cache.in_flight_len(), 0);
}

#[test]
fn streaming_unclosed_group_and_failed_fences_fall_back_without_parsing() {
    clear_global_cache();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();

    // Streaming suppresses parsing entirely.
    reset_parse_invocations();
    let mut used_fallback = Cell::new(false);
    let _ = with_syntax_cache(false, || {
        render_fence(
            "m1",
            "m1:code:0",
            Some("mermaid"),
            SIMPLE_FLOW,
            &theme,
            &handler,
            || {
                used_fallback.set(true);
                div()
            },
        )
    })
    .into_any_element();
    assert!(used_fallback.get());
    assert_eq!(parse_invocations(), 0);

    // Unclosed fence is flagged and never scheduled.
    let unclosed_md = "```mermaid\nflowchart TD\n  A --> B";
    let unclosed_blocks = parse_markdown(unclosed_md);
    let [Block::CodeBlock { lang, code }] = unclosed_blocks.as_slice() else {
        panic!("expected single code block");
    };
    assert!(is_fence_unclosed(code));
    used_fallback = Cell::new(false);
    let _ = render_fence(
        "m2",
        "m2:code:0",
        lang.as_deref(),
        code,
        &theme,
        &handler,
        || {
            used_fallback.set(true);
            div()
        },
    )
    .into_any_element();
    assert!(used_fallback.get());
    assert_eq!(parse_invocations(), 0);

    // Closed fence is NOT flagged unclosed and renders pending container on cache miss.
    let closed_md = "```mermaid\nflowchart TD\n  A --> B\n```";
    let closed_blocks = parse_markdown(closed_md);
    let [Block::CodeBlock { lang, code }] = closed_blocks.as_slice() else {
        panic!("expected single closed code block");
    };
    assert!(!is_fence_unclosed(code));

    // Group-chat messages always show source fallback.
    let group_fb = Cell::new(false);
    let group_el = render_fence(
        "group-msg-r1-1",
        "group-msg-r1-1:code:0",
        lang.as_deref(),
        code,
        &theme,
        &handler,
        || {
            group_fb.set(true);
            div()
        },
    );
    assert!(group_fb.get());
    let _ = group_el.into_any_element();

    // Cached Failed entry invokes fallback directly (no diagram card).
    let fail_key = DiagramCacheKey::new(FenceKind::Mermaid, "invalid!!!", theme, 4);
    global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(fail_key, CacheEntry::Failed);
    let fail_fb = Cell::new(false);
    let _ = render_fence(
        "m3",
        "m3:code:0",
        Some("mermaid"),
        "invalid!!!",
        &theme,
        &handler,
        || {
            fail_fb.set(true);
            div()
        },
    )
    .into_any_element();
    assert!(fail_fb.get());

    // Cached Ready entry skips fallback and mounts diagram card.
    let png = render_diagram_to_png(
        FenceKind::Mermaid,
        code,
        &theme,
        1.0,
        &RenderLimits::default(),
    )
    .expect("render");
    let image = decode_png_to_render_image(&png.png_bytes).expect("decode");
    let ready_key = DiagramCacheKey::new(FenceKind::Mermaid, code, theme, 4);
    global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ready_key,
            CacheEntry::Ready(Arc::new(RenderedDiagram {
                image,
                png_bytes: png.png_bytes,
                logical_width: png.logical_width,
                logical_height: png.logical_height,
                pixel_width: png.pixel_width,
                pixel_height: png.pixel_height,
                scale_q4: 4,
            })),
        );
    let ready_fb = Cell::new(false);
    let _ = render_fence(
        "m4",
        "m4:code:0",
        lang.as_deref(),
        code,
        &theme,
        &handler,
        || {
            ready_fb.set(true);
            div()
        },
    )
    .into_any_element();
    assert!(!ready_fb.get());
    clear_global_cache();
}

#[test]
fn theme_and_scale_changes_produce_distinct_renders_and_fit_narrow_panes() {
    let limits = RenderLimits::default();
    let dark = render_diagram_to_png(
        FenceKind::Mermaid,
        SIMPLE_FLOW,
        &Theme::dark(),
        1.0,
        &limits,
    )
    .expect("dark");
    let light = render_diagram_to_png(
        FenceKind::Mermaid,
        SIMPLE_FLOW,
        &Theme::light(),
        1.0,
        &limits,
    )
    .expect("light");
    let hidpi = render_diagram_to_png(
        FenceKind::Mermaid,
        SIMPLE_FLOW,
        &Theme::dark(),
        2.0,
        &limits,
    )
    .expect("2x");
    assert_ne!(dark.png_bytes.as_ref(), light.png_bytes.as_ref());
    assert!(hidpi.pixel_width > dark.pixel_width && hidpi.pixel_height > dark.pixel_height);

    let p_dark = DiagramPalette::from_theme(&Theme::dark());
    let p_light = DiagramPalette::from_theme(&Theme::light());
    let p_noir = DiagramPalette::from_theme(&Theme::dark().with_skin(ThemeSkin::Noir));
    let p_accent = DiagramPalette::from_theme(
        &Theme::dark().with_accent(PortalAccent::Custom([0x22, 0xcc, 0x88])),
    );
    assert_ne!(p_dark.bg, p_light.bg);
    assert_ne!(p_dark.fg, p_light.fg);
    assert_ne!(p_dark.bg, p_noir.bg);
    assert_ne!(p_dark.accent, p_accent.accent);
    assert!(p_light.bg.luminance() > p_dark.bg.luminance());

    // Narrow pane, tall clamp, and no upscaling.
    assert_eq!(
        fit_diagram_size(1200.0, 400.0, 300.0, 264.0),
        (300.0, 100.0)
    );
    assert_eq!(fit_diagram_size(200.0, 120.0, 800.0, 264.0), (200.0, 120.0));
    let (tw, th) = fit_diagram_size(400.0, 1000.0, 800.0, 264.0);
    assert!((th - 264.0).abs() < 0.01 && (tw - 105.6).abs() < 0.1);
    assert_eq!(quantize_scale(1.0), 4);
    assert_eq!(quantize_scale(2.0), 8);
    assert_eq!(quantize_scale(9.0), 12);
    assert_eq!(quantize_scale(f32::NAN), 4);
}

#[test]
fn preserves_original_source_for_copy_and_renders_off_ui_thread() {
    let raw_md = "Intro\n\n```mermaid\nflowchart TD\n  A[\"Alpha & Beta\"] --> B\n```\n\nOutro";
    let blocks = parse_markdown(raw_md);
    assert!(blocks.iter().any(|b| matches!(
        b,
        Block::CodeBlock { lang: Some(l), code }
            if l == "mermaid" && code == "flowchart TD\n  A[\"Alpha & Beta\"] --> B"
    )));

    // Execute render worker on a separate OS thread and verify decoded RenderImage returns.
    let main_id = std::thread::current().id();
    let mut cache = DiagramCache::new(4, 1024 * 1024);
    let key = DiagramCacheKey::new(FenceKind::Mermaid, SIMPLE_FLOW, Theme::dark(), 4);
    let SlotLookup::Spawn(ticket) = cache.begin_slot("bg-slot", key) else {
        panic!("expected spawn");
    };
    let worker_ticket = ticket.clone();
    let (worker_id, outcome) = std::thread::spawn(move || {
        (
            std::thread::current().id(),
            execute_render(&worker_ticket, 1.0),
        )
    })
    .join()
    .expect("worker thread joined");
    assert_ne!(worker_id, main_id);
    assert!(matches!(outcome, CacheEntry::Ready(_)));
    assert!(cache.complete(&ticket, outcome));
}

#[test]
fn renders_ten_synthetic_diagrams_in_light_and_dark() {
    let dump_dir = std::env::var_os("WINGS_DUMP_MERMAID_PNGS").map(std::path::PathBuf::from);
    if let Some(ref dir) = dump_dir {
        std::fs::create_dir_all(dir).expect("create dump dir");
    }
    let limits = RenderLimits::default();
    let samples = sample_diagrams();
    assert!(samples.len() >= 10);
    for (name, kind, src) in samples {
        let dark = render_diagram_to_png(kind, src, &Theme::dark(), 2.0, &limits)
            .unwrap_or_else(|e| panic!("{name} dark failed: {e:?}"));
        let light = render_diagram_to_png(kind, src, &Theme::light(), 2.0, &limits)
            .unwrap_or_else(|e| panic!("{name} light failed: {e:?}"));
        for (variant, res) in [("dark", &dark), ("light", &light)] {
            assert!(
                res.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "{name}-{variant}"
            );
            assert!(
                res.pixel_width >= 40 && res.pixel_height >= 40,
                "{name}-{variant}"
            );
            assert!(res.pixel_width <= limits.max_raster_dim, "{name}-{variant}");
            assert!(
                res.pixel_height <= limits.max_raster_dim,
                "{name}-{variant}"
            );
            if let Some(ref dir) = dump_dir {
                std::fs::write(dir.join(format!("{name}-{variant}.png")), &res.png_bytes)
                    .expect("write png");
            }
        }
        assert_ne!(
            dark.png_bytes.as_ref(),
            light.png_bytes.as_ref(),
            "{name} light==dark"
        );
    }
}
