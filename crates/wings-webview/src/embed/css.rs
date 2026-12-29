//! Option A chrome-hiding and boot-paint CSS for the embedded Portal bundle.
//!
//! Removes Hermes Desktop's outer nav rail, session sidebar (including its flex
//! track wrapper and adjacent resize sash in `TreeSplit`), titlebar clusters,
//! window controls, status bars, headerless page drag strips, plugin-page
//! caption clearance, and outer frame borders/shadows/highlights while keeping
//! page sidebars and cards at their Portal geometry inside the embedded slot.

/// Option A chrome-hiding CSS removing Desktop's outer nav rail, session
/// sidebar (including its flex track wrapper and adjacent resize sash in
/// `TreeSplit`), titlebar clusters, window controls, status bars, and outer
/// frame borders/shadows/highlights while keeping page sidebars and cards at
/// their Portal geometry inside the embedded slot.
pub const CHROME_HIDING_CSS: &str = "\
:root{\
--global-nav-width:0px!important;--portal-rail-width:0px!important;--portal-rail-reserve:0px!important;\
--portal-band-start:0px!important;--portal-radius-frame:0px!important;--titlebar-band-height:0px!important;\
--portal-workspace-inset-top:0px!important;--portal-workspace-inset-bottom:0px!important;--portal-workspace-inset-end:0px!important;\
--window-native-start:0px!important;--window-native-top:0px!important;--window-controls-right:0px!important;\
--sessions-pane-width:0px!important;--sessions-pane-min-width:0px!important;--sessions-pane-max-width:0px!important;\
}\
/* The Settings command dialog sits above ordinary menus. Its edit menu is portaled to body. */\
body:has(>[role=dialog] [cmdk-root])>[data-radix-popper-content-wrapper]:has(>[data-radix-menu-content]){\
z-index:calc(var(--z-over-modal-content,210) + 1)!important;}\
:root:root[data-shell=\"portal\"]{\
--portal-panel-width:var(--portal-sidebar-width,21.25rem);\
--portal-sheet-width:min(21.25rem,calc((100vw - 3.5rem) / var(--browser-ui-scale,1)));\
--portal-radius-settings-card:15px;\
}\
.agent-sheet,.agent-sheet-card,.agent-choice-option,.conn-card,.conn-inline-danger{--portal-radius-frame:15px;}\
[data-slot=\"global-nav\"],[data-slot=\"global-nav-badge\"],[data-slot=\"global-nav-resize-handle\"],\
[data-slot=\"global-nav-collapse-outline\"],[data-slot=\"global-nav-drag-pill\"],\
[data-slot=\"page-nav-toggle\"],[data-slot=\"portal-workspace-page-nav-toggle\"],\
[data-slot=\"overlay-nav-toggle\"],[data-slot=\"portal-compact-nav-toggle\"],\
[data-slot=\"overlay-chrome-start\"]:not(:has([data-slot=\"overlay-back\"])),\
[data-slot=\"overlay-chrome-end\"]>.portal-chrome-button:last-child:has([class*=\"close\"]),[data-narrow-overlay-edge=\"left\"],\
[data-zone-pane=\"sessions\"],\
[data-tree-split]>:has(>[data-zone-pane=\"sessions\"]),\
[data-tree-split]>:has(>[data-tree-group=\"grp-sessions\"]:not([data-zone-pane=\"workspace\"])),\
[data-tree-split]>:has(>[data-zone-pane=\"sessions\"])+*>[data-sash-overlap=\"trailing\"],\
[data-tree-split]>:has(>[data-zone-pane=\"sessions\"])+*>[data-sash-overlap][role=\"separator\"],\
[data-tree-split]>:has(>[data-tree-group=\"grp-sessions\"]:not([data-zone-pane=\"workspace\"]))+*>[data-sash-overlap=\"trailing\"],\
[data-titlebar-cluster],.portal-session-tab-cluster,[data-window-controls],\
[data-slot=\"statusbar\"],[data-slot=\"portal-status-bar\"],\
[data-contrib-shell]::before,[data-slot=\"layout-cover\"]::before,[data-slot=\"layout-cover\"]::after,\
[data-overlay-surface][data-page-surface] [data-glass-raised]::before,\
[data-overlay-surface][data-page-surface] [data-glass-raised]::after,\
[data-tree-group][data-zone-page]>[data-panel-header]:not(:has(>:not([data-slot=\"portal-workspace-page-nav-toggle\"]))),\
[data-tree-group][data-zone-page][data-window-top]:not([data-zone-header])::before,\
[id=\"setting-field-appearance.simplified-agents\"],[id=\"setting-field-appearance.pet\"],\
[id=\"setting-field-appearance.composer-popout\"],[id=\"setting-field-appearance.file-browser\"],\
[id=\"setting-field-voice.client_direct\"],[id^=\"setting-field-voice.gpt_live.\"],\
[data-glass-opaque]:has(>.portal-connecting-stack)\
{display:none!important;}\
[data-contrib-shell]{inset:0!important;width:100%!important;max-width:100%!important;height:100%!important;padding:0!important;}\
[data-slot=\"layout-cover\"]{margin:0!important;border-radius:0!important;}\
[data-slot=\"layout-tree\"]{border:0!important;border-radius:0!important;}\
[data-overlay-surface][data-page-surface]:not([data-in-tile]){inset:0!important;padding:0!important;}\
[data-overlay-surface][data-page-surface] [data-glass-raised]{border:0!important;border-radius:0!important;box-shadow:none!important;}\
[data-plugin-page]{padding-block-start:0!important;}\
.inbox-body li button>span:last-child>span:first-child>span+span{flex-shrink:0;}\
html[data-wings-boot-paint]:not([data-hermes-glass]) body{background-color:var(--hermes-boot-background);}";

