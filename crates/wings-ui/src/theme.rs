//! Token-driven Portal theme resolution on top of `wings_tokens::generated`.
//!
//! Every color returned by this module is decoded from generated `0xRRGGBBAA`
//! `ColorPair` entries (plus `ACCENT_COLORS` and `skins::{noir, mono}`) with
//! zero hardcoded color literals.

use crate::scale::px;
use gpui::{App, BoxShadow, FontWeight, Global, Hsla, Pixels, Rgba, WindowAppearance, point};
use wings_tokens::generated::{self, ColorPair, ScalarPair, colors, font_weight};

use crate::theme_seeds::CustomSkin;

#[path = "theme_choice.rs"]
mod choice;
#[path = "theme_variants.rs"]
mod variants;
pub use variants::{PortalAccent, ThemeSkin};

/// Default body and UI font family matching Portal `--portal-font-body`.
pub const FONT_BODY: &str = "Wings Sans";
/// Condensed display font family matching Portal `--portal-font-display`.
pub const FONT_DISPLAY: &str = "Oswald";
/// Monospace font family matching Portal `--portal-font-mono`.
pub const FONT_MONO: &str = "JetBrains Mono";

/// Multiplier converting a CSS `box-shadow` blur radius to GPUI `BoxShadow::blur_radius`.
///
/// Per W3C CSS Backgrounds and Borders Level 3 Section 7.1, CSS `box-shadow` blur radius
/// uses a Gaussian blur with `sigma = blur_radius / 2`. GPUI `0.3.0` scales
/// `BoxShadow::blur_radius` only by `scale_factor` (`gpui-0.3.0/src/window.rs:5380,5429`,
/// dilating drop-shadow bounds by `blur_radius * 3.0` at line 5385) and passes it directly
/// as Gaussian `sigma` (`s = sigma * sqrt(2)`) into `prepare_blurred_rounded_rect` in all
/// three shaders:
/// - wgpu: `gpui_renderer_wgpu-0.3.0/src/shaders.wgsl:1041-1042,1099-1100`
/// - Metal: `gpui_platform_apple-0.3.0/src/shaders.metal:505-506,567-569`
/// - D3D11: `gpui_renderer_d3d11-0.3.0/src/shaders.hlsl:915-916,977`
pub const CSS_BLUR_TO_GPUI_SIGMA: f32 = 0.5;

/// Converts a CSS `box-shadow` blur radius (logical px) into the equivalent GPUI
/// `BoxShadow::blur_radius` Gaussian `sigma`.
pub fn css_shadow_blur(css_blur_px: f32) -> Pixels {
    px(css_blur_px * CSS_BLUR_TO_GPUI_SIGMA)
}

/// Active Portal color scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    /// Returns `true` when this mode is dark.
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    /// Returns `true` when this mode is light.
    pub const fn is_light(self) -> bool {
        matches!(self, Self::Light)
    }

    /// Selects the packed `0xRRGGBBAA` color channel for this mode.
    pub const fn pick(self, pair: ColorPair) -> u32 {
        match self {
            Self::Dark => pair.dark,
            Self::Light => pair.light,
        }
    }

    /// Selects the scalar value for this mode.
    pub const fn pick_scalar(self, pair: ScalarPair) -> f32 {
        match self {
            Self::Dark => pair.dark,
            Self::Light => pair.light,
        }
    }

    /// Resolves a GPUI [`WindowAppearance`] to a Portal [`ThemeMode`].
    pub const fn from_window_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Light,
        }
    }
}

/// Converts a packed `0xRRGGBBAA` integer into a GPUI [`Rgba`] color.
pub fn rgba_from_u32(packed: u32) -> Rgba {
    let [r, g, b, a] = packed.to_be_bytes();
    let scale = f32::from(u8::MAX);
    Rgba {
        r: f32::from(r) / scale,
        g: f32::from(g) / scale,
        b: f32::from(b) / scale,
        a: f32::from(a) / scale,
    }
}

/// Converts a packed `0xRRGGBBAA` integer into a GPUI [`Hsla`] color.
pub fn hsla_from_u32(packed: u32) -> Hsla {
    rgba_from_u32(packed).into()
}

/// Converts a numeric CSS font weight from `wings_tokens::generated::font_weight`
/// into a GPUI [`FontWeight`].
pub const fn font_weight_from_u16(weight: u16) -> FontWeight {
    FontWeight(weight as f32)
}

