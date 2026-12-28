//! Scripts that read, act in and point at the page open in the in-app browser.
//!
//! The engines are Desktop's own (`lib/preview-act`, `lib/tour`), bundled unchanged, with the MIT
//! licensed driver.js they draw tours with. They run in the page, so they find elements by the
//! names a person sees and never report what a password field holds. Every script answers with
//! JSON text at once: a backend does not wait for a promise.
use serde_json::{Value, json};

const ACT: &str = include_str!("page/act.js");
const WATCH: &str = include_str!("page/watch.js");
const TOUR: &str = include_str!("page/tour.js");
const DRIVER: &str = include_str!("page/driver.js");
const DRIVER_CSS: &str = include_str!("page/driver.css");

/// The page's title, address and text.
pub const READ: &str = "JSON.stringify({title: document.title || '', url: location.href, \
    text: document.body ? document.body.innerText : ''})";

/// Runs `body` with the engine in reach. `act` performs one action, `watch` marks the page so
/// the user sees what is being touched.
fn engine(body: &str) -> String {
    format!(
        "(function () {{\n{ACT}\n{WATCH}\nvar w = window;\n\
         var holder = w.__hermesActHolder = w.__hermesActHolder || {{}};\n\
         var act = function (a) {{ return w.__hermesAct(document, holder, a); }};\n\
         var watch = function (stage, label) {{\n\
         try {{ w.__hermesWatch_fn(document, holder, stage, label); }} catch (err) {{}} }};\n\
         try {{ {body} }} catch (err) {{\n\
         return JSON.stringify({{success: false, error: 'The page rejected the action: ' + err}});\n\
         }} }})()"
    )
}

/// Performs `action` (`PreviewActAction`), or marks the page for the annotation verbs.
pub fn act(action: &Value) -> String {
    let kind = action["kind"].as_str().unwrap_or_default();
    let mut locate = action.clone();
    locate["kind"] = json!("locate");
    let label = json!(action["text"].as_str().unwrap_or_default());
    let one = ["ref", "selector"]
        .iter()
        .any(|k| action[*k].as_str().is_some_and(|v| !v.is_empty()));
    let marked = |stage: &str, acted: &str| {
        format!(
            "var r = act({{kind: 'elements'}}); if (r.success) {{ watch('{stage}'); \
             r.acted = '{acted}'; }} return JSON.stringify(r);"
        )
    };
    let named = "String(r.acted || 'it').replace(/^looking at /, '')";
    engine(&match kind {
        "hold" => marked("hold", "held the field"),
        "strobe" => marked("strobe", "strobed the field"),
        "pin" => format!(
            "var r = act({locate}); if (!r.success) {{ return JSON.stringify(r); }} \
             watch('pin', {label}); \
             return JSON.stringify({{success: true, acted: 'pinned ' + {named}}});"
        ),
        "unpin" if one => format!(
            "var r = act({locate}); if (!r.success) {{ return JSON.stringify(r); }} \
             watch('unpin'); return JSON.stringify({{success: true, acted: 'unpinned ' + {named}}});"
        ),
        "unpin" => "holder.aimed = null; watch('unpin'); \
             return JSON.stringify({success: true, acted: 'cleared every pin'});"
            .to_owned(),
        _ => format!(
            "holder.aimed = null; var r = act({action}); \
             if (r.success) {{ watch({action}.kind === 'elements' ? 'strobe' : 'aim'); }} \
             return JSON.stringify(r);"
        ),
    })
}

/// What is on the page after an action.
pub fn look_again() -> String {
    engine("var r = act({kind: 'elements'}); watch('sweep'); return JSON.stringify(r);")
}

/// Runs one tour action (`TourAction`) in the page.
pub fn tour(action: &Value) -> String {
    let css = json!(DRIVER_CSS);
    format!(
        "(function () {{\nvar w = window;\ntry {{\n\
         if (!w.__hermesTourEngine) {{\n{DRIVER}\n{TOUR}\nw.__hermesTourHolder = {{}}; }}\n\
         if (!document.getElementById('__hermes-tour-style')) {{\n\
         var style = document.createElement('style'); style.id = '__hermes-tour-style';\n\
         style.textContent = {css};\n\
         (document.head || document.documentElement).appendChild(style); }}\n\
         return JSON.stringify(w.__hermesTourEngine(w.driver.js.driver, w.__hermesTourHolder,\n\
         {action}, w.__hermesTourCollect, document));\n\
         }} catch (err) {{ return JSON.stringify({{success: false, error: String(err)}}); }} }})()"
    )
}

#[cfg(test)]
#[path = "page_tests.rs"]
mod tests;
