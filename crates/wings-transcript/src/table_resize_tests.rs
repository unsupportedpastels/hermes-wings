use std::cell::RefCell;
use std::rc::Rc;

use gpui::{IntoElement, Styled, WindowId, div, px};
use wings_tokens::generated::radius;
use wings_ui::Theme;

use super::{
    DragOverride, DragOwner, DragSizedDiv, MAX_AGE_MS, MAX_ENTRIES, MIN_COLUMN_PX, TableWidthStore,
    active_drag_paint_epoch, cancel_any_drag, cancel_drag_for_table, cancel_drag_in_window,
    clear_widths, commit_widths, drag_column_widths, finish_active_drag, has_active_drag_in_window,
    is_active_drag_owner, live_drag_for, load_table_widths_json, markdown_table_key, now_ms,
    read_stored_widths, refresh_drag_for_paint, render_resizable_table, seed_widths_from_measured,
    serialize_table_widths, set_table_widths_saver, start_drag, update_drag,
};
use crate::markdown::Inline;
use crate::markdown_render::markdown_table::TableRenderCtx;
use crate::model::{ActionHandler, TranscriptState};

#[test]
fn table_key_matches_desktop_utf16_hash_vectors() {
    assert_eq!(markdown_table_key(&["Name", "Value"]), "1mbvh62");
    assert_eq!(markdown_table_key(&["A", "B", "C"]), "13py6l2");
    assert_eq!(markdown_table_key(&["", ""]), "113m");
    assert_eq!(markdown_table_key(&["α", "🚀"]), "o6mbqa");
}

#[test]
fn drag_math_preserves_pair_sum_and_clamps_to_min_column_px() {
    let start = [30.0, 50.0, 20.0];
    let moved = drag_column_widths(&start, 0, 100.0, 500.0).expect("valid drag");
    assert!((moved[0] - 50.0).abs() < 1e-4);
    assert!((moved[1] - 30.0).abs() < 1e-4);
    assert_eq!(moved[2], 20.0);
    assert!((moved.iter().sum::<f32>() - 100.0).abs() < 1e-4);

    // Clamp to MIN_COLUMN_PX (48 / 480 = 10%) on both sides of seam.
    let left_clamp = drag_column_widths(&[25.0, 75.0], 0, -400.0, 480.0).expect("clamp left");
    assert!((left_clamp[0] - 10.0).abs() < 1e-4);
    assert!((left_clamp[1] - 90.0).abs() < 1e-4);
    let right_clamp = drag_column_widths(&[25.0, 75.0], 0, 400.0, 480.0).expect("clamp right");
    assert!((right_clamp[0] - 90.0).abs() < 1e-4);
    assert!((right_clamp[1] - 10.0).abs() < 1e-4);

    // Narrow pair (< 2 * MIN_COLUMN_PX) splits evenly at pair / 2.
    let narrow = drag_column_widths(&[5.0, 5.0, 90.0], 0, 200.0, 480.0).expect("narrow");
    assert!((narrow[0] - 5.0).abs() < 1e-4 && (narrow[1] - 5.0).abs() < 1e-4);

    // Invalid inputs return None.
    assert!(drag_column_widths(&[100.0], 0, 10.0, 400.0).is_none());
    assert!(drag_column_widths(&start, 2, 10.0, 400.0).is_none());
    assert!(drag_column_widths(&start, 0, 0.0, 400.0).is_none());
    assert!(drag_column_widths(&start, 0, f32::NAN, 400.0).is_none());
    assert!(drag_column_widths(&start, 0, 10.0, 0.0).is_none());
    assert!(drag_column_widths(&start, 0, 10.0, f32::INFINITY).is_none());

    // Seed from measured pixel widths.
    let (pcts, total) = seed_widths_from_measured(&[120.0, 280.0], 2).expect("seed");
    assert_eq!(total, 400.0);
    assert!((pcts[0] - 30.0).abs() < 1e-4 && (pcts[1] - 70.0).abs() < 1e-4);
    assert!(seed_widths_from_measured(&[120.0], 2).is_none());
    assert!(seed_widths_from_measured(&[0.0, 200.0], 2).is_none());
    assert!(seed_widths_from_measured(&[f32::NAN, 200.0], 2).is_none());
}

