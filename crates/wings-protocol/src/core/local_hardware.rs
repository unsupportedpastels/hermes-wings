//! Host hardware readout fetched from `GET /api/local-models/hardware`.
//!
//! Matches Hermes Desktop `6ecdb1f5` `apps/desktop/src/api/local-models.ts`,
//! `apps/desktop/src/types/hermes.ts`, and `system-resources-statusbar.tsx`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};

/// Gateway REST path returning local GPU and RAM utilization facts.
pub const LOCAL_HARDWARE_PATH: &str = "/api/local-models/hardware";

/// Maximum accepted response payload size for [`LOCAL_HARDWARE_PATH`] (64 KiB).
pub const MAX_LOCAL_HARDWARE_BYTES: usize = 64 * 1024;

const BYTES_PER_GIB: f64 = (1u64 << 30) as f64;
const WAITING_PLACEHOLDER: &str = "—";

/// Host hardware snapshot returned by `GET /api/local-models/hardware`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct LocalHardware {
    /// Whether the GPU and CPU share a unified memory pool.
    #[serde(default)]
    pub uma: bool,
    /// Total device VRAM in bytes (`0` when unavailable or CPU-only).
    pub vram_total_bytes: u64,
    /// Usable device VRAM in bytes (`0` when omitted or CPU-only).
    #[serde(default)]
    pub vram_usable_bytes: u64,
    /// Total host RAM in bytes.
    pub ram_total_bytes: u64,
    /// Currently available host RAM in bytes.
    pub ram_available_bytes: u64,
    /// Backend-supplied formatted total VRAM label.
    #[serde(default)]
    pub vram_label: String,
    /// Active GPU display name, or `None` when running on CPU.
    #[serde(default)]
    pub gpu_name: Option<String>,
    /// Current GPU utilization percentage (`0..=100`), when reported.
    #[serde(default)]
    pub gpu_util_percent: Option<f64>,
    /// Currently allocated VRAM in bytes, when reported.
    #[serde(default)]
    pub vram_used_bytes: Option<u64>,
}

/// Outcome of polling [`LOCAL_HARDWARE_PATH`] through [`HttpProxyClient`].
#[derive(Clone, Debug, PartialEq)]
pub enum LocalHardwareOutcome {
    /// Valid hardware snapshot returned by the gateway.
    Ready(LocalHardware),
    /// Endpoint is unsupported (`404`, `405`, or `501`); stop polling until reconnect.
    Unsupported,
    /// Transient transport, status, or JSON decode failure; retry on next cadence.
    Unavailable,
}

/// Builds the authenticated `GET /api/local-models/hardware` [`ProxyRequest`].
pub fn local_hardware_request() -> ProxyRequest {
    ProxyRequest {
        method: "GET".to_owned(),
        path: LOCAL_HARDWARE_PATH.to_owned(),
        ..Default::default()
    }
}

/// Parses a JSON body from [`LOCAL_HARDWARE_PATH`], returning `None` on malformed
/// payloads or objects missing required numeric capacity fields.
pub fn parse_local_hardware(body: &[u8]) -> Option<LocalHardware> {
    if body.is_empty() || body.len() > MAX_LOCAL_HARDWARE_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    let obj = value.as_object()?;
    for key in ["ram_total_bytes", "ram_available_bytes", "vram_total_bytes"] {
        obj.get(key)?.as_u64()?;
    }
    let mut hw: LocalHardware = serde_json::from_value(value).ok()?;
    hw.gpu_util_percent = hw.gpu_util_percent.filter(|pct| pct.is_finite());
    Some(hw)
}

/// Fetches [`LOCAL_HARDWARE_PATH`] via `client`, distinguishing permanent
/// endpoint absence (`404`/`405`/`501`) from transient errors.
pub async fn fetch_local_hardware_outcome(client: &HttpProxyClient) -> LocalHardwareOutcome {
    let req = local_hardware_request();
    match client
        .forward_async_with_limit(&req, MAX_LOCAL_HARDWARE_BYTES)
        .await
    {
        Ok(resp) if (200..=299).contains(&resp.status) => parse_local_hardware(&resp.body).map_or(
            LocalHardwareOutcome::Unavailable,
            LocalHardwareOutcome::Ready,
        ),
        Ok(resp) if matches!(resp.status, 404 | 405 | 501) => LocalHardwareOutcome::Unsupported,
        Err(ProxyError::HttpStatus(404 | 405 | 501)) => LocalHardwareOutcome::Unsupported,
        Ok(_) | Err(_) => LocalHardwareOutcome::Unavailable,
    }
}

/// Fetches [`LOCAL_HARDWARE_PATH`] via `client`, returning `None` silently on
/// `404`/unsupported, transport failure, or malformed JSON.
pub async fn fetch_local_hardware(client: &HttpProxyClient) -> Option<LocalHardware> {
    match fetch_local_hardware_outcome(client).await {
        LocalHardwareOutcome::Ready(hw) => Some(hw),
        LocalHardwareOutcome::Unsupported | LocalHardwareOutcome::Unavailable => None,
    }
}

fn format_gb(bytes: u64) -> String {
    if bytes == 0 {
        return WAITING_PLACEHOLDER.to_owned();
    }
    let gib = (bytes as f64 / BYTES_PER_GIB).round();
    format!("{gib:.0}G")
}