macro_rules! color_accessors {
    ($($method:ident => ($name:literal, $token:ident)),+ $(,)?) => {
        $(
            #[inline]
            pub fn $method(self) -> Hsla {
                self.token_color($name, colors::$token)
            }
        )+
    };
}

macro_rules! accent_accessors {
    ($($method:ident => ($name:literal, $fallback:ident)),+ $(,)?) => {
        $(
            #[inline]
            pub fn $method(self) -> Hsla {
                self.accent_color($name, colors::$fallback)
            }
        )+
    };
}

/// Resolved Portal theme context combining mode, accent, and skin selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Theme {
    /// The mode that is painted. A theme with a bright background in dark mode paints light.
    pub mode: ThemeMode,
    pub accent: PortalAccent,
    pub skin: ThemeSkin,
    /// The mode that was chosen; it picks the theme's palette.
    chosen: ThemeMode,
    follows_system: bool,
    compact: bool,
    bubble_transparency: u8,
    custom: Option<CustomSkin>,
    pub(crate) backdrop: crate::Backdrop,
}

impl Global for Theme {}

impl Theme {
    /// Creates a theme with explicit mode and accent using the default [`ThemeSkin::Portal`].
    pub const fn new(mode: ThemeMode, accent: PortalAccent) -> Self {
        Self {
            mode,
            accent,
            skin: ThemeSkin::Portal,
            chosen: mode,
            follows_system: false,
            compact: false,
            bubble_transparency: 0,
            custom: None,
            backdrop: crate::Backdrop::NONE,
        }
    }

    /// Creates the default dark Portal theme (Blue accent).
    pub const fn dark() -> Self {
        Self::new(ThemeMode::Dark, PortalAccent::Blue)
    }

    /// Creates the default light Portal theme (Blue accent).
    pub const fn light() -> Self {
        Self::new(ThemeMode::Light, PortalAccent::Blue)
    }

    /// Creates the dark Noir custom-skin theme (Blue accent).
    pub const fn noir_dark() -> Self {
        Self::dark().with_skin(ThemeSkin::Noir)
    }

    /// Creates the light Noir custom-skin theme (Blue accent).
    pub const fn noir_light() -> Self {
        Self::light().with_skin(ThemeSkin::Noir)
    }

    /// Creates the dark Mono custom-skin theme (Blue accent).
    pub const fn mono_dark() -> Self {
        Self::dark().with_skin(ThemeSkin::Mono)
    }

    /// Creates the light Mono custom-skin theme (Blue accent).
    pub const fn mono_light() -> Self {
        Self::light().with_skin(ThemeSkin::Mono)
    }

    /// Returns the active [`ThemeSkin`].
    pub const fn skin(&self) -> ThemeSkin {
        self.skin
    }

    /// Returns a copy of this theme with `accent` selected.
    pub const fn with_accent(self, accent: PortalAccent) -> Self {
        Self { accent, ..self }
    }

    pub const fn is_dark(self) -> bool {
        self.mode.is_dark()
    }

    /// Returns the active global [`Theme`] stored in `cx`, falling back to dark Blue.
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    /// Stores this theme as the active GPUI global.
    pub fn set_global(self, cx: &mut App) {
        cx.set_global(self);
    }

    /// Resolves a generated [`ColorPair`] to [`Hsla`] for the active mode.
    pub fn color(self, pair: ColorPair) -> Hsla {
        hsla_from_u32(self.mode.pick(pair))
    }

    /// Resolves a generated [`ColorPair`] to [`Rgba`] for the active mode.
    pub fn rgba(self, pair: ColorPair) -> Rgba {
        rgba_from_u32(self.mode.pick(pair))
    }

    /// Resolves a CSS color token against the active skin, falling back to `fallback`.
    pub fn token_color(self, token_name: &str, fallback: ColorPair) -> Hsla {
        if let Some(c) = self.custom_token(token_name) {
            return hsla_from_u32(c);
        }
        let pair = self.skin.override_color(token_name).unwrap_or(fallback);
        self.color(pair)
    }

