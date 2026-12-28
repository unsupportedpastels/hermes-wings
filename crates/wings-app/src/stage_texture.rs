//! The faint picture behind a chat, off until switched on in Settings, Appearance.
//!
//! Follows `apps/desktop/src/components/Backdrop.tsx`. The picture is part of the web app beside
//! the program, so it is read from there, and only while the setting is on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Global, InteractiveElement, IntoElement, ObjectFit, ParentElement, Styled,
    StyledImage, Window, div, img,
};

use crate::prefs::SharedUiPrefs;

const PREF_KEY: &str = "hermes.desktop.backdrop.v1";
const PICTURE: &str = "ds-assets/filler-bg0.jpg";
/// Desktop blends the difference to an inverted picture; that comes to the picture itself.
const STRENGTH: f32 = 0.025;
/// `h-[160dvh]`.
const HEIGHTS: f32 = 1.6;

struct StageTexture {
    on: bool,
    picture: Option<Arc<Path>>,
}

impl Global for StageTexture {}

fn is_on(value: Option<&String>) -> bool {
    value.is_some_and(|v| v == "true")
}

/// Reads the saved setting for the first window.
pub(crate) fn init(shared: &SharedUiPrefs, webapp: Option<PathBuf>, cx: &mut App) {
    cx.set_global(StageTexture {
        on: is_on(shared.get(PREF_KEY)),
        picture: webapp.map(|dir| dir.join(PICTURE).into()),
    });
}

/// Follows a change made in Settings, in every window.
pub(crate) fn apply_prefs(updates: &BTreeMap<String, Option<String>>, cx: &mut App) {
    let Some(value) = updates.get(PREF_KEY) else {
        return;
    };
    let on = is_on(value.as_ref());
    if cx.has_global::<StageTexture>() && cx.global::<StageTexture>().on != on {
        cx.global_mut::<StageTexture>().on = on;
        cx.refresh_windows();
    }
}

/// Lays the picture over `stage`, too faint to touch what is read.
pub(crate) fn over(stage: AnyElement, window: &Window, cx: &App) -> AnyElement {
    let texture = cx.try_global::<StageTexture>().filter(|t| t.on);
    let Some(picture) = texture.and_then(|t| t.picture.clone()) else {
        return stage;
    };
    let view = window.viewport_size();
    // The picture is square and covers the larger side from the top left.
    let side = (design(view.height) * HEIGHTS).max(design(view.width));
    let picture = img(picture)
        .size(px(side))
        .flex_none()
        .object_fit(ObjectFit::Cover);
    let layer = div()
        .debug_selector(|| "stage-texture".to_owned())
        .absolute()
        .inset_0()
        .overflow_hidden()
        .opacity(STRENGTH)
        .child(picture);
    div()
        .relative()
        .size_full()
        .child(stage)
        .child(layer)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext, VisualTestContext};

    use super::*;

    struct Stage;
    impl Render for Stage {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            over(div().size_full().into_any_element(), window, cx)
        }
    }

    #[gpui::test]
    fn the_picture_follows_the_saved_setting_and_a_live_change(cx: &mut TestAppContext) {
        crate::install_test_guards();
        let shown = |vcx: &mut VisualTestContext| {
            vcx.run_until_parked();
            vcx.debug_bounds("stage-texture").is_some()
        };
        let set = |vcx: &mut VisualTestContext, value: Option<&str>| {
            let change = [(PREF_KEY.to_owned(), value.map(str::to_owned))].into();
            vcx.update(|_, cx| apply_prefs(&change, cx));
        };
        let saved = SharedUiPrefs::from([(PREF_KEY.to_owned(), "true".to_owned())]);
        cx.update(|cx| init(&saved, Some(PathBuf::from("/nowhere")), cx));
        let (_, vcx) = cx.add_window_view(|_, _| Stage);
        assert!(shown(vcx), "on at start");
        set(vcx, Some("false"));
        assert!(!shown(vcx), "off at once");
        set(vcx, Some("true"));
        assert!(shown(vcx), "on again");
        set(vcx, None);
        assert!(!shown(vcx), "off when the choice is removed");
        vcx.update(|_, cx| init(&SharedUiPrefs::new(), None, cx));
        assert!(!shown(vcx));
    }
}
