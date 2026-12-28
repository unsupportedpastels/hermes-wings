use super::*;
use gpui::AssetSource;

#[test]
fn register_fonts_batches_and_falls_back_per_font_on_error() {
    let cow = Cow::Borrowed;
    let (mut calls, mut rejected) = (Vec::<usize>::new(), 0usize);

    let empty = register_fonts_with(
        Vec::new(),
        |batch| {
            calls.push(batch.len());
            Ok::<(), ()>(())
        },
        || rejected += 1,
    );
    assert_eq!((empty, calls.as_slice(), rejected), (0, &[][..], 0));

    let happy = register_fonts_with(
        vec![cow(b"A"), cow(b"B"), cow(b"C")],
        |batch| {
            calls.push(batch.len());
            Ok::<(), ()>(())
        },
        || rejected += 1,
    );
    assert_eq!((happy, calls.as_slice(), rejected), (3, &[3][..], 0));

    calls.clear();
    let single_ok = register_fonts_with(
        vec![cow(b"ONE")],
        |batch| {
            calls.push(batch.len());
            Ok::<(), ()>(())
        },
        || rejected += 1,
    );
    assert_eq!((single_ok, calls.as_slice(), rejected), (1, &[1][..], 0));

    calls.clear();
    let single_err = register_fonts_with(
        vec![cow(b"BAD")],
        |batch| {
            calls.push(batch.len());
            Err(())
        },
        || rejected += 1,
    );
    assert_eq!((single_err, calls.as_slice(), rejected), (0, &[1][..], 1));

    (calls, rejected) = (Vec::new(), 0);
    let mut accepted = Vec::new();
    let mixed = register_fonts_with(
        vec![cow(b"A"), cow(b"BAD"), cow(b"C")],
        |batch| {
            calls.push(batch.len());
            if batch.iter().any(|entry| entry.as_ref() == b"BAD") {
                return Err(());
            }
            accepted.extend(batch.into_iter().map(Cow::into_owned));
            Ok(())
        },
        || rejected += 1,
    );
    assert_eq!(
        (mixed, calls.as_slice(), rejected),
        (2, &[3, 1, 1, 1][..], 1)
    );
    assert_eq!(accepted, vec![b"A".to_vec(), b"C".to_vec()]);
}

#[test]
fn attach_fonts_into_assets_and_path_registration_batch_without_extra_loads() {
    let raw = vec![
        FontAsset {
            asset_path: "fonts/a.ttf".into(),
            bytes: Cow::Owned(b"A".to_vec()),
        },
        FontAsset {
            asset_path: "fonts/b.ttf".into(),
            bytes: Cow::Owned(b"BAD".to_vec()),
        },
        FontAsset {
            asset_path: "fonts/c.ttf".into(),
            bytes: Cow::Owned(b"C".to_vec()),
        },
    ];
    let (assets, paths) = attach_fonts_into_assets(WingsAssets::new(), raw);
    assert_eq!(paths, vec!["fonts/a.ttf", "fonts/b.ttf", "fonts/c.ttf"]);

    // Happy path: every path loaded once, registered in one batched call in order.
    let (mut loads, mut calls, mut rejected) = (0usize, Vec::new(), 0usize);
    let mut seen_order = Vec::new();
    let happy = register_font_paths_with(
        &paths,
        |path| {
            loads += 1;
            assets.load(path).ok().flatten()
        },
        |batch| {
            calls.push(batch.len());
            seen_order.extend(batch.into_iter().map(Cow::into_owned));
            Ok::<(), ()>(())
        },
        || rejected += 1,
    );
    assert_eq!(
        (happy, loads, calls.as_slice(), rejected),
        (3, 3, &[3][..], 0)
    );
    assert_eq!(
        seen_order,
        vec![b"A".to_vec(), b"BAD".to_vec(), b"C".to_vec()]
    );

    // Batch failure: reloads and registers individually, logging only rejected faces.
    (loads, calls, rejected) = (0, Vec::new(), 0);
    let mut accepted = Vec::new();
    let mixed = register_font_paths_with(
        &paths,
        |path| {
            loads += 1;
            assets.load(path).ok().flatten()
        },
        |batch| {
            calls.push(batch.len());
            if batch.iter().any(|entry| entry.as_ref() == b"BAD") {
                return Err(());
            }
            accepted.extend(batch.into_iter().map(Cow::into_owned));
            Ok(())
        },
        || rejected += 1,
    );
    assert_eq!(
        (mixed, loads, calls.as_slice(), rejected),
        (2, 6, &[3, 1, 1, 1][..], 1)
    );
    assert_eq!(accepted, vec![b"A".to_vec(), b"C".to_vec()]);

    // Single failing font does not reload or invoke add_fonts a second time.
    (loads, calls, rejected) = (0, Vec::new(), 0);
    let single_err = register_font_paths_with(
        &paths[1..2],
        |path| {
            loads += 1;
            assets.load(path).ok().flatten()
        },
        |batch| {
            calls.push(batch.len());
            Err(())
        },
        || rejected += 1,
    );
    assert_eq!(
        (single_err, loads, calls.as_slice(), rejected),
        (0, 1, &[1][..], 1)
    );

    // Vanishing asset on fallback reload counts as rejected; all-missing skips add_fonts.
    (loads, rejected) = (0, 0);
    let vanish = register_font_paths_with(
        &paths[..2],
        |path| {
            loads += 1;
            if loads <= 2 {
                assets.load(path).ok().flatten()
            } else {
                None
            }
        },
        |_| Err(()),
        || rejected += 1,
    );
    assert_eq!((vanish, rejected), (0, 2));

    let missing = register_font_paths_with(
        &["fonts/missing.ttf".into()],
        |_| None,
        |_| -> Result<(), ()> { panic!("add_fonts must not run for empty batch") },
        || {},
    );
    assert_eq!(missing, 0);
}

#[test]
fn load_fonts_from_assets_registers_attached_bundled_fonts() {
    use std::sync::Arc;

    crate::install_test_guards();
    let bundled_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../wings-icons/assets/fonts");
    let scanned = scan_font_assets(&bundled_dir);
    let (assets, paths) = attach_fonts_into_assets(WingsAssets::new(), scanned);
    let app = gpui::TestApp::with_text_system_and_assets(
        Arc::new(gpui::NoopTextSystem),
        Arc::new(assets),
    );
    let loaded = app.read(|cx| load_fonts_from_assets(cx, &paths));
    assert_eq!(loaded, BUNDLED_FONT_FILES.len());
}