    /// Resolves a CSS color token against the active skin as [`Rgba`], falling back to `fallback`.
    pub fn token_rgba(self, token_name: &str, fallback: ColorPair) -> Rgba {
        if let Some(c) = self.custom_token(token_name) {
            return rgba_from_u32(c);
        }
        let pair = self.skin.override_color(token_name).unwrap_or(fallback);
        self.rgba(pair)
    }

    fn custom_token(self, token_name: &str) -> Option<u32> {
        self.custom_skin()?.token(token_name, self.accent)
    }

    fn accent_pair(self, token_name: &str, fallback: ColorPair) -> ColorPair {
        if let Some(c) = self.custom_token(token_name) {
            return ColorPair { light: c, dark: c };
        }
        let key = token_name.strip_prefix("--").unwrap_or(token_name);
        let prefer_skin = self.accent == PortalAccent::Blue
            || matches!(
                key,
                "portal-sidebar-row-selected" | "portal-sidebar-row-selected-rule"
            );
        if prefer_skin && let Some(pair) = self.skin.override_color(key) {
            return pair;
        }
        match self.accent {
            PortalAccent::Custom(rgb) => variants::custom_accent_pair(rgb, key).unwrap_or(fallback),
            preset => generated::accent_color(key, preset.index()).unwrap_or(fallback),
        }
    }

    /// Resolves an accent-varying CSS token name to [`Hsla`], falling back to `fallback`.
    pub fn accent_color(self, token_name: &str, fallback: ColorPair) -> Hsla {
        self.color(self.accent_pair(token_name, fallback))
    }

    /// Resolves an accent-varying CSS token name to [`Rgba`], falling back to `fallback`.
    pub fn accent_rgba(self, token_name: &str, fallback: ColorPair) -> Rgba {
        self.rgba(self.accent_pair(token_name, fallback))
    }

    /// Resolves a generated [`ScalarPair`] for the active mode.
    pub const fn scalar(self, pair: ScalarPair) -> f32 {
        self.mode.pick_scalar(pair)
    }

    /// Fully transparent color backed by the generated zero-alpha rail fill token.
    pub fn transparent(self) -> Hsla {
        self.color(colors::PORTAL_RAIL_FILL)
    }

    /// Outer window canvas ground: custom skin `canvas` when active, otherwise
    /// `PORTAL_ARTWORK_GROUND_VANILLA` in dark mode and `DT_BACKGROUND` in light mode.
    #[inline]
    pub fn canvas(self) -> Hsla {
        if self.has_custom_skin() {
            return self.token_color("portal-surface-canvas", colors::DT_BACKGROUND);
        }
        if let Some(palette) = self.skin.palette() {
            return self.color(palette.canvas);
        }
        if let Some(artwork) = self.painted_artwork() {
            return self.color(artwork.ground(self.mode));
        }
        if self.is_dark() {
            self.color(colors::PORTAL_ARTWORK_GROUND_VANILLA)
        } else {
            self.color(colors::DT_BACKGROUND)
        }
    }

    pub(crate) fn light_stage_grain(self) -> Hsla {
        // Measured mean RGBA of `portal-noise-light-stage.png` (`[32.06, 34.99, 54.21, 6.95]`,
        // `portal-artwork.css:46`) via `PORTAL_RAW_FLOATING_DARK` `(32, 32, 51)` at `6.95/255`.
        self.color(colors::PORTAL_RAW_FLOATING_DARK)
            .opacity(6.95 / 255.0)
    }

    /// Stage surface fill (`--portal-surface-stage`), with Portal light-mode stage
    /// grain (`portal-noise-light-stage.png`) composited onto the conversation veil.
    /// Dark mode has no stage noise (`portal-artwork.css:41`), and custom skins
    /// (`Noir`, `Mono`) drop Portal grain (`portal-artwork.css:93-96`).
    #[inline]
    pub fn stage(self) -> Hsla {
        let base = self.token_color("portal-surface-stage", colors::PORTAL_SURFACE_STAGE);
        if !self.is_dark() && !self.skin.is_custom_skin() {
            base.blend(self.light_stage_grain())
        } else {
            base
        }
    }

    /// Landing / new-chat stage surface fill (`--portal-surface-stage-veil` over
    /// `canvas()`, plus Portal light-mode stage grain, `portal-artwork.css:332-337`,
    /// `tokens/color.css:502`). Portal dark mode keeps [`Self::stage`].
    #[inline]
    pub fn stage_landing(self) -> Hsla {
        if self.skin.is_custom_skin() {
            self.canvas().blend(self.stage_veil())
        } else if !self.is_dark() {
            self.canvas()
                .blend(self.stage_veil())
                .blend(self.light_stage_grain())
        } else {
            self.stage()
        }
    }