/// Returns the Option A chrome-hiding CSS stylesheet text.
pub fn build_chrome_hiding_css() -> String {
    CHROME_HIDING_CSS.to_string()
}

/// Whether the page's row `id` is taken out by the style Wings adds.
#[must_use]
pub fn hides_setting(id: &str) -> bool {
    let hide = CHROME_HIDING_CSS.split("{display:none!important;}").next();
    // The page writes `simplifiedAgents` as `simplified-agents`.
    let mut field = "setting-field-".to_owned();
    for c in id.chars() {
        if c.is_ascii_uppercase() {
            field.push('-');
        }
        field.push(c.to_ascii_lowercase());
    }
    hide.unwrap_or_default().split('[').any(|rule| {
        let quoted = |rest: &str| rest.split('"').next().unwrap_or("?").to_owned();
        let exact = rule.strip_prefix("id=\"").map(quoted);
        let start = rule.strip_prefix("id^=\"").map(quoted);
        exact.is_some_and(|e| e == field) || start.is_some_and(|s| field.starts_with(&s))
    })
}

#[cfg(test)]
mod tests {
    use super::CHROME_HIDING_CSS;

    #[test]
    fn hides_portal_compact_nav_toggle_in_display_none_rule() {
        let hide = CHROME_HIDING_CSS
            .split("{display:none!important;}")
            .next()
            .and_then(|head| head.rsplit('}').next())
            .expect("display:none rule");
        assert!(
            hide.split(',')
                .any(|sel| sel == "[data-slot=\"portal-compact-nav-toggle\"]")
        );
        // The Import chats page keeps its Refresh beside the close button Wings hides.
        assert!(
            !hide
                .split(',')
                .any(|sel| sel == "[data-slot=\"overlay-chrome-end\"]")
        );
    }

    #[test]
    fn hides_connecting_overlay_without_hiding_generic_glass_opaque() {
        let hide = CHROME_HIDING_CSS
            .split("{display:none!important;}")
            .next()
            .and_then(|head| head.rsplit('}').next())
            .expect("display:none rule");
        let selectors: Vec<&str> = hide.split(',').collect();
        assert!(selectors.contains(&"[data-glass-opaque]:has(>.portal-connecting-stack)"));
        assert!(!selectors.contains(&"[data-glass-opaque]"));
    }
}