#[test]
fn store_expires_evicts_lru_and_round_trips_desktop_json() {
    let base = 1_700_000_000_000u64;
    let mut store = TableWidthStore::default();
    assert!(!store.write("".into(), vec![50.0, 50.0], base));
    assert!(!store.write("BadKey".into(), vec![50.0, 50.0], base));
    assert!(!store.write("ok".into(), vec![100.0], base));
    assert!(!store.write("ok".into(), vec![-1.0, 101.0], base));
    assert!(!store.write("ok".into(), vec![f32::NAN, 50.0], base));

    assert!(store.write("k1".into(), vec![40.0, 60.0], base));
    assert_eq!(store.read("k1", 2, base + 1000), Some(vec![40.0, 60.0]));
    assert_eq!(store.read("k1", 3, base + 1000), None);
    assert_eq!(store.read("k1", 2, base + MAX_AGE_MS), None);

    // LRU eviction past MAX_ENTRIES.
    let mut big = TableWidthStore::default();
    for i in 0..(MAX_ENTRIES + 5) {
        let key = format!("k{i}");
        assert!(big.write(key, vec![35.0, 65.0], base + i as u64));
    }
    assert_eq!(big.entries.len(), MAX_ENTRIES);
    assert!(big.read("k0", 2, base + 100).is_none());
    assert!(big.read("k4", 2, base + 100).is_none());
    assert!(big.read("k5", 2, base + 100).is_some());

    // JSON round-trip (including Desktop `{"e":...,"v":1}` and reversed `{"v":1,"e":...}`).
    let json = store.to_json().expect("json");
    let mut reloaded = TableWidthStore::default();
    assert!(reloaded.load_json(&json, base + 500));
    assert_eq!(reloaded.read("k1", 2, base + 500), Some(vec![40.0, 60.0]));

    let desktop_json = format!(
        r#"{{"v":1,"e":{{"1mbvh62":{{"w":[25,75],"t":{base}}},"stale":{{"w":[50,50],"t":1}}}}}}"#
    );
    assert!(reloaded.load_json(&desktop_json, base + 500));
    assert_eq!(
        reloaded.read("1mbvh62", 2, base + 500),
        Some(vec![25.0, 75.0])
    );
    assert_eq!(reloaded.read("stale", 2, base + 500), None);

    // Reject wrong version and malformed JSON.
    assert!(!reloaded.load_json(r#"{"v":2,"e":{}}"#, base));
    assert!(!reloaded.load_json(r#"{"v":1,"e":{"a":{"w":[50]}}}"#, base));
    assert!(!reloaded.load_json("not json", base));
}

#[test]
fn saver_callback_and_render_resizable_table_work_in_both_themes() {
    let saved: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&saved);
    set_table_widths_saver(Some(Rc::new(move |payload| {
        sink.borrow_mut().push(payload);
    })));
    let key = markdown_table_key(&["Name", "Value"]);
    commit_widths(&key, vec![30.0, 70.0]);
    let snap = serialize_table_widths().expect("serialized");
    assert!(snap.contains(&key));
    assert!(clear_widths(&key));
    assert!(!clear_widths(&key));
    set_table_widths_saver(None);
    assert_eq!(saved.borrow().len(), 2);
    assert!(saved.borrow()[0].is_some());

    let fresh = format!(
        r#"{{"e":{{"{key}":{{"w":[45,55],"t":{}}}}},"v":1}}"#,
        now_ms()
    );
    assert!(load_table_widths_json(&fresh));

    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let headers = vec![
        vec![Inline::Text("Name".into())],
        vec![Inline::Text("Value".into())],
    ];
    let rows = vec![vec![vec![Inline::Text("only-one".into())]]];
    for theme in [Theme::dark(), Theme::light()] {
        let ctx = TableRenderCtx::new(&state, &theme, &handler, None);
        let mut tbl = render_resizable_table("t-res", &headers, &rows, ctx);
        assert_eq!(
            tbl.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_SURFACE).into())
        );
        let single = render_resizable_table("t-one", &headers[..1], &rows, ctx);
        let _ = (tbl.into_any_element(), single.into_any_element());
    }
    const { assert!(MIN_COLUMN_PX == 48.0) };
    clear_widths(&key);
}

#[test]
fn drag_is_scoped_to_window_key_cols_and_cancels_when_stale() {
    let _ = cancel_any_drag();
    set_table_widths_saver(None);
    let key = markdown_table_key(&["ColA", "ColB"]);
    let key2 = markdown_table_key(&["OtherA", "OtherB"]);
    clear_widths(&key);
    clear_widths(&key2);
    let (w1, w2) = (WindowId::from(1u64), WindowId::from(2u64));
    let o1 = DragOwner::new(w1, "msg-0-b0", &key, 2);
    let o2 = DragOwner::new(w2, "msg-0-b0", &key, 2);

    // Other window with identical table_id/key/cols cannot read, hijack, cancel, or finish.
    let lease1 = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    let epoch0 = active_drag_paint_epoch().expect("epoch");
    assert!(is_active_drag_owner(&o1));
    assert!(!is_active_drag_owner(&o2));
    assert!(!has_active_drag_in_window(w2));
    assert!(!update_drag(&o2, 200.0));
    assert!(!finish_active_drag(&o2));
    assert!(!cancel_drag_for_table(w2, "msg-0-b0"));
    assert_eq!(refresh_drag_for_paint(&o2, true).0, None);
    assert!(is_active_drag_owner(&o1));

    // Window-scoped layout override applies only to the owning window.
    assert!(update_drag(&o1, 150.0));
    let live = live_drag_for("msg-0-b0", &key, 2).expect("live");
    let mut cell = DragSizedDiv::from_live(
        div().flex_grow(1.0),
        &live,
        DragOverride::Track {
            basis: 0.0,
            grow: 60.0,
            min_w: MIN_COLUMN_PX,
        },
    );
    cell.apply_for_window(w2);
    assert_eq!(cell.el.style().flex_grow, Some(1.0));
    cell.apply_for_window(w1);
    assert_eq!(cell.el.style().flex_grow, Some(60.0));

    // Repaint advances monotonic epoch and transfers lease; dropping last lease cancels (unmount).
    let (col, lease1_next) = refresh_drag_for_paint(&o1, true);
    assert_eq!(col, Some(0));
    let lease1_next = lease1_next.expect("renewed lease");
    assert!(active_drag_paint_epoch().expect("epoch") > epoch0);
    drop(lease1);
    assert!(is_active_drag_owner(&o1));
    drop(lease1_next);
    assert!(!is_active_drag_owner(&o1));
    assert!(live_drag_for("msg-0-b0", &key, 2).is_none());

    // Changed column count, changed key, or empty hitboxes cancel without persisting.
    let _l_cols = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert!(update_drag(&o1, 150.0));
    assert_eq!(
        refresh_drag_for_paint(&DragOwner::new(w1, "msg-0-b0", &key, 3), true).0,
        None
    );
    assert!(!has_active_drag_in_window(w1));

    let _l_key = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert!(update_drag(&o1, 150.0));
    assert_eq!(
        refresh_drag_for_paint(&DragOwner::new(w1, "msg-0-b0", &key2, 2), true).0,
        None
    );
    assert!(!has_active_drag_in_window(w1));

    let _l_empty = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert_eq!(refresh_drag_for_paint(&o1, false).0, None);
    assert!(!has_active_drag_in_window(w1));

    // Shrinking to 1 column or no-button pointer move cancels the drag in that window.
    let _l_one = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert!(cancel_drag_for_table(w1, "msg-0-b0"));
    assert!(!has_active_drag_in_window(w1));

    let _l_idle = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert!(cancel_drag_in_window(w1));
    assert!(!has_active_drag_in_window(w1));

    // Starting a drag on another table replaces the old drag; dropping the old lease keeps the new.
    let l_old = start_drag(o1.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert!(update_drag(&o1, 150.0));
    let other = DragOwner::new(w1, "msg-1-b0", &key2, 2);
    let _l_new = start_drag(other.clone(), 0, 200.0, 500.0, vec![40.0, 60.0]);
    drop(l_old);
    assert!(is_active_drag_owner(&other));
    assert!(cancel_any_drag());

    assert!(read_stored_widths(&key, 2).is_none());
    assert!(read_stored_widths(&key2, 2).is_none());
}

#[test]
fn returning_drag_to_zero_restores_initial_widths_without_persisting() {
    let _ = cancel_any_drag();
    let saves: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
    let sink = Rc::clone(&saves);
    set_table_widths_saver(Some(Rc::new(move |_| *sink.borrow_mut() += 1)));
    let key = markdown_table_key(&["ReturnA", "ReturnB"]);
    clear_widths(&key);
    let owner = DragOwner::new(WindowId::from(7u64), "t-ret", &key, 2);

    // Move away, return to delta_px == 0.0, release: restores initial widths and does not persist.
    let _lease = start_drag(owner.clone(), 0, 100.0, 500.0, vec![50.0, 50.0]);
    assert!(update_drag(&owner, 150.0));
    let moved = live_drag_for("t-ret", &key, 2).expect("moved");
    assert!((moved.pcts[0] - 60.0).abs() < 1e-4 && (moved.pcts[1] - 40.0).abs() < 1e-4);
    assert!(update_drag(&owner, 100.0));
    let restored = live_drag_for("t-ret", &key, 2).expect("restored");
    assert_eq!(restored.pcts, vec![50.0, 50.0]);
    assert!(!update_drag(&owner, 100.0));
    assert!(finish_active_drag(&owner));
    assert!(read_stored_widths(&key, 2).is_none());
    assert_eq!(*saves.borrow(), 0);

    // Returning to zero with previously stored widths preserves them without triggering a save.
    commit_widths(&key, vec![35.0, 65.0]);
    assert_eq!(*saves.borrow(), 1);
    let _lease2 = start_drag(owner.clone(), 0, 200.0, 500.0, vec![35.0, 65.0]);
    assert!(update_drag(&owner, 250.0));
    assert!(update_drag(&owner, 200.0));
    assert!(finish_active_drag(&owner));
    assert_eq!(read_stored_widths(&key, 2), Some(vec![35.0, 65.0]));
    assert_eq!(*saves.borrow(), 1);

    set_table_widths_saver(None);
    clear_widths(&key);
}