    /// Overview panel fill, matching the resolved stage surface.
    #[inline]
    pub fn overview_background(self) -> Hsla {
        self.stage()
    }

    /// Neutral badge fill (`--portal-badge-neutral-fill`).
    ///
    /// Custom skins (`Noir`, `Mono`) omit this token from `OVERRIDES`, so they
    /// route to the skin palette's achromatic `surface_chrome_hover` ink step
    /// (lifting on dark surfaces and shading on light surfaces per
    /// `tokens/color.css` `[data-custom-skin]`), keeping Portal unchanged.
    #[inline]
    pub fn badge_neutral_fill(self) -> Hsla {
        if self.skin.is_custom_skin()
            && let Some(palette) = self.skin.palette()
        {
            return self.color(palette.surface_chrome_hover);
        }
        self.token_color(
            "portal-badge-neutral-fill",
            colors::PORTAL_BADGE_NEUTRAL_FILL,
        )
    }

    /// Neutral badge ink (`--portal-badge-neutral-ink`).
    ///
    /// Custom skins (`Noir`, `Mono`) omit this token from `OVERRIDES`, so they
    /// route to the skin palette's achromatic `text_primary`, keeping Portal
    /// unchanged.
    #[inline]
    pub fn badge_neutral_ink(self) -> Hsla {
        if self.skin.is_custom_skin()
            && let Some(palette) = self.skin.palette()
        {
            return self.color(palette.text_primary);
        }
        self.token_color("portal-badge-neutral-ink", colors::PORTAL_BADGE_NEUTRAL_INK)
    }

