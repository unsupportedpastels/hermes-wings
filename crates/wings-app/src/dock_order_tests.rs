use super::super::{MODE_KEY, attach_with};
use super::*;
use crate::{RuntimeOptions, install_test_guards, register_globals};
use gpui::{TestAppContext, VisualTestContext as View, WindowHandle, px, size};
use serde_json::json;
use std::path::Path;

fn open(cx: &mut TestAppContext, path: &Path) -> (WindowHandle<Ws>, View) {
    let prefs = prefs::load_shared_ui_prefs_from(path);
    let win = cx.open_window(size(px(1600.), px(900.)), |w, cx| {
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        let mut ws = Ws::new_for_options(options, w, cx);
        attach_with(&mut ws, &prefs, cx);
        w.focus(&ws.focus, cx);
        ws
    });
    (win, View::from_window(win.into(), cx))
}

fn order(v: &mut View) -> bool {
    let side = v.debug_bounds("portal-sidebar-slot").unwrap();
    let chat = v.debug_bounds("portal-center-slot").unwrap();
    assert!(side.right() == chat.left() || chat.right() == side.left());
    side.left() > chat.left()
}

fn flip(v: &mut View) {
    v.simulate_keystrokes("secondary-\\");
    v.run_until_parked();
}

#[gpui::test]
fn peers_keep_their_own_order_and_a_new_window_restores_each_mode(cx: &mut TestAppContext) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-dock-{}", std::process::id()));
    let path = dir.join(prefs::PREFS_FILE_NAME);
    std::fs::create_dir(&dir).unwrap();
    let [advanced, simple] = ORDERS;
    let seed = json!({(advanced):"true", "hidden_status_items":["model"],"sidebar_width":364.,"overview_width":408.});
    std::fs::write(&path, seed.to_string()).unwrap();
    let reload =
        |cx: &mut TestAppContext| cx.update(|cx| cx.set_global(Defaults::load(Some(path.clone()))));
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
    });
    reload(cx);
    let (a, mut av) = open(cx, &path);
    let (b, mut bv) = open(cx, &path);
    let mut stale = b.read_with(&bv, |ws, _| ws.ui_prefs_snapshot()).unwrap();
    assert!(!order(&mut av) && !order(&mut bv));
    prefs::flush_pending_saves();
    let writes = prefs::writer::test_write_count;
    let before = writes();
    flip(&mut av);
    assert!(order(&mut av) && !order(&mut bv));
    // Even before the delayed save, opening a new window sees the latest order.
    let (c, mut cv) = open(cx, &path);
    assert!(order(&mut cv));
    prefs::flush_pending_saves();
    let read = || prefs::read_prefs_object_disk(&path).unwrap();
    let mut changed = seed.as_object().unwrap().clone();
    changed.insert(advanced.into(), Value::Bool(true));
    assert_eq!(read(), changed);
    assert_eq!(writes() - before, 1);
    for _ in 0..5 {
        let _ = bv.refresh();
        bv.run_until_parked();
    }
    prefs::flush_pending_saves();
    assert_eq!(writes() - before, 1, "repaints should not write");
    stale.skin = "mono".into();
    prefs::save_to(&path, &stale).unwrap();
    assert_eq!(read()["skin"], "mono");
    assert_eq!(read()[advanced], true);
    let mode = |v: &mut View, raw: Value| {
        a.update(v, |ws, w, cx| {
            let write = [json!({"values":{(MODE_KEY):raw}})];
            ws.apply_guest_ui_preferences_at(&write, w, cx, Some(&path));
        })
        .unwrap();
        v.run_until_parked();
    };
    mode(&mut av, json!("simple"));
    assert!(!order(&mut av) && !order(&mut bv) && !order(&mut cv));
    flip(&mut bv);
    assert!(!order(&mut av) && order(&mut bv) && !order(&mut cv));
    mode(&mut av, Value::Null);
    assert!(order(&mut av) && order(&mut bv) && order(&mut cv));
    flip(&mut av);
    assert!(!order(&mut av) && order(&mut bv));
    prefs::flush_pending_saves();
    assert_eq!(
        (read()[advanced].as_bool(), read()[simple].as_bool()),
        (Some(false), Some(true))
    );
    mode(&mut av, json!("simple"));
    prefs::flush_pending_saves();
    for win in [a, b, c] {
        win.update(cx, |_, w, _| w.remove_window()).unwrap();
    }
    cx.run_until_parked();
    reload(cx);
    let (_, mut fresh) = open(cx, &path);
    assert!(order(&mut fresh), "first paint, Simple");
    prefs::flush_pending_saves();
    std::fs::remove_dir_all(dir).unwrap();
}
