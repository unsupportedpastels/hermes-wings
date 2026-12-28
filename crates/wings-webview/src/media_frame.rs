//! The page that plays one video or sound inside a message.
//!
//! The page is ours: one media element with the system's own controls. Its policy lets it load the
//! one address it was given and run the one script below. The file is only ever decoded as media.

use serde::{Deserialize, Serialize};

use super::{InlineNavPolicy, InlinePreviewError, InlinePreviewHost, InlinePreviewScope};
use super::{MediaPlayback, MountParams, Rc, WebViewError, new_web_view_with_options};
use crate::embed::escape_js_string;
use crate::inline_preview_shell::{escape_html_attr, host_post_fn_js};
use crate::policy;

/// What to play and how.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaPage<'a> {
    /// A loopback address from [`crate::media_server::MediaServer`], or the web address a message
    /// names.
    pub src: &'a str,
    pub video: bool,
    /// Where to begin, in milliseconds.
    pub start_ms: u64,
    pub speed: f64,
    pub title: &'a str,
    /// Draws the system's controls for a dark page.
    pub dark: bool,
}

/// What the page reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaEvent {
    /// The file can be played. Sizes are zero for sound.
    Ready {
        width: u32,
        height: u32,
    },
    /// Where playback is, once a second and whenever it stops.
    Position {
        ms: u64,
        paused: bool,
    },
    Ended,
    /// The user chose a speed, in thousandths.
    Speed(u32),
    Fullscreen(bool),
    /// The file is missing, or this computer cannot decode it.
    Failed,
}

/// [`MediaEvent`] as the page writes it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MediaReport {
    event: String,
    a: f64,
    b: f64,
}

impl MediaEvent {
    pub(super) fn read(report: &MediaReport) -> Option<Self> {
        let (a, b) = (report.a, report.b);
        if !a.is_finite() || !b.is_finite() || a < 0.0 || b < 0.0 {
            return None;
        }
        Some(match report.event.as_str() {
            "ready" => Self::Ready {
                width: a as u32,
                height: b as u32,
            },
            "position" => Self::Position {
                ms: a as u64,
                paused: b != 0.0,
            },
            "ended" => Self::Ended,
            "speed" => Self::Speed(a as u32),
            "fullscreen" => Self::Fullscreen(a != 0.0),
            "failed" => Self::Failed,
            _ => return None,
        })
    }
}

fn is_loopback(src: &str) -> bool {
    src.starts_with("http://127.0.0.1:")
}

const PLAYER_JS: &str = r#"var m=document.getElementById("m"),want=SPEED,told=0;
function say(e,a,b){postToHost({type:"media",token:T,report:{event:e,a:a||0,b:b||0}});}
function at(){told=Date.now();say("position",Math.round(m.currentTime*1000),m.paused?1:0);}
m.defaultPlaybackRate=want;m.playbackRate=want;
m.addEventListener("loadedmetadata",function(){m.playbackRate=want;if(START>0&&START<m.duration*1000)m.currentTime=START/1000;say("ready",m.videoWidth||0,m.videoHeight||0);});
m.addEventListener("ratechange",function(){if(m.playbackRate!==want){want=m.playbackRate;say("speed",Math.round(want*1000));}});
m.addEventListener("timeupdate",function(){if(Date.now()-told>=1000)at();});
m.addEventListener("pause",at);m.addEventListener("seeked",at);m.addEventListener("play",at);
m.addEventListener("ended",function(){say("ended");});
m.addEventListener("error",function(){say("failed");});
document.addEventListener("fullscreenchange",function(){say("fullscreen",document.fullscreenElement?1:0);});
document.addEventListener("contextmenu",function(e){e.preventDefault();});
Object.defineProperty(window,"__wingsMedia",{value:Object.freeze({speed:function(v){want=v;m.playbackRate=v;}})});
var p=m.play();if(p&&p.catch)p.catch(function(){});"#;

/// Builds the player page. `token` marks its messages.
pub fn build_media_shell_html(page: &MediaPage<'_>, token: &str) -> String {
    let nonce = policy::mint_capability_token();
    let script = PLAYER_JS
        .replace("SPEED", &format!("{:.3}", page.speed))
        .replace("START", &page.start_ms.to_string());
    let (tag, extra) = if page.video {
        ("video", " playsinline")
    } else {
        ("audio", "")
    };
    // A web address may answer from another host, so only its scheme can be named.
    let allowed = match page.src {
        s if is_loopback(s) => s,
        s if s.starts_with("https://") => "https:",
        _ => "http: https:",
    };
    let (allowed, src, title) = (
        escape_html_attr(allowed),
        escape_html_attr(page.src),
        escape_html_attr(page.title),
    );
    let scheme = if page.dark { "dark" } else { "light" };
    let (token, post) = (escape_js_string(token), host_post_fn_js());
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         media-src {allowed}; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; \
         base-uri 'none'; form-action 'none'\"><meta name=\"referrer\" content=\"no-referrer\">\
         <style nonce=\"{nonce}\">html{{color-scheme:{scheme}}}html,body{{margin:0;height:100%;overflow:hidden;\
         background:transparent}}video,audio{{display:block;width:100%;height:100%}}\
         video{{background:black;object-fit:contain}}</style></head>\
         <body><{tag} id=\"m\" controls preload=\"auto\" controlslist=\"nodownload\"{extra} \
         title=\"{title}\" src=\"{src}\"></{tag}><script nonce=\"{nonce}\">\
         (function(){{\"use strict\";var T={token};{post}{script}}})();</script></body></html>\n"
    )
}

/// Sets the speed without the page reporting it back as the user's choice.
pub fn speed_script(speed: f64) -> String {
    format!("window.__wingsMedia&&window.__wingsMedia.speed({speed:.3})")
}

impl InlinePreviewHost {
    /// Plays `page` in the one slot of this host.
    pub fn mount_media(
        &mut self,
        key: &str,
        page: &MediaPage<'_>,
        scope: InlinePreviewScope,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<(), InlinePreviewError> {
        let token = policy::mint_capability_token();
        let shell_html = build_media_shell_html(page, &token);
        let params = MountParams {
            key: key.to_owned(),
            scope,
            token,
            initial_height: None,
            // Drops every request to send a prompt.
            is_embed: true,
            media: if is_loopback(page.src) {
                MediaPlayback::Loopback
            } else {
                MediaPlayback::Web
            },
            nav_policy: InlineNavPolicy::Closed,
            shell_html: &shell_html,
            check_availability: true,
        };
        self.mount_common(params, |config, options, host| {
            new_web_view_with_options(config, options, host, window, cx)
                .map_err(WebViewError::CreateFailed)
        })
    }

    /// Calls `wake` when the page has something to say, so nobody has to look for it. Set it
    /// before mounting.
    pub fn set_wake(&mut self, wake: Option<Rc<dyn Fn()>>) {
        self.wake = wake;
    }
}

#[cfg(test)]
#[path = "media_frame_tests.rs"]
mod tests;