    color_accessors! {
        // Surfaces
        stage_veil => ("portal-surface-stage-veil", PORTAL_SURFACE_STAGE_VEIL),
        stage_veil_conversation => ("portal-surface-stage-veil-conversation", PORTAL_SURFACE_STAGE_VEIL_CONVERSATION),
        page_background => ("portal-page-background", PORTAL_PAGE_BACKGROUND),
        elevated => ("portal-surface-elevated", PORTAL_SURFACE_ELEVATED),
        floating => ("portal-surface-floating", PORTAL_SURFACE_FLOATING),
        floating_hover => ("portal-surface-floating-hover", PORTAL_SURFACE_FLOATING_HOVER),
        card => ("portal-surface-card", PORTAL_SURFACE_CARD),
        card_inline => ("portal-surface-card-inline", PORTAL_SURFACE_CARD_INLINE),
        chrome => ("portal-surface-chrome", PORTAL_SURFACE_CHROME),
        chrome_hover => ("portal-surface-chrome-hover", PORTAL_SURFACE_CHROME_HOVER),
        chrome_pressed => ("portal-surface-chrome-pressed", PORTAL_SURFACE_CHROME_PRESSED),
        collection => ("portal-surface-collection", PORTAL_SURFACE_COLLECTION),
        control => ("portal-surface-control", PORTAL_SURFACE_CONTROL),
        control_hover => ("portal-surface-control-hover", PORTAL_SURFACE_CONTROL_HOVER),
        control_pressed => ("portal-surface-control-pressed", PORTAL_SURFACE_CONTROL_PRESSED),
        field => ("portal-surface-field", PORTAL_SURFACE_FIELD),
        select => ("portal-surface-select", PORTAL_SURFACE_SELECT),
        selected => ("portal-surface-selected", PORTAL_SURFACE_SELECTED),
        row_hover => ("portal-surface-row-hover", PORTAL_SURFACE_ROW_HOVER),
        skeleton => ("portal-surface-skeleton", PORTAL_SURFACE_SKELETON),
        scrim => ("portal-surface-scrim", PORTAL_SURFACE_SCRIM),
        alert_surface => ("portal-surface-alert", PORTAL_SURFACE_ALERT),
        inline_code_bg => ("ui-inline-code-background", UI_INLINE_CODE_BACKGROUND),

        // Borders & rims
        border_hairline => ("portal-stroke-hairline", PORTAL_STROKE_HAIRLINE),
        border_divider => ("portal-stroke-divider", PORTAL_STROKE_DIVIDER),
        border_edge => ("portal-stroke-edge", PORTAL_STROKE_EDGE),
        border_control => ("portal-stroke-control", PORTAL_STROKE_CONTROL),
        border_field => ("portal-stroke-field", PORTAL_STROKE_FIELD),
        border_floating => ("portal-stroke-floating", PORTAL_STROKE_FLOATING),
        border_floating_menu => ("portal-stroke-floating-menu", PORTAL_STROKE_FLOATING_MENU),
        border_keycap => ("portal-stroke-keycap", PORTAL_STROKE_KEYCAP),
        border_selected => ("portal-stroke-selected", PORTAL_STROKE_SELECTED),
        border_strong => ("portal-stroke-strong", PORTAL_STROKE_STRONG),
        border_alert => ("portal-stroke-alert", PORTAL_STROKE_ALERT),
        border_danger => ("portal-stroke-danger", PORTAL_STROKE_DANGER),

        // Ink / text
        text_primary => ("portal-text-primary", PORTAL_TEXT_PRIMARY),
        text_secondary => ("portal-text-secondary", PORTAL_TEXT_SECONDARY),
        text_tertiary => ("portal-text-tertiary", PORTAL_TEXT_TERTIARY),
        text_quaternary => ("portal-text-quaternary", PORTAL_TEXT_QUATERNARY),
        text_muted => ("color-muted-foreground", COLOR_MUTED_FOREGROUND),
        text_chrome => ("portal-text-chrome", PORTAL_TEXT_CHROME),
        text_danger => ("portal-text-danger", PORTAL_TEXT_DANGER),
        text_on_danger => ("portal-text-on-danger", PORTAL_TEXT_ON_DANGER),
        inline_code_fg => ("ui-inline-code-foreground", UI_INLINE_CODE_FOREGROUND),

        // Skin-owned primary button pair (`--color-primary` / `--color-primary-foreground`)
        primary => ("color-primary", COLOR_PRIMARY),
        text_on_primary => ("color-primary-foreground", COLOR_PRIMARY_FOREGROUND),

        // Danger fills
        danger_surface => ("portal-surface-danger", PORTAL_SURFACE_DANGER),
        danger_hover => ("portal-surface-danger-hover", PORTAL_SURFACE_DANGER_HOVER),
        danger_pressed => ("portal-surface-danger-pressed", PORTAL_SURFACE_DANGER_PRESSED),
        danger_solid => ("portal-surface-danger-solid", PORTAL_SURFACE_DANGER_SOLID),

        // Semantic status & PR / diff colors
        status_working => ("portal-status-pending", PORTAL_STATUS_PENDING),
        status_success => ("portal-status-online", PORTAL_STATUS_ONLINE),
        status_warning => ("portal-status-attention", PORTAL_STATUS_ATTENTION),
        status_danger => ("portal-text-danger", PORTAL_TEXT_DANGER),
        status_error_ink => ("portal-status-error-ink", PORTAL_STATUS_ERROR_INK),
        status_info => ("portal-text-brand", PORTAL_TEXT_BRAND),
        status_idle => ("portal-sidebar-dot-ink", PORTAL_SIDEBAR_DOT_INK),
        pr_open => ("portal-pr-open-ink", PORTAL_PR_OPEN_INK),
        pr_merged => ("portal-pr-merged-ink", PORTAL_PR_MERGED_INK),
        pr_closed => ("portal-pr-closed-ink", PORTAL_PR_CLOSED_INK),
        pr_draft => ("portal-pr-draft-ink", PORTAL_PR_DRAFT_INK),
        diff_add_bg => ("ui-diff-add-background", UI_DIFF_ADD_BACKGROUND),
        diff_add_fg => ("ui-diff-add-foreground", UI_DIFF_ADD_FOREGROUND),
        diff_remove_bg => ("ui-diff-remove-background", UI_DIFF_REMOVE_BACKGROUND),
        diff_remove_fg => ("ui-diff-remove-foreground", UI_DIFF_REMOVE_FOREGROUND),

        // Switches, badges, keycaps & scrollbars
        switch_track_hover => ("portal-surface-switch-hover", PORTAL_SURFACE_SWITCH_HOVER),
        badge_ok_fill => ("portal-badge-ok-fill", PORTAL_BADGE_OK_FILL),
        badge_ok_ink => ("portal-badge-ok-ink", PORTAL_BADGE_OK_INK),
        badge_warn_fill => ("portal-badge-warn-fill", PORTAL_BADGE_WARN_FILL),
        badge_warn_ink => ("portal-badge-warn-ink", PORTAL_BADGE_WARN_INK),
        badge_waiting_fill => ("portal-badge-waiting-fill", PORTAL_BADGE_WAITING_FILL),
        badge_waiting_ink => ("portal-badge-waiting-ink", PORTAL_BADGE_WAITING_INK),
        badge_error_fill => ("portal-badge-error-fill", PORTAL_BADGE_ERROR_FILL),
        badge_error_ink => ("portal-badge-error-ink", PORTAL_BADGE_ERROR_INK),
        badge_online_fill => ("portal-badge-online-fill", PORTAL_BADGE_ONLINE_FILL),
        badge_pending_fill => ("portal-badge-pending-fill", PORTAL_BADGE_PENDING_FILL),
        keycap_fill => ("portal-surface-keycap", PORTAL_SURFACE_KEYCAP),
        keycap_ink => ("portal-sidebar-key-ink", PORTAL_SIDEBAR_KEY_INK),
        scrollbar_thumb => ("dt-scrollbar-thumb", DT_SCROLLBAR_THUMB),

        // Nav rail
        rail_fill => ("portal-rail-fill", PORTAL_RAIL_FILL),
        rail_hover => ("portal-rail-fill-hover", PORTAL_RAIL_FILL_HOVER),
        rail_selected => ("portal-rail-fill-selected", PORTAL_RAIL_FILL_SELECTED),
        rail_ink => ("portal-rail-ink", PORTAL_RAIL_INK),
        rail_ink_selected => ("portal-rail-ink-selected", PORTAL_RAIL_INK_SELECTED),
        nav_fill_hover => ("portal-nav-fill-hover", PORTAL_NAV_FILL_HOVER),
        nav_fill_selected => ("portal-nav-fill-selected", PORTAL_NAV_FILL_SELECTED),
        nav_ink => ("portal-nav-ink", PORTAL_NAV_INK),
        nav_ink_active => ("portal-nav-ink-active", PORTAL_NAV_INK_ACTIVE),
        nav_count_ink => ("portal-nav-count-ink", PORTAL_NAV_COUNT_INK),
        nav_brand_ink => ("portal-nav-brand-ink", PORTAL_NAV_BRAND_INK),

        // Sidebar
        sidebar_background => ("portal-sidebar-background", PORTAL_SIDEBAR_BACKGROUND),
        sidebar_panel_background => ("portal-sidebar-panel-background", PORTAL_SIDEBAR_PANEL_BACKGROUND),
        sidebar_border => ("sidebar-edge-border", SIDEBAR_EDGE_BORDER),
        sidebar_card => ("portal-sidebar-card", PORTAL_SIDEBAR_CARD),
        sidebar_hover => ("portal-sidebar-hover", PORTAL_SIDEBAR_HOVER),
        sidebar_press => ("portal-sidebar-press", PORTAL_SIDEBAR_PRESS),
        sidebar_row_ink => ("portal-sidebar-row-ink", PORTAL_SIDEBAR_ROW_INK),
        sidebar_row_selected_ink => ("portal-sidebar-row-selected-ink", PORTAL_SIDEBAR_ROW_SELECTED_INK),
        sidebar_chat_ink => ("portal-sidebar-chat-ink", PORTAL_SIDEBAR_CHAT_INK),
        sidebar_meta => ("portal-sidebar-meta", PORTAL_SIDEBAR_META),
        sidebar_label => ("portal-sidebar-label", PORTAL_SIDEBAR_LABEL),
        sidebar_branch_arrow => ("portal-sidebar-branch-arrow-ink", PORTAL_SIDEBAR_BRANCH_ARROW_INK),
        sidebar_action => ("portal-sidebar-action", PORTAL_SIDEBAR_ACTION),
        sidebar_action_key => ("portal-sidebar-action-key", PORTAL_SIDEBAR_ACTION_KEY),
        sidebar_action_rim => ("portal-sidebar-action-rim", PORTAL_SIDEBAR_ACTION_RIM),

        // Overview panel
        overview_card => ("portal-surface-card", PORTAL_SURFACE_CARD),
        overview_border => ("portal-stroke-hairline", PORTAL_STROKE_HAIRLINE),
        panel_action => ("portal-panel-action", PORTAL_PANEL_ACTION),
        panel_action_hover => ("portal-panel-action-hover", PORTAL_PANEL_ACTION_HOVER),

        // Composer
        composer_fill => ("portal-composer-fill", PORTAL_COMPOSER_FILL),
        composer_prompt_ink => ("portal-composer-prompt-ink", PORTAL_COMPOSER_PROMPT_INK),
        composer_cta_fill => ("portal-composer-cta-fill", PORTAL_COMPOSER_CTA_FILL),
        composer_cta_ink => ("portal-composer-cta-ink", PORTAL_COMPOSER_CTA_INK),
        composer_light_border => ("portal-raw-ink-60", PORTAL_RAW_INK_60),

        // Text selection (`styles.css:453, 664, 878` `--ui-selection-background`)
        text_selection => ("ui-selection-background", UI_SELECTION_BACKGROUND),
    }

