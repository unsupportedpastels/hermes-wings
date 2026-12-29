//! Text with line breaks must not make a one-line row taller.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div,
};
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use crate::model::NeedsYouItem;
use crate::needs_you::render_needs_you_label;

const ONE: &str = "Read the notes";
const BROKEN: &str = "\nRead the notes\r\n\tand write\nthe answer\n";

type Build = Rc<dyn Fn(&str) -> AnyElement>;

struct Stage(Build, &'static str);

impl Render for Stage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let row = div().w(px(300.0)).debug_selector(|| "stage".to_owned());
        div().size_full().child(row.child((self.0)(self.1)))
    }
}

fn height(cx: &mut TestAppContext, build: &Build, text: &'static str, of: &'static str) -> f32 {
    let build = build.clone();
    let window = cx.add_window(|_, _| Stage(build, text));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    design(vcx.debug_bounds(of).expect(of).size.height)
}

#[gpui::test]
fn line_breaks_do_not_make_a_row_taller(cx: &mut TestAppContext) {
    let theme = Theme::dark();
    let rows: Vec<(&str, Build)> = vec![(
        "question",
        Rc::new(move |t: &str| {
            let item = NeedsYouItem {
                title: t.to_owned(),
                ..NeedsYouItem::default()
            };
            render_needs_you_label(&item, &theme).into_any_element()
        }),
    )];
    let mut taller = Vec::new();
    for (name, build) in rows {
        let one = height(cx, &build, ONE, "stage");
        assert!(one > 0.0, "{name}");
        let broken = height(cx, &build, BROKEN, "stage");
        if broken != one {
            taller.push((name, one, broken));
        }
    }
    assert!(taller.is_empty(), "{taller:?}");
}
