//! The price of a model in its picker row (`ModelPrice` in `model-catalog-menu.tsx`).

use gpui::{Div, Styled, div, prelude::FluentBuilder};
use gpui::{InteractiveElement, ParentElement, Stateful};
use wings_i18n::generated::strings;
use wings_protocol::core::CatalogProvider;
use wings_protocol::core::picker_usage::is_usage_window_plan;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use super::model_picker_chips::ModelFamily;
use crate::model::ModelRowPrice;
use crate::status_stack::teammate_waits::build_dynamic_tooltip;

const UNKNOWN: &str = "\u{2014}";

/// The price to show for `fam`. `None` without any rate, and for a free model of a window plan,
/// which its own tag already calls free.
pub fn row_price(p: &CatalogProvider, fam: &ModelFamily) -> Option<ModelRowPrice> {
    let fast = || fam.fast_id.as_ref().and_then(|id| p.pricing.get(id));
    let price = p.pricing.get(&fam.id).or_else(fast)?;
    if price.free && is_usage_window_plan(p) {
        return None;
    }
    let shown = price.free || !price.input.is_empty() || !price.output.is_empty();
    shown.then(|| ModelRowPrice {
        free: price.free,
        input: price.input.clone(),
        output: price.output.clone(),
        cache: price.cache.clone(),
        discount_percent: price.discount_percent,
    })
}

fn or_unknown(rate: &str) -> &str {
    if rate.is_empty() { UNKNOWN } else { rate }
}

/// The texts of the row: rates, cached rate, discount.
fn texts(price: &ModelRowPrice) -> [Option<String>; 3] {
    if price.free {
        return [Some(strings::SHELL_MODEL_MENU_FREE.to_owned()), None, None];
    }
    let (input, output) = (or_unknown(&price.input), or_unknown(&price.output));
    [
        Some(format!("{input}/{output}")),
        (!price.cache.is_empty()).then(|| format!("\u{b7}{}", price.cache)),
        price
            .discount_percent
            .map(|percent| format!("\u{2212}{percent}%")),
    ]
}

/// What hovering the price explains.
fn hint(price: &ModelRowPrice) -> String {
    let (input, output) = (or_unknown(&price.input), or_unknown(&price.output));
    let title = strings::MODEL_PICKER_PRICE_TITLE;
    let cached = if price.cache.is_empty() {
        String::new()
    } else {
        let label = strings::SHELL_MODEL_MENU_CACHE_READ;
        format!(" \u{b7} {label} {}", price.cache)
    };
    format!("{title}: {input} / {output}{cached}")
}

pub(crate) fn build_price(idx: usize, price: &ModelRowPrice, theme: &Theme) -> Stateful<Div> {
    let [rates, cache, discount] = texts(price);
    let green = theme.status_success();
    let (tip, tip_theme) = (hint(price), *theme);
    div()
        .id(("composer-model-price", idx))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .pl(px(8.0))
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .whitespace_nowrap()
        .text_color(if price.free {
            green
        } else {
            theme.text_tertiary()
        })
        .children(rates)
        .children(cache.map(|text| div().text_color(theme.text_quaternary()).child(text)))
        .children(discount.map(|text| {
            div()
                .rounded(px(4.0))
                .bg(green.opacity(0.1))
                .px(px(4.0))
                .py(px(1.0))
                .font_weight(Theme::weight_medium())
                .text_color(green)
                .child(text)
        }))
        .when(!price.free, |el| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                build_dynamic_tooltip(tip.clone().into(), tip_theme, cx)
            })
        })
}

#[cfg(test)]
mod tests {
    use wings_protocol::core::ModelPricing;
    use wings_protocol::core::picker_usage::PlanUsage;

    use super::*;

    fn provider(input: &str, output: &str, free: bool) -> CatalogProvider {
        let mut p = CatalogProvider::default();
        let price = ModelPricing {
            input: input.into(),
            output: output.into(),
            cache: "$0.30".into(),
            free,
            discount_percent: Some(20),
        };
        p.pricing.insert("m".into(), price);
        p
    }

    fn family(id: &str, fast: Option<&str>) -> ModelFamily {
        ModelFamily {
            id: id.into(),
            fast_id: fast.map(str::to_owned),
            context_id: None,
        }
    }

    #[test]
    fn price_texts_match_desktop() {
        let read = |p: &CatalogProvider, fam: &ModelFamily| row_price(p, fam).map(|r| texts(&r));
        let some = |t: &str| Some(t.to_owned());
        let paid = provider("$3.00", "$15.00", false);
        let want = [
            some("$3.00/$15.00"),
            some("\u{b7}$0.30"),
            some("\u{2212}20%"),
        ];
        assert_eq!(read(&paid, &family("m", None)), Some(want.clone()));
        assert_eq!(read(&paid, &family("other", Some("m"))), Some(want));
        assert_eq!(read(&paid, &family("other", None)), None);
        let half = read(&provider("", "$15.00", false), &family("m", None));
        assert_eq!(half.expect("one rate")[0], some("\u{2014}/$15.00"));
        assert_eq!(read(&provider("", "", false), &family("m", None)), None);
        let free = provider("", "", true);
        let want = [some(strings::SHELL_MODEL_MENU_FREE), None, None];
        assert_eq!(read(&free, &family("m", None)), Some(want));
        // The tag of a window plan already says free.
        let plan = CatalogProvider {
            plan_usage: Some(PlanUsage {
                kind: "usage_window".into(),
                ..Default::default()
            }),
            ..free
        };
        assert_eq!(read(&plan, &family("m", None)), None);
    }

    #[test]
    fn hovering_names_each_rate() {
        let row = row_price(&provider("$3", "$15", false), &family("m", None)).expect("price");
        let text = hint(&row);
        for part in ["$3 / $15", strings::SHELL_MODEL_MENU_CACHE_READ, "$0.30"] {
            assert!(text.contains(part), "{text}");
        }
    }
}