    accent_accessors! {
        brand => ("portal-surface-brand", PORTAL_SURFACE_BRAND),
        brand_hover => ("portal-surface-brand-hover", PORTAL_SURFACE_BRAND_HOVER),
        brand_pressed => ("portal-surface-brand-pressed", PORTAL_SURFACE_BRAND_PRESSED),
        brand_selected => ("portal-surface-brand-selected", PORTAL_SURFACE_BRAND_SELECTED),
        brand_card => ("portal-surface-brand-card", PORTAL_SURFACE_BRAND_CARD),
        brand_chip_hover => ("portal-surface-brand-chip-hover", PORTAL_SURFACE_BRAND_CHIP_HOVER),
        brand_tile_hover => ("portal-surface-brand-tile-hover", PORTAL_SURFACE_BRAND_TILE_HOVER),
        brand_tile_pressed => ("portal-surface-brand-tile-pressed", PORTAL_SURFACE_BRAND_TILE_PRESSED),
        control_toggled => ("portal-surface-control-toggled", PORTAL_SURFACE_CONTROL_TOGGLED),
        focus_ring => ("portal-focus-ring-color", PORTAL_FOCUS_RING_COLOR),
        text_brand => ("portal-text-brand", PORTAL_TEXT_BRAND),
        text_on_brand => ("portal-text-on-brand", PORTAL_TEXT_ON_BRAND),
        chip_brand_fill => ("msg-chip-brand-fill", MSG_CHIP_BRAND_FILL),
        chip_brand_ink => ("msg-chip-brand-ink", MSG_CHIP_BRAND_INK),
        nav_handle_hover => ("portal-nav-handle-hover", PORTAL_NAV_HANDLE_HOVER),
        sidebar_row_selected => ("portal-sidebar-row-selected", PORTAL_SIDEBAR_ROW_SELECTED),
        sidebar_row_selected_rule => ("portal-sidebar-row-selected-rule", PORTAL_SIDEBAR_ROW_SELECTED_RULE),
        sidebar_count_fill => ("portal-sidebar-count-fill", PORTAL_SIDEBAR_COUNT_FILL),
    }

