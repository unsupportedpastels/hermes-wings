//! One scheduled job at a time.
use super::*;

/// Reads one scheduled job, or removes it when `undo_for` names the chat that saved it, so that chat
/// hears of it. `Ok(false)` when the gateway has no such job.
pub(crate) fn saved_job(
    c: &HttpProxyClient,
    profile: &str,
    job_id: &str,
    undo_for: Option<&str>,
) -> Result<bool, String> {
    let mut query: Vec<String> = profile_query(profile).into_iter().collect();
    query.extend(undo_for.map(|chat| format!("undo_session={}", percent_encode(chat))));
    let req = ProxyRequest {
        method: if undo_for.is_some() { "DELETE" } else { "GET" }.into(),
        path: format!("/api/cron/jobs/{}", validate_segment(job_id, "routine")?),
        query: (!query.is_empty()).then(|| query.join("&")),
        ..Default::default()
    };
    let reply = fwd(c, &req)?;
    let text = String::from_utf8_lossy(&reply.body).to_ascii_lowercase();
    match reply.status {
        200..=299 => Ok(true),
        404 if text.contains("job not found") => Ok(false),
        status => Err(format!("routine returned HTTP {status}")),
    }
}
