//! Single-shot, no-refresh OAuth history GET over the shared `http_proxy` pool.
//! Used strictly for subsequent `LARGE` shrink-loop retries after a 401 rotation
//! already ran in the same `fetch_async` call (preserving at-most-one refresh per
//! fetch without modifying `http_proxy.rs`).
use crate::api::Connection;
use crate::credentials::runtime_headers;
use crate::http_proxy::{ProxyError, cached_client, is_reserved_runtime_header, run_on_pool};
use reqwest::header::{HeaderName, HeaderValue};
use std::time::Instant;
use url::Url;

use super::http::{Body, INVALID, LARGE, LEGACY, NOT_FOUND, TIMED_OUT};

fn request_err(err: &reqwest::Error, fallback: &'static str) -> &'static str {
    if err.is_timeout() {
        TIMED_OUT
    } else {
        fallback
    }
}

fn apply_headers(
    mut request: reqwest::RequestBuilder,
    extra: &[(String, String)],
    auth_value: &str,
) -> Result<reqwest::RequestBuilder, &'static str> {
    for (k, v) in extra {
        if is_reserved_runtime_header(k) || k.eq_ignore_ascii_case("authorization") {
            continue;
        }
        if let (Ok(name), Ok(mut val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            val.set_sensitive(true);
            request = request.header(name, val);
        }
    }
    let mut auth = HeaderValue::from_str(auth_value).map_err(|_| "History access denied")?;
    auth.set_sensitive(true);
    Ok(request.header("authorization", auth))
}

pub(super) async fn get_no_refresh_async(
    a: &Connection,
    url: Url,
    is_http: bool,
    bearer: &str,
    budget: u64,
    deadline_at: Instant,
) -> Result<Body, &'static str> {
    let remaining = deadline_at.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(TIMED_OUT);
    }
    let extra = runtime_headers(&a.url);
    let auth_value = format!("Bearer {bearer}");
    let fut = run_on_pool(async move {
        let http = cached_client(is_http).map_err(map_proxy_err)?;
        let req = apply_headers(http.get(url).timeout(remaining), &extra, &auth_value)?;
        let mut resp = req
            .send()
            .await
            .map_err(|e| request_err(&e, "Could not reach history service"))?;
        map_status(resp.status().as_u16())?;
        if resp.content_length().is_some_and(|n| n > budget) {
            return Err(LARGE);
        }
        let mut data = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| request_err(&e, "History read failed"))?
        {
            if (data.len() as u64).saturating_add(chunk.len() as u64) > budget {
                return Err(LARGE);
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    });
    let bytes = tokio::time::timeout(remaining, fut)
        .await
        .map_err(|_| TIMED_OUT)?
        .map_err(map_proxy_err)??;
    Ok(Body {
        bytes,
        ..Default::default()
    })
}

pub(super) fn map_proxy_err(err: ProxyError) -> &'static str {
    match err {
        ProxyError::InvalidResponse("response body too large") => LARGE,
        ProxyError::Transport("proxy request timed out") => TIMED_OUT,
        ProxyError::Transport(_) => "Could not reach history service",
        ProxyError::HttpStatus(401 | 403)
        | ProxyError::InvalidRequest("invalid authorization token") => "History access denied",
        ProxyError::InvalidUrl(_)
        | ProxyError::InvalidPath(_)
        | ProxyError::RedirectBlocked(_)
        | ProxyError::InvalidResponse(_) => INVALID,
        ProxyError::InvalidMethod(_)
        | ProxyError::InvalidRequest(_)
        | ProxyError::HttpStatus(_) => "History unavailable",
    }
}

pub(super) fn map_status(code: u16) -> Result<(), &'static str> {
    match code {
        200 => Ok(()),
        401 | 403 => Err("History access denied"),
        404 => Err(NOT_FOUND),
        405 => Err(LEGACY),
        _ => Err("History unavailable"),
    }
}
