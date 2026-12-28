//! The panel of the `system-resources` chip (`system-resources-statusbar.tsx:145-190`).

use gpui::{Div, InteractiveElement, ParentElement, Styled, div, relative};
use wings_i18n::generated::strings as s;
use wings_protocol::core::status::local_hardware::LocalHardware;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::scale::px;

/// `w-64`.
pub(crate) const RESOURCES_WIDTH: f32 = 256.0;
const PAD: f32 = 12.0;
const METER_HEIGHT: f32 = 6.0;

#[derive(Debug, PartialEq)]
struct Meter {
    label: &'static str,
    /// `None` draws no bar.
    percent: Option<f32>,
    value: String,
}

fn gigabytes(bytes: Option<u64>) -> String {
    let gb = |bytes: u64| bytes as f64 / f64::from(1u32 << 30);
    bytes
        .filter(|bytes| *bytes > 0)
        .map_or_else(|| "—".to_owned(), |bytes| format!("{:.1} GB", gb(bytes)))
}

fn share(used: Option<u64>, total: u64) -> Option<f32> {
    let used = used.filter(|_| total > 0)?;
    let percent = u128::from(used) * 100 / u128::from(total);
    u16::try_from(percent).ok().map(<f32 as From<u16>>::from)
}

fn meters(hw: &LocalHardware) -> Vec<Meter> {
    let pair = |used, total| format!("{} / {}", gigabytes(used), gigabytes(Some(total)));
    let mut out = Vec::new();
    if gpu_name(hw).is_some() {
        let load = hw.gpu_util_percent.filter(|p| p.is_finite());
        let load = load.map(|p| p.clamp(0.0, 100.0).round());
        out.push(Meter {
            label: s::SHELL_STATUSBAR_SYSTEM_RESOURCES_GPU_UTILIZATION,
            percent: load.map(|p| p as f32),
            value: format!("{}%", load.unwrap_or(0.0)),
        });
        out.push(Meter {
            label: s::SHELL_STATUSBAR_SYSTEM_RESOURCES_GPU_MEMORY,
            percent: share(hw.vram_used_bytes, hw.vram_total_bytes),
            value: pair(hw.vram_used_bytes, hw.vram_total_bytes),
        });
    }
    let used = Some(hw.ram_total_bytes.saturating_sub(hw.ram_available_bytes));
    out.push(Meter {
        label: s::SHELL_STATUSBAR_SYSTEM_RESOURCES_RAM,
        percent: share(used, hw.ram_total_bytes),
        value: pair(used, hw.ram_total_bytes),
    });
    out
}

fn gpu_name(hw: &LocalHardware) -> Option<&str> {
    hw.gpu_name.as_deref().filter(|name| !name.is_empty())
}

fn render_meter(meter: Meter, theme: &Theme) -> Div {
    let line = div()
        .flex()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(theme.text_tertiary())
                .child(meter.label),
        )
        .child(div().flex_none().child(meter.value));
    let bar = meter.percent.map(|percent| {
        let filled = div()
            .h_full()
            .rounded_full()
            .w(relative(percent.clamp(1.0, 100.0) / 100.0))
            .bg(theme.primary());
        div()
            .h(px(METER_HEIGHT))
            .w_full()
            .rounded_full()
            .overflow_hidden()
            .bg(theme.control_hover())
            .child(filled)
    });
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(line)
        .children(bar)
}

/// Fills the panel with what the machine reported last.
pub(crate) fn render_resources(hw: &LocalHardware, theme: &Theme) -> Div {
    let quiet = |text: String| {
        div()
            .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
            .text_color(theme.text_tertiary())
            .child(text)
    };
    let head = div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_none()
                .font_weight(Theme::weight_medium())
                .child(s::SHELL_STATUSBAR_SYSTEM_RESOURCES_TITLE),
        )
        .children(gpu_name(hw).map(|name| quiet(name.to_owned()).min_w_0().truncate()));
    let note = hw
        .uma
        .then(|| quiet(s::SHELL_STATUSBAR_SYSTEM_RESOURCES_UNIFIED_NOTE.to_owned()));
    div()
        .debug_selector(|| "system-resources-panel".to_owned())
        .flex()
        .flex_col()
        .gap(px(PAD))
        .p(px(PAD))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(theme.text_primary())
        .child(head)
        .children(meters(hw).into_iter().map(|m| render_meter(m, theme)))
        .children(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn meters_show_what_the_machine_has() {
        let mut hw = LocalHardware {
            uma: false,
            vram_total_bytes: 32 * GB,
            vram_usable_bytes: 0,
            ram_total_bytes: 64 * GB,
            ram_available_bytes: 48 * GB,
            vram_label: String::new(),
            gpu_name: Some("Synthetic GPU".into()),
            gpu_util_percent: Some(33.6),
            vram_used_bytes: Some(8 * GB),
        };
        let shown: Vec<_> = meters(&hw)
            .into_iter()
            .map(|m| (m.percent, m.value))
            .collect();
        assert_eq!(
            shown,
            [
                (Some(34.0), "34%".to_owned()),
                (Some(25.0), "8.0 GB / 32.0 GB".to_owned()),
                (Some(25.0), "16.0 GB / 64.0 GB".to_owned()),
            ]
        );
        // Without a graphics card only memory is left, and unknown numbers draw no bar.
        hw.gpu_name = None;
        assert_eq!(meters(&hw).len(), 1);
        assert_eq!((gigabytes(None), share(None, GB)), ("—".to_owned(), None));
    }
}