/// Formats a compact status-bar label matching `system-resources-statusbar.tsx:123-143`:
/// `"GPU {util}% · {used}G/{total}G"` with a GPU or `"RAM {used}G/{total}G"` without,
/// using `"—"` for zero/absent byte counts.
pub fn format_system_resources(hw: &LocalHardware) -> String {
    let has_gpu = hw.gpu_name.as_deref().is_some_and(|name| !name.is_empty());
    if has_gpu {
        let util = hw
            .gpu_util_percent
            .filter(|pct| pct.is_finite())
            .map_or(0u8, |pct| pct.clamp(0.0, 100.0).round() as u8);
        match hw.vram_used_bytes {
            Some(used) => format!(
                "GPU {util}% · {}/{}",
                format_gb(used),
                format_gb(hw.vram_total_bytes)
            ),
            None => format!("GPU {util}%"),
        }
    } else {
        let ram_used = hw.ram_total_bytes.saturating_sub(hw.ram_available_bytes);
        format!(
            "RAM {}/{}",
            format_gb(ram_used),
            format_gb(hw.ram_total_bytes)
        )
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::api::Connection;

    use super::*;

    const GIB: u64 = 1 << 30;

    async fn serve_once(status: &str, body: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    fn client_for(url: String) -> HttpProxyClient {
        HttpProxyClient::new(Connection {
            url,
            token: "synthetic-test-token".to_owned(),
            ..Connection::default()
        })
        .expect("proxy client")
    }

    #[test]
    fn parse_and_format_gpu_ram_and_malformed_payloads() {
        let gpu_json = serde_json::json!({
            "uma": false,
            "vram_total_bytes": 24 * GIB,
            "vram_usable_bytes": 22 * GIB,
            "ram_total_bytes": 64 * GIB,
            "ram_available_bytes": 40 * GIB,
            "vram_label": "24 GB",
            "gpu_name": "Synthetic GPU",
            "gpu_util_percent": 34.4,
            "vram_used_bytes": 18 * GIB,
        });
        let gpu = parse_local_hardware(gpu_json.to_string().as_bytes()).expect("gpu");
        assert_eq!(format_system_resources(&gpu), "GPU 34% · 18G/24G");

        let sub_gib = LocalHardware {
            vram_used_bytes: Some(256 * 1024 * 1024),
            gpu_util_percent: Some(0.0),
            ..gpu.clone()
        };
        assert_eq!(format_system_resources(&sub_gib), "GPU 0% · 0G/24G");

        let zero_used = LocalHardware {
            vram_used_bytes: Some(0),
            gpu_util_percent: None,
            ..gpu.clone()
        };
        assert_eq!(format_system_resources(&zero_used), "GPU 0% · —/24G");

        let no_vram_used = LocalHardware {
            vram_used_bytes: None,
            gpu_util_percent: Some(120.0),
            ..gpu.clone()
        };
        assert_eq!(format_system_resources(&no_vram_used), "GPU 100%");

        let cpu_only = LocalHardware {
            gpu_name: None,
            vram_used_bytes: None,
            ..gpu
        };
        assert_eq!(format_system_resources(&cpu_only), "RAM 24G/64G");

        let empty_gpu_name = LocalHardware {
            gpu_name: Some(String::new()),
            ram_total_bytes: 32 * GIB,
            ram_available_bytes: 32 * GIB,
            ..LocalHardware::default()
        };
        assert_eq!(format_system_resources(&empty_gpu_name), "RAM —/32G");

        for bad in [
            b"".as_slice(),
            b"not-json",
            b"null",
            b"[]",
            b"{}",
            b"{\"error\":\"missing\"}",
            b"{\"ram_total_bytes\":-1,\"ram_available_bytes\":0,\"vram_total_bytes\":0}",
            b"{\"ram_total_bytes\":10,\"ram_available_bytes\":5}",
        ] {
            assert_eq!(parse_local_hardware(bad), None, "{bad:?}");
        }
        let oversized = vec![b' '; MAX_LOCAL_HARDWARE_BYTES + 1];
        assert_eq!(parse_local_hardware(&oversized), None);
    }

    #[tokio::test]
    async fn fetch_handles_ok_404_500_and_malformed_silently() {
        let ok_body = serde_json::json!({
            "uma": true,
            "vram_total_bytes": 32 * GIB,
            "ram_total_bytes": 32 * GIB,
            "ram_available_bytes": 16 * GIB,
            "gpu_name": "Integrated GPU",
            "gpu_util_percent": 12,
            "vram_used_bytes": 4 * GIB,
        })
        .to_string();
        let ok_url = serve_once("200 OK", &ok_body).await;
        let got = fetch_local_hardware(&client_for(ok_url)).await.expect("ok");
        assert_eq!(format_system_resources(&got), "GPU 12% · 4G/32G");

        for code in [
            "404 Not Found",
            "405 Method Not Allowed",
            "501 Not Implemented",
        ] {
            let url = serve_once(code, "{}").await;
            let outcome = fetch_local_hardware_outcome(&client_for(url)).await;
            assert_eq!(outcome, LocalHardwareOutcome::Unsupported, "{code}");
        }

        let err_url = serve_once("500 Internal Server Error", "{}").await;
        assert_eq!(
            fetch_local_hardware_outcome(&client_for(err_url)).await,
            LocalHardwareOutcome::Unavailable
        );

        let bad_url = serve_once("200 OK", "{bad").await;
        assert_eq!(fetch_local_hardware(&client_for(bad_url)).await, None);
    }
}