    /// Track color for the compact Portal toggle switch.
    pub fn switch_track(self, on: bool) -> Hsla {
        if on {
            self.brand()
        } else {
            self.token_color("portal-raw-ink-14", colors::PORTAL_RAW_INK_14)
        }
    }

    /// Thumb color for the compact Portal toggle switch.
    pub fn switch_thumb(self, on: bool) -> Hsla {
        if on {
            self.text_on_brand()
        } else {
            self.token_color("foreground", colors::FOREGROUND)
        }
    }

    /// Selection highlight for the code editor (`code-editor-theme.ts:92-94`), used both while
    /// focused and unfocused (`rgba(84,174,255,0.28)` light, `rgba(56,139,253,0.25)` dark).
    pub fn code_selection(self) -> Hsla {
        const PAIR: ColorPair = ColorPair {
            light: 0x54ae_ff47,
            dark: 0x388b_fd40,
        };
        self.color(PAIR)
    }

    /// Selection `(background, foreground)` for shared `<Input>` form fields
    /// (`components/ui/input.tsx:36`: `selection:bg-primary selection:text-primary-foreground`).
    pub fn input_selection(self) -> (Hsla, Hsla) {
        let bg = self.token_color("dt-primary", colors::DT_PRIMARY);
        let fg = if self.has_custom_skin() {
            let r = Rgba::from(bg);
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            let [ir, ig, ib] = crate::custom_skin::readable_ink([b(r.r), b(r.g), b(r.b)]);
            Rgba {
                r: f32::from(ir) / 255.0,
                g: f32::from(ig) / 255.0,
                b: f32::from(ib) / 255.0,
                a: 1.0,
            }
            .into()
        } else {
            self.token_color("dt-primary-foreground", colors::DT_PRIMARY_FOREGROUND)
        };
        (bg, fg)
    }

    /// Three gradient stops for `.portal-composer-edge`:
    /// `--portal-surface-brand` -> `--portal-spectrum-red` -> `--portal-spectrum-yellow`.
    pub fn composer_gradient_stops(self) -> [Hsla; 3] {
        [
            self.brand(),
            self.color(colors::PORTAL_SPECTRUM_RED),
            self.color(colors::PORTAL_SPECTRUM_YELLOW),
        ]
    }

    /// Workspace card shadow and top inner highlight matching Portal
    /// `--portal-shadow-workspace` and `--portal-shadow-workspace-highlight`
    /// (`tokens/shape.css:56,58,65-66`).
    pub fn shadow_workspace(self) -> Vec<BoxShadow> {
        if self.is_dark() {
            vec![
                BoxShadow {
                    color: self.color(colors::PORTAL_RAW_SHADOW_20),
                    offset: point(px(0.0), px(-4.0)),
                    blur_radius: css_shadow_blur(30.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
                BoxShadow {
                    color: self.color(colors::PORTAL_RAW_HIGHLIGHT_5),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: css_shadow_blur(2.0),
                    spread_radius: px(0.0),
                    inset: true,
                },
            ]
        } else {
            let color = if self.skin.is_custom_skin() {
                // Keep custom skins free of Portal's navy shadow tint (`tokens/shape.css:65`).
                self.color(colors::PORTAL_RAW_SHADOW_8)
            } else {
                self.color(colors::PORTAL_RAW_SHADOW_NAVY_10)
            };
            vec![BoxShadow {
                color,
                offset: point(px(0.0), px(8.0)),
                blur_radius: css_shadow_blur(12.0),
                spread_radius: px(0.0),
                inset: false,
            }]
        }
    }

    /// Floating surface elevation matching Portal `--portal-shadow-floating`
    /// (`tokens/shape.css:52,63`).
    pub fn shadow_floating(self) -> Vec<BoxShadow> {
        if self.is_dark() {
            vec![BoxShadow {
                color: self.color(colors::PORTAL_RAW_SHADOW_50),
                offset: point(px(0.0), px(8.0)),
                blur_radius: css_shadow_blur(24.0),
                spread_radius: px(0.0),
                inset: false,
            }]
        } else {
            vec![
                BoxShadow {
                    color: self.color(colors::PORTAL_RAW_SHADOW_4),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: css_shadow_blur(2.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
                BoxShadow {
                    color: self.color(colors::PORTAL_RAW_SHADOW_8),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: css_shadow_blur(24.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ]
        }
    }

    /// Disabled control opacity from generated scalar tokens.
    pub fn opacity_disabled(self) -> f32 {
        generated::opacity("portal-opacity-disabled")
            .map(|pair| self.scalar(pair))
            .unwrap_or(0.4)
    }

    /// Condensed display font weight (400).
    pub const fn weight_display() -> FontWeight {
        font_weight_from_u16(font_weight::PORTAL_WEIGHT_DISPLAY)
    }

    /// Shifted Portal regular UI font weight (500).
    pub const fn weight_regular() -> FontWeight {
        font_weight_from_u16(font_weight::PORTAL_WEIGHT_REGULAR)
    }

    /// Shifted Portal medium UI font weight (600).
    pub const fn weight_medium() -> FontWeight {
        font_weight_from_u16(font_weight::PORTAL_WEIGHT_MEDIUM)
    }

    /// Portal semibold UI font weight (600).
    pub const fn weight_semibold() -> FontWeight {
        font_weight_from_u16(font_weight::PORTAL_WEIGHT_SEMIBOLD)
    }
}

#[cfg(test)]
#[path = "theme_tests.rs"]
mod tests;
